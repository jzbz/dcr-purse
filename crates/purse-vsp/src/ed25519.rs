// Copyright (c) 2022-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Ed25519 response signature verification and Go-compatible standard base64
//! codec (Phase 9 OQ5 (a), OQ9 (a)).
//!
//! Verification delegates directly to `dcroxide_tlscrypto::verify::ED25519`,
//! which reproduces Go 1.27's `crypto/ed25519.Verify` (cofactorless check,
//! small-order keys accepted, non-canonical `R` rejected, `S < L` enforced)
//! without adding any external crypto crate.

/// Required Ed25519 public key byte length.
pub const ED25519_PUBKEY_LEN: usize = 32;
/// Required Ed25519 signature byte length.
pub const ED25519_SIG_LEN: usize = 64;

/// Verifies an Ed25519 signature over `body` with `pubkey`, matching Go 1.27's
/// `crypto/ed25519.Verify` rules except that an invalid `pubkey` length returns
/// `false` instead of panicking (OQ5 (a) / Q22 fix).
#[must_use]
pub fn verify_ed25519(pubkey: &[u8], body: &[u8], sig: &[u8]) -> bool {
    if pubkey.len() != ED25519_PUBKEY_LEN || sig.len() != ED25519_SIG_LEN {
        return false;
    }
    dcroxide_tlscrypto::verify::ED25519
        .verify_signature(pubkey, body, sig)
        .is_ok()
}

/// Validates a `VSP-Server-Signature` HTTP header value against `body` and
/// `server_pubkey` (`vspd/client/v4@v4.0.2/client.go::ValidateServerSignature`).
///
/// Error strings match Go verbatim (`no signature provided`,
/// `failed to decode signature: illegal base64 data at input byte <n>`,
/// `invalid signature`).
pub fn validate_server_signature(
    sig_header: Option<&str>,
    body: &[u8],
    server_pubkey: &[u8],
) -> Result<(), String> {
    let sig_b64 = match sig_header {
        Some(s) if !s.is_empty() => s,
        _ => return Err("no signature provided".to_string()),
    };
    let sig = base64_std_decode(sig_b64).map_err(|e| format!("failed to decode signature: {e}"))?;
    if !verify_ed25519(server_pubkey, body, &sig) {
        return Err("invalid signature".to_string());
    }
    Ok(())
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `input` using standard RFC 4648 base64 with `=` padding
/// (`encoding/base64.StdEncoding.EncodeToString`).
#[must_use]
pub fn base64_std_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3).saturating_mul(4));
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Decodes standard RFC 4648 base64 with `=` padding, matching Go's
/// `encoding/base64.StdEncoding.DecodeString` (ignores `\r` and `\n`, reports
/// `illegal base64 data at input byte <n>` on invalid data or truncation).
pub fn base64_std_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut clean: Vec<(usize, u8)> = Vec::with_capacity(bytes.len());
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' || b == b'\n' {
            continue;
        }
        clean.push((idx, b));
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::with_capacity((clean.len() / 4).saturating_mul(3));
    let mut i = 0usize;
    while i < clean.len() {
        let remaining = clean.len().saturating_sub(i);
        if remaining < 4 {
            // Check if any character before truncation is invalid first,
            // matching Go's DecodeString error index.
            for &(orig_idx, b) in &clean[i..] {
                if decode_b64_char(b).is_none() {
                    return Err(format!("illegal base64 data at input byte {orig_idx}"));
                }
            }
            let pos = clean[i].0;
            return Err(format!("illegal base64 data at input byte {pos}"));
        }

        let (i0, c0) = clean[i];
        let (i1, c1) = clean[i.saturating_add(1)];
        let (i2, c2) = clean[i.saturating_add(2)];
        let (i3, c3) = clean[i.saturating_add(3)];

        let v0 =
            decode_b64_char(c0).ok_or_else(|| format!("illegal base64 data at input byte {i0}"))?;
        let v1 =
            decode_b64_char(c1).ok_or_else(|| format!("illegal base64 data at input byte {i1}"))?;

        let is_last = i.saturating_add(4) == clean.len();
        if c2 == b'=' {
            if c3 != b'=' || !is_last {
                return Err(format!("illegal base64 data at input byte {i2}"));
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if c3 == b'=' {
            if !is_last {
                return Err(format!("illegal base64 data at input byte {i3}"));
            }
            let v2 = decode_b64_char(c2)
                .ok_or_else(|| format!("illegal base64 data at input byte {i2}"))?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        } else {
            let v2 = decode_b64_char(c2)
                .ok_or_else(|| format!("illegal base64 data at input byte {i2}"))?;
            let v3 = decode_b64_char(c3)
                .ok_or_else(|| format!("illegal base64 data at input byte {i3}"))?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        }
        i = i.saturating_add(4);
    }
    Ok(out)
}

const fn decode_b64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b.saturating_sub(b'A')),
        b'a'..=b'z' => Some(b.saturating_sub(b'a').saturating_add(26)),
        b'0'..=b'9' => Some(b.saturating_sub(b'0').saturating_add(52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
