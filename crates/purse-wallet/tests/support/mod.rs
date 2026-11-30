// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Helpers the integration tests share: wallets on stores in memory, a
//! seeded random source, and a receiver of the lock state's events.

#![allow(dead_code, reason = "each test binary uses a different part")]

use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dcroxide_chaincfg::Params;
use purse_dcrutil::Amount;
use purse_snacl::{Limits, OsRandom, RandomSource, RandomSourceError};
use purse_store::{OpenOptions, Store};
use purse_testutil::SplitMix64;
use purse_wallet::{Config, LockEvent, Wallet};
use redb::backends::InMemoryBackend;

/// Upstream's `InsecurePubPassphrase`.
pub const PUB_PASS: &[u8] = b"public";
/// Upstream's `testPrivPass` (`wallet/setup_test.go:18`).
pub const PRIV_PASS: &[u8] = b"private";

/// How long a test waits for an event a background task must deliver
/// before it fails. A guard against a hang, not a delay: every wait
/// returns as soon as the event arrives.
pub const GUARD: Duration = Duration::from_secs(30);

/// Upstream's `basicWalletConfig` (`wallet/setup_test.go:20-26`): gap
/// limit 20 and relay fee 1e5 (its simnet parameters are the network
/// argument; mixing is not read yet).
pub fn basic_config() -> Config {
    Config {
        gap_limit: 20,
        relay_fee: Amount(100_000),
        ..Config::default()
    }
}

/// An empty store in memory.
pub fn memory_store() -> Store {
    OpenOptions::new()
        .create_on_backend(InMemoryBackend::new(), |_| Ok(()))
        .expect("in-memory store")
}

/// A random source over SplitMix64, counting the bytes it gives.
#[derive(Clone)]
pub struct Seeded {
    pub rng: SplitMix64,
    pub drawn: Arc<Mutex<usize>>,
}

impl Seeded {
    pub fn new(seed: u64) -> Seeded {
        Seeded {
            rng: SplitMix64(seed),
            drawn: Arc::new(Mutex::new(0)),
        }
    }

    pub fn drawn(&self) -> usize {
        *self.drawn.lock().unwrap()
    }
}

impl RandomSource for Seeded {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
        for chunk in buf.chunks_mut(8) {
            let v = self.rng.next_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
        let mut n = self.drawn.lock().unwrap();
        *n = n.saturating_add(buf.len());
        Ok(())
    }
}

/// Upstream's `testWallet` (`wallet/setup_test.go:28-55`): creates a
/// wallet from `seed` (a random one when `None`) on a store in memory with
/// the insecure public passphrase and `testPrivPass`, and opens it with
/// `cfg`.
pub fn test_wallet(params: Params, cfg: Config, seed: Option<&[u8]>) -> Wallet {
    let store = memory_store();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        seed,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open")
}

/// A simnet wallet from upstream's basic configuration.
pub fn simnet_wallet() -> Wallet {
    test_wallet(dcroxide_chaincfg::simnet_params(), basic_config(), None)
}

/// Installs a lock log on `w` that forwards every event to the returned
/// receiver.
pub fn events(w: &Wallet) -> Receiver<LockEvent> {
    let (tx, rx) = channel();
    let tx = Mutex::new(tx);
    w.set_lock_log(Some(Arc::new(move |ev| {
        let _ = tx.lock().unwrap().send(ev);
    })));
    rx
}

/// Waits for `want` on `rx`, skipping other events; panics after
/// [`GUARD`].
pub fn wait_for(rx: &Receiver<LockEvent>, want: LockEvent) {
    loop {
        match rx.recv_timeout(GUARD) {
            Ok(ev) if ev == want => return,
            Ok(_) => continue,
            Err(RecvTimeoutError::Timeout) => panic!("no {want:?} within {GUARD:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("lock log dropped"),
        }
    }
}

/// Every event queued on `rx` now, without waiting.
pub fn drain(rx: &Receiver<LockEvent>) -> Vec<LockEvent> {
    rx.try_iter().collect()
}

/// Runs `f` on a thread of its own and returns its result, failing the
/// test if it has not returned after [`GUARD`] (a send on a rendezvous
/// channel that no task would ever read).
pub fn within_guard<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(GUARD)
        .unwrap_or_else(|_| panic!("did not complete within {GUARD:?}"))
}
