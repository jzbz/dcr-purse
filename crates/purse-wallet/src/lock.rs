// Copyright (c) 2015-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's passphrase lock state (`wallet/wallet.go:1712-1867`; spec
//! 06 §5.10): `Unlock` with its optional timeout, `Lock`, and the timeout
//! tasks.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use purse_errors::{AnyError, Kind, Op, e};
use purse_udb::Manager;

enum TimeoutKind {
    After(Duration),
    Custom {
        wait: Box<dyn FnOnce() + Send>,
        after_lock: Option<Box<dyn FnOnce() + Send>>,
    },
}

/// An unlock timeout: what Go passes to `Unlock` as a `<-chan time.Time`.
///
/// It fires when its wait returns. Go's timeout task receives one value
/// from the channel and locks the wallet unless a later unlock cancelled
/// it; a cancelled task still receives that one value, so that a caller's
/// send never blocks forever. Here custom channel/closure waits run once
/// in either case on a thread of their own, while duration timeouts
/// created with [`Timeout::after`] wait on a cancellable condition
/// variable so cancelling or locking wakes and exits the thread promptly
/// (and an ignored duration timeout spawns no drain thread at all).
///
/// [`Timeout::channel`] gives the shape Go's tests use, an unbuffered
/// channel whose send returns once the task has taken the value;
/// [`Timeout::from_receiver`] wraps any channel, where a closed channel
/// (every sender dropped) fires at once as a receive from a closed Go
/// channel does; [`Timeout::from_fn`] takes any blocking wait, such as a
/// clock's timer, so that tests can drive time without sleeping (ADR-0008).
pub struct Timeout {
    kind: TimeoutKind,
}

impl std::fmt::Debug for Timeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Timeout")
    }
}

impl Timeout {
    /// A cancellation-aware timeout that fires after `dur` elapses, waking
    /// and exiting immediately if cancelled by a subsequent lock or unlock.
    pub fn after(dur: Duration) -> Timeout {
        Timeout {
            kind: TimeoutKind::After(dur),
        }
    }

    /// A timeout that fires when `wait` returns.
    pub fn from_fn(wait: impl FnOnce() + Send + 'static) -> Timeout {
        Timeout {
            kind: TimeoutKind::Custom {
                wait: Box::new(wait),
                after_lock: None,
            },
        }
    }

    /// A timeout that fires when `wait` returns and invokes `after_lock` once
    /// the timeout task has completed any resulting wallet lock (or been
    /// drained/cancelled).
    pub fn from_fn_with_completion(
        wait: impl FnOnce() + Send + 'static,
        after_lock: impl FnOnce() + Send + 'static,
    ) -> Timeout {
        Timeout {
            kind: TimeoutKind::Custom {
                wait: Box::new(wait),
                after_lock: Some(Box::new(after_lock)),
            },
        }
    }

    /// A timeout that fires when `rx` yields a value or every sender is
    /// dropped.
    pub fn from_receiver<T: Send + 'static>(rx: Receiver<T>) -> Timeout {
        Timeout::from_fn(move || {
            let _ = rx.recv();
        })
    }

    /// A rendezvous channel and the timeout it fires: a send returns once
    /// the timeout task has received it, as on Go's unbuffered `chan
    /// time.Time`, and fails (instead of blocking) once no task will.
    pub fn channel() -> (SyncSender<()>, Timeout) {
        let (tx, rx) = sync_channel(0);
        (tx, Timeout::from_receiver(rx))
    }
}

/// Cancellation handle shared between `LockState` and an armed timeout task.
struct TimeoutCancel {
    cancelled: AtomicBool,
    mu: Mutex<bool>,
    cv: Condvar,
}

impl TimeoutCancel {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            mu: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut guard = self.mu.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = true;
        self.cv.notify_all();
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Waits for `dur` to elapse or until [`Self::cancel`] is called.
    /// Slices long waits into 24-hour chunks so durations up to
    /// `Duration::from_secs(i64::MAX as u64)` never overflow OS `timespec`.
    fn wait_duration(&self, dur: Duration) {
        const MAX_SLICE: Duration = Duration::from_secs(86_400);
        let mut remaining = dur;
        let mut guard = self.mu.lock().unwrap_or_else(PoisonError::into_inner);
        while !*guard && !remaining.is_zero() {
            let slice = remaining.min(MAX_SLICE);
            let t0 = Instant::now();
            let (g, _) = self
                .cv
                .wait_timeout(guard, slice)
                .unwrap_or_else(PoisonError::into_inner);
            guard = g;
            remaining = remaining.saturating_sub(t0.elapsed());
        }
    }
}

/// One of the lock state's messages, which Go's `Unlock`, `Lock` and its
/// timeout task log at info level. The wallet hands each to the hook set
/// with [`Wallet::set_lock_log`](crate::Wallet::set_lock_log).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockEvent {
    /// An unlocked wallet was locked by an unlock with another passphrase.
    LockedIncorrectPassphrase,
    /// A timeout locked the wallet.
    LockedTimeout,
    /// The wallet was unlocked with no time limit, from locked or from a
    /// timed unlock.
    UnlockedNoTimeLimit,
    /// The wallet was unlocked with a timeout; logged also when the
    /// timeout is ignored because the wallet was already unlocked without
    /// one (spec 06 §5.10, "misleading").
    UnlockedTemporarily,
}

impl LockEvent {
    /// Go's log text.
    pub fn message(self) -> &'static str {
        match self {
            LockEvent::LockedIncorrectPassphrase => {
                "The wallet has been locked due to an incorrect passphrase."
            }
            LockEvent::LockedTimeout => "The wallet has been locked due to timeout.",
            LockEvent::UnlockedNoTimeLimit => "The wallet has been unlocked without a time limit",
            LockEvent::UnlockedTemporarily => "The wallet has been temporarily unlocked",
        }
    }
}

/// The hook that receives the lock state's [`LockEvent`]s. It runs on the
/// thread that caused the event (a timeout's on its task thread), after
/// the wallet's locks are released, and must not block for long.
pub type LockLog = Arc<dyn Fn(LockEvent) + Send + Sync>;

/// The state the wallet's lock methods and its timeout tasks share: Go's
/// `passphraseUsedMu`, `passphraseTimeoutMu` with `passphraseTimeoutCancel`,
/// and the address manager they lock.
pub(crate) struct LockState {
    pub(crate) manager: Arc<Manager>,
    /// Go's `passphraseUsedMu`: read by `Unlock`, written by `Lock`.
    passphrase_used: RwLock<()>,
    /// Go's `passphraseTimeoutCancel` under `passphraseTimeoutMu`: the
    /// armed timeout task's cancel handle, `None` when none is armed.
    timeout_cancel: Mutex<Option<Arc<TimeoutCancel>>>,
    log: RwLock<Option<LockLog>>,
}

impl LockState {
    pub(crate) fn new(manager: Arc<Manager>) -> LockState {
        LockState {
            manager,
            passphrase_used: RwLock::new(()),
            timeout_cancel: Mutex::new(None),
            log: RwLock::new(None),
        }
    }

    fn cancel_slot(&self) -> MutexGuard<'_, Option<Arc<TimeoutCancel>>> {
        self.timeout_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_log(&self, log: Option<LockLog>) {
        *self.log.write().unwrap_or_else(PoisonError::into_inner) = log;
    }

    /// Runs `f` while holding the exclusive write lock on
    /// `passphrase_used` (Go's `w.passphraseUsedMu.Lock()`), serializing
    /// passphrase changes with `Unlock` and `Lock`.
    pub(crate) fn with_passphrase_write_lock<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = self
            .passphrase_used
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        f()
    }

    fn emit(&self, ev: LockEvent) {
        let hook = self
            .log
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(ev);
        }
    }

    /// Go's `Lock` (`wallet/wallet.go:1842-1849`): locks the address
    /// manager, ignoring its refusal of a locked or watching-only wallet,
    /// and cancels any armed unlock timeout (Phase 4 OQ10 / QK-0137:
    /// fixed in Phase 7 so a timeout armed before `Lock` cannot fire and
    /// lock the wallet after a later unlock).
    pub(crate) fn lock(&self) {
        let _used = self
            .passphrase_used
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let mut slot = self.cancel_slot();
        // QK-0160: the manager drops every account key, the locked and
        // watching-only cases included, and still returns Go's refusal,
        // which Go's Wallet.Lock discards too.
        let _ = self.manager.lock();
        if let Some(old) = slot.take() {
            old.cancel();
        }
    }

    /// Go's `Unlock` (`wallet/wallet.go:1712-1744`).
    pub(crate) fn unlock(
        self: &Arc<Self>,
        passphrase: &[u8],
        timeout: Option<Timeout>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.Unlock");
        let (was_locked, checked) = {
            let _used = self
                .passphrase_used
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            (
                self.manager.is_locked(),
                self.manager.unlocked_with_passphrase(passphrase),
            )
        };
        // Go's tagless switch: WatchingOnly, Passphrase, Locked, nil, then
        // its `default`, wherever that is written.
        let armed = match checked {
            Ok(()) => self.replace_passphrase_timeout(was_locked, timeout),
            Err(err) if err.is_kind(Kind::WatchingOnly) => return Err(e!(OP, err).into()),
            Err(err) if err.is_kind(Kind::Passphrase) => {
                self.lock();
                if !was_locked {
                    self.emit(LockEvent::LockedIncorrectPassphrase);
                }
                return Err(e!(OP, err).into());
            }
            Err(err) if err.is_kind(Kind::Locked) => {
                // Held until the timeout is replaced, as Go's deferred
                // RUnlock holds it.
                let _used = self
                    .passphrase_used
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Err(err) = self.manager.unlock(passphrase) {
                    return Err(e!(OP, Kind::Passphrase, err).into());
                }
                self.replace_passphrase_timeout(was_locked, timeout)
            }
            Err(err) => return Err(e!(OP, err).into()),
        };
        match armed {
            Ok(events) => {
                for ev in events {
                    self.emit(ev);
                }
                Ok(())
            }
            Err(refused) => {
                // The operating system refused the timeout task a thread
                // (ADR-0008 item 4): the wallet must not stay unlocked
                // past a limit nobody enforces.
                self.lock();
                Err(e!(
                    OP,
                    format!("cannot start the unlock timeout task: {refused}")
                )
                .into())
            }
        }
    }

    /// Go's `replacePassphraseTimeout` (`wallet/wallet.go:1804-1839`;
    /// spec 06 §5.10, truth table): returns the events to log, or the
    /// refusal of a thread for an armed timeout, after which no timeout is
    /// armed.
    fn replace_passphrase_timeout(
        self: &Arc<Self>,
        was_locked: bool,
        new_timeout: Option<Timeout>,
    ) -> Result<Vec<LockEvent>, io::Error> {
        let mut slot = self.cancel_slot();
        let had_timeout = slot.is_some();
        let arming = new_timeout.is_some();
        match new_timeout {
            Some(t) if !was_locked && !had_timeout => {
                // Already unlocked without a limit: duration timeouts need no
                // drain thread at all; custom channel/callback timeouts are
                // drained so senders never block (a refused thread drops it).
                if let TimeoutKind::Custom { wait, after_lock } = t.kind {
                    let _ = std::thread::Builder::new()
                        .name("wallet-timeout-drain".into())
                        .spawn(move || {
                            wait();
                            if let Some(done) = after_lock {
                                done();
                            }
                        });
                }
            }
            new_timeout => {
                let old = slot.take();
                let new_cancel = new_timeout.as_ref().map(|_| Arc::new(TimeoutCancel::new()));
                slot.clone_from(&new_cancel);
                if let Some(old) = old {
                    old.cancel();
                }
                if let (Some(t), Some(cancel)) = (new_timeout, new_cancel) {
                    let state = Arc::clone(self);
                    // A task whose timeout fires as it is cancelled may
                    // lock or not; Go's select picks either way when both
                    // are ready (ADR-0008 item 3).
                    let spawned = std::thread::Builder::new()
                        .name("wallet-unlock-timeout".into())
                        .spawn(move || {
                            let after_lock = match t.kind {
                                TimeoutKind::After(dur) => {
                                    cancel.wait_duration(dur);
                                    None
                                }
                                TimeoutKind::Custom { wait, after_lock } => {
                                    wait();
                                    after_lock
                                }
                            };
                            if !cancel.is_cancelled() {
                                state.lock();
                                state.emit(LockEvent::LockedTimeout);
                            }
                            if let Some(done) = after_lock {
                                done();
                            }
                        });
                    if let Err(refused) = spawned {
                        *slot = None;
                        return Err(refused);
                    }
                }
            }
        }
        let mut events = Vec::new();
        if (was_locked || had_timeout) && !arming {
            events.push(LockEvent::UnlockedNoTimeLimit);
        }
        if (was_locked || !had_timeout) && arming {
            events.push(LockEvent::UnlockedTemporarily);
        }
        Ok(events)
    }
}
