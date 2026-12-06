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
        M::VideoFrame(_) => "video_frame",
        M::VideoAu(_) => "video_au",
        M::AudioFrame(_) => "audio_frame",
        M::CursorShape(_) => "cursor_shape",
        M::CursorPos(_) => "cursor_pos",
        M::VideoAck(_) => "video_ack",
        M::Input(_) => "input_event",
        M::RequestFull => "request_full",
        M::DisplayList(_) => "display_list",
        M::SelectDisplay(_) => "select_display",
        M::WindowList(_) => "window_list",
        M::SelectWindow(_) => "select_window",
        M::CaptureRect(_) => "capture_rect",
        M::FrameRate(_) => "frame_rate",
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

fn write_vectors(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建 {}: {e}", dir.display()))?;
    let files: Vec<(&str, Vec<Json>)> = vec![
        ("caps.json", caps_vectors()),
        ("window.json", window_vectors()),
        ("hmac.json", hmac_vectors()),
        ("invalid.json", invalid_vectors()),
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
