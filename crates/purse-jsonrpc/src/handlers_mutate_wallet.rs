// SPDX-License-Identifier: ISC
//! Wallet mutation, account, key/script import, rescan, locking, and policy
//! JSON-RPC handlers mirroring dcrwallet's `internal/rpc/jsonrpc/methods.go`
//! (Phase 7 slice P4, zero `serde`).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_dcrjson::{
    GoValue, RPCError, codes, err_rpc_invalid_params, err_rpc_invalid_request, gojson,
};
use dcroxide_wire::CurrencyNet;
use purse_ctx::Ctx;
use purse_dcrutil::{Wif, new_amount};
use purse_errors::{AnyError, Kind};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT_NAME;
use purse_wallet::{GapPolicy, Wallet};

use crate::errors::{
    convert_any_error, err_account_not_found, err_no_network, err_not_imported_account,
    err_reserved_account_name, err_wallet_unlock_needed, rpc_error,
};
use crate::helpers::{
    decode_address, deserialize_tx_hex, hex_decode, loaded_wallet, opt_bool, opt_i32, opt_str,
    opt_u32, parse_hash, parse_treasury_policy, req_bool, req_f64, req_i64, req_str, req_str_slice,
    req_struct_slice, req_u32, spawn_background_rescan,
};
use crate::json_wire::encode_json_string;
use crate::server::ServerInner;

/// Expected hex string length for a 32-byte Decred hash (`chainhash.MaxHashStringSize`).
const MAX_HASH_STRING_SIZE: usize = 64;

/// Compressed secp256k1 public key byte length (`secp256k1.PubKeyBytesLenCompressed`).
const PUBKEY_BYTES_LEN_COMPRESSED: usize = 33;

/// `abandontransaction` (`methods.go:310-324`).
pub(crate) fn handle_abandon_transaction(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let hash = parse_hash(hash_str)?;
    w.abandon_transaction(&hash)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `accountsyncaddressindex` (`methods.go:362-389`).
pub(crate) fn handle_account_sync_address_index(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;
    let branch_raw = req_i64(fields, 1)?;
    let index_raw = req_i64(fields, 2)?;

    let account = account_number_or_not_found(&w, acct_name)?;
    let branch = u32::try_from(branch_raw).map_err(|_| {
        rpc_error(
            codes::INVALID_PARAMETER,
            format!("account branch {branch_raw} out of range"),
        )
    })?;
    let index = u32::try_from(index_raw).map_err(|_| {
        rpc_error(
            codes::INVALID_PARAMETER,
            format!("child index {index_raw} exceeds the maximum child index for an account"),
        )
    })?;

    if index >= HARDENED_KEY_START {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("child index {index} exceeds the maximum child index for an account"),
        ));
    }

    w.sync_last_returned_address(ctx, account, branch, index)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `addtransaction` (`methods.go:459-479`).
pub(crate) fn handle_add_transaction(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let block_hash_str = req_str(fields, 0)?;
    let tx_hex = req_str(fields, 1)?;

    let block_hash = parse_hash(block_hash_str)?;
    let tx = deserialize_tx_hex(tx_hex)?;

    w.add_transaction_in_block(ctx, &tx, Some(&block_hash))
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `createnewaccount` (`methods.go:2197-2218`).
pub(crate) fn handle_create_new_account(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;

    if acct_name == "*" {
        return Err(err_reserved_account_name());
    }

    if let Err(err) = w.next_account(ctx, acct_name.as_bytes()) {
        if err.is_kind(Kind::Locked) {
            return Err(rpc_error(
                codes::WALLET_UNLOCK_NEEDED,
                "creating new accounts requires an unlocked wallet",
            ));
        }
        return Err(convert_any_error(&err));
    }
    Ok("null".to_string())
}

/// `discoverusage` (`methods.go:824-853`).
pub(crate) fn handle_discover_usage(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n = w.network_backend().map_err(|_| err_no_network())?;

    let mut start_block = w.chain_params().genesis_hash;
    if let Some(sb_str) = opt_str(fields, 0) {
        start_block = sb_str
            .parse::<Hash>()
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, format!("startblock: {err}")))?;
    }
    let discover_accounts = opt_bool(fields, 1).unwrap_or(false);
    let gap_limit = opt_u32(fields, 2).unwrap_or_else(|| w.gap_limit());

    w.discover_active_addresses(ctx, n.as_ref(), &start_block, discover_accounts, gap_limit)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `dumpprivkey` (`methods.go:858-878`).
pub(crate) fn handle_dump_priv_key(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;
    let addr = decode_address(addr_str, w.chain_params())?;

    match w.dump_wif_private_key(&addr) {
        Ok(key) => Ok(encode_json_string(&key)),
        Err(err) => {
            if err.is_kind(Kind::Locked) {
                return Err(err_wallet_unlock_needed());
            }
            Err(convert_any_error(&err))
        }
    }
}

/// `getnewaddress` (`methods.go:2307-2346`).
pub(crate) fn handle_get_new_address(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = opt_str(fields, 0).unwrap_or("default");
    let gap_policy = match opt_str(fields, 1) {
        None | Some("") | Some("error") => GapPolicy::Error,
        Some("ignore") => GapPolicy::Ignore,
        Some("wrap") => GapPolicy::Wrap,
        Some(other) => {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                format!("unknown gap policy {}", gojson::go_quote(other)),
            ));
        }
    };

    let account = account_number_or_not_found(&w, acct_name)?;
    let addr = w
        .new_external_address(ctx, account, gap_policy)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&addr.address().encode()))
}

/// `getrawchangeaddress` (`methods.go:2353-2379`).
pub(crate) fn handle_get_raw_change_address(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = opt_str(fields, 0).unwrap_or("default");
    let account = account_number_or_not_found(&w, acct_name)?;
    let addr = w
        .new_change_address(ctx, account)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&addr.address().encode()))
}

/// `importcfiltersv2` (`methods.go:1981-2004`).
pub(crate) fn handle_import_cfilters_v2(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let start_height = req_i64(fields, 0)? as i32;
    let filters_hex = req_str_slice(fields, 1)?;

    let mut filter_data = Vec::with_capacity(filters_hex.len());
    for (i, fdhex) in filters_hex.iter().enumerate() {
        let bytes = hex_decode(fdhex).map_err(|_| {
            rpc_error(
                err_rpc_invalid_params().code,
                format!("filter {i} is not a valid hex string"),
            )
        })?;
        filter_data.push(bytes);
    }

    w.import_cfilters_v2(start_height, &filter_data)
        .map_err(|err| rpc_error(err_rpc_invalid_request().code, err.to_string()))?;
    Ok("null".to_string())
}

/// `importprivkey` (`methods.go:2008-2067`).
pub(crate) fn handle_import_priv_key(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let priv_key_str = req_str(fields, 0)?;
    let label = opt_str(fields, 1);
    let rescan = opt_bool(fields, 2).unwrap_or(true);
    let scan_from = opt_i32(fields, 3).unwrap_or(0);

    let net_backend = w.network_backend().ok();
    if rescan && net_backend.is_none() {
        return Err(err_no_network());
    }

    if let Some(lbl) = label
        && lbl != IMPORTED_ADDR_ACCOUNT_NAME
    {
        return Err(err_not_imported_account());
    }

    let wif = Wif::decode(priv_key_str, w.chain_params().private_key_id).map_err(|err| {
        rpc_error(
            codes::INVALID_ADDRESS_OR_KEY,
            format!("WIF decode failed: {err}"),
        )
    })?;

    if let Err(err) = w.import_private_key(ctx, &wif) {
        if err.is_kind(Kind::Exist) {
            return Ok("null".to_string());
        }
        if err.is_kind(Kind::Locked) {
            return Err(err_wallet_unlock_needed());
        }
        return Err(convert_any_error(&err));
    }

    if rescan && let Some(n) = net_backend {
        spawn_background_rescan(srv, w, n, scan_from);
    }

    Ok("null".to_string())
}

/// `importpubkey` (`methods.go:2073-2125`).
pub(crate) fn handle_import_pub_key(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let pub_key_hex = req_str(fields, 0)?;
    let label = opt_str(fields, 1);
    let rescan = opt_bool(fields, 2).unwrap_or(true);
    let scan_from = opt_i32(fields, 3).unwrap_or(0);

    let net_backend = w.network_backend().ok();
    if rescan && net_backend.is_none() {
        return Err(err_no_network());
    }

    if let Some(lbl) = label
        && lbl != IMPORTED_ADDR_ACCOUNT_NAME
    {
        return Err(err_not_imported_account());
    }

    let pk = hex_decode(pub_key_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;

    if let Err(err) = w.import_public_key(ctx, &pk) {
        if err.is_kind(Kind::Exist) {
            return Ok("null".to_string());
        }
        return Err(convert_any_error(&err));
    }

    if rescan && let Some(n) = net_backend {
        spawn_background_rescan(srv, w, n, scan_from);
    }

    Ok("null".to_string())
}

/// `importscript` (`methods.go:2128-2177`).
pub(crate) fn handle_import_script(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let script_hex = req_str(fields, 0)?;
    let rescan = opt_bool(fields, 1).unwrap_or(true);
    let scan_from = opt_i32(fields, 2).unwrap_or(0);

    let net_backend = w.network_backend().ok();
    if rescan && net_backend.is_none() {
        return Err(err_no_network());
    }

    let rs = hex_decode(script_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;
    if rs.is_empty() {
        return Err(rpc_error(codes::INVALID_PARAMETER, "empty script"));
    }

    if let Err(err) = w.import_script(ctx, &rs) {
        if err.is_kind(Kind::Exist) {
            return Ok("null".to_string());
        }
        return Err(convert_any_error(&err));
    }

    if rescan && let Some(n) = net_backend {
        spawn_background_rescan(srv, w, n, scan_from);
    }

    Ok("null".to_string())
}

/// `importxpub` (`methods.go:2179-2192`).
pub(crate) fn handle_import_xpub(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let name = req_str(fields, 0)?;
    let xpub_str = req_str(fields, 1)?;

    let xpub = ExtendedKey::new_key_from_string(xpub_str, w.chain_params())
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    w.import_xpub_account(ctx, name.as_bytes(), &xpub)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `lockaccount` (`methods.go:5785-5817`).
pub(crate) fn handle_lock_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;

    if acct_name == "*" {
        let accts = w.accounts().map_err(|err| convert_any_error(&err))?;
        for acct in accts.accounts {
            if acct.properties.account_encrypted && acct.properties.account_unlocked {
                w.lock_account(acct.properties.account_number)
                    .map_err(|err| convert_any_error(&err))?;
            }
        }
        return Ok("null".to_string());
    }

    let account = account_number_or_not_found(&w, acct_name)?;
    w.lock_account(account)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `lockunspent` (`methods.go:3327-3351`).
pub(crate) fn handle_lock_unspent(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let unlock = req_bool(fields, 0)?;
    let txs = req_struct_slice(fields, 1)?;

    if unlock && txs.is_empty() {
        w.reset_locked_outpoints();
    } else {
        for item in txs {
            let GoValue::Struct(tx_in) = item else {
                return Err(rpc_error(
                    codes::INVALID_PARAMETER,
                    "expected TransactionInput object",
                ));
            };
            // TransactionInput: 0: Amount, 1: Txid, 2: Vout, 3: Tree
            let txid_str = req_str(tx_in, 1)?;
            let vout = req_u32(tx_in, 2)?;
            let tx_hash = parse_hash(txid_str)?;
            if unlock {
                w.unlock_outpoint(&tx_hash, vout);
            } else {
                w.lock_outpoint(&tx_hash, vout);
            }
        }
    }

    Ok("true".to_string())
}

/// `renameaccount` (`methods.go:2222-2245`).
pub(crate) fn handle_rename_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let old_name = req_str(fields, 0)?;
    let new_name = req_str(fields, 1)?;

    if new_name == "*" {
        return Err(err_reserved_account_name());
    }

    let account = account_number_or_not_found(&w, old_name)?;
    w.rename_account(account, new_name.as_bytes())
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `rescanwallet` (`methods.go:4223-4242`).
pub(crate) fn handle_rescan_wallet(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n = w.network_backend().map_err(|_| err_no_network())?;
    let begin_height = opt_i32(fields, 0).unwrap_or(0);

    w.rescan_from_height(ctx, n.as_ref(), begin_height)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `setaccountpassphrase` (`methods.go:5715-5731`).
pub(crate) fn handle_set_account_passphrase(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;
    let passphrase = req_str(fields, 1)?;

    let account = account_number_or_not_found(&w, acct_name)?;
    w.set_account_passphrase(account, passphrase.as_bytes())
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `setdisapprovepercent` (`methods.go:3855-3870`; Phase 7 OQ7 (a) / Q-B1).
///
/// Reproduces Go's mainnet error quirk: Go returns `dcrjson.ErrInvalidRequest`
/// (a `dcrjson.Error`, not `*dcrjson.RPCError`), which `convertError` maps to
/// `ErrRPCWallet` (`-4`) with message `"-32600: Invalid request"`.
pub(crate) fn handle_set_disapprove_percent(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    if srv.active_net.net == CurrencyNet::MAIN_NET {
        return Err(rpc_error(codes::WALLET, "-32600: Invalid request"));
    }
    let percent = req_u32(fields, 0)?;
    if percent > 100 {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "percent must be from 0 to 100",
        ));
    }
    let w = loaded_wallet(srv)?;
    w.set_disapprove_percent(percent);
    Ok("null".to_string())
}

/// `settreasurypolicy` (`methods.go:3877-3931`).
pub(crate) fn handle_set_treasury_policy(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let key_hex = req_str(fields, 0)?;
    let policy_str = req_str(fields, 1)?;
    let ticket_opt = opt_str(fields, 2);

    let ticket_hash = match ticket_opt {
        Some(s) if !s.is_empty() => {
            if s.len() != MAX_HASH_STRING_SIZE {
                return Err(rpc_error(
                    codes::DECODE_HEX_STRING,
                    format!(
                        "invalid ticket hash length, expected {MAX_HASH_STRING_SIZE} got {}",
                        s.len()
                    ),
                ));
            }
            Some(parse_hash(s)?)
        }
        _ => None,
    };

    let pikey = hex_decode(key_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;
    if pikey.len() != PUBKEY_BYTES_LEN_COMPRESSED {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "treasury key must be 33 bytes",
        ));
    }

    let policy = parse_treasury_policy(policy_str)?;
    w.set_treasury_key_policy(&pikey, policy, ticket_hash.as_ref())
        .map_err(|err| convert_any_error(&err))?;

    let mut treasury_policy = BTreeMap::new();
    treasury_policy.insert(key_hex.to_string(), policy_str.to_string());
    update_vsp_vote_choices(
        &w,
        ctx,
        ticket_hash.as_ref(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &treasury_policy,
    )?;
    Ok("null".to_string())
}

/// `settspendpolicy` (`methods.go:4008-4064`).
pub(crate) fn handle_set_tspend_policy(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let policy_str = req_str(fields, 1)?;
    let ticket_opt = opt_str(fields, 2);

    if hash_str.len() != MAX_HASH_STRING_SIZE {
        return Err(rpc_error(
            codes::DECODE_HEX_STRING,
            format!(
                "invalid tspend hash length, expected {MAX_HASH_STRING_SIZE} got {}",
                hash_str.len()
            ),
        ));
    }
    let hash = parse_hash(hash_str)?;

    let ticket_hash = match ticket_opt {
        Some(s) if !s.is_empty() => {
            if s.len() != MAX_HASH_STRING_SIZE {
                return Err(rpc_error(
                    codes::DECODE_HEX_STRING,
                    format!(
                        "invalid ticket hash length, expected {MAX_HASH_STRING_SIZE} got {}",
                        s.len()
                    ),
                ));
            }
            Some(parse_hash(s)?)
        }
        _ => None,
    };

    let policy = parse_treasury_policy(policy_str)?;
    w.set_tspend_policy(&hash, policy, ticket_hash.as_ref())
        .map_err(|err| convert_any_error(&err))?;

    let mut tspend_policy = BTreeMap::new();
    tspend_policy.insert(hash_str.to_string(), policy_str.to_string());
    update_vsp_vote_choices(
        &w,
        ctx,
        ticket_hash.as_ref(),
        &BTreeMap::new(),
        &tspend_policy,
        &BTreeMap::new(),
    )?;
    Ok("null".to_string())
}

/// `settxfee` (`methods.go:4753-4773`).
pub(crate) fn handle_set_tx_fee(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let amt_f64 = req_f64(fields, 0)?;
    if amt_f64 < 0.0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative amount"));
    }
    let relay_fee =
        new_amount(amt_f64).map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
    w.set_relay_fee(relay_fee);
    Ok("true".to_string())
}

/// `setvotechoice` (`methods.go:4780-4808`).
pub(crate) fn handle_set_vote_choice(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let agenda_id = req_str(fields, 0)?;
    let choice_id = req_str(fields, 1)?;
    let ticket_hash = match opt_str(fields, 2) {
        Some(s) => {
            let h = s
                .parse::<Hash>()
                .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
            Some(h)
        }
        None => None,
    };

    let mut choices = BTreeMap::new();
    choices.insert(agenda_id.to_string(), choice_id.to_string());

    w.set_agenda_choices(ticket_hash.as_ref(), &choices)
        .map_err(|err| convert_any_error(&err))?;

    update_vsp_vote_choices(
        &w,
        ctx,
        ticket_hash.as_ref(),
        &choices,
        &BTreeMap::new(),
        &BTreeMap::new(),
    )?;
    Ok("null".to_string())
}

/// `unlockaccount` (`methods.go:5767-5783`).
pub(crate) fn handle_unlock_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;
    let passphrase = req_str(fields, 1)?;

    let account = account_number_or_not_found(&w, acct_name)?;
    w.unlock_account(account, passphrase.as_bytes())
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `walletpassphrasechange` (`methods.go:5595-5611`).
pub(crate) fn handle_wallet_passphrase_change(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let old_pass = req_str(fields, 0)?;
    let new_pass = req_str(fields, 1)?;

    if let Err(err) = w.change_private_passphrase(old_pass.as_bytes(), new_pass.as_bytes()) {
        if err.is_kind(Kind::Passphrase) {
            return Err(rpc_error(
                codes::WALLET_PASSPHRASE_INCORRECT,
                "incorrect passphrase",
            ));
        }
        return Err(convert_any_error(&err));
    }
    Ok("null".to_string())
}

/// `walletpubpassphrasechange` (`methods.go:5700-5713`; Phase 7 OQ7 (a)).
///
/// Reproduces Go's `errors.Is(errors.Passphrase, err)` argument swap: on a
/// passphrase failure the raw address-manager error text is returned with code
/// `-14` (`WALLET_PASSPHRASE_INCORRECT`) via `convert_any_error` instead of
/// `"incorrect passphrase"`.
pub(crate) fn handle_wallet_pub_passphrase_change(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let old_pass = req_str(fields, 0)?;
    let new_pass = req_str(fields, 1)?;

    w.change_public_passphrase(old_pass.as_bytes(), new_pass.as_bytes())
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

// -----------------------------------------------------------------------------
// Internal helpers
// -----------------------------------------------------------------------------

fn account_number_or_not_found(w: &Wallet, name: &str) -> Result<u32, RPCError> {
    w.account_number(name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })
}

/// Mirrors Go's `updateVSPVoteChoices` (`methods.go:4810-4864`, spec 11 §5.10):
/// pushes updated agenda, tspend, or treasury-key preferences to the
/// registered VSP client(s) for either a single ticket or all unspent
/// unexpired tickets.
fn update_vsp_vote_choices(
    w: &Arc<Wallet>,
    ctx: &Ctx,
    ticket_hash: Option<&Hash>,
    choices: &BTreeMap<String, String>,
    tspend_policy: &BTreeMap<String, String>,
    treasury_policy: &BTreeMap<String, String>,
) -> Result<(), RPCError> {
    let update_one = |th: &Hash| -> Result<(), AnyError> {
        let host = match w.vsp_host_for_ticket(th) {
            Ok(h) => h,
            Err(err) if err.is_kind(Kind::NotExist) => return Ok(()),
            Err(err) => return Err(err),
        };
        let vsp = w.lookup_vsp(&host)?;
        let ticket = w.new_vsp_ticket(*th)?;
        vsp.set_vote_choice(ctx, &ticket, choices, tspend_policy, treasury_policy)
    };

    if let Some(th) = ticket_hash {
        return update_one(th).map_err(|err| convert_any_error(&err));
    }

    let mut errs: Vec<String> = Vec::new();
    let mut locked_err: Option<AnyError> = None;
    w.for_unspent_unexpired_tickets(|hash| -> Result<(), AnyError> {
        if let Err(err) = update_one(hash) {
            if err.is_kind(Kind::Locked) && locked_err.is_none() {
                locked_err = Some(err);
            } else {
                errs.push(err.to_string());
            }
        }
        Ok(())
    })
    .map_err(|err| convert_any_error(&err))?;

    if let Some(err) = locked_err {
        return Err(convert_any_error(&err));
    }
    if !errs.is_empty() {
        return Err(rpc_error(codes::WALLET, errs.join("; ")));
    }
    Ok(())
}
