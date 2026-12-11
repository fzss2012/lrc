//! v2 客户端媒体收包/重组/FEC（spec/REALTIME-MEDIA.md §5.4/§5.5/§7.1）。
//!
//! 纯逻辑：输入一个数据报字节切片 + 调用方注入的 client 单调微秒时间，输出
//! [`ReceiverEvent`]。上层负责：`CompletedVideo` 送解码器、`AssembledPatch` 合成到当前
//! 基底，解码/合成成功后调用 [`MediaReceiver::set_base_frame_id`] /
//! [`MediaReceiver::note_applied`]；`KeyframeNeeded` 转成 KeyframeRequest 控制消息。
//!
//! 约束（§5.4/§7.1）：
//! - 只保留 1 个未完成视频帧；新 frame_id 到达时丢弃更旧未完成帧，关键帧可额外保留 1 个；
//! - 分片按 index 放回；同帧所有分片的 frame_bytes/frag_count/fec_m/flags/base 必须一致；
//! - FEC 块内单丢片用 XOR parity 恢复，双丢片整帧丢弃；
//! - 补丁单独重组，base_frame_id 必须非 0 且等于当前基底，否则请求关键帧；
//! - 帧 deadline = `frame_deadline_ms(fps, rtt, jitter)`；超期计入 late_drop。

use std::time::Instant;

use lrc_proto::media::{
    classify_datagram, datagram, fec_block_count, fec_block_members, fec_parity_len, fec_recover,
    frame_deadline_ms, frame_id_newer, keyframe_reason, packet_flags, Datagram, FecPacket,
    MediaPacket,
};

/// 未完成补丁最多同时重组几个（补丁很小，留几个避免乱序丢包）。
const MAX_PENDING_PATCHES: usize = 4;
/// jitter EWMA 系数（与 feedback 的 delay_gradient 一致）。
const JITTER_ALPHA: f64 = 0.1;
/// jitter 上限 50ms（§7.1）。
const JITTER_CAP_MS: u32 = 50;
/// queue_ms EWMA 系数。
const QUEUE_ALPHA: f64 = 0.2;

/// 收包重组事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReceiverEvent {
    /// 视频帧收齐（或 FEC 恢复）后输出；上层解码成功后调用 `set_base_frame_id`。
    CompletedVideo {
        frame_id: u32,
        payload: Vec<u8>,
        key: bool,
        anchor: bool,
        capture_ts_us: u64,
        send_ts_us: u64,
    },
    /// 补丁帧收齐且 base 匹配当前基底。
    AssembledPatch {
        frame_id: u32,
        base_frame_id: u32,
        blob: Vec<u8>,
    },
    /// 需要向 host 请求关键帧（补丁 base 不匹配/无基底）。
    KeyframeNeeded { reason: u8 },
    /// 帧超过 deadline 被丢弃（§7.1）。
    LateDrop { frame_id: u32 },
    /// 非法/自相矛盾的数据报；已丢弃且不影响后续帧。
    Malformed,
}

/// 单个重组帧的插入结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeedOutcome {
    Accepted,
    Duplicate,
    Complete,
    Invalid,
}

/// 一个正在重组的媒体帧（视频/补丁共用）。
#[derive(Debug)]
struct FrameAssembly {
    kind: u8,
    flags: u8,
    frame_id: u32,
    base_frame_id: u32,
    frag_count: u16,
    frame_bytes: u32,
    fec_m: u16,
    capture_ts_us: u64,
    send_ts_us: u64,
    frags: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
    received: u16,
    recovered: u16,
    /// deadline 起点：有时钟 offset 时是 capture_ts 换算到 client 域的本地时刻，
    /// 否则是首片到达时刻。
    start_us: u64,
    first_arrival_us: u64,
}

impl FrameAssembly {
    fn new(packet: &MediaPacket<'_>, start_us: u64, now_us: u64) -> Self {
        Self {
            kind: packet.kind,
            flags: packet.flags,
            frame_id: packet.frame_id,
            base_frame_id: packet.base_frame_id,
            frag_count: packet.frag_count,
            frame_bytes: packet.frame_bytes,
            fec_m: packet.fec_m,
            capture_ts_us: packet.capture_ts_us,
            send_ts_us: packet.send_ts_us,
            frags: vec![None; usize::from(packet.frag_count)],
            parity: vec![None; usize::from(packet.fec_m)],
            received: 0,
            recovered: 0,
            start_us,
            first_arrival_us: now_us,
        }
    }

    fn key(&self) -> bool {
        self.flags & packet_flags::KEY != 0
    }

    fn anchor(&self) -> bool {
        self.flags & packet_flags::ANCHOR != 0
    }

    fn is_complete(&self) -> bool {
        self.received == self.frag_count
    }

    fn expired(&self, now_us: u64, deadline_ms: u32) -> bool {
        now_us.saturating_sub(self.start_us) > u64::from(deadline_ms) * 1000
    }

    /// 插入一个数据分片；同帧头字段不一致 → Invalid（整帧丢弃）。
    fn insert_data(&mut self, packet: &MediaPacket<'_>) -> FeedOutcome {
        if packet.kind != self.kind
            || packet.frame_id != self.frame_id
            || packet.frame_bytes != self.frame_bytes
            || packet.frag_count != self.frag_count
            || packet.fec_m != self.fec_m
            || packet.flags != self.flags
            || packet.base_frame_id != self.base_frame_id
        {
            return FeedOutcome::Invalid;
        }
        let index = usize::from(packet.frag_index);
        if index >= self.frags.len() {
            return FeedOutcome::Invalid;
        }
        if self.frags[index].is_some() {
            return FeedOutcome::Duplicate;
        }
        self.frags[index] = Some(packet.payload.to_vec());
        self.received = self.received.saturating_add(1);
        self.recover_available();
        if self.is_complete() {
            FeedOutcome::Complete
        } else {
            FeedOutcome::Accepted
        }
    }

    /// 插入一个 FEC parity 分片；头不一致/长度不合法 → Invalid。
    fn insert_parity(&mut self, fec: &FecPacket<'_>) -> FeedOutcome {
        if fec.media_kind != self.kind || fec.frame_id != self.frame_id || fec.fec_m != self.fec_m {
            return FeedOutcome::Invalid;
        }
        let parity_index = usize::from(fec.parity_index);
        if parity_index >= self.parity.len() {
            return FeedOutcome::Invalid;
        }
        let Some(expected_len) = fec_parity_len(
            self.frame_bytes,
            self.frag_count,
            self.fec_m,
            fec.parity_index,
        ) else {
            return FeedOutcome::Invalid;
        };
        if fec.payload.len() != expected_len
            || fec_block_count(self.frag_count, self.fec_m, fec.parity_index)
                != Some(fec.block_count)
        {
            return FeedOutcome::Invalid;
        }
        self.parity[parity_index] = Some(fec.payload.to_vec());
        self.recover_available();
        if self.is_complete() {
            FeedOutcome::Complete
        } else {
            FeedOutcome::Accepted
        }
    }

    /// 对每个「块内恰好缺 1 片」的 parity 做 XOR 恢复；返回本次恢复片数。
    fn recover_available(&mut self) -> u16 {
        if self.fec_m == 0 {
            return 0;
        }
        let mut recovered_now = 0u16;
        for parity_index in 0..self.fec_m {
            let Some(parity) = self.parity[usize::from(parity_index)].clone() else {
                continue;
            };
            let members = fec_block_members(self.frag_count, self.fec_m, parity_index);
            let missing: Vec<u16> = members
                .iter()
                .copied()
                .filter(|index| self.frags[usize::from(*index)].is_none())
                .collect();
            if missing.len() != 1 {
                continue;
            }
            let missing_index = missing[0];
            let recovered = {
                let present: Vec<(u16, &[u8])> = members
                    .iter()
                    .filter_map(|index| {
                        if *index == missing_index {
                            return None;
                        }
                        self.frags[usize::from(*index)]
                            .as_deref()
                            .map(|data| (*index, data))
                    })
                    .collect();
                fec_recover(
                    &parity,
                    self.frame_bytes,
                    self.frag_count,
                    self.fec_m,
                    parity_index,
                    &present,
                    missing_index,
                )
            };
            if let Some(data) = recovered {
                self.frags[usize::from(missing_index)] = Some(data);
                self.received = self.received.saturating_add(1);
                self.recovered = self.recovered.saturating_add(1);
                recovered_now = recovered_now.saturating_add(1);
            }
        }
        recovered_now
    }

    fn assemble(&self) -> Option<Vec<u8>> {
        let mut payload = Vec::with_capacity(self.frame_bytes as usize);
        for frag in &self.frags {
            payload.extend_from_slice(frag.as_deref()?);
        }
        if payload.len() != self.frame_bytes as usize {
            return None;
        }
        Some(payload)
    }
}

/// delay gradient → jitter 估计（§7.1：jitter_ms = ewma(|gradient|)/1000，上限 50ms）。
#[derive(Debug, Default)]
struct JitterTracker {
    last_send_us: Option<u64>,
    last_arrival_us: Option<u64>,
    gradient_ewma_us: f64,
}

impl JitterTracker {
    fn note(&mut self, send_ts_us: u64, arrival_us: u64) {
        if let (Some(last_send), Some(last_arrival)) = (self.last_send_us, self.last_arrival_us) {
            if send_ts_us >= last_send && arrival_us >= last_arrival {
                let gradient = (arrival_us - last_arrival) as f64 - (send_ts_us - last_send) as f64;
                self.gradient_ewma_us =
                    self.gradient_ewma_us * (1.0 - JITTER_ALPHA) + gradient * JITTER_ALPHA;
            }
        }
        self.last_send_us = Some(send_ts_us);
        self.last_arrival_us = Some(arrival_us);
    }

    fn jitter_ms(&self) -> u32 {
        (self.gradient_ewma_us.abs() / 1000.0)
            .round()
            .min(f64::from(JITTER_CAP_MS)) as u32
    }
}

/// parity 先于数据分片到达时的暂存（网络乱序）；建帧时挂回。
#[derive(Debug)]
struct OrphanFec {
    media_kind: u8,
    frame_id: u32,
    block_start: u16,
    block_count: u16,
    parity_index: u16,
    fec_m: u16,
    send_ts_us: u64,
    payload: Vec<u8>,
}

/// 暂存 parity 上限（一帧最多 256 块，防止弱网乱序时无界占用）。
const MAX_ORPHAN_FEC: usize = 256;

/// 客户端媒体收包重组器（latest-wins + FEC + deadline）。
#[derive(Debug)]
pub struct MediaReceiver {
    media_id: u32,
    fps: u16,
    rtt_ms: u32,
    /// 关键帧额外宽限（毫秒）：host 侧按需 IDR 可能因编码器启动/重配晚到，
    /// 无基底时丢掉它会让客户端陷入 KeyframeRequest 循环；P 帧不受影响。
    keyframe_grace_ms: u32,
    /// deadline 是否用 capture_ts（跨机时钟）而不是本地首片到达时刻。
    /// host 编码管线延迟远大于网络 deadline 时应关掉，否则所有帧都会被判过期。
    capture_deadline: bool,
    /// 已经报过 LateDrop 的 frame_id（同一帧的后续分片不再重复计数）。
    late_dropped_frame: Option<u32>,
    clock_offset_us: Option<i64>,
    base_frame_id: u32,
    applied_frame_id: Option<u32>,
    highest_seen: u32,
    video: Option<FrameAssembly>,
    held_key: Option<FrameAssembly>,
    patches: Vec<FrameAssembly>,
    orphan_fec: Vec<OrphanFec>,
    jitter: JitterTracker,
    recv_bytes: u64,
    recv_frames: u64,
    patch_frames: u64,
    late_drop: u64,
    fec_recovered: u64,
    dropped_incomplete: u64,
    queue_ms_ewma: f64,
    queue_samples: u64,
    started: Instant,
    last_now_us: u64,
}

impl MediaReceiver {
    /// `fps` 用于 deadline；`rtt_ms` 来自会话时钟/CC，jitter 由收包间隔自动估计。
    pub fn new(media_id: u32, fps: u16, rtt_ms: u32) -> Self {
        Self {
            media_id: media_id.max(1),
            fps: fps.max(1),
            rtt_ms,
            keyframe_grace_ms: 0,
            capture_deadline: true,
            late_dropped_frame: None,
            clock_offset_us: None,
            base_frame_id: 0,
            applied_frame_id: None,
            highest_seen: 0,
            video: None,
            held_key: None,
            patches: Vec::new(),
            orphan_fec: Vec::new(),
            jitter: JitterTracker::default(),
            recv_bytes: 0,
            recv_frames: 0,
            patch_frames: 0,
            late_drop: 0,
            fec_recovered: 0,
            dropped_incomplete: 0,
            queue_ms_ewma: 0.0,
            queue_samples: 0,
            started: Instant::now(),
            last_now_us: 0,
        }
    }

    /// 生产路径入口：用内部单调时钟（相对 `new()` 的微秒）。单测请用
    /// [`Self::push_datagram_at`] 注入时间。
    pub fn push_datagram(&mut self, datagram: &[u8]) -> Vec<ReceiverEvent> {
        let now_us = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.push_datagram_at(datagram, now_us)
    }

    /// 注入时间的数据报入口。先检查过期帧（可产生 `LateDrop`），再处理本包。
    pub fn push_datagram_at(&mut self, datagram: &[u8], now_us: u64) -> Vec<ReceiverEvent> {
        let now_us = now_us.max(self.last_now_us);
        self.last_now_us = now_us;
        let mut events = self.expire(now_us);
        match classify_datagram(datagram) {
            Datagram::Media(packet) => {
                if let Some(event) = self.on_media(&packet, now_us) {
                    events.push(event);
                }
            }
            Datagram::Fec(fec) => {
                if let Some(event) = self.on_fec(&fec, now_us) {
                    events.push(event);
                }
            }
            // 控制/feedback 不是本模块的输入；未知/非法媒体包才报 Malformed。
            Datagram::Control(_) | Datagram::Feedback(_) => {}
            Datagram::Ignore(_) => events.push(ReceiverEvent::Malformed),
        }
        events
    }

    /// 周期性 tick 用：检查所有未完成帧是否超过 deadline（无新包时也要丢）。
    pub fn poll_expired(&mut self, now_us: u64) -> Vec<ReceiverEvent> {
        let now_us = now_us.max(self.last_now_us);
        self.last_now_us = now_us;
        self.expire(now_us)
    }

    fn on_media(&mut self, packet: &MediaPacket<'_>, now_us: u64) -> Option<ReceiverEvent> {
        if packet.media_id != self.media_id {
            return Some(ReceiverEvent::Malformed);
        }
        self.jitter.note(packet.send_ts_us, now_us);
        self.recv_bytes = self.recv_bytes.saturating_add(packet.payload.len() as u64);
        let event = match packet.kind {
            datagram::MEDIA_VIDEO => self.on_video(packet, now_us),
            datagram::MEDIA_PATCH => self.on_patch(packet, now_us),
            _ => Some(ReceiverEvent::Malformed),
        };
        // highest_seen 在路由之后更新，路由里用它判断“旧帧”。
        self.note_highest(packet.frame_id);
        event
    }

    fn on_video(&mut self, packet: &MediaPacket<'_>, now_us: u64) -> Option<ReceiverEvent> {
        if self.is_stale(packet.frame_id) {
            return None;
        }
        if self
            .video
            .as_ref()
            .is_some_and(|assembly| assembly.frame_id == packet.frame_id)
        {
            return self.feed_video(packet, now_us, false);
        }
        if self
            .held_key
            .as_ref()
            .is_some_and(|assembly| assembly.frame_id == packet.frame_id)
        {
            return self.feed_video(packet, now_us, true);
        }
        // 没有未完成帧能接住它：比 highest_seen 旧的是乱序/已丢弃帧。
        if self.highest_seen != 0 && !frame_id_newer(packet.frame_id, self.highest_seen) {
            return None;
        }
        if let Some(current) = self.video.take() {
            self.retire_incomplete(current);
        }
        self.start_video(packet, now_us)
    }

    /// 旧未完成帧被新 frame_id 顶掉：关键帧保留 1 个，其余直接丢。
    fn retire_incomplete(&mut self, assembly: FrameAssembly) {
        if assembly.key() {
            let replace = self.held_key.as_ref().map_or(true, |held| {
                frame_id_newer(assembly.frame_id, held.frame_id)
            });
            if replace {
                // 额外保留的关键帧只在收满/deadline 时离开；被更新的关键帧替代时计丢。
                if self.held_key.replace(assembly).is_some() {
                    self.dropped_incomplete = self.dropped_incomplete.saturating_add(1);
                }
                return;
            }
        }
        self.dropped_incomplete = self.dropped_incomplete.saturating_add(1);
    }

    fn start_video(&mut self, packet: &MediaPacket<'_>, now_us: u64) -> Option<ReceiverEvent> {
        let start_us = self.frame_start_us(packet.capture_ts_us, now_us);
        if now_us.saturating_sub(start_us) > self.deadline_for(packet.is_key()) {
            return self.late_frame(packet.frame_id);
        }
        let mut assembly = FrameAssembly::new(packet, start_us, now_us);
        if assembly.insert_data(packet) == FeedOutcome::Invalid {
            return Some(ReceiverEvent::Malformed);
        }
        let recovered = self.attach_orphan_fec(&mut assembly);
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered));
        if assembly.is_complete() {
            self.finish_video(assembly, now_us)
        } else {
            self.video = Some(assembly);
            None
        }
    }

    fn feed_video(
        &mut self,
        packet: &MediaPacket<'_>,
        now_us: u64,
        held: bool,
    ) -> Option<ReceiverEvent> {
        let (outcome, recovered_now) = {
            let assembly = if held {
                self.held_key.as_mut()
            } else {
                self.video.as_mut()
            };
            let assembly = assembly.expect("assembly exists");
            let before = assembly.recovered;
            let outcome = assembly.insert_data(packet);
            (outcome, assembly.recovered.saturating_sub(before))
        };
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered_now));
        match outcome {
            FeedOutcome::Complete => {
                let assembly = if held {
                    self.held_key.take()
                } else {
                    self.video.take()
                };
                self.finish_video(assembly.expect("complete assembly"), now_us)
            }
            FeedOutcome::Invalid => {
                if held {
                    self.held_key = None;
                } else {
                    self.video = None;
                }
                Some(ReceiverEvent::Malformed)
            }
            _ => None,
        }
    }

    fn finish_video(&mut self, assembly: FrameAssembly, now_us: u64) -> Option<ReceiverEvent> {
        if now_us.saturating_sub(assembly.start_us) > self.deadline_for(assembly.key()) {
            self.late_drop = self.late_drop.saturating_add(1);
            return Some(ReceiverEvent::LateDrop {
                frame_id: assembly.frame_id,
            });
        }
        let Some(payload) = assembly.assemble() else {
            return Some(ReceiverEvent::Malformed);
        };
        let queue_ms = now_us.saturating_sub(assembly.first_arrival_us) as f64 / 1000.0;
        self.queue_ms_ewma = if self.queue_samples == 0 {
            queue_ms
        } else {
            self.queue_ms_ewma * (1.0 - QUEUE_ALPHA) + queue_ms * QUEUE_ALPHA
        };
        self.queue_samples = self.queue_samples.saturating_add(1);
        self.recv_frames = self.recv_frames.saturating_add(1);
        Some(ReceiverEvent::CompletedVideo {
            frame_id: assembly.frame_id,
            payload,
            key: assembly.key(),
            anchor: assembly.anchor(),
            capture_ts_us: assembly.capture_ts_us,
            send_ts_us: assembly.send_ts_us,
        })
    }

    fn on_patch(&mut self, packet: &MediaPacket<'_>, now_us: u64) -> Option<ReceiverEvent> {
        if self.is_stale(packet.frame_id) {
            return None;
        }
        if let Some(index) = self
            .patches
            .iter()
            .position(|assembly| assembly.frame_id == packet.frame_id)
        {
            return self.feed_patch(index, packet);
        }
        let start_us = self.frame_start_us(packet.capture_ts_us, now_us);
        if now_us.saturating_sub(start_us) > self.deadline_us() {
            return self.late_frame(packet.frame_id);
        }
        if self.patches.len() >= MAX_PENDING_PATCHES {
            self.patches.remove(0);
        }
        let mut assembly = FrameAssembly::new(packet, start_us, now_us);
        if assembly.insert_data(packet) == FeedOutcome::Invalid {
            return Some(ReceiverEvent::Malformed);
        }
        let recovered = self.attach_orphan_fec(&mut assembly);
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered));
        if assembly.is_complete() {
            self.finish_patch(assembly)
        } else {
            self.patches.push(assembly);
            None
        }
    }

    fn feed_patch(&mut self, index: usize, packet: &MediaPacket<'_>) -> Option<ReceiverEvent> {
        let (outcome, recovered_now) = {
            let assembly = &mut self.patches[index];
            let before = assembly.recovered;
            let outcome = assembly.insert_data(packet);
            (outcome, assembly.recovered.saturating_sub(before))
        };
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered_now));
        match outcome {
            FeedOutcome::Complete => {
                let assembly = self.patches.remove(index);
                self.finish_patch(assembly)
            }
            FeedOutcome::Invalid => {
                self.patches.remove(index);
                Some(ReceiverEvent::Malformed)
            }
            _ => None,
        }
    }

    fn finish_patch(&mut self, assembly: FrameAssembly) -> Option<ReceiverEvent> {
        let Some(blob) = assembly.assemble() else {
            return Some(ReceiverEvent::Malformed);
        };
        if self.base_frame_id == 0 {
            // 首帧 ANCHOR 还没解出来：补丁先丢弃，不主动要关键帧（避免握手期
            // ANCHOR/补丁互相触发）。首帧由会话起点或视频恢复路径负责。
            return None;
        }
        if assembly.base_frame_id != self.base_frame_id {
            // 旧基底的补丁是过期数据（host 可能在切换基底时有在途包），丢弃即可；
            // 只有补丁 base 比当前基底更新，才说明客户端漏了 ANCHOR，需要请求关键帧。
            if frame_id_newer(assembly.base_frame_id, self.base_frame_id) {
                return Some(ReceiverEvent::KeyframeNeeded {
                    reason: keyframe_reason::LOSS,
                });
            }
            return None;
        }
        if self.is_stale(assembly.frame_id) {
            return None;
        }
        self.patch_frames = self.patch_frames.saturating_add(1);
        Some(ReceiverEvent::AssembledPatch {
            frame_id: assembly.frame_id,
            base_frame_id: assembly.base_frame_id,
            blob,
        })
    }

    fn on_fec(&mut self, fec: &FecPacket<'_>, now_us: u64) -> Option<ReceiverEvent> {
        if fec.media_id != self.media_id {
            return Some(ReceiverEvent::Malformed);
        }
        match fec.media_kind {
            datagram::MEDIA_VIDEO => {
                if self
                    .video
                    .as_ref()
                    .is_some_and(|assembly| assembly.frame_id == fec.frame_id)
                {
                    return self.feed_video_fec(fec, now_us, false);
                }
                if self
                    .held_key
                    .as_ref()
                    .is_some_and(|assembly| assembly.frame_id == fec.frame_id)
                {
                    return self.feed_video_fec(fec, now_us, true);
                }
                // 对应数据帧还没开始（parity 乱序先到）→ 暂存；过旧直接丢。
                if self.highest_seen != 0 && !frame_id_newer(fec.frame_id, self.highest_seen) {
                    return None;
                }
                self.remember_orphan_fec(fec);
                None
            }
            datagram::MEDIA_PATCH => {
                if let Some(index) = self
                    .patches
                    .iter()
                    .position(|assembly| assembly.frame_id == fec.frame_id)
                {
                    return self.feed_patch_fec(index, fec);
                }
                if self.is_stale(fec.frame_id) {
                    return None;
                }
                self.remember_orphan_fec(fec);
                None
            }
            _ => Some(ReceiverEvent::Malformed),
        }
    }

    fn feed_video_fec(
        &mut self,
        fec: &FecPacket<'_>,
        now_us: u64,
        held: bool,
    ) -> Option<ReceiverEvent> {
        let (outcome, recovered_now) = {
            let assembly = if held {
                self.held_key.as_mut()
            } else {
                self.video.as_mut()
            };
            let assembly = assembly.expect("assembly exists");
            let before = assembly.recovered;
            let outcome = assembly.insert_parity(fec);
            (outcome, assembly.recovered.saturating_sub(before))
        };
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered_now));
        match outcome {
            FeedOutcome::Complete => {
                let assembly = if held {
                    self.held_key.take()
                } else {
                    self.video.take()
                };
                self.finish_video(assembly.expect("complete assembly"), now_us)
            }
            // §5.5：非法/不一致 FEC 包只丢该包，不影响数据帧重组。
            FeedOutcome::Invalid => Some(ReceiverEvent::Malformed),
            _ => None,
        }
    }

    fn feed_patch_fec(&mut self, index: usize, fec: &FecPacket<'_>) -> Option<ReceiverEvent> {
        let (outcome, recovered_now) = {
            let assembly = &mut self.patches[index];
            let before = assembly.recovered;
            let outcome = assembly.insert_parity(fec);
            (outcome, assembly.recovered.saturating_sub(before))
        };
        self.fec_recovered = self.fec_recovered.saturating_add(u64::from(recovered_now));
        match outcome {
            FeedOutcome::Complete => {
                let assembly = self.patches.remove(index);
                self.finish_patch(assembly)
            }
            // §5.5：非法/不一致 FEC 包只丢该包，不影响补丁重组。
            FeedOutcome::Invalid => Some(ReceiverEvent::Malformed),
            _ => None,
        }
    }

    /// 把暂存的、属于该帧的 parity 挂回新 assembly；返回恢复片数。
    fn attach_orphan_fec(&mut self, assembly: &mut FrameAssembly) -> u16 {
        let mut recovered = 0u16;
        let mut index = 0;
        while index < self.orphan_fec.len() {
            let matching = {
                let orphan = &self.orphan_fec[index];
                orphan.media_kind == assembly.kind && orphan.frame_id == assembly.frame_id
            };
            if !matching {
                index += 1;
                continue;
            }
            let orphan = self.orphan_fec.remove(index);
            let fec = FecPacket {
                kind: datagram::MEDIA_FEC,
                media_kind: orphan.media_kind,
                media_id: self.media_id,
                frame_id: orphan.frame_id,
                block_start: orphan.block_start,
                block_count: orphan.block_count,
                parity_index: orphan.parity_index,
                fec_m: orphan.fec_m,
                send_ts_us: orphan.send_ts_us,
                payload: &orphan.payload,
            };
            let before = assembly.recovered;
            let _ = assembly.insert_parity(&fec);
            recovered = recovered.saturating_add(assembly.recovered.saturating_sub(before));
        }
        recovered
    }

    /// 没有可挂载 assembly 的 parity 先暂存（可能只是乱序，数据片随后到）。
    fn remember_orphan_fec(&mut self, fec: &FecPacket<'_>) {
        if self.orphan_fec.len() >= MAX_ORPHAN_FEC {
            self.orphan_fec.remove(0);
        }
        self.orphan_fec.push(OrphanFec {
            media_kind: fec.media_kind,
            frame_id: fec.frame_id,
            block_start: fec.block_start,
            block_count: fec.block_count,
            parity_index: fec.parity_index,
            fec_m: fec.fec_m,
            send_ts_us: fec.send_ts_us,
            payload: fec.payload.to_vec(),
        });
    }

    fn expire(&mut self, now_us: u64) -> Vec<ReceiverEvent> {
        let deadline_ms = self.deadline_ms();
        let mut events = Vec::new();
        // 关键帧用宽限 deadline：按需 IDR 可能因 host 编码器启动晚到。
        if self.video.as_ref().is_some_and(|assembly| {
            assembly.expired(
                now_us,
                deadline_ms.saturating_add(if assembly.key() {
                    self.keyframe_grace_ms
                } else {
                    0
                }),
            )
        }) {
            if let Some(assembly) = self.video.take() {
                self.late_drop = self.late_drop.saturating_add(1);
                events.push(ReceiverEvent::LateDrop {
                    frame_id: assembly.frame_id,
                });
            }
        }
        if self.held_key.as_ref().is_some_and(|assembly| {
            assembly.expired(
                now_us,
                deadline_ms.saturating_add(if assembly.key() {
                    self.keyframe_grace_ms
                } else {
                    0
                }),
            )
        }) {
            if let Some(assembly) = self.held_key.take() {
                self.late_drop = self.late_drop.saturating_add(1);
                events.push(ReceiverEvent::LateDrop {
                    frame_id: assembly.frame_id,
                });
            }
        }
        let mut index = 0;
        while index < self.patches.len() {
            if self.patches[index].expired(now_us, deadline_ms) {
                let assembly = self.patches.remove(index);
                self.late_drop = self.late_drop.saturating_add(1);
                events.push(ReceiverEvent::LateDrop {
                    frame_id: assembly.frame_id,
                });
            } else {
                index += 1;
            }
        }
        events
    }

    fn note_highest(&mut self, frame_id: u32) {
        if frame_id != 0 && (self.highest_seen == 0 || frame_id_newer(frame_id, self.highest_seen))
        {
            self.highest_seen = frame_id;
        }
    }

    /// 已应用（解码/合成成功）过的最大 frame_id；更旧的帧不再重组。
    fn is_stale(&self, frame_id: u32) -> bool {
        self.applied_frame_id
            .is_some_and(|applied| !frame_id_newer(frame_id, applied))
    }

    /// 帧 deadline 起点：校准时用 capture_ts 换算到 client 域，未校准时用首片到达时刻。
    fn frame_start_us(&self, capture_ts_us: u64, now_us: u64) -> u64 {
        if !self.capture_deadline {
            return now_us;
        }
        if let Some(offset_us) = self.clock_offset_us {
            let client_capture = i128::from(capture_ts_us) - i128::from(offset_us);
            if client_capture >= 0 {
                return (client_capture as u64).min(now_us);
            }
        }
        now_us
    }

    fn deadline_us(&self) -> u64 {
        u64::from(self.deadline_ms()) * 1000
    }

    /// 关键帧额外宽限（无基底/恢复时仍值得应用），P 帧保持严格 deadline。
    fn deadline_for(&self, key: bool) -> u64 {
        let ms = if key {
            self.deadline_ms().saturating_add(self.keyframe_grace_ms)
        } else {
            self.deadline_ms()
        };
        u64::from(ms) * 1000
    }

    // ------------------------------------------------------------ 公共状态/统计

    pub fn media_id(&self) -> u32 {
        self.media_id
    }

    pub fn fps(&self) -> u16 {
        self.fps
    }

    pub fn rtt_ms(&self) -> u32 {
        self.rtt_ms
    }

    /// CC/会话时钟更新 RTT 后同步 deadline。
    pub fn set_rtt_ms(&mut self, rtt_ms: u32) {
        self.rtt_ms = rtt_ms;
    }

    /// 当前帧 deadline（毫秒）：max(2×帧间隔, 40 + rtt/2 + jitter)，jitter≤50ms。
    pub fn deadline_ms(&self) -> u32 {
        frame_deadline_ms(self.fps, self.rtt_ms, self.jitter.jitter_ms())
    }

    pub fn jitter_ms(&self) -> u32 {
        self.jitter.jitter_ms()
    }

    /// 会话时钟 offset（host - client）；`Some` 时 deadline 用 capture_ts 换算。
    pub fn set_clock_offset(&mut self, offset_us: Option<i64>) {
        self.clock_offset_us = offset_us;
    }

    pub fn clock_offset_us(&self) -> Option<i64> {
        self.clock_offset_us
    }

    /// 关键帧额外宽限（毫秒）：0 = 严格 deadline（默认，保持纯逻辑单测语义）。
    pub fn set_keyframe_grace_ms(&mut self, grace_ms: u32) {
        self.keyframe_grace_ms = grace_ms;
    }

    /// deadline 基准：true = capture_ts 换算到 client 域（规范默认）；
    /// false = 本地首片到达时刻（host 编码管线延迟高时的兜底，latest-wins 仍生效）。
    pub fn set_capture_deadline(&mut self, enabled: bool) {
        self.capture_deadline = enabled;
    }

    /// 同一帧只报一次 LateDrop，避免过期帧的每个后续分片都重复计数。
    fn late_frame(&mut self, frame_id: u32) -> Option<ReceiverEvent> {
        if self.late_dropped_frame == Some(frame_id) {
            return None;
        }
        self.late_dropped_frame = Some(frame_id);
        self.late_drop = self.late_drop.saturating_add(1);
        Some(ReceiverEvent::LateDrop { frame_id })
    }

    /// 上层在视频帧/ANCHOR 解码成功后设置当前基底；补丁 base 必须等于它。
    pub fn set_base_frame_id(&mut self, frame_id: u32) {
        self.base_frame_id = frame_id;
    }

    pub fn base_frame_id(&self) -> u32 {
        self.base_frame_id
    }

    /// 上层在视频/补丁**应用成功**后调用；feedback 的 `frame_id` 用它。
    pub fn note_applied(&mut self, frame_id: u32) {
        if frame_id == 0 {
            return;
        }
        if self
            .applied_frame_id
            .map_or(true, |applied| frame_id_newer(frame_id, applied))
        {
            self.applied_frame_id = Some(frame_id);
        }
        self.note_highest(frame_id);
    }

    pub fn applied_frame_id(&self) -> Option<u32> {
        self.applied_frame_id
    }

    pub fn highest_seen(&self) -> u32 {
        self.highest_seen
    }

    /// 累计接收的媒体载荷字节（不含 FEC parity/头）。
    pub fn recv_bytes(&self) -> u64 {
        self.recv_bytes
    }

    /// 完整视频帧数（fps_recv）。
    pub fn recv_frames(&self) -> u64 {
        self.recv_frames
    }

    /// 完整补丁帧数。
    pub fn patch_frames(&self) -> u64 {
        self.patch_frames
    }

    /// 因 deadline 丢弃的帧数（含视频与补丁）。
    pub fn late_drop(&self) -> u64 {
        self.late_drop
    }

    /// FEC 恢复的分片总数（不是帧数）。
    pub fn fec_recovered(&self) -> u64 {
        self.fec_recovered
    }

    /// latest-wins 丢掉的未完成帧数（非 deadline 丢帧）。
    pub fn dropped_incomplete(&self) -> u64 {
        self.dropped_incomplete
    }

    /// 完成帧的入队年龄 EWMA（毫秒）：完成时刻 - 首片到达时刻。
    pub fn queue_ms(&self) -> f64 {
        self.queue_ms_ewma
    }

    /// 新会话/重连：清空重组状态、统计与时钟校准，保留构造参数。
    pub fn reset(&mut self) {
        self.clock_offset_us = None;
        self.late_dropped_frame = None;
        self.base_frame_id = 0;
        self.applied_frame_id = None;
        self.highest_seen = 0;
        self.video = None;
        self.held_key = None;
        self.patches.clear();
        self.orphan_fec.clear();
        self.jitter = JitterTracker::default();
        self.recv_bytes = 0;
        self.recv_frames = 0;
        self.patch_frames = 0;
        self.late_drop = 0;
        self.fec_recovered = 0;
        self.dropped_incomplete = 0;
        self.queue_ms_ewma = 0.0;
        self.queue_samples = 0;
        self.last_now_us = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::media::{fec_block_count, fec_build_parity, frag_count_for, MEDIA_PAYLOAD_MAX};

    const MEDIA_ID: u32 = 7;

    fn payload_of(len: usize) -> Vec<u8> {
        (0..len).map(|index| (index % 251) as u8).collect()
    }

    fn video_datagrams(frame_id: u32, flags: u8, payload: &[u8], fec_m: u16) -> Vec<Vec<u8>> {
        let frame_bytes = payload.len() as u32;
        let frag_count = frag_count_for(frame_bytes).expect("frag count");
        (0..frag_count)
            .map(|frag_index| {
                let start = usize::from(frag_index) * MEDIA_PAYLOAD_MAX;
                let end = (start + MEDIA_PAYLOAD_MAX).min(payload.len());
                MediaPacket {
                    kind: datagram::MEDIA_VIDEO,
                    flags,
                    media_id: MEDIA_ID,
                    frame_id,
                    base_frame_id: 0,
                    frag_index,
                    frag_count,
                    frame_bytes,
                    capture_ts_us: 1_000_000,
                    send_ts_us: 1_000_000,
                    fec_m,
                    payload: &payload[start..end],
                }
                .encode()
                .expect("encode video")
            })
            .collect()
    }

    fn patch_datagrams(frame_id: u32, base_frame_id: u32, blob: &[u8]) -> Vec<Vec<u8>> {
        let frame_bytes = blob.len() as u32;
        let frag_count = frag_count_for(frame_bytes).expect("frag count");
        (0..frag_count)
            .map(|frag_index| {
                let start = usize::from(frag_index) * MEDIA_PAYLOAD_MAX;
                let end = (start + MEDIA_PAYLOAD_MAX).min(blob.len());
                MediaPacket {
                    kind: datagram::MEDIA_PATCH,
                    flags: 0,
                    media_id: MEDIA_ID,
                    frame_id,
                    base_frame_id,
                    frag_index,
                    frag_count,
                    frame_bytes,
                    capture_ts_us: 1_000_000,
                    send_ts_us: 1_000_000,
                    fec_m: 0,
                    payload: &blob[start..end],
                }
                .encode()
                .expect("encode patch")
            })
            .collect()
    }

    fn fec_datagrams(frame_id: u32, payload: &[u8], fec_m: u16) -> Vec<Vec<u8>> {
        let frame_bytes = payload.len() as u32;
        let frag_count = frag_count_for(frame_bytes).expect("frag count");
        (0..fec_m)
            .map(|parity_index| {
                let parity =
                    fec_build_parity(payload, frame_bytes, frag_count, fec_m, parity_index)
                        .expect("parity");
                let block_count =
                    fec_block_count(frag_count, fec_m, parity_index).expect("block count");
                FecPacket {
                    kind: datagram::MEDIA_FEC,
                    media_kind: datagram::MEDIA_VIDEO,
                    media_id: MEDIA_ID,
                    frame_id,
                    block_start: parity_index,
                    block_count,
                    parity_index,
                    fec_m,
                    send_ts_us: 1_000_000,
                    payload: &parity,
                }
                .encode()
                .expect("encode fec")
            })
            .collect()
    }

    #[test]
    fn out_of_order_fragments_complete_video() {
        let payload = payload_of(3 * MEDIA_PAYLOAD_MAX + 37);
        let packets = video_datagrams(10, packet_flags::KEY, &payload, 0);
        assert_eq!(packets.len(), 4);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert!(receiver.push_datagram_at(&packets[0], 10_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[2], 20_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[1], 30_000).is_empty());
        let events = receiver.push_datagram_at(&packets[3], 40_000);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ReceiverEvent::CompletedVideo {
                frame_id,
                payload: got,
                key,
                anchor,
                capture_ts_us,
                send_ts_us,
            } => {
                assert_eq!(*frame_id, 10);
                assert_eq!(got, &payload);
                assert!(*key);
                assert!(!*anchor);
                assert_eq!(*capture_ts_us, 1_000_000);
                assert_eq!(*send_ts_us, 1_000_000);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(receiver.recv_frames(), 1);
        assert_eq!(receiver.recv_bytes(), payload.len() as u64);
        assert_eq!(receiver.highest_seen(), 10);
        assert!(receiver.queue_ms() > 0.0);
    }

    #[test]
    fn fec_recovers_single_lost_fragment() {
        let payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(11, 0, &payload, 2);
        let parity = fec_datagrams(11, &payload, 2);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert!(receiver.push_datagram_at(&packets[0], 10_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[2], 20_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[3], 30_000).is_empty());
        assert_eq!(receiver.fec_recovered(), 0);
        // parity 块 1 覆盖 {1,3}：3 已到、1 丢失 → XOR 恢复 1。
        let events = receiver.push_datagram_at(&parity[1], 40_000);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ReceiverEvent::CompletedVideo { payload: got, .. } => assert_eq!(got, &payload),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(receiver.fec_recovered(), 1);
        assert_eq!(receiver.recv_frames(), 1);
    }

    #[test]
    fn two_lost_fragments_in_one_block_are_not_recoverable() {
        let payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(12, 0, &payload, 2);
        let parity = fec_datagrams(12, &payload, 2);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert!(receiver.push_datagram_at(&packets[1], 10_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[3], 20_000).is_empty());
        // 块 0 覆盖 {0,2}：两片都丢 → 不可恢复；块 1 覆盖 {1,3}：全到。
        assert!(receiver.push_datagram_at(&parity[0], 30_000).is_empty());
        assert!(receiver.push_datagram_at(&parity[1], 40_000).is_empty());
        assert_eq!(receiver.fec_recovered(), 0);
        assert_eq!(receiver.recv_frames(), 0);
        // 时间推进到 deadline 之后：不完整帧丢弃，仍不产生完整帧。
        let events = receiver.poll_expired(2_000_000);
        assert_eq!(events, vec![ReceiverEvent::LateDrop { frame_id: 12 }]);
        assert_eq!(receiver.late_drop(), 1);
        assert_eq!(receiver.recv_frames(), 0);
    }

    #[test]
    fn fec_parity_arriving_before_data_is_buffered() {
        let payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(13, 0, &payload, 2);
        let parity = fec_datagrams(13, &payload, 2);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        // parity 先到（乱序），还没有 assembly → 暂存。
        assert!(receiver.push_datagram_at(&parity[1], 10_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[0], 20_000).is_empty());
        assert!(receiver.push_datagram_at(&packets[2], 21_000).is_empty());
        // 块 1 覆盖 {1,3}：3 到齐后利用暂存的 parity 恢复 1，整帧完成。
        let events = receiver.push_datagram_at(&packets[3], 22_000);
        assert!(events
            .iter()
            .any(|event| matches!(event, ReceiverEvent::CompletedVideo { frame_id: 13, .. })));
        assert_eq!(receiver.fec_recovered(), 1);
    }

    #[test]
    fn latest_wins_drops_older_incomplete_video() {
        let old_payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let old_packets = video_datagrams(20, 0, &old_payload, 0);
        let new_payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let new_packets = video_datagrams(21, 0, &new_payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert!(receiver
            .push_datagram_at(&old_packets[0], 10_000)
            .is_empty());
        assert!(receiver
            .push_datagram_at(&old_packets[1], 20_000)
            .is_empty());
        assert!(receiver
            .push_datagram_at(&new_packets[0], 30_000)
            .is_empty());
        // 旧帧剩余分片被 latest-wins 丢弃。
        assert!(receiver
            .push_datagram_at(&old_packets[2], 35_000)
            .is_empty());
        assert_eq!(receiver.recv_frames(), 0);
        assert_eq!(receiver.dropped_incomplete(), 1);
        let mut completed = Vec::new();
        for (index, packet) in new_packets.iter().enumerate().skip(1) {
            completed.extend(receiver.push_datagram_at(packet, 40_000 + index as u64 * 1_000));
        }
        assert!(completed.iter().any(|event| matches!(
            event,
            ReceiverEvent::CompletedVideo { frame_id: 21, payload, .. } if payload == &new_payload
        )));
        assert_eq!(receiver.recv_frames(), 1);
    }

    #[test]
    fn keyframe_can_be_retained_alongside_newer_incomplete_frame() {
        let key_payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let key_packets = video_datagrams(30, packet_flags::KEY, &key_payload, 0);
        let video_payload = payload_of(4 * MEDIA_PAYLOAD_MAX);
        let video_packets = video_datagrams(31, 0, &video_payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert!(receiver
            .push_datagram_at(&key_packets[0], 10_000)
            .is_empty());
        assert!(receiver
            .push_datagram_at(&key_packets[1], 11_000)
            .is_empty());
        // 新帧到达：旧关键帧额外保留 1 个。
        assert!(receiver
            .push_datagram_at(&video_packets[0], 12_000)
            .is_empty());
        let mut events = receiver.push_datagram_at(&key_packets[2], 13_000);
        events.extend(receiver.push_datagram_at(&key_packets[3], 14_000));
        assert!(events.iter().any(|event| matches!(
            event,
            ReceiverEvent::CompletedVideo {
                frame_id: 30,
                key: true,
                ..
            }
        )));
        assert_eq!(receiver.dropped_incomplete(), 0);
    }

    #[test]
    fn patch_requires_matching_base_frame() {
        let blob = payload_of(300);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        receiver.set_base_frame_id(100);
        let good = patch_datagrams(200, 100, &blob);
        let events = receiver.push_datagram_at(&good[0], 10_000);
        assert_eq!(events.len(), 1);
        match &events[0] {
            ReceiverEvent::AssembledPatch {
                frame_id,
                base_frame_id,
                blob: got,
            } => {
                assert_eq!(*frame_id, 200);
                assert_eq!(*base_frame_id, 100);
                assert_eq!(got, &blob);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(receiver.patch_frames(), 1);
        // 收到的补丁事件会更新 applied（由上层在合成成功后调用）。
        receiver.note_applied(200);

        // 旧基底（99 < 当前 100）的补丁是过期在途包：丢弃但不再请求关键帧。
        let stale = patch_datagrams(201, 99, &blob);
        let events = receiver.push_datagram_at(&stale[0], 20_000);
        assert!(events.is_empty(), "旧 base 补丁不应触发 KeyframeRequest");
        assert_eq!(receiver.patch_frames(), 1);

        // 补丁 base 比当前基底新（101 > 100）：说明漏了 ANCHOR，必须请求关键帧。
        let ahead = patch_datagrams(202, 101, &blob);
        let events = receiver.push_datagram_at(&ahead[0], 21_000);
        assert!(events.iter().any(|event| matches!(
            event,
            ReceiverEvent::KeyframeNeeded { reason } if *reason == keyframe_reason::LOSS
        )));

        // 完全没有基底（0）：补丁先丢弃，不请求（首帧 ANCHOR 由视频路径负责）。
        let mut fresh = MediaReceiver::new(MEDIA_ID, 60, 20);
        let orphan = patch_datagrams(1, 5, &blob);
        let events = fresh.push_datagram_at(&orphan[0], 10_000);
        assert!(events.is_empty());
    }

    #[test]
    fn expired_incomplete_frame_counts_late_drop() {
        let payload = payload_of(2 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(40, 0, &payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert_eq!(receiver.deadline_ms(), 50);
        assert!(receiver.push_datagram_at(&packets[0], 1_000_000).is_empty());
        let events = receiver.poll_expired(1_100_000);
        assert_eq!(events, vec![ReceiverEvent::LateDrop { frame_id: 40 }]);
        assert_eq!(receiver.late_drop(), 1);
        // 迟到的分片不会重建旧帧。
        assert!(receiver.push_datagram_at(&packets[1], 1_101_000).is_empty());
        assert_eq!(receiver.recv_frames(), 0);
    }

    #[test]
    fn arrival_deadline_ignores_capture_latency_and_dedups_late_drop() {
        let payload = payload_of(2 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(70, packet_flags::KEY, &payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        receiver.set_clock_offset(Some(0));
        receiver.set_capture_deadline(false);
        // capture_ts 是 1s，本地 arrival 是 1.2s：按 capture_ts 会判晚，按 arrival 不晚。
        assert!(receiver.push_datagram_at(&packets[0], 1_200_000).is_empty());
        let mut completed = false;
        for packet in &packets[1..] {
            completed |= receiver
                .push_datagram_at(packet, 1_200_200)
                .iter()
                .any(|event| matches!(event, ReceiverEvent::CompletedVideo { frame_id: 70, .. }));
        }
        assert!(completed);

        // 同一过期帧的后续分片只报一次 LateDrop，避免 feedback.late_drop 被放大。
        let p_packets = video_datagrams(71, 0, &payload, 0);
        let mut strict = MediaReceiver::new(MEDIA_ID, 60, 20);
        strict.set_clock_offset(Some(0));
        assert_eq!(
            strict.push_datagram_at(&p_packets[0], 1_200_000),
            vec![ReceiverEvent::LateDrop { frame_id: 71 }]
        );
        assert!(strict.push_datagram_at(&p_packets[1], 1_200_100).is_empty());
        assert_eq!(strict.late_drop(), 1);
    }

    #[test]
    fn keyframe_grace_accepts_late_idr_but_p_frames_stay_strict() {
        let payload = payload_of(2 * MEDIA_PAYLOAD_MAX);
        let key_packets = video_datagrams(60, packet_flags::KEY, &payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert_eq!(receiver.deadline_ms(), 50);
        receiver.set_clock_offset(Some(0));
        receiver.set_keyframe_grace_ms(500);
        // capture_ts=1s，到达 1.2s：P 帧会超 50ms deadline，关键帧在 550ms 宽限内应被接受。
        let mut events = receiver.push_datagram_at(&key_packets[0], 1_200_000);
        for packet in &key_packets[1..] {
            events.extend(receiver.push_datagram_at(packet, 1_200_100));
        }
        assert!(events.iter().any(|event| matches!(
            event,
            ReceiverEvent::CompletedVideo {
                frame_id: 60,
                key: true,
                ..
            }
        )));

        // P 帧仍按严格 deadline 丢弃（宽限只给关键帧）。
        let p_packets = video_datagrams(61, 0, &payload, 0);
        let mut fresh = MediaReceiver::new(MEDIA_ID, 60, 20);
        fresh.set_clock_offset(Some(0));
        fresh.set_keyframe_grace_ms(500);
        assert_eq!(
            fresh.push_datagram_at(&p_packets[0], 1_200_000),
            vec![ReceiverEvent::LateDrop { frame_id: 61 }]
        );
    }

    #[test]
    fn clock_offset_makes_late_arrival_drop_immediately() {
        let payload = payload_of(2 * MEDIA_PAYLOAD_MAX);
        let packets = video_datagrams(41, 0, &payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        receiver.set_clock_offset(Some(0));
        let events = receiver.push_datagram_at(&packets[0], 1_200_000);
        assert_eq!(events, vec![ReceiverEvent::LateDrop { frame_id: 41 }]);
    }

    #[test]
    fn malformed_and_inconsistent_fragments_are_rejected() {
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        assert_eq!(
            receiver.push_datagram_at(&[0x81, 0x00], 0),
            vec![ReceiverEvent::Malformed]
        );

        // media_id 不匹配。
        let payload = vec![1u8; 32];
        let foreign = MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: 0,
            media_id: 8,
            frame_id: 50,
            base_frame_id: 0,
            frag_index: 0,
            frag_count: 1,
            frame_bytes: 32,
            capture_ts_us: 0,
            send_ts_us: 0,
            fec_m: 0,
            payload: &payload,
        }
        .encode()
        .expect("encode");
        assert_eq!(
            receiver.push_datagram_at(&foreign, 10_000),
            vec![ReceiverEvent::Malformed]
        );

        // 同帧分片 fec_m 不一致 → 整帧丢弃。
        let frag_payload = vec![1u8; MEDIA_PAYLOAD_MAX];
        let first = MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: 0,
            media_id: MEDIA_ID,
            frame_id: 60,
            base_frame_id: 0,
            frag_index: 0,
            frag_count: 2,
            frame_bytes: (2 * MEDIA_PAYLOAD_MAX) as u32,
            capture_ts_us: 0,
            send_ts_us: 0,
            fec_m: 1,
            payload: &frag_payload,
        }
        .encode()
        .expect("encode first");
        let second = MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: 0,
            media_id: MEDIA_ID,
            frame_id: 60,
            base_frame_id: 0,
            frag_index: 1,
            frag_count: 2,
            frame_bytes: (2 * MEDIA_PAYLOAD_MAX) as u32,
            capture_ts_us: 0,
            send_ts_us: 0,
            fec_m: 2,
            payload: &frag_payload,
        }
        .encode()
        .expect("encode second");
        assert!(receiver.push_datagram_at(&first, 20_000).is_empty());
        assert_eq!(
            receiver.push_datagram_at(&second, 21_000),
            vec![ReceiverEvent::Malformed]
        );
    }

    #[test]
    fn reset_clears_assembly_state() {
        let payload = payload_of(MEDIA_PAYLOAD_MAX + 10);
        let packets = video_datagrams(70, 0, &payload, 0);
        let mut receiver = MediaReceiver::new(MEDIA_ID, 60, 20);
        receiver.set_base_frame_id(9);
        assert!(receiver.push_datagram_at(&packets[0], 10_000).is_empty());
        receiver.reset();
        assert_eq!(receiver.base_frame_id(), 0);
        assert_eq!(receiver.highest_seen(), 0);
        assert_eq!(receiver.recv_bytes(), 0);
        assert_eq!(receiver.late_drop(), 0);
        assert_eq!(receiver.applied_frame_id(), None);
    }
}
