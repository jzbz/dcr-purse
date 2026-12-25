// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The [`Wallet`] value, its creation and opening, its configuration, the
//! relay fee, the network backend slot and the outpoint lock set
//! (`wallet/wallet.go`, `wallet/network.go:58-80`).

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_stake::TxType;
use dcroxide_txscript::stdscript;
use dcroxide_wire::BlockHeader;
use purse_chain::{DCP0001, DifficultyValidator, checkpoint_hash, checkpoint_heights};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_logging::SubsystemLogger;
use purse_mixclient::{Client as MixClient, MixPool, TestHooks};
use purse_snacl::{Limits, RandomSource};
use purse_store::{Hash32, Store};
use purse_udb::Manager;
use purse_udb::addrmgr::{BoxedRandom, ChainParams};
use purse_udb::txstore::{TxStore, check_decoded};
use purse_vsp::DialFn;

use crate::addresses::{Buffers, load_buffers};
use crate::ctx::{Cancel, Ctx};
use crate::lock::{LockLog, LockState, Timeout};
use crate::mixing::{MixSemaphores, WalletMixAdapter, WalletMixChain};
use crate::network::NetworkBackend;
use crate::notifications::{NotificationLimits, NotificationServer, WalletView};
use crate::notify::{NotificationSink, TxView};
use crate::policies::{StakeSettings, load_stake_settings};
use crate::tickets_utxos::StoreHeaderSource;
use crate::vsp::VspClient;

/// The options [`Wallet::open`] takes from dcrwallet's `Config`
/// (`wallet/wallet.go:183-204`) at this stage of the port.
///
/// Go's `PubPassphrase` and `Params` are arguments of [`Wallet::open`],
/// and its `DB` is the store handed to it. The voting, mixing, ticket,
/// coin type upgrade, VSP and dialer options come with the code that reads
/// them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `GapLimit`: the address gap limit (`--gaplimit`, default 20).
    pub gap_limit: u32,
    /// `AccountGapLimit` (a Go `int`): the account discovery gap limit
    /// (`--accountgaplimit`, default 10).
    pub account_gap_limit: i64,
    /// `RelayFee`: the initial relay fee per kB ([`Wallet::relay_fee`]).
    pub relay_fee: Amount,
    /// `AllowHighFees`: whether transactions with very large fees may be
    /// created and published ([`Wallet::allows_high_fees`]).
    pub allow_high_fees: bool,
    /// `WatchLast`: how many of each branch's last addresses the network
    /// filter watches (`--watchlast`).
    pub watch_last: u32,
    /// `DisableCoinTypeUpgrades`: when `true`, discovery never automatically
    /// upgrades a wallet from the legacy coin type to the SLIP0044 coin type.
    pub disable_coin_type_upgrades: bool,
    /// `VotingEnabled`: whether automatic stake voting is enabled.
    pub voting_enabled: bool,
    /// `MixingEnabled`: whether CoinShuffle++ mixing is enabled.
    pub mixing_enabled: bool,
    /// `ManualTickets`: whether ticket purchases require manual approval.
    pub manual_tickets: bool,
    /// `VSPMaxFee`: maximum acceptable VSP fee.
    pub vsp_max_fee: Amount,
    /// `MixSplitLimit`: maximum number of simultaneous mixes per amount
    /// (OQ6 (a), fixing quirk 36 across all loader paths).
    pub mix_split_limit: i64,
}

/// One locked outpoint as Go's `LockedOutpoints` reports it (dcrd's
/// `TransactionInput`): the output's amount, the transaction hash, the
/// output index and the tree, 1 for an output of a stake transaction.
///
/// Go reports the amount in coins (`Amount.ToCoin()`); the atoms are kept
/// here and converted by whoever renders them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockedOutpoint {
    /// The output's value.
    pub amount: Amount,
    /// The transaction hash.
    pub txid: Hash,
    /// The output index.
    pub vout: u32,
    /// 0 for a regular transaction's output, 1 for a stake transaction's.
    pub tree: i8,
}

/// The outpoint lock set, held: Go's `lockedOutpointMu` locked, released
/// when this is dropped. [`Wallet::hold_outpoints`] takes it.
///
/// Go's `findEligibleOutputs` and `findEligibleOutputsAmount` read
/// `w.lockedOutpoints` without locking it, their callers holding the
/// mutex from before their database transaction begins
/// (`wallet/createtx.go:92-97`, `:1670-1729`);
/// [`Wallet::find_eligible_outputs`] and
/// [`Wallet::find_eligible_outputs_amount`] take this as Go's functions
/// take that precondition.
pub struct HeldOutpoints<'a> {
    set: MutexGuard<'a, HashSet<(Hash, u32)>>,
}

impl HeldOutpoints<'_> {
    /// Whether the outpoint `hash:index`, of either tree, is locked.
    pub fn contains(&self, hash: &Hash, index: u32) -> bool {
        self.set.contains(&(*hash, index))
    }

    pub(crate) fn set(&self) -> &HashSet<(Hash, u32)> {
        &self.set
    }

    pub(crate) fn set_mut(&mut self) -> &mut HashSet<(Hash, u32)> {
        &mut self.set
    }
}

impl std::fmt::Debug for HeldOutpoints<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldOutpoints")
            .field("len", &self.set.len())
            .finish()
    }
}

/// dcrwallet's `Wallet` (`wallet/wallet.go:99-178`): the address manager
/// and the transaction store over the wallet's store, the chain
/// parameters, the configuration, the passphrase lock state, the relay
/// fee, the outpoint lock set and the network backend.
///
/// A `Wallet` is `Send` and `Sync`; its methods take `&self` and may be
/// called from any thread, as Go's methods may from any goroutine. Each
/// piece of state Go guards with its own mutex has its own here.
pub struct Wallet {
    store: Arc<Store>,
    manager: Arc<Manager>,
    tx_store: TxStore,
    params: Params,
    chain: ChainParams,
    difficulty: DifficultyValidator,
    gap_limit: u32,
    account_gap_limit: i64,
    watch_last: u32,
    allow_high_fees: bool,
    disable_coin_type_upgrades: bool,
    initial_height: i32,
    /// Go's `relayFee` under `relayFeeMu`.
    relay_fee: AtomicI64,
    /// Go's `disapprovePercent` (`wallet/wallet.go:207-215`).
    disapprove_percent: AtomicU32,
    /// Go's `votingEnabled` (`wallet/wallet.go:241-246`).
    voting_enabled: AtomicBool,
    /// Go's `manualTickets` (`wallet/wallet.go:5334-5336`).
    manual_tickets: AtomicBool,
    /// Go's `mixingEnabled` (`wallet/wallet.go`).
    mixing_enabled: bool,
    /// Go's `vspMaxFee` (`wallet/wallet.go`).
    vsp_max_fee: Amount,
    /// Go's `mixSplitLimit` (`wallet/wallet.go`).
    mix_split_limit: i64,
    /// Wallet-side StakeShuffle mixpool (`wallet/mixing.go`, Phase 11).
    pub(crate) mixpool: MixPool<WalletMixChain>,
    /// Running StakeShuffle client set during [`Wallet::run`].
    pub(crate) mix_client: Mutex<Option<Arc<MixClient<WalletMixAdapter>>>>,
    /// Per-denomination mix concurrency semaphores (`wallet.mixSems`).
    pub(crate) mix_sems: MixSemaphores,
    /// Optional `MIXC` subsystem logger forwarded into `mix_client`.
    pub(crate) mixc_log: Mutex<Option<SubsystemLogger>>,
    /// Optional test hooks forwarded into `mix_client`.
    pub(crate) mix_test_hooks: Mutex<Option<TestHooks>>,
    /// Optional mixed-ticket trickle override `(min, span)` for fast tests.
    pub(crate) mix_trickle_override: Mutex<Option<(Duration, Duration)>>,
    /// Go's `networkBackend` under `networkBackendMu`.
    network_backend: Mutex<Option<Arc<dyn NetworkBackend>>>,
    /// Go's `lockedOutpoints` under `lockedOutpointMu`: the key is the
    /// hash and index, the tree ignored (`wallet/wallet.go:94-97`).
    locked_outpoints: Mutex<HashSet<(Hash, u32)>>,
    /// Go's `recentlyPublished` under `recentlyPublishedMu`: the hashes of
    /// transactions the wallet published itself, which
    /// [`Wallet::add_transaction`] skips. Go adds to it in three places:
    /// `purchaseTickets` (`wallet/createtx.go:1476` and `:1588`) and
    /// `VoteOnOwnedTickets` (`wallet/chainntfns.go:883`). None of them is
    /// ported yet, so the set stays empty; neither the sends of `createtx`
    /// nor `PublishTransaction` add to it, as in Go.
    recently_published: Mutex<HashSet<Hash>>,
    /// Go's `NtfnServer` (`wallet/notifications.go`, ADR-0015 / D11).
    ntfn_server: NotificationServer,
    /// Optional test/recorder notification sink (OQ2 (a)); none until set.
    notification_sink: Mutex<Option<Arc<dyn NotificationSink>>>,
    /// Go's `addressBuffers` under `addressBuffersMu`. Taken after the
    /// store's write transaction wherever both are held (QK-0255).
    pub(crate) address_buffers: Mutex<Buffers>,
    /// Go's `defaultVoteBits`, `tspends`, and treasury policies under
    /// `stakeSettingsLock`.
    pub(crate) stake_settings: Mutex<StakeSettings>,
    /// Optional custom dialer for VSP HTTP/HTTPS connections (e.g. `--proxy`).
    dialer: Mutex<Option<DialFn>>,
    /// Optional `WLLT` subsystem logger for wallet runtime events.
    wallet_log: Mutex<Option<SubsystemLogger>>,
    /// Optional `VSPC` subsystem logger for VSP clients and jobs.
    vsp_log: Mutex<Option<SubsystemLogger>>,
    /// Go's `vspClients` map keyed by canonicalized base URL (Phase 9 OQ5 (a)).
    pub(crate) vsp_clients: Mutex<BTreeMap<String, Arc<VspClient>>>,
    /// Shared cancellation context bound to wallet shutdown for VSP jobs (OQ6 (a)).
    pub(crate) vsp_shutdown_ctx: Ctx,
    /// Cancel handle for `vsp_shutdown_ctx`, fired by `stop_vsp_clients` and `Drop`.
    pub(crate) vsp_shutdown_cancel: Mutex<Option<Cancel>>,
    lock: Arc<LockState>,
}

impl std::fmt::Debug for Wallet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wallet")
            .field("network", &self.chain.name)
            .field("gap_limit", &self.gap_limit)
            .field("account_gap_limit", &self.account_gap_limit)
            .field("watch_last", &self.watch_last)
            .field("allow_high_fees", &self.allow_high_fees)
            .field("relay_fee", &self.relay_fee())
            .finish_non_exhaustive()
    }
}

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `Create` (`wallet/wallet.go:5290-5313`): creates a wallet from
/// `seed` in `store`, which must hold no wallet, through
/// [`purse_udb::initialize()`].
///
/// With no seed, one of hdkeychain's recommended length (32 bytes) is
/// drawn from `rng` first, as Go draws it from its generator. Then the
/// seed's length is checked, and creation draws from `rng` as
/// [`purse_udb::initialize()`] does; `limits` bounds the network's scrypt
/// cost.
///
/// # Errors
///
/// Every error is wrapped in the operation `wallet.Create`: a failing
/// random source drawing the seed; a seed shorter than 16 or longer than
/// 64 bytes, hdkeychain's `seed length must be between 128 and 512 bits`;
/// then [`purse_udb::initialize()`]'s.
pub fn create<R: RandomSource + ?Sized>(
    store: &Store,
    params: &Params,
    pub_pass: &[u8],
    priv_pass: &[u8],
    seed: Option<&[u8]>,
    rng: &mut R,
    limits: &Limits,
) -> Result<(), AnyError> {
    const OP: Op = Op::new("wallet.Create");
    let generated;
    let seed = match seed {
        Some(seed) => seed,
        None => {
            generated =
                purse_hdkeychain::generate_seed(purse_hdkeychain::RECOMMENDED_SEED_LEN, |buf| {
                    rng.fill(buf)
                })
                .map_err(|err| match err {
                    purse_hdkeychain::SeedError::Rand(r) => {
                        AnyError::from(e!(OP, AnyError::new(r.message())))
                    }
                    other => e!(OP, AnyError::new(other.to_string())).into(),
                })?;
            &generated[..]
        }
    };
    if seed.len() < usize::from(purse_hdkeychain::MIN_SEED_BYTES)
        || seed.len() > usize::from(purse_hdkeychain::MAX_SEED_BYTES)
    {
        return Err(e!(
            OP,
            AnyError::foreign(purse_hdkeychain::Error::InvalidSeedLen)
        )
        .into());
    }
    let chain = ChainParams::from(params);
    purse_udb::initialize(store, &chain, seed, pub_pass, priv_pass, rng, limits).map_err(wrap(OP))
}

/// Go's `CreateWatchOnly` (`wallet/wallet.go:5315-5323`): creates a
/// watching-only wallet in `store` from an account's extended public key
/// (passed as bytes, unparsed, as Go passes its string), through
/// [`purse_udb::initialize_watch_only`].
///
/// # Errors
///
/// [`purse_udb::initialize_watch_only`]'s, wrapped in the operation
/// `wallet.CreateWatchOnly`.
pub fn create_watch_only<R: RandomSource + ?Sized>(
    store: &Store,
    params: &Params,
    hd_pub_key: &[u8],
    pub_pass: &[u8],
    rng: &mut R,
    limits: &Limits,
) -> Result<(), AnyError> {
    const OP: Op = Op::new("wallet.CreateWatchOnly");
    let chain = ChainParams::from(params);
    purse_udb::initialize_watch_only(store, &chain, hd_pub_key, pub_pass, rng, limits)
        .map_err(wrap(OP))
}

impl Wallet {
    /// Go's `Open` (`wallet/wallet.go:5338-5530`), the part this stage of
    /// the port has: the address manager ([`Manager::open`], drawing its
    /// hasher key from `rng`, which it keeps) and the transaction store
    /// ([`TxStore::new`]) of the wallet in `store`, the configuration, the
    /// relay fee, an empty outpoint lock set, no network backend, the
    /// address buffers of every BIP0044 account and every imported xpub or
    /// voting account (each branch's cursor at its last returned child
    /// minus its last used one, `wallet/wallet.go:5446-5494`), and the
    /// main chain tip's height as the initial height, in one read
    /// transaction.
    ///
    /// Not yet done here, each with the code that needs it: Go's
    /// `rollbackInvalidCheckpoints`, the vote bits and treasury policies, the
    /// testnet difficulty bound, the deployments table, the notification
    /// server and the mixing pool. Go runs its database migration and
    /// upgrades first; dcr-purse's store has neither (ADR-0013), so a
    /// store without a wallet fails with [`Manager::open`]'s error, which
    /// has not been compared with what Go's migration of an empty database
    /// gives.
    ///
    /// # Errors
    ///
    /// [`TxStore::new`]'s, [`Manager::open`]'s (a wrong public passphrase:
    /// `wallet.Open: invalid passphrase`) and the store's, wrapped in the
    /// operation `wallet.Open`.
    pub fn open(
        store: Arc<Store>,
        params: Params,
        pub_pass: &[u8],
        cfg: Config,
        rng: BoxedRandom,
        limits: Limits,
    ) -> Result<Wallet, AnyError> {
        Wallet::open_with_num_cpu(
            store,
            params,
            pub_pass,
            cfg,
            rng,
            limits,
            purse_snacl::num_cpu(),
        )
    }

    /// [`Wallet::open`] with `num_cpu` as the processor count the Argon2id
    /// parameters of new per-account passphrases record
    /// ([`Manager::with_num_cpu`]), where [`Wallet::open`] takes
    /// `purse_snacl::num_cpu()` and Go records `runtime.NumCPU()`. The
    /// oracle runner passes the script's `setup.ncpu`, as Go's runner
    /// injects it into the wallet copy.
    ///
    /// # Errors
    ///
    /// [`Wallet::open`]'s.
    pub fn open_with_num_cpu(
        store: Arc<Store>,
        params: Params,
        pub_pass: &[u8],
        cfg: Config,
        rng: BoxedRandom,
        limits: Limits,
        num_cpu: usize,
    ) -> Result<Wallet, AnyError> {
        const OP: Op = Op::new("wallet.Open");
        let difficulty = DifficultyValidator::new(params.clone()).map_err(wrap(OP))?;
        let chain = ChainParams::from(&params);
        let tx_store = TxStore::new(&chain).map_err(wrap(OP))?;

        // Open and authenticate the address manager (validating pub_pass and
        // wallet metadata) before any checkpoint rollback write transaction
        // can run, matching Go's `Open` sequence (`wallet/wallet.go:5421-5431`).
        let manager = store
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                Ok(Manager::open(&mut r, &chain, pub_pass, rng, limits)?.with_num_cpu(num_cpu))
            })
            .map_err(wrap(OP))?;

        // Roll back invalid checkpoints on Open, matching Go's
        // `rollbackInvalidCheckpoints` (`wallet/checkpoints.go:46-69`). Check
        // in a read view first so normal opens on short or non-checkpointed
        // chains do not take a write transaction unnecessarily.
        let checkpoints = checkpoint_heights(params.net);
        if !checkpoints.is_empty() {
            let needs_rollback = store
                .view(|tx| -> Result<bool, AnyError> {
                    let mut r = tx;
                    for &height in checkpoints {
                        match tx_store.get_main_chain_block_hash_for_height(&mut r, height) {
                            Ok(h) => {
                                if let Some(ckpt) = checkpoint_hash(params.net, height)
                                    && h.0 != ckpt.0
                                {
                                    return Ok(true);
                                }
                            }
                            Err(err) if err.is_kind(Kind::NotExist) => continue,
                            Err(err) => return Err(err),
                        }
                    }
                    Ok(false)
                })
                .map_err(wrap(OP))?;
            if needs_rollback {
                store
                    .update(|tx| -> Result<(), AnyError> {
                        for &height in checkpoints {
                            match tx_store.get_main_chain_block_hash_for_height(tx, height) {
                                Ok(h) => {
                                    if let Some(ckpt) = checkpoint_hash(params.net, height)
                                        && h.0 != ckpt.0
                                    {
                                        let _ = tx_store.rollback(tx, height)?;
                                    }
                                }
                                Err(err) if err.is_kind(Kind::NotExist) => continue,
                                Err(err) => return Err(err),
                            }
                        }
                        Ok(())
                    })
                    .map_err(wrap(OP))?;
            }
        }

        let (buffers, stake_settings, initial_height) = store
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let buffers = load_buffers(&manager, &mut r)?;
                let stake_settings = load_stake_settings(&params, &mut r)?;
                let (_, height) = tx_store.main_chain_tip(&mut r)?;
                Ok((buffers, stake_settings, height))
            })
            .map_err(wrap(OP))?;
        let manager = Arc::new(manager);
        let ntfn_server = NotificationServer::new(
            WalletView {
                store: Arc::clone(&store),
                manager: Arc::clone(&manager),
                tx_store: tx_store.clone(),
                params: params.clone(),
                gap_limit: cfg.gap_limit,
            },
            NotificationLimits::default(),
        );
        if cfg.mix_split_limit < 0 {
            return Err(e!(OP, Kind::Invalid, "mix split limit cannot be negative").into());
        }
        let mix_sems = MixSemaphores::new(usize::try_from(cfg.mix_split_limit).unwrap_or(0));
        let mixpool = MixPool::new(WalletMixChain::new(
            Arc::clone(&store),
            tx_store.clone(),
            params.clone(),
        ));
        let (vsp_shutdown_ctx, vsp_shutdown_cancel) = Ctx::background().with_cancel();
        Ok(Wallet {
            store,
            lock: Arc::new(LockState::new(Arc::clone(&manager))),
            manager,
            tx_store,
            params,
            chain,
            difficulty,
            gap_limit: cfg.gap_limit,
            account_gap_limit: cfg.account_gap_limit,
            watch_last: cfg.watch_last,
            allow_high_fees: cfg.allow_high_fees,
            disable_coin_type_upgrades: cfg.disable_coin_type_upgrades,
            initial_height,
            relay_fee: AtomicI64::new(cfg.relay_fee.0),
            disapprove_percent: AtomicU32::new(0),
            voting_enabled: AtomicBool::new(cfg.voting_enabled),
            manual_tickets: AtomicBool::new(cfg.manual_tickets),
            mixing_enabled: cfg.mixing_enabled,
            vsp_max_fee: cfg.vsp_max_fee,
            mix_split_limit: cfg.mix_split_limit,
            mixpool,
            mix_client: Mutex::new(None),
            mix_sems,
            mixc_log: Mutex::new(None),
            mix_test_hooks: Mutex::new(None),
            mix_trickle_override: Mutex::new(None),
            network_backend: Mutex::new(None),
            locked_outpoints: Mutex::new(HashSet::new()),
            recently_published: Mutex::new(HashSet::new()),
            ntfn_server,
            notification_sink: Mutex::new(None),
            address_buffers: Mutex::new(buffers),
            stake_settings: Mutex::new(stake_settings),
            dialer: Mutex::new(None),
            wallet_log: Mutex::new(None),
            vsp_log: Mutex::new(None),
            vsp_clients: Mutex::new(BTreeMap::new()),
            vsp_shutdown_ctx,
            vsp_shutdown_cancel: Mutex::new(Some(vsp_shutdown_cancel)),
        })
    }

    /// `DisableCoinTypeUpgrades` from the configuration passed to
    /// [`Wallet::open`].
    pub fn disable_coin_type_upgrades(&self) -> bool {
        self.disable_coin_type_upgrades
    }

    /// The wallet's store.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// The address manager.
    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    /// The transaction store.
    pub fn tx_store(&self) -> &TxStore {
        &self.tx_store
    }

    /// Go's `ChainParams`: the network parameters.
    pub fn chain_params(&self) -> &Params {
        &self.params
    }

    /// The chain difficulty validator (`purse-chain`), initialized at open.
    pub fn difficulty_validator(&self) -> &DifficultyValidator {
        &self.difficulty
    }

    /// Runs optional store- and transaction-store integrity checks
    /// (`ReadTx::check_records` and `purse_udb::txstore::check_decoded`) over
    /// a read snapshot.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CheckIntegrity` if any store invariant or encoded
    /// record check fails.
    pub fn check_integrity(&self) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.CheckIntegrity");
        self.store
            .view(|tx| -> Result<(), AnyError> {
                tx.check_records()
                    .map_err(|err| AnyError::from(err.to_purse_error()))?;
                let mut r = tx;
                check_decoded(&mut r).map_err(|err| AnyError::from(err.to_purse_error()))
            })
            .map_err(wrap(OP))
    }

    pub(crate) fn with_passphrase_write_lock<T>(&self, f: impl FnOnce() -> T) -> T {
        self.lock.with_passphrase_write_lock(f)
    }

    /// Go's `GapLimit`.
    pub fn gap_limit(&self) -> u32 {
        self.gap_limit
    }

    /// The account gap limit Go's wallet keeps (`accountGapLimit`).
    pub fn account_gap_limit(&self) -> i64 {
        self.account_gap_limit
    }

    /// The watch-last count Go's wallet keeps (`watchLast`).
    pub fn watch_last(&self) -> u32 {
        self.watch_last
    }

    /// Whether CoinShuffle++ mixing is enabled (`mixingEnabled`).
    pub fn mixing_enabled(&self) -> bool {
        self.mixing_enabled
    }

    /// Maximum acceptable VSP fee (`vspMaxFee`).
    pub fn vsp_max_fee(&self) -> Amount {
        self.vsp_max_fee
    }

    /// Maximum simultaneous mixes per amount (`mixSplitLimit`).
    pub fn mix_split_limit(&self) -> i64 {
        self.mix_split_limit
    }

    /// Go's `InitialHeight`: the main chain tip's height when the wallet
    /// was opened.
    pub fn initial_height(&self) -> i32 {
        self.initial_height
    }

    /// Go's `RelayFee`: the relay fee per kB used to build transactions.
    pub fn relay_fee(&self) -> Amount {
        Amount(self.relay_fee.load(Ordering::SeqCst))
    }

    /// Go's `SetRelayFee`. Any amount is taken, negative ones included, as
    /// in Go.
    pub fn set_relay_fee(&self, relay_fee: Amount) {
        self.relay_fee.store(relay_fee.0, Ordering::SeqCst);
    }

    /// Go's `AllowsHighFees` (`wallet/wallet.go:5094-5096`).
    pub fn allows_high_fees(&self) -> bool {
        self.allow_high_fees
    }

    /// Go's `DisapprovePercent` (`wallet/wallet.go:207-209`).
    pub fn disapprove_percent(&self) -> u32 {
        self.disapprove_percent.load(Ordering::SeqCst)
    }

    /// Go's `SetDisapprovePercent` (`wallet/wallet.go:213-215`).
    pub fn set_disapprove_percent(&self, percent: u32) {
        self.disapprove_percent.store(percent, Ordering::SeqCst);
    }

    /// Go's `VotingEnabled` (`wallet/wallet.go:241-246`).
    pub fn voting_enabled(&self) -> bool {
        self.voting_enabled.load(Ordering::SeqCst)
    }

    /// Enable or disable local voting mode (reported by `walletinfo`).
    pub fn set_voting_enabled(&self, enabled: bool) {
        self.voting_enabled.store(enabled, Ordering::SeqCst);
    }

    /// Go's `ManualTickets` (`wallet/wallet.go:5334-5336`).
    pub fn manual_tickets(&self) -> bool {
        self.manual_tickets.load(Ordering::SeqCst)
    }

    /// Set whether manual ticket mode is enabled (reported by `walletinfo`).
    pub fn set_manual_tickets(&self, manual: bool) {
        self.manual_tickets.store(manual, Ordering::SeqCst);
    }

    fn backend_slot(&self) -> MutexGuard<'_, Option<Arc<dyn NetworkBackend>>> {
        self.network_backend
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Go's `NetworkBackend` (`wallet/network.go:58-70`): the backend set
    /// with [`set_network_backend`](Self::set_network_backend).
    ///
    /// # Errors
    ///
    /// None set: kind `NoPeers`, `wallet.NetworkBackend: Decred network is
    /// unreachable`.
    pub fn network_backend(&self) -> Result<Arc<dyn NetworkBackend>, AnyError> {
        match &*self.backend_slot() {
            Some(n) => Ok(Arc::clone(n)),
            None => Err(e!(Op::new("wallet.NetworkBackend"), Kind::NoPeers).into()),
        }
    }

    /// Go's `SetNetworkBackend` (`wallet/network.go:72-78`); `None` clears
    /// it, as the syncers pass nil when they stop.
    pub fn set_network_backend(&self, n: Option<Arc<dyn NetworkBackend>>) {
        *self.backend_slot() = n;
    }

    /// Go's `Wallet.NtfnServer`: the wallet's [`NotificationServer`]
    /// (ADR-0015 / D11).
    pub fn ntfn_server(&self) -> &NotificationServer {
        &self.ntfn_server
    }

    /// Sets the receiver of the notifications the wallet sends (Go's
    /// `NotificationServer`, OQ2 (a)); `None` removes it. Without one,
    /// nothing is sent to the sink (subscribers on [`Self::ntfn_server`] are
    /// always notified). See [`NotificationSink`] for when it is called.
    pub fn set_notification_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        *self
            .notification_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = sink;
    }

    pub(crate) fn notification_sink(&self) -> Option<Arc<dyn NotificationSink>> {
        self.notification_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Dispatches an unmined-transaction notification to both
    /// [`Self::ntfn_server`] and any installed [`NotificationSink`].
    pub(crate) fn notify_unmined_transaction(
        &self,
        dbtx: &mut TxView<'_, '_>,
        details: &purse_udb::txstore::TxDetails,
    ) {
        self.ntfn_server.notify_unmined_transaction(dbtx, details);
        if let Some(sink) = self.notification_sink() {
            sink.unmined_transaction(dbtx, details);
        }
    }

    /// Dispatches a removed-transaction notification to both
    /// [`Self::ntfn_server`] and any installed [`NotificationSink`].
    pub(crate) fn notify_removed_transaction(&self, hash: &Hash) {
        self.ntfn_server.notify_removed_transaction(*hash);
        if let Some(sink) = self.notification_sink() {
            sink.removed_transaction(hash);
        }
    }

    /// Dispatches an account-properties notification to both
    /// [`Self::ntfn_server`] and any installed [`NotificationSink`].
    pub(crate) fn notify_account_properties(&self, props: &purse_udb::addrmgr::AccountProperties) {
        self.ntfn_server.notify_account_properties(props);
        if let Some(sink) = self.notification_sink() {
            sink.account_properties(props);
        }
    }

    /// Sets the custom dialer used by VSP HTTP/HTTPS clients (e.g. SOCKS5 proxy).
    pub fn set_dialer(&self, dialer: Option<DialFn>) {
        *self.dialer.lock().unwrap_or_else(PoisonError::into_inner) = dialer;
    }

    /// Returns the configured custom dialer for VSP HTTP/HTTPS clients, if any.
    pub fn dialer(&self) -> Option<DialFn> {
        self.dialer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Installs the `WLLT` subsystem logger used by ticket purchase, voting,
    /// and VSP payment helpers.
    pub fn set_wallet_logger(&self, log: Option<SubsystemLogger>) {
        *self
            .wallet_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = log;
    }

    /// Returns the installed `WLLT` subsystem logger, if any.
    pub fn wallet_logger(&self) -> Option<SubsystemLogger> {
        self.wallet_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Installs the `VSPC` subsystem logger used by newly created VSP clients.
    pub fn set_vsp_logger(&self, log: Option<SubsystemLogger>) {
        *self.vsp_log.lock().unwrap_or_else(PoisonError::into_inner) = log;
    }

    /// Returns the installed `VSPC` subsystem logger, if any.
    pub fn vsp_logger(&self) -> Option<SubsystemLogger> {
        self.vsp_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Go's `NextStakeDifficulty` (`wallet/difficulty.go:790-810`): computes
    /// the next required DCP0001 stake difficulty after the current main-chain
    /// tip header.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Deployment` (`"DCP0001 is not known to be active"`) when
    /// DCP0001 is not active at the tip height, or wraps header/difficulty
    /// errors in `wallet.NextStakeDifficulty`.
    pub fn next_stake_difficulty(&self) -> Result<Amount, AnyError> {
        const OP: Op = Op::new("wallet.NextStakeDifficulty");
        self.store
            .view(|tx| -> Result<Amount, AnyError> {
                let mut r = tx;
                let (tip_hash, tip_height) = self.tx_store.main_chain_tip(&mut r)?;
                if !DCP0001.active(tip_height, self.params.net) {
                    return Err(e!(Kind::Deployment, "DCP0001 is not known to be active").into());
                }
                let raw = self.tx_store.get_block_header(&mut r, &tip_hash)?;
                let (header, _) = BlockHeader::from_bytes(&raw.0)
                    .map_err(|err| AnyError::new(err.to_string()))?;
                let src = StoreHeaderSource::new(&self.tx_store, &mut r);
                self.difficulty
                    .next_required_dcp0001_pos_difficulty(&src, Some(&header), &[])
            })
            .map_err(wrap(OP))
    }

    /// Go's `NextStakeDifficultyAfterHeader` (`wallet/difficulty.go:812-835`):
    /// computes the next required DCP0001 stake difficulty after `header`.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Deployment` (`"DCP0001 is not known to be active"`) when
    /// DCP0001 is not active at `header.height`, or wraps errors in
    /// `wallet.NextStakeDifficultyAfterHeader`.
    pub fn next_stake_difficulty_after_header(
        &self,
        header: &BlockHeader,
    ) -> Result<Amount, AnyError> {
        const OP: Op = Op::new("wallet.NextStakeDifficultyAfterHeader");
        if !DCP0001.active(header.height as i32, self.params.net) {
            return Err(e!(OP, Kind::Deployment, "DCP0001 is not known to be active").into());
        }
        self.store
            .view(|tx| -> Result<Amount, AnyError> {
                let mut r = tx;
                let src = StoreHeaderSource::new(&self.tx_store, &mut r);
                self.difficulty
                    .next_required_dcp0001_pos_difficulty(&src, Some(header), &[])
            })
            .map_err(wrap(OP))
    }

    /// Adds `hash` to Go's `recentlyPublished` set (`wallet/createtx.go:1476`,
    /// `:1588`, `wallet/chainntfns.go:883`).
    pub(crate) fn mark_recently_published(&self, hash: Hash) {
        self.recently_published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(hash);
    }

    /// Removes a single `hash` from `recentlyPublished` (for example if publish
    /// fails after pre-marking).
    pub(crate) fn unmark_recently_published(&self, hash: &Hash) {
        self.recently_published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(hash);
    }

    /// Whether `hash` is in Go's `recentlyPublished` set.
    pub(crate) fn recently_published(&self, hash: &Hash) -> bool {
        self.recently_published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(hash)
    }

    /// Removes `hashes` from Go's `recentlyPublished` set after their blocks
    /// are attached in `ChainSwitch` (`wallet/chainntfns.go:283-290`).
    pub(crate) fn clear_recently_published(&self, hashes: &[Hash]) {
        if hashes.is_empty() {
            return;
        }
        let mut set = self
            .recently_published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for h in hashes {
            set.remove(h);
        }
    }

    /// Sets the hook that receives the lock state's log messages
    /// ([`LockEvent`](crate::LockEvent)); `None` removes it. Go logs them
    /// at info level; dcr-purse's logging comes in Phase 8, which installs
    /// its logger here.
    pub fn set_lock_log(&self, log: Option<LockLog>) {
        self.lock.set_log(log);
    }

    /// Go's `Unlock` (`wallet/wallet.go:1712-1744`; spec 06 §5.10):
    /// unlocks the wallet with `passphrase`, optionally only until
    /// `timeout` fires.
    ///
    /// - A watching-only wallet is refused.
    /// - An unlocked wallet and a different passphrase: the wallet is
    ///   locked and the call fails.
    /// - A locked wallet: the address manager is unlocked; any failure is
    ///   reported with kind `Passphrase`, whatever its cause.
    /// - On success the timeout is replaced as Go's
    ///   `replacePassphraseTimeout` does: ignored (and drained on a thread
    ///   of its own) when the wallet was already unlocked without one;
    ///   otherwise the armed timeout, if any, is cancelled, and a new one
    ///   armed when given, on a thread of its own that locks the wallet
    ///   when it fires.
    ///
    /// A timeout armed before a [`lock`](Self::lock) is not cancelled by
    /// it and still locks the wallet when it fires (spec 06 §10 Q5, open
    /// question Q2; reproduced until Phase 7 makes `Lock` cancel it, OQ10).
    ///
    /// # Errors
    ///
    /// Wrapped in the operation `wallet.Unlock`: a watching-only wallet,
    /// `watching only wallet: watching wallets can not be unlocked`; a
    /// different passphrase on an unlocked wallet, `invalid passphrase`; a
    /// wrong passphrase on a locked wallet, `invalid passphrase:
    /// secretkey.DeriveKey` (`::` between the two with the daemon's
    /// separator: the manager's error under kind `Passphrase`, its own
    /// `Passphrase` kind collapsed into the outer one, spec 06 §5.10); any
    /// other address manager failure (a private crypto key that does not
    /// open, kind `Crypto`, among them), kind `Passphrase` over it. If the
    /// operating system refuses a thread for the timeout task, the wallet
    /// is locked and the call fails with `cannot start the unlock timeout
    /// task: ...`, where Go's runtime would end the process (ADR-0008 item
    /// 4).
    pub fn unlock(&self, passphrase: &[u8], timeout: Option<Timeout>) -> Result<(), AnyError> {
        self.lock.unlock(passphrase, timeout)
    }

    /// Go's `Lock` (`wallet/wallet.go:1842-1849`): locks the address
    /// manager, which drops every private key it holds, those of accounts
    /// unlocked with their own passphrase included, on every call, the
    /// locked and watching-only cases too (QK-0160, a recorded divergence
    /// of `purse-udb` this inherits; `docs/PARITY.md`). Forgets the armed
    /// timeout without cancelling it (see [`unlock`](Self::unlock)).
    pub fn lock(&self) {
        self.lock.lock();
    }

    /// Go's `Locked`: whether the address manager is locked (always true
    /// for a watching-only wallet).
    pub fn locked(&self) -> bool {
        self.manager.is_locked()
    }

    /// Go's `Unlocked`.
    pub fn unlocked(&self) -> bool {
        !self.locked()
    }

    /// Go's `WatchingOnly`.
    pub fn watching_only(&self) -> bool {
        self.manager.watching_only()
    }

    /// Go's `UnlockAccount` (`wallet/wallet.go:1757-1762`): opens the
    /// private key of an account with its own passphrase, in one read
    /// transaction. Takes none of the wallet's passphrase locks and
    /// touches no timeout, as in Go.
    ///
    /// # Errors
    ///
    /// [`Manager::unlock_account`]'s, unwrapped, and the store's.
    pub fn unlock_account(&self, account: u32, passphrase: &[u8]) -> Result<(), AnyError> {
        self.store.view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            self.manager.unlock_account(&mut r, account, passphrase)
        })
    }

    /// Go's `SetAccountPassphrase` (`wallet/wallet.go:1751-1755`): seals
    /// an account's private key under a passphrase of its own, or under
    /// the wallet's again when `passphrase` is empty, in one write
    /// transaction committed on success. It draws what Go's draws, from
    /// the manager's random source ([`Manager::set_account_passphrase`]).
    ///
    /// # Errors
    ///
    /// [`Manager::set_account_passphrase`]'s, unwrapped, and the store's.
    pub fn set_account_passphrase(&self, account: u32, passphrase: &[u8]) -> Result<(), AnyError> {
        self.store.update(|tx| -> Result<(), AnyError> {
            self.manager.set_account_passphrase(tx, account, passphrase)
        })
    }

    /// Go's `LockAccount` (`wallet/wallet.go:1766-1770`): drops the
    /// private key of an account with its own passphrase, in one read
    /// transaction.
    ///
    /// # Errors
    ///
    /// [`Manager::lock_account`]'s, unwrapped, and the store's.
    pub fn lock_account(&self, account: u32) -> Result<(), AnyError> {
        self.store.view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            self.manager.lock_account(&mut r, account)
        })
    }

    pub(crate) fn outpoints(&self) -> MutexGuard<'_, HashSet<(Hash, u32)>> {
        self.locked_outpoints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the outpoint lock set and holds it until the returned value
    /// is dropped: Go's `lockedOutpointMu.Lock()`, for
    /// [`find_eligible_outputs`](Self::find_eligible_outputs) and
    /// [`find_eligible_outputs_amount`](Self::find_eligible_outputs_amount).
    ///
    /// Take it before beginning the store transaction those read through,
    /// as Go's callers lock the mutex before `walletdb.View` or
    /// `walletdb.Update`: [`add_transaction`](Self::add_transaction) holds
    /// the set while it waits for the store's write lock, so taking the set
    /// inside a write transaction (a [`Store::update`] closure) can
    /// deadlock against it. While it is held, every method of this wallet
    /// that takes the set waits: the outpoint locks and their readers,
    /// [`add_transaction`](Self::add_transaction),
    /// [`reserve_outputs`](Self::reserve_outputs),
    /// [`reserve_outputs_for_amount`](Self::reserve_outputs_for_amount),
    /// [`select_inputs`](Self::select_inputs),
    /// [`load_active_data_filters`](Self::load_active_data_filters),
    /// [`new_unsigned_transaction`](Self::new_unsigned_transaction),
    /// [`send_outputs`](Self::send_outputs) and
    /// [`send_outputs_with`](Self::send_outputs_with),
    /// [`send_outputs_to_treasury`](Self::send_outputs_to_treasury) and
    /// [`send_outputs_to_treasury_with`](Self::send_outputs_to_treasury_with),
    /// [`create_multisig_tx`](Self::create_multisig_tx) and
    /// [`create_multisig_tx_with`](Self::create_multisig_tx_with),
    /// [`consolidate`](Self::consolidate) and
    /// [`consolidate_with`](Self::consolidate_with), each for the whole
    /// call, and [`publish_transaction`](Self::publish_transaction) and
    /// [`publish_transaction_received`](Self::publish_transaction_received)
    /// for a transaction the wallet finds relevant; one called from the
    /// holding thread deadlocks, as Go's mutex does.
    pub fn hold_outpoints(&self) -> HeldOutpoints<'_> {
        HeldOutpoints {
            set: self.outpoints(),
        }
    }

    /// Go's `LockedOutpoint` (`wallet/wallet.go:4250-4257`): whether the
    /// outpoint `hash:index`, of either tree, is locked.
    pub fn locked_outpoint(&self, hash: &Hash, index: u32) -> bool {
        self.outpoints().contains(&(*hash, index))
    }

    /// Go's `LockOutpoint`: marks `hash:index` locked, so that new
    /// transactions do not spend it. Nothing is checked: an outpoint the
    /// wallet does not know may be locked, as in Go.
    pub fn lock_outpoint(&self, hash: &Hash, index: u32) {
        self.outpoints().insert((*hash, index));
    }

    /// Go's `UnlockOutpoint`.
    pub fn unlock_outpoint(&self, hash: &Hash, index: u32) {
        self.outpoints().remove(&(*hash, index));
    }

    /// Go's `ResetLockedOutpoints`: unlocks every outpoint.
    pub fn reset_locked_outpoints(&self) {
        self.outpoints().clear();
    }

    /// Go's `LockedOutpoints` (`wallet/wallet.go:4284-4354`): the locked
    /// outpoints whose transaction the store holds and whose output
    /// exists, with each output's amount and tree; for an `account_name`
    /// other than `""` and `"*"`, only those whose output script's first
    /// address belongs to the account of that name.
    ///
    /// Go copies the set under its lock and reads the store after, in one
    /// read transaction, as here. Go returns the outpoints in map order,
    /// which varies from call to call; here they are sorted by the map's
    /// key, the transaction hash in its internal byte order, then the
    /// index (ADR-0012 Rule 3(a)). A caller that lists hashes in display
    /// order, as the operation-script results do, sorts again.
    ///
    /// # Errors
    ///
    /// The transaction store's for a record that does not decode, and the
    /// store's; unwrapped, as in Go. A failing call returns the error
    /// alone, where Go returns with it the outpoints it had collected
    /// before the failure (QK-0179; `docs/PARITY.md`, `purse-wallet` item
    /// (3)); Go's JSON-RPC handler drops that partial list, so no client
    /// sees it.
    pub fn locked_outpoints(&self, account_name: &str) -> Result<Vec<LockedOutpoint>, AnyError> {
        let mut all: Vec<(Hash, u32)> = self.outpoints().iter().copied().collect();
        all.sort_unstable_by(|a, b| a.0.0.cmp(&b.0.0).then(a.1.cmp(&b.1)));
        let all_accts = account_name.is_empty() || account_name == "*";
        self.store.view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let mut out = Vec::with_capacity(all.len());
            for (hash, index) in all {
                let details = match self.tx_store.tx_details(&mut r, &Hash32(hash.0)) {
                    Ok(d) => d,
                    // Outpoints are not validated when locked.
                    Err(err) if err.is_kind(Kind::NotExist) => continue,
                    Err(err) => return Err(err),
                };
                let tx_out = &details.record.msg_tx().tx_out;
                let Some(output) = usize::try_from(index).ok().and_then(|i| tx_out.get(i)) else {
                    continue;
                };
                if !all_accts {
                    let (_, addrs) =
                        stdscript::extract_addrs(output.version, &output.pk_script, &self.params);
                    let Some(first) = addrs.first() else {
                        continue;
                    };
                    let op_acct = self
                        .manager
                        .addr_account(&mut r, first)
                        .and_then(|acct| self.manager.account_name(&mut r, acct))
                        .unwrap_or_default();
                    if op_acct != account_name.as_bytes() {
                        continue;
                    }
                }
                let tree = if details.record.tx_type() == TxType::Regular {
                    0
                } else {
                    1
                };
                out.push(LockedOutpoint {
                    amount: Amount(output.value),
                    txid: hash,
                    vout: index,
                    tree,
                });
            }
            Ok(out)
        })
    }
}

impl Drop for Wallet {
    fn drop(&mut self) {
        self.stop_vsp_clients();
        self.ntfn_server.close();
    }
}
