// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `dcroxide-mempool` acceptance checks for `dcr-purse` transaction corpora
//! (OQ3 (a), `docs/PARITY.md` "Mempool acceptance harness").

use std::path::PathBuf;

use purse_mempool_dcroxide::{VerdictKind, header_value, judge_case, parse_body, parse_cases_file};
use serde_json::Value;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn dcrd_verdict_outcome(v: &Value) -> String {
    let kinds = || {
        format!(
            "{}/{}",
            v["kind"].as_str().expect("kind"),
            v["chain"].as_str().expect("chain")
        )
    };
    match v["verdict"].as_str().expect("verdict") {
        "accepted" => "accepted".to_owned(),
        "rejected" => kinds(),
        "funding-invalid" => format!("funding-invalid:{}", kinds()),
        other => panic!("unexpected verdict {other:?}"),
    }
}

/// Phase 4 exit mempool acceptance (P11b): every one of the 27 produced
/// transactions in `crates/purse-udb/tests/data/phase4_mempool_cases.txt`
/// must be accepted by `dcroxide-mempool` on simnet with standardness enforced
/// (`accept_non_std = false`) and `min_relay_tx_fee = 1e4` atoms/kB, matching
/// the frozen `dcrd` verdicts at both `46e9df48109a` and `release-v2.1.7`.
#[test]
fn phase4_cases_all_accepted_by_dcroxide_mempool() {
    let cases_text = read_repo_file("crates/purse-udb/tests/data/phase4_mempool_cases.txt");
    let (cases_hash, cases) = parse_cases_file(&cases_text).expect("parse phase4 cases");
    assert_eq!(cases.len(), 27, "pinned Phase 4 produced transaction count");

    for verdict_rel in [
        "crates/purse-udb/tests/data/phase4_mempool_verdicts_46e9df48.txt",
        "crates/purse-udb/tests/data/phase4_mempool_verdicts_v2.1.7.txt",
    ] {
        let verdicts_text = read_repo_file(verdict_rel);
        assert_eq!(
            header_value(&verdicts_text, "# cases-body-sha256:"),
            Some(cases_hash.as_str()),
            "{verdict_rel}: cases-body-sha256 mismatch"
        );
        let (vlines, vhash) = parse_body(&verdicts_text);
        assert_eq!(
            header_value(&verdicts_text, "# body-sha256:"),
            Some(vhash.as_str()),
            "{verdict_rel}: body-sha256 mismatch"
        );
        assert_eq!(vlines.len(), cases.len(), "{verdict_rel}: entry count");

        for (c, vline) in cases.iter().zip(&vlines) {
            let dv: Value = serde_json::from_str(vline).expect("verdict json");
            assert_eq!(dv["name"].as_str(), Some(c.name.as_str()));
            assert_eq!(
                dv["verdict"].as_str(),
                Some("accepted"),
                "{verdict_rel}: case {} not accepted by dcrd: {dv}",
                c.name
            );
            let verdict = judge_case(c).unwrap_or_else(|e| panic!("{}: {e}", c.name));
            assert_eq!(
                verdict.outcome,
                VerdictKind::Accepted,
                "dcroxide-mempool rejected Phase 4 case {}: {:?}",
                c.name,
                verdict.outcome
            );
            assert_eq!(
                dv["hash"].as_str(),
                Some(verdict.hash.as_str()),
                "{verdict_rel}: tx hash mismatch for {}",
                c.name
            );
        }
    }
    eprintln!(
        "dcroxide-mempool: all {} Phase 4 wallet transactions accepted (matching dcrd 46e9df48 and release-v2.1.7)",
        cases.len()
    );
}

/// Negative controls on the Phase 4 cases: proves the `dcroxide-mempool`
/// harness actually enforces standardness (`accept_non_std = false`),
/// script validation, and missing-input rejection (`allow_orphan = false`)
/// rather than blindly accepting transactions.
#[test]
fn phase4_negative_controls_are_rejected() {
    let cases_text = read_repo_file("crates/purse-udb/tests/data/phase4_mempool_cases.txt");
    let (_, cases) = parse_cases_file(&cases_text).expect("parse phase4 cases");

    let base = cases
        .iter()
        .find(|c| c.name == "plain-send-single-change")
        .expect("plain-send-single-change");

    // 1. Standardness: a non-standard output script (`OP_1`) is rejected with
    //    `ErrNonStandard` (proving `accept_non_std = false` is enforced).
    let mut non_std = base.clone();
    let mut tx = purse_mempool_dcroxide::decode_tx(&non_std.tx).expect("decode tx");
    tx.tx_out[0].pk_script = vec![0x51];
    non_std.tx = tx.serialize().iter().map(|b| format!("{b:02x}")).collect();
    let verdict = judge_case(&non_std).expect("judge non-standard tx");
    assert_eq!(
        verdict.outcome_tag(),
        "ErrNonStandard/",
        "expected non-standard output to be rejected with ErrNonStandard/, got {:?}",
        verdict.outcome
    );

    // 2. Script verification: flipping a byte in the signature script fails
    //    `/ErrScriptValidation`.
    let mut bad_sig = base.clone();
    let mut tx = purse_mempool_dcroxide::decode_tx(&bad_sig.tx).expect("decode tx");
    tx.tx_in[0].signature_script[10] ^= 0xff;
    bad_sig.tx = tx.serialize().iter().map(|b| format!("{b:02x}")).collect();
    let verdict = judge_case(&bad_sig).expect("judge bad-signature tx");
    assert_eq!(
        verdict.outcome_tag(),
        "/ErrScriptValidation",
        "expected corrupted signature to fail /ErrScriptValidation, got {:?}",
        verdict.outcome
    );

    // 3. Missing funding (`allow_orphan = false`): rejected as an orphan.
    let mut orphan = base.clone();
    orphan.funding.clear();
    let verdict = judge_case(&orphan).expect("judge unfunded tx");
    assert_eq!(
        verdict.outcome_tag(),
        "ErrOrphan/",
        "expected unfunded transaction to be rejected with ErrOrphan/, got {:?}",
        verdict.outcome
    );
}

/// Cross-check against the 751 `purse-txauthor` seed cases and their frozen
/// dcrd `46e9df48109a` verdicts (`crates/purse-txauthor/tests/data/mempool_verdicts.txt`):
/// every single verdict (accepted, rejected with exact mempool/chain error kind,
/// and funding-invalid with exact funding index and chain error kind) matches
/// `dcrd` 1-for-1 on `dcroxide-mempool`.
#[test]
fn txauthor_seed_verdicts_match_dcrd() {
    let cases_text = read_repo_file("crates/purse-txauthor/tests/data/mempool_cases.txt");
    let verdicts_text = read_repo_file("crates/purse-txauthor/tests/data/mempool_verdicts.txt");
    let (cases_hash, cases) = parse_cases_file(&cases_text).expect("parse txauthor cases");
    assert_eq!(
        header_value(&verdicts_text, "# cases-body-sha256:"),
        Some(cases_hash.as_str()),
        "mempool_verdicts.txt cases-body-sha256 mismatch"
    );
    let (vlines, vhash) = parse_body(&verdicts_text);
    assert_eq!(
        header_value(&verdicts_text, "# body-sha256:"),
        Some(vhash.as_str()),
        "mempool_verdicts.txt body-sha256 mismatch"
    );
    assert_eq!(vlines.len(), cases.len(), "one verdict per case");

    let mut accepted = 0usize;
    let mut rejected = 0usize;
    let mut funding_invalid = 0usize;
    for (c, vline) in cases.iter().zip(&vlines) {
        let dv: Value = serde_json::from_str(vline).expect("verdict json");
        assert_eq!(dv["name"].as_str(), Some(c.name.as_str()));
        let got = judge_case(c).unwrap_or_else(|e| panic!("{}: {e}", c.name));
        assert_eq!(
            dv["hash"].as_str(),
            Some(got.hash.as_str()),
            "{}: tx hash mismatch",
            c.name
        );
        assert_eq!(
            got.outcome_tag(),
            dcrd_verdict_outcome(&dv),
            "{}: dcroxide-mempool outcome differs from dcrd: got {:?}, dcrd {}",
            c.name,
            got.outcome,
            dv
        );
        match got.outcome {
            VerdictKind::Accepted => accepted += 1,
            VerdictKind::Rejected { .. } => rejected += 1,
            VerdictKind::FundingInvalid { funding, .. } => {
                assert_eq!(
                    dv["funding"].as_u64(),
                    Some(funding as u64),
                    "{}: funding index mismatch",
                    c.name
                );
                funding_invalid += 1;
            }
        }
    }
    assert_eq!(
        (accepted, rejected, funding_invalid),
        (27, 690, 34),
        "pinned txauthor seed verdict totals"
    );
    eprintln!(
        "dcroxide-mempool: all {} txauthor seed verdicts ({accepted} accepted, {rejected} rejected, {funding_invalid} funding-invalid) match dcrd 46e9df48",
        cases.len()
    );
}
