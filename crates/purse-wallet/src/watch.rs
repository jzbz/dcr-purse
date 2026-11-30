// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Loading the network backend's filter with the HD addresses
//! (`watchHDAddrs`, `wallet/wallet.go:883-1065`), and the rescan point it
//! checks first (`RescanPoint`, `wallet/rescan.go:445-498`); and with
//! everything the wallet watches (`LoadActiveDataFilters`,
//! `wallet/wallet.go:1101-1205`), the exported path to `watchHDAddrs`.
//!
//! # The `--watchlast` fix (QK-0138, QK-0248)
//!
//! With a non-zero `watch_last`, Go starts a branch's first load at `end -
//! gapLimit - watchLast` when `end - gapLimit > watchLast`, in unsigned
//! 32-bit arithmetic. For a branch that has returned no address `end` is
//! `gapLimit - 1`, so the difference wraps, the start lands past the end
//! and none of the branch's addresses is loaded, while the branch is
//! recorded as watched. Here the difference is taken only when `end` is at
//! least the gap limit, so such a branch has its gap range, children 0 to
//! `gapLimit - 1`, loaded (ADR-0012 Rule 7; `docs/PARITY.md`,
//! `purse-wallet`).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{OutPoint, TX_TREE_STAKE};
use purse_errors::{AnyError, Kind, Op, e};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_store::Hash32;
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;

use crate::addresses::derive_child_address;
use crate::ctx::Ctx;
use crate::network::NetworkBackend;
use crate::wallet::Wallet;

/// The children one filter load carries (Go's `step`).
const STEP: u32 = 256;

/// One account's counters and keys while the filter is loaded (Go's
/// `hdAccount`).
#[derive(Clone, Debug, Default)]
struct HdAccount {
    external_key: Option<ExtendedKey>,
    internal_key: Option<ExtendedKey>,
    external_count: u32,
    internal_count: u32,
    last_watched_external: u32,
    last_watched_internal: u32,
    last_used_external: u32,
    last_used_internal: u32,
}

/// The cursor update of Go's `watchHDAddrs` (`wallet/wallet.go:957-1000`):
/// when the database's last used child is past the buffer's, the buffer
/// takes it and the cursor shrinks by the difference, so the next child
/// stays where it was, the cursor clamped at 0 instead of going negative.
fn advance(last_used: &mut u32, cursor: &mut u32, db_last_used: u32) {
    if db_last_used.wrapping_add(1) > last_used.wrapping_add(1) {
        *cursor = cursor.wrapping_add(last_used.wrapping_sub(db_last_used));
        if *cursor > u32::MAX >> 1 {
            *cursor = 0;
        }
        *last_used = db_last_used;
    }
}

impl Wallet {
    /// Go's `RescanPoint` (`wallet/rescan.go:460-498`): the main-chain
    /// block a rescan would start at, or `None` when the processed
    /// transactions marker's main-chain ancestor is the tip.
    ///
    /// # Errors
    ///
    /// The transaction store's (a missing header, no main-chain block at
    /// the height after the ancestor) and the store's, wrapped in
    /// `wallet.RescanPoint`.
    pub fn rescan_point(&self) -> Result<Option<Hash>, AnyError> {
        const OP: Op = Op::new("wallet.RescanPoint");
        let ts = self.tx_store();
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mut h: Hash32 = ts.processed_txs_block_marker(&mut r)?;
                // Go's mainChainAncestor.
                loop {
                    let (main, _) = ts.block_in_main_chain(&mut r, &h)?;
                    if main {
                        break;
                    }
                    h = ts.get_block_header(&mut r, &h)?.prev_block();
                }
                let (tip, _) = ts.main_chain_tip(&mut r)?;
                if h == tip {
                    return Ok(None);
                }
                let header = ts.get_block_header(&mut r, &h)?;
                // Go: int32(h.Height)+1.
                let next = header.height().cast_signed().wrapping_add(1);
                let rp = ts.get_main_chain_block_hash_for_height(&mut r, next)?;
                Ok(Some(Hash(rp.0)))
            })
            .map_err(|err| e!(OP, err).into())
    }

    /// Go's `watchHDAddrs` (`wallet/wallet.go:883-1065`): loads `n`'s
    /// transaction filter with every BIP0044 and imported xpub account's
    /// addresses, on each branch from the last watched child (0 on a first
    /// watch, or the start `watch_last` sets) through the last returned
    /// child plus the gap limit (at most 2^31 − 1), and returns how many
    /// addresses were loaded.
    ///
    /// Unless `first_watch`, nothing is done while a rescan is pending
    /// ([`rescan_point`](Self::rescan_point)). The buffers' last used
    /// children are brought up to the database's, the next child kept,
    /// and each branch's last watched child is raised to its count, as in
    /// Go. The filter is loaded in runs of 256 children, derived on up to
    /// as many threads as the machine has, each run one `LoadTxFilter`
    /// call; Go runs them on goroutines, so the order of the calls is not
    /// reproducible and only their multiset is meant to be compared. A
    /// thread the operating system refuses is not started, and its runs
    /// are done by the others.
    ///
    /// Divergence (QK-0138, QK-0248): a branch that has returned no
    /// address has its gap range loaded with a non-zero `watch_last`,
    /// where Go loads none of it (see the module documentation).
    ///
    /// # Errors
    ///
    /// [`rescan_point`](Self::rescan_point)'s; the address manager's and
    /// the store's; a cancelled `ctx`; hdkeychain's; the backend's; all
    /// unwrapped, as in Go. An account with counters in the database but
    /// no address buffers, which no path at the pin creates (Go would
    /// dereference a nil key): kind `Bug`.
    pub fn watch_hd_addrs(
        &self,
        ctx: &Ctx,
        first_watch: bool,
        n: &dyn NetworkBackend,
    ) -> Result<u64, AnyError> {
        if !first_watch && self.rescan_point()?.is_some() {
            return Ok(0);
        }
        let gap = self.gap_limit();
        let clamp = |returned: u32| {
            returned
                .wrapping_add(gap)
                .min(HARDENED_KEY_START.wrapping_sub(1))
        };
        let mut hd_accounts: BTreeMap<u32, HdAccount> = self.store().view(|tx| {
            let mut r = tx;
            let m = self.manager();
            let last_acct = m.last_account(&mut r)?;
            let last_imported = m.last_imported_account(&mut r)?;
            let mut out = BTreeMap::new();
            let accounts =
                (0..=last_acct).chain(IMPORTED_ADDR_ACCOUNT.saturating_add(1)..=last_imported);
            for acct in accounts {
                let props = m.account_properties(&mut r, acct)?;
                out.insert(
                    acct,
                    HdAccount {
                        external_count: clamp(props.last_returned_external_index),
                        internal_count: clamp(props.last_returned_internal_index),
                        last_used_external: props.last_used_external_index,
                        last_used_internal: props.last_used_internal_index,
                        ..HdAccount::default()
                    },
                );
            }
            Ok::<_, AnyError>(out)
        })?;

        {
            let mut buffers = self.buffers();
            for (acct, ad) in buffers.iter_mut() {
                let mut hd = hd_accounts.get(acct).cloned().unwrap_or_default();
                let ext = &mut ad.ext.state;
                advance(&mut ext.last_used, &mut ext.cursor, hd.last_used_external);
                let int = &mut ad.int.state;
                advance(&mut int.last_used, &mut int.cursor, hd.last_used_internal);
                hd.external_key = Some(ad.ext.branch_xpub.clone());
                hd.internal_key = Some(ad.int.branch_xpub.clone());
                if first_watch {
                    ad.ext.state.last_watched = hd.external_count;
                    ad.int.state.last_watched = hd.internal_count;
                } else {
                    hd.last_watched_external = ad.ext.state.last_watched;
                    hd.last_watched_internal = ad.int.state.last_watched;
                }
                hd_accounts.insert(*acct, hd);
            }
        }

        let count = AtomicU64::new(0);
        for (acct, hd) in &hd_accounts {
            let (Some(ext), Some(int)) = (&hd.external_key, &hd.internal_key) else {
                return Err(e!(Kind::Bug, format!("account {acct} has no address buffers")).into());
            };
            self.load_branch_addrs(
                ctx,
                n,
                ext,
                hd.last_watched_external,
                hd.external_count,
                &count,
            )?;
            self.load_branch_addrs(
                ctx,
                n,
                int,
                hd.last_watched_internal,
                hd.internal_count,
                &count,
            )?;
        }

        let mut buffers = self.buffers();
        for (acct, hd) in &hd_accounts {
            if let Some(ad) = buffers.get_mut(acct) {
                if ad.ext.state.last_watched < hd.external_count {
                    ad.ext.state.last_watched = hd.external_count;
                }
                if ad.int.state.last_watched < hd.internal_count {
                    ad.int.state.last_watched = hd.internal_count;
                }
            }
        }
        Ok(count.load(Ordering::SeqCst))
    }

    /// Go's `LoadActiveDataFilters` (`wallet/wallet.go:1101-1205`): loads
    /// `n`'s transaction filter with everything the wallet watches. With
    /// `reload` the filter is cleared first (one call with nothing in it).
    /// Then [`watch_hd_addrs`](Self::watch_hd_addrs) as a first watch; the
    /// addresses of the reserved imported account, in the address
    /// manager's order, 256 to a call; and, holding the outpoint lock
    /// set's lock as Go holds `lockedOutpointMu`, every unspent outpoint
    /// ([`TxStore::for_each_unspent_outpoint`]) and then the stake-tree
    /// outpoint 0 of every unspent ticket, immature ones included, 64 to a
    /// call, the last partial call made only when nothing failed. Go also
    /// logs three info lines and the counts; nothing is logged here.
    ///
    /// # Errors
    ///
    /// The backend's, [`watch_hd_addrs`](Self::watch_hd_addrs)'s, the
    /// address manager's and the store's, unwrapped as in Go, but those of
    /// the outpoint walk, which are wrapped in
    /// `wallet.LoadActiveDataFilters`.
    ///
    /// [`TxStore::for_each_unspent_outpoint`]: purse_udb::txstore::TxStore::for_each_unspent_outpoint
    pub fn load_active_data_filters(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        reload: bool,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.LoadActiveDataFilters");
        /// Go's `cap(buf)` for the outpoints and `cap(abuf)` for the
        /// imported addresses.
        const OUTPOINTS: usize = 64;
        const ADDRS: usize = 256;
        if reload {
            n.load_tx_filter(ctx, true, &[], &[])?;
        }
        self.watch_hd_addrs(ctx, true, n)?;

        let mut abuf: Vec<Address> = Vec::with_capacity(ADDRS);
        self.store().view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            self.manager()
                .for_each_account_address(&mut r, IMPORTED_ADDR_ACCOUNT, |a| {
                    abuf.push(a.address().clone());
                    if abuf.len() == ADDRS {
                        let r = n.load_tx_filter(ctx, false, &abuf, &[]);
                        abuf.clear();
                        return r;
                    }
                    Ok(())
                })
        })?;
        if !abuf.is_empty() {
            n.load_tx_filter(ctx, false, &abuf, &[])?;
        }

        let _held = self.outpoints();
        let mut buf: Vec<OutPoint> = Vec::with_capacity(OUTPOINTS);
        let mut watch = |op: OutPoint| -> Result<(), AnyError> {
            buf.push(op);
            if buf.len() == OUTPOINTS {
                let r = n.load_tx_filter(ctx, false, &[], &buf);
                buf.clear();
                return r;
            }
            Ok(())
        };
        let ts = self.tx_store();
        self.store()
            .view(|tx| -> Result<(), AnyError> {
                let mut r = tx;
                ts.for_each_unspent_outpoint(&mut r, |op| watch(*op))?;
                let (_, height) = ts.main_chain_tip(&mut r)?;
                for hash in ts.unspent_tickets(&mut r, height, true)? {
                    watch(OutPoint {
                        hash: Hash(hash.0),
                        index: 0,
                        tree: TX_TREE_STAKE,
                    })?;
                }
                Ok(())
            })
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        if !buf.is_empty() {
            n.load_tx_filter(ctx, false, &[], &buf)?;
        }
        Ok(())
    }

    /// Go's `loadBranchAddrs`, with the `--watchlast` fix.
    fn load_branch_addrs(
        &self,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        key: &ExtendedKey,
        mut start: u32,
        end: u32,
        count: &AtomicU64,
    ) -> Result<(), AnyError> {
        let gap = self.gap_limit();
        let watch_last = self.watch_last();
        // Go: `end-w.gapLimit > w.watchLast`, which wraps when `end` is
        // below the gap limit (QK-0138, QK-0248).
        if start == 0
            && watch_last != 0
            && let Some(back) = end.checked_sub(gap)
            && back > watch_last
        {
            start = back.wrapping_sub(watch_last);
        }
        let mut runs = Vec::new();
        let mut s = start;
        while s <= end {
            let stop = end.saturating_add(1).min(s.saturating_add(STEP));
            runs.push((s, stop));
            match s.checked_add(STEP) {
                Some(next) => s = next,
                None => break,
            }
        }
        if runs.is_empty() {
            return Ok(());
        }
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let first_err: Mutex<Option<AnyError>> = Mutex::new(None);
        let params = self.chain_params();
        let work = || {
            loop {
                if failed.load(Ordering::SeqCst) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(&(lo, hi)) = runs.get(i) else {
                    return;
                };
                let result = (|| -> Result<(), AnyError> {
                    if let Some(err) = ctx.err() {
                        return Err(err);
                    }
                    let mut addrs = Vec::with_capacity(usize::try_from(STEP).unwrap_or(256));
                    for child in lo..hi {
                        match derive_child_address(key, child, params) {
                            Ok(a) => addrs.push(a),
                            Err(purse_hdkeychain::Error::InvalidChild) => continue,
                            Err(err) => return Err(AnyError::foreign(err)),
                        }
                    }
                    count.fetch_add(
                        u64::try_from(addrs.len()).unwrap_or(u64::MAX),
                        Ordering::SeqCst,
                    );
                    n.load_tx_filter(ctx, false, &addrs, &[])
                })();
                if let Err(err) = result {
                    failed.store(true, Ordering::SeqCst);
                    let mut slot = first_err
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.is_none() {
                        *slot = Some(err);
                    }
                    return;
                }
            }
        };
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(runs.len());
        std::thread::scope(|scope| {
            for _ in 1..threads {
                // A refused thread is not started; the others, this one
                // included, take its runs.
                let _ = std::thread::Builder::new()
                    .name("wallet-watch-addrs".into())
                    .spawn_scoped(scope, work);
            }
            work();
        });
        match first_err
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}
