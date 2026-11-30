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
//! | `findEligibleOutputs`, `findEligibleOutputsAmount` | [`Wallet::find_eligible_outputs`], [`Wallet::find_eligible_outputs_amount`] | ported (the random phase and the shuffle drawn from one [`purse_snacl::RandomSource`] as Go draws from its generator; module `select`) |
//! | `reserveOutputs`, `ReserveOutputsForAmount` | [`Wallet::reserve_outputs`], [`Wallet::reserve_outputs_for_amount`] | ported |
//! | `SelectInputs` (`wallet/utxos.go`) | [`Wallet::select_inputs`] | ported (QK-0205 reproduced: the lock set is held and excludes nothing) |
//! | `Input` | [`Input`] | ported (amounts in atoms) |
//! | `confirmed`, `confirms`, `coinbaseMatured`, `ticketChangeMatured`, `ticketMatured`, `ticketExpired` | [`maturity`] | ported (`int32` arithmetic, wrapping as Go's) |
//! | `crypto/rand` as the wallet draws it | [`prng_source`], [`ProcessRandom`] | a [`Prng`](dcroxide_crypto::rand::Prng) or the process-wide generator bridged to the store's random source |
//! | `NetworkBackend` (interface), `FilterProof` | [`NetworkBackend`], [`FilterProof`] | ported (the nine methods, each taking a [`Ctx`]) |
//! | `Wallet.NetworkBackend`, `SetNetworkBackend` | [`Wallet::network_backend`], [`Wallet::set_network_backend`] | ported (`NoPeers` when none is set) |
//! | `OfflineNetworkBackend`, `errOfflineNetworkBackend` | [`OfflineNetworkBackend`], [`ERR_OFFLINE_NETWORK_BACKEND`] | ported |
//! | `deployments.Querier` | [`DeploymentsQuerier`], [`NetworkBackend::deployments_querier`] | ported (the hook; the activation checks that use it come later) |
//! | `mixing.Message` | [`MixMessage`] | the eight `wire.MsgMix*` messages |
//! | upstream `mockNetwork` (`network_test.go`) | `tests/upstream_network.rs` | ported (test code) |
//! | `SignTransaction`, `SignatureError` | [`Wallet::sign_transaction`], [`SignatureError`] | ported (spec 08 Q7 reproduced; the WIF values of QK-0201 redacted; an error for QK-0493's panic) |
//! | `CreateSignature` | [`Wallet::create_signature`] | ported (an index past the inputs: a signature without `SigHashAnyOneCanPay`, an `Invalid` error with it) |
//! | `secretSource` (`createtx.go`), `SecretsSource`, `Wallet.SecretsSource` | crate-internal, [`SecretsSource`], [`Wallet::secrets_source`] | ported (`purse_txauthor::SecretsSource`) |
//! | `signP2PKHMsgTx` | [`Wallet::sign_p2pkh_msg_tx`] | ported (QK-0266 reproduced; the previous outputs taken as `TxOut`s; a zero key refused, QK-0682) |
//! | `validateMsgTx`, `validateTxInput`, `sanityVerifyFlags`, `scriptVersionAssumed` | [`validate_msg_tx`], [`validate_tx_input`], [`SANITY_VERIFY_FLAGS`], [`SCRIPT_VERSION_ASSUMED`] | ported (Go's error log line not written: no logger before Phase 8) |
//! | `SignHashes` | [`Wallet::sign_hashes`] | ported (hashes of any length, as dcrd's `ecdsa.Sign` reads them: [`normalize_hash`]; a zero key refused, QK-0682) |
//! | `SignMessage` | [`Wallet::sign_message`] | ported (a zero key refused, QK-0682) |
//! | `VerifyMessage` | [`verify_message`] | ported (dcrd's `RecoverCompact` texts: [`recover_compact_error_text`]) |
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
//! - [`Wallet::sign_transaction`] redacts the WIF values Go prints in its
//!   missing-key error (QK-0201) and returns an error where Go indexes a
//!   previous transaction's outputs past their end and panics (QK-0493);
//!   [`Wallet::create_signature`] returns an `Invalid` error where Go's
//!   signature hash slices past the inputs under `SigHashAnyOneCanPay` and
//!   panics. `sign_transaction` signs through `purse_txauthor`'s bridge,
//!   inheriting its QK-0682, QK-0745 and QK-0746 divergences;
//!   `create_signature` signs with dcroxide's `raw_tx_in_signature`
//!   directly.
//! - Every signing call refuses a key of zero the address manager holds,
//!   with which Go signs (QK-0682, as `purse_txauthor` refuses it):
//!   [`Wallet::sign_hashes`], [`Wallet::sign_message`] and
//!   [`Wallet::create_signature`] return `invalid privkey`;
//!   [`Wallet::sign_p2pkh_msg_tx`] returns `txscript.SignatureScript:
//!   invalid privkey` where Go signs the input and returns nil;
//!   [`Wallet::sign_transaction`] records it for the input and leaves the
//!   input unsigned and unchecked, so the engine failure Go reports for
//!   the input it signed, which is also Go's fatal error, is absent.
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
//!
//! Signing (`tests/sign.rs`, `tests/message.rs`) is checked against the
//! pinned source and specs 06 and 08: every script class and hash type,
//! the supplied maps, the locked, imported-key and watching-only cases,
//! spec 08 Q7 reproduced, the two outcomes of `CreateSignature` past the
//! inputs, hash lengths and every `RecoverCompact` failure, and property
//! tests that every input the wallet signs verifies in dcroxide's script
//! engine and every message signature verifies for its address only. The
//! operation-script differential runs `SignTransaction`, `CreateSignature`,
//! `SignHashes`, `SignMessage` and `VerifyMessage` through Go's runner and
//! the Rust runner (ADR-0002, addendum "Signing";
//! `crates/purse-udb/tests/wallet_sign.rs`) on all four networks and a
//! watching-only wallet, every record equal but for the divergences above,
//! each shown beside Go's record. No operation runs `signP2PKHMsgTx`,
//! `validateMsgTx`, `validateTxInput` or the secrets sources themselves
//! (their key and script lookups are `SignTransaction`'s address-manager
//! path); they, and the QK-0682 refusal of [`Wallet::sign_p2pkh_msg_tx`],
//! are checked against the pinned source only.
//!
//! The selection wrappers (module `select`, [`maturity`]) are checked by
//! `tests/select.rs`: property tests over UTXO sets built in the store
//! (coinbase and stake outputs at and around maturity, locked outputs,
//! several accounts, an imported script, multisig, P2PK and foreign
//! scripts, unmined outputs and spends), in which `find_eligible_outputs`
//! and `reserve_outputs` are held to a model of Go's rules computed from
//! what the test wrote, not from the store's answers,
//! `find_eligible_outputs_amount` and `reserve_outputs_for_amount` to a
//! transliteration of Go's loop over that model drawing from a twin
//! stream, and `select_inputs` to the store's own input source made on a
//! twin stream; a transliteration test of Go's try and shuffle order
//! over a scripted byte stream; a pin of QK-0798 in QK-0781's store
//! state; and upstream's `TestCoinbaseMatured`,
//! `TestTicketMatured` and `TestTicketExpired`. `SelectInputs` and
//! `ReserveOutputsForAmount` also run against Go through the wallet
//! session's `wallet.select_inputs` and `wallet.reserve_outputs_for_amount`
//! (ADR-0002, addendum "The wallet's input selection"; hand-written,
//! corpus and generated scripts in `purse-udb`'s `tests/oracle.rs` and
//! `frozen.rs`), their records compared exactly, the bytes drawn
//! included; `find_eligible_outputs` and `reserve_outputs` have no such
//! operation, Go's package reaching them only through `Consolidate` and a
//! ticket purchase.

mod ctx;
mod lock;
pub mod maturity;
mod message;
mod network;
mod scripted;
mod secrets;
mod select;
mod sign;
mod wallet;

pub use ctx::{CANCELED, Cancel, Ctx};
pub use lock::{LockEvent, LockLog, Timeout};
pub use message::{
    SIGNED_MESSAGE_MAGIC, ZERO_KEY_TEXT, message_hash, normalize_hash, recover_compact_error_text,
    verify_message,
};
pub use network::{
    AgendaInfo, DeploymentsQuerier, ERR_OFFLINE_NETWORK_BACKEND, FilterProof, MixMessage,
    NetworkBackend, OfflineNetworkBackend, RescanSave,
};
pub use scripted::{FilterLoad, NOT_SCRIPTED_TEXT, ScriptedBackend, ScriptedError};
pub use secrets::SecretsSource;
pub use select::{Input, ProcessRandom, prng_source};
pub use sign::{
    PREV_OUTPUT_OUT_OF_RANGE, PrevScripts, REDACTED, SANITY_VERIFY_FLAGS, SCRIPT_VERSION_ASSUMED,
    SignatureError, outpoint_key, validate_msg_tx, validate_tx_input,
};
pub use wallet::{Config, LockedOutpoint, Wallet, create, create_watch_only};
