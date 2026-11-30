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

/// The Go corpus script whose records and exports differ by the recorded
/// divergence of OQ4 (b) (QK-0253; PARITY.md, `purse-wallet`, item (5)).
pub const WALLET_ADDRESSES: &str = "18-wallet-addresses";

/// The records of [`WALLET_ADDRESSES`] that differ: the two
/// `mgr.account_properties` after a session (30, 43), and, after the
/// reopen, `wallet.branch_next_indexes` (35) and the external address it
/// announces (36).
pub const WALLET_ADDRESSES_DIVERGENT: [usize; 4] = [30, 35, 36, 43];

/// The highest child the Rust run of `script` returned on each (account,
/// branch) before record `upto`, from its `wallet.new_external_address`
/// and `wallet.new_internal_address` records (the account from the
/// script's argument: Go's `Path` reports 0 for an imported xpub
/// account).
fn returned_children(
    script: &Value,
    rust: &[Value],
    upto: usize,
) -> std::collections::BTreeMap<(u64, u64), u64> {
    let ops = script["ops"].as_array().expect("ops");
    let mut out = std::collections::BTreeMap::new();
    for r in rust.iter().take(upto) {
        let i = usize::try_from(r["i"].as_u64().expect("i")).expect("index");
        let branch = match r["op"].as_str().unwrap_or_default() {
            "wallet.new_external_address" => 0,
            "wallet.new_internal_address" => 1,
            _ => continue,
        };
        let Some(child) = r["ok"]["path"]["child"].as_u64() else {
            continue;
        };
        let account = ops[i]["account"].as_u64().expect("account");
        let e = out.entry((account, branch)).or_insert(child);
        *e = (*e).max(child);
    }
    out
}

/// OQ4 (b)'s rule for a last returned child: dcr-purse's is the higher of
/// Go's (`u32::MAX` standing for none) and the highest child the Rust run
/// returned on that branch.
fn stated_returned(go: u64, returned: Option<u64>) -> u64 {
    match (go, returned) {
        (_, None) => go,
        (0xFFFF_FFFF, Some(c)) => c,
        (g, Some(c)) => g.max(c),
    }
}

/// Checks the Rust run of [`WALLET_ADDRESSES`] against Go's records:
/// every record equal (`check_record`) but [`WALLET_ADDRESSES_DIVERGENT`],
/// each of which must be Go's with OQ4 (b) applied: the account
/// properties' `extret` and `intret` by [`stated_returned`], the next
/// indexes after the reopen the higher of Go's and one past the highest
/// child the Rust run returned on the branch, and the address after the
/// reopen at the external index the Rust run announced, its account name
/// and path otherwise Go's.
pub fn check_wallet_addresses_records(script: &Value, go: &[Value], rust: &[Value]) {
    let what = WALLET_ADDRESSES;
    assert_eq!(go.len(), rust.len(), "{what}: record count");
    for (i, (g, r)) in go.iter().zip(rust).enumerate() {
        if !WALLET_ADDRESSES_DIVERGENT.contains(&i) {
            super::compare::check_record(what, g, r);
        }
    }
    for i in [30, 43] {
        assert_eq!(go[i]["op"], "mgr.account_properties", "{what}: op {i}");
        let acct = go[i]["ok"]["account"].as_u64().expect("account");
        let returned = returned_children(script, rust, i);
        let mut want = go[i].clone();
        for (field, branch) in [("extret", 0), ("intret", 1)] {
            let g = go[i]["ok"][field].as_u64().expect(field);
            want["ok"][field] = json!(stated_returned(g, returned.get(&(acct, branch)).copied()));
        }
        assert_ne!(go[i], want, "{what}: op {i}: OQ4 (b) changes the record");
        assert_eq!(
            comparable(&want),
            comparable(&rust[i]),
            "{what}: op {i} (OQ4 (b))"
        );
    }
    assert_eq!(go[35]["op"], "wallet.branch_next_indexes", "{what}: op 35");
    let returned = returned_children(script, rust, 35);
    let mut want = go[35].clone();
    for (field, branch) in [("external", 0), ("internal", 1)] {
        let g = go[35]["ok"][field].as_u64().expect(field);
        let past = returned
            .get(&(0, branch))
            .map_or(0, |c| c.saturating_add(1));
        want["ok"][field] = json!(g.max(past));
    }
    assert_ne!(go[35], want, "{what}: op 35: OQ4 (b) changes the record");
    assert_eq!(want, rust[35], "{what}: op 35 (OQ4 (b))");
    assert_eq!(go[36]["op"], "wallet.new_external_address", "{what}: op 36");
    let next = rust[35]["ok"]["external"].clone();
    assert_eq!(
        rust[36]["ok"]["path"]["child"], next,
        "{what}: op 36's child"
    );
    assert_ne!(
        go[36]["ok"]["path"]["child"], next,
        "{what}: op 36: Go issues again"
    );
    assert_eq!(
        go[36]["ok"]["accountname"], rust[36]["ok"]["accountname"],
        "{what}: op 36: accountname"
    );
    for k in ["account", "branch"] {
        assert_eq!(
            go[36]["ok"]["path"][k], rust[36]["ok"]["path"][k],
            "{what}: op 36: {k}"
        );
    }
}

/// Edits Go's export `go` of [`WALLET_ADDRESSES`] (final, or the
/// checkpoint taken before record `upto`) to state OQ4 (b): each account's
/// `extret` and `intret`, in `[accounts]` and in `[derived]`'s
/// `acctprops`, by [`stated_returned`] from the children the Rust run
/// returned before `upto`; and, in `[addresses]`, the rows of the Rust
/// export for children the Rust run returned and Go's records never did
/// (after the reopen Go issues a child again, dcr-purse the next one),
/// inserted in key order.
pub fn state_wallet_addresses_export(
    go: &mut purse_export_check::Export,
    rust: &purse_export_check::Export,
    script: &Value,
    go_records: &[Value],
    rust_records: &[Value],
    upto: usize,
) {
    let returned = returned_children(script, rust_records, upto);
    let go_returned: BTreeSetPaths = returned_paths(script, go_records, upto);
    let rust_returned: BTreeSetPaths = returned_paths(script, rust_records, upto);
    let extra: Vec<_> = rust_returned.difference(&go_returned).copied().collect();
    let mut rows: Vec<purse_export_check::Record> = Vec::new();
    if let Some(s) = rust.section("addresses") {
        for r in &s.records {
            let ty = &s.types[r.ty];
            let get = |f: &str| {
                ty.field_index(f)
                    .and_then(|k| r.values.get(k))
                    .and_then(|v| v.parse::<u64>().ok())
            };
            if let (Some(a), Some(b), Some(c)) = (get("account"), get("branch"), get("index"))
                && extra.contains(&(a, b, c))
            {
                rows.push(r.clone());
            }
        }
    }
    assert_eq!(
        rows.len(),
        extra.len(),
        "{WALLET_ADDRESSES}: the Rust rows of {extra:?}"
    );
    for sec in &mut go.sections {
        let (ty_name, num, ext, int) = match sec.name.as_str() {
            "accounts" => ("account", "num", "extret", "intret"),
            "derived" => ("acctprops", "num", "extret", "intret"),
            "addresses" => {
                for row in &rows {
                    let key = row.values[0].clone();
                    let at = sec
                        .records
                        .iter()
                        .position(|r| r.ty == row.ty && r.values[0] > key)
                        .unwrap_or(sec.records.len());
                    sec.records.insert(at, row.clone());
                }
                continue;
            }
            _ => continue,
        };
        for r in &mut sec.records {
            let ty = &sec.types[r.ty];
            if ty.name != ty_name {
                continue;
            }
            let acct: u64 = r.values[ty.field_index(num).expect("num")]
                .parse()
                .expect("account number");
            for (field, branch) in [(ext, 0), (int, 1)] {
                let k = ty.field_index(field).expect("field");
                let Ok(g) = r.values[k].parse::<u64>() else {
                    continue;
                };
                r.values[k] =
                    stated_returned(g, returned.get(&(acct, branch)).copied()).to_string();
            }
        }
    }
}

type BTreeSetPaths = std::collections::BTreeSet<(u64, u64, u64)>;

/// The (account, branch, child) of every address a run's records returned
/// before record `upto`.
fn returned_paths(script: &Value, records: &[Value], upto: usize) -> BTreeSetPaths {
    let ops = script["ops"].as_array().expect("ops");
    let mut out = BTreeSetPaths::new();
    for r in records.iter().take(upto) {
        let i = usize::try_from(r["i"].as_u64().expect("i")).expect("index");
        let branch = match r["op"].as_str().unwrap_or_default() {
            "wallet.new_external_address" => 0,
            "wallet.new_internal_address" => 1,
            _ => continue,
        };
        if let Some(child) = r["ok"]["path"]["child"].as_u64() {
            out.insert((ops[i]["account"].as_u64().expect("account"), branch, child));
        }
    }
    out
}
