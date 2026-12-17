// Copyright (c) 2017-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Core RPC chain synchronizer (`chain/sync.go` and `dcrwallet.go:rpcSyncLoop`,
//! Spec 15 §5.1–§5.9, Phase 6 OQ5/OQ6/OQ7/OQ9, ADR-0019 FB1).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{bounded, never, select};
use dcroxide_chainhash::Hash;
use dcroxide_stake::is_sstx;
use dcroxide_wire::{BlockHeader, CurrencyNet, MAX_BLOCK_HEADERS_PER_MSG, MsgTx};
use purse_chain::{BlockNode, SidechainForest, bad_checkpoint, cfilter_v2_header_commitment};
use purse_ctx::{CANCELED, Cancel, Ctx};
use purse_dcrd_client::{
    MixMessage, Rpc, block_connected, mix_message, relevant_tx_accepted, tspend, winning_tickets,
};
use purse_errors::{AnyError, Op, e};
use purse_store::BirthState;
use purse_wallet::{MissingCFilterProgress, NetworkBackend, RescanProgress, Wallet};
use purse_wsrpc::{Client, DialFn, DialOptions, Notifier, TlsOptions, dial};
use serde_json::value::RawValue;

use crate::addr::normalize_address;
use crate::callbacks::Callbacks;
use crate::hooks::{LogLevel, MixAcceptError, MixingHook, SyncLogger, VotingHook, ZERO_MIX_SOURCE};
use crate::semver::{REQUIRED_API_VERSION, Semver, semver_compatible};

/// Default fixed reconnect delay used by [`rpc_sync_loop`] (`dcrwallet.go:596`).
pub const DEFAULT_RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Default `waitRPCSync` poll interval when fewer than 100 blocks remain (`1 s`).
pub const DEFAULT_WAIT_POLL_SHORT: Duration = Duration::from_secs(1);

/// Default `waitRPCSync` poll interval when 100 or more blocks remain (`10 s`).
pub const DEFAULT_WAIT_POLL_LONG: Duration = Duration::from_secs(10);

/// Connection and security settings for dialing `dcrd` over WebSocket
/// (mirrors Go's `chain.RPCOptions`, Spec 15 §3.1, §5.1).
#[derive(Clone)]
pub struct RpcOptions {
    /// Target `host[:port]` address.
    pub address: String,
    /// Port appended when `address` omits one (`9109` / `19109` / `19556`).
    pub default_port: String,
    /// HTTP Basic auth username (empty disables Basic auth).
    pub user: String,
    /// HTTP Basic auth password.
    pub pass: String,
    /// Optional custom TCP dialer (e.g. SOCKS5 proxy).
    pub dial: Option<DialFn>,
    /// PEM-encoded CA or pinned self-signed `dcrd` certificate (required when
    /// `insecure == false` per Phase 6 OQ7 (a)).
    pub ca: Vec<u8>,
    /// Optional PEM-encoded mTLS client certificate (always honored when
    /// non-empty per Phase 6 OQ5 (a)).
    pub client_cert: Vec<u8>,
    /// Optional PEM-encoded mTLS client private key.
    pub client_key: Vec<u8>,
    /// Use plain `ws://` instead of `wss://` (`--noclienttls`).
    pub insecure: bool,
    /// Poll interval in `waitRPCSync` when `< 100` blocks remain (defaults to 1 s).
    pub wait_poll_short: Duration,
    /// Poll interval in `waitRPCSync` when `>= 100` blocks remain (defaults to 10 s).
    pub wait_poll_long: Duration,
}

impl Default for RpcOptions {
    fn default() -> Self {
        Self {
            address: String::new(),
            default_port: String::new(),
            user: String::new(),
            pass: String::new(),
            dial: None,
            ca: Vec::new(),
            client_cert: Vec::new(),
            client_key: Vec::new(),
            insecure: false,
            wait_poll_short: DEFAULT_WAIT_POLL_SHORT,
            wait_poll_long: DEFAULT_WAIT_POLL_LONG,
        }
    }
}

/// Single-use RPC chain synchronizer mirroring Go's `chain.Syncer`
/// (Spec 15 §3.1, §5.2–§5.7, §7).
pub struct Syncer {
    wallet_synced: AtomicBool,
    target_sync_height: AtomicI32,
    discover_accts: AtomicBool,
    run_started: AtomicBool,

    pub(crate) wallet: Arc<Wallet>,
    opts: RpcOptions,
    rpc: OnceLock<Rpc<Arc<Client>>>,

    sidechains: Mutex<SidechainForest>,
    callbacks: Mutex<Option<Callbacks>>,
    voting_hook: Mutex<Option<Arc<dyn VotingHook>>>,
    mixing_hook: Mutex<Option<Arc<dyn MixingHook>>>,
    logger: Mutex<Option<Arc<dyn SyncLogger>>>,

    pub(crate) done_ctx: Ctx,
    done_cancel: Mutex<Option<Cancel>>,
}

impl Syncer {
    /// Creates a new single-use [`Syncer`] for `wallet` and `opts`
    /// (`chain.NewSyncer`, `chain/sync.go:75-84`).
    ///
    /// Samples `!wallet.locked()` at construction time to decide whether
    /// account discovery runs on the first rescan point.
    #[must_use]
    pub fn new(wallet: Arc<Wallet>, opts: RpcOptions) -> Arc<Self> {
        let discover = !wallet.locked();
        let (done_ctx, done_cancel) = Ctx::background().with_cancel();
        Arc::new(Self {
            wallet_synced: AtomicBool::new(false),
            target_sync_height: AtomicI32::new(0),
            discover_accts: AtomicBool::new(discover),
            run_started: AtomicBool::new(false),
            wallet,
            opts,
            rpc: OnceLock::new(),
            sidechains: Mutex::new(SidechainForest::new()),
            callbacks: Mutex::new(None),
            voting_hook: Mutex::new(None),
            mixing_hook: Mutex::new(None),
            logger: Mutex::new(None),
            done_ctx,
            done_cancel: Mutex::new(Some(done_cancel)),
        })
    }

    /// Sets optional synchronous sync callbacks (must be called before [`Syncer::run`]).
    pub fn set_callbacks(&self, cb: Option<Callbacks>) {
        *self
            .callbacks
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cb;
    }

    /// Sets the optional voting hook (decided Phase 6 OQ9 (a)).
    pub fn set_voting_hook(&self, hook: Option<Arc<dyn VotingHook>>) {
        *self
            .voting_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Sets the optional mixing hook (decided Phase 6 OQ9 (a)).
    pub fn set_mixing_hook(&self, hook: Option<Arc<dyn MixingHook>>) {
        *self
            .mixing_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Sets an optional structured log sink for Spec 15 §8.3 `SYNC` log lines.
    pub fn set_logger(&self, logger: Option<Arc<dyn SyncLogger>>) {
        *self.logger.lock().unwrap_or_else(PoisonError::into_inner) = logger;
    }

    /// Disables account discovery if called before discovery executes
    /// (`chain/sync.go:117-119`).
    pub fn disable_discover_accounts(&self) {
        self.discover_accts.store(false, Ordering::Release);
    }

    /// Returns the active [`Rpc`] client once [`Syncer::run`] has dialed, or
    /// `None` before dial completes (`chain/sync.go:111-113`).
    #[must_use]
    pub fn rpc(&self) -> Option<&Rpc<Arc<Client>>> {
        self.rpc.get()
    }

    pub(crate) fn require_rpc(&self) -> Result<&Rpc<Arc<Client>>, AnyError> {
        self.rpc
            .get()
            .ok_or_else(|| AnyError::new("rpcsyncer: RPC client not connected"))
    }

    /// Returns `(synced, height)`: `target_sync_height` while unsynced, or the
    /// wallet's main-chain tip height once synced (`chain/sync.go:123-132`).
    #[must_use]
    pub fn synced_status(&self) -> (bool, i32) {
        let synced = self.wallet_synced.load(Ordering::Acquire);
        let height = if !synced {
            self.target_sync_height.load(Ordering::Acquire)
        } else {
            self.wallet.main_chain_tip().1
        };
        (synced, height)
    }

    fn log(&self, level: LogLevel, msg: impl AsRef<str>) {
        let logger = self
            .logger
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(l) = logger {
            l.log(level, msg.as_ref());
        }
    }

    fn callbacks_snapshot(&self) -> Option<Callbacks> {
        self.callbacks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn voting_hook(&self) -> Option<Arc<dyn VotingHook>> {
        self.voting_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn mixing_hook(&self) -> Option<Arc<dyn MixingHook>> {
        self.mixing_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn mark_synced(&self) {
        let swapped = self
            .wallet_synced
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if swapped
            && let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.synced
        {
            f(true);
        }
    }

    fn mark_unsynced(&self) {
        let swapped = self
            .wallet_synced
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if swapped
            && let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.synced
        {
            f(false);
        }
    }

    fn cb_missing_cfilters_started(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_missing_cfilters_started
        {
            f();
        }
    }

    fn cb_missing_cfilters_progress(&self, start: i32, end: i32) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_missing_cfilters_progress
        {
            f(start, end);
        }
    }

    fn cb_missing_cfilters_finished(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_missing_cfilters_finished
        {
            f();
        }
    }

    fn cb_headers_started(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_headers_started
        {
            f();
        }
    }

    fn cb_headers_progress(&self, added: i32, last_time: i64) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_headers_progress
        {
            f(added, last_time);
        }
    }

    fn cb_headers_finished(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.fetch_headers_finished
        {
            f();
        }
    }

    fn cb_discover_started(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.discover_addresses_started
        {
            f();
        }
    }

    fn cb_discover_finished(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.discover_addresses_finished
        {
            f();
        }
    }

    fn cb_rescan_started(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.rescan_started
        {
            f();
        }
    }

    fn cb_rescan_progress(&self, through: i32) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.rescan_progress
        {
            f(through);
        }
    }

    fn cb_rescan_finished(&self) {
        if let Some(cb) = self.callbacks_snapshot()
            && let Some(f) = cb.rescan_finished
        {
            f();
        }
    }

    fn finish_done(&self) {
        let cancel = self
            .done_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(c) = cancel {
            c.cancel();
        }
    }

    /// Runs the full RPC sync lifecycle until `ctx` is cancelled or an error
    /// occurs (`chain/sync.go:516-758`, Spec 15 §5.2, OQ5/OQ6/OQ7/OQ9).
    ///
    /// Single-use: a new [`Syncer`] must be created for each reconnect attempt.
    /// Any returned error is wrapped with `Op("rpcsyncer.Run")`.
    pub fn run(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        const OP: Op = Op::new("rpcsyncer.Run");
        if self.run_started.swap(true, Ordering::AcqRel) {
            return Err(e!(OP, "Syncer.Run may only be called once").into());
        }
        let res = self.run_inner(ctx);
        // Spec 15 §7.3 order 8: cancel every WrapContext child on exit.
        self.finish_done();
        res.map_err(|err| e!(OP, err).into())
    }

    fn run_inner(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let params = self.wallet.chain_params();
        let (ntfn_ctx, ntfn_cancel) = Ctx::background().with_cancel();

        // 1. Normalize address and construct WebSocket URL.
        let hostport = normalize_address(&self.opts.address, &self.opts.default_port)?;
        let url = if self.opts.insecure {
            format!("ws://{hostport}/ws")
        } else {
            format!("wss://{hostport}/ws")
        };

        // 2. Build wsrpc DialOptions (OQ2, OQ5, OQ7).
        // Hold a Weak<Syncer> in SyncNotifier to avoid an Arc cycle:
        // Syncer -> rpc (OnceLock<Rpc<Arc<Client>>>) -> ClientInner -> SyncNotifier -> Syncer.
        let notifier = Arc::new(SyncNotifier {
            syncer: Arc::downgrade(self),
            ctx: ntfn_ctx,
            connecting_blocks: AtomicBool::new(false),
        });
        let mut dial_opts = DialOptions::default()
            .with_notifier(notifier)
            .without_pong_deadline();
        if !self.opts.user.is_empty() {
            dial_opts = dial_opts.with_basic_auth(self.opts.user.clone(), self.opts.pass.clone());
        }
        if let Some(dial_fn) = &self.opts.dial {
            dial_opts = dial_opts.with_dial(Arc::clone(dial_fn));
        }
        if !self.opts.insecure {
            // OQ5 (a): honor ClientCert/ClientKey whenever non-empty; OQ7 (a): explicit CA required.
            let tls = TlsOptions {
                ca_pem: self.opts.ca.clone(),
                client_cert_pem: self.opts.client_cert.clone(),
                client_key_pem: self.opts.client_key.clone(),
            };
            dial_opts = dial_opts.with_tls(tls);
        }

        // 3. Dial dcrd websocket and store RPC wrapper.
        let ws_client = dial(ctx, &url, dial_opts)?;
        let rpc = Rpc::new(Arc::clone(&ws_client));
        let _ = self.rpc.set(rpc);

        // Execute post-dial steps inside a closure so teardown ALWAYS runs
        // cleanly and deterministically in OQ6 (a) order.
        let mut backend_registered = false;
        let mut mix_worker: Option<(Cancel, thread::JoinHandle<Result<(), AnyError>>)> = None;
        let run_res = self.run_connected(
            ctx,
            params.net,
            &ws_client,
            &mut backend_registered,
            &mut mix_worker,
        );

        // OQ6 (a) deterministic teardown:
        // 1) Stop mixing worker (if running) so wallet.Run exits first.
        let mut mix_err: Option<AnyError> = None;
        if let Some((wallet_cancel, handle)) = mix_worker {
            wallet_cancel.cancel();
            if let Ok(Err(err)) = handle.join() {
                mix_err = Some(err);
            }
        }
        // 2) Cancel ntfn_ctx, close websocket unconditionally (fixing Q16),
        //    drop queued notifications (Q35), and join notification worker (Q17).
        ntfn_cancel.cancel();
        ws_client.close_and_wait();
        // 3) Transition wallet_synced -> false (fires Callbacks.Synced(false) if synced).
        self.mark_unsynced();
        // 4) Unregister backend from wallet.
        if backend_registered {
            self.wallet.set_network_backend(None);
        }

        match run_res {
            Err(err) => Err(err),
            Ok(()) => match mix_err {
                Some(err) => Err(err),
                None => Ok(()),
            },
        }
    }

    fn run_connected(
        self: &Arc<Self>,
        ctx: &Ctx,
        expected_net: CurrencyNet,
        ws_client: &Arc<Client>,
        backend_registered: &mut bool,
        mix_worker: &mut Option<(Cancel, thread::JoinHandle<Result<(), AnyError>>)>,
    ) -> Result<(), AnyError> {
        let rpc = self.require_rpc()?;

        // Step 3: Network check (`getcurrentnet`).
        let net_id = rpc.get_current_net(ctx)?;
        if CurrencyNet(net_id) != expected_net {
            return Err(AnyError::new("mismatched networks"));
        }

        // Step 4: API version check (`version` -> `dcrdjsonrpcapi`).
        let versions = rpc.version(ctx)?;
        let actual = versions
            .get("dcrdjsonrpcapi")
            .map(|v| Semver {
                major: v.major,
                minor: v.minor,
                patch: v.patch,
            })
            .unwrap_or_default();
        if !semver_compatible(REQUIRED_API_VERSION, actual) {
            return Err(AnyError::new(format!(
                "advertised API version {actual} incompatible with required version {REQUIRED_API_VERSION}"
            )));
        }

        // Step 5: Associate Syncer as Wallet's NetworkBackend.
        self.wallet
            .set_network_backend(Some(Arc::clone(self) as Arc<dyn NetworkBackend>));
        *backend_registered = true;

        // Step 6: Log current header and transaction sync state.
        let (tip_hash, tip_height) = self.wallet.main_chain_tip();
        let rescan_point = self.wallet.rescan_point()?;
        self.log(
            LogLevel::Info,
            format!("Headers synced through block {tip_hash} height {tip_height}"),
        );
        if let Some(rp) = rescan_point {
            let h = self.wallet.block_header(&rp)?;
            self.log(
                LogLevel::Info,
                format!(
                    "Transactions synced through block {} height {}",
                    h.prev_block,
                    h.height.saturating_sub(1)
                ),
            );
        } else {
            self.log(
                LogLevel::Info,
                format!("Transactions synced through block {tip_hash} height {tip_height}"),
            );
        }

        // Step 7: Wait for dcrd to catch up.
        self.wait_rpc_sync(ctx, i64::from(tip_height))?;

        // Step 8: Derive run context for all remaining sync operations.
        let (run_ctx, _run_cancel) = ctx.with_cancel();

        // Step 9: Voting notification subscription (if voting enabled via OQ9 hook).
        if let Some(vh) = self.voting_hook()
            && vh.voting_enabled()
        {
            rpc.notify_winning_tickets(&run_ctx)?;
            let vb = vh.vote_bits();
            let ext_hex = purse_dcrd_client::json::encode_hex_lower(&vb.extended_bits);
            self.log(
                LogLevel::Info,
                format!(
                    "Wallet voting enabled: vote bits = {:#06x}, extended vote bits = {ext_hex}",
                    vb.bits
                ),
            );
            self.log(
                LogLevel::Info,
                "Please ensure your wallet remains unlocked so it may vote",
            );
        }

        // Step 10: Fetch missing main-chain cfilters.
        self.fetch_missing_cfilters(&run_ctx)?;

        // Step 11: Header catch-up, discovery, filter load, rescan -> marks synced.
        self.get_headers(&run_ctx)?;

        // Step 13: Subscribe to connected blocks.
        rpc.notify_blocks(&run_ctx)?;

        // Step 14: Request rebroadcast of winning tickets (unconditionally, Spec 15 §5.2).
        rpc.rebroadcast_winners(&run_ctx)?;

        // Step 15: Rebroadcast unmined transactions (errors only logged at Warn).
        if let Err(err) = self
            .wallet
            .publish_unmined_transactions(&run_ctx, self.as_ref())
        {
            self.log(
                LogLevel::Warn,
                format!("Could not publish one or more unmined transactions: {err}"),
            );
        }

        // Step 16: Populate mempool tspends.
        let tspends = rpc.get_mempool_tspends(&run_ctx)?;
        for tx in &tspends {
            let _ = self.wallet.add_tspend(tx.clone());
        }
        self.log(
            LogLevel::Trace,
            format!("TSpends in mempool: {}", tspends.len()),
        );

        // Step 17: Subscribe to tspend notifications.
        rpc.notify_tspend(&run_ctx)?;

        // Step 19 & 20: Start mixing background runner + subscribe to mixmessage.
        let (mix_done_tx, mix_done_rx) = bounded::<Result<(), AnyError>>(1);
        if let Some(mh) = self.mixing_hook()
            && mh.mixing_enabled()
        {
            let (wallet_ctx, wallet_cancel) = Ctx::background().with_cancel();
            let mh_bg = Arc::clone(&mh);
            let done_tx = mix_done_tx.clone();
            let handle = thread::Builder::new()
                .name("rpcsync-mix".to_string())
                .spawn(move || {
                    let res = mh_bg.run(&wallet_ctx);
                    let _ = done_tx.send(res.clone());
                    res
                })
                .map_err(|err| AnyError::new(format!("spawn rpcsync-mix: {err}")))?;
            *mix_worker = Some((wallet_cancel, handle));

            rpc.notify_mix_messages(&run_ctx)?;
        }

        // Step 21: Ready log line.
        self.log(
            LogLevel::Info,
            "Blockchain sync completed, wallet ready for general usage.",
        );

        // Step 22 & 23: Wait until caller ctx cancels, websocket fails, or mixing exits with error.
        let ctx_rx = run_ctx.done_rx();
        let ws_rx = ws_client.done_rx().clone();
        select! {
            recv(ctx_rx.as_ref().unwrap_or(&never())) -> _ => {
                Err(run_ctx.err().unwrap_or_else(|| CANCELED.clone()))
            }
            recv(ws_rx) -> _ => {
                Err(ws_client.wait_err())
            }
            recv(mix_done_rx) -> res => {
                match res {
                    Ok(Err(err)) => Err(err),
                    Ok(Ok(())) | Err(_) => {
                        // Mixing hook returned Ok(()): keep waiting on ctx / ws_client.
                        select! {
                            recv(ctx_rx.as_ref().unwrap_or(&never())) -> _ => {
                                Err(run_ctx.err().unwrap_or_else(|| CANCELED.clone()))
                            }
                            recv(ws_rx) -> _ => {
                                Err(ws_client.wait_err())
                            }
                        }
                    }
                }
            }
        }
    }

    fn fetch_missing_cfilters(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        self.cb_missing_cfilters_started();
        let (tx, rx) = std::sync::mpsc::channel::<MissingCFilterProgress>();
        let syncer = Arc::clone(self);
        let ctx_bg = ctx.clone();
        let handle = thread::Builder::new()
            .name("rpcsync-missing-cf".to_string())
            .spawn(move || {
                syncer
                    .wallet
                    .fetch_missing_cfilters_with_progress(&ctx_bg, syncer.as_ref(), tx);
            })
            .map_err(|err| AnyError::new(format!("spawn rpcsync-missing-cf: {err}")))?;

        let mut first_err: Option<AnyError> = None;
        for p in rx {
            if let Some(err) = p.err {
                first_err = Some(err);
                break;
            }
            self.cb_missing_cfilters_progress(p.block_height_start, p.block_height_end);
        }
        let _ = handle.join();
        if let Some(err) = first_err {
            return Err(err);
        }
        self.cb_missing_cfilters_finished();
        Ok(())
    }

    /// Polls `getblockchaininfo` until `dcrd` is caught up to at least
    /// `min_height` and out of IBD (simnet bypasses IBD, `chain/sync.go:470-503`).
    pub(crate) fn wait_rpc_sync(&self, ctx: &Ctx, mut min_height: i64) -> Result<(), AnyError> {
        let rpc = self.require_rpc()?;
        let is_simnet = self.wallet.chain_params().net == CurrencyNet::SIM_NET;
        loop {
            let info = rpc.get_blockchain_info(ctx)?;
            if info.headers > min_height {
                min_height = info.headers;
            }
            if info.blocks >= min_height && (is_simnet || !info.initialblockdownload) {
                return Ok(());
            }

            self.log(
                LogLevel::Info,
                format!(
                    "Waiting for dcrd instance to catch up to minimum block height {min_height} ({} blocks, {} headers, chain synced={})",
                    info.blocks, info.headers, !info.initialblockdownload
                ),
            );

            let remaining = min_height.saturating_sub(info.blocks);
            let delay = if remaining < 100 {
                self.opts.wait_poll_short
            } else {
                self.opts.wait_poll_long
            };

            if sleep_or_cancel(ctx, delay) {
                return Err(ctx.err().unwrap_or_else(|| CANCELED.clone()));
            }
        }
    }

    /// Header + cfilter catch-up, address discovery, active filter load, and
    /// rescan (`chain/sync.go:219-398`, Spec 15 §5.5, ADR-0019 FB1).
    pub(crate) fn get_headers(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let rpc = self.require_rpc()?;
        let (mut locators, _) = self.wallet.block_locators(&[])?;
        let started_synced = self.wallet_synced.load(Ordering::Acquire);
        let cnet = self.wallet.chain_params().net;
        let hash_stop = Hash::default();

        self.cb_headers_started();
        let mut initial_sync = (!started_synced).then(|| self.wallet.store().initial_sync());
        let loop_res: Result<(), AnyError> = (|| {
            loop {
                if let Some(err) = ctx.err() {
                    return Err(err);
                }
                if !started_synced {
                    let info = rpc.get_blockchain_info(ctx)?;
                    let target = i32::try_from(info.headers).unwrap_or(i32::MAX);
                    self.target_sync_height.store(target, Ordering::Release);
                }

                let headers = rpc.headers(ctx, &locators, &hash_stop)?;
                if headers.is_empty() {
                    break;
                }

                // ADR-0019 FB1: skip getcfilterv2 for headers strictly below the
                // wallet's birthday (while fetching the birthday block itself if a
                // pending time birthday resolves inside this batch).
                let birth = self.wallet.birth_state()?;
                let need_cf_mask = compute_cfilter_need_mask(birth.as_ref(), &headers);

                let mut need_indices = Vec::new();
                let mut need_hashes = Vec::new();
                let mut header_hashes = Vec::with_capacity(headers.len());
                for (i, hdr) in headers.iter().enumerate() {
                    let h = hdr.block_hash();
                    header_hashes.push(h);
                    if need_cf_mask[i] {
                        need_indices.push(i);
                        need_hashes.push(h);
                    }
                }

                let fetched = if need_hashes.is_empty() {
                    Vec::new()
                } else {
                    rpc.cfilters_v2(ctx, &need_hashes)?
                };

                let mut filters: Vec<Option<dcroxide_gcs::FilterV2>> = vec![None; headers.len()];
                for (idx, fp) in need_indices.into_iter().zip(fetched) {
                    cfilter_v2_header_commitment(
                        cnet,
                        &headers[idx],
                        &fp.filter,
                        fp.proof_index,
                        &fp.proof,
                    )?;
                    filters[idx] = Some(fp.filter);
                }

                let mut nodes = Vec::with_capacity(headers.len());
                for ((hdr, hash), filter) in headers.iter().copied().zip(header_hashes).zip(filters)
                {
                    let mut node = BlockNode::new(hdr, filter, None);
                    if i32::try_from(hdr.height)
                        .ok()
                        .is_some_and(|h| bad_checkpoint(cnet, &hash, h))
                    {
                        node.bad_checkpoint();
                    }
                    nodes.push(node);
                }

                let last_header = headers[headers.len().saturating_sub(1)];
                let node_hashes: Vec<Hash> = nodes.iter().map(|n| n.hash).collect();
                let in_main = self
                    .wallet
                    .blocks_in_main_chain(&node_hashes)
                    .unwrap_or_else(|_| vec![false; nodes.len()]);
                let mut added: i32 = 0;
                {
                    let mut sc = self
                        .sidechains
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    for (node, have_block) in nodes.into_iter().zip(in_main) {
                        if have_block {
                            continue;
                        }
                        if sc.add_block_node(node) {
                            added = added.saturating_add(1);
                        }
                    }
                }

                self.cb_headers_progress(added, i64::from(last_header.timestamp));
                self.log(
                    LogLevel::Info,
                    format!(
                        "Fetched {added} new header(s) ending at height {} from {rpc}",
                        last_header.height
                    ),
                );

                if added == 0 {
                    break;
                }

                let best_chain = {
                    let mut sc = self
                        .sidechains
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    self.wallet.evaluate_best_chain(&mut sc)?
                };
                if best_chain.is_empty() {
                    continue;
                }

                self.wallet
                    .validate_header_chain_difficulties(&best_chain, 0)
                    .map_err(|vf| vf.err)?;

                let prev_chain = {
                    let mut sc = self
                        .sidechains
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(sync_session) = initial_sync.as_mut() {
                        self.wallet.chain_switch_initial_sync(
                            ctx,
                            sync_session,
                            &mut sc,
                            &best_chain,
                        )?
                    } else {
                        self.wallet.chain_switch(ctx, &mut sc, &best_chain)?
                    }
                };

                let tip = &best_chain[best_chain.len().saturating_sub(1)];
                if !prev_chain.is_empty() {
                    let old_tip = &prev_chain[prev_chain.len().saturating_sub(1)];
                    self.log(
                        LogLevel::Info,
                        format!(
                            "Reorganize from {} to {} (total {} block(s) reorged)",
                            old_tip.hash,
                            tip.hash,
                            prev_chain.len()
                        ),
                    );
                    let mut sc = self
                        .sidechains
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    for n in prev_chain {
                        sc.add_block_node(n);
                    }
                }

                if best_chain.len() == 1 {
                    self.log(
                        LogLevel::Info,
                        format!("Connected block {}, height {}", tip.hash, tip.header.height),
                    );
                } else {
                    self.log(
                        LogLevel::Info,
                        format!(
                            "Connected {} blocks, new tip block {}, height {}, date {}",
                            best_chain.len(),
                            tip.hash,
                            tip.header.height,
                            tip.header.timestamp
                        ),
                    );
                }

                locators = self.wallet.block_locators(&[])?.0;
            }
            Ok(())
        })();
        if let Some(sync_session) = initial_sync {
            let flush_res = sync_session
                .finish()
                .map_err(|e| AnyError::new(format!("initial sync durable flush: {e}")));
            if loop_res.is_ok() {
                flush_res?;
            }
        }
        loop_res?;
        self.cb_headers_finished();

        let rescan_point = self.wallet.rescan_point()?;
        if let Some(rp) = rescan_point {
            let discover_accts = self.discover_accts.load(Ordering::Acquire);
            self.cb_discover_started();
            self.wallet.discover_active_addresses(
                ctx,
                self.as_ref(),
                &rp,
                discover_accts,
                self.wallet.gap_limit(),
            )?;
            self.cb_discover_finished();
            self.discover_accts.store(false, Ordering::Release);

            self.wallet
                .load_active_data_filters(ctx, self.as_ref(), true)?;

            self.cb_rescan_started();
            let rescan_block = self.wallet.block_header(&rp)?;
            let start_height = i32::try_from(rescan_block.height)
                .map_err(|_| AnyError::new("rescan height exceeds i32::MAX"))?;
            self.run_rescan_with_progress(ctx, start_height)?;
            self.cb_rescan_finished();
        } else {
            self.wallet
                .load_active_data_filters(ctx, self.as_ref(), true)?;
        }

        self.mark_synced();
        Ok(())
    }

    fn run_rescan_with_progress(
        self: &Arc<Self>,
        ctx: &Ctx,
        start_height: i32,
    ) -> Result<(), AnyError> {
        let (tx, rx) = std::sync::mpsc::channel::<RescanProgress>();
        let syncer = Arc::clone(self);
        let ctx_bg = ctx.clone();
        let handle = thread::Builder::new()
            .name("rpcsync-rescan".to_string())
            .spawn(move || {
                syncer.wallet.rescan_progress_from_height(
                    &ctx_bg,
                    syncer.as_ref(),
                    start_height,
                    tx,
                );
            })
            .map_err(|err| AnyError::new(format!("spawn rpcsync-rescan: {err}")))?;

        let mut first_err: Option<AnyError> = None;
        for p in rx {
            if let Some(err) = p.err {
                first_err = Some(err);
                break;
            }
            self.cb_rescan_progress(p.scanned_through);
        }
        let _ = handle.join();
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(())
    }

    /// Per-block catch-up after an unknown-parent `blockconnected` notification,
    /// falling back to full [`Syncer::get_headers`] at 2000 headers
    /// (`chain/sync.go:406-452`, Spec 15 §5.7).
    pub(crate) fn get_missing_headers(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let rpc = self.require_rpc()?;
        let (locators, _) = self.wallet.block_locators(&[])?;
        let headers = rpc.headers(ctx, &locators, &Hash::default())?;
        if headers.is_empty() {
            return Ok(());
        }
        if headers.len() == MAX_BLOCK_HEADERS_PER_MSG as usize {
            self.log(
                LogLevel::Warn,
                format!(
                    "Too many ({}) missing headers. Performing full header sync.",
                    headers.len()
                ),
            );
            return self.get_headers(ctx);
        }

        for header in headers {
            let block_hash = header.block_hash();
            let mut relevant_txs: Option<Vec<MsgTx>> = None;
            rpc.rescan(ctx, &[block_hash], |_blk, txs| {
                relevant_txs
                    .get_or_insert_with(Vec::new)
                    .extend_from_slice(txs);
                Ok(())
            })?;
            self.handle_block_connected(ctx, header, relevant_txs, true)?;
        }
        Ok(())
    }

    /// Processes a connected block header + relevant transactions
    /// (`chain/sync.go:834-912`, Spec 15 §5.6.2).
    pub(crate) fn handle_block_connected(
        self: &Arc<Self>,
        ctx: &Ctx,
        header: BlockHeader,
        relevant_txs: Option<Vec<MsgTx>>,
        is_processing_missing_block: bool,
    ) -> Result<(), AnyError> {
        let block_hash = header.block_hash();
        let (have_block, _) = self
            .wallet
            .block_in_main_chain(&block_hash)
            .unwrap_or((false, false));
        if have_block {
            return Ok(());
        }

        let (prev_in_main, prev_in_side) = {
            let sc = self
                .sidechains
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let in_main = self
                .wallet
                .block_in_main_chain(&header.prev_block)
                .map(|(b, _)| b)
                .unwrap_or(false);
            let in_side = sc.has_side_chain_block(&header.prev_block);
            (in_main, in_side)
        };

        if !(prev_in_main || prev_in_side) {
            if is_processing_missing_block {
                return Err(AnyError::new(
                    "broken assumption: received missing block  without its parent in mainchain or sidechain",
                ));
            }
            self.log(
                LogLevel::Info,
                format!(
                    "Received header for block {block_hash} (height {}) when parent {} not in main or side chain. Re-requesting missing headers.",
                    header.height, header.prev_block
                ),
            );
            return self.get_missing_headers(ctx);
        }

        let rpc = self.require_rpc()?;
        let fp = rpc.cfilter_v2(ctx, &block_hash)?;
        let cnet = self.wallet.chain_params().net;
        cfilter_v2_header_commitment(cnet, &header, &fp.filter, fp.proof_index, &fp.proof)?;

        let mut sc = self
            .sidechains
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        // Normalize None -> Some(vec![]) so ChainSwitch advances the processed-txs marker.
        let txs = relevant_txs.unwrap_or_default();
        let mut node = BlockNode::new(header, Some(fp.filter), Some(txs));
        if i32::try_from(header.height)
            .ok()
            .is_some_and(|h| bad_checkpoint(cnet, &block_hash, h))
        {
            node.bad_checkpoint();
        }
        sc.add_block_node(node);

        let best_chain = self.wallet.evaluate_best_chain(&mut sc)?;
        if !best_chain.is_empty() {
            let prev_chain = self.wallet.chain_switch(ctx, &mut sc, &best_chain)?;
            if !prev_chain.is_empty() {
                let old_tip = &prev_chain[prev_chain.len().saturating_sub(1)];
                let new_tip = &best_chain[best_chain.len().saturating_sub(1)];
                self.log(
                    LogLevel::Info,
                    format!(
                        "Reorganize from {} to {} (total {} block(s) reorged)",
                        old_tip.hash,
                        new_tip.hash,
                        prev_chain.len()
                    ),
                );
                for n in prev_chain {
                    sc.add_block_node(n);
                }
            }
            for n in &best_chain {
                let ntx = n.relevant_txs.as_ref().map_or(0, Vec::len);
                self.log(
                    LogLevel::Info,
                    format!(
                        "Connected block {}, height {}, {ntx} wallet transaction(s)",
                        n.hash, n.header.height
                    ),
                );
            }
        } else {
            self.log(
                LogLevel::Info,
                format!(
                    "Observed sidechain or orphan block {block_hash} (height {})",
                    header.height
                ),
            );
        }

        Ok(())
    }

    fn handle_winning_tickets(&self, ctx: &Ctx, params: Option<&RawValue>) -> Result<(), AnyError> {
        let ntfn = winning_tickets(params)?;
        if let Some(vh) = self.voting_hook() {
            vh.vote_on_owned_tickets(ctx, &ntfn.winners, &ntfn.block, ntfn.height)?;
        }
        Ok(())
    }

    fn handle_block_connected_ntfn(
        self: &Arc<Self>,
        ctx: &Ctx,
        params: Option<&RawValue>,
    ) -> Result<(), AnyError> {
        let ntfn = block_connected(params)?;
        self.handle_block_connected(ctx, ntfn.header, ntfn.relevant, false)
    }

    fn handle_relevant_tx_accepted(
        &self,
        ctx: &Ctx,
        params: Option<&RawValue>,
    ) -> Result<(), AnyError> {
        let tx = relevant_tx_accepted(params)?;
        let manual_tickets = self.voting_hook().is_some_and(|vh| vh.manual_tickets());
        if manual_tickets && is_sstx(&tx) {
            return Ok(());
        }
        self.wallet.add_transaction(ctx, &tx)
    }

    fn handle_store_tspend(&self, params: Option<&RawValue>) -> Result<(), AnyError> {
        let tx = tspend(params)?;
        self.wallet.add_tspend(tx)
    }

    fn handle_mix_message(&self, ctx: &Ctx, params: Option<&RawValue>) -> Result<(), AnyError> {
        let Some(mh) = self.mixing_hook() else {
            self.log(
                LogLevel::Debug,
                "Ignoring mixmessage notification: mixing disabled",
            );
            return Ok(());
        };
        if !mh.mixing_enabled() {
            self.log(
                LogLevel::Debug,
                "Ignoring mixmessage notification: mixing disabled",
            );
            return Ok(());
        }

        let msg = mix_message(params)?;
        let is_run0_ke = matches!(&msg, MixMessage::KeyExchange(ke) if ke.run == 0);
        match mh.accept_mix_message_by_source(msg, ZERO_MIX_SOURCE) {
            Ok(()) => Ok(()),
            Err(MixAcceptError::Other(err)) => Err(err),
            Err(MixAcceptError::MissingOwnPr { missing_pr, err }) => {
                if !is_run0_ke {
                    return Err(err);
                }
                let rpc = self.require_rpc()?;
                let pr = rpc.mix_message(ctx, &missing_pr)?;
                match mh.accept_mix_message_by_source(pr, ZERO_MIX_SOURCE) {
                    Ok(()) => Ok(()),
                    Err(MixAcceptError::Other(e)) => Err(e),
                    Err(MixAcceptError::MissingOwnPr { err: e, .. }) => Err(e),
                }
            }
        }
    }
}

struct SyncNotifier {
    syncer: Weak<Syncer>,
    ctx: Ctx,
    connecting_blocks: AtomicBool,
}

impl Notifier for SyncNotifier {
    fn notify(&self, method: &str, params: Option<Box<RawValue>>) -> Result<(), AnyError> {
        let Some(syncer) = self.syncer.upgrade() else {
            return Ok(());
        };
        let params_ref = params.as_deref();
        match method {
            "winningtickets" => {
                if let Err(err) = syncer.handle_winning_tickets(&self.ctx, params_ref) {
                    let wrapped: AnyError = e!(Op::new("winningtickets"), err).into();
                    syncer.log(LogLevel::Error, wrapped.to_string());
                }
            }
            "blockconnected" => match syncer.handle_block_connected_ntfn(&self.ctx, params_ref) {
                Ok(()) => {
                    self.connecting_blocks.store(true, Ordering::Release);
                }
                Err(err) => {
                    let wrapped: AnyError = e!(Op::new("blockconnected"), err).into();
                    if !self.connecting_blocks.load(Ordering::Acquire) {
                        syncer.log(
                            LogLevel::Error,
                            format!("Failed to connect block: {wrapped}"),
                        );
                        return Ok(());
                    }
                    return Err(wrapped);
                }
            },
            "relevanttxaccepted" => {
                if let Err(err) = syncer.handle_relevant_tx_accepted(&self.ctx, params_ref) {
                    let wrapped: AnyError = e!(Op::new("relevanttxaccepted"), err).into();
                    syncer.log(LogLevel::Error, wrapped.to_string());
                }
            }
            "tspend" => {
                if let Err(err) = syncer.handle_store_tspend(params_ref) {
                    let wrapped: AnyError = e!(Op::new("tspend"), err).into();
                    syncer.log(LogLevel::Error, wrapped.to_string());
                }
            }
            "mixmessage" => {
                if let Err(err) = syncer.handle_mix_message(&self.ctx, params_ref) {
                    let wrapped: AnyError = e!(Op::new("mixmessage"), err).into();
                    syncer.log(LogLevel::Error, wrapped.to_string());
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Computes which headers in a `getheaders` batch need `getcfilterv2` under
/// ADR-0019 FB1 / FB11 / FB12.
pub(crate) fn compute_cfilter_need_mask(
    birth: Option<&BirthState>,
    headers: &[BlockHeader],
) -> Vec<bool> {
    let Some(b) = birth else {
        return vec![true; headers.len()];
    };
    if !b.set_from_time {
        return headers.iter().map(|h| h.height >= b.height).collect();
    }

    // Pending time-based birthday (or PendingBoth).
    // If a header in this batch resolves the birthday (timestamp > b.time and
    // height > 0), then its parent (at height - 1, if present in this batch
    // with height > 0) is the resolved birthday block and MUST also carry its
    // filter so ChainSwitch writes it without needing a second round-trip.
    let resolve_idx = headers
        .iter()
        .position(|h| i64::from(h.timestamp) > b.time && h.height != 0);

    let mut mask = vec![false; headers.len()];
    if let Some(ri) = resolve_idx {
        let resolved_birth_height = headers[ri].height.saturating_sub(1);
        for (i, h) in headers.iter().enumerate() {
            if i >= ri
                || (h.height >= resolved_birth_height && h.height > 0)
                || (b.set_from_height && h.height >= b.height)
            {
                mask[i] = true;
            }
        }
    } else if b.set_from_height {
        // PendingBoth and still <= b.time: takes no filter only while height < b.height.
        for (i, h) in headers.iter().enumerate() {
            if h.height >= b.height {
                mask[i] = true;
            }
        }
    }
    mask
}

/// Sleeps for `delay` or returns `true` immediately when `ctx` cancels.
fn sleep_or_cancel(ctx: &Ctx, delay: Duration) -> bool {
    if ctx.is_done() {
        return true;
    }
    if let Some(rx) = ctx.done_rx() {
        select! {
            recv(rx) -> _ => true,
            default(delay) => ctx.is_done(),
        }
    } else {
        thread::sleep(delay);
        false
    }
}

/// Infinite reconnect loop mirroring `dcrwallet.go:569-599` (Spec 15 §5.9).
///
/// Creates a fresh [`Syncer`] per attempt (resampling `!wallet.locked()` and
/// resetting the sidechain forest), waits `retry_delay` (fixed 5 s in daemon
/// mode) after non-cancellation errors, and stops cleanly when `ctx` is
/// cancelled.
pub fn rpc_sync_loop<F, C>(
    ctx: &Ctx,
    wallet: Arc<Wallet>,
    mut make_opts: F,
    mut configure: C,
    retry_delay: Duration,
    logger: Option<Arc<dyn SyncLogger>>,
) where
    F: FnMut() -> RpcOptions,
    C: FnMut(&Arc<Syncer>),
{
    loop {
        if ctx.is_done() {
            if let Some(l) = &logger {
                l.log(LogLevel::Info, "RPC synchronization stopped");
            }
            return;
        }
        let syncer = Syncer::new(Arc::clone(&wallet), make_opts());
        if let Some(l) = &logger {
            syncer.set_logger(Some(Arc::clone(l)));
        }
        configure(&syncer);

        if let Err(err) = syncer.run(ctx) {
            if err.is(&CANCELED) || ctx.is_done() {
                if let Some(l) = &logger {
                    l.log(LogLevel::Info, "RPC synchronization stopped");
                }
                return;
            }
            if let Some(l) = &logger {
                l.log(
                    LogLevel::Error,
                    &format!("RPC synchronization stopped: {err}"),
                );
            }
            if sleep_or_cancel(ctx, retry_delay) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use purse_store::Hash32;

    fn hdr(height: u32, timestamp: u32) -> BlockHeader {
        let mut h = BlockHeader::from_bytes(&[0u8; 180]).unwrap().0;
        h.height = height;
        h.timestamp = timestamp;
        h
    }

    #[test]
    fn fb1_cfilter_mask_respects_height_and_pending_time_birthdays() {
        let hs = vec![
            hdr(1, 100),
            hdr(2, 200),
            hdr(3, 300),
            hdr(4, 400),
            hdr(5, 500),
        ];

        // No birth row -> fetch all.
        assert_eq!(compute_cfilter_need_mask(None, &hs), vec![true; 5]);

        // Resolved height birthday at 4 -> skip 1..=3, fetch 4..=5.
        let bh = BirthState {
            hash: Hash32([0; 32]),
            height: 4,
            time: 0,
            set_from_height: false,
            set_from_time: false,
        };
        assert_eq!(
            compute_cfilter_need_mask(Some(&bh), &hs),
            vec![false, false, false, true, true]
        );

        // Pending time birthday at 600 (above all headers) -> skip all.
        let bt_above = BirthState {
            hash: Hash32([0; 32]),
            height: 0,
            time: 600,
            set_from_height: false,
            set_from_time: true,
        };
        assert_eq!(
            compute_cfilter_need_mask(Some(&bt_above), &hs),
            vec![false; 5]
        );

        // Pending time birthday at 350 -> resolves at height 4 (ts=400 > 350),
        // so birthday block is height 3 (ts=300) AND heights 4..=5 need filters!
        let bt_mid = BirthState {
            hash: Hash32([0; 32]),
            height: 0,
            time: 350,
            set_from_height: false,
            set_from_time: true,
        };
        assert_eq!(
            compute_cfilter_need_mask(Some(&bt_mid), &hs),
            vec![false, false, true, true, true]
        );
    }
}
