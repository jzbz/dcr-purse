// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Protobuf message types and `tonic` service traits/clients for the Decred
//! `dcrwallet` gRPC API (`walletrpc`, version `10.0.0`, [spec 19] & [spec 20]).
//!
//! The source definition (`proto/api.proto`) is vendored byte-for-byte from
//! `decred/dcrwallet` at the parity pin (`54b85b33`), and the generated module
//! (`src/walletrpc.rs`) is checked in so normal workspace builds never require
//! `protoc` (Phase 12 OQ1 (a), ADR-0004).
//!
//! # Wire-order fidelity
//!
//! `BlockDetails` declares `approves_parent = 5` before `transactions = 4` in
//! upstream `rpc/api.proto`, while `protobuf-go` emits fields in ascending
//! field-number order (`1, 2, 3, 4, 5, 6`). `prost` wire encoding is verified
//! byte-for-byte against Go `decred.org/dcrwallet/v5/rpc/walletrpc` in
//! `tests/oracle_proto.rs`.

/// Vendored `rpc/api.proto` source from `dcrwallet` at the parity pin.
pub const API_PROTO: &str = include_str!("../proto/api.proto");

/// Canonical gRPC package name (`walletrpc`).
pub const PACKAGE_NAME: &str = "walletrpc";

/// Fully-qualified gRPC service names in `rpcserver.RegisterServices` order
/// (spec 20 §5.1).
pub const REGISTERED_SERVICES: &[&str] = &[
    "walletrpc.VersionService",
    "walletrpc.WalletService",
    "walletrpc.WalletLoaderService",
    "walletrpc.SeedService",
    "walletrpc.AccountMixerService",
    "walletrpc.TicketBuyerService",
    "walletrpc.AgendaService",
    "walletrpc.VotingService",
    "walletrpc.MessageVerificationService",
    "walletrpc.DecodeMessageService",
    "walletrpc.NetworkService",
];

/// Gated gRPC services that require a loaded wallet before serving requests
/// (spec 20 §5.1).
pub const GATED_SERVICES: &[&str] = &[
    "walletrpc.WalletService",
    "walletrpc.AccountMixerService",
    "walletrpc.TicketBuyerService",
    "walletrpc.VotingService",
    "walletrpc.NetworkService",
];

#[allow(
    missing_docs,
    clippy::all,
    clippy::arithmetic_side_effects,
    reason = "Checked-in prost/tonic code generated verbatim from vendored rpc/api.proto"
)]
mod pb {
    include!("walletrpc.rs");
}

pub use pb::*;
pub use prost::Message;
