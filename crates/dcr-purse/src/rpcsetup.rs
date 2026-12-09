// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! RPC server assembly, TLS/client-cert setup, IPv4-first TCP listener
//! binding, and `WalletSource`/`PassthroughCaller`/`Loggers` adapters
//! (`rpcserver.go`, spec 21 §5.4–§5.5, Phase 8 OQ7 (a), OQ8 (a)).

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread;

use dcroxide_dcrjson::RPCErrorCode;
use purse_config::gostd::split_host_port;
use purse_config::tlscert::{issue_ephemeral_client_cert, open_or_generate_rpc_keypair};
use purse_config::{
    AUTH_TYPE_BASIC, AUTH_TYPE_CLIENT_CERT, Config, SUPPORTED_SUBSYSTEMS,
    parse_and_set_debug_levels, version,
};
use purse_ctx::Ctx;
use purse_errors::AnyError;
use purse_ipc::PipeTx;
use purse_jsonrpc::{
    AuthConfig, BackendKind, Loggers, PassthroughCaller, PassthroughError, Server, ServerConfig,
    SpvPeerInfo, TlsConfig, VersionInfo, WalletSource,
};
use purse_loader::Loader;
use purse_logging::{LogBackend, SubsystemLogger};
use purse_rpcsync::Syncer;
use purse_spv::Syncer as SpvSyncer;
use purse_wallet::Wallet;
use serde_json::value::RawValue;

use crate::signal::ShutdownController;

/// Live [`WalletSource`] backed by the daemon's [`Loader`] and active
/// [`Syncer`].
pub(crate) struct DaemonWalletSource {
    loader: Arc<Loader>,
    backend_kind: Mutex<BackendKind>,
    active_syncer: Mutex<Option<Weak<Syncer>>>,
    active_spv_syncer: Mutex<Option<Weak<SpvSyncer>>>,
    backup_dir: PathBuf,
}

impl DaemonWalletSource {
    /// Creates a new wallet source targeting `loader` and `<net_dir>/backups`.
    pub(crate) fn new(loader: Arc<Loader>, backup_dir: PathBuf) -> Self {
        Self {
            loader,
            backend_kind: Mutex::new(BackendKind::None),
            active_syncer: Mutex::new(None),
            active_spv_syncer: Mutex::new(None),
            backup_dir,
        }
    }

    /// Updates the reported backend kind (e.g. `DcrdRpc`, `Spv`, `Other`, `None`).
    pub(crate) fn set_backend_kind(&self, kind: BackendKind) {
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = kind;
    }

    /// Updates the currently active `dcrd` [`Syncer`] used for raw JSON-RPC
    /// passthrough calls.
    pub(crate) fn set_active_syncer(&self, syncer: Option<Weak<Syncer>>) {
        *self
            .active_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = syncer;
    }

    /// Updates the currently active SPV [`SpvSyncer`] used for `getpeerinfo`
    /// and `walletinfo`.
    pub(crate) fn set_active_spv_syncer(&self, syncer: Option<Weak<SpvSyncer>>) {
        *self
            .active_spv_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = syncer;
    }
}

impl WalletSource for DaemonWalletSource {
    fn loaded_wallet(&self) -> Option<Arc<Wallet>> {
        self.loader.loaded_wallet()
    }

    fn backend_kind(&self) -> BackendKind {
        *self
            .backend_kind
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn passthrough_caller(&self) -> Option<Arc<dyn PassthroughCaller>> {
        let syncer = self
            .active_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)?;
        syncer.rpc()?;
        Some(Arc::new(SyncerPassthrough { syncer }))
    }

    fn spv_peers(&self) -> Vec<SpvPeerInfo> {
        let Some(syncer) = self
            .active_spv_syncer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
        else {
            return Vec::new();
        };
        let mut peers: Vec<SpvPeerInfo> = syncer
            .get_remote_peers()
            .into_values()
            .map(|rp| SpvPeerInfo {
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "Spec 14 §3.7 truncates u64 peer id to int32(rp.ID())"
                )]
                id: rp.id() as i32,
                addr: rp.remote_addr().to_string(),
                addr_local: rp.local_addr().to_string(),
                services: rp.services().0,
                version: rp.pver(),
                sub_ver: rp.ua().to_string(),
                starting_height: i64::from(rp.initial_height()),
                #[allow(
                    clippy::cast_possible_wrap,
                    reason = "Spec 14 §3.7 casts ban score to int32"
                )]
                ban_score: rp.ban_score() as i32,
            })
            .collect();
        peers.sort_by_key(|p| p.id);
        peers
    }

    fn backup_dir(&self) -> Option<PathBuf> {
        Some(self.backup_dir.clone())
    }
}

struct SyncerPassthrough {
    syncer: Arc<Syncer>,
}

impl PassthroughCaller for SyncerPassthrough {
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        raw_params: &[String],
    ) -> Result<String, PassthroughError> {
        let Some(rpc) = self.syncer.rpc() else {
            return Err(PassthroughError::Other(AnyError::new(
                "disconnected from consensus RPC",
            )));
        };

        let mut params = Vec::with_capacity(raw_params.len());
        for p in raw_params {
            let rv = RawValue::from_string(p.clone())
                .map_err(|e| PassthroughError::Other(AnyError::new(e.to_string())))?;
            params.push(rv);
        }

        match rpc.call_raw(ctx, method, &params) {
            Ok(Some(raw)) => Ok(raw.get().to_string()),
            Ok(None) => Ok("null".to_string()),
            Err(err) => {
                if let Some(rpc_err) = err.find_foreign::<purse_wsrpc::RpcError>() {
                    let code: RPCErrorCode = i32::try_from(rpc_err.code).unwrap_or(-1);
                    return Err(PassthroughError::Rpc {
                        code,
                        message: rpc_err.message.clone(),
                    });
                }
                Err(PassthroughError::Other(err))
            }
        }
    }
}

/// [`Loggers`] implementation backing JSON-RPC `debuglevel`.
pub(crate) struct DaemonRpcLoggers {
    backend: Arc<LogBackend>,
}

impl DaemonRpcLoggers {
    pub(crate) fn new(backend: Arc<LogBackend>) -> Self {
        Self { backend }
    }
}

impl Loggers for DaemonRpcLoggers {
    fn subsystems(&self) -> Vec<String> {
        SUPPORTED_SUBSYSTEMS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    fn set_levels(&self, level_spec: &str) -> Result<(), String> {
        let mut levels = BTreeMap::new();
        let res = parse_and_set_debug_levels(level_spec, &mut levels);
        // Apply any validated levels even on later error, matching Go's
        // partial-update behavior (`config.go:276-322`).
        self.backend.apply_levels(&levels);
        res
    }
}

/// Starts the daemon's RPC servers according to `cfg` (spec 21 §5.4–§5.5,
/// Phase 8 OQ7 (a), OQ8 (a)).
///
/// In Phase 8, JSON-RPC is served over `purse-jsonrpc` (TLS or `--noservertls`,
/// `basic` or `clientcert`, with `--issueclientcert` and `--rpclistenerevents`
/// pipe notifications). If gRPC listeners are configured, a Phase 12 deferral
/// warning is logged while JSON-RPC serves normally.
pub(crate) fn start_rpc_servers(
    ctx: &Ctx,
    cfg: &Config,
    wallet_source: Arc<DaemonWalletSource>,
    log_backend: Arc<LogBackend>,
    pipe_tx: &PipeTx,
    shutdown: &ShutdownController,
    log: &SubsystemLogger,
) -> Result<Server, String> {
    let mut tls_cfg: Option<TlsConfig> = None;
    let mut client_cas_exist = false;

    if cfg.disable_server_tls {
        log.info("Server TLS is disabled.  Only JSON-RPC may be used");
    } else {
        let keypair = open_or_generate_rpc_keypair(
            Path::new(&cfg.rpc_cert.value),
            Path::new(&cfg.rpc_key.value),
            cfg.tls_curve,
            cfg.one_time_tls_key,
            |msg| log.info(msg),
        )?;

        let mut client_ca_pem = Vec::new();
        if Path::new(&cfg.client_ca_file.value).exists() {
            let ca_bytes = fs::read(&cfg.client_ca_file.value)
                .map_err(|e| format!("open {}: {e}", cfg.client_ca_file.value))?;
            if ca_bytes.is_empty() {
                log.warn(&format!(
                    "No certificates added from CA file {}",
                    cfg.client_ca_file.value
                ));
            } else {
                client_ca_pem.extend_from_slice(&ca_bytes);
                if !client_ca_pem.ends_with(b"\n") {
                    client_ca_pem.push(b'\n');
                }
            }
            client_cas_exist = true;
        }

        if cfg.issue_client_cert {
            let issued = issue_ephemeral_client_cert(cfg.tls_curve)?;
            client_ca_pem.extend_from_slice(&issued.ca_pem);
            client_cas_exist = true;
            // Emit issuedclientcertificate BEFORE listener events (spec 21 §5.6).
            pipe_tx.notify_issued_client_cert(&issued.key_pem, &issued.cert_pem, &issued.ca_pem);
        }

        let require_client_cert = cfg.json_rpc_auth_type == AUTH_TYPE_CLIENT_CERT;
        let ca_opt = if client_ca_pem.is_empty() {
            None
        } else {
            Some(client_ca_pem.as_slice())
        };
        tls_cfg = Some(TlsConfig::from_pem(
            &keypair.cert_pem,
            &keypair.key_pem,
            ca_opt,
            require_client_cert,
        )?);

        // Phase 8 OQ7 (a): warn on gRPC listeners until Phase 12.
        if !cfg.grpc_listeners.is_empty() {
            if !client_cas_exist {
                log.warn(&format!(
                    "gRPC server is configured with listeners, but no \
                     trusted client certificates exist (looked in {})",
                    cfg.client_ca_file.value
                ));
            } else {
                log.warn("gRPC server is deferred to Phase 12; serving JSON-RPC only");
            }
        }
    }

    // JSON-RPC enablement matrix (`rpcserver.go:350-392`).
    let mut jsonrpc_server: Option<Server> = None;
    if !cfg.disable_server_tls
        && !cfg.legacy_rpc_listeners.is_empty()
        && cfg.json_rpc_auth_type == AUTH_TYPE_CLIENT_CERT
        && !client_cas_exist
    {
        log.warn(&format!(
            "JSON-RPC TLS server is configured with listeners and \
             client cert auth, but no trusted client certificates exist \
             (looked in {})",
            cfg.client_ca_file.value
        ));
    } else if cfg.json_rpc_auth_type == AUTH_TYPE_BASIC
        && (cfg.username.is_empty() || cfg.password.is_empty())
    {
        log.info(
            "JSON-RPC server disabled (basic auth requires username and \
             password, and client cert authentication is not enabled)",
        );
    } else if !cfg.legacy_rpc_listeners.is_empty() {
        let listeners = make_tcp_listeners(&cfg.legacy_rpc_listeners, log);
        if listeners.is_empty() {
            return Err("failed to create listeners for JSON-RPC server".to_string());
        }

        let auth = if cfg.json_rpc_auth_type == AUTH_TYPE_CLIENT_CERT {
            AuthConfig::ClientCert
        } else {
            AuthConfig::Basic {
                username: cfg.username.clone(),
                password: cfg.password.clone(),
            }
        };

        let mut scfg = ServerConfig::new(cfg.active_net().chain_params());
        scfg.auth = auth;
        scfg.tls = tls_cfg;
        scfg.max_post_clients = cfg.legacy_rpc_max_clients;
        scfg.max_websocket_clients = cfg.legacy_rpc_max_websockets;
        scfg.version = VersionInfo {
            major: version::MAJOR,
            minor: version::MINOR,
            patch: version::PATCH,
            prerelease: version::PRE_RELEASE.to_string(),
            build_metadata: version::normalized_build_metadata(),
        };
        scfg.mixing_enabled = cfg.mixing_enabled;
        scfg.mix_account = cfg.mixed_account_name.clone();
        scfg.mix_branch = cfg.mixed_branch;
        scfg.mix_change_account = cfg.change_account.clone();
        scfg.ticket_split_account = cfg.ticket_split_account.clone();
        scfg.vsp_host = cfg.vsp_opts.url.clone();
        scfg.vsp_pubkey = cfg.vsp_opts.pub_key.clone();
        scfg.loggers = Some(Arc::new(DaemonRpcLoggers::new(log_backend)));

        let server = Server::start(ctx.clone(), scfg, wallet_source, listeners)?;
        for addr in server.listen_addrs() {
            let addr_str = addr.to_string();
            log.info(&format!("JSON-RPC server listening on {addr_str}"));
            pipe_tx.notify_jsonrpc_listener(&addr_str);
        }

        let stop_rx = server.request_process_shutdown().clone();
        let shutdown_clone = shutdown.clone();
        let _ = thread::Builder::new()
            .name("jsonrpc-stop-watch".to_string())
            .spawn(move || {
                while stop_rx.recv().is_ok() {
                    shutdown_clone.request_shutdown();
                }
            });

        jsonrpc_server = Some(server);
    }

    jsonrpc_server.ok_or_else(|| "no suitable RPC services can be started".to_string())
}

/// Splits normalized `host:port` addresses into IPv4 and IPv6 lists, binding
/// all IPv4 listeners first and IPv6 listeners second (`rpcserver.go:455-512`).
///
/// Invalid addresses or bind failures log a warning and are skipped (no DNS
/// resolution is performed so hostnames cannot leak outside Tor).
pub(crate) fn make_tcp_listeners(
    normalized_addrs: &[String],
    log: &SubsystemLogger,
) -> Vec<TcpListener> {
    let mut ipv4_addrs: Vec<SocketAddr> = Vec::new();
    let mut ipv6_addrs: Vec<SocketAddr> = Vec::new();

    for raw in normalized_addrs {
        let Ok((host, port_str)) = split_host_port(raw) else {
            log.error(&format!("`{raw}` is not a normalized listener address"));
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            log.error(&format!("`{raw}` is not a normalized listener address"));
            continue;
        };

        if host.is_empty() {
            ipv4_addrs.push(SocketAddr::from(([0, 0, 0, 0], port)));
            ipv6_addrs.push(SocketAddr::from(([0u16; 8], port)));
            continue;
        }

        // Strip any IPv6 zone suffix before parsing as an IP literal.
        let host_no_zone = host.split('%').next().unwrap_or(host);
        match host_no_zone.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => ipv4_addrs.push(SocketAddr::from((v4, port))),
            Ok(IpAddr::V6(v6)) => ipv6_addrs.push(SocketAddr::from((v6, port))),
            Err(_) => {
                log.warn(&format!("`{host_no_zone}` is not a valid IP address"));
            }
        }
    }

    let mut listeners = Vec::with_capacity(ipv4_addrs.len().saturating_add(ipv6_addrs.len()));
    for sa in ipv4_addrs.into_iter().chain(ipv6_addrs) {
        match TcpListener::bind(sa) {
            Ok(lis) => listeners.push(lis),
            Err(err) => {
                log.warn(&format!("Can't listen on {sa}: {err}"));
            }
        }
    }
    listeners
}
