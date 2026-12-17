// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Minimal `ws://` and `wss://` URL parser for [`crate::dial`].

use purse_errors::{AnyError, Kind, e, errorf};

/// Parsed WebSocket endpoint URL (`ws://` or `wss://`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WsUrl {
    pub(crate) is_tls: bool,
    /// Host without brackets (for IPv6 literals, e.g. `::1`) and without port.
    pub(crate) host: String,
    /// Numeric TCP port (default 80 for `ws`, 443 for `wss`).
    pub(crate) port: u16,
    /// `host:port` formatted for TCP dialing and the HTTP `Host` header (IPv6
    /// literals keep square brackets, e.g. `[::1]:19556`).
    pub(crate) dial_addr: String,
    /// `Host` header value (omits explicit port only if absent in the input).
    pub(crate) host_header: String,
    /// Request target path and optional query (always starts with `/`).
    pub(crate) path: String,
}

impl WsUrl {
    /// Parses a `ws://` or `wss://` URL.
    pub(crate) fn parse(raw: &str) -> Result<Self, AnyError> {
        // RV-014: Reject ASCII control characters (CR/LF/NUL/etc.) and whitespace
        // so malformed URLs cannot inject HTTP request headers during upgrade.
        if raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(e!(
                Kind::Invalid,
                "invalid control or whitespace character in websocket URL"
            )
            .into());
        }
        let (is_tls, rest, default_port) = if let Some(r) = raw.strip_prefix("wss://") {
            (true, r, 443u16)
        } else if let Some(r) = raw.strip_prefix("ws://") {
            (false, r, 80u16)
        } else {
            return Err(e!(
                Kind::Invalid,
                errorf!("unsupported websocket URL scheme in {raw:?}")
            )
            .into());
        };

        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], rest[idx..].to_owned()),
            None => (rest, "/".to_owned()),
        };
        if authority.is_empty() {
            return Err(e!(Kind::Invalid, "missing host in websocket URL").into());
        }

        let (host, port, dial_addr, host_header) =
            if let Some(after_open) = authority.strip_prefix('[') {
                let Some(close_idx) = after_open.find(']') else {
                    return Err(e!(Kind::Invalid, "unclosed IPv6 literal in websocket URL").into());
                };
                let host = &after_open[..close_idx];
                if host.is_empty() {
                    return Err(e!(Kind::Invalid, "empty IPv6 literal in websocket URL").into());
                }
                let tail = &after_open[close_idx.saturating_add(1)..];
                let port = if tail.is_empty() {
                    default_port
                } else if let Some(p_str) = tail.strip_prefix(':') {
                    p_str.parse::<u16>().map_err(|_| {
                        AnyError::from(e!(Kind::Invalid, "invalid port in websocket URL"))
                    })?
                } else {
                    return Err(e!(
                        Kind::Invalid,
                        "unexpected trailing characters after IPv6 literal"
                    )
                    .into());
                };
                (
                    host.to_owned(),
                    port,
                    format!("[{host}]:{port}"),
                    authority.to_owned(),
                )
            } else if let Some(colon_idx) = authority.rfind(':') {
                let host = &authority[..colon_idx];
                let p_str = &authority[colon_idx.saturating_add(1)..];
                if host.is_empty() || host.contains(':') {
                    return Err(e!(Kind::Invalid, "invalid host in websocket URL").into());
                }
                let port = p_str.parse::<u16>().map_err(|_| {
                    AnyError::from(e!(Kind::Invalid, "invalid port in websocket URL"))
                })?;
                (
                    host.to_owned(),
                    port,
                    format!("{host}:{port}"),
                    authority.to_owned(),
                )
            } else {
                (
                    authority.to_owned(),
                    default_port,
                    format!("{authority}:{default_port}"),
                    authority.to_owned(),
                )
            };

        Ok(Self {
            is_tls,
            host,
            port,
            dial_addr,
            host_header,
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::WsUrl;

    #[test]
    fn parses_ws_and_wss_urls() {
        let u = WsUrl::parse("wss://localhost:9109/ws").expect("parse");
        assert!(u.is_tls);
        assert_eq!(u.host, "localhost");
        assert_eq!(u.port, 9109);
        assert_eq!(u.dial_addr, "localhost:9109");
        assert_eq!(u.host_header, "localhost:9109");
        assert_eq!(u.path, "/ws");

        let v6 = WsUrl::parse("ws://[::1]:19556/ws").expect("v6");
        assert!(!v6.is_tls);
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 19556);
        assert_eq!(v6.dial_addr, "[::1]:19556");
        assert_eq!(v6.path, "/ws");

        let def = WsUrl::parse("wss://example.com").expect("default port");
        assert_eq!(def.port, 443);
        assert_eq!(def.dial_addr, "example.com:443");
        assert_eq!(def.path, "/");
    }

    #[test]
    fn rejects_invalid_urls() {
        assert!(WsUrl::parse("http://localhost:9109/ws").is_err());
        assert!(WsUrl::parse("wss:///ws").is_err());
        assert!(WsUrl::parse("ws://[::1/ws").is_err());
        assert!(WsUrl::parse("ws://localhost:99999/ws").is_err());
        assert!(WsUrl::parse("ws://localhost:9109/ws\r\nX-Injected: 1").is_err());
        assert!(WsUrl::parse("ws://localhost:9109/ws bad").is_err());
    }
}
