// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Shared service state (`GrpcServiceContext`), temporary unlock guard
//! (`P-UNLOCK`, spec 19 §5.4.1), atomic sync exclusion (Phase 12 OQ4 (a)),
//! and address helpers (`is_loopback`, `normalize_spv_address`).

use std::net::IpAddr;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use dcroxide_chaincfg::Params;
use purse_config::gostd::{join_host_port, split_host_port};
use purse_ctx::{Cancel, Ctx};
use purse_loader::Loader;
use purse_logging::SubsystemLogger;
use purse_rpcsync::{SyncLogger, Syncer as RpcSyncer};
use purse_spv::Syncer as SpvSyncer;
use purse_wallet::{Timeout, Wallet};
use purse_wsrpc::DialFn;
use tonic::Status;
use zeroize::Zeroizing;

use crate::errors::{service_not_ready, translate_error};

/// Optional daemon hook notified whenever gRPC `RpcSync` or `SpvSync` starts
/// or stops a syncer so JSON-RPC `getpeerinfo`/`walletinfo`/passthrough sees
/// the active gRPC-managed syncer.
pub trait ActiveSyncHook: Send + Sync {
    /// Called when a gRPC `RpcSync` syncer becomes active (`Some`) or exits (`None`).
    fn set_rpc_syncer(&self, syncer: Option<Weak<RpcSyncer>>);

    /// Called when a gRPC `SpvSync` syncer becomes active (`Some`) or exits (`None`).
    fn set_spv_syncer(&self, syncer: Option<Weak<SpvSyncer>>);
}

struct SyncSlotState {
    in_progress: bool,
    cancel: Option<Cancel>,
}

/// Shared runtime state held by all 11 gRPC service implementations.
pub struct GrpcServiceContext {
    /// Active Decred network parameters.
    pub params: Params,
    /// Default `dcrd` JSON-RPC port for `RpcSync` (`9109` / `19109` / `19556`).
    pub json_rpc_client_port: String,
    /// Shared wallet loader (OQ3 (a): single source of truth for wallet lifecycle).
    pub loader: Arc<Loader>,
    /// Daemon-level cancellation context (cancelled on server shutdown).
    pub parent_ctx: Ctx,
    /// Optional daemon dialer (`--proxy` / `--torisolation`, OQ4 (a)).
    pub dial_fn: Option<DialFn>,
    /// Whether `dial_fn` routes through a proxy (`LocalPeer` DNS-leak protection).
    pub proxy_enabled: bool,
    /// Whether `--nodcrdproxy` disables proxying for `RpcSync` connections to `dcrd`.
    pub no_dcrd_proxy: bool,
    /// Whether `--spvdisablerelaytx` is configured (OQ4 (a)).
    pub spv_disable_relay_tx: bool,
    /// Optional daemon hook tracking active gRPC-launched syncers.
    pub active_sync_hook: Option<Arc<dyn ActiveSyncHook>>,
    /// Optional `SYNC` logger for `RpcSync`.
    pub rpc_sync_logger: Option<Arc<dyn SyncLogger>>,
    /// Optional `PEER` logger for `SpvSync`.
    pub peer_log: Option<SubsystemLogger>,
    /// Optional `SYNC` logger for `SpvSync`.
    pub spv_sync_log: Option<SubsystemLogger>,
    /// Optional `AMGR` logger for `SpvSync`.
    pub amgr_log: Option<SubsystemLogger>,
    /// Optional `TKBY` logger for `RunTicketBuyer` / `RunAccountMixer`.
    pub tkby_log: Option<SubsystemLogger>,
    /// Exclusive sync slot state and cancellation handle for active
    /// `RpcSync`/`SpvSync` streams (Phase 12 OQ4 (a) + RV-011).
    sync_state: Mutex<SyncSlotState>,
    sync_cv: Condvar,
    /// Weak reference to the active `dcrd` JSON-RPC syncer (for `GetPeerInfo`,
    /// `StakeInfo`, `GetTicket`, `GetTickets`).
    active_rpc_syncer: Mutex<Option<Weak<RpcSyncer>>>,
    /// Weak reference to the active SPV syncer (for `GetPeerInfo`).
    active_spv_syncer: Mutex<Option<Weak<SpvSyncer>>>,
}

impl GrpcServiceContext {
    /// Builds a new [`GrpcServiceContext`] with default optional hooks.
    #[must_use]
    pub fn new(
        params: Params,
        json_rpc_client_port: String,
        loader: Arc<Loader>,
        parent_ctx: Ctx,
    ) -> Self {
        Self {
            params,
            json_rpc_client_port,
            loader,
            parent_ctx,
            dial_fn: None,
            proxy_enabled: false,
            no_dcrd_proxy: false,
            spv_disable_relay_tx: false,
            active_sync_hook: None,
            rpc_sync_logger: None,
            peer_log: None,
            spv_sync_log: None,
            amgr_log: None,
            tkby_log: None,
            sync_state: Mutex::new(SyncSlotState {
                in_progress: false,
                cancel: None,
            }),
            sync_cv: Condvar::new(),
            active_rpc_syncer: Mutex::new(None),
            active_spv_syncer: Mutex::new(None),
        }
    }

    /// Records the active `dcrd` JSON-RPC syncer (or clears it with `None`).
    pub fn set_rpc_syncer(&self, syncer: Option<Weak<RpcSyncer>>) {
        *self
            .active_rpc_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = syncer;
    }

    /// Records the active SPV syncer (or clears it with `None`).
    pub fn set_spv_syncer(&self, syncer: Option<Weak<SpvSyncer>>) {
        *self
            .active_spv_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = syncer;
    }

    /// Upgrades the active `dcrd` JSON-RPC syncer, if one is running.
    #[must_use]
    pub fn active_rpc_syncer(&self) -> Option<Arc<RpcSyncer>> {
        self.active_rpc_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Upgrades the active SPV syncer, if one is running.
    #[must_use]
    pub fn active_spv_syncer(&self) -> Option<Arc<SpvSyncer>> {
        self.active_spv_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Returns the currently loaded wallet, or `FailedPrecondition: service <service> is not ready`
    /// if no wallet is loaded (OQ3 (a)).
    ///
    /// # Errors
    ///
    /// Returns `FailedPrecondition` if the wallet was unloaded concurrently.
    pub fn require_wallet(&self, service: &'static str) -> Result<Arc<Wallet>, Status> {
        self.loader
            .loaded_wallet()
            .ok_or_else(|| service_not_ready(service))
    }

    /// Attempts to claim the exclusive gRPC sync slot (`RpcSync` / `SpvSync`,
    /// OQ4 (a) / Spec 20 D10).
    ///
    /// # Errors
    ///
    /// Returns `FailedPrecondition: wallet is loaded and already synchronizing`
    /// if a sync is already active.
    pub fn try_acquire_sync(self: &Arc<Self>) -> Result<SyncGuard, Status> {
        let mut st = self
            .sync_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.in_progress {
            return Err(Status::failed_precondition(
                "wallet is loaded and already synchronizing",
            ));
        }
        st.in_progress = true;
        st.cancel = None;
        Ok(SyncGuard {
            ctx: Arc::clone(self),
        })
    }

    /// Cancels any active `RpcSync`/`SpvSync` stream and waits up to `timeout`
    /// for its [`SyncGuard`] to release (RV-011, used by `CloseWallet`).
    pub fn cancel_and_wait_active_sync(&self, timeout: Duration) {
        let deadline = Instant::now().checked_add(timeout);
        let mut st = self
            .sync_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(cancel) = st.cancel.take() {
            cancel.cancel();
        }
        while st.in_progress {
            let Some(rem) = deadline.and_then(|d| d.checked_duration_since(Instant::now())) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (guard, wait_res) = self
                .sync_cv
                .wait_timeout(st, rem)
                .unwrap_or_else(PoisonError::into_inner);
            st = guard;
            if wait_res.timed_out() {
                break;
            }
        }
    }
}

/// RAII guard releasing the exclusive gRPC sync slot on drop.
pub struct SyncGuard {
    ctx: Arc<GrpcServiceContext>,
}

impl SyncGuard {
    /// Registers a child [`Cancel`] handle for the active sync stream so
    /// `CloseWallet` can cancel and drain it before unloading the wallet.
    pub fn register_cancel(&self, cancel: Cancel) {
        let mut st = self
            .ctx
            .sync_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.in_progress {
            st.cancel = Some(cancel);
        }
    }
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        let mut st = self
            .ctx
            .sync_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.in_progress = false;
        st.cancel = None;
        self.ctx.sync_cv.notify_all();
    }
}

/// Implements Go's temporary unlock pattern (`P-UNLOCK`, spec 19 §5.4.1):
/// unlocks `wallet` with a capacity-1 channel timeout if `passphrase` is
/// non-empty, triggers the lock channel on [`Self::fire_now`] or drop, and
/// wipes the passphrase buffer immediately upon return from [`Self::acquire`].
pub struct TempUnlockGuard {
    lock_ch: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl TempUnlockGuard {
    /// Performs `P-UNLOCK` if `passphrase` is non-empty, or returns a no-op
    /// guard if `passphrase` is empty.
    ///
    /// # Errors
    ///
    /// Returns `translate_error(err)` if `wallet.unlock` fails.
    pub fn acquire(wallet: &Wallet, passphrase: Vec<u8>) -> Result<Self, Status> {
        let secret = Zeroizing::new(passphrase);
        if secret.is_empty() {
            return Ok(Self {
                lock_ch: Mutex::new(None),
            });
        }
        let (tx, rx) = bounded::<()>(1);
        let (done_tx, done_rx) = bounded::<()>(1);
        let timeout = Timeout::from_fn_with_completion(
            move || {
                let _ = rx.recv();
            },
            move || {
                let _ = done_tx.try_send(());
            },
        );
        wallet
            .unlock(secret.as_slice(), Some(timeout))
            .map_err(|err| translate_error(&err))?;
        Ok(Self {
            lock_ch: Mutex::new(Some((tx, done_rx))),
        })
    }

    /// Triggers the lock channel once and waits for the timeout task to finish
    /// locking the wallet before returning (idempotent — subsequent calls or
    /// `Drop` are no-ops).
    pub fn fire_now(&self) {
        if let Some((tx, done_rx)) = self
            .lock_ch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.try_send(());
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Offloads [`Self::fire_now`] onto tokio's blocking pool so async callers
    /// never park a tokio worker thread while waiting for the wallet relock.
    pub async fn release_async(self) {
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }
}

impl Drop for TempUnlockGuard {
    fn drop(&mut self) {
        self.fire_now();
    }
}

/// Go's `isLoopback` (`internal/rpc/rpcserver/server.go:2818-2830`, spec 20
/// §5.5.7 & Q25): splits host/port if possible, checks exact lowercase
/// `"localhost"`, else parses an IP literal and tests `is_loopback()`.
#[must_use]
pub fn is_loopback(addr: &str) -> bool {
    let host = match split_host_port(addr) {
        Ok((h, _)) => h,
        Err(_) => addr,
    };
    if host == "localhost" {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Go's `cfgutil.NormalizeAddress` (`internal/cfgutil/normalization.go:12-27`,
/// spec 20 §5.5.8 step 8).
///
/// # Errors
///
/// Returns the original `split_host_port` error when neither `addr` nor
/// `join_host_port(addr, default_port)` splits cleanly.
pub fn normalize_spv_address(addr: &str, default_port: &str) -> Result<String, String> {
    match split_host_port(addr) {
        Ok((host, port)) => Ok(join_host_port(host, port)),
        Err(orig_err) => {
            let joined = join_host_port(addr, default_port);
            if split_host_port(&joined).is_ok() {
                Ok(joined)
            } else {
                Err(orig_err)
            }
        }
    }
}
