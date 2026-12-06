// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 5 wallet-session operations of the Rust runner: accounts, chain
//! queries, `ChainSwitch`, `RescanFromHeight`, `DiscoverActiveAddresses`,
//! scripted backend replay, and `NotificationServer` capture/drain, matching
//! `tools/oracle/cmd/oprunner/ops_wallet_phase5.go` argument-for-argument and
//! result-for-result.

use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{BlockHeader, MsgBlock, MsgTx};
use purse_chain::BlockNode;
use purse_store::Hash32;
use purse_testutil::serde_json::{Value, json};
use purse_wallet::{
    AccountNotificationsClient, Ctx, MainTipChangedNotification,
    RemovedTransactionNotificationsClient, ScriptedBackend, TransactionNotifications,
    TransactionNotificationsClient, TransactionSummary, Wallet,
};

use super::queryops::tx_summary_value;
use super::txops::{det_hash, hs};
use super::{Args, OpResult, Runner, fault};

/// This module's operations.
pub const PHASE5_OPS: &[&str] = &[
    "wallet.next_account",
    "wallet.rename_account",
    "wallet.main_chain_tip",
    "wallet.block_in_main_chain",
    "wallet.rescan_point",
    "wallet.chain_switch",
    "wallet.rescan_from_height",
    "wallet.discover_active_addresses",
    "wallet.backend_script_block",
    "wallet.backend_script_rescan",
    "wallet.backend_script_used_addrs",
    "wallet.ntfn_subscribe",
    "wallet.ntfn_drain",
];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    PHASE5_OPS.contains(&name)
}

/// Active notification subscribers for a wallet session (`wallet.ntfn_subscribe`
/// .. `wallet.ntfn_drain`).
pub(super) struct SessionNotifications {
    tx_client: TransactionNotificationsClient,
    acct_client: AccountNotificationsClient,
    rem_client: RemovedTransactionNotificationsClient,
    tip_rx: mpsc::Receiver<Arc<MainTipChangedNotification>>,
    tip_events: Vec<Value>,
    tip_thread: Option<JoinHandle<()>>,
}

impl Drop for SessionNotifications {
    fn drop(&mut self) {
        if let Some(h) = self.tip_thread.take() {
            let _ = h.join();
        }
    }
}

impl SessionNotifications {
    fn new(w: &Wallet) -> Self {
        let tx_client = w.ntfn_server().transaction_notifications();
        let acct_client = w.ntfn_server().account_notifications();
        let rem_client = w.ntfn_server().removed_transaction_notifications();
        let tip_client = w.ntfn_server().main_tip_changed_notifications();
        let (tip_tx, tip_rx) = mpsc::channel();
        let tip_thread = std::thread::spawn(move || {
            while let Some(n) = tip_client.recv() {
                if tip_tx.send(n).is_err() {
                    break;
                }
            }
        });
        Self {
            tx_client,
            acct_client,
            rem_client,
            tip_rx,
            tip_events: Vec::new(),
            tip_thread: Some(tip_thread),
        }
    }

    /// Synchronously collects the rendezvous tip-change notification emitted by
    /// a `ChainSwitch` call that changed the main chain tip.
    fn collect_one_tip(&mut self) {
        if let Ok(n) = self.tip_rx.recv() {
            let att: Vec<String> = n.attached_blocks.iter().map(ToString::to_string).collect();
            let det: Vec<String> = n.detached_blocks.iter().map(ToString::to_string).collect();
            self.tip_events.push(json!({
                "attached": att,
                "detached": det,
                "new_height": n.new_height,
            }));
        }
    }

    fn drain(&mut self) -> Value {
        let mut tx_events = Vec::new();
        while let Ok(Some(n)) = self.tx_client.try_recv() {
            tx_events.push(encode_tx_ntfn(&n));
        }
        let mut acct_events = Vec::new();
        while let Ok(Some(n)) = self.acct_client.try_recv() {
            acct_events.push(json!({
                "account": n.account_number,
                "name": String::from_utf8_lossy(&n.account_name),
                "ext_cnt": n.external_key_count,
                "int_cnt": n.internal_key_count,
                "imp_cnt": n.imported_key_count,
            }));
        }
        let mut rem_events = Vec::new();
        while let Ok(Some(n)) = self.rem_client.try_recv() {
            rem_events.push(n.tx_hash.to_string());
        }
        while let Ok(n) = self.tip_rx.try_recv() {
            let att: Vec<String> = n.attached_blocks.iter().map(ToString::to_string).collect();
            let det: Vec<String> = n.detached_blocks.iter().map(ToString::to_string).collect();
            self.tip_events.push(json!({
                "attached": att,
                "detached": det,
                "new_height": n.new_height,
            }));
        }
        let tip_events = std::mem::take(&mut self.tip_events);
        json!({
            "tx_events": tx_events,
            "account_events": acct_events,
            "tip_events": tip_events,
            "removed_events": rem_events,
        })
    }
}

fn encode_ntfn_summary(s: &TransactionSummary) -> Value {
    let mut v = tx_summary_value(s);
    if let Some(obj) = v.as_object_mut()
        && let Some(ts) = obj.remove("timestamp")
    {
        obj.insert("timestamp~c".to_owned(), ts);
    }
    v
}

fn encode_tx_ntfn(n: &TransactionNotifications) -> Value {
    let attached: Vec<Value> = n
        .attached_blocks
        .iter()
        .map(|b| {
            let bh = b.header.map(|h| h.block_hash().to_string());
            let txs: Vec<Value> = b.transactions.iter().map(encode_ntfn_summary).collect();
            json!({
                "hash": bh,
                "txs": txs,
            })
        })
        .collect();
    let detached: Vec<String> = n
        .detached_blocks
        .iter()
        .map(|h| h.block_hash().to_string())
        .collect();
    let unmined: Vec<Value> = n
        .unmined_transactions
        .iter()
        .map(encode_ntfn_summary)
        .collect();
    let mut uhashes: Vec<String> = n
        .unmined_transaction_hashes
        .iter()
        .map(ToString::to_string)
        .collect();
    uhashes.sort();
    let mut bals = n.new_balances.clone();
    bals.sort_by_key(|b| b.account);
    let bal_out: Vec<Value> = bals
        .iter()
        .map(|b| json!({"account": b.account, "total": b.total_balance.0}))
        .collect();
    json!({
        "attached_blocks": attached,
        "detached_blocks": detached,
        "unmined": unmined,
        "unmined_hashes": uhashes,
        "new_balances": bal_out,
    })
}

impl Runner {
    fn session_block_hash(&self, raw: &Value, what: &str) -> Result<Hash, String> {
        let s = raw
            .as_str()
            .ok_or_else(|| fault(format!("{what}: expected string block ref")))?;
        if s == "genesis" {
            return Ok(self.params.genesis_hash);
        }
        if let Some(h32) = self.blocks.get(s) {
            return Ok(Hash(h32.0));
        }
        s.parse::<Hash>()
            .map_err(|_| fault(format!("{what}: unknown block label or hash {s:?}")))
    }

    fn session_recording_backend(
        &self,
        op: &str,
    ) -> Result<Result<Arc<ScriptedBackend>, purse_errors::AnyError>, String> {
        let session = self.session.as_ref().expect("a wallet session");
        let n = match session.wallet.network_backend() {
            Ok(n) => n,
            Err(err) => return Ok(Err(err)),
        };
        let Some(b) = &session.backend else {
            return Err(fault(format!("{op}: session has no recording backend")));
        };
        if !std::ptr::addr_eq(Arc::as_ptr(&n), Arc::as_ptr(b)) {
            return Err(fault(format!("{op}: session has no recording backend")));
        }
        Ok(Ok(Arc::clone(b)))
    }

    /// Runs one Phase 5 wallet-session operation.
    pub(super) fn phase5_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let ctx = Ctx::background();
        match a.op {
            "wallet.next_account" => {
                a.check(&["name"])?;
                let name = a.str("name")?;
                Ok(self
                    .wallet()
                    .next_account(&ctx, name.as_bytes())
                    .map(|n| json!(n)))
            }
            "wallet.rename_account" => {
                a.check(&["account", "name"])?;
                let acct = a.u32("account")?;
                let name = a.str("name")?;
                Ok(self
                    .wallet()
                    .rename_account(acct, name.as_bytes())
                    .map(|()| Value::Null))
            }
            "wallet.main_chain_tip" => {
                a.check(&[])?;
                let (h, height) = self.wallet().main_chain_tip();
                Ok(Ok(json!({"hash": hs(&Hash32(h.0)), "height": height})))
            }
            "wallet.block_in_main_chain" => {
                a.check(&["block"])?;
                let raw = a
                    .map
                    .get("block")
                    .ok_or_else(|| fault(format!("{}: missing argument block", a.op)))?;
                let bh = self.session_block_hash(raw, "wallet.block_in_main_chain block")?;
                Ok(self
                    .wallet()
                    .block_in_main_chain(&bh)
                    .map(|(have, inv)| json!({"have": have, "invalidated": inv})))
            }
            "wallet.rescan_point" => {
                a.check(&[])?;
                Ok(self
                    .wallet()
                    .rescan_point()
                    .map(|rp| rp.map_or(Value::Null, |h| json!(hs(&Hash32(h.0))))))
            }
            "wallet.chain_switch" => self.wallet_chain_switch(a),
            "wallet.backend_script_block" => self.wallet_backend_script_block(a),
            "wallet.backend_script_rescan" => self.wallet_backend_script_rescan(a),
            "wallet.backend_script_used_addrs" => self.wallet_backend_script_used_addrs(a),
            "wallet.rescan_from_height" => {
                a.check(&["start_height"])?;
                let start_height = i32::try_from(a.i64("start_height")?)
                    .map_err(|_| fault(format!("{}: start_height out of i32 range", a.op)))?;
                let n = match self.wallet().network_backend() {
                    Ok(n) => n,
                    Err(err) => return Ok(Err(err)),
                };
                if let Err(err) = self.wallet().rescan_from_height_received(
                    &ctx,
                    n.as_ref(),
                    start_height,
                    self.clock,
                ) {
                    return Ok(Err(err));
                }
                Ok(self
                    .wallet()
                    .rescan_point()
                    .map(|rp| json!({"rescan_point": rp.map(|h| hs(&Hash32(h.0)))})))
            }
            "wallet.discover_active_addresses" => self.wallet_discover_active_addresses(a),
            "wallet.ntfn_subscribe" => {
                a.check(&[])?;
                let session = self.session.as_mut().expect("a wallet session");
                let sub = SessionNotifications::new(&session.wallet);
                session.ntfns = Some(sub);
                Ok(Ok(Value::Null))
            }
            "wallet.ntfn_drain" => {
                a.check(&[])?;
                let session = self.session.as_mut().expect("a wallet session");
                let Some(sub) = session.ntfns.as_mut() else {
                    return Err(fault(format!(
                        "{}: not subscribed (call wallet.ntfn_subscribe first)",
                        a.op
                    )));
                };
                Ok(Ok(sub.drain()))
            }
            other => Err(fault(format!("phase5ops: unexpected op {other}"))),
        }
    }

    fn wallet_chain_switch(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["blocks"])?;
        let arr = a
            .map
            .get("blocks")
            .and_then(Value::as_array)
            .ok_or_else(|| fault(format!("{}: blocks must be an array", a.op)))?;
        if arr.is_empty() {
            return Err(fault(format!("{}: blocks must be non-empty", a.op)));
        }

        let (tip_hash, tip_height) = self.wallet().main_chain_tip();
        let mut prev_hash = tip_hash;
        let mut prev_height = tip_height;
        let mut nodes: Vec<BlockNode> = Vec::with_capacity(arr.len());
        let mut new_labels: HashMap<String, Hash> = HashMap::new();

        for (i, item) in arr.iter().enumerate() {
            let obj = item
                .as_object()
                .ok_or_else(|| fault(format!("{}: block[{i}] must be an object", a.op)))?;
            if let Some(p_val) = obj.get("parent")
                && let Some(ps) = p_val.as_str()
                && !ps.is_empty()
            {
                let ph = if let Some(&lh) = new_labels.get(ps) {
                    lh
                } else if let Some(bh) = self.blocks.get(ps) {
                    Hash(bh.0)
                } else if ps == "genesis" {
                    self.params.genesis_hash
                } else {
                    ps.parse::<Hash>()
                        .map_err(|_| fault(format!("{}: block[{i}] unknown parent {ps:?}", a.op)))?
                };
                prev_hash = ph;
                if ph == self.params.genesis_hash {
                    prev_height = 0;
                } else if let Ok(hdr) = self.wallet().block_header(&ph) {
                    prev_height = i32::try_from(hdr.height).unwrap_or(0);
                }
            }

            let h32: u32 = match obj.get("height") {
                Some(v) => u32::try_from(
                    v.as_u64()
                        .ok_or_else(|| fault(format!("{}: block[{i}] bad height", a.op)))?,
                )
                .map_err(|_| fault(format!("{}: block[{i}] height overflow", a.op)))?,
                None => u32::try_from(prev_height.saturating_add(1)).unwrap_or(0),
            };
            let vote_bits: u16 = match obj.get("votebits") {
                Some(v) => u16::try_from(
                    v.as_u64()
                        .ok_or_else(|| fault(format!("{}: block[{i}] bad votebits", a.op)))?
                        & 0xffff,
                )
                .unwrap_or(1),
                None => 1,
            };
            let stake_ver: u32 = match obj.get("stakeversion") {
                Some(v) => u32::try_from(
                    v.as_u64()
                        .ok_or_else(|| fault(format!("{}: block[{i}] bad stakeversion", a.op)))?,
                )
                .unwrap_or(0),
                None => 0,
            };
            let ts: i64 = match obj.get("time") {
                Some(v) => v
                    .as_i64()
                    .ok_or_else(|| fault(format!("{}: block[{i}] bad time", a.op)))?,
                None => self
                    .chain_time
                    .saturating_add(i64::from(h32).saturating_mul(300)),
            };
            let unscanned = obj
                .get("unscanned")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            self.nonce = self.nonce.wrapping_add(1);
            let merkle_root = det_hash("merkle", h32, self.nonce);
            let stake_root = det_hash("stake", h32, self.nonce);
            let header = BlockHeader {
                version: 7,
                prev_block: prev_hash,
                merkle_root,
                stake_root,
                vote_bits,
                final_state: [0; 6],
                voters: 0,
                fresh_stake: 0,
                revocations: 0,
                pool_size: 0,
                bits: self.params.pow_limit_bits,
                sbits: 0,
                height: h32,
                size: 0,
                timestamp: u32::try_from(ts).unwrap_or(0),
                nonce: self.nonce,
                extra_data: [0; 32],
                stake_version: stake_ver,
            };

            let mut rel_txs: Option<Vec<MsgTx>> = (!unscanned).then(Vec::new);
            let mut data: Vec<Vec<u8>> = Vec::new();
            if let Some(tx_arr) = obj.get("txs").and_then(Value::as_array) {
                for lval in tx_arr {
                    let l = lval
                        .as_str()
                        .ok_or_else(|| fault(format!("{}: tx label must be string", a.op)))?;
                    let rec = self.txs.get(l).ok_or_else(|| {
                        fault(format!("{}: unknown transaction label {l:?}", a.op))
                    })?;
                    if let Some(list) = rel_txs.as_mut() {
                        list.push(rec.msg_tx().clone());
                    }
                    for out in &rec.msg_tx().tx_out {
                        data.push(out.pk_script.clone());
                    }
                }
            }
            if let Some(f_arr) = obj.get("filter").and_then(Value::as_array) {
                for lval in f_arr {
                    let l = lval
                        .as_str()
                        .ok_or_else(|| fault(format!("{}: filter label must be string", a.op)))?;
                    let rec = self.txs.get(l).ok_or_else(|| {
                        fault(format!("{}: unknown filter transaction label {l:?}", a.op))
                    })?;
                    for out in &rec.msg_tx().tx_out {
                        data.push(out.pk_script.clone());
                    }
                }
            }
            let data_refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
            let cf = FilterV2::new(
                blockcf2::B,
                blockcf2::M,
                blockcf2::key(&header.merkle_root),
                &data_refs,
            )
            .map_err(|err| fault(format!("{}: filter build: {err}", a.op)))?;

            let node = BlockNode::new(header, Some(cf), rel_txs);
            let bh = node.hash;
            if let Some(label) = obj.get("label").and_then(Value::as_str)
                && !label.is_empty()
            {
                new_labels.insert(label.to_owned(), bh);
            }
            prev_hash = bh;
            prev_height = i32::try_from(h32).unwrap_or(0);
            nodes.push(node);
        }

        let ctx = Ctx::background();
        let clock = self.clock;
        let prev_tip = tip_hash;
        let session = self.session.as_mut().expect("a wallet session");
        for node in &nodes {
            session.forest.add_block_node(node.clone());
        }
        let prev =
            match session
                .wallet
                .chain_switch_received(&ctx, &mut session.forest, &nodes, clock)
            {
                Ok(p) => p,
                Err(err) => return Ok(Err(err)),
            };
        let (new_tip, new_height) = session.wallet.main_chain_tip();
        if let Some(sub) = session.ntfns.as_mut()
            && (new_tip != prev_tip || !prev.is_empty())
        {
            sub.collect_one_tip();
        }
        let detached: Vec<String> = prev.iter().map(|n| n.hash.to_string()).collect();
        for n in prev {
            session.forest.add_block_node(n);
        }
        let rp = match session.wallet.rescan_point() {
            Ok(rp) => rp,
            Err(err) => return Ok(Err(err)),
        };
        for (label, bh) in new_labels {
            self.blocks.insert(label, Hash32(bh.0));
        }
        Ok(Ok(json!({
            "tip": {"hash": hs(&Hash32(new_tip.0)), "height": new_height},
            "detached": detached,
            "rescan_point": rp.map(|h| hs(&Hash32(h.0))),
        })))
    }

    fn wallet_backend_script_block(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["block", "txs", "stxs"])?;
        let rb = match self.session_recording_backend(a.op)? {
            Ok(b) => b,
            Err(err) => return Ok(Err(err)),
        };
        let raw = a
            .map
            .get("block")
            .ok_or_else(|| fault(format!("{}: missing argument block", a.op)))?;
        let bh = self.session_block_hash(raw, "wallet.backend_script_block block")?;
        let hdr = match self.wallet().block_header(&bh) {
            Ok(h) => h,
            Err(err) => return Ok(Err(err)),
        };
        let mut txs = Vec::new();
        if let Some(arr) = a.map.get("txs") {
            let list = arr
                .as_array()
                .ok_or_else(|| fault(format!("{}: txs must be an array", a.op)))?;
            for item in list {
                let l = item
                    .as_str()
                    .ok_or_else(|| fault(format!("{}: tx label must be string", a.op)))?;
                let rec = self
                    .txs
                    .get(l)
                    .ok_or_else(|| fault(format!("{}: unknown tx label {l:?}", a.op)))?;
                txs.push(rec.msg_tx().clone());
            }
        }
        let mut stxs = Vec::new();
        if let Some(arr) = a.map.get("stxs") {
            let list = arr
                .as_array()
                .ok_or_else(|| fault(format!("{}: stxs must be an array", a.op)))?;
            for item in list {
                let l = item
                    .as_str()
                    .ok_or_else(|| fault(format!("{}: stx label must be string", a.op)))?;
                let rec = self
                    .txs
                    .get(l)
                    .ok_or_else(|| fault(format!("{}: unknown stx label {l:?}", a.op)))?;
                stxs.push(rec.msg_tx().clone());
            }
        }
        rb.script_block(self.params.genesis_block.clone());
        rb.script_block(MsgBlock {
            header: hdr,
            transactions: txs,
            stransactions: stxs,
        });
        Ok(Ok(Value::Null))
    }

    fn wallet_backend_script_rescan(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["block", "txs"])?;
        let rb = match self.session_recording_backend(a.op)? {
            Ok(b) => b,
            Err(err) => return Ok(Err(err)),
        };
        let raw = a
            .map
            .get("block")
            .ok_or_else(|| fault(format!("{}: missing argument block", a.op)))?;
        let bh = self.session_block_hash(raw, "wallet.backend_script_rescan block")?;
        let list = a
            .map
            .get("txs")
            .and_then(Value::as_array)
            .ok_or_else(|| fault(format!("{}: txs must be an array", a.op)))?;
        let mut txs = Vec::with_capacity(list.len());
        for item in list {
            let l = item
                .as_str()
                .ok_or_else(|| fault(format!("{}: tx label must be string", a.op)))?;
            let rec = self
                .txs
                .get(l)
                .ok_or_else(|| fault(format!("{}: unknown tx label {l:?}", a.op)))?;
            txs.push(rec.msg_tx().clone());
        }
        rb.script_rescan_block(bh, txs);
        Ok(Ok(Value::Null))
    }

    fn wallet_backend_script_used_addrs(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["addrs"])?;
        let rb = match self.session_recording_backend(a.op)? {
            Ok(b) => b,
            Err(err) => return Ok(Err(err)),
        };
        let list = a
            .map
            .get("addrs")
            .and_then(Value::as_array)
            .ok_or_else(|| fault(format!("{}: addrs must be an array", a.op)))?;
        let mut addrs = Vec::with_capacity(list.len());
        for item in list {
            let s = item
                .as_str()
                .ok_or_else(|| fault(format!("{}: addr must be string", a.op)))?;
            addrs.push(s.to_owned());
        }
        rb.script_used_addresses(addrs);
        Ok(Ok(Value::Null))
    }

    fn wallet_discover_active_addresses(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["start_block", "discover_accts", "gap_limit"])?;
        let raw = a
            .map
            .get("start_block")
            .ok_or_else(|| fault(format!("{}: missing argument start_block", a.op)))?;
        let start_block =
            self.session_block_hash(raw, "wallet.discover_active_addresses start_block")?;
        let discover_accts = match a.map.get("discover_accts") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| fault(format!("{}: discover_accts must be a boolean", a.op)))?,
        };
        let gap_limit = if a.has("gap_limit") {
            a.u32("gap_limit")?
        } else {
            self.wallet().gap_limit()
        };
        let n = match self.wallet().network_backend() {
            Ok(n) => n,
            Err(err) => return Ok(Err(err)),
        };
        let ctx = Ctx::background();
        if let Err(err) = self.wallet().discover_active_addresses(
            &ctx,
            n.as_ref(),
            &start_block,
            discover_accts,
            gap_limit,
        ) {
            return Ok(Err(err));
        }
        let ct = match self.wallet().coin_type() {
            Ok(ct) => ct,
            Err(err) => return Ok(Err(err)),
        };
        let mut accts = match self.wallet().accounts() {
            Ok(r) => r.accounts,
            Err(err) => return Ok(Err(err)),
        };
        accts.sort_by_key(|ac| ac.properties.account_number);
        let acct_out: Vec<Value> = accts
            .into_iter()
            .map(|ac| {
                json!({
                    "account": ac.properties.account_number,
                    "name": String::from_utf8_lossy(&ac.properties.account_name),
                    "last_used_ext": ac.properties.last_used_external_index,
                    "last_used_int": ac.properties.last_used_internal_index,
                })
            })
            .collect();
        Ok(Ok(json!({
            "coin_type": ct,
            "accounts": acct_out,
        })))
    }
}
