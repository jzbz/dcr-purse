// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Decred `dcrwallet` gRPC 10.0.0 server (`internal/rpc/rpcserver`, specs 19 &
//! 20, ADR-0004, ADR-0015).
//!
//! Confines its `tokio` runtime and `hyper`/`h2`/`tonic` HTTP/2 stack to the
//! listener boundary while executing all wallet operations on OS threads via
//! [`bridge`] with drop-triggered [`purse_ctx::Ctx`] cancellation.

pub mod bridge;
pub mod errors;
pub mod parity;
pub mod server;
pub mod services_aux;
pub mod services_loader;
pub mod services_wallet;
mod services_wallet_helpers;
mod services_wallet_read;
mod services_wallet_write;
pub mod state;
pub mod tls;

pub use errors::{
    EmbeddedGrpcStatus, MAX_RECV_MESSAGE_SIZE, error_code, format_grpc_status, go_code_name,
    go_quote, map_error_kind, notification_recv_error_to_status, raw_error_to_status,
    service_not_ready, translate_error, translate_nested_status,
};
pub use parity::{
    GrpcParityService, MethodLookup, ServiceReadiness, classify_method_path, parse_grpc_timeout,
};
pub use server::{
    GRPC_API_MAJOR, GRPC_API_MINOR, GRPC_API_PATCH, GRPC_API_VERSION_STRING, GrpcRouter,
    GrpcServer, GrpcServerConfig, LoaderReadiness, VersionServiceImpl,
};
pub use services_aux::{
    AgendaServiceImpl, DecodeMessageServiceImpl, MessageVerificationServiceImpl,
    NetworkServiceImpl, SeedServiceImpl, VotingServiceImpl, marshal_tx_type, sc_proto_output,
    sc_proto_validate, tx_transaction_type,
};
pub use services_loader::{
    AccountMixerServiceImpl, TicketBuyerServiceImpl, WalletLoaderServiceImpl,
};
pub use services_wallet::WalletServiceImpl;
pub use state::{
    ActiveSyncHook, GrpcServiceContext, SyncGuard, TempUnlockGuard, is_loopback,
    normalize_spv_address,
};
pub use tls::GrpcTlsConfig;
