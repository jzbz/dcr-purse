// Copyright (c) 2017-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Host/port normalization mirroring Go's `chain.normalizeAddress`
//! (`chain/sync.go:454-465`, Spec 15 §5.1.3).

use purse_errors::{AnyError, Kind, e};

/// Splits `hostport` following Go's `net.SplitHostPort` rules.
fn split_host_port(hostport: &str) -> Result<(&str, &str), String> {
    let Some(colon) = hostport.rfind(':') else {
        return Err(format!("address {hostport}: missing port in address"));
    };

    if let Some(rest) = hostport.strip_prefix('[') {
        let Some(end_bracket) = rest.find(']') else {
            return Err(format!("address {hostport}: missing ']' in address"));
        };
        let after_bracket = end_bracket.saturating_add(2);
        if after_bracket == hostport.len() {
            return Err(format!("address {hostport}: missing port in address"));
        }
        if after_bracket != colon {
            if hostport.as_bytes().get(after_bracket) == Some(&b':') {
                return Err(format!("address {hostport}: too many colons in address"));
            }
            return Err(format!("address {hostport}: missing port in address"));
        }
        let host = &rest[..end_bracket];
        let port = &hostport[colon.saturating_add(1)..];
        if host.contains('[') || host.contains(']') || port.contains('[') || port.contains(']') {
            return Err(format!(
                "address {hostport}: unexpected '[' or ']' in address"
            ));
        }
        return Ok((host, port));
    }

    let host = &hostport[..colon];
    let port = &hostport[colon.saturating_add(1)..];
    if host.contains(':') {
        return Err(format!("address {hostport}: too many colons in address"));
    }
    if host.contains('[') || host.contains(']') || port.contains('[') || port.contains(']') {
        return Err(format!(
            "address {hostport}: unexpected '[' or ']' in address"
        ));
    }
    Ok((host, port))
}

/// Joins `host` and `port` following Go's `net.JoinHostPort` rules.
fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Normalizes `addr` by appending `default_port` when `addr` does not already
/// carry a port (`chain/sync.go:454-465`).
///
/// Mirrors Go: if `SplitHostPort(addr)` succeeds, returns `JoinHostPort(host,
/// port)`; otherwise tries `JoinHostPort(addr, default_port)` and validates it
/// with `SplitHostPort`, returning `Kind::Invalid` wrapping the original split
/// error on failure.
pub fn normalize_address(addr: &str, default_port: &str) -> Result<String, AnyError> {
    if addr.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || default_port.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(e!(
            Kind::Invalid,
            format!("address {addr}: invalid control or whitespace character")
        )
        .into());
    }
    match split_host_port(addr) {
        Ok((host, port)) => Ok(join_host_port(host, port)),
        Err(orig_err) => {
            let joined = join_host_port(addr, default_port);
            if split_host_port(&joined).is_err() {
                return Err(e!(Kind::Invalid, orig_err).into());
            }
            Ok(joined)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_ipv4_hostnames_and_ipv6() {
        assert_eq!(
            normalize_address("localhost", "9109").unwrap(),
            "localhost:9109"
        );
        assert_eq!(
            normalize_address("localhost:19109", "9109").unwrap(),
            "localhost:19109"
        );
        assert_eq!(
            normalize_address("127.0.0.1", "19556").unwrap(),
            "127.0.0.1:19556"
        );
        assert_eq!(
            normalize_address("127.0.0.1:1234", "19556").unwrap(),
            "127.0.0.1:1234"
        );
        assert_eq!(normalize_address("::1", "9109").unwrap(), "[::1]:9109");
        assert_eq!(
            normalize_address("[::1]:19109", "9109").unwrap(),
            "[::1]:19109"
        );
    }

    #[test]
    fn rejects_malformed_addresses_with_invalid_kind() {
        for bad in ["[::1]", "[::1", "[::1]:1:2", "host[1]:9109"] {
            let err = normalize_address(bad, "9109").unwrap_err();
            assert!(err.is_kind(Kind::Invalid), "case {bad}: got {err}");
        }
    }
}
