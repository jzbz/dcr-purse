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

/// The session operations the selection generator draws
/// ([`generate_wallet_select`]; a name listed twice is drawn twice as
/// often).
pub const WALLET_SELECT_OPS: &[&str] = &[
    "wallet.select_inputs",
    "wallet.select_inputs",
    "wallet.reserve_outputs_for_amount",
    "wallet.reserve_outputs_for_amount",
    "wallet.reserve_outputs_for_amount",
    "wallet.lock_outpoint",
    "wallet.unlock_outpoint",
    "wallet.reset_locked_outpoints",
    "wallet.locked_outpoints",
];

/// The number of reservation records among `results` that took a
/// revocation's output (a stake-tagged script, `OP_SSRTX`, 0xbc).
pub fn revocation_reservations(results: &[Value]) -> usize {
    results
        .iter()
        .filter(|r| {
            r["ok"]["inputs~r"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|i| i["pkscript"].as_str().is_some_and(|s| s.starts_with("bc")))
            })
        })
        .count()
}

/// The number of selection records among `results` that chose at least one
/// output (`wallet.select_inputs` or `wallet.reserve_outputs_for_amount`).
pub fn nonempty_selections(results: &[Value]) -> usize {
    results
        .iter()
        .filter(|r| {
            let ok = &r["ok"];
            ok["selection~r"]["inputs"]
                .as_array()
                .or_else(|| ok["inputs~r"].as_array())
                .is_some_and(|a| !a.is_empty())
        })
        .count()
}

/// An output the selection generator credited: its transaction's label,
/// index and value, for the outpoint arguments and the drawn amounts.
struct Credited {
    tx: String,
    index: u64,
    value: u64,
    /// The account of the address it pays (0 for an output paying no
    /// address of a BIP0044 account).
    account: u64,
    /// An output of a regular transaction or a coinbase, which a regular
    /// transaction may spend (not a ticket's or a vote's).
    regular: bool,
}

/// Where the selection generator records a transaction.
#[derive(Clone, Copy)]
enum Mining {
    /// Unmined: it spends a credited output.
    Never,
    /// Mined into the tip three times in four, else unmined.
    Usually,
    /// Mined into the tip: a coinbase.
    Always,
}

/// The selection generator's state while it builds the store.
struct SelectGen<'r> {
    rng: &'r mut SplitMix64,
    ops: Vec<Value>,
    /// BIP0044 accounts, and the last external and internal index each
    /// has recorded.
    synced: Vec<(u64, u64)>,
    credited: Vec<Credited>,
    /// Mined tickets not yet spent by a vote or revocation, with the
    /// height each was mined at.
    tickets: Vec<(String, u64)>,
    /// The main chain tip's height.
    tip: u64,
    /// Credited outputs an unmined transaction already spends.
    spent: BTreeSet<(String, u64)>,
    txs: usize,
    /// The height and account of the first round's revocation
    /// ([`SelectGen::pinned_revocation`]).
    revocation: Option<(u64, u64)>,
}

impl SelectGen<'_> {
    fn below(&mut self, n: u64) -> u64 {
        self.rng.below(n)
    }

    fn label(&mut self) -> String {
        self.txs += 1;
        format!("t{}", self.txs)
    }

    fn foreign(&mut self) -> Value {
        json!({"tx": hex(&self.rng.bytes(32)), "index": self.below(4)})
    }

    /// A wallet address: an account, a branch, and an index at or below
    /// the account's recorded one, or now and then up to three past it
    /// (an address the address manager has not recorded). The account is
    /// returned with it.
    fn wallet_pay(&mut self) -> (Value, u64) {
        let acct = self.below(self.synced.len() as u64);
        let branch = self.below(4) / 3;
        let (ext, int) = self.synced[usize::try_from(acct).expect("small")];
        let last = if branch == 0 { ext } else { int };
        let index = if self.below(8) == 0 {
            last + 1 + self.below(3)
        } else {
            self.below(last + 1)
        };
        (
            json!({"acct": acct, "branch": branch, "index": index}),
            acct,
        )
    }

    fn value(&mut self) -> u64 {
        match self.below(6) {
            0 => 0,
            1 => 1 + self.below(100),
            2 => [1000, 5000, 10_000, 100_000][usize::try_from(self.below(4)).expect("small")],
            _ => 1 + self.below(200_000),
        }
    }

    /// Records `tx` mined into the tip or unmined, as `mining` says, then
    /// its credits: each `(index, account, value)`, with the account the
    /// store records drawn wrong now and then. Returns whether it was
    /// mined.
    fn insert(
        &mut self,
        tx: &str,
        mining: Mining,
        regular: bool,
        credits: &[(u64, u64, u64)],
    ) -> bool {
        let mined = match mining {
            Mining::Never => false,
            Mining::Usually => self.below(4) != 0,
            Mining::Always => true,
        };
        if mined {
            self.ops
                .push(json!({"op": "store.insert_mined_tx", "tx": tx, "block": "tip"}));
        } else {
            self.ops
                .push(json!({"op": "store.insert_mem_pool_tx", "tx": tx}));
        }
        for &(index, acct, value) in credits {
            let account = if self.below(10) == 0 {
                self.below(self.synced.len() as u64 + 1)
            } else {
                acct
            };
            let mut c =
                json!({"op": "store.add_credit", "tx": tx, "index": index, "account": account});
            if mined {
                c["block"] = json!("tip");
            }
            if self.below(4) == 0 {
                c["change"] = json!(self.below(2) == 0);
            }
            self.ops.push(c);
            self.credited.push(Credited {
                tx: tx.to_owned(),
                index,
                value,
                account: acct,
                regular,
            });
        }
        mined
    }

    fn regular(&mut self) {
        let label = self.label();
        let mut inputs = vec![json!({"prev": self.foreign(), "value": 500_000})];
        // Now and then it spends a credited output, unmined (so no spend
        // chain is mined in one block).
        let spend = if !self.credited.is_empty() && self.below(4) == 0 {
            let i = usize::try_from(self.below(self.credited.len() as u64)).expect("small");
            let c = &self.credited[i];
            let key = (c.tx.clone(), c.index);
            (c.regular && !self.spent.contains(&key)).then_some(key)
        } else {
            None
        };
        if let Some((tx, index)) = &spend {
            inputs.push(json!({"prev": {"tx": tx, "index": index}, "value": 1000}));
        }
        let mut outputs = Vec::new();
        let mut credits = Vec::new();
        for i in 0..1 + self.below(5) {
            let value = self.value();
            let out = match self.below(20) {
                0 | 1 => {
                    json!({"value": value, "script": format!("76a914{}88ac", hex(&self.rng.bytes(20)))})
                }
                2 => json!({"value": value, "script": format!("21{PUB_KEY}ac")}),
                3 => json!({"value": value, "script": format!("5121{PUB_KEY}51ae")}),
                4 => json!({"value": value, "pay": {"ref": "s1"}}),
                5 => json!({"value": 0, "opreturn": "0102"}),
                _ => {
                    let (pay, acct) = self.wallet_pay();
                    credits.push((i, acct, value));
                    json!({"value": value, "pay": pay})
                }
            };
            if out.get("pay").is_none() && out.get("opreturn").is_none() && self.below(2) == 0 {
                credits.push((i, 0, value));
            }
            outputs.push(out);
        }
        self.ops
            .push(json!({"op": "tx.build", "label": label, "inputs": inputs, "outputs": outputs}));
        let mining = if spend.is_none() {
            Mining::Usually
        } else {
            Mining::Never
        };
        self.insert(&label, mining, true, &credits);
        if let Some(key) = spend {
            self.spent.insert(key);
        }
    }

    /// A regular transaction mined into the tip with one output to a
    /// recorded external address of account 0, credited to account 0: the
    /// output each session's first selection is sure to find.
    fn anchor(&mut self) {
        let label = self.label();
        let prev = self.foreign();
        let value = 1 + self.below(100_000);
        let index = self.below(self.synced[0].0 + 1);
        self.ops.push(json!({"op": "tx.build", "label": label,
            "inputs": [{"prev": prev, "value": 200_000}],
            "outputs": [{"value": value, "pay": {"acct": 0, "branch": 0, "index": index}}]}));
        self.ops
            .push(json!({"op": "store.insert_mined_tx", "tx": label, "block": "tip"}));
        self.ops
            .push(json!({"op": "store.add_credit", "tx": label, "index": 0,
            "account": 0, "block": "tip"}));
        self.credited.push(Credited {
            tx: label,
            index: 0,
            value,
            account: 0,
            regular: true,
        });
    }

    fn coinbase(&mut self) {
        let label = self.label();
        let mut outputs = Vec::new();
        let mut credits = Vec::new();
        for i in 0..1 + self.below(2) {
            let value = 1 + self.below(100_000);
            let (pay, acct) = self.wallet_pay();
            credits.push((i, acct, value));
            outputs.push(json!({"value": value, "pay": pay}));
        }
        self.ops.push(json!({"op": "tx.build", "label": label,
            "inputs": [{"prev": "coinbase", "value": 100_000, "script": hex(&self.rng.bytes(4))}],
            "outputs": outputs}));
        // Always mined: unmined coinbases would conflict over the null
        // previous outpoint.
        self.insert(&label, Mining::Always, true, &credits);
    }

    fn ticket(&mut self) {
        let label = self.label();
        let (pay, acct) = self.wallet_pay();
        let (change, cacct) = self.wallet_pay();
        let cvalue = self.below(300);
        let prev = self.foreign();
        self.ops.push(json!({"op": "tx.build", "label": label,
        "inputs": [{"prev": prev, "value": 2300}],
        "outputs": [
            {"value": 2000, "pay": pay, "tag": "sstx"},
            {"value": 0, "commitment": {"pay": pay, "amount": 2300}},
            {"value": cvalue, "pay": change, "tag": "sstxchange"},
        ]}));
        if self.insert(
            &label,
            Mining::Usually,
            false,
            &[(0, acct, 2000), (2, cacct, cvalue)],
        ) {
            self.tickets.push((label, self.tip));
        }
    }

    /// A vote or a revocation of a ticket mined below the tip, mined into
    /// the tip.
    fn stake_spend(&mut self, vote: bool) {
        let Some(pos) = self.tickets.iter().position(|t| t.1 < self.tip) else {
            return self.ticket();
        };
        let (ticket, _) = self.tickets.remove(pos);
        let label = self.label();
        let value = 1 + self.below(5000);
        let (pay, acct) = if self.below(4) == 0 {
            (json!({"ref": "s1"}), 0)
        } else {
            self.wallet_pay()
        };
        let prev = json!({"tx": ticket, "index": 0, "tree": 1});
        let tx = if vote {
            json!({"op": "tx.build", "label": label, "version": 1,
            "inputs": [{"prev": "stakebase", "value": 300}, {"prev": prev, "value": 2000}],
            "outputs": [
                {"value": 0, "voteblock": "tip"},
                {"value": 0, "votebits": "0100"},
                {"value": value, "pay": pay, "tag": "ssgen"},
            ]})
        } else {
            json!({"op": "tx.build", "label": label, "version": 2,
                "inputs": [{"prev": prev, "value": 2000}],
                "outputs": [{"value": value, "pay": pay, "tag": "ssrtx"}]})
        };
        self.ops.push(tx);
        let index = if vote { 2 } else { 0 };
        self.ops
            .push(json!({"op": "store.insert_mined_tx", "tx": label, "block": "tip"}));
        self.ops.push(
            json!({"op": "store.add_credit", "tx": label, "index": index,
            "account": acct, "block": "tip"}),
        );
        self.credited.push(Credited {
            tx: label,
            index,
            value,
            account: acct,
            regular: false,
        });
    }

    /// A revocation of a ticket the store does not hold, mined into the
    /// tip, its one output paying a recorded address of a drawn BIP0044
    /// account and credited to that account. Go's `findEligibleOutputs*`
    /// take a revocation's output only past coinbase maturity
    /// (wallet/createtx.go:1875-1878 at the pin) and only when its address
    /// is recorded for the account asked for (:1900): this one is, so
    /// each session's reservation of that account's every eligible output
    /// tells the rule apart on each side of the boundary, which the last
    /// round's tip reaches.
    fn pinned_revocation(&mut self) {
        let label = self.label();
        let acct = self.below(self.synced.len() as u64);
        let branch = self.below(2);
        let (ext, int) = self.synced[usize::try_from(acct).expect("small")];
        let index = self.below(if branch == 0 { ext } else { int } + 1);
        let value = 1 + self.below(5000);
        let prev = json!({"tx": hex(&self.rng.bytes(32)), "index": 0, "tree": 1});
        self.ops
            .push(json!({"op": "tx.build", "label": label, "version": 2,
            "inputs": [{"prev": prev, "value": 2000}],
            "outputs": [{"value": value,
                "pay": {"acct": acct, "branch": branch, "index": index}, "tag": "ssrtx"}]}));
        self.ops
            .push(json!({"op": "store.insert_mined_tx", "tx": label, "block": "tip"}));
        self.ops
            .push(json!({"op": "store.add_credit", "tx": label, "index": 0,
            "account": acct, "block": "tip"}));
        self.credited.push(Credited {
            tx: label,
            index: 0,
            value,
            account: acct,
            regular: false,
        });
        self.revocation = Some((self.tip, acct));
    }

    /// An amount for a selection from `account`: 0, -1, small, a sum of
    /// the outputs credited to addresses of that account (all of them, or
    /// a subset exactly or one atom more), or out of reach.
    fn amount(&mut self, account: u64) -> i64 {
        let total: u64 = self
            .credited
            .iter()
            .filter(|c| c.account == account)
            .map(|c| c.value)
            .sum();
        let a = match self.below(10) {
            0 => 0,
            1 => {
                return if self.below(3) == 0 { -1 } else { 1 };
            }
            2 => 1 + self.below(5000),
            3 => 1_000_000_000_000,
            4 => total,
            _ => {
                let mut sum = 0;
                for c in self.credited.iter().filter(|c| c.account == account) {
                    if self.rng.below(3) == 0 {
                        sum += c.value;
                    }
                }
                sum + self.below(2)
            }
        };
        i64::try_from(a).unwrap_or(i64::MAX)
    }

    fn outpoint(&mut self) -> Value {
        if self.credited.is_empty() || self.below(10) == 0 {
            return json!({"tx": hex(&self.rng.bytes(32)), "index": 0});
        }
        let i = usize::try_from(self.below(self.credited.len() as u64)).expect("small");
        let c = &self.credited[i];
        let (tx, index) = (c.tx.clone(), c.index);
        if self.below(3) == 0 {
            json!({"tx": tx, "index": index, "tree": 1})
        } else {
            json!({"tx": tx, "index": index})
        }
    }
}

/// The public key of the imported multisig script `s1`, also written as a
/// P2PK output and a bare multisig output.
const PUB_KEY: &str = "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";

/// A generated wallet selection script for `id` (ADR-0002, addendum "The
/// wallet's input selection"): a seed's wallet with one to three BIP0044
/// accounts (addresses recorded up to a drawn index on each branch) and an
/// imported multisig script; then two or three rounds, each extending the
/// main chain by a drawn count (1, around the network's coinbase maturity,
/// or a few blocks), building and recording a regular transaction paying a
/// recorded address of account 0, mined (the anchor), then regular
/// transactions (wallet,
/// foreign P2PKH, P2PK, bare multisig, P2SH and null data outputs, the
/// wallet's now and then past its recorded addresses, some spending a
/// credited output unmined), coinbases, tickets, and votes and revocations
/// of tickets mined below the tip (now and then paying the imported script
/// under the stake tag), mined into the tip or unmined, each output
/// credited, its recorded account now and then another; in the first
/// round also a revocation paying a recorded address of a drawn account
/// (the last round's tip is lifted, when the drawn count falls short, to
/// the revocation's height plus coinbase maturity, where Go first takes
/// it); and a wallet
/// session of [`WALLET_SELECT_OPS`] with drawn arguments: amounts and
/// targets of 0, -1, small, exact sums of credited outputs and one atom
/// past them, the credited total and out of reach; accounts of the wallet,
/// the imported account and accounts that do not exist; minimum
/// confirmations around the maturities, 0 and -1; outpoints of credited
/// outputs to lock and unlock. The session opens with a selection of every
/// unspent output of account 0 at no confirmations, which finds the
/// anchor at least, then reserves every eligible output of the
/// revocation's account at one confirmation and clears the lock set
/// (the last session's reservation takes the revocation, every earlier
/// one leaves it out). Each selection carries its own `rand` key
/// but now and then, right after another selection, continues its stream.
/// Each session ends by listing every account's locked outpoints. The
/// network is forced by the script's id, as [`generate_wallet_lock`]'s.
pub fn generate_wallet_select(rng: &mut SplitMix64, id: usize) -> Value {
    let network = WALLET_GEN_NETWORKS[id % 4];
    let params = match network {
        "mainnet" => dcroxide_chaincfg::mainnet_params(),
        "testnet3" => dcroxide_chaincfg::testnet3_params(),
        "regnet" => dcroxide_chaincfg::regnet_params(),
        _ => dcroxide_chaincfg::simnet_params(),
    };
    let cm = u64::from(params.coinbase_maturity);
    let seed = rng.bytes(32);
    let mut g = SelectGen {
        rng,
        ops: Vec::new(),
        synced: Vec::new(),
        credited: Vec::new(),
        tickets: Vec::new(),
        tip: 0,
        spent: BTreeSet::new(),
        txs: 0,
        revocation: None,
    };
    g.ops.push(json!({"op": "mgr.unlock", "pass": "private"}));
    let accounts = 1 + g.below(3);
    for name in ["second", "third"]
        .iter()
        .take(usize::try_from(accounts - 1).expect("small"))
    {
        g.ops.push(json!({"op": "mgr.new_account", "name": name}));
    }
    g.ops.push(
        json!({"op": "mgr.import_script", "script": format!("5121{PUB_KEY}51ae"), "label": "s1"}),
    );
    for acct in 0..accounts {
        let ext = 2 + g.below(8);
        let int = g.below(4);
        g.ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": ext, "branch": 0}));
        g.ops.push(json!({"op": "mgr.sync_account_to_addr_index", "account": acct, "index": int, "branch": 1}));
        g.synced.push((ext, int));
    }
    g.ops.push(json!({"op": "mgr.lock"}));
    let names = ["default", "second", "third", "imported", "missing"];
    let rounds = 2 + g.below(2);
    for round in 0..rounds {
        let mut count = match g.below(6) {
            0 | 1 => 1,
            2 => cm - 1,
            3 => cm,
            4 => cm + 1,
            _ => 2 + g.below(5),
        };
        // The last round's tip is at least the first round's revocation
        // height plus coinbase maturity, where Go first takes it.
        if round + 1 == rounds
            && let Some((height, _)) = g.revocation
        {
            count = count.max((height + cm).saturating_sub(g.tip));
        }
        g.tip += count;
        if count == 1 {
            g.ops.push(json!({"op": "store.extend_main_chain"}));
        } else {
            g.ops
                .push(json!({"op": "store.extend_main_chain", "count": count}));
        }
        g.anchor();
        if round == 0 {
            g.pinned_revocation();
        }
        for _ in 0..1 + g.below(5) {
            match g.below(8) {
                0..=2 => g.regular(),
                3 => g.coinbase(),
                4 => g.ticket(),
                5 => g.stake_spend(true),
                6 => g.stake_spend(false),
                _ => g.regular(),
            }
        }
        g.ops.push(json!({"op": "wallet.open"}));
        // Every unspent output of account 0 at no confirmations: the
        // round's anchor among them.
        let key = hex(&g.rng.bytes(32));
        g.ops.push(
            json!({"op": "wallet.select_inputs", "target": 0, "account": 0,
            "minconf": 0, "rand": key}),
        );
        // Every eligible output of the revocation's account at one
        // confirmation (amount 0: the scan alone), then the lock set
        // cleared again: the revocation is left out at every session but
        // the last, which takes it.
        let (_, rv_acct) = g.revocation.expect("the first round's revocation");
        let key = hex(&g.rng.bytes(32));
        g.ops.push(
            json!({"op": "wallet.reserve_outputs_for_amount", "account": rv_acct,
            "amount": 0, "minconf": 1, "rand": key}),
        );
        g.ops.push(json!({"op": "wallet.reset_locked_outpoints"}));
        let mut last_random = false;
        let cmi = i64::try_from(cm).expect("small");
        for _ in 0..4 + g.below(10) {
            let op = *pick(g.rng, WALLET_SELECT_OPS);
            let random = op.starts_with("wallet.select") || op.starts_with("wallet.reserve");
            let mut v = match op {
                "wallet.select_inputs" | "wallet.reserve_outputs_for_amount" => {
                    let account = match g.below(10) {
                        0 => 0x7FFF_FFFF,
                        1 => accounts,
                        _ => g.below(accounts),
                    };
                    let min_conf = match g.below(10) {
                        0 => 0,
                        1 => -1,
                        2 => 2,
                        3 => cmi,
                        4 => cmi + 1,
                        5 => 1 + i64::try_from(g.below(g.tip + 2)).expect("small"),
                        _ => 1,
                    };
                    let amount = g.amount(account);
                    if op == "wallet.select_inputs" {
                        json!({"op": op, "target": amount, "account": account, "minconf": min_conf})
                    } else {
                        json!({"op": op, "amount": amount, "account": account, "minconf": min_conf})
                    }
                }
                "wallet.lock_outpoint" | "wallet.unlock_outpoint" => {
                    json!({"op": op, "outpoint": g.outpoint()})
                }
                "wallet.locked_outpoints" => {
                    let n = *pick(g.rng, &names);
                    json!({"op": op, "account": n})
                }
                _ => json!({"op": op}),
            };
            if random && !(last_random && g.below(4) == 0) {
                v["rand"] = json!(hex(&g.rng.bytes(32)));
            }
            last_random = random;
            g.ops.push(v);
        }
        g.ops
            .push(json!({"op": "wallet.locked_outpoints", "account": "*"}));
        g.ops.push(json!({"op": "wallet.close"}));
    }
    let ops = std::mem::take(&mut g.ops);
    json!({
        "format": "purse-opscript 1",
        "name": format!("generated wallet selection {id}"),
        "setup": {
            "network": network,
            "seed": hex(&seed),
            "pubpass": "public",
            "privpass": "private",
            "rand": hex(&g.rng.bytes(32)),
            "clock": 1_795_800_000,
        },
        "ops": ops,
    })
}
