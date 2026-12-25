// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Chain processing and transaction ingestion (`wallet/chainntfns.go`,
//! `wallet/sidechains.go`, `wallet/rescan.go` `RescanPoint`):
//!
//! - [`Wallet::evaluate_best_chain`] (`wallet.EvaluateBestChain`)
//! - [`Wallet::chain_switch`] / [`Wallet::chain_switch_received`] (`wallet.ChainSwitch`)
//! - [`Wallet::rescan_point`] (`wallet.RescanPoint`)
//!
//! Implements decided Phase 5 rulings:
//! - **OQ5 (b) (QK-0199 / QK-0235):** staged block notifications are discarded
//!   whenever `ChainSwitch`'s write transaction rolls back/fails or post-commit
//!   `watch_hd_addrs` returns an error.
//! - **OQ9 (a) (QK-0231):** detached nodes that were already processed keep
//!   `relevant_txs = Some(txs)` (including `Some(vec![])` for scanned-empty
//!   blocks) while unscanned detached nodes keep `None`, so re-attaching a
//!   detached empty block advances the processed-blocks marker.
//! - **ADR-0019 FB11 / FB12 / FB13:**
//!   - Detaching a block stored without a filter below or under a pending
//!     birthday rebuilds its detached `BlockNode` with `filter_v2 = None`
//!     without failing (FB11 / FB12 item 6).
//!   - When a pending time birthday resolves at genesis (block 1 connects),
//!     the genesis filter is built locally and written via `put_cfilter_at(0)`
//!     inside the same write transaction (FB12 (a) item 2).
//!   - When a pending time birthday resolves at height `H > 0` whose block is
//!     currently held without a filter (FB11 (i) / FB13), `ChainSwitch`
//!     fetches and validates that birthday block's filter from the active
//!     `NetworkBackend` (if connected) before the write transaction and writes
//!     it via `put_cfilter_at(H)` inside the transaction that connects block
//!     `H + 1`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2::{self, PrevScripter};
use dcroxide_standalone::{BigInt, calc_work};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint};
use purse_chain::difficulty::ValidationFailure;
use purse_chain::{
    BlockNode, DCP0001, MainChainSource, SidechainForest, cfilter_v2_header_commitment,
    checkpoint_hash,
};
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_store::{
    BirthState, BlockRow, CFilterRow, ChainBlock, Hash32, HeaderBytes, InitialSync, WriteTx,
};
use purse_udb::txstore::{TxRead, TxRecord, TxStore, birth_state, set_birth_state};

use crate::ctx::Ctx;
use crate::notifications::MainTipChangedNotification;
use crate::tickets_utxos::StoreHeaderSource;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

struct NoPrevScripts;

impl PrevScripter for NoPrevScripts {
    fn prev_script(&self, _op: &OutPoint) -> Option<(u16, &[u8])> {
        None
    }
}

enum ForestAccess<'a> {
    Direct(&'a mut SidechainForest),
    Locked(&'a Mutex<SidechainForest>),
}

/// Adapts a [`TxStore`] read transaction to `purse_chain::MainChainSource`
/// with zero `unsafe`.
struct StoreMainChainSource<'a, R: TxRead + ?Sized> {
    tx_store: &'a TxStore,
    r: RefCell<&'a mut R>,
}

impl<'a, R: TxRead + ?Sized> StoreMainChainSource<'a, R> {
    fn new(tx_store: &'a TxStore, r: &'a mut R) -> Self {
        Self {
            tx_store,
            r: RefCell::new(r),
        }
    }
}

impl<R: TxRead + ?Sized> MainChainSource for StoreMainChainSource<'_, R> {
    fn main_chain_tip(&self) -> Result<(Hash, i32), AnyError> {
        let mut r = self.r.borrow_mut();
        let (h, height) = self.tx_store.main_chain_tip(*r)?;
        Ok((Hash(h.0), height))
    }

    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError> {
        let mut r = self.r.borrow_mut();
        let (in_main, _) = self.tx_store.block_in_main_chain(*r, &Hash32(hash.0))?;
        Ok(in_main)
    }

    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError> {
        let mut r = self.r.borrow_mut();
        let raw = self.tx_store.get_block_header(*r, &Hash32(hash.0))?;
        BlockHeader::from_bytes(&raw.0)
            .map(|(h, _)| h)
            .map_err(|err| AnyError::new(err.to_string()))
    }
}

fn decode_header(raw: &HeaderBytes) -> Result<BlockHeader, AnyError> {
    BlockHeader::from_bytes(&raw.0)
        .map(|(h, _)| h)
        .map_err(|err| AnyError::new(err.to_string()))
}

fn chain_total_work(chain: &[BlockNode]) -> BigInt {
    let mut work = BigInt::from(0u8);
    for n in chain {
        #[allow(
            clippy::arithmetic_side_effects,
            reason = "BigInt addition cannot overflow"
        )]
        {
            work += calc_work(n.header.bits);
        }
    }
    work
}

impl Wallet {
    /// Go's `ValidateHeaderChainDifficulties` (`wallet/difficulty.go:845`):
    /// validates proof-of-work and proof-of-stake difficulties for every block
    /// in `chain[start_idx..]` against the wallet's main chain and
    /// [`DifficultyValidator`](purse_chain::DifficultyValidator).
    pub fn validate_header_chain_difficulties(
        &self,
        chain: &[BlockNode],
        start_idx: usize,
    ) -> Result<(), ValidationFailure> {
        let mut inner_err: Option<ValidationFailure> = None;
        let view_res: Result<(), AnyError> = self.store().view(|tx| {
            let mut r = tx;
            let src = StoreHeaderSource::new(self.tx_store(), &mut r);
            if let Err(vf) = self
                .difficulty_validator()
                .validate_header_chain_difficulties(&src, chain, start_idx)
            {
                inner_err = Some(vf);
            }
            Ok(())
        });
        if let Some(vf) = inner_err {
            return Err(vf);
        }
        if let Err(err) = view_res {
            return Err(ValidationFailure {
                invalid_from: None,
                err,
            });
        }
        Ok(())
    }

    /// Go's `EvaluateBestChain` (`wallet/sidechains.go:417-465`): returns the
    /// best chain in `forest` with strictly more work than the current main
    /// chain (empty if no sidechain beats the current tip).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.EvaluateBestChain`.
    pub fn evaluate_best_chain(
        &self,
        forest: &mut SidechainForest,
    ) -> Result<Vec<BlockNode>, AnyError> {
        const OP: Op = Op::new("wallet.EvaluateBestChain");
        self.store()
            .view(|tx| {
                let mut r = tx;
                let source = StoreMainChainSource::new(self.tx_store(), &mut r);
                forest.evaluate_best_chain(&source)
            })
            .map_err(wrap(OP))
    }

    /// Walks back from `hash` through stored headers until reaching a block in
    /// the main chain (Go's `mainChainAncestor`, `wallet/rescan.go:445-458`).
    pub(crate) fn main_chain_ancestor<R: TxRead + ?Sized>(
        &self,
        r: &mut R,
        mut hash: Hash32,
    ) -> Result<Hash32, AnyError> {
        loop {
            let (in_main, _) = self.tx_store().block_in_main_chain(r, &hash)?;
            if in_main {
                return Ok(hash);
            }
            let raw = self.tx_store().get_block_header(r, &hash)?;
            let hdr = decode_header(&raw)?;
            hash = Hash32(hdr.prev_block.0);
        }
    }

    /// Go's `rescanPoint(dbtx)` (`wallet/rescan.go:476-498`): returns the
    /// inclusive block hash where rescan should start, or `None` if processed
    /// transactions are already caught up to the main-chain tip.
    pub(crate) fn rescan_point_in<R: TxRead + ?Sized>(
        &self,
        r: &mut R,
    ) -> Result<Option<Hash>, AnyError> {
        let marker = self.tx_store().processed_txs_block_marker(r)?;
        let ancestor = self.main_chain_ancestor(r, marker)?;
        let (tip_hash, _) = self.tx_store().main_chain_tip(r)?;
        if ancestor == tip_hash {
            return Ok(None);
        }
        let raw = self.tx_store().get_block_header(r, &ancestor)?;
        let hdr = decode_header(&raw)?;
        let next_height = i32::try_from(hdr.height)
            .map_err(|_| AnyError::new("block height exceeds i32::MAX"))?
            .checked_add(1)
            .ok_or_else(|| AnyError::new("block height overflow"))?;
        let next_hash = self
            .tx_store()
            .get_main_chain_block_hash_for_height(r, next_height)?;
        Ok(Some(Hash(next_hash.0)))
    }

    /// ADR-0019 FB11 (i) & FB13 pre-fetch: if a time birthday is pending and
    /// `chain` contains a resolving block whose parent at `height - 1 > 0` is
    /// already in the store without a committed filter (the fork point or
    /// previously connected block in doubt), fetch and verify its filter from
    /// the active `NetworkBackend` before entering the write transaction.
    fn prefetch_birthday_block_filter(
        &self,
        ctx: &Ctx,
        chain: &[BlockNode],
    ) -> Result<Option<(u32, CFilterRow)>, AnyError> {
        let bs = self.store().view(|tx| {
            let mut r = tx;
            birth_state(&mut r)
        })?;
        let Some(bs) = bs else {
            return Ok(None);
        };
        if !bs.set_from_time {
            return Ok(None);
        }

        // Find the first block in `chain` that resolves the time birthday.
        let mut resolving: Option<&BlockNode> = None;
        for n in chain {
            if i64::from(n.header.timestamp) > bs.time && n.header.height != 0 {
                resolving = Some(n);
                break;
            }
        }
        let Some(res_node) = resolving else {
            return Ok(None);
        };
        let parent_height = res_node.header.height.saturating_sub(1);
        if parent_height == 0 {
            // Genesis filter is built locally inside the write transaction
            // (ADR-0019 FB12 (a) item 2).
            return Ok(None);
        }
        let parent_hash = res_node.header.prev_block;
        // If the birthday block is being connected earlier in `chain`:
        // - when it already carries a filter, `extend_main_chain` persists it;
        // - when it is filterless (e.g., an RPC-mode sidechain node pulled from
        //   `SidechainForest`), fetch and verify its filter now using its
        //   in-chain header so `chain_switch_received` persists it via
        //   `put_cfilter_at` after connecting the node.
        let parent_header: BlockHeader =
            if let Some(in_chain_parent) = chain.iter().find(|n| n.hash == parent_hash) {
                if in_chain_parent.filter_v2.is_some() {
                    return Ok(None);
                }
                in_chain_parent.header
            } else {
                let need_fetch: Option<BlockHeader> = self.store().view(|tx| {
                    let mut r = tx;
                    let ph32 = Hash32(parent_hash.0);
                    match self.tx_store().cfilter_v2(&mut r, &ph32) {
                        Ok(_) => Ok(None),
                        Err(err) if err.is_kind(Kind::NotExist) => {
                            let raw = self.tx_store().get_block_header(&mut r, &ph32)?;
                            Ok(Some(decode_header(&raw)?))
                        }
                        Err(err) => Err(err),
                    }
                })?;
                let Some(hdr) = need_fetch else {
                    return Ok(None);
                };
                hdr
            };

        let Ok(backend) = self.network_backend() else {
            return Ok(None);
        };
        let proofs = backend.cfilters_v2(ctx, &[parent_hash])?;
        let Some(fp) = proofs.first() else {
            return Err(e!(
                Kind::Protocol,
                "missing birthday block cfilter from backend"
            )
            .into());
        };
        cfilter_v2_header_commitment(
            self.chain_params().net,
            &parent_header,
            &fp.filter,
            fp.proof_index,
            &fp.proof,
        )?;
        Ok(Some((
            parent_height,
            CFilterRow {
                key: blockcf2::key(&parent_header.merkle_root),
                filter: fp.filter.bytes().to_vec(),
            },
        )))
    }

    fn extend_main_chain_node(
        &self,
        ctx: &Ctx,
        op: &Op,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        node: &BlockNode,
        received: i64,
    ) -> Result<Vec<OutPoint>, AnyError> {
        let block_hash = node.hash;
        let height = i32::try_from(node.header.height)
            .map_err(|_| e!(op.clone(), Kind::Invalid, "block height exceeds i32::MAX"))?;

        // Enforce hardcoded checkpoints (`wallet/chainntfns.go:34-42`).
        if let Some(ckpt) = checkpoint_hash(self.chain_params().net, height)
            && block_hash != ckpt
        {
            return Err(e!(
                Kind::Consensus,
                errorf!(
                    "block hash {block_hash} does not satisfy checkpoint hash {ckpt} for height {height}"
                )
            )
            .into());
        }

        let header_bytes = HeaderBytes(node.header.serialize());
        let bh32 = Hash32(block_hash.0);
        let filter_bytes = node.filter_v2.as_ref().map(FilterV2::bytes);
        match self
            .tx_store()
            .extend_main_chain(dbtx, &header_bytes, &bh32, filter_bytes)
        {
            Ok(()) => {}
            Err(err) if err.is_kind(Kind::Exist) => {}
            Err(err) => return Err(e!(op.clone(), err).into()),
        }

        self.ntfn_server()
            .notify_attached_block(node.header, block_hash);

        let block_meta = self
            .tx_store()
            .get_block_meta_for_hash(dbtx, &bh32)
            .map_err(|err| e!(op.clone(), err))?;

        let mut watch = Vec::new();
        if let Some(txs) = &node.relevant_txs {
            let manual_tickets = self.manual_tickets();
            for tx in txs {
                // In manual ticket mode, tickets are only ever added to the
                // wallet via AddTransaction. Skip relevant mined tickets unless
                // they already exist in the wallet (wallet/chainntfns.go:64-69).
                if manual_tickets && dcroxide_stake::is_sstx(tx) {
                    let tx_hash = Hash32(tx.tx_hash().0);
                    if !self
                        .tx_store()
                        .exists_tx(dbtx, &tx_hash)
                        .map_err(|err| e!(op.clone(), err))?
                    {
                        continue;
                    }
                }
                let rec = TxRecord::from_msg_tx(tx.clone(), received)
                    .map_err(|err| e!(op.clone(), err))?;
                let ops = self
                    .process_transaction_record_in_block(ctx, dbtx, locked, &rec, Some(&block_meta))
                    .map_err(|err| e!(op.clone(), err))?;
                watch.extend(ops);
            }
        }
        Ok(watch)
    }

    /// Initial-sync fast path for [`chain_switch`](Self::chain_switch) using
    /// ADR-0014 S3 relaxed batch durability (`InitialSync::batch` /
    /// `SyncBatch::connect_blocks`, durable at least every 50 batches and on
    /// `InitialSync::finish`).
    ///
    /// Takes the relaxed bulk-connect path ONLY when:
    /// - `chain` is purely extending the current main-chain tip (`no reorg`),
    /// - `have_cfilters_row` is set,
    /// - no node carries `relevant_txs`, stake disapproval (`vote_bits & 1 == 0`),
    ///   a checkpoint mismatch, or a pending birthday resolution, and
    /// - no unmined transactions are present to prune.
    ///
    /// Otherwise transparently delegates to the full durable
    /// [`chain_switch`](Self::chain_switch).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChainSwitch`.
    pub fn chain_switch_initial_sync(
        &self,
        ctx: &Ctx,
        sync: &mut InitialSync<'_>,
        forest: &mut SidechainForest,
        chain: &[BlockNode],
    ) -> Result<Vec<BlockNode>, AnyError> {
        self.chain_switch_initial_sync_inner(ctx, sync, ForestAccess::Direct(forest), chain)
    }

    /// Variant of [`chain_switch_initial_sync`](Self::chain_switch_initial_sync)
    /// that accepts a mutex-guarded [`SidechainForest`] and acquires the lock
    /// ONLY after `sync.batch(...)` commits (or when falling back to full
    /// durable [`chain_switch`](Self::chain_switch)).
    ///
    /// Keeping the forest unlocked while `redb` executes the bulk write
    /// transaction and `fdatasync` prevents concurrent SPV Stage 1 header
    /// ingestion from stalling on Stage 3 commits.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChainSwitch`.
    pub fn chain_switch_initial_sync_locked(
        &self,
        ctx: &Ctx,
        sync: &mut InitialSync<'_>,
        forest: &Mutex<SidechainForest>,
        chain: &[BlockNode],
    ) -> Result<Vec<BlockNode>, AnyError> {
        self.chain_switch_initial_sync_inner(ctx, sync, ForestAccess::Locked(forest), chain)
    }

    fn chain_switch_initial_sync_inner(
        &self,
        ctx: &Ctx,
        sync: &mut InitialSync<'_>,
        forest: ForestAccess<'_>,
        chain: &[BlockNode],
    ) -> Result<Vec<BlockNode>, AnyError> {
        const OP: Op = Op::new("wallet.ChainSwitch");
        if chain.is_empty() {
            return Err(e!(OP, Kind::Invalid, "zero-length chain").into());
        }

        // Pre-check eligibility in a single read view.
        let (tip_hash, tip_height, have_cfilters, birth, has_unmined) = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (th, h) = self.tx_store().main_chain_tip(&mut r)?;
                let have_cf = r
                    .have_cfilters_row()
                    .map_err(|err| AnyError::new(err.to_string()))?;
                let bs = birth_state(&mut r)?;
                let unmined = self.tx_store().has_unmined_txs(&mut r)?;
                Ok((Hash(th.0), h, have_cf, bs, unmined))
            })
            .map_err(wrap(OP))?;

        let first_height = i32::try_from(chain[0].header.height)
            .map_err(|_| e!(OP, Kind::Invalid, "fork height exceeds i32::MAX"))?;
        let last_node = &chain[chain.len().saturating_sub(1)];
        let new_tip_height = i32::try_from(last_node.header.height)
            .map_err(|_| e!(OP, Kind::Invalid, "tip height exceeds i32::MAX"))?;

        let is_pure_extension = have_cfilters
            && !has_unmined
            && tip_height.checked_add(1) == Some(first_height)
            && chain[0].header.prev_block == tip_hash;

        let mut can_use_relaxed = is_pure_extension;
        if can_use_relaxed {
            let mut expected_prev = tip_hash;
            let mut expected_h = chain[0].header.height;
            for n in chain {
                if n.relevant_txs.is_some()
                    || (n.header.vote_bits & 1) == 0
                    || n.header.height == 0
                    || n.header.height != expected_h
                    || n.header.prev_block != expected_prev
                {
                    can_use_relaxed = false;
                    break;
                }
                let nh = i32::try_from(n.header.height)
                    .map_err(|_| e!(OP, Kind::Invalid, "block height exceeds i32::MAX"))?;
                if let Some(ckpt) = checkpoint_hash(self.chain_params().net, nh)
                    && n.hash != ckpt
                {
                    return Err(e!(
                        OP,
                        Kind::Consensus,
                        errorf!(
                            "block hash {} does not satisfy checkpoint hash {ckpt} for height {nh}",
                            n.hash
                        )
                    )
                    .into());
                }
                if let Some(bs) = &birth {
                    let resolves_time = bs.set_from_time && i64::from(n.header.timestamp) > bs.time;
                    let resolves_height =
                        bs.set_from_height && Some(n.header.height) == bs.height.checked_add(1);
                    if resolves_time || resolves_height {
                        can_use_relaxed = false;
                        break;
                    }
                    let takes_no_filter = match (bs.set_from_height, bs.set_from_time) {
                        (_, false) => n.header.height < bs.height,
                        (false, true) => i64::from(n.header.timestamp) <= bs.time,
                        (true, true) => {
                            n.header.height < bs.height && i64::from(n.header.timestamp) <= bs.time
                        }
                    };
                    if n.filter_v2.is_none() && !takes_no_filter {
                        return Err(e!(
                            OP,
                            Kind::Invalid,
                            "a block at or above the birthday height needs its committed filter"
                        )
                        .into());
                    }
                } else if n.filter_v2.is_none() {
                    return Err(e!(
                        OP,
                        Kind::Invalid,
                        "a block at or above the birthday height needs its committed filter"
                    )
                    .into());
                }
                expected_prev = n.hash;
                expected_h = expected_h.saturating_add(1);
            }
        }

        if !can_use_relaxed {
            return match forest {
                ForestAccess::Direct(f) => self.chain_switch(ctx, f, chain),
                ForestAccess::Locked(m) => {
                    let mut guard = m.lock().unwrap_or_else(PoisonError::into_inner);
                    self.chain_switch(ctx, &mut guard, chain)
                }
            };
        }

        // Materialize bulk rows outside the write lock, then connect in one
        // relaxed SyncBatch transaction (ADR-0014 S3).
        let mut rows = Vec::with_capacity(chain.len());
        let mut headers = Vec::with_capacity(chain.len());
        let mut filters: Vec<Option<CFilterRow>> = Vec::with_capacity(chain.len());
        let mut attached_hashes = Vec::with_capacity(chain.len());
        for n in chain {
            rows.push(BlockRow {
                hash: Hash32(n.hash.0),
                time: i64::from(n.header.timestamp),
                vote_bits: n.header.vote_bits,
                invalid: false,
                wallet_txs: 0,
            });
            headers.push(HeaderBytes(n.header.serialize()));
            filters.push(n.filter_v2.as_ref().map(|f| CFilterRow {
                key: blockcf2::key(&n.header.merkle_root),
                filter: f.bytes().to_vec(),
            }));
            attached_hashes.push(n.hash);
        }

        let start_height = chain[0].header.height;
        let expected_tip = purse_store::Tip {
            height: u32::try_from(tip_height).unwrap_or(0),
            hash: Hash32(tip_hash.0),
        };
        let (connected, durable) = sync
            .batch(|batch| -> Result<bool, purse_store::Error> {
                // Re-verify initial-sync relaxed-path preconditions inside the
                // write transaction to close the pre-check TOCTOU window.
                if !batch.have_cfilters()?
                    || batch.has_unmined_txs()?
                    || batch.birth_state()? != birth
                    || batch.tip()? != Some(expected_tip)
                {
                    return Ok(false);
                }
                let blocks: Vec<ChainBlock<'_>> = rows
                    .iter()
                    .zip(headers.iter())
                    .zip(filters.iter())
                    .map(|((row, header), filter)| ChainBlock {
                        row,
                        header,
                        filter: filter.as_ref(),
                    })
                    .collect();
                batch.connect_blocks(start_height, &blocks)?;
                Ok(true)
            })
            .map_err(|err| e!(OP, AnyError::new(err.to_string())))?;

        if !connected {
            return match forest {
                ForestAccess::Direct(f) => self.chain_switch(ctx, f, chain),
                ForestAccess::Locked(m) => {
                    let mut guard = m.lock().unwrap_or_else(PoisonError::into_inner);
                    self.chain_switch(ctx, &mut guard, chain)
                }
            };
        }

        // Flush durably before emitting externally visible notifications when
        // any subscriber is registered (preserving zero-subscriber relaxed speed).
        if !durable && self.ntfn_server().has_any_chain_subscribers() {
            sync.flush_durable()
                .map_err(|err| e!(OP, AnyError::new(err.to_string())))?;
        }

        match forest {
            ForestAccess::Direct(f) => {
                f.prune_chain(chain);
                f.prune(new_tip_height, self.chain_params());
            }
            ForestAccess::Locked(m) => {
                let mut guard = m.lock().unwrap_or_else(PoisonError::into_inner);
                guard.prune_chain(chain);
                guard.prune(new_tip_height, self.chain_params());
            }
        }

        self.ntfn_server()
            .notify_main_chain_tip_changed(MainTipChangedNotification {
                attached_blocks: attached_hashes,
                detached_blocks: Vec::new(),
                new_height: new_tip_height,
            });
        if self.ntfn_server().has_tx_clients() {
            for n in chain {
                self.ntfn_server().notify_attached_block(n.header, n.hash);
            }
            self.ntfn_server().send_attached_block_notification();
        }

        Ok(Vec::new())
    }

    /// Go's `ChainSwitch` (`wallet/chainntfns.go:91-316`): extends the wallet's
    /// main chain or reorganizes onto `chain`, updating `forest`, pruning
    /// invalid unmined transactions, advancing the processed-blocks marker,
    /// emitting tip-change and attached-block notifications, and returning the
    /// detached sidechain nodes (if any).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChainSwitch`.
    pub fn chain_switch(
        &self,
        ctx: &Ctx,
        forest: &mut SidechainForest,
        chain: &[BlockNode],
    ) -> Result<Vec<BlockNode>, AnyError> {
        self.chain_switch_received(ctx, forest, chain, unix_now())
    }

    /// [`chain_switch`](Self::chain_switch) with an explicit `received`
    /// timestamp (Unix seconds) stamped on any newly recorded mined
    /// transactions.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChainSwitch`.
    pub fn chain_switch_received(
        &self,
        ctx: &Ctx,
        forest: &mut SidechainForest,
        chain: &[BlockNode],
        received: i64,
    ) -> Result<Vec<BlockNode>, AnyError> {
        const OP: Op = Op::new("wallet.ChainSwitch");
        if chain.is_empty() {
            return Err(e!(OP, Kind::Invalid, "zero-length chain").into());
        }

        // ADR-0019 FB11 (i) / FB13: pre-fetch birthday block filter outside the
        // write transaction if a pending time birthday resolves at a stored
        // block held without a filter.
        let prefetched_birthday_cf = self
            .prefetch_birthday_block_filter(ctx, chain)
            .map_err(wrap(OP))?;

        let last_node = &chain[chain.len().saturating_sub(1)];
        let new_tip_height = i32::try_from(last_node.header.height)
            .map_err(|_| e!(OP, Kind::Invalid, "tip height exceeds i32::MAX"))?;
        let side_chain_fork_height = i32::try_from(chain[0].header.height)
            .map_err(|_| e!(OP, Kind::Invalid, "fork height exceeds i32::MAX"))?;

        let new_work = if *last_node.work_sum() > BigInt::from(0u8) {
            last_node.work_sum().clone()
        } else {
            chain_total_work(chain)
        };

        let mut chain_tip_changes = MainTipChangedNotification {
            attached_blocks: Vec::with_capacity(chain.len()),
            detached_blocks: Vec::new(),
            new_height: new_tip_height,
        };
        let mut prev_chain: Vec<BlockNode> = Vec::new();
        let mut watch_outpoints: Vec<OutPoint> = Vec::new();

        let mut locked = self.outpoints();
        let db_res = self.store().update(|dbtx| -> Result<Vec<Hash>, AnyError> {
            let (tip_hash_32, tip_height) = self.tx_store().main_chain_tip(dbtx)?;
            let tip_hash = Hash(tip_hash_32.0);
            if tip_hash == last_node.hash {
                return Ok(Vec::new());
            }

            // Record processed-marker main-chain height BEFORE rollback so
            // OQ9 (a) knows which detached blocks were already scanned vs
            // unscanned.
            let prior_processed_height: Option<u32> = self
                .tx_store()
                .processed_txs_block_marker(dbtx)
                .ok()
                .and_then(|m| self.main_chain_ancestor(dbtx, m).ok())
                .and_then(|a| self.tx_store().get_block_header(dbtx, &a).ok())
                .and_then(|raw| decode_header(&raw).ok())
                .map(|h| h.height);

            if side_chain_fork_height <= tip_height {
                let detach_count = usize::try_from(
                    tip_height
                        .checked_sub(side_chain_fork_height)
                        .and_then(|d| d.checked_add(1))
                        .unwrap_or(0),
                )
                .unwrap_or(0);
                let mut detached_hashes = vec![Hash::ZERO; detach_count];
                let mut detached_nodes: Vec<Option<BlockNode>> = vec![None; detach_count];
                let mut old_work = BigInt::from(0u8);

                for i in (side_chain_fork_height..=tip_height).rev() {
                    let h32 = self.tx_store().get_main_chain_block_hash_for_height(dbtx, i)?;
                    let hash = Hash(h32.0);
                    let raw_hdr = self.tx_store().get_block_header(dbtx, &h32)?;
                    let header = decode_header(&raw_hdr)?;

                    // ADR-0019 FB11 / FB12 item 6: blocks held without a filter
                    // (below birthday or under a pending birthday) rebuild
                    // without a filter instead of failing.
                    let filter = match self.tx_store().cfilter_v2(dbtx, &h32) {
                        Ok((_, raw_cf)) => Some(
                            FilterV2::from_bytes(blockcf2::B, blockcf2::M, &raw_cf)
                                .map_err(|err| AnyError::new(err.to_string()))?,
                        ),
                        Err(err) if err.is_kind(Kind::NotExist) => None,
                        Err(err) => return Err(err),
                    };

                    let idx = usize::try_from(i.wrapping_sub(side_chain_fork_height)).unwrap_or(0);
                    detached_hashes[idx] = hash;
                    detached_nodes[idx] = Some(BlockNode::new(header, filter, None));

                    // TransactionNotifications receives detached blocks in
                    // reverse height order (tip down to fork).
                    self.ntfn_server().notify_detached_block(header);

                    #[allow(
                        clippy::arithmetic_side_effects,
                        reason = "BigInt addition cannot overflow"
                    )]
                    {
                        old_work += calc_work(header.bits);
                    }
                }

                if new_work <= old_work {
                    return Err(errorf!(
                        "failed reorganize: sidechain ending at block {} has less total work than the main chain tip block {tip_hash}",
                        last_node.hash
                    ));
                }

                let rolled_back = self.tx_store().rollback(dbtx, side_chain_fork_height)?;
                let mut removed_map: HashMap<Hash, Vec<MsgTx>> =
                    HashMap::with_capacity(rolled_back.len());
                for rb in rolled_back {
                    removed_map.insert(Hash(rb.block.hash.0), rb.txs);
                }

                chain_tip_changes.detached_blocks = detached_hashes;
                prev_chain = detached_nodes
                    .into_iter()
                    .flatten()
                    .map(|mut node| {
                        let was_scanned = prior_processed_height
                            .is_some_and(|ph| node.header.height <= ph);
                        if let Some(txs) = removed_map.remove(&node.hash) {
                            node.relevant_txs = Some(txs);
                        } else if was_scanned {
                            // OQ9 (a) / QK-0231: preserve scanned-empty as
                            // Some(vec![]) so re-attaching advances the marker.
                            node.relevant_txs = Some(Vec::new());
                        }
                        node
                    })
                    .collect();
            }

            let mut birth: Option<BirthState> = birth_state(dbtx)?;

            for n in chain {
                let ops =
                    self.extend_main_chain_node(ctx, &OP, dbtx, &mut locked, n, received)?;
                watch_outpoints.extend(ops);
                chain_tip_changes.attached_blocks.push(n.hash);

                if let Some(bs) = &mut birth {
                    let resolves_time =
                        bs.set_from_time && i64::from(n.header.timestamp) > bs.time;
                    let resolves_height =
                        bs.set_from_height && Some(n.header.height) == bs.height.checked_add(1);
                    if (resolves_time || resolves_height) && n.header.height != 0 {
                        let bh = n.header.prev_block;
                        let height = n.header.height.saturating_sub(1);
                        bs.hash = Hash32(bh.0);
                        bs.height = height;
                        bs.set_from_time = false;
                        bs.set_from_height = false;
                        set_birth_state(dbtx, bs)?;
                        self.tx_store()
                            .update_processed_txs_block_marker(dbtx, &Hash32(bh.0))?;

                        // ADR-0019 FB12 (a) item 2: time birthday resolving at
                        // genesis writes the genesis filter locally via
                        // `put_cfilter_at(0)` in the transaction connecting block 1.
                        if resolves_time && height == 0 {
                            let gen_hash = Hash32(self.chain_params().genesis_hash.0);
                            if matches!(
                                self.tx_store().cfilter_v2(dbtx, &gen_hash),
                                Err(err) if err.is_kind(Kind::NotExist)
                            ) {
                                let gen_block = &self.chain_params().genesis_block;
                                let filter = blockcf2::regular(gen_block, &NoPrevScripts)
                                    .map_err(|err| AnyError::new(err.to_string()))?;
                                let row = CFilterRow {
                                    key: blockcf2::key(&gen_block.header.merkle_root),
                                    filter: filter.bytes().to_vec(),
                                };
                                dbtx.put_cfilter_at(0, &row)
                                    .map_err(|err| AnyError::new(err.to_string()))?;
                            }
                        } else if resolves_time
                            && let Some((cf_h, cf_row)) = &prefetched_birthday_cf
                            && *cf_h == height
                        {
                            // ADR-0019 FB11 (i) / FB13: write the pre-fetched
                            // birthday block's filter in the same transaction.
                            dbtx.put_cfilter_at(height, cf_row)
                                .map_err(|err| AnyError::new(err.to_string()))?;
                        }
                    }
                }
            }

            // Advance processed-txs block marker to the last consecutive node
            // with `relevant_txs.is_some()` (OQ9 (a)), unless there is a gap
            // from the current rescan point (`wallet/chainntfns.go:212-239`).
            let mut marker: Option<Hash> = None;
            for n in chain {
                if n.relevant_txs.is_none() {
                    break;
                }
                marker = Some(n.hash);
            }
            if let Some(m) = marker {
                let can_advance = match self.rescan_point_in(dbtx)? {
                    None => true,
                    Some(rp) => {
                        let raw = self.tx_store().get_block_header(dbtx, &Hash32(rp.0))?;
                        let r_hdr = decode_header(&raw)?;
                        r_hdr.height >= chain[0].header.height
                    }
                };
                if can_advance {
                    self.tx_store()
                        .update_processed_txs_block_marker(dbtx, &Hash32(m.0))?;
                }
            }

            // Prune unmined transactions invalid on the extended chain
            // (`wallet/chainntfns.go:243-274`).
            let log = self.wallet_logger();
            let sdiff = if DCP0001.active(new_tip_height, self.chain_params().net) {
                let src = StoreHeaderSource::new(self.tx_store(), dbtx);
                match self.difficulty_validator().next_required_dcp0001_pos_difficulty(
                    &src,
                    Some(&last_node.header),
                    &[],
                ) {
                    Ok(a) => a.0,
                    Err(err) => {
                        if let Some(l) = &log {
                            l.warn(&format!(
                                "Failed to compute DCP0001 stake difficulty for unmined pruning: {err}"
                            ));
                        }
                        0
                    }
                }
            } else {
                0
            };
            let mut pruned_hashes = Vec::new();
            if let Ok(pruned) = self.tx_store().prune_unmined(dbtx, sdiff) {
                for h in pruned {
                    let hash = Hash(h.0);
                    self.notify_removed_transaction(&hash);
                    pruned_hashes.push(hash);
                    if let Err(err) = purse_udb::vsp::delete_vsp_ticket(dbtx, &h)
                        && let Some(l) = &log
                    {
                        l.warn(&format!(
                            "Failed to delete VSP ticket record for pruned tx {hash}: {err}"
                        ));
                    }
                }
            }

            Ok(pruned_hashes)
        });
        drop(locked);

        let pruned_hashes = match db_res {
            Ok(hashes) => hashes,
            Err(err) => {
                // OQ5 (b) / QK-0199 / QK-0235: never leak staged block notifications
                // from a rolled-back or failed ChainSwitch.
                self.ntfn_server().discard_staged_tx_notification();
                return Err(e!(OP, err).into());
            }
        };
        for hash in &pruned_hashes {
            self.remove_pruned_ticket_from_vsps(hash);
        }

        if !chain_tip_changes.attached_blocks.is_empty() {
            let mut clear = Vec::new();
            for n in chain {
                if let Some(txs) = &n.relevant_txs {
                    for tx in txs {
                        clear.push(tx.tx_hash());
                    }
                }
            }
            self.clear_recently_published(&clear);
        }

        if let Ok(n) = self.network_backend() {
            if let Err(err) = self.watch_hd_addrs(ctx, false, &*n) {
                // OQ5 (b): discard staged notifications on post-commit error
                // so they cannot leak into a later switch.
                self.ntfn_server().discard_staged_tx_notification();
                return Err(e!(OP, err).into());
            }
            if !watch_outpoints.is_empty() {
                let _ = n.load_tx_filter(ctx, false, &[], &watch_outpoints);
            }
        }

        forest.prune_chain(chain);
        forest.prune(new_tip_height, self.chain_params());

        if !chain.is_empty() {
            self.expire_mix_messages(new_tip_height.max(0) as u32);
        }

        self.ntfn_server()
            .notify_main_chain_tip_changed(chain_tip_changes);
        self.ntfn_server().send_attached_block_notification();

        Ok(prev_chain)
    }
}
