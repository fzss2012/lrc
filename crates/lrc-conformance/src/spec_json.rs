//! 极简 JSON 读写：只覆盖 spec/vectors 用到的子集（对象/数组/整数/字符串/布尔/null）。
//!
//! 不引第三方依赖是故意的：conformance 工具要能在离线/受限 CI 上跑，向量格式也
//! 应该简单到三端都能手写解析（Kotlin/ArkTS 侧有各自的小解析器）。

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn str(value: &str) -> Json {
        Json::Str(value.to_string())
    }

    /// 不缩进的紧凑序列化（诊断/测试用）。
    #[allow(dead_code)]
    pub fn to_compact(&self) -> String {
        let mut out = String::new();
        self.write(false, 0, &mut out);
        out
    }

    pub fn to_pretty(&self) -> String {
        let mut out = String::new();
        self.write(true, 0, &mut out);
        out
    }

    fn write(&self, pretty: bool, indent: usize, out: &mut String) {
        let pad = if pretty {
            "  ".repeat(indent)
        } else {
            String::new()
        };
        let pad_in = if pretty {
            "  ".repeat(indent + 1)
        } else {
            String::new()
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => out.push_str(&n.to_string()),
            Json::Str(s) => escape_string(s, out),
            Json::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                if pretty {
                    out.push('\n');
                }
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&pad_in);
                    item.write(pretty, indent + 1, out);
                    if i + 1 != items.len() {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                    }
                }
                out.push_str(&pad);
                out.push(']');
            }
            Json::Obj(items) => {
                if items.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                if pretty {
                    out.push('\n');
                }
                for (i, (k, v)) in items.iter().enumerate() {
                    out.push_str(&pad_in);
                    escape_string(k, out);
                    out.push(':');
                    if pretty {
                        out.push(' ');
                    }
                    v.write(pretty, indent + 1, out);
                    if i + 1 != items.len() {
                        out.push(',');
                    }
                    if pretty {
                        out.push('\n');
                    }
                }
                out.push_str(&pad);
                out.push('}');
            }
        }
    }
}

fn escape_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn parse(text: &str) -> Result<Json, String> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("JSON 末尾有多余内容（偏移 {}）", parser.pos));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while let Some(b) = self.bytes.get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        self.ws();
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("期待 {}（偏移 {}）", byte as char, self.pos))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        match self.bytes.get(self.pos).copied() {
            None => Err("JSON 意外结束".into()),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            Some(c) => Err(format!("非法 JSON 字符 {}（偏移 {}）", c as char, self.pos)),
        }
    }

    fn literal(&mut self, text: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(())
        } else {
            Err(format!("期待字面量 {text}（偏移 {}）", self.pos))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if matches!(
            self.bytes.get(self.pos),
            Some(b'.') | Some(b'e') | Some(b'E')
        ) {
            return Err(format!("向量只支持整数（偏移 {start}）"));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|e| e.to_string())?;
        text.parse::<i64>()
            .map(Json::Num)
            .map_err(|e| format!("整数解析失败 {text}: {e}"))
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                return Err("字符串未闭合".into());
            };
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("字符串转义未完成".into());
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let hex = std::str::from_utf8(
                                self.bytes
                                    .get(self.pos..self.pos + 4)
                                    .ok_or("\\u 转义不完整")?,
                            )
                            .map_err(|e| e.to_string())?;
                            self.pos += 4;
                            let code = u32::from_str_radix(hex, 16)
                                .map_err(|e| format!("\\u 转义非法 {hex}: {e}"))?;
                            let ch = char::from_u32(code).ok_or("\\u 码点非法")?;
                            out.push(ch);
                        }
                        other => return Err(format!("未知转义 {}", other as char)),
                    }
                }
                _ => {
                    let need = utf8_len(b);
                    self.pos -= 1;
                    let end = (self.pos + need).min(self.bytes.len());
                    let chunk = std::str::from_utf8(&self.bytes[self.pos..end])
                        .map_err(|e| format!("非法 UTF-8: {e}"))?;
                    out.push_str(chunk);
                    self.pos = end;
                }
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(format!("数组未闭合（偏移 {}）", self.pos)),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut items = Vec::new();
        self.ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Obj(items));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.expect(b':')?;
            let value = self.value()?;
            items.push((key, value));
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(items));
                }
                _ => return Err(format!("对象未闭合（偏移 {}）", self.pos)),
            }
        }
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_objects_arrays_numbers_and_escapes() {
        let text = r#"{"a": 1, "b": [true, null, "x\u0041\n"], "c": {"d": -2}}"#;
        let json = parse(text).expect("parse");
        assert_eq!(json.get("a").and_then(Json::as_i64), Some(1));
        let b = json.get("b").and_then(Json::as_arr).expect("b");
        assert_eq!(b[0], Json::Bool(true));
        assert_eq!(b[1], Json::Null);
        assert_eq!(b[2].as_str(), Some("xA\n"));
        assert_eq!(
            json.get("c")
                .and_then(|c| c.get("d"))
                .and_then(Json::as_i64),
            Some(-2)
        );
    }

    #[test]
    fn roundtrips_through_pretty() {
        let text = r#"{"name":"窗口","n":-5,"arr":[1,2],"t":true}"#;
        let json = parse(text).expect("parse");
        let again = parse(&json.to_pretty()).expect("reparse");
        assert_eq!(json, again);
    }

    #[test]
    fn rejects_trailing_garbage_and_floats() {
        assert!(parse("{\"a\":1} extra").is_err());
        assert!(parse("{\"a\":1.5}").is_err());
        assert!(parse("[").is_err());
    }
}
