//! v2 媒体回路：host 发送准备 -> 丢包信道 -> 接收重组/FEC 恢复（无 socket、无硬件）。
//!
//! 验证 REALTIME-MEDIA.md §5.4/§5.5/§12.3 的出口：0/1/5% 丢包下
//! - 单丢片/块可由 XOR parity 恢复；
//! - 同块双丢片不可恢复但不得 panic/阻塞；
//! - 分片边界（最后一片短于 1155B）与 44B/32B 头一致。

use std::collections::HashMap;

use lrc_proto::media::{
    datagram, fec_block_count, fec_block_members, fec_blocks_for, fec_build_parity, fec_recover,
    frag_count_for, frag_payload, packet_flags, FecPacket, MediaPacket, MEDIA_PAYLOAD_MAX,
};

const MEDIA_ID: u32 = 0x0102_0304;
const FRAME_ID: u32 = 101;

fn next_rand(state: &mut u64) -> u64 {
    // xorshift64*，避免引入 rand 依赖；测试只需确定性伪随机。
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn build_au(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 7 + 13) % 251) as u8).collect()
}

struct Wire {
    /// 数据分片（frag_index 顺序）
    media: Vec<Vec<u8>>,
    /// parity 包（block j 顺序）
    fec: Vec<Vec<u8>>,
    payload: Vec<u8>,
    frame_bytes: u32,
    frag_count: u16,
    fec_m: u16,
}

fn encode_frame(payload: Vec<u8>, fec_pct: u16, key: bool) -> Wire {
    let frame_bytes = payload.len() as u32;
    let frag_count = frag_count_for(frame_bytes).expect("frag_count");
    let fec_m = fec_blocks_for(frag_count, fec_pct, 30, key);
    let mut media = Vec::new();
    for index in 0..frag_count {
        let frag = frag_payload(&payload, frame_bytes, index, frag_count).expect("frag");
        let packet = MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: if key { packet_flags::KEY } else { 0 }
                | if fec_m > 0 {
                    packet_flags::FEC_PROTECTED
                } else {
                    0
                },
            media_id: MEDIA_ID,
            frame_id: FRAME_ID,
            base_frame_id: 0,
            frag_index: index,
            frag_count,
            frame_bytes,
            capture_ts_us: 1_700_000_000_000_000,
            send_ts_us: 1_700_000_000_000_500,
            fec_m,
            payload: frag,
        };
        media.push(packet.encode().expect("media encode"));
    }
    let mut fec = Vec::new();
    for j in 0..fec_m {
        let parity = fec_build_parity(&payload, frame_bytes, frag_count, fec_m, j).expect("parity");
        let packet = FecPacket {
            kind: datagram::MEDIA_FEC,
            media_kind: datagram::MEDIA_VIDEO,
            media_id: MEDIA_ID,
            frame_id: FRAME_ID,
            block_start: j,
            block_count: fec_block_count(frag_count, fec_m, j).expect("block_count"),
            parity_index: j,
            fec_m,
            send_ts_us: 1_700_000_000_000_500,
            payload: &parity,
        };
        fec.push(packet.encode().expect("fec encode"));
    }
    Wire {
        media,
        fec,
        payload,
        frame_bytes,
        frag_count,
        fec_m,
    }
}

#[derive(Default)]
struct ReceiveStats {
    received_data: usize,
    received_fec: usize,
    recovers: u32,
    /// 只缺 1 片且 parity 存活的块数
    single_loss_blocks: u32,
    /// 上述块里成功恢复的数量（§12.3 出口：≥90%）
    single_loss_recovered: u32,
    complete: bool,
    bytes: usize,
}

/// 模拟接收端：按 (media_id, kind, frame_id) 重组，块内单丢片用 parity 恢复。
fn receive(wire: &Wire, dropped: &[bool]) -> ReceiveStats {
    let mut data: HashMap<u16, Vec<u8>> = HashMap::new();
    let mut parity: HashMap<u16, Vec<u8>> = HashMap::new();
    let mut stats = ReceiveStats::default();

    for (i, wire_bytes) in wire.media.iter().enumerate() {
        if dropped.get(i).copied().unwrap_or(false) {
            continue;
        }
        let packet = MediaPacket::decode(wire_bytes).expect("decode media");
        assert_eq!(packet.kind, datagram::MEDIA_VIDEO);
        assert_eq!(packet.frag_count, wire.frag_count);
        assert_eq!(packet.frame_bytes, wire.frame_bytes);
        assert_eq!(packet.fec_m, wire.fec_m);
        // 非最后一片必须填满 1155B
        if !packet.is_last_frag() {
            assert_eq!(packet.payload.len(), MEDIA_PAYLOAD_MAX);
        }
        data.insert(packet.frag_index, packet.payload.to_vec());
        stats.received_data += 1;
    }
    let media_slots = wire.media.len();
    for (k, wire_bytes) in wire.fec.iter().enumerate() {
        if dropped.get(media_slots + k).copied().unwrap_or(false) {
            continue;
        }
        let packet = FecPacket::decode(wire_bytes).expect("decode fec");
        assert_eq!(packet.block_start, packet.parity_index);
        assert_eq!(packet.fec_m, wire.fec_m);
        parity.insert(packet.parity_index, packet.payload.to_vec());
        stats.received_fec += 1;
    }

    // 块内单丢片恢复；同块多丢片放弃该帧（不阻塞后续帧）。
    for j in 0..wire.fec_m {
        let members = fec_block_members(wire.frag_count, wire.fec_m, j);
        let missing: Vec<u16> = members
            .iter()
            .copied()
            .filter(|idx| !data.contains_key(idx))
            .collect();
        if missing.len() != 1 {
            continue;
        }
        let Some(block_parity) = parity.get(&j) else {
            continue;
        };
        stats.single_loss_blocks += 1;
        let present: Vec<(u16, &[u8])> = members
            .iter()
            .copied()
            .filter_map(|idx| data.get(&idx).map(|bytes| (idx, bytes.as_slice())))
            .collect();
        if let Some(recovered) = fec_recover(
            block_parity,
            wire.frame_bytes,
            wire.frag_count,
            wire.fec_m,
            j,
            &present,
            missing[0],
        ) {
            data.insert(missing[0], recovered);
            stats.recovers += 1;
            stats.single_loss_recovered += 1;
        }
    }

    if data.len() == usize::from(wire.frag_count) {
        let mut bytes = Vec::with_capacity(wire.frame_bytes as usize);
        for idx in 0..wire.frag_count {
            bytes.extend_from_slice(data.get(&idx).expect("frag"));
        }
        stats.bytes = bytes.len();
        stats.complete = bytes == wire.payload;
    }
    stats
}

fn drop_every(packets: usize, percent: u64, seed: u64) -> Vec<bool> {
    let mut state = seed;
    (0..packets)
        .map(|_| next_rand(&mut state) % 100 < percent)
        .collect()
}

#[test]
fn clean_channel_delivers_au_byte_exact() {
    let au = build_au(180_000); // ~157 片
    let wire = encode_frame(au, 20, true);
    assert!(wire.frag_count > 1);
    let dropped = vec![false; wire.media.len() + wire.fec.len()];
    let stats = receive(&wire, &dropped);
    assert!(stats.complete);
    assert_eq!(stats.recovers, 0);
    assert_eq!(stats.bytes, wire.payload.len());
}

#[test]
fn single_dropped_fragment_per_block_is_recovered_at_1pct_loss() {
    let au = build_au(180_000);
    let wire = encode_frame(au, 20, true);
    assert!(wire.fec_m > 0);
    let total = wire.media.len() + wire.fec.len();
    let dropped = drop_every(total, 1, 0x1234_5678_9abc_def0);
    let dropped_data = dropped
        .iter()
        .take(wire.media.len())
        .filter(|d| **d)
        .count();
    let stats = receive(&wire, &dropped);
    assert!(stats.complete, "1% 丢包必须完整恢复");
    assert_eq!(stats.recovers as usize, dropped_data);
}

#[test]
fn double_loss_in_same_block_leaves_frame_incomplete_but_does_not_panic() {
    let au = build_au(40_000);
    let wire = encode_frame(au, 30, true);
    // 找到同一块的前两片，只丢这两片（parity 保留）→ 无法恢复
    let members = fec_block_members(wire.frag_count, wire.fec_m, 0);
    assert!(members.len() >= 2, "块 0 至少 2 片");
    let mut dropped = vec![false; wire.media.len() + wire.fec.len()];
    dropped[members[0] as usize] = true;
    dropped[members[1] as usize] = true;
    let stats = receive(&wire, &dropped);
    assert!(!stats.complete);
    assert_eq!(stats.recovers, 0);
}

#[test]
fn five_percent_loss_recovers_single_loss_blocks_over_90pct() {
    let au = build_au(120_000);
    let wire = encode_frame(au, 30, true);
    let total = wire.media.len() + wire.fec.len();
    let mut single_loss_blocks = 0u32;
    let mut single_loss_recovered = 0u32;
    for seed in 0..20u64 {
        let dropped = drop_every(total, 5, 0x9e37_79b9_7f4a_7c15 ^ seed);
        let stats = receive(&wire, &dropped);
        single_loss_blocks += stats.single_loss_blocks;
        single_loss_recovered += stats.single_loss_recovered;
    }
    assert!(single_loss_blocks > 0, "样本里应出现单丢片块");
    // §12.3 出口：单丢片/块的 FEC 恢复率 ≥90%。
    assert!(
        u64::from(single_loss_recovered) * 10 >= u64::from(single_loss_blocks) * 9,
        "单丢片块恢复率不足 90%：{single_loss_recovered}/{single_loss_blocks}"
    );
}

#[test]
fn fragmentation_boundaries_match_1155_rule() {
    for frame_bytes in [
        1u32,
        2,
        MEDIA_PAYLOAD_MAX as u32 - 1,
        MEDIA_PAYLOAD_MAX as u32,
    ] {
        let payload = build_au(frame_bytes as usize);
        let wire = encode_frame(payload, 10, false);
        assert_eq!(wire.frag_count, 1);
        assert_eq!(wire.fec_m, 0, "小帧非关键帧默认不发 FEC");
        let packet = MediaPacket::decode(&wire.media[0]).expect("decode");
        assert_eq!(packet.payload.len(), frame_bytes as usize);
    }
    // 恰好越过一片：2 片，最后一片 1B
    let frame_bytes = MEDIA_PAYLOAD_MAX as u32 + 1;
    let payload = build_au(frame_bytes as usize);
    let wire = encode_frame(payload, 10, true);
    assert_eq!(wire.frag_count, 2);
    let last = MediaPacket::decode(&wire.media[1]).expect("decode last");
    assert!(last.is_last_frag());
    assert_eq!(last.payload.len(), 1);
}
