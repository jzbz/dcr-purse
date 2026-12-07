// SPDX-License-Identifier: ISC
//! Wallet JSON-RPC 1.0/2.0 server mirroring dcrwallet's `internal/rpc/jsonrpc`
//! package (specs 16, 17, 18; Phase 7).
//!
//! Serves HTTP/1.1 POST (`/`) and RFC 6455 WebSocket (`/ws`) connections over
//! plain TCP or Go-compatible TLS (`dcroxide-gotls` + `dcroxide-tlscrypto`)
//! using OS threads and `crossbeam-channel` (ADR-0008), with zero `serde`
//! dependency in the RPC server crate.

pub mod auth;
pub mod errors;
pub mod json_wire;
pub mod server;

mod handlers_mutate_wallet;
mod handlers_read_chain_stake;
mod handlers_read_wallet;
mod handlers_tx_sign_send;
mod help;
mod helpers;
mod transport;

pub use auth::{AuthCheck, AuthConfig, TlsConfig};
pub use errors::{PassthroughError, convert_any_error, rpc_error};
pub use json_wire::{RawRequest, marshal_bare_response, marshal_rpc_response, parse_raw_request};
pub use server::{
    BackendKind, JSONRPC_SEMVER_MAJOR, JSONRPC_SEMVER_MINOR, JSONRPC_SEMVER_PATCH,
    JSONRPC_SEMVER_STRING, Loggers, PassthroughCaller, Server, ServerConfig, SpvPeerInfo,
    StaticWalletSource, VersionInfo, WalletSource,
};
