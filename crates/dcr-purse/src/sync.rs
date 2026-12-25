// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Consensus node RPC synchronization loop wiring (`dcrwallet.go:rpcSyncLoop`,
//! `readCAFile`, `readClientCertKey`).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use purse_config::socks::{SocksProxy, build_dial_fn};
use purse_config::{AUTH_TYPE_CLIENT_CERT, Config};
use purse_ctx::Ctx;
use purse_jsonrpc::BackendKind;
use purse_logging::SubsystemLogger;
use purse_p2p::AddrBook;
use purse_rpcsync::{
    DEFAULT_RECONNECT_DELAY, LogLevel as SyncLogLevel, MixingHook, RpcOptions, SyncLogger,
    VotingHook, WalletMixingHook, WalletVotingHook, rpc_sync_loop,
};
use purse_spv::{
    DEFAULT_SPV_RESTART_DELAY, SpvLoopOptions, SpvMixingHook, WalletSpvMixingHook, spv_sync_loop,
};
use purse_wallet::Wallet;

use crate::rpcsetup::DaemonWalletSource;

/// Bridges `purse-rpcsync` log messages to `purse-logging`'s `SYNC` subsystem.
pub(crate) struct DaemonSyncLogger {
    log: SubsystemLogger,
}

impl DaemonSyncLogger {
    pub(crate) fn new(log: SubsystemLogger) -> Self {
        Self { log }
    }
}

impl SyncLogger for DaemonSyncLogger {
    fn log(&self, level: SyncLogLevel, msg: &str) {
        match level {
            SyncLogLevel::Trace => self.log.trace(msg),
            SyncLogLevel::Debug => self.log.debug(msg),
            SyncLogLevel::Info => self.log.info(msg),
            SyncLogLevel::Warn => self.log.warn(msg),
            SyncLogLevel::Error => self.log.error(msg),
        }
    }
}

/// Spawns the `dcrd`/`dcroxide` JSON-RPC sync loop on a dedicated OS thread
/// (`dcrwallet.go:rpcSyncLoop`).
pub(crate) fn spawn_rpc_sync_loop(
    ctx: Ctx,
    cfg: Config,
    wallet: Arc<Wallet>,
    wallet_source: Arc<DaemonWalletSource>,
    dcrw_log: SubsystemLogger,
    sync_log: SubsystemLogger,
) -> Result<JoinHandle<()>, String> {
    wallet_source.set_backend_kind(BackendKind::DcrdRpc);

    let certs = read_ca_file(&cfg, &dcrw_log);
    let (client_cert, client_key) = read_client_cert_key(&cfg, &dcrw_log)?;
    let default_port = cfg.active_net().json_rpc_client_port().to_string();

    let dial_fn = if cfg.no_dcrd_proxy || cfg.proxy.is_empty() {
        None
    } else {
        let circuit_limit = u32::try_from(cfg.circuit_limit.max(0)).unwrap_or(0);
        Some(build_dial_fn(Some(SocksProxy {
            addr: cfg.proxy.clone(),
            username: cfg.proxy_user.clone(),
            password: cfg.proxy_pass.clone(),
            tor_isolation: cfg.tor_isolation,
            circuit_limit,
        })))
    };

    let sync_logger: Arc<dyn SyncLogger> = Arc::new(DaemonSyncLogger::new(sync_log));

    thread::Builder::new()
        .name("rpc-sync-loop".to_string())
        .spawn(move || {
            let source_for_cb = Arc::clone(&wallet_source);
            let voting_hook: Arc<dyn VotingHook> =
                Arc::new(WalletVotingHook::new(Arc::clone(&wallet)));
            let mixing_hook: Arc<dyn MixingHook> =
                Arc::new(WalletMixingHook::new(Arc::clone(&wallet)));
            rpc_sync_loop(
                &ctx,
                wallet,
                || {
                    let mut opts = RpcOptions {
                        address: cfg.rpc_connect.clone(),
                        default_port: default_port.clone(),
                        user: cfg.dcrd_username.clone(),
                        pass: cfg.dcrd_password.clone(),
                        dial: dial_fn.clone(),
                        ca: certs.clone(),
                        client_cert: Vec::new(),
                        client_key: Vec::new(),
                        insecure: cfg.disable_client_tls,
                        ..RpcOptions::default()
                    };
                    if !client_cert.is_empty() {
                        opts.user.clear();
                        opts.pass.clear();
                        opts.client_cert.clone_from(&client_cert);
                        opts.client_key.clone_from(&client_key);
                    }
                    opts
                },
                move |syncer| {
                    syncer.set_voting_hook(Some(Arc::clone(&voting_hook)));
                    syncer.set_mixing_hook(Some(Arc::clone(&mixing_hook)));
                    source_for_cb.set_active_syncer(Some(Arc::downgrade(syncer)));
                },
                DEFAULT_RECONNECT_DELAY,
                Some(sync_logger),
            );
            wallet_source.set_active_syncer(None);
        })
        .map_err(|e| format!("failed to spawn rpc sync thread: {e}"))
}

fn read_ca_file(cfg: &Config, log: &SubsystemLogger) -> Vec<u8> {
    if cfg.disable_client_tls {
        log.info("Chain server RPC TLS is disabled");
        return Vec::new();
    }
    match fs::read(&cfg.ca_file.value) {
        Ok(bytes) => bytes,
        Err(err) => {
            log.warn(&format!("Cannot open CA file: {err}"));
            Vec::new()
        }
    }
}

fn read_client_cert_key(cfg: &Config, log: &SubsystemLogger) -> Result<(Vec<u8>, Vec<u8>), String> {
    if cfg.dcrd_auth_type != AUTH_TYPE_CLIENT_CERT {
        return Ok((Vec::new(), Vec::new()));
    }
    let cert = fs::read(&cfg.dcrd_client_cert.value).map_err(|err| {
        let msg = format!("Cannot open dcrd RPC client certificate: {err}");
        log.error(&msg);
        msg
    })?;
    let key = fs::read(&cfg.dcrd_client_key.value).map_err(|err| {
        let msg = format!("Cannot open dcrd RPC client key: {err}");
        log.error(&msg);
        msg
    })?;
    if cert.is_empty() || key.is_empty() {
        let msg = "dcrd RPC client certificate or key file is empty".to_string();
        log.error(&msg);
        return Err(msg);
    }
    Ok((cert, key))
}

/// Spawns the SPV P2P synchronization loop on a dedicated OS thread
/// (`dcrwallet.go:spvLoop`, Spec 14 §4.12, Phase 10 Slice P4).
#[allow(
    clippy::too_many_arguments,
    reason = "Explicitly passes subsystem loggers and runtime handles"
)]
pub(crate) fn spawn_spv_sync_loop(
    ctx: Ctx,
    cfg: Config,
    net_dir: PathBuf,
    wallet: Arc<Wallet>,
    wallet_source: Arc<DaemonWalletSource>,
    peer_log: SubsystemLogger,
    sync_log: SubsystemLogger,
    amgr_log: SubsystemLogger,
) -> Result<JoinHandle<()>, String> {
    wallet_source.set_backend_kind(BackendKind::Spv);

    let dial = if cfg.proxy.is_empty() {
        None
    } else {
        let circuit_limit = u32::try_from(cfg.circuit_limit.max(0)).unwrap_or(0);
        let f = build_dial_fn(Some(SocksProxy {
            addr: cfg.proxy.clone(),
            username: cfg.proxy_user.clone(),
            password: cfg.proxy_pass.clone(),
            tor_isolation: cfg.tor_isolation,
            circuit_limit,
        }));
        Some((f, true))
    };

    let addr_book = Arc::new(AddrBook::new(&net_dir, Some(amgr_log)));
    let opts = SpvLoopOptions {
        dial,
        disable_relay_tx: cfg.spv_disable_relay_tx,
        persistent_peers: cfg.spv_connect,
        peer_log: Some(peer_log),
        sync_log: Some(sync_log),
        restart_delay: DEFAULT_SPV_RESTART_DELAY,
    };

    thread::Builder::new()
        .name("spv-sync-loop".to_string())
        .spawn(move || {
            let source_for_cb = Arc::clone(&wallet_source);
            let mixing_hook: Arc<dyn SpvMixingHook> =
                Arc::new(WalletSpvMixingHook::new(Arc::clone(&wallet)));
            spv_sync_loop(&ctx, wallet, addr_book, opts, move |syncer| {
                if let Some(ref s) = syncer {
                    s.set_mixing_hook(Some(Arc::clone(&mixing_hook)));
                }
                source_for_cb.set_active_spv_syncer(syncer.as_ref().map(Arc::downgrade));
            });
            wallet_source.set_active_spv_syncer(None);
        })
        .map_err(|e| format!("failed to spawn spv sync thread: {e}"))
}
