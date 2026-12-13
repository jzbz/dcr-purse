// Copyright (c) 2015-2018 The btcsuite developers
// Copyright (c) 2017-2024 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Port of dcrwallet's `internal/loader/loader.go`.

use std::fs;
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dcroxide_chaincfg::Params;
use purse_config::Config as DaemonConfig;
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_logging::SubsystemLogger;
use purse_snacl::Limits;
use purse_store::{STORE_FILE_NAME, Store};
use purse_wallet::{
    Config as WalletConfig, Ctx, NetworkBackend, ProcessRandom, Wallet, create, create_watch_only,
};

/// Custom TCP dialer callback (matches `purse_vsp::DialFn` / `purse_config`).
pub type DialFn = Arc<dyn Fn(&Ctx, &str) -> io::Result<TcpStream> + Send + Sync>;

/// Callback invoked once when the [`Loader`] creates or opens a wallet.
type LoadedCallback = Box<dyn FnOnce(Arc<Wallet>) + Send>;

struct LoaderState {
    callbacks: Vec<LoadedCallback>,
    wallet: Option<Arc<Wallet>>,
    store: Option<Arc<Store>>,
}

/// Builds a [`purse_wallet::Config`] from a validated [`purse_config::Config`].
///
/// Passes every wallet-level option (including `mix_split_limit`, fixing Go
/// quirk 36 per Phase 8 OQ6 (a)).
#[must_use]
pub fn wallet_config_from_daemon_config(cfg: &DaemonConfig) -> WalletConfig {
    WalletConfig {
        gap_limit: cfg.gap_limit,
        account_gap_limit: cfg.account_gap_limit,
        relay_fee: Amount(cfg.relay_fee),
        allow_high_fees: cfg.allow_high_fees,
        watch_last: cfg.watch_last,
        disable_coin_type_upgrades: cfg.disable_coin_type_upgrades,
        voting_enabled: cfg.enable_voting,
        mixing_enabled: cfg.mixing_enabled,
        manual_tickets: cfg.manual_tickets,
        vsp_max_fee: Amount(cfg.vsp_opts.max_fee),
        mix_split_limit: cfg.mix_split_limit,
    }
}

/// Thread-safe wallet loader managing creation, opening, unloading, and
/// post-load callbacks for RPC servers and sync loops (Go's `loader.Loader`).
pub struct Loader {
    params: Params,
    db_dir_path: PathBuf,
    wallet_cfg: WalletConfig,
    limits: Limits,
    logger: Option<SubsystemLogger>,
    dialer: Option<DialFn>,
    wallet_logger: Option<SubsystemLogger>,
    vsp_logger: Option<SubsystemLogger>,
    mixc_logger: Option<SubsystemLogger>,
    state: Mutex<LoaderState>,
}

impl Loader {
    /// Constructs a new [`Loader`] targeting `db_dir_path` (`<appdata>/<net>`).
    #[must_use]
    pub fn new(params: Params, db_dir_path: PathBuf, wallet_cfg: WalletConfig) -> Self {
        Self {
            params,
            db_dir_path,
            wallet_cfg,
            limits: Limits::default(),
            logger: None,
            dialer: None,
            wallet_logger: None,
            vsp_logger: None,
            mixc_logger: None,
            state: Mutex::new(LoaderState {
                callbacks: Vec::new(),
                wallet: None,
                store: None,
            }),
        }
    }

    /// Constructs a new [`Loader`] from a validated daemon [`DaemonConfig`].
    #[must_use]
    pub fn from_daemon_config(cfg: &DaemonConfig, db_dir_path: PathBuf) -> Self {
        Self::new(
            cfg.active_net().chain_params(),
            db_dir_path,
            wallet_config_from_daemon_config(cfg),
        )
    }

    /// Attaches the `LODR` subsystem logger.
    #[must_use]
    pub fn with_logger(mut self, logger: SubsystemLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    /// Attaches a custom TCP dialer (e.g. `--proxy` SOCKS5/Tor) applied to
    /// every wallet opened or created by this loader before it is published.
    #[must_use]
    pub fn with_dialer(mut self, dialer: DialFn) -> Self {
        self.dialer = Some(dialer);
        self
    }

    /// Attaches subsystem loggers (`WLLT`, `VSPC`, `MIXC`) applied to every
    /// wallet opened or created by this loader before it is published.
    #[must_use]
    pub fn with_wallet_loggers(
        mut self,
        wallet: Option<SubsystemLogger>,
        vsp: Option<SubsystemLogger>,
        mixc: Option<SubsystemLogger>,
    ) -> Self {
        self.wallet_logger = wallet;
        self.vsp_logger = vsp;
        self.mixc_logger = mixc;
        self
    }

    /// Overrides scrypt parameter limits (e.g. in tests).
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the loader's network database directory (`<appdata>/<net>`).
    #[must_use]
    pub fn db_dir_path(&self) -> &Path {
        &self.db_dir_path
    }

    /// Returns the full path to the wallet store file
    /// (`<appdata>/<net>/wallet.redb`).
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.db_dir_path.join(STORE_FILE_NAME)
    }

    /// Returns whether the wallet store file exists on disk (Go's
    /// `Loader.WalletExists`).
    ///
    /// # Errors
    ///
    /// Wrapped in `loader.WalletExists` on unexpected I/O failure.
    pub fn wallet_exists(&self) -> Result<bool, AnyError> {
        const OP: Op = Op::new("loader.WalletExists");
        file_exists(&self.db_path()).map_err(|err| e!(OP, Kind::Io, err.to_string()).into())
    }

    /// Registers `f` to run once a wallet is loaded (Go's
    /// `Loader.RunAfterLoad`).
    ///
    /// If a wallet is already loaded, `f` executes immediately on the calling
    /// thread without holding the loader lock. Otherwise `f` runs in
    /// registration order when a wallet is created or opened.
    pub fn run_after_load(&self, f: impl FnOnce(Arc<Wallet>) + Send + 'static) {
        let existing = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref w) = guard.wallet {
                Some(Arc::clone(w))
            } else {
                guard.callbacks.push(Box::new(f));
                return;
            }
        };
        if let Some(w) = existing {
            f(w);
        }
    }

    /// Returns the currently loaded wallet, if any (Go's
    /// `Loader.LoadedWallet`).
    #[must_use]
    pub fn loaded_wallet(&self) -> Option<Arc<Wallet>> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.wallet.as_ref().map(Arc::clone)
    }

    /// Returns the network backend installed on the loaded wallet, if any (Go's
    /// `Loader.NetworkBackend`).
    #[must_use]
    pub fn network_backend(&self) -> Option<Arc<dyn NetworkBackend>> {
        let w = self.loaded_wallet()?;
        w.network_backend().ok()
    }

    /// Creates a new watching-only wallet from an extended public key string
    /// and public passphrase, opens it, and runs registered load callbacks
    /// (Go's `Loader.CreateWatchingOnlyWallet`).
    ///
    /// # Errors
    ///
    /// Wrapped in `loader.CreateWatchingOnlyWallet`. Removes any newly created
    /// database file on failure.
    pub fn create_watching_only_wallet(
        &self,
        extended_pub_key: &str,
        pub_pass: &[u8],
    ) -> Result<Arc<Wallet>, AnyError> {
        const OP: Op = Op::new("loader.CreateWatchingOnlyWallet");

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.wallet.is_some() {
            return Err(e!(OP, Kind::Exist, "wallet already loaded").into());
        }

        ensure_db_dir(&self.db_dir_path, OP, true)?;
        let db_path = self.db_path();
        if file_exists(&db_path).map_err(|err| AnyError::from(e!(OP, Kind::Io, err.to_string())))? {
            return Err(e!(OP, Kind::Exist, "wallet already exists").into());
        }

        let store = Store::create(&db_path)
            .map_err(|err| AnyError::from(e!(OP, AnyError::from(err.to_purse_error()))))?;
        let mut rng = ProcessRandom;
        if let Err(err) = create_watch_only(
            &store,
            &self.params,
            extended_pub_key.as_bytes(),
            pub_pass,
            &mut rng,
            &self.limits,
        ) {
            drop(store);
            let _ = fs::remove_file(&db_path);
            return Err(e!(OP, err).into());
        }

        let store = Arc::new(store);
        let wallet = match Wallet::open(
            Arc::clone(&store),
            self.params.clone(),
            pub_pass,
            self.wallet_cfg,
            Box::new(ProcessRandom),
            self.limits,
        ) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                drop(store);
                let _ = fs::remove_file(&db_path);
                return Err(e!(OP, err).into());
            }
        };

        self.configure_wallet(&wallet);
        let callbacks = Self::record_loaded(&mut guard, Arc::clone(&wallet), store);
        drop(guard);
        run_callbacks(callbacks, &wallet);
        Ok(wallet)
    }

    /// Creates a new wallet from public/private passphrases and an optional
    /// seed, opens it, and runs registered load callbacks (Go's
    /// `Loader.CreateNewWallet`).
    ///
    /// Passes `mix_split_limit` through to [`Wallet::open`], fixing Go quirk 36
    /// (Phase 8 OQ6 (a)).
    ///
    /// # Errors
    ///
    /// Wrapped in `loader.CreateNewWallet`. Removes any newly created database
    /// file on failure.
    pub fn create_new_wallet(
        &self,
        pub_pass: &[u8],
        priv_pass: &[u8],
        seed: Option<&[u8]>,
    ) -> Result<Arc<Wallet>, AnyError> {
        const OP: Op = Op::new("loader.CreateNewWallet");

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.wallet.is_some() {
            return Err(e!(OP, Kind::Exist, "wallet already opened").into());
        }

        ensure_db_dir(&self.db_dir_path, OP, false)?;
        let db_path = self.db_path();
        if file_exists(&db_path).map_err(|err| AnyError::from(e!(OP, Kind::Io, err.to_string())))? {
            return Err(e!(OP, Kind::Exist, "wallet DB exists").into());
        }

        let store = Store::create(&db_path)
            .map_err(|err| AnyError::from(e!(OP, AnyError::from(err.to_purse_error()))))?;
        let mut rng = ProcessRandom;
        if let Err(err) = create(
            &store,
            &self.params,
            pub_pass,
            priv_pass,
            seed,
            &mut rng,
            &self.limits,
        ) {
            drop(store);
            let _ = fs::remove_file(&db_path);
            return Err(e!(OP, err).into());
        }

        let store = Arc::new(store);
        let wallet = match Wallet::open(
            Arc::clone(&store),
            self.params.clone(),
            pub_pass,
            self.wallet_cfg,
            Box::new(ProcessRandom),
            self.limits,
        ) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                drop(store);
                let _ = fs::remove_file(&db_path);
                return Err(e!(OP, err).into());
            }
        };

        self.configure_wallet(&wallet);
        let callbacks = Self::record_loaded(&mut guard, Arc::clone(&wallet), store);
        drop(guard);
        run_callbacks(callbacks, &wallet);
        Ok(wallet)
    }

    /// Opens an existing wallet at `<db_dir_path>/wallet.redb` using
    /// `pub_pass`, and runs registered load callbacks (Go's
    /// `Loader.OpenExistingWallet`).
    ///
    /// # Errors
    ///
    /// Wrapped in `loader.OpenExistingWallet`.
    pub fn open_existing_wallet(&self, pub_pass: &[u8]) -> Result<Arc<Wallet>, AnyError> {
        const OP: Op = Op::new("loader.OpenExistingWallet");

        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.wallet.is_some() {
                return Err(e!(OP, Kind::Exist, "wallet already opened").into());
            }
        }

        // Open the store without holding the loader mutex, matching Go's
        // unlock-around-OpenDB so blocking file locks do not stall queries.
        let db_path = self.db_path();
        let store = match Store::open(&db_path) {
            Ok(s) => Arc::new(s),
            Err(err) => {
                if let Some(ref log) = self.logger {
                    log.error(&format!("Failed to open database: {err}"));
                }
                return Err(e!(OP, AnyError::from(err.to_purse_error())).into());
            }
        };

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.wallet.is_some() {
            drop(guard);
            drop(store);
            return Err(e!(OP, Kind::Exist, "wallet already opened").into());
        }

        let wallet = match Wallet::open(
            Arc::clone(&store),
            self.params.clone(),
            pub_pass,
            self.wallet_cfg,
            Box::new(ProcessRandom),
            self.limits,
        ) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                drop(guard);
                drop(store);
                return Err(e!(OP, err).into());
            }
        };

        self.configure_wallet(&wallet);
        let callbacks = Self::record_loaded(&mut guard, Arc::clone(&wallet), store);
        drop(guard);
        run_callbacks(callbacks, &wallet);
        Ok(wallet)
    }

    /// Unloads the currently loaded wallet and closes its store (Go's
    /// `Loader.UnloadWallet`).
    ///
    /// Callers that wish to receive synchronous [`Store::close`] error
    /// reporting should drop any cloned `Arc<Wallet>` handles before calling
    /// `unload_wallet`; if external handles remain alive, the store closes
    /// when the last handle drops.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Invalid` (`wallet is unopened`) when no wallet is
    /// loaded, or wraps any `Store::close` failure in `loader.UnloadWallet`.
    pub fn unload_wallet(&self) -> Result<(), AnyError> {
        const OP: Op = Op::new("loader.UnloadWallet");

        let (wallet, store) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(w) = guard.wallet.take() else {
                return Err(e!(OP, Kind::Invalid, "wallet is unopened").into());
            };
            let s = guard.store.take();
            (w, s)
        };

        wallet.ntfn_server().close();
        drop(wallet);

        if let Some(store) = store
            && let Ok(owned) = Arc::try_unwrap(store)
        {
            owned
                .close()
                .map_err(|err| AnyError::from(e!(OP, AnyError::from(err.to_purse_error()))))?;
        }
        Ok(())
    }

    fn configure_wallet(&self, wallet: &Wallet) {
        if let Some(ref log) = self.wallet_logger {
            wallet.set_wallet_logger(Some(log.clone()));
        }
        if let Some(ref log) = self.vsp_logger {
            wallet.set_vsp_logger(Some(log.clone()));
        }
        if let Some(ref log) = self.mixc_logger {
            wallet.set_mixc_logger(log.clone());
        }
        if let Some(ref dialer) = self.dialer {
            wallet.set_dialer(Some(Arc::clone(dialer)));
        }
    }

    fn record_loaded(
        guard: &mut LoaderState,
        wallet: Arc<Wallet>,
        store: Arc<Store>,
    ) -> Vec<LoadedCallback> {
        guard.wallet = Some(wallet);
        guard.store = Some(store);
        std::mem::take(&mut guard.callbacks)
    }
}

fn run_callbacks(callbacks: Vec<LoadedCallback>, wallet: &Arc<Wallet>) {
    for cb in callbacks {
        cb(Arc::clone(wallet));
    }
}

fn ensure_db_dir(path: &Path, op: Op, invalid_kind_on_non_dir: bool) -> Result<(), AnyError> {
    match fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() {
                let msg = format!("{:?} is not a directory", path.to_string_lossy());
                if invalid_kind_on_non_dir {
                    return Err(e!(op, Kind::Invalid, msg).into());
                }
                return Err(e!(op, msg).into());
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create_dir_0700(path).map_err(|e_io| e!(op, Kind::Io, e_io.to_string()).into())
        }
        Err(err) => Err(e!(op, Kind::Io, err.to_string()).into()),
    }
}

pub(crate) fn create_dir_0700(path: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        b.mode(0o700);
    }
    b.create(path)
}

fn file_exists(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}
