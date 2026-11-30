// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! dcrwallet's `wallet` package over `purse-udb` (brief section 5,
//! `purse-wallet`): the wallet skeleton Phase 4 needs before address
//! buffers and transaction construction (brief Phase 4, first item).
//!
//! It holds the [`Wallet`] value over the address manager and the
//! transaction store on `purse-store`, with the chain parameters and the
//! [`Config`] options read so far; wallet creation ([`create`],
//! [`create_watch_only`]) through `purse_udb::initialize` and
//! `initialize_watch_only`; opening ([`Wallet::open`]); the passphrase
//! lock state with an injected [`Timeout`]; the relay fee; the outpoint
//! lock set; and the [`NetworkBackend`] trait with the offline backend
//! and a scripted one for tests ([`ScriptedBackend`]).
//!
//! | Go (`wallet`) | Rust | Status |
//! |---|---|---|
//! | `Create` | [`create`] | ported (the seed-length check, then `purse_udb::initialize`) |
//! | `CreateWatchOnly` | [`create_watch_only`] | ported (through `purse_udb::initialize_watch_only`) |
//! | `Config` | [`Config`] | the options held so far: `GapLimit`, `AccountGapLimit`, `RelayFee`, `AllowHighFees`, `WatchLast` (the second and last kept for account discovery and the address watcher, which come later) |
//! | `Open` | [`Wallet::open`] | in progress: the managers, the configuration and the initial height; the address buffers and the rest come with the code that reads them |
//! | `Unlock`, `replacePassphraseTimeout`, `Lock` | [`Wallet::unlock`], [`Wallet::lock`] | ported (the timeout as a [`Timeout`]; the stale timeout of spec 06 Q2 reproduced) |
//! | `Locked`, `Unlocked`, `WatchingOnly` | [`Wallet::locked`], [`Wallet::unlocked`], [`Wallet::watching_only`] | ported |
//! | `UnlockAccount`, `LockAccount` | [`Wallet::unlock_account`], [`Wallet::lock_account`] | ported |
//! | `RelayFee`, `SetRelayFee`, `AllowsHighFees` | [`Wallet::relay_fee`], [`Wallet::set_relay_fee`], [`Wallet::allows_high_fees`] | ported |
//! | `GapLimit`, `InitialHeight`, `ChainParams` | [`Wallet::gap_limit`], [`Wallet::initial_height`], [`Wallet::chain_params`] | ported |
//! | `LockedOutpoint`, `LockOutpoint`, `UnlockOutpoint`, `ResetLockedOutpoints` | [`Wallet::locked_outpoint`], [`Wallet::lock_outpoint`], [`Wallet::unlock_outpoint`], [`Wallet::reset_locked_outpoints`] | ported (keyed by hash and index, the tree ignored) |
//! | `LockedOutpoints` | [`Wallet::locked_outpoints`] | ported (sorted by the map's key, where Go answers in map order; an error without the partial list) |
//! | `NetworkBackend` (interface), `FilterProof` | [`NetworkBackend`], [`FilterProof`] | ported (the nine methods, each taking a [`Ctx`]) |
//! | `Wallet.NetworkBackend`, `SetNetworkBackend` | [`Wallet::network_backend`], [`Wallet::set_network_backend`] | ported (`NoPeers` when none is set) |
//! | `OfflineNetworkBackend`, `errOfflineNetworkBackend` | [`OfflineNetworkBackend`], [`ERR_OFFLINE_NETWORK_BACKEND`] | ported |
//! | `deployments.Querier` | [`DeploymentsQuerier`], [`NetworkBackend::deployments_querier`] | ported (the hook; the activation checks that use it come later) |
//! | `mixing.Message` | [`MixMessage`] | the eight `wire.MsgMix*` messages |
//! | upstream `mockNetwork` (`network_test.go`) | `tests/upstream_network.rs` | ported (test code) |
//!
//! # Concurrency
//!
//! As ADR-0008 sets out: a synchronous API on OS threads, no runtime.
//! Each piece of state Go guards with a mutex of its own has one here,
//! taken in Go's order: Go's `passphraseUsedMu` before
//! `passphraseTimeoutMu` before the address manager's lock (spec 06
//! §7.1). An armed or ignored unlock timeout waits on a thread of its own,
//! as Go's waits on a goroutine; that thread holds the lock state (and the
//! address manager) until its timeout fires, so a wallet dropped while a
//! timeout is armed keeps its keys in memory until the timeout locks
//! them, as Go's goroutine keeps the wallet. Store transactions take no
//! context (ADR-0008 item 6); the network calls take a [`Ctx`], a minimal
//! context that moves to ADR-0008's context crate when that exists.
//!
//! # Divergences
//!
//! Each is tested and recorded in `docs/PARITY.md`, `purse-wallet`:
//!
//! - [`Wallet::lock`] inherits `purse-udb`'s QK-0160 divergence: the
//!   address manager drops every account key on every lock, also when
//!   the wallet is already locked or watching-only, where Go's refusal
//!   leaves accounts unlocked with their own passphrase open.
//! - A refused timeout thread locks the wallet and fails the unlock,
//!   where Go's runtime ends the process (ADR-0008 item 4); a refused
//!   drain thread drops the ignored timeout, so its sender fails instead
//!   of being read.
//! - [`Wallet::locked_outpoints`] is sorted by the map's key (the hash in
//!   its internal byte order, then the index) where Go answers in map
//!   order (ADR-0012 Rule 3(a)), reports amounts in atoms where Go's
//!   result type carries coins, and on a failure returns the error alone,
//!   where Go returns with it the outpoints collected before the failure
//!   (QK-0179).
//!
//! Reproduced until Phase 7 (OQ10, spec 06 §13 Q2: `Lock` is to cancel
//! an armed timeout from Phase 7, decided 2026-11-29): a timeout armed
//! before [`Wallet::lock`] is not cancelled by it and locks the wallet
//! when it fires, after any later unlock (spec 06 §10 Q5).
//!
//! # How it is verified
//!
//! Upstream's `TestLocking` (`wallet/locking_test.go`) and `mockNetwork`
//! (`wallet/network_test.go`) are ported (`tests/upstream_locking.rs`,
//! `tests/upstream_network.rs`), with timeouts driven through channels and
//! the lock events, never by sleeping; `tests/wallet.rs` covers creation,
//! opening, the relay fee, the outpoint lock set against a model, the
//! account locks, the stale timeout and the backends; and
//! `tests/refused_threads.rs` runs the timeouts in a process refused every
//! new thread (Linux, `prlimit --nproc=1`). The operation-script
//! differential runs the wallet session of ADR-0002 (its two addenda of
//! 2026-11-29) through Go's oracle runner, `tools/oracle/cmd/oprunner`,
//! which drives a copy of dcrwallet's wallet package with its clock and
//! randomness on the runner's seams, and through `purse-udb`'s
//! test runner over this crate (`crates/purse-udb/tests/support/runner/
//! walletops.rs`): `wallet.open` with every [`Config`] option and the
//! backend argument (`wallet.network_backend` reports the recording
//! backend it installed, or `NoPeers` with none), the configuration
//! readers, `Unlock` (with no
//! timeout, its log lines compared), `Lock`, `Locked`, the account locks
//! and the outpoint lock set, on all four networks, in hand-written
//! scripts, generated ones and a frozen generated set, every record and
//! export equal but for the QK-0160 records that
//! `wallet_lock_inherits_lock_all` pins (`crates/purse-udb/tests/
//! oracle.rs`, `frozen.rs`). The bytes each side draws are checked beside
//! each other: Go's `Open` draws a hasher key for each account with its
//! own passphrase, which this crate's opening does not (ADR-0002, addendum
//! of 2026-11-29, "Draws"). Timed unlocks are not in the differential.

mod ctx;
mod lock;
mod network;
mod scripted;
mod wallet;

pub use ctx::{CANCELED, Cancel, Ctx};
pub use lock::{LockEvent, LockLog, Timeout};
pub use network::{
    AgendaInfo, DeploymentsQuerier, ERR_OFFLINE_NETWORK_BACKEND, FilterProof, MixMessage,
    NetworkBackend, OfflineNetworkBackend, RescanSave,
};
pub use scripted::{FilterLoad, NOT_SCRIPTED_TEXT, ScriptedBackend, ScriptedError};
pub use wallet::{Config, LockedOutpoint, Wallet, create, create_watch_only};
