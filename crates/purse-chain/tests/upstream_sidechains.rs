// Copyright (c) 2024 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Upstream `wallet/sidechains_test.go` (`TestPruneChainFromSRT`) ported
//! verbatim, plus targeted tests for `SidechainForest` (orphan re-rooting,
//! duplicate filter transfer, pruning, `full_side_chain`, deterministic
//! equal-work tie-breaking per Rule 3(a), invalid-root `Kind::Bug` per Rule 2,
//! `BlockNode::new` hash recomputation per OQ12 item 2, and `Option<Vec<MsgTx>>`
//! scanned-empty vs unscanned per OQ9 (a)).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small heights and counts"
)]

use std::collections::BTreeMap;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD};
use purse_chain::{BlockNode, MainChainSource, SidechainForest, SidechainRootedTree};
use purse_errors::{AnyError, Kind, e};
use purse_testutil::SplitMix64;

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header decodes")
        .0
}

fn gen_test_block_nodes(
    rng: &mut SplitMix64,
    parent: Option<&BlockNode>,
    nb: usize,
) -> Vec<BlockNode> {
    let mut res = Vec::with_capacity(nb);
    let start_height = parent.map_or(1u32, |p| p.header.height + 1);
    let mut prev_hash = parent.map_or(Hash::ZERO, |p| p.hash);

    for height in (start_height..).take(nb) {
        let mut h = zero_header();
        h.height = height;
        h.prev_block = prev_hash;
        h.bits = 0x207f_ffff;
        rng.fill(&mut h.extra_data);
        let node = BlockNode::new(h, None, None);
        prev_hash = node.hash;
        res.push(node);
    }
    res
}

fn assert_srt(
    srt: &SidechainRootedTree,
    root: &BlockNode,
    nodes: &[BlockNode],
    tips: &[BlockNode],
) {
    assert_eq!(srt.children().len(), nodes.len(), "wrong nb of children");
    assert_eq!(srt.tips().len(), tips.len(), "wrong nb of tips");
    assert_eq!(srt.root().hash, root.hash, "wrong root");
    for want in nodes {
        let got = srt
            .children()
            .get(&want.hash)
            .expect("srt missing expected child");
        assert_eq!(got.hash, want.hash);
    }
    for want in tips {
        assert!(srt.tips().contains(&want.hash), "srt missing expected tip");
    }
}

/// Port of upstream `TestPruneChainFromSRT` (`wallet/sidechains_test.go:43-140`).
#[test]
fn test_prune_chain_from_srt() {
    let mut rng = SplitMix64::for_label("TestPruneChainFromSRT", 0);

    // Tree:
    //   a -> b0 -> c0 -> d0 -> e0
    //    \-> b1 -> c1 -> d1 -> e1
    //    \-> b2 -> c2 -> d2 -> e2
    //                \-> d3 -> e3
    let chain0 = gen_test_block_nodes(&mut rng, None, 5);
    let chain1 = gen_test_block_nodes(&mut rng, Some(&chain0[0]), 4);
    let chain2 = gen_test_block_nodes(&mut rng, Some(&chain0[0]), 4);
    let chain3 = gen_test_block_nodes(&mut rng, Some(&chain2[1]), 2);

    let mut srt = SidechainRootedTree::new(chain0[0].clone());
    for (i, c) in [&chain0[1..], &chain1[..], &chain2[..], &chain3[..]]
        .iter()
        .enumerate()
    {
        for (j, n) in c.iter().enumerate() {
            assert!(
                srt.maybe_attach_node(n.clone()),
                "node {i}/{j} was not attached"
            );
        }
    }

    // Prune chain0 -> chain1 and chain2 become new rooted trees; chain3 stays
    // a tip in chain2's tree.
    let mut prune1 = srt.prune_chain(&chain0);
    assert_eq!(prune1.len(), 2);
    // Deterministic ordering by root hash (Rule 3(a)):
    assert!(prune1[0].root().hash < prune1[1].root().hash);
    if prune1[0].root().hash != chain1[0].hash {
        prune1.swap(0, 1);
    }

    let mut chain2_and_3 = chain2[1..].to_vec();
    chain2_and_3.extend_from_slice(&chain3);
    assert_srt(
        &prune1[0],
        &chain1[0],
        &chain1[1..],
        &[chain1.last().unwrap().clone()],
    );
    assert_srt(
        &prune1[1],
        &chain2[0],
        &chain2_and_3,
        &[
            chain2.last().unwrap().clone(),
            chain3.last().unwrap().clone(),
        ],
    );

    // Prune chain1[:2] -> d1 -> e1 remains.
    let mut prune2 = prune1[0].prune_chain(&chain1[..2]);
    assert_eq!(prune2.len(), 1);
    assert_srt(
        &prune2[0],
        &chain1[2],
        &chain1[3..],
        &[chain1.last().unwrap().clone()],
    );

    // Prune remainder -> empty.
    let prune3 = prune2[0].prune_chain(&chain1[2..]);
    assert!(prune3.is_empty());
}

#[test]
fn forest_reroot_orphans_duplicate_filter_and_prune() {
    let mut rng = SplitMix64::for_label("forest_ops", 1);
    let chain = gen_test_block_nodes(&mut rng, None, 4);

    let mut forest = SidechainForest::new();
    // Insert child and grandchild first (orphan tree), then parent, then root.
    assert!(forest.add_block_node(chain[2].clone()));
    assert!(forest.add_block_node(chain[3].clone()));
    assert_eq!(forest.trees().len(), 1);

    assert!(forest.add_block_node(chain[1].clone()));
    assert_eq!(forest.trees().len(), 1);
    assert_eq!(forest.trees()[0].root().hash, chain[1].hash);

    assert!(forest.add_block_node(chain[0].clone()));
    assert_eq!(forest.trees().len(), 1);
    assert_eq!(forest.trees()[0].root().hash, chain[0].hash);
    for n in &chain {
        assert!(forest.has_side_chain_block(&n.hash));
    }

    // Duplicate insertion returns false and copies missing filter_v2 onto old node.
    let filter = FilterV2::new(19, 784_931, [0u8; 16], &[b"abc"]).expect("filter");
    let mut dup = chain[2].clone();
    dup.filter_v2 = Some(filter.clone());
    assert!(!forest.add_block_node(dup));
    assert_eq!(
        forest.trees()[0]
            .children()
            .get(&chain[2].hash)
            .unwrap()
            .filter_v2,
        Some(filter)
    );

    // FullSideChain resolves prefix from existing forest root.
    let ext = gen_test_block_nodes(&mut rng, Some(&chain[3]), 2);
    let full = forest.full_side_chain(&ext).expect("full_side_chain");
    assert_eq!(full.len(), 6);
    assert_eq!(full[0].hash, chain[0].hash);
    assert_eq!(full[5].hash, ext[1].hash);

    // Prune behind coinbase maturity drops old root.
    let params = simnet_params();
    forest.prune(1 + i32::from(params.coinbase_maturity), &params);
    assert_eq!(forest.trees().len(), 1);
    forest.prune(2 + i32::from(params.coinbase_maturity), &params);
    assert!(forest.trees().is_empty());
}

#[test]
fn best_equal_work_tiebreak_and_invalid_root_is_bug_error() {
    let mut rng = SplitMix64::for_label("best_ties", 2);
    let root = gen_test_block_nodes(&mut rng, None, 1).pop().unwrap();
    let branch_a = gen_test_block_nodes(&mut rng, Some(&root), 2);
    let branch_b = gen_test_block_nodes(&mut rng, Some(&root), 2);

    // Regardless of insertion order, equal work picks the lowest tip hash in
    // internal byte order (Rule 3(a), QK-0238).
    let expected_tip = std::cmp::min(branch_a[1].hash, branch_b[1].hash);

    let mut t1 = SidechainRootedTree::new(root.clone());
    for n in branch_a.iter().chain(branch_b.iter()) {
        assert!(t1.maybe_attach_node(n.clone()));
    }
    let (best1, _) = t1.best().expect("best1");
    assert_eq!(best1.last().unwrap().hash, expected_tip);

    let mut t2 = SidechainRootedTree::new(root.clone());
    for n in branch_b.iter().chain(branch_a.iter()) {
        assert!(t2.maybe_attach_node(n.clone()));
    }
    let (best2, _) = t2.best().expect("best2");
    assert_eq!(best2.last().unwrap().hash, expected_tip);

    // Invalid root returns Kind::Bug instead of panicking (Rule 2).
    let mut bad_root = root;
    bad_root.bad_checkpoint();
    let mut bad_tree = SidechainRootedTree::new(bad_root);
    let err = bad_tree.best().expect_err("invalid root must error");
    assert!(err.is_kind(Kind::Bug));
}

#[test]
fn block_node_recomputes_hash_and_distinguishes_scanned_empty() {
    let mut h = zero_header();
    h.height = 7;
    h.nonce = 99;
    let unscanned = BlockNode::new(h, None, None);
    let scanned_empty = BlockNode::new(h, None, Some(Vec::new()));
    assert_eq!(unscanned.hash, h.block_hash());
    assert!(unscanned.relevant_txs.is_none());
    assert_eq!(scanned_empty.relevant_txs.as_deref(), Some(&[][..]));
}

struct MemMainChain {
    headers: BTreeMap<Hash, BlockHeader>,
    tip: (Hash, i32),
}

impl MainChainSource for MemMainChain {
    fn main_chain_tip(&self) -> Result<(Hash, i32), AnyError> {
        Ok(self.tip)
    }

    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError> {
        Ok(self.headers.contains_key(hash))
    }

    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError> {
        self.headers
            .get(hash)
            .copied()
            .ok_or_else(|| e!(Kind::NotExist, "header not found").into())
    }
}

#[test]
fn evaluate_best_chain_reorg_and_equal_work() {
    let mut rng = SplitMix64::for_label("eval_best", 3);
    let main = gen_test_block_nodes(&mut rng, None, 3);
    let mut headers = BTreeMap::new();
    for n in &main {
        headers.insert(n.hash, n.header);
    }
    let src = MemMainChain {
        headers,
        tip: (main[2].hash, main[2].header.height as i32),
    };

    // Equal work sidechain off main[0] (2 blocks vs 2 blocks) -> no reorg.
    let fork_eq = gen_test_block_nodes(&mut rng, Some(&main[0]), 2);
    let mut forest = SidechainForest::new();
    for n in &fork_eq {
        forest.add_block_node(n.clone());
    }
    let best = forest.evaluate_best_chain(&src).expect("eval");
    assert!(best.is_empty());

    // Extending fork by 1 block (3 > 2 blocks of equal bits) -> reorg chosen.
    let fork_ext = gen_test_block_nodes(&mut rng, Some(&fork_eq[1]), 1);
    forest.add_block_node(fork_ext[0].clone());
    let best = forest.evaluate_best_chain(&src).expect("eval");
    assert_eq!(best.len(), 3);
    assert_eq!(best[2].hash, fork_ext[0].hash);
}
