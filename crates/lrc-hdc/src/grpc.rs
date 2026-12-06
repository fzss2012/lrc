//! VideoClient：gRPC over hdc forward（规范 §4.1）。
//!
//! ScrcpyService 只有三个方法；这里用 h2 手写 gRPC（避免 tonic/protoc 依赖）：
//! - onStart：server-streaming，每条 ReplyMessage = 一帧；
//! - onRequestIDRFrame：unary，请求关键帧（规范要求 ≤1 次/2s，由 session 控制）；
//! - onEnd：unary，停止。
//!
//! 异步细节被封装在后台线程里：对外是阻塞 API + 事件通道。

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use h2::client;
use http::{Method, Request};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::proto::ReplyMessage;

/// 建流超时（TCP 连接 + 响应头）。
const STREAM_SETUP_TIMEOUT: Duration = Duration::from_secs(10);
/// unary（IDR/onEnd）超时。
const UNARY_TIMEOUT: Duration = Duration::from_secs(3);

const PATH_ON_START: &str = "/ScrcpyService/onStart";
const PATH_IDR: &str = "/ScrcpyService/onRequestIDRFrame";
const PATH_ON_END: &str = "/ScrcpyService/onEnd";

/// gRPC 事件（后台线程 → 会话线程）。
#[derive(Debug)]
pub enum GrpcEvent {
    /// 流建立完成（收到响应头）。
    Ready,
    /// 一帧 Annex-B H.264。
    Frame(Vec<u8>),
    /// 流异常结束（含 grpc-status 非 0）。
    Error(String),
    /// 设备侧正常结束流。
    Ended,
}

/// 后台命令。
#[derive(Debug)]
enum Cmd {
    RequestIdr,
    Stop,
}

/// 从 gRPC DATA 负载里切出完整消息（5 字节头：1 字节压缩标志 + 4 字节大端长度）。
///
/// 返回 (完整消息列表, 剩余未消费字节)。压缩标志非 0 时报错（规范不要求压缩）。
pub fn take_grpc_messages(buf: &[u8], max_message: usize) -> Result<(Vec<Vec<u8>>, Vec<u8>), String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while buf.len() - pos >= 5 {
        let compressed = buf[pos];
        if compressed != 0 {
            return Err(format!("不支持的 gRPC 压缩标志 {compressed}"));
        }
        let len = u32::from_be_bytes([
            buf[pos + 1],
            buf[pos + 2],
            buf[pos + 3],
            buf[pos + 4],
        ]) as usize;
        if len > max_message {
            return Err(format!("gRPC 消息 {len} 字节超过上限 {max_message}"));
        }
        if buf.len() - pos - 5 < len {
            break;
        }
        out.push(buf[pos + 5..pos + 5 + len].to_vec());
        pos += 5 + len;
    }
    Ok((out, buf[pos..].to_vec()))
}

/// 编码一个 gRPC 消息（5 字节头 + 负载）。
pub fn encode_grpc_message(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 后台线程句柄：clone 后可发命令。
#[derive(Clone)]
pub struct GrpcHandle {
    tx: UnboundedSender<Cmd>,
}

impl GrpcHandle {
    /// 请求关键帧（onRequestIDRFrame）。失败只影响恢复速度，不结束会话。
    pub fn request_idr(&self) -> HdcResult<()> {
        self.tx
            .send(Cmd::RequestIdr)
            .map_err(|_| HdcError::new(ErrorCode::Grpc, "gRPC 连接已关闭"))
    }

    /// 停止（onEnd）。
    pub fn stop(&self) -> HdcResult<()> {
        self.tx
            .send(Cmd::Stop)
            .map_err(|_| HdcError::new(ErrorCode::Grpc, "gRPC 连接已关闭"))
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// 视频流：事件接收端 + 命令句柄。
pub struct VideoStream {
    pub handle: GrpcHandle,
    pub events: Receiver<GrpcEvent>,
}

impl VideoStream {
    /// 阻塞取下一个事件；timeout 到时返回 None（静态画面无帧属正常，调用方不要判死）。
    pub fn next_event(&self, timeout: Duration) -> Option<GrpcEvent> {
        match self.events.recv_timeout(timeout) {
            Ok(ev) => Some(ev),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(GrpcEvent::Error("gRPC 线程已退出".into())),
        }
    }
}

/// 连接 127.0.0.1:<port>（hdc fport 的本地端）并启动 onStart 流。
///
/// 返回时会话已确认收到响应头（Ready）；建流失败返回 E_GRPC。
pub fn connect_video(port: u16, max_message: usize) -> HdcResult<VideoStream> {
    let (event_tx, event_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let worker_tx = event_tx.clone();
    thread::Builder::new()
        .name(format!("lrc-hdc-grpc-{port}"))
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = worker_tx.send(GrpcEvent::Error(format!("创建 runtime 失败：{e}")));
                    return;
                }
            };
            rt.block_on(run_stream(port, max_message, cmd_rx, worker_tx));
        })
        .map_err(|e| HdcError::new(ErrorCode::Grpc, format!("启动 gRPC 线程失败：{e}")))?;

    // 等第一个事件：Ready 表示建流成功；Error 表示失败
    match event_rx.recv_timeout(STREAM_SETUP_TIMEOUT) {
        Ok(GrpcEvent::Ready) => Ok(VideoStream {
            handle: GrpcHandle { tx: cmd_tx },
            events: event_rx,
        }),
        Ok(GrpcEvent::Error(msg)) => Err(HdcError::new(ErrorCode::Grpc, msg)),
        Ok(other) => Err(HdcError::new(
            ErrorCode::Grpc,
            format!("建流时收到意外事件：{other:?}"),
        )),
        Err(RecvTimeoutError::Timeout) => Err(HdcError::new(
            ErrorCode::Grpc,
            format!("gRPC 建流超时（{}s）", STREAM_SETUP_TIMEOUT.as_secs()),
        )),
        Err(RecvTimeoutError::Disconnected) => Err(HdcError::new(
            ErrorCode::Grpc,
            "gRPC 线程提前退出",
        )),
    }
}

async fn run_stream(
    port: u16,
    max_message: usize,
    mut cmd_rx: UnboundedReceiver<Cmd>,
    event_tx: Sender<GrpcEvent>,
) {
    match stream_inner(port, max_message, &mut cmd_rx, &event_tx).await {
        Ok(()) => {}
        Err(msg) => {
            let _ = event_tx.send(GrpcEvent::Error(msg));
        }
    }
}

fn send_event(tx: &Sender<GrpcEvent>, ev: GrpcEvent) {
    let _ = tx.send(ev);
}

async fn stream_inner(
    port: u16,
    max_message: usize,
    cmd_rx: &mut UnboundedReceiver<Cmd>,
    event_tx: &Sender<GrpcEvent>,
) -> Result<(), String> {
    let tcp = tokio::time::timeout(
        STREAM_SETUP_TIMEOUT,
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .map_err(|_| format!("连接 127.0.0.1:{port} 超时"))?
    .map_err(|e| format!("连接 127.0.0.1:{port} 失败：{e}"))?;
    let _ = tcp.set_nodelay(true);
    let (mut send_req, conn) = client::handshake(tcp)
        .await
        .map_err(|e| format!("HTTP/2 握手失败：{e}"))?;
    // 后台驱动连接（连接 future 必须被轮询）
    let _conn_task = tokio::spawn(async move {
        let _ = conn.await;
    });

    let uri = format!("http://127.0.0.1:{port}{PATH_ON_START}");
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("grpc-accept-encoding", "identity")
        .header("user-agent", "lrc-hdc/0.2")
        .body(())
        .map_err(|e| format!("构造 gRPC 请求失败：{e}"))?;
    let (resp_fut, mut send_stream) = send_req
        .send_request(request, false)
        .map_err(|e| format!("发送 onStart 请求失败：{e}"))?;
    // 空 Empty 消息 + 半关闭（server-streaming 只需要一个请求消息）
    send_stream
        .send_data(Bytes::from(encode_grpc_message(&crate::proto::encode_empty())), true)
        .map_err(|e| format!("发送 onStart 请求体失败：{e}"))?;

    let response = tokio::time::timeout(STREAM_SETUP_TIMEOUT, resp_fut)
        .await
        .map_err(|_| "等待 onStart 响应头超时".to_string())?
        .map_err(|e| format!("onStart 响应失败：{e}"))?;
    let status = response.status();
    let headers = response.headers().clone();
    let mut body = response.into_body();
    if status != http::StatusCode::OK {
        return Err(format!("onStart 返回 HTTP {status}"));
    }
    if let Some(code) = headers
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i32>().ok())
    {
        if code != 0 {
            let msg = headers
                .get("grpc-message")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            return Err(format!("onStart grpc-status={code} {msg}"));
        }
    }
    send_event(event_tx, GrpcEvent::Ready);

    let mut pending: Vec<u8> = Vec::new();
    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(Cmd::RequestIdr) => {
                        match unary(&mut send_req, PATH_IDR).await {
                            Ok(()) => log::debug!("gRPC onRequestIDRFrame ok"),
                            Err(e) => log::warn!("gRPC onRequestIDRFrame 失败：{e}"),
                        }
                    }
                    Some(Cmd::Stop) => {
                        let _ = unary(&mut send_req, PATH_ON_END).await;
                        send_event(event_tx, GrpcEvent::Ended);
                        return Ok(());
                    }
                    None => return Ok(()),
                }
            }
            chunk = body.data() => {
                match chunk {
                    Some(Ok(bytes)) => {
                        let len = bytes.len();
                        log::debug!("gRPC DATA {} 字节", len);
                        // 必须释放流控窗口，否则大 IDR 帧会被对端限流（h2 契约）
                        let _ = body.flow_control().release_capacity(len);
                        pending.extend_from_slice(&bytes);
                        match take_grpc_messages(&pending, max_message) {
                            Ok((messages, rest)) => {
                                pending = rest;
                                for message in messages {
                                    {
                                        let mut hex = String::with_capacity(message.len() * 3);
                                        for b in message.iter().take(48) {
                                            hex.push_str(&format!("{b:02x} "));
                                        }
                                        log::debug!("gRPC msg {} 字节: {hex}", message.len());
                                    }
                                    match ReplyMessage::parse(&message) {
                                        Ok(reply) => {
                                            log::debug!("gRPC ReplyMessage keys={:?}", reply.keys());
                                            if let Some(data) = reply.data() {
                                                if !data.is_empty() {
                                                    send_event(event_tx, GrpcEvent::Frame(data.to_vec()));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            send_event(event_tx, GrpcEvent::Error(format!("解析 ReplyMessage 失败：{e}")));
                                            return Ok(());
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                send_event(event_tx, GrpcEvent::Error(e));
                                return Ok(());
                            }
                        }
                    }
                    Some(Err(e)) => {
                        send_event(event_tx, GrpcEvent::Error(format!("读取视频流失败：{e}")));
                        return Ok(());
                    }
                    None => {
                        log::debug!("gRPC 流结束（data=None），pending={} 字节", pending.len());
                        // 数据读完：检查 trailers 的 grpc-status
                        let status = match body.trailers().await {
                            Ok(Some(trailers)) => {
                                let code = trailers
                                    .get("grpc-status")
                                    .and_then(|v| v.to_str().ok())
                                    .and_then(|v| v.parse::<i32>().ok())
                                    .unwrap_or(0);
                                let message = trailers
                                    .get("grpc-message")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("");
                                (code, message.to_string())
                            }
                            Ok(None) => (0, String::new()),
                            Err(e) => {
                                send_event(event_tx, GrpcEvent::Error(format!("读取 trailers 失败：{e}")));
                                return Ok(());
                            }
                        };
                        if status.0 != 0 {
                            send_event(event_tx, GrpcEvent::Error(format!("视频流结束 grpc-status={} {}", status.0, status.1)));
                        } else {
                            send_event(event_tx, GrpcEvent::Ended);
                        }
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// unary 调用（onRequestIDRFrame / onEnd）；只关心 grpc-status。
async fn unary(send_req: &mut client::SendRequest<Bytes>, path: &str) -> Result<(), String> {
    let uri = format!("http://127.0.0.1{}", path);
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .header("grpc-accept-encoding", "identity")
        .body(())
        .map_err(|e| e.to_string())?;
    let (resp_fut, mut send_stream) = send_req.send_request(request, false).map_err(|e| e.to_string())?;
    send_stream
        .send_data(Bytes::from(encode_grpc_message(&crate::proto::encode_empty())), true)
        .map_err(|e| e.to_string())?;
    let response = tokio::time::timeout(UNARY_TIMEOUT, resp_fut)
        .await
        .map_err(|_| "unary 响应超时".to_string())?
        .map_err(|e| e.to_string())?;
    let mut body = response.into_body();
    let mut trailer_status = 0i32;
    while let Some(chunk) = body.data().await {
        match chunk {
            Ok(bytes) => {
                let len = bytes.len();
                let _ = body.flow_control().release_capacity(len);
            }
            Err(e) => return Err(format!("unary 读取失败：{e}")),
        }
    }
    if let Ok(Some(trailers)) = body.trailers().await {
        trailer_status = trailers
            .get("grpc-status")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
    }
    if trailer_status != 0 {
        return Err(format!("grpc-status={trailer_status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_grpc_messages_across_chunk_boundaries() {
        let first = encode_grpc_message(b"hello");
        let second = encode_grpc_message(&[0u8; 300]);
        // 逐字节喂，验证分片重组
        let mut pending = Vec::new();
        let mut out: Vec<Vec<u8>> = Vec::new();
        for byte in first.iter().chain(second.iter()) {
            pending.push(*byte);
            let (mut msgs, rest) = take_grpc_messages(&pending, 1024).unwrap();
            out.append(&mut msgs);
            pending = rest;
        }
        assert!(pending.is_empty());
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], b"hello");
        assert_eq!(out[1].len(), 300);
    }

    #[test]
    fn rejects_oversized_and_compressed_messages() {
        let big = encode_grpc_message(&vec![0u8; 100]);
        assert!(take_grpc_messages(&big, 10).is_err());
        let mut compressed = encode_grpc_message(b"x");
        compressed[0] = 1;
        assert!(take_grpc_messages(&compressed, 1024).is_err());
    }

    #[test]
    fn empty_grpc_message_round_trips() {
        let framed = encode_grpc_message(&[]);
        assert_eq!(framed, vec![0u8, 0, 0, 0, 0]);
        let (msgs, rest) = take_grpc_messages(&framed, 1024).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].is_empty());
        assert!(rest.is_empty());
    }
}
