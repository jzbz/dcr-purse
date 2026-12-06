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
