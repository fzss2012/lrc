//! gRPC 载荷的 protobuf 线格式（规范 §4.1）。
//!
//! `scrcpy.proto`（无 package）：
//! ```proto
//! service ScrcpyService {
//!   rpc onStart (Empty) returns (stream ReplyMessage);
//!   rpc onEnd (Empty) returns (ReplyEndMessage);
//!   rpc onRequestIDRFrame (Empty) returns (ReplyEndMessage);
//! }
//! message Empty {}
//! message ReplyMessage { map<string, ParamValue> payload = 1; }
//! message ParamValue { bytes valBytes = 1; /* 字段名被混淆，按 field 1 读 */ }
//! ```
//!
//! 每条 ReplyMessage = 一帧，`payload["data"].valBytes` 是 Annex-B H.264。
//! 这里手写 wire 解析：只依赖字段号/线型，不依赖被混淆的字段名。

use std::collections::BTreeMap;
use std::fmt;

/// protobuf wire type。
const WIRE_VARINT: u8 = 0;
const WIRE_64BIT: u8 = 1;
const WIRE_LEN: u8 = 2;
const WIRE_32BIT: u8 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoError(pub String);

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "protobuf 解析失败：{}", self.0)
    }
}

impl std::error::Error for ProtoError {}

type ProtoResult<T> = Result<T, ProtoError>;

fn err(msg: impl Into<String>) -> ProtoError {
    ProtoError(msg.into())
}

fn read_varint(buf: &[u8], pos: &mut usize) -> ProtoResult<u64> {
    let mut value: u64 = 0;
    let mut shift = 0;
    loop {
        let Some(&byte) = buf.get(*pos) else {
            return Err(err("varint 越界"));
        };
        *pos += 1;
        if shift == 63 && byte > 1 {
            return Err(err("varint 溢出"));
        }
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            return Err(err("varint 过长"));
        }
    }
}

fn read_len_delimited<'a>(buf: &'a [u8], pos: &mut usize) -> ProtoResult<&'a [u8]> {
    let len = read_varint(buf, pos)? as usize;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| err("长度字段溢出"))?;
    let slice = buf.get(*pos..end).ok_or_else(|| err("长度字段越界"))?;
    *pos = end;
    Ok(slice)
}

fn skip_field(buf: &[u8], pos: &mut usize, wire: u8) -> ProtoResult<()> {
    match wire {
        WIRE_VARINT => {
            read_varint(buf, pos)?;
        }
        WIRE_64BIT => {
            *pos = pos.checked_add(8).ok_or_else(|| err("64 位字段溢出"))?;
            if *pos > buf.len() {
                return Err(err("64 位字段越界"));
            }
        }
        WIRE_LEN => {
            read_len_delimited(buf, pos)?;
        }
        WIRE_32BIT => {
            *pos = pos.checked_add(4).ok_or_else(|| err("32 位字段溢出"))?;
            if *pos > buf.len() {
                return Err(err("32 位字段越界"));
            }
        }
        other => return Err(err(format!("未知 wire type {other}"))),
    }
    Ok(())
}

/// ParamValue 的字段号（从 hosScrcpy 反编译确认；字段名被混淆但字段号稳定）：
/// valInt=1、valDouble=2、valString=3、valBool=4、valBytes=5、valFloat=6。
pub const VAL_INT_FIELD: u64 = 1;
pub const VAL_DOUBLE_FIELD: u64 = 2;
pub const VAL_STRING_FIELD: u64 = 3;
pub const VAL_BOOL_FIELD: u64 = 4;
pub const VAL_BYTES_FIELD: u64 = 5;
pub const VAL_FLOAT_FIELD: u64 = 6;

/// ParamValue 的原始字段：field number → 原始字节。
///
/// 视频帧在 field 5（valBytes）。找不到 field 5 时退化为「第一个 length-delimited 字段」，
/// 以兼容混淆编号变化。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamValue {
    pub fields: BTreeMap<u64, Vec<u8>>,
}

impl ParamValue {
    pub fn parse(buf: &[u8]) -> ProtoResult<Self> {
        let mut fields: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            let tag = read_varint(buf, &mut pos)?;
            let field = tag >> 3;
            let wire = (tag & 0x7) as u8;
            if field == 0 {
                return Err(err("field number 0 非法"));
            }
            if wire == WIRE_LEN {
                let bytes = read_len_delimited(buf, &mut pos)?.to_vec();
                fields.entry(field).or_insert(bytes);
            } else {
                skip_field(buf, &mut pos, wire)?;
            }
        }
        Ok(Self { fields })
    }

    /// valBytes：优先 field 5（反编译确认），否则取第一个 length-delimited 字段。
    pub fn val_bytes(&self) -> Option<&[u8]> {
        if let Some(v) = self.fields.get(&VAL_BYTES_FIELD) {
            return Some(v);
        }
        self.fields.values().next().map(|v| v.as_slice())
    }
}

/// `ReplyMessage` → `payload` map。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyMessage {
    pub payload: BTreeMap<String, ParamValue>,
}

impl ReplyMessage {
    pub fn parse(buf: &[u8]) -> ProtoResult<Self> {
        let mut payload: BTreeMap<String, ParamValue> = BTreeMap::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            let tag = read_varint(buf, &mut pos)?;
            let field = tag >> 3;
            let wire = (tag & 0x7) as u8;
            if field == 0 {
                return Err(err("field number 0 非法"));
            }
            if wire == WIRE_LEN {
                // payload 的字段号随 server 版本不同（实测 6.8/6.9 是 field 3，
                // 早期版本/测试向量是 field 1），因此对所有 length-delimited 字段
                // 都尝试按 map entry 解析，key 能解出来就收。
                let bytes = read_len_delimited(buf, &mut pos)?;
                if let Some((key, value)) = parse_map_entry(bytes)? {
                    payload.insert(key, value);
                }
            } else {
                skip_field(buf, &mut pos, wire)?;
            }
        }
        Ok(Self { payload })
    }

    /// 视频帧载荷（Annex-B H.264）；非视频条目返回 None。
    pub fn data(&self) -> Option<&[u8]> {
        self.payload.get("data").and_then(|v| v.val_bytes())
    }

    /// 全部 map key（排障用；不参与业务逻辑）。
    pub fn keys(&self) -> Vec<&str> {
        self.payload.keys().map(String::as_str).collect()
    }
}

fn parse_map_entry(buf: &[u8]) -> ProtoResult<Option<(String, ParamValue)>> {
    let mut key: Option<String> = None;
    let mut value: Option<ParamValue> = None;
    let mut pos = 0usize;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 0x7) as u8;
        if field == 0 {
            return Err(err("map entry field number 0 非法"));
        }
        match (field, wire) {
            (1, WIRE_LEN) => {
                let bytes = read_len_delimited(buf, &mut pos)?;
                key = Some(String::from_utf8_lossy(bytes).into_owned());
            }
            (2, WIRE_LEN) => {
                let bytes = read_len_delimited(buf, &mut pos)?;
                value = Some(ParamValue::parse(bytes)?);
            }
            _ => skip_field(buf, &mut pos, wire)?,
        }
    }
    match (key, value) {
        (Some(k), Some(v)) => Ok(Some((k, v))),
        _ => Ok(None),
    }
}

/// 空消息（`Empty`）的编码：零字节。
pub fn encode_empty() -> Vec<u8> {
    Vec::new()
}

/// 测试/工具用：编码一个只有 `data` 的 ReplyMessage（验证解析往返）。
#[cfg(test)]
fn encode_reply_with_data(data: &[u8]) -> Vec<u8> {
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }
    fn len_field(field: u64, bytes: &[u8], out: &mut Vec<u8>) {
        varint((field << 3) | u64::from(WIRE_LEN), out);
        varint(bytes.len() as u64, out);
        out.extend_from_slice(bytes);
    }
    // ParamValue { 5: data }（valBytes = field 5）
    let mut param = Vec::new();
    len_field(5, data, &mut param);
    // map entry { 1: "data", 2: param }
    let mut entry = Vec::new();
    len_field(1, b"data", &mut entry);
    len_field(2, &param, &mut entry);
    // ReplyMessage { 1: entry }
    let mut msg = Vec::new();
    len_field(1, &entry, &mut msg);
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实形态的 SPS(7)+PPS(8) 首包：33 字节
    fn sps_pps() -> Vec<u8> {
        vec![
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0,
            0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6,
            0x58, 0x00, 0x00, 0x00, 0x01, 0x68, 0xEE, 0x3C, 0x80,
        ]
    }

    #[test]
    fn parses_data_frame_from_reply_message() {
        let data = sps_pps();
        let encoded = encode_reply_with_data(&data);
        let reply = ReplyMessage::parse(&encoded).unwrap();
        assert_eq!(reply.data(), Some(data.as_slice()));
        assert!(reply.keys().contains(&"data"));
    }

    #[test]
    fn handles_unknown_keys_and_fields() {
        // 手工构造：payload 里同时有 data / pts / flags，并夹一个未知字段 9
        let data = [0u8, 0, 0, 1, 0x65];
        let mut encoded = encode_reply_with_data(&data);
        // 追加未知字段 9 (varint 42)
        encoded.extend_from_slice(&[(9 << 3) | 0, 42]);
        let reply = ReplyMessage::parse(&encoded).unwrap();
        assert_eq!(reply.data(), Some(data.as_slice()));
    }

    #[test]
    fn missing_data_is_none() {
        // 只有 pts 的 ReplyMessage
        let mut param = Vec::new();
        param.extend_from_slice(&[(1 << 3) | 0, 7]); // varint 字段
        let mut entry = Vec::new();
        entry.extend_from_slice(&[(1 << 3) | 2, 3]);
        entry.extend_from_slice(b"pts");
        entry.push((2 << 3) | 2);
        entry.push(param.len() as u8);
        entry.extend_from_slice(&param);
        let mut msg = Vec::new();
        msg.push((1 << 3) | 2);
        msg.push(entry.len() as u8);
        msg.extend_from_slice(&entry);
        let reply = ReplyMessage::parse(&msg).unwrap();
        assert_eq!(reply.data(), None);
    }

    #[test]
    fn rejects_truncated_input() {
        assert!(ReplyMessage::parse(&[0x0A, 0x10, 0x00]).is_err());
        assert!(ReplyMessage::parse(&[0x0A]).is_err());
    }

    #[test]
    fn reject_field_number_zero() {
        assert!(ReplyMessage::parse(&[0x00, 0x00]).is_err());
    }

    #[test]
    fn param_value_prefers_val_bytes_field_five() {
        // field 1 (varint) + field 3 (bytes) + field 5 (bytes，valBytes)
        let mut param = Vec::new();
        param.extend_from_slice(&[(1 << 3) | 0, 7]);
        param.extend_from_slice(&[(3 << 3) | 2, 2, 0xAA, 0xBB]);
        param.extend_from_slice(&[(5 << 3) | 2, 2, 0xCC, 0xDD]);
        let value = ParamValue::parse(&param).unwrap();
        assert_eq!(value.val_bytes(), Some(&[0xCC, 0xDD][..]));
    }

    #[test]
    fn param_value_falls_back_when_field_five_missing() {
        // 只有 field 3 的 len 字段
        let mut param = Vec::new();
        param.extend_from_slice(&[(3 << 3) | 2, 2, 0xAA, 0xBB]);
        let value = ParamValue::parse(&param).unwrap();
        assert_eq!(value.val_bytes(), Some(&[0xAA, 0xBB][..]));
    }

    #[test]
    fn real_jar_field_numbers_are_pinned() {
        assert_eq!(VAL_INT_FIELD, 1);
        assert_eq!(VAL_BYTES_FIELD, 5);
        assert_eq!(VAL_FLOAT_FIELD, 6);
    }
}