// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The live differential of the address manager against dcrwallet
//! (ADR-0002 section 6): each operation script runs through Go's
//! `tools/oracle/cmd/oprunner` (dcrwallet's own udb on bbolt) and through
//! this crate's runner (`tests/support/runner.rs`, over `purse-store`), and
//!
//! 1. every operation's record must be equal: the same value, or an error
//!    of the same kind and text, `drawn` aside, which
//!    `support::compare::check_wallet_draws` compares exactly for every
//!    record (ADR-0002 open item 2, its dated note of 2026-11-29: the Rust
//!    runner's address manager draws from Go's stream, in Go's order);
//! 2. the two final logical exports must be equal, section by section,
//!    under the masked observable profile (ADR-0001 section 8: sealed
//!    values, salts and digests masked, write-only fields projected out),
//!    for every section the Rust producer covers, with every `[privcheck]`
//!    verdict `yes` on both sides, which is what makes the masked profile
//!    a proof that the sealed secrets are the same keys; and then
//!    unmasked, every salt, digest and sealed value equal, since both
//!    sides draw from Go's stream in Go's order
//!    (`support::compare::compare_exports_exact`).
//!
//! The hand-written scripts are `tests/data/opscripts/*.json`; the generated
//! ones (`tests/support/generator.rs`) vary the network (all four), the coin type
//! (half of them upgrade to SLIP0044 first), seed (16 to 64 bytes),
//! passphrases and the order of operations, from `PURSE_TEST_SEED`
//! (`PURSE_UDB_SCRIPTS` sets how many). They draw account, address and
//! import arguments from small sets, so that names collide, imported keys
//! are recorded again as derived addresses, and lookups hit and miss; they
//! never pass an account Go's marking methods panic on
//! (`divergences_from_go_are_as_recorded` covers those), and never upgrade
//! the coin type after recording an address of account 0
//! (`coin_type_upgrade_rederives_legacy_rows` covers that, QK-0760).
//! Generated watching-only scripts, generated passphrase scripts (per-
//! account passphrases and imported voting accounts) and generated
//! passphrase-change scripts run the same way (`PURSE_UDB_WO_SCRIPTS`,
//! `PURSE_UDB_PASS_SCRIPTS`, `PURSE_UDB_CHANGE_SCRIPTS`), each family
//! excluding exactly the inputs of the divergences its pinning tests cover,
//! but for QK-0160 (`lock_drops_account_keys_on_a_locked_wallet`): the
//! passphrase and passphrase-change families draw no `mgr.lock` where a
//! conservative model of the lock state says the wallet may be locked, or
//! is watching-only, while an account's own passphrase may have opened its
//! key (`support::generator`, `LockModel`).
//!
//! The transaction store's first slice runs the same way: its hand-written
//! scripts (`28` to `31`), generated scripts (`tests/support/txgen.rs`,
//! `PURSE_UDB_TX_SCRIPTS`) and the same with operations in `update` and
//! `view` groups (`PURSE_UDB_TX_GROUP_SCRIPTS`), never tolerating a kind
//! dcr-purse returns where Go panics, which the Rust runner refuses
//! (`a_group_member_may_not_tolerate_a_panic_stand_in`);
//! `an_unmined_coinbase_conflicts_with_votes` pins QK-0780 (coinbases and
//! treasury spends) and QK-0087's dropped treasury spend, and
//! `a_transaction_mined_twice_and_rolled_back_is_mined_and_unmined`
//! QK-0781. The credit slice adds the hand-written scripts `32` to `34`,
//! generated scripts that draw its operations too
//! (`generate_txstore_credits`, `PURSE_UDB_TX_CREDIT_SCRIPTS`, and in
//! groups `PURSE_UDB_TX_CREDIT_GROUP_SCRIPTS`), which avoid by construction
//! the sequences of its divergences (QK-0082 and QK-0081 with QK-0782,
//! decided; QK-0101 and QK-0783, decided by the project owner on
//! 2026-11-24), four pinning tests of
//! those divergences,
//! `a_same_block_spend_chain_invalidated_leaves_no_dangling_unspent`
//! (QK-0082), `credits_off_the_main_chain_or_without_a_record_are_refused`
//! (QK-0783), `invalidated_credits_of_a_detached_block_do_not_come_back`
//! (QK-0782) and
//! `a_spender_below_its_funder_is_refused_where_go_fabricates_a_credit`
//! (QK-0101), and two of Go defects it reproduces, every record and the
//! export equal: `a_revalidated_transaction_also_unmined_is_counted_twice`
//! (QK-0734, QK-0736; since the selection slice
//! `a_revalidated_transaction_drops_its_unmined_copy`, which shows Go's
//! state beside dcr-purse's, QK-0734 being fixed: every record up to the
//! approval equal, no export compared) and
//! `a_revalidated_credit_a_ticket_of_its_block_spends_is_unspent_again`
//! (QK-0785). The commitment and multisig slice adds the hand-written
//! scripts `35` and `36`, generated scripts drawing its operations too
//! (`generate_txstore_cms`, `PURSE_UDB_TX_CMS_SCRIPTS`, and in groups
//! `PURSE_UDB_TX_CMS_GROUP_SCRIPTS`), and the pinning test of its one
//! divergence, `a_multisig_block_of_the_zero_hash_is_refused`. The
//! selection slice adds the hand-written script `37`, generated scripts
//! drawing the selections (`generate_txstore_select`), and
//! `a_revalidated_transaction_merges_what_only_its_unmined_copy_holds`,
//! which shows Go's state beside dcr-purse's for the rows QK-0734's fix
//! merges that only the unmined copy holds (and pins QK-0789), and
//! `a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice`,
//! which pins QK-0781's doubled output in the UTXO queries and selection
//! on both sides (reproduced; QK-0734's fix does not reach it). The
//! consistency check of the transaction tables (ADR-0018 BK4) adds
//! `a_spender_inserted_again_over_a_twice_credited_funder_matches_go`
//! (QK-0095 over QK-0781, every record and the export equal) and
//! `a_spender_of_a_detached_block_mined_again_at_its_height_differs_from_go`,
//! which shows Go's records beside dcr-purse's where that state, rolled
//! back, makes the store's spender without a block hash differ (PARITY.md,
//! kept as a recorded divergence: decided, project owner, 2026-11-28), and
//! `a_funder_s_block_revalidated_over_a_twice_credited_funder_matches_go`
//! (that state with the funder's block disapproved and approved again: an
//! unspent output whose credit names a spender with no debit, or whose
//! debit spends the outpoint's credit at another height).
//!
//! The auxiliary records add the hand-written scripts `39` to `41` (VSP
//! tickets, treasury policies, agenda preferences, with groups and
//! reopens), `auxiliary_records_at_the_key_limit_match_go`, kept out of
//! the corpus for the size of its strings, and
//! `a_tolerated_vsp_ticket_refusal_is_refused_by_the_rust_runner`, which
//! shows Go's partial write before its refusal of an empty VSP host
//! (QK-0122) and the Rust runner's refusal of a group that tolerates it,
//! and generated scripts (`tests/support/auxgen.rs`,
//! `PURSE_UDB_AUX_SCRIPTS`) and the same in groups
//! (`PURSE_UDB_AUX_GROUP_SCRIPTS`), whose members never tolerate that
//! refusal.
//!
//! Same-seed creation (ADR-0001 section 8) runs the creation matrix
//! (`support::generator::creation_set`: seed lengths and kinds, public
//! passphrases, and the creation flows: `Initialize` alone, the birth rows
//! `dcrwallet --create` writes for a restored and a new seed, and
//! watching-only creation, on all four networks) through both runners'
//! creation entry points, `same_seed_creation_matches_go`;
//! `creation_flows_write_walletsetups_birth_rows` checks Go's birth row of
//! each flow against `walletsetup.go`'s; `creation_draws_on_gos_stream`
//! checks, as a diagnostic no comparison depends on, that the creation,
//! the opening and the flow's operations draw Go's bytes in Go's order
//! when both read Go's stream (ADR-0002 open item 2).
//!
//! The wallet shapes (Phase 3 audit, WB9) add the hand-written scripts
//! `42` to `59` (`tests/support/sweep.rs`, `SHAPES`: accounts, imported
//! keys and scripts, a watching-only wallet's imported public keys,
//! voting accounts, tickets in every state, multisig across a rollback,
//! auxiliary records, unmined and unpublished transactions, and one
//! wallet holding all of them but the watching-only imports, each on
//! simnet and testnet3), which run with the corpus;
//! `shape_sweep_matches_go` runs each followed by its `udb`-level sweep
//! (reads over the accounts, addresses, transactions, outpoints, tickets
//! and auxiliary records of the shape's export), and
//! `shape_corpus_is_complete` checks that each named shape's script exists
//! and runs its defining operations, as many times as the script does,
//! with the few arguments that can be read from the script alone: an
//! imported xpub account's rename, enough extended blocks for a ticket to
//! expire, a rollback reaching a block with a multisig output or a mined
//! spend of one, and a mined double spend of an unmined transaction that
//! has an unmined child (`shape_definition_check_catches_a_lost_defining_op`
//! holds the check to scripts that lost one). The states the operations
//! reach (a ticket's block, what the rollback undid, what the double spend
//! removed) are checked on each run's store and records by
//! `sweep::check_run`, in `replay_shape_sweep_vectors` and
//! `shape_sweep_matches_go`, and
//! `shape_run_check_catches_a_lost_rollback_or_double_spend` holds that
//! check to runs whose rollback or double spend no longer has its effect.
//! `extend_count_is_plain_extends`
//! holds `store.extend_main_chain`'s `count` (ADR-0002, addendum
//! 2026-11-27), with which the ticket shapes reach maturity and expiry, to
//! the plain calls it stands for.
//!
//! The Phase 0 Go corpus (`crates/purse-export-check/tests/data/opscripts`,
//! ADR-0002 section 6, item 3) runs too, `go_corpus_scripts_match_go`:
//! every script the Rust runner takes, whole, and the part before the
//! refused operation of each script it refuses (`support::gocorpus`,
//! `SKIPPED`, with a reason each), but `15-rollback-bookkeeping`, which
//! `tests/groups.rs` and `tests/frozen.rs` pin. Its `19-wallet-lock` runs
//! the wallet session's lock operations below, whole, and its
//! `20-wallet-sign` the signing operations (`tests/wallet_sign.rs`), whole,
//! and its `21-wallet-select` the input selection operations and
//! `wallet.add_transaction`, whole.
//!
//! The wallet session's configuration, lock state and outpoint locks
//! (ADR-0002, addendum of 2026-11-29; `purse-wallet` under the Rust
//! runner's `runner/walletops.rs`) run as the hand-written scripts `60` to
//! `64` (the four networks and a watching-only wallet) and as generated
//! scripts (`support::walletgen`, `generated_wallet_lock_scripts_match_go`,
//! `PURSE_UDB_WALLET_SCRIPTS`), every record and export equal;
//! `wallet_lock_inherits_lock_all` pins `purse-wallet`'s inherited QK-0160
//! divergence, which the generated scripts never draw.
//!
//! The wallet session's input selection (ADR-0002, addendum "The wallet's
//! input selection"; `purse-wallet`'s `select` module) runs as the
//! hand-written scripts `65` to `68` (the four networks) and as generated
//! scripts (`support::walletgen`, `generate_wallet_select`,
//! `generated_wallet_select_scripts_match_go`,
//! `PURSE_UDB_WALLET_SELECT_SCRIPTS`), every record equal with the
//! selections' `~r` values and `drawn` compared exactly;
//! `a_transaction_mined_twice_and_rolled_back_is_reserved_twice` runs
//! QK-0798 in QK-0781's store state.
//!
//! The address buffers' session operations (ADR-0002, addenda of
//! 2026-11-30) run as the hand-written scripts `69` to `73` and as
//! generated scripts (`support::addrgen`,
//! `generated_wallet_address_scripts_match_go`,
//! `PURSE_UDB_WALLET_ADDR_SCRIPTS`), OQ4 (b) stated in Go's input, the
//! filter loads of the ignore policy and of the branch sync read by
//! `wallet.backend_filter_loads`; the tests `watch_last_loads_the_gap_range_go_skips`,
//! `qk0792_ignore_policy_addresses_are_watched_after_a_reopen` and
//! `failed_sync_moves_only_gos_cursor` show Go's result beside
//! dcr-purse's for QK-0138, QK-0792 and OQ6 (b).
//!
//! The wallet's unmined record path (ADR-0002, addendum "The wallet's
//! unmined record path"; `purse-wallet`'s `unmined` module) runs as the
//! hand-written scripts `74` to `78` (the four networks and a
//! watching-only wallet) and as generated scripts (`support::unminedgen`,
//! `generated_wallet_unmined_scripts_match_go`,
//! `PURSE_UDB_WALLET_UNMINED_SCRIPTS`), every record equal with the
//! recording backend's filter loads and the bytes drawn (the imported
//! scripts' seals) compared exactly, and every checkpoint and final export
//! equal.
//!
//! The wallet's transaction creation and sends (ADR-0002, addendum "The
//! wallet's transaction creation and sends"; `purse-wallet`'s `createtx`
//! module) run as the hand-written scripts `79` to `83` (the four networks
//! and a watching-only wallet), OQ4 (b) stated in the scripts, and as
//! generated scripts (`support::sendgen`,
//! `generated_wallet_send_scripts_match_go`,
//! `PURSE_UDB_WALLET_SEND_SCRIPTS`), every record equal with the
//! transactions, the published transactions, the filter loads and the
//! bytes drawn compared exactly, and every checkpoint and final export
//! equal.
//!
//! The wallet's multisig and consolidation paths (ADR-0002, addendum "The
//! wallet's multisig and consolidation paths"; `purse-wallet`'s
//! `multisig` and `consolidate` modules) run as the hand-written scripts
//! `84` to `88` (the four networks, the mainnet size cap in `87`, and a
//! watching-only wallet) and as generated scripts (`support::msgen`,
//! `generated_wallet_multisig_scripts_match_go`,
//! `PURSE_UDB_WALLET_MULTISIG_SCRIPTS`), OQ5 (b) stated in the scripts
//! (each successful multisig send followed by `wallet.add_transaction` of
//! its transaction), every record equal with the transactions, the
//! published transactions, the filter loads and the bytes drawn compared
//! exactly, and every checkpoint and final export equal;
//! `multisig_sends_record_where_go_does_not`,
//! `a_failure_after_the_multisig_publish_commits_where_go_rolls_back`,
//! `an_unrecordable_multisig_script_commits_where_go_rolls_back`,
//! `a_zero_value_multisig_output_is_credited_on_neither_side` and
//! `a_negative_multisig_output_is_credited_as_go_credits_it` show Go's
//! state beside dcr-purse's for OQ5 (b) (QK-0264, QK-0797, QK-0806) and
//! OQ7 (c) (QK-0793, QK-0807).
//!
//! The wallet's individual split transactions (ADR-0002, addendum "The
//! wallet's individual split transactions"; `purse-wallet`'s `split`
//! module) run as the hand-written scripts `89` to `94` (the four
//! networks, a watching-only wallet, and one of a single account whose
//! filter loads fail) and as generated scripts (`support::splitgen`,
//! `generated_wallet_split_scripts_match_go`,
//! `PURSE_UDB_WALLET_SPLIT_SCRIPTS`), OQ4 (b) stated in the scripts (a
//! `wallet.sync_last_returned_address` after a split whose record does not
//! mark its split address used, and, where the split's own filter load
//! would show the difference, before it: a signed split that succeeds
//! without an output to credit), every record equal with the
//! transactions, the published transactions, the filter loads and the
//! bytes drawn compared exactly, and every checkpoint and final export
//! equal; `a_refused_split_keeps_its_address_returned_where_go_forgets_it`,
//! `a_signed_split_that_marks_nothing_watches_one_address_more` and
//! `with_watch_last_a_split_that_marks_nothing_starts_its_load_later` show
//! Go's state and filter loads beside dcr-purse's for OQ4 (b) (and QK-0272
//! for the unsigned split in the first), and
//! `an_unsigned_split_writes_its_change_row_where_go_drops_it`,
//! `an_unsigned_split_to_its_source_credits_change_without_a_used_split_address`
//! and `an_unsigned_split_credits_its_change_regardless_of_prior_rows`
//! show Go's uncredited change beside dcr-purse's fix (QK-0272, decided
//! 2026-12-02);
//! `split_totals_that_never_end_in_go_are_refused` shows which output
//! totals Go's authoring loop never ends for (QK-0744, QK-0753).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, lengths and generator sizes"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use dcroxide_txscript::stdaddr;
use purse_testutil::serde_json::{Value, json};
use purse_testutil::{SplitMix64, hex, oracle_or_skip};
use purse_udb::addrmgr::ChainParams;
use support::addrgen::{
    ADDR_GEN_OPS, Inserted, generate_wallet_addresses, go_script_stating_oq4b, without_inserted,
};
use support::auxgen::{AUX_GEN_OPS, generate_aux, group_aux};
use support::compare::{comparable, corpus, differential, go_run};
use support::generator::{
    CHANGE_OPS, GEN_OPS, PASS_OPS, Shape, WATCH_OPS, change_kind, generate, generate_change,
    generate_passphrase, generate_watching, watch_kind,
};
use support::gocorpus::{
    GO15, SKIPPED, WALLET_ADDRESSES, WALLET_ADDRESSES_DIVERGENT, check_refusal, go_corpus, prefix,
    skipped,
};
use support::msgen::{
    MS_GEN_OPS, generate_wallet_multisig, multisig_outcomes, state_oq5b_in_script, zero_value_sends,
};
use support::runner::auxops::AUX_OPS;
use support::runner::{self, SUPPORTED};
use support::scratch;
use support::sendgen::{SEND_GEN_OPS, generate_wallet_send, send_outcomes};
use support::splitgen::{
    Oq4b, SPLIT_GEN_OPS, SplitOutcomes, generate_wallet_split, split_outcomes,
};
use support::sweep::{
    Entities, IMPORTED, Kind, SHAPES, check_entities, check_run, entities, mined_double_spends,
    missing_definition, multisig_rollbacks, sweep, ticket_states, wallet_sweep,
};
use support::txgen::{
    CMS_OPS, CREDIT_OPS, SELECT_OPS, TX_OPS, generate_txstore, generate_txstore_cms,
    generate_txstore_credits, generate_txstore_select, group_txstore,
};
use support::unminedgen::{generate_wallet_unmined, multisig_reads, unmined_records};
use support::walletgen::{WALLET_GEN_OPS, generate_wallet_lock, stake_tree_reports};
use support::walletgen::{
    WALLET_SELECT_OPS, generate_wallet_select, nonempty_selections, revocation_reservations,
};

#[test]
fn hand_written_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    // PURSE_UDB_SCRIPT, when set, runs only the scripts whose name holds
    // it (a debugging aid; the full corpus runs without it).
    let only = std::env::var("PURSE_UDB_SCRIPT").ok();
    for (name, script) in corpus() {
        if only.as_deref().is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let n = differential(&mut o, &name, &script).len();
        eprintln!("{name}: {n} operations equal");
    }
}

/// The Phase 0 Go corpus (`crates/purse-export-check/tests/data/opscripts`,
/// ADR-0002 section 6, item 3) through the live differential. Every script
/// the Rust runner takes runs on both sides, every record, checkpoint
/// export and final export equal; `03-locking` converts its wallet with a
/// BIP0044 account sealed by its own passphrase, so its final export is
/// compared after Go's is edited to state that one recorded divergence
/// (QK-0761, [`state_conversion_removes_account_key`]). The scripts the
/// Rust runner refuses are named, each with the operation it refuses and
/// the reason, in `support::gocorpus::SKIPPED`: the runner must still
/// refuse each there (checked without Go), so the list cannot outlive the
/// reason, and the operations before the refused one run on both sides,
/// but for `15-rollback-bookkeeping`, which its own tests run
/// (`tests/groups.rs`, `tests/frozen.rs`).
#[test]
fn go_corpus_scripts_match_go() {
    let corpus = go_corpus();
    assert_eq!(corpus.len(), 23, "the Phase 0 Go corpus");
    for s in SKIPPED {
        assert!(
            corpus.iter().any(|(n, _)| n == s.name),
            "skipped {} is not in the Go corpus",
            s.name
        );
    }
    for (name, script) in &corpus {
        let dir = scratch("go-corpus");
        let run = runner::run(script, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        match (skipped(name), run) {
            (Some(s), Err(e)) => check_refusal(s, &e),
            (Some(s), Ok(_)) => panic!("{name} runs now; take it off the skip list ({})", s.reason),
            (None, Err(e)) => panic!("{name}: Rust runner: {e}"),
            (None, Ok(_)) => {}
        }
    }
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let (mut whole, mut ops, mut before) = (0, 0, 0);
    for (name, script) in &corpus {
        match skipped(name) {
            Some(s) if s.name == GO15 => {}
            Some(s) => {
                let n = differential(&mut o, name, &prefix(script, s.at)).len();
                eprintln!(
                    "{name}: refused at op {} ({}); the {n} before it equal",
                    s.at, s.reason
                );
                before += n;
            }
            None if name == WALLET_ADDRESSES => {
                let n = wallet_addresses_stating(&mut o, script);
                eprintln!(
                    "{name}: {n} operations, all equal but {WALLET_ADDRESSES_DIVERGENT:?} \
                     and the exports, which differ as OQ4 (b) states"
                );
                whole += 1;
                ops += n;
            }
            None if name == "03-locking" => {
                let n = differential_stating(&mut o, name, script, |go, rust| {
                    state_conversion_removes_account_key(go, rust, "2");
                });
                eprintln!("{name}: {n} operations equal, the export but QK-0761");
                whole += 1;
                ops += n;
            }
            None => {
                let n = differential(&mut o, name, script).len();
                eprintln!("{name}: {n} operations equal");
                whole += 1;
                ops += n;
            }
        }
    }
    eprintln!(
        "Go corpus: {whole} scripts, {ops} operations equal; {before} operations before the \
         refusals of {} more",
        SKIPPED.len() - 1
    );
    assert_eq!(whole + SKIPPED.len(), corpus.len());
    // The counts PARITY.md and ADR-0002 record.
    assert_eq!((whole, ops, before), (21, 988, 16), "Go corpus counts");
}

/// The Go corpus script `18-wallet-addresses` on both sides, whole: its
/// records but [`WALLET_ADDRESSES_DIVERGENT`] equal, those stated by OQ4
/// (b) (`support::gocorpus::check_wallet_addresses_records`), the bytes
/// drawn equal, and the checkpoint and final exports equal masked and
/// unmasked once Go's carry dcr-purse's last returned children and the
/// address row of the child dcr-purse issues after the reopen where Go
/// issues one again (`state_wallet_addresses_export`). Returns the number
/// of records.
fn wallet_addresses_stating(o: &mut purse_testutil::Oracle, script: &Value) -> usize {
    use support::compare::{
        check_wallet_draws, compare_parsed, compare_parsed_exact, go_checkpoints,
    };
    use support::gocorpus::{check_wallet_addresses_records, state_wallet_addresses_export};
    let what = WALLET_ADDRESSES;
    let dir = scratch("wallet-addresses");
    let (go, go_pe) = go_run(o, script, &dir.join("go"));
    let rust = runner::run(script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    check_wallet_addresses_records(script, &go, &rust.results);
    check_wallet_draws(what, script, &go, &rust.results);
    let go_cps = go_checkpoints(&go, &dir.join("go"));
    assert_eq!(go_cps.len(), rust.checkpoints.len(), "{what}: checkpoints");
    for ((name, g), (_, r)) in go_cps.iter().zip(&rust.checkpoints) {
        let at = go
            .iter()
            .position(|x| x["op"] == "rt.checkpoint" && x["ok"]["file"] == format!("{name}.pe"))
            .expect("the checkpoint's record");
        let mut g = purse_export_check::parse(g).expect("Go checkpoint");
        let r = purse_export_check::parse(r).expect("Rust checkpoint");
        state_wallet_addresses_export(&mut g, &r, script, &go, &rust.results, at);
        compare_parsed(&format!("{what}: checkpoint {name}"), &g, &r);
        compare_parsed_exact(&format!("{what}: checkpoint {name}"), &g, &r);
    }
    let mut g = purse_export_check::parse(&go_pe).expect("Go export");
    let r = purse_export_check::parse(&rust.export).expect("Rust export");
    state_wallet_addresses_export(&mut g, &r, script, &go, &rust.results, go.len());
    compare_parsed(what, &g, &r);
    compare_parsed_exact(what, &g, &r);
    let _ = std::fs::remove_dir_all(&dir);
    go.len()
}

/// [`support::compare::differential`] for a script whose final exports
/// differ by a recorded divergence: every record and checkpoint export is
/// compared, and the bytes drawn in a wallet session set side by side
/// (`check_wallet_draws`; its one script, `03-locking`, opens none), then
/// the final exports once `state` has edited Go's to state the divergence
/// (and checked it). Returns the number of records.
fn differential_stating(
    o: &mut purse_testutil::Oracle,
    what: &str,
    script: &Value,
    state: impl Fn(&mut purse_export_check::Export, &purse_export_check::Export),
) -> usize {
    use support::compare::{
        check_record, check_wallet_draws, compare_checkpoints, compare_parsed, go_checkpoints,
    };
    let dir = scratch("diff-stating");
    let (go, go_pe) = go_run(o, script, &dir.join("go"));
    let rust = runner::run(script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    assert_eq!(go.len(), rust.results.len(), "{what}: record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(what, g, r);
    }
    check_wallet_draws(what, script, &go, &rust.results);
    compare_checkpoints(
        what,
        &go_checkpoints(&go, &dir.join("go")),
        &rust.checkpoints,
    );
    let mut go_ex = purse_export_check::parse(&go_pe).expect("Go export");
    let rust_ex = purse_export_check::parse(&rust.export).expect("Rust export");
    state(&mut go_ex, &rust_ex);
    compare_parsed(what, &go_ex, &rust_ex);
    let _ = std::fs::remove_dir_all(&dir);
    go.len()
}

/// States QK-0761 (ADR-0012 Rules 6 and 11; PARITY.md, `purse-udb`) in
/// Go's export `go` of a converted wallet: the BIP0044 account `num`,
/// sealed by its own passphrase, keeps its private key in Go's file and
/// has none in dcr-purse's (`rust`, its `encpriv` the empty value `_`).
/// Checks that, then puts dcr-purse's empty value in Go's record and
/// removes Go's `[privcheck]` verdict for the account, which dcr-purse's
/// exporter, holding no sealed key, does not write.
fn state_conversion_removes_account_key(
    go: &mut purse_export_check::Export,
    rust: &purse_export_check::Export,
    num: &str,
) {
    let account = num.parse().expect("an account number");
    let (go_priv, go_kdf, _) = account_record(go, account);
    let (rust_priv, rust_kdf, _) = account_record(rust, account);
    assert_eq!(rust_priv, "_", "dcr-purse's account {num} encpriv");
    assert_ne!(go_priv, "_", "Go's account {num} encpriv");
    assert!(
        go_kdf.iter().all(Option::is_some),
        "account {num}'s own passphrase"
    );
    assert_eq!(rust_kdf[1..], go_kdf[1..], "time, memory, threads");
    for sec in &mut go.sections {
        match sec.name.as_str() {
            "accounts" => {
                for r in &mut sec.records {
                    let ty = &sec.types[r.ty];
                    if ty.name == "account" && r.values[ty.field_index("num").expect("num")] == num
                    {
                        let f = ty.field_index("encpriv").expect("encpriv");
                        r.values[f].clone_from(&rust_priv);
                    }
                }
            }
            "privcheck" => sec.records.retain(|r| {
                let ty = &sec.types[r.ty];
                !(ty.name == "acctok" && r.values[ty.field_index("num").expect("num")] == num)
            }),
            _ => {}
        }
    }
}

/// Every operation the Rust runner implements is one of Go's, and the
/// hand-written corpora (`corpus`, `sign_corpus`, and the non-skipped scripts
/// of `go_corpus`, which `go_corpus_scripts_match_go` runs whole against Go)
/// run every one of them; every operation of Go's vocabulary is implemented or
/// named in [`PENDING`] with its reason.
#[test]
fn supported_operations_are_gos_and_all_exercised() {
    let mut used = BTreeSet::new();
    for (_, s) in corpus()
        .into_iter()
        .chain(support::compare::sign_corpus())
        .chain(
            go_corpus()
                .into_iter()
                .filter(|(n, _)| skipped(n).is_none()),
        )
    {
        for op in s["ops"].as_array().expect("ops") {
            used.insert(op["op"].as_str().expect("op").to_owned());
        }
    }
    for op in SUPPORTED {
        assert!(used.contains(*op), "no hand-written script runs {op}");
    }
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let vocab = o.call("vocabulary", Value::Null);
    let go: BTreeSet<String> = vocab["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .map(|v| v["op"].as_str().expect("op").to_owned())
        .collect();
    for op in SUPPORTED {
        assert!(go.contains(*op), "{op} is not an operation of oprunner");
    }
    // Every operation of Go's vocabulary is ported or pending with a
    // reason, and the pending list names no ported operation or one Go
    // does not have.
    for op in &go {
        assert!(
            SUPPORTED.contains(&op.as_str()) || PENDING.iter().any(|(p, _)| p == op),
            "{op} is an operation of oprunner neither ported nor pending"
        );
    }
    for (op, why) in PENDING {
        assert!(
            go.contains(*op),
            "pending {op} ({why}) is not an operation of oprunner"
        );
        assert!(!SUPPORTED.contains(op), "pending {op} ({why}) is ported");
    }
}

/// The operations of Go's vocabulary the Rust runner does not implement
/// yet, each with the reason. No address manager (`mgr.`), transaction
/// store (`store.`) or wallet session (`wallet.`) operation is pending.
const PENDING: &[(&str, &str)] = &[
    (
        "udb.needs_migration",
        "dcr-purse reads no dcrwallet database (ADR-0013)",
    ),
    ("udb.set_vsp_host", NO_HOST_WRITE),
    ("udb.set_vsp_pub_key", NO_HOST_WRITE),
];

/// The reason of the two auxiliary bucket writers not ported: a VSP host
/// is written only through `SetVSPTicket` (ADR-0003 R2, QK-0047).
const NO_HOST_WRITE: &str =
    "no caller at the pin outside SetVSPTicket; a host is written only through it (ADR-0003 R2)";

/// Seed wallets: generated scripts of the address manager's operations,
/// either coin type at the end (`PURSE_UDB_SCRIPTS` sets how many).
/// Each script draws its network (`support::generator`'s `NETWORKS`:
/// simnet with weight 82, regnet, testnet3 and mainnet 6 each); no id is
/// forced onto a network, so a run at the default count of 24 usually
/// leaves one or more networks out, and all four are reached at the
/// campaign counts PARITY.md records.
#[test]
fn generated_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    let mut rng = SplitMix64::from_env("purse-udb-addrmgr-generated");
    let mut ops = 0;
    // (network, coin type at the end) -> scripts.
    let mut tally: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate(&mut rng, id, Shape::default());
        let results = differential(&mut o, &format!("generated {id}: {script}"), &script);
        ops += results.len();
        let upgraded = results
            .iter()
            .any(|r| r["op"] == "mgr.upgrade_to_slip0044_coin_type" && r.get("ok").is_some());
        let net = script["setup"]["network"]
            .as_str()
            .expect("network")
            .to_owned();
        *tally
            .entry((net, if upgraded { "slip0044" } else { "legacy" }))
            .or_default() += 1;
    }
    eprintln!(
        "{count} generated scripts, {ops} operations equal; by network and final coin type: {tally:?}"
    );
}

/// Every operation a generated script draws is one the Rust runner
/// implements, and every implemented `mgr.` operation but `chain_params`
/// is drawn: by the seed scripts, by the watching-only ones (public key
/// imports, which only a watching-only wallet accepts, and conversion), by
/// the passphrase ones (per-account passphrases and voting accounts), or by
/// the passphrase-change ones.
#[test]
fn generated_scripts_draw_every_ported_operation() {
    let lists = [GEN_OPS, WATCH_OPS, PASS_OPS, CHANGE_OPS];
    for op in lists.iter().copied().flatten() {
        assert!(SUPPORTED.contains(op), "{op} is drawn but not ported");
    }
    for op in SUPPORTED.iter().filter(|op| op.starts_with("mgr.")) {
        if *op == "mgr.chain_params" {
            continue;
        }
        assert!(
            lists.iter().any(|l| l.contains(op)),
            "{op} is ported but never drawn"
        );
    }
}

/// Passphrase changes: generated scripts on wallets created from a seed
/// (either coin type, with per-account passphrases), from an account
/// extended public key, or from a seed and converted
/// (`PURSE_UDB_CHANGE_SCRIPTS` sets how many).
/// Each script draws its network (`support::generator`'s `NETWORKS`:
/// simnet with weight 82, regnet, testnet3 and mainnet 6 each); no id is
/// forced onto a network, so a run at the default count of 12 usually
/// leaves one or more networks out, and all four are reached at the
/// campaign counts PARITY.md records.
#[test]
fn generated_change_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_CHANGE_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let mut rng = SplitMix64::from_env("purse-udb-addrmgr-change");
    let mut ops = 0;
    let mut tally = BTreeMap::new();
    // Changes that succeeded, by half, so a campaign shows it reached them
    // and not only their refusals.
    let mut changed: BTreeMap<&str, usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate_change(&mut rng, id, Shape::default());
        let results = differential(&mut o, &format!("generated {id}: {script}"), &script);
        ops += results.len();
        let script_ops = script["ops"].as_array().expect("ops");
        for r in &results {
            if r["op"] == "mgr.change_passphrase" && r.get("err").is_none() {
                let i = usize::try_from(r["i"].as_u64().expect("i")).expect("index");
                let half = if script_ops[i]["private"] == true {
                    "private"
                } else {
                    "public"
                };
                *changed.entry(half).or_default() += 1;
            }
        }
        let net = script["setup"]["network"]
            .as_str()
            .expect("network")
            .to_owned();
        *tally.entry((net, change_kind(&script))).or_insert(0usize) += 1;
    }
    eprintln!(
        "{count} generated passphrase-change scripts, {ops} operations equal; by network and \
         kind: {tally:?}; successful changes: {changed:?}"
    );
}

/// Per-account passphrases and imported voting accounts: generated
/// scripts on wallets created from a seed (either coin type) or from an
/// account extended public key (`PURSE_UDB_PASS_SCRIPTS` sets how many).
/// Each script draws its network (`support::generator`'s `NETWORKS`:
/// simnet with weight 82, regnet, testnet3 and mainnet 6 each); no id is
/// forced onto a network, so a run at the default count of 12 usually
/// leaves one or more networks out, and all four are reached at the
/// campaign counts PARITY.md records.
#[test]
fn generated_passphrase_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_PASS_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let mut rng = SplitMix64::from_env("purse-udb-addrmgr-passphrase");
    let mut ops = 0;
    let mut tally: BTreeMap<(String, &str), usize> = BTreeMap::new();
    // Successful calls of each passphrase operation, so a campaign shows it
    // reached them and not only their refusals.
    let mut succeeded: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate_passphrase(&mut rng, id, Shape::default());
        let results = differential(&mut o, &format!("generated {id}: {script}"), &script);
        ops += results.len();
        for r in &results {
            let op = r["op"].as_str().expect("op");
            if PASS_OPS.contains(&op) && r.get("err").is_none() {
                *succeeded.entry(op.to_owned()).or_default() += 1;
            }
        }
        let net = script["setup"]["network"]
            .as_str()
            .expect("network")
            .to_owned();
        let kind = if script["setup"]["xpub"].is_null() {
            "seed"
        } else {
            "xpub"
        };
        *tally.entry((net, kind)).or_default() += 1;
    }
    eprintln!(
        "{count} generated passphrase scripts, {ops} operations equal; by network and wallet: \
         {tally:?}; successful passphrase operations: {succeeded:?}"
    );
}

/// Watching-only wallets: generated scripts of every kind (created from
/// an account extended public key of either coin type, or created from a
/// seed on either coin type and converted) (`PURSE_UDB_WO_SCRIPTS` sets
/// how many).
/// Each script draws its network (`support::generator`'s `NETWORKS`:
/// simnet with weight 82, regnet, testnet3 and mainnet 6 each); no id is
/// forced onto a network, so a run at the default count of 16 usually
/// leaves one or more networks out, and all four are reached at the
/// campaign counts PARITY.md records.
#[test]
fn generated_watching_only_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WO_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16);
    let mut rng = SplitMix64::from_env("purse-udb-addrmgr-watching");
    let mut ops = 0;
    let mut tally = BTreeMap::new();
    for id in 0..count {
        let script = generate_watching(&mut rng, id, Shape::default());
        let results = differential(&mut o, &format!("generated {id}: {script}"), &script);
        ops += results.len();
        let net = script["setup"]["network"]
            .as_str()
            .expect("network")
            .to_owned();
        *tally.entry((net, watch_kind(&script))).or_insert(0usize) += 1;
    }
    eprintln!(
        "{count} generated watching-only scripts, {ops} operations equal; by network and kind: {tally:?}"
    );
}

/// A setup Go refuses fails both runs, with the same text.
#[test]
fn refused_setups_fail_both_runs_alike() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let base = json!({
        "format": "purse-opscript 1",
        "name": "refused setup",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "0505050505050505050505050505050505050505050505050505050505050505",
                  "clock": 1_794_990_000},
        "ops": [],
    });
    // An extended key passed unparsed to InitializeWatchOnly: empty,
    // malformed, a character outside base58's alphabet, another network's,
    // a bad checksum.
    let raw = |k: &str| json!({"raw": k});
    let mainnet_xpub = "dpubZF4LSCdF9YKZfNzTVYhz4RBxsjYXqms8AQnMBHXZ8GUKoRSigG7kQnKiJt5pzk93Q8FxcdVBEkQZruSXduGtWnkwXzGnjbSovQ97dCxqaXc";
    let bad_checksum = "sprvZGFP8jrEcU3JA2qJYKSGTFf9oVXhfnc7invEQZuLUbuztXS6MnzkzQYse5N1mn1E7mn9vvG6BkSP3AkR9JzSKLKqMmL4498yABFQffCcCVa";
    for (field, value, want) in [
        (
            "privpass",
            json!(""),
            "invalid operation: private passphrase may not be empty",
        ),
        (
            "seed",
            json!("000102030405060708090a0b0c0d0e"),
            "seed length must be between 128 and 512 bits",
        ),
        (
            "xpub",
            raw(""),
            "the provided serialized extended key length is invalid",
        ),
        (
            "xpub",
            raw("xyz"),
            "the provided serialized extended key length is invalid",
        ),
        (
            "xpub",
            raw("\u{20ac}"),
            "the provided serialized extended key length is invalid",
        ),
        (
            "xpub",
            raw(mainnet_xpub),
            "the provided serialized extended key is for the wrong network",
        ),
        ("xpub", raw(bad_checksum), "bad extended key checksum"),
    ] {
        let mut s = base.clone();
        if field == "xpub" {
            s["setup"].as_object_mut().expect("setup").remove("seed");
        }
        s["setup"][field] = value;
        let dir = scratch("refused");
        let go = o
            .try_call(
                "run",
                json!({"script": s, "dir": dir.join("go").to_str().expect("utf-8")}),
            )
            .expect_err("Go refuses the setup");
        assert!(go.text.contains(want), "Go: {}", go.text);
        let rust = runner::run(&s, &dir.join("rust")).expect_err("Rust refuses the setup");
        assert!(rust.contains(want), "Rust: {rust}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// QK-0762 (ADR-0012 Rules 6 and 11, decided by the project owner on 2026-11-22;
/// PARITY.md, `purse-udb`): a watching-only wallet created from an
/// account's extended private key, on every network and for both coin
/// types' account 0. Go's `InitializeWatchOnly` accepts it, and its
/// `AccountExtendedPubKey` returns the private key's string, before and
/// after a reopen, while the wallet calls itself watching-only and still
/// answers `AccountExtendedPrivKey` and `PrivateKey` with `Locked`;
/// dcr-purse refuses the key with `Invalid` `extended key must be an xpub`
/// and creates nothing.
/// The same script from the neutered key runs on both sides and is equal.
/// (These were corpus script `17-watching-only-private-key`, testnet3's
/// case, until the refusal: a setup one side refuses is no corpus script.)
#[test]
fn watching_only_creation_refuses_an_extended_private_key() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let seed =
        purse_testutil::unhex("1717171717171717171717171717171717171717171717171717171717171717");
    let ops = json!([
        {"op": "mgr.watching_only"},
        {"op": "mgr.account_extended_pub_key", "account": 0},
        {"op": "mgr.account_extended_priv_key", "account": 0},
        {"op": "mgr.account_branch_extended_pub_key", "account": 0, "branch": 0},
        {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 1, "branch": 0},
        {"op": "mgr.address", "addr": {"acct": 0, "branch": 0, "index": 1}},
        {"op": "mgr.private_key", "addr": {"acct": 0, "branch": 0, "index": 1}},
        {"op": "rt.reopen"},
        {"op": "mgr.account_extended_pub_key", "account": 0},
    ]);
    let mut cases = 0;
    for net in ["mainnet", "testnet3", "simnet", "regnet"] {
        let chain = ChainParams::by_name(net).expect("network");
        let keys = purse_udb::addrmgr::hd_keys_from_seed(&seed, &chain).expect("seed");
        for xpriv in [&keys.account0_legacy, &keys.account0_slip0044] {
            let private = xpriv.string().to_string();
            let public = xpriv.neuter().string().to_string();
            let script = |key: &str| {
                json!({
                    "format": "purse-opscript 1",
                    "name": format!("QK-0762: {net} watching-only wallet from {}", &key[..4]),
                    "setup": {"network": net, "xpub": {"raw": key}, "pubpass": "",
                              "privpass": "",
                              "rand": "1717171717171717171717171717171717171717171717171717171717171717",
                              "clock": 1_794_990_000},
                    "ops": ops,
                })
            };
            let dir = scratch("qk0762");
            let (go, _) = go_run(&mut o, &script(&private), &dir.join("go"));
            let rust = runner::run(&script(&private), &dir.join("rust"))
                .expect_err("dcr-purse refuses an extended private key");
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(
                rust, "setup: invalid operation: extended key must be an xpub",
                "{net}"
            );
            assert_eq!(go[0]["ok"], true, "{net}: Go: {}", go[0]);
            for i in [1, 8] {
                assert_eq!(go[i]["ok"], json!(private), "{net}: Go op {i}: {}", go[i]);
            }
            assert_eq!(go[2]["err"]["kind"], "Locked", "{net}: Go: {}", go[2]);
            assert_eq!(go[6]["err"]["kind"], "Locked", "{net}: Go: {}", go[6]);
            let same = differential(&mut o, &format!("{net} {public}"), &script(&public));
            assert_eq!(same[1]["ok"], json!(public), "{net}");
            cases += 1;
        }
    }
    assert_eq!(cases, 8);
}

/// Seeds whose purpose key or legacy coin type key `Child` stores with a
/// leading zero byte stripped, the case where the Decred derivation and
/// plain BIP32 part (QK-0028): about one seed in 256 for each key.
fn stripped_seeds(rng: &mut SplitMix64, want: usize) -> Vec<(Vec<u8>, &'static str)> {
    use purse_udb::addrmgr::ExtendedKey;
    let chain = purse_udb::addrmgr::ChainParams::by_name("simnet").expect("simnet");
    let (mut purpose, mut coin) = (Vec::new(), Vec::new());
    while purpose.len() < want || coin.len() < want {
        let seed = rng.bytes(32);
        let Ok(master) = ExtendedKey::new_master(&seed, &chain.hd) else {
            continue;
        };
        let Ok(p) = master.child(44 | 0x8000_0000) else {
            continue;
        };
        let Ok(c) = p.child(chain.legacy_coin_type | 0x8000_0000) else {
            continue;
        };
        if p.serialized_priv_key().expect("private").len() < 32 && purpose.len() < want {
            purpose.push((seed, "purpose key stripped"));
        } else if c.serialized_priv_key().expect("private").len() < 32 && coin.len() < want {
            coin.push((seed, "coin type key stripped"));
        }
    }
    purpose.into_iter().chain(coin).collect()
}

#[test]
fn seeds_with_stripped_parents_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let mut rng = SplitMix64::from_env("purse-udb-addrmgr-stripped");
    for (seed, what) in stripped_seeds(&mut rng, 4) {
        let script = json!({
            "format": "purse-opscript 1",
            "name": what,
            "setup": {"network": "simnet", "seed": hex(&seed), "pubpass": "public",
                      "privpass": "private", "rand": hex(&rng.bytes(32)),
                      "clock": 1_794_990_000},
            "ops": [
                {"op": "udb.hd_keys_from_seed", "seed": hex(&seed)},
                {"op": "mgr.account_extended_pub_key", "account": 0},
                {"op": "mgr.unlock", "pass": "private"},
                {"op": "mgr.account_extended_priv_key", "account": 0},
                {"op": "mgr.account_branch_extended_pub_key", "account": 0, "branch": 1},
                // QK-0028's other half: NewAccount derives account 1 from
                // the coin type key parsed from its string.
                {"op": "mgr.new_account", "name": "second"},
                {"op": "mgr.account_extended_priv_key", "account": 1},
                {"op": "mgr.sync_account_to_addr_index", "account": 1, "index": 2, "branch": 0},
                {"op": "mgr.for_each_account_address", "account": 1},
            ],
        });
        differential(&mut o, &format!("{what}: {}", hex(&seed)), &script);
    }
}

/// The divergences recorded in PARITY.md (`purse-udb`) where Go panics or
/// records what the store cannot hold: each operation gives Go's result
/// (a recovered panic, recorded by `oprunner` with kind `Panic`) and
/// dcr-purse's, both pinned; every other operation of the script is equal.
/// The exports are not compared: Go's holds the row of a branch-2 address
/// that dcr-purse refuses.
#[test]
fn divergences_from_go_are_as_recorded() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let g = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let chain = ChainParams::by_name("simnet").expect("simnet");
    let g_addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
        &stdaddr::hash160(&purse_testutil::unhex(g)),
        &chain,
    )
    .expect("p2pkh")
    .encode();
    let script = json!({
        "format": "purse-opscript 1",
        "name": "divergences",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.mark_used_child_index", "account": 7, "branch": 0, "child": 1},
            {"op": "mgr.mark_returned_child_index", "account": 7, "branch": 1, "child": 1},
            {"op": "mgr.record_derived_address", "account": 99, "branch": 0, "child": 1, "pubkey": g},
            {"op": "mgr.mark_used", "addr": g_addr},
            {"op": "mgr.record_derived_address", "account": 0, "branch": 2, "child": 1,
             "pubkey": "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5"},
            {"op": "mgr.account_properties", "account": 0},
            {"op": "mgr.for_each_account_address", "account": 99},
        ],
    });
    // (index, dcr-purse's kind and text); Go's is a panic, or success for
    // the branch-2 record.
    let divergent: [(usize, &str, &str); 4] = [
        (0, "IO", "I/O error: no account 7"),
        (1, "IO", "I/O error: no account 7"),
        (3, "IO", "I/O error: no account 99"),
        (4, "Invalid", "invalid operation: account branch 2"),
    ];
    let dir = support::scratch("divergences");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len());
    for (i, (g, r)) in go.iter().zip(&rust.results).enumerate() {
        match divergent.iter().find(|d| d.0 == i) {
            Some((_, kind, text)) => {
                if i == 4 {
                    assert_eq!(g["ok"], Value::Null, "Go records any branch: {g}");
                    assert!(g.get("err").is_none(), "Go records any branch: {g}");
                } else {
                    assert_eq!(g["err"]["kind"], "Panic", "Go panics: {g}");
                }
                assert_eq!(r["err"]["kind"], *kind, "op {i}: {r}");
                assert_eq!(r["err"]["text"], *text, "op {i}: {r}");
            }
            None => assert_eq!(comparable(g), comparable(r), "op {i}"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0763 and QK-0764 (PARITY.md, `purse-udb`): after
/// `ConvertToWatchingOnly`, and until a reopen, Go's `PrivateKey` answers
/// from memory that no longer matches its store. For an imported key it
/// dereferences the nil private crypto key and panics (recorded by
/// `oprunner` with kind `Panic`; ADR-0012 Rule 2(a)); for an account it had
/// cached it finds the sealed private key it emptied in memory, which the
/// store keeps (QK-0761), and fails with `no private key for
/// <name>/<branch>/<index>`, where an account it had not cached fails with
/// the locked account's text. dcr-purse answers from the store, as Go does
/// after a reopen. Every other operation and the exports are equal.
#[test]
fn private_keys_after_a_conversion_answer_from_the_store() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0763, QK-0764: PrivateKey after a conversion",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6363636363636363636363636363636363636363636363636363636363636363",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.new_account", "name": "second"},
            {"op": "mgr.account_extended_priv_key", "account": 1},
            {"op": "mgr.sync_account_to_addr_index", "account": 1, "index": 2, "branch": 0},
            {"op": "mgr.import_private_key",
             "key": "0000000000000000000000000000000000000000000000000000000000000002",
             "label": "k"},
            {"op": "mgr.import_script", "script": "51", "label": "s"},
            {"op": "mgr.convert_to_watching_only"},
            {"op": "mgr.private_key", "addr": {"ref": "k"}},
            {"op": "mgr.import_private_key",
             "key": "0000000000000000000000000000000000000000000000000000000000000003",
             "label": "k3"},
            {"op": "mgr.private_key", "addr": {"ref": "k3"}},
            {"op": "mgr.private_key", "addr": {"ref": "s"}},
            {"op": "mgr.private_key", "addr": {"acct": 1, "branch": 0, "index": 2}},
            // Account 0 is first loaded (and, by Go, cached) after the
            // conversion.
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 0, "branch": 0},
            {"op": "mgr.private_key", "addr": {"acct": 0, "branch": 0, "index": 0}},
            {"op": "rt.reopen"},
            {"op": "mgr.private_key", "addr": {"ref": "k"}},
            {"op": "mgr.private_key", "addr": {"ref": "k3"}},
            {"op": "mgr.private_key", "addr": {"acct": 1, "branch": 0, "index": 2}},
        ],
    });
    let dir = support::scratch("qk0763");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    let r = &rust.results;
    let missing_nonce = "encryption/decryption error: decrypt imported privkey: \
                         cryptokey.Decrypt: invalid operation: missing nonce";
    // QK-0763: an imported key, imported before and after the conversion.
    for i in [7, 9] {
        assert_eq!(go[i]["err"]["kind"], "Panic", "Go panics: {}", go[i]);
        assert_eq!(r[i]["err"]["kind"], "Crypto", "{}", r[i]);
        assert_eq!(r[i]["err"]["text"], missing_nonce);
    }
    // QK-0764: account 1, cached before the conversion.
    assert_eq!(go[11]["err"]["kind"], "Other", "Go: {}", go[11]);
    assert_eq!(go[11]["err"]["text"], "no private key for second/0/2");
    assert_eq!(r[11]["err"]["kind"], "Locked", "{}", r[11]);
    assert_eq!(r[11]["err"]["text"], "wallet locked: second");
    // Account 0, which Go had not cached, and everything after the reopen.
    assert_eq!(
        go[13]["err"]["text"], "wallet locked: default",
        "Go: {}",
        go[13]
    );
    for i in [15, 16] {
        assert_eq!(go[i]["err"]["text"], missing_nonce, "Go: {}", go[i]);
    }
    assert_eq!(
        go[17]["err"]["text"], "wallet locked: second",
        "Go: {}",
        go[17]
    );
    for (i, (g, rr)) in go.iter().zip(r).enumerate() {
        if [7, 9, 11].contains(&i) {
            continue;
        }
        assert_eq!(comparable(g), comparable(rr), "op {i}");
    }
    support::compare::compare_exports("QK-0763, QK-0764", &go_pe, &rust.export);
}

/// QK-0760 (ADR-0012 Rule 7; PARITY.md, `purse-udb`): the SLIP0044 upgrade
/// of a wallet whose account 0 recorded addresses under the legacy coin
/// type, then a restart. Go keeps the legacy rows, so it still claims each
/// legacy address and answers for it with the SLIP0044 child at the same
/// path, another address with another key, while the SLIP0044 children at
/// the recorded paths are no addresses of the wallet; a later sync records
/// them a second time in account 0's set, so its walk lists them twice.
/// dcr-purse derives the recorded rows again from the SLIP0044 account key
/// in the upgrade's transaction. Both answers are pinned for each
/// divergent operation; every other operation is equal, and account 0's
/// walk lists the same addresses on both sides. The exports are not
/// compared: Go's holds the legacy rows.
#[test]
fn coin_type_upgrade_rederives_legacy_rows() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let seed = "0f1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778";
    let chain = ChainParams::by_name("simnet").expect("simnet");
    let keys =
        purse_udb::addrmgr::hd_keys_from_seed(&purse_testutil::unhex(seed), &chain).expect("seed");
    let path_key = |acct: &purse_udb::addrmgr::ExtendedKey, branch: u32, index: u32| {
        acct.neuter()
            .child(branch)
            .and_then(|b| b.child(index))
            .expect("child")
    };
    let p2pkh = |k: &purse_udb::addrmgr::ExtendedKey| {
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
            &stdaddr::hash160(k.serialized_pub_key()),
            &chain,
        )
        .expect("p2pkh")
        .encode()
    };
    let legacy_ext1 = path_key(&keys.account0_legacy, 0, 1);
    let legacy_int0 = path_key(&keys.account0_legacy, 1, 0);
    let slip_ext1 = p2pkh(&path_key(&keys.account0_slip0044, 0, 1));
    let slip_int0 = path_key(&keys.account0_slip0044, 1, 0);
    let g = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0760: SLIP0044 upgrade after legacy addresses were recorded",
        "setup": {"network": "simnet", "seed": seed, "pubpass": "", "privpass": "private",
                  "rand": "1111111111111111111111111111111111111111111111111111111111111111",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 3, "branch": 0},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 1, "branch": 1},
            {"op": "mgr.import_private_key",
             "key": "0000000000000000000000000000000000000000000000000000000000000001"},
            // QK-0757: the imported account's set keeps its entry.
            {"op": "mgr.record_derived_address", "account": 0, "branch": 0, "child": 50,
             "pubkey": g},
            {"op": "mgr.for_each_account_address", "account": 0},
            {"op": "mgr.upgrade_to_slip0044_coin_type"},
            {"op": "rt.reopen"},
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.address", "addr": p2pkh(&legacy_ext1)},
            {"op": "mgr.private_key", "addr": p2pkh(&legacy_ext1)},
            {"op": "mgr.addr_account", "addr": p2pkh(&legacy_int0)},
            {"op": "mgr.exists_hash160",
             "hash160": hex(&stdaddr::hash160(legacy_ext1.serialized_pub_key()))},
            {"op": "mgr.exists_hash160",
             "hash160": hex(&stdaddr::hash160(&purse_testutil::unhex(g)))},
            {"op": "mgr.address", "addr": {"acct": 0, "branch": 0, "index": 1}},
            {"op": "mgr.private_key", "addr": {"acct": 0, "branch": 1, "index": 0}},
            {"op": "mgr.for_each_account_address", "account": 0},
            {"op": "mgr.for_each_account_address", "account": 0x7FFF_FFFF},
            {"op": "mgr.account_properties", "account": 0x7FFF_FFFF},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 5, "branch": 0},
            {"op": "mgr.address", "addr": {"acct": 0, "branch": 0, "index": 5}},
            {"op": "mgr.address", "addr": {"acct": 0, "branch": 0, "index": 4}},
            {"op": "mgr.for_each_account_address", "account": 0},
        ],
    });
    let dir = support::scratch("qk0760");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    let r = &rust.results;
    let not_exist = |v: &Value, text: &str| {
        assert_eq!(v["err"]["kind"], "NotExist", "{v}");
        assert_eq!(v["err"]["text"], text, "{v}");
    };
    let addrs = |v: &Value| -> Vec<String> {
        v["ok"]
            .as_array()
            .unwrap_or_else(|| panic!("a listing: {v}"))
            .iter()
            .map(|m| m["addr"].as_str().expect("addr").to_owned())
            .collect()
    };
    let key_hash = |v: &Value| {
        let pk = v["ok"]["pubkey"]
            .as_str()
            .unwrap_or_else(|| panic!("a key: {v}"));
        hex(&stdaddr::hash160(&purse_testutil::unhex(pk)))
    };
    // 9: Go answers for the legacy address with the SLIP0044 child.
    assert_eq!(go[9]["ok"]["addr"], slip_ext1.as_str(), "Go: {}", go[9]);
    not_exist(
        &r[9],
        &format!("item does not exist: no address {}", p2pkh(&legacy_ext1)),
    );
    // 10: Go gives the legacy address another address's key.
    let legacy_hash = hex(&stdaddr::hash160(legacy_ext1.serialized_pub_key()));
    assert_ne!(key_hash(&go[10]), legacy_hash, "Go: {}", go[10]);
    not_exist(
        &r[10],
        &format!("item does not exist: no address with id {legacy_hash}"),
    );
    // 11-13: Go claims the legacy address and the shadowed key's HASH160.
    assert_eq!(go[11]["ok"], 0, "Go: {}", go[11]);
    not_exist(
        &r[11],
        &format!("item does not exist: no address {}", p2pkh(&legacy_int0)),
    );
    for i in [12, 13] {
        assert_eq!(go[i]["ok"], true, "Go: {}", go[i]);
        assert_eq!(r[i]["ok"], false, "op {i}: {}", r[i]);
    }
    // 14-15: the SLIP0044 children at recorded paths are the wallet's here.
    assert_eq!(go[14]["err"]["kind"], "NotExist", "Go: {}", go[14]);
    assert_eq!(r[14]["ok"]["addr"], slip_ext1.as_str(), "{}", r[14]);
    assert_eq!(go[15]["err"]["kind"], "NotExist", "Go: {}", go[15]);
    assert_eq!(
        key_hash(&r[15]),
        hex(&stdaddr::hash160(slip_int0.serialized_pub_key())),
        "{}",
        r[15]
    );
    // 16: the same addresses, in each side's set order.
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    assert_eq!(sorted(addrs(&go[16])), sorted(addrs(&r[16])));
    // 17-18: the imported account's stale entry (QK-0757) is gone here.
    assert_eq!(addrs(&go[17]).len(), 1, "Go: {}", go[17]);
    assert_eq!(addrs(&r[17]).len(), 0, "{}", r[17]);
    assert_eq!(go[18]["ok"]["importedkeys"], 1, "Go: {}", go[18]);
    assert_eq!(r[18]["ok"]["importedkeys"], 0, "{}", r[18]);
    // 22: Go lists the children recorded by both rows twice.
    let (g22, r22) = (addrs(&go[22]), addrs(&r[22]));
    let unique = |v: &[String]| v.iter().collect::<BTreeSet<_>>().len();
    assert_eq!(unique(&r22), r22.len(), "{}", r[22]);
    assert!(unique(&g22) < g22.len(), "Go: {}", go[22]);
    assert_eq!(
        g22.iter().collect::<BTreeSet<_>>(),
        r22.iter().collect::<BTreeSet<_>>()
    );
    for (i, (g, rr)) in go.iter().zip(r).enumerate() {
        if [9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 22].contains(&i) {
            continue;
        }
        assert_eq!(comparable(g), comparable(rr), "op {i}");
    }
}

/// QK-0765 and QK-0766 (PARITY.md, `purse-udb`): per-account keys after
/// `ConvertToWatchingOnly`, until a reopen. Go locks the manager only if
/// the wallet is unlocked, so a key `UnlockAccount` opened while the wallet
/// was locked (a BIP0044 account with its own passphrase, a voting account)
/// stays in memory and keeps answering; it empties the sealed private key
/// of every cached account, so a cached voting account then fails to
/// unlock (`ciphertext too short (len 0)`) while the store keeps its key
/// (QK-0761); and `ImportVotingAccount` seals with the nil private crypto
/// key and panics (recorded by `oprunner` with kind `Panic`). dcr-purse
/// locks every account at a conversion and answers from the store, as Go
/// does after a reopen. Every other operation is equal; the exports are
/// not compared (dcr-purse's holds the account Go's panic did not import).
#[test]
fn account_keys_after_a_conversion_answer_from_the_store() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let key = |i: u32| {
        json!({"seed": "2525252525252525252525252525252525252525252525252525252525252525",
                              "path": ["44'", "115'", format!("{i}'")]})
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0765, QK-0766: account keys after a conversion",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6565656565656565656565656565656565656565656565656565656565656565",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.new_account", "name": "one"},
            {"op": "mgr.set_account_passphrase", "account": 1, "pass": "one-pass"},
            {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc", "xpriv": key(1)},
            {"op": "mgr.import_voting_account", "name": "cached", "pass": "c", "xpriv": key(2)},
            // Caches account 0x80000001 (locked) on both sides.
            {"op": "mgr.account_has_passphrase", "account": 0x8000_0001_u32},
            {"op": "mgr.lock"},
            {"op": "mgr.unlock_account", "account": 1, "pass": "one-pass"},
            {"op": "mgr.unlock_account", "account": 0x8000_0000_u32, "pass": "abc"},
            {"op": "mgr.convert_to_watching_only"},
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_extended_priv_key", "account": 1},
            {"op": "mgr.account_has_passphrase", "account": 0x8000_0000_u32},
            {"op": "mgr.account_extended_priv_key", "account": 0x8000_0000_u32},
            {"op": "mgr.unlock_account", "account": 0x8000_0001_u32, "pass": "c"},
            {"op": "mgr.import_voting_account", "name": "late", "pass": "l", "xpriv": key(3)},
            {"op": "rt.reopen"},
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_extended_priv_key", "account": 1},
            {"op": "mgr.account_has_passphrase", "account": 0x8000_0000_u32},
            {"op": "mgr.unlock_account", "account": 0x8000_0001_u32, "pass": "c"},
        ],
    });
    let dir = support::scratch("qk0766");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    let r = &rust.results;
    let locked_pair = json!({"has": true, "unlocked": false});
    let unlocked_pair = json!({"has": true, "unlocked": true});
    // QK-0766: the keys UnlockAccount opened while the wallet was locked.
    for i in [10, 12] {
        assert_eq!(go[i]["ok"], unlocked_pair, "Go: {}", go[i]);
        assert_eq!(r[i]["ok"], locked_pair, "{}", r[i]);
    }
    for i in [11, 13] {
        assert!(
            go[i]["ok"].as_str().is_some_and(|k| k.starts_with("sprv")),
            "Go: {}",
            go[i]
        );
    }
    assert_eq!(r[11]["err"]["kind"], "Locked", "{}", r[11]);
    assert_eq!(
        r[11]["err"]["text"],
        "wallet locked: unable to access account extended privkey"
    );
    assert_eq!(r[13]["err"]["kind"], "Invalid", "{}", r[13]);
    assert_eq!(
        r[13]["err"]["text"],
        "invalid operation: imported xpub account has no extended privkey"
    );
    // QK-0766: the cached voting account's emptied sealed key.
    assert_eq!(go[14]["err"]["kind"], "Crypto", "Go: {}", go[14]);
    assert_eq!(
        go[14]["err"]["text"],
        "encryption/decryption error: ciphertext too short (len 0) to encode nonce and MAC tag"
    );
    assert_eq!(r[14]["ok"], Value::Null, "{}", r[14]);
    assert!(r[14].get("err").is_none(), "{}", r[14]);
    // QK-0765: the nil private crypto key.
    assert_eq!(go[15]["err"]["kind"], "Panic", "Go panics: {}", go[15]);
    assert_eq!(r[15]["ok"], 0x8000_0002_u32, "{}", r[15]);
    // After the reopen Go answers as dcr-purse did.
    assert_eq!(go[17]["ok"], locked_pair, "Go: {}", go[17]);
    assert_eq!(go[19]["ok"], locked_pair, "Go: {}", go[19]);
    assert_eq!(go[20]["ok"], Value::Null, "Go: {}", go[20]);
    for (i, (g, rr)) in go.iter().zip(r).enumerate() {
        if (10..=15).contains(&i) {
            continue;
        }
        assert_eq!(comparable(g), comparable(rr), "op {i}");
    }
}

/// QK-0160 (ADR-0012 Rule 11, "lock all"; ADR-0017, S13; decided,
/// project owner, 2026-11-28; PARITY.md, `purse-udb`): `Lock` of a wallet
/// that is already locked, or watching-only, after `UnlockAccount` opened
/// accounts with their own passphrase. Go refuses before it clears
/// anything, so the accounts stay unlocked (and `walletlock`, which
/// discards the error, leaves them so); dcr-purse returns Go's error and
/// drops every account key all the same. The one recorded divergence is
/// that state: each later read of an affected account answers on
/// dcr-purse's side as Go answered for the account while it was locked
/// (the same script's earlier read), and Go's side as an unlocked account
/// (Go's `LockAccount` succeeding, dcr-purse's refusing an account already
/// locked). Every other record, the `Lock` calls included, and the exports
/// are equal.
///
/// The first script is a seed's wallet (a BIP0044 account with its own
/// passphrase and an imported voting account), the second a watching-only
/// wallet created from an account extended public key (an imported voting
/// account). The generated passphrase and passphrase-change scripts never
/// draw such a lock (`support::generator`, `LockModel`), and corpus script
/// `22-voting-watching-only` locks its wallet after locking its voting
/// account.
#[test]
fn lock_drops_account_keys_on_a_locked_wallet() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let key = |i: u32| {
        json!({"seed": "2525252525252525252525252525252525252525252525252525252525252525",
               "path": ["44'", "115'", format!("{i}'")]})
    };
    let vote = 0x8000_0000_u32;
    let locked_pair = json!({"has": true, "unlocked": false});
    let unlocked_pair = json!({"has": true, "unlocked": true});
    let seed_script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0160: Lock of a locked wallet with accounts unlocked by their own passphrase",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6060606060606060606060606060606060606060606060606060606060606060",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.new_account", "name": "one"},
            {"op": "mgr.set_account_passphrase", "account": 1, "pass": "one-pass"},
            {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc", "xpriv": key(1)},
            // 4: the wallet is unlocked, so both sides lock every account.
            {"op": "mgr.lock"},
            // 5 to 8: the locked accounts' answers.
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_extended_priv_key", "account": 1},
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.account_extended_priv_key", "account": vote},
            {"op": "mgr.unlock_account", "account": 1, "pass": "one-pass"},
            {"op": "mgr.unlock_account", "account": vote, "pass": "abc"},
            {"op": "mgr.account_has_passphrase", "account": 1},
            // 12: the lock of the locked wallet.
            {"op": "mgr.lock"},
            {"op": "mgr.is_locked"},
            // 14 to 19: the divergent reads.
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_extended_priv_key", "account": 1},
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.account_extended_priv_key", "account": vote},
            {"op": "mgr.lock_account", "account": 1},
            {"op": "mgr.lock_account", "account": vote},
            // 20 onwards: Go's accounts are locked too.
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.unlock_account", "account": 1, "pass": "one-pass"},
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.lock"},
            {"op": "mgr.account_has_passphrase", "account": 1},
            {"op": "mgr.account_extended_priv_key", "account": 0},
        ],
    });
    // (index, the locked answer it must equal on dcr-purse's side).
    let seed_reads = [(14, 5), (15, 6), (16, 7), (17, 8)];
    let seed_locks = [18, 19];
    let watch_script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0160: Lock of a watching-only wallet with a voting account unlocked",
        "setup": {"network": "simnet",
                  "xpub": {"seed": "2222222222222222222222222222222222222222222222222222222222222222",
                           "path": ["44'", "115'", "0'"]},
                  "pubpass": "public", "privpass": "",
                  "rand": "6161616161616161616161616161616161616161616161616161616161616161",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc", "xpriv": key(3)},
            // 1: whatever the import left, the account is locked after it.
            {"op": "mgr.lock_account", "account": vote},
            // 2 and 3: the locked account's answers.
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.account_extended_priv_key", "account": vote},
            {"op": "mgr.unlock_account", "account": vote, "pass": "abc"},
            {"op": "mgr.account_has_passphrase", "account": vote},
            // 6: the lock of the watching-only wallet.
            {"op": "mgr.lock"},
            {"op": "mgr.is_locked"},
            // 8 to 10: the divergent reads.
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.account_extended_priv_key", "account": vote},
            {"op": "mgr.lock_account", "account": vote},
            // 11 onwards: Go's account is locked too.
            {"op": "mgr.account_has_passphrase", "account": vote},
            {"op": "mgr.unlock_account", "account": vote, "pass": "abc"},
            {"op": "mgr.account_extended_priv_key", "account": vote},
        ],
    });
    let watch_reads = [(8, 2), (9, 3)];
    let watch_locks = [10];
    for (script, lock_at, unlocked_at, reads, locks, refusal) in [
        (
            &seed_script,
            12,
            11,
            &seed_reads[..],
            &seed_locks[..],
            ("Locked", "wallet locked"),
        ),
        (
            &watch_script,
            6,
            5,
            &watch_reads[..],
            &watch_locks[..],
            ("WatchingOnly", "watching only wallet"),
        ),
    ] {
        let what = script["name"].as_str().expect("name");
        let dir = support::scratch("qk0160");
        let (go, go_pe) = go_run(&mut o, script, &dir.join("go"));
        let rust = runner::run(script, &dir.join("rust")).expect("Rust runner");
        let _ = std::fs::remove_dir_all(&dir);
        let r = &rust.results;
        assert_eq!(go.len(), r.len(), "{what}");
        // Before the lock both sides report the accounts unlocked, and the
        // lock is refused alike.
        assert_eq!(
            go[unlocked_at]["ok"], unlocked_pair,
            "{what}: Go: {}",
            go[unlocked_at]
        );
        assert_eq!(
            go[lock_at]["err"]["kind"], refusal.0,
            "{what}: Go: {}",
            go[lock_at]
        );
        assert_eq!(
            go[lock_at]["err"]["text"], refusal.1,
            "{what}: Go: {}",
            go[lock_at]
        );
        assert_eq!(
            go[lock_at + 1]["ok"],
            true,
            "{what}: Go: {}",
            go[lock_at + 1]
        );
        // The divergence: Go's accounts survived the lock, dcr-purse's did
        // not.
        for &(i, locked_at) in reads {
            if go[i]["op"] == "mgr.account_has_passphrase" {
                assert_eq!(go[i]["ok"], unlocked_pair, "{what}: Go op {i}: {}", go[i]);
                assert_eq!(
                    go[locked_at]["ok"], locked_pair,
                    "{what}: Go op {locked_at}"
                );
            } else {
                assert!(
                    go[i]["ok"].as_str().is_some_and(|k| k.starts_with("sprv")),
                    "{what}: Go op {i}: {}",
                    go[i]
                );
                assert!(
                    go[locked_at].get("err").is_some(),
                    "{what}: Go op {locked_at}"
                );
            }
            let strip_i = |v: &Value| {
                let mut v = comparable(v);
                v.as_object_mut().expect("record").remove("i");
                v
            };
            assert_eq!(strip_i(&r[i]), strip_i(&go[locked_at]), "{what}: op {i}");
        }
        for &i in locks {
            assert!(go[i].get("err").is_none(), "{what}: Go op {i}: {}", go[i]);
            assert_eq!(r[i]["err"]["kind"], "Locked", "{what}: op {i}: {}", r[i]);
            assert_eq!(
                r[i]["err"]["text"], "wallet locked: account is already locked",
                "{what}: op {i}"
            );
        }
        for (i, (g, rr)) in go.iter().zip(r).enumerate() {
            if reads.iter().any(|&(d, _)| d == i) || locks.contains(&i) {
                continue;
            }
            assert_eq!(comparable(g), comparable(rr), "{what}: op {i}");
        }
        support::compare::compare_exports(what, &go_pe, &rust.export);
    }
}

/// The wallet session's configuration, lock state and outpoint locks
/// (ADR-0002, addendum of 2026-11-29): generated scripts
/// (`support::walletgen`, `PURSE_UDB_WALLET_SCRIPTS`, default 8) on the
/// four networks in turn, every record, checkpoint export and final export
/// equal, every drawn session operation run at least once over the
/// default count, and every script reporting a locked output of the stake
/// tree (its tree and amount compared; `support::walletgen`,
/// `STAKE_TREE_PROBE`).
#[test]
fn generated_wallet_lock_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-lock-generated");
    let mut ops = 0;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    let mut stake_entries = 0;
    for id in 0..count {
        let script = generate_wallet_lock(&mut rng, id);
        let results = differential(&mut o, &format!("generated wallet {id}: {script}"), &script);
        ops += results.len();
        let stake = stake_tree_reports(&results);
        assert!(
            stake >= 1,
            "generated wallet {id}: no locked output of the stake tree reported"
        );
        stake_entries += stake;
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if r.get("err").is_some() {
                *errors.entry(op.clone()).or_default() += 1;
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet session scripts, {ops} operations equal; networks {networks:?}; \
         by operation {seen:?}; errors {errors:?}; {stake_entries} locked outpoints of the \
         stake tree reported"
    );
    if count >= 8 {
        assert_eq!(networks.len(), 4, "all four networks");
        for op in WALLET_GEN_OPS {
            assert!(seen.contains_key(*op), "{op} never drawn");
        }
    }
}

/// The wallet session's input selection against Go (ADR-0002, addendum
/// "The wallet's input selection"): generated scripts
/// (`support::walletgen`, `generate_wallet_select`,
/// `PURSE_UDB_WALLET_SELECT_SCRIPTS`, default 8) on the four networks in
/// turn, every record and export equal, the selections' `~r` values and
/// bytes drawn exactly (`check_record`, `RANDOM_OPS`), every drawn
/// session operation run at least once and some selection refused for an
/// insufficient balance over the default count, every script choosing
/// at least one output, and every script reserving a matured revocation's
/// output at least once (its revocation-maturity rule is then told apart
/// against Go, wallet/createtx.go:1875-1878 at the pin).
#[test]
fn generated_wallet_select_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_SELECT_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-select-generated");
    let mut ops = 0;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    let mut chosen = 0;
    let mut revocations = 0;
    let mut drawn = 0;
    for id in 0..count {
        let script = generate_wallet_select(&mut rng, id);
        let results = differential(
            &mut o,
            &format!("generated wallet selection {id}: {script}"),
            &script,
        );
        ops += results.len();
        let n = nonempty_selections(&results);
        assert!(n >= 1, "generated wallet selection {id}: no output chosen");
        chosen += n;
        let rv = revocation_reservations(&results);
        assert!(
            rv >= 1,
            "generated wallet selection {id}: no reservation took the revocation"
        );
        revocations += rv;
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if let Some(e) = r.get("err") {
                *errors
                    .entry(format!("{op} {}", e["kind"].as_str().unwrap_or_default()))
                    .or_default() += 1;
            }
            if op.starts_with("wallet.select") || op.starts_with("wallet.reserve") {
                drawn += r["drawn"].as_u64().unwrap_or(0);
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet selection scripts, {ops} operations equal; networks \
         {networks:?}; by operation {seen:?}; errors {errors:?}; {chosen} selections chose \
         outputs; {revocations} reservations took a revocation; {drawn} bytes drawn by the \
         selections"
    );
    if count >= 8 {
        assert_eq!(networks.len(), 4, "all four networks");
        for op in WALLET_SELECT_OPS {
            assert!(seen.contains_key(*op), "{op} never drawn");
        }
        assert!(
            errors.contains_key("wallet.reserve_outputs_for_amount InsufficientBalance"),
            "no insufficient balance drawn"
        );
    }
}

/// QK-0160 at the wallet level (PARITY.md, `purse-wallet`, item (1)):
/// `Wallet.Lock` of a wallet that is locked, or watching-only, after
/// `UnlockAccount` opened an account with its own passphrase. Go's `Lock`
/// discards its manager's refusal and leaves the account unlocked, so a
/// later `LockAccount` succeeds; `purse-wallet`'s `Lock` goes through
/// `Manager::lock`, which drops every account key on every call, so the
/// same `LockAccount` is refused, the account being locked already. Every
/// other record and the exports are equal, and the bytes each side draws in
/// the session are compared by `support::compare::check_wallet_draws`
/// (`wallet.open` draws 96 bytes on both sides in the first script, two
/// accounts having a passphrase of their own, and 64 in the second). The
/// generated wallet session scripts never draw such a lock
/// (`support::walletgen`).
#[test]
fn wallet_lock_inherits_lock_all() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let vote = 0x8000_0000_u32;
    let key = |i: u32| {
        json!({"seed": "2626262626262626262626262626262626262626262626262626262626262626",
               "path": ["44'", "115'", format!("{i}'")]})
    };
    let seed_script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0160 through Wallet.Lock: a locked wallet",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6262626262626262626262626262626262626262626262626262626262626262",
                  "clock": 1_795_600_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.new_account", "name": "one"},
            {"op": "mgr.set_account_passphrase", "account": 1, "pass": "one-pass"},
            {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc", "xpriv": key(1)},
            {"op": "mgr.lock"},
            {"op": "wallet.open"},
            {"op": "wallet.unlock_account", "account": 1, "pass": "one-pass"},
            {"op": "wallet.unlock_account", "account": vote, "pass": "abc"},
            // 8: Lock of the locked wallet.
            {"op": "wallet.lock"},
            {"op": "wallet.locked"},
            // 10 and 11: the divergent records.
            {"op": "wallet.lock_account", "account": 1},
            {"op": "wallet.lock_account", "account": vote},
            // 12 onwards: locked on both sides.
            {"op": "wallet.lock_account", "account": 1},
            {"op": "wallet.unlock", "pass": "private"},
            {"op": "wallet.unlock_account", "account": 1, "pass": "one-pass"},
            {"op": "wallet.lock"},
            {"op": "wallet.lock_account", "account": 1},
            {"op": "wallet.close"},
        ],
    });
    let watch_script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0160 through Wallet.Lock: a watching-only wallet",
        "setup": {"network": "simnet",
                  "xpub": {"seed": "2222222222222222222222222222222222222222222222222222222222222222",
                           "path": ["44'", "115'", "0'"]},
                  "pubpass": "public", "privpass": "",
                  "rand": "6363636363636363636363636363636363636363636363636363636363636363",
                  "clock": 1_795_600_000},
        "ops": [
            {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc", "xpriv": key(3)},
            {"op": "wallet.open"},
            {"op": "wallet.unlock_account", "account": vote, "pass": "abc"},
            // 3: Lock of the watching-only wallet.
            {"op": "wallet.lock"},
            // 4: the divergent record.
            {"op": "wallet.lock_account", "account": vote},
            {"op": "wallet.lock_account", "account": vote},
            {"op": "wallet.close"},
        ],
    });
    for (script, divergent) in [(seed_script, &[10, 11][..]), (watch_script, &[4][..])] {
        let what = script["name"].as_str().expect("name").to_owned();
        let dir = scratch("wallet-lock-all");
        let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
        let r = &rust.results;
        assert_eq!(go.len(), r.len(), "{what}: record count");
        for &i in divergent {
            assert_eq!(go[i]["op"], "wallet.lock_account", "{what}: op {i}");
            assert!(go[i].get("err").is_none(), "{what}: Go op {i}: {}", go[i]);
            assert_eq!(r[i]["err"]["kind"], "Locked", "{what}: op {i}: {}", r[i]);
            assert_eq!(
                r[i]["err"]["text"], "wallet locked: account is already locked",
                "{what}: op {i}"
            );
        }
        for (i, (g, rr)) in go.iter().zip(r).enumerate() {
            if !divergent.contains(&i) {
                assert_eq!(comparable(g), comparable(rr), "{what}: op {i}");
            }
        }
        // The divergent records draw nothing on either side, so the
        // session's counts are checked over every record.
        support::compare::check_wallet_draws(&what, &script, &go, r);
        support::compare::compare_exports(&what, &go_pe, &rust.export);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The `--watchlast` divergence (QK-0138, QK-0248; PARITY.md,
/// `purse-wallet`, item (8); ADR-0012 Rule 7) through
/// `wallet.load_active_data_filters`, with Go's result beside dcr-purse's.
/// Account 0's external branch has returned child 30 and nothing else has
/// returned an address; the gap limit is 5 and `watch_last` 2. Go starts
/// the external branch at 30 + 5 - 5 - 2 = 28 and loads children 28 to 35;
/// for the three branches that returned nothing (account 0's internal
/// branch, both of account 1's) `end - gapLimit` wraps, the start lands
/// past the end and Go loads none of them. dcr-purse loads the same
/// external run and, for each of those branches, its gap range, children
/// 0 to 4, which is what Go itself loads for them with `watch_last` 0 (the
/// second Go run). Every other record, the bytes drawn and the exports are
/// equal.
#[test]
fn watch_last_loads_the_gap_range_go_skips() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = |watch_last: u32| {
        json!({
            "format": "purse-opscript 1",
            "name": format!("QK-0138 --watchlast {watch_last}"),
            "setup": {"network": "simnet", "seed": "6666666666666666666666666666666666666666666666666666666666666666",
                      "pubpass": "public", "privpass": "private",
                      "rand": "6666666666666666666666666666666666666666666666666666666666666666",
                      "clock": 1_795_600_000},
            "ops": [
                {"op": "mgr.unlock", "pass": "private"},
                {"op": "mgr.new_account", "name": "one"},
                {"op": "mgr.mark_returned_child_index", "account": 0, "branch": 0, "child": 30},
                {"op": "mgr.lock"},
                {"op": "wallet.open", "backend": "recording", "gap_limit": 5, "watch_last": watch_last},
                // 5: the divergent record.
                {"op": "wallet.load_active_data_filters"},
                {"op": "wallet.close"},
            ],
        })
    };
    let dir = scratch("watch-last");
    let (go, go_pe) = go_run(&mut o, &script(2), &dir.join("go"));
    let (go_full, _) = go_run(&mut o, &script(0), &dir.join("go-full"));
    let rust = runner::run(&script(2), &dir.join("rust"))
        .unwrap_or_else(|e| panic!("watch_last: Rust runner: {e}"));
    let r = &rust.results;
    assert_eq!(go.len(), r.len(), "record count");
    let loads = |v: &Value| -> Vec<Vec<String>> {
        v["ok"]
            .as_array()
            .unwrap_or_else(|| panic!("a list of loads: {v}"))
            .iter()
            .map(|l| {
                assert_eq!(l["reload"], false);
                assert_eq!(l["outpoints"], json!([]));
                l["addrs"]
                    .as_array()
                    .expect("addrs")
                    .iter()
                    .map(|a| a.as_str().expect("address").to_owned())
                    .collect()
            })
            .collect()
    };
    let (g, full, rr) = (loads(&go[5]), loads(&go_full[5]), loads(&r[5]));
    eprintln!(
        "watch_last 2: Go loads {:?} children in {} calls; dcr-purse {:?} in {}; Go with watch_last 0 {:?}",
        g.iter().map(Vec::len).collect::<Vec<_>>(),
        g.len(),
        rr.iter().map(Vec::len).collect::<Vec<_>>(),
        rr.len(),
        full.iter().map(Vec::len).collect::<Vec<_>>(),
    );
    // Go: the external run of account 0 only, children 28 to 35.
    assert_eq!(g.len(), 1, "Go's calls: {g:?}");
    assert_eq!(g[0].len(), 8, "Go's external run");
    // Go with watch_last 0: children 0 to 35 of that branch and 0 to 4 of
    // the other three.
    assert_eq!(full.len(), 4, "Go's calls with watch_last 0: {full:?}");
    let full_ext = full
        .iter()
        .find(|l| l.len() == 36)
        .expect("the whole external branch");
    assert_eq!(
        full_ext[28..],
        g[0][..],
        "the run Go loads is the branch's last 8"
    );
    let gaps: BTreeSet<&Vec<String>> = full.iter().filter(|l| l.len() == 5).collect();
    assert_eq!(gaps.len(), 3, "three gap ranges with watch_last 0");
    // dcr-purse: Go's run, and each gap range Go skips.
    let mut expect: BTreeSet<&Vec<String>> = gaps;
    expect.insert(&g[0]);
    assert_eq!(
        rr.iter().collect::<BTreeSet<_>>(),
        expect,
        "dcr-purse's calls"
    );
    for (i, (gg, x)) in go.iter().zip(r).enumerate() {
        if i != 5 {
            assert_eq!(comparable(gg), comparable(x), "op {i}");
        }
    }
    support::compare::check_wallet_draws("watch_last", &script(2), &go, r);
    support::compare::compare_exports("watch_last", &go_pe, &rust.export);
    support::compare::compare_exports_exact("watch_last", &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0792's oracle confirmation (plan finding N1; PARITY.md,
/// `purse-wallet`, item (5)): addresses issued past the gap limit under
/// the ignore policy, then a reopen and `wallet.load_active_data_filters`,
/// which is what dcrwallet runs at startup and on a reconnect. With a gap
/// limit of 3, account 0 issues external children 0 to 5. Go at the pin
/// never records them as returned, so after the reopen its filter covers
/// children 0 to 2 of the branch and leaves the three issued past the gap
/// unwatched (a payment to them goes unseen); dcr-purse records child 5 as
/// returned in the same write (OQ4 (b)), so its filter covers 0 to 8,
/// every issued address included. Every other record and the bytes drawn
/// are equal; the exports differ only by that last returned child.
#[test]
fn qk0792_ignore_policy_addresses_are_watched_after_a_reopen() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let mut ops = vec![json!({"op": "wallet.open", "backend": "recording", "gap_limit": 3})];
    for _ in 0..6 {
        ops.push(json!({"op": "wallet.new_external_address", "account": 0, "policy": "ignore"}));
    }
    ops.push(json!({"op": "wallet.close"}));
    ops.push(json!({"op": "wallet.open", "backend": "recording", "gap_limit": 3}));
    let load = ops.len();
    ops.push(json!({"op": "wallet.load_active_data_filters"}));
    ops.push(json!({"op": "wallet.close"}));
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0792: ignore-policy addresses after a reopen",
        "setup": {"network": "simnet", "seed": "7979797979797979797979797979797979797979797979797979797979797979",
                  "pubpass": "public", "privpass": "private",
                  "rand": "7979797979797979797979797979797979797979797979797979797979797979",
                  "clock": 1_795_600_000},
        "ops": ops,
    });
    let what = "QK-0792";
    let dir = scratch("qk0792");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let r = &rust.results;
    assert_eq!(go.len(), r.len(), "{what}: record count");
    let issued: Vec<String> = go[1..7]
        .iter()
        .map(|x| {
            x["ok"]["addr"]
                .as_str()
                .expect("an issued address")
                .to_owned()
        })
        .collect();
    let calls = |v: &Value| -> Vec<Vec<String>> {
        v["ok"]
            .as_array()
            .unwrap_or_else(|| panic!("{what}: a list of loads: {v}"))
            .iter()
            .map(|l| {
                l["addrs"]
                    .as_array()
                    .expect("addrs")
                    .iter()
                    .map(|a| a.as_str().expect("address").to_owned())
                    .collect()
            })
            .collect()
    };
    let (g, rr) = (calls(&go[load]), calls(&r[load]));
    let watched = |c: &[Vec<String>]| -> Vec<bool> {
        issued
            .iter()
            .map(|a| c.iter().any(|l| l.contains(a)))
            .collect()
    };
    eprintln!(
        "{what}: issued children 0 to 5; watched after the reopen, Go {:?} in calls of {:?}, \
         dcr-purse {:?} in calls of {:?}",
        watched(&g),
        g.iter().map(Vec::len).collect::<Vec<_>>(),
        watched(&rr),
        rr.iter().map(Vec::len).collect::<Vec<_>>(),
    );
    assert_eq!(
        watched(&g),
        [true, true, true, false, false, false],
        "{what}: Go"
    );
    assert_eq!(watched(&rr), [true; 6], "{what}: dcr-purse");
    let lens = |c: &[Vec<String>]| {
        let mut v: Vec<usize> = c.iter().map(Vec::len).collect();
        v.sort_unstable();
        v
    };
    assert_eq!(lens(&g), [3, 3], "{what}: Go's calls (each branch 0 to 2)");
    assert_eq!(lens(&rr), [3, 9], "{what}: dcr-purse's calls");
    for (i, (gg, x)) in go.iter().zip(r).enumerate() {
        if i != load {
            assert_eq!(comparable(gg), comparable(x), "{what}: op {i}");
        }
    }
    support::compare::check_wallet_draws(what, &script, &go, r);
    let mut ge = purse_export_check::parse(&go_pe).expect("Go export");
    let re = purse_export_check::parse(&rust.export).expect("Rust export");
    support::gocorpus::state_wallet_addresses_export(&mut ge, &re, &script, &go, r, go.len());
    support::compare::compare_parsed(what, &ge, &re);
    support::compare::compare_parsed_exact(what, &ge, &re);
    let _ = std::fs::remove_dir_all(&dir);
}

/// OQ6 (b) (PARITY.md, `purse-wallet`, item (6)), with Go's result beside
/// dcr-purse's: a `SyncLastReturnedAddress` whose write fails. Account 0's
/// external branch has used child 2; a sync to child 4 succeeds on both
/// sides (the next child is 5), then a sync to child 2^31 fails in
/// `SyncAccountToAddrIndex` (`child index 2147483648 exceeds max`) on both
/// sides. Go has already moved its cursor to 2^31 - 2 before the write, so
/// its next external child is then 2^31 + 1 and `CurrentAddress` fails
/// deriving a hardened child from the public key; dcr-purse changes memory
/// only after the write commits, so its next child stays 5 and
/// `CurrentAddress` is the address at 5. Every other record, the bytes
/// drawn and the exports are equal (the failed write changed no row on
/// either side).
#[test]
fn failed_sync_moves_only_gos_cursor() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "OQ6 (b): a failed SyncLastReturnedAddress",
        "setup": {"network": "simnet", "seed": "6767676767676767676767676767676767676767676767676767676767676767",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6767676767676767676767676767676767676767676767676767676767676767",
                  "clock": 1_795_600_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.mark_used_child_index", "account": 0, "branch": 0, "child": 2},
            {"op": "mgr.lock"},
            {"op": "wallet.open", "backend": "recording", "gap_limit": 5},
            {"op": "wallet.branch_next_indexes", "account": 0},
            {"op": "wallet.sync_last_returned_address", "account": 0, "branch": 0, "child": 4},
            {"op": "wallet.branch_next_indexes", "account": 0},
            {"op": "wallet.address_at_idx", "account": 0, "branch": 0, "child": 5},
            // 8: the failing write.
            {"op": "wallet.sync_last_returned_address", "account": 0, "branch": 0, "child": 2_147_483_648_u64},
            // 9 and 10: the divergent records.
            {"op": "wallet.branch_next_indexes", "account": 0},
            {"op": "wallet.current_address", "account": 0},
            {"op": "wallet.close"},
            {"op": "mgr.account_properties", "account": 0},
        ],
    });
    let what = "OQ6 (b)";
    let dir = scratch("oq6b");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let r = &rust.results;
    assert_eq!(go.len(), r.len(), "{what}: record count");
    eprintln!(
        "{what}: after the failed sync, Go's next indexes {} and CurrentAddress {}; \
         dcr-purse's {} and {}",
        go[9]["ok"], go[10]["err"], r[9]["ok"], r[10]["ok"]
    );
    assert_eq!(
        r[6]["ok"],
        json!({"external": 5, "internal": 0}),
        "{what}: op 6"
    );
    assert_eq!(
        go[8]["err"]["kind"], "Invalid",
        "{what}: Go op 8: {}",
        go[8]
    );
    assert_eq!(
        go[8]["err"]["text"], "invalid operation: child index 2147483648 exceeds max",
        "{what}: Go op 8"
    );
    // Go: the cursor moved before the write.
    assert_eq!(
        go[9]["ok"],
        json!({"external": 2_147_483_649_u64, "internal": 0}),
        "{what}: Go op 9"
    );
    assert!(go[10].get("err").is_some(), "{what}: Go op 10: {}", go[10]);
    // dcr-purse: memory unchanged by the failed write.
    assert_eq!(r[9]["ok"], r[6]["ok"], "{what}: dcr-purse op 9");
    assert_eq!(
        r[10]["ok"]["addr"], go[7]["ok"]["addr"],
        "{what}: dcr-purse op 10"
    );
    for (i, (g, x)) in go.iter().zip(r).enumerate() {
        if ![9, 10].contains(&i) {
            assert_eq!(comparable(g), comparable(x), "{what}: op {i}");
        }
    }
    assert_eq!(go[12]["ok"]["extret"], 4, "{what}: the last returned child");
    support::compare::check_wallet_draws(what, &script, &go, r);
    support::compare::compare_exports(what, &go_pe, &rust.export);
    support::compare::compare_exports_exact(what, &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The address buffers' generated scripts (`support::addrgen`,
/// `PURSE_UDB_WALLET_ADDR_SCRIPTS`, default 8) on the four networks in
/// turn: allocations under each gap policy and none, failed allocations,
/// syncs up, down and failing, the readers, the change address and the
/// filter loads, across sessions, reopens and checkpoints. OQ4 (b) is
/// stated in Go's input (`support::addrgen::go_script_stating_oq4b`): Go
/// runs the script with each address the Rust run issued recorded as
/// returned right after its issuance, and every record, checkpoint export
/// and final export, masked and unmasked, and the bytes drawn must then be
/// equal. Go's run of the script as written is shown beside: the number of
/// records in which it differs from dcr-purse's, the footprint of OQ4 (b)
/// (plus QK-0270's panics, which a `Policy` error matches in the
/// statement).
#[test]
fn generated_wallet_address_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_ADDR_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-addresses-generated");
    let (mut ops, mut stated, mut footprint, mut scripts_differing) = (0, 0, 0, 0);
    let mut loads_reported = 0;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate_wallet_addresses(&mut rng, id);
        let what = format!("generated wallet addresses {id}: {script}");
        let (results, inserted, differing) = differential_stating_oq4b(&mut o, &what, &script);
        ops += results.len();
        stated += inserted;
        footprint += differing;
        scripts_differing += usize::from(differing > 0);
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if r.get("err").is_some() {
                *errors.entry(op.clone()).or_default() += 1;
            }
            if op == "wallet.backend_filter_loads" {
                loads_reported += r["ok"].as_array().map_or(0, Vec::len);
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet address scripts, {ops} operations equal with {stated} issued \
         addresses recorded as returned on Go's side (OQ4 (b)), {loads_reported} filter loads \
         reported by wallet.backend_filter_loads; Go's run of the scripts as written differs \
         from dcr-purse's in {footprint} records of {scripts_differing} scripts; networks {networks:?}; by operation {seen:?}; errors {errors:?}"
    );
    if count >= 8 {
        assert_eq!(networks.len(), 4, "all four networks");
        for op in ADDR_GEN_OPS {
            assert!(seen.contains_key(*op), "{op} never drawn");
        }
        assert!(stated > 0, "no address issued");
    }
}

/// The unmined record path's generated scripts (`support::unminedgen`,
/// `PURSE_UDB_WALLET_UNMINED_SCRIPTS`, default 8) on the four networks in
/// turn through the live differential: every record (the filter loads of
/// each `wallet.add_transaction` included), the bytes drawn, every
/// checkpoint and the final export, masked and unmasked. Each script must
/// record at least one transaction; across the scripts, at least one
/// record must load outpoints into the filter, one must be refused, a
/// multisig output must be read back spent by an input other than the
/// first, a P2SH output of the imported foreign multisig script must be
/// credited with no multisig output, and every network must run.
#[test]
fn generated_wallet_unmined_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_UNMINED_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-unmined-generated");
    let (mut ops, mut recorded, mut watched) = (0, 0, 0);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    let (mut later_spender, mut foreign_credited) = (0, 0);
    for id in 0..count {
        let script = generate_wallet_unmined(&mut rng, id);
        let what = format!("generated unmined records {id}: {script}");
        let results = differential(&mut o, &what, &script);
        ops += results.len();
        let (ok, w) = unmined_records(&results);
        assert!(ok >= 1, "{what}: no transaction recorded");
        let (l, f) = multisig_reads(&script, &results);
        later_spender += l;
        foreign_credited += f;
        recorded += ok;
        watched += w;
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if let Some(e) = r.get("err") {
                *errors
                    .entry(format!("{op} {}", e["kind"].as_str().unwrap_or_default()))
                    .or_default() += 1;
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated unmined record scripts, {ops} operations equal; {recorded} \
         wallet.add_transaction calls succeeded, {watched} of them loading outpoints; \
         {later_spender} multisig outputs read back spent by an input other than the first, \
         {foreign_credited} credited outputs of the imported foreign script read back with no \
         multisig output; networks {networks:?}; by operation {seen:?}; errors {errors:?}"
    );
    if count >= 8 {
        assert_eq!(networks.len(), 4, "all four networks");
        assert!(watched > 0, "no record loaded an outpoint");
        assert!(
            later_spender > 0,
            "no multisig output spent by a later input"
        );
        assert!(
            foreign_credited > 0,
            "no imported foreign script's output read back"
        );
        assert!(
            errors
                .keys()
                .any(|k| k.starts_with("wallet.add_transaction ")),
            "no wallet.add_transaction refused"
        );
    }
}

/// The transaction creation and sends' generated scripts
/// (`support::sendgen`, `PURSE_UDB_WALLET_SEND_SCRIPTS`, default 8) on the
/// four networks in turn through the live differential: every record (the
/// transactions authored and published, the published transactions' hex,
/// the filter loads and the bytes drawn compared exactly), every
/// checkpoint and the final export, masked and unmasked. Across the
/// scripts at least one send must succeed, one must fail at its publish,
/// one of the transactions only `isRelevantTx`'s redeem-script or output
/// branch makes relevant must be published, every operation of
/// [`SEND_GEN_OPS`] must run and every network must run.
#[test]
fn generated_wallet_send_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_SEND_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-send-generated");
    let (mut ops, mut sent, mut failed_publish, mut drawn) = (0, 0, 0, 0);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    // Successful publishes of the transactions only `isRelevantTx`'s
    // redeem-script and output branches make relevant.
    let mut relevance: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate_wallet_send(&mut rng, id);
        let what = format!("generated wallet sends {id}: {script}");
        let results = differential(&mut o, &what, &script);
        ops += results.len();
        let (ok, fp) = send_outcomes(&results);
        sent += ok;
        failed_publish += fp;
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if let Some(e) = r.get("err") {
                *errors
                    .entry(format!("{op} {}", e["kind"].as_str().unwrap_or_default()))
                    .or_default() += 1;
            }
            if op.starts_with("wallet.send") || op == "wallet.new_unsigned_transaction" {
                drawn += r["drawn"].as_u64().unwrap_or(0);
            }
            if op == "wallet.publish_transaction" && r.get("ok").is_some() {
                let i = usize::try_from(r["i"].as_u64().expect("i")).expect("index");
                let tx = script["ops"][i]["tx"].as_str().expect("tx");
                if tx == "rsonly" || tx == "outpay" {
                    *relevance.entry(tx.to_owned()).or_default() += 1;
                }
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet send scripts, {ops} operations equal; {sent} sends \
         succeeded, {failed_publish} failed at the publish; {drawn} bytes drawn by the \
         authoring operations; networks {networks:?}; redeem-script and output-only \
         publishes {relevance:?}; by operation {seen:?}; errors {errors:?}"
    );
    if count >= 8 {
        assert!(
            !relevance.is_empty(),
            "no redeem-script or output-only transaction published"
        );
        assert_eq!(networks.len(), 4, "all four networks");
        assert!(sent > 0, "no send succeeded");
        assert!(failed_publish > 0, "no send failed at its publish");
        for op in SEND_GEN_OPS {
            assert!(seen.contains_key(*op), "{op} never ran");
        }
    }
}

/// The multisig and consolidation paths' generated scripts
/// (`support::msgen`, `PURSE_UDB_WALLET_MULTISIG_SCRIPTS`, default 8) on
/// the four networks in turn through the live differential, OQ5 (b)
/// stated in each script as the hand-written scripts state it
/// (`state_oq5b_in_script`: a `wallet.add_transaction` of each multisig
/// send that succeeds, right after it, on both sides): every record (the
/// multisig transactions, the published transactions, the filter loads
/// and the bytes drawn compared exactly), every checkpoint and the final
/// export, masked and unmasked. At least one multisig send, one multisig
/// send of 0 atoms and one consolidation must succeed, one of them must
/// fail at its publish and every operation of [`MS_GEN_OPS`] must run,
/// which script 0's undrawn session does at every seed
/// (`the_undrawn_multisig_session_covers_at_every_seed`), and four scripts
/// or more must run on every network, which the ids force.
#[test]
fn generated_wallet_multisig_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_MULTISIG_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-multisig-generated");
    let (mut ops, mut sent, mut consolidated, mut failed_publish, mut stated) = (0, 0, 0, 0, 0);
    let mut zero = 0;
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let plain = generate_wallet_multisig(&mut rng, id);
        let (script, inserted) = state_oq5b_in_script(&plain, |s| {
            let dir = scratch("wallet-multisig-state");
            let run = runner::run(s, &dir)
                .unwrap_or_else(|e| panic!("generated wallet multisig {id}: Rust runner: {e}"));
            let _ = std::fs::remove_dir_all(&dir);
            run.results
        });
        let what = format!("generated wallet multisig {id}: {script}");
        let results = differential(&mut o, &what, &script);
        ops += results.len();
        stated += inserted;
        let (s, c, f) = multisig_outcomes(&results);
        sent += s;
        consolidated += c;
        failed_publish += f;
        zero += zero_value_sends(&script, &results);
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if let Some(e) = r.get("err") {
                *errors
                    .entry(format!("{op} {}", e["kind"].as_str().unwrap_or_default()))
                    .or_default() += 1;
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet multisig scripts, {ops} operations equal; {sent} multisig \
         sends and {consolidated} consolidations succeeded ({stated} sends stated, \
         {zero} of 0 atoms), {failed_publish} failed at the publish; networks {networks:?}; by operation {seen:?}; \
         errors {errors:?}"
    );
    if count >= 4 {
        assert_eq!(networks.len(), 4, "all four networks");
    }
    if count > 0 {
        assert!(sent > 0, "no multisig send succeeded");
        assert!(zero > 0, "no multisig send of 0 atoms succeeded");
        assert!(consolidated > 0, "no consolidation succeeded");
        assert!(failed_publish > 0, "nothing failed at its publish");
        for op in MS_GEN_OPS {
            assert!(seen.contains_key(*op), "{op} never ran");
        }
    }
}

/// What `generated_wallet_multisig_scripts_match_go` requires of its runs
/// does not depend on `PURSE_TEST_SEED`: on dcr-purse's runner alone, the
/// first session of generated script 0 runs every operation of
/// [`MS_GEN_OPS`], sends 0 atoms, consolidates and fails one send at its
/// publish. Past 0, the seeds are ones at which the drawn sessions of
/// eight scripts alone have no successful send of 0 atoms (4, 27, 40), no
/// failed publish (24, 31) or no consolidation (39).
#[test]
fn the_undrawn_multisig_session_covers_at_every_seed() {
    for seed in [0, 4, 24, 27, 31, 39, 40] {
        let mut rng = SplitMix64::for_label("purse-udb-wallet-multisig-generated", seed);
        let mut script = generate_wallet_multisig(&mut rng, 0);
        // Through the first session's end; the drawn ones are not run.
        let ops = script["ops"].as_array_mut().expect("ops");
        let close = ops
            .iter()
            .position(|o| o["op"] == "wallet.close")
            .expect("a session");
        ops.truncate(close + 1);
        let open = ops
            .iter()
            .position(|o| o["op"] == "wallet.open")
            .expect("a session");
        let (script, stated) = state_oq5b_in_script(&script, |s| {
            let dir = scratch("wallet-multisig-cover");
            let run =
                runner::run(s, &dir).unwrap_or_else(|e| panic!("seed {seed}: Rust runner: {e}"));
            let _ = std::fs::remove_dir_all(&dir);
            run.results
        });
        let dir = scratch("wallet-multisig-cover");
        let results = runner::run(&script, &dir)
            .unwrap_or_else(|e| panic!("seed {seed}: Rust runner: {e}"))
            .results;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(stated, 1, "seed {seed}: one send succeeds");
        assert_eq!(
            multisig_outcomes(&results),
            (1, 1, 1),
            "seed {seed}: one send, one consolidation, one failed publish"
        );
        assert_eq!(
            zero_value_sends(&script, &results),
            1,
            "seed {seed}: the send is of 0 atoms"
        );
        for op in MS_GEN_OPS {
            assert!(
                results[open..].iter().any(|r| r["op"] == *op),
                "seed {seed}: {op} never ran in the undrawn session"
            );
        }
    }
}

/// The individual splits' generated scripts (`support::splitgen`,
/// `PURSE_UDB_WALLET_SPLIT_SCRIPTS`, default 8) on the four networks in
/// turn through the live differential, OQ4 (b) stated in each script as
/// `support::splitgen::Oq4b` states it, on both sides: every record
/// (the split transactions, the published transactions, the filter loads
/// and the bytes drawn compared exactly), every checkpoint and the final
/// export, masked and unmasked. Each script starts with a split that fails
/// at its publish and a signed one that succeeds and marks nothing used.
/// Across eight scripts or more at least one split must succeed unsigned,
/// and every network and every operation of [`SPLIT_GEN_OPS`] must run.
#[test]
fn generated_wallet_split_scripts_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_WALLET_SPLIT_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-udb-wallet-split-generated");
    let (mut ops, mut drawn) = (0, 0);
    let mut stated = Oq4b::default();
    let mut total = SplitOutcomes::default();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut networks: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let plain = generate_wallet_split(&mut rng, id);
        let dir = scratch("split-state");
        let (_, script) = runner::run_inserting(&plain, &dir, &mut |ops, results, next| {
            stated.insert(ops, results, next)
        })
        .unwrap_or_else(|e| panic!("generated wallet splits {id}: {e}: {plain}"));
        let _ = std::fs::remove_dir_all(&dir);
        let what = format!("generated wallet splits {id}: {script}");
        let results = differential(&mut o, &what, &script);
        ops += results.len();
        let n = split_outcomes(&script, &results);
        total.signed += n.signed;
        total.nothing_marked += n.nothing_marked;
        total.unsigned += n.unsigned;
        total.failed_publish += n.failed_publish;
        assert!(
            n.failed_publish > 0,
            "{what}: the first split fails at its publish"
        );
        assert!(
            n.nothing_marked > 0,
            "{what}: the second split succeeds and marks nothing"
        );
        *networks
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        for r in &results {
            let op = r["op"].as_str().expect("op").to_owned();
            if op == "wallet.individual_split" {
                drawn += r["drawn"].as_u64().unwrap_or(0);
                if let Some(e) = r.get("err") {
                    *errors
                        .entry(e["kind"].as_str().unwrap_or_default().to_owned())
                        .or_default() += 1;
                }
            }
            *seen.entry(op).or_default() += 1;
        }
    }
    eprintln!(
        "{count} generated wallet split scripts, {ops} operations equal; {} splits succeeded \
         signed, {} of them marking nothing, and {} unsigned, {} failed at the publish; OQ4 (b) \
         stated after {} operations and before {}; {drawn} bytes drawn by the splits; networks \
         {networks:?}; by operation {seen:?}; splits' errors {errors:?}",
        total.signed,
        total.nothing_marked,
        total.unsigned,
        total.failed_publish,
        stated.after,
        stated.before,
    );
    if count >= 8 {
        assert_eq!(networks.len(), 4, "all four networks");
        assert!(total.unsigned > 0, "no unsigned split succeeded");
        for op in SPLIT_GEN_OPS {
            assert!(seen.contains_key(*op), "{op} never ran");
        }
    }
}

/// OQ4 (b) (decided 2026-11-29; QK-0253; PARITY.md, `purse-wallet`, item
/// (5)) and QK-0272 (decided 2026-12-02; PARITY.md, `purse-wallet`,
/// individual splits) as an individual split meets them: the split address
/// is issued in a write transaction of its own, and an unsigned split also
/// writes its change address's row in a write transaction of its own, each
/// raising the branch's last returned child in dcr-purse and not in Go. A
/// split that then fails, or is left unsigned, marks nothing used, so Go
/// forgets every child it took at the next open and hands them out again.
///
/// Go's run of the script as written is shown beside dcr-purse's: a split
/// refused for its balance (child 0), an unsigned one (split child 1,
/// change child 2), and a new session. Every record before the second
/// `wallet.open` is equal; after it the branch's next child (Go 0,
/// dcr-purse 3) and the split's address differ, both printed, and the
/// export taken between the sessions differs in account 0's last returned
/// internal child (Go none, dcr-purse 2) and internal child 2's row
/// (dcr-purse alone). Then Go is given child 2's row and last-returned
/// mark (`mgr.sync_account_to_addr_index` and
/// `mgr.mark_returned_child_index`) between the sessions, in its input
/// alone: every record and export is dcr-purse's.
#[test]
fn a_refused_split_keeps_its_address_returned_where_go_forgets_it() {
    use support::compare::{
        check_record, check_wallet_draws, compare_checkpoints, compare_exports,
        compare_exports_exact, go_checkpoints,
    };
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = multisig_divergence_script(
        "OQ4 (b): the split address of a refused split",
        &[
            json!({"op": "wallet.individual_split", "count": 2, "source_account": 0,
                   "minconf": 1, "needed": 1_000_000_000, "rand": "91".repeat(32)}),
            json!({"op": "wallet.individual_split", "count": 2, "source_account": 0,
                   "minconf": 1, "needed": 20_000_000, "dont_sign_tx": true,
                   "rand": "92".repeat(32)}),
            json!({"op": "wallet.branch_next_indexes", "account": 0}),
            json!({"op": "wallet.close"}),
            json!({"op": "rt.checkpoint", "name": "between"}),
            json!({"op": "wallet.open", "gap_limit": 6, "backend": "recording",
                   "relay_fee": 10000}),
            json!({"op": "wallet.branch_next_indexes", "account": 0}),
            json!({"op": "wallet.individual_split", "count": 1, "source_account": 0,
                   "minconf": 1, "needed": 20_000_000, "dont_sign_tx": true,
                   "rand": "93".repeat(32)}),
        ],
    );
    let what = "OQ4 (b) + QK-0272, splits";
    let close = op_index(&script, "wallet.close");
    let dir = scratch("oq4b-split");
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));

    let (plain, _) = go_run(&mut o, &script, &dir.join("go-plain"));
    assert_eq!(plain.len(), rust.results.len(), "{what}: record count");
    let (next, again) = (close + 3, close + 4);
    for (k, (g, r)) in plain.iter().zip(&rust.results).enumerate() {
        if k != next && k != again {
            check_record(what, g, r);
        }
        assert_eq!(g["drawn"], r["drawn"], "{what}: op {k}: bytes drawn");
    }
    assert!(
        plain[close - 3]["err"]["kind"] == "InsufficientBalance"
            && plain[close - 2].get("ok").is_some(),
        "{what}: a refused split, then an unsigned one"
    );
    eprintln!(
        "{what}: the next children after the reopen, Go: {}, dcr-purse: {}",
        plain[next]["ok"], rust.results[next]["ok"]
    );
    // Children 0 (the refused split), 1 and 2 (the unsigned one's split
    // address and its change, QK-0272) were issued: dcr-purse goes on past
    // the change address, Go starts again.
    assert_eq!(plain[next]["ok"]["internal"], 0, "{what}: Go forgets");
    assert_eq!(
        rust.results[next]["ok"]["internal"], 3,
        "{what}: dcr-purse keeps"
    );
    eprintln!(
        "{what}: the split after the reopen, Go: {}, dcr-purse: {}",
        plain[again]["ok"]["tx"], rust.results[again]["ok"]["tx"]
    );
    let first_script = |v: &Value| {
        let tx = v["ok"]["tx"].as_str().expect("tx").to_owned();
        let at = tx.find("1976a914").expect("a P2PKH output");
        tx[at + 8..at + 48].to_owned()
    };
    assert_ne!(
        first_script(&plain[again]),
        first_script(&rust.results[again])
    );
    let plain_cps = go_checkpoints(&plain, &dir.join("go-plain"));
    let diffs = export_differences(&plain_cps[0].1, &rust.checkpoints[0].1);
    print_differences(
        &format!("{what}: Go's export between the sessions beside dcr-purse's"),
        &diffs,
    );
    let names: Vec<&str> = diffs.iter().map(|(n, _, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["accounts", "addresses", "derived"],
        "{what}: the sections"
    );
    for (name, g, r) in &diffs {
        if name == "addresses" {
            assert!(
                g.is_empty() && r.len() == 1 && r[0].contains("branch=1 index=2"),
                "{what}: [addresses]: internal child 2's row alone: Go {g:?}, dcr-purse {r:?}"
            );
        } else {
            assert!(g.len() == 1 && r.len() == 1, "{what}: [{name}]: one line");
            assert_eq!(
                g[0].replace(" intret=4294967295", " intret=2"),
                r[0],
                "{what}: [{name}]: the last returned internal child alone"
            );
        }
    }

    let mut stated = script.clone();
    {
        let ops = stated["ops"].as_array_mut().expect("ops");
        ops.insert(
            close + 1,
            json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "branch": 1, "index": 2}),
        );
        ops.insert(
            close + 2,
            json!({"op": "mgr.mark_returned_child_index", "account": 0, "branch": 1, "child": 2}),
        );
    }
    let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
    let go = without_records(&go_all, &[close + 1, close + 2]);
    assert_eq!(go.len(), rust.results.len(), "{what}: stated record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(&format!("{what}, stated"), g, r);
    }
    check_wallet_draws(what, &script, &go, &rust.results);
    let go_cps = go_checkpoints(&go_all, &dir.join("go"));
    compare_checkpoints(what, &go_cps, &rust.checkpoints);
    for ((name, g), (_, r)) in go_cps.iter().zip(&rust.checkpoints) {
        compare_exports_exact(&format!("{what}: checkpoint {name}"), g, r);
    }
    // The last split, unsigned, issued split child 3 and change child 4;
    // its statements in Go's input are after the close.
    let mut go_final = stated.clone();
    {
        let ops = go_final["ops"].as_array_mut().expect("ops");
        ops.push(
            json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "branch": 1, "index": 4}),
        );
        ops.push(
            json!({"op": "mgr.mark_returned_child_index", "account": 0, "branch": 1, "child": 4}),
        );
    }
    let (_, go_final_pe) = go_run(&mut o, &go_final, &dir.join("go-final"));
    let last = export_differences(&go_pe, &rust.export);
    assert_eq!(
        last.len(),
        3,
        "{what}: only the last split's children are unstated"
    );
    compare_exports(what, &go_final_pe, &rust.export);
    compare_exports_exact(what, &go_final_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// OQ4 (b) inside a split's own call: a signed split that succeeds and
/// marks nothing of its source's internal branch used (it builds no output,
/// or outputs of 0 atoms, and its change goes to another account) ends in
/// `watchHDAddrs`, which loads the filter through the branch's last
/// returned child plus the gap limit. dcr-purse's is the split address's
/// child, recorded by its issue, and Go's is none, so dcr-purse's filter
/// holds one address more, a superset of Go's while `watch_last` is 0, as
/// here
/// ([`with_watch_last_a_split_that_marks_nothing_starts_its_load_later`]).
///
/// Go's run of each script as written is shown beside dcr-purse's: every
/// record is equal but for the filter loads of the split and of the one
/// after it, whose used mark raises both sides' last returned child to the
/// same value; both sides have then loaded the same addresses, and the
/// final exports are equal. Then Go is given the child
/// (`wallet.sync_last_returned_address`) before the first split, in its
/// input alone: every record is dcr-purse's.
#[test]
fn a_signed_split_that_marks_nothing_watches_one_address_more() {
    use support::compare::{check_record, check_wallet_draws, compare_exports_exact};
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    for (count, needed) in [(0, 1_000_000), (2, 0)] {
        let what = format!("OQ4 (b), a signed split of {count} outputs of {needed} atoms");
        let mut script = multisig_divergence_script(
            &what,
            &[
                json!({"op": "wallet.individual_split", "count": count, "source_account": 0,
                       "change_account": 1, "minconf": 1, "needed": needed,
                       "rand": "97".repeat(32)}),
                json!({"op": "wallet.individual_split", "count": 1, "source_account": 0,
                       "change_account": 1, "minconf": 1, "needed": 1_000_000,
                       "rand": "98".repeat(32)}),
                json!({"op": "wallet.address_at_idx", "account": 0, "branch": 1, "child": 6}),
            ],
        );
        let ops = script["ops"].as_array_mut().expect("ops");
        for (k, op) in [
            json!({"op": "mgr.unlock", "pass": "private"}),
            json!({"op": "mgr.new_account", "name": "second"}),
            json!({"op": "mgr.lock"}),
        ]
        .into_iter()
        .enumerate()
        {
            ops.insert(k, op);
        }
        let first = op_index(&script, "wallet.individual_split");
        let dir = scratch("oq4b-split-loads");
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
        let (plain, plain_pe) = go_run(&mut o, &script, &dir.join("go-plain"));
        assert_eq!(plain.len(), rust.results.len(), "{what}: record count");
        let loaded = |r: &Value| -> BTreeSet<String> {
            r["ok"]["loads"]
                .as_array()
                .unwrap_or_else(|| panic!("{what}: a split failed: {r}"))
                .iter()
                .flat_map(|l| l["addrs"].as_array().expect("addrs"))
                .map(|a| a.as_str().expect("address").to_owned())
                .collect()
        };
        let mut both = [BTreeSet::new(), BTreeSet::new()];
        for (k, (g, r)) in plain.iter().zip(&rust.results).enumerate() {
            let (mut g, mut r) = (g.clone(), r.clone());
            if k == first || k == first + 1 {
                both[0].extend(loaded(&g));
                both[1].extend(loaded(&r));
                assert_ne!(g["ok"]["loads"], r["ok"]["loads"], "{what}: op {k}");
                for v in [&mut g, &mut r] {
                    v["ok"].as_object_mut().expect("record").remove("loads");
                }
            }
            check_record(&what, &g, &r);
        }
        let (g, r) = (loaded(&plain[first]), loaded(&rust.results[first]));
        eprintln!("{what}: addresses its filter load holds, Go ({}):", g.len());
        eprintln!("  {g:?}");
        eprintln!("{what}: dcr-purse ({}):", r.len());
        eprintln!("  {r:?}");
        let more: Vec<&String> = r.difference(&g).collect();
        assert!(g.is_subset(&r), "{what}: dcr-purse's load is a superset");
        assert_eq!(more.len(), 1, "{what}: of one address more");
        // Internal child 6: the split address's child, 0, and the gap
        // limit, where Go's load ends at child 5.
        let at = &rust.results[first + 2]["ok"];
        assert!(
            at.to_string().contains(more[0].as_str()),
            "{what}: {more:?} is not internal child 6: {at}"
        );
        assert_eq!(both[0], both[1], "{what}: loaded by the end of both splits");
        compare_exports_exact(&what, &plain_pe, &rust.export);

        let mut stated = script.clone();
        stated["ops"].as_array_mut().expect("ops").insert(
            first,
            json!({"op": "wallet.sync_last_returned_address", "account": 0, "branch": 1,
                   "child": 0}),
        );
        let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
        let go = without_records(&go_all, &[first]);
        for (g, r) in go.iter().zip(&rust.results) {
            check_record(&format!("{what}, stated"), g, r);
        }
        check_wallet_draws(&what, &script, &go, &rust.results);
        compare_exports_exact(&what, &go_pe, &rust.export);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The other end of the range that `watchHDAddrs` loads, with `--watchlast`
/// set (OQ4 (b); PARITY.md, `purse-wallet`, individual splits): a branch's
/// first load starts at its last returned child less `watch_last`
/// (`wallet/wallet.go:1004-1006`), so a last returned child that is higher
/// in dcr-purse starts the range later too, and the oldest children of Go's
/// range are not loaded.
///
/// Account 0 has issued internal children 0 to 8, returned on both sides
/// (stated), the gap limit is 20 and nothing is used. Then none or two
/// unsigned splits, a signed one with a count of 0, which makes the first
/// load, and one with an output: dcr-purse's last returned child is 9 at
/// that load, or 11, where Go's is 8. With `watch_last` 2 Go's filter holds
/// internal child 6 (children 6 to 8 after the two unsigned splits) and
/// dcr-purse's does not, after the last split as before it; nothing else
/// differs by then. With `watch_last` 0 the filters end up equal. Every
/// record but the loads and every export is equal, and with the child
/// stated in Go's input before the first signed split every record is.
#[test]
fn with_watch_last_a_split_that_marks_nothing_starts_its_load_later() {
    use support::compare::{check_record, check_wallet_draws, compare_exports_exact};
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let sync = |account: u32, branch: u32, child: u32| {
        json!({"op": "wallet.sync_last_returned_address", "account": account,
               "branch": branch, "child": child})
    };
    let split = |count: u32, rand: &str| {
        json!({"op": "wallet.individual_split", "count": count, "source_account": 0,
               "change_account": 1, "minconf": 1, "needed": 1_000_000,
               "rand": rand.repeat(32)})
    };
    for (watch_last, unsigned, only_go) in [(2, 0, 6..7), (2, 2, 6..9), (0, 0, 0..0), (0, 2, 0..0)]
    {
        let what = format!("OQ4 (b), watch_last {watch_last}, {unsigned} unsigned splits before");
        let mut rest =
            vec![json!({"op": "wallet.new_internal_address", "account": 0, "policy": "error"}); 9];
        // Each branch has returned an address, so that QK-0138 does not
        // show: Go skips a branch that has returned none.
        rest.extend([sync(0, 1, 8), sync(0, 0, 0), sync(1, 0, 0), sync(1, 1, 0)]);
        for k in 0..unsigned {
            let mut op = split(1, ["99", "9a"][k]);
            op["dont_sign_tx"] = json!(true);
            rest.push(op);
        }
        rest.extend([split(0, "97"), split(1, "98")]);
        for child in 0..36 {
            rest.push(
                json!({"op": "wallet.address_at_idx", "account": 0, "branch": 1, "child": child}),
            );
        }
        let mut script = multisig_divergence_script(&what, &rest);
        let ops = script["ops"].as_array_mut().expect("ops");
        let open = ops
            .iter_mut()
            .find(|o| o["op"] == "wallet.open")
            .expect("wallet.open");
        open["gap_limit"] = json!(20);
        open["watch_last"] = json!(watch_last);
        for (k, op) in [
            json!({"op": "mgr.unlock", "pass": "private"}),
            json!({"op": "mgr.new_account", "name": "second"}),
            json!({"op": "mgr.lock"}),
        ]
        .into_iter()
        .enumerate()
        {
            ops.insert(k, op);
        }
        let signed = op_index(&script, "wallet.individual_split") + unsigned;
        let dir = scratch("watch-last-split");
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
        let (plain, plain_pe) = go_run(&mut o, &script, &dir.join("go-plain"));
        assert_eq!(plain.len(), rust.results.len(), "{what}: record count");
        let mut filters = [BTreeSet::new(), BTreeSet::new()];
        for (k, (g, r)) in plain.iter().zip(&rust.results).enumerate() {
            let (mut g, mut r) = (g.clone(), r.clone());
            if k == signed || k == signed + 1 {
                for (v, filter) in [&mut g, &mut r].into_iter().zip(&mut filters) {
                    let loads = v["ok"]
                        .as_object_mut()
                        .unwrap_or_else(|| panic!("{what}: a split failed"))
                        .remove("loads")
                        .expect("loads");
                    for l in loads.as_array().expect("loads") {
                        for a in l["addrs"].as_array().expect("addrs") {
                            filter.insert(a.as_str().expect("address").to_owned());
                        }
                    }
                }
            }
            check_record(&what, &g, &r);
        }
        let [g, r] = &filters;
        let only = |a: &BTreeSet<String>, b: &BTreeSet<String>| -> Vec<usize> {
            let diff: Vec<&String> = a.difference(b).collect();
            let children: Vec<usize> = (0..36)
                .filter(|c| {
                    let at = plain[signed + 2 + c]["ok"].to_string();
                    diff.iter().any(|d| at.contains(d.as_str()))
                })
                .collect();
            assert_eq!(children.len(), diff.len(), "{what}: internal children all");
            children
        };
        eprintln!(
            "{what}: the filters after both signed splits hold {} (Go) and {} (dcr-purse) \
             addresses; account 0's internal children only in Go's {:?}, only in dcr-purse's {:?}",
            g.len(),
            r.len(),
            only(g, r),
            only(r, g)
        );
        assert_eq!(only(g, r), only_go.collect::<Vec<_>>(), "{what}");
        assert_eq!(only(r, g), Vec::<usize>::new(), "{what}");
        compare_exports_exact(&what, &plain_pe, &rust.export);

        let mut stated = script.clone();
        let child = 9 + u32::try_from(unsigned).expect("a small count");
        stated["ops"]
            .as_array_mut()
            .expect("ops")
            .insert(signed, sync(0, 1, child));
        let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
        let go = without_records(&go_all, &[signed]);
        for (g, r) in go.iter().zip(&rust.results) {
            check_record(&format!("{what}, stated"), g, r);
        }
        check_wallet_draws(&what, &script, &go, &rust.results);
        compare_exports_exact(&what, &go_pe, &rust.export);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// QK-0272, fixed (decided 2026-12-02; PARITY.md, `purse-wallet`,
/// individual splits): in Go the change child of an unsigned split gets no
/// address row, so when the caller signs and publishes the transaction Go
/// credits the change only if something else has written the row;
/// dcr-purse writes the change row in a write transaction of its own when
/// the unsigned split is authored, as `NewUnsignedTransaction` does.
///
/// Go's run as written is shown beside dcr-purse's. A split from account 1
/// with its change to account 2 (which has issued no internal address): Go
/// has no row for account 2's internal child 0 after authoring or after
/// the wallet signs and publishes the transaction, and an individual split
/// of account 2 fails with `InsufficientBalance` (about 0.8 DCR of change
/// unrecognised); dcr-purse has the row right after authoring, credits the
/// change on publish, and spends it in account 2's split. A split from
/// account 0 to itself shows the missing row before the publish in Go
/// alone, while dcr-purse has it immediately. Then Go is given the change
/// (and OQ4 (b) split) children via `wallet.sync_last_returned_address`
/// right after each unsigned split, in its input alone: every record, draw
/// count and final export (masked and exact) equals dcr-purse's.
#[test]
fn an_unsigned_split_writes_its_change_row_where_go_drops_it() {
    use support::compare::{
        check_record, check_wallet_draws, compare_exports, compare_exports_exact,
    };
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let mut script = multisig_divergence_script(
        "QK-0272: an unsigned split's change",
        &[
            json!({"op": "wallet.individual_split", "count": 2, "source_account": 1,
                   "change_account": 2, "minconf": 1, "needed": 10_000_000,
                   "dont_sign_tx": true, "rand": "94".repeat(32), "label": "other"}),
            json!({"op": "wallet.sign_transaction", "tx": "other", "label": "others"}),
            json!({"op": "wallet.known_address", "addr": {"acct": 2, "branch": 1, "index": 0}}),
            json!({"op": "wallet.publish_transaction", "tx": "others"}),
            json!({"op": "wallet.known_address", "addr": {"acct": 2, "branch": 1, "index": 0}}),
            json!({"op": "wallet.individual_split", "count": 1, "source_account": 2,
                   "minconf": 0, "needed": 1_000_000, "rand": "95".repeat(32)}),
            json!({"op": "wallet.individual_split", "count": 2, "source_account": 0,
                   "minconf": 1, "needed": 10_000_000, "dont_sign_tx": true,
                   "rand": "96".repeat(32), "label": "same"}),
            json!({"op": "wallet.sign_transaction", "tx": "same", "label": "sames"}),
            json!({"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 1}}),
            json!({"op": "wallet.publish_transaction", "tx": "sames"}),
            json!({"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 1}}),
        ],
    );
    let ops = script["ops"].as_array_mut().expect("ops");
    // Two more accounts, and the 1 DCR output account 1's.
    for (k, op) in [
        json!({"op": "mgr.unlock", "pass": "private"}),
        json!({"op": "mgr.new_account", "name": "second"}),
        json!({"op": "mgr.new_account", "name": "third"}),
        json!({"op": "mgr.sync_account_to_addr_index", "account": 1, "index": 1, "branch": 0}),
        json!({"op": "mgr.lock"}),
    ]
    .into_iter()
    .enumerate()
    {
        ops.insert(k, op);
    }
    for op in ops.iter_mut() {
        if op["op"] == "tx.build" {
            op["outputs"][2]["pay"] = json!({"acct": 1, "branch": 0, "index": 0});
        }
        if op["op"] == "store.add_credit" && op["index"] == 2 {
            op["account"] = json!(1);
        }
    }
    let what = "QK-0272";
    let at = op_index(&script, "wallet.individual_split");
    let dir = scratch("qk0272");
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let (plain, plain_pe) = go_run(&mut o, &script, &dir.join("go-plain"));
    assert_eq!(plain.len(), rust.results.len(), "{what}: record count");

    let kind = |rs: &[Value], k: usize| rs[k]["err"]["kind"].as_str().unwrap_or("ok").to_owned();
    let go_kinds: Vec<String> = (at..at + 11).map(|k| kind(&plain, k)).collect();
    let rust_kinds: Vec<String> = (at..at + 11).map(|k| kind(&rust.results, k)).collect();
    eprintln!("{what}: the eleven operations, Go: {go_kinds:?}");
    eprintln!("{what}: the eleven operations, dcr-purse: {rust_kinds:?}");
    assert_eq!(
        go_kinds,
        [
            "ok",
            "ok",
            "NotExist",
            "ok",
            "NotExist",
            "InsufficientBalance",
            "ok",
            "ok",
            "NotExist",
            "ok",
            "ok"
        ],
        "{what}: Go"
    );
    assert_eq!(
        rust_kinds,
        [
            "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok", "ok"
        ],
        "{what}: dcr-purse"
    );
    // Both unsigned transactions and signed transactions are byte-identical.
    for k in [at, at + 1, at + 6, at + 7] {
        check_record(what, &plain[k], &rust.results[k]);
    }
    // The published transaction's last output is the change Go does not
    // hold and dcr-purse credits: 1 DCR less two outputs of 0.1 DCR and
    // the fee.
    let tx = plain[at + 3]["ok"]["published"][0][0]
        .as_str()
        .expect("the published transaction");
    assert_eq!(
        tx,
        rust.results[at + 3]["ok"]["published"][0][0]
            .as_str()
            .expect("the published transaction"),
        "{what}: same signed transaction published"
    );
    let (msg, _) =
        dcroxide_wire::MsgTx::from_bytes(&purse_testutil::unhex(tx)).expect("a transaction");
    assert_eq!(msg.tx_out.len(), 3, "{what}: two outputs and change");
    eprintln!(
        "{what}: the change Go drops and dcr-purse credits: {} atoms",
        msg.tx_out[2].value
    );
    assert!(msg.tx_out[2].value > 79_900_000);
    let diffs = export_differences(&plain_pe, &rust.export);
    print_differences(&format!("{what}: Go's export beside dcr-purse's"), &diffs);
    assert!(!diffs.is_empty(), "{what}: exports differ unstated");

    // Go given the change (and OQ4 (b) split) children right after each
    // unsigned split: every record, draw and export equals dcr-purse's.
    let mut stated = script.clone();
    {
        let ops = stated["ops"].as_array_mut().expect("ops");
        ops.insert(
            at + 1,
            json!({"op": "wallet.sync_last_returned_address", "account": 1, "branch": 1, "child": 0}),
        );
        ops.insert(
            at + 2,
            json!({"op": "wallet.sync_last_returned_address", "account": 2, "branch": 1, "child": 0}),
        );
        ops.insert(
            at + 9,
            json!({"op": "wallet.sync_last_returned_address", "account": 0, "branch": 1, "child": 1}),
        );
    }
    let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
    let go = without_records(&go_all, &[at + 1, at + 2, at + 9]);
    assert_eq!(go.len(), rust.results.len(), "{what}: stated record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(&format!("{what}, stated"), g, r);
    }
    check_wallet_draws(what, &script, &go, &rust.results);
    compare_exports(what, &go_pe, &rust.export);
    compare_exports_exact(what, &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0272 with the change going back to the source account, whose internal
/// branch has recorded nothing past the split address: in Go, only a split
/// output of a value other than 0 atoms makes up for the missing change
/// row, since `processTransactionRecord` skips an output of 0 atoms before
/// its used mark (`wallet/chainntfns.go:568`) and a split without outputs
/// has none; dcr-purse writes the change row when the unsigned split is
/// authored, so every one of the five cases credits its change.
///
/// Five accounts of 2 DCR each, with nothing issued on their internal
/// branches, each author an unsigned split to themselves, which the script
/// signs and publishes: with a count of 0, a count of −2 and two outputs of
/// 0 atoms Go has no row for child 1 and loses the whole change, while
/// dcr-purse has the row and credits the whole change; with an output of
/// 1,000,000 atoms and one of −1,000 both credit it. Then Go is given
/// child 1 via `wallet.sync_last_returned_address` right after each
/// unsigned split, in its input alone: every record and export equals
/// dcr-purse's.
#[test]
fn an_unsigned_split_to_its_source_credits_change_without_a_used_split_address() {
    use support::compare::{
        check_record, check_wallet_draws, compare_exports, compare_exports_exact,
    };
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let cases = [
        (0i64, 1_000_000i64, false),
        (-2, 1_000_000, false),
        (2, 0, false),
        (1, 1_000_000, true),
        (1, -1_000, true),
    ];
    let what = "QK-0272, change to the source account";
    let mut rest = Vec::new();
    for (k, (count, needed, _)) in cases.iter().enumerate() {
        let (acct, label) = (k + 1, format!("u{k}"));
        let signed = format!("s{k}");
        rest.extend([
            json!({"op": "wallet.individual_split", "count": count, "source_account": acct,
                   "minconf": 1, "needed": needed, "dont_sign_tx": true,
                   "rand": format!("{:02x}", 0xa0 + k).repeat(32), "label": label}),
            json!({"op": "wallet.sign_transaction", "tx": label, "label": signed}),
            json!({"op": "wallet.publish_transaction", "tx": signed}),
            json!({"op": "wallet.known_address", "addr": {"acct": acct, "branch": 1, "index": 1}}),
        ]);
    }
    let mut script = multisig_divergence_script(what, &rest);
    let ops = script["ops"].as_array_mut().expect("ops");
    // The accounts and their credits in place of account 0's.
    let build = ops
        .iter()
        .position(|o| o["op"] == "tx.build")
        .expect("tx.build");
    let mut funding = vec![json!({"op": "mgr.unlock", "pass": "private"})];
    for a in 1..=cases.len() {
        funding.push(json!({"op": "mgr.new_account", "name": format!("account {a}")}));
    }
    funding.push(json!({"op": "mgr.lock"}));
    for a in 1..=cases.len() {
        funding.push(
            json!({"op": "mgr.sync_account_to_addr_index", "account": a, "index": 1, "branch": 0}),
        );
    }
    funding.push(ops[build - 1].clone());
    let outputs: Vec<Value> = (1..=cases.len())
        .map(|a| json!({"value": 200_000_000, "pay": {"acct": a, "branch": 0, "index": 0}}))
        .collect();
    funding.push(json!({"op": "tx.build", "label": "fund",
                        "inputs": [{"prev": {"tx": "c7".repeat(32), "index": 0},
                                    "value": 1_000_010_000}],
                        "outputs": outputs}));
    funding.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for a in 1..=cases.len() {
        funding.push(
            json!({"op": "store.add_credit", "tx": "fund", "index": a - 1,
                            "account": a, "block": "b1"}),
        );
    }
    ops.splice(0..build + 5, funding);
    ops.push(json!({"op": "store.account_balances", "minconf": 0}));

    let at = op_index(&script, "wallet.individual_split");
    let dir = scratch("qk0272-source");
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let (plain, _) = go_run(&mut o, &script, &dir.join("go-plain"));
    assert_eq!(plain.len(), rust.results.len(), "{what}: record count");
    let go_balances = &plain[plain.len() - 1]["ok"];
    let rust_balances = &rust.results[rust.results.len() - 1]["ok"];
    eprintln!("{what}: balances, Go: {go_balances}");
    eprintln!("{what}: balances, dcr-purse: {rust_balances}");
    let balance_of = |bs: &Value, acct: usize| -> Option<i64> {
        bs.as_array()
            .expect("balances")
            .iter()
            .find(|b| b["account"] == acct)
            .map(|b| b["total"].as_i64().expect("total"))
    };
    for (k, (count, needed, go_credited)) in cases.into_iter().enumerate() {
        let case = format!("{what}: {count} outputs of {needed} atoms");
        let i = at + 4 * k;
        // Authoring and signing are identical on both sides.
        check_record(&case, &plain[i], &rust.results[i]);
        check_record(&case, &plain[i + 1], &rust.results[i + 1]);
        assert!(plain[i + 2].get("ok").is_some(), "{case}: Go publish");
        assert!(
            rust.results[i + 2].get("ok").is_some(),
            "{case}: dcr-purse publish"
        );
        let go_row = plain[i + 3]["err"]["kind"].as_str().unwrap_or("a row");
        let rust_row = rust.results[i + 3]["err"]["kind"]
            .as_str()
            .unwrap_or("a row");
        let tx = plain[i]["ok"]["tx"].as_str().expect("tx");
        let (msg, _) =
            dcroxide_wire::MsgTx::from_bytes(&purse_testutil::unhex(tx)).expect("a transaction");
        let change = msg.tx_out.last().expect("the change").value;
        eprintln!(
            "{case}: change child's row: Go {go_row}, dcr-purse {rust_row}; change {change} atoms"
        );
        assert!(change > 198_000_000, "{case}: {change}");
        assert_eq!(
            go_row,
            if go_credited { "a row" } else { "NotExist" },
            "{case}: Go"
        );
        assert_eq!(rust_row, "a row", "{case}: dcr-purse");
        let split_credit = if count > 0 && needed != 0 {
            count * needed
        } else {
            0
        };
        assert_eq!(
            balance_of(go_balances, k + 1),
            go_credited.then_some(change + split_credit),
            "{case}: Go balance"
        );
        assert_eq!(
            balance_of(rust_balances, k + 1),
            Some(change + split_credit),
            "{case}: dcr-purse balance"
        );
    }

    // State child 1 in Go's input right after each unsigned split: every
    // record, draw and export equals dcr-purse's.
    let mut stated = script.clone();
    let mut inserted = Vec::new();
    {
        let ops = stated["ops"].as_array_mut().expect("ops");
        for k in 0..cases.len() {
            let pos = at + 4 * k + 1 + k;
            ops.insert(
                pos,
                json!({"op": "wallet.sync_last_returned_address", "account": k + 1, "branch": 1,
                       "child": 1}),
            );
            inserted.push(pos);
        }
    }
    let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
    let go = without_records(&go_all, &inserted);
    assert_eq!(go.len(), rust.results.len(), "{what}: stated record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(&format!("{what}, stated"), g, r);
    }
    check_wallet_draws(what, &script, &go, &rust.results);
    compare_exports(what, &go_pe, &rust.export);
    compare_exports_exact(what, &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0272's condition on Go beside dcr-purse's fix: in Go, an unsigned
/// split's change is credited, once the transaction is signed and
/// published, only when its change child already has an address row by
/// then; dcr-purse writes the change row when the unsigned split is
/// authored, so every one of the seven cases holds the row before and
/// after the publish and credits the change.
///
/// Each case is a script of its own, with its change to account 1 unless
/// said otherwise, whose last unsigned split is signed and published. On
/// Go, three credit the change (a later address recorded before the
/// publish, wrapped to a recorded address, and wrapped to the split
/// address at gap limit 1) and four lose it (nothing recorded, only an
/// earlier address recorded, wrapped to an earlier unsigned split's
/// change, and past the rows of a used mark after the gap limit was
/// raised). On dcr-purse, all seven have the row and credit the change.
/// Giving Go `wallet.sync_last_returned_address` for the unsigned splits'
/// change children (in its input alone) makes every record and export
/// equal dcr-purse's.
#[test]
fn an_unsigned_split_credits_its_change_regardless_of_prior_rows() {
    use support::compare::{
        check_record, check_wallet_draws, compare_exports, compare_exports_exact,
    };
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let issue = |account: u32| json!({"op": "wallet.new_internal_address", "account": account, "policy": "error"});
    let sync = |account: u32, child: u32| {
        json!({"op": "wallet.sync_last_returned_address", "account": account, "branch": 1,
               "child": child})
    };
    // An unsigned split and OQ4 (b)'s statement of its split address's child.
    let unsigned = |label: &str, count: u32, change: u32, child: u32| {
        [
            json!({"op": "wallet.individual_split", "count": count, "source_account": 0,
                   "change_account": change, "minconf": 1, "needed": 1_000_000,
                   "dont_sign_tx": true, "rand": "97".repeat(32), "label": label}),
            sync(0, child),
        ]
    };
    struct Case {
        what: &'static str,
        gap_limit: u32,
        // Run before the split's signing: the last split's label is "u".
        ops: Vec<Value>,
        // The change account, its change child, whether Go credits it, and
        // the change-account child to sync in Go's input alone (after
        // `c.ops`) so Go matches dcr-purse.
        change: u32,
        child: u32,
        go_credited: bool,
        go_sync_child: Option<u32>,
    }
    let case =
        |what, gap_limit, ops: Vec<&[Value]>, change, child, go_credited, go_sync_child| Case {
            what,
            gap_limit,
            ops: ops.concat(),
            change,
            child,
            go_credited,
            go_sync_child,
        };
    let issued_six: Vec<Value> = vec![issue(1); 6];
    let cases = [
        case(
            "nothing recorded",
            6,
            vec![&unsigned("u", 1, 1, 0)],
            1,
            0,
            false,
            Some(0),
        ),
        case(
            "an earlier address recorded",
            6,
            vec![&[issue(1), sync(1, 0)], &unsigned("u", 1, 1, 0)],
            1,
            1,
            false,
            Some(1),
        ),
        case(
            "a later address recorded before the publish",
            6,
            vec![&unsigned("u", 1, 1, 0), &[issue(1), sync(1, 1)]],
            1,
            0,
            true,
            None,
        ),
        case(
            "wrapped to a recorded address",
            6,
            vec![&issued_six, &[sync(1, 5)], &unsigned("u", 1, 1, 0)],
            1,
            0,
            true,
            None,
        ),
        case(
            "wrapped to an unsigned split's change",
            2,
            vec![
                &unsigned("a", 1, 1, 0),
                &unsigned("b", 1, 1, 1),
                &unsigned("u", 1, 1, 1),
            ],
            1,
            0,
            false,
            Some(1),
        ),
        case(
            "wrapped to the split address, gap limit 1",
            1,
            vec![&unsigned("u", 0, 0, 0)],
            0,
            0,
            true,
            None,
        ),
        // A signed split's change uses account 1's child 0 at a gap limit of
        // 2, which writes its rows through child 2.
        case(
            "past the rows of a used mark, the gap limit raised",
            2,
            vec![
                &[
                    json!({"op": "wallet.individual_split", "count": 1, "source_account": 0,
                           "change_account": 1, "minconf": 1, "needed": 1_000_000,
                           "rand": "96".repeat(32)}),
                    json!({"op": "wallet.close"}),
                    json!({"op": "wallet.open", "gap_limit": 6, "backend": "recording",
                           "relay_fee": 10000}),
                    json!({"op": "wallet.unlock", "pass": "private"}),
                ],
                &unsigned("a", 1, 1, 1),
                &unsigned("b", 1, 1, 2),
                &unsigned("u", 1, 1, 3),
            ],
            1,
            3,
            false,
            Some(3),
        ),
    ];
    for c in cases {
        let what = format!("QK-0272, {}", c.what);
        let mut rest = c.ops.clone();
        let row = json!({"op": "wallet.known_address",
                         "addr": {"acct": c.change, "branch": 1, "index": c.child}});
        let sign_at_rest = rest.len();
        rest.extend([
            json!({"op": "wallet.sign_transaction", "tx": "u", "label": "s"}),
            row.clone(),
            json!({"op": "wallet.close"}),
            json!({"op": "store.account_balances", "minconf": 0}),
            json!({"op": "wallet.open", "gap_limit": c.gap_limit, "backend": "recording",
                   "relay_fee": 10000}),
            json!({"op": "wallet.address_at_idx", "account": c.change, "branch": 1,
                   "child": c.child}),
            json!({"op": "wallet.publish_transaction", "tx": "s"}),
            row,
        ]);
        let mut script = multisig_divergence_script(&what, &rest);
        let ops = script["ops"].as_array_mut().expect("ops");
        for (k, op) in [
            json!({"op": "mgr.unlock", "pass": "private"}),
            json!({"op": "mgr.new_account", "name": "second"}),
            json!({"op": "mgr.lock"}),
        ]
        .into_iter()
        .enumerate()
        {
            ops.insert(k, op);
        }
        let open = ops
            .iter_mut()
            .find(|o| o["op"] == "wallet.open")
            .expect("wallet.open");
        open["gap_limit"] = json!(c.gap_limit);
        ops.push(json!({"op": "store.account_balances", "minconf": 0}));

        let dir = scratch("qk0272-cases");
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
        let (plain, plain_pe) = go_run(&mut o, &script, &dir.join("go-plain"));
        assert_eq!(plain.len(), rust.results.len(), "{what}: record count");

        // The last ten records: sign, the row, close, balances, open, the
        // change address, publish, the row, close, balances.
        let go_end = &plain[plain.len() - 10..];
        let rust_end = &rust.results[rust.results.len() - 10..];
        let has_row = |v: &Value| match v["err"]["kind"].as_str() {
            None => true,
            Some("NotExist") => false,
            Some(k) => panic!("{what}: {k}: {v}"),
        };
        let total = |v: &Value| -> i64 {
            v["ok"]
                .as_array()
                .expect("balances")
                .iter()
                .find(|b| b["account"] == c.change)
                .map_or(0, |b| b["total"].as_i64().expect("total"))
        };
        assert!(
            go_end[6].get("ok").is_some() && rust_end[6].get("ok").is_some(),
            "{what}: published: Go {}, dcr-purse {}",
            go_end[6],
            rust_end[6]
        );
        let tx = go_end[6]["ok"]["published"][0][0]
            .as_str()
            .expect("the published transaction");
        assert_eq!(
            tx,
            rust_end[6]["ok"]["published"][0][0]
                .as_str()
                .expect("the published transaction"),
            "{what}: same signed transaction published"
        );
        let (msg, _) =
            dcroxide_wire::MsgTx::from_bytes(&purse_testutil::unhex(tx)).expect("a transaction");
        let change = msg.tx_out.last().expect("the change");
        // The change pays the named child: its hash160 stands behind the
        // P2PKH script's three-byte prefix.
        let addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
            &change.pk_script[3..23],
            &ChainParams::by_name("simnet").expect("simnet"),
        )
        .expect("p2pkh")
        .encode();
        assert!(
            go_end[5].to_string().contains(addr.as_str()),
            "{what}: the change pays {addr}, not the child {}",
            go_end[5]
        );
        let spent: i64 = if c.change == 0 {
            msg.tx_in
                .iter()
                .map(|i| {
                    [300_000_000, 200_000_000, 100_000_000]
                        [usize::try_from(i.previous_out_point.index).expect("index")]
                })
                .sum()
        } else {
            0
        };
        let go_moved = total(&go_end[9]) - total(&go_end[3]);
        let rust_moved = total(&rust_end[9]) - total(&rust_end[3]);
        eprintln!(
            "{what}: account {}'s internal child {}: row before/after Go ({}, {}), dcr-purse ({}, {}); \
             change {} atoms, balance moved Go {go_moved}, dcr-purse {rust_moved}",
            c.change,
            c.child,
            has_row(&go_end[1]),
            has_row(&go_end[7]),
            has_row(&rust_end[1]),
            has_row(&rust_end[7]),
            change.value,
        );
        assert_eq!(has_row(&go_end[1]), c.go_credited, "{what}: Go row before");
        assert_eq!(has_row(&go_end[7]), c.go_credited, "{what}: Go row after");
        assert!(has_row(&rust_end[1]), "{what}: dcr-purse row before");
        assert!(has_row(&rust_end[7]), "{what}: dcr-purse row after");
        assert!(change.value > 90_000_000, "{what}: {}", change.value);
        let go_credit = if c.go_credited { change.value } else { 0 };
        assert_eq!(go_moved, go_credit - spent, "{what}: Go credit");
        assert_eq!(rust_moved, change.value - spent, "{what}: dcr-purse credit");

        if let Some(sync_child) = c.go_sync_child {
            let mut stated = script.clone();
            let sign_pos = stated["ops"].as_array().expect("ops").len() - 10;
            assert!(sign_pos >= sign_at_rest);
            stated["ops"]
                .as_array_mut()
                .expect("ops")
                .insert(sign_pos, sync(c.change, sync_child));
            let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
            let go = without_records(&go_all, &[sign_pos]);
            assert_eq!(go.len(), rust.results.len(), "{what}: stated record count");
            for (g, r) in go.iter().zip(&rust.results) {
                check_record(&format!("{what}, stated"), g, r);
            }
            check_wallet_draws(&what, &script, &go, &rust.results);
            compare_exports(&what, &go_pe, &rust.export);
            compare_exports_exact(&what, &go_pe, &rust.export);
        } else {
            for (g, r) in plain.iter().zip(&rust.results) {
                check_record(&what, g, r);
            }
            check_wallet_draws(&what, &script, &plain, &rust.results);
            compare_exports(&what, &plain_pe, &rust.export);
            compare_exports_exact(&what, &plain_pe, &rust.export);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The split output totals for which dcrwallet's authoring loop never ends
/// (QK-0744, QK-0753), run through the wallet's own input source. The
/// condition is on the total, the `int64` sum of the outputs, which wraps,
/// and not on the per-ticket amount: with one output at 10,000 atoms per
/// kB, whose transaction without inputs has a fee of 870 atoms, a total of
/// more than `math.MaxInt64 - 870` and one of exactly `math.MinInt64`,
/// whatever outputs sum to them.
///
/// Go's `wallet.individual_split` does not answer within [`ENDLESS_SPLIT`]
/// and is killed, having written the checkpoint taken just before it;
/// dcr-purse's split is refused for an insufficient balance, under
/// `individualSplit`, and publishes nothing. One atom further, at
/// `math.MaxInt64 - 870` and `math.MinInt64 + 1`, both answer alike
/// ([`differential`]).
#[test]
fn split_totals_that_never_end_in_go_are_refused() {
    /// How long Go is given. The checkpoint before the split shows that it
    /// was reached in that time.
    const ENDLESS_SPLIT: std::time::Duration = std::time::Duration::from_secs(10);
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let split = |count: i64, needed: i64| {
        json!({"op": "wallet.individual_split", "count": count, "source_account": 0,
               "minconf": 1, "needed": needed, "dont_sign_tx": true, "rand": "99".repeat(32)})
    };
    let state = |child: u32| {
        json!({"op": "wallet.sync_last_returned_address", "account": 0, "branch": 1,
               "child": child})
    };
    let what = "split totals near the ends";
    let script = multisig_divergence_script(
        what,
        &[
            split(1, i64::MAX - 870),
            state(0),
            split(1, i64::MIN + 1),
            state(1),
        ],
    );
    let go = differential(&mut o, what, &script);
    let at = op_index(&script, "wallet.individual_split");
    eprintln!("{what}: {} and {}", go[at]["err"], go[at + 2]["err"]);
    assert_eq!(go[at]["err"]["kind"], "InsufficientBalance", "{what}");
    assert_eq!(go[at + 2]["err"]["kind"], "Policy", "{what}: the high fee");
    drop(o);

    let cases: [(i64, i64, i64); 5] = [
        (1, i64::MAX, i64::MAX),
        (1, i64::MAX - 869, i64::MAX - 869),
        (3, -3_074_457_345_618_258_603, i64::MAX),
        (1, i64::MIN, i64::MIN),
        (2, 1 << 62, i64::MIN),
    ];
    std::thread::scope(|scope| {
        for (count, needed, total) in cases {
            scope.spawn(move || {
                let what = format!("a split of {count} outputs of {needed} atoms");
                let sum = (0..count).fold(0i64, |s, _| s.wrapping_add(needed));
                assert_eq!(sum, total, "{what}: the output total");
                let script = multisig_divergence_script(
                    &what,
                    &[
                        json!({"op": "rt.checkpoint", "name": "before"}),
                        split(count, needed),
                        json!({"op": "wallet.backend_published"}),
                    ],
                );
                let at = op_index(&script, "wallet.individual_split");
                let dir = scratch("endless-split");
                let rust = runner::run(&script, &dir.join("rust"))
                    .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
                let err = &rust.results[at]["err"];
                assert_eq!(
                    err["text"],
                    "individualSplit: insufficient balance:: txauthor.NewUnsignedTransaction",
                    "{what}"
                );
                assert_eq!(rust.results[at + 1]["ok"], json!([]), "{what}: published");
                let go_dir = dir.join("go");
                let mut o = oracle_or_skip("oprunner").expect("the oracle was built");
                let answer = o.call_within(
                    "run",
                    json!({"script": script, "dir": go_dir.to_str().expect("utf-8 path")}),
                    ENDLESS_SPLIT,
                );
                assert!(
                    answer.is_none(),
                    "{what}: Go answered a split it loops on forever (QK-0744 or QK-0753 \
                     fixed?): {answer:?}"
                );
                assert!(
                    go_dir.join("before.pe").exists(),
                    "{what}: Go did not reach the split within {ENDLESS_SPLIT:?}"
                );
                eprintln!("{what}: total {total}: no answer from Go; dcr-purse: {err}");
                let _ = std::fs::remove_dir_all(&dir);
            });
        }
    });
}

/// The setup and funding of the multisig and split divergence tests: a
/// simnet wallet whose account 0 holds three mined outputs (3, 2 and 1 DCR)
/// at external children 0 to 2, its internal branch without a row, then a
/// session with the recording backend at a relay fee of 10,000 atoms per
/// kB, unlocked; `rest` follows, and the session is closed.
fn multisig_divergence_script(name: &str, rest: &[Value]) -> Value {
    let mut ops = vec![
        json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0}),
        json!({"op": "store.extend_main_chain", "label": "b1"}),
        json!({"op": "tx.build", "label": "fund",
               "inputs": [{"prev": {"tx": "c6".repeat(32), "index": 0}, "value": 700_000_000}],
               "outputs": [{"value": 300_000_000, "pay": {"acct": 0, "branch": 0, "index": 0}},
                           {"value": 200_000_000, "pay": {"acct": 0, "branch": 0, "index": 1}},
                           {"value": 100_000_000, "pay": {"acct": 0, "branch": 0, "index": 2}}]}),
        json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}),
        json!({"op": "store.add_credit", "tx": "fund", "index": 0, "account": 0, "block": "b1"}),
        json!({"op": "store.add_credit", "tx": "fund", "index": 1, "account": 0, "block": "b1"}),
        json!({"op": "store.add_credit", "tx": "fund", "index": 2, "account": 0, "block": "b1"}),
        json!({"op": "store.extend_main_chain", "label": "bt"}),
        json!({"op": "store.update_processed_txs_block_marker", "block": "bt"}),
        json!({"op": "wallet.open", "gap_limit": 6, "backend": "recording", "relay_fee": 10000}),
        json!({"op": "wallet.unlock", "pass": "private"}),
    ];
    ops.extend(rest.iter().cloned());
    ops.push(json!({"op": "wallet.close"}));
    json!({"format": "purse-opscript 1", "name": name,
           "setup": {"network": "simnet", "seed": "89".repeat(32), "pubpass": "public",
                     "privpass": "private", "rand": "89".repeat(32), "clock": 1_796_400_000},
           "ops": ops})
}

/// The index of the first operation of `script` named `op`.
fn op_index(script: &Value, op: &str) -> usize {
    script["ops"]
        .as_array()
        .expect("ops")
        .iter()
        .position(|o| o["op"] == op)
        .unwrap_or_else(|| panic!("no {op} in the script"))
}

/// Go's records without those at `skip` (operations inserted into Go's
/// input only), the others renumbered as the script without them numbers
/// them.
fn without_records(go: &[Value], skip: &[usize]) -> Vec<Value> {
    go.iter()
        .enumerate()
        .filter(|(k, _)| !skip.contains(k))
        .enumerate()
        .map(|(i, (_, r))| {
            let mut r = r.clone();
            r["i"] = json!(i);
            r
        })
        .collect()
}

/// The covered sections in which two exports differ, each with the lines
/// only Go's export holds and the lines only dcr-purse's holds (masked
/// observable profile), for a test to print and check.
fn export_differences(go_pe: &str, rust_pe: &str) -> Vec<(String, Vec<String>, Vec<String>)> {
    use purse_export_check::Profile;
    use support::compare::covered_lines;
    let g = covered_lines(go_pe, Profile::MASKED.observable());
    let r = covered_lines(rust_pe, Profile::MASKED.observable());
    g.into_iter()
        .zip(r)
        .filter(|((_, gl), (_, rl))| gl != rl)
        .map(|((name, gl), (_, rl))| {
            let only_go = gl.iter().filter(|l| !rl.contains(l)).cloned().collect();
            let only_rust = rl.iter().filter(|l| !gl.contains(l)).cloned().collect();
            (name, only_go, only_rust)
        })
        .collect()
}

/// Prints [`export_differences`] side by side.
fn print_differences(what: &str, diffs: &[(String, Vec<String>, Vec<String>)]) {
    for (name, g, r) in diffs {
        eprintln!("{what}: [{name}]");
        for l in g {
            eprintln!("  Go only:        {l}");
        }
        for l in r {
            eprintln!("  dcr-purse only: {l}");
        }
    }
}

/// OQ5 (b) (decided 2026-11-29; QK-0264 quirk 28, QK-0797; PARITY.md,
/// `purse-wallet`, multisig and consolidation, item (1)): a multisig send
/// records its transaction and credits before the publish, where Go
/// records only the multisig output's row.
///
/// Go's run of the script as written is shown beside dcr-purse's: every
/// record but the selection after the send is equal (the multisig send's
/// transaction, the P2SH address and script, the publish and the filter
/// load, the bytes drawn); in Go the send's inputs are still unspent, so
/// the selection after it takes them again (QK-0797), and Go's export
/// holds no transaction record, no unmined credit or input and no used
/// mark where dcr-purse's does, each difference printed. Then Go runs the
/// script with a `wallet.add_transaction` of the sent transaction right
/// after the send (the transaction coming back from the network, Go's
/// `processTransactionRecord`): every record, the bytes drawn, the
/// checkpoint and the final export, masked and unmasked, are then
/// dcr-purse's, so what dcr-purse records at the send is what Go records
/// once the network returns the transaction.
#[test]
fn multisig_sends_record_where_go_does_not() {
    use support::compare::{
        check_record, check_wallet_draws, compare_checkpoints, compare_exports,
        compare_exports_exact, go_checkpoints,
    };
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let g2 = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    let script = multisig_divergence_script(
        "OQ5 (b): a multisig send recorded",
        &[
            json!({"op": "wallet.create_multisig_tx", "account": 0, "amount": 100_000_000,
                   "pubkeys": [{"acct": 0, "branch": 0, "index": 3}, g2], "nrequired": 1,
                   "minconf": 1, "rand": "8a".repeat(32), "label": "ms1"}),
            json!({"op": "wallet.select_inputs", "target": 600_000_000, "account": 0,
                   "minconf": 1, "rand": "8b".repeat(32)}),
            json!({"op": "wallet.branch_next_indexes", "account": 0}),
            json!({"op": "rt.checkpoint", "name": "sent"}),
        ],
    );
    let what = "OQ5 (b)";
    let send = op_index(&script, "wallet.create_multisig_tx");
    let select = op_index(&script, "wallet.select_inputs");
    let dir = scratch("oq5b");
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let hash = rust.results[send]["ok"]["hash"]
        .as_str()
        .unwrap_or_else(|| panic!("{what}: the send failed: {}", rust.results[send]))
        .to_owned();

    // Go as written: its unrecorded state beside dcr-purse's.
    let (plain, plain_pe) = go_run(&mut o, &script, &dir.join("go-plain"));
    assert_eq!(plain.len(), rust.results.len(), "{what}: record count");
    for (k, (g, r)) in plain.iter().zip(&rust.results).enumerate() {
        if k != select {
            check_record(what, g, r);
        }
    }
    for (k, (g, r)) in plain.iter().zip(&rust.results).enumerate() {
        if k != select {
            assert_eq!(g["drawn"], r["drawn"], "{what}: op {k}: bytes drawn");
        }
    }
    let (gsel, rsel) = (
        &plain[select]["ok"]["selection~r"],
        &rust.results[select]["ok"]["selection~r"],
    );
    eprintln!("{what}: the selection after the send, Go: {gsel}");
    eprintln!("{what}: the selection after the send, dcr-purse: {rsel}");
    let inputs = |v: &Value| v["inputs"].as_array().map_or(0, Vec::len);
    assert!(
        inputs(gsel) > inputs(rsel),
        "{what}: Go selects the send's inputs again (QK-0797)"
    );
    let diffs = export_differences(&plain_pe, &rust.export);
    print_differences(
        &format!("{what}: Go's export as written beside dcr-purse's"),
        &diffs,
    );
    let names: BTreeSet<&str> = diffs.iter().map(|(n, _, _)| n.as_str()).collect();
    for n in ["txs", "ucredits", "uinputs"] {
        assert!(names.contains(n), "{what}: [{n}] differs: {names:?}");
    }
    for n in &names {
        assert!(
            [
                "txs",
                "ucredits",
                "uinputs",
                "addresses",
                "accounts",
                "derived"
            ]
            .contains(n),
            "{what}: [{n}] differs beyond what the record writes"
        );
    }
    let txs = diffs.iter().find(|(n, _, _)| n == "txs").expect("[txs]");
    assert!(
        txs.1.iter().all(|l| !l.contains(&hash)) && txs.2.iter().any(|l| l.contains(&hash)),
        "{what}: the send's record is dcr-purse's alone"
    );

    // Go with the transaction coming back right after the send.
    let mut stated = script.clone();
    stated["ops"].as_array_mut().expect("ops").insert(
        send + 1,
        json!({"op": "wallet.add_transaction", "tx": "ms1"}),
    );
    let (go_all, go_pe) = go_run(&mut o, &stated, &dir.join("go"));
    assert!(
        go_all[send + 1].get("ok").is_some(),
        "{what}: Go's add_transaction: {}",
        go_all[send + 1]
    );
    let go = without_records(&go_all, &[send + 1]);
    assert_eq!(go.len(), rust.results.len(), "{what}: stated record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(&format!("{what}, stated"), g, r);
    }
    check_wallet_draws(what, &script, &go, &rust.results);
    let go_cps = go_checkpoints(&go_all, &dir.join("go"));
    compare_checkpoints(what, &go_cps, &rust.checkpoints);
    compare_exports(what, &go_pe, &rust.export);
    for ((name, g), (_, r)) in go_cps.iter().zip(&rust.checkpoints) {
        compare_exports_exact(&format!("{what}: checkpoint {name}"), g, r);
    }
    compare_exports_exact(what, &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// OQ7 (c) (decided 2026-11-29; QK-0793; PARITY.md, `purse-wallet`,
/// multisig and consolidation, item (2)), confirmed against Go: a multisig
/// send whose filter load fails after the publish, on an internal branch
/// with no row and with a multisig script the wallet does not hold.
///
/// Go rolls the write transaction back: its export after the call is its
/// export before it (the checkpoint `before`), so the change child's row
/// and the imported script are gone while the network has the
/// transaction; dcr-purse commits them, with the transaction and its
/// credits, and returns the same error. Every record is equal but the two
/// probes after the call (`wallet.known_address` of the P2SH address and
/// of the change child), which Go answers `NotExist` and dcr-purse
/// answers with the rows; both are printed with the export differences.
/// Then Go's store is given, after the session, through Go's own store and
/// address manager calls, what dcr-purse's call committed (the script, the
/// transaction and its two credits, the change rows the used mark adds and
/// the two used marks): Go's export is then dcr-purse's, compared masked
/// (the script's seal is drawn at another place in Go's stream there).
#[test]
fn a_failure_after_the_multisig_publish_commits_where_go_rolls_back() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let g2 = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    let g3 = "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
    // Go's MultiSigScriptV0(1, g2, g3): OP_1 <g2> <g3> OP_2 OP_CHECKMULTISIG.
    let ms_script = format!("5121{g2}21{g3}52ae");
    rolled_back_after_the_publish(
        &mut o,
        "OQ7 (c)",
        "OQ7 (c): a failure after the multisig publish",
        Some(
            json!({"op": "wallet.backend_fail_filter_load", "kind": "Protocol",
                    "text": "refused"}),
        ),
        json!({"op": "wallet.create_multisig_tx", "account": 0, "amount": 100_000_000,
               "pubkeys": [g2, g3], "nrequired": 1, "minconf": 1,
               "rand": "8c".repeat(32), "label": "msf"}),
        &ms_script,
        "wallet.CreateMultisigTx: protocol violation: refused",
    );
}

/// QK-0795 (PARITY.md, `purse-wallet`, multisig and consolidation, item
/// (3); ADR-0012 Rule 2, the success kept, decided 2026-12-02): a
/// consolidation count past Go's allocation limit. Go preallocates the
/// count twice
/// (`wallet/createtx.go:850`, `:852`, `make([]int, 0, maxNumIns)` first),
/// after the change address is taken; on a 64-bit host the runtime refuses
/// a capacity whose size exceeds 2^48 bytes, so every count above 2^45
/// panics (`makeslice: cap out of range`) and the write transaction rolls
/// back. dcr-purse bounds the preallocation by the eligible outputs,
/// spends every one and publishes. Each count runs on the wallet of
/// [`multisig_divergence_script`] (three eligible outputs) on both sides:
/// Go's panic is printed beside dcr-purse's result; every other record is
/// equal but the published list after the call (none in Go, dcr-purse's
/// three-input consolidation); the change cursor reads the same on both
/// sides (Go's taken child stays consumed in memory, QK-0796); Go's export
/// is its export without the call, and the sections in which dcr-purse's
/// differs are printed. Counts from the host's free memory up to 2^45,
/// which end Go's process with a fatal out-of-memory error or succeed as
/// dcr-purse does depending on the host, are not run. The script
/// differential cannot hold these counts (`check_record` requires an error
/// where Go panics) and no script sends one.
#[test]
fn a_consolidation_count_past_gos_allocation_limit_publishes_where_go_panics() {
    use support::compare::check_record;
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    for count in [i64::MAX, (1i64 << 45) + 1] {
        let what = format!("QK-0795, count {count}");
        let tail = [
            json!({"op": "wallet.branch_next_indexes", "account": 0}),
            json!({"op": "wallet.backend_published"}),
        ];
        let mut rest = vec![json!({"op": "wallet.consolidate", "inputs": count, "account": 0})];
        rest.extend(tail.iter().cloned());
        let script = multisig_divergence_script(&what, &rest);
        let call = op_index(&script, "wallet.consolidate");
        let dir = scratch("qk0795-count");
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
        let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
        assert_eq!(go.len(), rust.results.len(), "{what}: record count");
        eprintln!("{what}: Go:        {}", go[call]);
        eprintln!("{what}: dcr-purse: {}", rust.results[call]);
        assert_eq!(go[call]["err"]["kind"], "Panic", "{what}: {}", go[call]);
        assert!(
            go[call]["err"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("makeslice: cap out of range")),
            "{what}: {}",
            go[call]
        );
        let ok = &rust.results[call]["ok"];
        let published = ok["published"][0][0]
            .as_str()
            .unwrap_or_else(|| panic!("{what}: dcr-purse published nothing: {ok}"));
        // Version 1, then the input count: all three eligible outputs.
        assert_eq!(&published[..10], "0100000003", "{what}: {published}");
        let published_list = op_index(&script, "wallet.backend_published");
        for (k, (g, r)) in go.iter().zip(&rust.results).enumerate() {
            if k == call {
                continue;
            }
            if k == published_list {
                eprintln!("{what}: published, Go: {}", g["ok"]);
                assert_eq!(g["ok"], json!([]), "{what}: Go published nothing");
                assert_eq!(r["ok"][0][0].as_str(), Some(published), "{what}");
                continue;
            }
            check_record(&what, g, r);
        }
        let diffs = export_differences(&go_pe, &rust.export);
        print_differences(&format!("{what}: Go's export beside dcr-purse's"), &diffs);
        assert!(
            !diffs.is_empty(),
            "{what}: dcr-purse's consolidation recorded"
        );
        let mut without = script.clone();
        without["ops"].as_array_mut().expect("ops").remove(call);
        let (_, go_without_pe) = go_run(&mut o, &without, &dir.join("go-without"));
        let rolled_back = export_differences(&go_without_pe, &go_pe);
        assert!(
            rolled_back.is_empty(),
            "{what}: Go's call left {rolled_back:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// QK-0807 with OQ7 (c) (PARITY.md, `purse-wallet`, multisig and
/// consolidation, item (2)), confirmed against Go with no failure
/// injected: a multisig send to a script `AddMultisigOut` refuses, a
/// threshold of 0 (`OP_0 <g2> <g3> OP_2 OP_CHECKMULTISIG`, which
/// `MultiSigScriptV0` builds) and a 1-of-17 script (17 keys, a count no
/// small integer pushes), each on the wallet of
/// [`multisig_divergence_script`] (an internal branch with no row, a script
/// the wallet does not hold). Both sides build, sign and publish the
/// transaction and load the P2SH address's filter; `insertMultisigOutIntoTxMgr`
/// then fails, `invalid m-of-n multisig script` (`wallet/udb/txmined.go:
/// 1805-1808`). Go rolls back (its export after the call is its export
/// before it, the change child's row and the imported script gone) while
/// the network holds a P2SH output; dcr-purse returns the same error and
/// keeps the change row, the script, the transaction and its credits,
/// with no multisig output row on either side. Then Go's store is given
/// what dcr-purse committed and its export is dcr-purse's (masked), as in
/// [`a_failure_after_the_multisig_publish_commits_where_go_rolls_back`].
#[test]
fn an_unrecordable_multisig_script_commits_where_go_rolls_back() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let g2 = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    let g3 = "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
    let err = "wallet.CreateMultisigTx: I/O error: invalid m-of-n multisig script";
    // Go's MultiSigScriptV0(0, g2, g3).
    let zero = format!("0021{g2}21{g3}52ae");
    rolled_back_after_the_publish(
        &mut o,
        "QK-0807, threshold 0",
        "QK-0807: a multisig send needing no signature",
        None,
        json!({"op": "wallet.create_multisig_tx", "account": 0, "amount": 100_000_000,
               "pubkeys": [g2, g3], "nrequired": 0, "minconf": 1,
               "rand": "8e".repeat(32), "label": "msf"}),
        &zero,
        err,
    );
    // Go's MultiSigScriptV0(1, k·G for k = 1 to 17): the count 17 is the
    // one-byte push 0x11, not a small integer.
    let keys: Vec<String> = (1..=17u32).map(nth_generator_multiple).collect();
    let seventeen = format!(
        "51{}0111ae",
        keys.iter().map(|k| format!("21{k}")).collect::<String>()
    );
    rolled_back_after_the_publish(
        &mut o,
        "QK-0807, 17 keys",
        "QK-0807: a multisig send to 17 keys",
        None,
        json!({"op": "wallet.create_multisig_tx", "account": 0, "amount": 100_000_000,
               "pubkeys": keys, "nrequired": 1, "minconf": 1,
               "rand": "8f".repeat(32), "label": "msf"}),
        &seventeen,
        err,
    );
}

/// The compressed public key of `k`·G on secp256k1, for 1 <= k <= 17
/// (the keys of the 17-key script above; hex, as Go's runner takes them).
fn nth_generator_multiple(k: u32) -> String {
    const KEYS: [&str; 17] = [
        "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5",
        "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9",
        "02e493dbf1c10d80f3581e4904930b1404cc6c13900ee0758474fa94abe8c4cd13",
        "022f8bde4d1a07209355b4a7250a5c5128e88b84bddc619ab7cba8d569b240efe4",
        "03fff97bd5755eeea420453a14355235d382f6472f8568a18b2f057a1460297556",
        "025cbdf0646e5db4eaa398f365f2ea7a0e3d419b7e0330e39ce92bddedcac4f9bc",
        "022f01e5e15cca351daff3843fb70f3c2f0a1bdd05e5af888a67784ef3e10a2a01",
        "03acd484e2f0c7f65309ad178a9f559abde09796974c57e714c35f110dfc27ccbe",
        "03a0434d9e47f3c86235477c7b1ae6ae5d3442d49b1943c2b752a68e2a47e247c7",
        "03774ae7f858a9411e5ef4246b70c65aac5649980be5c17891bbec17895da008cb",
        "03d01115d548e7561b15c38f004d734633687cf4419620095bc5b0f47070afe85a",
        "03f28773c2d975288bc7d1d205c3748651b075fbc6610e58cddeeddf8f19405aa8",
        "03499fdf9e895e719cfd64e67f07d38e3226aa7b63678949e6e49b241a60e823e4",
        "02d7924d4f7d43ea965a465ae3095ff41131e5946f3c85f79e44adbcf8e27e080e",
        "03e60fce93b59e9ec53011aabc21c23e97b2a31369b87a5ae9c44ee89e2a6dec0a",
        "03defdea4cdb677750a420fee807eacf21eb9898ae79b9768766e4faa04a2d4a34",
    ];
    KEYS[usize::try_from(k - 1).expect("index")].to_owned()
}

/// The body of the two tests above: on the wallet of
/// [`multisig_divergence_script`], `fail` (a scripted failure, or none)
/// and then the multisig send `send` (labelled `msf`, paying `ms_script`'s
/// P2SH address with change), which publishes and then fails with `err`
/// on both sides. Checks Go's rollback (its export before and after the
/// call equal, the P2SH and change rows `NotExist`), dcr-purse's commit
/// (both rows held), every other record and the bytes drawn equal, prints
/// the export differences, then gives Go's store what dcr-purse committed
/// and compares the exports masked.
fn rolled_back_after_the_publish(
    o: &mut purse_testutil::Oracle,
    what: &str,
    name: &str,
    fail: Option<Value>,
    send: Value,
    ms_script: &str,
    err: &str,
) {
    use support::compare::{check_record, check_wallet_draws, compare_exports, go_checkpoints};
    let mut rest = vec![
        json!({"op": "rt.checkpoint", "name": "before"}),
        json!({"op": "wallet.branch_next_indexes", "account": 0}),
    ];
    rest.extend(fail);
    rest.extend([
        send,
        json!({"op": "wallet.branch_next_indexes", "account": 0}),
        json!({"op": "wallet.known_address", "addr": {"p2sh": ms_script}}),
        json!({"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 0}}),
        json!({"op": "wallet.backend_published"}),
        json!({"op": "wallet.backend_filter_loads"}),
    ]);
    let script = multisig_divergence_script(name, &rest);
    let send = op_index(&script, "wallet.create_multisig_tx");
    let probes = [send + 2, send + 3];
    let dir = scratch("oq7c");
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let (go, go_pe) = go_run(o, &script, &dir.join("go"));
    assert_eq!(go.len(), rust.results.len(), "{what}: record count");
    assert_eq!(
        rust.results[send]["err"]["text"], err,
        "{what}: dcr-purse returns Go's error"
    );
    for (k, (g, r)) in go.iter().zip(&rust.results).enumerate() {
        if probes.contains(&k) {
            eprintln!("{what}: op {k}, Go: {g}");
            eprintln!("{what}: op {k}, dcr-purse: {r}");
            assert_eq!(
                g["err"]["kind"], "NotExist",
                "{what}: op {k}: Go rolled the row back"
            );
            assert!(
                r.get("ok").is_some(),
                "{what}: op {k}: dcr-purse committed the row"
            );
        } else {
            check_record(what, g, r);
        }
    }
    // The publish happened on both sides: its output 0 pays the script's
    // P2SH address.
    let published = &go[send + 4]["ok"];
    eprintln!("{what}: published (Go's record): {published}");
    assert_eq!(
        published.as_array().map(Vec::len),
        Some(1),
        "{what}: one publish"
    );
    check_wallet_draws(what, &script, &go, &rust.results);
    let go_cps = go_checkpoints(&go, &dir.join("go"));
    let before = &go_cps
        .iter()
        .find(|(n, _)| n == "before")
        .expect("before")
        .1;
    // Go's rollback leaves the store as it was before the call.
    let rolled_back = export_differences(before, &go_pe);
    print_differences(&format!("{what}: Go before and after"), &rolled_back);
    assert!(rolled_back.is_empty(), "{what}: Go's store changed");
    let diffs = export_differences(&go_pe, &rust.export);
    print_differences(&format!("{what}: Go's export beside dcr-purse's"), &diffs);
    assert!(!diffs.is_empty(), "{what}: dcr-purse committed nothing");

    // What dcr-purse committed, given to Go's store after the session.
    let mut stated = script.clone();
    let ops = stated["ops"].as_array_mut().expect("ops");
    let appended = [
        json!({"op": "mgr.import_script", "script": ms_script}),
        json!({"op": "store.insert_mem_pool_tx", "tx": "msf"}),
        json!({"op": "store.add_credit", "tx": "msf", "index": 0, "account": 2_147_483_647}),
        json!({"op": "store.add_credit", "tx": "msf", "index": 1, "account": 0, "change": true}),
        json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 6, "branch": 1}),
        json!({"op": "mgr.mark_used", "addr": {"p2sh": ms_script}}),
        json!({"op": "mgr.mark_used", "addr": {"acct": 0, "branch": 1, "index": 0}}),
    ];
    ops.extend(appended.iter().cloned());
    let (go_all, go_stated_pe) = go_run(o, &stated, &dir.join("go-stated"));
    for r in &go_all[go.len()..] {
        assert!(r.get("err").is_none(), "{what}: Go's statement: {r}");
    }
    print_differences(
        &format!("{what}: Go's stated export beside dcr-purse's"),
        &export_differences(&go_stated_pe, &rust.export),
    );
    compare_exports(&format!("{what}, stated"), &go_stated_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// OQ5 (b) with an amount of 0 (QK-0797's dated notes; PARITY.md,
/// `purse-wallet`, multisig and consolidation, item (1)): the record before
/// the publish skips the 0-atom P2SH output, as Go's
/// `processTransactionRecord` skips an output of no value that is not a
/// ticket commitment when the transaction comes back
/// (`wallet/chainntfns.go:568-571`), so neither side holds a credit of it.
/// Right after the send Go holds the multisig output's row and the change
/// child's row alone, dcr-purse the record and the change credit too
/// (printed); once Go is given the transaction back right after the send,
/// in Go's input alone, every record, the bytes drawn, the checkpoint and
/// the final export, masked and unmasked, are dcr-purse's: the multisig
/// row with amount 0, its fetch, the refused redeem, the imported
/// account's balances and the cursors among them. With the return stated
/// on both sides, as the scripts state it, they are equal too.
#[test]
fn a_zero_value_multisig_output_is_credited_on_neither_side() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let (hash, export) =
        multisig_send_matches_go_once_returned(&mut o, "OQ5 (b), amount 0", "8d", 0);
    assert!(
        credit_lines(&export, &hash, 0).is_empty(),
        "a credit of the 0-atom output"
    );
    assert_eq!(
        credit_lines(&export, &hash, 1).len(),
        1,
        "the change credited"
    );
}

/// The contrast to the test above: only a value of 0 is skipped. A send of
/// −1 atom (QK-0806; the selection's target, the amount plus the
/// allowance, stays above 0) has its negative P2SH output credited in the
/// imported account before the publish, as Go's `processTransactionRecord`
/// credits it when the transaction comes back.
#[test]
fn a_negative_multisig_output_is_credited_as_go_credits_it() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let (hash, export) =
        multisig_send_matches_go_once_returned(&mut o, "OQ5 (b), amount -1", "90", -1);
    let p2sh = credit_lines(&export, &hash, 0);
    assert_eq!(p2sh.len(), 1, "the negative output credited: {p2sh:?}");
    for want in ["amount=-1 ", "account=2147483647"] {
        assert!(p2sh[0].contains(want), "{want} in {}", p2sh[0]);
    }
    assert_eq!(
        credit_lines(&export, &hash, 1).len(),
        1,
        "the change credited"
    );
}

/// The unmined credits an export holds of output `index` of `hash`.
fn credit_lines(export: &str, hash: &str, index: u32) -> Vec<String> {
    use purse_export_check::Profile;
    use support::compare::covered_lines;
    covered_lines(export, Profile::MASKED.observable())
        .into_iter()
        .filter(|(n, _)| n == "ucredits")
        .flat_map(|(_, lines)| lines)
        .filter(|l| l.contains(hash) && l.contains(&format!("index={index} ")))
        .collect()
}

/// The body of the two tests above: on the wallet of
/// [`multisig_divergence_script`], a multisig send of `amount` atoms to a
/// 1-of-2 script of foreign keys under the stream key `key`, the fetch of
/// its output, the redeem helper for its value, the cursors, a checkpoint
/// and the published transactions, then the balances after the session.
/// Go's run as written is printed beside dcr-purse's; Go's run with the
/// transaction coming back right after the send, and both runs with it
/// stated on both sides, are held equal in every record, the bytes drawn
/// and every export, masked and unmasked. Returns the transaction's hash
/// and dcr-purse's final export.
fn multisig_send_matches_go_once_returned(
    o: &mut purse_testutil::Oracle,
    what: &str,
    key: &str,
    amount: i64,
) -> (String, String) {
    use support::compare::{
        check_record, check_wallet_draws, compare_checkpoints, compare_exports,
        compare_exports_exact, go_checkpoints,
    };
    let g2 = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    let g3 = "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
    let mut script = multisig_divergence_script(
        what,
        &[
            json!({"op": "wallet.create_multisig_tx", "account": 0, "amount": amount,
                   "pubkeys": [g2, g3], "nrequired": 1, "minconf": 1,
                   "rand": key.repeat(32), "label": "mz"}),
            json!({"op": "wallet.fetch_p2sh_multisig_output", "outpoint": {"tx": "mz", "index": 0}}),
            json!({"op": "wallet.prepare_redeem_multisig_out_tx_output", "tx": "fund",
                   "amount": amount, "script": "51"}),
            json!({"op": "wallet.branch_next_indexes", "account": 0}),
            json!({"op": "rt.checkpoint", "name": "sent"}),
            json!({"op": "wallet.backend_published"}),
        ],
    );
    script["ops"]
        .as_array_mut()
        .expect("ops")
        .push(json!({"op": "store.account_balances", "minconf": 0}));
    let send = op_index(&script, "wallet.create_multisig_tx");
    let mut stated = script.clone();
    stated["ops"].as_array_mut().expect("ops").insert(
        send + 1,
        json!({"op": "wallet.add_transaction", "tx": "mz"}),
    );
    let dir = scratch(&format!("oq5b-{key}"));
    let rust = runner::run(&script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let hash = rust.results[send]["ok"]["hash"]
        .as_str()
        .unwrap_or_else(|| panic!("{what}: the send failed: {}", rust.results[send]))
        .to_owned();

    // Go as written holds no credit of the send at all.
    let (_, plain_pe) = go_run(o, &script, &dir.join("go-plain"));
    let diffs = export_differences(&plain_pe, &rust.export);
    print_differences(
        &format!("{what}: Go's export as written beside dcr-purse's"),
        &diffs,
    );
    assert!(diffs.iter().any(|(n, _, _)| n == "txs"), "{what}: [txs]");
    for index in [0, 1] {
        assert!(
            credit_lines(&plain_pe, &hash, index).is_empty(),
            "{what}: Go credits nothing at the send"
        );
    }

    // Go with the transaction coming back right after the send.
    let (go_all, go_pe) = go_run(o, &stated, &dir.join("go"));
    let go = without_records(&go_all, &[send + 1]);
    assert_eq!(go.len(), rust.results.len(), "{what}: record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(what, g, r);
    }
    check_wallet_draws(what, &script, &go, &rust.results);
    let go_cps = go_checkpoints(&go_all, &dir.join("go"));
    compare_checkpoints(what, &go_cps, &rust.checkpoints);
    compare_exports(what, &go_pe, &rust.export);
    for ((name, g), (_, r)) in go_cps.iter().zip(&rust.checkpoints) {
        compare_exports_exact(&format!("{what}: checkpoint {name}"), g, r);
    }
    compare_exports_exact(what, &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);

    // Stated on both sides, as the scripts state it.
    differential(o, &format!("{what}, stated on both sides"), &stated);
    (hash, rust.export)
}

/// Runs `script` on both sides with OQ4 (b) stated in Go's input
/// (`support::addrgen`), compares every record, the bytes drawn, every
/// checkpoint and the final export, masked and unmasked, then runs Go on
/// the script as written. Returns Go's records of the stated run (the
/// inserted ones taken out), the number of inserted syncs and the number
/// of records in which Go's run as written differs from dcr-purse's (a Go
/// panic matched by an error counting as equal).
fn differential_stating_oq4b(
    o: &mut purse_testutil::Oracle,
    what: &str,
    script: &Value,
) -> (Vec<Value>, usize, usize) {
    use support::compare::{
        check_record, check_wallet_draws, compare_checkpoints, compare_exports,
        compare_exports_exact, go_checkpoints,
    };
    let dir = scratch("wallet-addr");
    let rust = runner::run(script, &dir.join("rust"))
        .unwrap_or_else(|e| panic!("{what}: Rust runner: {e}"));
    let (stated, inserted) = go_script_stating_oq4b(script, &rust.results);
    let (go_all, go_pe) = go_run(o, &stated, &dir.join("go"));
    let go = without_inserted(what, &go_all, &inserted);
    assert_eq!(go.len(), rust.results.len(), "{what}: record count");
    for (g, r) in go.iter().zip(&rust.results) {
        check_record(what, g, r);
    }
    check_wallet_draws(what, script, &go, &rust.results);
    let go_cps = go_checkpoints(&go_all, &dir.join("go"));
    compare_checkpoints(what, &go_cps, &rust.checkpoints);
    compare_exports(what, &go_pe, &rust.export);
    for ((name, g), (_, r)) in go_cps.iter().zip(&rust.checkpoints) {
        compare_exports_exact(&format!("{what}: checkpoint {name}"), g, r);
    }
    compare_exports_exact(what, &go_pe, &rust.export);
    let (plain, _) = go_run(o, script, &dir.join("go-plain"));
    assert_eq!(
        plain.len(),
        rust.results.len(),
        "{what}: Go's plain record count"
    );
    let differing = plain
        .iter()
        .zip(&rust.results)
        .filter(|(g, r)| {
            comparable(g) != comparable(r)
                && !(g["err"]["kind"] == "Panic" && r.get("err").is_some())
        })
        .count();
    let _ = std::fs::remove_dir_all(&dir);
    let syncs = inserted
        .iter()
        .filter(|x| matches!(x, Inserted::Sync(_)))
        .count();
    (go, syncs, differing)
}

/// Account `num`'s record in an export's `[accounts]`: its `encpriv` and
/// Argon2id parameters (`kdfsalt`, `kdftime`, `kdfmem`, `kdfthreads`, each
/// `None` when absent) and its decrypted `xpub`.
fn account_record(
    ex: &purse_export_check::Export,
    num: u32,
) -> (String, [Option<String>; 4], String) {
    let s = ex.section("accounts").expect("[accounts]");
    let r = s
        .records_of("account")
        .find(|r| s.value(r, "num") == Some(num.to_string().as_str()))
        .unwrap_or_else(|| panic!("no account {num}"));
    let v = |f: &str| s.value(r, f).filter(|v| *v != "-").map(str::to_owned);
    (
        s.value(r, "encpriv").expect("encpriv").to_owned(),
        [v("kdfsalt"), v("kdftime"), v("kdfmem"), v("kdfthreads")],
        s.value(r, "xpub")
            .expect("xpub")
            .trim_matches('"')
            .to_owned(),
    )
}

/// QK-0761 and QK-0766 (ADR-0012 Rules 6 and 11, decided by the project
/// owner on 2026-11-22; PARITY.md, `purse-udb`): a conversion of a wallet
/// with a BIP0044 account given its own passphrase and an imported voting
/// account (corpus script `23-voting-convert` as it stood before the
/// decision). Go's converted file keeps account 1's private key sealed by
/// that passphrase, which opens it from Go's export alone, though no call
/// of a watching-only wallet can; dcr-purse's has it removed, the Argon2id
/// parameters kept, so every reply is Go's: all operations are equal. The
/// voting account keeps its key on both sides, as a watching-only wallet
/// unlocks it by design. The exports are equal once Go's account 1
/// `encpriv` is replaced by dcr-purse's (and Go's `[privcheck]` verdict for
/// that account, which dcr-purse's exporter, holding no sealed key, does
/// not write, removed).
#[test]
fn a_conversion_removes_keys_bip0044_account_passphrases_seal() {
    use purse_export_check::parse;
    use purse_snacl::{Argon2idParams, Limits};
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let mut script: Value = serde_json_from(
        &std::fs::read_to_string(support::data_dir().join("opscripts/23-voting-convert.json"))
            .expect("corpus script 23"),
    );
    script["name"] = json!("QK-0761, QK-0766: a BIP0044 account passphrase across a conversion");
    // Corpus script 23 without its account passphrase: put it back.
    let ops = script["ops"].as_array_mut().expect("ops");
    assert_eq!(
        ops[3]["op"], "mgr.convert_to_watching_only",
        "corpus script 23 changed"
    );
    ops.insert(
        3,
        json!({"op": "mgr.set_account_passphrase", "account": 1, "pass": "one-pass"}),
    );
    let dir = support::scratch("qk0761");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    for (i, (g, r)) in go.iter().zip(&rust.results).enumerate() {
        assert_eq!(comparable(g), comparable(r), "op {i}");
    }
    let mut go_ex = parse(&go_pe).expect("Go export");
    let rust_ex = parse(&rust.export).expect("Rust export");
    let (go_priv, go_kdf, xpub) = account_record(&go_ex, 1);
    let (rust_priv, rust_kdf, _) = account_record(&rust_ex, 1);
    // Go's export alone opens account 1's private key with its passphrase.
    let kdf = Argon2idParams {
        salt: purse_testutil::unhex(go_kdf[0].as_deref().expect("salt"))
            .try_into()
            .expect("16 bytes"),
        time: go_kdf[1].as_deref().expect("time").parse().expect("time"),
        memory: go_kdf[2]
            .as_deref()
            .expect("memory")
            .parse()
            .expect("memory"),
        threads: go_kdf[3]
            .as_deref()
            .expect("threads")
            .parse()
            .expect("threads"),
    };
    let key = kdf
        .derive_key_with(b"one-pass", &Limits::DEFAULT)
        .expect("derive");
    let plain = key
        .unseal(&purse_testutil::unhex(&go_priv))
        .expect("Go's key opens");
    let chain = ChainParams::by_name("simnet").expect("simnet");
    let xpriv = purse_udb::addrmgr::ExtendedKey::new_key_from_string(
        std::str::from_utf8(plain.as_bytes()).expect("a key string"),
        &chain.hd,
    )
    .expect("an extended key");
    assert!(xpriv.is_private());
    assert_eq!(xpriv.neuter().string().to_string(), xpub);
    // dcr-purse's holds no key for it, and keeps its parameters.
    // `_`, the export's empty value.
    assert_eq!(rust_priv, "_", "dcr-purse's account 1 encpriv");
    assert_ne!(go_priv, "_", "Go's account 1 encpriv");
    assert!(rust_kdf.iter().all(Option::is_some), "{rust_kdf:?}");
    assert_eq!(rust_kdf[1..], go_kdf[1..], "time, memory, threads");
    // The voting account keeps its key on both sides.
    for ex in [&go_ex, &rust_ex] {
        assert_ne!(account_record(ex, 0x8000_0000).0, "_");
    }
    // Otherwise the exports are equal.
    state_conversion_removes_account_key(&mut go_ex, &rust_ex, "1");
    support::compare::compare_parsed("QK-0761, QK-0766", &go_ex, &rust_ex);
}

fn serde_json_from(text: &str) -> Value {
    purse_testutil::serde_json::from_str(text).expect("JSON")
}

/// QK-0767 (ADR-0012 Rule 7; PARITY.md, `purse-udb`): the SLIP0044 upgrade
/// of a wallet whose account 0 has its own passphrase. Go writes the
/// SLIP0044 account 0 row, sealed by the private crypto key, and leaves the
/// account's Argon2id parameters, so account 0 still claims its own
/// passphrase while no passphrase opens its key: `UnlockAccount` fails,
/// the wallet's unlock skips it, the passphrase cannot be removed, and
/// after a restart nothing signs for account 0's addresses. dcr-purse's
/// upgrade writes the row without the parameters: account 0 is protected by
/// the wallet passphrase, as the parked row was, and reports the drop
/// (`{"passphrase_dropped": true}`, decided by the project owner on
/// 2026-11-22), which `oprunner` states from Go's state before the call, so
/// the upgrade's own record is equal. Both answers are pinned for each
/// divergent operation; every other operation is equal. The exports are
/// not compared: Go's keeps account 0's parameters. A second script, the
/// same upgrade after the passphrase was removed again, reports nothing on
/// either side.
#[test]
fn coin_type_upgrade_drops_account_0s_own_passphrase() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0767: SLIP0044 upgrade of an account 0 with its own passphrase",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6666666666666666666666666666666666666666666666666666666666666666",
                  "clock": 1_794_990_000},
        "export": {"privcheck": false},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.set_account_passphrase", "account": 0, "pass": "zero"},
            {"op": "mgr.upgrade_to_slip0044_coin_type"},
            {"op": "mgr.account_has_passphrase", "account": 0},
            {"op": "mgr.account_extended_priv_key", "account": 0},
            {"op": "mgr.lock"},
            {"op": "mgr.unlock_account", "account": 0, "pass": "zero"},
            {"op": "rt.reopen"},
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.account_has_passphrase", "account": 0},
            {"op": "mgr.account_extended_priv_key", "account": 0},
            {"op": "mgr.unlock_account", "account": 0, "pass": "zero"},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 0, "branch": 0},
            {"op": "mgr.private_key", "addr": {"acct": 0, "branch": 0, "index": 0}},
            {"op": "mgr.set_account_passphrase", "account": 0, "pass": ""},
        ],
    });
    let dir = support::scratch("qk0767");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    let r = &rust.results;
    let none = json!({"has": false, "unlocked": false});
    let not_unique =
        "encryption/decryption error: account is not encrypted with a unique passphrase";
    // 2: the upgrade succeeds on both sides, and reports the drop.
    for (side, rec) in [("Go", &go[2]), ("dcr-purse", &r[2])] {
        assert_eq!(
            rec["ok"],
            json!({"passphrase_dropped": true}),
            "{side}: {rec}"
        );
    }
    // 3: live, Go's cache keeps the parameters and the opened key.
    assert_eq!(
        go[3]["ok"],
        json!({"has": true, "unlocked": true}),
        "Go: {}",
        go[3]
    );
    assert_eq!(r[3]["ok"], none, "{}", r[3]);
    // 6 and 11: no passphrase opens Go's key; dcr-purse's has none.
    for i in [6, 11] {
        assert_eq!(go[i]["err"]["kind"], "Passphrase", "Go: {}", go[i]);
        assert_eq!(r[i]["err"]["kind"], "Crypto", "{}", r[i]);
        assert_eq!(r[i]["err"]["text"], not_unique);
    }
    // 9 and 10: after the restart Go's account 0 is locked for good.
    assert_eq!(
        go[9]["ok"],
        json!({"has": true, "unlocked": false}),
        "Go: {}",
        go[9]
    );
    assert_eq!(r[9]["ok"], none, "{}", r[9]);
    assert_eq!(go[10]["err"]["kind"], "Locked", "Go: {}", go[10]);
    assert_eq!(r[10]["ok"], go[4]["ok"], "{}", r[10]);
    // 13: Go cannot sign for account 0's address.
    assert_eq!(go[13]["err"]["kind"], "Locked", "Go: {}", go[13]);
    assert_eq!(
        go[13]["err"]["text"],
        "wallet locked: account with unique passphrase is locked"
    );
    assert!(r[13]["ok"]["key"].is_string(), "{}", r[13]);
    // 14: nor remove the passphrase.
    assert_eq!(go[14]["err"]["kind"], "Locked", "Go: {}", go[14]);
    assert_eq!(r[14]["ok"], Value::Null, "{}", r[14]);
    assert!(r[14].get("err").is_none(), "{}", r[14]);
    for (i, (g, rr)) in go.iter().zip(r).enumerate() {
        if [3, 6, 9, 10, 11, 13, 14].contains(&i) {
            continue;
        }
        assert_eq!(comparable(g), comparable(rr), "op {i}");
    }
    // A passphrase set and removed before the upgrade: nothing to report,
    // and every operation and the exports are equal.
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0767: SLIP0044 upgrade after account 0's passphrase was removed",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6666666666666666666666666666666666666666666666666666666666666666",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.set_account_passphrase", "account": 0, "pass": "zero"},
            {"op": "mgr.set_account_passphrase", "account": 0, "pass": ""},
            {"op": "mgr.upgrade_to_slip0044_coin_type"},
            {"op": "mgr.account_has_passphrase", "account": 0},
        ],
    });
    let records = differential(&mut o, "QK-0767: no passphrase to drop", &script);
    assert_eq!(records[3]["ok"], Value::Null, "{}", records[3]);
    assert!(records[3].get("err").is_none(), "{}", records[3]);
}

/// Opens account 0's public (`which` = `pub`) or private (`priv`) field
/// from a logical export with `pass`, as a holder of the wallet file would:
/// the master key of that half from its stored parameters, then the sealed
/// crypto key, then the field. `None` when `pass` does not derive the
/// master key.
fn open_account0_field(pe: &str, which: &str, pass: &[u8]) -> Option<String> {
    use purse_snacl::{CryptoKey, Limits, Parameters, SecretKey};
    let ex = purse_export_check::parse(pe).expect("export parses");
    let row = |section: &str, kind: &str, key: (&str, &str), fields: &[&str]| -> Vec<String> {
        let s = ex.section(section).expect(section);
        let r = s
            .records_of(kind)
            .find(|r| s.value(r, key.0) == Some(key.1))
            .unwrap_or_else(|| panic!("[{section}] {kind} {}={}", key.0, key.1));
        fields
            .iter()
            .map(|f| s.value(r, f).expect("field").to_owned())
            .collect()
    };
    let m = row(
        "masterkeys",
        "masterkey",
        ("which", which),
        &["salt", "digest", "n", "r", "p"],
    );
    let int = |v: &str| v.parse::<i64>().expect("integer");
    let mut master = SecretKey::from_parameters(Parameters {
        salt: purse_testutil::unhex(&m[0]).try_into().expect("salt"),
        digest: purse_testutil::unhex(&m[1]).try_into().expect("digest"),
        n: int(&m[2]),
        r: int(&m[3]),
        p: int(&m[4]),
    });
    master.derive_key_with(pass, &Limits::DEFAULT).ok()?;
    let sealed_crypto = row("cryptokeys", "cryptokey", ("which", which), &["sealed"]);
    let crypto = master
        .decrypt(&purse_testutil::unhex(&sealed_crypto[0]))
        .expect("crypto key opens under its master key");
    let crypto = CryptoKey::from_bytes(crypto.as_bytes().try_into().expect("32 bytes"));
    let field = if which == "priv" { "encpriv" } else { "encpub" };
    let sealed = row("accounts", "account", ("num", "0"), &[field]);
    let plain = crypto
        .decrypt(&purse_testutil::unhex(&sealed[0]))
        .expect("account 0's field opens under its crypto key");
    Some(String::from_utf8(plain.as_bytes().to_vec()).expect("a key string"))
}

/// QK-0037 (reproduced) and QK-0762 (not reproduced, ADR-0012 Rules 6 and 11,
/// decided by the project owner on 2026-11-22): a watching-only wallet's
/// private master key derives from the public passphrase given at
/// creation, and a public `ChangePassphrase` rewrites only the public
/// master key and crypto key. After two public changes the creation's
/// passphrase no longer opens the wallet's public half, but it still opens
/// the private crypto key and with it account 0's private field, which
/// holds the key string the wallet was created from. For a wallet made from
/// the account's `spub` that string is public, and both sides show it from
/// their exports; the operations and the masked exports are equal. For one
/// made from the account's `sprv`, which only Go creates, Go's export gives
/// the `sprv` itself under the creation's passphrase (the copy no call can
/// re-protect, which is why dcr-purse refuses the key; shown here from
/// Go's side, dcr-purse's refusal beside it).
#[test]
fn public_change_leaves_account_0_open_to_the_creation_passphrase() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let chain = ChainParams::by_name("simnet").expect("simnet");
    let keys = purse_udb::addrmgr::hd_keys_from_seed(
        &purse_testutil::unhex("000102030405060708090a0b0c0d0e0f"),
        &chain,
    )
    .expect("seed");
    let sprv = keys.account0_legacy.string().to_string();
    let spub = keys.account0_legacy.neuter().string().to_string();
    assert!(sprv.starts_with("sprv") && spub.starts_with("spub"));
    for key in [&sprv, &spub] {
        let script = json!({
            "format": "purse-opscript 1",
            "name": "QK-0037, QK-0762: a public change leaves account 0's private field",
            "setup": {"network": "simnet", "xpub": {"raw": key},
                      "pubpass": "public", "privpass": "",
                      "rand": "7676767676767676767676767676767676767676767676767676767676767676",
                      "clock": 1_794_990_000},
            "ops": [
                {"op": "mgr.change_passphrase", "old": "public",
                 "new": "a strong public passphrase", "private": false},
                {"op": "mgr.change_passphrase", "old": "a strong public passphrase",
                 "new": "another", "private": false},
                {"op": "rt.reopen"},
                {"op": "mgr.watching_only"},
                {"op": "mgr.account_extended_pub_key", "account": 0},
                {"op": "mgr.change_passphrase", "old": "public", "new": "x", "private": false},
                {"op": "mgr.change_passphrase", "old": "another", "new": "x", "private": true},
            ],
        });
        let dir = support::scratch("qk0037");
        let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
        let rust = runner::run(&script, &dir.join("rust"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(go[4]["ok"], json!(key), "AccountExtendedPubKey: {}", go[4]);
        assert_eq!(go[5]["err"]["kind"], "Passphrase", "{}", go[5]);
        assert_eq!(go[6]["err"]["kind"], "WatchingOnly", "{}", go[6]);
        let mut sides = vec![("Go", go_pe.clone())];
        if key == &sprv {
            // QK-0762: dcr-purse creates no wallet from the private key.
            let err = rust.expect_err("dcr-purse refuses the sprv");
            assert_eq!(
                err,
                "setup: invalid operation: extended key must be an xpub"
            );
        } else {
            let rust = rust.expect("Rust runner");
            assert_eq!(go.len(), rust.results.len());
            for (i, (g, r)) in go.iter().zip(&rust.results).enumerate() {
                assert_eq!(comparable(g), comparable(r), "op {i}");
            }
            support::compare::compare_exports("QK-0037", &go_pe, &rust.export);
            sides.push(("dcr-purse", rust.export));
        }
        for (side, pe) in &sides {
            assert_eq!(
                open_account0_field(pe, "pub", b"another").as_deref(),
                Some(key.as_str()),
                "{side}: the public field under the current passphrase"
            );
            assert_eq!(
                open_account0_field(pe, "pub", b"public"),
                None,
                "{side}: the creation's passphrase no longer opens the public half"
            );
            assert_eq!(
                open_account0_field(pe, "priv", b"public").as_deref(),
                Some(key.as_str()),
                "{side}: the private field under the creation's passphrase"
            );
            for pass in [&b"another"[..], b"a strong public passphrase"] {
                assert_eq!(
                    open_account0_field(pe, "priv", pass),
                    None,
                    "{side}: a later public passphrase does not open the private half"
                );
            }
        }
    }
}

/// QK-0768 (ADR-0012 Rules 6 and 11, decided by the project owner on
/// 2026-11-22; PARITY.md, `purse-udb`): a change of the private passphrase
/// to the empty one. Go accepts it, after which the empty passphrase
/// unlocks the wallet and the old one does not, across a reopen; dcr-purse
/// refuses it with creation's error and changes nothing, so the old
/// passphrase still unlocks it. Both answers are pinned for each divergent
/// operation, and dcr-purse's refusal draws nothing from the random
/// source where Go's acceptance draws (the records' `drawn`). An empty new
/// private passphrase Go refuses first (a wrong old one) gives Go's error
/// on both sides, as does a public change to the empty passphrase, which
/// both accept; every other operation, and the masked exports (each side's
/// exporter unlocking with its own current passphrase), are equal.
#[test]
fn an_empty_new_private_passphrase_is_refused() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0768: an empty new private passphrase",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "6868686868686868686868686868686868686868686868686868686868686868",
                  "clock": 1_794_990_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.change_passphrase", "old": "wrong", "new": "", "private": true},
            {"op": "mgr.change_passphrase", "old": "private", "new": "", "private": true},
            {"op": "mgr.unlocked_with_passphrase", "pass": "private"},
            {"op": "mgr.is_locked"},
            {"op": "mgr.lock"},
            {"op": "rt.reopen"},
            {"op": "mgr.unlock", "pass": ""},
            {"op": "mgr.lock"},
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.change_passphrase", "old": "public", "new": "", "private": false},
            {"op": "rt.reopen"},
            {"op": "mgr.is_locked"},
        ],
    });
    let dir = support::scratch("qk0768");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(go.len(), rust.results.len());
    let r = &rust.results;
    let wrong = "secretkey.DeriveKey: invalid passphrase";
    // 1: a wrong old passphrase is Go's refusal on both sides.
    assert_eq!(go[1]["err"]["kind"], "Passphrase", "Go: {}", go[1]);
    // 2: Go accepts the empty passphrase; dcr-purse refuses it.
    assert_eq!(go[2]["ok"], Value::Null, "Go: {}", go[2]);
    assert!(go[2].get("err").is_none(), "Go accepts: {}", go[2]);
    assert_eq!(r[2]["err"]["kind"], "Invalid", "{}", r[2]);
    assert_eq!(
        r[2]["err"]["text"],
        "invalid operation: private passphrase may not be empty"
    );
    // The refusal comes before any draw: Go's accepted change draws (the
    // salt, the hasher key and the nonce), dcr-purse's refusal nothing.
    // The Rust runner counts what the manager's source hands out, as its
    // draws for the public change (10) show; a wrong old passphrase (1)
    // draws nothing on either side.
    assert!(
        go[2]["drawn"].as_u64().is_some_and(|n| n > 0),
        "Go draws: {}",
        go[2]
    );
    assert!(r[2].get("drawn").is_none(), "dcr-purse drew: {}", r[2]);
    assert!(
        r[10]["drawn"].as_u64().is_some_and(|n| n > 0),
        "the runner counts draws: {}",
        r[10]
    );
    for (side, rec) in [("Go", &go[1]), ("dcr-purse", &r[1])] {
        assert!(rec.get("drawn").is_none(), "{side} drew: {rec}");
    }
    // 3: Go's unlocked wallet now recognises only the empty passphrase.
    assert_eq!(go[3]["err"]["kind"], "Passphrase", "Go: {}", go[3]);
    assert_eq!(r[3]["ok"], Value::Null, "{}", r[3]);
    assert!(r[3].get("err").is_none(), "{}", r[3]);
    // 7 and 9, after a reopen: the empty passphrase opens Go's wallet, the
    // old one dcr-purse's (and 7's failure leaves dcr-purse's locked).
    assert!(
        go[7].get("err").is_none(),
        "Go unlocks with \"\": {}",
        go[7]
    );
    assert_eq!(r[7]["err"]["kind"], "Passphrase", "{}", r[7]);
    // 8: so Go has a wallet to lock and dcr-purse an already locked one.
    assert!(go[8].get("err").is_none(), "Go: {}", go[8]);
    assert_eq!(r[8]["err"]["kind"], "Locked", "{}", r[8]);
    assert_eq!(go[9]["err"]["kind"], "Passphrase", "Go: {}", go[9]);
    assert_eq!(go[9]["err"]["text"], wrong, "Go: {}", go[9]);
    assert!(r[9].get("err").is_none(), "{}", r[9]);
    for (i, (g, rr)) in go.iter().zip(r).enumerate() {
        if [2, 3, 7, 8, 9].contains(&i) {
            continue;
        }
        assert_eq!(comparable(g), comparable(rr), "op {i}");
    }
    support::compare::compare_exports("QK-0768", &go_pe, &rust.export);
}

/// The processor count new Argon2id parameters record (Go's
/// `runtime.NumCPU()`, the script's `setup.ncpu`, `Manager::with_num_cpu`):
/// the masked comparison masks `kdfthreads`, so here each account's
/// parameters are compared unmasked but for the salt. At 256 processors
/// Go's `uint8(min(NumCPU, 256))` stores 0 threads and its Argon2id panics
/// (QK-0630, recorded by `oprunner` with kind `Panic`, the transaction
/// rolled back); dcr-purse returns Argon2id's refusal and writes nothing
/// (ADR-0012 Rule 2(a)). Every other operation and the exports are equal.
#[test]
fn argon2_parameters_record_the_processor_count() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let kdf = |pe: &str| -> Vec<(String, String, String, String)> {
        let ex = purse_export_check::parse(pe).expect("export parses");
        let s = ex.section("accounts").expect("[accounts]");
        s.records_of("account")
            .map(|r| {
                let v = |f: &str| s.value(r, f).unwrap_or_default().to_owned();
                (v("num"), v("kdftime"), v("kdfmem"), v("kdfthreads"))
            })
            .collect()
    };
    for ncpu in [1u32, 3, 255, 256, 300] {
        let script = json!({
            "format": "purse-opscript 1",
            "name": format!("Argon2id parameters at {ncpu} processors"),
            "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "6767676767676767676767676767676767676767676767676767676767676767",
                      "clock": 1_794_990_000, "ncpu": ncpu},
            "ops": [
                {"op": "mgr.unlock", "pass": "private"},
                {"op": "mgr.set_account_passphrase", "account": 0, "pass": "zero"},
                {"op": "mgr.import_voting_account", "name": "vote", "pass": "abc",
                 "xpriv": {"seed": "2525252525252525252525252525252525252525252525252525252525252525",
                           "path": ["44'", "115'", "1'"]}},
                {"op": "mgr.account_has_passphrase", "account": 0},
                {"op": "mgr.last_imported_account"},
            ],
        });
        let dir = support::scratch("ncpu");
        let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
        let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
        let _ = std::fs::remove_dir_all(&dir);
        let r = &rust.results;
        let zero_threads = ncpu >= 256;
        for (i, (g, rr)) in go.iter().zip(r).enumerate() {
            if zero_threads && (i == 1 || i == 2) {
                assert_eq!(g["err"]["kind"], "Panic", "Go panics: {g}");
                assert_eq!(rr["err"]["kind"], "Other", "{rr}");
                assert_eq!(rr["err"]["text"], "argon2: parallelism degree too low");
                continue;
            }
            assert_eq!(comparable(g), comparable(rr), "ncpu {ncpu}: op {i}");
        }
        support::compare::compare_exports(&format!("ncpu {ncpu}"), &go_pe, &rust.export);
        let (gk, rk) = (kdf(&go_pe), kdf(&rust.export));
        assert_eq!(gk, rk, "ncpu {ncpu}: Argon2id parameters");
        let threads: Vec<&str> = gk
            .iter()
            .filter(|k| k.1 != "-")
            .map(|k| k.3.as_str())
            .collect();
        if zero_threads {
            assert!(threads.is_empty(), "ncpu {ncpu}: {gk:?}");
        } else {
            let want = ncpu.to_string();
            assert_eq!(threads, [want.as_str(), want.as_str()], "ncpu {ncpu}");
        }
    }
}

/// Generated transaction store scripts (`tests/support/txgen.rs`) on all
/// four networks, about one in four with the chain sections in digest
/// mode (`PURSE_UDB_TX_SCRIPTS` sets how many; the first four are forced
/// onto each network in turn).
#[test]
fn generated_txstore_scripts_match_go() {
    generated_campaign(
        "PURSE_UDB_TX_SCRIPTS",
        24,
        "purse-udb-txstore-generated",
        generate_txstore,
    );
}

/// Generated transaction store scripts that draw the credit slice's
/// operations too (`generate_txstore_credits`: `AddCredit` unmined and in
/// the block an `InsertMinedTx` of the same group just recorded the
/// transaction in, the UTXO queries, `PreviousPkScripts`, balances and
/// `UnspentTickets`), on all four networks (`PURSE_UDB_TX_CREDIT_SCRIPTS`
/// sets how many).
#[test]
fn generated_txstore_credit_scripts_match_go() {
    generated_campaign(
        "PURSE_UDB_TX_CREDIT_SCRIPTS",
        12,
        "purse-udb-txstore-credits",
        generate_txstore_credits,
    );
}

/// Generated transaction store scripts that draw the commitment and
/// multisig slice's operations too (`generate_txstore_cms`: imported
/// multisig scripts paid by P2SH, `AddMultisigOut`, `SpendMultisigOut`,
/// `AddTicketCommitment`, `RedeemTicketCommitments` in the groups
/// `processTransactionRecord` would make and alone, and the two multisig
/// queries), on all four networks (`PURSE_UDB_TX_CMS_SCRIPTS` sets how
/// many).
#[test]
fn generated_txstore_cms_scripts_match_go() {
    generated_campaign(
        "PURSE_UDB_TX_CMS_SCRIPTS",
        4,
        "purse-udb-txstore-cms",
        generate_txstore_cms,
    );
}

/// Generated transaction store scripts that draw input selection too
/// (`generate_txstore_select`: `RandomUTXO` and `SelectInputs` on keyed
/// streams and continuing ones, compared exactly with the bytes drawn,
/// and `Spender`), on all four networks once four or more run
/// (`PURSE_UDB_TX_SELECT_SCRIPTS` sets how many; the first four are
/// forced onto each network in turn, so the default of 2 runs simnet and
/// regnet only).
#[test]
fn generated_txstore_select_scripts_match_go() {
    generated_campaign(
        "PURSE_UDB_TX_SELECT_SCRIPTS",
        2,
        "purse-udb-txstore-select",
        generate_txstore_select,
    );
}

/// Runs `count` (from `var`, else `default`) scripts of `generate` through
/// both runners, every record and the final exports equal. Script `id`
/// below 4 is forced onto simnet, regnet, testnet3 and mainnet in turn,
/// and later ones take the network the generator draws, so a count below
/// 4 leaves the later networks out.
fn generated_campaign(
    var: &str,
    default: usize,
    stream: &str,
    generate: fn(&mut SplitMix64, usize, Option<&'static str>) -> Value,
) {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default);
    let mut rng = SplitMix64::from_env(stream);
    let nets = ["simnet", "regnet", "testnet3", "mainnet"];
    let mut ops = 0;
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for id in 0..count {
        let script = generate(&mut rng, id, nets.get(id).copied());
        let results = differential(
            &mut o,
            &format!("{} {id}: {script}", script["name"].as_str().unwrap_or("?")),
            &script,
        );
        *tally
            .entry(
                script["setup"]["network"]
                    .as_str()
                    .expect("network")
                    .to_owned(),
            )
            .or_default() += 1;
        let mut tally_one = |r: &Value| {
            let k = match r.get("err") {
                Some(e) => format!(
                    "{} err {}",
                    r["op"].as_str().unwrap_or("?"),
                    e["kind"].as_str().unwrap_or("?")
                ),
                None => format!("{} ok", r["op"].as_str().unwrap_or("?")),
            };
            *kinds.entry(k).or_default() += 1;
        };
        for r in &results {
            ops += 1;
            tally_one(r);
            for m in r["ops"].as_array().into_iter().flatten() {
                ops += 1;
                tally_one(m);
            }
        }
    }
    eprintln!(
        "{count} generated scripts ({stream}), {ops} operations equal; by network: {tally:?}"
    );
    eprintln!("outcomes: {kinds:?}");
}

/// Generated transaction store scripts with runs of their operations in
/// `update` and `view` groups, some members tolerating `Exist`,
/// `DoubleSpend` or `NotExist` (`group_txstore`), on all four networks
/// (`PURSE_UDB_TX_GROUP_SCRIPTS` sets how many). Both runners run a group
/// in one transaction and keep a tolerated error's writes; equal exports
/// show that every tolerated failure wrote nothing in Go either, and that
/// the group's rollback matches.
#[test]
fn generated_txstore_group_scripts_match_go() {
    group_campaign(
        "PURSE_UDB_TX_GROUP_SCRIPTS",
        8,
        "purse-udb-txstore-groups",
        generate_txstore,
    );
}

/// The same with the credit scripts (`PURSE_UDB_TX_CREDIT_GROUP_SCRIPTS`).
#[test]
fn generated_txstore_credit_group_scripts_match_go() {
    group_campaign(
        "PURSE_UDB_TX_CREDIT_GROUP_SCRIPTS",
        4,
        "purse-udb-txstore-credit-groups",
        generate_txstore_credits,
    );
}

/// The same with the commitment and multisig scripts
/// (`PURSE_UDB_TX_CMS_GROUP_SCRIPTS`; the default of 2 runs simnet and
/// regnet only).
#[test]
fn generated_txstore_cms_group_scripts_match_go() {
    group_campaign(
        "PURSE_UDB_TX_CMS_GROUP_SCRIPTS",
        2,
        "purse-udb-txstore-cms-groups",
        generate_txstore_cms,
    );
}

/// The same with the selection scripts
/// (`PURSE_UDB_TX_SELECT_GROUP_SCRIPTS`; the default of 1 runs simnet
/// only).
#[test]
fn generated_txstore_select_group_scripts_match_go() {
    group_campaign(
        "PURSE_UDB_TX_SELECT_GROUP_SCRIPTS",
        1,
        "purse-udb-txstore-select-groups",
        generate_txstore_select,
    );
}

fn group_campaign(
    var: &str,
    default: usize,
    stream: &str,
    generate: fn(&mut SplitMix64, usize, Option<&'static str>) -> Value,
) {
    group_campaign_with(var, default, stream, generate, group_txstore);
}

/// Runs `count` (from `var`, else `default`) scripts of `generate` put in
/// groups by `group` through both runners, every record and the final
/// exports equal; the networks as in `generated_campaign`.
fn group_campaign_with(
    var: &str,
    default: usize,
    stream: &str,
    generate: fn(&mut SplitMix64, usize, Option<&'static str>) -> Value,
    group: fn(&mut SplitMix64, Value) -> Value,
) {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default);
    let mut rng = SplitMix64::from_env(stream);
    let nets = ["simnet", "regnet", "testnet3", "mainnet"];
    let (mut ops, mut groups, mut tolerated, mut rolled_back) = (0, 0, 0, 0);
    for id in 0..count {
        let script = generate(&mut rng, id, nets.get(id).copied());
        let script = group(&mut rng, script);
        let results = differential(
            &mut o,
            &format!("group script {id} ({stream}): {script}"),
            &script,
        );
        for r in &results {
            ops += 1;
            if let Some(members) = r["ops"].as_array() {
                groups += 1;
                ops += members.len();
                tolerated += members.iter().filter(|m| m["tolerated"] == true).count();
                if r.get("err").is_some() {
                    rolled_back += 1;
                }
            }
        }
    }
    eprintln!(
        "{count} generated group scripts ({stream}), {ops} operations equal: {groups} groups, \
         {rolled_back} ended by an error, {tolerated} tolerated errors"
    );
}

/// Every operation a generated transaction store script draws is one the
/// Rust runner implements or one of the generator's own spellings of
/// `store.extend_main_chain` and `tx.build`, and every transaction store
/// operation the runner implements is drawn.
#[test]
fn txstore_generator_draws_only_ported_operations() {
    for op in TX_OPS
        .iter()
        .chain(CREDIT_OPS)
        .chain(CMS_OPS)
        .chain(SELECT_OPS)
    {
        assert!(
            SUPPORTED.contains(op)
                || op.starts_with("extend.")
                || op.starts_with("build.")
                || op.starts_with("credit.")
                || op.starts_with("cms.")
                || op.starts_with("select."),
            "{op}"
        );
    }
    // And the reverse: every ported transaction store operation is drawn
    // by some generator.
    let drawn: BTreeSet<&str> = TX_OPS
        .iter()
        .chain(CREDIT_OPS)
        .chain(CMS_OPS)
        .chain(SELECT_OPS)
        .copied()
        .collect();
    for op in SUPPORTED.iter().filter(|op| {
        op.starts_with("store.")
            || [
                "udb.set_birth_state",
                "udb.birth_state",
                "udb.extract_block_header",
            ]
            .contains(op)
    }) {
        assert!(drawn.contains(op), "{op} is ported but never drawn");
    }
}

/// Generated auxiliary record scripts (`tests/support/auxgen.rs`: VSP
/// tickets, the four treasury policy kinds and agenda preferences over
/// small pools, with reopens), on all four networks
/// (`PURSE_UDB_AUX_SCRIPTS` sets how many; the first four are forced onto
/// each network in turn).
#[test]
fn generated_aux_scripts_match_go() {
    generated_campaign(
        "PURSE_UDB_AUX_SCRIPTS",
        8,
        "purse-udb-aux-generated",
        generate_aux,
    );
}

/// The same with runs of the operations in `update` and `view` groups,
/// some members tolerating `NotExist`, `Invalid` or `IO`, never `Invalid`
/// on `udb.set_vsp_ticket` (`group_aux`; QK-0122)
/// (`PURSE_UDB_AUX_GROUP_SCRIPTS` sets how many).
#[test]
fn generated_aux_group_scripts_match_go() {
    group_campaign_with(
        "PURSE_UDB_AUX_GROUP_SCRIPTS",
        4,
        "purse-udb-aux-groups",
        generate_aux,
        group_aux,
    );
}

/// The auxiliary generator draws exactly the auxiliary operations the
/// Rust runner implements, and `rt.reopen`.
#[test]
fn aux_generator_draws_every_auxiliary_operation() {
    for op in AUX_GEN_OPS {
        assert!(SUPPORTED.contains(op), "{op} is drawn but not ported");
    }
    for op in AUX_OPS {
        assert!(SUPPORTED.contains(op), "{op} is not in SUPPORTED");
        assert!(AUX_GEN_OPS.contains(op), "{op} is ported but never drawn");
    }
    assert!(
        AUX_GEN_OPS
            .iter()
            .all(|op| AUX_OPS.contains(op) || *op == "rt.reopen")
    );
}

/// QK-0780 (reproduced): `InsertMemPoolTx` records the null previous
/// outpoint of an unmined coinbase (any single-input transaction with a
/// null previous outpoint, treasury spends included, QK-0087) in the
/// unmined-inputs index, and looks up every input of a vote, its
/// stakebase included, so while one is unmined a vote is refused as a
/// double spend of it, as is a second one; a vote mined into a block
/// removes it from the unmined set as a double spend. The second script
/// runs the same with treasury spends (version 3, a signature and key
/// pushed before `OP_TSPEND` on the null input, an `OP_RETURN` and a
/// `tgen`-tagged payment): a vote and a second treasury spend refused, the
/// mined vote removing the first, and QK-0087's `Rollback` dropping a
/// mined treasury spend instead of returning it to the unmined set.
/// Both sides on all four networks, each result pinned.
#[test]
fn an_unmined_coinbase_conflicts_with_votes() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    for net in ["simnet", "regnet", "testnet3", "mainnet"] {
        let ticket = json!({"op": "tx.build", "label": "tk",
            "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1100}],
            "outputs": [{"value": 1000, "pay": {"acct": 0, "branch": 0, "index": 0}, "tag": "sstx"},
                        {"value": 0, "commitment": {"pay": {"acct": 0, "branch": 0, "index": 1}, "amount": 1100}},
                        {"value": 0, "pay": {"acct": 0, "branch": 0, "index": 2}, "tag": "sstxchange"}]});
        // (A signature script is not part of a transaction's hash, so the
        // two coinbases differ in their output.)
        let coinbase = |label: &str, index: u32| {
            json!({"op": "tx.build", "label": label,
                "inputs": [{"prev": "coinbase", "value": 50_000, "script": "0000"}],
                "outputs": [{"value": 50_000, "pay": {"acct": 0, "branch": 0, "index": index}}]})
        };
        let vote = json!({"op": "tx.build", "label": "v", "version": 1,
            "inputs": [{"prev": "stakebase", "value": 300}, {"prev": {"tx": "tk", "index": 0, "tree": 1}, "value": 1000}],
            "outputs": [{"value": 0, "voteblock": "b1"}, {"value": 0, "votebits": "0100"},
                        {"value": 1300, "pay": {"acct": 0, "branch": 0, "index": 4}, "tag": "ssgen"}]});
        let script = json!({
            "format": "purse-opscript 1",
            "name": format!("unmined coinbase and votes, {net}"),
            "setup": {"network": net, "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
                      "clock": 1_795_300_000},
            "ops": [
                {"op": "store.extend_main_chain", "label": "b1"},
                ticket,
                {"op": "store.insert_mined_tx", "tx": "tk", "block": "b1"},
                coinbase("cb", 3),
                {"op": "store.insert_mem_pool_tx", "tx": "cb"},
                vote,
                {"op": "store.insert_mem_pool_tx", "tx": "v"},
                coinbase("cb2", 5),
                {"op": "store.insert_mem_pool_tx", "tx": "cb2"},
                {"op": "store.unmined_tx_hashes"},
                {"op": "store.insert_mined_tx", "tx": "v", "block": "b1"},
                {"op": "store.unmined_tx_hashes"},
                {"op": "store.insert_mem_pool_tx", "tx": "cb2"},
                {"op": "store.unmined_tx_hashes"},
            ],
        });
        let go = differential(&mut o, &format!("unmined coinbase, {net}"), &script);
        let kind = |i: usize| go[i]["err"]["kind"].as_str().map(str::to_owned);
        let count = |i: usize| go[i]["ok"].as_array().map(Vec::len);
        assert_eq!(kind(4), None, "{net}: the coinbase is recorded: {}", go[4]);
        assert_eq!(kind(6).as_deref(), Some("DoubleSpend"), "{net}: {}", go[6]);
        assert_eq!(kind(8).as_deref(), Some("DoubleSpend"), "{net}: {}", go[8]);
        assert_eq!(
            count(9),
            Some(1),
            "{net}: only the first coinbase: {}",
            go[9]
        );
        assert_eq!(kind(10), None, "{net}: the vote is mined: {}", go[10]);
        assert_eq!(
            count(11),
            Some(0),
            "{net}: the mined vote removed it: {}",
            go[11]
        );
        assert_eq!(kind(12), None, "{net}: {}", go[12]);
        assert_eq!(count(13), Some(1), "{net}: {}", go[13]);

        // The same with a treasury spend paying a wallet address.
        let tspend = |label: &str, index: u32| {
            json!({"op": "tx.build", "label": label, "version": 3, "expiry": 100,
                "inputs": [{"prev": "coinbase", "value": 2000,
                            "script": format!("40{}21{}c2", "01".repeat(64),
                                "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")}],
                "outputs": [{"value": 0, "opreturn": "00".repeat(32)},
                            {"value": 2000, "pay": {"acct": 0, "branch": 0, "index": index}, "tag": "tgen"}]})
        };
        let script = json!({
            "format": "purse-opscript 1",
            "name": format!("unmined treasury spend and votes, {net}"),
            "setup": {"network": net, "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c",
                      "clock": 1_795_300_000},
            "ops": [
                {"op": "store.extend_main_chain", "label": "b1"},
                script["ops"][1].clone(),
                {"op": "store.insert_mined_tx", "tx": "tk", "block": "b1"},
                tspend("ts", 3),
                {"op": "store.insert_mem_pool_tx", "tx": "ts"},
                script["ops"][5].clone(),
                {"op": "store.insert_mem_pool_tx", "tx": "v"},
                {"op": "store.unmined_tx_hashes"},
                tspend("ts2", 5),
                {"op": "store.insert_mem_pool_tx", "tx": "ts2"},
                {"op": "store.insert_mined_tx", "tx": "v", "block": "b1"},
                {"op": "store.unmined_tx_hashes"},
                {"op": "store.insert_mined_tx", "tx": "ts", "block": "b1"},
                {"op": "store.rollback", "height": 1},
                {"op": "store.unmined_tx_hashes"},
            ],
        });
        let go = differential(&mut o, &format!("unmined treasury spend, {net}"), &script);
        let kind = |i: usize| go[i]["err"]["kind"].as_str().map(str::to_owned);
        let hashes = |i: usize| go[i]["ok"].as_array().cloned().unwrap_or_default();
        assert_eq!(go[3]["ok"]["type"], "tspend", "{net}: {}", go[3]);
        let ts = go[3]["ok"]["hash"].clone();
        assert_eq!(
            kind(4),
            None,
            "{net}: the treasury spend is recorded: {}",
            go[4]
        );
        assert_eq!(kind(6).as_deref(), Some("DoubleSpend"), "{net}: {}", go[6]);
        assert_eq!(hashes(7), vec![ts.clone()], "{net}: {}", go[7]);
        assert_eq!(go[8]["ok"]["type"], "tspend", "{net}: {}", go[8]);
        assert_eq!(
            kind(9).as_deref(),
            Some("DoubleSpend"),
            "{net}: a second treasury spend: {}",
            go[9]
        );
        assert_eq!(kind(10), None, "{net}: the vote is mined: {}", go[10]);
        assert!(
            hashes(11).is_empty(),
            "{net}: the mined vote removed it: {}",
            go[11]
        );
        assert_eq!(kind(12), None, "{net}: {}", go[12]);
        assert_eq!(kind(13), None, "{net}: {}", go[13]);
        assert_eq!(
            hashes(14).len(),
            2,
            "{net}: the vote and the ticket return: {}",
            go[14]
        );
        assert!(
            !hashes(14).contains(&ts),
            "{net}: the mined treasury spend is dropped: {}",
            go[14]
        );
    }
}

/// QK-0781 (reproduced): `InsertMinedTx` keys a mined record by
/// transaction and block, so one transaction is recorded mined in two
/// blocks when it is inserted into each, and a `Rollback` of the higher
/// block returns it to the unmined set while the lower block keeps its
/// record: mined and unmined at once (spec 03 I7 does not hold). Both
/// sides on all four networks, each result pinned.
#[test]
fn a_transaction_mined_twice_and_rolled_back_is_mined_and_unmined() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    for net in ["simnet", "regnet", "testnet3", "mainnet"] {
        let script = json!({
            "format": "purse-opscript 1",
            "name": format!("mined twice, {net}"),
            "setup": {"network": net, "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c",
                      "clock": 1_795_300_000},
            "ops": [
                {"op": "store.extend_main_chain", "label": "b1"},
                {"op": "store.extend_main_chain", "label": "b2"},
                {"op": "tx.build", "label": "t",
                 "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
                 "outputs": [{"value": 900, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
                {"op": "store.insert_mined_tx", "tx": "t", "block": "b1"},
                {"op": "store.insert_mined_tx", "tx": "t", "block": "b2"},
                {"op": "store.range_transactions", "begin": 0, "end": -1},
                {"op": "store.rollback", "height": 2},
                {"op": "store.exists_tx_mined_or_unmined", "tx": "t"},
                {"op": "store.tx_block_height", "tx": "t"},
                {"op": "store.unmined_tx_hashes"},
                {"op": "store.range_transactions", "begin": 0, "end": -1},
                {"op": "store.insert_mem_pool_tx", "tx": "t"},
            ],
        });
        let go = differential(&mut o, &format!("mined twice, {net}"), &script);
        let batches = |i: usize| go[i]["ok"].as_array().map(Vec::len);
        assert_eq!(
            batches(5),
            Some(2),
            "{net}: a record in each block: {}",
            go[5]
        );
        assert_eq!(
            go[7]["ok"],
            json!({"mined": false, "unmined": true}),
            "{net}: {}",
            go[7]
        );
        assert_eq!(go[8]["ok"], json!(-1), "{net}: {}", go[8]);
        assert_eq!(
            go[9]["ok"].as_array().map(Vec::len),
            Some(1),
            "{net}: {}",
            go[9]
        );
        assert_eq!(
            batches(10),
            Some(2),
            "{net}: block 1's record and the unmined one: {}",
            go[10]
        );
        assert_eq!(go[11]["err"]["kind"], "Exist", "{net}: {}", go[11]);
    }
}

/// QK-0781's state seen by the UTXO queries and input selection
/// (reproduced): a transaction paying the wallet 5,000 atoms, recorded
/// mined in blocks 1 and 2 with its credit at block 1, block 2 rolled
/// back, and then an unmined credit of the same output. The outpoint is
/// then an unspent output (block 1's credit) and an unmined credit at
/// once, the rows QK-0734's fix removes after a revalidation, which this
/// sequence does not pass through: `UnspentOutputs` lists it twice, both
/// times as unmined, `AccountBalances` counts 10,000 atoms, and
/// `SelectInputs` at depth 0 selects it twice (also for a 6,000-atom
/// target), on both sides. With the credit added at block 2 before the
/// rollback instead, the output is listed, counted and selected once.
/// Every record and the final exports are equal; Go's results are
/// pinned.
#[test]
fn a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0781: listed, counted and selected twice",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "3737373737373737373737373737373737373737373737373737373737373737",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "t",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 6000}],
             "outputs": [{"value": 5000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
            {"op": "store.insert_mined_tx", "tx": "t", "block": "b1"},
            {"op": "store.add_credit", "tx": "t", "index": 0, "account": 0, "block": "b1"},
            {"op": "store.insert_mined_tx", "tx": "t", "block": "b2"},
            {"op": "store.rollback", "height": 2},
            // 7, 8: mined and unmined, the output listed once from block 1.
            {"op": "store.exists_tx_mined_or_unmined", "tx": "t"},
            {"op": "store.unspent_outputs"},
            // 9: the unmined credit; 10 to 13: the doubled output.
            {"op": "store.add_credit", "tx": "t", "index": 0, "account": 0},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.select_inputs", "account": 0, "minconf": 0, "syncheight": 1,
             "targets": [0],
             "rand": "0000000000000000000000000000000000000000000000000000000000000000"},
            {"op": "store.select_inputs", "account": 0, "minconf": 0, "syncheight": 1,
             "targets": [6000],
             "rand": "0000000000000000000000000000000000000000000000000000000000000000"},
            {"op": "store.select_inputs", "account": 0, "minconf": 1, "syncheight": 1,
             "targets": [0],
             "rand": "0000000000000000000000000000000000000000000000000000000000000000"},
        ],
    });
    let go = differential(
        &mut o,
        "QK-0781: listed, counted and selected twice",
        &script,
    );
    let t = go[2]["ok"]["hash"].as_str().expect("t's hash").to_owned();
    let listed = |r: &Value| {
        r["ok"]
            .as_array()
            .expect("UnspentOutputs")
            .iter()
            .map(|c| {
                (
                    c["outpoint"]["hash"].as_str().expect("hash").to_owned(),
                    c["block"]["height"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let selected = |r: &Value| {
        let sel = &r["ok"]["selections~r"][0];
        (
            sel["amount"].clone(),
            sel["inputs"]
                .as_array()
                .expect("inputs")
                .iter()
                .map(|i| i["outpoint"]["hash"].as_str().expect("hash").to_owned())
                .collect::<Vec<_>>(),
        )
    };
    let bal = |r: &Value| (r["ok"][0]["spendable"].clone(), r["ok"][0]["total"].clone());
    assert_eq!(
        go[7]["ok"],
        json!({"mined": false, "unmined": true}),
        "{}",
        go[7]
    );
    assert_eq!(listed(&go[8]), vec![(t.clone(), json!(1))], "{}", go[8]);
    // The unmined credit doubles the output.
    assert_eq!(
        listed(&go[10]),
        vec![(t.clone(), json!(-1)), (t.clone(), json!(-1))],
        "{}",
        go[10]
    );
    assert_eq!(bal(&go[11]), (json!(10000), json!(10000)), "{}", go[11]);
    let twice = (json!(10000), vec![t.clone(), t.clone()]);
    assert_eq!(selected(&go[12]), twice, "target 0: {}", go[12]);
    // A 6,000-atom target met by one 5,000-atom output.
    assert_eq!(selected(&go[13]), twice, "target 6000: {}", go[13]);
    // At depth 1 the unmined credit is not walked: once.
    assert_eq!(
        selected(&go[14]),
        (json!(5000), vec![t.clone()]),
        "minconf 1: {}",
        go[14]
    );

    // The wallet's own path does not double it: block 2's credit, added
    // when the block is processed, rewrites the outpoint's unspent row to
    // name block 2, and the rollback moves that credit to the unmined set
    // and deletes the row, so block 1's credit is left without one. (The
    // unmined credit above needs an `AddCredit` without a block after the
    // rollback, which the wallet makes only after `InsertMemPoolTx`, which
    // refuses the transaction, QK-0781.)
    let mut alt = script.clone();
    let ops = alt["ops"].as_array_mut().expect("ops");
    ops[9] = json!({"op": "store.unspent_output_count"});
    ops.insert(
        6,
        json!({"op": "store.add_credit", "tx": "t", "index": 0, "account": 0, "block": "b2"}),
    );
    let go = differential(&mut o, "QK-0781: block 2's credit rolled back", &alt);
    assert_eq!(go[10]["ok"], json!(0), "no unspent row: {}", go[10]);
    assert_eq!(listed(&go[11]), vec![(t.clone(), json!(-1))], "{}", go[11]);
    assert_eq!(bal(&go[12]), (json!(5000), json!(5000)), "{}", go[12]);
    assert_eq!(
        selected(&go[13]),
        (json!(5000), vec![t.clone()]),
        "{}",
        go[13]
    );
}

/// QK-0798 in QK-0781's state, through the wallet session (reproduced):
/// the store sequence of
/// `a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice`
/// (a transaction paying a recorded address of account 0 5,000 atoms,
/// mined in blocks 1 and 2 with its credit at block 1, block 2 rolled
/// back, then an unmined credit of the output), after which
/// `UnspentOutputs` lists the outpoint twice. With no confirmation
/// required, `ReserveOutputsForAmount` takes it twice for a 6,000-atom
/// target and for an amount of 0 (`findEligibleOutputsAmount`'s scan
/// keeps no record of the outpoints it took, wallet/createtx.go:1950-1981
/// at the pin), locking the one outpoint; 10,001 atoms are out of reach;
/// at one confirmation nothing is eligible; `SelectInputs` selects it
/// twice too (QK-0781). Every record, the bytes drawn included, and the
/// final exports are equal; Go's results are pinned.
#[test]
fn a_transaction_mined_twice_and_rolled_back_is_reserved_twice() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let zero = "0000000000000000000000000000000000000000000000000000000000000000";
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0798: reserved twice",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "3737373737373737373737373737373737373737373737373737373737373737",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 3, "branch": 0},
            {"op": "mgr.lock"},
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            // 5
            {"op": "tx.build", "label": "t",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 6000}],
             "outputs": [{"value": 5000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
            {"op": "store.insert_mined_tx", "tx": "t", "block": "b1"},
            {"op": "store.add_credit", "tx": "t", "index": 0, "account": 0, "block": "b1"},
            {"op": "store.insert_mined_tx", "tx": "t", "block": "b2"},
            {"op": "store.rollback", "height": 2},
            {"op": "store.add_credit", "tx": "t", "index": 0, "account": 0},
            {"op": "wallet.open"},
            // 12, 13: 6,000 atoms, and the one outpoint locked.
            {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 6000,
             "minconf": 0, "rand": zero},
            {"op": "wallet.locked_outpoints", "account": "*"},
            {"op": "wallet.reset_locked_outpoints"},
            // 15: every eligible output.
            {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 0,
             "minconf": 0, "rand": zero},
            {"op": "wallet.reset_locked_outpoints"},
            // 17: out of reach; 18: one confirmation.
            {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 10001,
             "minconf": 0, "rand": zero},
            {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 0,
             "minconf": 1, "rand": zero},
            // 19: the store's input source.
            {"op": "wallet.select_inputs", "target": 0, "account": 0, "minconf": 0,
             "rand": zero},
            {"op": "wallet.close"},
        ],
    });
    let go = differential(&mut o, "QK-0798: reserved twice", &script);
    let t = go[5]["ok"]["hash"].as_str().expect("t's hash").to_owned();
    let reserved = |r: &Value| {
        r["ok"]["inputs~r"]
            .as_array()
            .expect("inputs")
            .iter()
            .map(|i| {
                (
                    i["outpoint"]["hash"].as_str().expect("hash").to_owned(),
                    i["outpoint"]["index"].clone(),
                    i["value"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let once = (t.clone(), json!(0), json!(5000));
    let twice = vec![once.clone(), once];
    assert_eq!(reserved(&go[12]), twice, "6,000 atoms: {}", go[12]);
    assert_eq!(
        go[13]["ok"].as_array().map(Vec::len),
        Some(1),
        "one outpoint locked: {}",
        go[13]
    );
    assert_eq!(reserved(&go[15]), twice, "amount 0: {}", go[15]);
    assert_eq!(
        go[17]["err"]["kind"], "InsufficientBalance",
        "10,001 atoms: {}",
        go[17]
    );
    assert_eq!(reserved(&go[18]), vec![], "minconf 1: {}", go[18]);
    let sel = &go[19]["ok"]["selection~r"];
    assert_eq!(sel["amount"], json!(10000), "{}", go[19]);
    assert_eq!(
        sel["inputs"].as_array().map(Vec::len),
        Some(2),
        "{}",
        go[19]
    );
}

/// QK-0095 over QK-0781 (reproduced), the state the transaction tables'
/// consistency check accepts (ADR-0018 BK4, `purse_store::txtables`): `f`
/// pays the wallet and is credited in block 1, `s` spends it, then `f` is
/// recorded and credited again in block 2, which moves the outpoint's
/// unspent row to block 2's credit, and `s` is inserted again, in block 1
/// or in block 2: its debit is overwritten to spend block 2's credit while
/// block 1's still names `s`. The operation-script runner runs the
/// consistency checks after every operation, so each state is held to
/// pass them; every record and the final exports are equal on both sides.
/// (A rollback of block 2 with `s` in it then leaves block 1's credit
/// naming a spender with no debit, the state
/// `every_state_of_go_s_reproduced_defects_passes_the_check` writes; the
/// logical export cannot compare that store with Go's, since it names a
/// credit's spender by the main-chain block at the spender's height,
/// where Go's credit keeps the detached block's hash.)
#[test]
fn a_spender_inserted_again_over_a_twice_credited_funder_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    for spender_block in ["b1", "b2"] {
        let name = format!("QK-0095 over QK-0781, spender in {spender_block}");
        let mut ops = vec![
            json!({"op": "store.extend_main_chain", "label": "b1"}),
            json!({"op": "store.extend_main_chain", "label": "b2"}),
            json!({"op": "tx.build", "label": "f",
             "inputs": [{"prev": {"tx": "5555555555555555555555555555555555555555555555555555555555555555", "index": 0}, "value": 9000}],
             "outputs": [{"value": 5000, "pay": {"acct": 0, "branch": 0, "index": 0}}]}),
            json!({"op": "tx.build", "label": "s",
             "inputs": [{"prev": {"tx": "f", "index": 0}, "value": 5000}],
             "outputs": [{"value": 4000, "pay": {"acct": 0, "branch": 0, "index": 1}}]}),
            json!({"op": "store.insert_mined_tx", "tx": "f", "block": "b1"}),
            json!({"op": "store.add_credit", "tx": "f", "index": 0, "account": 0, "block": "b1"}),
            json!({"op": "store.insert_mined_tx", "tx": "s", "block": spender_block}),
            json!({"op": "store.insert_mined_tx", "tx": "f", "block": "b2"}),
            json!({"op": "store.add_credit", "tx": "f", "index": 0, "account": 0, "block": "b2"}),
            json!({"op": "store.insert_mined_tx", "tx": "s", "block": spender_block}),
        ];
        let queries = ops.len();
        ops.extend([
            json!({"op": "store.tx_details", "tx": "f"}),
            json!({"op": "store.tx_details", "tx": "s"}),
            json!({"op": "store.spender", "outpoint": {"tx": "f", "index": 0}}),
            json!({"op": "store.unspent_output_count"}),
            json!({"op": "store.account_balances", "minconf": 0}),
        ]);
        let script = json!({
            "format": "purse-opscript 1",
            "name": name,
            "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "3838383838383838383838383838383838383838383838383838383838383838",
                      "clock": 1_795_400_000},
            "ops": ops,
        });
        let go = differential(&mut o, &name, &script);
        for (i, r) in go.iter().enumerate().take(queries) {
            assert!(r.get("err").is_none(), "{name}: op {i} failed in Go: {r}");
        }
        let spender = &go[queries + 2];
        assert_eq!(
            spender["ok"],
            json!({"tx": go[3]["ok"]["hash"], "index": 0}),
            "{name}: Go: {spender}"
        );
    }
}

/// The sequence above with `s` in block 2, then block 2 rolled back, a new
/// block at height 2 connected and `s` mined into it: block 1's credit of
/// `f:0` still names `s` at height 2 as its spender, with no debit (the
/// state the consistency check accepts, QK-0095 over QK-0781). Go's credit
/// keeps the detached block's hash beside the height; the store keeps the
/// height alone (ADR-0003: a spender is a debit key, transaction, height
/// and input), as it does for a debit's credit (PARITY.md, transaction
/// store, item (14)). So once a block stands at that height again the two
/// differ: Go's `Spender` of `f:0` looks for `s`'s record in the detached
/// block and fails (kind `IO`, `tx record len 0`), where dcr-purse finds
/// `s` mined at height 2 and answers it; and the logical export names the
/// spender's block as the detached one on Go's side and as the main-chain
/// block at the height on dcr-purse's (with no block there it refuses the
/// store). Every other record is equal, and both sides fail `Spender`
/// alike before `s` is mined again. Go's and dcr-purse's records are
/// pinned (PARITY.md, the entry "`purse-udb` transaction store: a spent
/// credit's spender block"; kept as a recorded divergence: decided,
/// project owner, 2026-11-28).
#[test]
fn a_spender_of_a_detached_block_mined_again_at_its_height_differs_from_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0095 over QK-0781, rolled back and mined again",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "3838383838383838383838383838383838383838383838383838383838383838",
                  "clock": 1_795_400_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "f",
             "inputs": [{"prev": {"tx": "5555555555555555555555555555555555555555555555555555555555555555", "index": 0}, "value": 9000}],
             "outputs": [{"value": 5000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
            {"op": "tx.build", "label": "s",
             "inputs": [{"prev": {"tx": "f", "index": 0}, "value": 5000}],
             "outputs": [{"value": 4000, "pay": {"acct": 0, "branch": 0, "index": 1}}]},
            {"op": "store.insert_mined_tx", "tx": "f", "block": "b1"},
            {"op": "store.add_credit", "tx": "f", "index": 0, "account": 0, "block": "b1"},
            {"op": "store.insert_mined_tx", "tx": "s", "block": "b2"},
            {"op": "store.insert_mined_tx", "tx": "f", "block": "b2"},
            {"op": "store.add_credit", "tx": "f", "index": 0, "account": 0, "block": "b2"},
            {"op": "store.insert_mined_tx", "tx": "s", "block": "b2"},
            // 10, 11: the rollback; Spender fails alike on both sides.
            {"op": "store.rollback", "height": 2},
            {"op": "store.spender", "outpoint": {"tx": "f", "index": 0}},
            // 12, 13: a block at height 2 again, `s` mined into it.
            {"op": "store.extend_main_chain", "label": "b2x"},
            {"op": "store.insert_mined_tx", "tx": "s", "block": "b2x"},
            // 14: the difference; 15 to 17 equal.
            {"op": "store.spender", "outpoint": {"tx": "f", "index": 0}},
            {"op": "store.tx_details", "tx": "s"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.unspent_output_count"},
        ],
    });
    let dir = scratch("detached-spender");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let rs = &rust.results;
    assert_eq!(go.len(), rs.len());
    for (i, (g, r)) in go.iter().zip(rs).enumerate() {
        if i != 14 {
            support::compare::check_record("detached spender", g, r);
        }
    }
    let s = go[3]["ok"]["hash"].clone();
    assert_eq!(go[11]["err"]["kind"], "IO", "{}", go[11]);
    assert_eq!(
        go[14]["err"],
        json!({"kind": "IO", "text": "I/O error: tx record len 0"}),
        "Go: {}",
        go[14]
    );
    assert_eq!(
        rs[14]["ok"],
        json!({"tx": s, "index": 0}),
        "dcr-purse: {}",
        rs[14]
    );
    // The export: f's block-1 credit names the spender's block.
    let spblock = |pe: &str| {
        let f = go[2]["ok"]["hash"].as_str().expect("f").to_owned();
        let line = pe
            .lines()
            .find(|l| l.starts_with(&format!("credit tx={f} height=1 ")))
            .expect("f's block-1 credit")
            .to_owned();
        line.split(' ')
            .find_map(|w| w.strip_prefix("spblock="))
            .expect("spblock")
            .to_owned()
    };
    assert_eq!(
        spblock(&go_pe),
        go[1]["ok"]["hash"],
        "Go: the detached block"
    );
    assert_eq!(
        spblock(&rust.export),
        go[12]["ok"]["hash"],
        "dcr-purse: the block at the height now"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0095 over QK-0781, then the funder's block disapproved and approved
/// again (ADR-0018 BK4: the states the transaction tables' consistency
/// check accepts under an unspent row). Go's `stakeValidate` puts the
/// funder's credit back unchanged, spender included, and writes its
/// unspent row unconditionally (QK-0785's mechanism, reproduced), so the
/// outpoint is unspent while its credit names a spender:
///
/// - `C`: the spender `s` in block 2, block 2 rolled back (block 1's credit
///   of `f:0` names `s` at height 2, which has no debit), then block 1
///   disapproved and approved again: the credit names a spender with no
///   debit;
/// - `D`: `s` in block 1, below its funder, credited in blocks 2 and 3 and
///   inserted again, block 3 rolled back (`s`'s debit names block 3's
///   credit, gone: QK-0101), then block 2 disapproved and approved again:
///   the credit names a spender whose live debit spends the outpoint's
///   credit at another height.
///
/// The operation-script runner runs the consistency checks after every
/// operation, so each state is held to pass them on dcr-purse's side.
/// Every record before the queries is equal, and so is every query but
/// those QK-0734's fix changes (PARITY.md, transaction store, item (23)):
/// the rollback returned `f` to the unmined set beside its lower record,
/// and the approval merges that unmined copy on dcr-purse's side where Go
/// keeps it, so Go reports `f` as unmined and counts its output twice. In
/// the exports, beside that unmined copy on Go's side, the spender's block
/// (`C`, PARITY.md, the entry "`purse-udb` transaction store: a spent
/// credit's spender block") and the debit's credit block (`D`, item (14))
/// are the detached block on Go's side and the block now at that height
/// on dcr-purse's.
#[test]
fn a_funder_s_block_revalidated_over_a_twice_credited_funder_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let setup = json!({"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "3838383838383838383838383838383838383838383838383838383838383838",
                  "clock": 1_795_400_000});
    let build = [
        json!({"op": "tx.build", "label": "f",
         "inputs": [{"prev": {"tx": "5555555555555555555555555555555555555555555555555555555555555555", "index": 0}, "value": 9000}],
         "outputs": [{"value": 5000, "pay": {"acct": 0, "branch": 0, "index": 0}}]}),
        json!({"op": "tx.build", "label": "s",
         "inputs": [{"prev": {"tx": "f", "index": 0}, "value": 5000}],
         "outputs": [{"value": 4000, "pay": {"acct": 0, "branch": 0, "index": 1}}]}),
    ];
    let queries = [
        json!({"op": "store.unspent_output_count"}),
        json!({"op": "store.unspent_outputs"}),
        json!({"op": "store.account_balances", "minconf": 0}),
        json!({"op": "store.tx_details", "tx": "f"}),
        json!({"op": "store.tx_details", "tx": "s"}),
        json!({"op": "store.exists_utxo", "outpoint": {"tx": "f", "index": 0}}),
        json!({"op": "store.spender", "outpoint": {"tx": "f", "index": 0}}),
    ];
    let extend = |label: &str| json!({"op": "store.extend_main_chain", "label": label});
    let ins =
        |tx: &str, block: &str| json!({"op": "store.insert_mined_tx", "tx": tx, "block": block});
    let credit = |block: &str| json!({"op": "store.add_credit", "tx": "f", "index": 0, "account": 0, "block": block});
    let rollback = |height: u32| json!({"op": "store.rollback", "height": height});
    let vote = |label: &str, bits: u16| json!({"op": "store.extend_main_chain", "label": label, "votebits": bits});
    // C: 0 and 1 blocks, 2 and 3 the transactions, 4 to 9 the inserts and
    // credits, 10 the rollback, 11 to 13 block 1 disapproved and approved.
    let mut c = vec![extend("b1"), extend("b2")];
    c.extend(build.iter().cloned());
    c.extend([
        ins("f", "b1"),
        credit("b1"),
        ins("s", "b2"),
        ins("f", "b2"),
        credit("b2"),
        ins("s", "b2"),
        rollback(2),
        vote("b2d", 0),
        rollback(2),
        vote("b2a", 1),
    ]);
    c.extend(queries.iter().cloned());
    // D: 0 to 2 blocks, 3 and 4 the transactions, 5 to 10 the inserts and
    // credits, 11 the rollback, 12 to 14 block 2 disapproved and approved.
    let mut d = vec![extend("b1"), extend("b2"), extend("b3")];
    d.extend(build.iter().cloned());
    d.extend([
        ins("f", "b2"),
        credit("b2"),
        ins("s", "b1"),
        ins("f", "b3"),
        credit("b3"),
        ins("s", "b1"),
        rollback(3),
        vote("b3d", 0),
        rollback(3),
        vote("b3a", 1),
    ]);
    d.extend(queries.iter().cloned());
    // The export line of `kind` for transaction `tx` (`<kind> tx=<tx> ...`,
    // or `utx hash=<tx> ...`), and one field of it.
    let line = |pe: &str, start: &str| pe.lines().find(|l| l.starts_with(start)).map(str::to_owned);
    let field = |l: &str, key: &str| {
        l.split(' ')
            .find_map(|w| w.strip_prefix(&format!("{key}=")).map(str::to_owned))
            .unwrap_or_else(|| panic!("{key} in {l}"))
    };
    for (name, ops, first_query, funder_height) in [("C", c, 14, 1), ("D", d, 15, 2)] {
        let script = json!({"format": "purse-opscript 1",
            "name": format!("QK-0095 over QK-0781, the funder's block revalidated ({name})"),
            "setup": setup, "ops": ops});
        let dir = scratch("revalidated-funder");
        let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
        let rust = runner::run(&script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{name}: Rust runner: {e}"));
        let rs = &rust.results;
        assert_eq!(go.len(), rs.len(), "{name}");
        let f_index = if name == "C" { 2 } else { 3 };
        let f = go[f_index]["ok"]["hash"].as_str().expect("f").to_owned();
        // The queries QK-0734's merge changes: `C` the details of `f`;
        // `D` also the unspent outputs and the balance.
        let merged: &[usize] = if name == "C" {
            &[first_query + 3]
        } else {
            &[first_query + 1, first_query + 2, first_query + 3]
        };
        for (i, (g, r)) in go.iter().zip(rs).enumerate() {
            if !merged.contains(&i) {
                support::compare::check_record(&format!("{name}: op {i}"), g, r);
            }
        }
        // One unspent row on both sides, the output a UTXO.
        assert_eq!(
            rs[first_query]["ok"],
            json!(1),
            "{name}: {}",
            rs[first_query]
        );
        assert_eq!(rs[first_query + 5]["ok"], json!(true), "{name}");
        // The details of `f`: Go's unmined copy, dcr-purse's record at the
        // funder's block.
        let details = first_query + 3;
        assert_eq!(
            go[details]["ok"]["height"],
            json!(-1),
            "{name}: Go: {}",
            go[details]
        );
        assert_eq!(
            rs[details]["ok"]["height"],
            json!(funder_height),
            "{name}: dcr-purse: {}",
            rs[details]
        );
        if name == "D" {
            let outs = |v: &Value| v["ok"].as_array().map(Vec::len);
            assert_eq!(
                outs(&go[first_query + 1]),
                Some(2),
                "D: Go: {}",
                go[first_query + 1]
            );
            assert_eq!(
                outs(&rs[first_query + 1]),
                Some(1),
                "D: dcr-purse: {}",
                rs[first_query + 1]
            );
            let total = |v: &Value| v["ok"][0]["total"].clone();
            assert_eq!(total(&go[first_query + 2]), json!(10_000), "D: Go");
            assert_eq!(total(&rs[first_query + 2]), json!(5000), "D: dcr-purse");
        }
        // The exports: Go's unmined copy of `f`, which dcr-purse merged.
        let utx = format!("utx hash={f} ");
        assert!(
            line(&go_pe, &utx).is_some(),
            "{name}: Go keeps the unmined copy"
        );
        assert!(
            line(&rust.export, &utx).is_none(),
            "{name}: dcr-purse merged it"
        );
        // The funder's credit, unspent and naming `s` on both sides.
        let fc = format!("credit tx={f} height={funder_height} ");
        let (gc, rc) = (
            line(&go_pe, &fc).expect("Go"),
            line(&rust.export, &fc).expect("Rust"),
        );
        for l in [&gc, &rc] {
            assert_eq!(
                (field(l, "spent"), field(l, "sptx"), field(l, "utxo")),
                (
                    "1".to_owned(),
                    go[f_index + 1]["ok"]["hash"]
                        .as_str()
                        .expect("s")
                        .to_owned(),
                    "1".to_owned()
                ),
                "{name}: {l}"
            );
        }
        let detached = |i: usize| go[i]["ok"]["hash"].as_str().expect("block").to_owned();
        let now = |i: usize| rs[i]["ok"]["hash"].as_str().expect("block").to_owned();
        if name == "C" {
            // The spender's block: b2 detached on Go's side, b2a on ours.
            assert_eq!(field(&gc, "spblock"), detached(1), "C: Go");
            assert_eq!(field(&rc, "spblock"), now(13), "C: dcr-purse");
        } else {
            // `s`'s debit names block 3's credit: b3 detached on Go's side,
            // b3a on ours.
            let s = go[4]["ok"]["hash"].as_str().expect("s").to_owned();
            let dl = format!("debit tx={s} height=1 ");
            let (gd, rd) = (
                line(&go_pe, &dl).expect("Go"),
                line(&rust.export, &dl).expect("Rust"),
            );
            assert_eq!(
                (field(&gd, "crtx"), field(&gd, "crheight")),
                (f.clone(), "3".to_owned())
            );
            assert_eq!(field(&gd, "crblock"), detached(2), "D: Go");
            assert_eq!(field(&rd, "crblock"), now(14), "D: dcr-purse");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A group member whose operation returns an error where Go panics may
/// not tolerate that error's kind: Go never tolerates a panic, so its
/// group ends at the member and rolls back, where a Rust group tolerating
/// the stand-in error would go on (PARITY.md, `purse-udb` transaction
/// store, item (2)). The Rust runner refuses such a script as a script
/// fault, for each operation and kind it lists; Go's run of the first
/// shows the group it would end. The refusal needs no oracle; Go's side
/// runs when one is available.
#[test]
fn a_group_member_may_not_tolerate_a_panic_stand_in() {
    let script = |member: Value| {
        json!({
            "format": "purse-opscript 1",
            "name": "tolerated panic stand-in",
            "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b",
                      "clock": 1_795_300_000},
            "ops": [
                {"op": "store.extend_main_chain", "label": "b1"},
                {"op": "update", "ops": [
                    {"op": "store.extend_main_chain", "label": "b2"},
                    member,
                    {"op": "store.extend_main_chain", "label": "b3"},
                ]},
                {"op": "store.main_chain_tip"},
            ],
        })
    };
    let rollback = json!({"op": "store.rollback", "height": 9, "tolerate": ["Invalid"]});
    for (member, kind) in [
        (rollback.clone(), "Invalid"),
        (
            json!({"op": "store.rollback", "height": 9, "tolerate": ["NotExist", "IO"]}),
            "IO",
        ),
        (
            json!({"op": "store.get_main_chain_block_hashes", "start": "b1", "inclusive": true, "count": 3, "tolerate": ["Invalid"]}),
            "Invalid",
        ),
        (
            json!({"op": "store.main_chain_tip", "tolerate": ["IO"]}),
            "IO",
        ),
    ] {
        let dir = scratch("tolerate");
        let err = runner::run(&script(member.clone()), &dir.join("rust"))
            .expect_err("the Rust runner refuses the script");
        assert!(
            err.contains("never tolerates a panic") && err.contains(&format!("tolerate: {kind} ")),
            "{member}: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    // A kind no stand-in takes is accepted on the same operation: the
    // group runs, the member's error ending it.
    let dir = scratch("tolerate");
    let ok = json!({"op": "store.rollback", "height": 9, "tolerate": ["NotExist"]});
    let rust = runner::run(&script(ok), &dir.join("rust")).expect("Rust runner");
    assert_eq!(rust.results[1]["ops"].as_array().map(Vec::len), Some(2));
    let _ = std::fs::remove_dir_all(&dir);

    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let dir = scratch("tolerate");
    let (go, _) = go_run(&mut o, &script(rollback), &dir.join("go"));
    let members = go[1]["ops"].as_array().cloned().unwrap_or_default();
    assert_eq!(members.len(), 2, "Go's group ends at the panic: {}", go[1]);
    assert_eq!(members[1]["err"]["kind"], "Panic", "{}", go[1]);
    assert_eq!(members[1].get("tolerated"), None, "{}", go[1]);
    assert_eq!(go[2]["ok"]["height"], 1, "rolled back to b1: {}", go[2]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0082, fixed under ADR-0012 Rule 7 (PARITY.md, `purse-udb`): when a
/// block whose regular transactions hold a wallet spend chain (A paying
/// the wallet, B spending A's credit, A recorded first) is stake
/// invalidated, Go moves A's spent credit to the invalidated table and then
/// restores an unspent entry for it from B's debit, an entry whose credit
/// is in no live table: its unspent count is one more and `AccountBalances`
/// fails with `IO` until the block is validated again. dcr-purse restores
/// no unspent entry for a credit that is not live. Both sides are shown;
/// every other record is equal, and once the block is validated again the
/// records and the final exports are equal.
#[test]
fn a_same_block_spend_chain_invalidated_leaves_no_dangling_unspent() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let pay = |i: u32| json!({"acct": 0, "branch": 0, "index": i});
    let script = json!({
        "format": "purse-opscript 1",
        "name": "same-block spend chain invalidated",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": pay(0)}]},
            {"op": "tx.build", "label": "b",
             "inputs": [{"prev": {"tx": "a", "index": 0}, "value": 900}],
             "outputs": [{"value": 800, "pay": pay(1)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b2"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b2"},
            {"op": "store.insert_mined_tx", "tx": "b", "block": "b2"},
            {"op": "store.add_credit", "tx": "b", "index": 0, "account": 0, "block": "b2"},
            {"op": "store.extend_main_chain", "label": "b3", "votebits": 0},
            {"op": "store.unspent_output_count"},
            {"op": "store.account_balances", "minconf": 1},
            {"op": "store.tx_details", "tx": "a"},
            {"op": "store.tx_details", "tx": "b"},
            {"op": "store.rollback", "height": 3},
            {"op": "store.extend_main_chain", "label": "b3x", "votebits": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.account_balances", "minconf": 1},
            {"op": "store.tx_details", "tx": "a"},
            {"op": "store.tx_details", "tx": "b"},
        ],
    });
    let dir = scratch("qk0082");
    let (go, go_pe) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len());
    // The invalidated state: Go's dangling entry.
    assert_eq!(go[9]["ok"], json!(1), "Go: {}", go[9]);
    assert_eq!(rust.results[9]["ok"], json!(0), "Rust: {}", rust.results[9]);
    assert_eq!(go[10]["err"]["kind"], "IO", "Go: {}", go[10]);
    assert!(
        go[10]["err"]["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("missing credit for unspent output")),
        "Go: {}",
        go[10]
    );
    assert_eq!(
        rust.results[10]["ok"],
        json!([]),
        "Rust: {}",
        rust.results[10]
    );
    for (i, (g, r)) in go.iter().zip(&rust.results).enumerate() {
        if i != 9 && i != 10 {
            support::compare::check_record("QK-0082", g, r);
        }
    }
    // Validated again: the same rows on both sides.
    assert_eq!(go[15]["ok"], json!(1), "Go: {}", go[15]);
    support::compare::compare_exports("QK-0082", &go_pe, &rust.export);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `AddCredit` where Go writes a credit the store's key cannot hold
/// (PARITY.md, `purse-udb`): a block meta naming a block that is not the
/// main-chain block at its height (Go reads no header for a transaction
/// that is not regular, and keys the credit by the hash given), and a block
/// in which the transaction is not recorded. Go records both and answers
/// nil; dcr-purse refuses with `Invalid` and writes nothing. Records before
/// the divergence are equal.
#[test]
fn credits_off_the_main_chain_or_without_a_record_are_refused() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let pay = |i: u32| json!({"acct": 0, "branch": 0, "index": i});
    let script = json!({
        "format": "purse-opscript 1",
        "name": "credits Go keys off the main chain",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "k",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1100}],
             "outputs": [{"value": 1000, "pay": pay(0), "tag": "sstx"},
                         {"value": 0, "commitment": {"pay": pay(1), "amount": 1100}},
                         {"value": 0, "pay": pay(2), "tag": "sstxchange"}]},
            {"op": "store.insert_mined_tx", "tx": "k", "block": "b2"},
            // A ticket's credit keyed by a block hash that is no block.
            {"op": "store.add_credit", "tx": "k", "index": 0, "account": 0,
             "block": {"hash": "2222222222222222222222222222222222222222222222222222222222222222",
                       "height": 2, "time": 0, "votebits": 1}},
            // A ticket's credit in a main-chain block that has no record of it.
            {"op": "store.add_credit", "tx": "k", "index": 2, "account": 0, "block": "b1"},
        ],
    });
    let dir = scratch("offchain");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    for (g, r) in go.iter().zip(&rust.results).take(4) {
        support::compare::check_record("off-chain credits", g, r);
    }
    for i in [4, 5] {
        assert_eq!(go[i]["ok"], Value::Null, "Go writes it: {}", go[i]);
        assert!(go[i].get("err").is_none(), "Go: {}", go[i]);
        assert_eq!(
            rust.results[i]["err"]["kind"], "Invalid",
            "Rust: {}",
            rust.results[i]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0782, a consequence of QK-0081's decided divergence (ADR-0003
/// Decision item 5, PARITY.md, `purse-udb`): a credit invalidated with its
/// block is left by Go's `Rollback` under the block's hash; once the same
/// block is connected again, the transaction mined in it again, and the
/// block disapproved and then approved, Go's stake validation brings the
/// old credit back with an unspent entry. dcr-purse deleted the row at the
/// rollback, so the transaction comes back without a credit. Every record
/// before the revival is equal; after it, both sides are shown.
#[test]
fn invalidated_credits_of_a_detached_block_do_not_come_back() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "invalidated credits of a detached block",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b2"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b2"},
            // b2 disapproved: a's credit moves to the invalidated table.
            {"op": "store.extend_main_chain", "label": "b3", "votebits": 0},
            // b2 and b3 detached: Go leaves the invalidated credit.
            {"op": "store.rollback", "height": 2},
            {"op": "store.unspent_output_count"},
            // The same b2 again, a mined in it again, b2 disapproved again.
            {"op": "store.extend_main_chain", "again": "b2"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b2"},
            {"op": "store.extend_main_chain", "label": "b3x", "votebits": 0},
            {"op": "store.tx_details", "tx": "a"},
            // b2 approved: Go's stake validation revives the old credit.
            {"op": "store.rollback", "height": 3},
            {"op": "store.extend_main_chain", "label": "b3y", "votebits": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.account_balances", "minconf": 1},
            {"op": "store.tx_details", "tx": "a"},
        ],
    });
    let dir = scratch("qk0782");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len());
    for (g, r) in go.iter().zip(&rust.results).take(14) {
        support::compare::check_record("QK-0782", g, r);
    }
    assert_eq!(go[7]["ok"], json!(0), "Go: {}", go[7]);
    assert_eq!(go[13]["ok"]["height"], json!(3), "Go: {}", go[13]);
    // The revived credit: an unspent output, a balance and a credit in
    // Go's details; none here.
    assert_eq!(go[14]["ok"], json!(1), "Go: {}", go[14]);
    assert_eq!(
        rust.results[14]["ok"],
        json!(0),
        "Rust: {}",
        rust.results[14]
    );
    assert_eq!(go[15]["ok"][0]["total"], json!(900), "Go: {}", go[15]);
    assert_eq!(
        rust.results[15]["ok"],
        json!([]),
        "Rust: {}",
        rust.results[15]
    );
    let credits = |v: &Value| v["ok"]["credits"].as_array().map_or(0, Vec::len);
    assert_eq!(credits(&go[16]), 1, "Go: {}", go[16]);
    assert_eq!(credits(&rust.results[16]), 0, "Rust: {}", rust.results[16]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0101 (PARITY.md, `purse-udb`, item (14); the refusal kept, decided by
/// the project owner on 2026-11-24, crate `txstore`, choice 8): a spender
/// recorded in a block below
/// its funding transaction's, the one way to a debit whose credit is not
/// recorded. Rolling back the funding block leaves the debit naming a
/// deleted credit; rolling back the spender's block then fails on both
/// sides with `IO` "missing credit", whose 72-byte key holds Go's block
/// hash of the credit and here the main-chain block's at its height, zero
/// with none (the store's debit keeps the credit's height, not its block's
/// hash). Disapproving the spender's block makes Go restore an unspent
/// entry for the missing credit, which dcr-purse does not (QK-0082's
/// rule); approving it again makes Go write a zero-amount spent credit,
/// where dcr-purse refuses the extension with `IO` and writes nothing.
/// Every other record up to that refusal is equal.
#[test]
fn a_spender_below_its_funder_is_refused_where_go_fabricates_a_credit() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let pay = |i: u32| json!({"acct": 0, "branch": 0, "index": i});
    let script = json!({
        "format": "purse-opscript 1",
        "name": "a spender below its funder",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": pay(0)}]},
            {"op": "tx.build", "label": "b",
             "inputs": [{"prev": {"tx": "a", "index": 0}, "value": 900}],
             "outputs": [{"value": 800, "pay": pay(1)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b2"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b2"},
            // b spends a's credit from the block below a's.
            {"op": "store.insert_mined_tx", "tx": "b", "block": "b1"},
            {"op": "store.add_credit", "tx": "b", "index": 0, "account": 0, "block": "b1"},
            // a's block detached: b's debit names a deleted credit.
            {"op": "store.rollback", "height": 2},
            {"op": "store.unspent_output_count"},
            {"op": "store.tx_details", "tx": "b"},
            // 11: the missing credit.
            {"op": "store.rollback", "height": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.tx_details", "tx": "b"},
            // 14: b1 disapproved; 16, 19, 20: Go's unspent entry without a
            // credit.
            {"op": "store.extend_main_chain", "label": "b2x", "votebits": 0},
            {"op": "store.extend_main_chain", "label": "b3x", "votebits": 0},
            {"op": "store.unspent_output_count"},
            // 21: b1 approved again: Go fabricates, dcr-purse refuses.
            {"op": "store.rollback", "height": 2},
            {"op": "store.tx_details", "tx": "b"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.unspent_output_count"},
            {"op": "store.extend_main_chain", "label": "b2y", "votebits": 1},
            {"op": "store.unspent_output_count"},
            // A disapproving block (at height 2 here, 3 in Go), so that
            // dcr-purse's export, which names a credit's block by the main
            // chain at its height, can write b's dangling debit.
            {"op": "store.extend_main_chain", "label": "b2z", "votebits": 0},
        ],
    });
    let dir = scratch("qk0101");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len());
    for (i, (g, r)) in go.iter().zip(&rust.results).enumerate().take(21) {
        if ![11, 16, 19, 20].contains(&i) {
            support::compare::check_record("QK-0101", g, r);
        }
    }
    // The missing credit: Go's text, but for the block hash in the key.
    let mut b2 = purse_testutil::unhex(go[1]["ok"]["hash"].as_str().expect("hash"));
    b2.reverse();
    let b2 = hex(&b2);
    let go_text = go[11]["err"]["text"].as_str().expect("Go: IO");
    assert_eq!(go[11]["err"]["kind"], "IO", "Go: {}", go[11]);
    assert!(
        go_text.contains("missing credit") && go_text.contains(&b2),
        "Go: {}",
        go[11]
    );
    assert_eq!(
        rust.results[11]["err"]["kind"], "IO",
        "Rust: {}",
        rust.results[11]
    );
    assert_eq!(
        rust.results[11]["err"]["text"].as_str(),
        Some(go_text.replace(&b2, &"0".repeat(64)).as_str()),
        "Rust: {}",
        rust.results[11]
    );
    // Disapproved: Go's unspent entry for the missing credit, which its
    // balance query then fails on; here a's unmined credit alone.
    assert_eq!(
        (&go[16]["ok"], &rust.results[16]["ok"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(go[19]["err"]["kind"], "IO", "Go: {}", go[19]);
    assert!(
        go[19]["err"]["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("missing credit for unspent output")),
        "Go: {}",
        go[19]
    );
    assert_eq!(
        rust.results[19]["ok"][0]["total"],
        json!(900),
        "Rust: {}",
        rust.results[19]
    );
    assert_eq!(
        (&go[20]["ok"], &rust.results[20]["ok"]),
        (&json!(1), &json!(0))
    );
    // Approved: Go's zero-amount credit, dcr-purse's refusal.
    assert_eq!(go[21]["ok"]["height"], json!(2), "Go: {}", go[21]);
    assert_eq!(
        rust.results[21]["err"]["kind"], "IO",
        "Rust: {}",
        rust.results[21]
    );
    assert!(
        rust.results[21]["err"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("stake validation") && t.ends_with("which is not recorded")),
        "Rust: {}",
        rust.results[21]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// QK-0734 (fixed under ADR-0012 Rule 7, decided by the project owner on
/// 2026-11-24, crate `txstore`, choice 10) and QK-0736 (reproduced): a
/// transaction mined in block 3, whose block 4 disapproves block 3, keeps
/// its mined record, so `InsertMemPoolTx` refuses it as already mined on
/// both sides (QK-0736); mined again in block 5 and its credit added
/// there, then blocks 4 and 5 rolled back and block 3 approved by another
/// block 4. Go keeps the transaction unmined (from block 5) and mined
/// (block 3's revalidated record) at once: its one output is an unspent
/// output and an unmined credit, `UnspentOutputs` lists it twice, both
/// times as unmined, `AccountBalances` counts it twice, and
/// `SelectInputs` selects it twice, one 900-atom output reported as 1,800.
/// dcr-purse's stake validation drops the unmined copy (PARITY.md,
/// `purse-udb`): the output is listed, counted and selected once, from
/// block 3, and the transaction is mined only. Every record up to the
/// approval is equal; after it, Go's state is pinned beside dcr-purse's.
#[test]
fn a_revalidated_transaction_drops_its_unmined_copy() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734: revalidated and unmined",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            // 6: b3 disapproved; 7: a keeps its mined record (QK-0736).
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.insert_mem_pool_tx", "tx": "a"},
            // a mined again in b5, its credit added there.
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b5"},
            {"op": "store.account_balances", "minconf": 0},
            // 12: b4 and b5 detached (a unmined again); 13: b3 approved.
            {"op": "store.rollback", "height": 4},
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.account_balances", "minconf": 1},
            {"op": "store.exists_tx_mined_or_unmined", "tx": "a"},
            {"op": "store.insert_mem_pool_tx", "tx": "a"},
            {"op": "store.select_inputs", "account": 0, "minconf": 0, "syncheight": 4,
             "targets": [0],
             "rand": "3434343434343434343434343434343434343434343434343434343434343434"},
            {"op": "store.unmined_tx_hashes"},
            {"op": "store.spender", "outpoint": {"tx": "a", "index": 0}},
        ],
    });
    let dir = scratch("qk0734");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    let rs = &rust.results;
    assert_eq!(go.len(), rs.len());
    for (g, r) in go.iter().zip(rs).take(14) {
        support::compare::check_record("QK-0734", g, r);
    }
    let a = go[3]["ok"]["hash"].as_str().expect("a's hash").to_owned();
    let exist = |r: &Value| {
        r["err"]["kind"] == "Exist"
            && r["err"]["text"]
                .as_str()
                .is_some_and(|t| t.ends_with("transaction already exists mined"))
    };
    // QK-0736, both sides, before and after the approval.
    assert!(exist(&go[7]), "QK-0736: {}", go[7]);
    assert!(exist(&go[19]) && exist(&rs[19]), "{} {}", go[19], rs[19]);
    // One unspent row on both sides.
    assert_eq!((&go[14]["ok"], &rs[14]["ok"]), (&json!(1), &json!(1)));
    // Go: the outpoint twice, as unmined; dcr-purse: once, from block 3.
    let outs = go[15]["ok"].as_array().expect("UnspentOutputs");
    assert_eq!(outs.len(), 2, "Go: the outpoint twice: {}", go[15]);
    for out in outs {
        assert_eq!(out["outpoint"], outs[0]["outpoint"], "{}", go[15]);
        assert_eq!(out["block"]["height"], json!(-1), "as unmined: {}", go[15]);
    }
    let routs = rs[15]["ok"].as_array().expect("UnspentOutputs");
    assert_eq!(routs.len(), 1, "Rust: once: {}", rs[15]);
    assert_eq!(routs[0]["outpoint"], outs[0]["outpoint"]);
    assert_eq!(routs[0]["block"]["height"], json!(3), "Rust: {}", rs[15]);
    let bal = |v: &Vec<Value>, i: usize, field: &str| v[i]["ok"][0][field].clone();
    assert_eq!(
        (bal(&go, 16, "spendable"), bal(&go, 16, "total")),
        (json!(1800), json!(1800)),
        "Go, minconf 0: {}",
        go[16]
    );
    assert_eq!(
        (bal(rs, 16, "spendable"), bal(rs, 16, "total")),
        (json!(900), json!(900)),
        "Rust, minconf 0: {}",
        rs[16]
    );
    assert_eq!(
        (
            bal(&go, 17, "spendable"),
            bal(&go, 17, "unconfirmed"),
            bal(&go, 17, "total")
        ),
        (json!(900), json!(900), json!(1800)),
        "Go, minconf 1: {}",
        go[17]
    );
    assert_eq!(
        (
            bal(rs, 17, "spendable"),
            bal(rs, 17, "unconfirmed"),
            bal(rs, 17, "total")
        ),
        (json!(900), json!(0), json!(900)),
        "Rust, minconf 1: {}",
        rs[17]
    );
    assert_eq!(go[18]["ok"], json!({"mined": false, "unmined": true}));
    assert_eq!(rs[18]["ok"], json!({"mined": true, "unmined": false}));
    // Go selects the one output twice; dcr-purse once.
    let selected = |v: &Value| {
        let sel = &v["ok"]["selections~r"][0];
        (
            sel["amount"].clone(),
            sel["inputs"]
                .as_array()
                .expect("inputs")
                .iter()
                .map(|i| i["outpoint"]["hash"].as_str().expect("hash").to_owned())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        selected(&go[20]),
        (json!(1800), vec![a.clone(), a.clone()]),
        "Go: {}",
        go[20]
    );
    assert_eq!(
        selected(&rs[20]),
        (json!(900), vec![a.clone()]),
        "Rust: {}",
        rs[20]
    );
    assert_eq!(go[21]["ok"], json!([a]), "Go: unmined: {}", go[21]);
    assert_eq!(rs[21]["ok"], json!([]), "Rust: {}", rs[21]);
    // The output is unspent on both sides.
    for r in [&go[22], &rs[22]] {
        assert_eq!(r["err"]["kind"], "NotExist", "{r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The export records of `pe` whose line starts with `prefix`, in order.
fn export_lines(pe: &str, prefix: &str) -> Vec<String> {
    pe.lines()
        .filter(|l| l.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

/// Runs `script` on both sides, compares the records whose indices are in
/// `equal` and returns Go's records and export with dcr-purse's.
fn qk0734_run(
    o: &mut purse_testutil::Oracle,
    what: &str,
    script: &Value,
    equal: impl IntoIterator<Item = usize>,
) -> (Vec<Value>, String, Vec<Value>, String) {
    let dir = scratch("qk0734fix");
    let (go, go_pe) = go_run(o, script, &dir.join("go"));
    let rust = runner::run(script, &dir.join("rust")).expect("Rust runner");
    assert_eq!(go.len(), rust.results.len(), "{what}: record count");
    for i in equal {
        support::compare::check_record(&format!("{what}, record {i}"), &go[i], &rust.results[i]);
    }
    let _ = std::fs::remove_dir_all(&dir);
    (go, go_pe, rust.results, rust.export)
}

/// QK-0734's fix (ADR-0012 Rule 7; PARITY.md, `purse-udb`, item (23))
/// merges the unmined copy into the revalidated record as `moveMinedTx`
/// merges an unmined transaction into its block, including the rows only
/// the copy holds. Five sequences, each with every record up to the
/// approval equal and Go's state pinned beside dcr-purse's after it:
///
/// 1. The input's output becomes a wallet credit only after the first
///    mining (`AddCredit` while block 3 is disapproved), so only the second
///    mining debits it. Go keeps the unmined-inputs entry, so the output is
///    neither listed nor selected while the doubled output is; dcr-purse
///    debits it at block 3 (without that, it would list and select it as
///    unspent while the mined record spends it). Once block 3 is detached
///    again, both sides hold the same records.
/// 2. An output credited only by the second mining: Go keeps it as an
///    unmined credit; dcr-purse moves it into a mined credit at block 3.
/// 3. A multisig output of the transaction: `Rollback` of block 5 clears
///    the record naming block 3, which it does not detach, on both sides
///    (QK-0789); dcr-purse marks it mined in block 3 again at the approval
///    (the re-marking kept: decided, project owner, 2026-11-25, crate
///    `txstore`, choice 13), Go leaves it unmined.
/// 4. A multisig output the transaction spends: `Rollback` restores the
///    second mining's debit and marks the record unspent on both sides
///    (QK-0786); dcr-purse marks it spent again at the approval, Go lists it
///    as unspent while it holds the transaction as unmined.
/// 5. The unmined copy marked unpublished, and two inputs, one of which an
///    unmined double spend recorded after the copy names in the
///    unmined-inputs index: dcr-purse deletes the mark and the entry naming
///    the transaction and keeps the other transaction's (the narrow reading
///    of `moveMinedTx`, which deletes the entry whichever transaction it
///    names: decided, project owner, 2026-11-25, crate `txstore`, choice
///    14), Go keeps both entries and the mark.
#[test]
fn a_revalidated_transaction_merges_what_only_its_unmined_copy_holds() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let setup = json!({"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                       "pubpass": "public", "privpass": "private",
                       "rand": "2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a",
                       "clock": 1_795_300_000});
    let pay = |i: u32| json!({"acct": 0, "branch": 0, "index": i});
    let bal = |v: &Value, field: &str| v["ok"][0][field].clone();
    let hashes = |v: &Value| -> Vec<(String, i64)> {
        v["ok"]
            .as_array()
            .expect("outputs")
            .iter()
            .map(|o| {
                (
                    o["outpoint"]["hash"].as_str().expect("hash").to_owned(),
                    o["block"]["height"].as_i64().expect("height"),
                )
            })
            .collect()
    };
    let selected = |v: &Value| {
        let sel = &v["ok"]["selections~r"][0];
        (
            sel["amount"].clone(),
            sel["inputs"]
                .as_array()
                .expect("inputs")
                .iter()
                .map(|i| i["outpoint"]["hash"].as_str().expect("hash").to_owned())
                .collect::<BTreeSet<_>>(),
        )
    };

    // 1. An input debited only by the second mining.
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734 fix: an input debited only by the second mining",
        "setup": setup,
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "p",
             "inputs": [{"prev": {"tx": "2222222222222222222222222222222222222222222222222222222222222222", "index": 0}, "value": 3000}],
             "outputs": [{"value": 2500, "pay": pay(2)}]},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "p", "index": 0}, "value": 2500}],
             "outputs": [{"value": 900, "pay": pay(0)}]},
            {"op": "store.insert_mined_tx", "tx": "p", "block": "b2"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            // 8: b3 disapproved; 9: p:0 credited only now.
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.add_credit", "tx": "p", "index": 0, "account": 0, "block": "b2"},
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b5"},
            // 13: b4 and b5 detached; 16: b3 approved.
            {"op": "store.rollback", "height": 4},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.select_inputs", "account": 0, "minconf": 1, "syncheight": 4,
             "targets": [0],
             "rand": "3434343434343434343434343434343434343434343434343434343434343434"},
            {"op": "store.spender", "outpoint": {"tx": "p", "index": 0}},
            {"op": "store.tx_details", "tx": "p"},
            // 22: b3 detached again: both sides alike from here.
            {"op": "store.rollback", "height": 3},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.spender", "outpoint": {"tx": "p", "index": 0}},
            {"op": "store.unmined_tx_hashes"},
        ],
    });
    let n = script["ops"].as_array().map_or(0, Vec::len);
    let (go, go_pe, rs, rs_pe) =
        qk0734_run(&mut o, "QK-0734 fix, input", &script, (0..17).chain(21..n));
    let a = go[4]["ok"]["hash"].as_str().expect("a").to_owned();
    assert_eq!(hashes(&go[17]), vec![(a.clone(), -1), (a.clone(), -1)]);
    assert_eq!(hashes(&rs[17]), vec![(a.clone(), 3)], "Rust: {}", rs[17]);
    assert_eq!(bal(&go[18], "spendable"), json!(1800), "Go: {}", go[18]);
    assert_eq!(bal(&rs[18], "spendable"), json!(900), "Rust: {}", rs[18]);
    for r in [&go[19], &rs[19]] {
        assert_eq!(
            selected(r),
            (json!(900), BTreeSet::from([a.clone()])),
            "{r}"
        );
    }
    // p:0 is spent by input 0 of a: unmined in Go, mined in block 3 here.
    for r in [&go[20], &rs[20]] {
        assert_eq!(r["ok"]["tx"], json!(a), "{r}");
        assert_eq!(r["ok"]["index"], json!(0), "{r}");
    }
    // `TxDetails` of p reports its credit spent on both sides (Go's
    // `Rollback` leaves the credit's spent flag; record 21 is compared).
    assert_eq!(
        rs[21]["ok"]["credits"][0]["spent"],
        json!(true),
        "{}",
        rs[21]
    );
    // After the second rollback both stores hold the same records.
    support::compare::compare_exports("QK-0734 fix, input", &go_pe, &rs_pe);
    assert_eq!(hashes(&rs[23]), vec![(a.clone(), -1)], "{}", rs[23]);

    // 2. An output credited only by the second mining.
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734 fix: an output credited only by the second mining",
        "setup": setup,
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 2000}],
             "outputs": [{"value": 900, "pay": pay(0)}, {"value": 500, "pay": pay(1)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 1, "account": 0, "block": "b5"},
            // 11: b4 and b5 detached; 13: b3 approved.
            {"op": "store.rollback", "height": 4},
            {"op": "store.unspent_outputs"},
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.exists_tx_mined_or_unmined", "tx": "a"},
            {"op": "store.insert_mem_pool_tx", "tx": "a"},
            {"op": "store.add_credit", "tx": "a", "index": 1, "account": 0},
            {"op": "store.tx_details", "tx": "a"},
            {"op": "store.extend_main_chain", "label": "b5x"},
            {"op": "store.account_balances", "minconf": 1},
            // 22: b3 and above detached: both sides alike from here.
            {"op": "store.rollback", "height": 3},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
        ],
    });
    let n = script["ops"].as_array().map_or(0, Vec::len);
    let (go, go_pe, rs, rs_pe) = qk0734_run(
        &mut o,
        "QK-0734 fix, output",
        &script,
        (0..14).chain([17]).chain(22..n),
    );
    let a = go[3]["ok"]["hash"].as_str().expect("a").to_owned();
    assert_eq!(
        hashes(&go[14]),
        vec![(a.clone(), -1), (a.clone(), -1), (a.clone(), -1)],
        "Go: a:0 twice and a:1: {}",
        go[14]
    );
    assert_eq!(
        hashes(&rs[14]),
        vec![(a.clone(), 3), (a.clone(), 3)],
        "Rust: a:0 and a:1 from block 3: {}",
        rs[14]
    );
    assert_eq!(bal(&go[15], "spendable"), json!(2300), "Go: {}", go[15]);
    assert_eq!(bal(&rs[15], "spendable"), json!(1400), "Rust: {}", rs[15]);
    assert_eq!(go[16]["ok"], json!({"mined": false, "unmined": true}));
    assert_eq!(rs[16]["ok"], json!({"mined": true, "unmined": false}));
    // Go adds the unmined credit again; here there is no unmined copy.
    assert!(go[18].get("err").is_none(), "Go: {}", go[18]);
    assert_eq!(rs[18]["err"]["kind"], "Invalid", "Rust: {}", rs[18]);
    let credits = |v: &Value| {
        v["ok"]["credits"]
            .as_array()
            .expect("credits")
            .iter()
            .map(|c| c["index"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        credits(&rs[19]),
        vec![json!(0), json!(1)],
        "Rust: {}",
        rs[19]
    );
    assert_eq!(bal(&rs[21], "spendable"), json!(1400), "Rust: {}", rs[21]);
    support::compare::compare_exports("QK-0734 fix, output", &go_pe, &rs_pe);

    // 3. and 4. Multisig records.
    let ms1 = format!(
        "5121{}21{}52ae",
        "02".to_owned() + &"11".repeat(32),
        "03".to_owned() + &"22".repeat(32)
    );
    let zero = "0".repeat(64);
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734 fix: the transaction's multisig output",
        "setup": setup,
        "ops": [
            {"op": "mgr.import_script", "script": ms1, "label": "ms1"},
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": {"ref": "ms1"}}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 2_147_483_647, "block": "b3"},
            {"op": "store.add_multisig_out", "tx": "a", "index": 0, "block": "b3"},
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 2_147_483_647, "block": "b5"},
            // 12: refused on both sides, the record being mined.
            {"op": "store.add_multisig_out", "tx": "a", "index": 0, "block": "b5"},
            // 13: b5 alone has records; b3's record is cleared (QK-0789).
            {"op": "store.rollback", "height": 4},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "a", "index": 0}},
            {"op": "store.main_chain_tip"},
            // 16: b3 approved.
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.tx_block_height", "tx": "a"},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "a", "index": 0}},
            {"op": "store.unspent_multisig_credits_for_address", "addr": {"ref": "ms1"}},
            // 20: b3 detached: both sides alike from here.
            {"op": "store.rollback", "height": 3},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "a", "index": 0}},
        ],
    });
    let (go, go_pe, rs, rs_pe) = qk0734_run(
        &mut o,
        "QK-0734 fix, multisig output",
        &script,
        (0..17).chain([19, 20, 21]),
    );
    let b3 = go[3]["ok"]["hash"].as_str().expect("b3").to_owned();
    assert_eq!(go[12]["err"]["kind"], "Invalid", "{}", go[12]);
    assert_eq!(go[13]["ok"].as_array().map(Vec::len), Some(1), "{}", go[13]);
    assert_eq!(
        (&go[14]["ok"]["block"], &go[14]["ok"]["height"]),
        (&json!(zero), &json!(0)),
        "{}",
        go[14]
    );
    assert_eq!(go[15]["ok"]["height"], json!(3), "{}", go[15]);
    assert_eq!(go[17]["ok"], json!(-1), "Go: {}", go[17]);
    assert_eq!(rs[17]["ok"], json!(3), "Rust: {}", rs[17]);
    assert_eq!(
        (&go[18]["ok"]["block"], &go[18]["ok"]["height"]),
        (&json!(zero), &json!(0)),
        "Go: {}",
        go[18]
    );
    assert_eq!(
        (&rs[18]["ok"]["block"], &rs[18]["ok"]["height"]),
        (&json!(b3), &json!(3)),
        "Rust: {}",
        rs[18]
    );
    support::compare::compare_exports("QK-0734 fix, multisig output", &go_pe, &rs_pe);

    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734 fix: a multisig output the transaction spends",
        "setup": setup,
        "ops": [
            {"op": "mgr.import_script", "script": ms1, "label": "ms1"},
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "tx.build", "label": "f",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 900, "pay": {"ref": "ms1"}}]},
            {"op": "store.insert_mined_tx", "tx": "f", "block": "b1"},
            {"op": "store.add_credit", "tx": "f", "index": 0, "account": 2_147_483_647, "block": "b1"},
            {"op": "store.add_multisig_out", "tx": "f", "index": 0, "block": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "f", "index": 0}, "value": 900}],
             "outputs": [{"value": 800, "pay": pay(0)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.spend_multisig_out", "outpoint": {"tx": "f", "index": 0}, "spender": "a", "index": 0},
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.spend_multisig_out", "outpoint": {"tx": "f", "index": 0}, "spender": "a", "index": 0},
            // 15: the record unspent on both sides (QK-0786).
            {"op": "store.rollback", "height": 4},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "f", "index": 0}},
            // 17: b3 approved.
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.exists_tx_mined_or_unmined", "tx": "a"},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "f", "index": 0}},
            {"op": "store.unspent_multisig_credits_for_address", "addr": {"ref": "ms1"}},
            {"op": "store.unspent_outputs"},
            // 22: b3 detached: both sides alike from here.
            {"op": "store.rollback", "height": 3},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "f", "index": 0}},
            {"op": "store.unspent_multisig_credits_for_address", "addr": {"ref": "ms1"}},
        ],
    });
    let n = script["ops"].as_array().map_or(0, Vec::len);
    let (go, go_pe, rs, rs_pe) = qk0734_run(
        &mut o,
        "QK-0734 fix, multisig input",
        &script,
        (0..18).chain([21]).chain(22..n),
    );
    let a = go[8]["ok"]["hash"].as_str().expect("a").to_owned();
    assert_eq!(go[16]["ok"]["spent"], json!(false), "{}", go[16]);
    assert_eq!(go[18]["ok"], json!({"mined": false, "unmined": true}));
    assert_eq!(rs[18]["ok"], json!({"mined": true, "unmined": false}));
    assert_eq!(go[19]["ok"]["spent"], json!(false), "Go: {}", go[19]);
    assert_eq!(
        (
            &rs[19]["ok"]["spent"],
            &rs[19]["ok"]["spentby"],
            &rs[19]["ok"]["spentbyindex"]
        ),
        (&json!(true), &json!(a), &json!(0)),
        "Rust: {}",
        rs[19]
    );
    assert_eq!(
        go[20]["ok"].as_array().map(Vec::len),
        Some(1),
        "Go: {}",
        go[20]
    );
    assert_eq!(rs[20]["ok"], json!([]), "Rust: {}", rs[20]);
    support::compare::compare_exports("QK-0734 fix, multisig input", &go_pe, &rs_pe);

    // 5. The unpublished mark and the unmined-inputs entries.
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0734 fix: the unpublished mark and the unmined-inputs entries",
        "setup": setup,
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000},
                        {"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 1}, "value": 1000}],
             "outputs": [{"value": 900, "pay": pay(0)}]},
            {"op": "tx.build", "label": "x",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 1000}],
             "outputs": [{"value": 800, "pay": pay(1)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.extend_main_chain", "label": "b5"},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b5"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b5"},
            // x, recorded after a in b5, spends a's first input.
            {"op": "store.insert_mined_tx", "tx": "x", "block": "b5"},
            // 12: a and x unmined, x named for 1111…:0.
            {"op": "store.rollback", "height": 4},
            {"op": "store.set_published", "tx": "a", "published": false},
            {"op": "store.account_balances", "minconf": 0},
            // 15: b3 approved.
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unmined_tx_hashes"},
            {"op": "store.account_balances", "minconf": 0},
        ],
    });
    let (go, go_pe, rs, rs_pe) = qk0734_run(&mut o, "QK-0734 fix, unpublished", &script, 0..16);
    let a = go[3]["ok"]["hash"].as_str().expect("a").to_owned();
    let x = go[4]["ok"]["hash"].as_str().expect("x").to_owned();
    let mut both = vec![a.clone(), x.clone()];
    both.sort();
    let mut go_unmined: Vec<String> = go[16]["ok"]
        .as_array()
        .expect("hashes")
        .iter()
        .map(|h| h.as_str().expect("hash").to_owned())
        .collect();
    go_unmined.sort();
    assert_eq!(go_unmined, both, "Go: {}", go[16]);
    assert_eq!(rs[16]["ok"], json!([x]), "Rust: {}", rs[16]);
    let foreign = "1".repeat(64);
    let uinput =
        |index: u32, spender: &str| format!("uinput tx={foreign} index={index} spender={spender}");
    assert_eq!(
        export_lines(&go_pe, "uinput "),
        vec![uinput(0, &x), uinput(1, &a)],
        "Go keeps both entries"
    );
    assert_eq!(
        export_lines(&rs_pe, "uinput "),
        vec![uinput(0, &x)],
        "dcr-purse keeps x's entry and deletes a's"
    );
    assert_eq!(
        export_lines(&go_pe, "unpublished "),
        vec![format!("unpublished hash={a}")],
        "Go keeps the mark"
    );
    assert_eq!(export_lines(&rs_pe, "unpublished "), Vec::<String>::new());
}

/// QK-0785 (reproduced, decided by the project owner on 2026-11-24; crate
/// `txstore`, choice 11): a
/// ticket mined in block 3 spends a regular credit of block 3, a state no
/// consensus-valid chain holds. Block 4 disapproves block 3: the credit,
/// its spender kept, moves to the invalidated table and the ticket's debit
/// stays live (stake invalidation moves only regular transactions' rows).
/// `Rollback` over block 3 then fails on both sides with `IO` "missing
/// credit" (Go's `Rollback` reads only the live credits, QK-0081) until
/// block 3 is approved again, the texts equal, since the credit's block is
/// still the main-chain block at its height. Once another block 4 approves
/// block 3, stake validation moves the credit back with an unspent entry
/// although it is still spent: `UnspentOutputs` lists it, `AccountBalances`
/// counts it as spendable and `TxDetails` reports it spent. `Rollback` over
/// block 3 then succeeds. The second script makes the same unspent entry
/// with a regular spender recorded in block 2, below the credit's block
/// (QK-0101's state), whose debit invalidation of block 3 leaves live as
/// well. Every record and the final exports are equal; Go's answers are
/// pinned.
#[test]
fn a_revalidated_credit_a_ticket_of_its_block_spends_is_unspent_again() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let pay = |i: u32| json!({"acct": 0, "branch": 0, "index": i});
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0785: a revalidated credit a ticket of its block spends",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "6666666666666666666666666666666666666666666666666666666666666666", "index": 0}, "value": 5000}],
             "outputs": [{"value": 1100, "pay": pay(0)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            {"op": "tx.build", "label": "t",
             "inputs": [{"prev": {"tx": "a", "index": 0}, "value": 1100}],
             "outputs": [{"value": 1000, "pay": pay(1), "tag": "sstx"},
                         {"value": 0, "commitment": {"pay": pay(2), "amount": 1100}},
                         {"value": 50, "pay": pay(3), "tag": "sstxchange"}]},
            {"op": "store.insert_mined_tx", "tx": "t", "block": "b3"},
            {"op": "store.add_credit", "tx": "t", "index": 0, "account": 0, "block": "b3"},
            // 9: b3 disapproved; 10: the ticket's output alone.
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.unspent_output_count"},
            // 11: the missing credit; 12: b4 alone detaches.
            {"op": "store.rollback", "height": 3},
            {"op": "store.rollback", "height": 4},
            // 13: b3 approved; 14 to 17: a's spent credit unspent again.
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.tx_details", "tx": "a"},
            // 18: b3 detaches now.
            {"op": "store.rollback", "height": 3},
            {"op": "store.unspent_output_count"},
            {"op": "store.account_balances", "minconf": 0},
        ],
    });
    let go = differential(&mut o, "QK-0785", &script);
    let a = go[3]["ok"]["hash"].as_str().expect("a's hash").to_owned();
    let t = go[6]["ok"]["hash"].as_str().expect("t's hash").to_owned();
    assert_eq!(go[10]["ok"], json!(1), "{}", go[10]);
    let mut b3 = purse_testutil::unhex(go[2]["ok"]["hash"].as_str().expect("hash"));
    b3.reverse();
    let text = go[11]["err"]["text"].as_str().unwrap_or_default();
    assert_eq!(go[11]["err"]["kind"], "IO", "{}", go[11]);
    assert!(
        text.contains("missing credit")
            && text.contains(&hex(&b3))
            && text.ends_with(&format!("spent by {t}")),
        "{}",
        go[11]
    );
    assert_eq!(go[12]["ok"], json!([]), "{}", go[12]);
    assert_eq!(go[14]["ok"], json!(2), "{}", go[14]);
    let outs = go[15]["ok"].as_array().expect("UnspentOutputs");
    assert!(
        outs.iter()
            .any(|o| o["outpoint"]["hash"] == json!(a) && o["amount"] == json!(1100)),
        "a's spent output listed: {}",
        go[15]
    );
    assert_eq!(
        (
            &go[16]["ok"][0]["spendable"],
            &go[16]["ok"][0]["votingauthority"]
        ),
        (&json!(1100), &json!(1000)),
        "{}",
        go[16]
    );
    assert_eq!(
        go[17]["ok"]["credits"][0]["spent"],
        json!(true),
        "{}",
        go[17]
    );
    assert_eq!(
        go[18]["ok"][0]["txs"].as_array().map(Vec::len),
        Some(2),
        "b3's two records detached: {}",
        go[18]
    );

    // A regular spender recorded in b2, below its funder's block b3.
    let script = json!({
        "format": "purse-opscript 1",
        "name": "QK-0785: a revalidated credit a lower block's transaction spends",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c",
                  "clock": 1_795_300_000},
        "ops": [
            {"op": "store.extend_main_chain", "label": "b1"},
            {"op": "store.extend_main_chain", "label": "b2"},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "tx.build", "label": "a",
             "inputs": [{"prev": {"tx": "6666666666666666666666666666666666666666666666666666666666666666", "index": 0}, "value": 5000}],
             "outputs": [{"value": 1100, "pay": pay(0)}]},
            {"op": "tx.build", "label": "s",
             "inputs": [{"prev": {"tx": "a", "index": 0}, "value": 1100}],
             "outputs": [{"value": 1000, "pay": pay(1)}]},
            {"op": "store.insert_mined_tx", "tx": "a", "block": "b3"},
            {"op": "store.add_credit", "tx": "a", "index": 0, "account": 0, "block": "b3"},
            {"op": "store.insert_mined_tx", "tx": "s", "block": "b2"},
            {"op": "store.add_credit", "tx": "s", "index": 0, "account": 0, "block": "b2"},
            // 9: b3 disapproved; 10: b4 alone detaches; 11: b3 approved.
            {"op": "store.extend_main_chain", "label": "b4", "votebits": 0},
            {"op": "store.rollback", "height": 4},
            {"op": "store.extend_main_chain", "label": "b4x", "votebits": 1},
            {"op": "store.unspent_output_count"},
            {"op": "store.unspent_outputs"},
            {"op": "store.account_balances", "minconf": 0},
            {"op": "store.tx_details", "tx": "a"},
        ],
    });
    let go = differential(&mut o, "QK-0785, a spender below its funder", &script);
    let a = go[3]["ok"]["hash"].as_str().expect("a's hash").to_owned();
    assert_eq!(go[12]["ok"], json!(2), "{}", go[12]);
    let outs = go[13]["ok"].as_array().expect("UnspentOutputs");
    assert!(
        outs.iter()
            .any(|o| o["outpoint"]["hash"] == json!(a) && o["amount"] == json!(1100)),
        "a's spent output listed: {}",
        go[13]
    );
    assert_eq!(go[14]["ok"][0]["spendable"], json!(2100), "{}", go[14]);
    assert_eq!(
        go[15]["ok"]["credits"][0]["spent"],
        json!(true),
        "{}",
        go[15]
    );
}

/// A multisig record of a block of the zero hash at a height other than 0
/// (PARITY.md, `purse-udb`; ADR-0012 Rule 4): Go writes the zero hash with
/// the height, a record its own readers take as unmined while
/// `GetMultisigOutput` gives the height; the store keeps no height beside
/// the zero hash, and dcr-purse refuses the block, writing nothing. Every
/// record before is equal; at the refusal both sides are shown, and the
/// block of the zero hash at height 0, which is no block in either, is
/// equal again.
#[test]
fn a_multisig_block_of_the_zero_hash_is_refused() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let ms1 = format!(
        "5121{}21{}52ae",
        "02".to_owned() + &"11".repeat(32),
        "03".to_owned() + &"22".repeat(32)
    );
    let zero = "0".repeat(64);
    let script = json!({
        "format": "purse-opscript 1",
        "name": "multisig block of the zero hash",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "3636363636363636363636363636363636363636363636363636363636363636",
                  "clock": 1_795_600_000},
        "ops": [
            {"op": "mgr.import_script", "script": ms1, "label": "ms1"},
            {"op": "tx.build", "label": "f",
             "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 9000}],
             "outputs": [{"value": 5000, "pay": {"ref": "ms1"}}, {"value": 3000, "pay": {"ref": "ms1"}}]},
            {"op": "store.add_multisig_out", "tx": "f", "index": 0,
             "block": {"hash": zero, "height": 5, "time": 0, "votebits": 1}},
            {"op": "store.add_multisig_out", "tx": "f", "index": 1,
             "block": {"hash": zero, "height": 0, "time": 0, "votebits": 1}},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "f", "index": 1}},
            {"op": "store.get_multisig_output", "outpoint": {"tx": "f", "index": 0}},
        ],
    });
    let dir = scratch("mszero");
    let (go, _) = go_run(&mut o, &script, &dir.join("go"));
    let rust = runner::run(&script, &dir.join("rust")).expect("Rust runner");
    for i in [0, 1, 3, 4] {
        support::compare::check_record("zero-hash block", &go[i], &rust.results[i]);
    }
    assert_eq!(go[2]["ok"], Value::Null, "Go writes it: {}", go[2]);
    assert_eq!(
        rust.results[2]["err"]["kind"], "Invalid",
        "Rust: {}",
        rust.results[2]
    );
    assert_eq!(go[5]["ok"]["block"], zero.as_str(), "Go: {}", go[5]);
    assert_eq!(go[5]["ok"]["height"], 5, "Go: {}", go[5]);
    assert_eq!(
        rust.results[5]["err"]["kind"], "NotExist",
        "Rust: {}",
        rust.results[5]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The auxiliary records at bbolt's key limit, on both sides with every
/// record and the final exports equal: a VSP host one byte over it
/// (`SetVSPTicket` refused) and one exactly at it, stored and then set
/// again for another ticket with another key (found: its id and first key
/// kept, read back by host, ticket and id), pi keys over and at it alone
/// and after a ticket hash (the policy setters refused, a delete of the
/// long key accepted), and agenda ids whose version ‖ agenda key is one
/// byte over and exactly at it, wallet-wide and for a ticket, where
/// dcr-purse's flattened ticket key is 32 bytes longer than Go's nested
/// one (`WriteTx::put_ticket_agenda_pref`). Kept out of the hand-written
/// corpus for the size of its strings.
#[test]
fn auxiliary_records_at_the_key_limit_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let ticket = "5f".repeat(32);
    let ticket2 = "6f".repeat(32);
    let over = "a".repeat(32_765);
    let at = "a".repeat(32_764);
    let script = json!({
        "format": "purse-opscript 1",
        "name": "auxiliary records at the key limit",
        "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                  "pubpass": "public", "privpass": "private",
                  "rand": "4141414141414141414141414141414141414141414141414141414141414141",
                  "clock": 1_795_630_000},
        "ops": [
            {"op": "udb.set_vsp_ticket", "ticket": ticket, "fee_hash": ticket,
             "fee_tx_status": 1, "host": "h".repeat(32_769), "pubkey": "aa"},
            {"op": "udb.set_vsp_ticket", "ticket": ticket, "fee_hash": ticket,
             "fee_tx_status": 1, "host": "h".repeat(32_768), "pubkey": "aa"},
            {"op": "udb.get_vsp_tickets_by_fee_status", "status": 1},
            {"op": "udb.set_treasury_key_policy", "pikey": "ab".repeat(32_769), "policy": 1},
            {"op": "udb.set_treasury_key_policy", "pikey": "ab".repeat(32_769), "policy": 0},
            {"op": "udb.set_treasury_key_policy", "pikey": "ab".repeat(32_768), "policy": 2},
            {"op": "udb.set_vsp_treasury_key_policy", "ticket": ticket,
             "pikey": "ab".repeat(32_737), "policy": 1},
            {"op": "udb.set_vsp_treasury_key_policy", "ticket": ticket,
             "pikey": "ab".repeat(32_736), "policy": 3},
            {"op": "udb.treasury_key_policies"},
            {"op": "udb.vsp_treasury_key_policies"},
            {"op": "udb.set_default_agenda_preference", "version": 1, "agenda": over,
             "choice": "yes"},
            {"op": "udb.set_default_agenda_preference", "version": 1, "agenda": at,
             "choice": ""},
            {"op": "udb.set_ticket_agenda_preference", "ticket": ticket, "version": 1,
             "agenda": over, "choice": "yes"},
            {"op": "udb.set_ticket_agenda_preference", "ticket": ticket, "version": 1,
             "agenda": at, "choice": "no"},
            {"op": "udb.ticket_agenda_preference", "ticket": ticket, "version": 1,
             "agenda": at},
            {"op": "udb.default_agenda_preference", "version": 1, "agenda": at},
            {"op": "rt.reopen"},
            {"op": "udb.ticket_agenda_preference", "ticket": ticket, "version": 1,
             "agenda": at},
            // The host at the limit again, for another ticket and with
            // another key: found, so its id and its first key are kept.
            {"op": "udb.set_vsp_ticket", "ticket": ticket2, "fee_hash": ticket2,
             "fee_tx_status": 2, "host": "h".repeat(32_768), "pubkey": "bb"},
            {"op": "udb.get_vsp_pub_key", "host": "h".repeat(32_768)},
            {"op": "udb.get_vsp_ticket", "ticket": ticket2},
            {"op": "udb.get_vsp_host", "id": 1},
            {"op": "udb.get_vsp_host", "id": 2},
        ],
    });
    let go = differential(&mut o, "auxiliary records at the key limit", &script);
    for (i, kind) in [
        (0, "Invalid"),
        (3, "Invalid"),
        (6, "Invalid"),
        (10, "IO"),
        (12, "IO"),
    ] {
        assert_eq!(go[i]["err"]["kind"], kind, "{}", go[i]);
    }
    assert_eq!(
        go[13].get("err"),
        None,
        "Go stores the ticket's choice at its limit"
    );
    assert_eq!(go[17]["ok"], "no", "{}", go[17]);
    assert_eq!(go[18]["ok"]["vsphostid"], 1, "{}", go[18]);
    assert_eq!(go[19]["ok"], json!({"id": 1, "pubkey": "aa"}), "{}", go[19]);
    assert_eq!(go[20]["ok"]["vsphostid"], 1, "{}", go[20]);
    assert_eq!(go[20]["ok"]["pubkey"], "aa", "{}", go[20]);
    assert_eq!(go[21]["ok"], hex(&[b'h'; 32_768]), "Go: host 1");
    assert_eq!(go[22]["err"]["kind"], "NotExist", "{}", go[22]);
}

/// QK-0122: Go's `SetVSPTicket` of an empty host writes the host row and
/// raises the counter before its public-key put fails, so an `update`
/// group that tolerates the refusal keeps a host row no public-key row
/// names, and the next new host gets id 2 (Go's export shows the row as a
/// `vsphostid` orphan). dcr-purse refuses before writing and its store
/// cannot hold that state (ADR-0003 R2), so the Rust runner refuses a
/// script whose group tolerates that refusal; without the tolerance, Go's
/// transaction rolls back and both sides agree.
#[test]
fn a_tolerated_vsp_ticket_refusal_is_refused_by_the_rust_runner() {
    let script = |tolerate: bool| {
        let mut member = json!({"op": "udb.set_vsp_ticket", "ticket": "61".repeat(32),
            "fee_hash": "62".repeat(32), "fee_tx_status": 0, "host": "", "pubkey": "aa"});
        if tolerate {
            member["tolerate"] = json!(["Invalid"]);
        }
        json!({
            "format": "purse-opscript 1",
            "name": "tolerated vsp ticket refusal",
            "setup": {"network": "simnet", "seed": "000102030405060708090a0b0c0d0e0f",
                      "pubpass": "public", "privpass": "private",
                      "rand": "4242424242424242424242424242424242424242424242424242424242424242",
                      "clock": 1_795_640_000},
            "ops": [
                {"op": "update", "ops": [
                    member,
                    {"op": "udb.set_vsp_ticket", "ticket": "63".repeat(32),
                     "fee_hash": "62".repeat(32), "fee_tx_status": 0,
                     "host": "https://vsp.example", "pubkey": "bb"},
                ]},
                {"op": "udb.get_vsp_host", "id": 1},
            ],
        })
    };
    let dir = scratch("aux-tolerate");
    let err = runner::run(&script(true), &dir.join("rust"))
        .expect_err("the Rust runner refuses the script");
    assert!(
        err.contains("after writing part of the operation") && err.contains("QK-0122"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);

    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let dir = scratch("aux-tolerate");
    let (go, pe) = go_run(&mut o, &script(true), &dir.join("go"));
    let members = go[0]["ops"].as_array().cloned().unwrap_or_default();
    assert_eq!(members[0]["tolerated"], true, "{}", go[0]);
    assert_eq!(
        members[1]["ok"]["vsphostid"], 2,
        "Go gives the next host id 2: {}",
        go[0]
    );
    assert_eq!(go[1]["ok"], "", "Go's host 1 is the empty host: {}", go[1]);
    assert!(
        pe.lines()
            .any(|l| l == "orphan index=vsphostid ref=\"\" val=\"1\""),
        "Go's export shows the host row no public-key row names"
    );
    let _ = std::fs::remove_dir_all(&dir);
    // Untolerated, Go's transaction rolls back: both sides agree.
    differential(&mut o, "untolerated vsp ticket refusal", &script(false));
}

/// The creation set's scripts on `network`, from `set`.
fn creation_scripts_on<'a>(set: &'a [(String, Value)], network: &str) -> Vec<&'a (String, Value)> {
    set.iter()
        .filter(|(_, s)| s["setup"]["network"] == network)
        .collect()
}

/// Same-seed creation (ADR-0001 section 8; the brief's Phase 3 exit): the
/// creation matrix (`support::generator::creation_set`) on all four
/// networks, drawn from `PURSE_TEST_SEED`: seeds of 16, 32 and 64 bytes,
/// one whose first byte is zero and whose purpose key hdkeychain stores
/// stripped, and one whose coin type key it stores stripped (QK-0028);
/// empty, ASCII and non-ASCII public passphrases; a seed's wallet with no
/// birthday written (`Initialize` alone, as `dcrwallet --createtemp`
/// leaves it), the restores of `dcrwallet --create` with neither a
/// birthday nor a birth block, with a birth block and with a birthday,
/// its new seed (the SLIP0044 upgrade, then a birthday a day before the
/// clock), each writing the birth row `walletsetup.go` writes
/// (`creation_flows_write_walletsetups_birth_rows`), and watching-only
/// wallets from account 0's extended public key of either coin type. Each
/// runs through Go's `udb.Initialize` (or `InitializeWatchOnly`) and the
/// Rust runner's `purse_udb::initialize` (or `initialize_watch_only`), and
/// every record and the export compare under the masked observable
/// profile (`compare::differential`), one network per thread, each with
/// its own oracle process. The bytes each side's setup drew are reported
/// beside each other; no comparison here depends on them
/// (`creation_draws_on_gos_stream` is the test of the draws).
#[test]
fn same_seed_creation_matches_go() {
    use support::generator::{
        CREATION_NETWORK_FLOWS, CREATION_NETWORKS, CreationFlow, creation_flow, creation_set,
    };
    if oracle_or_skip("oprunner").is_none() {
        return;
    }
    let mut rng = SplitMix64::from_env("purse-udb-creation");
    let set = creation_set(&mut rng);
    // Per network: (network, flow) -> scripts, (Go's setup draw, the Rust
    // runner's) -> scripts, operations.
    type Tally = (
        BTreeMap<(String, CreationFlow), usize>,
        BTreeMap<(u64, u64), usize>,
        usize,
    );
    let per_network: Vec<Tally> = std::thread::scope(|s| {
        let handles: Vec<_> = CREATION_NETWORKS
            .iter()
            .map(|net| {
                let scripts = creation_scripts_on(&set, net);
                s.spawn(move || {
                    let mut o = oracle_or_skip("oprunner").expect("oracle");
                    let mut t: Tally = Default::default();
                    for (name, script) in scripts {
                        let (results, go_drawn, rust_drawn) = support::compare::differential_drawn(
                            &mut o,
                            &format!("{name}: {script}"),
                            script,
                        );
                        t.2 += results.len();
                        *t.0.entry(((*net).to_owned(), creation_flow(script)))
                            .or_default() += 1;
                        *t.1.entry((go_drawn, rust_drawn)).or_default() += 1;
                    }
                    t
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a network's thread"))
            .collect()
    });
    let mut tally = BTreeMap::new();
    let mut drawn: BTreeMap<(u64, u64), usize> = BTreeMap::new();
    let mut ops = 0;
    for (t, d, n) in per_network {
        tally.extend(t);
        for (k, v) in d {
            *drawn.entry(k).or_default() += v;
        }
        ops += n;
    }
    eprintln!(
        "{} creation scripts, {ops} operations equal; by network and flow: {tally:?}; \
         setup bytes drawn (Go, Rust runner) -> scripts: {drawn:?}",
        set.len()
    );
    // Every network with every flow, but regnet, whose two coin types are
    // one, has no SLIP0044 watching-only flow of its own.
    assert_eq!(tally.len(), CREATION_NETWORK_FLOWS, "{tally:?}");
    assert!(!tally.contains_key(&("regnet".to_owned(), CreationFlow::WatchSlip0044)));
    assert_eq!(tally.values().sum::<usize>(), set.len());
}

/// The birth row each creation flow leaves in Go's export is the one
/// `dcrwallet --create` writes for that flow, written out here from
/// `walletsetup.go` at the pin rather than from the generator's
/// operations: its one `SetBirthState` (line 255) of a
/// `udb.BirthdayState` literal whose unset fields are Go's zero values, a
/// zero hash and the zero `time.Time`, which udb stores as
/// `uint64(bs.Time.Unix())` (`wallet/udb/txmined.go:361`), so
/// -62135596800. A restore with neither a birthday nor a birth block sets
/// `SetFromHeight` alone (lines 198-204); a birth block sets
/// `SetFromHeight` and the height (186-191); a birthday sets `SetFromTime`
/// and the time (180-185); a new seed sets `SetFromTime` and the clock
/// less 24 hours (192-197). `Initialize` alone, as `dcrwallet
/// --createtemp` and watching-only creation leave it, keeps the row the
/// upgrades write: the genesis block, set from neither, at the zero time.
/// Every simnet script of the creation set (the row does not depend on the
/// scrypt cost; the other networks' rows are compared with Rust's by
/// `same_seed_creation_matches_go`).
#[test]
fn creation_flows_write_walletsetups_birth_rows() {
    use support::generator::{CREATION_FLOWS, CreationFlow, creation_flow, creation_set};
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    // `time.Time{}.Unix()`, written out rather than taken from the
    // generator.
    const ZERO_TIME: i64 = -62_135_596_800;
    const ZERO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let mut rng = SplitMix64::from_env("purse-udb-creation-birth");
    let set = creation_set(&mut rng);
    let chain = ChainParams::by_name("simnet").expect("simnet");
    let genesis = {
        let ts = purse_udb::txstore::TxStore::new(&chain).expect("txstore");
        let mut g = ts.genesis_hash().0;
        g.reverse();
        hex(&g)
    };
    let mut seen: BTreeMap<CreationFlow, usize> = BTreeMap::new();
    for (name, script) in creation_scripts_on(&set, "simnet") {
        let flow = creation_flow(script);
        let op = script["ops"]
            .as_array()
            .expect("ops")
            .iter()
            .find(|o| o["op"] == "udb.set_birth_state");
        let arg = |k: &str| op.expect("a birth state operation")[k].as_i64().expect(k);
        let clock = script["setup"]["clock"].as_i64().expect("clock");
        // (fromheight, fromtime, hash, height, time) as walletsetup.go sets
        // them for the flow.
        let (fh, ft, hash, height, time): (u8, u8, &str, i64, i64) = match flow {
            CreationFlow::RestoreGenesis
            | CreationFlow::WatchLegacy
            | CreationFlow::WatchSlip0044 => (0, 0, &genesis, 0, ZERO_TIME),
            CreationFlow::RestoreNoBirthday => (1, 0, ZERO_HASH, 0, ZERO_TIME),
            CreationFlow::RestoreHeight => (1, 0, ZERO_HASH, arg("height"), ZERO_TIME),
            CreationFlow::RestoreTime => (0, 1, ZERO_HASH, 0, arg("time")),
            CreationFlow::NewSeed => (0, 1, ZERO_HASH, 0, clock - 24 * 3600),
        };
        let want = format!(
            "birth set=1 fromheight={fh} fromtime={ft} hash={hash} height={height} time={time}"
        );
        let dir = scratch("creation-birth");
        let (_, pe) = go_run(&mut o, script, &dir);
        let got = pe
            .lines()
            .find(|l| l.starts_with("birth "))
            .unwrap_or_else(|| panic!("{name}: no birth line"));
        assert_eq!(got, want, "{name} ({flow:?}): Go's birth row");
        *seen.entry(flow).or_default() += 1;
        let _ = std::fs::remove_dir_all(&dir);
    }
    eprintln!("simnet birth rows as walletsetup.go writes them, by flow: {seen:?}");
    assert_eq!(seen.len(), CREATION_FLOWS.len(), "{seen:?}");
}

/// A diagnostic for ADR-0002 open item 2 (the fact recorded beside the
/// masked profile, which meets the brief's same-seed creation clause:
/// decided, project owner, 2026-11-28): whether
/// creation draws what Go's draws, in Go's order and sizes, when both read
/// the same stream. Go's runner seeds its injected stream (the ChaCha20
/// stream of spec 23 section 5.6.2) with `setup.rand`; here
/// `purse_udb::initialize` (or `initialize_watch_only`), then
/// `Manager::open`, as Go's setup runs `udb.Open` after the creation, then
/// the script's operations (the SLIP0044 upgrade and the birthday), read
/// dcrd's generator keyed by the same 32 bytes (`Prng::from_seed`, as the
/// Rust runner's random store operations do). It checks that the bytes
/// the setup drew equal Go's `setup_drawn` and the bytes drawn in all
/// equal Go's `drawn` (the operations drawing nothing on either side), and
/// that the two final exports are equal unmasked (exact observable
/// profile), where every salt, digest and sealed box is the bytes drawn
/// for it, in its place; and that the unmasked lines are not the masked
/// ones, so the comparison does reach drawn values. One script per
/// network and flow of the creation set, one network per thread.
///
/// It records a fact and pins it: no comparison profile of the
/// differential depends on it (the Rust runner keeps its own stream and
/// compares masked, ADR-0002 open item 2, dated note of 2026-11-27).
#[test]
fn creation_draws_on_gos_stream() {
    use dcroxide_crypto::rand::Prng;
    use purse_export_check::Profile;
    use purse_snacl::{Limits, RandomSourceError};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use support::generator::{
        CREATION_NETWORK_FLOWS, CREATION_NETWORKS, creation_flow, creation_set,
    };
    if oracle_or_skip("oprunner").is_none() {
        return;
    }
    let mut rng = SplitMix64::from_env("purse-udb-creation-draws");
    let set = creation_set(&mut rng);
    let compared: Vec<usize> = std::thread::scope(|s| {
        let handles: Vec<_> = CREATION_NETWORKS
            .iter()
            .map(|net| {
                let scripts = creation_scripts_on(&set, net);
                s.spawn(move || {
                    let mut o = oracle_or_skip("oprunner").expect("oracle");
                    let mut seen = BTreeSet::new();
                    for (name, script) in scripts {
                        if !seen.insert(creation_flow(script)) {
                            continue;
                        }
                        creation_on_gos_stream(&mut o, name, script);
                    }
                    seen.len()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a network's thread"))
            .collect()
    });
    eprintln!("creations compared on Go's stream, by network {CREATION_NETWORKS:?}: {compared:?}");
    assert_eq!(compared.iter().sum::<usize>(), CREATION_NETWORK_FLOWS);

    /// One script on both sides, on Go's stream.
    fn creation_on_gos_stream(o: &mut purse_testutil::Oracle, name: &str, script: &Value) {
        let setup = &script["setup"];
        let net = setup["network"].as_str().expect("network");
        let dir = scratch("creation-draws");
        let (_, go_pe, go_drawn) = support::compare::go_run_drawn(o, script, &dir.join("go"));
        let chain = ChainParams::by_name(net).expect("network");
        let key: [u8; 32] = purse_testutil::unhex(setup["rand"].as_str().expect("rand"))
            .try_into()
            .expect("32 bytes");
        let mut prng = Prng::from_seed(key);
        let drawn = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&drawn);
        let mut stream: purse_udb::addrmgr::BoxedRandom =
            Box::new(move |buf: &mut [u8]| -> Result<(), RandomSourceError> {
                prng.read(buf);
                counter.fetch_add(buf.len() as u64, Ordering::Relaxed);
                Ok(())
            });
        let store = purse_store::Store::create(&dir.join("wallet.redb")).expect("store");
        let pub_pass = setup["pubpass"].as_str().expect("pubpass").as_bytes();
        let priv_pass = setup["privpass"].as_str().expect("privpass").as_bytes();
        let watching = !setup["xpub"].is_null();
        if watching {
            let xpub = runner::key_spec(&setup["xpub"], &chain, false).expect("key spec");
            purse_udb::initialize_watch_only(
                &store,
                &chain,
                xpub.string().as_bytes(),
                pub_pass,
                &mut *stream,
                &Limits::DEFAULT,
            )
            .expect("initialize_watch_only");
        } else {
            let seed = purse_testutil::unhex(setup["seed"].as_str().expect("seed"));
            purse_udb::initialize(
                &store,
                &chain,
                &seed,
                pub_pass,
                priv_pass,
                &mut *stream,
                &Limits::DEFAULT,
            )
            .expect("initialize");
        }
        let created = drawn.load(Ordering::Relaxed);
        // The runner's consistency checks (`runner::consistent`), which
        // this diagnostic drives outside the runner: after the creation,
        // after each operation and before the export.
        let check = |what: &str| {
            let tx = store.read().expect("read");
            runner::consistent(&tx).unwrap_or_else(|e| {
                panic!("{name}: the store fails the consistency checks after {what}: {e}")
            });
            tx.close().expect("close");
        };
        check("the creation");
        // Go's setup then opens the wallet (`udb.Open`), which draws the
        // passphrase hasher's key.
        let mgr = {
            let mut tx = store.read().expect("read");
            purse_udb::Manager::open(&mut tx, &chain, pub_pass, stream, Limits::DEFAULT)
                .expect("open")
        };
        let setup_drawn = drawn.load(Ordering::Relaxed);
        // Then the flow's operations, each in its own write transaction as
        // Go's runner runs a top-level operation.
        for op in script["ops"].as_array().expect("ops") {
            match op["op"].as_str().expect("op") {
                "mgr.upgrade_to_slip0044_coin_type" => {
                    store
                        .update(|tx| {
                            mgr.upgrade_to_slip0044_coin_type(tx).expect("upgrade");
                            Ok::<_, purse_store::Error>(())
                        })
                        .expect("commit");
                }
                "udb.set_birth_state" => {
                    let state = purse_store::BirthState {
                        set_from_height: op["from_height"] == true,
                        set_from_time: op["from_time"] == true,
                        hash: purse_store::Hash32::default(),
                        height: op["height"]
                            .as_u64()
                            .map_or(0, |h| u32::try_from(h).expect("height")),
                        time: op["time"].as_i64().unwrap_or(0),
                    };
                    store
                        .update(|tx| {
                            purse_udb::txstore::set_birth_state(tx, &state).expect("birth");
                            Ok::<_, purse_store::Error>(())
                        })
                        .expect("commit");
                }
                other => panic!("{name}: operation {other} outside the creation flows"),
            }
            check(op["op"].as_str().expect("op"));
        }
        drop(mgr);
        check("the operations, before the export");
        let rust_drawn = drawn.load(Ordering::Relaxed);
        let opts = purse_udb::export::ExportOptions {
            pub_pass: Some(pub_pass),
            priv_pass: (!watching).then_some(priv_pass),
            acct_pass: &[],
            exporter: "creation_draws_on_gos_stream",
            limits: Limits::DEFAULT,
            digest: false,
        };
        let rust_pe = {
            let tx = store.read().expect("read");
            purse_udb::export::export(&tx, &chain, &opts).expect("export")
        };
        drop(store);
        let what = format!("{name} ({net}, {:?})", creation_flow(script));
        // The differential's masked comparison first.
        support::compare::compare_exports(&what, &go_pe, &rust_pe);
        let exact = Profile::EXACT.observable();
        let go = support::compare::covered_lines(&go_pe, exact);
        let rust = support::compare::covered_lines(&rust_pe, exact);
        let masked = support::compare::covered_lines(&go_pe, Profile::MASKED.observable());
        for ((sec, g), (_, r)) in go.iter().zip(&rust) {
            assert_eq!(g, r, "{what}: [{sec}] differs unmasked on Go's stream");
        }
        assert_ne!(go, masked, "{what}: nothing drawn reaches the export");
        eprintln!(
            "{what}: setup drawn Go {}, Rust {setup_drawn} ({created} creating, {} opening); \
             in all Go {}, Rust {rust_drawn} ({} operations); exports equal unmasked",
            go_drawn.setup,
            setup_drawn - created,
            go_drawn.total,
            script["ops"].as_array().expect("ops").len(),
        );
        assert_eq!(go_drawn.setup, setup_drawn, "{what}: setup bytes drawn");
        assert_eq!(go_drawn.total, rust_drawn, "{what}: bytes drawn in all");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// The shape corpus and its udb-level sweep (Phase 3 audit, WB9;
// `tests/support/sweep.rs`).

/// Every shape `sweep::SHAPES` names has its script in the hand-written
/// corpus, on its network, with nothing of its definition missing
/// (`sweep::missing_definition`: each defining operation as often as the
/// script runs it, an xpub account renamed, extends long enough for a
/// ticket to expire, a rollback reaching a multisig output or a mined
/// spend of one, a mined double spend of an unmined transaction with an
/// unmined child); every `-shape-` script of the corpus is a named shape;
/// and every shape is built on simnet and on testnet3. The states the
/// operations reach are checked on each shape's store and run records
/// (`sweep::check_run`) without the oracle by `replay_shape_sweep_vectors`
/// (`tests/frozen.rs`) and with it by `shape_sweep_matches_go`.
#[test]
fn shape_corpus_is_complete() {
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    let named: BTreeSet<&str> = SHAPES.iter().map(|s| s.script).collect();
    let in_corpus: BTreeSet<&str> = corpus
        .keys()
        .map(String::as_str)
        .filter(|n| n.contains("-shape-"))
        .collect();
    assert_eq!(named, in_corpus, "the named shapes are the corpus's");
    for shape in SHAPES {
        let script = &corpus[shape.script];
        assert_eq!(
            script["setup"]["network"], shape.network,
            "{}: network",
            shape.script
        );
        let missing = missing_definition(shape, script);
        assert!(missing.is_empty(), "{}: {missing:?}", shape.script);
        for (op, _) in shape.defining {
            assert!(
                SUPPORTED.contains(op),
                "{}: {op} is not an operation of the runner",
                shape.script
            );
        }
    }
    // Each kind of shape on both networks.
    for kind in SHAPES.iter().map(|s| s.kind) {
        let nets: BTreeSet<&str> = SHAPES
            .iter()
            .filter(|s| s.kind == kind)
            .map(|s| s.network)
            .collect();
        assert_eq!(
            nets,
            BTreeSet::from(["simnet", "testnet3"]),
            "{kind:?}: networks"
        );
    }
}

/// `script` without its operation at `at` (an index into its `ops`).
fn without_op(script: &Value, at: usize) -> Value {
    let mut s = script.clone();
    s["ops"].as_array_mut().expect("ops").remove(at);
    s
}

/// The check of `shape_corpus_is_complete` catches a shape script that
/// lost any one of its defining operations, the rename of its xpub
/// account, the blocks its tickets need to expire, the reach of its
/// rollback or its double spend: each shape's table holds the number of
/// times its script runs each defining operation, not a lower floor, and
/// four arguments are checked besides the operation names (the xpub
/// rename's target, the extend block total, the rollback height and the
/// mined double spend's inputs). Other arguments that set a state, such as
/// the block a ticket is mined in, are checked only at run time
/// (`sweep::check_run`, `shape_run_check_catches_a_lost_rollback_or_double_spend`).
#[test]
fn shape_definition_check_catches_a_lost_defining_op() {
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    for shape in SHAPES {
        let script = &corpus[shape.script];
        let ops = script["ops"].as_array().expect("ops");
        // The last call of each defining operation, removed.
        for (op, _) in shape.defining {
            let at = ops.iter().rposition(|o| o["op"] == *op).expect("present");
            assert!(
                !missing_definition(shape, &without_op(script, at)).is_empty(),
                "{}: {op} removed once goes unnoticed",
                shape.script
            );
        }
        if matches!(shape.kind, Kind::Accounts | Kind::Combined) {
            // The xpub account's rename pointed at a BIP0044 account: the
            // operation count is unchanged.
            let mut s = script.clone();
            let rename = s["ops"]
                .as_array_mut()
                .expect("ops")
                .iter_mut()
                .find(|o| o["op"] == "mgr.rename_account" && o["account"] == 2_147_483_648u64)
                .expect("the xpub account's rename");
            rename["account"] = json!(1);
            assert_eq!(
                missing_definition(shape, &s),
                ["no mgr.rename_account of an imported xpub account"],
                "{}",
                shape.script
            );
        }
        if matches!(shape.kind, Kind::Tickets | Kind::Combined) {
            // Every counted extend reduced to one block: the operation
            // count is unchanged.
            let mut s = script.clone();
            for o in s["ops"].as_array_mut().expect("ops") {
                if o["op"] == "store.extend_main_chain" && o.get("count").is_some() {
                    o["count"] = json!(1);
                }
            }
            // In the combined wallet one counted extend (three blocks)
            // comes before the multisig section, so its rollback, at a
            // fixed height, then reaches past the tip as well.
            let missing = missing_definition(shape, &s);
            assert!(
                missing[0].starts_with("store.extend_main_chain connects")
                    && missing[1..].iter().all(|m| shape.kind == Kind::Combined
                        && m.starts_with("no store.rollback reaching")),
                "{}: {missing:?}",
                shape.script
            );
            // The long run to expiry removed (the reviewed mutation of
            // the ticket shapes).
            let (at, _) = ops
                .iter()
                .enumerate()
                .filter(|(_, o)| o["op"] == "store.extend_main_chain")
                .max_by_key(|(_, o)| o["count"].as_u64().unwrap_or(1))
                .expect("an extend");
            assert!(
                !missing_definition(shape, &without_op(script, at)).is_empty(),
                "{}: the long extend removed goes unnoticed",
                shape.script
            );
        }
        if matches!(shape.kind, Kind::Multisig | Kind::Combined) {
            let missing = missing_definition(shape, &rollback_raised(script));
            assert!(
                missing.len() == 1 && missing[0].starts_with("no store.rollback reaching"),
                "{}: {missing:?}",
                shape.script
            );
        }
        if matches!(shape.kind, Kind::Unmined | Kind::Combined) {
            let missing = missing_definition(shape, &double_spend_repointed(script));
            assert!(
                missing.len() == 1 && missing[0].starts_with("no store.insert_mined_tx double"),
                "{}: {missing:?}",
                shape.script
            );
        }
    }
}

/// `script` with each `store.rollback` height raised by 3: on every shape
/// that holds multisig outputs, past the blocks holding them and their
/// mined spends, so that the rollback takes nothing of them back (the
/// reviewed mutation).
fn rollback_raised(script: &Value) -> Value {
    let mut s = script.clone();
    let ops = s["ops"].as_array_mut().expect("ops");
    assert!(
        !multisig_rollbacks(ops).is_empty(),
        "a rollback reaching a multisig block"
    );
    for o in ops.iter_mut().filter(|o| o["op"] == "store.rollback") {
        o["height"] = json!(o["height"].as_i64().expect("height") + 3);
    }
    s
}

/// `script` with each mined double spend (`sweep::mined_double_spends`)
/// built from outpoints no other transaction of the script spends, so
/// that it removes nothing (the reviewed mutation).
fn double_spend_repointed(script: &Value) -> Value {
    let mut s = script.clone();
    let ops = s["ops"].as_array_mut().expect("ops");
    let labels = mined_double_spends(ops);
    assert!(!labels.is_empty(), "a mined double spend");
    for o in ops
        .iter_mut()
        .filter(|o| o["op"] == "tx.build" && labels.iter().any(|l| o["label"] == *l))
    {
        for (n, i) in o["inputs"]
            .as_array_mut()
            .expect("inputs")
            .iter_mut()
            .enumerate()
        {
            i["prev"] = json!({"tx": "dd".repeat(32), "index": n});
        }
    }
    s
}

/// The run-time check of each shape (`sweep::check_run`, run by
/// `replay_shape_sweep_vectors` and `shape_sweep_matches_go`) refuses a
/// run whose rollback no longer takes a multisig spend and output back,
/// or whose mined double spend no longer removes an unmined chain, though
/// the store still passes `check_entities`: the two reviewed mutations
/// (the rollback height raised by 3, the double spend repointed at an
/// outpoint nothing else spends), on the simnet shapes holding multisig
/// outputs or unmined chains, through the Rust runner. Each unmutated
/// script passes.
#[test]
fn shape_run_check_catches_a_lost_rollback_or_double_spend() {
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    let refusal = |shape, script: &Value| {
        let dir = scratch("shape-mutant");
        let rust = runner::run(script, &dir).unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&dir);
        let en = entities(&rust.export);
        check_entities(shape, &en);
        let err =
            std::panic::catch_unwind(|| check_run(shape, script, &rust.results, &en)).err()?;
        Some(err.downcast_ref::<String>().cloned().unwrap_or_default())
    };
    let mut mutants = 0;
    for shape in SHAPES.iter().filter(|s| s.network == "simnet") {
        let script = &corpus[shape.script];
        let multisig = matches!(shape.kind, Kind::Multisig | Kind::Combined);
        let unmined = matches!(shape.kind, Kind::Unmined | Kind::Combined);
        if !multisig && !unmined {
            continue;
        }
        assert_eq!(refusal(shape, script), None, "{}", shape.script);
        if multisig {
            let msg = refusal(shape, &rollback_raised(script))
                .unwrap_or_else(|| panic!("{}: the raised rollback passes", shape.script));
            assert!(msg.contains("no mined multisig spend rolled back"), "{msg}");
            mutants += 1;
        }
        if unmined {
            let msg = refusal(shape, &double_spend_repointed(script))
                .unwrap_or_else(|| panic!("{}: the repointed double spend passes", shape.script));
            assert!(msg.contains("removed by a mined double spend"), "{msg}");
            mutants += 1;
        }
    }
    assert_eq!(mutants, 4, "the multisig, unmined and combined mutants");
}

/// An argument that sets a ticket's state but that `missing_definition`
/// does not read, the block the immature ticket is mined in, moved to
/// height 2: the definition check still passes, and the store's check
/// (`check_entities`, run by `sweep::check_run`) refuses the run, which has
/// lost its immature ticket.
#[test]
fn ticket_state_check_catches_a_ticket_moved_to_another_block() {
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    let shape = SHAPES
        .iter()
        .find(|s| s.script == "50-shape-tickets")
        .expect("the simnet tickets shape");
    let mut s = corpus[shape.script].clone();
    let insert = s["ops"]
        .as_array_mut()
        .expect("ops")
        .iter_mut()
        .find(|o| o["op"] == "store.insert_mined_tx" && o["tx"] == "tI")
        .expect("the immature ticket's insert");
    insert["block"] = json!("b2");
    assert_eq!(missing_definition(shape, &s), Vec::<String>::new());
    let dir = scratch("shape-ticket-mutant");
    let rust = runner::run(&s, &dir).unwrap_or_else(|e| panic!("{e}"));
    let _ = std::fs::remove_dir_all(&dir);
    let en = entities(&rust.export);
    let err = std::panic::catch_unwind(|| check_run(shape, &s, &rust.results, &en))
        .expect_err("the moved ticket passes");
    let msg = err.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(msg.contains("no ticket immature"), "{msg}");
}

/// The accounts check counts as xpub accounts only the imported accounts
/// that are not voting accounts: a store whose accounts above the
/// imported account are all voting accounts fails it, and the same store
/// with them as xpub accounts passes.
#[test]
fn accounts_check_does_not_count_voting_accounts_as_xpub_accounts() {
    let accounts_shape = SHAPES
        .iter()
        .find(|s| s.kind == Kind::Accounts)
        .expect("an accounts shape");
    let store = |voting: bool| {
        let mut en = Entities::default();
        for n in (0..100).chain([IMPORTED, 0x8000_0000, 0x8000_0001]) {
            en.accounts.push((n, format!("account-{n}")));
            en.branches.insert(n, BTreeSet::from([0, 1]));
        }
        if voting {
            en.voting_accounts = BTreeSet::from([0x8000_0000, 0x8000_0001]);
        }
        en
    };
    check_entities(accounts_shape, &store(false));
    let refused = std::panic::catch_unwind(|| check_entities(accounts_shape, &store(true)));
    let msg = refused.expect_err("two voting accounts pass as xpub accounts");
    let msg = msg
        .downcast_ref::<String>()
        .map(String::as_str)
        .unwrap_or_default();
    assert!(msg.contains("imported xpub accounts"), "{msg}");
}

/// Every shape followed by its sweep (`sweep::sweep`, reads over the
/// entities of the shape's final export, read from the Rust runner's run of
/// the shape) through the live differential: every record and every export
/// equal to Go's, the Rust runner checking its store after every
/// operation. The record counts are asserted, and the sweep's reads of what
/// the store holds must find it (every address, account and transaction the
/// export names answers without an error).
#[test]
fn shape_sweep_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    let (mut shape_ops, mut sweep_ops) = (0usize, 0usize);
    for shape in SHAPES {
        let script = &corpus[shape.script];
        let n = script["ops"].as_array().expect("ops").len();
        let dir = scratch("shape");
        let rust = runner::run(script, &dir).unwrap_or_else(|e| panic!("{}: {e}", shape.script));
        let _ = std::fs::remove_dir_all(&dir);
        let en = entities(&rust.export);
        check_run(shape, script, &rust.results, &en);
        let swept = sweep(script, &rust.export);
        let total = swept["ops"].as_array().expect("ops").len();
        let go = differential(&mut o, &format!("{} swept", shape.script), &swept);
        assert_eq!(go.len(), total, "{}: Go's record count", shape.script);
        let reads = &go[n..];
        let errs = |op: &str| {
            reads
                .iter()
                .filter(|r| r["op"] == op && r.get("err").is_some())
                .count()
        };
        let count = |op: &str| reads.iter().filter(|r| r["op"] == op).count();
        for op in [
            "mgr.account_properties",
            "mgr.account_name",
            "mgr.lookup_account",
            "mgr.for_each_account_address",
            "mgr.address",
            "mgr.addr_account",
            "mgr.exists_hash160",
            "store.tx_details",
            "store.account_balance",
            "store.unique_tx_details",
            "store.ticket_details",
            "store.tx_block_height",
            "udb.get_vsp_ticket",
            "udb.get_vsp_pub_key",
            "udb.tspend_policy",
            "udb.treasury_key_policy",
            "udb.vsp_tspend_policy",
            "udb.vsp_treasury_key_policy",
            "udb.default_agenda_preference",
            "udb.ticket_agenda_preference",
        ] {
            assert_eq!(errs(op), 0, "{}: {op} failed on an entity", shape.script);
        }
        // Every multisig output the export names is found by its outpoint.
        assert_eq!(
            count("store.get_multisig_output") - errs("store.get_multisig_output"),
            en.multisig.len(),
            "{}: multisig outputs found",
            shape.script
        );
        if matches!(shape.kind, Kind::Tickets | Kind::Combined) {
            eprintln!(
                "{}: tickets {:?}",
                shape.script,
                ticket_states(shape.network, &en)
            );
        }
        assert_eq!(count("mgr.address"), en.addresses.len(), "{}", shape.script);
        assert_eq!(
            count("store.tx_details"),
            en.mined.len() + en.unmined.len(),
            "{}",
            shape.script
        );
        assert!(
            reads
                .iter()
                .filter(|r| r["op"] == "mgr.exists_hash160")
                .all(|r| r["ok"] == true),
            "{}: an address the export names is not in the manager",
            shape.script
        );
        eprintln!(
            "{}: {n} shape operations and {} sweep reads equal ({} accounts, {} addresses, \
             {} transactions, {} outpoints)",
            shape.script,
            total - n,
            en.accounts.len(),
            en.addresses.len(),
            en.mined.len() + en.unmined.len(),
            en.outpoints.len()
        );
        shape_ops += n;
        sweep_ops += total - n;
    }
    eprintln!(
        "{} shapes: {shape_ops} shape operations and {sweep_ops} sweep reads equal",
        SHAPES.len()
    );
}

/// `store.extend_main_chain` with `count` (ADR-0002, addendum 2026-11-27)
/// connects the blocks that many calls without arguments connect: the Rust
/// runner's export of a counted script equals its export of the plain
/// one, the counted call's result is the last block's, `count` with a
/// header argument or out of range is a script fault, and the counted
/// script matches Go.
#[test]
fn extend_count_is_plain_extends() {
    let script = |ops: Vec<Value>| {
        json!({
            "format": "purse-opscript 1",
            "name": "extend count",
            "setup": {
                "network": "simnet",
                "seed": "b46bc6502a30beb92f0aebc776403c3dbf11bfb68305967c36dac9ef8d641567",
                "pubpass": "public",
                "privpass": "private",
                "rand": "0606060606060606060606060606060606060606060606060606060606060606",
                "clock": 1_794_990_000_i64
            },
            "ops": ops
        })
    };
    let extend = |args: Value| {
        let mut op = json!({"op": "store.extend_main_chain"});
        for (k, v) in args.as_object().expect("arguments") {
            op[k] = v.clone();
        }
        op
    };
    let tip = json!({"op": "store.main_chain_tip"});
    let counted = script(vec![
        extend(json!({"count": 3})),
        extend(json!({"label": "x"})),
        extend(json!({"count": 1})),
        tip.clone(),
    ]);
    let plain = script(vec![
        extend(json!({})),
        extend(json!({})),
        extend(json!({})),
        extend(json!({"label": "x"})),
        extend(json!({})),
        tip,
    ]);
    let run = |s: &Value| {
        let dir = scratch("count");
        let r = runner::run(s, &dir);
        let _ = std::fs::remove_dir_all(&dir);
        r
    };
    let c = run(&counted).expect("counted run");
    let p = run(&plain).expect("plain run");
    assert_eq!(c.export, p.export, "count 3 and three plain calls");
    assert_eq!(c.results[0]["ok"], p.results[2]["ok"]);
    assert_eq!(c.results[0]["ok"]["height"], 3);
    assert_eq!(c.results[3]["ok"], p.results[5]["ok"]);
    for bad in [
        json!({"count": 0}),
        json!({"count": 100_001}),
        json!({"count": 2, "label": "y"}),
        json!({"count": 2, "votebits": 0}),
    ] {
        assert!(
            run(&script(vec![extend(bad.clone())])).is_err(),
            "{bad}: not a script fault"
        );
    }
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    differential(&mut o, "extend count", &counted);
}

/// Every Phase 3 wallet shape (`42-shape-accounts` .. `59-shape-combined-testnet3`)
/// followed by its `wallet`-level query sweep (`sweep::wallet_sweep`, Phase 5
/// Slice P3) through the live differential against Go `dcrwallet`: every
/// `wallet.*` query result, error, and final export must match Go byte-for-byte.
#[test]
fn wallet_shape_sweep_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let corpus: BTreeMap<String, Value> = corpus().into_iter().collect();
    let (mut shape_ops, mut query_ops, mut long_chain_ticket_checks) = (0usize, 0usize, 0usize);
    for shape in SHAPES {
        let script = &corpus[shape.script];
        let n = script["ops"].as_array().expect("ops").len();
        let dir = scratch("wallet-shape");
        let rust = runner::run(script, &dir).unwrap_or_else(|e| panic!("{}: {e}", shape.script));
        let _ = std::fs::remove_dir_all(&dir);
        let swept = wallet_sweep(script, &rust.export);
        let total = swept["ops"].as_array().expect("ops").len();
        let go = differential(&mut o, &format!("{} wallet-swept", shape.script), &swept);
        assert_eq!(go.len(), total, "{}: Go's record count", shape.script);
        let reads = &go[n..];
        let errs = |op: &str| {
            reads
                .iter()
                .filter(|r| r["op"] == op && r.get("err").is_some())
                .count()
        };
        for op in [
            "wallet.open",
            "wallet.close",
            "wallet.accounts",
            "wallet.account_balance",
            "wallet.account_balances",
            "wallet.tx_block",
            "wallet.tx_confirms",
            "wallet.transaction_summary",
            "wallet.get_transactions",
            "wallet.get_transactions_by_hashes",
            "wallet.list_since_block",
            "wallet.list_transactions",
            "wallet.list_all_transactions",
            "wallet.list_address_transactions",
            "wallet.list_transaction_details",
            "wallet.unmined_transactions",
            "wallet.sorted_active_payment_addresses",
            "wallet.total_received_for_accounts",
            "wallet.total_received_for_addr",
            "wallet.list_unspent",
            "wallet.get_tickets",
            "wallet.for_unspent_unexpired_tickets",
            "wallet.stake_info",
        ] {
            assert_eq!(errs(op), 0, "{}: {op} failed", shape.script);
        }
        long_chain_ticket_checks += reads
            .iter()
            .filter(|r| r["op"] == "wallet.for_unspent_unexpired_tickets")
            .count();
        eprintln!(
            "{}: {n} shape ops + {} wallet query ops equal",
            shape.script,
            total - n
        );
        shape_ops += n;
        query_ops += total - n;
    }
    assert!(
        long_chain_ticket_checks >= 4,
        "expected for_unspent_unexpired_tickets on all 4 long-chain ticket/combined shapes, got {long_chain_ticket_checks}"
    );
    eprintln!(
        "{} shapes: {shape_ops} shape ops + {query_ops} wallet query ops equal ({long_chain_ticket_checks} long-chain ticket scans)",
        SHAPES.len()
    );
}

/// Pinning test for OQ7 (a) / QK-0198: on a short chain where
/// `tip - ticket_expiry - ticket_maturity + 8 < 0`, Go's
/// `ForUnspentUnexpiredTickets` passes a negative start height to
/// `RangeTransactions(start, -1)` (walking backward from the tip and visiting
/// unmined tickets first / in reverse block order), whereas dcr-purse clamps
/// `start_block_num` to `0` and walks forward across mined blocks only.
#[test]
fn for_unspent_unexpired_tickets_clamps_where_go_walks_backward() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let script = json!({
        "format": "purse-opscript 1",
        "name": "OQ7 (a) / QK-0198 short-chain ForUnspentUnexpiredTickets",
        "setup": {
            "network": "simnet",
            "seed": "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20",
            "pubpass": "public",
            "privpass": "private",
            "rand": "0707070707070707070707070707070707070707070707070707070707070707",
            "clock": 1_794_990_000_i64
        },
        "ops": [
            {"op": "mgr.unlock", "pass": "private"},
            {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 5, "branch": 0},
            {"op": "store.extend_main_chain", "count": 2},
            {"op": "store.extend_main_chain", "label": "b3"},
            {"op": "store.extend_main_chain", "count": 6},
            {"op": "store.extend_main_chain", "label": "b10"},
            {"op": "store.extend_main_chain", "count": 10},
            {
                "op": "tx.build",
                "label": "t1",
                "inputs": [{"prev": {"tx": "e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1", "index": 0}, "value": 100_100}],
                "outputs": [
                    {"value": 100_000, "pay": {"acct": 0, "branch": 0, "index": 0}, "tag": "sstx"},
                    {"value": 0, "commitment": {"pay": {"acct": 0, "branch": 0, "index": 1}, "amount": 100_100}},
                    {"value": 0, "pay": {"acct": 0, "branch": 0, "index": 2}, "tag": "sstxchange"}
                ]
            },
            {
                "op": "tx.build",
                "label": "t2",
                "inputs": [{"prev": {"tx": "e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2e2", "index": 0}, "value": 100_600}],
                "outputs": [
                    {"value": 100_500, "pay": {"acct": 0, "branch": 0, "index": 3}, "tag": "sstx"},
                    {"value": 0, "commitment": {"pay": {"acct": 0, "branch": 0, "index": 4}, "amount": 100_600}},
                    {"value": 0, "pay": {"acct": 0, "branch": 0, "index": 5}, "tag": "sstxchange"}
                ]
            },
            {"op": "store.insert_mined_tx", "tx": "t1", "block": "b3"},
            {"op": "store.add_credit", "tx": "t1", "block": "b3", "index": 0, "account": 0},
            {"op": "store.insert_mined_tx", "tx": "t2", "block": "b10"},
            {"op": "store.add_credit", "tx": "t2", "block": "b10", "index": 0, "account": 0},
            {"op": "wallet.open"},
            {"op": "wallet.for_unspent_unexpired_tickets"},
            {"op": "wallet.close"}
        ]
    });

    let dir = scratch("oq7-short-chain");
    let rust = runner::run(&script, &dir).expect("rust run");
    let _ = std::fs::remove_dir_all(&dir);
    let go_dir = scratch("oq7-short-chain-go");
    let (go_results, _go_export) = go_run(&mut o, &script, &go_dir);
    let _ = std::fs::remove_dir_all(&go_dir);

    let idx = rust.results.len() - 2;
    assert_eq!(
        rust.results[idx]["op"],
        "wallet.for_unspent_unexpired_tickets"
    );
    assert_eq!(
        go_results[idx]["op"],
        "wallet.for_unspent_unexpired_tickets"
    );

    let t1_hash = rust.results[7]["ok"]["hash"].as_str().expect("t1 hash");
    let t2_hash = rust.results[8]["ok"]["hash"].as_str().expect("t2 hash");

    // dcr-purse clamps startBlockNum to 0 and walks forward: [t1 (height 3), t2 (height 10)].
    assert_eq!(
        rust.results[idx]["ok"],
        json!([t1_hash, t2_hash]),
        "dcr-purse must walk forward from clamped start 0"
    );
    // Go passes negative startBlockNum (20 - 384 - 16 + 8 = -372) to RangeTransactions(-372, -1),
    // which returns nothing when end == -1 and begin < -1 (Go's rangeTransactions stops immediately).
    assert_ne!(
        go_results[idx]["ok"], rust.results[idx]["ok"],
        "Go QK-0198 diverges from dcr-purse OQ7 (a) fix on short chain: go={:?}",
        go_results[idx]["ok"]
    );
}

/// Canonical top-level write operations from `runner::SUPPORTED` that mutate
/// persistent store state and can be followed by `rt.reopen` outside a wallet
/// session (ADR-0002 open item 3).
const REOPENABLE_WRITE_OPS: &[&str] = &[
    "update",
    "mgr.upgrade_to_slip0044_coin_type",
    "mgr.set_account_passphrase",
    "mgr.change_passphrase",
    "mgr.convert_to_watching_only",
    "mgr.new_account",
    "mgr.rename_account",
    "mgr.import_xpub_account",
    "mgr.import_voting_account",
    "mgr.import_private_key",
    "mgr.import_public_key",
    "mgr.import_script",
    "mgr.sync_account_to_addr_index",
    "mgr.record_derived_address",
    "mgr.mark_used",
    "mgr.mark_used_child_index",
    "mgr.mark_returned_child_index",
    "store.extend_main_chain",
    "store.update_processed_txs_block_marker",
    "udb.set_birth_state",
    "store.insert_missing_cfilters",
    "store.import_cfilters_v2",
    "store.rollback",
    "store.insert_mined_tx",
    "store.insert_mem_pool_tx",
    "store.set_published",
    "store.remove_unconfirmed",
    "store.prune_unmined",
    "store.add_credit",
    "store.add_ticket_commitment",
    "store.redeem_ticket_commitments",
    "store.add_multisig_out",
    "store.spend_multisig_out",
    "udb.set_vsp_ticket",
    "udb.delete_vsp_ticket",
    "udb.set_tspend_policy",
    "udb.set_vsp_tspend_policy",
    "udb.set_treasury_key_policy",
    "udb.set_vsp_treasury_key_policy",
    "udb.set_default_agenda_preference",
    "udb.set_ticket_agenda_preference",
];

/// Whether top-level operation `op` mutates persistent store state and can be
/// followed by `rt.reopen` outside a wallet session (ADR-0002 open item 3).
fn is_reopenable_write_op(op: &str) -> bool {
    REOPENABLE_WRITE_OPS.contains(&op)
}

#[test]
fn reopenable_write_ops_all_exist_in_supported() {
    for op in REOPENABLE_WRITE_OPS {
        assert!(
            SUPPORTED.contains(op),
            "REOPENABLE_WRITE_OPS entry {op:?} is not in runner::SUPPORTED"
        );
    }
}

/// Rewrites `script` to insert `rt.reopen` after every top-level mutating
/// operation outside wallet sessions (ADR-0002 open item 3: crash-consistency
/// against Go's in-memory state). When the manager was unlocked with the
/// setup's private passphrase before the write, `mgr.unlock` is re-issued
/// after `rt.reopen` so subsequent operations that expect an unlocked manager
/// observe the same lock state on both sides.
fn reopen_after_every_write(script: &Value) -> (Value, usize) {
    let mut out = script.clone();
    let privpass = script["setup"]["privpass"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let Some(ops) = script["ops"].as_array() else {
        return (out, 0);
    };
    let mut rewritten = Vec::with_capacity(ops.len() * 2);
    let mut in_wallet = false;
    let mut unlocked = false;
    let mut reopens = 0usize;
    for (idx, item) in ops.iter().enumerate() {
        let op = item["op"].as_str().unwrap_or("");
        rewritten.push(item.clone());
        match op {
            "wallet.open" => {
                in_wallet = true;
                unlocked = false;
                continue;
            }
            "wallet.close" => {
                in_wallet = false;
                unlocked = false;
                continue;
            }
            "mgr.unlock" => {
                if privpass.as_deref() == item["pass"].as_str() {
                    unlocked = true;
                }
                continue;
            }
            "mgr.lock" | "rt.reopen" => {
                unlocked = false;
                continue;
            }
            _ => {}
        }
        if in_wallet || !is_reopenable_write_op(op) {
            continue;
        }
        let next_is_reopen = ops
            .get(idx + 1)
            .and_then(|n| n["op"].as_str())
            .is_some_and(|n| n == "rt.reopen");
        if !next_is_reopen {
            rewritten.push(json!({"op": "rt.reopen"}));
            reopens += 1;
            if unlocked && let Some(ref pass) = privpass {
                rewritten.push(json!({"op": "mgr.unlock", "pass": pass}));
            }
        }
    }
    out["ops"] = Value::Array(rewritten);
    (out, reopens)
}

/// Fast smoke test for ADR-0002 open item 3 (`rt.reopen` after every write):
/// exercises one generated `addrmgr`, one `txstore_select`, and one `aux`
/// script in normal CI so the transformer and reopen parity stay continuously
/// covered while the full multi-family campaign runs in `.github/workflows/nightly.yml`.
#[test]
fn reopen_after_every_write_smoke_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let mut rng = SplitMix64::from_env("purse-udb-reopen-smoke");
    let scripts = [
        ("addrmgr", generate(&mut rng, 0, Shape::default())),
        ("txstore_select", generate_txstore_select(&mut rng, 0, None)),
        ("aux", generate_aux(&mut rng, 0, None)),
    ];
    let mut total_reopens = 0usize;
    let mut total_ops = 0usize;
    for (family, base) in scripts {
        let (script, reopens) = reopen_after_every_write(&base);
        assert!(
            reopens > 0,
            "{family}: reopen_after_every_write inserted zero rt.reopen ops"
        );
        let results = differential(&mut o, &format!("reopen-smoke/{family}"), &script);
        total_reopens += reopens;
        total_ops += results.len();
    }
    eprintln!(
        "reopen-after-every-write smoke: 3 scripts, {total_reopens} inserted rt.reopen ops, {total_ops} total ops equal"
    );
}

/// Nightly crash-consistency campaign (ADR-0002 open item 3, run by
/// `.github/workflows/nightly.yml`): inserts `rt.reopen` after every write
/// across generated `addrmgr`, `txstore`, `txstore_credits`, `txstore_cms`,
/// `txstore_select`, and `aux` scripts (`PURSE_UDB_REOPEN_SCRIPTS`, default 24).
#[test]
#[ignore = "nightly campaign: run via .github/workflows/nightly.yml or --ignored"]
fn nightly_reopen_after_every_write_matches_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let count: usize = std::env::var("PURSE_UDB_REOPEN_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    let mut rng = SplitMix64::from_env("purse-udb-reopen-nightly");
    let mut total_reopens = 0usize;
    let mut total_ops = 0usize;
    let mut by_family: BTreeMap<&str, usize> = BTreeMap::new();
    const NETS: [&str; 4] = ["simnet", "testnet3", "regnet", "mainnet"];
    for id in 0..count {
        let net = Some(NETS[id % NETS.len()]);
        let (family, base) = match id % 6 {
            0 => ("addrmgr", generate(&mut rng, id, Shape::default())),
            1 => ("txstore", generate_txstore(&mut rng, id, net)),
            2 => (
                "txstore_credits",
                generate_txstore_credits(&mut rng, id, net),
            ),
            3 => ("txstore_cms", generate_txstore_cms(&mut rng, id, net)),
            4 => ("txstore_select", generate_txstore_select(&mut rng, id, net)),
            _ => ("aux", generate_aux(&mut rng, id, net)),
        };
        let (script, reopens) = reopen_after_every_write(&base);
        assert!(
            reopens > 0,
            "{family}#{id}: reopen_after_every_write inserted zero rt.reopen ops"
        );
        let results = differential(&mut o, &format!("reopen-nightly/{family}#{id}"), &script);
        total_reopens += reopens;
        total_ops += results.len();
        *by_family.entry(family).or_default() += 1;
    }
    eprintln!(
        "nightly reopen-after-every-write: {count} scripts ({by_family:?}), {total_reopens} inserted rt.reopen ops, {total_ops} total ops equal"
    );
}
