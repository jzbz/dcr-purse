// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Main-chain block and committed-filter readers/writers, block locators,
//! pre-DCP0005 filter validation, missing-filter fetching, and wallet birthday
//! state (`wallet/wallet.go`, `wallet/rescan.go:500-581`).

use std::sync::mpsc::Sender;

use dcroxide_chainhash::Hash;
use dcroxide_crypto::blake256::Blake256;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{BlockHeader, CurrencyNet};
use purse_chain::{
    BlockNode, DCP0005_ACTIVE_HEIGHT_MAINNET, DCP0005_ACTIVE_HEIGHT_TESTNET3,
    cfilter_v2_header_commitment, pre_dcp0005_cfilter_hash,
};
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_store::{BirthState, Hash32};
use purse_udb::txstore::{
    TxRead, birth_state as udb_birth_state, extract_block_header_height, extract_block_header_time,
    set_birth_state as udb_set_birth_state,
};

use crate::ctx::Ctx;
use crate::maturity::confirms;
use crate::network::NetworkBackend;
use crate::wallet::Wallet;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `wallet.BlockIdentifier` (`wallet/wallet.go:2725-2738`): identifies a
/// block either by main-chain height or by block hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockIdentifier {
    /// Identify a main-chain block by height (`NewBlockIdentifierFromHeight`).
    Height(i32),
    /// Identify a block by hash (`NewBlockIdentifierFromHash`).
    Hash(Hash),
}

impl BlockIdentifier {
    /// Constructs a [`BlockIdentifier`] from a main-chain height.
    pub const fn from_height(height: i32) -> Self {
        Self::Height(height)
    }

    /// Constructs a [`BlockIdentifier`] from a block hash.
    pub const fn from_hash(hash: Hash) -> Self {
        Self::Hash(hash)
    }
}

/// Go's `wallet.BlockInfo` (`wallet/wallet.go:2742-2749`): metadata for a
/// recorded block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockInfo {
    /// Block hash.
    pub hash: Hash,
    /// Block height extracted from the serialized header.
    pub height: i32,
    /// Confirmations relative to the main-chain tip (`0` if not in main chain).
    pub confirmations: i32,
    /// Raw serialized 180-byte block header.
    pub header: [u8; 180],
    /// Block header timestamp (Unix seconds).
    pub timestamp: i64,
    /// Whether the block was stake-invalidated by its main-chain child.
    pub stake_invalidated: bool,
}

/// Go's `wallet.MissingCFilterProgress` (`wallet/wallet.go:1435-1439`):
/// progress update emitted by [`Wallet::fetch_missing_cfilters_with_progress`].
#[derive(Debug)]
pub struct MissingCFilterProgress {
    /// Non-`None` when fetching failed.
    pub err: Option<AnyError>,
    /// Start height of the fetched batch (inclusive).
    pub block_height_start: i32,
    /// End height of the fetched batch (inclusive).
    pub block_height_end: i32,
}

fn decode_filter(raw: &[u8]) -> Result<FilterV2, AnyError> {
    FilterV2::from_bytes(blockcf2::B, blockcf2::M, raw)
        .map_err(|err| AnyError::new(err.to_string()))
}

fn decode_header(raw: &[u8; 180]) -> Result<BlockHeader, AnyError> {
    BlockHeader::from_bytes(raw)
        .map(|(h, _)| h)
        .map_err(|err| AnyError::new(err.to_string()))
}

impl Wallet {
    /// Go's `MainChainTip` (`wallet/wallet.go:792-802`): returns the hash and
    /// height of the main-chain tip block.
    ///
    /// Matches Go's signature (returns `(Hash::ZERO, 0)` only if the store
    /// read itself fails).
    pub fn main_chain_tip(&self) -> (Hash, i32) {
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (h, height) = self.tx_store().main_chain_tip(&mut r)?;
                Ok((Hash(h.0), height))
            })
            .unwrap_or((Hash::ZERO, 0))
    }

    /// Go's `BlockInMainChain` (`wallet/wallet.go:807-817`): returns
    /// `(have_block, invalidated)`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.BlockInMainChain`.
    pub fn block_in_main_chain(&self, hash: &Hash) -> Result<(bool, bool), AnyError> {
        const OP: Op = Op::new("wallet.BlockInMainChain");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.tx_store().block_in_main_chain(&mut r, &Hash32(hash.0))
            })
            .map_err(wrap(OP))
    }

    /// Batched variant of [`Wallet::block_in_main_chain`]: checks every hash in
    /// `hashes` inside a single read transaction, returning a parallel `Vec<bool>`
    /// of `have_block` flags. Used by `purse-rpcsync` to avoid opening one read
    /// transaction per header during 2,000-header catch-up batches.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.BlockInMainChain`.
    pub fn blocks_in_main_chain(&self, hashes: &[Hash]) -> Result<Vec<bool>, AnyError> {
        const OP: Op = Op::new("wallet.BlockInMainChain");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mut out = Vec::with_capacity(hashes.len());
                for h in hashes {
                    let (have, _) = self.tx_store().block_in_main_chain(&mut r, &Hash32(h.0))?;
                    out.push(have);
                }
                Ok(out)
            })
            .map_err(wrap(OP))
    }

    /// Go's `BlockHeader` (`wallet/wallet.go:821-829`): returns the decoded
    /// block header for `block_hash`.
    ///
    /// # Errors
    ///
    /// Propagates [`purse_udb::txstore::TxStore::get_block_header`] unwrapped,
    /// matching Go.
    pub fn block_header(&self, block_hash: &Hash) -> Result<BlockHeader, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let raw = self
                .tx_store()
                .get_block_header(&mut r, &Hash32(block_hash.0))?;
            decode_header(&raw.0)
        })
    }

    /// Go's `BlockInfo` (`wallet/wallet.go:2752-2791`): returns metadata for
    /// the block identified by `block_id`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.BlockInfo`.
    pub fn block_info(&self, block_id: BlockIdentifier) -> Result<BlockInfo, AnyError> {
        const OP: Op = Op::new("wallet.BlockInfo");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let hash32 = match block_id {
                    BlockIdentifier::Hash(h) => Hash32(h.0),
                    BlockIdentifier::Height(height) => self
                        .tx_store()
                        .get_main_chain_block_hash_for_height(&mut r, height)?,
                };
                let raw = self.tx_store().get_block_header(&mut r, &hash32)?;
                let height = extract_block_header_height(&raw);
                let (in_main_chain, invalidated) =
                    self.tx_store().block_in_main_chain(&mut r, &hash32)?;
                let confirmations = if in_main_chain {
                    confirms(height, tip_height)
                } else {
                    0
                };
                Ok(BlockInfo {
                    hash: Hash(hash32.0),
                    height,
                    confirmations,
                    header: raw.0,
                    timestamp: extract_block_header_time(&raw),
                    stake_invalidated: invalidated,
                })
            })
            .map_err(wrap(OP))
    }

    /// Go's `blockRange` (`wallet/wallet.go:3040-3081`): resolves optional
    /// start/end block identifiers to `(start_height, end_height)` (`0, -1` by
    /// default).
    pub(crate) fn block_range(
        &self,
        r: &mut (impl TxRead + ?Sized),
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
    ) -> Result<(i32, i32), AnyError> {
        let start = match start_block {
            None => 0,
            Some(BlockIdentifier::Height(h)) => h,
            Some(BlockIdentifier::Hash(h)) => {
                let raw = self.tx_store().get_block_header(r, &Hash32(h.0))?;
                let hdr = decode_header(&raw.0)?;
                hdr.height as i32
            }
        };
        let end = match end_block {
            None => -1,
            Some(BlockIdentifier::Height(h)) => h,
            Some(BlockIdentifier::Hash(h)) => {
                let raw = self.tx_store().get_block_header(r, &Hash32(h.0))?;
                let hdr = decode_header(&raw.0)?;
                hdr.height as i32
            }
        };
        Ok((start, end))
    }

    /// Go's `CFilterV2` (`wallet/wallet.go:833-842`): returns the 16-byte key
    /// and decoded version-2 committed filter for `block_hash`.
    ///
    /// # Errors
    ///
    /// Propagates [`purse_udb::txstore::TxStore::cfilter_v2`] unwrapped,
    /// matching Go.
    pub fn cfilter_v2(&self, block_hash: &Hash) -> Result<([u8; 16], FilterV2), AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (key, raw) = self.tx_store().cfilter_v2(&mut r, &Hash32(block_hash.0))?;
            let filter = decode_filter(&raw)?;
            Ok((key, filter))
        })
    }

    /// Go's `RangeCFiltersV2` (`wallet/wallet.go:855-881`): invokes `f` for
    /// each main-chain block's v2 cfilter in `[start_block, end_block]`.
    /// Returning `Ok(true)` from `f` stops iteration early.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.RangeCFiltersV2`.
    pub fn range_cfilters_v2(
        &self,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        mut f: impl FnMut(Hash, [u8; 16], FilterV2) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.RangeCFiltersV2");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (start, end) = self.block_range(&mut r, start_block, end_block)?;
                self.tx_store()
                    .range_cfilters_v2(&mut r, start, end, |bh, key, raw| {
                        let filter = decode_filter(&raw)?;
                        f(Hash(bh.0), key, filter)
                    })?;
                Ok(())
            })
            .map_err(wrap(OP))
    }

    /// ADR-0019 FB3 range cfilter reader: invokes `f` for each main-chain
    /// block's v2 cfilter in `[start_block, end_block]` in bounded chunks
    /// (up to 1,000 blocks per chunk).
    ///
    /// Stored filters are served directly from `tx_store`. When a filter is
    /// missing because the block lies below a post-genesis birthday:
    /// - The genesis block's filter is built locally without needing a backend.
    /// - Other missing filters are fetched on demand in batches from `n`,
    ///   verified with [`cfilter_v2_header_commitment`] against stored headers,
    ///   and never persisted.
    /// - When `n` is `None`, missing non-genesis filters fail with the store's
    ///   `Kind::NotExist` error (`no cfilter saved for block <hash>`).
    ///
    /// Returning `Ok(true)` from `f` stops iteration early.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.RangeCFiltersV2`.
    pub fn range_cfilters_v2_or_fetch(
        &self,
        ctx: &Ctx,
        n: Option<&dyn NetworkBackend>,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        mut f: impl FnMut(Hash, [u8; 16], FilterV2) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.RangeCFiltersV2");
        const CHUNK_LEN: u32 = 1000;
        const CHUNK_SPAN: u32 = CHUNK_LEN.saturating_sub(1);

        enum ChunkEntry {
            Stored(Hash, [u8; 16], Vec<u8>),
            Genesis(Hash),
            Missing(Hash, BlockHeader),
            MissingOffline(AnyError),
        }

        let (start, end, tip_height) = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (start, end) = self.block_range(&mut r, start_block, end_block)?;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                Ok((start, end, tip_height))
            })
            .map_err(wrap(OP))?;

        let max_h = i32::MAX.unsigned_abs();
        let begin_u = if start < 0 {
            max_h
        } else {
            start.unsigned_abs()
        };
        let end_u = if end < 0 { max_h } else { end.unsigned_abs() };
        let (lo, raw_hi, rev) = if begin_u < end_u {
            (begin_u, end_u, false)
        } else {
            (end_u, begin_u, true)
        };
        let tip = u32::try_from(tip_height).unwrap_or(0);
        let hi = raw_hi.min(tip);
        if lo > hi {
            return Ok(());
        }

        let genesis_hash = self.chain_params().genesis_hash;
        let net = self.chain_params().net;

        let mut cur = if rev { hi } else { lo };
        loop {
            let (win_begin, win_end, done_after) = if !rev {
                let chunk_hi = cur.saturating_add(CHUNK_SPAN).min(hi);
                (
                    i32::try_from(cur).unwrap_or(i32::MAX),
                    i32::try_from(chunk_hi).unwrap_or(i32::MAX),
                    chunk_hi == hi,
                )
            } else {
                let chunk_lo = cur.saturating_sub(CHUNK_SPAN).max(lo);
                (
                    i32::try_from(cur).unwrap_or(i32::MAX),
                    i32::try_from(chunk_lo).unwrap_or(i32::MAX),
                    chunk_lo == lo,
                )
            };

            let mut entries: Vec<ChunkEntry> = self
                .store()
                .view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    let mut hashes = Vec::new();
                    self.tx_store()
                        .range_blocks(&mut r, win_begin, win_end, |b| {
                            hashes.push(b.hash);
                            Ok(false)
                        })?;
                    let mut out = Vec::with_capacity(hashes.len());
                    for bh in hashes {
                        let hash = Hash(bh.0);
                        match self.tx_store().cfilter_v2(&mut r, &bh) {
                            Ok((key, raw)) => out.push(ChunkEntry::Stored(hash, key, raw)),
                            Err(err) if err.is_kind(Kind::NotExist) => {
                                if hash == genesis_hash {
                                    out.push(ChunkEntry::Genesis(hash));
                                } else if n.is_some() {
                                    let raw_hdr = self.tx_store().get_block_header(&mut r, &bh)?;
                                    let hdr = decode_header(&raw_hdr.0)?;
                                    out.push(ChunkEntry::Missing(hash, hdr));
                                } else {
                                    out.push(ChunkEntry::MissingOffline(err));
                                }
                            }
                            Err(err) => out.push(ChunkEntry::MissingOffline(err)),
                        }
                    }
                    Ok(out)
                })
                .map_err(wrap(OP))?;

            let mut fetched: Vec<Option<([u8; 16], FilterV2)>> = Vec::new();
            for idx in 0..entries.len() {
                match &entries[idx] {
                    ChunkEntry::Stored(hash, key, raw) => {
                        let filter = decode_filter(raw).map_err(wrap(OP))?;
                        if f(*hash, *key, filter).map_err(wrap(OP))? {
                            return Ok(());
                        }
                    }
                    ChunkEntry::Genesis(hash) => {
                        let (key, filter) = self.genesis_cfilter_v2().map_err(wrap(OP))?;
                        if f(*hash, key, filter).map_err(wrap(OP))? {
                            return Ok(());
                        }
                    }
                    ChunkEntry::MissingOffline(_) => {
                        let ChunkEntry::MissingOffline(err) =
                            std::mem::replace(&mut entries[idx], ChunkEntry::Genesis(genesis_hash))
                        else {
                            unreachable!()
                        };
                        return Err(e!(OP, err).into());
                    }
                    ChunkEntry::Missing(hash, _) => {
                        let hash = *hash;
                        if fetched.is_empty() {
                            if let Some(err) = ctx.err() {
                                return Err(e!(OP, err).into());
                            }
                            let Some(backend) = n else {
                                return Err(e!(
                                    OP,
                                    Kind::Bug,
                                    "missing backend for on-demand cfilter fetch"
                                )
                                .into());
                            };
                            let missing_indices: Vec<usize> = (idx..entries.len())
                                .filter(|&j| matches!(entries[j], ChunkEntry::Missing(_, _)))
                                .collect();
                            let req_hashes: Vec<Hash> = missing_indices
                                .iter()
                                .map(|&j| match &entries[j] {
                                    ChunkEntry::Missing(h, _) => *h,
                                    _ => unreachable!(),
                                })
                                .collect();
                            let fps = backend.cfilters_v2(ctx, &req_hashes).map_err(wrap(OP))?;
                            if fps.len() != req_hashes.len() {
                                return Err(e!(
                                    OP,
                                    Kind::Protocol,
                                    errorf!(
                                        "cfilters_v2 returned {} filters for {} requested blocks",
                                        fps.len(),
                                        req_hashes.len()
                                    )
                                )
                                .into());
                            }
                            fetched.resize_with(entries.len(), || None);
                            for (&j, fp) in missing_indices.iter().zip(fps) {
                                let ChunkEntry::Missing(_, hdr) = &entries[j] else {
                                    unreachable!()
                                };
                                cfilter_v2_header_commitment(
                                    net,
                                    hdr,
                                    &fp.filter,
                                    fp.proof_index,
                                    &fp.proof,
                                )
                                .map_err(wrap(OP))?;
                                let key = blockcf2::key(&hdr.merkle_root);
                                fetched[j] = Some((key, fp.filter));
                            }
                        }
                        let (key, filter) = fetched[idx].take().ok_or_else(|| {
                            AnyError::from(e!(
                                OP,
                                Kind::Bug,
                                errorf!("missing filter after on-demand fetch for block {hash}")
                            ))
                        })?;
                        if f(hash, key, filter).map_err(wrap(OP))? {
                            return Ok(());
                        }
                    }
                }
            }

            if done_after {
                break;
            }
            cur = if !rev {
                cur.saturating_add(CHUNK_LEN)
            } else {
                cur.saturating_sub(CHUNK_LEN)
            };
        }

        Ok(())
    }

    /// Go's `ImportCFiltersV2` (`wallet/wallet.go:5278-5287`): imports raw v2
    /// committed filters starting at `start_block_height`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportCFiltersV2`.
    pub fn import_cfilters_v2(
        &self,
        start_block_height: i32,
        filter_data: &[Vec<u8>],
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ImportCFiltersV2");
        self.store()
            .update(|tx| -> Result<_, AnyError> {
                self.tx_store()
                    .import_cfilters_v2(tx, start_block_height, filter_data)
            })
            .map_err(wrap(OP))
    }

    /// Go's `ValidatePreDCP0005CFilters` (`wallet/wallet.go:5230-5268`):
    /// hashes all v2 cfilters prior to DCP0005 activation on mainnet or
    /// testnet3 (fetching missing below-birthday filters on demand when a
    /// [`NetworkBackend`] is connected per ADR-0019 FB3) and verifies the
    /// digest against [`purse_chain::pre_dcp0005_cfilter_hash`].
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ValidatePreDCP0005CFilters`.
    pub fn validate_pre_dcp0005_cfilters(&self) -> Result<(), AnyError> {
        self.validate_pre_dcp0005_cfilters_ctx(&Ctx::background())
    }

    /// Context-aware variant of
    /// [`validate_pre_dcp0005_cfilters`](Self::validate_pre_dcp0005_cfilters)
    /// that forwards `ctx` to on-demand below-birthday cfilter fetches
    /// (ADR-0019 FB3).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ValidatePreDCP0005CFilters`.
    pub fn validate_pre_dcp0005_cfilters_ctx(&self, ctx: &Ctx) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ValidatePreDCP0005CFilters");
        let net = self.chain_params().net;
        let end = match net {
            CurrencyNet::MAIN_NET => BlockIdentifier::from_height(
                DCP0005_ACTIVE_HEIGHT_MAINNET
                    .checked_sub(1)
                    .unwrap_or_default(),
            ),
            CurrencyNet::TEST_NET3 => BlockIdentifier::from_height(
                DCP0005_ACTIVE_HEIGHT_TESTNET3
                    .checked_sub(1)
                    .unwrap_or_default(),
            ),
            _ => {
                return Err(
                    e!(OP, "The current network does not have pre-DCP0005 cfilters").into(),
                );
            }
        };

        let backend = self.network_backend().ok();
        let mut hasher = Blake256::new();
        self.range_cfilters_v2_or_fetch(
            ctx,
            backend.as_deref(),
            None,
            Some(end),
            |_, _, filter| {
                hasher.update(filter.bytes());
                Ok(false)
            },
        )
        .map_err(wrap(OP))?;

        let digest = Hash(hasher.finalize());
        pre_dcp0005_cfilter_hash(net, &digest).map_err(wrap(OP))
    }

    fn fetch_missing_cfilters_inner(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        progress: Option<&Sender<MissingCFilterProgress>>,
    ) -> Result<(), AnyError> {
        let (mut missing, mut height) = self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let missing = self.tx_store().is_missing_main_chain_cfilters(&mut r)?;
            let height = if missing {
                self.tx_store().missing_cfilters_height(&mut r)?
            } else {
                0
            };
            Ok((missing, height))
        })?;
        if !missing {
            return Ok(());
        }

        const SPAN: i32 = 2000;
        const SPAN_USIZE: usize = 2000;

        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }

            let mut cont = false;
            let hashes32 = self.store().view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                missing = self.tx_store().is_missing_main_chain_cfilters(&mut r)?;
                if !missing {
                    return Ok(Vec::new());
                }
                let hash = self
                    .tx_store()
                    .get_main_chain_block_hash_for_height(&mut r, height)?;
                if self.tx_store().cfilter_v2(&mut r, &hash).is_ok() {
                    height = height.wrapping_add(SPAN);
                    cont = true;
                    return Ok(Vec::new());
                }
                let hashes = self
                    .tx_store()
                    .get_main_chain_block_hashes(&mut r, &hash, true, SPAN_USIZE)?;
                if hashes.is_empty() {
                    return Err(e!(
                        Op::new("udb.GetMainChainBlockHashes"),
                        Kind::Bug,
                        "expected over 0 results"
                    )
                    .into());
                }
                Ok(hashes)
            })?;
            if !missing {
                return Ok(());
            }
            if cont {
                continue;
            }

            let req_hashes: Vec<Hash> = hashes32.iter().map(|h| Hash(h.0)).collect();
            let filter_data = n.cfilters_v2(ctx, &req_hashes)?;
            if filter_data.len() != req_hashes.len() {
                return Err(e!(
                    Kind::Protocol,
                    format!(
                        "received {} cfilters for {} requested blocks",
                        filter_data.len(),
                        req_hashes.len()
                    )
                )
                .into());
            }

            // Validate each received filter against its stored header commitment.
            let raw_filters: Vec<Vec<u8>> = self.store().view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mut out = Vec::with_capacity(filter_data.len());
                for (i, cf) in filter_data.iter().enumerate() {
                    let raw_hdr = self.tx_store().get_block_header(&mut r, &hashes32[i])?;
                    let hdr = decode_header(&raw_hdr.0)?;
                    cfilter_v2_header_commitment(
                        self.chain_params().net,
                        &hdr,
                        &cf.filter,
                        cf.proof_index,
                        &cf.proof,
                    )?;
                    out.push(cf.filter.bytes().to_vec());
                }
                Ok(out)
            })?;

            let mut already_present = false;
            self.store().update(|tx| -> Result<_, AnyError> {
                if let Some(last) = hashes32.last()
                    && self.tx_store().cfilter_v2(tx, last).is_ok()
                {
                    already_present = true;
                    return Ok(());
                }
                self.tx_store()
                    .insert_missing_cfilters(tx, &hashes32, &raw_filters)
            })?;
            if already_present {
                continue;
            }

            if let Some(tx_chan) = progress {
                let _ = tx_chan.send(MissingCFilterProgress {
                    err: None,
                    block_height_start: height,
                    block_height_end: height.wrapping_add(SPAN).wrapping_sub(1),
                });
            }
        }
    }

    /// Go's `FetchMissingCFilters` (`wallet/wallet.go:1422-1431`): fetches and
    /// validates any missing main-chain v2 cfilters from `n` in batches of
    /// 2,000 blocks.
    ///
    /// Uses the bare op string `"wallet.FetchMissingCFilters"` per OQ12 item 1
    /// (QK-0142) rather than Go's pointer-formatted `%v` backend string.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.FetchMissingCFilters`.
    pub fn fetch_missing_cfilters(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.FetchMissingCFilters");
        self.fetch_missing_cfilters_inner(ctx, n, None)
            .map_err(wrap(OP))
    }

    /// Go's `FetchMissingCFiltersWithProgress` (`wallet/wallet.go:1447-1457`):
    /// same as [`Self::fetch_missing_cfilters`], sending batch progress (and
    /// any terminal error) to `progress` before dropping the sender.
    pub fn fetch_missing_cfilters_with_progress(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        progress: Sender<MissingCFilterProgress>,
    ) {
        const OP: Op = Op::new("wallet.FetchMissingCFilters");
        if let Err(err) = self.fetch_missing_cfilters_inner(ctx, n, Some(&progress)) {
            let _ = progress.send(MissingCFilterProgress {
                err: Some(e!(OP, err).into()),
                block_height_start: 0,
                block_height_end: 0,
            });
        }
    }

    /// Go's `BlockLocators` (`wallet/wallet.go:1482-1535`): builds block
    /// locators starting from `sidechain`'s tip (or the main-chain tip when
    /// `sidechain` is empty) with exponential stepping after the first 10
    /// entries, returning `(locators, first_height)`.
    ///
    /// Reproduces Go's exact locator sequence (including the duplicate tip
    /// entry at index 0 and index 1 from `locators[0] = &hash` before the
    /// loop).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.BlockLocators`.
    pub fn block_locators(&self, sidechain: &[BlockNode]) -> Result<(Vec<Hash>, i32), AnyError> {
        const OP: Op = Op::new("wallet.BlockLocators");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.block_locators_read(&mut r, sidechain)
            })
            .map_err(wrap(OP))
    }

    pub(crate) fn block_locators_read(
        &self,
        r: &mut (impl TxRead + ?Sized),
        sidechain: &[BlockNode],
    ) -> Result<(Vec<Hash>, i32), AnyError> {
        let (first_hash, mut height) = match sidechain.last() {
            None => {
                let (h, ht) = self.tx_store().main_chain_tip(r)?;
                (Hash(h.0), ht)
            }
            Some(n) => (
                n.hash,
                i32::try_from(n.header.height)
                    .map_err(|_| e!(Kind::Invalid, "sidechain block height exceeds i32::MAX"))?,
            ),
        };

        let first_height = height;
        let mut locators = Vec::with_capacity(16);
        locators.push(first_hash);

        let side_base = match sidechain.first() {
            Some(n) => Some(
                i32::try_from(n.header.height)
                    .map_err(|_| e!(Kind::Invalid, "sidechain block height exceeds i32::MAX"))?,
            ),
            None => None,
        };
        let mut step: i32 = 1;
        while height >= 0 {
            if let Some(base) = side_base
                && height >= base
            {
                let idx = usize::try_from(height.wrapping_sub(base)).unwrap_or(usize::MAX);
                let Some(node) = sidechain.get(idx) else {
                    return Err(e!(
                        Kind::Invalid,
                        format!(
                            "sidechain index {idx} out of range (len {})",
                            sidechain.len()
                        )
                    )
                    .into());
                };
                locators.push(node.hash);
            } else {
                let h = self
                    .tx_store()
                    .get_main_chain_block_hash_for_height(r, height)?;
                locators.push(Hash(h.0));
            }

            height = height.wrapping_sub(step);
            if locators.len() > 10 {
                step = step.wrapping_mul(2);
            }
        }

        Ok((locators, first_height))
    }

    /// Go's `SetBirthState` (`wallet/rescan.go:503-512`): writes the wallet
    /// birthday state to the store.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.SetBirthState`.
    pub fn set_birth_state(&self, bs: &BirthState) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.SetBirthState");
        self.store()
            .update(|tx| -> Result<_, AnyError> { udb_set_birth_state(tx, bs) })
            .map_err(wrap(OP))
    }

    /// Go's `BirthState` (`wallet/rescan.go:516-526`): reads the wallet
    /// birthday state (`None` if none has been set).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.BirthState`.
    pub fn birth_state(&self) -> Result<Option<BirthState>, AnyError> {
        const OP: Op = Op::new("wallet.BirthState");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                udb_birth_state(&mut r)
            })
            .map_err(wrap(OP))
    }

    /// Go's `SetBirthStateAndScan` (`wallet/rescan.go:532-581`, OQ12 item 3):
    /// resolves `bs` from its requested `set_from_height` or `set_from_time`
    /// against the wallet's stored main-chain headers, clears both flags, and
    /// persists the resolved [`BirthState`].
    ///
    /// # Errors
    ///
    /// Returns `Kind::Invalid` (`wallet.SetBirthStateAndScan: invalid
    /// operation: nothing to set`) if neither flag is set; propagates header
    /// lookup and persistence errors matching Go.
    pub fn set_birth_state_and_scan(&self, bs: &mut BirthState) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.SetBirthStateAndScan");
        if !(bs.set_from_time || bs.set_from_height) {
            return Err(e!(OP, Kind::Invalid, "nothing to set").into());
        }
        let (tip_hash, _) = self.main_chain_tip();
        if bs.set_from_height {
            let birth_height = i32::try_from(bs.height)
                .map_err(|_| e!(OP, Kind::Invalid, "birth height exceeds i32::MAX"))?;
            let bh = self
                .store()
                .view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    self.tx_store()
                        .get_main_chain_block_hash_for_height(&mut r, birth_height)
                })
                .map_err(wrap(OP))?;
            bs.hash = bh;
            bs.set_from_time = false;
            bs.set_from_height = false;
            return self.set_birth_state(bs).map_err(wrap(OP));
        }

        let mut h = self.block_header(&tip_hash)?;
        loop {
            if h.height == 0 || i64::from(h.timestamp) < bs.time {
                let bh = h.block_hash();
                bs.hash = Hash32(bh.0);
                bs.height = h.height;
                bs.set_from_time = false;
                bs.set_from_height = false;
                return self.set_birth_state(bs).map_err(wrap(OP));
            }
            h = self.block_header(&h.prev_block).map_err(wrap(OP))?;
        }
    }
}
