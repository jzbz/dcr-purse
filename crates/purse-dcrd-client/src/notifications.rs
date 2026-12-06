// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Decoders for the five `dcrd` JSON-RPC websocket notifications handled by
//! `dcrwallet` (`rpc/client/dcrd/notifications.go`, Spec 15 §4.5, OQ3 (a)).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use dcroxide_chainhash::Hash;
use dcroxide_wire::{BlockHeader, MsgTx};
use purse_errors::{AnyError, Kind, e};
use serde_json::value::RawValue;

use crate::json::{
    unhex_block_header, unhex_buffer, unhex_msg_tx, unmarshal_strict_hash, unmarshal_transactions,
};
use crate::types::MixMessage;

/// Decoded payload of a `winningtickets` notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinningTicketsNtfn {
    /// Block hash for which the tickets were drawn.
    pub block: Hash,
    /// Block height.
    pub height: i32,
    /// Winning ticket hashes, sorted deterministically by numeric map key
    /// (with lexicographic fallback for non-numeric keys; OQ3 (a) / Q7).
    pub winners: Vec<Hash>,
}

/// Decoded payload of a `blockconnected` notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockConnectedNtfn {
    /// Connected block header.
    pub header: BlockHeader,
    /// Relevant transactions matching the loaded tx filter, or `None` when
    /// `dcrd` sent JSON `null` (no matches).
    pub relevant: Option<Vec<MsgTx>>,
}

/// Decodes a positional JSON array of raw elements, matching Go's
/// `unmarshalArray` (`notifications.go:16-22`):
/// - `None` or empty input -> `Kind::Encoding` (`unexpected end of JSON input`).
/// - JSON `null` -> `Ok(None)` (targets retain zero values).
/// - Non-array JSON -> `Kind::Encoding`.
/// - Array of any length -> `Ok(Some(elements))`.
fn zero_block_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; 180])
        .expect("180 zero bytes always decode to a zero BlockHeader")
        .0
}

fn unmarshal_raw_array(params: Option<&RawValue>) -> Result<Option<Vec<Box<RawValue>>>, AnyError> {
    let Some(raw) = params else {
        return Err(e!(Kind::Encoding, "unexpected end of JSON input").into());
    };
    let s = raw.get().trim();
    if s.is_empty() {
        return Err(e!(Kind::Encoding, "unexpected end of JSON input").into());
    }
    if s == "null" {
        return Ok(None);
    }
    serde_json::from_str::<Vec<Box<RawValue>>>(s)
        .map(Some)
        .map_err(|err| e!(Kind::Encoding, err.to_string()).into())
}

fn is_json_null(raw: &RawValue) -> bool {
    raw.get().trim() == "null"
}

fn cmp_winner_keys(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(na), Ok(nb)) => na.cmp(&nb).then_with(|| a.cmp(b)),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// Extracts the parameters from a `winningtickets` JSON-RPC notification
/// (`notifications.go:26-42`, OQ3 (a)).
///
/// Per OQ3 (a):
/// - Returns `Kind::Encoding` instead of panicking when the block hash or any
///   winning ticket hash is missing or `null` (Q9).
/// - Sorts ticket keys numerically with lexicographic fallback (Q7),
///   preserving `dcrd`'s `"0"`, `"1"`, ... index order deterministically.
pub fn winning_tickets(params: Option<&RawValue>) -> Result<WinningTicketsNtfn, AnyError> {
    let Some(elems) = unmarshal_raw_array(params)? else {
        return Err(e!(Kind::Encoding, "missing winningtickets block hash").into());
    };

    let Some(block_raw) = elems.first() else {
        return Err(e!(Kind::Encoding, "missing winningtickets block hash").into());
    };
    if is_json_null(block_raw) {
        return Err(e!(Kind::Encoding, "null winningtickets block hash").into());
    }
    let block = unmarshal_strict_hash(block_raw.get().as_bytes())?;

    let height: i32 = match elems.get(1) {
        None => 0,
        Some(raw) if is_json_null(raw) => 0,
        Some(raw) => serde_json::from_str::<i32>(raw.get())
            .map_err(|err| AnyError::from(e!(Kind::Encoding, err.to_string())))?,
    };

    let winners = match elems.get(2) {
        None => Vec::new(),
        Some(raw) if is_json_null(raw) => Vec::new(),
        Some(raw) => {
            // Use a map so duplicate keys keep the last value (matching Go).
            let raw_map: BTreeMap<String, Box<RawValue>> = serde_json::from_str(raw.get())
                .map_err(|err| AnyError::from(e!(Kind::Encoding, err.to_string())))?;
            let mut entries: Vec<(String, Hash)> = Vec::with_capacity(raw_map.len());
            for (k, v) in raw_map {
                if is_json_null(&v) {
                    return Err(e!(
                        Kind::Encoding,
                        format!("null winningtickets hash for key {k:?}")
                    )
                    .into());
                }
                let h = unmarshal_strict_hash(v.get().as_bytes())?;
                entries.push((k, h));
            }
            entries.sort_by(|(a, _), (b, _)| cmp_winner_keys(a, b));
            entries.into_iter().map(|(_, h)| h).collect()
        }
    };

    Ok(WinningTicketsNtfn {
        block,
        height,
        winners,
    })
}

/// Extracts the parameters from a `blockconnected` JSON-RPC notification
/// (`notifications.go:46-57`).
pub fn block_connected(params: Option<&RawValue>) -> Result<BlockConnectedNtfn, AnyError> {
    let Some(elems) = unmarshal_raw_array(params)? else {
        return Ok(BlockConnectedNtfn {
            header: zero_block_header(),
            relevant: None,
        });
    };

    let header = match elems.first() {
        None => zero_block_header(),
        Some(raw) if is_json_null(raw) => zero_block_header(),
        Some(raw) => unhex_block_header(raw.get().as_bytes())?,
    };

    let relevant = match elems.get(1) {
        None => None,
        Some(raw) if is_json_null(raw) => None,
        Some(raw) => unmarshal_transactions(raw.get().as_bytes())
            .map_err(|err| AnyError::from(e!(Kind::Encoding, err)))?,
    };

    Ok(BlockConnectedNtfn { header, relevant })
}

/// Extracts the transaction from a `relevanttxaccepted` JSON-RPC notification
/// (`notifications.go:61-67`).
pub fn relevant_tx_accepted(params: Option<&RawValue>) -> Result<MsgTx, AnyError> {
    decode_single_tx_ntfn(params)
}

/// Extracts the transaction from a `tspend` JSON-RPC notification
/// (`notifications.go:70-76`).
pub fn tspend(params: Option<&RawValue>) -> Result<MsgTx, AnyError> {
    decode_single_tx_ntfn(params)
}

fn decode_single_tx_ntfn(params: Option<&RawValue>) -> Result<MsgTx, AnyError> {
    let Some(elems) = unmarshal_raw_array(params)? else {
        return Ok(MsgTx::default());
    };
    match elems.first() {
        None => Ok(MsgTx::default()),
        Some(raw) if is_json_null(raw) => Ok(MsgTx::default()),
        Some(raw) => unhex_msg_tx(raw.get().as_bytes()),
    }
}

/// Extracts the mixing message from a `mixmessage` JSON-RPC notification
/// (`notifications.go:80-115`).
pub fn mix_message(params: Option<&RawValue>) -> Result<MixMessage, AnyError> {
    let Some(elems) = unmarshal_raw_array(params)? else {
        return Err(AnyError::new("unrecognized mixing message command string"));
    };

    let command: String = match elems.first() {
        None => String::new(),
        Some(raw) if is_json_null(raw) => String::new(),
        Some(raw) => serde_json::from_str::<String>(raw.get())
            .map_err(|err| AnyError::from(e!(Kind::Encoding, err.to_string())))?,
    };

    let payload: Vec<u8> = match elems.get(1) {
        None => Vec::new(),
        Some(raw) if is_json_null(raw) => Vec::new(),
        Some(raw) => unhex_buffer(raw.get().as_bytes())?,
    };

    match MixMessage::decode_by_command(&command, &payload) {
        Ok(Some(msg)) => Ok(msg),
        Ok(None) => Err(AnyError::new("unrecognized mixing message command string")),
        Err(err) => Err(AnyError::new(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn raw(s: &str) -> Box<RawValue> {
        RawValue::from_string(s.to_string()).expect("valid raw json")
    }

    #[test]
    fn winning_tickets_sorts_keys_numerically_and_rejects_nulls() {
        let block = "00000000000000000000000000000000000000000000000000000000000000aa";
        let t0 = "0000000000000000000000000000000000000000000000000000000000000001";
        let t2 = "0000000000000000000000000000000000000000000000000000000000000002";
        let t10 = "000000000000000000000000000000000000000000000000000000000000000a";
        let tz = "00000000000000000000000000000000000000000000000000000000000000ff";
        let params = raw(&format!(
            r#"["{block}",42,{{"10":"{t10}","2":"{t2}","0":"{t0}","z":"{tz}"}}]"#
        ));
        let got = winning_tickets(Some(&params)).expect("winning_tickets");
        assert_eq!(got.block, Hash::from_str(block).unwrap());
        assert_eq!(got.height, 42);
        assert_eq!(
            got.winners,
            vec![
                Hash::from_str(t0).unwrap(),
                Hash::from_str(t2).unwrap(),
                Hash::from_str(t10).unwrap(),
                Hash::from_str(tz).unwrap(),
            ]
        );

        // OQ3 (a) Q9: null params, missing block, null block, or null ticket value -> Kind::Encoding.
        for bad in [
            "null",
            "[]",
            "[null,1,{}]",
            &format!(r#"["{block}",1,{{"0":null}}]"#),
        ] {
            let err = winning_tickets(Some(&raw(bad))).unwrap_err();
            assert!(
                err.is_kind(Kind::Encoding),
                "case {bad}: expected Encoding, got {err}"
            );
        }
    }

    #[test]
    fn absent_params_is_encoding_error() {
        assert!(block_connected(None).unwrap_err().is_kind(Kind::Encoding));
        assert!(
            relevant_tx_accepted(None)
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );
        assert!(tspend(None).unwrap_err().is_kind(Kind::Encoding));
        assert!(mix_message(None).unwrap_err().is_kind(Kind::Encoding));
    }

    #[test]
    fn unrecognized_mix_command_matches_go_text() {
        let err = mix_message(Some(&raw(r#"["bogus","00"]"#))).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unrecognized mixing message command string"
        );
    }
}
