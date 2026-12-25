// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Core SPV synchronizer (`spv/sync.go`, Spec 14 §4.12–§4.20, §4.25, ADR-0014
//! `S1–S6`, `S10`, `S12`, `S13`, `S15`, ADR-0019 `FB1`/`FB11–13`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, after, bounded, never, select, unbounded};
use dcroxide_addrmgr::GoTime;
use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2;
use dcroxide_stake::is_sstx;
use dcroxide_wire::{
    BlockHeader, InvType, InvVect, MAX_CFILTERS_V2_PER_BATCH, Message, MsgBlock, MsgNotFound,
    MsgTx, ServiceFlag,
};
use purse_chain::{
    BlockNode, SidechainForest, bad_checkpoint, cfilter_v2_header_commitment,
    cfilter_v2_header_commitments_batch, shipped_header_anchors,
};
use purse_ctx::{CANCELED, Cancel, Ctx};
use purse_errors::{AnyError, Error, Kind, Op};
use purse_logging::{LogLevel, SubsystemLogger};
use purse_p2p::{
    AddrBook, DialFn, LocalPeer, LruCache, MASK_GETDATA, MASK_INV, MIX_PVER, PVER, RemotePeer,
};
use purse_wallet::{MissingCFilterProgress, NetworkBackend, RescanFilter, RescanProgress, Wallet};

use crate::backoff::{
    backoff_jitter, compute_cfilter_need_mask, initial_candidate_jitter, next_backoff,
};
use crate::hooks::{Notifications, PeerInfoSnapshot, SpvMixAcceptError, SpvMixingHook};
use crate::rescan::{check_tspend, filter_relevant, rescan_block};

/// Required service flags advertised by SPV peers (`spv/sync.go:37`).
pub const REQ_SVCS: ServiceFlag = ServiceFlag::NODE_NETWORK;

/// Target number of concurrent candidate peers (`spv/sync.go:40`).
pub const TARGET_PEER_COUNT: usize = 8;

/// Minimum protocol version required for mixing-capable peers (`spv/sync.go:44`).
pub const MIN_VERSION: u32 = MIX_PVER;

/// Minimum number of `MIN_VERSION` peers enforced once 5+ peers are connected
/// (`spv/sync.go:45`).
pub const MIN_VERSION_TARGET: usize = 3;

/// Disconnect text when a candidate violates `minVersionTarget`
/// (`spv/sync.go:508-509`).
pub const ERR_BREAKS_MIN_VERSION_TARGET: &str =
    "peer uses too low version to satisfy minimum target version count";

/// Sentinel error text when the cfilter batch watchdog fires
/// (`spv/backend.go:145`).
pub const ERR_CFILTER_WATCHDOG_TRIGGERED: &str = "getCFilters watchdog triggered";

/// Error text returned by [`NetworkBackend::stake_difficulty`]
/// (`spv/backend.go:634`).
pub const ERR_STAKE_DIFFICULTY_UNSUPPORTED: &str =
    "stake difficulty is not queryable over wire protocol";

/// Seen tx / mix LRU capacity (`spv/sync.go:149-150`).
const SEEN_LRU_LIMIT: usize = 2_000;

/// Default cfilter batch watchdog timeout (2 minutes, `spv/backend.go:175`).
const DEFAULT_CFILTER_WATCHDOG: Duration = Duration::from_secs(120);

/// Default candidate retry delay when `AddrBook` has no ready candidates
/// (`spv/sync.go:678`).
const DEFAULT_CANDIDATE_RETRY: Duration = Duration::from_secs(5);

/// Default syncer mempool eviction TTL (60 minutes, `spv/sync.go:1969`).
const DEFAULT_MEMPOOL_TTL: Duration = Duration::from_secs(60 * 60);

/// Default ADR-0014 `S6` sliding-window concurrency (`K = 40`).
const DEFAULT_CFILTER_WINDOW_K: usize = 40;

/// Default ADR-0014 `S6` per-peer concurrent `getcfsv2` cap (`<= 6`).
const DEFAULT_MAX_CFILTERS_PER_PEER: u32 = 6;

/// Default ADR-0014 `R7` per-`getdata` block cap (`<= 500`, strictly under `S16` 505).
const DEFAULT_MAX_BLOCKS_PER_GETDATA: usize = 500;

/// Default ADR-0014 `R8` discovery block cache budget (64 MiB, cleared after
/// initial sync so steady-state RSS is 0).
const DEFAULT_DISCOVERY_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Default ADR-0014 `S5` header pipeline depth (batches ahead of Stage 2).
const DEFAULT_HEADER_PIPELINE_DEPTH: usize = 4;

/// Default restart delay in [`spv_sync_loop`] (`dcrwallet.go:552`).
pub const DEFAULT_SPV_RESTART_DELAY: Duration = Duration::from_secs(5);

/// Tunable configuration for [`Syncer`] (production defaults match Spec 14 and
/// ADR-0014; tests override timeouts for fast deterministic runs).
#[derive(Clone, Debug)]
pub struct SyncerConfig {
    /// Target number of concurrent non-persistent peers (default: 8).
    pub target_peer_count: usize,
    /// Per-chunk cfilter watchdog timeout (default: 120 s).
    pub cfilter_watchdog: Duration,
    /// Wait when `AddrBook` yields no candidate (default: 5 s).
    pub candidate_retry_delay: Duration,
    /// Mempool eviction TTL for non-relevant published txs (default: 60 min).
    pub mempool_evict_ttl: Duration,
    /// ADR-0014 `S6`: sliding-window in-flight `getcfsv2` chunk cap (default: 40).
    pub cfilter_window_k: usize,
    /// ADR-0014 `S6`: per-peer concurrent `getcfsv2` cap (default: 6).
    pub max_cfilters_per_peer: u32,
    /// ADR-0014 `R7`: max blocks per `getdata` (default: 500).
    pub max_blocks_per_getdata: usize,
    /// ADR-0014 `R8`: discovery block cache byte cap (default: 64 MiB).
    pub discovery_block_cache_max_bytes: usize,
    /// ADR-0014 `S5`: number of header batches allowed ahead of cfilter fetch.
    pub header_pipeline_depth: usize,
    /// ADR-0014 `S10`: require tip agreement across >= 2 peers when >= 2 peers
    /// are connected before declaring initial header sync finished.
    pub require_tip_agreement: bool,
    /// ADR-0014 `S11`: enable p95+ tail-latency straggler hedging on `getcfsv2`
    /// batches (capped at <= 5% extra requests; default: `true`).
    pub enable_s11_hedging: bool,
    /// ADR-0014 `S8`: optional override for `(height, hash)` header locator
    /// anchor hints (`None` uses `purse_chain::shipped_header_anchors` for
    /// `MainNet` and `TestNet3`).
    pub header_anchors_override: Option<Vec<(u32, Hash)>>,
    /// Optional scale factor for persistent/candidate reconnect backoff (default: 1).
    /// Tests can set a small cap to exercise reconnect paths rapidly.
    pub max_backoff_override: Option<Duration>,
    /// ADR-0014 `S14`: opt-in parallel connections per persistent (`--spvconnect`)
    /// peer (default: `1`; clamped to `<= 4` for loopback/private-LAN peers and
    /// `<= 2` staggered by 5 s for non-private peers).
    pub connections_per_persistent_peer: usize,
}

impl Default for SyncerConfig {
    fn default() -> Self {
        Self {
            target_peer_count: TARGET_PEER_COUNT,
            cfilter_watchdog: DEFAULT_CFILTER_WATCHDOG,
            candidate_retry_delay: DEFAULT_CANDIDATE_RETRY,
            mempool_evict_ttl: DEFAULT_MEMPOOL_TTL,
            cfilter_window_k: DEFAULT_CFILTER_WINDOW_K,
            max_cfilters_per_peer: DEFAULT_MAX_CFILTERS_PER_PEER,
            max_blocks_per_getdata: DEFAULT_MAX_BLOCKS_PER_GETDATA,
            discovery_block_cache_max_bytes: DEFAULT_DISCOVERY_CACHE_MAX_BYTES,
            header_pipeline_depth: DEFAULT_HEADER_PIPELINE_DEPTH,
            require_tip_agreement: true,
            enable_s11_hedging: true,
            header_anchors_override: None,
            max_backoff_override: None,
            connections_per_persistent_peer: 1,
        }
    }
}

/// Per-address candidate reconnect backoff (`spv/sync.go:48-51`).
#[derive(Clone, Copy, Debug)]
struct BackoffState {
    duration: Duration,
    next_time: Instant,
}

/// Live peer entry tracked in [`RemotesState`] with ADR-0014 `S6`/`S10`
/// concurrency and EWMA latency metrics.
#[derive(Clone)]
struct PeerEntry {
    addr: String,
    rp: Arc<RemotePeer>,
    in_flight_cf: Arc<AtomicU32>,
    /// Exponentially weighted moving average RTT in nanoseconds (0 = unsampled).
    ewma_latency_ns: Arc<AtomicU64>,
}

struct RemotesState {
    connecting: HashSet<String>,
    /// Keyed by `rp.id()` so opt-in `S14` multi-connection persistent peers
    /// coexist cleanly alongside distinct candidate peers.
    remotes: HashMap<u64, PeerEntry>,
}

/// Protected in-memory transaction filter state (`spv/sync.go:96-99`), plus a
/// lazily built, reusable `Arc<OwnedPreparedFilterScripts>` invalidated only
/// when watched scripts change.
pub(crate) struct FilterState {
    pub(crate) rescan_filter: RescanFilter,
    pub(crate) filter_data: Vec<Vec<u8>>,
    pub(crate) prepared: Option<Arc<purse_wallet::OwnedPreparedFilterScripts>>,
}

impl FilterState {
    pub(crate) fn prepared_scripts(&mut self) -> Arc<purse_wallet::OwnedPreparedFilterScripts> {
        if let Some(p) = &self.prepared {
            return Arc::clone(p);
        }
        let built = Arc::new(purse_wallet::OwnedPreparedFilterScripts::new(
            &self.filter_data,
        ));
        self.prepared = Some(Arc::clone(&built));
        built
    }
}

/// Bounded FIFO block cache for ADR-0014 `R8` (reuses discovery's blocks during
/// the immediately following initial rescan, then clears to 0 bytes).
pub(crate) struct DiscoveryBlockCache {
    max_bytes: usize,
    cur_bytes: usize,
    order: VecDeque<(Hash, usize)>,
    blocks: HashMap<Hash, MsgBlock>,
}

impl DiscoveryBlockCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            order: VecDeque::new(),
            blocks: HashMap::new(),
        }
    }

    pub(crate) fn get(&self, hash: &Hash) -> Option<MsgBlock> {
        self.blocks.get(hash).cloned()
    }

    pub(crate) fn insert(&mut self, hash: Hash, block: MsgBlock) {
        if self.max_bytes == 0 || self.blocks.contains_key(&hash) {
            return;
        }
        let approx = usize::try_from(block.header.size).unwrap_or(1024).max(
            block
                .transactions
                .len()
                .saturating_mul(256)
                .saturating_add(512),
        );
        if approx > self.max_bytes {
            return;
        }
        while self.cur_bytes.saturating_add(approx) > self.max_bytes {
            let Some((old_h, old_sz)) = self.order.pop_front() else {
                break;
            };
            self.blocks.remove(&old_h);
            self.cur_bytes = self.cur_bytes.saturating_sub(old_sz);
        }
        self.cur_bytes = self.cur_bytes.saturating_add(approx);
        self.order.push_back((hash, approx));
        self.blocks.insert(hash, block);
    }

    fn clear(&mut self) {
        self.blocks.clear();
        self.order.clear();
        self.cur_bytes = 0;
    }
}

pub(crate) struct CFilterPeerLease {
    pub(crate) rp: Arc<RemotePeer>,
    pub(crate) in_flight_cf: Arc<AtomicU32>,
    pub(crate) ewma_latency_ns: Arc<AtomicU64>,
    pub(crate) cv: Arc<Condvar>,
}

impl Drop for CFilterPeerLease {
    fn drop(&mut self) {
        self.in_flight_cf.fetch_sub(1, Ordering::AcqRel);
        self.cv.notify_all();
    }
}

pub(crate) struct HeaderPeerGuard<'a> {
    set: &'a Mutex<HashSet<u64>>,
    cv: &'a Condvar,
    peer_id: u64,
}

impl Drop for HeaderPeerGuard<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.peer_id);
        self.cv.notify_all();
    }
}

#[derive(Default)]
struct MixInFlightEntry {
    active_peers: HashSet<u64>,
    fallback_peers: Vec<Arc<RemotePeer>>,
}

/// Maximum total headers buffered ahead of Stream 0 across all `S8` parallel
/// anchor prefetch streams (`600_000 * ~180 B` ≈ 108 MiB upper bound).
const S8_MAX_BUFFERED_HEADERS: usize = 600_000;

/// Single-use SPV synchronizer mirroring Go's `spv.Syncer` (`spv/sync.go:55-106`)
/// and implementing [`NetworkBackend`].
pub struct Syncer {
    pub(crate) wallet: Arc<Wallet>,
    lp: Arc<LocalPeer>,
    pub(crate) cfg: SyncerConfig,
    pub(crate) log: Option<SubsystemLogger>,

    persistent_peers: Mutex<Vec<String>>,
    notifications: Mutex<Option<Notifications>>,
    mixing_hook: Mutex<Option<Arc<dyn SpvMixingHook>>>,

    discover_accounts: AtomicBool,
    synced: AtomicBool,
    run_started: AtomicBool,
    pub(crate) initial_sync_finished: AtomicBool,
    /// Snapshot of highest peer `InitialHeight` when initial sync started
    /// (`S12`: avoids dropping healthy peers during a long initial sync).
    initial_sync_target_height: AtomicI32,
    /// Monotonic start instant of the active `Syncer::run` session, used to
    /// allow every peer in the initial connect burst to raise
    /// `initial_sync_target_height` before freezing against mid-sync tip creep.
    run_started_at: Mutex<Option<Instant>>,
    /// Peer IDs currently serving an in-flight `getheaders` (`S6` & `S8`).
    active_header_peers: Mutex<HashSet<u64>>,
    /// ADR-0014 `S11` request & hedge counters (enforcing `<= 5%` extra requests).
    pub(crate) cf_requests_total: AtomicU64,
    pub(crate) cf_hedges_total: AtomicU64,
    pub(crate) cf_hedges_inflight: AtomicU32,

    remotes_mu: Mutex<RemotesState>,
    pub(crate) remotes_cv: Arc<Condvar>,
    backoffs: Mutex<HashMap<String, BackoffState>>,

    sidechains: Mutex<SidechainForest>,
    pub(crate) filter_state: Mutex<FilterState>,
    seen_txs: LruCache<Hash>,
    pub(crate) seen_mix_msgs: LruCache<Hash>,
    mix_in_flight: Mutex<HashMap<Hash, MixInFlightEntry>>,

    pub(crate) mempool: Mutex<HashMap<Hash, MsgTx>>,
    mempool_evict_tx: Mutex<Option<Sender<Hash>>>,

    pub(crate) discovery_block_cache: Mutex<DiscoveryBlockCache>,

    /// Signalled when `initial_sync_headers` + `initial_sync_rescan` complete.
    initial_sync_done_tx: Mutex<Option<Sender<()>>>,
    initial_sync_done_rx: Receiver<()>,

    /// Teardown hook installed by `Run` to cancel the run group with `NoPeers`
    /// when all peers disconnect after becoming synced (`spv/sync.go:380-385`).
    teardown_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,

    /// Cancelled when `Syncer::run` finishes (drives `NetworkBackend::wrap_context`).
    pub(crate) done_ctx: Ctx,
    done_cancel: Mutex<Option<Cancel>>,
}

impl Syncer {
    /// Creates a new single-use [`Syncer`] (`spv.NewSyncer`, `spv/sync.go:141-156`).
    #[must_use]
    pub fn new(wallet: Arc<Wallet>, lp: Arc<LocalPeer>, log: Option<SubsystemLogger>) -> Arc<Self> {
        Self::with_config(wallet, lp, log, SyncerConfig::default())
    }

    /// Creates a new single-use [`Syncer`] with explicit [`SyncerConfig`].
    #[must_use]
    pub fn with_config(
        wallet: Arc<Wallet>,
        lp: Arc<LocalPeer>,
        log: Option<SubsystemLogger>,
        cfg: SyncerConfig,
    ) -> Arc<Self> {
        let discover = !wallet.locked();
        let (init_tx, init_rx) = bounded::<()>(0);
        let (done_ctx, done_cancel) = Ctx::background().with_cancel();
        let cache_cap = cfg.discovery_block_cache_max_bytes;

        Arc::new(Self {
            wallet,
            lp,
            cfg,
            log,
            persistent_peers: Mutex::new(Vec::new()),
            notifications: Mutex::new(None),
            mixing_hook: Mutex::new(None),
            discover_accounts: AtomicBool::new(discover),
            synced: AtomicBool::new(false),
            run_started: AtomicBool::new(false),
            initial_sync_finished: AtomicBool::new(false),
            initial_sync_target_height: AtomicI32::new(0),
            run_started_at: Mutex::new(None),
            active_header_peers: Mutex::new(HashSet::new()),
            cf_requests_total: AtomicU64::new(0),
            cf_hedges_total: AtomicU64::new(0),
            cf_hedges_inflight: AtomicU32::new(0),
            remotes_mu: Mutex::new(RemotesState {
                connecting: HashSet::new(),
                remotes: HashMap::new(),
            }),
            remotes_cv: Arc::new(Condvar::new()),
            backoffs: Mutex::new(HashMap::new()),
            sidechains: Mutex::new(SidechainForest::new()),
            filter_state: Mutex::new(FilterState {
                rescan_filter: RescanFilter::new(&[], &[]),
                filter_data: Vec::new(),
                prepared: None,
            }),
            seen_txs: LruCache::new(SEEN_LRU_LIMIT),
            seen_mix_msgs: LruCache::new(SEEN_LRU_LIMIT),
            mix_in_flight: Mutex::new(HashMap::new()),
            mempool: Mutex::new(HashMap::new()),
            mempool_evict_tx: Mutex::new(None),
            discovery_block_cache: Mutex::new(DiscoveryBlockCache::new(cache_cap)),
            initial_sync_done_tx: Mutex::new(Some(init_tx)),
            initial_sync_done_rx: init_rx,
            teardown_hook: Mutex::new(None),
            done_ctx,
            done_cancel: Mutex::new(Some(done_cancel)),
        })
    }

    /// Configures fixed `--spvconnect` peers (disables HTTPS seeding and
    /// `AddrBook` candidate discovery, `spv/sync.go:160-162`).
    pub fn set_persistent_peers(&self, peers: Vec<String>) {
        *self
            .persistent_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = peers;
    }

    /// Sets optional [`Notifications`] callbacks (`spv/sync.go:166-168`).
    pub fn set_notifications(&self, ntfns: Option<Notifications>) {
        *self
            .notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ntfns;
    }

    /// Sets the optional Phase 11 mixing hook seam (Phase 10 OQ8 (a)).
    pub fn set_mixing_hook(&self, hook: Option<Arc<dyn SpvMixingHook>>) {
        *self
            .mixing_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Disables BIP0044 account discovery during initial rescan
    /// (`spv/sync.go:172-174`).
    pub fn disable_discover_accounts(&self) {
        self.discover_accounts.store(false, Ordering::Release);
    }

    /// Returns `(synced, height)`: wallet tip height when synced, else maximum
    /// `InitialHeight` across connected peers (`spv/sync.go:200-215`).
    #[must_use]
    pub fn synced_status(&self) -> (bool, i32) {
        if self.synced.load(Ordering::Acquire) {
            return (true, self.wallet.main_chain_tip().1);
        }
        let st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let max_h = st
            .remotes
            .values()
            .map(|e| e.rp.initial_height())
            .max()
            .unwrap_or(0);
        (false, max_h)
    }

    /// Returns a snapshot map of currently connected remote peers keyed by
    /// dialed address (`spv/sync.go:218-223`).
    #[must_use]
    pub fn get_remote_peers(&self) -> HashMap<String, Arc<RemotePeer>> {
        let st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.remotes
            .values()
            .map(|v| (v.addr.clone(), Arc::clone(&v.rp)))
            .collect()
    }

    /// Returns connected peers projected as [`PeerInfoSnapshot`], sorted by
    /// `id` ascending (Spec 14 §3.7, for `purse-jsonrpc` `getpeerinfo`).
    #[must_use]
    pub fn peer_info_snapshots(&self) -> Vec<PeerInfoSnapshot> {
        let mut out: Vec<PeerInfoSnapshot> = self
            .snapshot_peers()
            .iter()
            .map(|rp| PeerInfoSnapshot::from_peer(rp))
            .collect();
        out.sort_by_key(|p| p.id);
        out
    }

    /// Returns the number of currently connected peers.
    #[must_use]
    pub fn connected_peer_count(&self) -> usize {
        self.remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remotes
            .len()
    }

    pub(crate) fn snapshot_peers(&self) -> Vec<Arc<RemotePeer>> {
        self.remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remotes
            .values()
            .map(|e| Arc::clone(&e.rp))
            .collect()
    }

    /// Updates the EWMA response latency for peer `peer_id` (ADR-0014 `S10`).
    pub(crate) fn record_peer_latency(&self, peer_id: u64, elapsed: Duration) {
        let sample_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX).max(1);
        let st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = st.remotes.get(&peer_id) {
            let prev = entry.ewma_latency_ns.load(Ordering::Relaxed);
            let next = if prev == 0 {
                sample_ns
            } else {
                // EWMA alpha = 0.25: (3 * prev + sample) / 4
                prev.saturating_mul(3)
                    .saturating_add(sample_ns)
                    .saturating_div(4)
                    .max(1)
            };
            entry.ewma_latency_ns.store(next, Ordering::Relaxed);
        }
    }

    pub(crate) fn schedule_mempool_evict(&self, ctx: &Ctx, hash: Hash) -> Result<(), AnyError> {
        let tx = self
            .mempool_evict_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(tx) = tx else {
            return Ok(());
        };
        let cd = ctx.done_rx().unwrap_or_else(never);
        select! {
            recv(cd) -> _ => Err(ctx.err().unwrap_or_else(|| CANCELED.clone())),
            send(tx, hash) -> _ => Ok(()),
        }
    }

    fn notifications_snapshot(&self) -> Option<Notifications> {
        self.notifications
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn mixing_hook_snapshot(&self) -> Option<Arc<dyn SpvMixingHook>> {
        self.mixing_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn mixing_enabled(&self) -> bool {
        self.mixing_hook_snapshot()
            .is_some_and(|h| h.mixing_enabled())
    }

    fn mark_synced(&self) {
        if self
            .synced
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.synced
        {
            f(true);
        }
    }

    fn mark_unsynced(&self) {
        if self
            .synced
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if let Some(n) = self.notifications_snapshot()
                && let Some(f) = n.synced
            {
                f(false);
            }
            if let Some(td) = self
                .teardown_hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                td();
            }
        }
    }

    fn set_required_height(&self, tip_height: i32) {
        let req = if tip_height > 6 {
            tip_height.saturating_sub(6)
        } else {
            tip_height
        };
        self.lp.require_peer_height(req);
    }

    /// Runs the SPV synchronizer until fatal error, loss of all peers after
    /// becoming synced (`Kind::NoPeers`), or cancellation of `ctx`
    /// (`spv/sync.go:336-466`, Spec 14 §4.12).
    ///
    /// # Errors
    ///
    /// Returns `Kind::NoPeers` if all peers drop after syncing, `CANCELED` on
    /// context cancellation, or the first fatal sync error.
    pub fn run(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        if self
            .run_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(Error::from_parts(
                Op::from("spv.Syncer.Run"),
                Kind::Invalid,
                Some(AnyError::new("syncer may only be run once")),
            )
            .into());
        }

        let res = self.run_inner(ctx);

        // Final cleanup in Spec 14 §4.12 step 17 order:
        // 1. Clear network backend (already done in run_inner guard)
        // 2. Stop AddrBook (already done in run_inner guard)
        // 3. Cancel done_ctx so all WrapContext children wake immediately.
        let _ = self
            .done_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();

        res
    }

    fn run_inner(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let (tip_hash, tip_height) = self.wallet.main_chain_tip();
        self.set_required_height(tip_height);
        let rescan_point = self.wallet.rescan_point()?;

        if let Some(l) = &self.log {
            l.info(&format!(
                "Headers synced through block {tip_hash} height {tip_height}"
            ));
            if let Some(rp_hash) = rescan_point {
                let hdr = self.wallet.block_header(&rp_hash)?;
                l.info(&format!(
                    "Transactions synced through block {} height {}",
                    hdr.prev_block,
                    hdr.height.saturating_sub(1)
                ));
            } else {
                l.info(&format!(
                    "Transactions synced through block {tip_hash} height {tip_height}"
                ));
            }
        } else if let Some(rp_hash) = rescan_point {
            // Still validate rescan_point header exists (Spec 14 §4.12 step 5).
            let _ = self.wallet.block_header(&rp_hash)?;
        }

        // Reset initial-sync target snapshot for this `run()` session.
        self.initial_sync_target_height.store(0, Ordering::Release);
        *self
            .run_started_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());

        // Start AddrBook (restart-safe per OQ2 (a)).
        self.lp.addr_book().start();
        struct AddrBookGuard<'a> {
            book: &'a AddrBook,
        }
        impl Drop for AddrBookGuard<'_> {
            fn drop(&mut self) {
                self.book.stop();
            }
        }
        let _amgr_guard = AddrBookGuard {
            book: self.lp.addr_book(),
        };

        let persistent = self
            .persistent_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if persistent.is_empty() {
            self.lp.seed_peers(ctx, REQ_SVCS);
        }

        if let Some(err) = ctx.err() {
            return Err(err);
        }

        let (gctx, gcancel) = ctx.with_cancel();
        let gcancel_cell = Arc::new(Mutex::new(Some(gcancel)));
        let run_err: Arc<Mutex<Option<AnyError>>> = Arc::new(Mutex::new(None));

        // Teardown hook for `unsynced()` (Spec 14 §4.12 step 8): sets NoPeers
        // and cancels gctx.
        {
            let gc = Arc::clone(&gcancel_cell);
            let re = Arc::clone(&run_err);
            let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                {
                    let mut g = re.lock().unwrap_or_else(PoisonError::into_inner);
                    if g.is_none() {
                        *g = Some(
                            Error::from_parts(
                                Op::from("spv.Syncer"),
                                Kind::NoPeers,
                                Some(AnyError::new("Decred network is unreachable")),
                            )
                            .into(),
                        );
                    }
                }
                let _ = gc.lock().unwrap_or_else(PoisonError::into_inner).take();
            });
            *self
                .teardown_hook
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(hook);
        }

        // Install Syncer as wallet's NetworkBackend with RAII clear on exit.
        let backend_arc: Arc<dyn NetworkBackend> = Arc::clone(self) as Arc<dyn NetworkBackend>;
        self.wallet.set_network_backend(Some(backend_arc));
        struct BackendGuard<'a>(&'a Wallet);
        impl Drop for BackendGuard<'_> {
            fn drop(&mut self) {
                self.0.set_network_backend(None);
            }
        }
        let _backend_guard = BackendGuard(&self.wallet);

        // Wire mempool evictor channel.
        let (evict_tx, evict_rx) = unbounded::<Hash>();
        *self
            .mempool_evict_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(evict_tx);

        // Enable unsolicited getdata and inv forwarding before peer threads start.
        self.lp.add_handled_messages(MASK_GETDATA | MASK_INV);

        let mut handles: Vec<thread::JoinHandle<()>> = Vec::new();

        // 1. Inbound message pump threads (getdata, inv, headers announcements).
        {
            let s = Arc::clone(self);
            let c = gctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-getdata".to_string())
                .spawn(move || s.receive_get_data(&c))
            {
                handles.push(h);
            }
        }
        {
            let s = Arc::clone(self);
            let c = gctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-inv".to_string())
                .spawn(move || s.receive_inv(&c))
            {
                handles.push(h);
            }
        }
        {
            let s = Arc::clone(self);
            let c = gctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-headers-ann".to_string())
                .spawn(move || s.receive_headers_announcements(&c))
            {
                handles.push(h);
            }
        }

        // 2. Mempool eviction thread.
        {
            let s = Arc::clone(self);
            let c = gctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-mempool".to_string())
                .spawn(move || s.handle_mempool(&c, evict_rx))
            {
                handles.push(h);
            }
        }

        // 2b. Wallet background tasks (StakeShuffle mixing client, `spv/sync.go:447-459`).
        if self.mixing_enabled() {
            let w = Arc::clone(&self.wallet);
            let c = gctx.clone();
            let gc = Arc::clone(&gcancel_cell);
            let re = Arc::clone(&run_err);
            if let Ok(h) = thread::Builder::new()
                .name("spv-wallet-run".to_string())
                .spawn(move || {
                    if let Err(err) = w.run(&c)
                        && !c.is_done()
                    {
                        {
                            let mut g = re.lock().unwrap_or_else(PoisonError::into_inner);
                            if g.is_none() {
                                *g = Some(err);
                            }
                        }
                        let _ = gc.lock().unwrap_or_else(PoisonError::into_inner).take();
                    }
                })
            {
                handles.push(h);
            }
        }

        // 3. Peer acquisition threads (persistent OR candidate discovery).
        if !persistent.is_empty() {
            for addr in persistent {
                let (conns, stagger) =
                    effective_persistent_conns(self.cfg.connections_per_persistent_peer, &addr);
                for slot in 0..conns {
                    let s = Arc::clone(self);
                    let c = gctx.clone();
                    let a = addr.clone();
                    let init_delay = stagger.saturating_mul(u32::try_from(slot).unwrap_or(0));
                    if let Ok(h) = thread::Builder::new()
                        .name(if conns > 1 {
                            format!("spv-persist-{slot}")
                        } else {
                            "spv-persist".to_string()
                        })
                        .spawn(move || s.connect_to_persistent(&c, &a, init_delay))
                    {
                        handles.push(h);
                    }
                }
            }
        } else {
            let s = Arc::clone(self);
            let c = gctx.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-candidates".to_string())
                .spawn(move || s.connect_to_candidates(&c))
            {
                handles.push(h);
            }
        }

        // 4. Initial sync task (missing cfilters -> headers/cfilters -> rescan).
        {
            let s = Arc::clone(self);
            let c = gctx.clone();
            let gc = Arc::clone(&gcancel_cell);
            let re = Arc::clone(&run_err);
            if let Ok(h) = thread::Builder::new()
                .name("spv-init-sync".to_string())
                .spawn(move || {
                    if let Err(err) = s.run_initial_sync(&c) {
                        {
                            let mut g = re.lock().unwrap_or_else(PoisonError::into_inner);
                            if g.is_none() {
                                *g = Some(err);
                            }
                        }
                        let _ = gc.lock().unwrap_or_else(PoisonError::into_inner).take();
                    }
                })
            {
                handles.push(h);
            }
        }

        // Wait until gctx cancels (via outer ctx, teardown NoPeers, or fatal init error).
        let gdone = gctx.done_rx().unwrap_or_else(never);
        let _ = gdone.recv();

        // Cancel gctx (idempotent), wake all waiters, drop mempool channel, and
        // disconnect every connected peer so every background thread exits cleanly.
        let _ = gcancel_cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        *self
            .mempool_evict_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.remotes_cv.notify_all();
        for rp in self.snapshot_peers() {
            rp.disconnect(Some(CANCELED.clone()));
        }
        // Clear R8 block cache if still populated.
        self.discovery_block_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();

        for h in handles {
            let _ = h.join();
        }

        // Clear teardown hook to drop Arc cycles.
        *self
            .teardown_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;

        if let Some(err) = ctx.err() {
            return Err(err);
        }
        let final_err = run_err
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(err) = final_err {
            return Err(err);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Peer acquisition & lifecycle (Spec 14 §4.13)
    // -----------------------------------------------------------------------

    fn breaks_min_version_target(remotes: &HashMap<u64, PeerEntry>, rp: &RemotePeer) -> bool {
        if rp.pver() >= MIN_VERSION {
            return false;
        }
        if remotes.len() < 5 {
            return false;
        }
        let high_ver = remotes
            .values()
            .filter(|e| e.rp.pver() >= MIN_VERSION)
            .count();
        high_ver < MIN_VERSION_TARGET
    }

    fn peer_candidate(&self, svcs: ServiceFlag) -> Option<String> {
        let now = GoTime::now();
        const TEN_MIN_NANOS: i64 = 10 * 60 * 1_000_000_000;

        for tries in 0..100usize {
            let ka_ref = self.lp.addr_book().get_address()?;
            let (key, last_attempt, ka_svcs) = {
                let ka = ka_ref.lock().unwrap_or_else(PoisonError::into_inner);
                (
                    ka.net_address().key(),
                    ka.last_attempt(),
                    ka.net_address().services,
                )
            };
            let mut st = self
                .remotes_mu
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if st.connecting.contains(&key) || st.remotes.values().any(|e| e.addr == key) {
                continue;
            }
            if tries < 30
                && let Some(la) = last_attempt
                && now.duration_since(la) < TEN_MIN_NANOS
            {
                continue;
            }
            if tries < 50 && (ka_svcs.0 & svcs.0) != svcs.0 {
                continue;
            }
            st.connecting.insert(key.clone());
            return Some(key);
        }
        None
    }

    fn connect_to_persistent(self: &Arc<Self>, ctx: &Ctx, raddr: &str, initial_delay: Duration) {
        if !initial_delay.is_zero() && sleep_or_cancel(ctx, initial_delay) {
            return;
        }
        let mut d = Duration::ZERO;
        while !ctx.is_done() {
            let jitter_ns = backoff_jitter();
            let delay = signed_add_duration(d.checked_div(5).unwrap_or(Duration::ZERO), jitter_ns);
            let delay = self.clamp_backoff(delay);
            let connected = self.connect_and_run_peer(ctx, delay, raddr, true);
            if ctx.is_done() {
                break;
            }
            let base = if connected {
                Duration::ZERO
            } else {
                signed_add_duration(d, jitter_ns)
            };
            d = self.clamp_backoff(next_backoff(base));
        }
    }

    fn connect_to_candidates(self: &Arc<Self>, ctx: &Ctx) {
        let target = self.cfg.target_peer_count.max(1);
        let (slot_tx, slot_rx) = bounded::<()>(target);
        for _ in 0..target {
            let _ = slot_tx.send(());
        }
        let cd = ctx.done_rx().unwrap_or_else(never);
        let mut child_handles: Vec<thread::JoinHandle<()>> = Vec::new();

        while !ctx.is_done() {
            select! {
                recv(cd) -> _ => break,
                recv(slot_rx) -> res => {
                    if res.is_err() {
                        break;
                    }
                }
            }
            let Some(raddr) = self.peer_candidate(REQ_SVCS) else {
                let _ = slot_tx.send(());
                if sleep_or_cancel(ctx, self.cfg.candidate_retry_delay) {
                    break;
                }
                continue;
            };

            let s = Arc::clone(self);
            let c = ctx.clone();
            let stx = slot_tx.clone();
            let raddr_thread = raddr.clone();
            if let Ok(h) = thread::Builder::new()
                .name("spv-peer".to_string())
                .spawn(move || {
                    let b = {
                        s.backoffs
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get(&raddr_thread)
                            .copied()
                    };
                    let (delay, jitter_ns) = match b {
                        None => {
                            let j = initial_candidate_jitter();
                            #[allow(
                                clippy::cast_possible_wrap,
                                reason = "initial_candidate_jitter < 200ms"
                            )]
                            (j, j.as_nanos() as i64)
                        }
                        Some(bs) => {
                            let j = backoff_jitter();
                            let rem = bs.next_time.saturating_duration_since(Instant::now());
                            (signed_add_duration(rem, j), j)
                        }
                    };
                    let delay = s.clamp_backoff(delay);
                    let connected = s.connect_and_run_peer(&c, delay, &raddr_thread, false);
                    {
                        let mut bm = s.backoffs.lock().unwrap_or_else(PoisonError::into_inner);
                        if connected {
                            bm.remove(&raddr_thread);
                        } else {
                            let prev_dur = b.map_or(Duration::ZERO, |x| x.duration);
                            let next_dur = s.clamp_backoff(next_backoff(signed_add_duration(
                                prev_dur, jitter_ns,
                            )));
                            if next_dur.is_zero() {
                                bm.remove(&raddr_thread);
                            } else {
                                bm.insert(
                                    raddr_thread,
                                    BackoffState {
                                        duration: next_dur,
                                        next_time: Instant::now()
                                            .checked_add(next_dur)
                                            .unwrap_or_else(Instant::now),
                                    },
                                );
                            }
                        }
                    }
                    let _ = stx.send(());
                })
            {
                child_handles.push(h);
            } else {
                self.remotes_mu
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .connecting
                    .remove(&raddr);
                let _ = slot_tx.send(());
            }

            // Reap finished peer threads to avoid unbounded handle growth.
            child_handles.retain(|h| !h.is_finished());
        }

        for h in child_handles {
            let _ = h.join();
        }
    }

    fn clamp_backoff(&self, d: Duration) -> Duration {
        match self.cfg.max_backoff_override {
            Some(cap) => d.min(cap),
            None => d,
        }
    }

    fn connect_and_run_peer(
        self: &Arc<Self>,
        ctx: &Ctx,
        backoff: Duration,
        raddr: &str,
        persistent: bool,
    ) -> bool {
        if !backoff.is_zero() {
            if let Some(l) = &self.log {
                l.trace(&format!(
                    "connectAndRunPeer({raddr}): sleeping backoff {backoff:?}"
                ));
            }
            if sleep_or_cancel(ctx, backoff) {
                self.remotes_mu
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .connecting
                    .remove(raddr);
                return false;
            }
        }

        let rp = match self.lp.connect_outbound(ctx, raddr, REQ_SVCS) {
            Ok(rp) => rp,
            Err(err) => {
                self.remotes_mu
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .connecting
                    .remove(raddr);
                if !ctx.is_done()
                    && let Some(l) = &self.log
                {
                    l.warn(&format!("Peering attempt failed: {err}"));
                }
                return false;
            }
        };

        let peer_count: i32;
        {
            let mut st = self
                .remotes_mu
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.connecting.remove(raddr);
            if !persistent && Self::breaks_min_version_target(&st.remotes, &rp) {
                drop(st);
                if let Some(l) = &self.log {
                    l.debug(&format!(
                        "Disconnecting {raddr}: {ERR_BREAKS_MIN_VERSION_TARGET}"
                    ));
                }
                rp.disconnect(Some(AnyError::new(ERR_BREAKS_MIN_VERSION_TARGET)));
                return false;
            }
            st.remotes.insert(
                rp.id(),
                PeerEntry {
                    addr: raddr.to_string(),
                    rp: Arc::clone(&rp),
                    in_flight_cf: Arc::new(AtomicU32::new(0)),
                    ewma_latency_ns: Arc::new(AtomicU64::new(0)),
                },
            );
            peer_count = i32::try_from(st.remotes.len()).unwrap_or(i32::MAX);
            self.remotes_cv.notify_all();
        }

        // Track initial-sync target height (`S12`). During the initial
        // peer-connect burst (first 30 s of `Syncer::run`), always take the
        // maximum positive advertised height so a straggler connecting first
        // cannot pin `initial_sync_target_height` below the honest peers' tip.
        // After the burst, ignore small mid-sync tip creep (<= 100 blocks) so
        // healthy peers connected at sync start are not dropped during a long
        // initial sync.
        const INITIAL_PEER_BURST_WINDOW: Duration = Duration::from_secs(30);
        let peer_init_h = rp.initial_height();
        if peer_init_h > 0 {
            let in_startup_burst = self
                .run_started_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_none_or(|t| t.elapsed() < INITIAL_PEER_BURST_WINDOW);
            let mut cur_target = self.initial_sync_target_height.load(Ordering::Acquire);
            while cur_target == 0
                || (in_startup_burst && peer_init_h > cur_target)
                || peer_init_h > cur_target.saturating_add(100)
            {
                match self.initial_sync_target_height.compare_exchange(
                    cur_target,
                    peer_init_h,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(v) => cur_target = v,
                }
            }
        }

        if let Some(l) = &self.log {
            l.info(&format!(
                "New peer {raddr} {} version={} {}",
                rp.ua(),
                rp.pver(),
                rp.services()
            ));
        }
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.peer_connected
        {
            f(peer_count, raddr);
        }

        // Run peerStartup, then block until peer disconnects.
        if let Err(err) = self.peer_startup(ctx, &rp) {
            if ctx.is_done() {
                if let Some(l) = &self.log {
                    l.info(&format!("Lost peer {raddr}"));
                }
            } else if let Some(l) = &self.log {
                l.warn(&format!(
                    "Unable to complete startup sync with peer {raddr}: {err}"
                ));
            }
            rp.disconnect(Some(err));
        } else {
            let err = rp.wait_err();
            if ctx.is_done() {
                if let Some(l) = &self.log {
                    l.info(&format!("Lost peer {raddr}"));
                }
            } else if let Some(l) = &self.log {
                l.warn(&format!("Lost peer {raddr}: {err}"));
            }
        }

        // Remove peer from active map, notify, and trigger unsynced() if 0.
        let remaining: i32;
        {
            let mut st = self
                .remotes_mu
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.remotes.remove(&rp.id());
            remaining = i32::try_from(st.remotes.len()).unwrap_or(i32::MAX);
            self.remotes_cv.notify_all();
        }
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.peer_disconnected
        {
            f(remaining, raddr);
        }
        if remaining == 0 {
            self.mark_unsynced();
        }
        rp.disconnect_and_join(None);
        true
    }

    // -----------------------------------------------------------------------
    // Peer selection (Spec 14 §4.14, OQ4 Q-10 fix, ADR-0014 S6/S10)
    // -----------------------------------------------------------------------

    /// Waits for an eligible connected peer without busy-looping (`OQ4 / Q-10`
    /// fix) and selects using ADR-0014 `S10` latency-weighted selection (80%
    /// lowest EWMA latency, 20% uniform-random exploration).
    pub(crate) fn wait_for_remote_excluding<F>(
        &self,
        ctx: &Ctx,
        is_eligible: F,
        wait_eligible: bool,
        prefer_exclude_peer_id: Option<u64>,
    ) -> Result<Option<Arc<RemotePeer>>, AnyError>
    where
        F: Fn(&RemotePeer) -> bool,
    {
        let mut st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            if st.remotes.is_empty() {
                let (guard, _) = self
                    .remotes_cv
                    .wait_timeout(st, Duration::from_millis(50))
                    .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                continue;
            }

            let mut eligible: Vec<&PeerEntry> =
                st.remotes.values().filter(|e| is_eligible(&e.rp)).collect();

            if eligible.is_empty() {
                if !wait_eligible {
                    return Ok(None);
                }
                let (guard, _) = self
                    .remotes_cv
                    .wait_timeout(st, Duration::from_millis(50))
                    .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                continue;
            }

            // Softly exclude `prefer_exclude_peer_id` when at least one other
            // eligible peer exists.
            if let Some(excl) = prefer_exclude_peer_id
                && eligible.len() > 1
            {
                eligible.retain(|e| e.rp.id() != excl);
            }

            let chosen = Self::pick_s10(&eligible);
            return Ok(Some(Arc::clone(&chosen.rp)));
        }
    }

    /// Acquires an exclusive `getheaders` lease on an eligible peer not
    /// currently serving another `getheaders` request (`S6` & `S8`).
    fn acquire_header_peer(
        &self,
        ctx: &Ctx,
        min_height: i32,
        wait_eligible: bool,
        prefer_exclude_peer_id: Option<u64>,
    ) -> Result<Option<(Arc<RemotePeer>, HeaderPeerGuard<'_>)>, AnyError> {
        let mut st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            if st.remotes.is_empty() {
                let (guard, _) = self
                    .remotes_cv
                    .wait_timeout(st, Duration::from_millis(50))
                    .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                continue;
            }

            let active_hdrs = self
                .active_header_peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut eligible: Vec<&PeerEntry> = st
                .remotes
                .values()
                .filter(|e| {
                    pick_for_get_headers(&e.rp, min_height) && !active_hdrs.contains(&e.rp.id())
                })
                .collect();

            if eligible.is_empty() {
                let any_hdr_matching = st
                    .remotes
                    .values()
                    .any(|e| pick_for_get_headers(&e.rp, min_height));
                drop(active_hdrs);
                if !wait_eligible && !any_hdr_matching {
                    return Ok(None);
                }
                let (guard, _) = self
                    .remotes_cv
                    .wait_timeout(st, Duration::from_millis(25))
                    .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                continue;
            }

            if let Some(excl) = prefer_exclude_peer_id
                && eligible.len() > 1
            {
                let filtered: Vec<&PeerEntry> = eligible
                    .iter()
                    .copied()
                    .filter(|e| e.rp.id() != excl)
                    .collect();
                if !filtered.is_empty() {
                    eligible = filtered;
                }
            }

            let chosen = Self::pick_s10(&eligible);
            let pid = chosen.rp.id();
            let rp = Arc::clone(&chosen.rp);
            drop(active_hdrs);
            self.active_header_peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(pid);
            return Ok(Some((
                rp,
                HeaderPeerGuard {
                    set: &self.active_header_peers,
                    cv: &self.remotes_cv,
                    peer_id: pid,
                },
            )));
        }
    }

    fn try_acquire_specific_header_peer(&self, peer_id: u64) -> Option<HeaderPeerGuard<'_>> {
        let mut set = self
            .active_header_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if set.insert(peer_id) {
            Some(HeaderPeerGuard {
                set: &self.active_header_peers,
                cv: &self.remotes_cv,
                peer_id,
            })
        } else {
            None
        }
    }

    /// Acquires a cfilter slot on an eligible peer respecting ADR-0014 `S6`
    /// (`in_flight_cf < max_cfilters_per_peer`, excluding active header peers
    /// when another peer is eligible) and `S10` (latency-weighted + 20% random
    /// exploration).
    pub(crate) fn acquire_cfilter_peer(
        &self,
        ctx: &Ctx,
        last_header_height: i32,
        prefer_exclude: Option<u64>,
        deadline: Instant,
    ) -> Result<Option<CFilterPeerLease>, AnyError> {
        let max_per_peer = self.cfg.max_cfilters_per_peer.max(1);
        let mut st = self
            .remotes_mu
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let mut eligible: Vec<&PeerEntry> = st
                .remotes
                .values()
                .filter(|e| {
                    pick_for_get_cfilters(&e.rp, last_header_height)
                        && e.in_flight_cf.load(Ordering::Acquire) < max_per_peer
                })
                .collect();

            if eligible.is_empty() {
                let wait_dur = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(25));
                let (guard, _) = self
                    .remotes_cv
                    .wait_timeout(st, wait_dur)
                    .unwrap_or_else(PoisonError::into_inner);
                st = guard;
                continue;
            }

            // ADR-0014 S6: never send getcfsv2 to any active header peer while
            // another eligible peer has capacity.
            if eligible.len() > 1 {
                let active_hdrs = self
                    .active_header_peers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !active_hdrs.is_empty() {
                    let non_hdr: Vec<&PeerEntry> = eligible
                        .iter()
                        .copied()
                        .filter(|e| !active_hdrs.contains(&e.rp.id()))
                        .collect();
                    if !non_hdr.is_empty() {
                        eligible = non_hdr;
                    }
                }
            }
            if let Some(excl) = prefer_exclude
                && eligible.len() > 1
            {
                let filtered: Vec<&PeerEntry> = eligible
                    .iter()
                    .copied()
                    .filter(|e| e.rp.id() != excl)
                    .collect();
                if !filtered.is_empty() {
                    eligible = filtered;
                }
            }

            let chosen = Self::pick_s10(&eligible);
            chosen.in_flight_cf.fetch_add(1, Ordering::AcqRel);
            return Ok(Some(CFilterPeerLease {
                rp: Arc::clone(&chosen.rp),
                in_flight_cf: Arc::clone(&chosen.in_flight_cf),
                ewma_latency_ns: Arc::clone(&chosen.ewma_latency_ns),
                cv: Arc::clone(&self.remotes_cv),
            }));
        }
    }

    /// Computes the ADR-0014 `S11` tail-latency hedge threshold when at least 2
    /// connected peers have EWMA RTT samples.
    fn s11_hedge_delay(&self) -> Option<Duration> {
        if !self.cfg.enable_s11_hedging {
            return None;
        }
        let mut samples: Vec<u64> = {
            let st = self
                .remotes_mu
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if st.remotes.len() < 2 {
                return None;
            }
            st.remotes
                .values()
                .map(|e| e.ewma_latency_ns.load(Ordering::Relaxed))
                .filter(|&ns| ns > 0)
                .collect()
        };
        if samples.len() < 2 {
            return None;
        }
        samples.sort_unstable();
        let median_ns = samples[samples.len() / 2];
        let max_ns = *samples.last().unwrap_or(&median_ns);
        let thresh_ns = (max_ns.saturating_mul(2)).max(median_ns.saturating_mul(3));
        Some(
            Duration::from_nanos(thresh_ns)
                .clamp(Duration::from_millis(120), Duration::from_secs(5)),
        )
    }

    /// Executes a `getcfsv2` / `getcfilterv2` chunk with optional ADR-0014 `S11`
    /// tail-latency hedging (`<= 5%` extra requests, background drain of the
    /// slower peer so `spv_unexpected_disconnects == 0` and true RTT is sampled).
    #[allow(clippy::too_many_arguments, reason = "shared S6/S10/S11/S13 helper")]
    pub(crate) fn fetch_p2p_cfilters_hedged(
        &self,
        outer_ctx: &Ctx,
        req_ctx: &Ctx,
        lease1: CFilterPeerLease,
        hashes: &[Hash],
        contiguous: bool,
        last_height: i32,
        is_tail_chunk: bool,
        op_name: &'static str,
    ) -> Result<(Arc<RemotePeer>, Vec<purse_p2p::FilterProof>, Duration), AnyError> {
        fn run_one(
            c: &Ctx,
            lease: CFilterPeerLease,
            hashes: &[Hash],
            contiguous: bool,
            _op_name: &'static str,
        ) -> (
            Arc<RemotePeer>,
            Result<Vec<purse_p2p::FilterProof>, AnyError>,
            Duration,
        ) {
            let t0 = Instant::now();
            let res = if contiguous && hashes.len() > 1 && lease.rp.pver() >= PVER {
                lease.rp.batched_cfilters_v2_for_hashes(c, hashes)
            } else {
                lease.rp.cfilters_v2(c, hashes)
            };
            let elapsed = t0.elapsed();
            if res.is_ok() {
                let sample_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX).max(1);
                let prev = lease.ewma_latency_ns.load(Ordering::Relaxed);
                let next = if prev == 0 {
                    sample_ns
                } else {
                    prev.saturating_mul(3).saturating_add(sample_ns) / 4
                };
                lease.ewma_latency_ns.store(next.max(1), Ordering::Relaxed);
            }
            let rp = Arc::clone(&lease.rp);
            drop(lease);
            (rp, res, elapsed)
        }

        let total_reqs = self
            .cf_requests_total
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let cur_hedges = self.cf_hedges_total.load(Ordering::Relaxed);
        let cur_inflight = u64::from(self.cf_hedges_inflight.load(Ordering::Relaxed));
        let can_arm_hedge = is_tail_chunk
            && cur_inflight < 4
            && cur_hedges
                .saturating_add(cur_inflight)
                .saturating_add(1)
                .saturating_mul(20)
                <= total_reqs;

        let Some(hedge_delay) = (if can_arm_hedge {
            self.s11_hedge_delay()
        } else {
            None
        }) else {
            let (rp, res, elapsed) = run_one(req_ctx, lease1, hashes, contiguous, op_name);
            return res.map(|fps| (rp, fps, elapsed));
        };

        // Arm S11 straggler race on this tail chunk. Use `outer_ctx` on detached
        // workers so neither peer's wire reply is cancelled mid-flight if the
        // other peer wins!
        let rp1_id = lease1.rp.id();
        let hashes_arc: Arc<[Hash]> = Arc::from(hashes);
        let (tx, rx) = bounded::<(
            Arc<RemotePeer>,
            Result<Vec<purse_p2p::FilterProof>, AnyError>,
            Duration,
        )>(2);

        let tx1 = tx.clone();
        let c1 = outer_ctx.clone();
        let h1 = Arc::clone(&hashes_arc);
        if thread::Builder::new()
            .name("spv-cf-h1".to_string())
            .spawn(move || {
                let out = run_one(&c1, lease1, &h1, contiguous, op_name);
                let _ = tx1.send(out);
            })
            .is_err()
        {
            // `lease1` was dropped if spawn failed; return retryable error.
            return Err(AnyError::new("hedge worker spawn refused"));
        }

        let req_done = req_ctx.done_rx().unwrap_or_else(never);
        let first_wait = select! {
            recv(rx) -> msg => {
                let (rp, res, elapsed) = msg.map_err(|_| AnyError::new("hedge channel closed"))?;
                return res.map(|fps| (rp, fps, elapsed));
            }
            recv(req_done) -> _ => {
                return Err(req_ctx.err().unwrap_or_else(|| CANCELED.clone()));
            }
            recv(after(hedge_delay)) -> _ => None::<()>,
        };
        let _ = first_wait;

        // Primary straggled past `hedge_delay`: try non-blockingly acquiring a
        // second eligible peer `!= rp1_id` within the `<= 5%` budget.
        let mut spawned_second = false;
        let now = Instant::now();
        if let Ok(Some(lease2)) = self.acquire_cfilter_peer(
            outer_ctx,
            last_height,
            Some(rp1_id),
            now.checked_add(Duration::from_millis(5)).unwrap_or(now),
        ) {
            if lease2.rp.id() != rp1_id {
                self.cf_hedges_total.fetch_add(1, Ordering::Relaxed);
                self.cf_hedges_inflight.fetch_add(1, Ordering::AcqRel);
                let inflight_ref = &self.cf_hedges_inflight as *const AtomicU32 as usize;
                let _ = inflight_ref;
                let tx2 = tx;
                let c2 = outer_ctx.clone();
                let h2 = Arc::clone(&hashes_arc);
                if thread::Builder::new()
                    .name("spv-cf-h2".to_string())
                    .spawn(move || {
                        let out = run_one(&c2, lease2, &h2, contiguous, op_name);
                        let _ = tx2.send(out);
                    })
                    .is_ok()
                {
                    spawned_second = true;
                }
                self.cf_hedges_inflight.fetch_sub(1, Ordering::AcqRel);
            }
        } else {
            drop(tx);
        }

        // Wait for the first winning `Ok`, or return the error if all attempts fail.
        let expected_replies = if spawned_second { 2usize } else { 1usize };
        let mut last_err: Option<AnyError> = None;
        for _ in 0..expected_replies {
            select! {
                recv(rx) -> msg => {
                    match msg {
                        Ok((rp, Ok(fps), elapsed)) => return Ok((rp, fps, elapsed)),
                        Ok((_, Err(err), _)) => last_err = Some(err),
                        Err(_) => break,
                    }
                }
                recv(req_done) -> _ => {
                    return Err(req_ctx.err().unwrap_or_else(|| CANCELED.clone()));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| AnyError::new("hedged cfilter fetch failed")))
    }

    /// ADR-0014 `S10` peer picker: 80% lowest EWMA latency (with unsampled
    /// peers preferred to gather initial samples), 20% uniform-random
    /// exploration across `eligible` to prevent peer capture.
    fn pick_s10<'a>(eligible: &[&'a PeerEntry]) -> &'a PeerEntry {
        debug_assert!(!eligible.is_empty());
        if eligible.len() == 1 {
            return eligible[0];
        }
        let mut prng = Prng::new().unwrap_or_else(|_| Prng::from_seed([0x3cu8; 32]));
        let roll = prng.uint64() % 100;
        if roll < 20 {
            // 20% uniform-random exploration share.
            let idx = usize::try_from(
                prng.uint64()
                    .checked_rem(eligible.len() as u64)
                    .unwrap_or(0),
            )
            .unwrap_or(0);
            return eligible[idx];
        }

        // Prefer unsampled peers first (so every peer gets measured), otherwise
        // pick the peer with lowest EWMA latency (tie-broken by fewer in-flight).
        let unsampled: Vec<&PeerEntry> = eligible
            .iter()
            .copied()
            .filter(|e| e.ewma_latency_ns.load(Ordering::Relaxed) == 0)
            .collect();
        if !unsampled.is_empty() {
            let idx = usize::try_from(
                prng.uint64()
                    .checked_rem(unsampled.len() as u64)
                    .unwrap_or(0),
            )
            .unwrap_or(0);
            return unsampled[idx];
        }

        eligible
            .iter()
            .copied()
            .min_by_key(|e| {
                (
                    e.ewma_latency_ns.load(Ordering::Relaxed),
                    e.in_flight_cf.load(Ordering::Relaxed),
                )
            })
            .unwrap_or(eligible[0])
    }

    // -----------------------------------------------------------------------
    // Initial sync (Spec 14 §4.15 & §4.20, ADR-0014 S1-S6/S10/S12/S13/S15)
    // -----------------------------------------------------------------------

    fn run_initial_sync(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        // 1. Missing cfilters backfill (`FetchMissingCFiltersWithProgress`).
        self.fetch_missing_cfilters_stage(ctx)?;

        // 2. Pipelined headers + cfilters + chain switch (`initialSyncHeaders`).
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.fetch_headers_started
        {
            f();
        }
        if let Some(l) = &self.log {
            l.debug("Fetching headers and CFilters...");
        }
        self.initial_sync_headers(ctx)?;
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.fetch_headers_finished
        {
            f();
        }

        // 3. Discovery + LoadActiveDataFilters + Rescan (`initialSyncRescan`).
        self.initial_sync_rescan(ctx)?;

        // Release R8 discovery block cache so steady-state RSS is 0.
        self.initial_sync_finished.store(true, Ordering::Release);
        self.discovery_block_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();

        // Signal `peerStartup` waiters that initial sync is done.
        let _ = self
            .initial_sync_done_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Ok(())
    }

    fn fetch_missing_cfilters_stage(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        if let Some(l) = &self.log {
            l.debug("Fetching missing CFilters...");
        }
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.fetch_missing_cfilters_started
        {
            f();
        }

        let (prog_tx, prog_rx) = mpsc::channel::<MissingCFilterProgress>();
        let w = Arc::clone(&self.wallet);
        let c = ctx.clone();
        let backend = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("spv-missing-cf".to_string())
            .spawn(move || {
                w.fetch_missing_cfilters_with_progress(&c, &*backend, prog_tx);
            })
            .map_err(|e| AnyError::new(format!("spawn missing cfilters thread: {e}")))?;

        let mut stage_err: Option<AnyError> = None;
        while let Ok(p) = prog_rx.recv() {
            if let Some(err) = p.err {
                stage_err = Some(err);
                break;
            }
            if let Some(n) = self.notifications_snapshot()
                && let Some(f) = n.fetch_missing_cfilters_progress
            {
                f(p.block_height_start, p.block_height_end);
            }
        }
        let _ = handle.join();
        if let Some(err) = stage_err {
            return Err(err);
        }

        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.fetch_missing_cfilters_finished
        {
            f();
        }
        if let Some(l) = &self.log {
            l.debug("Fetched all missing cfilters");
        }
        Ok(())
    }

    fn initial_sync_headers(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let sync_start = Instant::now();
        let pipe_depth = self.cfg.header_pipeline_depth.max(1);
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let (stage1_tx, stage1_rx) = bounded::<HeaderBatchMsg>(pipe_depth.max(8));
            let (stage2_tx, stage2_rx) = bounded::<HeaderBatchMsg>(pipe_depth.max(24));

            let inv_gen = Arc::new(AtomicU64::new(0));
            let (pipe_ctx, pipe_cancel) = ctx.with_cancel();
            let pipe_cancel_cell = Arc::new(Mutex::new(Some(pipe_cancel)));
            let pipe_err: Arc<Mutex<Option<AnyError>>> = Arc::new(Mutex::new(None));

            // Stage 1: Header fetcher (S1, S2, S5, S10).
            let h1 = {
                let s = Arc::clone(self);
                let c = pipe_ctx.clone();
                let gen_ref = Arc::clone(&inv_gen);
                let pc = Arc::clone(&pipe_cancel_cell);
                let pe = Arc::clone(&pipe_err);
                thread::Builder::new()
                    .name("spv-stage1-hdrs".to_string())
                    .spawn(move || {
                        if let Err(err) = s.stage1_fetch_headers(&c, &gen_ref, stage1_tx) {
                            record_pipe_err(&pe, &pc, err);
                        }
                    })
                    .map_err(|e| AnyError::new(format!("spawn stage1: {e}")))?
            };

            // Stage 2: Sliding-window cfilter fetcher (S6, S10, S13, S15 + ADR-0019).
            let h2 = {
                let s = Arc::clone(self);
                let c = pipe_ctx.clone();
                let gen_ref = Arc::clone(&inv_gen);
                let pc = Arc::clone(&pipe_cancel_cell);
                let pe = Arc::clone(&pipe_err);
                thread::Builder::new()
                    .name("spv-stage2-cfs".to_string())
                    .spawn(move || {
                        if let Err(err) =
                            s.stage2_fetch_cfilters(&c, &gen_ref, stage1_rx, stage2_tx)
                        {
                            record_pipe_err(&pe, &pc, err);
                        }
                    })
                    .map_err(|e| AnyError::new(format!("spawn stage2: {e}")))?
            };

            // Stage 3: Chain switch with ADR-0014 S3 relaxed durability.
            let h3 = {
                let s = Arc::clone(self);
                let c = pipe_ctx.clone();
                let gen_ref = Arc::clone(&inv_gen);
                let pc = Arc::clone(&pipe_cancel_cell);
                let pe = Arc::clone(&pipe_err);
                thread::Builder::new()
                    .name("spv-stage3-switch".to_string())
                    .spawn(move || {
                        if let Err(err) = s.stage3_chain_switch(&c, &gen_ref, stage2_rx, sync_start)
                        {
                            record_pipe_err(&pe, &pc, err);
                        }
                    })
                    .map_err(|e| AnyError::new(format!("spawn stage3: {e}")))?
            };

            let _ = h1.join();
            let _ = h2.join();
            let _ = h3.join();

            if let Some(err) = pipe_err
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                if err.to_string().contains(ERR_CFILTER_WATCHDOG_TRIGGERED) && !ctx.is_done() {
                    // Stage 1 had already sent a `done` sentinel for an earlier
                    // generation before Stage 2's watchdog (or Stage 3's
                    // rejection) invalidated the final batch; restart the
                    // pipeline cleanly from the current wallet tip.
                    continue;
                }
                return Err(err);
            }
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            return Ok(());
        }
    }

    fn stage1_fetch_headers(
        &self,
        ctx: &Ctx,
        inv_gen: &AtomicU64,
        out_tx: Sender<HeaderBatchMsg>,
    ) -> Result<(), AnyError> {
        struct AnchorPrefetchQueue {
            /// Per-segment FIFO of `(serving_peer, raw_headers)` batches.
            segments: Vec<VecDeque<(Arc<RemotePeer>, Vec<BlockHeader>)>>,
            buffered_headers: usize,
        }

        impl AnchorPrefetchQueue {
            fn try_pop_linked(
                &mut self,
                cur_height: u32,
                cur_hash: Hash,
            ) -> Option<(Arc<RemotePeer>, Vec<BlockHeader>)> {
                let want_h = cur_height.checked_add(1)?;
                for seg in &mut self.segments {
                    while let Some((_, front_hdrs)) = seg.front() {
                        // Discard stale batches already behind Stream 0's height.
                        if front_hdrs
                            .last()
                            .is_none_or(|last| last.height <= cur_height)
                        {
                            if let Some(stale) = seg.pop_front() {
                                self.buffered_headers =
                                    self.buffered_headers.saturating_sub(stale.1.len());
                            }
                            continue;
                        }
                        let Some(first) = front_hdrs.first() else {
                            break;
                        };
                        if first.height > want_h {
                            break;
                        }
                        // `first.height <= want_h && last.height >= want_h`: check
                        // whether the header at `want_h` cryptographically links
                        // to Stream 0's `cur_hash`.
                        let skip = (want_h.saturating_sub(first.height)) as usize;
                        if front_hdrs
                            .get(skip)
                            .is_some_and(|h| h.height == want_h && h.prev_block == cur_hash)
                        {
                            let (rp, mut hdrs) = seg.pop_front()?;
                            self.buffered_headers =
                                self.buffered_headers.saturating_sub(hdrs.len());
                            if skip > 0 {
                                hdrs.drain(..skip);
                            }
                            return Some((rp, hdrs));
                        }
                        break;
                    }
                }
                None
            }

            fn purge_peer(&mut self, bad_peer_id: u64) {
                for seg in &mut self.segments {
                    if let Some(pos) = seg.iter().position(|(p, _)| p.id() == bad_peer_id) {
                        // Drop from `pos` onward in this segment so continuity
                        // is never broken; Stream 0 will fill any gap live.
                        let removed = seg.split_off(pos);
                        for (_, h) in removed {
                            self.buffered_headers = self.buffered_headers.saturating_sub(h.len());
                        }
                    }
                }
            }

            fn clear_all(&mut self) {
                for seg in &mut self.segments {
                    seg.clear();
                }
                self.buffered_headers = 0;
            }
        }

        let net = self.wallet.chain_params().net;
        let genesis_hash = self.wallet.chain_params().genesis_hash;
        let initial_tip_h = u32::try_from(self.wallet.main_chain_tip().1.max(0)).unwrap_or(0);
        let raw_anchors: Vec<(u32, Hash)> = match &self.cfg.header_anchors_override {
            Some(custom) => custom.clone(),
            None => shipped_header_anchors(net).to_vec(),
        };
        let active_anchors: Vec<(u32, Hash)> = raw_anchors
            .into_iter()
            .filter(|&(h, _)| h > initial_tip_h.saturating_add(2_000))
            .collect();

        let s8_queue = Mutex::new(AnchorPrefetchQueue {
            segments: (0..active_anchors.len()).map(|_| VecDeque::new()).collect(),
            buffered_headers: 0,
        });
        let s8_cv = Condvar::new();
        let (s8_ctx, s8_cancel) = ctx.with_cancel();

        thread::scope(|s8_scope| -> Result<(), AnyError> {
            // Spawn ADR-0014 `S8` parallel anchor prefetch streams (`<= 7`
            // workers). Each worker treats its anchor strictly as a locator
            // hint; Stream 0 consumes a prefetched batch ONLY once its
            // `prev_block` links to the genesis-validated chain and passes
            // `process_fetched_headers`.
            for (seg_idx, &(start_h, start_hash)) in active_anchors.iter().enumerate() {
                if seg_idx >= 7 {
                    break;
                }
                let stop_info = active_anchors.get(seg_idx.saturating_add(1)).copied();
                let stop_h = stop_info.map_or(u32::MAX, |(h, _)| h);
                let wctx = s8_ctx.clone();
                let q_ref = &s8_queue;
                let cv_ref = &s8_cv;
                let _ = thread::Builder::new()
                    .name(format!("spv-s8-hdr{seg_idx}"))
                    .spawn_scoped(s8_scope, move || {
                        // Brief stagger so Stream 0 grabs the fastest peer first
                        // and peers finish handshaking before anchor workers start.
                        if sleep_or_cancel(
                            &wctx,
                            Duration::from_millis(
                                20u64.saturating_mul((seg_idx as u64).saturating_add(1)),
                            ),
                        ) {
                            return;
                        }
                        let mut cur_h = start_h;
                        let mut cur_hash = start_hash;
                        let mut excluded_peers: HashSet<u64> = HashSet::new();
                        let mut last_failed: Option<u64> = None;

                        while !wctx.is_done() && cur_h < stop_h {
                            // Backpressure cap (`<= 600,000` buffered headers).
                            {
                                let mut q = q_ref.lock().unwrap_or_else(PoisonError::into_inner);
                                while q.buffered_headers >= S8_MAX_BUFFERED_HEADERS
                                    && !wctx.is_done()
                                {
                                    let (g, _) = cv_ref
                                        .wait_timeout(q, Duration::from_millis(40))
                                        .unwrap_or_else(PoisonError::into_inner);
                                    q = g;
                                }
                            }
                            if wctx.is_done() {
                                break;
                            }
                            // Only run parallel anchor prefetch when >= 2 peers
                            // are connected so we never starve Stream 0!
                            if self.connected_peer_count() < 2 {
                                if sleep_or_cancel(&wctx, Duration::from_millis(50)) {
                                    break;
                                }
                                continue;
                            }
                            let min_peer_h = i32::try_from(cur_h).unwrap_or(i32::MAX);
                            let Ok(Some((rp, hdr_guard))) =
                                self.acquire_header_peer(&wctx, min_peer_h, false, last_failed)
                            else {
                                if sleep_or_cancel(&wctx, Duration::from_millis(50)) {
                                    break;
                                }
                                continue;
                            };
                            if excluded_peers.contains(&rp.id()) {
                                drop(hdr_guard);
                                last_failed = Some(rp.id());
                                if sleep_or_cancel(&wctx, Duration::from_millis(30)) {
                                    break;
                                }
                                continue;
                            }

                            let t0 = Instant::now();
                            let locators = vec![cur_hash, genesis_hash];
                            // Always pass `Hash::ZERO` for `hash_stop` (and trim
                            // locally at `stop_h`): `purse-p2p`'s
                            // `validate_headers_msg` rejects `< 2,000` header
                            // replies below `peer.init_height` with `peer sent
                            // too few headers`. Also pass outer `ctx` (not
                            // `&wctx`) once on the wire so `s8_cancel` never
                            // clears `headers_state.pending` mid-reply.
                            let hres = rp.headers(ctx, locators, Hash::ZERO);
                            drop(hdr_guard);
                            if wctx.is_done() {
                                break;
                            }

                            let Ok(mut hdrs) = hres else {
                                last_failed = Some(rp.id());
                                continue;
                            };
                            self.record_peer_latency(rp.id(), t0.elapsed());
                            if hdrs.is_empty() {
                                break;
                            }

                            // Verify cryptographic link to `cur_hash` + ascending heights.
                            if hdrs[0].prev_block != cur_hash
                                || hdrs[0].height != cur_h.saturating_add(1)
                            {
                                // Peer does not have this anchor hint on its main
                                // chain (fell back to genesis). Exclude peer from
                                // this segment without disconnecting it.
                                excluded_peers.insert(rp.id());
                                last_failed = Some(rp.id());
                                continue;
                            }
                            if hdrs.last().is_some_and(|h| h.height > stop_h) {
                                hdrs.retain(|h| h.height <= stop_h);
                            }
                            if hdrs.is_empty() {
                                break;
                            }

                            // Internal chain linkage and strictly ascending
                            // heights were already verified by `rp.headers`
                            // (`validate_headers_msg`, 8-way BLAKE-256).
                            let Some(&last_hdr) = hdrs.last() else {
                                break;
                            };
                            cur_h = last_hdr.height;
                            cur_hash = last_hdr.block_hash();
                            last_failed = None;

                            let mut q = q_ref.lock().unwrap_or_else(PoisonError::into_inner);
                            q.buffered_headers = q.buffered_headers.saturating_add(hdrs.len());
                            q.segments[seg_idx].push_back((rp, hdrs));
                        }
                    });
            }

            let res = (|| -> Result<(), AnyError> {
                let mut likely_best_chain: Vec<BlockNode> = Vec::new();
                let mut last_sent_tip: Option<Hash> = None;
                let mut last_gen = inv_gen.load(Ordering::Acquire);
                let mut agreed_tip_peers: HashSet<u64> = HashSet::new();
                let mut last_failed_peer: Option<u64> = None;

                loop {
                    if let Some(err) = ctx.err() {
                        return Err(err);
                    }
                    let cur_gen = inv_gen.load(Ordering::Acquire);
                    if cur_gen != last_gen {
                        last_gen = cur_gen;
                        likely_best_chain.clear();
                        last_sent_tip = None;
                        agreed_tip_peers.clear();
                        s8_queue
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clear_all();
                        s8_cv.notify_all();
                    }

                    let (cur_tip_hash, tip_height) = if let Some(last) = likely_best_chain.last() {
                        (
                            last.hash,
                            i32::try_from(last.header.height).unwrap_or(i32::MAX),
                        )
                    } else {
                        self.wallet.main_chain_tip()
                    };

                    // ADR-0014 S8: if a prefetched segment batch links directly
                    // to our genesis-validated tip (`cur_tip_hash`), drain and
                    // validate it immediately without a network round-trip!
                    if let Ok(cur_tip_u32) = u32::try_from(tip_height) {
                        let prefetched = {
                            let mut q = s8_queue.lock().unwrap_or_else(PoisonError::into_inner);
                            let popped = q.try_pop_linked(cur_tip_u32, cur_tip_hash);
                            if popped.is_some() {
                                s8_cv.notify_all();
                            }
                            popped
                        };
                        if let Some((src_rp, hdrs)) = prefetched {
                            match self.process_fetched_headers(
                                ctx,
                                &src_rp,
                                hdrs,
                                inv_gen,
                                last_gen,
                                &mut likely_best_chain,
                                last_sent_tip,
                            )? {
                                Some(mut batch) => {
                                    agreed_tip_peers.clear();
                                    agreed_tip_peers.insert(src_rp.id());
                                    if inv_gen.load(Ordering::Acquire) != last_gen {
                                        last_gen = inv_gen.load(Ordering::Acquire);
                                        likely_best_chain.clear();
                                        last_sent_tip = None;
                                        continue;
                                    }
                                    let new_tip = batch.best_chain.last().map(|n| n.hash);
                                    if !batch.already_delta {
                                        let _ = split_new_batch(
                                            &mut likely_best_chain,
                                            &mut batch,
                                            last_sent_tip,
                                        );
                                    }
                                    if !batch.best_chain.is_empty() {
                                        if !send_with_invalidation(
                                            ctx, inv_gen, last_gen, &out_tx, batch,
                                        )? {
                                            last_gen = inv_gen.load(Ordering::Acquire);
                                            likely_best_chain.clear();
                                            last_sent_tip = None;
                                        } else {
                                            last_sent_tip = new_tip;
                                        }
                                    }
                                }
                                None => {
                                    // `src_rp` failed validation or generation changed:
                                    // purge any remaining prefetched batches from `src_rp`.
                                    s8_queue
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .purge_peer(src_rp.id());
                                    s8_cv.notify_all();
                                }
                            }
                            continue;
                        }
                    }

                    let rp_lease_opt =
                        self.acquire_header_peer(ctx, tip_height, false, last_failed_peer)?;

                    let Some((rp, hdr_guard)) = rp_lease_opt else {
                        let wallet_tip_h = self.wallet.main_chain_tip().1;
                        if wallet_tip_h < tip_height {
                            if sleep_or_cancel(ctx, Duration::from_millis(15)) {
                                return Err(ctx.err().unwrap_or_else(|| CANCELED.clone()));
                            }
                            continue;
                        }

                        if self.cfg.require_tip_agreement {
                            let peers = self.snapshot_peers();
                            if peers.len() >= 2 && agreed_tip_peers.len() < 2 {
                                let mut extra_peer: Option<Arc<RemotePeer>> = None;
                                for p in &peers {
                                    if !agreed_tip_peers.contains(&p.id()) {
                                        extra_peer = Some(Arc::clone(p));
                                        break;
                                    }
                                }
                                if let Some(check_peer) = extra_peer {
                                    let Some(check_guard) =
                                        self.try_acquire_specific_header_peer(check_peer.id())
                                    else {
                                        if sleep_or_cancel(ctx, Duration::from_millis(15)) {
                                            return Err(ctx
                                                .err()
                                                .unwrap_or_else(|| CANCELED.clone()));
                                        }
                                        continue;
                                    };
                                    let (locators, _) =
                                        self.wallet.block_locators(&likely_best_chain)?;
                                    let hres = check_peer.headers(ctx, locators, Hash::ZERO);
                                    drop(check_guard);
                                    match hres {
                                        Ok(hdrs) if hdrs.is_empty() => {
                                            agreed_tip_peers.insert(check_peer.id());
                                            continue;
                                        }
                                        Ok(hdrs) => {
                                            if let Some(mut batch) = self.process_fetched_headers(
                                                ctx,
                                                &check_peer,
                                                hdrs,
                                                inv_gen,
                                                last_gen,
                                                &mut likely_best_chain,
                                                last_sent_tip,
                                            )? {
                                                agreed_tip_peers.clear();
                                                agreed_tip_peers.insert(check_peer.id());
                                                let new_tip =
                                                    batch.best_chain.last().map(|n| n.hash);
                                                if !batch.already_delta {
                                                    let _ = split_new_batch(
                                                        &mut likely_best_chain,
                                                        &mut batch,
                                                        last_sent_tip,
                                                    );
                                                }
                                                if !batch.best_chain.is_empty() {
                                                    if !send_with_invalidation(
                                                        ctx, inv_gen, last_gen, &out_tx, batch,
                                                    )? {
                                                        last_gen = inv_gen.load(Ordering::Acquire);
                                                        likely_best_chain.clear();
                                                        last_sent_tip = None;
                                                        continue;
                                                    }
                                                    last_sent_tip = new_tip;
                                                }
                                            }
                                            continue;
                                        }
                                        Err(err) => {
                                            if let Some(cerr) = ctx.err() {
                                                return Err(cerr);
                                            }
                                            // Do not count a failed/stalled peer as agreeing
                                            // on the tip; disconnect it so another peer can
                                            // confirm the tip or fall back if only 1 remains.
                                            check_peer.disconnect(Some(AnyError::new(format!(
                                                "tip agreement check failed: {err}"
                                            ))));
                                            continue;
                                        }
                                    }
                                }
                            }
                        }

                        let _ = out_tx.send(HeaderBatchMsg::done(last_gen));
                        return Ok(());
                    };

                    if let Some(l) = &self.log {
                        l.trace(&format!(
                            "Attempting next batch of headers from {}",
                            rp.remote_addr()
                        ));
                    }
                    let (locators, locator_height) =
                        self.wallet.block_locators(&likely_best_chain)?;

                    let t0 = Instant::now();
                    let headers_res = rp.headers(ctx, locators, Hash::ZERO);
                    drop(hdr_guard);

                    let headers = match headers_res {
                        Ok(h) => {
                            self.record_peer_latency(rp.id(), t0.elapsed());
                            last_failed_peer = None;
                            h
                        }
                        Err(err) => {
                            if let Some(cerr) = ctx.err() {
                                return Err(cerr);
                            }
                            last_failed_peer = Some(rp.id());
                            if let Some(l) = &self.log {
                                l.debug(&format!(
                                    "Unable to fetch headers from {}: {err}",
                                    rp.remote_addr()
                                ));
                            }
                            continue;
                        }
                    };

                    if headers.is_empty() {
                        if rp.last_height() < rp.initial_height()
                            && locator_height < rp.initial_height()
                        {
                            let err: AnyError = Error::from_parts(
                                Op::from("spv.getHeaders"),
                                Kind::Protocol,
                                Some(AnyError::new(
                                    "peer did not provide headers through advertised height",
                                )),
                            )
                            .into();
                            rp.disconnect(Some(err));
                        } else {
                            agreed_tip_peers.insert(rp.id());
                            if let Some(l) = &self.log {
                                l.trace(&format!(
                                    "Skipping to next batch due to len(headers) == 0 from {}",
                                    rp.remote_addr()
                                ));
                            }
                        }
                        continue;
                    }

                    let Some(mut batch) = self.process_fetched_headers(
                        ctx,
                        &rp,
                        headers,
                        inv_gen,
                        last_gen,
                        &mut likely_best_chain,
                        last_sent_tip,
                    )?
                    else {
                        continue;
                    };

                    agreed_tip_peers.clear();
                    agreed_tip_peers.insert(rp.id());

                    if inv_gen.load(Ordering::Acquire) != last_gen {
                        last_gen = inv_gen.load(Ordering::Acquire);
                        likely_best_chain.clear();
                        last_sent_tip = None;
                        continue;
                    }

                    let new_tip = batch.best_chain.last().map(|n| n.hash);
                    if !batch.already_delta {
                        let _ = split_new_batch(&mut likely_best_chain, &mut batch, last_sent_tip);
                    }
                    if batch.best_chain.is_empty() {
                        continue;
                    }
                    if !send_with_invalidation(ctx, inv_gen, last_gen, &out_tx, batch)? {
                        last_gen = inv_gen.load(Ordering::Acquire);
                        likely_best_chain.clear();
                        last_sent_tip = None;
                    } else {
                        last_sent_tip = new_tip;
                    }
                }
            })();

            s8_cancel.cancel();
            s8_cv.notify_all();
            res
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal Stage 1 pipeline helper"
    )]
    fn process_fetched_headers(
        &self,
        ctx: &Ctx,
        rp: &Arc<RemotePeer>,
        headers: Vec<BlockHeader>,
        inv_gen: &AtomicU64,
        batch_gen: u64,
        likely_best_chain: &mut Vec<BlockNode>,
        last_sent_tip: Option<Hash>,
    ) -> Result<Option<HeaderBatchMsg>, AnyError> {
        let net = self.wallet.chain_params().net;
        let mut nodes = Vec::with_capacity(headers.len());
        let mut any_bad_checkpoint = false;
        for i in 0..headers.len() {
            let hdr = headers[i];
            // Spec 14 §4.15.3 step 7: take hash from next header's prev_block
            // (already verified by p2p), only hash the last header.
            let hash = if let Some(next) = headers.get(i.saturating_add(1)) {
                next.prev_block
            } else {
                hdr.block_hash()
            };
            let mut node = BlockNode::from_verified_hash(hdr, hash, None, None);
            let h_i32 = i32::try_from(hdr.height).unwrap_or(i32::MAX);
            if bad_checkpoint(net, &hash, h_i32) {
                node.bad_checkpoint();
                any_bad_checkpoint = true;
            }
            nodes.push(node);
        }

        // Trim any already-committed prefix of `likely_best_chain` so its first
        // element stays rooted at the current main-chain tip without O(K^2)
        // full-chain cloning when Stage 3 coalesces multiple batches.
        let (wallet_tip_hash, wallet_tip_h) = self.wallet.main_chain_tip();
        if let Some(first) = likely_best_chain.first() {
            let first_h = i32::try_from(first.header.height).unwrap_or(0);
            let tip_off = wallet_tip_h.saturating_sub(first_h);
            if tip_off >= 0 {
                let idx = usize::try_from(tip_off).unwrap_or(0);
                if idx < likely_best_chain.len() && likely_best_chain[idx].hash == wallet_tip_hash {
                    likely_best_chain.drain(..idx.saturating_add(1));
                } else {
                    likely_best_chain.clear();
                }
            }
        }

        // Fast path: when `nodes` linearly extends `likely_best_chain` (whose
        // root connects directly to `wallet_tip_hash`), validate directly over
        // `likely_best_chain` without cloning the entire prefix in
        // `SidechainForest::full_side_chain`.
        let extends_likely = batch_gen == 0
            && !nodes.is_empty()
            && likely_best_chain
                .first()
                .is_some_and(|f| f.header.prev_block == wallet_tip_hash)
            && likely_best_chain.last().is_some_and(|l| {
                nodes[0].header.prev_block == l.hash
                    && Some(nodes[0].header.height) == l.header.height.checked_add(1)
            });

        let val_res = if extends_likely {
            let start_idx = likely_best_chain.len();
            likely_best_chain.extend(nodes.iter().cloned());
            let r = self
                .wallet
                .validate_header_chain_difficulties(likely_best_chain, start_idx);
            if r.is_err() {
                likely_best_chain.truncate(start_idx);
            }
            r
        } else {
            // ADR-0014 S1/S3: construct full sidechain under sidechain lock,
            // then run difficulty validation OUTSIDE the lock starting from
            // `start_idx` so already-validated pending batches are not
            // re-validated.
            let (full, start_idx) = {
                let sc = self
                    .sidechains
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let full = sc.full_side_chain(&nodes)?;
                let start_idx = full.len().saturating_sub(nodes.len());
                (full, start_idx)
            };
            self.wallet
                .validate_header_chain_difficulties(&full, start_idx)
        };

        if let Err(vf) = val_res {
            if !ctx.is_done() {
                if let Some(l) = &self.log {
                    l.warn(&format!(
                        "Disconnecting from {} due to header validation error: {}",
                        rp.remote_addr(),
                        vf.err
                    ));
                }
                rp.disconnect(Some(vf.err));
            }
            return Ok(None);
        }

        if inv_gen.load(Ordering::Acquire) != batch_gen {
            if extends_likely {
                likely_best_chain.truncate(likely_best_chain.len().saturating_sub(nodes.len()));
            }
            return Ok(None);
        }

        // Fast-path: during steady initial sync (generation 0), headers strictly
        // above the current main-chain tip cannot already be in the main chain,
        // avoiding 2,000 random-hash `BlockByHash` B-tree lookups per batch.
        let skip_main_chain_probe = batch_gen == 0
            && nodes.first().is_some_and(|first| {
                i64::from(first.header.height) > i64::from(self.wallet.main_chain_tip().1)
            });
        let in_main_flags = if skip_main_chain_probe {
            vec![false; nodes.len()]
        } else {
            // Batch all `block_in_main_chain` checks into ONE `redb` read
            // transaction OUTSIDE `self.sidechains.lock()`.
            let node_hashes: Vec<Hash> = nodes.iter().map(|n| n.hash).collect();
            self.wallet.blocks_in_main_chain(&node_hashes)?
        };

        if inv_gen.load(Ordering::Acquire) != batch_gen {
            if extends_likely {
                likely_best_chain.truncate(likely_best_chain.len().saturating_sub(nodes.len()));
            }
            return Ok(None);
        }

        let first_prev = nodes.first().map(|n| n.header.prev_block);
        let last_hash = nodes.last().map(|n| n.hash);
        let nodes_len = nodes.len();

        let (added, best_chain, already_delta) = {
            let mut sc = self
                .sidechains
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut added = 0usize;
            for (node, in_main) in nodes.into_iter().zip(in_main_flags) {
                if !in_main && sc.add_block_node(node) {
                    added = added.saturating_add(1);
                }
            }
            // Fast-path: if `nodes` cleanly extended the single valid linear
            // tree already extending `last_sent_tip` with positive PoW work,
            // we already know the new delta is the exact suffix of the best
            // chain — skip `evaluate_best_chain`'s O(K) `materialize_chain`.
            let can_skip_eval = extends_likely
                && !any_bad_checkpoint
                && added == nodes_len
                && last_sent_tip.is_some()
                && first_prev == last_sent_tip
                && sc.trees().len() == 1
                && !sc.trees()[0].root().is_invalid()
                && sc.trees()[0].tips().len() == 1
                && last_hash.is_some_and(|lh| sc.trees()[0].tips().contains(&lh));
            if can_skip_eval {
                let delta_start = likely_best_chain.len().saturating_sub(nodes_len);
                let delta = likely_best_chain[delta_start..].to_vec();
                (added, delta, true)
            } else {
                let best = match self.wallet.evaluate_best_chain(&mut sc) {
                    Ok(b) => b,
                    Err(err) => {
                        drop(sc);
                        rp.disconnect(Some(err));
                        return Ok(None);
                    }
                };
                (added, best, false)
            }
        };

        if best_chain.is_empty() {
            return Ok(None);
        }

        if let Some(l) = &self.log
            && l.is_enabled(LogLevel::Debug)
        {
            let last_h = best_chain.last().map_or(0, |n| n.header.height);
            l.debug(&format!(
                "Fetched {added} new header(s) ending at height {last_h} from {}",
                rp.remote_addr()
            ));
        }

        Ok(Some(HeaderBatchMsg {
            done: false,
            already_delta,
            generation: batch_gen,
            best_chain,
            rp: Some(Arc::clone(rp)),
        }))
    }

    /// Stage 2: ADR-0014 `S6` sliding-window cfilter fetcher (`K = 40` in-flight
    /// `getcfsv2` chunks across ALL batches with no per-batch barrier, `<= 6`
    /// per peer, excluding `active_header_peer`) + `S15` / ADR-0019 `FB1/FB11-13`
    /// below-birthday filter skipping!
    fn stage2_fetch_cfilters(
        self: &Arc<Self>,
        ctx: &Ctx,
        inv_gen: &Arc<AtomicU64>,
        in_rx: Receiver<HeaderBatchMsg>,
        out_tx: Sender<HeaderBatchMsg>,
    ) -> Result<(), AnyError> {
        // Shared work queue of `<= 100`-block chunks across all in-flight batches.
        struct ChunkJob {
            batch_gen: u64,
            nodes: Vec<(usize, Hash, BlockHeader)>,
            last_height: i32,
            slots: Arc<Mutex<Vec<Option<FilterV2>>>>,
            remaining: Arc<AtomicU32>,
            ready_tx: Sender<Result<(), AnyError>>,
        }

        struct PendingBatch {
            batch: HeaderBatchMsg,
            slots: Arc<Mutex<Vec<Option<FilterV2>>>>,
            ready_rx: Receiver<Result<(), AnyError>>,
            expected_chunks: usize,
            needed_count: usize,
        }

        let window_k = self.cfg.cfilter_window_k.clamp(1, 64);
        let (job_tx, job_rx) = bounded::<ChunkJob>(window_k.saturating_mul(2));
        let (pending_tx, pending_rx) =
            bounded::<PendingBatch>(self.cfg.header_pipeline_depth.max(8));

        // Spawn sliding-window cfilter workers (`K` concurrent chunk fetches).
        // Limit actual OS threads to `min(window_k, 40)` — each blocks on TCP I/O.
        let mut worker_handles = Vec::with_capacity(window_k);
        for w_idx in 0..window_k {
            let s = Arc::clone(self);
            let c = ctx.clone();
            let jrx = job_rx.clone();
            let gen_ref = Arc::clone(inv_gen);
            if let Ok(h) = thread::Builder::new()
                .name(format!("spv-cf-w{w_idx}"))
                .spawn(move || {
                    while let Ok(job) = jrx.recv() {
                        if c.is_done() || gen_ref.load(Ordering::Acquire) != job.batch_gen {
                            let _ = job.ready_tx.send(Ok(()));
                            continue;
                        }
                        let is_tail = job.remaining.load(Ordering::Acquire) <= 2;
                        let res = s.execute_cfilter_chunk(
                            &c,
                            &gen_ref,
                            job.batch_gen,
                            &job.nodes,
                            job.last_height,
                            &job.slots,
                            is_tail,
                        );
                        if res.is_err() {
                            let _ = job.ready_tx.send(res);
                        } else if job.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                            let _ = job.ready_tx.send(Ok(()));
                        }
                    }
                })
            {
                worker_handles.push(h);
            }
        }
        drop(job_rx);

        // Assembler thread: waits for each batch in strict FIFO order and
        // forwards it to Stage 3 as soon as its chunks finish (while later
        // batches' chunks are ALREADY executing in the sliding window!).
        let assembler_s = Arc::clone(self);
        let assembler_c = ctx.clone();
        let assembler_gen = Arc::clone(inv_gen);
        let assembler = thread::Builder::new()
            .name("spv-cf-asm".to_string())
            .spawn(move || -> Result<(), AnyError> {
                while let Ok(mut pending) = pending_rx.recv() {
                    if assembler_c.is_done() {
                        return Err(assembler_c.err().unwrap_or_else(|| CANCELED.clone()));
                    }
                    if pending.batch.done {
                        if assembler_gen.load(Ordering::Acquire) != pending.batch.generation {
                            return Err(AnyError::new(ERR_CFILTER_WATCHDOG_TRIGGERED));
                        }
                        let _ = out_tx.send(pending.batch);
                        return Ok(());
                    }
                    if pending.expected_chunks > 0 {
                        match pending.ready_rx.recv() {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                if err.to_string().contains(ERR_CFILTER_WATCHDOG_TRIGGERED) {
                                    if let Some(l) = &assembler_s.log {
                                        let peer_str = pending
                                            .batch
                                            .rp
                                            .as_ref()
                                            .map_or("unknown", |p| p.remote_addr());
                                        l.debug(&format!(
                                            "Unable to fetch missing cfilters from {peer_str}: {err}"
                                        ));
                                    }
                                    assembler_gen.fetch_add(1, Ordering::AcqRel);
                                    continue;
                                }
                                return Err(err);
                            }
                            Err(_) => {
                                return Err(assembler_c.err().unwrap_or_else(|| CANCELED.clone()));
                            }
                        }
                    }

                    if assembler_gen.load(Ordering::Acquire) != pending.batch.generation {
                        continue;
                    }

                    // Populate verified filters onto `pending.batch.best_chain`
                    // and mirror onto sidechain forest nodes.
                    let mut filled = pending
                        .slots
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    for (i, slot) in filled.iter_mut().enumerate() {
                        if let Some(f) = slot.take()
                            && let Some(node) = pending.batch.best_chain.get_mut(i)
                        {
                            node.filter_v2 = Some(f);
                        }
                    }
                    drop(filled);

                    if pending.needed_count > 0
                        && let Some(l) = &assembler_s.log
                    {
                        let end_h = pending
                            .batch
                            .best_chain
                            .last()
                            .map_or(0, |n| n.header.height);
                        l.debug(&format!(
                            "Fetched {} new cfilters(s) ending at height {end_h}",
                            pending.needed_count
                        ));
                    }

                    if out_tx.send(pending.batch).is_err() {
                        break;
                    }
                }
                Ok(())
            })
            .map_err(|e| AnyError::new(format!("spawn cf assembler: {e}")))?;

        // Dispatcher loop: reads HeaderBatches from Stage 1, applies ADR-0019
        // FB1 / S15 birthday filter mask, and feeds `<= 100`-block chunks into
        // the K=40 sliding window immediately without waiting for previous batches!
        let mut resolved_birth_height: Option<u32> = None;
        let mut last_gen = inv_gen.load(Ordering::Acquire);
        let mut dispatch_err: Option<AnyError> = None;

        while let Ok(batch) = in_rx.recv() {
            if ctx.is_done() {
                dispatch_err = Some(ctx.err().unwrap_or_else(|| CANCELED.clone()));
                break;
            }
            if batch.done {
                let _ = pending_tx.send(PendingBatch {
                    batch,
                    slots: Arc::new(Mutex::new(Vec::new())),
                    ready_rx: bounded(1).1,
                    expected_chunks: 0,
                    needed_count: 0,
                });
                break;
            }
            let cur_gen = inv_gen.load(Ordering::Acquire);
            if cur_gen != last_gen {
                last_gen = cur_gen;
                resolved_birth_height = None;
            }
            if cur_gen != batch.generation {
                continue;
            }

            let birth = match self.wallet.birth_state() {
                Ok(b) => b,
                Err(err) => {
                    dispatch_err = Some(err);
                    break;
                }
            };
            let hdrs: Vec<BlockHeader> = batch.best_chain.iter().map(|n| n.header).collect();
            let (need_mask, updated_rbh) =
                compute_cfilter_need_mask(birth.as_ref(), resolved_birth_height, &hdrs);
            resolved_birth_height = updated_rbh;

            // Collect contiguous runs of nodes needing a cfilter (missing filter
            // and `need_mask[i] == true`).
            let mut runs: Vec<Vec<(usize, Hash, BlockHeader)>> = Vec::new();
            let mut cur_run: Vec<(usize, Hash, BlockHeader)> = Vec::new();
            let mut needed_count = 0usize;

            for (i, node) in batch.best_chain.iter().enumerate() {
                let needs = need_mask.get(i).copied().unwrap_or(true) && node.filter_v2.is_none();
                if needs {
                    needed_count = needed_count.saturating_add(1);
                    cur_run.push((i, node.hash, node.header));
                    if cur_run.len() >= MAX_CFILTERS_V2_PER_BATCH as usize {
                        runs.push(std::mem::take(&mut cur_run));
                    }
                } else if !cur_run.is_empty() {
                    runs.push(std::mem::take(&mut cur_run));
                }
            }
            if !cur_run.is_empty() {
                runs.push(cur_run);
            }

            let slots = Arc::new(Mutex::new(vec![None; batch.best_chain.len()]));
            let expected_chunks = runs.len();
            let (ready_tx, ready_rx) = bounded::<Result<(), AnyError>>(expected_chunks.max(1));
            let remaining = Arc::new(AtomicU32::new(
                u32::try_from(expected_chunks).unwrap_or(u32::MAX),
            ));
            let batch_gen = batch.generation;

            if pending_tx
                .send(PendingBatch {
                    batch,
                    slots: Arc::clone(&slots),
                    ready_rx,
                    expected_chunks,
                    needed_count,
                })
                .is_err()
            {
                break;
            }

            for chunk in runs {
                let last_height = chunk
                    .last()
                    .and_then(|(_, _, h)| i32::try_from(h.height).ok())
                    .unwrap_or(0);
                let job = ChunkJob {
                    batch_gen,
                    nodes: chunk,
                    last_height,
                    slots: Arc::clone(&slots),
                    remaining: Arc::clone(&remaining),
                    ready_tx: ready_tx.clone(),
                };
                if job_tx.send(job).is_err() {
                    break;
                }
            }
        }

        drop(job_tx);
        drop(pending_tx);

        for h in worker_handles {
            let _ = h.join();
        }
        let asm_res = assembler
            .join()
            .unwrap_or_else(|_| Err(AnyError::new("cfilter assembler panicked")));

        if let Some(err) = dispatch_err {
            return Err(err);
        }
        asm_res
    }

    #[allow(clippy::too_many_arguments, reason = "internal Stage 2 worker")]
    fn execute_cfilter_chunk(
        &self,
        ctx: &Ctx,
        inv_gen: &AtomicU64,
        batch_gen: u64,
        nodes: &[(usize, Hash, BlockHeader)],
        last_height: i32,
        slots: &Mutex<Vec<Option<FilterV2>>>,
        is_tail_chunk: bool,
    ) -> Result<(), AnyError> {
        if nodes.is_empty() {
            return Ok(());
        }
        let watchdog_deadline = Instant::now()
            .checked_add(self.cfg.cfilter_watchdog)
            .unwrap_or_else(Instant::now);
        let net = self.wallet.chain_params().net;
        let hashes: Vec<Hash> = nodes.iter().map(|(_, h, _)| *h).collect();
        let mut last_failed_peer: Option<u64> = None;

        while !ctx.is_done() {
            if inv_gen.load(Ordering::Acquire) != batch_gen {
                return Ok(());
            }

            let Some(lease) =
                self.acquire_cfilter_peer(ctx, last_height, last_failed_peer, watchdog_deadline)?
            else {
                return self.trigger_cfilter_watchdog(nodes);
            };

            let remaining = watchdog_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return self.trigger_cfilter_watchdog(nodes);
            }

            let peer_stall = lease.rp.stall_timeout();
            let primary_id = lease.rp.id();
            let primary_addr = lease.rp.remote_addr().to_string();
            let (req_ctx, watchdog_guard) = if remaining < peer_stall {
                let (child_ctx, child_cancel) = ctx.with_cancel();
                let (done_tx, done_rx) = bounded::<()>(1);
                let timer_handle = thread::Builder::new()
                    .name("spv-cf-wd".to_string())
                    .spawn(move || {
                        select! {
                            recv(done_rx) -> _ => {}
                            recv(after(remaining)) -> _ => {
                                child_cancel.cancel();
                            }
                        }
                    })
                    .ok();
                (child_ctx, Some((done_tx, timer_handle)))
            } else {
                (ctx.clone(), None)
            };

            let can_hedge = is_tail_chunk && watchdog_guard.is_none();
            let fetch_res = self.fetch_p2p_cfilters_hedged(
                ctx,
                &req_ctx,
                lease,
                &hashes,
                true,
                last_height,
                can_hedge,
                "spv.cfiltersV2FromNodes",
            );

            let watchdog_canceled = watchdog_guard.is_some() && req_ctx.is_done() && !ctx.is_done();
            if let Some((done_tx, timer_handle)) = watchdog_guard {
                drop(done_tx);
                if let Some(h) = timer_handle {
                    let _ = h.join();
                }
            }

            let (rp, fps, elapsed) = match fetch_res {
                Ok(triple) => triple,
                Err(err) => {
                    if let Some(cerr) = ctx.err() {
                        return Err(cerr);
                    }
                    if watchdog_canceled || Instant::now() >= watchdog_deadline {
                        return self.trigger_cfilter_watchdog(nodes);
                    }
                    last_failed_peer = Some(primary_id);
                    if let Some(l) = &self.log {
                        l.trace(&format!(
                            "Unable to fetch cfilter batch for from {primary_addr}: {err}"
                        ));
                    }
                    continue;
                }
            };

            // Verify every filter's header commitment proof (Spec 14 §4.15.4 step 6)
            // using 8-way multi-buffer BLAKE-256 hashing over the chunk.
            let commit_items: Vec<(&BlockHeader, &FilterV2, u32, &[Hash])> = nodes
                .iter()
                .zip(fps.iter())
                .map(|((_, _, hdr), fp)| {
                    (hdr, &fp.filter, fp.proof_index, fp.proof_hashes.as_slice())
                })
                .collect();
            if let Err((bad_idx, err)) = cfilter_v2_header_commitments_batch(net, &commit_items) {
                let (_, hash, hdr) = &nodes[bad_idx];
                let msg = format!(
                    "CFilter for block {hash} (height {}) received from {} failed validation: {err}",
                    hdr.height,
                    rp.remote_addr()
                );
                if let Some(l) = &self.log {
                    l.warn(&msg);
                }
                rp.disconnect(Some(
                    Error::from_parts(
                        Op::from("spv.cfiltersV2FromNodes"),
                        Kind::Protocol,
                        Some(AnyError::new(msg)),
                    )
                    .into(),
                ));
                last_failed_peer = Some(rp.id());
                continue;
            }

            {
                let mut sg = slots.lock().unwrap_or_else(PoisonError::into_inner);
                for ((slot_idx, _, _), fp) in nodes.iter().zip(fps) {
                    if let Some(s) = sg.get_mut(*slot_idx) {
                        *s = Some(fp.filter);
                    }
                }
            }

            if let Some(l) = &self.log {
                l.trace(&format!(
                    "Fetched {} new cfilters(s) ending at height {last_height} from {} (request took {}ms)",
                    nodes.len(),
                    rp.remote_addr(),
                    elapsed.as_millis()
                ));
            }
            return Ok(());
        }

        Err(ctx.err().unwrap_or_else(|| CANCELED.clone()))
    }

    fn trigger_cfilter_watchdog(
        &self,
        nodes: &[(usize, Hash, BlockHeader)],
    ) -> Result<(), AnyError> {
        if let Some((_, last_hash, last_hdr)) = nodes.last()
            && let Some(l) = &self.log
        {
            l.warn(&format!(
                "Batch of CFilters ending on block {last_hash} at height {} not received within {:?}. Clearing sidechain forest to retry with different headers",
                last_hdr.height, self.cfg.cfilter_watchdog
            ));
        }
        self.sidechains
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .prune_all();
        Err(AnyError::new(ERR_CFILTER_WATCHDOG_TRIGGERED))
    }

    /// Stage 3: attaches validated header+cfilter batches using ADR-0014 `S3`
    /// relaxed durability (`Store::initial_sync` -> `Wallet::chain_switch_initial_sync`),
    /// coalescing consecutive pure-extension batches into larger `redb` write
    /// transactions to cut CoW B-tree write amplification and flushing durably
    /// when initial sync completes.
    fn stage3_chain_switch(
        &self,
        ctx: &Ctx,
        inv_gen: &AtomicU64,
        in_rx: Receiver<HeaderBatchMsg>,
        sync_start: Instant,
    ) -> Result<(), AnyError> {
        // Coalesce already-queued pure-extension batches up to 24,000 blocks per
        // `redb` write transaction (zero idle wait via `try_recv()` draining)
        // while enforcing ADR-0003's 98,000-block non-durable crash bound by
        // block count so durable flushes stay minimal (~10-11 over mainnet).
        const STAGE3_COALESCE_MAX_BLOCKS: usize = 24_000;
        const STAGE3_COALESCE_MIN_BATCH: usize = 100;
        const ADR0003_MAX_NON_DURABLE_BLOCKS: usize = 98_000;

        let mut sync_session = self.wallet.store().initial_sync();
        let mut blocks_since_durable: usize = 0;

        let mut pending_chain: Vec<BlockNode> = Vec::new();
        let mut pending_gen: u64 = 0;
        let mut pending_rp: Option<Arc<RemotePeer>> = None;

        let trim_against_tip = |mut chain: Vec<BlockNode>, tip_hash: Hash, tip_height: i32| {
            if let Some(first) = chain.first() {
                let first_h = i32::try_from(first.header.height).unwrap_or(0);
                let tip_idx_i32 = tip_height.saturating_sub(first_h);
                if tip_idx_i32 >= 0 {
                    let tip_idx = usize::try_from(tip_idx_i32).unwrap_or(0);
                    if tip_idx < chain.len() && chain[tip_idx].hash == tip_hash {
                        if let Some(l) = &self.log
                            && l.is_enabled(LogLevel::Trace)
                        {
                            l.trace(&format!(
                                "Updating bestChain to tipIndex {tip_idx} from {first_h} to {}",
                                chain.last().map_or(0, |n| n.header.height)
                            ));
                        }
                        chain = chain.split_off(tip_idx.saturating_add(1));
                    }
                }
            }
            chain
        };

        let is_coalesce_eligible = |chain: &[BlockNode]| -> bool {
            chain.iter().all(|n| {
                n.relevant_txs.is_none() && (n.header.vote_bits & 1) != 0 && n.header.height != 0
            })
        };

        let flush_pending = |sync_session: &mut purse_store::InitialSync<'_>,
                             blocks_since_durable: &mut usize,
                             pending_chain: &mut Vec<BlockNode>,
                             pending_rp: &mut Option<Arc<RemotePeer>>| {
            let chain = std::mem::take(pending_chain);
            let rp_opt = pending_rp.take();
            if chain.is_empty() {
                return;
            }
            let force_durable =
                blocks_since_durable.saturating_add(chain.len()) > ADR0003_MAX_NON_DURABLE_BLOCKS;
            let switch_res = if force_durable {
                let mut durable_sync = self
                    .wallet
                    .store()
                    .initial_sync()
                    .with_interval(1)
                    .unwrap_or_else(|_| self.wallet.store().initial_sync());
                let res = self.wallet.chain_switch_initial_sync_locked(
                    ctx,
                    &mut durable_sync,
                    &self.sidechains,
                    &chain,
                );
                let _ = durable_sync.finish();
                res
            } else {
                self.wallet.chain_switch_initial_sync_locked(
                    ctx,
                    sync_session,
                    &self.sidechains,
                    &chain,
                )
            };

            let prev = match switch_res {
                Ok(p) => {
                    if sync_session.pending() == 0 {
                        *blocks_since_durable = 0;
                    } else {
                        *blocks_since_durable = blocks_since_durable.saturating_add(chain.len());
                    }
                    p
                }
                Err(err) => {
                    if sync_session.pending() == 0 {
                        *blocks_since_durable = 0;
                    }
                    if let Some(rp) = &rp_opt {
                        rp.disconnect(Some(AnyError::new(err.to_string())));
                    }
                    self.sidechains
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .prune_all();
                    inv_gen.fetch_add(1, Ordering::AcqRel);
                    return;
                }
            };

            let Some(new_tip) = chain.last() else {
                return;
            };
            let new_tip_h = i32::try_from(new_tip.header.height).unwrap_or(0);
            let new_tip_time = i64::from(new_tip.header.timestamp);

            if !prev.is_empty() {
                if let Some(l) = &self.log
                    && let Some(prev_tip) = prev.last()
                {
                    l.info(&format!(
                        "Reorganize from {} to {} (total {} block(s) reorged)",
                        prev_tip.hash,
                        new_tip.hash,
                        prev.len()
                    ));
                }
                let mut sc = self
                    .sidechains
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for n in prev {
                    sc.add_block_node(n);
                }
            }

            if let Some(l) = &self.log {
                if chain.len() == 1 {
                    l.info(&format!(
                        "Connected block {}, height {}",
                        new_tip.hash, new_tip.header.height
                    ));
                } else {
                    l.info(&format!(
                        "Connected {} blocks, new tip {}, height {}, date {}",
                        chain.len(),
                        new_tip.hash,
                        new_tip.header.height,
                        new_tip.header.timestamp
                    ));
                }
            }

            if let Some(n) = self.notifications_snapshot()
                && let Some(f) = n.fetch_headers_progress
            {
                f(new_tip_h, new_tip_time);
            }

            self.set_required_height(new_tip_h);
            self.disconnect_stragglers(new_tip_h, true);
        };

        loop {
            let batch = if pending_chain.is_empty() {
                match in_rx.recv() {
                    Ok(b) => b,
                    Err(_) => break,
                }
            } else {
                match in_rx.try_recv() {
                    Ok(b) => b,
                    Err(TryRecvError::Empty) => {
                        if inv_gen.load(Ordering::Acquire) == pending_gen {
                            flush_pending(
                                &mut sync_session,
                                &mut blocks_since_durable,
                                &mut pending_chain,
                                &mut pending_rp,
                            );
                        } else {
                            pending_chain.clear();
                            pending_rp = None;
                        }
                        continue;
                    }
                    Err(TryRecvError::Disconnected) => {
                        if inv_gen.load(Ordering::Acquire) == pending_gen {
                            flush_pending(
                                &mut sync_session,
                                &mut blocks_since_durable,
                                &mut pending_chain,
                                &mut pending_rp,
                            );
                        } else {
                            pending_chain.clear();
                            pending_rp = None;
                        }
                        break;
                    }
                }
            };

            if let Some(err) = ctx.err() {
                return Err(err);
            }
            if batch.done {
                if inv_gen.load(Ordering::Acquire) == pending_gen {
                    flush_pending(
                        &mut sync_session,
                        &mut blocks_since_durable,
                        &mut pending_chain,
                        &mut pending_rp,
                    );
                } else {
                    pending_chain.clear();
                }
                sync_session
                    .finish()
                    .map_err(|e| AnyError::new(format!("initial sync durable flush: {e}")))?;
                if inv_gen.load(Ordering::Acquire) != batch.generation {
                    return Err(AnyError::new(ERR_CFILTER_WATCHDOG_TRIGGERED));
                }
                if let Some(l) = &self.log {
                    let secs = sync_start.elapsed().as_secs();
                    l.debug(&format!("Initial sync completed in {secs}s"));
                }
                return Ok(());
            }
            if inv_gen.load(Ordering::Acquire) != batch.generation {
                if !pending_chain.is_empty() && inv_gen.load(Ordering::Acquire) != pending_gen {
                    pending_chain.clear();
                    pending_rp = None;
                }
                continue;
            }

            if !pending_chain.is_empty() {
                let (pend_hash, pend_h) = {
                    let last = pending_chain.last().expect("non-empty pending_chain");
                    (
                        last.hash,
                        i32::try_from(last.header.height).unwrap_or(i32::MAX),
                    )
                };
                let trimmed = trim_against_tip(batch.best_chain, pend_hash, pend_h);
                if trimmed.is_empty() {
                    continue;
                }
                let continues_pending = batch.generation == pending_gen
                    && trimmed[0].header.prev_block == pend_hash
                    && Some(trimmed[0].header.height)
                        == pending_chain
                            .last()
                            .and_then(|l| l.header.height.checked_add(1));
                let eligible = is_coalesce_eligible(&trimmed);
                if continues_pending && eligible {
                    let added_len = trimmed.len();
                    pending_chain.extend(trimmed);
                    pending_rp = batch.rp;
                    if pending_chain.len() >= STAGE3_COALESCE_MAX_BLOCKS
                        || added_len < STAGE3_COALESCE_MIN_BATCH
                    {
                        flush_pending(
                            &mut sync_session,
                            &mut blocks_since_durable,
                            &mut pending_chain,
                            &mut pending_rp,
                        );
                    }
                    continue;
                }
                // Reorg, generation switch, or special block (disapproved / tx):
                // flush buffered pure-extension prefix before processing this batch.
                flush_pending(
                    &mut sync_session,
                    &mut blocks_since_durable,
                    &mut pending_chain,
                    &mut pending_rp,
                );
                let (tip_hash, tip_height) = self.wallet.main_chain_tip();
                let chain = trim_against_tip(trimmed, tip_hash, tip_height);
                if !chain.is_empty() {
                    pending_chain = chain;
                    pending_gen = batch.generation;
                    pending_rp = batch.rp;
                    flush_pending(
                        &mut sync_session,
                        &mut blocks_since_durable,
                        &mut pending_chain,
                        &mut pending_rp,
                    );
                }
                continue;
            }

            let (tip_hash, tip_height) = self.wallet.main_chain_tip();
            let chain = trim_against_tip(batch.best_chain, tip_hash, tip_height);
            if chain.is_empty() {
                continue;
            }
            let is_pure_ext = chain[0].header.prev_block == tip_hash
                && i32::try_from(chain[0].header.height)
                    .ok()
                    .is_some_and(|h| tip_height.checked_add(1) == Some(h));
            let can_buffer = is_pure_ext
                && is_coalesce_eligible(&chain)
                && chain.len() >= STAGE3_COALESCE_MIN_BATCH
                && chain.len() < STAGE3_COALESCE_MAX_BLOCKS;
            pending_chain = chain;
            pending_gen = batch.generation;
            pending_rp = batch.rp;
            if !can_buffer {
                flush_pending(
                    &mut sync_session,
                    &mut blocks_since_durable,
                    &mut pending_chain,
                    &mut pending_rp,
                );
            }
        }

        if !pending_chain.is_empty() && inv_gen.load(Ordering::Acquire) == pending_gen {
            flush_pending(
                &mut sync_session,
                &mut blocks_since_durable,
                &mut pending_chain,
                &mut pending_rp,
            );
        }
        // Flush any pending relaxed batches on early exit.
        let _ = sync_session.finish();
        Ok(())
    }

    /// `initialSyncRescan` (`spv/sync.go:1850-1908`, Spec 14 §4.20).
    fn initial_sync_rescan(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        let rescan_point = self.wallet.rescan_point()?;
        let Some(rp_hash) = rescan_point else {
            if let Some(l) = &self.log {
                l.debug("Skipping rescanning due to rescanPoint == nil");
            }
            self.wallet.load_active_data_filters(ctx, &**self, true)?;
            self.mark_synced();
            return Ok(());
        };

        let discover_accts = self.discover_accounts.load(Ordering::Acquire);
        let gap_limit = self.wallet.gap_limit();
        if let Some(l) = &self.log {
            l.debug(&format!(
                "Starting address discovery (discoverAccounts={discover_accts}, gapLimit={gap_limit}, rescanPoint={rp_hash})"
            ));
        }
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.discover_addresses_started
        {
            f();
        }
        self.wallet
            .discover_active_addresses(ctx, &**self, &rp_hash, discover_accts, gap_limit)?;
        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.discover_addresses_finished
        {
            f();
        }

        self.wallet.load_active_data_filters(ctx, &**self, true)?;

        let rp_header = self.wallet.block_header(&rp_hash)?;
        let start_height = i32::try_from(rp_header.height)
            .map_err(|_| AnyError::new("rescan point height exceeds i32::MAX"))?;

        let (prog_tx, prog_rx) = mpsc::channel::<RescanProgress>();
        let w = Arc::clone(&self.wallet);
        let c = ctx.clone();
        let backend = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("spv-rescan".to_string())
            .spawn(move || {
                w.rescan_progress_from_height(&c, &*backend, start_height, prog_tx);
            })
            .map_err(|e| AnyError::new(format!("spawn initial rescan thread: {e}")))?;

        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.rescan_started
        {
            f();
        }

        let mut rescan_err: Option<AnyError> = None;
        while let Ok(p) = prog_rx.recv() {
            if let Some(err) = p.err {
                rescan_err = Some(err);
                break;
            }
            if let Some(n) = self.notifications_snapshot()
                && let Some(f) = n.rescan_progress
            {
                f(p.scanned_through);
            }
        }
        let _ = handle.join();
        if let Some(err) = rescan_err {
            return Err(err);
        }

        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.rescan_finished
        {
            f();
        }
        if let Some(l) = &self.log {
            l.debug("Wallet considered synced");
        }
        self.mark_synced();
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Per-peer startup & steady-state handlers (Spec 14 §4.16-§4.20)
    // -----------------------------------------------------------------------

    /// Runs `peerStartup` (`spv/sync.go:1912-1959`): waits for `initialSyncDone`,
    /// runs `GetInitState` for tspends, announces unmined wallet transactions,
    /// switches the peer to `sendheaders`, and issues `HeadersAsync`.
    fn peer_startup(&self, ctx: &Ctx, rp: &RemotePeer) -> Result<(), AnyError> {
        let cd = ctx.done_rx().unwrap_or_else(never);
        let pd = rp.done().clone();
        select! {
            recv(cd) -> _ => return Err(ctx.err().unwrap_or_else(|| CANCELED.clone())),
            recv(pd) -> _ => return Err(rp.wait_err()),
            recv(self.initial_sync_done_rx) -> _ => {}
        }

        if rp.pver() >= 8
            && let Err(err) = self.get_init_state(ctx, rp)
            && let Some(l) = &self.log
        {
            l.error(&format!("Failed to get init state: {err}"));
        }

        let unmined = match self.wallet.unmined_transactions() {
            Ok(txs) => txs,
            Err(err) => {
                if let Some(l) = &self.log {
                    l.error(&format!(
                        "Cannot load unmined transactions for resending: {err}"
                    ));
                }
                return Ok(());
            }
        };
        if !unmined.is_empty() {
            let hashes: Vec<Hash> = unmined.iter().map(MsgTx::tx_hash).collect();
            rp.publish_transactions(&hashes);
        }

        rp.send_headers(ctx)?;

        if let Some(l) = &self.log {
            l.debug(&format!(
                "Requesting updated headers from peer {}",
                rp.remote_addr()
            ));
        }
        let (locators, _) = self.wallet.block_locators(&[])?;
        rp.headers_async(ctx, locators, Hash::ZERO)?;
        Ok(())
    }

    /// Requests and caches unseen treasury spends from `rp`
    /// (`spv/sync.go:1016-1058`, Spec 14 §4.19).
    ///
    /// # Errors
    ///
    /// Returns any network or protocol error from `getinitstate` or `getdata`.
    pub fn get_init_state(&self, ctx: &Ctx, rp: &RemotePeer) -> Result<(), AnyError> {
        let state = rp.get_init_state(ctx, vec!["tspends".to_string()])?;
        let unseen: Vec<Hash> = state
            .tspend_hashes
            .into_iter()
            .filter(|h| !self.wallet.is_tspend_cached(h))
            .collect();
        if unseen.is_empty() {
            return Ok(());
        }

        let (txs, _not_found) = rp.transactions(ctx, &unseen)?;
        for tx in txs.into_iter().flatten() {
            if check_tspend(&self.wallet, &tx) {
                let _ = self.wallet.add_tspend(tx);
            }
        }
        Ok(())
    }

    /// `disconnectStragglers` (`spv/sync.go:1588-1607`, with ADR-0014 `S12`
    /// fix so healthy peers aren't dropped during long initial syncs).
    fn disconnect_stragglers(&self, tip_height: i32, during_initial_sync: bool) {
        let init_target = self.initial_sync_target_height.load(Ordering::Acquire);
        for rp in self.snapshot_peers() {
            let last_h = rp.last_height();
            let init_h = rp.initial_height();
            let peer_h = last_h.max(init_h);
            let is_straggler = if during_initial_sync {
                // ADR-0014 S12: during initial sync compare `peer_h` (never raw
                // `last_h`, which records earlier `getheaders` batch end heights!)
                // against `tip_height` and `init_target` so healthy peers aren't
                // dropped while serving batches or when new blocks arrive mid-sync.
                tip_height.saturating_sub(peer_h) > 6
                    && (init_target == 0 || init_target.saturating_sub(peer_h) > 6)
            } else {
                tip_height.saturating_sub(peer_h) > 6
            };
            if is_straggler {
                let err: AnyError = Error::from_parts(
                    Op::from("spv.disconnectStragglers"),
                    Kind::Policy,
                    Some(AnyError::new(format!(
                        "disconnecting from straggler peer (peer height {peer_h}, tip height {tip_height})"
                    ))),
                )
                .into();
                rp.disconnect(Some(err));
            }
        }
    }

    fn receive_get_data(self: &Arc<Self>, ctx: &Ctx) {
        const PER_PEER_QUEUE: usize = 64;
        let mut workers: HashMap<u64, (Arc<RemotePeer>, Sender<Vec<InvVect>>)> = HashMap::new();
        while let Ok((rp, msg)) = self.lp.receive_get_data(ctx) {
            workers.retain(|_, (peer, _)| !peer.is_disconnected());
            let pid = rp.id();
            let tx = if let Some((_, existing)) = workers.get(&pid) {
                existing.clone()
            } else {
                let (tx, rx) = bounded::<Vec<InvVect>>(PER_PEER_QUEUE);
                let s = Arc::clone(self);
                let c = ctx.clone();
                let p = Arc::clone(&rp);
                match thread::Builder::new()
                    .name("spv-serve-gd".to_string())
                    .spawn(move || {
                        while let Ok(inv_list) = rx.recv() {
                            if c.is_done() || p.is_disconnected() {
                                break;
                            }
                            s.handle_get_data(&c, &p, &inv_list);
                        }
                    }) {
                    Ok(_) => {
                        workers.insert(pid, (Arc::clone(&rp), tx.clone()));
                        tx
                    }
                    Err(err) => {
                        rp.disconnect(Some(AnyError::new(format!(
                            "spv-serve-gd spawn failed: {err}"
                        ))));
                        continue;
                    }
                }
            };
            if let Err(err) = tx.try_send(msg.inv_list) {
                workers.remove(&pid);
                rp.disconnect(Some(AnyError::new(format!(
                    "peer getdata queue saturated: {err}"
                ))));
            }
        }
    }

    fn handle_get_data(&self, ctx: &Ctx, rp: &RemotePeer, inv_list: &[InvVect]) {
        let mut not_found: Vec<InvVect> = Vec::new();
        let mut tx_hashes: Vec<Hash> = Vec::new();
        let mut mix_hashes: Vec<Hash> = Vec::new();
        let mix_on = self.mixing_enabled();

        for iv in inv_list {
            if !rp.invs_sent().contains(&iv.hash) {
                not_found.push(*iv);
                continue;
            }
            if iv.inv_type == InvType::TX {
                tx_hashes.push(iv.hash);
            } else if iv.inv_type == InvType::MIX && mix_on {
                mix_hashes.push(iv.hash);
            } else {
                not_found.push(*iv);
            }
        }

        let mut reply_msgs: Vec<Message> = Vec::new();
        if !tx_hashes.is_empty() {
            let (found_txs, missing, err) = self.wallet.get_transactions_by_hashes(&tx_hashes);
            if let Some(e) = err
                && !e.is_kind(Kind::NotExist)
            {
                if let Some(l) = &self.log {
                    l.warn(&format!(
                        "Failed to look up transactions for getdata reply to peer {}: {e}",
                        rp.remote_addr()
                    ));
                }
                return;
            }
            for tx in found_txs {
                reply_msgs.push(Message::Tx(tx));
            }
            if !missing.is_empty() {
                let mp = self.mempool.lock().unwrap_or_else(PoisonError::into_inner);
                for h in missing {
                    if let Some(tx) = mp.get(&h) {
                        reply_msgs.push(Message::Tx(tx.clone()));
                    } else {
                        not_found.push(InvVect {
                            inv_type: InvType::TX,
                            hash: h,
                        });
                    }
                }
            }
        }

        if !mix_hashes.is_empty()
            && let Some(hook) = self.mixing_hook_snapshot()
        {
            for h in mix_hashes {
                match hook.mix_message(&h) {
                    Ok(m) => reply_msgs.push(m),
                    Err(_) => not_found.push(InvVect {
                        inv_type: InvType::MIX,
                        hash: h,
                    }),
                }
            }
        }

        for msg in reply_msgs {
            if ctx.is_done() {
                return;
            }
            if let Err(err) = rp.send_message(ctx, msg)
                && !ctx.is_done()
                && let Some(l) = &self.log
            {
                l.warn(&format!(
                    "Failed to send getdata reply to peer {}: {err}",
                    rp.remote_addr()
                ));
            }
        }

        if !not_found.is_empty() && !ctx.is_done() {
            let nf = Message::NotFound(MsgNotFound {
                inv_list: not_found,
            });
            if let Err(err) = rp.send_message(ctx, nf)
                && !ctx.is_done()
                && let Some(l) = &self.log
            {
                l.warn(&format!(
                    "Failed to send notfound reply to peer {}: {err}",
                    rp.remote_addr()
                ));
            }
        }
    }

    fn receive_inv(self: &Arc<Self>, ctx: &Ctx) {
        const PER_PEER_QUEUE: usize = 128;
        const MIX_INV_WORKERS: usize = 16;
        const MIX_INV_QUEUE: usize = 512;
        enum PeerInvJob {
            Blocks(Vec<Hash>),
            Txs(Vec<Hash>),
        }
        type MixInvJob = (Arc<RemotePeer>, Vec<Hash>);
        let mut workers: HashMap<u64, (Arc<RemotePeer>, Sender<PeerInvJob>)> = HashMap::new();
        let (mix_ctx, mix_cancel) = ctx.with_cancel();
        let mut mix_pool: Option<(Sender<MixInvJob>, Vec<thread::JoinHandle<()>>)> = None;

        while let Ok((rp, msg)) = self.lp.receive_inv(ctx) {
            workers.retain(|_, (peer, _)| !peer.is_disconnected());
            let mut block_hashes = Vec::new();
            let mut tx_hashes = Vec::new();
            let mut mix_hashes = Vec::new();
            let mix_on = self.mixing_enabled();

            for iv in msg.inv_list {
                if iv.inv_type == InvType::BLOCK {
                    block_hashes.push(iv.hash);
                } else if iv.inv_type == InvType::TX {
                    tx_hashes.push(iv.hash);
                } else if iv.inv_type == InvType::MIX
                    && mix_on
                    && !self.seen_mix_msgs.contains(&iv.hash)
                {
                    mix_hashes.push(iv.hash);
                }
            }

            if !mix_hashes.is_empty() {
                let mix_tx = if let Some((ref tx, _)) = mix_pool {
                    Some(tx.clone())
                } else {
                    let (tx, rx) = bounded::<(Arc<RemotePeer>, Vec<Hash>)>(MIX_INV_QUEUE);
                    let mut handles = Vec::with_capacity(MIX_INV_WORKERS);
                    for _ in 0..MIX_INV_WORKERS {
                        let s = Arc::clone(self);
                        let c = mix_ctx.clone();
                        let r = rx.clone();
                        let retry_tx = tx.clone();
                        if let Ok(h) = thread::Builder::new()
                            .name("spv-mix-inv".to_string())
                            .spawn(move || {
                                let done_rx = c.done_rx();
                                loop {
                                    let job = if let Some(ref d) = done_rx {
                                        select! {
                                            recv(d) -> _ => break,
                                            recv(r) -> res => match res {
                                                Ok(j) => j,
                                                Err(_) => break,
                                            },
                                        }
                                    } else {
                                        match r.recv() {
                                            Ok(j) => j,
                                            Err(_) => break,
                                        }
                                    };
                                    let (peer, hashes) = job;
                                    if c.is_done() || peer.is_disconnected() {
                                        continue;
                                    }
                                    s.handle_mix_invs(&c, &peer, &hashes, None, Some(&retry_tx));
                                }
                            })
                        {
                            handles.push(h);
                        }
                    }
                    if handles.is_empty() {
                        None
                    } else {
                        mix_pool = Some((tx.clone(), handles));
                        Some(tx)
                    }
                };

                if let Some(mtx) = mix_tx {
                    if mtx.try_send((Arc::clone(&rp), mix_hashes)).is_err()
                        && let Some(l) = &self.log
                    {
                        l.debug(&format!(
                            "spv.receiveInv({}): mix inv worker queue full; dropping duplicate batch",
                            rp.remote_addr()
                        ));
                    }
                } else {
                    self.handle_mix_invs(&mix_ctx, &rp, &mix_hashes, None, None);
                }
            }

            if block_hashes.is_empty() && tx_hashes.is_empty() {
                continue;
            }

            let pid = rp.id();
            let tx = if let Some((_, existing)) = workers.get(&pid) {
                existing.clone()
            } else {
                let (tx, rx) = bounded::<PeerInvJob>(PER_PEER_QUEUE);
                let s = Arc::clone(self);
                let c = ctx.clone();
                let p = Arc::clone(&rp);
                match thread::Builder::new()
                    .name("spv-inv-peer".to_string())
                    .spawn(move || {
                        while let Ok(job) = rx.recv() {
                            if c.is_done() || p.is_disconnected() {
                                break;
                            }
                            match job {
                                PeerInvJob::Blocks(hashes) => s.handle_block_invs(&c, &p, &hashes),
                                PeerInvJob::Txs(hashes) => s.handle_tx_invs(&c, &p, &hashes),
                            }
                        }
                    }) {
                    Ok(_) => {
                        workers.insert(pid, (Arc::clone(&rp), tx.clone()));
                        tx
                    }
                    Err(err) => {
                        rp.disconnect(Some(AnyError::new(format!(
                            "spv-inv-peer spawn failed: {err}"
                        ))));
                        continue;
                    }
                }
            };

            let mut overloaded = false;
            if !block_hashes.is_empty() && tx.try_send(PeerInvJob::Blocks(block_hashes)).is_err() {
                overloaded = true;
            }
            if !overloaded
                && !tx_hashes.is_empty()
                && tx.try_send(PeerInvJob::Txs(tx_hashes)).is_err()
            {
                overloaded = true;
            }
            if overloaded {
                workers.remove(&pid);
                rp.disconnect(Some(AnyError::new("peer inv queue saturated")));
            }
        }

        mix_cancel.cancel();
        if let Some((tx, handles)) = mix_pool {
            drop(tx);
            for h in handles {
                let _ = h.join();
            }
        }
    }

    fn handle_block_invs(&self, ctx: &Ctx, rp: &RemotePeer, hashes: &[Hash]) {
        if !rp.send_headers_sent() {
            if let Some(l) = &self.log {
                l.debug(&format!(
                    "Ignoring block invs from {} before sendheaders is sent",
                    rp.remote_addr()
                ));
            }
            return;
        }
        let blocks = match self.blocks_from_peer(ctx, rp, hashes) {
            Ok(b) => b,
            Err(err) => {
                if !ctx.is_done() {
                    self.handle_announcement_error(
                        rp,
                        err,
                        "Failed to handle blocks inventoried by",
                    );
                }
                return;
            }
        };
        let mut headers = Vec::with_capacity(blocks.len());
        let mut bmap = HashMap::with_capacity(blocks.len());
        for (h, b) in hashes.iter().zip(blocks) {
            headers.push(b.header);
            bmap.insert(*h, b);
        }
        if let Err(err) = self.handle_block_announcements(ctx, rp, &headers, Some(&bmap))
            && !ctx.is_done()
        {
            self.handle_announcement_error(rp, err, "Failed to handle blocks inventoried by");
        }
    }

    fn handle_tx_invs(&self, ctx: &Ctx, rp: &RemotePeer, hashes: &[Hash]) {
        match self.wallet.rescan_point() {
            Ok(Some(_)) => return, // Ignore tx invs while rescan pending/running.
            Ok(None) => {}
            Err(err) => {
                if let Some(l) = &self.log {
                    l.warn(&format!("spv.handleTxInvs({}): {err}", rp.remote_addr()));
                }
                return;
            }
        }

        let unseen: Vec<Hash> = hashes
            .iter()
            .copied()
            .filter(|h| !self.seen_txs.contains(h))
            .collect();
        if unseen.is_empty() {
            return;
        }

        let (fetched, _not_found) = match rp.transactions(ctx, &unseen) {
            Ok(v) => v,
            Err(err) => {
                if !ctx.is_done()
                    && let Some(l) = &self.log
                {
                    l.warn(&format!("spv.handleTxInvs({}): {err}", rp.remote_addr()));
                }
                return;
            }
        };

        let mut txs = Vec::new();
        for (h, maybe_tx) in unseen.iter().zip(fetched) {
            if let Some(tx) = maybe_tx {
                self.seen_txs.add(*h);
                txs.push(tx);
            }
        }
        if txs.is_empty() {
            return;
        }

        for tx in &txs {
            if check_tspend(&self.wallet, tx) {
                let _ = self.wallet.add_tspend(tx.clone());
            }
        }

        let relevant = {
            let st = self
                .filter_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            filter_relevant(&st.rescan_filter, self.wallet.chain_params(), &txs)
        };

        let manual_tickets = self.wallet.manual_tickets();
        for tx in &relevant {
            if manual_tickets && is_sstx(tx) {
                continue;
            }
            if let Err(err) = self.wallet.add_transaction(ctx, tx) {
                if let Some(l) = &self.log {
                    l.warn(&format!("spv.handleTxInvs({}): {err}", rp.remote_addr()));
                }
                if err.is_kind(Kind::ScriptFailure)
                    && (rp.services().0 & ServiceFlag::NODE_NETWORK.0) != 0
                {
                    rp.disconnect(Some(err));
                    return;
                }
            }
        }

        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.mempool_txs
        {
            f(&relevant);
        }
    }

    fn handle_mix_invs(
        &self,
        ctx: &Ctx,
        rp: &Arc<RemotePeer>,
        hashes: &[Hash],
        only_by_id: Option<&HashSet<[u8; 33]>>,
        retry_tx: Option<&Sender<(Arc<RemotePeer>, Vec<Hash>)>>,
    ) {
        const MAX_CONCURRENT_MIX_FETCHES_PER_HASH: usize = 2;
        const MAX_FALLBACK_MIX_PEERS: usize = 4;

        let Some(hook) = self.mixing_hook_snapshot() else {
            return;
        };

        let pid = rp.id();
        let force_refetch = only_by_id.is_some();

        // Deduplicate hashes within this batch (fixing Q41) and coordinate
        // concurrent fetches across peers so at most 2 peers race per hash
        // while keeping fallback peers if both fail. Recursive MissingOwnPR
        // fetches (`only_by_id.is_some()`) bypass `seen_mix_msgs` (fixing Q42)
        // so previously evicted PRs can still be re-fetched for live KEs.
        let mut deduped: Vec<Hash> = Vec::with_capacity(hashes.len());
        let mut batch_seen: HashSet<Hash> = HashSet::with_capacity(hashes.len());
        for &h in hashes {
            if batch_seen.insert(h) {
                deduped.push(h);
            }
        }

        let mut to_fetch: Vec<Hash> = Vec::with_capacity(deduped.len());
        {
            let mut in_flight = self
                .mix_in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for h in deduped {
                if !force_refetch && self.seen_mix_msgs.contains(&h) {
                    continue;
                }
                let entry = in_flight.entry(h).or_default();
                if entry.active_peers.contains(&pid) {
                    continue;
                }
                if force_refetch || entry.active_peers.len() < MAX_CONCURRENT_MIX_FETCHES_PER_HASH {
                    entry.active_peers.insert(pid);
                    to_fetch.push(h);
                } else if entry.fallback_peers.len() < MAX_FALLBACK_MIX_PEERS
                    && !entry.fallback_peers.iter().any(|p| p.id() == pid)
                {
                    entry.fallback_peers.push(Arc::clone(rp));
                }
            }
        }

        if to_fetch.is_empty() {
            return;
        }

        let fetch_res = rp.mix_messages(ctx, &to_fetch);
        let fetched = match fetch_res {
            Ok((msgs, _not_found)) => Some(msgs),
            Err(err) => {
                if !ctx.is_done()
                    && let Some(l) = &self.log
                {
                    l.warn(&format!("spv.handleMixInvs({}): {err}", rp.remote_addr()));
                }
                None
            }
        };

        // Mark successfully received hashes as seen before releasing in-flight
        // entries so fallback peers are only triggered for genuinely unreceived
        // hashes.
        let mut received_hashes: HashSet<Hash> = HashSet::new();
        if let Some(ref msgs) = fetched {
            for (h, maybe_msg) in to_fetch.iter().zip(msgs) {
                if maybe_msg.is_some() {
                    self.seen_mix_msgs.add(*h);
                    received_hashes.insert(*h);
                }
            }
        }

        // Release in-flight claims and schedule fallback peer retries for any
        // hash whose active fetches all failed/notfound.
        let mut fallback_retries: Vec<(Arc<RemotePeer>, Hash)> = Vec::new();
        {
            let mut in_flight = self
                .mix_in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &h in &to_fetch {
                let mut remove_entry = false;
                if let Some(entry) = in_flight.get_mut(&h) {
                    entry.active_peers.remove(&pid);
                    if received_hashes.contains(&h)
                        || (!force_refetch && self.seen_mix_msgs.contains(&h))
                    {
                        remove_entry = entry.active_peers.is_empty();
                        entry.fallback_peers.clear();
                    } else if entry.active_peers.is_empty() {
                        while let Some(next_peer) = entry.fallback_peers.pop() {
                            if !next_peer.is_disconnected() {
                                fallback_retries.push((next_peer, h));
                                break;
                            }
                        }
                        if entry.fallback_peers.is_empty() {
                            remove_entry = true;
                        }
                    }
                }
                if remove_entry {
                    in_flight.remove(&h);
                }
            }
        }

        if !ctx.is_done()
            && let Some(rtx) = retry_tx
        {
            for (peer, h) in fallback_retries {
                let _ = rtx.try_send((peer, vec![h]));
            }
        }

        let Some(fetched) = fetched else {
            return;
        };

        let mut missing_prs: Vec<Hash> = Vec::new();
        let mut seen_missing_prs: HashSet<Hash> = HashSet::new();
        let mut missing_ids: HashSet<[u8; 33]> = HashSet::new();

        for maybe_msg in fetched {
            let Some(msg) = maybe_msg else { continue };
            if let Some(allowed) = only_by_id
                && let Some(id) = mix_msg_identity(&msg)
                && !allowed.contains(&id)
            {
                continue;
            }
            match hook.accept_mix_message_by_source(&msg, pid) {
                Ok(()) => {}
                Err(SpvMixAcceptError::MissingOwnPr { missing_pr, .. }) => {
                    if let Some(id) = mix_msg_identity(&msg) {
                        missing_ids.insert(id);
                    }
                    if seen_missing_prs.insert(missing_pr) {
                        missing_prs.push(missing_pr);
                    }
                }
                Err(SpvMixAcceptError::Other(err)) => {
                    if let Some(l) = &self.log {
                        l.warn(&format!("spv.handleMixInvs({}): {err}", rp.remote_addr()));
                    }
                }
            }
        }

        if !missing_prs.is_empty() && only_by_id.is_none() {
            self.handle_mix_invs(ctx, rp, &missing_prs, Some(&missing_ids), retry_tx);
        }
    }

    fn receive_headers_announcements(self: &Arc<Self>, ctx: &Ctx) {
        const PER_PEER_QUEUE: usize = 64;
        let mut workers: HashMap<u64, (Arc<RemotePeer>, Sender<Vec<BlockHeader>>)> = HashMap::new();
        while let Ok((rp, headers)) = self.lp.receive_headers_announcement(ctx) {
            workers.retain(|_, (peer, _)| !peer.is_disconnected());
            let pid = rp.id();
            let tx = if let Some((_, existing)) = workers.get(&pid) {
                existing.clone()
            } else {
                let (tx, rx) = bounded::<Vec<BlockHeader>>(PER_PEER_QUEUE);
                let s = Arc::clone(self);
                let c = ctx.clone();
                let p = Arc::clone(&rp);
                match thread::Builder::new()
                    .name("spv-hdr-ann".to_string())
                    .spawn(move || {
                        while let Ok(hdrs) = rx.recv() {
                            if c.is_done() || p.is_disconnected() {
                                break;
                            }
                            if let Err(err) = s.handle_block_announcements(&c, &p, &hdrs, None)
                                && !c.is_done()
                            {
                                s.handle_announcement_error(
                                    &p,
                                    err,
                                    "Failed to handle headers announced by",
                                );
                            }
                        }
                    }) {
                    Ok(_) => {
                        workers.insert(pid, (Arc::clone(&rp), tx.clone()));
                        tx
                    }
                    Err(err) => {
                        rp.disconnect(Some(AnyError::new(format!(
                            "spv-hdr-ann spawn failed: {err}"
                        ))));
                        continue;
                    }
                }
            };
            if let Err(err) = tx.try_send(headers) {
                workers.remove(&pid);
                rp.disconnect(Some(AnyError::new(format!(
                    "peer headers-announcement queue saturated: {err}"
                ))));
            }
        }
    }

    fn handle_announcement_error(&self, rp: &RemotePeer, err: AnyError, fallback_prefix: &str) {
        if err.is_kind(Kind::Protocol) || err.is_kind(Kind::Consensus) {
            if let Some(l) = &self.log {
                l.warn(&format!("Disconnecting peer {}: {err}", rp.remote_addr()));
            }
            rp.disconnect(Some(err));
        } else if let Some(l) = &self.log {
            l.warn(&format!("{fallback_prefix} {}: {err}", rp.remote_addr()));
        }
    }

    /// `handleBlockAnnouncements` (`spv/sync.go:1381-1584`, Spec 14 §4.16.2).
    fn handle_block_announcements(
        &self,
        ctx: &Ctx,
        rp: &RemotePeer,
        headers: &[BlockHeader],
        bmap: Option<&HashMap<Hash, MsgBlock>>,
    ) -> Result<(), AnyError> {
        if headers.is_empty() {
            return Ok(());
        }
        let op = format!("spv.handleBlockAnnouncements({})", rp.remote_addr());
        let (_, tip_height) = self.wallet.main_chain_tip();
        let first_h = i32::try_from(headers[0].height).unwrap_or(0);
        if tip_height.saturating_sub(first_h) > 256 {
            return Err(Error::from_parts(
                Op::from(op),
                Kind::Protocol,
                Some(AnyError::new("peer announced old header")),
            )
            .into());
        }

        let mut sc = self
            .sidechains
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        // Orphan check: parent must be in wallet main chain or sidechain forest.
        let parent_hash = headers[0].prev_block;
        let (parent_in_main, _) = self.wallet.block_in_main_chain(&parent_hash)?;
        if !parent_in_main && !sc.has_side_chain_block(&parent_hash) {
            drop(sc);
            rp.received_orphan_header()?;
            let (locators, _) = self.wallet.block_locators(&[])?;
            rp.headers_async(ctx, locators, Hash::ZERO)?;
            return Ok(());
        }

        // Build new nodes, skipping leading headers already in main chain or forest.
        let mut new_blocks: Vec<BlockNode> = Vec::new();
        for hdr in headers {
            let h = hdr.block_hash();
            if new_blocks.is_empty() {
                let (in_main, _) = self.wallet.block_in_main_chain(&h)?;
                if in_main || sc.has_side_chain_block(&h) {
                    continue;
                }
            }
            new_blocks.push(BlockNode::new(*hdr, None, None));
        }
        if new_blocks.is_empty() {
            return Ok(());
        }

        let full = sc.full_side_chain(&new_blocks)?;
        if let Err(vf) = self.wallet.validate_header_chain_difficulties(&full, 0) {
            return Err(vf.err);
        }

        let kept_hashes: Vec<(Hash, u32)> = new_blocks
            .iter()
            .map(|n| (n.hash, n.header.height))
            .collect();
        for node in new_blocks {
            sc.add_block_node(node);
        }

        let mut best = self.wallet.evaluate_best_chain(&mut sc)?;
        if best.is_empty() {
            drop(sc);
            self.log_sidechain_nodes(&kept_hashes)?;
            return Ok(());
        }

        // Fetch and verify cfilters, scan, and switch onto `best`. If any step
        // fails (e.g. announcing peer stalls or sends a corrupt filter), prune
        // `best` back out of the sidechain forest so a later announcement of
        // the same headers from a healthy or reconnected peer is not skipped
        // as already present in `sc`.
        let mut all_matching_txs: Vec<MsgTx> = Vec::new();
        let switch_res: Result<Vec<BlockNode>, AnyError> = (|| {
            let best_hashes: Vec<Hash> = best.iter().map(|n| n.hash).collect();
            let filters = rp.cfilters_v2(ctx, &best_hashes)?;
            if filters.len() != best.len() {
                return Err(Error::from_parts(
                    Op::from(op),
                    Kind::Protocol,
                    Some(AnyError::new(format!(
                        "peer returned {} cfilters for {} announced blocks",
                        filters.len(),
                        best.len()
                    ))),
                )
                .into());
            }
            let net = self.wallet.chain_params().net;
            for (node, fp) in best.iter_mut().zip(filters) {
                cfilter_v2_header_commitment(
                    net,
                    &node.header,
                    &fp.filter,
                    fp.proof_index,
                    &fp.proof_hashes,
                )?;
                node.filter_v2 = Some(fp.filter);
            }

            // If transactions are current (`rescan_point == None`), scan the chain
            // for relevant transactions and set `relevant_txs = Some(...)` so
            // `ChainSwitch` advances the processed-transactions marker!
            if self.wallet.rescan_point()?.is_none() {
                let mut matched_map = self.scan_chain(ctx, rp, &best, bmap)?;
                for node in &mut best {
                    let txs = matched_map.remove(&node.hash).unwrap_or_default();
                    all_matching_txs.extend(txs.iter().cloned());
                    node.relevant_txs = Some(txs);
                }
            }

            self.wallet.chain_switch(ctx, &mut sc, &best)
        })();

        let prev = match switch_res {
            Ok(prev) => prev,
            Err(err) => {
                sc.prune_chain(&best);
                return Err(err);
            }
        };
        let reorg_depth = i32::try_from(prev.len()).unwrap_or(i32::MAX);
        if !prev.is_empty() {
            if let Some(l) = &self.log
                && let (Some(prev_tip), Some(new_tip)) = (prev.last(), best.last())
            {
                l.info(&format!(
                    "Reorganize from {} to {} (total {} block(s) reorged)",
                    prev_tip.hash,
                    new_tip.hash,
                    prev.len()
                ));
            }
            for n in prev {
                sc.add_block_node(n);
            }
        }

        let Some(new_tip) = best.last() else {
            return Ok(());
        };
        let new_tip_h = i32::try_from(new_tip.header.height).unwrap_or(0);
        let new_tip_hdr = new_tip.header;
        self.set_required_height(new_tip_h);
        self.disconnect_stragglers(new_tip_h, false);

        if let Some(n) = self.notifications_snapshot()
            && let Some(f) = n.tip_changed
        {
            f(&new_tip_hdr, reorg_depth, &all_matching_txs);
        }

        drop(sc);

        if let Some(l) = &self.log {
            for node in &best {
                let tx_n = node.relevant_txs.as_ref().map_or(0, Vec::len);
                l.info(&format!(
                    "Connected block {}, height {}, {tx_n} wallet transaction(s)",
                    node.hash, node.header.height
                ));
            }
        }

        self.log_sidechain_nodes(&kept_hashes)?;
        Ok(())
    }

    fn log_sidechain_nodes(&self, kept: &[(Hash, u32)]) -> Result<(), AnyError> {
        for (h, height) in kept {
            let (in_main, _) = self.wallet.block_in_main_chain(h)?;
            if !in_main && let Some(l) = &self.log {
                l.info(&format!(
                    "Received sidechain or orphan block {h}, height {height}"
                ));
            }
        }
        Ok(())
    }

    /// `scanChain` (`spv/sync.go:1293-1375`, Spec 14 §4.16.4): matches each
    /// node's filter against `filter_data`, downloads matching blocks from `rp`
    /// (reusing `bmap` if already fetched), and runs `rescan_block`.
    fn scan_chain(
        &self,
        ctx: &Ctx,
        rp: &RemotePeer,
        chain: &[BlockNode],
        bmap: Option<&HashMap<Hash, MsgBlock>>,
    ) -> Result<HashMap<Hash, Vec<MsgTx>>, AnyError> {
        let prepared = {
            self.filter_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .prepared_scripts()
        };

        let mut blocks: Vec<Option<MsgBlock>> = vec![None; chain.len()];
        let mut to_match_indices: Vec<usize> = Vec::new();
        let mut to_match_filters: Vec<([u8; 16], FilterV2)> = Vec::new();

        for (i, node) in chain.iter().enumerate() {
            if let Some(bm) = bmap
                && let Some(b) = bm.get(&node.hash)
            {
                blocks[i] = Some(b.clone());
                continue;
            }
            if let Some(cf) = &node.filter_v2 {
                to_match_indices.push(i);
                to_match_filters.push((blockcf2::key(&node.header.merkle_root), cf.clone()));
            }
        }

        if !to_match_filters.is_empty() {
            let local_hits = self.match_filters_parallel(&to_match_filters, &prepared);
            if !local_hits.is_empty() {
                let hit_chain_indices: Vec<usize> =
                    local_hits.iter().map(|&j| to_match_indices[j]).collect();
                let hit_hashes: Vec<Hash> = hit_chain_indices
                    .iter()
                    .map(|&idx| chain[idx].hash)
                    .collect();
                let fetched = self.blocks_from_peer(ctx, rp, &hit_hashes)?;
                for (idx, blk) in hit_chain_indices.into_iter().zip(fetched) {
                    blocks[idx] = Some(blk);
                }
            }
        }

        if let Some(err) = ctx.err() {
            return Err(err);
        }

        let mut out = HashMap::new();
        for (i, maybe_blk) in blocks.into_iter().enumerate() {
            if let Some(blk) = maybe_blk {
                let matched = {
                    let mut st = self
                        .filter_state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    rescan_block(&mut st.rescan_filter, self.wallet.chain_params(), &blk)
                };
                out.insert(chain[i].hash, matched);
            }
        }
        Ok(out)
    }

    fn handle_mempool(&self, ctx: &Ctx, rx: Receiver<Hash>) {
        let ttl = self.cfg.mempool_evict_ttl;
        let cd = ctx.done_rx().unwrap_or_else(never);
        let mut pending: VecDeque<(Instant, Hash)> = VecDeque::new();

        loop {
            let next_wait = pending
                .front()
                .map(|(t, _)| t.saturating_duration_since(Instant::now()));
            match next_wait {
                Some(d) => {
                    select! {
                        recv(cd) -> _ => break,
                        recv(rx) -> msg => match msg {
                            Ok(h) => pending.push_back((
                                Instant::now()
                                    .checked_add(ttl)
                                    .unwrap_or_else(Instant::now),
                                h,
                            )),
                            Err(_) => break,
                        },
                        default(d) => {
                            let now = Instant::now();
                            let mut mp = self.mempool.lock().unwrap_or_else(PoisonError::into_inner);
                            while let Some((exp, _)) = pending.front() {
                                if *exp <= now {
                                    if let Some((_, h)) = pending.pop_front() {
                                        mp.remove(&h);
                                    }
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
                None => {
                    select! {
                        recv(cd) -> _ => break,
                        recv(rx) -> msg => match msg {
                            Ok(h) => pending.push_back((
                                Instant::now()
                                    .checked_add(ttl)
                                    .unwrap_or_else(Instant::now),
                                h,
                            )),
                            Err(_) => break,
                        },
                    }
                }
            }
        }
    }
}

/// Header batch carried between Stage 1 -> Stage 2 -> Stage 3 of
/// `initialSyncHeaders`.
struct HeaderBatchMsg {
    done: bool,
    already_delta: bool,
    generation: u64,
    best_chain: Vec<BlockNode>,
    rp: Option<Arc<RemotePeer>>,
}

impl HeaderBatchMsg {
    fn done(generation: u64) -> Self {
        Self {
            done: true,
            already_delta: false,
            generation,
            best_chain: Vec::new(),
            rp: None,
        }
    }
}

fn record_pipe_err(
    slot: &Mutex<Option<AnyError>>,
    cancel_cell: &Mutex<Option<Cancel>>,
    err: AnyError,
) {
    {
        let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(err);
        }
    }
    let _ = cancel_cell
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
}

/// Updates `likely_best_chain` and trims `batch.best_chain` to only the suffix
/// after `last_sent_tip`, moving the already-sent prefix into
/// `likely_best_chain` so only the newly fetched delta is cloned.
fn split_new_batch(
    likely_best_chain: &mut Vec<BlockNode>,
    batch: &mut HeaderBatchMsg,
    last_sent_tip: Option<Hash>,
) -> Option<Hash> {
    let new_tip = batch.best_chain.last().map(|n| n.hash);
    if let Some(prev_hash) = last_sent_tip
        && let Some(idx) = batch.best_chain.iter().rposition(|n| n.hash == prev_hash)
    {
        let delta = batch.best_chain.split_off(idx.saturating_add(1));
        *likely_best_chain = std::mem::take(&mut batch.best_chain);
        likely_best_chain.extend(delta.iter().cloned());
        batch.best_chain = delta;
    } else {
        *likely_best_chain = batch.best_chain.clone();
    }
    new_tip
}

fn send_with_invalidation(
    ctx: &Ctx,
    inv_gen: &AtomicU64,
    expected_gen: u64,
    tx: &Sender<HeaderBatchMsg>,
    mut msg: HeaderBatchMsg,
) -> Result<bool, AnyError> {
    loop {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        if inv_gen.load(Ordering::Acquire) != expected_gen {
            return Ok(false);
        }
        match tx.try_send(msg) {
            Ok(()) => return Ok(true),
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => return Ok(false),
            Err(crossbeam_channel::TrySendError::Full(returned)) => {
                msg = returned;
                if sleep_or_cancel(ctx, Duration::from_millis(10)) {
                    return Err(ctx.err().unwrap_or_else(|| CANCELED.clone()));
                }
            }
        }
    }
}

/// Predicate `pickForGetHeaders(tipHeight)` (`spv/backend.go:46-52`).
fn pick_for_get_headers(rp: &RemotePeer, tip_height: i32) -> bool {
    let init_h = rp.initial_height();
    init_h > tip_height && rp.last_height() < init_h
}

/// Predicate `pickForGetCfilters(lastHeaderHeight)` (`spv/backend.go:54-61`).
fn pick_for_get_cfilters(rp: &RemotePeer, last_header_height: i32) -> bool {
    rp.initial_height() >= last_header_height.saturating_sub(6)
        || rp.last_height() >= last_header_height
}

fn signed_add_duration(base: Duration, delta_ns: i64) -> Duration {
    let base_ns = i128::try_from(base.as_nanos()).unwrap_or(i128::MAX);
    let sum = base_ns.saturating_add(i128::from(delta_ns));
    if sum <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos(u64::try_from(sum).unwrap_or(u64::MAX))
    }
}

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

fn mix_msg_identity(msg: &Message) -> Option<[u8; 33]> {
    match msg {
        Message::MixPairReq(m) => Some(m.identity),
        Message::MixKeyExchange(m) => Some(m.identity),
        Message::MixCiphertexts(m) => Some(m.identity),
        Message::MixSlotReserve(m) => Some(m.identity),
        Message::MixFactoredPoly(m) => Some(m.identity),
        Message::MixDCNet(m) => Some(m.identity),
        Message::MixConfirm(m) => Some(m.identity),
        Message::MixSecrets(m) => Some(m.identity),
        _ => None,
    }
}

/// Configuration for [`spv_sync_loop`] (`dcrwallet.go:531-556`).
#[derive(Clone)]
pub struct SpvLoopOptions {
    /// Optional custom dialer (`--proxy` SOCKS5) and whether it is proxied
    /// (enables OQ3 (a) non-IP hostname bypass).
    pub dial: Option<(DialFn, bool)>,
    /// `--spvdisablerelaytx` flag.
    pub disable_relay_tx: bool,
    /// Fixed `--spvconnect` peers (empty enables HTTPS seeding + AddrBook).
    pub persistent_peers: Vec<String>,
    /// `PEER` subsystem logger.
    pub peer_log: Option<SubsystemLogger>,
    /// `SYNC` subsystem logger.
    pub sync_log: Option<SubsystemLogger>,
    /// Delay between non-cancellation restarts (default: 5 s).
    pub restart_delay: Duration,
}

impl Default for SpvLoopOptions {
    fn default() -> Self {
        Self {
            dial: None,
            disable_relay_tx: false,
            persistent_peers: Vec::new(),
            peer_log: None,
            sync_log: None,
            restart_delay: DEFAULT_SPV_RESTART_DELAY,
        }
    }
}

/// Daemon SPV restart loop mirroring `dcrwallet.go:531-556` (Spec 14 §4.12).
///
/// Reuses `addr_book` safely across restarts (fixing Go's one-shot `Q-02`
/// bug), creates a fresh `LocalPeer` + `Syncer` per attempt, calls
/// `on_syncer` so callers (such as `dcr-purse` JSON-RPC `spv_peers`) can
/// inspect the active syncer, and sleeps `opts.restart_delay` (default 5 s)
/// between non-cancellation failures.
pub fn spv_sync_loop<F>(
    ctx: &Ctx,
    wallet: Arc<Wallet>,
    addr_book: Arc<AddrBook>,
    opts: SpvLoopOptions,
    mut on_syncer: F,
) where
    F: FnMut(Option<Arc<Syncer>>),
{
    while !ctx.is_done() {
        let lp = LocalPeer::new(
            wallet.chain_params(),
            Arc::clone(&addr_book),
            opts.peer_log.clone(),
        );
        if let Some((ref d, proxied)) = opts.dial {
            lp.set_dial_fn(Arc::clone(d), proxied);
        }
        lp.set_disable_relay_tx(opts.disable_relay_tx);

        let mut sync_cfg = SyncerConfig::default();
        if let Ok(raw) = std::env::var("PURSE_SPV_PEER_CONNS")
            && let Ok(parsed) = raw.trim().parse::<usize>()
        {
            sync_cfg.connections_per_persistent_peer = parsed.clamp(1, 4);
        }
        let syncer = Syncer::with_config(Arc::clone(&wallet), lp, opts.sync_log.clone(), sync_cfg);
        if !opts.persistent_peers.is_empty() {
            syncer.set_persistent_peers(opts.persistent_peers.clone());
        }
        on_syncer(Some(Arc::clone(&syncer)));

        let res = syncer.run(ctx);
        on_syncer(None);

        match res {
            Ok(()) => {
                if let Some(l) = &opts.sync_log {
                    l.info("SPV synchronization stopped");
                }
                return;
            }
            Err(_) if ctx.is_done() => {
                if let Some(l) = &opts.sync_log {
                    l.info("SPV synchronization stopped");
                }
                return;
            }
            Err(err) => {
                if let Some(l) = &opts.sync_log {
                    l.error(&format!("SPV synchronization stopped: {err}"));
                }
                if sleep_or_cancel(ctx, opts.restart_delay) {
                    return;
                }
            }
        }
    }
}

/// Returns whether `addr` (`host:port` or `[ipv6]:port`) refers to loopback or
/// a private/link-local LAN address eligible for up to 4 opt-in `S14`
/// persistent connections.
fn is_local_or_private_addr(addr: &str) -> bool {
    let host = if let Some(rest) = addr.strip_prefix('[') {
        rest.split_once(']').map_or(addr, |(h, _)| h)
    } else if let Some((h, _)) = addr.rsplit_once(':') {
        h
    } else {
        addr
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (a == 100 && (64..=127).contains(&b))
        }
        Ok(IpAddr::V6(v6)) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Computes the ADR-0014 `S14` connection count and inter-slot stagger for a
/// persistent `--spvconnect` peer.
fn effective_persistent_conns(requested: usize, raddr: &str) -> (usize, Duration) {
    if requested <= 1 {
        return (1, Duration::ZERO);
    }
    if is_local_or_private_addr(raddr) {
        (requested.min(4), Duration::from_millis(50))
    } else {
        (requested.min(2), Duration::from_secs(5))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dcroxide_chaincfg::simnet_params;
    use purse_p2p::AddrBook;
    use purse_snacl::{Limits, OsRandom};
    use purse_store::OpenOptions;
    use purse_wallet::{Config as WalletConfig, NetworkBackend};

    #[test]
    fn wrap_context_does_not_leak_after_func_callbacks_and_propagates_cancel() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let params = simnet_params();
        let store = Arc::new(
            OpenOptions::new()
                .create(&tmp.path().join("wallet.redb"))
                .expect("create store"),
        );
        purse_wallet::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&[0x55u8; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create wallet");
        let wallet = Arc::new(
            Wallet::open(
                store,
                params.clone(),
                b"public",
                WalletConfig::default(),
                Box::new(OsRandom),
                Limits::DEFAULT,
            )
            .expect("open wallet"),
        );
        let addr_book = Arc::new(AddrBook::new(tmp.path(), None));
        let lp = LocalPeer::new(wallet.chain_params(), addr_book, None);
        let syncer = Syncer::new(wallet, lp, None);

        let (parent, parent_cancel) = Ctx::background().with_cancel();
        for _ in 0..200 {
            let (wrapped, cancel) = syncer.wrap_context(&parent);
            assert!(!wrapped.is_done());
            cancel.cancel();
            assert!(wrapped.is_done());
        }

        let done_dbg = format!("{:?}", syncer.done_ctx);
        assert!(
            done_dbg.contains("callbacks: 0"),
            "wrap_context must not leak after_func callbacks onto done_ctx; got: {done_dbg}"
        );
        let parent_dbg = format!("{parent:?}");
        assert!(
            parent_dbg.contains("callbacks: 0"),
            "wrap_context must not leak after_func callbacks onto parent ctx; got: {parent_dbg}"
        );

        // Verify cancellation propagates from either parent or done_ctx.
        let (wrapped_from_parent, _keep1) = syncer.wrap_context(&parent);
        parent_cancel.cancel();
        assert!(
            wrapped_from_parent.is_done(),
            "cancelling parent must cancel wrapped context"
        );

        let (parent2, _keep_parent2) = Ctx::background().with_cancel();
        let (wrapped_from_done, _keep2) = syncer.wrap_context(&parent2);
        assert!(!wrapped_from_done.is_done());
        drop(
            syncer
                .done_cancel
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        assert!(
            wrapped_from_done.is_done(),
            "cancelling syncer.done_ctx must cancel wrapped context"
        );
        assert!(!parent2.is_done());
    }

    #[test]
    fn s14_persistent_peer_connection_bounds_and_stagger() {
        assert!(is_local_or_private_addr("127.0.0.1:9108"));
        assert!(is_local_or_private_addr("[::1]:9108"));
        assert!(is_local_or_private_addr("localhost:9108"));
        assert!(is_local_or_private_addr("10.0.0.1:9108"));
        assert!(is_local_or_private_addr("192.168.1.50:9108"));
        assert!(is_local_or_private_addr("172.16.5.4:9108"));
        assert!(is_local_or_private_addr("100.64.0.1:9108"));
        assert!(is_local_or_private_addr("[fd00::1]:9108"));
        assert!(!is_local_or_private_addr("203.0.113.10:9108"));
        assert!(!is_local_or_private_addr("example.com:9108"));

        assert_eq!(
            effective_persistent_conns(1, "127.0.0.1:9108"),
            (1, Duration::ZERO)
        );
        assert_eq!(
            effective_persistent_conns(8, "127.0.0.1:9108"),
            (4, Duration::from_millis(50))
        );
        assert_eq!(
            effective_persistent_conns(4, "203.0.113.10:9108"),
            (2, Duration::from_secs(5))
        );
    }
}
