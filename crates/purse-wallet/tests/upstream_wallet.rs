// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Port of upstream `wallet/wallet_test.go`: `TestVotingXprivFromSeed` and
//! `TestSetBirthStateAndScan`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights and timestamps"
)]

mod support;

use std::time::{SystemTime, UNIX_EPOCH};

use dcroxide_chaincfg::{mainnet_params, simnet_params};
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD};
use purse_errors::Kind;
use purse_store::{BirthState, Hash32, HeaderBytes};
use purse_wallet::voting_xpriv_from_seed;

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn empty_filter_bytes() -> Vec<u8> {
    FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[])
        .expect("empty filter")
        .bytes()
        .to_vec()
}

/// Port of upstream `TestVotingXprivFromSeed` (`wallet/wallet_test.go:103-145`).
#[test]
fn test_voting_xpriv_from_seed() {
    let seed = [0u8; 32];
    let want_xpriv = "dprv3oaf1h1hLxLZNHn6Gn9AaUaMJxhpHAj2KGMMHTi2AnoiHdRhCc\
                      iKbwf3dB6zpPEq8ffdT4NZ7gjtrZBQhSWDm2RVXbphmpdPnbq299ddB8a";

    // Case 1: ok.
    let got = voting_xpriv_from_seed(&seed, &mainnet_params()).expect("valid seed");
    assert_eq!(got.string().as_str(), want_xpriv);

    // Case 2: bad seed (1 byte).
    let err = voting_xpriv_from_seed(&seed[..1], &mainnet_params()).expect_err("bad seed");
    assert!(
        err.is_kind(Kind::Invalid),
        "expected Kind::Invalid, got {err}"
    );
}

/// Port of upstream `TestSetBirthStateAndScan` (`wallet/wallet_test.go:147-231`).
#[test]
fn test_set_birth_state_and_scan() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let before = now_secs - 60;

    // Extend the main chain with 9 blocks (heights 1..=9), timestamped around
    // `now_secs` (matching upstream `tg.nextBlock` where genesis is 2014 and
    // generated blocks are near current time).
    let empty_cf = empty_filter_bytes();
    let mut prev = params.genesis_block.header;
    let mut hashes = vec![params.genesis_hash];
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            for height in 1..=9u32 {
                let mut h = zero_header();
                h.version = 1;
                h.prev_block = prev.block_hash();
                h.height = height;
                h.timestamp = (now_secs - 10 + i64::from(height)) as u32;
                h.bits = params.pow_limit_bits;
                let bh = h.block_hash();
                let raw = HeaderBytes(h.serialize());
                w.tx_store()
                    .extend_main_chain(tx, &raw, &Hash32(bh.0), Some(&empty_cf))?;
                hashes.push(bh);
                prev = h;
            }
            Ok(())
        })
        .expect("extend main chain");

    let cases: [(&str, BirthState, Option<dcroxide_chainhash::Hash>); 5] = [
        (
            "ok middle",
            BirthState {
                set_from_height: true,
                set_from_time: false,
                hash: Hash32([0u8; 32]),
                height: 6,
                time: 0,
            },
            Some(hashes[6]),
        ),
        (
            "ok genesis",
            BirthState {
                set_from_height: true,
                set_from_time: false,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: 0,
            },
            Some(params.genesis_hash),
        ),
        (
            "ok from now",
            BirthState {
                set_from_height: false,
                set_from_time: true,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: now_secs + 60,
            },
            Some(hashes[9]),
        ),
        (
            "ok from before",
            BirthState {
                set_from_height: false,
                set_from_time: true,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: before,
            },
            Some(params.genesis_hash),
        ),
        (
            "nothing to set",
            BirthState {
                set_from_height: false,
                set_from_time: false,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: 0,
            },
            None,
        ),
    ];

    for (name, mut bs, want_hash) in cases {
        let res = w.set_birth_state_and_scan(&mut bs);
        match want_hash {
            None => {
                let err = res.expect_err(name);
                assert!(err.is_kind(Kind::Invalid), "{name}: {err}");
            }
            Some(want) => {
                res.unwrap_or_else(|err| panic!("{name}: unexpected err {err}"));
                let got = w
                    .birth_state()
                    .expect("birth_state")
                    .expect("birth_state present");
                assert_eq!(got.hash.0, want.0, "{name}: birthday hash mismatch");
                assert!(!got.set_from_height);
                assert!(!got.set_from_time);
            }
        }
    }
}
