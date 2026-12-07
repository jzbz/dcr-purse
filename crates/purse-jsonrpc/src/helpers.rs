// SPDX-License-Identifier: ISC
//! Shared wire/encoding helpers, Go-compatible JSON builders, and passthrough
//! adapters for JSON-RPC method handlers (zero `serde`).

#![allow(clippy::arithmetic_side_effects)]

use std::str::FromStr;
use std::sync::Arc;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_dcrjson::{GoType, GoValue, RPCError, codes, gojson};
use dcroxide_rpctypes::chainsvrresults::{
    marshal_vin, script_pub_key_result, script_sig, tx_raw_result, vin, vout,
};
use dcroxide_stake::{
    TxType, addr_from_sstx_pk_scr_commitment, amount_from_sstx_pk_scr_commitment,
    determine_tx_type, is_ssgen, is_tspend,
};
use dcroxide_standalone::{is_coin_base_tx, is_treasury_base};
use dcroxide_txscript::disasm_string;
use dcroxide_txscript::stdaddr::{
    self, Address, decode_address as stdaddr_decode, new_address_pub_key_ecdsa_secp256k1_v0_raw,
};
use dcroxide_txscript::stdscript::{self, determine_required_sigs, extract_addrs};
use dcroxide_wire::{BlockHeader, MsgTx};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::{AnyError, e};
use purse_rpctypes::results::list_transactions_result;
use purse_wallet::{ListTransactionsResult, LiveTicketQuerier, PreciseStakeQuerier};

use crate::errors::{err_unloaded_wallet, rpc_error};
use crate::json_wire::encode_json_string;
use crate::server::{PassthroughCaller, ServerInner};

/// Go's `sstxCommitmentString` (`internal/rpc/jsonrpc/methods.go:82`).
pub const SSTX_COMMITMENT_STRING: &str = "sstxcommitment";

/// Go's `dcrwallet/version.Integer` (`1000000*2 + 10000*2 + 100*0`) per ADR-0005.
pub const WALLET_VERSION_INTEGER: i32 = 2_020_000;

/// Helper to load the wallet from `srv.wallet_source` or return `errUnloadedWallet`.
pub fn loaded_wallet(srv: &ServerInner) -> Result<Arc<purse_wallet::Wallet>, RPCError> {
    srv.wallet_source
        .loaded_wallet()
        .ok_or_else(err_unloaded_wallet)
}

// -----------------------------------------------------------------------------
// Typed GoValue field extractors for parsed CmdInstance::fields
// -----------------------------------------------------------------------------

pub fn req_str(fields: &[GoValue], idx: usize) -> Result<&str, RPCError> {
    match fields.get(idx) {
        Some(GoValue::String(s)) => Ok(s.as_str()),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing string parameter at index {idx}"),
        )),
    }
}

pub fn opt_str(fields: &[GoValue], idx: usize) -> Option<&str> {
    match fields.get(idx) {
        Some(GoValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

pub fn req_bool(fields: &[GoValue], idx: usize) -> Result<bool, RPCError> {
    match fields.get(idx) {
        Some(GoValue::Bool(b)) => Ok(*b),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing bool parameter at index {idx}"),
        )),
    }
}

pub fn opt_bool(fields: &[GoValue], idx: usize) -> Option<bool> {
    match fields.get(idx) {
        Some(GoValue::Bool(b)) => Some(*b),
        _ => None,
    }
}

pub fn req_i64(fields: &[GoValue], idx: usize) -> Result<i64, RPCError> {
    match fields.get(idx) {
        Some(GoValue::Int(n)) => Ok(*n),
        Some(GoValue::Uint(n)) => i64::try_from(*n)
            .map_err(|_| rpc_error(codes::INVALID_PARAMETER, "integer parameter out of range")),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing integer parameter at index {idx}"),
        )),
    }
}

pub fn opt_i64(fields: &[GoValue], idx: usize) -> Option<i64> {
    match fields.get(idx) {
        Some(GoValue::Int(n)) => Some(*n),
        Some(GoValue::Uint(n)) => i64::try_from(*n).ok(),
        _ => None,
    }
}

pub fn opt_i32(fields: &[GoValue], idx: usize) -> Option<i32> {
    opt_i64(fields, idx).map(|n| n as i32)
}

pub fn req_u32(fields: &[GoValue], idx: usize) -> Result<u32, RPCError> {
    match fields.get(idx) {
        Some(GoValue::Uint(n)) => u32::try_from(*n)
            .map_err(|_| rpc_error(codes::INVALID_PARAMETER, "uint32 parameter out of range")),
        Some(GoValue::Int(n)) => u32::try_from(*n)
            .map_err(|_| rpc_error(codes::INVALID_PARAMETER, "uint32 parameter out of range")),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing uint32 parameter at index {idx}"),
        )),
    }
}

pub fn req_i8(fields: &[GoValue], idx: usize) -> Result<i8, RPCError> {
    match fields.get(idx) {
        Some(GoValue::Int(n)) => i8::try_from(*n)
            .map_err(|_| rpc_error(codes::INVALID_PARAMETER, "int8 parameter out of range")),
        Some(GoValue::Uint(n)) => i8::try_from(*n)
            .map_err(|_| rpc_error(codes::INVALID_PARAMETER, "int8 parameter out of range")),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing int8 parameter at index {idx}"),
        )),
    }
}

pub fn req_str_slice(fields: &[GoValue], idx: usize) -> Result<Vec<String>, RPCError> {
    match fields.get(idx) {
        Some(GoValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    GoValue::String(s) => out.push(s.clone()),
                    _ => {
                        return Err(rpc_error(
                            codes::INVALID_PARAMETER,
                            "expected string element in array",
                        ));
                    }
                }
            }
            Ok(out)
        }
        Some(GoValue::Null) => Ok(Vec::new()),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("missing string array parameter at index {idx}"),
        )),
    }
}

pub fn opt_str_slice(fields: &[GoValue], idx: usize) -> Result<Option<Vec<String>>, RPCError> {
    match fields.get(idx) {
        None | Some(GoValue::Null) => Ok(None),
        Some(GoValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    GoValue::String(s) => out.push(s.clone()),
                    _ => {
                        return Err(rpc_error(
                            codes::INVALID_PARAMETER,
                            "expected string element in array",
                        ));
                    }
                }
            }
            Ok(Some(out))
        }
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("invalid string array parameter at index {idx}"),
        )),
    }
}

// -----------------------------------------------------------------------------
// Hex, base64, hash, address, difficulty, confirmations
// -----------------------------------------------------------------------------

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("encoding/hex: odd length hex string".to_string());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        let hi = from_hex_nibble(chunk[0])
            .ok_or_else(|| format!("encoding/hex: invalid byte: U+{:04X}", chunk[0]))?;
        let lo = from_hex_nibble(chunk[1])
            .ok_or_else(|| format!("encoding/hex: invalid byte: U+{:04X}", chunk[1]))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn from_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strict standard base64 decoder mirroring Go's `base64.StdEncoding.DecodeString`
/// (ignores `\r` and `\n`, requires valid 4-char blocks with `=` padding).
pub fn decode_base64_std(input: &str) -> Result<Vec<u8>, String> {
    let mut clean: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b == b'\r' || b == b'\n' {
            continue;
        }
        clean.push(b);
    }
    if !clean.len().is_multiple_of(4) {
        return Err(format!(
            "illegal base64 data at input byte {}",
            clean.len() - (clean.len() % 4)
        ));
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (block_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let base_off = block_idx * 4;
        let is_last = base_off + 4 == clean.len();
        let a = b64_val(chunk[0])
            .ok_or_else(|| format!("illegal base64 data at input byte {base_off}"))?;
        let b = b64_val(chunk[1])
            .ok_or_else(|| format!("illegal base64 data at input byte {}", base_off + 1))?;
        if chunk[2] == b'=' {
            if chunk[3] != b'=' || !is_last {
                return Err(format!(
                    "illegal base64 data at input byte {}",
                    base_off + 2
                ));
            }
            out.push((a << 2) | (b >> 4));
        } else {
            let c = b64_val(chunk[2])
                .ok_or_else(|| format!("illegal base64 data at input byte {}", base_off + 2))?;
            if chunk[3] == b'=' {
                if !is_last {
                    return Err(format!(
                        "illegal base64 data at input byte {}",
                        base_off + 3
                    ));
                }
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            } else {
                let d = b64_val(chunk[3])
                    .ok_or_else(|| format!("illegal base64 data at input byte {}", base_off + 3))?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Parse a display-order Decred hash string (`chainhash.NewHashFromStr`).
pub fn parse_hash(s: &str) -> Result<Hash, RPCError> {
    Hash::from_str(s).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err.to_string()))
}

/// Go's `decodeAddress` (`internal/rpc/jsonrpc/methods.go:1829-1851`).
pub fn decode_address(s: &str, params: &Params) -> Result<Address, RPCError> {
    // Secp256k1 pubkey as a hex string (compressed 33B = 66 chars, uncompressed 65B = 130 chars).
    if s.len() == 66 || s.len() == 130 {
        let pub_key_bytes = hex_decode(s).map_err(|err| rpc_error(codes::WALLET, err))?;
        let pub_key_addr = new_address_pub_key_ecdsa_secp256k1_v0_raw(&pub_key_bytes, params)
            .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
        return Ok(pub_key_addr);
    }

    stdaddr_decode(s, params).map_err(|err| {
        rpc_error(
            codes::INVALID_ADDRESS_OR_KEY,
            format!("invalid address {s:?}: decode failed: `{err}`"),
        )
    })
}

/// Go's `confirms` (`methods.go` / `wallet/txrules`).
pub fn confirms(tx_height: i32, cur_height: i32) -> i32 {
    if tx_height == -1 {
        return 0;
    }
    if cur_height < tx_height {
        return 0;
    }
    cur_height - tx_height + 1
}

/// Go's `difficultyRatio` (`methods.go:1708-1724`): proof-of-work difficulty
/// as a multiple of the minimum difficulty (`params.pow_limit_bits`), rounded
/// to 8 decimal places. Guards zero target so malformed headers never panic.
pub fn difficulty_ratio(bits: u32, params: &Params) -> f64 {
    let (max_m, max_shift, max_neg) = unpack_compact(params.pow_limit_bits);
    let (tgt_m, tgt_shift, tgt_neg) = unpack_compact(bits);
    if tgt_m == 0 {
        return 0.0;
    }
    if max_m == 0 {
        return 0.0;
    }
    let exp_diff = max_shift - tgt_shift;
    let mut ratio = (max_m as f64) / (tgt_m as f64) * 2.0_f64.powi(exp_diff);
    if max_neg != tgt_neg {
        ratio = -ratio;
    }
    if !ratio.is_finite() {
        return 0.0;
    }
    format!("{ratio:.8}").parse::<f64>().unwrap_or(0.0)
}

fn unpack_compact(compact: u32) -> (u32, i32, bool) {
    let mut mantissa = compact & 0x007f_ffff;
    let neg = (compact & 0x0080_0000) != 0;
    let exp = (compact >> 24) as i32;
    if exp <= 3 {
        mantissa >>= 8 * (3 - exp);
        (mantissa, 0, neg)
    } else {
        (mantissa, 8 * (exp - 3), neg)
    }
}

/// Convert UTF-8 account name bytes losslessly (lossy fallback only for non-UTF-8).
pub fn bytes_to_string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Encode a `GoValue` with a `GoType` descriptor into JSON.
pub fn encode_go(typ: &GoType, val: &GoValue) -> String {
    gojson::encode(typ, val)
}

/// Encode a slice of strings as a JSON array (empty slice -> `[]`).
pub fn encode_string_array(items: &[String]) -> String {
    let vals: Vec<GoValue> = items.iter().map(|s| GoValue::String(s.clone())).collect();
    gojson::encode(&GoType::String.slice(), &GoValue::Array(vals))
}

// -----------------------------------------------------------------------------
// ListTransactionsResult & TxRawResult builders
// -----------------------------------------------------------------------------

/// Convert a [`purse_wallet::ListTransactionsResult`] to a [`GoValue`] matching
/// `purse_rpctypes::results::list_transactions_result()`.
pub fn list_tx_to_go_value(item: &ListTransactionsResult) -> GoValue {
    let block_hash = item.block_hash.map(|h| h.to_string()).unwrap_or_default();
    let fee_val = match item.fee {
        Some(f) => GoValue::Float64(f.to_coin()),
        None => GoValue::Null,
    };
    let conflicts: Vec<GoValue> = item
        .wallet_conflicts
        .iter()
        .map(|h| GoValue::String(h.to_string()))
        .collect();
    // Field order matches `purse_rpctypes::results::list_transactions_result()`:
    // 0: Account, 1: Address, 2: Amount, 3: BlockHash, 4: BlockIndex (*int64),
    // 5: BlockTime, 6: Category, 7: Confirmations, 8: Fee (*float64),
    // 9: Generated, 10: InvolvesWatchOnly, 11: Time, 12: TimeReceived,
    // 13: TxID, 14: TxType (*ListTransactionsTxType), 15: Vout,
    // 16: WalletConflicts, 17: Comment, 18: OtherAccount
    GoValue::Struct(vec![
        GoValue::String(bytes_to_string(&item.account)),
        GoValue::String(item.address.clone()),
        GoValue::Float64(item.amount.to_coin()),
        GoValue::String(block_hash),
        GoValue::Null,
        GoValue::Int(item.block_time),
        GoValue::String(item.category.clone()),
        GoValue::Int(item.confirmations),
        fee_val,
        GoValue::Bool(item.generated),
        GoValue::Bool(false),
        GoValue::Int(item.time),
        GoValue::Int(item.time_received),
        GoValue::String(item.txid.to_string()),
        GoValue::String(item.tx_type.as_str().to_string()),
        GoValue::Uint(u64::from(item.vout)),
        GoValue::Array(conflicts),
        GoValue::String(String::new()),
        GoValue::String(String::new()),
    ])
}

/// Encode a slice of [`ListTransactionsResult`] as a JSON array (`[]` when empty).
pub fn encode_list_transactions(items: &[ListTransactionsResult]) -> String {
    let slice: Vec<GoValue> = items.iter().map(list_tx_to_go_value).collect();
    gojson::encode(&list_transactions_result().slice(), &GoValue::Array(slice))
}

/// Build a `dcrdtypes.TxRawResult` [`GoValue`] matching Go's `createTxRawResult`
/// (`methods.go:1507-1704`), using `marshal_vin` so coinbase/stakebase/treasury
/// inputs emit the exact custom JSON shape.
pub fn create_tx_raw_result(
    params: &Params,
    mtx: &MsgTx,
    blk_idx: u32,
    blk_header: &BlockHeader,
    confirmations: i64,
    is_treasury_enabled: bool,
) -> GoValue {
    let raw_bytes = mtx.serialize();
    let hex_tx = hex_encode(&raw_bytes);
    let vins = create_vin_list(mtx, is_treasury_enabled);
    let vouts = create_vout_list(mtx, params);
    let blk_ts = i64::from(blk_header.timestamp);
    // Field order matches `dcroxide_rpctypes::chainsvrresults::tx_raw_result()`:
    // 0: Hex, 1: Txid, 2: Version, 3: LockTime, 4: Expiry, 5: Vin, 6: Vout,
    // 7: BlockHash, 8: BlockHeight, 9: BlockIndex, 10: Confirmations,
    // 11: Time, 12: Blocktime
    GoValue::Struct(vec![
        GoValue::String(hex_tx),
        GoValue::String(mtx.tx_hash().to_string()),
        GoValue::Int(i64::from(mtx.version as i32)),
        GoValue::Uint(u64::from(mtx.lock_time)),
        GoValue::Uint(u64::from(mtx.expiry)),
        GoValue::Array(vins),
        GoValue::Array(vouts),
        GoValue::String(blk_header.block_hash().to_string()),
        GoValue::Int(i64::from(blk_header.height)),
        GoValue::Uint(u64::from(blk_idx)),
        GoValue::Int(confirmations),
        GoValue::Int(blk_ts),
        GoValue::Int(blk_ts),
    ])
}

/// Encode `TxRawResult` using `tx_raw_result()` (used when encoding standalone
/// or inside `GetBlockVerboseResult`).
#[allow(dead_code)]
pub fn encode_tx_raw_result(val: &GoValue) -> String {
    gojson::encode(&tx_raw_result(), val)
}

#[allow(clippy::too_many_arguments)]
fn make_vin_raw(
    coinbase: String,
    stakebase: String,
    treasurybase: bool,
    treasury_spend: String,
    txid: String,
    vout_idx: u32,
    tree: i8,
    sequence: u32,
    amount_in: f64,
    block_height: u32,
    block_index: u32,
    script_sig_val: GoValue,
) -> GoValue {
    let _ = vin();
    let _ = script_sig();
    let val = GoValue::Struct(vec![
        GoValue::String(coinbase),
        GoValue::String(stakebase),
        GoValue::Bool(treasurybase),
        GoValue::String(treasury_spend),
        GoValue::String(txid),
        GoValue::Uint(u64::from(vout_idx)),
        GoValue::Int(i64::from(tree)),
        GoValue::Uint(u64::from(sequence)),
        GoValue::Float64(amount_in),
        GoValue::Uint(u64::from(block_height)),
        GoValue::Uint(u64::from(block_index)),
        script_sig_val,
    ]);
    GoValue::Raw(marshal_vin(&val))
}

fn create_vin_list(mtx: &MsgTx, is_treasury_enabled: bool) -> Vec<GoValue> {
    if mtx.tx_in.is_empty() {
        return Vec::new();
    }
    if is_treasury_enabled && is_treasury_base(mtx) {
        let tx_in = &mtx.tx_in[0];
        return vec![make_vin_raw(
            String::new(),
            String::new(),
            true,
            String::new(),
            String::new(),
            0,
            0,
            tx_in.sequence,
            Amount(tx_in.value_in).to_coin(),
            tx_in.block_height,
            tx_in.block_index,
            GoValue::Null,
        )];
    }
    if is_coin_base_tx(mtx, is_treasury_enabled) {
        let tx_in = &mtx.tx_in[0];
        return vec![make_vin_raw(
            hex_encode(&tx_in.signature_script),
            String::new(),
            false,
            String::new(),
            String::new(),
            0,
            0,
            tx_in.sequence,
            Amount(tx_in.value_in).to_coin(),
            tx_in.block_height,
            tx_in.block_index,
            GoValue::Null,
        )];
    }
    if is_treasury_enabled && is_tspend(mtx) {
        let tx_in = &mtx.tx_in[0];
        return vec![make_vin_raw(
            String::new(),
            String::new(),
            false,
            hex_encode(&tx_in.signature_script),
            String::new(),
            0,
            0,
            tx_in.sequence,
            Amount(tx_in.value_in).to_coin(),
            tx_in.block_height,
            tx_in.block_index,
            GoValue::Null,
        )];
    }

    let is_vote = is_ssgen(mtx);
    let mut out = Vec::with_capacity(mtx.tx_in.len());
    for (i, tx_in) in mtx.tx_in.iter().enumerate() {
        if is_vote && i == 0 {
            out.push(make_vin_raw(
                String::new(),
                hex_encode(&tx_in.signature_script),
                false,
                String::new(),
                String::new(),
                0,
                0,
                tx_in.sequence,
                Amount(tx_in.value_in).to_coin(),
                tx_in.block_height,
                tx_in.block_index,
                GoValue::Null,
            ));
            continue;
        }
        let (disbuf, _) = disasm_string(&tx_in.signature_script);
        let sig = GoValue::Struct(vec![
            GoValue::String(disbuf),
            GoValue::String(hex_encode(&tx_in.signature_script)),
        ]);
        out.push(make_vin_raw(
            String::new(),
            String::new(),
            false,
            String::new(),
            tx_in.previous_out_point.hash.to_string(),
            tx_in.previous_out_point.index,
            tx_in.previous_out_point.tree,
            tx_in.sequence,
            Amount(tx_in.value_in).to_coin(),
            tx_in.block_height,
            tx_in.block_index,
            sig,
        ));
    }
    out
}

fn create_vout_list(mtx: &MsgTx, params: &Params) -> Vec<GoValue> {
    let _ = vout();
    let _ = script_pub_key_result();
    let tx_type = determine_tx_type(mtx);
    let mut out = Vec::with_capacity(mtx.tx_out.len());
    for (i, v) in mtx.tx_out.iter().enumerate() {
        let (disbuf, _) = disasm_string(&v.pk_script);
        let (script_class, addrs, req_sigs, commit_amt): (
            String,
            Vec<Address>,
            u16,
            Option<Amount>,
        ) = if tx_type == TxType::SStx && (i % 2 != 0) {
            let addrs = match addr_from_sstx_pk_scr_commitment(&v.pk_script, params) {
                Ok(a) => vec![a],
                Err(_) => Vec::new(),
            };
            let amt = amount_from_sstx_pk_scr_commitment(&v.pk_script)
                .ok()
                .map(Amount);
            (SSTX_COMMITMENT_STRING.to_string(), addrs, 0, amt)
        } else {
            let (sc, addrs) = extract_addrs(v.version, &v.pk_script, params);
            let req = determine_required_sigs(v.version, &v.pk_script);
            (sc.name().to_string(), addrs, req, None)
        };

        let encoded_addrs: Vec<GoValue> =
            addrs.iter().map(|a| GoValue::String(a.encode())).collect();
        let commit_val = match commit_amt {
            Some(a) => GoValue::Float64(a.to_coin()),
            None => GoValue::Null,
        };
        // ScriptPubKeyResult fields:
        // 0: Asm, 1: Hex, 2: ReqSigs, 3: Type, 4: Addresses, 5: CommitAmt, 6: Version
        let spk = GoValue::Struct(vec![
            GoValue::String(disbuf),
            GoValue::String(hex_encode(&v.pk_script)),
            GoValue::Int(i64::from(req_sigs)),
            GoValue::String(script_class),
            GoValue::Array(encoded_addrs),
            commit_val,
            GoValue::Uint(0),
        ]);
        // Vout fields: 0: Value, 1: N, 2: Version, 3: ScriptPubKey
        out.push(GoValue::Struct(vec![
            GoValue::Float64(Amount(v.value).to_coin()),
            GoValue::Uint(i as u64),
            GoValue::Uint(u64::from(v.version)),
            spk,
        ]));
    }
    out
}

// -----------------------------------------------------------------------------
// Passthrough adapters for precise stake info & live ticket queries
// -----------------------------------------------------------------------------

/// [`PreciseStakeQuerier`] backed by a [`PassthroughCaller`] (`getrawmempool`).
pub struct PassthroughPreciseStakeQuerier {
    pub caller: Arc<dyn PassthroughCaller>,
}

impl PreciseStakeQuerier for PassthroughPreciseStakeQuerier {
    fn mempool_ticket_count(&self, ctx: &Ctx) -> Result<u32, AnyError> {
        let raw = self
            .caller
            .call_raw(
                ctx,
                "getrawmempool",
                &["false".to_string(), encode_json_string("tickets")],
            )
            .map_err(|err| e!(err.into_rpc_error().message))?;
        let val = gojson::decode(&GoType::String.slice(), &raw)
            .map_err(|err| e!(format!("decode getrawmempool result: {err:?}")))?;
        match val {
            GoValue::Array(items) => Ok(items.len() as u32),
            GoValue::Null => Ok(0),
            _ => Err(e!("unexpected getrawmempool result type").into()),
        }
    }
}

/// [`LiveTicketQuerier`] backed by a [`PassthroughCaller`] (`existslivetickets`).
pub struct PassthroughLiveTicketQuerier {
    pub caller: Arc<dyn PassthroughCaller>,
}

impl LiveTicketQuerier for PassthroughLiveTicketQuerier {
    fn exists_live_tickets(&self, ctx: &Ctx, tickets: &[Hash]) -> Result<Vec<bool>, AnyError> {
        let strs: Vec<String> = tickets.iter().map(ToString::to_string).collect();
        let arr_json = encode_string_array(&strs);
        let raw = self
            .caller
            .call_raw(ctx, "existslivetickets", &[arr_json])
            .map_err(|err| e!(err.into_rpc_error().message))?;
        let val = gojson::decode(&GoType::String, &raw)
            .map_err(|err| e!(format!("decode existslivetickets result: {err:?}")))?;
        let GoValue::String(hex_bitset) = val else {
            return Err(e!("unexpected existslivetickets result type").into());
        };
        let bytes = hex_decode(&hex_bitset)
            .map_err(|err| e!(format!("decode existslivetickets hex bitset: {err}")))?;
        let mut out = Vec::with_capacity(tickets.len());
        for i in 0..tickets.len() {
            let byte_idx = i / 8;
            let bit_idx = i % 8;
            let bit = bytes
                .get(byte_idx)
                .map(|b| (b & (1u8 << bit_idx)) != 0)
                .unwrap_or(false);
            out.push(bit);
        }
        Ok(out)
    }
}

/// Helper to check whether `addr` is a secp256k1 P2PKH address.
pub fn is_secp256k1_p2pkh(addr: &Address) -> bool {
    matches!(addr, Address::PubKeyHashEcdsaSecp256k1V0 { .. })
}

/// Extract the secp256k1 pubkey bytes if `addr` is `PubKeyEcdsaSecp256k1V0`.
pub fn secp256k1_pubkey_bytes(addr: &Address) -> Option<&[u8]> {
    match addr {
        Address::PubKeyEcdsaSecp256k1V0 {
            serialized_pub_key, ..
        } => Some(serialized_pub_key.as_slice()),
        _ => None,
    }
}

/// Return Go's `stdscript.STNonStandard.String()`.
pub fn non_standard_script_name() -> &'static str {
    stdscript::ScriptType::NonStandard.name()
}

/// Return whether `addr` implements `stdaddr.Hash160er`.
pub fn addr_hash160(addr: &Address) -> Option<[u8; 20]> {
    addr.hash160().copied()
}

/// Return whether `addr` implements `stdaddr.SerializedPubKeyer`.
pub fn addr_serialized_pubkey(addr: &Address) -> Option<&[u8]> {
    addr.serialized_pub_key()
}

/// Construct a secp256k1 P2PKH address from a 20-byte hash160 (used by
/// `getaddressesbyaccount`).
pub fn p2pkh_address_from_pubkey(pubkey: &[u8], params: &Params) -> Result<Address, RPCError> {
    let pkh = stdaddr::hash160(pubkey);
    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&pkh, params)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))
}
