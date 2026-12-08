// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Differential tests against `tools/oracle/cmd/staking` (Go `dcrwallet 54b85b33`,
//! `blockchain/stake/v5`, `blockchain/standalone/v2`, `txscript/v4`) and unit
//! tests covering spec 11 §11 vectors:
//! - `make_ticket` (P2PKH / P2SH / expiry) byte-equality with Go
//! - `create_unsigned_vote` + `append_treasury_votes` (3 subsidy variants; 0,
//!   1, 2, 3, 7 treasury votes; 8-vote consensus cap per OQ7 (a))
//! - `stake_pool_ticket_fee` & `valid_pool_fee_rate` boundary vectors
//! - `dcp0010_active` / `dcp0012_active` truth tables
//! - `fee_jitter` boundary table
//! - `create_vsp_payment` three output/dust/Q43 regimes.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small amounts, heights, and vector indices"
)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_stake::{check_ssgen, is_ssgen, is_sstx};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
use purse_chain::{AgendaInfo, AgendaStatus, DeploymentsQuerier, dcp0010_active, dcp0012_active};
use purse_dcrutil::Amount;
use purse_snacl::{Limits, OsRandom};
use purse_testutil::oracle_or_skip;
use purse_txrules::poolfees::{stake_pool_ticket_fee, valid_pool_fee_rate};
use purse_wallet::{
    Config, Ctx, IMMATURE_JITTER, Input, LIVE_JITTER, MAX_TREASURY_VOTES_PER_SSGEN, UNMINED_JITTER,
    VoteBits, Wallet, append_treasury_votes, create, create_unsigned_vote, fee_jitter, make_ticket,
    prng_source,
};
use serde_json::json;
use support::memory_store;

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn params_for(net: &str) -> Params {
    match net {
        "mainnet" => mainnet_params(),
        "testnet3" => testnet3_params(),
        "simnet" => simnet_params(),
        "regnet" => regnet_params(),
        other => panic!("unknown net {other}"),
    }
}

fn tx_hex(tx: &MsgTx) -> String {
    let mut buf = Vec::new();
    tx.encode_into(&mut buf).expect("encode tx");
    hex_encode(&buf)
}

#[test]
fn oracle_make_ticket_byte_equal() {
    let Some(mut oracle) = oracle_or_skip("staking") else {
        return;
    };

    let split_hash = Hash([0x33; 32]);
    let vote_h160 = [0x11u8; 20];
    let commit_h160 = [0x22u8; 20];

    let cases = [
        ("mainnet", false, false, 150_000_000_000i64, 2980i64, 0u32),
        (
            "mainnet",
            true,
            true,
            150_000_000_000i64,
            2980i64,
            900_144u32,
        ),
        (
            "testnet3",
            false,
            true,
            25_000_000_000i64,
            2980i64,
            1_200_000u32,
        ),
        ("simnet", false, false, 200_000_000i64, 2980i64, 64u32),
        ("simnet", true, false, 500_000_000i64, 5960i64, 128u32),
    ];

    for (net, vote_p2sh, commit_p2sh, ticket_cost, ticket_fee, expiry) in cases {
        let params = params_for(net);
        let split_value = ticket_cost + ticket_fee;
        let addr_vote = if vote_p2sh {
            Address::ScriptHashV0 {
                net_id: params.script_hash_addr_id,
                hash: vote_h160,
            }
        } else {
            Address::PubKeyHashEcdsaSecp256k1V0 {
                net_id: params.pub_key_hash_addr_id,
                hash: vote_h160,
            }
        };
        let addr_commit = if commit_p2sh {
            Address::ScriptHashV0 {
                net_id: params.script_hash_addr_id,
                hash: commit_h160,
            }
        } else {
            Address::PubKeyHashEcdsaSecp256k1V0 {
                net_id: params.pub_key_hash_addr_id,
                hash: commit_h160,
            }
        };
        let input = Input {
            outpoint: OutPoint {
                hash: split_hash,
                index: 2,
                tree: TX_TREE_REGULAR,
            },
            prev_out: TxOut {
                value: split_value,
                version: 0,
                pk_script: Vec::new(),
            },
        };
        let mut mtx = make_ticket(
            &params,
            &input,
            &addr_vote,
            &addr_commit,
            Amount(ticket_cost),
        )
        .expect("make_ticket");
        mtx.expiry = expiry;

        let go = oracle.call(
            "make_ticket",
            json!({
                "network": net,
                "split_hash": split_hash.to_string(),
                "split_index": 2,
                "split_value": split_value,
                "vote_hash160_hex": hex_encode(&vote_h160),
                "vote_is_p2sh": vote_p2sh,
                "commit_hash160_hex": hex_encode(&commit_h160),
                "commit_is_p2sh": commit_p2sh,
                "ticket_cost": ticket_cost,
                "expiry": expiry,
            }),
        );

        assert_eq!(tx_hex(&mtx), go["tx_hex"].as_str().unwrap(), "case {net}");
        assert_eq!(
            mtx.tx_hash().to_string(),
            go["tx_hash"].as_str().unwrap(),
            "hash {net}"
        );
        assert!(is_sstx(&mtx));
        assert!(go["is_sstx"].as_bool().unwrap());
    }
}

#[test]
fn oracle_create_unsigned_vote_and_treasury_votes_byte_equal() {
    let Some(mut oracle) = oracle_or_skip("staking") else {
        return;
    };

    let split_hash = Hash([0x44; 32]);
    let block_hash = Hash([0x77; 32]);
    let vote_h160 = [0x12u8; 20];
    let commit_h160 = [0x34u8; 20];

    // Check all 3 subsidy split variants + 0, 1, 2, 3, 7 treasury votes.
    let cases = [
        ("mainnet", 100_000i32, false, false, 0usize, 11u32),
        ("mainnet", 650_000i32, true, false, 1usize, 11u32),
        ("mainnet", 800_000i32, true, true, 2usize, 11u32),
        ("testnet3", 900_000i32, true, true, 3usize, 12u32),
        ("simnet", 64i32, true, true, 7usize, 12u32),
    ];

    for (net, block_height, dcp10, dcp12, tv_count, vote_ver) in cases {
        let params = params_for(net);
        let addr_vote = Address::PubKeyHashEcdsaSecp256k1V0 {
            net_id: params.pub_key_hash_addr_id,
            hash: vote_h160,
        };
        let addr_commit = Address::PubKeyHashEcdsaSecp256k1V0 {
            net_id: params.pub_key_hash_addr_id,
            hash: commit_h160,
        };
        let ticket_cost = 500_000_000i64;
        let input = Input {
            outpoint: OutPoint {
                hash: split_hash,
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            prev_out: TxOut {
                value: ticket_cost + 2980,
                version: 0,
                pk_script: Vec::new(),
            },
        };
        let ticket = make_ticket(
            &params,
            &input,
            &addr_vote,
            &addr_commit,
            Amount(ticket_cost),
        )
        .unwrap();
        let ticket_hash = ticket.tx_hash();
        let vote_bits = VoteBits {
            bits: 0x0001 | 0x0004,
            extended_bits: vote_ver.to_le_bytes().to_vec(),
        };

        let mut vote = create_unsigned_vote(
            &ticket_hash,
            &ticket,
            block_height,
            &block_hash,
            &vote_bits,
            &params,
            dcp10,
            dcp12,
        )
        .expect("create_unsigned_vote");

        let mut rust_tvs = Vec::new();
        let mut go_tvs = Vec::new();
        for idx in 0..tv_count {
            let mut h = [0u8; 32];
            h[0] = (idx as u8) + 1;
            h[31] = 0xa0 + (idx as u8);
            let hash = Hash(h);
            let policy = if idx % 2 == 0 { 1u8 } else { 2u8 };
            rust_tvs.push((hash, policy));
            go_tvs.push(json!({
                "tspend_hash": hash.to_string(),
                "policy": policy,
            }));
        }
        let added = append_treasury_votes(&mut vote, &rust_tvs).expect("append_treasury_votes");
        assert_eq!(added, tv_count);

        let go = oracle.call(
            "create_unsigned_vote",
            json!({
                "network": net,
                "ticket_hex": tx_hex(&ticket),
                "block_height": block_height,
                "block_hash": block_hash.to_string(),
                "vote_bits": vote_bits.bits,
                "extended_hex": hex_encode(&vote_bits.extended_bits),
                "dcp0010_active": dcp10,
                "dcp0012_active": dcp12,
                "treasury_votes": go_tvs,
            }),
        );

        assert_eq!(
            tx_hex(&vote),
            go["tx_hex"].as_str().unwrap(),
            "vote bytes mismatch for {net} tv_count={tv_count}"
        );
        assert_eq!(
            vote.tx_hash().to_string(),
            go["tx_hash"].as_str().unwrap(),
            "vote hash mismatch"
        );
        assert_eq!(vote.tx_in[0].value_in, go["subsidy"].as_i64().unwrap());
        assert!(check_ssgen(&vote).is_ok());
        assert!(go["is_ssgen"].as_bool().unwrap());
    }

    // OQ7 (a): 8 treasury votes exceeds MaxDataCarrierSize = 256. Go produces
    // an invalid SSGen (`is_ssgen == false`), while Rust caps at 7 and remains valid.
    let params = simnet_params();
    let addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [0x55; 20],
    };
    let ticket = make_ticket(
        &params,
        &Input {
            outpoint: OutPoint {
                hash: split_hash,
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            prev_out: TxOut {
                value: 200_002_980,
                version: 0,
                pk_script: Vec::new(),
            },
        },
        &addr,
        &addr,
        Amount(200_000_000),
    )
    .unwrap();
    let vote_bits = VoteBits {
        bits: 1,
        extended_bits: 12u32.to_le_bytes().to_vec(),
    };
    let mut vote8 = create_unsigned_vote(
        &ticket.tx_hash(),
        &ticket,
        64,
        &block_hash,
        &vote_bits,
        &params,
        true,
        true,
    )
    .unwrap();
    let mut eight_tvs = Vec::new();
    let mut go_eight_tvs = Vec::new();
    for idx in 0..8u8 {
        let h = Hash([idx + 1; 32]);
        eight_tvs.push((h, 1u8));
        go_eight_tvs.push(json!({"tspend_hash": h.to_string(), "policy": 1}));
    }
    let appended = append_treasury_votes(&mut vote8, &eight_tvs).unwrap();
    assert_eq!(appended, MAX_TREASURY_VOTES_PER_SSGEN);
    assert!(
        is_ssgen(&vote8),
        "capped 7-vote SSGen stays consensus-valid"
    );

    let go8 = oracle.call(
        "create_unsigned_vote",
        json!({
            "network": "simnet",
            "ticket_hex": tx_hex(&ticket),
            "block_height": 64,
            "block_hash": block_hash.to_string(),
            "vote_bits": 1,
            "extended_hex": hex_encode(&12u32.to_le_bytes()),
            "dcp0010_active": true,
            "dcp0012_active": true,
            "treasury_votes": go_eight_tvs,
        }),
    );
    assert!(
        !go8["is_ssgen"].as_bool().unwrap(),
        "Go uncapped 8-tspend vote is rejected by CheckSSGen"
    );
}

#[test]
fn oracle_stake_pool_ticket_fee_and_valid_rate_parity() {
    // Go's `txrules.StakePoolTicketFee` initializes a process-global
    // `subsidyCache` once on the first call (spec 11 §3.12 / QK-0269), so use
    // one oracle process per network to get Go's true per-network answer.
    type PoolFeeCase = (i64, i64, i32, f64, bool, bool);
    let groups: &[(&str, &[PoolFeeCase])] = &[
        (
            "mainnet",
            &[
                (100_000_000_000, 2980, 100_000, 0.0099, false, false),
                (100_000_000_000, 2980, 650_000, 0.01, true, false),
                (100_000_000_000, 10_000, 800_000, 0.29, true, true),
                (123_456_789_000, 2980, 800_000, 1.15, true, true),
            ],
        ),
        (
            "testnet3",
            &[(25_000_000_000, 2980, 900_000, 2.59, true, true)],
        ),
        (
            "simnet",
            &[
                (200_000_000, 2980, 64, 5.0, true, true),
                (200_000_000, 2980, 64, 100.0, true, false),
                (200_000_000, 2980, 64, 100.01, false, false),
            ],
        ),
    ];

    for &(net, cases) in groups {
        let Some(mut oracle) = oracle_or_skip("staking") else {
            return;
        };
        let params = params_for(net);
        for &(sdiff, relay_fee, height, pool_fee, dcp10, dcp12) in cases {
            let fee = stake_pool_ticket_fee(
                Amount(sdiff),
                Amount(relay_fee),
                height,
                pool_fee,
                &params,
                dcp10,
                dcp12,
            )
            .expect("stake_pool_ticket_fee");
            let valid = valid_pool_fee_rate(pool_fee);

            let go = oracle.call(
                "stake_pool_ticket_fee",
                json!({
                    "network": net,
                    "stake_diff": sdiff,
                    "relay_fee": relay_fee,
                    "height": height,
                    "pool_fee": pool_fee,
                    "dcp0010_active": dcp10,
                    "dcp0012_active": dcp12,
                }),
            );

            assert_eq!(
                fee.0,
                go["fee"].as_i64().unwrap(),
                "fee for {net} {pool_fee}"
            );
            assert_eq!(
                valid,
                go["valid"].as_bool().unwrap(),
                "valid_rate for {pool_fee}"
            );
        }
    }
}

struct StaticDeployments(BTreeMap<String, AgendaInfo>);

impl DeploymentsQuerier for StaticDeployments {
    fn deployments(&self) -> Result<BTreeMap<String, AgendaInfo>, purse_errors::AnyError> {
        Ok(self.0.clone())
    }
}

#[test]
fn oracle_deployments_active_truth_tables() {
    let Some(mut oracle) = oracle_or_skip("staking") else {
        return;
    };

    let statuses = [
        ("defined", AgendaStatus::Defined),
        ("started", AgendaStatus::Started),
        ("lockedin", AgendaStatus::LockedIn),
        ("active", AgendaStatus::Active),
        ("failed", AgendaStatus::Failed),
    ];

    for net in ["mainnet", "testnet3", "simnet", "regnet"] {
        let params = params_for(net);
        let rcai = params.rule_change_activation_interval as i32;
        let since = rcai;
        for &(status_str, status_enum) in &statuses {
            for delta in [-1, 0, 1] {
                let height = since + rcai - 1 + delta;
                let mut map = BTreeMap::new();
                map.insert(
                    "changesubsidysplit".to_string(),
                    AgendaInfo {
                        status: status_enum,
                        since: i64::from(since),
                    },
                );
                map.insert(
                    "changesubsidysplitr2".to_string(),
                    AgendaInfo {
                        status: status_enum,
                        since: i64::from(since),
                    },
                );
                let q = StaticDeployments(map);
                let r10 = dcp0010_active(height, &params, Some(&q)).unwrap();
                let r12 = dcp0012_active(height, &params, Some(&q)).unwrap();

                let go = oracle.call(
                    "deployments_active",
                    json!({
                        "network": net,
                        "height": height,
                        "agendas": {
                            "changesubsidysplit": { "status": status_str, "since": since },
                            "changesubsidysplitr2": { "status": status_str, "since": since },
                        },
                    }),
                );
                assert_eq!(
                    r10,
                    go["dcp0010"].as_bool().unwrap(),
                    "dcp0010 net={net} status={status_str} delta={delta}"
                );
                assert_eq!(
                    r12,
                    go["dcp0012"].as_bool().unwrap(),
                    "dcp0012 net={net} status={status_str} delta={delta}"
                );
            }
        }
    }
}

#[test]
fn fee_jitter_table_matches_spec() {
    let block_time = Duration::from_secs(300); // mainnet 5 min
    // Unmined (live=0, expiry=0)
    assert_eq!(fee_jitter(100, 0, 0, block_time), UNMINED_JITTER);
    // Immature far from live (capped at 1h)
    assert_eq!(fee_jitter(100, 357, 41_317, block_time), IMMATURE_JITTER);
    // Immature 3 blocks from live (3 * 5min = 15min)
    assert_eq!(
        fee_jitter(354, 357, 41_317, block_time),
        Duration::from_secs(900)
    );
    // Live (tip >= live && tip < expiry)
    assert_eq!(fee_jitter(357, 357, 41_317, block_time), LIVE_JITTER);
    assert_eq!(fee_jitter(41_316, 357, 41_317, block_time), LIVE_JITTER);
    // Past expiry (tip >= expiry)
    assert_eq!(fee_jitter(41_317, 357, 41_317, block_time), UNMINED_JITTER);
}

fn open_simnet_wallet() -> Arc<Wallet> {
    let store = Arc::new(memory_store());
    let params = simnet_params();
    create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(&[0x42; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let cfg = Config {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        vsp_max_fee: Amount(20_000_000),
        ..Config::default()
    };
    let w = Wallet::open(
        store,
        params,
        b"pub",
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap();
    w.unlock(b"priv", None).unwrap();
    Arc::new(w)
}

fn fund_unmined(w: &Wallet, values: &[i64]) -> Vec<Input> {
    let ctx = Ctx::background();
    let addr = w
        .new_external_address(&ctx, 0, purse_wallet::GapPolicy::Error)
        .unwrap();
    let (ver, pk) = addr.payment_script();
    let tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x99; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: values.iter().sum::<i64>() + 10_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: values
            .iter()
            .map(|&v| TxOut {
                value: v,
                version: ver,
                pk_script: pk.clone(),
            })
            .collect(),
        ..MsgTx::default()
    };
    w.add_transaction(&ctx, &tx).unwrap();
    let hash = tx.tx_hash();
    tx.tx_out
        .into_iter()
        .enumerate()
        .map(|(i, prev_out)| Input {
            outpoint: OutPoint {
                hash,
                index: i as u32,
                tree: TX_TREE_REGULAR,
            },
            prev_out,
        })
        .collect()
}

#[test]
fn create_vsp_payment_three_regimes_and_insufficient() {
    let w = open_simnet_wallet();
    let ctx = Ctx::background();
    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0xab; 20],
    };

    // Three funding UTXOs:
    // 0: 1_000_000 (fee 100_000 -> change well above dust -> 2 outputs)
    // 1: 105_000   (fee 100_000 -> change below dust ~2460 < 6030 -> 1 output)
    // 2: 100_500   (fee 100_000 -> input < fee + mining_fee -> Q43 negative change -> 1 output)
    // 3: 50_000    (fee 100_000 -> input < fee -> error)
    let inputs = fund_unmined(&w, &[1_000_000, 105_000, 100_500, 50_000]);

    // Regime 1: change above dust -> 2 outputs, signed, unpublished.
    let mut tx1 = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: inputs[0].outpoint,
            sequence: u32::MAX,
            value_in: inputs[0].prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        ..MsgTx::default()
    };
    let mut prng = Prng::from_seed([1; 32]);
    w.create_vsp_payment_with(
        &ctx,
        &mut tx1,
        Amount(100_000),
        &fee_addr,
        0,
        0,
        &mut prng_source(&mut prng),
    )
    .expect("regime 1");
    assert_eq!(tx1.tx_out.len(), 2, "fee + change");
    assert!(!tx1.tx_in[0].signature_script.is_empty());
    assert!(tx1.tx_out.iter().any(|o| o.value == 100_000));
    let (found, missing, err) = w.get_transactions_by_hashes(&[tx1.tx_hash()]);
    assert!(err.is_none() && missing.is_empty() && found.len() == 1);

    // Regime 2: change below dust -> 1 output (fee only).
    let mut tx2 = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: inputs[1].outpoint,
            sequence: u32::MAX,
            value_in: inputs[1].prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        ..MsgTx::default()
    };
    w.create_vsp_payment_with(
        &ctx,
        &mut tx2,
        Amount(100_000),
        &fee_addr,
        0,
        0,
        &mut prng_source(&mut prng),
    )
    .expect("regime 2");
    assert_eq!(tx2.tx_out.len(), 1, "dust change dropped");
    assert_eq!(tx2.tx_out[0].value, 100_000);

    // Regime 3 (Q43 / OQ8 (a)): fee <= input < fee + mining_fee -> 1 output, succeeds.
    let mut tx3 = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: inputs[2].outpoint,
            sequence: u32::MAX,
            value_in: inputs[2].prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        ..MsgTx::default()
    };
    w.create_vsp_payment_with(
        &ctx,
        &mut tx3,
        Amount(100_000),
        &fee_addr,
        0,
        0,
        &mut prng_source(&mut prng),
    )
    .expect("regime 3 (Q43)");
    assert_eq!(tx3.tx_out.len(), 1);
    assert_eq!(tx3.tx_out[0].value, 100_000);

    // Insufficient input: input < fee -> error.
    let mut tx4 = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: inputs[3].outpoint,
            sequence: u32::MAX,
            value_in: inputs[3].prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        ..MsgTx::default()
    };
    let err = w
        .create_vsp_payment(&ctx, &mut tx4, Amount(100_000), &fee_addr, 0, 0)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("not enough input value to pay fee"),
        "unexpected err: {err}"
    );
}
