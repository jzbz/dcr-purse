// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Configuration, go-flags v1.5.0 CLI/INI parser, 39-step validation pipeline,
//! version metadata, and SOCKS5 proxy dialer for `dcr-purse` (spec 21, Phase 8
//! slice P1).

pub mod config;
pub mod debuglevel;
pub mod goflags;
pub mod gostd;
pub mod netparams;
pub mod socks;
pub mod tlscert;
pub mod version;

pub use config::{
    AUTH_TYPE_BASIC, AUTH_TYPE_CLIENT_CERT, Brand, Config, ConfigEnv, CreateTempAction, CurveId,
    DEFAULT_ACCOUNT_GAP_LIMIT, DEFAULT_CA_FILENAME, DEFAULT_CIRCUIT_LIMIT, DEFAULT_CSPP_SOLVER,
    DEFAULT_GAP_LIMIT, DEFAULT_LOG_DIRNAME, DEFAULT_LOG_LEVEL, DEFAULT_LOG_SIZE,
    DEFAULT_MIX_SPLIT_LIMIT, DEFAULT_PURCHASE_ACCOUNT, DEFAULT_RPC_MAX_CLIENTS,
    DEFAULT_RPC_MAX_WEBSOCKETS, DEFAULT_TICKETBUYER_LIMIT, DEFAULT_VSP_MAX_FEE, ExplicitString,
    FileLoggingSpec, FileReadError, GROUPS, INSECURE_PUB_PASSPHRASE, LoadError, LoadOutcome,
    LoadedConfig, OPTIONS, SIMULATION_PASSPHRASE, TicketBuyerOptions, VspOptions, load_config,
    parse_log_size_kib,
};
pub use debuglevel::{
    LogLevel, SUPPORTED_SUBSYSTEMS, default_subsystem_levels, format_supported_subsystems,
    parse_and_set_debug_levels,
};
pub use goflags::{
    CliParseError, GroupSpec, OptKind, OptSpec, ParsedValue, ValueSink, convert_value, parse_cli,
    parse_ini, render_help, terminal_columns,
};
pub use netparams::ActiveNet;
pub use socks::{SocksProxy, build_dial_fn, bypasses_proxy, direct_dial, socks5_connect};
