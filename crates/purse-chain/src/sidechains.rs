// Copyright (c) 2018-2024 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! In-memory sidechain and orphan block forest ported from dcrwallet's
//! `wallet/sidechains.go` at parity pin `54b85b33`.
//!
//! Deliberate divergences (decided 2026-12-05, `docs/PHASE5-QUESTIONS.md`):
//!
//! - **OQ9 (a) (QK-0231):** [`BlockNode::relevant_txs`] is `Option<Vec<MsgTx>>`
//!   so an unscanned block (`None`) is distinct from a scanned block with no
//!   wallet transactions (`Some(vec![])`), preventing `ChainSwitch` from
//!   stalling the processed-blocks marker on re-attachment.
//! - **OQ12 item 2 (QK-0228):** [`BlockNode::new`] computes `hash` directly
//!   from `header.block_hash()` instead of trusting a caller-supplied hash.
//! - **ADR-0012 Rule 2 & Rule 3(a) (QK-0238):** `SidechainRootedTree` stores
//!   nodes and tips in `BTreeMap` / `BTreeSet` keyed by internal-byte `Hash`,
//!   making `prune_chain` tree order and equal-work `best` selection
//!   deterministic (lowest tip hash in internal byte order); re-rooted trees
//!   clear their parent link; and calling `best` on an invalid tree returns
//!   `Kind::Bug` instead of panicking.

use std::collections::{BTreeMap, BTreeSet};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_standalone::{BigInt, Sign, calc_work};
use dcroxide_wire::{BlockHeader, MsgTx};
use purse_errors::{AnyError, Kind, Op, e};

/// Read-only main-chain view needed by [`SidechainForest::evaluate_best_chain`]
/// (the subset of `purse_udb::TxStore` read by `Wallet.EvaluateBestChain`).
pub trait MainChainSource {
    /// Current main-chain tip `(hash, height)`.
    fn main_chain_tip(&self) -> Result<(Hash, i32), AnyError>;

    /// Whether `hash` is currently recorded in the wallet's main chain.
    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError>;

    /// Stored header for `hash`.
    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError>;
}

/// A block node managed by a [`SidechainForest`] (dcrwallet `wallet.BlockNode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockNode {
    /// Block header.
    pub header: BlockHeader,
    /// Block hash, always equal to `header.block_hash()` (OQ12 item 2).
    pub hash: Hash,
    /// Optional version-2 committed filter for this block.
    pub filter_v2: Option<FilterV2>,
    /// Relevant wallet transactions in this block: `None` if unscanned,
    /// `Some(vec![])` if scanned with no relevant transactions (OQ9 (a)).
    pub relevant_txs: Option<Vec<MsgTx>>,
    parent: Option<Hash>,
    work_sum: BigInt,
    invalid: bool,
}

impl BlockNode {
    /// Create a block node for a [`SidechainForest`], computing its hash from
    /// `header.block_hash()` (OQ12 item 2, QK-0228).
    pub fn new(
        header: BlockHeader,
        filter_v2: Option<FilterV2>,
        relevant_txs: Option<Vec<MsgTx>>,
    ) -> Self {
        let hash = header.block_hash();
        Self::from_verified_hash(header, hash, filter_v2, relevant_txs)
    }

    /// Create a block node whose block hash has already been verified against
    /// `header.block_hash()`.
    pub fn from_verified_hash(
        header: BlockHeader,
        hash: Hash,
        filter_v2: Option<FilterV2>,
        relevant_txs: Option<Vec<MsgTx>>,
    ) -> Self {
        debug_assert_eq!(hash, header.block_hash());
        Self {
            header,
            hash,
            filter_v2,
            relevant_txs,
            parent: None,
            work_sum: BigInt::from(0u8),
            invalid: false,
        }
    }

    /// Mark this block node invalid due to a checkpoint or consensus failure
    /// (dcrwallet `BlockNode.BadCheckpoint`).
    ///
    /// Invalid blocks stay in the forest so their descendants also inherit the
    /// invalid mark, and are never returned as a best chain.
    pub fn bad_checkpoint(&mut self) {
        self.invalid = true;
    }

    /// Return whether this node is marked invalid.
    pub const fn is_invalid(&self) -> bool {
        self.invalid
    }

    /// Cumulative work from this node's tree root through this node.
    pub fn work_sum(&self) -> &BigInt {
        &self.work_sum
    }
}

/// A rooted tree of blocks not currently in the wallet's main chain
/// (dcrwallet `sidechainRootedTree`).
#[derive(Clone, Debug)]
pub struct SidechainRootedTree {
    root: BlockNode,
    children: BTreeMap<Hash, BlockNode>,
    tips: BTreeSet<Hash>,
    best_chain: Option<Vec<Hash>>,
}

impl SidechainRootedTree {
    /// Create a new rooted tree with `root` as its root block.
    pub fn new(mut root: BlockNode) -> Self {
        root.parent = None;
        root.work_sum = calc_work(root.header.bits);
        Self {
            root,
            children: BTreeMap::new(),
            tips: BTreeSet::new(),
            best_chain: None,
        }
    }

    /// The tree's root node.
    pub fn root(&self) -> &BlockNode {
        &self.root
    }

    /// All non-root descendant nodes keyed by block hash.
    pub fn children(&self) -> &BTreeMap<Hash, BlockNode> {
        &self.children
    }

    /// Block hashes of all current non-root tips in this tree.
    pub fn tips(&self) -> &BTreeSet<Hash> {
        &self.tips
    }

    /// Return whether `n` (or a node with the same hash) is already in this
    /// tree. If so and the existing node lacks `filter_v2` while `n` has one,
    /// copy `n.filter_v2` onto the existing node (matching `sidechains.go:97-99`).
    pub fn duplicate_node(&mut self, n: &BlockNode) -> bool {
        let existing = if self.root.hash == n.hash {
            Some(&mut self.root)
        } else {
            self.children.get_mut(&n.hash)
        };
        if let Some(old) = existing {
            if old.filter_v2.is_none()
                && let Some(filter) = &n.filter_v2
            {
                old.filter_v2 = Some(filter.clone());
            }
            return true;
        }
        false
    }

    /// Return whether `n` can attach directly onto `root` or an existing child.
    fn can_attach(&self, n: &BlockNode) -> bool {
        if self.root.hash == n.header.prev_block
            && Some(n.header.height) == self.root.header.height.checked_add(1)
        {
            return true;
        }
        self.children
            .get(&n.header.prev_block)
            .is_some_and(|parent| Some(n.header.height) == parent.header.height.checked_add(1))
    }

    /// Attach `n` as a direct child of `root` or of an existing node in
    /// `children` if its `prev_block` and `height == parent.height + 1` match.
    ///
    /// Caller must ensure `n` is not already in the tree.
    pub fn maybe_attach_node(&mut self, mut n: BlockNode) -> bool {
        if self.root.hash == n.header.prev_block
            && Some(n.header.height) == self.root.header.height.checked_add(1)
        {
            n.parent = Some(self.root.hash);
            n.invalid = n.invalid || self.root.invalid;
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt addition cannot overflow"
            )]
            {
                n.work_sum = &self.root.work_sum + calc_work(n.header.bits);
            }
            let hash = n.hash;
            self.children.insert(hash, n);
            self.tips.insert(hash);
            self.best_chain = None;
            return true;
        }
        if let Some(parent) = self.children.get(&n.header.prev_block)
            && Some(n.header.height) == parent.header.height.checked_add(1)
        {
            let parent_hash = parent.hash;
            let parent_invalid = parent.invalid;
            let parent_work = parent.work_sum.clone();
            n.parent = Some(parent_hash);
            n.invalid = n.invalid || parent_invalid;
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt addition cannot overflow"
            )]
            {
                n.work_sum = parent_work + calc_work(n.header.bits);
            }
            let hash = n.hash;
            self.children.insert(hash, n);
            self.tips.remove(&parent_hash);
            self.tips.insert(hash);
            self.best_chain = None;
            return true;
        }
        false
    }

    /// Remove `chain` (whose first node is this tree's root) and return any
    /// remaining subtrees as new [`SidechainRootedTree`]s, ordered
    /// deterministically by root hash (dcrwallet `sidechainRootedTree.pruneChain`,
    /// ADR-0012 Rule 3(a)).
    pub fn prune_chain(&mut self, chain: &[BlockNode]) -> Vec<SidechainRootedTree> {
        for n in chain {
            self.children.remove(&n.hash);
            self.tips.remove(&n.hash);
        }
        self.best_chain = None;

        if self.tips.is_empty() {
            return Vec::new();
        }

        let remaining_tips: Vec<Hash> = self.tips.iter().copied().collect();
        // Pass 1: discover each surviving subtree root and the non-root nodes
        // reachable from `remaining_tips` before mutating `self.children`.
        let mut root_paths: BTreeMap<Hash, (Vec<Hash>, Vec<Hash>)> = BTreeMap::new();
        let mut claimed: BTreeSet<Hash> = BTreeSet::new();

        for tip_hash in remaining_tips {
            let mut root_hash = tip_hash;
            while let Some(parent_hash) = self.children.get(&root_hash).and_then(|n| n.parent) {
                if self.children.contains_key(&parent_hash) {
                    root_hash = parent_hash;
                } else {
                    break;
                }
            }

            let (descendants, tips_list) = root_paths.entry(root_hash).or_default();
            if tip_hash != root_hash {
                tips_list.push(tip_hash);
            }

            let mut path: Vec<Hash> = Vec::new();
            let mut cur_hash = tip_hash;
            while cur_hash != root_hash && !claimed.contains(&cur_hash) {
                claimed.insert(cur_hash);
                path.push(cur_hash);
                match self.children.get(&cur_hash).and_then(|n| n.parent) {
                    Some(p) => cur_hash = p,
                    None => break,
                }
            }
            descendants.extend(path.into_iter().rev());
        }

        // Fast path: a single surviving subtree that owns every remaining node
        // in `self.children` (the steady-state initial-sync pipeline case).
        // Update `work_sum` and `invalid` in place and move `self.children`
        // directly instead of removing and re-inserting thousands of nodes.
        if root_paths.len() == 1 {
            let (root_hash, (descendants, tips_list)) =
                root_paths.into_iter().next().expect("single root path");
            let Some(mut root_node) = self.children.remove(&root_hash) else {
                return Vec::new();
            };
            let old_root_work = root_node.work_sum.clone();
            root_node.parent = None;
            root_node.work_sum = calc_work(root_node.header.bits);
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt subtraction cannot overflow"
            )]
            let work_delta = old_root_work - &root_node.work_sum;
            let root_invalid = root_node.invalid;
            if self.children.len() == descendants.len() {
                for node in self.children.values_mut() {
                    #[allow(
                        clippy::arithmetic_side_effects,
                        reason = "BigInt subtraction cannot overflow"
                    )]
                    {
                        node.work_sum -= &work_delta;
                    }
                    node.invalid = node.invalid || root_invalid;
                }
                return vec![SidechainRootedTree {
                    root: root_node,
                    children: std::mem::take(&mut self.children),
                    tips: tips_list.into_iter().collect(),
                    best_chain: None,
                }];
            }
            let mut nt = SidechainRootedTree {
                root: root_node,
                children: BTreeMap::new(),
                tips: tips_list.into_iter().collect(),
                best_chain: None,
            };
            for desc_hash in descendants {
                if let Some(mut node) = self.children.remove(&desc_hash) {
                    #[allow(
                        clippy::arithmetic_side_effects,
                        reason = "BigInt subtraction cannot overflow"
                    )]
                    {
                        node.work_sum -= &work_delta;
                    }
                    node.invalid = node.invalid || root_invalid;
                    nt.children.insert(desc_hash, node);
                }
            }
            return vec![nt];
        }

        // Pass 2: move nodes out of `self.children` without cloning `BlockNode`
        // or recomputing 256-bit `calc_work` divisions on every descendant.
        let mut out = Vec::with_capacity(root_paths.len());
        for (root_hash, (descendants, tips_list)) in root_paths {
            let Some(root_node) = self.children.remove(&root_hash) else {
                continue;
            };
            let old_root_work = root_node.work_sum.clone();
            let mut nt = SidechainRootedTree::new(root_node);
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt subtraction cannot overflow"
            )]
            let work_delta = old_root_work - &nt.root.work_sum;

            for desc_hash in descendants {
                if let Some(mut node) = self.children.remove(&desc_hash) {
                    #[allow(
                        clippy::arithmetic_side_effects,
                        reason = "BigInt subtraction cannot overflow"
                    )]
                    {
                        node.work_sum -= &work_delta;
                    }
                    node.invalid = node.invalid || nt.root.invalid;
                    nt.children.insert(desc_hash, node);
                }
            }
            for tip_hash in tips_list {
                nt.tips.insert(tip_hash);
            }
            out.push(nt);
        }

        out
    }

    /// Return the best valid chain in this tree (root to best tip, ascending
    /// height) and its cumulative work (dcrwallet `sidechainRootedTree.best`).
    ///
    /// Equal-work ties are broken deterministically by lowest tip hash in
    /// internal byte order (ADR-0012 Rule 3(a), QK-0238). Calling `best` on a
    /// tree whose root is invalid returns `Kind::Bug` instead of panicking
    /// (ADR-0012 Rule 2).
    pub fn best(&mut self) -> Result<(Vec<BlockNode>, BigInt), AnyError> {
        if self.root.invalid {
            return Err(e!(Kind::Bug, "no best chain for invalid sidechain tree").into());
        }

        if let Some(cached) = &self.best_chain {
            let chain = self.materialize_chain(cached)?;
            let work = chain
                .last()
                .map(|n| n.work_sum.clone())
                .unwrap_or_else(|| self.root.work_sum.clone());
            return Ok((chain, work));
        }

        // `self.tips` is a `BTreeSet<Hash>`, so iterating in ascending order
        // and updating only on strictly greater `work_sum` deterministically
        // selects the lowest internal-byte tip hash on equal work.
        let mut best_tip: Option<(Hash, &BigInt)> = None;
        for tip_hash in &self.tips {
            let Some(node) = self.children.get(tip_hash) else {
                continue;
            };
            if node.invalid {
                continue;
            }
            if best_tip.is_none_or(|(_, best_work)| *best_work < node.work_sum) {
                best_tip = Some((*tip_hash, &node.work_sum));
            }
        }

        let Some((best_hash, best_work_ref)) = best_tip else {
            self.best_chain = Some(vec![self.root.hash]);
            return Ok((vec![self.root.clone()], self.root.work_sum.clone()));
        };
        let best_work = best_work_ref.clone();

        let mut hashes = Vec::new();
        let mut cur = best_hash;
        loop {
            hashes.push(cur);
            if cur == self.root.hash {
                break;
            }
            let Some(parent) = self.children.get(&cur).and_then(|n| n.parent) else {
                return Err(e!(Kind::Bug, "broken parent link in sidechain tree").into());
            };
            cur = parent;
        }
        hashes.reverse();

        let chain = self.materialize_chain(&hashes)?;
        self.best_chain = Some(hashes);
        Ok((chain, best_work))
    }

    fn materialize_chain(&self, hashes: &[Hash]) -> Result<Vec<BlockNode>, AnyError> {
        let mut chain = Vec::with_capacity(hashes.len());
        for h in hashes {
            if *h == self.root.hash {
                chain.push(self.root.clone());
            } else if let Some(n) = self.children.get(h) {
                chain.push(n.clone());
            } else {
                return Err(e!(Kind::Bug, "missing node in sidechain tree").into());
            }
        }
        Ok(chain)
    }
}

/// Forest of disjoint sidechain and orphan block trees (dcrwallet
/// `wallet.SidechainForest`).
#[derive(Clone, Debug, Default)]
pub struct SidechainForest {
    trees: Vec<SidechainRootedTree>,
}

impl SidechainForest {
    /// Create an empty sidechain forest.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the current rooted trees in the forest.
    pub fn trees(&self) -> &[SidechainRootedTree] {
        &self.trees
    }

    /// Add `n` to the forest, extending an existing tree or starting a new
    /// tree, and re-rooting any existing orphan trees whose root references
    /// `n` as its parent (dcrwallet `SidechainForest.AddBlockNode`).
    ///
    /// Returns `true` iff `n` was not already present in the forest.
    pub fn add_block_node(&mut self, n: BlockNode) -> bool {
        let added_hash = n.hash;
        let added_height = n.header.height;
        let mut target_idx: Option<usize> = None;

        for (i, t) in self.trees.iter_mut().enumerate() {
            if t.duplicate_node(&n) {
                return false;
            }
            if target_idx.is_none() && t.can_attach(&n) {
                target_idx = Some(i);
            }
        }

        let mut target_idx = match target_idx {
            Some(i) => {
                let attached = self.trees[i].maybe_attach_node(n);
                debug_assert!(attached, "can_attach guaranteed attachment");
                i
            }
            None => {
                self.trees.push(SidechainRootedTree::new(n));
                self.trees.len().saturating_sub(1)
            }
        };

        // Re-root any orphan trees whose root's parent is `added_hash` and
        // whose height immediately follows `added_height` (ADR-0012 Rule 2 /
        // QK-0238: avoid debug panic or dropping height-mismatched orphans).
        let expected_child_height = added_height.checked_add(1);
        let mut i = 0;
        while i < self.trees.len() {
            if i == target_idx
                || self.trees[i].root.header.prev_block != added_hash
                || Some(self.trees[i].root.header.height) != expected_child_height
            {
                i = i.saturating_add(1);
                continue;
            }

            let orphan = self.trees.swap_remove(i);
            if target_idx == self.trees.len() {
                // `swap_remove` moved `target_idx` from the last slot to `i`.
                target_idx = i;
            }

            let mut nodes = Vec::with_capacity(orphan.children.len().saturating_add(1));
            nodes.push(orphan.root);
            nodes.extend(orphan.children.into_values());
            nodes.sort_by_key(|node| (node.header.height, node.hash));

            let target = &mut self.trees[target_idx];
            for node in nodes {
                if !target.duplicate_node(&node) {
                    let attached = target.maybe_attach_node(node);
                    debug_assert!(attached, "sidechain forest internal consistency error");
                }
            }
        }

        true
    }

    /// Remove all sidechains from the forest (dcrwallet
    /// `SidechainForest.PruneAll`).
    pub fn prune_all(&mut self) {
        self.trees.clear();
    }

    /// Remove any sidechain trees whose root height is more than
    /// `params.coinbase_maturity` blocks behind `main_chain_height`
    /// (dcrwallet `SidechainForest.Prune`).
    pub fn prune(&mut self, main_chain_height: i32, params: &Params) {
        let prune_depth = i32::from(params.coinbase_maturity);
        let mut i = 0;
        while i < self.trees.len() {
            let root_height = self.trees[i].root.header.height as i32;
            if root_height.wrapping_add(prune_depth) < main_chain_height {
                self.trees.swap_remove(i);
            } else {
                i = i.saturating_add(1);
            }
        }
    }

    /// Remove `chain` from the tree whose root matches `chain[0]` and insert
    /// any remaining subtrees back into the forest (dcrwallet
    /// `SidechainForest.PruneChain`).
    pub fn prune_chain(&mut self, chain: &[BlockNode]) {
        let Some(first) = chain.first() else {
            return;
        };
        let Some(pos) = self.trees.iter().position(|t| t.root.hash == first.hash) else {
            return;
        };
        let mut tree = self.trees.swap_remove(pos);
        let new_trees = tree.prune_chain(chain);
        self.trees.extend(new_trees);
    }

    /// Return whether `block_hash` exists anywhere in the forest (dcrwallet
    /// `SidechainForest.HasSideChainBlock`).
    pub fn has_side_chain_block(&self, block_hash: &Hash) -> bool {
        self.trees
            .iter()
            .any(|t| t.root.hash == *block_hash || t.children.contains_key(block_hash))
    }

    /// Return the full sidechain starting at an existing forest root and
    /// ending with `new_blocks` (dcrwallet `SidechainForest.FullSideChain`).
    pub fn full_side_chain(&self, new_blocks: &[BlockNode]) -> Result<Vec<BlockNode>, AnyError> {
        const OP: Op = Op::new("wallet.EvaluateBestChain");

        let Some(first) = new_blocks.first() else {
            return Ok(Vec::new());
        };
        let want_parent = first.header.prev_block;

        for tree in &self.trees {
            if want_parent == tree.root.hash {
                let mut res = Vec::with_capacity(new_blocks.len().saturating_add(1));
                res.push(tree.root.clone());
                res.extend_from_slice(new_blocks);
                return Ok(res);
            }

            let Some(mut parent) = tree.children.get(&want_parent) else {
                continue;
            };

            if parent.header.height <= tree.root.header.height {
                return Err(e!(OP, "broken assumption of height > parent.Height").into());
            }

            let prefix_len = parent
                .header
                .height
                .wrapping_sub(tree.root.header.height)
                .wrapping_add(1) as usize;
            let mut prefix = Vec::with_capacity(prefix_len);
            for _ in 0..prefix_len {
                prefix.push(parent.clone());
                if parent.hash == tree.root.hash {
                    break;
                }
                let Some(next_hash) = parent.parent else {
                    return Err(e!(
                        OP,
                        "broken assumption about connectedness of sidechain nodes"
                    )
                    .into());
                };
                if next_hash == tree.root.hash {
                    parent = &tree.root;
                } else if let Some(next_node) = tree.children.get(&next_hash) {
                    parent = next_node;
                } else {
                    return Err(e!(
                        OP,
                        "broken assumption about connectedness of sidechain nodes"
                    )
                    .into());
                }
            }
            if prefix.len() != prefix_len {
                return Err(e!(
                    OP,
                    "broken assumption about connectedness of sidechain nodes"
                )
                .into());
            }
            prefix.reverse();
            prefix.extend_from_slice(new_blocks);
            return Ok(prefix);
        }

        Ok(new_blocks.to_vec())
    }

    /// Evaluate the forest against the current main chain and return the best
    /// sidechain that has strictly more cumulative work than the current main
    /// chain, or an empty `Vec` if no sidechain beats the main chain
    /// (dcrwallet `Wallet.EvaluateBestChain`).
    ///
    /// If multiple trees tie for the greatest strictly positive net work, ties
    /// are broken deterministically by lowest tip hash in internal byte order
    /// (ADR-0012 Rule 3(a), QK-0238).
    pub fn evaluate_best_chain(
        &mut self,
        source: &dyn MainChainSource,
    ) -> Result<Vec<BlockNode>, AnyError> {
        const OP: Op = Op::new("wallet.EvaluateBestChain");

        let (tip_hash, _) = source.main_chain_tip().map_err(|err| e!(OP, err))?;
        let tip_header = source.block_header(&tip_hash).map_err(|err| e!(OP, err))?;

        let mut work_diff = BigInt::from(0u8);
        let mut new_best: Option<(Vec<BlockNode>, Hash)> = None;

        for t in &mut self.trees {
            if t.root.invalid {
                continue;
            }
            let fork = t.root.header.prev_block;
            let in_main = source
                .block_in_main_chain(&fork)
                .map_err(|err| e!(OP, err))?;
            if !in_main {
                continue;
            }

            let (chain, chain_work) = t.best().map_err(|err| e!(OP, err))?;
            let mut work = BigInt::from(0u8);
            let mut hash = tip_hash;
            let mut header = tip_header;
            while hash != fork {
                #[allow(
                    clippy::arithmetic_side_effects,
                    reason = "BigInt subtraction cannot overflow"
                )]
                {
                    work -= calc_work(header.bits);
                }
                let prev = header.prev_block;
                header = source.block_header(&prev).map_err(|err| e!(OP, err))?;
                hash = prev;
            }
            #[allow(
                clippy::arithmetic_side_effects,
                reason = "BigInt addition cannot overflow"
            )]
            {
                work += chain_work;
            }

            let Some(tip_node_hash) = chain.last().map(|n| n.hash) else {
                continue;
            };
            let beats = work > work_diff
                || (work == work_diff
                    && work.sign() == Sign::Plus
                    && new_best
                        .as_ref()
                        .is_some_and(|(_, cur_tip)| tip_node_hash < *cur_tip));
            if beats {
                work_diff = work;
                new_best = Some((chain, tip_node_hash));
            }
        }

        Ok(new_best.map(|(c, _)| c).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_block_node_keeps_height_mismatched_orphan_without_panicking() {
        let (mut parent_hdr, _) = BlockHeader::from_bytes(&[0u8; 180]).expect("zero header");
        parent_hdr.height = 10;
        let parent = BlockNode::new(parent_hdr, None, None);

        let (mut bad_orphan_hdr, _) = BlockHeader::from_bytes(&[0u8; 180]).expect("zero header");
        bad_orphan_hdr.prev_block = parent.hash;
        bad_orphan_hdr.height = 99; // does not match parent.height + 1
        let bad_orphan = BlockNode::new(bad_orphan_hdr, None, None);

        let mut forest = SidechainForest::new();
        assert!(forest.add_block_node(bad_orphan));
        // Previously triggered `debug_assert!(attached)` in debug builds and
        // silently dropped the orphan tree in release builds.
        assert!(forest.add_block_node(parent));
        assert_eq!(forest.trees().len(), 2);
    }
}
