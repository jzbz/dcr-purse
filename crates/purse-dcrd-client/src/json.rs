// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Custom JSON and hex codecs mirroring `rpc/client/dcrd/json.go`
//! (Spec 15 §4.4, OQ3 (a)).

use std::str::FromStr;

use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2::{B as BLOCKCF2_B, M as BLOCKCF2_M};
use dcroxide_wire::{BlockHeader, MsgBlock, MsgMixPairReq, MsgTx, decode_message_payload_prefix};
use purse_errors::{AnyError, Kind, e};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::types::null_as_default;

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Encodes `bytes` as lowercase hex.
#[must_use]
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX_LOWER[usize::from(b >> 4)] as char);
        out.push(HEX_LOWER[usize::from(b & 0x0f)] as char);
    }
    out
}

#[inline]
fn hex_nibble(b: u8) -> Result<u8, AnyError> {
    match b {
        b'0'..=b'9' => Ok(b.wrapping_sub(b'0')),
        b'a'..=b'f' => Ok(b.wrapping_sub(b'a').wrapping_add(10)),
        b'A'..=b'F' => Ok(b.wrapping_sub(b'A').wrapping_add(10)),
        _ => Err(e!(
            Kind::Encoding,
            format!("encoding/hex: invalid byte: U+{b:04X}")
        )
        .into()),
    }
}

/// Decodes an even-length hex byte slice (accepting lowercase and uppercase),
/// returning `Kind::Encoding` on invalid hex bytes or odd length.
pub fn decode_hex_bytes(hex_bytes: &[u8]) -> Result<Vec<u8>, AnyError> {
    if !hex_bytes.len().is_multiple_of(2) {
        return Err(e!(Kind::Encoding, "encoding/hex: odd length hex string").into());
    }
    let mut out = Vec::with_capacity(hex_bytes.len() / 2);
    for &[a, b] in hex_bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(a)?;
        let lo = hex_nibble(b)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

/// Extracts the inner unescaped bytes of a raw JSON string token (`"..."`),
/// returning `Kind::Encoding` (`"not a string"`) if `raw` is not quoted.
fn raw_string_inner(raw: &[u8]) -> Result<&[u8], AnyError> {
    let trimmed = raw.trim_ascii();
    let Some(inner) = trimmed
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""))
    else {
        return Err(e!(Kind::Encoding, "not a string").into());
    };
    Ok(inner)
}

/// Mirrors `unhex(msg)` (`json.go:32-44`): takes a raw JSON string token,
/// hex-decodes the bytes between quotes without JSON unescaping, and runs `f`,
/// wrapping any failure in `Kind::Encoding`.
pub fn unhex_raw<T>(
    raw: &[u8],
    f: impl FnOnce(&[u8]) -> Result<T, AnyError>,
) -> Result<T, AnyError> {
    let inner = raw_string_inner(raw)?;
    let bytes = decode_hex_bytes(inner)?;
    f(&bytes).map_err(|err| e!(Kind::Encoding, err).into())
}

/// Decodes a hex-encoded `BlockHeader` from a raw JSON string token (`unhex`).
pub fn unhex_block_header(raw: &[u8]) -> Result<BlockHeader, AnyError> {
    unhex_raw(raw, |bytes| {
        BlockHeader::from_bytes(bytes)
            .map(|(h, _)| h)
            .map_err(|err| AnyError::new(err.to_string()))
    })
}

/// Decodes a hex-encoded `MsgTx` from a raw JSON string token (`unhex`).
pub fn unhex_msg_tx(raw: &[u8]) -> Result<MsgTx, AnyError> {
    unhex_raw(raw, |bytes| {
        MsgTx::from_bytes(bytes)
            .map(|(tx, _)| tx)
            .map_err(|err| AnyError::new(err.to_string()))
    })
}

/// Decodes a hex-encoded `MsgBlock` from a raw JSON string token (`unhex`).
pub fn unhex_msg_block(raw: &[u8]) -> Result<MsgBlock, AnyError> {
    unhex_raw(raw, |bytes| {
        MsgBlock::from_bytes(bytes)
            .map(|(blk, _)| blk)
            .map_err(|err| AnyError::new(err.to_string()))
    })
}

/// Decodes a hex-encoded byte buffer from a raw JSON string token (`unhex(buffer)`).
pub fn unhex_buffer(raw: &[u8]) -> Result<Vec<u8>, AnyError> {
    unhex_raw(raw, |bytes| Ok(bytes.to_vec()))
}

/// Decodes a version 2 committed filter from a raw JSON string token
/// (mirrors `cfilterV2.UnmarshalJSON`, `json.go:65-78`).
///
/// Odd-length or non-string tokens and invalid hex return `Kind::Encoding`;
/// a GCS varint/parse failure is returned unwrapped as in Go.
pub fn unmarshal_cfilter_v2(raw: &[u8]) -> Result<FilterV2, AnyError> {
    let trimmed = raw.trim_ascii();
    if !trimmed.len().is_multiple_of(2) {
        return Err(e!(Kind::Encoding, "cfilterv2 is not an even hex string").into());
    }
    let Some(inner) = trimmed
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""))
    else {
        return Err(e!(Kind::Encoding, "cfilterv2 is not an even hex string").into());
    };
    let bytes = decode_hex_bytes(inner)?;
    FilterV2::from_bytes(BLOCKCF2_B, BLOCKCF2_M, &bytes)
        .map_err(|err| AnyError::new(err.to_string()))
}

/// Wire reply to `getcfilterv2` (`json.go:82-99`).
#[derive(Debug, Deserialize)]
pub(crate) struct CFilterV2ReplyRaw {
    #[serde(default)]
    pub data: Option<Box<RawValue>>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub proofindex: u32,
    #[serde(default)]
    pub proofhashes: Option<Box<RawValue>>,
}

/// Decodes a strict 64-hex-digit byte-reversed hash from a raw JSON string
/// token (mirrors `hash.UnmarshalJSON`, `json.go:106-120`).
pub fn unmarshal_strict_hash(raw: &[u8]) -> Result<Hash, AnyError> {
    let trimmed = raw.trim_ascii();
    if trimmed.len() != 66 || trimmed[0] != b'"' || trimmed[65] != b'"' {
        return Err(e!(Kind::Encoding, "not a 32-byte hash hex string").into());
    }
    let mut bytes = decode_hex_bytes(&trimmed[1..65])?;
    bytes.reverse();
    let arr: [u8; 32] = bytes
        .try_into()
        .expect("64 hex digits always decode to 32 bytes");
    Ok(Hash(arr))
}

/// Mirrors `hashes` and `hashesContiguous` (`json.go:124-226`): encodes `None`
/// as `null` and `Some(slice)` as `["<64-char-lower-reversed-hex>",...]`.
pub fn marshal_hashes(hashes: Option<&[Hash]>) -> String {
    let Some(hashes) = hashes else {
        return "null".to_string();
    };
    let mut out = String::with_capacity(2usize.saturating_add(hashes.len().saturating_mul(67)));
    out.push('[');
    for (i, h) in hashes.iter().enumerate() {
        if i != 0 {
            out.push(',');
        }
        out.push('"');
        for &b in h.0.iter().rev() {
            out.push(HEX_LOWER[usize::from(b >> 4)] as char);
            out.push(HEX_LOWER[usize::from(b & 0x0f)] as char);
        }
        out.push('"');
    }
    out.push(']');
    out
}

/// Mirrors `hashes.UnmarshalJSON` / `hashesContiguous.UnmarshalJSON`
/// (`json.go:128-147, 180-199`).
///
/// - Exact JSON `null` returns `Ok(None)`.
/// - JSON syntax or type errors are returned unwrapped (matching Go).
/// - Invalid hash strings (via `Hash::from_str`, which matches
///   `chainhash.NewHashFromStr`) return `Kind::Encoding`.
pub fn unmarshal_hashes(raw: &[u8]) -> Result<Option<Vec<Hash>>, AnyError> {
    let trimmed = raw.trim_ascii();
    if trimmed == b"null" {
        return Ok(None);
    }
    let strings: Vec<String> =
        serde_json::from_slice(trimmed).map_err(|err| AnyError::new(err.to_string()))?;
    let mut out = Vec::with_capacity(strings.len());
    for s in strings {
        let h = Hash::from_str(&s)
            .map_err(|err| AnyError::from(e!(Kind::Encoding, err.to_string())))?;
        out.push(h);
    }
    Ok(Some(out))
}

/// Mirrors `headers.UnmarshalJSON` (`json.go:234-253`).
///
/// - Exact JSON `null` returns `Ok(None)`.
/// - JSON syntax or type errors are returned unwrapped.
/// - Hex/header deserialization errors return `Kind::Encoding`.
pub fn unmarshal_headers(raw: &[u8]) -> Result<Option<Vec<BlockHeader>>, AnyError> {
    let trimmed = raw.trim_ascii();
    if trimmed == b"null" {
        return Ok(None);
    }
    let strings: Vec<String> =
        serde_json::from_slice(trimmed).map_err(|err| AnyError::new(err.to_string()))?;
    let mut out = Vec::with_capacity(strings.len());
    for s in strings {
        let bytes = decode_hex_bytes(s.as_bytes())?;
        let (hdr, _) = BlockHeader::from_bytes(&bytes)
            .map_err(|err| AnyError::from(e!(Kind::Encoding, err.to_string())))?;
        out.push(hdr);
    }
    Ok(Some(out))
}

/// Mirrors `transactions.UnmarshalJSON` (`json.go:259-281`).
///
/// - Exact JSON `null` returns `Ok(None)`.
/// - Empty array `[]` returns `Ok(Some(vec![]))`.
/// - JSON syntax or non-array errors are returned unwrapped.
/// - Non-string array elements return `Kind::Encoding` (`"not a string"`).
/// - Hex/tx deserialization errors return `Kind::Encoding`.
pub fn unmarshal_transactions(raw: &[u8]) -> Result<Option<Vec<MsgTx>>, AnyError> {
    let trimmed = raw.trim_ascii();
    if trimmed == b"null" {
        return Ok(None);
    }
    let items: Vec<Box<RawValue>> =
        serde_json::from_slice(trimmed).map_err(|err| AnyError::new(err.to_string()))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let tx = unhex_msg_tx(item.get().as_bytes())?;
        out.push(tx);
    }
    Ok(Some(out))
}

/// Mirrors `messageArray[wire.MsgMixPairReq].UnmarshalJSON` (`json.go:299-321`).
pub fn unmarshal_mix_pair_requests(
    raw: &[u8],
    pver: u32,
) -> Result<Option<Vec<MsgMixPairReq>>, AnyError> {
    let trimmed = raw.trim_ascii();
    if trimmed == b"null" {
        return Ok(None);
    }
    let items: Vec<Box<RawValue>> =
        serde_json::from_slice(trimmed).map_err(|err| AnyError::new(err.to_string()))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let pr = unhex_raw(
            item.get().as_bytes(),
            |bytes| match decode_message_payload_prefix("mixpairreq", bytes, pver) {
                Ok(dcroxide_wire::Message::MixPairReq(m)) => Ok(m),
                Ok(_) => unreachable!("command mixpairreq decodes to MixPairReq"),
                Err(err) => Err(AnyError::new(err.to_string())),
            },
        )?;
        out.push(pr);
    }
    Ok(Some(out))
}

/// Encodes a serializable value into a `Box<RawValue>` parameter.
pub(crate) fn raw_param<T: serde::Serialize>(val: &T) -> Result<Box<RawValue>, AnyError> {
    let s = serde_json::to_string(val).map_err(|err| AnyError::new(err.to_string()))?;
    RawValue::from_string(s).map_err(|err| AnyError::new(err.to_string()))
}

/// Wraps a pre-formatted valid JSON string into a `Box<RawValue>`.
pub(crate) fn raw_from_json(json: String) -> Result<Box<RawValue>, AnyError> {
    RawValue::from_string(json).map_err(|err| AnyError::new(err.to_string()))
}

#[cfg(test)]
mod upstream_json_tests {
    //! Verbatim port of upstream `rpc/client/dcrd/json_test.go` (parity pin
    //! `54b85b33`), plus OQ3 (a) edge cases.

    use super::*;

    #[test]
    fn test_unmarshal_hashes() {
        // null -> empty/None without error.
        let got = unmarshal_hashes(b"null").expect("null hashes");
        assert!(got.is_none());

        // Invalid JSON -> error.
        assert!(unmarshal_hashes(b"[\"").is_err());

        // Invalid hashes -> Kind::Encoding.
        let err = unmarshal_hashes(br#"["Invalid Hash 1","Invalid Hash 2"]"#).unwrap_err();
        assert!(err.is_kind(Kind::Encoding), "expected Encoding, got {err}");

        // Valid hashes -> decode without error.
        let hash0 = "b751872e37415e433250d6c8af37441632724ed920b71072b0fc5f9604472633";
        let hash1 = "d41988665c526f7d484c14e1c2a0973f6b0556ed5a0e28c4584977e21ef6d270";
        let input = format!(r#"["{hash0}","{hash1}"]"#);
        let got = unmarshal_hashes(input.as_bytes())
            .expect("valid hashes")
            .expect("non-null");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].to_string(), hash0);
        assert_eq!(got[1].to_string(), hash1);

        // Uppercase hex and short hash (chainhash.NewHashFromStr) accepted.
        let short = unmarshal_hashes(br#"["AB",""]"#)
            .expect("short hashes")
            .expect("non-null");
        assert_eq!(short[0], Hash::from_str("ab").unwrap());
        assert_eq!(short[1], Hash::default());
    }

    #[test]
    fn test_marshal_hashes() {
        // Empty/None encodes to null without error.
        assert_eq!(marshal_hashes(None), "null");
        assert_eq!(marshal_hashes(Some(&[])), "[]");

        // Valid hashes encode without error.
        let h0 = "b751872e37415e433250d6c8af37441632724ed920b71072b0fc5f9604472633";
        let h1 = "d41988665c526f7d484c14e1c2a0973f6b0556ed5a0e28c4584977e21ef6d270";
        let hash0 = Hash::from_str(h0).unwrap();
        let hash1 = Hash::from_str(h1).unwrap();
        let out = marshal_hashes(Some(&[hash0, hash1]));
        assert_eq!(out, format!(r#"["{h0}","{h1}"]"#));
    }

    #[test]
    fn test_unmarshal_headers() {
        assert!(unmarshal_headers(b"null").expect("null headers").is_none());
        assert!(unmarshal_headers(b"[\"").is_err());

        let err = unmarshal_headers(br#"["Invalid Header 1","Invalid Header 2"]"#).unwrap_err();
        assert!(err.is_kind(Kind::Encoding), "expected Encoding, got {err}");

        let mut header0 = BlockHeader::from_bytes(&[0u8; 180]).unwrap().0;
        header0.version = 6;
        header0.timestamp = 1_533_513_600;
        header0.bits = 1;
        header0.sbits = 20_000_000;
        header0.nonce = 0x18ae_a41a;
        header0.stake_version = 6;

        let mut header1 = BlockHeader::from_bytes(&[0u8; 180]).unwrap().0;
        header1.version = 1;
        header1.timestamp = 1_454_954_400;
        header1.bits = 0x1b01_ffff;
        header1.sbits = 200_000_000;
        header1.nonce = 0;
        header1.stake_version = 3;
        let input = format!(
            r#"["{}","{}"]"#,
            encode_hex_lower(&header0.serialize()),
            encode_hex_lower(&header1.serialize()),
        );
        let got = unmarshal_headers(input.as_bytes())
            .expect("valid headers")
            .expect("non-null");
        assert_eq!(got, vec![header0, header1]);
    }

    #[test]
    fn test_unmarshal_transactions() {
        assert!(unmarshal_transactions(b"null").expect("null txs").is_none());
        assert!(unmarshal_transactions(b"[\"").is_err());

        let err = unmarshal_transactions(b"[1234]").unwrap_err();
        assert!(err.is_kind(Kind::Encoding), "expected Encoding, got {err}");

        let err = unmarshal_transactions(br#"["Invalid Transaction 1","Invalid Transaction 2"]"#)
            .unwrap_err();
        assert!(err.is_kind(Kind::Encoding), "expected Encoding, got {err}");

        let txn0 = MsgTx {
            ser_type: dcroxide_wire::TxSerializeType::Full,
            version: 1,
            tx_in: Vec::new(),
            tx_out: Vec::new(),
            lock_time: 0,
            expiry: 0,
        };
        let txn1 = MsgTx {
            ser_type: dcroxide_wire::TxSerializeType::Full,
            version: 123,
            tx_in: Vec::new(),
            tx_out: Vec::new(),
            lock_time: 69420,
            expiry: 0,
        };
        let input = format!(
            r#"["{}","{}"]"#,
            encode_hex_lower(&txn0.serialize()),
            encode_hex_lower(&txn1.serialize()),
        );
        let got = unmarshal_transactions(input.as_bytes())
            .expect("valid txs")
            .expect("non-null");
        assert_eq!(got, vec![txn0, txn1]);

        // Trailing hex bytes after a complete transaction are ignored (OQ3 (a)).
        let with_trailing = format!(r#"["{}deadbeef"]"#, encode_hex_lower(&got[0].serialize()));
        let got_trailing = unmarshal_transactions(with_trailing.as_bytes())
            .expect("trailing hex")
            .expect("non-null");
        assert_eq!(got_trailing, vec![got[0].clone()]);
    }

    #[test]
    fn test_unmarshal_hash() {
        let short = format!(r#""{}""#, "f".repeat(63));
        assert!(
            unmarshal_strict_hash(short.as_bytes())
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );

        let long = format!(r#""{}""#, "f".repeat(65));
        assert!(
            unmarshal_strict_hash(long.as_bytes())
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );

        let missing_end = format!(r#""{}"#, "f".repeat(65));
        assert!(
            unmarshal_strict_hash(missing_end.as_bytes())
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );

        let missing_start = format!(r#"{}""#, "f".repeat(65));
        assert!(
            unmarshal_strict_hash(missing_start.as_bytes())
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );

        let valid_hex = "f".repeat(64);
        let valid = format!(r#""{valid_hex}""#);
        let got = unmarshal_strict_hash(valid.as_bytes()).expect("valid strict hash");
        assert_eq!(got.to_string(), valid_hex);
    }

    #[test]
    fn test_unmarshal_cfilter_v2() {
        // Empty string "" -> empty filter (N = 0).
        let empty = unmarshal_cfilter_v2(br#""""#).expect("empty cfilter");
        assert_eq!(empty.n(), 0);

        // Odd hex -> Kind::Encoding.
        let err = unmarshal_cfilter_v2(br#""abc""#).unwrap_err();
        assert!(err.is_kind(Kind::Encoding));

        // Non-string -> Kind::Encoding.
        let err = unmarshal_cfilter_v2(b"null").unwrap_err();
        assert!(err.is_kind(Kind::Encoding));
    }
}
