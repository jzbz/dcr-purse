// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's transaction creation and sends: `NewUnsignedTransaction`,
//! `authorTx`, `recordAuthoredTx`, `publishAndWatch` and `checkHighFees`
//! (`wallet/createtx.go:82-161`, `:319-327`, `:331-365`, `:388-502`,
//! `:510-540`), and `SendOutputs`, `SendOutputsToTreasury`,
//! `AbandonTransaction`, `PublishTransaction` and `SetPublished`
//! (`wallet/wallet.go:4572-4605`, `:4609-4643`, `:5073-5092`,
//! `:5108-5167`, `:5636-5649`).
//!
//! # The random stream
//!
//! Go draws a send's randomness from dcrd's process-wide `crypto/rand`
//! generator: first the store's input source (`RandomUTXO` and
//! `ShuffleSlice`, `wallet/udb/txmined.go`), then, when the transaction
//! has change and the caller randomizes it, the change position
//! (`atx.RandomizeChangePosition()`, `wallet/createtx.go:444-446`, which
//! is `rand.Int32N(int32(len(outputs)))`,
//! `wallet/txauthor/author.go:168-181`). Here both come from one
//! [`RandomSource`], the seam [`Wallet::select_inputs`] takes: the
//! selection draws through the store's input source and the position is
//! `Int32N` over the same source, which on every bound below 2³² draws
//! what `Uint64N` of that bound draws (dcroxide's `Prng::uint32n`
//! documents the equality), eight bytes per attempt. A source that yields
//! the bytes Go's generator yields makes the same choices, draw for draw.
//! Signing draws nothing (RFC 6979 nonces), nor do the change source, the
//! record path or the publish.
//!
//! # The outpoint lock set (QK-0259, spec 10 §12 question 9)
//!
//! Go's `authorTx` takes `lockedOutpointMu`, adds the inputs it chose to
//! the lock set inside its read transaction and removes them again in a
//! deferred function when it returns; `recordAuthoredTx` takes the mutex
//! again before its write transaction. Between the two nothing reserves
//! the inputs, so two concurrent sends can choose the same output
//! (QK-0259). dcr-purse holds the lock set's mutex from the start of
//! authoring until the recording's write transaction has ended, and keeps
//! the inputs in the set for that whole time: they leave it when
//! authoring fails (Go's deferred removal), and when the recording ends,
//! whether it committed (by then `processTransactionRecord` has removed
//! them as the transaction's inputs, as in Go) or failed. The set after a
//! send is the set Go leaves after the same sequence of calls; only a
//! concurrent caller can tell the difference, by waiting longer. The
//! order the locks are taken in is the one the unmined record path
//! already uses: the lock set, then a store transaction (a read
//! transaction for authoring, the write transaction for recording), then
//! the address-buffer lock (`tests/createtx.rs` runs sends against
//! records, selection, the outpoint locks and address issuers on other
//! threads). [`Wallet::new_unsigned_transaction`] holds the set across its
//! read transaction and the change rows' write transaction, as Go does.
//!
//! # Log lines
//!
//! Go's log lines are not written: the warning `authorTx` logs when a
//! spend from the imported account produced change (keyed on the source
//! account, `wallet/createtx.go:480-484`), and the errors
//! `publishAndWatch` and `PublishTransaction` log and go past (a failed
//! abandon, a failed address watch, a failed outpoint filter load). The
//! wallet has no logger before Phase 8.

use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr;
use dcroxide_txscript::stdscript;
use dcroxide_wire::{MsgTx, OutPoint, TxOut};
use purse_dcrutil::{Amount, MAX_AMOUNT};
use purse_errors::{AnyError, Kind, Op, e, errorf, opf};
use purse_snacl::RandomSource;
use purse_store::{Hash32, WriteTx};
use purse_txauthor::{AuthoredTx, ChangeSource, GENERATED_TX_VERSION, InputDetail, InputSource};
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::TxRecord;

use crate::addresses::{
    AccountBranchChildUpdates, AddressUpdates, GapPolicy, P2pkhChangeSource,
    P2pkhTreasuryChangeSource,
};
use crate::ctx::Ctx;
use crate::network::NetworkBackend;
use crate::secrets::ManagerSecrets;
use crate::select::{ProcessRandom, uint64n};
use crate::sign::validate_msg_tx;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// The lock set's contents: the hash and index of each locked outpoint.
pub(crate) type Locked = HashSet<(Hash, u32)>;

#[cfg(test)]
thread_local! {
    /// Makes the next [`Wallet::insert_into_tx_mgr`] on this thread fail
    /// before it writes, as only a store failure can outside the tests
    /// (the unit tests of `multisig` and `consolidate` set it).
    pub(crate) static FAIL_INSERT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Go's `OutputSelectionAlgorithm` (`wallet/createtx.go:59-71`): how
/// [`Wallet::new_unsigned_transaction`] asks the wallet's input source for
/// inputs.
///
/// Go's type is a `uint`, and a value other than the two constants fails
/// with kind `Invalid`, `unknown output selection algorithm <n>`, when the
/// wallet's source is used; such a value cannot be written here
/// (ADR-0012 Rule 4). Every caller in dcrwallet passes one of the two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OutputSelectionAlgorithm {
    /// `OutputSelectionAlgorithmDefault`: the store's input source, asked
    /// for the authoring loop's targets.
    #[default]
    Default,
    /// `OutputSelectionAlgorithmAll`: every call asks the store's source
    /// for `dcrutil.MaxAmount`, so every eligible output is taken (a
    /// sweep).
    All,
}

/// The fields of Go's `authorTx` struct that are its arguments
/// (`wallet/createtx.go:367-380`).
pub(crate) struct AuthorTx<'a> {
    pub(crate) outputs: &'a [TxOut],
    pub(crate) account: u32,
    pub(crate) change_account: u32,
    pub(crate) minconf: i32,
    pub(crate) randomize_change_idx: bool,
    pub(crate) tx_fee: Amount,
    pub(crate) dont_sign_tx: bool,
    pub(crate) is_treasury: bool,
}

/// What Go's `authorTx` leaves on its struct (`atx`,
/// `changeSourceUpdates`), with the inputs it added to the lock set,
/// which the caller removes when the recording ends (QK-0259).
pub(crate) struct Authored {
    pub(crate) atx: AuthoredTx,
    pub(crate) updates: AccountBranchChildUpdates,
    pub(crate) inputs: Vec<(Hash, u32)>,
}

/// `RandomizeChangePosition` (`wallet/txauthor/author.go:168-181`) with
/// its `rand.Int32N` drawn from `rng`: swaps the change output with the
/// output at a uniformly random position, possibly itself, and moves the
/// change index there.
///
/// Called only with a change output, as Go's `authorTx` calls it, so the
/// outputs are not empty and the index is in range; both are still
/// checked, with `purse-txauthor`'s texts for the cases where Go panics
/// (QK-0263).
fn randomize_change_position(
    atx: &mut AuthoredTx,
    rng: &mut (impl RandomSource + ?Sized),
) -> Result<(), AnyError> {
    let outputs = &mut atx.tx.tx_out;
    // Go `int32(len(outputs))`; a transaction cannot carry 2^31 outputs.
    let n = u32::try_from(outputs.len())
        .ok()
        .filter(|&n| n > 0 && i32::try_from(n).is_ok())
        .ok_or_else(|| {
            AnyError::from(e!(
                Kind::Invalid,
                format!(
                    "randomize output position: {} outputs do not fit an int32",
                    outputs.len()
                )
            ))
        })?;
    // `Int32N(n)` is `Uint32N(uint32(n))`, which draws what `Uint64N` of
    // the same bound draws; the result is below `n`.
    let r = usize::try_from(uint64n(rng, u64::from(n))?).unwrap_or(0);
    let Some(i) = usize::try_from(atx.change_index)
        .ok()
        .filter(|&i| i < outputs.len())
    else {
        return Err(e!(
            Kind::Invalid,
            format!(
                "randomize output position: index {} out of range for {} outputs",
                atx.change_index,
                outputs.len()
            )
        )
        .into());
    };
    outputs.swap(r, i);
    // Below 2^31: the cast is exact.
    atx.change_index = r as i64;
    Ok(())
}

impl Wallet {
    /// Go's `checkHighFees` (`wallet/createtx.go:317-327`): unless the
    /// wallet allows high fees, refuses a transaction whose fee, the input
    /// total less the outputs, exceeds `txrules.PaysHighFees`' bound for
    /// the transaction's current size.
    ///
    /// # Errors
    ///
    /// Kind `Policy`, `high fee`, without an operation.
    pub fn check_high_fees(&self, total_input: Amount, tx: &MsgTx) -> Result<(), AnyError> {
        if self.allows_high_fees() {
            return Ok(());
        }
        if purse_txrules::pays_high_fees(total_input, tx) {
            return Err(e!(Kind::Policy, "high fee").into());
        }
        Ok(())
    }

    /// Go's `NewUnsignedTransaction` (`wallet/createtx.go:82-161`; spec 10
    /// §4.7): authors an unsigned transaction paying `outputs` at
    /// `relay_fee_per_kb` from `account`'s outputs with at least
    /// `min_conf` confirmations, without recording, locking or publishing
    /// anything.
    ///
    /// With the outpoint lock set held for the whole call and in one read
    /// transaction: the main chain tip's height is read; an account other
    /// than the imported account must not be past the last account (the
    /// imported xpub and voting accounts, numbered past it, are refused,
    /// QK-0261, reproduced); with no `input_source` the store's input
    /// source is made over `account`, `min_conf` and the tip, ignoring the
    /// locked outpoints and drawing from `rng`, and asked as `algo` says
    /// (for [`OutputSelectionAlgorithm::All`], always for
    /// `dcrutil.MaxAmount`, an `InsufficientBalance` error from it taken as
    /// success: dead code in Go, since the store's source never returns
    /// one, spec 10 quirk 10, kept); with no `change_source`, change goes
    /// to `account`'s next internal address under the error gap policy
    /// (Go's zero value, spec 10 quirk 7) with a background context (spec
    /// 10 quirk 9), its row deferred; then `purse_txauthor`'s loop runs
    /// with the network's maximum transaction size. After the read
    /// transaction, a deferred change row is written in a write
    /// transaction of its own, the lock set still held.
    ///
    /// `account`, `min_conf` and `algo` serve only the account check and
    /// the default sources when the caller passes its own. Nothing but the
    /// store's source draws from `rng`.
    ///
    /// Go's `ctx` reaches only the database calls, which take no context
    /// here (ADR-0008 item 6).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.NewUnsignedTransaction`: an account past the
    /// last, kind `NotExist`, `missing account`; the address manager's and
    /// the transaction store's reads; `purse_txauthor::new_unsigned_transaction`'s
    /// (the sources' errors under its operation, an insufficient balance,
    /// a transaction past the size limit); the change row's write.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's NewUnsignedTransaction takes the same arguments, with the random source"
    )]
    pub fn new_unsigned_transaction(
        &self,
        outputs: &[TxOut],
        relay_fee_per_kb: Amount,
        account: u32,
        min_conf: i32,
        algo: OutputSelectionAlgorithm,
        change_source: Option<&mut dyn ChangeSource>,
        input_source: Option<&mut dyn InputSource>,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<AuthoredTx, AnyError> {
        const OP: Op = Op::new("wallet.NewUnsignedTransaction");
        let max_tx_size = i64::try_from(self.chain_params().max_tx_size).unwrap_or(i64::MAX);
        let locked = self.outpoints();
        let mut updates = AccountBranchChildUpdates::default();
        let atx = self
            .store()
            .view(|tx| -> Result<AuthoredTx, AnyError> {
                let mut r = tx;
                let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
                if account != IMPORTED_ADDR_ACCOUNT {
                    let last = self.manager().last_account(&mut r)?;
                    if account > last {
                        return Err(e!(Kind::NotExist, "missing account").into());
                    }
                }
                let background = Ctx::background();
                let mut default_change;
                let change: &mut dyn ChangeSource = match change_source {
                    Some(c) => c,
                    None => {
                        default_change = P2pkhChangeSource {
                            wallet: self,
                            ctx: &background,
                            account,
                            gap_policy: GapPolicy::Error,
                            updates: AddressUpdates::Deferred(&mut updates),
                        };
                        &mut default_change
                    }
                };
                let authored = match input_source {
                    Some(source) => purse_txauthor::new_unsigned_transaction(
                        outputs.to_vec(),
                        relay_fee_per_kb,
                        source,
                        change,
                        max_tx_size,
                    ),
                    None => {
                        let ignore = |op: &OutPoint| locked.contains(&(op.hash, op.index));
                        let mut source = self.tx_store().make_input_source(
                            &mut r,
                            rng,
                            account,
                            min_conf,
                            tip,
                            Some(&ignore),
                        )?;
                        match algo {
                            OutputSelectionAlgorithm::Default => {
                                purse_txauthor::new_unsigned_transaction(
                                    outputs.to_vec(),
                                    relay_fee_per_kb,
                                    &mut source,
                                    change,
                                    max_tx_size,
                                )
                            }
                            OutputSelectionAlgorithm::All => {
                                let mut all = |_target: Amount| -> Result<InputDetail, AnyError> {
                                    match source.select_inputs(Amount(MAX_AMOUNT)) {
                                        Ok(detail) => Ok(detail.clone()),
                                        // Unreachable: the store's source
                                        // never returns this kind (spec 10
                                        // quirk 10). Go would return the
                                        // source's detail with no error.
                                        Err(err) if err.is_kind(Kind::InsufficientBalance) => {
                                            Ok(InputDetail::default())
                                        }
                                        Err(err) => Err(err),
                                    }
                                };
                                purse_txauthor::new_unsigned_transaction(
                                    outputs.to_vec(),
                                    relay_fee_per_kb,
                                    &mut all,
                                    change,
                                    max_tx_size,
                                )
                            }
                        }
                    }
                };
                authored.map_err(AnyError::from)
            })
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        if !updates.is_empty() {
            updates
                .update_db(self, None)
                .map_err(|err| AnyError::from(e!(OP, err)))?;
        }
        drop(locked);
        Ok(atx)
    }

    /// Go's `authorTx` (`wallet/createtx.go:388-502`; spec 10 §4.8), with
    /// `locked`, the lock set, held by the caller from before this call
    /// until the recording ends (QK-0259).
    ///
    /// On success the inputs stay in the lock set, returned in
    /// [`Authored::inputs`] for the caller to remove; on failure they have
    /// been removed, as Go's deferred function removes them.
    pub(crate) fn author_tx(
        &self,
        ctx: &Ctx,
        op: &Op,
        a: &AuthorTx<'_>,
        locked: &mut Locked,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<Authored, AnyError> {
        let mut inputs = Vec::new();
        let r = self.author_tx_locked(ctx, op, a, locked, &mut inputs, rng);
        if r.is_err() {
            for k in &inputs {
                locked.remove(k);
            }
        }
        r.map(|(atx, updates)| Authored {
            atx,
            updates,
            inputs,
        })
    }

    fn author_tx_locked(
        &self,
        ctx: &Ctx,
        op: &Op,
        a: &AuthorTx<'_>,
        locked: &mut Locked,
        added: &mut Vec<(Hash, u32)>,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<(AuthoredTx, AccountBranchChildUpdates), AnyError> {
        let max_tx_size = i64::try_from(self.chain_params().max_tx_size).unwrap_or(i64::MAX);
        let mut updates = AccountBranchChildUpdates::default();
        let atx = self
            .store()
            .view(|tx| -> Result<AuthoredTx, AnyError> {
                let mut r = tx;
                let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
                let mut atx = {
                    let held: &Locked = locked;
                    let ignore = |op: &OutPoint| held.contains(&(op.hash, op.index));
                    let mut source = self.tx_store().make_input_source(
                        &mut r,
                        &mut *rng,
                        a.account,
                        a.minconf,
                        tip,
                        Some(&ignore),
                    )?;
                    let deferred = AddressUpdates::Deferred(&mut updates);
                    if a.is_treasury {
                        let mut change = P2pkhTreasuryChangeSource {
                            wallet: self,
                            ctx,
                            account: a.change_account,
                            gap_policy: GapPolicy::Error,
                            updates: deferred,
                        };
                        purse_txauthor::new_unsigned_transaction(
                            a.outputs.to_vec(),
                            a.tx_fee,
                            &mut source,
                            &mut change,
                            max_tx_size,
                        )
                    } else {
                        let mut change = P2pkhChangeSource {
                            wallet: self,
                            ctx,
                            account: a.change_account,
                            gap_policy: GapPolicy::Wrap,
                            updates: deferred,
                        };
                        purse_txauthor::new_unsigned_transaction(
                            a.outputs.to_vec(),
                            a.tx_fee,
                            &mut source,
                            &mut change,
                            max_tx_size,
                        )
                    }
                    .map_err(AnyError::from)?
                };
                for input in &atx.tx.tx_in {
                    let k = (
                        input.previous_out_point.hash,
                        input.previous_out_point.index,
                    );
                    locked.insert(k);
                    added.push(k);
                }

                // The position does not change the size, so the change
                // amount stays valid.
                if atx.change_index >= 0 && a.randomize_change_idx {
                    randomize_change_position(&mut atx, &mut *rng)?;
                }

                // Treasury adds are version 3 transactions.
                if a.is_treasury {
                    if atx.tx.version != GENERATED_TX_VERSION {
                        return Err(e!(
                            op,
                            "violated assumption: expected unsigned tx to be version 1"
                        )
                        .into());
                    }
                    atx.tx.version = dcroxide_stake::TX_VERSION_TREASURY;
                }

                if !a.dont_sign_tx {
                    let mut secrets = ManagerSecrets {
                        manager: self.manager(),
                        params: self.chain_params(),
                        tx: &mut r,
                    };
                    atx.add_all_input_scripts(&mut secrets)?;
                }
                Ok(atx)
            })
            .map_err(|err| AnyError::from(e!(op, err)))?;

        // Go logs a warning when a spend from the imported account
        // produced change (moved into the default account); not written
        // (no logger before Phase 8).

        self.check_high_fees(atx.total_input, &atx.tx)
            .map_err(|err| AnyError::from(e!(op, err)))?;

        if !a.dont_sign_tx {
            validate_msg_tx(op, &atx.tx, &atx.prev_scripts)
                .map_err(|err| AnyError::from(e!(op, err)))?;
        }
        Ok((atx, updates))
    }

    /// Go's `recordAuthoredTx` (`wallet/createtx.go:504-540`; spec 10
    /// §4.9): in one write transaction, the deferred change rows, then the
    /// unmined record path's `processTransactionRecord`, with `locked`,
    /// the lock set, held by the caller. Returns the outpoints to watch.
    ///
    /// When the write transaction has ended, committed or not, the
    /// authored inputs leave the lock set (QK-0259); a committed record
    /// has already removed them, as Go's does.
    pub(crate) fn record_authored_tx(
        &self,
        ctx: &Ctx,
        op: &Op,
        authored: &Authored,
        locked: &mut Locked,
        received: i64,
    ) -> Result<Vec<OutPoint>, AnyError> {
        let r = self.record_authored_tx_locked(ctx, op, authored, locked, received);
        for k in &authored.inputs {
            locked.remove(k);
        }
        r
    }

    fn record_authored_tx_locked(
        &self,
        ctx: &Ctx,
        op: &Op,
        authored: &Authored,
        locked: &mut Locked,
        received: i64,
    ) -> Result<Vec<OutPoint>, AnyError> {
        let rec = TxRecord::from_msg_tx(authored.atx.tx.clone(), received)
            .map_err(|err| AnyError::from(e!(op, err)))?;
        // The update commits before the publish, so a notification of the
        // transaction from the network finds it recorded.
        self.store()
            .update(
                |dbtx: &mut WriteTx<'_>| -> Result<Vec<OutPoint>, AnyError> {
                    authored.updates.update_db(self, Some(&mut *dbtx))?;
                    self.process_transaction_record(ctx, dbtx, locked, &rec)
                },
            )
            .map_err(|err| AnyError::from(e!(op, err)))
    }

    /// Go's `publishAndWatch` (`wallet/createtx.go:329-365`; spec 10
    /// §4.10): publishes `tx` through `n`, or the wallet's backend when
    /// `n` is `None`. On a failed publish the transaction is abandoned
    /// ([`abandon_transaction`](Self::abandon_transaction), whose error is
    /// dropped as Go logs it) and the publish's error returned; the change
    /// row the record wrote and the change address it marked used stay
    /// (QK-0804, reproduced). After a
    /// publish, the wallet's addresses are watched (`watchHDAddrs`, not a
    /// first watch) and, when there are any, `watch` is loaded into the
    /// transaction filter; both errors are dropped, as Go logs them.
    ///
    /// # Errors
    ///
    /// Wrapped in `op`: no backend set, kind `NoPeers` (the transaction
    /// stays recorded and is not abandoned, QK-0204, reproduced); the
    /// publish's.
    pub(crate) fn publish_and_watch(
        &self,
        ctx: &Ctx,
        op: &Op,
        n: Option<&dyn NetworkBackend>,
        tx: &MsgTx,
        watch: &[OutPoint],
    ) -> Result<(), AnyError> {
        let owned;
        let n = match n {
            Some(n) => n,
            None => {
                owned = self
                    .network_backend()
                    .map_err(|err| AnyError::from(e!(op, err)))?;
                &*owned
            }
        };
        if let Err(err) = n.publish_transactions(ctx, std::slice::from_ref(tx)) {
            let hash = tx.tx_hash();
            // Go logs "Abandoning transaction <hash> which failed to
            // publish", and "Cannot abandon <hash>: <err>" on a failure.
            let _ = self.abandon_transaction(&hash);
            return Err(e!(op, err).into());
        }
        // Go logs a failure ("Failed to watch for future address usage
        // after publishing transaction") and goes on.
        let _ = self.watch_hd_addrs(ctx, false, n);
        if !watch.is_empty() {
            // Go logs a failure ("Failed to watch outpoints").
            let _ = n.load_tx_filter(ctx, false, &[], watch);
        }
        Ok(())
    }

    /// The common body of Go's `SendOutputs` and `SendOutputsToTreasury`
    /// (`wallet/wallet.go:4572-4643`).
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's SendOutputs arguments, the variant, the random source and the clock"
    )]
    fn send(
        &self,
        ctx: &Ctx,
        op: Op,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        min_conf: i32,
        treasury: bool,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<Hash, AnyError> {
        let relay_fee = self.relay_fee();
        for output in outputs {
            purse_txrules::check_output(output, relay_fee)
                .map_err(|err| AnyError::from(e!(op.clone(), AnyError::from(err))))?;
        }
        let a = AuthorTx {
            outputs,
            account,
            change_account,
            minconf: min_conf,
            randomize_change_idx: !treasury,
            tx_fee: relay_fee,
            dont_sign_tx: false,
            is_treasury: treasury,
        };
        let (tx, watch) = {
            let mut locked = self.outpoints();
            let authored = self.author_tx(ctx, &op, &a, &mut locked, rng)?;
            let watch = self.record_authored_tx(ctx, &op, &authored, &mut locked, received)?;
            (authored.atx.tx, watch)
        };
        self.publish_and_watch(ctx, &op, None, &tx, &watch)?;
        Ok(tx.tx_hash())
    }

    /// Go's `SendOutputs` (`wallet/wallet.go:4570-4605`; spec 10 §4.10):
    /// creates, signs, records and publishes a transaction paying
    /// `outputs` from `account`'s outputs with at least `min_conf`
    /// confirmations, change going to `change_account` under the wrap gap
    /// policy at a random position, at the wallet's relay fee; returns its
    /// hash. Draws from the process-wide generator ([`ProcessRandom`]) and
    /// records the transaction at the system clock's time; see
    /// [`send_outputs_with`](Self::send_outputs_with).
    ///
    /// # Errors
    ///
    /// As [`send_outputs_with`](Self::send_outputs_with).
    pub fn send_outputs(
        &self,
        ctx: &Ctx,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        min_conf: i32,
    ) -> Result<Hash, AnyError> {
        self.send_outputs_with(
            ctx,
            outputs,
            account,
            change_account,
            min_conf,
            &mut ProcessRandom,
            unix_now(),
        )
    }

    /// [`send_outputs`](Self::send_outputs) drawing from `rng` and
    /// recording the transaction with `received` (Unix seconds) as its
    /// received time, where Go reads its clock; the oracle runner passes
    /// its stream and its injected clock, as Go's runner injects them
    /// into the wallet copy.
    ///
    /// The steps, in Go's order: every output is checked against the relay
    /// fee (`txrules.CheckOutput`); then `authorTx` (the store's input
    /// source over `account`, ignoring the locked outpoints; the change
    /// source; the authoring loop; the inputs locked; the change position
    /// drawn; every input signed; the high-fee check; the script check of
    /// every input), `recordAuthoredTx` (the change rows and the unmined
    /// record, committed) and `publishAndWatch` (the wallet's backend). The
    /// in-memory change cursor advances when the change address is taken,
    /// and stays advanced when a later step fails (QK-0796, reproduced).
    ///
    /// # Errors
    ///
    /// Each wrapped in `wallet.SendOutputs`: an output that is negative,
    /// above `MaxAmount` or dust (kind `Invalid` or `Policy`, before
    /// anything is read); the store's and the input source's; an
    /// insufficient balance or a transaction past the size limit
    /// (`purse_txauthor`'s); the change source's (a voting account, an
    /// exhausted branch); a signing failure (a locked wallet: kind
    /// `Locked`; a watching-only wallet or an imported key while locked:
    /// the address manager's); kind `Policy`, `high fee`, unless the
    /// wallet allows high fees; a script check failure (kind
    /// `ScriptFailure`); the record's (`recordAuthoredTx`); no network
    /// backend (kind `NoPeers`; the transaction stays recorded, QK-0204);
    /// a failed publish (the transaction is abandoned first).
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's SendOutputs arguments, the random source and the clock"
    )]
    pub fn send_outputs_with(
        &self,
        ctx: &Ctx,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        min_conf: i32,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<Hash, AnyError> {
        self.send(
            ctx,
            Op::new("wallet.SendOutputs"),
            outputs,
            account,
            change_account,
            min_conf,
            false,
            rng,
            received,
        )
    }

    /// Go's `SendOutputsToTreasury` (`wallet/wallet.go:4607-4643`):
    /// [`send_outputs`](Self::send_outputs) for a treasury add, the
    /// caller's outputs being `OP_TADD` outputs: the change pays
    /// `change_account`'s next internal address under the error gap
    /// policy (spec 10 quirk 7) with an `OP_SSTXCHANGE` prefix, stays last
    /// (no position drawn), and the transaction is version 3, set before
    /// signing.
    ///
    /// # Errors
    ///
    /// As [`send_outputs_to_treasury_with`](Self::send_outputs_to_treasury_with).
    pub fn send_outputs_to_treasury(
        &self,
        ctx: &Ctx,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        min_conf: i32,
    ) -> Result<Hash, AnyError> {
        self.send_outputs_to_treasury_with(
            ctx,
            outputs,
            account,
            change_account,
            min_conf,
            &mut ProcessRandom,
            unix_now(),
        )
    }

    /// [`send_outputs_to_treasury`](Self::send_outputs_to_treasury) drawing
    /// from `rng` (the selection only) and recording with `received`.
    ///
    /// # Errors
    ///
    /// As [`send_outputs_with`](Self::send_outputs_with), wrapped in
    /// `wallet.SendOutputsToTreasury`; the change source's gap-limit error
    /// (kind `Policy`) once the gap limit of unused internal addresses has
    /// been issued.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's SendOutputsToTreasury arguments, the random source and the clock"
    )]
    pub fn send_outputs_to_treasury_with(
        &self,
        ctx: &Ctx,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        min_conf: i32,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<Hash, AnyError> {
        self.send(
            ctx,
            Op::new("wallet.SendOutputsToTreasury"),
            outputs,
            account,
            change_account,
            min_conf,
            true,
            rng,
            received,
        )
    }

    /// Go's `AbandonTransaction` (`wallet/wallet.go:5060-5092`): removes
    /// the unmined transaction `hash` and every unmined transaction
    /// spending its outputs (`RemoveUnconfirmed`) in one write
    /// transaction, then notifies the sink of `hash` alone (QK-0203).
    ///
    /// Go's comment says an unknown transaction is not an error; the code
    /// returns `NotExist` (QK-0203, reproduced). The lock set is not
    /// touched (QK-0203). Go's `ctx` reaches only the database call.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AbandonTransaction(<hash>)`: no record, kind
    /// `NotExist`; a mined record, kind `Invalid`, `transaction <hash> is
    /// mined in main chain`; the transaction store's and the store's.
    pub fn abandon_transaction(&self, hash: &Hash) -> Result<(), AnyError> {
        let h = Hash32(hash.0);
        self.store()
            .update(|dbtx| -> Result<(), AnyError> {
                let details = self.tx_store().tx_details(dbtx, &h)?;
                if details.height() != -1 {
                    return Err(e!(
                        Kind::Invalid,
                        errorf!("transaction {hash} is mined in main chain")
                    )
                    .into());
                }
                self.tx_store()
                    .remove_unconfirmed(dbtx, details.record.msg_tx(), &h)
            })
            .map_err(|err| AnyError::from(e!(opf!("wallet.AbandonTransaction({hash})"), err)))?;
        self.notify_removed_transaction(hash);
        Ok(())
    }

    /// Go's `isRelevantTx` (`wallet/wallet.go:4952-4984`): whether, for an
    /// input in turn, the final data push of its signature script (taken
    /// as a P2SH redeem script whatever it is, so a P2PKH input's public
    /// key too, QK-0214) has a HASH160 the wallet records, or the input
    /// spends an output the wallet holds (unspent or an unmined credit);
    /// failing that, whether an output pays an address with a HASH160 the
    /// wallet records (P2PK outputs name none, as Go's `Hash160er` type
    /// switch skips them).
    fn is_relevant_tx(
        &self,
        r: &mut (impl purse_udb::txstore::TxRead + purse_udb::addrmgr::StoreRead + ?Sized),
        tx: &MsgTx,
    ) -> Result<bool, AnyError> {
        for input in &tx.tx_in {
            if let Some(rs) =
                stdscript::multi_sig_redeem_script_from_script_sig_v0(&input.signature_script)
                && self
                    .manager()
                    .exists_hash160(&mut *r, &stdaddr::hash160(rs))?
            {
                return Ok(true);
            }
            if self
                .tx_store()
                .exists_utxo(&mut *r, &input.previous_out_point)?
            {
                return Ok(true);
            }
        }
        for output in &tx.tx_out {
            let (_, addrs) =
                stdscript::extract_addrs(output.version, &output.pk_script, self.chain_params());
            for addr in &addrs {
                let Some(h) = addr.hash160() else {
                    continue;
                };
                if self.manager().exists_hash160(&mut *r, h)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Go's `DetermineRelevantTxs` (`wallet/wallet.go:5083-5096`): returns a
    /// boolean vector parallel to `txs` indicating which transactions are
    /// relevant to the wallet (spending a wallet UTXO / multisig input or
    /// paying a recorded wallet address).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.DetermineRelevantTxs`.
    pub fn determine_relevant_txs(&self, txs: &[MsgTx]) -> Result<Vec<bool>, AnyError> {
        const OP: Op = Op::new("wallet.DetermineRelevantTxs");
        if txs.is_empty() {
            return Ok(Vec::new());
        }
        self.store()
            .view(|tx| -> Result<Vec<bool>, AnyError> {
                let mut r = tx;
                let mut out = Vec::with_capacity(txs.len());
                for mtx in txs {
                    out.push(self.is_relevant_tx(&mut r, mtx)?);
                }
                Ok(out)
            })
            .map_err(|err| e!(OP, err).into())
    }

    /// Go's `PublishTransaction` (`wallet/wallet.go:5099-5167`): records
    /// `tx` when it is relevant to the wallet, at the system clock's time,
    /// and publishes it through `n`; see
    /// [`publish_transaction_received`](Self::publish_transaction_received).
    ///
    /// # Errors
    ///
    /// As [`publish_transaction_received`](Self::publish_transaction_received).
    pub fn publish_transaction(
        &self,
        ctx: &Ctx,
        tx: &MsgTx,
        n: &dyn NetworkBackend,
    ) -> Result<Hash, AnyError> {
        self.publish_transaction_received(ctx, tx, n, unix_now())
    }

    /// [`publish_transaction`](Self::publish_transaction) with `received`
    /// (Unix seconds) as the record's received time, where Go reads its
    /// clock.
    ///
    /// In one read transaction, whether `tx` is relevant (Go's
    /// `isRelevantTx`); when it is, with the lock set held, one write
    /// transaction records it through the unmined record path's
    /// `processTransactionRecord`, which removes its inputs from the lock
    /// set. Then `n` publishes it; on a failure a relevant transaction is
    /// abandoned (the abandon's error dropped, as Go logs it) and its
    /// inputs stay unlocked (QK-0805, reproduced). After a publish the outpoints the record returned are
    /// loaded into `n`'s filter (the error dropped, as Go logs it). No high
    /// fee check is made, as in Go; the caller's to make.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.PublishTransaction(<hash>)`: the store's reading
    /// the relevance (Go's reads cannot fail); the record's
    /// (`processTransactionRecord`'s, kind `DoubleSpend` for another
    /// unmined transaction's input among them); the publish's.
    pub fn publish_transaction_received(
        &self,
        ctx: &Ctx,
        tx: &MsgTx,
        n: &dyn NetworkBackend,
        received: i64,
    ) -> Result<Hash, AnyError> {
        let hash = tx.tx_hash();
        let wrap = |err: AnyError| -> AnyError {
            e!(opf!("wallet.PublishTransaction({hash})"), err).into()
        };
        let relevant = self
            .store()
            .view(|t| -> Result<bool, AnyError> {
                let mut r = t;
                self.is_relevant_tx(&mut r, tx)
            })
            .map_err(wrap)?;
        let mut watch = Vec::new();
        let mut existed_before = false;
        if relevant {
            let mut locked = self.outpoints();
            let (existed, ops) = self
                .store()
                .update(|dbtx| -> Result<(bool, Vec<OutPoint>), AnyError> {
                    let existed = self.tx_store().exists_tx(dbtx, &Hash32(hash.0))?;
                    let rec = TxRecord::from_msg_tx(tx.clone(), received)?;
                    let ops = self.process_transaction_record(ctx, dbtx, &mut locked, &rec)?;
                    Ok((existed, ops))
                })
                .map_err(wrap)?;
            existed_before = existed;
            watch = ops;
        }
        if let Err(err) = n.publish_transactions(ctx, std::slice::from_ref(tx)) {
            if relevant && !existed_before {
                // Go logs "Failed to abandon unmined transaction".
                let _ = self.abandon_transaction(&hash);
            }
            return Err(wrap(err));
        }
        if !watch.is_empty() {
            // Go logs "Failed to watch outpoints".
            let _ = n.load_tx_filter(ctx, false, &[], &watch);
        }
        Ok(hash)
    }

    /// Go's `insertIntoTxMgr` (`wallet/createtx.go:249-265`): records `tx`
    /// as unmined in `dbtx` (`InsertMemPoolTx`) with `received` (Unix
    /// seconds) as its received time, where Go reads its clock, and
    /// returns the record. Nothing leaves the lock set and no
    /// notification is sent (QK-0794), as in Go.
    ///
    /// # Errors
    ///
    /// `InsertMemPoolTx`'s (the transaction recorded mined: `Exist`; an
    /// input another unmined transaction spends: `DoubleSpend`), each
    /// before anything is written, and the store's; unwrapped, as in Go.
    pub(crate) fn insert_into_tx_mgr(
        &self,
        dbtx: &mut WriteTx<'_>,
        tx: &MsgTx,
        received: i64,
    ) -> Result<TxRecord, AnyError> {
        let rec = TxRecord::from_msg_tx(tx.clone(), received)?;
        #[cfg(test)]
        if FAIL_INSERT.with(|f| f.replace(false)) {
            return Err(e!(Kind::Io, "injected record failure").into());
        }
        self.tx_store().insert_mem_pool_tx(dbtx, &rec)?;
        Ok(rec)
    }

    /// Go's `insertCreditsIntoTxMgr` (`wallet/createtx.go:267-303`):
    /// [`insert_output_credits`](Self::insert_output_credits) for each
    /// output of `tx` in turn, whatever its value. Consolidation records
    /// its credits through it, as Go's does; the multisig send, which in Go
    /// records none, skips the outputs of no value itself.
    ///
    /// # Errors
    ///
    /// As [`insert_output_credits`](Self::insert_output_credits). Credits
    /// written before the failing output stay in `dbtx`, as in Go.
    pub(crate) fn insert_credits_into_tx_mgr(
        &self,
        op: &Op,
        dbtx: &mut WriteTx<'_>,
        tx: &MsgTx,
        rec: &TxRecord,
    ) -> Result<(), AnyError> {
        for (i, output) in tx.tx_out.iter().enumerate() {
            self.insert_output_credits(op, dbtx, rec, i, output)?;
        }
        Ok(())
    }

    /// The body of `insertCreditsIntoTxMgr`'s loop
    /// (`wallet/createtx.go:276-300`) for `output`, output `i` of `rec`'s
    /// transaction: for each address its script yields at its own version,
    /// an address the address manager records gets an unmined credit of its
    /// account (`AddCredit`, `change` from its branch) and is marked used
    /// ([`mark_used_address`](Self::mark_used_address)); an address it does
    /// not record is skipped. A multisig output's owned keys each get a
    /// credit, as in Go.
    ///
    /// # Errors
    ///
    /// The address manager's lookup other than `NotExist`, and
    /// `AddCredit`'s, wrapped in `op`; [`mark_used_address`](Self::mark_used_address)'s,
    /// already under `op`. Credits written before the failing address stay
    /// in `dbtx`, as in Go.
    pub(crate) fn insert_output_credits(
        &self,
        op: &Op,
        dbtx: &mut WriteTx<'_>,
        rec: &TxRecord,
        i: usize,
        output: &TxOut,
    ) -> Result<(), AnyError> {
        let (_, addrs) =
            stdscript::extract_addrs(output.version, &output.pk_script, self.chain_params());
        // A transaction cannot carry 2^32 outputs.
        let index = u32::try_from(i).unwrap_or(u32::MAX);
        for addr in &addrs {
            let ma = match self.manager().address(dbtx, addr) {
                Ok(ma) => ma,
                Err(err) if err.is_kind(Kind::NotExist) => continue,
                Err(err) => return Err(e!(op, err).into()),
            };
            self.tx_store()
                .add_credit(dbtx, rec, None, index, ma.internal(), ma.account())
                .map_err(|err| AnyError::from(e!(op, err)))?;
            self.mark_used_address(op, dbtx, &ma)?;
        }
        Ok(())
    }

    /// Go's `PublishUnminedTransactions` (`wallet/wallet.go:5172-5183`):
    /// rebroadcasts all unmined published transactions in dependency order
    /// through `n`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.PublishUnminedTransactions`.
    pub fn publish_unmined_transactions(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.PublishUnminedTransactions");
        let unmined = self
            .unmined_transactions()
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        n.publish_transactions(ctx, &unmined)
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        Ok(())
    }

    /// Go's `SetPublished` (`wallet/wallet.go:5635-5649`): in one write
    /// transaction, removes (`published`) or sets the unpublished mark of
    /// `hash`, whether or not the wallet records the transaction, as the
    /// store's `SetPublished` does.
    ///
    /// # Errors
    ///
    /// The store's, unwrapped, as in Go.
    pub fn set_published(&self, hash: &Hash, published: bool) -> Result<(), AnyError> {
        self.store().update(|dbtx| -> Result<(), AnyError> {
            self.tx_store()
                .set_published(dbtx, &Hash32(hash.0), published)
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small amounts and indexes"
)]
mod tests {
    use std::sync::Arc;

    use dcroxide_crypto::rand::Prng;
    use dcroxide_wire::TxIn;
    use purse_snacl::{Limits, OsRandom};
    use purse_store::{OpenOptions, Store};

    use super::*;
    use crate::Config;
    use crate::select::prng_source;

    /// An unlocked simnet wallet on a store in memory, with one unmined
    /// credit of 60,000,000 atoms to account 0's first external address.
    fn funded() -> (Wallet, Hash) {
        let params = dcroxide_chaincfg::simnet_params();
        let store: Store = OpenOptions::new()
            .create_on_backend(redb::backends::InMemoryBackend::new(), |_| Ok(()))
            .expect("store");
        crate::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&[3; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let cfg = Config {
            gap_limit: 20,
            relay_fee: Amount(100_000),
            ..Config::default()
        };
        let w = Wallet::open(
            Arc::new(store),
            params,
            b"public",
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open");
        w.unlock(b"private", None).expect("unlock");
        w.store()
            .update(|tx| w.manager().sync_account_to_addr_index(tx, 0, 2, 0))
            .expect("rows");
        let addr = w.address_at_idx(0, 0, 0).expect("address");
        let msg = MsgTx {
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash([0xee; 32]),
                    index: 0,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 0,
                block_height: 0,
                block_index: 0,
                signature_script: Vec::new(),
            }],
            tx_out: vec![TxOut {
                value: 60_000_000,
                version: 0,
                pk_script: addr.payment_script().1,
            }],
            ..MsgTx::default()
        };
        w.add_transaction_received(&Ctx::background(), &msg, 1_800_000_000)
            .expect("fund");
        (w, msg.tx_hash())
    }

    fn send_args(outputs: &[TxOut], fee: Amount) -> AuthorTx<'_> {
        AuthorTx {
            outputs,
            account: 0,
            change_account: 0,
            minconf: 0,
            randomize_change_idx: true,
            tx_fee: fee,
            dont_sign_tx: false,
            is_treasury: false,
        }
    }

    /// QK-0259's design row: the inputs stay in the lock set from the end
    /// of authoring to the end of the record, where Go's `authorTx`
    /// removes them as it returns.
    #[test]
    fn inputs_stay_locked_from_authoring_to_the_record() {
        let (w, funding) = funded();
        let ctx = Ctx::background();
        let op = Op::new("test");
        let outputs = [TxOut {
            value: 10_000_000,
            version: 0,
            pk_script: vec![0x51],
        }];
        let a = send_args(&outputs, Amount(100_000));
        let mut prng = Prng::from_seed([1; 32]);
        let mut locked = w.outpoints();
        let authored = w
            .author_tx(&ctx, &op, &a, &mut locked, &mut prng_source(&mut prng))
            .expect("authored");
        assert_eq!(authored.inputs, vec![(funding, 0)]);
        assert!(locked.contains(&(funding, 0)), "held across the gap");
        let watch = w
            .record_authored_tx(&ctx, &op, &authored, &mut locked, 1_800_000_000)
            .expect("recorded");
        assert!(locked.is_empty(), "released when the record ends");
        assert!(!watch.is_empty(), "the change to watch");
    }

    /// A failure after the inputs were locked removes them, as Go's
    /// deferred function does.
    #[test]
    fn a_failed_authoring_unlocks_its_inputs() {
        let (w, funding) = funded();
        let ctx = Ctx::background();
        let op = Op::new("test");
        let outputs = [TxOut {
            value: 10_000_000,
            version: 0,
            pk_script: vec![0x51],
        }];
        // A relay fee above the high-fee rate fails after signing.
        let a = send_args(&outputs, Amount(20_000_000));
        let mut prng = Prng::from_seed([1; 32]);
        let mut locked = w.outpoints();
        let err = w
            .author_tx(&ctx, &op, &a, &mut locked, &mut prng_source(&mut prng))
            .err()
            .expect("high fee");
        assert!(err.is_kind(Kind::Policy));
        assert!(!locked.contains(&(funding, 0)));
        assert!(locked.is_empty());
    }

    /// `Int32N` drawn through the random source: the position dcroxide's
    /// own `Prng::int32n` gives, from the same bytes.
    #[test]
    fn the_change_position_is_int32n_of_the_stream() {
        for n in 1usize..=9 {
            for seed in 0u8..16 {
                let mut ours = Prng::from_seed([seed; 32]);
                let mut twin = Prng::from_seed([seed; 32]);
                let outs: Vec<TxOut> = (0..n)
                    .map(|i| TxOut {
                        value: i as i64,
                        version: 0,
                        pk_script: Vec::new(),
                    })
                    .collect();
                let mut atx = AuthoredTx {
                    tx: MsgTx {
                        tx_out: outs,
                        ..MsgTx::default()
                    },
                    prev_scripts: Vec::new(),
                    total_input: Amount(0),
                    change_index: (n - 1) as i64,
                    estimated_signed_serialize_size: 0,
                };
                randomize_change_position(&mut atx, &mut prng_source(&mut ours))
                    .expect("randomized");
                let r = twin.int32n(n as i32) as usize;
                assert_eq!(atx.change_index, r as i64);
                assert_eq!(atx.tx.tx_out[r].value, (n - 1) as i64);
                assert_eq!(ours.uint64(), twin.uint64(), "the same bytes drawn");
            }
        }
        let mut atx = AuthoredTx {
            tx: MsgTx::default(),
            prev_scripts: Vec::new(),
            total_input: Amount(0),
            change_index: 0,
            estimated_signed_serialize_size: 0,
        };
        let mut p = Prng::from_seed([0; 32]);
        assert!(
            randomize_change_position(&mut atx, &mut prng_source(&mut p))
                .unwrap_err()
                .is_kind(Kind::Invalid)
        );
    }
}
