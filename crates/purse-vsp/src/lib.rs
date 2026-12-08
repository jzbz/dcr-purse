// Copyright (c) 2022-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust Decred VSP v3 HTTP/HTTPS client and wire types porting
//! `github.com/decred/vspd/client/v4@v4.0.2` and
//! `github.com/decred/vspd/types/v3@v3.0.0` (spec 11 §3.9, §4.6, Phase 9 OQ1 (a),
//! OQ5 (a), OQ6 (a), OQ9 (a)).

pub mod client;
pub mod ed25519;
pub mod errors;
pub mod http;
pub mod mock;
pub mod types;

pub use client::{SignFn, VspHttpClient, VspHttpClientConfig};
pub use ed25519::{
    ED25519_PUBKEY_LEN, ED25519_SIG_LEN, base64_std_decode, base64_std_encode,
    validate_server_signature, verify_ed25519,
};
pub use errors::{ErrorCode, ErrorResponse, VspClientError, go_http_status_text};
pub use http::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_IO_TIMEOUT, DialFn, ParsedUrl, normalize_vsp_url};
pub use types::{
    FeeAddressRequest, FeeAddressResponse, PayFeeRequest, PayFeeResponse, SetAltSignAddrRequest,
    SetAltSignAddrResponse, SetVoteChoicesRequest, SetVoteChoicesResponse, TicketStatusRequest,
    TicketStatusResponse, VspInfoResponse, decode_error_response_strict,
};
