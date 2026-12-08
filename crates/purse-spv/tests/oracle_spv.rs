// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Differential Go oracle tests (`spv.backoff`) and unit/invariant tests for
//! `purse-spv` (`rescan_block`, `filter_relevant`, `compute_cfilter_need_mask`,
//! `check_tspend`, and `NetworkBackend::stake_difficulty`).

use std::time::Duration;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::{self, schnorr};
use dcroxide_stake::TX_VERSION_TREASURY;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::{SIG_HASH_ALL, calc_signature_hash_checked};
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut,
    TxSerializeType,
};
use purse_ctx::Ctx;
use purse_errors::Kind;
use purse_p2p::{AddrBook, LocalPeer};
use purse_snacl::Limits;
use purse_spv::{
    ERR_STAKE_DIFFICULTY_UNSUPPORTED, Syncer, check_tspend, compute_cfilter_need_mask,
    filter_relevant, next_backoff, rescan_block, verify_tspend_signature,
};
use purse_store::{BirthState, Hash32, Store};
use purse_wallet::{Config as WalletConfig, NetworkBackend, ProcessRandom, RescanFilter, Wallet};
use serde_json::{Value, json};
use std::sync::Arc;

fn spawn_spv_oracle() -> Option<purse_testutil::Oracle> {
    purse_testutil::oracle_or_skip("spv")
}

fn zero_header(height: u32, timestamp: u32) -> BlockHeader {
    let mut h = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .unwrap()
        .0;
    h.height = height;
    h.timestamp = timestamp;
    h
}

fn make_simnet_p2pkh(byte: u8) -> Address {
    let params = simnet_params();
    Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [byte; 20],
    }
}

#[test]
fn oracle_spv_next_backoff_exact_nanos_parity() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };

    // Walk 60 consecutive steps from 0 through the 90 s cap and compare every
    // single nanosecond against Go `spv.nextBackoff`.
    let mut inputs_ns: Vec<i64> = vec![
        0,
        1,
        99,
        100,
        1_000_000_000,
        89_000_000_000,
        120_000_000_000,
    ];
    let mut cur = Duration::ZERO;
    for _ in 0..55 {
        cur = next_backoff(cur);
        inputs_ns.push(cur.as_nanos() as i64);
    }

    let go: Value = oracle.call("spv.backoff", json!({ "durations_ns": inputs_ns }));
    let expected = go["next_ns"].as_array().expect("next_ns array");
    assert_eq!(expected.len(), inputs_ns.len());
    for (inp, exp) in inputs_ns.iter().zip(expected.iter()) {
        let got = next_backoff(Duration::from_nanos(*inp as u64)).as_nanos() as i64;
        assert_eq!(got, exp.as_i64().unwrap(), "mismatch for input_ns={inp}");
    }
    assert_eq!(cur, Duration::from_secs(90));
}

#[test]
fn rescan_block_stake_first_intra_block_chaining_and_coinbase_skip() {
    let params = simnet_params();
    let addr_a = make_simnet_p2pkh(0x11);
    let addr_b = make_simnet_p2pkh(0x22);
    let (_, script_a) = addr_a.payment_script();
    let (_, script_b) = addr_b.payment_script();

    let mut filter = RescanFilter::new(std::slice::from_ref(&addr_a), &[]);

    // Regular tx 0 (coinbase) paying to unrelated addr_b but carrying an input
    // referencing a watched outpoint — MUST NOT match via input because i==0
    // regular skips inputs!
    let watched_op = OutPoint {
        hash: Hash([0xaa; 32]),
        index: 0,
        tree: TX_TREE_REGULAR,
    };
    filter.add_unspent_outpoint(watched_op);

    let coinbase = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: watched_op,
            sequence: u32::MAX,
            value_in: 0,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x01],
        }],
        tx_out: vec![TxOut {
            value: 100_000,
            version: 0,
            pk_script: script_b.clone(),
        }],
        lock_time: 0,
        expiry: 0,
    };

    // Stake tx paying to addr_a (matches, and adds its output outpoint on tree=STAKE).
    let stake_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x33; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 200_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![TxOut {
            value: 150_000,
            version: 0,
            pk_script: script_a.clone(),
        }],
        lock_time: 0,
        expiry: 0,
    };
    let stake_tx_hash = stake_tx.tx_hash();

    // Regular tx 1 paying to addr_a -> adds outpoint (tx1, 0, REGULAR).
    let tx1 = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x44; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 500_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![TxOut {
            value: 400_000,
            version: 0,
            pk_script: script_a,
        }],
        lock_time: 0,
        expiry: 0,
    };
    let tx1_hash = tx1.tx_hash();

    // Regular tx 2 spends tx1's output (newly added in same block pass!) to addr_b.
    let tx2 = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: tx1_hash,
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 400_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![TxOut {
            value: 390_000,
            version: 0,
            pk_script: script_b,
        }],
        lock_time: 0,
        expiry: 0,
    };
    let tx2_hash = tx2.tx_hash();

    let block = MsgBlock {
        header: zero_header(10, 1_760_000_000),
        transactions: vec![coinbase, tx1.clone(), tx2.clone()],
        stransactions: vec![stake_tx],
    };

    let matched = rescan_block(&mut filter, &params, &block);
    let hashes: Vec<Hash> = matched.iter().map(MsgTx::tx_hash).collect();
    // Stake tree comes FIRST, coinbase skipped, tx1 matched, tx2 matched via tx1's new outpoint!
    assert_eq!(hashes, vec![stake_tx_hash, tx1_hash, tx2_hash]);
    // Spent outpoint is NEVER removed from filter.
    assert!(filter.exists_unspent_outpoint(&OutPoint {
        hash: tx1_hash,
        index: 0,
        tree: TX_TREE_REGULAR,
    }));

    // filter_relevant is read-only and matches both input spend and output addr.
    let rel = filter_relevant(&filter, &params, &[tx1, tx2]);
    assert_eq!(rel.len(), 2);
}

#[test]
fn compute_cfilter_need_mask_adr0019_cases() {
    let hdrs = vec![
        zero_header(10, 1000),
        zero_header(11, 1010),
        zero_header(12, 1020),
        zero_header(13, 1030),
    ];

    // 1. Resolved height birthday at 12: blocks 10, 11 skipped; 12, 13 fetched.
    let bs_h = BirthState {
        hash: Hash32([0u8; 32]),
        height: 12,
        time: 0,
        set_from_height: false,
        set_from_time: false,
    };
    let (mask, rbh) = compute_cfilter_need_mask(Some(&bs_h), None, &hdrs);
    assert_eq!(mask, vec![false, false, true, true]);
    assert_eq!(rbh, None);

    // 2. Pending time birthday = 1015: resolves at height 12 (ts=1020 > 1015),
    //    so resolved birthday block is height 11 -> mask = [false, true, true, true]
    //    and resolved_birth_height = Some(11) propagates to next batch!
    let bs_t = BirthState {
        hash: Hash32([0u8; 32]),
        height: 0,
        time: 1015,
        set_from_height: false,
        set_from_time: true,
    };
    let (mask2, rbh2) = compute_cfilter_need_mask(Some(&bs_t), None, &hdrs);
    assert_eq!(mask2, vec![false, true, true, true]);
    assert_eq!(rbh2, Some(11));

    // Subsequent batch with propagated resolved_birth_height = Some(11).
    let next_hdrs = vec![zero_header(14, 1040), zero_header(15, 1050)];
    let (mask3, rbh3) = compute_cfilter_need_mask(Some(&bs_t), rbh2, &next_hdrs);
    assert_eq!(mask3, vec![true, true]);
    assert_eq!(rbh3, Some(11));

    // 3. Pending time birthday still in future -> all false.
    let bs_future = BirthState {
        hash: Hash32([0u8; 32]),
        height: 0,
        time: 9999,
        set_from_height: false,
        set_from_time: true,
    };
    let (mask4, rbh4) = compute_cfilter_need_mask(Some(&bs_future), None, &hdrs);
    assert_eq!(mask4, vec![false, false, false, false]);
    assert_eq!(rbh4, None);
}

#[test]
fn tspend_signature_verification_and_stake_difficulty_error() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::create(&tmp.path().join("wallet.db")).unwrap());
    let mut rng = ProcessRandom;
    let seed = [0x42u8; 32];
    purse_wallet::create(
        &store,
        &params,
        b"public",
        b"private",
        Some(&seed),
        &mut rng,
        &Limits::DEFAULT,
    )
    .unwrap();
    let wallet = Arc::new(
        Wallet::open(
            store,
            params.clone(),
            b"public",
            WalletConfig::default(),
            Box::new(ProcessRandom),
            Limits::DEFAULT,
        )
        .unwrap(),
    );

    // StakeDifficulty must always return Kind::Invalid over wire protocol.
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::new(&params, book, None);
    let syncer = Syncer::new(Arc::clone(&wallet), lp, None);
    let err = syncer.stake_difficulty(&Ctx::background()).unwrap_err();
    assert!(err.is_kind(Kind::Invalid), "got {err:?}");
    assert!(
        err.to_string().contains(ERR_STAKE_DIFFICULTY_UNSUPPORTED),
        "got {err}"
    );

    // Build a syntactically valid v3 tspend signed with a fresh Schnorr key:
    // verify_tspend_signature succeeds, while check_tspend rejects because the
    // random key is not a simnet PiKey.
    let sk = secp256k1::PrivateKey::from_bytes(&[0x19u8; 32]).unwrap();
    let pk = sk.public_key();
    let pk_bytes = pk.serialize_compressed();

    let mut tspend = MsgTx {
        ser_type: TxSerializeType::Full,
        version: TX_VERSION_TREASURY,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::ZERO,
                index: u32::MAX,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 100_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: vec![
            TxOut {
                value: 0,
                version: 0,
                // OP_RETURN + 32-byte push
                pk_script: {
                    let mut s = vec![0x6a, 0x20];
                    s.extend_from_slice(&[0xab; 32]);
                    s
                },
            },
            TxOut {
                value: 99_990_000,
                version: 0,
                // OP_TGEN + P2PKH
                pk_script: {
                    let (_, p2pkh) = make_simnet_p2pkh(0x55).payment_script();
                    let mut s = vec![0xbb];
                    s.extend_from_slice(&p2pkh);
                    s
                },
            },
        ],
        lock_time: 0,
        expiry: 500,
    };

    let sighash = calc_signature_hash_checked(&[], SIG_HASH_ALL, &tspend, 0).unwrap();
    let sig = schnorr::sign(&sk, &sighash).unwrap();
    let sig_bytes = sig.serialize();
    assert!(verify_tspend_signature(&tspend, &sig_bytes, &pk_bytes));

    // Mutate one byte of signature -> fails verification.
    let mut bad_sig = sig_bytes;
    bad_sig[0] ^= 0xff;
    assert!(!verify_tspend_signature(&tspend, &bad_sig, &pk_bytes));

    // Random key is not in params.pi_keys -> check_tspend must reject.
    tspend.tx_in[0].signature_script = {
        let mut s = Vec::new();
        s.push(sig_bytes.len() as u8);
        s.extend_from_slice(&sig_bytes);
        s.push(pk_bytes.len() as u8);
        s.extend_from_slice(&pk_bytes);
        s.push(0xbc); // OP_TSPEND
        s
    };
    assert!(!check_tspend(&wallet, &tspend));
}
