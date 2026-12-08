// Copyright (c) 2020-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! VSP v3 error codes (`vspd/types/v3@v3.0.0/errors.go`) and client error types
//! (`vspd/client/v4@v4.0.2/client.go`).

use std::fmt;
use std::io;

use dcroxide_dcrjson::gojson::go_quote;
use purse_errors::{AnyError, Kind};

/// Integer code representing an API error returned by `vspd`
/// (`vspd/types/v3@v3.0.0/errors.go`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ErrorCode(pub i64);

impl ErrorCode {
    /// `ErrBadRequest` (0) — HTTP 400.
    pub const BAD_REQUEST: Self = Self(0);
    /// `ErrInternalError` (1) — HTTP 500.
    pub const INTERNAL_ERROR: Self = Self(1);
    /// `ErrVspClosed` (2) — HTTP 400.
    pub const VSP_CLOSED: Self = Self(2);
    /// `ErrFeeAlreadyReceived` (3) — HTTP 400.
    pub const FEE_ALREADY_RECEIVED: Self = Self(3);
    /// `ErrInvalidFeeTx` (4) — HTTP 400.
    pub const INVALID_FEE_TX: Self = Self(4);
    /// `ErrFeeTooSmall` (5) — HTTP 400.
    pub const FEE_TOO_SMALL: Self = Self(5);
    /// `ErrUnknownTicket` (6) — HTTP 400.
    pub const UNKNOWN_TICKET: Self = Self(6);
    /// `ErrTicketCannotVote` (7) — HTTP 400.
    pub const TICKET_CANNOT_VOTE: Self = Self(7);
    /// `ErrFeeExpired` (8) — HTTP 400.
    pub const FEE_EXPIRED: Self = Self(8);
    /// `ErrInvalidVoteChoices` (9) — HTTP 400.
    pub const INVALID_VOTE_CHOICES: Self = Self(9);
    /// `ErrBadSignature` (10) — HTTP 400.
    pub const BAD_SIGNATURE: Self = Self(10);
    /// `ErrInvalidPrivKey` (11) — HTTP 400.
    pub const INVALID_PRIV_KEY: Self = Self(11);
    /// `ErrFeeNotReceived` (12) — HTTP 400.
    pub const FEE_NOT_RECEIVED: Self = Self(12);
    /// `ErrInvalidTicket` (13) — HTTP 400.
    pub const INVALID_TICKET: Self = Self(13);
    /// `ErrCannotBroadcastTicket` (14) — HTTP 500.
    pub const CANNOT_BROADCAST_TICKET: Self = Self(14);
    /// `ErrCannotBroadcastFee` (15) — HTTP 500.
    pub const CANNOT_BROADCAST_FEE: Self = Self(15);
    /// `ErrCannotBroadcastFeeUnknownOutputs` (16) — HTTP 428.
    pub const CANNOT_BROADCAST_FEE_UNKNOWN_OUTPUTS: Self = Self(16);
    /// `ErrInvalidTimestamp` (17) — HTTP 400.
    pub const INVALID_TIMESTAMP: Self = Self(17);

    /// Returns the HTTP status code corresponding to this VSP error code
    /// (`ErrorCode.HTTPStatus()`).
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self.0 {
            0 | 2..=13 | 17 => 400,
            16 => 428,
            _ => 500,
        }
    }

    /// Returns the default descriptive message for this VSP error code
    /// (`ErrorCode.DefaultMessage()`).
    #[must_use]
    pub const fn default_message(self) -> &'static str {
        match self.0 {
            0 => "bad request",
            1 => "internal error",
            2 => "vsp is closed",
            3 => "fee tx already received for ticket",
            4 => "invalid fee tx",
            5 => "fee too small",
            6 => "unknown ticket",
            7 => "ticket not eligible to vote",
            8 => "fee has expired",
            9 => "invalid vote choices",
            10 => "bad request signature",
            11 => "invalid private key",
            12 => "no fee tx received for ticket",
            13 => "not a valid ticket tx",
            14 => "ticket transaction could not be broadcast",
            15 => "fee transaction could not be broadcast",
            16 => "fee transaction could not be broadcast due to unknown outputs",
            17 => "old or reused timestamp",
            _ => "unknown error",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Structured error body returned by `vspd` on non-200 HTTP responses
/// (`vspd/types/v3@v3.0.0/types.go`).
///
/// Matches Go's `ErrorResponse.Error()`, formatting as `self.message` only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorResponse {
    /// Machine-readable VSP error code.
    pub code: ErrorCode,
    /// Human-readable error message.
    pub message: String,
}

impl fmt::Display for ErrorResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ErrorResponse {}

/// Errors returned by [`crate::VspHttpClient`], reproducing `vspd/client/v4`
/// error formatting verbatim while preserving structured VSP [`ErrorResponse`]
/// and wallet [`Kind`] errors (such as [`Kind::Locked`]).
#[derive(Debug)]
pub enum VspClientError {
    /// Decoded `vspd` JSON [`ErrorResponse`].
    Api(ErrorResponse),
    /// Non-200 HTTP response that did not decode as a strict [`ErrorResponse`].
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Go `http.StatusText(status)` text.
        status_text: String,
        /// Optional raw response body (`None` when empty).
        body: Option<Vec<u8>>,
    },
    /// Request signing callback failed (`sign request: <err>`).
    SignRequest(AnyError),
    /// Request construction or marshalling failed.
    RequestBuild {
        /// Stage prefix (`"marshal request"` or `"new request"`).
        stage: &'static str,
        /// Underlying reason.
        message: String,
    },
    /// Transport-level HTTP/TLS error (`<METHOD> <url>: <err>`).
    Transport {
        /// HTTP method (`"GET"` or `"POST"`).
        method: &'static str,
        /// Full target URL.
        url: String,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// Failed reading the HTTP response body (`read response body: <err>`).
    ReadBody(io::Error),
    /// Server signature validation failed (`authenticate server response: <msg>`).
    Auth(String),
    /// Response JSON unmarshalling failed (`unmarshal response body: <msg>`).
    UnmarshalBody(String),
    /// Echoed `request` bytes in a POST response did not match the sent body.
    DifferingRequest,
    /// Invalid configured VSP public key length (Phase 9 OQ5 (a) / Q22 fix).
    InvalidPubKey(String),
}

impl VspClientError {
    /// Returns the underlying `vspd` [`ErrorResponse`] if this error is an API error.
    #[must_use]
    pub const fn api_error(&self) -> Option<&ErrorResponse> {
        match self {
            Self::Api(e) => Some(e),
            _ => None,
        }
    }

    /// Returns the `vspd` [`ErrorCode`] if this error is an API error.
    #[must_use]
    pub const fn api_code(&self) -> Option<ErrorCode> {
        match self {
            Self::Api(e) => Some(e.code),
            _ => None,
        }
    }

    /// Returns `true` if this error originated from a `Kind::Locked` signing error.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        matches!(self, Self::SignRequest(e) if e.is_kind(Kind::Locked))
    }

    /// Returns the underlying signing [`AnyError`] if this was a signing failure.
    #[must_use]
    pub const fn sign_error(&self) -> Option<&AnyError> {
        match self {
            Self::SignRequest(e) => Some(e),
            _ => None,
        }
    }
}

impl fmt::Display for VspClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(e) => write!(f, "{e}"),
            Self::HttpStatus {
                status,
                status_text,
                body: None,
            } => write!(f, "http status {status} ({status_text}) with no body"),
            Self::HttpStatus {
                status,
                status_text,
                body: Some(bytes),
            } => {
                let text = String::from_utf8_lossy(bytes);
                write!(
                    f,
                    "http status {status} ({status_text}) with body {}",
                    go_quote(&text)
                )
            }
            Self::SignRequest(e) => write!(f, "sign request: {e}"),
            Self::RequestBuild { stage, message } => write!(f, "{stage}: {message}"),
            Self::Transport {
                method,
                url,
                source,
            } => write!(f, "{method} {url}: {source}"),
            Self::ReadBody(e) => write!(f, "read response body: {e}"),
            Self::Auth(msg) => write!(f, "authenticate server response: {msg}"),
            Self::UnmarshalBody(msg) => write!(f, "unmarshal response body: {msg}"),
            Self::DifferingRequest => f.write_str("server response contains differing request"),
            Self::InvalidPubKey(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for VspClientError {}

/// Returns Go's `net/http.StatusText(code)` string for standard HTTP status codes.
#[must_use]
pub const fn go_http_status_text(code: u16) -> &'static str {
    match code {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        413 => "Request Entity Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Entity",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of upstream `vspd/types/v3@v3.0.0/errors_test.go::TestErrorDefaultMessages`.
    #[test]
    fn upstream_error_default_messages() {
        let cases = [
            (ErrorCode::BAD_REQUEST, "bad request"),
            (ErrorCode::INTERNAL_ERROR, "internal error"),
            (ErrorCode::VSP_CLOSED, "vsp is closed"),
            (
                ErrorCode::FEE_ALREADY_RECEIVED,
                "fee tx already received for ticket",
            ),
            (ErrorCode::INVALID_FEE_TX, "invalid fee tx"),
            (ErrorCode::FEE_TOO_SMALL, "fee too small"),
            (ErrorCode::UNKNOWN_TICKET, "unknown ticket"),
            (ErrorCode::TICKET_CANNOT_VOTE, "ticket not eligible to vote"),
            (ErrorCode::FEE_EXPIRED, "fee has expired"),
            (ErrorCode::INVALID_VOTE_CHOICES, "invalid vote choices"),
            (ErrorCode::BAD_SIGNATURE, "bad request signature"),
            (ErrorCode::INVALID_PRIV_KEY, "invalid private key"),
            (ErrorCode::FEE_NOT_RECEIVED, "no fee tx received for ticket"),
            (ErrorCode::INVALID_TICKET, "not a valid ticket tx"),
            (
                ErrorCode::CANNOT_BROADCAST_TICKET,
                "ticket transaction could not be broadcast",
            ),
            (
                ErrorCode::CANNOT_BROADCAST_FEE,
                "fee transaction could not be broadcast",
            ),
            (
                ErrorCode::CANNOT_BROADCAST_FEE_UNKNOWN_OUTPUTS,
                "fee transaction could not be broadcast due to unknown outputs",
            ),
            (ErrorCode::INVALID_TIMESTAMP, "old or reused timestamp"),
            (ErrorCode(9999), "unknown error"),
        ];
        for (code, want) in cases {
            assert_eq!(code.default_message(), want, "code {code}");
        }
    }

    /// Port of upstream `vspd/types/v3@v3.0.0/errors_test.go::TestErrorHTTPStatus`.
    #[test]
    fn upstream_error_http_status() {
        let cases = [
            (ErrorCode::BAD_REQUEST, 400),
            (ErrorCode::INTERNAL_ERROR, 500),
            (ErrorCode::VSP_CLOSED, 400),
            (ErrorCode::FEE_ALREADY_RECEIVED, 400),
            (ErrorCode::INVALID_FEE_TX, 400),
            (ErrorCode::FEE_TOO_SMALL, 400),
            (ErrorCode::UNKNOWN_TICKET, 400),
            (ErrorCode::TICKET_CANNOT_VOTE, 400),
            (ErrorCode::FEE_EXPIRED, 400),
            (ErrorCode::INVALID_VOTE_CHOICES, 400),
            (ErrorCode::BAD_SIGNATURE, 400),
            (ErrorCode::INVALID_PRIV_KEY, 400),
            (ErrorCode::FEE_NOT_RECEIVED, 400),
            (ErrorCode::INVALID_TICKET, 400),
            (ErrorCode::CANNOT_BROADCAST_TICKET, 500),
            (ErrorCode::CANNOT_BROADCAST_FEE, 500),
            (ErrorCode::CANNOT_BROADCAST_FEE_UNKNOWN_OUTPUTS, 428),
            (ErrorCode::INVALID_TIMESTAMP, 400),
            (ErrorCode(9999), 500),
        ];
        for (code, want) in cases {
            assert_eq!(code.http_status(), want, "code {code}");
        }
    }
}
