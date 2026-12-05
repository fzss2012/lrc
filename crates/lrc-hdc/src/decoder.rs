//! 解码流水线：SPS 驱动的 FFmpeg 解码器生命周期 + 最新帧槽位。
//!
//! 规范 §4.2：首帧超时/单帧失败由 session 处理；这里负责：
//! - 收到 SPS/PPS 时解析尺寸；尺寸变化（旋转/分辨率）→ 重建解码器；
//! - 首个 VCL AU 到达时才创建解码器（先喂缓存的参数集）；
//! - 解码出 BGRA 帧。

use std::sync::{Arc, Mutex};

use lrc_video::{DecoderConfig, FfmpegDecoder, VideoDecoder};

use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::h264;

/// 一帧解码后的 BGRA 画面。
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// BGRA，长度 = width * height * 4。
    pub bgra: Vec<u8>,
    /// 会话内帧序号（从 1 开始）。
    pub seq: u64,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bgra_len", &self.bgra.len())
            .field("seq", &self.seq)
            .finish()
    }
}

/// 最新帧槽位（解码线程写、UI 线程读；只保留最新一帧）。
pub type FrameSlot = Arc<Mutex<Option<Arc<Frame>>>>;

/// 单帧解析失败最多跳过 3 帧（规范 §4.2），连续失败由 session 判重连。
pub const MAX_DECODE_FAILURES: u32 = 3;

/// 解码器：收到首个 SPS/PPS 后创建；SPS 变化时重建（规范 §4.2）。
pub struct DecodePipeline {
    decoder: Option<FfmpegDecoder>,
    /// 当前解码器使用的 SPS/PPS（Annex-B）。
    param_sets: Option<Vec<u8>>,
    /// 当前解码尺寸（SPS 解析）。
    size: Option<(u32, u32)>,
    /// 待通知的尺寸变化（session 转成 VideoSize 事件）。
    pending_size_change: Option<(u32, u32)>,
    /// 新解码器是否已经喂过参数集。
    fed_params: bool,
    seq: u64,
    failures: u32,
}

impl Default for DecodePipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl DecodePipeline {
    pub fn new() -> Self {
        Self {
            decoder: None,
            param_sets: None,
            size: None,
            pending_size_change: None,
            fed_params: false,
            seq: 0,
            failures: 0,
        }
    }

    /// 投喂一条 gRPC 消息（一个 AU 或纯参数集）。返回解出的帧（可能没有）。
    pub fn push(&mut self, annex_b: &[u8]) -> HdcResult<Option<Frame>> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        // 参数集可能单独成消息（设备常态），也可能内嵌在 IDR AU 里（重连/GOP 边界），
        // 两种形态都要更新尺寸并重建解码器（规范 §4.2）。
        if let Some(info) = h264::find_sps(annex_b) {
            let new_size = (info.width, info.height);
            let changed = self.size != Some(new_size);
            if changed {
                log::info!(
                    "hdc: SPS 尺寸变化 {:?} -> {:?}，重建解码器",
                    self.size,
                    new_size
                );
                self.shutdown_decoder();
            }
            if let Some(params) = h264::extract_parameter_sets(annex_b) {
                if self.param_sets.as_deref() != Some(params.as_slice()) {
                    self.fed_params = false;
                }
                self.param_sets = Some(params);
            }
            self.size = Some(new_size);
            if changed {
                self.pending_size_change = Some(new_size);
            }
        }
        if h264::is_parameter_sets(annex_b) {
            return Ok(None);
        }
        if !h264::has_vcl(annex_b) {
            return Ok(None);
        }
        let Some((width, height)) = self.size else {
            // 参数集未到：VCL 帧直接丢弃（session 会用 IDR 请求兜底）
            return Ok(None);
        };
        if self.decoder.is_none() {
            self.create_decoder(width, height)?;
        }
        let mut data: Vec<u8>;
        let payload: &[u8] = if !self.fed_params {
            if let Some(params) = &self.param_sets {
                data = Vec::with_capacity(params.len() + annex_b.len());
                data.extend_from_slice(params);
                data.extend_from_slice(annex_b);
                self.fed_params = true;
                &data
            } else {
                annex_b
            }
        } else {
            annex_b
        };
        let decoder = self
            .decoder
            .as_mut()
            .ok_or_else(|| HdcError::new(ErrorCode::Internal, "解码器未初始化"))?;
        match decoder.decode(payload) {
            Ok(Some(mut bgra)) => {
                self.failures = 0;
                self.seq += 1;
                let expected = width as usize * height as usize * 4;
                if bgra.len() != expected {
                    return Err(HdcError::new(
                        ErrorCode::Internal,
                        format!("解码帧尺寸不符：{} != {expected}（{width}x{height}）", bgra.len()),
                    ));
                }
                bgra.shrink_to_fit();
                Ok(Some(Frame {
                    width,
                    height,
                    bgra,
                    seq: self.seq,
                }))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                self.failures += 1;
                if self.failures <= MAX_DECODE_FAILURES {
                    log::warn!("hdc: 解码失败（第 {} 次）：{e}", self.failures);
                }
                if self.failures > MAX_DECODE_FAILURES {
                    // 连续失败：丢弃解码器，等待下一个参数集/IDR 重新建
                    self.shutdown_decoder();
                    return Err(HdcError::new(
                        ErrorCode::Internal,
                        format!("连续 {} 帧解码失败，重建解码器", self.failures),
                    ));
                }
                Ok(None)
            }
        }
    }

    fn create_decoder(&mut self, width: u32, height: u32) -> HdcResult<()> {
        let cfg = DecoderConfig {
            width,
            height,
            codec: "h264".to_string(),
            ffmpeg_path: None,
        };
        log::info!("hdc: 创建 H.264 解码器 {width}x{height}");
        let decoder = FfmpegDecoder::new(&cfg).map_err(|e| {
            HdcError::new(ErrorCode::Internal, format!("创建 H.264 解码器失败：{e}"))
        })?;
        self.decoder = Some(decoder);
        self.fed_params = false;
        self.failures = 0;
        Ok(())
    }

    /// 当前解码尺寸（SPS 解析成功后才有）。
    pub fn size(&self) -> Option<(u32, u32)> {
        self.size
    }

    /// SPS 是否变化过（用于通知窗口重建/旋转）。
    pub fn take_size_changed(&mut self) -> Option<(u32, u32)> {
        self.pending_size_change.take()
    }

    fn shutdown_decoder(&mut self) {
        if let Some(mut d) = self.decoder.take() {
            d.shutdown();
        }
        self.fed_params = false;
    }

    pub fn shutdown(&mut self) {
        self.shutdown_decoder();
    }
}

impl Drop for DecodePipeline {
    fn drop(&mut self) {
        self.shutdown();
    }
}