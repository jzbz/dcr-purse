// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The Phase 0 Go corpus (`crates/purse-export-check/tests/data/opscripts`,
//! ADR-0002 section 6, item 3): the scripts, the ones the Rust runner
//! refuses with the reason of each, and what Go's results of
//! `15-rollback-bookkeeping` must show (`tests/groups.rs` against Go,
//! `tests/frozen.rs` from its frozen results).

use std::path::PathBuf;

use purse_testutil::serde_json::{self, Value, json};

use super::compare::comparable;
use super::runner::groups::ITS_OWN_TRANSACTION;

/// The directory of the Phase 0 Go corpus.
pub fn go_corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../purse-export-check/tests/data/opscripts")
}

/// The directory of `purse-export-check`'s frozen vectors of the Go corpus
/// (`<name>.opv`, `<name>.pe`).
pub fn go_vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../purse-export-check/tests/data/opvectors")
}

/// The Phase 0 Go corpus, by file name.
pub fn go_corpus() -> Vec<(String, Value)> {
    let mut names: Vec<_> = std::fs::read_dir(go_corpus_dir())
        .expect("Go corpus")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("read script");
            let v: Value = serde_json::from_str(&text).expect("script JSON");
            (
                p.file_stem().expect("stem").to_string_lossy().into_owned(),
                v,
            )
        })
        .collect()
}

/// The Go corpus script `name`.
pub fn go_corpus_script(name: &str) -> Value {
    let path = go_corpus_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// A Go corpus script the Rust runner refuses as written.
pub struct Skipped {
    /// The script's file name.
    pub name: &'static str,
    /// The index of the top-level operation the Rust runner refuses first.
    pub at: usize,
    /// The start of the Rust runner's refusal after `op <at>: `.
    pub refusal: &'static str,
    /// Why the script waits, and what holds what it covers meanwhile.
    pub reason: &'static str,
}

/// The Go corpus scripts the Rust runner refuses, each with the operation
/// it refuses first and the reason. Every other script of the corpus runs
/// on both sides (`go_corpus_scripts_match_go` in `tests/oracle.rs`), and
/// so do the operations before the refused one of each script here but
/// `15-rollback-bookkeeping`, whose own tests run it.
pub const SKIPPED: &[Skipped] = &[
    Skipped {
        name: "09-balances-selection",
        at: 22,
        refusal: "store.random_utxo: without rand, the Rust runner draws what Go draws only \
                  right after another random store operation",
        reason: "its random store operations carry no `rand`, so the first continues Go's \
                 stream after the setup and the address manager drew from it, and the Rust \
                 runner gives the address manager a stream of its own (ADR-0002, open item 2 \
                 and addendum of 2026-11-24); random selections are compared exactly by \
                 `37-txstore-selection` and the generated selection scripts, which key them",
    },
    Skipped {
        name: "11-multisig",
        at: 26,
        refusal: "store.select_inputs: without rand, the Rust runner draws what Go draws only \
                  right after another random store operation",
        reason: "its one selection carries no `rand`, as in `09-balances-selection`; the \
                 multisig operations after it are compared by `36-txstore-multisig` and the \
                 generated commitment and multisig scripts",
    },
    Skipped {
        name: "12-policies",
        at: 16,
        refusal: "operation \"udb.set_vsp_host\" is not ported to purse-udb yet",
        reason: "`udb.set_vsp_host` and `udb.set_vsp_pub_key` have no caller at the pin outside \
                 `SetVSPTicket` and are not ported (ADR-0003 R2), and `udb.needs_migration` \
                 reads a dcrwallet database, which dcr-purse never does (ADR-0013); the \
                 auxiliary records are compared by `39-aux-vsp` to `41-aux-agendas` and the \
                 generated auxiliary record scripts",
    },
    Skipped {
        name: "15-rollback-bookkeeping",
        at: 2,
        refusal: "mgr.change_passphrase in update: dcr-purse's method commits a write \
                  transaction of its own",
        reason: "its groups hold `ChangePassphrase` and `ConvertToWatchingOnly`, which in \
                 dcr-purse commit a transaction of their own (QK-0733); Go's results are \
                 pinned by `go_corpus_15_is_a_pinned_divergence` (`tests/groups.rs`) and, \
                 frozen, by `replay_go_corpus_15_vectors` (`tests/frozen.rs`), with the \
                 script without those groups compared but for its one recorded divergence",
    },
    Skipped {
        name: "18-wallet-addresses",
        at: 4,
        refusal: "operation \"wallet.branch_next_indexes\" is not ported to purse-udb yet",
        reason: "the wallet package's address issuance comes with the address buffers (brief \
                 Phase 4, P3); `wallet.open` before it runs, and the prefix closes the session \
                 it opens (`prefix`)",
    },
];

/// The entry of [`SKIPPED`] for `name`.
pub fn skipped(name: &str) -> Option<&'static Skipped> {
    SKIPPED.iter().find(|s| s.name == name)
}

/// Checks that the Rust runner's error `err` is the refusal `s` names.
pub fn check_refusal(s: &Skipped, err: &str) {
    let want = format!("op {}: {}", s.at, s.refusal);
    assert!(
        err.starts_with(&want),
        "{}: the Rust runner's refusal changed (update the skip list):\n  got  {err}\n  want \
         {want}...",
        s.name
    );
}

/// `script` with only its first `n` top-level operations, and a
/// `wallet.close` after them when they leave a wallet session open (a
/// script ending inside one is a fault on both sides).
pub fn prefix(script: &Value, n: usize) -> Value {
    let mut p = script.clone();
    let ops = p["ops"].as_array_mut().expect("ops");
    assert!(n < ops.len(), "a prefix shorter than the script");
    ops.truncate(n);
    if closes_session(script, n) {
        ops.push(json!({"op": "wallet.close"}));
    }
    p["name"] = json!(format!(
        "{} (before op {n})",
        script["name"].as_str().unwrap_or_default()
    ));
    p
}

/// Whether the first `n` top-level operations of `script` leave a wallet
/// session open, so that [`prefix`] appends a `wallet.close`.
pub fn closes_session(script: &Value, n: usize) -> bool {
    let mut open = false;
    for op in script["ops"].as_array().expect("ops").iter().take(n) {
        match op["op"].as_str() {
            Some("wallet.open") => open = true,
            Some("wallet.close") => open = false,
            _ => {}
        }
    }
    open
}

/// The Go corpus script whose Go results record the memory Go's manager
/// keeps after rolled-back groups (QK-0733).
pub const GO15: &str = "15-rollback-bookkeeping";

/// The number of Go's records of [`GO15`].
pub const GO15_RECORDS: usize = 35;

/// The index, among the records of [`go15_rest`], of its one divergent
/// record: `AccountHasPassphrase` after the rolled-back
/// `SetAccountPassphrase` (op 10 of the rest).
pub const GO15_REST_DIVERGENT: usize = 11;

/// Whether `op` is a group holding a member the Rust runner refuses
/// because it commits a transaction of its own.
pub fn holds_its_own_transaction(op: &Value) -> bool {
    matches!(op["op"].as_str(), Some("update" | "view"))
        && op["ops"].as_array().is_some_and(|m| {
            m.iter()
                .any(|x| ITS_OWN_TRANSACTION.contains(&x["op"].as_str().unwrap_or_default()))
        })
}

/// [`GO15`] without its four groups that hold `ChangePassphrase` or
/// `ConvertToWatchingOnly`.
pub fn go15_rest(s: &Value) -> Value {
    let ops = s["ops"].as_array().expect("ops");
    let kept: Vec<Value> = ops
        .iter()
        .filter(|o| !holds_its_own_transaction(o))
        .cloned()
        .collect();
    assert_eq!(
        ops.len().checked_sub(kept.len()),
        Some(4),
        "the groups the Rust runner refuses"
    );
    let mut rest = s.clone();
    rest["ops"] = Value::Array(kept);
    rest
}

/// A record without its index, its operation's name, `drawn` and the
/// values that follow each side's stream (`comparable`).
pub fn outcome(rec: &Value) -> Value {
    let mut v = comparable(rec);
    if let Some(m) = v.as_object_mut() {
        m.remove("i");
        m.remove("op");
    }
    v
}

/// Checks Go's records of [`GO15`] as written, which show its memory after
/// the rolled-back groups: the old private passphrase refused and the
/// rolled-back new one accepted until a reopen, an account passphrase
/// reported that its store does not hold, and a wallet reported
/// watching-only that is not, until a reopen; its imported voting account
/// and block do not outlive their groups.
pub fn check_go15(go: &[Value]) {
    assert_eq!(go.len(), GO15_RECORDS, "Go's records of {GO15}");
    let at = |i: usize| outcome(&go[i]);
    let passphrase = json!({"err": {"kind": "Passphrase", "text": "invalid passphrase"}});
    // The rolled-back private passphrase change: Go refuses the old one
    // and accepts the new one until a reopen.
    assert_eq!(at(6), passphrase, "{}", go[6]);
    assert_eq!(at(7), json!({"ok": null}), "{}", go[7]);
    assert_eq!(at(11), json!({"ok": null}), "after the reopen: {}", go[11]);
    // The rolled-back account passphrase.
    assert_eq!(
        at(13),
        json!({"ok": {"has": true, "unlocked": true}}),
        "{}",
        go[13]
    );
    // The rolled-back voting account and block follow the store.
    assert_eq!(at(15), json!({"ok": 2_147_483_647}), "{}", go[15]);
    assert_eq!(go[16]["err"]["kind"], "NotExist", "{}", go[16]);
    assert_eq!(go[18]["ok"]["height"], 0, "{}", go[18]);
    // The rolled-back conversion: watching-only until a reopen.
    assert_eq!(at(24), json!({"ok": true}), "{}", go[24]);
    assert_eq!(go[26]["err"]["kind"], "WatchingOnly", "{}", go[26]);
    assert_eq!(at(29), json!({"ok": false}), "after the reopen: {}", go[29]);
}

/// Checks the one divergent record of [`go15_rest`]: after the rolled-back
/// `SetAccountPassphrase`, Go's memory reports the passphrase, and
/// dcr-purse's store holds none.
pub fn check_go15_rest_divergence(go: &Value, rust: &Value) {
    for (side, rec) in [("Go", go), ("Rust", rust)] {
        assert_eq!(
            rec["op"], "mgr.account_has_passphrase",
            "{side}'s divergent record"
        );
    }
    assert_eq!(
        outcome(go),
        json!({"ok": {"has": true, "unlocked": true}}),
        "Go: {go}"
    );
    assert_eq!(
        outcome(rust),
        json!({"ok": {"has": false, "unlocked": false}}),
        "Rust: {rust}"
    );
}
