// Copyright (c) 2018-2024 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure chain-validation, consensus-deployment, checkpoint, sidechain-forest,
//! and PoW/PoS difficulty logic ported from dcrwallet (`54b85b33`, Phase 5
//! slice P1; OQ1 (a) of `docs/PHASE5-QUESTIONS.md`).
//!
//! This crate has no dependency on `purse-wallet` or `purse-store`:
//! wallet-independent chain structures and validation live here, while
//! `Wallet`-bound chain processing (`ChainSwitch`, mined `AddTransaction`,
//! `Rescan`, `DiscoverActiveAddresses`, `NotificationServer`) live in
//! `purse-wallet` over this crate.
//!
//! | Go (`dcrwallet`) | Rust (`purse-chain`) |
//! |---|---|
//! | `validate/validate.go` | [`validate`] |
//! | `deployments/deployments.go` | [`deployments`] |
//! | `wallet/checkpoints.go` | [`checkpoints`] |
//! | `wallet/sidechains.go` | [`sidechains`] |
//! | `wallet/difficulty.go` | [`difficulty`] |

pub mod checkpoints;
pub mod deployments;
pub mod difficulty;
pub mod sidechains;
pub mod validate;

pub use checkpoints::{
    TESTNET3_BLOCK_962928_HEIGHT, bad_checkpoint, checkpoint_hash, checkpoint_heights,
    shipped_header_anchors,
};
pub use deployments::{
    AgendaInfo, AgendaStatus, DCP0001, DCP0002, DCP0003, DeploymentsQuerier, HardcodedDeployment,
    TESTNET2_NET, dcp0010_active, dcp0012_active,
};
pub use difficulty::{
    DifficultyValidator, HeaderSource, TESTNET3_MAX_DIFF_ACTIVATION_HEIGHT,
    calc_next_stake_diff_v2, calc_want_height, estimate_supply,
};
pub use sidechains::{BlockNode, MainChainSource, SidechainForest, SidechainRootedTree};
pub use validate::{
    DCP0005_ACTIVE_HEIGHT_MAINNET, DCP0005_ACTIVE_HEIGHT_TESTNET3, cfilter_v2_header_commitment,
    cfilter_v2_header_commitments_batch, dcp0005_merkle_root, merkle_roots,
    pre_dcp0005_cfilter_hash,
};
