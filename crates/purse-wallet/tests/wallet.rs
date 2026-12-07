// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet skeleton against dcrwallet's behaviour as the source and
//! spec 06 give it: creation (the seed-length check, watching-only
//! wallets), opening, the configuration and relay fee, the lock state's
//! errors, events and timeouts (the stale timeout of spec 06 Q2
//! reproduced), the account locks with `purse-udb`'s QK-0160 divergence
//! inherited, the outpoint lock set against a model and through the
//! store, and the network backends.
//!
//! Expected texts are Go's, rendered with the daemon's separator `:: `;
//! they come from the pinned source and spec 06 §5.10 and §8, not from a
//! run of Go here: the oracle runner's wallet operations compare them with
//! Go's.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts and indexes"
)]

mod support;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{DAEMON_SEPARATOR, Kind};
use purse_snacl::{Limits, OsRandom};
use purse_testutil::SplitMix64;
use purse_udb::txstore::TxRecord;
use purse_wallet::{
    AgendaInfo, CANCELED, Config, Ctx, ERR_OFFLINE_NETWORK_BACKEND, LockEvent, LockedOutpoint,
    NOT_SCRIPTED_TEXT, NetworkBackend, OfflineNetworkBackend, ScriptedBackend, ScriptedError,
    Timeout, Wallet,
};
use support::{
    PRIV_PASS, PUB_PASS, Seeded, basic_config, drain, events, memory_store, simnet_wallet,
    test_wallet, wait_for, within_guard,
};

fn render(err: &purse_errors::AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

// ---- creation and opening ----

#[test]
fn create_checks_the_seed_length_first() {
    let params = dcroxide_chaincfg::simnet_params();
    for len in [0usize, 15, 65, 100] {
        let store = memory_store();
        let mut rng = Seeded::new(1);
        let err = purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(&vec![7u8; len]),
            &mut rng,
            &Limits::DEFAULT,
        )
        .unwrap_err();
        assert_eq!(
            render(&err),
            "wallet.Create: seed length must be between 128 and 512 bits",
            "length {len}"
        );
        // Refused before anything is drawn or written.
        assert_eq!(rng.drawn(), 0);
        assert!(
            Wallet::open(
                Arc::new(store),
                params.clone(),
                PUB_PASS,
                basic_config(),
                Box::new(OsRandom),
                Limits::DEFAULT,
            )
            .is_err()
        );
    }
    for len in [16usize, 64] {
        let store = memory_store();
        purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(&vec![7u8; len]),
            &mut Seeded::new(1),
            &Limits::DEFAULT,
        )
        .unwrap_or_else(|e| panic!("length {len}: {}", render(&e)));
    }
}

#[test]
fn create_without_a_seed_draws_one_of_the_recommended_length_first() {
    let params = dcroxide_chaincfg::simnet_params();
    let with = {
        let store = memory_store();
        let mut rng = Seeded::new(5);
        purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            None,
            &mut rng,
            &Limits::DEFAULT,
        )
        .unwrap();
        rng.drawn()
    };
    // The same stream: its first 32 bytes as the seed, then creation's
    // own draws from where the seed left it.
    let mut seed = [0u8; 32];
    let mut rng = Seeded::new(5);
    purse_snacl::RandomSource::fill(&mut rng, &mut seed).unwrap();
    let store = memory_store();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&seed),
        &mut rng,
        &Limits::DEFAULT,
    )
    .unwrap();
    assert_eq!(rng.drawn(), with);
    assert!(with > 32);
}

#[test]
fn create_refuses_a_store_holding_a_wallet() {
    let params = dcroxide_chaincfg::simnet_params();
    let store = memory_store();
    let seed = [3u8; 32];
    let mk = |store: &purse_store::Store| {
        purse_wallet::create(
            store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(&seed),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
    };
    mk(&store).unwrap();
    let err = mk(&store).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.Create: I/O error:: item already exists: bucket already exists"
    );
}

#[test]
fn open_wraps_errors_in_its_operation() {
    let params = dcroxide_chaincfg::simnet_params();
    let store = memory_store();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&[4u8; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let err = Wallet::open(
        Arc::new(store),
        params,
        b"wrong",
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap_err();
    assert_eq!(render(&err), "wallet.Open: invalid passphrase");
    assert!(err.is_kind(Kind::Passphrase));
}

#[test]
fn open_keeps_the_configuration() {
    let cfg = Config {
        gap_limit: 33,
        account_gap_limit: 7,
        relay_fee: Amount(12_345),
        allow_high_fees: true,
        watch_last: 4,
        disable_coin_type_upgrades: true,
        voting_enabled: true,
        mixing_enabled: true,
        manual_tickets: true,
        vsp_max_fee: Amount(20_000_000),
        mix_split_limit: 12,
    };
    let w = test_wallet(dcroxide_chaincfg::regnet_params(), cfg, Some(&[9u8; 32]));
    assert_eq!(w.gap_limit(), 33);
    assert_eq!(w.account_gap_limit(), 7);
    assert_eq!(w.watch_last(), 4);
    assert!(w.allows_high_fees());
    assert!(w.disable_coin_type_upgrades());
    assert!(w.voting_enabled());
    assert!(w.mixing_enabled());
    assert!(w.manual_tickets());
    assert_eq!(w.vsp_max_fee(), Amount(20_000_000));
    assert_eq!(w.mix_split_limit(), 12);
    assert_eq!(w.relay_fee(), Amount(12_345));
    assert_eq!(w.chain_params().name, "regnet");
    // A new wallet's tip is the genesis block.
    assert_eq!(w.initial_height(), 0);
    assert!(w.locked());
    assert!(!w.unlocked());
    assert!(!w.watching_only());
    assert!(format!("{w:?}").contains("regnet"));
}

#[test]
fn relay_fee_takes_any_amount() {
    let w = simnet_wallet();
    assert_eq!(w.relay_fee(), Amount(100_000));
    for fee in [0, 1, 10_000_001, -1, i64::MIN, i64::MAX] {
        w.set_relay_fee(Amount(fee));
        assert_eq!(w.relay_fee(), Amount(fee));
    }
    assert!(!w.allows_high_fees());
}

fn watching_only_wallet() -> Wallet {
    let params = dcroxide_chaincfg::simnet_params();
    let full = test_wallet(params.clone(), basic_config(), Some(&[11u8; 32]));
    let xpub = full
        .store()
        .view(|tx| -> Result<_, purse_errors::AnyError> {
            let mut r = tx;
            Ok(full.manager().account_extended_pub_key(&mut r, 0)?.string())
        })
        .unwrap();
    let store = memory_store();
    purse_wallet::create_watch_only(
        &store,
        &params,
        xpub.as_bytes(),
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap()
}

#[test]
fn watching_only_wallets_cannot_unlock() {
    let w = watching_only_wallet();
    assert!(w.watching_only());
    assert!(w.locked());
    let err = w.unlock(PRIV_PASS, None).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.Unlock: watching only wallet: watching wallets can not be unlocked"
    );
    // Go's Lock discards the manager's refusal.
    w.lock();
    assert!(w.locked());
}

#[test]
fn create_watch_only_wraps_errors_in_its_operation() {
    let params = dcroxide_chaincfg::simnet_params();
    let err = purse_wallet::create_watch_only(
        &memory_store(),
        &params,
        b"not a key",
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap_err();
    assert!(
        render(&err).starts_with("wallet.CreateWatchOnly: "),
        "{}",
        render(&err)
    );
}

// ---- the lock state ----

#[test]
fn unlock_errors_are_gos() {
    let w = simnet_wallet();
    // Locked, wrong passphrase: kind Passphrase over the manager's error,
    // whose own kind collapses into it (spec 06 §5.10).
    let err = w.unlock(b"wrong", None).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.Unlock: invalid passphrase:: secretkey.DeriveKey"
    );
    assert!(w.locked());
    // Unlocked, another passphrase: the manager's bare error, and the
    // wallet locked.
    w.unlock(PRIV_PASS, None).unwrap();
    let err = w.unlock(b"wrong", None).unwrap_err();
    assert_eq!(render(&err), "wallet.Unlock: invalid passphrase");
    assert!(w.locked());
    // The same passphrase again on an unlocked wallet: nothing changes.
    w.unlock(PRIV_PASS, None).unwrap();
    w.unlock(PRIV_PASS, None).unwrap();
    assert!(w.unlocked());
}

/// QK-0145's last clause: on a locked wallet, every failure of the address
/// manager's unlock is reported with kind `Passphrase`, whatever its own
/// kind (`wallet/wallet.go:1738`). The private crypto key's sealed bytes
/// are damaged in the store, so the right passphrase derives the master
/// key and the crypto key then fails to open: the manager's error has kind
/// `Crypto`, and the wallet's outermost kind is `Passphrase` over it
/// (`unlock_errors_are_gos` cannot tell, its manager error being a
/// `Passphrase` one already).
#[test]
fn unlock_reports_every_locked_path_failure_as_passphrase() {
    use purse_store::wallet::CryptoKeyPriv;
    let params = dcroxide_chaincfg::simnet_params();
    let store = memory_store();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&[7; 32]),
        &mut Seeded::new(5),
        &Limits::DEFAULT,
    )
    .unwrap();
    store
        .update(|tx| -> Result<(), purse_store::Error> {
            let mut sealed = tx.wallet_row::<CryptoKeyPriv>()?.expect("a sealed key");
            let last = sealed.0.len() - 1;
            sealed.0[last] ^= 1;
            tx.put_wallet_row::<CryptoKeyPriv>(&sealed)
        })
        .unwrap();
    let w = Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap();
    let inner = w.manager().unlock(PRIV_PASS).unwrap_err();
    assert_eq!(inner.as_kind(), Some(Kind::Crypto), "{}", render(&inner));
    assert!(
        render(&inner).contains("decrypt crypto privkey: secretkey.Decrypt"),
        "{}",
        render(&inner)
    );
    let err = w.unlock(PRIV_PASS, None).unwrap_err();
    assert_eq!(err.as_kind(), Some(Kind::Passphrase), "{}", render(&err));
    assert_eq!(
        render(&err),
        format!("wallet.Unlock: invalid passphrase:: {}", render(&inner))
    );
    assert!(w.locked());
}

#[test]
fn lock_events_follow_gos_log_lines() {
    let w = simnet_wallet();
    let rx = events(&w);
    // Locked, no timeout.
    w.unlock(PRIV_PASS, None).unwrap();
    assert_eq!(drain(&rx), [LockEvent::UnlockedNoTimeLimit]);
    // Unlocked without a limit, again without one: nothing logged.
    w.unlock(PRIV_PASS, None).unwrap();
    assert_eq!(drain(&rx), []);
    // Unlocked without a limit, with a timeout: ignored, and the
    // misleading line logged.
    let (t1, timeout1) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout1)).unwrap();
    assert_eq!(drain(&rx), [LockEvent::UnlockedTemporarily]);
    within_guard(move || t1.send(())).unwrap();
    assert!(w.unlocked());
    // A wrong passphrase on the unlocked wallet locks it, and says so.
    w.unlock(b"wrong", None).unwrap_err();
    assert_eq!(drain(&rx), [LockEvent::LockedIncorrectPassphrase]);
    // On a locked wallet, no line.
    w.unlock(b"wrong", None).unwrap_err();
    assert_eq!(drain(&rx), []);
    // Locked, with a timeout; then replaced by another (no line); then
    // replaced by none.
    let (t2, timeout2) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout2)).unwrap();
    assert_eq!(drain(&rx), [LockEvent::UnlockedTemporarily]);
    let (t3, timeout3) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout3)).unwrap();
    assert_eq!(drain(&rx), []);
    w.unlock(PRIV_PASS, None).unwrap();
    assert_eq!(drain(&rx), [LockEvent::UnlockedNoTimeLimit]);
    // Both cancelled: each send is read, neither locks.
    within_guard(move || t2.send(())).unwrap();
    within_guard(move || t3.send(())).unwrap();
    assert!(w.unlocked());
    assert_eq!(drain(&rx), []);
    assert_eq!(
        LockEvent::LockedTimeout.message(),
        "The wallet has been locked due to timeout."
    );
}

#[test]
fn lock_cancels_armed_timeout_qk0137() {
    // Phase 4 OQ10 / QK-0137 (decided 2026-11-29, delivered in Phase 7):
    // Lock cancels any armed unlock timeout so a stale timeout firing after
    // a subsequent unlock does not re-lock the wallet, while still draining
    // the timeout channel cleanly.
    let w = simnet_wallet();
    let rx = events(&w);
    let (t1, timeout1) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout1)).unwrap();
    wait_for(&rx, LockEvent::UnlockedTemporarily);
    w.lock();
    w.unlock(PRIV_PASS, None).unwrap();
    wait_for(&rx, LockEvent::UnlockedNoTimeLimit);
    assert!(w.unlocked());
    // Firing the cancelled timeout drains cleanly and must NOT lock the wallet.
    t1.send(()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(w.unlocked(), "cancelled timeout must not lock wallet");
    assert!(
        rx.try_recv().is_err(),
        "cancelled timeout must not emit LockedTimeout"
    );
}

#[test]
fn a_closed_timeout_channel_fires() {
    // A receive from a closed Go channel returns at once; so does this
    // timeout once every sender is dropped.
    let w = simnet_wallet();
    let rx = events(&w);
    let (tx, timeout_rx) = std::sync::mpsc::channel::<()>();
    w.unlock(PRIV_PASS, Some(Timeout::from_receiver(timeout_rx)))
        .unwrap();
    drop(tx);
    wait_for(&rx, LockEvent::LockedTimeout);
    assert!(w.locked());
}

#[test]
fn a_timeout_from_a_function_fires_when_it_returns() {
    let w = simnet_wallet();
    let rx = events(&w);
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    w.unlock(
        PRIV_PASS,
        Some(Timeout::from_fn(move || {
            let _ = go_rx.recv();
        })),
    )
    .unwrap();
    assert!(w.unlocked());
    go_tx.send(()).unwrap();
    wait_for(&rx, LockEvent::LockedTimeout);
    assert!(w.locked());
}

#[test]
fn account_locks_and_the_inherited_lock_all() {
    let w = simnet_wallet();
    let acct_pass = b"account pass";
    w.unlock(PRIV_PASS, None).unwrap();
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            w.manager().set_account_passphrase(tx, 0, acct_pass)
        })
        .unwrap();
    let state = |w: &Wallet| {
        w.store()
            .view(|tx| -> Result<_, purse_errors::AnyError> {
                let mut r = tx;
                Ok(w.manager().account_has_passphrase(&mut r, 0))
            })
            .unwrap()
    };
    w.lock();
    assert_eq!(state(&w), (true, false));
    // A wrong account passphrase, unwrapped as Go returns it.
    let err = w.unlock_account(0, b"wrong").unwrap_err();
    assert!(err.is_kind(Kind::Passphrase), "{}", render(&err));
    w.unlock_account(0, acct_pass).unwrap();
    assert_eq!(state(&w), (true, true));
    w.lock_account(0).unwrap();
    assert_eq!(state(&w), (true, false));
    let err = w.lock_account(0).unwrap_err();
    assert_eq!(render(&err), "wallet locked: account is already locked");
    // QK-0160, inherited: Lock on a locked wallet drops the account key
    // too, where Go's refusal leaves it open.
    w.unlock_account(0, acct_pass).unwrap();
    assert!(w.locked());
    w.lock();
    assert_eq!(state(&w), (true, false));
    // An account without its own passphrase.
    let err = w.unlock_account(1, acct_pass).unwrap_err();
    assert!(!render(&err).is_empty());
}

// ---- outpoint locks ----

#[test]
fn outpoint_locks_ignore_the_tree() {
    let w = simnet_wallet();
    let h = Hash([5; 32]);
    assert!(!w.locked_outpoint(&h, 1));
    w.lock_outpoint(&h, 1);
    assert!(w.locked_outpoint(&h, 1));
    assert!(!w.locked_outpoint(&h, 2));
    assert!(!w.locked_outpoint(&Hash([6; 32]), 1));
    w.lock_outpoint(&h, 1);
    w.unlock_outpoint(&h, 1);
    assert!(!w.locked_outpoint(&h, 1));
    // Unlocking an outpoint that is not locked changes nothing.
    w.unlock_outpoint(&h, 9);
    w.lock_outpoint(&h, 3);
    w.lock_outpoint(&Hash([7; 32]), 0);
    w.reset_locked_outpoints();
    assert!(!w.locked_outpoint(&h, 3));
    assert!(!w.locked_outpoint(&Hash([7; 32]), 0));
}

#[test]
fn outpoint_lock_set_matches_a_model() {
    let w = simnet_wallet();
    let mut rng = SplitMix64(0x5eed_0f10_c4c4);
    let hashes: Vec<Hash> = (0u8..4).map(|i| Hash([i; 32])).collect();
    let mut model: HashSet<(Hash, u32)> = HashSet::new();
    for _ in 0..5_000 {
        let h = hashes[rng.below(4) as usize];
        let i = rng.below(3) as u32;
        // The tree a caller holds plays no part; Go's key drops it.
        let op = OutPoint {
            hash: h,
            index: i,
            tree: rng.below(2) as i8,
        };
        match rng.below(10) {
            0..=3 => {
                w.lock_outpoint(&op.hash, op.index);
                model.insert((h, i));
            }
            4..=6 => {
                w.unlock_outpoint(&op.hash, op.index);
                model.remove(&(h, i));
            }
            7 => {
                w.reset_locked_outpoints();
                model.clear();
            }
            _ => assert_eq!(
                w.locked_outpoint(&op.hash, op.index),
                model.contains(&(h, i))
            ),
        }
    }
    for h in &hashes {
        for i in 0..3 {
            assert_eq!(w.locked_outpoint(h, i), model.contains(&(*h, i)));
        }
    }
}

#[test]
fn locked_outpoints_reads_the_store_and_filters_by_account() {
    let w = simnet_wallet();
    let params = dcroxide_chaincfg::simnet_params();
    // An imported script, whose P2SH address is in the imported account.
    let script = vec![0x51]; // OP_TRUE
    let p2sh = w
        .store()
        .update(|tx| -> Result<_, purse_errors::AnyError> {
            Ok(w.manager().import_script(tx, &script)?.address().clone())
        })
        .unwrap();
    let foreign = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[1; 20], &params).unwrap();
    let mut msg = MsgTx::default();
    msg.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0xee; 32]),
            index: 0,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 0,
        block_height: 0,
        block_index: 0,
        signature_script: Vec::new(),
    });
    for (value, addr) in [(5_000_i64, &p2sh), (7_000, &foreign)] {
        let (version, pk_script) = addr.payment_script();
        msg.tx_out.push(TxOut {
            value,
            version,
            pk_script,
        });
    }
    let hash = msg.tx_hash();
    let rec = TxRecord::from_msg_tx(msg, 1_700_000_000).unwrap();
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            w.tx_store().insert_mem_pool_tx(tx, &rec)
        })
        .unwrap();

    // A hash ordering after `hash` in display order, and one before.
    let mut late = [0u8; 32];
    late[31] = 0xff;
    let unknown_late = Hash(late);
    let unknown_early = Hash([0; 32]);
    w.lock_outpoint(&hash, 1);
    w.lock_outpoint(&hash, 0);
    w.lock_outpoint(&hash, 5); // no such output
    w.lock_outpoint(&unknown_late, 0); // no such transaction
    w.lock_outpoint(&unknown_early, 0);

    let both = vec![
        LockedOutpoint {
            amount: Amount(5_000),
            txid: hash,
            vout: 0,
            tree: 0,
        },
        LockedOutpoint {
            amount: Amount(7_000),
            txid: hash,
            vout: 1,
            tree: 0,
        },
    ];
    assert_eq!(w.locked_outpoints("").unwrap(), both);
    assert_eq!(w.locked_outpoints("*").unwrap(), both);
    assert_eq!(w.locked_outpoints("imported").unwrap(), both[..1]);
    assert_eq!(w.locked_outpoints("default").unwrap(), []);
    assert_eq!(w.locked_outpoints("no such account").unwrap(), []);
    // The set itself is untouched by the walk.
    assert!(w.locked_outpoint(&unknown_late, 0));
}

/// `LockedOutpoints` is sorted by the map's key, the hash in its internal
/// byte order (ADR-0012 Rule 3(a)), not in its display order: two stored
/// transactions whose hashes order one way in internal bytes and the
/// other way displayed are reported in internal order.
#[test]
fn locked_outpoints_are_in_internal_byte_order() {
    let w = simnet_wallet();
    let params = dcroxide_chaincfg::simnet_params();
    let addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[2; 20], &params).unwrap();
    let tx = |lock_time: u32| {
        let mut msg = tx_with(lock_time);
        msg.tx_in.push(TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0xdd; 32]),
                index: lock_time,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 0,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        });
        let (version, pk_script) = addr.payment_script();
        msg.tx_out.push(TxOut {
            value: 1_000 + i64::from(lock_time),
            version,
            pk_script,
        });
        msg
    };
    let display = |h: &Hash| -> Vec<u8> { h.0.iter().rev().copied().collect() };
    let first = tx(0);
    let a = first.tx_hash();
    let second = (1..)
        .map(tx)
        .find(|m| {
            let b = m.tx_hash();
            a.0.cmp(&b.0) != display(&a).cmp(&display(&b))
        })
        .unwrap();
    let b = second.tx_hash();
    for msg in [first, second] {
        let rec = TxRecord::from_msg_tx(msg, 1_700_000_000).unwrap();
        w.store()
            .update(|tx| -> Result<(), purse_errors::AnyError> {
                w.tx_store().insert_mem_pool_tx(tx, &rec)
            })
            .unwrap();
    }
    w.lock_outpoint(&a, 0);
    w.lock_outpoint(&b, 0);
    let (lo, hi) = if a.0 < b.0 { (a, b) } else { (b, a) };
    assert!(display(&lo) > display(&hi), "the two orders disagree");
    let got: Vec<Hash> = w
        .locked_outpoints("")
        .unwrap()
        .iter()
        .map(|o| o.txid)
        .collect();
    assert_eq!(got, [lo, hi]);
}

// ---- network backends ----

#[test]
fn no_backend_is_no_peers() {
    let w = simnet_wallet();
    let err = w.network_backend().err().unwrap();
    assert_eq!(
        render(&err),
        "wallet.NetworkBackend: Decred network is unreachable"
    );
    assert!(err.is_kind(Kind::NoPeers));
    w.set_network_backend(Some(Arc::new(OfflineNetworkBackend)));
    assert!(w.network_backend().is_ok());
}

#[test]
fn offline_backend_fails_every_call_but_two() {
    let n = OfflineNetworkBackend;
    let ctx = Ctx::background();
    let check = |r: Result<(), purse_errors::AnyError>| {
        let err = r.unwrap_err();
        assert!(err.is(&ERR_OFFLINE_NETWORK_BACKEND));
        assert_eq!(render(&err), "operation not supported in offline mode");
    };
    check(n.blocks(&ctx, &[]).map(drop));
    check(n.cfilters_v2(&ctx, &[]).map(drop));
    check(n.publish_transactions(&ctx, &[]));
    check(n.publish_mix_messages(&ctx, &[]));
    check(n.load_tx_filter(&ctx, false, &[], &[]));
    check(n.rescan(&ctx, &[], &mut |_, _| Ok(())));
    check(n.stake_difficulty(&ctx).map(drop));
    assert_eq!(n.synced(&ctx), (true, 0));
    assert!(n.deployments_querier().is_none());
    let (parent, cancel) = Ctx::background().with_cancel();
    let (wrapped, noop) = n.wrap_context(&parent);
    noop.cancel();
    assert!(!wrapped.is_done());
    cancel.cancel();
    assert!(wrapped.is_done());
}

fn tx_with(lock_time: u32) -> MsgTx {
    MsgTx {
        lock_time,
        ..MsgTx::default()
    }
}

#[test]
fn scripted_backend_records_and_answers_from_its_script() {
    let n = ScriptedBackend::new();
    let ctx = Ctx::background();
    n.script_publish(Ok(()));
    n.script_publish(Err(ScriptedError::new(Kind::Policy, "rejected by peer")));
    n.publish_transactions(&ctx, &[tx_with(1), tx_with(2)])
        .unwrap();
    let err = n.publish_transactions(&ctx, &[tx_with(3)]).unwrap_err();
    assert_eq!(render(&err), "policy violation: rejected by peer");
    assert!(err.is_kind(Kind::Policy));
    // The queue is empty: success.
    n.publish_transactions(&ctx, &[]).unwrap();
    let published: Vec<Vec<u32>> = n
        .published()
        .iter()
        .map(|call| call.iter().map(|t| t.lock_time).collect())
        .collect();
    assert_eq!(published, [vec![1, 2], vec![3], vec![]]);

    // Filter loads: a multiset, sorted whatever the arrival order.
    let params = dcroxide_chaincfg::simnet_params();
    let a1 = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[1; 20], &params).unwrap();
    let a2 = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[2; 20], &params).unwrap();
    let op = OutPoint {
        hash: Hash([3; 32]),
        index: 4,
        tree: 1,
    };
    n.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "filter full")));
    let err = n
        .load_tx_filter(&ctx, false, std::slice::from_ref(&a2), &[])
        .unwrap_err();
    assert_eq!(render(&err), "filter full");
    n.load_tx_filter(&ctx, true, std::slice::from_ref(&a1), &[op])
        .unwrap();
    n.load_tx_filter(&ctx, false, std::slice::from_ref(&a2), &[])
        .unwrap();
    let loads = n.filter_loads();
    assert_eq!(loads.len(), 3);
    assert!(!loads[0].reload && !loads[1].reload && loads[2].reload);
    assert_eq!(loads[0], loads[1]);
    assert_eq!(loads[0].addrs, [a2.encode()]);
    assert_eq!(loads[2].addrs, [a1.encode()]);
    assert_eq!(loads[2].outpoints, [(Hash([3; 32]), 4, 1)]);

    // Not scripted.
    for (err, method) in [
        (n.blocks(&ctx, &[]).map(drop).unwrap_err(), "Blocks"),
        (
            n.cfilters_v2(&ctx, &[]).map(drop).unwrap_err(),
            "CFiltersV2",
        ),
        (
            n.rescan(&ctx, &[], &mut |_, _| Ok(())).unwrap_err(),
            "Rescan",
        ),
        (
            n.publish_mix_messages(&ctx, &[]).unwrap_err(),
            "PublishMixMessages",
        ),
    ] {
        assert_eq!(
            render(&err),
            format!("scriptedBackend.{method}: {NOT_SCRIPTED_TEXT}")
        );
    }

    // StakeDifficulty and Synced: mockNetwork's answers until scripted.
    assert_eq!(n.stake_difficulty(&ctx).unwrap(), Amount(0));
    n.script_stake_difficulty(Ok(Amount(42)));
    n.script_stake_difficulty(Err(ScriptedError::new(Kind::Invalid, "no")));
    assert_eq!(n.stake_difficulty(&ctx).unwrap(), Amount(42));
    assert!(n.stake_difficulty(&ctx).unwrap_err().is_kind(Kind::Invalid));
    assert_eq!(n.synced(&ctx), (false, 0));
    n.set_synced(true, 99);
    assert_eq!(n.synced(&ctx), (true, 99));
}

#[test]
fn scripted_backend_honours_a_cancelled_context() {
    let n = ScriptedBackend::new();
    let (ctx, cancel) = Ctx::background().with_cancel();
    let (wrapped, _wrap_cancel) = n.wrap_context(&ctx);
    assert!(!wrapped.is_done());
    cancel.cancel();
    assert!(wrapped.is_done());
    let err = n.publish_transactions(&ctx, &[tx_with(1)]).unwrap_err();
    assert!(err.is(&CANCELED));
    assert_eq!(render(&err), "context canceled");
    n.load_tx_filter(&ctx, true, &[], &[]).unwrap_err();
    assert!(n.published().is_empty());
    assert!(n.filter_loads().is_empty());
    // Every other call but `Synced` and `WrapContext` answers the
    // context's error, as the Go runner's recording backend does
    // (`TestRecordingBackend`).
    let canceled = |r: Result<(), purse_errors::AnyError>| {
        let err = r.unwrap_err();
        assert!(err.is(&CANCELED), "{}", render(&err));
    };
    canceled(n.blocks(&ctx, &[]).map(drop));
    canceled(n.cfilters_v2(&ctx, &[]).map(drop));
    canceled(n.publish_mix_messages(&ctx, &[]));
    canceled(n.rescan(&ctx, &[], &mut |_, _| Ok(())));
    canceled(n.stake_difficulty(&ctx).map(drop));
    assert_eq!(n.synced(&ctx), (false, 0));
}

#[test]
fn deployments_querier_hook() {
    let ctx = Ctx::background();
    assert!(ScriptedBackend::new().deployments_querier().is_none());
    let mut agendas = BTreeMap::new();
    agendas.insert(
        "changesubsidysplit".to_owned(),
        AgendaInfo {
            status: "active".into(),
            since: 10,
            start_time: 1,
            expire_time: 2,
        },
    );
    let n = ScriptedBackend::with_deployments(agendas.clone());
    let q = n.deployments_querier().expect("a querier");
    assert_eq!(q.deployments(&ctx).unwrap(), agendas);
    // Through the wallet's slot, as the wallet will look for it.
    let w = simnet_wallet();
    w.set_network_backend(Some(Arc::new(n)));
    let backend = w.network_backend().unwrap();
    assert_eq!(
        backend
            .deployments_querier()
            .expect("a querier")
            .deployments(&ctx)
            .unwrap(),
        agendas
    );
}
