//! 本地假 gRPC server → VideoClient → H.264 解码的端到端测试。
//!
//! 不依赖真机：生成一段 H.264（ffmpeg 不可用时跳过），用 h2 起一个最小 gRPC
//! 服务（ScrcpyService/onStart），验证 protobuf 解析、gRPC 分帧与解码链路。

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use bytes::Bytes;
use h2::server;
use http::{HeaderMap, Response};

use lrc_hdc::decoder::DecodePipeline;
use lrc_hdc::grpc::{connect_video, GrpcEvent};
use lrc_hdc::h264;

/// 生成指定尺寸的 H.264 Annex-B 码流；ffmpeg 不可用时返回 None（测试跳过）。
fn generate_h264_sized(width: u32, height: u32) -> Option<Vec<u8>> {
    let ffmpeg = lrc_video::resolve_ffmpeg(None);
    let output = Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc=size={width}x{height}:rate=30"),
            "-frames:v",
            "10",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "h264",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        println!(
            "跳过：ffmpeg 生成 H.264 失败（{}）",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    Some(output.stdout)
}

fn generate_h264() -> Option<Vec<u8>> {
    generate_h264_sized(320, 240)
}

fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn len_field(field: u64, bytes: &[u8], out: &mut Vec<u8>) {
    varint((field << 3) | 2, out);
    varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

/// 编码 ReplyMessage { payload: map<string, ParamValue> { "data": ParamValue{5: Annex-B} } }
fn encode_reply(data: &[u8]) -> Vec<u8> {
    let mut param = Vec::new();
    len_field(5, data, &mut param);
    let mut entry = Vec::new();
    len_field(1, b"data", &mut entry);
    len_field(2, &param, &mut entry);
    let mut message = Vec::new();
    len_field(1, &entry, &mut message);
    message
}

fn grpc_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn grpc_trailers_ok() -> HeaderMap {
    let mut trailers = HeaderMap::new();
    trailers.insert("grpc-status", "0".parse().unwrap());
    trailers
}

#[test]
fn fake_grpc_stream_decodes_to_bgra_frame() {
    let Some(sample) = generate_h264() else {
        return;
    };
    let sps = h264::find_sps(&sample).expect("生成的码流应含 SPS");
    assert_eq!((sps.width, sps.height), (320, 240));

    let (port_tx, port_rx) = mpsc::channel::<u16>();
    let server = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let _ = port_tx.send(port);
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut connection = server::handshake(tcp).await.expect("h2 server");
            println!("假 server: 连接已握手，等待 onStart");
            if let Some(result) = connection.accept().await {
                println!("假 server: 收到请求流：{:?}", result.as_ref().map(|(r, _)| r.uri().to_string()));
                if let Err(e) = &result {
                    println!("假 server accept 错误：{e}");
                }
                let Ok((request, mut respond)) = result else {
                    return;
                };
                let mut body = request.into_body();
                while body.data().await.is_some() {}
                let response = Response::builder()
                    .status(200)
                    .header("content-type", "application/grpc")
                    .body(())
                    .expect("response");
                let mut send = match respond.send_response(response, false) {
                    Ok(s) => s,
                    Err(e) => {
                        println!("假 server send_response 失败：{e}");
                        return;
                    }
                };
                let payload = encode_reply(&sample);
                println!("假 server: 已发响应头，准备发数据（{} 字节）", payload.len());
                if let Err(e) = send.send_data(Bytes::from(grpc_frame(&payload)), false) {
                    println!("假 server send_data 失败：{e}");
                }
                if let Err(e) = send.send_trailers(grpc_trailers_ok()) {
                    println!("假 server send_trailers 失败：{e}");
                }
                println!("假 server: 数据与 trailers 已提交");
                // 等客户端把数据读走再关闭连接（否则 TCP RST 会让客户端报 broken pipe）
                tokio::time::sleep(Duration::from_millis(1500)).await;
                match connection.accept().await {
                    Some(Ok((request, _respond))) => println!("假 server: 收到第二个请求 {}", request.uri()),
                    Some(Err(e)) => println!("假 server: 后续 accept 错误 {e}"),
                    None => println!("假 server: 连接已关闭"),
                }
            }
        });
    });

    let port = port_rx.recv_timeout(Duration::from_secs(5)).expect("端口");
    let mut stream = connect_video(port, 100 * 1024 * 1024).expect("gRPC 建流");
    let mut decoder = DecodePipeline::new();
    let mut decoded = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        match stream.next_event(Duration::from_millis(200)) {
            Some(GrpcEvent::Frame(data)) => {
                println!("客户端收到帧数据 {} 字节", data.len());
                match decoder.push(&data) {
                    Ok(Some(frame)) => {
                        println!("解码成功 {}x{}", frame.width, frame.height);
                        decoded = Some(frame);
                        break;
                    }
                    Ok(None) => println!("解码器未产帧（参数集/参考帧缺失？）"),
                    Err(e) => println!("解码失败：{e}"),
                }
            }
            Some(GrpcEvent::Error(e)) => panic!("视频流错误：{e}"),
            Some(GrpcEvent::Ended) => break,
            _ => {}
        }
    }
    let _ = stream.handle.stop();
    drop(stream);
    let _ = server.join();

    let frame = decoded.expect("应解出至少一帧");
    assert_eq!((frame.width, frame.height), (320, 240));
    assert_eq!(frame.bgra.len(), 320 * 240 * 4);
    // BGRA 全零是纯黑测试源之外的异常，至少要有一帧非全零
    assert!(frame.bgra.iter().any(|b| *b != 0), "解码帧不应是全黑");
}

/// H3 旋转/分辨率变化：SPS 变化必须重建解码器并按新尺寸出帧（规范 §4.2）。
#[test]
fn sps_size_change_recreates_decoder() {
    let Some(portrait) = generate_h264_sized(176, 320) else {
        return;
    };
    let Some(landscape) = generate_h264_sized(320, 176) else {
        return;
    };
    let mut decoder = DecodePipeline::new();
    // 第一代：竖屏
    let first = decoder.push(&portrait).expect("解码竖屏");
    let first = first.expect("应解出竖屏帧");
    assert_eq!((first.width, first.height), (176, 320));
    assert_eq!(decoder.take_size_changed(), Some((176, 320)));
    // 第二代：横屏（SPS 变化 → 重建解码器）
    let mut second_frame = None;
    for _ in 0..3 {
        if let Some(frame) = decoder.push(&landscape).expect("解码横屏") {
            second_frame = Some(frame);
            break;
        }
    }
    let second = second_frame.expect("应解出横屏帧");
    assert_eq!((second.width, second.height), (320, 176));
    assert!(decoder.take_size_changed().is_some(), "尺寸变化应通知会话");
}

#[test]
fn reply_message_encoding_round_trips_through_client_parser() {
    use lrc_hdc::proto::ReplyMessage;
    let data = [0u8, 0, 0, 1, 0x65, 0xAA, 0xBB];
    let message = encode_reply(&data);
    let reply = ReplyMessage::parse(&message).expect("解析");
    assert_eq!(reply.data(), Some(&data[..]));
}