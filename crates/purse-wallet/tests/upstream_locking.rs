// Copyright (c) 2019-2023 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! dcrwallet's `TestLocking` (`wallet/locking_test.go`), ported with its
//! five subtests, run in Go's order on one wallet with a `Lock` after
//! each.
//!
//! Go's timeouts are unbuffered `chan time.Time` values; here they are
//! [`Timeout::channel`]'s rendezvous channels, whose send returns once the
//! timeout task has taken the value, as Go's does. Where Go sleeps 100 ms
//! to let a background task finish, the port waits for the event that
//! task reports through the wallet's lock log, or for the send to return,
//! with a 30 s guard against a hang in place of Go's `t.Fatal` after
//! 100 ms: no test here sleeps.

mod support;

use purse_errors::Kind;
use purse_wallet::{LockEvent, Timeout, Wallet};
use support::{PRIV_PASS, events, simnet_wallet, wait_for, within_guard};

#[test]
fn test_locking() {
    let w = simnet_wallet();
    let tests: [fn(&Wallet); 5] = [
        test_unlock,
        test_lock_on_bad_passphrase,
        test_no_nil_timeout_replacement,
        test_non_nil_timeout_lock,
        test_timeout_replacement,
    ];
    for test in tests {
        test(&w);
        w.lock();
    }
}

fn test_unlock(w: &Wallet) {
    assert!(w.locked(), "expected wallet to be locked");
    // Unlock without timeout.
    w.unlock(PRIV_PASS, None).expect("failed to unlock wallet");
    assert!(!w.locked(), "expected wallet to be unlocked");
    // Go locks on another goroutine and expects it done within 100 ms.
    std::thread::scope(|s| {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        s.spawn(move || {
            w.lock();
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(support::GUARD)
            .expect("expected wallet to lock");
    });
    assert!(w.locked(), "expected wallet to be locked");
}

fn test_lock_on_bad_passphrase(w: &Wallet) {
    w.unlock(PRIV_PASS, None).expect("failed to unlock wallet");
    let err = w.unlock(b"incorrect", None).unwrap_err();
    assert!(
        err.is_kind(Kind::Passphrase),
        "expected Passphrase error on bad Unlock"
    );
    assert!(
        w.locked(),
        "expected wallet to be locked after failed Unlock"
    );

    w.unlock(PRIV_PASS, None).expect("failed to unlock wallet");
    let err = w.unlock(b"incorrect", None).unwrap_err();
    assert!(
        err.is_kind(Kind::Passphrase),
        "expected Passphrase error on bad Unlock"
    );
    assert!(
        w.locked(),
        "expected wallet to lock after unlocking with bad passphrase"
    );
}

/// If the wallet is currently unlocked without any timeout, timeout is
/// ignored and, if non-nil, is read in a background task to avoid
/// blocking sends.
fn test_no_nil_timeout_replacement(w: &Wallet) {
    w.unlock(PRIV_PASS, None).expect("failed to unlock wallet");
    let (time_chan, timeout) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout))
        .expect("failed to unlock wallet with time channel");
    within_guard(move || time_chan.send(())).expect("time channel was not read");
    assert!(
        !w.locked(),
        "expected wallet to remain unlocked due to previous unlock without timeout"
    );
}

/// If the wallet is locked and a non-nil timeout is provided, the wallet
/// will be locked in the background after reading from the channel.
fn test_non_nil_timeout_lock(w: &Wallet) {
    let rx = events(w);
    let (time_chan, timeout) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout))
        .expect("failed to unlock wallet");
    time_chan.send(()).expect("timeout task gone");
    // Allow time for lock in background.
    wait_for(&rx, LockEvent::LockedTimeout);
    assert!(w.locked(), "wallet should have locked after timeout");
    w.set_lock_log(None);
}

/// If the wallet is already unlocked with a previous timeout, the new
/// timeout replaces the prior.
fn test_timeout_replacement(w: &Wallet) {
    let rx = events(w);
    let (time_chan1, timeout1) = Timeout::channel();
    let (time_chan2, timeout2) = Timeout::channel();
    w.unlock(PRIV_PASS, Some(timeout1))
        .expect("failed to unlock wallet");
    w.unlock(PRIV_PASS, Some(timeout2))
        .expect("failed to unlock wallet");
    time_chan2.send(()).expect("timeout task gone");
    // Allow time for lock in background.
    wait_for(&rx, LockEvent::LockedTimeout);
    assert!(w.locked(), "wallet did not lock using replacement timeout");
    within_guard(move || time_chan1.send(())).expect("previous timeout was not read in background");
    w.set_lock_log(None);
}
