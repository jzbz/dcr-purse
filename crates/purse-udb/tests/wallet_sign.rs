// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session's signing operations against dcrwallet (ADR-0002,
//! addendum "Signing"; brief Phase 4, slice P8): `wallet.sign_transaction`,
//! `create_signature`, `sign_hashes`, `sign_message` and `verify_message`,
//! run through Go's `tools/oracle/cmd/oprunner` (the copied wallet package)
//! and through this crate's runner over `purse-wallet`
//! (`tests/support/runner/signops.rs`).
//!
//! - The scripts of `tests/data/signscripts` (the same operations on
//!   simnet, regnet, testnet3 and mainnet, and a watching-only wallet) run
//!   through the live differential, every record, checkpoint export and
//!   final export equal, and the bytes each side draws in the session
//!   equal (signing draws nothing): `signing_scripts_match_go`.
//! - `tests/data/wallet_sign_vectors.txt` freezes Go's records of those
//!   scripts and the digests of what the export comparison compares, so
//!   `replay_signing_vectors` compares the same without Go.
//! - Four tests run a script on both sides where dcr-purse does not
//!   reproduce Go, every other record equal, and show Go's record beside
//!   dcr-purse's: QK-0201 (the supplied WIFs redacted in the missing-key
//!   error), QK-0493 (a previous output index past the outputs, where Go
//!   panics), `CreateSignature` past the inputs under
//!   `SigHashAnyOneCanPay` (where Go panics) and QK-0682 (a zero key the
//!   address manager holds, with which Go signs in each of the four
//!   signing calls the operations run; `SignTransaction` then also loses
//!   Go's fatal error).

#![allow(clippy::arithmetic_side_effects, reason = "test code: small counts")]

mod support;

use std::fmt::Write as _;

use purse_testutil::serde_json::{self, Value, json};
use purse_testutil::{DCRWALLET_PARITY_COMMIT, REFERENCE_GO, oracle_or_skip};
use sha2::{Digest, Sha256};
use support::compare::{
    check_privcheck, check_record, check_rust_uncompared, check_wallet_draws, comparable,
    compare_checkpoints, compare_exports, covered_digest, differential, go_checkpoints, go_run,
    sign_corpus,
};
use support::{data_dir, runner, scratch};

/// The frozen vectors of the signing scripts.
const VECTORS: &str = "wallet_sign_vectors.txt";

/// The pinned number of records in [`VECTORS`].
const ENTRIES: usize = 633;

#[test]
fn signing_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let only = std::env::var("PURSE_UDB_SCRIPT").ok();
    let mut total = 0;
    for (name, script) in sign_corpus() {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let n = differential(&mut o, &name, &script).len();
        total += n;
        eprintln!("{name}: {n} operations equal");
    }
    eprintln!("signing scripts: {total} operations equal");
}

/// The signing operations each script exercises, and the networks the
/// corpus covers: every operation on all four networks.
#[test]
fn corpus_covers_every_signing_operation_on_four_networks() {
    let corpus = sign_corpus();
    for op in support::runner::signops::SIGN_OPS {
        let mut nets: Vec<&str> = corpus
            .iter()
            .filter(|(_, s)| {
                s["ops"]
                    .as_array()
                    .is_some_and(|ops| ops.iter().any(|o| o["op"] == *op))
            })
            .filter_map(|(_, s)| s["setup"]["network"].as_str())
            .collect();
        nets.sort_unstable();
        nets.dedup();
        assert_eq!(
            nets,
            ["mainnet", "regnet", "simnet", "testnet3"],
            "{op}: networks"
        );
    }
}

// ---------------------------------------------------------------------------
// Frozen vectors.

/// One frozen script: Go's records and the covered digests of its
/// checkpoint exports and final export.
struct Vector {
    name: String,
    script: Value,
    results: Vec<Value>,
    checkpoints: Vec<(String, String)>,
    covered: String,
}

fn body_sha256(text: &str) -> String {
    let mut h = Sha256::new();
    for l in text.lines().filter(|l| !l.starts_with('#')) {
        h.update(l.as_bytes());
        h.update(b"\n");
    }
    h.finalize().iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn header<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(key))
        .map_or_else(|| panic!("no {key:?} header"), str::trim)
}

fn read_vectors() -> Vec<Vector> {
    let text = std::fs::read_to_string(data_dir().join(VECTORS)).expect("read vectors");
    assert_eq!(
        body_sha256(&text),
        header(&text, "# body-sha256:"),
        "body hash"
    );
    assert!(
        text.lines()
            .take_while(|l| l.starts_with('#'))
            .any(|l| l.contains(DCRWALLET_PARITY_COMMIT)),
        "the header names dcrwallet {DCRWALLET_PARITY_COMMIT}"
    );
    let mut out: Vec<Vector> = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').expect("tagged line");
        if kind == "name" {
            out.push(Vector {
                name: rest.to_owned(),
                script: Value::Null,
                results: Vec::new(),
                checkpoints: Vec::new(),
                covered: String::new(),
            });
            continue;
        }
        let v = out.last_mut().expect("a name line first");
        match kind {
            "script" => v.script = serde_json::from_str(rest).expect("script"),
            "result" => v.results.push(serde_json::from_str(rest).expect("result")),
            "checkpoint" => {
                let (n, d) = rest.split_once(' ').expect("checkpoint name and digest");
                v.checkpoints.push((n.to_owned(), d.to_owned()));
            }
            "covered" => v.covered = rest.to_owned(),
            other => panic!("unknown line kind {other:?}"),
        }
    }
    let entries: usize = out.iter().map(|v| v.results.len()).sum();
    assert_eq!(
        entries.to_string(),
        header(&text, "# entries:"),
        "entries header"
    );
    assert_eq!(entries, ENTRIES, "pinned entry count");
    assert_eq!(
        out.len().to_string(),
        header(&text, "# scripts:"),
        "scripts header"
    );
    out
}

#[test]
fn vectors_are_the_signing_corpus() {
    let vectors = read_vectors();
    let corpus = sign_corpus();
    assert_eq!(
        vectors.iter().map(|v| &v.name).collect::<Vec<_>>(),
        corpus.iter().map(|(n, _)| n).collect::<Vec<_>>(),
        "one vector per signing script"
    );
    for (v, (_, script)) in vectors.iter().zip(&corpus) {
        assert_eq!(
            &v.script, script,
            "{}: the vector's script is the file",
            v.name
        );
    }
}

#[test]
fn replay_signing_vectors() {
    for v in read_vectors() {
        let dir = scratch("sign-frozen");
        let rust = runner::run(&v.script, &dir).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(
            rust.results.len(),
            v.results.len(),
            "{}: record count",
            v.name
        );
        for (g, r) in v.results.iter().zip(&rust.results) {
            check_record(&v.name, g, r);
        }
        check_wallet_draws(&v.name, &v.script, &v.results, &rust.results);
        let rust_cps: Vec<(String, String)> = rust
            .checkpoints
            .iter()
            .map(|(n, pe)| (n.clone(), covered_digest(pe)))
            .collect();
        assert_eq!(rust_cps, v.checkpoints, "{}: checkpoint exports", v.name);
        let ex = purse_export_check::parse(&rust.export).expect("Rust export parses");
        check_privcheck(&ex).unwrap_or_else(|e| panic!("{}: Rust export: {e}", v.name));
        check_rust_uncompared(&ex).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(
            covered_digest(&rust.export),
            v.covered,
            "{}: export",
            v.name
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Regenerates the vectors from the oracle, checking that the Rust runner
/// agrees with every record and export before writing.
#[test]
#[ignore = "regenerates tests/data from the Go oracle"]
fn regenerate_signing_vectors() {
    if std::env::var_os("PURSE_UDB_REGEN").is_none() {
        eprintln!("set PURSE_UDB_REGEN=1 to regenerate");
        return;
    }
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let corpus = sign_corpus();
    let mut body = String::new();
    let mut entries = 0usize;
    for (name, script) in &corpus {
        let dir = scratch("sign-regen");
        let (results, pe) = go_run(&mut o, script, &dir.join("go"));
        let rust = runner::run(script, &dir.join("rust")).expect("Rust runner");
        assert_eq!(results.len(), rust.results.len(), "{name}: record count");
        for (g, r) in results.iter().zip(&rust.results) {
            check_record(name, g, r);
        }
        check_wallet_draws(name, script, &results, &rust.results);
        let checkpoints = go_checkpoints(&results, &dir.join("go"));
        compare_checkpoints(name, &checkpoints, &rust.checkpoints);
        compare_exports(name, &pe, &rust.export);
        let _ = writeln!(body, "name {name}");
        let _ = writeln!(
            body,
            "script {}",
            serde_json::to_string(script).expect("json")
        );
        for r in &results {
            let _ = writeln!(body, "result {}", serde_json::to_string(r).expect("json"));
        }
        for (cp, text) in &checkpoints {
            let _ = writeln!(body, "checkpoint {cp} {}", covered_digest(text));
        }
        let _ = writeln!(body, "covered {}", covered_digest(&pe));
        entries += results.len();
        let _ = std::fs::remove_dir_all(&dir);
    }
    let mut text = String::new();
    for l in [
        "# Signing operation-script vectors of purse-udb's runner over purse-wallet".to_owned(),
        "# (records in the format of docs/adr/0002-operation-script-format.md).".to_owned(),
        "#".to_owned(),
        format!(
            "# Every result line is a line of the results.jsonl that tools/oracle/cmd/oprunner, built with {REFERENCE_GO},"
        ),
        format!(
            "# wrote for the script line above it, running dcrwallet {DCRWALLET_PARITY_COMMIT}'s wallet package"
        ),
        "# (its copy) over wallet/udb; each checkpoint line names the digest of what the".to_owned(),
        "# export comparison compares in Go's export at that checkpoint, and the covered".to_owned(),
        "# line the same of Go's final export. The scripts are tests/data/signscripts.".to_owned(),
        "# Regenerate with:".to_owned(),
        "#   PURSE_UDB_REGEN=1 PURSE_REQUIRE_ORACLE=1 cargo test -p purse-udb --test wallet_sign \\"
            .to_owned(),
        "#       -- --ignored regenerate_signing_vectors".to_owned(),
        "# which also checks that the Rust runner agrees. Do not edit by hand. Signing is".to_owned(),
        "# RFC 6979 deterministic, so regeneration reproduces this file byte for byte.".to_owned(),
        format!("# scripts: {}", corpus.len()),
        format!("# entries: {entries}"),
    ] {
        text.push_str(&l);
        text.push('\n');
    }
    let _ = writeln!(text, "# body-sha256: {}", body_sha256(&body));
    text.push_str(&body);
    std::fs::write(data_dir().join(VECTORS), text).expect("write vectors");
}

// ---------------------------------------------------------------------------
// Divergences, Go's record beside dcr-purse's.

/// `00..01`, `00..02`: private keys the pinning scripts supply or import.
const K1: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const K2: &str = "0000000000000000000000000000000000000000000000000000000000000002";

/// A simnet wallet funded by one mined transaction `fund` paying derived
/// addresses 0/0/0 and 0/0/1, then `ops` (which open the session).
fn pin_script(name: &str, before: &[Value], ops: &[Value]) -> Value {
    let mut all = vec![
        json!({"op": "mgr.unlock", "pass": "private"}),
        json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 2, "branch": 0}),
    ];
    all.extend_from_slice(before);
    all.extend([
        json!({"op": "mgr.lock"}),
        json!({"op": "store.extend_main_chain", "label": "b1"}),
        json!({"op": "tx.build", "label": "fund", "inputs": [{"prev": {"tx": "a1".repeat(32), "index": 0}, "value": 400_000}],
            "outputs": [{"value": 100_000, "pay": {"acct": 0, "branch": 0, "index": 0}},
                        {"value": 200_000, "pay": {"acct": 0, "branch": 0, "index": 1}}]}),
        json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}),
    ]);
    all.extend_from_slice(ops);
    all.push(json!({"op": "wallet.close"}));
    json!({
        "format": "purse-opscript 1",
        "name": name,
        "setup": {"network": "simnet", "seed": "74".repeat(32), "pubpass": "public",
                  "privpass": "private", "rand": "74".repeat(32), "clock": 1_796_000_000},
        "ops": all,
    })
}

/// Runs `script` on both sides; checks every record but those at
/// `divergent` with [`check_record`] and returns the two record lists.
fn run_pinned(script: &Value, divergent: &[usize]) -> Option<(Vec<Value>, Vec<Value>)> {
    let mut o = oracle_or_skip("oprunner")?;
    let dir = scratch("sign-pin");
    let (go, go_pe) = go_run(&mut o, script, &dir.join("go"));
    let rust = runner::run(script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len(), "record count");
    for (i, (g, r)) in go.iter().zip(&rust.results).enumerate() {
        if !divergent.contains(&i) {
            check_record("pinned", g, r);
        }
    }
    check_wallet_draws("pinned", script, &go, &rust.results);
    compare_exports("pinned", &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
    Some((go, rust.results))
}

/// The index of the first operation named `op` in `script`.
fn op_index(script: &Value, op: &str, nth: usize) -> usize {
    script["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .enumerate()
        .filter(|(_, o)| o["op"] == op)
        .nth(nth)
        .map(|(i, _)| i)
        .expect("operation present")
}

/// QK-0201: with a supplied key map that lacks a needed key, Go's error
/// prints every supplied WIF (`have map[<addr>:<wif> ...]`); dcr-purse
/// prints `[redacted]` in place of each and keeps the rest of Go's text.
#[test]
fn missing_supplied_key_redacts_the_wifs_go_prints() {
    let script = pin_script(
        "QK-0201: the supplied key map in the missing-key error",
        &[],
        &[
            json!({"op": "tx.build", "label": "sp", "inputs": [{"prev": {"tx": "fund", "index": 0}, "value": 100_000},
                {"prev": {"tx": "fund", "index": 1}, "value": 200_000}], "outputs": [{"value": 290_000, "pay": {"acct": 0, "branch": 0, "index": 2}}]}),
            json!({"op": "wallet.open"}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({"op": "wallet.sign_transaction", "tx": "sp", "keys": [{"key": K2, "scheme": 0}, {"key": K1, "scheme": 2}]}),
        ],
    );
    let i = op_index(&script, "wallet.sign_transaction", 0);
    let Some((go, rust)) = run_pinned(&script, &[i]) else {
        return;
    };
    let (g, r) = (&go[i]["ok"], &rust[i]["ok"]);
    eprintln!("Go:   {}", g["errors"]);
    eprintln!("Rust: {}", r["errors"]);
    let wifs: Vec<&str> = g["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .map(|k| k.as_str().expect("wif"))
        .collect();
    assert_eq!(wifs.len(), 2);
    let errs = g["errors"].as_array().expect("errors");
    assert_eq!(errs.len(), 2, "both inputs miss their key");
    let mut go_redacted = g.clone();
    for (n, e) in errs.iter().enumerate() {
        let text = e["text"].as_str().expect("text");
        assert!(text.contains("no key for address (needed: "), "{text}");
        let mut red = text.to_owned();
        for w in &wifs {
            assert!(text.contains(w), "Go prints the supplied WIF {w}: {text}");
            red = red.replace(w, purse_wallet::REDACTED);
        }
        let rt = r["errors"][n]["text"].as_str().expect("Rust text");
        assert!(
            wifs.iter().all(|w| !rt.contains(w)),
            "Rust prints no WIF: {rt}"
        );
        go_redacted["errors"][n]["text"] = json!(red);
    }
    assert_eq!(&go_redacted, r, "every other part of the record is Go's");
}

/// QK-0493: an input whose previous output index is past the outputs of the
/// stored transaction. Go indexes past the end and panics, after signing
/// the inputs before it; dcr-purse returns the same transaction (the
/// inputs before it signed, those after untouched) and a fatal error with
/// the kind of Go's missing-transaction error and a text of its own.
#[test]
fn previous_output_past_the_outputs_is_an_error_where_go_panics() {
    let script = pin_script(
        "QK-0493: a previous output index past the outputs",
        &[],
        &[
            json!({"op": "tx.build", "label": "sp", "inputs": [{"prev": {"tx": "fund", "index": 0}, "value": 100_000},
                {"prev": {"tx": "fund", "index": 5}, "value": 1}, {"prev": {"tx": "fund", "index": 1}, "value": 200_000}],
                "outputs": [{"value": 290_000, "pay": {"acct": 0, "branch": 0, "index": 2}}]}),
            json!({"op": "wallet.open"}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({"op": "wallet.sign_transaction", "tx": "sp"}),
        ],
    );
    let i = op_index(&script, "wallet.sign_transaction", 0);
    let Some((go, rust)) = run_pinned(&script, &[i]) else {
        return;
    };
    eprintln!("Go:   {}", go[i]);
    eprintln!("Rust: {}", rust[i]);
    assert_eq!(go[i]["err"]["kind"], "Panic");
    assert_eq!(
        go[i]["err"]["text"], "runtime error: index out of range",
        "Go's panic (the runner's canonical text)"
    );
    let r = &rust[i]["ok"];
    let fund = go[op_index(&script, "tx.build", 0)]["ok"]["hash"]
        .as_str()
        .expect("fund hash")
        .to_owned();
    assert_eq!(
        r["fatal"],
        json!({"kind": "Other", "text": format!(
            "wallet.SignTransaction: {fund}:5 {} 2 outputs",
            purse_wallet::PREV_OUTPUT_OUT_OF_RANGE
        )})
    );
    assert_eq!(r["errors"], json!([]));
    // The first input is signed, the other two are not.
    let tx = purse_testutil::unhex(r["tx"].as_str().expect("tx"));
    let (m, _) = dcroxide_wire::MsgTx::from_bytes(&tx).expect("signed transaction");
    assert!(!m.tx_in[0].signature_script.is_empty());
    assert!(m.tx_in[1].signature_script.is_empty());
    assert!(m.tx_in[2].signature_script.is_empty());
}

/// Spec 08 §13 item 11: `CreateSignature` for an input index past the
/// inputs with `SigHashAnyOneCanPay`. Go's signature hash slices past the
/// inputs and panics; dcr-purse returns an `Invalid` error. (Without
/// `SigHashAnyOneCanPay` both sides return a signature; the corpus holds
/// that case.)
#[test]
fn create_signature_past_the_inputs_with_anyonecanpay_is_invalid_where_go_panics() {
    let script = pin_script(
        "CreateSignature past the inputs with SigHashAnyOneCanPay",
        &[],
        &[
            json!({"op": "tx.build", "label": "sp", "inputs": [{"prev": {"tx": "fund", "index": 0}, "value": 100_000},
                {"prev": {"tx": "fund", "index": 1}, "value": 200_000}], "outputs": [{"value": 290_000, "pay": {"acct": 0, "branch": 0, "index": 2}}]}),
            json!({"op": "wallet.open"}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({"op": "wallet.create_signature", "tx": "sp", "index": 2, "hash_type": 0x81,
                   "addr": {"acct": 0, "branch": 0, "index": 0}, "prev_pay": {"acct": 0, "branch": 0, "index": 0}}),
            json!({"op": "wallet.create_signature", "tx": "sp", "index": 2, "hash_type": 0x82,
                   "addr": {"acct": 0, "branch": 0, "index": 0}, "prev_pay": {"acct": 0, "branch": 0, "index": 0}}),
            json!({"op": "wallet.create_signature", "tx": "sp", "index": 2, "hash_type": 0x01,
                   "addr": {"acct": 0, "branch": 0, "index": 0}, "prev_pay": {"acct": 0, "branch": 0, "index": 0}}),
        ],
    );
    let i = op_index(&script, "wallet.create_signature", 0);
    let Some((go, rust)) = run_pinned(&script, &[i, i + 1]) else {
        return;
    };
    for j in [i, i + 1] {
        eprintln!("Go:   {}", go[j]);
        eprintln!("Rust: {}", rust[j]);
        assert_eq!(go[j]["err"]["kind"], "Panic");
        assert_eq!(
            go[j]["err"]["text"], "runtime error: slice bounds out of range",
            "Go's panic (the runner's canonical text)"
        );
        assert_eq!(
            rust[j]["err"],
            json!({"kind": "Invalid", "text": "wallet.CreateSignature: invalid operation: cannot sign input 2 of a transaction with 2 inputs: the input index is out of range"})
        );
    }
    // Without SigHashAnyOneCanPay: a signature on both sides.
    assert!(go[i + 2]["ok"]["sig"].is_string());
    assert_eq!(comparable(&go[i + 2]), comparable(&rust[i + 2]));
}

/// QK-0682 in the four signing calls the operations run (`signP2PKHMsgTx`,
/// which no operation runs, is pinned in `purse-wallet`'s `tests/sign.rs`):
/// an imported private key of zero (its public key the point at infinity,
/// encoded 0x02 and 32 zero bytes). Go signs with it; dcr-purse refuses
/// with `invalid privkey`, as `purse-txauthor` refuses such a key for a
/// transaction. With no hash to sign, `SignHashes` returns the same on both
/// sides. `CreateSignature` returns an error where Go returns a signature.
/// `SignTransaction` over a P2PKH previous script of the key (supplied)
/// differs in more than the text: Go signs the input, its script check then
/// fails, and the engine's text is both the input's error and the fatal
/// error; dcr-purse records `invalid privkey` for the input, leaves it
/// unsigned and checks nothing, so no fatal error is returned.
#[test]
fn a_zero_key_is_refused_where_go_signs() {
    let script = pin_script(
        "QK-0682: a zero private key in message, hash and transaction signing",
        &[json!({"op": "mgr.import_private_key", "key": "00".repeat(32), "label": "k0"})],
        &[
            json!({"op": "tx.build", "label": "sp", "inputs": [{"prev": {"tx": "fund", "index": 0}, "value": 100_000}],
                "outputs": [{"value": 90_000, "pay": {"acct": 0, "branch": 0, "index": 2}}]}),
            json!({"op": "wallet.open"}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({"op": "wallet.sign_hashes", "hashes": [], "addr": {"ref": "k0"}}),
            json!({"op": "wallet.sign_hashes", "hashes": ["5a".repeat(32)], "addr": {"ref": "k0"}}),
            json!({"op": "wallet.sign_message", "msg": "zero", "addr": {"ref": "k0"}}),
            json!({"op": "wallet.create_signature", "tx": "sp", "index": 0, "hash_type": 1,
                   "addr": {"ref": "k0"}, "prev_pay": {"ref": "k0"}}),
            json!({"op": "wallet.sign_transaction", "tx": "sp",
                   "prev_scripts": [{"outpoint": {"tx": "fund", "index": 0}, "pay": {"ref": "k0"}}]}),
        ],
    );
    let i = op_index(&script, "wallet.sign_hashes", 1);
    let c = op_index(&script, "wallet.create_signature", 0);
    let t = op_index(&script, "wallet.sign_transaction", 0);
    let Some((go, rust)) = run_pinned(&script, &[i, i + 1, c, t]) else {
        return;
    };
    let pk0 = format!("02{}", "00".repeat(32));
    assert_eq!(go[i - 1]["ok"], json!({"sigs": [], "pubkey": pk0}));
    for j in [i, i + 1, c, t] {
        eprintln!("Go:   {}", go[j]);
        eprintln!("Rust: {}", rust[j]);
    }
    assert_eq!(
        go[i]["ok"]["pubkey"],
        json!(pk0),
        "Go signs with the zero key"
    );
    assert_eq!(go[i]["ok"]["sigs"].as_array().map(Vec::len), Some(1));
    assert!(go[i + 1]["ok"].is_string(), "Go signs the message");
    assert_eq!(
        rust[i]["err"],
        json!({"kind": "Other", "text": purse_wallet::ZERO_KEY_TEXT})
    );
    assert_eq!(
        rust[i + 1]["err"],
        json!({"kind": "Other", "text": format!("wallet.SignMessage: {}", purse_wallet::ZERO_KEY_TEXT)})
    );

    // CreateSignature: Go's signature and the infinity encoding; an error
    // here.
    assert_eq!(go[c]["ok"]["pubkey"], json!(pk0), "Go signs: {}", go[c]);
    assert!(go[c]["ok"]["sig"].is_string());
    assert_eq!(
        rust[c]["err"],
        json!({"kind": "Other", "text": format!("wallet.CreateSignature: {}", purse_wallet::ZERO_KEY_TEXT)})
    );

    // SignTransaction: Go signs and its check fails, fatally; here the
    // input is refused and left unsigned, and the call has no fatal error.
    let engine = "wallet.SignTransaction: false stack entry at end of script execution";
    let (g, r) = (&go[t]["ok"], &rust[t]["ok"]);
    assert_eq!(
        g["errors"],
        json!([{"input": 0, "kind": "Other", "text": engine}])
    );
    assert_eq!(g["fatal"], json!({"kind": "Other", "text": engine}));
    let sig_script = |rec: &Value| {
        let tx = purse_testutil::unhex(rec["tx"].as_str().expect("tx"));
        let (m, _) = dcroxide_wire::MsgTx::from_bytes(&tx).expect("transaction");
        purse_testutil::hex(&m.tx_in[0].signature_script)
    };
    assert!(
        sig_script(g).ends_with(&pk0),
        "Go's signature script pushes the infinity encoding: {}",
        sig_script(g)
    );
    assert_eq!(
        r["errors"],
        json!([{"input": 0, "kind": "Other", "text": format!("wallet.SignTransaction: {}", purse_wallet::ZERO_KEY_TEXT)}])
    );
    assert_eq!(r["fatal"], Value::Null);
    assert_eq!(sig_script(r), "", "the input is left unsigned");
}
