// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated scripts of the wallet's unmined record path
//! ([`generate_wallet_unmined`]; ADR-0002, addendum "The wallet's unmined
//! record path"): `wallet.add_transaction` over drawn transactions.
//!
//! Each script makes a wallet from a seed or, for every fifth id, from an
//! account extended public key, imports two keys (private keys on a
//! seed's wallet, public keys on a watching-only one), the 2-of-2
//! multisig script of both and a 1-of-2 multisig script of two foreign
//! keys, records a drawn range of addresses of each BIP0044 account's
//! branches, mines a transaction crediting some of them (signed spends of
//! those credits are possible on a seed's wallet) and one paying the
//! 2-of-2's P2SH address in four outputs that the store tracks as
//! multisig outputs with no credit, and, for three ids in four, marks the
//! tip processed, so that `watchHDAddrs`
//! runs past its rescan point check (the fourth leaves the rescan point
//! behind the tip, where it loads nothing). It then builds drawn
//! transactions before one wallet session, opened with a drawn gap limit,
//! with the recording backend for three ids in four, and with a first
//! watch (`wallet.load_active_data_filters`) for half of those.
//!
//! The transactions spend outpoints drawn from a small pool of foreign
//! ones (so double spends of an earlier unmined transaction's input
//! happen), credits of the mined transaction, three of the tracked
//! multisig outputs (with a multisig signature script of the 2-of-2, at
//! whichever input position the draw puts it, so `SpendMultisigOut`
//! records that index) and outputs of earlier drawn transactions; one
//! more transaction, recorded at a drawn point of the session, spends the
//! fourth tracked output at a drawn input past the first, after fresh
//! foreign inputs, so every script records a spender index above 0.
//! Another input may carry a
//! multisig signature script of a drawn script (one of an imported key,
//! both, a foreign one, the imported 2-of-2, a 2-of-3, or the imported
//! foreign one). Outputs pay drawn BIP0044 children (recorded or not, the
//! next one past the recorded range among them), the imported keys and
//! scripts, the drawn multisig scripts as P2SH (the imported foreign
//! script's, drawn on its own as well, credited with no multisig output,
//! as Go records one only for a script with a key the wallet holds),
//! bare multisig of both imported keys, foreign scripts, stake-tagged
//! scripts (BIP0044 children, and P2SH of the imported 2-of-2 or of a
//! drawn multisig script), zero values and null data; one transaction in
//! five is a ticket purchase paying and committing to drawn addresses
//! (the imported 2-of-2 among them). In the session, each
//! transaction is preceded by drawn outpoint locks of its inputs and, when
//! it spends the wallet's outputs on a seed's wallet, usually signed
//! first (`wallet.sign_transaction` with a label, after one
//! `wallet.unlock`), then recorded with `wallet.add_transaction`, signed
//! or not; earlier transactions are drawn again (duplicates), and the
//! lock set, the branch cursors and the backend's loads are read between
//! them. The session ends with every locked outpoint and the backend's
//! loads, and the store's unmined hashes, balances and the multisig
//! outputs of the tracked outpoints and of every P2SH output of a
//! recorded transaction are read after it ([`multisig_reads`] counts the
//! spender indexes above 0 and the foreign script's outputs given none).
//! The network is forced by the id, so every four consecutive ids cover
//! the four networks; a network other than simnet runs at most one
//! `wallet.unlock`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, lengths and generator sizes"
)]

use purse_testutil::serde_json::{Value, json};
use purse_testutil::{SplitMix64, hex};

use super::walletgen::WALLET_GEN_NETWORKS;

/// The compressed public keys of private keys 1 to 5. Keys 1 and 2 are
/// the wallet's imports; 3, 4 and 5 are foreign.
const KEYS: [&str; 5] = [
    "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
    "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5",
    "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9",
    "02e493dbf1c10d80f3581e4904930b1404cc6c13900ee0758474fa94abe8c4cd13",
    "022f8bde4d1a07209355b4a7250a5c5128e88b84bddc619ab7cba8d569b240efe4",
];

/// A foreign P2PKH script.
const FOREIGN: &str = "76a914abababababababababababababababababababab88ac";

/// A bare multisig script of `m` of `keys` (indexes into [`KEYS`]).
fn multisig(m: u8, keys: &[usize]) -> String {
    let mut s = format!("{:02x}", 0x50 + m);
    for k in keys {
        s.push_str("21");
        s.push_str(KEYS[*k]);
    }
    s.push_str(&format!("{:02x}ae", 0x50 + keys.len()));
    s
}

/// The multisig scripts a signature script or a P2SH output draws from:
/// the imported 2-of-2 (always first), one of key 1 and a foreign key,
/// one of key 2 and a foreign key, a foreign one, a 2-of-3, and the
/// imported foreign one ([`IMPORTED_FOREIGN`]).
fn scripts() -> Vec<String> {
    vec![
        multisig(2, &[0, 1]),
        multisig(1, &[0, 4]),
        multisig(1, &[3, 1]),
        multisig(1, &[3, 4]),
        multisig(2, &[0, 1, 4]),
        multisig(1, &[2, 4]),
    ]
}

/// The index in [`scripts`] of the imported 1-of-2 of keys 3 and 5, none
/// of them the wallet's: its P2SH address is the imported account's, so
/// an output paying it is credited, and it gets no multisig output
/// (`wallet/chainntfns.go:610-634`).
const IMPORTED_FOREIGN: usize = 5;

/// The number of mined multisig outputs the store tracks with no credit
/// that the drawn inputs spend; one more, the last, is kept for the
/// transaction that spends it at an input past the first.
const MSFUND_OUTS: u64 = 3;

/// A minimal push of the hex `data` (at most 255 bytes).
fn push(data: &str) -> String {
    let n = data.len() / 2;
    if n <= 75 {
        format!("{n:02x}{data}")
    } else {
        format!("4c{n:02x}{data}")
    }
}

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

/// One drawn output's JSON, and whether it pays a P2SH address (tagged
/// or not).
fn output(
    rng: &mut SplitMix64,
    accounts: u64,
    recorded: &[(u64, u64)],
    scripts: &[String],
) -> (Value, bool) {
    let value = 1000 + 100 * rng.below(50);
    let child = |rng: &mut SplitMix64, acct: u64, branch: u64| {
        let top = if branch == 0 {
            recorded[usize::try_from(acct).expect("small")].0
        } else {
            recorded[usize::try_from(acct).expect("small")].1
        };
        // Up to five past the recorded range: some outputs are owned only
        // after an earlier output's sync, some not at all.
        rng.below(top + 6)
    };
    match rng.below(15) {
        0..=4 => {
            let acct = rng.below(accounts);
            let branch = rng.below(2);
            let index = child(rng, acct, branch);
            (
                json!({"value": value, "pay": {"acct": acct, "branch": branch, "index": index}}),
                false,
            )
        }
        5 => (
            json!({"value": value, "pay": {"ref": pick(rng, &["k1", "k2"])}}),
            false,
        ),
        6 => (json!({"value": value, "pay": {"ref": "ms12"}}), true),
        7 => (
            json!({"value": value, "pay": {"p2sh": pick(rng, scripts)}}),
            true,
        ),
        8 => (
            json!({"value": value, "script": multisig(1, &[0, 1])}),
            false,
        ),
        9 => (json!({"value": value, "script": FOREIGN}), false),
        10 => {
            // Stake-tagged: a BIP0044 child, or a P2SH script (the imported
            // 2-of-2, whose keys the wallet holds, or a drawn one), which
            // `StakeSubScriptType` turns back into P2SH for
            // `AddMultisigOut` (`wallet/chainntfns.go:549-552`).
            let tag = pick(rng, &["sstxchange", "ssgen", "ssrtx"]);
            let (pay, p2sh) = match rng.below(4) {
                0 => (json!({"ref": "ms12"}), true),
                1 => (json!({"p2sh": pick(rng, scripts)}), true),
                _ => {
                    let acct = rng.below(accounts);
                    let index = child(rng, acct, 0);
                    (json!({"acct": acct, "branch": 0, "index": index}), false)
                }
            };
            (json!({"value": value, "pay": pay, "tag": tag}), p2sh)
        }
        11 => {
            let acct = rng.below(accounts);
            let index = child(rng, acct, 0);
            (
                json!({"value": 0, "pay": {"acct": acct, "branch": 0, "index": index}}),
                false,
            )
        }
        12 => (json!({"value": 0, "opreturn": hex(&rng.bytes(4))}), false),
        13 => (
            json!({"value": value, "pay": {"p2sh": scripts[IMPORTED_FOREIGN]}}),
            true,
        ),
        _ => (
            json!({"value": value, "pay": {"acct": 0, "branch": 0, "index": recorded[0].0 + 1}}),
            false,
        ),
    }
}

/// One drawn transaction.
struct Drawn {
    label: String,
    /// Its inputs' outpoints.
    outpoints: Vec<Value>,
    /// Whether it spends an output the wallet may hold.
    owned: bool,
    /// Its output count.
    outs: u64,
    /// The indexes of its P2SH outputs (tagged or not).
    p2sh_outs: Vec<u64>,
}

/// A generated unmined record script for `id` (see the module's
/// documentation).
pub fn generate_wallet_unmined(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let watching = id % 5 == 4;
    let seed = hex(&rng.bytes(32));
    let coin = match network {
        "mainnet" => 42,
        "simnet" => 115,
        _ => 1,
    };
    let scripts = scripts();
    let mut ops = Vec::new();
    let mut accounts = 1u64;
    if watching {
        ops.push(json!({"op": "mgr.import_public_key", "pubkey": KEYS[0], "label": "k1"}));
        ops.push(json!({"op": "mgr.import_public_key", "pubkey": KEYS[1], "label": "k2"}));
    } else {
        ops.push(json!({"op": "mgr.unlock", "pass": "private"}));
        if rng.below(2) == 0 {
            ops.push(json!({"op": "mgr.new_account", "name": "second"}));
            accounts = 2;
        }
        ops.push(
            json!({"op": "mgr.import_private_key", "key": format!("{:064x}", 1), "label": "k1"}),
        );
        ops.push(
            json!({"op": "mgr.import_private_key", "key": format!("{:064x}", 2), "label": "k2"}),
        );
    }
    ops.push(json!({"op": "mgr.import_script", "script": scripts[0], "label": "ms12"}));
    ops.push(
        json!({"op": "mgr.import_script", "script": scripts[IMPORTED_FOREIGN],
                    "label": "msforeign"}),
    );
    // The recorded range of each account's branches (external, internal).
    let mut recorded = Vec::new();
    for acct in 0..accounts {
        let ext = rng.below(12);
        let int = rng.below(5);
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": ext, "branch": 0}));
        ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": int, "branch": 1}));
        recorded.push((ext, int));
    }
    if !watching {
        ops.push(json!({"op": "mgr.lock"}));
    }
    ops.push(json!({"op": "store.extend_main_chain", "label": "b1"}));
    // The mined credits: (outpoint index, account), all of the external
    // branch's recorded children.
    let mut fund_outs = Vec::new();
    let mut credits = Vec::new();
    for i in 0..2 + rng.below(3) {
        let acct = rng.below(accounts);
        let index = rng.below(recorded[usize::try_from(acct).expect("small")].0 + 1);
        fund_outs.push(json!({"value": 100_000 * (i + 1),
                              "pay": {"acct": acct, "branch": 0, "index": index}}));
        credits.push((i, acct));
    }
    ops.push(json!({"op": "tx.build", "label": "fund",
                    "inputs": [{"prev": {"tx": "f0".repeat(32), "index": 0}, "value": 9_000_000}],
                    "outputs": fund_outs}));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for (i, acct) in &credits {
        ops.push(json!({"op": "store.add_credit", "tx": "fund", "index": i, "account": acct, "block": "b1"}));
    }
    // The tracked multisig outputs: no credit, so a spend of one passes no
    // script check, and its signature script may sit at any input.
    ops.push(json!({"op": "tx.build", "label": "msfund",
                    "inputs": [{"prev": {"tx": "f9".repeat(32), "index": 0}, "value": 250_000}],
                    "outputs": (0..=MSFUND_OUTS)
                        .map(|_| json!({"value": 80_000, "pay": {"ref": "ms12"}}))
                        .collect::<Vec<_>>()}));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "msfund", "block": "b1"}));
    for i in 0..=MSFUND_OUTS {
        ops.push(
            json!({"op": "store.add_multisig_out", "tx": "msfund", "index": i, "block": "b1"}),
        );
    }
    let ms12_sig = format!("{}{}", push(&"30".repeat(71)), push(&scripts[0]));
    let extra = rng.below(3);
    if extra > 0 {
        ops.push(json!({"op": "store.extend_main_chain", "count": extra}));
    }
    ops.push(json!({"op": "store.extend_main_chain", "label": "bt"}));
    if id % 4 != 3 {
        ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "bt"}));
    }
    // The drawn transactions.
    let foreign = ["e1", "e2", "e3", "e4"];
    let mut txs: Vec<Drawn> = Vec::new();
    let n = 3 + rng.below(6);
    for t in 0..n {
        let label = format!("t{t}");
        let mut inputs = Vec::new();
        let mut outpoints = Vec::new();
        let mut owned = false;
        let ticket = rng.below(5) == 0;
        let ins = if ticket { 1 } else { 1 + rng.below(3) };
        let mut spends_msfund = false;
        for _ in 0..ins {
            if !spends_msfund && rng.below(3) == 0 {
                spends_msfund = true;
                let prev = json!({"tx": "msfund", "index": rng.below(MSFUND_OUTS)});
                outpoints.push(prev.clone());
                inputs.push(json!({"prev": prev, "value": 80_000, "script": ms12_sig}));
                continue;
            }
            let (prev, value, mine) = match rng.below(4) {
                0 | 1 => (
                    json!({"tx": pick(rng, &foreign).repeat(32), "index": rng.below(3)}),
                    5000,
                    false,
                ),
                2 => {
                    let (i, _) = *pick(rng, &credits);
                    (json!({"tx": "fund", "index": i}), 100_000 * (i + 1), true)
                }
                _ => match txs.last() {
                    Some(last) => (
                        json!({"tx": last.label, "index": rng.below(last.outs)}),
                        1000,
                        true,
                    ),
                    None => (json!({"tx": "e5".repeat(32), "index": 0}), 5000, false),
                },
            };
            owned |= mine;
            let mut input = json!({"prev": prev, "value": value});
            // A multisig signature script on an input that may spend the
            // wallet's output would fail its check unless the signing
            // replaced it; one in eight still carries one.
            if rng.below(if mine { 8 } else { 3 }) == 0 {
                let rs = pick(rng, &scripts);
                let sig = if rng.below(2) == 0 {
                    push(&"30".repeat(71))
                } else {
                    String::new()
                };
                input["script"] = json!(format!("{sig}{}", push(rs)));
            }
            outpoints.push(prev);
            inputs.push(input);
        }
        let mut p2sh_outs = Vec::new();
        let outputs: Vec<Value> = if ticket {
            let commit = |rng: &mut SplitMix64| match rng.below(5) {
                0 => json!({"ref": "k2"}),
                1 => json!({"p2sh": scripts[3]}),
                2 => json!({"ref": "ms12"}),
                _ => {
                    let acct = rng.below(accounts);
                    let index = rng.below(recorded[usize::try_from(acct).expect("small")].0 + 3);
                    json!({"acct": acct, "branch": 0, "index": index})
                }
            };
            let pay = commit(rng);
            let to = commit(rng);
            vec![
                json!({"value": 4000, "pay": pay, "tag": "sstx"}),
                json!({"value": 0, "commitment": {"pay": to, "amount": 5000}}),
                json!({"value": rng.below(2) * 500, "pay": {"acct": 0, "branch": 1, "index": 0}, "tag": "sstxchange"}),
            ]
        } else {
            (0..1 + rng.below(5))
                .map(|i| {
                    let (o, p2sh) = output(rng, accounts, &recorded, &scripts);
                    if p2sh {
                        p2sh_outs.push(i);
                    }
                    o
                })
                .collect()
        };
        let outs = outputs.len() as u64;
        ops.push(json!({"op": "tx.build", "label": label, "inputs": inputs, "outputs": outputs}));
        txs.push(Drawn {
            label,
            outpoints,
            owned,
            outs,
            p2sh_outs,
        });
    }
    // One transaction spends the reserved tracked multisig output at a
    // drawn input position past the first, after fresh foreign inputs (so
    // it is neither a double spend nor checked), and is recorded at a
    // drawn point of the session.
    {
        let before = 1 + rng.below(2);
        let mut inputs = Vec::new();
        let mut outpoints = Vec::new();
        for k in 0..before {
            let prev = json!({"tx": "e6".repeat(32), "index": k});
            outpoints.push(prev.clone());
            inputs.push(json!({"prev": prev, "value": 5000}));
        }
        let prev = json!({"tx": "msfund", "index": MSFUND_OUTS});
        outpoints.push(prev.clone());
        inputs.push(json!({"prev": prev, "value": 80_000, "script": ms12_sig}));
        let (out, p2sh) = output(rng, accounts, &recorded, &scripts);
        let label = "tms".to_owned();
        ops.push(json!({"op": "tx.build", "label": label, "inputs": inputs, "outputs": [out]}));
        let at = usize::try_from(rng.below(txs.len() as u64 + 1)).expect("small");
        txs.insert(
            at,
            Drawn {
                label,
                outpoints,
                owned: false,
                outs: 1,
                p2sh_outs: if p2sh { vec![0] } else { Vec::new() },
            },
        );
    }
    let gap = *pick(rng, &[3u32, 5, 10, 20]);
    let backend = id % 4 != 2;
    let mut open = json!({"op": "wallet.open", "gap_limit": gap});
    if backend {
        open["backend"] = json!("recording");
    }
    ops.push(open);
    if backend && rng.below(2) == 0 {
        ops.push(json!({"op": "wallet.load_active_data_filters"}));
    }
    let mut unlocked = false;
    let mut added: Vec<String> = Vec::new();
    // The multisig outputs read after the session.
    let mut reads: Vec<Value> = (0..=MSFUND_OUTS)
        .map(|i| json!({"tx": "msfund", "index": i}))
        .collect();
    for Drawn {
        label,
        outpoints,
        owned,
        p2sh_outs,
        ..
    } in &txs
    {
        for op in outpoints {
            if rng.below(2) == 0 {
                ops.push(json!({"op": "wallet.lock_outpoint", "outpoint": op}));
            }
        }
        let mut target = label.clone();
        if *owned && !watching && rng.below(4) != 0 {
            if !unlocked {
                ops.push(json!({"op": "wallet.unlock", "pass": "private"}));
                unlocked = true;
            }
            target = format!("{label}s");
            ops.push(json!({"op": "wallet.sign_transaction", "tx": label, "label": target}));
        }
        ops.push(json!({"op": "wallet.add_transaction", "tx": target}));
        reads.extend(p2sh_outs.iter().map(|i| json!({"tx": target, "index": i})));
        added.push(target);
        match rng.below(6) {
            0 => ops.push(json!({"op": "wallet.add_transaction", "tx": pick(rng, &added)})),
            1 => ops.push(json!({"op": "wallet.locked_outpoints"})),
            2 if backend => ops.push(json!({"op": "wallet.backend_filter_loads"})),
            3 => ops
                .push(json!({"op": "wallet.branch_next_indexes", "account": rng.below(accounts)})),
            _ => {}
        }
    }
    ops.push(json!({"op": "wallet.add_transaction", "tx": "fund"}));
    ops.push(json!({"op": "wallet.locked_outpoints"}));
    if backend {
        ops.push(json!({"op": "wallet.backend_filter_loads"}));
    }
    ops.push(json!({"op": "wallet.close"}));
    ops.push(json!({"op": "store.unmined_tx_hashes"}));
    ops.push(json!({"op": "store.account_balances", "minconf": 0}));
    for outpoint in reads {
        ops.push(json!({"op": "store.get_multisig_output", "outpoint": outpoint}));
    }
    let mut setup = json!({"network": network, "pubpass": "public", "rand": seed,
                           "clock": 1_796_300_000 + id});
    if watching {
        setup["xpub"] = json!({"seed": seed, "path": ["44'", format!("{coin}'"), "0'"]});
        setup["privpass"] = json!("");
    } else {
        setup["seed"] = json!(seed);
        setup["privpass"] = json!("private");
    }
    json!({
        "format": "purse-opscript 1",
        "name": format!("generated unmined records {id}"),
        "setup": setup,
        "ops": ops,
    })
}

/// The `wallet.add_transaction` records among `results` that succeeded,
/// and those that loaded at least one outpoint into the filter.
pub fn unmined_records(results: &[Value]) -> (usize, usize) {
    let adds = results
        .iter()
        .filter(|r| r["op"] == "wallet.add_transaction" && r.get("ok").is_some());
    let mut ok = 0;
    let mut watched = 0;
    for r in adds {
        ok += 1;
        if r["ok"].as_array().is_some_and(|l| {
            l.iter()
                .any(|c| c["outpoints"].as_array().is_some_and(|o| !o.is_empty()))
        }) {
            watched += 1;
        }
    }
    (ok, watched)
}

/// Among `script`'s `store.get_multisig_output` reads (the last operations
/// of a generated script) and their `results`: the multisig outputs read
/// back spent by an input other than the first, and the reads answered
/// `NotExist` for an output paying the imported foreign multisig script
/// (credited, since its P2SH address is the imported account's, and given
/// no multisig output).
pub fn multisig_reads(script: &Value, results: &[Value]) -> (usize, usize) {
    let ops = script["ops"].as_array().expect("ops");
    let foreign = scripts()[IMPORTED_FOREIGN].clone();
    // The outputs of each built transaction, by label, signed copies
    // under their own labels.
    let mut built: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for op in ops {
        if op["op"] == "tx.build" {
            built.insert(
                op["label"].as_str().expect("label").to_owned(),
                op["outputs"].clone(),
            );
        }
        if op["op"] == "wallet.sign_transaction" {
            let from = built
                .get(op["tx"].as_str().expect("tx"))
                .cloned()
                .unwrap_or_default();
            built.insert(op["label"].as_str().expect("label").to_owned(), from);
        }
    }
    let (mut later, mut credited) = (0, 0);
    for (op, r) in ops.iter().zip(results) {
        if op["op"] != "store.get_multisig_output" {
            continue;
        }
        if r["ok"]["spentbyindex"].as_u64().is_some_and(|i| i > 0) {
            later += 1;
        }
        let pays_foreign = built
            .get(op["outpoint"]["tx"].as_str().unwrap_or_default())
            .and_then(|outs| outs.get(usize::try_from(op["outpoint"]["index"].as_u64()?).ok()?))
            .is_some_and(|o| o["pay"]["p2sh"] == foreign.as_str() && o.get("tag").is_none());
        if pays_foreign && r["err"]["kind"] == "NotExist" {
            credited += 1;
        }
    }
    (later, credited)
}
