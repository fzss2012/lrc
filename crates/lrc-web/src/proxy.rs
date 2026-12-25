//! WebSocket ↔ lrc-host TCP 的二进制双向桥。
//!
//! 网关不解析 lrc 协议：浏览器在 WebSocket 里直接说 lrc v1 协议，
//! 因此画面/输入格式与桌面控制端保持同一套线格式。

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::ws::{Message, Reader, Writer};

pub fn bridge(tcp: TcpStream, mut ws_reader: Reader, ws_writer: Writer) -> io::Result<()> {
    let _ = tcp.set_nodelay(true);
    let tcp_writer = Arc::new(Mutex::new(tcp.try_clone()?));
    let mut tcp_reader = tcp;
    let ws_for_host = ws_writer.clone();
    let close_sent = Arc::new(AtomicBool::new(false));
    let host_close_sent = Arc::clone(&close_sent);

    let host_thread = thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            match tcp_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total = total.saturating_add(n as u64);
                    if ws_for_host.send_binary(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if !host_close_sent.swap(true, Ordering::AcqRel) {
            let _ = ws_for_host.send_close(1000, "host closed");
        }
        let _ = tcp_reader.shutdown(Shutdown::Both);
        total
    });

    let mut up = 0u64;
    loop {
        match ws_reader.read_message() {
            Ok(Some(Message::Binary(data))) | Ok(Some(Message::Text(data))) => {
                up = up.saturating_add(data.len() as u64);
                let mut writer = tcp_writer.lock().unwrap_or_else(|e| e.into_inner());
                if writer.write_all(&data).is_err() {
                    break;
                }
            }
            Ok(Some(Message::Ping(payload))) => {
                let _ = ws_writer.send_pong(&payload);
            }
            Ok(Some(Message::Pong(_))) => {}
            Ok(Some(Message::Close(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }

    if !close_sent.swap(true, Ordering::AcqRel) {
        let _ = ws_writer.send_close(1000, "bye");
    }
    if let Ok(stream) = tcp_writer.lock() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    let down = host_thread.join().unwrap_or(0);
    log::debug!("websocket 桥结束：上行 {up} 字节，下行 {down} 字节");
    Ok(())
}
