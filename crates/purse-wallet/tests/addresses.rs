// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The address buffers and issuance against dcrwallet's behaviour as the
//! source gives it (`wallet/addresses.go`, `wallet/wallet.go`): the three
//! gap policies, failed allocations, the readers, the change sources and
//! `watchHDAddrs`; and the recorded divergences: the last returned child
//! persisted with each issuance (OQ4 (b), QK-0253, QK-0792), the
//! `SyncLastReturnedAddress` cursor changed only after the commit (OQ6
//! (b)), the ignore policy's gap limit of 0 (QK-0270), the `--watchlast`
//! wraparound fixed (QK-0138, QK-0248) and the lock order (QK-0255).
//!
//! Expected texts are Go's, rendered with the daemon's separator `:: `;
//! they come from the pinned source, not from a run of Go here.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts and indexes"
)]

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;

use dcroxide_txscript::stdaddr::{self, Address};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind, Op};
use purse_snacl::{Limits, OsRandom};
use purse_store::Store;
use purse_txauthor::ChangeSource;
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_wallet::{
    AccountBranchChild, AccountBranchChildUpdates, AccountKind, AddressUpdates, BranchCursor,
    Config, Ctx, FilterLoad, GapPolicy, P2pkhChangeSource, P2pkhTreasuryChangeSource,
    ScriptedBackend, ScriptedError, Wallet, derive_branches, derive_child_addresses,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store, test_wallet};

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

fn simnet() -> dcroxide_chaincfg::Params {
    dcroxide_chaincfg::simnet_params()
}

fn cfg(gap_limit: u32) -> Config {
    Config {
        gap_limit,
        ..basic_config()
    }
}

/// A simnet wallet on a store the caller keeps, to reopen it.
fn wallet_on(store: &Arc<Store>, cfg: Config) -> Wallet {
    Wallet::open(
        Arc::clone(store),
        simnet(),
        PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open")
}

fn new_store() -> Arc<Store> {
    let store = memory_store();
    purse_wallet::create(
        &store,
        &simnet(),
        PUB_PASS,
        PRIV_PASS,
        Some(&[7u8; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    Arc::new(store)
}

fn ext(w: &Wallet, account: u32, policy: GapPolicy) -> Result<u32, AnyError> {
    w.new_external_address(&Ctx::background(), account, policy)
        .map(|a| a.path().2)
}

fn int(w: &Wallet, account: u32, policy: GapPolicy) -> Result<u32, AnyError> {
    w.new_internal_address(&Ctx::background(), account, policy)
        .map(|a| a.path().2)
}

fn props(w: &Wallet, account: u32) -> purse_udb::addrmgr::AccountProperties {
    let tx = w.store().read().expect("read");
    w.manager()
        .account_properties(&mut &tx, account)
        .expect("properties")
}

/// Marks the external child `child` of account 0 used, as the syncers do.
fn mark_used(w: &Wallet, branch: u32, child: u32) {
    let addr = w.address_at_idx(0, branch, child).expect("address");
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            // The row exists once the branch was synced up to it.
            w.manager()
                .sync_account_to_addr_index(tx, 0, child, branch)?;
            let ma = w.manager().address(tx, addr.address())?;
            w.mark_used_address(&Op::new("test"), tx, &ma)
        })
        .expect("mark used");
}

const GAP_ERROR: &str = "wallet.NewExternalAddress: policy violation: generating next address violates the unused address gap limit policy";

// ---- the gap policies ----

#[test]
fn the_three_gap_policies() {
    let w = test_wallet(simnet(), cfg(3), None);
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (0, 0));
    for want in 0..3 {
        assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), want);
    }
    // The gap limit is reached: the error policy fails and changes nothing.
    let err = ext(&w, 0, GapPolicy::Error).unwrap_err();
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(render(&err), GAP_ERROR);
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (3, 0));
    // The ignore policy goes on past it.
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 3);
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 4);
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (5, 0));
    // The wrap policy starts again after the last used child (none).
    assert_eq!(ext(&w, 0, GapPolicy::Wrap).unwrap(), 0);
    assert_eq!(ext(&w, 0, GapPolicy::Wrap).unwrap(), 1);
    // The internal branch is separate.
    for want in [0, 1, 2, 0] {
        assert_eq!(int(&w, 0, GapPolicy::Wrap).unwrap(), want);
    }
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (2, 1));
    // The issued children's rows are recorded.
    let tx = w.store().read().unwrap();
    for child in 0..5 {
        let a = w.address_at_idx(0, 0, child).unwrap();
        assert!(
            w.manager().address(&mut &tx, a.address()).is_ok(),
            "{child}"
        );
    }
}

#[test]
fn a_used_address_moves_the_wrap_point() {
    let w = test_wallet(simnet(), cfg(3), None);
    for _ in 0..3 {
        ext(&w, 0, GapPolicy::Error).unwrap();
    }
    mark_used(&w, 0, 1);
    // The buffers learn the last used child from the database through
    // watchHDAddrs (Go's syncers call it); until then the cursor stays.
    assert_eq!(
        w.address_buffer_state(0).unwrap()[0],
        BranchCursor {
            last_used: u32::MAX,
            cursor: 3,
            last_watched: 0
        }
    );
    let backend = ScriptedBackend::default();
    w.watch_hd_addrs(&Ctx::background(), true, &backend)
        .unwrap();
    let [e, _] = w.address_buffer_state(0).unwrap();
    assert_eq!((e.last_used, e.cursor), (1, 1));
    assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), 3);
    assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), 4);
    assert!(ext(&w, 0, GapPolicy::Error).is_err());
    assert_eq!(ext(&w, 0, GapPolicy::Wrap).unwrap(), 2);
}

#[test]
fn gap_limit_zero() {
    let w = test_wallet(simnet(), cfg(0), None);
    assert_eq!(
        render(&ext(&w, 0, GapPolicy::Error).unwrap_err()),
        GAP_ERROR
    );
    // Wrap: always the child after the last used one (QK-0270, reproduced).
    for _ in 0..3 {
        assert_eq!(ext(&w, 0, GapPolicy::Wrap).unwrap(), 0);
    }
    // Ignore: a Policy error where Go divides by zero (QK-0270, Rule 2).
    let err = ext(&w, 0, GapPolicy::Ignore).unwrap_err();
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(
        render(&err),
        "wallet.NewExternalAddress: policy violation: the ignore gap policy cannot be used with a gap limit of 0"
    );
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (1, 0));
}

#[test]
fn the_ignore_policy_loads_each_new_run_into_the_filter() {
    let w = test_wallet(simnet(), cfg(3), None);
    let backend = Arc::new(ScriptedBackend::default());
    // No backend: issuing past the gap loads nothing.
    for want in 0..4 {
        assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), want);
    }
    w.set_network_backend(Some(backend.clone()));
    // Cursor 4, 5: no load; cursor 6 (a multiple of the gap): a load of 6, 7, 8.
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 4);
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 5);
    assert!(backend.filter_loads().is_empty());
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 6);
    let want: Vec<String> = (6..9)
        .map(|c| w.address_at_idx(0, 0, c).unwrap().to_string())
        .collect();
    assert_eq!(
        backend.filter_loads(),
        vec![FilterLoad {
            reload: false,
            addrs: want,
            outpoints: vec![]
        }]
    );
    // A failing load fails the issuance, unwrapped, with the cursor kept.
    for _ in 0..2 {
        ext(&w, 0, GapPolicy::Ignore).unwrap();
    }
    backend.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "no filter")));
    let err = ext(&w, 0, GapPolicy::Ignore).unwrap_err();
    assert_eq!(render(&err), "no filter");
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (9, 0));
    assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), 9);
}

// ---- persistence (OQ4 (b)) ----

/// QK-0253 and QK-0792: the last returned child is persisted with each
/// issuance, so a reopened wallet goes on after it. dcrwallet at the pin
/// issues children 0 and 1 again here, and after the ignore-policy run
/// its watch range stops at the database's last returned child (none)
/// plus the gap limit.
#[test]
fn the_last_returned_child_survives_a_reopen() {
    let store = new_store();
    {
        let w = wallet_on(&store, cfg(3));
        assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), 0);
        assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), 1);
        assert_eq!(int(&w, 0, GapPolicy::Error).unwrap(), 0);
        let p = props(&w, 0);
        assert_eq!(
            (
                p.last_returned_external_index,
                p.last_returned_internal_index
            ),
            (1, 0)
        );
    }
    let w = wallet_on(&store, cfg(3));
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (2, 1));
    assert_eq!(ext(&w, 0, GapPolicy::Error).unwrap(), 2);
    // The gap counts from the persisted children.
    assert!(ext(&w, 0, GapPolicy::Error).is_err());
    for want in 3..8 {
        assert_eq!(ext(&w, 0, GapPolicy::Ignore).unwrap(), want);
    }
    drop(w);
    let w = wallet_on(&store, cfg(3));
    assert_eq!(props(&w, 0).last_returned_external_index, 7);
    // The first watch covers every child issued under the ignore policy
    // (QK-0792): through 7 + 3.
    let backend = ScriptedBackend::default();
    w.watch_hd_addrs(&Ctx::background(), true, &backend)
        .unwrap();
    let ext_addrs: BTreeSet<String> = (0..=10)
        .map(|c| w.address_at_idx(0, 0, c).unwrap().to_string())
        .collect();
    let loaded: BTreeSet<String> = backend
        .filter_loads()
        .into_iter()
        .flat_map(|l| l.addrs)
        .collect();
    assert!(ext_addrs.is_subset(&loaded));
    // Wrapping never lowers the persisted value.
    assert_eq!(ext(&w, 0, GapPolicy::Wrap).unwrap(), 0);
    assert_eq!(props(&w, 0).last_returned_external_index, 7);
}

#[test]
fn deferred_updates_record_nothing_until_written() {
    let store = new_store();
    let w = wallet_on(&store, cfg(20));
    let mut updates = AccountBranchChildUpdates::default();
    let a = w
        .new_change_address_with(
            &Ctx::background(),
            &Op::new("op"),
            &mut AddressUpdates::Deferred(&mut updates),
            b"",
            0,
            GapPolicy::Wrap,
        )
        .unwrap();
    assert_eq!(a.path(), (0, 1, 0));
    assert_eq!(
        updates.0,
        vec![AccountBranchChild {
            account: 0,
            branch: 1,
            child: 0
        }]
    );
    {
        let tx = w.store().read().unwrap();
        assert!(w.manager().address(&mut &tx, a.address()).is_err());
    }
    assert_eq!(props(&w, 0).last_returned_internal_index, u32::MAX);
    updates.update_db(&w, None).unwrap();
    let tx = w.store().read().unwrap();
    assert!(w.manager().address(&mut &tx, a.address()).is_ok());
    drop(tx);
    assert_eq!(props(&w, 0).last_returned_internal_index, 0);
    // In the caller's transaction, which a failure rolls back.
    let r: Result<(), AnyError> = w.store().update(|tx| {
        w.new_change_address_with(
            &Ctx::background(),
            &Op::new("op"),
            &mut AddressUpdates::Tx(tx),
            b"",
            0,
            GapPolicy::Wrap,
        )?;
        Err(purse_errors::new("abandoned"))
    });
    assert!(r.is_err());
    assert_eq!(props(&w, 0).last_returned_internal_index, 0);
    // The cursor moved in memory all the same, as Go's does.
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (0, 2));
}

// ---- errors of the issuers ----

#[test]
fn issuer_errors() {
    let w = test_wallet(simnet(), cfg(20), None);
    let ctx = Ctx::background();
    let r = |e: AnyError| render(&e);
    assert_eq!(
        r(w.new_external_address(&ctx, 7, GapPolicy::Error)
            .unwrap_err()),
        "wallet.NewExternalAddress: item does not exist: no account 7"
    );
    // The imported account has properties but no buffers.
    assert_eq!(
        r(
            w.new_internal_address(&ctx, IMPORTED_ADDR_ACCOUNT, GapPolicy::Error)
                .unwrap_err()
        ),
        "wallet.NewInternalAddress: item does not exist: account 2147483647"
    );
    assert_eq!(
        r(w.address_at_idx(0, 2, 0).unwrap_err()),
        "wallet.AddressAtIdx: invalid operation: branch must be external (0) or internal (1)"
    );
    assert_eq!(
        r(w.address_at_idx(0, 0, 1 << 31).unwrap_err()),
        "wallet.AddressAtIdx: child out of range"
    );
    assert_eq!(
        r(w.address_at_idx(3, 0, 0).unwrap_err()),
        "wallet.AddressAtIdx: item does not exist: account 3"
    );
    assert_eq!(
        r(w.bip0044_branch_next_indexes(3).unwrap_err()),
        "wallet.BIP0044BranchNextIndexes: item does not exist: account 3"
    );
    assert_eq!(
        r(w.current_address(3).unwrap_err()),
        "wallet.CurrentAddress: item does not exist: no account 3"
    );
    // A cancelled context fails unwrapped, before anything is issued.
    let (cctx, cancel) = ctx.with_cancel();
    cancel.cancel();
    assert_eq!(
        r(w.new_external_address(&cctx, 0, GapPolicy::Error)
            .unwrap_err()),
        "context canceled"
    );
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (0, 0));
}

#[test]
fn voting_accounts_are_refused() {
    let w = test_wallet(simnet(), cfg(20), None);
    w.unlock(PRIV_PASS, None).unwrap();
    let master =
        purse_hdkeychain::ExtendedKey::new_master(&[9u8; 32], &simnet()).expect("master key");
    let acct_key = master
        .child(purse_hdkeychain::HARDENED_KEY_START + 44)
        .and_then(|k| k.child(purse_hdkeychain::HARDENED_KEY_START + 1))
        .and_then(|k| k.child(purse_hdkeychain::HARDENED_KEY_START))
        .unwrap();
    let acct = w
        .store()
        .update(|tx| -> Result<u32, AnyError> {
            w.manager()
                .import_voting_account(tx, &acct_key, b"votepass", b"voting")
        })
        .unwrap();
    assert!(acct > IMPORTED_ADDR_ACCOUNT);
    let ctx = Ctx::background();
    let want = "invalid operation: cannot use voting accounts for normal transactions";
    assert_eq!(
        render(
            &w.new_external_address(&ctx, acct, GapPolicy::Error)
                .unwrap_err()
        ),
        format!("wallet.NewExternalAddress: {want}")
    );
    assert_eq!(
        render(&w.new_change_address(&ctx, acct).unwrap_err()),
        format!("wallet.NewChangeAddress: {want}")
    );
    // A wallet opened after the import has buffers for it (Go's Open loads
    // every imported account), so its addresses can be read.
    let store = Arc::clone(w.store());
    drop(w);
    let w = wallet_on(&store, cfg(20));
    let a = w.address_at_idx(acct, 0, 0).unwrap();
    assert_eq!(a.account_kind(), AccountKind::ImportedXpub);
    assert_eq!(a.path(), (0, 0, 0));
    assert_eq!(a.account(), acct);
}

// ---- readers ----

#[test]
fn current_address_and_address_at_idx() {
    let w = test_wallet(simnet(), cfg(20), None);
    let cur = w.current_address(0).unwrap();
    assert_eq!(cur, *w.address_at_idx(0, 0, 0).unwrap().address());
    // CurrentAddress issues nothing.
    assert_eq!(w.current_address(0).unwrap(), cur);
    let a = w
        .new_external_address(&Ctx::background(), 0, GapPolicy::Error)
        .unwrap();
    assert_eq!(*a.address(), cur);
    assert_eq!(a.account_name(), b"default");
    assert_eq!(
        w.current_address(0).unwrap(),
        *w.address_at_idx(0, 0, 1).unwrap().address()
    );
    // AddressAtIdx carries no account name and records nothing.
    let at = w.address_at_idx(0, 1, 5).unwrap();
    assert!(at.account_name().is_empty());
    assert_eq!(at.path(), (0, 1, 5));
    let tx = w.store().read().unwrap();
    assert!(w.manager().address(&mut &tx, at.address()).is_err());
}

#[test]
fn signing_address_is_recorded_as_returned() {
    let w = test_wallet(simnet(), cfg(20), None);
    let a = w.signing_address_at_idx(&Op::new("vsp"), 0, 4).unwrap();
    assert_eq!(a.path(), (0, 0, 4));
    let p = props(&w, 0);
    assert_eq!(p.last_returned_external_index, 4);
    let tx = w.store().read().unwrap();
    assert!(w.manager().address(&mut &tx, a.address()).is_ok());
    drop(tx);
    assert_eq!(
        render(&w.signing_address_at_idx(&Op::new("vsp"), 9, 0).unwrap_err()),
        "vsp: item does not exist:: wallet.AddressAtIdx: account 9"
    );
}

#[test]
fn known_and_imported_addresses() {
    let w = test_wallet(simnet(), cfg(20), None);
    let a = w
        .new_internal_address(&Ctx::background(), 0, GapPolicy::Error)
        .unwrap();
    let ka = w.known_address(a.address()).unwrap();
    assert_eq!(ka.account_kind(), AccountKind::Bip0044);
    assert_eq!(ka.account_name(), b"default");
    assert_eq!(ka.path(), Some((0, 1, 0)));
    assert_eq!(ka.payment_script(), a.payment_script());
    assert_eq!(ka.script_len(), 25);
    assert!(ka.redeem_script().is_none());

    // An imported script: P2SH, the imported account.
    let script = vec![0x51u8]; // OP_TRUE
    w.unlock(PRIV_PASS, None).unwrap();
    let ma = w
        .store()
        .update(|tx| w.manager().import_script(tx, &script))
        .unwrap();
    let ka = w.known_address(ma.address()).unwrap();
    assert_eq!(ka.account_kind(), AccountKind::Imported);
    assert_eq!(ka.account_name(), b"imported");
    assert_eq!(ka.path(), None);
    assert_eq!(ka.script_len(), 23);
    assert_eq!(ka.redeem_script(), Some((0, &script[..])));
    assert_eq!(ka.payment_script(), ma.address().payment_script());
    assert!(ka.pub_key().is_none());

    let imported = w.imported_addresses("imported").unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0], ka);
    assert_eq!(
        render(&w.imported_addresses("default").unwrap_err()),
        "wallet.ImportedAddresses(\"default\"): account does not record imported keys"
    );
    assert_eq!(
        render(&w.imported_addresses("a\"b").unwrap_err()),
        "wallet.ImportedAddresses(\"a\\\"b\"): account does not record imported keys"
    );

    // An address the wallet does not know.
    let unknown = w.address_at_idx(0, 0, 50).unwrap();
    assert_eq!(
        render(&w.known_address(unknown.address()).unwrap_err()),
        format!(
            "wallet.KnownAddress: item does not exist: no address {}",
            unknown
        )
    );
}

#[test]
fn imported_xpub_accounts_have_buffers_after_open() {
    let store = new_store();
    let master =
        purse_hdkeychain::ExtendedKey::new_master(&[5u8; 32], &simnet()).expect("master key");
    let xpub = master
        .child(purse_hdkeychain::HARDENED_KEY_START + 44)
        .and_then(|k| k.child(purse_hdkeychain::HARDENED_KEY_START + 1))
        .and_then(|k| k.child(purse_hdkeychain::HARDENED_KEY_START))
        .unwrap()
        .neuter();
    {
        let w = wallet_on(&store, cfg(20));
        store
            .update(|tx| w.manager().import_xpub_account(tx, b"watched", &xpub))
            .unwrap();
        // Go adds the buffers in ImportXpubAccount, which is not ported
        // yet; until a reopen the account has none.
        assert!(w.address_buffer_state(IMPORTED_ADDR_ACCOUNT + 1).is_none());
    }
    let w = wallet_on(&store, cfg(20));
    let acct = IMPORTED_ADDR_ACCOUNT + 1;
    let a = w
        .new_external_address(&Ctx::background(), acct, GapPolicy::Error)
        .unwrap();
    assert_eq!(a.account_kind(), AccountKind::ImportedXpub);
    assert_eq!(a.path(), (0, 0, 0));
    assert_eq!(a.account_name(), b"watched");
    let (ext_key, _) = derive_branches(&xpub).unwrap();
    let want = derive_child_addresses(&ext_key, 0, 1, &simnet()).unwrap();
    assert_eq!(*a.address(), want[0]);
    let ka = w.known_address(a.address()).unwrap();
    assert_eq!(ka.account_kind(), AccountKind::ImportedXpub);
    assert_eq!(ka.path(), Some((0, 0, 0)));
}

#[test]
fn stake_scripts_match_stdaddr() {
    let w = test_wallet(simnet(), cfg(20), None);
    let a = w.address_at_idx(0, 0, 3).unwrap();
    let addr: &Address = a.address();
    type Script = fn(&Address) -> Option<(u16, Vec<u8>)>;
    let tagged = |f: Script| {
        let (v, s) = f(addr).unwrap();
        (s, v)
    };
    assert_eq!(a.vote_rights(), tagged(Address::voting_rights_script));
    assert_eq!(a.ticket_change(), tagged(Address::stake_change_script));
    assert_eq!(
        a.pay_vote_commitment(),
        tagged(Address::pay_vote_commitment_script)
    );
    assert_eq!(
        a.pay_revoke_commitment(),
        tagged(Address::pay_revoke_commitment_script)
    );
    let (s, v) = a.reward_commitment(Amount(0x0102_0304_0506), 0x5800);
    assert_eq!(v, 0);
    assert_eq!(s.len(), 32);
    assert_eq!(&s[..2], &[0x6a, 0x1e]);
    assert_eq!(&s[2..22], a.pub_key_hash());
    assert_eq!(&s[22..30], &0x0102_0304_0506u64.to_le_bytes());
    assert_eq!(&s[30..], &0x5800u16.to_le_bytes());
    assert_eq!(a.payment_script(), addr.payment_script());
    assert_eq!(
        stdaddr::hash160(a.pub_key()),
        *a.pub_key_hash(),
        "the kept public key hashes to the address"
    );
}

// ---- change sources ----

#[test]
fn change_sources() {
    let w = test_wallet(simnet(), cfg(2), None);
    let ctx = Ctx::background();
    let mut updates = AccountBranchChildUpdates::default();
    {
        let mut src = P2pkhChangeSource {
            wallet: &w,
            ctx: &ctx,
            account: IMPORTED_ADDR_ACCOUNT,
            gap_policy: GapPolicy::Wrap,
            updates: AddressUpdates::Deferred(&mut updates),
        };
        assert_eq!(src.script_size(), 25);
        let (script, version) = src.script().unwrap();
        assert_eq!(version, 0);
        // The imported account's change comes from account 0.
        assert_eq!(
            script,
            w.address_at_idx(0, 1, 0).unwrap().payment_script().1
        );
    }
    {
        let mut src = P2pkhTreasuryChangeSource {
            wallet: &w,
            ctx: &ctx,
            account: 0,
            gap_policy: GapPolicy::Error,
            updates: AddressUpdates::Deferred(&mut updates),
        };
        assert_eq!(src.script_size(), 26);
        let (script, _) = src.script().unwrap();
        assert_eq!(script[0], dcroxide_txscript::OP_SSTXCHANGE);
        assert_eq!(
            &script[1..],
            &w.address_at_idx(0, 1, 1).unwrap().payment_script().1[..]
        );
        // The gap limit of 2 is reached; the error policy fails, with op "".
        let err = src.script().unwrap_err();
        assert_eq!(
            render(&err),
            "policy violation: generating next address violates the unused address gap limit policy"
        );
    }
    assert_eq!(updates.0.len(), 2);
    updates.update_db(&w, None).unwrap();
    assert_eq!(props(&w, 0).last_returned_internal_index, 1);
    // NewChangeAddress wraps.
    assert_eq!(w.new_change_address(&ctx, 0).unwrap().path(), (0, 1, 0));
}

// ---- SyncLastReturnedAddress (OQ6 (b)) ----

#[test]
fn sync_last_returned_address_up_down_and_failing() {
    let w = test_wallet(simnet(), cfg(5), None);
    let ctx = Ctx::background();
    // No used address: the database moves, the cursor does not (QK-0256).
    w.sync_last_returned_address(&ctx, 0, 0, 3).unwrap();
    assert_eq!(props(&w, 0).last_returned_external_index, 3);
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (0, 0));
    // With a used address, the next address is child + 1, up and down.
    mark_used(&w, 0, 1);
    let backend = ScriptedBackend::default();
    w.watch_hd_addrs(&ctx, true, &backend).unwrap();
    w.sync_last_returned_address(&ctx, 0, 0, 4).unwrap();
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (5, 0));
    w.sync_last_returned_address(&ctx, 0, 0, 2).unwrap();
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (3, 0));
    // The database's value never goes down.
    assert_eq!(props(&w, 0).last_returned_external_index, 4);
    // At or below the last used child: no change.
    w.sync_last_returned_address(&ctx, 0, 0, 1).unwrap();
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (3, 0));

    // A failing write leaves memory as it was (Go moves the cursor first).
    let err = w
        .sync_last_returned_address(&ctx, 0, 0, 0x8000_0000)
        .unwrap_err();
    assert_eq!(
        render(&err),
        "invalid operation: child index 2147483648 exceeds max"
    );
    assert_eq!(w.bip0044_branch_next_indexes(0).unwrap(), (3, 0));
    assert_eq!(props(&w, 0).last_returned_external_index, 4);

    assert_eq!(
        render(&w.sync_last_returned_address(&ctx, 8, 0, 1).unwrap_err()),
        "wallet.SyncLastReturnedAddress: item does not exist: account 8"
    );
    assert_eq!(
        render(&w.sync_last_returned_address(&ctx, 0, 2, 1).unwrap_err()),
        "wallet.SyncLastReturnedAddress: invalid operation: branch must be external (0) or internal (1)"
    );
}

#[test]
fn sync_last_returned_address_watches_past_the_gap() {
    let w = test_wallet(simnet(), cfg(5), None);
    let ctx = Ctx::background();
    let backend = Arc::new(ScriptedBackend::default());
    w.set_network_backend(Some(backend.clone()));
    // Within last_used + gap_limit (0xFFFFFFFF + 5 = 4): nothing loaded.
    w.sync_last_returned_address(&ctx, 0, 1, 4).unwrap();
    assert!(backend.filter_loads().is_empty());
    // Past it: Go derives from last_used + 1 + gap (= 5) for child -
    // last_watched (= 3) children, 5 to 7.
    w.sync_last_returned_address(&ctx, 0, 1, 7).unwrap();
    let want: Vec<String> = (5..8)
        .map(|c| w.address_at_idx(0, 1, c).unwrap().to_string())
        .collect();
    assert_eq!(backend.filter_loads()[0].addrs, want);
    backend.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "down")));
    assert_eq!(
        render(&w.sync_last_returned_address(&ctx, 0, 1, 9).unwrap_err()),
        "wallet.SyncLastReturnedAddress: down"
    );
}

// ---- watchHDAddrs ----

fn loaded(b: &ScriptedBackend) -> BTreeSet<String> {
    b.filter_loads().into_iter().flat_map(|l| l.addrs).collect()
}

fn branch_addrs(
    w: &Wallet,
    account: u32,
    branch: u32,
    children: std::ops::Range<u32>,
) -> BTreeSet<String> {
    children
        .map(|c| w.address_at_idx(account, branch, c).unwrap().to_string())
        .collect()
}

#[test]
fn watch_hd_addrs_first_watch() {
    let w = test_wallet(simnet(), cfg(4), None);
    let ctx = Ctx::background();
    let b = ScriptedBackend::default();
    let n = w.watch_hd_addrs(&ctx, true, &b).unwrap();
    // Nothing returned: children 0 to gap - 1 of each branch.
    let mut want = branch_addrs(&w, 0, 0, 0..4);
    want.extend(branch_addrs(&w, 0, 1, 0..4));
    assert_eq!(loaded(&b), want);
    assert_eq!(n, 8);
    let [e, i] = w.address_buffer_state(0).unwrap();
    assert_eq!((e.last_watched, i.last_watched), (3, 3));
    // A second, later watch reloads from the last watched child.
    for _ in 0..3 {
        ext(&w, 0, GapPolicy::Error).unwrap();
    }
    let b = ScriptedBackend::default();
    w.watch_hd_addrs(&ctx, false, &b).unwrap();
    let mut want = branch_addrs(&w, 0, 0, 3..7);
    want.extend(branch_addrs(&w, 0, 1, 3..4));
    assert_eq!(loaded(&b), want);
    assert_eq!(w.address_buffer_state(0).unwrap()[0].last_watched, 6);
}

/// QK-0138, QK-0248: with `watch_last` set, a branch that has returned
/// no address has its gap range loaded; Go's wrapped subtraction loads
/// none of it.
#[test]
fn watch_last_watches_branches_with_nothing_returned() {
    let store = new_store();
    let w = wallet_on(
        &store,
        Config {
            watch_last: 2,
            ..cfg(4)
        },
    );
    let ctx = Ctx::background();
    let b = ScriptedBackend::default();
    assert_eq!(w.watch_hd_addrs(&ctx, true, &b).unwrap(), 8);
    let mut want = branch_addrs(&w, 0, 0, 0..4);
    want.extend(branch_addrs(&w, 0, 1, 0..4));
    assert_eq!(loaded(&b), want);
    // A branch far enough along starts at end - gap - watch_last, as in Go.
    for _ in 0..4 {
        ext(&w, 0, GapPolicy::Error).unwrap();
    }
    for _ in 0..5 {
        ext(&w, 0, GapPolicy::Ignore).unwrap();
    }
    drop(w);
    let w = wallet_on(
        &store,
        Config {
            watch_last: 2,
            ..cfg(4)
        },
    );
    let b = ScriptedBackend::default();
    w.watch_hd_addrs(&ctx, true, &b).unwrap();
    // Last returned 8, end 12, start 12 - 4 - 2 = 6.
    let mut want = branch_addrs(&w, 0, 0, 6..13);
    want.extend(branch_addrs(&w, 0, 1, 0..4));
    assert_eq!(loaded(&b), want);
}

#[test]
fn watch_hd_addrs_runs_of_256_and_failures() {
    let store = new_store();
    {
        let w = wallet_on(&store, cfg(20));
        w.sync_last_returned_address(&Ctx::background(), 0, 0, 600)
            .unwrap();
    }
    let w = wallet_on(&store, cfg(20));
    let ctx = Ctx::background();
    let b = ScriptedBackend::default();
    let n = w.watch_hd_addrs(&ctx, true, &b).unwrap();
    // External 0..=620 in runs of 256 (3 loads), internal 0..=19 (1).
    assert_eq!(n, 621 + 20);
    let mut sizes: Vec<usize> = b.filter_loads().iter().map(|l| l.addrs.len()).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, vec![20, 109, 256, 256]);
    // A failing load fails the watch, unwrapped.
    let b = ScriptedBackend::default();
    b.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "refused")));
    assert_eq!(
        render(&w.watch_hd_addrs(&ctx, true, &b).unwrap_err()),
        "refused"
    );
    // A cancelled context fails it too.
    let (cctx, cancel) = ctx.with_cancel();
    cancel.cancel();
    assert_eq!(
        render(
            &w.watch_hd_addrs(&cctx, true, &ScriptedBackend::default())
                .unwrap_err()
        ),
        "context canceled"
    );
}

/// QK-0800, reproduced: with a gap limit of 0, a branch that has returned
/// no address has a watch count of `0xFFFFFFFF + 0`, clamped to 2^31 − 1,
/// so the first watch would derive and load 2^31 children. The first
/// load is failed here so that the run stops after the runs already
/// taken; each carries 256 children from the branch's start.
#[test]
fn watch_hd_addrs_with_gap_limit_zero() {
    let w = test_wallet(simnet(), cfg(0), None);
    let b = ScriptedBackend::default();
    b.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "stop")));
    assert_eq!(
        render(&w.watch_hd_addrs(&Ctx::background(), true, &b).unwrap_err()),
        "stop"
    );
    let loads = b.filter_loads();
    assert!(!loads.is_empty());
    assert!(loads.iter().all(|l| l.addrs.len() == 256));
    let first = branch_addrs(&w, 0, 0, 0..256);
    let any_first_run = loads
        .iter()
        .any(|l| l.addrs.iter().cloned().collect::<BTreeSet<_>>() == first);
    assert!(
        any_first_run,
        "the external branch's first run, children 0 to 255"
    );
}

#[test]
fn a_fresh_wallet_has_no_rescan_point() {
    let w = test_wallet(simnet(), cfg(20), None);
    assert_eq!(w.rescan_point().unwrap(), None);
}

// ---- concurrency and lock order (QK-0255) ----

#[test]
fn concurrent_issuers_get_distinct_children() {
    let w = Arc::new(test_wallet(simnet(), cfg(20), None));
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let w = Arc::clone(&w);
            std::thread::spawn(move || {
                let ctx = Ctx::background();
                let mut got = Vec::new();
                for i in 0..10 {
                    if (t + i) % 3 == 0 {
                        // Interleave a SyncLastReturnedAddress below the
                        // issued children: a no-op on a branch with no
                        // used address, but it takes the write
                        // transaction and the buffer lock.
                        w.sync_last_returned_address(&ctx, 0, 1, 0).unwrap();
                    }
                    got.push(
                        w.new_external_address(&ctx, 0, GapPolicy::Ignore)
                            .unwrap()
                            .path()
                            .2,
                    );
                }
                got
            })
        })
        .collect();
    let mut all: Vec<u32> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    all.sort_unstable();
    assert_eq!(all, (0..40).collect::<Vec<_>>());
    assert_eq!(props(&w, 0).last_returned_external_index, 39);
}
