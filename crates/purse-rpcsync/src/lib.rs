// Copyright (c) 2017-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `dcrd` JSON-RPC websocket chain synchronizer ported from dcrwallet's `chain`
//! package at parity pin `54b85b33` (brief Phase 6, Spec 15, OQ5/OQ6/OQ7/OQ9,
//! ADR-0019 FB1).

pub mod addr;
pub mod backend;
pub mod callbacks;
pub mod hooks;
pub mod semver;
pub mod syncer;

pub use addr::normalize_address;
pub use callbacks::Callbacks;
pub use hooks::{
    LogLevel, MixAcceptError, MixingHook, SyncLogger, VotingHook, WalletMixingHook,
    WalletVotingHook, ZERO_MIX_SOURCE,
};
pub use semver::{REQUIRED_API_VERSION, Semver, semver_compatible};
pub use syncer::{
    DEFAULT_RECONNECT_DELAY, DEFAULT_WAIT_POLL_LONG, DEFAULT_WAIT_POLL_SHORT, RpcOptions, Syncer,
    rpc_sync_loop,
};
