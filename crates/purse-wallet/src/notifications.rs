// Copyright (c) 2015-2016 The btcsuite developers
// Copyright (c) 2016-2024 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet [`NotificationServer`] (dcrwallet `wallet/notifications.go`,
//! ADR-0015 / D11, OQ5 (b), and OQ6 (a)).
//!
//! Five notification streams are served:
//! - [`TransactionNotificationsClient`] — bounded byte-counted queue (ADR-0015).
//! - [`AccountNotificationsClient`] — bounded byte-counted queue (ADR-0015).
//! - [`RemovedTransactionNotificationsClient`] — bounded byte-counted queue
//!   (ADR-0015, OQ6 (a)).
//! - [`ConfirmationNotificationsClient`] — bounded byte-counted queue
//!   (ADR-0015 Decision item 6: `watch` and tip changes do not block on
//!   delivery; QK-0529 empty batch on tip change preserved).
//! - [`MainTipChangedNotificationsClient`] — zero-capacity rendezvous channel
//!   (ADR-0015 Decision item 8: keeps Go's exact back-pressure for the
//!   in-process ticket buyer).
//!
//! # Byte accounting and overflow (ADR-0015)
//!
//! Each bounded client has a per-client cap (default
//! [`DEFAULT_CLIENT_QUEUE_CAP_BYTES`], 8 MiB) and all bounded clients share a
//! process-wide budget (default [`DEFAULT_GLOBAL_QUEUE_BUDGET_BYTES`], 256 MiB).
//! A notification value shared across multiple clients is charged to the global
//! budget **once** when generated and released automatically via RAII
//! ([`NotificationItem`]) when the last subscriber (or gRPC bridge) drops it.
//!
//! Pushing a notification never blocks on any bounded client:
//! - If pushing would exceed a target client's per-client cap, that client's
//!   queue is dropped, the client is removed, and its [`RecvError::Overflow`]
//!   signals `ResourceExhausted` to the caller.
//! - If pushing would exceed the global budget, the client holding the most
//!   queued bytes across all bounded streams (the furthest-behind client) is
//!   evicted and marked overflowed repeatedly until the push fits.
//!
//! # Rulings
//!
//! - **OQ5 (b) (QK-0199 / QK-0235):** [`NotificationServer::discard_staged_tx_notification`]
//!   clears any staged `current_tx_ntfn` when a `ChainSwitch` transaction rolls
//!   back or fails, preventing phantom block notifications from leaking into a
//!   later switch.
//! - **OQ6 (a) (QK-0208 / QK-0212):** `TransactionNotifications.new_balances`
//!   is computed from `purse-store`'s `Balances` running sums (O(touched
//!   accounts), sorted ascending by account number per ADR-0012 Rule 3(a)), and
//!   `RemovedTransactionNotifications` is preserved.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::ops::{Bound, Deref};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_wire::BlockHeader;
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_hdkeychain::HARDENED_KEY_START;
use purse_store::{
    BalanceClass, BalanceKey, Balances as BalanceSums, Hash32, Store, UnminedCredits,
    UnminedInputs, Unpublished,
};
use purse_udb::Manager;
use purse_udb::addrmgr::{AccountProperties as UdbAccountProperties, MAX_ACCOUNT_NUM, StoreRead};
use purse_udb::txstore::{TxDetails, TxRead, TxStore};

use crate::ctx::{AfterFuncStop, Ctx};
use crate::maturity::confirms;
use crate::queries::{Block, TransactionSummary, make_tx_summary_with_parts};

/// Default per-client byte cap for bounded notification queues (8 MiB,
/// ADR-0015 Decision item 3).
pub const DEFAULT_CLIENT_QUEUE_CAP_BYTES: usize = 8 * 1024 * 1024;

/// Default total byte budget across all bounded notification streams of a
/// [`NotificationServer`] (256 MiB, ADR-0015 Decision item 3).
pub const DEFAULT_GLOBAL_QUEUE_BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// Minimum queue accounting charge per message so even an empty
/// [`ConfirmationBatch`] (QK-0529) cannot accumulate unboundedly on a stalled
/// client.
const MIN_MESSAGE_CHARGE_BYTES: usize = 32;

/// Approximate memory footprint per watched tx hash entry in
/// [`ConfClientInner::watched`], used to bound watched sets against
/// `client_cap_bytes`.
const WATCHED_ENTRY_BYTES: usize = 64;

/// Queue limits for a [`NotificationServer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationLimits {
    /// Maximum queued bytes per bounded client before that client overflows.
    pub client_cap_bytes: usize,
    /// Maximum live bytes across all bounded clients (queued plus in-flight
    /// [`NotificationItem`]s held by delivery bridges), with shared values
    /// charged once.
    pub global_budget_bytes: usize,
}

impl Default for NotificationLimits {
    fn default() -> Self {
        Self {
            client_cap_bytes: DEFAULT_CLIENT_QUEUE_CAP_BYTES,
            global_budget_bytes: DEFAULT_GLOBAL_QUEUE_BUDGET_BYTES,
        }
    }
}

/// Why a bounded notification client overflowed (ADR-0015 Decision item 4,
/// mapped to gRPC `ResourceExhausted`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowReason {
    /// Adding `incoming_bytes` to `queued_bytes` would exceed the per-client
    /// cap `cap_bytes`.
    ClientCap {
        /// Configured per-client byte cap.
        cap_bytes: usize,
        /// Bytes queued on this client before the push.
        queued_bytes: usize,
        /// Encoded byte size of the incoming notification.
        incoming_bytes: usize,
    },
    /// Evicted as the furthest-behind client (or unable to fit) when the
    /// global budget `budget_bytes` was exceeded.
    GlobalBudget {
        /// Configured global byte budget.
        budget_bytes: usize,
        /// Global bytes live when eviction occurred.
        used_bytes: usize,
        /// Encoded byte size of the incoming notification.
        incoming_bytes: usize,
    },
}

impl fmt::Display for OverflowReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::ClientCap {
                cap_bytes,
                queued_bytes,
                incoming_bytes,
            } => write!(
                f,
                "notification client queue overflowed per-client cap ({queued_bytes} + {incoming_bytes} > {cap_bytes} bytes)"
            ),
            Self::GlobalBudget {
                budget_bytes,
                used_bytes,
                incoming_bytes,
            } => write!(
                f,
                "notification client evicted under global budget ({used_bytes} + {incoming_bytes} > {budget_bytes} bytes)"
            ),
        }
    }
}

/// Error returned when receiving from a notification client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvError {
    /// The client closed (`done()`) or the server shut down.
    Closed,
    /// The client's queue overflowed (maps to gRPC `ResourceExhausted`,
    /// ADR-0015 / QK-0737).
    Overflow(OverflowReason),
    /// The client's [`Ctx`] was cancelled (Go's `context.Canceled`).
    Canceled,
}

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("notification client closed"),
            Self::Overflow(reason) => write!(f, "{reason}"),
            Self::Canceled => f.write_str("context canceled"),
        }
    }
}

impl std::error::Error for RecvError {}

/// RAII token keeping a notification's byte charge accounted against the
/// global notification budget (and optionally a client's per-client cap) until
/// a delivery bridge hands the marshaled message to its transport (ADR-0015).
pub struct NotificationBudgetGuard {
    _global: Arc<GlobalBudgetCharge>,
    client_charge: Option<(Arc<AtomicUsize>, usize)>,
}

impl Drop for NotificationBudgetGuard {
    fn drop(&mut self) {
        if let Some((ref bridge_bytes, size_bytes)) = self.client_charge {
            bridge_bytes.fetch_sub(size_bytes, Ordering::AcqRel);
        }
    }
}

struct GlobalBudgetCharge {
    size_bytes: usize,
    global_used: Arc<AtomicUsize>,
}

impl Drop for GlobalBudgetCharge {
    fn drop(&mut self) {
        self.global_used
            .fetch_sub(self.size_bytes, Ordering::AcqRel);
    }
}

/// Shared, budget-tracked notification value (ADR-0015 Decision item 3).
///
/// Dropping the last clone of a [`NotificationItem`] (and any
/// [`NotificationBudgetGuard`] derived from it) releases its `size_bytes` from
/// the server's global byte budget, allowing a gRPC bridge to hold the guard
/// until transport write quota returns.
pub struct NotificationItem<T> {
    inner: Arc<BudgetedInner<T>>,
}

struct BudgetedInner<T> {
    value: T,
    charge: Arc<GlobalBudgetCharge>,
}

impl<T> Clone for NotificationItem<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Deref for NotificationItem<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner.value
    }
}

impl<T: fmt::Debug> fmt::Debug for NotificationItem<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotificationItem")
            .field("size_bytes", &self.inner.charge.size_bytes)
            .field("value", &self.inner.value)
            .finish()
    }
}

impl<T> NotificationItem<T> {
    fn new_charged(value: T, size_bytes: usize, global_used: Arc<AtomicUsize>) -> Self {
        global_used.fetch_add(size_bytes, Ordering::AcqRel);
        Self {
            inner: Arc::new(BudgetedInner {
                value,
                charge: Arc::new(GlobalBudgetCharge {
                    size_bytes,
                    global_used,
                }),
            }),
        }
    }

    /// Encoded byte size charged against the client cap and global budget.
    pub fn size_bytes(&self) -> usize {
        self.inner.charge.size_bytes
    }

    /// Extracts an RAII guard that keeps this item's global byte charge alive
    /// without retaining the underlying payload `T`.
    #[must_use]
    pub fn budget_guard(&self) -> NotificationBudgetGuard {
        NotificationBudgetGuard {
            _global: Arc::clone(&self.inner.charge),
            client_charge: None,
        }
    }
}

/// Go's `wallet.AccountBalance` (`wallet/notifications.go:470-473`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountBalance {
    /// Account number.
    pub account: u32,
    /// Total (zero-confirmation) unspent balance of the account.
    pub total_balance: Amount,
}

/// Go's `wallet.TransactionNotifications` (`wallet/notifications.go:376-382`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransactionNotifications {
    /// Newly attached blocks in ascending height order.
    pub attached_blocks: Vec<Block>,
    /// Detached blocks in reverse order mined (tip down to fork).
    pub detached_blocks: Vec<BlockHeader>,
    /// Newly recorded unmined transactions (empty for attached-block
    /// notifications).
    pub unmined_transactions: Vec<TransactionSummary>,
    /// Hashes of all transactions still unmined after the change.
    pub unmined_transaction_hashes: Vec<Hash>,
    /// Updated total balances for affected accounts, sorted ascending by
    /// account number (OQ6 (a), ADR-0012 Rule 3(a)).
    pub new_balances: Vec<AccountBalance>,
}

/// Go's `wallet.RemovedTransactionNotification` (`wallet/notifications.go:526-528`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovedTransactionNotification {
    /// Hash of the removed transaction.
    pub tx_hash: Hash,
}

/// Go's `wallet.AccountNotification` (`wallet/notifications.go:592-598`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountNotification {
    /// Account number.
    pub account_number: u32,
    /// Account name bytes.
    pub account_name: Vec<u8>,
    /// External branch key count (`min(HARDENED_KEY_START, last_used + gap_limit)`
    /// for BIP0044 accounts, `0` otherwise).
    pub external_key_count: u32,
    /// Internal branch key count (`min(HARDENED_KEY_START, last_used + gap_limit)`
    /// for BIP0044 accounts, `0` otherwise).
    pub internal_key_count: u32,
    /// Number of imported keys in this account.
    pub imported_key_count: u32,
}

/// Go's `wallet.MainTipChangedNotification` (`wallet/notifications.go:678-682`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainTipChangedNotification {
    /// Newly attached main-chain block hashes, sorted by increasing height.
    pub attached_blocks: Vec<Hash>,
    /// Detached block hashes, sorted by increasing height.
    pub detached_blocks: Vec<Hash>,
    /// New main-chain tip height.
    pub new_height: i32,
}

/// Go's `wallet.ConfirmationNotification` (`wallet/notifications.go:809-814`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfirmationNotification {
    /// Watched transaction hash.
    pub tx_hash: Hash,
    /// Current confirmations, or `-1` if unknown, removed, or stake-invalidated.
    pub confirmations: i32,
    /// Main-chain block hash when `confirmations >= 1`, else `None`.
    pub block_hash: Option<Hash>,
    /// Main-chain block height when `confirmations >= 1`, else `-1`.
    pub block_height: i32,
}

/// One batch pushed onto a [`ConfirmationNotificationsClient`] queue.
#[derive(Clone, Debug)]
pub struct ConfirmationBatch {
    /// Confirmation statuses for the watched transactions (sorted by hash
    /// bytes on tip-change processing; request order on immediate `watch`).
    pub results: Vec<ConfirmationNotification>,
    /// Database error encountered while evaluating confirmations, if any.
    pub error: Option<AnyError>,
}

fn tx_summary_encoded_size(s: &TransactionSummary) -> usize {
    // Protobuf TransactionDetails: 32-byte hash + serialized tx + inputs +
    // outputs + fee/timestamp/type varints + field tags (~64 bytes fixed).
    let base = 64usize
        .saturating_add(s.transaction.len())
        .saturating_add(s.my_inputs.len().saturating_mul(24));
    let outputs: usize = s.my_outputs.iter().fold(0usize, |acc, o| {
        acc.saturating_add(48)
            .saturating_add(o.output_script.len())
            .saturating_add(o.address.as_ref().map_or(0, |a| a.to_string().len()))
    });
    base.saturating_add(outputs)
}

fn tx_notifications_encoded_size(n: &TransactionNotifications) -> usize {
    let attached: usize = n.attached_blocks.iter().fold(0usize, |acc, b| {
        let txs: usize = b.transactions.iter().fold(0usize, |tacc, t| {
            tacc.saturating_add(tx_summary_encoded_size(t))
        });
        // Header (80) + hash (34) + height/timestamp/tags (~16).
        acc.saturating_add(130).saturating_add(txs)
    });
    let detached = n.detached_blocks.len().saturating_mul(34);
    let unmined_txs: usize = n.unmined_transactions.iter().fold(0usize, |acc, t| {
        acc.saturating_add(tx_summary_encoded_size(t))
    });
    let unmined_hashes = n.unmined_transaction_hashes.len().saturating_mul(34);
    let balances = n.new_balances.len().saturating_mul(16);
    attached
        .saturating_add(detached)
        .saturating_add(unmined_txs)
        .saturating_add(unmined_hashes)
        .saturating_add(balances)
        .max(MIN_MESSAGE_CHARGE_BYTES)
}

fn account_notification_encoded_size(n: &AccountNotification) -> usize {
    24usize
        .saturating_add(n.account_name.len())
        .max(MIN_MESSAGE_CHARGE_BYTES)
}

const fn removed_tx_notification_encoded_size() -> usize {
    34
}

fn confirmation_batch_encoded_size(b: &ConfirmationBatch) -> usize {
    let per_item: usize = b.results.iter().fold(0usize, |acc, c| {
        let bh = if c.block_hash.is_some() { 34 } else { 0 };
        acc.saturating_add(48).saturating_add(bh)
    });
    let err_len = b.error.as_ref().map_or(0, |e| e.to_string().len());
    per_item
        .saturating_add(err_len)
        .max(MIN_MESSAGE_CHARGE_BYTES)
}

struct QueueState<T> {
    items: VecDeque<NotificationItem<T>>,
    queued_bytes: usize,
    overflowed: Option<OverflowReason>,
    closed: bool,
    canceled: bool,
}

impl<T> Default for QueueState<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            queued_bytes: 0,
            overflowed: None,
            closed: false,
            canceled: false,
        }
    }
}

struct ClientQueue<T> {
    id: u64,
    state: Mutex<QueueState<T>>,
    /// Bytes popped from `state.items` that are still buffered in a downstream
    /// transport bridge (held by [`NotificationBudgetGuard`]).
    bridge_bytes: Arc<AtomicUsize>,
    wake: Condvar,
}

impl<T> ClientQueue<T> {
    fn new(id: u64) -> Self {
        Self {
            id,
            state: Mutex::new(QueueState::default()),
            bridge_bytes: Arc::new(AtomicUsize::new(0)),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn queued_bytes(&self) -> usize {
        let q = self.lock().queued_bytes;
        q.saturating_add(self.bridge_bytes.load(Ordering::Acquire))
    }

    fn push(&self, item: NotificationItem<T>) {
        let mut st = self.lock();
        if st.closed || st.canceled || st.overflowed.is_some() {
            return;
        }
        st.queued_bytes = st.queued_bytes.saturating_add(item.size_bytes());
        st.items.push_back(item);
        self.wake.notify_one();
    }

    fn mark_overflow(&self, reason: OverflowReason) {
        let dropped = {
            let mut st = self.lock();
            if st.overflowed.is_none() {
                st.overflowed = Some(reason);
            }
            st.queued_bytes = 0;
            let items = std::mem::take(&mut st.items);
            self.wake.notify_all();
            items
        };
        drop(dropped);
    }

    fn is_terminated(&self) -> bool {
        let st = self.lock();
        st.closed || st.canceled || st.overflowed.is_some()
    }

    fn mark_closed(&self) {
        let dropped = {
            let mut st = self.lock();
            st.closed = true;
            st.queued_bytes = 0;
            let items = std::mem::take(&mut st.items);
            self.wake.notify_all();
            items
        };
        drop(dropped);
    }

    fn mark_canceled(&self) {
        let dropped = {
            let mut st = self.lock();
            st.canceled = true;
            st.queued_bytes = 0;
            let items = std::mem::take(&mut st.items);
            self.wake.notify_all();
            items
        };
        drop(dropped);
    }

    fn recv(&self) -> Result<NotificationItem<T>, RecvError> {
        let mut st = self.lock();
        loop {
            if st.canceled {
                return Err(RecvError::Canceled);
            }
            if let Some(reason) = st.overflowed {
                return Err(RecvError::Overflow(reason));
            }
            if let Some(item) = st.items.pop_front() {
                st.queued_bytes = st.queued_bytes.saturating_sub(item.size_bytes());
                return Ok(item);
            }
            if st.closed {
                return Err(RecvError::Closed);
            }
            st = self.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn recv_guarded(&self) -> Result<(NotificationItem<T>, NotificationBudgetGuard), RecvError> {
        let mut st = self.lock();
        loop {
            if st.canceled {
                return Err(RecvError::Canceled);
            }
            if let Some(reason) = st.overflowed {
                return Err(RecvError::Overflow(reason));
            }
            if let Some(item) = st.items.pop_front() {
                let sz = item.size_bytes();
                st.queued_bytes = st.queued_bytes.saturating_sub(sz);
                self.bridge_bytes.fetch_add(sz, Ordering::AcqRel);
                let guard = NotificationBudgetGuard {
                    _global: Arc::clone(&item.inner.charge),
                    client_charge: Some((Arc::clone(&self.bridge_bytes), sz)),
                };
                return Ok((item, guard));
            }
            if st.closed {
                return Err(RecvError::Closed);
            }
            st = self.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn try_recv(&self) -> Result<Option<NotificationItem<T>>, RecvError> {
        let mut st = self.lock();
        if st.canceled {
            return Err(RecvError::Canceled);
        }
        if let Some(reason) = st.overflowed {
            return Err(RecvError::Overflow(reason));
        }
        if let Some(item) = st.items.pop_front() {
            st.queued_bytes = st.queued_bytes.saturating_sub(item.size_bytes());
            return Ok(Some(item));
        }
        if st.closed {
            return Err(RecvError::Closed);
        }
        Ok(None)
    }
}

/// Wallet handles needed by [`NotificationServer`] without holding a cycle to
/// [`crate::Wallet`].
#[derive(Clone)]
pub(crate) struct WalletView {
    pub(crate) store: Arc<Store>,
    pub(crate) manager: Arc<Manager>,
    pub(crate) tx_store: TxStore,
    pub(crate) params: Params,
    pub(crate) gap_limit: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientKind {
    Transaction,
    Account,
    Removed,
    Confirmation,
}

struct ConfClientInner {
    id: u64,
    watched: Mutex<BTreeMap<Hash, i32>>,
    queue: Arc<ClientQueue<ConfirmationBatch>>,
    ctx: Ctx,
    stop_cb: Mutex<Option<AfterFuncStop>>,
}

impl ConfClientInner {
    fn clear_watched(&self) {
        self.watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

struct TipClientEntry {
    id: u64,
    tx: SyncSender<Arc<MainTipChangedNotification>>,
}

struct ServerState {
    next_id: u64,
    limits: NotificationLimits,
    tx_clients: Vec<Arc<ClientQueue<TransactionNotifications>>>,
    current_tx_ntfn: Option<TransactionNotifications>,
    account_clients: Vec<Arc<ClientQueue<AccountNotification>>>,
    removed_clients: Vec<Arc<ClientQueue<RemovedTransactionNotification>>>,
    conf_clients: Vec<Arc<ConfClientInner>>,
    tip_clients: Vec<TipClientEntry>,
}

impl ServerState {
    fn new(limits: NotificationLimits) -> Self {
        Self {
            next_id: 1,
            limits,
            tx_clients: Vec::new(),
            current_tx_ntfn: None,
            account_clients: Vec::new(),
            removed_clients: Vec::new(),
            conf_clients: Vec::new(),
            tip_clients: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    /// Finds and evicts the single bounded client holding the most queued bytes
    /// across all four bounded client kinds (tie-breaking by lowest client id).
    /// Returns `true` if a client was evicted.
    fn evict_furthest_behind(
        &mut self,
        budget_bytes: usize,
        used_bytes: usize,
        incoming_bytes: usize,
    ) -> bool {
        let mut best: Option<(usize, u64, ClientKind, usize)> = None;
        let mut consider = |kind: ClientKind, idx: usize, id: u64, bytes: usize| {
            if bytes == 0 {
                return;
            }
            let replace = match best {
                None => true,
                Some((best_bytes, best_id, _, _)) => {
                    bytes > best_bytes || (bytes == best_bytes && id < best_id)
                }
            };
            if replace {
                best = Some((bytes, id, kind, idx));
            }
        };

        for (i, c) in self.tx_clients.iter().enumerate() {
            consider(ClientKind::Transaction, i, c.id, c.queued_bytes());
        }
        for (i, c) in self.account_clients.iter().enumerate() {
            consider(ClientKind::Account, i, c.id, c.queued_bytes());
        }
        for (i, c) in self.removed_clients.iter().enumerate() {
            consider(ClientKind::Removed, i, c.id, c.queued_bytes());
        }
        for (i, c) in self.conf_clients.iter().enumerate() {
            consider(ClientKind::Confirmation, i, c.id, c.queue.queued_bytes());
        }

        let Some((_, _, kind, idx)) = best else {
            return false;
        };
        let reason = OverflowReason::GlobalBudget {
            budget_bytes,
            used_bytes,
            incoming_bytes,
        };
        match kind {
            ClientKind::Transaction => {
                let c = self.tx_clients.swap_remove(idx);
                c.mark_overflow(reason);
            }
            ClientKind::Account => {
                let c = self.account_clients.swap_remove(idx);
                c.mark_overflow(reason);
            }
            ClientKind::Removed => {
                let c = self.removed_clients.swap_remove(idx);
                c.mark_overflow(reason);
            }
            ClientKind::Confirmation => {
                let c = self.conf_clients.swap_remove(idx);
                c.clear_watched();
                c.queue.mark_overflow(reason);
            }
        }
        true
    }
}

struct ServerInner {
    wallet: WalletView,
    global_used: Arc<AtomicUsize>,
    state: Mutex<ServerState>,
}

impl ServerInner {
    fn lock(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn global_used(&self) -> usize {
        self.global_used.load(Ordering::Acquire)
    }

    /// Broadcasts `value` (charged `size_bytes` once against the global budget)
    /// to every client selected by `kind`, enforcing per-client caps and the
    /// global budget drop-furthest-behind policy (ADR-0015 Decision items 3 & 4).
    fn broadcast_tx(&self, st: &mut ServerState, value: TransactionNotifications) {
        if st.tx_clients.is_empty() {
            return;
        }
        let size = tx_notifications_encoded_size(&value);
        let limits = st.limits;
        // 1. Per-client cap check.
        let mut i = 0;
        while i < st.tx_clients.len() {
            let queued = st.tx_clients[i].queued_bytes();
            if queued.saturating_add(size) > limits.client_cap_bytes {
                let c = st.tx_clients.swap_remove(i);
                c.mark_overflow(OverflowReason::ClientCap {
                    cap_bytes: limits.client_cap_bytes,
                    queued_bytes: queued,
                    incoming_bytes: size,
                });
            } else {
                i = i.saturating_add(1);
            }
        }
        if st.tx_clients.is_empty() {
            return;
        }
        // 2. Global budget check: evict furthest-behind clients until it fits.
        while self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            if !st.evict_furthest_behind(limits.global_budget_bytes, used, size) {
                break;
            }
        }
        if st.tx_clients.is_empty() {
            return;
        }
        if self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            let reason = OverflowReason::GlobalBudget {
                budget_bytes: limits.global_budget_bytes,
                used_bytes: used,
                incoming_bytes: size,
            };
            for c in st.tx_clients.drain(..) {
                c.mark_overflow(reason);
            }
            return;
        }
        let item = NotificationItem::new_charged(value, size, Arc::clone(&self.global_used));
        for c in &st.tx_clients {
            c.push(item.clone());
        }
    }

    fn broadcast_account(&self, st: &mut ServerState, value: AccountNotification) {
        if st.account_clients.is_empty() {
            return;
        }
        let size = account_notification_encoded_size(&value);
        let limits = st.limits;
        let mut i = 0;
        while i < st.account_clients.len() {
            let queued = st.account_clients[i].queued_bytes();
            if queued.saturating_add(size) > limits.client_cap_bytes {
                let c = st.account_clients.swap_remove(i);
                c.mark_overflow(OverflowReason::ClientCap {
                    cap_bytes: limits.client_cap_bytes,
                    queued_bytes: queued,
                    incoming_bytes: size,
                });
            } else {
                i = i.saturating_add(1);
            }
        }
        if st.account_clients.is_empty() {
            return;
        }
        while self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            if !st.evict_furthest_behind(limits.global_budget_bytes, used, size) {
                break;
            }
        }
        if st.account_clients.is_empty() {
            return;
        }
        if self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            let reason = OverflowReason::GlobalBudget {
                budget_bytes: limits.global_budget_bytes,
                used_bytes: used,
                incoming_bytes: size,
            };
            for c in st.account_clients.drain(..) {
                c.mark_overflow(reason);
            }
            return;
        }
        let item = NotificationItem::new_charged(value, size, Arc::clone(&self.global_used));
        for c in &st.account_clients {
            c.push(item.clone());
        }
    }

    fn broadcast_removed(&self, st: &mut ServerState, value: RemovedTransactionNotification) {
        if st.removed_clients.is_empty() {
            return;
        }
        let size = removed_tx_notification_encoded_size();
        let limits = st.limits;
        let mut i = 0;
        while i < st.removed_clients.len() {
            let queued = st.removed_clients[i].queued_bytes();
            if queued.saturating_add(size) > limits.client_cap_bytes {
                let c = st.removed_clients.swap_remove(i);
                c.mark_overflow(OverflowReason::ClientCap {
                    cap_bytes: limits.client_cap_bytes,
                    queued_bytes: queued,
                    incoming_bytes: size,
                });
            } else {
                i = i.saturating_add(1);
            }
        }
        if st.removed_clients.is_empty() {
            return;
        }
        while self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            if !st.evict_furthest_behind(limits.global_budget_bytes, used, size) {
                break;
            }
        }
        if st.removed_clients.is_empty() {
            return;
        }
        if self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            let reason = OverflowReason::GlobalBudget {
                budget_bytes: limits.global_budget_bytes,
                used_bytes: used,
                incoming_bytes: size,
            };
            for c in st.removed_clients.drain(..) {
                c.mark_overflow(reason);
            }
            return;
        }
        let item = NotificationItem::new_charged(value, size, Arc::clone(&self.global_used));
        for c in &st.removed_clients {
            c.push(item.clone());
        }
    }

    /// Pushes a confirmation batch onto one confirmation client's queue under
    /// `st`, enforcing per-client cap and global budget.
    fn push_conf_batch(&self, st: &mut ServerState, client_id: u64, batch: ConfirmationBatch) {
        let Some(pos) = st.conf_clients.iter().position(|c| c.id == client_id) else {
            return;
        };
        if st.conf_clients[pos].ctx.is_done() || st.conf_clients[pos].queue.is_terminated() {
            let c = st.conf_clients.swap_remove(pos);
            c.clear_watched();
            return;
        }
        let size = confirmation_batch_encoded_size(&batch);
        let limits = st.limits;
        let queued = st.conf_clients[pos].queue.queued_bytes();
        if queued.saturating_add(size) > limits.client_cap_bytes {
            let c = st.conf_clients.swap_remove(pos);
            c.clear_watched();
            c.queue.mark_overflow(OverflowReason::ClientCap {
                cap_bytes: limits.client_cap_bytes,
                queued_bytes: queued,
                incoming_bytes: size,
            });
            return;
        }
        while self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            if !st.evict_furthest_behind(limits.global_budget_bytes, used, size) {
                break;
            }
        }
        let Some(pos) = st.conf_clients.iter().position(|c| c.id == client_id) else {
            // This client itself was evicted as furthest behind.
            return;
        };
        if self.global_used().saturating_add(size) > limits.global_budget_bytes {
            let used = self.global_used();
            let c = st.conf_clients.swap_remove(pos);
            c.clear_watched();
            c.queue.mark_overflow(OverflowReason::GlobalBudget {
                budget_bytes: limits.global_budget_bytes,
                used_bytes: used,
                incoming_bytes: size,
            });
            return;
        }
        let item = NotificationItem::new_charged(batch, size, Arc::clone(&self.global_used));
        st.conf_clients[pos].queue.push(item);
    }

    /// Marks a confirmation client canceled without blocking on `self.state`
    /// (safe to call from synchronous `Ctx::after_func` callbacks while
    /// `notify_main_chain_tip_changed` holds `self.state`), removing it
    /// immediately if the server mutex is uncontended or deferring cleanup to
    /// the next server operation.
    fn cancel_conf_client_nonblocking(&self, client: &ConfClientInner) {
        client.clear_watched();
        client.queue.mark_canceled();
        if let Ok(mut st) = self.state.try_lock()
            && let Some(pos) = st.conf_clients.iter().position(|c| c.id == client.id)
        {
            st.conf_clients.swap_remove(pos);
        }
    }
}

/// Computes Go's `NewBalances` for `accounts` from `purse-store`'s `Balances`
/// running sums (OQ6 (a), O(touched accounts), sorted ascending by account
/// number per ADR-0012 Rule 3(a)), excluding unpublished unmined credits so
/// the result matches Go's `totalBalances` / `UnspentOutputs`.
fn total_balances_for_accounts<R: TxRead + ?Sized>(
    r: &mut R,
    accounts: &BTreeSet<u32>,
) -> Result<Vec<AccountBalance>, AnyError> {
    let mut out = Vec::with_capacity(accounts.len());
    for &account in accounts {
        let lo = BalanceKey {
            account,
            class: BalanceClass::MinedRegular,
        };
        let hi = BalanceKey {
            account,
            class: BalanceClass::Locked,
        };
        let rows = r
            .rows::<BalanceSums>(
                Bound::Included(&lo),
                Bound::Excluded(&hi),
                false,
                usize::MAX,
            )
            .map_err(|e| AnyError::new(e.to_string()))?;
        let mut sum: i64 = 0;
        for (key, row) in rows {
            if matches!(
                key.class,
                BalanceClass::UnminedRegularUnpublished | BalanceClass::UnminedCoinbaseUnpublished
            ) {
                continue;
            }
            sum = sum.wrapping_add(row.sum);
        }
        out.push(AccountBalance {
            account,
            total_balance: Amount(sum),
        });
    }

    // Fast path: when no unpublished transactions exist (common case), the
    // running sums above are already exact. Otherwise subtract any unspent
    // unpublished stake/ticket/treasury credits whose BalanceClass merges
    // published and unpublished unmined outputs.
    let has_unpublished = !r
        .keys::<Unpublished>(Bound::Unbounded, Bound::Unbounded, false, 1)
        .map_err(|e| AnyError::new(e.to_string()))?
        .is_empty();
    if has_unpublished && !accounts.is_empty() {
        let urows = r
            .rows::<UnminedCredits>(Bound::Unbounded, Bound::Unbounded, false, usize::MAX)
            .map_err(|e| AnyError::new(e.to_string()))?;
        for (op, m) in urows {
            if !accounts.contains(&m.account) {
                continue;
            }
            if !matches!(
                m.class,
                BalanceClass::VotingAuthority
                    | BalanceClass::UnminedStakeGen
                    | BalanceClass::UnminedTicketChange
                    | BalanceClass::UnminedTreasuryGen
            ) {
                continue;
            }
            if r.contains::<UnminedInputs>(&op)
                .map_err(|e| AnyError::new(e.to_string()))?
            {
                continue;
            }
            if r.contains::<Unpublished>(&op.hash)
                .map_err(|e| AnyError::new(e.to_string()))?
                && let Ok(idx) = out.binary_search_by_key(&m.account, |ab| ab.account)
            {
                out[idx].total_balance = Amount(out[idx].total_balance.0.wrapping_sub(m.amount));
            }
        }
    }
    Ok(out)
}

fn collect_relevant_accounts(accounts: &mut BTreeSet<u32>, txs: &[TransactionSummary]) {
    for tx in txs {
        for d in &tx.my_inputs {
            accounts.insert(d.previous_account);
        }
        for c in &tx.my_outputs {
            accounts.insert(c.account);
        }
    }
}

/// Evaluates confirmations for one transaction hash at `tip_height`, matching
/// Go's `Watch` and `process` (`wallet/notifications.go:832-872`, `:928-968`).
fn eval_confirmation<R: TxRead + ?Sized>(
    r: &mut R,
    tx_store: &TxStore,
    hash: Hash,
    tip_height: i32,
) -> Result<ConfirmationNotification, AnyError> {
    let confs = match tx_store.tx_block_height(r, &Hash32(hash.0)) {
        Ok(height) => {
            if tip_height > height && height > 0 {
                let details = tx_store.tx_details(r, &Hash32(hash.0))?;
                let (_, invalidated) =
                    tx_store.block_in_main_chain(r, &details.block.block.hash)?;
                if invalidated {
                    -1
                } else {
                    confirms(height, tip_height)
                }
            } else {
                confirms(height, tip_height)
            }
        }
        Err(err) if err.is_kind(Kind::NotExist) => -1,
        Err(err) => return Err(err),
    };
    let mut ntfn = ConfirmationNotification {
        tx_hash: hash,
        confirmations: confs,
        block_hash: None,
        block_height: -1,
    };
    if confs > 0 {
        let height = tx_store.tx_block_height(r, &Hash32(hash.0))?;
        let bh = tx_store.get_main_chain_block_hash_for_height(r, height)?;
        ntfn.block_hash = Some(Hash(bh.0));
        ntfn.block_height = height;
    }
    Ok(ntfn)
}

/// Wallet notification server (`wallet/notifications.go`, ADR-0015 / D11).
#[derive(Clone)]
pub struct NotificationServer {
    inner: Arc<ServerInner>,
}

impl fmt::Debug for NotificationServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotificationServer")
            .field("limits", &self.limits())
            .field("global_used_bytes", &self.inner.global_used())
            .finish()
    }
}

impl NotificationServer {
    pub(crate) fn new(wallet: WalletView, limits: NotificationLimits) -> Self {
        Self {
            inner: Arc::new(ServerInner {
                wallet,
                global_used: Arc::new(AtomicUsize::new(0)),
                state: Mutex::new(ServerState::new(limits)),
            }),
        }
    }

    /// Current queue limits configured on this server.
    pub fn limits(&self) -> NotificationLimits {
        self.inner.lock().limits
    }

    /// Updates the per-client cap and global budget used on subsequent pushes.
    pub fn set_limits(&self, limits: NotificationLimits) {
        self.inner.lock().limits = limits;
    }

    /// Current live bytes counted against the global notification budget
    /// (queued across all bounded clients plus in-flight [`NotificationItem`]s
    /// not yet dropped).
    pub fn global_used_bytes(&self) -> usize {
        self.inner.global_used()
    }

    /// Closes all active notification clients, waking blocked receivers and
    /// breaking rendezvous sender retention when the owning [`crate::Wallet`] drops.
    pub fn close(&self) {
        let mut st = self.inner.lock();
        for c in st.tx_clients.drain(..) {
            c.mark_closed();
        }
        for c in st.account_clients.drain(..) {
            c.mark_closed();
        }
        for c in st.removed_clients.drain(..) {
            c.mark_closed();
        }
        for c in st.conf_clients.drain(..) {
            c.clear_watched();
            c.queue.mark_closed();
        }
        st.tip_clients.clear();
        st.current_tx_ntfn = None;
    }

    /// Registers a client for [`TransactionNotifications`] (Go's
    /// `NotificationServer.TransactionNotifications`).
    pub fn transaction_notifications(&self) -> TransactionNotificationsClient {
        let mut st = self.inner.lock();
        let id = st.alloc_id();
        let queue = Arc::new(ClientQueue::new(id));
        st.tx_clients.push(Arc::clone(&queue));
        TransactionNotificationsClient {
            id,
            queue,
            server: Arc::clone(&self.inner),
        }
    }

    /// Registers a client for [`RemovedTransactionNotification`]s (Go's
    /// `NotificationServer.RemovedTransactionNotifications`, OQ6 (a)).
    pub fn removed_transaction_notifications(&self) -> RemovedTransactionNotificationsClient {
        let mut st = self.inner.lock();
        let id = st.alloc_id();
        let queue = Arc::new(ClientQueue::new(id));
        st.removed_clients.push(Arc::clone(&queue));
        RemovedTransactionNotificationsClient {
            id,
            queue,
            server: Arc::clone(&self.inner),
        }
    }

    /// Registers a client for [`AccountNotification`]s (Go's
    /// `NotificationServer.AccountNotifications`).
    pub fn account_notifications(&self) -> AccountNotificationsClient {
        let mut st = self.inner.lock();
        let id = st.alloc_id();
        let queue = Arc::new(ClientQueue::new(id));
        st.account_clients.push(Arc::clone(&queue));
        AccountNotificationsClient {
            id,
            queue,
            server: Arc::clone(&self.inner),
        }
    }

    /// Registers an in-process rendezvous client for
    /// [`MainTipChangedNotification`]s (Go's
    /// `NotificationServer.MainTipChangedNotifications`, ADR-0015 Decision
    /// item 8).
    pub fn main_tip_changed_notifications(&self) -> MainTipChangedNotificationsClient {
        let (tx, rx) = mpsc::sync_channel(0);
        let mut st = self.inner.lock();
        let id = st.alloc_id();
        st.tip_clients.push(TipClientEntry { id, tx });
        MainTipChangedNotificationsClient {
            id,
            rx: Some(rx),
            server: Arc::clone(&self.inner),
        }
    }

    /// Registers a client for [`ConfirmationNotification`]s scoped to `ctx`
    /// (Go's `NotificationServer.ConfirmationNotifications`).
    pub fn confirmation_notifications(&self, ctx: Ctx) -> ConfirmationNotificationsClient {
        let mut st = self.inner.lock();
        st.conf_clients.retain(|c| {
            let alive = !c.ctx.is_done() && !c.queue.is_terminated();
            if !alive {
                c.clear_watched();
            }
            alive
        });
        let id = st.alloc_id();
        let queue = Arc::new(ClientQueue::new(id));
        let client = Arc::new(ConfClientInner {
            id,
            watched: Mutex::new(BTreeMap::new()),
            queue: Arc::clone(&queue),
            ctx: ctx.clone(),
            stop_cb: Mutex::new(None),
        });
        if ctx.is_done() {
            queue.mark_canceled();
        } else {
            st.conf_clients.push(Arc::clone(&client));
            drop(st);
            let srv = Arc::clone(&self.inner);
            let client_cb = Arc::clone(&client);
            let stop = ctx.after_func(move || srv.cancel_conf_client_nonblocking(&client_cb));
            *client
                .stop_cb
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(stop);
        }
        ConfirmationNotificationsClient {
            inner: client,
            server: Arc::clone(&self.inner),
        }
    }

    /// Go's `notifyUnminedTransaction(dbtx, details)`
    /// (`wallet/notifications.go:225-261`).
    pub(crate) fn notify_unmined_transaction<R: TxRead + StoreRead + ?Sized>(
        &self,
        dbtx: &mut R,
        details: &TxDetails,
    ) {
        let mut st = self.inner.lock();
        if st.tx_clients.is_empty() {
            return;
        }
        let summary = make_tx_summary_with_parts(
            dbtx,
            &self.inner.wallet.tx_store,
            &self.inner.wallet.manager,
            &self.inner.wallet.params,
            details,
        );
        let Ok(raw_hashes) = self.inner.wallet.tx_store.unmined_tx_hashes(dbtx) else {
            return;
        };
        let unmined_hashes: Vec<Hash> = raw_hashes.into_iter().map(|h| Hash(h.0)).collect();
        let unmined_txs = vec![summary];
        let mut touched = BTreeSet::new();
        collect_relevant_accounts(&mut touched, &unmined_txs);
        let Ok(new_balances) = total_balances_for_accounts(dbtx, &touched) else {
            return;
        };
        let ntfn = TransactionNotifications {
            attached_blocks: Vec::new(),
            detached_blocks: Vec::new(),
            unmined_transactions: unmined_txs,
            unmined_transaction_hashes: unmined_hashes,
            new_balances,
        };
        self.inner.broadcast_tx(&mut st, ntfn);
    }

    /// Go's `notifyDetachedBlock(header)` (`wallet/notifications.go:263-271`).
    pub fn notify_detached_block(&self, header: BlockHeader) {
        let mut st = self.inner.lock();
        let cur = st
            .current_tx_ntfn
            .get_or_insert_with(TransactionNotifications::default);
        cur.detached_blocks.push(header);
    }

    /// Returns `true` if at least one [`TransactionNotifications`] subscriber
    /// is currently registered.
    pub fn has_tx_clients(&self) -> bool {
        !self.inner.lock().tx_clients.is_empty()
    }

    /// Returns `true` if any subscriber that observes chain-switch block
    /// attachments (transaction, tip-change, or confirmation clients) is
    /// currently registered.
    pub fn has_any_chain_subscribers(&self) -> bool {
        let st = self.inner.lock();
        !st.tx_clients.is_empty() || !st.tip_clients.is_empty() || !st.conf_clients.is_empty()
    }

    /// Go's `notifyAttachedBlock(header, blockHash)`
    /// (`wallet/notifications.go:288-304`).
    pub fn notify_attached_block(&self, header: BlockHeader, block_hash: Hash) {
        let mut st = self.inner.lock();
        let cur = st
            .current_tx_ntfn
            .get_or_insert_with(TransactionNotifications::default);
        let need_push = cur
            .attached_blocks
            .last()
            .and_then(|b| b.header.as_ref())
            .is_none_or(|h| h.block_hash() != block_hash);
        if need_push {
            cur.attached_blocks.push(Block {
                header: Some(header),
                transactions: Vec::new(),
            });
        }
    }

    /// Go's `notifyMinedTransaction(dbtx, details, block)`
    /// (`wallet/notifications.go:273-286`).
    pub fn notify_mined_transaction<R: TxRead + StoreRead + ?Sized>(
        &self,
        dbtx: &mut R,
        details: &TxDetails,
        block_hash: &Hash,
    ) {
        let mut st = self.inner.lock();
        let cur = st
            .current_tx_ntfn
            .get_or_insert_with(TransactionNotifications::default);
        let Some(last) = cur.attached_blocks.last_mut() else {
            return;
        };
        if last
            .header
            .as_ref()
            .is_none_or(|h| h.block_hash() != *block_hash)
        {
            return;
        }
        let summary = make_tx_summary_with_parts(
            dbtx,
            &self.inner.wallet.tx_store,
            &self.inner.wallet.manager,
            &self.inner.wallet.params,
            details,
        );
        last.transactions.push(summary);
    }

    /// Discards any staged `current_tx_ntfn` accumulated during a `ChainSwitch`
    /// whose database transaction rolled back or failed (OQ5 (b), QK-0199 /
    /// QK-0235).
    pub fn discard_staged_tx_notification(&self) {
        let mut st = self.inner.lock();
        st.current_tx_ntfn = None;
    }

    /// Go's `sendAttachedBlockNotification(ctx)`
    /// (`wallet/notifications.go:306-356`).
    pub fn send_attached_block_notification(&self) {
        let Some(mut current) = ({
            let mut st = self.inner.lock();
            if st.tx_clients.is_empty() {
                st.current_tx_ntfn = None;
                return;
            }
            st.current_tx_ntfn.take()
        }) else {
            return;
        };

        let mut touched = BTreeSet::new();
        for b in &current.attached_blocks {
            collect_relevant_accounts(&mut touched, &b.transactions);
        }

        let res: Result<(Vec<Hash>, Vec<AccountBalance>), AnyError> =
            self.inner.wallet.store.view(|tx| {
                let mut r = tx;
                let raw_hashes = self.inner.wallet.tx_store.unmined_tx_hashes(&mut r)?;
                let unmined_hashes: Vec<Hash> = raw_hashes.into_iter().map(|h| Hash(h.0)).collect();
                let bals = total_balances_for_accounts(&mut r, &touched)?;
                Ok((unmined_hashes, bals))
            });
        let Ok((unmined_hashes, new_balances)) = res else {
            return;
        };
        current.unmined_transaction_hashes = unmined_hashes;
        current.new_balances = new_balances;

        let mut st = self.inner.lock();
        self.inner.broadcast_tx(&mut st, current);
    }

    /// Go's `notifyRemovedTransaction(hash)` (`wallet/notifications.go:574-587`).
    pub fn notify_removed_transaction(&self, hash: Hash) {
        let mut st = self.inner.lock();
        self.inner
            .broadcast_removed(&mut st, RemovedTransactionNotification { tx_hash: hash });
    }

    /// Go's `notifyAccountProperties(props)` (`wallet/notifications.go:600-627`).
    pub fn notify_account_properties(&self, props: &UdbAccountProperties) {
        let mut st = self.inner.lock();
        if st.account_clients.is_empty() {
            return;
        }
        let mut external_key_count = 0u32;
        let mut internal_key_count = 0u32;
        if props.account_number <= MAX_ACCOUNT_NUM {
            // Reproduces Go's unsigned uint32 addition (so `u32::MAX + gap_limit`
            // wraps to `gap_limit - 1` for a newly created account).
            external_key_count = HARDENED_KEY_START.min(
                props
                    .last_used_external_index
                    .wrapping_add(self.inner.wallet.gap_limit),
            );
            internal_key_count = HARDENED_KEY_START.min(
                props
                    .last_used_internal_index
                    .wrapping_add(self.inner.wallet.gap_limit),
            );
        }
        let ntfn = AccountNotification {
            account_number: props.account_number,
            account_name: props.account_name.clone(),
            external_key_count,
            internal_key_count,
            imported_key_count: props.imported_key_count,
        };
        self.inner.broadcast_account(&mut st, ntfn);
    }

    /// Go's `notifyMainChainTipChanged(n)` (`wallet/notifications.go:730-750`,
    /// ADR-0015 Decision items 6 & 8).
    ///
    /// Delivers to every [`MainTipChangedNotificationsClient`] via rendezvous
    /// in registration order under the server lock, then evaluates all
    /// [`ConfirmationNotificationsClient`]s concurrently (scoped threads) and
    /// enqueues their batches non-blockingly under the byte caps.
    pub fn notify_main_chain_tip_changed(&self, n: MainTipChangedNotification) {
        let tip_height = n.new_height;
        let shared = Arc::new(n);

        let mut st = self.inner.lock();
        // 1. In-process rendezvous subscribers (ticket buyer, ADR-0015 item 8).
        st.tip_clients
            .retain(|entry| entry.tx.send(Arc::clone(&shared)).is_ok());

        // Lazily prune any clients canceled while `self.inner.state` was held.
        st.conf_clients.retain(|c| {
            let alive = !c.ctx.is_done() && !c.queue.is_terminated();
            if !alive {
                c.clear_watched();
            }
            alive
        });
        if st.conf_clients.is_empty() {
            return;
        }

        // 2. Evaluate all confirmation clients concurrently (ADR-0015 item 6,
        // ADR-0008 items 3 & 4: fallible scoped thread per client with inline
        // sequential fallback on OS thread refusal), then push each batch
        // under `st` without ever waiting for client delivery.
        enum Slot<'scope> {
            Spawned(std::thread::ScopedJoinHandle<'scope, (u64, Option<ConfirmationBatch>)>),
            Inline(u64, Option<ConfirmationBatch>),
        }

        let clients: Vec<Arc<ConfClientInner>> = st.conf_clients.clone();
        let wallet = &self.inner.wallet;
        let batches: Vec<(u64, Option<ConfirmationBatch>)> = std::thread::scope(|scope| {
            let mut slots = Vec::with_capacity(clients.len());
            let mut spawn_failed = false;
            for client in &clients {
                let id = client.id;
                if !spawn_failed {
                    match std::thread::Builder::new()
                        .name("conf-ntfn".to_string())
                        .spawn_scoped(scope, move || {
                            (id, process_conf_client(wallet, client, tip_height))
                        }) {
                        Ok(h) => {
                            slots.push(Slot::Spawned(h));
                            continue;
                        }
                        Err(_) => {
                            spawn_failed = true;
                        }
                    }
                }
                slots.push(Slot::Inline(
                    id,
                    process_conf_client(wallet, client, tip_height),
                ));
            }
            slots
                .into_iter()
                .map(|slot| match slot {
                    Slot::Spawned(h) => h.join().expect("confirmation client worker panicked"),
                    Slot::Inline(id, batch) => (id, batch),
                })
                .collect()
        });

        for (id, batch_opt) in batches {
            if let Some(batch) = batch_opt {
                self.inner.push_conf_batch(&mut st, id, batch);
            }
        }
    }
}

fn process_conf_client(
    wallet: &WalletView,
    client: &ConfClientInner,
    tip_height: i32,
) -> Option<ConfirmationBatch> {
    if client.ctx.is_done() {
        return None;
    }
    let mut watched = client
        .watched
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut results = Vec::with_capacity(watched.len());
    let mut unwatch = Vec::new();
    let res: Result<(), AnyError> = wallet.store.view(|tx| {
        let mut r = tx;
        for (&tx_hash, &stop_after) in watched.iter() {
            let ntfn = eval_confirmation(&mut r, &wallet.tx_store, tx_hash, tip_height)?;
            if ntfn.confirmations >= stop_after || ntfn.confirmations == -1 {
                unwatch.push(tx_hash);
            }
            results.push(ntfn);
        }
        Ok(())
    });
    for h in unwatch {
        watched.remove(&h);
    }
    drop(watched);
    match res {
        Ok(()) => Some(ConfirmationBatch {
            results,
            error: None,
        }),
        Err(err) => Some(ConfirmationBatch {
            results: Vec::new(),
            error: Some(err),
        }),
    }
}

/// Client receiving [`TransactionNotifications`] from a [`NotificationServer`].
pub struct TransactionNotificationsClient {
    id: u64,
    queue: Arc<ClientQueue<TransactionNotifications>>,
    server: Arc<ServerInner>,
}

impl fmt::Debug for TransactionNotificationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransactionNotificationsClient")
            .field("id", &self.id)
            .finish()
    }
}

impl TransactionNotificationsClient {
    /// Blocks until the next notification arrives, the client overflows
    /// ([`RecvError::Overflow`]), or it is closed ([`RecvError::Closed`]).
    pub fn recv(&self) -> Result<NotificationItem<TransactionNotifications>, RecvError> {
        self.queue.recv()
    }

    /// Like [`Self::recv`], returning an RAII [`NotificationBudgetGuard`] that
    /// keeps both the per-client and global byte charges active until dropped.
    pub fn recv_guarded(
        &self,
    ) -> Result<
        (
            NotificationItem<TransactionNotifications>,
            NotificationBudgetGuard,
        ),
        RecvError,
    > {
        self.queue.recv_guarded()
    }

    /// Non-blocking poll for the next notification.
    pub fn try_recv(
        &self,
    ) -> Result<Option<NotificationItem<TransactionNotifications>>, RecvError> {
        self.queue.try_recv()
    }

    /// Deregisters this client and drops any queued notifications.
    pub fn done(&self) {
        let mut st = self.server.lock();
        if let Some(pos) = st.tx_clients.iter().position(|c| c.id == self.id) {
            st.tx_clients.swap_remove(pos);
        }
        self.queue.mark_closed();
    }
}

impl Drop for TransactionNotificationsClient {
    fn drop(&mut self) {
        self.done();
    }
}

/// Client receiving [`RemovedTransactionNotification`]s from a
/// [`NotificationServer`].
pub struct RemovedTransactionNotificationsClient {
    id: u64,
    queue: Arc<ClientQueue<RemovedTransactionNotification>>,
    server: Arc<ServerInner>,
}

impl fmt::Debug for RemovedTransactionNotificationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemovedTransactionNotificationsClient")
            .field("id", &self.id)
            .finish()
    }
}

impl RemovedTransactionNotificationsClient {
    /// Blocks until the next notification arrives, overflows, or closes.
    pub fn recv(&self) -> Result<NotificationItem<RemovedTransactionNotification>, RecvError> {
        self.queue.recv()
    }

    /// Non-blocking poll for the next notification.
    pub fn try_recv(
        &self,
    ) -> Result<Option<NotificationItem<RemovedTransactionNotification>>, RecvError> {
        self.queue.try_recv()
    }

    /// Deregisters this client and drops any queued notifications.
    pub fn done(&self) {
        let mut st = self.server.lock();
        if let Some(pos) = st.removed_clients.iter().position(|c| c.id == self.id) {
            st.removed_clients.swap_remove(pos);
        }
        self.queue.mark_closed();
    }
}

impl Drop for RemovedTransactionNotificationsClient {
    fn drop(&mut self) {
        self.done();
    }
}

/// Client receiving [`AccountNotification`]s from a [`NotificationServer`].
pub struct AccountNotificationsClient {
    id: u64,
    queue: Arc<ClientQueue<AccountNotification>>,
    server: Arc<ServerInner>,
}

impl fmt::Debug for AccountNotificationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountNotificationsClient")
            .field("id", &self.id)
            .finish()
    }
}

impl AccountNotificationsClient {
    /// Blocks until the next notification arrives, overflows, or closes.
    pub fn recv(&self) -> Result<NotificationItem<AccountNotification>, RecvError> {
        self.queue.recv()
    }

    /// Like [`Self::recv`], returning an RAII [`NotificationBudgetGuard`] that
    /// keeps both the per-client and global byte charges active until dropped.
    pub fn recv_guarded(
        &self,
    ) -> Result<
        (
            NotificationItem<AccountNotification>,
            NotificationBudgetGuard,
        ),
        RecvError,
    > {
        self.queue.recv_guarded()
    }

    /// Non-blocking poll for the next notification.
    pub fn try_recv(&self) -> Result<Option<NotificationItem<AccountNotification>>, RecvError> {
        self.queue.try_recv()
    }

    /// Deregisters this client and drops any queued notifications.
    pub fn done(&self) {
        let mut st = self.server.lock();
        if let Some(pos) = st.account_clients.iter().position(|c| c.id == self.id) {
            st.account_clients.swap_remove(pos);
        }
        self.queue.mark_closed();
    }
}

impl Drop for AccountNotificationsClient {
    fn drop(&mut self) {
        self.done();
    }
}

/// In-process rendezvous client receiving [`MainTipChangedNotification`]s
/// (ADR-0015 Decision item 8).
pub struct MainTipChangedNotificationsClient {
    id: u64,
    rx: Option<Receiver<Arc<MainTipChangedNotification>>>,
    server: Arc<ServerInner>,
}

impl fmt::Debug for MainTipChangedNotificationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MainTipChangedNotificationsClient")
            .field("id", &self.id)
            .finish()
    }
}

impl MainTipChangedNotificationsClient {
    /// Blocks until the next tip-change notification arrives via rendezvous, or
    /// returns `None` once closed.
    pub fn recv(&self) -> Option<Arc<MainTipChangedNotification>> {
        self.rx.as_ref()?.recv().ok()
    }

    /// Blocks up to `timeout` waiting for the next tip-change notification.
    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Arc<MainTipChangedNotification>, std::sync::mpsc::RecvTimeoutError> {
        match self.rx.as_ref() {
            Some(rx) => rx.recv_timeout(timeout),
            None => Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
        }
    }

    /// Deregisters this client. Drops the rendezvous receiver first so any
    /// producer currently blocked in `notify_main_chain_tip_changed` unblocks
    /// immediately before acquiring the server lock.
    pub fn done(&mut self) {
        self.rx = None;
        let mut st = self.server.lock();
        if let Some(pos) = st.tip_clients.iter().position(|e| e.id == self.id) {
            st.tip_clients.swap_remove(pos);
        }
    }
}

impl Drop for MainTipChangedNotificationsClient {
    fn drop(&mut self) {
        self.done();
    }
}

/// Client receiving [`ConfirmationBatch`]es from a [`NotificationServer`]
/// (Go's `wallet.ConfirmationNotificationsClient`, ADR-0015 Decision item 6).
pub struct ConfirmationNotificationsClient {
    inner: Arc<ConfClientInner>,
    server: Arc<ServerInner>,
}

impl fmt::Debug for ConfirmationNotificationsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmationNotificationsClient")
            .field("id", &self.inner.id)
            .finish()
    }
}

impl ConfirmationNotificationsClient {
    /// Adds `tx_hashes` to watch until `stop_after` confirmations are reached
    /// (or a transaction is unknown/removed/stake-invalidated), immediately
    /// enqueueing a [`ConfirmationBatch`] without waiting for [`Self::recv`]
    /// (ADR-0015 Decision item 6).
    pub fn watch(&self, tx_hashes: &[Hash], stop_after: i32) {
        if tx_hashes.is_empty() || self.inner.ctx.is_done() || self.inner.queue.is_terminated() {
            return;
        }
        let mut remaining: Vec<Hash> = tx_hashes.to_vec();
        let mut results = Vec::with_capacity(tx_hashes.len());
        let res: Result<(), AnyError> = self.server.wallet.store.view(|tx| {
            let mut r = tx;
            let (_, tip_height) = self.server.wallet.tx_store.main_chain_tip(&mut r)?;
            // Matches Go's in-place swap-remove loop (`wallet/notifications.go:830-883`)
            // so the immediate batch order matches Go byte-for-byte (Rule 1).
            let mut i = 0usize;
            while i < remaining.len() {
                let h = remaining[i];
                let ntfn = eval_confirmation(&mut r, &self.server.wallet.tx_store, h, tip_height)?;
                let unwatch = ntfn.confirmations >= stop_after || ntfn.confirmations == -1;
                results.push(ntfn);
                if unwatch {
                    remaining.swap_remove(i);
                } else {
                    i = i.saturating_add(1);
                }
            }
            Ok(())
        });

        let (batch, ok_to_watch) = match res {
            Ok(()) => (
                ConfirmationBatch {
                    results,
                    error: None,
                },
                true,
            ),
            Err(err) => (
                ConfirmationBatch {
                    results: Vec::new(),
                    error: Some(err),
                },
                false,
            ),
        };

        let client_cap_bytes = {
            let mut st = self.server.lock();
            let cap = st.limits.client_cap_bytes;
            self.server.push_conf_batch(&mut st, self.inner.id, batch);
            cap
        };

        if ok_to_watch && !remaining.is_empty() {
            let max_watched = client_cap_bytes
                .checked_div(WATCHED_ENTRY_BYTES)
                .unwrap_or(0)
                .max(1);
            let mut overflowed_bytes: Option<(usize, usize)> = None;
            {
                let mut watched = self
                    .inner
                    .watched
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if self.inner.ctx.is_done() || self.inner.queue.is_terminated() {
                    watched.clear();
                    return;
                }
                let new_entries = remaining
                    .iter()
                    .filter(|h| !watched.contains_key(h))
                    .count();
                if watched.len().saturating_add(new_entries) > max_watched {
                    overflowed_bytes = Some((
                        watched.len().saturating_mul(WATCHED_ENTRY_BYTES),
                        new_entries.saturating_mul(WATCHED_ENTRY_BYTES),
                    ));
                    watched.clear();
                } else {
                    for h in remaining {
                        watched.insert(h, stop_after);
                    }
                }
            }
            if let Some((queued_bytes, incoming_bytes)) = overflowed_bytes {
                let mut st = self.server.lock();
                if let Some(pos) = st.conf_clients.iter().position(|c| c.id == self.inner.id) {
                    st.conf_clients.swap_remove(pos);
                }
                self.inner.queue.mark_overflow(OverflowReason::ClientCap {
                    cap_bytes: client_cap_bytes,
                    queued_bytes,
                    incoming_bytes,
                });
            }
        }
    }

    /// Non-blocking termination helper safe to invoke from synchronous
    /// `Ctx::after_func` callbacks without acquiring `ServerInner.state`.
    pub fn cancel_nonblocking(&self) {
        self.server.cancel_conf_client_nonblocking(&self.inner);
    }

    /// Blocks until the next confirmation batch arrives, overflows, closes, or
    /// the client's [`Ctx`] is cancelled.
    pub fn recv(&self) -> Result<NotificationItem<ConfirmationBatch>, RecvError> {
        self.inner.queue.recv()
    }

    /// Like [`Self::recv`], returning an RAII [`NotificationBudgetGuard`] that
    /// keeps both the per-client and global byte charges active until dropped.
    pub fn recv_guarded(
        &self,
    ) -> Result<(NotificationItem<ConfirmationBatch>, NotificationBudgetGuard), RecvError> {
        self.inner.queue.recv_guarded()
    }

    /// Non-blocking poll for the next confirmation batch.
    pub fn try_recv(&self) -> Result<Option<NotificationItem<ConfirmationBatch>>, RecvError> {
        self.inner.queue.try_recv()
    }

    /// Deregisters this client and drops any queued batches.
    pub fn done(&self) {
        {
            let mut st = self.server.lock();
            if let Some(pos) = st.conf_clients.iter().position(|c| c.id == self.inner.id) {
                st.conf_clients.swap_remove(pos);
            }
            self.inner.clear_watched();
            self.inner.queue.mark_closed();
        }
        if let Some(stop) = self
            .inner
            .stop_cb
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            stop.stop();
        }
    }
}

impl Drop for ConfirmationNotificationsClient {
    fn drop(&mut self) {
        self.done();
    }
}
