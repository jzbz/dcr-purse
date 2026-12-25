// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Error translation, common argument decoders, and gRPC status formatting
//! (`internal/rpc/rpcserver/server.go:80-136`, spec 19 §5.3–§5.4, spec 20 §5.3,
//! Phase 12 OQ2 (a) & OQ5 (a)).

use std::fmt::Write as _;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{Address, decode_address};
use purse_errors::{AnyError, Error as WalletError, Kind};
use purse_hdkeychain::Error as HdError;
use purse_wallet::{BlockIdentifier, NetworkBackend, RecvError, Wallet};
use purse_walletrpc as pb;
use tonic::{Code, Status};

/// Maximum inbound gRPC message size (4 MiB, matching `grpc@v1.83.2/server.go:61`).
pub const MAX_RECV_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// Maximum outbound gRPC message size (`i32::MAX`, matching `grpc@v1.83.2/server.go:62`).
pub const MAX_SEND_MESSAGE_SIZE: usize = i32::MAX as usize;

/// Formats a [`tonic::Status`] identically to grpc-go's `status.Error.Error()`:
/// `rpc error: code = <Code> desc = <message>` (`grpc@v1.83.2/internal/status/status.go:201-203`).
#[must_use]
pub fn format_grpc_status(status: &Status) -> String {
    format!(
        "rpc error: code = {} desc = {}",
        go_code_name(status.code()),
        status.message()
    )
}

/// Returns grpc-go's exact CamelCase `codes.Code.String()` name for `code`.
#[must_use]
pub const fn go_code_name(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "Canceled",
        Code::Unknown => "Unknown",
        Code::InvalidArgument => "InvalidArgument",
        Code::DeadlineExceeded => "DeadlineExceeded",
        Code::NotFound => "NotFound",
        Code::AlreadyExists => "AlreadyExists",
        Code::PermissionDenied => "PermissionDenied",
        Code::ResourceExhausted => "ResourceExhausted",
        Code::FailedPrecondition => "FailedPrecondition",
        Code::Aborted => "Aborted",
        Code::OutOfRange => "OutOfRange",
        Code::Unimplemented => "Unimplemented",
        Code::Internal => "Internal",
        Code::Unavailable => "Unavailable",
        Code::DataLoss => "DataLoss",
        Code::Unauthenticated => "Unauthenticated",
    }
}

/// Maps a [`purse_errors::Kind`] according to dcrwallet's `errorCode` switch
/// (`internal/rpc/rpcserver/server.go:88-118`, spec 19 §5.3.1, Q3).
///
/// Empty `case` arms in Go (`Bug`, `Io`, `Encoding`, `ScriptFailure`, `Policy`,
/// `DoubleSpend`, `Protocol`) and unlisted arms (`Consensus`, `Deployment`,
/// `Other`) yield `None` so evaluation continues to step 2 (ending at `Unknown`
/// unless an inner rule matches), per Phase 12 OQ2 (a).
#[must_use]
pub const fn map_error_kind(kind: Kind) -> Option<Code> {
    match kind {
        Kind::Invalid | Kind::Passphrase | Kind::Seed => Some(Code::InvalidArgument),
        Kind::Permission => Some(Code::PermissionDenied),
        Kind::Exist => Some(Code::AlreadyExists),
        Kind::NotExist => Some(Code::NotFound),
        Kind::Crypto => Some(Code::DataLoss),
        Kind::Locked => Some(Code::FailedPrecondition),
        Kind::WatchingOnly => Some(Code::Unimplemented),
        Kind::InsufficientBalance => Some(Code::ResourceExhausted),
        Kind::NoPeers => Some(Code::Unavailable),
        Kind::Other
        | Kind::Bug
        | Kind::Io
        | Kind::Encoding
        | Kind::ScriptFailure
        | Kind::Policy
        | Kind::Consensus
        | Kind::DoubleSpend
        | Kind::Protocol
        | Kind::Deployment => None,
    }
}

/// Wrapper allowing a [`tonic::Status`] to be carried inside [`AnyError`]
/// (mirroring grpc-go's `GRPCStatus()` interface checked in `errorCode` step 4
/// and in `translate_error` for nested status strings, spec 19 Q5).
#[derive(Debug)]
pub struct EmbeddedGrpcStatus(pub Status);

impl std::fmt::Display for EmbeddedGrpcStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&format_grpc_status(&self.0))
    }
}

impl std::error::Error for EmbeddedGrpcStatus {}

/// Computes the gRPC [`Code`] for `err` following dcrwallet's `errorCode`
/// (`internal/rpc/rpcserver/server.go:85-136`, spec 19 §5.3.1).
#[must_use]
pub fn error_code(err: &AnyError) -> Code {
    // Step 1: outermost non-Other Kind in the wallet error chain (`errors.As(err, &kind)`).
    if let Some(kind) = err.as_kind()
        && let Some(code) = map_error_kind(kind)
    {
        return code;
    }

    // Step 2: hdkeychain.ErrInvalidSeedLen -> InvalidArgument.
    if is_invalid_seed_len(err) {
        return Code::InvalidArgument;
    }

    // Step 3: context.Canceled -> Canceled (DeadlineExceeded intentionally not mapped here).
    if is_ctx_canceled(err) {
        return Code::Cancelled;
    }

    // Step 4: embedded GRPCStatus() with code != OK && code != Unknown.
    if let Some(embedded) = err.find_foreign::<EmbeddedGrpcStatus>() {
        let code = embedded.0.code();
        if code != Code::Ok && code != Code::Unknown {
            return code;
        }
    }

    // Step 5: fallback Unknown.
    Code::Unknown
}

/// Translates `err` into a [`tonic::Status`] identically to dcrwallet's
/// `translateError` (`internal/rpc/rpcserver/server.go:80-83`, spec 19 §5.3.2):
/// code from [`error_code`], message from `err.to_string()` verbatim (using
/// `":: "` wallet error rendering).
#[must_use]
pub fn translate_error(err: &AnyError) -> Status {
    Status::new(error_code(err), err.render(":: "))
}

/// Translates an already-constructed [`tonic::Status`] through Go's
/// `translateError` (reproducing Spec 19 Q5 nested status string
/// `rpc error: code = <Code> desc = <msg>` where Go passes a status error to
/// `translateError`).
#[must_use]
pub fn translate_nested_status(status: &Status) -> Status {
    let code = if status.code() == Code::Ok || status.code() == Code::Unknown {
        Code::Unknown
    } else {
        status.code()
    };
    Status::new(code, format_grpc_status(status))
}

/// Converts an untranslated (RAW) wallet error into a [`tonic::Status`] as
/// grpc-go does when a handler returns a non-status Go error (spec 19 §5.3.3, Q4).
#[must_use]
pub fn raw_error_to_status(err: &AnyError) -> Status {
    let msg = err.render(":: ");
    if let Some(embedded) = err.find_foreign::<EmbeddedGrpcStatus>() {
        return Status::new(embedded.0.code(), msg);
    }
    if is_ctx_deadline_exceeded(err) {
        return Status::new(Code::DeadlineExceeded, msg);
    }
    if is_ctx_canceled(err) {
        return Status::new(Code::Cancelled, msg);
    }
    Status::new(Code::Unknown, msg)
}

/// Maps a [`RecvError`] from `purse-wallet`'s [`purse_wallet::NotificationServer`]
/// to a gRPC [`Status`] per ADR-0015 Open point 2 and Phase 12 OQ5 (a).
#[must_use]
pub fn notification_recv_error_to_status(err: RecvError, stream_name: &str) -> Status {
    match err {
        RecvError::Overflow(kind) => Status::resource_exhausted(format!(
            "{stream_name} stream exceeded notification buffer limit ({kind:?})"
        )),
        RecvError::Closed | RecvError::Canceled => Status::cancelled("notification stream closed"),
    }
}

/// Returns the readiness-gate failure status (`FailedPrecondition`,
/// `service <full_service> is not ready`, spec 20 §5.1).
#[must_use]
pub fn service_not_ready(full_service: &str) -> Status {
    Status::failed_precondition(format!("service {full_service} is not ready"))
}

/// Calls `wallet.network_backend()` and translates any error to
/// `FailedPrecondition: wallet is not associated with a consensus server RPC client`
/// (spec 19 §5.4.2, `requireNetworkBackend`).
///
/// # Errors
///
/// Returns `FailedPrecondition` when no network backend is attached.
pub fn require_network_backend(
    wallet: &Wallet,
) -> Result<std::sync::Arc<dyn NetworkBackend>, Status> {
    wallet.network_backend().map_err(|_| {
        Status::failed_precondition("wallet is not associated with a consensus server RPC client")
    })
}

/// Decodes a Decred address for `params` (spec 19 §5.4.3 `decodeAddress`).
///
/// # Errors
///
/// Returns `InvalidArgument` with `invalid address <a>: <err>`.
pub fn decode_grpc_address(addr: &str, params: &Params) -> Result<Address, Status> {
    decode_address(addr, params)
        .map_err(|err| Status::invalid_argument(format!("invalid address {addr}: {err}")))
}

/// Decodes a 32-byte raw hash with a handler-specific prefix (spec 19 §5.4.3).
///
/// # Errors
///
/// Returns `InvalidArgument` with `<prefix>: invalid hash length of <n>, want 32`.
pub fn decode_hash(bytes: &[u8], prefix: &str) -> Result<Hash, Status> {
    Hash::new(bytes).map_err(|_| {
        Status::invalid_argument(format!(
            "{prefix}: invalid hash length of {}, want 32",
            bytes.len()
        ))
    })
}

/// Decodes a list of 32-byte raw hashes (spec 19 §5.4.3 `decodeHashes`).
///
/// # Errors
///
/// Returns `InvalidArgument` with `hash (hex <hex>): invalid hash length of <n>, want 32`.
pub fn decode_hashes(raw: &[Vec<u8>]) -> Result<Vec<Hash>, Status> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        match Hash::new(item) {
            Ok(h) => out.push(h),
            Err(_) => {
                return Err(Status::invalid_argument(format!(
                    "hash (hex {}): invalid hash length of {}, want 32",
                    encode_hex_lower(item),
                    item.len()
                )));
            }
        }
    }
    Ok(out)
}

/// Decodes start/end block range identifiers (`decodeBlockRange`, spec 19 §5.4.4).
///
/// # Errors
///
/// Returns `InvalidArgument` if both hash and height are specified for an end,
/// or if a non-empty hash is not 32 bytes.
pub fn decode_block_range(
    start_hash: &[u8],
    start_height: i32,
    end_hash: &[u8],
    end_height: i32,
) -> Result<(Option<BlockIdentifier>, Option<BlockIdentifier>), Status> {
    let start = if !start_hash.is_empty() && start_height != 0 {
        return Err(Status::invalid_argument(
            "starting block hash and height may not be specified simultaneously",
        ));
    } else if !start_hash.is_empty() {
        Some(BlockIdentifier::Hash(decode_hash(
            start_hash,
            "invalid starting block hash",
        )?))
    } else if start_height != 0 {
        Some(BlockIdentifier::Height(start_height))
    } else {
        None
    };

    let end = if !end_hash.is_empty() && end_height != 0 {
        return Err(Status::invalid_argument(
            "ending block hash and height may not be specified simultaneously",
        ));
    } else if !end_hash.is_empty() {
        Some(BlockIdentifier::Hash(decode_hash(
            end_hash,
            "invalid ending block hash",
        )?))
    } else if end_height != 0 {
        Some(BlockIdentifier::Height(end_height))
    } else {
        None
    };

    Ok((start, end))
}

/// Decodes a `ConstructTransactionRequest.OutputDestination` (`decodeDestination`,
/// spec 19 §5.4.5).
///
/// # Errors
///
/// Returns `InvalidArgument` on missing destination, invalid address, or
/// `script_version > 65535`.
pub fn decode_destination(
    dest: Option<&pb::construct_transaction_request::OutputDestination>,
    params: &Params,
) -> Result<(Vec<u8>, u16), Status> {
    let Some(dest) = dest else {
        return Err(Status::invalid_argument(
            "unknown or missing output destination",
        ));
    };
    if !dest.address.is_empty() {
        let addr = decode_grpc_address(&dest.address, params)?;
        let (ver, script) = addr.payment_script();
        return Ok((script, ver));
    }
    if !dest.script.is_empty() {
        let ver = u16::try_from(dest.script_version)
            .map_err(|_| Status::invalid_argument("script_version overflows uint16"))?;
        return Ok((dest.script.clone(), ver));
    }
    Err(Status::invalid_argument(
        "unknown or missing output destination",
    ))
}

/// Deterministic formatting for an invalid `AdditionalScript` hash length
/// (spec 19 Q22, Phase 12 OQ2 (a)).
#[must_use]
pub fn invalid_additional_script_hash_status(
    tx_hash: &[u8],
    output_index: u32,
    tree: i32,
) -> Status {
    Status::invalid_argument(format!(
        "Invalid transaction hash length for script transaction_hash:\"{}\" output_index:{output_index} tree:{tree}, expected 32 got {}",
        encode_hex_lower(tx_hash),
        tx_hash.len()
    ))
}

/// Encodes `bytes` as lowercase hex.
#[must_use]
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Formats a Go `%q`-quoted string for status messages (spec 20 §12.3 hazard 4).
#[must_use]
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len().saturating_add(2));
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if c < ' ' || c == '\x7f' => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c if (0x80..=0x9f).contains(&u32::from(c)) || c == '\u{00a0}' || c == '\u{00ad}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c if !c.is_control() => out.push(c),
            c if u32::from(c) <= 0xffff => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => {
                let _ = write!(out, "\\U{:08x}", u32::from(c));
            }
        }
    }
    out.push('"');
    out
}

fn is_invalid_seed_len(err: &AnyError) -> bool {
    use purse_seed::SeedErrorExt as _;

    err.find_foreign::<HdError>()
        .is_some_and(|hd| matches!(hd, HdError::InvalidSeedLen))
        || err.is_invalid_seed_len()
}

fn is_ctx_canceled(err: &AnyError) -> bool {
    err.is(&purse_ctx::CANCELED) || err.to_string() == "context canceled"
}

fn is_ctx_deadline_exceeded(err: &AnyError) -> bool {
    let mut stack = vec![err.clone()];
    while let Some(cur) = stack.pop() {
        if cur.to_string() == "context deadline exceeded" {
            return true;
        }
        // Only step into structural children (`Error`/`Wrapped`/`Joined`);
        // leaf `Kind`/`Text`/`Foreign` return empty so this always terminates.
        for child in cur.wrapped() {
            if !matches!(child, AnyError::Kind(_)) {
                stack.push(child);
            }
        }
    }
    false
}

/// Constructs a wallet [`AnyError`] carrying `op`, `kind`, and optional `msg`.
#[must_use]
pub fn wallet_err_with_kind(op: &'static str, kind: Kind, msg: &str) -> AnyError {
    let inner = if msg.is_empty() {
        None
    } else {
        Some(AnyError::new(msg.to_string()))
    };
    WalletError::from_parts(purse_errors::Op::new(op), kind, inner).into()
}
