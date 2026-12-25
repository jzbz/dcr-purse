// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! OS-threaded StakeShuffle (CoinShuffle++ / DiceMix Light) mixing client
//! engine (`dcrd/mixing@v0.7.5/mixclient/client.go`, Spec 12 §5, ADR-0008,
//! ADR-0010, Phase 11 OQ1–OQ6).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, select};
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::{PrivateKey, PublicKey};
use dcroxide_mixing::{
    ChaCha20Prng, F, FieldInt, MIN_PEERS, MixBlockChain, PR_FLAG_CAN_SOLVE_ROOTS, PoolError,
    PoolMessage, SCRIPT_CLASS_P2PKH_V0, SEED_SIZE, add_vectors, coefficients, dc_mix,
    in_field_be_bytes, int_vectors_from_bytes, int_vectors_to_bytes, is_root, sign_message,
    sort_prs_for_session, sr_mix, sr_mix_pads, xor_vectors,
};
use dcroxide_wire::{
    MAX_MIX_PEERS, MsgMixCiphertexts, MsgMixConfirm, MsgMixDCNet, MsgMixFactoredPoly,
    MsgMixKeyExchange, MsgMixPairReq, MsgMixSecrets, MsgMixSlotReserve, MsgTx,
};
use purse_ctx::Ctx;
use purse_logging::SubsystemLogger;
use zeroize::{Zeroize, Zeroizing};

use crate::blame::{
    BlameOutcome, BlamePeerSnapshot, BlamedIdentities, TimeoutStage, has_sr_mix_dimensions,
    hex_bytes, log_session_debug, log_session_error, log_session_info, log_session_warn,
    verify_revealed_secrets,
};
use crate::coinjoin::{
    CoinJoin, CoinJoinError, CoinJoinSigner, MSIZE, const_time_slot_search, secrets_commitment,
    validate_merged_coinjoin_all_blamed,
};
use crate::keyagreement::{
    Kx, PqCiphertext, PqPublicKey, RevealedKeys, generate_secp256k1_from_reader,
};
use crate::limits::size_limit_prs;
use crate::pool::{MixPool, ReceiveKind};

/// Pairing version byte for mainnet, simnet, and regnet (`client.go:41`).
pub const PAIRING_VERSION: u8 = 3;
/// Pairing version byte for testnet3 (`client.go:42`).
pub const PAIRING_VERSION_TESTNET: u8 = 4;

const TIMEOUT_DURATION: Duration = Duration::from_secs(30);
const MAX_JITTER: Duration = Duration::from_secs(3);
const MSG_JITTER: Duration = Duration::from_millis(300);
const PEER_JITTER: Duration = Duration::from_millis(2_700);

const TIMEOUT_DURATION_TESTNET: Duration = Duration::from_secs(10);
const MAX_JITTER_TESTNET: Duration = Duration::from_secs(1);
const PEER_JITTER_TESTNET: Duration = Duration::from_millis(700);

const MSG_KE: u8 = 1 << 0;
const MSG_CT: u8 = 1 << 1;
const MSG_SR: u8 = 1 << 2;
const MSG_DC: u8 = 1 << 3;
const MSG_FP: u8 = 1 << 4;
const MSG_CM: u8 = 1 << 5;
const MSG_RS: u8 = 1 << 6;

/// Errors returned by [`Client::run`] and [`Client::dicemix`]
/// (`mixclient/errors.go`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// Not enough peers required to mix (`ErrTooFewPeers`).
    TooFewPeers,
    /// Unable to participate in reformed session referencing unknown PRs (`ErrUnknownPRs`).
    UnknownPRs,
    /// Mixing client is stopping (`ErrStopping`).
    Stopping,
    /// Submitted pair request expired before completing a mix.
    ExpiredPR {
        /// Pair request hash.
        pr_hash: Hash,
        /// Peer identity public key.
        identity: [u8; 33],
    },
    /// Submitted pair request was excluded by the mixpool observer after
    /// repeated session timeouts on one or more of its UTXOs.
    ExcludedPR {
        /// Pair request hash.
        pr_hash: Hash,
        /// Peer identity public key.
        identity: [u8; 33],
    },
    /// Context was canceled.
    Canceled,
    /// Local peer was removed during blame assignment (test-only disruption
    /// harness, mirroring Go's `testPeerBlamedError`).
    BlamedInTest([u8; 33]),
    /// Blame assignment failed.
    BlameFailed(String),
    /// Other protocol, signing, or wallet error.
    Other(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewPeers => f.write_str("not enough peers required to mix"),
            Self::UnknownPRs => {
                f.write_str("unable to participate in reformed session referencing unknown PRs")
            }
            Self::Stopping => f.write_str("mixing client is stopping"),
            Self::ExpiredPR { pr_hash, identity } => {
                write!(
                    f,
                    "mixing pair request {pr_hash} by {} expired",
                    hex_bytes(identity)
                )
            }
            Self::ExcludedPR { pr_hash, identity } => {
                write!(
                    f,
                    "mixing pair request {pr_hash} by {} excluded due to repeated session timeouts",
                    hex_bytes(identity)
                )
            }
            Self::Canceled => f.write_str("context canceled"),
            Self::BlamedInTest(_) => f.write_str("peer removed during blame assignment"),
            Self::BlameFailed(s) => write!(f, "blame failed: {s}"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for ClientError {}

/// Wallet backend callbacks required by [`Client`] (`mixclient/client.go:126-146`).
pub trait MixWallet: Send + Sync + 'static {
    /// Blockchain tip/params provider backing the wallet's [`MixPool`].
    type Chain: MixBlockChain + Send + Sync + 'static;

    /// Current best block height and hash.
    fn best_block(&self) -> (u32, Hash);

    /// Access to the wallet's mixing message pool (read/delete only; publishing
    /// goes through [`Self::submit_mix_message`]).
    fn mixpool(&self) -> &MixPool<Self::Chain>;

    /// Submit a mixing message to the wallet's mixpool and broadcast it to the
    /// network.
    fn submit_mix_message(&self, ctx: &Ctx, msg: &PoolMessage) -> Result<(), String>;

    /// Sign a single coinjoin transaction input.
    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String>;

    /// Record the completed coinjoin transaction in the wallet and publish it
    /// to the network.
    fn publish_transaction(&self, ctx: &Ctx, tx: &MsgTx) -> Result<(), String>;
}

struct WalletSigner<'a, W: MixWallet>(&'a W);

impl<W: MixWallet> CoinJoinSigner for WalletSigner<'_, W> {
    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String> {
        self.0.sign_input(tx, index, prev_script)
    }
}

/// Stage deadlines for a single session attempt (`mixclient/client.go:148-169`).
#[derive(Clone, Copy, Debug)]
pub struct StageDeadlines {
    /// Deadline to receive all KE messages (`begin + 1*T`).
    pub recv_ke: Instant,
    /// Deadline to receive all CT messages (`begin + 2*T`).
    pub recv_ct: Instant,
    /// Deadline to receive all SR messages (`begin + 3*T`).
    pub recv_sr: Instant,
    /// Deadline to receive all DC messages (`begin + 4*T`).
    pub recv_dc: Instant,
    /// Post-DC wait deadline for any RS disruption messages (`begin + 5*T`, Q2).
    pub recv_dcrs: Instant,
    /// Deadline to receive all CM messages (`begin + 6*T`).
    pub recv_cm: Instant,
}

fn add_instant(base: Instant, dur: Duration) -> Instant {
    base.checked_add(dur).unwrap_or(base)
}

/// Seconds between Go's zero time (`0001-01-01 00:00:00 UTC`) and the Unix
/// epoch (`1970-01-01 00:00:00 UTC`). Go's `time.Time.Truncate(d)` rounds down
/// relative to Go's zero time; matching it keeps epoch boundaries byte-exact
/// with Go for both real network epochs (`3m`, `10m`) and arbitrary test
/// `epoch_override` durations.
const GO_ZERO_TO_UNIX_SECS: u64 = 62_135_596_800;

fn go_truncate_unix_secs(unix_secs: u64, epoch_secs: u64) -> u64 {
    let abs = unix_secs.saturating_add(GO_ZERO_TO_UNIX_SECS);
    let rem = abs.checked_rem(epoch_secs).unwrap_or(0);
    unix_secs.saturating_sub(rem)
}

fn add_sys(base: SystemTime, dur: Duration) -> SystemTime {
    base.checked_add(dur).unwrap_or(base)
}

impl StageDeadlines {
    fn start_from_instant(begin: Instant, stage_timeout: Duration) -> Self {
        let mut t = begin;
        let mut add = || {
            t = add_instant(t, stage_timeout);
            t
        };
        Self {
            recv_ke: add(),
            recv_ct: add(),
            recv_sr: add(),
            recv_dc: add(),
            recv_dcrs: add(),
            recv_cm: add(),
        }
    }

    fn start_from_epoch_unix(epoch_unix: u64, stage_timeout: Duration) -> Self {
        let now_sys = SystemTime::now();
        let now_inst = Instant::now();
        let epoch_sys = add_sys(UNIX_EPOCH, Duration::from_secs(epoch_unix));
        let to_inst = |sys: SystemTime| -> Instant {
            match sys.duration_since(now_sys) {
                Ok(delta) => add_instant(now_inst, delta),
                Err(_) => now_inst,
            }
        };
        let mut t = epoch_sys;
        let mut add = || {
            t = add_sys(t, stage_timeout);
            to_inst(t)
        };
        Self {
            recv_ke: add(),
            recv_ct: add(),
            recv_sr: add(),
            recv_dc: add(),
            recv_dcrs: add(),
            recv_cm: add(),
        }
    }
}

/// Context passed into deterministic test hooks (`mixclient/testhooks.go`).
pub struct TestHookContext<'a> {
    /// Session ID of the active run.
    pub sid: [u8; 32],
    /// Run index within the paired session.
    pub run_idx: usize,
    /// Mutable stage deadlines (adjustable in `BeforeRun`, matching Go
    /// `client_test.go:274`).
    pub deadlines: &'a mut StageDeadlines,
    /// Local peer identity (present on per-peer hooks).
    pub peer_id: Option<[u8; 33]>,
    /// Local peer position `my_vk` (present on per-peer hooks).
    pub peer_vk: Option<u32>,
    /// Mutable CT message before signing/publishing (`BeforePeerCtPublish`).
    pub ct: Option<&'a mut MsgMixCiphertexts>,
    /// Mutable SR message before signing/publishing (`BeforePeerSrPublish`).
    pub sr: Option<&'a mut MsgMixSlotReserve>,
    /// Mutable DC message before signing/publishing (`BeforePeerDcPublish`).
    pub dc: Option<&'a mut MsgMixDCNet>,
    /// Mutable CM message before signing/publishing (`BeforePeerCmPublish`).
    pub cm: Option<&'a mut MsgMixConfirm>,
}

/// Callback type for deterministic test hooks.
pub type TestHookFn = Arc<dyn Fn(&mut TestHookContext<'_>) + Send + Sync>;

/// Injectable test hooks for deterministic epoch ticking, disruption
/// injection, and ADR-0010 non-solving FP-wait testing.
#[derive(Clone, Default)]
pub struct TestHooks {
    /// Channel signaled whenever the epoch ticker is waiting for a test tick.
    pub test_waiting: Option<Sender<()>>,
    /// Channel delivering simulated Unix epoch timestamps (seconds).
    pub test_tick: Option<Receiver<u64>>,
    /// Hook invoked before each `run` iteration.
    pub before_run: Option<TestHookFn>,
    /// Hook invoked on each local peer before publishing CT.
    pub before_ct: Option<TestHookFn>,
    /// Hook invoked on each local peer before publishing SR.
    pub before_sr: Option<TestHookFn>,
    /// Hook invoked on each local peer before publishing DC.
    pub before_dc: Option<TestHookFn>,
    /// Hook invoked on each local peer before publishing CM.
    pub before_cm: Option<TestHookFn>,
    /// Optional stage timeout override for fast deterministic tests.
    pub stage_timeout_override: Option<Duration>,
    /// Optional epoch duration override for deterministic tests so session
    /// context deadlines cannot collide with a wall-clock 3-minute boundary.
    pub epoch_override: Option<Duration>,
    /// Skip random peer/publish jitter sleeps in tests.
    pub zero_jitter: bool,
    /// Disable local root solving (`PRFlagCanSolveRoots = 0`) to exercise the
    /// non-solving FP wait path (ADR-0010 Open point 5).
    pub disable_solver: bool,
}

/// Delivered back to [`Client::dicemix`] upon successful session completion
/// (OQ4 (a): every local peer receives the fully signed merged transaction and
/// its own `mixed_indices`).
struct FinalCoinJoin {
    tx: MsgTx,
    mixed_indices: Vec<usize>,
}

/// Per-run mutable state for a peer (`client.go:173-204`).
struct PeerRunState {
    prng_seed: Zeroizing<[u8; SEED_SIZE]>,
    /// Exact ChaCha20 keystream byte offset immediately after `Kx::from_prng`
    /// so non-fresh reruns rewind cleanly before `encapsulate` (OQ2 `Q3`).
    kx_prng_offset: usize,
    kx: Option<Kx>,

    sr_msg: Vec<FieldInt>,
    dc_msg: Vec<[u8; MSIZE]>,

    ke: Option<MsgMixKeyExchange>,
    ct: Option<MsgMixCiphertexts>,
    sr: Option<MsgMixSlotReserve>,
    fp: Option<MsgMixFactoredPoly>,
    dc: Option<MsgMixDCNet>,
    cm: Option<MsgMixConfirm>,
    rs: Option<MsgMixSecrets>,

    my_vk: u32,
    my_start: u32,

    dc_pads: Vec<Vec<[u8; MSIZE]>>,

    triggered_blame: bool,
}

impl Default for PeerRunState {
    fn default() -> Self {
        Self {
            prng_seed: Zeroizing::new([0u8; SEED_SIZE]),
            kx_prng_offset: 0,
            kx: None,
            sr_msg: Vec::new(),
            dc_msg: Vec::new(),
            ke: None,
            ct: None,
            sr: None,
            fp: None,
            dc: None,
            cm: None,
            rs: None,
            my_vk: 0,
            my_start: 0,
            dc_pads: Vec::new(),
            triggered_blame: false,
        }
    }
}

impl Drop for PeerRunState {
    fn drop(&mut self) {
        let zero_field = FieldInt::from_be_bytes(&[0u8; 16]);
        self.sr_msg.fill(zero_field);
        for m in &mut self.dc_msg {
            m.zeroize();
        }
        for row in &mut self.dc_pads {
            for elem in row {
                elem.zeroize();
            }
        }
        if let Some(rs) = &mut self.rs {
            rs.seed.zeroize();
            for m in &mut rs.slot_reserve_msgs {
                m.zeroize();
            }
            for m in &mut rs.dc_net_msgs {
                m.zeroize();
            }
        }
    }
}

/// A participating peer (either local wallet request or remote peer).
struct Peer {
    jitter: Duration,
    res_tx: Option<Sender<Result<FinalCoinJoin, ClientError>>>,
    priv_key: Option<PrivateKey>,
    id: [u8; 33],
    pr: MsgMixPairReq,
    /// Per-run isolated coinjoin builder (OQ2 `Q14`).
    coinjoin: Option<CoinJoin>,
    /// Shared flag marking whether this local peer's secrets were revealed in
    /// any run since its last `gen_dicemix_keys` (OQ2 `Q6`).
    secrets_revealed: Arc<AtomicBool>,
    run: PeerRunState,
    remote: bool,
    ctx: Option<Ctx>,
}

impl Peer {
    fn new_remote(pr: MsgMixPairReq) -> Self {
        let id = pr.identity;
        Self {
            jitter: Duration::ZERO,
            res_tx: None,
            priv_key: None,
            id,
            pr,
            coinjoin: None,
            secrets_revealed: Arc::new(AtomicBool::new(false)),
            run: PeerRunState::default(),
            remote: true,
            ctx: None,
        }
    }

    fn is_remote_or_canceled(&self) -> bool {
        if self.remote {
            return true;
        }
        self.ctx.as_ref().is_some_and(Ctx::is_done)
    }

    fn send_res(&self, res: Result<FinalCoinJoin, ClientError>) {
        if let Some(tx) = &self.res_tx {
            // Bounded capacity 1: non-blocking try_send delivers at most once.
            let _ = tx.try_send(res);
        }
    }

    fn clone_local(&self, fresh_gen: bool) -> Self {
        debug_assert!(!self.remote, "clone_local called on remote peer");
        let mut run = PeerRunState::default();
        if !fresh_gen {
            run.prng_seed = Zeroizing::new(*self.run.prng_seed);
            run.kx_prng_offset = self.run.kx_prng_offset;
            if let Some(kx) = &self.run.kx {
                run.kx = Some(Kx {
                    ecdh_public_key: kx.ecdh_public_key,
                    ecdh_private_key: kx.ecdh_private_key.clone(),
                    pq_public_key: kx.pq_public_key.clone(),
                    pq_private_key: kx.pq_private_key.clone(),
                    pq_cleartexts: Vec::new(),
                });
            }
            run.sr_msg = self.run.sr_msg.clone();
            run.dc_msg = self.run.dc_msg.clone();
        }
        let mut cj_clone = self.coinjoin.as_ref().map(CoinJoin::clone_template);
        if !fresh_gen && let Some(cj) = cj_clone.as_mut() {
            cj.set_gen_scripts_from_msgs(&run.dc_msg);
        }
        // RV-017: When cloning for a reformed run (`fresh_gen = true`), give the
        // run its own `secrets_revealed` flag so its `gen_dicemix_keys()` call
        // cannot clear `secrets_revealed` on the Run 0 template still stored in
        // `ps.local_peers`.
        let secrets_revealed = if fresh_gen {
            Arc::new(AtomicBool::new(false))
        } else {
            Arc::clone(&self.secrets_revealed)
        };
        Self {
            jitter: self.jitter,
            res_tx: self.res_tx.clone(),
            priv_key: self.priv_key.clone(),
            id: self.id,
            pr: self.pr.clone(),
            coinjoin: cj_clone,
            secrets_revealed,
            run,
            remote: false,
            ctx: self.ctx.clone(),
        }
    }

    fn gen_dicemix_keys(&mut self) -> Result<(), ClientError> {
        self.run.ke = None;

        let mut seed = Zeroizing::new([0u8; SEED_SIZE]);
        os_random_fill(&mut *seed)?;
        let mut prng = ChaCha20Prng::new(&*seed, 0);
        let (kx, offset) = Kx::from_prng_counting(&mut prng)
            .map_err(|e| ClientError::Other(format!("NewKX: {e}")))?;

        let mcount = self.pr.message_count as usize;
        let mut sr_msg = Vec::with_capacity(mcount);
        for _ in 0..mcount {
            sr_msg.push(random_in_field()?);
        }

        let cj = self
            .coinjoin
            .as_mut()
            .ok_or_else(|| ClientError::Other("missing coinjoin on local peer".into()))?;
        let dc_msg = cj
            .generate()
            .map_err(|e| ClientError::Other(format!("coinjoin gen: {e}")))?;
        if dc_msg.len() != mcount {
            return Err(ClientError::Other(
                "gen returned wrong message count".into(),
            ));
        }

        self.run.prng_seed = seed;
        self.run.kx_prng_offset = offset;
        self.run.kx = Some(kx);
        self.run.sr_msg = sr_msg;
        self.run.dc_msg = dc_msg;
        self.secrets_revealed.store(false, Ordering::Release);
        Ok(())
    }

    fn msg_jitter(&self, zero_jitter: bool) -> Duration {
        if zero_jitter {
            return Duration::ZERO;
        }
        self.jitter.saturating_add(random_duration(MSG_JITTER))
    }

    fn sign_and_submit<W: MixWallet>(
        &self,
        wallet: &W,
        deadline: Instant,
        msg: &mut PoolMessage,
    ) -> Result<(), String> {
        let priv_key = self
            .priv_key
            .as_ref()
            .ok_or_else(|| "missing private key on local peer".to_string())?;
        sign_pool_message(msg, priv_key)?;
        let (ctx, _cancel) = Ctx::background().with_cancel();
        let _ = deadline;
        wallet.submit_mix_message(&ctx, msg)
    }
}

fn sign_pool_message(msg: &mut PoolMessage, priv_key: &PrivateKey) -> Result<(), String> {
    match msg {
        PoolMessage::PR(m) => sign_message(m, priv_key),
        PoolMessage::KE(m) => sign_message(m.as_mut(), priv_key),
        PoolMessage::CT(m) => sign_message(m, priv_key),
        PoolMessage::SR(m) => sign_message(m, priv_key),
        PoolMessage::DC(m) => sign_message(m, priv_key),
        PoolMessage::CM(m) => sign_message(m, priv_key),
        PoolMessage::FP(m) => sign_message(m, priv_key),
        PoolMessage::RS(m) => sign_message(m, priv_key),
    }
    .map_err(|e| e.to_string())
}

struct PendingPairing {
    local_peers: HashMap<[u8; 33], Peer>,
    pairing: Vec<u8>,
}

struct SessionRun {
    sid: [u8; 32],
    idx: usize,
    mtot: u32,
    fresh_gen: bool,
    local_peer_ids: HashSet<[u8; 33]>,
    prs: Vec<MsgMixPairReq>,
    kes: Vec<MsgMixKeyExchange>,
    peers: Vec<Peer>,
    mcounts: Vec<u32>,
    roots: Vec<FieldInt>,
    completed_tx_hash: Option<Hash>,
}

struct PairedSessions {
    local_peers: HashMap<[u8; 33], Peer>,
    peer_claims: HashMap<[u8; 33], u64>,
    pairing: Vec<u8>,
    runs: Vec<SessionRun>,
    epoch_unix: u64,
    deadlines: StageDeadlines,
    peer_agreement_run_idx: usize,
    peer_agreement: bool,
    done_pairing_called: bool,
}

struct SizeLimited {
    prs: Vec<MsgMixPairReq>,
    sid: [u8; 32],
}

struct AlternateSession {
    prs: Vec<MsgMixPairReq>,
    sid: [u8; 32],
    unresponsive: Vec<MsgMixPairReq>,
    err: Option<ClientError>,
}

enum RunOutcome {
    Completed {
        run_idx: usize,
        tx_hash: Hash,
    },
    OnlyKEsBroadcasted,
    Alternate(AlternateSession),
    SizeLimited(SizeLimited),
    TriggeredBlame {
        run_idx: usize,
    },
    SecretsRevealed {
        run_idx: usize,
    },
    Blamed {
        run_idx: usize,
        blamed: BlamedIdentities,
    },
    NoActiveLocalPeers,
    Error(ClientError),
}

struct SharedState {
    pending_pairings: HashMap<Vec<u8>, PendingPairing>,
    /// Tracks local peers currently owned by an active `pair_session` epoch
    /// along with a monotonic claim generation so excluded/re-queued peers can
    /// never race into concurrent epochs or overwrite regenerated keys.
    active_local_peers: HashMap<[u8; 33], u64>,
    next_claim_gen: u64,
    height: u32,
    warming_done: bool,
    logger: Option<SubsystemLogger>,
    test_hooks: TestHooks,
}

struct CounterWaitGroup {
    count: Mutex<usize>,
    cv: Condvar,
}

impl CounterWaitGroup {
    fn new() -> Self {
        Self {
            count: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn add(&self, n: usize) {
        let mut g = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *g = g.saturating_add(n);
    }

    fn done(&self) {
        let mut g = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *g = g.saturating_sub(1);
        if *g == 0 {
            self.cv.notify_all();
        }
    }

    fn wait(&self) {
        let mut g = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        while *g > 0 {
            g = self.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// StakeShuffle mixing client manager (`dcrd/mixing@v0.7.5/mixclient.Client`).
pub struct Client<W: MixWallet> {
    pr_flags: AtomicU8,
    stopping_flag: AtomicBool,
    stopping_tx: Mutex<Option<Sender<()>>>,
    stopping_rx: Receiver<()>,

    wallet: Arc<W>,
    state: Mutex<SharedState>,
    warming_cv: Condvar,

    pairing_wg: CounterWaitGroup,
    run_wg: CounterWaitGroup,

    epoch: Duration,
    stage_timeout: Duration,
    max_jitter: Duration,
    peer_jitter: Duration,
    pairing_version: u8,
}

impl<W: MixWallet> Client<W> {
    /// Create a new StakeShuffle mixing client manager (`mixclient.NewClient`).
    ///
    /// Always advertises [`PR_FLAG_CAN_SOLVE_ROOTS`] because `purse-mixsolver`
    /// solves slot-reservation roots in process (ADR-0010).
    #[must_use]
    pub fn new(wallet: Arc<W>) -> Arc<Self> {
        let (height, _) = wallet.best_block();
        let epoch = wallet.mixpool().epoch();

        // Quirk Q11 (client.go:428-436): 3-minute epoch detects testnet3.
        let (stage_timeout, pairing_version, max_jitter, peer_jitter) =
            if epoch == Duration::from_secs(3 * 60) {
                (
                    TIMEOUT_DURATION_TESTNET,
                    PAIRING_VERSION_TESTNET,
                    MAX_JITTER_TESTNET,
                    PEER_JITTER_TESTNET,
                )
            } else {
                (TIMEOUT_DURATION, PAIRING_VERSION, MAX_JITTER, PEER_JITTER)
            };

        let (stopping_tx, stopping_rx) = crossbeam_channel::bounded(0);

        Arc::new(Self {
            pr_flags: AtomicU8::new(PR_FLAG_CAN_SOLVE_ROOTS),
            stopping_flag: AtomicBool::new(false),
            stopping_tx: Mutex::new(Some(stopping_tx)),
            stopping_rx,
            wallet,
            state: Mutex::new(SharedState {
                pending_pairings: HashMap::new(),
                active_local_peers: HashMap::new(),
                next_claim_gen: 1,
                height,
                warming_done: false,
                logger: None,
                test_hooks: TestHooks::default(),
            }),
            warming_cv: Condvar::new(),
            pairing_wg: CounterWaitGroup::new(),
            run_wg: CounterWaitGroup::new(),
            epoch,
            stage_timeout,
            max_jitter,
            peer_jitter,
            pairing_version,
        })
    }

    /// Attach a `MIXC` subsystem logger.
    pub fn set_logger(&self, logger: SubsystemLogger) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.logger = Some(logger);
    }

    /// Install deterministic test hooks (epoch ticker override, disruption
    /// callbacks, ADR-0010 non-solving FP-wait toggle).
    pub fn set_test_hooks(&self, hooks: TestHooks) {
        let disable = hooks.disable_solver;
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.test_hooks = hooks;
        if disable {
            self.pr_flags.store(0, Ordering::Release);
        } else {
            self.pr_flags
                .store(PR_FLAG_CAN_SOLVE_ROOTS, Ordering::Release);
        }
    }

    fn logger(&self) -> Option<SubsystemLogger> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .logger
            .clone()
    }

    fn hooks(&self) -> TestHooks {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .test_hooks
            .clone()
    }

    fn effective_stage_timeout(&self) -> Duration {
        self.hooks()
            .stage_timeout_override
            .unwrap_or(self.stage_timeout)
    }

    fn effective_epoch(&self) -> Duration {
        self.hooks().epoch_override.unwrap_or(self.epoch)
    }

    fn log_debug(&self, msg: &str) {
        if let Some(l) = self.logger() {
            l.debug(msg);
        }
    }

    fn solves_roots(&self) -> bool {
        (self.pr_flags.load(Ordering::Acquire) & PR_FLAG_CAN_SOLVE_ROOTS) != 0
    }

    /// Record the latest block height for pool expiration at the next epoch
    /// tick (`mixclient.Client.ExpireMessages`, `client.go:1097-1106`).
    pub fn expire_messages(&self, height: u32) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.height = height;
    }

    fn stop(&self) {
        if !self.stopping_flag.swap(true, Ordering::AcqRel) {
            let mut g = self
                .stopping_tx
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Dropping the sender closes `stopping_rx` and wakes every select.
            let _ = g.take();
            self.warming_cv.notify_all();
        }
    }

    /// Run the mixing client manager until `ctx` is canceled (`Client.Run`,
    /// `client.go:486-522`, OQ6 (a)).
    ///
    /// On cancellation, stops forming new sessions immediately, waits for any
    /// in-progress sessions to finish, and delivers [`ClientError::Stopping`]
    /// to all remaining pending callers.
    pub fn run(self: &Arc<Self>, ctx: &Ctx) -> Result<(), ClientError> {
        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.warming_done = false;
        }

        let this = Arc::clone(self);
        ctx.after_func(move || {
            this.stop();
        });

        let res = self.epoch_ticker();

        // Wait for any in-progress sessions before signaling remaining callers.
        self.run_wg.wait();

        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for pending in st.pending_pairings.values() {
            for lp in pending.local_peers.values() {
                lp.send_res(Err(ClientError::Stopping));
            }
        }
        st.pending_pairings.clear();
        self.warming_cv.notify_all();

        res
    }

    /// Perform a mixing session for `cj` (`Client.Dicemix`, `client.go:1006-1092`).
    ///
    /// On `Ok(())`, `cj.tx()` holds the fully signed merged coinjoin
    /// transaction (OQ4 (a)) and `cj.mixed_indices()` holds this request's
    /// mixed output indices in `gen` order.
    pub fn dicemix(self: &Arc<Self>, ctx: &Ctx, cj: &mut CoinJoin) -> Result<(), ClientError> {
        // Wait for initial warming to finish or context/client stop.
        self.wait_warming(ctx)?;

        let mut os_rng = OsRandomReader;
        let (pub_key, priv_key) = generate_secp256k1_from_reader(&mut os_rng)
            .map_err(|e| ClientError::Other(format!("generate secp256k1 key: {e}")))?;
        let id = pub_key.serialize_compressed();

        let hooks = self.hooks();
        let jitter = if hooks.zero_jitter {
            Duration::ZERO
        } else {
            random_duration(self.peer_jitter)
        };

        let (res_tx, res_rx) = crossbeam_channel::bounded(1);

        let mut peer = Peer {
            jitter,
            res_tx: Some(res_tx),
            priv_key: Some(priv_key),
            id,
            pr: MsgMixPairReq {
                signature: [0u8; 64],
                identity: id,
                expiry: cj.pr_expiry(),
                mix_amount: cj.mix_value(),
                script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
                tx_version: cj.tx().version,
                lock_time: cj.tx().lock_time,
                message_count: cj.mcount(),
                input_value: cj.input_value(),
                utxos: cj.pr_utxos().to_vec(),
                change: cj.change().cloned(),
                flags: self.pr_flags.load(Ordering::Acquire),
                pairing_flags: self.pairing_version,
            },
            coinjoin: Some(cj.clone_template()),
            secrets_revealed: Arc::new(AtomicBool::new(false)),
            run: PeerRunState::default(),
            remote: false,
            ctx: Some(ctx.clone()),
        };

        // PR broadcast delay (skipped when test_tick is active).
        self.pr_delay(ctx, &peer, &hooks)?;

        // Refresh flags after pr_delay, sign PR, compute pairing ID.
        peer.pr.flags = self.pr_flags.load(Ordering::Acquire);
        let priv_ref = peer.priv_key.as_ref().expect("local peer has priv_key");
        sign_message(&mut peer.pr, priv_ref)
            .map_err(|e| ClientError::Other(format!("sign PR: {e}")))?;
        let pr_hash = peer
            .pr
            .mix_hash()
            .map_err(|e| ClientError::Other(format!("hash PR: {e}")))?;
        let pairing_id = peer.pr.pairing();

        peer.gen_dicemix_keys()?;

        self.log_debug(&format!(
            "Created local peer id={} PR={pr_hash}",
            hex_bytes(&peer.id)
        ));

        let pr_to_submit = peer.pr.clone();
        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if self.stopping_flag.load(Ordering::Acquire) {
                return Err(ClientError::Stopping);
            }
            let pending = st
                .pending_pairings
                .entry(pairing_id.clone())
                .or_insert_with(|| PendingPairing {
                    local_peers: HashMap::new(),
                    pairing: pairing_id.clone(),
                });
            pending.local_peers.insert(id, peer);
        }

        if let Err(e) = self
            .wallet
            .submit_mix_message(ctx, &PoolMessage::PR(pr_to_submit))
        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pending) = st.pending_pairings.get_mut(&pairing_id) {
                pending.local_peers.remove(&id);
                if pending.local_peers.is_empty() {
                    st.pending_pairings.remove(&pairing_id);
                }
            }
            return Err(ClientError::Other(e));
        }

        // Wait for session completion or caller cancellation.
        let outcome = if let Some(done_rx) = ctx.done_rx() {
            select! {
                recv(res_rx) -> msg => match msg {
                    Ok(r) => r,
                    Err(_) => Err(ClientError::Stopping),
                },
                recv(done_rx) -> _ => {
                    let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    if !st.active_local_peers.contains_key(&id)
                        && let Some(pending) = st.pending_pairings.get_mut(&pairing_id)
                    {
                        pending.local_peers.remove(&id);
                        if pending.local_peers.is_empty() {
                            st.pending_pairings.remove(&pairing_id);
                        }
                    }
                    Err(ClientError::Canceled)
                }
            }
        } else {
            res_rx.recv().unwrap_or(Err(ClientError::Stopping))
        };

        match outcome {
            Ok(final_cj) => {
                cj.set_final_tx(final_cj.tx);
                cj.set_mixed_indices(final_cj.mixed_indices);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn wait_warming(&self, ctx: &Ctx) -> Result<(), ClientError> {
        let (wait_ctx, wait_cancel) = ctx.with_cancel();
        let active = Arc::new(AtomicBool::new(true));
        let active_cb = Arc::clone(&active);
        let state_ptr = Arc::new(AtomicBool::new(false));
        let _ = state_ptr;
        // Register wake via `stopping_rx` or periodic fallback; wait_warming
        // uses a short timed wait if ctx has a cancel handle so cancellation
        // wakes promptly without needing Self: 'static inside the closure.
        let _ = (wait_ctx, wait_cancel, active_cb);

        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if st.warming_done {
                return Ok(());
            }
            if ctx.is_done() {
                return Err(ClientError::Canceled);
            }
            if self.stopping_flag.load(Ordering::Acquire) {
                return Err(ClientError::Stopping);
            }
            let (g, _) = self
                .warming_cv
                .wait_timeout(st, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner);
            st = g;
        }
    }

    fn pr_delay(&self, ctx: &Ctx, p: &Peer, hooks: &TestHooks) -> Result<(), ClientError> {
        if hooks.test_tick.is_some() {
            return Ok(());
        }
        let (base_wait, span) = compute_pr_delay_window(
            SystemTime::now(),
            self.effective_epoch(),
            self.stage_timeout,
            self.max_jitter,
        );
        let wait = base_wait
            .saturating_add(p.msg_jitter(hooks.zero_jitter))
            .saturating_add(random_duration(span));

        sleep_with_ctx(ctx, wait)
    }

    fn wait_for_epoch(&self) -> Result<u64, ClientError> {
        let epoch = self.effective_epoch();
        let epoch_secs = epoch.as_secs().max(1);
        let now_sys = SystemTime::now();
        let now_unix = now_sys
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let next_epoch_unix =
            go_truncate_unix_secs(now_unix, epoch_secs).saturating_add(epoch_secs);
        let next_epoch_sys = add_sys(UNIX_EPOCH, Duration::from_secs(next_epoch_unix));
        let duration = next_epoch_sys
            .duration_since(now_sys)
            .unwrap_or(Duration::ZERO);

        let hooks = self.hooks();
        if let (Some(waiting_tx), Some(tick_rx)) = (hooks.test_waiting, hooks.test_tick) {
            select! {
                recv(self.stopping_rx) -> _ => {
                    self.run_wg.wait();
                    return Err(ClientError::Stopping);
                }
                send(waiting_tx, ()) -> res => {
                    if res.is_err() {
                        return Err(ClientError::Stopping);
                    }
                }
            }
            select! {
                recv(self.stopping_rx) -> _ => {
                    self.run_wg.wait();
                    return Err(ClientError::Stopping);
                }
                recv(tick_rx) -> msg => {
                    let raw = msg.map_err(|_| ClientError::Stopping)?;
                    let truncated = go_truncate_unix_secs(raw, epoch_secs);
                    return Ok(truncated);
                }
            }
        }

        let timer = crossbeam_channel::after(duration);
        select! {
            recv(self.stopping_rx) -> _ => {
                self.run_wg.wait();
                Err(ClientError::Stopping)
            }
            recv(timer) -> _ => Ok(next_epoch_unix),
        }
    }

    fn wait_warming_delay(&self) -> Result<(), ClientError> {
        let hooks = self.hooks();
        if let (Some(waiting_tx), Some(tick_rx)) = (hooks.test_waiting, hooks.test_tick) {
            select! {
                recv(self.stopping_rx) -> _ => return Err(ClientError::Stopping),
                send(waiting_tx, ()) -> res => {
                    if res.is_err() {
                        return Err(ClientError::Stopping);
                    }
                }
            }
            select! {
                recv(self.stopping_rx) -> _ => return Err(ClientError::Stopping),
                recv(tick_rx) -> res => {
                    res.map_err(|_| ClientError::Stopping)?;
                    return Ok(());
                }
            }
        }

        let wait = self
            .effective_stage_timeout()
            .saturating_add(Duration::from_secs(2));
        let timer = crossbeam_channel::after(wait);
        select! {
            recv(self.stopping_rx) -> _ => Err(ClientError::Stopping),
            recv(timer) -> _ => Ok(()),
        }
    }

    fn remove_unresponsive_during_epoch(&self, prs: &[MsgMixPairReq], prev_epoch: u64) {
        let mut by_pairing: HashMap<Vec<u8>, Vec<MsgMixPairReq>> = HashMap::new();
        for pr in prs {
            by_pairing.entry(pr.pairing()).or_default().push(pr.clone());
        }
        let mp = self.wallet.mixpool();
        for (pairing, group) in by_pairing {
            let kes = mp.receive_kes_by_pairing(&pairing, prev_epoch);
            if (kes.len() as u32) < MIN_PEERS {
                continue;
            }
            mp.remove_unresponsive_during_epoch(&group, prev_epoch);
        }
    }

    fn expire_messages_locked(&self, st: &mut SharedState) {
        let mp = self.wallet.mixpool();
        mp.expire_messages(st.height);

        let mut empty_pairings = Vec::new();
        for (pair_id, pending) in &mut st.pending_pairings {
            let mut expired_ids = Vec::new();
            for (&id, peer) in &pending.local_peers {
                let Ok(pr_hash) = peer.pr.mix_hash() else {
                    continue;
                };
                if !mp.have_message(&pr_hash) {
                    expired_ids.push((id, pr_hash));
                }
            }
            for (id, pr_hash) in expired_ids {
                if let Some(peer) = pending.local_peers.remove(&id) {
                    peer.send_res(Err(ClientError::ExpiredPR {
                        pr_hash,
                        identity: id,
                    }));
                }
            }
            if pending.local_peers.is_empty() {
                empty_pairings.push(pair_id.clone());
            }
        }
        for pair_id in empty_pairings {
            st.pending_pairings.remove(&pair_id);
        }
    }

    fn epoch_ticker(self: &Arc<Self>) -> Result<(), ClientError> {
        let prev_prs = self.wallet.mixpool().mix_prs();

        let first_epoch = self.wait_for_epoch()?;
        self.wait_warming_delay()?;

        {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            self.remove_unresponsive_during_epoch(&prev_prs, first_epoch);
            st.warming_done = true;
            self.warming_cv.notify_all();
        }

        let mut prev_epoch = first_epoch;

        loop {
            let epoch = self.wait_for_epoch()?;
            self.log_debug("Epoch tick");

            if let Err(e) = self.wallet.mixpool().check_prev_epoch(prev_epoch) {
                return Err(ClientError::Other(format!("check_prev_epoch: {e}")));
            }
            prev_epoch = epoch;

            // Wait for any previous pairSession calls to finish forming before
            // starting the next epoch's sessions.
            self.pairing_wg.wait();

            let mut to_spawn: Vec<(PairedSessions, Vec<MsgMixPairReq>)> = Vec::new();
            {
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let mp = self.wallet.mixpool();
                // Quirk Q34 (client.go:937).
                mp.remove_confirmed_sessions();
                self.expire_messages_locked(&mut st);

                let stage_timeout = st
                    .test_hooks
                    .stage_timeout_override
                    .unwrap_or(self.stage_timeout);
                let logger_opt = st.logger.clone();

                let pairing_keys: Vec<Vec<u8>> = st.pending_pairings.keys().cloned().collect();
                for pairing_key in pairing_keys {
                    let Some(pending_pairing) = st
                        .pending_pairings
                        .get(&pairing_key)
                        .map(|p| p.pairing.clone())
                    else {
                        continue;
                    };
                    let compatible = mp.compatible_prs(&pending_pairing);
                    let compatible_ids: HashSet<[u8; 33]> =
                        compatible.iter().map(|p| p.identity).collect();
                    let mut prs = mp.exclude_prs(&compatible);
                    let prs_ids: HashSet<[u8; 33]> = prs.iter().map(|p| p.identity).collect();

                    let mut canceled_ids = Vec::new();
                    let mut excluded_ids = Vec::new();
                    let mut candidates: Vec<([u8; 33], Peer)> = Vec::new();
                    if let Some(pending) = st.pending_pairings.get(&pairing_key) {
                        for (&id, peer) in &pending.local_peers {
                            if st.active_local_peers.contains_key(&id) {
                                continue;
                            }
                            if peer.is_remote_or_canceled() {
                                canceled_ids.push(id);
                                continue;
                            }
                            if prs_ids.contains(&id) {
                                let must_regen = peer.secrets_revealed.load(Ordering::Acquire);
                                let mut cloned = peer.clone_local(must_regen);
                                if must_regen && let Err(e) = cloned.gen_dicemix_keys() {
                                    cloned.send_res(Err(e));
                                    continue;
                                }
                                candidates.push((id, cloned));
                            } else if compatible_ids.contains(&id)
                                && let Ok(pr_hash) = peer.pr.mix_hash()
                            {
                                excluded_ids.push((id, pr_hash));
                            }
                        }
                    }

                    if (!canceled_ids.is_empty() || !excluded_ids.is_empty())
                        && let Some(pending) = st.pending_pairings.get_mut(&pairing_key)
                    {
                        for id in canceled_ids {
                            pending.local_peers.remove(&id);
                        }
                        for (id, pr_hash) in excluded_ids {
                            if let Some(peer) = pending.local_peers.remove(&id) {
                                if let Some(l) = &logger_opt {
                                    l.warn(&format!(
                                        "Local PR {pr_hash} (id={}) excluded from StakeShuffle++ pairing due to repeated session timeout strikes on its inputs",
                                        hex_bytes(&id)
                                    ));
                                }
                                peer.send_res(Err(ClientError::ExcludedPR {
                                    pr_hash,
                                    identity: id,
                                }));
                            }
                        }
                        if pending.local_peers.is_empty() {
                            st.pending_pairings.remove(&pairing_key);
                        }
                    }

                    if candidates.is_empty() {
                        continue;
                    }

                    let mut local_peers = HashMap::with_capacity(candidates.len());
                    let mut peer_claims = HashMap::with_capacity(candidates.len());
                    for (id, peer) in candidates {
                        let gen_id = st.next_claim_gen;
                        st.next_claim_gen = st.next_claim_gen.wrapping_add(1).max(1);
                        st.active_local_peers.insert(id, gen_id);
                        peer_claims.insert(id, gen_id);
                        local_peers.insert(id, peer);
                    }

                    if let Some(l) = &logger_opt {
                        l.info(&format!(
                            "Have {} compatible/{} local PRs waiting for pairing {}",
                            prs.len(),
                            local_peers.len(),
                            hex_bytes(&pairing_key)
                        ));
                    }

                    // Cap initial PR set to wire MaxMixPeers (512), keeping local
                    // peers first (client.go:975-988).
                    if prs.len() > MAX_MIX_PEERS as usize {
                        let mut kept = Vec::with_capacity(prs.len());
                        for lp in local_peers.values() {
                            kept.push(lp.pr.clone());
                        }
                        for pr in prs {
                            if !local_peers.contains_key(&pr.identity) {
                                kept.push(pr);
                            }
                        }
                        kept.truncate(MAX_MIX_PEERS as usize);
                        prs = kept;
                    }

                    self.pairing_wg.add(1);
                    self.run_wg.add(1);
                    let ps = PairedSessions {
                        local_peers,
                        peer_claims,
                        pairing: pairing_key,
                        runs: Vec::new(),
                        epoch_unix: epoch,
                        deadlines: StageDeadlines::start_from_epoch_unix(epoch, stage_timeout),
                        peer_agreement_run_idx: 0,
                        peer_agreement: false,
                        done_pairing_called: false,
                    };
                    to_spawn.push((ps, prs));
                }
            }

            for (ps, prs) in to_spawn {
                let this = Arc::clone(self);
                let claims_on_err = ps.peer_claims.clone();
                if let Err(err) = thread::Builder::new()
                    .name("mix-pair-session".into())
                    .spawn(move || {
                        this.pair_session(ps, prs, epoch);
                        this.run_wg.done();
                    })
                {
                    // RV-019: avoid permanently deadlocking `pairing_wg`/`run_wg`
                    // if OS thread creation fails, and release peer claims.
                    {
                        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                        for (id, gen_id) in claims_on_err {
                            if st.active_local_peers.get(&id) == Some(&gen_id) {
                                st.active_local_peers.remove(&id);
                            }
                        }
                    }
                    self.pairing_wg.done();
                    self.run_wg.done();
                    if let Some(l) = self.logger() {
                        l.error(&format!("mix-pair-session spawn failed: {err}"));
                    }
                }
            }
        }
    }

    fn done_pairing(&self, ps: &mut PairedSessions) {
        if !ps.done_pairing_called {
            ps.done_pairing_called = true;
            self.pairing_wg.done();
        }
    }

    fn pair_session(
        self: &Arc<Self>,
        mut ps: PairedSessions,
        mut prs: Vec<MsgMixPairReq>,
        epoch_unix: u64,
    ) {
        let stage_timeout = self.effective_stage_timeout();
        let epoch = self.effective_epoch();
        let epoch_secs = epoch.as_secs().max(1);
        let next_epoch_sys = add_sys(
            UNIX_EPOCH,
            Duration::from_secs(epoch_unix.saturating_add(epoch_secs)),
        );
        let now_sys = SystemTime::now();
        // When driven by a deterministic simulated `test_tick` channel, grant
        // the full `epoch_secs` budget rather than subtracting `SystemTime::now()`
        // from the truncated wall-clock `next_epoch_sys` (which otherwise
        // shrinks `session_budget` to `< stage_timeout` whenever a test runs
        // near a 3-minute wall-clock boundary and aborts reruns mid-session).
        let session_budget = if self.hooks().test_tick.is_some() {
            Duration::from_secs(epoch_secs)
        } else {
            next_epoch_sys
                .duration_since(now_sys)
                .unwrap_or(Duration::from_secs(epoch_secs))
        };
        let (ses_ctx, _ses_cancel) = Ctx::background().with_cancel();
        let ses_deadline = add_instant(Instant::now(), session_budget);

        struct MixedSessionInfo {
            run_idx: usize,
            sid: [u8; 32],
            tx_hash: Hash,
            mixed_ids: Vec<[u8; 33]>,
        }
        let mut mixed_session: Option<MixedSessionInfo> = None;
        let mut unresponsive: Vec<MsgMixPairReq> = Vec::new();
        let mut altses_counts: HashMap<[u8; 32], usize> = HashMap::new();

        ps.epoch_unix = epoch_unix;
        ps.deadlines = StageDeadlines::start_from_epoch_unix(epoch_unix, stage_timeout);

        let sid = sort_prs_for_session(&mut prs, epoch_unix);
        ps.runs.push(SessionRun {
            sid,
            idx: 0,
            mtot: 0,
            fresh_gen: false,
            local_peer_ids: HashSet::new(),
            prs,
            kes: Vec::new(),
            peers: Vec::new(),
            mcounts: Vec::new(),
            roots: Vec::new(),
            completed_tx_hash: None,
        });
        let mut init_latest_run = true;

        let logger = self.logger();

        loop {
            if Instant::now() >= ses_deadline {
                break;
            }

            if init_latest_run {
                let run_idx = ps.runs.len().saturating_sub(1);
                let fresh_gen = ps.runs[run_idx].fresh_gen;
                let run_prs = ps.runs[run_idx].prs.clone();
                let mut local_peer_ids = HashSet::new();
                let mut peers = Vec::with_capacity(run_prs.len());
                let mut mcounts = Vec::with_capacity(run_prs.len());
                let mut m: u32 = 0;

                for (i, pr) in run_prs.iter().enumerate() {
                    let prev_local: Option<&Peer> = if run_idx == 0 {
                        ps.local_peers.get(&pr.identity)
                    } else {
                        ps.runs[run_idx.saturating_sub(1)]
                            .peers
                            .iter()
                            .find(|p| !p.remote && p.id == pr.identity)
                    };
                    let mut p = match prev_local {
                        Some(lp) => {
                            local_peer_ids.insert(lp.id);
                            lp.clone_local(fresh_gen)
                        }
                        None => Peer::new_remote(pr.clone()),
                    };
                    p.run.my_vk = i as u32;
                    p.run.my_start = m;
                    mcounts.push(pr.message_count);
                    m = m.saturating_add(pr.message_count);
                    peers.push(p);
                }

                let run = &mut ps.runs[run_idx];
                run.idx = run_idx;
                run.local_peer_ids = local_peer_ids;
                run.peers = peers;
                run.mcounts = mcounts;
                run.mtot = m;

                log_session_debug(
                    logger.as_ref(),
                    &run.sid,
                    run.idx,
                    &format!(
                        "created session for pairid={} from {} total {} local PRs",
                        hex_bytes(&ps.pairing),
                        run.prs.len(),
                        run.local_peer_ids.len()
                    ),
                );

                if run.local_peer_ids.is_empty() {
                    log_session_debug(
                        logger.as_ref(),
                        &run.sid,
                        run.idx,
                        "no more active local peers",
                    );
                    break;
                }
                init_latest_run = false;
            }

            // Invoke test hook `before_run` if installed.
            {
                let hooks = self.hooks();
                if let Some(hook) = hooks.before_run {
                    let run_idx = ps.runs.len().saturating_sub(1);
                    let sid = ps.runs[run_idx].sid;
                    let mut hctx = TestHookContext {
                        sid,
                        run_idx,
                        deadlines: &mut ps.deadlines,
                        peer_id: None,
                        peer_vk: None,
                        ct: None,
                        sr: None,
                        dc: None,
                        cm: None,
                    };
                    hook(&mut hctx);
                }
            }

            let outcome = self.run_session(&ses_ctx, &mut ps);

            let mut rerun: Option<SessionRun> = None;
            let mut require_peer_agreement = false;
            let mut blamed_opt: Option<(usize, BlamedIdentities, bool)> = None;

            match outcome {
                RunOutcome::Completed { run_idx, tx_hash } => {
                    let run = &ps.runs[run_idx];
                    let mixed_ids = run.prs.iter().map(|p| p.identity).collect();
                    mixed_session = Some(MixedSessionInfo {
                        run_idx,
                        sid: run.sid,
                        tx_hash,
                        mixed_ids,
                    });
                    break;
                }
                RunOutcome::OnlyKEsBroadcasted | RunOutcome::NoActiveLocalPeers => {
                    break;
                }
                RunOutcome::Error(e) => {
                    let r = ps.runs.last().expect("runs non-empty");
                    log_session_error(logger.as_ref(), &r.sid, r.idx, &format!("Run error: {e}"));
                    break;
                }
                RunOutcome::Alternate(altses) => {
                    let r = ps.runs.last().expect("runs non-empty");
                    if let Some(err) = &altses.err {
                        log_session_warn(
                            logger.as_ref(),
                            &r.sid,
                            r.idx,
                            &format!("Unable to recreate session: {err}"),
                        );
                    } else if r.sid != altses.sid {
                        log_session_info(
                            logger.as_ref(),
                            &r.sid,
                            r.idx,
                            &format!(
                                "Recreating as session {} (pairid={})",
                                hex_bytes(&altses.sid),
                                hex_bytes(&ps.pairing)
                            ),
                        );
                        unresponsive.extend(altses.unresponsive);
                    } else {
                        log_session_debug(
                            logger.as_ref(),
                            &r.sid,
                            r.idx,
                            &format!(
                                "Alternate session matches current run (pairid={})",
                                hex_bytes(&ps.pairing)
                            ),
                        );
                        ps.peer_agreement = true;
                        ps.peer_agreement_run_idx = r.idx;
                    }

                    let count = altses_counts.entry(altses.sid).or_insert(0);
                    *count = count.saturating_add(1);
                    if *count > 2 {
                        log_session_warn(
                            logger.as_ref(),
                            &r.sid,
                            r.idx,
                            "Aborting alternate session forming",
                        );
                        break;
                    }
                    if altses.err.is_some() {
                        ps.deadlines =
                            StageDeadlines::start_from_instant(Instant::now(), stage_timeout);
                        continue;
                    }
                    rerun = Some(SessionRun {
                        sid: altses.sid,
                        idx: 0,
                        mtot: 0,
                        fresh_gen: false,
                        local_peer_ids: HashSet::new(),
                        prs: altses.prs,
                        kes: Vec::new(),
                        peers: Vec::new(),
                        mcounts: Vec::new(),
                        roots: Vec::new(),
                        completed_tx_hash: None,
                    });
                }
                RunOutcome::SizeLimited(sl) => {
                    let r = ps.runs.last().expect("runs non-empty");
                    if (sl.prs.len() as u32) < MIN_PEERS {
                        log_session_warn(
                            logger.as_ref(),
                            &r.sid,
                            r.idx,
                            "Aborting session with too few remaining peers",
                        );
                        break;
                    }
                    log_session_info(
                        logger.as_ref(),
                        &r.sid,
                        r.idx,
                        &format!(
                            "Recreating as session {} due to exceeded mixing limits (pairid={})",
                            hex_bytes(&sl.sid),
                            hex_bytes(&ps.pairing)
                        ),
                    );
                    rerun = Some(SessionRun {
                        sid: sl.sid,
                        idx: 0,
                        mtot: 0,
                        fresh_gen: false,
                        local_peer_ids: HashSet::new(),
                        prs: sl.prs,
                        kes: Vec::new(),
                        peers: Vec::new(),
                        mcounts: Vec::new(),
                        roots: Vec::new(),
                        completed_tx_hash: None,
                    });
                    require_peer_agreement = true;
                }
                RunOutcome::TriggeredBlame { run_idx }
                | RunOutcome::SecretsRevealed { run_idx } => {
                    // Mark secrets_revealed on every local peer in this run (OQ2 Q6).
                    for p in &ps.runs[run_idx].peers {
                        if !p.remote {
                            p.secrets_revealed.store(true, Ordering::Release);
                        }
                    }
                    match self.blame(&ses_ctx, &mut ps.runs[run_idx]) {
                        Ok(blamed) => {
                            blamed_opt = Some((run_idx, blamed, true));
                            require_peer_agreement = true;
                        }
                        Err(e) => {
                            let r = &ps.runs[run_idx];
                            log_session_warn(
                                logger.as_ref(),
                                &r.sid,
                                r.idx,
                                &format!("Aborting session for failed blame assignment: {e}"),
                            );
                            break;
                        }
                    }
                }
                RunOutcome::Blamed { run_idx, blamed } => {
                    blamed_opt = Some((run_idx, blamed, false));
                    require_peer_agreement = true;
                }
            }

            if let Some((run_idx, blamed, revealed_this_run)) = blamed_opt {
                let r = &ps.runs[run_idx];
                log_session_warn(
                    logger.as_ref(),
                    &r.sid,
                    r.idx,
                    &format!("Identified {} {blamed}", blamed.len()),
                );
                // Quirk Q28: subtract raw `blamed.len()`.
                if r.prs.len().saturating_sub(blamed.len()) < MIN_PEERS as usize {
                    log_session_warn(
                        logger.as_ref(),
                        &r.sid,
                        r.idx,
                        "Aborting session with too few remaining peers",
                    );
                    break;
                }
                rerun = Some(exclude_blamed(r, epoch_unix, &blamed, revealed_this_run));
                require_peer_agreement = true;
            }

            if let Some(next_run) = rerun {
                let last_idx = ps.runs.len().saturating_sub(1);
                if ps.runs[last_idx].sid == next_run.sid {
                    let r = &ps.runs[last_idx];
                    log_session_debug(
                        logger.as_ref(),
                        &r.sid,
                        r.idx,
                        "recreated session matches previous try; not creating new run states",
                    );
                    if ps.peer_agreement_run_idx >= ps.runs.len() {
                        ps.peer_agreement_run_idx = last_idx;
                    }
                } else {
                    // Release per-run DC pads from superseded runs so retries
                    // never accumulate pads across reruns.
                    for p in &mut ps.runs[last_idx].peers {
                        for row in &mut p.run.dc_pads {
                            for elem in row {
                                elem.zeroize();
                            }
                        }
                        p.run.dc_pads.clear();
                    }
                    ps.runs.push(next_run);
                    init_latest_run = true;
                }
                ps.deadlines = StageDeadlines::start_from_instant(Instant::now(), stage_timeout);
                if require_peer_agreement {
                    ps.peer_agreement_run_idx = ps.runs.len().saturating_sub(1);
                }
                continue;
            }

            break;
        }

        // Cleanup mirroring Go's deferred function in pairSession (client.go:1149-1203).
        self.done_pairing(&mut ps);
        self.remove_unresponsive_during_epoch(&unresponsive, epoch_unix);

        if let Some(MixedSessionInfo {
            run_idx,
            sid,
            tx_hash,
            mixed_ids,
        }) = mixed_session
        {
            for id in mixed_ids {
                ps.local_peers.remove(&id);
            }
            let this = Arc::clone(self);
            let hooks = self.hooks();
            let remove_delay = if hooks.zero_jitter {
                Duration::from_millis(50)
            } else {
                Duration::from_secs(10)
            };
            if let Err(err) = thread::Builder::new()
                .name("mix-remove-session".into())
                .spawn(move || {
                    let timer = crossbeam_channel::after(remove_delay);
                    select! {
                        recv(this.stopping_rx) -> _ => {}
                        recv(timer) -> _ => {}
                    }
                    log_session_debug(
                        this.logger().as_ref(),
                        &sid,
                        run_idx,
                        &format!("removing mixed session completed with transaction {tx_hash}"),
                    );
                    this.wallet.mixpool().remove_session(sid);
                })
            {
                if let Some(l) = self.logger() {
                    l.warn(&format!(
                        "mix-remove-session spawn failed ({err}); removing session {} inline",
                        hex_bytes(&sid)
                    ));
                }
                self.wallet.mixpool().remove_session(sid);
            }
        }

        if ps.local_peers.is_empty() {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            for (id, gen_id) in ps.peer_claims.drain() {
                if st.active_local_peers.get(&id) == Some(&gen_id) {
                    st.active_local_peers.remove(&id);
                }
            }
            return;
        }

        // Re-queue remaining unmixed local peers into pending_pairings while
        // holding their `active_local_peers` claim tokens so no concurrent
        // epoch can race with regeneration or re-insertion.
        // OQ2 Q6: regenerate fresh keys for any peer whose secrets were revealed
        // in ANY run of this pairing attempt!
        let mp = self.wallet.mixpool();
        let mut add_pending = Vec::with_capacity(ps.local_peers.len());
        for (_, p) in ps.local_peers {
            let Ok(pr_hash) = p.pr.mix_hash() else {
                continue;
            };
            if !mp.have_message(&pr_hash) {
                if let Some(l) = &logger {
                    l.warn(&format!("Local PR {pr_hash} expired while waiting to pair"));
                }
                p.send_res(Err(ClientError::ExpiredPR {
                    pr_hash,
                    identity: p.id,
                }));
                continue;
            }
            let must_regen = p.secrets_revealed.load(Ordering::Acquire);
            let mut p2 = p.clone_local(must_regen);
            if must_regen && let Err(e) = p2.gen_dicemix_keys() {
                p2.send_res(Err(e));
                continue;
            }
            add_pending.push(p2);
        }

        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut owned_claims: HashSet<[u8; 33]> = HashSet::with_capacity(ps.peer_claims.len());
        for (id, gen_id) in ps.peer_claims.drain() {
            if st.active_local_peers.get(&id) == Some(&gen_id) {
                st.active_local_peers.remove(&id);
                owned_claims.insert(id);
            }
        }
        let mut to_insert = Vec::with_capacity(add_pending.len());
        for mut p in add_pending {
            if !owned_claims.contains(&p.id) {
                continue;
            }
            if p.secrets_revealed.load(Ordering::Acquire) {
                p = p.clone_local(true);
                if let Err(e) = p.gen_dicemix_keys() {
                    p.send_res(Err(e));
                    continue;
                }
            }
            if let Ok(pr_hash) = p.pr.mix_hash() {
                if mp.have_message(&pr_hash) {
                    to_insert.push(p);
                } else {
                    if let Some(l) = &logger {
                        l.warn(&format!(
                            "Local PR {pr_hash} expired before re-queueing for next epoch"
                        ));
                    }
                    p.send_res(Err(ClientError::ExpiredPR {
                        pr_hash,
                        identity: p.id,
                    }));
                }
            }
        }
        if !to_insert.is_empty() {
            let pending = st
                .pending_pairings
                .entry(ps.pairing.clone())
                .or_insert_with(|| PendingPairing {
                    local_peers: HashMap::new(),
                    pairing: ps.pairing.clone(),
                });
            for p in to_insert {
                pending.local_peers.insert(p.id, p);
            }
        }
    }

    fn for_local_peers<F>(&self, run: &mut SessionRun, f: F) -> Result<(), ClientError>
    where
        F: Fn(&mut Peer) -> Result<(), ClientError> + Sync,
    {
        let active_count = run
            .peers
            .iter()
            .filter(|p| !p.is_remote_or_canceled())
            .count();
        if active_count == 0 {
            return Err(ClientError::Other("no active local peers".into()));
        }

        if active_count == 1 {
            for p in &mut run.peers {
                if !p.is_remote_or_canceled() {
                    return f(p);
                }
            }
            return Ok(());
        }

        let results: Mutex<Vec<ClientError>> = Mutex::new(Vec::new());
        let f_ref = &f;
        let workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(active_count);
        let mut active_peers: Vec<&mut Peer> = run
            .peers
            .iter_mut()
            .filter(|p| !p.is_remote_or_canceled())
            .collect();
        let queue: Mutex<Vec<&mut Peer>> = Mutex::new(Vec::new());
        queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .append(&mut active_peers);
        let queue_ref = &queue;
        let results_ref = &results;
        let drain_work = || {
            loop {
                let next = queue_ref
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pop();
                let Some(p) = next else {
                    break;
                };
                if let Err(e) = f_ref(p) {
                    results_ref
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(e);
                }
            }
        };
        if workers <= 1 {
            drain_work();
        } else {
            thread::scope(|s| {
                for _ in 1..workers {
                    let _ = thread::Builder::new()
                        .name("mix-local-peer".into())
                        .spawn_scoped(s, drain_work);
                }
                drain_work();
            });
        }

        let errs = results.into_inner().unwrap_or_else(PoisonError::into_inner);
        if errs.is_empty() {
            Ok(())
        } else {
            // Preserve TriggeredBlame priority if any peer triggered blame.
            if let Some(e) = errs
                .iter()
                .find(|e| matches!(e, ClientError::Other(s) if s == "blame required"))
            {
                return Err(e.clone());
            }
            Err(errs[0].clone())
        }
    }

    fn send_local_peer_msgs(
        &self,
        ctx: &Ctx,
        deadline: Instant,
        run: &mut SessionRun,
        msg_mask: u8,
    ) -> Result<(), ClientError> {
        let zero_jitter = self.hooks().zero_jitter;
        let now = Instant::now();

        struct Scheduled {
            send_time: Instant,
            peer_idx: usize,
            kind: u8,
        }

        let mut scheduled = Vec::new();
        for (idx, p) in run.peers.iter().enumerate() {
            if p.is_remote_or_canceled() {
                continue;
            }
            let mut mask = msg_mask;
            if p.run.triggered_blame {
                mask |= MSG_RS;
            }
            let send_time = add_instant(now, p.msg_jitter(zero_jitter));
            if (mask & MSG_KE) != 0 && p.run.ke.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_KE,
                });
            }
            if (mask & MSG_CT) != 0 && p.run.ct.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_CT,
                });
            }
            if (mask & MSG_SR) != 0 && p.run.sr.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_SR,
                });
            }
            if (mask & MSG_FP) != 0 && p.run.fp.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_FP,
                });
            }
            if (mask & MSG_DC) != 0 && p.run.dc.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_DC,
                });
            }
            if (mask & MSG_CM) != 0 && p.run.cm.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_CM,
                });
            }
            if (mask & MSG_RS) != 0 && p.run.rs.is_some() {
                scheduled.push(Scheduled {
                    send_time,
                    peer_idx: idx,
                    kind: MSG_RS,
                });
            }
        }

        if scheduled.is_empty() && msg_mask != 0 {
            return Err(ClientError::Other("no active local peers".into()));
        }

        scheduled.sort_by_key(|m| m.send_time);

        let mut errs: Vec<String> = Vec::new();
        for item in scheduled {
            let wait = item.send_time.saturating_duration_since(Instant::now());
            if !wait.is_zero() && sleep_with_ctx(ctx, wait).is_err() {
                errs.push("session cancelled".into());
                continue;
            }
            let p = &mut run.peers[item.peer_idx];
            let mut pm = match item.kind {
                MSG_KE => match p.run.ke.as_ref() {
                    Some(m) => PoolMessage::KE(Box::new(m.clone())),
                    None => continue,
                },
                MSG_CT => match p.run.ct.as_ref() {
                    Some(m) => PoolMessage::CT(m.clone()),
                    None => continue,
                },
                MSG_SR => match p.run.sr.as_ref() {
                    Some(m) => PoolMessage::SR(m.clone()),
                    None => continue,
                },
                MSG_FP => match p.run.fp.as_ref() {
                    Some(m) => PoolMessage::FP(m.clone()),
                    None => continue,
                },
                MSG_DC => match p.run.dc.as_ref() {
                    Some(m) => PoolMessage::DC(m.clone()),
                    None => continue,
                },
                MSG_CM => match p.run.cm.as_ref() {
                    Some(m) => PoolMessage::CM(m.clone()),
                    None => continue,
                },
                MSG_RS => match p.run.rs.as_ref() {
                    Some(m) => PoolMessage::RS(m.clone()),
                    None => continue,
                },
                _ => continue,
            };

            match p.sign_and_submit(self.wallet.as_ref(), deadline, &mut pm) {
                Ok(()) => {
                    // Store back the signed copy so hashes match pool entries.
                    match pm {
                        PoolMessage::KE(m) => p.run.ke = Some(*m),
                        PoolMessage::CT(m) => p.run.ct = Some(m),
                        PoolMessage::SR(m) => p.run.sr = Some(m),
                        PoolMessage::FP(m) => p.run.fp = Some(m),
                        PoolMessage::DC(m) => p.run.dc = Some(m),
                        PoolMessage::CM(m) => p.run.cm = Some(m),
                        PoolMessage::RS(m) => p.run.rs = Some(m),
                        PoolMessage::PR(_) => {}
                    }
                }
                Err(e) => {
                    match item.kind {
                        MSG_KE => p.run.ke = None,
                        MSG_CT => p.run.ct = None,
                        MSG_SR => p.run.sr = None,
                        MSG_FP => p.run.fp = None,
                        MSG_DC => p.run.dc = None,
                        MSG_CM => p.run.cm = None,
                        MSG_RS => p.run.rs = None,
                        _ => {}
                    }
                    errs.push(e);
                }
            }
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(ClientError::Other(errs.join("; ")))
        }
    }

    fn run_session(&self, ctx: &Ctx, ps: &mut PairedSessions) -> RunOutcome {
        let logger = self.logger();
        let mp = self.wallet.mixpool();
        let mut run_idx = ps.runs.len().saturating_sub(1);
        let unix_epoch = ps.epoch_unix;

        // Build KE and uncommitted RS on each local peer.
        {
            let run = &mut ps.runs[run_idx];
            let sid = run.sid;
            let fresh_gen = run.fresh_gen;
            let seen_prs: Vec<Hash> = run.prs.iter().filter_map(|p| p.mix_hash().ok()).collect();
            let id_indices: HashMap<[u8; 33], usize> = run
                .prs
                .iter()
                .enumerate()
                .map(|(i, p)| (p.identity, i))
                .collect();

            if let Err(e) = self.for_local_peers(run, |p| {
                if fresh_gen {
                    p.gen_dicemix_keys()?;
                }
                if p.run.ke.is_none() {
                    let sr_msg_bytes: Vec<Vec<u8>> =
                        p.run.sr_msg.iter().map(|v| v.to_be_bytes()).collect();
                    let rs = MsgMixSecrets {
                        signature: [0u8; 64],
                        identity: p.id,
                        session_id: sid,
                        run: 0,
                        seed: *p.run.prng_seed,
                        slot_reserve_msgs: sr_msg_bytes.clone(),
                        dc_net_msgs: p.run.dc_msg.clone(),
                        seen_secrets: Vec::new(),
                    };
                    let commitment = secrets_commitment(
                        p.id,
                        sid,
                        0,
                        *p.run.prng_seed,
                        sr_msg_bytes,
                        p.run.dc_msg.clone(),
                    );
                    let kx = p
                        .run
                        .kx
                        .as_ref()
                        .ok_or_else(|| ClientError::Other("missing KX".into()))?;
                    let pos = id_indices.get(&p.id).copied().unwrap_or(0) as u32;
                    let ke = MsgMixKeyExchange {
                        signature: [0u8; 64],
                        identity: p.id,
                        session_id: sid,
                        epoch: unix_epoch,
                        run: 0,
                        pos,
                        ecdh: kx.ecdh_public_key.serialize_compressed(),
                        pqpk: *kx.pq_public_key,
                        commitment: commitment.0,
                        seen_prs: seen_prs.clone(),
                    };
                    p.run.ke = Some(ke);
                    p.run.ct = None;
                    p.run.sr = None;
                    p.run.fp = None;
                    p.run.dc = None;
                    p.run.cm = None;
                    p.run.rs = Some(rs);
                }
                Ok(())
            }) {
                if matches!(&e, ClientError::Other(s) if s == "no active local peers") {
                    return RunOutcome::NoActiveLocalPeers;
                }
                return RunOutcome::Error(e);
            }
            run.fresh_gen = false;
            if let Err(e) = self.send_local_peer_msgs(ctx, ps.deadlines.recv_ke, run, MSG_KE) {
                log_session_warn(
                    logger.as_ref(),
                    &run.sid,
                    run.idx,
                    &format!("KE send failed: {e}"),
                );
            }

            // Viability check: >= MinPeers and >= 1 solver (client.go:1571-1585).
            if (run.prs.len() as u32) < MIN_PEERS {
                log_session_info(
                    logger.as_ref(),
                    &run.sid,
                    run.idx,
                    &format!(
                        "pairing {}: minimum peer requirement unmet ({}/{MIN_PEERS} PRs)",
                        hex_bytes(&ps.pairing),
                        run.prs.len()
                    ),
                );
                return RunOutcome::OnlyKEsBroadcasted;
            }
            let have_solver = run
                .prs
                .iter()
                .any(|pr| (pr.flags & PR_FLAG_CAN_SOLVE_ROOTS) != 0);
            if !have_solver {
                log_session_warn(
                    logger.as_ref(),
                    &run.sid,
                    run.idx,
                    &format!("pairing {}: no solver available", hex_bytes(&ps.pairing)),
                );
                return RunOutcome::OnlyKEsBroadcasted;
            }
        }

        // Complete pairing across candidate runs `ps.runs[ps.peer_agreement_run_idx..]`.
        let candidates: Vec<([u8; 32], usize)> = ps.runs[ps.peer_agreement_run_idx..]
            .iter()
            .map(|r| (r.sid, r.prs.len()))
            .collect();
        let completed = match mp.receive_any_ke(ctx, &candidates, Some(ps.deadlines.recv_ke)) {
            Ok(Some((offset, kes))) => {
                let winning_idx = ps.peer_agreement_run_idx.saturating_add(offset);
                (winning_idx, kes)
            }
            Ok(None) => {
                if !ps.peer_agreement {
                    let cur_prs = ps.runs[run_idx].prs.clone();
                    return RunOutcome::Alternate(self.alternate_session(ps, &cur_prs));
                }
                return RunOutcome::Error(ClientError::Other("incomplete pairing".into()));
            }
            Err(PoolError::SecretsRevealed) => {
                if !ps.peer_agreement {
                    let cur_prs = ps.runs[run_idx].prs.clone();
                    return RunOutcome::Alternate(self.alternate_session(ps, &cur_prs));
                }
                return RunOutcome::SecretsRevealed { run_idx };
            }
            Err(e) => {
                if !ps.peer_agreement {
                    let cur_prs = ps.runs[run_idx].prs.clone();
                    return RunOutcome::Alternate(self.alternate_session(ps, &cur_prs));
                }
                return RunOutcome::Error(ClientError::Other(e.to_string()));
            }
        };

        if completed.0 != run_idx {
            let prev_sid = ps.runs[run_idx].sid;
            let prev_idx = ps.runs[run_idx].idx;
            run_idx = completed.0;
            let r = &ps.runs[run_idx];
            log_session_debug(
                logger.as_ref(),
                &r.sid,
                r.idx,
                &format!(
                    "replacing previous session attempt {}/{prev_idx}",
                    hex_bytes(&prev_sid)
                ),
            );
        }

        let mut kes = completed.1;
        ps.runs[run_idx].kes = kes.clone();
        log_session_debug(
            logger.as_ref(),
            &ps.runs[run_idx].sid,
            run_idx,
            &format!("received all {} KEs", kes.len()),
        );

        // Reset per-run coinjoins for all local peers in this winning run.
        let run_prs = ps.runs[run_idx].prs.clone();
        for p in &mut ps.runs[run_idx].peers {
            if let Some(cj) = p.coinjoin.as_mut() {
                cj.reset_unmixed(&run_prs);
            }
        }

        // Size-limiting check on first peer agreement (client.go:1641-1694, Quirk Q4).
        if !ps.peer_agreement {
            ps.peer_agreement = true;
            ps.peer_agreement_run_idx = run_idx;

            if let Some((mut kept, _excluded)) = size_limit_prs(&run_prs) {
                let sid = sort_prs_for_session(&mut kept, unix_epoch);
                return RunOutcome::SizeLimited(SizeLimited { prs: kept, sid });
            }
        }

        let id_indices: HashMap<[u8; 33], usize> = run_prs
            .iter()
            .enumerate()
            .map(|(i, p)| (p.identity, i))
            .collect();
        for ke in &kes {
            if let Some(&idx) = id_indices.get(&ke.identity) {
                ps.runs[run_idx].peers[idx].run.ke = Some(ke.clone());
            }
        }

        // Remove paired local peers from pending_pairings (client.go:1703-1712)
        // and release claims on any local peers excluded prior to KE pairing so
        // the next epoch can pick them up without this epoch later overwriting
        // their state on exit.
        {
            let paired_ids = &ps.runs[run_idx].local_peer_ids;
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pending) = st.pending_pairings.get_mut(&ps.pairing) {
                for id in paired_ids {
                    pending.local_peers.remove(id);
                }
                if pending.local_peers.is_empty() {
                    st.pending_pairings.remove(&ps.pairing);
                }
            }
            let excluded_ids: Vec<[u8; 33]> = ps
                .local_peers
                .keys()
                .copied()
                .filter(|id| !paired_ids.contains(id))
                .collect();
            for id in excluded_ids {
                ps.local_peers.remove(&id);
                if let Some(gen_id) = ps.peer_claims.remove(&id)
                    && st.active_local_peers.get(&id) == Some(&gen_id)
                {
                    st.active_local_peers.remove(&id);
                }
            }
        }
        self.done_pairing(ps);

        kes.sort_by_key(|k| id_indices.get(&k.identity).copied().unwrap_or(usize::MAX));
        let seen_kes: Vec<Hash> = kes.iter().filter_map(|k| k.mix_hash().ok()).collect();

        let involves_local = kes
            .iter()
            .any(|ke| ps.runs[run_idx].local_peer_ids.contains(&ke.identity));
        if !involves_local {
            return RunOutcome::Error(ClientError::Other("excluded all local peers".into()));
        }

        // Parse ECDH pubkeys; blame any invalid pubkey immediately (client.go:1737-1751).
        let mut ecdh_pubs = Vec::with_capacity(run_prs.len());
        let mut pq_pubs = Vec::with_capacity(run_prs.len());
        let mut bad_ecdh = Vec::new();
        for ke in &kes {
            match PublicKey::parse(&ke.ecdh) {
                Ok(pk) => {
                    ecdh_pubs.push(pk);
                    pq_pubs.push(ke.pqpk);
                }
                Err(_) => bad_ecdh.push(ke.identity),
            }
        }
        if !bad_ecdh.is_empty() {
            let blamed = BlamedIdentities(bad_ecdh);
            log_session_debug(
                logger.as_ref(),
                &ps.runs[run_idx].sid,
                run_idx,
                &format!("blaming {blamed} during run (invalid ECDH pubkeys)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }

        // Stage CT: encapsulate PQ ciphertexts on each local peer.
        // OQ2 Q3: derive fresh ChaCha20Prng(&seed, 0) rewound to `kx_prng_offset`
        // so ciphertexts match blame.go even after non-fresh reruns!
        let sid = ps.runs[run_idx].sid;
        let pq_pub_refs: Vec<&PqPublicKey> = pq_pubs.iter().collect();
        let hooks = self.hooks();
        let deadlines_copy = ps.deadlines;
        if let Err(e) = self.for_local_peers(&mut ps.runs[run_idx], |p| {
            if p.run.ct.is_some() {
                return Ok(());
            }
            let mut prng = ChaCha20Prng::new(&*p.run.prng_seed, 0);
            Kx::advance_prng(&mut prng, p.run.kx_prng_offset);
            let kx = p
                .run
                .kx
                .as_mut()
                .ok_or_else(|| ClientError::Other("missing KX".into()))?;
            let pqct = kx
                .encapsulate_prng(&mut prng, &pq_pub_refs)
                .map_err(|err| ClientError::Other(format!("encapsulate: {err}")))?;
            let mut ct = MsgMixCiphertexts {
                signature: [0u8; 64],
                identity: p.id,
                session_id: sid,
                run: 0,
                ciphertexts: pqct,
                seen_key_exchanges: seen_kes.clone(),
            };
            if let Some(hook) = &hooks.before_ct {
                let mut dl = deadlines_copy;
                let mut hctx = TestHookContext {
                    sid,
                    run_idx,
                    deadlines: &mut dl,
                    peer_id: Some(p.id),
                    peer_vk: Some(p.run.my_vk),
                    ct: Some(&mut ct),
                    sr: None,
                    dc: None,
                    cm: None,
                };
                hook(&mut hctx);
            }
            p.run.ct = Some(ct);
            Ok(())
        }) {
            log_session_debug(logger.as_ref(), &sid, run_idx, &format!("{e}"));
        }
        if let Err(e) =
            self.send_local_peer_msgs(ctx, ps.deadlines.recv_ct, &mut ps.runs[run_idx], MSG_CT)
        {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("CT send failed: {e}"),
            );
        }

        // Receive all CT messages.
        let mut cts = match mp.receive(
            ctx,
            sid,
            ReceiveKind::Ct,
            run_prs.len(),
            Some(ps.deadlines.recv_ct),
        ) {
            Ok(stage) => stage.cts,
            Err(recv_err) => {
                for ct in &recv_err.partial.cts {
                    if let Some(&idx) = id_indices.get(&ct.identity) {
                        ps.runs[run_idx].peers[idx].run.ct = Some(ct.clone());
                    }
                }
                return match recv_err.error {
                    PoolError::SecretsRevealed => RunOutcome::SecretsRevealed { run_idx },
                    e => RunOutcome::Error(ClientError::Other(e.to_string())),
                };
            }
        };
        for ct in &cts {
            if let Some(&idx) = id_indices.get(&ct.identity) {
                ps.runs[run_idx].peers[idx].run.ct = Some(ct.clone());
            }
        }
        if cts.len() != run_prs.len() {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!(
                    "received {} CTs for {} peers; rerunning",
                    cts.len(),
                    run_prs.len()
                ),
            );
            return blame_timed_out(&ps.runs[run_idx], TimeoutStage::Ct, logger.as_ref());
        }
        cts.sort_by_key(|c| id_indices.get(&c.identity).copied().unwrap_or(usize::MAX));
        let seen_cts: Vec<Hash> = cts.iter().filter_map(|c| c.mix_hash().ok()).collect();

        // Stage SR: derive shared secrets and slot reservation DC-net vectors.
        let blamed_ct_len: Mutex<HashSet<[u8; 33]>> = Mutex::new(HashSet::new());
        let mcounts = ps.runs[run_idx].mcounts.clone();
        let peer_count = run_prs.len();
        let sr_build_res = self.for_local_peers(&mut ps.runs[run_idx], |p| {
            if p.run.sr.is_some() {
                return Ok(());
            }
            let mut cts_for_me: Vec<PqCiphertext> = Vec::with_capacity(peer_count);
            for ct in &cts {
                if ct.ciphertexts.len() != peer_count {
                    blamed_ct_len
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(ct.identity);
                    return Ok(());
                }
                cts_for_me.push(ct.ciphertexts[p.run.my_vk as usize]);
            }
            let revealed = RevealedKeys {
                ecdh_public_keys: ecdh_pubs.clone(),
                ciphertexts: cts_for_me,
                my_index: p.run.my_vk,
            };
            let kx = p
                .run
                .kx
                .as_ref()
                .ok_or_else(|| ClientError::Other("missing KX".into()))?;
            let mut shared = match kx.shared_pads(&revealed, &sid, &mcounts, true) {
                Ok(sp) => sp,
                Err(_) => {
                    p.run.triggered_blame = true;
                    return Err(ClientError::Other("blame required".into()));
                }
            };
            let mcount = p.pr.message_count as usize;
            let mut sr_mix_vecs = Vec::with_capacity(mcount);
            for i in 0..mcount {
                let my_pos = p.run.my_start.saturating_add(i as u32);
                let pads = sr_mix_pads(&shared.sr_secrets[i], my_pos);
                sr_mix_vecs.push(sr_mix(&p.run.sr_msg[i], &pads));
            }
            p.run.dc_pads = std::mem::take(&mut shared.dc_pads);

            let mut sr = MsgMixSlotReserve {
                signature: [0u8; 64],
                identity: p.id,
                session_id: sid,
                run: 0,
                dc_mix: int_vectors_to_bytes(&sr_mix_vecs),
                seen_ciphertexts: seen_cts.clone(),
            };
            if let Some(hook) = &hooks.before_sr {
                let mut dl = deadlines_copy;
                let mut hctx = TestHookContext {
                    sid,
                    run_idx,
                    deadlines: &mut dl,
                    peer_id: Some(p.id),
                    peer_vk: Some(p.run.my_vk),
                    ct: None,
                    sr: Some(&mut sr),
                    dc: None,
                    cm: None,
                };
                hook(&mut hctx);
            }
            p.run.sr = Some(sr);
            Ok(())
        });

        let bad_ct_ids: Vec<[u8; 33]> = blamed_ct_len
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .into_iter()
            .collect();
        if !bad_ct_ids.is_empty() {
            let blamed = BlamedIdentities(bad_ct_ids);
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("blaming {blamed} during run (wrong ciphertext count)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }
        // Reveal-before-recording (client.go:1864-1871): broadcast SR (and RS if
        // any peer triggered blame) BEFORE returning `sr_build_res` error.
        if let Err(e) =
            self.send_local_peer_msgs(ctx, ps.deadlines.recv_sr, &mut ps.runs[run_idx], MSG_SR)
        {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("SR send failed: {e}"),
            );
        }
        if let Err(e) = sr_build_res {
            log_session_debug(logger.as_ref(), &sid, run_idx, &format!("{e}"));
            if matches!(&e, ClientError::Other(s) if s == "blame required") {
                return RunOutcome::TriggeredBlame { run_idx };
            }
            if matches!(&e, ClientError::Other(s) if s == "no active local peers") {
                return RunOutcome::NoActiveLocalPeers;
            }
            return RunOutcome::Error(e);
        }

        // Receive all SR messages.
        let mut srs = match mp.receive(
            ctx,
            sid,
            ReceiveKind::Sr,
            run_prs.len(),
            Some(ps.deadlines.recv_sr),
        ) {
            Ok(stage) => stage.srs,
            Err(recv_err) => {
                for sr in &recv_err.partial.srs {
                    if let Some(&idx) = id_indices.get(&sr.identity) {
                        ps.runs[run_idx].peers[idx].run.sr = Some(sr.clone());
                    }
                }
                return match recv_err.error {
                    PoolError::SecretsRevealed => RunOutcome::SecretsRevealed { run_idx },
                    e => RunOutcome::Error(ClientError::Other(e.to_string())),
                };
            }
        };
        for sr in &srs {
            if let Some(&idx) = id_indices.get(&sr.identity) {
                ps.runs[run_idx].peers[idx].run.sr = Some(sr.clone());
            }
        }
        if srs.len() != run_prs.len() {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!(
                    "received {} SRs for {} peers; rerunning",
                    srs.len(),
                    run_prs.len()
                ),
            );
            return blame_timed_out(&ps.runs[run_idx], TimeoutStage::Sr, logger.as_ref());
        }
        srs.sort_by_key(|s| id_indices.get(&s.identity).copied().unwrap_or(usize::MAX));
        let seen_srs: Vec<Hash> = srs.iter().filter_map(|s| s.mix_hash().ok()).collect();

        // Check SR dimensions and compute polynomial coefficients.
        let mtot = ps.runs[run_idx].mtot;
        let mut vs: Vec<Vec<Vec<u8>>> = Vec::with_capacity(mtot as usize);
        let mut bad_sr_dims = Vec::new();
        for (i, sr) in srs.iter().enumerate() {
            if !has_sr_mix_dimensions(&sr.dc_mix, mcounts[i], mtot) {
                bad_sr_dims.push(sr.identity);
                continue;
            }
            vs.extend(sr.dc_mix.iter().cloned());
        }
        if !bad_sr_dims.is_empty() {
            let blamed = BlamedIdentities(bad_sr_dims);
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("blaming {blamed} during run (wrong SR DC-mix dimensions)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }
        let int_vecs = int_vectors_from_bytes(&vs);
        let power_sums = add_vectors(&int_vecs);
        let coeffs = coefficients(&power_sums);

        // Solve roots natively (or wait for FP in test-only non-solving mode).
        let roots = match self.solve_or_wait_roots(
            ctx,
            ps.deadlines.recv_sr,
            &seen_srs,
            &mut ps.runs[run_idx],
            &coeffs,
        ) {
            Ok(r) => r,
            Err(RootWaitErr::TriggeredBlame) => return RunOutcome::TriggeredBlame { run_idx },
            Err(RootWaitErr::SecretsRevealed) => return RunOutcome::SecretsRevealed { run_idx },
            Err(RootWaitErr::Error(e)) => return RunOutcome::Error(e),
        };
        ps.runs[run_idx].roots = roots.clone();
        let root_bytes: Vec<Vec<u8>> = roots.iter().map(|r| r.to_be_bytes()).collect();

        // Stage DC: find reserved slots in constant time and build XOR DC-net vectors.
        let dc_build_res = self.for_local_peers(&mut ps.runs[run_idx], |p| {
            if p.run.dc.is_some() {
                return Ok(());
            }
            let mut slots = Vec::with_capacity(p.pr.message_count as usize);
            for m in &p.run.sr_msg {
                let slot = const_time_slot_search(&m.to_be_bytes(), &root_bytes);
                if slot < 0 {
                    p.run.triggered_blame = true;
                    return Err(ClientError::Other("blame required".into()));
                }
                slots.push(slot as u32);
            }
            let mut dc_net = Vec::with_capacity(slots.len());
            for (i, &slot) in slots.iter().enumerate() {
                dc_net.push(dc_mix(&p.run.dc_pads[i], &p.run.dc_msg[i], slot));
            }
            let mut dc = MsgMixDCNet {
                signature: [0u8; 64],
                identity: p.id,
                session_id: sid,
                run: 0,
                dc_net,
                seen_slot_reserves: seen_srs.clone(),
            };
            if let Some(hook) = &hooks.before_dc {
                let mut dl = deadlines_copy;
                let mut hctx = TestHookContext {
                    sid,
                    run_idx,
                    deadlines: &mut dl,
                    peer_id: Some(p.id),
                    peer_vk: Some(p.run.my_vk),
                    ct: None,
                    sr: None,
                    dc: Some(&mut dc),
                    cm: None,
                };
                hook(&mut hctx);
            }
            p.run.dc = Some(dc);
            Ok(())
        });

        // Reveal-before-recording (client.go:1956-1963): send FP|DC (and RS if
        // any peer triggered blame) BEFORE returning `dc_build_res` error.
        if let Err(e) = self.send_local_peer_msgs(
            ctx,
            ps.deadlines.recv_dc,
            &mut ps.runs[run_idx],
            MSG_FP | MSG_DC,
        ) {
            // Fixed Q16 log: logs `e` (sendErr), not the outer error.
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("FP/DC send failed: {e}"),
            );
        }
        if let Err(e) = dc_build_res {
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("DC-net error: {e}"),
            );
            if matches!(&e, ClientError::Other(s) if s == "blame required") {
                return RunOutcome::TriggeredBlame { run_idx };
            }
            if matches!(&e, ClientError::Other(s) if s == "no active local peers") {
                return RunOutcome::NoActiveLocalPeers;
            }
            return RunOutcome::Error(e);
        }

        // Receive all DC messages.
        let mut dcs = match mp.receive(
            ctx,
            sid,
            ReceiveKind::Dc,
            run_prs.len(),
            Some(ps.deadlines.recv_dc),
        ) {
            Ok(stage) => stage.dcs,
            Err(recv_err) => {
                for dc in &recv_err.partial.dcs {
                    if let Some(&idx) = id_indices.get(&dc.identity) {
                        ps.runs[run_idx].peers[idx].run.dc = Some(dc.clone());
                    }
                }
                return match recv_err.error {
                    PoolError::SecretsRevealed => RunOutcome::SecretsRevealed { run_idx },
                    e => RunOutcome::Error(ClientError::Other(e.to_string())),
                };
            }
        };
        for dc in &dcs {
            if let Some(&idx) = id_indices.get(&dc.identity) {
                ps.runs[run_idx].peers[idx].run.dc = Some(dc.clone());
            }
        }
        if dcs.len() != run_prs.len() {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!(
                    "received {} DCs for {} peers; rerunning",
                    dcs.len(),
                    run_prs.len()
                ),
            );
            return blame_timed_out(&ps.runs[run_idx], TimeoutStage::Dc, logger.as_ref());
        }
        dcs.sort_by_key(|d| id_indices.get(&d.identity).copied().unwrap_or(usize::MAX));
        let seen_dcs: Vec<Hash> = dcs.iter().filter_map(|d| d.mix_hash().ok()).collect();

        // Check DC-net dimensions and XOR all vectors.
        let mut dc_vecs = Vec::with_capacity(mtot as usize);
        let mut bad_dc_dims = Vec::new();
        'dc_check: for (i, dc) in dcs.iter().enumerate() {
            if dc.dc_net.len() != mcounts[i] as usize {
                bad_dc_dims.push(dc.identity);
                continue;
            }
            for vec in &dc.dc_net {
                if vec.len() != mtot as usize {
                    bad_dc_dims.push(dc.identity);
                    continue 'dc_check;
                }
                dc_vecs.push(vec.clone());
            }
        }
        if !bad_dc_dims.is_empty() {
            let blamed = BlamedIdentities(bad_dc_dims);
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("blaming {blamed} during run (wrong DC-net dimensions)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }
        let mixed_msgs = xor_vectors(&dc_vecs);

        // Stage CM build: add mixed outputs, sort, constant-time verify own
        // outputs, sign local inputs.
        let signer = WalletSigner(self.wallet.as_ref());
        if let Err(e) = self.for_local_peers(&mut ps.runs[run_idx], |p| {
            if p.run.cm.is_some() {
                return Ok(());
            }
            let cj = p
                .coinjoin
                .as_mut()
                .ok_or_else(|| ClientError::Other("missing coinjoin".into()))?;
            for m in &mixed_msgs {
                cj.add_mixed_message(m);
            }
            cj.sort();
            match cj.confirm(&signer) {
                Ok(()) => {}
                Err(CoinJoinError::MissingGen) => {
                    log_session_debug(
                        logger.as_ref(),
                        &sid,
                        run_idx,
                        "missing message; blaming and rerunning",
                    );
                    p.run.triggered_blame = true;
                    return Err(ClientError::Other("blame required".into()));
                }
                Err(err) => {
                    let cerr = ClientError::Other(err.to_string());
                    p.send_res(Err(cerr.clone()));
                    return Err(cerr);
                }
            }
            let mut cm = MsgMixConfirm {
                signature: [0u8; 64],
                identity: p.id,
                session_id: sid,
                run: 0,
                mix: cj.tx().clone(),
                seen_dc_nets: seen_dcs.clone(),
            };
            if let Some(hook) = &hooks.before_cm {
                let mut dl = deadlines_copy;
                let mut hctx = TestHookContext {
                    sid,
                    run_idx,
                    deadlines: &mut dl,
                    peer_id: Some(p.id),
                    peer_vk: Some(p.run.my_vk),
                    ct: None,
                    sr: None,
                    dc: None,
                    cm: Some(&mut cm),
                };
                hook(&mut hctx);
            }
            p.run.cm = Some(cm);
            Ok(())
        }) {
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("confirm error: {e}"),
            );
            if matches!(&e, ClientError::Other(s) if s == "blame required") {
                return RunOutcome::TriggeredBlame { run_idx };
            }
            if matches!(&e, ClientError::Other(s) if s == "no active local peers") {
                return RunOutcome::NoActiveLocalPeers;
            }
            return RunOutcome::Error(e);
        }

        // Quirk Q2 (client.go:2052-2066): wait until `recv_dcrs` (`begin + 5T`)
        // for any RS messages indicating DC-net disruption before publishing CM.
        match mp.receive(ctx, sid, ReceiveKind::Rs, 1, Some(ps.deadlines.recv_dcrs)) {
            Ok(stage) => {
                if !stage.rss.is_empty() {
                    return RunOutcome::SecretsRevealed { run_idx };
                }
            }
            Err(recv_err) => {
                return RunOutcome::Error(ClientError::Other(recv_err.error.to_string()));
            }
        }

        // Broadcast CM messages.
        if let Err(e) =
            self.send_local_peer_msgs(ctx, ps.deadlines.recv_cm, &mut ps.runs[run_idx], MSG_CM)
        {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("CM send failed: {e}"),
            );
        }

        // Receive all CM messages, ignoring any late RS (client.go:2074-2088).
        let mut cms = match mp.receive(
            ctx,
            sid,
            ReceiveKind::Cm,
            run_prs.len(),
            Some(ps.deadlines.recv_cm),
        ) {
            Ok(stage) => stage.cms,
            Err(recv_err) if matches!(recv_err.error, PoolError::SecretsRevealed) => {
                recv_err.partial.cms
            }
            Err(recv_err) => {
                return RunOutcome::Error(ClientError::Other(recv_err.error.to_string()));
            }
        };
        for cm in &cms {
            if let Some(&idx) = id_indices.get(&cm.identity) {
                ps.runs[run_idx].peers[idx].run.cm = Some(cm.clone());
            }
        }
        if cms.len() != run_prs.len() {
            log_session_warn(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!(
                    "received {} CMs for {} peers; rerunning",
                    cms.len(),
                    run_prs.len()
                ),
            );
            return blame_timed_out(&ps.runs[run_idx], TimeoutStage::Cm, logger.as_ref());
        }
        cms.sort_by_key(|c| id_indices.get(&c.identity).copied().unwrap_or(usize::MAX));

        // Merge and validate all signatures.
        let mut merged_cj: Option<CoinJoin> = None;
        let mut lowest_jitter: Option<Duration> = None;
        for p in &ps.runs[run_idx].peers {
            if !p.remote {
                if merged_cj.is_none()
                    && let Some(cj) = &p.coinjoin
                {
                    let mut clone = cj.clone_template();
                    clone.reset_unmixed(&run_prs);
                    clone.set_final_tx(cj.tx().clone());
                    merged_cj = Some(clone);
                }
                lowest_jitter = Some(match lowest_jitter {
                    Some(prev) => prev.min(p.jitter),
                    None => p.jitter,
                });
            }
        }
        let Some(mut cj) = merged_cj else {
            return RunOutcome::NoActiveLocalPeers;
        };

        let mut wrong_tx_blamed = Vec::new();
        for cm in &cms {
            if cj.merge_signatures(cm).is_err() {
                wrong_tx_blamed.push(cm.identity);
            }
        }
        if !wrong_tx_blamed.is_empty() {
            let blamed = BlamedIdentities(wrong_tx_blamed);
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("blaming {blamed} during run (confirmed wrong coinjoin)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }

        let bad_sig_blamed = validate_merged_coinjoin_all_blamed(cj.tx(), &run_prs);
        if bad_sig_blamed.contains(&[0u8; 33]) {
            return RunOutcome::Error(ClientError::Other(
                "merged coinjoin contains unknown input outpoint".into(),
            ));
        }
        if !bad_sig_blamed.is_empty() {
            let blamed = BlamedIdentities(bad_sig_blamed);
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!("blaming {blamed} during run (failed script execute)"),
            );
            return RunOutcome::Blamed { run_idx, blamed };
        }

        // Publish jitter before broadcasting final signed coinjoin (client.go:2132).
        if !hooks.zero_jitter {
            let pub_wait = lowest_jitter
                .unwrap_or(Duration::ZERO)
                .saturating_add(random_duration(MSG_JITTER));
            thread::sleep(pub_wait);
        }

        let final_tx = cj.tx().clone();
        let tx_hash = final_tx.tx_hash();
        let bg = Ctx::background();
        if let Err(e) = self.wallet.publish_transaction(&bg, &final_tx) {
            return RunOutcome::Error(ClientError::Other(format!("publish coinjoin: {e}")));
        }

        // OQ4 (a): Deliver the FULLY SIGNED merged transaction + each local
        // peer's own `mixed_indices` to EVERY local peer in the session!
        for p in &ps.runs[run_idx].peers {
            if !p.remote {
                let mixed_indices = p
                    .coinjoin
                    .as_ref()
                    .map(|c| c.mixed_indices().to_vec())
                    .unwrap_or_default();
                p.send_res(Ok(FinalCoinJoin {
                    tx: final_tx.clone(),
                    mixed_indices,
                }));
            }
        }

        ps.runs[run_idx].completed_tx_hash = Some(tx_hash);
        RunOutcome::Completed { run_idx, tx_hash }
    }

    fn solve_or_wait_roots(
        &self,
        ctx: &Ctx,
        deadline: Instant,
        seen_srs: &[Hash],
        run: &mut SessionRun,
        coeffs: &[FieldInt],
    ) -> Result<Vec<FieldInt>, RootWaitErr> {
        let degree = coeffs.len().saturating_sub(1);

        if self.solves_roots() {
            let coeff_u128: Vec<u128> = coeffs.iter().copied().map(field_int_to_u128).collect();
            let solved = purse_mixsolver::roots(&coeff_u128);
            let roots_u128 = match solved {
                Ok(r) if r.len() == degree => r,
                _ => {
                    for p in &mut run.peers {
                        if !p.is_remote_or_canceled() {
                            p.run.triggered_blame = true;
                        }
                    }
                    return Err(RootWaitErr::TriggeredBlame);
                }
            };
            // `purse_mixsolver::roots` returns distinct canonical roots in
            // ascending order.
            let roots: Vec<FieldInt> = roots_u128.iter().copied().map(u128_to_field_int).collect();
            let root_bytes: Vec<Vec<u8>> = roots.iter().map(|r| r.to_be_bytes()).collect();
            let sid = run.sid;
            for p in &mut run.peers {
                if !p.is_remote_or_canceled() && p.run.fp.is_none() {
                    p.run.fp = Some(MsgMixFactoredPoly {
                        signature: [0u8; 64],
                        identity: p.id,
                        session_id: sid,
                        run: 0,
                        roots: root_bytes.clone(),
                        seen_slot_reserves: seen_srs.to_vec(),
                    });
                }
            }
            return Ok(roots);
        }

        // Test-only non-solving FP wait path (ADR-0010 Open point 5, OQ2 Q5):
        // condvar wait for any new valid FP message with zero busy-spin.
        let mp = self.wallet.mixpool();
        let mut checked_by_id: HashSet<[u8; 33]> = HashSet::new();
        let wait_deadline =
            deadline.max(add_instant(Instant::now(), self.effective_stage_timeout()));

        loop {
            let fps = match mp.wait_for_new_fp(ctx, run.sid, &checked_by_id, Some(wait_deadline)) {
                Ok(v) => v,
                Err(PoolError::SecretsRevealed) => return Err(RootWaitErr::SecretsRevealed),
                Err(e) => return Err(RootWaitErr::Error(ClientError::Other(e.to_string()))),
            };

            let mut checked_any_new = false;
            'fp_loop: for fp in &fps {
                if !checked_by_id.insert(fp.identity) {
                    continue;
                }
                checked_any_new = true;
                if fp.roots.len() != degree {
                    continue;
                }
                let mut roots = Vec::with_capacity(degree);
                let mut seen_vals: HashSet<u128> = HashSet::with_capacity(degree);
                for raw in &fp.roots {
                    if !in_field_be_bytes(raw) {
                        continue 'fp_loop;
                    }
                    let val = FieldInt::from_be_bytes(raw);
                    if !is_root(&val, coeffs) {
                        continue 'fp_loop;
                    }
                    let u = field_int_to_u128(val);
                    if seen_vals.insert(u) {
                        roots.push(val);
                    }
                }
                if roots.len() != degree {
                    continue;
                }
                let strictly_sorted = roots
                    .windows(2)
                    .all(|w| field_int_to_u128(w[0]) < field_int_to_u128(w[1]));
                if strictly_sorted {
                    return Ok(roots);
                }
            }

            if !checked_any_new || ctx.is_done() || Instant::now() >= wait_deadline {
                return Err(RootWaitErr::Error(ClientError::Other(
                    "timed out waiting for factored polynomial".into(),
                )));
            }
        }
    }

    fn blame(&self, ctx: &Ctx, run: &mut SessionRun) -> Result<BlamedIdentities, ClientError> {
        let logger = self.logger();
        let sid = run.sid;
        let run_idx = run.idx;
        log_session_debug(logger.as_ref(), &sid, run_idx, "running blame assignment");

        let mp = self.wallet.mixpool();
        let stage_timeout = self.effective_stage_timeout();
        let deadline = add_instant(Instant::now(), stage_timeout);

        // 1. Send initial RS from any local peers that detected misbehavior.
        self.send_local_peer_msgs(ctx, deadline, run, 0)?;

        // 2. Receive currently-revealed RS messages to populate SeenSecrets.
        let initial_rss = match mp.receive(ctx, sid, ReceiveKind::Rs, 1, Some(deadline)) {
            Ok(stage) => stage.rss,
            Err(_) => Vec::new(),
        };
        let rs_hashes: Vec<Hash> = initial_rss
            .iter()
            .filter_map(|rs| rs.mix_hash().ok())
            .collect();

        // 3. Send remaining local RS messages referencing observed initial RSs.
        for p in &mut run.peers {
            if !p.is_remote_or_canceled()
                && !p.run.triggered_blame
                && let Some(rs) = p.run.rs.as_mut()
            {
                rs.seen_secrets = rs_hashes.clone();
            }
        }
        self.send_local_peer_msgs(ctx, deadline, run, MSG_RS)?;

        // 4. Wait for all RS messages or stage_timeout.
        let recv_deadline = add_instant(Instant::now(), stage_timeout);
        let rss = match mp.receive(
            ctx,
            sid,
            ReceiveKind::Rs,
            run.prs.len(),
            Some(recv_deadline),
        ) {
            Ok(stage) => stage.rss,
            Err(recv_err) => recv_err.partial.rss,
        };

        let id_indices: HashMap<[u8; 33], usize> = run
            .prs
            .iter()
            .enumerate()
            .map(|(i, p)| (p.identity, i))
            .collect();
        for rs in &rss {
            if let Some(&idx) = id_indices.get(&rs.identity) {
                run.peers[idx].run.rs = Some(rs.clone());
            }
        }

        if rss.len() != run.peers.len() {
            log_session_debug(
                logger.as_ref(),
                &sid,
                run_idx,
                &format!(
                    "received {} RSs for {} peers; blaming unresponsive peers",
                    rss.len(),
                    run.peers.len()
                ),
            );
            let mut blamed = Vec::new();
            for p in &run.peers {
                if p.run.rs.is_none() {
                    log_session_debug(
                        logger.as_ref(),
                        &sid,
                        run_idx,
                        &format!("blaming {} for RS timeout", hex_bytes(&p.id)),
                    );
                    blamed.push(p.id);
                }
            }
            let out = BlamedIdentities(blamed);
            self.log_debug(&format!("{out}"));
            return Ok(out);
        }

        // 5. Run deterministic cryptographic blame verification (blame.rs).
        let snapshots: Vec<BlamePeerSnapshot<'_>> = run
            .peers
            .iter()
            .map(|p| BlamePeerSnapshot {
                id: p.id,
                my_vk: p.run.my_vk,
                pr: &p.pr,
                ke: p.run.ke.as_ref(),
                ct: p.run.ct.as_ref(),
                sr: p.run.sr.as_ref(),
                dc: p.run.dc.as_ref(),
                rs: p.run.rs.as_ref(),
            })
            .collect();

        match verify_revealed_secrets(
            sid,
            run_idx,
            run.mtot,
            &run.mcounts,
            &run.roots,
            &snapshots,
            logger.as_ref(),
        ) {
            BlameOutcome::Blamed(blamed) => {
                self.log_debug(&format!("{blamed}"));
                Ok(blamed)
            }
            BlameOutcome::Failed(msg) => Err(ClientError::BlameFailed(msg)),
        }
    }

    fn alternate_session(&self, ps: &PairedSessions, prs: &[MsgMixPairReq]) -> AlternateSession {
        let unix_epoch = ps.epoch_unix;
        let mut kes = self
            .wallet
            .mixpool()
            .receive_kes_by_pairing(&ps.pairing, unix_epoch);

        // Sort by (identity, seen_prs.len()) so the first entry per identity
        // has the fewest SeenPRs (most recent KE, client.go:2376-2386).
        kes.sort_by(|a, b| {
            a.identity
                .cmp(&b.identity)
                .then_with(|| a.seen_prs.len().cmp(&b.seen_prs.len()))
        });

        let mut prs_by_hash: HashMap<Hash, MsgMixPairReq> = HashMap::with_capacity(prs.len());
        let mut pr_hash_by_id: HashMap<[u8; 33], Hash> = HashMap::with_capacity(prs.len());
        for pr in prs {
            if let Ok(h) = pr.mix_hash() {
                prs_by_hash.insert(h, pr.clone());
                pr_hash_by_id.insert(pr.identity, h);
            }
        }

        let mut msgs_by_id: HashMap<[u8; 33], (MsgMixPairReq, MsgMixKeyExchange)> = HashMap::new();
        for ke in kes {
            if msgs_by_id.contains_key(&ke.identity) {
                continue;
            }
            let Some(pr_hash) = pr_hash_by_id.get(&ke.identity) else {
                self.log_debug(&format!(
                    "missing PR by {}, but have their KE",
                    hex_bytes(&ke.identity)
                ));
                continue;
            };
            let Some(pr) = prs_by_hash.get(pr_hash) else {
                continue;
            };
            msgs_by_id.insert(ke.identity, (pr.clone(), ke));
        }

        // Discover unresponsive peers.
        let mut unresponsive = Vec::new();
        let mut unresponsive_hashes: HashSet<Hash> = HashSet::new();
        for pr in prs {
            if !msgs_by_id.contains_key(&pr.identity) {
                if let Ok(h) = pr.mix_hash() {
                    self.log_debug(&format!(
                        "Identity {} (PR {h}) is unresponsive",
                        hex_bytes(&pr.identity)
                    ));
                    unresponsive_hashes.insert(h);
                }
                unresponsive.push(pr.clone());
            }
        }

        // Count how many OTHER responsive peers observed each PR hash.
        let mut pr_counts: HashMap<Hash, usize> = HashMap::new();
        for (pr, ke) in msgs_by_id.values() {
            let Ok(self_pr_hash) = pr.mix_hash() else {
                continue;
            };
            for &seen_hash in &ke.seen_prs {
                if seen_hash == self_pr_hash || unresponsive_hashes.contains(&seen_hash) {
                    continue;
                }
                let entry = pr_counts.entry(seen_hash).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }

        // Quirk Q19 (client.go:2459-2466): integer division `total_prs / 2`.
        let total_prs = pr_counts.len();
        let needed_for_majority = total_prs / 2;
        let mut remaining_prs: Vec<Hash> = pr_counts
            .iter()
            .filter_map(|(&h, &c)| (c >= needed_for_majority).then_some(h))
            .collect();

        loop {
            if (remaining_prs.len() as u32) < MIN_PEERS {
                return AlternateSession {
                    prs: Vec::new(),
                    sid: [0u8; 32],
                    unresponsive,
                    err: Some(ClientError::TooFewPeers),
                };
            }

            // Sort by increasing seen count, then lexicographically by raw hash
            // bytes (client.go:2483-2494).
            remaining_prs.sort_by(|a, b| {
                let ca = pr_counts.get(a).copied().unwrap_or(0);
                let cb = pr_counts.get(b).copied().unwrap_or(0);
                ca.cmp(&cb).then_with(|| a.0.cmp(&b.0))
            });

            let min_seen = pr_counts.get(&remaining_prs[0]).copied().unwrap_or(0);
            if min_seen == remaining_prs.len().saturating_sub(1) {
                let mut agreed_prs = Vec::with_capacity(remaining_prs.len());
                for h in &remaining_prs {
                    let Some(pr) = prs_by_hash.get(h) else {
                        return AlternateSession {
                            prs: Vec::new(),
                            sid: [0u8; 32],
                            unresponsive,
                            err: Some(ClientError::UnknownPRs),
                        };
                    };
                    agreed_prs.push(pr.clone());
                }
                let new_sid = sort_prs_for_session(&mut agreed_prs, unix_epoch);
                return AlternateSession {
                    prs: agreed_prs,
                    sid: new_sid,
                    unresponsive,
                    err: None,
                };
            }

            self.log_debug(&format!(
                "Removing PR {}, was only seen {} times",
                remaining_prs[0], min_seen
            ));
            remaining_prs.remove(0);

            // Recalculate observance counts among remaining PRs.
            pr_counts = remaining_prs.iter().map(|&h| (h, 0usize)).collect();
            for &h in &remaining_prs {
                let Some(pr) = prs_by_hash.get(&h) else {
                    continue;
                };
                let Some((_, ke)) = msgs_by_id.get(&pr.identity) else {
                    continue;
                };
                for &seen_hash in &ke.seen_prs {
                    if seen_hash == h {
                        continue;
                    }
                    if let Some(c) = pr_counts.get_mut(&seen_hash) {
                        *c = c.saturating_add(1);
                    }
                }
            }
        }
    }
}

enum RootWaitErr {
    TriggeredBlame,
    SecretsRevealed,
    Error(ClientError),
}

fn blame_timed_out(
    run: &SessionRun,
    stage: TimeoutStage,
    logger: Option<&SubsystemLogger>,
) -> RunOutcome {
    let mut blamed = Vec::new();
    for p in &run.peers {
        let missing = match stage {
            TimeoutStage::Ct => p.run.ct.is_none(),
            TimeoutStage::Sr => p.run.sr.is_none(),
            TimeoutStage::Dc => p.run.dc.is_none(),
            TimeoutStage::Cm => p.run.cm.is_none(),
        };
        if missing {
            blamed.push(p.id);
        }
    }
    if blamed.is_empty() {
        return RunOutcome::Error(ClientError::BlameFailed(format!(
            "{} timeout with no missing peer",
            stage.label()
        )));
    }
    let out = BlamedIdentities(blamed);
    log_session_debug(
        logger,
        &run.sid,
        run.idx,
        &format!("blaming {out} during run ({} timeout)", stage.label()),
    );
    RunOutcome::Blamed {
        run_idx: run.idx,
        blamed: out,
    }
}

fn exclude_blamed(
    prev_run: &SessionRun,
    epoch_unix: u64,
    blamed: &BlamedIdentities,
    revealed_secrets: bool,
) -> SessionRun {
    let blamed_set: HashSet<[u8; 33]> = blamed.0.iter().copied().collect();
    let mut prs = Vec::with_capacity(prev_run.prs.len().saturating_sub(1));
    for p in &prev_run.peers {
        if blamed_set.contains(&p.id) {
            if !p.remote {
                p.send_res(Err(ClientError::BlamedInTest(p.id)));
            }
            continue;
        }
        prs.push(p.pr.clone());
    }
    // Never reuse sntrup4591761 encapsulation randomness across a changed peer
    // set once any local peer has already built/broadcast CT in `prev_run`.
    let ct_already_sent = prev_run
        .peers
        .iter()
        .any(|p| !p.remote && p.run.ct.is_some());
    let sid = sort_prs_for_session(&mut prs, epoch_unix);
    SessionRun {
        sid,
        idx: prev_run.idx.saturating_add(1),
        mtot: 0,
        fresh_gen: revealed_secrets || ct_already_sent,
        local_peer_ids: HashSet::new(),
        prs,
        kes: Vec::new(),
        peers: Vec::new(),
        mcounts: Vec::new(),
        roots: Vec::new(),
        completed_tx_hash: None,
    }
}

fn compute_pr_delay_window(
    now_sys: SystemTime,
    epoch: Duration,
    stage_timeout: Duration,
    max_jitter: Duration,
) -> (Duration, Duration) {
    let epoch_secs = epoch.as_secs().max(1);
    let now_unix = now_sys
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let next_epoch_unix = go_truncate_unix_secs(now_unix, epoch_secs).saturating_add(epoch_secs);
    let epoch_sys = add_sys(UNIX_EPOCH, Duration::from_secs(next_epoch_unix));
    let send_before_offset = stage_timeout.saturating_add(max_jitter);
    let mut send_before = epoch_sys
        .checked_sub(send_before_offset)
        .unwrap_or(UNIX_EPOCH);
    let send_after = add_sys(epoch_sys, stage_timeout);

    let (base_wait, window_start) = if now_sys >= send_before {
        let delay = send_after.duration_since(now_sys).unwrap_or(Duration::ZERO);
        send_before = add_sys(send_before, epoch);
        (delay, send_after)
    } else {
        (Duration::ZERO, now_sys)
    };
    let span = send_before
        .duration_since(window_start)
        .unwrap_or(Duration::ZERO);
    (base_wait, span)
}

fn sleep_with_ctx(ctx: &Ctx, dur: Duration) -> Result<(), ClientError> {
    if dur.is_zero() {
        return if ctx.is_done() {
            Err(ClientError::Canceled)
        } else {
            Ok(())
        };
    }
    let timer = crossbeam_channel::after(dur);
    if let Some(done_rx) = ctx.done_rx() {
        select! {
            recv(done_rx) -> _ => Err(ClientError::Canceled),
            recv(timer) -> _ => Ok(()),
        }
    } else {
        let _ = timer.recv();
        Ok(())
    }
}

struct OsRandomReader;

impl Read for OsRandomReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        getrandom::fill(buf).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(buf.len())
    }
}

fn os_random_fill(buf: &mut [u8]) -> Result<(), ClientError> {
    getrandom::fill(buf).map_err(|e| ClientError::Other(format!("os csprng: {e}")))
}

fn random_duration(max: Duration) -> Duration {
    let max_nanos = max.as_nanos();
    if max_nanos == 0 {
        return Duration::ZERO;
    }
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        return Duration::ZERO;
    }
    let v = u128::from(u64::from_le_bytes(b));
    let rem = v.checked_rem(max_nanos).unwrap_or(0) as u64;
    Duration::from_nanos(rem)
}

/// Uniform random element in `[0, F)` where `F = 2^127 - 1`.
fn random_in_field() -> Result<FieldInt, ClientError> {
    let mut buf = Zeroizing::new([0u8; 16]);
    loop {
        os_random_fill(&mut *buf)?;
        buf[0] &= 0x7f;
        let val = u128::from_be_bytes(*buf);
        if val < F {
            let res = u128_to_field_int(val);
            buf.zeroize();
            return Ok(res);
        }
    }
}

fn field_int_to_u128(x: FieldInt) -> u128 {
    let b = x.to_be_bytes();
    let mut buf = [0u8; 16];
    let start = 16usize.saturating_sub(b.len());
    buf[start..].copy_from_slice(&b);
    u128::from_be_bytes(buf)
}

fn u128_to_field_int(x: u128) -> FieldInt {
    FieldInt::from_be_bytes(&x.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_local_fresh_gen_isolates_secrets_revealed_flag() {
        let pr = MsgMixPairReq {
            identity: [0x11; 33],
            expiry: 100,
            mix_amount: 100_000,
            script_class: String::from("P2PKH"),
            tx_version: 1,
            lock_time: 0,
            message_count: 1,
            input_value: 100_000,
            utxos: Vec::new(),
            change: None,
            flags: 0,
            pairing_flags: 0,
            signature: [0u8; 64],
        };
        let run0_template = Peer {
            jitter: Duration::ZERO,
            res_tx: None,
            priv_key: None,
            id: [0x11; 33],
            pr,
            coinjoin: None,
            secrets_revealed: Arc::new(AtomicBool::new(false)),
            run: PeerRunState::default(),
            remote: false,
            ctx: None,
        };

        // Run 0 shares the template's flag and marks secrets revealed during blame.
        let run0_peer = run0_template.clone_local(false);
        run0_peer.secrets_revealed.store(true, Ordering::Release);
        assert!(run0_template.secrets_revealed.load(Ordering::Acquire));

        // Run 1 (`fresh_gen = true`) gets a fresh AtomicBool so resetting it
        // inside `gen_dicemix_keys()` cannot clear Run 0's revealed flag.
        let run1_peer = run0_template.clone_local(true);
        assert!(!run1_peer.secrets_revealed.load(Ordering::Acquire));
        run1_peer.secrets_revealed.store(false, Ordering::Release);
        assert!(
            run0_template.secrets_revealed.load(Ordering::Acquire),
            "reformed run must not clear Run 0's secrets_revealed flag"
        );
    }

    #[test]
    fn pr_delay_window_never_overshoots_next_epoch() {
        let epoch = Duration::from_secs(180);
        let stage_timeout = Duration::from_secs(10);
        let max_jitter = Duration::from_secs(1);

        // Pick a timestamp 5s before an epoch boundary (inside the forbidden
        // send_before..send_after window: send_before = epoch - 11s).
        let base_epoch = go_truncate_unix_secs(1_798_176_000, 180) + 180;
        let now_sys = add_sys(UNIX_EPOCH, Duration::from_secs(base_epoch - 5));
        let (base_wait, span) = compute_pr_delay_window(now_sys, epoch, stage_timeout, max_jitter);

        // Must wait at least until send_after (+15s from now), and base_wait + span
        // must land exactly at the NEXT epoch's send_before (base_epoch + 180 - 11),
        // never overshooting into the next epoch's KE window!
        assert_eq!(base_wait, Duration::from_secs(15));
        let latest_send = add_sys(now_sys, base_wait + span);
        let next_send_before = add_sys(UNIX_EPOCH, Duration::from_secs(base_epoch + 180 - 11));
        assert_eq!(latest_send, next_send_before);
    }
}
