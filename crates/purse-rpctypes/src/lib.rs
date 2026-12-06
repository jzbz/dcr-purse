// SPDX-License-Identifier: ISC
//! Wallet JSON-RPC command, result, and help definitions mirroring
//! dcrwallet's `rpc/jsonrpc/types` and `internal/rpchelp` packages at the
//! pinned commit (`54b85b33`).
//!
//! dcrwallet defines commands and results as Go structs consumed reflectively
//! by `dcrjson/v4`. This crate expresses each type as a [`GoType`] descriptor
//! over [`dcroxide_dcrjson`] (with zero `serde` dependency), preserving the
//! exact field order, struct tags (`json`, `jsonrpcdefault`, `jsonrpcusage`),
//! and English help descriptions so command parsing, marshaling, usage lines,
//! and per-method help output match dcrwallet byte for byte.
//!
//! Shared `dcrd` command and result types re-exported by dcrwallet are reused
//! directly from [`dcroxide_rpctypes`] (verified identical to `dcrd`
//! `rpc/jsonrpc/types/v4@v4.4.0` in `docs/SKEW.md`).

use dcroxide_dcrjson::{GoType, Method, Registry, StructField};

pub mod help;
pub mod helpdescs;
pub mod methods;
pub mod results;

pub use methods::{
    register_all, register_backup_wallet_cmd, register_dcrd_cmds, register_wallet_cmds,
    register_ws_cmds,
};

/// The Go display name of the method type used to register wallet method and
/// parameter pairs with `dcrjson` (dcrwallet `types.Method`).
pub const METHOD_TYPE_NAME: &str = "types.Method";

/// A method key of the `types.Method` dynamic type (dcrwallet `types.Method`).
pub fn method(name: &str) -> Method {
    Method::typed(METHOD_TYPE_NAME, name)
}

/// Build a [`Registry`] populated with every standard dcrwallet JSON-RPC
/// command (85 wallet methods, 18 shared `dcrd` methods, and 1 websocket
/// method `authenticate`).
pub fn wallet_registry() -> Registry {
    let mut reg = Registry::new();
    register_all(&mut reg);
    reg
}

/// Build a [`Registry`] populated with every standard dcrwallet JSON-RPC
/// command plus dcr-purse extensions (`backupwallet` per ADR-0018).
pub fn wallet_registry_with_extensions() -> Registry {
    let mut reg = wallet_registry();
    register_backup_wallet_cmd(&mut reg);
    reg
}

/// A plain exported field with no struct tags.
pub(crate) fn f(name: &str, typ: GoType) -> StructField {
    StructField::new(name, typ)
}

/// A named struct type in the `types` package.
pub(crate) fn strukt(name: &str, fields: Vec<StructField>) -> GoType {
    GoType::strukt("types", name, fields)
}

/// A defined string type in the `types` package.
pub(crate) fn named_str(name: &str) -> GoType {
    GoType::Named(
        "types".to_string(),
        name.to_string(),
        Box::new(GoType::String),
    )
}
