//! 最小 HTTP/1.1 服务端工具：只解析 GET/HEAD 请求头，响应统一 Connection: close。

use std::io::{self, Read, Write};
use std::net::TcpStream;

/// 请求头最大字节数。
const MAX_HEAD: usize = 16 * 1024;
/// 请求头最大数量。
const MAX_HEADERS: usize = 64;

#[derive(Debug)]
pub enum HttpError {
    /// 客户端在发送完整请求头之前关闭连接。
    Closed,
    Io(io::Error),
    BadRequest(&'static str),
    TooLarge,
}

impl From<io::Error> for HttpError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub target: String,
    #[allow(dead_code)]
    pub version: String,
    pub headers: Vec<(String, String)>,
    /// 请求头之后已经读进缓冲区的字节（WebSocket 升级后交给帧解析器）。
    pub leftover: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// 去掉查询串后的路径。
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("/")
    }
}

/// 从 TCP 流读取一条 HTTP 请求。
pub fn read_request(stream: &mut TcpStream) -> Result<Request, HttpError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Err(HttpError::Closed),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(end) = find_head_end(&buf) {
                    let leftover = buf[end..].to_vec();
                    return parse_head(&buf[..end], leftover);
                }
                if buf.len() > MAX_HEAD {
                    return Err(HttpError::TooLarge);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(HttpError::Io(e)),
        }
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

/// 解析已经以 `\r\n\r\n` 结尾的请求头。
pub fn parse_head(head: &[u8], leftover: Vec<u8>) -> Result<Request, HttpError> {
    let text = std::str::from_utf8(head).map_err(|_| HttpError::BadRequest("请求头不是 UTF-8"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(HttpError::BadRequest("缺少请求行"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or(HttpError::BadRequest("缺少方法"))?;
    let target = parts.next().ok_or(HttpError::BadRequest("缺少路径"))?;
    let version = parts
        .next()
        .ok_or(HttpError::BadRequest("缺少 HTTP 版本"))?;
    if parts.next().is_some() {
        return Err(HttpError::BadRequest("请求行字段过多"));
    }
    if !target.starts_with('/') {
        return Err(HttpError::BadRequest("只支持 origin-form 路径"));
    }
    if !version.starts_with("HTTP/1.") {
        return Err(HttpError::BadRequest("只支持 HTTP/1.x"));
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or(HttpError::BadRequest("请求头缺少冒号"))?;
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(HttpError::BadRequest("请求头名称为空"));
        }
        headers.push((name, value.trim().to_string()));
        if headers.len() > MAX_HEADERS {
            return Err(HttpError::BadRequest("请求头过多"));
        }
    }
    Ok(Request {
        method: method.to_string(),
        target: target.to_string(),
        version: version.to_string(),
        headers,
        leftover,
    })
}

/// WebSocket Origin 校验：默认只接受与 Host 同源的浏览器连接。
///
/// 非浏览器客户端（没有 Origin 头）放行；浏览器会带 Origin。
pub fn origin_allowed(request: &Request, allow_origins: &[String]) -> bool {
    let Some(origin) = request.header("origin") else {
        return true;
    };
    let origin = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    if allow_origins.iter().any(|allowed| {
        allowed
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(&origin)
    }) {
        return true;
    }
    let Some(host) = request.header("host") else {
        return false;
    };
    let host = host.trim().to_ascii_lowercase();
    origin == format!("http://{host}") || origin == format!("https://{host}")
}

/// 写出一条完整响应（带安全响应头，连接随后关闭）。
pub fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
    head_only: bool,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// 纯文本响应。
pub fn respond_text(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    text: &str,
    head_only: bool,
) -> io::Result<()> {
    respond(
        stream,
        status,
        reason,
        "text/plain; charset=utf-8",
        text.as_bytes(),
        &[],
        head_only,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(head: &str) -> Request {
        parse_head(head.as_bytes(), Vec::new()).expect("parse")
    }

    #[test]
    fn parses_request_line_and_headers() {
        let req =
            request("GET /ws?x=1 HTTP/1.1\r\nHost: 127.0.0.1:8088\r\nUpgrade: websocket\r\n\r\n");
        assert_eq!(req.method, "GET");
        assert_eq!(req.path(), "/ws");
        assert_eq!(req.header("host"), Some("127.0.0.1:8088"));
        assert_eq!(req.header("UPGRADE"), Some("websocket"));
    }

    #[test]
    fn rejects_malformed_requests() {
        assert!(parse_head(b"GET / HTTP/1.1\r\nbroken\r\n\r\n", Vec::new()).is_err());
        assert!(parse_head(b"GET nope HTTP/1.1\r\n\r\n", Vec::new()).is_err());
        assert!(parse_head(b"GET / HTTP/2.0\r\n\r\n", Vec::new()).is_err());
    }

    #[test]
    fn origin_must_match_host_or_allow_list() {
        let req = request(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:8088\r\nOrigin: http://127.0.0.1:8088\r\n\r\n",
        );
        assert!(origin_allowed(&req, &[]));
        let cross = request(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:8088\r\nOrigin: http://evil.example\r\n\r\n",
        );
        assert!(!origin_allowed(&cross, &[]));
        assert!(origin_allowed(&cross, &["http://evil.example".to_string()]));
        let no_origin = request("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:8088\r\n\r\n");
        assert!(origin_allowed(&no_origin, &[]));
    }
}
