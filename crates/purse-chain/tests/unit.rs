// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Unit tests for `validate`, `deployments`, `checkpoints`, and `difficulty`,
//! covering edge cases and Rule 2 panic-to-error conversions (`is_ancestor_of`
//! nil safety per QK-0227, duplicate deployment IDs in `DifficultyValidator`,
//! negative EMA timestamp deltas, and testnet3 max-diff activation at 962,928).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small heights and timestamps"
)]

use std::collections::BTreeMap;

use dcroxide_chaincfg::{mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_wire::{BlockHeader, CurrencyNet, MAX_BLOCK_HEADER_PAYLOAD};
use purse_chain::{
    BlockNode, DCP0001, DCP0002, DCP0003, DifficultyValidator, HeaderSource, TESTNET2_NET,
    TESTNET3_BLOCK_962928_HEIGHT, TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT, bad_checkpoint,
    calc_next_stake_diff_v2, calc_want_height, checkpoint_hash, checkpoint_heights,
    estimate_supply, pre_dcp0005_cfilter_hash,
};
use purse_errors::{AnyError, Kind, e};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header decodes")
        .0
}

struct MemHeaders {
    by_hash: BTreeMap<Hash, BlockHeader>,
    by_height: BTreeMap<i32, Hash>,
}

impl MemHeaders {
    fn new(genesis: BlockHeader) -> Self {
        let mut s = Self {
            by_hash: BTreeMap::new(),
            by_height: BTreeMap::new(),
        };
        s.insert(genesis);
        s
    }

    fn insert(&mut self, h: BlockHeader) -> Hash {
        let hash = h.block_hash();
        self.by_hash.insert(hash, h);
        self.by_height.insert(h.height as i32, hash);
        hash
    }
}

impl HeaderSource for MemHeaders {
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

#[test]
fn duplicate_deployment_id_returns_invalid_error_not_panic() {
    let mut params = simnet_params();
    let dup = params.deployments[0].1[0].clone();
    params.deployments[0].1.push(dup);
    let err = DifficultyValidator::new(params).expect_err("duplicate ID must fail");
    assert!(err.is_kind(Kind::Invalid));
    assert!(err.to_string().contains("reused deployment ID"));
}

#[test]
fn is_ancestor_of_returns_false_instead_of_panicking_when_node_above_target() {
    // QK-0227 / ADR-0017 S1: node.height > target.height causes
    // ancestorHeaderAtHeight to return nil, which panics in Go's isAncestorOf.
    let params = simnet_params();
    let src = MemHeaders::new(params.genesis_block.header);
    let val = DifficultyValidator::new(params).expect("validator");

    let mut target = zero_header();
    target.height = 5;
    let mut higher_node = zero_header();
    higher_node.height = 10;

    assert!(
        !val.is_ancestor_of(&src, &higher_node, &target, &[])
            .expect("must not error or panic")
    );
}

#[test]
fn hardcoded_deployments_match_network_tables() {
    assert!(!DCP0001.active(149_247, CurrencyNet::MAIN_NET));
    assert!(DCP0001.active(149_248, CurrencyNet::MAIN_NET));
    assert!(!DCP0001.active(46_127, TESTNET2_NET));
    assert!(DCP0001.active(46_128, TESTNET2_NET));
    assert!(DCP0001.active(0, CurrencyNet::TEST_NET3));
    assert!(DCP0001.active(0, CurrencyNet::SIM_NET));
    assert!(!DCP0001.active(1_000_000, CurrencyNet::REG_NET));

    assert!(!DCP0002.active(189_567, CurrencyNet::MAIN_NET));
    assert!(DCP0002.active(189_568, CurrencyNet::MAIN_NET));
    assert!(!DCP0003.active(151_967, TESTNET2_NET));
    assert!(DCP0003.active(151_968, TESTNET2_NET));
}

#[test]
fn checkpoints_and_pre_dcp0005_cfilter_hashes() {
    let ckpt = checkpoint_hash(CurrencyNet::TEST_NET3, TESTNET3_BLOCK_962928_HEIGHT)
        .expect("testnet3 checkpoint");
    assert!(!bad_checkpoint(
        CurrencyNet::TEST_NET3,
        &ckpt,
        TESTNET3_BLOCK_962928_HEIGHT
    ));
    assert!(bad_checkpoint(
        CurrencyNet::TEST_NET3,
        &Hash::ZERO,
        TESTNET3_BLOCK_962928_HEIGHT
    ));
    assert!(checkpoint_hash(CurrencyNet::MAIN_NET, TESTNET3_BLOCK_962928_HEIGHT).is_none());
    assert_eq!(
        checkpoint_heights(CurrencyNet::TEST_NET3),
        &[TESTNET3_BLOCK_962928_HEIGHT]
    );
    assert!(checkpoint_heights(CurrencyNet::MAIN_NET).is_empty());

    let main_cf: Hash = "f95e09f9ded38f8d6c32e5158a1f286633881393659218c63f5ab0fc86b36c83"
        .parse()
        .unwrap();
    let tn3_cf: Hash = "619c08f5adda6f834212bbdaee3002fdc4efed731477af6c0fed490bbe2488d0"
        .parse()
        .unwrap();
    assert!(pre_dcp0005_cfilter_hash(CurrencyNet::MAIN_NET, &main_cf).is_ok());
    assert!(pre_dcp0005_cfilter_hash(CurrencyNet::TEST_NET3, &tn3_cf).is_ok());
    assert!(pre_dcp0005_cfilter_hash(CurrencyNet::SIM_NET, &Hash::ZERO).is_err());
}

#[test]
fn calc_want_height_and_supply_and_stake_diff_sanity() {
    let mp = mainnet_params();
    assert_eq!(
        calc_want_height(
            mp.stake_validation_height,
            i64::from(mp.rule_change_activation_interval),
            20_224
        ),
        20_223
    );
    assert_eq!(estimate_supply(&mp, 0), 0);
    assert!(estimate_supply(&mp, 1) > 0);
    assert!(estimate_supply(&mp, 150_000) > estimate_supply(&mp, 1));

    let sdiff = calc_next_stake_diff_v2(&mp, 150_000, mp.minimum_stake_diff, 40_960, 40_960);
    assert!(sdiff >= mp.minimum_stake_diff);
}

#[test]
fn ema_handles_negative_time_delta_and_testnet3_max_diff_height() {
    // Regnet uses EMA (window 8, 4 windows). Build 32 blocks with a negative
    // timestamp delta across one window to exercise Euclidean division.
    let params = regnet_params();
    let mut src = MemHeaders::new(params.genesis_block.header);
    let val = DifficultyValidator::new(params.clone()).expect("validator");

    let mut prev = params.genesis_block.header;
    let mut prev_hash = prev.block_hash();
    let mut ts = prev.timestamp;
    for height in 1..=32u32 {
        ts = if height == 20 {
            ts.saturating_sub(600)
        } else {
            ts + 1
        };
        let mut h = zero_header();
        h.version = 1;
        h.prev_block = prev_hash;
        h.height = height;
        h.timestamp = ts;
        h.bits = val
            .calc_next_blake256_diff(&src, &prev, &[], i64::from(ts))
            .expect("ema diff");
        prev_hash = src.insert(h);
        prev = h;
    }

    // Confirm testnet3 validator disables ReduceMinDifficulty at height 962,928.
    let tn3 = testnet3_params();
    let tn3_val = DifficultyValidator::new(tn3.clone()).expect("tn3 validator");
    let tn3_src = MemHeaders::new(tn3.genesis_block.header);
    let mut prev_hi = zero_header();
    prev_hi.height = (TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT - 2) as u32;
    prev_hi.bits = 0x1d00_ffff;
    prev_hi.timestamp = 1_700_000_000;
    // Height 962,927 (< 962,928): long elapsed time reduces to pow_limit_bits.
    let reduced = tn3_val
        .calc_next_blake256_diff(
            &tn3_src,
            &prev_hi,
            &[],
            i64::from(prev_hi.timestamp) + tn3.min_diff_reduction_time_secs + 10,
        )
        .expect("reduced");
    assert_eq!(reduced, tn3.pow_limit_bits);

    // Height 962,929 (not a multiple of 144, >= 962,928): ReduceMinDifficulty
    // no longer applies, so bits stay equal to parent's bits.
    let mut prev_post = prev_hi;
    prev_post.height = TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT as u32;
    let kept = tn3_val
        .calc_next_blake256_diff(
            &tn3_src,
            &prev_post,
            &[],
            i64::from(prev_post.timestamp) + tn3.min_diff_reduction_time_secs + 10,
        )
        .expect("kept");
    assert_eq!(kept, prev_post.bits);

    // Empty chain validation succeeds cleanly without panicking.
    assert!(val.validate_header_chain_difficulties(&src, &[], 0).is_ok());
    // Parent not in main chain yields invalid_from == None, Kind::Bug.
    let orphan = BlockNode::new(prev_post, None, None);
    let fail = val
        .validate_header_chain_difficulties(&src, &[orphan], 0)
        .expect_err("orphan parent must fail");
    assert!(fail.invalid_from.is_none());
    assert!(fail.err.is_kind(Kind::Bug));
}
