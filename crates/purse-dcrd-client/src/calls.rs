// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Typed `dcrd` JSON-RPC client wrappers (`rpc/client/dcrd/calls.go`, Spec 15
//! §3.2, §4.2, §4.3, OQ3 (a), OQ4 (a)).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MIX_VERSION, MsgBlock, MsgMixPairReq, MsgTx, OutPoint};
use purse_ctx::Ctx;
use purse_dcrutil::{Amount, new_amount};
use purse_errors::{AnyError, Kind, Op, e};
use purse_wsrpc::{Client, RpcError, decode_result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::json::{
    CFilterV2ReplyRaw, decode_hex_bytes, encode_hex_lower, marshal_hashes, raw_from_json,
    raw_param, unhex_msg_block, unhex_msg_tx, unmarshal_cfilter_v2, unmarshal_hashes,
    unmarshal_headers, unmarshal_mix_pair_requests,
};
use crate::types::{
    Bitset, CODE_DUPLICATE_TX, FilterProof, GetBlockChainInfoResult, GetMixMessageResult,
    GetTxOutResult, MixMessage, VersionResult, null_as_default,
};

/// Maximum addresses sent in one `existsaddresses` request (matching Go's
/// `batchSize = 400000`, `calls.go:104`, to stay below `dcrd`'s 16 MiB limit).
pub const USED_ADDRESSES_BATCH_SIZE: usize = 400_000;
const _: () = assert!(USED_ADDRESSES_BATCH_SIZE.is_multiple_of(8));

fn wrap_op(op: Op, err: AnyError) -> AnyError {
    e!(op, err).into()
}

fn wrap_op_kind(op: Op, kind: Kind, err: AnyError) -> AnyError {
    e!(op, kind, err).into()
}

fn wrap_op_msg(op: Op, msg: impl Into<String>) -> AnyError {
    e!(op, msg.into()).into()
}

fn wrap_op_kind_msg(op: Op, kind: Kind, msg: impl Into<String>) -> AnyError {
    e!(op, kind, msg.into()).into()
}

/// Transport interface for positional JSON-RPC 2.0 calls to `dcrd`
/// (Go's `dcrd.Caller`, Spec 15 §3.2).
pub trait Caller: Send + Sync {
    /// Performs a positional JSON-RPC call and returns the raw JSON `result`
    /// (or `None` when the server omitted the `result` key).
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError>;

    /// Executes a batch of JSON-RPC calls, optionally pipelining them over the
    /// underlying transport (used by [`Rpc::blocks`] and [`Rpc::cfilters_v2`]).
    fn call_batch_raw(
        &self,
        ctx: &Ctx,
        calls: &[(&str, Vec<Box<RawValue>>)],
    ) -> Vec<Result<Option<Box<RawValue>>, AnyError>> {
        calls
            .iter()
            .map(|(method, params)| self.call_raw(ctx, method, params))
            .collect()
    }

    /// Human-readable description of the caller (`(*RPC).String()`).
    fn caller_string(&self) -> &str {
        "rpc"
    }
}

impl Caller for Client {
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError> {
        Client::call_raw(self, ctx, method, params)
    }

    fn call_batch_raw(
        &self,
        ctx: &Ctx,
        calls: &[(&str, Vec<Box<RawValue>>)],
    ) -> Vec<Result<Option<Box<RawValue>>, AnyError>> {
        let mut pending = Vec::with_capacity(calls.len());
        for (method, params) in calls {
            pending.push(self.send_async(ctx, method, params));
        }
        pending
            .into_iter()
            .map(|sent| sent.and_then(|p| p.wait_raw(ctx)))
            .collect()
    }

    fn caller_string(&self) -> &str {
        self.url()
    }
}

impl<T: Caller + ?Sized> Caller for Arc<T> {
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError> {
        (**self).call_raw(ctx, method, params)
    }

    fn call_batch_raw(
        &self,
        ctx: &Ctx,
        calls: &[(&str, Vec<Box<RawValue>>)],
    ) -> Vec<Result<Option<Box<RawValue>>, AnyError>> {
        (**self).call_batch_raw(ctx, calls)
    }

    fn caller_string(&self) -> &str {
        (**self).caller_string()
    }
}

/// Typed JSON-RPC client wrapper for `dcrd` (Go's `dcrd.RPC`).
#[derive(Clone)]
pub struct Rpc<C: Caller = Arc<Client>> {
    caller: C,
}

impl<C: Caller> fmt::Debug for Rpc<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rpc")
            .field("caller", &self.caller.caller_string())
            .finish()
    }
}

impl<C: Caller> fmt::Display for Rpc<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.caller.caller_string())
    }
}

impl<C: Caller> Rpc<C> {
    /// Creates a new typed `dcrd` RPC wrapper around `caller` (`dcrd.New`).
    pub fn new(caller: C) -> Self {
        Self { caller }
    }

    /// Returns a reference to the underlying [`Caller`].
    pub fn caller(&self) -> &C {
        &self.caller
    }

    /// Performs a raw passthrough JSON-RPC call.
    pub fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError> {
        self.caller.call_raw(ctx, method, params)
    }

    /// Performs a passthrough JSON-RPC call and deserializes the JSON result
    /// into `T` (absent `result` yields `EOF`).
    pub fn call<T: DeserializeOwned>(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<T, AnyError> {
        let raw = self.caller.call_raw(ctx, method, params)?;
        decode_result(raw)
    }

    /// Performs a JSON-RPC call and discards the `result` payload.
    pub fn call_void(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<(), AnyError> {
        let _ = self.caller.call_raw(ctx, method, params)?;
        Ok(())
    }

    /// Decodes a JSON `result` treating `null` as `T::default()` and absent
    /// `result` as `EOF`, matching Go's `json.NewDecoder(result).Decode(&val)`
    /// for value targets (primitives, strings, slices, structs).
    fn call_default_on_null<T: Default + DeserializeOwned>(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<T, AnyError> {
        let raw = self.caller.call_raw(ctx, method, params)?;
        let Some(raw) = raw else {
            return Err(AnyError::new("EOF"));
        };
        if raw.get().trim() == "null" {
            return Ok(T::default());
        }
        serde_json::from_str::<T>(raw.get()).map_err(|err| AnyError::new(err.to_string()))
    }

    // -------------------------------------------------------------------------
    // Direct syncer control / metadata calls (Spec 15 §4.2 #1, #2, #4, #10, #11, #16, #17)
    // -------------------------------------------------------------------------

    /// Calls `getcurrentnet` returning the node's `wire.CurrencyNet` magic.
    pub fn get_current_net(&self, ctx: &Ctx) -> Result<u32, AnyError> {
        self.call_default_on_null(ctx, "getcurrentnet", &[])
    }

    /// Calls `version` returning component versions keyed by name
    /// (e.g. `"dcrdjsonrpcapi"`).
    pub fn version(&self, ctx: &Ctx) -> Result<BTreeMap<String, VersionResult>, AnyError> {
        self.call_default_on_null(ctx, "version", &[])
    }

    /// Subscribes to `winningtickets` notifications (`notifywinningtickets`).
    pub fn notify_winning_tickets(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.call_void(ctx, "notifywinningtickets", &[])
    }

    /// Subscribes to `blockconnected` notifications (`notifyblocks`).
    pub fn notify_blocks(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.call_void(ctx, "notifyblocks", &[])
    }

    /// Requests rebroadcast of recent winning tickets (`rebroadcastwinners`).
    pub fn rebroadcast_winners(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.call_void(ctx, "rebroadcastwinners", &[])
    }

    /// Subscribes to `tspend` notifications (`notifytspend`).
    pub fn notify_tspend(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.call_void(ctx, "notifytspend", &[])
    }

    /// Subscribes to `mixmessage` notifications (`notifymixmessages`).
    pub fn notify_mix_messages(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.call_void(ctx, "notifymixmessages", &[])
    }

    // -------------------------------------------------------------------------
    // Typed dcrd.RPC methods (rpc/client/dcrd/calls.go)
    // -------------------------------------------------------------------------

    fn exists(
        &self,
        ctx: &Ctx,
        method: &'static str,
        param: Box<RawValue>,
    ) -> Result<Bitset, AnyError> {
        let op = Op::new(method);
        let bitset_hex: String = self
            .call_default_on_null(ctx, method, &[param])
            .map_err(|err| wrap_op(op.clone(), err))?;
        let decoded = decode_hex_bytes(bitset_hex.as_bytes())
            .map_err(|err| wrap_op_kind(op, Kind::Encoding, err))?;
        Ok(Bitset(decoded))
    }

    /// Returns whether `ticket` is currently live and not immature
    /// (`existsliveticket`, `calls.go:85-93`).
    pub fn exists_live_ticket(&self, ctx: &Ctx, ticket: &Hash) -> Result<bool, AnyError> {
        const OP: Op = Op::new("dcrd.ExistsLiveTicket");
        let p0 = raw_param(&ticket.to_string()).map_err(|err| wrap_op(OP, err))?;
        self.call_default_on_null(ctx, "existsliveticket", &[p0])
            .map_err(|err| wrap_op(OP, err))
    }

    /// Returns an LSB-first bitset indicating whether each address has been
    /// publicly used on the blockchain (`existsaddresses`, batched 400,000 per
    /// request, `calls.go:98-127`).
    pub fn used_addresses(&self, ctx: &Ctx, addrs: &[Address]) -> Result<Bitset, AnyError> {
        const OP: Op = Op::new("dcrd.UsedAddresses");
        let mut bits = Vec::new();
        for batch in addrs.chunks(USED_ADDRESSES_BATCH_SIZE) {
            let strings: Vec<String> = batch.iter().map(ToString::to_string).collect();
            let param = raw_param(&strings).map_err(|err| wrap_op(OP, err))?;
            let batch_bits = self
                .exists(ctx, "existsaddresses", param)
                .map_err(|err| wrap_op(OP, err))?;
            bits.extend_from_slice(batch_bits.as_bytes());
        }
        Ok(Bitset(bits))
    }

    /// Returns an LSB-first bitset indicating whether each ticket is currently
    /// live (`existslivetickets`, `calls.go:131-143`).
    ///
    /// Even when `tickets` is empty, issues `existslivetickets([[]])` to match Go.
    pub fn exists_live_tickets(&self, ctx: &Ctx, tickets: &[Hash]) -> Result<Bitset, AnyError> {
        const OP: Op = Op::new("dcrd.ExistsLiveTickets");
        let strings: Vec<String> = tickets.iter().map(ToString::to_string).collect();
        let param = raw_param(&strings).map_err(|err| wrap_op(OP, err))?;
        self.exists(ctx, "existslivetickets", param)
            .map_err(|err| wrap_op(OP, err))
    }

    /// Returns the number of mempool transactions of `kind` (`"all"`,
    /// `"regular"`, `"tickets"`, `"votes"`, `"revocations"`, `"tspend"`) via
    /// `getrawmempool` (`calls.go:153-163`).
    pub fn mempool_count(&self, ctx: &Ctx, kind: &str) -> Result<usize, AnyError> {
        const OP: Op = Op::new("dcrd.MempoolCount");
        let p0 = raw_param(&false).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&kind).map_err(|err| wrap_op(OP, err))?;
        let hash_strings: Vec<String> = self
            .call_default_on_null(ctx, "getrawmempool", &[p0, p1])
            .map_err(|err| wrap_op(OP, err))?;
        Ok(hash_strings.len())
    }

    /// Retrieves a single non-verbose transaction by hash string
    /// (`getrawtransaction`, `calls.go:166-170`).
    pub fn get_raw_transaction(&self, ctx: &Ctx, hash: &str) -> Result<MsgTx, AnyError> {
        let p0 = raw_param(&hash)?;
        let raw = self.call_raw(ctx, "getrawtransaction", &[p0])?;
        let Some(raw) = raw else {
            return Err(AnyError::new("EOF"));
        };
        unhex_msg_tx(raw.get().as_bytes())
    }

    /// Retrieves all mempool `tspend` transactions sequentially
    /// (`getrawmempool false "tspend"` then `getrawtransaction`, `calls.go:173-190`).
    pub fn get_mempool_tspends(&self, ctx: &Ctx) -> Result<Vec<MsgTx>, AnyError> {
        const OP: Op = Op::new("dcrd.GetMempoolTSpends");
        let p0 = raw_param(&false).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&"tspend").map_err(|err| wrap_op(OP, err))?;
        let hash_strings: Vec<String> = self
            .call_default_on_null(ctx, "getrawmempool", &[p0, p1])
            .map_err(|err| wrap_op(OP, err))?;

        let mut txs = Vec::with_capacity(hash_strings.len());
        for h in hash_strings {
            let tx = self
                .get_raw_transaction(ctx, &h)
                .map_err(|err| wrap_op(OP, err))?;
            txs.push(tx);
        }
        Ok(txs)
    }

    /// Submits a single transaction to `dcrd`'s mempool (`sendrawtransaction`,
    /// `calls.go:195-217`). Duplicate transaction error (`-40`) is treated as success.
    pub fn publish_transaction(&self, ctx: &Ctx, tx: &MsgTx) -> Result<(), AnyError> {
        const OP: Op = Op::new("dcrd.PublishTransaction");
        self.publish_transaction_with_op(ctx, OP, tx)
    }

    fn publish_transaction_with_op(&self, ctx: &Ctx, op: Op, tx: &MsgTx) -> Result<(), AnyError> {
        let hex_str = encode_hex_lower(&tx.serialize());
        let p0 =
            raw_param(&hex_str).map_err(|err| wrap_op_kind(op.clone(), Kind::Encoding, err))?;
        if let Err(err) = self.call_void(ctx, "sendrawtransaction", &[p0]) {
            if let Some(rpc_err) = RpcError::from_any(&err)
                && rpc_err.code == CODE_DUPLICATE_TX
            {
                return Ok(());
            }
            return Err(wrap_op(op, err));
        }
        Ok(())
    }

    /// Submits transactions sequentially in order; attempts every transaction
    /// and returns the first error encountered (`calls.go:224-241`).
    pub fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        const OP: Op = Op::new("dcrd.PublishTransactions");
        let mut first_err: Option<AnyError> = None;
        for tx in txs {
            if let Err(err) = self.publish_transaction_with_op(ctx, OP, tx)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        if let Some(err) = first_err {
            return Err(wrap_op(OP, err));
        }
        Ok(())
    }

    fn publish_mix_message_with_op(
        &self,
        ctx: &Ctx,
        op: Op,
        msg: &MixMessage,
    ) -> Result<(), AnyError> {
        let payload = msg
            .encode_payload()
            .map_err(|err| wrap_op_kind_msg(op.clone(), Kind::Encoding, err.to_string()))?;
        let p0 = raw_param(&msg.command())
            .map_err(|err| wrap_op_kind(op.clone(), Kind::Encoding, err))?;
        let p1 = raw_param(&encode_hex_lower(&payload))
            .map_err(|err| wrap_op_kind(op, Kind::Encoding, err))?;
        self.call_void(ctx, "sendrawmixmessage", &[p0, p1])
    }

    /// Submits mixing messages sequentially; attempts every message and
    /// returns the first error encountered (`calls.go:254-268`).
    pub fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError> {
        const OP: Op = Op::new("dcrd.PublishMixMessages");
        let mut first_err: Option<AnyError> = None;
        for msg in msgs {
            if let Err(err) = self.publish_mix_message_with_op(ctx, OP, msg)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        if let Some(err) = first_err {
            return Err(wrap_op(OP, err));
        }
        Ok(())
    }

    /// Queries the `dcrd` mixpool for a mixing message by hash (`getmixmessage`,
    /// `calls.go:271-305`, OQ3 (a)).
    pub fn mix_message(&self, ctx: &Ctx, hash: &Hash) -> Result<MixMessage, AnyError> {
        const OP: Op = Op::new("dcrd.MixMessage");
        let p0 = raw_param(&hash.to_string()).map_err(|err| wrap_op(OP, err))?;
        let raw = self
            .call_raw(ctx, "getmixmessage", &[p0])
            .map_err(|err| wrap_op(OP, err))?;
        let Some(raw) = raw else {
            return Err(wrap_op_msg(OP, "EOF"));
        };
        if raw.get().trim() == "null" {
            // OQ3 (a) / Q9: return Kind::Encoding instead of panicking on nil pointer.
            return Err(wrap_op_kind_msg(
                OP,
                Kind::Encoding,
                "null getmixmessage result",
            ));
        }
        let reply: GetMixMessageResult =
            serde_json::from_str(raw.get()).map_err(|err| wrap_op_msg(OP, err.to_string()))?;

        // Check command before hex decoding, matching Go's switch order.
        if !matches!(
            reply.msg_type.as_str(),
            "mixpairreq"
                | "mixkeyxchg"
                | "mixcphrtxt"
                | "mixslotres"
                | "mixdcnet"
                | "mixconfirm"
                | "mixfactpoly"
                | "mixsecrets"
        ) {
            return Err(wrap_op_msg(OP, "unrecognized mixing message type"));
        }

        let payload = decode_hex_bytes(reply.message.as_bytes())
            .map_err(|err| AnyError::new(err.to_string()))?;
        match MixMessage::decode_by_command(&reply.msg_type, &payload) {
            Ok(Some(msg)) => Ok(msg),
            Ok(None) => unreachable!("checked above"),
            Err(err) => Err(AnyError::new(err.to_string())),
        }
    }

    /// Returns all mixing pair requests currently held by `dcrd`'s mixpool
    /// (`getmixpairrequests`, `calls.go:309-318`).
    pub fn mix_pair_requests(&self, ctx: &Ctx) -> Result<Vec<MsgMixPairReq>, AnyError> {
        const OP: Op = Op::new("dcrd.MixPairRequests");
        let raw = self
            .call_raw(ctx, "getmixpairrequests", &[])
            .map_err(|err| wrap_op(OP, err))?;
        let Some(raw) = raw else {
            return Err(wrap_op_msg(OP, "EOF"));
        };
        let list = unmarshal_mix_pair_requests(raw.get().as_bytes(), MIX_VERSION)
            .map_err(|err| wrap_op(OP, err))?;
        Ok(list.unwrap_or_default())
    }

    /// Fetches full blocks concurrently/pipelined (`getblock <hash> false`,
    /// `calls.go:321-337`).
    pub fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        const OP: Op = Op::new("dcrd.Blocks");
        if block_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut calls = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let p0 = raw_param(&h.to_string()).map_err(|err| wrap_op(OP, err))?;
            let p1 = raw_param(&false).map_err(|err| wrap_op(OP, err))?;
            calls.push(("getblock", vec![p0, p1]));
        }
        let results = self.caller.call_batch_raw(ctx, &calls);
        let mut blocks = Vec::with_capacity(block_hashes.len());
        for res in results {
            let raw = res.map_err(|err| wrap_op(OP, err))?;
            let Some(raw) = raw else {
                return Err(wrap_op_msg(OP, "EOF"));
            };
            let blk = unhex_msg_block(raw.get().as_bytes()).map_err(|err| wrap_op(OP, err))?;
            blocks.push(blk);
        }
        Ok(blocks)
    }

    fn decode_cfilter_v2_reply(raw: Option<Box<RawValue>>) -> Result<FilterProof, AnyError> {
        let Some(raw) = raw else {
            return Err(AnyError::new("EOF"));
        };
        if raw.get().trim() == "null" {
            // OQ3 (a) / Q9: null reply -> Kind::Encoding instead of panic.
            return Err(e!(Kind::Encoding, "missing cfilterv2 data").into());
        }
        let reply: CFilterV2ReplyRaw =
            serde_json::from_str(raw.get()).map_err(|err| AnyError::new(err.to_string()))?;
        let Some(data_raw) = reply.data else {
            // OQ3 (a) / Q9: missing data -> Kind::Encoding instead of panic.
            return Err(e!(Kind::Encoding, "missing cfilterv2 data").into());
        };
        if data_raw.get().trim() == "null" {
            return Err(e!(Kind::Encoding, "missing cfilterv2 data").into());
        }
        let filter = unmarshal_cfilter_v2(data_raw.get().as_bytes())?;
        let proof = match reply.proofhashes {
            None => Vec::new(),
            Some(ph_raw) => unmarshal_hashes(ph_raw.get().as_bytes())?.unwrap_or_default(),
        };
        Ok(FilterProof {
            filter,
            proof_index: reply.proofindex,
            proof,
        })
    }

    /// Fetches the version 2 committed filter and header-commitment inclusion
    /// proof for a single block (`getcfilterv2`, `calls.go:341-352`).
    pub fn cfilter_v2(&self, ctx: &Ctx, block_hash: &Hash) -> Result<FilterProof, AnyError> {
        let op = Op::from_string(format!("dcrd.CFilterV2({block_hash})"));
        let p0 = raw_param(&block_hash.to_string()).map_err(|err| wrap_op(op.clone(), err))?;
        let raw = self
            .call_raw(ctx, "getcfilterv2", &[p0])
            .map_err(|err| wrap_op(op.clone(), err))?;
        Self::decode_cfilter_v2_reply(raw).map_err(|err| wrap_op(op, err))
    }

    /// Fetches version 2 committed filters concurrently/pipelined, returning
    /// any partial results alongside the first error (mirrors Go's
    /// `CFiltersV2`, `calls.go:365-389`).
    pub fn cfilters_v2_partial(
        &self,
        ctx: &Ctx,
        block_hashes: &[Hash],
    ) -> (Vec<Option<FilterProof>>, Option<AnyError>) {
        if block_hashes.is_empty() {
            return (Vec::new(), None);
        }
        let mut calls = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let p0 = match raw_param(&h.to_string()) {
                Ok(p) => p,
                Err(err) => {
                    let op = Op::from_string(format!("dcrd.CFiltersV2({h})"));
                    return (vec![None; block_hashes.len()], Some(wrap_op(op, err)));
                }
            };
            calls.push(("getcfilterv2", vec![p0]));
        }
        let results = self.caller.call_batch_raw(ctx, &calls);
        let mut out = Vec::with_capacity(block_hashes.len());
        let mut first_err: Option<AnyError> = None;
        for (h, res) in block_hashes.iter().zip(results) {
            let decoded = res.and_then(Self::decode_cfilter_v2_reply);
            match decoded {
                Ok(fp) => out.push(Some(fp)),
                Err(err) => {
                    if first_err.is_none() {
                        let op = Op::from_string(format!("dcrd.CFiltersV2({h})"));
                        first_err = Some(wrap_op(op, err));
                    }
                    out.push(None);
                }
            }
        }
        (out, first_err)
    }

    /// Fetches version 2 committed filters concurrently/pipelined, failing if
    /// any block's filter failed (`getcfilterv2`).
    pub fn cfilters_v2(
        &self,
        ctx: &Ctx,
        block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        let (partial, err) = self.cfilters_v2_partial(ctx, block_hashes);
        if let Some(err) = err {
            return Err(err);
        }
        Ok(partial
            .into_iter()
            .map(|opt| opt.expect("no error means every FilterProof is Some"))
            .collect())
    }

    /// Fetches block headers starting at the fork point identified by
    /// `block_locators` (`getheaders`, `calls.go:393-406`, OQ3 (a)).
    pub fn headers(
        &self,
        ctx: &Ctx,
        block_locators: &[Hash],
        hash_stop: &Hash,
    ) -> Result<Vec<BlockHeader>, AnyError> {
        self.headers_opt(ctx, Some(block_locators), hash_stop)
    }

    /// Like [`Rpc::headers`], allowing `None` to marshal the first parameter as
    /// JSON `null` (matching Go passing a `nil` locator slice).
    pub fn headers_opt(
        &self,
        ctx: &Ctx,
        block_locators: Option<&[Hash]>,
        hash_stop: &Hash,
    ) -> Result<Vec<BlockHeader>, AnyError> {
        const OP: Op = Op::new("dcrd.Headers");
        let p0 = raw_from_json(marshal_hashes(block_locators)).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&hash_stop.to_string()).map_err(|err| wrap_op(OP, err))?;
        let raw = self
            .call_raw(ctx, "getheaders", &[p0, p1])
            .map_err(|err| wrap_op(OP, err))?;
        let Some(raw) = raw else {
            return Err(wrap_op_msg(OP, "EOF"));
        };
        if raw.get().trim() == "null" {
            return Ok(Vec::new());
        }
        fn deserialize_present_raw<'de, D>(de: D) -> Result<Option<Box<RawValue>>, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            Ok(Some(Box::<RawValue>::deserialize(de)?))
        }
        #[derive(Deserialize)]
        struct HeadersReplyRaw {
            #[serde(default, deserialize_with = "deserialize_present_raw")]
            headers: Option<Box<RawValue>>,
        }
        let reply: HeadersReplyRaw =
            serde_json::from_str(raw.get()).map_err(|err| wrap_op_msg(OP, err.to_string()))?;
        let Some(hdrs_raw) = reply.headers else {
            // Key omitted -> Go leaves pre-allocated Headers empty.
            return Ok(Vec::new());
        };
        if hdrs_raw.get().trim() == "null" {
            // OQ3 (a) / Q46: `{"headers":null}` panicked in Go; return Kind::Encoding.
            return Err(wrap_op_kind_msg(
                OP,
                Kind::Encoding,
                "null headers in getheaders reply",
            ));
        }
        let hdrs = unmarshal_headers(hdrs_raw.get().as_bytes()).map_err(|err| wrap_op(OP, err))?;
        Ok(hdrs.unwrap_or_default())
    }

    /// Loads or extends the server-side precise transaction filter
    /// (`loadtxfilter`, `calls.go:411-433`).
    pub fn load_tx_filter(
        &self,
        ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("dcrd.LoadTxFilter");
        #[derive(Serialize)]
        struct WireOutPoint {
            hash: String,
            index: u32,
            tree: i8,
        }
        let addr_strings: Vec<String> = addrs.iter().map(ToString::to_string).collect();
        let op_list: Vec<WireOutPoint> = outpoints
            .iter()
            .map(|o| WireOutPoint {
                hash: o.hash.to_string(),
                index: o.index,
                tree: o.tree,
            })
            .collect();

        let p0 = raw_param(&reload).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&addr_strings).map_err(|err| wrap_op(OP, err))?;
        let p2 = raw_param(&op_list).map_err(|err| wrap_op(OP, err))?;
        self.call_void(ctx, "loadtxfilter", &[p0, p1, p2])
            .map_err(|err| wrap_op(OP, err))
    }

    /// Rescans `blocks` (parent-to-child chain) against the loaded server-side
    /// filter, invoking `save` once per block with discovered data in order
    /// (`rescan`, `calls.go:438-471`).
    pub fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        mut save: impl FnMut(&Hash, &[MsgTx]) -> Result<(), AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("dcrd.Rescan");
        let p0 = raw_from_json(marshal_hashes(Some(blocks))).map_err(|err| wrap_op(OP, err))?;

        #[derive(Default, Deserialize)]
        struct RescanEntry {
            #[serde(default, deserialize_with = "null_as_default")]
            hash: String,
            #[serde(default, deserialize_with = "null_as_default")]
            transactions: Vec<String>,
        }
        #[derive(Default, Deserialize)]
        struct RescanReply {
            #[serde(default, deserialize_with = "null_as_default")]
            discovereddata: Vec<RescanEntry>,
        }

        let reply: RescanReply = self
            .call_default_on_null(ctx, "rescan", &[p0])
            .map_err(|err| wrap_op(OP, err))?;
        for entry in reply.discovereddata {
            let block_hash = Hash::from_str(&entry.hash)
                .map_err(|err| wrap_op_kind_msg(OP, Kind::Encoding, err.to_string()))?;
            let mut txs = Vec::with_capacity(entry.transactions.len());
            for tx_hex in &entry.transactions {
                let bytes = decode_hex_bytes(tx_hex.as_bytes())
                    .map_err(|err| wrap_op_kind(OP, Kind::Encoding, err))?;
                let (tx, _) = MsgTx::from_bytes(&bytes)
                    .map_err(|err| wrap_op_kind_msg(OP, Kind::Encoding, err.to_string()))?;
                txs.push(tx);
            }
            // Match Go: save error is returned unwrapped (calls.go:465-468).
            save(&block_hash, &txs)?;
        }
        Ok(())
    }

    /// Returns the next stake difficulty (`getstakedifficulty`, `calls.go:475-490`).
    ///
    /// Per decided Phase 6 OQ4 (a) / ADR-0012 Rule 1, reproduces Go's JSON key
    /// (`nextstakedifficulty`) on this dead pre-DCP0001 path (returning `0` on
    /// `dcrd`'s `{"current":..., "next":...}` reply).
    pub fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError> {
        const OP: Op = Op::new("dcrd.StakeDifficulty");
        #[derive(Default, Deserialize)]
        struct SdiffReply {
            #[serde(default, deserialize_with = "null_as_default")]
            nextstakedifficulty: f64,
        }
        let reply: SdiffReply = self
            .call_default_on_null(ctx, "getstakedifficulty", &[])
            .map_err(|err| wrap_op(OP, err))?;
        new_amount(reply.nextstakedifficulty).map_err(|err| wrap_op_msg(OP, err.to_string()))
    }

    /// Returns blockchain metadata and agenda deployment info
    /// (`getblockchaininfo`, `calls.go:493-502`, OQ3 (a)).
    pub fn get_blockchain_info(&self, ctx: &Ctx) -> Result<GetBlockChainInfoResult, AnyError> {
        const OP: Op = Op::new("dcrd.GetBlockchainInfo");
        let raw = self
            .call_raw(ctx, "getblockchaininfo", &[])
            .map_err(|err| wrap_op(OP, err))?;
        let Some(raw) = raw else {
            return Err(wrap_op_msg(OP, "EOF"));
        };
        if raw.get().trim() == "null" {
            // OQ3 (a) / Q9: null reply -> Kind::Encoding instead of nil pointer.
            return Err(wrap_op_kind_msg(
                OP,
                Kind::Encoding,
                "null getblockchaininfo result",
            ));
        }
        serde_json::from_str::<GetBlockChainInfoResult>(raw.get())
            .map_err(|err| wrap_op_msg(OP, err.to_string()))
    }

    /// Returns information about an unspent transaction output, or `Ok(None)`
    /// when `dcrd` replies `null` (spent or unknown) (`gettxout`, `calls.go:509-518`).
    pub fn get_tx_out(
        &self,
        ctx: &Ctx,
        tx_hash: &Hash,
        index: u32,
        tree: i8,
        include_mempool: bool,
    ) -> Result<Option<GetTxOutResult>, AnyError> {
        const OP: Op = Op::new("dcrd.GetTxOut");
        let p0 = raw_param(&tx_hash.to_string()).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&index).map_err(|err| wrap_op(OP, err))?;
        let p2 = raw_param(&tree).map_err(|err| wrap_op(OP, err))?;
        let p3 = raw_param(&include_mempool).map_err(|err| wrap_op(OP, err))?;
        let raw = self
            .call_raw(ctx, "gettxout", &[p0, p1, p2, p3])
            .map_err(|err| wrap_op(OP, err))?;
        let Some(raw) = raw else {
            return Err(wrap_op_msg(OP, "EOF"));
        };
        if raw.get().trim() == "null" {
            return Ok(None);
        }
        let info = serde_json::from_str::<GetTxOutResult>(raw.get())
            .map_err(|err| wrap_op_msg(OP, err.to_string()))?;
        Ok(Some(info))
    }

    /// Returns the mainchain confirmation height of `tx_hash` via verbose
    /// `getrawtransaction <hash> 1` (`calls.go:525-535`).
    pub fn get_confirmation_height(&self, ctx: &Ctx, tx_hash: &Hash) -> Result<i32, AnyError> {
        const OP: Op = Op::new("dcrd.GetRawTransaction");
        let p0 = raw_param(&tx_hash.to_string()).map_err(|err| wrap_op(OP, err))?;
        let p1 = raw_param(&1i32).map_err(|err| wrap_op(OP, err))?;
        #[derive(Default, Deserialize)]
        struct GrtReply {
            #[serde(default, deserialize_with = "null_as_default")]
            blockheight: i32,
        }
        let reply: GrtReply = self
            .call_default_on_null(ctx, "getrawtransaction", &[p0, p1])
            .map_err(|err| wrap_op(OP, err))?;
        Ok(reply.blockheight)
    }
}
