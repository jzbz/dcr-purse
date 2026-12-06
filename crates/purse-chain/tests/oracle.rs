// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differentials for `crates/purse-chain` against unmodified
//! `decred.org/dcrwallet/v5/{validate,deployments,wallet}` via
//! `tools/oracle/cmd/chain`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small heights, counts, and timestamps"
)]

use std::collections::BTreeMap;

use dcroxide_chaincfg::{
    Params, VOTE_ID_CHANGE_SUBSIDY_SPLIT, VOTE_ID_CHANGE_SUBSIDY_SPLIT_R2, mainnet_params,
    regnet_params, simnet_params, testnet3_params,
};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_standalone::{
    BigInt, Sign, calc_combined_tx_tree_merkle_root, calc_tx_tree_merkle_root, check_proof_of_work,
    generate_inclusion_proof,
};
use dcroxide_wire::{
    BlockHeader, CurrencyNet, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut,
    TxSerializeType,
};
use purse_chain::{
    AgendaInfo, AgendaStatus, BlockNode, DCP0001, DCP0002, DCP0003, DeploymentsQuerier,
    DifficultyValidator, HeaderSource, MainChainSource, SidechainForest, TESTNET2_NET,
    TESTNET3_BLOCK_962928_HEIGHT, bad_checkpoint, cfilter_v2_header_commitment, checkpoint_hash,
    dcp0005_merkle_root, dcp0010_active, dcp0012_active, merkle_roots, pre_dcp0005_cfilter_hash,
};
use purse_errors::{AnyError, Kind, e};
use purse_testutil::serde_json::{Value, json};
use purse_testutil::{Oracle, SplitMix64, hex, oracle_or_skip};

const ORACLE_NAME: &str = "chain";

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header decodes")
        .0
}

fn check_err_eq<T>(ctx: &str, rust_res: &Result<T, AnyError>, go_err: &Value) {
    match (rust_res, go_err.is_null()) {
        (Ok(_), true) => {}
        (Err(err), false) => {
            let want_kind = go_err["kind"].as_str().unwrap_or("");
            let want_text = go_err["text"].as_str().unwrap_or("");
            assert_eq!(
                err.as_kind()
                    .unwrap_or(purse_errors::Kind::Other)
                    .to_string(),
                want_kind,
                "{ctx}: kind mismatch (rust text: {err}, go text: {want_text})"
            );
            assert_eq!(err.to_string(), want_text, "{ctx}: error text mismatch");
        }
        (Ok(_), false) => panic!("{ctx}: Rust succeeded where Go failed: {go_err}"),
        (Err(err), true) => panic!("{ctx}: Rust failed ({err}) where Go succeeded"),
    }
}

struct MapQuerier(BTreeMap<String, AgendaInfo>);

impl DeploymentsQuerier for MapQuerier {
    fn deployments(&self) -> Result<BTreeMap<String, AgendaInfo>, AnyError> {
        Ok(self.0.clone())
    }
}

struct MemChain {
    by_hash: BTreeMap<Hash, BlockHeader>,
    by_height: BTreeMap<i32, Hash>,
    tip: (Hash, i32),
}

impl MemChain {
    fn new(genesis: BlockHeader) -> Self {
        let mut m = Self {
            by_hash: BTreeMap::new(),
            by_height: BTreeMap::new(),
            tip: (genesis.block_hash(), 0),
        };
        m.push(genesis);
        m
    }

    fn push(&mut self, h: BlockHeader) -> Hash {
        let hash = h.block_hash();
        self.by_hash.insert(hash, h);
        self.by_height.insert(h.height as i32, hash);
        self.tip = (hash, h.height as i32);
        hash
    }
}

impl HeaderSource for MemChain {
    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError> {
        Ok(self.by_hash.contains_key(hash))
    }

    fn main_chain_block_hash_for_height(&self, height: i32) -> Result<Hash, AnyError> {
        self.by_height
            .get(&height)
            .copied()
            .ok_or_else(|| e!(Kind::NotExist, "height not in main chain").into())
    }

    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError> {
        self.by_hash
            .get(hash)
            .copied()
            .ok_or_else(|| e!(Kind::NotExist, "header not found").into())
    }
}

impl MainChainSource for MemChain {
    fn main_chain_tip(&self) -> Result<(Hash, i32), AnyError> {
        Ok(self.tip)
    }

    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError> {
        Ok(self.by_hash.contains_key(hash))
    }

    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError> {
        self.by_hash
            .get(hash)
            .copied()
            .ok_or_else(|| e!(Kind::NotExist, "header not found").into())
    }
}

fn pow_limit_big(params: &Params) -> BigInt {
    BigInt::from_bytes_be(Sign::Plus, &params.pow_limit.to_be_bytes())
}

/// Grind `nonce` until V1 (BLAKE256) PoW satisfies `h.bits`.
fn mine_v1(h: &mut BlockHeader, pow_limit: &BigInt) {
    for nonce in 0..u32::MAX {
        h.nonce = nonce;
        let hash = h.block_hash();
        if check_proof_of_work(&hash, h.bits, pow_limit).is_ok() {
            return;
        }
    }
    panic!("failed to mine V1 header");
}

/// Grind `nonce` until V2 (BLAKE3) PoW satisfies `h.bits`.
fn mine_v2(h: &mut BlockHeader, pow_limit: &BigInt) {
    for nonce in 0..u32::MAX {
        h.nonce = nonce;
        let hash = h.pow_hash_v2();
        if check_proof_of_work(&hash, h.bits, pow_limit).is_ok() {
            return;
        }
    }
    panic!("failed to mine V2 header");
}

fn sample_tx(tag: u32) -> MsgTx {
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::ZERO,
                index: tag,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 100_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: vec![0x51],
        }],
        tx_out: vec![TxOut {
            value: 90_000,
            version: 0,
            pk_script: vec![0x51],
        }],
        lock_time: 0,
        expiry: 0,
    }
}

#[test]
fn validate_functions_match_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    // 1. MerkleRoots and DCP0005MerkleRoot (valid + bad regular + bad stake + bad combined).
    let tx1 = sample_tx(1);
    let tx2 = sample_tx(2);
    let stx1 = sample_tx(10);

    let mut header = zero_header();
    header.height = 50;
    header.merkle_root = calc_tx_tree_merkle_root(&[tx1.clone(), tx2.clone()]);
    header.stake_root = calc_tx_tree_merkle_root(std::slice::from_ref(&stx1));
    let good_v1 = MsgBlock {
        header,
        transactions: vec![tx1.clone(), tx2.clone()],
        stransactions: vec![stx1.clone()],
    };
    let mut bad_reg = good_v1.clone();
    bad_reg.header.merkle_root = Hash::ZERO;
    let mut bad_stake = good_v1.clone();
    bad_stake.header.stake_root = Hash::ZERO;

    for (label, blk) in [
        ("good_v1", &good_v1),
        ("bad_reg", &bad_reg),
        ("bad_stake", &bad_stake),
    ] {
        let go = oracle.call(
            "validate.merkle_roots",
            json!({ "block": hex(&blk.serialize()) }),
        );
        check_err_eq(label, &merkle_roots(blk), &go["err"]);
    }

    let mut good_dcp5 = good_v1.clone();
    good_dcp5.header.merkle_root =
        calc_combined_tx_tree_merkle_root(&good_dcp5.transactions, &good_dcp5.stransactions);
    let mut bad_dcp5 = good_dcp5.clone();
    bad_dcp5.header.merkle_root = Hash::ZERO;
    for (label, blk) in [("good_dcp5", &good_dcp5), ("bad_dcp5", &bad_dcp5)] {
        let go = oracle.call(
            "validate.dcp0005_merkle_root",
            json!({ "block": hex(&blk.serialize()) }),
        );
        check_err_eq(label, &dcp0005_merkle_root(blk), &go["err"]);
    }

    // 2. CFilterV2HeaderCommitment: pre-DCP0005 bypass + post-DCP0005 valid & invalid proofs.
    let filter = FilterV2::new(19, 784_931, [0x11; 16], &[b"addr1", b"addr2"]).expect("filter");
    let leaf = filter.hash();
    let other_leaf = Hash::from([0xaa; 32]);
    let leaves = vec![leaf, other_leaf];
    let proof = generate_inclusion_proof(&leaves, 0);
    let valid_root = dcroxide_standalone::calc_merkle_root(&leaves);

    let cf_cases = [
        (
            "mainnet_pre_dcp5_bypass",
            CurrencyNet::MAIN_NET,
            431_487u32,
            Hash::ZERO,
            vec![],
        ),
        (
            "mainnet_at_dcp5_bad",
            CurrencyNet::MAIN_NET,
            431_488u32,
            Hash::ZERO,
            vec![],
        ),
        (
            "mainnet_at_dcp5_good",
            CurrencyNet::MAIN_NET,
            431_488u32,
            valid_root,
            proof.clone(),
        ),
        (
            "tn3_pre_dcp5_bypass",
            CurrencyNet::TEST_NET3,
            323_327u32,
            Hash::ZERO,
            vec![],
        ),
        (
            "tn3_at_dcp5_bad",
            CurrencyNet::TEST_NET3,
            323_328u32,
            Hash::ZERO,
            vec![],
        ),
        (
            "tn3_at_dcp5_good",
            CurrencyNet::TEST_NET3,
            323_328u32,
            valid_root,
            proof.clone(),
        ),
        (
            "simnet_height1_good",
            CurrencyNet::SIM_NET,
            1u32,
            valid_root,
            proof.clone(),
        ),
        (
            "simnet_height1_bad",
            CurrencyNet::SIM_NET,
            1u32,
            Hash::ZERO,
            proof,
        ),
    ];
    for (label, net, height, stake_root, prf) in cf_cases {
        let mut h = zero_header();
        h.height = height;
        h.stake_root = stake_root;
        let go = oracle.call(
            "validate.cfilter_v2_commitment",
            json!({
                "net": net.0,
                "header": hex(&h.serialize()),
                "filter": hex(filter.bytes()),
                "leaf_index": 0,
                "proof": prf.iter().map(ToString::to_string).collect::<Vec<_>>(),
            }),
        );
        let rust = cfilter_v2_header_commitment(net, &h, &filter, 0, &prf);
        check_err_eq(label, &rust, &go["err"]);
    }

    // 3. PreDCP0005CFilterHash.
    let main_cf: Hash = "f95e09f9ded38f8d6c32e5158a1f286633881393659218c63f5ab0fc86b36c83"
        .parse()
        .unwrap();
    let tn3_cf: Hash = "619c08f5adda6f834212bbdaee3002fdc4efed731477af6c0fed490bbe2488d0"
        .parse()
        .unwrap();
    for (label, net, hash) in [
        ("main_ok", CurrencyNet::MAIN_NET, main_cf),
        ("main_bad", CurrencyNet::MAIN_NET, tn3_cf),
        ("tn3_ok", CurrencyNet::TEST_NET3, tn3_cf),
        ("tn3_bad", CurrencyNet::TEST_NET3, Hash::ZERO),
        ("simnet_err", CurrencyNet::SIM_NET, Hash::ZERO),
        ("regnet_err", CurrencyNet::REG_NET, Hash::ZERO),
    ] {
        let go = oracle.call(
            "validate.pre_dcp0005_cfilter_hash",
            json!({ "net": net.0, "hash": hash.to_string() }),
        );
        check_err_eq(label, &pre_dcp0005_cfilter_hash(net, &hash), &go["err"]);
    }
}

#[test]
fn deployments_and_checkpoints_match_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    for net in [
        CurrencyNet::MAIN_NET,
        TESTNET2_NET,
        CurrencyNet::TEST_NET3,
        CurrencyNet::SIM_NET,
        CurrencyNet::REG_NET,
        CurrencyNet(0xdead_beef),
    ] {
        for height in [
            -1, 0, 46_127, 46_128, 149_247, 149_248, 151_967, 151_968, 189_567, 189_568,
        ] {
            let go = oracle.call(
                "deployments.hardcoded",
                json!({ "net": net.0, "height": height }),
            );
            assert_eq!(
                DCP0001.active(height, net),
                go["dcp0001"].as_bool().unwrap()
            );
            assert_eq!(
                DCP0002.active(height, net),
                go["dcp0002"].as_bool().unwrap()
            );
            assert_eq!(
                DCP0003.active(height, net),
                go["dcp0003"].as_bool().unwrap()
            );
        }
    }

    for (net_name, params) in [
        ("mainnet", mainnet_params()),
        ("testnet3", testnet3_params()),
        ("simnet", simnet_params()),
        ("regnet", regnet_params()),
    ] {
        // Nil querier cases.
        let go10 = oracle.call(
            "deployments.dcp0010",
            json!({ "net": net_name, "height": 1000, "querier": null }),
        );
        let r10 = dcp0010_active(1000, &params, None);
        compare_bool_res("dcp0010 nil", &r10, &go10);

        let go12 = oracle.call(
            "deployments.dcp0012",
            json!({ "net": net_name, "height": 1000, "querier": null }),
        );
        let r12 = dcp0012_active(1000, &params, None);
        compare_bool_res("dcp0012 nil", &r12, &go12);

        // Scripted querier at boundary and non-boundary heights.
        let rcai = params.rule_change_activation_interval as i32;
        let since = 10_000i64;
        for (status_str, status) in [
            ("defined", AgendaStatus::Defined),
            ("started", AgendaStatus::Started),
            ("lockedin", AgendaStatus::LockedIn),
            ("failed", AgendaStatus::Failed),
            ("active", AgendaStatus::Active),
        ] {
            for height in [
                (since as i32) + rcai - 2,
                (since as i32) + rcai - 1,
                (since as i32) + rcai,
            ] {
                let mut m = BTreeMap::new();
                m.insert(
                    VOTE_ID_CHANGE_SUBSIDY_SPLIT.to_string(),
                    AgendaInfo { status, since },
                );
                m.insert(
                    VOTE_ID_CHANGE_SUBSIDY_SPLIT_R2.to_string(),
                    AgendaInfo { status, since },
                );
                let q = MapQuerier(m);
                let q_json = json!({
                    VOTE_ID_CHANGE_SUBSIDY_SPLIT: { "status": status_str, "since": since },
                    VOTE_ID_CHANGE_SUBSIDY_SPLIT_R2: { "status": status_str, "since": since },
                });

                let go10 = oracle.call(
                    "deployments.dcp0010",
                    json!({ "net": net_name, "height": height, "querier": q_json }),
                );
                compare_bool_res("dcp0010", &dcp0010_active(height, &params, Some(&q)), &go10);

                let go12 = oracle.call(
                    "deployments.dcp0012",
                    json!({ "net": net_name, "height": height, "querier": q_json }),
                );
                compare_bool_res("dcp0012", &dcp0012_active(height, &params, Some(&q)), &go12);
            }
        }
    }

    // Checkpoints.
    let ckpt_tn3 = checkpoint_hash(CurrencyNet::TEST_NET3, TESTNET3_BLOCK_962928_HEIGHT).unwrap();
    for (net, height, hash) in [
        (
            CurrencyNet::TEST_NET3,
            TESTNET3_BLOCK_962928_HEIGHT,
            ckpt_tn3,
        ),
        (
            CurrencyNet::TEST_NET3,
            TESTNET3_BLOCK_962928_HEIGHT,
            Hash::ZERO,
        ),
        (
            CurrencyNet::TEST_NET3,
            TESTNET3_BLOCK_962928_HEIGHT - 1,
            Hash::ZERO,
        ),
        (
            CurrencyNet::MAIN_NET,
            TESTNET3_BLOCK_962928_HEIGHT,
            Hash::ZERO,
        ),
        (
            CurrencyNet::SIM_NET,
            TESTNET3_BLOCK_962928_HEIGHT,
            Hash::ZERO,
        ),
    ] {
        let go = oracle.call(
            "checkpoints",
            json!({ "net": net.0, "height": height, "hash": hash.to_string() }),
        );
        let rust_ckpt = checkpoint_hash(net, height).map(|h| h.to_string());
        let go_ckpt = go["checkpoint"].as_str().map(ToString::to_string);
        assert_eq!(rust_ckpt, go_ckpt);
        assert_eq!(
            bad_checkpoint(net, &hash, height),
            go["bad"].as_bool().unwrap()
        );
    }
}

fn compare_bool_res(ctx: &str, rust: &Result<bool, AnyError>, go: &Value) {
    match (rust, go["err"].is_null()) {
        (Ok(b), true) => assert_eq!(*b, go["active"].as_bool().unwrap(), "{ctx}: bool mismatch"),
        (Err(_), false) => check_err_eq(ctx, rust, &go["err"]),
        (Ok(b), false) => panic!("{ctx}: Rust Ok({b}), Go err {}", go["err"]),
        (Err(err), true) => panic!("{ctx}: Rust Err({err}), Go Ok"),
    }
}

#[test]
fn sidechain_evaluate_best_chain_matches_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    let params = simnet_params();
    let mut mem = MemChain::new(params.genesis_block.header);
    let mut rng = SplitMix64::for_label("sidechain_oracle", 0);

    // Build 3 main-chain headers on simnet.
    let mut main_headers = Vec::new();
    let mut prev = params.genesis_block.header;
    for height in 1..=3u32 {
        let mut h = zero_header();
        h.height = height;
        h.prev_block = prev.block_hash();
        h.bits = params.pow_limit_bits;
        h.timestamp = prev.timestamp + 1;
        rng.fill(&mut h.extra_data);
        mem.push(h);
        main_headers.push(h);
        prev = h;
    }

    // Build:
    //  - Valid 3-block fork off main[0] (height 2,3,4 -> 3 blocks vs 2 -> wins)
    //  - Invalid 4-block fork off main[0] (bad_checkpoint -> ignored)
    //  - 5-block orphan tree off Hash::ZERO (not in main chain -> ignored)
    let mut make_fork = |parent_hash: Hash, start_h: u32, len: usize| -> Vec<BlockHeader> {
        let mut v = Vec::new();
        let mut ph = parent_hash;
        for i in 0..len {
            let mut h = zero_header();
            h.height = start_h + i as u32;
            h.prev_block = ph;
            h.bits = params.pow_limit_bits;
            rng.fill(&mut h.extra_data);
            ph = h.block_hash();
            v.push(h);
        }
        v
    };

    let good_fork = make_fork(main_headers[0].block_hash(), 2, 3);
    let bad_fork = make_fork(main_headers[0].block_hash(), 2, 4);
    let orphan_fork = make_fork(Hash::from([0x99; 32]), 10, 5);

    let mut forest = SidechainForest::new();
    let mut side_json = Vec::new();
    let mut rust_added = Vec::new();
    for (i, h) in bad_fork.iter().enumerate() {
        let mut n = BlockNode::new(*h, None, None);
        if i == 0 {
            n.bad_checkpoint();
        }
        rust_added.push(forest.add_block_node(n));
        side_json.push(json!({ "header": hex(&h.serialize()), "invalid": i == 0 }));
    }
    for h in &orphan_fork {
        rust_added.push(forest.add_block_node(BlockNode::new(*h, None, None)));
        side_json.push(json!({ "header": hex(&h.serialize()), "invalid": false }));
    }
    for h in &good_fork {
        rust_added.push(forest.add_block_node(BlockNode::new(*h, None, None)));
        side_json.push(json!({ "header": hex(&h.serialize()), "invalid": false }));
    }

    let rust_best = forest.evaluate_best_chain(&mem).expect("rust eval");
    let rust_best_hashes: Vec<String> = rust_best.iter().map(|n| n.hash.to_string()).collect();

    let go = oracle.call(
        "sidechains.evaluate",
        json!({
            "net": "simnet",
            "main_headers": main_headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
            "side_nodes": side_json,
        }),
    );
    assert!(go["err"].is_null(), "go err: {}", go["err"]);
    let go_added: Vec<bool> = go["added"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_bool().unwrap())
        .collect();
    let go_best: Vec<String> = go["best"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(rust_added, go_added);
    assert_eq!(rust_best_hashes, go_best);
    assert_eq!(rust_best_hashes.len(), 3);
}

#[allow(
    clippy::too_many_arguments,
    reason = "test helper forwarding oracle RPC request fields"
)]
fn check_difficulty_against_go(
    oracle: &mut Oracle,
    label: &str,
    net_name: &str,
    params: &Params,
    overrides: Value,
    main_headers: &[BlockHeader],
    chain_headers: &[BlockHeader],
    start_idx: usize,
    after_header: Option<&BlockHeader>,
) {
    let mut mem = MemChain::new(params.genesis_block.header);
    for h in main_headers {
        mem.push(*h);
    }
    let val = DifficultyValidator::new(params.clone()).expect("validator");
    let chain_nodes: Vec<BlockNode> = chain_headers
        .iter()
        .map(|h| BlockNode::new(*h, None, None))
        .collect();

    let rust_val = if !chain_nodes.is_empty() {
        Some(val.validate_header_chain_difficulties(&mem, &chain_nodes, start_idx))
    } else {
        None
    };

    let go = oracle.call(
        "difficulty.validate_chain",
        json!({
            "net": net_name,
            "overrides": overrides,
            "main_headers": main_headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
            "chain": chain_headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
            "start_idx": start_idx,
            "after_header": after_header.map(|h| hex(&h.serialize())),
        }),
    );

    if let Some(res) = rust_val {
        let go_invalid = go["invalid_from"].as_u64().map(|x| x as usize);
        match res {
            Ok(()) => {
                assert!(
                    go["validate_err"].is_null(),
                    "{label}: Rust Ok, Go failed: {}",
                    go["validate_err"]
                );
                assert_eq!(go_invalid, None);
            }
            Err(fail) => {
                assert_eq!(
                    fail.invalid_from, go_invalid,
                    "{label}: invalid_from mismatch"
                );
                check_err_eq::<()>(label, &Err(fail.err), &go["validate_err"]);
            }
        }
    }

    // Compare NextStakeDifficultyAfterHeader when requested.
    if let Some(ah) = after_header {
        let rust_after = val.next_stake_difficulty_after_header(&mem, ah);
        match (rust_after, go["after_sdiff_err"].is_null()) {
            (Ok(amt), true) => {
                assert_eq!(
                    amt.0,
                    go["after_sdiff"].as_i64().unwrap(),
                    "{label}: after_sdiff"
                );
            }
            (Err(err), false) => {
                check_err_eq::<()>(label, &Err(err), &go["after_sdiff_err"]);
            }
            (Ok(amt), false) => panic!(
                "{label}: Rust after_sdiff Ok({amt}), Go err {}",
                go["after_sdiff_err"]
            ),
            (Err(err), true) => panic!("{label}: Rust after_sdiff Err({err}), Go Ok"),
        }
    }
}

#[test]
fn simnet_asert_and_pos_difficulty_matches_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    // Unmodified SimNetParams(): BLAKE3 ASERT is forced active, DCP0001 active
    // from height 0, StakeDiffWindowSize = 8, CoinbaseMaturity = 16.
    let params = simnet_params();
    let pow_lim = pow_limit_big(&params);
    let val = DifficultyValidator::new(params.clone()).expect("validator");
    let mut mem = MemChain::new(params.genesis_block.header);

    let mut headers = Vec::new();
    let mut prev = params.genesis_block.header;
    let mut ts = prev.timestamp;
    for height in 1..=40u32 {
        ts += if height % 3 == 0 { 2 } else { 1 };
        let mut h = zero_header();
        h.version = 11;
        h.prev_block = prev.block_hash();
        h.height = height;
        h.timestamp = ts;
        h.fresh_stake = if height > 16 { (height % 5) as u8 } else { 0 };
        h.pool_size = if height > 20 { 40 + height } else { 0 };
        h.bits = if height == 1 {
            params.work_diff_v2_blake3_start_bits
        } else {
            val.calc_next_blake3_diff_from_anchor(&prev, &headers[0])
        };
        h.sbits = val
            .next_required_dcp0001_pos_difficulty(&mem, Some(&prev), &[])
            .expect("sdiff")
            .0;
        mine_v2(&mut h, &pow_lim);
        mem.push(h);
        headers.push(h);
        prev = h;
    }

    // Valid chain: 20 main headers + 20 sidechain headers validated against Go.
    check_difficulty_against_go(
        &mut oracle,
        "simnet_valid",
        "simnet",
        &params,
        Value::Null,
        &headers[..20],
        &headers[20..],
        0,
        Some(&headers[19]),
    );

    // Tampered bits -> exact ErrUnexpectedDifficulty (ASERT) match.
    let mut bad_bits = headers[20..].to_vec();
    bad_bits[5].bits ^= 1;
    check_difficulty_against_go(
        &mut oracle,
        "simnet_bad_bits",
        "simnet",
        &params,
        Value::Null,
        &headers[..20],
        &bad_bits,
        0,
        None,
    );

    // Tampered PoS sbits -> exact invalid PoS difficulty text match.
    let mut bad_sbits = headers[20..].to_vec();
    bad_sbits[3].sbits += 1;
    mine_v2(&mut bad_sbits[3], &pow_lim);
    check_difficulty_against_go(
        &mut oracle,
        "simnet_bad_sbits",
        "simnet",
        &params,
        Value::Null,
        &headers[..20],
        &bad_sbits,
        0,
        None,
    );

    // Tampered height -> exact height mismatch error match.
    let mut bad_height = headers[20..].to_vec();
    bad_height[2].height += 1;
    check_difficulty_against_go(
        &mut oracle,
        "simnet_bad_height",
        "simnet",
        &params,
        Value::Null,
        &headers[..20],
        &bad_height,
        0,
        None,
    );
}

#[test]
fn regnet_ema_difficulty_matches_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    // Unmodified RegNetParams(): BLAKE256 EMA (window 8, 4 windows), including
    // a negative timestamp delta across a window boundary.
    let params = regnet_params();
    let pow_lim = pow_limit_big(&params);
    let val = DifficultyValidator::new(params.clone()).expect("validator");
    let mut mem = MemChain::new(params.genesis_block.header);

    let mut headers = Vec::new();
    let mut prev = params.genesis_block.header;
    let mut ts = prev.timestamp;
    for height in 1..=40u32 {
        ts = if height == 24 {
            ts.saturating_sub(300)
        } else {
            ts + 1 + (height % 4)
        };
        let mut h = zero_header();
        h.version = 9;
        h.prev_block = prev.block_hash();
        h.height = height;
        h.timestamp = ts;
        h.bits = val
            .calc_next_blake256_diff(&mem, &prev, &[], i64::from(ts))
            .expect("ema");
        mine_v1(&mut h, &pow_lim);
        mem.push(h);
        headers.push(h);
        prev = h;
    }

    check_difficulty_against_go(
        &mut oracle,
        "regnet_ema_valid",
        "regnet",
        &params,
        Value::Null,
        &headers[..16],
        &headers[16..],
        0,
        Some(&headers[15]),
    );

    // Wrong bits at retarget -> exact ErrUnexpectedDifficulty (EMA) match.
    let mut bad_bits = headers[16..].to_vec();
    bad_bits[0].bits ^= 1;
    check_difficulty_against_go(
        &mut oracle,
        "regnet_ema_bad_bits",
        "regnet",
        &params,
        Value::Null,
        &headers[..16],
        &bad_bits,
        0,
        None,
    );
}

#[test]
fn mainnet_and_testnet3_ema_to_asert_transition_matches_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    // Exercise BOTH Net == MainNet (minBlake3BlockVersion == 10, no
    // ReduceMinDifficulty) AND Net == TestNet3 (minBlake3BlockVersion == 11,
    // ReduceMinDifficulty == true, minTestNetTarget clamp, DCP0001 active from
    // height 0) across EMA retarget windows AND the EMA -> DCP0011 ASERT
    // transition (including candidate-anchor discovery, cached anchor reuse,
    // and EMA fallback for lower block version).
    for (net_name, mut params, blake3_ver) in [
        ("mainnet", mainnet_params(), 10i32),
        ("testnet3", testnet3_params(), 11i32),
    ] {
        // Scale window sizes and pow limit identically on both Go and Rust so
        // we mine real valid BLAKE256 + BLAKE3 headers in milliseconds while
        // running unmodified MainNet / TestNet3 network logic.
        let sim = simnet_params();
        let easy_bits = sim.pow_limit_bits;
        params.pow_limit_bits = sim.pow_limit_bits;
        params.pow_limit = sim.pow_limit;
        params.genesis_block.header.bits = easy_bits;
        params.genesis_hash = params.genesis_block.header.block_hash();
        params.work_diff_window_size = 8;
        params.work_diff_windows = 4;
        params.work_diff_v2_blake3_start_bits = easy_bits;
        params.stake_validation_height = 8;
        params.rule_change_activation_interval = 8;
        params.stake_diff_window_size = 8;
        params.coinbase_maturity = 4;
        params.ticket_maturity = 4;
        params.ticket_pool_size = 16;

        let overrides = json!({
            "use_simnet_pow_limit": true,
            "work_diff_window_size": 8,
            "work_diff_windows": 4,
            "work_diff_v2_blake3_start_bits": easy_bits,
            "stake_validation_height": 8,
            "rule_change_activation_interval": 8,
            "stake_diff_window_size": 8,
            "coinbase_maturity": 4,
            "ticket_maturity": 4,
            "ticket_pool_size": 16,
        });

        let pow_lim = pow_limit_big(&params);
        let val = DifficultyValidator::new(params.clone()).expect("validator");
        let mut mem = MemChain::new(params.genesis_block.header);

        // firstPossibleActivationHeight = svh + 2*rcai = 8 + 16 = 24.
        // Anchor for activation at height 24 is height 23 (version >= blake3_ver).
        // Heights 1..=23: BLAKE256 EMA (with testnet3 min-diff reduction on height 11).
        // Heights 24..=36: BLAKE3 ASERT anchored at height 23!
        let mut headers = Vec::new();
        let mut prev = params.genesis_block.header;
        let mut ts = prev.timestamp;
        let ema_step = (params.target_timespan_secs / params.work_diff_window_size) as u32;
        let asert_step = params.target_time_per_block_secs as u32;
        for height in 1..=36u32 {
            if net_name == "testnet3" && height == 11 {
                ts += (params.min_diff_reduction_time_secs as u32) + 5;
            } else if height < 24 {
                // Slightly faster than target on window 1 so EMA retargets
                // non-trivially while staying easy to mine in debug builds.
                ts += if height <= 8 {
                    ema_step - 30
                } else {
                    ema_step + 15
                };
            } else {
                ts += asert_step + (height % 3) * 10;
            }
            let mut h = zero_header();
            h.version = if height >= 20 {
                blake3_ver
            } else {
                blake3_ver - 1
            };
            h.prev_block = prev.block_hash();
            h.height = height;
            h.timestamp = ts;
            h.fresh_stake = if height > 4 { (height % 3) as u8 } else { 0 };
            h.pool_size = if height > 8 { 20 + height } else { 0 };
            h.sbits = if DCP0001.active(height as i32, params.net) {
                val.next_required_dcp0001_pos_difficulty(&mem, Some(&prev), &[])
                    .expect("sdiff")
                    .0
            } else {
                params.minimum_stake_diff
            };

            if height < 24 {
                h.bits = val
                    .calc_next_blake256_diff(&mem, &prev, &[], i64::from(ts))
                    .expect("ema");
                mine_v1(&mut h, &pow_lim);
            } else {
                let anchor = &headers[22]; // height 23
                h.bits = val.calc_next_blake3_diff_from_anchor(&prev, anchor);
                mine_v2(&mut h, &pow_lim);
            }
            mem.push(h);
            headers.push(h);
            prev = h;
        }

        // Validate across the EMA -> ASERT transition (main = 1..=16, side = 17..=36).
        check_difficulty_against_go(
            &mut oracle,
            &format!("{net_name}_ema_to_asert_valid"),
            net_name,
            &params,
            overrides.clone(),
            &headers[..16],
            &headers[16..],
            0,
            Some(&headers[15]),
        );

        // Verify a header at height 25 with version < minBlake3BlockVersion
        // falls back to EMA (and fails if given ASERT-only bits when they differ,
        // or fails with wrong bits giving EMA error text).
        let mut bad_ema_fallback = headers[16..].to_vec();
        bad_ema_fallback[9].version = blake3_ver - 1;
        bad_ema_fallback[9].bits ^= 1;
        check_difficulty_against_go(
            &mut oracle,
            &format!("{net_name}_version_below_min_falls_back_to_ema"),
            net_name,
            &params,
            overrides.clone(),
            &headers[..16],
            &bad_ema_fallback,
            0,
            None,
        );

        // Wrong ASERT bits right at the transition block (height 24, index 7 in
        // side slice 17..=36) -> exact unexpected difficulty error match.
        let mut bad_asert_bits = headers[16..].to_vec();
        bad_asert_bits[7].bits ^= 1;
        mine_v2(&mut bad_asert_bits[7], &pow_lim);
        check_difficulty_against_go(
            &mut oracle,
            &format!("{net_name}_asert_transition_bad_bits"),
            net_name,
            &params,
            overrides.clone(),
            &headers[..16],
            &bad_asert_bits,
            0,
            None,
        );

        // Tampered BLAKE3 PoW post-transition (height 30, index 13 in side
        // slice 17..=36) -> exact PoW rejection match on both networks.
        let mut bad_blake3_pow = headers[16..].to_vec();
        // Force a non-matching nonce against a tight target so BLAKE3 PoW fails.
        bad_blake3_pow[13].bits = 0x1d00_ffff;
        check_difficulty_against_go(
            &mut oracle,
            &format!("{net_name}_asert_post_transition_bad_pow"),
            net_name,
            &params,
            overrides,
            &headers[..16],
            &bad_blake3_pow,
            0,
            None,
        );
    }
}

#[test]
fn unmodified_mainnet_and_testnet3_pow_and_sdiff_match_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    for (net_name, params) in [
        ("mainnet", mainnet_params()),
        ("testnet3", testnet3_params()),
    ] {
        let genesis = params.genesis_block.header;
        let mut h1 = zero_header();
        h1.version = 1;
        h1.prev_block = genesis.block_hash();
        h1.height = 1;
        h1.timestamp = genesis.timestamp + (params.target_time_per_block_secs as u32);
        h1.bits = genesis.bits;
        h1.sbits = params.minimum_stake_diff;

        // Unmined header at real mainnet/testnet3 target -> deterministic PoW
        // rejection; also compares NextStakeDifficultyAfterHeader on genesis.
        check_difficulty_against_go(
            &mut oracle,
            &format!("{net_name}_unmodified_pow_reject"),
            net_name,
            &params,
            Value::Null,
            &[],
            &[h1],
            0,
            Some(&genesis),
        );
    }
}
