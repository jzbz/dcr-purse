// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! [`NetworkBackend`] implementation for [`Syncer`] (`spv/backend.go`, Spec 14
//! §4.21–§4.24, ADR-0014 `S13` & `R3`/`R4`/`R6`/`R7`/`R8`, ADR-0019 `FB2`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Instant;

use crossbeam_channel::bounded;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, InvType, InvVect, MAX_CFILTERS_V2_PER_BATCH, MAX_INV_PER_MSG,
    Message, MsgBlock, MsgInv, MsgTx, OutPoint,
};
use purse_chain::{
    DCP0005_ACTIVE_HEIGHT_MAINNET, DCP0005_ACTIVE_HEIGHT_TESTNET3,
    cfilter_v2_header_commitments_batch, dcp0005_merkle_root, merkle_roots,
};
use purse_ctx::{Cancel, Ctx};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Error, Kind, Op};
use purse_p2p::{MIX_PVER, RemotePeer};
use purse_store::Hash32;
use purse_wallet::{
    FilterProof, MixMessage, NetworkBackend, OwnedPreparedFilterScripts, RescanSave,
};

use crate::rescan::rescan_block;
use crate::sync::{ERR_STAKE_DIFFICULTY_UNSUPPORTED, Syncer};

/// Chunk size for overlapped rescan loading/matching (`R6`).
const RESCAN_CHUNK_BLOCKS: usize = 10_000;

/// Sub-window granularity for incremental marker & UI progress emission inside
/// a wide SPV rescan batch (matches Go `dcrwallet`'s 2,000-block cadence).
const RESCAN_PROGRESS_STRIDE: usize = 2_000;

/// Maximum blocks passed per `NetworkBackend::rescan_with_progress` call so the
/// 3-stage pipeline keeps multiple 10,000-block chunks in flight (`R6`/`R7`).
const SPV_MAX_BLOCKS_PER_RESCAN: usize = 40_000;

/// Maximum filters per single `getcfilterv2` fallback batch (`S13`: never blast
/// 2,000 individual `getcfilterv2` frames into a peer).
const MAX_SINGLE_CFILTER_CHUNK: usize = MAX_CFILTERS_V2_PER_BATCH as usize;

/// Converts a wallet [`MixMessage`] into a wire [`Message`].
pub(crate) fn mix_message_to_wire(msg: &MixMessage) -> Message {
    match msg {
        MixMessage::PairReq(m) => Message::MixPairReq(m.clone()),
        MixMessage::KeyExchange(m) => Message::MixKeyExchange(m.clone()),
        MixMessage::Ciphertexts(m) => Message::MixCiphertexts(m.clone()),
        MixMessage::SlotReserve(m) => Message::MixSlotReserve(m.clone()),
        MixMessage::FactoredPoly(m) => Message::MixFactoredPoly(m.clone()),
        MixMessage::DcNet(m) => Message::MixDCNet(m.clone()),
        MixMessage::Confirm(m) => Message::MixConfirm(m.clone()),
        MixMessage::Secrets(m) => Message::MixSecrets(m.clone()),
    }
}

/// Validates a block's regular/stake or DCP0005 combined merkle root
/// (`spv/backend.go:75-89`, Spec 14 §4.21), enforcing the pre- vs post-DCP0005
/// rule on mainnet and testnet3 so peers cannot forge a combined root on
/// pre-DCP0005 blocks by dropping stake transactions.
pub(crate) fn validate_block_merkle_roots(
    net: CurrencyNet,
    block: &MsgBlock,
) -> Result<(), AnyError> {
    match net {
        CurrencyNet::MAIN_NET => {
            if block.header.height < DCP0005_ACTIVE_HEIGHT_MAINNET as u32 {
                merkle_roots(block)
            } else {
                dcp0005_merkle_root(block)
            }
        }
        CurrencyNet::TEST_NET3 => {
            if block.header.height < DCP0005_ACTIVE_HEIGHT_TESTNET3 as u32 {
                merkle_roots(block)
            } else {
                dcp0005_merkle_root(block)
            }
        }
        _ => {
            if merkle_roots(block).is_ok() {
                return Ok(());
            }
            dcp0005_merkle_root(block)
        }
    }
}

impl Syncer {
    /// Fetches `hashes` from one peer `rp` and validates every block's merkle
    /// root, disconnecting `rp` on consensus mismatch (`spv/backend.go:67-92`).
    pub(crate) fn blocks_from_peer(
        &self,
        ctx: &Ctx,
        rp: &RemotePeer,
        hashes: &[Hash],
    ) -> Result<Vec<MsgBlock>, AnyError> {
        let start = Instant::now();
        let net = self.wallet.chain_params().net;
        let blocks = rp.blocks(ctx, hashes)?;
        for block in &blocks {
            if let Err(err) = validate_block_merkle_roots(net, block) {
                rp.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
        }
        self.record_peer_latency(rp.id(), start.elapsed());
        Ok(blocks)
    }

    /// Fetches `hashes` in order, splitting batches across connected peers in
    /// chunks of `<= cfg.max_blocks_per_getdata` (`<= 500`, ADR-0014 `R7`) and
    /// retrying failed chunks on another peer until `ctx` cancels.
    pub(crate) fn fetch_blocks_multi_peer(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
    ) -> Result<Vec<MsgBlock>, AnyError> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let max_chunk = self.cfg.max_blocks_per_getdata.clamp(1, 500);
        let peer_count = self.connected_peer_count().max(1);

        // Single chunk fast path when small or only 1 peer connected.
        if hashes.len() <= 4 || (peer_count <= 1 && hashes.len() <= max_chunk) {
            return self.fetch_blocks_single_chunk(ctx, hashes, None);
        }

        // Snapshot peers so each chunk targets a distinct peer on its first
        // attempt (`R7`) instead of piling onto the single lowest-EWMA peer.
        let peers = self.snapshot_peers();
        let effective_peers = peers.len().max(1);
        let target_chunk = hashes.len().div_ceil(effective_peers).clamp(1, max_chunk);
        let chunks: Vec<&[Hash]> = hashes.chunks(target_chunk).collect();
        let worker_count = chunks.len().min(effective_peers).clamp(1, 8);
        type BlockChunkSlot = Mutex<Option<Result<Vec<MsgBlock>, AnyError>>>;
        let ordered: Vec<BlockChunkSlot> = (0..chunks.len()).map(|_| Mutex::new(None)).collect();
        let next_idx = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let stop_ref = &stop;
        let peers_ref = &peers;
        let chunks_ref = &chunks;
        let ordered_ref = &ordered;

        let work = || {
            loop {
                if stop_ref.load(Ordering::Acquire) || ctx.is_done() {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                let Some(&ch) = chunks_ref.get(idx) else {
                    break;
                };
                let preferred = idx
                    .checked_rem(peers_ref.len())
                    .and_then(|pos| peers_ref.get(pos))
                    .cloned();
                // Use outer `ctx` for the wire request so an error on one peer
                // never cancels an in-flight `GetData` on a healthy peer.
                let res = self.fetch_blocks_single_chunk(ctx, ch, preferred);
                let failed = res.is_err();
                *ordered_ref[idx]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(res);
                if failed {
                    stop_ref.store(true, Ordering::Release);
                    break;
                }
            }
        };

        thread::scope(|scope| {
            for _ in 1..worker_count {
                let _ = thread::Builder::new()
                    .name("spv-blk-fetch".into())
                    .spawn_scoped(scope, work);
            }
            work();
        });

        let mut out = Vec::with_capacity(hashes.len());
        for slot in ordered {
            match slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
                Some(Ok(bs)) => out.extend(bs),
                Some(Err(err)) => return Err(err),
                None => {
                    return Err(ctx
                        .err()
                        .unwrap_or_else(|| AnyError::new("interrupted multi-peer block fetch")));
                }
            }
        }
        Ok(out)
    }

    fn fetch_blocks_single_chunk(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
        mut preferred: Option<Arc<RemotePeer>>,
    ) -> Result<Vec<MsgBlock>, AnyError> {
        let mut last_failed_peer: Option<u64> = None;
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let rp = if let Some(p) = preferred.take() {
                p
            } else {
                let Some(p) =
                    self.wait_for_remote_excluding(ctx, |_| true, true, last_failed_peer)?
                else {
                    continue;
                };
                p
            };
            match self.blocks_from_peer(ctx, &rp, hashes) {
                Ok(blocks) => return Ok(blocks),
                Err(err) => {
                    if let Some(cerr) = ctx.err() {
                        return Err(cerr);
                    }
                    last_failed_peer = Some(rp.id());
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "Unable to fetch blocks from {}: {err}",
                            rp.remote_addr()
                        ));
                    }
                }
            }
        }
    }

    /// Determines per-chunk main-chain contiguity and maximum height in ONE
    /// `redb` read transaction so `Syncer::cfilters_v2` can use `getcfsv2`
    /// batching (`S13`) on every contiguous `<= 100`-block slice even if the
    /// overall request contains gaps.
    fn chunk_contiguity_and_heights(&self, chunks: &[&[Hash]]) -> Vec<(bool, i32)> {
        self.wallet
            .store()
            .view(|tx| -> Result<Vec<(bool, i32)>, AnyError> {
                let mut out = Vec::with_capacity(chunks.len());
                for &chunk in chunks {
                    if chunk.is_empty() {
                        out.push((false, 0));
                        continue;
                    }
                    let mut contiguous = chunk.len() > 1;
                    let mut expected_h: Option<u32> = None;
                    let mut max_h: i32 = 0;
                    for hash in chunk {
                        let h32 = Hash32(hash.0);
                        match tx.block_height(&h32) {
                            Ok(Some(hu)) => {
                                max_h = max_h.max(i32::try_from(hu).unwrap_or(i32::MAX));
                                if let Some(exp) = expected_h
                                    && hu != exp
                                {
                                    contiguous = false;
                                }
                                expected_h = hu.checked_add(1);
                            }
                            _ => {
                                contiguous = false;
                                expected_h = None;
                            }
                        }
                    }
                    out.push((contiguous, max_h));
                }
                Ok(out)
            })
            .unwrap_or_else(|_| vec![(false, 0); chunks.len()])
    }

    /// Fetches one chunk (`<= 100`) of cfilters using `acquire_cfilter_peer`
    /// (`S6` + `S10`), `getcfsv2` batching (`S13`), and optional `S11`
    /// straggler hedging.
    fn fetch_cfilters_chunk(
        &self,
        ctx: &Ctx,
        chunk: &[Hash],
        contiguous: bool,
        last_height: i32,
        is_tail_chunk: bool,
    ) -> Result<Vec<FilterProof>, AnyError> {
        let mut last_failed_peer: Option<u64> = None;
        let far_future = Instant::now()
            .checked_add(std::time::Duration::from_secs(3600))
            .unwrap_or_else(Instant::now);
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let Some(lease) =
                self.acquire_cfilter_peer(ctx, last_height, last_failed_peer, far_future)?
            else {
                continue;
            };
            let primary_id = lease.rp.id();
            let primary_addr = lease.rp.remote_addr().to_string();
            match self.fetch_p2p_cfilters_hedged(
                ctx,
                ctx,
                lease,
                chunk,
                contiguous,
                last_height,
                is_tail_chunk,
                "spv.CFiltersV2",
            ) {
                Ok((_, fps, _)) => {
                    return Ok(fps
                        .into_iter()
                        .map(|fp| FilterProof {
                            filter: fp.filter,
                            proof_index: fp.proof_index,
                            proof: fp.proof_hashes,
                        })
                        .collect());
                }
                Err(err) => {
                    if let Some(cerr) = ctx.err() {
                        return Err(cerr);
                    }
                    last_failed_peer = Some(primary_id);
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "Error while fetching cfilters from {primary_addr}: {err}"
                        ));
                    }
                }
            }
        }
    }

    /// Loads committed filters for `chunk_hashes` in ONE read transaction
    /// (`R4`), fetching any missing below-birthday filters on demand via
    /// `self.cfilters_v2` with full `cfilter_v2_header_commitment` verification
    /// and without persisting them (ADR-0019 `FB2`).
    fn load_rescan_chunk_filters(
        &self,
        ctx: &Ctx,
        chunk_hashes: &[Hash],
    ) -> Result<Vec<([u8; 16], FilterV2)>, AnyError> {
        enum Entry {
            Stored([u8; 16], Vec<u8>),
            Missing(BlockHeader),
        }

        let entries: Vec<Entry> = self.wallet.store().view(|tx| -> Result<_, AnyError> {
            // ADR-0014 S4 / R4 fast path: when `chunk_hashes` spans a
            // contiguous main-chain height range, stream `CFilters` in ONE
            // sequential height-range scan instead of 2N point B-tree lookups.
            if let (Some(first_h), Some(last_h)) = (chunk_hashes.first(), chunk_hashes.last())
                && let (Some(h0), Some(h1)) = (
                    tx.block_height(&Hash32(first_h.0))
                        .map_err(|e| AnyError::new(e.to_string()))?,
                    tx.block_height(&Hash32(last_h.0))
                        .map_err(|e| AnyError::new(e.to_string()))?,
                )
                && h1 >= h0
                && usize::try_from(h1.saturating_sub(h0)).ok() == chunk_hashes.len().checked_sub(1)
            {
                let mut out: Vec<Option<Entry>> = (0..chunk_hashes.len()).map(|_| None).collect();
                let mut iter = tx
                    .cfilters_in(h0..=h1)
                    .map_err(|e| AnyError::new(e.to_string()))?;
                for item in iter.by_ref() {
                    let (height_key, cf_row) = item.map_err(|e| AnyError::new(e.to_string()))?;
                    if let Some(off) = height_key.0.checked_sub(h0)
                        && let Ok(idx) = usize::try_from(off)
                        && let Some(slot) = out.get_mut(idx)
                    {
                        *slot = Some(Entry::Stored(cf_row.key, cf_row.filter));
                    }
                }
                drop(iter);
                let mut r = tx;
                let mut dense = Vec::with_capacity(out.len());
                for (idx, slot) in out.into_iter().enumerate() {
                    if let Some(e) = slot {
                        dense.push(e);
                    } else {
                        let h32 = Hash32(chunk_hashes[idx].0);
                        let raw_hdr = self.wallet.tx_store().get_block_header(&mut r, &h32)?;
                        let (hdr, _) = BlockHeader::from_bytes(&raw_hdr.0)
                            .map_err(|e| AnyError::new(e.to_string()))?;
                        dense.push(Entry::Missing(hdr));
                    }
                }
                return Ok(dense);
            }

            let mut r = tx;
            let mut out = Vec::with_capacity(chunk_hashes.len());
            for hash in chunk_hashes {
                let h32 = Hash32(hash.0);
                match self.wallet.tx_store().cfilter_v2(&mut r, &h32) {
                    Ok((key, raw)) => out.push(Entry::Stored(key, raw)),
                    Err(err) if err.is_kind(Kind::NotExist) => {
                        let raw_hdr = self.wallet.tx_store().get_block_header(&mut r, &h32)?;
                        let (hdr, _) = BlockHeader::from_bytes(&raw_hdr.0)
                            .map_err(|e| AnyError::new(e.to_string()))?;
                        out.push(Entry::Missing(hdr));
                    }
                    Err(err) => return Err(err),
                }
            }
            Ok(out)
        })?;

        let mut missing_indices: Vec<usize> = Vec::new();
        let mut missing_hashes: Vec<Hash> = Vec::new();
        for (idx, e) in entries.iter().enumerate() {
            if matches!(e, Entry::Missing(_)) {
                missing_indices.push(idx);
                missing_hashes.push(chunk_hashes[idx]);
            }
        }

        let mut fetched_missing: HashMap<usize, ([u8; 16], FilterV2)> =
            HashMap::with_capacity(missing_indices.len());
        if !missing_hashes.is_empty() {
            let proofs = self.cfilters_v2(ctx, &missing_hashes)?;
            if proofs.len() != missing_hashes.len() {
                return Err(Error::from_parts(
                    Op::from("spv.Rescan"),
                    Kind::Protocol,
                    Some(AnyError::new(format!(
                        "backend returned {} cfilters for {} blocks",
                        proofs.len(),
                        missing_hashes.len()
                    ))),
                )
                .into());
            }
            let net = self.wallet.chain_params().net;
            let commit_items: Vec<(&BlockHeader, &FilterV2, u32, &[Hash])> = missing_indices
                .iter()
                .zip(proofs.iter())
                .filter_map(|(idx, fp)| match &entries[*idx] {
                    Entry::Missing(hdr) => {
                        Some((hdr, &fp.filter, fp.proof_index, fp.proof.as_slice()))
                    }
                    Entry::Stored(_, _) => None,
                })
                .collect();
            if let Err((_, err)) = cfilter_v2_header_commitments_batch(net, &commit_items) {
                return Err(err);
            }
            for (idx, fp) in missing_indices.iter().zip(proofs) {
                let Entry::Missing(ref hdr) = entries[*idx] else {
                    continue;
                };
                let key = blockcf2::key(&hdr.merkle_root);
                fetched_missing.insert(*idx, (key, fp.filter));
            }
        }

        let mut result = Vec::with_capacity(entries.len());
        for (idx, e) in entries.into_iter().enumerate() {
            match e {
                Entry::Stored(key, raw) => {
                    let f = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &raw)
                        .map_err(|err| AnyError::new(err.to_string()))?;
                    result.push((key, f));
                }
                Entry::Missing(_) => {
                    let pair = fetched_missing
                        .remove(&idx)
                        .ok_or_else(|| AnyError::new("missing fetched cfilter"))?;
                    result.push(pair);
                }
            }
        }
        Ok(result)
    }

    /// Matches `filters` in parallel across CPU cores using a cached
    /// [`OwnedPreparedFilterScripts`] (`R3`), with fallible `spawn_scoped` and
    /// caller inline fallback.
    pub(crate) fn match_filters_parallel(
        &self,
        filters: &[([u8; 16], FilterV2)],
        prepared: &OwnedPreparedFilterScripts,
    ) -> Vec<usize> {
        if filters.is_empty() || prepared.is_empty() {
            return Vec::new();
        }
        let work_units = filters.len().saturating_mul(prepared.len());
        let workers = thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(filters.len())
            .clamp(1, 32);

        if workers <= 1 || filters.len() < 64 || work_units < 100_000 {
            let mut hits = Vec::new();
            for (i, (key, filter)) in filters.iter().enumerate() {
                if filter.n() != 0 && prepared.matches_v2(filter, *key) {
                    hits.push(i);
                }
            }
            return hits;
        }

        let chunk_size = filters
            .len()
            .div_ceil(workers.saturating_mul(4))
            .clamp(32, 256);
        let chunks: Vec<&[([u8; 16], FilterV2)]> = filters.chunks(chunk_size).collect();
        let results: Vec<Mutex<Vec<usize>>> =
            (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
        let next_idx = AtomicUsize::new(0);
        let work = || {
            loop {
                let c_idx = next_idx.fetch_add(1, Ordering::Relaxed);
                let Some(&slice) = chunks.get(c_idx) else {
                    break;
                };
                let offset = c_idx.saturating_mul(chunk_size);
                let mut local = Vec::new();
                for (j, (key, filter)) in slice.iter().enumerate() {
                    if filter.n() != 0 && prepared.matches_v2(filter, *key) {
                        local.push(offset.saturating_add(j));
                    }
                }
                *results[c_idx]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = local;
            }
        };
        thread::scope(|scope| {
            for _ in 1..workers.min(chunks.len()) {
                let _ = thread::Builder::new()
                    .name("spv-gcs-match".into())
                    .spawn_scoped(scope, work);
            }
            work();
        });
        let mut all_hits = Vec::new();
        for slot in results {
            all_hits.extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
        }
        all_hits
    }

    /// Fetches `hashes` using the R8 discovery block cache first, fetching only
    /// misses over the network via `fetch_blocks_multi_peer` (`R7`).
    fn fetch_blocks_with_cache(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
        populate_cache: bool,
    ) -> Result<Vec<MsgBlock>, AnyError> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }

        let mut resolved: Vec<Option<MsgBlock>> = vec![None; hashes.len()];
        let mut miss_positions: Vec<usize> = Vec::new();
        let mut miss_hashes: Vec<Hash> = Vec::new();
        let mut seen_miss: HashSet<Hash> = HashSet::new();

        {
            let cache = self
                .discovery_block_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (i, h) in hashes.iter().enumerate() {
                if let Some(b) = cache.get(h) {
                    resolved[i] = Some(b);
                } else {
                    miss_positions.push(i);
                    if seen_miss.insert(*h) {
                        miss_hashes.push(*h);
                    }
                }
            }
        }

        if !miss_hashes.is_empty() {
            let fetched = self.fetch_blocks_multi_peer(ctx, &miss_hashes)?;
            let mut by_hash: HashMap<Hash, MsgBlock> = HashMap::with_capacity(fetched.len());
            for (h, b) in miss_hashes.into_iter().zip(fetched) {
                if populate_cache {
                    let mut cache = self
                        .discovery_block_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    cache.insert(h, b.clone());
                }
                by_hash.insert(h, b);
            }
            for pos in miss_positions {
                let h = hashes[pos];
                if let Some(b) = by_hash.get(&h) {
                    resolved[pos] = Some(b.clone());
                }
            }
        }

        resolved
            .into_iter()
            .map(|opt| opt.ok_or_else(|| AnyError::new("missing fetched block")))
            .collect()
    }
}

impl NetworkBackend for Syncer {
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        // Populate R8 cache only while initial sync is active (discovery runs
        // before `initial_sync_done` closes and cache is cleared right after
        // rescan finishes so steady-state RSS is 0).
        let populate = !self.initial_sync_finished.load(Ordering::Acquire);
        self.fetch_blocks_with_cache(ctx, block_hashes, populate)
    }

    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        if block_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let chunks: Vec<&[Hash]> = block_hashes.chunks(MAX_SINGLE_CFILTER_CHUNK).collect();
        let meta = self.chunk_contiguity_and_heights(&chunks);

        if chunks.len() == 1 {
            let (contiguous, last_h) = meta[0];
            return self.fetch_cfilters_chunk(ctx, chunks[0], contiguous, last_h, false);
        }

        // Sliding-window multi-peer parallel cfilter fetcher (`K = cfilter_window_k`,
        // `<= max_cfilters_per_peer` per peer, fallible `spawn_scoped` with
        // inline caller worker).
        let worker_count = self.cfg.cfilter_window_k.clamp(1, 40).min(chunks.len());
        type FilterChunkSlot = Mutex<Option<Result<Vec<FilterProof>, AnyError>>>;
        let ordered: Vec<FilterChunkSlot> = (0..chunks.len()).map(|_| Mutex::new(None)).collect();
        let next_idx = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let stop_ref = &stop;
        let chunks_ref = &chunks;
        let meta_ref = &meta;
        let ordered_ref = &ordered;
        let total_chunks = chunks.len();

        let work = || {
            loop {
                if stop_ref.load(Ordering::Acquire) || ctx.is_done() {
                    break;
                }
                let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                let Some(&ch) = chunks_ref.get(idx) else {
                    break;
                };
                let (contiguous, last_h) = meta_ref[idx];
                let is_tail = idx.saturating_add(2) >= total_chunks;
                // Use outer `ctx` so a failure on one chunk never cancels an
                // in-flight `GetCFsV2` on another peer (`received unrequested many cfilter`).
                let res = self.fetch_cfilters_chunk(ctx, ch, contiguous, last_h, is_tail);
                let failed = res.is_err();
                *ordered_ref[idx]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(res);
                if failed {
                    stop_ref.store(true, Ordering::Release);
                    break;
                }
            }
        };

        thread::scope(|scope| {
            for _ in 1..worker_count {
                let _ = thread::Builder::new()
                    .name("spv-cf-rpc".into())
                    .spawn_scoped(scope, work);
            }
            work();
        });

        let mut out = Vec::with_capacity(block_hashes.len());
        for slot in ordered {
            match slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
                Some(Ok(fps)) => out.extend(fps),
                Some(Err(err)) => return Err(err),
                None => {
                    return Err(ctx
                        .err()
                        .unwrap_or_else(|| AnyError::new("interrupted multi-peer cfilter fetch")));
                }
            }
        }
        Ok(out)
    }

    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        let relevant = self.wallet.determine_relevant_txs(txs)?;
        let mut inv_list = Vec::with_capacity(txs.len());

        for (i, tx) in txs.iter().enumerate() {
            let hash = tx.tx_hash();
            if !relevant.get(i).copied().unwrap_or(false) {
                let inserted = {
                    let mut mp = self.mempool.lock().unwrap_or_else(PoisonError::into_inner);
                    if let std::collections::hash_map::Entry::Vacant(e) = mp.entry(hash) {
                        e.insert(tx.clone());
                        true
                    } else {
                        false
                    }
                };
                if inserted {
                    self.schedule_mempool_evict(ctx, hash)?;
                }
            }
            if inv_list.len() >= usize::try_from(MAX_INV_PER_MSG).unwrap_or(usize::MAX) {
                return Err(Error::from_parts(
                    Op::from("spv.PublishTransactions"),
                    Kind::Protocol,
                    Some(AnyError::new("too many inv vectors in publish")),
                )
                .into());
            }
            inv_list.push(InvVect {
                inv_type: InvType::TX,
                hash,
            });
        }

        // Phase 10 OQ4 (a) / Q-22: snapshot peers outside `remotes` lock and
        // announce to all peers rather than aborting on the first dead peer.
        let peers = self.snapshot_peers();
        if peers.is_empty() {
            return Err(Error::from_parts(
                Op::from("spv.PublishTransactions"),
                Kind::NoPeers,
                Some(AnyError::new("no peers")),
            )
            .into());
        }

        let msg = Message::Inv(MsgInv {
            inv_list: inv_list.clone(),
        });
        let mut sent_ok: usize = 0;
        let mut first_err: Option<AnyError> = None;
        for rp in peers {
            for iv in &inv_list {
                rp.invs_sent().add(iv.hash);
            }
            match rp.send_message(ctx, msg.clone()) {
                Ok(()) => sent_ok = sent_ok.saturating_add(1),
                Err(err) => {
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "spv.PublishTransactions: peer {} send failed: {err}",
                            rp.remote_addr()
                        ));
                    }
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if sent_ok == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }
        Ok(())
    }

    fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError> {
        const OP: &str = "spv.PublishMixMessages";
        let mut inv_list = Vec::with_capacity(msgs.len());
        let mut own_prs = Vec::new();

        for m in msgs {
            let wire_msg = mix_message_to_wire(m);
            let hash = wire_msg
                .mix_hash()
                .ok_or_else(|| {
                    Error::from_parts(
                        Op::from(OP),
                        Kind::Invalid,
                        Some(AnyError::new("not a mix message")),
                    )
                })?
                .map_err(|e| {
                    Error::from_parts(
                        Op::from(OP),
                        Kind::Protocol,
                        Some(AnyError::new(e.to_string())),
                    )
                })?;
            if let MixMessage::KeyExchange(ke) = m
                && let Some(pr_hash) = ke
                    .seen_prs
                    .get(usize::try_from(ke.pos).unwrap_or(usize::MAX))
            {
                own_prs.push(*pr_hash);
            }
            if inv_list.len() >= usize::try_from(MAX_INV_PER_MSG).unwrap_or(usize::MAX) {
                return Err(Error::from_parts(
                    Op::from(OP),
                    Kind::Protocol,
                    Some(AnyError::new("too many mix inv vectors")),
                )
                .into());
            }
            inv_list.push(InvVect {
                inv_type: InvType::MIX,
                hash,
            });
        }

        let peers = self.snapshot_peers();
        if peers.is_empty() {
            return Err(Error::from_parts(
                Op::from(OP),
                Kind::NoPeers,
                Some(AnyError::new("no peers")),
            )
            .into());
        }

        let msg = Message::Inv(MsgInv {
            inv_list: inv_list.clone(),
        });
        let mut mix_capable: usize = 0;
        let mut sent_ok: usize = 0;
        let mut first_err: Option<AnyError> = None;
        for rp in peers {
            if rp.pver() < MIX_PVER {
                continue;
            }
            mix_capable = mix_capable.saturating_add(1);
            for iv in &inv_list {
                rp.invs_sent().add(iv.hash);
            }
            for pr in &own_prs {
                rp.invs_sent().add(*pr);
            }
            match rp.send_message(ctx, msg.clone()) {
                Ok(()) => sent_ok = sent_ok.saturating_add(1),
                Err(err) => {
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "spv.PublishMixMessages: peer {} send failed: {err}",
                            rp.remote_addr()
                        ));
                    }
                    if first_err.is_none() {
                        first_err =
                            Some(Error::from_parts(Op::from(OP), Kind::Other, Some(err)).into());
                    }
                }
            }
        }

        if mix_capable == 0 {
            return Err(Error::from_parts(
                Op::from(OP),
                Kind::Protocol,
                Some(AnyError::new(
                    "no connected peers support the mixing protocol version",
                )),
            )
            .into());
        }
        if sent_ok == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }
        // Mark our own locally-accepted mix messages as seen so redundant inv
        // echoes from other peers do not trigger unnecessary downloads.
        for iv in &inv_list {
            self.seen_mix_msgs.add(iv.hash);
        }
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        let mut st = self
            .filter_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if reload {
            st.rescan_filter = purse_wallet::RescanFilter::new(&[], &[]);
            st.filter_data.clear();
            st.prepared = None;
        }
        for addr in addrs {
            st.rescan_filter.add_address(addr);
            let (_, script) = addr.payment_script();
            if !script.is_empty() {
                st.filter_data.push(script);
                st.prepared = None;
            }
        }
        for op in outpoints {
            st.rescan_filter.add_unspent_outpoint(*op);
        }
        Ok(())
    }

    fn rescan(
        &self,
        ctx: &Ctx,
        block_hashes: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        let mut noop = |_end: usize| Ok(());
        self.rescan_with_progress(ctx, block_hashes, save, &mut noop)
    }

    fn rescan_with_progress(
        &self,
        ctx: &Ctx,
        block_hashes: &[Hash],
        save: &mut RescanSave<'_>,
        on_subrange_done: &mut dyn FnMut(usize) -> Result<(), AnyError>,
    ) -> Result<(), AnyError> {
        if block_hashes.is_empty() {
            return Ok(());
        }

        // Reuse cached `Arc<OwnedPreparedFilterScripts>`; `rescan_block`
        // updates `st.rescan_filter`'s unspent outpoints in block order.
        let prepared = {
            let mut st = self
                .filter_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.prepared_scripts()
        };

        let chunks: Vec<&[Hash]> = block_hashes.chunks(RESCAN_CHUNK_BLOCKS).collect();

        // Helper to scan one completed chunk's matched blocks in ascending
        // 2,000-block sub-windows and emit `on_subrange_done`.
        let mut consume_chunk = |base_offset: usize,
                                 ch: &[Hash],
                                 matched: &[(usize, MsgBlock)]|
         -> Result<(), AnyError> {
            let mut match_cursor = 0usize;
            let mut sub_start = 0usize;
            while sub_start < ch.len() {
                let sub_end = sub_start
                    .saturating_add(RESCAN_PROGRESS_STRIDE)
                    .min(ch.len());
                while match_cursor < matched.len() && matched[match_cursor].0 < sub_end {
                    if let Some(err) = ctx.err() {
                        return Err(err);
                    }
                    let (idx_in_chunk, ref block) = matched[match_cursor];
                    let matched_txs = {
                        let mut st = self
                            .filter_state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        rescan_block(&mut st.rescan_filter, self.wallet.chain_params(), block)
                    };
                    if !matched_txs.is_empty() {
                        save(&ch[idx_in_chunk], &matched_txs)?;
                    }
                    match_cursor = match_cursor.saturating_add(1);
                }
                on_subrange_done(base_offset.saturating_add(sub_end))?;
                sub_start = sub_end;
            }
            Ok(())
        };

        // Single-chunk fast path avoids extra thread overhead on small rescans.
        if chunks.len() == 1 {
            let ch = chunks[0];
            let filters = self.load_rescan_chunk_filters(ctx, ch)?;
            let matched_indices = self.match_filters_parallel(&filters, &prepared);
            let matched_pairs = if matched_indices.is_empty() {
                Vec::new()
            } else {
                let matched_hashes: Vec<Hash> = matched_indices.iter().map(|&i| ch[i]).collect();
                let blocks = self.fetch_blocks_with_cache(ctx, &matched_hashes, false)?;
                matched_indices.into_iter().zip(blocks).collect()
            };
            return consume_chunk(0, ch, &matched_pairs);
        }

        // ADR-0014 R6/R7 3-stage pipeline:
        //   Stage 1 (`spv-rescan-cf`): load cfilters + parallel SoA SipHash match for chunk k+2
        //   Stage 2 (`spv-rescan-blk`): multi-peer block fetch (`R7` + `R8` cache) for chunk k+1
        //   Stage 3 (caller): sequential `rescan_block` + save + 2,000-block progress for chunk k
        type FilterStageMsg = Result<(usize, Vec<usize>), AnyError>;
        type BlockStageMsg = Result<(usize, Vec<(usize, MsgBlock)>), AnyError>;

        let (match_tx, match_rx) = bounded::<FilterStageMsg>(2);
        let (blk_tx, blk_rx) = bounded::<BlockStageMsg>(1);
        let stop = AtomicBool::new(false);
        let stop_ref = &stop;

        let pipeline_opt = thread::scope(|scope| -> Option<Result<(), AnyError>> {
            let chunks_ref = &chunks;
            let Ok(blk_worker) = thread::Builder::new()
                .name("spv-rescan-blk".into())
                .spawn_scoped(scope, move || {
                    while let Ok(msg) = match_rx.recv() {
                        match msg {
                            Err(err) => {
                                stop_ref.store(true, Ordering::Release);
                                let _ = blk_tx.send(Err(err));
                                break;
                            }
                            Ok((c_idx, matched_indices)) => {
                                if stop_ref.load(Ordering::Acquire) {
                                    break;
                                }
                                if let Some(err) = ctx.err() {
                                    stop_ref.store(true, Ordering::Release);
                                    let _ = blk_tx.send(Err(err));
                                    break;
                                }
                                if matched_indices.is_empty() {
                                    if blk_tx.send(Ok((c_idx, Vec::new()))).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                let ch = chunks_ref[c_idx];
                                let matched_hashes: Vec<Hash> =
                                    matched_indices.iter().map(|&i| ch[i]).collect();
                                match self.fetch_blocks_with_cache(ctx, &matched_hashes, false) {
                                    Ok(blocks) => {
                                        let pairs =
                                            matched_indices.into_iter().zip(blocks).collect();
                                        if blk_tx.send(Ok((c_idx, pairs))).is_err() {
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        stop_ref.store(true, Ordering::Release);
                                        let _ = blk_tx.send(Err(err));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                })
            else {
                return None;
            };

            let prep_ref = &prepared;
            let Ok(cf_worker) = thread::Builder::new()
                .name("spv-rescan-cf".into())
                .spawn_scoped(scope, move || {
                    for (c_idx, &ch) in chunks_ref.iter().enumerate() {
                        if stop_ref.load(Ordering::Acquire) {
                            break;
                        }
                        if let Some(err) = ctx.err() {
                            let _ = match_tx.send(Err(err));
                            break;
                        }
                        let filters = match self.load_rescan_chunk_filters(ctx, ch) {
                            Ok(f) => f,
                            Err(err) => {
                                // Send the error before signaling stop so Stage 2
                                // forwards it instead of breaking early on `stop_ref`.
                                let _ = match_tx.send(Err(err));
                                stop_ref.store(true, Ordering::Release);
                                break;
                            }
                        };
                        let matched_indices = self.match_filters_parallel(&filters, prep_ref);
                        if match_tx.send(Ok((c_idx, matched_indices))).is_err() {
                            break;
                        }
                    }
                })
            else {
                // Stage 1 spawn failed before sending anything (`match_tx` was
                // dropped with the unspawned closure): stop and join Stage 2,
                // then fall back inline.
                stop_ref.store(true, Ordering::Release);
                drop(blk_rx);
                let _ = blk_worker.join();
                return None;
            };

            let mut out_res = Ok(());
            let mut completed_chunks = 0usize;
            while let Ok(item) = blk_rx.recv() {
                match item {
                    Ok((c_idx, pairs)) => {
                        let ch = chunks[c_idx];
                        if let Err(err) =
                            consume_chunk(c_idx.saturating_mul(RESCAN_CHUNK_BLOCKS), ch, &pairs)
                        {
                            stop_ref.store(true, Ordering::Release);
                            out_res = Err(err);
                            break;
                        }
                        completed_chunks = completed_chunks.saturating_add(1);
                    }
                    Err(err) => {
                        stop_ref.store(true, Ordering::Release);
                        out_res = Err(err);
                        break;
                    }
                }
            }
            drop(blk_rx);
            let _ = cf_worker.join();
            let _ = blk_worker.join();
            if out_res.is_ok() {
                if let Some(err) = ctx.err() {
                    out_res = Err(err);
                } else if completed_chunks != chunks.len() {
                    out_res = Err(AnyError::new(format!(
                        "spv.rescan: pipeline terminated after {completed_chunks}/{} chunks",
                        chunks.len()
                    )));
                }
            }
            Some(out_res)
        });

        if let Some(res) = pipeline_opt {
            return res;
        }
        for (c_idx, &ch) in chunks.iter().enumerate() {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let filters = self.load_rescan_chunk_filters(ctx, ch)?;
            let matched_indices = self.match_filters_parallel(&filters, &prepared);
            let matched_pairs = if matched_indices.is_empty() {
                Vec::new()
            } else {
                let matched_hashes: Vec<Hash> = matched_indices.iter().map(|&i| ch[i]).collect();
                let blocks = self.fetch_blocks_with_cache(ctx, &matched_hashes, false)?;
                matched_indices.into_iter().zip(blocks).collect()
            };
            consume_chunk(
                c_idx.saturating_mul(RESCAN_CHUNK_BLOCKS),
                ch,
                &matched_pairs,
            )?;
        }
        Ok(())
    }

    fn max_blocks_per_rescan(&self) -> usize {
        SPV_MAX_BLOCKS_PER_RESCAN
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Err(Error::from_parts(
            Op::from("spv.StakeDifficulty"),
            Kind::Invalid,
            Some(AnyError::new(ERR_STAKE_DIFFICULTY_UNSUPPORTED)),
        )
        .into())
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        self.synced_status()
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel_on(&self.done_ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dcroxide_chaincfg::simnet_params;
    use purse_p2p::{AddrBook, LocalPeer};
    use purse_snacl::{Limits, OsRandom};
    use purse_store::OpenOptions;
    use purse_wallet::{Config as WalletConfig, NetworkBackend, Wallet};

    #[test]
    fn rescan_pipeline_propagates_stage1_error_across_multiple_chunks() {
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
            Some(&[0x33u8; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create wallet");
        let wallet = Arc::new(
            Wallet::open(
                store,
                params,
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

        // Request > RESCAN_CHUNK_BLOCKS (2 chunks) of unknown hashes with no
        // peers connected so Stage 1 (`cf_worker`) errors out; Stage 3 MUST
        // propagate the error instead of returning Ok(()).
        let mut hashes = Vec::with_capacity(RESCAN_CHUNK_BLOCKS + 4);
        for i in 0..(RESCAN_CHUNK_BLOCKS + 4) {
            let mut b = [0u8; 32];
            b[..8].copy_from_slice(&(i as u64 + 1).to_le_bytes());
            hashes.push(Hash(b));
        }
        let ctx = Ctx::background();
        let err = syncer
            .rescan_with_progress(&ctx, &hashes, &mut |_, _| Ok(()), &mut |_| Ok(()))
            .expect_err("multi-chunk rescan must propagate Stage-1 error");
        assert!(
            !err.to_string().is_empty(),
            "returned error should carry diagnostic detail"
        );
    }
}
