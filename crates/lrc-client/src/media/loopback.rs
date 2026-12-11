//! 客户端媒体回路集成测试（无 socket/GPU）：host 发送准备 -> 丢包信道 ->
//! MediaReceiver 重组/FEC -> Presenter 最新帧 -> FeedbackBuilder -> lrc-udp CC。
//!
//! 覆盖 REALTIME-MEDIA.md §5.4/§5.6/§7.1/§8.2 的跨模块契约，避免各模块单测都绿、
//! 拼起来却对不上（frame_id/base/deadline/feedback 字段的一致性）。

use lrc_proto::media::{
    clock_sync_kind, datagram, encode_patch_blob, fec_block_count, fec_blocks_for,
    fec_build_parity, frag_count_for, frag_payload, keyframe_reason, packet_flags, ClockSync,
    FecPacket, MediaFeedback, MediaPacket, PatchTile,
};

use super::clock::SessionClock;
use super::feedback::FeedbackBuilder;
use super::present::{Presenter, VideoFrameRef};
use super::recv::{MediaReceiver, ReceiverEvent};
use lrc_udp::media::{Cc, CcConfig};

const MEDIA_ID: u32 = 0x0102_0304;
const FRAME_US: u64 = 16_667;

fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

struct BuiltFrame {
    frame_id: u32,
    frame_bytes: u32,
    frag_count: u16,
    key: bool,
    datagrams: Vec<Vec<u8>>,
}

fn payload_for(frame_id: u32, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i as u32).wrapping_mul(31).wrapping_add(frame_id) % 251) as u8)
        .collect()
}

fn build_frame(frame_id: u32, len: usize, key: bool, fec_pct: u16) -> BuiltFrame {
    let payload = payload_for(frame_id, len);
    let frame_bytes = payload.len() as u32;
    let frag_count = frag_count_for(frame_bytes).expect("frag_count");
    let fec_m = fec_blocks_for(frag_count, fec_pct, 30, key);
    let mut datagrams = Vec::new();
    for index in 0..frag_count {
        let frag = frag_payload(&payload, frame_bytes, index, frag_count).expect("frag");
        let flags = if key { packet_flags::KEY } else { 0 }
            | if fec_m > 0 {
                packet_flags::FEC_PROTECTED
            } else {
                0
            };
        datagrams.push(
            MediaPacket {
                kind: datagram::MEDIA_VIDEO,
                flags,
                media_id: MEDIA_ID,
                frame_id,
                base_frame_id: 0,
                frag_index: index,
                frag_count,
                frame_bytes,
                capture_ts_us: u64::from(frame_id) * FRAME_US,
                send_ts_us: u64::from(frame_id) * FRAME_US,
                fec_m,
                payload: frag,
            }
            .encode()
            .expect("media encode"),
        );
    }
    for j in 0..fec_m {
        let parity = fec_build_parity(&payload, frame_bytes, frag_count, fec_m, j).expect("parity");
        datagrams.push(
            FecPacket {
                kind: datagram::MEDIA_FEC,
                media_kind: datagram::MEDIA_VIDEO,
                media_id: MEDIA_ID,
                frame_id,
                block_start: j,
                block_count: fec_block_count(frag_count, fec_m, j).expect("block_count"),
                parity_index: j,
                fec_m,
                send_ts_us: u64::from(frame_id) * FRAME_US,
                payload: &parity,
            }
            .encode()
            .expect("fec encode"),
        );
    }
    BuiltFrame {
        frame_id,
        frame_bytes,
        frag_count,
        key,
        datagrams,
    }
}

fn build_patch(base_frame_id: u32, patch_frame_id: u32, frame_id: u32) -> Vec<u8> {
    let raw = vec![0x5Au8; 8 * 8 * 4];
    let blob = encode_patch_blob(&[PatchTile {
        idx: 0,
        codec: lrc_proto::codec_tag::RAW,
        w: 8,
        h: 8,
        data: &raw,
    }])
    .expect("patch blob");
    MediaPacket {
        kind: datagram::MEDIA_PATCH,
        flags: 0,
        media_id: MEDIA_ID,
        frame_id: patch_frame_id,
        base_frame_id,
        frag_index: 0,
        frag_count: 1,
        frame_bytes: blob.len() as u32,
        capture_ts_us: u64::from(frame_id) * FRAME_US,
        send_ts_us: u64::from(frame_id) * FRAME_US,
        fec_m: 0,
        payload: &blob,
    }
    .encode()
    .expect("patch encode")
}

struct ClientRun {
    receiver: MediaReceiver,
    feedback: FeedbackBuilder,
    presenter: Presenter,
    completed: Vec<u32>,
    late: Vec<u32>,
    keyframe_requests: u32,
    last_applied: u32,
}

fn run_client(
    frames: &[BuiltFrame],
    loss_percent: u64,
    seed: u64,
    poll_expired: bool,
) -> ClientRun {
    let mut rx = MediaReceiver::new(MEDIA_ID, 60, 20);
    let mut fb = FeedbackBuilder::new(MEDIA_ID);
    let mut presenter = Presenter::new(60);
    fb.note_display_hz(60);
    fb.note_target_fps(60);
    let mut completed = Vec::new();
    let mut late = Vec::new();
    let mut keyframe_requests = 0;
    let mut last_applied = 0;
    let mut rng = seed;
    let mut now_us = 0u64;

    for frame in frames {
        now_us += FRAME_US;
        for bytes in &frame.datagrams {
            let dropped = next_rand(&mut rng) % 100 < loss_percent;
            if dropped {
                continue;
            }
            fb.note_seen(frame.frame_id);
            fb.note_recv_packet(frame.frame_bytes, bytes.len());
            for event in rx.push_datagram_at(bytes, now_us) {
                match event {
                    ReceiverEvent::CompletedVideo {
                        frame_id,
                        key,
                        capture_ts_us,
                        ..
                    } => {
                        rx.set_base_frame_id(frame_id);
                        rx.note_applied(frame_id);
                        fb.note_applied(frame_id);
                        last_applied = frame_id;
                        completed.push(frame_id);
                        presenter.push(VideoFrameRef {
                            frame_id,
                            capture_ts_us,
                            decode_done_us: now_us,
                            key,
                        });
                        let _ = presenter.take_latest();
                        presenter.note_present(frame_id, now_us);
                    }
                    ReceiverEvent::KeyframeNeeded { .. } => keyframe_requests += 1,
                    ReceiverEvent::LateDrop { frame_id } => late.push(frame_id),
                    ReceiverEvent::AssembledPatch { .. } | ReceiverEvent::Malformed => {}
                }
            }
        }
        if poll_expired {
            for event in rx.poll_expired(now_us) {
                if let ReceiverEvent::LateDrop { frame_id } = event {
                    late.push(frame_id);
                }
            }
        }
    }

    ClientRun {
        receiver: rx,
        feedback: fb,
        presenter,
        completed,
        late,
        keyframe_requests,
        last_applied,
    }
}

#[test]
fn clean_channel_completes_all_frames_and_feeds_presenter() {
    let frames: Vec<BuiltFrame> = (1..=20u32)
        .map(|id| build_frame(id, 5_000 + (id as usize) * 97, id == 1, 20))
        .collect();
    let run = run_client(&frames, 0, 0x1234, true);
    assert_eq!(run.completed.len(), 20);
    assert_eq!(run.completed, (1..=20u32).collect::<Vec<_>>());
    assert_eq!(run.last_applied, 20);
    assert!(run.late.is_empty());
    assert!(run.presenter.waiting() <= 1);
    assert_eq!(run.presenter.presented(), 20);
    assert_eq!(run.keyframe_requests, 0);
    assert_eq!(run.receiver.fec_recovered(), 0, "无丢包时不该有 FEC 恢复");
}

#[test]
fn five_percent_loss_recovered_by_fec_without_stalling() {
    let frames: Vec<BuiltFrame> = (1..=30u32)
        .map(|id| build_frame(id, 9_000, id == 1, 30))
        .collect();
    let run = run_client(&frames, 5, 0x9e37_79b9_7f4a_7c15, true);
    // 5% 丢包 + 30% FEC：大多数帧应完整；latest-wins 不允许任何排队。
    assert!(
        run.completed.len() >= 20,
        "5% 丢包完成帧过少：{}/30",
        run.completed.len()
    );
    assert!(run.presenter.waiting() <= 1);
    assert_eq!(run.receiver.highest_seen(), 30);
    assert!(run.receiver.recv_frames() as usize >= run.completed.len());
}

#[test]
fn latest_wins_drops_older_incomplete_video_frame() {
    let mut rx = MediaReceiver::new(MEDIA_ID, 60, 20);
    let old = build_frame(1, 6_000, false, 0);
    let new = build_frame(2, 6_000, false, 0);
    assert!(old.datagrams.len() > 2);
    // 帧 1 只给前 2 片（不完整，且非关键帧）
    let mut events = Vec::new();
    for bytes in old.datagrams.iter().take(2) {
        events.extend(rx.push_datagram_at(bytes, 1_000));
    }
    assert!(events.is_empty());
    // 帧 2 完整到达：旧的帧 1 未完成帧必须被丢弃
    for bytes in &new.datagrams {
        events.extend(rx.push_datagram_at(bytes, 20_000));
    }
    let completed: Vec<u32> = events
        .iter()
        .filter_map(|event| match event {
            ReceiverEvent::CompletedVideo { frame_id, .. } => Some(*frame_id),
            _ => None,
        })
        .collect();
    assert_eq!(completed, vec![2]);
    assert_eq!(rx.highest_seen(), 2);
}

#[test]
fn patch_base_mismatch_requests_keyframe_and_match_applies() {
    let mut rx = MediaReceiver::new(MEDIA_ID, 60, 20);
    // 无基底（当前 base=0）：补丁先丢弃，不主动请求（首帧 ANCHOR 由视频路径负责）。
    let orphan = build_patch(5, 10, 1);
    assert!(rx.push_datagram_at(&orphan, 1_000).is_empty());

    // 基底 7，但补丁 base=10 更新：说明漏了 ANCHOR，必须请求关键帧（reason=loss）。
    rx.set_base_frame_id(7);
    let ahead = build_patch(10, 12, 2);
    let events = rx.push_datagram_at(&ahead, 2_000);
    assert!(events.iter().any(|event| matches!(
        event,
        ReceiverEvent::KeyframeNeeded { reason } if *reason == keyframe_reason::LOSS
    )));

    // 基底 7：匹配的补丁可以直接应用，不推进基底。
    rx.set_base_frame_id(7);
    let good = build_patch(7, 11, 2);
    let events = rx.push_datagram_at(&good, 2_000);
    let patches: Vec<(u32, u32)> = events
        .iter()
        .filter_map(|event| match event {
            ReceiverEvent::AssembledPatch {
                frame_id,
                base_frame_id,
                ..
            } => Some((*frame_id, *base_frame_id)),
            _ => None,
        })
        .collect();
    assert_eq!(patches, vec![(11, 7)]);
    assert_eq!(rx.base_frame_id(), 7);
    assert_eq!(rx.patch_frames(), 1);
}

#[test]
fn feedback_fields_follow_receiver_and_cc_reacts_to_loss() {
    let frames: Vec<BuiltFrame> = (1..=10u32)
        .map(|id| build_frame(id, 4_000, id == 1, 20))
        .collect();
    let mut run = run_client(&frames, 10, 0xDEAD_BEEF, true);
    run.feedback.note_decode_ms(3);
    run.feedback.note_present_ms(1);
    // 10 帧 ≈ 166ms：按 50ms 间隔累计会产出 2 条以上。
    let mut feedbacks = Vec::new();
    let mut now_ms = 0i64;
    for _ in 0..6 {
        now_ms += 50;
        if let Some(feedback) = run.feedback.build(now_ms) {
            assert_eq!(feedback.media_id, MEDIA_ID);
            assert!(feedback.feedback_seq >= 1);
            assert!(feedback.frame_id <= run.last_applied.max(1));
            feedbacks.push(feedback);
        }
    }
    assert!(!feedbacks.is_empty(), "50ms 聚合必须产出 feedback");
    let latest = *feedbacks.last().expect("latest");
    assert!(latest.highest_seen >= latest.frame_id);
    assert!(latest.display_hz == 60 && latest.target_fps == 60);

    // 把真实 feedback 与一条明确的过载反馈喂给 CC：target 必须下降。
    let mut cc = Cc::new_at(CcConfig::defaults(), 0);
    let overloaded = MediaFeedback {
        loss_permille: 80,
        delay_gradient_us: 30_000,
        late_drop: 1,
        ..latest
    };
    let d = cc.on_feedback(&overloaded, 0);
    assert_eq!(d.state.label(), "Decrease");
    cc.on_feedback(&overloaded, 100);
    let mut last = cc.tick(200);
    for step in 1..=10 {
        last = cc.tick(200 + step * 200);
    }
    assert!(last.target_bps < 4_000_000, "过载下 CC target 必须下降");
}

#[test]
fn clock_sync_roundtrip_drives_e2e() {
    let mut clock = SessionClock::new();
    assert!(clock.needs_probe(0));
    clock.note_request_sent(1, 1_000);
    let request = ClockSync::request(1, 1_000);
    assert_eq!(request.kind, clock_sync_kind::REQUEST);
    let response = request.response(1_100, 1_150).with_t3(1_200);
    let sample = clock.note_response(&response, 1_200).expect("clock sample");
    assert_eq!(sample.rtt_us, 150);
    assert_eq!(sample.offset_us, 25);
    assert_eq!(clock.offset_us(), Some(25));
    let rtt = clock.sample_rtt_ms().expect("rtt");
    assert!((rtt - 0.15).abs() < 1e-9, "rtt={rtt}");
    let e2e = clock.e2e_ms(10_000, 10_500).expect("e2e");
    assert!((e2e - 0.525).abs() < 1e-6, "e2e={e2e}");
    assert!(!clock.needs_probe(1_000_000));
    assert!(clock.needs_probe(99_000_000));
}
