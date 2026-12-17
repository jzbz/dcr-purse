// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! dcrwallet's `wallet` package over `purse-udb` (brief section 5,
//! `purse-wallet`): the wallet skeleton, address buffers and gap policies,
//! input selection, signing and transaction construction (brief Phase 4).
//!
//! It holds the [`Wallet`] value over the address manager and the
//! transaction store on `purse-store`, with the chain parameters and the
//! [`Config`] options read so far; wallet creation ([`create`],
//! [`create_watch_only`]) through `purse_udb::initialize` and
//! `initialize_watch_only`; opening ([`Wallet::open`]); the passphrase
//! lock state with an injected [`Timeout`]; the relay fee; the outpoint
//! lock set; the [`NetworkBackend`] trait with the offline backend
//! and a scripted one for tests ([`ScriptedBackend`]); the unmined
//! record path ([`Wallet::add_transaction`]) with the
//! [`NotificationSink`] it notifies (OQ2 (a)); and transaction creation
//! and sends ([`Wallet::new_unsigned_transaction`],
//! [`Wallet::send_outputs`], [`Wallet::send_outputs_to_treasury`],
//! [`Wallet::publish_transaction`], [`Wallet::abandon_transaction`],
//! [`Wallet::set_published`]; module `createtx`); and the legacy
//! multisig and consolidation paths with the multisig helpers
//! ([`Wallet::create_multisig_tx`], [`Wallet::consolidate`],
//! [`Wallet::fetch_p2sh_multisig_output`],
//! [`Wallet::prepare_redeem_multisig_out_tx_output`]; modules `multisig`
//! and `consolidate`); and the individual split transaction a ticket
//! purchase funds its tickets from ([`Wallet::individual_split`]; module
//! `split`).
//!
//! | Go (`wallet`) | Rust | Status |
//! |---|---|---|
//! | `Create` | [`create`] | ported (the seed-length check, then `purse_udb::initialize`) |
//! | `CreateWatchOnly` | [`create_watch_only`] | ported (through `purse_udb::initialize_watch_only`) |
//! | `Config` | [`Config`] | the options held so far: `GapLimit`, `AccountGapLimit`, `RelayFee`, `AllowHighFees`, `WatchLast` (the second kept for account discovery, which comes later; the last read by the address watcher) |
//! | `Open` | [`Wallet::open`] | in progress: the managers, the configuration, the address buffers and the initial height; the rest comes with the code that reads it |
//! | `Unlock`, `replacePassphraseTimeout`, `Lock` | [`Wallet::unlock`], [`Wallet::lock`] | ported (the timeout as a [`Timeout`]; the stale timeout of spec 06 Q2 reproduced) |
//! | `Locked`, `Unlocked`, `WatchingOnly` | [`Wallet::locked`], [`Wallet::unlocked`], [`Wallet::watching_only`] | ported |
//! | `UnlockAccount`, `LockAccount` | [`Wallet::unlock_account`], [`Wallet::lock_account`] | ported |
//! | `SetAccountPassphrase` | [`Wallet::set_account_passphrase`] | ported (drawing what Go draws, through the address manager) |
//! | `RelayFee`, `SetRelayFee`, `AllowsHighFees` | [`Wallet::relay_fee`], [`Wallet::set_relay_fee`], [`Wallet::allows_high_fees`] | ported |
//! | `GapLimit`, `InitialHeight`, `ChainParams` | [`Wallet::gap_limit`], [`Wallet::initial_height`], [`Wallet::chain_params`] | ported |
//! | `LockedOutpoint`, `LockOutpoint`, `UnlockOutpoint`, `ResetLockedOutpoints` | [`Wallet::locked_outpoint`], [`Wallet::lock_outpoint`], [`Wallet::unlock_outpoint`], [`Wallet::reset_locked_outpoints`] | ported (keyed by hash and index, the tree ignored) |
//! | `LockedOutpoints` | [`Wallet::locked_outpoints`] | ported (sorted by the map's key, where Go answers in map order; an error without the partial list) |
//! | `findEligibleOutputs`, `findEligibleOutputsAmount` | [`Wallet::find_eligible_outputs`], [`Wallet::find_eligible_outputs_amount`] | ported (the random phase and the shuffle drawn from one [`purse_snacl::RandomSource`] as Go draws from its generator; the outpoint lock set Go's callers hold passed in held, [`HeldOutpoints`]; module `select`) |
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
//! | `addressBuffer`, `bip0044AccountData` | [`BranchCursor`], [`Wallet::address_buffer_state`] | ported (built at open for every BIP0044, imported xpub and voting account) |
//! | `nextAddress`, `accountBranchChildUpdates.UpdateDB` | [`AddressUpdates`], [`AccountBranchChildUpdates`] | ported, with OQ4 (b): `UpdateDB` raises the last returned child in the same transaction (QK-0253) |
//! | `WithGapPolicyError`, `WithGapPolicyIgnore`, `WithGapPolicyWrap` | [`GapPolicy`] | ported (the ignore policy with a gap limit of 0 a `Policy` error, QK-0270) |
//! | `NewExternalAddress`, `NewInternalAddress`, `NewChangeAddress`, `newChangeAddress`, `notVotingAcct` | [`Wallet::new_external_address`], [`Wallet::new_internal_address`], [`Wallet::new_change_address`], [`Wallet::new_change_address_with`] | ported |
//! | `AddressAtIdx`, `signingAddressAtIdx` | [`Wallet::address_at_idx`], [`Wallet::signing_address_at_idx`] | ported |
//! | `markUsedAddress` | [`Wallet::mark_used_address`] | ported |
//! | `BIP0044BranchNextIndexes`, `CurrentAddress` | [`Wallet::bip0044_branch_next_indexes`], [`Wallet::current_address`] | ported |
//! | `SyncLastReturnedAddress` | [`Wallet::sync_last_returned_address`] | ported, with OQ6 (b): memory changes only after the commit |
//! | `KnownAddress` (method and interface), `ImportedAddresses`, `AccountKind`, `xpubAddress` | [`Wallet::known_address`], [`KnownAddress`], [`Wallet::imported_addresses`], [`AccountKind`], [`XpubAddress`] | ported (the public key kept when the address is built, spec 10 quirk 37) |
//! | `AccountName` | [`Wallet::account_name`] | ported |
//! | `p2PKHChangeSource`, `p2PKHTreasuryChangeSource` | [`P2pkhChangeSource`], [`P2pkhTreasuryChangeSource`] | ported (`purse_txauthor::ChangeSource`) |
//! | `deriveChildAddresses`, `deriveChildAddress`, `deriveBranches`, `compat.HD2Address` | [`derive_child_addresses`], [`derive_child_address`], [`derive_branches`], [`hd_to_address`] | ported |
//! | `watchHDAddrs`, `RescanPoint` | [`Wallet::watch_hd_addrs`], [`Wallet::rescan_point`] | ported, with the `--watchlast` fix (QK-0138, QK-0248) |
//! | `LoadActiveDataFilters` | [`Wallet::load_active_data_filters`] | ported (the info log lines not emitted) |
//! | upstream `mockNetwork` (`network_test.go`) | `tests/upstream_network.rs` | ported (test code) |
//! | `SignTransaction`, `SignatureError` | [`Wallet::sign_transaction`], [`SignatureError`] | ported (spec 08 Q7 reproduced; the WIF values of QK-0201 redacted; an error for QK-0493's panic) |
//! | `CreateSignature` | [`Wallet::create_signature`] | ported (an index past the inputs: a signature without `SigHashAnyOneCanPay`, an `Invalid` error with it) |
//! | `secretSource` (`createtx.go`), `SecretsSource`, `Wallet.SecretsSource` | crate-internal, [`SecretsSource`], [`Wallet::secrets_source`] | ported (`purse_txauthor::SecretsSource`) |
//! | `signP2PKHMsgTx` | [`Wallet::sign_p2pkh_msg_tx`] | ported (QK-0266 reproduced; the previous outputs taken as `TxOut`s; a zero key refused, QK-0682) |
//! | `validateMsgTx`, `validateTxInput`, `sanityVerifyFlags`, `scriptVersionAssumed` | [`validate_msg_tx`], [`validate_tx_input`], [`SANITY_VERIFY_FLAGS`], [`SCRIPT_VERSION_ASSUMED`] | ported (Go's error log line not written: no logger before Phase 8) |
//! | `SignHashes` | [`Wallet::sign_hashes`] | ported (hashes of any length, as dcrd's `ecdsa.Sign` reads them: [`normalize_hash`]; a zero key refused, QK-0682) |
//! | `SignMessage` | [`Wallet::sign_message`] | ported (a zero key refused, QK-0682) |
//! | `VerifyMessage` | [`verify_message`] | ported (dcrd's `RecoverCompact` texts: [`recover_compact_error_text`]) |
//! | `AddTransaction` with a nil block hash (`wallet/chainntfns.go:318-436`) | [`Wallet::add_transaction`], [`Wallet::add_transaction_received`] | ported (the received time from the system clock, or given; the block-hash argument and the mined branch are Phase 5's; module `unmined`) |
//! | `processTransactionRecord`, its header-less branch (`:438-676`) | crate-internal (`recordAuthoredTx` and `PublishTransaction` record through it) | ported (QK-0219, QK-0801, QK-0802, QK-0803 reproduced) |
//! | `recentlyPublished` | crate-internal | the set `AddTransaction` reads; Go fills it in `purchaseTickets` (`wallet/createtx.go:1476`, `:1588`) and `VoteOnOwnedTickets` (`wallet/chainntfns.go:883`), none of them ported yet, so it stays empty (the sends and `PublishTransaction` do not add to it, as in Go) |
//! | `OutputSelectionAlgorithm`, `NewUnsignedTransaction` (`wallet/createtx.go:59-161`) | [`OutputSelectionAlgorithm`], [`Wallet::new_unsigned_transaction`] | ported (QK-0261 and spec 10 quirks 7, 9 and 10 reproduced; an unknown algorithm unrepresentable, ADR-0012 Rule 4; module `createtx`) |
//! | `checkHighFees` | [`Wallet::check_high_fees`] | ported |
//! | `authorTx`, `recordAuthoredTx`, `publishAndWatch` | crate-internal | ported (one stream for the selection, then the change position; the inputs held in the lock set from authoring through recording, QK-0259's design row; QK-0796 reproduced; Go's log lines not written) |
//! | `SendOutputs`, `SendOutputsToTreasury` | [`Wallet::send_outputs`], [`Wallet::send_outputs_with`], [`Wallet::send_outputs_to_treasury`], [`Wallet::send_outputs_to_treasury_with`] | ported (QK-0204 reproduced; the stream and the received time given to the `_with` forms) |
//! | `AbandonTransaction`, `PublishTransaction`, `SetPublished`, `isRelevantTx` | [`Wallet::abandon_transaction`], [`Wallet::publish_transaction`], [`Wallet::publish_transaction_received`], [`Wallet::set_published`] | ported (QK-0203 and QK-0214 reproduced; `isRelevantTx` crate-internal) |
//! | `CreateMultisigTx`, `txToMultisig`, `insertMultisigOutIntoTxMgr`, `CreatedTx` | [`Wallet::create_multisig_tx`], [`Wallet::create_multisig_tx_with`], [`CreatedTx`], [`multisig_fee_allowance`] | ported, with OQ5 (b): the transaction and its credits recorded before the publish (QK-0264, QK-0797), and OQ7 (c): no step after the publish rolls back (QK-0793); QK-0806 and QK-0808 reproduced; module `multisig` |
//! | `Consolidate`, `compressWallet`, `insertIntoTxMgr`, `insertCreditsIntoTxMgr` | [`Wallet::consolidate`], [`Wallet::consolidate_with`] | ported (QK-0265 reproduced; QK-0795's negative count `InsufficientBalance`, ADR-0012 Rule 2(a), and a count past Go's allocation limit consolidated, decided 2026-12-02; OQ7 (c)); module `consolidate` |
//! | `FetchP2SHMultiSigOutput`, `PrepareRedeemMultiSigOutTxOutput`, `P2SHMultiSigOutput`, `BlockIdentity`, `OutputRedeemer` | [`Wallet::fetch_p2sh_multisig_output`], [`Wallet::prepare_redeem_multisig_out_tx_output`], [`P2shMultiSigOutput`], [`BlockIdentity`], [`OutputRedeemer`] | ported (spec 10 quirk 44 reproduced) |
//! | `individualSplit` (`wallet/createtx.go:1095-1150`), the fields of `PurchaseTicketsRequest` it reads, the per-ticket amount of `purchaseTickets` (`:1219-1242`) | [`Wallet::individual_split`], [`Wallet::individual_split_with`], [`PurchaseTicketsRequest`], [`needed_per_ticket`] | ported (QK-0272 fixed: an unsigned split writes its change row in a write transaction of its own; the request type the subset Phase 9 extends; `makeTicket`, `mixedSplit`, `purchaseTickets` and the vote builder not ported, OQ9 (a); module `split`) |
//! | `NotificationServer.notifyRemovedTransaction` (the sending side) | [`NotificationSink::removed_transaction`] | the hash passed after the abandon commits; recorded by [`RecordingSink`] |
//! | `NotificationServer.notifyUnminedTransaction` (the sending side) | [`NotificationSink`], [`TxView`], [`RecordingSink`], [`Notification`], [`Wallet::set_notification_sink`] | both of Go's arguments passed (a read-only view of the open write transaction, and the details), the details recorded; the server and the comparison with Go are Phase 5's |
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
//! The outpoint lock set is taken before any store transaction begun while
//! it is held, as Go locks `lockedOutpointMu` before its `walletdb.View`
//! or `walletdb.Update`. The unmined record path holds it from before its
//! write transaction to the commit, and so holds it while it waits for
//! the store's write lock; [`Wallet::reserve_outputs`],
//! [`Wallet::reserve_outputs_for_amount`], [`Wallet::select_inputs`] and
//! the outpoint loads of [`Wallet::load_active_data_filters`] hold it
//! around a read transaction. [`Wallet::find_eligible_outputs`] and
//! [`Wallet::find_eligible_outputs_amount`], which Go calls with the mutex
//! already held and which read through a transaction their caller passes,
//! take the set from their caller ([`HeldOutpoints`], from
//! [`Wallet::hold_outpoints`]), held from before that transaction began.
//! Taking the set inside a write transaction (a `Store::update` closure)
//! reverses that order and can deadlock against the unmined record path;
//! `tests/unmined.rs` runs the selection inside a write transaction
//! against concurrent records in Go's order. The [`NotificationSink`] is
//! called inside the record path's transaction with the lock set held, so
//! a sink reads that transaction through the [`TxView`] it is passed and
//! must not call the wallet's methods that take the lock set or begin a
//! store transaction.
//!
//! A send ([`Wallet::send_outputs`], [`Wallet::send_outputs_to_treasury`])
//! takes the lock set before its authoring's read transaction and holds
//! it, with the inputs it chose in it, until its record's write
//! transaction has ended, where Go releases the set and the inputs
//! between the two (QK-0259, the design row of spec 10 §12 question 9;
//! `docs/PARITY.md`): the lock set, then a store transaction, then the
//! address-buffer lock, the order the record path uses. The publish and
//! the abandon of a failed publish come after, with no lock held.
//! [`Wallet::new_unsigned_transaction`] holds the set across its read
//! transaction and its change row's write transaction, as Go does;
//! [`Wallet::publish_transaction`] takes it around its record only.
//! [`Wallet::individual_split`] issues its split address first, in a
//! write transaction of its own with no lock set held, then authors and
//! records as a send does; with `dont_sign_tx` the set is released when
//! authoring ends.
//!
//! # Divergences
//!
//! Each is tested and recorded in `docs/PARITY.md`, `purse-wallet`:
//!
//! - Issuing an address records the branch's last returned child in the
//!   same write transaction (OQ4 (b), QK-0253), so a reopened wallet
//!   issues the child after the last one it handed out, where dcrwallet
//!   at the pin issues them again; it also keeps the addresses issued
//!   under the ignore policy watched after a restart (QK-0792).
//! - [`Wallet::sync_last_returned_address`] changes the cursor only after
//!   its write has committed (OQ6 (b)), where Go moves it first.
//! - The ignore policy with a gap limit of 0 fails with kind `Policy`
//!   where Go divides by zero (QK-0270, ADR-0012 Rule 2).
//! - [`Wallet::watch_hd_addrs`] loads the gap range of a branch that has
//!   returned no address when `watch_last` is set, where Go's unsigned
//!   subtraction wraps and loads none of it (QK-0138, QK-0248).
//! - The store's write transaction is taken before the address-buffer
//!   lock at every site (QK-0255).
//! - A send holds its inputs in the outpoint lock set from authoring
//!   through recording (QK-0259, a design row: only a concurrent caller,
//!   waiting longer, can tell).
//! - [`Wallet::create_multisig_tx`] records its transaction and credits
//!   before the publish, in the same write transaction (OQ5 (b), QK-0264
//!   quirk 28, QK-0797), where Go records the multisig output's row only;
//!   the bytes do not change. An output of no value is not credited, as
//!   Go's `processTransactionRecord` does not credit it when the
//!   transaction comes back.
//! - A failure after the publish in [`Wallet::create_multisig_tx`] or
//!   [`Wallet::consolidate`] commits the write transaction and returns
//!   Go's error (OQ7 (c), QK-0793), where Go's rollback can remove the
//!   change address's row while the network has the transaction.
//! - [`Wallet::consolidate`] with a negative count returns Go's result
//!   for 0, `InsufficientBalance`, where Go panics, and bounds its
//!   preallocation by the eligible outputs, so that a count Go cannot
//!   allocate (above 2^45 on a 64-bit host, where Go panics) consolidates
//!   every eligible output and publishes (QK-0795, ADR-0012 Rule 2; that
//!   success kept, decided 2026-12-02).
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
//! Left to the JSON-RPC layer (Phase 7, decided 2026-12-02):
//! [`Wallet::create_multisig_tx`] takes, as Go's does, any amount, and any
//! threshold and number of keys `MultiSigScriptV0` builds a script of: a
//! threshold of 0 and more than 16 keys among them, a negative threshold
//! and one above the number of keys not. `sendtomultisig` is to reject a
//! negative amount (QK-0505, QK-0806), an amount above the network's
//! maximum atoms (QK-0808), and an `nrequired` outside 1 to 16 and more
//! than 16 keys (QK-0807).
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
//! oracle.rs`, `frozen.rs`). The bytes each side draws are compared for
//! every operation: opening draws the manager's hasher key and, through
//! the address manager, 32 bytes for each account with its own passphrase
//! as the address buffers load it, as Go's `Open` does, and
//! [`Wallet::set_account_passphrase`] draws Go's bytes in Go's order
//! (`tests/draws.rs`; ADR-0002, addendum of 2026-11-29, "Draws", its
//! dated note); the test runner feeds the wallet Go's stream, and the
//! exports are compared unmasked as well. Timed unlocks are not in the
//! differential.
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
//! each shown beside Go's record. `signP2PKHMsgTx`, `validateMsgTx`,
//! `validateTxInput` and the crate-internal secrets source have no
//! operation of their own; they run in the differential through the
//! unmined record, send, multisig and consolidation operations below. The
//! exported [`SecretsSource`] and the QK-0682 refusal of
//! [`Wallet::sign_p2pkh_msg_tx`] are checked against the pinned source
//! only.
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
//!
//! The unmined record path ([`Wallet::add_transaction`]) is checked by
//! `tests/unmined.rs` against the pinned source: credits to every account
//! kind with their accounts and change flags, the addresses marked used
//! and the branches synced, ticket commitments, votes and revocations
//! keeping their inputs locked, treasury spends and orphan votes dropped,
//! the input checks (the wrong tree, a failing script), multisig
//! signature scripts importing their script with its filter load,
//! multisig outputs recorded (only for a script with a key the wallet
//! holds) and spent (the spending input's index kept), duplicates
//! unmined and mined, double spends, a failure after the lock set
//! changed (QK-0802), a watching-only wallet, the notifications and the
//! lock order against selection inside a write transaction; and a
//! property test
//! (`PURSE_WALLET_UNMINED_SCRIPTS` sequences, 8 by default) holding
//! generated transactions to a model of Go's rules computed from what the
//! test wrote. It also runs against Go through the wallet session's
//! `wallet.add_transaction` (ADR-0002, addendum "The wallet's unmined
//! record path"; hand-written, corpus and generated scripts in
//! `purse-udb`'s `tests/oracle.rs` and `frozen.rs`), every record compared
//! exactly, the recording backend's filter loads and the bytes drawn
//! included, and every export; the Rust runner holds the notifications to
//! Go's rule, which Go's runner, with no client on its notification
//! server, cannot show.
//!
//! Transaction creation and the sends (module `createtx`) are checked by
//! `tests/createtx.rs` against the pinned source: a model of Go's
//! `authorTx` over a twin of the random stream (the store's input source
//! on the twin, the change address from the buffers, `purse_txauthor`'s
//! loop, then `rand.Int32N` drawn with dcroxide's own `Prng::int32n`)
//! holds the published transaction's outputs, their order and its inputs,
//! and the bytes drawn, in sends over random UTXO sets, fees, confirmation
//! counts and accounts (`PURSE_WALLET_CREATETX_SCRIPTS` sends, 12 by
//! default), double spends of QK-0105's unmined credits refused by the
//! record included; targeted tests cover the output check before any
//! draw, the high-fee guard after signing (and the option that skips it),
//! a locked and a watching-only wallet, an insufficient balance, the
//! record, a failed publish abandoning the transaction, no backend
//! (QK-0204), the change cursor left advanced by failures (QK-0796),
//! treasury adds, `NewUnsignedTransaction`'s account check (QK-0261), its
//! algorithms, the caller's sources and its error gap policy,
//! `AbandonTransaction`, `PublishTransaction` with each of `isRelevantTx`'s
//! branches (the final push of any signature script, QK-0214),
//! `SetPublished`, a failed record releasing the inputs, and the lock order with sends on several
//! threads; unit tests pin the inputs held from authoring to the record
//! (QK-0259) and the change position drawn as `Int32N`. In the
//! operation-script differential (ADR-0002, addendum "The wallet's
//! transaction creation and sends"): `SendOutputs`,
//! `SendOutputsToTreasury`, `NewUnsignedTransaction`, `PublishTransaction`,
//! `AbandonTransaction` and `SetPublished`, over the recording backend with
//! scripted publish failures, in the hand-written scripts `79` to `83` of
//! `purse-udb` (the four networks and a watching-only wallet; OQ4 (b)
//! stated in them after each `NewUnsignedTransaction` with the wallet's
//! change source) and in generated scripts
//! (`generated_wallet_send_scripts_match_go`), every transaction, published
//! transaction, filter load and bytes-drawn count compared exactly, and
//! every export; the hand-written scripts reach each of `isRelevantTx`'s
//! branches and the treasury change source's error gap policy, and they
//! confirm QK-0214, QK-0796, QK-0804 and QK-0805.
//!
//! The multisig and consolidation paths (modules `multisig` and
//! `consolidate`) are checked by `tests/multisig.rs` against the pinned
//! source: models of Go's `txToMultisigInternal` (over a twin of the
//! stream: inputs, outputs, their order and the bytes drawn) and
//! `compressWalletInternal` in property tests over random UTXO sets,
//! amounts, keys, fees, counts and change addresses on simnet wallets
//! given each network magic (`PURSE_WALLET_MULTISIG_SCRIPTS` cases, 12 by
//! default); targeted tests of each step and failure (the allowance by
//! magic, no backend, a locked and a watching-only wallet, the script's
//! errors, change with no dust test, the mainnet size cap, counts of 0,
//! below 0 and past the eligible outputs, the dust refusal, a script
//! `AddMultisigOut` refuses (QK-0807), an amount of 0 and a negative one
//! (QK-0797, QK-0806), the redeem
//! path through `FetchP2SHMultiSigOutput`, `PrepareRedeemMultiSigOutTxOutput`
//! and [`Wallet::sign_transaction`], no notification, and the lock order
//! against sends on other threads) with the store and memory after each;
//! and the unit tests of the two modules, which inject a record failure
//! before and after the publish. In the operation-script differential
//! (ADR-0002, addendum "The wallet's multisig and consolidation paths"):
//! `CreateMultisigTx`, `Consolidate`, `FetchP2SHMultiSigOutput` and
//! `PrepareRedeemMultiSigOutTxOutput`, over the recording backend with
//! scripted publish and filter-load failures, in the hand-written scripts
//! `84` to `88` of `purse-udb` (the four networks, the mainnet size cap and
//! a watching-only wallet) and in generated scripts
//! (`generated_wallet_multisig_scripts_match_go`), every transaction,
//! published transaction, filter load and bytes-drawn count compared
//! exactly, and every export, with OQ5 (b) stated in the scripts (each
//! successful multisig send followed by the transaction coming back,
//! `wallet.add_transaction`, amounts of 0 among them);
//! `multisig_sends_record_where_go_does_not`,
//! `a_failure_after_the_multisig_publish_commits_where_go_rolls_back`,
//! `an_unrecordable_multisig_script_commits_where_go_rolls_back`,
//! `a_zero_value_multisig_output_is_credited_on_neither_side` and
//! `a_negative_multisig_output_is_credited_as_go_credits_it`
//! in `purse-udb`'s `tests/oracle.rs` show Go's state beside dcr-purse's
//! for OQ5 (b) and OQ7 (c), and
//! `a_consolidation_count_past_gos_allocation_limit_publishes_where_go_panics`
//! for QK-0795's counts past Go's allocation limit. They confirm QK-0264,
//! QK-0265, QK-0793, QK-0795, QK-0796, QK-0797, QK-0806, QK-0807 and
//! QK-0808, and the gap policies of both change sources (a session with a
//! gap limit of 2 in the scripts `84` to `87`). Consolidate's half of OQ7 (c)
//! needs a store failure after the publish, which no script reaches; the
//! unit tests above cover it.
//!
//! The individual split (module `split`) is checked by `tests/split.rs`
//! against the pinned source: a model of Go's `individualSplit` (the split
//! and change addresses from the address buffers under the wrap gap
//! policy, the store's input source on a twin of the stream,
//! `purse_txauthor`'s loop, no change position) holds the transaction's
//! outputs, their order and its inputs, and the bytes drawn, in splits
//! over random UTXO sets, counts, ticket prices, fees, confirmation
//! counts, accounts, caller locks, `dont_sign_tx` and refused publishes
//! (`PURSE_WALLET_SPLIT_SCRIPTS` cases, 12 by default); targeted tests
//! cover splits without change, a count of 0 with and without a relay fee,
//! output totals at the ends of `int64` (QK-0744, QK-0753), many outputs,
//! the size limit, both wrap gap policies at a gap limit of 2, a locked
//! and a watching-only wallet, the high-fee guard, minimum confirmations,
//! locked outputs, a refused publish (QK-0804), no backend (QK-0204),
//! refused filter loads, the imported account and splits on several
//! threads; the unit tests in `src/split.rs` pin QK-0272's fix and Go's
//! per-ticket amount. No upstream test exercises `individualSplit` at the
//! pin. It runs against Go in the operation-script differential
//! (`wallet.individual_split`, whose Go side is a test helper of the
//! runner's copy of the wallet package; ADR-0002, addendum "The wallet's
//! individual split transactions"): the hand-written scripts `89` to `94`
//! of `crates/purse-udb/tests/data/opscripts` (the four networks, a
//! watching-only wallet, failing filter loads) and generated scripts, the
//! transactions, the published transactions, the filter loads, the bytes
//! drawn and the exports equal, with OQ4 (b) and QK-0272 stated in the
//! scripts for the split addresses of splits that fail, stay unsigned, or
//! succeed without an output to credit, and for the change addresses of
//! unsigned splits.
//!
//! The address buffers and issuance: upstream's `TestAddresses` (the
//! wallet-level part) and `TestAccountIndexes` (`wallet/addresses_test.go`)
//! are ported (`tests/upstream_addresses.rs`); `tests/addresses.rs` covers
//! the three gap policies, failed allocations, persistence across a
//! reopen, the readers, the change sources, `SyncLastReturnedAddress`,
//! `watchHDAddrs` and concurrent issuers, with each divergence above; and
//! `tests/address_model.rs` runs generated sequences of allocations under
//! each policy, used addresses, watches, syncs up and down and reopens
//! against a model of Go's arithmetic (`PURSE_WALLET_ADDR_SCRIPTS`
//! sequences, 12 by default). In the operation-script differential:
//! `NewExternalAddress`, `NewInternalAddress`, `BIP0044BranchNextIndexes`,
//! `SetAccountPassphrase` and [`Wallet::load_active_data_filters`] (the
//! exported path to `watchHDAddrs`), in a hand-written script, the Phase 0
//! corpus script `18-wallet-addresses` with OQ4 (b) stated, and the tests
//! that show Go's result beside this crate's for QK-0792 and the
//! `watch_last` fix (`crates/purse-udb/tests/oracle.rs`). The readers
//! `CurrentAddress`, `AddressAtIdx`, `KnownAddress` and
//! `ImportedAddresses`, `NewChangeAddress` and `SyncLastReturnedAddress`
//! are in it too, in four hand-written scripts (one per network) and in
//! generated scripts of allocations under each policy, syncs up, down and
//! failing, the readers and filter loads across sessions and reopens,
//! with OQ4 (b) stated in Go's input (`crates/purse-udb/tests/support/
//! addrgen.rs`); `failed_sync_moves_only_gos_cursor` shows Go's result
//! beside this crate's for OQ6 (b). The change sources and the non-first
//! `watchHDAddrs` run in it through the sends and the other publishing
//! operations. Not in it: `signingAddressAtIdx`, which Go reaches only
//! through ticket purchase.

mod accounts;
mod addresses;
mod chain_proc;
mod chain_read;
mod consolidate;
mod createtx;
mod ctx;
mod discovery;
mod gcs_fast;
mod lock;
pub mod maturity;
mod message;
pub mod mixing;
mod multisig;
mod network;
mod notifications;
mod notify;
mod policies;
mod queries;
mod rescan;
mod scripted;
mod secrets;
mod select;
mod sign;
mod split;
mod tickets;
mod tickets_utxos;
mod unmined;
mod voting;
mod vsp;
mod wallet;
mod watch;

pub use accounts::{AccountResult, AccountsResult, Balances, voting_xpriv_from_seed};
pub use addresses::{
    AccountBranchChild, AccountBranchChildUpdates, AccountKind, AddressUpdates, BranchCursor,
    DEFAULT_ACCOUNT_GAP_LIMIT, DEFAULT_GAP_LIMIT, GapPolicy, KnownAddress, P2pkhChangeSource,
    P2pkhTreasuryChangeSource, XpubAddress, derive_branches, derive_child_address,
    derive_child_addresses, hd_to_address,
};
pub use chain_read::{BlockIdentifier, BlockInfo, MissingCFilterProgress};

pub use consolidate::{CONSOLIDATION_MIN_CONF, MAINNET_CONSOLIDATION_MAX_TX_SIZE};
pub use createtx::OutputSelectionAlgorithm;
pub use ctx::{CANCELED, Cancel, Ctx};
pub use gcs_fast::{OwnedPreparedFilterScripts, PreparedFilterScripts, match_cfilters_v2_into};
pub use lock::{LockEvent, LockLog, Timeout};
pub use message::{
    SIGNED_MESSAGE_MAGIC, ZERO_KEY_TEXT, message_hash, normalize_hash, recover_compact_error_text,
    verify_message,
};
pub use mixing::{
    DenomSelection, ERR_NO_SPLIT_DENOMINATION, ERR_THROTTLED_MIX_REQUEST, SPLIT_POINTS,
    WalletMixAdapter, WalletMixChain, net_to_pool_message, pool_message_to_net,
    pool_message_to_wire, select_mix_denomination, smallest_mix_change, wire_to_pool_message,
};
pub use multisig::{
    BlockIdentity, CreatedTx, MultisigTx, OutputRedeemer, P2shMultiSigOutput, TESTNET2_MAGIC,
    multisig_fee_allowance,
};
pub use network::{
    AgendaInfo, DeploymentsQuerier, ERR_OFFLINE_NETWORK_BACKEND, FilterProof, MixMessage,
    NetworkBackend, OfflineNetworkBackend, RescanSave, UsedAddressesQuerier,
};
pub use notifications::{
    AccountBalance, AccountNotification, AccountNotificationsClient, ConfirmationBatch,
    ConfirmationNotification, ConfirmationNotificationsClient, DEFAULT_CLIENT_QUEUE_CAP_BYTES,
    DEFAULT_GLOBAL_QUEUE_BUDGET_BYTES, MainTipChangedNotification,
    MainTipChangedNotificationsClient, NotificationBudgetGuard, NotificationItem,
    NotificationLimits, NotificationServer, OverflowReason, RecvError,
    RemovedTransactionNotification, RemovedTransactionNotificationsClient,
    TransactionNotifications, TransactionNotificationsClient,
};
pub use notify::{Notification, NotificationSink, RecordingSink, TxView};
pub use policies::{TreasuryKeyPolicy, VoteBits, current_agendas, vote_version};
pub use queries::{
    AccountTotalReceivedResult, Block, CreditCategory, ListTransactionsResult,
    ListTransactionsTxType, TransactionSummary, TransactionSummaryInput, TransactionSummaryOutput,
    TransactionType, is_either_coinbase_tx, possible_coinjoin, tx_transaction_type,
};
pub use rescan::{MainChainFilter, RescanFilter, RescanProgress};
pub use scripted::{FilterLoad, NOT_SCRIPTED_TEXT, ScriptedBackend, ScriptedError};
pub use secrets::SecretsSource;
pub use select::{Input, ProcessRandom, prng_source};
pub use sign::{
    PREV_OUTPUT_OUT_OF_RANGE, PrevScripts, REDACTED, SANITY_VERIFY_FLAGS, SCRIPT_VERSION_ASSUMED,
    SignatureError, outpoint_key, validate_msg_tx, validate_tx_input,
};
pub use split::{PurchaseTicketsRequest, needed_per_ticket};
pub use tickets::{
    ERR_VSP_FEE_REQUIRES_UTXO_SPLIT, PurchaseTicketsResponse, REVOCATION_FEE_LIMIT,
    is_vsp_fee_requires_utxo_split, make_ticket,
};
pub use tickets_utxos::{
    ListUnspentResult, LiveTicketQuerier, OutputInfo, PreciseStakeQuerier, StakeInfoData,
    TicketStatus, TicketSummary,
};
pub use voting::{
    MAX_TREASURY_VOTES_PER_SSGEN, append_treasury_votes, create_unsigned_vote, new_vote_script,
};
pub use vsp::{
    ERR_FEE_PROCESSING_STOPPED, IMMATURE_JITTER, LIVE_JITTER, TicketInfo, UNMINED_JITTER,
    VspClient, VspClientConfig, VspFeeState, VspPolicy, VspTicket, VspTicketInfo, fee_jitter,
};
pub use wallet::{Config, HeldOutpoints, LockedOutpoint, Wallet, create, create_watch_only};
