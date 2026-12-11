//! M2 视频通道：块模式 ⇄ 视频模式自动切换 + NVENC 编码线程。
//!
//! 设计要点：
//! - 编码器在**会话建立时**创建并预热一次（探测 NVENC 是否可用），不在每帧 new；
//! - 编码跑在独立线程，采集线程只把最新的整帧丢进单槽邮箱（满了覆盖 = 丢旧帧，不排队）；
//! - 切模式用"世代号"：切走之后旧世代在途/待编码的 AU 直接丢弃，客户端不会收到
//!   跨越两次模式切换的脏码流；
//! - 编码器任何一次失败 → 打印一次告警并永久回块模式，不重试。

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use lrc_capture::Frame;
use lrc_proto::media::MAX_MEDIA_FRAME;
use lrc_proto::{Message, VideoAu};
use lrc_video::{EncoderConfig, FfmpegEncoder, VideoEncoder};

use crate::cli::{Args, VideoChoice};
use crate::session::Shared;

/// 进视频模式：变化块比例 > ENTER_RATIO 连续 ENTER_FRAMES 帧
const ENTER_RATIO: f32 = 0.45;
const ENTER_FRAMES: u32 = 3;
/// 回块模式：变化块比例 < EXIT_RATIO 约一秒
const EXIT_RATIO: f32 = 0.10;

/// 编码线程的待处理关键帧请求（v2 用：普通 IDR 或 ANCHOR）。
const KEY_REQ_NONE: u8 = 0;
const KEY_REQ_IDR: u8 = 1;
const KEY_REQ_ANCHOR: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Blocks,
    Video,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Blocks => "blocks",
            Mode::Video => "video",
        }
    }
}

/// 状态机的动作。调用方据此发 IDR / 回块模式发整帧。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeEvent {
    None,
    /// 刚进入视频模式：需要请求一个 IDR
    EnterVideo,
    /// 刚回到块模式：需要发一整帧块模式消息（FULL|KEY）
    ExitToBlocks,
}

/// 块/视频模式判定（纯逻辑，方便单测）。
pub struct ModeSwitch {
    video_available: bool,
    mode: Mode,
    high_streak: u32,
    low_streak: u32,
    exit_frames: u32,
}

impl ModeSwitch {
    pub fn new(video_available: bool, video_fps: u32) -> Self {
        Self {
            video_available,
            mode: Mode::Blocks,
            high_streak: 0,
            low_streak: 0,
            exit_frames: video_fps.max(1),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// 视频通道是否可用（编码器探测通过且没被永久禁用）。
    pub fn video_available(&self) -> bool {
        self.video_available
    }

    /// 强制进入视频模式（块模式码率判据用，并联于 changed_ratio 判据）。
    /// 调用方负责请求 IDR / 换世代。
    pub fn force_video(&mut self) {
        if !self.video_available {
            return;
        }
        self.mode = Mode::Video;
        self.high_streak = 0;
        self.low_streak = 0;
    }

    /// 强制回块模式（控制器/缩放要求退出视频时用，保持状态机与实际发送路径一致）。
    pub fn force_blocks(&mut self) {
        self.mode = Mode::Blocks;
        self.high_streak = 0;
        self.low_streak = 0;
    }

    /// 编码器不可用（探测失败 / 运行期失败）：永久回块模式。
    pub fn disable_video(&mut self) {
        self.video_available = false;
        self.mode = Mode::Blocks;
        self.high_streak = 0;
        self.low_streak = 0;
    }

    /// 观察一帧的变化块比例，返回需要执行的动作。
    pub fn observe(&mut self, changed: usize, total: usize) -> ModeEvent {
        if !self.video_available || total == 0 {
            return ModeEvent::None;
        }
        let ratio = changed as f32 / total as f32;
        if ratio > ENTER_RATIO {
            self.high_streak = self.high_streak.saturating_add(1);
            self.low_streak = 0;
        } else if ratio < EXIT_RATIO {
            self.low_streak = self.low_streak.saturating_add(1);
            self.high_streak = 0;
        } else {
            // 中间地带：两边的"连续"都断了
            self.high_streak = 0;
            self.low_streak = 0;
        }

        match self.mode {
            Mode::Blocks if self.high_streak >= ENTER_FRAMES => {
                self.mode = Mode::Video;
                self.high_streak = 0;
                self.low_streak = 0;
                ModeEvent::EnterVideo
            }
            Mode::Video if self.low_streak >= self.exit_frames => {
                self.mode = Mode::Blocks;
                self.high_streak = 0;
                self.low_streak = 0;
                ModeEvent::ExitToBlocks
            }
            _ => ModeEvent::None,
        }
    }
}

/// 视频通道的累计计数（被控端 --stats 用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoCounters {
    /// 发出的 AU 数
    pub aus: u64,
    /// 发出的线上字节（含 4 字节长度前缀）
    pub bytes: u64,
}

struct Job {
    frame: Arc<Frame>,
    seq: u32,
    generation: u32,
    /// 抓帧完成时刻的 GetTickCount64() 低 32 位（客户端用同一时钟算 lat_ms）
    ts_ms: u32,
    /// 抓帧时刻的会话单调微秒（v2 MediaPacket.capture_ts_us）
    capture_ts_us: u64,
}

/// 编码线程与采集线程共享的状态。
struct Pipe {
    /// 单槽邮箱：新帧覆盖旧帧（丢旧帧比堆队列好）
    slot: Mutex<Option<Job>>,
    cv: Condvar,
    stop: AtomicBool,
    /// 模式世代：切模式 +1，worker 发之前比对
    generation: AtomicU32,
    /// 下一个编码帧的关键帧请求：0=无 / 1=普通 IDR / 2=ANCHOR
    key_req: AtomicU8,
    /// 编码失败 → 永久回块模式
    broken: AtomicBool,
    /// 写 socket 失败 → 会话该结束了
    send_failed: AtomicBool,
    /// 自适应控制器要求的新码率（0 = 无请求）；由编码线程在主循环里应用
    bitrate_req: AtomicU32,
    aus: AtomicU64,
    bytes: AtomicU64,
    dropped: AtomicU64,
}

impl Pipe {
    fn lock_slot(&self) -> std::sync::MutexGuard<'_, Option<Job>> {
        match self.slot.lock() {
            Ok(g) => g,
            Err(poison) => poison.into_inner(),
        }
    }
}

/// 视频流水线：一个编码器 + 一个编码线程。
pub struct VideoPipeline {
    pipe: Arc<Pipe>,
    handle: Option<std::thread::JoinHandle<()>>,
    codec_name: String,
    /// 编码器创建时的画面尺寸（切显示输出后尺寸不一致就不能再用）
    frame_size: (u32, u32),
}

impl VideoPipeline {
    pub fn codec_name(&self) -> &str {
        &self.codec_name
    }

    /// 编码器创建时的画面尺寸。
    pub fn frame_size(&self) -> (u32, u32) {
        self.frame_size
    }

    /// 请求改视频码率（编码线程在下一帧前用 set_bitrate 应用；会重启编码进程 ~100-300ms，
    /// 新进程第一帧必为 IDR，客户端能立刻接上）。
    pub fn request_bitrate(&self, bps: u32) {
        self.pipe.bitrate_req.store(bps.max(1), Ordering::Relaxed);
    }

    /// 请求下一个编码帧为 IDR。
    pub fn request_keyframe(&self) {
        self.pipe.key_req.store(KEY_REQ_IDR, Ordering::Relaxed);
    }

    /// 请求下一个编码帧为 **ANCHOR keyframe**（v2 补丁基底，KEY|ANCHOR）。
    pub fn request_anchor(&self) {
        self.pipe.key_req.store(KEY_REQ_ANCHOR, Ordering::Relaxed);
    }

    /// 开始一个新的模式世代，返回新世代号；旧世代的在途 AU 会被丢掉。
    pub fn new_generation(&self) -> u32 {
        // 换世代后旧的关键帧请求不应意外落到新码流上。
        self.pipe.key_req.store(KEY_REQ_NONE, Ordering::Relaxed);
        self.pipe
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// 把整帧交给编码线程（Arc 复用，不拷贝像素）。邮箱里已有的旧帧会被丢掉。
    ///
    /// ts_ms 是**抓帧完成时刻**的 GetTickCount64 低 32 位（不是发送时刻）：
    /// 这样客户端算出的 lat_ms 才包含"排队 + 编码 + 网络 + 解码"的整条管线耗时。
    pub fn submit(
        &self,
        frame: Arc<Frame>,
        seq: u32,
        generation: u32,
        ts_ms: u32,
        capture_ts_us: u64,
    ) {
        {
            let mut slot = self.pipe.lock_slot();
            if slot.is_some() {
                self.pipe.dropped.fetch_add(1, Ordering::Relaxed);
            }
            *slot = Some(Job {
                frame,
                seq,
                generation,
                ts_ms,
                capture_ts_us,
            });
        }
        self.pipe.cv.notify_one();
    }

    pub fn counters(&self) -> VideoCounters {
        VideoCounters {
            aus: self.pipe.aus.load(Ordering::Relaxed),
            bytes: self.pipe.bytes.load(Ordering::Relaxed),
        }
    }

    pub fn dropped_frames(&self) -> u64 {
        self.pipe.dropped.load(Ordering::Relaxed)
    }

    /// 编码器挂了（运行期失败），调用方应回块模式并永久禁用视频。
    pub fn is_broken(&self) -> bool {
        self.pipe.broken.load(Ordering::Relaxed)
    }

    /// 编码线程写 socket 失败（对端断开等），会话该收尾了。
    pub fn send_failed(&self) -> bool {
        self.pipe.send_failed.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // The worker checks this predicate before waiting under the same lock.
            {
                let _slot = self.pipe.lock_slot();
                self.pipe.stop.store(true, Ordering::Relaxed);
            }
            self.pipe.cv.notify_all();
            if handle.join().is_err() {
                log::warn!("视频编码线程 panic");
            }
        }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The capture loop can stream blocks while the encoder is being probed.
pub struct VideoStartup {
    ready: Receiver<VideoPipeline>,
    cancelled: Arc<AtomicBool>,
}

impl VideoStartup {
    fn spawn(
        initialize: impl FnOnce(Arc<AtomicBool>) -> Option<VideoPipeline> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, ready) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .name("lrc-host-video-init".into())
            .spawn(move || {
                if let Some(pipeline) = initialize(worker_cancelled) {
                    let _ = tx.send(pipeline);
                }
            })?;
        Ok(Self { ready, cancelled })
    }

    pub fn poll(&self) -> Result<VideoPipeline, TryRecvError> {
        self.ready.try_recv()
    }

    /// 阻塞等待探测结果（v2 会话用：编码器是 v2 的硬前置，宁可等 1–3s）。
    pub fn wait(self, timeout: Duration) -> Option<VideoPipeline> {
        match self.ready.recv_timeout(timeout) {
            Ok(p) => Some(p),
            Err(_) => None,
        }
    }

    /// 已经就绪的流水线：阻塞等待后交给采集循环，保持参数类型统一。
    pub fn ready_now(pipe: VideoPipeline) -> Self {
        let (tx, ready) = mpsc::sync_channel(1);
        let _ = tx.send(pipe);
        Self {
            ready,
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Drop for VideoStartup {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// 会话建立时在后台探测编码器：块流先跑，不阻塞首帧。
///
/// h264/hevc 是能力协商后客户端声明可解码的编码（CAPABILITIES.md §2/§5）：
/// auto 模式下只有客户端支持的编码才会被选中；显式 --video hevc 但客户端不支持时
/// 直接返回 None（块模式兜底），不偷偷降成 h264。
pub fn start(
    args: &Args,
    width: u32,
    height: u32,
    shared: Weak<Shared>,
    h264_allowed: bool,
    hevc_allowed: bool,
    fps_cap: u32,
) -> Option<VideoStartup> {
    let candidates: Vec<&str> = args
        .video
        .encoders()
        .iter()
        .copied()
        .filter(|codec| match *codec {
            "hevc_nvenc" => hevc_allowed,
            "h264_nvenc" => h264_allowed,
            _ => false,
        })
        .collect();
    if candidates.is_empty() {
        if !matches!(args.video, VideoChoice::Off) {
            log::info!(
                "视频通道按能力协商关闭（--video {}，客户端可解码 h264={} hevc={}）",
                args.video.label(),
                h264_allowed,
                hevc_allowed
            );
        }
        return None;
    }
    // v2 会话传协商出的帧率（可能是 60/120）；v1 传 --video-max-fps，行为不变。
    let fps = fps_cap.max(1);
    let bitrate = args.video_bitrate;
    match VideoStartup::spawn(move |cancelled| {
        initialize(&candidates, (width, height), fps, bitrate, shared, &cancelled)
    }) {
        Ok(startup) => Some(startup),
        Err(e) => {
            log::warn!("视频通道不可用（启动探测线程失败）：{e}");
            None
        }
    }
}

fn initialize(
    candidates: &[&str],
    (width, height): (u32, u32),
    fps: u32,
    bitrate: u32,
    shared: Weak<Shared>,
    cancelled: &AtomicBool,
) -> Option<VideoPipeline> {
    let t = Instant::now();
    let selected = candidates
        .iter()
        .copied()
        .take_while(|_| !cancelled.load(Ordering::Acquire))
        .find_map(|codec| {
            let tag = lrc_video::codec_tag_of(codec)?;
            let cfg = EncoderConfig {
                width,
                height,
                bitrate_bps: bitrate,
                // 两秒一个 IDR
                gop: fps.saturating_mul(2),
                fps,
                codec: codec.to_owned(),
                ffmpeg_path: None,
            };
            match FfmpegEncoder::new(cfg) {
                Ok(encoder) => Some((encoder, codec, tag)),
                Err(e) => {
                    log::warn!("视频编码器 {codec} 初始化失败：{e}");
                    None
                }
            }
        });
    if cancelled.load(Ordering::Acquire) {
        return None;
    }
    let Some((encoder, ffmpeg_codec, tag)) = selected else {
        log::warn!("视频通道不可用（永久使用块模式）");

        return None;
    };
    let shared = shared.upgrade()?;
    log::info!(
        "视频通道就绪：{} {}x{} @{}fps {}kbps（探测+启动 {} ms）",
        ffmpeg_codec,
        width,
        height,
        fps,
        bitrate / 1000,
        t.elapsed().as_millis()
    );

    let pipe = Arc::new(Pipe {
        slot: Mutex::new(None),
        cv: Condvar::new(),
        stop: AtomicBool::new(false),
        generation: AtomicU32::new(0),
        key_req: AtomicU8::new(KEY_REQ_NONE),
        broken: AtomicBool::new(false),
        send_failed: AtomicBool::new(false),
        bitrate_req: AtomicU32::new(0),
        aus: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
    });

    let spawned = {
        let pipe = Arc::clone(&pipe);
        std::thread::Builder::new()
            .name("lrc-host-video".to_string())
            .spawn(move || encode_loop(encoder, pipe, shared, tag))
    };
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => {
            log::warn!("视频通道不可用（启动编码线程失败，永久使用块模式）：{e}");
            return None;
        }
    };

    Some(VideoPipeline {
        pipe,
        handle: Some(handle),
        codec_name: ffmpeg_codec.to_string(),
        frame_size: (width, height),
    })
}

fn encode_loop(mut encoder: FfmpegEncoder, pipe: Arc<Pipe>, shared: Arc<Shared>, codec: u8) {
    loop {
        // 取最新一帧；没有就睡在条件变量上
        let job = {
            let mut slot = pipe.lock_slot();
            loop {
                if pipe.stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(job) = slot.take() {
                    break job;
                }
                slot = match pipe.cv.wait(slot) {
                    Ok(g) => g,
                    Err(poison) => poison.into_inner(),
                };
            }
        };

        // 切模式之后剩下的旧帧直接丢
        if job.generation != pipe.generation.load(Ordering::Relaxed) {
            continue;
        }

        let want_bitrate = pipe.bitrate_req.swap(0, Ordering::Relaxed);
        if want_bitrate != 0 && want_bitrate != encoder.bitrate() {
            match encoder.set_bitrate(want_bitrate) {
                Ok(()) => log::info!(
                    "视频：码率切到 {}kbps（重启 {}us，新进程首帧为 IDR）",
                    want_bitrate / 1000,
                    encoder.restart_cost_us()
                ),
                Err(e) => log::warn!("视频：切换码率失败：{e}"),
            }
        }
        // 关键帧请求（v2 的 ANCHOR/普通 IDR 也走这里）
        let mut key_req = pipe.key_req.swap(KEY_REQ_NONE, Ordering::Relaxed);
        if key_req != KEY_REQ_NONE {
            if let Err(e) = encoder.request_keyframe() {
                log::warn!("视频：请求 IDR 失败：{e}");
                key_req = KEY_REQ_NONE;
            }
        }

        let aus = match encoder.encode(&job.frame.bgra, job.frame.stride) {
            Ok(aus) => aus,
            Err(e) => {
                log::warn!("视频编码失败，永久回退块模式：{e}");
                pipe.broken.store(true, Ordering::Relaxed);
                encoder.shutdown();
                return;
            }
        };
        let key = encoder.last_au_was_keyframe();
        // 请求了关键帧但编码器没给（罕见）：把请求放回去，下一帧再试。
        if key_req != KEY_REQ_NONE && !key {
            let _ = pipe.key_req.compare_exchange(
                KEY_REQ_NONE,
                key_req,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        let v2 = shared.v2_media().is_some();
        let mut anchor_sent = false;
        for au in aus {
            if job.generation != pipe.generation.load(Ordering::Relaxed) {
                break;
            }
            if v2 {
                // v2：AU 不再走 Message::VideoAu，而是编码成 1155B 分片的 MediaPacket 数据报。
                if au.len() > MAX_MEDIA_FRAME as usize {
                    log::warn!("v2: 视频 AU 过大 {} > {}，丢弃并请求 IDR", au.len(), MAX_MEDIA_FRAME);
                    pipe.key_req.store(KEY_REQ_IDR, Ordering::Relaxed);
                    continue;
                }
                let anchor = key && key_req == KEY_REQ_ANCHOR && !anchor_sent;
                if shared.v2_patching() && !anchor {
                    // 补丁模式下只允许 ANCHOR keyframe：普通 KEY/P 帧会把客户端基底推走，
                    // 后续补丁的 base_frame_id 就对不上了（TCP 静态桌面实测踩到）。
                    log::debug!("v2: 补丁模式丢弃非 ANCHOR 视频 AU key={key}");
                    continue;
                }
                match shared.v2_send_video_au(&au, key, anchor, job.capture_ts_us, &job.frame) {
                    Ok((frame_id, frame_bytes)) => {
                        anchor_sent |= anchor;
                        shared.note_send(job.seq);
                        pipe.aus.fetch_add(1, Ordering::Relaxed);
                        pipe.bytes.fetch_add(frame_bytes, Ordering::Relaxed);
                        log::debug!(
                            "v2: 视频 AU frame_id={frame_id} key={key} anchor={anchor} {}B",
                            au.len()
                        );
                    }
                    Err(e) => {
                        // 媒体发送失败只记日志、不重连；连续失败由会话超时/接收线程收尾。
                        log::warn!("v2：发送视频媒体包失败：{e}");
                        if anchor {
                            // 锚点丢了：把请求放回去，让后续关键帧继续当锚点。
                            pipe.key_req.store(KEY_REQ_ANCHOR, Ordering::Relaxed);
                        }
                    }
                }
                continue;
            }
            if au.len() > lrc_proto::message::MAX_VIDEO_AU {
                log::warn!(
                    "视频 AU 过大 {} > {}，丢弃",
                    au.len(),
                    lrc_proto::message::MAX_VIDEO_AU
                );
                continue;
            }
            let msg = Message::VideoAu(VideoAu {
                // Lead 要求：GetTickCount64 低 32 位（和客户端 lat_ms 的 now 同源）。
                // ⚠ 只有同机测试才有意义（跨机时钟不同源，lat_ms 只能作参考）。
                ts_ms: job.ts_ms,
                seq: job.seq,
                codec,
                flags: if key { 1 } else { 0 },
                data: &au,
            });
            let payload = msg.encode();
            if let Err(e) = shared.send(&payload) {
                log::warn!("视频：发送码流失败：{e}");
                pipe.send_failed.store(true, Ordering::Relaxed);
                encoder.shutdown();
                return;
            }
            shared.note_send(job.seq);
            pipe.aus.fetch_add(1, Ordering::Relaxed);
            pipe.bytes
                .fetch_add(payload.len() as u64 + 4, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn video_probe_does_not_block_capture_or_session_exit() {
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        let startup = VideoStartup::spawn(move |cancelled| {
            started_tx.send(()).unwrap();
            resume_rx.recv_timeout(timeout).unwrap();
            cancelled_tx.send(cancelled.load(Ordering::Acquire)).unwrap();
            None
        })
        .unwrap();

        started_rx.recv_timeout(timeout).unwrap();
        assert!(matches!(startup.poll(), Err(TryRecvError::Empty)));
        drop(startup);
        resume_tx.send(()).unwrap();
        assert!(cancelled_rx.recv_timeout(timeout).unwrap());
    }

    fn total() -> usize {
        510
    }

    #[test]
    fn enters_video_after_three_high_frames() {
        let mut sw = ModeSwitch::new(true, 30);
        assert_eq!(sw.mode(), Mode::Blocks);
        assert_eq!(sw.observe(400, total()), ModeEvent::None);
        assert_eq!(sw.observe(400, total()), ModeEvent::None);
        assert_eq!(sw.mode(), Mode::Blocks);
        assert_eq!(sw.observe(400, total()), ModeEvent::EnterVideo);
        assert_eq!(sw.mode(), Mode::Video);
    }

    #[test]
    fn high_streak_broken_by_middle_frame() {
        let mut sw = ModeSwitch::new(true, 30);
        sw.observe(400, total());
        sw.observe(400, total());
        // 中间地带（10%~45%）打断连续
        sw.observe(150, total());
        assert_eq!(sw.observe(400, total()), ModeEvent::None);
        assert_eq!(sw.mode(), Mode::Blocks);
    }

    #[test]
    fn exits_video_after_one_second_of_low_frames() {
        for fps in [30, 60] {
            let mut sw = ModeSwitch::new(true, fps);
            sw.force_video();
            for _ in 0..fps - 1 {
                assert_eq!(sw.observe(0, total()), ModeEvent::None);
            }
            assert_eq!(sw.mode(), Mode::Video);
            assert_eq!(sw.observe(0, total()), ModeEvent::ExitToBlocks);
            assert_eq!(sw.mode(), Mode::Blocks);
        }
    }

    #[test]
    fn low_streak_broken_by_big_frame() {
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..3 {
            sw.observe(400, total());
        }
        for _ in 0..20 {
            sw.observe(1, total());
        }
        sw.observe(400, total());
        for _ in 0..20 {
            assert_eq!(sw.observe(1, total()), ModeEvent::None);
        }
        assert_eq!(sw.mode(), Mode::Video);
    }

    #[test]
    fn unavailable_video_never_enters() {
        let mut sw = ModeSwitch::new(false, 30);
        for _ in 0..100 {
            assert_eq!(sw.observe(500, total()), ModeEvent::None);
        }
        assert_eq!(sw.mode(), Mode::Blocks);
    }

    #[test]
    fn disable_video_forces_blocks_and_stops_events() {
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..3 {
            sw.observe(400, total());
        }
        assert_eq!(sw.mode(), Mode::Video);
        sw.disable_video();
        assert_eq!(sw.mode(), Mode::Blocks);
        for _ in 0..100 {
            assert_eq!(sw.observe(500, total()), ModeEvent::None);
        }
        assert_eq!(sw.mode(), Mode::Blocks);
    }

    #[test]
    fn re_entry_after_exit_needs_three_again() {
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..3 {
            sw.observe(400, total());
        }
        for _ in 0..30 {
            sw.observe(0, total());
        }
        assert_eq!(sw.mode(), Mode::Blocks);
        assert_eq!(sw.observe(400, total()), ModeEvent::None);
        assert_eq!(sw.observe(400, total()), ModeEvent::None);
        assert_eq!(sw.observe(400, total()), ModeEvent::EnterVideo);
    }

    #[test]
    fn zero_total_is_ignored() {
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..10 {
            assert_eq!(sw.observe(0, 0), ModeEvent::None);
        }
        assert_eq!(sw.mode(), Mode::Blocks);
    }

    #[test]
    fn ratio_boundaries() {
        // 恰好 45% 不算「> 45%」
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..3 {
            sw.observe(229, 510); // 0.4490
        }
        assert_eq!(sw.mode(), Mode::Blocks);
        // 46% 算
        let mut sw = ModeSwitch::new(true, 30);
        for _ in 0..3 {
            sw.observe(235, 510); // 0.4608
        }
        assert_eq!(sw.mode(), Mode::Video);
    }
}
