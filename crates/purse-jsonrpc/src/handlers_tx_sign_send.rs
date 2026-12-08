// SPDX-License-Identifier: ISC
//! Transaction construction, signing, sending, multisig, treasury, sweep, and
//! Phase 9/11 deferred JSON-RPC handlers mirroring dcrwallet's
//! `internal/rpc/jsonrpc/methods.go` (Phase 7 slice P4, zero `serde`).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand as dcr_rand;
use dcroxide_dcrjson::{GoValue, RPCError, codes, err_rpc_internal, gojson};
use dcroxide_rpctypes::chainsvrresults::get_tx_out_result;
use dcroxide_stake::check_tspend;
use dcroxide_standalone::calc_tspend_expiry;
use dcroxide_txscript::sign::tspend_signature_script;
use dcroxide_txscript::stdaddr::{
    self, Address, decode_address as stdaddr_decode, new_address_pub_key_ecdsa_secp256k1_v0_raw,
    new_address_pub_key_ed25519_v0_raw, new_address_pub_key_hash_ecdsa_secp256k1_v0,
    new_address_pub_key_hash_ed25519_v0, new_address_pub_key_hash_schnorr_secp256k1_v0,
    new_address_pub_key_schnorr_secp256k1_v0_raw, new_address_script_hash_v0,
};
use dcroxide_txscript::stdscript::{
    ScriptType, determine_script_type, extract_addrs, multi_sig_script_v0,
};
use dcroxide_txscript::{
    OP_DATA_32, OP_RETURN, OP_TADD, SIG_HASH_ALL, SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_NONE,
    SIG_HASH_SINGLE, SigHashType,
};
use dcroxide_wire::{
    Cursor, DEFAULT_PK_SCRIPT_VERSION, MAX_PREV_OUT_INDEX, MAX_TX_IN_SEQUENCE_NUM, MsgTx,
    NULL_BLOCK_HEIGHT, NULL_BLOCK_INDEX, NULL_VALUE_IN, OutPoint, TX_TREE_REGULAR, TX_TREE_STAKE,
    TxIn, TxOut,
};
use purse_ctx::Ctx;
use purse_dcrutil::{Amount, MAX_AMOUNT, SignatureType, Wif, new_amount};
use purse_errors::{AnyError, Kind};
use purse_rpctypes::methods::create_unsigned_ticket_result;
use purse_rpctypes::results::{
    create_multisig_result, create_signature_result, fund_raw_transaction_result,
    redeem_multisig_out_result, redeem_multisig_outs_result, send_to_multisig_result,
    sign_raw_transaction_result, sign_raw_transactions_result, sweep_account_result,
};
use purse_txauthor::{ChangeSource, InputDetail, new_unsigned_transaction};
use purse_txrules::txsizes::{P2PKH_OUTPUT_SIZE, REDEEM_P2PKH_INPUT_SIZE, TSPEND_INPUT_SIZE};
use purse_txrules::{
    estimate_serialize_size, fee_for_serialize_size, is_dust_output, tx_pays_high_fees,
};
use purse_udb::addrmgr::{DEFAULT_ACCOUNT_NUM, IMPORTED_ADDR_ACCOUNT_NAME};
use purse_wallet::{
    GapPolicy, OutputSelectionAlgorithm, PrevScripts, ProcessRandom, PurchaseTicketsRequest,
    SCRIPT_VERSION_ASSUMED, VspClientConfig, VspPolicy, Wallet, outpoint_key,
};
use zeroize::Zeroizing;

use crate::errors::{
    PassthroughError, convert_any_error, err_account_not_found, err_need_positive_amount,
    err_no_network, err_not_imported_account, err_wallet_unlock_needed, rpc_error,
};
use crate::helpers::{
    decode_address, decode_hex_str, decode_stake_address, deserialize_tx_hex, encode_base64_std,
    encode_go, hex_decode, hex_encode, is_nil_or_empty, loaded_wallet, make_outputs,
    make_script_change_source, opt_bool, opt_f64, opt_i32, opt_i64, opt_str, opt_str_slice,
    opt_struct, opt_struct_slice, opt_u32, parse_outpoint, req_f64, req_i8, req_i64, req_map_f64,
    req_str, req_str_slice, req_struct_slice, req_u32, serialize_tx_hex, wallet_pub_keys,
};
use crate::json_wire::encode_json_string;
use crate::server::{BackendKind, ServerInner};

/// Treasury transaction wire version (`wire.TxVersionTreasury = 3`).
const TX_VERSION_TREASURY: u16 = 3;

/// `addmultisigaddress` (`methods.go:430-457`; Phase 7 OQ7 (a)).
///
/// Reproduces Go's observable quirk where `*stdaddr.AddressScriptHashV0` is
/// returned directly (without `.String()`), causing `encoding/json` to emit
/// `{}` instead of the P2SH address string.
pub(crate) fn handle_add_multisig_address(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let n_required = req_i64(fields, 0)?;
    let keys = req_str_slice(fields, 1)?;
    let account = opt_str(fields, 2);

    if let Some(acct) = account
        && acct != IMPORTED_ADDR_ACCOUNT_NAME
    {
        return Err(err_not_imported_account());
    }

    let w = loaded_wallet(srv)?;
    let pub_keys = wallet_pub_keys(&w, &keys)?;
    let key_refs: Vec<&[u8]> = pub_keys.iter().map(Vec::as_slice).collect();
    let script = multi_sig_script_v0(n_required, &key_refs)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    if let Err(err) = w.import_script(ctx, &script)
        && !err.is_kind(Kind::Exist)
    {
        return Err(convert_any_error(&err));
    }

    let _addr = new_address_script_hash_v0(&script, w.chain_params())
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    // Phase 7 OQ7 (a): Go returns *stdaddr.AddressScriptHashV0 directly -> "{}".
    Ok("{}".to_string())
}

/// `consolidate` (`methods.go:566-603`).
pub(crate) fn handle_consolidate(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let inputs = req_i64(fields, 0)?;
    let acct_opt = opt_str(fields, 1);
    let addr_opt = opt_str(fields, 2);

    let account = match acct_opt {
        Some(name) => account_number_or_not_found(&w, name)?,
        None => DEFAULT_ACCOUNT_NUM,
    };

    let change_addr = match addr_opt {
        Some(s) if !s.is_empty() => Some(decode_address(s, w.chain_params())?),
        _ => None,
    };

    let tx_hash = w
        .consolidate(ctx, inputs, account, change_addr.as_ref())
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&tx_hash.to_string()))
}

/// `createmultisig` (`methods.go:607-632`).
pub(crate) fn handle_create_multisig(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n_required = req_i64(fields, 0)?;
    let keys = req_str_slice(fields, 1)?;

    let pub_keys = wallet_pub_keys(&w, &keys)?;
    let key_refs: Vec<&[u8]> = pub_keys.iter().map(Vec::as_slice).collect();
    let script = multi_sig_script_v0(n_required, &key_refs)
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    let address = new_address_script_hash_v0(&script, w.chain_params())
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    let val = GoValue::Struct(vec![
        GoValue::String(address.encode()),
        GoValue::String(hex_encode(&script)),
    ]);
    Ok(encode_go(&create_multisig_result(), &val))
}

/// `createrawtransaction` (`methods.go:635-742`; Phase 7 OQ8 (a)).
///
/// Preserves caller JSON document order for recipient outputs (OQ8 (a)).
pub(crate) fn handle_create_raw_transaction(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    // CreateRawTransactionCmd: 0: Inputs, 1: Amounts, 2: LockTime, 3: Expiry
    let raw_inputs = req_struct_slice(fields, 0)?;
    let amounts = req_map_f64(fields, 1)?;
    let lock_time = opt_i64(fields, 2);
    let expiry = opt_i64(fields, 3);

    if let Some(exp) = expiry
        && exp < 0
    {
        return Err(rpc_error(codes::INVALID_PARAMETER, "Expiry out of range"));
    }
    if let Some(lt) = lock_time
        && (lt < 0 || lt > i64::from(MAX_TX_IN_SEQUENCE_NUM))
    {
        return Err(rpc_error(codes::INVALID_PARAMETER, "Locktime out of range"));
    }

    let mut mtx = MsgTx::default();
    for item in raw_inputs {
        let GoValue::Struct(ti) = item else {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                "expected TransactionInput object",
            ));
        };
        // TransactionInput: 0: Amount, 1: Txid, 2: Vout, 3: Tree
        let amount_f64 = opt_f64(ti, 0).unwrap_or(0.0);
        let txid_str = req_str(ti, 1)?;
        let vout = req_u32(ti, 2)?;
        let tree = req_i8(ti, 3)?;

        let tx_hash = Hash::from_str(txid_str)
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;

        if tree != TX_TREE_REGULAR && tree != TX_TREE_STAKE {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                "Tx tree must be regular or stake",
            ));
        }

        let amt = new_amount(amount_f64)
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
        if amt.0 < 0 {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                "Positive input amount is required",
            ));
        }

        let sequence = if lock_time.is_some_and(|lt| lt != 0) {
            MAX_TX_IN_SEQUENCE_NUM - 1
        } else {
            MAX_TX_IN_SEQUENCE_NUM
        };

        mtx.tx_in.push(TxIn {
            value_in: amt.0,
            block_height: NULL_BLOCK_HEIGHT,
            block_index: NULL_BLOCK_INDEX,
            previous_out_point: OutPoint {
                hash: tx_hash,
                index: vout,
                tree,
            },
            sequence,
            signature_script: Vec::new(),
        });
    }

    // OQ8 (a): iterate `amounts` in caller JSON document order.
    for (encoded_addr, amount_f64) in amounts {
        let addr = stdaddr_decode(&encoded_addr, &srv.active_net).map_err(|err| {
            rpc_error(
                codes::INVALID_ADDRESS_OR_KEY,
                format!("Address {}: {err}", gojson::go_quote(&encoded_addr)),
            )
        })?;

        match addr {
            Address::PubKeyHashEcdsaSecp256k1V0 { .. } | Address::ScriptHashV0 { .. } => {}
            _ => {
                return Err(rpc_error(
                    codes::INVALID_ADDRESS_OR_KEY,
                    format!("Invalid type: {}", addr.encode()),
                ));
            }
        }

        let (vers, pk_script) = addr.payment_script();
        let atomic = new_amount(amount_f64)
            .map_err(|err| rpc_error(err_rpc_internal().code, format!("New amount: {err}")))?;
        if atomic.0 <= 0 || atomic.0 > MAX_AMOUNT {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                format!("Amount outside valid range: {atomic}"),
            ));
        }

        mtx.tx_out.push(TxOut {
            value: atomic.0,
            version: vers,
            pk_script,
        });
    }

    if let Some(lt) = lock_time {
        mtx.lock_time = lt as u32;
    }
    if let Some(exp) = expiry {
        mtx.expiry = exp as u32;
    }

    Ok(encode_json_string(&serialize_tx_hex(&mtx)))
}

/// `createsignature` (`methods.go:747-796`).
pub(crate) fn handle_create_signature(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;
    let input_index = req_i64(fields, 1)?;
    let hash_type_raw = req_i64(fields, 2)?;
    let prev_pk_script_hex = req_str(fields, 3)?;
    let serialized_tx_hex = req_str(fields, 4)?;

    let serialized_tx =
        hex_decode(serialized_tx_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;
    let mut cur = Cursor::new(&serialized_tx);
    let tx = MsgTx::decode(&mut cur)
        .map_err(|err| rpc_error(codes::DESERIALIZATION, err.to_string()))?;

    if input_index < 0 {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "transaction input index cannot be negative",
        ));
    }
    if (input_index as usize) >= tx.tx_in.len() {
        return Err(rpc_error(
            codes::MISC,
            format!("transaction input {input_index} does not exist"),
        ));
    }

    let addr = decode_address(addr_str, w.chain_params())?;
    let hash_type = SigHashType(hash_type_raw as u8);
    let prev_out_script =
        hex_decode(prev_pk_script_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;

    let (sig, pubkey) = w
        .create_signature(&tx, input_index as u32, &addr, hash_type, &prev_out_script)
        .map_err(|err| convert_any_error(&err))?;

    let val = GoValue::Struct(vec![
        GoValue::String(hex_encode(&sig)),
        GoValue::String(hex_encode(&pubkey)),
    ]);
    Ok(encode_go(&create_signature_result(), &val))
}

/// `fundrawtransaction` (`methods.go:880-971`).
pub(crate) fn handle_fund_raw_transaction(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hex_string = req_str(fields, 0)?;
    let fund_account = req_str(fields, 1)?;
    let options = opt_struct(fields, 2);

    let mut change_address = String::new();
    let mut fee_rate = w.relay_fee();
    let mut confs: i32 = 1;

    if let Some(opts) = options {
        // FundRawTransactionOptions: 0: ChangeAddress, 1: FeeRate, 2: ConfTarget
        if let Some(ca) = opt_str(opts, 0) {
            change_address = ca.to_string();
        }
        if let Some(fr) = opt_f64(opts, 1) {
            fee_rate = new_amount(fr).map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
        }
        if let Some(ct) = opt_i32(opts, 2) {
            confs = ct;
            if confs < 0 {
                return Err(rpc_error(codes::WALLET, "confs must be non-negative"));
            }
        }
    }

    let raw = hex_decode(hex_string).map_err(|err| rpc_error(codes::WALLET, err))?;
    let mut cur = Cursor::new(&raw);
    let mut tx =
        MsgTx::decode(&mut cur).map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    if !tx.tx_in.is_empty() {
        return Err(rpc_error(
            codes::WALLET,
            "transaction must not already have inputs",
        ));
    }

    let account_num = w
        .account_number(fund_account.as_bytes())
        .map_err(|err| convert_any_error(&err))?;

    let mut custom_change = if !change_address.is_empty() {
        Some(make_script_change_source(
            &change_address,
            w.chain_params(),
        )?)
    } else {
        None
    };

    let atx = w
        .new_unsigned_transaction(
            &tx.tx_out,
            fee_rate,
            account_num,
            confs,
            OutputSelectionAlgorithm::Default,
            custom_change.as_mut().map(|c| c as &mut dyn ChangeSource),
            None,
            &mut ProcessRandom,
        )
        .map_err(|err| convert_any_error(&err))?;

    tx.tx_in = atx.tx.tx_in;
    if atx.change_index >= 0 {
        tx.tx_out
            .push(atx.tx.tx_out[atx.change_index as usize].clone());
    }

    let mut fee = atx.total_input.0;
    for out in &tx.tx_out {
        fee = fee.wrapping_sub(out.value);
    }

    let val = GoValue::Struct(vec![
        GoValue::String(serialize_tx_hex(&tx)),
        GoValue::Float64(Amount(fee).to_coin()),
    ]);
    Ok(encode_go(&fund_raw_transaction_result(), &val))
}

/// `redeemmultisigout` (`methods.go:4071-4162`).
pub(crate) fn handle_redeem_multisig_out(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let index = req_u32(fields, 1)?;
    let tree = req_i8(fields, 2)?;
    let address = opt_str(fields, 3);

    let res = redeem_multisig_out_inner(srv, ctx, &w, hash_str, index, tree, address)?;
    Ok(encode_go(&redeem_multisig_out_result(), &res.to_go_value()))
}

/// `redeemmultisigouts` (`methods.go:4169-4219`; Phase 7 OQ7 (a) / Q-B5 / QK-0054).
///
/// Reproduces Go's `UnspentMultisigCreditsForAddress` (`QK-0054`) and Go's
/// pre-allocated slice + `if itr > max { break }` off-by-one + zero-valued tail
/// (OQ7 (a)).
pub(crate) fn handle_redeem_multisig_outs(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let from_scr_address = req_str(fields, 0)?;
    let to_address = opt_str(fields, 1);
    let number_opt = opt_i64(fields, 2);

    let addr = decode_address(from_scr_address, w.chain_params())?;
    if !matches!(addr, Address::ScriptHashV0 { .. }) {
        return Err(rpc_error(codes::INVALID_PARAMETER, "address is not P2SH"));
    }

    let msos = w
        .unspent_multisig_credits_for_address(&addr)
        .map_err(|err| convert_any_error(&err))?;

    let max: u32 = match number_opt {
        Some(n) => n as u32,
        None => u32::MAX,
    };

    // OQ7 (a) / Q-B5: pre-allocate len(msos) with zero-valued tail entries, and
    // break only when `itr > max` (strictly greater than).
    let mut rmso_results: Vec<SignRawTxResultData> =
        vec![SignRawTxResultData::default(); msos.len()];
    let mut itr: u32 = 0;
    for (i, mso) in msos.iter().enumerate() {
        if itr > max {
            break;
        }
        let hash_str = mso.outpoint.hash.to_string();
        let res = redeem_multisig_out_inner(
            srv,
            ctx,
            &w,
            &hash_str,
            mso.outpoint.index,
            mso.outpoint.tree,
            to_address,
        )?;
        rmso_results[i] = res;
        itr = itr.wrapping_add(1);
    }

    let arr: Vec<GoValue> = rmso_results
        .iter()
        .map(SignRawTxResultData::to_go_value)
        .collect();
    let val = GoValue::Struct(vec![GoValue::Array(arr)]);
    Ok(encode_go(&redeem_multisig_outs_result(), &val))
}

/// `sendfrom` (`methods.go:4493-4532`).
pub(crate) fn handle_send_from(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let from_account = req_str(fields, 0)?;
    let to_address = req_str(fields, 1)?;
    let amount_f64 = req_f64(fields, 2)?;
    let min_conf = opt_i32(fields, 3).unwrap_or(1);
    let comment = opt_str(fields, 4);
    let comment_to = opt_str(fields, 5);

    if !is_nil_or_empty(comment) || !is_nil_or_empty(comment_to) {
        return Err(rpc_error(
            codes::UNIMPLEMENTED,
            "transaction comments are unsupported",
        ));
    }

    let account = w
        .account_number(from_account.as_bytes())
        .map_err(|err| convert_any_error(&err))?;

    if amount_f64 < 0.0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative amount"));
    }
    if min_conf < 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative minconf"));
    }

    let amt = new_amount(amount_f64)
        .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
    let pairs = vec![(to_address.to_string(), amt)];

    let tx_hash = send_pairs(srv, ctx, &w, &pairs, account, min_conf)?;
    Ok(encode_json_string(&tx_hash))
}

/// `sendmany` (`methods.go:4539-4577`; Phase 7 OQ8 (a)).
///
/// Sorts recipient outputs deterministically by address (OQ8 (a)).
pub(crate) fn handle_send_many(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let from_account = req_str(fields, 0)?;
    let raw_amounts = req_map_f64(fields, 1)?;
    let min_conf = opt_i32(fields, 2).unwrap_or(1);
    let comment = opt_str(fields, 3);

    if !is_nil_or_empty(comment) {
        return Err(rpc_error(
            codes::UNIMPLEMENTED,
            "transaction comments are unsupported",
        ));
    }

    let account = w
        .account_number(from_account.as_bytes())
        .map_err(|err| convert_any_error(&err))?;

    if min_conf < 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative minconf"));
    }

    let mut sorted: BTreeMap<String, Amount> = BTreeMap::new();
    for (k, v) in raw_amounts {
        let amt =
            new_amount(v).map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
        sorted.insert(k, amt);
    }
    let pairs: Vec<(String, Amount)> = sorted.into_iter().collect();

    let tx_hash = send_pairs(srv, ctx, &w, &pairs, account, min_conf)?;
    Ok(encode_json_string(&tx_hash))
}

/// `sendtoaddress` (`methods.go:4584-4614`).
pub(crate) fn handle_send_to_address(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let address = req_str(fields, 0)?;
    let amount_f64 = req_f64(fields, 1)?;
    let comment = opt_str(fields, 2);
    let comment_to = opt_str(fields, 3);

    if !is_nil_or_empty(comment) || !is_nil_or_empty(comment_to) {
        return Err(rpc_error(
            codes::UNIMPLEMENTED,
            "transaction comments are unsupported",
        ));
    }

    let amt = new_amount(amount_f64).map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    if amt.0 < 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative amount"));
    }

    let pairs = vec![(address.to_string(), amt)];
    let tx_hash = send_pairs(srv, ctx, &w, &pairs, DEFAULT_ACCOUNT_NUM, 1)?;
    Ok(encode_json_string(&tx_hash))
}

/// `sendtomultisig` (`methods.go:4627-4670`; 2026-12-02 owner carry-over).
///
/// Enforces the four Phase 4 owner-decided validation rules (recorded in
/// `docs/PARITY.md`):
/// - Reject negative amounts (`QK-0505` / `QK-0806`).
/// - Reject amounts exceeding `MAX_AMOUNT` (`QK-0808`).
/// - Reject `nrequired` outside `1..=16` instead of narrowing to `int8` (`QK-0807`).
/// - Reject `pubkeys.len() > 16` (`QK-0807`).
pub(crate) fn handle_send_to_multisig(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    // Note: Go ignores fields[0] (`FromAccount`) and uses DefaultAccountNum.
    let amount_f64 = req_f64(fields, 1)?;
    let pubkey_strs = req_str_slice(fields, 2)?;
    let n_required_i64 = opt_i64(fields, 3).unwrap_or(1);
    let min_conf = opt_i32(fields, 4).unwrap_or(1);

    let amount = new_amount(amount_f64)
        .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;

    // QK-0505 / QK-0806: reject negative amounts.
    if amount.0 < 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative amount"));
    }
    // QK-0808: reject amounts above network max atoms (21M DCR).
    if amount.0 > MAX_AMOUNT {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("amount {amount} exceeds maximum allowed amount"),
        ));
    }
    // QK-0807: reject nrequired outside 1..=16 (no silent int8 truncation).
    if !(1..=16).contains(&n_required_i64) {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!("nrequired {n_required_i64} must be between 1 and 16"),
        ));
    }
    // QK-0807: reject more than 16 public keys.
    if pubkey_strs.len() > 16 {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            format!(
                "number of public keys {} exceeds maximum of 16",
                pubkey_strs.len()
            ),
        ));
    }

    let pub_keys = wallet_pub_keys(&w, &pubkey_strs)?;
    let key_refs: Vec<&[u8]> = pub_keys.iter().map(Vec::as_slice).collect();

    let (created_tx, ms_addr, redeem_script) = w
        .create_multisig_tx(
            ctx,
            DEFAULT_ACCOUNT_NUM,
            amount,
            &key_refs,
            n_required_i64 as i8,
            min_conf,
        )
        .map_err(|err| convert_any_error(&err))?;

    let val = GoValue::Struct(vec![
        GoValue::String(created_tx.msg_tx.tx_hash().to_string()),
        GoValue::String(ms_addr.encode()),
        GoValue::String(hex_encode(&redeem_script)),
    ]);
    Ok(encode_go(&send_to_multisig_result(), &val))
}

/// `sendrawtransaction` (`methods.go:4674-4712`).
pub(crate) fn handle_send_raw_transaction(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hex_tx = req_str(fields, 0)?;
    let allow_high_fees = opt_bool(fields, 1).unwrap_or(false);

    let n = w.network_backend().map_err(|err| convert_any_error(&err))?;
    let msg_tx = deserialize_tx_hex(hex_tx)?;

    if !allow_high_fees {
        let high_fees =
            tx_pays_high_fees(&msg_tx).map_err(|err| convert_any_error(&AnyError::from(err)))?;
        if high_fees {
            return Err(rpc_error(codes::WALLET, "high fees"));
        }
    }

    let tx_hash = w
        .publish_transaction(ctx, &msg_tx, n.as_ref())
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&tx_hash.to_string()))
}

/// `sendtotreasury` (`methods.go:4719-4738`, `3628-3665`).
pub(crate) fn handle_send_to_treasury(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let amount_f64 = req_f64(fields, 0)?;

    let amt = new_amount(amount_f64).map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    if amt.0 <= 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative amount"));
    }

    let account = DEFAULT_ACCOUNT_NUM;
    let mut change_account = account;
    if srv.mixing_enabled {
        let mix_acct = w
            .account_number(srv.mix_account.as_bytes())
            .map_err(|err| convert_any_error(&err))?;
        if account == mix_acct {
            change_account = w
                .account_number(srv.mix_change_account.as_bytes())
                .map_err(|err| convert_any_error(&err))?;
        }
    }

    let outputs = vec![TxOut {
        value: amt.0,
        version: DEFAULT_PK_SCRIPT_VERSION,
        pk_script: vec![OP_TADD],
    }];

    match w.send_outputs_to_treasury(ctx, &outputs, account, change_account, 1) {
        Ok(hash) => Ok(encode_json_string(&hash.to_string())),
        Err(err) => {
            if err.is_kind(Kind::Locked) {
                return Err(err_wallet_unlock_needed());
            }
            if err.is_kind(Kind::InsufficientBalance) {
                return Err(rpc_error(codes::WALLET_INSUFFICIENT_FUNDS, err.to_string()));
            }
            Err(convert_any_error(&err))
        }
    }
}

/// `sendfromtreasury` (`methods.go:4742-4750`, `3670-3786`; Phase 7 OQ7 (a) & OQ8 (a)).
///
/// Sorts recipient outputs deterministically by address (OQ8 (a)) and publishes
/// directly to the network backend without recording in wallet DB (OQ7 (a)).
pub(crate) fn handle_send_from_treasury(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let key_str = req_str(fields, 0)?;
    let raw_amounts = req_map_f64(fields, 1)?;

    let public_key = decode_address(key_str, w.chain_params())?;
    let priv_key = w
        .load_private_key(&public_key)
        .map_err(|err| convert_any_error(&err))?;

    let (_, tip_height) = w.main_chain_tip();

    // OP_RETURN <32-byte payload>: [0..8] = total ValueIn (LE, filled below), [8..32] = random.
    let mut payload = [0u8; 32];
    dcr_rand::read(&mut payload[8..]);
    let mut opret_script = Vec::with_capacity(34);
    opret_script.push(OP_RETURN);
    opret_script.push(OP_DATA_32);
    opret_script.extend_from_slice(&payload);

    let mut msg_tx = MsgTx {
        version: TX_VERSION_TREASURY,
        ..MsgTx::default()
    };
    msg_tx.tx_out.push(TxOut {
        value: 0,
        version: DEFAULT_PK_SCRIPT_VERSION,
        pk_script: opret_script,
    });

    let params = w.chain_params();
    msg_tx.expiry = calc_tspend_expiry(
        i64::from(tip_height) + 1,
        params.treasury_vote_interval,
        params.treasury_vote_interval_multiplier,
    );

    // Deterministic address order (OQ8 (a)).
    let mut sorted: BTreeMap<String, f64> = BTreeMap::new();
    for (addr, amt) in raw_amounts {
        sorted.insert(addr, amt);
    }

    let mut total_payout = Amount(0);
    for (address, amount_f64) in sorted {
        let amt = new_amount(amount_f64)
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
        total_payout = Amount(total_payout.0.wrapping_add(amt.0));

        let addr = decode_stake_address(&address, params)?;
        let (vers, script) = addr.pay_from_treasury_script().ok_or_else(|| {
            rpc_error(
                codes::INVALID_ADDRESS_OR_KEY,
                format!("invalid stake address {address:?}"),
            )
        })?;

        let tx_out = TxOut {
            value: amt.0,
            version: vers,
            pk_script: script,
        };
        if is_dust_output(&tx_out, w.relay_fee()) {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                format!("Amount is dust: {} {amt}", addr.encode()),
            ));
        }
        msg_tx.tx_out.push(tx_out);
    }

    let estimated_size = estimate_serialize_size(&[TSPEND_INPUT_SIZE], &msg_tx.tx_out, 0);
    let fee = fee_for_serialize_size(w.relay_fee(), estimated_size);
    let total_value_in = fee.0.wrapping_add(total_payout.0);

    msg_tx.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash::default(),
            index: MAX_PREV_OUT_INDEX,
            tree: TX_TREE_REGULAR,
        },
        sequence: MAX_TX_IN_SEQUENCE_NUM,
        value_in: total_value_in,
        block_height: NULL_BLOCK_HEIGHT,
        block_index: NULL_BLOCK_INDEX,
        signature_script: Vec::new(),
    });

    msg_tx.tx_out[0].pk_script[2..10].copy_from_slice(&(total_value_in as u64).to_le_bytes());

    let priv_key_bytes = Zeroizing::new(priv_key.serialize());
    drop(priv_key);
    let sig_script = tspend_signature_script(&msg_tx, &priv_key_bytes[..])
        .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
    msg_tx.tx_in[0].signature_script = sig_script;

    check_tspend(&msg_tx).map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;

    // OQ7 (a): publish directly to the network backend without recording in DB.
    let n = w.network_backend().map_err(|_| err_no_network())?;
    n.publish_transactions(ctx, std::slice::from_ref(&msg_tx))
        .map_err(|err| convert_any_error(&err))?;

    Ok(encode_json_string(&msg_tx.tx_hash().to_string()))
}

/// `signmessage` (`methods.go:4868-4890`).
pub(crate) fn handle_sign_message(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let addr_str = req_str(fields, 0)?;
    let message = req_str(fields, 1)?;

    let addr = decode_address(addr_str, w.chain_params())?;
    match w.sign_message(message, &addr) {
        Ok(sig) => Ok(encode_json_string(&encode_base64_std(&sig))),
        Err(err) => {
            if err.is_kind(Kind::NotExist) {
                return Err(crate::errors::err_address_not_in_wallet());
            }
            if err.is_kind(Kind::Locked) {
                return Err(err_wallet_unlock_needed());
            }
            Err(convert_any_error(&err))
        }
    }
}

/// `signrawtransaction` (`methods.go:4896-5120`; `QK-0201` WIF redaction).
pub(crate) fn handle_sign_raw_transaction(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let raw_tx = req_str(fields, 0)?;
    let inputs_opt = opt_struct_slice(fields, 1);
    let priv_keys_opt = opt_str_slice(fields, 2)?;
    let flags = opt_str(fields, 3).unwrap_or("ALL");

    let mut raw_inputs = Vec::new();
    if let Some(items) = inputs_opt {
        for item in items {
            let GoValue::Struct(rti) = item else {
                return Err(rpc_error(
                    codes::INVALID_PARAMETER,
                    "expected RawTxInput object",
                ));
            };
            // RawTxInput: 0: Txid, 1: Vout, 2: Tree, 3: ScriptPubKey, 4: RedeemScript
            raw_inputs.push(RawTxInputData {
                txid: req_str(rti, 0)?.to_string(),
                vout: req_u32(rti, 1)?,
                tree: req_i8(rti, 2)?,
                script_pub_key: req_str(rti, 3)?.to_string(),
                redeem_script: req_str(rti, 4)?.to_string(),
            });
        }
    }

    let res = sign_raw_transaction_inner(
        srv,
        ctx,
        &w,
        raw_tx,
        &raw_inputs,
        priv_keys_opt.as_deref(),
        flags,
    )?;
    Ok(encode_go(
        &sign_raw_transaction_result(),
        &res.to_go_value(),
    ))
}

/// `signrawtransactions` (`methods.go:5123-5203`; Phase 7 OQ7 (a)).
pub(crate) fn handle_sign_raw_transactions(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let raw_txs = req_str_slice(fields, 0)?;
    let send = opt_bool(fields, 1).unwrap_or(true);

    let mut results = Vec::with_capacity(raw_txs.len());
    for etx in &raw_txs {
        let res = sign_raw_transaction_inner(srv, ctx, &w, etx, &[], None, "ALL")?;
        results.push(res);
    }

    let mut signed_txs = Vec::with_capacity(results.len());
    if send {
        let n = w.network_backend().map_err(|_| err_no_network())?;
        for res in results {
            if res.complete {
                let msg_tx = deserialize_tx_hex(&res.hex)?;
                let mut sent = false;
                let mut hash_str = String::new();
                // OQ7 (a): publish directly without recording in wallet DB;
                // errors are ignored per tx and leave sent=false, txhash="".
                if n.publish_transactions(ctx, std::slice::from_ref(&msg_tx))
                    .is_ok()
                {
                    sent = true;
                    hash_str = msg_tx.tx_hash().to_string();
                }
                signed_txs.push(GoValue::Struct(vec![
                    res.to_go_value(),
                    GoValue::Bool(sent),
                    GoValue::String(hash_str),
                ]));
            } else {
                signed_txs.push(GoValue::Struct(vec![
                    res.to_go_value(),
                    GoValue::Bool(false),
                    GoValue::Null,
                ]));
            }
        }
    } else {
        for res in results {
            signed_txs.push(GoValue::Struct(vec![
                res.to_go_value(),
                GoValue::Bool(false),
                GoValue::Null,
            ]));
        }
    }

    let val = GoValue::Struct(vec![GoValue::Array(signed_txs)]);
    Ok(encode_go(&sign_raw_transactions_result(), &val))
}

/// `spendoutputs` (`methods.go:4322-4400`; ADR-0008 / Q-B6 / Q-B7 safe guards).
pub(crate) fn handle_spend_outputs(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n = w.network_backend().map_err(|err| convert_any_error(&err))?;

    let acct_name = req_str(fields, 0)?;
    let prev_outpoints = req_str_slice(fields, 1)?;
    let raw_outputs = req_struct_slice(fields, 2)?;

    let params = w.chain_params();
    let account = w
        .account_number(acct_name.as_bytes())
        .map_err(|err| convert_any_error(&err))?;

    let mut inputs = Vec::with_capacity(prev_outpoints.len());
    for op_str in &prev_outpoints {
        let op = parse_outpoint(op_str).map_err(|err| rpc_error(codes::INVALID_PARAMETER, err))?;
        inputs.push(TxIn {
            previous_out_point: op,
            value_in: NULL_VALUE_IN,
            block_height: NULL_BLOCK_HEIGHT,
            block_index: NULL_BLOCK_INDEX,
            sequence: MAX_TX_IN_SEQUENCE_NUM,
            signature_script: Vec::new(),
        });
    }

    let mut outputs = Vec::with_capacity(raw_outputs.len());
    for item in raw_outputs {
        let GoValue::Struct(pair) = item else {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                "expected AddressAmountPair object",
            ));
        };
        // AddressAmountPair: 0: Address, 1: Amount
        let addr_str = req_str(pair, 0)?;
        let amount_f64 = req_f64(pair, 1)?;

        let addr = stdaddr_decode(addr_str, params)
            .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
        let amount = new_amount(amount_f64)
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
        let (vers, pk_script) = addr.payment_script();
        outputs.push(TxOut {
            value: amount.0,
            version: vers,
            pk_script,
        });
    }

    dcr_rand::shuffle_slice(&mut inputs);
    dcr_rand::shuffle_slice(&mut outputs);

    // Build spendOutputsInputSource (methods.go:4247-4292).
    let mut total_amt = Amount(0);
    let mut scripts = Vec::with_capacity(inputs.len());
    let mut redeem_script_sizes = Vec::with_capacity(inputs.len());
    for tx_in in &inputs {
        let prev_out = w
            .fetch_output(&tx_in.previous_out_point)
            .map_err(|err| convert_any_error(&err))?;
        total_amt = Amount(total_amt.0.wrapping_add(prev_out.value));
        let (st, addrs) = extract_addrs(prev_out.version, &prev_out.pk_script, params);
        let (addr, redeem_size) = match st {
            ScriptType::PubKeyHashEcdsaSecp256k1 if !addrs.is_empty() => {
                (&addrs[0], REDEEM_P2PKH_INPUT_SIZE)
            }
            _ => {
                // Exact Go wording (methods.go:4273).
                return Err(rpc_error(codes::WALLET, "unsupport address type"));
            }
        };
        let ka = w
            .known_address(addr)
            .map_err(|err| convert_any_error(&err))?;
        if ka.account_name() != acct_name.as_bytes() {
            return Err(rpc_error(
                codes::WALLET,
                format!(
                    "output address of {}:{} does not belong to account {}",
                    tx_in.previous_out_point.hash,
                    tx_in.previous_out_point.index,
                    gojson::go_quote(acct_name),
                ),
            ));
        }
        scripts.push(prev_out.pk_script);
        redeem_script_sizes.push(redeem_size);
    }

    let detail = InputDetail {
        amount: total_amt,
        inputs,
        scripts,
        redeem_script_sizes,
    };
    let mut input_source =
        move |_target: Amount| -> Result<InputDetail, AnyError> { Ok(detail.clone()) };

    struct AccountChangeSource<'a> {
        ctx: &'a Ctx,
        wallet: &'a Wallet,
        account: u32,
        cached: Option<(Vec<u8>, u16)>,
    }

    impl ChangeSource for AccountChangeSource<'_> {
        fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
            if let Some((ref s, v)) = self.cached {
                return Ok((s.clone(), v));
            }
            let addr = self.wallet.new_change_address(self.ctx, self.account)?;
            let (vers, script) = addr.payment_script();
            self.cached = Some((script.clone(), vers));
            Ok((script, vers))
        }

        fn script_size(&self) -> i64 {
            P2PKH_OUTPUT_SIZE
        }
    }

    let mut change_source = AccountChangeSource {
        ctx,
        wallet: &w,
        account,
        cached: None,
    };

    let mut secrets = w.secrets_source().map_err(|err| convert_any_error(&err))?;
    let max_tx_size = i64::try_from(params.max_tx_size).unwrap_or(i64::MAX);
    let mut atx = new_unsigned_transaction(
        outputs,
        w.relay_fee(),
        &mut input_source,
        &mut change_source,
        max_tx_size,
    )
    .map_err(|err| convert_any_error(&AnyError::from(err)))?;

    // ADR-0008 / Q-B7: skip change randomization when there is no change output
    // (`change_index < 0`) so we never panic where Go panics.
    if atx.change_index >= 0 {
        atx.randomize_change_position()
            .map_err(|err| convert_any_error(&AnyError::from(err)))?;
    }

    atx.add_all_input_scripts(&mut secrets)
        .map_err(|err| convert_any_error(&err))?;
    drop(secrets);

    let hash = w
        .publish_transaction(ctx, &atx.tx, n.as_ref())
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&hash.to_string()))
}

/// `sweepaccount` (`methods.go:5241-5303`).
pub(crate) fn handle_sweep_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let source_account = req_str(fields, 0)?;
    let dest_address = req_str(fields, 1)?;
    let required_confs_opt = opt_u32(fields, 2);
    let fee_per_kb_opt = opt_f64(fields, 3);

    let fee_per_kb = match fee_per_kb_opt {
        Some(f) => {
            new_amount(f).map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?
        }
        None => w.relay_fee(),
    };

    let required_confs = match required_confs_opt {
        Some(rc) => {
            let signed = rc as i32;
            if signed < 0 {
                return Err(err_need_positive_amount());
            }
            signed
        }
        None => 1,
    };

    let account = account_number_or_not_found(&w, source_account)?;
    let mut change_source = make_script_change_source(dest_address, w.chain_params())?;

    let atx = match w.new_unsigned_transaction(
        &[],
        fee_per_kb,
        account,
        required_confs,
        OutputSelectionAlgorithm::All,
        Some(&mut change_source),
        None,
        &mut ProcessRandom,
    ) {
        Ok(tx) => tx,
        Err(err) => {
            if err.is_kind(Kind::InsufficientBalance) {
                return Err(rpc_error(codes::WALLET_INSUFFICIENT_FUNDS, err.to_string()));
            }
            return Err(convert_any_error(&err));
        }
    };

    let mut total_out = Amount(0);
    for out in &atx.tx.tx_out {
        total_out = Amount(total_out.0.wrapping_add(out.value));
    }

    let val = GoValue::Struct(vec![
        GoValue::String(serialize_tx_hex(&atx.tx)),
        GoValue::Float64(atx.total_input.to_coin()),
        GoValue::Float64(total_out.to_coin()),
        GoValue::Uint(atx.estimated_signed_serialize_size as u64),
    ]);
    Ok(encode_go(&sweep_account_result(), &val))
}

// -----------------------------------------------------------------------------
// Phase 9 (Staking/VSP) & Phase 11 (CoinShuffle++ Mixing) deferred handlers
// (Phase 7 OQ9 (a): full parameter validation & pre-backend error exits)
// -----------------------------------------------------------------------------

/// `purchaseticket` (`methods.go:3356-3518`, Phase 9 Slice P5).
pub(crate) fn handle_purchase_ticket(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n = w.network_backend().map_err(|err| convert_any_error(&err))?;

    let from_account = req_str(fields, 0)?;
    let account = account_number_or_not_found(&w, from_account)?;

    let min_conf = opt_i32(fields, 1).unwrap_or(1);
    if min_conf < 0 {
        return Err(rpc_error(codes::INVALID_PARAMETER, "negative minconf"));
    }

    let num_tickets = match opt_i32(fields, 2) {
        Some(n) if n > 1 => i64::from(n),
        _ => 1,
    };
    let expiry = opt_i32(fields, 3).unwrap_or(0);
    let dont_sign_tx = opt_bool(fields, 5).unwrap_or(false);

    let mut voting_account = account;
    let mut change_account = account;
    let mut mixed_account = 0u32;
    let mut mixed_account_branch = 0u32;
    let mut mixed_split_account = 0u32;

    if srv.mixing_enabled {
        mixed_account = w
            .account_number(srv.mix_account.as_bytes())
            .map_err(|err| {
                rpc_error(
                    codes::INVALID_PARAMETER,
                    format!("Mixing enabled, but error on mixed account: {err}"),
                )
            })?;
        if srv.mix_branch != 0 && srv.mix_branch != 1 {
            return Err(rpc_error(
                codes::INVALID_PARAMETER,
                "MixedAccountBranch should be 0 or 1.",
            ));
        }
        mixed_account_branch = srv.mix_branch;
        mixed_split_account = w
            .account_number(srv.ticket_split_account.as_bytes())
            .map_err(|err| {
                rpc_error(
                    codes::INVALID_PARAMETER,
                    format!("Mixing enabled, but error on mixedSplitAccount: {err}"),
                )
            })?;
        change_account = w
            .account_number(srv.mix_change_account.as_bytes())
            .map_err(|err| {
                rpc_error(
                    codes::INVALID_PARAMETER,
                    format!("Mixing enabled, but error on changeAccount: {err}"),
                )
            })?;
        voting_account = mixed_account;
    }

    let vsp_client = if !srv.vsp_host.is_empty() {
        let client = w
            .vsp(VspClientConfig {
                url: srv.vsp_host.clone(),
                pub_key: srv.vsp_pubkey.clone(),
                policy: VspPolicy {
                    max_fee: w.vsp_max_fee(),
                    fee_acct: account,
                    change_acct: change_account,
                },
            })
            .map_err(|err| convert_any_error(&err))?;
        Some(client)
    } else {
        None
    };

    let mut req = PurchaseTicketsRequest {
        count: num_tickets,
        source_account: account,
        voting_account,
        change_account,
        min_conf,
        expiry,
        dont_sign_tx,
        mixing: srv.mixing_enabled,
        mixed_account,
        mixed_account_branch,
        mixed_split_account,
        vsp_client,
        extra_split_output: None,
    };

    let resp = w
        .purchase_tickets(ctx, &*n, &mut req)
        .map_err(|err| convert_any_error(&err))?;

    if dont_sign_tx {
        let unsigned_tickets: Vec<GoValue> = resp
            .tickets
            .iter()
            .map(|t| GoValue::String(serialize_tx_hex(t)))
            .collect();
        let split_hex = resp
            .split_tx
            .as_ref()
            .map(serialize_tx_hex)
            .unwrap_or_default();
        let val = GoValue::Struct(vec![
            GoValue::Array(unsigned_tickets),
            GoValue::String(split_hex),
        ]);
        return Ok(encode_go(&create_unsigned_ticket_result(), &val));
    }

    let hashes = GoValue::Array(
        resp.ticket_hashes
            .into_iter()
            .map(|h| GoValue::String(h.to_string()))
            .collect(),
    );
    Ok(encode_go(
        &dcroxide_dcrjson::GoType::String.slice(),
        &hashes,
    ))
}

/// `processunmanagedticket` (`methods.go:3522-3561`, Phase 9 Slice P5).
pub(crate) fn handle_process_unmanaged_ticket(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let ticket_hash = req_str(fields, 0)?;
    if ticket_hash.is_empty() {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "ticket hash must be provided",
        ));
    }
    let hash = Hash::from_str(ticket_hash)
        .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;

    if srv.vsp_host.is_empty() {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "vsphost must be set in options",
        ));
    }

    let w = loaded_wallet(srv)?;
    let vsp = w
        .lookup_vsp(&srv.vsp_host)
        .map_err(|err| convert_any_error(&err))?;
    let ticket = w
        .new_vsp_ticket(hash)
        .map_err(|err| convert_any_error(&err))?;
    vsp.process(ctx, ticket, None)
        .map_err(|err| convert_any_error(&err))?;
    Ok("null".to_string())
}

/// `mixaccount` (`methods.go:5649-5677`; Phase 11 deferred backend).
pub(crate) fn handle_mix_account(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    if !srv.mixing_enabled {
        return Err(rpc_error(codes::WALLET, "Mixing is not configured"));
    }
    let w = loaded_wallet(srv)?;
    let _mix_acct = account_number_or_not_found(&w, &srv.mix_account)?;
    let _change_acct = account_number_or_not_found(&w, &srv.mix_change_account)?;
    Err(rpc_error(
        codes::UNIMPLEMENTED,
        "CoinShuffle++ account mixing is not yet implemented (Phase 11)",
    ))
}

/// `mixoutput` (`methods.go:5613-5647`; Phase 11 deferred backend).
pub(crate) fn handle_mix_output(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    if !srv.mixing_enabled {
        return Err(rpc_error(codes::WALLET, "Mixing is not configured"));
    }
    let w = loaded_wallet(srv)?;
    let outpoint_str = req_str(fields, 0)?;
    let _outpoint = parse_outpoint(outpoint_str).map_err(|err| rpc_error(codes::WALLET, err))?;
    let _mix_acct = account_number_or_not_found(&w, &srv.mix_account)?;
    let _change_acct = account_number_or_not_found(&w, &srv.mix_change_account)?;
    Err(rpc_error(
        codes::UNIMPLEMENTED,
        "CoinShuffle++ output mixing is not yet implemented (Phase 11)",
    ))
}

// -----------------------------------------------------------------------------
// Internal shared helpers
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

fn send_pairs(
    srv: &ServerInner,
    ctx: &Ctx,
    w: &Wallet,
    pairs: &[(String, Amount)],
    account: u32,
    min_conf: i32,
) -> Result<String, RPCError> {
    let mut change_account = account;
    if srv.mixing_enabled && !srv.mix_account.is_empty() && !srv.mix_change_account.is_empty() {
        let mix_acct = w
            .account_number(srv.mix_account.as_bytes())
            .map_err(|err| convert_any_error(&err))?;
        if account == mix_acct {
            change_account = w
                .account_number(srv.mix_change_account.as_bytes())
                .map_err(|err| convert_any_error(&err))?;
        }
    }

    let outputs = make_outputs(pairs, w.chain_params())?;
    match w.send_outputs(ctx, &outputs, account, change_account, min_conf) {
        Ok(hash) => Ok(hash.to_string()),
        Err(err) => {
            if err.is_kind(Kind::Locked) {
                return Err(err_wallet_unlock_needed());
            }
            if err.is_kind(Kind::InsufficientBalance) {
                return Err(rpc_error(codes::WALLET_INSUFFICIENT_FUNDS, err.to_string()));
            }
            Err(convert_any_error(&err))
        }
    }
}

struct RawTxInputData {
    txid: String,
    vout: u32,
    tree: i8,
    script_pub_key: String,
    redeem_script: String,
}

#[derive(Clone, Default)]
struct SignRawTxErrorData {
    txid: String,
    vout: u32,
    script_sig: String,
    sequence: u32,
    error: String,
}

#[derive(Clone, Default)]
struct SignRawTxResultData {
    hex: String,
    complete: bool,
    errors: Vec<SignRawTxErrorData>,
}

impl SignRawTxResultData {
    fn to_go_value(&self) -> GoValue {
        let errs: Vec<GoValue> = self
            .errors
            .iter()
            .map(|e| {
                GoValue::Struct(vec![
                    GoValue::String(e.txid.clone()),
                    GoValue::Uint(u64::from(e.vout)),
                    GoValue::String(e.script_sig.clone()),
                    GoValue::Uint(u64::from(e.sequence)),
                    GoValue::String(e.error.clone()),
                ])
            })
            .collect();
        GoValue::Struct(vec![
            GoValue::String(self.hex.clone()),
            GoValue::Bool(self.complete),
            GoValue::Array(errs),
        ])
    }
}

fn redeem_multisig_out_inner(
    srv: &ServerInner,
    ctx: &Ctx,
    w: &Wallet,
    hash_str: &str,
    index: u32,
    tree: i8,
    address: Option<&str>,
) -> Result<SignRawTxResultData, RPCError> {
    let addr = match address {
        Some(a) => decode_address(a, w.chain_params())?,
        None => w
            .new_internal_address(ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
            .map_err(|err| convert_any_error(&err))?
            .address()
            .clone(),
    };

    let hash = Hash::from_str(hash_str)
        .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
    let op = OutPoint { hash, index, tree };

    let p2sh_output = w
        .fetch_p2sh_multisig_output(&op)
        .map_err(|err| convert_any_error(&err))?;

    let sc = determine_script_type(SCRIPT_VERSION_ASSUMED, &p2sh_output.redeem_script);
    if sc != ScriptType::MultiSig {
        return Err(rpc_error(
            codes::WALLET,
            "P2SH redeem script is not multisig",
        ));
    }

    let mut msg_tx = MsgTx::default();
    msg_tx.tx_in.push(TxIn {
        previous_out_point: op,
        value_in: p2sh_output.output_amount.0,
        block_height: NULL_BLOCK_HEIGHT,
        block_index: NULL_BLOCK_INDEX,
        sequence: MAX_TX_IN_SEQUENCE_NUM,
        signature_script: Vec::new(),
    });

    let (_, pk_script) = addr.payment_script();
    w.prepare_redeem_multisig_out_tx_output(&mut msg_tx, &p2sh_output, &pk_script)
        .map_err(|err| convert_any_error(&err))?;

    let (_, outpoint_script) = p2sh_output.p2sh_address.payment_script();
    let rtis = vec![RawTxInputData {
        txid: hash_str.to_string(),
        vout: index,
        tree,
        script_pub_key: hex_encode(&outpoint_script),
        redeem_script: String::new(),
    }];

    sign_raw_transaction_inner(
        srv,
        ctx,
        w,
        &serialize_tx_hex(&msg_tx),
        &rtis,
        Some(&[]),
        "ALL",
    )
}

fn sign_raw_transaction_inner(
    srv: &ServerInner,
    ctx: &Ctx,
    w: &Wallet,
    raw_tx_hex: &str,
    cmd_inputs: &[RawTxInputData],
    priv_keys_opt: Option<&[String]>,
    flags: &str,
) -> Result<SignRawTxResultData, RPCError> {
    let mut tx = deserialize_tx_hex(raw_tx_hex)?;
    if tx.tx_in.is_empty() {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "transaction with no inputs cannot be signed",
        ));
    }

    let hash_type = match flags {
        "ALL" | "ssgen" | "ssrtx" => SIG_HASH_ALL,
        "NONE" => SIG_HASH_NONE,
        "SINGLE" => SIG_HASH_SINGLE,
        "ALL|ANYONECANPAY" => SigHashType(SIG_HASH_ALL.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
        "NONE|ANYONECANPAY" => SigHashType(SIG_HASH_NONE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
        "SINGLE|ANYONECANPAY" => SigHashType(SIG_HASH_SINGLE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
        _ => return Err(rpc_error(codes::INVALID_PARAMETER, "invalid sighash flag")),
    };

    let params = w.chain_params();
    let has_priv_keys = priv_keys_opt.is_some_and(|ks| !ks.is_empty());

    let mut prev_scripts: PrevScripts = HashMap::new();
    let mut p2sh_scripts: HashMap<String, Vec<u8>> = HashMap::new();
    for rti in cmd_inputs {
        let input_sha = Hash::from_str(&rti.txid)
            .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?;
        let script = decode_hex_str(&rti.script_pub_key)?;

        if has_priv_keys {
            let redeem_script = decode_hex_str(&rti.redeem_script)?;
            let addr = new_address_script_hash_v0(&redeem_script, params)
                .map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
            p2sh_scripts.insert(addr.encode(), redeem_script);
        }

        let op = OutPoint {
            hash: input_sha,
            index: rti.vout,
            tree: rti.tree,
        };
        prev_scripts.insert(outpoint_key(&op), script);
    }

    // Parse supplied WIF private keys (if any).
    let mut keys: BTreeMap<String, Wif> = BTreeMap::new();
    if let Some(pks) = priv_keys_opt {
        for key_str in pks {
            let wif = Wif::decode(key_str, params.private_key_id)
                .map_err(|err| rpc_error(codes::DESERIALIZATION, err.to_string()))?;
            let pk = wif.pub_key();
            let pkh = stdaddr::hash160(pk);
            let (pk_addr, pkh_addr) = match wif.dsa() {
                SignatureType::ECDSA_SECP256K1 => (
                    new_address_pub_key_ecdsa_secp256k1_v0_raw(pk, params),
                    new_address_pub_key_hash_ecdsa_secp256k1_v0(&pkh, params),
                ),
                SignatureType::ED25519 => (
                    new_address_pub_key_ed25519_v0_raw(pk, params),
                    new_address_pub_key_hash_ed25519_v0(&pkh, params),
                ),
                SignatureType::SCHNORR_SECP256K1 => (
                    new_address_pub_key_schnorr_secp256k1_v0_raw(pk, params),
                    new_address_pub_key_hash_schnorr_secp256k1_v0(&pkh, params),
                ),
                _ => {
                    return Err(rpc_error(
                        codes::DESERIALIZATION,
                        "unsupported WIF signature algorithm",
                    ));
                }
            };
            let pk_addr = pk_addr.map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
            let pkh_addr = pkh_addr.map_err(|err| rpc_error(codes::WALLET, err.to_string()))?;
            keys.insert(pk_addr.encode(), wif.clone());
            keys.insert(pkh_addr.encode(), wif);
        }
    }

    // Fetch missing input scripts from dcrd when connected over RPC passthrough.
    if srv.wallet_source.backend_kind() == BackendKind::DcrdRpc
        && let Some(caller) = srv.wallet_source.passthrough_caller()
    {
        for (i, tx_in) in tx.tx_in.iter().enumerate() {
            if i == 0 && flags == "ssgen" {
                continue;
            }
            let op_key = outpoint_key(&tx_in.previous_out_point);
            if prev_scripts.contains_key(&op_key) {
                continue;
            }
            let raw = caller
                .call_raw(
                    ctx,
                    "gettxout",
                    &[
                        encode_json_string(&tx_in.previous_out_point.hash.to_string()),
                        tx_in.previous_out_point.index.to_string(),
                        tx_in.previous_out_point.tree.to_string(),
                        "true".to_string(),
                    ],
                )
                .map_err(PassthroughError::into_rpc_error)?;
            if raw.trim() == "null" {
                continue;
            }
            let decoded = gojson::decode(&get_tx_out_result(), &raw).map_err(|err| {
                rpc_error(err_rpc_internal().code, format!("decode gettxout: {err:?}"))
            })?;
            if let GoValue::Struct(fields) = decoded
                && let Some(GoValue::Struct(spk_fields)) = fields.get(3)
                && let Some(GoValue::String(hex_script)) = spk_fields.get(1)
            {
                let script = hex_decode(hex_script)
                    .map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;
                prev_scripts.insert(op_key, script);
            }
        }
    }

    // Sign all inputs we can; `Wallet::sign_transaction` redacts WIFs in errors
    // (QK-0201) and handles out-of-range prevout indices safely (QK-0493 / Q-B6).
    let (sign_errs, sign_res) =
        w.sign_transaction(&mut tx, hash_type, &prev_scripts, &keys, &p2sh_scripts);

    let mut errors_out = Vec::with_capacity(sign_errs.len());
    for se in sign_errs {
        let idx = se.input_index as usize;
        if let Some(input) = tx.tx_in.get(idx) {
            errors_out.push(SignRawTxErrorData {
                txid: input.previous_out_point.hash.to_string(),
                vout: input.previous_out_point.index,
                script_sig: hex_encode(&input.signature_script),
                sequence: input.sequence,
                error: se.error.to_string(),
            });
        }
    }

    let complete = errors_out.is_empty() && sign_res.is_ok();
    Ok(SignRawTxResultData {
        hex: serialize_tx_hex(&tx),
        complete,
        errors: errors_out,
    })
}
