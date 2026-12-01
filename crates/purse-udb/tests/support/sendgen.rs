// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated scripts of the wallet's transaction creation and sends
//! ([`generate_wallet_send`]; ADR-0002, addendum "The wallet's transaction
//! creation and sends").
//!
//! Each script makes a wallet from a seed with a drawn second account and
//! an imported private key, records a drawn range of each BIP0044
//! account's external addresses, mines a transaction crediting drawn
//! amounts to drawn children of the accounts and to the imported key, and
//! records an unmined one crediting more (eligible at no confirmations
//! only); for three ids in four it marks the tip processed, so that the
//! sends' `watchHDAddrs` runs past its rescan point check. Before the
//! session it builds, for `wallet.publish_transaction`, a foreign
//! transaction, an unsigned spend of one of the mined credits, and the two
//! transactions that only `isRelevantTx`'s other branches make relevant
//! (`wallet/wallet.go:4952-4984`): one whose signature script's final push
//! is a 1-of-1 multisig script imported before the session
//! (`mgr.import_script`), and one from a foreign input paying a drawn
//! recorded address.
//!
//! One or two wallet sessions follow, each opened with a drawn gap limit
//! (3 to 20), relay fee (0, 1,000, 10,000 or 100,000 atoms per kB) and
//! high-fee allowance, with the recording backend for three sessions in
//! four, and unlocked for most of them (one `wallet.unlock` at most on a
//! network other than simnet, whose scrypt parameters make it slow). Each
//! session runs drawn operations of [`SEND_GEN_OPS`]: sends and treasury
//! sends of one to three outputs (values from the dust boundary of the
//! session's relay fee to more than the wallet holds, negative ones, foreign
//! P2PKH and P2SH scripts and the wallet's own children) from account 0,
//! the second account, the imported account and an account that does not
//! exist, with drawn change accounts and `minconf` 0, 1 or 2, each under a
//! drawn `rand` key; `NewUnsignedTransaction` with a script or address
//! change source (never the wallet's own: its change row is OQ4 (b)'s,
//! which the hand-written scripts state) and either algorithm; queued
//! publish failures; the published transactions; relay fee changes; the
//! publishing of the transactions built before the session; abandons and
//! publication marks of the funding transactions, of some of the
//! transactions built before the session and of a hash the wallet does not
//! hold; outpoint locks of the mined credits; and the branch
//! cursors and the lock set. The network is forced by the id, so every four
//! consecutive ids cover the four networks.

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
pub const SEND_GEN_OPS: &[&str] = &[
    "wallet.send_outputs",
    "wallet.send_outputs",
    "wallet.send_outputs",
    "wallet.send_outputs",
    "wallet.send_outputs_to_treasury",
    "wallet.new_unsigned_transaction",
    "wallet.new_unsigned_transaction",
    "wallet.backend_fail_publish",
    "wallet.backend_published",
    "wallet.set_relay_fee",
    "wallet.publish_transaction",
    "wallet.abandon_transaction",
    "wallet.set_published",
    "wallet.lock_outpoint",
    "wallet.branch_next_indexes",
    "wallet.locked_outpoints",
];

/// A foreign P2PKH script.
const FOREIGN: &str = "76a914abababababababababababababababababababab88ac";
/// A 1-of-1 multisig script of a foreign key, paid as P2SH.
const MS_FOREIGN: &str =
    "512102f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f951ae";
/// A 1-of-1 multisig script of private key 1's public key, imported as a
/// script.
const MS_K1: &str = "51210279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f8179851ae";
/// The imported account's number.
const IMPORTED: u64 = 0x7fff_ffff;
/// The relay fees a session draws, atoms per kB.
const FEES: [i64; 4] = [0, 1_000, 10_000, 100_000];

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

/// The smallest P2PKH output value that is not dust at `fee` atoms per kB
/// (`txrules.IsDustAmount`: 201 bytes for a 25-byte script, three times
/// the fee of that size).
fn dust_edge(fee: i64) -> i64 {
    (3 * 201 * fee + 999) / 1000
}

/// One drawn output.
fn output(rng: &mut SplitMix64, fee: i64, accounts: u64, recorded: &[u64]) -> Value {
    let value = match rng.below(30) {
        0 => dust_edge(fee) - 1,
        1 => dust_edge(fee),
        2 => -1 - i64::try_from(rng.below(1000)).expect("small"),
        3 => 5_000_000_000,
        _ => 10_000 + i64::try_from(rng.below(30_000_000)).expect("small"),
    };
    match rng.below(4) {
        0 => json!({"value": value, "pay": {"p2sh": MS_FOREIGN}}),
        1 => {
            let acct = rng.below(accounts);
            let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
            json!({"value": value, "pay": {"acct": acct, "branch": 0, "index": index}})
        }
        _ => json!({"value": value, "script": FOREIGN}),
    }
}

/// A drawn source account: account 0 most often, the second account when
/// there is one, the imported account, or account 9, which does not
/// exist.
fn source_account(rng: &mut SplitMix64, accounts: u64) -> u64 {
    match rng.below(10) {
        0..=5 => 0,
        6 | 7 => accounts - 1,
        8 => IMPORTED,
        _ => 9,
    }
}

/// A generated script of the transaction creation and sends (see the
/// module's documentation).
pub fn generate_wallet_send(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let seed = hex(&rng.bytes(32));
    let mut ops = Vec::new();
    let mut accounts = 1u64;
    ops.push(json!({"op": "mgr.unlock", "pass": "private"}));
    if rng.below(3) != 0 {
        ops.push(json!({"op": "mgr.new_account", "name": "second"}));
        accounts = 2;
    }
    ops.push(json!({"op": "mgr.import_private_key", "key": format!("{:064x}", 1), "label": "k1"}));
    ops.push(json!({"op": "mgr.import_script", "script": MS_K1, "label": "msk1"}));
    let mut recorded = Vec::new();
    for acct in 0..accounts {
        let ext = 2 + rng.below(8);
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": ext, "branch": 0}));
        recorded.push(ext);
    }
    ops.push(json!({"op": "mgr.lock"}));
    ops.push(json!({"op": "store.extend_main_chain", "label": "b1"}));
    let mut fund_outs = Vec::new();
    let mut credits = Vec::new();
    for i in 0..3 + rng.below(5) {
        let value = 1_000_000 + rng.below(200_000_000);
        if rng.below(6) == 0 {
            fund_outs.push(json!({"value": value, "pay": {"ref": "k1"}}));
            credits.push((i, IMPORTED, value));
        } else {
            let acct = rng.below(accounts);
            let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
            fund_outs
                .push(json!({"value": value, "pay": {"acct": acct, "branch": 0, "index": index}}));
            credits.push((i, acct, value));
        }
    }
    let total: u64 = credits.iter().map(|c| c.2).sum();
    ops.push(json!({"op": "tx.build", "label": "fund",
                    "inputs": [{"prev": {"tx": "e0".repeat(32), "index": 0}, "value": total + 100_000}],
                    "outputs": fund_outs}));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for (i, acct, _) in &credits {
        ops.push(json!({"op": "store.add_credit", "tx": "fund", "index": i, "account": acct, "block": "b1"}));
    }
    for _ in 0..rng.below(3) {
        ops.push(json!({"op": "store.extend_main_chain", "count": 1}));
    }
    ops.push(json!({"op": "store.extend_main_chain", "label": "bt"}));
    if id % 4 != 3 {
        ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "bt"}));
    }
    let mut ufund_outs = Vec::new();
    let mut ucredits = Vec::new();
    for i in 0..1 + rng.below(3) {
        let acct = rng.below(accounts);
        let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
        ufund_outs.push(json!({"value": 500_000 + rng.below(50_000_000),
                               "pay": {"acct": acct, "branch": 0, "index": index}}));
        ucredits.push((i, acct));
    }
    ops.push(json!({"op": "tx.build", "label": "ufund",
                    "inputs": [{"prev": {"tx": "e1".repeat(32), "index": 0}, "value": 60_000_000u64 * 3}],
                    "outputs": ufund_outs}));
    ops.push(json!({"op": "store.insert_mem_pool_tx", "tx": "ufund"}));
    for (i, acct) in &ucredits {
        ops.push(json!({"op": "store.add_credit", "tx": "ufund", "index": i, "account": acct}));
    }
    ops.push(json!({"op": "tx.build", "label": "foreign",
                    "inputs": [{"prev": {"tx": "e2".repeat(32), "index": 0}, "value": 70_000}],
                    "outputs": [{"value": 60_000, "script": FOREIGN}]}));
    let (spent, _, spent_value) = *pick(rng, &credits);
    ops.push(json!({"op": "tx.build", "label": "spend",
                    "inputs": [{"prev": {"tx": "fund", "index": spent}, "value": spent_value}],
                    "outputs": [{"value": spent_value - 10_000, "script": FOREIGN}]}));
    // OP_0 and a push of the imported script (37 bytes, OP_DATA_37).
    ops.push(json!({"op": "tx.build", "label": "rsonly",
                    "inputs": [{"prev": {"tx": "e3".repeat(32), "index": 0}, "value": 80_000,
                                "script": format!("0025{MS_K1}")}],
                    "outputs": [{"value": 70_000, "script": FOREIGN}]}));
    let acct = rng.below(accounts);
    let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
    ops.push(json!({"op": "tx.build", "label": "outpay",
                    "inputs": [{"prev": {"tx": "e3".repeat(32), "index": 1}, "value": 80_000}],
                    "outputs": [{"value": 70_000, "pay": {"acct": acct, "branch": 0, "index": index}}]}));
    let mut unlocks = 0;
    let sessions = 1 + rng.below(2);
    for s in 0..sessions {
        let recording = rng.below(4) != 0;
        let mut fee = *pick(rng, &FEES);
        let mut open =
            json!({"op": "wallet.open", "gap_limit": 3 + rng.below(18), "relay_fee": fee});
        if recording {
            open["backend"] = json!("recording");
        }
        if rng.below(4) == 0 {
            open["allow_high_fees"] = json!(true);
        }
        ops.push(open);
        if rng.below(6) != 0 && (network == "simnet" || unlocks == 0) {
            ops.push(json!({"op": "wallet.unlock", "pass": "private"}));
            unlocks += 1;
        }
        for _ in 0..8 + rng.below(16) {
            let op = *pick(rng, SEND_GEN_OPS);
            let key = hex(&rng.bytes(32));
            match op {
                "wallet.send_outputs" | "wallet.send_outputs_to_treasury" => {
                    let n = 1 + rng.below(3);
                    let outputs: Vec<Value> = (0..n)
                        .map(|_| {
                            if op == "wallet.send_outputs_to_treasury" {
                                json!({"value": 10_000 + rng.below(20_000_000), "script": "c1"})
                            } else {
                                output(rng, fee, accounts, &recorded)
                            }
                        })
                        .collect();
                    let mut o = json!({"op": op, "outputs": outputs,
                                       "account": source_account(rng, accounts),
                                       "minconf": *pick(rng, &[0, 0, 0, 1, 2]), "rand": key});
                    if rng.below(4) == 0 {
                        o["change_account"] = json!(source_account(rng, accounts));
                    }
                    ops.push(o);
                }
                "wallet.new_unsigned_transaction" => {
                    let n = rng.below(3);
                    let outputs: Vec<Value> = (0..n)
                        .map(|_| output(rng, fee, accounts, &recorded))
                        .collect();
                    let mut o = json!({"op": op, "outputs": outputs,
                                       "relay_fee": *pick(rng, &FEES),
                                       "account": source_account(rng, accounts),
                                       "minconf": rng.below(3), "rand": key});
                    if rng.below(2) == 0 {
                        o["algo"] = json!("all");
                    }
                    if rng.below(2) == 0 {
                        o["change"] = json!("script");
                        o["change_script"] = json!(FOREIGN);
                    } else {
                        let acct = rng.below(accounts);
                        o["change"] = json!("address");
                        o["change_addr"] =
                            json!({"acct": acct, "branch": 1, "index": rng.below(4)});
                    }
                    ops.push(o);
                }
                "wallet.backend_fail_publish" => {
                    ops.push(
                        json!({"op": op, "kind": pick(rng, &["Other", "Protocol", "NoPeers"]),
                                    "text": format!("failure {s}")}),
                    );
                }
                "wallet.set_relay_fee" => {
                    fee = *pick(rng, &FEES);
                    ops.push(json!({"op": op, "fee": fee}));
                }
                "wallet.publish_transaction" => {
                    ops.push(json!({"op": op, "tx": pick(rng, &["foreign", "spend", "rsonly", "outpay"])}));
                }
                "wallet.abandon_transaction" => {
                    ops.push(json!({"op": op, "hash": pick(rng, &["ufund", "fund", "spend", "foreign", "outpay"])}));
                }
                "wallet.set_published" => {
                    ops.push(
                        json!({"op": op, "hash": pick(rng, &["ufund", "spend", "foreign"]),
                                    "published": rng.below(2) == 0}),
                    );
                }
                "wallet.lock_outpoint" => {
                    let (i, _, _) = *pick(rng, &credits);
                    ops.push(json!({"op": op, "outpoint": {"tx": "fund", "index": i}}));
                }
                "wallet.branch_next_indexes" => {
                    ops.push(json!({"op": op, "account": rng.below(accounts)}));
                }
                _ => ops.push(json!({"op": op})),
            }
        }
        ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
        ops.push(json!({"op": "wallet.locked_outpoints"}));
        if recording {
            ops.push(json!({"op": "wallet.backend_published"}));
            ops.push(json!({"op": "wallet.backend_filter_loads"}));
        }
        if s + 1 < sessions {
            ops.push(json!({"op": "rt.checkpoint", "name": format!("s{s}")}));
        }
        ops.push(json!({"op": "wallet.close"}));
    }
    ops.push(json!({"op": "store.unmined_tx_hashes"}));
    ops.push(json!({"op": "store.account_balances", "minconf": 0}));
    json!({
        "format": "purse-opscript 1",
        "name": format!("generated wallet sends {id}"),
        "setup": {"network": network, "seed": seed, "pubpass": "public", "privpass": "private",
                  "rand": hex(&rng.bytes(32)), "clock": 1_796_300_000},
        "ops": ops,
    })
}

/// The sends of a run's records that succeeded and those that failed at
/// the publish (an error of a kind a queued failure gives, `Protocol`,
/// `NoPeers` or `Other`, from a send that drew), counted across both send
/// operations.
pub fn send_outcomes(results: &[Value]) -> (usize, usize) {
    let mut ok = 0;
    let mut failed_publish = 0;
    for r in results {
        let op = r["op"].as_str().unwrap_or_default();
        if op != "wallet.send_outputs" && op != "wallet.send_outputs_to_treasury" {
            continue;
        }
        if r.get("ok").is_some() {
            ok += 1;
        } else if r["err"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("failure "))
        {
            failed_publish += 1;
        }
    }
    (ok, failed_publish)
}
