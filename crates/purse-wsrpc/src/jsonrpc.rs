// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! JSON-RPC 2.0 request framing and response/notification classification
//! matching `jrick/wsrpc/v2@v2.3.8` (Spec 15 §4.1.4, §4.1.5, Q36).

use std::fmt::{self, Write as _};

use purse_errors::AnyError;
use serde::Deserialize;
use serde_json::value::RawValue;

/// Exact `wsrpc` error text when a response arrives for an unregistered ID
/// (including `id == 0` / `null` / absent on a non-notification frame, Q36).
pub const ERR_UNKNOWN_RESPONSE_ID: &str = "wsrpc: unknown response ID";

/// A JSON-RPC error object returned by the server (`wsrpc.Error`).
///
/// Matches Go's `wsrpc.Error`: `Display` renders `message` only, while `code`,
/// `message`, and optional raw `data` are preserved as structured fields (so
/// JSON-RPC passthrough and `dcrd` duplicate-tx `-40` detection inspect `code`).
#[derive(Clone, Debug, Deserialize)]
pub struct RpcError {
    /// JSON-RPC numeric error code (e.g. `-40` for `ErrRPCDuplicateTx`).
    pub code: i64,
    /// Human-readable error message from the server.
    pub message: String,
    /// Optional raw JSON `data` payload.
    #[serde(default)]
    pub data: Option<Box<RawValue>>,
}

impl PartialEq for RpcError {
    fn eq(&self, other: &Self) -> bool {
        self.code == other.code
            && self.message == other.message
            && self.data.as_deref().map(RawValue::get) == other.data.as_deref().map(RawValue::get)
    }
}

impl Eq for RpcError {}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RpcError {}

impl RpcError {
    /// Wraps this JSON-RPC error into an [`AnyError`] while preserving the
    /// concrete `RpcError` type for downcasting via [`AnyError::as_error`].
    #[must_use]
    pub fn into_any(self) -> AnyError {
        AnyError::foreign(self)
    }

    /// Extracts an [`RpcError`] from anywhere inside an [`AnyError`] chain
    /// (matching Go's `errors.As(err, &rpcErr)`).
    #[must_use]
    pub fn from_any(err: &AnyError) -> Option<&RpcError> {
        err.find_foreign::<RpcError>()
    }
}

/// Encodes a JSON-RPC 2.0 request frame identically to Go's `wsrpc.request`
/// marshalled through `json.Encoder.Encode` (Spec 15 §4.1.4):
/// - fixed field order: `jsonrpc`, `method`, optional `params`, `id`
/// - `params` omitted entirely when empty
/// - raw params compacted and HTML-escaped (`<`, `>`, `&`, U+2028, U+2029)
/// - trailing `\n` byte.
pub fn encode_request(
    method: &str,
    params: &[Box<RawValue>],
    id: u32,
) -> Result<Vec<u8>, AnyError> {
    let params_len: usize = params.iter().map(|p| p.get().len().saturating_add(1)).sum();
    let mut out = String::with_capacity(
        64usize
            .saturating_add(method.len())
            .saturating_add(params_len),
    );
    out.push_str("{\"jsonrpc\":\"2.0\",\"method\":");
    append_go_json_string(&mut out, method);
    if !params.is_empty() {
        out.push_str(",\"params\":[");
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            append_compacted_and_escaped_raw_json(&mut out, p.get())?;
        }
        out.push(']');
    }
    out.push_str(",\"id\":");
    let _ = write!(&mut out, "{id}");
    out.push_str("}\n");
    Ok(out.into_bytes())
}

/// Encodes a JSON string using Go `encoding/json`'s default HTML-escaping rules
/// (escaping `<`, `>`, `&`, U+2028, and U+2029 as `\uXXXX`).
fn append_go_json_string(out: &mut String, s: &str) {
    if s.bytes()
        .all(|b| (0x20..0x7f).contains(&b) && !matches!(b, b'"' | b'\\' | b'<' | b'>' | b'&'))
    {
        out.push('"');
        out.push_str(s);
        out.push('"');
        return;
    }
    let encoded = serde_json::to_string(s).expect("string JSON encoding cannot fail");
    append_html_escaped(out, &encoded);
}

/// Compacts a raw JSON value (validating syntax and removing insignificant
/// whitespace while preserving exact object key order and number text) and
/// applies Go's HTML-escaping rules inside strings, matching Go's
/// `json.Marshal(json.RawMessage)`, appending directly into `out`.
fn append_compacted_and_escaped_raw_json(out: &mut String, raw: &str) -> Result<(), AnyError> {
    let _: serde::de::IgnoredAny = serde_json::from_str(raw)
        .map_err(|err| AnyError::new(format!("invalid JSON param: {err}")))?;
    // Fast path: already compact pure-ASCII JSON without HTML-escaped chars
    // can be copied directly in one memcpy.
    if raw
        .bytes()
        .all(|b| b < 0x80 && !matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'>' | b'&'))
    {
        out.push_str(raw);
        return Ok(());
    }
    let mut in_string = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if !in_string {
            if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                continue;
            }
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                out.push(ch);
            }
            '"' => {
                in_string = false;
                out.push(ch);
            }
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    Ok(())
}

fn append_html_escaped(out: &mut String, json: &str) {
    let mut in_string = false;
    let mut escaped = false;
    for ch in json.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                out.push(ch);
            }
            '"' => {
                in_string = false;
                out.push(ch);
            }
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
}

/// Parsed incoming JSON-RPC message classified per Spec 15 §4.1.5.
#[derive(Debug)]
pub enum IncomingFrame {
    /// Server-initiated notification (`method != ""`, `result` absent, `error`
    /// absent/null, `id` absent/null/0).
    Notification {
        /// JSON-RPC notification method name.
        method: String,
        /// Optional raw JSON `params` payload.
        params: Option<Box<RawValue>>,
    },
    /// Response to an earlier client request (including `id == 0` when not a
    /// pure notification, which triggers `ERR_UNKNOWN_RESPONSE_ID` per Q36).
    Response {
        /// JSON-RPC request ID (`0` when absent or `null`).
        id: u32,
        /// Raw JSON `result` payload (`None` when the `result` key was absent;
        /// `Some("null")` when `"result":null` was present).
        result: Option<Box<RawValue>>,
        /// Optional JSON-RPC error object.
        error: Option<RpcError>,
    },
}

/// Raw JSON-RPC incoming envelope matching Go's `wsrpc` unmarshalling rules
/// (Spec 15 §4.1.5):
/// - `result`: absent → `None`; present (even `null`) → `Some(RawValue)`
/// - `error`: absent or `null` → `None`
/// - `id`: absent or `null` → `0`; non-u32 number or wrong type → decode error
/// - `method`: absent or `null` → `""`
/// - `params`: absent → `None`; present → `Some(RawValue)`
/// - case-insensitive fallback matching for keys is handled explicitly so
///   unknown keys are ignored and duplicate keys take the last value.
pub fn decode_incoming(payload: &[u8]) -> Result<IncomingFrame, AnyError> {
    if payload.is_empty() {
        return Err(AnyError::new("unexpected EOF"));
    }

    // Parse as a JSON object via a custom serde Visitor so we preserve exact
    // `RawValue` slices for `result` and `params`, handle `id: null` -> 0,
    // reject non-u32 ids, and distinguish absent `result` from `"result":null`.
    #[derive(Default)]
    struct Envelope {
        result: Option<Box<RawValue>>,
        error: Option<RpcError>,
        id: u32,
        method: String,
        params: Option<Box<RawValue>>,
    }

    struct EnvelopeVisitor;

    impl<'de> serde::de::Visitor<'de> for EnvelopeVisitor {
        type Value = Envelope;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("JSON-RPC object")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut env = Envelope::default();
            while let Some(key) = map.next_key::<String>()? {
                if key.eq_ignore_ascii_case("result") {
                    let raw: Box<RawValue> = map.next_value()?;
                    env.result = Some(raw);
                } else if key.eq_ignore_ascii_case("error") {
                    env.error = map.next_value::<Option<RpcError>>()?;
                } else if key.eq_ignore_ascii_case("id") {
                    env.id = map.next_value::<Option<u32>>()?.unwrap_or(0);
                } else if key.eq_ignore_ascii_case("method") {
                    env.method = map.next_value::<Option<String>>()?.unwrap_or_default();
                } else if key.eq_ignore_ascii_case("params") {
                    let raw: Box<RawValue> = map.next_value()?;
                    env.params = Some(raw);
                } else {
                    let _: serde::de::IgnoredAny = map.next_value()?;
                }
            }
            Ok(env)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(payload);
    let env = serde::Deserializer::deserialize_map(&mut de, EnvelopeVisitor)
        .map_err(|err| AnyError::new(err.to_string()))?;

    // Spec 15 §4.1.5 classification rule:
    // Notification iff `method != ""` && `result` absent && `error` nil && `id == 0`.
    if !env.method.is_empty() && env.result.is_none() && env.error.is_none() && env.id == 0 {
        Ok(IncomingFrame::Notification {
            method: env.method,
            params: env.params,
        })
    } else {
        Ok(IncomingFrame::Response {
            id: env.id,
            result: env.result,
            error: env.error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_requests_like_go_wsrpc() {
        let no_params = encode_request("getcurrentnet", &[], 1).expect("encode");
        assert_eq!(
            String::from_utf8(no_params).unwrap(),
            "{\"jsonrpc\":\"2.0\",\"method\":\"getcurrentnet\",\"id\":1}\n"
        );

        let p0 = RawValue::from_string("  { \"a\": \"<tag>&\\u2028\" } ".to_owned()).unwrap();
        let p1 = RawValue::from_string("true".to_owned()).unwrap();
        let with_params = encode_request("test", &[p0, p1], 42).expect("encode");
        assert_eq!(
            String::from_utf8(with_params).unwrap(),
            "{\"jsonrpc\":\"2.0\",\"method\":\"test\",\"params\":[{\"a\":\"\\u003ctag\\u003e\\u0026\\u2028\"},true],\"id\":42}\n"
        );
    }

    #[test]
    fn classifies_notifications_responses_and_null_id_errors() {
        // Pure notification (dcrd format).
        let n = decode_incoming(
            br#"{"jsonrpc":"1.0","method":"blockconnected","params":["aa",null],"id":null}"#,
        )
        .expect("notif");
        match n {
            IncomingFrame::Notification { method, params } => {
                assert_eq!(method, "blockconnected");
                assert_eq!(params.unwrap().get(), r#"["aa",null]"#);
            }
            other => panic!("expected notification, got {other:?}"),
        }

        // Response with literal `null` result keeps `result: Some("null")`.
        let r_null = decode_incoming(br#"{"result":null,"error":null,"id":5}"#).expect("resp");
        match r_null {
            IncomingFrame::Response { id, result, error } => {
                assert_eq!(id, 5);
                assert_eq!(result.unwrap().get(), "null");
                assert!(error.is_none());
            }
            other => panic!("expected response, got {other:?}"),
        }

        // Q36: empty object `{}` or parse-error with `id: null` is classified as Response{id: 0}.
        let empty = decode_incoming(br#"{}"#).expect("empty");
        assert!(matches!(empty, IncomingFrame::Response { id: 0, .. }));

        let parse_err = decode_incoming(
            br#"{"result":null,"error":{"code":-32700,"message":"parse error"},"id":null}"#,
        )
        .expect("parse err");
        match parse_err {
            IncomingFrame::Response { id, error, .. } => {
                assert_eq!(id, 0);
                assert_eq!(error.unwrap().code, -32700);
            }
            other => panic!("expected response id=0, got {other:?}"),
        }

        // Server-to-client request (method + non-zero id) is classified as Response.
        let srv_req = decode_incoming(br#"{"method":"ping","id":7}"#).expect("srv req");
        assert!(matches!(
            srv_req,
            IncomingFrame::Response {
                id: 7,
                result: None,
                error: None
            }
        ));

        // Empty payload fails with `unexpected EOF`.
        let eof = decode_incoming(b"").unwrap_err();
        assert_eq!(eof.to_string(), "unexpected EOF");
    }
}
