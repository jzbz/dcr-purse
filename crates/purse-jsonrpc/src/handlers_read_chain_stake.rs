// SPDX-License-Identifier: ISC
//! Chain, status, staking, and policy read/query JSON-RPC handlers mirroring
//! dcrwallet's `internal/rpc/jsonrpc/methods.go`.

#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use dcroxide_dcrjson::{GoType, GoValue, RPCError, codes, err_rpc_internal, gojson};
use dcroxide_rpctypes::chainsvrresults::{
    get_best_block_result, get_block_header_verbose_result, get_block_verbose_result,
    get_tx_out_result, info_chain_result,
};
use dcroxide_txscript::disasm_string;
use dcroxide_txscript::stdscript::{determine_required_sigs, extract_addrs};
use dcroxide_wire::{
    BATCHED_CFILTERS_V2_VERSION, CurrencyNet, MsgTx, OutPoint, TX_TREE_REGULAR, TX_TREE_STAKE,
};

/// Decred treasury transaction version (`wire.TxVersionTreasury`).
const TX_VERSION_TREASURY: u16 = 3;
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::Kind;
use purse_rpctypes::results::cached::{
    get_cfilter_v2_result, get_peer_info_result_slice, get_stake_info_result, get_tickets_result,
    get_vote_choices_result, info_result, sync_status_result, ticket_info_result_slice,
    treasury_policy_result, treasury_policy_result_slice, tspend_policy_result,
    tspend_policy_result_slice, wallet_info_result,
};
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_wallet::{
    BlockIdentifier, SCRIPT_VERSION_ASSUMED, TicketStatus, TransactionType, current_agendas,
};

use crate::errors::{convert_any_error, rpc_error};
use crate::helpers::{
    PassthroughLiveTicketQuerier, PassthroughPreciseStakeQuerier, WALLET_VERSION_INTEGER, confirms,
    create_tx_raw_result, difficulty_ratio, encode_go, hex_decode, hex_encode, loaded_wallet,
    opt_bool, opt_i32, opt_str, parse_hash, req_bool, req_i8, req_i64, req_str, req_u32,
};
use crate::json_wire::encode_json_string;
use crate::server::{BackendKind, ServerInner};

// -----------------------------------------------------------------------------
// Chain & Block queries
// -----------------------------------------------------------------------------

/// `getbestblock` (`methods.go:1165-1177`).
pub fn handle_get_best_block(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let (hash, height) = w.main_chain_tip();
    let val = GoValue::Struct(vec![
        GoValue::String(hash.to_string()),
        GoValue::Int(i64::from(height)),
    ]);
    Ok(encode_go(&get_best_block_result(), &val))
}

/// `getbestblockhash` (`methods.go:1181-1189`).
pub fn handle_get_best_block_hash(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let (hash, _) = w.main_chain_tip();
    Ok(encode_json_string(&hash.to_string()))
}

/// `getblockcount` (`methods.go:1193-1201`).
pub fn handle_get_block_count(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let (_, height) = w.main_chain_tip();
    Ok(encode_go(&GoType::Int32, &GoValue::Int(i64::from(height))))
}

/// `getblockhash` (`methods.go:1205-1219`).
pub fn handle_get_block_hash(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let height = req_i64(fields, 0)? as i32;
    let info = w
        .block_info(BlockIdentifier::from_height(height))
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_json_string(&info.hash.to_string()))
}

/// `getblockheader` (`methods.go:1222-1337`).
pub fn handle_get_block_header(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let verbose_opt = opt_bool(fields, 1);

    // Attempt RPC passthrough if connected to dcrd.
    if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let raw_params = vec![encode_json_string(hash_str), encode_opt_bool(verbose_opt)];
        return caller
            .call_raw(ctx, "getblockheader", &raw_params)
            .map_err(|err| err.into_rpc_error());
    }

    // Require a network backend when not in passthrough mode (matching Go methods.go:1230).
    let _ = w.network_backend().map_err(|err| convert_any_error(&err))?;

    let block_hash = parse_hash(hash_str)?;
    let block_header = w
        .block_header(&block_hash)
        .map_err(|err| convert_any_error(&err))?;

    if !verbose_opt.unwrap_or(false) {
        return Ok(encode_json_string(&hex_encode(&block_header.serialize())));
    }

    let (confirmations, next_hash_string) =
        main_chain_confs_and_next(&w, &block_hash, block_header.height as i32)?;
    let median_time = past_median_time(&w, &block_header)?;
    let pow_hash = compute_pow_hash(&block_header, &block_hash);

    // Field order matches `dcroxide_rpctypes::chainsvrresults::get_block_header_verbose_result()`:
    // 0: Hash, 1: PowHash, 2: Confirmations, 3: Version, 4: MerkleRoot, 5: StakeRoot,
    // 6: VoteBits, 7: FinalState, 8: Voters, 9: FreshStake, 10: Revocations, 11: PoolSize,
    // 12: Bits, 13: SBits, 14: Height, 15: Size, 16: Time, 17: MedianTime, 18: Nonce,
    // 19: ExtraData, 20: StakeVersion, 21: Difficulty, 22: ChainWork,
    // 23: PreviousHash, 24: NextHash
    let val = GoValue::Struct(vec![
        GoValue::String(block_hash.to_string()),
        GoValue::String(pow_hash.to_string()),
        GoValue::Int(confirmations),
        GoValue::Int(i64::from(block_header.version)),
        GoValue::String(block_header.merkle_root.to_string()),
        GoValue::String(block_header.stake_root.to_string()),
        GoValue::Uint(u64::from(block_header.vote_bits)),
        GoValue::String(hex_encode(&block_header.final_state)),
        GoValue::Uint(u64::from(block_header.voters)),
        GoValue::Uint(u64::from(block_header.fresh_stake)),
        GoValue::Uint(u64::from(block_header.revocations)),
        GoValue::Uint(u64::from(block_header.pool_size)),
        GoValue::String(format!("{:x}", block_header.bits)),
        GoValue::Float64(Amount(block_header.sbits).to_coin()),
        GoValue::Uint(u64::from(block_header.height)),
        GoValue::Uint(u64::from(block_header.size)),
        GoValue::Int(i64::from(block_header.timestamp)),
        GoValue::Int(median_time),
        GoValue::Uint(u64::from(block_header.nonce)),
        GoValue::String(hex_encode(&block_header.extra_data)),
        GoValue::Uint(u64::from(block_header.stake_version)),
        GoValue::Float64(difficulty_ratio(block_header.bits, w.chain_params())),
        GoValue::String(String::new()),
        GoValue::String(block_header.prev_block.to_string()),
        GoValue::String(next_hash_string),
    ]);
    Ok(encode_go(&get_block_header_verbose_result(), &val))
}

/// `getblock` (`methods.go:1340-1505`).
/// Guards `blk.transactions.is_empty()` with `-32603` (ADR-0012 Rule 2 / Q38).
pub fn handle_get_block(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_str = req_str(fields, 0)?;
    let verbose_opt = opt_bool(fields, 1);
    let verbose_tx_opt = opt_bool(fields, 2);

    // Attempt RPC passthrough if connected to dcrd.
    if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let raw_params = vec![
            encode_json_string(hash_str),
            encode_opt_bool(verbose_opt),
            encode_opt_bool(verbose_tx_opt),
        ];
        return caller
            .call_raw(ctx, "getblock", &raw_params)
            .map_err(|err| err.into_rpc_error());
    }

    let n = w.network_backend().map_err(|err| convert_any_error(&err))?;
    let block_hash = parse_hash(hash_str)?;
    let blocks = n
        .blocks(ctx, &[block_hash])
        .map_err(|err| convert_any_error(&err))?;
    let Some(blk) = blocks.first() else {
        return Err(rpc_error(
            err_rpc_internal().code,
            "Network returned 0 blocks",
        ));
    };

    if !verbose_opt.unwrap_or(false) {
        return Ok(encode_json_string(&hex_encode(&blk.serialize())));
    }

    // ADR-0012 Rule 2 (Q38): guard empty regular transaction tree before indexing [0].
    let Some(coinbase) = blk.transactions.first() else {
        return Err(rpc_error(
            err_rpc_internal().code,
            "Block contains no regular transactions",
        ));
    };
    let is_treasury_enabled = coinbase.version >= TX_VERSION_TREASURY;

    let block_header = &blk.header;
    let (confirmations, next_hash_string) =
        main_chain_confs_and_next(&w, &block_hash, block_header.height as i32)?;
    let median_time = past_median_time(&w, block_header)?;
    let pow_hash = compute_pow_hash(block_header, &block_hash);

    let (tx_val, raw_tx_val, stx_val, raw_stx_val) = if !verbose_tx_opt.unwrap_or(false) {
        let tx_names: Vec<GoValue> = blk
            .transactions
            .iter()
            .map(|tx| GoValue::String(tx.tx_hash().to_string()))
            .collect();
        let stx_names: Vec<GoValue> = blk
            .stransactions
            .iter()
            .map(|tx| GoValue::String(tx.tx_hash().to_string()))
            .collect();
        (
            GoValue::Array(tx_names),
            GoValue::Null,
            GoValue::Array(stx_names),
            GoValue::Null,
        )
    } else {
        let raw_txns: Vec<GoValue> = blk
            .transactions
            .iter()
            .enumerate()
            .map(|(i, tx)| {
                create_tx_raw_result(
                    w.chain_params(),
                    tx,
                    i as u32,
                    block_header,
                    confirmations,
                    is_treasury_enabled,
                )
            })
            .collect();
        let raw_stxns: Vec<GoValue> = blk
            .stransactions
            .iter()
            .enumerate()
            .map(|(i, tx)| {
                create_tx_raw_result(
                    w.chain_params(),
                    tx,
                    i as u32,
                    block_header,
                    confirmations,
                    is_treasury_enabled,
                )
            })
            .collect();
        (
            GoValue::Null,
            GoValue::Array(raw_txns),
            GoValue::Null,
            GoValue::Array(raw_stxns),
        )
    };

    // Field order matches `dcroxide_rpctypes::chainsvrresults::get_block_verbose_result()`:
    // 0: Hash, 1: PoWHash, 2: Confirmations, 3: Size, 4: Height, 5: Version,
    // 6: MerkleRoot, 7: StakeRoot, 8: Tx, 9: RawTx, 10: STx, 11: RawSTx,
    // 12: Time, 13: MedianTime, 14: Nonce, 15: VoteBits, 16: FinalState,
    // 17: Voters, 18: FreshStake, 19: Revocations, 20: PoolSize, 21: Bits,
    // 22: SBits, 23: ExtraData, 24: StakeVersion, 25: Difficulty,
    // 26: ChainWork, 27: PreviousHash, 28: NextHash
    let val = GoValue::Struct(vec![
        GoValue::String(hash_str.to_string()),
        GoValue::String(pow_hash.to_string()),
        GoValue::Int(confirmations),
        GoValue::Int(i64::from(block_header.size as i32)),
        GoValue::Int(i64::from(block_header.height)),
        GoValue::Int(i64::from(block_header.version)),
        GoValue::String(block_header.merkle_root.to_string()),
        GoValue::String(block_header.stake_root.to_string()),
        tx_val,
        raw_tx_val,
        stx_val,
        raw_stx_val,
        GoValue::Int(i64::from(block_header.timestamp)),
        GoValue::Int(median_time),
        GoValue::Uint(u64::from(block_header.nonce)),
        GoValue::Uint(u64::from(block_header.vote_bits)),
        GoValue::String(hex_encode(&block_header.final_state)),
        GoValue::Uint(u64::from(block_header.voters)),
        GoValue::Uint(u64::from(block_header.fresh_stake)),
        GoValue::Uint(u64::from(block_header.revocations)),
        GoValue::Uint(u64::from(block_header.pool_size)),
        GoValue::String(format!("{:x}", block_header.bits)),
        GoValue::Float64(Amount(block_header.sbits).to_coin()),
        GoValue::String(hex_encode(&block_header.extra_data)),
        GoValue::Uint(u64::from(block_header.stake_version)),
        GoValue::Float64(difficulty_ratio(block_header.bits, w.chain_params())),
        GoValue::String(String::new()),
        GoValue::String(block_header.prev_block.to_string()),
        GoValue::String(next_hash_string),
    ]);
    Ok(encode_go(&get_block_verbose_result(), &val))
}

/// `gettxout` (`methods.go:2719-2794`).
pub fn handle_get_tx_out(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let txid_str = req_str(fields, 0)?;
    let vout_idx = req_u32(fields, 1)?;
    let tree = req_i8(fields, 2)?;
    let include_mempool_opt = opt_bool(fields, 3);

    // Attempt RPC passthrough if connected to dcrd.
    if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let raw_params = vec![
            encode_json_string(txid_str),
            vout_idx.to_string(),
            tree.to_string(),
            encode_opt_bool(include_mempool_opt),
        ];
        return caller
            .call_raw(ctx, "gettxout", &raw_params)
            .map_err(|err| err.into_rpc_error());
    }

    let _ = w.network_backend().map_err(|err| convert_any_error(&err))?;

    let tx_hash = parse_hash(txid_str)?;
    if tree != TX_TREE_REGULAR && tree != TX_TREE_STAKE {
        return Err(rpc_error(
            codes::INVALID_PARAMETER,
            "Tx tree must be regular or stake",
        ));
    }

    let outpoint = OutPoint {
        hash: tx_hash,
        index: vout_idx,
        tree,
    };
    let include_mempool = include_mempool_opt.unwrap_or(true);
    let utxo = match w.unspent_output(&outpoint, include_mempool) {
        Ok(u) => u,
        Err(err) if err.is_kind(Kind::NotExist) => return Ok("null".to_string()),
        Err(err) => return Err(convert_any_error(&err)),
    };

    let (disbuf, _) = disasm_string(&utxo.pk_script);
    let (script_class, addrs) =
        extract_addrs(SCRIPT_VERSION_ASSUMED, &utxo.pk_script, &srv.active_net);
    let req_sigs = determine_required_sigs(SCRIPT_VERSION_ASSUMED, &utxo.pk_script);
    let addr_vals: Vec<GoValue> = addrs.iter().map(|a| GoValue::String(a.encode())).collect();

    let (best_hash, best_height) = w.main_chain_tip();
    let confirmations = if utxo.block.block.height != -1 {
        i64::from(confirms(utxo.block.block.height, best_height))
    } else {
        0
    };

    // ScriptPubKeyResult: 0: Asm, 1: Hex, 2: ReqSigs, 3: Type, 4: Addresses, 5: CommitAmt, 6: Version
    let spk = GoValue::Struct(vec![
        GoValue::String(disbuf),
        GoValue::String(hex_encode(&utxo.pk_script)),
        GoValue::Int(i64::from(req_sigs)),
        GoValue::String(script_class.name().to_string()),
        GoValue::Array(addr_vals),
        GoValue::Null,
        GoValue::Uint(0),
    ]);
    // GetTxOutResult: 0: BestBlock, 1: Confirmations, 2: Value, 3: ScriptPubKey, 4: Coinbase
    let val = GoValue::Struct(vec![
        GoValue::String(best_hash.to_string()),
        GoValue::Int(confirmations),
        GoValue::Float64(Amount(utxo.amount).to_coin()),
        spk,
        GoValue::Bool(utxo.from_coinbase),
    ]);
    Ok(encode_go(&get_tx_out_result(), &val))
}

/// `getcfilterv2` (`methods.go:1955-1977`, ADR-0019 FB3).
pub fn handle_get_cfilter_v2(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let hash_str = req_str(fields, 0)?;
    let block_hash = parse_hash(hash_str)?;
    let w = loaded_wallet(srv)?;

    let backend = w.network_backend().ok();
    let (key, filter) = w
        .cfilter_v2_or_fetch_opt(ctx, backend.as_deref(), &block_hash)
        .map_err(|err| convert_any_error(&err))?;

    // GetCFilterV2Result: 0: BlockHash, 1: Filter, 2: Key
    let val = GoValue::Struct(vec![
        GoValue::String(hash_str.to_string()),
        GoValue::String(hex_encode(filter.bytes())),
        GoValue::String(hex_encode(&key)),
    ]);
    Ok(encode_go(get_cfilter_v2_result(), &val))
}

// -----------------------------------------------------------------------------
// Info, Status, Fees, Peers, CFilter Validation
// -----------------------------------------------------------------------------

/// `getinfo` (`methods.go:1770-1827`).
pub fn handle_get_info(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let (tip_hash, tip_height) = w.main_chain_tip();
    let tip_header = w
        .block_header(&tip_hash)
        .map_err(|err| convert_any_error(&err))?;
    let balances = w
        .account_balances(1)
        .map_err(|err| convert_any_error(&err))?;
    let spendable_balance: i64 = balances.iter().map(|b| b.spendable.0).sum();

    let mut version_int = WALLET_VERSION_INTEGER;
    let mut protocol_version = BATCHED_CFILTERS_V2_VERSION as i32;
    let mut time_offset: i64 = 0;
    let mut connections: i32 = 0;
    let mut proxy = String::new();
    let mut relay_fee = 0.0_f64;
    let mut errors_str = String::new();

    if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let raw = caller
            .call_raw(ctx, "getinfo", &[])
            .map_err(|err| err.into_rpc_error())?;
        let decoded = gojson::decode(&info_chain_result(), &raw)
            .map_err(|err| rpc_error(err_rpc_internal().code, format!("{err:?}")))?;
        if let GoValue::Struct(cf) = decoded {
            // InfoChainResult field order:
            // 0: Version, 1: ProtocolVersion, 2: Blocks, 3: TimeOffset,
            // 4: Connections, 5: Proxy, 6: Difficulty, 7: TestNet,
            // 8: RelayFee, 9: Errors, 10: TxIndex
            if let Some(GoValue::Int(v)) = cf.first() {
                version_int = *v as i32;
            }
            if let Some(GoValue::Int(v)) = cf.get(1) {
                protocol_version = *v as i32;
            }
            if let Some(GoValue::Int(v)) = cf.get(3) {
                time_offset = *v;
            }
            if let Some(GoValue::Int(v)) = cf.get(4) {
                connections = *v as i32;
            }
            if let Some(GoValue::String(s)) = cf.get(5) {
                proxy = s.clone();
            }
            if let Some(GoValue::Float64(v)) = cf.get(8) {
                relay_fee = *v;
            }
            if let Some(GoValue::String(s)) = cf.get(9) {
                errors_str = s.clone();
            }
        }
    }

    // InfoResult:
    // 0: Version, 1: ProtocolVersion, 2: WalletVersion, 3: Balance, 4: Blocks,
    // 5: TimeOffset, 6: Connections, 7: Proxy, 8: Difficulty, 9: TestNet,
    // 10: KeypoolOldest, 11: KeypoolSize, 12: UnlockedUntil, 13: PaytxFee,
    // 14: RelayFee, 15: Errors
    let val = GoValue::Struct(vec![
        GoValue::Int(i64::from(version_int)),
        GoValue::Int(i64::from(protocol_version)),
        GoValue::Int(i64::from(WALLET_VERSION_INTEGER)),
        GoValue::Float64(Amount(spendable_balance).to_coin()),
        GoValue::Int(i64::from(tip_height)),
        GoValue::Int(time_offset),
        GoValue::Int(i64::from(connections)),
        GoValue::String(proxy),
        GoValue::Float64(difficulty_ratio(tip_header.bits, w.chain_params())),
        GoValue::Bool(w.chain_params().net == CurrencyNet::TEST_NET3),
        GoValue::Int(0),
        GoValue::Int(0),
        GoValue::Int(0),
        GoValue::Float64(w.relay_fee().to_coin()),
        GoValue::Float64(relay_fee),
        GoValue::String(errors_str),
    ]);
    Ok(encode_go(info_result(), &val))
}

/// `walletinfo` (`methods.go:5468-5541`).
pub fn handle_wallet_info(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;

    let mut connected = false;
    let mut spv_mode = false;
    match srv.wallet_source.backend_kind() {
        BackendKind::Spv => {
            spv_mode = true;
            connected = !srv.wallet_source.spv_peers().is_empty();
        }
        BackendKind::DcrdRpc => {
            if let Some(caller) = srv.wallet_source.passthrough_caller() {
                let res = caller.call_raw(ctx, "ping", &[]);
                if let Some(cancel_err) = ctx.err() {
                    return Err(rpc_error(codes::WALLET, cancel_err.to_string()));
                }
                if res.is_ok() {
                    connected = true;
                }
            }
        }
        BackendKind::None => {
            // Check whether wallet has a non-standard backend attached directly.
            if w.network_backend().is_ok() {
                return Err(rpc_error(codes::MISC, "invalid network backend"));
            }
        }
        BackendKind::Other => {
            return Err(rpc_error(codes::MISC, "invalid network backend"));
        }
    }

    let coin_type = match w.coin_type() {
        Ok(ct) => ct,
        Err(err) if err.is_kind(Kind::WatchingOnly) => 0,
        Err(_) => 0,
    };

    let unlocked = !w.locked();
    let fi = w.relay_fee();
    let vote_bits = w.vote_bits();
    let vote_version = if vote_bits.extended_bits.len() >= 4 {
        u32::from_le_bytes([
            vote_bits.extended_bits[0],
            vote_bits.extended_bits[1],
            vote_bits.extended_bits[2],
            vote_bits.extended_bits[3],
        ])
    } else {
        0
    };
    let voting = w.voting_enabled();

    let mut birth_hash = String::new();
    let mut birth_height: u32 = 0;
    if let Ok(Some(bs)) = w.birth_state()
        && !(bs.set_from_time || bs.set_from_height)
    {
        birth_hash = dcroxide_chainhash::Hash(bs.hash.0).to_string();
        birth_height = bs.height;
    }

    // WalletInfoResult:
    // 0: DaemonConnected, 1: SPV, 2: Unlocked, 3: CoinType, 4: TxFee,
    // 5: VoteBits, 6: VoteBitsExtended, 7: VoteVersion, 8: Voting,
    // 9: VSP, 10: ManualTickets, 11: BirthHash, 12: BirthHeight
    let val = GoValue::Struct(vec![
        GoValue::Bool(connected),
        GoValue::Bool(spv_mode),
        GoValue::Bool(unlocked),
        GoValue::Uint(u64::from(coin_type)),
        GoValue::Float64(fi.to_coin()),
        GoValue::Uint(u64::from(vote_bits.bits)),
        GoValue::String(hex_encode(&vote_bits.extended_bits)),
        GoValue::Uint(u64::from(vote_version)),
        GoValue::Bool(voting),
        GoValue::String(srv.vsp_host.clone()),
        GoValue::Bool(w.manual_tickets()),
        GoValue::String(birth_hash),
        GoValue::Uint(u64::from(birth_height)),
    ]);
    Ok(encode_go(wallet_info_result(), &val))
}

/// `getwalletfee` (`methods.go:2848-2855`).
pub fn handle_get_wallet_fee(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    Ok(encode_go(
        &GoType::Float64,
        &GoValue::Float64(w.relay_fee().to_coin()),
    ))
}

/// `disapprovepercent` (`methods.go:816-822`).
pub fn handle_disapprove_percent(
    srv: &ServerInner,
    _ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    Ok(encode_go(
        &GoType::Uint32,
        &GoValue::Uint(u64::from(w.disapprove_percent())),
    ))
}

/// `getpeerinfo` (`methods.go:2490-2539`).
pub fn handle_get_peer_info(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;

    match srv.wallet_source.backend_kind() {
        BackendKind::DcrdRpc => {
            if let Some(caller) = srv.wallet_source.passthrough_caller() {
                let raw = caller
                    .call_raw(ctx, "getpeerinfo", &[])
                    .map_err(|err| err.into_rpc_error())?;
                let ty = get_peer_info_result_slice();
                let decoded = gojson::decode(ty, &raw)
                    .map_err(|err| rpc_error(err_rpc_internal().code, format!("{err:?}")))?;
                return Ok(encode_go(ty, &decoded));
            }
            let _ = w.network_backend().map_err(|err| convert_any_error(&err))?;
            Ok("null".to_string())
        }
        BackendKind::Spv => {
            let mut peers = srv.wallet_source.spv_peers();
            peers.sort_by_key(|p| p.id);
            let items: Vec<GoValue> = peers
                .into_iter()
                .map(|p| {
                    // GetPeerInfoResult:
                    // 0: ID, 1: Addr, 2: AddrLocal, 3: Services,
                    // 4: Version, 5: SubVer, 6: StartingHeight, 7: BanScore
                    GoValue::Struct(vec![
                        GoValue::Int(i64::from(p.id)),
                        GoValue::String(p.addr),
                        GoValue::String(p.addr_local),
                        GoValue::String(format!("{:08}", p.services)),
                        GoValue::Uint(u64::from(p.version)),
                        GoValue::String(p.sub_ver),
                        GoValue::Int(p.starting_height),
                        GoValue::Int(i64::from(p.ban_score)),
                    ])
                })
                .collect();
            Ok(encode_go(
                get_peer_info_result_slice(),
                &GoValue::Array(items),
            ))
        }
        BackendKind::None | BackendKind::Other => {
            let _ = w.network_backend().map_err(|err| convert_any_error(&err))?;
            Ok("null".to_string())
        }
    }
}

/// `syncstatus` (`methods.go:1727-1761`).
/// Guards `total_headers_to_fetch <= 0` so `HeadersFetchProgress` is never
/// `NaN`/`Inf` (ADR-0012 Rule 2 / Q14).
pub fn handle_sync_status(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let n = w.network_backend().map_err(|err| convert_any_error(&err))?;

    let (best_hash, best_height) = w.main_chain_tip();
    let best_block = w
        .block_info(BlockIdentifier::from_hash(best_hash))
        .map_err(|err| convert_any_error(&err))?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let twenty_four_hours_ago = now_secs - 24 * 60 * 60;
    let wallet_best_block_too_old = best_block.timestamp < twenty_four_hours_ago;

    let (synced, target_height) = n.synced(ctx);

    let blocks_to_fetch = target_height - best_height;
    let headers_fetch_progress: f32 = if blocks_to_fetch <= 0 {
        1.0
    } else {
        let total_headers_to_fetch = target_height - w.initial_height();
        if total_headers_to_fetch <= 0 {
            0.0
        } else {
            let p = 1.0_f32 - (blocks_to_fetch as f32) / (total_headers_to_fetch as f32);
            if p.is_finite() { p } else { 0.0 }
        }
    };

    // SyncStatusResult: 0: Synced, 1: InitialBlockDownload, 2: HeadersFetchProgress
    let val = GoValue::Struct(vec![
        GoValue::Bool(synced),
        GoValue::Bool(wallet_best_block_too_old),
        GoValue::Float32(headers_fetch_progress),
    ]);
    Ok(encode_go(sync_status_result(), &val))
}

/// `validatepredcp0005cf` (`methods.go:5392-5400`, ADR-0019 FB3).
pub fn handle_validate_pre_dcp0005_cf(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    w.validate_pre_dcp0005_cfilters_ctx(ctx)
        .map_err(|err| convert_any_error(&err))?;
    Ok(encode_go(&GoType::Bool, &GoValue::Bool(true)))
}

// -----------------------------------------------------------------------------
// Staking, Tickets, Votes & Treasury Policies
// -----------------------------------------------------------------------------

/// `getstakeinfo` (`methods.go:2543-2591`).
pub fn handle_get_stake_info(
    srv: &ServerInner,
    ctx: &Ctx,
    _fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let sinfo = if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let querier = PassthroughPreciseStakeQuerier { caller };
        w.stake_info_precise(ctx, &querier)
    } else {
        w.stake_info()
    }
    .map_err(|err| convert_any_error(&err))?;

    let proportion_live = if sinfo.pool_size > 0 {
        f64::from(sinfo.live) / f64::from(sinfo.pool_size)
    } else {
        0.0
    };
    let proportion_missed = if sinfo.missed > 0 {
        f64::from(sinfo.missed) / f64::from(sinfo.voted + sinfo.missed)
    } else {
        0.0
    };

    // GetStakeInfoResult:
    // 0: BlockHeight, 1: Difficulty, 2: TotalSubsidy, 3: OwnMempoolTix,
    // 4: Immature, 5: Unspent, 6: Voted, 7: Revoked, 8: UnspentExpired,
    // 9: PoolSize, 10: AllMempoolTix, 11: Live, 12: ProportionLive,
    // 13: Missed, 14: ProportionMissed, 15: Expired
    let val = GoValue::Struct(vec![
        GoValue::Int(sinfo.block_height),
        GoValue::Float64(sinfo.sdiff.to_coin()),
        GoValue::Float64(sinfo.total_subsidy.to_coin()),
        GoValue::Uint(u64::from(sinfo.own_mempool_tix)),
        GoValue::Uint(u64::from(sinfo.immature)),
        GoValue::Uint(u64::from(sinfo.unspent)),
        GoValue::Uint(u64::from(sinfo.voted)),
        GoValue::Uint(u64::from(sinfo.revoked)),
        GoValue::Uint(u64::from(sinfo.unspent_expired)),
        GoValue::Uint(u64::from(sinfo.pool_size)),
        GoValue::Uint(u64::from(sinfo.all_mempool_tix)),
        GoValue::Uint(u64::from(sinfo.live)),
        GoValue::Float64(proportion_live),
        GoValue::Uint(u64::from(sinfo.missed)),
        GoValue::Float64(proportion_missed),
        GoValue::Uint(u64::from(sinfo.expired)),
    ]);
    Ok(encode_go(get_stake_info_result(), &val))
}

/// `gettickets` (`methods.go:2595-2617`).
pub fn handle_get_tickets(
    srv: &ServerInner,
    ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let include_immature = req_bool(fields, 0)?;

    let hashes = if let Some(caller) = srv.wallet_source.passthrough_caller() {
        let querier = PassthroughLiveTicketQuerier { caller };
        w.live_ticket_hashes(ctx, Some(&querier), include_immature)
    } else {
        w.live_ticket_hashes(ctx, None, include_immature)
    }
    .map_err(|err| convert_any_error(&err))?;

    let hash_vals: Vec<GoValue> = hashes
        .into_iter()
        .map(|h| GoValue::String(h.to_string()))
        .collect();
    let val = GoValue::Struct(vec![GoValue::Array(hash_vals)]);
    Ok(encode_go(get_tickets_result(), &val))
}

/// `ticketinfo` (`methods.go:4402-4482`).
/// Sorts `Choices` deterministically by `AgendaID` (OQ8 (a), ADR-0012 Rule 3).
pub fn handle_ticket_info(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let start_height = opt_i32(fields, 0).unwrap_or(0);
    let start = Some(BlockIdentifier::from_height(start_height));
    let end = Some(BlockIdentifier::from_height(-1));

    let mut results: Vec<GoValue> = Vec::new();
    w.get_tickets(start, end, |ts, hdr| {
        for t in ts {
            let status = if t.status == TicketStatus::Unmined {
                TicketStatus::Immature
            } else {
                t.status
            };
            let (msg_tx, _) = MsgTx::from_bytes(&t.ticket.transaction)
                .map_err(|err| purse_errors::AnyError::new(err.to_string()))?;
            let Some(out) = msg_tx.tx_out.first() else {
                return Err(purse_errors::AnyError::new(
                    "unable to decode ticket pkScript",
                ));
            };
            let (_, addrs) = extract_addrs(out.version, &out.pk_script, w.chain_params());
            let Some(voting_addr) = addrs.first() else {
                return Err(purse_errors::AnyError::new(
                    "unable to decode ticket pkScript",
                ));
            };

            let (block_hash, block_height) = match &hdr {
                Some(h) => (h.block_hash().to_string(), h.height as i32),
                None => (String::new(), -1i32),
            };
            let (vote, revocation) = match &t.spender {
                Some(sp) => {
                    let h = sp.hash.to_string();
                    if sp.tx_type == TransactionType::Revocation {
                        (String::new(), h)
                    } else {
                        (h, String::new())
                    }
                }
                None => (String::new(), String::new()),
            };

            let (choices_map, _) = w.agenda_choices(Some(&t.ticket.hash))?;
            // Sort deterministically by agenda ID (BTreeMap).
            let sorted_choices: BTreeMap<String, String> = choices_map.into_iter().collect();
            let choices_vals: Vec<GoValue> = sorted_choices
                .into_iter()
                .map(|(agenda_id, choice_id)| {
                    // VoteChoice: 0: AgendaID, 1: AgendaDescription, 2: ChoiceID, 3: ChoiceDescription
                    GoValue::Struct(vec![
                        GoValue::String(agenda_id),
                        GoValue::String(String::new()),
                        GoValue::String(choice_id),
                        GoValue::String(String::new()),
                    ])
                })
                .collect();

            let vsp_host = match w.vsp_host_for_ticket(&t.ticket.hash) {
                Ok(h) => h,
                Err(err) if err.is_kind(Kind::NotExist) => String::new(),
                Err(err) => return Err(err),
            };

            // TicketInfoResult:
            // 0: Hash, 1: Cost, 2: VotingAddress, 3: Status, 4: BlockHash,
            // 5: BlockHeight, 6: Vote, 7: Revocation, 8: Choices, 9: VSPHost
            results.push(GoValue::Struct(vec![
                GoValue::String(t.ticket.hash.to_string()),
                GoValue::Float64(Amount(out.value).to_coin()),
                GoValue::String(voting_addr.encode()),
                GoValue::String(status.as_str().to_string()),
                GoValue::String(block_hash),
                GoValue::Int(i64::from(block_height)),
                GoValue::String(vote),
                GoValue::String(revocation),
                GoValue::Array(choices_vals),
                GoValue::String(vsp_host),
            ]));
        }
        Ok(false)
    })
    .map_err(|err| convert_any_error(&err))?;

    Ok(encode_go(
        ticket_info_result_slice(),
        &GoValue::Array(results),
    ))
}

/// `getvotechoices` (`methods.go:2798-2845`).
pub fn handle_get_vote_choices(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let ticket_hash = match opt_str(fields, 0) {
        Some(s) => Some(
            dcroxide_chainhash::Hash::from_str(s)
                .map_err(|err| rpc_error(codes::INVALID_PARAMETER, err.to_string()))?,
        ),
        None => None,
    };

    let (version, agendas) = current_agendas(w.chain_params());
    let (choices_map, _) = w
        .agenda_choices(ticket_hash.as_ref())
        .map_err(|err| convert_any_error(&err))?;

    let mut choice_vals: Vec<GoValue> = Vec::with_capacity(agendas.len());
    for agenda in agendas {
        let agenda_id = agenda.vote.id;
        let choice_id = choices_map.get(agenda_id).cloned().unwrap_or_default();
        let choice_desc = agenda
            .vote
            .choices
            .iter()
            .find(|c| c.id == choice_id)
            .map(|c| c.description)
            .unwrap_or("");
        choice_vals.push(GoValue::Struct(vec![
            GoValue::String(agenda_id.to_string()),
            GoValue::String(agenda.vote.description.to_string()),
            GoValue::String(choice_id),
            GoValue::String(choice_desc.to_string()),
        ]));
    }

    // GetVoteChoicesResult: 0: Version, 1: Choices
    let val = GoValue::Struct(vec![
        GoValue::Uint(u64::from(version)),
        GoValue::Array(choice_vals),
    ]);
    Ok(encode_go(get_vote_choices_result(), &val))
}

/// `treasurypolicy` (`methods.go:3792-3852`).
pub fn handle_treasury_policy(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let key_opt = opt_str(fields, 0);
    let ticket_opt = opt_str(fields, 1);

    let ticket_hash = match ticket_opt {
        Some(s) if !s.is_empty() => Some(parse_hash(s)?),
        _ => None,
    };

    if let Some(key_hex) = key_opt
        && !key_hex.is_empty()
    {
        let pikey = hex_decode(key_hex).map_err(|err| rpc_error(codes::DECODE_HEX_STRING, err))?;
        let policy = match w.treasury_key_policy(&pikey, ticket_hash.as_ref()) {
            TREASURY_VOTE_YES => "yes",
            TREASURY_VOTE_NO => "no",
            _ => "abstain",
        };
        let val = GoValue::Struct(vec![
            GoValue::String(key_hex.to_string()),
            GoValue::String(policy.to_string()),
            GoValue::String(ticket_opt.unwrap_or("").to_string()),
        ]);
        return Ok(encode_go(treasury_policy_result(), &val));
    }

    let policies = w.treasury_key_policies();
    let items: Vec<GoValue> = policies
        .into_iter()
        .map(|p| {
            let policy = match p.policy {
                TREASURY_VOTE_YES => "yes",
                TREASURY_VOTE_NO => "no",
                _ => "",
            };
            let ticket_str = p.ticket.map(|h| h.to_string()).unwrap_or_default();
            GoValue::Struct(vec![
                GoValue::String(hex_encode(&p.pi_key)),
                GoValue::String(policy.to_string()),
                GoValue::String(ticket_str),
            ])
        })
        .collect();
    Ok(encode_go(
        treasury_policy_result_slice(),
        &GoValue::Array(items),
    ))
}

/// `tspendpolicy` (`methods.go:3938-4001`).
pub fn handle_tspend_policy(
    srv: &ServerInner,
    _ctx: &Ctx,
    fields: &[GoValue],
) -> Result<String, RPCError> {
    let w = loaded_wallet(srv)?;
    let hash_opt = opt_str(fields, 0);
    let ticket_opt = opt_str(fields, 1);

    let ticket_hash = match ticket_opt {
        Some(s) if !s.is_empty() => Some(parse_hash(s)?),
        _ => None,
    };

    if let Some(hash_str) = hash_opt
        && !hash_str.is_empty()
    {
        let hash = parse_hash(hash_str)?;
        let policy = match w.tspend_policy(&hash, ticket_hash.as_ref()) {
            TREASURY_VOTE_YES => "yes",
            TREASURY_VOTE_NO => "no",
            _ => "abstain",
        };
        let val = GoValue::Struct(vec![
            GoValue::String(hash_str.to_string()),
            GoValue::String(policy.to_string()),
            GoValue::String(ticket_opt.unwrap_or("").to_string()),
        ]);
        return Ok(encode_go(tspend_policy_result(), &val));
    }

    let tspends = w.get_all_tspends();
    let items: Vec<GoValue> = tspends
        .into_iter()
        .map(|tx| {
            let h = tx.tx_hash();
            let policy = match w.tspend_policy(&h, ticket_hash.as_ref()) {
                TREASURY_VOTE_YES => "yes",
                TREASURY_VOTE_NO => "no",
                _ => "",
            };
            GoValue::Struct(vec![
                GoValue::String(h.to_string()),
                GoValue::String(policy.to_string()),
                GoValue::String(ticket_opt.unwrap_or("").to_string()),
            ])
        })
        .collect();
    Ok(encode_go(
        tspend_policy_result_slice(),
        &GoValue::Array(items),
    ))
}

// -----------------------------------------------------------------------------
// Internal block/header helpers
// -----------------------------------------------------------------------------

fn encode_opt_bool(v: Option<bool>) -> String {
    match v {
        Some(true) => "true".to_string(),
        Some(false) => "false".to_string(),
        None => "null".to_string(),
    }
}

fn main_chain_confs_and_next(
    w: &purse_wallet::Wallet,
    block_hash: &dcroxide_chainhash::Hash,
    block_height: i32,
) -> Result<(i64, String), RPCError> {
    let (in_main, _) = w.block_in_main_chain(block_hash).map_err(|err| {
        rpc_error(
            err_rpc_internal().code,
            format!("Error checking if block is in mainchain: {err}"),
        )
    })?;
    if !in_main {
        return Ok((-1, String::new()));
    }
    let (_, best_height) = w.main_chain_tip();
    let mut next_hash = String::new();
    if block_height < best_height {
        let next_info = w
            .block_info(BlockIdentifier::from_height(block_height + 1))
            .map_err(|err| {
                rpc_error(
                    err_rpc_internal().code,
                    format!("Info not found for next block: {err}"),
                )
            })?;
        next_hash = next_info.hash.to_string();
    }
    Ok((i64::from(confirms(block_height, best_height)), next_hash))
}

fn past_median_time(
    w: &purse_wallet::Wallet,
    header: &dcroxide_wire::BlockHeader,
) -> Result<i64, RPCError> {
    let mut timestamps = Vec::with_capacity(11);
    let mut cur = *header;
    loop {
        timestamps.push(i64::from(cur.timestamp));
        if cur.height == 0 || timestamps.len() == 11 {
            break;
        }
        cur = w.block_header(&cur.prev_block).map_err(|err| {
            rpc_error(
                err_rpc_internal().code,
                format!("Info not found for previous block: {err}"),
            )
        })?;
    }
    timestamps.sort_unstable();
    Ok(timestamps[timestamps.len() / 2])
}

fn compute_pow_hash(
    header: &dcroxide_wire::BlockHeader,
    block_hash: &dcroxide_chainhash::Hash,
) -> dcroxide_chainhash::Hash {
    let pow = header.pow_hash_v1();
    if pow != *block_hash {
        header.pow_hash_v2()
    } else {
        pow
    }
}
