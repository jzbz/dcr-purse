// SPDX-License-Identifier: ISC
//! Zero-`serde` JSON-RPC 1.0/2.0 request parser and response marshaler
//! matching Go's `dcrjson.Request`, `dcrjson.MarshalResponse`, and
//! `internal/rpc/jsonrpc.makeResponse`.

#![allow(clippy::arithmetic_side_effects)]

use dcroxide_dcrjson::gojson::{append_json_string, format_float_json};
use dcroxide_dcrjson::{RPCError, RpcId, is_valid_id_type, marshal_response};

/// A parsed raw JSON-RPC request object (`dcrjson.Request`).
#[derive(Clone, Debug, PartialEq)]
pub struct RawRequest {
    /// The `"jsonrpc"` field (empty if absent).
    pub jsonrpc: String,
    /// The `"method"` field (empty if absent).
    pub method: String,
    /// The raw JSON slices of each element in `"params"`.
    pub params: Vec<String>,
    /// The `"id"` field (`RpcId::Null` when absent or `null`,
    /// `RpcId::Invalid` when `bool`/`array`/`object`).
    pub id: RpcId,
}

/// Error returned when a JSON-RPC request body is not a valid JSON object
/// matching `dcrjson.Request`.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseRequestError {
    /// Partially parsed `"jsonrpc"` string (if seen before failure, matching
    /// Go's `var req dcrjson.Request; json.Unmarshal(b, &req)` partial state).
    pub jsonrpc: String,
    /// Partially parsed `"id"` (if seen before failure).
    pub id: RpcId,
    /// Human-readable error detail.
    pub message: String,
}

/// Parse a raw JSON-RPC request object without `serde`, matching Go's
/// `json.Unmarshal(bytes, &dcrjson.Request)` semantics:
/// - Case-insensitive field matching (`jsonrpc`, `method`, `params`, `id`)
///   with exact-case match preferred if both occur, unknown fields skipped.
/// - `"params"` may be `null`, absent, or a JSON array of arbitrary JSON
///   values kept as raw trimmed JSON slices.
/// - `"id"` supports `null`, string, integer/float number, or records
///   `RpcId::Invalid` for `bool`/`array`/`object` so callers can reject
///   invalid `id` types *before* dispatching (Phase 7 OQ3 (a) / Q9).
pub fn parse_raw_request(bytes: &[u8]) -> Result<RawRequest, ParseRequestError> {
    let text = std::str::from_utf8(bytes).map_err(|e| ParseRequestError {
        jsonrpc: String::new(),
        id: RpcId::Null,
        message: format!("invalid UTF-8: {e}"),
    })?;
    let mut s = Scanner::new(text);
    let mut req = RawRequest {
        jsonrpc: String::new(),
        method: String::new(),
        params: Vec::new(),
        id: RpcId::Null,
    };

    s.skip_ws();
    if s.peek() == Some(b'n') {
        // Go's `json.Unmarshal([]byte("null"), &req)` is a no-op leaving zero struct!
        s.expect_literal("null").map_err(|m| req.err(m))?;
        s.skip_ws();
        if !s.is_eof() {
            return Err(req.err("trailing data after null"));
        }
        return Ok(req);
    }

    if s.peek() != Some(b'{') {
        return Err(req.err("expected JSON object"));
    }
    s.bump();
    s.skip_ws();

    if s.peek() == Some(b'}') {
        s.bump();
        s.skip_ws();
        if !s.is_eof() {
            return Err(req.err("trailing data after object"));
        }
        return Ok(req);
    }

    loop {
        s.skip_ws();
        let key = s.parse_string().map_err(|m| req.err(m))?;
        s.skip_ws();
        if s.peek() != Some(b':') {
            return Err(req.err("expected ':' after object key"));
        }
        s.bump();
        s.skip_ws();

        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "jsonrpc" => {
                if s.peek() == Some(b'n') {
                    s.expect_literal("null").map_err(|m| req.err(m))?;
                } else {
                    req.jsonrpc = s.parse_string().map_err(|m| req.err(m))?;
                }
            }
            "method" => {
                if s.peek() == Some(b'n') {
                    s.expect_literal("null").map_err(|m| req.err(m))?;
                } else {
                    req.method = s.parse_string().map_err(|m| req.err(m))?;
                }
            }
            "params" => {
                if s.peek() == Some(b'n') {
                    s.expect_literal("null").map_err(|m| req.err(m))?;
                    req.params.clear();
                } else if s.peek() == Some(b'[') {
                    req.params = s.parse_raw_array().map_err(|m| req.err(m))?;
                } else {
                    return Err(req.err("params must be array or null"));
                }
            }
            "id" => {
                req.id = s.parse_id().map_err(|m| req.err(m))?;
            }
            _ => {
                s.skip_value().map_err(|m| req.err(m))?;
            }
        }

        s.skip_ws();
        match s.peek() {
            Some(b',') => {
                s.bump();
            }
            Some(b'}') => {
                s.bump();
                break;
            }
            _ => return Err(req.err("expected ',' or '}' in object")),
        }
    }

    s.skip_ws();
    if !s.is_eof() {
        return Err(req.err("trailing data after JSON request"));
    }
    Ok(req)
}

impl RawRequest {
    fn err(&self, msg: impl Into<String>) -> ParseRequestError {
        ParseRequestError {
            jsonrpc: self.jsonrpc.clone(),
            id: self.id.clone(),
            message: msg.into(),
        }
    }
}

/// Marshal a response via `dcroxide_dcrjson::marshal_response`, matching Go's
/// `dcrjson.MarshalResponse(jsonrpc, id, result, err)` byte-for-byte.
pub fn marshal_rpc_response(
    jsonrpc: &str,
    id: &RpcId,
    result_json: Option<&str>,
    rpc_err: Option<&RPCError>,
) -> Result<String, String> {
    marshal_response(jsonrpc, id, result_json, rpc_err).map_err(|e| e.to_string())
}

/// Marshal a bare `dcrjson.Response` (emitting `"jsonrpc":""`, matching Go's
/// `json.Marshal(makeResponse(id, result, err))` used on WebSocket
/// `authenticate`, `stop`, and unmarshal error responses in `server.go`).
pub fn marshal_bare_response(
    id: &RpcId,
    result_json: Option<&str>,
    rpc_err: Option<&RPCError>,
) -> String {
    let mut out = String::from("{\"jsonrpc\":\"\",\"result\":");
    if rpc_err.is_some() {
        out.push_str("null");
    } else {
        out.push_str(result_json.unwrap_or("null"));
    }
    out.push_str(",\"error\":");
    match rpc_err {
        Some(e) => out.push_str(&e.marshal()),
        None => out.push_str("null"),
    }
    out.push_str(",\"id\":");
    marshal_id(id, &mut out);
    out.push('}');
    out
}

/// Whether `id` is a valid JSON-RPC 2.0 id type (`null`, string, or number;
/// rejecting `bool`, array, or object).
pub fn is_valid_rpc_id(id: &RpcId) -> bool {
    is_valid_id_type(id)
}

/// Encode a Rust string as a Go-compatible JSON string literal.
pub fn encode_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    append_json_string(&mut out, s);
    out
}

fn marshal_id(id: &RpcId, out: &mut String) {
    match id {
        RpcId::Int(i) => out.push_str(&i.to_string()),
        RpcId::Uint(u) => out.push_str(&u.to_string()),
        RpcId::Float(f) => out.push_str(&format_float_json(*f)),
        RpcId::Str(s) => append_json_string(out, s),
        RpcId::Null | RpcId::Invalid(_) => out.push_str("null"),
    }
}

struct Scanner<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_literal(&mut self, lit: &str) -> Result<(), String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected {lit}"))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected string".to_string());
        }
        self.bump();
        let mut out = String::new();
        while let Some(b) = self.bump() {
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self
                        .bump()
                        .ok_or_else(|| "unterminated escape".to_string())?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let cp = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&cp) {
                                // UTF-16 surrogate pair
                                if self.src[self.pos..].starts_with("\\u") {
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let combined = 0x10000
                                            + (((cp as u32) - 0xD800) << 10)
                                            + ((low as u32) - 0xDC00);
                                        out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                    } else {
                                        out.push('\u{FFFD}');
                                    }
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push(char::from_u32(cp as u32).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err("invalid string escape".to_string()),
                    }
                }
                0x00..=0x1F => return Err("control character in string".to_string()),
                _ => {
                    // Copy UTF-8 character starting at self.pos - 1.
                    let start = self.pos - 1;
                    let ch = self.src[start..]
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8".to_string())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short \\u escape".to_string());
        }
        let slice = &self.bytes[self.pos..self.pos + 4];
        let mut v: u16 = 0;
        for &b in slice {
            let nibble = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err("invalid \\u hex".to_string()),
            };
            v = (v << 4) | nibble;
        }
        self.pos += 4;
        Ok(v)
    }

    fn parse_raw_array(&mut self) -> Result<Vec<String>, String> {
        /// Maximum JSON-RPC positional parameters accepted per request (RV-007).
        const MAX_RPC_PARAMS: usize = 64;
        if self.bump() != Some(b'[') {
            return Err("expected '['".to_string());
        }
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.bump();
            return Ok(items);
        }
        loop {
            if items.len() >= MAX_RPC_PARAMS {
                return Err("too many parameters".to_string());
            }
            self.skip_ws();
            let start = self.pos;
            self.skip_value()?;
            let end = self.pos;
            items.push(self.src[start..end].to_string());
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b']') => {
                    self.bump();
                    return Ok(items);
                }
                _ => return Err("expected ',' or ']' in params".to_string()),
            }
        }
    }

    fn parse_id(&mut self) -> Result<RpcId, String> {
        match self.peek() {
            Some(b'n') => {
                self.expect_literal("null")?;
                Ok(RpcId::Null)
            }
            Some(b'"') => Ok(RpcId::Str(self.parse_string()?)),
            Some(b't') => {
                self.expect_literal("true")?;
                Ok(RpcId::Invalid("bool".to_string()))
            }
            Some(b'f') => {
                self.expect_literal("false")?;
                Ok(RpcId::Invalid("bool".to_string()))
            }
            Some(b'[') => {
                self.skip_value()?;
                Ok(RpcId::Invalid("[]interface {}".to_string()))
            }
            Some(b'{') => {
                self.skip_value()?;
                Ok(RpcId::Invalid("map[string]interface {}".to_string()))
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.pos;
                self.skip_number()?;
                let raw = &self.src[start..self.pos];
                // Go `encoding/json` unmarshals numbers into `interface{}` as float64.
                let f: f64 = raw.parse().map_err(|_| "invalid numeric id".to_string())?;
                if !f.is_finite() {
                    return Err("non-finite numeric id".to_string());
                }
                Ok(RpcId::Float(f))
            }
            _ => Err("invalid id value".to_string()),
        }
    }

    fn skip_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.bump();
        }
        match self.peek() {
            Some(b'0') => {
                self.bump();
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.bump();
                }
            }
            _ => return Err("invalid number".to_string()),
        }
        if self.peek() == Some(b'.') {
            self.bump();
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid fraction".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.bump();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.bump();
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid exponent".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.bump();
            }
        }
        Ok(())
    }

    fn skip_value(&mut self) -> Result<(), String> {
        self.skip_value_depth(0)
    }

    fn skip_value_depth(&mut self, depth: usize) -> Result<(), String> {
        if depth > 128 {
            return Err("JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.expect_literal("null"),
            Some(b't') => self.expect_literal("true"),
            Some(b'f') => self.expect_literal("false"),
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => self.skip_number(),
            Some(b'[') => {
                self.bump();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.bump();
                    return Ok(());
                }
                loop {
                    self.skip_value_depth(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.bump();
                        }
                        Some(b']') => {
                            self.bump();
                            return Ok(());
                        }
                        _ => return Err("expected ',' or ']'".to_string()),
                    }
                }
            }
            Some(b'{') => {
                self.bump();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.bump();
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    if self.bump() != Some(b':') {
                        return Err("expected ':'".to_string());
                    }
                    self.skip_value_depth(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => {
                            self.bump();
                        }
                        Some(b'}') => {
                            self.bump();
                            return Ok(());
                        }
                        _ => return Err("expected ',' or '}'".to_string()),
                    }
                }
            }
            _ => Err("unexpected token in JSON".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_raw_request;

    #[test]
    fn parse_hex4_rejects_multibyte_utf8_without_panicking() {
        // Previously `&self.src[self.pos..self.pos + 4]` panicked when the 4-byte
        // slice split a multi-byte UTF-8 scalar after `\u`.
        let err = parse_raw_request("{\"method\":\"\\u000é\"}".as_bytes())
            .expect_err("non-hex multi-byte UTF-8 in \\u escape must error");
        assert!(err.message.contains("invalid \\u hex"), "{err:?}");

        let err2 = parse_raw_request("{\"method\":\"\\u00😀\"}".as_bytes())
            .expect_err("emoji in \\u escape must error");
        assert!(err2.message.contains("invalid \\u hex"), "{err2:?}");
    }

    #[test]
    fn parse_raw_request_rejects_excessive_nesting_and_handles_surrogates() {
        let deep = format!("{{\"params\":{}{}}}", "[".repeat(140), "]".repeat(140));
        let err = parse_raw_request(deep.as_bytes()).expect_err("deep nesting must error");
        assert!(err.message.contains("nesting depth"), "{err:?}");

        let ok = parse_raw_request(br#"{"method":"\uD83D\uDE00","id":1}"#)
            .expect("valid surrogate pair");
        assert_eq!(ok.method, "😀");
    }

    #[test]
    fn parse_raw_request_rejects_excessive_params_array() {
        let many = format!(
            "{{\"method\":\"getinfo\",\"params\":[{}],\"id\":1}}",
            std::iter::repeat_n("0", 65).collect::<Vec<_>>().join(",")
        );
        let err = parse_raw_request(many.as_bytes()).expect_err("65 params must error");
        assert!(err.message.contains("too many parameters"), "{err:?}");
    }
}
