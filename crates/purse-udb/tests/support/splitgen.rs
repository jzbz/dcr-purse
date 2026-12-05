// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated scripts of the wallet's individual split transactions
//! ([`generate_wallet_split`]; ADR-0002, addendum "The wallet's individual
//! split transactions"), and the statement of OQ4 (b) in them
//! ([`Oq4b`]).
//!
//! Each script makes a wallet from a seed with two more accounts and an
//! imported private key, mines a transaction crediting at least four drawn
//! amounts to account 0 and some to the others, and records an unmined one
//! crediting more (eligible at no confirmations only); for three ids in
//! four it marks the tip processed, so that the splits' `watchHDAddrs`
//! runs past its rescan point check. One or two wallet sessions follow,
//! each opened with a drawn gap limit (3 to 12, small enough for the wrap
//! policy to be reached), relay fee and high-fee allowance. The first has
//! the recording backend and is unlocked, and starts with a queued publish
//! failure and a small split of account 0, then a signed split of account
//! 0 with a count of 0 and its change to account 2, so that every script
//! has a split that fails at its publish and one that succeeds without
//! marking anything of its source's internal branch used; the second has
//! no backend for one id in two and stays locked for one in three (always
//! on a network other than simnet, whose scrypt parameters make an unlock
//! slow).
//!
//! Each session runs drawn operations of [`SPLIT_GEN_OPS`]. A split draws
//! its count (−1 to 12, sometimes 60), its source account (account 0 most
//! often, the others, the imported account, one that does not exist), its
//! change account (the source's for half of them), `minconf` 0, 1 or 2,
//! `dont_sign_tx` for one in three, a ticket price or a per-ticket amount
//! (from 0 atoms to more than the wallet holds) and, for most, a stream
//! key; without one it draws from where the last operation left the
//! stream. A `wallet.branch_next_indexes` of the source account (and of
//! the effective change account when it differs) precedes and follows
//! each.
//!
//! Not drawn: output totals (the count times the per-ticket amount, an
//! `int64` that wraps) within a transaction's fee of `math.MaxInt64`, or
//! of exactly `math.MinInt64`, for which dcrwallet's authoring loop never
//! ends (QK-0744, QK-0753; the largest total drawn is about 3,000 DCR, and
//! the hand-written scripts run two amounts of `math.MaxInt64`, which wrap
//! to −2 atoms), a failing filter load (with more than one account, which
//! of `watchHDAddrs`' loads fails follows Go's map order; the hand-written
//! script of one account runs it), and the signing and publishing of an
//! unsigned split (hand-written too).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, lengths and generator sizes"
)]

use purse_testutil::serde_json::{Value, json};
use purse_testutil::{SplitMix64, hex};

use super::walletgen::WALLET_GEN_NETWORKS;

/// The session operations the generator draws from, weighted by
/// repetition (`wallet.open`, `wallet.unlock` and `wallet.close` frame each
/// session).
pub const SPLIT_GEN_OPS: &[&str] = &[
    "wallet.individual_split",
    "wallet.individual_split",
    "wallet.individual_split",
    "wallet.individual_split",
    "wallet.backend_fail_publish",
    "wallet.set_relay_fee",
    "wallet.lock_outpoint",
    "wallet.unlock_outpoint",
    "wallet.locked_outpoints",
    "wallet.new_internal_address",
];

/// The imported account's number.
const IMPORTED: u64 = 0x7fff_ffff;
/// The relay fees a session draws, atoms per kB.
const FEES: [i64; 4] = [0, 1_000, 10_000, 100_000];

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

/// One drawn split, between two reads of its source account's cursors.
fn split(rng: &mut SplitMix64, ops: &mut Vec<Value>) {
    let source = match rng.below(12) {
        0..=6 => 0,
        7 | 8 => 1,
        9 => 2,
        10 => IMPORTED,
        _ => 9,
    };
    let count = match rng.below(20) {
        0 => -1,
        1 => 0,
        2 => 60,
        n => i64::try_from(1 + n % 12).expect("small"),
    };
    let mut o = json!({"op": "wallet.individual_split", "count": count, "source_account": source,
                       "minconf": *pick(rng, &[0, 1, 1, 1, 2])});
    let change_opt = (rng.below(2) == 0).then(|| *pick(rng, &[0, 1, 2, 2, IMPORTED, 9]));
    if let Some(c) = change_opt {
        o["change_account"] = json!(c);
    }
    let eff_change = match change_opt {
        Some(IMPORTED) => 0,
        Some(c) => c,
        None => source,
    };
    if rng.below(3) == 0 {
        o["dont_sign_tx"] = json!(true);
    }
    let amount = match rng.below(16) {
        0 => 0,
        1 => 1 + rng.below(6_000),
        2 => 5_000_000_000,
        _ => 10_000 + rng.below(20_000_000),
    };
    if rng.below(2) == 0 {
        o["ticket_price"] = json!(amount);
    } else {
        o["needed"] = json!(amount);
    }
    if rng.below(5) != 0 {
        o["rand"] = json!(hex(&rng.bytes(32)));
    }
    if eff_change != source {
        ops.push(json!({"op": "wallet.branch_next_indexes", "account": eff_change}));
    }
    ops.push(json!({"op": "wallet.branch_next_indexes", "account": source}));
    ops.push(o);
    if eff_change != source {
        ops.push(json!({"op": "wallet.branch_next_indexes", "account": eff_change}));
    }
    ops.push(json!({"op": "wallet.branch_next_indexes", "account": source}));
}

/// A generated script of the individual split transactions (see the
/// module's documentation), OQ4 (b) not yet stated.
pub fn generate_wallet_split(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let mut ops = vec![
        json!({"op": "mgr.unlock", "pass": "private"}),
        json!({"op": "mgr.new_account", "name": "second"}),
        json!({"op": "mgr.new_account", "name": "third"}),
        json!({"op": "mgr.import_private_key", "key": format!("{:064x}", 1), "label": "k1"}),
    ];
    let mut recorded = Vec::new();
    for acct in 0..3u64 {
        let ext = 1 + rng.below(6);
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": ext, "branch": 0}));
        recorded.push(ext);
    }
    ops.push(json!({"op": "mgr.lock"}));
    ops.push(json!({"op": "store.extend_main_chain", "label": "b1"}));
    let mut outs = Vec::new();
    let mut credits = Vec::new();
    for i in 0..5 + rng.below(6) {
        let acct = match i {
            0..=3 => 0,
            _ => *pick(rng, &[0, 1, 1, 2, IMPORTED]),
        };
        let value = 5_000_000 + rng.below(200_000_000);
        outs.push(if acct == IMPORTED {
            json!({"value": value, "pay": {"ref": "k1"}})
        } else {
            let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
            json!({"value": value, "pay": {"acct": acct, "branch": 0, "index": index}})
        });
        credits.push((i, acct, value));
    }
    let total: u64 = credits.iter().map(|c| c.2).sum();
    ops.push(json!({"op": "tx.build", "label": "fund",
                    "inputs": [{"prev": {"tx": "e4".repeat(32), "index": 0}, "value": total + 100_000}],
                    "outputs": outs}));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for (i, acct, _) in &credits {
        ops.push(json!({"op": "store.add_credit", "tx": "fund", "index": i, "account": acct, "block": "b1"}));
    }
    ops.push(json!({"op": "store.extend_main_chain", "label": "bt"}));
    if id % 4 != 3 {
        ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "bt"}));
    }
    let acct = rng.below(3);
    let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
    ops.push(json!({"op": "tx.build", "label": "ufund",
                    "inputs": [{"prev": {"tx": "e5".repeat(32), "index": 0}, "value": 400_000_000}],
                    "outputs": [{"value": 1_000_000 + rng.below(300_000_000),
                                 "pay": {"acct": acct, "branch": 0, "index": index}}]}));
    ops.push(json!({"op": "store.insert_mem_pool_tx", "tx": "ufund"}));
    ops.push(json!({"op": "store.add_credit", "tx": "ufund", "index": 0, "account": acct}));
    let sessions = 1 + rng.below(2);
    for s in 0..sessions {
        let recording = s == 0 || rng.below(2) == 0;
        let unlocked = s == 0 || (network == "simnet" && rng.below(3) != 0);
        let mut open = json!({"op": "wallet.open", "gap_limit": 3 + rng.below(10),
                              "relay_fee": *pick(rng, &FEES)});
        if recording {
            open["backend"] = json!("recording");
        }
        if rng.below(4) == 0 {
            open["allow_high_fees"] = json!(true);
        }
        ops.push(open);
        if unlocked {
            ops.push(json!({"op": "wallet.unlock", "pass": "private"}));
        }
        if s == 0 {
            ops.push(json!({"op": "wallet.backend_fail_publish", "kind": "Protocol", "text": "failure first"}));
            ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
            ops.push(
                json!({"op": "wallet.individual_split", "count": 1 + rng.below(3),
                            "source_account": 0, "minconf": 1,
                            "needed": 100_000 + rng.below(900_000), "rand": hex(&rng.bytes(32))}),
            );
            ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
            ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
            ops.push(
                json!({"op": "wallet.individual_split", "count": 0, "source_account": 0,
                            "change_account": 2, "minconf": 1, "needed": 100_000,
                            "rand": hex(&rng.bytes(32))}),
            );
            ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
        }
        for _ in 0..6 + rng.below(8) {
            let op = *pick(rng, SPLIT_GEN_OPS);
            match op {
                "wallet.individual_split" => split(rng, &mut ops),
                "wallet.backend_fail_publish" => ops.push(
                    json!({"op": op, "kind": pick(rng, &["Other", "Protocol", "NoPeers"]),
                           "text": format!("failure {s}")}),
                ),
                "wallet.set_relay_fee" => {
                    ops.push(json!({"op": op, "fee": *pick(rng, &FEES)}));
                }
                "wallet.lock_outpoint" | "wallet.unlock_outpoint" => {
                    let (i, _, _) = *pick(rng, &credits);
                    ops.push(json!({"op": op, "outpoint": {"tx": "fund", "index": i}}));
                }
                "wallet.new_internal_address" => {
                    let acct = rng.below(3);
                    ops.push(json!({"op": "wallet.branch_next_indexes", "account": acct}));
                    ops.push(
                        json!({"op": op, "account": acct, "policy": pick(rng, &["error", "wrap"])}),
                    );
                    ops.push(json!({"op": "wallet.branch_next_indexes", "account": acct}));
                }
                _ => ops.push(json!({"op": op})),
            }
        }
        if recording {
            ops.push(json!({"op": "wallet.backend_published"}));
            ops.push(json!({"op": "wallet.backend_filter_loads"}));
        }
        ops.push(json!({"op": "rt.checkpoint", "name": format!("s{s}")}));
        ops.push(json!({"op": "wallet.close"}));
    }
    ops.push(json!({"op": "store.unmined_tx_hashes"}));
    ops.push(json!({"op": "store.account_balances", "minconf": 0}));
    json!({
        "format": "purse-opscript 1",
        "name": format!("generated wallet splits {id}"),
        "setup": {"network": network, "seed": hex(&rng.bytes(32)), "pubpass": "public",
                  "privpass": "private", "rand": hex(&rng.bytes(32)), "clock": 1_796_500_000},
        "ops": ops,
    })
}

/// Whether a signed split can succeed and mark nothing of its source's
/// internal branch used: it builds no output, or outputs of 0 atoms, which
/// `processTransactionRecord` skips (`wallet/chainntfns.go:568`). A ticket
/// price of 0 counts too, although a relay fee above 0 makes its amount
/// positive: a split stated without need runs the same on both sides.
fn may_mark_nothing(op: &Value) -> bool {
    op["op"] == "wallet.individual_split"
        && op.get("dont_sign_tx").is_none()
        && (op["count"].as_i64().expect("count") <= 0
            || op.get("needed").is_some_and(|v| v == 0)
            || op.get("ticket_price").is_some_and(|v| v == 0))
}

/// OQ4 (b) and QK-0272 stated in the script, on both sides: dcr-purse's
/// `UpdateDB` raises its branch's last returned child with each issued
/// child, and writes the change address's row (with its last returned
/// child) when an unsigned split is authored, where Go does neither; a
/// `wallet.sync_last_returned_address` of the child brings Go's store up
/// to dcr-purse's. [`Oq4b::insert`] is the `insert` of
/// `runner::run_inserting`: the children are read from the run itself, and
/// the statements stand beside the `wallet.branch_next_indexes` that frame
/// each split and each issued address.
///
/// *After* an operation that issued its source account's next internal
/// child and whose record in the store does not mark that child used: an
/// issued address, and a split that failed or was left unsigned. (A signed
/// split that succeeded with an output to credit needs none: the split
/// address's used mark raises both sides' last returned child, before the
/// call's own filter load reads it.) When a succeeding unsigned split took
/// a change address, both the source child and the change child (whether
/// on the source account or on the effective change account) are stated:
/// `max(before, after - 1)` covers both on either side of a wrap, followed
/// by `after - 1` when `after - 1 < before` (or for every second
/// non-unsigned statement) to leave the cursor where the operation left
/// it.
///
/// *Before* a signed split that can succeed and mark nothing
/// ([`may_mark_nothing`]): its own `watchHDAddrs` loads the filter through
/// the last returned child plus the gap limit, one address more in
/// dcr-purse than in Go, inside the call, where a statement after it comes
/// too late for its record
/// (`a_signed_split_that_marks_nothing_watches_one_address_more` in
/// `tests/oracle.rs` shows that difference unstated). With `c` the next
/// child, the statements are of `c + 1`, which raises both sides' last
/// returned child to it, then of `c`, which puts the cursor of a branch
/// with a used address back to `c + 1`; a branch without one keeps its
/// cursor at `c` (QK-0256). The split address is then `c + 1` or `c`, or an
/// earlier child after a wrap: returned on both sides either way. Another
/// `wallet.branch_next_indexes` follows them.
#[derive(Default)]
pub struct Oq4b {
    /// The splits and issued addresses stated after they ran.
    pub after: usize,
    /// The splits stated before they ran.
    pub before: usize,
    /// Whether the next split is already stated.
    stated: bool,
}

impl Oq4b {
    /// The statements to run next, given the operations run so far, their
    /// records and the operation that would run next
    /// (`runner::Insert`).
    pub fn insert(
        &mut self,
        ops: &[Value],
        results: &[Value],
        next_op: Option<&Value>,
    ) -> Vec<Value> {
        let last = ops.len() - 1;
        if ops[last]["op"] != "wallet.branch_next_indexes" {
            return Vec::new();
        }
        let next = |k: usize| results[k]["ok"]["internal"].as_u64();
        let sync = |account: &Value, child: u64| {
            json!({"op": "wallet.sync_last_returned_address", "account": account,
                   "branch": 1, "child": child})
        };
        if let Some(op) = next_op.filter(|o| may_mark_nothing(o)) {
            let account = &op["source_account"];
            assert_eq!(&ops[last]["account"], account, "the split's cursors");
            return match next(last) {
                Some(c) if !self.stated => {
                    self.stated = true;
                    self.before += 1;
                    vec![sync(account, c + 1), sync(account, c), ops[last].clone()]
                }
                _ => Vec::new(),
            };
        }
        // Look back past an optional `branch_next_indexes` for a distinct
        // effective change account: when `eff_change != source`, the
        // sequence is `[idx(chg), idx(src), split, idx(chg), idx(src)]`,
        // so wait until `idx(src)` runs before emitting any statements.
        let (p, has_distinct_change) = match last.checked_sub(1) {
            Some(i) if ops[i]["op"] == "wallet.individual_split" => {
                if next_op.is_some_and(|n| n["op"] == "wallet.branch_next_indexes")
                    && ops[last]["account"] != ops[i]["source_account"]
                {
                    return Vec::new();
                }
                (i, false)
            }
            Some(i) if ops[i]["op"] == "wallet.new_internal_address" => (i, false),
            Some(i)
                if ops[i]["op"] == "wallet.branch_next_indexes"
                    && i >= 1
                    && ops[i - 1]["op"] == "wallet.individual_split"
                    && ops[last]["account"] == ops[i - 1]["source_account"] =>
            {
                (i - 1, true)
            }
            _ => return Vec::new(),
        };
        let op = &ops[p];
        let account = match op["op"].as_str() {
            Some("wallet.individual_split") => &op["source_account"],
            Some("wallet.new_internal_address") => &op["account"],
            _ => return Vec::new(),
        };
        if std::mem::take(&mut self.stated) {
            return Vec::new();
        }
        // Every signed split left to this point builds an output, and one
        // of more than 0 atoms.
        let unsigned_ok = op["op"] == "wallet.individual_split"
            && results[p].get("ok").is_some()
            && op.get("dont_sign_tx").is_some();
        let credited = op["op"] == "wallet.individual_split"
            && results[p].get("ok").is_some()
            && op.get("dont_sign_tx").is_none();
        assert!(
            !credited || results[p]["ok"]["needed"].as_i64().is_some_and(|v| v > 0),
            "a signed split that marks nothing and was not stated: {op}"
        );
        let mut out = Vec::new();
        if let (Some(before), Some(after)) = (next(p - 1), next(last))
            && before != after
            && !credited
        {
            self.after += 1;
            if unsigned_ok {
                let high = before.max(after.saturating_sub(1));
                out.push(sync(account, high));
                if after > 0 && after - 1 < high {
                    out.push(sync(account, after - 1));
                }
            } else if self.after.is_multiple_of(2) {
                out.push(sync(account, before));
                out.push(sync(account, after - 1));
            } else {
                out.push(sync(account, before));
            }
        }
        // QK-0272: when a succeeding unsigned split took a change address
        // on another account, state that account's change child too.
        if unsigned_ok && has_distinct_change {
            let change_acct = &ops[p + 1]["account"];
            if let (Some(c_before), Some(c_after)) = (next(p - 2), next(p + 1))
                && c_before != c_after
            {
                let high = c_before.max(c_after.saturating_sub(1));
                out.push(sync(change_acct, high));
                if c_after > 0 && c_after - 1 < high {
                    out.push(sync(change_acct, c_after - 1));
                }
            }
        }
        out
    }
}

/// How a run's splits ended.
#[derive(Clone, Copy, Debug, Default)]
pub struct SplitOutcomes {
    /// Succeeded, signed.
    pub signed: usize,
    /// Those of the signed ones that built no output to credit: a count of
    /// 0 or below, or outputs of 0 atoms.
    pub nothing_marked: usize,
    /// Succeeded with `dont_sign_tx`.
    pub unsigned: usize,
    /// Failed at a queued publish failure.
    pub failed_publish: usize,
}

/// How the splits of a run's records ended.
pub fn split_outcomes(script: &Value, results: &[Value]) -> SplitOutcomes {
    let mut n = SplitOutcomes::default();
    for (o, r) in script["ops"].as_array().expect("ops").iter().zip(results) {
        if o["op"] != "wallet.individual_split" {
            continue;
        }
        if let Some(ok) = r.get("ok") {
            if o.get("dont_sign_tx").is_some() {
                n.unsigned += 1;
            } else {
                n.signed += 1;
                if ok["outindexes"] == json!([]) || ok["needed"] == 0 {
                    n.nothing_marked += 1;
                }
            }
        } else if r["err"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("failure "))
        {
            n.failed_publish += 1;
        }
    }
    n
}
