//! 三端协议一致性校验器（Phase 0 地基收口）。
//!
//! 读取 spec/vectors/*.json，对 Rust 参考实现（lrc-proto / lrc-transport）做三类校验：
//! 1. 消息向量的 decode -> re-encode 必须逐字节回到原 hex（线格式漂移立刻失败）；
//! 2. 消息向量的字段抽查（标题/坐标/尺寸/flags 等语义不能只对字节不对含义）；
//! 3. HMAC 向量：密码模式 AuthRequest.mac、账号模式 HostProof/Controller proof。
//!
//! 另外支持 invalid 向量：非法 hex 必须被拒绝（不能 panic、不能静默接受）。
//!
//! 用法：
//!   cargo run -p lrc-conformance -- verify [--dir spec/vectors]
//!   cargo run -p lrc-conformance -- gen [--dir spec/vectors]   # 重新生成向量（改协议时用）
//!
//! 三端约定：Rust（本工具）、PICO（JVM 单测）、Harmony（ArkTS 单测）读同一批 JSON。

mod spec_json;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use spec_json::Json;

use lrc_proto::media;

// ---------------------------------------------------------------- hex 工具

fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if text.len() % 2 != 0 {
        return Err("hex 长度不是偶数".into());
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut chars = text.bytes();
    let byte = |c: u8| -> Result<u8, String> {
        match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            b'A'..=b'F' => Ok(c - b'A' + 10),
            _ => Err(format!("非法 hex 字符 {}", c as char)),
        }
    };
    while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
        out.push((byte(hi)? << 4) | byte(lo)?);
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn field_i64(fields: &Json, key: &str) -> Result<i64, String> {
    fields
        .get(key)
        .and_then(Json::as_i64)
        .ok_or_else(|| format!("fields 缺少整数 {key}"))
}

/// u64 字段：JSON 数字只支持 i64，超过 i64::MAX 的值写成十进制字符串。
fn field_u64(fields: &Json, key: &str) -> Result<u64, String> {
    match fields.get(key) {
        Some(Json::Num(n)) if *n >= 0 => Ok(*n as u64),
        Some(Json::Str(s)) => s
            .parse::<u64>()
            .map_err(|e| format!("fields.{key} 不是 u64 十进制：{s}（{e}）")),
        _ => Err(format!("fields 缺少无符号整数 {key}")),
    }
}

fn field_bool(fields: &Json, key: &str) -> Result<bool, String> {
    match fields.get(key) {
        Some(Json::Bool(b)) => Ok(*b),
        _ => Err(format!("fields 缺少布尔 {key}")),
    }
}

fn message_name(msg: &lrc_proto::Message<'_>) -> &'static str {
    use lrc_proto::Message as M;
    match msg {
        M::ClientHello(_) => "client_hello",
        M::SessionHello(..) => "session_hello",
        M::HostProof(_) => "host_proof",
        M::SessionEnded => "session_ended",
        M::ServerHello(_) => "server_hello",
        M::AuthRequest(_) => "auth_request",
        M::AuthResult(_) => "auth_result",
        M::ClientCaps(_) => "client_caps",
        M::HostCaps(_) => "host_caps",
        M::MediaCaps(_) => "media_caps",
        M::KeyframeRequest(_) => "keyframe_request",
        M::ClockSync(_) => "clock_sync",
        M::ContentHint(_) => "content_hint",
        M::MediaControl(_) => "media_control",
        M::VideoFrame(_) => "video_frame",
        M::VideoAu(_) => "video_au",
        M::AudioFrame(_) => "audio_frame",
        M::CursorShape(_) => "cursor_shape",
        M::CursorPos(_) => "cursor_pos",
        M::VideoAck(_) => "video_ack",
        M::Input(_) => "input_event",
        M::TextCommit(_) => "text_commit",
        M::TextResult(_) => "text_result",
        M::WindowKey(_) => "window_key",
        M::RequestFull => "request_full",
        M::DisplayList(_) => "display_list",
        M::SelectDisplay(_) => "select_display",
        M::WindowList(_) => "window_list",
        M::SelectWindow(_) => "select_window",
        M::CaptureRect(_) => "capture_rect",
        M::FrameRate(_) => "frame_rate",
        M::Clipboard(_) => "clipboard",
        M::Ping(_) => "ping",
        M::Pong(_) => "pong",
    }
}

// ---------------------------------------------------------------- 消息向量校验

fn check_fields(msg: &lrc_proto::Message<'_>, fields: &Json) -> Result<(), String> {
    use lrc_proto::Message as M;
    let want_i = |key: &str| -> Result<i64, String> {
        fields
            .get(key)
            .and_then(Json::as_i64)
            .ok_or_else(|| format!("fields 缺少整数 {key}"))
    };
    match msg {
        M::TextCommit(req) => {
            if i64::from(req.request_id) != want_i("request_id")?
                || i64::from(req.window_id) != want_i("window_id")?
                || req.submit != field_bool(fields, "submit")?
                || Some(req.text) != fields.get("text").and_then(Json::as_str)
            {
                return Err("text_commit 字段不一致".into());
            }
        }
        M::WindowKey(key) => {
            if !key.is_valid()
                || i64::from(key.request_id) != want_i("request_id")?
                || i64::from(key.window_id) != want_i("window_id")?
                || i64::from(key.scancode) != want_i("scancode")?
                || key.extended != field_bool(fields, "extended")?
                || key.ctrl != field_bool(fields, "ctrl")?
            {
                return Err("window_key 字段不一致".into());
            }
        }
        M::TextResult(result) => {
            if i64::from(result.request_id) != want_i("request_id")?
                || i64::from(result.status) != want_i("status")?
            {
                return Err("text_result 字段不一致".into());
            }
        }
        M::ClientCaps(c) | M::HostCaps(c) => {
            if i64::from(c.features) != want_i("features")?
                || i64::from(c.max_fps) != want_i("max_fps")?
                || i64::from(c.max_block_size) != want_i("max_block_size")?
                || i64::from(c.codec_mask) != want_i("codec_mask")?
                || i64::from(c.audio_mask) != want_i("audio_mask")?
            {
                return Err("caps 字段不一致".into());
            }
        }
        M::MediaCaps(c) => {
            if i64::from(c.features_ext) != field_i64(fields, "features_ext")?
                || i64::from(c.codec_mask_ext) != field_i64(fields, "codec_mask_ext")?
                || i64::from(c.max_width) != field_i64(fields, "max_width")?
                || i64::from(c.max_height) != field_i64(fields, "max_height")?
                || i64::from(c.max_refresh_hz) != field_i64(fields, "max_refresh_hz")?
                || i64::from(c.flags) != field_i64(fields, "flags")?
                || i64::from(c.max_bitrate_kbps) != field_i64(fields, "max_bitrate_kbps")?
                || i64::from(c.min_bitrate_kbps) != field_i64(fields, "min_bitrate_kbps")?
                || i64::from(c.fec_max_pct) != field_i64(fields, "fec_max_pct")?
                || i64::from(c.max_fps) != field_i64(fields, "max_fps")?
            {
                return Err("media_caps 字段不一致".into());
            }
        }
        M::KeyframeRequest(req) => {
            if i64::from(req.reason) != field_i64(fields, "reason")?
                || i64::from(req.base_frame_id) != field_i64(fields, "base_frame_id")?
            {
                return Err("keyframe_request 字段不一致".into());
            }
        }
        M::ClockSync(clock) => {
            if i64::from(clock.kind) != field_i64(fields, "kind")?
                || i64::from(clock.seq) != field_i64(fields, "seq")?
                || clock.t0_us != field_u64(fields, "t0_us")?
                || clock.t1_us != field_u64(fields, "t1_us")?
                || clock.t2_us != field_u64(fields, "t2_us")?
                || clock.t3_us != field_u64(fields, "t3_us")?
            {
                return Err("clock_sync 字段不一致".into());
            }
            // response 向量额外断言 RTT/offset 计算（offset = host - client）。
            if let Some(value) = fields.get("rtt_us") {
                let want_rtt = value.as_i64().ok_or("rtt_us 应为整数")?;
                let sample = clock
                    .sample()
                    .ok_or("clock_sync 应为可计算样本的 response")?;
                if i64::try_from(sample.rtt_us).ok() != Some(want_rtt) {
                    return Err("clock_sync.rtt_us 不一致".into());
                }
            }
            if let Some(value) = fields.get("offset_us") {
                let want_offset = value.as_i64().ok_or("offset_us 应为整数")?;
                let sample = clock
                    .sample()
                    .ok_or("clock_sync 应为可计算样本的 response")?;
                if sample.offset_us != want_offset {
                    return Err("clock_sync.offset_us 不一致".into());
                }
            }
        }
        M::ContentHint(hint) => {
            if i64::from(hint.display_hz) != field_i64(fields, "display_hz")?
                || i64::from(hint.preferred_fps) != field_i64(fields, "preferred_fps")?
                || i64::from(hint.max_decode_fps) != field_i64(fields, "max_decode_fps")?
                || i64::from(hint.flags) != field_i64(fields, "flags")?
            {
                return Err("content_hint 字段不一致".into());
            }
        }
        M::MediaControl(control) => {
            if i64::from(control.kind) != field_i64(fields, "kind")?
                || i64::from(control.value) != field_i64(fields, "value")?
            {
                return Err("media_control 字段不一致".into());
            }
        }
        M::WindowList(list) => {
            if list.len() as i64 != want_i("count")? {
                return Err("window_list.count 不一致".into());
            }
            let Some(windows) = fields.get("windows").and_then(Json::as_arr) else {
                return Err("fields 缺少 windows 数组".into());
            };
            if windows.len() != list.len() {
                return Err("windows 数量与 count 不一致".into());
            }
            for (i, w) in list.iter().enumerate() {
                let expect = &windows[i];
                let num = |key: &str| -> Result<i64, String> {
                    expect
                        .get(key)
                        .and_then(Json::as_i64)
                        .ok_or_else(|| format!("windows[{i}].{key} 缺失"))
                };
                if i64::from(w.id) != num("id")?
                    || i64::from(w.x) != num("x")?
                    || i64::from(w.y) != num("y")?
                    || i64::from(w.width) != num("w")?
                    || i64::from(w.height) != num("h")?
                    || i64::from(w.flags) != num("flags")?
                {
                    return Err(format!("windows[{i}] 几何/flags 不一致"));
                }
                let title = expect
                    .get("title")
                    .and_then(Json::as_str)
                    .ok_or_else(|| format!("windows[{i}].title 缺失"))?;
                if w.title != title {
                    return Err(format!("windows[{i}] 标题不一致"));
                }
            }
        }
        M::SelectWindow(sel) => {
            if i64::from(sel.id) != want_i("id")? {
                return Err("select_window.id 不一致".into());
            }
        }
        M::CaptureRect(rect) => {
            if i64::from(rect.origin_x) != want_i("origin_x")?
                || i64::from(rect.origin_y) != want_i("origin_y")?
                || i64::from(rect.width) != want_i("width")?
                || i64::from(rect.height) != want_i("height")?
                || i64::from(rect.reason) != want_i("reason")?
            {
                return Err("capture_rect 字段不一致".into());
            }
        }
        M::FrameRate(fps) => {
            if i64::from(fps.fps) != want_i("fps")? {
                return Err("frame_rate.fps 不一致".into());
            }
        }
        _ => {}
    }
    Ok(())
}

fn verify_vector(vector: &Json) -> Result<String, String> {
    let name = vector
        .get("name")
        .and_then(Json::as_str)
        .ok_or("缺少 name")?;
    let kind = vector
        .get("kind")
        .and_then(Json::as_str)
        .unwrap_or("message");
    if kind == "hmac" {
        return verify_hmac(vector);
    }
    if kind == "fec_recovery" {
        return verify_fec_recovery(vector, name);
    }
    let hex = vector.get("hex").and_then(Json::as_str).ok_or("缺少 hex")?;
    let bytes = hex_decode(hex)?;
    match kind {
        "message" => {
            let expected_name = vector
                .get("message")
                .and_then(Json::as_str)
                .ok_or("message 向量缺少 message 字段")?;
            let msg = lrc_proto::Message::decode(&bytes).map_err(|e| format!("解码失败：{e}"))?;
            if message_name(&msg) != expected_name {
                return Err(format!(
                    "消息类型 {} != {}",
                    message_name(&msg),
                    expected_name
                ));
            }
            let reencoded = msg.encode();
            if reencoded != bytes {
                return Err(format!(
                    "重新编码不一致（{} 字节 vs {} 字节）",
                    reencoded.len(),
                    bytes.len()
                ));
            }
            if let Some(fields) = vector.get("fields") {
                check_fields(&msg, fields)?;
            }
            Ok(format!("{name}（{expected_name}，{} 字节）", bytes.len()))
        }
        "invalid" => {
            if lrc_proto::Message::decode(&bytes).is_ok() {
                return Err(format!("{name}: 非法向量被解码器接受了"));
            }
            Ok(format!("{name}（按预期拒绝）"))
        }
        "datagram" => verify_datagram(vector, name, &bytes),
        "invalid_datagram" => verify_invalid_datagram(name, &bytes),
        other => Err(format!("未知 kind {other}")),
    }
}

fn hex16(text: &Json) -> Result<[u8; 16], String> {
    let raw = text.as_str().ok_or("字段应为 hex 字符串")?;
    let bytes = hex_decode(raw)?;
    if bytes.len() != 16 {
        return Err(format!("期望 16 字节，实际 {}", bytes.len()));
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn verify_hmac(vector: &Json) -> Result<String, String> {
    use hmac::{Hmac, Mac};
    use lrc_proto::{ClientHello, ServerHello, SessionRoute};
    use sha2::Sha256;

    let name = vector
        .get("name")
        .and_then(Json::as_str)
        .ok_or("缺少 name")?;
    let mode = vector
        .get("mode")
        .and_then(Json::as_str)
        .ok_or("缺少 mode")?;
    let expect = hex_decode(vector.get("mac").and_then(Json::as_str).ok_or("缺少 mac")?)?;
    match mode {
        "password" => {
            let password = vector
                .get("password")
                .and_then(Json::as_str)
                .ok_or("缺少 password")?;
            let nonce_c = hex16(vector.get("nonce_c").ok_or("缺少 nonce_c")?)?;
            let nonce_s = hex16(vector.get("nonce_s").ok_or("缺少 nonce_s")?)?;
            let mut msg = [0u8; 32];
            msg[..16].copy_from_slice(&nonce_c);
            msg[16..].copy_from_slice(&nonce_s);
            let mut mac = Hmac::<Sha256>::new_from_slice(password.as_bytes())
                .map_err(|e| format!("HMAC key: {e}"))?;
            mac.update(&msg);
            let got = mac.finalize().into_bytes();
            if got.as_slice() != expect.as_slice() {
                return Err(format!("{name}: mac 不一致（实际 {}）", hex_encode(&got)));
            }
            Ok(format!("{name}（password HMAC-SHA256）"))
        }
        "account" => {
            let secret = vector
                .get("secret")
                .and_then(Json::as_str)
                .ok_or("缺少 secret")?;
            let role = vector
                .get("role")
                .and_then(Json::as_str)
                .ok_or("缺少 role（host/controller）")?;
            let route_label = vector
                .get("route")
                .and_then(Json::as_str)
                .ok_or("缺少 route")?;
            let version = vector.get("version").and_then(Json::as_i64).unwrap_or(1) as u16;
            let client = ClientHello {
                version,
                client_id: hex16(vector.get("client_id").ok_or("缺少 client_id")?)?,
                nonce_c: hex16(vector.get("nonce_c").ok_or("缺少 nonce_c")?)?,
            };
            let server = ServerHello {
                version,
                width: vector
                    .get("width")
                    .and_then(Json::as_i64)
                    .ok_or("缺少 width")? as u32,
                height: vector
                    .get("height")
                    .and_then(Json::as_i64)
                    .ok_or("缺少 height")? as u32,
                rotation: vector.get("rotation").and_then(Json::as_i64).unwrap_or(0) as u16,
                nonce_s: hex16(vector.get("nonce_s").ok_or("缺少 nonce_s")?)?,
            };
            let route = SessionRoute::from_label(route_label)
                .ok_or_else(|| format!("未知 route {route_label}"))?;
            let role_label = role;
            let role = match role {
                "host" => lrc_transport::account::Role::Host,
                "controller" => lrc_transport::account::Role::Controller,
                other => return Err(format!("未知 role {other}")),
            };
            let got = lrc_transport::account::proof(secret, role, client, server, route);
            if got.as_slice() != expect.as_slice() {
                return Err(format!("{name}: proof 不一致（实际 {}）", hex_encode(&got)));
            }
            Ok(format!("{name}（账号 {role_label} proof）"))
        }
        other => Err(format!("未知 hmac mode {other}")),
    }
}

// ---------------------------------------------------------------- 数据报向量校验

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedDatagram {
    MediaVideo,
    MediaPatch,
    Fec,
    Feedback,
    RelayMedia,
    RelayControl,
    Control,
}

impl ExpectedDatagram {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "media_video" => Self::MediaVideo,
            "media_patch" => Self::MediaPatch,
            "fec" => Self::Fec,
            "feedback" => Self::Feedback,
            "relay_media" => Self::RelayMedia,
            "relay_control" => Self::RelayControl,
            "control" => Self::Control,
            _ => return None,
        })
    }
}

fn check_media_packet_fields(p: &media::MediaPacket<'_>, fields: &Json) -> Result<(), String> {
    let want = [
        ("kind", i64::from(p.kind)),
        ("flags", i64::from(p.flags)),
        ("media_id", i64::from(p.media_id)),
        ("frame_id", i64::from(p.frame_id)),
        ("base_frame_id", i64::from(p.base_frame_id)),
        ("frag_index", i64::from(p.frag_index)),
        ("frag_count", i64::from(p.frag_count)),
        ("frame_bytes", i64::from(p.frame_bytes)),
        ("fec_m", i64::from(p.fec_m)),
        ("payload_len", p.payload.len() as i64),
    ];
    for (key, value) in want {
        if field_i64(fields, key)? != value {
            return Err(format!("media packet 字段 {key} 不一致"));
        }
    }
    if field_u64(fields, "capture_ts_us")? != p.capture_ts_us {
        return Err("media packet.capture_ts_us 不一致".into());
    }
    if field_u64(fields, "send_ts_us")? != p.send_ts_us {
        return Err("media packet.send_ts_us 不一致".into());
    }
    for (key, value) in [
        ("is_key", p.is_key()),
        ("is_anchor", p.is_anchor()),
        ("is_last_frag", p.is_last_frag()),
    ] {
        if field_bool(fields, key)? != value {
            return Err(format!("media packet 字段 {key} 不一致"));
        }
    }
    Ok(())
}

fn check_fec_packet_fields(p: &media::FecPacket<'_>, fields: &Json) -> Result<(), String> {
    if p.block_start != p.parity_index {
        return Err("fec.block_start 必须等于 parity_index".into());
    }
    let want = [
        ("kind", i64::from(p.kind)),
        ("media_kind", i64::from(p.media_kind)),
        ("media_id", i64::from(p.media_id)),
        ("frame_id", i64::from(p.frame_id)),
        ("block_start", i64::from(p.block_start)),
        ("block_count", i64::from(p.block_count)),
        ("parity_index", i64::from(p.parity_index)),
        ("fec_m", i64::from(p.fec_m)),
        ("payload_len", p.payload.len() as i64),
    ];
    for (key, value) in want {
        if field_i64(fields, key)? != value {
            return Err(format!("fec 字段 {key} 不一致"));
        }
    }
    if field_u64(fields, "send_ts_us")? != p.send_ts_us {
        return Err("fec.send_ts_us 不一致".into());
    }
    if let Some(want_hex) = fields.get("parity_hex").and_then(Json::as_str) {
        if hex_encode(p.payload) != want_hex {
            return Err("fec.parity_hex 不一致".into());
        }
    }
    // 块映射需要帧的分片数（FEC 头本身不带 frag_count）。
    if let Some(value) = fields.get("frag_count") {
        let frag_count = u16::try_from(value.as_i64().ok_or("frag_count 应为整数")?)
            .map_err(|_| "frag_count 越界")?;
        let block_count = media::fec_block_count(frag_count, p.fec_m, p.parity_index)
            .ok_or("fec 块映射非法（fec_m/parity_index/frag_count 不一致）")?;
        if block_count != p.block_count {
            return Err(format!(
                "fec.block_count 不一致（解码 {} != 块映射 {block_count}）",
                p.block_count
            ));
        }
        if let Some(members) = fields.get("block_members") {
            let members = members.as_arr().ok_or("block_members 应为数组")?;
            let expect = media::fec_block_members(frag_count, p.fec_m, p.parity_index);
            if members.len() != expect.len() {
                return Err("fec.block_members 长度不一致".into());
            }
            for (got, want) in members.iter().zip(expect) {
                if got.as_i64() != Some(i64::from(want)) {
                    return Err("fec.block_members 不一致".into());
                }
            }
        }
    }
    Ok(())
}

fn check_feedback_fields(f: &media::MediaFeedback, fields: &Json) -> Result<(), String> {
    let want = [
        ("flags", i64::from(f.flags)),
        ("feedback_seq", i64::from(f.feedback_seq)),
        ("media_id", i64::from(f.media_id)),
        ("frame_id", i64::from(f.frame_id)),
        ("highest_seen", i64::from(f.highest_seen)),
        ("recv_bitrate_bps", i64::from(f.recv_bitrate_bps)),
        ("delay_gradient_us", i64::from(f.delay_gradient_us)),
        ("loss_permille", i64::from(f.loss_permille)),
        ("fec_recovered", i64::from(f.fec_recovered)),
        ("decode_ms", i64::from(f.decode_ms)),
        ("present_ms", i64::from(f.present_ms)),
        ("display_hz", i64::from(f.display_hz)),
        ("target_fps", i64::from(f.target_fps)),
        ("fec_observed_pct", i64::from(f.fec_observed_pct)),
        ("late_drop", i64::from(f.late_drop)),
    ];
    for (key, value) in want {
        if field_i64(fields, key)? != value {
            return Err(format!("feedback 字段 {key} 不一致"));
        }
    }
    if field_u64(fields, "recv_bytes")? != f.recv_bytes {
        return Err("feedback.recv_bytes 不一致".into());
    }
    Ok(())
}

fn check_control_fields(inner: &[u8], fields: &Json) -> Result<(), String> {
    if let Some(value) = fields.get("inner_kind") {
        let want = value.as_i64().ok_or("inner_kind 应为整数")?;
        if inner.first().map(|k| i64::from(*k)) != Some(want) {
            return Err("control.inner_kind 不一致".into());
        }
    }
    if let Some(value) = fields.get("inner_len") {
        let want = value.as_i64().ok_or("inner_len 应为整数")?;
        if inner.len() as i64 != want {
            return Err("control.inner_len 不一致".into());
        }
    }
    if let Some(want_hex) = fields.get("inner_hex").and_then(Json::as_str) {
        if hex_encode(inner) != want_hex {
            return Err("control.inner_hex 不一致".into());
        }
    }
    Ok(())
}

/// CONTROL 的 v1 内层：0x80 后是完整 v1 可靠包；0x01..0x7F 本身就是 v1 可靠包。
fn reencode_control_inner(inner: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    match inner.first().copied() {
        Some(media::datagram::CONTROL) => {
            let mut out = Vec::with_capacity(payload.len() + 1);
            out.push(media::datagram::CONTROL);
            out.extend_from_slice(payload);
            Ok(out)
        }
        Some(kind) if (0x01..=0x7f).contains(&kind) => Ok(payload.to_vec()),
        Some(kind) => Err(format!("control 首字节 {kind:#04x} 不是 CONTROL/v1 可靠包")),
        None => Err("control 数据报为空".into()),
    }
}

fn verify_datagram(vector: &Json, name: &str, bytes: &[u8]) -> Result<String, String> {
    let expected_text = vector
        .get("datagram")
        .and_then(Json::as_str)
        .ok_or("datagram 向量缺少 datagram 字段")?;
    let expected = ExpectedDatagram::parse(expected_text)
        .ok_or_else(|| format!("未知 datagram {expected_text}"))?;
    let empty = Json::Obj(Vec::new());
    let fields = vector.get("fields").unwrap_or(&empty);
    match expected {
        ExpectedDatagram::RelayMedia | ExpectedDatagram::RelayControl => {
            return verify_relay_datagram(name, expected, bytes, fields);
        }
        ExpectedDatagram::MediaVideo | ExpectedDatagram::MediaPatch => {
            let packet = match media::classify_datagram(bytes) {
                media::Datagram::Media(packet) => packet,
                _ => return Err("数据报未被分类为 MediaPacket".into()),
            };
            let want_kind = if expected == ExpectedDatagram::MediaVideo {
                media::datagram::MEDIA_VIDEO
            } else {
                media::datagram::MEDIA_PATCH
            };
            if packet.kind != want_kind {
                return Err(format!(
                    "MediaPacket.kind {:#04x} != {want_kind:#04x}",
                    packet.kind
                ));
            }
            let reencoded = packet.encode().map_err(|e| format!("重新编码失败：{e}"))?;
            if reencoded != bytes {
                return Err(format!(
                    "MediaPacket 重新编码不一致（{} vs {} 字节）",
                    reencoded.len(),
                    bytes.len()
                ));
            }
            check_media_packet_fields(&packet, fields)?;
            Ok(format!("{name}（{expected_text}，{} 字节）", bytes.len()))
        }
        ExpectedDatagram::Fec => {
            let packet = match media::classify_datagram(bytes) {
                media::Datagram::Fec(packet) => packet,
                _ => return Err("数据报未被分类为 FecPacket".into()),
            };
            let reencoded = packet.encode().map_err(|e| format!("重新编码失败：{e}"))?;
            if reencoded != bytes {
                return Err("FecPacket 重新编码不一致".into());
            }
            check_fec_packet_fields(&packet, fields)?;
            Ok(format!("{name}（fec，{} 字节）", bytes.len()))
        }
        ExpectedDatagram::Feedback => {
            let feedback = match media::classify_datagram(bytes) {
                media::Datagram::Feedback(feedback) => feedback,
                _ => return Err("数据报未被分类为 MediaFeedback".into()),
            };
            let reencoded = feedback
                .encode()
                .map_err(|e| format!("重新编码失败：{e}"))?;
            if reencoded != bytes {
                return Err("MediaFeedback 重新编码不一致".into());
            }
            check_feedback_fields(&feedback, fields)?;
            Ok(format!("{name}（feedback，{} 字节）", bytes.len()))
        }
        ExpectedDatagram::Control => {
            let inner = match media::classify_datagram(bytes) {
                media::Datagram::Control(inner) => inner,
                _ => return Err("数据报未被分类为 CONTROL".into()),
            };
            let reencoded = reencode_control_inner(bytes, inner)?;
            if reencoded != bytes {
                return Err("CONTROL 重新编码不一致".into());
            }
            check_control_fields(inner, fields)?;
            Ok(format!("{name}（control，{} 字节）", bytes.len()))
        }
    }
}

fn verify_relay_datagram(
    name: &str,
    expected: ExpectedDatagram,
    bytes: &[u8],
    fields: &Json,
) -> Result<String, String> {
    let envelope = media::parse_relay_envelope(bytes).ok_or("relay 向量缺少 0x10/0x90 5B 信封")?;
    let tag = field_i64(fields, "tag")?;
    if i64::from(envelope.tag) != tag {
        return Err(format!("relay.tag 不一致（{} != {tag}）", envelope.tag));
    }
    if field_bool(fields, "inbound")? != envelope.inbound {
        return Err("relay.inbound 不一致".into());
    }

    let inner_name = match expected {
        ExpectedDatagram::RelayControl => {
            let inner = match media::classify_datagram(bytes) {
                media::Datagram::Control(inner) => inner,
                _ => return Err("relay 内层未被分类为 CONTROL".into()),
            };
            let reencoded = reencode_control_inner(envelope.inner, inner)?;
            if reencoded != envelope.inner {
                return Err("relay 内层 CONTROL 重新编码不一致".into());
            }
            check_control_fields(inner, fields)?;
            "control"
        }
        ExpectedDatagram::RelayMedia => {
            let (inner_name, reencoded) = match media::classify_datagram(bytes) {
                media::Datagram::Media(packet) => {
                    check_media_packet_fields(&packet, fields)?;
                    let label = match packet.kind {
                        media::datagram::MEDIA_VIDEO => "media_video",
                        media::datagram::MEDIA_PATCH => "media_patch",
                        other => {
                            return Err(format!("relay 内层 MediaPacket.kind 非法 {other:#04x}"))
                        }
                    };
                    (
                        label,
                        packet.encode().map_err(|e| format!("重新编码失败：{e}"))?,
                    )
                }
                media::Datagram::Fec(packet) => {
                    check_fec_packet_fields(&packet, fields)?;
                    (
                        "fec",
                        packet.encode().map_err(|e| format!("重新编码失败：{e}"))?,
                    )
                }
                media::Datagram::Feedback(feedback) => {
                    check_feedback_fields(&feedback, fields)?;
                    (
                        "feedback",
                        feedback
                            .encode()
                            .map_err(|e| format!("重新编码失败：{e}"))?,
                    )
                }
                _ => return Err("relay 内层不是媒体数据报".into()),
            };
            if reencoded != envelope.inner {
                return Err("relay 内层重新编码不一致".into());
            }
            inner_name
        }
        _ => return Err("relay 校验收到非 relay 期望类型".into()),
    };
    if let Some(want) = fields.get("inner").and_then(Json::as_str) {
        if want != inner_name {
            return Err(format!("relay.inner {want} != {inner_name}"));
        }
    }
    Ok(format!(
        "{name}（relay tag={:#010x} inbound={} inner={inner_name}，{} 字节）",
        envelope.tag,
        envelope.inbound,
        bytes.len()
    ))
}

fn verify_invalid_datagram(name: &str, bytes: &[u8]) -> Result<String, String> {
    if let media::Datagram::Ignore(_) = media::classify_datagram(bytes) {
        return Ok(format!("{name}（按预期丢弃/拒绝）"));
    }
    // 兜底：分类器未丢弃时，三个媒体解码器必须至少一个报错（不能 panic/接受）。
    let rejected = media::MediaPacket::decode(bytes).is_err()
        || media::FecPacket::decode(bytes).is_err()
        || media::MediaFeedback::decode(bytes).is_err();
    if rejected {
        Ok(format!("{name}（解码器按预期拒绝）"))
    } else {
        Err(format!("{name}: 非法数据报被接受了"))
    }
}

fn recovery_field<'a>(vector: &'a Json, key: &str) -> Option<&'a Json> {
    vector
        .get(key)
        .or_else(|| vector.get("fields").and_then(|fields| fields.get(key)))
}

fn recovery_i64(vector: &Json, key: &str) -> Result<i64, String> {
    recovery_field(vector, key)
        .and_then(Json::as_i64)
        .ok_or_else(|| format!("fec_recovery 缺少整数 {key}"))
}

fn recovery_u16(vector: &Json, key: &str) -> Result<u16, String> {
    u16::try_from(recovery_i64(vector, key)?).map_err(|_| format!("fec_recovery.{key} 越界"))
}

fn verify_fec_recovery(vector: &Json, name: &str) -> Result<String, String> {
    let frame_hex = recovery_field(vector, "frame_hex")
        .and_then(Json::as_str)
        .ok_or("fec_recovery 缺少 frame_hex")?;
    let frame = hex_decode(frame_hex)?;
    let frame_bytes = u32::try_from(frame.len()).map_err(|_| "fec_recovery.frame_hex 过大")?;
    let frag_count = recovery_u16(vector, "frag_count")?;
    let fec_m = recovery_u16(vector, "fec_m")?;
    let parity_index = recovery_u16(vector, "parity_index")?;
    let missing_index = recovery_u16(vector, "missing_index")?;

    if media::frag_count_for(frame_bytes) != Some(frag_count) {
        return Err(format!(
            "frag_count {frag_count} 与 frame_bytes {frame_bytes} 不一致"
        ));
    }
    let members = media::fec_block_members(frag_count, fec_m, parity_index);
    if members.is_empty() {
        return Err("FEC 块为空（fec_m/parity_index 非法）".into());
    }
    if !members.contains(&missing_index) {
        return Err(format!(
            "missing_index {missing_index} 不在块成员 {members:?}"
        ));
    }
    if let Some(want_count) = recovery_field(vector, "block_count") {
        let want_count = want_count.as_i64().ok_or("block_count 应为整数")?;
        if members.len() as i64 != want_count {
            return Err("fec_recovery.block_count 与块映射不一致".into());
        }
    }
    if let Some(want) = recovery_field(vector, "block_members") {
        let want = want.as_arr().ok_or("block_members 应为数组")?;
        if want.len() != members.len() {
            return Err("block_members 长度不一致".into());
        }
        for (got, expect) in want.iter().zip(&members) {
            if got.as_i64() != Some(i64::from(*expect)) {
                return Err("block_members 不一致".into());
            }
        }
    }
    let parity_len = media::fec_parity_len(frame_bytes, frag_count, fec_m, parity_index)
        .ok_or("fec_parity_len 计算失败")?;
    if let Some(want_len) = recovery_field(vector, "parity_len") {
        let want_len = want_len.as_i64().ok_or("parity_len 应为整数")?;
        if parity_len as i64 != want_len {
            return Err("fec_recovery.parity_len 不一致".into());
        }
    }
    let parity = media::fec_build_parity(&frame, frame_bytes, frag_count, fec_m, parity_index)
        .ok_or("fec_build_parity 失败")?;
    if let Some(want_hex) = recovery_field(vector, "parity_hex").and_then(Json::as_str) {
        if hex_encode(&parity) != want_hex {
            return Err("fec_recovery.parity_hex 不一致".into());
        }
    }

    let expected = media::frag_payload(&frame, frame_bytes, missing_index, frag_count)
        .ok_or("missing_index 对应分片不存在")?;
    let mut present = Vec::with_capacity(members.len());
    for index in &members {
        if *index != missing_index {
            let frag = media::frag_payload(&frame, frame_bytes, *index, frag_count)
                .ok_or("块成员分片不存在")?;
            present.push((*index, frag));
        }
    }
    let recovered = media::fec_recover(
        &parity,
        frame_bytes,
        frag_count,
        fec_m,
        parity_index,
        &present,
        missing_index,
    )
    .ok_or("单丢片 FEC 恢复失败")?;
    if recovered != expected {
        return Err(format!(
            "单丢片恢复结果不一致（{}B vs {}B）",
            recovered.len(),
            expected.len()
        ));
    }

    // 同块丢两片时 XOR 不足，不得恢复出正确数据。
    if members.len() < 2 {
        return Err("双丢片断言要求块内至少 2 个数据片".into());
    }
    let second_index = recovery_field(vector, "second_missing_index")
        .map(|value| {
            value
                .as_i64()
                .ok_or("second_missing_index 应为整数")
                .and_then(|v| u16::try_from(v).map_err(|_| "second_missing_index 越界".into()))
        })
        .transpose()?
        .unwrap_or_else(|| {
            members
                .iter()
                .copied()
                .find(|index| *index != missing_index)
                .expect("块内至少有两个成员")
        });
    if second_index == missing_index || !members.contains(&second_index) {
        return Err("second_missing_index 必须是同块内另一片".into());
    }
    let mut present_two_lost = Vec::with_capacity(members.len());
    for index in &members {
        if *index != missing_index && *index != second_index {
            let frag = media::frag_payload(&frame, frame_bytes, *index, frag_count)
                .ok_or("块成员分片不存在")?;
            present_two_lost.push((*index, frag));
        }
    }
    if media::fec_recover(
        &parity,
        frame_bytes,
        frag_count,
        fec_m,
        parity_index,
        &present_two_lost,
        missing_index,
    )
    .as_deref()
        == Some(expected)
    {
        return Err("丢两片时不应恢复出正确数据".into());
    }
    let expected_second = media::frag_payload(&frame, frame_bytes, second_index, frag_count)
        .ok_or("second_missing_index 对应分片不存在")?;
    if media::fec_recover(
        &parity,
        frame_bytes,
        frag_count,
        fec_m,
        parity_index,
        &present_two_lost,
        second_index,
    )
    .as_deref()
        == Some(expected_second)
    {
        return Err("丢两片时不应恢复出第二个正确分片".into());
    }

    Ok(format!(
        "{name}（n={frag_count} m={fec_m} j={parity_index} 丢片 {missing_index} 恢复 {}B，双丢片失败）",
        expected.len()
    ))
}

// ---------------------------------------------------------------- 向量生成

fn jnum(v: i64) -> Json {
    Json::Num(v)
}

fn jstr(v: &str) -> Json {
    Json::str(v)
}

fn obj(items: Vec<(&str, Json)>) -> Json {
    Json::Obj(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn msg_vector(
    name: &str,
    direction: &str,
    msg: lrc_proto::Message<'_>,
    fields: Json,
    notes: &str,
) -> Json {
    let kind = message_name(&msg).to_string();
    let hex = hex_encode(&msg.encode());
    obj(vec![
        ("name", jstr(name)),
        ("kind", jstr("message")),
        ("message", jstr(&kind)),
        ("direction", jstr(direction)),
        ("hex", jstr(&hex)),
        ("fields", fields),
        ("notes", jstr(notes)),
    ])
}

fn caps_fields(c: &lrc_proto::Caps) -> Json {
    obj(vec![
        ("features", jnum(i64::from(c.features))),
        ("max_fps", jnum(i64::from(c.max_fps))),
        ("max_block_size", jnum(i64::from(c.max_block_size))),
        ("codec_mask", jnum(i64::from(c.codec_mask))),
        ("audio_mask", jnum(i64::from(c.audio_mask))),
    ])
}

fn caps_vectors() -> Vec<Json> {
    use lrc_proto::{audio_bits, codec_bits, feature_bits, Caps, Message};

    let basic = Caps {
        features: feature_bits::WINDOW_MODE
            | feature_bits::AUDIO_OPUS
            | feature_bits::VIDEO_H264
            | feature_bits::FRAME_RATE_HINT,
        max_fps: 120,
        max_block_size: 128,
        codec_mask: codec_bits::LOSSLESS | codec_bits::JPEG | codec_bits::H264,
        audio_mask: audio_bits::OPUS,
    };
    let blocks_only = Caps {
        features: feature_bits::MULTI_DISPLAY | feature_bits::KEYBOARD | feature_bits::IME,
        max_fps: 30,
        max_block_size: 64,
        codec_mask: codec_bits::BLOCKS,
        audio_mask: 0,
    };
    let view_only = Caps {
        features: feature_bits::WINDOW_MODE | feature_bits::VIEW_ONLY | feature_bits::MULTI_DISPLAY,
        max_fps: 30,
        max_block_size: 64,
        codec_mask: codec_bits::BLOCKS,
        audio_mask: 0,
    };
    let empty = Caps::default();
    let unknown = Caps {
        features: 0x8000_0001,
        max_fps: 60,
        max_block_size: 64,
        codec_mask: 0x1f,
        audio_mask: 1,
    };
    vec![
        msg_vector(
            "client_caps-basic",
            "C2H",
            Message::ClientCaps(basic),
            caps_fields(&basic),
            "窗口+音频+视频+帧率提示；10 字节小端固定载荷",
        ),
        msg_vector(
            "host_caps-blocks-only",
            "H2C",
            Message::HostCaps(blocks_only),
            caps_fields(&blocks_only),
            "被控端只开块模式（老客户端协商结果）",
        ),
        msg_vector(
            "host_caps-view-only",
            "H2C",
            Message::HostCaps(view_only),
            caps_fields(&view_only),
            "Harmony 投屏/协助：VIEW_ONLY 只有被控端会声明",
        ),
        msg_vector(
            "client_caps-empty",
            "C2H",
            Message::ClientCaps(empty),
            caps_fields(&empty),
            "全 0：双方 codec 交集为空 -> 回退块模式，不报错",
        ),
        msg_vector(
            "client_caps-unknown-bits",
            "C2H",
            Message::ClientCaps(unknown),
            caps_fields(&unknown),
            "未知 feature bit（bit31）保留，不得因不认识而断开",
        ),
    ]
}

/// 标题按 UTF-8 字符边界截断（与 lrc-proto 的编码规则一致），
/// 这样向量里的 fields 描述的就是真实线上内容。
fn truncate_title(title: &str) -> &str {
    let max = lrc_proto::MAX_WINDOW_TITLE;
    let mut end = title.len().min(max);
    while end > 0 && !title.is_char_boundary(end) {
        end -= 1;
    }
    &title[..end]
}

fn window_fields(list: &[lrc_proto::WindowInfo]) -> Json {
    let windows = list
        .iter()
        .map(|w| {
            obj(vec![
                ("id", jnum(i64::from(w.id))),
                ("x", jnum(i64::from(w.x))),
                ("y", jnum(i64::from(w.y))),
                ("w", jnum(i64::from(w.width))),
                ("h", jnum(i64::from(w.height))),
                ("flags", jnum(i64::from(w.flags))),
                ("title", jstr(truncate_title(&w.title))),
            ])
        })
        .collect();
    obj(vec![
        ("count", jnum(list.len() as i64)),
        ("windows", Json::Arr(windows)),
    ])
}

fn window_key_vectors() -> Vec<Json> {
    use lrc_proto::{Message, WindowKey};
    let mut vectors = Vec::new();
    for (name, request_id, scancode, extended, ctrl) in [
        ("window_key-enter", 2, 0x1c, false, false),
        ("window_key-ctrl-a", 3, 0x1e, false, true),
        ("window_key-left", 4, 0x4b, true, false),
        ("window_key-ctrl-left", u32::MAX, 0x4b, true, true),
    ] {
        let window_id = 0x80000002;
        vectors.push(msg_vector(
            name,
            "C2H",
            Message::WindowKey(WindowKey {
                request_id,
                window_id,
                scancode,
                extended,
                ctrl,
            }),
            obj(vec![
                ("request_id", jnum(request_id.into())),
                ("window_id", jnum(window_id.into())),
                ("scancode", jnum(scancode.into())),
                ("extended", Json::Bool(extended)),
                ("ctrl", Json::Bool(ctrl)),
            ]),
            "单窗口按键和整段文字共用请求编号及回执",
        ));
    }
    vectors
}

fn text_vectors() -> Vec<Json> {
    use lrc_proto::{text_status, Message, TextCommit, TextResult};
    let mut vectors = Vec::new();
    for (name, request_id, window_id, submit, text) in [
        ("text_commit-window", 1, 0x80000002, true, "中🙂"),
        (
            "text_commit-desktop",
            u32::MAX,
            0,
            false,
            "第一行\n\t第二行",
        ),
    ] {
        vectors.push(msg_vector(
            name,
            "C2H",
            Message::TextCommit(TextCommit {
                request_id,
                window_id,
                submit,
                text,
            }),
            obj(vec![
                ("request_id", jnum(request_id.into())),
                ("window_id", jnum(window_id.into())),
                ("submit", Json::Bool(submit)),
                ("text", jstr(text)),
            ]),
            "UTF-8 字节数与字符数不同，编号按无符号小端编码",
        ));
    }
    for (name, request_id, status) in [
        ("text_result-ok", 1, text_status::OK),
        ("text_result-focus", 2, text_status::FOCUS_CHANGED),
        ("text_result-uncertain", u32::MAX, text_status::UNCERTAIN),
    ] {
        vectors.push(msg_vector(
            name,
            "H2C",
            Message::TextResult(TextResult { request_id, status }),
            obj(vec![
                ("request_id", jnum(request_id.into())),
                ("status", jnum(status.into())),
            ]),
            "回执与原请求编号关联",
        ));
    }
    vectors
}

fn window_vectors() -> Vec<Json> {
    use lrc_proto::{
        capture_reason, window_flags, CaptureRect, FrameRate, Message, SelectWindow, WindowInfo,
        MAX_WINDOW_TITLE, WINDOW_DESKTOP, WINDOW_REFRESH,
    };
    let one = vec![WindowInfo {
        id: 5,
        x: -1920,
        y: 0,
        width: 800,
        height: 600,
        flags: window_flags::FOCUSED,
        title: "记事本 — 无标题".to_string(),
    }];
    let long_title = "窗".repeat(50);
    let many = vec![
        WindowInfo {
            id: 1,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            flags: window_flags::TOPMOST,
            title: "全屏浏览器 🚀 - Google Chrome".to_string(),
        },
        WindowInfo {
            id: 2,
            x: 100,
            y: 50,
            width: 640,
            height: 480,
            flags: window_flags::MINIMIZED | window_flags::CROSS_DISPLAY,
            title: long_title,
        },
        WindowInfo {
            id: 3,
            x: 200,
            y: -100,
            width: 24,
            height: 24,
            flags: 0,
            title: String::new(),
        },
    ];
    let mut out = Vec::new();
    out.push(msg_vector(
        "window_list-empty",
        "H2C",
        Message::WindowList(Vec::new()),
        window_fields(&[]),
        "count=0：没有可投送窗口，客户端显示空态并保持桌面模式",
    ));
    out.push(msg_vector(
        "window_list-one",
        "H2C",
        Message::WindowList(one.clone()),
        window_fields(&one),
        "单窗口 + 负坐标 + 中文标题",
    ));
    out.push(msg_vector(
        "window_list-three",
        "H2C",
        Message::WindowList(many.clone()),
        window_fields(&many),
        &format!("emoji / 最小化+跨屏 flags / 超长标题按字符截断到 {MAX_WINDOW_TITLE} 字节"),
    ));
    for (name, id, note) in [
        ("select_window-desktop", WINDOW_DESKTOP, "0 = 回整桌面"),
        (
            "select_window-refresh",
            WINDOW_REFRESH,
            "0xFFFFFFFF = 刷新列表哨兵",
        ),
        ("select_window-normal", 42, "普通窗口 id"),
    ] {
        let sel = SelectWindow { id };
        out.push(msg_vector(
            name,
            "C2H",
            Message::SelectWindow(sel),
            obj(vec![("id", jnum(i64::from(sel.id)))]),
            note,
        ));
    }
    for (name, rect, note) in [
        (
            "capture_rect-switch",
            CaptureRect {
                origin_x: -1920,
                origin_y: -200,
                width: 800,
                height: 600,
                reason: capture_reason::SWITCH,
            },
            "切换窗口：负 origin 合法（虚拟桌面可为负）",
        ),
        (
            "capture_rect-move",
            CaptureRect {
                origin_x: 100,
                origin_y: 50,
                width: 640,
                height: 480,
                reason: capture_reason::MOVE,
            },
            "移动：origin 变、尺寸不变",
        ),
        (
            "capture_rect-resize",
            CaptureRect {
                origin_x: 100,
                origin_y: 50,
                width: 1280,
                height: 720,
                reason: capture_reason::RESIZE,
            },
            "缩放：尺寸变化",
        ),
        (
            "capture_rect-desktop",
            CaptureRect {
                origin_x: 0,
                origin_y: 0,
                width: 1920,
                height: 1080,
                reason: capture_reason::DESKTOP,
            },
            "回桌面：viewport 恢复为整屏",
        ),
        (
            "capture_rect-max-viewport",
            CaptureRect {
                origin_x: 0,
                origin_y: 0,
                width: 16384,
                height: 16384,
                reason: capture_reason::OTHER,
            },
            "合法上限 16384；超过即客户端忽略",
        ),
    ] {
        out.push(msg_vector(
            name,
            "H2C",
            Message::CaptureRect(rect),
            obj(vec![
                ("origin_x", jnum(i64::from(rect.origin_x))),
                ("origin_y", jnum(i64::from(rect.origin_y))),
                ("width", jnum(i64::from(rect.width))),
                ("height", jnum(i64::from(rect.height))),
                ("reason", jnum(i64::from(rect.reason))),
            ]),
            note,
        ));
    }
    for fps in [0u16, 1, 60, 120, 999] {
        let fr = FrameRate { fps };
        out.push(msg_vector(
            &format!("frame_rate-{fps}"),
            "C2H",
            Message::FrameRate(fr),
            obj(vec![("fps", jnum(i64::from(fps)))]),
            "0 按 1、999 按 120 处理（消费端钳制，线格式原样）",
        ));
    }
    out
}

fn hmac_vectors() -> Vec<Json> {
    use hmac::{Hmac, Mac};
    use lrc_proto::{ClientHello, ServerHello, SessionRoute};
    use sha2::Sha256;

    let client = ClientHello {
        version: 1,
        client_id: [0x11u8; 16],
        nonce_c: [0x22u8; 16],
    };
    let server = ServerHello {
        version: 1,
        width: 1920,
        height: 1080,
        rotation: 0,
        nonce_s: [0x33u8; 16],
    };
    let password = "correct horse battery staple";
    let mut password_msg = [0u8; 32];
    password_msg[..16].copy_from_slice(&client.nonce_c);
    password_msg[16..].copy_from_slice(&server.nonce_s);
    let mut mac = Hmac::<Sha256>::new_from_slice(password.as_bytes()).expect("hmac");
    mac.update(&password_msg);
    let password_mac = hex_encode(&mac.finalize().into_bytes());

    let secret = "ab".repeat(32);
    let host_proof = hex_encode(&lrc_transport::account::proof(
        &secret,
        lrc_transport::account::Role::Host,
        client,
        server,
        SessionRoute::DirectUdp,
    ));
    let controller_proof = hex_encode(&lrc_transport::account::proof(
        &secret,
        lrc_transport::account::Role::Controller,
        client,
        server,
        SessionRoute::DirectUdp,
    ));
    let tunnel_proof = hex_encode(&lrc_transport::account::proof(
        &secret,
        lrc_transport::account::Role::Host,
        client,
        server,
        SessionRoute::Tunnel,
    ));
    let account_common = |name: &str, role: &str, route: &str, mac_hex: &str, note: &str| {
        obj(vec![
            ("name", jstr(name)),
            ("kind", jstr("hmac")),
            ("mode", jstr("account")),
            ("role", jstr(role)),
            ("secret", jstr(&secret)),
            ("client_id", jstr(&hex_encode(&client.client_id))),
            ("nonce_c", jstr(&hex_encode(&client.nonce_c))),
            ("nonce_s", jstr(&hex_encode(&server.nonce_s))),
            ("width", jnum(1920)),
            ("height", jnum(1080)),
            ("route", jstr(route)),
            ("mac", jstr(mac_hex)),
            ("notes", jstr(note)),
        ])
    };
    vec![
        obj(vec![
            ("name", jstr("auth-password-hmac")),
            ("kind", jstr("hmac")),
            ("mode", jstr("password")),
            ("password", jstr(password)),
            ("nonce_c", jstr(&hex_encode(&client.nonce_c))),
            ("nonce_s", jstr(&hex_encode(&server.nonce_s))),
            ("mac", jstr(&password_mac)),
            (
                "notes",
                jstr("password 模式：HMAC-SHA256(password, nonce_c || nonce_s)"),
            ),
        ]),
        account_common(
            "account-host-proof",
            "host",
            "direct_udp",
            &host_proof,
            "账号模式 HostProof：HMAC(secret, LRC/session/v1/host || SessionHello || ServerHello)",
        ),
        account_common(
            "account-controller-proof",
            "controller",
            "direct_udp",
            &controller_proof,
            "账号模式 Controller proof：角色标签不同 -> proof 不同",
        ),
        account_common(
            "account-host-proof-tunnel",
            "host",
            "ssh_tunnel",
            &tunnel_proof,
            "route 进转录：tunnel 的 proof 与 direct 不同",
        ),
    ]
}

fn invalid_vectors() -> Vec<Json> {
    vec![
        obj(vec![
            ("name", jstr("invalid-unknown-type")),
            ("kind", jstr("invalid")),
            ("hex", jstr("7f")),
            ("notes", jstr("未知消息类型必须丢弃而不是当成合法消息")),
        ]),
        obj(vec![
            ("name", jstr("invalid-empty")),
            ("kind", jstr("invalid")),
            ("hex", jstr("")),
            ("notes", jstr("空 payload")),
        ]),
        obj(vec![
            ("name", jstr("invalid-window-list-title-utf8")),
            ("kind", jstr("invalid")),
            (
                "hex",
                jstr("3301 01000000 00000000 00000000 40000000 40000000 00 0200 fffe"),
            ),
            ("notes", jstr("窗口标题非法 UTF-8：解码必须拒绝")),
        ]),
        obj(vec![
            ("name", jstr("invalid-caps-truncated")),
            ("kind", jstr("invalid")),
            ("hex", jstr("080d01000078008000")),
            ("notes", jstr("ClientCaps 载荷不足 10 字节")),
        ]),
    ]
}

// ---------------------------------------------------------------- v2 向量生成

const MEDIA_ID: u32 = 0x0102_0304;
const CAPTURE_TS: u64 = 1_700_000_000_000_000;
const SEND_TS: u64 = 1_700_000_000_000_500;

fn jbool(value: bool) -> Json {
    Json::Bool(value)
}

fn pattern_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
        .collect()
}

fn media_packet<'a>(
    payload: &'a [u8],
    frame_bytes: u32,
    frag_index: u16,
    frag_count: u16,
) -> media::MediaPacket<'a> {
    media::MediaPacket {
        kind: media::datagram::MEDIA_VIDEO,
        flags: media::packet_flags::KEY,
        media_id: MEDIA_ID,
        frame_id: 1,
        base_frame_id: 0,
        frag_index,
        frag_count,
        frame_bytes,
        capture_ts_us: CAPTURE_TS,
        send_ts_us: SEND_TS,
        fec_m: 0,
        payload,
    }
}

fn media_fields(p: &media::MediaPacket<'_>) -> Json {
    obj(vec![
        ("kind", jnum(i64::from(p.kind))),
        ("flags", jnum(i64::from(p.flags))),
        ("media_id", jnum(i64::from(p.media_id))),
        ("frame_id", jnum(i64::from(p.frame_id))),
        ("base_frame_id", jnum(i64::from(p.base_frame_id))),
        ("frag_index", jnum(i64::from(p.frag_index))),
        ("frag_count", jnum(i64::from(p.frag_count))),
        ("frame_bytes", jnum(i64::from(p.frame_bytes))),
        ("capture_ts_us", jnum(p.capture_ts_us as i64)),
        ("send_ts_us", jnum(p.send_ts_us as i64)),
        ("fec_m", jnum(i64::from(p.fec_m))),
        ("payload_len", jnum(p.payload.len() as i64)),
        ("is_key", jbool(p.is_key())),
        ("is_anchor", jbool(p.is_anchor())),
        ("is_last_frag", jbool(p.is_last_frag())),
    ])
}

fn fec_fields(p: &media::FecPacket<'_>, frag_count: u16) -> Json {
    let members = media::fec_block_members(frag_count, p.fec_m, p.parity_index)
        .into_iter()
        .map(|i| jnum(i64::from(i)))
        .collect();
    obj(vec![
        ("kind", jnum(i64::from(p.kind))),
        ("media_kind", jnum(i64::from(p.media_kind))),
        ("media_id", jnum(i64::from(p.media_id))),
        ("frame_id", jnum(i64::from(p.frame_id))),
        ("block_start", jnum(i64::from(p.block_start))),
        ("block_count", jnum(i64::from(p.block_count))),
        ("parity_index", jnum(i64::from(p.parity_index))),
        ("fec_m", jnum(i64::from(p.fec_m))),
        ("send_ts_us", jnum(p.send_ts_us as i64)),
        ("payload_len", jnum(p.payload.len() as i64)),
        ("frag_count", jnum(i64::from(frag_count))),
        ("block_members", Json::Arr(members)),
        ("parity_hex", jstr(&hex_encode(p.payload))),
    ])
}

fn feedback_fields(f: &media::MediaFeedback, recv_bytes: Json) -> Json {
    obj(vec![
        ("flags", jnum(i64::from(f.flags))),
        ("feedback_seq", jnum(i64::from(f.feedback_seq))),
        ("media_id", jnum(i64::from(f.media_id))),
        ("frame_id", jnum(i64::from(f.frame_id))),
        ("highest_seen", jnum(i64::from(f.highest_seen))),
        ("recv_bytes", recv_bytes),
        ("recv_bitrate_bps", jnum(i64::from(f.recv_bitrate_bps))),
        ("delay_gradient_us", jnum(i64::from(f.delay_gradient_us))),
        ("loss_permille", jnum(i64::from(f.loss_permille))),
        ("fec_recovered", jnum(i64::from(f.fec_recovered))),
        ("decode_ms", jnum(i64::from(f.decode_ms))),
        ("present_ms", jnum(i64::from(f.present_ms))),
        ("display_hz", jnum(i64::from(f.display_hz))),
        ("target_fps", jnum(i64::from(f.target_fps))),
        ("fec_observed_pct", jnum(i64::from(f.fec_observed_pct))),
        ("late_drop", jnum(i64::from(f.late_drop))),
    ])
}

fn clock_fields(c: &media::ClockSync) -> Json {
    obj(vec![
        ("kind", jnum(i64::from(c.kind))),
        ("seq", jnum(i64::from(c.seq))),
        ("t0_us", jnum(c.t0_us as i64)),
        ("t1_us", jnum(c.t1_us as i64)),
        ("t2_us", jnum(c.t2_us as i64)),
        ("t3_us", jnum(c.t3_us as i64)),
    ])
}

fn media_caps_fields(c: &media::MediaCaps) -> Json {
    obj(vec![
        ("features_ext", jnum(i64::from(c.features_ext))),
        ("codec_mask_ext", jnum(i64::from(c.codec_mask_ext))),
        ("max_width", jnum(i64::from(c.max_width))),
        ("max_height", jnum(i64::from(c.max_height))),
        ("max_refresh_hz", jnum(i64::from(c.max_refresh_hz))),
        ("flags", jnum(i64::from(c.flags))),
        ("max_bitrate_kbps", jnum(i64::from(c.max_bitrate_kbps))),
        ("min_bitrate_kbps", jnum(i64::from(c.min_bitrate_kbps))),
        ("fec_max_pct", jnum(i64::from(c.fec_max_pct))),
        ("max_fps", jnum(i64::from(c.max_fps))),
    ])
}

fn merge_fields(base: Json, extra: Vec<(&str, Json)>) -> Json {
    match base {
        Json::Obj(mut items) => {
            items.extend(
                extra
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value)),
            );
            Json::Obj(items)
        }
        other => other,
    }
}

fn wrap_relay(tag: u32, inbound: bool, inner: &[u8]) -> Vec<u8> {
    let prefix = if inbound {
        media::RELAY_ENVELOPE_IN
    } else {
        media::RELAY_ENVELOPE_OUT
    };
    let mut out = Vec::with_capacity(media::RELAY_ENVELOPE_LEN + inner.len());
    out.push(prefix);
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(inner);
    out
}

fn datagram_vector(
    name: &str,
    datagram: &str,
    direction: &str,
    bytes: &[u8],
    fields: Json,
    notes: &str,
) -> Json {
    obj(vec![
        ("name", jstr(name)),
        ("kind", jstr("datagram")),
        ("datagram", jstr(datagram)),
        ("direction", jstr(direction)),
        ("hex", jstr(&hex_encode(bytes))),
        ("fields", fields),
        ("notes", jstr(notes)),
    ])
}

fn invalid_datagram_vector(name: &str, bytes: &[u8], notes: &str) -> Json {
    obj(vec![
        ("name", jstr(name)),
        ("kind", jstr("invalid_datagram")),
        ("hex", jstr(&hex_encode(bytes))),
        ("notes", jstr(notes)),
    ])
}

fn push_media_vector(
    out: &mut Vec<Json>,
    name: &str,
    datagram: &str,
    direction: &str,
    packet: &media::MediaPacket<'_>,
    notes: &str,
) {
    let bytes = packet.encode().expect("media 向量编码");
    out.push(datagram_vector(
        name,
        datagram,
        direction,
        &bytes,
        media_fields(packet),
        notes,
    ));
}

fn push_fec_vector(
    out: &mut Vec<Json>,
    name: &str,
    direction: &str,
    packet: &media::FecPacket<'_>,
    frag_count: u16,
    notes: &str,
) {
    let bytes = packet.encode().expect("fec 向量编码");
    out.push(datagram_vector(
        name,
        "fec",
        direction,
        &bytes,
        fec_fields(packet, frag_count),
        notes,
    ));
}

struct RawMediaPacket<'a> {
    kind: u8,
    flags: u8,
    media_id: u32,
    frame_id: u32,
    base_frame_id: u32,
    frag_index: u16,
    frag_count: u16,
    frame_bytes: u32,
    capture_ts_us: u64,
    send_ts_us: u64,
    payload_len: u16,
    fec_m: u16,
    reserved: u16,
    payload: &'a [u8],
}

impl RawMediaPacket<'_> {
    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(media::MediaPacket::HEADER_LEN + self.payload.len());
        out.push(self.kind);
        out.push(self.flags);
        out.extend_from_slice(&self.media_id.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.base_frame_id.to_le_bytes());
        out.extend_from_slice(&self.frag_index.to_le_bytes());
        out.extend_from_slice(&self.frag_count.to_le_bytes());
        out.extend_from_slice(&self.frame_bytes.to_le_bytes());
        out.extend_from_slice(&self.capture_ts_us.to_le_bytes());
        out.extend_from_slice(&self.send_ts_us.to_le_bytes());
        out.extend_from_slice(&self.payload_len.to_le_bytes());
        out.extend_from_slice(&self.fec_m.to_le_bytes());
        out.extend_from_slice(&self.reserved.to_le_bytes());
        out.extend_from_slice(self.payload);
        out
    }
}

fn raw_media<'a>(
    payload: &'a [u8],
    frame_bytes: u32,
    frag_index: u16,
    frag_count: u16,
) -> RawMediaPacket<'a> {
    RawMediaPacket {
        kind: media::datagram::MEDIA_VIDEO,
        flags: media::packet_flags::KEY,
        media_id: MEDIA_ID,
        frame_id: 9,
        base_frame_id: 0,
        frag_index,
        frag_count,
        frame_bytes,
        capture_ts_us: CAPTURE_TS,
        send_ts_us: SEND_TS,
        payload_len: payload.len() as u16,
        fec_m: 0,
        reserved: 0,
        payload,
    }
}

fn media_vectors() -> Vec<Json> {
    use media::{datagram, packet_flags};

    let mut out = Vec::new();

    // 合法视频分片：最小 1B、单分片 1155B、分片边界、回绕、flags、anchor、FEC 保护、EOS。
    let frame = pattern_bytes(1, 0x11);
    push_media_vector(
        &mut out,
        "media_video-min-1b",
        "media_video",
        "H2C",
        &media_packet(&frame, 1, 0, 1),
        "最小帧：frame_bytes=1、frag_count=1、载荷 1B",
    );

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX, 0x21);
    push_media_vector(
        &mut out,
        "media_video-max-1155b",
        "media_video",
        "H2C",
        &media_packet(&frame, media::MEDIA_PAYLOAD_MAX as u32, 0, 1),
        "单分片最大载荷 1155B（44B 头 -> 1199B 数据报）",
    );

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX + 1, 0x22);
    push_media_vector(
        &mut out,
        "media_video-frag-boundary-1156-frag0",
        "media_video",
        "H2C",
        &media_packet(&frame[..media::MEDIA_PAYLOAD_MAX], 1156, 0, 2),
        "1156B -> 2 片；非最后一片必须填满 1155B",
    );
    push_media_vector(
        &mut out,
        "media_video-frag-boundary-1156-frag1",
        "media_video",
        "H2C",
        &media_packet(&frame[media::MEDIA_PAYLOAD_MAX..], 1156, 1, 2),
        "最后一片 1B；frag_index+frag_count 共同决定期望长度",
    );

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 2, 0x23);
    push_media_vector(
        &mut out,
        "media_video-frag-boundary-2310-frag1",
        "media_video",
        "H2C",
        &media_packet(&frame[media::MEDIA_PAYLOAD_MAX..], 2310, 1, 2),
        "恰好 2×1155B：最后一片也是满片",
    );

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 2 + 1, 0x24);
    push_media_vector(
        &mut out,
        "media_video-frag-boundary-2311-frag2",
        "media_video",
        "H2C",
        &media_packet(&frame[media::MEDIA_PAYLOAD_MAX * 2..], 2311, 2, 3),
        "2311B -> 3 片，最后一片 1B",
    );

    let frame = pattern_bytes(2000, 0x25);
    let flags =
        packet_flags::KEY | packet_flags::YUV444 | packet_flags::HDR | packet_flags::TEN_BIT;
    let packet = media::MediaPacket {
        flags,
        frame_id: 0x0100,
        ..media_packet(&frame[..media::MEDIA_PAYLOAD_MAX], 2000, 0, 2)
    };
    push_media_vector(
        &mut out,
        "media_video-444-hdr",
        "media_video",
        "H2C",
        &packet,
        "444+HDR+10BIT 与编码配置一致；flags 按位断言",
    );

    let frame = pattern_bytes(100, 0x26);
    let packet = media::MediaPacket {
        flags: packet_flags::KEY | packet_flags::ANCHOR,
        frame_id: 0x0101,
        ..media_packet(&frame, 100, 0, 1)
    };
    push_media_vector(
        &mut out,
        "media_video-anchor-key",
        "media_video",
        "H2C",
        &packet,
        "PATCH 锚点：视频 KEY+ANCHOR，客户端替换基底但不进入 VIDEO",
    );

    let frame = pattern_bytes(10, 0x27);
    let packet = media::MediaPacket {
        frame_id: 1,
        ..media_packet(&frame, 10, 0, 1)
    };
    push_media_vector(
        &mut out,
        "media_video-frame-id-wrap-low",
        "media_video",
        "H2C",
        &packet,
        "frame_id 回绕后的低值 1（0 保留为非法）；比较按模 2^32",
    );

    let packet = media::MediaPacket {
        frame_id: u32::MAX,
        ..media_packet(&frame, 10, 0, 1)
    };
    push_media_vector(
        &mut out,
        "media_video-frame-id-max",
        "media_video",
        "H2C",
        &packet,
        "frame_id 上界 0xFFFFFFFF",
    );

    let frame = pattern_bytes(3000, 0x28);
    let packet = media::MediaPacket {
        flags: packet_flags::KEY | packet_flags::FEC_PROTECTED,
        fec_m: 1,
        frame_id: 77,
        ..media_packet(&frame[..media::MEDIA_PAYLOAD_MAX], 3000, 0, 3)
    };
    push_media_vector(
        &mut out,
        "media_video-fec-protected",
        "media_video",
        "H2C",
        &packet,
        "FEC_PROTECTED + fec_m=1；同帧各分片 fec_m 必须一致",
    );

    let frame = pattern_bytes(50, 0x29);
    let packet = media::MediaPacket {
        flags: packet_flags::KEY | packet_flags::EOS,
        frame_id: 0x0200,
        ..media_packet(&frame, 50, 0, 1)
    };
    push_media_vector(
        &mut out,
        "media_video-eos",
        "media_video",
        "H2C",
        &packet,
        "EOS：会话结束前最后一帧",
    );

    // 合法补丁分片：base 必须非 0，ANCHOR 只允许出现在视频帧。
    let blob = media::encode_patch_blob(&[]).expect("空补丁 blob");
    let patch = media::MediaPacket {
        kind: datagram::MEDIA_PATCH,
        flags: 0,
        frame_id: 42,
        base_frame_id: 41,
        frag_index: 0,
        frag_count: 1,
        frame_bytes: blob.len() as u32,
        capture_ts_us: CAPTURE_TS,
        send_ts_us: SEND_TS,
        fec_m: 0,
        payload: &blob,
        media_id: MEDIA_ID,
    };
    push_media_vector(
        &mut out,
        "media_patch-normal",
        "media_patch",
        "H2C",
        &patch,
        "补丁帧 base_frame_id=41 指向当前基底视频帧；不推进基底",
    );

    // relay 信封：0x90 入站 / 0x10 出站；先剥 5B 信封再按内层 kind 分流。
    let frame = pattern_bytes(200, 0x2a);
    let video = media::MediaPacket {
        frame_id: 7,
        ..media_packet(&frame, 200, 0, 1)
    };
    let inner = video.encode().expect("relay video");
    let tag = 0x1122_3344u32;
    let relay = wrap_relay(tag, true, &inner);
    let fields = merge_fields(
        media_fields(&video),
        vec![
            ("tag", jnum(i64::from(tag))),
            ("inbound", jbool(true)),
            ("inner", jstr("media_video")),
        ],
    );
    out.push(datagram_vector(
        "relay_media-video-inbound",
        "relay_media",
        "H2C",
        &relay,
        fields,
        "relay 入站 0x90 | tag | MediaPacket；内层重新编码必须回到原信封载荷",
    ));

    let patch_inner = patch.encode().expect("relay patch");
    let tag = 0xaabb_ccddu32;
    let relay = wrap_relay(tag, false, &patch_inner);
    let fields = merge_fields(
        media_fields(&patch),
        vec![
            ("tag", jnum(i64::from(tag))),
            ("inbound", jbool(false)),
            ("inner", jstr("media_patch")),
        ],
    );
    out.push(datagram_vector(
        "relay_media-patch-outbound",
        "relay_media",
        "H2C",
        &relay,
        fields,
        "relay 出站 0x10 | tag | 补丁分片",
    ));

    let feedback = media::MediaFeedback {
        flags: media::feedback_flags::RECOVERING,
        feedback_seq: 9,
        media_id: MEDIA_ID,
        frame_id: 7,
        highest_seen: 8,
        recv_bytes: 123_456,
        recv_bitrate_bps: 8_000_000,
        delay_gradient_us: -500,
        loss_permille: 12,
        fec_recovered: 3,
        decode_ms: 4,
        present_ms: 6,
        display_hz: 60,
        target_fps: 60,
        fec_observed_pct: 10,
        late_drop: 1,
    };
    let tag = 0x5566_7788u32;
    let relay = wrap_relay(tag, true, &feedback.encode().expect("relay feedback"));
    let fields = merge_fields(
        feedback_fields(&feedback, jnum(feedback.recv_bytes as i64)),
        vec![
            ("tag", jnum(i64::from(tag))),
            ("inbound", jbool(true)),
            ("inner", jstr("feedback")),
        ],
    );
    out.push(datagram_vector(
        "relay_media-feedback-inbound",
        "relay_media",
        "C2H",
        &relay,
        fields,
        "relay 内层 MediaFeedback（客户端 feedback 经 relay 回 host）",
    ));

    let control_inner = vec![datagram::CONTROL, 0x01, 0x00, 0x2a];
    out.push(datagram_vector(
        "control-v1-packet",
        "control",
        "C2H",
        &control_inner,
        obj(vec![
            ("inner_kind", jnum(1)),
            ("inner_len", jnum(3)),
            ("inner_hex", jstr(&hex_encode(&control_inner[1..]))),
        ]),
        "0x80 CONTROL 后是完整 v1 可靠 UDP 包（首字节 0x01 DATA）",
    ));

    let tag = 0x0bad_f00du32;
    let relay = wrap_relay(tag, true, &control_inner);
    out.push(datagram_vector(
        "relay_control-inbound",
        "relay_control",
        "H2C",
        &relay,
        obj(vec![
            ("tag", jnum(i64::from(tag))),
            ("inbound", jbool(true)),
            ("inner", jstr("control")),
            ("inner_kind", jnum(1)),
            ("inner_len", jnum(3)),
        ]),
        "relay 入站信封内层 0x80 CONTROL -> v1 DATA；先剥信封再分流",
    ));

    let v1_packet = vec![0x02u8, 0x00, 0x00, 0x00, 0x00];
    let tag = 0x0000_0001u32;
    let relay = wrap_relay(tag, false, &v1_packet);
    out.push(datagram_vector(
        "relay_control-v1-outbound",
        "relay_control",
        "C2H",
        &relay,
        obj(vec![
            ("tag", jnum(i64::from(tag))),
            ("inbound", jbool(false)),
            ("inner", jstr("control")),
            ("inner_kind", jnum(2)),
            ("inner_len", jnum(5)),
        ]),
        "relay 信封内层直接是 v1 可靠包（0x02 ACK），无需 0x80 包装",
    ));

    // 非法数据报：分类器必须 Ignore 或对应解码器报错（不 panic、不静默接受）。
    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX + 1, 0x30);
    let bad = raw_media(&frame[..media::MEDIA_PAYLOAD_MAX], 1156, 0, 3).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-frag-count-mismatch",
        &bad,
        "frag_count=3 与 ceil(1156/1155)=2 不符",
    ));

    let blob = media::encode_patch_blob(&[]).expect("空补丁 blob");
    let bad = RawMediaPacket {
        kind: datagram::MEDIA_PATCH,
        base_frame_id: 0,
        ..raw_media(&blob, blob.len() as u32, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-patch-base-zero",
        &bad,
        "补丁 base_frame_id 必须非 0",
    ));

    let bad = RawMediaPacket {
        base_frame_id: 5,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-base-nonzero",
        &bad,
        "视频帧 base_frame_id 必须为 0",
    ));

    let bad = RawMediaPacket {
        flags: media::packet_flags::ENCRYPTED,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-encrypted",
        &bad,
        "v2.0 flags.bit7 ENCRYPTED 必须 0",
    ));

    let bad = RawMediaPacket {
        reserved: 1,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-reserved",
        &bad,
        "MediaPacket.reserved 必须 0",
    ));

    let big = vec![0xaa; media::MEDIA_PAYLOAD_MAX + 1];
    let bad = raw_media(&big, big.len() as u32, 0, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-oversized-payload",
        &bad,
        "payload_len=1156 超过 1155 上限",
    ));

    let huge = vec![0xbb; 1200];
    let bad = raw_media(&huge, huge.len() as u32, 0, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-oversized-datagram",
        &bad,
        "数据报总长超过 1200B（MediaPacket 头 + 1200B 载荷）",
    ));

    let good = raw_media(&frame[..1], 1, 0, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-truncated-header",
        &good[..media::MediaPacket::HEADER_LEN - 1],
        "43B 不足固定头 44B",
    ));

    let bad = RawMediaPacket {
        flags: media::packet_flags::ANCHOR,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-anchor-without-key",
        &bad,
        "ANCHOR 必须同时 KEY=1",
    ));

    let bad = RawMediaPacket {
        kind: datagram::MEDIA_PATCH,
        base_frame_id: 5,
        flags: media::packet_flags::ANCHOR,
        ..raw_media(&blob, blob.len() as u32, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-patch-anchor",
        &bad,
        "补丁帧不得带 ANCHOR（ANCHOR 只允许视频 KEY+ANCHOR）",
    ));

    let bad = RawMediaPacket {
        frame_id: 0,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-frame-id-zero",
        &bad,
        "frame_id 0 保留为非法（回绕后的有效值从 1 开始）",
    ));

    let bad = RawMediaPacket {
        media_id: 0,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-media-id-zero",
        &bad,
        "media_id 必须来自 ServerHello.nonce_s 且非 0",
    ));

    let bad = raw_media(&frame[..1], 1, 2, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-frag-index",
        &bad,
        "frag_index 必须 < frag_count",
    ));

    let bad = raw_media(&[], 0, 0, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-frame-bytes-zero",
        &bad,
        "frame_bytes 必须 > 0",
    ));

    let bad = RawMediaPacket {
        fec_m: media::MAX_FEC_BLOCKS + 1,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-fec-m",
        &bad,
        "fec_m 超过 MAX_FEC_BLOCKS=256",
    ));

    let bad = RawMediaPacket {
        payload_len: 9,
        ..raw_media(&frame[..10], 1155, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-payload-len-mismatch",
        &bad,
        "payload_len=9 与实际剩余 10B 不符",
    ));

    let bad = raw_media(&frame[..100], 1155, 0, 1).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-short-payload",
        &bad,
        "单分片 frame_bytes=1155 但实际载荷仅 100B（非最后一片必须填满）",
    ));

    let bad = raw_media(&[], 1156, 1, 2).bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-zero-last-frag",
        &bad,
        "最后一片长度必须 ≥1（frag_count=2 但第二片为空）",
    ));

    let bad = RawMediaPacket {
        kind: 0x85,
        ..raw_media(&frame[..1], 1, 0, 1)
    }
    .bytes();
    out.push(invalid_datagram_vector(
        "invalid-video-unknown-kind",
        &bad,
        "0x85..0x8F 保留 kind 必须丢弃",
    ));

    out.push(invalid_datagram_vector(
        "invalid-relay-truncated",
        &[0x90, 0x00, 0x00, 0x00],
        "relay 信封不足 5B，parse_relay_envelope 返回 None 后按未知 kind 丢弃",
    ));

    out
}

fn caps_v2_vectors() -> Vec<Json> {
    use lrc_proto::Message;
    use media::{media_codec, media_feature, media_flags};

    let full = media::MediaCaps {
        features_ext: media_feature::REQUIRED
            | media_feature::CONGESTION_CONTROL
            | media_feature::FEC_XOR
            | media_feature::SESSION_CLOCK
            | media_feature::CONTENT_HINT
            | media_feature::HDR
            | media_feature::HEVC_444
            | media_feature::H264_444
            | media_feature::AV1
            | media_feature::AV1_444
            | media_feature::HIGH_REFRESH
            | media_feature::HW_DECODE
            | media_feature::TEN_BIT,
        codec_mask_ext: media_codec::BLOCKS | media_codec::VIDEO | media_codec::ALL_444,
        max_width: 3840,
        max_height: 2160,
        max_refresh_hz: 144,
        flags: media_flags::HDR
            | media_flags::TEN_BIT
            | media_flags::YUV444
            | media_flags::FEC
            | media_flags::CC
            | media_flags::CLOCK_SYNC
            | media_flags::PATCH
            | media_flags::LOW_POWER,
        max_bitrate_kbps: 50_000,
        min_bitrate_kbps: 2_000,
        fec_max_pct: 50,
        max_fps: 240,
    };
    let zero = media::MediaCaps::default();
    let unknown = media::MediaCaps {
        features_ext: media_feature::REQUIRED | 0x8000_0000 | 0x0002_0000,
        codec_mask_ext: media_codec::BLOCKS | media_codec::H264 | 0xfe00,
        max_width: 1920,
        max_height: 1080,
        max_refresh_hz: 60,
        flags: 0,
        max_bitrate_kbps: 20_000,
        min_bitrate_kbps: 1_000,
        fec_max_pct: 10,
        max_fps: 60,
    };
    let boundary = media::MediaCaps {
        features_ext: media_feature::REQUIRED | media_feature::FEC_XOR,
        codec_mask_ext: media_codec::BLOCKS | media_codec::H264,
        max_width: u16::MAX,
        max_height: u16::MAX,
        max_refresh_hz: 144,
        flags: media_flags::FEC,
        max_bitrate_kbps: u32::MAX,
        min_bitrate_kbps: u32::MAX,
        fec_max_pct: 50,
        max_fps: 240,
    };
    let common = media::MediaCaps {
        features_ext: media_feature::REQUIRED
            | media_feature::FEC_XOR
            | media_feature::SESSION_CLOCK
            | media_feature::CONTENT_HINT
            | media_feature::HW_DECODE,
        codec_mask_ext: media_codec::LOSSLESS
            | media_codec::JPEG
            | media_codec::H264
            | media_codec::HEVC,
        max_width: 1920,
        max_height: 1080,
        max_refresh_hz: 120,
        flags: media_flags::FEC | media_flags::CC | media_flags::CLOCK_SYNC | media_flags::PATCH,
        max_bitrate_kbps: 20_000,
        min_bitrate_kbps: 1_500,
        fec_max_pct: 10,
        max_fps: 120,
    };

    let mut out = vec![
        msg_vector(
            "media_caps-full",
            "C2H",
            Message::MediaCaps(full),
            media_caps_fields(&full),
            "24B 全字段：所有已知能力位/codec/边界上限（fec_max_pct=50、max_fps=240、refresh=144）",
        ),
        msg_vector(
            "media_caps-zero",
            "C2H",
            Message::MediaCaps(zero),
            media_caps_fields(&zero),
            "全 0：refresh/fps/fec 按默认归一（60/60/0），不是非法包",
        ),
        msg_vector(
            "media_caps-unknown-bits",
            "C2H",
            Message::MediaCaps(unknown),
            media_caps_fields(&unknown),
            "features_ext bit31/bit17、codec_mask_ext bit9..15 保留：必须原样保留并忽略",
        ),
        msg_vector(
            "media_caps-boundary",
            "H2C",
            Message::MediaCaps(boundary),
            media_caps_fields(&boundary),
            "边界：max_width/height=65535、bitrate=u32::MAX、fec=50、fps=240、refresh=144",
        ),
        msg_vector(
            "media_caps-common",
            "H2C",
            Message::MediaCaps(common),
            media_caps_fields(&common),
            "常见协商：H.264/HEVC + 块编码、120Hz、FEC 10%",
        ),
    ];

    for (name, reason, base, note) in [
        (
            "keyframe_request-loss",
            media::keyframe_reason::LOSS,
            0x0102_0304u32,
            "丢包触发：base_frame_id 指向请求重发的基底",
        ),
        (
            "keyframe_request-manual",
            media::keyframe_reason::MANUAL,
            0,
            "手动请求：base_frame_id=0 表示无特定基底",
        ),
    ] {
        let request = media::KeyframeRequest {
            reason,
            base_frame_id: base,
        };
        out.push(msg_vector(
            name,
            "C2H",
            Message::KeyframeRequest(request),
            obj(vec![
                ("reason", jnum(i64::from(reason))),
                ("base_frame_id", jnum(i64::from(base))),
            ]),
            note,
        ));
    }

    for (name, hint, note) in [
        (
            "content_hint-144hz-text",
            media::ContentHint {
                display_hz: 144,
                preferred_fps: 144,
                max_decode_fps: 120,
                flags: media::content_flags::TEXT_FIRST | media::content_flags::YUV444_FIRST,
            },
            "144Hz 屏幕 + 文本优先 + 4:4:4 优先；max_decode_fps 进入帧率协商",
        ),
        (
            "content_hint-low-power",
            media::ContentHint {
                display_hz: 60,
                preferred_fps: 30,
                max_decode_fps: 60,
                flags: media::content_flags::LOW_POWER | media::content_flags::HDR,
            },
            "省电模式：preferred_fps=30、flags 低功耗+HDR",
        ),
    ] {
        out.push(msg_vector(
            name,
            "C2H",
            Message::ContentHint(hint),
            obj(vec![
                ("display_hz", jnum(i64::from(hint.display_hz))),
                ("preferred_fps", jnum(i64::from(hint.preferred_fps))),
                ("max_decode_fps", jnum(i64::from(hint.max_decode_fps))),
                ("flags", jnum(i64::from(hint.flags))),
            ]),
            note,
        ));
    }

    for (name, control, note) in [
        (
            "media_control-bitrate",
            media::MediaControl {
                kind: media::media_control_kind::BITRATE,
                value: 8_000_000,
            },
            "码率 bps",
        ),
        (
            "media_control-resolution",
            media::MediaControl {
                kind: media::media_control_kind::RESOLUTION,
                value: (1920 << 16) | 1080,
            },
            "分辨率 (w<<16)+h",
        ),
    ] {
        out.push(msg_vector(
            name,
            "C2H",
            Message::MediaControl(control),
            obj(vec![
                ("kind", jnum(i64::from(control.kind))),
                ("value", jnum(i64::from(control.value))),
            ]),
            note,
        ));
    }

    out
}

fn feedback_vector(name: &str, feedback: &media::MediaFeedback, note: &str) -> Json {
    let bytes = feedback.encode().expect("feedback 向量编码");
    datagram_vector(
        name,
        "feedback",
        "C2H",
        &bytes,
        feedback_fields(feedback, jnum(feedback.recv_bytes as i64)),
        note,
    )
}

fn feedback_vectors() -> Vec<Json> {
    let normal = media::MediaFeedback {
        flags: 0,
        feedback_seq: 1,
        media_id: MEDIA_ID,
        frame_id: 10,
        highest_seen: 12,
        recv_bytes: 1_000_000,
        recv_bitrate_bps: 8_000_000,
        delay_gradient_us: 500,
        loss_permille: 5,
        fec_recovered: 2,
        decode_ms: 3,
        present_ms: 5,
        display_hz: 60,
        target_fps: 60,
        fec_observed_pct: 10,
        late_drop: 0,
    };
    let negative = media::MediaFeedback {
        flags: media::feedback_flags::RECOVERING | media::feedback_flags::KEYFRAME_MISSING,
        feedback_seq: 2,
        delay_gradient_us: -12_345,
        frame_id: 9,
        highest_seen: 13,
        recv_bytes: 1_010_000,
        recv_bitrate_bps: 7_500_000,
        loss_permille: 40,
        fec_recovered: 7,
        late_drop: 2,
        ..normal
    };
    let degraded = media::MediaFeedback {
        flags: media::feedback_flags::DEGRADED | media::feedback_flags::RECOVERING,
        feedback_seq: 3,
        delay_gradient_us: 2_000,
        loss_permille: 300,
        fec_recovered: 50,
        fec_observed_pct: 30,
        late_drop: 5,
        display_hz: 144,
        target_fps: 120,
        ..normal
    };
    let boundary = media::MediaFeedback {
        flags: media::feedback_flags::KEYFRAME_MISSING
            | media::feedback_flags::RECOVERING
            | media::feedback_flags::DEGRADED,
        feedback_seq: u32::MAX,
        media_id: MEDIA_ID,
        frame_id: u32::MAX,
        highest_seen: u32::MAX,
        recv_bytes: u64::MAX,
        recv_bitrate_bps: u32::MAX,
        delay_gradient_us: i32::MIN,
        loss_permille: 1000,
        fec_recovered: u16::MAX,
        decode_ms: u16::MAX,
        present_ms: u16::MAX,
        display_hz: 144,
        target_fps: 240,
        fec_observed_pct: 50,
        late_drop: u16::MAX,
    };
    let mut boundary_fields = feedback_fields(&boundary, jstr("18446744073709551615"));
    if let Json::Obj(items) = &mut boundary_fields {
        items.retain(|(key, _)| key != "recv_bytes");
        items.push(("recv_bytes".to_string(), jstr("18446744073709551615")));
    }

    let mut out = vec![
        feedback_vector("feedback-normal", &normal, "稳定状态：无标志位、loss=5‰、FEC 10%"),
        feedback_vector(
            "feedback-negative-gradient",
            &negative,
            "负延迟梯度 -12345us + 等 keyframe_missing/recovering 标志",
        ),
        feedback_vector(
            "feedback-degraded",
            &degraded,
            "降级：loss=300‰、fec=30%、late_drop=5、144Hz/120fps",
        ),
        datagram_vector(
            "feedback-boundaries",
            "feedback",
            "C2H",
            &boundary.encode().expect("feedback 边界向量编码"),
            boundary_fields,
            "边界：loss=1000、fec_observed=50、recv_bytes=u64::MAX（JSON 用十进制字符串）、i32::MIN 梯度、seq/frame_id=u32::MAX",
        ),
    ];

    // 非法 feedback：长度/取值范围/kind 任一不符即拒绝。
    let good = normal.encode().expect("feedback 基向量");
    let mut bad = good.clone();
    bad[34..36].copy_from_slice(&1001u16.to_le_bytes());
    out.push(invalid_datagram_vector(
        "invalid-feedback-loss-permille",
        &bad,
        "loss_permille=1001 超过 1000",
    ));
    let mut bad = good.clone();
    bad[46..48].copy_from_slice(&51u16.to_le_bytes());
    out.push(invalid_datagram_vector(
        "invalid-feedback-fec-pct",
        &bad,
        "fec_observed_pct=51 超过 50",
    ));
    let mut bad = good.clone();
    bad[6..10].copy_from_slice(&0u32.to_le_bytes());
    out.push(invalid_datagram_vector(
        "invalid-feedback-media-id-zero",
        &bad,
        "media_id=0",
    ));
    let mut bad = good.clone();
    bad[0] = 0x85;
    out.push(invalid_datagram_vector(
        "invalid-feedback-kind",
        &bad,
        "首字节不是 0x84",
    ));
    out.push(invalid_datagram_vector(
        "invalid-feedback-short",
        &good[..media::FEEDBACK_LEN - 1],
        "49B 不足固定 50B",
    ));
    let mut long = good.clone();
    long.push(0);
    out.push(invalid_datagram_vector(
        "invalid-feedback-long",
        &long,
        "51B 超过固定 50B",
    ));

    out
}

fn fec_recovery_vector(
    name: &str,
    frame: &[u8],
    fec_m: u16,
    parity_index: u16,
    missing_index: u16,
    second_missing_index: u16,
    note: &str,
) -> Json {
    let frame_bytes = u32::try_from(frame.len()).expect("fec recovery frame 长度");
    let frag_count = media::frag_count_for(frame_bytes).expect("fec recovery frag_count");
    let members = media::fec_block_members(frag_count, fec_m, parity_index);
    let block_count =
        media::fec_block_count(frag_count, fec_m, parity_index).expect("fec recovery block_count");
    let parity_len = media::fec_parity_len(frame_bytes, frag_count, fec_m, parity_index)
        .expect("fec recovery parity_len");
    let parity = media::fec_build_parity(frame, frame_bytes, frag_count, fec_m, parity_index)
        .expect("fec recovery parity");
    obj(vec![
        ("name", jstr(name)),
        ("kind", jstr("fec_recovery")),
        ("frame_hex", jstr(&hex_encode(frame))),
        ("frag_count", jnum(i64::from(frag_count))),
        ("fec_m", jnum(i64::from(fec_m))),
        ("parity_index", jnum(i64::from(parity_index))),
        ("missing_index", jnum(i64::from(missing_index))),
        (
            "second_missing_index",
            jnum(i64::from(second_missing_index)),
        ),
        (
            "block_members",
            Json::Arr(members.into_iter().map(|i| jnum(i64::from(i))).collect()),
        ),
        ("block_count", jnum(i64::from(block_count))),
        ("parity_len", jnum(parity_len as i64)),
        ("parity_hex", jstr(&hex_encode(&parity))),
        ("notes", jstr(note)),
    ])
}

fn fec_vectors() -> Vec<Json> {
    use media::datagram;

    let mut out = Vec::new();

    // 帧 12 片、m=3：block_start=parity_index，块映射 j, j+m, ...
    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 12, 0x41);
    let frame_bytes = frame.len() as u32;
    let frag_count = media::frag_count_for(frame_bytes).expect("fec frag_count");
    let fec_m = media::fec_blocks_for(frag_count, 25, 50, true);
    assert_eq!(fec_m, 3, "12 片 25% 应为 3 块");
    for parity_index in 0..fec_m {
        let parity = media::fec_build_parity(&frame, frame_bytes, frag_count, fec_m, parity_index)
            .expect("fec parity");
        let packet = media::FecPacket {
            kind: datagram::MEDIA_FEC,
            media_kind: datagram::MEDIA_VIDEO,
            media_id: MEDIA_ID,
            frame_id: 101,
            block_start: parity_index,
            block_count: media::fec_block_count(frag_count, fec_m, parity_index)
                .expect("fec block_count"),
            parity_index,
            fec_m,
            send_ts_us: SEND_TS,
            payload: &parity,
        };
        push_fec_vector(
            &mut out,
            &format!("fec-header-12frag-3block-j{parity_index}"),
            "H2C",
            &packet,
            frag_count,
            "FEC 头：block_start=parity_index；块成员 j, j+m, ...；parity 载荷为该块最大片长",
        );
    }

    // 最大块数边界：512 片、m=256、j=255。
    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 512, 0x42);
    let frame_bytes = frame.len() as u32;
    let frag_count = media::frag_count_for(frame_bytes).expect("fec 边界 frag_count");
    let fec_m = media::fec_blocks_for(frag_count, 50, 50, true);
    assert_eq!(fec_m, media::MAX_FEC_BLOCKS, "512 片 50% 应到 256 块上限");
    let parity_index = fec_m - 1;
    let parity = media::fec_build_parity(&frame, frame_bytes, frag_count, fec_m, parity_index)
        .expect("fec 边界 parity");
    let packet = media::FecPacket {
        kind: datagram::MEDIA_FEC,
        media_kind: datagram::MEDIA_VIDEO,
        media_id: MEDIA_ID,
        frame_id: 102,
        block_start: parity_index,
        block_count: media::fec_block_count(frag_count, fec_m, parity_index)
            .expect("fec 边界 block_count"),
        parity_index,
        fec_m,
        send_ts_us: SEND_TS,
        payload: &parity,
    };
    push_fec_vector(
        &mut out,
        "fec-header-max-blocks",
        "H2C",
        &packet,
        frag_count,
        "fec_m=256 上限、parity_index=255；块内只有 2 片",
    );

    // 最后一片短片：2311B -> 3 片，m=1，parity 长度仍为 1155B。
    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 2 + 1, 0x43);
    let frame_bytes = frame.len() as u32;
    let frag_count = media::frag_count_for(frame_bytes).expect("fec 短片 frag_count");
    let fec_m = media::fec_blocks_for(frag_count, 50, 50, true);
    let parity = media::fec_build_parity(&frame, frame_bytes, frag_count, fec_m, 0)
        .expect("fec 短片 parity");
    let packet = media::FecPacket {
        kind: datagram::MEDIA_FEC,
        media_kind: datagram::MEDIA_VIDEO,
        media_id: MEDIA_ID,
        frame_id: 103,
        block_start: 0,
        block_count: media::fec_block_count(frag_count, fec_m, 0).expect("fec 短片 block_count"),
        parity_index: 0,
        fec_m,
        send_ts_us: SEND_TS,
        payload: &parity,
    };
    push_fec_vector(
        &mut out,
        "fec-header-short-last-frag",
        "H2C",
        &packet,
        frag_count,
        "最后一片 1B，parity 长度按块内最大片（1155B）",
    );

    // 补丁帧 FEC：media_kind=0x82。
    let frame = pattern_bytes(3000, 0x44);
    let frame_bytes = frame.len() as u32;
    let frag_count = media::frag_count_for(frame_bytes).expect("fec patch frag_count");
    let fec_m = media::fec_blocks_for(frag_count, 50, 50, true);
    let parity = media::fec_build_parity(&frame, frame_bytes, frag_count, fec_m, 0)
        .expect("fec patch parity");
    let packet = media::FecPacket {
        kind: datagram::MEDIA_FEC,
        media_kind: datagram::MEDIA_PATCH,
        media_id: MEDIA_ID,
        frame_id: 104,
        block_start: 0,
        block_count: media::fec_block_count(frag_count, fec_m, 0).expect("fec patch block_count"),
        parity_index: 0,
        fec_m,
        send_ts_us: SEND_TS,
        payload: &parity,
    };
    push_fec_vector(
        &mut out,
        "fec-header-patch",
        "H2C",
        &packet,
        frag_count,
        "补丁帧 FEC：media_kind 必须与对应 MediaPacket.kind 一致（0x82）",
    );

    // 单丢片恢复（全片 / 短尾片 / 多块偏移）。
    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 6, 0x45);
    let frag_count = media::frag_count_for(frame.len() as u32).expect("fec recovery n6");
    let fec_m = media::fec_blocks_for(frag_count, 30, 50, true);
    assert_eq!(fec_m, 2, "6 片 30% 应为 2 块");
    out.push(fec_recovery_vector(
        "fec-recovery-n6-m2-j0",
        &frame,
        fec_m,
        0,
        2,
        4,
        "6 片、m=2、块 [0,2,4]：丢第 2 片可恢复，同块再丢第 4 片失败",
    ));
    out.push(fec_recovery_vector(
        "fec-recovery-n6-m2-j1",
        &frame,
        fec_m,
        1,
        5,
        1,
        "6 片、m=2、块 [1,3,5]：丢第 5 片（最后一片）可恢复",
    ));

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 2 + 1, 0x46);
    let frag_count = media::frag_count_for(frame.len() as u32).expect("fec recovery n3");
    let fec_m = media::fec_blocks_for(frag_count, 50, 50, true);
    out.push(fec_recovery_vector(
        "fec-recovery-short-last",
        &frame,
        fec_m,
        0,
        2,
        0,
        "最后一片只有 1B：恢复结果必须按 frame_bytes 截断",
    ));

    let frame = pattern_bytes(media::MEDIA_PAYLOAD_MAX * 8, 0x47);
    let frag_count = media::frag_count_for(frame.len() as u32).expect("fec recovery n8");
    let fec_m = media::fec_blocks_for(frag_count, 30, 50, true);
    assert_eq!(fec_m, 3, "8 片 30% 应为 3 块");
    out.push(fec_recovery_vector(
        "fec-recovery-n8-m3-j2",
        &frame,
        fec_m,
        2,
        5,
        2,
        "8 片、m=3、块 [2,5]：非零 parity 偏移 + 单丢片恢复",
    ));

    // 非法 FEC 包。
    let payload = vec![0xde, 0xad, 0xbe, 0xef];
    let good = media::FecPacket {
        kind: datagram::MEDIA_FEC,
        media_kind: datagram::MEDIA_VIDEO,
        media_id: MEDIA_ID,
        frame_id: 105,
        block_start: 0,
        block_count: 2,
        parity_index: 0,
        fec_m: 1,
        send_ts_us: SEND_TS,
        payload: &payload,
    }
    .encode()
    .expect("fec 基向量");
    for (name, mutate, note) in [
        (
            "invalid-fec-block-start",
            (12usize, 1u16),
            "block_start 必须等于 parity_index",
        ),
        (
            "invalid-fec-parity-index",
            (16usize, 1u16),
            "parity_index 必须 < fec_m",
        ),
        (
            "invalid-fec-m-zero",
            (18usize, 0u16),
            "fec_m=0 表示无 FEC，FEC 包本身非法",
        ),
        (
            "invalid-fec-block-count-zero",
            (14usize, 0u16),
            "block_count 必须 > 0",
        ),
    ] {
        let mut bad = good.clone();
        bad[mutate.0..mutate.0 + 2].copy_from_slice(&mutate.1.to_le_bytes());
        out.push(invalid_datagram_vector(name, &bad, note));
    }
    let mut bad = good.clone();
    bad[2] = 1;
    out.push(invalid_datagram_vector(
        "invalid-fec-flags",
        &bad,
        "FEC flags 保留位必须 0",
    ));
    let mut bad = good.clone();
    bad[3] = 1;
    out.push(invalid_datagram_vector(
        "invalid-fec-reserved0",
        &bad,
        "FEC reserved0 必须 0",
    ));
    let mut bad = good.clone();
    bad[30] = 1;
    out.push(invalid_datagram_vector(
        "invalid-fec-reserved1",
        &bad,
        "FEC reserved1 必须 0",
    ));
    let mut bad = good.clone();
    bad[1] = media::datagram::CONTROL;
    out.push(invalid_datagram_vector(
        "invalid-fec-media-kind",
        &bad,
        "media_kind 只能是 0x81/0x82",
    ));
    let mut bad = good.clone();
    bad[28..30].copy_from_slice(&3u16.to_le_bytes());
    out.push(invalid_datagram_vector(
        "invalid-fec-payload-len-mismatch",
        &bad,
        "payload_len=3 与实际 4B 不符",
    ));
    out.push(invalid_datagram_vector(
        "invalid-fec-truncated",
        &good[..media::FecPacket::HEADER_LEN - 1],
        "31B 不足固定头 32B",
    ));
    let big = vec![0u8; media::FEC_PAYLOAD_MAX];
    let mut wide = media::FecPacket {
        kind: datagram::MEDIA_FEC,
        media_kind: datagram::MEDIA_VIDEO,
        media_id: MEDIA_ID,
        frame_id: 106,
        block_start: 0,
        block_count: 1,
        parity_index: 0,
        fec_m: 1,
        send_ts_us: SEND_TS,
        payload: &big,
    }
    .encode()
    .expect("fec 超长基向量");
    wide[28..30].copy_from_slice(&(media::FEC_PAYLOAD_MAX as u16 + 1).to_le_bytes());
    wide.push(0);
    out.push(invalid_datagram_vector(
        "invalid-fec-oversized-payload",
        &wide,
        "FEC 载荷超过 1167B 上限",
    ));

    out
}

fn clock_vector(name: &str, direction: &str, clock: &media::ClockSync, note: &str) -> Json {
    let mut fields = clock_fields(clock);
    if let Some(sample) = clock.sample() {
        fields = merge_fields(
            fields,
            vec![
                ("rtt_us", jnum(sample.rtt_us as i64)),
                ("offset_us", jnum(sample.offset_us)),
            ],
        );
    }
    msg_vector(
        name,
        direction,
        lrc_proto::Message::ClockSync(*clock),
        fields,
        note,
    )
}

fn clock_vectors() -> Vec<Json> {
    let request = media::ClockSync::request(1, 1_000_000);
    let response = request.response(1_000_120, 1_000_180).with_t3(1_000_500);

    let wrap_request = media::ClockSync::request(0xffff_ffff, 0x0000_0010_0000_0000);
    let wrap_response = wrap_request
        .response(0x0000_0010_0000_0064, 0x0000_0010_0000_00c8)
        .with_t3(0x0000_0010_0000_0258);

    vec![
        clock_vector(
            "clock_sync-request",
            "C2H",
            &request,
            "request：填 t0/seq，t1/t2/t3=0（payload 38B）",
        ),
        clock_vector(
            "clock_sync-response",
            "H2C",
            &response,
            "response：host 回显 t0/seq 并填 t1/t2，client 填 t3；rtt=(t3-t0)-(t2-t1)，offset=(t1-t0+t2-t3)/2",
        ),
        clock_vector(
            "clock_sync-request-seq-wrap",
            "C2H",
            &wrap_request,
            "seq 回绕到 0xFFFFFFFF；四时间戳为大 u64",
        ),
        clock_vector(
            "clock_sync-response-seq-wrap",
            "H2C",
            &wrap_response,
            "seq=0xFFFFFFFF 的 response；RTT/offset 必须按 u64 差值计算",
        ),
    ]
}

fn write_vectors(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建 {}: {e}", dir.display()))?;
    let files: Vec<(&str, Vec<Json>)> = vec![
        ("caps.json", caps_vectors()),
        ("window.json", window_vectors()),
        ("text.json", text_vectors()),
        ("window-key.json", window_key_vectors()),
        ("hmac.json", hmac_vectors()),
        ("invalid.json", invalid_vectors()),
        ("media.json", media_vectors()),
        ("caps-v2.json", caps_v2_vectors()),
        ("feedback.json", feedback_vectors()),
        ("fec.json", fec_vectors()),
        ("clock.json", clock_vectors()),
    ];
    for (name, vectors) in files {
        let mut text = Json::Arr(vectors).to_pretty();
        text.push('\n');
        let path = dir.join(name);
        std::fs::write(&path, text).map_err(|e| format!("写入 {}: {e}", path.display()))?;
        println!("WROTE {}", path.display());
    }
    Ok(())
}

// ---------------------------------------------------------------- 校验入口

fn verify_dir(dir: &Path) -> Result<(u32, u32), String> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("读取 {} 失败：{e}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    entries.sort();
    if entries.is_empty() {
        return Err(format!("{} 里没有 JSON 向量", dir.display()));
    }
    let (mut pass, mut fail) = (0u32, 0u32);
    for path in entries {
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("读 {}: {e}", path.display()))?;
        let root = spec_json::parse(&text)
            .map_err(|e| format!("{}: JSON 解析失败：{e}", path.display()))?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?")
            .to_string();
        let vectors = match &root {
            Json::Arr(items) => items.clone(),
            single => vec![single.clone()],
        };
        for vector in &vectors {
            let name = vector
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("<unnamed>");
            match verify_vector(vector) {
                Ok(detail) => {
                    println!("PASS {file_name}/{name} — {detail}");
                    pass += 1;
                }
                Err(e) => {
                    println!("FAIL {file_name}/{name} — {e}");
                    fail += 1;
                }
            }
        }
    }
    Ok((pass, fail))
}

/// 找 spec/vectors：环境变量优先，其次从当前目录向上找。
fn default_vectors_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("LRC_SPEC_DIR") {
        return PathBuf::from(dir);
    }
    let mut cur = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = cur.join("spec").join("vectors");
        if candidate.is_dir() {
            return candidate;
        }
        if !cur.pop() {
            break;
        }
    }
    PathBuf::from("spec/vectors")
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut command = "verify";
    let mut dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "verify" => command = "verify",
            "gen" => command = "gen",
            "--dir" => {
                i += 1;
                dir = argv.get(i).map(PathBuf::from);
            }
            "-h" | "--help" => {
                println!("lrc-conformance verify|gen [--dir spec/vectors]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("lrc-conformance: 未知参数 {other}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let dir = dir.unwrap_or_else(default_vectors_dir);
    match command {
        "gen" => match write_vectors(&dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("lrc-conformance: {e}");
                ExitCode::from(1)
            }
        },
        _ => match verify_dir(&dir) {
            Ok((pass, fail)) => {
                println!("SUMMARY pass={pass} fail={fail} dir={}", dir.display());
                if fail == 0 {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            Err(e) => {
                eprintln!("lrc-conformance: {e}");
                ExitCode::from(1)
            }
        },
    }
}
