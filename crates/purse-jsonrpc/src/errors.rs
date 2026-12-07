// SPDX-License-Identifier: ISC
//! JSON-RPC error conversion and predefined error values mirroring
//! dcrwallet's `internal/rpc/jsonrpc/errors.go`.

use dcroxide_dcrjson::{RPCError, RPCErrorCode, codes, err_rpc_internal};
use purse_errors::{AnyError, Kind};

/// Error returned by a [`crate::PassthroughCaller`] call to `dcrd`.
#[derive(Clone, Debug)]
pub enum PassthroughError {
    /// A JSON-RPC error returned by `dcrd` (preserves exact code and message,
    /// matching Go's `case *wsrpc.Error`).
    Rpc {
        /// JSON-RPC error code from `dcrd`.
        code: RPCErrorCode,
        /// JSON-RPC error message from `dcrd`.
        message: String,
    },
    /// A local transport/wallet error (converted via [`convert_any_error`]).
    Other(AnyError),
}

impl PassthroughError {
    /// Convert to a JSON-RPC [`RPCError`] matching Go's `convertError`.
    pub fn into_rpc_error(self) -> RPCError {
        match self {
            Self::Rpc { code, message } => RPCError { code, message },
            Self::Other(err) => convert_any_error(&err),
        }
    }
}

/// Convert a wallet/store/network error to a JSON-RPC error, matching
/// dcrwallet's `convertError` (`internal/rpc/jsonrpc/errors.go:16-49`).
pub fn convert_any_error(err: &AnyError) -> RPCError {
    let code = match err.as_kind() {
        Some(Kind::Bug) => err_rpc_internal().code,
        Some(Kind::Encoding) => codes::INVALID_PARAMETER,
        Some(Kind::Locked) => codes::WALLET_UNLOCK_NEEDED,
        Some(Kind::Passphrase) => codes::WALLET_PASSPHRASE_INCORRECT,
        Some(Kind::NoPeers) => codes::CLIENT_NOT_CONNECTED,
        Some(Kind::InsufficientBalance) => codes::WALLET_INSUFFICIENT_FUNDS,
        _ => codes::WALLET,
    };
    RPCError::new(code, &err.to_string())
}

/// Construct an [`RPCError`] with the given code and message.
pub fn rpc_error(code: RPCErrorCode, msg: impl Into<String>) -> RPCError {
    RPCError {
        code,
        message: msg.into(),
    }
}

/// `errUnloadedWallet` (`errors.go:67-70`).
pub fn err_unloaded_wallet() -> RPCError {
    RPCError::new(
        codes::WALLET,
        "request requires a wallet but wallet has not loaded yet",
    )
}

/// `errRPCClientNotConnected` (`errors.go:72-75`).
pub fn err_rpc_client_not_connected() -> RPCError {
    RPCError::new(
        codes::CLIENT_NOT_CONNECTED,
        "disconnected from consensus RPC",
    )
}

/// `errNoNetwork` (`errors.go:77-80`).
pub fn err_no_network() -> RPCError {
    RPCError::new(codes::CLIENT_NOT_CONNECTED, "disconnected from network")
}

/// `errAccountNotFound` (`errors.go:82-85`).
pub fn err_account_not_found() -> RPCError {
    RPCError::new(codes::WALLET_INVALID_ACCOUNT_NAME, "account not found")
}

/// `errAddressNotInWallet` (`errors.go:87-90`).
pub fn err_address_not_in_wallet() -> RPCError {
    RPCError::new(codes::WALLET, "address not found in wallet")
}

/// `errNotImportedAccount` (`errors.go:92-95`).
pub fn err_not_imported_account() -> RPCError {
    RPCError::new(
        codes::WALLET,
        "imported addresses must belong to the imported account",
    )
}

/// `errNeedPositiveAmount` (`errors.go:97-100`).
pub fn err_need_positive_amount() -> RPCError {
    RPCError::new(codes::INVALID_PARAMETER, "amount must be positive")
}

/// `errWalletUnlockNeeded` (`errors.go:102-105`).
pub fn err_wallet_unlock_needed() -> RPCError {
    RPCError::new(
        codes::WALLET_UNLOCK_NEEDED,
        "wallet or account locked; use walletpassphrase or unlockaccount first",
    )
}

/// `errReservedAccountName` (`errors.go:107-110`).
pub fn err_reserved_account_name() -> RPCError {
    RPCError::new(
        codes::INVALID_PARAMETER,
        "account name is reserved by RPC server",
    )
}

/// `unimplemented` handler error (`methods.go:204-209`).
pub fn err_unimplemented() -> RPCError {
    RPCError::new(codes::UNIMPLEMENTED, "Method unimplemented")
}

/// `unsupported` handler error (`methods.go:213-218`).
pub fn err_unsupported() -> RPCError {
    RPCError::new(-1, "Request unsupported by dcrwallet")
}
