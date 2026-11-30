// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The bytes the wallet draws after setup, at Go's points and in Go's sizes
//! (ADR-0002, addendum on the wallet's configuration, "Draws", dated note
//! of 2026-11-29): `Wallet::open` draws the manager's 32-byte hasher key
//! and 32 bytes for each account with a passphrase of its own as it loads
//! the address buffers (`wallet/wallet.go:5456-5494` through
//! `wallet/udb/addressmanager.go:510-517`); `SetAccountPassphrase` draws
//! 32 bytes for the account's hasher, the 16-byte Argon2id salt and the
//! seal's 24-byte nonce when it sets a passphrase, and the 24-byte nonce
//! of the crypto key's seal when it removes one; the session's other
//! operations draw nothing, those accounts being loaded already. The
//! oracle differential checks the bytes themselves on Go's stream
//! (`crates/purse-udb/tests/oracle.rs`, hand-written script
//! `69-wallet-account-passphrase`).

#![allow(clippy::arithmetic_side_effects, reason = "test code: small counts")]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use purse_snacl::{Limits, OsRandom, RandomSource, RandomSourceError};
use purse_store::Store;
use purse_wallet::{Ctx, ScriptedBackend, Wallet};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store};

/// The operating system's source, counting the bytes it hands out.
fn counting(drawn: &Arc<AtomicU64>) -> Box<dyn RandomSource + Send + Sync> {
    let drawn = Arc::clone(drawn);
    Box::new(move |buf: &mut [u8]| -> Result<(), RandomSourceError> {
        drawn.fetch_add(buf.len() as u64, Ordering::SeqCst);
        OsRandom.fill(buf)
    })
}

fn open(store: &Arc<Store>, drawn: &Arc<AtomicU64>) -> Wallet {
    Wallet::open(
        Arc::clone(store),
        dcroxide_chaincfg::simnet_params(),
        PUB_PASS,
        basic_config(),
        counting(drawn),
        Limits::DEFAULT,
    )
    .expect("open")
}

/// Runs `f` and returns the bytes drawn meanwhile.
fn during(drawn: &AtomicU64, f: impl FnOnce()) -> u64 {
    let before = drawn.load(Ordering::SeqCst);
    f();
    drawn.load(Ordering::SeqCst) - before
}

#[test]
fn the_wallet_draws_at_gos_points() {
    let store = Arc::new(memory_store());
    purse_wallet::create(
        &store,
        &dcroxide_chaincfg::simnet_params(),
        PUB_PASS,
        PRIV_PASS,
        Some(&[9u8; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    let drawn = Arc::new(AtomicU64::new(0));

    // No account has a passphrase of its own: the hasher key only.
    let w = open(&store, &drawn);
    assert_eq!(drawn.load(Ordering::SeqCst), 32, "open");
    w.unlock(PRIV_PASS, None).expect("unlock");
    // Setting a passphrase: hasher key, salt, nonce.
    assert_eq!(
        during(&drawn, || w
            .set_account_passphrase(0, b"zero")
            .expect("set")),
        32 + 16 + 24
    );
    // A refused one draws nothing.
    assert_eq!(
        during(&drawn, || {
            w.set_account_passphrase(5, b"x").expect_err("no account 5");
        }),
        0
    );
    // The account is cached: unlocking and locking it draw nothing.
    assert_eq!(
        during(&drawn, || {
            w.lock_account(0).expect("lock account");
            w.unlock_account(0, b"zero").expect("unlock account");
        }),
        0
    );
    // Neither issuing nor loading the filter draws.
    let backend = Arc::new(ScriptedBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as _));
    assert_eq!(
        during(&drawn, || {
            w.new_external_address(&Ctx::background(), 0, purse_wallet::GapPolicy::Error)
                .expect("issue");
            w.load_active_data_filters(&Ctx::background(), backend.as_ref(), true)
                .expect("filters");
        }),
        0
    );
    // Removing it: the crypto key's seal, a nonce.
    assert_eq!(
        during(&drawn, || w.set_account_passphrase(0, b"").expect("remove")),
        24
    );
    assert_eq!(
        during(&drawn, || w
            .set_account_passphrase(0, b"again")
            .expect("set")),
        32 + 16 + 24
    );
    drop(w);

    // Reopened, account 0 has its own passphrase: 32 more at open, and
    // nothing at the later loads.
    drawn.store(0, Ordering::SeqCst);
    let w = open(&store, &drawn);
    assert_eq!(drawn.load(Ordering::SeqCst), 32 + 32, "open");
    assert_eq!(
        during(&drawn, || {
            w.unlock_account(0, b"again").expect("unlock account");
            w.lock_account(0).expect("lock account");
        }),
        0
    );
}
