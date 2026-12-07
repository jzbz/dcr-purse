// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The `dcr-purse` Decred wallet daemon binary library.
//!
//! Assembles the Phase 1–8 crates (`purse-config`, `purse-logging`,
//! `purse-ipc`, `purse-prompt`, `purse-loader`, `purse-wallet`,
//! `purse-rpcsync`, `purse-jsonrpc`) into a drop-in Decred wallet daemon
//! matching `dcrwallet`'s CLI, configuration, TLS/auth, pipe IPC, creation
//! wizards, signal handling, and graceful teardown lifecycle.

mod rpcsetup;
mod run;
mod signal;
mod sync;

pub use run::run_cli;
