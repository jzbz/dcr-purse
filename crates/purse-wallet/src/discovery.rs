// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Account and address discovery (`wallet/discovery.go`).
//!
//! Implements both discovery variants of [`Wallet::discover_active_addresses`]:
//! - Trusted exists-address-index discovery (`existsAddrIndexFinder`) when the
//!   [`NetworkBackend`] provides a [`UsedAddressesQuerier`].
//! - Committed-filter (SPV) discovery (`find_last_used_account_cfilters` and
//!   `AddrFinder`) when it does not, loading filters via
//!   [`Wallet::load_main_chain_cfilters`] (which enforces OQ10 (b) / QK-0751
//!   main-chain membership and fetches missing below-birthday filters on demand
//!   per ADR-0019 FB2).
//!
//! Phase 5 decided rulings applied here:
//! - **OQ2 (b) (QK-0229, ADR-0012 Rule 7):** Cfilter account discovery runs a
//!   true binary search (`lo = mid + 1` on used segments, `hi = mid - 1` on
//!   unused segments) instead of Go's broken halving probe that misses used
//!   accounts ≥ 20 (for example accounts 30–31 at default gap limit 10).
//! - **OQ3 (b) (QK-0230, ADR-0012 Rule 7):** `cache_missing_commitments` uses
//!   `continue` rather than returning early when a 500-block chunk is already
//!   cached, so matching blocks beyond the first 500 are still fetched.
//! - **OQ4 (a) (QK-0232 / QK-0258, Rule 1):** Newly discovered accounts insert
//!   address buffers with `last_used = 0, cursor = 0`, matching Go's zero
//!   `addressBuffer` initialization.
//! - **OQ10 (b) (QK-0751):** Discovery validates that `start_block` is in the
//!   main chain before walking committed filters.
//! - **OQ12 item 4 (QK-0249, Rule 1):** Reproduces `Kind::Exist` if an
//!   existing account already bears the name `account-<n>`.
//! - **Lock order (QK-0255):** Updating `address_buffers` after
//!   `mark_used_child_index` takes the store write transaction before
//!   `address_buffers` (fixing Go's reversed mutex order at
//!   `wallet/discovery.go:895-938`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

type DerivedAddrs = Result<Vec<Address>, AnyError>;

use dcroxide_chainhash::Hash;
use dcroxide_stake::TxType;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::MsgBlock;
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_udb::addrmgr::{
    ChainParams, EXTERNAL_BRANCH, IMPORTED_ADDR_ACCOUNT, INTERNAL_BRANCH,
    coin_types as udb_coin_types,
};

use crate::addresses::{
    AccountData, AddressBuffer, BranchCursor, derive_branches, derive_child_addresses,
};
use crate::ctx::Ctx;
use crate::network::{NetworkBackend, UsedAddressesQuerier};
use crate::rescan::MainChainFilter;
use crate::wallet::Wallet;

/// Maximum `gap_limit` accepted by address discovery to prevent unbounded
/// allocations (`panic = "abort"` OOM DoS).
const MAX_DISCOVERY_GAP_LIMIT: u32 = 100_000;

/// Maximum `account_gap_limit` accepted by account discovery.
const MAX_ACCOUNT_GAP_LIMIT: u32 = 10_000;

/// Go's `wire.MaxBlocksPerMsg` (`wallet/discovery.go:70`, `:318`).
const MAX_BLOCKS_PER_MSG: usize = 500;

/// Maximum total probe scripts combined per R2 batched filter pass in
/// `find_addrs_cfilters` (ADR-0014 §3 R2), bounding GCS false-positive rate
/// (`Q / 784_931`) while still collapsing the entire ~27-step `"not found"`
/// binary-search chain into 1–3 passes for typical account counts.
const R2_MAX_PROBE_SCRIPTS: usize = 4096;

/// Go's `SyncAccountToAddrIndex` chunk size during discovery persistence
/// (`wallet/discovery.go:854`).
const SYNC_ADDR_CHUNK: u32 = 256;

/// Map from block hash to the set of exact output scripts committed by that
/// block (Go's `blockCommitmentCache`, `wallet/discovery.go:35`).
type BlockCommitmentCache = HashMap<Hash, HashSet<Vec<u8>>>;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `blockCommitments` (`wallet/discovery.go:37-67`): extracts the exact
/// set of output scripts committed by a block's regular and stake transactions
/// (stripping the 1-byte stake opcode from stake outputs) to eliminate GCS
/// false positives.
pub(crate) fn block_commitments(block: &MsgBlock) -> HashSet<Vec<u8>> {
    let mut c = HashSet::new();
    for tx in &block.transactions {
        for out in &tx.tx_out {
            c.insert(out.pk_script.clone());
        }
    }
    for tx in &block.stransactions {
        match dcroxide_stake::determine_tx_type(tx) {
            TxType::SStx => {
                // Iterate change outputs at even indices starting at 2.
                for out in tx.tx_out.iter().skip(2).step_by(2) {
                    if out.value != 0 && out.pk_script.len() > 1 {
                        c.insert(out.pk_script[1..].to_vec());
                    }
                }
            }
            TxType::SSGen => {
                for out in tx.tx_out.iter().skip(2) {
                    if out.pk_script.len() > 1 {
                        c.insert(out.pk_script[1..].to_vec());
                    }
                }
            }
            TxType::SSRtx => {
                for out in &tx.tx_out {
                    if out.pk_script.len() > 1 {
                        c.insert(out.pk_script[1..].to_vec());
                    }
                }
            }
            _ => {}
        }
    }
    c
}

/// Go's `cacheMissingCommitments` (`wallet/discovery.go:69-94`), with **OQ3 (b)
/// (QK-0230)** fixed: skips an already-cached 500-block chunk with `continue`
/// rather than returning early so blocks in later chunks are still fetched.
pub(crate) fn cache_missing_commitments(
    ctx: &Ctx,
    n: &dyn NetworkBackend,
    cache: &mut BlockCommitmentCache,
    include: &[Hash],
) -> Result<(), AnyError> {
    for chunk in include.chunks(MAX_BLOCKS_PER_MSG) {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        let fetch_blocks: Vec<Hash> = chunk
            .iter()
            .copied()
            .filter(|h| !cache.contains_key(h))
            .collect();
        if fetch_blocks.is_empty() {
            // OQ3 (b) / QK-0230: continue to later chunks instead of Go's
            // premature `return nil`.
            continue;
        }
        let blocks = n.blocks(ctx, &fetch_blocks)?;
        if blocks.len() != fetch_blocks.len() {
            return Err(e!(
                Kind::Protocol,
                errorf!(
                    "backend returned {} blocks for {} requested hashes",
                    blocks.len(),
                    fetch_blocks.len()
                )
            )
            .into());
        }
        for (h, b) in fetch_blocks.into_iter().zip(&blocks) {
            cache.insert(h, block_commitments(b));
        }
    }
    Ok(())
}

#[derive(Clone)]
struct AccountUsage {
    account: u32,
    ext_key: ExtendedKey,
    int_key: ExtendedKey,
    ext_last_used: u32,
    int_last_used: u32,
    ext_lo: u32,
    ext_hi: u32,
    int_lo: u32,
    int_hi: u32,
}

struct AddrFinder {
    gap_limit: u32,
    segments: u32,
    usage: Vec<AccountUsage>,
    commitments: BlockCommitmentCache,
}

impl Wallet {
    fn new_addr_finder(
        &self,
        gap_limit: u32,
        initial_cache: BlockCommitmentCache,
    ) -> Result<AddrFinder, AnyError> {
        if gap_limit == 0 {
            return Err(e!(Kind::Invalid, "gap limit must be positive").into());
        }
        if gap_limit > MAX_DISCOVERY_GAP_LIMIT {
            return Err(e!(
                Kind::Invalid,
                format!("gap limit {gap_limit} exceeds maximum {MAX_DISCOVERY_GAP_LIMIT}")
            )
            .into());
        }
        let segments = HARDENED_KEY_START
            .checked_div(gap_limit)
            .ok_or_else(|| AnyError::from(e!(Kind::Invalid, "gap limit must be positive")))?;
        if segments == 0 {
            return Err(e!(Kind::Invalid, "gap limit exceeds hardened key space").into());
        }

        let usage = self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let last_acct = self.manager().last_account(&mut r)?;
            let last_imported = self.manager().last_imported_account(&mut r)?;
            let mut out = Vec::new();
            let mut add_usage = |acct: u32| -> Result<(), AnyError> {
                let ext_key = self.manager().account_branch_extended_pub_key(
                    &mut r,
                    acct,
                    EXTERNAL_BRANCH,
                )?;
                let int_key = self.manager().account_branch_extended_pub_key(
                    &mut r,
                    acct,
                    INTERNAL_BRANCH,
                )?;
                let props = self.manager().account_properties(&mut r, acct)?;
                let ext_lo = if props.last_used_external_index != u32::MAX {
                    props
                        .last_used_external_index
                        .checked_div(gap_limit)
                        .unwrap_or(0)
                } else {
                    0
                };
                let int_lo = if props.last_used_internal_index != u32::MAX {
                    props
                        .last_used_internal_index
                        .checked_div(gap_limit)
                        .unwrap_or(0)
                } else {
                    0
                };
                out.push(AccountUsage {
                    account: acct,
                    ext_key,
                    int_key,
                    ext_last_used: props.last_used_external_index,
                    int_last_used: props.last_used_internal_index,
                    ext_lo,
                    ext_hi: segments.saturating_sub(1),
                    int_lo,
                    int_hi: segments.saturating_sub(1),
                });
                Ok(())
            };
            for acct in 0..=last_acct {
                add_usage(acct)?;
            }
            for acct in IMPORTED_ADDR_ACCOUNT.saturating_add(1)..=last_imported {
                add_usage(acct)?;
            }
            Ok(out)
        })?;

        Ok(AddrFinder {
            gap_limit,
            segments,
            usage,
            commitments: initial_cache,
        })
    }

    /// Loads all main-chain committed filters from `start_block` to tip once
    /// into `cached_filters` (ADR-0014 §3 R1), validating main-chain
    /// membership (OQ10 (b) / QK-0751) and fetching any missing below-birthday
    /// filters on demand (ADR-0019 FB2).
    fn ensure_main_chain_cfilters<'a>(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_block: &Hash,
        cached_filters: &'a mut Option<Vec<MainChainFilter>>,
    ) -> Result<&'a [MainChainFilter], AnyError> {
        if cached_filters.is_none() {
            let span_len: usize = self.store().view(|tx| -> Result<usize, AnyError> {
                let mut r = tx;
                let (in_main, _) = self
                    .tx_store()
                    .block_in_main_chain(&mut r, &purse_store::Hash32(start_block.0))?;
                if !in_main {
                    return Err(e!(
                        Kind::NotExist,
                        errorf!("starting block {start_block} is not in main chain")
                    )
                    .into());
                }
                let raw_hdr = self
                    .tx_store()
                    .get_block_header(&mut r, &purse_store::Hash32(start_block.0))?;
                let start_h = purse_udb::txstore::extract_block_header_height(&raw_hdr);
                let (_, tip_h) = self.tx_store().main_chain_tip(&mut r)?;
                let count = tip_h.saturating_sub(start_h).saturating_add(1);
                Ok(usize::try_from(count).unwrap_or(0))
            })?;
            let loaded = self.load_main_chain_cfilters(ctx, n, start_block, true, span_len)?;
            *cached_filters = Some(loaded);
        }
        Ok(cached_filters.as_deref().unwrap_or(&[]))
    }

    /// Go's `findLastUsedAccount` (cfilter variant, `wallet/discovery.go:418-535`)
    /// with **OQ2 (b) (QK-0229)** fixed and **ADR-0014 R1/R3** filter reuse:
    /// after the linear scan of `[0, 2 * acct_gap_limit)`, runs a true binary
    /// search (`lo = mid + 1` on used segments, `hi = mid - 1` on unused
    /// segments) instead of Go's broken halving probe.
    #[allow(clippy::too_many_arguments, reason = "internal discovery helper")]
    fn find_last_used_account_cfilters(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        block_cache: &mut BlockCommitmentCache,
        cached_filters: &mut Option<Vec<MainChainFilter>>,
        coin_type_xpriv: &ExtendedKey,
        gap_limit: u32,
        start_block: &Hash,
    ) -> Result<u32, AnyError> {
        let acct_gap_limit = u32::try_from(self.account_gap_limit())
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| {
                AnyError::from(e!(Kind::Invalid, "account gap limit must be positive"))
            })?;
        if acct_gap_limit > MAX_ACCOUNT_GAP_LIMIT {
            return Err(e!(
                Kind::Invalid,
                format!(
                    "account gap limit {acct_gap_limit} exceeds maximum {MAX_ACCOUNT_GAP_LIMIT}"
                )
            )
            .into());
        }
        if gap_limit == 0 || gap_limit > MAX_DISCOVERY_GAP_LIMIT {
            return Err(e!(
                Kind::Invalid,
                format!("gap limit {gap_limit} out of range (1..={MAX_DISCOVERY_GAP_LIMIT})")
            )
            .into());
        }

        let fs = self.ensure_main_chain_cfilters(ctx, n, start_block, cached_filters)?;

        let mut last_used_in_range = |begin: u32, end: u32| -> Result<Option<u32>, AnyError> {
            let capped_end = if end >= HARDENED_KEY_START {
                HARDENED_KEY_START.saturating_sub(1)
            } else {
                end
            };
            if begin >= capped_end {
                return Ok(None);
            }
            let accts: Vec<u32> = (begin..capped_end).collect();
            let params = self.chain_params();
            let workers = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(accts.len());

            let mut per_acct: Vec<Result<Vec<Address>, AnyError>> = Vec::with_capacity(accts.len());
            if workers <= 1 || accts.len() < 4 {
                for &acct in &accts {
                    if let Some(err) = ctx.err() {
                        return Err(err);
                    }
                    per_acct.push(derive_account_gap_addrs(
                        coin_type_xpriv,
                        acct,
                        gap_limit,
                        params,
                    ));
                }
            } else {
                let chunk_size = accts.len().div_ceil(workers);
                let chunks: Vec<&[u32]> = accts.chunks(chunk_size).collect();
                let results: Vec<Mutex<Vec<DerivedAddrs>>> =
                    (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
                let next_idx = AtomicUsize::new(0);
                let work = || {
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(&chunk) = chunks.get(idx) else {
                            break;
                        };
                        let mut local = Vec::with_capacity(chunk.len());
                        for &acct in chunk {
                            if let Some(err) = ctx.err() {
                                local.push(Err(err));
                                break;
                            }
                            local.push(derive_account_gap_addrs(
                                coin_type_xpriv,
                                acct,
                                gap_limit,
                                params,
                            ));
                        }
                        *results[idx].lock().unwrap_or_else(PoisonError::into_inner) = local;
                    }
                };
                std::thread::scope(|scope| {
                    for _ in 1..workers.min(chunks.len()) {
                        let _ = std::thread::Builder::new()
                            .name("wallet-cf-accts".into())
                            .spawn_scoped(scope, work);
                    }
                    work();
                });
                for slot in results {
                    per_acct.extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
                }
            }

            let cap = accts
                .len()
                .saturating_mul(usize::try_from(gap_limit).unwrap_or(0).saturating_mul(2));
            let mut addr_scripts: Vec<Vec<u8>> = Vec::with_capacity(cap);
            let mut addr_script_accts: HashMap<Vec<u8>, u32> = HashMap::with_capacity(cap);
            for (acct, addrs_res) in accts.into_iter().zip(per_acct) {
                for a in addrs_res? {
                    let (_, script) = a.payment_script();
                    addr_script_accts.insert(script.clone(), acct);
                    addr_scripts.push(script);
                }
            }

            let mut search_blocks = Vec::new();
            if !addr_scripts.is_empty() {
                let data_refs: Vec<&[u8]> = addr_scripts.iter().map(Vec::as_slice).collect();
                // Skip blocks already cached in `block_cache`, then check all
                // cached commitments against `addr_scripts` (O(1) per script).
                match_uncached_filters_into(fs, block_cache, &data_refs, &mut search_blocks);
            }
            cache_missing_commitments(ctx, n, block_cache, &search_blocks)?;

            let all_committed: HashSet<&[u8]> = block_cache
                .values()
                .flat_map(|s| s.iter().map(Vec::as_slice))
                .collect();
            let mut found: Option<u32> = None;
            for script in &addr_scripts {
                if all_committed.contains(script.as_slice())
                    && let Some(&acct) = addr_script_accts.get(script)
                {
                    found = Some(found.map_or(acct, |cur| cur.max(acct)));
                }
            }
            Ok(found)
        };

        // Linear scan over the first two segments [0, 2 * acct_gap_limit).
        let first_two_end = acct_gap_limit.saturating_mul(2);
        let mut last_used = last_used_in_range(0, first_two_end)?.unwrap_or(0);
        if last_used < acct_gap_limit {
            return Ok(last_used);
        }

        // OQ2 (b) / QK-0229: true binary search starting at the third segment.
        let mut lo: u32 = 2;
        let mut hi: u32 = HARDENED_KEY_START.checked_div(acct_gap_limit).unwrap_or(0);
        while lo <= hi {
            let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
            let begin = mid.saturating_mul(acct_gap_limit);
            let end = begin.saturating_add(acct_gap_limit);
            if let Some(last) = last_used_in_range(begin, end)? {
                if last > last_used {
                    last_used = last;
                }
                lo = mid.saturating_add(1);
            } else {
                if mid == 0 {
                    break;
                }
                hi = mid.saturating_sub(1);
            }
        }
        Ok(last_used)
    }

    /// Go's `existsAddrIndexFinder.findLastUsedAccount`
    /// (`wallet/discovery.go:545-597`), accelerated with parallel derivation
    /// across available cores and ADR-0014 R2 batched not-found bisection
    /// replay: pre-derives the deterministic not-found binary-search chain in
    /// parallel, queries `rpc.used_addresses` in one batched RPC per round,
    /// and replays the exact `(lo, hi, mid)` decisions in memory. Produces the
    /// exact same `last_used` result as Go on every account layout while
    /// reducing ~560 sequential RPC round-trips to `1 + F` batched calls.
    fn find_last_used_account_exists(
        &self,
        ctx: &Ctx,
        rpc: &dyn UsedAddressesQuerier,
        coin_type_xpriv: &ExtendedKey,
    ) -> Result<u32, AnyError> {
        let scan_len = u32::try_from(self.account_gap_limit())
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| {
                AnyError::from(e!(Kind::Invalid, "account gap limit must be positive"))
            })?;
        if scan_len > MAX_ACCOUNT_GAP_LIMIT {
            return Err(e!(
                Kind::Invalid,
                format!("account gap limit {scan_len} exceeds maximum {MAX_ACCOUNT_GAP_LIMIT}")
            )
            .into());
        }
        let gap_limit = self.gap_limit();
        if gap_limit == 0 {
            return Ok(0);
        }
        if gap_limit > MAX_DISCOVERY_GAP_LIMIT {
            return Err(e!(
                Kind::Invalid,
                format!("gap limit {gap_limit} exceeds maximum {MAX_DISCOVERY_GAP_LIMIT}")
            )
            .into());
        }
        let params = self.chain_params();

        let mut last_used: u32 = 0;
        let mut lo: u32 = 0;
        let mut hi: u32 = HARDENED_KEY_START.checked_div(scan_len).unwrap_or(0);

        while lo <= hi {
            if let Some(err) = ctx.err() {
                return Err(err);
            }

            // Collect the deterministic "not found" chain of `mid` segments
            // starting from `(lo, hi)`.
            let mut mids = Vec::with_capacity(32);
            let mut sim_hi = hi;
            while lo <= sim_hi {
                let mid = lo.saturating_add(sim_hi.saturating_sub(lo) / 2);
                mids.push(mid);
                if mid == 0 {
                    break;
                }
                sim_hi = mid.saturating_sub(1);
            }

            // Collect every `(seg_idx, account)` pair across the chain.
            let mut tasks: Vec<(usize, u32)> =
                Vec::with_capacity(mids.len().saturating_mul(scan_len as usize));
            for (seg_idx, &mid) in mids.iter().enumerate() {
                for i in 0..scan_len {
                    let account = mid.saturating_mul(scan_len).saturating_add(i);
                    if account < HARDENED_KEY_START {
                        tasks.push((seg_idx, account));
                    }
                }
            }

            // Derive hardened account keys and their `2 * gap_limit` addresses
            // in parallel across available cores.
            let workers = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(tasks.len().max(1));
            let chunk_size = tasks.len().div_ceil(workers);
            let mut derived_per_task: Vec<Result<Vec<Address>, AnyError>> =
                Vec::with_capacity(tasks.len());

            if workers <= 1 || tasks.len() < 4 {
                for &(_, account) in &tasks {
                    derived_per_task.push(derive_account_gap_addrs(
                        coin_type_xpriv,
                        account,
                        gap_limit,
                        params,
                    ));
                }
            } else {
                let chunks: Vec<&[(usize, u32)]> = tasks.chunks(chunk_size).collect();
                let results: Vec<Mutex<Vec<DerivedAddrs>>> =
                    (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
                let next_idx = AtomicUsize::new(0);
                let work = || {
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(&chunk) = chunks.get(idx) else {
                            break;
                        };
                        let mut local = Vec::with_capacity(chunk.len());
                        for &(_, account) in chunk {
                            if let Some(err) = ctx.err() {
                                local.push(Err(err));
                                break;
                            }
                            local.push(derive_account_gap_addrs(
                                coin_type_xpriv,
                                account,
                                gap_limit,
                                params,
                            ));
                        }
                        *results[idx].lock().unwrap_or_else(PoisonError::into_inner) = local;
                    }
                };
                std::thread::scope(|scope| {
                    for _ in 1..workers.min(chunks.len()) {
                        let _ = std::thread::Builder::new()
                            .name("wallet-discover-accts".into())
                            .spawn_scoped(scope, work);
                    }
                    work();
                });
                for slot in results {
                    derived_per_task
                        .extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
                }
            }

            // Flatten into one batched `existsaddresses` query.
            let mut flat_addrs: Vec<Address> = Vec::with_capacity(
                tasks
                    .len()
                    .saturating_mul(usize::try_from(gap_limit).unwrap_or(0).saturating_mul(2)),
            );
            let mut spans: Vec<(usize, u32, usize, usize)> = Vec::with_capacity(tasks.len());
            for ((seg_idx, account), res) in tasks.into_iter().zip(derived_per_task) {
                let addrs = res?;
                let start = flat_addrs.len();
                let len = addrs.len();
                flat_addrs.extend(addrs);
                spans.push((seg_idx, account, start, len));
            }

            let exists_bits = if flat_addrs.is_empty() {
                Vec::new()
            } else {
                rpc.used_addresses(ctx, &flat_addrs)?
            };

            // Determine the highest used account in each segment.
            let mut seg_hit: Vec<Option<u32>> = vec![None; mids.len()];
            for (seg_idx, account, start, len) in spans {
                let used = exists_bits
                    .get(start..start.saturating_add(len))
                    .is_some_and(|s| s.iter().any(|&b| b));
                if used {
                    seg_hit[seg_idx] =
                        Some(seg_hit[seg_idx].map_or(account, |cur| cur.max(account)));
                }
            }

            // Replay exact binary search decisions along `mids`.
            let mut hit_any = false;
            for (seg_idx, &mid) in mids.iter().enumerate() {
                if let Some(acct) = seg_hit[seg_idx] {
                    last_used = acct;
                    lo = mid.saturating_add(1);
                    hit_any = true;
                    break;
                }
                if mid == 0 {
                    hi = 0;
                    break;
                }
                hi = mid.saturating_sub(1);
            }
            if !hit_any {
                break;
            }
        }
        Ok(last_used)
    }

    /// Go's `existsAddrIndexFinder.find` (`wallet/discovery.go:679-705`),
    /// accelerated with parallel derivation and ADR-0014 R2 batched not-found
    /// bisection replay across all accounts and branches simultaneously.
    fn find_addrs_exists(
        &self,
        ctx: &Ctx,
        rpc: &dyn UsedAddressesQuerier,
        finder: &mut AddrFinder,
    ) -> Result<(), AnyError> {
        let gap = finder.gap_limit;
        if gap == 0 {
            return Err(AnyError::from(e!(
                Kind::Invalid,
                "gap limit must be positive"
            )));
        }
        let segments = HARDENED_KEY_START
            .checked_div(gap)
            .ok_or_else(|| AnyError::from(e!(Kind::Invalid, "gap limit must be positive")))?;
        if segments == 0 {
            return Ok(());
        }
        let params = self.chain_params();

        struct BranchState {
            usage_idx: usize,
            is_ext: bool,
            lo: u32,
            hi: u32,
            done: bool,
        }

        let mut states: Vec<BranchState> = Vec::with_capacity(finder.usage.len().saturating_mul(2));
        for (idx, u) in finder.usage.iter_mut().enumerate() {
            u.ext_last_used = u32::MAX;
            u.int_last_used = u32::MAX;
            states.push(BranchState {
                usage_idx: idx,
                is_ext: true,
                lo: 0,
                hi: segments.saturating_sub(1),
                done: false,
            });
            states.push(BranchState {
                usage_idx: idx,
                is_ext: false,
                lo: 0,
                hi: segments.saturating_sub(1),
                done: false,
            });
        }

        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }

            // Build the deterministic not-found bisection chain for every
            // still-active branch.
            let mut chains: Vec<(usize, Vec<u32>)> = Vec::new();
            for (st_idx, st) in states.iter().enumerate() {
                if st.done || st.lo > st.hi {
                    continue;
                }
                let mut mids = Vec::with_capacity(32);
                let mut sim_hi = st.hi;
                while st.lo <= sim_hi {
                    let mid = st.lo.saturating_add(sim_hi.saturating_sub(st.lo) / 2);
                    mids.push(mid);
                    if mid == 0 {
                        break;
                    }
                    sim_hi = mid.saturating_sub(1);
                }
                chains.push((st_idx, mids));
            }
            if chains.is_empty() {
                return Ok(());
            }

            // Flatten `(chain_idx, step_idx, st_idx, mid)` derivation tasks.
            let mut tasks: Vec<(usize, usize, usize, u32)> = Vec::new();
            for (c_idx, (st_idx, mids)) in chains.iter().enumerate() {
                for (s_idx, &mid) in mids.iter().enumerate() {
                    tasks.push((c_idx, s_idx, *st_idx, mid));
                }
            }

            let workers = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(tasks.len().max(1));
            let chunk_size = tasks.len().div_ceil(workers);
            let usage_ref = &finder.usage;
            let states_ref = &states;

            let mut derived_per_task: Vec<Result<Vec<Address>, AnyError>> =
                Vec::with_capacity(tasks.len());
            if workers <= 1 || tasks.len() < 4 {
                for &(_, _, st_idx, mid) in &tasks {
                    let st = &states_ref[st_idx];
                    let xpub = if st.is_ext {
                        &usage_ref[st.usage_idx].ext_key
                    } else {
                        &usage_ref[st.usage_idx].int_key
                    };
                    let begin = mid.saturating_mul(gap);
                    derived_per_task.push(
                        derive_child_addresses(xpub, begin, gap, params).map_err(AnyError::foreign),
                    );
                }
            } else {
                let chunks: Vec<&[(usize, usize, usize, u32)]> = tasks.chunks(chunk_size).collect();
                let results: Vec<Mutex<Vec<DerivedAddrs>>> =
                    (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
                let next_idx = AtomicUsize::new(0);
                let work = || {
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(&chunk) = chunks.get(idx) else {
                            break;
                        };
                        let mut local = Vec::with_capacity(chunk.len());
                        for &(_, _, st_idx, mid) in chunk {
                            if let Some(err) = ctx.err() {
                                local.push(Err(err));
                                break;
                            }
                            let st = &states_ref[st_idx];
                            let xpub = if st.is_ext {
                                &usage_ref[st.usage_idx].ext_key
                            } else {
                                &usage_ref[st.usage_idx].int_key
                            };
                            let begin = mid.saturating_mul(gap);
                            local.push(
                                derive_child_addresses(xpub, begin, gap, params)
                                    .map_err(AnyError::foreign),
                            );
                        }
                        *results[idx].lock().unwrap_or_else(PoisonError::into_inner) = local;
                    }
                };
                std::thread::scope(|scope| {
                    for _ in 1..workers.min(chunks.len()) {
                        let _ = std::thread::Builder::new()
                            .name("wallet-discover-addrs".into())
                            .spawn_scoped(scope, work);
                    }
                    work();
                });
                for slot in results {
                    derived_per_task
                        .extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
                }
            }

            let mut flat_addrs: Vec<Address> = Vec::with_capacity(
                tasks
                    .len()
                    .saturating_mul(usize::try_from(gap).unwrap_or(0)),
            );
            let mut spans: Vec<(usize, usize, u32, usize, usize)> = Vec::with_capacity(tasks.len());
            for ((c_idx, s_idx, _, mid), res) in tasks.into_iter().zip(derived_per_task) {
                let addrs = res?;
                let start = flat_addrs.len();
                let len = addrs.len();
                flat_addrs.extend(addrs);
                spans.push((c_idx, s_idx, mid, start, len));
            }

            let exists_bits = if flat_addrs.is_empty() {
                Vec::new()
            } else {
                rpc.used_addresses(ctx, &flat_addrs)?
            };

            let mut step_hits: Vec<Vec<Option<u32>>> = chains
                .iter()
                .map(|(_, mids)| vec![None; mids.len()])
                .collect();
            for (c_idx, s_idx, mid, start, len) in spans {
                let begin = mid.saturating_mul(gap);
                if let Some(slice) = exists_bits.get(start..start.saturating_add(len)) {
                    for i in (0..slice.len()).rev() {
                        if slice[i] {
                            let i_u32 = u32::try_from(i).unwrap_or(u32::MAX);
                            step_hits[c_idx][s_idx] = Some(begin.wrapping_add(i_u32));
                            break;
                        }
                    }
                }
            }

            // Replay exact binary search decisions per branch.
            for (c_idx, (st_idx, mids)) in chains.into_iter().enumerate() {
                let st = &mut states[st_idx];
                let mut hit_any = false;
                for (s_idx, mid) in mids.into_iter().enumerate() {
                    if let Some(idx) = step_hits[c_idx][s_idx] {
                        let u = &mut finder.usage[st.usage_idx];
                        if st.is_ext {
                            u.ext_last_used = idx;
                        } else {
                            u.int_last_used = idx;
                        }
                        st.lo = mid.saturating_add(1);
                        hit_any = true;
                        break;
                    }
                    if mid == 0 {
                        st.done = true;
                        break;
                    }
                    st.hi = mid.saturating_sub(1);
                }
                if !hit_any {
                    st.done = true;
                }
            }
        }
    }

    /// Go's `addrFinder.find` (`wallet/discovery.go:185-359`): synchronized
    /// binary search over all accounts' branches using cached main-chain
    /// cfilters (ADR-0014 R1, R2, R3; OQ10 (b); ADR-0019 FB2).
    ///
    /// Applies **ADR-0014 R2**: for each active branch, batches its remaining
    /// `"not found"` binary-search chain (capped so total probe scripts stay
    /// within [`R2_MAX_PROBE_SCRIPTS`]) into a single parallel filter pass,
    /// fetches commitments for any matching blocks, and replays each branch's
    /// exact bisection decisions in memory — yielding identical `last_used`
    /// results to Go in `1 + F` passes instead of ~27.
    fn find_addrs_cfilters(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_block: &Hash,
        cached_filters: &mut Option<Vec<MainChainFilter>>,
        finder: &mut AddrFinder,
    ) -> Result<(), AnyError> {
        let fs = self.ensure_main_chain_cfilters(ctx, n, start_block, cached_filters)?;
        let gap = finder.gap_limit;
        let segments = finder.segments;

        struct BranchProbeChain {
            usage_idx: usize,
            branch: u32,
            /// Each entry is `(mid, begin_idx, start_in_data, len_in_data)`.
            steps: Vec<(u32, u32, usize, usize)>,
        }

        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }

            let active_branches = finder
                .usage
                .iter()
                .map(|u| {
                    usize::from(u.ext_lo <= u.ext_hi && u.ext_hi < segments)
                        .saturating_add(usize::from(u.int_lo <= u.int_hi && u.int_hi < segments))
                })
                .sum::<usize>();
            if active_branches == 0 {
                return Ok(());
            }

            let per_step_scripts =
                active_branches.saturating_mul(usize::try_from(gap).unwrap_or(1));
            let max_chain_steps = R2_MAX_PROBE_SCRIPTS
                .checked_div(per_step_scripts.max(1))
                .unwrap_or(1)
                .clamp(1, 32);

            let mut chains: Vec<BranchProbeChain> = Vec::with_capacity(active_branches);
            let mut tasks: Vec<(usize, u32, u32, u32)> = Vec::new();

            for (usage_idx, u) in finder.usage.iter().enumerate() {
                let mut plan_chain = |branch: u32, lo: u32, hi: u32| {
                    if lo > hi || hi >= segments {
                        return;
                    }
                    let chain_idx = chains.len();
                    let mut steps = Vec::new();
                    let mut cur_hi = hi;
                    for _ in 0..max_chain_steps {
                        if lo > cur_hi || cur_hi >= segments {
                            break;
                        }
                        let mid = lo.saturating_add(cur_hi.saturating_sub(lo) / 2);
                        let begin = mid.saturating_mul(gap);
                        tasks.push((chain_idx, usage_idx as u32, branch, begin));
                        steps.push((mid, begin, 0, 0));
                        if mid == 0 || mid == lo {
                            break;
                        }
                        cur_hi = mid.saturating_sub(1);
                    }
                    if !steps.is_empty() {
                        chains.push(BranchProbeChain {
                            usage_idx,
                            branch,
                            steps,
                        });
                    }
                };

                plan_chain(EXTERNAL_BRANCH, u.ext_lo, u.ext_hi);
                plan_chain(INTERNAL_BRANCH, u.int_lo, u.int_hi);
            }

            if tasks.is_empty() {
                return Ok(());
            }

            let params = self.chain_params();
            let usage_ref = &finder.usage;
            let workers = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1)
                .min(tasks.len());
            let mut derived_per_task: Vec<DerivedAddrs> = Vec::with_capacity(tasks.len());
            if workers <= 1 || tasks.len() < 4 {
                for &(_, usage_u32, branch, begin) in &tasks {
                    let u = &usage_ref[usage_u32 as usize];
                    let branch_pub = if branch == EXTERNAL_BRANCH {
                        &u.ext_key
                    } else {
                        &u.int_key
                    };
                    derived_per_task.push(
                        derive_child_addresses(branch_pub, begin, gap, params)
                            .map_err(AnyError::foreign),
                    );
                }
            } else {
                let chunk_size = tasks.len().div_ceil(workers);
                let chunks: Vec<&[(usize, u32, u32, u32)]> = tasks.chunks(chunk_size).collect();
                let results: Vec<Mutex<Vec<DerivedAddrs>>> =
                    (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
                let next_idx = AtomicUsize::new(0);
                let work = || {
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(&chunk) = chunks.get(idx) else {
                            break;
                        };
                        let mut local = Vec::with_capacity(chunk.len());
                        for &(_, usage_u32, branch, begin) in chunk {
                            if let Some(err) = ctx.err() {
                                local.push(Err(err));
                                break;
                            }
                            let u = &usage_ref[usage_u32 as usize];
                            let branch_pub = if branch == EXTERNAL_BRANCH {
                                &u.ext_key
                            } else {
                                &u.int_key
                            };
                            local.push(
                                derive_child_addresses(branch_pub, begin, gap, params)
                                    .map_err(AnyError::foreign),
                            );
                        }
                        *results[idx].lock().unwrap_or_else(PoisonError::into_inner) = local;
                    }
                };
                std::thread::scope(|scope| {
                    for _ in 1..workers.min(chunks.len()) {
                        let _ = std::thread::Builder::new()
                            .name("wallet-cf-addrs".into())
                            .spawn_scoped(scope, work);
                    }
                    work();
                });
                for slot in results {
                    derived_per_task
                        .extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
                }
            }

            let mut data: Vec<Vec<u8>> = Vec::with_capacity(
                tasks
                    .len()
                    .saturating_mul(usize::try_from(gap).unwrap_or(0)),
            );
            let mut step_cursors = vec![0usize; chains.len()];
            for ((chain_idx, _, _, _), res) in tasks.into_iter().zip(derived_per_task) {
                let addrs = res?;
                let start_off = data.len();
                for addr in addrs {
                    let (_, scr) = addr.payment_script();
                    data.push(scr);
                }
                let step_idx = step_cursors[chain_idx];
                step_cursors[chain_idx] = step_idx.saturating_add(1);
                let step = &mut chains[chain_idx].steps[step_idx];
                step.2 = start_off;
                step.3 = data.len().saturating_sub(start_off);
            }

            if data.is_empty() {
                return Ok(());
            }

            // Single parallel pass across all uncached filters for all batched
            // probe scripts (ADR-0014 R2 + R3), then fetch newly matched blocks.
            let data_refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
            let mut to_fetch = Vec::new();
            match_uncached_filters_into(fs, &finder.commitments, &data_refs, &mut to_fetch);
            cache_missing_commitments(ctx, n, &mut finder.commitments, &to_fetch)?;

            // Flatten all cached block commitments once per round for O(1) script lookups.
            let all_committed: HashSet<&[u8]> = finder
                .commitments
                .values()
                .flat_map(|s| s.iter().map(Vec::as_slice))
                .collect();

            // Replay each branch's exact bisection steps in Go order.
            for chain in chains {
                let u = &mut finder.usage[chain.usage_idx];
                let (lo_ref, hi_ref, last_used_ref) = match chain.branch {
                    EXTERNAL_BRANCH => (&mut u.ext_lo, &mut u.ext_hi, &mut u.ext_last_used),
                    _ => (&mut u.int_lo, &mut u.int_hi, &mut u.int_last_used),
                };
                for (mid, begin, start_off, len) in chain.steps {
                    let mut highest_hit: Option<u32> = None;
                    for (i, scr) in data[start_off..start_off.saturating_add(len)]
                        .iter()
                        .enumerate()
                    {
                        if all_committed.contains(scr.as_slice()) {
                            let i_u32 = u32::try_from(i).unwrap_or(u32::MAX);
                            let idx = begin.wrapping_add(i_u32);
                            highest_hit = Some(highest_hit.map_or(idx, |cur| cur.max(idx)));
                        }
                    }
                    if let Some(hit_idx) = highest_hit
                        && (*last_used_ref == u32::MAX || hit_idx > *last_used_ref)
                    {
                        *last_used_ref = hit_idx;
                    }
                    // Match Go wallet/discovery.go:294-300: advance `lo` whenever
                    // `last_used` lies in `[begin, begin + gap)`, whether it came
                    // from a match in the current scan range or was already known
                    // from blocks prior to `start_block`.
                    let end = begin.saturating_add(gap);
                    if *last_used_ref != u32::MAX && *last_used_ref >= begin && *last_used_ref < end
                    {
                        *lo_ref = mid.saturating_add(1);
                        break;
                    }
                    *hi_ref = mid.wrapping_sub(1);
                }
            }
        }
    }

    /// Go's `DiscoverActiveAddresses` (`wallet/discovery.go:716-979`):
    /// discovers used accounts (when `discover_accts` is true) and used
    /// addresses on external/internal branches from `start_block`, syncing
    /// address rows through `last_used + gap_limit` and updating address
    /// buffers without resetting cursors backwards.
    ///
    /// If the wallet is on the legacy coin type, no usage is found, and
    /// `disable_coin_type_upgrades` is `false`, upgrades to SLIP0044 and runs
    /// discovery a second time, reusing already-loaded main-chain cfilters and
    /// cached block commitments (ADR-0014 §3 R1).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.DiscoverActiveAddresses`.
    pub fn discover_active_addresses(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_block: &Hash,
        discover_accts: bool,
        gap_limit: u32,
    ) -> Result<(), AnyError> {
        let mut cached_filters: Option<Vec<MainChainFilter>> = None;
        let mut block_addresses = BlockCommitmentCache::new();
        self.discover_active_addresses_inner(
            ctx,
            n,
            start_block,
            discover_accts,
            gap_limit,
            &mut cached_filters,
            &mut block_addresses,
        )
    }

    #[allow(clippy::too_many_arguments, reason = "internal R1 cache threading")]
    fn discover_active_addresses_inner(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        start_block: &Hash,
        discover_accts: bool,
        gap_limit: u32,
        cached_filters: &mut Option<Vec<MainChainFilter>>,
        block_addresses: &mut BlockCommitmentCache,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.DiscoverActiveAddresses");
        if gap_limit == 0 || gap_limit > MAX_DISCOVERY_GAP_LIMIT {
            return Err(e!(
                OP,
                Kind::Invalid,
                format!("gap limit {gap_limit} out of range (1..={MAX_DISCOVERY_GAP_LIMIT})")
            )
            .into());
        }
        let (_, slip0044_coin_type) = udb_coin_types(&ChainParams::from(self.chain_params()));

        let (coin_type_known, is_slip0044_coin_type) = self
            .store()
            .view(|tx| -> Result<(bool, bool), AnyError> {
                let mut r = tx;
                match self.manager().coin_type(&mut r) {
                    Ok(ct) => Ok((true, ct == slip0044_coin_type)),
                    Err(err) if err.is_kind(Kind::WatchingOnly) => Ok((false, false)),
                    Err(err) => Err(err),
                }
            })
            .map_err(wrap(OP))?;

        // 1. Account discovery (seed restore).
        if discover_accts {
            let mut coin_type_priv_key = self
                .store()
                .view(|tx| -> Result<ExtendedKey, AnyError> {
                    let mut r = tx;
                    self.manager().coin_type_priv_key(&mut r)
                })
                .map_err(wrap(OP))?;

            let last_used_res = if let Some(rpc) = n.used_addresses_querier() {
                self.find_last_used_account_exists(ctx, rpc, &coin_type_priv_key)
            } else {
                self.find_last_used_account_cfilters(
                    ctx,
                    n,
                    block_addresses,
                    cached_filters,
                    &coin_type_priv_key,
                    gap_limit,
                    start_block,
                )
            };
            coin_type_priv_key.zero();
            let last_used = last_used_res.map_err(wrap(OP))?;

            if last_used != 0 {
                let (last_recorded, acct_xpubs) = self
                    .store()
                    .update(
                        |tx| -> Result<(u32, BTreeMap<u32, ExtendedKey>), AnyError> {
                            let last_recorded = self.manager().last_account(tx)?;
                            let mut xpubs = BTreeMap::new();
                            for acct_num in last_recorded.saturating_add(1)..=last_used {
                                let name = format!("account-{acct_num}");
                                let created = self.manager().new_account(tx, name.as_bytes())?;
                                let xpub = self.manager().account_extended_pub_key(tx, created)?;
                                xpubs.insert(created, xpub);
                            }
                            Ok((last_recorded, xpubs))
                        },
                    )
                    .map_err(wrap(OP))?;

                // OQ4 (a) / QK-0232 / QK-0258: reproduce Go's zero-initialized
                // addressBuffer (`last_used = 0, cursor = 0`) on newly
                // discovered accounts.
                let mut bufs = self.buffers();
                for acct in last_recorded.saturating_add(1)..=last_used {
                    if let std::collections::hash_map::Entry::Vacant(entry) = bufs.entry(acct)
                        && let Some(xpub) = acct_xpubs.get(&acct)
                    {
                        let (ext_key, int_key) =
                            derive_branches(xpub).map_err(|err| e!(OP, AnyError::foreign(err)))?;
                        entry.insert(AccountData {
                            ext: AddressBuffer {
                                branch_xpub: ext_key,
                                state: BranchCursor {
                                    last_used: 0,
                                    cursor: 0,
                                    last_watched: 0,
                                },
                            },
                            int: AddressBuffer {
                                branch_xpub: int_key,
                                state: BranchCursor {
                                    last_used: 0,
                                    cursor: 0,
                                    last_watched: 0,
                                },
                            },
                        });
                    }
                }
            }
        }

        // 2. Address discovery within every known account.
        let mut finder = self
            .new_addr_finder(gap_limit, std::mem::take(block_addresses))
            .map_err(wrap(OP))?;
        let prior_last_used: Vec<(u32, u32)> = finder
            .usage
            .iter()
            .map(|u| (u.ext_last_used, u.int_last_used))
            .collect();

        let find_res = if let Some(rpc) = n.used_addresses_querier() {
            self.find_addrs_exists(ctx, rpc, &mut finder)
        } else {
            self.find_addrs_cfilters(ctx, n, start_block, cached_filters, &mut finder)
        };
        *block_addresses = std::mem::take(&mut finder.commitments);
        find_res.map_err(wrap(OP))?;

        // 3. Persist discovered addresses + gap_limit buffer in 256-child chunks
        //    and update last_used / cursor in ONE durable write transaction
        //    (avoiding 3+ fsyncs per account while preserving 256-child
        //    cancellation checks and QK-0255 lock ordering).
        self.store()
            .update(|dbtx| -> Result<(), AnyError> {
                let mut prop_updates: Vec<(u32, u32, u32)> = Vec::with_capacity(finder.usage.len());
                for (i, u) in finder.usage.iter().enumerate() {
                    let acct = u.account;
                    let (prev_ext, prev_int) = prior_last_used[i];

                    sync_branch_chunks_in_tx(
                        ctx,
                        self,
                        dbtx,
                        acct,
                        EXTERNAL_BRANCH,
                        prev_ext,
                        u.ext_last_used.wrapping_add(gap_limit),
                    )?;

                    sync_branch_chunks_in_tx(
                        ctx,
                        self,
                        dbtx,
                        acct,
                        INTERNAL_BRANCH,
                        prev_int,
                        u.int_last_used.wrapping_add(gap_limit),
                    )?;

                    if u.ext_last_used < HARDENED_KEY_START {
                        self.manager().mark_used_child_index(
                            dbtx,
                            acct,
                            EXTERNAL_BRANCH,
                            u.ext_last_used,
                        )?;
                    }
                    if u.int_last_used < HARDENED_KEY_START {
                        self.manager().mark_used_child_index(
                            dbtx,
                            acct,
                            INTERNAL_BRANCH,
                            u.int_last_used,
                        )?;
                    }
                    let props = self.manager().account_properties(dbtx, acct)?;
                    prop_updates.push((
                        acct,
                        props.last_used_external_index,
                        props.last_used_internal_index,
                    ));
                }

                // Lock order (QK-0255): store write transaction BEFORE
                // address_buffers mutex.
                let mut bufs = self.buffers();
                for (acct, last_ext, last_int) in prop_updates {
                    if let Some(acct_data) = bufs.get_mut(&acct) {
                        advance_buffer_after_discovery(&mut acct_data.ext.state, last_ext);
                        advance_buffer_after_discovery(&mut acct_data.int.state, last_int);
                    }
                }
                Ok(())
            })
            .map_err(wrap(OP))?;

        // 4. Legacy -> SLIP0044 automatic coin type upgrade when unused.
        if !coin_type_known || is_slip0044_coin_type {
            return Ok(());
        }
        if self.disable_coin_type_upgrades()
            || finder.usage.len() != 1
            || finder.usage[0].ext_last_used != u32::MAX
            || finder.usage[0].int_last_used != u32::MAX
        {
            return Ok(());
        }

        // Go logs an upgrade error (e.g. wallet locked) and continues on the
        // legacy coin type without failing DiscoverActiveAddresses.
        if self.upgrade_to_slip0044_coin_type().is_err() {
            return Ok(());
        }

        // Perform address discovery a second time using the upgraded coin type,
        // reusing the already-loaded main-chain cfilters and block cache (R1).
        self.discover_active_addresses_inner(
            ctx,
            n,
            start_block,
            discover_accts,
            gap_limit,
            cached_filters,
            block_addresses,
        )
    }
}

/// Derives the first `gap_limit` external and `gap_limit` internal addresses
/// for BIP0044 `account` from `coin_type_xpriv`, zeroizing the hardened account
/// extended private key immediately after neutering.
fn derive_account_gap_addrs(
    coin_type_xpriv: &ExtendedKey,
    account: u32,
    gap_limit: u32,
    params: &dcroxide_chaincfg::Params,
) -> Result<Vec<Address>, AnyError> {
    let mut xpriv = coin_type_xpriv
        .child(HARDENED_KEY_START.wrapping_add(account))
        .map_err(AnyError::foreign)?;
    let xpub = xpriv.neuter();
    xpriv.zero();
    let (ext_key, int_key) = derive_branches(&xpub).map_err(AnyError::foreign)?;
    let mut out =
        derive_child_addresses(&ext_key, 0, gap_limit, params).map_err(AnyError::foreign)?;
    let int_addrs =
        derive_child_addresses(&int_key, 0, gap_limit, params).map_err(AnyError::foreign)?;
    out.extend(int_addrs);
    Ok(out)
}

/// Matches a slice of `MainChainFilter`s against `data_refs` (parallelizing on
/// large batches via `std::thread::scope`, skipping blocks already in `cache`)
/// and appends matching block hashes in block order.
fn match_uncached_filters_into(
    filters: &[MainChainFilter],
    cache: &BlockCommitmentCache,
    data_refs: &[&[u8]],
    out: &mut Vec<Hash>,
) {
    crate::gcs_fast::match_cfilters_v2_into(filters, Some(cache), data_refs, out);
}

/// Go's chunked `SyncAccountToAddrIndex` loop (`wallet/discovery.go:854-891`)
/// preserving Go's exact `uint32` wrapping arithmetic when `start == u32::MAX`.
fn sync_branch_chunks_in_tx(
    ctx: &Ctx,
    w: &Wallet,
    dbtx: &mut purse_store::WriteTx<'_>,
    acct: u32,
    branch: u32,
    start: u32,
    max_idx: u32,
) -> Result<(), AnyError> {
    let mut j = start;
    loop {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        let next = j.wrapping_add(SYNC_ADDR_CHUNK);
        let to = next.min(max_idx);
        w.manager()
            .sync_account_to_addr_index(dbtx, acct, to, branch)?;
        if to == max_idx {
            break;
        }
        j = next;
    }
    Ok(())
}

/// Go's cursor-preserving update (`wallet/discovery.go:920-935`, tested by
/// upstream `TestDiscoveryCursorPos`).
fn advance_buffer_after_discovery(buf: &mut BranchCursor, props_last_used: u32) {
    if props_last_used.wrapping_add(1) > buf.last_used.wrapping_add(1) {
        buf.cursor = buf
            .cursor
            .wrapping_add(buf.last_used.wrapping_sub(props_last_used));
        if buf.cursor > (u32::MAX >> 1) {
            buf.cursor = 0;
        }
        buf.last_used = props_last_used;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dcroxide_chaincfg::simnet_params;
    use purse_errors::Op;
    use purse_snacl::Limits;
    use purse_store::Store;

    use crate::addresses::{DEFAULT_ACCOUNT_GAP_LIMIT, DEFAULT_GAP_LIMIT, derive_child_address};
    use crate::ctx::Ctx;
    use crate::network::OfflineNetworkBackend;
    use crate::select::ProcessRandom;
    use crate::wallet::{Config, Wallet, create};

    /// Exact port of upstream `TestDiscoveryCursorPos`
    /// (`wallet/discovery_test.go:16-101`).
    #[test]
    fn test_discovery_cursor_pos() {
        let params = simnet_params();
        let dir = std::env::current_exe()
            .expect("exe")
            .parent()
            .expect("dir")
            .join("test_discovery_cursor_pos");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = Arc::new(Store::create(&dir.join("wallet.redb")).expect("store"));

        let seed = [0x42u8; 32];
        let mut rng = ProcessRandom;
        let limits = Limits::default();
        create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&seed),
            &mut rng,
            &limits,
        )
        .expect("create");

        let cfg = Config {
            gap_limit: DEFAULT_GAP_LIMIT,
            account_gap_limit: DEFAULT_ACCOUNT_GAP_LIMIT,
            disable_coin_type_upgrades: true,
            ..Config::default()
        };
        let w = Wallet::open(
            store,
            params.clone(),
            b"public",
            cfg,
            Box::new(ProcessRandom),
            limits,
        )
        .expect("open");
        let ctx = Ctx::background();

        // Advance cursor within gap limit without recording returned addresses
        // in the database.
        let xpub = {
            let mut bufs = w.buffers();
            let ext = &mut bufs.get_mut(&0).expect("acct 0").ext;
            ext.state.cursor = 9;
            ext.branch_xpub.clone()
        };

        // Perform address discovery; wallet only holds genesis block.
        let network = OfflineNetworkBackend;
        w.discover_active_addresses(&ctx, &network, &params.genesis_hash, false, w.gap_limit())
            .expect("discover 1");

        let [ext_state, _] = w.address_buffer_state(0).expect("state 1");
        assert_eq!(ext_state.last_used, u32::MAX, "lastUsed was reset");
        assert_eq!(ext_state.cursor, 9, "cursor was reset");

        // Mark address 4 as used and 0..=9 as returned, then run discovery
        // again. Cursor must drop by 5 (from 9 to 4) while last_used advances
        // from u32::MAX to 4 so the next issued address is still index 10.
        let addr4 = derive_child_address(&xpub, 4, &params).expect("addr4");
        let empty_op = Op::new("");
        w.store()
            .update(|dbtx| -> Result<(), purse_errors::AnyError> {
                w.manager().mark_returned_child_index(dbtx, 0, 0, 9)?;
                let maddr4 = w.manager().address(dbtx, &addr4)?;
                w.mark_used_address(&empty_op, dbtx, &maddr4)
            })
            .expect("mark used");

        w.discover_active_addresses(&ctx, &network, &params.genesis_hash, false, w.gap_limit())
            .expect("discover 2");

        let [ext_state, _] = w.address_buffer_state(0).expect("state 2");
        assert_eq!(ext_state.last_used, 4, "lastUsed mismatch");
        assert_eq!(ext_state.cursor, 4, "cursor mismatch");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
