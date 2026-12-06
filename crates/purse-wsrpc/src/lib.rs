// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust JSON-RPC 2.0 over WebSocket client mirroring `jrick/wsrpc/v2`
//! (brief Phase 6, spec 15, decided Phase 6 OQ1/OQ2/OQ5/OQ6/OQ7).
//!
//! - **Transport:** RFC 6455 WebSocket client over `std::net::TcpStream` and
//!   pure-Rust `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` (TLS 1.3 +
//!   the six TLS 1.2 ECDHE AEAD suites, P-521 key exchange and certificate
//!   verification for `dcrd`'s self-signed `rpc.cert`, explicit CA required
//!   for `wss://` per OQ7 (a), client certificate always honored when supplied
//!   per OQ5 (a), no `permessage-deflate`, `User-Agent: dcr-purse/0.1.0` per
//!   OQ2 (a), 4096-byte outgoing fragmentation with control-frame priority).
//! - **Concurrency (ADR-0008):** synchronous OS threads (`wsrpc-reader`,
//!   `wsrpc-writer`, and optional `wsrpc-notifier`) coordinated over
//!   `crossbeam-channel`, supporting re-entrant RPC calls from notification
//!   handlers, 2,000+ pipelined requests via [`Client::send_async`],
//!   deterministic drop of queued notifications on failure (OQ6 (a) / Q35),
//!   and clean thread join via [`Client::close_and_wait`] (Q16 / Q17).

mod base64;
mod client;
mod frame;
mod jsonrpc;
mod tls;
mod url;

pub use client::{
    Client, DEFAULT_PING_PERIOD, DEFAULT_PONG_WAIT, DialFn, DialOptions, Notifier, PendingCall,
    decode_result, dial,
};
pub use frame::{ERR_ABNORMAL_EOF, ERR_BAD_HANDSHAKE, format_close_error};
pub use jsonrpc::{
    ERR_UNKNOWN_RESPONSE_ID, IncomingFrame, RpcError, decode_incoming, encode_request,
};
pub use tls::TlsOptions;
