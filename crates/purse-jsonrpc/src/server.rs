// SPDX-License-Identifier: ISC
//! JSON-RPC 1.0/2.0 HTTP POST and WebSocket server (`internal/rpc/jsonrpc/server.go`
//! and core dispatch/handlers from `methods.go`).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, bounded};
use dcroxide_chaincfg::Params;
use dcroxide_dcrjson::{
    CmdInstance, GoValue, RPCError, Registry, RpcId, codes, err_rpc_invalid_request, gojson,
    parse_params,
};
use dcroxide_gotls::GoServerConfigs;
use dcroxide_rpctypes::chainsvrresults::version_result;
use purse_ctx::Ctx;
use purse_rpctypes::{method, wallet_registry_with_extensions};
use purse_store::{BackupInfo, check_backup_name};
use purse_wallet::{Timeout, Wallet};

use crate::auth::{AuthCheck, AuthConfig, BasicAuthenticator, TlsConfig};
use crate::errors::{
    PassthroughError, convert_any_error, err_rpc_client_not_connected, err_unimplemented,
    err_unloaded_wallet, rpc_error,
};
use crate::handlers_mutate_wallet::{
    handle_abandon_transaction, handle_account_sync_address_index, handle_add_transaction,
    handle_create_new_account, handle_discover_usage, handle_dump_priv_key, handle_get_new_address,
    handle_get_raw_change_address, handle_import_cfilters_v2, handle_import_priv_key,
    handle_import_pub_key, handle_import_script, handle_import_xpub, handle_lock_account,
    handle_lock_unspent, handle_rename_account, handle_rescan_wallet,
    handle_set_account_passphrase, handle_set_disapprove_percent, handle_set_treasury_policy,
    handle_set_tspend_policy, handle_set_tx_fee, handle_set_vote_choice, handle_unlock_account,
    handle_wallet_passphrase_change, handle_wallet_pub_passphrase_change,
};
use crate::handlers_read_chain_stake::{
    handle_disapprove_percent, handle_get_best_block, handle_get_best_block_hash, handle_get_block,
    handle_get_block_count, handle_get_block_hash, handle_get_block_header, handle_get_cfilter_v2,
    handle_get_info, handle_get_peer_info, handle_get_stake_info, handle_get_tickets,
    handle_get_tx_out, handle_get_vote_choices, handle_get_wallet_fee, handle_sync_status,
    handle_ticket_info, handle_treasury_policy, handle_tspend_policy,
    handle_validate_pre_dcp0005_cf, handle_wallet_info,
};
use crate::handlers_read_wallet::{
    handle_account_address_index, handle_account_unlocked, handle_audit_reuse, handle_get_account,
    handle_get_account_address, handle_get_addresses_by_account, handle_get_balance,
    handle_get_coinjoins_by_acct, handle_get_master_pubkey, handle_get_multisig_out_info,
    handle_get_received_by_account, handle_get_received_by_address, handle_get_transaction,
    handle_get_unconfirmed_balance, handle_list_accounts, handle_list_address_transactions,
    handle_list_all_transactions, handle_list_lock_unspent, handle_list_received_by_account,
    handle_list_received_by_address, handle_list_since_block, handle_list_transactions,
    handle_list_unspent, handle_validate_address, handle_verify_message,
};
use crate::handlers_tx_sign_send::{
    handle_add_multisig_address, handle_consolidate, handle_create_multisig,
    handle_create_raw_transaction, handle_create_signature, handle_fund_raw_transaction,
    handle_mix_account, handle_mix_output, handle_process_unmanaged_ticket, handle_purchase_ticket,
    handle_redeem_multisig_out, handle_redeem_multisig_outs, handle_send_from,
    handle_send_from_treasury, handle_send_many, handle_send_raw_transaction,
    handle_send_to_address, handle_send_to_multisig, handle_send_to_treasury, handle_sign_message,
    handle_sign_raw_transaction, handle_sign_raw_transactions, handle_spend_outputs,
    handle_sweep_account,
};
use crate::help::HelpCache;
use crate::json_wire::{
    RawRequest, encode_json_string, is_valid_rpc_id, marshal_bare_response, marshal_rpc_response,
    parse_raw_request,
};
use crate::transport::{
    BodyReadError, MAX_REQUEST_SIZE, SocketCloser, TransportReader, TransportWriter,
    WS_WRITE_DEADLINE, WsIncoming, accept_transport, read_http_body, read_http_head,
    write_http_error, write_http_json_ok, ws_read_next, ws_upgrade_handshake, ws_write_close,
    ws_write_pong, ws_write_text,
};

/// JSON-RPC API semantic version matching dcrwallet `methods.go:55-60`.
pub const JSONRPC_SEMVER_STRING: &str = "11.0.0";
/// JSON-RPC API major version.
pub const JSONRPC_SEMVER_MAJOR: u32 = 11;
/// JSON-RPC API minor version.
pub const JSONRPC_SEMVER_MINOR: u32 = 0;
/// JSON-RPC API patch version.
pub const JSONRPC_SEMVER_PATCH: u32 = 0;

/// Subsystem logger interface mirroring Go `jsonrpc.Loggers` (`config.go:34-42`).
pub trait Loggers: Send + Sync {
    /// Return all application logging subsystem names.
    fn subsystems(&self) -> Vec<String>;
    /// Apply a debug level specification (e.g. `"info"` or `"WLLT=debug"`).
    fn set_levels(&self, level_spec: &str) -> Result<(), String>;
}

/// Raw JSON-RPC passthrough client for forwarding unknown methods, `help`, and
/// `version` to a connected `dcrd` / `dcroxide` consensus node.
pub trait PassthroughCaller: Send + Sync {
    /// Call `method` on `dcrd` with raw JSON parameter values and return the
    /// raw JSON `result` payload.
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        raw_params: &[String],
    ) -> Result<String, PassthroughError>;
}

/// Backend kind reported by [`WalletSource::backend_kind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendKind {
    /// No network backend attached.
    None,
    /// Connected to a `dcrd` / `dcroxide` RPC node (supports passthrough).
    DcrdRpc,
    /// SPV peer-to-peer backend (no `dcrd` passthrough).
    Spv,
    /// Offline or other non-RPC backend.
    Other,
}

/// Peer summary returned by SPV backends for `getpeerinfo` and `walletinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpvPeerInfo {
    /// Peer numeric identifier.
    pub id: i32,
    /// Remote peer address (`host:port`).
    pub addr: String,
    /// Local socket address (`host:port`).
    pub addr_local: String,
    /// Advertised service flags bitmask.
    pub services: u64,
    /// Negotiated protocol version.
    pub version: u32,
    /// Remote peer user agent string.
    pub sub_ver: String,
    /// Peer's advertised starting block height.
    pub starting_height: i64,
    /// Peer's current ban score.
    pub ban_score: i32,
}

/// Loader/environment abstraction supplied to [`Server`], decoupling the
/// JSON-RPC server from Phase 8's daemon loader while supporting dynamic
/// wallet load/unload and backend attachment.
pub trait WalletSource: Send + Sync {
    /// Return the currently loaded wallet, if any.
    fn loaded_wallet(&self) -> Option<Arc<Wallet>>;

    /// Return the current network backend kind.
    fn backend_kind(&self) -> BackendKind {
        if self.passthrough_caller().is_some() {
            BackendKind::DcrdRpc
        } else {
            BackendKind::None
        }
    }

    /// Return the `dcrd` RPC passthrough caller when running in RPC sync mode.
    fn passthrough_caller(&self) -> Option<Arc<dyn PassthroughCaller>> {
        None
    }

    /// Return connected SPV peers when running in SPV mode (for `getpeerinfo`
    /// and `walletinfo`).
    fn spv_peers(&self) -> Vec<SpvPeerInfo> {
        Vec::new()
    }

    /// Directory where ADR-0018 `backupwallet` writes snapshots
    /// (`<appdata>/<net>/backups/`).
    fn backup_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Current Unix timestamp (nanoseconds) for ADR-0018 backup metadata records
    /// (override in tests for deterministic backup timestamps).
    fn now_unix_nanos(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0)
    }
}

/// Static [`WalletSource`] helper for tests and single-wallet embeddings.
pub struct StaticWalletSource {
    wallet: Mutex<Option<Arc<Wallet>>>,
    passthrough: Mutex<Option<Arc<dyn PassthroughCaller>>>,
    backend_kind: Mutex<BackendKind>,
    spv_peers: Mutex<Vec<SpvPeerInfo>>,
    backup_dir: Option<PathBuf>,
    fixed_time: Option<i64>,
}

impl StaticWalletSource {
    /// Create a source holding an optional loaded wallet.
    pub fn new(wallet: Option<Arc<Wallet>>) -> Self {
        Self {
            wallet: Mutex::new(wallet),
            passthrough: Mutex::new(None),
            backend_kind: Mutex::new(BackendKind::None),
            spv_peers: Mutex::new(Vec::new()),
            backup_dir: None,
            fixed_time: None,
        }
    }

    /// Configure SPV peers (and mark backend as [`BackendKind::Spv`]).
    pub fn with_spv_peers(self, peers: Vec<SpvPeerInfo>) -> Self {
        *self
            .spv_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = peers;
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BackendKind::Spv;
        self
    }

    /// Attach a `dcrd` passthrough caller (and mark backend as [`BackendKind::DcrdRpc`]).
    pub fn with_passthrough(self, caller: Arc<dyn PassthroughCaller>) -> Self {
        *self
            .passthrough
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(caller);
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BackendKind::DcrdRpc;
        self
    }

    /// Override the backend kind (e.g. [`BackendKind::Spv`] or [`BackendKind::Other`]).
    pub fn with_backend_kind(self, kind: BackendKind) -> Self {
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = kind;
        self
    }

    /// Configure the directory for ADR-0018 `backupwallet` snapshots.
    pub fn with_backup_dir(mut self, dir: PathBuf) -> Self {
        self.backup_dir = Some(dir);
        self
    }

    /// Fix the timestamp (Unix nanoseconds) written into ADR-0018 backup records (tests).
    pub fn with_fixed_time_nanos(mut self, unix_nanos: i64) -> Self {
        self.fixed_time = Some(unix_nanos);
        self
    }

    /// Replace the loaded wallet at runtime.
    pub fn set_wallet(&self, wallet: Option<Arc<Wallet>>) {
        *self.wallet.lock().unwrap_or_else(PoisonError::into_inner) = wallet;
    }
}

impl WalletSource for StaticWalletSource {
    fn loaded_wallet(&self) -> Option<Arc<Wallet>> {
        self.wallet
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn backend_kind(&self) -> BackendKind {
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn passthrough_caller(&self) -> Option<Arc<dyn PassthroughCaller>> {
        self.passthrough
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn spv_peers(&self) -> Vec<SpvPeerInfo> {
        self.spv_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn backup_dir(&self) -> Option<PathBuf> {
        self.backup_dir.clone()
    }

    fn now_unix_nanos(&self) -> i64 {
        self.fixed_time.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0)
        })
    }
}

/// Version identity reported by JSON-RPC `version` (ADR-0005 + Phase 7 OQ5 (a)).
#[derive(Clone, Debug)]
pub struct VersionInfo {
    /// `dcr-purse` major version (e.g. `0`).
    pub major: u32,
    /// `dcr-purse` minor version (e.g. `1`).
    pub minor: u32,
    /// `dcr-purse` patch version (e.g. `0`).
    pub patch: u32,
    /// `dcr-purse` pre-release label (empty on release).
    pub prerelease: String,
    /// Optional git revision / build metadata for the `dcr-purse` key.
    pub build_metadata: String,
}

impl Default for VersionInfo {
    fn default() -> Self {
        Self {
            major: 0,
            minor: 1,
            patch: 0,
            prerelease: String::new(),
            build_metadata: String::new(),
        }
    }
}

impl VersionInfo {
    /// Full semantic version string for `dcr-purse` (e.g. `"0.1.0"` or
    /// `"0.1.0+<rev>"`).
    pub fn purse_version_string(&self) -> String {
        let mut s = format!("{}.{}.{}", self.major, self.minor, self.patch);
        if !self.prerelease.is_empty() {
            s.push('-');
            s.push_str(&self.prerelease);
        }
        if !self.build_metadata.is_empty() {
            s.push('+');
            s.push_str(&self.build_metadata);
        }
        s
    }

    /// Build metadata string placed under the `"dcrwallet"` key per ADR-0005
    /// (e.g. `"dcr-purse.0.1.0"`).
    pub fn dcrwallet_build_metadata(&self) -> String {
        format!("dcr-purse.{}.{}.{}", self.major, self.minor, self.patch)
    }

    /// `versionstring` placed under the `"dcrwallet"` key per ADR-0005
    /// (e.g. `"2.2.0-pre+dcr-purse.0.1.0"`).
    pub fn dcrwallet_version_string(&self) -> String {
        format!("2.2.0-pre+{}", self.dcrwallet_build_metadata())
    }
}

/// Configuration for [`Server`] mirroring Go's `jsonrpc.Options` (`config.go`).
pub struct ServerConfig {
    /// Authentication mode (`Basic`, `ClientCert`, or `None`).
    pub auth: AuthConfig,
    /// Optional TLS configuration (required when `auth` is [`AuthConfig::ClientCert`]).
    pub tls: Option<TlsConfig>,
    /// Maximum concurrent HTTP POST clients (`<= 0` rejects all with HTTP 429,
    /// matching Go Q36 / Phase 7 OQ4 (a)).
    pub max_post_clients: i64,
    /// Maximum concurrent WebSocket clients (`<= 0` rejects all with HTTP 429).
    pub max_websocket_clients: i64,
    /// Active Decred network parameters.
    pub active_net: Params,
    /// Version identity for JSON-RPC `version` and ADR-0018 backups.
    pub version: VersionInfo,
    /// Optional mixing configuration.
    pub mixing_enabled: bool,
    /// Mixing account name.
    pub mix_account: String,
    /// Mixing branch.
    pub mix_branch: u32,
    /// Unmixed change account name.
    pub mix_change_account: String,
    /// Ticket split account name.
    pub ticket_split_account: String,
    /// Configured VSP host string (reported by `walletinfo`).
    pub vsp_host: String,
    /// Configured VSP public key.
    pub vsp_pubkey: String,
    /// Optional subsystem logger controller for `debuglevel`.
    pub loggers: Option<Arc<dyn Loggers>>,
}

impl ServerConfig {
    /// Sensible defaults for a network with no TLS and no auth (suitable for
    /// tests; callers set `auth` and `tls` as needed).
    pub fn new(active_net: Params) -> Self {
        Self {
            auth: AuthConfig::None,
            tls: None,
            max_post_clients: 10,
            max_websocket_clients: 25,
            active_net,
            version: VersionInfo::default(),
            mixing_enabled: false,
            mix_account: String::new(),
            mix_branch: 0,
            mix_change_account: String::new(),
            ticket_split_account: String::new(),
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            loggers: None,
        }
    }
}

/// Wait-group primitive tracking active server threads for graceful `stop()`.
pub(crate) struct WaitGroup {
    count: Mutex<usize>,
    cvar: Condvar,
}

impl WaitGroup {
    fn new() -> Self {
        Self {
            count: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    pub(crate) fn add(&self, n: usize) {
        let mut c = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *c += n;
    }

    pub(crate) fn done(&self) {
        let mut c = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *c = c.saturating_sub(1);
        if *c == 0 {
            self.cvar.notify_all();
        }
    }

    fn wait(&self) {
        let mut c = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        while *c > 0 {
            c = self.cvar.wait(c).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct ActiveGuard<'a>(&'a AtomicI64);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) struct WgGuard(pub(crate) Arc<WaitGroup>);

impl Drop for WgGuard {
    fn drop(&mut self) {
        self.0.done();
    }
}

type PoolJob = Box<dyn FnOnce() + Send + 'static>;

/// Lazy, lock-free-on-hot-path rendezvous worker pool for short-lived HTTP
/// connections and WebSocket RPC jobs.
///
/// Fast path (`try_send` to an idle worker) avoids `pthread_create` / stack
/// `mmap` overhead (~30 µs per request) without taking any mutex. When all
/// workers are busy (e.g. long-running `rescanwallet` or persistent `/ws`
/// connections), the pool grows lazily up to `max_workers` and overflows to
/// one-shot OS threads beyond that, so blocking RPCs never starve fast ones.
struct WorkerPool {
    tx: Sender<Option<PoolJob>>,
    rx: Receiver<Option<PoolJob>>,
    max_workers: usize,
    live: AtomicUsize,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl WorkerPool {
    fn new(max_workers: usize) -> Self {
        let (tx, rx) = bounded(0);
        Self {
            tx,
            rx,
            max_workers: max_workers.max(4),
            live: AtomicUsize::new(0),
            handles: Mutex::new(Vec::new()),
        }
    }

    /// Execute `job` on a pooled worker, growing the pool lazily or spawning
    /// an overflow thread if all workers are busy. Returns `Err(job)` only if
    /// the OS refuses thread creation (ADR-0008 item 3).
    fn execute(&self, job: PoolJob) -> Result<(), PoolJob> {
        let job = match self.tx.try_send(Some(job)) {
            Ok(()) => return Ok(()),
            Err(crossbeam_channel::TrySendError::Full(Some(j)))
            | Err(crossbeam_channel::TrySendError::Disconnected(Some(j))) => j,
            Err(_) => return Ok(()),
        };

        // Cold path: no idle worker was waiting. Grow persistent pool up to max_workers.
        if self.live.load(Ordering::Relaxed) < self.max_workers {
            let mut handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
            if handles.len() < self.max_workers {
                let rx = self.rx.clone();
                let slot = Arc::new(Mutex::new(Some(job)));
                let slot_run = Arc::clone(&slot);
                match thread::Builder::new()
                    .name("jsonrpc-worker".to_string())
                    .spawn(move || {
                        if let Some(first) = slot_run
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()
                        {
                            first();
                        }
                        while let Ok(Some(next)) = rx.recv() {
                            next();
                        }
                    }) {
                    Ok(h) => {
                        handles.push(h);
                        self.live.store(handles.len(), Ordering::Relaxed);
                        return Ok(());
                    }
                    Err(_) => {
                        return match slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
                            Some(j) => Err(j),
                            None => Ok(()),
                        };
                    }
                }
            }
        }

        // All persistent workers are busy (e.g. long-running RPCs or /ws);
        // spawn an overflow one-shot thread so fast RPCs are never starved.
        let slot = Arc::new(Mutex::new(Some(job)));
        let slot_run = Arc::clone(&slot);
        match thread::Builder::new()
            .name("jsonrpc-overflow".to_string())
            .spawn(move || {
                if let Some(f) = slot_run
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
                {
                    f();
                }
            }) {
            Ok(_) => Ok(()),
            Err(_) => match slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
                Some(f) => Err(f),
                None => Ok(()),
            },
        }
    }

    fn shutdown(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
            guard.drain(..).collect()
        };
        for _ in 0..handles.len() {
            let _ = self.tx.send(None);
        }
        for h in handles {
            let _ = h.join();
        }
    }
}

/// Shared state accessed by accept loops, POST handlers, and WebSocket sessions.
pub(crate) struct ServerInner {
    pub(crate) registry: Registry,
    pub(crate) help_cache: HelpCache,
    pub(crate) auth: BasicAuthenticator,
    pub(crate) tls: Option<Arc<GoServerConfigs>>,
    pub(crate) max_post_clients: i64,
    pub(crate) max_ws_clients: i64,
    pub(crate) max_total_conns: usize,
    pub(crate) active_conns: AtomicUsize,
    pub(crate) active_post: AtomicI64,
    pub(crate) active_ws: AtomicI64,
    pub(crate) wallet_source: Arc<dyn WalletSource>,
    pub(crate) active_net: Params,
    pub(crate) version: VersionInfo,
    pub(crate) mixing_enabled: bool,
    pub(crate) mix_account: String,
    pub(crate) mix_branch: u32,
    pub(crate) mix_change_account: String,
    pub(crate) ticket_split_account: String,
    pub(crate) vsp_host: String,
    #[allow(dead_code)]
    pub(crate) vsp_pubkey: String,
    pub(crate) loggers: Option<Arc<dyn Loggers>>,
    pub(crate) base_ctx: Ctx,
    pub(crate) quit: AtomicBool,
    pub(crate) shutdown_tx: Sender<()>,
    pub(crate) wg: Arc<WaitGroup>,
    pub(crate) active_closers: Mutex<Vec<(usize, SocketCloser)>>,
    pub(crate) next_conn_id: AtomicUsize,
    workers: WorkerPool,
}

impl ServerInner {
    fn register_closer(&self, closer: SocketCloser) -> usize {
        let id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .active_closers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push((id, closer));
        id
    }

    fn unregister_closer(&self, id: usize) {
        let mut guard = self
            .active_closers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.retain(|(cid, _)| *cid != id);
    }

    fn wake_all_readers(&self) {
        let closers: Vec<SocketCloser> = {
            let mut guard = self
                .active_closers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.drain(..).map(|(_, c)| c).collect()
        };
        for c in closers {
            c.wake_reader();
        }
    }

    pub(crate) fn request_process_shutdown(&self) {
        let _ = self.shutdown_tx.try_send(());
    }
}

/// Running JSON-RPC 1.0/2.0 server serving HTTP POST (`/`) and WebSocket
/// (`/ws`) connections on OS threads (ADR-0008).
pub struct Server {
    inner: Arc<ServerInner>,
    addrs: Vec<SocketAddr>,
    accept_handles: Mutex<Vec<JoinHandle<()>>>,
    shutdown_rx: Receiver<()>,
}

impl Server {
    /// Start a new JSON-RPC server over the provided bound TCP listeners.
    ///
    /// Returns an error if configuration is invalid (notably if
    /// [`AuthConfig::ClientCert`] is combined with `tls: None`, per Phase 7
    /// OQ4 (a) / ADR-0012 Rule 6/7).
    pub fn start(
        base_ctx: Ctx,
        cfg: ServerConfig,
        wallet_source: Arc<dyn WalletSource>,
        listeners: Vec<TcpListener>,
    ) -> Result<Self, String> {
        let auth = BasicAuthenticator::new(&cfg.auth, cfg.tls.is_some())?;
        let tls = cfg.tls.map(|t| t.configs);
        let (shutdown_tx, shutdown_rx) = bounded(1);

        let mut addrs = Vec::with_capacity(listeners.len());
        for lis in &listeners {
            let addr = lis
                .local_addr()
                .map_err(|e| format!("listener local_addr: {e}"))?;
            addrs.push(addr);
        }

        let max_total_conns = usize::try_from(cfg.max_post_clients.max(0))
            .unwrap_or(0)
            .saturating_add(usize::try_from(cfg.max_websocket_clients.max(0)).unwrap_or(0))
            .saturating_add(64);
        let inner = Arc::new(ServerInner {
            registry: wallet_registry_with_extensions(),
            help_cache: HelpCache::new(),
            auth,
            tls,
            max_post_clients: cfg.max_post_clients,
            max_ws_clients: cfg.max_websocket_clients,
            max_total_conns,
            active_conns: AtomicUsize::new(0),
            active_post: AtomicI64::new(0),
            active_ws: AtomicI64::new(0),
            wallet_source,
            active_net: cfg.active_net,
            version: cfg.version,
            mixing_enabled: cfg.mixing_enabled,
            mix_account: cfg.mix_account,
            mix_branch: cfg.mix_branch,
            mix_change_account: cfg.mix_change_account,
            ticket_split_account: cfg.ticket_split_account,
            vsp_host: cfg.vsp_host,
            vsp_pubkey: cfg.vsp_pubkey,
            loggers: cfg.loggers,
            base_ctx,
            quit: AtomicBool::new(false),
            shutdown_tx,
            wg: Arc::new(WaitGroup::new()),
            active_closers: Mutex::new(Vec::new()),
            next_conn_id: AtomicUsize::new(1),
            workers: WorkerPool::new(
                thread::available_parallelism()
                    .map(usize::from)
                    .unwrap_or(8)
                    .clamp(8, 32),
            ),
        });

        let mut handles = Vec::with_capacity(listeners.len());
        for lis in listeners {
            let srv = Arc::clone(&inner);
            let h = thread::Builder::new()
                .name("jsonrpc-accept".to_string())
                .spawn(move || accept_loop(srv, lis))
                .map_err(|e| format!("spawn jsonrpc accept thread: {e}"))?;
            handles.push(h);
        }

        Ok(Self {
            inner,
            addrs,
            accept_handles: Mutex::new(handles),
            shutdown_rx,
        })
    }

    /// Return the local socket addresses of all bound listeners.
    pub fn listen_addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }

    /// Channel signaled when an authorized client invokes the `stop` RPC
    /// (`Server.RequestProcessShutdown` in Go `server.go:623-625`).
    pub fn request_process_shutdown(&self) -> &Receiver<()> {
        &self.shutdown_rx
    }

    /// Dispatch a single parsed [`RawRequest`] directly (in-process helper for
    /// unit tests and golden-capture tooling).
    pub fn dispatch_request(&self, ctx: &Ctx, req: &RawRequest) -> Result<String, RPCError> {
        dispatch_method(&self.inner, ctx, req)
    }

    /// Gracefully stop all listeners, close active connections cleanly (with
    /// RFC 6455 close frames on WebSockets per OQ3 (a)), and wait for every
    /// server thread to exit.
    pub fn stop(&self) {
        if self.inner.quit.swap(true, Ordering::SeqCst) {
            return;
        }
        // Wake blocking accept_loop threads on all platforms by connecting to
        // each listener's local address after setting `quit = true`.
        for &addr in &self.addrs {
            let wake_addr = match addr {
                SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
                    SocketAddr::from(([127, 0, 0, 1], v4.port()))
                }
                SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
                    SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
                }
                other => other,
            };
            let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(200));
        }
        // Join accept threads first so no new connections arrive.
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self
                .accept_handles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.drain(..).collect()
        };
        for h in handles {
            let _ = h.join();
        }
        // Wake all active connection readers (leaving write halves open so
        // WebSocket sessions flush RFC 6455 Close frames per OQ3 (a) Q3) and
        // wait for every handler to finish.
        self.inner.wake_all_readers();
        self.inner.wg.wait();
        self.inner.workers.shutdown();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ConnSlotGuard(Arc<ServerInner>);

impl Drop for ConnSlotGuard {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::AcqRel);
    }
}

fn accept_loop(srv: Arc<ServerInner>, lis: TcpListener) {
    while !srv.quit.load(Ordering::SeqCst) {
        match lis.accept() {
            Ok((stream, _peer)) => {
                if srv.quit.load(Ordering::SeqCst) {
                    drop(stream);
                    break;
                }
                // RV-006: Cap total concurrent accepted connections (including
                // pre-classify TLS/HTTP handshakes) so slowloris floods cannot
                // spawn unbounded overflow threads, while keeping headroom above
                // max_post_clients + max_ws_clients for HTTP 429 parity.
                let prev = srv.active_conns.fetch_add(1, Ordering::AcqRel);
                if prev >= srv.max_total_conns {
                    srv.active_conns.fetch_sub(1, Ordering::AcqRel);
                    drop(stream);
                    continue;
                }
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                srv.wg.add(1);
                let srv_conn = Arc::clone(&srv);
                let res = srv.workers.execute(Box::new(move || {
                    let _conn_guard = ConnSlotGuard(Arc::clone(&srv_conn));
                    let _guard = WgGuard(Arc::clone(&srv_conn.wg));
                    handle_connection(srv_conn, stream);
                }));
                if res.is_err() {
                    // ADR-0008 item 3/4: OS refused thread -> drop connection.
                    srv.active_conns.fetch_sub(1, Ordering::AcqRel);
                    srv.wg.done();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if srv.quit.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn handle_connection(srv: Arc<ServerInner>, tcp: TcpStream) {
    let Ok((mut reader, mut writer, closer)) = accept_transport(tcp, srv.tls.as_ref()) else {
        return;
    };
    let conn_id = srv.register_closer(closer.clone());

    let head = match read_http_head(&mut reader) {
        Ok(Some(h)) => h,
        Ok(None) | Err(_) => {
            srv.unregister_closer(conn_id);
            closer.close();
            return;
        }
    };

    if head.path == "/ws" {
        handle_ws_route(&srv, &head, reader, writer, closer.clone());
    } else {
        handle_post_route(&srv, &head, &mut reader, &mut writer);
        closer.close();
    }

    srv.unregister_closer(conn_id);
}

fn send_auth_fail(writer: &mut TransportWriter) {
    let _ = write_http_error(
        writer,
        401,
        "Unauthorized",
        &[("WWW-Authenticate", r#"Basic realm="dcrwallet RPC""#)],
        "401 Unauthorized",
    );
}

fn handle_post_route(
    srv: &Arc<ServerInner>,
    head: &crate::transport::HttpRequestHead,
    reader: &mut TransportReader,
    writer: &mut TransportWriter,
) {
    let current = srv.active_post.fetch_add(1, Ordering::SeqCst) + 1;
    let _active_guard = ActiveGuard(&srv.active_post);
    if current > srv.max_post_clients {
        let _ = write_http_error(
            writer,
            429,
            "Too Many Requests",
            &[],
            "429 Too Many Requests",
        );
        return;
    }

    if srv.auth.check_header(head.header("authorization")) != AuthCheck::Ok {
        send_auth_fail(writer);
        return;
    }

    // OQ2 (a): 10 s ReadTimeout applies strictly to reading HTTP headers/body;
    // once the body is read we clear the read timeout so long-running POST
    // handlers (rescanwallet, discoverusage, importprivkey, backupwallet) are
    // not cancelled after 10 s.
    let body = match read_http_body(reader, head, MAX_REQUEST_SIZE) {
        Ok(b) => b,
        Err(BodyReadError::TooLarge) => {
            let _ = write_http_error(
                writer,
                413,
                "Request Entity Too Large",
                &[],
                "413 Request Too Large",
            );
            return;
        }
        Err(BodyReadError::Io) => {
            let _ = write_http_error(
                writer,
                500,
                "Internal Server Error",
                &[],
                "Request read failed",
            );
            return;
        }
    };
    let _ = reader.set_read_timeout(None);

    let req = match parse_raw_request(&body) {
        Ok(r) => r,
        Err(err) => {
            let inv = err_rpc_invalid_request();
            let id = if is_valid_rpc_id(&err.id) {
                err.id
            } else {
                RpcId::Null
            };
            match marshal_rpc_response(&err.jsonrpc, &id, None, Some(&inv)) {
                Ok(resp) => {
                    let _ = write_http_json_ok(writer, resp.as_bytes());
                }
                Err(_) => {
                    let _ = write_http_error(
                        writer,
                        500,
                        "Internal Server Error",
                        &[],
                        "500 Internal Server Error",
                    );
                }
            }
            return;
        }
    };

    // OQ3 (a) / Q9: reject invalid JSON-RPC id types (bool/array/object)
    // BEFORE dispatching the handler.
    if !is_valid_rpc_id(&req.id) {
        let inv = err_rpc_invalid_request();
        if let Ok(resp) = marshal_rpc_response(&req.jsonrpc, &RpcId::Null, None, Some(&inv)) {
            let _ = write_http_json_ok(writer, resp.as_bytes());
        }
        return;
    }

    // Special cases matching Go server.go:584-596:
    // - "authenticate" over HTTP POST is dropped (empty 200 OK).
    // - "stop" returns "dcrwallet stopping" (no trailing period) and signals shutdown.
    let mut stop = false;
    let outcome: Result<String, RPCError> = match req.method.as_str() {
        "authenticate" => {
            let _ = write_http_json_ok(writer, b"");
            return;
        }
        "stop" => {
            stop = true;
            Ok(encode_json_string("dcrwallet stopping"))
        }
        _ => dispatch_method(srv, &srv.base_ctx, &req),
    };

    let mresp = match &outcome {
        Ok(res_json) => marshal_rpc_response(&req.jsonrpc, &req.id, Some(res_json), None),
        Err(rpc_err) => marshal_rpc_response(&req.jsonrpc, &req.id, None, Some(rpc_err)),
    };
    match mresp {
        Ok(resp) => {
            let _ = write_http_json_ok(writer, resp.as_bytes());
        }
        Err(_) => {
            let _ = write_http_error(
                writer,
                500,
                "Internal Server Error",
                &[],
                "500 Internal Server Error",
            );
            return;
        }
    }

    if stop {
        srv.request_process_shutdown();
    }
}

fn handle_ws_route(
    srv: &Arc<ServerInner>,
    head: &crate::transport::HttpRequestHead,
    mut reader: TransportReader,
    mut writer: TransportWriter,
    closer: SocketCloser,
) {
    let current = srv.active_ws.fetch_add(1, Ordering::SeqCst) + 1;
    let _active_guard = ActiveGuard(&srv.active_ws);
    if current > srv.max_ws_clients {
        let _ = write_http_error(
            &mut writer,
            429,
            "Too Many Requests",
            &[],
            "429 Too Many Requests",
        );
        closer.close();
        return;
    }

    let authenticated = match srv.auth.check_header(head.header("authorization")) {
        AuthCheck::Ok => true,
        AuthCheck::Missing => false,
        AuthCheck::Invalid => {
            send_auth_fail(&mut writer);
            closer.close();
            return;
        }
    };

    if ws_upgrade_handshake(head, &mut writer).is_err() {
        closer.close();
        return;
    }

    // Only clear the 10 s read timeout once authenticated (ADR-0017 S8 / QK-0448):
    // unauthenticated upgraded WebSocket connections keep a hard deadline until
    // `authenticate` succeeds so idle clients cannot hold active_ws slots forever.
    let auth_deadline = if authenticated {
        let _ = reader.set_read_timeout(None);
        None
    } else {
        let _ = reader.set_read_timeout(Some(crate::transport::RPC_READ_TIMEOUT));
        Instant::now().checked_add(crate::transport::RPC_READ_TIMEOUT)
    };

    let (session_ctx, session_cancel) = srv.base_ctx.with_cancel();
    let session_cancel = Arc::new(Mutex::new(Some(session_cancel)));
    let cancel_session = |slot: &Arc<Mutex<Option<purse_ctx::Cancel>>>| {
        if let Some(c) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            c.cancel();
        }
    };
    let writer = Arc::new(Mutex::new(writer));
    let write_failed = Arc::new(AtomicBool::new(false));
    let session_wg = Arc::new(WaitGroup::new());

    let send_text = |w: &Arc<Mutex<TransportWriter>>,
                     failed: &Arc<AtomicBool>,
                     cancel: &Arc<Mutex<Option<purse_ctx::Cancel>>>,
                     cl: &SocketCloser,
                     bytes: &[u8]|
     -> bool {
        let mut guard = w.lock().unwrap_or_else(PoisonError::into_inner);
        if ws_write_text(&mut guard, bytes, WS_WRITE_DEADLINE).is_err() {
            failed.store(true, Ordering::SeqCst);
            // OQ3 (a) Q28: tear down session immediately on write failure.
            if let Some(c) = cancel.lock().unwrap_or_else(PoisonError::into_inner).take() {
                c.cancel();
            }
            cl.close();
            false
        } else {
            true
        }
    };

    // Reader/responder loop runs directly on the connection thread (zero extra
    // reader/sender threads or channel hops per WebSocket message).
    // RV-008: Keep partial fragment state across control frames (e.g. mid-message Ping).
    let mut is_authed = authenticated;
    let mut assembled: Option<Vec<u8>> = None;
    loop {
        if srv.quit.load(Ordering::SeqCst)
            || write_failed.load(Ordering::SeqCst)
            || closer.closed_flag().load(Ordering::SeqCst)
        {
            break;
        }
        // Enforce remaining pre-auth wall-clock deadline so trickle frames/pings
        // cannot hold a WebSocket slot indefinitely before authenticating.
        if !is_authed && let Some(dl) = auth_deadline {
            let Some(rem) = dl.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let _ = reader.set_read_timeout(Some(rem));
        }
        // RV-007: Enforce a tight 64 KiB frame limit before WebSocket authentication.
        let max_msg_size = if is_authed {
            crate::transport::MAX_WS_MESSAGE_SIZE
        } else {
            crate::transport::MAX_PREAUTH_WS_MESSAGE_SIZE
        };
        match ws_read_next(&mut reader, &mut assembled, max_msg_size) {
            Ok(WsIncoming::Close) | Err(_) => break,
            Ok(WsIncoming::Ping(payload)) => {
                let mut guard = writer.lock().unwrap_or_else(PoisonError::into_inner);
                if ws_write_pong(&mut guard, &payload, WS_WRITE_DEADLINE).is_err() {
                    write_failed.store(true, Ordering::SeqCst);
                    cancel_session(&session_cancel);
                    closer.close();
                    break;
                }
            }
            Ok(WsIncoming::Message(req_bytes)) => {
                let req = match parse_raw_request(&req_bytes) {
                    Ok(r) => r,
                    Err(err) => {
                        if !is_authed {
                            break;
                        }
                        let inv = err_rpc_invalid_request();
                        let id = if is_valid_rpc_id(&err.id) {
                            err.id
                        } else {
                            RpcId::Null
                        };
                        let mresp = marshal_bare_response(&id, None, Some(&inv));
                        if !send_text(
                            &writer,
                            &write_failed,
                            &session_cancel,
                            &closer,
                            mresp.as_bytes(),
                        ) {
                            break;
                        }
                        continue;
                    }
                };

                if req.method == "authenticate" {
                    if is_authed || !check_ws_authenticate(srv, &req) {
                        break;
                    }
                    is_authed = true;
                    let _ = reader.set_read_timeout(None);
                    let id = if is_valid_rpc_id(&req.id) {
                        req.id
                    } else {
                        RpcId::Null
                    };
                    let mresp = marshal_bare_response(&id, None, None);
                    if !send_text(
                        &writer,
                        &write_failed,
                        &session_cancel,
                        &closer,
                        mresp.as_bytes(),
                    ) {
                        break;
                    }
                    continue;
                }

                if !is_authed {
                    break;
                }

                // OQ3 (a) Q9: validate id type BEFORE executing handler.
                if !is_valid_rpc_id(&req.id) {
                    let inv = err_rpc_invalid_request();
                    if let Ok(mresp) =
                        marshal_rpc_response(&req.jsonrpc, &RpcId::Null, None, Some(&inv))
                        && !send_text(
                            &writer,
                            &write_failed,
                            &session_cancel,
                            &closer,
                            mresp.as_bytes(),
                        )
                    {
                        break;
                    }
                    continue;
                }

                if req.method == "stop" {
                    // Go server.go:429-441: bare response with trailing period!
                    let mresp = marshal_bare_response(
                        &req.id,
                        Some(&encode_json_string("dcrwallet stopping.")),
                        None,
                    );
                    let _ = send_text(
                        &writer,
                        &write_failed,
                        &session_cancel,
                        &closer,
                        mresp.as_bytes(),
                    );
                    srv.request_process_shutdown();
                    break;
                }

                // Fast local non-network RPCs with no pipelined next frame
                // buffered run directly on the connection thread to avoid an
                // unnecessary worker-thread context switch; blocking, network,
                // passthrough, and pipelined RPCs always run on `srv.workers`.
                if !reader.has_buffered_bytes() && is_fast_local_ws_method(srv, &req.method) {
                    let outcome = dispatch_method(srv, &session_ctx, &req);
                    let mresp = match &outcome {
                        Ok(res_json) => {
                            marshal_rpc_response(&req.jsonrpc, &req.id, Some(res_json), None)
                        }
                        Err(rpc_err) => {
                            marshal_rpc_response(&req.jsonrpc, &req.id, None, Some(rpc_err))
                        }
                    };
                    if let Ok(resp) = mresp
                        && !send_text(
                            &writer,
                            &write_failed,
                            &session_cancel,
                            &closer,
                            resp.as_bytes(),
                        )
                    {
                        break;
                    }
                    continue;
                }

                // Execute handler on the server worker pool (falling back to
                // inline on this thread if OS refuses threads per ADR-0008 item 3).
                struct WsJob {
                    srv: Arc<ServerInner>,
                    ctx: Ctx,
                    req: RawRequest,
                    writer: Arc<Mutex<TransportWriter>>,
                    write_failed: Arc<AtomicBool>,
                    cancel: Arc<Mutex<Option<purse_ctx::Cancel>>>,
                    closer: SocketCloser,
                    wg: Arc<WaitGroup>,
                }
                let job = Arc::new(WsJob {
                    srv: Arc::clone(srv),
                    ctx: session_ctx.clone(),
                    req,
                    writer: Arc::clone(&writer),
                    write_failed: Arc::clone(&write_failed),
                    cancel: Arc::clone(&session_cancel),
                    closer: closer.clone(),
                    wg: Arc::clone(&session_wg),
                });
                session_wg.add(1);
                let job_spawn = Arc::clone(&job);
                let run = |j: Arc<WsJob>| {
                    let _g = WgGuard(Arc::clone(&j.wg));
                    let outcome = dispatch_method(&j.srv, &j.ctx, &j.req);
                    let mresp = match &outcome {
                        Ok(res_json) => {
                            marshal_rpc_response(&j.req.jsonrpc, &j.req.id, Some(res_json), None)
                        }
                        Err(rpc_err) => {
                            marshal_rpc_response(&j.req.jsonrpc, &j.req.id, None, Some(rpc_err))
                        }
                    };
                    if let Ok(resp) = mresp {
                        let mut guard = j.writer.lock().unwrap_or_else(PoisonError::into_inner);
                        if ws_write_text(&mut guard, resp.as_bytes(), WS_WRITE_DEADLINE).is_err() {
                            j.write_failed.store(true, Ordering::SeqCst);
                            if let Some(c) = j
                                .cancel
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .take()
                            {
                                c.cancel();
                            }
                            j.closer.close();
                        }
                    }
                };
                if let Err(returned) = srv.workers.execute(Box::new(move || run(job_spawn))) {
                    drop(returned);
                    run(job);
                }
            }
        }
    }

    // Cancel any in-flight handlers, wait for them to finish, send RFC 6455
    // normal-closure frame (OQ3 (a) Q3) if the write half is healthy, then close.
    cancel_session(&session_cancel);
    session_wg.wait();
    if !write_failed.load(Ordering::SeqCst) {
        let mut guard = writer.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = ws_write_close(&mut guard, WS_WRITE_DEADLINE);
    }
    closer.close();
}

/// Returns `true` for pure local wallet/query/signing RPCs that perform no
/// external network I/O and no long-running rescans, so non-pipelined
/// WebSocket requests can execute directly on the connection thread without an
/// extra worker-thread wakeup.
fn is_fast_local_ws_method(srv: &ServerInner, method: &str) -> bool {
    match method {
        "walletinfo" => srv.wallet_source.backend_kind() != BackendKind::DcrdRpc,
        "accountaddressindex"
        | "accountunlocked"
        | "auditreuse"
        | "disapprovepercent"
        | "dumpprivkey"
        | "getaccount"
        | "getaccountaddress"
        | "getaddressesbyaccount"
        | "getbalance"
        | "getbestblock"
        | "getbestblockhash"
        | "getblockcount"
        | "getblockhash"
        | "getcoinjoinsbyacct"
        | "getcurrentnet"
        | "getmasterpubkey"
        | "getmultisigoutinfo"
        | "getnewaddress"
        | "getrawchangeaddress"
        | "getreceivedbyaccount"
        | "getreceivedbyaddress"
        | "getstakeinfo"
        | "gettickets"
        | "gettransaction"
        | "getunconfirmedbalance"
        | "getvotechoices"
        | "getwalletfee"
        | "listaccounts"
        | "listalltransactions"
        | "listlockunspent"
        | "listreceivedbyaccount"
        | "listreceivedbyaddress"
        | "listsinceblock"
        | "listtransactions"
        | "listunspent"
        | "signmessage"
        | "syncstatus"
        | "ticketinfo"
        | "treasurypolicy"
        | "tspendpolicy"
        | "validateaddress"
        | "verifymessage"
        | "walletislocked"
        | "walletlock" => true,
        _ => false,
    }
}

fn check_ws_authenticate(srv: &ServerInner, req: &RawRequest) -> bool {
    if !srv.auth.is_basic_enabled() {
        return false;
    }
    let param_refs: Vec<&str> = req.params.iter().map(String::as_str).collect();
    let Ok(cmd) = parse_params(&srv.registry, &method("authenticate"), &param_refs) else {
        return false;
    };
    let [GoValue::String(user), GoValue::String(pass)] = cmd.fields.as_slice() else {
        return false;
    };
    srv.auth.check_user_pass(user, pass)
}

// -----------------------------------------------------------------------------
// Dispatch, passthrough, and core P2 handlers
// -----------------------------------------------------------------------------

/// Methods registered in Go's `handlers` map (`methods.go:85-200`) plus
/// ADR-0018 `backupwallet`. Unknown methods fall through to `dcrd` passthrough.
fn is_wallet_handler(name: &str) -> bool {
    matches!(
        name,
        "abandontransaction"
            | "accountaddressindex"
            | "accountsyncaddressindex"
            | "accountunlocked"
            | "addmultisigaddress"
            | "addtransaction"
            | "auditreuse"
            | "backupwallet"
            | "consolidate"
            | "createmultisig"
            | "createnewaccount"
            | "createrawtransaction"
            | "createsignature"
            | "debuglevel"
            | "disapprovepercent"
            | "discoverusage"
            | "dumpprivkey"
            | "dumpwallet"
            | "encryptwallet"
            | "fundrawtransaction"
            | "getaccount"
            | "getaccountaddress"
            | "getaddressesbyaccount"
            | "getbalance"
            | "getbestblock"
            | "getbestblockhash"
            | "getblock"
            | "getblockcount"
            | "getblockhash"
            | "getblockheader"
            | "getcfilterv2"
            | "getcoinjoinsbyacct"
            | "getcurrentnet"
            | "getinfo"
            | "getmasterpubkey"
            | "getmultisigoutinfo"
            | "getnewaddress"
            | "getpeerinfo"
            | "getrawchangeaddress"
            | "getreceivedbyaccount"
            | "getreceivedbyaddress"
            | "getstakeinfo"
            | "gettickets"
            | "gettransaction"
            | "gettxout"
            | "getunconfirmedbalance"
            | "getvotechoices"
            | "getwalletfee"
            | "getwalletinfo"
            | "help"
            | "importcfiltersv2"
            | "importprivkey"
            | "importpubkey"
            | "importscript"
            | "importwallet"
            | "importxpub"
            | "listaccounts"
            | "listaddressgroupings"
            | "listaddresstransactions"
            | "listalltransactions"
            | "listlockunspent"
            | "listreceivedbyaccount"
            | "listreceivedbyaddress"
            | "listsinceblock"
            | "listtransactions"
            | "listunspent"
            | "lockaccount"
            | "lockunspent"
            | "mixaccount"
            | "mixoutput"
            | "move"
            | "processunmanagedticket"
            | "purchaseticket"
            | "redeemmultisigout"
            | "redeemmultisigouts"
            | "renameaccount"
            | "rescanwallet"
            | "sendfrom"
            | "sendfromtreasury"
            | "sendmany"
            | "sendrawtransaction"
            | "sendtoaddress"
            | "sendtomultisig"
            | "sendtotreasury"
            | "setaccount"
            | "setaccountpassphrase"
            | "setdisapprovepercent"
            | "settreasurypolicy"
            | "settspendpolicy"
            | "settxfee"
            | "setvotechoice"
            | "signmessage"
            | "signrawtransaction"
            | "signrawtransactions"
            | "spendoutputs"
            | "sweepaccount"
            | "syncstatus"
            | "ticketinfo"
            | "treasurypolicy"
            | "tspendpolicy"
            | "unlockaccount"
            | "validateaddress"
            | "validatepredcp0005cf"
            | "verifymessage"
            | "version"
            | "walletinfo"
            | "walletislocked"
            | "walletlock"
            | "walletpassphrase"
            | "walletpassphrasechange"
            | "walletpubpassphrasechange"
    )
}

/// Dispatch a parsed request following Go's `lazyApplyHandler`
/// (`methods.go:229-279`).
pub(crate) fn dispatch_method(
    srv: &ServerInner,
    ctx: &Ctx,
    req: &RawRequest,
) -> Result<String, RPCError> {
    if !is_wallet_handler(&req.method) {
        return handle_passthrough(srv, ctx, req);
    }

    // ParseParams against the wallet registry.
    // Note (Spec 16 D4 / ADR-0012 Rule 1): the 7 dead method names
    // (getwalletinfo, importwallet, listaddressgroupings, dumpwallet,
    // encryptwallet, move, setaccount) are in `is_wallet_handler` but NOT in
    // `registry`, so `parse_params` returns UnregisteredMethod -> -32600
    // "Invalid request", matching Go `methods.go:263-266` verbatim.
    // All parameter count/type errors also return -32600 "Invalid request".
    let param_refs: Vec<&str> = req.params.iter().map(String::as_str).collect();
    let cmd = parse_params(&srv.registry, &method(&req.method), &param_refs)
        .map_err(|_| err_rpc_invalid_request())?;

    match req.method.as_str() {
        // Core server & lifecycle handlers (P2)
        "help" => handle_help(srv, ctx, &cmd),
        "version" => handle_version(srv, ctx),
        "debuglevel" => handle_debug_level(srv, &cmd),
        "getcurrentnet" => handle_get_current_net(srv),
        "walletislocked" => handle_wallet_is_locked(srv),
        "walletlock" => handle_wallet_lock(srv),
        "walletpassphrase" => handle_wallet_passphrase(srv, &cmd),
        "backupwallet" => handle_backup_wallet(srv, &cmd),

        // Wallet read & query handlers (P3)
        "accountaddressindex" => handle_account_address_index(srv, ctx, &cmd.fields),
        "accountunlocked" => handle_account_unlocked(srv, ctx, &cmd.fields),
        "auditreuse" => handle_audit_reuse(srv, ctx, &cmd.fields),
        "getaccount" => handle_get_account(srv, ctx, &cmd.fields),
        "getaccountaddress" => handle_get_account_address(srv, ctx, &cmd.fields),
        "getaddressesbyaccount" => handle_get_addresses_by_account(srv, ctx, &cmd.fields),
        "getbalance" => handle_get_balance(srv, ctx, &cmd.fields),
        "getcoinjoinsbyacct" => handle_get_coinjoins_by_acct(srv, ctx, &cmd.fields),
        "getmasterpubkey" => handle_get_master_pubkey(srv, ctx, &cmd.fields),
        "getmultisigoutinfo" => handle_get_multisig_out_info(srv, ctx, &cmd.fields),
        "getreceivedbyaccount" => handle_get_received_by_account(srv, ctx, &cmd.fields),
        "getreceivedbyaddress" => handle_get_received_by_address(srv, ctx, &cmd.fields),
        "gettransaction" => handle_get_transaction(srv, ctx, &cmd.fields),
        "getunconfirmedbalance" => handle_get_unconfirmed_balance(srv, ctx, &cmd.fields),
        "listaccounts" => handle_list_accounts(srv, ctx, &cmd.fields),
        "listaddresstransactions" => handle_list_address_transactions(srv, ctx, &cmd.fields),
        "listalltransactions" => handle_list_all_transactions(srv, ctx, &cmd.fields),
        "listlockunspent" => handle_list_lock_unspent(srv, ctx, &cmd.fields),
        "listreceivedbyaccount" => handle_list_received_by_account(srv, ctx, &cmd.fields),
        "listreceivedbyaddress" => handle_list_received_by_address(srv, ctx, &cmd.fields),
        "listsinceblock" => handle_list_since_block(srv, ctx, &cmd.fields),
        "listtransactions" => handle_list_transactions(srv, ctx, &cmd.fields),
        "listunspent" => handle_list_unspent(srv, ctx, &cmd.fields),
        "validateaddress" => handle_validate_address(srv, ctx, &cmd.fields),
        "verifymessage" => handle_verify_message(srv, ctx, &cmd.fields),

        // Chain, status, staking & policy read handlers (P3)
        "disapprovepercent" => handle_disapprove_percent(srv, ctx, &cmd.fields),
        "getbestblock" => handle_get_best_block(srv, ctx, &cmd.fields),
        "getbestblockhash" => handle_get_best_block_hash(srv, ctx, &cmd.fields),
        "getblock" => handle_get_block(srv, ctx, &cmd.fields),
        "getblockcount" => handle_get_block_count(srv, ctx, &cmd.fields),
        "getblockhash" => handle_get_block_hash(srv, ctx, &cmd.fields),
        "getblockheader" => handle_get_block_header(srv, ctx, &cmd.fields),
        "getcfilterv2" => handle_get_cfilter_v2(srv, ctx, &cmd.fields),
        "getinfo" => handle_get_info(srv, ctx, &cmd.fields),
        "getpeerinfo" => handle_get_peer_info(srv, ctx, &cmd.fields),
        "getstakeinfo" => handle_get_stake_info(srv, ctx, &cmd.fields),
        "gettickets" => handle_get_tickets(srv, ctx, &cmd.fields),
        "gettxout" => handle_get_tx_out(srv, ctx, &cmd.fields),
        "getvotechoices" => handle_get_vote_choices(srv, ctx, &cmd.fields),
        "getwalletfee" => handle_get_wallet_fee(srv, ctx, &cmd.fields),
        "syncstatus" => handle_sync_status(srv, ctx, &cmd.fields),
        "ticketinfo" => handle_ticket_info(srv, ctx, &cmd.fields),
        "treasurypolicy" => handle_treasury_policy(srv, ctx, &cmd.fields),
        "tspendpolicy" => handle_tspend_policy(srv, ctx, &cmd.fields),
        "validatepredcp0005cf" => handle_validate_pre_dcp0005_cf(srv, ctx, &cmd.fields),
        "walletinfo" => handle_wallet_info(srv, ctx, &cmd.fields),

        // Wallet mutation, account, import, sync, lock & policy handlers (P4)
        "abandontransaction" => handle_abandon_transaction(srv, ctx, &cmd.fields),
        "accountsyncaddressindex" => handle_account_sync_address_index(srv, ctx, &cmd.fields),
        "addtransaction" => handle_add_transaction(srv, ctx, &cmd.fields),
        "createnewaccount" => handle_create_new_account(srv, ctx, &cmd.fields),
        "discoverusage" => handle_discover_usage(srv, ctx, &cmd.fields),
        "dumpprivkey" => handle_dump_priv_key(srv, ctx, &cmd.fields),
        "getnewaddress" => handle_get_new_address(srv, ctx, &cmd.fields),
        "getrawchangeaddress" => handle_get_raw_change_address(srv, ctx, &cmd.fields),
        "importcfiltersv2" => handle_import_cfilters_v2(srv, ctx, &cmd.fields),
        "importprivkey" => handle_import_priv_key(srv, ctx, &cmd.fields),
        "importpubkey" => handle_import_pub_key(srv, ctx, &cmd.fields),
        "importscript" => handle_import_script(srv, ctx, &cmd.fields),
        "importxpub" => handle_import_xpub(srv, ctx, &cmd.fields),
        "lockaccount" => handle_lock_account(srv, ctx, &cmd.fields),
        "lockunspent" => handle_lock_unspent(srv, ctx, &cmd.fields),
        "renameaccount" => handle_rename_account(srv, ctx, &cmd.fields),
        "rescanwallet" => handle_rescan_wallet(srv, ctx, &cmd.fields),
        "setaccountpassphrase" => handle_set_account_passphrase(srv, ctx, &cmd.fields),
        "setdisapprovepercent" => handle_set_disapprove_percent(srv, ctx, &cmd.fields),
        "settreasurypolicy" => handle_set_treasury_policy(srv, ctx, &cmd.fields),
        "settspendpolicy" => handle_set_tspend_policy(srv, ctx, &cmd.fields),
        "settxfee" => handle_set_tx_fee(srv, ctx, &cmd.fields),
        "setvotechoice" => handle_set_vote_choice(srv, ctx, &cmd.fields),
        "unlockaccount" => handle_unlock_account(srv, ctx, &cmd.fields),
        "walletpassphrasechange" => handle_wallet_passphrase_change(srv, ctx, &cmd.fields),
        "walletpubpassphrasechange" => handle_wallet_pub_passphrase_change(srv, ctx, &cmd.fields),

        // Transaction, signing, sending, multisig, treasury, sweep & deferred handlers (P4)
        "addmultisigaddress" => handle_add_multisig_address(srv, ctx, &cmd.fields),
        "consolidate" => handle_consolidate(srv, ctx, &cmd.fields),
        "createmultisig" => handle_create_multisig(srv, ctx, &cmd.fields),
        "createrawtransaction" => handle_create_raw_transaction(srv, ctx, &cmd.fields),
        "createsignature" => handle_create_signature(srv, ctx, &cmd.fields),
        "fundrawtransaction" => handle_fund_raw_transaction(srv, ctx, &cmd.fields),
        "mixaccount" => handle_mix_account(srv, ctx, &cmd.fields),
        "mixoutput" => handle_mix_output(srv, ctx, &cmd.fields),
        "processunmanagedticket" => handle_process_unmanaged_ticket(srv, ctx, &cmd.fields),
        "purchaseticket" => handle_purchase_ticket(srv, ctx, &cmd.fields),
        "redeemmultisigout" => handle_redeem_multisig_out(srv, ctx, &cmd.fields),
        "redeemmultisigouts" => handle_redeem_multisig_outs(srv, ctx, &cmd.fields),
        "sendfrom" => handle_send_from(srv, ctx, &cmd.fields),
        "sendfromtreasury" => handle_send_from_treasury(srv, ctx, &cmd.fields),
        "sendmany" => handle_send_many(srv, ctx, &cmd.fields),
        "sendrawtransaction" => handle_send_raw_transaction(srv, ctx, &cmd.fields),
        "sendtoaddress" => handle_send_to_address(srv, ctx, &cmd.fields),
        "sendtomultisig" => handle_send_to_multisig(srv, ctx, &cmd.fields),
        "sendtotreasury" => handle_send_to_treasury(srv, ctx, &cmd.fields),
        "signmessage" => handle_sign_message(srv, ctx, &cmd.fields),
        "signrawtransaction" => handle_sign_raw_transaction(srv, ctx, &cmd.fields),
        "signrawtransactions" => handle_sign_raw_transactions(srv, ctx, &cmd.fields),
        "spendoutputs" => handle_spend_outputs(srv, ctx, &cmd.fields),
        "sweepaccount" => handle_sweep_account(srv, ctx, &cmd.fields),

        // Unreachable for registered wallet methods; kept as defensive fallback.
        _ => Err(err_unimplemented()),
    }
}

fn handle_passthrough(srv: &ServerInner, ctx: &Ctx, req: &RawRequest) -> Result<String, RPCError> {
    match srv.wallet_source.backend_kind() {
        BackendKind::None => return Err(err_rpc_client_not_connected()),
        BackendKind::Spv | BackendKind::Other => {
            return Err(rpc_error(
                codes::CLIENT_NOT_CONNECTED,
                "RPC passthrough requires dcrd RPC synchronization",
            ));
        }
        BackendKind::DcrdRpc => {}
    }
    let Some(caller) = srv.wallet_source.passthrough_caller() else {
        return Err(err_rpc_client_not_connected());
    };
    let res = caller.call_raw(ctx, &req.method, &req.params);
    if let Some(cancel_err) = ctx.err() {
        return Err(rpc_error(codes::MISC, cancel_err.to_string()));
    }
    res.map_err(PassthroughError::into_rpc_error)
}

fn handle_help(srv: &ServerInner, ctx: &Ctx, cmd: &CmdInstance) -> Result<String, RPCError> {
    let command = match cmd.fields.first() {
        Some(GoValue::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    };
    let passthrough = if srv.wallet_source.backend_kind() == BackendKind::DcrdRpc {
        srv.wallet_source.passthrough_caller()
    } else {
        None
    };

    let Some(cmd_name) = command else {
        let wallet_usages = srv.help_cache.request_usages(&srv.registry);
        if let Some(caller) = passthrough {
            let raw = caller
                .call_raw(ctx, "help", &[])
                .map_err(PassthroughError::into_rpc_error)?;
            let chain_usage = decode_json_string(&raw).unwrap_or_default();
            if !chain_usage.is_empty() {
                let combined = format!(
                    "Chain server usage:\n\n{chain_usage}\n\n\
                     Wallet server usage (overrides chain requests):\n\n\
                     {wallet_usages}"
                );
                return Ok(encode_json_string(&combined));
            }
        }
        return Ok(encode_json_string(&wallet_usages));
    };

    // OQ6 (a) / Q-B41: help_cache.method_help releases its mutex immediately
    // before any dcrd round trip.
    if let Some(help_text) = srv.help_cache.method_help(&srv.registry, cmd_name) {
        return Ok(encode_json_string(&help_text));
    }

    if let Some(caller) = passthrough {
        let param = encode_json_string(cmd_name);
        let raw = caller
            .call_raw(ctx, "help", &[param])
            .map_err(PassthroughError::into_rpc_error)?;
        let chain_help = decode_json_string(&raw).unwrap_or_default();
        if !chain_help.is_empty() {
            return Ok(encode_json_string(&chain_help));
        }
    }

    Err(rpc_error(
        codes::INVALID_PARAMETER,
        format!("no help for method {}", gojson::go_quote(cmd_name)),
    ))
}

fn handle_version(srv: &ServerInner, ctx: &Ctx) -> Result<String, RPCError> {
    let mut entries: BTreeMap<String, GoValue> = BTreeMap::new();

    if srv.wallet_source.backend_kind() == BackendKind::DcrdRpc
        && let Some(caller) = srv.wallet_source.passthrough_caller()
    {
        let raw = caller
            .call_raw(ctx, "version", &[])
            .map_err(PassthroughError::into_rpc_error)?;
        let map_type = dcroxide_dcrjson::GoType::Map(
            Box::new(dcroxide_dcrjson::GoType::String),
            Box::new(version_result()),
        );
        if let Ok(GoValue::Map(pairs)) = gojson::decode(&map_type, &raw) {
            for (k, v) in pairs {
                entries.insert(k, v);
            }
        }
    }

    // ADR-0005 + Phase 7 OQ5 (a):
    // - "dcrwallet": 2.2.0-pre+dcr-purse.0.1.0
    // - "dcrwalletjsonrpcapi": 11.0.0
    // - "dcr-purse": VersionResult object with 0.1.0 (+ git rev metadata)
    entries.insert(
        "dcrwallet".to_string(),
        make_version_val(
            &srv.version.dcrwallet_version_string(),
            2,
            2,
            0,
            "pre",
            &srv.version.dcrwallet_build_metadata(),
        ),
    );
    entries.insert(
        "dcrwalletjsonrpcapi".to_string(),
        make_version_val(
            JSONRPC_SEMVER_STRING,
            JSONRPC_SEMVER_MAJOR,
            JSONRPC_SEMVER_MINOR,
            JSONRPC_SEMVER_PATCH,
            "",
            "",
        ),
    );
    entries.insert(
        "dcr-purse".to_string(),
        make_version_val(
            &srv.version.purse_version_string(),
            srv.version.major,
            srv.version.minor,
            srv.version.patch,
            &srv.version.prerelease,
            &srv.version.build_metadata,
        ),
    );

    let map_type = dcroxide_dcrjson::GoType::Map(
        Box::new(dcroxide_dcrjson::GoType::String),
        Box::new(version_result()),
    );
    let val = GoValue::Map(entries.into_iter().collect());
    Ok(gojson::encode(&map_type, &val))
}

fn make_version_val(
    version_string: &str,
    major: u32,
    minor: u32,
    patch: u32,
    prerelease: &str,
    build_metadata: &str,
) -> GoValue {
    GoValue::Struct(vec![
        GoValue::String(version_string.to_string()),
        GoValue::Uint(u64::from(major)),
        GoValue::Uint(u64::from(minor)),
        GoValue::Uint(u64::from(patch)),
        GoValue::String(prerelease.to_string()),
        GoValue::String(build_metadata.to_string()),
    ])
}

fn handle_debug_level(srv: &ServerInner, cmd: &CmdInstance) -> Result<String, RPCError> {
    let level_spec = match cmd.fields.first() {
        Some(GoValue::String(s)) => s.as_str(),
        _ => return Err(err_rpc_invalid_request()),
    };
    let Some(loggers) = &srv.loggers else {
        if level_spec == "show" {
            return Ok(encode_json_string("Supported subsystems []"));
        }
        return Ok(encode_json_string("Done."));
    };
    if level_spec == "show" {
        let subs = loggers.subsystems();
        return Ok(encode_json_string(&format!(
            "Supported subsystems [{}]",
            subs.join(" ")
        )));
    }
    loggers.set_levels(level_spec).map_err(|e| {
        rpc_error(
            codes::INVALID_PARAMETER,
            format!("invalid debug level {level_spec}: {e}"),
        )
    })?;
    Ok(encode_json_string("Done."))
}

fn handle_get_current_net(srv: &ServerInner) -> Result<String, RPCError> {
    Ok(srv.active_net.net.0.to_string())
}

fn handle_wallet_is_locked(srv: &ServerInner) -> Result<String, RPCError> {
    let w = srv
        .wallet_source
        .loaded_wallet()
        .ok_or_else(err_unloaded_wallet)?;
    Ok(if w.locked() { "true" } else { "false" }.to_string())
}

fn handle_wallet_lock(srv: &ServerInner) -> Result<String, RPCError> {
    let w = srv
        .wallet_source
        .loaded_wallet()
        .ok_or_else(err_unloaded_wallet)?;
    // Cancels any armed unlock timeout (Phase 4 OQ10 / QK-0137).
    w.lock();
    Ok("null".to_string())
}

fn handle_wallet_passphrase(srv: &ServerInner, cmd: &CmdInstance) -> Result<String, RPCError> {
    let w = srv
        .wallet_source
        .loaded_wallet()
        .ok_or_else(err_unloaded_wallet)?;
    let (passphrase, timeout_secs) = match cmd.fields.as_slice() {
        [GoValue::String(p), GoValue::Int(t)] => (p.as_bytes(), *t),
        _ => return Err(err_rpc_invalid_request()),
    };

    let timeout = if timeout_secs == 0 {
        None
    } else if timeout_secs < 0 {
        // Go `time.After(negative)` fires immediately, locking right away.
        Some(Timeout::from_fn(|| {}))
    } else {
        let dur = Duration::from_secs(timeout_secs as u64);
        Some(Timeout::after(dur))
    };

    w.unlock(passphrase, timeout)
        .map_err(|e| convert_any_error(&e))?;
    Ok("null".to_string())
}

/// ADR-0018 item 4: `backupwallet "name"` — atomic snapshot copy + compaction
/// into `<appdata>/<net>/backups/<name>`, serialized one at a time, ignoring
/// request context cancellation, returning the absolute path written.
fn handle_backup_wallet(srv: &ServerInner, cmd: &CmdInstance) -> Result<String, RPCError> {
    let w = srv
        .wallet_source
        .loaded_wallet()
        .ok_or_else(err_unloaded_wallet)?;
    let name = match cmd.fields.first() {
        Some(GoValue::String(s)) => s.as_str(),
        _ => return Err(err_rpc_invalid_request()),
    };
    check_backup_name(name).map_err(|e| rpc_error(codes::INVALID_PARAMETER, e.to_string()))?;

    let backup_dir = srv.wallet_source.backup_dir().ok_or_else(|| {
        rpc_error(
            codes::WALLET,
            "backup directory is not configured for this server",
        )
    })?;

    let net_name = srv.active_net.name;
    let ver_str = srv.version.purse_version_string();
    let now = srv.wallet_source.now_unix_nanos();
    let info = BackupInfo {
        network: net_name,
        version: &ver_str,
        time: now,
    };

    // Runs to publication or failure regardless of request context cancellation
    // (ADR-0018 item 4), while allowing Store::backup_guard() to refuse
    // overlapping backups immediately and daemon/server shutdown to stop an
    // active backup between steps.
    let backup = w
        .store()
        .backup_observed(&backup_dir, name, &info, &mut |_| {
            if srv.quit.load(Ordering::SeqCst) || srv.base_ctx.is_done() {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .map_err(|e| {
            if matches!(
                e.kind(),
                purse_errors::Kind::Invalid | purse_errors::Kind::Exist
            ) {
                rpc_error(codes::INVALID_PARAMETER, e.to_string())
            } else {
                rpc_error(codes::WALLET, e.to_string())
            }
        })?;

    let abs_path = std::fs::canonicalize(&backup.path).unwrap_or(backup.path);
    Ok(encode_json_string(&abs_path.to_string_lossy()))
}

fn decode_json_string(raw: &str) -> Option<String> {
    match gojson::decode(&dcroxide_dcrjson::GoType::String, raw) {
        Ok(GoValue::String(s)) => Some(s),
        _ => None,
    }
}
