//! v2 实时媒体客户端接入（spec/REALTIME-MEDIA.md §4.3/§5.1/§5.4/§7.1）。
//!
//! 与 Windows 控制端共用 lrc-media::client 的纯逻辑（recv/clock/feedback），这里只做：
//! 握手阶段的 v2 能力交换、收包路由（控制消息 vs 媒体数据报）、事件 → 解码/补丁 → 画布。
//!
//! 设计约束：v1 路径一行不改；v2 协商失败就退回 v1（老 host 必须还能连）。

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lrc_codec as codec;
use lrc_media::client::clock::SessionClock;
use lrc_media::client::feedback::FeedbackBuilder;
use lrc_media::client::recv::{MediaReceiver, ReceiverEvent};
use lrc_proto::media::{
    datagram, decode_patch_blob, keyframe_reason, media_id_from_nonce, ContentHint, MediaCaps,
    MediaPacket, NegotiatedMedia, VideoCodec,
};
use lrc_proto::{
    Caps, ClockSync, Grid, KeyframeRequest, Message, NegotiatedCaps, PROTO_VERSION_V2,
};
use lrc_transport::link::{LinkPacket, LinkReader, LinkWriter};
use lrc_video::{DecoderConfig, FfmpegDecoder, VideoDecoder};

use crate::{
    lock, send_link, DirtyRect, HandshakeError, Outbound, SessionEnd, Shared,
};

/// v1 Caps 的等待上限（CAPABILITIES.md §3）。
const HOST_CAPS_WAIT: Duration = Duration::from_millis(300);
/// v2 MediaCaps 的等待上限（spec §5.1 建议 500ms）。
/// 弱网上单个控制包丢了就要等 lrc-udp 重传，500ms 会误判成"对端不支持 v2"，
/// 因此放宽到 1.5s：只有真不支持时才会白等，而那时本来就要回退 v1。
const V2_MEDIA_CAPS_WAIT: Duration = Duration::from_millis(1500);
/// 客户端 feedback 节拍（spec §5.6：50ms 一个字节序列）。
const V2_FEEDBACK_INTERVAL: Duration = Duration::from_millis(50);
/// 客户端默认显示刷新率与目标帧率（ContentHint 用；Linux 端不探测显示器刷新率）。
const V2_DISPLAY_HZ: u16 = 60;
const V2_TARGET_FPS: u16 = 60;

/// 握手阶段协商出来的 v2 会话参数。
pub(crate) struct V2Setup {
    pub media: NegotiatedMedia,
    pub media_id: u32,
}

/// v2 阶段 B：v2 framing 下的 ClientCaps / MediaCaps / ContentHint 交换与校验。
pub(crate) fn finish_handshake(
    writer: &mut LinkWriter,
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    deadline: Option<Instant>,
    pending: &mut Vec<Vec<u8>>,
    shared: &Arc<Shared>,
    nonce_s: &[u8; 16],
) -> Result<V2Setup, HandshakeError> {
    let our_caps = crate::local_caps();
    let local_media = MediaCaps::v2_client_default();
    let hint = ContentHint::v2_default(V2_DISPLAY_HZ, V2_TARGET_FPS);
    send_link(writer, &Message::ClientCaps(our_caps).encode())?;
    send_link(writer, &Message::MediaCaps(local_media).encode())?;
    send_link(writer, &Message::ContentHint(hint).encode())?;

    let (host_caps, host_media) = await_v2_caps(reader, buf, deadline, pending)?;
    let Some(host_media) = host_media else {
        return Err(HandshakeError::Downgrade(String::from(
            "v2：500ms 内未收到 Host MediaCaps",
        )));
    };
    // v1 Caps：收到就协商，没收到按 legacy 处理（媒体仍走 MediaCaps）。
    let negotiated = match host_caps {
        Some(host) => {
            let caps = NegotiatedCaps::intersect(our_caps, host);
            shared.set_caps(caps);
            log::info!(
                "v2 v1 能力协商：本端 features=0x{:x} 对端 features=0x{:x} → 仅观看={}",
                our_caps.features,
                host.features,
                caps.view_only()
            );
            Some(host)
        }
        None => {
            log::warn!("v2：300ms 内未收到 HostCaps，按 legacy 能力继续");
            None
        }
    };
    let host_max_fps = negotiated.map(|caps| caps.max_fps).unwrap_or(0);
    let media = NegotiatedMedia::negotiate(&local_media, &host_media, host_max_fps, Some(&hint))
        .ok_or_else(|| {
            HandshakeError::Downgrade(String::from("MediaCaps 协商失败（必要位/编码交集不足）"))
        })?;
    match media.preferred_video_codec() {
        Some(VideoCodec::H264) => {}
        other => {
            return Err(HandshakeError::Downgrade(format!(
                "v2 首选视频编码 {other:?} 不是 H.264（客户端只实现 H.264）"
            )));
        }
    }
    if !media.patch_layer() {
        return Err(HandshakeError::Downgrade(String::from(
            "v2 补丁层未协商成功（缺 LOSSLESS/JPEG/RAW 交集）",
        )));
    }
    let media_id = media_id_from_nonce(nonce_s);
    log::info!(
        "v2 媒体协商：{}x{} fps={} fec_max={}% media_id={}",
        media.max_width,
        media.max_height,
        media.max_fps,
        media.fec_max_pct,
        media_id
    );
    Ok(V2Setup { media, media_id })
}

/// 等 HostCaps（300ms）与 Host MediaCaps（500ms）；窗口内其它消息原序塞回 pending。
fn await_v2_caps(
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    deadline: Option<Instant>,
    pending: &mut Vec<Vec<u8>>,
) -> Result<(Option<Caps>, Option<MediaCaps>), HandshakeError> {
    let caps_until = step_deadline(deadline, HOST_CAPS_WAIT);
    let media_until = step_deadline(deadline, V2_MEDIA_CAPS_WAIT);
    let mut caps: Option<Caps> = None;
    let mut media: Option<MediaCaps> = None;
    let mut wait_caps = true;
    let mut wait_media = true;
    while wait_caps || wait_media {
        let now = Instant::now();
        let caps_at = if wait_caps { caps_until } else { None };
        let media_at = if wait_media { media_until } else { None };
        let until = match (caps_at, media_at) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        if now >= until {
            if wait_caps && now >= caps_until.unwrap_or(now) {
                wait_caps = false;
            }
            if wait_media && now >= media_until.unwrap_or(now) {
                wait_media = false;
            }
            continue;
        }
        let wait = until.saturating_duration_since(now);
        match reader.recv_event(buf, wait) {
            Ok(Some(LinkPacket::Control)) => match Message::decode(buf) {
                Ok(Message::HostCaps(host)) => {
                    if caps.is_none() {
                        caps = Some(host);
                        wait_caps = false;
                    } else {
                        pending.push(buf.clone());
                    }
                }
                Ok(Message::MediaCaps(host)) => {
                    if media.is_none() {
                        media = Some(host);
                        wait_media = false;
                    } else {
                        pending.push(buf.clone());
                    }
                }
                Ok(_) => pending.push(buf.clone()),
                Err(e) => log::debug!("v2 能力交换窗口内消息解码失败：{e}"),
            },
            Ok(Some(LinkPacket::Media(_))) => {}
            Ok(None) => {}
            Err(e) => {
                return Err(HandshakeError::Downgrade(format!(
                    "v2 能力交换读失败：{e}"
                )))
            }
        }
    }
    Ok((caps, media))
}

/// 会话总 deadline 内给单步一个较短上限。
fn step_deadline(deadline: Option<Instant>, wait: Duration) -> Option<Instant> {
    let until = Instant::now() + wait;
    Some(deadline.map_or(until, |end| end.min(until)))
}

/// v2 会话状态：重组 / 时钟 / feedback / 解码 / 补丁。
struct V2Session {
    target_fps: u16,
    receiver: MediaReceiver,
    clock: SessionClock,
    feedback: FeedbackBuilder,
    clock_seq: u32,
    next_feedback: Instant,
    decoder: Option<(u8, FfmpegDecoder)>,
    seen_key: bool,
    last_key_request: Option<Instant>,
    last_late: u64,
    last_fec: u64,
    /// 下一个「还没拿到基底就主动要关键帧」的时刻（首帧 ANCHOR 丢包时兜底）。
    next_anchor_retry: Instant,
}

impl V2Session {
    fn new(setup: &V2Setup) -> Self {
        let fps = setup.media.max_fps.max(1);
        let mut receiver = MediaReceiver::new(setup.media_id, fps, 0);
        // 与 Windows 控制端同样的取舍：host 的 capture→send 延迟（ffmpeg 子进程）可达 200ms+，
        // 按 capture_ts 判 deadline 会把视频/补丁全当过期丢掉；改用本地首片到达时刻，
        // 会话时钟仍用于每帧 e2e 统计。关键帧额外宽限 500ms（按需 IDR 可能晚到）。
        receiver.set_keyframe_grace_ms(500);
        receiver.set_capture_deadline(false);
        Self {
            target_fps: fps,
            receiver,
            clock: SessionClock::new(),
            feedback: FeedbackBuilder::new(setup.media_id),
            clock_seq: 0,
            next_feedback: Instant::now(),
            decoder: None,
            seen_key: false,
            last_key_request: None,
            last_late: 0,
            last_fec: 0,
            next_anchor_retry: Instant::now() + Duration::from_secs(2),
        }
    }

    fn now_us(&self, shared: &Shared) -> u64 {
        shared.clock.elapsed().as_micros() as u64
    }
    /// 控制消息分发；返回 Some 表示会话在这里结束。
    fn handle_control(
        &mut self,
        raw: &[u8],
        shared: &Arc<Shared>,
        tx: &Sender<Outbound>,
        managed: bool,
    ) -> Option<SessionEnd> {
        let message = match Message::decode(raw) {
            Ok(message) => message,
            Err(e) => {
                log::warn!("v2 控制消息解码失败，丢弃: {e}");
                return None;
            }
        };
        match message {
            Message::SessionEnded if managed => Some(SessionEnd::Ended),
            Message::Ping(ping) => {
                let pong = Message::Pong(lrc_proto::Pong { ts_ms: ping.ts_ms });
                let _ = tx.send(Outbound::Control(pong.encode()));
                None
            }
            Message::Pong(pong) => {
                shared.note_pong(pong.ts_ms);
                None
            }
            Message::HostCaps(host) => {
                let caps = NegotiatedCaps::intersect(crate::local_caps(), host);
                shared.set_caps(caps);
                log::debug!("v2 收到 HostCaps features=0x{:08x}", host.features);
                None
            }
            Message::MediaCaps(caps) => {
                log::debug!("v2 收到 Host MediaCaps max_fps={}", caps.max_fps);
                None
            }
            Message::ClockSync(response) => {
                let now_us = self.now_us(shared);
                if let Some(sample) = self.clock.note_response(&response, now_us) {
                    let offset = self.clock.offset_us();
                    self.receiver.set_clock_offset(offset);
                    let rtt_ms = u32::try_from(sample.rtt_us / 1000).unwrap_or(u32::MAX);
                    self.receiver.set_rtt_ms(rtt_ms);
                    log::debug!("v2 ClockSync offset={offset:?}us rtt={:.1}ms", sample.rtt_us as f64 / 1000.0);
                }
                None
            }
            Message::ServerHello(hello) => {
                self.note_geometry(hello.width, hello.height, shared, tx);
                None
            }
            Message::CaptureRect(rect) => {
                if rect.width > 0 && rect.height > 0 {
                    self.note_geometry(rect.width, rect.height, shared, tx);
                }
                None
            }
            Message::DisplayList(list) => {
                log::info!("v2 可用显示输出 {} 个", list.len());
                if managed && shared.set_display_list(&list).is_some() {
                    let outputs: String = list
                        .iter()
                        .map(|d| format!(" {}:{}x{}", d.index, d.width, d.height))
                        .collect();
                    println!("displays 0{outputs}");
                }
                None
            }
            Message::WindowList(list) => {
                log::info!("v2 可用窗口 {} 个", list.len());
                None
            }
            Message::Clipboard(_) => {
                log::debug!("v2 收到剪贴板（Linux 客户端暂未接）");
                None
            }
            Message::CursorPos(_) | Message::CursorShape(_) => None,
            other => {
                log::debug!("v2 忽略控制消息类型 {:#x}", other.msg_type());
                None
            }
        }
    }

    fn note_geometry(&mut self, width: u32, height: u32, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let changed = {
            let mut remote = lock(&shared.remote);
            if *remote != Some((width, height)) {
                *remote = Some((width, height));
                true
            } else {
                false
            }
        };
        if changed {
            log::info!("v2 帧空间变更 → {}x{}", width, height);
            // v2 没有 RequestFull：要关键帧重建基底。
            self.decoder = None;
            self.seen_key = false;
            self.request_keyframe(shared, tx, keyframe_reason::MODE_SWITCH);
        }
    }
    fn on_datagram(&mut self, data: &[u8], shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let kind = data.first().copied().unwrap_or(0);
        log::trace!("v2 数据报 kind=0x{kind:02x} len={}", data.len());
        match kind {
            datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH => {
                if let Ok(packet) = MediaPacket::decode(data) {
                    log::trace!(
                        "v2 kind=0x{:02x} frame={} frag={}/{} bytes={} caps_ts={}",
                        packet.kind,
                        packet.frame_id,
                        packet.frag_index,
                        packet.frag_count,
                        packet.frame_bytes,
                        packet.capture_ts_us
                    );
                    self.feedback.note_seen(packet.frame_id);
                    self.feedback.note_recv_packet(packet.frame_bytes, data.len());
                    self.feedback.note_send_ts_us(packet.send_ts_us, self.now_us(shared));
                }
                let now_us = self.now_us(shared);
                let events = self.receiver.push_datagram_at(data, now_us);
                for event in events {
                    self.on_event(event, shared, tx);
                }
            }
            datagram::MEDIA_FEC => {
                self.feedback.note_fec_packet(data.len());
                let now_us = self.now_us(shared);
                let events = self.receiver.push_datagram_at(data, now_us);
                for event in events {
                    self.on_event(event, shared, tx);
                }
            }
            datagram::MEDIA_FEEDBACK => {}
            other => log::debug!("v2 忽略媒体数据报 kind=0x{other:02x}"),
        }
    }

    fn on_event(&mut self, event: ReceiverEvent, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        match event {
            ReceiverEvent::CompletedVideo {
                frame_id,
                payload,
                key,
                anchor,
                capture_ts_us,
                send_ts_us: _,
            } => self.present_video(frame_id, &payload, key, anchor, capture_ts_us, shared, tx),
            ReceiverEvent::AssembledPatch { frame_id, blob, .. } => {
                self.apply_patch(frame_id, &blob, shared, tx);
            }
            ReceiverEvent::KeyframeNeeded { reason } => {
                if self.receiver.base_frame_id() == 0 {
                    log::debug!("v2 无基底，丢弃补丁帧且不请求关键帧");
                    return;
                }
                self.feedback.note_recovering(true);
                self.request_keyframe(shared, tx, reason);
            }
            ReceiverEvent::LateDrop { frame_id } => {
                log::debug!(
                    "v2 帧 {frame_id} 超过 deadline，丢弃（now_us={} offset={:?} deadline_ms={}）",
                    self.now_us(shared),
                    self.receiver.clock_offset_us(),
                    self.receiver.deadline_ms()
                );
                self.feedback.note_late_drop();
            }
            ReceiverEvent::Malformed => log::debug!("v2 媒体数据报非法，已丢弃"),
        }
    }
    /// 完整视频 AU → 解码 → 整帧覆盖画布（与 v1 handle_au 同一路径）。
    fn present_video(
        &mut self,
        frame_id: u32,
        payload: &[u8],
        key: bool,
        anchor: bool,
        capture_ts_us: u64,
        shared: &Arc<Shared>,
        tx: &Sender<Outbound>,
    ) {
        let Some((width, height)) = shared.remote_size() else {
            return;
        };
        if width == 0 || height == 0 {
            return;
        }
        let need_decoder = match &self.decoder {
            None => true,
            Some((codec, _)) => *codec != lrc_proto::codec_tag::H264 && key,
        };
        if need_decoder {
            let cfg = DecoderConfig {
                width,
                height,
                codec: String::from("h264"),
                ffmpeg_path: None,
            };
            match FfmpegDecoder::new(&cfg) {
                Ok(dec) => {
                    log::info!("v2 视频解码器已建立：{} {}x{}", cfg.codec, width, height);
                    self.decoder = Some((lrc_proto::codec_tag::H264, dec));
                    self.seen_key = false;
                }
                Err(e) => {
                    log::error!("v2 视频解码器创建失败: {e}");
                    self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                    return;
                }
            }
        }
        if !self.seen_key && !key {
            return;
        }
        let Some((_, dec)) = self.decoder.as_mut() else {
            return;
        };
        let started = Instant::now();
        match dec.decode(payload) {
            Ok(Some(bgra)) => {
                let need = width as usize * height as usize * 4;
                if bgra.len() < need {
                    log::warn!("v2 解码帧字节数不足: {} < {}", bgra.len(), need);
                    self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                    return;
                }
                if key {
                    self.seen_key = true;
                }
                let elapsed_us = started.elapsed().as_micros() as u64;
                shared.decode_us.fetch_add(elapsed_us, Ordering::Relaxed);
                shared.decode_n.fetch_add(1, Ordering::Relaxed);
                shared.video_frames.fetch_add(1, Ordering::Relaxed);
                shared.last_seq.store(frame_id, Ordering::Relaxed);
                self.feedback
                    .note_decode_ms(u32::try_from(elapsed_us / 1000).unwrap_or(u32::MAX));
                if !anchor {
                    shared.video_mode.store(true, Ordering::Relaxed);
                }
                shared.ensure_canvas(width, height);
                {
                    let mut canvas = lock(&shared.canvas);
                    canvas.bgra[..need].copy_from_slice(&bgra[..need]);
                    // 视频是整帧覆盖，没法局部推断
                    canvas.mark_full();
                }
                if let Some(e2e) = self.clock.e2e_ms(capture_ts_us, self.now_us(shared)) {
                    log::trace!("v2 frame={frame_id} e2e={e2e:.1}ms key={key} anchor={anchor}");
                }
                // 只有解码成功才推进基底（与本端画布内容保持一致）。
                self.receiver.set_base_frame_id(frame_id);
                self.receiver.note_applied(frame_id);
                self.feedback.note_applied(frame_id);
                if key {
                    self.feedback.note_keyframe_missing(false);
                }
                self.feedback.note_recovering(false);
            }
            Ok(None) => {
                if !self.seen_key {
                    self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                }
            }
            Err(e) => {
                log::warn!("v2 视频解码失败 frame={frame_id} key={key}: {e}");
                self.seen_key = false;
                self.decoder = None;
                self.feedback.note_recovering(true);
                self.request_keyframe(shared, tx, keyframe_reason::LOSS);
            }
        }
    }
    /// 补丁 blob → 64x64 tile 网格 → 画布（由 lrc-codec 逐块解码）。
    fn apply_patch(&mut self, frame_id: u32, blob: &[u8], shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let Some((width, height)) = shared.remote_size() else {
            return;
        };
        let Some(grid) = Grid::new(64, width, height) else {
            log::warn!("v2 补丁：画布尺寸非法 {width}x{height}");
            return;
        };
        let tiles = match decode_patch_blob(blob) {
            Ok(tiles) => tiles,
            Err(e) => {
                log::warn!("v2 补丁 blob 解析失败 frame={frame_id}: {e}");
                self.feedback.note_recovering(true);
                self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                return;
            }
        };
        shared.ensure_canvas(width, height);
        let mut canvas = lock(&shared.canvas);
        let stride = canvas.width as usize * 4;
        let mut ok = 0usize;
        let mut dirty: Option<DirtyRect> = None;
        for tile in &tiles {
            let Some(rect) = crate::block_rect(&grid, tile.idx, width, height) else {
                continue;
            };
            if tile.w != rect.w as u16 || tile.h != rect.h as u16 {
                log::debug!("v2 补丁 tile {} 尺寸与网格不一致，丢弃", tile.idx);
                continue;
            }
            let offset = rect.y as usize * stride + rect.x as usize * 4;
            if offset >= canvas.bgra.len() {
                continue;
            }
            match codec::decode_block(
                tile.codec,
                tile.data,
                rect.w,
                rect.h,
                &mut canvas.bgra[offset..],
                stride,
            ) {
                Ok(()) => {
                    ok += 1;
                    let r = DirtyRect {
                        x0: rect.x,
                        y0: rect.y,
                        x1: rect.x + rect.w,
                        y1: rect.y + rect.h,
                    };
                    dirty = Some(match dirty {
                        Some(prev) => prev.union(r),
                        None => r,
                    });
                }
                Err(e) => log::warn!("v2 补丁块解码失败 idx={}: {e}", tile.idx),
            }
        }
        let total = tiles.len();
        match dirty {
            Some(r) => canvas.mark(r),
            None => canvas.mark_full(),
        }
        drop(canvas);
        if ok == total {
            self.receiver.note_applied(frame_id);
            self.feedback.note_applied(frame_id);
            shared.v2_patch_frames.fetch_add(1, Ordering::Relaxed);
            log::trace!("v2 补丁 frame={frame_id} tile={ok} 已应用");
        } else {
            // 有 tile 解不出来就不确认这一帧：host 会重发脏 tile 快照。
            log::warn!("v2 补丁 frame={frame_id} 有 {} 个 tile 解码失败", total - ok);
            self.feedback.note_recovering(true);
            self.request_keyframe(shared, tx, keyframe_reason::LOSS);
        }
    }

    fn request_keyframe(&mut self, shared: &Arc<Shared>, tx: &Sender<Outbound>, reason: u8) {
        if !crate::keyframe_request_due(
            self.last_key_request,
            Instant::now(),
            crate::keyframe_min_interval(),
        ) {
            return;
        }
        self.last_key_request = Some(Instant::now());
        self.feedback.note_keyframe_missing(true);
        let req = KeyframeRequest {
            reason,
            base_frame_id: self.receiver.base_frame_id(),
        };
        if tx.send(Outbound::Control(Message::KeyframeRequest(req).encode())).is_ok() {
            shared.v2_keyframe_requests.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 每轮都要跑：过期帧清理、50ms feedback、30s 时钟探测。
    fn tick(&mut self, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let now_us = self.now_us(shared);
        let events = self.receiver.poll_expired(now_us);
        for event in events {
            self.on_event(event, shared, tx);
        }
        let late = self.receiver.late_drop();
        if late > self.last_late {
            let delta = late - self.last_late;
            for _ in 0..delta {
                self.feedback.note_late_drop();
            }
            shared.v2_late_drop.fetch_add(delta, Ordering::Relaxed);
            self.last_late = late;
        }
        let fec = self.receiver.fec_recovered();
        if fec > self.last_fec {
            let delta = fec - self.last_fec;
            self.feedback
                .note_fec_recovered(u32::try_from(delta).unwrap_or(u32::MAX));
            self.last_fec = fec;
        }
        shared.v2_fec_recovered.store(fec, Ordering::Relaxed);

        if self.clock.needs_probe(now_us) {
            self.clock_seq = self.clock_seq.wrapping_add(1);
            self.clock.note_request_sent(self.clock_seq, now_us);
            let req = Message::ClockSync(ClockSync::request(self.clock_seq, now_us));
            let _ = tx.send(Outbound::Control(req.encode()));
        }

        // 首帧 ANCHOR 在弱网上可能整帧丢失：2s 还没基底就主动要一次关键帧
        // （host 收到后补发 ANCHOR）。request_keyframe 自带限频，不会打风暴。
        if self.receiver.base_frame_id() == 0 && Instant::now() >= self.next_anchor_retry {
            self.next_anchor_retry = Instant::now() + Duration::from_secs(2);
            log::info!("v2: 2s 内仍未拿到补丁基底（ANCHOR 可能丢了）→ 请求关键帧");
            self.request_keyframe(shared, tx, keyframe_reason::MODE_SWITCH);
        }

        if Instant::now() < self.next_feedback {
            return;
        }
        self.next_feedback = Instant::now() + V2_FEEDBACK_INTERVAL;
        self.feedback.note_display_hz(V2_DISPLAY_HZ);
        self.feedback.note_target_fps(self.target_fps);
        if let Some(feedback) = self.feedback.build(now_us as i64 / 1000) {
            match feedback.encode() {
                Ok(bytes) => {
                    if shared.send_media(bytes) {
                        shared.v2_feedback_sent.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e) => log::warn!("v2 MediaFeedback 编码失败: {e}"),
            }
        }
    }
}
/// v2 会话主循环：控制消息优先交付，媒体数据报不阻塞控制（spec §5.3）。
pub(crate) fn session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    pending: Vec<Vec<u8>>,
    setup: V2Setup,
    managed: bool,
) -> SessionEnd {
    shared.set_proto(PROTO_VERSION_V2 as u64);
    shared.set_media_id(setup.media_id);
    let mut session = V2Session::new(&setup);
    let mut buf = Vec::with_capacity(256 * 1024);
    let mut pending: VecDeque<Vec<u8>> = pending.into();
    // v2 host 不发周期 Ping，静默判死只看"任何包都没有"且必须受管（与 Windows 控制端一致）。
    let mut last_packet = Instant::now();
    // 会话起点先要一次关键帧：host 可能正等客户端基底。
    session.request_keyframe(shared, tx, keyframe_reason::MODE_SWITCH);
    loop {
        if shared.quit.load(Ordering::Relaxed) {
            return SessionEnd::Quit;
        }
        if shared.ended.load(Ordering::Acquire) {
            return SessionEnd::Ended;
        }

        if let Some(raw) = pending.pop_front() {
            shared.recv_bytes.fetch_add(raw.len() as u64, Ordering::Relaxed);
            shared.note_recv(raw.len(), None);
            last_packet = Instant::now();
            if let Some(end) = session.handle_control(&raw, shared, tx, managed) {
                return end;
            }
            session.tick(shared, tx);
            continue;
        }

        // 到下一个 feedback 节拍前最多等 50ms（状态机不能空转）。
        let wait = session
            .next_feedback
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), crate::READ_POLL);
        match reader.recv_event(&mut buf, wait) {
            Ok(packet) => {
                if let Some(stats) = reader.udp_stats() {
                    shared.set_udp_stats(stats);
                }
                match packet {
                    Some(LinkPacket::Control) => {
                        shared.recv_bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
                        shared.note_recv(buf.len(), None);
                        last_packet = Instant::now();
                        if let Some(end) = session.handle_control(&buf, shared, tx, managed) {
                            return end;
                        }
                    }
                    Some(LinkPacket::Media(_)) => {
                        shared.recv_bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
                        last_packet = Instant::now();
                        session.on_datagram(&buf, shared, tx);
                    }
                    None => {}
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if shared.quit.load(Ordering::Relaxed) {
                    return SessionEnd::Quit;
                }
                return SessionEnd::Disconnected(format!("收包失败: {e}"));
            }
        }

        if managed && last_packet.elapsed() > Duration::from_secs(7) {
            shared.stalled.store(true, Ordering::Relaxed);
            return SessionEnd::Disconnected(String::from(
                "v2 链路 7s 无任何数据（对端可能已离线）",
            ));
        }
        session.tick(shared, tx);
    }
}
