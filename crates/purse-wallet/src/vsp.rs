// Copyright (c) 2020-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! VSP client, [`VspTicket`], fee-payment state machine, `CreateVspPayment`,
//! and VSP wallet queries (`wallet/vsp.go`, `wallet/vspticket.go`,
//! `wallet/feepayment.go`, `wallet/vspclientloader.go`,
//! `wallet/wallet.go:4662-4762,5611-5828`; spec 11 §3.3–§3.6, §5.7–§5.10;
//! Phase 9 OQ2 (a)–OQ6 (a), OQ8 (a)).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select};
use dcroxide_chainhash::Hash;
use dcroxide_dcrjson::gojson::go_quote;
use dcroxide_stake::{addr_from_sstx_pk_scr_commitment, is_sstx};
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::stdaddr::{Address, decode_address};
use dcroxide_txscript::stdscript;
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_STAKE, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_logging::SubsystemLogger;
use purse_snacl::RandomSource;
use purse_store::{Hash32, VspTSpendKey, VspTreasuryKey};
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size,
};
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_udb::vsp::{
    VSP_FEE_PROCESS_CONFIRMED, VSP_FEE_PROCESS_ERRORED, VSP_FEE_PROCESS_PAID,
    VSP_FEE_PROCESS_STARTED, VspTicket as UdbVspTicket, get_vsp_ticket, get_vsp_ticket_row,
    get_vsp_tickets_by_fee_status, set_vsp_ticket,
};
use purse_vsp::{
    ErrorCode, FeeAddressRequest, PayFeeRequest, SetVoteChoicesRequest, SignFn,
    TicketStatusRequest, TicketStatusResponse, VspClientError, VspHttpClient, VspHttpClientConfig,
    base64_std_decode, normalize_vsp_url,
};
use zeroize::Zeroizing;

use crate::ctx::Ctx;
use crate::select::{Input, ProcessRandom};
use crate::sign::PrevScripts;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// Maximum jitter for mined immature tickets (1 hour, spec 11 §5.8.1).
pub const IMMATURE_JITTER: Duration = Duration::from_secs(60 * 60);
/// Maximum jitter for live tickets (5 minutes, spec 11 §5.8.1).
pub const LIVE_JITTER: Duration = Duration::from_secs(5 * 60);
/// Maximum jitter for unmined or expired tickets (2 minutes, spec 11 §5.8.1).
pub const UNMINED_JITTER: Duration = Duration::from_secs(2 * 60);

/// Error text returned when a fee-payment job is stopped (`errStopped`).
pub const ERR_FEE_PROCESSING_STOPPED: &str = "fee processing stopped";

/// Go's `wallet.VSPPolicy` (`wallet/vsp.go`): fee cap and accounts used for
/// VSP fee transactions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VspPolicy {
    /// Maximum acceptable VSP fee (`--vsp.maxfee`).
    pub max_fee: Amount,
    /// Account that receives change from VSP fee transactions.
    pub change_acct: u32,
    /// Account from which inputs are selected when none were supplied.
    pub fee_acct: u32,
}

/// Go's `wallet.VSPClientConfig` (`wallet/vsp.go`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VspClientConfig {
    /// Base URL of the VSP (e.g. `"https://vsp.example.org"`).
    pub url: String,
    /// Standard base64-encoded 32-byte Ed25519 public key of the VSP.
    pub pub_key: String,
    /// Fee policy (non-optional in Rust, eliminating Go Q40 nil-policy panics).
    pub policy: VspPolicy,
}

/// Go's `wallet.State` (`wallet/feepayment.go:61-69`): in-memory tracking
/// state reported by [`VspClient::tracked_tickets`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum VspFeeState {
    /// Initial / unnamed state (`0`).
    #[default]
    Unknown = 0,
    /// Fee payment not yet confirmed (`1`, Go `Unprocessed`).
    Unprocessed = 1,
    /// Fee transaction published (`2`, Go `FeePublished`).
    FeePublished = 2,
    /// Ticket already spent (`4`, Go `TicketSpent`).
    TicketSpent = 4,
}

/// Go's `wallet.TicketInfo` (`wallet/vspticket.go`): persisted VSP record with
/// resolved host and public key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketInfo {
    /// Fee transaction hash (all zero when none or errored).
    pub fee_hash: Hash,
    /// Fee status (`0` started, `1` paid, `2` errored, `3` confirmed).
    pub fee_tx_status: u32,
    /// Numeric host ID in `vsphost`.
    pub vsp_host_id: u32,
    /// Resolved base URL string.
    pub host: String,
    /// Resolved VSP public key bytes.
    pub pub_key: Vec<u8>,
}

/// Go's `wallet.VSPTicketInfo` (`wallet/vsp.go`): snapshot of one tracked fee
/// payment job returned by [`VspClient::tracked_tickets`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VspTicketInfo {
    /// Ticket transaction hash.
    pub ticket_hash: Hash,
    /// Ticket commitment (reward) address.
    pub commitment_addr: Address,
    /// Ticket voting rights address.
    pub voting_addr: Address,
    /// Current in-memory fee state.
    pub state: VspFeeState,
    /// Fee amount in atoms (`0` before `feeaddress`, `-1` when rebuilt from
    /// an existing fee tx).
    pub fee: Amount,
    /// Current fee transaction hash (all zero until built).
    pub fee_hash: Hash,
}

/// Computes the upper bound of the jittered retry delay for a ticket
/// (spec 11 §5.8.1).
///
/// `live` and `expiry` are `0` while the ticket is unmined (`mined_height < 2`).
#[must_use]
pub fn fee_jitter(tip: i32, live: i32, expiry: i32, target_time_per_block: Duration) -> Duration {
    if live > 0 && tip < live {
        let blocks_until_live = live.saturating_sub(tip) as u32;
        let scaled = target_time_per_block.saturating_mul(blocks_until_live);
        scaled.min(IMMATURE_JITTER)
    } else if expiry > 0 && tip < expiry {
        LIVE_JITTER
    } else {
        UNMINED_JITTER
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn marshal_tx_hex(tx: &MsgTx) -> Result<String, AnyError> {
    let mut buf = Vec::new();
    tx.encode_into(&mut buf)
        .map_err(|err| AnyError::new(err.to_string()))?;
    Ok(hex_encode(&buf))
}

fn new_msg_tx() -> MsgTx {
    MsgTx {
        version: 1,
        ..MsgTx::default()
    }
}

fn new_tx_in(outpoint: OutPoint, value_in: i64) -> TxIn {
    TxIn {
        previous_out_point: outpoint,
        sequence: u32::MAX,
        value_in,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    }
}

fn policy_byte_to_str(policy: u8) -> &'static str {
    match policy {
        TREASURY_VOTE_YES => "yes",
        TREASURY_VOTE_NO => "no",
        _ => "abstain",
    }
}

fn uniform_duration_below(max: Duration) -> Duration {
    let nanos = max.as_nanos();
    if nanos == 0 {
        return Duration::ZERO;
    }
    let mut rng = ProcessRandom;
    let mut buf = [0u8; 8];
    if rng.fill(&mut buf).is_err() {
        return Duration::ZERO;
    }
    let r = u128::from(u64::from_le_bytes(buf));
    let chosen = r.checked_rem(nanos).unwrap_or(0) as u64;
    Duration::from_nanos(chosen)
}

fn vsp_err_to_any(err: VspClientError) -> AnyError {
    if let Some(sign_err) = err.sign_error()
        && sign_err.is_kind(Kind::Locked)
    {
        return e!(Kind::Locked, err.to_string()).into();
    }
    AnyError::new(err.to_string())
}

fn parse_hash_str(s: &str) -> Result<Hash, AnyError> {
    s.parse::<Hash>()
        .map_err(|err| AnyError::new(err.to_string()))
}

/// Go's `wallet.VSPTicket` (`wallet/vspticket.go`): an owned 3-output ticket
/// prepared for registration with a VSP.
pub struct VspTicket {
    hash: Hash,
    raw_tx: MsgTx,
    parent_tx: MsgTx,
    commitment_addr: Address,
    voting_addr: Address,
    voting_key: Zeroizing<String>,
    wallet: Weak<Wallet>,
    heights: Mutex<(i32, i32)>,
}

impl std::fmt::Debug for VspTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VspTicket")
            .field("hash", &self.hash)
            .field("commitment_addr", &self.commitment_addr.encode())
            .field("voting_addr", &self.voting_addr.encode())
            .field("voting_key", &"[redacted]")
            .finish_non_exhaustive()
    }
}

impl VspTicket {
    fn wallet(&self) -> Result<Arc<Wallet>, AnyError> {
        self.wallet
            .upgrade()
            .ok_or_else(|| AnyError::new("wallet has been closed"))
    }

    /// Ticket transaction hash.
    #[must_use]
    pub fn hash(&self) -> Hash {
        self.hash
    }

    /// Full ticket purchase transaction.
    #[must_use]
    pub fn raw_tx(&self) -> &MsgTx {
        &self.raw_tx
    }

    /// Parent transaction spent by input 0 of the ticket.
    #[must_use]
    pub fn parent_tx(&self) -> &MsgTx {
        &self.parent_tx
    }

    /// Ticket commitment (reward) address (output 1).
    #[must_use]
    pub fn commitment_addr(&self) -> &Address {
        &self.commitment_addr
    }

    /// Ticket voting rights address (output 0).
    #[must_use]
    pub fn voting_addr(&self) -> &Address {
        &self.voting_addr
    }

    /// WIF-encoded private key for [`Self::voting_addr`].
    #[must_use]
    pub fn voting_key(&self) -> &str {
        &self.voting_key
    }

    fn calc_heights(&self) -> (i32, i32) {
        let mut guard = self.heights.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.0 != 0 {
            return *guard;
        }
        let Ok(w) = self.wallet() else {
            return (0, 0);
        };
        let mined_height = match self.tx_block() {
            Ok(h) => h,
            Err(err) => {
                if let Some(l) = w.wallet_logger() {
                    l.error(&format!("Failed to query block which mines ticket: {err}"));
                }
                return (0, 0);
            }
        };
        if mined_height < 2 {
            return (0, 0);
        }
        let params = w.chain_params();
        let live = mined_height
            .wrapping_add(i32::from(params.ticket_maturity))
            .wrapping_add(1);
        let expiry = live.wrapping_add(params.ticket_expiry as i32);
        *guard = (live, expiry);
        *guard
    }

    /// Height at which this ticket becomes live (`0` while unmined).
    #[must_use]
    pub fn live_height(&self) -> i32 {
        self.calc_heights().0
    }

    /// Height at which this ticket expires (`0` while unmined).
    #[must_use]
    pub fn expiry_height(&self) -> i32 {
        self.calc_heights().1
    }

    /// Whether the ticket has reached or passed its expiry height.
    #[must_use]
    pub fn expired(&self) -> bool {
        let expiry = self.expiry_height();
        if expiry <= 0 {
            return false;
        }
        let Ok(w) = self.wallet() else {
            return false;
        };
        let (_, tip_height) = w.main_chain_tip();
        tip_height >= expiry
    }

    /// Whether output 0 of this ticket has a recorded spender in the wallet
    /// (`txStore.Spender` succeeds, spec 11 §3.4 / Q32).
    #[must_use]
    pub fn spent(&self) -> bool {
        let Ok(w) = self.wallet() else {
            return false;
        };
        let outpoint = OutPoint {
            hash: self.hash,
            index: 0,
            tree: TX_TREE_STAKE,
        };
        w.store()
            .view(|tx| -> Result<bool, AnyError> {
                let mut r = tx;
                Ok(w.tx_store().spender(&mut r, &outpoint).is_ok())
            })
            .unwrap_or(false)
    }

    /// Height of the block mining this ticket, or `-1` if unmined.
    ///
    /// # Errors
    ///
    /// Returns store or lookup errors if the ticket is not in the store.
    pub fn tx_block(&self) -> Result<i32, AnyError> {
        let w = self.wallet()?;
        w.store().view(|tx| -> Result<i32, AnyError> {
            let mut r = tx;
            let details = w.tx_store().tx_details(&mut r, &Hash32(self.hash.0))?;
            Ok(details.height())
        })
    }

    /// Agenda choices for this ticket (falling back to wallet defaults when no
    /// per-ticket preferences are saved).
    ///
    /// # Errors
    ///
    /// Propagates [`Wallet::agenda_choices`].
    pub fn agenda_choices(&self) -> Result<BTreeMap<String, String>, AnyError> {
        let w = self.wallet()?;
        let (choices, _) = w.agenda_choices(Some(&self.hash))?;
        Ok(choices)
    }

    /// Per-ticket tspend policies (`tspend_hash_str -> "yes"|"no"|"abstain"`).
    #[must_use]
    pub fn tspend_policy(&self) -> BTreeMap<String, String> {
        let Ok(w) = self.wallet() else {
            return BTreeMap::new();
        };
        let settings = w.stake_settings_lock();
        let target = Hash32(self.hash.0);
        let start = VspTSpendKey {
            ticket: target,
            tspend: Hash32([0u8; 32]),
        };
        let mut out = BTreeMap::new();
        for (k, &policy) in settings
            .vsp_tspend_policy
            .range(start..)
            .take_while(|(k, _)| k.ticket == target)
        {
            out.insert(
                Hash(k.tspend.0).to_string(),
                policy_byte_to_str(policy).to_string(),
            );
        }
        out
    }

    /// Per-ticket treasury-key policies (`lowercase_hex_pikey ->
    /// "yes"|"no"|"abstain"`).
    ///
    /// Fixes Go quirk Q9 (Phase 9 OQ4 (a)): keys are hex-encoded 33-byte Pi
    /// keys matching JSON-RPC, gRPC, and `vspd`, rather than raw binary bytes.
    #[must_use]
    pub fn treasury_key_policy(&self) -> BTreeMap<String, String> {
        let Ok(w) = self.wallet() else {
            return BTreeMap::new();
        };
        let settings = w.stake_settings_lock();
        let target = Hash32(self.hash.0);
        let start = VspTreasuryKey {
            ticket: target,
            pikey: Vec::new(),
        };
        let mut out = BTreeMap::new();
        for (k, &policy) in settings
            .vsp_tspend_key_policy
            .range(start..)
            .take_while(|(k, _)| k.ticket == target)
        {
            out.insert(hex_encode(&k.pikey), policy_byte_to_str(policy).to_string());
        }
        out
    }

    fn update_vsp_record(
        &self,
        fee_hash: Hash,
        fee_tx_status: u32,
        host: &str,
        pub_key: &[u8],
    ) -> Result<(), AnyError> {
        let w = self.wallet()?;
        let rec = UdbVspTicket {
            fee_hash: Hash32(fee_hash.0),
            fee_tx_status,
            vsp_host_id: 0,
            host: host.as_bytes().to_vec(),
            pub_key: pub_key.to_vec(),
        };
        w.store().update(|tx| -> Result<(), AnyError> {
            let _ = set_vsp_ticket(tx, &Hash32(self.hash.0), &rec)?;
            Ok(())
        })
    }

    /// Persists status `VSP_FEE_PROCESS_STARTED` (`0`) with `fee_hash`.
    pub fn update_fee_started(
        &self,
        fee_hash: Hash,
        host: &str,
        pub_key: &[u8],
    ) -> Result<(), AnyError> {
        self.update_vsp_record(fee_hash, VSP_FEE_PROCESS_STARTED, host, pub_key)
    }

    /// Persists status `VSP_FEE_PROCESS_PAID` (`1`) with `fee_hash`.
    pub fn update_fee_paid(
        &self,
        fee_hash: Hash,
        host: &str,
        pub_key: &[u8],
    ) -> Result<(), AnyError> {
        self.update_vsp_record(fee_hash, VSP_FEE_PROCESS_PAID, host, pub_key)
    }

    /// Persists status `VSP_FEE_PROCESS_ERRORED` (`2`) with an all-zero fee hash.
    pub fn update_fee_errored(&self, host: &str, pub_key: &[u8]) -> Result<(), AnyError> {
        self.update_vsp_record(Hash::default(), VSP_FEE_PROCESS_ERRORED, host, pub_key)
    }

    /// Persists status `VSP_FEE_PROCESS_CONFIRMED` (`3`) with `fee_hash`.
    pub fn update_fee_confirmed(
        &self,
        fee_hash: Hash,
        host: &str,
        pub_key: &[u8],
    ) -> Result<(), AnyError> {
        self.update_vsp_record(fee_hash, VSP_FEE_PROCESS_CONFIRMED, host, pub_key)
    }

    /// Returns the non-zero fee transaction hash stored for this ticket, or
    /// `Kind::NotExist` when absent or all-zero.
    pub fn fee_hash(&self) -> Result<Hash, AnyError> {
        let w = self.wallet()?;
        w.vsp_fee_hash_for_ticket(&self.hash)
    }

    /// Looks up the stored fee transaction in the wallet's transaction store.
    pub fn fee_tx(&self) -> Result<MsgTx, AnyError> {
        let w = self.wallet()?;
        let hash = self.fee_hash()?;
        let (txs, not_found, err) = w.get_transactions_by_hashes(&[hash]);
        if let Some(err) = err {
            return Err(err);
        }
        if !not_found.is_empty() {
            return Err(e!(Kind::NotExist, "transaction(s) not found").into());
        }
        txs.into_iter()
            .next()
            .ok_or_else(|| e!(Kind::NotExist, "transaction(s) not found").into())
    }

    /// Reads the persisted [`TicketInfo`] record for this ticket.
    pub fn vsp_ticket_info(&self) -> Result<TicketInfo, AnyError> {
        let w = self.wallet()?;
        w.store().view(|tx| -> Result<TicketInfo, AnyError> {
            let mut r = tx;
            let rec = get_vsp_ticket(&mut r, &Hash32(self.hash.0))?;
            Ok(TicketInfo {
                fee_hash: Hash(rec.fee_hash.0),
                fee_tx_status: rec.fee_tx_status,
                vsp_host_id: rec.vsp_host_id,
                host: String::from_utf8_lossy(&rec.host).into_owned(),
                pub_key: rec.pub_key,
            })
        })
    }
}

/// Guard that unlocks outpoints reserved by [`Wallet::create_vsp_payment`] on
/// every exit path.
struct UnlockInputsGuard<'a> {
    wallet: &'a Wallet,
    inputs: Vec<Input>,
}

impl Drop for UnlockInputsGuard<'_> {
    fn drop(&mut self) {
        for input in &self.inputs {
            self.wallet
                .unlock_outpoint(&input.outpoint.hash, input.outpoint.index);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobTask {
    ReconcilePayment,
    ConfirmPayment,
}

impl JobTask {
    const fn name(self) -> &'static str {
        match self {
            Self::ReconcilePayment => "reconcile payment",
            Self::ConfirmPayment => "confirm payment",
        }
    }
}

enum TimerCmd {
    Schedule { delay: Duration, task: JobTask },
    Stop,
}

struct FeePaymentState {
    fee: Amount,
    fee_addr: Option<Address>,
    fee_hash: Hash,
    fee_tx: Option<MsgTx>,
    fee_submitted: bool,
    state: VspFeeState,
    err: Option<String>,
    stopped: bool,
}

struct VspFeePayment {
    client: Weak<VspClient>,
    ticket: Arc<VspTicket>,
    policy: VspPolicy,
    state: Mutex<FeePaymentState>,
    /// Serializes `VspClient::process` and background `reconcile_payment`
    /// passes on this ticket so concurrent executions cannot race across
    /// `make_fee_tx` and author duplicate fee transactions.
    exec_busy: Mutex<bool>,
    exec_cv: Condvar,
    timer_tx: Mutex<Option<Sender<TimerCmd>>>,
    worker_handle: Mutex<Option<JoinHandle<()>>>,
}

struct FeeExecGuard<'a> {
    fp: &'a VspFeePayment,
}

impl Drop for FeeExecGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self
            .fp
            .exec_busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *busy = false;
        self.fp.exec_cv.notify_one();
    }
}

impl VspFeePayment {
    fn acquire_exec(&self, ctx: &Ctx) -> Result<FeeExecGuard<'_>, AnyError> {
        let mut busy = self
            .exec_busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *busy {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let (guard, _) = self
                .exec_cv
                .wait_timeout(busy, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner);
            busy = guard;
        }
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        *busy = true;
        Ok(FeeExecGuard { fp: self })
    }
    fn next_delay(&self, client: &VspClient, wallet: &Wallet) -> Duration {
        if let Some(override_dur) = *client
            .jitter_override
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return override_dur;
        }
        let (_, tip) = wallet.main_chain_tip();
        let live = self.ticket.live_height();
        let expiry = self.ticket.expiry_height();
        let target = Duration::from_secs(wallet.chain_params().target_time_per_block_secs as u64);
        let jitter = fee_jitter(tip, live, expiry, target);
        uniform_duration_below(jitter)
    }

    fn schedule(self: &Arc<Self>, task: Option<JobTask>) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let Some(wallet) = client.wallet.upgrade() else {
            return;
        };

        let Some(task) = task else {
            self.stop_timer_only();
            return;
        };

        if wallet.vsp_shutdown_ctx.is_done() {
            return;
        }
        if self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped
        {
            return;
        }

        let delay = self.next_delay(&client, &wallet);
        if let Some(l) = &client.log {
            l.debug(&format!(
                "Scheduling {:?} for ticket {} in {delay:?}",
                task.name(),
                self.ticket.hash()
            ));
        }

        let mut tx_guard = self.timer_tx.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = tx_guard.as_ref()
            && tx.send(TimerCmd::Schedule { delay, task }).is_ok()
        {
            return;
        }

        // Lazily spawn one interruptible timer worker thread for this job.
        let (tx, rx) = crossbeam_channel::unbounded();
        let _ = tx.send(TimerCmd::Schedule { delay, task });
        *tx_guard = Some(tx);
        drop(tx_guard);

        let weak_self = Arc::downgrade(self);
        let Some(shutdown_rx) = wallet.vsp_shutdown_ctx.done_rx() else {
            return;
        };
        if let Ok(handle) = thread::Builder::new()
            .name("vsp-fee-job".to_string())
            .spawn(move || run_fee_job_timer(weak_self, rx, shutdown_rx))
        {
            let mut h_guard = self
                .worker_handle
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(old) = h_guard.replace(handle) {
                client.retire_handle(old);
            }
        }
    }

    fn stop_timer_only(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped = true;
        if let Some(tx) = self
            .timer_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(TimerCmd::Stop);
        }
    }

    fn take_worker_handle(&self) -> Option<JoinHandle<()>> {
        self.worker_handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn unlock_unbuilt_fee_tx(&self) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let Some(wallet) = client.wallet.upgrade() else {
            return;
        };
        let unbuilt_inputs: Vec<OutPoint> = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st
                .fee_tx
                .as_ref()
                .is_some_and(|tx| tx.tx_out.is_empty() && !tx.tx_in.is_empty())
            {
                st.fee_tx
                    .take()
                    .map(|tx| {
                        tx.tx_in
                            .into_iter()
                            .map(|inp| inp.previous_out_point)
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        };
        for op in unbuilt_inputs {
            wallet.unlock_outpoint(&op.hash, op.index);
        }
    }

    fn remove(&self, reason: &str) {
        self.stop_timer_only();
        self.unlock_unbuilt_fee_tx();
        if let Some(client) = self.client.upgrade() {
            if let Some(l) = &client.log {
                l.info(&format!(
                    "Ticket {} is {reason}; removing from VSP client",
                    self.ticket.hash()
                ));
            }
            let removed = client
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.ticket.hash());
            if let Some(job) = removed
                && let Some(handle) = job.take_worker_handle()
            {
                client.retire_handle(handle);
            } else if let Some(handle) = self.take_worker_handle() {
                client.retire_handle(handle);
            }
        }
    }

    fn removed_expired_or_spent(&self) -> bool {
        if self.ticket.expired() {
            self.remove("expired");
            return true;
        }
        if self.ticket.spent() {
            self.remove("spent");
            return true;
        }
        false
    }

    fn run_task(self: &Arc<Self>, task: JobTask) {
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let Some(wallet) = client.wallet.upgrade() else {
            return;
        };
        if wallet.vsp_shutdown_ctx.is_done() {
            return;
        }
        let ctx = wallet.vsp_shutdown_ctx.clone();
        let res = match task {
            JobTask::ReconcilePayment => self.reconcile_payment(&ctx),
            JobTask::ConfirmPayment => self.confirm_payment(&ctx),
        };
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match res {
            Ok(()) => st.err = None,
            Err(err) => {
                let msg = err.to_string();
                st.err = Some(msg.clone());
                drop(st);
                if let Some(l) = &client.log {
                    l.error(&format!(
                        "Ticket {}: {}: {msg}",
                        self.ticket.hash(),
                        task.name()
                    ));
                }
            }
        }
    }

    fn receive_fee_address(&self, ctx: &Ctx) -> Result<(), AnyError> {
        if self.removed_expired_or_spent() {
            return Err(AnyError::new(ERR_FEE_PROCESSING_STOPPED));
        }
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;
        let wallet = client
            .wallet
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;

        let req = FeeAddressRequest {
            timestamp: unix_now(),
            ticket_hash: self.ticket.hash().to_string(),
            ticket_hex: marshal_tx_hex(self.ticket.raw_tx())?,
            parent_hex: marshal_tx_hex(self.ticket.parent_tx())?,
        };
        let resp = client
            .http
            .fee_address(ctx, &req, self.ticket.commitment_addr())
            .map_err(vsp_err_to_any)?;

        let fee_addr = decode_address(&resp.fee_address, wallet.chain_params())
            .map_err(|err| AnyError::new(format!("server fee address invalid: {err}")))?;
        let fee = Amount(resp.fee_amount);
        if fee.0 <= 0 {
            return Err(AnyError::new(format!(
                "server fee amount must be positive: {fee}"
            )));
        }
        if let Some(l) = &client.log {
            l.info(&format!("VSP requires fee {fee}"));
        }
        if fee > self.policy.max_fee {
            return Err(AnyError::new(format!(
                "server fee amount too high: {fee} > {}",
                self.policy.max_fee
            )));
        }

        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.fee = fee;
        st.fee_addr = Some(fee_addr);
        Ok(())
    }

    fn make_fee_tx(&self, ctx: &Ctx, fee_tx_arg: Option<MsgTx>) -> Result<(), AnyError> {
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;
        let wallet = client
            .wallet
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;

        let (mut fee, mut fee_addr, existing_tx) = {
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            (st.fee, st.fee_addr.clone(), st.fee_tx.clone())
        };

        let mut tx = if let Some(etx) = existing_tx {
            if !etx.tx_out.is_empty() {
                return Ok(());
            }
            etx
        } else if let Some(arg) = fee_tx_arg {
            arg
        } else {
            new_msg_tx()
        };

        // OQ2 (a) / Q12 fix: request a fresh fee address whenever fee <= 0 or
        // fee_addr is absent (eliminates the Go fee = -1 / nil feeAddr crash).
        if fee.0 <= 0 || fee_addr.is_none() {
            self.receive_fee_address(ctx)?;
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            fee = st.fee;
            fee_addr = st.fee_addr.clone();
        }
        let fee_addr = fee_addr
            .ok_or_else(|| AnyError::new("server fee address missing after feeaddress request"))?;

        let had_prereserved_inputs = !tx.tx_in.is_empty();
        if let Err(err) = wallet.create_vsp_payment(
            ctx,
            &mut tx,
            fee,
            &fee_addr,
            self.policy.fee_acct,
            self.policy.change_acct,
        ) {
            if had_prereserved_inputs {
                for inp in &tx.tx_in {
                    wallet.unlock_outpoint(
                        &inp.previous_out_point.hash,
                        inp.previous_out_point.index,
                    );
                }
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if st.fee_tx.as_ref().is_some_and(|t| t.tx_out.is_empty()) {
                    st.fee_tx = None;
                }
            }
            return Err(AnyError::new(format!(
                "unable to create VSP fee tx for ticket {}: {err}",
                self.ticket.hash()
            )));
        }

        let fee_hash = tx.tx_hash();
        self.ticket
            .update_fee_paid(fee_hash, client.url(), client.pub_key())?;

        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.fee_tx = Some(tx);
        st.fee_hash = fee_hash;
        Ok(())
    }

    fn submit_payment(&self, ctx: &Ctx) -> Result<(), VspSubmitError> {
        if self.removed_expired_or_spent() {
            return Err(VspSubmitError::Other(AnyError::new(
                ERR_FEE_PROCESSING_STOPPED,
            )));
        }
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| VspSubmitError::Other(AnyError::new(ERR_FEE_PROCESSING_STOPPED)))?;
        let wallet = client
            .wallet
            .upgrade()
            .ok_or_else(|| VspSubmitError::Other(AnyError::new(ERR_FEE_PROCESSING_STOPPED)))?;

        let needs_make = {
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.fee_tx.as_ref().is_none_or(|tx| tx.tx_out.is_empty())
        };
        if needs_make {
            self.make_fee_tx(ctx, None).map_err(VspSubmitError::Other)?;
        }

        let (fee_tx, fee_hash) = {
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let tx = st
                .fee_tx
                .clone()
                .ok_or_else(|| VspSubmitError::Other(AnyError::new("missing fee transaction")))?;
            (tx, st.fee_hash)
        };

        let vote_choices = self
            .ticket
            .agenda_choices()
            .map_err(VspSubmitError::Other)?;
        let fee_tx_hex = marshal_tx_hex(&fee_tx).map_err(VspSubmitError::Other)?;

        let req = PayFeeRequest {
            timestamp: unix_now(),
            ticket_hash: self.ticket.hash().to_string(),
            fee_tx: fee_tx_hex,
            voting_key: self.ticket.voting_key().to_string(),
            vote_choices,
            tspend_policy: self.ticket.tspend_policy(),
            treasury_policy: self.ticket.treasury_key_policy(),
        };

        match client
            .http
            .pay_fee(ctx, &req, self.ticket.commitment_addr())
        {
            Ok(_) => {
                if let Some(l) = &client.log {
                    l.info(&format!("Successfully processed {}", self.ticket.hash()));
                }
                Ok(())
            }
            Err(err) => {
                if let Some(l) = &client.log {
                    l.error(&format!(
                        "VSP fee payment for ticket {} failed: {err}",
                        self.ticket.hash()
                    ));
                }
                let api_code = err.api_code();
                if api_code == Some(ErrorCode::FEE_EXPIRED) {
                    if let Err(abandon_err) = wallet.abandon_transaction(&fee_hash)
                        && let Some(l) = &client.log
                    {
                        l.error(&format!("Error abandoning expired fee tx {abandon_err}"));
                    }
                    // Phase 9 OQ2 (a) / Q12 fix: clear fee and fee_addr alongside
                    // fee_tx/fee_hash so the next reconcile fetches a fresh feeaddress.
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.fee = Amount(0);
                    st.fee_addr = None;
                    st.fee_tx = None;
                    st.fee_hash = Hash::default();
                }
                let wrapped = AnyError::new(format!("payfee: {err}"));
                match api_code {
                    Some(code) => Err(VspSubmitError::Api { code, err: wrapped }),
                    None => Err(VspSubmitError::Other(wrapped)),
                }
            }
        }
    }

    fn reconcile_payment(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        if self.removed_expired_or_spent() {
            return Err(AnyError::new(ERR_FEE_PROCESSING_STOPPED));
        }
        let client = self
            .client
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;
        let wallet = client
            .wallet
            .upgrade()
            .ok_or_else(|| AnyError::new(ERR_FEE_PROCESSING_STOPPED))?;

        let exec_guard = self.acquire_exec(ctx)?;
        if self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fee_submitted
        {
            drop(exec_guard);
            return self.confirm_payment(ctx);
        }

        let needs_make = {
            let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.fee_tx.as_ref().is_none_or(|tx| tx.tx_out.is_empty())
        };
        if needs_make && let Err(err) = self.make_fee_tx(ctx, None) {
            if err
                .to_string()
                .contains(ErrorCode::TICKET_CANNOT_VOTE.default_message())
            {
                self.remove("ticket cannot vote");
                return Err(err);
            }
            // Phase 9 OQ2 (a) / QK-0282 / Q14 fix: reschedule on transient
            // makeFeeTx / DB errors instead of idling permanently.
            self.schedule(Some(JobTask::ReconcilePayment));
            return Err(err);
        }

        let submit_res = self.submit_payment(ctx);
        let fee_hash = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fee_hash;

        match submit_res {
            Ok(()) => {
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .fee_submitted = true;
                if fee_hash != Hash::default() {
                    if let Err(err) = wallet.set_published(&fee_hash, true) {
                        self.schedule(Some(JobTask::ReconcilePayment));
                        return Err(err);
                    }
                    if let Err(err) =
                        self.ticket
                            .update_fee_paid(fee_hash, client.url(), client.pub_key())
                    {
                        self.schedule(Some(JobTask::ReconcilePayment));
                        return Err(err);
                    }
                }
                drop(exec_guard);
                self.confirm_payment(ctx)
            }
            Err(VspSubmitError::Api {
                code: ErrorCode::FEE_ALREADY_RECEIVED,
                ..
            }) => {
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .fee_submitted = true;
                if fee_hash != Hash::default() {
                    if let Err(err) = wallet.set_published(&fee_hash, true) {
                        self.schedule(Some(JobTask::ReconcilePayment));
                        return Err(err);
                    }
                    if let Err(err) =
                        self.ticket
                            .update_fee_paid(fee_hash, client.url(), client.pub_key())
                    {
                        self.schedule(Some(JobTask::ReconcilePayment));
                        return Err(err);
                    }
                }
                drop(exec_guard);
                self.confirm_payment(ctx)
            }
            Err(VspSubmitError::Api {
                code: ErrorCode::INVALID_FEE_TX | ErrorCode::CANNOT_BROADCAST_FEE,
                err,
            }) => {
                if let Err(db_err) = self
                    .ticket
                    .update_fee_errored(client.url(), client.pub_key())
                {
                    self.schedule(Some(JobTask::ReconcilePayment));
                    return Err(db_err);
                }
                {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.fee = Amount(0);
                    st.fee_addr = None;
                    st.fee_hash = Hash::default();
                    st.fee_tx = None;
                }
                self.schedule(Some(JobTask::ReconcilePayment));
                Err(err)
            }
            Err(VspSubmitError::Api {
                code: ErrorCode::TICKET_CANNOT_VOTE,
                err,
            }) => {
                self.remove("ticket cannot vote");
                Err(err)
            }
            Err(VspSubmitError::Api { err, .. }) | Err(VspSubmitError::Other(err)) => {
                self.schedule(Some(JobTask::ReconcilePayment));
                Err(err)
            }
        }
    }

    fn confirm_payment(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        if self.removed_expired_or_spent() {
            return Ok(());
        }
        let Some(client) = self.client.upgrade() else {
            return Ok(());
        };

        let status = match client.status(ctx, &self.ticket) {
            Ok(s) => s,
            Err(err) => {
                if let Some(l) = &client.log {
                    l.warn(&format!(
                        "Rescheduling status check for {}: VSP err: {err}",
                        self.ticket.hash()
                    ));
                }
                self.schedule(Some(JobTask::ConfirmPayment));
                return Ok(());
            }
        };

        match status.fee_tx_status.as_str() {
            "received" => {
                self.schedule(Some(JobTask::ConfirmPayment));
            }
            "broadcast" => {
                if let Some(l) = &client.log {
                    l.info(&format!(
                        "VSP has broadcast the fee tx for {}",
                        self.ticket.hash()
                    ));
                }
                self.schedule(Some(JobTask::ConfirmPayment));
            }
            "confirmed" => {
                let mut fee_hash = self
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .fee_hash;
                // Avoid zeroing stored fee hash when job lacked a local copy (Q13).
                if fee_hash == Hash::default()
                    && !status.fee_tx_hash.is_empty()
                    && let Ok(parsed) = parse_hash_str(&status.fee_tx_hash)
                {
                    fee_hash = parsed;
                }
                if let Err(err) =
                    self.ticket
                        .update_fee_confirmed(fee_hash, client.url(), client.pub_key())
                {
                    if let Some(l) = &client.log {
                        l.warn(&format!(
                            "Rescheduling status check for {}: db err: {err}",
                            self.ticket.hash()
                        ));
                    }
                    self.schedule(Some(JobTask::ConfirmPayment));
                    return Ok(());
                }
                self.remove("confirmed by VSP");
            }
            "error" => {
                if let Some(l) = &client.log {
                    l.warn(&format!(
                        "VSP failed to broadcast feetx for {} -- restarting payment",
                        self.ticket.hash()
                    ));
                }
                {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.fee_submitted = false;
                    st.fee = Amount(0);
                    st.fee_addr = None;
                    st.fee_hash = Hash::default();
                    st.fee_tx = None;
                }
                self.schedule(Some(JobTask::ReconcilePayment));
            }
            other => {
                if let Some(l) = &client.log {
                    l.warn(&format!(
                        "VSP responded with unknown FeeTxStatus {} for {}",
                        go_quote(other),
                        self.ticket.hash()
                    ));
                }
                // Phase 9 OQ2 (a) / Q14: keep polling rather than idling forever.
                self.schedule(Some(JobTask::ConfirmPayment));
            }
        }
        Ok(())
    }
}

enum VspSubmitError {
    Api { code: ErrorCode, err: AnyError },
    Other(AnyError),
}

fn run_fee_job_timer(
    weak_job: Weak<VspFeePayment>,
    cmd_rx: Receiver<TimerCmd>,
    shutdown_rx: Receiver<()>,
) {
    let mut pending: Option<(Instant, JobTask)> = None;
    loop {
        if let Some((deadline, task)) = pending {
            let now = Instant::now();
            if now >= deadline {
                pending = None;
                let Some(job) = weak_job.upgrade() else {
                    return;
                };
                if job
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .stopped
                {
                    return;
                }
                job.run_task(task);
                continue;
            }
            let wait = deadline.saturating_duration_since(now);
            let tick = crossbeam_channel::after(wait);
            select! {
                recv(shutdown_rx) -> _ => return,
                recv(cmd_rx) -> msg => match msg {
                    Ok(TimerCmd::Schedule { delay, task }) => {
                        let deadline = Instant::now().checked_add(delay).unwrap_or_else(Instant::now);
                        pending = Some((deadline, task));
                    }
                    Ok(TimerCmd::Stop) | Err(_) => return,
                },
                recv(tick) -> _ => {
                    pending = None;
                    let Some(job) = weak_job.upgrade() else {
                        return;
                    };
                    if job.state.lock().unwrap_or_else(PoisonError::into_inner).stopped {
                        return;
                    }
                    job.run_task(task);
                }
            }
        } else {
            select! {
                recv(shutdown_rx) -> _ => return,
                recv(cmd_rx) -> msg => match msg {
                    Ok(TimerCmd::Schedule { delay, task }) => {
                        let deadline = Instant::now().checked_add(delay).unwrap_or_else(Instant::now);
                        pending = Some((deadline, task));
                    }
                    Ok(TimerCmd::Stop) | Err(_) => return,
                },
            }
        }
    }
}

/// Go's `wallet.VSPClient` (`wallet/vsp.go`): manages HTTP calls and per-ticket
/// background fee-payment jobs for one VSP.
pub struct VspClient {
    wallet: Weak<Wallet>,
    http: VspHttpClient,
    policy: VspPolicy,
    log: Option<SubsystemLogger>,
    jobs: Mutex<BTreeMap<Hash, Arc<VspFeePayment>>>,
    retired_handles: Mutex<Vec<JoinHandle<()>>>,
    jitter_override: Mutex<Option<Duration>>,
}

impl std::fmt::Debug for VspClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VspClient")
            .field("url", &self.http.url())
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl VspClient {
    /// Canonical base URL of this VSP client.
    #[must_use]
    pub fn url(&self) -> &str {
        self.http.url()
    }

    /// Configured 32-byte Ed25519 public key of this VSP.
    #[must_use]
    pub fn pub_key(&self) -> &[u8] {
        self.http.pub_key()
    }

    /// Configured fee policy for this client.
    #[must_use]
    pub fn policy(&self) -> VspPolicy {
        self.policy
    }

    /// Overrides the random fee-timer jitter with a fixed delay (intended for
    /// deterministic integration tests).
    pub fn set_jitter_override(&self, jitter: Option<Duration>) {
        *self
            .jitter_override
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = jitter;
    }

    fn retire_handle(&self, handle: JoinHandle<()>) {
        let mut guard = self
            .retired_handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Opportunistically reap already-finished handles so long-running
        // daemons never accumulate handles.
        let mut still_running = Vec::with_capacity(guard.len().saturating_add(1));
        for h in guard.drain(..) {
            if h.is_finished() && h.thread().id() != thread::current().id() {
                let _ = h.join();
            } else {
                still_running.push(h);
            }
        }
        still_running.push(handle);
        *guard = still_running;
    }

    /// Stops all active fee-payment jobs and joins their worker threads cleanly
    /// (Phase 9 OQ6 (a)).
    pub fn stop(&self) {
        let jobs: Vec<Arc<VspFeePayment>> = {
            let mut map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            let out: Vec<_> = map.values().cloned().collect();
            map.clear();
            out
        };
        let mut handles = Vec::new();
        for job in jobs {
            job.stop_timer_only();
            job.unlock_unbuilt_fee_tx();
            if let Some(h) = job.take_worker_handle() {
                handles.push(h);
            }
        }
        {
            let mut retired = self
                .retired_handles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            handles.append(&mut *retired);
        }
        let me = thread::current().id();
        for h in handles {
            if h.thread().id() != me {
                let _ = h.join();
            }
        }
    }

    /// `GET /api/v3/vspinfo`, returning `feepercentage`.
    ///
    /// # Errors
    ///
    /// Returns any HTTP, signature, or decode error from `purse-vsp`.
    pub fn fee_percentage(&self, ctx: &Ctx) -> Result<f64, AnyError> {
        let info = self.http.vsp_info(ctx).map_err(vsp_err_to_any)?;
        Ok(info.fee_percentage)
    }

    fn status(
        &self,
        ctx: &Ctx,
        ticket: &VspTicket,
    ) -> Result<TicketStatusResponse, VspClientError> {
        let req = TicketStatusRequest {
            ticket_hash: ticket.hash().to_string(),
        };
        self.http.ticket_status(ctx, &req, ticket.commitment_addr())
    }

    /// Get-or-create the in-memory fee-payment job for `ticket` (spec 11 §5.8.2).
    ///
    /// Pass `initial_task = None` when the caller is about to run a synchronous
    /// pass on the returned job (e.g. `process`) so a background timer cannot
    /// fire concurrently with the synchronous `feeaddress`/`payfee` roundtrip.
    fn fee_payment(
        self: &Arc<Self>,
        ticket: Arc<VspTicket>,
        paid_confirmed: bool,
        initial_task: Option<JobTask>,
    ) -> Arc<VspFeePayment> {
        let hash = ticket.hash();
        if let Some(existing) = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&hash)
            .cloned()
        {
            return existing;
        }

        let mut init_state = FeePaymentState {
            fee: Amount(0),
            fee_addr: None,
            fee_hash: Hash::default(),
            fee_tx: None,
            fee_submitted: false,
            state: VspFeeState::Unknown,
            err: None,
            stopped: false,
        };

        if ticket.spent() {
            init_state.state = VspFeeState::TicketSpent;
        } else if let Ok(fee_hash) = ticket.fee_hash() {
            match ticket.fee_tx() {
                Ok(fee_tx) => {
                    init_state.fee_tx = Some(fee_tx);
                    init_state.fee_hash = fee_hash;
                    if !paid_confirmed
                        && ticket
                            .update_fee_started(fee_hash, self.url(), self.pub_key())
                            .is_ok()
                    {
                        init_state.state = VspFeeState::Unprocessed;
                        init_state.fee = Amount(-1);
                    }
                }
                Err(err) => {
                    init_state.err = Some(format!("fee transaction not found in wallet: {err}"));
                }
            }
        }

        let candidate = Arc::new(VspFeePayment {
            client: Arc::downgrade(self),
            ticket,
            policy: self.policy,
            state: Mutex::new(init_state),
            exec_busy: Mutex::new(false),
            exec_cv: Condvar::new(),
            timer_tx: Mutex::new(None),
            worker_handle: Mutex::new(None),
        });

        let (winner, inserted) = {
            let mut map = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = map.get(&hash).cloned() {
                (existing, false)
            } else {
                map.insert(hash, Arc::clone(&candidate));
                (candidate, true)
            }
        };

        if inserted && let Some(task) = initial_task {
            winner.schedule(Some(task));
        }
        winner
    }

    /// Go's `(*VSPClient).Process` (`wallet/vsp.go:221-287`, spec 11 §5.8.3,
    /// Phase 9 OQ2 (a) & OQ3 (a)): synchronous first pass of VSP fee payment.
    ///
    /// - On `feeaddress` or `make_fee_tx` failure: writes status `errored`,
    ///   logs the error on `VSPC` (OQ2 (a) / Q38), keeps the reconcile timer
    ///   armed, and returns `Ok(())` so ticket purchases are never aborted.
    /// - On clean synchronous `payfee` 200 OK (OQ3 (a)): marks the fee tx
    ///   published, updates status `paid`, and directly schedules
    ///   `confirm_payment` (replacing the reconcile timer and avoiding a
    ///   spurious duplicate `payfee` request).
    pub fn process(
        self: &Arc<Self>,
        ctx: &Ctx,
        ticket: Arc<VspTicket>,
        fee_tx: Option<MsgTx>,
    ) -> Result<(), AnyError> {
        let status = match ticket.vsp_ticket_info() {
            Ok(info) => Some(info),
            Err(err) if err.is_kind(Kind::NotExist) => None,
            Err(err) => return Err(err),
        };

        let fee_status = status
            .as_ref()
            .map_or(VSP_FEE_PROCESS_STARTED, |info| info.fee_tx_status);

        match fee_status {
            VSP_FEE_PROCESS_STARTED | VSP_FEE_PROCESS_ERRORED => {
                // Do not arm the background reconcile timer until the
                // synchronous pass completes so a slow HTTP roundtrip cannot
                // race with reconcile_payment and send duplicate feeaddress /
                // payfee requests.
                let fp = self.fee_payment(Arc::clone(&ticket), false, None);
                let _exec_guard = fp.acquire_exec(ctx)?;
                // Another concurrent `process` or background `reconcile_payment`
                // pass on this job may have already submitted the fee while we
                // waited for the per-job execution lock.
                if fp
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .fee_submitted
                {
                    return Ok(());
                }
                if let Some(tx) = fee_tx.clone() {
                    let mut st = fp.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if st.fee_tx.is_none() {
                        st.fee_tx = Some(tx);
                    }
                }
                if let Err(err) = fp.receive_fee_address(ctx) {
                    if let Some(l) = &self.log {
                        l.error(&format!(
                            "Ticket {}: feeaddress failed: {err}",
                            ticket.hash()
                        ));
                    }
                    // Clear any pre-reserved unbuilt fee_tx so callers that
                    // unlock inputs on error cannot leave stale inputs in state.
                    {
                        let mut st = fp.state.lock().unwrap_or_else(PoisonError::into_inner);
                        if st.fee_tx.as_ref().is_some_and(|tx| tx.tx_out.is_empty()) {
                            st.fee_tx = None;
                        }
                    }
                    fp.schedule(Some(JobTask::ReconcilePayment));
                    return ticket.update_fee_errored(self.url(), self.pub_key());
                }
                if let Err(err) = fp.make_fee_tx(ctx, fee_tx) {
                    if let Some(l) = &self.log {
                        l.error(&format!(
                            "Ticket {}: makeFeeTx failed: {err}",
                            ticket.hash()
                        ));
                    }
                    fp.schedule(Some(JobTask::ReconcilePayment));
                    return ticket.update_fee_errored(self.url(), self.pub_key());
                }
                match fp.submit_payment(ctx) {
                    Ok(())
                    | Err(VspSubmitError::Api {
                        code: ErrorCode::FEE_ALREADY_RECEIVED,
                        ..
                    }) => {
                        // Phase 9 OQ3 (a): mark fee tx published and advance
                        // directly to confirm_payment instead of sending a
                        // duplicate payfee on the next timer tick.
                        let fee_hash = {
                            let mut st = fp.state.lock().unwrap_or_else(PoisonError::into_inner);
                            st.fee_submitted = true;
                            st.fee_hash
                        };
                        if fee_hash != Hash::default()
                            && let Some(w) = self.wallet.upgrade()
                        {
                            if let Err(err) = w.set_published(&fee_hash, true)
                                && let Some(l) = &self.log
                            {
                                l.warn(&format!(
                                    "Ticket {}: failed to mark fee tx {fee_hash} published: {err}",
                                    ticket.hash()
                                ));
                            }
                            if let Err(err) =
                                ticket.update_fee_paid(fee_hash, self.url(), self.pub_key())
                                && let Some(l) = &self.log
                            {
                                l.warn(&format!(
                                    "Ticket {}: failed to persist fee-paid status for {fee_hash}: {err}",
                                    ticket.hash()
                                ));
                            }
                        }
                        fp.schedule(Some(JobTask::ConfirmPayment));
                        Ok(())
                    }
                    Err(VspSubmitError::Api {
                        code: ErrorCode::INVALID_FEE_TX | ErrorCode::CANNOT_BROADCAST_FEE,
                        err,
                    }) => {
                        {
                            let mut st = fp.state.lock().unwrap_or_else(PoisonError::into_inner);
                            st.fee = Amount(0);
                            st.fee_addr = None;
                            st.fee_hash = Hash::default();
                            st.fee_tx = None;
                        }
                        if let Err(db_err) = ticket.update_fee_errored(self.url(), self.pub_key())
                            && let Some(l) = &self.log
                        {
                            l.warn(&format!(
                                "Ticket {}: failed to persist fee-errored status: {db_err}",
                                ticket.hash()
                            ));
                        }
                        fp.schedule(Some(JobTask::ReconcilePayment));
                        Err(err)
                    }
                    Err(VspSubmitError::Api {
                        code: ErrorCode::TICKET_CANNOT_VOTE,
                        err,
                    }) => {
                        fp.remove("ticket cannot vote");
                        Err(err)
                    }
                    Err(VspSubmitError::Api { err, .. }) | Err(VspSubmitError::Other(err)) => {
                        fp.schedule(Some(JobTask::ReconcilePayment));
                        Err(err)
                    }
                }
            }
            VSP_FEE_PROCESS_PAID => {
                if let Some(info) = &status
                    && !info.host.is_empty()
                    && info.host != self.url()
                {
                    return Err(AnyError::new(
                        "ticket already paid or confirmed with another vsp",
                    ));
                }
                let fp = self.fee_payment(ticket, true, None);
                fp.confirm_payment(ctx)
            }
            _ => Ok(()),
        }
    }

    /// Go's `(*VSPClient).ProcessUnprocessedTickets` (`wallet/vsp.go:118-142`):
    /// processes every ticket not already tracked in parallel, waiting for all
    /// workers to complete and logging any errors on `VSPC`.
    pub fn process_unprocessed_tickets(self: &Arc<Self>, ctx: &Ctx, tickets: Vec<Arc<VspTicket>>) {
        let mut handles = Vec::new();
        for ticket in tickets {
            let already_tracked = self
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&ticket.hash());
            if already_tracked {
                continue;
            }
            let client = Arc::clone(self);
            let worker_ctx = ctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("vsp-unprocessed".to_string())
                .spawn(move || {
                    if let Err(err) = client.process(&worker_ctx, ticket, None)
                        && let Some(l) = &client.log
                    {
                        l.error(&err.to_string());
                    }
                })
            {
                handles.push(h);
            }
        }
        for h in handles {
            let _ = h.join();
        }
    }

    /// Go's `(*VSPClient).ProcessManagedTickets` (`wallet/vsp.go:148-211`,
    /// spec 11 §5.8.4): queries `ticketstatus` for each ticket not already in
    /// `jobs`, updating DB status and creating recovery jobs as needed.
    ///
    /// # Errors
    ///
    /// Aborts and returns `Kind::Locked` if signing fails because the wallet
    /// is locked, or returns malformed-hash / DB update errors.
    pub fn process_managed_tickets(
        self: &Arc<Self>,
        ctx: &Ctx,
        tickets: Vec<Arc<VspTicket>>,
    ) -> Result<(), AnyError> {
        for ticket in tickets {
            let already_tracked = self
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&ticket.hash());
            if already_tracked {
                if let Some(l) = &self.log {
                    l.debug(&format!(
                        "Ticket {} already added to vsp client",
                        ticket.hash()
                    ));
                }
                continue;
            }

            let status = match self.status(ctx, &ticket) {
                Ok(s) => s,
                Err(err) => {
                    if err.is_locked() {
                        return Err(vsp_err_to_any(err));
                    }
                    if err.api_code() == Some(ErrorCode::UNKNOWN_TICKET) {
                        if let Some(l) = &self.log {
                            l.debug(&format!("Ticket {} not known by vsp", ticket.hash()));
                        }
                    } else if let Some(l) = &self.log {
                        l.debug(&format!(
                            "Ticket {} not added to vsp client, vsp status error: {err}",
                            ticket.hash()
                        ));
                    }
                    continue;
                }
            };

            if status.fee_tx_status == "confirmed" {
                let fee_hash = parse_hash_str(&status.fee_tx_hash)?;
                ticket.update_fee_confirmed(fee_hash, self.url(), self.pub_key())?;
                if let Some(l) = &self.log {
                    l.debug(&format!(
                        "Ticket {} already confirmed by vsp",
                        ticket.hash()
                    ));
                }
                continue;
            }

            if !status.fee_tx_hash.is_empty() {
                let fee_hash = parse_hash_str(&status.fee_tx_hash)?;
                ticket.update_fee_paid(fee_hash, self.url(), self.pub_key())?;
                let _ = self.fee_payment(ticket, true, Some(JobTask::ReconcilePayment));
            } else {
                let _ = self.fee_payment(ticket, false, Some(JobTask::ReconcilePayment));
            }
        }
        Ok(())
    }

    /// Go's `(*VSPClient).SetVoteChoice` (`wallet/vsp.go:293-360`, spec 11
    /// §5.10): compares `choices`, `tspend_policy`, and `treasury_policy`
    /// against the VSP's stored preferences via `ticketstatus`, calling
    /// `setvotechoices` only when at least one provided entry differs.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Locked` from `ticketstatus`, or any error from
    /// `setvotechoices`. Non-locked `ticketstatus` errors are logged and return
    /// `Ok(())` matching Go.
    pub fn set_vote_choice(
        &self,
        ctx: &Ctx,
        ticket: &VspTicket,
        choices: &BTreeMap<String, String>,
        tspend_policy: &BTreeMap<String, String>,
        treasury_policy: &BTreeMap<String, String>,
    ) -> Result<(), AnyError> {
        let status = match self.status(ctx, ticket) {
            Ok(s) => s,
            Err(err) => {
                if err.is_locked() {
                    return Err(vsp_err_to_any(err));
                }
                if let Some(l) = &self.log {
                    l.error(&format!(
                        "Could not check status of VSP ticket {}: {err}",
                        ticket.hash()
                    ));
                }
                return Ok(());
            }
        };

        let mut update = false;
        for (k, v) in choices {
            if status.vote_choices.get(k) != Some(v) {
                update = true;
                break;
            }
        }
        if !update {
            for (k, v) in tspend_policy {
                if status.tspend_policy.get(k) != Some(v) {
                    update = true;
                    break;
                }
            }
        }
        if !update {
            for (k, v) in treasury_policy {
                if status.treasury_policy.get(k) != Some(v) {
                    update = true;
                    break;
                }
            }
        }

        if !update {
            if let Some(l) = &self.log {
                l.debug(&format!(
                    "VSP already has correct vote choices for ticket {}",
                    ticket.hash()
                ));
            }
            return Ok(());
        }

        if let Some(l) = &self.log {
            l.debug(&format!(
                "Updating vote choices on VSP for ticket {}",
                ticket.hash()
            ));
        }

        let req = SetVoteChoicesRequest {
            timestamp: unix_now(),
            ticket_hash: ticket.hash().to_string(),
            vote_choices: choices.clone(),
            tspend_policy: tspend_policy.clone(),
            treasury_policy: treasury_policy.clone(),
        };
        let _ = self
            .http
            .set_vote_choices(ctx, &req, ticket.commitment_addr())
            .map_err(vsp_err_to_any)?;
        Ok(())
    }

    /// Go's `(*VSPClient).RemoveTicket`: stops and removes the fee-payment job
    /// for `ticket_hash` if tracked.
    pub fn remove_ticket(&self, ticket_hash: Hash, reason: &str) {
        let job = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&ticket_hash)
            .cloned();
        if let Some(fp) = job {
            fp.remove(reason);
        }
    }

    /// Go's `(*VSPClient).TrackedTickets`: returns a deterministic snapshot
    /// (ordered by ticket hash) of all currently tracked fee-payment jobs.
    #[must_use]
    pub fn tracked_tickets(&self) -> Vec<VspTicketInfo> {
        let jobs: Vec<Arc<VspFeePayment>> = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let mut out = Vec::with_capacity(jobs.len());
        for fp in jobs {
            let st = fp.state.lock().unwrap_or_else(PoisonError::into_inner);
            out.push(VspTicketInfo {
                ticket_hash: fp.ticket.hash(),
                commitment_addr: fp.ticket.commitment_addr().clone(),
                voting_addr: fp.ticket.voting_addr().clone(),
                state: st.state,
                fee: st.fee,
                fee_hash: st.fee_hash,
            });
        }
        out
    }
}

impl Wallet {
    /// Go's `(*Wallet).NewVSPTicket` (`wallet/vspticket.go:41-98`, spec 11
    /// §5.7): loads ticket and parent transactions, validates 3-output `SStx`
    /// structure, extracts voting and commitment addresses, and exports the
    /// voting WIF private key.
    ///
    /// # Errors
    ///
    /// Follows Go's exact check ordering and error texts (`Kind::NotExist`,
    /// `Kind::Locked`, `Kind::WatchingOnly`, or plain validation messages).
    pub fn new_vsp_ticket(self: &Arc<Self>, hash: Hash) -> Result<Arc<VspTicket>, AnyError> {
        let (txs, not_found, err) = self.get_transactions_by_hashes(&[hash]);
        if let Some(err) = err {
            return Err(AnyError::new(format!("failed to retrieve ticket: {err}")));
        }
        if !not_found.is_empty() || txs.is_empty() {
            return Err(e!(
                Kind::NotExist,
                "failed to retrieve ticket: transaction(s) not found"
            )
            .into());
        }
        let raw_tx = txs.into_iter().next().expect("checked non-empty");
        if !is_sstx(&raw_tx) {
            return Err(AnyError::new(format!("{hash} is not a ticket")));
        }
        if raw_tx.tx_out.len() != 3 {
            return Err(AnyError::new(format!(
                "ticket {hash} has multiple commitments"
            )));
        }

        let params = self.chain_params();
        let out0 = &raw_tx.tx_out[0];
        let (_, addrs) = stdscript::extract_addrs(out0.version, &out0.pk_script, params);
        if addrs.len() != 1 {
            return Err(AnyError::new(format!(
                "cannot parse voting addr for ticket {hash}"
            )));
        }
        let voting_addr = addrs.into_iter().next().expect("len == 1");
        if voting_addr.voting_rights_script().is_none() {
            return Err(AnyError::new(format!(
                "address cannot be used for voting rights: {}",
                voting_addr.encode()
            )));
        }

        let commitment_addr = addr_from_sstx_pk_scr_commitment(&raw_tx.tx_out[1].pk_script, params)
            .map_err(|err| AnyError::new(format!("cannot parse commitment address: {err}")))?;

        let voting_key = self.dump_wif_private_key(&voting_addr)?;

        let parent_hash = raw_tx.tx_in[0].previous_out_point.hash;
        let (parent_txs, parent_missing, err) = self.get_transactions_by_hashes(&[parent_hash]);
        if let Some(err) = err {
            return Err(AnyError::new(format!(
                "failed to retrieve parent {parent_hash} of ticket: {err}"
            )));
        }
        if !parent_missing.is_empty() || parent_txs.is_empty() {
            return Err(e!(
                Kind::NotExist,
                format!(
                    "failed to retrieve parent {parent_hash} of ticket: transaction(s) not found"
                )
            )
            .into());
        }
        let parent_tx = parent_txs.into_iter().next().expect("checked non-empty");

        Ok(Arc::new(VspTicket {
            hash,
            raw_tx,
            parent_tx,
            commitment_addr,
            voting_addr,
            voting_key,
            wallet: Arc::downgrade(self),
            heights: Mutex::new((0, 0)),
        }))
    }

    /// Go's `(*Wallet).CreateVspPayment` (`wallet/wallet.go:4665-4762`, spec
    /// 11 §5.9, Phase 9 OQ8 (a)): completes, signs, marks unpublished, and
    /// stores `tx` as a VSP fee transaction.
    ///
    /// # Errors
    ///
    /// Returns reservation, insufficient input (`input < fee`), change-address,
    /// signing, or store errors.
    pub fn create_vsp_payment(
        &self,
        ctx: &Ctx,
        tx: &mut MsgTx,
        fee: Amount,
        fee_addr: &Address,
        fee_acct: u32,
        change_acct: u32,
    ) -> Result<(), AnyError> {
        self.create_vsp_payment_with(
            ctx,
            tx,
            fee,
            fee_addr,
            fee_acct,
            change_acct,
            &mut ProcessRandom,
        )
    }

    /// [`Self::create_vsp_payment`] with an explicit [`RandomSource`] for
    /// deterministic change-output position randomization in tests.
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors CreateVspPayment plus explicit RandomSource for deterministic testing"
    )]
    pub fn create_vsp_payment_with(
        &self,
        ctx: &Ctx,
        tx: &mut MsgTx,
        fee: Amount,
        fee_addr: &Address,
        fee_acct: u32,
        change_acct: u32,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<(), AnyError> {
        if fee.0 <= 0 {
            return Err(AnyError::new(format!(
                "invalid VSP fee amount: {fee} (must be positive)"
            )));
        }
        let log = self.wallet_logger();
        let mut _unlock_guard = None;
        if tx.tx_in.is_empty() {
            let inputs = self
                .reserve_outputs_for_amount(fee_acct, fee, 1, rng)
                .map_err(|err| AnyError::new(format!("unable to reserve outputs: {err}")))?;
            for input in &inputs {
                tx.tx_in
                    .push(new_tx_in(input.outpoint, input.prev_out.value));
            }
            _unlock_guard = Some(UnlockInputsGuard {
                wallet: self,
                inputs,
            });
        }

        let total_input: i64 = tx
            .tx_in
            .iter()
            .map(|i| i.value_in)
            .fold(0i64, i64::wrapping_add);
        if total_input < fee.0 {
            return Err(AnyError::new(format!(
                "not enough input value to pay fee: {} < {fee}",
                Amount(total_input)
            )));
        }

        let change_addr = match self.new_change_address(ctx, change_acct) {
            Ok(a) => a,
            Err(err) => {
                if let Some(l) = &log {
                    l.warn(&format!("Failed to get new change address: {err}"));
                }
                return Err(err);
            }
        };

        let (fee_ver, fee_script) = fee_addr.payment_script();
        tx.tx_out.clear();
        tx.tx_out.push(TxOut {
            value: fee.0,
            version: fee_ver,
            pk_script: fee_script,
        });

        let sig_sizes = vec![REDEEM_P2PKH_SIG_SCRIPT_SIZE; tx.tx_in.len()];
        let est = estimate_serialize_size(&sig_sizes, &tx.tx_out, P2PKH_PK_SCRIPT_SIZE);
        let relay_fee = self.relay_fee();
        let mining_fee = purse_txrules::fee_for_serialize_size(relay_fee, est);
        let change = Amount(total_input.wrapping_sub(fee.0).wrapping_sub(mining_fee.0));

        if !purse_txrules::is_dust_amount(change, P2PKH_PK_SCRIPT_SIZE, relay_fee) {
            let (change_ver, change_script) = change_addr.payment_script();
            tx.tx_out.push(TxOut {
                value: change.0,
                version: change_ver,
                pk_script: change_script,
            });
            // Randomize change output position against the fee output.
            let n = tx.tx_out.len();
            if n > 1 {
                let mut buf = [0u8; 4];
                if rng.fill(&mut buf).is_ok() {
                    let target = (u32::from_le_bytes(buf) as usize)
                        .checked_rem(n)
                        .unwrap_or(0);
                    tx.tx_out.swap(target, n.saturating_sub(1));
                }
            }
        }

        let fee_hash = tx.tx_hash();
        let (sig_errs, sign_res) = self.sign_transaction(
            tx,
            SIG_HASH_ALL,
            &PrevScripts::new(),
            &BTreeMap::new(),
            &HashMap::new(),
        );
        if let Err(err) = sign_res {
            if let Some(l) = &log {
                l.error(&format!("Failed to sign transaction: {err}"));
                for se in &sig_errs {
                    l.error(&format!("\t{}", se.error));
                }
            }
            return Err(err);
        }
        if let Some(last) = sig_errs.last() {
            if let Some(l) = &log {
                l.error(&format!("Failed to sign transaction: {}", last.error));
                for se in &sig_errs {
                    l.error(&format!("\t{}", se.error));
                }
            }
            return Err(last.error.clone());
        }

        self.set_published(&fee_hash, false)?;
        self.add_transaction(ctx, tx)?;
        Ok(())
    }

    /// Go's `VSPFeeHashForTicket` (`wallet/wallet.go:5650-5668`): returns the
    /// non-zero fee transaction hash for `ticket_hash`, or `Kind::NotExist`
    /// when no record exists or the stored fee hash is all-zero.
    pub fn vsp_fee_hash_for_ticket(&self, ticket_hash: &Hash) -> Result<Hash, AnyError> {
        let fee_hash = self.store().view(|tx| -> Result<Hash, AnyError> {
            let mut r = tx;
            let row = get_vsp_ticket_row(&mut r, &Hash32(ticket_hash.0))?;
            Ok(Hash(row.fee_hash.0))
        })?;
        if fee_hash == Hash::default() {
            return Err(e!(Kind::NotExist).into());
        }
        Ok(fee_hash)
    }

    /// Go's `IsVSPTicketConfirmed` (`wallet/wallet.go:5686-5703`): returns
    /// `true` iff the ticket's persisted VSP fee status is `confirmed` (`3`).
    pub fn is_vsp_ticket_confirmed(&self, ticket_hash: &Hash) -> Result<bool, AnyError> {
        self.store().view(|tx| -> Result<bool, AnyError> {
            let mut r = tx;
            let row = get_vsp_ticket_row(&mut r, &Hash32(ticket_hash.0))?;
            Ok(row.fee_status == VSP_FEE_PROCESS_CONFIRMED)
        })
    }

    /// Go's `GetVSPTicketsByFeeStatus` (`wallet/wallet.go:5611-5631`): returns
    /// all ticket hashes with `fee_status`, in deterministic hash order.
    pub fn get_vsp_tickets_by_fee_status(&self, fee_status: i64) -> Result<Vec<Hash>, AnyError> {
        const OP: Op = Op::new("wallet.GetVSPTicketsByFeeStatus");
        self.store()
            .view(|tx| -> Result<Vec<Hash>, AnyError> {
                let mut r = tx;
                let rows = get_vsp_tickets_by_fee_status(&mut r, fee_status)?;
                Ok(rows.into_iter().map(|(h, _)| Hash(h.0)).collect())
            })
            .map_err(|err| AnyError::from(e!(OP, err)))
    }

    /// Go's `UnprocessedTickets` (`wallet/wallet.go:5755-5790`, Phase 9 OQ8 (a)):
    /// unspent unexpired tickets with no non-zero fee hash and not confirmed.
    pub fn unprocessed_tickets(self: &Arc<Self>) -> Result<Vec<Arc<VspTicket>>, AnyError> {
        let mut hashes = Vec::new();
        self.for_unspent_unexpired_tickets(|hash| {
            let include = self.store().view(|tx| -> Result<bool, AnyError> {
                let mut r = tx;
                match get_vsp_ticket_row(&mut r, &Hash32(hash.0)) {
                    Ok(row) => {
                        let has_fee_hash = Hash(row.fee_hash.0) != Hash::default();
                        let confirmed = row.fee_status == VSP_FEE_PROCESS_CONFIRMED;
                        Ok(!has_fee_hash && !confirmed)
                    }
                    Err(err) if err.is_kind(Kind::NotExist) => Ok(true),
                    Err(err) => Err(err),
                }
            })?;
            if include {
                hashes.push(*hash);
            }
            Ok(())
        })?;

        let mut tickets = Vec::with_capacity(hashes.len());
        for h in hashes {
            tickets.push(self.new_vsp_ticket(h)?);
        }
        Ok(tickets)
    }

    /// Go's `ProcessedTickets` (`wallet/wallet.go:5795-5828`, Phase 9 OQ8 (a)):
    /// unspent unexpired tickets that have a local `vsp` record and are not
    /// confirmed.
    pub fn processed_tickets(self: &Arc<Self>) -> Result<Vec<Arc<VspTicket>>, AnyError> {
        let mut hashes = Vec::new();
        self.for_unspent_unexpired_tickets(|hash| {
            let confirmed = match self.is_vsp_ticket_confirmed(hash) {
                Ok(c) => c,
                Err(err) if err.is_kind(Kind::NotExist) => return Ok(()),
                Err(err) => return Err(err),
            };
            if !confirmed {
                hashes.push(*hash);
            }
            Ok(())
        })?;

        let mut tickets = Vec::with_capacity(hashes.len());
        for h in hashes {
            tickets.push(self.new_vsp_ticket(h)?);
        }
        Ok(tickets)
    }

    /// Go's `(*Wallet).NewVSPClient` (`wallet/vsp.go:60-103`, Phase 9 OQ5 (a)):
    /// validates `cfg` and constructs a [`VspClient`] without registering it
    /// in the wallet's client map.
    pub fn new_vsp_client(
        self: &Arc<Self>,
        cfg: VspClientConfig,
    ) -> Result<Arc<VspClient>, AnyError> {
        self.new_vsp_client_with_ca(cfg, None)
    }

    /// [`Self::new_vsp_client`] with optional extra CA PEM certificates for
    /// custom-CA TLS verification in tests.
    pub fn new_vsp_client_with_ca(
        self: &Arc<Self>,
        cfg: VspClientConfig,
        extra_ca_pem: Option<Vec<u8>>,
    ) -> Result<Arc<VspClient>, AnyError> {
        if cfg.url.is_empty() {
            return Err(AnyError::new("vsp url can not be null"));
        }
        if cfg.pub_key.is_empty() {
            return Err(AnyError::new("vsp pubkey can not be null"));
        }
        let pub_key = base64_std_decode(&cfg.pub_key).map_err(AnyError::new)?;

        let weak_wallet = Arc::downgrade(self);
        let sign: SignFn = Arc::new(move |_ctx, msg, addr| {
            let w = weak_wallet
                .upgrade()
                .ok_or_else(|| AnyError::new("wallet has been closed"))?;
            w.sign_message(msg, addr)
        });

        let log = self.vsp_logger();
        let mut http_cfg = VspHttpClientConfig::new(cfg.url, pub_key, sign);
        http_cfg.dialer = self.dialer();
        http_cfg.log = log.clone();
        http_cfg.extra_ca_pem = extra_ca_pem;

        let http = VspHttpClient::new(http_cfg).map_err(vsp_err_to_any)?;
        Ok(Arc::new(VspClient {
            wallet: Arc::downgrade(self),
            http,
            policy: cfg.policy,
            log,
            jobs: Mutex::new(BTreeMap::new()),
            retired_handles: Mutex::new(Vec::new()),
            jitter_override: Mutex::new(None),
        }))
    }

    /// Go's `(*Wallet).VSP` (`wallet/vspclientloader.go:12-26`, Phase 9 OQ5 (a)):
    /// gets or creates a [`VspClient`] keyed by the canonicalized URL
    /// (`normalize_vsp_url`). First caller wins per canonical URL.
    pub fn vsp(self: &Arc<Self>, cfg: VspClientConfig) -> Result<Arc<VspClient>, AnyError> {
        self.vsp_with_ca(cfg, None)
    }

    /// [`Self::vsp`] with optional extra CA PEM certificates for tests.
    pub fn vsp_with_ca(
        self: &Arc<Self>,
        cfg: VspClientConfig,
        extra_ca_pem: Option<Vec<u8>>,
    ) -> Result<Arc<VspClient>, AnyError> {
        if cfg.url.is_empty() {
            return Err(AnyError::new("vsp url can not be null"));
        }
        let key = normalize_vsp_url(&cfg.url).map_err(AnyError::new)?;
        {
            let map = self
                .vsp_clients
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = map.get(&key).cloned() {
                return Ok(existing);
            }
        }
        let client = self.new_vsp_client_with_ca(cfg, extra_ca_pem)?;
        let mut map = self
            .vsp_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(key).or_insert_with(|| Arc::clone(&client));
        Ok(Arc::clone(entry))
    }

    /// Go's `(*Wallet).LookupVSP` (`wallet/vspclientloader.go:28-38`, Phase 9
    /// OQ5 (a)): looks up a registered VSP client by canonicalized URL.
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` (`VSP client for "<host>" not found`) if absent.
    pub fn lookup_vsp(&self, host: &str) -> Result<Arc<VspClient>, AnyError> {
        let key = normalize_vsp_url(host).unwrap_or_else(|_| host.to_string());
        let map = self
            .vsp_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        map.get(&key).cloned().ok_or_else(|| {
            e!(
                Kind::NotExist,
                format!("VSP client for {} not found", go_quote(host))
            )
            .into()
        })
    }

    /// Go's `(*Wallet).AllVSPs` (`wallet/vspclientloader.go:40-49`): returns a
    /// deterministic snapshot of all registered VSP clients.
    #[must_use]
    pub fn all_vsps(&self) -> BTreeMap<String, Arc<VspClient>> {
        self.vsp_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops all registered VSP clients, cancels their shared shutdown context,
    /// and joins all background fee-payment timer threads (Phase 9 OQ6 (a)).
    pub fn stop_vsp_clients(&self) {
        if let Some(cancel) = self
            .vsp_shutdown_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            cancel.cancel();
        }
        let clients: Vec<Arc<VspClient>> = self
            .vsp_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for c in clients {
            c.stop();
        }
    }

    /// Removes a pruned unmined ticket from every registered VSP client under
    /// `vsp_clients` lock (fixing Go Q25 unsynchronized map iteration).
    pub(crate) fn remove_pruned_ticket_from_vsps(&self, hash: &Hash) {
        let clients: Vec<Arc<VspClient>> = self
            .vsp_clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for c in clients {
            c.remove_ticket(*hash, "pruned");
        }
    }
}
