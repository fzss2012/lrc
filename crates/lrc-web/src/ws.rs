//! RFC 6455 WebSocket 服务端的最小实现（只做本网关需要的部分）。
//!
//! - 握手：校验 Upgrade / Connection / Version / Key，计算 Sec-WebSocket-Accept。
//! - 读：客户端帧必须带掩码，支持分片、Ping/Pong/Close。
//! - 写：服务端帧不加掩码，多线程通过互斥锁整帧写出，保证帧不交错。

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use base64::Engine;
use sha1::{Digest, Sha1};

use crate::http::Request;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// 客户端单条消息上限。浏览器只会发输入/握手/剪贴板消息，2 MiB 足够。
pub const MAX_CLIENT_PAYLOAD: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

/// 校验 WebSocket 升级头并返回 Sec-WebSocket-Key。
pub fn validate_upgrade(request: &Request) -> Result<String, &'static str> {
    let upgrade = request.header("upgrade").unwrap_or("");
    if !upgrade
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("websocket"))
    {
        return Err("缺少 Upgrade: websocket");
    }
    let connection = request.header("connection").unwrap_or("");
    if !connection
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
    {
        return Err("缺少 Connection: Upgrade");
    }
    if request.header("sec-websocket-version") != Some("13") {
        return Err("只支持 Sec-WebSocket-Version: 13");
    }
    let key = request
        .header("sec-websocket-key")
        .ok_or("缺少 Sec-WebSocket-Key")?
        .trim();
    if key.is_empty() {
        return Err("Sec-WebSocket-Key 为空");
    }
    Ok(key.to_string())
}

/// 计算 Sec-WebSocket-Accept。
pub fn accept_key(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// 写出 101 Switching Protocols 响应。
pub fn write_handshake(stream: &mut TcpStream, key: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(key)
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

/// WebSocket 读取端。
pub struct Reader {
    stream: TcpStream,
    buf: Vec<u8>,
    pos: usize,
    fragmented: Option<(u8, Vec<u8>)>,
    max_payload: usize,
}

impl Reader {
    pub fn new(stream: TcpStream, prebuffer: Vec<u8>) -> Self {
        Self {
            stream,
            buf: prebuffer,
            pos: 0,
            fragmented: None,
            max_payload: MAX_CLIENT_PAYLOAD,
        }
    }

    fn compact(&mut self) {
        if self.pos == 0 {
            return;
        }
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 64 * 1024 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    fn ensure(&mut self, needed: usize) -> io::Result<()> {
        if self.buf.len().saturating_sub(self.pos) >= needed {
            return Ok(());
        }
        self.compact();
        let mut chunk = [0u8; 16 * 1024];
        while self.buf.len().saturating_sub(self.pos) < needed {
            let n = self.stream.read(&mut chunk)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "websocket 连接已关闭",
                ));
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
        Ok(())
    }

    // 读扩展长度时帧首仍是掩码和 payload 的偏移基准。整帧就绪后才推进 pos。
    fn peek(&mut self, n: usize) -> io::Result<&[u8]> {
        self.ensure(n)?;
        Ok(&self.buf[self.pos..self.pos + n])
    }

    /// 读取下一条完整消息；连接正常关闭（EOF）返回 Ok(None)。
    pub fn read_message(&mut self) -> io::Result<Option<Message>> {
        loop {
            self.compact();
            self.ensure(2)?;
            let b1 = self.buf[self.pos];
            let b2 = self.buf[self.pos + 1];
            if b1 & 0x70 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "websocket RSV 位非零",
                ));
            }
            let fin = b1 & 0x80 != 0;
            let opcode = b1 & 0x0f;
            if b2 & 0x80 == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "客户端 websocket 帧必须带掩码",
                ));
            }
            let short_len = usize::from(b2 & 0x7f);
            let (payload_len, ext_len) = match short_len {
                126 => {
                    let bytes = self.peek(4)?;
                    (usize::from(u16::from_be_bytes([bytes[2], bytes[3]])), 2)
                }
                127 => {
                    let bytes = self.peek(10)?;
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(&bytes[2..10]);
                    let len = u64::from_be_bytes(raw);
                    let len = usize::try_from(len).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidData, "websocket 帧过长")
                    })?;
                    (len, 8)
                }
                n => (n, 0),
            };
            if payload_len > self.max_payload {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("websocket 消息过大：{payload_len}"),
                ));
            }
            let header = 2 + ext_len + 4;
            self.ensure(header + payload_len)?;
            let mask_start = self.pos + 2 + ext_len;
            let mask = [
                self.buf[mask_start],
                self.buf[mask_start + 1],
                self.buf[mask_start + 2],
                self.buf[mask_start + 3],
            ];
            let payload_start = self.pos + header;
            let mut payload = self.buf[payload_start..payload_start + payload_len].to_vec();
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
            self.pos += header + payload_len;

            if opcode >= 0x8 {
                if !fin || payload_len > 125 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "非法 websocket 控制帧",
                    ));
                }
                return match opcode {
                    0x8 => {
                        let detail = if payload.len() >= 2 {
                            let code = u16::from_be_bytes([payload[0], payload[1]]);
                            let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
                            Some((code, reason))
                        } else {
                            None
                        };
                        Ok(Some(Message::Close(detail)))
                    }
                    0x9 => Ok(Some(Message::Ping(payload))),
                    0xA => Ok(Some(Message::Pong(payload))),
                    _ => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "未知 websocket 控制帧",
                    )),
                };
            }

            match opcode {
                0x1 | 0x2 => {
                    if self.fragmented.is_some() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "websocket 分片消息未结束",
                        ));
                    }
                    if fin {
                        return Ok(Some(if opcode == 0x1 {
                            Message::Text(payload)
                        } else {
                            Message::Binary(payload)
                        }));
                    }
                    self.fragmented = Some((opcode, payload));
                }
                0x0 => {
                    let Some((first_opcode, mut acc)) = self.fragmented.take() else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "没有起始帧的 websocket continuation",
                        ));
                    };
                    if acc.len() + payload.len() > self.max_payload {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "websocket 分片消息过大",
                        ));
                    }
                    acc.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(if first_opcode == 0x1 {
                            Message::Text(acc)
                        } else {
                            Message::Binary(acc)
                        }));
                    }
                    self.fragmented = Some((first_opcode, acc));
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "未知 websocket 数据帧",
                    ));
                }
            }
        }
    }
}

/// WebSocket 写入端（可克隆，内部共享同一把写锁）。
#[derive(Clone)]
pub struct Writer {
    stream: Arc<Mutex<TcpStream>>,
}

impl Writer {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            stream: Arc::new(Mutex::new(stream)),
        }
    }

    pub fn send(&self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let frame = encode_frame(opcode, payload);
        let mut stream = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        stream.write_all(&frame)?;
        stream.flush()
    }

    pub fn send_binary(&self, payload: &[u8]) -> io::Result<()> {
        self.send(0x2, payload)
    }

    pub fn send_pong(&self, payload: &[u8]) -> io::Result<()> {
        self.send(0xA, payload)
    }

    pub fn send_close(&self, code: u16, reason: &str) -> io::Result<()> {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        self.send(0x8, &payload)
    }
}

/// 服务端发送帧（FIN=1，不加掩码）。
pub fn encode_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));
    match payload.len() {
        0..=125 => frame.push(payload.len() as u8),
        126..=65_535 => {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(payload);
    frame
}

/// 客户端帧（带掩码），测试用。
#[cfg(test)]
pub fn encode_client_frame(opcode: u8, payload: &[u8], mask: [u8; 4], fin: bool) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(if fin { 0x80 } else { 0 } | (opcode & 0x0f));
    match payload.len() {
        0..=125 => frame.push(0x80 | payload.len() as u8),
        126..=65_535 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        _ => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(&mask);
    for (index, byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[index % 4]);
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn rfc_example_accept_key() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = TcpStream::connect(addr).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        (client, server)
    }

    #[test]
    fn extended_lengths_preserve_mask_and_next_frame() {
        let (mut client, server) = pair();
        let lengths = [125usize, 126, 149, 65535, 65536, 131072];
        let mut bytes = Vec::new();
        for n in lengths {
            bytes.extend(encode_client_frame(1, &vec![b'a'; n], [1, 7, 3, 9], true));
        }
        bytes.extend(encode_client_frame(2, b"next", [1, 2, 3, 4], true));
        let head = bytes.drain(..2).collect();
        let writer = thread::spawn(move || client.write_all(&bytes).unwrap());
        let mut reader = Reader::new(server, head);
        for n in lengths {
            assert_eq!(
                reader.read_message().unwrap(),
                Some(Message::Text(vec![b'a'; n]))
            );
        }
        assert_eq!(
            reader.read_message().unwrap(),
            Some(Message::Binary(b"next".to_vec()))
        );
        writer.join().unwrap();
    }

    #[test]
    fn reads_masked_binary_and_ping() {
        let (mut client, server) = pair();
        let writer = thread::spawn(move || {
            client
                .write_all(&encode_client_frame(0x2, b"hello", [1, 2, 3, 4], true))
                .expect("write");
            client
                .write_all(&encode_client_frame(0x9, b"pi", [5, 6, 7, 8], true))
                .expect("write");
        });
        let mut reader = Reader::new(server, Vec::new());
        assert_eq!(
            reader.read_message().expect("read"),
            Some(Message::Binary(b"hello".to_vec()))
        );
        assert_eq!(
            reader.read_message().expect("read"),
            Some(Message::Ping(b"pi".to_vec()))
        );
        writer.join().expect("join");
    }

    #[test]
    fn reassembles_fragmented_messages() {
        let (mut client, server) = pair();
        let writer = thread::spawn(move || {
            client
                .write_all(&encode_client_frame(0x2, b"he", [9, 8, 7, 6], false))
                .expect("write");
            client
                .write_all(&encode_client_frame(0x0, b"llo", [9, 8, 7, 6], true))
                .expect("write");
        });
        let mut reader = Reader::new(server, Vec::new());
        assert_eq!(
            reader.read_message().expect("read"),
            Some(Message::Binary(b"hello".to_vec()))
        );
        writer.join().expect("join");
    }

    #[test]
    fn rejects_unmasked_client_frame() {
        let (mut client, server) = pair();
        let writer = thread::spawn(move || {
            client
                .write_all(&encode_frame(0x2, b"nope"))
                .expect("write");
        });
        let mut reader = Reader::new(server, Vec::new());
        assert!(reader.read_message().is_err());
        writer.join().expect("join");
    }
}
