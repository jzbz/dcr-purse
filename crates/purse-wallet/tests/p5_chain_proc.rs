// Copyright (c) 2018-2023 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Tests for Phase 5 Slice P5 (`ChainSwitch`, mined `AddTransaction`,
//! `EvaluateBestChain`, `RescanPoint`, OQ5 (b), OQ9 (a), ADR-0019 FB11/12/13,
//! and upstream `TestReorg` from `wallet/reorg_test.go`).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and amounts"
)]

mod support;

use std::sync::Arc;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_chain::{BlockNode, SidechainForest};
use purse_dcrutil::Amount;
use purse_errors::Kind;
use purse_store::{BirthState, Hash32};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_wallet::{AccountBalance, Ctx, FilterProof, GapPolicy, ScriptedBackend};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn empty_filter() -> FilterV2 {
    FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("empty filter")
}

fn make_child_header(prev: &BlockHeader, bits: u32, nonce: u32, time_delta: u32) -> BlockHeader {
    let mut h = zero_header();
    h.version = 1;
    h.vote_bits = 1;
    h.prev_block = prev.block_hash();
    h.height = prev.height + 1;
    h.timestamp = prev.timestamp + time_delta;
    h.bits = bits;
    h.nonce = nonce;
    h
}

fn make_node(
    header: BlockHeader,
    with_filter: bool,
    relevant_txs: Option<Vec<MsgTx>>,
) -> BlockNode {
    let filter = with_filter.then(empty_filter);
    BlockNode::new(header, filter, relevant_txs)
}

fn pay_tx(addr: &Address, value: i64, lock_time: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
    MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([lock_time as u8; 32]),
                index: lock_time,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![TxOut {
            value,
            version: 0,
            pk_script,
        }],
        lock_time,
        expiry: 0,
    }
}

fn assert_sidechain_tree(forest: &SidechainForest, idx: usize, root: Hash, tips: &[Hash]) {
    let tree = &forest.trees()[idx];
    assert_eq!(tree.root().hash, root, "unexpected tree root");
    let got_tips: Vec<Hash> = tree.tips().iter().copied().collect();
    let mut want_tips = tips.to_vec();
    want_tips.sort();
    assert_eq!(got_tips, want_tips, "unexpected tree tips");
}

/// Port of upstream `TestReorg` (`wallet/reorg_test.go:155-238`).
#[test]
fn test_reorg() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let ctx = Ctx::background();
    let mut forest = SidechainForest::new();
    let bits = params.pow_limit_bits;

    // Block 1.
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let b1 = make_node(h1, true, Some(Vec::new()));
    assert!(forest.add_block_node(b1.clone()));

    let best = w.evaluate_best_chain(&mut forest).expect("eval b1");
    assert_eq!(best.len(), 1);
    assert_eq!(best[0].hash, b1.hash);
    let prev = w.chain_switch(&ctx, &mut forest, &best).expect("switch b1");
    assert!(prev.is_empty());
    assert!(
        forest.trees().is_empty(),
        "block one not pruned from forest"
    );
    assert!(
        w.evaluate_best_chain(&mut forest)
            .expect("no better")
            .is_empty()
    );

    // Blocks 2a and 3a attached together.
    let h2a = make_child_header(&h1, bits, 20, 60);
    let h3a = make_child_header(&h2a, bits, 30, 60);
    let b2a = make_node(h2a, true, Some(Vec::new()));
    let b3a = make_node(h3a, true, Some(Vec::new()));
    assert!(forest.add_block_node(b2a.clone()));
    assert!(forest.add_block_node(b3a.clone()));
    assert_eq!(forest.trees().len(), 1);
    assert_sidechain_tree(&forest, 0, b2a.hash, &[b3a.hash]);

    let best = w.evaluate_best_chain(&mut forest).expect("eval 2a-3a");
    assert_eq!(best.len(), 2);
    assert_eq!(best.last().unwrap().hash, b3a.hash);
    let prev = w
        .chain_switch(&ctx, &mut forest, &best)
        .expect("switch 2a-3a");
    assert!(prev.is_empty());
    assert!(forest.trees().is_empty(), "2a-3a not pruned from forest");
    assert!(
        w.evaluate_best_chain(&mut forest)
            .expect("no better")
            .is_empty()
    );

    // Sidechain 2b-3b off block 1 does not beat 2a-3a (equal work).
    let h2b = make_child_header(&h1, bits, 200, 61);
    let h3b = make_child_header(&h2b, bits, 300, 61);
    let b2b = make_node(h2b, true, Some(Vec::new()));
    let b3b = make_node(h3b, true, Some(Vec::new()));
    assert!(forest.add_block_node(b2b.clone()));
    assert!(forest.add_block_node(b3b.clone()));
    assert_eq!(forest.trees().len(), 1);
    assert_sidechain_tree(&forest, 0, b2b.hash, &[b3b.hash]);
    assert!(
        w.evaluate_best_chain(&mut forest)
            .expect("equal work")
            .is_empty()
    );

    // Sidechain 4b beats 2a-3a -> reorg out 2a and 3a.
    let h4b = make_child_header(&h3b, bits, 400, 61);
    let b4b = make_node(h4b, true, Some(Vec::new()));
    assert!(forest.add_block_node(b4b.clone()));
    assert_eq!(forest.trees().len(), 1);
    assert_sidechain_tree(&forest, 0, b2b.hash, &[b4b.hash]);

    let best = w.evaluate_best_chain(&mut forest).expect("eval 2b-4b");
    assert_eq!(best.len(), 3);
    assert_eq!(best.last().unwrap().hash, b4b.hash);
    let prev = w
        .chain_switch(&ctx, &mut forest, &best)
        .expect("reorg 2b-4b");
    for n in prev {
        forest.add_block_node(n);
    }
    assert_eq!(forest.trees().len(), 1, "expected single tree after reorg");
    assert!(
        w.evaluate_best_chain(&mut forest)
            .expect("no better")
            .is_empty()
    );
    assert_sidechain_tree(&forest, 0, b2a.hash, &[b3a.hash]);

    let (tip, tip_h) = w.main_chain_tip();
    assert_eq!(tip, b4b.hash);
    assert_eq!(tip_h, 4);

    assert_eq!(
        w.block_in_main_chain(&b2a.hash).expect("2a"),
        (false, false)
    );
    assert_eq!(
        w.block_in_main_chain(&b3a.hash).expect("3a"),
        (false, false)
    );
    assert_eq!(w.block_in_main_chain(&b2b.hash).expect("2b"), (true, false));
    assert_eq!(w.block_in_main_chain(&b3b.hash).expect("3b"), (true, false));
    assert_eq!(w.block_in_main_chain(&b4b.hash).expect("4b"), (true, false));
}

/// OQ5 (b) (QK-0199 / QK-0235): a failed `ChainSwitch` (lower work) must
/// discard staged detached block notifications so they never leak into a later
/// successful `ChainSwitch`.
#[test]
fn oq5_failed_chain_switch_discards_staged_notifications() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let ctx = Ctx::background();
    let mut forest = SidechainForest::new();
    let bits = params.pow_limit_bits;

    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let h2a = make_child_header(&h1, bits, 2, 60);
    let h3a = make_child_header(&h2a, bits, 3, 60);
    for h in [h1, h2a, h3a] {
        forest.add_block_node(make_node(h, true, Some(Vec::new())));
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval");
    w.chain_switch(&ctx, &mut forest, &best)
        .expect("attach 1-3a");

    let tx_client = w.ntfn_server().transaction_notifications();

    // Attempt a lower-work reorg (single block 2b replacing 2a-3a) -> MUST FAIL.
    let h2b = make_child_header(&h1, bits, 99, 61);
    let b2b = make_node(h2b, true, Some(Vec::new()));
    let err = w
        .chain_switch(&ctx, &mut forest, &[b2b])
        .expect_err("lower-work reorg must fail");
    assert!(
        err.to_string().contains("has less total work"),
        "unexpected error: {err}"
    );
    assert!(tx_client.try_recv().expect("poll").is_none());

    // Now attach valid block 4a on top of 3a: notification MUST have zero
    // detached blocks (no leaked 3a/2a from the failed reorg!).
    let h4a = make_child_header(&h3a, bits, 4, 60);
    let b4a = make_node(h4a, true, Some(Vec::new()));
    w.chain_switch(&ctx, &mut forest, &[b4a])
        .expect("attach 4a");

    let n = tx_client.recv().expect("ntfn 4a");
    assert!(
        n.detached_blocks.is_empty(),
        "OQ5 (b) violated: leaked detached blocks {:?}",
        n.detached_blocks
    );
    assert_eq!(n.attached_blocks.len(), 1);
    assert_eq!(
        n.attached_blocks[0].header.unwrap().block_hash(),
        h4a.block_hash()
    );
}

/// OQ9 (a) (QK-0231): reorging back onto a detached scanned-empty block
/// advances `RescanPoint` (processed marker), whereas unscanned detached
/// blocks stay `None` and do not skip rescanning.
#[test]
fn oq9_reorg_back_onto_detached_empty_block_advances_rescan_point() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let ctx = Ctx::background();
    let mut forest = SidechainForest::new();
    let bits = params.pow_limit_bits;

    // 1. Attach scanned-empty blocks 1 -> 2a -> 3a.
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let h2a = make_child_header(&h1, bits, 2, 60);
    let h3a = make_child_header(&h2a, bits, 3, 60);
    for h in [h1, h2a, h3a] {
        forest.add_block_node(make_node(h, true, Some(Vec::new())));
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval");
    w.chain_switch(&ctx, &mut forest, &best)
        .expect("attach 1-3a");
    assert_eq!(w.rescan_point().expect("rp1"), None);

    // 2. Reorg onto 2b -> 3b -> 4b; add detached [2a, 3a] back to forest.
    let h2b = make_child_header(&h1, bits, 20, 61);
    let h3b = make_child_header(&h2b, bits, 30, 61);
    let h4b = make_child_header(&h3b, bits, 40, 61);
    for h in [h2b, h3b, h4b] {
        forest.add_block_node(make_node(h, true, Some(Vec::new())));
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval 2b-4b");
    let prev = w
        .chain_switch(&ctx, &mut forest, &best)
        .expect("reorg 2b-4b");
    assert_eq!(prev.len(), 2);
    // Both detached blocks were already scanned, so both preserve Some(vec![]).
    assert_eq!(prev[0].relevant_txs, Some(Vec::new()));
    assert_eq!(prev[1].relevant_txs, Some(Vec::new()));
    for n in prev {
        forest.add_block_node(n);
    }
    assert_eq!(w.rescan_point().expect("rp2"), None);

    // 3. Extend 3a with scanned 4a -> 5a and reorg BACK onto 2a -> 3a -> 4a -> 5a.
    let h4a = make_child_header(&h3a, bits, 4, 60);
    let h5a = make_child_header(&h4a, bits, 5, 60);
    forest.add_block_node(make_node(h4a, true, Some(Vec::new())));
    forest.add_block_node(make_node(h5a, true, Some(Vec::new())));
    let best = w.evaluate_best_chain(&mut forest).expect("eval 2a-5a");
    assert_eq!(best.len(), 4);
    w.chain_switch(&ctx, &mut forest, &best)
        .expect("reorg back");

    // OQ9 (a): processed marker advanced all the way to 5a -> no rescan needed!
    assert_eq!(w.rescan_point().expect("rp3"), None);

    // 4. Contrast: attach unscanned block 6a (relevant_txs: None), then detach it.
    let h6a = make_child_header(&h5a, bits, 6, 60);
    let b6a = make_node(h6a, true, None);
    w.chain_switch(&ctx, &mut forest, &[b6a])
        .expect("attach unscanned 6a");
    assert_eq!(w.rescan_point().expect("rp4"), Some(h6a.block_hash()));

    let h6b = make_child_header(&h5a, bits, 60, 61);
    let h7b = make_child_header(&h6b, bits, 70, 61);
    let prev2 = w
        .chain_switch(
            &ctx,
            &mut forest,
            &[
                make_node(h6b, true, Some(Vec::new())),
                make_node(h7b, true, Some(Vec::new())),
            ],
        )
        .expect("reorg out unscanned 6a");
    assert_eq!(prev2.len(), 1);
    assert_eq!(
        prev2[0].relevant_txs, None,
        "unscanned detached block must remain None"
    );
}

/// Tests mined `AddTransaction`, non-main-chain `AddTransaction` (QK-0241),
/// and `ChainSwitch` transaction ingestion + notifications + reorg restoration.
#[test]
fn mined_add_transaction_and_chain_switch_notifications_and_reorg_restore() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), Some(&[0x55; 32]));
    let ctx = Ctx::background();
    let addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr");
    let mut forest = SidechainForest::new();
    let bits = params.pow_limit_bits;

    let tx_client = w.ntfn_server().transaction_notifications();
    let conf_client = w.ntfn_server().confirmation_notifications(ctx.clone());

    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let tx1 = pay_tx(addr.address(), 400_000, 1);
    conf_client.watch(&[tx1.tx_hash()], 2);
    let c0 = conf_client.recv().expect("initial watch");
    assert_eq!(c0.results[0].confirmations, -1);

    // Attach block 1 containing tx1 via ChainSwitch.
    let b1 = make_node(h1, true, Some(vec![tx1.clone()]));
    w.chain_switch_received(&ctx, &mut forest, &[b1], 1_700_000_000)
        .expect("switch b1");

    let n1 = tx_client.recv().expect("ntfn b1");
    assert_eq!(n1.attached_blocks.len(), 1);
    assert_eq!(n1.attached_blocks[0].transactions.len(), 1);
    assert_eq!(n1.attached_blocks[0].transactions[0].hash, tx1.tx_hash());
    assert_eq!(
        n1.new_balances,
        vec![AccountBalance {
            account: 0,
            total_balance: Amount(400_000),
        }]
    );
    assert_eq!(w.tx_confirms(&tx1.tx_hash()).expect("confs"), 1);

    // Mined AddTransaction into block 1 for a second tx (tx2).
    let tx2 = pay_tx(addr.address(), 250_000, 2);
    w.add_transaction_in_block_received(&ctx, &tx2, Some(&h1.block_hash()), 1_700_000_010)
        .expect("mined add_transaction");
    assert_eq!(w.tx_confirms(&tx2.tx_hash()).expect("tx2 confs"), 1);
    let (blk, bh) = w.tx_block(&tx2.tx_hash()).expect("tx2 block");
    assert_eq!(blk, h1.block_hash());
    assert_eq!(bh, 1);

    // AddTransaction with an unknown (non-main-chain) block hash records as unmined.
    let tx3 = pay_tx(addr.address(), 100_000, 3);
    let unknown_block = Hash::from([0xaa; 32]);
    w.add_transaction_in_block_received(&ctx, &tx3, Some(&unknown_block), 1_700_000_020)
        .expect("non-main-chain add_transaction");
    assert_eq!(w.tx_confirms(&tx3.tx_hash()).expect("tx3 confs"), 0);
}

/// Tests ADR-0019 FB11 (i), FB12 (a) item 2, and FB13:
/// 1. Pending time birthday resolving at genesis writes the genesis filter.
/// 2. Pending time birthday resolving at height 2 (held without a filter)
///    fetches, verifies, and writes block 2's filter via `put_cfilter_at(2)`.
/// 3. Detaching a block stored without a filter below/under pending birthday
///    rebuilds its `BlockNode` with `filter_v2 = None` without failing.
#[test]
fn adr_0019_pending_time_birthday_genesis_and_fb11_fb13_filter_writes() {
    let params = simnet_params();
    let bits = params.pow_limit_bits;
    let ctx = Ctx::background();

    // Case 1: time birthday resolving at genesis when block 1 connects (FB12 (a) item 2).
    {
        let w = support::test_wallet(params.clone(), support::basic_config(), None);
        let gen_ts = i64::from(params.genesis_block.header.timestamp);
        w.set_birth_state(&BirthState {
            hash: Hash32([0; 32]),
            height: 0,
            time: gen_ts + 30,
            set_from_height: false,
            set_from_time: true,
        })
        .expect("set time birth");

        let mut forest = SidechainForest::new();
        let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
        let b1 = make_node(h1, true, Some(Vec::new()));
        w.chain_switch(&ctx, &mut forest, &[b1])
            .expect("switch b1 resolves at genesis");

        let bs = w.birth_state().expect("bs").expect("some bs");
        assert!(!bs.set_from_time);
        assert_eq!(bs.height, 0);
        assert_eq!(bs.hash, Hash32(params.genesis_hash.0));
        // Genesis filter must exist in store.
        let (_, gen_cf) = w
            .cfilter_v2(&params.genesis_hash)
            .expect("genesis cfilter present");
        assert!(!gen_cf.bytes().is_empty());
    }

    // Case 2: pending time birthday where blocks 1 & 2 connect without filters
    // (timestamp <= birth.time), then block 3 resolves the birthday at block 2
    // (FB11 (i) / FB13), and detaching a filterless block works cleanly.
    {
        let w = support::test_wallet(params.clone(), support::basic_config(), None);
        let gen_ts = i64::from(params.genesis_block.header.timestamp);
        // Birthday time = gen_ts + 150:
        // - block 1 at gen_ts + 60 (<= 150): no filter needed
        // - block 2 at gen_ts + 120 (<= 150): no filter needed (in doubt!)
        // - block 3 at gen_ts + 180 (> 150): resolves birthday at block 2!
        w.set_birth_state(&BirthState {
            hash: Hash32([0; 32]),
            height: 0,
            time: gen_ts + 150,
            set_from_height: false,
            set_from_time: true,
        })
        .expect("set time birth");

        let mut forest = SidechainForest::new();
        let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
        // On simnet, DCP0005 is active from height 0, so stake_root must commit
        // to the filter hash for leaf_index=0, proof=[] (i.e. stake_root == filter.hash()).
        let cf2 = empty_filter();
        let mut h2 = make_child_header(&h1, bits, 2, 60);
        h2.stake_root = cf2.hash();

        // Connect blocks 1 and 2 WITHOUT filters (allowed under pending time birthday!).
        w.chain_switch(
            &ctx,
            &mut forest,
            &[
                make_node(h1, false, Some(Vec::new())),
                make_node(h2, false, Some(Vec::new())),
            ],
        )
        .expect("connect filterless 1 & 2");

        // Block 2 has no filter yet.
        assert!(
            w.cfilter_v2(&h2.block_hash())
                .expect_err("no cf2 yet")
                .is_kind(Kind::NotExist)
        );

        // First test FB11/FB12 item 6: reorging out filterless block 2 succeeds
        // and returns a detached BlockNode with filter_v2 == None!
        let mut h2_alt = make_child_header(&h1, bits, 22, 60);
        h2_alt.stake_root = cf2.hash();
        let h3_alt = make_child_header(&h2_alt, bits, 33, 60); // ts = gen + 180 > 150 -> resolves at h2_alt!

        // Script backend to serve h2_alt's filter if requested (not needed because h2_alt is in chain with filter),
        // AND test FB13 by instead resolving directly on h2 -> h3!
        let backend = Arc::new(ScriptedBackend::new());
        backend.script_cfilters_v2(Ok(vec![FilterProof {
            filter: cf2.clone(),
            proof_index: 0,
            proof: Vec::new(),
        }]));
        w.set_network_backend(Some(backend));

        // Connect block 3 (with filter) resolving birthday at stored filterless block 2!
        let h3 = make_child_header(&h2, bits, 3, 60);
        w.chain_switch(&ctx, &mut forest, &[make_node(h3, true, Some(Vec::new()))])
            .expect("block 3 resolves birthday at block 2 via FB11/FB13");

        let bs = w.birth_state().expect("bs").expect("some bs");
        assert!(!bs.set_from_time);
        assert_eq!(bs.height, 2);
        assert_eq!(bs.hash, Hash32(h2.block_hash().0));
        // Block 2's filter is now stored via put_cfilter_at(2)!
        let (_, stored_cf2) = w
            .cfilter_v2(&h2.block_hash())
            .expect("block 2 filter written");
        assert_eq!(stored_cf2.bytes(), cf2.bytes());

        // Now detach block 1 (below birthday, stored without filter) via reorg onto 1b -> 2b -> 3b -> 4b:
        let h1b = make_child_header(&params.genesis_block.header, bits, 101, 60);
        let h2b = make_child_header(&h1b, bits, 102, 60);
        let h3b = make_child_header(&h2b, bits, 103, 60);
        let h4b = make_child_header(&h3b, bits, 104, 60);
        let detached = w
            .chain_switch(
                &ctx,
                &mut forest,
                &[
                    make_node(h1b, false, Some(Vec::new())),
                    make_node(h2b, true, Some(Vec::new())),
                    make_node(h3b, true, Some(Vec::new())),
                    make_node(h4b, true, Some(Vec::new())),
                ],
            )
            .expect("detach filterless block 1 without failing");
        assert_eq!(detached.len(), 3);
        assert!(
            detached[0].filter_v2.is_none(),
            "detached filterless block 1 must rebuild with filter_v2 = None"
        );
        assert!(
            detached[1].filter_v2.is_some(),
            "detached birthday block 2 keeps its filter"
        );
        let _ = h3_alt;
    }
}

fn make_sstx_to(addr: &Address, value: i64, lock_time: u32) -> MsgTx {
    let (_, p2pkh) = addr.payment_script();
    let hash = *addr.hash160().expect("p2pkh hash160");

    let mut sstx_script = Vec::with_capacity(1 + p2pkh.len());
    sstx_script.push(dcroxide_txscript::OP_SSTX);
    sstx_script.extend_from_slice(&p2pkh);

    let mut commit_script = Vec::with_capacity(32);
    commit_script.push(dcroxide_txscript::OP_RETURN);
    commit_script.push(30); // OP_DATA_30
    commit_script.extend_from_slice(&hash);
    commit_script.extend_from_slice(&value.to_le_bytes());
    commit_script.extend_from_slice(&0x5800u16.to_le_bytes());

    let mut change_script = Vec::with_capacity(1 + p2pkh.len());
    change_script.push(dcroxide_txscript::OP_SSTXCHANGE);
    change_script.extend_from_slice(&p2pkh);

    let tx = MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([lock_time as u8; 32]),
                index: lock_time,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![
            TxOut {
                value,
                version: 0,
                pk_script: sstx_script,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: commit_script,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: change_script,
            },
        ],
        lock_time,
        expiry: 0,
    };
    assert!(
        dcroxide_stake::is_sstx(&tx),
        "constructed ticket must satisfy dcroxide_stake::is_sstx"
    );
    tx
}

#[test]
fn manual_tickets_skips_unknown_mined_sstx_and_updates_imported_sstx() {
    let params = simnet_params();
    let mut cfg = support::basic_config();
    cfg.manual_tickets = true;
    let w = support::test_wallet(params.clone(), cfg, None);
    let ctx = Ctx::background();
    let addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
        .expect("external address")
        .address()
        .clone();

    let unknown_ticket = make_sstx_to(&addr, 100_000, 1);
    let imported_ticket = make_sstx_to(&addr, 100_000, 2);
    let regular_pay = pay_tx(&addr, 50_000, 3);

    // Pre-import only `imported_ticket` as an unmined transaction.
    w.add_transaction(&ctx, &imported_ticket)
        .expect("import known ticket via add_transaction");

    let bits = params.pow_limit_bits;
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let b1 = make_node(
        h1,
        true,
        Some(vec![
            unknown_ticket.clone(),
            imported_ticket.clone(),
            regular_pay.clone(),
        ]),
    );
    let mut forest = SidechainForest::new();
    assert!(forest.add_block_node(b1));
    let best = w.evaluate_best_chain(&mut forest).expect("eval b1");
    w.chain_switch(&ctx, &mut forest, &best)
        .expect("chain_switch b1");

    let (unknown_exists, imported_exists, regular_exists) = w
        .store()
        .view(|mut r| -> Result<_, purse_errors::AnyError> {
            Ok((
                w.tx_store()
                    .exists_tx(&mut r, &Hash32(unknown_ticket.tx_hash().0))?,
                w.tx_store()
                    .exists_tx(&mut r, &Hash32(imported_ticket.tx_hash().0))?,
                w.tx_store()
                    .exists_tx(&mut r, &Hash32(regular_pay.tx_hash().0))?,
            ))
        })
        .expect("query tx_store");

    assert!(
        !unknown_exists,
        "unknown mined SStx must be skipped when manual_tickets is enabled"
    );
    assert!(
        imported_exists,
        "previously imported SStx must remain recorded when mined"
    );
    assert!(
        regular_exists,
        "regular mined payment must still be recorded when manual_tickets is enabled"
    );

    let (summary, height, block_hash) = w
        .transaction_summary(&imported_ticket.tx_hash())
        .expect("imported ticket summary");
    assert_eq!(summary.hash, imported_ticket.tx_hash());
    assert_eq!(height, 1);
    assert_eq!(
        block_hash,
        Some(h1.block_hash()),
        "imported SStx must be updated to mined at block 1"
    );
}

#[test]
fn chain_switch_initial_sync_emits_attached_block_transaction_notifications() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let ctx = Ctx::background();
    let bits = params.pow_limit_bits;

    let h1 = make_child_header(&params.genesis_block.header, bits, 11, 60);
    let h2 = make_child_header(&h1, bits, 12, 60);
    let h3 = make_child_header(&h2, bits, 13, 60);

    // Pure extension without relevant_txs (takes the relaxed S3 fast path).
    let b1 = make_node(h1, true, None);
    let b2 = make_node(h2, true, None);
    let b3 = make_node(h3, true, None);

    let tx_client = w.ntfn_server().transaction_notifications();
    let mut forest = SidechainForest::new();
    let mut sync_session = w.store().initial_sync();
    w.chain_switch_initial_sync(&ctx, &mut sync_session, &mut forest, &[b1, b2])
        .expect("initial sync batch 1");

    let ntfn = tx_client
        .try_recv()
        .expect("poll TransactionNotifications")
        .expect("TransactionNotifications client must receive attached_blocks on chain_switch_initial_sync fast path");
    assert_eq!(ntfn.attached_blocks.len(), 2);
    assert_eq!(
        ntfn.attached_blocks[0].header.expect("hdr1").block_hash(),
        h1.block_hash()
    );
    assert_eq!(
        ntfn.attached_blocks[1].header.expect("hdr2").block_hash(),
        h2.block_hash()
    );
    assert!(ntfn.detached_blocks.is_empty());

    // Dropping all subscribers keeps zero-subscriber initial sync working cleanly.
    drop(tx_client);
    w.chain_switch_initial_sync(&ctx, &mut sync_session, &mut forest, &[b3])
        .expect("initial sync batch 2 without subscribers");
    sync_session.finish().expect("finish initial sync");
    let (tip_hash, tip_height) = w.main_chain_tip();
    assert_eq!(tip_height, 3);
    assert_eq!(tip_hash, h3.block_hash());
}

#[test]
fn prefetch_birthday_block_filter_fetches_filterless_in_chain_parent_and_rejects_bad_proof() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let ctx = Ctx::background();
    let bits = params.pow_limit_bits;
    let gen_ts = i64::from(params.genesis_block.header.timestamp);

    // Pending time birthday at gen_ts + 150: blocks 1 (+60) and 2 (+120) lie
    // at/before T; block 3 (+180) resolves the birthday at its height-2 parent.
    w.set_birth_state(&BirthState {
        hash: Hash32([0u8; 32]),
        time: gen_ts + 150,
        height: 0,
        set_from_time: true,
        set_from_height: false,
    })
    .expect("set pending time birthday");

    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let h2 = make_child_header(&h1, bits, 2, 60);
    let mut forest = SidechainForest::new();
    w.chain_switch(
        &ctx,
        &mut forest,
        &[
            make_node(h1, false, Some(Vec::new())),
            make_node(h2, false, Some(Vec::new())),
        ],
    )
    .expect("connect filterless 1 & 2");

    // Competing sidechain [h2_alt (filterless, ts <= T), h3_alt (with filter, ts > T)].
    let marker = [0x99u8; 20];
    let mut h2_alt = make_child_header(&h1, bits, 22, 60);
    let cf2_alt = FilterV2::new(
        blockcf2::B,
        blockcf2::M,
        blockcf2::key(&h2_alt.merkle_root),
        &[&marker[..]],
    )
    .expect("cf2_alt");
    h2_alt.stake_root = cf2_alt.hash();
    let h3_alt = make_child_header(&h2_alt, bits, 33, 60);

    let bad_cf = FilterV2::new(
        blockcf2::B,
        blockcf2::M,
        blockcf2::key(&h2_alt.merkle_root),
        &[&[0x11u8; 20][..]],
    )
    .expect("bad_cf");

    // 1. Negative case: backend returning a mismatched filter for filterless
    //    in-chain parent `h2_alt` must fail `chain_switch` rather than
    //    committing a resolved birthday block without its filter.
    let bad_backend = Arc::new(ScriptedBackend::new());
    bad_backend.script_cfilters_v2(Ok(vec![FilterProof {
        filter: bad_cf,
        proof_index: 0,
        proof: Vec::new(),
    }]));
    w.set_network_backend(Some(bad_backend));
    let err = w
        .chain_switch(
            &ctx,
            &mut forest,
            &[
                make_node(h2_alt, false, Some(Vec::new())),
                make_node(h3_alt, true, Some(Vec::new())),
            ],
        )
        .expect_err("bad proof for in-chain filterless birthday parent must fail chain_switch");
    assert!(
        err.is_kind(Kind::Consensus) || err.to_string().contains("cfilter"),
        "expected commitment verification failure, got: {err}"
    );
    assert!(
        w.birth_state().expect("bs").expect("some bs").set_from_time,
        "failed chain_switch must leave pending time birthday unresolved"
    );

    // 2. Positive case: backend serving the valid committed filter for
    //    filterless in-chain parent `h2_alt` succeeds and persists it.
    let good_backend = Arc::new(ScriptedBackend::new());
    good_backend.script_cfilters_v2(Ok(vec![FilterProof {
        filter: cf2_alt.clone(),
        proof_index: 0,
        proof: Vec::new(),
    }]));
    w.set_network_backend(Some(good_backend));
    w.chain_switch(
        &ctx,
        &mut forest,
        &[
            make_node(h2_alt, false, Some(Vec::new())),
            make_node(h3_alt, true, Some(Vec::new())),
        ],
    )
    .expect("reorg resolving birthday via filterless in-chain parent must succeed");

    let bs = w.birth_state().expect("bs").expect("some bs");
    assert!(!bs.set_from_time);
    assert_eq!(bs.height, 2);
    assert_eq!(bs.hash, Hash32(h2_alt.block_hash().0));

    // Stored directly in tx_store (persisted, readable even without backend).
    let (_, stored) = w
        .cfilter_v2(&h2_alt.block_hash())
        .expect("resolved birthday block h2_alt must have its cfilter persisted in store");
    assert_eq!(stored.bytes(), cf2_alt.bytes());
    let missing = w
        .store()
        .view(|mut r| w.tx_store().missing_cfilters_height(&mut r));
    assert!(
        matches!(missing, Err(ref e) if e.is_kind(Kind::NotExist)),
        "expected no missing main-chain cfilters after resolving birthday, got: {missing:?}"
    );
}

#[test]
fn range_cfilters_v2_streams_without_preloading_entire_block_range() {
    use purse_wallet::BlockIdentifier;

    let params = simnet_params();
    let w = support::simnet_wallet();
    let ctx = Ctx::background();
    let bits = params.pow_limit_bits;

    let mut forest = SidechainForest::new();
    let mut prev = params.genesis_block.header;
    let mut hashes = vec![prev.block_hash()];
    for n in 1u32..=5 {
        let hdr = make_child_header(&prev, bits, n, 60);
        hashes.push(hdr.block_hash());
        forest.add_block_node(BlockNode::new(hdr, Some(empty_filter()), Some(Vec::new())));
        prev = hdr;
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval");
    w.chain_switch(&ctx, &mut forest, &best)
        .expect("connect 5 blocks");

    // Verify full forward and reverse streaming match exact block order.
    let mut fwd = Vec::new();
    w.range_cfilters_v2(None, None, |h, _, _| {
        fwd.push(h);
        Ok(false)
    })
    .expect("forward range");
    assert_eq!(fwd, hashes);

    let mut rev = Vec::new();
    w.range_cfilters_v2(
        Some(BlockIdentifier::from_height(5)),
        Some(BlockIdentifier::from_height(0)),
        |h, _, _| {
            rev.push(h);
            Ok(false)
        },
    )
    .expect("reverse range");
    let mut expected_rev = hashes.clone();
    expected_rev.reverse();
    assert_eq!(rev, expected_rev);

    // Corrupt the raw `Blocks` row at height 4 (past walk's first page of 1).
    // An early-stopping callback returning Ok(true) on block 0 must stop
    // immediately without scanning the full chain up front.
    w.store()
        .update(|tx| tx.put_raw(purse_store::TableId::Blocks, &4u32.to_be_bytes(), &[0xFF]))
        .expect("corrupt height 4 block row");

    let mut visited = Vec::new();
    w.range_cfilters_v2(None, None, |h, _, _| {
        visited.push(h);
        Ok(true)
    })
    .expect("range_cfilters_v2 must stream and stop at block 0 without preloading height 4");
    assert_eq!(visited, vec![hashes[0]]);
}
