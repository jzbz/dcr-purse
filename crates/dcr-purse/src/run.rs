// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Daemon startup, creation dispatch, prompt unlocking, and reverse-order
//! graceful teardown (`dcrwallet.go:run`, `startPromptPass`, spec 21 §5).

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use dcroxide_wire::CurrencyNet;
use purse_config::socks::{SocksProxy, build_dial_fn};
use purse_config::{
    Config, ConfigEnv, CreateTempAction, FileLoggingSpec, INSECURE_PUB_PASSPHRASE, LoadOutcome,
    LoadedConfig, SIMULATION_PASSPHRASE, load_config, version,
};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::Kind;
use purse_grpc::GrpcServer;
use purse_ipc::PipeTx;
use purse_jsonrpc::{BackendKind, Server};
use purse_loader::{
    Loader, check_create_dir, create_simulation_wallet, create_wallet, create_watching_only_wallet,
    network_dir,
};
use purse_logging::{LogBackend, SubsystemLogger};
use purse_prompt::{PromptIo, pass_prompt};
use purse_ticketbuyer::{Config as TicketBuyerConfig, TB};
use purse_wallet::{OfflineNetworkBackend, VspClient, VspClientConfig, VspPolicy, Wallet};
use zeroize::Zeroizing;

use crate::rpcsetup::{DaemonWalletSource, start_rpc_servers};
use crate::signal::ShutdownController;
use crate::sync::{spawn_rpc_sync_loop, spawn_spv_sync_loop};

/// Runs the `dcr-purse` CLI with the given argv slice (including `argv[0]`)
/// and returns the process exit code (`0` on success/graceful shutdown, `1`
/// on error).
#[must_use]
pub fn run_cli(args: &[String]) -> i32 {
    let log_backend = Arc::clone(purse_logging::global());
    let dcrw_log = log_backend.logger("DCRW");
    let shutdown = ShutdownController::install(dcrw_log.clone());

    let code = run_inner(args, &log_backend, &dcrw_log, &shutdown);

    // Always restore terminal echo on exit (OQ5 (a)) and release any held
    // Windows console close/logoff/shutdown handler.
    purse_prompt::restore_terminal_echo();
    ShutdownController::notify_teardown_complete();
    code
}

/// RAII guard for step D1 (`CloseLogRotator`) in reverse teardown order.
struct LogRotatorGuard {
    backend: Arc<LogBackend>,
    active: bool,
}

impl Drop for LogRotatorGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.backend.close_log_rotator();
        }
    }
}

/// RAII guard stopping VSP background clients before wallet unload on every exit path.
struct StopVspGuard {
    loader: Arc<Loader>,
}

impl Drop for StopVspGuard {
    fn drop(&mut self) {
        if let Some(w) = self.loader.loaded_wallet() {
            w.stop_vsp_clients();
        }
    }
}

/// RAII guard cancelling and joining background sync/ticketbuyer threads on
/// every exit path before RPC shutdown and wallet unload.
struct BackgroundTasksGuard {
    cancel: Option<purse_ctx::Cancel>,
    tb_handle: Option<thread::JoinHandle<()>>,
    sync_handle: Option<thread::JoinHandle<()>>,
}

impl Drop for BackgroundTasksGuard {
    fn drop(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        if let Some(h) = self.tb_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.sync_handle.take() {
            let _ = h.join();
        }
    }
}

/// RAII guard for step D2 (`loader.UnloadWallet`) in reverse teardown order.
struct UnloadWalletGuard {
    loader: Arc<Loader>,
    log: SubsystemLogger,
}

impl Drop for UnloadWalletGuard {
    fn drop(&mut self) {
        match self.loader.unload_wallet() {
            Ok(()) => self.log.info("Closed wallet"),
            Err(err) if err.is_kind(Kind::Invalid) => {}
            Err(err) => self.log.error(&format!("Failed to close wallet: {err}")),
        }
    }
}

/// RAII guard for gRPC server shutdown (`dcrwallet.go:395-399`, spec 19 §7.6).
struct StopGrpcGuard {
    server: Option<GrpcServer>,
    log: SubsystemLogger,
}

impl Drop for StopGrpcGuard {
    fn drop(&mut self) {
        if let Some(mut srv) = self.server.take() {
            self.log.warn("Stopping gRPC server...");
            srv.shutdown();
            self.log.info("gRPC server shutdown");
        }
    }
}

/// RAII guard for step D5 (`jsonRPCServer.Stop`) in reverse teardown order.
struct StopJsonRpcGuard {
    server: Option<Server>,
    log: SubsystemLogger,
}

impl Drop for StopJsonRpcGuard {
    fn drop(&mut self) {
        if let Some(srv) = self.server.take() {
            self.log.warn("Stopping JSON-RPC server...");
            srv.stop();
            self.log.info("JSON-RPC server shutdown");
        }
    }
}

fn run_inner(
    args: &[String],
    log_backend: &Arc<LogBackend>,
    dcrw_log: &SubsystemLogger,
    shutdown: &ShutdownController,
) -> i32 {
    let (argv0, rest) = args
        .split_first()
        .map_or(("dcr-purse".to_string(), Vec::new()), |(first, tail)| {
            (first.clone(), tail.to_vec())
        });
    let env = ConfigEnv::system(argv0, rest);
    let outcome = load_config(&env);

    let loaded = match outcome {
        LoadOutcome::ShowHelp(bytes) => {
            let _ = io::stdout().write_all(&bytes);
            let _ = io::stdout().flush();
            return 0;
        }
        LoadOutcome::ShowVersion(line) => {
            println!("{line}");
            return 0;
        }
        LoadOutcome::ShowSubsystems { line, file_logging } => {
            if let Some(spec) = file_logging {
                let _ = init_log_file(log_backend, &spec);
                let _ = log_backend.close_log_rotator();
            }
            println!("{line}");
            return 0;
        }
        LoadOutcome::Error(err) => {
            if let Some(ref spec) = err.file_logging {
                let _ = init_log_file(log_backend, spec);
            }
            if let Some(ref log_msg) = err.log_error {
                dcrw_log.error(log_msg);
            }
            if !err.stderr.is_empty() {
                let _ = io::stderr().write_all(err.stderr.as_bytes());
                let _ = io::stderr().flush();
            }
            if err.file_logging.is_some() {
                let _ = log_backend.close_log_rotator();
            }
            return err.exit_code;
        }
        LoadOutcome::CreateWallet(loaded) => {
            return run_create_wallet(*loaded, log_backend, shutdown);
        }
        LoadOutcome::CreateWatchingOnly(loaded) => {
            return run_create_watching_only(*loaded, log_backend);
        }
        LoadOutcome::Ready(loaded) => *loaded,
    };

    // Initialize logging and rotator (teardown step D1).
    log_backend.apply_levels(&loaded.subsystem_levels);
    let mut rotator_guard = LogRotatorGuard {
        backend: Arc::clone(log_backend),
        active: false,
    };
    if let Some(ref spec) = loaded.file_logging {
        if let Err(err) = init_log_file(log_backend, spec) {
            let _ = writeln!(io::stderr(), "Failed to initialize log rotator: {err}");
            return 1;
        }
        rotator_guard.active = true;
    }

    for warn in &loaded.warnings {
        dcrw_log.warn(warn);
    }

    let cfg = loaded.config;
    let ctx = shutdown.ctx();

    // Ensure network directory exists before --createtemp or wallet open.
    let net_dir = PathBuf::from(&loaded.net_dir);
    if let Err(err) = check_create_dir(&net_dir) {
        dcrw_log.error(&err.to_string());
        return 1;
    }

    // Handle --createtemp creation if wallet does not exist yet.
    if loaded.create_temp_action == CreateTempAction::CreateNew
        && let Err(err) = create_simulation_wallet(&cfg, &mut io::stdout())
    {
        let _ = writeln!(io::stderr(), "Unable to create simulation wallet: {err}");
        return 1;
    }

    // Startup version banner (ADR-0005 addendum 2026-11-19).
    dcrw_log.info(&version::format_startup_version());
    if cfg.no_file_logging {
        dcrw_log.info("File logging disabled");
    }

    // Start parent-process IPC pipes (spec 21 §5.6, OQ8 (a)).
    if let Some(rx_fd) = cfg.pipe_rx {
        let shutdown_rx = shutdown.clone();
        purse_ipc::start_pipe_rx(
            rx_fd,
            dcrw_log.clone(),
            Box::new(move || shutdown_rx.request_shutdown()),
        );
    }
    let pipe_tx = PipeTx::start(
        cfg.pipe_tx,
        cfg.rpc_listener_events,
        cfg.issue_client_cert,
        dcrw_log.clone(),
    );

    // Phase 8 OQ4 (a): accept Go profiling flags in loadConfig, warn, continue.
    if !cfg.profile.is_empty() {
        dcrw_log.warn("HTTP pprof profiling (--profile) is not built into dcr-purse; ignoring");
    }
    if !cfg.cpu_profile.is_empty() {
        dcrw_log.warn("Go CPU profiling (--cpuprofile) is not built into dcr-purse; ignoring");
    }
    if !cfg.mem_profile.is_empty() {
        dcrw_log.warn("Go memory profiling (--memprofile) is not built into dcr-purse; ignoring");
    }
    // ADR-0010 D8: mixing roots are solved in process via `purse-mixsolver`.
    if cfg.mixing_enabled && cfg.cspp_solver.explicitly_set() {
        dcrw_log.warn("--csppsolver is ignored: mixing roots are solved in process");
    }

    if ctx.is_done() {
        return 0;
    }

    // Construct Loader + RAII UnloadWalletGuard (teardown step D2).
    // Attach wallet subsystem loggers and optional SOCKS5/Tor dialer directly
    // on Loader so every initial and reopened wallet (including across
    // CloseWallet -> OpenWallet) inherits them before being published.
    let mut loader_builder = Loader::from_daemon_config(&cfg, net_dir.clone())
        .with_logger(log_backend.logger("LODR"))
        .with_wallet_loggers(
            Some(log_backend.logger("WLLT")),
            Some(log_backend.logger("VSPC")),
            Some(log_backend.logger("MIXC")),
        );
    if !cfg.proxy.is_empty() {
        let circuit_limit = u32::try_from(cfg.circuit_limit.max(0)).unwrap_or(0);
        let dial_fn = build_dial_fn(Some(SocksProxy {
            addr: cfg.proxy.clone(),
            username: cfg.proxy_user.clone(),
            password: cfg.proxy_pass.clone(),
            tor_isolation: cfg.tor_isolation,
            circuit_limit,
        }));
        loader_builder = loader_builder.with_dialer(dial_fn);
    }
    let loader = Arc::new(loader_builder);
    let _unload_guard = UnloadWalletGuard {
        loader: Arc::clone(&loader),
        log: dcrw_log.clone(),
    };
    let _vsp_guard = StopVspGuard {
        loader: Arc::clone(&loader),
    };

    // Open wallet on startup unless --noinitialload is set.
    let mut loaded_wallet: Option<Arc<Wallet>> = None;
    let mut captured_pass: Option<Zeroizing<Vec<u8>>> = None;
    let mut vsp_client: Option<Arc<VspClient>> = None;
    let mut tb_cfg_opt: Option<TicketBuyerConfig> = None;
    if !cfg.no_initial_load {
        let wallet_pass = if cfg.prompt_public_pass {
            match prompt_pass_cancellable(&ctx, "Enter public wallet passphrase", false) {
                Ok(p) => p,
                Err(_) if ctx.is_done() => return 0,
                Err(_) => Zeroizing::new(Vec::new()),
            }
        } else {
            Zeroizing::new(cfg.wallet_pass.as_bytes().to_vec())
        };

        if ctx.is_done() {
            return 0;
        }

        let w = match open_wallet_cancellable(&ctx, &loader, wallet_pass, &cfg, dcrw_log) {
            Ok(w) => w,
            Err(OpenOutcome::Canceled) => return 0,
            Err(OpenOutcome::Failed) => return 1,
        };

        if !cfg.pass.is_empty() {
            let priv_pass = Zeroizing::new(cfg.pass.as_bytes().to_vec());
            if let Err(_err) = w.unlock(&priv_pass, None) {
                dcrw_log.error("Incorrect passphrase in pass config setting.");
                return 1;
            }
            captured_pass = Some(priv_pass);
        } else {
            captured_pass = start_prompt_pass(&ctx, &w, &cfg, dcrw_log);
        }

        // Configure VSP client and optionally resume managed tickets (`--vsp.sync`).
        if !cfg.vsp_opts.url.is_empty() {
            let purchase_name = if cfg.purchase_account.is_empty() {
                "default"
            } else {
                cfg.purchase_account.as_str()
            };
            let change_name = if cfg.change_account.is_empty() && !cfg.mixing_enabled {
                dcrw_log.warn("No change account specified; using purchase account for VSP change");
                purchase_name
            } else {
                cfg.change_account.as_str()
            };
            let change_acct = match w.account_number(change_name.as_bytes()) {
                Ok(n) => n,
                Err(err) => {
                    dcrw_log.error(&format!(
                        "Unable to resolve change account {change_name:?}: {err}"
                    ));
                    return 1;
                }
            };
            let purchase_acct = match w.account_number(purchase_name.as_bytes()) {
                Ok(n) => n,
                Err(err) => {
                    dcrw_log.error(&format!(
                        "Unable to resolve purchase account {purchase_name}: {err}"
                    ));
                    return 1;
                }
            };

            let vsp_cfg = VspClientConfig {
                url: cfg.vsp_opts.url.clone(),
                pub_key: cfg.vsp_opts.pub_key.clone(),
                policy: VspPolicy {
                    max_fee: w.vsp_max_fee(),
                    fee_acct: purchase_acct,
                    change_acct,
                },
            };
            let client = match w.vsp(vsp_cfg) {
                Ok(c) => c,
                Err(err) => {
                    dcrw_log.error(&format!("Unable to create VSP client: {err}"));
                    return 1;
                }
            };

            if cfg.vsp_opts.sync {
                let tickets = match w.processed_tickets() {
                    Ok(t) => t,
                    Err(err) => {
                        dcrw_log.error(&format!("Getting VSP tickets failed: {err}"));
                        Vec::new()
                    }
                };
                if let Err(err) = client.process_managed_tickets(&ctx, tickets) {
                    dcrw_log.error(&format!("Adding tickets to VSP client failed: {err}"));
                }
            }

            vsp_client = Some(client);
        }

        // Validate ticketbuyer accounts and mixing constraints BEFORE binding
        // RPC listeners, emitting --pipetx events, or spawning chain sync
        // (`dcrwallet.go:289-366`).
        if cfg.enable_ticket_buyer || cfg.mix_change {
            let mut purchase_acct = 0u32;
            let mut voting_acct = 0u32;
            let mut mixed_acct = 0u32;
            let mut change_acct = 0u32;
            let mut ticket_split_acct = 0u32;

            let mut lookup_err: Option<(&'static str, String)> = None;
            let mut lookup = |flag: &'static str, name: &str| -> u32 {
                if lookup_err.is_some() {
                    return 0;
                }
                match w.account_number(name.as_bytes()) {
                    Ok(n) => n,
                    Err(_) => {
                        lookup_err = Some((flag, name.to_string()));
                        0
                    }
                }
            };

            if cfg.enable_ticket_buyer {
                let purchase_name = if cfg.purchase_account.is_empty() {
                    "default"
                } else {
                    cfg.purchase_account.as_str()
                };
                purchase_acct = lookup("purchaseaccount", purchase_name);

                if cfg.mixing_enabled && cfg.tb_opts.voting_account.is_empty() {
                    dcrw_log.error("cannot run mixed ticketbuyer without --votingaccount");
                    return 1;
                }
                if !cfg.tb_opts.voting_account.is_empty() {
                    voting_acct = lookup("ticketbuyer.votingaccount", &cfg.tb_opts.voting_account);
                } else {
                    voting_acct = purchase_acct;
                }
                if !cfg.change_account.is_empty() {
                    change_acct = lookup("changeaccount", &cfg.change_account);
                } else {
                    change_acct = purchase_acct;
                }
            }
            if (cfg.enable_ticket_buyer && cfg.mixing_enabled) || cfg.mix_change {
                mixed_acct = lookup("mixedaccount", &cfg.mixed_account_name);
                change_acct = lookup("changeaccount", &cfg.change_account);
            }
            if cfg.enable_ticket_buyer && cfg.mixing_enabled {
                ticket_split_acct = lookup("ticketsplitaccount", &cfg.ticket_split_account);
            }

            if let Some((flag, name)) = lookup_err {
                dcrw_log.error(&format!("{flag}: account \"{name}\" does not exist"));
                return 1;
            }

            tb_cfg_opt = Some(TicketBuyerConfig {
                buy_tickets: cfg.enable_ticket_buyer,
                account: purchase_acct,
                voting_account: voting_acct,
                maintain: Amount(cfg.tb_opts.balance_to_maintain_absolute),
                limit: i64::try_from(cfg.tb_opts.limit).unwrap_or(i64::MAX),
                mixing: cfg.mixing_enabled,
                mixed_account: mixed_acct,
                mixed_account_branch: cfg.mixed_branch,
                ticket_split_account: ticket_split_acct,
                change_account: change_acct,
                mix_change: cfg.mix_change,
                vsp: vsp_client.clone(),
            });
        }

        loaded_wallet = Some(w);
    }

    if ctx.is_done() {
        return 0;
    }

    // Start RPC servers + RAII shutdown guards (LIFO: JSON-RPC stops before gRPC, spec 19 §7.6).
    let backup_dir = net_dir.join("backups");
    let wallet_source = Arc::new(DaemonWalletSource::new(Arc::clone(&loader), backup_dir));
    let started_rpc = match start_rpc_servers(
        &ctx,
        &cfg,
        Arc::clone(&wallet_source),
        Arc::clone(log_backend),
        &pipe_tx,
        shutdown,
        dcrw_log,
    ) {
        Ok(srv) => srv,
        Err(err) => {
            dcrw_log.error(&format!("Unable to create RPC servers: {err}"));
            return 1;
        }
    };
    let _grpc_guard = StopGrpcGuard {
        server: started_rpc.grpc,
        log: dcrw_log.clone(),
    };
    let _rpc_guard = StopJsonRpcGuard {
        server: started_rpc.jsonrpc,
        log: dcrw_log.clone(),
    };

    // Start chain synchronization or attach OfflineNetworkBackend when loaded,
    // and start the automatic ticket buyer if enabled (`dcrwallet.go:289-366`).
    let (bg_ctx, bg_cancel) = ctx.with_cancel();
    let mut bg_guard = BackgroundTasksGuard {
        cancel: Some(bg_cancel),
        tb_handle: None,
        sync_handle: None,
    };
    if let Some(w) = loaded_wallet.take() {
        if ctx.is_done() {
            drop(w);
            return 0;
        }
        let w_for_tb = Arc::clone(&w);
        if cfg.offline {
            w.set_network_backend(Some(Arc::new(OfflineNetworkBackend)));
            wallet_source.set_backend_kind(BackendKind::Other);
            drop(w);
        } else if cfg.spv {
            match spawn_spv_sync_loop(
                bg_ctx.clone(),
                cfg.clone(),
                net_dir.clone(),
                w,
                Arc::clone(&wallet_source),
                log_backend.logger("PEER"),
                log_backend.logger("SYNC"),
                log_backend.logger("AMGR"),
            ) {
                Ok(h) => bg_guard.sync_handle = Some(h),
                Err(err) => {
                    dcrw_log.error(&err);
                    return 1;
                }
            }
        } else {
            match spawn_rpc_sync_loop(
                bg_ctx.clone(),
                cfg.clone(),
                w,
                Arc::clone(&wallet_source),
                dcrw_log.clone(),
                log_backend.logger("SYNC"),
            ) {
                Ok(h) => bg_guard.sync_handle = Some(h),
                Err(err) => {
                    dcrw_log.error(&err);
                    return 1;
                }
            }
        }

        if let Some(tb_cfg) = tb_cfg_opt.take() {
            let tb = TB::new(w_for_tb, tb_cfg).with_logger(Some(log_backend.logger("TKBY")));
            let tb_ctx = bg_ctx.clone();
            let tb_pass = captured_pass.take().unwrap_or_default();
            let tb_dcrw_log = dcrw_log.clone();
            dcrw_log.info("Starting auto transaction creator");
            match thread::Builder::new()
                .name("ticketbuyer".to_string())
                .spawn(move || {
                    if let Err(err) = tb.run(&tb_ctx, &tb_pass)
                        && !tb_ctx.is_done()
                    {
                        tb_dcrw_log.error(&format!("Transaction creator ended: {err}"));
                    }
                }) {
                Ok(h) => bg_guard.tb_handle = Some(h),
                Err(err) => {
                    dcrw_log.error(&format!("failed to spawn ticketbuyer thread: {err}"));
                    return 1;
                }
            }
        }
    }

    // Wait until shutdown is signaled via OS signal, JSON-RPC `stop`, or
    // `--piperx` EOF.
    let done = ctx.done_rx().unwrap_or_else(crossbeam_channel::never);
    let _ = done.recv();

    // Reverse teardown order via RAII guards:
    // 1. Drop `bg_guard` -> cancels `bg_ctx`, joins ticket buyer and sync loop.
    // 2. Drop `_rpc_guard` -> stops JSON-RPC server & waits for active calls.
    // 3. Drop `_grpc_guard` -> stops gRPC server.
    // 4. Drop `_vsp_guard` -> stops active VSP fee-payment background workers.
    // 5. Drop `_unload_guard` -> calls `loader.unload_wallet()` & closes store.
    // 6. Drop `rotator_guard` -> flushes and closes gzip log rotator.
    drop(bg_guard);
    drop(vsp_client);
    let _ = &rotator_guard;
    if shutdown.is_requested() || ctx.is_done() {
        0
    } else {
        1
    }
}

fn run_create_wallet(
    loaded: LoadedConfig,
    log_backend: &Arc<LogBackend>,
    shutdown: &ShutdownController,
) -> i32 {
    log_backend.apply_levels(&loaded.subsystem_levels);
    let mut rotator_guard = LogRotatorGuard {
        backend: Arc::clone(log_backend),
        active: false,
    };
    if let Some(ref spec) = loaded.file_logging
        && init_log_file(log_backend, spec).is_ok()
    {
        rotator_guard.active = true;
    }

    let cfg = loaded.config;
    let params = loaded.active_net.chain_params();
    let net_dir = network_dir(Path::new(&cfg.app_data_dir.value), &params);
    if let Err(err) = check_create_dir(&net_dir) {
        let _ = writeln!(io::stderr(), "{err}");
        return 1;
    }

    let ctx = shutdown.ctx();
    let mut prompt_io = PromptIo::stdio();
    let res = create_wallet(&ctx, &cfg, &mut prompt_io);
    let _ = &rotator_guard;
    match res {
        Ok(()) => 0,
        Err(err) => {
            // OQ5 (a): exit 1 on both error and cancelled --create.
            let _ = writeln!(io::stderr(), "Unable to create wallet: {err}");
            1
        }
    }
}

fn run_create_watching_only(loaded: LoadedConfig, log_backend: &Arc<LogBackend>) -> i32 {
    log_backend.apply_levels(&loaded.subsystem_levels);
    let mut rotator_guard = LogRotatorGuard {
        backend: Arc::clone(log_backend),
        active: false,
    };
    if let Some(ref spec) = loaded.file_logging
        && init_log_file(log_backend, spec).is_ok()
    {
        rotator_guard.active = true;
    }

    let cfg = loaded.config;
    let params = loaded.active_net.chain_params();
    let net_dir = network_dir(Path::new(&cfg.app_data_dir.value), &params);
    if let Err(err) = check_create_dir(&net_dir) {
        let _ = writeln!(io::stderr(), "{err}");
        return 1;
    }

    let mut prompt_io = PromptIo::stdio();
    let res = create_watching_only_wallet(&cfg, &mut prompt_io);
    let _ = &rotator_guard;
    match res {
        Ok(()) => 0,
        Err(err) => {
            let _ = writeln!(io::stderr(), "Unable to create watching only wallet: {err}");
            1
        }
    }
}

fn init_log_file(backend: &LogBackend, spec: &FileLoggingSpec) -> io::Result<()> {
    backend.init_log_rotator(&spec.log_file, spec.size_kib)
}

enum OpenOutcome {
    Canceled,
    Failed,
}

fn open_wallet_cancellable(
    ctx: &Ctx,
    loader: &Arc<Loader>,
    wallet_pass: Zeroizing<Vec<u8>>,
    cfg: &Config,
    log: &SubsystemLogger,
) -> Result<Arc<Wallet>, OpenOutcome> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let loader_bg = Arc::clone(loader);
    let default_wallet_pass = cfg.wallet_pass == INSECURE_PUB_PASSPHRASE;
    let log_bg = log.clone();

    let _ = thread::Builder::new()
        .name("wallet-open".to_string())
        .spawn(move || {
            let res = loader_bg.open_existing_wallet(&wallet_pass);
            drop(wallet_pass);
            if let Err(ref err) = res {
                log_bg.error(&format!("Failed to open wallet: {err}"));
                if err.is_kind(Kind::Passphrase) && default_wallet_pass {
                    log_bg.info(
                        "Configure public passphrase with walletpass or promptpublicpass options.",
                    );
                }
            }
            let _ = tx.send(res);
        });

    let done = ctx.done_rx().unwrap_or_else(crossbeam_channel::never);
    crossbeam_channel::select! {
        recv(done) -> _ => Err(OpenOutcome::Canceled),
        recv(rx) -> msg => match msg {
            Ok(Ok(w)) => Ok(w),
            _ => Err(OpenOutcome::Failed),
        }
    }
}

fn prompt_pass_cancellable(
    ctx: &Ctx,
    prefix: &str,
    confirm: bool,
) -> Result<Zeroizing<Vec<u8>>, ()> {
    let _ = io::stdout().flush();
    let (tx, rx) = crossbeam_channel::bounded(1);
    let prefix = prefix.to_string();
    let _ = thread::Builder::new()
        .name("pass-prompt".to_string())
        .spawn(move || {
            let mut prompt_io = PromptIo::stdio();
            let res = pass_prompt(&mut prompt_io, &prefix, confirm);
            let _ = tx.send(res);
        });

    let done = ctx.done_rx().unwrap_or_else(crossbeam_channel::never);
    crossbeam_channel::select! {
        recv(done) -> _ => Err(()),
        recv(rx) -> msg => match msg {
            Ok(Ok(pass)) => Ok(pass),
            _ => Err(()),
        }
    }
}

/// Prompts for the wallet's private passphrase on startup if `--promptpass` is
/// set, `--enableticketbuyer` is enabled, or the wallet needs initial account
/// discovery (`dcrwallet.go:468-529`).
fn start_prompt_pass(
    ctx: &Ctx,
    w: &Wallet,
    cfg: &Config,
    log: &SubsystemLogger,
) -> Option<Zeroizing<Vec<u8>>> {
    let mut should_prompt = cfg.prompt_pass;

    if w.watching_only() {
        return None;
    }

    match w.needs_accounts_sync() {
        Ok(true) => {
            println!("*** ATTENTION ***");
            println!(
                "Since this is your first time running we need to sync accounts. Please enter"
            );
            println!("the private wallet passphrase. This will complete syncing of the wallet");
            println!(
                "accounts and then leave your wallet unlocked. You may relock wallet after by"
            );
            println!("calling 'walletlock' through the RPC.");
            println!("*****************");
            should_prompt = true;
        }
        Ok(false) => {}
        Err(err) => {
            log.error(&format!(
                "Error determining whether an accounts sync is necessary: {err}"
            ));
        }
    }

    if cfg.enable_ticket_buyer {
        should_prompt = true;
    }

    if !should_prompt {
        return None;
    }

    loop {
        if ctx.is_done() {
            return None;
        }
        if w.chain_params().net == CurrencyNet::SIM_NET
            && w.unlock(SIMULATION_PASSPHRASE.as_bytes(), None).is_ok()
        {
            return Some(Zeroizing::new(SIMULATION_PASSPHRASE.as_bytes().to_vec()));
        }

        let Ok(passphrase) = prompt_pass_cancellable(ctx, "Enter private passphrase", false) else {
            return None;
        };

        if w.unlock(&passphrase, None).is_ok() {
            return Some(passphrase);
        }
        println!("Incorrect password entered. Please try again.");
    }
}
