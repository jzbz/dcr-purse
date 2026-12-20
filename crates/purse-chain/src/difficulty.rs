// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2023 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! PoW (EMA and DCP0011 ASERT) and PoS (DCP0001) difficulty validation ported
//! from dcrwallet's `wallet/difficulty.go` at parity pin `54b85b33`.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::thread;

use dcroxide_chaincfg::{Params, VOTE_ID_BLAKE3_POW};
use dcroxide_chainhash::Hash;
use dcroxide_standalone::{
    BigInt, Sign, big_to_compact, calc_asert_diff, check_proof_of_work, check_proof_of_work_hash,
    compact_to_big,
};
use dcroxide_wire::{BlockHeader, CurrencyNet};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};

use crate::deployments::DCP0001;
use crate::sidechains::BlockNode;

/// Height on testnet3 at which the minimum-difficulty reduction rule is
/// disabled and the maximum-difficulty cap activates
/// (dcrwallet `testNet3MaxDiffActivationHeight`).
pub const TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT: i64 = 962_928;

/// Testnet3 maximum difficulty shift (`2^6 = 64`; `wallet/wallet.go:5369`).
const MAX_TEST_DIFF_SHIFT: usize = 6;

/// Zero hash sentinel for the genesis block's `prev_block`.
const ZERO_HASH: Hash = Hash::ZERO;

/// Read-only main-chain header store needed by [`DifficultyValidator`].
pub trait HeaderSource {
    /// Whether `hash` is currently recorded in the main chain.
    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError>;

    /// Hash of the main-chain block at `height`.
    fn main_chain_block_hash_for_height(&self, height: i32) -> Result<Hash, AnyError>;

    /// Full block header for `hash` (main-chain or detached).
    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError>;

    /// Full block header of the main-chain block at `height` (single height-keyed
    /// lookup when supported by the backing store).
    fn main_chain_block_header_for_height(&self, height: i32) -> Result<BlockHeader, AnyError> {
        let hash = self.main_chain_block_hash_for_height(height)?;
        self.block_header(&hash)
    }

    /// Unix timestamp in seconds of the main-chain block header at `height`.
    fn main_chain_block_header_time_for_height(&self, height: i32) -> Result<i64, AnyError> {
        self.main_chain_block_header_for_height(height)
            .map(|h| i64::from(h.timestamp))
    }

    /// Unix timestamp in seconds of the block header for `hash`.
    fn block_header_time(&self, hash: &Hash) -> Result<i64, AnyError> {
        self.block_header(hash).map(|h| i64::from(h.timestamp))
    }
}

/// Outcome of [`DifficultyValidator::validate_header_chain_difficulties`] when
/// validation fails.
#[derive(Debug)]
pub struct ValidationFailure {
    /// Index into `chain` of the first invalid block (`Some(idx)` corresponds
    /// to Go returning `chain[idx:], err`; `None` corresponds to Go returning
    /// `nil, err`, e.g., a database error or bug).
    pub invalid_from: Option<usize>,
    /// The underlying error.
    pub err: AnyError,
}

/// Stateful header-chain difficulty validator (holds network parameters,
/// testnet3 difficulty cap, forced-ASERT flag, and the cached candidate ASERT
/// anchor header from `wallet/difficulty.go`).
#[derive(Debug)]
pub struct DifficultyValidator {
    params: Params,
    pow_limit: BigInt,
    pow_limit_u256: [u64; 4],
    min_testnet_target: Option<BigInt>,
    min_testnet_diff_bits: u32,
    blake3_pow_forced_active: bool,
    cached_blake3_anchor: Mutex<Option<(BlockHeader, Hash)>>,
}

impl DifficultyValidator {
    /// Create a validator for `params`.
    ///
    /// Returns `Kind::Invalid` if `params.deployments` contains duplicate vote
    /// IDs (spec 08 Q23 / ADR-0012 Rule 2, where Go's `Open` panics).
    pub fn new(params: Params) -> Result<Self, AnyError> {
        let mut seen_ids = BTreeSet::new();
        let mut blake3_pow_forced_active = false;
        for (_, list) in &params.deployments {
            for dep in list {
                let id = dep.vote.id;
                if !seen_ids.insert(id) {
                    return Err(e!(Kind::Invalid, format!("reused deployment ID \"{id}\"")).into());
                }
                if id == VOTE_ID_BLAKE3_POW && dep.forced_choice_id == "yes" {
                    blake3_pow_forced_active = true;
                }
            }
        }

        let pow_limit_be = params.pow_limit.to_be_bytes();
        let pow_limit = BigInt::from_bytes_be(Sign::Plus, &pow_limit_be);
        let pow_limit_u256 = u256_be_bytes_to_le(&pow_limit_be);
        let (min_testnet_target, min_testnet_diff_bits) = if params.net == CurrencyNet::TEST_NET3 {
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt right shift by constant 6 cannot overflow"
            )]
            let min_target = &pow_limit >> MAX_TEST_DIFF_SHIFT;
            let bits = big_to_compact(&min_target);
            (Some(min_target), bits)
        } else {
            (None, 0)
        };

        Ok(Self {
            params,
            pow_limit,
            pow_limit_u256,
            min_testnet_target,
            min_testnet_diff_bits,
            blake3_pow_forced_active,
            cached_blake3_anchor: Mutex::new(None),
        })
    }

    /// Network parameters held by this validator.
    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Whether the DCP0011 BLAKE3 PoW agenda is forced active by `params`.
    pub const fn is_blake3_pow_agenda_forced_active(&self) -> bool {
        self.blake3_pow_forced_active
    }

    /// Clear the cached candidate ASERT anchor header.
    pub fn clear_cached_blake3_anchor(&self) {
        if let Ok(mut guard) = self.cached_blake3_anchor.lock() {
            *guard = None;
        }
    }

    fn is_testnet3(&self) -> bool {
        self.params.net == CurrencyNet::TEST_NET3
    }

    fn load_cached_blake3_anchor(&self) -> Option<(BlockHeader, Hash)> {
        self.cached_blake3_anchor
            .lock()
            .ok()
            .and_then(|guard| *guard)
    }

    fn store_cached_blake3_anchor(&self, header: BlockHeader, hash: Hash) {
        if let Ok(mut guard) = self.cached_blake3_anchor.lock() {
            *guard = Some((header, hash));
        }
    }

    #[inline]
    fn check_pow_ok_fast(&self, pow_hash: &Hash, bits: u32) -> bool {
        let Some(target) = compact_to_u256_le(bits) else {
            return false;
        };
        u256_le_cmp(target, self.pow_limit_u256) != Ordering::Greater
            && u256_le_cmp(hash_to_u256_le(pow_hash), target) != Ordering::Greater
    }

    #[inline]
    fn is_blake3_possibly_active(&self, header: &BlockHeader) -> bool {
        let rcai = i64::from(self.params.rule_change_activation_interval);
        let svh = self.params.stake_validation_height;
        let first_possible_activation_height = svh.wrapping_add(rcai.wrapping_mul(2));
        let min_blake3_block_version: u32 = if self.params.net == CurrencyNet::MAIN_NET {
            10
        } else {
            11
        };
        (header.version as u32) >= min_blake3_block_version
            && i64::from(header.height) >= first_possible_activation_height
    }

    /// Return the difficulty of the previous block that did not have the
    /// testnet minimum-difficulty reduction rule applied (dcrwallet
    /// `Wallet.findPrevTestNetDifficulty`).
    fn find_prev_testnet_difficulty(
        &self,
        src: &dyn HeaderSource,
        header: &BlockHeader,
        chain: &[BlockNode],
    ) -> Result<u32, AnyError> {
        let blocks_per_retarget = self
            .params
            .work_diff_window_size
            .wrapping_mul(self.params.work_diff_windows);
        let mut h = Some(*header);
        while let Some(cur) = h {
            if blocks_per_retarget == 0
                || i64::from(cur.height).checked_rem(blocks_per_retarget) == Some(0)
                || cur.bits != self.params.pow_limit_bits
            {
                break;
            }
            if cur.prev_block == ZERO_HASH {
                h = None;
                break;
            }
            if let Some(first) = chain.first()
                && (cur.height as i32).wrapping_sub(first.header.height as i32) > 0
            {
                let idx = cur.height.wrapping_sub(first.header.height).wrapping_sub(1) as usize;
                h = chain.get(idx).map(|n| n.header);
            } else {
                h = Some(src.block_header(&cur.prev_block)?);
            }
        }
        Ok(h.map_or(self.params.pow_limit_bits, |cur| cur.bits))
    }

    /// Calculate the required difficulty bits for the block after `header`
    /// under the original launch BLAKE256 EMA difficulty algorithm (dcrwallet
    /// `Wallet.calcNextBlake256Diff`).
    pub fn calc_next_blake256_diff(
        &self,
        src: &dyn HeaderSource,
        header: &BlockHeader,
        chain: &[BlockNode],
        new_block_time_secs: i64,
    ) -> Result<u32, AnyError> {
        let old_diff = header.bits;
        let old_diff_big = compact_to_big(header.bits);

        let next_height = i64::from(header.height).wrapping_add(1);
        if next_height.checked_rem(self.params.work_diff_window_size) != Some(0) {
            if self.params.reduce_min_difficulty
                && (!self.is_testnet3() || next_height < TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT)
            {
                let allow_min_time = i64::from(header.timestamp)
                    .wrapping_add(self.params.min_diff_reduction_time_secs);
                if new_block_time_secs > allow_min_time {
                    return Ok(self.params.pow_limit_bits);
                }
                return self.find_prev_testnet_difficulty(src, header, chain);
            }
            return Ok(old_diff);
        }

        let raf_big = BigInt::from(self.params.retarget_adjustment_factor);
        let next_diff_big_min = go_big_div(&compact_to_big(header.bits), &raf_big);
        #[allow(
            clippy::arithmetic_side_effects,
            reason = "BigInt multiplication cannot overflow"
        )]
        let next_diff_big_max = compact_to_big(header.bits) * &raf_big;

        let alpha = self.params.work_diff_alpha;
        let windows_to_traverse = self.params.work_diff_windows;
        let mut window_changes = Vec::with_capacity(windows_to_traverse.max(0) as usize);

        let mut older_time: i64 = 0;
        let mut window_period: i64 = 0;
        let mut weights: u64 = 0;
        let mut old_height = header.height;
        let mut recent_time = i64::from(header.timestamp);

        let target_timespan_big = BigInt::from(self.params.target_timespan_secs);

        let mut i: i64 = 0;
        loop {
            if i != 0 {
                let mut time_difference = recent_time.wrapping_sub(older_time);
                if old_height == 0 {
                    time_difference = self.params.target_timespan_secs;
                }

                #[allow(
                    clippy::arithmetic_side_effects,
                    reason = "BigInt shifts in 64.32 fixed-point EMA cannot overflow"
                )]
                let (weighted, shift) = {
                    let time_dif_big = BigInt::from(time_difference) << 32usize;
                    let window_adjusted = go_big_div(&time_dif_big, &target_timespan_big);

                    let shift = (self
                        .params
                        .work_diff_windows
                        .wrapping_sub(window_period)
                        .wrapping_mul(alpha)) as u32;
                    (window_adjusted << (shift as usize), shift)
                };
                weights = weights.wrapping_add(1u64.wrapping_shl(shift));

                window_changes.push(weighted);
                window_period = window_period.wrapping_add(1);
                recent_time = older_time;
            }

            if i == windows_to_traverse {
                break;
            }

            if i64::from(old_height) > self.params.work_diff_window_size {
                old_height = old_height.wrapping_sub(self.params.work_diff_window_size as u32);
            } else {
                old_height = 0;
            }

            if old_height != 0 {
                if let Some(first) = chain.first()
                    && (old_height as i32).wrapping_sub(first.header.height as i32) >= 0
                {
                    let idx = old_height.wrapping_sub(first.header.height) as usize;
                    older_time = i64::from(
                        chain
                            .get(idx)
                            .ok_or_else(|| {
                                e!(Kind::Bug, "EMA window height past end of sidechain")
                            })?
                            .header
                            .timestamp,
                    );
                } else {
                    older_time = src.main_chain_block_header_time_for_height(old_height as i32)?;
                }
            }

            i = i.wrapping_add(1);
        }

        let mut weighted_sum = BigInt::from(0u8);
        #[allow(
            clippy::arithmetic_side_effects,
            reason = "BigInt addition, multiplication, and right shift cannot overflow"
        )]
        let mut next_diff_big = {
            for change in &window_changes {
                weighted_sum += change;
            }
            let weights_big = BigInt::from(weights as i64);
            let weighted_sum_div = go_big_div(&weighted_sum, &weights_big);
            (weighted_sum_div * &old_diff_big) >> 32usize
        };

        let zero = BigInt::from(0u8);
        if old_diff_big == zero {
            // Matches Go: leave `next_diff_big` as is.
        } else if next_diff_big == zero {
            next_diff_big = self.pow_limit.clone();
        } else if next_diff_big > next_diff_big_max {
            next_diff_big = next_diff_big_max;
        } else if next_diff_big < next_diff_big_min {
            next_diff_big = next_diff_big_min;
        }

        if next_diff_big > self.pow_limit {
            next_diff_big = self.pow_limit.clone();
        }

        if let Some(min_target) = &self.min_testnet_target
            && next_diff_big < *min_target
            && (!self.is_testnet3() || next_height >= TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT)
        {
            next_diff_big = min_target.clone();
        }

        Ok(big_to_compact(&next_diff_big))
    }

    /// Calculate the required ASERT difficulty bits for the block after
    /// `prev_node` relative to `blake3_anchor` (dcrwallet
    /// `Wallet.calcNextBlake3DiffFromAnchor`).
    pub fn calc_next_blake3_diff_from_anchor(
        &self,
        prev_node: &BlockHeader,
        blake3_anchor: &BlockHeader,
    ) -> u32 {
        let time_delta =
            i64::from(prev_node.timestamp).wrapping_sub(i64::from(blake3_anchor.timestamp));
        let height_delta =
            i64::from(prev_node.height).wrapping_sub(i64::from(blake3_anchor.height));
        let mut next_diff = calc_asert_diff(
            self.params.work_diff_v2_blake3_start_bits,
            &self.pow_limit,
            self.params.target_time_per_block_secs,
            time_delta,
            height_delta,
            self.params.work_diff_v2_half_life_secs,
        );
        if self.min_testnet_target.is_some() && next_diff < self.min_testnet_diff_bits {
            next_diff = self.min_testnet_diff_bits;
        }
        next_diff
    }

    /// Return the ancestor header of `h` at `height`, or `Ok(None)` when
    /// `height > h.height` or `height < 0` (dcrwallet
    /// `Wallet.ancestorHeaderAtHeight`).
    pub fn ancestor_header_at_height(
        &self,
        src: &dyn HeaderSource,
        h: &BlockHeader,
        chain: &[BlockNode],
        height: i32,
    ) -> Result<Option<BlockHeader>, AnyError> {
        let cur_height = h.height as i32;
        if height == cur_height {
            return Ok(Some(*h));
        }
        if height > cur_height || height < 0 {
            return Ok(None);
        }

        if let Some(first) = chain.first() {
            let offset = height.wrapping_sub(first.header.height as i32);
            if offset >= 0 {
                return Ok(chain.get(offset as usize).map(|n| n.header));
            }
        }

        src.main_chain_block_header_for_height(height).map(Some)
    }

    /// Return whether `node` is an ancestor of `target` (dcrwallet
    /// `Wallet.isAncestorOf`), returning `Ok(false)` instead of panicking when
    /// `ancestor_header_at_height` returns `None` (QK-0227, ADR-0012 Rule 2).
    pub fn is_ancestor_of(
        &self,
        src: &dyn HeaderSource,
        node: &BlockHeader,
        target: &BlockHeader,
        chain: &[BlockNode],
    ) -> Result<bool, AnyError> {
        let Some(ancestor) =
            self.ancestor_header_at_height(src, target, chain, node.height as i32)?
        else {
            return Ok(false);
        };
        Ok(ancestor.block_hash() == node.block_hash())
    }

    /// Return the ancestor header `distance` blocks before `node` (dcrwallet
    /// `Wallet.relativeAncestor`).
    pub fn relative_ancestor(
        &self,
        src: &dyn HeaderSource,
        node: &BlockHeader,
        distance: i64,
        chain: &[BlockNode],
    ) -> Result<Option<BlockHeader>, AnyError> {
        let target_height = (node.height as i32).wrapping_sub(distance as i32);
        self.ancestor_header_at_height(src, node, chain, target_height)
    }

    /// Return whether a header at `node_height` with `node_hash` is an ancestor
    /// of `target`, using precomputed `BlockNode` hashes and height-keyed hash
    /// lookups to avoid decoding and re-hashing stored headers.
    fn is_ancestor_hash_of(
        &self,
        src: &dyn HeaderSource,
        node_height: i32,
        node_hash: Hash,
        target: &BlockHeader,
        chain: &[BlockNode],
    ) -> Result<bool, AnyError> {
        let cur_height = target.height as i32;
        if node_height == cur_height {
            return Ok(target.block_hash() == node_hash);
        }
        if node_height > cur_height || node_height < 0 {
            return Ok(false);
        }
        if let Some(first) = chain.first() {
            let offset = node_height.wrapping_sub(first.header.height as i32);
            if offset >= 0 {
                return Ok(chain
                    .get(offset as usize)
                    .is_some_and(|n| n.hash == node_hash));
            }
        }
        Ok(src.main_chain_block_hash_for_height(node_height)? == node_hash)
    }

    /// Ensure `header.bits` matches the expected positional PoW difficulty
    /// under EMA or DCP0011 ASERT (dcrwallet `Wallet.checkDifficultyPositional`).
    pub fn check_difficulty_positional(
        &self,
        src: &dyn HeaderSource,
        header: &BlockHeader,
        prev_node: &BlockHeader,
        chain: &[BlockNode],
    ) -> Result<(), AnyError> {
        let mut verified_anchor = None;
        self.check_difficulty_positional_inner(
            src,
            header,
            prev_node,
            chain,
            None,
            &mut verified_anchor,
        )
    }

    fn check_difficulty_positional_inner(
        &self,
        src: &dyn HeaderSource,
        header: &BlockHeader,
        prev_node: &BlockHeader,
        chain: &[BlockNode],
        precomputed_v2: Option<&Hash>,
        verified_anchor: &mut Option<(BlockHeader, Hash)>,
    ) -> Result<(), AnyError> {
        if self.blake3_pow_forced_active {
            let blake3_diff = if prev_node.height == 0 {
                self.params.work_diff_v2_blake3_start_bits
            } else {
                let anchor = self
                    .ancestor_header_at_height(src, prev_node, chain, 1)?
                    .ok_or_else(|| e!(Kind::Bug, "missing height-1 anchor header"))?;
                self.calc_next_blake3_diff_from_anchor(prev_node, &anchor)
            };
            if header.bits != blake3_diff {
                return Err(e!(
                    Kind::Consensus,
                    format!(
                        "ErrUnexpectedDifficulty: block difficulty of {} is not the expected value of {} (difficulty algorithm: ASERT)",
                        header.bits, blake3_diff
                    )
                )
                .into());
            }
            return Ok(());
        }

        let is_solved_blake3 = |h: &BlockHeader| -> bool {
            if let Some(pow_hash) = precomputed_v2 {
                check_pow_hash_fast(pow_hash, h.bits)
            } else {
                let pow_hash = h.pow_hash_v2();
                check_pow_hash_fast(&pow_hash, h.bits)
            }
        };

        let rcai = i64::from(self.params.rule_change_activation_interval);
        let svh = self.params.stake_validation_height;
        let first_possible_activation_height = svh.wrapping_add(rcai.wrapping_mul(2));
        let min_blake3_block_version: u32 = if self.params.net == CurrencyNet::MAIN_NET {
            10
        } else {
            11
        };
        let is_blake3_possibly_active = (header.version as u32) >= min_blake3_block_version
            && i64::from(header.height) >= first_possible_activation_height;

        if !is_blake3_possibly_active || !is_solved_blake3(header) {
            let blake256_diff =
                self.calc_next_blake256_diff(src, prev_node, chain, i64::from(header.timestamp))?;
            if header.bits != blake256_diff {
                return Err(e!(
                    Kind::Consensus,
                    format!(
                        "ErrUnexpectedDifficulty: block difficulty of {} is not the expected value of {} (difficulty algorithm: EMA)",
                        header.bits, blake256_diff
                    )
                )
                .into());
            }
            return Ok(());
        }

        if let Some((cached, _)) = *verified_anchor {
            let blake3_diff = self.calc_next_blake3_diff_from_anchor(prev_node, &cached);
            if header.bits == blake3_diff {
                return Ok(());
            }
        }

        if let Some((cached, cached_hash)) = self.load_cached_blake3_anchor()
            && self.is_ancestor_hash_of(src, cached.height as i32, cached_hash, prev_node, chain)?
        {
            *verified_anchor = Some((cached, cached_hash));
            let blake3_diff = self.calc_next_blake3_diff_from_anchor(prev_node, &cached);
            if header.bits == blake3_diff {
                return Ok(());
            }
        }

        let final_node_height = calc_want_height(svh, rcai, i64::from(header.height));
        let mut candidate =
            self.ancestor_header_at_height(src, prev_node, chain, final_node_height as i32)?;
        while let Some(cand) = candidate {
            if (cand.version as u32) < min_blake3_block_version
                || i64::from(cand.height) < first_possible_activation_height.wrapping_sub(1)
            {
                break;
            }
            let blake3_diff = self.calc_next_blake3_diff_from_anchor(prev_node, &cand);
            if header.bits == blake3_diff {
                let cand_hash = cand.block_hash();
                self.store_cached_blake3_anchor(cand, cand_hash);
                *verified_anchor = Some((cand, cand_hash));
                return Ok(());
            }
            candidate = self.relative_ancestor(src, &cand, rcai, chain)?;
        }

        let blake256_diff =
            self.calc_next_blake256_diff(src, prev_node, chain, i64::from(header.timestamp))?;
        if header.bits != blake256_diff {
            return Err(e!(
                Kind::Consensus,
                format!(
                    "ErrUnexpectedDifficulty: block difficulty of {} is not the expected value of {} (difficulty algorithm: EMA)",
                    header.bits, blake256_diff
                )
            )
            .into());
        }
        Ok(())
    }

    /// Sum `FreshStake` across the `num_to_sum` most recent headers starting
    /// at `start_header` (dcrwallet `Wallet.sumPurchasedTickets`).
    fn sum_purchased_tickets(
        &self,
        src: &dyn HeaderSource,
        start_header: Option<&BlockHeader>,
        chain: &[BlockNode],
        num_to_sum: i64,
    ) -> Result<i64, AnyError> {
        let mut num_purchased: i64 = 0;
        let mut cur = start_header.copied();
        let mut num_traversed: i64 = 0;
        while let Some(h) = cur {
            if num_traversed >= num_to_sum {
                break;
            }
            num_purchased = num_purchased.wrapping_add(i64::from(h.fresh_stake));
            if h.prev_block == ZERO_HASH {
                break;
            }
            if let Some(first) = chain.first()
                && (h.height as i32).wrapping_sub(first.header.height as i32) > 0
            {
                let idx = h.height.wrapping_sub(first.header.height).wrapping_sub(1) as usize;
                cur = chain.get(idx).map(|n| n.header);
            } else {
                cur = Some(src.block_header(&h.prev_block)?);
            }
            num_traversed = num_traversed.wrapping_add(1);
        }
        Ok(num_purchased)
    }

    /// Calculate the required DCP0001 PoS stake difficulty for the block after
    /// `cur_header` (dcrwallet `Wallet.nextRequiredDCP0001PoSDifficulty`).
    pub fn next_required_dcp0001_pos_difficulty(
        &self,
        src: &dyn HeaderSource,
        cur_header: Option<&BlockHeader>,
        chain: &[BlockNode],
    ) -> Result<Amount, AnyError> {
        let next_height = cur_header.map_or(0i64, |h| i64::from(h.height).wrapping_add(1));
        let stake_diff_start_height = i64::from(self.params.coinbase_maturity).wrapping_add(1);
        if next_height < stake_diff_start_height {
            return Ok(Amount(self.params.minimum_stake_diff));
        }

        let Some(cur_header) = cur_header else {
            return Ok(Amount(self.params.minimum_stake_diff));
        };

        let interval_size = self.params.stake_diff_window_size;
        let cur_diff = cur_header.sbits;
        if next_height.checked_rem(interval_size) != Some(0) {
            return Ok(Amount(cur_diff));
        }

        let prev_retarget_height = next_height.wrapping_sub(interval_size).wrapping_sub(1);
        let prev_retarget_header =
            self.ancestor_header_at_height(src, cur_header, chain, prev_retarget_height as i32)?;
        let prev_pool_size = prev_retarget_header.map_or(0i64, |h| i64::from(h.pool_size));
        let ticket_maturity = i64::from(self.params.ticket_maturity);
        let prev_immature =
            self.sum_purchased_tickets(src, prev_retarget_header.as_ref(), chain, ticket_maturity)?;

        let prev_pool_size_all = prev_pool_size.wrapping_add(prev_immature);
        if prev_pool_size_all == 0 {
            return Ok(Amount(cur_diff));
        }

        let immature = self.sum_purchased_tickets(src, Some(cur_header), chain, ticket_maturity)?;
        let cur_pool_size_all = i64::from(cur_header.pool_size).wrapping_add(immature);
        let sdiff = calc_next_stake_diff_v2(
            &self.params,
            next_height,
            cur_diff,
            prev_pool_size_all,
            cur_pool_size_all,
        );
        Ok(Amount(sdiff))
    }

    /// Calculate the required stake difficulty for the child of `h`, checking
    /// that DCP0001 is active at `h.height` (dcrwallet
    /// `Wallet.NextStakeDifficultyAfterHeader`).
    pub fn next_stake_difficulty_after_header(
        &self,
        src: &dyn HeaderSource,
        h: &BlockHeader,
    ) -> Result<Amount, AnyError> {
        const OP: Op = Op::new("wallet.NextStakeDifficultyAfterHeader");
        if !DCP0001.active(h.height as i32, self.params.net) {
            return Err(e!(OP, Kind::Deployment, "DCP0001 is not known to be active").into());
        }
        self.next_required_dcp0001_pos_difficulty(src, Some(h), &[])
            .map_err(|err| e!(OP, err).into())
    }

    /// Validate PoW and PoS difficulties of every block in `chain[start_idx..]`
    /// (dcrwallet `Wallet.validateHeaderChainDifficulties`).
    ///
    /// The parent of `chain[0]` must be recorded in the main chain.
    pub fn validate_header_chain_difficulties(
        &self,
        src: &dyn HeaderSource,
        chain: &[BlockNode],
        start_idx: usize,
    ) -> Result<(), ValidationFailure> {
        const OP: Op = Op::new("wallet.validateHeaderChainDifficulties");

        let Some(first) = chain.first() else {
            return Ok(());
        };
        let in_main = src
            .block_in_main_chain(&first.header.prev_block)
            .map_err(|err| ValidationFailure {
                invalid_from: None,
                err: e!(OP, err).into(),
            })?;
        if !in_main {
            return Err(ValidationFailure {
                invalid_from: None,
                err: e!(OP, Kind::Bug, "parent of chain[0] is not in main chain").into(),
            });
        }

        // Precompute BLAKE3 PoW hashes once for candidate post-DCP0011 headers
        // (and any header failing V1 PoW), parallelizing large batches across
        // scoped workers so `pow_hash_v2()` is never computed twice per block.
        let slice = chain.get(start_idx..).unwrap_or(&[]);
        let v2_indices: Vec<usize> = slice
            .iter()
            .enumerate()
            .filter_map(|(rel_idx, n)| {
                let needs_v2 = (!self.blake3_pow_forced_active
                    && self.is_blake3_possibly_active(&n.header))
                    || !self.check_pow_ok_fast(&n.hash, n.header.bits);
                needs_v2.then_some(rel_idx)
            })
            .collect();
        let mut v2_hashes: Vec<Option<Hash>> = vec![None; slice.len()];
        if v2_indices.len() >= 128 {
            let workers = thread::available_parallelism()
                .map_or(1, |n| n.get())
                .clamp(1, 4)
                .min(v2_indices.len());
            let chunk_size = v2_indices
                .len()
                .saturating_add(workers.saturating_sub(1))
                .checked_div(workers)
                .unwrap_or(1)
                .max(1);
            let mut results: Vec<Vec<(usize, Hash)>> = Vec::with_capacity(workers);
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for chunk in v2_indices.chunks(chunk_size) {
                    handles.push(scope.spawn(move || {
                        let mut out = Vec::with_capacity(chunk.len());
                        for &rel_idx in chunk {
                            out.push((rel_idx, slice[rel_idx].header.pow_hash_v2()));
                        }
                        out
                    }));
                }
                for h in handles {
                    if let Ok(part) = h.join() {
                        results.push(part);
                    }
                }
            });
            for part in results {
                for (rel_idx, h) in part {
                    v2_hashes[rel_idx] = Some(h);
                }
            }
        } else {
            for &rel_idx in &v2_indices {
                v2_hashes[rel_idx] = Some(slice[rel_idx].header.pow_hash_v2());
            }
        }

        let mut parent: Option<(BlockHeader, Hash)> = None;
        let mut verified_anchor: Option<(BlockHeader, Hash)> = None;

        for (rel_idx, n) in slice.iter().enumerate() {
            let idx = start_idx.wrapping_add(rel_idx);
            let h = &n.header;
            let hash = &n.hash;

            let (par, par_hash) = match parent {
                Some((p, ph)) => {
                    if h.prev_block != ph {
                        verified_anchor = None;
                    }
                    (p, ph)
                }
                None => {
                    if idx == 0 {
                        let p =
                            src.block_header(&h.prev_block)
                                .map_err(|err| ValidationFailure {
                                    invalid_from: None,
                                    err,
                                })?;
                        (p, h.prev_block)
                    } else {
                        let prev_node = &chain[idx.wrapping_sub(1)];
                        (prev_node.header, prev_node.hash)
                    }
                }
            };
            let _ = par_hash;

            if Some(h.height) != par.height.checked_add(1) {
                return Err(ValidationFailure {
                    invalid_from: Some(idx),
                    err: e!(
                        OP,
                        Kind::Consensus,
                        format!(
                            "block {hash} height {} does not follow parent height {}",
                            h.height, par.height
                        )
                    )
                    .into(),
                });
            }

            let precomputed_v2 = v2_hashes[rel_idx].as_ref();
            if let Err(err) = self.check_difficulty_positional_inner(
                src,
                h,
                &par,
                chain,
                precomputed_v2,
                &mut verified_anchor,
            ) {
                return Err(ValidationFailure {
                    invalid_from: Some(idx),
                    err: e!(OP, err).into(),
                });
            }

            // Check V1 (BLAKE256) PoW, falling back to V2 (BLAKE3) PoW.
            if !self.check_pow_ok_fast(hash, h.bits)
                && check_proof_of_work(hash, h.bits, &self.pow_limit).is_err()
            {
                let blake3_pow = precomputed_v2.copied().unwrap_or_else(|| h.pow_hash_v2());
                if !self.check_pow_ok_fast(&blake3_pow, h.bits)
                    && let Err(err) = check_proof_of_work(&blake3_pow, h.bits, &self.pow_limit)
                {
                    return Err(ValidationFailure {
                        invalid_from: Some(idx),
                        err: e!(OP, Kind::Consensus, err.to_string()).into(),
                    });
                }
            }

            // Validate ticket price once DCP0001 is active.
            if DCP0001.active(h.height as i32, self.params.net) {
                let sdiff = self
                    .next_required_dcp0001_pos_difficulty(src, Some(&par), chain)
                    .map_err(|err| ValidationFailure {
                        invalid_from: None,
                        err: e!(OP, err).into(),
                    })?;
                let got = Amount(h.sbits);
                if got != sdiff {
                    return Err(ValidationFailure {
                        invalid_from: Some(idx),
                        err: e!(
                            OP,
                            Kind::Consensus,
                            format!("{hash} has invalid PoS difficulty, got {got}, want {sdiff}")
                        )
                        .into(),
                    });
                }
            }

            parent = Some((*h, *hash));
        }

        Ok(())
    }
}

/// Calculate the height of the final block of the previous rule-change
/// activation interval (dcrwallet `calcWantHeight`).
pub const fn calc_want_height(stake_validation_height: i64, interval: i64, height: i64) -> i64 {
    let Some(interval_offset) = stake_validation_height.checked_rem(interval) else {
        return 0;
    };
    let adjusted_height = height.wrapping_sub(interval_offset).wrapping_sub(1);
    let Some(rem) = adjusted_height.wrapping_add(1).checked_rem(interval) else {
        return 0;
    };
    adjusted_height
        .wrapping_sub(rem)
        .wrapping_add(interval_offset)
}

/// Estimate the coin supply at `height` for the DCP0001 stake difficulty
/// ceiling (dcrwallet `estimateSupply`).
pub fn estimate_supply(params: &Params, height: i64) -> i64 {
    if height <= 0 {
        return 0;
    }

    let mut supply = params.block_one_subsidy();
    let reductions = height
        .checked_div(params.subsidy_reduction_interval)
        .unwrap_or(0);
    let mut subsidy = params.base_subsidy;
    for _ in 0..reductions {
        supply = supply.wrapping_add(params.subsidy_reduction_interval.wrapping_mul(subsidy));
        subsidy = subsidy
            .wrapping_mul(params.mul_subsidy)
            .checked_div(params.div_subsidy)
            .unwrap_or(0);
    }
    let rem = height
        .checked_rem(params.subsidy_reduction_interval)
        .unwrap_or(0);
    supply = supply.wrapping_add(rem.wrapping_add(1).wrapping_mul(subsidy));
    supply = supply.wrapping_sub(params.base_subsidy.wrapping_mul(2));
    supply
}

/// Calculate the next DCP0001 stake difficulty in atoms (dcrwallet
/// `calcNextStakeDiffV2`).
pub fn calc_next_stake_diff_v2(
    params: &Params,
    next_height: i64,
    cur_diff: i64,
    prev_pool_size_all: i64,
    cur_pool_size_all: i64,
) -> i64 {
    let votes_per_block = i64::from(params.tickets_per_block);
    let ticket_pool_size = i64::from(params.ticket_pool_size);
    let ticket_maturity = i64::from(params.ticket_maturity);

    let target_pool_size_all =
        votes_per_block.wrapping_mul(ticket_pool_size.wrapping_add(ticket_maturity));
    let cur_pool_big = BigInt::from(cur_pool_size_all);
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "BigInt multiplication cannot overflow"
    )]
    let mut next_diff_big = BigInt::from(cur_diff) * &cur_pool_big * &cur_pool_big;
    next_diff_big = go_big_div(&next_diff_big, &BigInt::from(prev_pool_size_all));
    next_diff_big = go_big_div(&next_diff_big, &BigInt::from(target_pool_size_all));

    let mut next_diff = big_to_i64_go(&next_diff_big);
    let estimated_supply = estimate_supply(params, next_height);
    let maximum_stake_diff = estimated_supply.checked_div(ticket_pool_size).unwrap_or(0);
    if next_diff > maximum_stake_diff {
        next_diff = maximum_stake_diff;
    }
    if next_diff < params.minimum_stake_diff {
        next_diff = params.minimum_stake_diff;
    }
    next_diff
}

/// Go's `(*big.Int).Div(a, b)` — Euclidean division where the remainder is
/// non-negative (`0 <= r < |b|`), matching `math/big` for both positive and
/// negative numerators (needed when EMA `timeDifference` is negative).
#[allow(
    clippy::arithmetic_side_effects,
    reason = "BigInt division by non-zero consensus denominator cannot overflow"
)]
fn go_big_div(a: &BigInt, b: &BigInt) -> BigInt {
    let q = a / b;
    let r = a % b;
    if r.sign() == Sign::Minus {
        if b.sign() == Sign::Plus {
            q - BigInt::from(1u8)
        } else {
            q + BigInt::from(1u8)
        }
    } else {
        q
    }
}

/// Convert a `BigInt` to `i64` matching Go's `(*big.Int).Int64()` low-64-bit
/// behaviour.
fn big_to_i64_go(n: &BigInt) -> i64 {
    let (sign, digits) = n.to_u64_digits();
    let low = digits.first().copied().unwrap_or(0);
    match sign {
        Sign::NoSign => 0,
        Sign::Plus => low as i64,
        Sign::Minus => (low as i64).wrapping_neg(),
    }
}

/// Convert a 32-byte big-endian unsigned integer into 4 little-endian `u64` limbs.
#[inline]
fn u256_be_bytes_to_le(be: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_be_bytes([
            be[24], be[25], be[26], be[27], be[28], be[29], be[30], be[31],
        ]),
        u64::from_be_bytes([
            be[16], be[17], be[18], be[19], be[20], be[21], be[22], be[23],
        ]),
        u64::from_be_bytes([be[8], be[9], be[10], be[11], be[12], be[13], be[14], be[15]]),
        u64::from_be_bytes([be[0], be[1], be[2], be[3], be[4], be[5], be[6], be[7]]),
    ]
}

/// Convert a little-endian 32-byte [`Hash`] into 4 little-endian `u64` limbs.
#[inline]
fn hash_to_u256_le(hash: &Hash) -> [u64; 4] {
    let b = &hash.0;
    [
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]),
        u64::from_le_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]),
    ]
}

/// Compare two unsigned 256-bit integers represented as 4 little-endian `u64` limbs.
#[inline]
fn u256_le_cmp(a: [u64; 4], b: [u64; 4]) -> Ordering {
    a[3].cmp(&b[3])
        .then_with(|| a[2].cmp(&b[2]))
        .then_with(|| a[1].cmp(&b[1]))
        .then_with(|| a[0].cmp(&b[0]))
}

/// Decode a positive, `< 2^255` compact difficulty target into 4 little-endian
/// `u64` limbs without heap allocation. Returns `None` for zero, negative, or
/// `>= 2^255` (`exponent > 32`) compact targets so callers fall back to `BigInt`.
#[inline]
fn compact_to_u256_le(compact: u32) -> Option<[u64; 4]> {
    if compact & 0x0080_0000 != 0 {
        return None;
    }
    let mantissa = compact & 0x007f_ffff;
    if mantissa == 0 {
        return None;
    }
    let exponent = compact >> 24;
    if exponent <= 3 {
        let shift = 8u32.wrapping_mul(3u32.wrapping_sub(exponent));
        let val = mantissa >> shift;
        if val == 0 {
            return None;
        }
        return Some([u64::from(val), 0, 0, 0]);
    }
    if exponent > 32 {
        return None;
    }
    let bit_shift = 8u32.wrapping_mul(exponent.wrapping_sub(3));
    let word = (bit_shift >> 6) as usize;
    let rem = bit_shift & 63;
    let mut out = [0u64; 4];
    let m = u64::from(mantissa);
    out[word] = m << rem;
    if rem > 41 && word < 3 {
        out[word.wrapping_add(1)] = m >> (64u32.wrapping_sub(rem));
    }
    Some(out)
}

/// Allocation-free fast path for `check_proof_of_work_hash(pow_hash, bits).is_ok()`.
#[inline]
fn check_pow_hash_fast(pow_hash: &Hash, bits: u32) -> bool {
    if let Some(target) = compact_to_u256_le(bits) {
        u256_le_cmp(hash_to_u256_le(pow_hash), target) != Ordering::Greater
    } else {
        check_proof_of_work_hash(pow_hash, bits).is_ok()
    }
}

#[cfg(test)]
mod pow_fast_tests {
    use super::*;
    use dcroxide_chaincfg::mainnet_params;

    #[test]
    fn fast_pow_matches_bigint_reference_across_boundaries() {
        let v = DifficultyValidator::new(mainnet_params()).expect("mainnet validator");
        let compact_cases: &[u32] = &[
            0x0000_0000,
            0x0080_0001,
            0x0100_0000,
            0x0100_0001,
            0x0101_0000,
            0x0200_8000,
            0x0312_3456,
            0x0380_0001,
            0x0412_3456,
            0x097f_ffff,
            0x0a7f_ffff,
            0x0b7f_ffff,
            0x1a01_2345,
            0x1b00_ffff,
            0x1d00_ffff,
            0x1e00_ffff,
            0x207f_ffff,
            0x2100_00ff,
            0x2101_0000,
            0x2200_0001,
            0x2080_0001,
        ];
        let hash_cases: &[Hash] = &[
            Hash::ZERO,
            Hash([1u8; 32]),
            Hash([0xffu8; 32]),
            {
                let mut b = [0u8; 32];
                b[0] = 0x56;
                b[1] = 0x34;
                b[2] = 0x12;
                Hash(b)
            },
            {
                let mut b = [0u8; 32];
                b[29] = 0xff;
                b[28] = 0xff;
                Hash(b)
            },
            {
                let mut b = [0u8; 32];
                b[26] = 0x01;
                b[27] = 0x00;
                Hash(b)
            },
        ];

        for &bits in compact_cases {
            for hash in hash_cases {
                assert_eq!(
                    check_pow_hash_fast(hash, bits),
                    check_proof_of_work_hash(hash, bits).is_ok(),
                    "check_pow_hash_fast mismatch for bits={bits:#010x} hash={hash}"
                );
                let ref_ok = check_proof_of_work(hash, bits, &v.pow_limit).is_ok();
                if v.check_pow_ok_fast(hash, bits) {
                    assert!(
                        ref_ok,
                        "check_pow_ok_fast false positive for bits={bits:#010x} hash={hash}"
                    );
                } else if compact_to_u256_le(bits).is_some() {
                    assert!(
                        !ref_ok,
                        "check_pow_ok_fast false negative for bits={bits:#010x} hash={hash}"
                    );
                }
            }
        }
    }
}
