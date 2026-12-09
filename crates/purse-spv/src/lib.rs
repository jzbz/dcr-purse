// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Decred SPV chain synchronizer (`dcrwallet/spv`) at parity pin `54b85b33`
//! (Spec 14, ADR-0008, ADR-0014, ADR-0019, Phase 10 OQ1–OQ9).
//!
//! `Syncer` owns up to 8 outbound [`purse_p2p::RemotePeer`] connections (or a
//! fixed `--spvconnect` persistent peer set), implements
//! [`purse_wallet::NetworkBackend`], runs the ADR-0014 pipelined initial sync
//! (`S1–S6`, `S10`, `S12`, `S13`, `S15` + ADR-0019 `FB1`/`FB2`/`FB11–13`,
//! `R3–R8`), and transitions connected peers to steady-state `sendheaders`,
//! `inv`/`getdata`, and `getinitstate` treasury-spend relay.

#![forbid(unsafe_code)]

mod backend;
mod backoff;
mod hooks;
mod rescan;
mod sync;

pub use backoff::{backoff_jitter, compute_cfilter_need_mask, next_backoff};
pub use hooks::{
    MempoolTxsCallback, Notifications, PeerEventCallback, PeerInfoSnapshot, SpvMixAcceptError,
    SpvMixingHook, TipChangedCallback, WalletSpvMixingHook,
};
pub use rescan::{check_tspend, filter_relevant, rescan_block, verify_tspend_signature};
pub use sync::{
    DEFAULT_SPV_RESTART_DELAY, ERR_BREAKS_MIN_VERSION_TARGET, ERR_CFILTER_WATCHDOG_TRIGGERED,
    ERR_STAKE_DIFFICULTY_UNSUPPORTED, MIN_VERSION, MIN_VERSION_TARGET, REQ_SVCS, SpvLoopOptions,
    Syncer, SyncerConfig, TARGET_PEER_COUNT, spv_sync_loop,
};
