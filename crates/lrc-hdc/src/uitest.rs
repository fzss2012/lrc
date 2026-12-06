//! uitest agent JSON-RPC（规范 §5.1）：裸 TCP / unix abstract 经 hdc fport。
//!
//! 同步 RPC：发一条 JSON、阻塞等一条响应（实测响应形如
//! {"result":null,"pts":1796479872312}；异常时含 exception 字段）。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{ErrorCode, HdcError, HdcResult};

/// 控制 RPC 超时（规范 §5.4：超时 2s 视为失败）。
pub const RPC_TIMEOUT: Duration = Duration::from_secs(2);
/// 单条响应最大长度（防止异常设备把内存打满）。
pub const MAX_RESPONSE: usize = 4 * 1024 * 1024;

const MODULE: &str = "com.ohos.devicetest.hypiumApiHelper";

/// uitest agent 客户端。
pub struct AgentClient {
    stream: TcpStream,
}

impl AgentClient {
    /// 连接本地转发端口（由 hdc fport 转到设备 agent socket）。
    pub fn connect(port: u16, timeout: Duration) -> HdcResult<Self> {
        let addr = ("127.0.0.1", port)
            .to_socket_addrs()
            .map_err(|e| HdcError::new(ErrorCode::Input, format!("解析 agent 地址失败：{e}")))?
            .next()
            .ok_or_else(|| HdcError::new(ErrorCode::Input, "agent 地址解析为空"))?;
        let stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| HdcError::new(ErrorCode::Input, format!("连接 uitest agent 失败：{e}")))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(RPC_TIMEOUT));
        let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
        Ok(Self { stream })
    }

    /// 发一条 JSON RPC 并等一条响应（解析为 JSON）。
    pub fn call(&mut self, request: &str) -> HdcResult<Value> {
        self.stream
            .write_all(request.as_bytes())
            .map_err(|e| HdcError::new(ErrorCode::Input, format!("发送控制 RPC 失败：{e}")))?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        let mut buf: Vec<u8> = Vec::with_capacity(256);
        loop {
            // 先尝试解析已收到的内容（响应可能一次到达，也可能分片）
            if let Some(value) = try_parse_json(&buf) {
                if let Some(err) = value.get("exception") {
                    return Err(HdcError::new(
                        ErrorCode::Input,
                        format!("uitest agent 返回异常：{err}"),
                    ));
                }
                return Ok(value);
            }
            if buf.len() > MAX_RESPONSE {
                return Err(HdcError::new(ErrorCode::Input, "uitest agent 响应过大"));
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(HdcError::new(
                    ErrorCode::Input,
                    "控制 RPC 超时（2s）",
                ));
            }
            let _ = self.stream.set_read_timeout(Some(remain));
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(HdcError::new(ErrorCode::Input, "uitest agent 连接已关闭"));
                }
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    continue;
                }
                Err(e) => {
                    return Err(HdcError::new(ErrorCode::Input, format!("读取控制 RPC 响应失败：{e}")));
                }
            }
        }
    }
}

/// 尝试把缓冲区解析为 JSON 对象（忽略前后空白的完整性检查）。
fn try_parse_json(buf: &[u8]) -> Option<Value> {
    if buf.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(buf).ok()?;
    let trimmed = text.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok()
}

/// 触摸/鼠标手势命令（规范 §5.1 表格）。
pub fn gesture_json(api: &str, x: i32, y: i32) -> String {
    format!(
        "{{\"module\":\"{MODULE}\",\"method\":\"Gestures\",\"params\":{{\"api\":\"{api}\",\"args\":{{\"x\":{x},\"y\":{y}}}}}}}"
    )
}

/// 旋转命令：args = [1|0]，1=横屏 0=竖屏（jar 反编译确认）。
pub fn rotate_json(landscape: bool) -> String {
    let value = if landscape { 1 } else { 0 };
    format!(
        "{{\"module\":\"{MODULE}\",\"method\":\"callHypiumApi\",\"params\":{{\"api\":\"Driver.setDisplayRotation\",\"args\":[{value}],\"this\":\"Driver#0\"}}}}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesture_json_matches_real_agent_format() {
        let json = gesture_json("touchDown", 658, 1416);
        let value: Value = serde_json::from_str(&json).expect("合法 JSON");
        assert_eq!(value["module"], MODULE);
        assert_eq!(value["method"], "Gestures");
        assert_eq!(value["params"]["api"], "touchDown");
        assert_eq!(value["params"]["args"]["x"], 658);
        assert_eq!(value["params"]["args"]["y"], 1416);
    }

    #[test]
    fn rotate_json_uses_call_hypium_api() {
        let value: Value = serde_json::from_str(&rotate_json(true)).unwrap();
        assert_eq!(value["method"], "callHypiumApi");
        assert_eq!(value["params"]["api"], "Driver.setDisplayRotation");
        assert_eq!(value["params"]["args"][0], 1);
        let value: Value = serde_json::from_str(&rotate_json(false)).unwrap();
        assert_eq!(value["params"]["args"][0], 0);
    }

    #[test]
    fn parses_real_agent_response() {
        let buf = br#"{"result":null,"pts":1796479872312}"#;
        let value = try_parse_json(buf).expect("应能解析");
        assert!(value.get("exception").is_none());
        assert!(try_parse_json(b"").is_none());
        assert!(try_parse_json(b"{\"result\":nu").is_none());
    }
}
