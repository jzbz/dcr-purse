// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! [`NetworkBackend`] implementation for [`Syncer`] (`spv/backend.go`, Spec 14
//! §4.21–§4.24, ADR-0014 `S13` & `R3`/`R4`/`R6`/`R7`/`R8`, ADR-0019 `FB2`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::Instant;

use crossbeam_channel::bounded;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, InvType, InvVect, MAX_CFILTERS_V2_PER_BATCH, MAX_INV_PER_MSG, Message, MsgBlock,
    MsgInv, MsgTx, OutPoint,
};
use purse_chain::{cfilter_v2_header_commitment, dcp0005_merkle_root, merkle_roots};
use purse_ctx::{Cancel, Ctx};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Error, Kind, Op};
use purse_p2p::{MIX_PVER, PVER, RemotePeer};
use purse_store::Hash32;
use purse_wallet::{FilterProof, MixMessage, NetworkBackend, PreparedFilterScripts, RescanSave};

use crate::rescan::rescan_block;
use crate::sync::{ERR_STAKE_DIFFICULTY_UNSUPPORTED, Syncer};

/// Chunk size for overlapped rescan loading/matching (`R6`).
const RESCAN_CHUNK_BLOCKS: usize = 10_000;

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
/// (`spv/backend.go:75-89`, Spec 14 §4.21).
pub(crate) fn validate_block_merkle_roots(block: &MsgBlock) -> Result<(), AnyError> {
    if merkle_roots(block).is_ok() {
        return Ok(());
    }
    dcp0005_merkle_root(block)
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
        let blocks = rp.blocks(ctx, hashes)?;
        for block in &blocks {
            if let Err(err) = validate_block_merkle_roots(block) {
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

        let (job_tx, job_rx) = bounded::<(usize, &[Hash])>(chunks.len());
        for (idx, ch) in chunks.iter().enumerate() {
            let _ = job_tx.send((idx, *ch));
        }
        drop(job_tx);

        let (res_tx, res_rx) = bounded::<(usize, Result<Vec<MsgBlock>, AnyError>)>(chunks.len());
        let (work_ctx, work_cancel) = ctx.with_cancel();
        let mut work_cancel = Some(work_cancel);
        let peers_ref = &peers;

        thread::scope(|scope| {
            for _ in 0..worker_count {
                let jrx = job_rx.clone();
                let rtx = res_tx.clone();
                let wctx = work_ctx.clone();
                scope.spawn(move || {
                    while let Ok((idx, ch)) = jrx.recv() {
                        if wctx.is_done() {
                            break;
                        }
                        let preferred = idx
                            .checked_rem(peers_ref.len())
                            .and_then(|pos| peers_ref.get(pos))
                            .cloned();
                        let res = self.fetch_blocks_single_chunk(&wctx, ch, preferred);
                        let failed = res.is_err();
                        let _ = rtx.send((idx, res));
                        if failed {
                            break;
                        }
                    }
                });
            }
            drop(res_tx);

            let mut ordered: Vec<Option<Vec<MsgBlock>>> = vec![None; chunks.len()];
            let mut first_err: Option<AnyError> = None;
            while let Ok((idx, res)) = res_rx.recv() {
                match res {
                    Ok(bs) => ordered[idx] = Some(bs),
                    Err(err) => {
                        if first_err.is_none() {
                            first_err = Some(err);
                            drop(work_cancel.take());
                            break;
                        }
                    }
                }
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            let mut out = Vec::with_capacity(hashes.len());
            for slot in ordered {
                let bs = slot.ok_or_else(|| {
                    ctx.err()
                        .unwrap_or_else(|| AnyError::new("interrupted multi-peer block fetch"))
                })?;
                out.extend(bs);
            }
            Ok(out)
        })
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

    /// Checks whether `hashes` form a contiguous ascending run in the wallet's
    /// main chain (`h, h+1, ..., h+n-1`), enabling `getcfsv2` batching (`S13`).
    fn is_contiguous_main_chain(&self, hashes: &[Hash]) -> bool {
        if hashes.len() <= 1 {
            return false;
        }
        self.wallet
            .store()
            .view(|tx| -> Result<bool, AnyError> {
                let mut expected_h: Option<u32> = None;
                for hash in hashes {
                    let h32 = Hash32(hash.0);
                    let Ok(Some(hu)) = tx.block_height(&h32) else {
                        return Ok(false);
                    };
                    if let Some(exp) = expected_h
                        && hu != exp
                    {
                        return Ok(false);
                    }
                    expected_h = hu.checked_add(1);
                }
                Ok(true)
            })
            .unwrap_or(false)
    }

    /// Fetches one chunk (`<= 100`) of cfilters using `getcfsv2` when
    /// `contiguous && rp.pver() >= 11` (`S13`), or `getcfilterv2` otherwise.
    fn fetch_cfilters_chunk(
        &self,
        ctx: &Ctx,
        chunk: &[Hash],
        contiguous: bool,
    ) -> Result<Vec<FilterProof>, AnyError> {
        let mut last_failed_peer: Option<u64> = None;
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            let rp = self.wait_for_remote_excluding(ctx, |_| true, true, last_failed_peer)?;
            let Some(rp) = rp else {
                continue;
            };
            let start = Instant::now();
            let res = if contiguous && chunk.len() > 1 && rp.pver() >= PVER {
                let first = chunk[0];
                let last = chunk[chunk.len().saturating_sub(1)];
                match rp.batched_cfilters_v2(ctx, first, last) {
                    Ok(fps) if fps.len() == chunk.len() => Ok(fps),
                    Ok(fps) => {
                        let msg = format!(
                            "peer returned unexpected number of filters (got {}, want {})",
                            fps.len(),
                            chunk.len()
                        );
                        let err: AnyError = Error::from_parts(
                            Op::from("spv.CFiltersV2"),
                            Kind::Protocol,
                            Some(AnyError::new(msg)),
                        )
                        .into();
                        rp.disconnect(Some(AnyError::new(err.to_string())));
                        Err(err)
                    }
                    Err(err) => Err(err),
                }
            } else {
                rp.cfilters_v2(ctx, chunk)
            };

            match res {
                Ok(fps) => {
                    self.record_peer_latency(rp.id(), start.elapsed());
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
                    last_failed_peer = Some(rp.id());
                    if let Some(l) = &self.log {
                        l.debug(&format!(
                            "Error while fetching cfilters from {}: {err}",
                            rp.remote_addr()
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
            for ((idx, fp), _hash) in missing_indices
                .iter()
                .zip(proofs)
                .zip(missing_hashes.iter())
            {
                let Entry::Missing(ref hdr) = entries[*idx] else {
                    continue;
                };
                cfilter_v2_header_commitment(net, hdr, &fp.filter, fp.proof_index, &fp.proof)?;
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

    /// Matches `filters` in parallel across CPU cores using
    /// [`PreparedFilterScripts`] (`R3`).
    pub(crate) fn match_filters_parallel(
        &self,
        filters: &[([u8; 16], FilterV2)],
        filter_data: &[Vec<u8>],
    ) -> Vec<usize> {
        if filters.is_empty() || filter_data.is_empty() {
            return Vec::new();
        }
        let slices: Vec<&[u8]> = filter_data.iter().map(Vec::as_slice).collect();
        let work_units = filters.len().saturating_mul(filter_data.len());
        let workers = thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(filters.len())
            .clamp(1, 8);

        if workers <= 1 || filters.len() < 64 || work_units < 100_000 {
            let prepared = PreparedFilterScripts::new(&slices);
            let mut hits = Vec::new();
            for (i, (key, filter)) in filters.iter().enumerate() {
                if filter.n() != 0 && prepared.matches_v2(filter, *key) {
                    hits.push(i);
                }
            }
            return hits;
        }

        let prepared = PreparedFilterScripts::new(&slices);
        let chunk_size = filters.len().div_ceil(workers);
        let mut all_hits = Vec::new();
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for (w_idx, slice) in filters.chunks(chunk_size).enumerate() {
                let offset = w_idx.saturating_mul(chunk_size);
                let prep_ref = &prepared;
                handles.push(scope.spawn(move || {
                    let mut local = Vec::new();
                    for (j, (key, filter)) in slice.iter().enumerate() {
                        if filter.n() != 0 && prep_ref.matches_v2(filter, *key) {
                            local.push(offset.saturating_add(j));
                        }
                    }
                    local
                }));
            }
            for h in handles {
                if let Ok(local) = h.join() {
                    all_hits.extend(local);
                }
            }
        });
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
        let contiguous = self.is_contiguous_main_chain(block_hashes);
        let mut out = Vec::with_capacity(block_hashes.len());
        for chunk in block_hashes.chunks(MAX_SINGLE_CFILTER_CHUNK) {
            let fps = self.fetch_cfilters_chunk(ctx, chunk, contiguous)?;
            out.extend(fps);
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
        let mut first_err: Option<AnyError> = None;
        for rp in peers {
            for iv in &inv_list {
                rp.invs_sent().add(iv.hash);
            }
            if let Err(err) = rp.send_message(ctx, msg.clone())
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        if let Some(err) = first_err {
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
        let mut sent_any = false;
        let mut first_err: Option<AnyError> = None;
        for rp in peers {
            if rp.pver() < MIX_PVER {
                continue;
            }
            sent_any = true;
            for iv in &inv_list {
                rp.invs_sent().add(iv.hash);
            }
            for pr in &own_prs {
                rp.invs_sent().add(*pr);
            }
            if let Err(err) = rp.send_message(ctx, msg.clone())
                && first_err.is_none()
            {
                first_err = Some(Error::from_parts(Op::from(OP), Kind::Other, Some(err)).into());
            }
        }

        if let Some(err) = first_err {
            return Err(err);
        }
        if !sent_any {
            return Err(Error::from_parts(
                Op::from(OP),
                Kind::Protocol,
                Some(AnyError::new(
                    "no connected peers support the mixing protocol version",
                )),
            )
            .into());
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
        }
        for addr in addrs {
            st.rescan_filter.add_address(addr);
            let (_, script) = addr.payment_script();
            if !script.is_empty() {
                st.filter_data.push(script);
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
        if block_hashes.is_empty() {
            return Ok(());
        }

        // Snapshot filter scripts once for the batch; rescan_block updates the
        // precise RescanFilter's unspent outpoint set as blocks are scanned.
        let filter_data = {
            let st = self
                .filter_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            st.filter_data.clone()
        };

        let chunks: Vec<&[Hash]> = block_hashes.chunks(RESCAN_CHUNK_BLOCKS).collect();

        // Single-chunk fast path avoids extra thread overhead on small rescans.
        if chunks.len() == 1 {
            let filters = self.load_rescan_chunk_filters(ctx, block_hashes)?;
            let matched_indices = self.match_filters_parallel(&filters, &filter_data);
            if matched_indices.is_empty() {
                return Ok(());
            }
            let matched_hashes: Vec<Hash> =
                matched_indices.iter().map(|&i| block_hashes[i]).collect();
            let blocks = self.fetch_blocks_with_cache(ctx, &matched_hashes, false)?;
            for (h, block) in matched_hashes.iter().zip(blocks.iter()) {
                if let Some(err) = ctx.err() {
                    return Err(err);
                }
                let matched = {
                    let mut st = self
                        .filter_state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    rescan_block(&mut st.rescan_filter, self.wallet.chain_params(), block)
                };
                if !matched.is_empty() {
                    save(h, &matched)?;
                }
            }
            return Ok(());
        }

        // ADR-0014 R6: overlap filter loading + parallel matching of chunk k+1
        // with block fetching + saving of chunk k.
        let (tx, rx) = bounded::<Result<(Vec<Hash>, Vec<MsgBlock>), AnyError>>(1);
        let (work_ctx, work_cancel) = ctx.with_cancel();
        let mut work_cancel = Some(work_cancel);

        thread::scope(|scope| {
            let wctx = work_ctx.clone();
            let fd = &filter_data;
            let producer = scope.spawn(move || {
                for ch in &chunks {
                    if wctx.is_done() {
                        break;
                    }
                    let filters = match self.load_rescan_chunk_filters(&wctx, ch) {
                        Ok(f) => f,
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    };
                    let matched_indices = self.match_filters_parallel(&filters, fd);
                    if matched_indices.is_empty() {
                        continue;
                    }
                    let matched_hashes: Vec<Hash> =
                        matched_indices.iter().map(|&i| ch[i]).collect();
                    let blocks = match self.fetch_blocks_with_cache(&wctx, &matched_hashes, false) {
                        Ok(b) => b,
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    };
                    if tx.send(Ok((matched_hashes, blocks))).is_err() {
                        break;
                    }
                }
            });

            let mut out_res = Ok(());
            while let Ok(item) = rx.recv() {
                match item {
                    Ok((hashes, blocks)) => {
                        for (h, block) in hashes.iter().zip(blocks.iter()) {
                            if let Some(err) = ctx.err() {
                                drop(work_cancel.take());
                                out_res = Err(err);
                                break;
                            }
                            let matched = {
                                let mut st = self
                                    .filter_state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                rescan_block(
                                    &mut st.rescan_filter,
                                    self.wallet.chain_params(),
                                    block,
                                )
                            };
                            if !matched.is_empty()
                                && let Err(err) = save(h, &matched)
                            {
                                drop(work_cancel.take());
                                out_res = Err(err);
                                break;
                            }
                        }
                        if out_res.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        drop(work_cancel.take());
                        out_res = Err(err);
                        break;
                    }
                }
            }
            drop(rx);
            let _ = producer.join();
            out_res
        })
    }

    fn max_blocks_per_rescan(&self) -> usize {
        20_000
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
        let (wrapped, cancel) = ctx.with_cancel();
        let cancel_cell = std::sync::Arc::new(std::sync::Mutex::new(Some(cancel)));
        let c_done = std::sync::Arc::clone(&cancel_cell);
        self.done_ctx.after_func(move || {
            let taken = c_done.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(taken);
        });
        let (outer_ctx, outer_cancel) = wrapped.with_cancel();
        let c_outer = std::sync::Arc::clone(&cancel_cell);
        outer_ctx.after_func(move || {
            let taken = c_outer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            drop(taken);
        });
        (outer_ctx, outer_cancel)
    }
}
