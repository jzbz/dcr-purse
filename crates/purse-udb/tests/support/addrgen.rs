// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated wallet session scripts of the address buffers (brief Phase 4,
//! slice P3; ADR-0002, addendum "The address readers, the change address
//! and the branch sync in the wallet session"), beside
//! `support::walletgen`'s lock-state scripts: [`generate_wallet_addresses`]
//! and the statement of OQ4 (b) that the differential applies to them,
//! [`go_script_stating_oq4b`].
//!
//! Each script makes a wallet from a seed or, for every fifth id, from an
//! account extended public key, adds BIP0044 accounts, imported keys and
//! a script, an imported xpub account and an imported voting account (each
//! drawn), sets drawn last used and last returned children on the BIP0044
//! branches, then runs one to three wallet sessions, each opened with a
//! drawn gap limit (0 to 20) and, mostly, the recording backend, of
//! [`ADDR_GEN_OPS`] with drawn arguments: the three gap policies and
//! none, accounts that issue, that refuse (the voting account) and that do
//! not exist (account 9, the imported account), branches 0, 1 and 2,
//! children past the gap and past 2^31 - 1, syncs up and down. Between the
//! sessions it reads the accounts' properties and takes checkpoints and
//! reopens. The network is forced by the script's id, so every four
//! consecutive ids cover the four networks.
//!
//! What the generator keeps away from, each covered by a test of its own
//! in `tests/oracle.rs`:
//!
//! - a sync that fails in its write (a child of 2^31 or more) is the
//!   session's last operation: Go has moved the cursor before the write
//!   and dcr-purse has not (OQ6 (b); `failed_sync_moves_only_gos_cursor`),
//!   and the close drops both;
//! - `wallet.load_active_data_filters` is not drawn at a gap limit of 0,
//!   where Go loads 2^31 children of a branch that has returned none
//!   (QK-0800);
//! - `watch_last` is not set: the `--watchlast` divergence is
//!   `watch_last_loads_the_gap_range_go_skips`'s (QK-0138, QK-0248).
//!
//! Everything else runs as it comes: the ignore policy at a gap limit of
//! 0 (a Go panic matched by dcr-purse's `Policy` error, QK-0270), and
//! every issuance, which dcr-purse records as returned in its write and
//! Go does not (OQ4 (b)). The differential states that last difference in
//! Go's input rather than in its output: [`go_script_stating_oq4b`] gives
//! Go the script with a `wallet.sync_last_returned_address` of each
//! address the Rust run issued right after its issuance, which raises
//! Go's last returned child as dcr-purse's write does and leaves Go's
//! cursor where its issuance put it, so every record, checkpoint and final
//! export must then be equal. With the recording backend, an inserted sync
//! of a child past the last watched one (an issuance under the ignore
//! policy past the gap) also loads children into Go's filter, which
//! dcr-purse's issuance does not do a second time; the statement brackets
//! each inserted sync with a `wallet.backend_filter_loads` on each side,
//! and [`without_inserted`] carries the loads the first reports into the
//! script's next `wallet.backend_filter_loads` record and drops the sync's
//! own, so the loads the script's operations make are compared too.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, lengths and generator sizes"
)]

use purse_testutil::serde_json::{Map, Value, json};
use purse_testutil::{SplitMix64, hex};

use super::walletgen::WALLET_GEN_NETWORKS;

/// The session operations the generator draws (`wallet.open` and
/// `wallet.close` frame each session).
pub const ADDR_GEN_OPS: &[&str] = &[
    "wallet.new_external_address",
    "wallet.new_external_address",
    "wallet.new_external_address",
    "wallet.new_internal_address",
    "wallet.new_internal_address",
    "wallet.new_change_address",
    "wallet.branch_next_indexes",
    "wallet.branch_next_indexes",
    "wallet.current_address",
    "wallet.address_at_idx",
    "wallet.sync_last_returned_address",
    "wallet.sync_last_returned_address",
    "wallet.known_address",
    "wallet.imported_addresses",
    "wallet.load_active_data_filters",
    "wallet.backend_filter_loads",
];

/// The issuing operations, whose children [`go_script_stating_oq4b`]
/// records as returned on Go's side.
pub const ISSUERS: [&str; 3] = [
    "wallet.new_external_address",
    "wallet.new_internal_address",
    "wallet.new_change_address",
];

/// The imported account's number.
const IMPORTED: u32 = 0x7FFF_FFFF;
/// The first imported xpub account's number.
const XPUB: u32 = 0x8000_0000;
/// A child no branch reaches: a sync to it fails in its write.
const PAST_MAX: u32 = 0x8000_0000;

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

/// A generated address-buffer script for `id` (see the module's
/// documentation).
pub fn generate_wallet_addresses(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let watching = id % 5 == 4;
    let seed_len = 16 + usize::try_from(rng.below(49)).expect("small");
    let seed = rng.bytes(seed_len);
    let privpass = if watching { "" } else { "private" };
    let coin = match network {
        "mainnet" => 42,
        "simnet" => 115,
        _ => 1,
    };
    let mut ops = Vec::new();
    let mut bip_accounts: u32 = 1;
    let mut labels: Vec<&str> = Vec::new();
    let mut extra: Vec<u32> = Vec::new();
    if watching {
        if rng.below(2) == 0 {
            ops.push(json!({"op": "mgr.import_public_key",
                            "pubkey": "034f355bdcb7cc0af728ef3cceb9615d90684bb5b2ca5f859ab0f0b704075871aa",
                            "label": "pk"}));
            labels.push("pk");
        }
    } else {
        ops.push(json!({"op": "mgr.unlock", "pass": privpass}));
        for name in ["second", "third"]
            .iter()
            .take(usize::try_from(rng.below(3)).expect("small"))
        {
            ops.push(json!({"op": "mgr.new_account", "name": name}));
            bip_accounts += 1;
        }
        if rng.below(2) == 0 {
            ops.push(json!({"op": "mgr.import_private_key",
                            "key": "0000000000000000000000000000000000000000000000000000000000000001",
                            "label": "k1"}));
            labels.push("k1");
        }
        if rng.below(2) == 0 {
            ops.push(json!({"op": "mgr.import_script",
                            "script": "512102f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f951ae",
                            "label": "s1"}));
            labels.push("s1");
        }
    }
    // The wallet's seed with a drawn byte appended, its last byte replaced
    // on a 64-byte seed, as `support::walletgen` derives its voting keys.
    let mut key = seed.clone();
    key.truncate(63);
    key.push(u8::try_from(rng.below(256)).expect("a byte"));
    if rng.below(2) == 0 {
        ops.push(json!({"op": "mgr.import_xpub_account", "name": "watched",
                        "xpub": {"seed": hex(&key), "path": ["44'", format!("{coin}'"), "3'"]}}));
        extra.push(XPUB + u32::try_from(extra.len()).expect("small"));
    }
    if !watching && rng.below(2) == 0 {
        ops.push(
            json!({"op": "mgr.import_voting_account", "name": "vote", "pass": "v",
                        "xpriv": {"seed": hex(&key), "path": ["44'", format!("{coin}'"), "7'"]}}),
        );
        extra.push(XPUB + u32::try_from(extra.len()).expect("small"));
    }
    for acct in 0..bip_accounts {
        for branch in 0..2 {
            match rng.below(4) {
                0 => ops.push(json!({"op": "mgr.mark_used_child_index", "account": acct,
                                     "branch": branch, "child": rng.below(6)})),
                1 => ops.push(
                    json!({"op": "mgr.mark_returned_child_index", "account": acct,
                                     "branch": branch, "child": rng.below(12)}),
                ),
                2 => {
                    ops.push(json!({"op": "mgr.mark_used_child_index", "account": acct,
                                    "branch": branch, "child": rng.below(4)}));
                    ops.push(
                        json!({"op": "mgr.mark_returned_child_index", "account": acct,
                                    "branch": branch, "child": rng.below(12)}),
                    );
                }
                _ => {}
            }
        }
    }
    if !watching {
        ops.push(json!({"op": "mgr.lock"}));
    }
    let accounts: Vec<u32> = (0..bip_accounts)
        .chain(extra.iter().copied())
        .chain([9, IMPORTED])
        .collect();
    let account = |rng: &mut SplitMix64| -> u32 {
        if rng.below(3) != 0 {
            u32::try_from(rng.below(u64::from(bip_accounts))).expect("small")
        } else {
            *pick(rng, &accounts)
        }
    };
    let sessions = 1 + rng.below(3);
    for session in 0..sessions {
        let gap = *pick(rng, &[0_u64, 1, 2, 3, 3, 4, 4, 5, 6, 8, 20]);
        let backend = rng.below(3) != 0;
        let mut open = Map::new();
        open.insert("op".to_owned(), json!("wallet.open"));
        open.insert("gap_limit".to_owned(), json!(gap));
        if backend {
            open.insert("backend".to_owned(), json!("recording"));
        }
        ops.push(Value::Object(open));
        for _ in 0..6 + rng.below(25) {
            let mut op = *pick(rng, ADDR_GEN_OPS);
            if op == "wallet.load_active_data_filters" && gap == 0 {
                op = "wallet.branch_next_indexes";
            }
            let v = match op {
                "wallet.new_external_address" | "wallet.new_internal_address" => {
                    let acct = account(rng);
                    match *pick(rng, &["", "error", "ignore", "wrap"]) {
                        "" => json!({"op": op, "account": acct}),
                        p => json!({"op": op, "account": acct, "policy": p}),
                    }
                }
                "wallet.address_at_idx" => {
                    let child = if rng.below(8) == 0 {
                        u64::from(PAST_MAX)
                    } else {
                        rng.below(40)
                    };
                    json!({"op": op, "account": account(rng),
                           "branch": *pick(rng, &[0, 0, 1, 1, 2]), "child": child})
                }
                "wallet.sync_last_returned_address" => {
                    let child = if rng.below(12) == 0 {
                        u64::from(PAST_MAX)
                    } else {
                        rng.below(40)
                    };
                    json!({"op": op, "account": account(rng),
                           "branch": *pick(rng, &[0, 0, 1, 1, 1, 2]), "child": child})
                }
                "wallet.known_address" => {
                    if !labels.is_empty() && rng.below(3) != 0 {
                        json!({"op": op, "addr": {"ref": *pick(rng, &labels)}})
                    } else {
                        json!({"op": op, "addr": {"p2sh": *pick(rng, &["51", "52"])}})
                    }
                }
                "wallet.imported_addresses" => {
                    json!({"op": op, "account": *pick(rng, &["imported", "imported", "default", "x"])})
                }
                "wallet.load_active_data_filters" => {
                    if rng.below(3) == 0 {
                        json!({"op": op, "reload": true})
                    } else {
                        json!({"op": op})
                    }
                }
                "wallet.backend_filter_loads" => json!({"op": op}),
                _ => json!({"op": op, "account": account(rng)}),
            };
            let ends = v["op"] == "wallet.sync_last_returned_address"
                && v["child"] == u64::from(PAST_MAX)
                && [0, 1].contains(&v["branch"].as_u64().unwrap_or(2));
            ops.push(v);
            if ends {
                // The write fails after Go has moved its cursor (OQ6 (b)):
                // the session ends here.
                break;
            }
        }
        if rng.below(4) == 0 {
            ops.push(json!({"op": "rt.checkpoint", "name": format!("session-{session}")}));
        }
        ops.push(json!({"op": "wallet.close"}));
        for acct in 0..bip_accounts {
            if rng.below(2) == 0 {
                ops.push(json!({"op": "mgr.account_properties", "account": acct}));
            }
        }
        if rng.below(4) == 0 {
            ops.push(json!({"op": "rt.reopen"}));
        }
    }
    let mut setup = json!({
        "network": network,
        "pubpass": "public",
        "privpass": privpass,
        "rand": hex(&rng.bytes(32)),
        "clock": 1_795_600_000,
    });
    if watching {
        setup["xpub"] = json!({"seed": hex(&seed), "path": ["44'", format!("{coin}'"), "0'"]});
    } else {
        setup["seed"] = json!(hex(&seed));
    }
    json!({
        "format": "purse-opscript 1",
        "name": format!("generated wallet addresses {id}"),
        "setup": setup,
        "ops": ops,
    })
}

/// An operation [`go_script_stating_oq4b`] inserted into Go's script, by
/// its index there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inserted {
    /// A `wallet.sync_last_returned_address` of an issued child.
    Sync(usize),
    /// The `wallet.backend_filter_loads` right before an inserted sync: its
    /// calls belong to the script's operations.
    LoadsBefore(usize),
    /// The `wallet.backend_filter_loads` right after an inserted sync: its
    /// calls are the sync's own.
    LoadsAfter(usize),
}

impl Inserted {
    fn at(self) -> usize {
        match self {
            Inserted::Sync(k) | Inserted::LoadsBefore(k) | Inserted::LoadsAfter(k) => k,
        }
    }
}

/// OQ4 (b) stated in Go's input (see the module's documentation): `script`
/// with, right after each issuing operation whose Rust record `rust`
/// holds an address, a `wallet.sync_last_returned_address` of that child
/// on the account and branch it was issued from (account 0 for a change
/// address of the imported account, as `NewChangeAddress` issues it; the
/// script's account otherwise, since `Path` reports 0 for an imported
/// xpub account), bracketed by `wallet.backend_filter_loads` in a session
/// opened with the recording backend. Returns the script and the inserted
/// operations.
pub fn go_script_stating_oq4b(script: &Value, rust: &[Value]) -> (Value, Vec<Inserted>) {
    let mut out = Vec::new();
    let mut inserted = Vec::new();
    let mut recording = false;
    for (i, op) in script["ops"].as_array().expect("ops").iter().enumerate() {
        out.push(op.clone());
        let name = op["op"].as_str().unwrap_or_default();
        if name == "wallet.open" {
            recording = op["backend"] == "recording" && rust[i].get("ok").is_some();
        }
        if !ISSUERS.contains(&name) {
            continue;
        }
        let Some(child) = rust[i]["ok"]["path"]["child"].as_u64() else {
            continue;
        };
        let mut account = op["account"].as_u64().expect("account");
        let branch = u64::from(name != "wallet.new_external_address");
        if name == "wallet.new_change_address" && account == u64::from(IMPORTED) {
            account = 0;
        }
        if recording {
            inserted.push(Inserted::LoadsBefore(out.len()));
            out.push(json!({"op": "wallet.backend_filter_loads"}));
        }
        inserted.push(Inserted::Sync(out.len()));
        out.push(json!({"op": "wallet.sync_last_returned_address",
                        "account": account, "branch": branch, "child": child}));
        if recording {
            inserted.push(Inserted::LoadsAfter(out.len()));
            out.push(json!({"op": "wallet.backend_filter_loads"}));
        }
    }
    let mut s = script.clone();
    s["ops"] = Value::Array(out);
    (s, inserted)
}

/// Sorts `LoadTxFilter` records into the runners' order: by the reload
/// flag, the addresses, then the outpoints by hash string, index and tree.
fn sort_loads(loads: &mut [Value]) {
    let key = |l: &Value| {
        let addrs: Vec<String> = l["addrs"]
            .as_array()
            .expect("addrs")
            .iter()
            .map(|a| a.as_str().expect("addr").to_owned())
            .collect();
        let ops: Vec<(String, u64, i64)> = l["outpoints"]
            .as_array()
            .expect("outpoints")
            .iter()
            .map(|o| {
                (
                    o["hash"].as_str().expect("hash").to_owned(),
                    o["index"].as_u64().expect("index"),
                    o["tree"].as_i64().expect("tree"),
                )
            })
            .collect();
        (l["reload"].as_bool().expect("reload"), addrs, ops)
    };
    loads.sort_by_key(key);
}

/// Go's records of the stated script with the inserted operations' records
/// taken out and the others' indexes made the original script's again.
/// Each inserted sync must be a success that drew nothing. The calls a
/// `wallet.backend_filter_loads` before a sync reports are added to the
/// script's next `wallet.backend_filter_loads` record in the session (and
/// dropped at `wallet.close` if there is none, as both sides drop the
/// backend); those one after a sync reports, each checked to load
/// addresses only, are dropped.
pub fn without_inserted(what: &str, go: &[Value], inserted: &[Inserted]) -> Vec<Value> {
    let mut out = Vec::with_capacity(go.len() - inserted.len());
    let mut carried: Vec<Value> = Vec::new();
    for (k, rec) in go.iter().enumerate() {
        match inserted.iter().find(|x| x.at() == k) {
            Some(Inserted::Sync(_)) => {
                assert_eq!(
                    *rec,
                    json!({"i": k, "op": "wallet.sync_last_returned_address", "ok": null}),
                    "{what}: the inserted sync at {k}"
                );
                continue;
            }
            Some(Inserted::LoadsBefore(_)) => {
                let loads = rec["ok"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{what}: the inserted report at {k}: {rec}"));
                carried.extend(loads.iter().cloned());
                continue;
            }
            Some(Inserted::LoadsAfter(_)) => {
                let loads = rec["ok"]
                    .as_array()
                    .unwrap_or_else(|| panic!("{what}: the inserted report at {k}: {rec}"));
                for l in loads {
                    assert!(
                        l["reload"] == false
                            && l["outpoints"] == json!([])
                            && l["addrs"].as_array().is_some_and(|a| !a.is_empty()),
                        "{what}: the inserted sync's load before {k}: {l}"
                    );
                }
                continue;
            }
            None => {}
        }
        let mut rec = rec.clone();
        rec["i"] = json!(out.len());
        match rec["op"].as_str().unwrap_or_default() {
            "wallet.close" | "wallet.open" => carried.clear(),
            "wallet.backend_filter_loads" if !carried.is_empty() => {
                let mut all = std::mem::take(&mut carried);
                all.extend(rec["ok"].as_array().expect("loads").iter().cloned());
                sort_loads(&mut all);
                rec["ok"] = Value::Array(all);
            }
            _ => {}
        }
        out.push(rec);
    }
    out
}
