// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated scripts of the wallet's legacy multisig and consolidation
//! paths ([`generate_wallet_multisig`]; ADR-0002, addendum "The wallet's
//! multisig and consolidation paths"), and OQ5 (b) stated in them
//! ([`state_oq5b_in_script`]).
//!
//! Each script makes a wallet from a seed with a drawn second account and
//! an imported private key, records a drawn range of each BIP0044
//! account's external addresses, mines a transaction crediting six to
//! thirteen drawn amounts to drawn children of the accounts (the first
//! three to account 0) and to the imported key, and
//! for half the ids records an unmined one crediting more (eligible at no
//! confirmations only); it marks the tip processed and builds, for
//! `wallet.prepare_redeem_multisig_out_tx_output`, a transaction of one to
//! three foreign inputs and no output. One or two wallet sessions follow,
//! each opened with a drawn gap limit (3 to 12), relay fee and high-fee
//! allowance, with the recording backend for three sessions in four, and
//! unlocked for most of them (one `wallet.unlock` at most on a network
//! other than simnet). Each session runs drawn operations of
//! [`MS_GEN_OPS`]: multisig sends of one to three keys (the wallet's
//! children, private key 1's public key, foreign keys) with a drawn
//! threshold (now and then one the script refuses; never 0, and never a
//! key list longer than three, so never a script `AddMultisigOut` refuses,
//! QK-0807), amount (the network's fee allowance negated, 0, whose P2SH
//! output neither side credits, a small one, a usual one, more than the
//! wallet holds), source account (account 0, the second account, the
//! imported account at one confirmation, an account that does not exist)
//! and `minconf`, each under a drawn `rand` key and a label of its own;
//! consolidations of a drawn input count (0, 1, 2, 3, 10, 1000 or −1) from
//! a drawn account, to a change address, a child of the account or a
//! foreign P2SH address; fetches of outputs that are not multisig outputs;
//! the redeem helper on the transaction built before the session; queued
//! publish failures; relay fee changes; the branch cursors and the lock
//! set. A session left locked (one in six, and off simnet every session
//! after the one with the script's single `wallet.unlock`) runs them on a
//! locked wallet. No filter-load failure is drawn: Go's rollback of what
//! dcr-purse commits there (OQ7 (c)) is not something a later operation
//! of Go's restores, and
//! `a_failure_after_the_multisig_publish_commits_where_go_rolls_back`
//! (`tests/oracle.rs`) shows it. The network is forced by the id, so
//! every four consecutive ids cover the four networks.
//!
//! Script 0 opens with a session that is not drawn ([`coverage_session`]),
//! on an account of its own which no drawn operation names, funded by a
//! transaction of its own: every operation of [`MS_GEN_OPS`] runs, and a
//! multisig send of 0 atoms, a consolidation and a send that fails at its
//! publish have those outcomes at every seed, so that a run's coverage
//! does not depend on the draws. The session draws nothing from the
//! generator, so the drawn parts are what they are without it.
//!
//! A multisig send from the imported account is drawn at one confirmation
//! only: at none it could select the unmined P2SH outputs earlier sends
//! credited to that account, which `signP2PKHMsgTx` leaves unsigned (spec
//! 10 quirk 31), and Go's `AddTransaction`, which the statement runs,
//! refuses a transaction with an unsigned wallet input.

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
pub const MS_GEN_OPS: &[&str] = &[
    "wallet.create_multisig_tx",
    "wallet.create_multisig_tx",
    "wallet.create_multisig_tx",
    "wallet.create_multisig_tx",
    "wallet.create_multisig_tx",
    "wallet.create_multisig_tx",
    "wallet.consolidate",
    "wallet.consolidate",
    "wallet.consolidate",
    "wallet.fetch_p2sh_multisig_output",
    "wallet.prepare_redeem_multisig_out_tx_output",
    "wallet.backend_fail_publish",
    "wallet.set_relay_fee",
    "wallet.branch_next_indexes",
    "wallet.locked_outpoints",
];

/// A foreign P2PKH script.
const FOREIGN: &str = "76a914abababababababababababababababababababab88ac";
/// Private key 1's public key, imported as `k1`.
const K1_PUB: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
/// Foreign public keys (private keys 2 and 3).
const FOREIGN_PUBS: [&str; 2] = [
    "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5",
    "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9",
];
/// The imported account's number.
const IMPORTED: u64 = 0x7fff_ffff;
/// The relay fees a session draws, atoms per kB.
const FEES: [i64; 4] = [0, 1_000, 10_000, 100_000];

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

fn small(v: u64) -> i64 {
    i64::try_from(v).expect("small")
}

/// The multisig fee allowance of `network` (spec 10 quirk 26).
fn allowance(network: &str) -> i64 {
    if network == "mainnet" || network == "testnet3" {
        50_000_000
    } else {
        30_000
    }
}

/// The session script 0 opens with, which no draw decides (see the
/// module's documentation): `account` holds three mined outputs of 1 DCR
/// and nothing else. The 0-atom send takes one, the consolidation the
/// other two, and the send whose publish fails the first send's change, at
/// no confirmations.
pub fn coverage_session(account: u64) -> Vec<Value> {
    let send = |amount: i64, minconf: u64, key: &str, label: &str| {
        json!({"op": "wallet.create_multisig_tx", "account": account, "amount": amount,
               "pubkeys": [FOREIGN_PUBS[0], {"acct": account, "branch": 0, "index": 0}],
               "nrequired": 1, "minconf": minconf, "rand": key.repeat(32), "label": label})
    };
    vec![
        json!({"op": "wallet.open", "gap_limit": 10, "relay_fee": 10_000, "backend": "recording"}),
        json!({"op": "wallet.unlock", "pass": "private"}),
        json!({"op": "wallet.set_relay_fee", "fee": 1_000}),
        send(0, 1, "c1", "cover1"),
        json!({"op": "wallet.consolidate", "inputs": 10, "account": account}),
        json!({"op": "wallet.backend_fail_publish", "kind": "Other", "text": "failure cover"}),
        send(100_000, 0, "c2", "cover2"),
        json!({"op": "wallet.fetch_p2sh_multisig_output", "outpoint": {"tx": "cover", "index": 0}}),
        json!({"op": "wallet.prepare_redeem_multisig_out_tx_output", "tx": "rd",
               "amount": 100_000_000, "script": FOREIGN}),
        json!({"op": "wallet.branch_next_indexes", "account": account}),
        json!({"op": "wallet.locked_outpoints", "account": "*"}),
        json!({"op": "wallet.backend_published"}),
        json!({"op": "rt.checkpoint", "name": "cover"}),
        json!({"op": "wallet.close"}),
    ]
}

/// A generated script of the multisig and consolidation paths (see the
/// module's documentation).
pub fn generate_wallet_multisig(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let seed = hex(&rng.bytes(32));
    let mut ops = Vec::new();
    let mut accounts = 1u64;
    ops.push(json!({"op": "mgr.unlock", "pass": "private"}));
    if rng.below(3) != 0 {
        ops.push(json!({"op": "mgr.new_account", "name": "second"}));
        accounts = 2;
    }
    // Script 0's undrawn session has an account of its own.
    let cover = (id == 0).then_some(accounts);
    if cover.is_some() {
        ops.push(json!({"op": "mgr.new_account", "name": "cover"}));
    }
    ops.push(json!({"op": "mgr.import_private_key", "key": format!("{:064x}", 1), "label": "k1"}));
    let mut recorded = Vec::new();
    for acct in 0..accounts {
        let ext = 2 + rng.below(8);
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": ext, "branch": 0}));
        recorded.push(ext);
    }
    if let Some(acct) = cover {
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": 2, "branch": 0}));
    }
    ops.push(json!({"op": "mgr.lock"}));
    ops.push(json!({"op": "store.extend_main_chain", "label": "b1"}));
    let mut fund_outs = Vec::new();
    let mut credits = Vec::new();
    for i in 0..6 + rng.below(8) {
        let value = match rng.below(8) {
            0 => 1_000 + rng.below(5_000),
            _ => 1_000_000 + rng.below(400_000_000),
        };
        if i < 3 {
            // Account 0 holds three outputs or more, so that a
            // consolidation of it has inputs to take after the sends.
            let index = rng.below(recorded[0] + 1);
            fund_outs
                .push(json!({"value": value, "pay": {"acct": 0, "branch": 0, "index": index}}));
            credits.push((i, 0, value));
        } else if rng.below(6) == 0 {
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
                    "inputs": [{"prev": {"tx": "e5".repeat(32), "index": 0}, "value": total + 100_000}],
                    "outputs": fund_outs}));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for (i, acct, _) in &credits {
        ops.push(json!({"op": "store.add_credit", "tx": "fund", "index": i, "account": acct, "block": "b1"}));
    }
    if let Some(acct) = cover {
        let outs: Vec<Value> = (0..3)
            .map(|i| json!({"value": 100_000_000, "pay": {"acct": acct, "branch": 0, "index": i}}))
            .collect();
        ops.push(json!({"op": "tx.build", "label": "cover",
                        "inputs": [{"prev": {"tx": "e8".repeat(32), "index": 0}, "value": 300_100_000}],
                        "outputs": outs}));
        ops.push(json!({"op": "store.insert_mined_tx", "tx": "cover", "block": "b1"}));
        for i in 0..3 {
            ops.push(json!({"op": "store.add_credit", "tx": "cover", "index": i, "account": acct, "block": "b1"}));
        }
    }
    ops.push(json!({"op": "store.extend_main_chain", "label": "bt"}));
    ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "bt"}));
    if id.is_multiple_of(2) {
        let acct = rng.below(accounts);
        let index = rng.below(recorded[usize::try_from(acct).expect("small")] + 1);
        ops.push(json!({"op": "tx.build", "label": "ufund",
                        "inputs": [{"prev": {"tx": "e6".repeat(32), "index": 0}, "value": 300_000_000}],
                        "outputs": [{"value": 1_000_000 + rng.below(250_000_000),
                                     "pay": {"acct": acct, "branch": 0, "index": index}}]}));
        ops.push(json!({"op": "store.insert_mem_pool_tx", "tx": "ufund"}));
        ops.push(json!({"op": "store.add_credit", "tx": "ufund", "index": 0, "account": acct}));
    }
    let rd_inputs: Vec<Value> = (0..1 + rng.below(3))
        .map(|k| json!({"prev": {"tx": "e7".repeat(32), "index": k}, "value": 1_000_000}))
        .collect();
    ops.push(json!({"op": "tx.build", "label": "rd", "inputs": rd_inputs, "outputs": []}));
    if let Some(acct) = cover {
        ops.extend(coverage_session(acct));
    }
    let a = allowance(network);
    let mut labels = 0usize;
    let mut unlocks = 0;
    let sessions = 1 + rng.below(2);
    for s in 0..sessions {
        let recording = rng.below(4) != 0;
        let fee = *pick(rng, &FEES);
        let mut open =
            json!({"op": "wallet.open", "gap_limit": 3 + rng.below(10), "relay_fee": fee});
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
        for _ in 0..6 + rng.below(12) {
            let op = *pick(rng, MS_GEN_OPS);
            let key = hex(&rng.bytes(32));
            match op {
                "wallet.create_multisig_tx" => {
                    let n = 1 + rng.below(3);
                    let keys: Vec<Value> = (0..n)
                        .map(|_| match rng.below(5) {
                            0 => json!(K1_PUB),
                            1 => json!(*pick(rng, &FOREIGN_PUBS)),
                            _ => {
                                let acct = rng.below(accounts);
                                json!({"acct": acct, "branch": 0,
                                       "index": rng.below(recorded[usize::try_from(acct).expect("small")] + 3)})
                            }
                        })
                        .collect();
                    let nreq = match rng.below(12) {
                        0 => small(n) + 1,
                        1 => -1,
                        _ => 1 + small(rng.below(n)),
                    };
                    let amount = match rng.below(10) {
                        0 => -a,
                        1 => 1_000,
                        2 => 5_000_000_000,
                        3 | 4 => 0,
                        _ => 100_000 + small(rng.below(200_000_000)),
                    };
                    let (account, minconf) = match rng.below(10) {
                        0..=5 => (0, rng.below(2)),
                        6 | 7 => (accounts - 1, rng.below(2)),
                        8 => (IMPORTED, 1),
                        _ => (9, 1),
                    };
                    labels += 1;
                    ops.push(json!({"op": op, "account": account, "amount": amount,
                                    "pubkeys": keys, "nrequired": nreq, "minconf": minconf,
                                    "rand": key, "label": format!("ms{labels}")}));
                }
                "wallet.consolidate" => {
                    let inputs = *pick(rng, &[0i64, 1, 2, 3, 10, 10, 1000, -1]);
                    let account = match rng.below(8) {
                        0..=4 => 0,
                        5 => accounts - 1,
                        6 => IMPORTED,
                        _ => 9,
                    };
                    let mut o = json!({"op": op, "inputs": inputs, "account": account});
                    match rng.below(4) {
                        0 => {
                            let acct = rng.below(accounts);
                            o["address"] =
                                json!({"acct": acct, "branch": 0, "index": rng.below(3)});
                        }
                        1 => o["address"] = json!({"p2sh": "51"}),
                        _ => {}
                    }
                    if rng.below(2) == 0 {
                        o["rand"] = json!(key);
                    }
                    ops.push(o);
                }
                "wallet.fetch_p2sh_multisig_output" => {
                    let (i, _, _) = *pick(rng, &credits);
                    let tx = if rng.below(2) == 0 {
                        json!("fund")
                    } else {
                        json!(key)
                    };
                    ops.push(json!({"op": op, "outpoint": {"tx": tx, "index": i}}));
                }
                "wallet.prepare_redeem_multisig_out_tx_output" => {
                    let amount = match rng.below(4) {
                        0 => small(rng.below(5_000)),
                        _ => 10_000 + small(rng.below(500_000_000)),
                    };
                    let mut o = json!({"op": op, "tx": "rd", "amount": amount});
                    if rng.below(2) == 0 {
                        o["script"] = json!(FOREIGN);
                    } else {
                        let acct = rng.below(accounts);
                        o["pay"] = json!({"acct": acct, "branch": 0, "index": rng.below(3)});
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
                    ops.push(json!({"op": op, "fee": *pick(rng, &FEES)}));
                }
                "wallet.branch_next_indexes" => {
                    ops.push(json!({"op": op, "account": rng.below(accounts)}));
                }
                "wallet.locked_outpoints" => ops.push(json!({"op": op, "account": "*"})),
                _ => ops.push(json!({"op": op})),
            }
        }
        ops.push(json!({"op": "wallet.branch_next_indexes", "account": 0}));
        if recording {
            ops.push(json!({"op": "wallet.backend_published"}));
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
        "name": format!("generated wallet multisig {id}"),
        "setup": {"network": network, "seed": seed, "pubpass": "public", "privpass": "private",
                  "rand": hex(&rng.bytes(32)), "clock": 1_796_400_000},
        "ops": ops,
    })
}

/// `script` with OQ5 (b) stated in it, as the hand-written scripts state
/// it: right after each `wallet.create_multisig_tx` that succeeds, a
/// `wallet.add_transaction` of its labelled transaction (the transaction
/// coming back from the network: Go's `processTransactionRecord` records
/// it as dcr-purse's send did, and on both sides `AddTransaction`'s
/// `watchHDAddrs` refreshes the branch cursors from the used marks, which
/// later change addresses show). Which sends succeed is read from `run`, a
/// run of dcr-purse's runner, one send at a time from the first: each
/// insertion can change what the operations after it do, so the script is
/// run again after each one, and only the sends before the last insertion
/// are taken as settled. Returns the stated script and the number of
/// insertions.
pub fn state_oq5b_in_script(
    script: &Value,
    mut run: impl FnMut(&Value) -> Vec<Value>,
) -> (Value, usize) {
    let plain = script["ops"].as_array().expect("ops").clone();
    let mut after: Vec<usize> = Vec::new();
    loop {
        let mut ops = Vec::new();
        let mut index = Vec::new();
        for (p, op) in plain.iter().enumerate() {
            index.push(ops.len());
            ops.push(op.clone());
            if after.contains(&p) {
                ops.push(json!({"op": "wallet.add_transaction", "tx": op["label"]}));
            }
        }
        let mut stated = script.clone();
        stated["ops"] = Value::Array(ops);
        let results = run(&stated);
        let frontier = after.last().map_or(0, |p| p + 1);
        let next = (frontier..plain.len()).find(|&p| {
            plain[p]["op"] == "wallet.create_multisig_tx" && results[index[p]].get("ok").is_some()
        });
        match next {
            Some(p) => after.push(p),
            None => return (stated, after.len()),
        }
    }
}

/// The multisig sends of 0 atoms in `script` that succeeded in `results`.
pub fn zero_value_sends(script: &Value, results: &[Value]) -> usize {
    script["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .zip(results)
        .filter(|(o, r)| {
            o["op"] == "wallet.create_multisig_tx" && o["amount"] == 0 && r.get("ok").is_some()
        })
        .count()
}

/// The multisig sends and consolidations of a run's records that
/// succeeded, and the operations of either that failed at a queued publish
/// failure.
pub fn multisig_outcomes(results: &[Value]) -> (usize, usize, usize) {
    let (mut sent, mut consolidated, mut failed_publish) = (0, 0, 0);
    for r in results {
        let op = r["op"].as_str().unwrap_or_default();
        if op != "wallet.create_multisig_tx" && op != "wallet.consolidate" {
            continue;
        }
        if r.get("ok").is_some() {
            if op == "wallet.consolidate" {
                consolidated += 1;
            } else {
                sent += 1;
            }
        } else if r["err"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("failure "))
        {
            failed_publish += 1;
        }
    }
    (sent, consolidated, failed_publish)
}
