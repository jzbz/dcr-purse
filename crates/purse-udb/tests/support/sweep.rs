// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The shape corpus and its `udb`-level read sweep (Phase 3 audit, WB9).
//!
//! The shapes are the wallet shapes of the brief's Phase 3 exit (many
//! accounts, imported keys and scripts, voting accounts, tickets in every
//! state, multisig, VSP records, unmined and unpublished transactions,
//! and one wallet combining them), each built by one hand-written script
//! per network,
//! `tests/data/opscripts/42-shape-*.json` and on ([`SHAPES`]).
//!
//! [`sweep`] appends to a shape's script the reads of the address
//! manager, the transaction store and the auxiliary records over the
//! entities the shape's store holds: the accounts, addresses,
//! transactions, outpoints, tickets and auxiliary records named by the
//! final logical export of a run of the shape. Both runners write that
//! export, and the differential proves them equal over every covered
//! section (`compare::compare_exports`), so the entity lists are the same
//! whichever side's export they are read from; the tests read the Rust
//! runner's, which needs no oracle. Every read is an operation the
//! vocabulary already has (ADR-0002 section 2).
//!
//! This is the sweep at the level of `wallet/udb`, which Phase 3 keeps
//! over every shape. The sweep of the `wallet`-level query methods that
//! the brief's Phase 3 exit names is not here: it is placed at Phase 5's
//! exit, its thin wrappers optionally at Phase 4 (Phase 3 audit, question
//! Q1: decided, project owner, 2026-11-28).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: heights a few thousand at most, counts"
)]

use std::collections::{BTreeMap, BTreeSet};

use dcroxide_stake::TxType;
use purse_export_check::{Export, decode_str, parse};
use purse_testutil::serde_json::{Value, json};
use purse_udb::txstore::TxRecord;

/// One shape: its script, its network, its kind and the operations that
/// define it, each with the number of times the script runs it, so that
/// removing one fails [`missing_definition`].
#[derive(Clone, Copy, Debug)]
pub struct ShapeDef {
    /// The script's file stem in `tests/data/opscripts`.
    pub script: &'static str,
    /// `setup.network`.
    pub network: &'static str,
    /// What the shape holds, checked on its store by [`check_entities`]
    /// and on its run's records by [`check_run`].
    pub kind: Kind,
    /// The shape's defining operations and the number of times the
    /// script runs each (on both networks alike).
    pub defining: &'static [(&'static str, usize)],
}

/// What a shape's store must hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// At least 100 BIP0044 accounts and two imported xpub accounts (not
    /// voting accounts), each with addresses on both branches.
    Accounts,
    /// Credits of the imported account (private keys and scripts).
    Imports,
    /// A watching-only wallet with credits of the imported account
    /// (public keys and scripts).
    ImportsWatching,
    /// At least two imported voting accounts, each holding credits.
    Voting,
    /// Tickets in every store-level and tip-relative state: unmined;
    /// mined and immature; matured and unspent; voted, the vote mined and
    /// the vote unmined; missed and revoked; expired and revoked with the
    /// tip at least `TicketExpiry + TicketMaturity` past the ticket.
    Tickets,
    /// Multisig outputs mined and unmined, spent and unspent, after a
    /// rollback that took back a mined spend of one, its output left
    /// unspent, and a transaction holding one, its output mined again
    /// ([`check_run`]).
    Multisig,
    /// VSP tickets in every fee status on two hosts, treasury spend and
    /// key policies (the wallet's and per ticket) and agenda preferences
    /// (default and per ticket), keyed by tickets the store holds.
    Aux,
    /// Unmined transactions spending unmined transactions, unpublished
    /// transactions, and what remains after a double spend (an unmined
    /// transaction and its unmined child removed by a mined spend of the
    /// same outpoint, [`check_run`]), a removal and a prune.
    Unmined,
    /// One wallet holding what every kind but
    /// [`ImportsWatching`](Kind::ImportsWatching) holds, each kind's check
    /// passing on its store ([`COMBINED_KINDS`]). A wallet that is not
    /// watching-only refuses `ImportPublicKey`, and a watching-only one
    /// refuses `NewAccount`, so no wallet holds both.
    Combined,
}

/// The kinds whose checks [`Kind::Combined`] runs on its one store.
pub const COMBINED_KINDS: [Kind; 7] = [
    Kind::Accounts,
    Kind::Imports,
    Kind::Voting,
    Kind::Unmined,
    Kind::Multisig,
    Kind::Aux,
    Kind::Tickets,
];

/// The imported account (`udb.ImportedAddrAccount`).
pub const IMPORTED: u32 = 0x7fff_ffff;

const ACCOUNTS: &[(&str, usize)] = &[
    // With account 0, 105 BIP0044 accounts; the 105th call a refused one.
    ("mgr.new_account", 105),
    // One of them renames an xpub account (`missing_definition`).
    ("mgr.rename_account", 5),
    ("mgr.import_xpub_account", 2),
    // Both branches of 105 BIP0044 and 2 xpub accounts, and the gaps.
    ("mgr.sync_account_to_addr_index", 216),
    ("mgr.mark_used_child_index", 5),
    ("mgr.mark_returned_child_index", 2),
    ("mgr.record_derived_address", 3),
    ("rt.reopen", 1),
];

const IMPORTS: &[(&str, usize)] = &[
    ("mgr.import_private_key", 3),
    // Refused: the wallet is not watching-only.
    ("mgr.import_public_key", 1),
    ("mgr.import_script", 2),
    ("tx.build", 4),
    ("store.insert_mined_tx", 2),
    ("store.insert_mem_pool_tx", 2),
    ("store.add_credit", 9),
    ("mgr.mark_used", 2),
];

const IMPORTS_WATCHING: &[(&str, usize)] = &[
    ("mgr.import_public_key", 3),
    ("mgr.import_private_key", 1),
    ("mgr.import_script", 1),
    ("tx.build", 4),
    ("store.insert_mined_tx", 2),
    ("store.insert_mem_pool_tx", 2),
    ("store.add_credit", 8),
    ("mgr.mark_used", 2),
];

const VOTING: &[(&str, usize)] = &[
    ("mgr.import_voting_account", 2),
    ("mgr.sync_account_to_addr_index", 6),
    ("tx.build", 3),
    ("store.insert_mined_tx", 2),
    ("store.insert_mem_pool_tx", 1),
    ("store.add_credit", 7),
    ("mgr.unlock_account", 2),
    ("mgr.lock_account", 1),
];

const TICKETS: &[(&str, usize)] = &[
    // Eight tickets, two votes, three revocations.
    ("tx.build", 13),
    ("store.add_ticket_commitment", 8),
    ("store.redeem_ticket_commitments", 5),
    ("store.insert_mined_tx", 10),
    ("store.insert_mem_pool_tx", 3),
    ("store.add_credit", 13),
    // Thirteen calls, four of them counted: the long runs to maturity and
    // expiry. `missing_definition` also holds the blocks they connect to
    // what an expired revocation needs.
    ("store.extend_main_chain", 13),
    ("store.iterate_tickets", 1),
    ("rt.reopen", 1),
];

const MULTISIG: &[(&str, usize)] = &[
    ("mgr.import_script", 2),
    ("store.add_multisig_out", 6),
    ("store.spend_multisig_out", 3),
    ("store.rollback", 1),
    ("store.extend_main_chain", 9),
    ("store.insert_mined_tx", 5),
    ("store.insert_mem_pool_tx", 2),
    ("store.get_multisig_output", 3),
    ("store.unspent_multisig_credits_for_address", 3),
];

const AUX: &[(&str, usize)] = &[
    ("udb.set_vsp_ticket", 6),
    ("udb.delete_vsp_ticket", 1),
    ("udb.set_tspend_policy", 4),
    ("udb.set_vsp_tspend_policy", 4),
    ("udb.set_treasury_key_policy", 4),
    ("udb.set_vsp_treasury_key_policy", 4),
    ("udb.set_default_agenda_preference", 3),
    ("udb.set_ticket_agenda_preference", 3),
    ("store.add_ticket_commitment", 5),
    ("store.insert_mined_tx", 8),
    ("store.insert_mem_pool_tx", 2),
];

const UNMINED: &[(&str, usize)] = &[
    ("store.insert_mem_pool_tx", 12),
    ("store.set_published", 3),
    ("store.insert_mined_tx", 2),
    ("store.remove_unconfirmed", 1),
    ("store.prune_unmined", 1),
    ("store.exists_tx_mined_or_unmined", 2),
    ("store.unmined_tx_hashes", 1),
    ("store.unmined_txs", 1),
];

const COMBINED: &[(&str, usize)] = &[
    // The accounts at the 100-account floor: account 0 and 99 more, the
    // 100th call a refused one.
    ("mgr.new_account", 100),
    // One of them renames an xpub account (`missing_definition`).
    ("mgr.rename_account", 5),
    ("mgr.import_xpub_account", 2),
    // Both branches of 100 BIP0044, 2 xpub and 2 voting accounts, and
    // the gaps.
    ("mgr.sync_account_to_addr_index", 224),
    ("mgr.mark_used_child_index", 5),
    ("mgr.mark_returned_child_index", 2),
    ("mgr.record_derived_address", 3),
    ("rt.reopen", 5),
    // Imports (the public key's import refused).
    ("mgr.import_private_key", 3),
    ("mgr.import_public_key", 1),
    ("mgr.import_script", 4),
    ("mgr.mark_used", 4),
    // Voting accounts.
    ("mgr.import_voting_account", 2),
    ("mgr.unlock_account", 2),
    ("mgr.lock_account", 1),
    // Every section's transactions.
    ("tx.build", 50),
    ("store.insert_mined_tx", 29),
    ("store.insert_mem_pool_tx", 22),
    ("store.add_credit", 66),
    // Tickets: 49 extends, seven of them counted, the long runs to
    // maturity and expiry among them. `missing_definition` also holds the
    // blocks they connect to what an expired revocation needs.
    ("store.add_ticket_commitment", 15),
    ("store.redeem_ticket_commitments", 5),
    ("store.extend_main_chain", 49),
    ("store.iterate_tickets", 1),
    // Multisig.
    ("store.add_multisig_out", 6),
    ("store.spend_multisig_out", 3),
    ("store.rollback", 1),
    ("store.get_multisig_output", 3),
    ("store.unspent_multisig_credits_for_address", 3),
    // Auxiliary records.
    ("udb.set_vsp_ticket", 6),
    ("udb.delete_vsp_ticket", 1),
    ("udb.set_tspend_policy", 4),
    ("udb.set_vsp_tspend_policy", 4),
    ("udb.set_treasury_key_policy", 4),
    ("udb.set_vsp_treasury_key_policy", 4),
    ("udb.set_default_agenda_preference", 3),
    ("udb.set_ticket_agenda_preference", 3),
    // Unmined chains.
    ("store.set_published", 3),
    ("store.remove_unconfirmed", 1),
    ("store.prune_unmined", 1),
    ("store.exists_tx_mined_or_unmined", 2),
    ("store.unmined_tx_hashes", 1),
    ("store.unmined_txs", 1),
];

/// The shapes built so far, in corpus order.
pub const SHAPES: &[ShapeDef] = &[
    ShapeDef {
        script: "42-shape-accounts",
        network: "simnet",
        kind: Kind::Accounts,
        defining: ACCOUNTS,
    },
    ShapeDef {
        script: "43-shape-accounts-testnet3",
        network: "testnet3",
        kind: Kind::Accounts,
        defining: ACCOUNTS,
    },
    ShapeDef {
        script: "44-shape-imports",
        network: "simnet",
        kind: Kind::Imports,
        defining: IMPORTS,
    },
    ShapeDef {
        script: "45-shape-imports-testnet3",
        network: "testnet3",
        kind: Kind::Imports,
        defining: IMPORTS,
    },
    ShapeDef {
        script: "46-shape-imports-watching",
        network: "simnet",
        kind: Kind::ImportsWatching,
        defining: IMPORTS_WATCHING,
    },
    ShapeDef {
        script: "47-shape-imports-watching-testnet3",
        network: "testnet3",
        kind: Kind::ImportsWatching,
        defining: IMPORTS_WATCHING,
    },
    ShapeDef {
        script: "48-shape-voting",
        network: "simnet",
        kind: Kind::Voting,
        defining: VOTING,
    },
    ShapeDef {
        script: "49-shape-voting-testnet3",
        network: "testnet3",
        kind: Kind::Voting,
        defining: VOTING,
    },
    ShapeDef {
        script: "50-shape-tickets",
        network: "simnet",
        kind: Kind::Tickets,
        defining: TICKETS,
    },
    ShapeDef {
        script: "51-shape-tickets-testnet3",
        network: "testnet3",
        kind: Kind::Tickets,
        defining: TICKETS,
    },
    ShapeDef {
        script: "52-shape-multisig",
        network: "simnet",
        kind: Kind::Multisig,
        defining: MULTISIG,
    },
    ShapeDef {
        script: "53-shape-multisig-testnet3",
        network: "testnet3",
        kind: Kind::Multisig,
        defining: MULTISIG,
    },
    ShapeDef {
        script: "54-shape-aux",
        network: "simnet",
        kind: Kind::Aux,
        defining: AUX,
    },
    ShapeDef {
        script: "55-shape-aux-testnet3",
        network: "testnet3",
        kind: Kind::Aux,
        defining: AUX,
    },
    ShapeDef {
        script: "56-shape-unmined",
        network: "simnet",
        kind: Kind::Unmined,
        defining: UNMINED,
    },
    ShapeDef {
        script: "57-shape-unmined-testnet3",
        network: "testnet3",
        kind: Kind::Unmined,
        defining: UNMINED,
    },
    ShapeDef {
        script: "58-shape-combined",
        network: "simnet",
        kind: Kind::Combined,
        defining: COMBINED,
    },
    ShapeDef {
        script: "59-shape-combined-testnet3",
        network: "testnet3",
        kind: Kind::Combined,
        defining: COMBINED,
    },
];

/// Checks that `en`, the entities of `shape`'s store, are what its kind
/// says.
///
/// # Panics
///
/// When they are not.
pub fn check_entities(shape: &ShapeDef, en: &Entities) {
    if shape.kind == Kind::Combined {
        for kind in COMBINED_KINDS {
            check_kind(shape, kind, en);
        }
    } else {
        check_kind(shape, shape.kind, en);
    }
    assert!(
        !en.outpoints.is_empty() || shape.kind == Kind::Accounts,
        "{}: no outpoint",
        shape.script
    );
}

/// Checks that `en`, the entities of `shape`'s store, hold what `kind`
/// says.
fn check_kind(shape: &ShapeDef, kind: Kind, en: &Entities) {
    let what = shape.script;
    let bip44 = en.accounts.iter().filter(|(n, _)| *n < IMPORTED).count();
    // Voting accounts are numbered above the imported account too; the
    // xpub accounts are the others there.
    let xpub_accounts: Vec<u32> = en
        .accounts
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| *n > IMPORTED && !en.voting_accounts.contains(n))
        .collect();
    let both_branches = |n: &u32| {
        en.branches
            .get(n)
            .is_some_and(|b| b.contains(&0) && b.contains(&1))
    };
    match kind {
        Kind::Accounts => {
            assert!(bip44 >= 100, "{what}: {bip44} BIP0044 accounts");
            assert!(
                xpub_accounts.len() >= 2,
                "{what}: {xpub_accounts:?} imported xpub accounts"
            );
            for (n, _) in en.accounts.iter().filter(|(n, _)| *n != IMPORTED) {
                assert!(both_branches(n), "{what}: account {n} lacks a branch");
            }
        }
        Kind::Imports | Kind::ImportsWatching => {
            assert_eq!(
                en.watching_only,
                kind == Kind::ImportsWatching,
                "{what}: watching-only"
            );
            assert!(
                en.credit_accounts.contains(&IMPORTED),
                "{what}: no credit of the imported account"
            );
            assert!(
                en.branches.get(&IMPORTED).is_some_and(|b| !b.is_empty()),
                "{what}: no imported address"
            );
        }
        Kind::Voting => {
            assert!(
                en.voting_accounts.len() >= 2,
                "{what}: {:?} voting accounts",
                en.voting_accounts
            );
            for n in &en.voting_accounts {
                assert!(
                    en.credit_accounts.contains(n),
                    "{what}: voting account {n} holds no credit"
                );
                assert!(both_branches(n), "{what}: account {n} lacks a branch");
            }
        }
        Kind::Tickets => check_ticket_states(shape, en),
        Kind::Combined => unreachable!("the combined kind is its kinds' checks"),
        Kind::Multisig => {
            let spent = en.multisig.iter().filter(|m| m.spent).count();
            assert!(spent >= 2, "{what}: {spent} spent multisig outputs");
            assert!(
                en.multisig.iter().any(|m| !m.spent && m.height > 0),
                "{what}: no mined unspent multisig output"
            );
            assert!(
                en.multisig.iter().any(|m| m.height == 0),
                "{what}: no unmined multisig output"
            );
            assert!(
                en.multisig
                    .iter()
                    .any(|m| m.spent && m.spender.as_ref().is_some_and(|t| en.unmined.contains(t))),
                "{what}: no multisig output spent by an unmined transaction"
            );
        }
        Kind::Aux => {
            let statuses: BTreeSet<u64> = en.vsp_statuses.iter().copied().collect();
            assert_eq!(
                statuses,
                BTreeSet::from([0, 1, 2, 3]),
                "{what}: VSP fee statuses"
            );
            assert!(en.vsp_hosts.len() >= 2, "{what}: VSP hosts");
            for t in en
                .vsp_tickets
                .iter()
                .chain(en.vsp_tspend.iter().map(|(t, _)| t))
                .chain(en.vsp_pikeys.iter().map(|(t, _)| t))
                .chain(en.ticket_agendas.iter().map(|(t, _, _)| t))
            {
                assert!(
                    en.tickets.contains(t),
                    "{what}: {t} keys an auxiliary record but is no ticket of the store"
                );
            }
            for (n, len) in [
                ("treasury spend policies", en.tspend.len()),
                ("treasury key policies", en.pikeys.len()),
                ("VSP treasury spend policies", en.vsp_tspend.len()),
                ("VSP treasury key policies", en.vsp_pikeys.len()),
                ("default agenda preferences", en.agendas.len()),
                ("ticket agenda preferences", en.ticket_agendas.len()),
            ] {
                assert!(len >= 2, "{what}: {len} {n}");
            }
        }
        Kind::Unmined => {
            let unmined: BTreeSet<&String> = en.unmined.iter().collect();
            let chained = en
                .unmined
                .iter()
                .filter(|h| {
                    en.spends
                        .get(*h)
                        .is_some_and(|p| p.iter().any(|(p, _)| unmined.contains(p)))
                })
                .count();
            assert!(
                chained >= 3,
                "{what}: {chained} unmined transactions spend unmined ones"
            );
            assert!(
                !en.unpublished.is_empty(),
                "{what}: no unpublished transaction"
            );
            assert!(
                en.unpublished.len() < en.unmined.len(),
                "{what}: every unmined transaction is unpublished"
            );
        }
    }
}

/// The minimum confirmation counts the balances are read at.
pub const MINCONFS: [i32; 4] = [-1, 0, 1, 6];

/// The highest VSP fee status (`udb.VSPFeeProcessConfirmed`) the sweep
/// lists by.
const LAST_FEE_STATUS: i64 = 3;

/// `TicketMaturity` and `TicketExpiry` of a network.
fn ticket_params(network: &str) -> (i64, i64) {
    let p = match network {
        "mainnet" => dcroxide_chaincfg::mainnet_params(),
        "testnet3" => dcroxide_chaincfg::testnet3_params(),
        "simnet" => dcroxide_chaincfg::simnet_params(),
        _ => dcroxide_chaincfg::regnet_params(),
    };
    (i64::from(p.ticket_maturity), i64::from(p.ticket_expiry))
}

/// `TicketMaturity` of a network.
fn ticket_maturity(network: &str) -> i64 {
    ticket_params(network).0
}

/// The states of a store's tickets, store-level and relative to its tip,
/// with their counts, as the wallet package derives them without a
/// network backend: `ticketMatured` and `ticketExpired`
/// (`wallet/wallet.go:4435-4447`, maturity one block past
/// `TicketMaturity`) and `makeTicketSummary`'s missed or expired
/// revocation (`wallet/wallet.go:2888-2933`, expired when the revocation
/// is at least `TicketExpiry + TicketMaturity` past the ticket).
pub fn ticket_states(network: &str, en: &Entities) -> BTreeMap<&'static str, usize> {
    let (m, e) = ticket_params(network);
    let mut states = BTreeMap::new();
    for t in &en.tickets {
        // A ticket record outlives its transaction's removal (QK-0056:
        // `tix` rows are never deleted).
        let Some(&mined) = en.heights.get(t) else {
            *states.entry("recorded, no transaction").or_insert(0) += 1;
            continue;
        };
        let redeemer = en.redeemers.get(t);
        let state = match (mined, redeemer) {
            (None, None) => "unmined",
            (None, Some(_)) => "unmined, redeemed",
            (Some(h), None) if en.tip - h <= m => "immature",
            (Some(h), None) if en.tip - h <= m + e => "matured, unspent",
            (Some(_), None) => "expired, unspent",
            (Some(_), Some((TxType::SSGen, None))) => "voted, vote unmined",
            (Some(_), Some((TxType::SSGen, Some(_)))) => "voted, vote mined",
            (Some(_), Some((_, None))) => "revoked, revocation unmined",
            (Some(h), Some((_, Some(r)))) if *r - h < m + e => "missed, revoked",
            (Some(h), Some((_, Some(_)))) if en.tip - h >= m + e => "expired, revoked",
            (Some(_), Some(_)) => "revoked past the tip",
        };
        *states.entry(state).or_insert(0) += 1;
    }
    states
}

/// The ticket states [`Kind::Tickets`] requires.
const TICKET_STATES: [&str; 7] = [
    "unmined",
    "immature",
    "matured, unspent",
    "voted, vote mined",
    "voted, vote unmined",
    "missed, revoked",
    "expired, revoked",
];

fn check_ticket_states(shape: &ShapeDef, en: &Entities) {
    let states = ticket_states(shape.network, en);
    for s in TICKET_STATES {
        assert!(
            states.contains_key(s),
            "{}: no ticket {s} ({states:?})",
            shape.script
        );
    }
}

/// The records of type `ty` in section `section`, each as its fields by
/// name (an absent section or type has none).
fn rows<'e>(ex: &'e Export, section: &str, ty: &str) -> Vec<BTreeMap<&'e str, &'e str>> {
    let Some(s) = ex.section(section) else {
        return Vec::new();
    };
    let Some(t) = s.types.iter().find(|t| t.name == ty) else {
        return Vec::new();
    };
    s.records_of(ty)
        .map(|r| {
            t.fields
                .iter()
                .map(|f| (f.name.as_str(), s.value(r, &f.name).unwrap_or("-")))
                .collect()
        })
        .collect()
}

/// A field of a row read by [`rows`].
fn get<'e>(row: &BTreeMap<&'e str, &'e str>, name: &str) -> &'e str {
    row.get(name)
        .copied()
        .unwrap_or_else(|| panic!("no field {name} in {row:?}"))
}

/// A string field (`s`) as text; the shapes' names, hosts and agendas
/// are UTF-8.
fn text(v: &str) -> String {
    String::from_utf8(decode_str(v).unwrap_or_else(|| panic!("bad string field {v}")))
        .expect("UTF-8 string field")
}

fn num(v: &str) -> u64 {
    v.parse().unwrap_or_else(|_| panic!("not a number: {v}"))
}

/// The entities of a shape's store, from its final logical export.
#[derive(Debug, Default)]
pub struct Entities {
    /// Account numbers and names, in the export's order.
    pub accounts: Vec<(u32, String)>,
    /// The imported voting accounts (account type 2, `importedVoting` in
    /// `wallet/udb/addressdb.go`).
    pub voting_accounts: BTreeSet<u32>,
    /// Encoded addresses the address API reaches, with their HASH160, by
    /// account, branch and index.
    pub addresses: Vec<(String, String)>,
    /// The branches holding addresses, by account.
    pub branches: BTreeMap<u32, BTreeSet<u64>>,
    /// The accounts of the credits (mined and unmined).
    pub credit_accounts: BTreeSet<u32>,
    /// Whether the wallet is watching-only.
    pub watching_only: bool,
    /// Mined transactions: hash and block hash, one per record.
    pub mined: Vec<(String, String)>,
    /// Unmined transactions' hashes.
    pub unmined: Vec<String>,
    /// Outpoints the store records (credits, unmined credits, multisig
    /// outputs, ticket commitments): hash, index, tree.
    pub outpoints: Vec<(String, u32, i8)>,
    /// The tip's height.
    pub tip: i64,
    /// VSP tickets.
    pub vsp_tickets: Vec<String>,
    /// VSP hosts.
    pub vsp_hosts: Vec<String>,
    /// Treasury spend policies' tspend hashes.
    pub tspend: Vec<String>,
    /// Treasury key policies' pi keys (hex).
    pub pikeys: Vec<String>,
    /// VSP treasury spend policies.
    pub vsp_tspend: Vec<(String, String)>,
    /// VSP treasury key policies.
    pub vsp_pikeys: Vec<(String, String)>,
    /// Default agenda preferences (version, agenda).
    pub agendas: Vec<(u64, String)>,
    /// Ticket agenda preferences (ticket, version, agenda).
    pub ticket_agendas: Vec<(String, u64, String)>,
    /// VSP tickets' fee statuses, one per VSP ticket.
    pub vsp_statuses: Vec<u64>,
    /// The tickets the store records.
    pub tickets: BTreeSet<String>,
    /// Every transaction's height (`None` unmined).
    pub heights: BTreeMap<String, Option<i64>>,
    /// The previous outpoints (transaction hash and output index) of
    /// every transaction.
    pub spends: BTreeMap<String, Outpoints>,
    /// The vote or revocation of each redeemed ticket, with its height
    /// (`None` unmined).
    pub redeemers: BTreeMap<String, (TxType, Option<i64>)>,
    /// The unpublished transactions.
    pub unpublished: Vec<String>,
    /// The multisig outputs.
    pub multisig: Vec<MultisigOut>,
}

/// A multisig output of the store, from the export's `[multisig]`.
#[derive(Debug)]
pub struct MultisigOut {
    /// Its transaction's hash.
    pub tx: String,
    /// Its output index.
    pub index: u32,
    /// Its transaction's block (all zeros unmined).
    pub block: String,
    /// Spent.
    pub spent: bool,
    /// The height of its transaction's block (0 unmined).
    pub height: u64,
    /// The spending transaction, when spent.
    pub spender: Option<String>,
}

/// Outpoints as transaction hash and output index.
pub type Outpoints = Vec<(String, u32)>;

/// The previous outpoints of a transaction: hash and output index.
fn prev_outpoints(rec: &TxRecord) -> Outpoints {
    rec.msg_tx()
        .tx_in
        .iter()
        .map(|i| {
            (
                i.previous_out_point.hash.to_string(),
                i.previous_out_point.index,
            )
        })
        .collect()
}

/// Reads the entities from a logical export's text.
pub fn entities(pe: &str) -> Entities {
    let ex = parse(pe).unwrap_or_else(|e| panic!("export: {e}"));
    let mut en = Entities {
        watching_only: rows(&ex, "wallet", "wallet")
            .first()
            .is_some_and(|r| get(r, "watchonly") == "1"),
        ..Entities::default()
    };
    for r in rows(&ex, "accounts", "account") {
        let n = u32::try_from(num(get(&r, "num"))).expect("u32 account");
        en.accounts.push((n, text(get(&r, "name"))));
        if get(&r, "type") == "2" {
            en.voting_accounts.insert(n);
        }
    }
    let mut addrs: BTreeSet<(u64, u64, u64, String, String)> = BTreeSet::new();
    let opt = |s: &str| if s == "-" { u64::MAX } else { num(s) };
    for r in rows(&ex, "addresses", "address") {
        if get(&r, "addr") == "-" {
            continue;
        }
        let account = u32::try_from(num(get(&r, "account"))).expect("u32 account");
        en.branches
            .entry(account)
            .or_default()
            .insert(opt(get(&r, "branch")));
        addrs.insert((
            u64::from(account),
            opt(get(&r, "branch")),
            opt(get(&r, "index")),
            text(get(&r, "addr")),
            get(&r, "id").to_owned(),
        ));
    }
    en.addresses = addrs.into_iter().map(|(_, _, _, a, id)| (a, id)).collect();
    // The tree of each transaction's outputs: the stake tree for every
    // transaction that is not regular.
    let mut tree: BTreeMap<String, i8> = BTreeMap::new();
    let mut stake: Vec<(String, TxType, String)> = Vec::new();
    let mut tree_of = |en: &mut Entities, hash: &str, raw: &str, height: Option<i64>| {
        let bytes = purse_export_check::decode_hex(raw).expect("raw transaction");
        let rec = TxRecord::new(&bytes, 0).expect("a stored transaction decodes");
        let t = i8::from(rec.tx_type() != TxType::Regular);
        tree.insert(hash.to_owned(), t);
        let prev = prev_outpoints(&rec);
        // A vote spends its ticket in input 1, a revocation in input 0.
        let ticket = match rec.tx_type() {
            TxType::SSGen => prev.get(1).map(|(h, _)| h.clone()),
            TxType::SSRtx => prev.first().map(|(h, _)| h.clone()),
            _ => None,
        };
        if let Some(ticket) = ticket {
            stake.push((hash.to_owned(), rec.tx_type(), ticket));
        }
        en.heights.insert(hash.to_owned(), height);
        en.spends.insert(hash.to_owned(), prev);
    };
    let mut mined = BTreeSet::new();
    for r in rows(&ex, "txs", "tx") {
        let height = get(&r, "height").parse().expect("height");
        tree_of(&mut en, get(&r, "hash"), get(&r, "raw"), Some(height));
        mined.insert((get(&r, "hash").to_owned(), get(&r, "block").to_owned()));
    }
    en.mined = mined.into_iter().collect();
    for r in rows(&ex, "txs", "utx") {
        tree_of(&mut en, get(&r, "hash"), get(&r, "raw"), None);
        en.unmined.push(get(&r, "hash").to_owned());
    }
    for (hash, ty, ticket) in stake {
        let height = en.heights.get(&hash).copied().flatten();
        en.redeemers.insert(ticket, (ty, height));
    }
    for r in rows(&ex, "tickets", "ticket") {
        en.tickets.insert(get(&r, "hash").to_owned());
    }
    for r in rows(&ex, "unpublished", "unpublished") {
        en.unpublished.push(get(&r, "hash").to_owned());
    }
    for r in rows(&ex, "multisig", "multisig") {
        en.multisig.push(MultisigOut {
            tx: get(&r, "tx").to_owned(),
            index: u32::try_from(num(get(&r, "index"))).expect("u32 index"),
            block: get(&r, "block").to_owned(),
            spent: get(&r, "spent") == "1",
            height: num(get(&r, "height")),
            spender: Some(get(&r, "sptx"))
                .filter(|s| *s != "-")
                .map(str::to_owned),
        });
    }
    let mut outs: BTreeSet<(String, u32)> = BTreeSet::new();
    for (section, ty) in [
        ("credits", "credit"),
        ("ucredits", "ucredit"),
        ("multisig", "multisig"),
        ("commitments", "commitment"),
    ] {
        for r in rows(&ex, section, ty) {
            let index = u32::try_from(num(get(&r, "index"))).expect("u32 index");
            if let Some(a) = r.get("account").filter(|a| **a != "-") {
                en.credit_accounts
                    .insert(u32::try_from(num(a)).expect("u32 account"));
            }
            outs.insert((get(&r, "tx").to_owned(), index));
        }
    }
    en.outpoints = outs
        .into_iter()
        .map(|(h, i)| {
            let t = tree.get(&h).copied().unwrap_or(0);
            (h, i, t)
        })
        .collect();
    en.tip = rows(&ex, "derived", "tipheight")
        .first()
        .map_or(0, |r| get(r, "height").parse().expect("tip height"));
    for r in rows(&ex, "vsp", "vspticket") {
        en.vsp_tickets.push(get(&r, "ticket").to_owned());
        en.vsp_statuses.push(num(get(&r, "status")));
    }
    for r in rows(&ex, "vsp", "vsphost") {
        en.vsp_hosts.push(text(get(&r, "host")));
    }
    for r in rows(&ex, "treasury", "tspendpolicy") {
        en.tspend.push(get(&r, "tspend").to_owned());
    }
    for r in rows(&ex, "treasury", "treasurypolicy") {
        en.pikeys.push(get(&r, "key").to_owned());
    }
    for r in rows(&ex, "treasury", "vsptspendpolicy") {
        en.vsp_tspend
            .push((get(&r, "ticket").to_owned(), get(&r, "tspend").to_owned()));
    }
    for r in rows(&ex, "treasury", "vsptreasurypolicy") {
        en.vsp_pikeys
            .push((get(&r, "ticket").to_owned(), get(&r, "key").to_owned()));
    }
    for r in rows(&ex, "agendas", "agenda") {
        en.agendas
            .push((num(get(&r, "version")), text(get(&r, "agenda"))));
    }
    for r in rows(&ex, "agendas", "ticketagenda") {
        en.ticket_agendas.push((
            get(&r, "ticket").to_owned(),
            num(get(&r, "version")),
            text(get(&r, "agenda")),
        ));
    }
    en
}

/// The sweep's reads over `en` on `network`, in order: the address
/// manager's, the transaction store's, then the auxiliary records'.
pub fn sweep_ops(network: &str, en: &Entities) -> Vec<Value> {
    let mut ops = vec![
        json!({"op": "mgr.for_each_account"}),
        json!({"op": "mgr.last_account"}),
        json!({"op": "mgr.last_imported_account"}),
    ];
    for (n, name) in &en.accounts {
        ops.push(json!({"op": "mgr.account_properties", "account": n}));
        ops.push(json!({"op": "mgr.account_name", "account": n}));
        ops.push(json!({"op": "mgr.lookup_account", "name": name}));
        ops.push(json!({"op": "mgr.account_extended_pub_key", "account": n}));
        ops.push(json!({"op": "mgr.for_each_account_address", "account": n}));
    }
    for (addr, id) in &en.addresses {
        ops.push(json!({"op": "mgr.address", "addr": addr}));
        ops.push(json!({"op": "mgr.addr_account", "addr": addr}));
        ops.push(json!({"op": "mgr.exists_hash160", "hash160": id}));
        ops.push(json!({"op": "mgr.have_private_key", "addr": addr}));
        ops.push(json!({"op": "mgr.redeem_script", "addr": addr}));
    }
    ops.push(json!({"op": "store.main_chain_tip"}));
    let txs = en
        .mined
        .iter()
        .map(|(h, b)| (h, Some(b)))
        .chain(en.unmined.iter().map(|h| (h, None)));
    for (h, block) in txs {
        ops.push(json!({"op": "store.tx_details", "tx": h}));
        let mut unique = json!({"op": "store.unique_tx_details", "tx": h});
        if let Some(b) = block {
            unique["block"] = json!(b);
        }
        ops.push(unique);
        ops.push(json!({"op": "store.ticket_details", "tx": h}));
        ops.push(json!({"op": "store.tx_block_height", "tx": h}));
        ops.push(json!({"op": "store.exists_tx", "tx": h}));
    }
    for (h, index, tree) in &en.outpoints {
        let op = json!({"tx": h, "index": index, "tree": tree});
        for mempool in [false, true] {
            ops.push(
                json!({"op": "store.unspent_output", "outpoint": op, "include_mempool": mempool}),
            );
        }
        ops.push(json!({"op": "store.exists_utxo", "outpoint": op}));
        ops.push(json!({"op": "store.is_unspent_outpoint", "outpoint": op}));
        ops.push(json!({"op": "store.spender", "outpoint": op}));
        ops.push(json!({"op": "store.get_multisig_output", "outpoint": op}));
    }
    // Per account: account 0, every account holding a credit, and the
    // last account in the export's order (one without credits in every
    // shape built so far); `AccountBalances` covers the rest.
    let mut balance_accounts: BTreeSet<u32> = en.credit_accounts.clone();
    balance_accounts.insert(0);
    if let Some((n, _)) = en.accounts.last() {
        balance_accounts.insert(*n);
    }
    for minconf in MINCONFS {
        for n in &balance_accounts {
            ops.push(json!({"op": "store.account_balance", "minconf": minconf, "account": n}));
        }
        ops.push(json!({"op": "store.account_balances", "minconf": minconf}));
    }
    ops.push(json!({"op": "store.range_transactions", "begin": 0, "end": -1}));
    ops.push(json!({"op": "store.range_transactions", "begin": -1, "end": 0}));
    ops.push(json!({"op": "store.unmined_txs"}));
    ops.push(json!({"op": "store.iterate_tickets"}));
    let m = ticket_maturity(network);
    for sync in [en.tip - m, en.tip, en.tip + m] {
        for immature in [false, true] {
            ops.push(json!({"op": "store.unspent_tickets", "syncheight": sync, "include_immature": immature}));
        }
    }
    ops.push(json!({"op": "udb.tspend_policies"}));
    ops.push(json!({"op": "udb.vsp_tspend_policies"}));
    ops.push(json!({"op": "udb.treasury_key_policies"}));
    ops.push(json!({"op": "udb.vsp_treasury_key_policies"}));
    for status in 0..=LAST_FEE_STATUS {
        ops.push(json!({"op": "udb.get_vsp_tickets_by_fee_status", "status": status}));
    }
    for t in &en.vsp_tickets {
        ops.push(json!({"op": "udb.get_vsp_ticket", "ticket": t}));
    }
    for h in &en.vsp_hosts {
        ops.push(json!({"op": "udb.get_vsp_pub_key", "host": h}));
    }
    // Host ids count from 1; one past the last is missing.
    for id in 1..=en.vsp_hosts.len() + 1 {
        ops.push(json!({"op": "udb.get_vsp_host", "id": id}));
    }
    for t in &en.tspend {
        ops.push(json!({"op": "udb.tspend_policy", "tspend": t}));
    }
    for k in &en.pikeys {
        ops.push(json!({"op": "udb.treasury_key_policy", "pikey": k}));
    }
    for (t, s) in &en.vsp_tspend {
        ops.push(json!({"op": "udb.vsp_tspend_policy", "ticket": t, "tspend": s}));
    }
    for (t, k) in &en.vsp_pikeys {
        ops.push(json!({"op": "udb.vsp_treasury_key_policy", "ticket": t, "pikey": k}));
    }
    for (v, a) in &en.agendas {
        ops.push(json!({"op": "udb.default_agenda_preference", "version": v, "agenda": a}));
    }
    for (t, v, a) in &en.ticket_agendas {
        ops.push(
            json!({"op": "udb.ticket_agenda_preference", "ticket": t, "version": v, "agenda": a}),
        );
    }
    ops
}

/// `script` with the sweep over the entities of `export` (the final
/// logical export of a run of `script`) appended, named as swept.
pub fn sweep(script: &Value, export: &str) -> Value {
    let network = script["setup"]["network"]
        .as_str()
        .expect("setup.network")
        .to_owned();
    let en = entities(export);
    let mut s = script.clone();
    let name = s["name"].as_str().unwrap_or_default().to_owned();
    s["name"] = json!(format!("{name}, then the udb-level sweep"));
    let ops = s["ops"].as_array_mut().expect("ops");
    ops.extend(sweep_ops(&network, &en));
    s
}

/// The `wallet`-level query sweep (Phase 5 Slice P3) over `en` on `network`,
/// wrapped in `wallet.open` .. `wallet.close`.
pub fn wallet_sweep_ops(network: &str, en: &Entities) -> Vec<Value> {
    let (maturity, expiry) = ticket_params(network);
    let mut ops = vec![
        json!({"op": "wallet.open"}),
        json!({"op": "wallet.accounts"}),
    ];

    let mut balance_accounts: BTreeSet<u32> = en.credit_accounts.clone();
    balance_accounts.insert(0);
    if let Some((n, _)) = en.accounts.last() {
        balance_accounts.insert(*n);
    }
    for minconf in MINCONFS {
        ops.push(json!({"op": "wallet.account_balances", "minconf": minconf}));
        ops.push(json!({"op": "wallet.total_received_for_accounts", "minconf": minconf}));
        for n in &balance_accounts {
            ops.push(json!({"op": "wallet.account_balance", "account": n, "minconf": minconf}));
        }
    }

    ops.push(json!({"op": "wallet.sorted_active_payment_addresses"}));
    for (addr, _) in en.addresses.iter().take(16) {
        ops.push(json!({"op": "wallet.total_received_for_addr", "addr": addr, "minconf": 0}));
        ops.push(json!({"op": "wallet.total_received_for_addr", "addr": addr, "minconf": 1}));
    }
    let pk_hashes: Vec<&str> = en
        .addresses
        .iter()
        .map(|(_, id)| id.as_str())
        .filter(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .take(8)
        .collect();
    if !pk_hashes.is_empty() {
        ops.push(json!({"op": "wallet.list_address_transactions", "pk_hashes": pk_hashes}));
    }
    ops.push(json!({"op": "wallet.list_address_transactions", "pk_hashes": []}));

    ops.push(json!({"op": "wallet.unmined_transactions"}));
    ops.push(json!({"op": "wallet.list_all_transactions"}));
    ops.push(json!({"op": "wallet.list_transactions", "from": 0, "count": 10}));
    ops.push(json!({"op": "wallet.list_transactions", "from": 2, "count": 5}));
    ops.push(json!({
        "op": "wallet.list_since_block",
        "start": 0,
        "end": -1,
        "sync_height": en.tip
    }));
    ops.push(json!({
        "op": "wallet.list_since_block",
        "start": en.tip / 2,
        "end": -1,
        "sync_height": en.tip
    }));
    ops.push(json!({"op": "wallet.get_transactions"}));
    ops.push(json!({
        "op": "wallet.get_transactions",
        "start": {"height": 0},
        "end": {"height": -1}
    }));
    ops.push(json!({
        "op": "wallet.get_transactions",
        "start": {"height": -1},
        "end": {"height": 0}
    }));

    let mut all_txs: Vec<&str> = en
        .mined
        .iter()
        .map(|(h, _)| h.as_str())
        .chain(en.unmined.iter().map(String::as_str))
        .collect();
    all_txs.sort_unstable();
    all_txs.dedup();
    if !all_txs.is_empty() {
        let mut by_hashes: Vec<&str> = all_txs.iter().copied().take(8).collect();
        by_hashes.push("0000000000000000000000000000000000000000000000000000000000000001");
        ops.push(json!({"op": "wallet.get_transactions_by_hashes", "txs": by_hashes}));
    }
    for h in &all_txs {
        ops.push(json!({"op": "wallet.tx_block", "tx": h}));
        ops.push(json!({"op": "wallet.tx_confirms", "tx": h}));
        ops.push(json!({"op": "wallet.transaction_summary", "tx": h}));
        ops.push(json!({"op": "wallet.list_transaction_details", "tx": h}));
    }

    ops.push(json!({"op": "wallet.list_unspent", "minconf": 0, "maxconf": i32::MAX}));
    ops.push(json!({"op": "wallet.list_unspent", "minconf": 1, "maxconf": i32::MAX}));
    ops.push(json!({"op": "wallet.list_unspent", "minconf": 0, "maxconf": 6}));
    ops.push(json!({
        "op": "wallet.list_unspent",
        "minconf": 0,
        "maxconf": i32::MAX,
        "account": "default"
    }));
    if let Some((addr, _)) = en.addresses.first() {
        ops.push(json!({
            "op": "wallet.list_unspent",
            "minconf": 0,
            "maxconf": i32::MAX,
            "addresses": [addr]
        }));
    }

    for (h, index, tree) in &en.outpoints {
        let op = json!({"tx": h, "index": index, "tree": tree});
        ops.push(json!({"op": "wallet.output_info", "outpoint": op}));
        ops.push(json!({"op": "wallet.unspent_output", "outpoint": op, "include_mempool": false}));
        ops.push(json!({"op": "wallet.unspent_output", "outpoint": op, "include_mempool": true}));
        ops.push(json!({"op": "wallet.spender", "outpoint": op}));
    }

    ops.push(json!({"op": "wallet.stake_info"}));
    ops.push(json!({"op": "wallet.get_tickets"}));
    ops.push(json!({
        "op": "wallet.get_tickets",
        "start": {"height": 0},
        "end": {"height": -1}
    }));
    for t in &en.tickets {
        ops.push(json!({"op": "wallet.get_ticket_info", "tx": t}));
    }
    if let Some(non_ticket) = all_txs.iter().find(|h| !en.tickets.contains(**h)) {
        ops.push(json!({"op": "wallet.get_ticket_info", "tx": non_ticket}));
    }
    // On chains long enough that Go's startBlockNum = tip - expiry - maturity + 8 >= 0,
    // both sides agree; short-chain OQ7 (a) clamping is pinned separately.
    if en.tip >= expiry + maturity - 8 {
        ops.push(json!({"op": "wallet.for_unspent_unexpired_tickets"}));
    }

    ops.push(json!({"op": "wallet.close"}));
    ops
}

/// `script` with the `wallet`-level query sweep over the entities of `export`
/// appended, named as wallet-swept.
pub fn wallet_sweep(script: &Value, export: &str) -> Value {
    let network = script["setup"]["network"]
        .as_str()
        .expect("setup.network")
        .to_owned();
    let en = entities(export);
    let mut s = script.clone();
    let name = s["name"].as_str().unwrap_or_default().to_owned();
    s["name"] = json!(format!("{name}, then the wallet-level query sweep"));
    let ops = s["ops"].as_array_mut().expect("ops");
    ops.extend(wallet_sweep_ops(&network, &en));
    s
}

/// The number of operations of each name in `ops`.
pub fn op_counts(ops: &[Value]) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for o in ops {
        *m.entry(o["op"].as_str().unwrap_or_default().to_owned())
            .or_insert(0) += 1;
    }
    m
}

/// A script's operations in order, each group's members (its `ops`)
/// after the group.
pub fn script_ops(script: &Value) -> Vec<Value> {
    let mut ops = Vec::new();
    for op in script["ops"].as_array().expect("ops") {
        ops.push(op.clone());
        if let Some(members) = op["ops"].as_array() {
            ops.extend(members.iter().cloned());
        }
    }
    ops
}

/// The first imported account number (`udb.ImportedAddrAccount + 1`):
/// `ImportXpubAccount` and `ImportVotingAccount` number the accounts they
/// import from here, in import order.
const FIRST_IMPORTED: u64 = 0x8000_0000;

/// Whether `ops` rename an account that an earlier `import_xpub_account`
/// imported, its number taken from the order of the imports (each one
/// accepted, which the shape's checks on its store confirm).
fn renames_an_xpub_account(ops: &[Value]) -> bool {
    let mut next = FIRST_IMPORTED;
    let mut xpubs = BTreeSet::new();
    for o in ops {
        match o["op"].as_str() {
            Some("mgr.import_xpub_account") => {
                xpubs.insert(next);
                next += 1;
            }
            Some("mgr.import_voting_account") => next += 1,
            Some("mgr.rename_account")
                if o["account"].as_u64().is_some_and(|n| xpubs.contains(&n)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// What `script` lacks of `shape`'s definition, one line each, empty when
/// nothing: a defining operation run fewer times than the shape's count
/// ([`ShapeDef::defining`]); for a shape holding accounts, no rename of an
/// imported xpub account; for a shape holding tickets, extends of the main
/// chain (a counted call connecting its `count` blocks, ADR-0002 addendum
/// 2026-11-27) connecting fewer blocks than `TicketExpiry +
/// TicketMaturity + 1`, the least tip at which a ticket, mined at height 1
/// at the earliest, is expired; for a shape holding multisig outputs, no
/// rollback reaching a block that holds a multisig output or a mined spend
/// of one ([`multisig_rollbacks`]); for a shape holding unmined chains, no
/// mined double spend of an unmined transaction that has an unmined child
/// ([`mined_double_spends`]). These are read from the script's operations
/// and arguments alone; the states the run reaches are checked on the
/// shape's store by [`check_entities`] and on the run's records by
/// [`check_run`].
pub fn missing_definition(shape: &ShapeDef, script: &Value) -> Vec<String> {
    let ops = script_ops(script);
    let counts = op_counts(&ops);
    let mut missing = Vec::new();
    for (op, least) in shape.defining {
        let n = counts.get(*op).copied().unwrap_or(0);
        if n < *least {
            missing.push(format!("{op} runs {n} times, the shape runs it {least}"));
        }
    }
    let kinds: &[Kind] = if shape.kind == Kind::Combined {
        &COMBINED_KINDS
    } else {
        std::slice::from_ref(&shape.kind)
    };
    if kinds.contains(&Kind::Accounts) && !renames_an_xpub_account(&ops) {
        missing.push("no mgr.rename_account of an imported xpub account".to_owned());
    }
    if kinds.contains(&Kind::Tickets) {
        let (m, e) = ticket_params(shape.network);
        let blocks: i64 = ops
            .iter()
            .filter(|o| o["op"] == "store.extend_main_chain")
            .map(|o| o["count"].as_i64().unwrap_or(1))
            .sum();
        let least = e + m + 1;
        if blocks < least {
            missing.push(format!(
                "store.extend_main_chain connects {blocks} blocks, an expired \
                 revocation needs {least}"
            ));
        }
    }
    if kinds.contains(&Kind::Multisig) && multisig_rollbacks(&ops).is_empty() {
        missing.push(
            "no store.rollback reaching a block that holds a multisig output or \
             a mined spend of one"
                .to_owned(),
        );
    }
    if kinds.contains(&Kind::Unmined) && mined_double_spends(&ops).is_empty() {
        missing.push(
            "no store.insert_mined_tx double-spending an unmined transaction \
             that has an unmined child"
                .to_owned(),
        );
    }
    missing
}

/// The previous outpoints a `tx.build` operation names: the transaction
/// (a label or a hash, as the script writes it) and the output index.
fn build_inputs(op: &Value) -> Vec<(String, u64)> {
    op["inputs"]
        .as_array()
        .map(|inputs| {
            inputs
                .iter()
                .filter_map(|i| {
                    let prev = &i["prev"];
                    Some((prev["tx"].as_str()?.to_owned(), prev["index"].as_u64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The positions in `ops` of each `store.rollback` that reaches a block
/// holding a multisig output (`store.add_multisig_out` with a block) or a
/// mined spend of one (`store.spend_multisig_out` whose spender was
/// inserted mined), connected before it and still on the main chain: its
/// height is at or below that block's. Heights follow the extends (one
/// block each, `count` blocks for a counted call, or the `height` or
/// `parent` an extend names) and the rollbacks before it.
pub fn multisig_rollbacks(ops: &[Value]) -> Vec<usize> {
    let mut tip: i64 = 0;
    let mut heights: BTreeMap<&str, i64> = BTreeMap::new();
    let mut mined_at: BTreeMap<&str, i64> = BTreeMap::new();
    // The heights of the connected blocks holding a multisig output or a
    // mined spend of one.
    let mut multisig: Vec<i64> = Vec::new();
    let mut found = Vec::new();
    let block = |o: &Value, heights: &BTreeMap<&str, i64>| {
        o["block"].as_str().and_then(|b| heights.get(b).copied())
    };
    for (at, o) in ops.iter().enumerate() {
        match o["op"].as_str() {
            Some("store.extend_main_chain") => {
                if let Some(n) = o["count"].as_i64() {
                    tip += n;
                } else if o.get("again").is_none() {
                    let h = o["height"].as_i64().unwrap_or_else(|| {
                        o["parent"]
                            .as_str()
                            .and_then(|p| heights.get(p))
                            .map_or(tip + 1, |p| p + 1)
                    });
                    if let Some(l) = o["label"].as_str() {
                        heights.insert(l, h);
                    }
                    tip = h;
                }
            }
            Some("store.insert_mined_tx") => {
                if let (Some(t), Some(h)) = (o["tx"].as_str(), block(o, &heights)) {
                    mined_at.insert(t, h);
                }
            }
            Some("store.add_multisig_out") => multisig.extend(block(o, &heights)),
            Some("store.spend_multisig_out") => {
                multisig.extend(o["spender"].as_str().and_then(|t| mined_at.get(t)));
            }
            Some("store.rollback") => {
                let Some(h) = o["height"].as_i64() else {
                    continue;
                };
                if multisig.iter().any(|m| *m >= h && *m <= tip) {
                    found.push(at);
                }
                multisig.retain(|m| *m < h);
                tip = tip.min(h - 1);
            }
            _ => {}
        }
    }
    found
}

/// The labels of the mined double spends in `ops`: each transaction
/// inserted mined (`store.insert_mined_tx`) that spends an outpoint an
/// earlier, different transaction inserted unmined
/// (`store.insert_mem_pool_tx`) spends, that unmined transaction having a
/// child inserted unmined before the mined one (the chain the double
/// spend removes).
pub fn mined_double_spends(ops: &[Value]) -> Vec<String> {
    let mut inputs: BTreeMap<&str, Vec<(String, u64)>> = BTreeMap::new();
    let mut unmined: Vec<&str> = Vec::new();
    let mut found = Vec::new();
    for o in ops {
        match o["op"].as_str() {
            Some("tx.build") => {
                if let Some(l) = o["label"].as_str() {
                    inputs.insert(l, build_inputs(o));
                }
            }
            Some("store.insert_mem_pool_tx") => unmined.extend(o["tx"].as_str()),
            Some("store.insert_mined_tx") => {
                let Some(m) = o["tx"].as_str() else {
                    continue;
                };
                let spent = inputs.get(m).cloned().unwrap_or_default();
                let conflicts = unmined.iter().any(|x| {
                    *x != m
                        && inputs
                            .get(x)
                            .is_some_and(|i| i.iter().any(|p| spent.contains(p)))
                        && unmined
                            .iter()
                            .any(|y| inputs.get(y).is_some_and(|i| i.iter().any(|(t, _)| t == x)))
                });
                if conflicts && !found.iter().any(|f| f == m) {
                    found.push(m.to_owned());
                }
            }
            _ => {}
        }
    }
    found
}

/// Checks a run of `shape`'s script (`results`, one record per operation
/// of `script`) whose store's entities are `en`: what [`check_entities`]
/// checks, and the effects that the store alone does not show, read from
/// the run's records. For a shape holding multisig outputs, a rollback
/// (its record lists the transactions it took out of the main chain) took
/// back a mined spend of a multisig output that the store now holds
/// unspent in a block still mined, and took back a transaction whose
/// multisig output the store holds mined again in a block the rollback did
/// not remove. For a shape holding unmined chains, a transaction the
/// script inserted unmined is gone from the store, with a child inserted
/// unmined, while a mined transaction of the store spends an outpoint it
/// spent: a double spend removed it.
///
/// # Panics
///
/// When they do not hold.
pub fn check_run(shape: &ShapeDef, script: &Value, results: &[Value], en: &Entities) {
    check_entities(shape, en);
    let what = shape.script;
    let ops = script["ops"].as_array().expect("ops");
    assert_eq!(results.len(), ops.len(), "{what}: one record per operation");
    // Each built transaction's hash and previous outpoints, by label.
    let mut built: BTreeMap<&str, (String, Outpoints)> = BTreeMap::new();
    for (o, r) in ops.iter().zip(results) {
        if o["op"] == "tx.build" {
            let (Some(l), Some(h), Some(raw)) = (
                o["label"].as_str(),
                r["ok"]["hash"].as_str(),
                r["ok"]["tx"].as_str(),
            ) else {
                continue;
            };
            let bytes = purse_export_check::decode_hex(raw).expect("built transaction");
            let rec = TxRecord::new(&bytes, 0).expect("a built transaction decodes");
            built.insert(l, (h.to_owned(), prev_outpoints(&rec)));
        }
    }
    // A label's hash; a value that is no label is a hash already.
    let hash = |t: &str| {
        built
            .get(t)
            .map_or_else(|| t.to_owned(), |(h, _)| h.clone())
    };
    let kinds: &[Kind] = if shape.kind == Kind::Combined {
        &COMBINED_KINDS
    } else {
        std::slice::from_ref(&shape.kind)
    };
    if kinds.contains(&Kind::Multisig) {
        let (mut rolled_txs, mut rolled_blocks) = (BTreeSet::new(), BTreeSet::new());
        for (o, r) in ops.iter().zip(results) {
            if o["op"] == "store.rollback" {
                for b in r["ok"].as_array().into_iter().flatten() {
                    rolled_blocks.extend(b["block"].as_str().map(str::to_owned));
                    for t in b["txs"].as_array().into_iter().flatten() {
                        rolled_txs.extend(t.as_str().map(str::to_owned));
                    }
                }
            }
        }
        // The store's multisig output at a script's outpoint, mined in a
        // block the rollbacks did not remove.
        let mined_output = |o: &Value| {
            let (t, i) = (o["tx"].as_str()?, o["index"].as_u64()?);
            let t = hash(t);
            en.multisig.iter().find(|m| {
                m.tx == t
                    && u64::from(m.index) == i
                    && m.height > 0
                    && !rolled_blocks.contains(&m.block)
            })
        };
        let spend_undone = ops.iter().any(|o| {
            o["op"] == "store.spend_multisig_out"
                && o["spender"]
                    .as_str()
                    .is_some_and(|s| rolled_txs.contains(&hash(s)))
                && mined_output(&o["outpoint"]).is_some_and(|m| !m.spent)
        });
        assert!(
            spend_undone,
            "{what}: no mined multisig spend rolled back, its output unspent \
             (rolled back: {rolled_txs:?})"
        );
        let mined_again = ops.iter().any(|o| {
            o["op"] == "store.add_multisig_out"
                && o["tx"]
                    .as_str()
                    .is_some_and(|t| rolled_txs.contains(&hash(t)))
                && mined_output(o).is_some()
        });
        assert!(
            mined_again,
            "{what}: no multisig output rolled back and mined again \
             (rolled back: {rolled_txs:?})"
        );
    }
    if kinds.contains(&Kind::Unmined) {
        let inserted: Vec<&(String, Outpoints)> = ops
            .iter()
            .filter(|o| o["op"] == "store.insert_mem_pool_tx")
            .filter_map(|o| built.get(o["tx"].as_str()?))
            .collect();
        let gone = |h: &String| !en.heights.contains_key(h);
        let removed = inserted.iter().any(|(x, xp)| {
            gone(x)
                && en.mined.iter().any(|(m, _)| {
                    m != x
                        && en
                            .spends
                            .get(m)
                            .is_some_and(|mp| mp.iter().any(|p| xp.contains(p)))
                })
                && inserted
                    .iter()
                    .any(|(y, yp)| gone(y) && yp.iter().any(|(t, _)| t == x))
        });
        assert!(
            removed,
            "{what}: no unmined transaction and child removed by a mined double spend"
        );
    }
}
