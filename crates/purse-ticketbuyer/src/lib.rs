// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Automatic stake ticket buyer porting dcrwallet's `ticketbuyer` package
//! (`ticketbuyer/tb.go`, `ticketbuyer/log.go`; spec 11 §3.8, §5.13; Phase 9
//! OQ1 (a), OQ6 (a), OQ8 (a)).

use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dcroxide_wire::BlockHeader;
use purse_ctx::{Cancel, Ctx};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_logging::SubsystemLogger;
use purse_wallet::{ProcessRandom, PurchaseTicketsRequest, VspClient, Wallet};

/// Go's `ticketbuyer.Config` (`ticketbuyer/tb.go:18-50`).
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// Whether to purchase tickets automatically on tip changes (`--enableticketbuyer`).
    pub buy_tickets: bool,
    /// Account to buy tickets from (`--purchaseaccount`).
    pub account: u32,
    /// Account to derive voting addresses from (`--ticketbuyer.votingaccount`).
    pub voting_account: u32,
    /// Minimum spendable balance to maintain (`--ticketbuyer.balancetomaintainabsolute`).
    pub maintain: Amount,
    /// Maximum tickets per block (`--ticketbuyer.limit`; `<= 0` means unlimited
    /// when not mixing, or 0 goroutines when mixing per Go Q19 / OQ8 (a)).
    pub limit: i64,
    /// Whether to mix ticket splits via CoinShuffle++ (Phase 11).
    pub mixing: bool,
    /// Mixed output account (Phase 11).
    pub mixed_account: u32,
    /// Mixed output branch (Phase 11).
    pub mixed_account_branch: u32,
    /// Ticket split account when mixing (Phase 11).
    pub ticket_split_account: u32,
    /// Account for change outputs (`--changeaccount`).
    pub change_account: u32,
    /// Whether to mix change outputs (`--mixchange`, Phase 11).
    pub mix_change: bool,
    /// Optional VSP client for registering purchased tickets.
    pub vsp: Option<Arc<VspClient>>,
}

/// Pure stake-difficulty window boundary state maintained by [`TB::run`]
/// (spec 11 §5.13 step 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    /// Height of the next stake difficulty interval boundary.
    pub next_interval_start: i32,
    /// Ticket expiry height applied to purchases in the current interval.
    pub expiry: i32,
}

/// Outcome of advancing [`WindowState`] at a newly attached tip height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowStep {
    /// Whether in-flight purchase attempts from prior blocks must be cancelled.
    pub cancelled: bool,
    /// Whether this tip height (`height + 2 == next_interval_start`) must be
    /// skipped completely (no purchase and no change mixing).
    pub skipped: bool,
    /// Updated `next_interval_start`.
    pub next_interval_start: i32,
    /// Updated `expiry`.
    pub expiry: i32,
}

impl WindowState {
    /// Advances window state for a newly attached tip at `height` with window
    /// size `stake_diff_window_size` (`params.stake_diff_window_size as i32`).
    ///
    /// Matches Go `ticketbuyer/tb.go:122-145` verbatim (verified differentially
    /// against `tools/oracle/cmd/staking` `ticketbuyer_window`).
    #[must_use]
    pub fn advance(&mut self, height: i32, stake_diff_window_size: i32) -> WindowStep {
        let mut cancelled = false;
        let mut skipped = false;
        if height.wrapping_add(2) >= self.next_interval_start {
            cancelled = true;
            let w = stake_diff_window_size.max(1);
            let next = height
                .checked_div(w)
                .unwrap_or(0)
                .wrapping_add(1)
                .wrapping_mul(w);
            self.next_interval_start = next;
            if height.wrapping_add(2) == next {
                skipped = true;
                return WindowStep {
                    cancelled,
                    skipped,
                    next_interval_start: self.next_interval_start,
                    expiry: self.expiry,
                };
            }
            self.expiry = next;
            if height.wrapping_add(1) == next {
                self.expiry = self.expiry.wrapping_add(w);
            }
        }
        WindowStep {
            cancelled,
            skipped,
            next_interval_start: self.next_interval_start,
            expiry: self.expiry,
        }
    }
}

/// Go's `ticketbuyer.TB` (`ticketbuyer/tb.go`): automated ticket purchaser
/// driven by main-chain tip-change notifications.
pub struct TB {
    wallet: Arc<Wallet>,
    cfg: Mutex<Config>,
    log: Option<SubsystemLogger>,
}

impl std::fmt::Debug for TB {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TB")
            .field("cfg", &self.cfg)
            .finish_non_exhaustive()
    }
}

impl TB {
    /// Creates a new ticket buyer for `wallet` with `cfg`.
    #[must_use]
    pub fn new(wallet: Arc<Wallet>, cfg: Config) -> Self {
        Self {
            wallet,
            cfg: Mutex::new(cfg),
            log: None,
        }
    }

    /// Attaches a `TKBY` subsystem logger to this ticket buyer.
    #[must_use]
    pub fn with_logger(mut self, log: Option<SubsystemLogger>) -> Self {
        self.log = log;
        self
    }

    /// Go's `(*TB).AccessConfig`: invokes `f` with mutable access to the
    /// buyer's configuration under the config mutex.
    pub fn access_config<R>(&self, f: impl FnOnce(&mut Config) -> R) -> R {
        let mut guard = self.cfg.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard)
    }

    /// Go's `(*TB).Run(ctx, passphrase)` (`ticketbuyer/tb.go:63-220`, spec 11
    /// §5.13): runs the ticket buyer loop until `ctx` is cancelled or a fatal
    /// passphrase error occurs, cancelling and joining all in-flight purchase
    /// threads before returning (Phase 9 OQ6 (a)).
    ///
    /// # Errors
    ///
    /// Returns the unlock/passphrase error that stopped the buyer, or the
    /// context cancellation error when `ctx` is cancelled.
    pub fn run(&self, ctx: &Ctx, passphrase: &[u8]) -> Result<(), AnyError> {
        if !passphrase.is_empty() {
            self.wallet.unlock(passphrase, None)?;
        }

        let ntfn_client = self.wallet.ntfn_server().main_tip_changed_notifications();

        let (run_ctx, run_cancel) = ctx.with_cancel();
        let run_cancel = Arc::new(Mutex::new(Some(run_cancel)));

        let fatal: Arc<Mutex<Option<AnyError>>> = Arc::new(Mutex::new(None));
        let mut window = WindowState::default();
        let mut cancels: Vec<Cancel> = Vec::new();
        let mut handles: Vec<JoinHandle<()>> = Vec::new();
        let window_size = self.wallet.chain_params().stake_diff_window_size as i32;

        loop {
            reap_finished_handles(&mut handles);
            if run_ctx.is_done() {
                break;
            }

            let tip_ntfn = match ntfn_client.recv_timeout(Duration::from_millis(25)) {
                Ok(n) => n,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };

            let Some(&tip_hash) = tip_ntfn.attached_blocks.last() else {
                continue;
            };

            match self.wallet.rescan_point() {
                Ok(Some(_)) => {
                    if let Some(l) = &self.log {
                        l.debug("Skipping autobuyer actions: transactions are not synced");
                    }
                    continue;
                }
                Ok(None) => {}
                Err(err) => {
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "Skipping autobuyer actions: RescanPoint err: {err}"
                        ));
                    }
                    continue;
                }
            }

            let tip_header = match self.wallet.block_header(&tip_hash) {
                Ok(h) => h,
                Err(err) => {
                    if let Some(l) = &self.log {
                        l.error(&err.to_string());
                    }
                    continue;
                }
            };

            let step = window.advance(tip_header.height as i32, window_size);
            if step.cancelled {
                for c in cancels.drain(..) {
                    c.cancel();
                }
            }
            if step.skipped {
                if let Some(l) = &self.log {
                    l.debug("Skipping purchase: next sdiff interval starts soon");
                }
                continue;
            }

            let mut cfg_snap = self
                .cfg
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let max_fresh = i64::from(self.wallet.chain_params().max_fresh_stake_per_block).max(1);
            let multiple: i64 = if cfg_snap.mixing {
                let m = cfg_snap.limit.min(max_fresh);
                cfg_snap.limit = 1;
                m
            } else {
                1
            };

            let mix_change = cfg_snap.mix_change && cfg_snap.mixing;
            let change_account = cfg_snap.change_account;
            let mixed_account = cfg_snap.mixed_account;
            let mixed_account_branch = cfg_snap.mixed_account_branch;

            if cfg_snap.buy_tickets && multiple > 0 {
                let (buy_ctx, buy_cancel) = run_ctx.with_cancel();
                cancels.push(buy_cancel);
                let cfg_arc = Arc::new(cfg_snap);
                let sdiff_cell: Arc<OnceLock<Amount>> = Arc::new(OnceLock::new());
                let header_arc = Arc::new(tip_header);
                let pass_arc: Arc<[u8]> = Arc::from(passphrase);

                for _ in 0..multiple {
                    if run_ctx.is_done() {
                        break;
                    }
                    let w = Arc::clone(&self.wallet);
                    let cfg = Arc::clone(&cfg_arc);
                    let hdr = Arc::clone(&header_arc);
                    let pass = Arc::clone(&pass_arc);
                    let sdiff_once = Arc::clone(&sdiff_cell);
                    let log = self.log.clone();
                    let worker_ctx = buy_ctx.clone();
                    let fatal_slot = Arc::clone(&fatal);
                    let cancel_outer = Arc::clone(&run_cancel);
                    let expiry = step.expiry;

                    match thread::Builder::new()
                        .name("ticketbuyer-buy".to_string())
                        .spawn(move || {
                            let sdiff = lazy_sdiff(&sdiff_once, &w, &hdr, log.as_ref());
                            if sdiff.0 == 0 {
                                return;
                            }
                            if let Err(err) =
                                buy_once(&w, &worker_ctx, &pass, sdiff, expiry, &cfg, log.as_ref())
                            {
                                let is_quiet = err.is_kind(Kind::InsufficientBalance)
                                    || worker_ctx.is_done()
                                    || is_context_cancel(&err);
                                if !is_quiet && let Some(l) = &log {
                                    l.error(&format!("Ticket purchasing failed: {err}"));
                                }
                                if err.is_kind(Kind::Passphrase) {
                                    *fatal_slot.lock().unwrap_or_else(PoisonError::into_inner) =
                                        Some(err);
                                    if let Some(c) = cancel_outer
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .take()
                                    {
                                        c.cancel();
                                    }
                                }
                            }
                        }) {
                        Ok(handle) => handles.push(handle),
                        Err(err) => {
                            if let Some(l) = &self.log {
                                l.error(&format!("Failed to spawn ticketbuyer worker: {err}"));
                            }
                            break;
                        }
                    }
                }
            }

            // Mix unmixed change outputs on tip change when both `--mixchange`
            // and `--mixing` are configured (`ticketbuyer/tb.go:196-205, 323-336`).
            // Uses `run_ctx` (not `buy_ctx`) so stake-difficulty window cancels
            // do not interrupt in-flight change mixes.
            if mix_change {
                let w = Arc::clone(&self.wallet);
                let mix_ctx = run_ctx.clone();
                let log = self.log.clone();
                match thread::Builder::new()
                    .name("ticketbuyer-mix".to_string())
                    .spawn(move || {
                        if let Err(err) = w.mix_account(
                            &mix_ctx,
                            change_account,
                            mixed_account,
                            mixed_account_branch,
                        ) {
                            let is_quiet = mix_ctx.is_done() || is_context_cancel(&err);
                            if !is_quiet && let Some(l) = &log {
                                l.error(&format!("Account mixing failed: {err}"));
                            }
                        }
                    }) {
                    Ok(handle) => handles.push(handle),
                    Err(err) => {
                        if let Some(l) = &self.log {
                            l.error(&format!("Failed to spawn ticketbuyer mix worker: {err}"));
                        }
                    }
                }
            }
        }

        // Clean shutdown: cancel all in-flight purchases and join all worker threads (OQ6 (a)).
        for c in cancels.drain(..) {
            c.cancel();
        }
        if let Some(c) = run_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            c.cancel();
        }
        drop(ntfn_client);
        for h in handles {
            let _ = h.join();
        }

        if let Some(err) = fatal.lock().unwrap_or_else(PoisonError::into_inner).take() {
            return Err(err);
        }
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        Ok(())
    }
}

fn reap_finished_handles(handles: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < handles.len() {
        if handles[i].is_finished() {
            let _ = handles.swap_remove(i).join();
        } else {
            i = i.saturating_add(1);
        }
    }
}

fn lazy_sdiff(
    cell: &OnceLock<Amount>,
    wallet: &Wallet,
    tip_header: &BlockHeader,
    log: Option<&SubsystemLogger>,
) -> Amount {
    *cell.get_or_init(
        || match wallet.next_stake_difficulty_after_header(tip_header) {
            Ok(s) => s,
            Err(err) => {
                if let Some(l) = log {
                    l.error(&format!("Calculating sdiff failed: {err}"));
                }
                Amount(0)
            }
        },
    )
}

fn is_context_cancel(err: &AnyError) -> bool {
    let s = err.to_string();
    s.contains("context canceled") || s.contains("context deadline exceeded")
}

fn buy_once(
    wallet: &Arc<Wallet>,
    ctx: &Ctx,
    passphrase: &[u8],
    sdiff: Amount,
    expiry: i32,
    cfg: &Config,
    log: Option<&SubsystemLogger>,
) -> Result<(), AnyError> {
    let n = wallet.network_backend()?;
    let (wrapped_ctx, cancel) = n.wrap_context(ctx);
    let _guard = CancelOnDrop(Some(cancel));

    if !passphrase.is_empty() {
        wallet.unlock(passphrase, None)?;
    }

    let min_conf: i32 = if cfg.mixing { 2 } else { 1 };
    let max_fresh = i64::from(wallet.chain_params().max_fresh_stake_per_block);

    let mut buy: i64 = if cfg.maintain.0 != 0 {
        let bal = wallet.account_balance(cfg.account, min_conf)?;
        if bal.spendable < cfg.maintain {
            if let Some(l) = log {
                l.debug("Skipping purchase: low available balance");
            }
            return Ok(());
        }
        let avail = bal.spendable.0.wrapping_sub(cfg.maintain.0);
        let count = avail.checked_div(sdiff.0).unwrap_or(0);
        if count <= 0 {
            if let Some(l) = log {
                l.debug("Skipping purchase: low available balance");
            }
            return Ok(());
        }
        count.min(max_fresh)
    } else {
        max_fresh
    };

    if cfg.limit == 0 && cfg.mixing {
        buy = 1;
    } else if cfg.limit > 0 && buy > cfg.limit {
        buy = cfg.limit;
    }

    let mut req = PurchaseTicketsRequest {
        count: buy,
        source_account: cfg.account,
        voting_account: cfg.voting_account,
        change_account: cfg.change_account,
        min_conf,
        expiry,
        dont_sign_tx: false,
        mixing: cfg.mixing,
        mixed_account: cfg.mixed_account,
        mixed_account_branch: cfg.mixed_account_branch,
        mixed_split_account: cfg.ticket_split_account,
        vsp_client: cfg.vsp.clone(),
        extra_split_output: None,
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let (resp, res) =
        wallet.purchase_tickets_detailed(&wrapped_ctx, &*n, &mut req, &mut ProcessRandom, now);

    for h in &resp.ticket_hashes {
        if let Some(l) = log {
            l.info(&format!("Purchased ticket {h} at stake difficulty {sdiff}"));
        }
    }

    res
}

struct CancelOnDrop(Option<Cancel>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            c.cancel();
        }
    }
}
