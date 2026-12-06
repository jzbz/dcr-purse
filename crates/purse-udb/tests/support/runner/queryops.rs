// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet-level query operations of the Rust runner for Phase 5 Slice P3,
//! matching `tools/oracle/cmd/oprunner/ops_wallet_query.go` argument-for-argument
//! and result-for-result.

use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_stake::TxType;
use dcroxide_wire::BlockHeader;
use purse_store::Hash32;
use purse_testutil::serde_json::{Value, json};
use purse_testutil::{hex, unhex};
use purse_wallet::{
    Balances as WalletBalances, BlockIdentifier, ListTransactionsResult, TicketSummary,
    TransactionSummary, TransactionType,
};

use super::txops::{credit_value, hs};
use super::{AddrRef, Args, OpResult, Runner, error_value, fault};

/// This module's operations.
pub const QUERY_OPS: &[&str] = &[
    "wallet.accounts",
    "wallet.account_balance",
    "wallet.account_balances",
    "wallet.tx_block",
    "wallet.tx_confirms",
    "wallet.transaction_summary",
    "wallet.get_transactions",
    "wallet.get_transactions_by_hashes",
    "wallet.list_since_block",
    "wallet.list_transactions",
    "wallet.list_all_transactions",
    "wallet.list_address_transactions",
    "wallet.list_transaction_details",
    "wallet.spender",
    "wallet.unmined_transactions",
    "wallet.sorted_active_payment_addresses",
    "wallet.total_received_for_accounts",
    "wallet.total_received_for_addr",
    "wallet.output_info",
    "wallet.unspent_output",
    "wallet.list_unspent",
    "wallet.get_ticket_info",
    "wallet.get_tickets",
    "wallet.for_unspent_unexpired_tickets",
    "wallet.stake_info",
];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    QUERY_OPS.contains(&name)
}

fn wallet_balances_value(b: &WalletBalances) -> Value {
    json!({
        "account": b.account,
        "immaturecoinbaserewards": b.immature_coinbase_rewards.0,
        "immaturestakegeneration": b.immature_stake_generation.0,
        "lockedbytickets": b.locked_by_tickets.0,
        "spendable": b.spendable.0,
        "total": b.total.0,
        "votingauthority": b.voting_authority.0,
        "unconfirmed": b.unconfirmed.0,
    })
}

fn tx_summary_type_name(t: TransactionType) -> &'static str {
    match t {
        TransactionType::Regular => "regular",
        TransactionType::Coinbase => "coinbase",
        TransactionType::TicketPurchase => "ticket",
        TransactionType::Vote => "vote",
        TransactionType::Revocation => "revocation",
    }
}

fn tx_type_int(t: TxType) -> i32 {
    match t {
        TxType::Regular => 0,
        TxType::SStx => 1,
        TxType::SSGen => 2,
        TxType::SSRtx => 3,
        TxType::TAdd => 4,
        TxType::TSpend => 5,
        TxType::TreasuryBase => 6,
    }
}

pub(super) fn tx_summary_value(s: &TransactionSummary) -> Value {
    let inputs: Vec<Value> = s
        .my_inputs
        .iter()
        .map(|i| {
            json!({
                "index": i.index,
                "prev_account": i.previous_account,
                "prev_amount": i.previous_amount.0,
            })
        })
        .collect();
    let outputs: Vec<Value> = s
        .my_outputs
        .iter()
        .map(|o| {
            json!({
                "index": o.index,
                "account": o.account,
                "internal": o.internal,
                "amount": o.amount.0,
                "address": o.address.as_ref().map_or_else(String::new, ToString::to_string),
                "script": hex(&o.output_script),
            })
        })
        .collect();
    json!({
        "hash": hs(&Hash32(s.hash.0)),
        "tx": hex(&s.transaction),
        "inputs": inputs,
        "outputs": outputs,
        "fee": s.fee.0,
        "timestamp": s.timestamp,
        "type": tx_summary_type_name(s.tx_type),
    })
}

fn ticket_summary_value(s: &TicketSummary) -> Value {
    json!({
        "ticket": tx_summary_value(&s.ticket),
        "spender": s.spender.as_ref().map(tx_summary_value),
        "status": s.status.as_str(),
    })
}

fn header_hex(h: Option<&BlockHeader>) -> Value {
    match h {
        None => Value::Null,
        Some(hdr) => json!(hex(&hdr.serialize())),
    }
}

fn list_tx_value(r: &ListTransactionsResult) -> Value {
    json!({
        "account": String::from_utf8_lossy(&r.account),
        "address": r.address,
        "amount": r.amount.0,
        "block_hash": r.block_hash.map_or_else(String::new, |h| hs(&Hash32(h.0))),
        "block_time": r.block_time,
        "category": r.category,
        "confirmations": r.confirmations,
        "fee": r.fee.map(|a| a.0),
        "generated": r.generated,
        "time": r.time,
        "time_received": r.time_received,
        "txid": hs(&Hash32(r.txid.0)),
        "vout": r.vout,
        "tx_type": r.tx_type.as_str(),
    })
}

fn list_tx_slice_value(xs: &[ListTransactionsResult]) -> Value {
    Value::Array(xs.iter().map(list_tx_value).collect())
}

fn i32_arg(a: &Args<'_>, key: &str) -> Result<i32, String> {
    i32::try_from(a.i64(key)?).map_err(|_| fault(format!("{}: {key} must be an int32", a.op)))
}

impl Runner {
    fn opt_block_id(&self, a: &Args<'_>, key: &str) -> Result<Option<BlockIdentifier>, String> {
        if !a.has(key) {
            return Ok(None);
        }
        let v = a.value(key)?;
        if v.is_null() {
            return Ok(None);
        }
        let what = format!("{} {key}", a.op);
        let obj = v
            .as_object()
            .ok_or_else(|| fault(format!("{what}: bad block identifier")))?;
        for k in obj.keys() {
            if k != "height" && k != "hash" {
                return Err(fault(format!("{what}: unknown block identifier field {k}")));
            }
        }
        let has_h = obj.get("height").is_some_and(|x| !x.is_null());
        let has_hash = obj.get("hash").is_some_and(|x| !x.is_null());
        if has_h == has_hash {
            return Err(fault(format!(
                "{what}: block identifier needs exactly one of height, hash"
            )));
        }
        if has_h {
            let h = obj["height"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| fault(format!("{what}: height must be an int32")))?;
            Ok(Some(BlockIdentifier::from_height(h)))
        } else {
            let h = self.hash_ref(&obj["hash"], &what)?;
            Ok(Some(BlockIdentifier::from_hash(Hash(h.0))))
        }
    }

    /// Runs one wallet query operation.
    pub(super) fn query_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let res = match a.op {
            "wallet.accounts" => {
                a.check(&[])?;
                self.wallet().accounts().map(|r| {
                    let accts: Vec<Value> = r
                        .accounts
                        .iter()
                        .map(|acc| {
                            json!({
                                "number": acc.properties.account_number,
                                "name": String::from_utf8_lossy(&acc.properties.account_name),
                                "type": acc.properties.account_type,
                                "last_used_ext": acc.properties.last_used_external_index,
                                "last_used_int": acc.properties.last_used_internal_index,
                                "last_ret_ext": acc.properties.last_returned_external_index,
                                "last_ret_int": acc.properties.last_returned_internal_index,
                                "imported_count": acc.properties.imported_key_count,
                                "encrypted": acc.properties.account_encrypted,
                                "unlocked": acc.properties.account_unlocked,
                                "total_balance": acc.total_balance.0,
                            })
                        })
                        .collect();
                    json!({
                        "accounts": accts,
                        "block_hash": hs(&Hash32(r.current_block_hash.0)),
                        "block_height": r.current_block_height,
                    })
                })
            }
            "wallet.account_balance" => {
                a.check(&["account", "minconf"])?;
                let acct = a.u32("account")?;
                let minconf = i32_arg(a, "minconf")?;
                self.wallet()
                    .account_balance(acct, minconf)
                    .map(|b| wallet_balances_value(&b))
            }
            "wallet.account_balances" => {
                a.check(&["minconf"])?;
                let minconf = i32_arg(a, "minconf")?;
                self.wallet()
                    .account_balances(minconf)
                    .map(|bs| Value::Array(bs.iter().map(wallet_balances_value).collect()))
            }
            "wallet.tx_block" => {
                a.check(&["tx"])?;
                let h = Hash(self.arg_hash(a, "tx")?.0);
                self.wallet()
                    .tx_block(&h)
                    .map(|(bh, height)| json!({"hash": hs(&Hash32(bh.0)), "height": height}))
            }
            "wallet.tx_confirms" => {
                a.check(&["tx"])?;
                let h = Hash(self.arg_hash(a, "tx")?.0);
                self.wallet().tx_confirms(&h).map(|c| json!(c))
            }
            "wallet.transaction_summary" => {
                a.check(&["tx"])?;
                let h = Hash(self.arg_hash(a, "tx")?.0);
                self.wallet().transaction_summary(&h).map(|(s, confs, bh)| {
                    json!({
                        "summary": tx_summary_value(&s),
                        "confirms": confs,
                        "block_hash": bh.map(|x| hs(&Hash32(x.0))),
                    })
                })
            }
            "wallet.get_transactions" => {
                a.check(&["start", "end"])?;
                let start = self.opt_block_id(a, "start")?;
                let end = self.opt_block_id(a, "end")?;
                let mut blocks = Vec::new();
                self.wallet()
                    .get_transactions(start, end, |b| {
                        let txs: Vec<Value> = b.transactions.iter().map(tx_summary_value).collect();
                        blocks.push(json!({
                            "header": header_hex(b.header.as_ref()),
                            "transactions": txs,
                        }));
                        Ok(false)
                    })
                    .map(|()| Value::Array(blocks))
            }
            "wallet.get_transactions_by_hashes" => {
                a.check(&["txs"])?;
                let items = a
                    .value("txs")?
                    .as_array()
                    .ok_or_else(|| fault(format!("{}: txs must be an array", a.op)))?;
                let mut hashes = Vec::with_capacity(items.len());
                for it in items {
                    let h = self.hash_ref(it, &format!("{} txs", a.op))?;
                    hashes.push(Hash(h.0));
                }
                let (txs, not_found, err) = self.wallet().get_transactions_by_hashes(&hashes);
                let tx_hex: Vec<Value> = txs.iter().map(|t| json!(hex(&t.serialize()))).collect();
                let nf: Vec<Value> = not_found.iter().map(|h| json!(hs(&Hash32(h.0)))).collect();
                let err_val = err.as_ref().map_or(Value::Null, error_value);
                Ok(json!({
                    "txs": tx_hex,
                    "not_found": nf,
                    "err": err_val,
                }))
            }
            "wallet.list_since_block" => {
                a.check(&["start", "end", "sync_height"])?;
                let start = i32_arg(a, "start")?;
                let end = i32_arg(a, "end")?;
                let sync_height = i32_arg(a, "sync_height")?;
                self.wallet()
                    .list_since_block(start, end, sync_height)
                    .map(|xs| list_tx_slice_value(&xs))
            }
            "wallet.list_transactions" => {
                a.check(&["from", "count"])?;
                let from = usize::try_from(a.i64("from")?)
                    .map_err(|_| fault(format!("{}: from must be non-negative", a.op)))?;
                let count = usize::try_from(a.i64("count")?)
                    .map_err(|_| fault(format!("{}: count must be non-negative", a.op)))?;
                self.wallet()
                    .list_transactions(from, count)
                    .map(|xs| list_tx_slice_value(&xs))
            }
            "wallet.list_all_transactions" => {
                a.check(&[])?;
                self.wallet()
                    .list_all_transactions()
                    .map(|xs| list_tx_slice_value(&xs))
            }
            "wallet.list_address_transactions" => {
                a.check(&["pk_hashes"])?;
                let arr = a
                    .value("pk_hashes")?
                    .as_array()
                    .ok_or_else(|| fault(format!("{}: pk_hashes must be an array", a.op)))?;
                let mut set: HashSet<[u8; 20]> = HashSet::with_capacity(arr.len());
                for it in arr {
                    let s = it.as_str().ok_or_else(|| {
                        fault(format!("{}: pk_hashes entry must be a string", a.op))
                    })?;
                    if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(fault(format!("{}: pk_hashes entry is not hex", a.op)));
                    }
                    let raw = unhex(s);
                    if let Ok(h20) = <[u8; 20]>::try_from(raw.as_slice()) {
                        set.insert(h20);
                    }
                }
                self.wallet()
                    .list_address_transactions(&set)
                    .map(|xs| list_tx_slice_value(&xs))
            }
            "wallet.list_transaction_details" => {
                a.check(&["tx"])?;
                let h = Hash(self.arg_hash(a, "tx")?.0);
                self.wallet()
                    .list_transaction_details(&h)
                    .map(|xs| list_tx_slice_value(&xs))
            }
            "wallet.spender" => {
                a.check(&["outpoint"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                self.wallet().spender(&op).map(|(tx, idx)| {
                    json!({
                        "tx": hex(&tx.serialize()),
                        "hash": hs(&Hash32(tx.tx_hash().0)),
                        "index": idx,
                    })
                })
            }
            "wallet.unmined_transactions" => {
                a.check(&[])?;
                self.wallet().unmined_transactions().map(|txs| {
                    let mut pos = std::collections::HashMap::with_capacity(txs.len());
                    for (i, t) in txs.iter().enumerate() {
                        pos.insert(t.tx_hash(), i);
                    }
                    let mut dep_ok = true;
                    for (i, t) in txs.iter().enumerate() {
                        for inp in &t.tx_in {
                            if let Some(&j) = pos.get(&inp.previous_out_point.hash)
                                && j > i
                            {
                                dep_ok = false;
                            }
                        }
                    }
                    let mut hashes: Vec<String> =
                        txs.iter().map(|t| hs(&Hash32(t.tx_hash().0))).collect();
                    hashes.sort();
                    json!({"dep_ok": dep_ok, "txs": hashes})
                })
            }
            "wallet.sorted_active_payment_addresses" => {
                a.check(&[])?;
                self.wallet()
                    .sorted_active_payment_addresses()
                    .map(|addrs| Value::Array(addrs.into_iter().map(Value::String).collect()))
            }
            "wallet.total_received_for_accounts" => {
                a.check(&["minconf"])?;
                let minconf = i32_arg(a, "minconf")?;
                self.wallet()
                    .total_received_for_accounts(minconf)
                    .map(|xs| {
                        Value::Array(
                            xs.iter()
                                .map(|item| {
                                    json!({
                                        "account": item.account_number,
                                        "name": String::from_utf8_lossy(&item.account_name),
                                        "total": item.total_received.0,
                                        "last_conf": item.last_confirmation,
                                    })
                                })
                                .collect(),
                        )
                    })
            }
            "wallet.total_received_for_addr" => {
                a.check(&["addr", "minconf"])?;
                let exact = a.value("addr")?.as_object().is_some_and(|o| o.len() == 3);
                let addr = match self.addr_ref(a, "addr")? {
                    AddrRef::Ready(addr) => Ok(addr),
                    AddrRef::Derived {
                        acct,
                        branch,
                        index,
                    } if exact => self
                        .wallet()
                        .address_at_idx(acct, branch, index)
                        .map(|x| x.address().clone()),
                    AddrRef::Derived { .. } => {
                        return Err(fault(format!(
                            "{} addr: a derived address needs a transaction",
                            a.op
                        )));
                    }
                };
                let minconf = i32_arg(a, "minconf")?;
                addr.and_then(|addr| self.wallet().total_received_for_addr(&addr, minconf))
                    .map(|amt| json!(amt.0))
            }
            "wallet.output_info" => {
                a.check(&["outpoint"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                self.wallet().output_info(&op).map(|info| {
                    json!({
                        "received": info.received,
                        "amount": info.amount.0,
                        "from_coinbase": info.from_coinbase,
                    })
                })
            }
            "wallet.unspent_output" => {
                a.check(&["outpoint", "include_mempool"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                let include_mempool = a
                    .value("include_mempool")?
                    .as_bool()
                    .ok_or_else(|| fault(format!("{}: include_mempool must be a boolean", a.op)))?;
                self.wallet()
                    .unspent_output(&op, include_mempool)
                    .map(|c| credit_value(&c))
            }
            "wallet.list_unspent" => {
                a.check(&["minconf", "maxconf", "addresses", "account"])?;
                let minconf = i32_arg(a, "minconf")?;
                let maxconf = i32_arg(a, "maxconf")?;
                let mut addrs = HashSet::new();
                if a.has("addresses") {
                    let arr = a
                        .value("addresses")?
                        .as_array()
                        .ok_or_else(|| fault(format!("{}: addresses must be an array", a.op)))?;
                    for it in arr {
                        let s = it.as_str().ok_or_else(|| {
                            fault(format!("{}: addresses entry must be a string", a.op))
                        })?;
                        addrs.insert(s.to_owned());
                    }
                }
                let acct = if a.has("account") {
                    a.str("account")?.to_owned()
                } else {
                    String::new()
                };
                self.wallet()
                    .list_unspent(minconf, maxconf, &addrs, acct.as_bytes())
                    .map(|mut xs| {
                        // Canonical tie order matching Go's walletListUnspent.
                        xs.sort_by(|a, b| {
                            a.confirmations
                                .cmp(&b.confirmations)
                                .then_with(|| hs(&Hash32(a.txid.0)).cmp(&hs(&Hash32(b.txid.0))))
                                .then_with(|| b.vout.cmp(&a.vout))
                        });
                        Value::Array(
                            xs.iter()
                                .map(|u| {
                                    json!({
                                        "txid": hs(&Hash32(u.txid.0)),
                                        "vout": u.vout,
                                        "tree": u.tree,
                                        "tx_type": tx_type_int(u.tx_type),
                                        "address": u.address,
                                        "account": String::from_utf8_lossy(&u.account),
                                        "script_pubkey": hex(&u.script_pub_key),
                                        "redeem_script": hex(&u.redeem_script),
                                        "amount": u.amount.0,
                                        "confirmations": u.confirmations,
                                        "spendable": u.spendable,
                                    })
                                })
                                .collect(),
                        )
                    })
            }
            "wallet.get_ticket_info" => {
                a.check(&["tx"])?;
                let h = Hash(self.arg_hash(a, "tx")?.0);
                self.wallet().get_ticket_info(&h).map(|(s, hdr)| {
                    json!({
                        "summary": ticket_summary_value(&s),
                        "header": header_hex(hdr.as_ref()),
                    })
                })
            }
            "wallet.get_tickets" => {
                a.check(&["start", "end"])?;
                let start = self.opt_block_id(a, "start")?;
                let end = self.opt_block_id(a, "end")?;
                let mut blocks = Vec::new();
                self.wallet()
                    .get_tickets(start, end, |tix, hdr| {
                        let items: Vec<Value> = tix.iter().map(ticket_summary_value).collect();
                        blocks.push(json!({
                            "header": header_hex(hdr.as_ref()),
                            "tickets": items,
                        }));
                        Ok(false)
                    })
                    .map(|()| Value::Array(blocks))
            }
            "wallet.for_unspent_unexpired_tickets" => {
                a.check(&[])?;
                let mut hashes = Vec::new();
                self.wallet()
                    .for_unspent_unexpired_tickets(|h| {
                        hashes.push(json!(hs(&Hash32(h.0))));
                        Ok(())
                    })
                    .map(|()| Value::Array(hashes))
            }
            "wallet.stake_info" => {
                a.check(&[])?;
                self.wallet().stake_info().map(|s| {
                    json!({
                        "block_height": s.block_height,
                        "total_subsidy": s.total_subsidy.0,
                        "sdiff": s.sdiff.0,
                        "own_mempool_tix": s.own_mempool_tix,
                        "unspent": s.unspent,
                        "voted": s.voted,
                        "revoked": s.revoked,
                        "unspent_expired": s.unspent_expired,
                        "pool_size": s.pool_size,
                        "all_mempool_tix": s.all_mempool_tix,
                        "immature": s.immature,
                        "live": s.live,
                        "missed": s.missed,
                        "expired": s.expired,
                    })
                })
            }
            other => return Err(fault(format!("{other} is not a query operation"))),
        };
        Ok(res)
    }
}
