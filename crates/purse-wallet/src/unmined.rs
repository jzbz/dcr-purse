// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's unmined record path: Go's `AddTransaction` with no block
//! hash (`wallet/chainntfns.go:318-436`) and the header-less branch of
//! `processTransactionRecord` (`:438-676`), which `recordAuthoredTx`
//! (`wallet/createtx.go:509-541`) also records through (OQ2 (a), decided
//! 2026-11-29).
//!
//! Go's steps, in Go's order, each with Go's error behaviour:
//!
//! 1. `AddTransaction` returns at once for a transaction the wallet
//!    published recently and for a treasury spend; then, with the
//!    outpoint lock set held, in one write transaction: the record is made
//!    with the received time; an unmined vote on a block other than the
//!    main chain tip is dropped (the transaction commits with nothing
//!    written); each input spending an output the wallet holds (unspent,
//!    or an unmined credit) must name its tree and pass the script engine
//!    against the output's script.
//! 2. `processTransactionRecord`: `InsertMemPoolTx` (a transaction already
//!    recorded mined ends the path with no error and nothing more done);
//!    for each input, its outpoint leaves the lock set (not for a vote or
//!    revocation), and a P2SH multisig signature script whose keys the
//!    wallet holds marks those keys' addresses used, imports the redeem
//!    script (an existing one kept) and, when a network backend is set,
//!    loads its address into the transaction filter; a multisig output the
//!    store tracks is marked spent by the input; for each output, an owned
//!    address gets a credit (or, for a ticket's commitment, a ticket
//!    commitment), is marked used and, for a credit, its outpoint is
//!    returned to be watched; a P2SH output whose redeem script is a
//!    multisig script with an owned key is recorded as a multisig output;
//!    a vote's or revocation's ticket commitments are redeemed; and the
//!    notification sink receives a view of the write transaction and the
//!    record's details, as Go's `notifyUnminedTransaction(dbtx, details)`
//!    does. A step that fails before it means no notification; one after
//!    it (the commit, step 3's `watchHDAddrs`) fails a call that has
//!    notified.
//! 3. After the commit and with the lock set released, when outpoints are
//!    to be watched and a backend is set: `watchHDAddrs` (not a first
//!    watch) and a filter load of the outpoints.
//!
//! As in Go, a lock set entry removed before a later step fails stays
//! removed: the lock set is memory, not part of the store transaction
//! that rolls back. Go's log lines (its warnings for a transaction
//! recorded mined and an undecodable commitment, the debug lines, and
//! the errors it logs and goes past: a failed multisig output, a failed
//! commitment redemption, failed details for the notification and a
//! failed outpoint filter load) are not written: the wallet has no logger
//! before Phase 8.
//!
//! Not here: the mined branch (`header != nil`) and `AddTransaction`'s
//! block-hash argument, Phase 5's (chain processing). A block hash that is
//! not on the main chain makes Go record the transaction unmined without
//! the treasury-spend and orphan-vote checks; that case comes with the
//! argument.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use dcroxide_chainhash::Hash;
use dcroxide_stake::TxType;
use dcroxide_txscript::stdscript::{self, ScriptType};
use dcroxide_wire::{MsgTx, OutPoint};
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_store::{Hash32, WriteTx};
use purse_txrules::stake_sub_script_type;
use purse_udb::txstore::{BlockMeta, TxRecord};

use crate::ctx::Ctx;
use crate::notify::TxView;
use crate::sign::{SCRIPT_VERSION_ASSUMED, validate_tx_input};
use crate::wallet::Wallet;

const ADD_OP: Op = Op::new("wallet.AddTransaction");
const PROCESS_OP: Op = Op::new("wallet.processTransactionRecord");

/// The system clock in Unix seconds, as Go's `time.Now()` is stored
/// (`Time.Unix`, rounded toward negative infinity before 1970).
pub(crate) fn unix_now() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(before) => {
            let d = before.duration();
            let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            let floor = if d.subsec_nanos() > 0 {
                secs.saturating_add(1)
            } else {
                secs
            };
            floor.saturating_neg()
        }
    }
}

/// Go's `uint32(i)` of an input or output index; a transaction cannot
/// carry 2^32 of either.
fn index_u32(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

impl Wallet {
    /// Go's `AddTransaction` (`wallet/chainntfns.go:318-436`) with a nil
    /// block hash: records `tx` as an unmined transaction of the wallet
    /// (see the module documentation for the steps), its received time
    /// read from the system clock as Go reads `time.Now()`.
    ///
    /// # Errors
    ///
    /// As [`add_transaction_in_block_received`](Self::add_transaction_in_block_received).
    pub fn add_transaction(&self, ctx: &Ctx, tx: &MsgTx) -> Result<(), AnyError> {
        self.add_transaction_in_block_received(ctx, tx, None, unix_now())
    }

    /// [`add_transaction`](Self::add_transaction) with `received` (Unix
    /// seconds) as the record's received time, where Go reads its clock.
    ///
    /// # Errors
    ///
    /// As [`add_transaction_in_block_received`](Self::add_transaction_in_block_received).
    pub fn add_transaction_received(
        &self,
        ctx: &Ctx,
        tx: &MsgTx,
        received: i64,
    ) -> Result<(), AnyError> {
        self.add_transaction_in_block_received(ctx, tx, None, received)
    }

    /// Go's `AddTransaction(ctx, tx, blockHash)` (`wallet/chainntfns.go:318-436`):
    /// records `tx` as mined in `block_hash` (when `Some` and that block is in
    /// the main chain) or as unmined (when `None`, or when `block_hash` is not
    /// in the main chain — reproducing Go QK-0241 / QK-0251).
    ///
    /// # Errors
    ///
    /// As [`add_transaction_in_block_received`](Self::add_transaction_in_block_received).
    pub fn add_transaction_in_block(
        &self,
        ctx: &Ctx,
        tx: &MsgTx,
        block_hash: Option<&Hash>,
    ) -> Result<(), AnyError> {
        self.add_transaction_in_block_received(ctx, tx, block_hash, unix_now())
    }

    /// [`add_transaction_in_block`](Self::add_transaction_in_block) with an
    /// explicit `received` timestamp (Unix seconds).
    ///
    /// # Errors
    ///
    /// Each wrapped in the operation `wallet.AddTransaction`, in Go's
    /// order: a transaction the store cannot serialize (an input with a
    /// negative tree), the wire encoder's; an input spending a held output
    /// of the other tree, kind `ScriptFailure`, `input <i> spends
    /// <hash>:<index> from the wrong transaction tree`; an input that
    /// fails the script engine against the held output's script,
    /// [`validate_tx_input`]'s (kind `ScriptFailure` for a failed
    /// execution); the transaction store's for the held output's lookup;
    /// then, under `wallet.processTransactionRecord` as well:
    /// `InsertMemPoolTx`'s other than `Exist` (a double spend of another
    /// unmined transaction's input, kind `DoubleSpend`), `InsertMinedTx`'s,
    /// the address manager's lookups other than `NotExist`, `ImportScript`'s
    /// other than `Exist`, the backend's filter load of an imported script,
    /// `SpendMultisigOut`'s, `AddCredit`'s, `AddTicketCommitment`'s, and
    /// [`mark_used_address`](Self::mark_used_address)'s; the store's; and
    /// after the commit, [`watch_hd_addrs`](Self::watch_hd_addrs)'s. The
    /// outpoint filter load's error is dropped, as Go logs it and returns
    /// nil.
    pub fn add_transaction_in_block_received(
        &self,
        ctx: &Ctx,
        tx: &MsgTx,
        block_hash: Option<&Hash>,
        received: i64,
    ) -> Result<(), AnyError> {
        let wrap = |err: AnyError| -> AnyError { e!(ADD_OP, err).into() };
        if self.recently_published(&tx.tx_hash()) {
            return Ok(());
        }
        // Unmined treasury spends wait for their vote; Go logs and drops
        // them (only when blockHash == nil, matching Go QK-0241).
        if dcroxide_stake::is_tspend(tx) && block_hash.is_none() {
            return Ok(());
        }
        let mut locked = self.outpoints();
        let watch = self
            .store()
            .update(|dbtx| -> Result<Vec<OutPoint>, AnyError> {
                let rec = TxRecord::from_msg_tx(tx.clone(), received)?;
                let msg = rec.msg_tx();
                // Orphan votes stay out of the unmined set (only when
                // blockHash == nil, matching Go QK-0251).
                if dcroxide_stake::is_ssgen(msg) && block_hash.is_none() {
                    let (voted, _) = dcroxide_stake::ssgen_block_voted_on(msg);
                    let tip = self
                        .tx_store()
                        .main_chain_tip(dbtx)
                        .map(|(h, _)| h.0)
                        .unwrap_or_default();
                    if voted.0 != tip {
                        return Ok(Vec::new());
                    }
                }

                let mut block_meta: Option<BlockMeta> = None;
                if let Some(bh) = block_hash {
                    let bh32 = Hash32(bh.0);
                    let (in_chain, _) = self.tx_store().block_in_main_chain(dbtx, &bh32)?;
                    if in_chain {
                        // Ensure header exists (matching Go's GetBlockHeader
                        // before GetBlockMetaForHash).
                        let _ = self.tx_store().get_block_header(dbtx, &bh32)?;
                        block_meta = Some(self.tx_store().get_block_meta_for_hash(dbtx, &bh32)?);
                    }
                }

                // An unmined transaction spending the wallet's outputs must
                // prove it can (a forged one from an SPV peer cannot). Mined
                // transactions have already been validated by consensus.
                if block_meta.is_none() {
                    for (i, input) in msg.tx_in.iter().enumerate() {
                        let prev = &input.previous_out_point;
                        let credit = match self.tx_store().unspent_output(dbtx, prev, true) {
                            Ok(c) => c,
                            Err(err) if err.is_kind(Kind::NotExist) => continue,
                            Err(err) => return Err(wrap(err)),
                        };
                        if credit.outpoint != *prev {
                            return Err(e!(
                                ADD_OP,
                                Kind::ScriptFailure,
                                errorf!("input {i} spends {prev} from the wrong transaction tree")
                            )
                            .into());
                        }
                        validate_tx_input(&ADD_OP, msg, i, &credit.pk_script)?;
                    }
                }
                self.process_transaction_record_in_block(
                    ctx,
                    dbtx,
                    &mut locked,
                    &rec,
                    block_meta.as_ref(),
                )
            });
        drop(locked);
        let watch = watch.map_err(wrap)?;
        if watch.is_empty() {
            return Ok(());
        }
        if let Ok(n) = self.network_backend() {
            self.watch_hd_addrs(ctx, false, &*n).map_err(wrap)?;
            // Go logs a failure ("Failed to watch outpoints") and returns
            // nil.
            let _ = n.load_tx_filter(ctx, false, &[], &watch);
        }
        Ok(())
    }

    /// The header-less branch of Go's `processTransactionRecord`
    /// (`wallet/chainntfns.go:438-676`): delegates to
    /// [`process_transaction_record_in_block`](Self::process_transaction_record_in_block)
    /// with `block_meta = None`.
    pub(crate) fn process_transaction_record(
        &self,
        ctx: &Ctx,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        rec: &TxRecord,
    ) -> Result<Vec<OutPoint>, AnyError> {
        self.process_transaction_record_in_block(ctx, dbtx, locked, rec, None)
    }

    /// Go's `processTransactionRecord` (`wallet/chainntfns.go:438-676`) for
    /// both unmined (`block_meta.is_none()`) and mined (`block_meta.is_some()`)
    /// transactions.
    pub(crate) fn process_transaction_record_in_block(
        &self,
        ctx: &Ctx,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        rec: &TxRecord,
        block_meta: Option<&BlockMeta>,
    ) -> Result<Vec<OutPoint>, AnyError> {
        let wrap = |err: AnyError| -> AnyError { e!(PROCESS_OP, err).into() };
        let ts = self.tx_store();
        let m = self.manager();
        let params = self.chain_params();

        match block_meta {
            None => match ts.insert_mem_pool_tx(dbtx, rec) {
                Ok(()) => {}
                // Go logs "Refusing to add unmined transaction ... since same
                // transaction already exists mined" and returns nil.
                Err(err) if err.is_kind(Kind::Exist) => return Ok(Vec::new()),
                Err(err) => return Err(wrap(err)),
            },
            Some(meta) => {
                ts.insert_mined_tx(dbtx, rec, &meta.block.hash)
                    .map_err(wrap)?;
            }
        }

        let msg = rec.msg_tx();
        let hash = Hash(rec.hash().0);
        // A vote's or revocation's inputs are never locked.
        let skip_outpoints = matches!(rec.tx_type(), TxType::SSGen | TxType::SSRtx);

        for (i, input) in msg.tx_in.iter().enumerate() {
            let prev = &input.previous_out_point;
            if !skip_outpoints {
                locked.remove(&(prev.hash, prev.index));
            }
            // Go assumes script version 0 for the previous output.
            if !stdscript::is_multi_sig_sig_script_v0(&input.signature_script) {
                continue;
            }
            let rs = stdscript::multi_sig_redeem_script_from_script_sig_v0(&input.signature_script)
                .unwrap_or_default();
            let (class, addrs) = stdscript::extract_addrs(SCRIPT_VERSION_ASSUMED, rs, params);
            if class != ScriptType::MultiSig {
                continue;
            }
            let mut relevant = false;
            for addr in &addrs {
                let ma = match m.address(dbtx, addr) {
                    Ok(ma) => ma,
                    Err(err) if err.is_kind(Kind::NotExist) => continue,
                    Err(err) => return Err(wrap(err)),
                };
                relevant = true;
                self.mark_used_address(&PROCESS_OP, dbtx, &ma)?;
            }
            if relevant {
                let n = self.network_backend().ok();
                match m.import_script(dbtx, rs) {
                    Err(err) if err.is_kind(Kind::Exist) => {}
                    Err(err) => return Err(wrap(err)),
                    Ok(ma) => {
                        if let Some(n) = n {
                            n.load_tx_filter(ctx, false, &[ma.address().clone()], &[])
                                .map_err(wrap)?;
                        }
                    }
                }
            }
            // Go skips the lookup's error: the output may not be recorded.
            if ts.get_multisig_output(dbtx, prev).is_ok() {
                ts.spend_multisig_out(dbtx, prev, rec.hash(), index_u32(i))
                    .map_err(wrap)?;
            }
        }

        let mut watch = Vec::new();
        let mut credit_batch = purse_udb::txstore::CreditAcctBatch::new();
        for (i, output) in msg.tx_out.iter().enumerate() {
            let index = index_u32(i);
            let (mut class, mut addrs) =
                stdscript::extract_addrs(output.version, &output.pk_script, params);
            if class == ScriptType::NonStandard {
                continue;
            }
            let (sub_class, is_stake) = stake_sub_script_type(class);
            if is_stake {
                class = sub_class;
            }
            let is_ticket_commit = rec.tx_type() == TxType::SStx && i % 2 == 1;
            let mut watch_outpoint = true;
            if is_ticket_commit {
                // The commitment's address, not the script's (null data).
                match dcroxide_stake::addr_from_sstx_pk_scr_commitment(&output.pk_script, params) {
                    Ok(addr) => addrs = vec![addr],
                    // Go logs "Failed to decode ticket commitment script".
                    Err(_) => continue,
                }
                watch_outpoint = false;
            } else if output.value == 0 {
                // Only ticket commitments matter among outputs of no value.
                continue;
            }
            let tree = i8::from(is_stake);
            for addr in &addrs {
                let ma = match m.address(dbtx, addr) {
                    Ok(ma) => ma,
                    Err(err) if err.is_kind(Kind::NotExist) => continue,
                    Err(err) => return Err(wrap(err)),
                };
                if is_ticket_commit {
                    ts.add_ticket_commitment(dbtx, rec, index, ma.account())
                } else {
                    ts.add_credit_in_batch(
                        dbtx,
                        rec,
                        block_meta,
                        index,
                        ma.internal(),
                        ma.account(),
                        &mut credit_batch,
                    )
                }
                .map_err(wrap)?;
                self.mark_used_address(&PROCESS_OP, dbtx, &ma)?;
                if watch_outpoint {
                    watch.push(OutPoint { hash, index, tree });
                }
            }

            // P2SH outputs of multisig scripts with an owned key.
            if class == ScriptType::ScriptHash {
                // Go keeps the last lookup's script, nil after a failed one.
                let mut expanded = Vec::new();
                for addr in &addrs {
                    expanded = m.redeem_script(dbtx, addr).unwrap_or_default();
                }
                let (exp_class, multisig_addrs) =
                    stdscript::extract_addrs(SCRIPT_VERSION_ASSUMED, &expanded, params);
                if exp_class != ScriptType::MultiSig {
                    continue;
                }
                for maddr in &multisig_addrs {
                    if m.address(dbtx, maddr).is_ok() {
                        // Go logs the failure at debug level (it fails when
                        // the wallet holds several of the keys).
                        let _ = ts.add_multisig_out(dbtx, rec, block_meta, index);
                    }
                }
            }
        }
        credit_batch.flush(dbtx).map_err(wrap)?;

        if matches!(rec.tx_type(), TxType::SSGen | TxType::SSRtx) {
            // Go logs "Error redeeming ticket commitments" and goes on.
            let _ = ts.redeem_ticket_commitments(dbtx, rec, block_meta);
        }

        // Go logs a failure to read the details and sends nothing. The
        // record was inserted above, so the details exist. The server/sink
        // reads this transaction, as Go's server reads `dbtx`.
        match block_meta {
            None => {
                if let Ok(Some(details)) = ts.unique_tx_details(dbtx, rec.hash(), None) {
                    self.notify_unmined_transaction(&mut TxView::new(dbtx), &details);
                }
            }
            Some(meta) => {
                if let Ok(Some(details)) = ts.unique_tx_details(dbtx, rec.hash(), Some(&meta.block))
                {
                    let bh = Hash(meta.block.hash.0);
                    self.ntfn_server().notify_mined_transaction(
                        &mut TxView::new(dbtx),
                        &details,
                        &bh,
                    );
                }
            }
        }

        Ok(watch)
    }
}
