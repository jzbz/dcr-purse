// Copyright (c) 2022 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Hardcoded wallet checkpoints ported from dcrwallet's `wallet/checkpoints.go`
//! at parity pin `54b85b33`.

use std::sync::OnceLock;

use dcroxide_chainhash::Hash;
use dcroxide_wire::CurrencyNet;

/// Height of the testnet3 max-difficulty checkpoint block.
pub const TESTNET3_BLOCK_962928_HEIGHT: i32 = 962_928;

/// Display-order hex of the testnet3 block 962,928 checkpoint hash.
const TESTNET3_BLOCK_962928_HEX: &str =
    "0000004fd1b267fd39111d456ff557137824538e6f6776168600e56002e23b93";

fn testnet3_block_962928_hash() -> Hash {
    static HASH: OnceLock<Hash> = OnceLock::new();
    *HASH.get_or_init(|| {
        TESTNET3_BLOCK_962928_HEX
            .parse()
            .expect("hardcoded testnet3 checkpoint hash is valid")
    })
}

/// Return the checkpoint block hash for `network` and `height`, or `None` if
/// no checkpoint exists there (dcrwallet `wallet.CheckpointHash`).
pub fn checkpoint_hash(network: CurrencyNet, height: i32) -> Option<Hash> {
    if network == CurrencyNet::TEST_NET3 && height == TESTNET3_BLOCK_962928_HEIGHT {
        return Some(testnet3_block_962928_hash());
    }
    None
}

/// Return whether `hash` violates a checkpoint rule for `network` at `height`
/// (dcrwallet `wallet.BadCheckpoint`).
pub fn bad_checkpoint(network: CurrencyNet, hash: &Hash, height: i32) -> bool {
    checkpoint_hash(network, height).is_some_and(|ckpt| ckpt != *hash)
}

/// Return the checkpoint heights enforced for `network` (used by wallet open
/// to roll back invalid checkpoints).
pub fn checkpoint_heights(network: CurrencyNet) -> &'static [i32] {
    if network == CurrencyNet::TEST_NET3 {
        &[TESTNET3_BLOCK_962928_HEIGHT]
    } else {
        &[]
    }
}

/// Evenly spaced main-chain `(height, display_hex)` locator hints for ADR-0014
/// `S8` parallel SPV header prefetch streams.
///
/// **Security invariant (ADR-0014 `S8`):** these hashes are used **strictly as
/// `getheaders` locator / `hash_stop` hints** so multiple peers can prefetch
/// disjoint header ranges concurrently. A prefetched segment is **never**
/// trusted or committed unless its first header's `prev_block` links
/// cryptographically to the genesis-validated main chain and every header in
/// the segment passes full PoW, checkpoint, and EMA/ASERT + PoS difficulty
/// validation.
const MAINNET_HEADER_ANCHORS_HEX: &[(u32, &str)] = &[
    (
        160_000,
        "0000000000000043358fda08836a44bbea52bfbd44b7b4d64c85236fe0be7f6b",
    ),
    (
        320_000,
        "000000000000000008d83e45bd0ad698d704515873bc48856763258a71b4abf9",
    ),
    (
        480_000,
        "000000000000000017e012cbf63312e84c8b1214ac8db4e8340d15d8291a6915",
    ),
    (
        640_000,
        "000000000000000008686cf443cca36bf27cded39d5f715d7e72743c932bb6ff",
    ),
    (
        800_000,
        "b06ef2f4796e90785ff950b202caae05adfc92f56f1ef6dc5829d09cf2aea433",
    ),
    (
        960_000,
        "ff7af4a4e467f68524a41d4845127fa5fd146eb74bde6ada0260b18167865859",
    ),
    (
        1_030_629,
        "48681f17d2c8fc545f9a1d2e9ee9946e9b33d3923ed1ab6180f04a641c26302a",
    ),
];

const TESTNET3_HEADER_ANCHORS_HEX: &[(u32, &str)] = &[
    (
        280_000,
        "00000007526805f8f9a1806cbdc080087a673c281b7bd5c7e0860805116566ff",
    ),
    (
        560_000,
        "00000048019c41ed8276f8715e02cfd982f4f83b669cdadda74fbccc50483ac1",
    ),
    (
        840_000,
        "00000000f455eceb0432f7d689ee60d42bb80c4ec4a45e500d1678f3233707c1",
    ),
    (
        1_120_000,
        "00000000c1b0fd6ae36529178416588a08a6520f7f166e8c97499feaa446ae3e",
    ),
    (
        1_400_000,
        "d4e9cafd3c24eb2e3c39c821fec18b344a2b220187dafbebf36b968308bd65b7",
    ),
    (
        1_680_000,
        "a6b14b76d56080c3b1aba6beb5322f9b674cd58d27394a58da8e4698ceac0021",
    ),
    (
        1_960_000,
        "a051a8d73295981d1ceab53e6657977f51a6020407991a2ee6636291c7a948cd",
    ),
];

/// Returns shipped `(height, block_hash)` locator hints in strictly ascending
/// height order for ADR-0014 `S8` parallel SPV header prefetching.
pub fn shipped_header_anchors(network: CurrencyNet) -> &'static [(u32, Hash)] {
    static MAINNET: OnceLock<Vec<(u32, Hash)>> = OnceLock::new();
    static TESTNET3: OnceLock<Vec<(u32, Hash)>> = OnceLock::new();

    match network {
        CurrencyNet::MAIN_NET => MAINNET
            .get_or_init(|| {
                MAINNET_HEADER_ANCHORS_HEX
                    .iter()
                    .map(|&(h, s)| (h, s.parse().expect("valid mainnet anchor hash")))
                    .collect()
            })
            .as_slice(),
        CurrencyNet::TEST_NET3 => TESTNET3
            .get_or_init(|| {
                TESTNET3_HEADER_ANCHORS_HEX
                    .iter()
                    .map(|&(h, s)| (h, s.parse().expect("valid testnet3 anchor hash")))
                    .collect()
            })
            .as_slice(),
        _ => &[],
    }
}
