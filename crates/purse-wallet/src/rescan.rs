// Copyright (c) 2013-2014 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Rescanning and ADR-0019 below-birthday on-demand filter loading
//! (`wallet/rescan.go:1-444`, ADR-0019 FB2 / FB3).
//!
//! `Wallet::rescan`, `Wallet::rescan_from_height`, and
//! `Wallet::rescan_progress_from_height` walk the main chain in batches of
//! `MAX_BLOCKS_PER_RESCAN` (2,000), skip the genesis block (height 0), invoke
//! [`NetworkBackend::rescan`], batch-save matching transactions into the store
//! (flushing every 256 transactions and at each 2,000-block boundary while
//! taking the outpoint lock before the store write transaction), and advance
//! the processed-transactions block marker after each batch.
//!
//! [`Wallet::cfilter_v2_or_fetch`] and [`Wallet::load_main_chain_cfilters`]
//! implement ADR-0019 FB2 / FB3 on-demand filter fetching for blocks below the
//! wallet's birthday whose filters are not persisted in the store: every
//! fetched filter is verified against its stored block header via
//! [`cfilter_v2_header_commitment`] and returned in memory without persisting
//! below-birthday filters (Decision items 1 and 4: a missing filter is never
//! treated as "no match").

use std::collections::HashSet;
use std::sync::mpsc::Sender;

use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::{Address, hash160};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint};
use purse_chain::cfilter_v2_header_commitment;
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_store::{Hash32, WriteTx};
use purse_udb::txstore::{TxRecord, extract_block_header_height};

use crate::ctx::Ctx;
use crate::network::NetworkBackend;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// Go's batch threshold for flushing rescanned transactions (`wallet/rescan.go:305`).
const RESCAN_TX_FLUSH_THRESHOLD: usize = 256;

/// Maximum filters requested per `NetworkBackend::cfilters_v2` batch (matches
/// `wire.MaxCFiltersV2PerMsg`).
const MAX_CFILTERS_V2_PER_MSG: usize = 1000;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

fn decode_header(raw: &[u8; 180]) -> Result<BlockHeader, AnyError> {
    BlockHeader::from_bytes(raw)
        .map(|(h, _)| h)
        .map_err(|err| AnyError::new(err.to_string()))
}

fn decode_filter(raw: &[u8]) -> Result<FilterV2, AnyError> {
    FilterV2::from_bytes(blockcf2::B, blockcf2::M, raw)
        .map_err(|err| AnyError::new(err.to_string()))
}

/// Go's `wallet.RescanFilter` (`wallet/rescan.go:27-149`): an in-memory exact
/// filter over watched wallet addresses and unspent outpoints.
#[derive(Clone, Debug, Default)]
pub struct RescanFilter {
    pub_key_hashes: HashSet<[u8; 20]>,
    script_hashes: HashSet<[u8; 20]>,
    compressed_pub_keys: HashSet<[u8; 33]>,
    other_addresses: HashSet<String>,
    unspent: HashSet<(Hash, u32, i8)>,
}

impl RescanFilter {
    /// Go's `NewRescanFilter` (`wallet/rescan.go:44-61`).
    pub fn new(addresses: &[Address], unspent_outpoints: &[OutPoint]) -> Self {
        let mut filter = Self {
            pub_key_hashes: HashSet::new(),
            script_hashes: HashSet::new(),
            compressed_pub_keys: HashSet::new(),
            other_addresses: HashSet::new(),
            unspent: HashSet::with_capacity(unspent_outpoints.len()),
        };
        for addr in addresses {
            filter.add_address(addr);
        }
        for op in unspent_outpoints {
            filter.add_unspent_outpoint(*op);
        }
        filter
    }

    /// Go's `RescanFilter.AddAddress` (`wallet/rescan.go:64-83`).
    pub fn add_address(&mut self, addr: &Address) {
        match addr {
            Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } => {
                self.pub_key_hashes.insert(*hash);
            }
            Address::ScriptHashV0 { hash, .. } => {
                self.script_hashes.insert(*hash);
            }
            Address::PubKeyEcdsaSecp256k1V0 {
                serialized_pub_key, ..
            } => {
                if let Ok(compressed) = <[u8; 33]>::try_from(serialized_pub_key.as_slice()) {
                    self.compressed_pub_keys.insert(compressed);
                } else {
                    self.other_addresses.insert(addr.encode());
                }
            }
            _ => {
                self.other_addresses.insert(addr.encode());
            }
        }
    }

    /// Go's `RescanFilter.ExistsAddress` (`wallet/rescan.go:86-110`).
    pub fn exists_address(&self, addr: &Address) -> bool {
        match addr {
            Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } => self.pub_key_hashes.contains(hash),
            Address::ScriptHashV0 { hash, .. } => self.script_hashes.contains(hash),
            Address::PubKeyEcdsaSecp256k1V0 {
                serialized_pub_key, ..
            } => {
                if let Ok(compressed) = <[u8; 33]>::try_from(serialized_pub_key.as_slice()) {
                    self.compressed_pub_keys.contains(&compressed)
                        || self.pub_key_hashes.contains(&hash160(serialized_pub_key))
                } else {
                    self.other_addresses.contains(&addr.encode())
                }
            }
            _ => self.other_addresses.contains(&addr.encode()),
        }
    }

    /// Go's `RescanFilter.RemoveAddress` (`wallet/rescan.go:113-132`).
    pub fn remove_address(&mut self, addr: &Address) {
        match addr {
            Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } => {
                self.pub_key_hashes.remove(hash);
            }
            Address::ScriptHashV0 { hash, .. } => {
                self.script_hashes.remove(hash);
            }
            Address::PubKeyEcdsaSecp256k1V0 {
                serialized_pub_key, ..
            } => {
                if let Ok(compressed) = <[u8; 33]>::try_from(serialized_pub_key.as_slice()) {
                    self.compressed_pub_keys.remove(&compressed);
                } else {
                    self.other_addresses.remove(&addr.encode());
                }
            }
            _ => {
                self.other_addresses.remove(&addr.encode());
            }
        }
    }

    /// Go's `RescanFilter.AddUnspentOutPoint` (`wallet/rescan.go:136-138`).
    pub fn add_unspent_outpoint(&mut self, op: OutPoint) {
        self.unspent.insert((op.hash, op.index, op.tree));
    }

    /// Go's `RescanFilter.ExistsUnspentOutPoint` (`wallet/rescan.go:141-144`).
    pub fn exists_unspent_outpoint(&self, op: &OutPoint) -> bool {
        self.unspent.contains(&(op.hash, op.index, op.tree))
    }

    /// Go's `RescanFilter.RemoveUnspentOutPoint` (`wallet/rescan.go:147-149`).
    pub fn remove_unspent_outpoint(&mut self, op: &OutPoint) {
        self.unspent.remove(&(op.hash, op.index, op.tree));
    }
}

/// Go's `wallet.RescanProgress` (`wallet/rescan.go:410-413`): height completed
/// through or terminal error emitted by [`Wallet::rescan_progress_from_height`].
#[derive(Debug)]
pub struct RescanProgress {
    /// Non-`None` when rescanning failed.
    pub err: Option<AnyError>,
    /// Inclusive main-chain height scanned through so far.
    pub scanned_through: i32,
}

/// A decoded main-chain block's committed filter with its 16-byte GCS key.
#[derive(Clone, Debug)]
pub struct MainChainFilter {
    /// Block hash.
    pub block_hash: Hash,
    /// 16-byte SipHash / GCS key derived from the block's merkle root.
    pub key: [u8; 16],
    /// Decoded version-2 committed filter.
    pub filter: FilterV2,
}

type StoredRawFilter = ([u8; 16], Vec<u8>);
type PendingFilterEntry = (Hash, Option<StoredRawFilter>, Option<BlockHeader>);

/// Empty [`blockcf2::PrevScripter`] used to build the genesis block's v2
/// regular cfilter locally (the genesis block spends no previous outputs).
struct NoPrevScripts;

impl blockcf2::PrevScripter for NoPrevScripts {
    fn prev_script(&self, _outpoint: &OutPoint) -> Option<(u16, &[u8])> {
        None
    }
}

impl Wallet {
    /// Builds the genesis block's v2 committed filter locally without a
    /// network backend (ADR-0019 FB2 / FB3).
    pub(crate) fn genesis_cfilter_v2(&self) -> Result<([u8; 16], FilterV2), AnyError> {
        let gen_block = &self.chain_params().genesis_block;
        let filter = blockcf2::regular(gen_block, &NoPrevScripts)
            .map_err(|err| AnyError::new(err.to_string()))?;
        Ok((blockcf2::key(&gen_block.header.merkle_root), filter))
    }

    /// Reads the version-2 committed filter for `block_hash` from the store,
    /// or — when absent because the block lies below the wallet's birthday
    /// (ADR-0019 FB2 / FB3) — builds the genesis filter locally or fetches it
    /// on demand from `n`, verifies [`cfilter_v2_header_commitment`] against
    /// the stored block header, and returns it without persisting
    /// below-birthday filters.
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` if the block header itself is not in the store,
    /// or any backend / commitment verification error.
    pub fn cfilter_v2_or_fetch(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        block_hash: &Hash,
    ) -> Result<([u8; 16], FilterV2), AnyError> {
        self.cfilter_v2_or_fetch_opt(ctx, Some(n), block_hash)
    }

    /// Like [`cfilter_v2_or_fetch`](Self::cfilter_v2_or_fetch), accepting an
    /// optional [`NetworkBackend`] (ADR-0019 FB3):
    ///
    /// - Returns the stored filter when present in `tx_store`.
    /// - For the genesis block (when absent in the store), builds the filter
    ///   locally without requiring a backend.
    /// - For any other missing filter, fetches and verifies it on demand from
    ///   `n` without persisting it, or returns the store's `Kind::NotExist`
    ///   error when `n` is `None`.
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` when the block header is absent or when the
    /// filter is missing and `n` is `None`, or any backend / commitment error.
    pub fn cfilter_v2_or_fetch_opt(
        &self,
        ctx: &Ctx,
        n: Option<&dyn NetworkBackend>,
        block_hash: &Hash,
    ) -> Result<([u8; 16], FilterV2), AnyError> {
        let bh32 = Hash32(block_hash.0);
        let stored: Result<Result<StoredRawFilter, AnyError>, AnyError> = self.store().view(|tx| {
            let mut r = tx;
            match self.tx_store().cfilter_v2(&mut r, &bh32) {
                Ok(pair) => Ok(Ok(pair)),
                Err(err) if err.is_kind(Kind::NotExist) => Ok(Err(err)),
                Err(err) => Err(err),
            }
        });
        let missing_err = match stored? {
            Ok((key, raw)) => return Ok((key, decode_filter(&raw)?)),
            Err(err) => err,
        };

        if *block_hash == self.chain_params().genesis_hash {
            // Confirm genesis header is present in the store before building locally.
            let _ = self.block_header(block_hash)?;
            return self.genesis_cfilter_v2();
        }

        let Some(backend) = n else {
            return Err(missing_err);
        };

        // Filter absent in store (below birthday under ADR-0019): verify we
        // hold the header, fetch on demand, check commitment, do NOT persist.
        let header = self.block_header(block_hash)?;
        let fps = backend.cfilters_v2(ctx, &[*block_hash])?;
        let Some(fp) = fps.into_iter().next() else {
            return Err(e!(
                Kind::Protocol,
                errorf!("backend returned no cfilter for block {block_hash}")
            )
            .into());
        };
        cfilter_v2_header_commitment(
            self.chain_params().net,
            &header,
            &fp.filter,
            fp.proof_index,
            &fp.proof,
        )?;
        Ok((blockcf2::key(&header.merkle_root), fp.filter))
    }

    /// Loads up to `limit` main-chain committed filters starting at
    /// `start_hash` (`inclusive`), fetching any filters missing below the
    /// wallet's birthday on demand from `n` with full
    /// [`cfilter_v2_header_commitment`] verification (ADR-0019 FB2) and
    /// validating that `start_hash` is on the main chain (OQ10 (b) / QK-0751).
    ///
    /// Below-birthday filters fetched on demand are never persisted to the
    /// store (ADR-0019 Decision item 1) and missing filters are never skipped
    /// as "no match" (Decision item 4).
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` if `start_hash` is not in the main chain, or
    /// any store / backend / commitment verification error.
    pub fn load_main_chain_cfilters(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_hash: &Hash,
        inclusive: bool,
        limit: usize,
    ) -> Result<Vec<MainChainFilter>, AnyError> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        if limit == 0 {
            return Ok(Vec::new());
        }

        let start32 = Hash32(start_hash.0);
        // Single read view: validate main-chain membership (OQ10 (b) / QK-0751),
        // collect main-chain block hashes, read stored filters, and collect
        // stored headers for any blocks whose filter is missing below birthday.
        let mut entries: Vec<PendingFilterEntry> =
            self.store().view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (in_main, _) = self.tx_store().block_in_main_chain(&mut r, &start32)?;
                if !in_main {
                    return Err(e!(
                        Kind::NotExist,
                        errorf!("starting block {start_hash} is not in main chain")
                    )
                    .into());
                }
                let hashes = self
                    .tx_store()
                    .get_main_chain_block_hashes(&mut r, &start32, inclusive, limit)?;
                let mut out = Vec::with_capacity(hashes.len());
                for h32 in hashes {
                    let h = Hash(h32.0);
                    match self.tx_store().cfilter_v2(&mut r, &h32) {
                        Ok(pair) => out.push((h, Some(pair), None)),
                        Err(err) if err.is_kind(Kind::NotExist) => {
                            let raw_hdr = self.tx_store().get_block_header(&mut r, &h32)?;
                            let hdr = decode_header(&raw_hdr.0)?;
                            out.push((h, None, Some(hdr)));
                        }
                        Err(err) => return Err(err),
                    }
                }
                Ok(out)
            })?;

        // Collect indices of blocks missing a stored filter and fetch them on
        // demand in chunks of MAX_CFILTERS_V2_PER_MSG.
        let missing_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, cf, _))| cf.is_none().then_some(idx))
            .collect();

        let mut fetched: Vec<Option<([u8; 16], FilterV2)>> = vec![None; entries.len()];
        for chunk in missing_indices.chunks(MAX_CFILTERS_V2_PER_MSG) {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let req_hashes: Vec<Hash> = chunk.iter().map(|&idx| entries[idx].0).collect();
            let fps = n.cfilters_v2(ctx, &req_hashes)?;
            if fps.len() != req_hashes.len() {
                return Err(e!(
                    Kind::Protocol,
                    errorf!(
                        "cfilters_v2 returned {} filters for {} requested blocks",
                        fps.len(),
                        req_hashes.len()
                    )
                )
                .into());
            }
            for (&idx, fp) in chunk.iter().zip(fps) {
                let hdr = entries[idx].2.as_ref().ok_or_else(|| {
                    AnyError::from(e!(Kind::Bug, "missing header for filterless block"))
                })?;
                cfilter_v2_header_commitment(
                    self.chain_params().net,
                    hdr,
                    &fp.filter,
                    fp.proof_index,
                    &fp.proof,
                )?;
                let key = blockcf2::key(&hdr.merkle_root);
                fetched[idx] = Some((key, fp.filter));
            }
        }

        let mut result = Vec::with_capacity(entries.len());
        for (idx, (block_hash, stored_cf, _)) in entries.drain(..).enumerate() {
            if let Some((key, raw)) = stored_cf {
                result.push(MainChainFilter {
                    block_hash,
                    key,
                    filter: decode_filter(&raw)?,
                });
            } else if let Some((key, filter)) = fetched[idx].take() {
                result.push(MainChainFilter {
                    block_hash,
                    key,
                    filter,
                });
            } else {
                return Err(e!(
                    Kind::Bug,
                    errorf!("missing filter after on-demand fetch for block {block_hash}")
                )
                .into());
            }
        }
        Ok(result)
    }

    /// Go's `saveRescanned` (`wallet/rescan.go:171-206`): records matching
    /// transactions from one rescanned block inside an open write transaction.
    fn save_rescanned_block(
        &self,
        ctx: &Ctx,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        hash: &Hash,
        txs: &[MsgTx],
        received: i64,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.saveRescanned");
        let h32 = Hash32(hash.0);
        let block_meta = self
            .tx_store()
            .get_block_meta_for_hash(dbtx, &h32)
            .map_err(wrap(OP))?;
        // Go also reads GetBlockHeader here so a missing header fails the
        // save with wallet.saveRescanned.
        let _header = self
            .tx_store()
            .get_block_header(dbtx, &h32)
            .map_err(wrap(OP))?;

        for tx in txs {
            let rec = TxRecord::from_msg_tx(tx.clone(), received).map_err(wrap(OP))?;
            let _watch = self
                .process_transaction_record_in_block(ctx, dbtx, locked, &rec, Some(&block_meta))
                .map_err(wrap(OP))?;
        }
        Ok(())
    }

    /// Go's internal `rescan` (`wallet/rescan.go:212-356`), using ADR-0014 `R5`
    /// relaxed rescan-marker durability (`Store::initial_sync`, single durable
    /// flush on completion).
    fn rescan_inner(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_hash: &Hash,
        mut height: i32,
        progress: Option<&Sender<RescanProgress>>,
        received: i64,
    ) -> Result<(), AnyError> {
        let mut rescan_from = *start_hash;
        let mut inclusive = true;
        let mut sync_session = self.store().initial_sync();

        let batch_cap = n.max_blocks_per_rescan().max(1);

        let res: Result<(), AnyError> = (|| {
            loop {
                if let Some(err) = ctx.err() {
                    return Err(err);
                }

                let rescan_blocks: Vec<Hash> = self.store().view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    let hashes = self.tx_store().get_main_chain_block_hashes(
                        &mut r,
                        &Hash32(rescan_from.0),
                        inclusive,
                        batch_cap,
                    )?;
                    Ok(hashes.into_iter().map(|h| Hash(h.0)).collect())
                })?;
                if rescan_blocks.is_empty() {
                    break;
                }

                let _total_len = i32::try_from(rescan_blocks.len())
                    .map_err(|_| e!(Kind::Invalid, "rescan batch exceeds i32::MAX"))?;

                // Genesis block is not rescanned (`wallet/rescan.go:246-253`).
                let scan_slice: &[Hash] = if height == 0 {
                    height = 1;
                    if rescan_blocks.len() <= 1 {
                        break;
                    }
                    &rescan_blocks[1..]
                } else {
                    &rescan_blocks[..]
                };

                let pending: std::cell::RefCell<Vec<(Hash, Vec<MsgTx>)>> =
                    std::cell::RefCell::new(Vec::new());
                let pending_txs: std::cell::Cell<usize> = std::cell::Cell::new(0);

                let mut save_cb = |block_hash: &Hash, txs: &[MsgTx]| -> Result<(), AnyError> {
                    let next_count = pending_txs.get().saturating_add(txs.len());
                    pending_txs.set(next_count);
                    pending.borrow_mut().push((*block_hash, txs.to_vec()));
                    if next_count >= RESCAN_TX_FLUSH_THRESHOLD {
                        pending_txs.set(0);
                        let mut batch = pending.borrow_mut();
                        let mut locked = self.outpoints();
                        self.store().update(|dbtx| -> Result<(), AnyError> {
                            for (bh, btxs) in batch.iter() {
                                self.save_rescanned_block(
                                    ctx,
                                    dbtx,
                                    &mut locked,
                                    bh,
                                    btxs,
                                    received,
                                )?;
                            }
                            Ok(())
                        })?;
                        batch.clear();
                    }
                    Ok(())
                };

                let prev_end: std::cell::Cell<usize> = std::cell::Cell::new(0);
                let mut on_subrange_done = |sub_end: usize| -> Result<(), AnyError> {
                    if sub_end == 0 || sub_end <= prev_end.get() || sub_end > scan_slice.len() {
                        return Ok(());
                    }
                    prev_end.set(sub_end);
                    let sub_last_hash = scan_slice[sub_end.saturating_sub(1)];
                    let sub_len_i32 = i32::try_from(sub_end)
                        .map_err(|_| e!(Kind::Invalid, "rescan subrange exceeds i32::MAX"))?;
                    let sub_through = height.saturating_add(sub_len_i32).saturating_sub(1);

                    // When no wallet transactions were found in this subrange,
                    // advance the rescan marker via `InitialSync` relaxed
                    // durability (ADR-0014 R5). When transactions were found,
                    // save them and advance the marker in ONE durable
                    // transaction.
                    let mut batch = pending.borrow_mut();
                    if batch.is_empty() {
                        sync_session
                            .batch(|b| b.set_processed_marker(&Hash32(sub_last_hash.0)))
                            .map_err(|err| AnyError::new(err.to_string()))?;
                    } else {
                        pending_txs.set(0);
                        let mut locked = self.outpoints();
                        self.store().update(|dbtx| -> Result<(), AnyError> {
                            for (bh, btxs) in batch.iter() {
                                self.save_rescanned_block(
                                    ctx,
                                    dbtx,
                                    &mut locked,
                                    bh,
                                    btxs,
                                    received,
                                )?;
                            }
                            self.tx_store()
                                .update_processed_txs_block_marker(dbtx, &Hash32(sub_last_hash.0))
                        })?;
                        batch.clear();
                    }
                    drop(batch);

                    if let Some(ch) = progress {
                        let _ = ch.send(RescanProgress {
                            err: None,
                            scanned_through: sub_through,
                        });
                    }
                    Ok(())
                };

                n.rescan_with_progress(ctx, scan_slice, &mut save_cb, &mut on_subrange_done)?;
                if prev_end.get() < scan_slice.len() {
                    on_subrange_done(scan_slice.len())?;
                }

                let last_hash = scan_slice[scan_slice.len().saturating_sub(1)];
                let scanned_len = i32::try_from(scan_slice.len())
                    .map_err(|_| e!(Kind::Invalid, "rescan batch exceeds i32::MAX"))?;
                rescan_from = last_hash;
                height = height.saturating_add(scanned_len);
                inclusive = false;
            }

            Ok(())
        })();

        // Single durable flush on rescan exit (W1 crash safety).
        let finish_res = sync_session
            .finish()
            .map_err(|err| AnyError::new(format!("rescan durable flush: {err}")));
        res?;
        finish_res
    }

    /// Go's `Rescan` (`wallet/rescan.go:360-382`): synchronously rescans all
    /// main-chain blocks beginning at `start_hash` through the recorded tip.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.Rescan`.
    pub fn rescan(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_hash: &Hash,
    ) -> Result<(), AnyError> {
        self.rescan_received(ctx, n, start_hash, unix_now())
    }

    /// [`rescan`](Self::rescan) with an explicit `received` Unix timestamp
    /// stamped on newly recorded transactions.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.Rescan`.
    pub fn rescan_received(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_hash: &Hash,
        received: i64,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.Rescan");
        let start_height = self
            .store()
            .view(|tx| -> Result<i32, AnyError> {
                let mut r = tx;
                let raw = self
                    .tx_store()
                    .get_block_header(&mut r, &Hash32(start_hash.0))?;
                Ok(extract_block_header_height(&raw))
            })
            .map_err(wrap(OP))?;
        self.rescan_inner(ctx, n, start_hash, start_height, None, received)
            .map_err(wrap(OP))
    }

    /// Go's `RescanFromHeight` (`wallet/rescan.go:386-406`): synchronously
    /// rescans all main-chain blocks beginning at `start_height`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.RescanFromHeight`.
    pub fn rescan_from_height(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_height: i32,
    ) -> Result<(), AnyError> {
        self.rescan_from_height_received(ctx, n, start_height, unix_now())
    }

    /// [`rescan_from_height`](Self::rescan_from_height) with an explicit
    /// `received` Unix timestamp stamped on newly recorded transactions.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.RescanFromHeight`.
    pub fn rescan_from_height_received(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_height: i32,
        received: i64,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.RescanFromHeight");
        let start_hash = self
            .store()
            .view(|tx| -> Result<Hash, AnyError> {
                let mut r = tx;
                let h = self
                    .tx_store()
                    .get_main_chain_block_hash_for_height(&mut r, start_height)?;
                Ok(Hash(h.0))
            })
            .map_err(wrap(OP))?;
        self.rescan_inner(ctx, n, &start_hash, start_height, None, received)
            .map_err(wrap(OP))
    }

    /// Go's `RescanProgressFromHeight` (`wallet/rescan.go:419-443`): rescans
    /// all main-chain blocks starting at `start_height`, sending progress
    /// updates and any terminal error on `progress`, then dropping `progress`.
    pub fn rescan_progress_from_height(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_height: i32,
        progress: Sender<RescanProgress>,
    ) {
        self.rescan_progress_from_height_received(ctx, n, start_height, progress, unix_now());
    }

    /// [`rescan_progress_from_height`](Self::rescan_progress_from_height) with
    /// an explicit `received` Unix timestamp.
    pub fn rescan_progress_from_height_received(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_height: i32,
        progress: Sender<RescanProgress>,
        received: i64,
    ) {
        const OP: Op = Op::new("wallet.RescanProgressFromHeight");
        let start_hash = match self.store().view(|tx| -> Result<Hash, AnyError> {
            let mut r = tx;
            let h = self
                .tx_store()
                .get_main_chain_block_hash_for_height(&mut r, start_height)?;
            Ok(Hash(h.0))
        }) {
            Ok(h) => h,
            Err(err) => {
                let _ = progress.send(RescanProgress {
                    err: Some(e!(OP, err).into()),
                    scanned_through: 0,
                });
                return;
            }
        };
        if let Err(err) =
            self.rescan_inner(ctx, n, &start_hash, start_height, Some(&progress), received)
        {
            let _ = progress.send(RescanProgress {
                err: Some(e!(OP, err).into()),
                scanned_through: 0,
            });
        }
    }
}
