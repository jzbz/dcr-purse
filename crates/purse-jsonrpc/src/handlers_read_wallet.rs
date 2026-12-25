// SPDX-License-Identifier: ISC
//! Wallet read & query JSON-RPC handlers mirroring dcrwallet's
//! `internal/rpc/jsonrpc/methods.go` (accounts, addresses, balances, UTXOs,
//! multisig info, transactions, reuse audit, and coinjoin counts).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, BTreeSet, HashSet};

use dcroxide_dcrjson::{GoType, GoValue, RPCError, codes, err_rpc_internal, gojson};
use dcroxide_rpctypes::chainsvrcmds::transaction_input;
use dcroxide_stake::addr_from_sstx_pk_scr_commitment;
use dcroxide_txscript::stdaddr::new_address_pub_key_ecdsa_secp256k1_v0_raw;
use dcroxide_txscript::stdscript::{ScriptType, determine_required_sigs, extract_addrs};
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_hdkeychain::Error as HdError;
use purse_rpctypes::results::cached::{
    account_unlocked_result, get_balance_result, get_multisig_out_info_result,
    get_transaction_result, list_received_by_account_result_slice,
    list_received_by_address_result_slice, list_since_block_result, list_unspent_result_slice,
    validate_address_result,
};
use purse_store::Hash32;
use purse_udb::addrmgr::{
    DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH, IMPORTED_ADDR_ACCOUNT, INTERNAL_BRANCH,
};
use purse_wallet::{
    AccountKind, BlockIdentifier, SCRIPT_VERSION_ASSUMED, TransactionType, verify_message,
};

use crate::errors::{
    convert_any_error, err_account_not_found, err_address_not_in_wallet, rpc_error,
};
use crate::helpers::{
    addr_hash160, addr_serialized_pubkey, bytes_to_string, confirms, decode_address,
    decode_base64_std, encode_go, encode_list_transactions, encode_string_array, hex_encode,
    is_secp256k1_p2pkh, list_tx_amount_coin, list_tx_to_go_value, loaded_wallet,
    non_standard_script_name, opt_i32, opt_i64, opt_str, opt_str_slice, p2pkh_address_from_pubkey,
    parse_hash, req_i64, req_str, req_str_slice, req_u32, secp256k1_pubkey_bytes,
};
use crate::json_wire::encode_json_string;
use crate::server::ServerInner;

// -----------------------------------------------------------------------------
// Accounts & Addresses
// -----------------------------------------------------------------------------

/// `accountaddressindex` (`methods.go:328-355`).
pub fn handle_account_address_index(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;
    let branch_raw = req_i64(fields, 1)?;

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;

    let (ext_child, int_child) = w
        .bip0044_branch_next_indexes(account)
        .map_err(|err| convert_any_error(&err))?;

    match branch_raw as u32 {
        EXTERNAL_BRANCH => Ok(encode_go(
            &GoType::Uint32,
            &GoValue::Uint(u64::from(ext_child)),
        )),
        INTERNAL_BRANCH => Ok(encode_go(
            &GoType::Uint32,
            &GoValue::Uint(u64::from(int_child)),
        )),
        _ => Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("invalid branch {branch_raw}"),
        )),
    }
}

/// `accountunlocked` (`methods.go:5733-5765`).
pub fn handle_account_unlocked(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;

    let encrypted = w
        .account_has_passphrase(account)
        .map_err(|err| convert_any_error(&err))?;
    if !encrypted {
        let val = GoValue::Struct(vec![GoValue::Bool(false), GoValue::Null]);
        return Ok(encode_go(account_unlocked_result(), &val));
    }

    let unlocked = w
        .account_unlocked(account)
        .map_err(|err| convert_any_error(&err))?;
    let val = GoValue::Struct(vec![GoValue::Bool(true), GoValue::Bool(unlocked)]);
    Ok(encode_go(account_unlocked_result(), &val))
}

/// `getaccount` (`methods.go:1867-1888`).
pub fn handle_get_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;
    let addr = decode_address(addr_str, w.chain_params())?;

    let ka = w.known_address(&addr).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_address_not_in_wallet()
        } else {
            convert_any_error(&err)
        }
    })?;
    Ok(encode_json_string(&bytes_to_string(ka.account_name())))
}

/// `getaccountaddress` (`methods.go:1896-1920`).
pub fn handle_get_account_address(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;
    let addr = w.current_address(account).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            rpc_error(err_rpc_internal().code, err.to_string())
        } else {
            convert_any_error(&err)
        }
    })?;
    Ok(encode_json_string(&addr.encode()))
}

/// `getaddressesbyaccount` (`methods.go:976-1042`).
pub fn handle_get_addresses_by_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;

    if acct_name == "imported" {
        let addrs = w
            .imported_addresses(acct_name)
            .map_err(|err| convert_any_error(&err))?;
        let strs: Vec<String> = addrs.iter().map(ToString::to_string).collect();
        return Ok(encode_string_array(&strs));
    }

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;

    let xpub = w
        .account_xpub(account)
        .map_err(|err| convert_any_error(&err))?;
    let ext_branch = xpub
        .child(EXTERNAL_BRANCH)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    let int_branch = xpub
        .child(INTERNAL_BRANCH)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    let (end_ext, end_int) = w
        .bip0044_branch_next_indexes(account)
        .map_err(|err| convert_any_error(&err))?;

    let params = w.chain_params();
    let mut addrs = Vec::with_capacity((end_ext as usize).saturating_add(end_int as usize));
    for (branch_key, n) in [(&ext_branch, end_ext), (&int_branch, end_int)] {
        for i in 0..n {
            match branch_key.child(i) {
                Ok(child) => {
                    let addr = p2pkh_address_from_pubkey(child.serialized_pub_key(), params)?;
                    addrs.push(addr.encode());
                }
                Err(HdError::InvalidChild) => continue,
                Err(err) => return Err(rpc_error(codes::WALLET, err.to_string())),
            }
        }
    }
    Ok(encode_string_array(&addrs))
}

/// `getmasterpubkey` (`methods.go:2454-2486`).
pub fn handle_get_master_pubkey(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let account = match opt_str(fields, 0) {
        Some(acct_name) => w.account_number(acct_name.as_bytes()).map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                err_account_not_found()
            } else {
                convert_any_error(&err)
            }
        })?,
        None => DEFAULT_ACCOUNT_NUM,
    };

    let xpub = w
        .account_xpub(account)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&xpub.string()))
}

/// `listaccounts` (`methods.go:2941-2971`).
/// Deterministic key ordering via `BTreeMap` (OQ8 (a), ADR-0012 Rule 3).
pub fn handle_list_accounts(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let min_conf = opt_i32(fields, 0).unwrap_or(1);

    let results = w
        .account_balances(min_conf)
        .map_err(|err| convert_any_error(&err))?;

    let mut balances: BTreeMap<String, f64> = BTreeMap::new();
    for res in results {
        let acct_name = w.account_name(res.account).map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                rpc_error(err_rpc_internal().code, err.to_string())
            } else {
                convert_any_error(&err)
            }
        })?;
        balances.insert(bytes_to_string(&acct_name), res.spendable.to_coin());
    }

    let entries: Vec<(String, GoValue)> = balances
        .into_iter()
        .map(|(k, v)| (k, GoValue::Float64(v)))
        .collect();
    Ok(encode_go(
        &GoType::Map(Box::new(GoType::String), Box::new(GoType::Float64)),
        &GoValue::Map(entries),
    ))
}

/// `validateaddress` (`methods.go:5306-5389`).
pub fn handle_validate_address(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;

    let mut is_valid = false;
    let mut address = String::new();
    let mut is_mine = false;
    let is_watch_only = false;
    let mut is_script = false;
    let mut pub_key_addr = String::new();
    let mut pub_key = String::new();
    let mut is_compressed = false;
    let mut account = String::new();
    let mut addresses: Option<Vec<GoValue>> = None;
    let mut hex_str = String::new();
    let mut script: String;
    let mut sigs_required: i32 = 0;
    let mut account_n: GoValue = GoValue::Null;
    let mut branch: GoValue = GoValue::Null;
    let mut index: GoValue = GoValue::Null;

    let addr = match decode_address(addr_str, w.chain_params()) {
        Ok(a) => a,
        Err(_) => {
            script = non_standard_script_name().to_string();
            let val = build_validate_address_val(
                is_valid,
                address,
                is_mine,
                is_watch_only,
                is_script,
                pub_key_addr,
                pub_key,
                is_compressed,
                account,
                addresses,
                hex_str,
                script,
                sigs_required,
                account_n,
                branch,
                index,
            );
            return Ok(encode_go(validate_address_result(), &val));
        }
    };

    address = addr.encode();
    is_valid = true;
    let (ver, scr) = addr.payment_script();
    let (class, _) = extract_addrs(ver, &scr, w.chain_params());
    script = class.name().to_string();
    if let Some(pk) = addr_serialized_pubkey(&addr) {
        pub_key = hex_encode(pk);
        pub_key_addr = addr.encode();
    }
    if class == ScriptType::ScriptHash {
        is_script = true;
    }
    if addr_hash160(&addr).is_some() {
        is_compressed = true;
    }

    match w.known_address(&addr) {
        Ok(ka) => {
            is_mine = true;
            account = bytes_to_string(ka.account_name());

            if let Some(pk) = ka.pub_key() {
                pub_key = hex_encode(pk);
                let pka = new_address_pub_key_ecdsa_secp256k1_v0_raw(pk, w.chain_params())
                    .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
                pub_key_addr = pka.encode();
            } else if let Some((rs_ver, rs)) = ka.redeem_script() {
                hex_str = hex_encode(rs);
                let (rs_class, rs_addrs) = extract_addrs(rs_ver, rs, w.chain_params());
                addresses = Some(
                    rs_addrs
                        .iter()
                        .map(|a| GoValue::String(a.encode()))
                        .collect(),
                );
                script = rs_class.name().to_string();
                if rs_class == ScriptType::MultiSig {
                    sigs_required = i32::from(determine_required_sigs(rs_ver, rs));
                }
            }

            if let Some((acct, br, child)) = ka.path() {
                if ka.account_kind() != AccountKind::ImportedXpub {
                    account_n = GoValue::Uint(u64::from(acct));
                }
                branch = GoValue::Uint(u64::from(br));
                index = GoValue::Uint(u64::from(child));
            }
        }
        Err(err) if err.is_kind(Kind::NotExist) => {}
        Err(err) => return Err(convert_any_error(&err)),
    }

    let val = build_validate_address_val(
        is_valid,
        address,
        is_mine,
        is_watch_only,
        is_script,
        pub_key_addr,
        pub_key,
        is_compressed,
        account,
        addresses,
        hex_str,
        script,
        sigs_required,
        account_n,
        branch,
        index,
    );
    Ok(encode_go(validate_address_result(), &val))
}

#[allow(clippy::too_many_arguments)]
fn build_validate_address_val(
    is_valid: bool,
    address: String,
    is_mine: bool,
    is_watch_only: bool,
    is_script: bool,
    pub_key_addr: String,
    pub_key: String,
    is_compressed: bool,
    account: String,
    addresses: Option<Vec<GoValue>>,
    hex_str: String,
    script: String,
    sigs_required: i32,
    account_n: GoValue,
    branch: GoValue,
    index: GoValue,
) -> GoValue {
    // Field order matches `purse_rpctypes::results::validate_address_result()`:
    // 0: IsValid, 1: Address, 2: IsMine, 3: IsWatchOnly, 4: IsScript,
    // 5: PubKeyAddr, 6: PubKey, 7: IsCompressed, 8: Account, 9: Addresses,
    // 10: Hex, 11: Script, 12: SigsRequired, 13: AccountN, 14: Branch, 15: Index
    GoValue::Struct(vec![
        GoValue::Bool(is_valid),
        GoValue::String(address),
        GoValue::Bool(is_mine),
        GoValue::Bool(is_watch_only),
        GoValue::Bool(is_script),
        GoValue::String(pub_key_addr),
        GoValue::String(pub_key),
        GoValue::Bool(is_compressed),
        GoValue::String(account),
        match addresses {
            Some(v) => GoValue::Array(v),
            None => GoValue::Null,
        },
        GoValue::String(hex_str),
        GoValue::String(script),
        GoValue::Int(i64::from(sigs_required)),
        account_n,
        branch,
        index,
    ])
}

/// `verifymessage` (`methods.go:5404-5432`).
/// Does NOT require a loaded wallet (uses `srv.active_net`).
pub fn handle_verify_message(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let addr_str = req_str(fields, 0)?;
    let sig_b64 = req_str(fields, 1)?;
    let msg = req_str(fields, 2)?;

    let addr = dcroxide_txscript::stdaddr::decode_address(addr_str, &srv.active_net)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    let sig = decode_base64_std(sig_b64).map_err(|err| rpc_error(codes::WALLET, err))?;

    if !is_secp256k1_p2pkh(&addr) {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "address must be secp256k1 pay-to-pubkey-hash",
        ));
    }

    let valid = matches!(verify_message(msg, &addr, &sig, &srv.active_net), Ok(true));
    Ok(encode_go(&GoType::Bool, &GoValue::Bool(valid)))
}

/// `auditreuse` (`methods.go:483-562`).
/// Guards `out.address == None` (ADR-0012 Rule 2 / Q3) and returns keys in
/// deterministic sorted order (`BTreeMap`, ADR-0012 Rule 3).
pub fn handle_audit_reuse(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let since = opt_i32(fields, 0).unwrap_or(0);

    let mut reuse: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_range: BTreeSet<String> = BTreeSet::new();
    let params = w.chain_params();

    w.get_transactions(None, None, |b| {
        for tx in &b.transactions {
            if matches!(
                tx.tx_type,
                TransactionType::Vote | TransactionType::Revocation
            ) {
                continue;
            }
            for out in &tx.my_outputs {
                // ADR-0012 Rule 2 (Q3): skip non-standard/nil address rather than panic.
                let Some(ref addr) = out.address else {
                    continue;
                };
                let addr_str = addr.encode();
                let op = OutPoint {
                    hash: tx.hash,
                    index: out.index,
                    tree: TX_TREE_REGULAR,
                };
                reuse
                    .entry(addr_str.clone())
                    .or_default()
                    .push(op.to_string());
                if b.header.as_ref().is_none_or(|h| (h.height as i32) >= since) {
                    in_range.insert(addr_str);
                }
            }
            if tx.tx_type != TransactionType::TicketPurchase {
                continue;
            }
            let (ticket, _) =
                MsgTx::from_bytes(&tx.transaction).map_err(|err| AnyError::new(err.to_string()))?;
            let mut i = 1usize;
            while i < ticket.tx_out.len() {
                let out = &ticket.tx_out[i];
                let addr = addr_from_sstx_pk_scr_commitment(&out.pk_script, params)
                    .map_err(|err| AnyError::new(err.to_string()))?;
                if w.have_address(&addr)? {
                    let s = addr.encode();
                    let op = OutPoint {
                        hash: tx.hash,
                        index: i as u32,
                        tree: TX_TREE_REGULAR,
                    };
                    reuse.entry(s.clone()).or_default().push(op.to_string());
                    if b.header.as_ref().is_none_or(|h| (h.height as i32) >= since) {
                        in_range.insert(s);
                    }
                }
                i += 2;
            }
        }
        Ok(false)
    })
    .map_err(|err| convert_any_error(&err))?;

    reuse.retain(|addr, ops| ops.len() > 1 && in_range.contains(addr));

    let map_entries: Vec<(String, GoValue)> = reuse
        .into_iter()
        .map(|(k, ops)| {
            (
                k,
                GoValue::Array(ops.into_iter().map(GoValue::String).collect()),
            )
        })
        .collect();
    Ok(encode_go(
        &GoType::Map(Box::new(GoType::String), Box::new(GoType::String.slice())),
        &GoValue::Map(map_entries),
    ))
}

// -----------------------------------------------------------------------------
// Balances, Received, UTXOs, LockUnspent, Multisig
// -----------------------------------------------------------------------------

/// `getbalance` (`methods.go:1047-1161`).
pub fn handle_get_balance(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let account_name = opt_str(fields, 0).unwrap_or("*");
    let min_conf = opt_i32(fields, 1).unwrap_or(1);
    if min_conf < 0 {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "minconf must be non-negative",
        ));
    }

    let (block_hash, _) = w.main_chain_tip();
    let mut acct_results: Vec<GoValue> = Vec::new();
    let mut tot_immature_cb = Amount(0);
    let mut tot_immature_sg = Amount(0);
    let mut tot_locked = Amount(0);
    let mut tot_spendable = Amount(0);
    let mut tot_unconfirmed = Amount(0);
    let mut tot_voting = Amount(0);
    let mut cum_tot = Amount(0);

    if account_name == "*" {
        let balances = w
            .account_balances(min_conf)
            .map_err(|err| convert_any_error(&err))?;
        acct_results.reserve(balances.len());
        for bal in balances {
            let name = w.account_name(bal.account).map_err(|err| {
                if err.is_kind(Kind::NotExist) {
                    rpc_error(err_rpc_internal().code, err.to_string())
                } else {
                    convert_any_error(&err)
                }
            })?;
            tot_immature_cb = Amount(tot_immature_cb.0 + bal.immature_coinbase_rewards.0);
            tot_immature_sg = Amount(tot_immature_sg.0 + bal.immature_stake_generation.0);
            tot_locked = Amount(tot_locked.0 + bal.locked_by_tickets.0);
            tot_spendable = Amount(tot_spendable.0 + bal.spendable.0);
            tot_unconfirmed = Amount(tot_unconfirmed.0 + bal.unconfirmed.0);
            tot_voting = Amount(tot_voting.0 + bal.voting_authority.0);
            cum_tot = Amount(cum_tot.0 + bal.total.0);

            acct_results.push(make_acct_balance_val(bytes_to_string(&name), &bal));
        }
    } else {
        let account = w.account_number(account_name.as_bytes()).map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                err_account_not_found()
            } else {
                convert_any_error(&err)
            }
        })?;
        let bal = w.account_balance(account, min_conf).map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                rpc_error(err_rpc_internal().code, err.to_string())
            } else {
                convert_any_error(&err)
            }
        })?;
        acct_results.push(make_acct_balance_val(account_name.to_string(), &bal));
    }

    // Field order matches `purse_rpctypes::results::get_balance_result()`:
    // 0: Balances, 1: BlockHash, 2: TotalImmatureCoinbaseRewards,
    // 3: TotalImmatureStakeGeneration, 4: TotalLockedByTickets,
    // 5: TotalSpendable, 6: CumulativeTotal, 7: TotalUnconfirmed,
    // 8: TotalVotingAuthority
    let val = GoValue::Struct(vec![
        GoValue::Array(acct_results),
        GoValue::String(block_hash.to_string()),
        GoValue::Float64(tot_immature_cb.to_coin()),
        GoValue::Float64(tot_immature_sg.to_coin()),
        GoValue::Float64(tot_locked.to_coin()),
        GoValue::Float64(tot_spendable.to_coin()),
        GoValue::Float64(cum_tot.to_coin()),
        GoValue::Float64(tot_unconfirmed.to_coin()),
        GoValue::Float64(tot_voting.to_coin()),
    ]);
    Ok(encode_go(get_balance_result(), &val))
}

fn make_acct_balance_val(name: String, bal: &purse_wallet::Balances) -> GoValue {
    // Field order matches `get_account_balance_result()`:
    // 0: AccountName, 1: ImmatureCoinbaseRewards, 2: ImmatureStakeGeneration,
    // 3: LockedByTickets, 4: Spendable, 5: Total, 6: Unconfirmed, 7: VotingAuthority
    GoValue::Struct(vec![
        GoValue::String(name),
        GoValue::Float64(bal.immature_coinbase_rewards.to_coin()),
        GoValue::Float64(bal.immature_stake_generation.to_coin()),
        GoValue::Float64(bal.locked_by_tickets.to_coin()),
        GoValue::Float64(bal.spendable.to_coin()),
        GoValue::Float64(bal.total.to_coin()),
        GoValue::Float64(bal.unconfirmed.to_coin()),
        GoValue::Float64(bal.voting_authority.to_coin()),
    ])
}

/// `getunconfirmedbalance` (`methods.go:1924-1952`).
pub fn handle_get_unconfirmed_balance(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = opt_str(fields, 0).unwrap_or("default");

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;
    let bals = w.account_balance(account, 1).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            rpc_error(err_rpc_internal().code, err.to_string())
        } else {
            convert_any_error(&err)
        }
    })?;
    let unconf = Amount(bals.total.0 - bals.spendable.0).to_coin();
    Ok(encode_go(&GoType::Float64, &GoValue::Float64(unconf)))
}

/// `getreceivedbyaccount` (`methods.go:2383-2420`).
/// Phase 5 OQ7 (a) / `QK-0197`: matches by `entry.account_number == account`
/// instead of Go's unsafe slice-index shortcut; imported xpub accounts return `0.0`.
pub fn handle_get_received_by_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let acct_name = req_str(fields, 0)?;
    let min_conf = opt_i32(fields, 1).unwrap_or(1);

    let account = w.account_number(acct_name.as_bytes()).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_account_not_found()
        } else {
            convert_any_error(&err)
        }
    })?;

    if account > IMPORTED_ADDR_ACCOUNT {
        return Ok(encode_go(&GoType::Float64, &GoValue::Float64(0.0)));
    }

    let results = w
        .total_received_for_accounts(min_conf)
        .map_err(|err| convert_any_error(&err))?;

    let total = results
        .iter()
        .find(|r| r.account_number == account)
        .map_or(0.0, |r| r.total_received.to_coin());
    Ok(encode_go(&GoType::Float64, &GoValue::Float64(total)))
}

/// `getreceivedbyaddress` (`methods.go:2424-2450`).
pub fn handle_get_received_by_address(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;
    let min_conf = opt_i32(fields, 1).unwrap_or(1);

    let addr = decode_address(addr_str, w.chain_params())?;
    let total = w.total_received_for_addr(&addr, min_conf).map_err(|err| {
        if err.is_kind(Kind::NotExist) {
            err_address_not_in_wallet()
        } else {
            convert_any_error(&err)
        }
    })?;
    Ok(encode_go(
        &GoType::Float64,
        &GoValue::Float64(total.to_coin()),
    ))
}

/// `listreceivedbyaccount` (`methods.go:3002-3028`).
pub fn handle_list_received_by_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let min_conf = opt_i32(fields, 0).unwrap_or(1);

    let results = w
        .total_received_for_accounts(min_conf)
        .map_err(|err| convert_any_error(&err))?;

    let items: Vec<GoValue> = results
        .into_iter()
        .map(|r| {
            // Field order: 0: Account, 1: Amount, 2: Confirmations
            GoValue::Struct(vec![
                GoValue::String(bytes_to_string(&r.account_name)),
                GoValue::Float64(r.total_received.to_coin()),
                GoValue::Uint(r.last_confirmation as u64),
            ])
        })
        .collect();
    Ok(encode_go(
        list_received_by_account_result_slice(),
        &GoValue::Array(items),
    ))
}

/// `listreceivedbyaddress` (`methods.go:3044-3132`).
/// Deterministic address order via `BTreeMap` (OQ8 (a), ADR-0012 Rule 3).
pub fn handle_list_received_by_address(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let min_conf = opt_i32(fields, 0).unwrap_or(1);

    #[derive(Default)]
    struct AddrData {
        amount: i64,
        confirmations: i32,
        txs: Vec<String>,
    }

    let (_, tip_height) = w.main_chain_tip();
    let mut all_addr_data: BTreeMap<String, AddrData> = BTreeMap::new();

    let sorted_addrs = w
        .sorted_active_payment_addresses()
        .map_err(|err| convert_any_error(&err))?;
    for addr in sorted_addrs {
        all_addr_data.insert(addr, AddrData::default());
    }

    let end_height = if min_conf == 0 {
        -1
    } else {
        tip_height.wrapping_sub(min_conf).wrapping_add(1)
    };

    let params = w.chain_params();
    w.store()
        .view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            w.tx_store()
                .range_transactions(&mut r, 0, end_height, |details| {
                    if details.is_empty() {
                        return Ok(false);
                    }
                    let confs = confirms(details[0].height(), tip_height);
                    for detail in details {
                        let tx_out = &detail.record.msg_tx().tx_out;
                        let hash_str = dcroxide_chainhash::Hash(detail.record.hash().0).to_string();
                        for cred in &detail.credits {
                            let Some(o) = tx_out.get(cred.index as usize) else {
                                continue;
                            };
                            let (_, addrs) = extract_addrs(o.version, &o.pk_script, params);
                            for addr in addrs {
                                let addr_str = addr.encode();
                                let entry = all_addr_data.entry(addr_str).or_default();
                                entry.amount = entry.amount.wrapping_add(cred.amount);
                                entry.confirmations = confs;
                                entry.txs.push(hash_str.clone());
                            }
                        }
                    }
                    Ok(false)
                })
        })
        .map_err(|err| convert_any_error(&err))?;

    let items: Vec<GoValue> = all_addr_data
        .into_iter()
        .map(|(address, data)| {
            let txids = if data.txs.is_empty() {
                GoValue::Null
            } else {
                GoValue::Array(data.txs.into_iter().map(GoValue::String).collect())
            };
            // Field order: 0: Account, 1: Address, 2: Amount, 3: Confirmations,
            // 4: TxIDs, 5: InvolvesWatchonly
            GoValue::Struct(vec![
                GoValue::String(String::new()),
                GoValue::String(address),
                GoValue::Float64(Amount(data.amount).to_coin()),
                GoValue::Uint(data.confirmations as u64),
                txids,
                GoValue::Bool(false),
            ])
        })
        .collect();
    Ok(encode_go(
        list_received_by_address_result_slice(),
        &GoValue::Array(items),
    ))
}

/// `listunspent` (`methods.go:3281-3324`).
/// Phase 7 OQ7 (a) / Q-B2: empty result marshals as JSON `null`, matching Go's
/// `var results []types.ListUnspentResult`.
pub fn handle_list_unspent(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let min_conf = opt_i32(fields, 0).unwrap_or(1);
    let max_conf = opt_i32(fields, 1).unwrap_or(9_999_999);

    let mut addresses: HashSet<String> = HashSet::new();
    if let Some(addr_list) = opt_str_slice(fields, 2)? {
        for as_str in addr_list {
            let a = decode_address(&as_str, w.chain_params())?;
            addresses.insert(a.encode());
        }
    }
    let account = opt_str(fields, 3).unwrap_or("");

    let results = w
        .list_unspent(min_conf, max_conf, &addresses, account.as_bytes())
        .map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                err_address_not_in_wallet()
            } else {
                convert_any_error(&err)
            }
        })?;

    if results.is_empty() {
        return Ok("null".to_string());
    }

    let items: Vec<GoValue> = results
        .into_iter()
        .map(|u| {
            // Field order matches `purse_rpctypes::results::list_unspent_result()`:
            // 0: TxID, 1: Vout, 2: Tree, 3: TxType, 4: Address, 5: Account,
            // 6: ScriptPubKey, 7: RedeemScript, 8: Amount, 9: Confirmations, 10: Spendable
            GoValue::Struct(vec![
                GoValue::String(u.txid.to_string()),
                GoValue::Uint(u64::from(u.vout)),
                GoValue::Int(i64::from(u.tree)),
                GoValue::Int(i64::from(u.tx_type as i32)),
                GoValue::String(u.address),
                GoValue::String(bytes_to_string(&u.account)),
                GoValue::String(hex_encode(&u.script_pub_key)),
                GoValue::String(hex_encode(&u.redeem_script)),
                GoValue::Float64(u.amount.to_coin()),
                GoValue::Int(u.confirmations),
                GoValue::Bool(u.spendable),
            ])
        })
        .collect();
    Ok(encode_go(
        list_unspent_result_slice(),
        &GoValue::Array(items),
    ))
}

/// `listlockunspent` (`methods.go:2975-2987`).
pub fn handle_list_lock_unspent(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let account = opt_str(fields, 0).unwrap_or("");

    let locked = w
        .locked_outpoints(account)
        .map_err(|err| convert_any_error(&err))?;

    let items: Vec<GoValue> = locked
        .into_iter()
        .map(|op| {
            // TransactionInput: 0: Amount, 1: Txid, 2: Vout, 3: Tree
            GoValue::Struct(vec![
                GoValue::Float64(op.amount.to_coin()),
                GoValue::String(op.txid.to_string()),
                GoValue::Uint(u64::from(op.vout)),
                GoValue::Int(i64::from(op.tree)),
            ])
        })
        .collect();
    Ok(encode_go(
        &transaction_input().slice(),
        &GoValue::Array(items),
    ))
}

/// `getmultisigoutinfo` (`methods.go:2249-2302`).
pub fn handle_get_multisig_out_info(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let index = req_u32(fields, 1)?;
    let hash = parse_hash(hash_str)?;

    let op = OutPoint {
        hash,
        index,
        tree: TX_TREE_REGULAR,
    };
    let p2sh = w
        .fetch_p2sh_multisig_output(&op)
        .map_err(|err| convert_any_error(&err))?;

    let (_, pubkey_addrs) = extract_addrs(
        SCRIPT_VERSION_ASSUMED,
        &p2sh.redeem_script,
        w.chain_params(),
    );
    let pubkeys: Vec<GoValue> = pubkey_addrs
        .iter()
        .filter_map(|pka| secp256k1_pubkey_bytes(pka).map(|b| GoValue::String(hex_encode(b))))
        .collect();

    let has_block = p2sh.containing_block.height != 0 || p2sh.containing_block.hash.0 != [0u8; 32];
    let (block_height, block_hash) = if has_block {
        (
            p2sh.containing_block.height as u32,
            p2sh.containing_block.hash.to_string(),
        )
    } else {
        (0u32, String::new())
    };

    let (spent, spent_by, spent_by_index) = match p2sh.redeemer {
        Some(r) => (true, r.tx_hash.to_string(), r.input_index),
        None => (false, String::new(), 0u32),
    };

    // Field order matches `get_multisig_out_info_result()`:
    // 0: Address, 1: RedeemScript, 2: M, 3: N, 4: Pubkeys, 5: TxHash,
    // 6: BlockHeight, 7: BlockHash, 8: Spent, 9: SpentBy, 10: SpentByIndex, 11: Amount
    let val = GoValue::Struct(vec![
        GoValue::String(p2sh.p2sh_address.encode()),
        GoValue::String(hex_encode(&p2sh.redeem_script)),
        GoValue::Uint(u64::from(p2sh.m)),
        GoValue::Uint(u64::from(p2sh.n)),
        GoValue::Array(pubkeys),
        GoValue::String(p2sh.out_point.hash.to_string()),
        GoValue::Uint(u64::from(block_height)),
        GoValue::String(block_hash),
        GoValue::Bool(spent),
        GoValue::String(spent_by),
        GoValue::Uint(u64::from(spent_by_index)),
        GoValue::Float64(p2sh.output_amount.to_coin()),
    ]);
    Ok(encode_go(get_multisig_out_info_result(), &val))
}

// -----------------------------------------------------------------------------
// Transactions & Coinjoins
// -----------------------------------------------------------------------------

/// `gettransaction` (`methods.go:2621-2710`).
/// Phase 7 OQ7 (a) / Q11: `Type` left empty `""`, `WalletConflicts` = `[]`.
pub fn handle_get_transaction(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let txid_str = req_str(fields, 0)?;
    let tx_hash = parse_hash(txid_str)?;

    let txd = w
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            w.tx_store().tx_details(&mut r, &Hash32(tx_hash.0))
        })
        .map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                rpc_error(codes::NO_TX_INFO, "no information for transaction")
            } else {
                convert_any_error(&err)
            }
        })?;

    let (_, tip_height) = w.main_chain_tip();
    let msg_tx = txd.record.msg_tx();
    let hex_tx = hex_encode(&msg_tx.serialize());

    let (block_hash, block_time, confirmations) = if txd.height() != -1 {
        (
            dcroxide_chainhash::Hash(txd.block.block.hash.0).to_string(),
            txd.block.time,
            i64::from(confirms(txd.height(), tip_height)),
        )
    } else {
        (String::new(), 0i64, 0i64)
    };

    let debit_total: i64 = txd.debits.iter().map(|d| d.amount).sum();
    let credit_total: i64 = txd.credits.iter().map(|c| c.amount).sum();
    let neg_fee_f64 = if txd.debits.len() == msg_tx.tx_in.len() {
        let output_total: i64 = msg_tx.tx_out.iter().map(|o| o.value).sum();
        let fee = debit_total - output_total;
        Amount(-fee).to_coin()
    } else {
        0.0
    };
    let net_amount = Amount(credit_total - debit_total).to_coin();

    let details_list = w
        .list_transaction_details(&tx_hash)
        .map_err(|err| convert_any_error(&err))?;
    let details_vals: Vec<GoValue> = details_list
        .into_iter()
        .map(|d| {
            let amt_coin = list_tx_amount_coin(&d);
            let fee_val = match d.fee {
                Some(f) => GoValue::Float64(f.to_coin()),
                None => GoValue::Null,
            };
            // GetTransactionDetailsResult:
            // 0: Account, 1: Address, 2: Amount, 3: Category,
            // 4: InvolvesWatchOnly, 5: Fee, 6: Vout
            GoValue::Struct(vec![
                GoValue::String(bytes_to_string(&d.account)),
                GoValue::String(d.address),
                GoValue::Float64(amt_coin),
                GoValue::String(d.category),
                GoValue::Bool(false),
                fee_val,
                GoValue::Uint(u64::from(d.vout)),
            ])
        })
        .collect();

    // GetTransactionResult:
    // 0: Amount, 1: Fee, 2: Confirmations, 3: BlockHash, 4: BlockIndex,
    // 5: BlockTime, 6: TxID, 7: WalletConflicts, 8: Time, 9: TimeReceived,
    // 10: Details, 11: Hex, 12: Type, 13: TicketStatus
    let received = txd.record.received();
    let val = GoValue::Struct(vec![
        GoValue::Float64(net_amount),
        GoValue::Float64(neg_fee_f64),
        GoValue::Int(confirmations),
        GoValue::String(block_hash),
        GoValue::Int(0),
        GoValue::Int(block_time),
        GoValue::String(txid_str.to_string()),
        GoValue::Array(Vec::new()),
        GoValue::Int(received),
        GoValue::Int(received),
        GoValue::Array(details_vals),
        GoValue::String(hex_tx),
        GoValue::String(String::new()),
        GoValue::String(String::new()),
    ]);
    Ok(encode_go(get_transaction_result(), &val))
}

/// `listtransactions` (`methods.go:3193-3223`).
pub fn handle_list_transactions(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    if let Some(acct) = opt_str(fields, 0)
        && acct != "*"
    {
        return Err(rpc_error(
            codes::WALLET,
            "Transactions can not be searched by account. Use \"*\" to reference all accounts.",
        ));
    }
    let count = opt_i64(fields, 1).unwrap_or(10);
    let from = opt_i64(fields, 2).unwrap_or(0);
    if count <= 0 {
        return Ok("[]".to_string());
    }
    let from_u = usize::try_from(from.max(0)).unwrap_or(usize::MAX);
    let count_u = usize::try_from(count).unwrap_or(usize::MAX);

    let txs = w
        .list_transactions(from_u, count_u)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_list_transactions(&txs))
}

/// `listalltransactions` (`methods.go:3265-3278`).
pub fn handle_list_all_transactions(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    if let Some(acct) = opt_str(fields, 0)
        && acct != "*"
    {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "listing all transactions may only be done for all accounts",
        ));
    }
    let txs = w
        .list_all_transactions()
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_list_transactions(&txs))
}

/// `listaddresstransactions` (`methods.go:3230-3259`).
pub fn handle_list_address_transactions(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_strs = req_str_slice(fields, 0)?;
    if let Some(acct) = opt_str(fields, 1)
        && acct != "*"
    {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "listing transactions for addresses may only be done for all accounts",
        ));
    }

    let mut hash160_set: HashSet<[u8; 20]> = HashSet::new();
    for s in addr_strs {
        let addr = decode_address(&s, w.chain_params())?;
        if let Some(h) = addr_hash160(&addr) {
            hash160_set.insert(h);
        }
    }

    let txs = w
        .list_address_transactions(&hash160_set)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_list_transactions(&txs))
}

/// `listsinceblock` (`methods.go:3136-3189`).
pub fn handle_list_since_block(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let block_hash_opt = opt_str(fields, 0);
    let target_conf = opt_i32(fields, 1).unwrap_or(1);
    if target_conf < 1 {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "target_confirmations must be positive",
        ));
    }

    let (tip_hash, tip_height) = w.main_chain_tip();
    let last_block = if target_conf > 0 {
        let id = BlockIdentifier::from_height((tip_height + 1) - target_conf);
        let info = w.block_info(id).map_err(|err| convert_any_error(&err))?;
        info.hash
    } else {
        tip_hash
    };

    let end = if let Some(hash_str) = block_hash_opt {
        let hash = parse_hash(hash_str)?;
        let header = w
            .block_header(&hash)
            .map_err(|err| convert_any_error(&err))?;
        header.height as i32
    } else {
        0
    };

    let tx_list = w
        .list_since_block(-1, end, tip_height)
        .map_err(|err| convert_any_error(&err))?;

    let tx_vals: Vec<GoValue> = tx_list.iter().map(list_tx_to_go_value).collect();
    // ListSinceBlockResult: 0: Transactions, 1: LastBlock
    let val = GoValue::Struct(vec![
        GoValue::Array(tx_vals),
        GoValue::String(last_block.to_string()),
    ]);
    Ok(encode_go(list_since_block_result(), &val))
}

/// `getcoinjoinsbyacct` (`methods.go:5834-5863`).
/// Deterministic key order via `BTreeMap` (OQ8 (a), ADR-0012 Rule 3).
pub fn handle_get_coinjoins_by_acct(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let sums = w.get_coinjoin_txs_sum_by_acct().map_err(|err| {
        if err.is_kind(Kind::Passphrase) {
            rpc_error(codes::WALLET_PASSPHRASE_INCORRECT, "incorrect passphrase")
        } else {
            convert_any_error(&err)
        }
    })?;

    let mut by_name: BTreeMap<String, i64> = BTreeMap::new();
    for (acct_idx, count) in sums {
        let name = w.account_name(acct_idx).map_err(|err| {
            if err.is_kind(Kind::NotExist) {
                rpc_error(err_rpc_internal().code, err.to_string())
            } else {
                convert_any_error(&err)
            }
        })?;
        by_name.insert(bytes_to_string(&name), count as i64);
    }

    let entries: Vec<(String, GoValue)> = by_name
        .into_iter()
        .map(|(k, v)| (k, GoValue::Int(v)))
        .collect();
    Ok(gojson::encode(
        &GoType::Map(Box::new(GoType::String), Box::new(GoType::Int)),
        &GoValue::Map(entries),
    ))
}
