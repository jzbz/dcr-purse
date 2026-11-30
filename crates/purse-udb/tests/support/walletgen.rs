// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated scripts of the wallet session's configuration, lock state and
//! outpoint locks ([`generate_wallet_lock`]; ADR-0002, addendum "The
//! wallet's configuration, lock state and outpoint locks").
//!
//! Each script makes a wallet from a seed or, for every fifth id, from an
//! account extended public key, adds accounts with their own passphrase,
//! imported voting accounts, an imported script, recorded addresses, a
//! few blocks and transactions paying the wallet (a ticket purchase among
//! them), then runs one to three wallet sessions, each opened with drawn
//! options, of [`WALLET_GEN_OPS`] with drawn arguments: right, wrong and
//! empty passphrases, accounts with and without their own passphrase or
//! that do not exist, outpoints of those transactions (indexes past the
//! last output included, either tree) and of a transaction the store does
//! not hold, and account names that match and do not. The network is
//! forced by the script's id, so every four consecutive ids cover the four
//! networks.
//!
//! The drawn operations seldom list a locked output of the ticket: Go's
//! `LockedOutpoints` reports only an outpoint whose transaction the store
//! holds and whose index names an output, with the tree taken from that
//! transaction's type, and the lock must fall in the same session as a
//! listing whose account filter matches. So every session ends, before
//! `wallet.close`, by locking a drawn output of the ticket (index 0 to 2,
//! every one valid) and listing every account's locked outpoints
//! ([`STAKE_TREE_PROBE`]): each script reports at least one locked output
//! of the stake tree, under every seed ([`stake_tree_reports`] counts
//! them; `generated_wallet_lock_scripts_match_go` and the frozen set's
//! `wallet_lock_vectors_report_the_stake_tree` check it).
//!
//! No `wallet.lock` is drawn where it may meet QK-0160's recorded
//! divergence (a locked or watching-only wallet while an account's own
//! passphrase may have opened its key; [`SessionLocks`]): it becomes
//! `wallet.locked`. `wallet_lock_inherits_lock_all` in `tests/oracle.rs`
//! pins that divergence on both sides. On a network other than simnet at
//! most [`COSTLY_UNLOCKS`] `wallet.unlock` calls per script derive a key
//! with the network's scrypt cost; later ones become `wallet.locked`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, lengths and generator sizes"
)]

use std::collections::BTreeSet;

use purse_testutil::serde_json::{Map, Value, json};
use purse_testutil::{SplitMix64, hex};

/// The session operations the generator draws (`wallet.open` and
/// `wallet.close` frame each session).
pub const WALLET_GEN_OPS: &[&str] = &[
    "wallet.unlock",
    "wallet.unlock",
    "wallet.lock",
    "wallet.locked",
    "wallet.watching_only",
    "wallet.network_backend",
    "wallet.relay_fee",
    "wallet.set_relay_fee",
    "wallet.allows_high_fees",
    "wallet.gap_limit",
    "wallet.initial_height",
    "wallet.unlock_account",
    "wallet.unlock_account",
    "wallet.lock_account",
    "wallet.lock_account",
    "wallet.lock_outpoint",
    "wallet.lock_outpoint",
    "wallet.lock_outpoint",
    "wallet.unlock_outpoint",
    "wallet.locked_outpoint",
    "wallet.reset_locked_outpoints",
    "wallet.locked_outpoints",
    "wallet.locked_outpoints",
];

/// The two operations that end every session: a lock of an output of the
/// ticket purchase, then `wallet.locked_outpoints` of every account.
pub const STAKE_TREE_PROBE: [&str; 2] = ["wallet.lock_outpoint", "wallet.locked_outpoints"];

/// The number of entries of the stake tree (`"tree": 1`) that the
/// `wallet.locked_outpoints` records among `results` list.
pub fn stake_tree_reports(results: &[Value]) -> usize {
    results
        .iter()
        .filter(|r| r["op"] == "wallet.locked_outpoints")
        .filter_map(|r| r["ok"].as_array())
        .flatten()
        .filter(|e| e["tree"] == 1)
        .count()
}

/// The networks, one per id modulo four.
pub const WALLET_GEN_NETWORKS: [&str; 4] = ["simnet", "regnet", "testnet3", "mainnet"];

/// The most `wallet.unlock` calls a script on a network other than
/// simnet runs: each derives the wallet key with the network's scrypt
/// cost on each side.
pub const COSTLY_UNLOCKS: usize = 2;

/// The first imported voting account's number.
const VOTING: u32 = 0x8000_0000;

/// What the generator knows of the lock state of a session, conservatively:
/// whether the wallet may be locked, and which accounts' own passphrases
/// may have opened their keys. A `wallet.lock` meets QK-0160's divergence
/// when the wallet is locked or watching-only and an account key is open.
struct SessionLocks {
    maybe_locked: bool,
    open: BTreeSet<u32>,
}

impl SessionLocks {
    /// A session just opened: its address manager is new, locked, with no
    /// account key open.
    fn new() -> Self {
        SessionLocks {
            maybe_locked: true,
            open: BTreeSet::new(),
        }
    }

    fn lock_allowed(&self, watching: bool) -> bool {
        !((watching || self.maybe_locked) && !self.open.is_empty())
    }

    /// Follows `v` on a wallet whose private passphrase is `privpass` and
    /// whose accounts with their own passphrase are `own`.
    fn follow(&mut self, v: &Value, watching: bool, privpass: &str, own: &[(u32, String)]) {
        match v["op"].as_str().unwrap_or("") {
            "wallet.unlock" if !watching => {
                if v["pass"] == privpass {
                    self.maybe_locked = false;
                } else if !self.maybe_locked {
                    // An unlocked wallet and another passphrase: Lock of
                    // an unlocked manager, every key dropped on both sides.
                    self.maybe_locked = true;
                    self.open.clear();
                }
                // A wrong passphrase on a wallet that may be locked: it
                // stays (or becomes) locked; the account keys are kept in
                // the model, which may only overstate them.
                else {
                    self.maybe_locked = true;
                }
            }
            "wallet.lock" => {
                self.maybe_locked = true;
                self.open.clear();
            }
            "wallet.unlock_account" => {
                let acct = u32::try_from(v["account"].as_u64().unwrap_or(0)).unwrap_or(0);
                if own
                    .iter()
                    .any(|(a, p)| *a == acct && v["pass"] == p.as_str())
                {
                    self.open.insert(acct);
                }
            }
            "wallet.lock_account" => {
                let acct = u32::try_from(v["account"].as_u64().unwrap_or(0)).unwrap_or(0);
                self.open.remove(&acct);
            }
            _ => {}
        }
    }
}

fn pick<'a, T>(rng: &mut SplitMix64, from: &'a [T]) -> &'a T {
    &from[usize::try_from(rng.below(from.len() as u64)).expect("small")]
}

/// A generated wallet session script for `id` (see the module's
/// documentation).
pub fn generate_wallet_lock(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let costly = network != "simnet";
    let watching = id % 5 == 4;
    let seed_len = 16 + usize::try_from(rng.below(49)).expect("small");
    let seed = rng.bytes(seed_len);
    let privpass = if watching {
        String::new()
    } else {
        ["private", "pässwörd ✓", "p"][usize::try_from(rng.below(3)).expect("small")].to_owned()
    };
    let coin = match network {
        "mainnet" => 42,
        "simnet" => 115,
        _ => 1,
    };
    let mut ops = Vec::new();
    // Accounts with their own passphrase: (account, passphrase).
    let mut own: Vec<(u32, String)> = Vec::new();
    let mut names: Vec<&str> = vec!["default", "imported"];
    let mut bip_accounts: u32 = 1;
    if !watching {
        ops.push(json!({"op": "mgr.unlock", "pass": privpass}));
        for name in ["second", "third"]
            .iter()
            .take(usize::try_from(rng.below(3)).expect("small"))
        {
            ops.push(json!({"op": "mgr.new_account", "name": name}));
            names.push(name);
            bip_accounts += 1;
        }
        for acct in 0..bip_accounts {
            if rng.below(2) == 0 {
                let pass = ["a", "b", "own ✓"][usize::try_from(rng.below(3)).expect("small")];
                ops.push(
                    json!({"op": "mgr.set_account_passphrase", "account": acct, "pass": pass}),
                );
                own.push((acct, pass.to_owned()));
            }
        }
        ops.push(json!({"op": "mgr.import_script",
                        "script": "512102f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f951ae",
                        "label": "s1"}));
    }
    let voting = usize::try_from(rng.below(3)).expect("small");
    for v in 0..voting {
        let pass = ["v", "vote ✓"][v % 2];
        // The wallet's seed with the account's number appended, its last
        // byte replaced on a 64-byte seed: a master key's seed is 16 to 64
        // bytes, and a 65-byte one fails the whole script in setup.
        let mut key = seed.clone();
        key.truncate(63);
        key.push(u8::try_from(v).expect("small"));
        ops.push(
            json!({"op": "mgr.import_voting_account", "name": format!("vote{v}"), "pass": pass,
                        "xpriv": {"seed": hex(&key), "path": ["44'", format!("{coin}'"), "7'"]}}),
        );
        own.push((VOTING + u32::try_from(v).expect("small"), pass.to_owned()));
        names.push(["vote0", "vote1"][v]);
    }
    for acct in 0..bip_accounts {
        if rng.below(3) != 0 {
            ops.push(
                json!({"op": "mgr.sync_account_to_addr_index", "account": acct,
                            "index": 1 + rng.below(3), "branch": 0}),
            );
        }
    }
    if !watching {
        ops.push(json!({"op": "mgr.lock"}));
    }
    let blocks = 1 + rng.below(3);
    ops.push(json!({"op": "store.extend_main_chain", "count": blocks}));
    // A regular transaction paying the accounts (an address index the
    // wallet may not have recorded among them), and the imported script
    // on a seed's wallet; a ticket purchase.
    let mut outputs = Vec::new();
    for i in 0..2 + rng.below(4) {
        let acct = rng.below(u64::from(bip_accounts));
        outputs.push(json!({"value": 1000 * (1 + i), "pay": {"acct": acct, "branch": 0, "index": rng.below(5)}}));
    }
    if !watching {
        outputs.push(json!({"value": 777, "pay": {"ref": "s1"}}));
    }
    let n_out = outputs.len() as u64;
    ops.push(json!({"op": "tx.build", "label": "t1",
                    "inputs": [{"prev": {"tx": hex(&rng.bytes(32)), "index": 0}, "value": 100_000}],
                    "outputs": outputs}));
    ops.push(json!({"op": "tx.build", "label": "t2",
                    "inputs": [{"prev": {"tx": hex(&rng.bytes(32)), "index": 0}, "value": 1100}],
                    "outputs": [
                        {"value": 1000, "pay": {"acct": 0, "branch": 0, "index": 0}, "tag": "sstx"},
                        {"value": 0, "commitment": {"pay": {"acct": 0, "branch": 0, "index": 0}, "amount": 1100}},
                        {"value": 0, "pay": {"acct": 0, "branch": 0, "index": 0}, "tag": "sstxchange"}]}));
    if rng.below(2) == 0 {
        ops.push(json!({"op": "store.insert_mined_tx", "tx": "t1", "block": "tip"}));
    } else {
        ops.push(json!({"op": "store.insert_mem_pool_tx", "tx": "t1"}));
    }
    ops.push(json!({"op": "store.insert_mem_pool_tx", "tx": "t2"}));
    let unknown = hex(&rng.bytes(32));
    let outpoint = |rng: &mut SplitMix64| -> Value {
        let tx = match rng.below(5) {
            0..=2 => json!("t1"),
            3 => json!("t2"),
            _ => json!(unknown),
        };
        let index = rng.below(n_out + 2);
        if rng.below(3) == 0 {
            json!({"tx": tx, "index": index, "tree": 1})
        } else {
            json!({"tx": tx, "index": index})
        }
    };
    let accounts: Vec<u32> = (0..bip_accounts)
        .chain([0x7FFF_FFFF, VOTING, VOTING + 1, 9])
        .collect();
    let mut unlocks = 0;
    for _session in 0..1 + rng.below(3) {
        let mut open = Map::new();
        for (k, v) in [
            ("gap_limit", json!(rng.below(30))),
            (
                "relay_fee",
                json!(i64::try_from(rng.below(200_000)).expect("small") - 1000),
            ),
            ("allow_high_fees", json!(rng.below(2) == 0)),
            ("account_gap_limit", json!(rng.below(20))),
            ("watch_last", json!(rng.below(10))),
            ("backend", json!(*pick(rng, &["none", "recording"]))),
        ] {
            if rng.below(2) == 0 {
                open.insert(k.to_owned(), v);
            }
        }
        open.insert("op".to_owned(), json!("wallet.open"));
        ops.push(Value::Object(open));
        let mut locks = SessionLocks::new();
        for _ in 0..6 + rng.below(20) {
            let mut op = *pick(rng, WALLET_GEN_OPS);
            if op == "wallet.unlock" && costly {
                if unlocks >= COSTLY_UNLOCKS {
                    op = "wallet.locked";
                } else {
                    unlocks += 1;
                }
            }
            if op == "wallet.lock" && !locks.lock_allowed(watching) {
                op = "wallet.locked";
            }
            let v = match op {
                "wallet.unlock" => {
                    let pass = match rng.below(4) {
                        0 => "wrong".to_owned(),
                        1 => String::new(),
                        _ => privpass.clone(),
                    };
                    json!({"op": op, "pass": pass})
                }
                "wallet.set_relay_fee" => {
                    json!({"op": op, "fee": i64::try_from(rng.below(1_000_000)).expect("small") - 100})
                }
                "wallet.unlock_account" => {
                    let acct = if !own.is_empty() && rng.below(3) != 0 {
                        pick(rng, &own).0
                    } else {
                        *pick(rng, &accounts)
                    };
                    let pass = match own.iter().find(|(a, _)| *a == acct) {
                        Some((_, p)) if rng.below(4) != 0 => p.clone(),
                        _ => (*pick(rng, &["a", "x", ""])).to_owned(),
                    };
                    json!({"op": op, "account": acct, "pass": pass})
                }
                "wallet.lock_account" => {
                    let acct = if !own.is_empty() && rng.below(3) != 0 {
                        pick(rng, &own).0
                    } else {
                        *pick(rng, &accounts)
                    };
                    json!({"op": op, "account": acct})
                }
                "wallet.lock_outpoint" | "wallet.unlock_outpoint" | "wallet.locked_outpoint" => {
                    json!({"op": op, "outpoint": outpoint(rng)})
                }
                "wallet.locked_outpoints" => match rng.below(names.len() as u64 + 3) {
                    0 => json!({"op": op}),
                    1 => json!({"op": op, "account": "*"}),
                    2 => json!({"op": op, "account": "missing"}),
                    n => {
                        json!({"op": op, "account": names[usize::try_from(n - 3).expect("small")]})
                    }
                },
                _ => json!({"op": op}),
            };
            locks.follow(&v, watching, &privpass, &own);
            ops.push(v);
        }
        // The stake tree probe (see the module's documentation): every
        // output index of the ticket is valid, the tree argument drawn as
        // the other outpoints' is (the set ignores it).
        let index = rng.below(3);
        let probe = if rng.below(3) == 0 {
            json!({"tx": "t2", "index": index, "tree": 1})
        } else {
            json!({"tx": "t2", "index": index})
        };
        ops.push(json!({"op": STAKE_TREE_PROBE[0], "outpoint": probe}));
        ops.push(json!({"op": STAKE_TREE_PROBE[1], "account": "*"}));
        ops.push(json!({"op": "wallet.close"}));
        if rng.below(2) == 0 {
            ops.push(json!({"op": "mgr.is_locked"}));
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
        "name": format!("generated wallet session {id}"),
        "setup": setup,
        "ops": ops,
    })
}
