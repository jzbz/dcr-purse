// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Thread-safe blocking wait/notify wrapper around [`dcroxide_mixing::Pool`]
//! (`dcrd/mixing@v0.7.5/mixpool`, Spec 12 §5.14, OQ1 (a)).
//!
//! [`dcroxide_mixing::Pool`] implements the full mixpool validation, orphan
//! handling, session indexing, expiry, and misbehavior observer synchronously.
//! [`MixPool`] wraps it in a `Mutex` + `Condvar` to supply the blocking
//! `receive(ctx, sid, kind, expected)` semantics required by the StakeShuffle
//! client, counting `RS` (`MsgMixSecrets`) messages toward any stage's distinct
//! sender count and returning partial results cleanly when `ctx` expires.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dcroxide_chainhash::Hash;
use dcroxide_mixing::{MixBlockChain, Pool, PoolError, PoolMessage, Received, no_mempool_spent};
use dcroxide_wire::{
    MsgMixCiphertexts, MsgMixConfirm, MsgMixDCNet, MsgMixFactoredPoly, MsgMixKeyExchange,
    MsgMixPairReq, MsgMixSecrets, MsgMixSlotReserve,
};
use purse_ctx::Ctx;

/// Which message stage [`MixPool::receive`] is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveKind {
    /// Key exchange messages (`mixkeyxchg`).
    Ke,
    /// Ciphertexts messages (`mixcphrtxt`).
    Ct,
    /// Slot reservation messages (`mixslotres`).
    Sr,
    /// XOR DC-net messages (`mixdcnet`).
    Dc,
    /// Confirmation messages (`mixconfirm`).
    Cm,
    /// Factored polynomial messages (`mixfactpoly`).
    Fp,
    /// Revealed secrets messages (`mixsecrets`).
    Rs,
    /// Snapshot every accepted message in the session immediately (no wait).
    All,
}

/// Collected session messages returned by [`MixPool::receive`].
#[derive(Clone, Debug, Default)]
pub struct StageMessages {
    /// Key exchanges collected.
    pub kes: Vec<MsgMixKeyExchange>,
    /// Ciphertexts collected.
    pub cts: Vec<MsgMixCiphertexts>,
    /// Slot reservations collected.
    pub srs: Vec<MsgMixSlotReserve>,
    /// DC-net messages collected.
    pub dcs: Vec<MsgMixDCNet>,
    /// Confirmations collected.
    pub cms: Vec<MsgMixConfirm>,
    /// Factored polynomials collected.
    pub fps: Vec<MsgMixFactoredPoly>,
    /// Revealed secrets collected (populated only for `ReceiveKind::Rs` or `All`).
    pub rss: Vec<MsgMixSecrets>,
}

/// Error returned by [`MixPool::receive`], carrying any partial messages
/// collected before the error (for example, partial stage messages when
/// `error == PoolError::SecretsRevealed`).
#[derive(Debug)]
pub struct ReceiveError {
    /// Partial messages collected for the requested stage.
    pub partial: Box<StageMessages>,
    /// Underlying pool error.
    pub error: PoolError,
}

impl std::fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}

impl std::error::Error for ReceiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Thread-safe, blocking-receive wrapper over [`dcroxide_mixing::Pool`].
///
/// Created without a `MixUtxoFetcher` (`utxo_fetcher = None`) and using
/// [`no_mempool_spent`], matching `dcrwallet`'s wallet-side mixpool
/// (Spec 13 §3.1).
pub struct MixPool<B: MixBlockChain> {
    inner: Arc<(Mutex<Pool<B>>, Condvar)>,
}

impl<B: MixBlockChain> Clone for MixPool<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<B: MixBlockChain> MixPool<B> {
    /// Create a new wallet-side [`MixPool`] with no UTXO fetcher.
    #[must_use]
    pub fn new(blockchain: B) -> Self {
        let pool = Pool::new(blockchain, None);
        Self {
            inner: Arc::new((Mutex::new(pool), Condvar::new())),
        }
    }

    /// Create a [`MixPool`] with a custom clock returning Unix nanoseconds for
    /// deterministic tests (forwards to `Pool::new_with_clock`).
    #[must_use]
    pub fn new_with_clock(blockchain: B, now_fn: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        let pool = Pool::new_with_clock(blockchain, None, now_fn);
        Self {
            inner: Arc::new((Mutex::new(pool), Condvar::new())),
        }
    }

    /// Epoch duration in seconds (600 s mainnet/simnet/regnet, 180 s testnet3).
    #[must_use]
    pub fn epoch_secs(&self) -> i64 {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epoch_secs()
    }

    /// Epoch duration as a [`Duration`].
    #[must_use]
    pub fn epoch(&self) -> Duration {
        Duration::from_secs(self.epoch_secs().max(0) as u64)
    }

    /// Accept a mixing message from `src` (0 = local wallet, peer ID otherwise).
    /// Wakes any waiting [`Self::receive`] calls if any message was accepted.
    pub fn accept_message(
        &self,
        msg: &PoolMessage,
        src: u64,
    ) -> Result<Vec<PoolMessage>, PoolError> {
        let accepted = {
            let mut pool = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            pool.accept_message(msg, src, &no_mempool_spent)?
        };
        if !accepted.is_empty() {
            self.inner.1.notify_all();
        }
        Ok(accepted)
    }

    /// Look up an accepted (non-orphan) message by hash.
    pub fn message(&self, hash: &Hash) -> Result<PoolMessage, PoolError> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .message(hash)
    }

    /// Look up a recently removed message by hash (for SPV `getdata` grace).
    #[must_use]
    pub fn recent_message(&self, hash: &Hash) -> Option<PoolMessage> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recent_message(hash)
    }

    /// Whether the pool currently holds `hash`.
    #[must_use]
    pub fn have_message(&self, hash: &Hash) -> bool {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .have_message(hash)
    }

    /// All pair requests currently in the pool.
    #[must_use]
    pub fn mix_prs(&self) -> Vec<MsgMixPairReq> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mix_prs()
    }

    /// Pair requests compatible with `pairing` (deduplicating double-spent
    /// outpoints by keeping the higher expiry).
    #[must_use]
    pub fn compatible_prs(&self, pairing: &[u8]) -> Vec<MsgMixPairReq> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .compatible_prs(pairing)
    }

    /// Latest KE messages referencing PRs of `pairing` at `epoch`.
    #[must_use]
    pub fn receive_kes_by_pairing(&self, pairing: &[u8], epoch: u64) -> Vec<MsgMixKeyExchange> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .receive_kes_by_pairing(pairing, epoch)
    }

    /// Remove a single message from the pool.
    pub fn remove_message(&self, msg: &PoolMessage) -> Result<(), PoolError> {
        let res = self
            .inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_message(msg);
        if res.is_ok() {
            self.inner.1.notify_all();
        }
        res
    }

    /// Remove all messages belonging to session `sid`.
    pub fn remove_session(&self, sid: [u8; 32]) {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_session(sid);
        self.inner.1.notify_all();
    }

    /// Remove all sessions that have collected a CM for every PR (`Q34`).
    pub fn remove_confirmed_sessions(&self) {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_confirmed_sessions();
        self.inner.1.notify_all();
    }

    /// Remove PRs whose owners sent no KE during `epoch`.
    pub fn remove_unresponsive_during_epoch(&self, prs: &[MsgMixPairReq], epoch: u64) {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove_unresponsive_during_epoch(prs, epoch);
        self.inner.1.notify_all();
    }

    /// Expire messages at `height` synchronously (called at the epoch tick).
    pub fn expire_messages(&self, height: u32) {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .expire_messages(height);
        self.inner.1.notify_all();
    }

    /// Run the misbehavior observer over `prev_epoch`.
    pub fn check_prev_epoch(&self, prev_epoch: u64) -> Result<(), PoolError> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .check_prev_epoch(prev_epoch)
    }

    /// Filter out PRs flagged by the misbehavior observer.
    #[must_use]
    pub fn exclude_prs(&self, prs: &[MsgMixPairReq]) -> Vec<MsgMixPairReq> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .exclude_prs(prs)
    }

    /// Wait until at least `expected` distinct sender identities have submitted
    /// a `kind` message (or an `RS` message, per Spec 12 §9 item 38) for
    /// session `sid`, or until `ctx` cancels / `deadline` elapses.
    ///
    /// Mirrors Go's `mixpool.Pool.Receive`:
    /// - When `kind == ReceiveKind::All`, returns immediately with every
    ///   accepted message in the session.
    /// - A deadline/context cancellation is **not** an error: partial results
    ///   are returned so timeout blame can inspect them.
    /// - If any `RS` message exists in the session while `kind != Rs` and
    ///   `kind != All`, returns `Err(ReceiveError { partial, error: PoolError::SecretsRevealed })`
    ///   so the caller receives both the partial stage messages and the
    ///   `SecretsRevealed` signal.
    /// - Returns `Err(ReceiveError { .. })` if session `sid` does not exist in
    ///   the pool.
    pub fn receive(
        &self,
        ctx: &Ctx,
        sid: [u8; 32],
        kind: ReceiveKind,
        expected: usize,
        deadline: Option<Instant>,
    ) -> Result<StageMessages, ReceiveError>
    where
        B: Send + 'static,
    {
        // Attach a cancellation callback to a short-lived child context so
        // waiting threads unblock immediately when `ctx` cancels without
        // retaining callbacks on a long-lived parent `ctx`.
        let (wait_ctx, wait_cancel) = ctx.with_cancel();
        let active = Arc::new(AtomicBool::new(true));
        let active_cb = Arc::clone(&active);
        let inner_wake = Arc::downgrade(&self.inner);
        wait_ctx.after_func(move || {
            if !active_cb.load(Ordering::Acquire) {
                return;
            }
            if let Some(inner) = inner_wake.upgrade() {
                // Take and drop the mutex briefly to avoid lost-wakeup races
                // with `condvar.wait*`.
                let _g = inner.0.lock().unwrap_or_else(PoisonError::into_inner);
                inner.1.notify_all();
            }
        });
        struct WakeDrop {
            active: Arc<AtomicBool>,
            _cancel: purse_ctx::Cancel,
        }
        impl Drop for WakeDrop {
            fn drop(&mut self) {
                self.active.store(false, Ordering::Release);
            }
        }
        let _wake_drop = WakeDrop {
            active,
            _cancel: wait_cancel,
        };

        let mut pool = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);

        loop {
            // Only populate the requested stage (plus `rss`, which counts as a
            // stage message per Spec 12 §9 item 38 and signals SecretsRevealed)
            // instead of deep-cloning all 7 stages on every wakeup.
            let mut snap = Received {
                sid,
                kes: matches!(kind, ReceiveKind::Ke | ReceiveKind::All).then(Vec::new),
                cts: matches!(kind, ReceiveKind::Ct | ReceiveKind::All).then(Vec::new),
                srs: matches!(kind, ReceiveKind::Sr | ReceiveKind::All).then(Vec::new),
                dcs: matches!(kind, ReceiveKind::Dc | ReceiveKind::All).then(Vec::new),
                cms: matches!(kind, ReceiveKind::Cm | ReceiveKind::All).then(Vec::new),
                fps: matches!(kind, ReceiveKind::Fp | ReceiveKind::All).then(Vec::new),
                rss: Some(Vec::new()),
                receive_all: true,
            };
            match pool.receive(&mut snap) {
                Ok(()) | Err(PoolError::SecretsRevealed) => {}
                Err(error) => {
                    return Err(ReceiveError {
                        partial: Box::default(),
                        error,
                    });
                }
            }

            if kind == ReceiveKind::All {
                return Ok(StageMessages {
                    kes: snap.kes.unwrap_or_default(),
                    cts: snap.cts.unwrap_or_default(),
                    srs: snap.srs.unwrap_or_default(),
                    dcs: snap.dcs.unwrap_or_default(),
                    cms: snap.cms.unwrap_or_default(),
                    fps: snap.fps.unwrap_or_default(),
                    rss: snap.rss.unwrap_or_default(),
                });
            }

            let count = count_distinct_senders(&snap, kind);
            let done_waiting = count >= expected
                || ctx.is_done()
                || deadline.is_some_and(|dl| Instant::now() >= dl);

            if done_waiting {
                let has_rs = snap.rss.as_ref().is_some_and(|v| !v.is_empty());
                let out = extract_stage(snap, kind);
                if kind != ReceiveKind::Rs && has_rs {
                    return Err(ReceiveError {
                        partial: Box::new(out),
                        error: PoolError::SecretsRevealed,
                    });
                }
                return Ok(out);
            }

            pool = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        continue;
                    }
                    let (g, _) = self
                        .inner
                        .1
                        .wait_timeout(pool, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    g
                }
                None => self
                    .inner
                    .1
                    .wait(pool)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Wait until any candidate session `(sid, expected_ke_count)` in
    /// `candidates` has collected at least `expected_ke_count` KE messages (or
    /// returns `None` on deadline / cancellation / `SecretsRevealed` across all
    /// candidates).
    ///
    /// Checks candidates in slice order on every wakeup, matching Go's
    /// `completePairing` (`mixclient/client.go:1416-1487`) without spawning
    /// per-run waiter threads.
    pub(crate) fn receive_any_ke(
        &self,
        ctx: &Ctx,
        candidates: &[([u8; 32], usize)],
        deadline: Option<Instant>,
    ) -> Result<Option<(usize, Vec<MsgMixKeyExchange>)>, PoolError>
    where
        B: Send + 'static,
    {
        if candidates.is_empty() {
            return Ok(None);
        }

        let (wait_ctx, wait_cancel) = ctx.with_cancel();
        let active = Arc::new(AtomicBool::new(true));
        let active_cb = Arc::clone(&active);
        let inner_wake = Arc::downgrade(&self.inner);
        wait_ctx.after_func(move || {
            if !active_cb.load(Ordering::Acquire) {
                return;
            }
            if let Some(inner) = inner_wake.upgrade() {
                let _g = inner.0.lock().unwrap_or_else(PoisonError::into_inner);
                inner.1.notify_all();
            }
        });
        struct WakeDrop {
            active: Arc<AtomicBool>,
            _cancel: purse_ctx::Cancel,
        }
        impl Drop for WakeDrop {
            fn drop(&mut self) {
                self.active.store(false, Ordering::Release);
            }
        }
        let _wake_drop = WakeDrop {
            active,
            _cancel: wait_cancel,
        };

        let mut pool = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);

        loop {
            let mut all_errored = true;
            let mut last_err: Option<PoolError> = None;

            for (idx, &(sid, expected)) in candidates.iter().enumerate() {
                let mut snap = Received {
                    sid,
                    kes: Some(Vec::new()),
                    cts: None,
                    srs: None,
                    dcs: None,
                    cms: None,
                    fps: None,
                    rss: None,
                    receive_all: false,
                };
                match pool.receive(&mut snap) {
                    Ok(()) => {
                        all_errored = false;
                        let kes = snap.kes.unwrap_or_default();
                        if kes.len() >= expected {
                            return Ok(Some((idx, kes)));
                        }
                    }
                    Err(PoolError::SecretsRevealed) => {
                        last_err = Some(PoolError::SecretsRevealed);
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }

            if all_errored {
                if let Some(e) = last_err {
                    return Err(e);
                }
                return Ok(None);
            }

            if ctx.is_done() || deadline.is_some_and(|dl| Instant::now() >= dl) {
                return Ok(None);
            }

            pool = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        continue;
                    }
                    let (g, _) = self
                        .inner
                        .1
                        .wait_timeout(pool, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    g
                }
                None => self
                    .inner
                    .1
                    .wait(pool)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Wait until at least one `MsgMixFactoredPoly` from a peer identity NOT in
    /// `checked_identities` is present in session `sid`, or until `RS` arrives
    /// (`PoolError::SecretsRevealed`), or until `ctx` / `deadline` elapses.
    ///
    /// Replaces Go's busy-spin loop in `Client.roots` (OQ2 `Q5` / ADR-0010 Open
    /// point 5).
    pub(crate) fn wait_for_new_fp(
        &self,
        ctx: &Ctx,
        sid: [u8; 32],
        checked_identities: &HashSet<[u8; 33]>,
        deadline: Option<Instant>,
    ) -> Result<Vec<MsgMixFactoredPoly>, PoolError>
    where
        B: Send + 'static,
    {
        let (wait_ctx, wait_cancel) = ctx.with_cancel();
        let active = Arc::new(AtomicBool::new(true));
        let active_cb = Arc::clone(&active);
        let inner_wake = Arc::downgrade(&self.inner);
        wait_ctx.after_func(move || {
            if !active_cb.load(Ordering::Acquire) {
                return;
            }
            if let Some(inner) = inner_wake.upgrade() {
                let _g = inner.0.lock().unwrap_or_else(PoisonError::into_inner);
                inner.1.notify_all();
            }
        });
        struct WakeDrop {
            active: Arc<AtomicBool>,
            _cancel: purse_ctx::Cancel,
        }
        impl Drop for WakeDrop {
            fn drop(&mut self) {
                self.active.store(false, Ordering::Release);
            }
        }
        let _wake_drop = WakeDrop {
            active,
            _cancel: wait_cancel,
        };

        let mut pool = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let mut snap = Received {
                sid,
                kes: None,
                cts: None,
                srs: None,
                dcs: None,
                cms: None,
                fps: Some(Vec::new()),
                rss: None,
                receive_all: false,
            };
            match pool.receive(&mut snap) {
                Ok(()) => {}
                Err(e) => return Err(e),
            }
            let fps = snap.fps.unwrap_or_default();
            let has_new = fps
                .iter()
                .any(|fp| !checked_identities.contains(&fp.identity));
            if has_new || ctx.is_done() || deadline.is_some_and(|dl| Instant::now() >= dl) {
                return Ok(fps);
            }
            pool = match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        continue;
                    }
                    let (g, _) = self
                        .inner
                        .1
                        .wait_timeout(pool, rem)
                        .unwrap_or_else(PoisonError::into_inner);
                    g
                }
                None => self
                    .inner
                    .1
                    .wait(pool)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

fn count_distinct_senders(snap: &Received, kind: ReceiveKind) -> usize {
    let mut seen: HashSet<[u8; 33]> = HashSet::new();
    match kind {
        ReceiveKind::Ke => {
            if let Some(v) = &snap.kes {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Ct => {
            if let Some(v) = &snap.cts {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Sr => {
            if let Some(v) = &snap.srs {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Dc => {
            if let Some(v) = &snap.dcs {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Cm => {
            if let Some(v) = &snap.cms {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Fp => {
            if let Some(v) = &snap.fps {
                for m in v {
                    seen.insert(m.identity);
                }
            }
        }
        ReceiveKind::Rs | ReceiveKind::All => {}
    }
    // Spec 12 §9 item 38: RS messages count as a stage message for their sender.
    if let Some(v) = &snap.rss {
        for m in v {
            seen.insert(m.identity);
        }
    }
    seen.len()
}

fn extract_stage(snap: Received, kind: ReceiveKind) -> StageMessages {
    let mut out = StageMessages::default();
    match kind {
        ReceiveKind::Ke => out.kes = snap.kes.unwrap_or_default(),
        ReceiveKind::Ct => out.cts = snap.cts.unwrap_or_default(),
        ReceiveKind::Sr => out.srs = snap.srs.unwrap_or_default(),
        ReceiveKind::Dc => out.dcs = snap.dcs.unwrap_or_default(),
        ReceiveKind::Cm => out.cms = snap.cms.unwrap_or_default(),
        ReceiveKind::Fp => out.fps = snap.fps.unwrap_or_default(),
        ReceiveKind::Rs => out.rss = snap.rss.unwrap_or_default(),
        ReceiveKind::All => {
            out.kes = snap.kes.unwrap_or_default();
            out.cts = snap.cts.unwrap_or_default();
            out.srs = snap.srs.unwrap_or_default();
            out.dcs = snap.dcs.unwrap_or_default();
            out.cms = snap.cms.unwrap_or_default();
            out.fps = snap.fps.unwrap_or_default();
            out.rss = snap.rss.unwrap_or_default();
        }
    }
    out
}
