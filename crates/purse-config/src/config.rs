// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Complete 81-option registry and 39-step `loadConfig` validation pipeline
//! (`dcrwallet/config.go`, spec 21 §4.1 & §5.2, ADR-0005, OQ1–OQ7).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::net::ToSocketAddrs;
use std::path::Path;

use purse_dcrutil::Amount;
use purse_txrules::DEFAULT_RELAY_FEE_PER_KB;

use crate::debuglevel::{
    LogLevel, default_subsystem_levels, format_supported_subsystems, parse_and_set_debug_levels,
};
use crate::goflags::{
    CliParseError, GroupSpec, OptKind, OptSpec, ParsedValue, ValueSink, parse_cli, parse_ini,
    render_help, terminal_columns,
};
use crate::gostd::{
    app_data_dir, clean_and_expand_path, filepath_base, filepath_ext, filepath_join, go_quote,
    join_host_port, normalize_address, normalize_addresses, split_host_port,
};
use crate::netparams::ActiveNet;
use crate::socks::SocksProxy;
use crate::version::{GOOS, format_cli_version};

/// Authentication type `"basic"`.
pub const AUTH_TYPE_BASIC: &str = "basic";
/// Authentication type `"clientcert"`.
pub const AUTH_TYPE_CLIENT_CERT: &str = "clientcert";

/// Default public wallet passphrase (`wallet.InsecurePubPassphrase`).
pub const INSECURE_PUB_PASSPHRASE: &str = "public";
/// Default simulation private passphrase (`wallet.SimulationPassphrase`).
pub const SIMULATION_PASSPHRASE: &str = "password";

/// Default address discovery gap limit (`wallet.DefaultGapLimit`).
pub const DEFAULT_GAP_LIMIT: u32 = 20;
/// Default account discovery gap limit (`wallet.DefaultAccountGapLimit`).
pub const DEFAULT_ACCOUNT_GAP_LIMIT: i64 = 10;
/// Default Tor circuit limit (`--circuitlimit`).
pub const DEFAULT_CIRCUIT_LIMIT: i64 = 32;
/// Default max concurrent mixes per amount (`--mixsplitlimit`).
pub const DEFAULT_MIX_SPLIT_LIMIT: i64 = 10;
/// Default VSP max fee (`0.2 DCR` = `20_000_000` atoms).
pub const DEFAULT_VSP_MAX_FEE: i64 = 20_000_000;
/// Default HTTP POST max clients (`--rpcmaxclients`).
pub const DEFAULT_RPC_MAX_CLIENTS: i64 = 10;
/// Default WebSocket max clients (`--rpcmaxwebsockets`).
pub const DEFAULT_RPC_MAX_WEBSOCKETS: i64 = 25;
/// Default log level (`--debuglevel`).
pub const DEFAULT_LOG_LEVEL: &str = "info";
/// Default log rotation size (`--logsize`).
pub const DEFAULT_LOG_SIZE: &str = "10M";
/// Default log subdirectory name.
pub const DEFAULT_LOG_DIRNAME: &str = "logs";
/// Default dcrd CA copy filename in appdata.
pub const DEFAULT_CA_FILENAME: &str = "dcrd.cert";
/// Default ticket purchase account (`--purchaseaccount`).
pub const DEFAULT_PURCHASE_ACCOUNT: &str = "default";
/// Default ticket buyer per-block limit (`--ticketbuyer.limit`).
pub const DEFAULT_TICKETBUYER_LIMIT: u64 = 1;
/// Default solver executable name (`--csppsolver`).
pub const DEFAULT_CSPP_SOLVER: &str = "csppsolver";

/// String option that records whether it was explicitly set via CLI or INI
/// (`cfgutil.ExplicitString`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplicitString {
    /// Current string value.
    pub value: String,
    explicitly_set: bool,
}

impl ExplicitString {
    /// Creates a new `ExplicitString` with a default value (`explicitly_set == false`).
    #[must_use]
    pub fn new(default_value: impl Into<String>) -> Self {
        Self {
            value: default_value.into(),
            explicitly_set: false,
        }
    }

    /// Returns `true` if set explicitly via CLI or config file.
    #[must_use]
    pub const fn explicitly_set(&self) -> bool {
        self.explicitly_set
    }

    /// Sets the value and marks it explicitly set.
    pub fn set(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.explicitly_set = true;
    }
}

/// Recognized TLS keypair curve (`cfgutil.CurveID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurveId {
    /// NIST P-256 ECDSA.
    P256,
    /// NIST P-384 ECDSA.
    P384,
    /// NIST P-521 ECDSA.
    P521,
    /// Ed25519 (default, `cfgutil.PreferredCurve`).
    Ed25519,
}

impl CurveId {
    /// Canonical flag string (`P-256`, `P-384`, `P-521`, `Ed25519`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P256 => "P-256",
            Self::P384 => "P-384",
            Self::P521 => "P-521",
            Self::Ed25519 => "Ed25519",
        }
    }

    /// Parses from the canonical curve name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            "P-521" => Some(Self::P521),
            "Ed25519" => Some(Self::Ed25519),
            _ => None,
        }
    }
}

/// Ticket buyer option group (`[Ticket Buyer Options]`, namespace `ticketbuyer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketBuyerOptions {
    /// `--ticketbuyer.balancetomaintainabsolute` (atoms).
    pub balance_to_maintain_absolute: i64,
    /// `--ticketbuyer.limit`.
    pub limit: u64,
    /// `--ticketbuyer.votingaccount`.
    pub voting_account: String,
}

/// VSP option group (`[VSP Options]`, namespace `vsp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VspOptions {
    /// `--vsp.url`.
    pub url: String,
    /// `--vsp.pubkey`.
    pub pub_key: String,
    /// `--vsp.sync`.
    pub sync: bool,
    /// `--vsp.maxfee` (atoms).
    pub max_fee: i64,
}

/// Resolved daemon configuration covering all 81 options (`dcrwallet/config.go`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// 1. `-C, --configfile`
    pub config_file: ExplicitString,
    /// 2. `-V, --version`
    pub show_version: bool,
    /// 3. `--create`
    pub create: bool,
    /// 4. `--createtemp`
    pub create_temp: bool,
    /// 5. `--createwatchingonly`
    pub create_watching_only: bool,
    /// 6. `-A, --appdata`
    pub app_data_dir: ExplicitString,
    /// 7. `--testnet`
    pub test_net: bool,
    /// 8. `--simnet`
    pub sim_net: bool,
    /// 9. `--noinitialload`
    pub no_initial_load: bool,
    /// 10. `-d, --debuglevel`
    pub debug_level: String,
    /// 11. `--logdir`
    pub log_dir: ExplicitString,
    /// 12. `--logsize`
    pub log_size: String,
    /// 13. `--nofilelogging`
    pub no_file_logging: bool,
    /// 14. `--profile`
    pub profile: Vec<String>,
    /// 15. `--memprofile`
    pub mem_profile: String,
    /// 16. `--cpuprofile`
    pub cpu_profile: String,

    /// 17. `--walletpass`
    pub wallet_pass: String,
    /// 18. `--promptpass`
    pub prompt_pass: bool,
    /// 19. `--pass`
    pub pass: String,
    /// 20. `--promptpublicpass`
    pub prompt_public_pass: bool,
    /// 21. `--enableticketbuyer`
    pub enable_ticket_buyer: bool,
    /// 22. `--enablevoting`
    pub enable_voting: bool,
    /// 23. `--purchaseaccount`
    pub purchase_account: String,
    /// 24. `--gaplimit`
    pub gap_limit: u32,
    /// 25. `--watchlast`
    pub watch_last: u32,
    /// 26. `--manualtickets`
    pub manual_tickets: bool,
    /// 27. `--allowhighfees`
    pub allow_high_fees: bool,
    /// 28. `--txfee` (atoms/kB)
    pub relay_fee: i64,
    /// 29. `--accountgaplimit`
    pub account_gap_limit: i64,
    /// 30. `--disablecointypeupgrades`
    pub disable_coin_type_upgrades: bool,

    /// 31. `-c, --rpcconnect`
    pub rpc_connect: String,
    /// 32. `--cafile`
    pub ca_file: ExplicitString,
    /// 33. `--clientcafile`
    pub client_ca_file: ExplicitString,
    /// 34. `--noclienttls`
    pub disable_client_tls: bool,
    /// 35. `--dcrdusername`
    pub dcrd_username: String,
    /// 36. `--dcrdpassword`
    pub dcrd_password: String,
    /// 37. `--dcrdclientcert`
    pub dcrd_client_cert: ExplicitString,
    /// 38. `--dcrdclientkey`
    pub dcrd_client_key: ExplicitString,
    /// 39. `--dcrdauthtype`
    pub dcrd_auth_type: String,

    /// 40. `--proxy`
    pub proxy: String,
    /// 41. `--proxyuser`
    pub proxy_user: String,
    /// 42. `--proxypass`
    pub proxy_pass: String,
    /// 43. `--circuitlimit`
    pub circuit_limit: i64,
    /// 44. `--torisolation`
    pub tor_isolation: bool,
    /// 45. `--nodcrdproxy`
    pub no_dcrd_proxy: bool,

    /// 46. `--offline`
    pub offline: bool,

    /// 47. `--spv`
    pub spv: bool,
    /// 48. `--spvconnect`
    pub spv_connect: Vec<String>,
    /// 49. `--spvdisablerelaytx`
    pub spv_disable_relay_tx: bool,

    /// 50. `--rpccert`
    pub rpc_cert: ExplicitString,
    /// 51. `--rpckey`
    pub rpc_key: ExplicitString,
    /// 52. `--tlscurve`
    pub tls_curve: CurveId,
    /// 53. `--onetimetlskey`
    pub one_time_tls_key: bool,
    /// 54. `--noservertls`
    pub disable_server_tls: bool,
    /// 55. `--grpclisten`
    pub grpc_listeners: Vec<String>,
    /// 56. `--rpclisten`
    pub legacy_rpc_listeners: Vec<String>,
    /// 57. `--nogrpc`
    pub no_grpc: bool,
    /// 58. `--nolegacyrpc`
    pub no_legacy_rpc: bool,
    /// 59. `--rpcmaxclients`
    pub legacy_rpc_max_clients: i64,
    /// 60. `--rpcmaxwebsockets`
    pub legacy_rpc_max_websockets: i64,
    /// 61. `-u, --username`
    pub username: String,
    /// 62. `-P, --password`
    pub password: String,
    /// 63. `--jsonrpcauthtype`
    pub json_rpc_auth_type: String,

    /// 64. `--pipetx`
    pub pipe_tx: Option<u64>,
    /// 65. `--piperx`
    pub pipe_rx: Option<u64>,
    /// 66. `--rpclistenerevents`
    pub rpc_listener_events: bool,
    /// 67. `--issueclientcert`
    pub issue_client_cert: bool,

    /// 68. `--mixing`
    pub mixing_enabled: bool,
    /// 69. `--csppsolver`
    pub cspp_solver: ExplicitString,
    /// 70. `--mixedaccount` (raw `"account/branch"`)
    pub mixed_account: String,
    /// Parsed mixed account name (step 23).
    pub mixed_account_name: String,
    /// Parsed mixed account branch `0` or `1` (step 23).
    pub mixed_branch: u32,
    /// 71. `--ticketsplitaccount`
    pub ticket_split_account: String,
    /// 72. `--changeaccount`
    pub change_account: String,
    /// 73. `--mixchange`
    pub mix_change: bool,
    /// 74. `--mixsplitlimit`
    pub mix_split_limit: i64,

    /// 75–77. `[Ticket Buyer Options]`
    pub tb_opts: TicketBuyerOptions,
    /// 78–81. `[VSP Options]`
    pub vsp_opts: VspOptions,
}

impl Config {
    /// Returns the active network implied by `test_net` and `sim_net`.
    #[must_use]
    pub const fn active_net(&self) -> ActiveNet {
        if self.test_net {
            ActiveNet::TestNet3
        } else if self.sim_net {
            ActiveNet::SimNet
        } else {
            ActiveNet::MainNet
        }
    }

    /// Builds default configuration values anchored at `default_app_data` for
    /// `brand` (`config.go:345-389`).
    #[must_use]
    pub fn defaults(default_app_data: &str, brand: Brand, is_windows: bool) -> Self {
        let j = |name: &str| filepath_join(&[default_app_data, name], is_windows);
        Self {
            config_file: ExplicitString::new(j(brand.config_filename())),
            show_version: false,
            create: false,
            create_temp: false,
            create_watching_only: false,
            app_data_dir: ExplicitString::new(default_app_data),
            test_net: false,
            sim_net: false,
            no_initial_load: false,
            debug_level: DEFAULT_LOG_LEVEL.to_string(),
            log_dir: ExplicitString::new(j(DEFAULT_LOG_DIRNAME)),
            log_size: DEFAULT_LOG_SIZE.to_string(),
            no_file_logging: false,
            profile: Vec::new(),
            mem_profile: String::new(),
            cpu_profile: String::new(),

            wallet_pass: INSECURE_PUB_PASSPHRASE.to_string(),
            prompt_pass: false,
            pass: String::new(),
            prompt_public_pass: false,
            enable_ticket_buyer: false,
            enable_voting: false,
            purchase_account: DEFAULT_PURCHASE_ACCOUNT.to_string(),
            gap_limit: DEFAULT_GAP_LIMIT,
            watch_last: 0,
            manual_tickets: false,
            allow_high_fees: false,
            relay_fee: DEFAULT_RELAY_FEE_PER_KB.0,
            account_gap_limit: DEFAULT_ACCOUNT_GAP_LIMIT,
            disable_coin_type_upgrades: false,

            rpc_connect: String::new(),
            ca_file: ExplicitString::new(""),
            client_ca_file: ExplicitString::new(j("clients.pem")),
            disable_client_tls: false,
            dcrd_username: String::new(),
            dcrd_password: String::new(),
            dcrd_client_cert: ExplicitString::new(j("dcrd-client.cert")),
            dcrd_client_key: ExplicitString::new(j("dcrd-client.key")),
            dcrd_auth_type: AUTH_TYPE_BASIC.to_string(),

            proxy: String::new(),
            proxy_user: String::new(),
            proxy_pass: String::new(),
            circuit_limit: DEFAULT_CIRCUIT_LIMIT,
            tor_isolation: false,
            no_dcrd_proxy: false,

            offline: false,
            spv: false,
            spv_connect: Vec::new(),
            spv_disable_relay_tx: false,

            rpc_cert: ExplicitString::new(j("rpc.cert")),
            rpc_key: ExplicitString::new(j("rpc.key")),
            tls_curve: CurveId::Ed25519,
            one_time_tls_key: false,
            disable_server_tls: false,
            grpc_listeners: Vec::new(),
            legacy_rpc_listeners: Vec::new(),
            no_grpc: false,
            no_legacy_rpc: false,
            legacy_rpc_max_clients: DEFAULT_RPC_MAX_CLIENTS,
            legacy_rpc_max_websockets: DEFAULT_RPC_MAX_WEBSOCKETS,
            username: String::new(),
            password: String::new(),
            json_rpc_auth_type: AUTH_TYPE_BASIC.to_string(),

            pipe_tx: None,
            pipe_rx: None,
            rpc_listener_events: false,
            issue_client_cert: false,

            mixing_enabled: false,
            cspp_solver: ExplicitString::new(DEFAULT_CSPP_SOLVER),
            mixed_account: String::new(),
            mixed_account_name: String::new(),
            mixed_branch: 0,
            ticket_split_account: String::new(),
            change_account: String::new(),
            mix_change: false,
            mix_split_limit: DEFAULT_MIX_SPLIT_LIMIT,

            tb_opts: TicketBuyerOptions {
                balance_to_maintain_absolute: 0,
                limit: DEFAULT_TICKETBUYER_LIMIT,
                voting_account: String::new(),
            },
            vsp_opts: VspOptions {
                url: String::new(),
                pub_key: String::new(),
                sync: false,
                max_fee: DEFAULT_VSP_MAX_FEE,
            },
        }
    }

    /// Returns the SOCKS5 proxy configuration when `--proxy` is non-empty.
    #[must_use]
    pub fn socks_proxy(&self) -> Option<SocksProxy> {
        if self.proxy.is_empty() {
            return None;
        }
        Some(SocksProxy {
            addr: self.proxy.clone(),
            username: self.proxy_user.clone(),
            password: self.proxy_pass.clone(),
            tor_isolation: self.tor_isolation,
            circuit_limit: u32::try_from(self.circuit_limit).unwrap_or(0),
        })
    }

    /// Returns the SOCKS5 proxy configuration for `dcrd` connections (returns
    /// `None` when `--nodcrdproxy` is set).
    #[must_use]
    pub fn dcrd_socks_proxy(&self) -> Option<SocksProxy> {
        if self.no_dcrd_proxy {
            None
        } else {
            self.socks_proxy()
        }
    }

    fn default_literal(&self, spec: &OptSpec) -> String {
        match spec.index {
            0 => self.config_file.value.clone(),
            5 => self.app_data_dir.value.clone(),
            9 => self.debug_level.clone(),
            10 => self.log_dir.value.clone(),
            11 => self.log_size.clone(),
            22 => self.purchase_account.clone(),
            23 => self.gap_limit.to_string(),
            27 => Amount(self.relay_fee).to_string(),
            28 => self.account_gap_limit.to_string(),
            32 => self.client_ca_file.value.clone(),
            36 => self.dcrd_client_cert.value.clone(),
            37 => self.dcrd_client_key.value.clone(),
            38 => self.dcrd_auth_type.clone(),
            42 => self.circuit_limit.to_string(),
            49 => self.rpc_cert.value.clone(),
            50 => self.rpc_key.value.clone(),
            51 => self.tls_curve.as_str().to_string(),
            58 => self.legacy_rpc_max_clients.to_string(),
            59 => self.legacy_rpc_max_websockets.to_string(),
            62 => self.json_rpc_auth_type.clone(),
            68 => self.cspp_solver.value.clone(),
            73 => self.mix_split_limit.to_string(),
            74 => Amount(self.tb_opts.balance_to_maintain_absolute).to_string(),
            75 => self.tb_opts.limit.to_string(),
            80 => Amount(self.vsp_opts.max_fee).to_string(),
            _ => String::new(),
        }
    }
}

impl ValueSink for Config {
    fn apply(&mut self, spec: &OptSpec, value: ParsedValue, clear_slice_first: bool) {
        let b = |v: ParsedValue| match v {
            ParsedValue::Bool(x) => x,
            _ => unreachable!("expected Bool"),
        };
        let s = |v: ParsedValue| match v {
            ParsedValue::String(x) => x,
            _ => unreachable!("expected String"),
        };
        let u32v = |v: ParsedValue| match v {
            ParsedValue::Uint32(x) => x,
            _ => unreachable!("expected Uint32"),
        };
        let i64v = |v: ParsedValue| match v {
            ParsedValue::Int64(x) => x,
            _ => unreachable!("expected Int64"),
        };
        let u64v = |v: ParsedValue| match v {
            ParsedValue::Uint64(x) => x,
            _ => unreachable!("expected Uint64"),
        };
        let amtv = |v: ParsedValue| match v {
            ParsedValue::Amount(x) => x,
            _ => unreachable!("expected Amount"),
        };
        let crvv = |v: ParsedValue| match v {
            ParsedValue::Curve(x) => CurveId::parse(x).expect("valid curve"),
            _ => unreachable!("expected Curve"),
        };

        match spec.index {
            0 => self.config_file.set(s(value)),
            1 => self.show_version = b(value),
            2 => self.create = b(value),
            3 => self.create_temp = b(value),
            4 => self.create_watching_only = b(value),
            5 => self.app_data_dir.set(s(value)),
            6 => self.test_net = b(value),
            7 => self.sim_net = b(value),
            8 => self.no_initial_load = b(value),
            9 => self.debug_level = s(value),
            10 => self.log_dir.set(s(value)),
            11 => self.log_size = s(value),
            12 => self.no_file_logging = b(value),
            13 => {
                if clear_slice_first {
                    self.profile.clear();
                }
                self.profile.push(s(value));
            }
            14 => self.mem_profile = s(value),
            15 => self.cpu_profile = s(value),
            16 => self.wallet_pass = s(value),
            17 => self.prompt_pass = b(value),
            18 => self.pass = s(value),
            19 => self.prompt_public_pass = b(value),
            20 => self.enable_ticket_buyer = b(value),
            21 => self.enable_voting = b(value),
            22 => self.purchase_account = s(value),
            23 => self.gap_limit = u32v(value),
            24 => self.watch_last = u32v(value),
            25 => self.manual_tickets = b(value),
            26 => self.allow_high_fees = b(value),
            27 => self.relay_fee = amtv(value),
            28 => self.account_gap_limit = i64v(value),
            29 => self.disable_coin_type_upgrades = b(value),
            30 => self.rpc_connect = s(value),
            31 => self.ca_file.set(s(value)),
            32 => self.client_ca_file.set(s(value)),
            33 => self.disable_client_tls = b(value),
            34 => self.dcrd_username = s(value),
            35 => self.dcrd_password = s(value),
            36 => self.dcrd_client_cert.set(s(value)),
            37 => self.dcrd_client_key.set(s(value)),
            38 => self.dcrd_auth_type = s(value),
            39 => self.proxy = s(value),
            40 => self.proxy_user = s(value),
            41 => self.proxy_pass = s(value),
            42 => self.circuit_limit = i64v(value),
            43 => self.tor_isolation = b(value),
            44 => self.no_dcrd_proxy = b(value),
            45 => self.offline = b(value),
            46 => self.spv = b(value),
            47 => {
                if clear_slice_first {
                    self.spv_connect.clear();
                }
                self.spv_connect.push(s(value));
            }
            48 => self.spv_disable_relay_tx = b(value),
            49 => self.rpc_cert.set(s(value)),
            50 => self.rpc_key.set(s(value)),
            51 => self.tls_curve = crvv(value),
            52 => self.one_time_tls_key = b(value),
            53 => self.disable_server_tls = b(value),
            54 => {
                if clear_slice_first {
                    self.grpc_listeners.clear();
                }
                self.grpc_listeners.push(s(value));
            }
            55 => {
                if clear_slice_first {
                    self.legacy_rpc_listeners.clear();
                }
                self.legacy_rpc_listeners.push(s(value));
            }
            56 => self.no_grpc = b(value),
            57 => self.no_legacy_rpc = b(value),
            58 => self.legacy_rpc_max_clients = i64v(value),
            59 => self.legacy_rpc_max_websockets = i64v(value),
            60 => self.username = s(value),
            61 => self.password = s(value),
            62 => self.json_rpc_auth_type = s(value),
            63 => self.pipe_tx = Some(u64v(value)),
            64 => self.pipe_rx = Some(u64v(value)),
            65 => self.rpc_listener_events = b(value),
            66 => self.issue_client_cert = b(value),
            67 => self.mixing_enabled = b(value),
            68 => self.cspp_solver.set(s(value)),
            69 => self.mixed_account = s(value),
            70 => self.ticket_split_account = s(value),
            71 => self.change_account = s(value),
            72 => self.mix_change = b(value),
            73 => self.mix_split_limit = i64v(value),
            74 => self.tb_opts.balance_to_maintain_absolute = amtv(value),
            75 => self.tb_opts.limit = u64v(value),
            76 => self.tb_opts.voting_account = s(value),
            77 => self.vsp_opts.url = s(value),
            78 => self.vsp_opts.pub_key = s(value),
            79 => self.vsp_opts.sync = b(value),
            80 => self.vsp_opts.max_fee = amtv(value),
            _ => unreachable!("option index out of range"),
        }
    }
}

/// The three option groups of `dcrwallet/config.go` in exact help order.
pub const GROUPS: [GroupSpec; 3] = [
    GroupSpec {
        name: "Application Options",
        namespace: "",
    },
    GroupSpec {
        name: "Ticket Buyer Options",
        namespace: "ticketbuyer",
    },
    GroupSpec {
        name: "VSP Options",
        namespace: "vsp",
    },
];

/// All 81 options in exact `dcrwallet/config.go:84-197` struct / help order.
pub const OPTIONS: [OptSpec; 81] = [
    // Application Options (0..74)
    OptSpec {
        index: 0,
        group: 0,
        long: "configfile",
        short: Some('C'),
        field: "ConfigFile",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Path to configuration file",
    },
    OptSpec {
        index: 1,
        group: 0,
        long: "version",
        short: Some('V'),
        field: "ShowVersion",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Display version information and exit",
    },
    OptSpec {
        index: 2,
        group: 0,
        long: "create",
        short: None,
        field: "Create",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Create new wallet",
    },
    OptSpec {
        index: 3,
        group: 0,
        long: "createtemp",
        short: None,
        field: "CreateTemp",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Create simulation wallet in nonstandard --appdata; private passphrase is 'password'",
    },
    OptSpec {
        index: 4,
        group: 0,
        long: "createwatchingonly",
        short: None,
        field: "CreateWatchingOnly",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Create watching wallet from account extended pubkey",
    },
    OptSpec {
        index: 5,
        group: 0,
        long: "appdata",
        short: Some('A'),
        field: "AppDataDir",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Application data directory for wallet config, databases and logs",
    },
    OptSpec {
        index: 6,
        group: 0,
        long: "testnet",
        short: None,
        field: "TestNet",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Use the test network",
    },
    OptSpec {
        index: 7,
        group: 0,
        long: "simnet",
        short: None,
        field: "SimNet",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Use the simulation test network",
    },
    OptSpec {
        index: 8,
        group: 0,
        long: "noinitialload",
        short: None,
        field: "NoInitialLoad",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Defer wallet creation/opening on startup and enable loading wallets over RPC",
    },
    OptSpec {
        index: 9,
        group: 0,
        long: "debuglevel",
        short: Some('d'),
        field: "DebugLevel",
        kind: OptKind::String,
        hide_default: false,
        description: "Logging level {trace, debug, info, warn, error, critical}",
    },
    OptSpec {
        index: 10,
        group: 0,
        long: "logdir",
        short: None,
        field: "LogDir",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Directory to log output.",
    },
    OptSpec {
        index: 11,
        group: 0,
        long: "logsize",
        short: None,
        field: "LogSize",
        kind: OptKind::String,
        hide_default: false,
        description: "Maximum size of log file before it is rotated",
    },
    OptSpec {
        index: 12,
        group: 0,
        long: "nofilelogging",
        short: None,
        field: "NoFileLogging",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable file logging",
    },
    OptSpec {
        index: 13,
        group: 0,
        long: "profile",
        short: None,
        field: "Profile",
        kind: OptKind::StringSlice,
        hide_default: false,
        description: "Enable HTTP profiling this interface/port",
    },
    OptSpec {
        index: 14,
        group: 0,
        long: "memprofile",
        short: None,
        field: "MemProfile",
        kind: OptKind::String,
        hide_default: false,
        description: "Write mem profile to the specified file",
    },
    OptSpec {
        index: 15,
        group: 0,
        long: "cpuprofile",
        short: None,
        field: "CPUProfile",
        kind: OptKind::String,
        hide_default: false,
        description: "Write cpu profile to the specified file",
    },
    OptSpec {
        index: 16,
        group: 0,
        long: "walletpass",
        short: None,
        field: "WalletPass",
        kind: OptKind::String,
        hide_default: true,
        description: "Public wallet password; required when created with one",
    },
    OptSpec {
        index: 17,
        group: 0,
        long: "promptpass",
        short: None,
        field: "PromptPass",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Prompt for private passphase from terminal and unlock without timeout",
    },
    OptSpec {
        index: 18,
        group: 0,
        long: "pass",
        short: None,
        field: "Pass",
        kind: OptKind::String,
        hide_default: false,
        description: "Unlock with private passphrase",
    },
    OptSpec {
        index: 19,
        group: 0,
        long: "promptpublicpass",
        short: None,
        field: "PromptPublicPass",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Prompt for public passphrase from terminal",
    },
    OptSpec {
        index: 20,
        group: 0,
        long: "enableticketbuyer",
        short: None,
        field: "EnableTicketBuyer",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Enable the automatic ticket buyer",
    },
    OptSpec {
        index: 21,
        group: 0,
        long: "enablevoting",
        short: None,
        field: "EnableVoting",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Automatically vote on winning tickets",
    },
    OptSpec {
        index: 22,
        group: 0,
        long: "purchaseaccount",
        short: None,
        field: "PurchaseAccount",
        kind: OptKind::String,
        hide_default: false,
        description: "Account to autobuy tickets from",
    },
    OptSpec {
        index: 23,
        group: 0,
        long: "gaplimit",
        short: None,
        field: "GapLimit",
        kind: OptKind::Uint32,
        hide_default: false,
        description: "Allowed unused address gap between used addresses of accounts",
    },
    OptSpec {
        index: 24,
        group: 0,
        long: "watchlast",
        short: None,
        field: "WatchLast",
        kind: OptKind::Uint32,
        hide_default: false,
        description: "Limit watched previous addresses of each HD account branch",
    },
    OptSpec {
        index: 25,
        group: 0,
        long: "manualtickets",
        short: None,
        field: "ManualTickets",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Do not discover new tickets through network synchronization",
    },
    OptSpec {
        index: 26,
        group: 0,
        long: "allowhighfees",
        short: None,
        field: "AllowHighFees",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Do not perform high fee checks",
    },
    OptSpec {
        index: 27,
        group: 0,
        long: "txfee",
        short: None,
        field: "RelayFee",
        kind: OptKind::AmountFlag,
        hide_default: false,
        description: "Transaction fee per kilobyte",
    },
    OptSpec {
        index: 28,
        group: 0,
        long: "accountgaplimit",
        short: None,
        field: "AccountGapLimit",
        kind: OptKind::Int,
        hide_default: false,
        description: "Allowed gap of unused accounts",
    },
    OptSpec {
        index: 29,
        group: 0,
        long: "disablecointypeupgrades",
        short: None,
        field: "DisableCoinTypeUpgrades",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Never upgrade from legacy to SLIP0044 coin type keys",
    },
    OptSpec {
        index: 30,
        group: 0,
        long: "rpcconnect",
        short: Some('c'),
        field: "RPCConnect",
        kind: OptKind::String,
        hide_default: false,
        description: "Network address of dcrd RPC server",
    },
    OptSpec {
        index: 31,
        group: 0,
        long: "cafile",
        short: None,
        field: "CAFile",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "dcrd RPC Certificate Authority",
    },
    OptSpec {
        index: 32,
        group: 0,
        long: "clientcafile",
        short: None,
        field: "ClientCAFile",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Certficate Authority to verify TLS client certificates",
    },
    OptSpec {
        index: 33,
        group: 0,
        long: "noclienttls",
        short: None,
        field: "DisableClientTLS",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable TLS for dcrd RPC; only allowed when connecting to localhost",
    },
    OptSpec {
        index: 34,
        group: 0,
        long: "dcrdusername",
        short: None,
        field: "DcrdUsername",
        kind: OptKind::String,
        hide_default: false,
        description: "dcrd RPC username; overrides --username",
    },
    OptSpec {
        index: 35,
        group: 0,
        long: "dcrdpassword",
        short: None,
        field: "DcrdPassword",
        kind: OptKind::String,
        hide_default: true,
        description: "dcrd RPC password; overrides --password",
    },
    OptSpec {
        index: 36,
        group: 0,
        long: "dcrdclientcert",
        short: None,
        field: "DcrdClientCert",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "TLS client certificate to present to authenticate RPC connections to dcrd",
    },
    OptSpec {
        index: 37,
        group: 0,
        long: "dcrdclientkey",
        short: None,
        field: "DcrdClientKey",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Key for dcrd RPC client certificate",
    },
    OptSpec {
        index: 38,
        group: 0,
        long: "dcrdauthtype",
        short: None,
        field: "DcrdAuthType",
        kind: OptKind::String,
        hide_default: false,
        description: "Method for dcrd JSON-RPC client authentication (basic or clientcert)",
    },
    OptSpec {
        index: 39,
        group: 0,
        long: "proxy",
        short: None,
        field: "Proxy",
        kind: OptKind::String,
        hide_default: false,
        description: "Establish network connections and DNS lookups through a SOCKS5 proxy (e.g. 127.0.0.1:9050)",
    },
    OptSpec {
        index: 40,
        group: 0,
        long: "proxyuser",
        short: None,
        field: "ProxyUser",
        kind: OptKind::String,
        hide_default: false,
        description: "Proxy server username",
    },
    OptSpec {
        index: 41,
        group: 0,
        long: "proxypass",
        short: None,
        field: "ProxyPass",
        kind: OptKind::String,
        hide_default: true,
        description: "Proxy server password",
    },
    OptSpec {
        index: 42,
        group: 0,
        long: "circuitlimit",
        short: None,
        field: "CircuitLimit",
        kind: OptKind::Int,
        hide_default: false,
        description: "Set maximum number of open Tor circuits; used only when --torisolation is enabled",
    },
    OptSpec {
        index: 43,
        group: 0,
        long: "torisolation",
        short: None,
        field: "TorIsolation",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Enable Tor stream isolation by randomizing user credentials for each connection",
    },
    OptSpec {
        index: 44,
        group: 0,
        long: "nodcrdproxy",
        short: None,
        field: "NoDcrdProxy",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Never use configured proxy to dial dcrd websocket connectons",
    },
    OptSpec {
        index: 45,
        group: 0,
        long: "offline",
        short: None,
        field: "Offline",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Do not sync the wallet",
    },
    OptSpec {
        index: 46,
        group: 0,
        long: "spv",
        short: None,
        field: "SPV",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Sync using simplified payment verification",
    },
    OptSpec {
        index: 47,
        group: 0,
        long: "spvconnect",
        short: None,
        field: "SPVConnect",
        kind: OptKind::StringSlice,
        hide_default: false,
        description: "SPV sync only with specified peers; disables DNS seeding",
    },
    OptSpec {
        index: 48,
        group: 0,
        long: "spvdisablerelaytx",
        short: None,
        field: "SPVDisableRelayTx",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable receiving mempool transactions when in SPV mode",
    },
    OptSpec {
        index: 49,
        group: 0,
        long: "rpccert",
        short: None,
        field: "RPCCert",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "RPC server TLS certificate",
    },
    OptSpec {
        index: 50,
        group: 0,
        long: "rpckey",
        short: None,
        field: "RPCKey",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "RPC server TLS key",
    },
    OptSpec {
        index: 51,
        group: 0,
        long: "tlscurve",
        short: None,
        field: "TLSCurve",
        kind: OptKind::CurveFlag,
        hide_default: false,
        description: "Curve to use when generating TLS keypairs",
    },
    OptSpec {
        index: 52,
        group: 0,
        long: "onetimetlskey",
        short: None,
        field: "OneTimeTLSKey",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Generate self-signed TLS keypairs each startup; only write certificate file",
    },
    OptSpec {
        index: 53,
        group: 0,
        long: "noservertls",
        short: None,
        field: "DisableServerTLS",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable TLS for the RPC servers; only allowed when binding to localhost",
    },
    OptSpec {
        index: 54,
        group: 0,
        long: "grpclisten",
        short: None,
        field: "GRPCListeners",
        kind: OptKind::StringSlice,
        hide_default: false,
        description: "Listen for gRPC connections on this interface",
    },
    OptSpec {
        index: 55,
        group: 0,
        long: "rpclisten",
        short: None,
        field: "LegacyRPCListeners",
        kind: OptKind::StringSlice,
        hide_default: false,
        description: "Listen for JSON-RPC connections on this interface",
    },
    OptSpec {
        index: 56,
        group: 0,
        long: "nogrpc",
        short: None,
        field: "NoGRPC",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable gRPC server",
    },
    OptSpec {
        index: 57,
        group: 0,
        long: "nolegacyrpc",
        short: None,
        field: "NoLegacyRPC",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Disable JSON-RPC server",
    },
    OptSpec {
        index: 58,
        group: 0,
        long: "rpcmaxclients",
        short: None,
        field: "LegacyRPCMaxClients",
        kind: OptKind::Int64,
        hide_default: false,
        description: "Max JSON-RPC HTTP POST clients",
    },
    OptSpec {
        index: 59,
        group: 0,
        long: "rpcmaxwebsockets",
        short: None,
        field: "LegacyRPCMaxWebsockets",
        kind: OptKind::Int64,
        hide_default: false,
        description: "Max JSON-RPC websocket clients",
    },
    OptSpec {
        index: 60,
        group: 0,
        long: "username",
        short: Some('u'),
        field: "Username",
        kind: OptKind::String,
        hide_default: false,
        description: "JSON-RPC username and default dcrd RPC username",
    },
    OptSpec {
        index: 61,
        group: 0,
        long: "password",
        short: Some('P'),
        field: "Password",
        kind: OptKind::String,
        hide_default: true,
        description: "JSON-RPC password and default dcrd RPC password",
    },
    OptSpec {
        index: 62,
        group: 0,
        long: "jsonrpcauthtype",
        short: None,
        field: "JSONRPCAuthType",
        kind: OptKind::String,
        hide_default: false,
        description: "Method for JSON-RPC client authentication (basic or clientcert)",
    },
    OptSpec {
        index: 63,
        group: 0,
        long: "pipetx",
        short: None,
        field: "PipeTx",
        kind: OptKind::OptUint,
        hide_default: false,
        description: "File descriptor or handle of write end pipe to enable child -> parent process communication",
    },
    OptSpec {
        index: 64,
        group: 0,
        long: "piperx",
        short: None,
        field: "PipeRx",
        kind: OptKind::OptUint,
        hide_default: false,
        description: "File descriptor or handle of read end pipe to enable parent -> child process communication",
    },
    OptSpec {
        index: 65,
        group: 0,
        long: "rpclistenerevents",
        short: None,
        field: "RPCListenerEvents",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Notify JSON-RPC and gRPC listener addresses over the TX pipe",
    },
    OptSpec {
        index: 66,
        group: 0,
        long: "issueclientcert",
        short: None,
        field: "IssueClientCert",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Notify a client cert and key over the TX pipe for RPC authentication",
    },
    OptSpec {
        index: 67,
        group: 0,
        long: "mixing",
        short: None,
        field: "MixingEnabled",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Enable creation of mixed transactions and participation in the peer-to-peer mixing network",
    },
    OptSpec {
        index: 68,
        group: 0,
        long: "csppsolver",
        short: None,
        field: "CSPPSolver",
        kind: OptKind::ExplicitString,
        hide_default: false,
        description: "Path to CSPP solver executable (if not in PATH)",
    },
    OptSpec {
        index: 69,
        group: 0,
        long: "mixedaccount",
        short: None,
        field: "MixedAccount",
        kind: OptKind::String,
        hide_default: false,
        description: "Account/branch used to derive CoinShuffle++ mixed outputs and voting rewards",
    },
    OptSpec {
        index: 70,
        group: 0,
        long: "ticketsplitaccount",
        short: None,
        field: "TicketSplitAccount",
        kind: OptKind::String,
        hide_default: false,
        description: "Account to derive fresh addresses from for mixed ticket splits; uses mixedaccount if unset",
    },
    OptSpec {
        index: 71,
        group: 0,
        long: "changeaccount",
        short: None,
        field: "ChangeAccount",
        kind: OptKind::String,
        hide_default: false,
        description: "Account to send change when ticket autobuying or mixing; required when mixing",
    },
    OptSpec {
        index: 72,
        group: 0,
        long: "mixchange",
        short: None,
        field: "MixChange",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Use CoinShuffle++ to mix change account outputs into mix account",
    },
    OptSpec {
        index: 73,
        group: 0,
        long: "mixsplitlimit",
        short: None,
        field: "MixSplitLimit",
        kind: OptKind::Int,
        hide_default: false,
        description: "Maximum concurrent mixes for any change amount",
    },
    // Ticket Buyer Options (74..77)
    OptSpec {
        index: 74,
        group: 1,
        long: "ticketbuyer.balancetomaintainabsolute",
        short: None,
        field: "BalanceToMaintainAbsolute",
        kind: OptKind::AmountFlag,
        hide_default: false,
        description: "Amount of funds to keep in wallet when purchasing tickets",
    },
    OptSpec {
        index: 75,
        group: 1,
        long: "ticketbuyer.limit",
        short: None,
        field: "Limit",
        kind: OptKind::Uint,
        hide_default: false,
        description: "Buy no more than specified number of tickets per block (0 for no limit)",
    },
    OptSpec {
        index: 76,
        group: 1,
        long: "ticketbuyer.votingaccount",
        short: None,
        field: "VotingAccount",
        kind: OptKind::String,
        hide_default: false,
        description: "Account used to derive addresses specifying voting rights (mandatory if mixing is enabled)",
    },
    // VSP Options (77..81)
    OptSpec {
        index: 77,
        group: 2,
        long: "vsp.url",
        short: None,
        field: "URL",
        kind: OptKind::String,
        hide_default: false,
        description: "Base URL of the VSP server",
    },
    OptSpec {
        index: 78,
        group: 2,
        long: "vsp.pubkey",
        short: None,
        field: "PubKey",
        kind: OptKind::String,
        hide_default: false,
        description: "Base64 encoded public key of the VSP server. Can be found in the footer of the VSP website",
    },
    OptSpec {
        index: 79,
        group: 2,
        long: "vsp.sync",
        short: None,
        field: "Sync",
        kind: OptKind::Bool,
        hide_default: false,
        description: "Sync tickets to VSP",
    },
    OptSpec {
        index: 80,
        group: 2,
        long: "vsp.maxfee",
        short: None,
        field: "MaxFee",
        kind: OptKind::AmountFlag,
        hide_default: false,
        description: "Maximum VSP fee",
    },
];

/// Naming & policy profile for `load_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Brand {
    /// Production `dcr-purse` profile (ADR-0005, ADR-0013, ADR-0018 BK1, OQ5, OQ6).
    DcrPurse,
    /// `dcrwallet` profile for direct byte-for-byte Go config-oracle comparison.
    DcrWallet,
}

impl Brand {
    /// Application directory name passed to `app_data_dir`.
    #[must_use]
    pub const fn app_dir_name(self) -> &'static str {
        match self {
            Self::DcrPurse => "dcr-purse",
            Self::DcrWallet => "dcrwallet",
        }
    }

    /// Default configuration filename (`dcr-purse.conf` vs `dcrwallet.conf`).
    #[must_use]
    pub const fn config_filename(self) -> &'static str {
        match self {
            Self::DcrPurse => "dcr-purse.conf",
            Self::DcrWallet => "dcrwallet.conf",
        }
    }

    /// Default log filename (`dcr-purse.log` vs `dcrwallet.log`).
    #[must_use]
    pub const fn log_filename(self) -> &'static str {
        match self {
            Self::DcrPurse => "dcr-purse.log",
            Self::DcrWallet => "dcrwallet.log",
        }
    }

    /// Wallet database filename (`wallet.redb` vs `wallet.db`).
    #[must_use]
    pub const fn wallet_db_name(self) -> &'static str {
        match self {
            Self::DcrPurse => "wallet.redb",
            Self::DcrWallet => "wallet.db",
        }
    }

    /// Whether to also fall back to `dcroxide`'s `rpc.cert` (ADR-0005 item 2).
    #[must_use]
    pub const fn check_dcroxide_ca(self) -> bool {
        matches!(self, Self::DcrPurse)
    }

    /// Whether to reject `--gaplimit=0` in `load_config` (Phase 8 OQ6 (a)).
    #[must_use]
    pub const fn reject_zero_gap_limit(self) -> bool {
        matches!(self, Self::DcrPurse)
    }

    /// Exit code on `--createtemp` missing `--appdata` or `--simnet` (OQ5 (a)).
    #[must_use]
    pub const fn createtemp_misuse_exit_code(self) -> i32 {
        match self {
            Self::DcrPurse => 1,
            Self::DcrWallet => 0,
        }
    }
}

/// Environment-variable lookup callback.
pub type EnvLookupFn = Box<dyn Fn(&str) -> Option<String>>;
/// Home-directory lookup callback for the current user.
pub type CurrentHomeFn = Box<dyn Fn() -> Option<String>>;
/// File-existence check callback (`cfgutil.FileExists`).
pub type FileExistsFn = Box<dyn Fn(&str) -> Result<bool, String>>;
/// Config-file read callback.
pub type ReadFileFn = Box<dyn Fn(&str) -> Result<String, FileReadError>>;
/// `localhost` resolver callback (`net.LookupHost("localhost")`).
pub type LookupHostFn = Box<dyn Fn() -> Result<Vec<String>, String>>;

/// Injectable environment for deterministic testing and oracle comparison of
/// the 39-step `load_config` pipeline.
pub struct ConfigEnv {
    /// Program name (`argv[0]`).
    pub argv0: String,
    /// Arguments after `argv[0]`.
    pub args: Vec<String>,
    /// Target OS in Go's `GOOS` convention (`"linux"`, `"darwin"`, `"windows"`).
    pub goos: String,
    /// Brand (`Brand::DcrPurse` in production).
    pub brand: Brand,
    /// Terminal column count for `-h` help wrapping (fallback 80).
    pub terminal_cols: usize,
    /// Environment variable lookup.
    pub getenv: EnvLookupFn,
    /// Current user home directory lookup (`os/user.Current`).
    pub current_home: CurrentHomeFn,
    /// Named user home directory lookup (`os/user.Lookup`).
    pub lookup_home: EnvLookupFn,
    /// Checks whether a file or directory exists (`cfgutil.FileExists`).
    pub file_exists: FileExistsFn,
    /// Reads a config file as UTF-8, returning `Err(FileReadError)` on I/O failure.
    pub read_file: ReadFileFn,
    /// Resolves `"localhost"` (`net.LookupHost("localhost")`).
    pub lookup_localhost: LookupHostFn,
}

/// Result of reading the configuration file from `ConfigEnv::read_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReadError {
    /// Go-formatted `*os.PathError` text (e.g. `open <path>: no such file or directory`).
    pub message: String,
}

impl ConfigEnv {
    /// Constructs a `ConfigEnv` backed by the live host operating system and
    /// `Brand::DcrPurse`.
    #[must_use]
    pub fn system(argv0: String, args: Vec<String>) -> Self {
        let goos = GOOS.to_string();
        let cols = terminal_columns();
        Self {
            argv0,
            args,
            goos,
            brand: Brand::DcrPurse,
            terminal_cols: cols,
            getenv: Box::new(|k| std::env::var(k).ok()),
            current_home: Box::new(system_current_home),
            lookup_home: Box::new(system_lookup_home),
            file_exists: Box::new(system_file_exists),
            read_file: Box::new(system_read_file),
            lookup_localhost: Box::new(system_lookup_localhost),
        }
    }
}

fn system_current_home() -> Option<String> {
    if cfg!(windows) {
        std::env::var("USERPROFILE").ok()
    } else {
        std::env::var("HOME").ok()
    }
}

fn system_lookup_home(user: &str) -> Option<String> {
    #[cfg(unix)]
    {
        let contents = fs::read_to_string("/etc/passwd").ok()?;
        lookup_passwd_home(&contents, user)
    }
    #[cfg(not(unix))]
    {
        let _ = user;
        None
    }
}

/// Looks up `user`'s home directory in `/etc/passwd`-formatted text, matching
/// Go's pure-Go `os/user` fallback without requiring `unsafe` FFI.
#[cfg(any(unix, test))]
fn lookup_passwd_home(passwd: &str, user: &str) -> Option<String> {
    if user.is_empty() || user.starts_with(['+', '-']) || user.contains([':', '\0', '\n', '\r']) {
        return None;
    }
    for raw_line in passwd.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(['#', '+', '-']) {
            continue;
        }
        let mut fields = line.splitn(7, ':');
        let Some(name) = fields.next() else {
            continue;
        };
        if name != user {
            continue;
        }
        // passwd, uid, gid, gecos, home [, shell]
        let (Some(_passwd), Some(_uid), Some(_gid), Some(_gecos), Some(home)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        return (!home.is_empty()).then(|| home.to_string());
    }
    None
}

fn system_file_exists(path: &str) -> Result<bool, String> {
    match fs::metadata(Path::new(path)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("stat {path}: {}", go_io_error_tail(&e))),
    }
}

fn system_read_file(path: &str) -> Result<String, FileReadError> {
    match fs::read_to_string(Path::new(path)) {
        Ok(s) => Ok(s),
        Err(e) => Err(FileReadError {
            message: format!("open {path}: {}", go_io_error_tail(&e)),
        }),
    }
}

fn go_io_error_tail(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => {
            if cfg!(windows) {
                "The system cannot find the file specified.".to_string()
            } else {
                "no such file or directory".to_string()
            }
        }
        io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        io::ErrorKind::IsADirectory => "is a directory".to_string(),
        _ => e.to_string(),
    }
}

fn system_lookup_localhost() -> Result<Vec<String>, String> {
    let mut addrs = Vec::new();
    let mut seen = HashSet::new();
    let iter = ("localhost", 0)
        .to_socket_addrs()
        .map_err(|e| format!("lookup localhost: {e}"))?;
    for sock in iter {
        let ip = sock.ip().to_string();
        if seen.insert(ip.clone()) {
            addrs.push(ip);
        }
    }
    if addrs.is_empty() {
        addrs.push("127.0.0.1".to_string());
    }
    Ok(addrs)
}

/// What `--createtemp` needs the daemon to do when continuing startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateTempAction {
    /// `--createtemp` was not passed.
    None,
    /// `--createtemp` passed and `wallet.redb` does not exist yet: create it.
    CreateNew,
    /// `--createtemp` passed and `wallet.redb` already exists: load it.
    LoadExisting,
}

/// Output of a successful `load_config` call (all 39 steps complete).
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    /// Resolved 81-option configuration.
    pub config: Config,
    /// Remaining positional arguments (ignored by `run`).
    pub remaining_args: Vec<String>,
    /// Selected active network (`MainNet`, `TestNet3`, or `SimNet`).
    pub active_net: ActiveNet,
    /// Network data directory (`<appdata>/<net>`).
    pub net_dir: String,
    /// Wallet database file path (`<appdata>/<net>/wallet.redb`).
    pub db_path: String,
    /// Parsed subsystem log levels from `--debuglevel`.
    pub subsystem_levels: BTreeMap<String, LogLevel>,
    /// Log file path and rotation threshold in KiB (when `!no_file_logging`).
    pub file_logging: Option<FileLoggingSpec>,
    /// Non-fatal warnings collected during `load_config` (steps 13 and 38) to
    /// be logged under `DCRW` at `WRN` once the logger is initialized.
    pub warnings: Vec<String>,
    /// Action for `--createtemp`.
    pub create_temp_action: CreateTempAction,
}

/// File-logging destination and rotation threshold parsed in step 10.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileLoggingSpec {
    /// Full log file path (`<logdir>/<net>/dcr-purse.log`).
    pub log_file: String,
    /// Rotation size threshold in KiB (`logrotate` uses `1000 * size_kib` bytes).
    pub size_kib: i64,
}

/// Failure returned by `load_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    /// Primary error message (for logging / programmatic inspection).
    pub message: String,
    /// Exact bytes to print to stderr (may be empty for step 13 explicit
    /// missing config file or step 28/29 silent failures).
    pub stderr: String,
    /// Optional `[ERR] DCRW:` line to emit to the logger (step 13 explicit
    /// missing config file).
    pub log_error: Option<String>,
    /// Process exit code (`1` normally; `0` only in `Brand::DcrWallet`
    /// `--createtemp` misuse mode).
    pub exit_code: i32,
    /// File-logging setup from step 10 if reached before failure.
    pub file_logging: Option<FileLoggingSpec>,
}

/// Outcome of the 39-step `load_config` pipeline.
#[derive(Debug, Clone)]
pub enum LoadOutcome {
    /// Normal startup (including `--noinitialload` and `--createtemp`).
    Ready(Box<LoadedConfig>),
    /// `-h` / `--help`: print bytes to stdout and exit 0.
    ShowHelp(Vec<u8>),
    /// `-V` / `--version`: print line + `\n` to stdout and exit 0.
    ShowVersion(String),
    /// `--debuglevel=show`: print line + `\n` to stdout and exit 0 (includes
    /// step 10 file logging info if `!no_file_logging`).
    ShowSubsystems {
        /// Line to print (`Supported subsystems [AMGR ...]`).
        line: String,
        /// Step 10 file-logging spec (dcrwallet initializes log dir before step 11).
        file_logging: Option<FileLoggingSpec>,
    },
    /// `--create`: run interactive wallet creation wizard and exit 0 on success.
    CreateWallet(Box<LoadedConfig>),
    /// `--createwatchingonly`: run watching-only creation wizard and exit 0 on success.
    CreateWatchingOnly(Box<LoadedConfig>),
    /// Configuration/validation error.
    Error(LoadError),
}

/// Parses `--logsize` into KiB (`config.go:500-531`, spec 21 §5.2 step 10).
///
/// Matches Go's exact `loadConfig: Invalid logsize: <raw> ` error (including
/// the trailing space).
pub fn parse_log_size_kib(raw: &str) -> Result<i64, String> {
    let invalid = || format!("loadConfig: Invalid logsize: {raw} ");
    let mut units = 0usize;
    for (i, ch) in raw.char_indices() {
        if !ch.is_ascii_digit() {
            units = i;
            break;
        }
    }
    if units == 0 {
        return Err(invalid());
    }
    let num_str = &raw[..units];
    let n = crate::gostd::go_parse_int_base10(num_str, 32).map_err(|_| invalid())?;
    match &raw[units..] {
        "k" | "K" | "KiB" => Ok(n),
        "m" | "M" | "MiB" => Ok(n << 10),
        "g" | "G" | "GiB" => Ok(n << 20),
        _ => Err(invalid()),
    }
}

/// Executes the complete 39-step `loadConfig` pipeline (`dcrwallet/config.go:339-1050`,
/// spec 21 §5.2).
#[must_use]
pub fn load_config(env: &ConfigEnv) -> LoadOutcome {
    let is_windows = env.goos == "windows";
    let default_app_data = app_data_dir(&env.goos, env.brand.app_dir_name(), false, &*env.getenv);
    let dcrd_default_ca = filepath_join(
        &[
            &app_data_dir(&env.goos, "dcrd", false, &*env.getenv),
            "rpc.cert",
        ],
        is_windows,
    );
    let dcroxide_default_ca = filepath_join(
        &[
            &app_data_dir(&env.goos, "dcroxide", false, &*env.getenv),
            "rpc.cert",
        ],
        is_windows,
    );

    // Step 1: Defaults.
    let defaults = Config::defaults(&default_app_data, env.brand, is_windows);
    let render_help_str = |after_parse: bool| -> String {
        let bytes = render_help(
            &env.argv0,
            &GROUPS,
            &OPTIONS,
            is_windows,
            env.terminal_cols,
            after_parse,
            &|spec| defaults.default_literal(spec),
        );
        String::from_utf8_lossy(&bytes).into_owned()
    };

    // Step 2 & 3: Pre-parse CLI.
    let mut pre_cfg = defaults.clone();
    if let Err(err) = parse_cli(&env.args, &OPTIONS, is_windows, &mut pre_cfg) {
        return match err {
            CliParseError::HelpRequested => {
                let mut bytes = render_help(
                    &env.argv0,
                    &GROUPS,
                    &OPTIONS,
                    is_windows,
                    env.terminal_cols,
                    true,
                    &|spec| defaults.default_literal(spec),
                );
                bytes.push(b'\n');
                LoadOutcome::ShowHelp(bytes)
            }
            CliParseError::Message(msg) => {
                let help = render_help_str(true);
                LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n{help}"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging: None,
                })
            }
        };
    }

    // Step 4: Version.
    let base = filepath_base(&env.argv0, is_windows);
    let ext = filepath_ext(&base, is_windows);
    let app_name = base.strip_suffix(ext).unwrap_or(&base).to_string();
    let usage_message = format!("Use {app_name} -h to show usage");
    if pre_cfg.show_version {
        return LoadOutcome::ShowVersion(format_cli_version(&app_name));
    }

    let expand = |p: &str| {
        clean_and_expand_path(
            p,
            is_windows,
            &*env.getenv,
            &*env.current_home,
            &*env.lookup_home,
        )
    };

    // Step 5: Locate config file.
    let config_file_path = if pre_cfg.config_file.explicitly_set() {
        expand(&pre_cfg.config_file.value)
    } else if pre_cfg.app_data_dir.value != default_app_data {
        // Deliberately NOT expanded before Join (spec 21 §5.2 step 5).
        filepath_join(
            &[&pre_cfg.app_data_dir.value, env.brand.config_filename()],
            is_windows,
        )
    } else {
        defaults.config_file.value.clone()
    };

    // Step 6: Parse config file into `cfg`.
    let mut cfg = defaults.clone();
    let mut config_file_error: Option<String> = None;
    match (env.read_file)(&config_file_path) {
        Ok(content) => {
            if let Err(err) = parse_ini(&config_file_path, &content, &GROUPS, &OPTIONS, &mut cfg) {
                let help = render_help_str(false);
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{err}\n{help}"),
                    message: err,
                    log_error: None,
                    exit_code: 1,
                    file_logging: None,
                });
            }
        }
        Err(path_err) => {
            config_file_error = Some(path_err.message);
        }
    }

    // Step 7: Parse CLI again into `cfg` (CLI overrides INI).
    let remaining_args = match parse_cli(&env.args, &OPTIONS, is_windows, &mut cfg) {
        Ok(rem) => rem,
        Err(CliParseError::HelpRequested) => {
            // Unreachable after step 3, handled cleanly anyway.
            let mut bytes = render_help(
                &env.argv0,
                &GROUPS,
                &OPTIONS,
                is_windows,
                env.terminal_cols,
                true,
                &|spec| defaults.default_literal(spec),
            );
            bytes.push(b'\n');
            return LoadOutcome::ShowHelp(bytes);
        }
        Err(CliParseError::Message(msg)) => {
            let help = render_help_str(true);
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n{help}"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging: None,
            });
        }
    };

    // Step 8: Rebase paths on explicit `--appdata`.
    if cfg.app_data_dir.explicitly_set() {
        cfg.app_data_dir.value = expand(&cfg.app_data_dir.value);
        if !cfg.rpc_key.explicitly_set() {
            cfg.rpc_key.value = filepath_join(&[&cfg.app_data_dir.value, "rpc.key"], is_windows);
        }
        if !cfg.rpc_cert.explicitly_set() {
            cfg.rpc_cert.value = filepath_join(&[&cfg.app_data_dir.value, "rpc.cert"], is_windows);
        }
        if !cfg.client_ca_file.explicitly_set() {
            cfg.client_ca_file.value =
                filepath_join(&[&cfg.app_data_dir.value, "clients.pem"], is_windows);
        }
        if !cfg.dcrd_client_cert.explicitly_set() {
            cfg.dcrd_client_cert.value =
                filepath_join(&[&cfg.app_data_dir.value, "dcrd-client.cert"], is_windows);
        }
        if !cfg.dcrd_client_key.explicitly_set() {
            cfg.dcrd_client_key.value =
                filepath_join(&[&cfg.app_data_dir.value, "dcrd-client.key"], is_windows);
        }
        if !cfg.log_dir.explicitly_set() {
            cfg.log_dir.value =
                filepath_join(&[&cfg.app_data_dir.value, DEFAULT_LOG_DIRNAME], is_windows);
        }
    }

    // Step 9: Network selection.
    let mut active_net = ActiveNet::MainNet;
    let mut num_nets = 0u8;
    if cfg.test_net {
        active_net = ActiveNet::TestNet3;
        num_nets += 1;
    }
    if cfg.sim_net {
        active_net = ActiveNet::SimNet;
        num_nets += 1;
    }
    if num_nets > 1 {
        let msg = "loadConfig: The testnet and simnet params can't be used together -- choose one"
            .to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging: None,
        });
    }

    // Step 10: File logging validation & path construction.
    let file_logging = if !cfg.no_file_logging {
        cfg.log_dir.value = expand(&cfg.log_dir.value);
        cfg.log_dir.value = filepath_join(&[&cfg.log_dir.value, active_net.name()], is_windows);
        let size_kib = match parse_log_size_kib(&cfg.log_size) {
            Ok(sz) => sz,
            Err(msg) => {
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging: None,
                });
            }
        };
        let log_file = filepath_join(&[&cfg.log_dir.value, env.brand.log_filename()], is_windows);
        Some(FileLoggingSpec { log_file, size_kib })
    } else {
        None
    };

    // Step 11: `--debuglevel=show`.
    if cfg.debug_level == "show" {
        return LoadOutcome::ShowSubsystems {
            line: format!("Supported subsystems {}", format_supported_subsystems()),
            file_logging,
        };
    }

    // Step 12: Parse and validate `--debuglevel`.
    let mut subsystem_levels = default_subsystem_levels();
    if let Err(err) = parse_and_set_debug_levels(&cfg.debug_level, &mut subsystem_levels) {
        let msg = format!("loadConfig: {err}");
        let help = render_help_str(true);
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n{help}"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 13: Missing config file handling.
    let mut warnings = Vec::new();
    if let Some(cfg_err) = config_file_error {
        if cfg.config_file.explicitly_set() || pre_cfg.config_file.explicitly_set() {
            return LoadOutcome::Error(LoadError {
                stderr: String::new(),
                log_error: Some(cfg_err.clone()),
                message: cfg_err,
                exit_code: 1,
                file_logging,
            });
        }
        warnings.push(cfg_err);
    }

    // Step 14: Sanity check `ticketbuyer.balancetomaintainabsolute`.
    if cfg.tb_opts.balance_to_maintain_absolute < 0 {
        let amt = Amount(cfg.tb_opts.balance_to_maintain_absolute);
        let msg = format!("loadConfig: balancetomaintainabsolute cannot be negative: {amt}");
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 14b (Phase 8 OQ6 (a)): Reject `--gaplimit=0` in `dcr-purse`.
    if env.brand.reject_zero_gap_limit() && cfg.gap_limit == 0 {
        let msg = "loadConfig: gaplimit must be greater than zero".to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 15 & 16: `--createtemp` guards.
    if !cfg.app_data_dir.explicitly_set() && cfg.create_temp {
        let msg =
            "Tried to create a temporary simulation wallet, but failed to specify data directory!"
                .to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: env.brand.createtemp_misuse_exit_code(),
            file_logging,
        });
    }
    if !cfg.sim_net && cfg.create_temp {
        let msg = "Tried to create a temporary simulation wallet for network other than simnet!"
            .to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: env.brand.createtemp_misuse_exit_code(),
            file_logging,
        });
    }

    // Step 17: Network directory and database file path.
    let net_dir = filepath_join(&[&cfg.app_data_dir.value, active_net.name()], is_windows);
    let db_path = filepath_join(&[&net_dir, env.brand.wallet_db_name()], is_windows);

    // Step 18: `--create` + `--createtemp` conflict.
    if cfg.create_temp && cfg.create {
        let msg =
            "The flags --create and --createtemp can not be specified together. Use --help for more information."
                .to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 19: Check database existence.
    let db_file_exists = match (env.file_exists)(&db_path) {
        Ok(exists) => exists,
        Err(msg) => {
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    };

    // Step 20: Creation branch.
    let mut create_temp_action = CreateTempAction::None;
    if cfg.create_temp {
        create_temp_action = if db_file_exists {
            CreateTempAction::LoadExisting
        } else {
            CreateTempAction::CreateNew
        };
    } else if cfg.create || cfg.create_watching_only {
        if db_file_exists {
            let msg = format!("The wallet database file `{db_path}` already exists.");
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
        let loaded = Box::new(LoadedConfig {
            config: cfg,
            remaining_args,
            active_net,
            net_dir,
            db_path,
            subsystem_levels,
            file_logging,
            warnings,
            create_temp_action,
        });
        return if loaded.config.create_watching_only {
            LoadOutcome::CreateWatchingOnly(loaded)
        } else {
            LoadOutcome::CreateWallet(loaded)
        };
    } else if !db_file_exists && !cfg.no_initial_load {
        let msg =
            "The wallet does not exist.  Run with the --create option to initialize and create it."
                .to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 21: Proxy settings are materialized via `cfg.socks_proxy()`.
    // Step 22: Built-in `purse-mixsolver` (ADR-0010 D8); no external csppsolver spawned.

    // Step 23: Parse `--mixedaccount` (`accountname/branch`).
    if !cfg.mixed_account.is_empty() {
        let Some(slash_idx) = cfg.mixed_account.rfind('/') else {
            let msg = "--mixedaccount must have form 'accountname/branch'".to_string();
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        };
        cfg.mixed_account_name = cfg.mixed_account[..slash_idx].to_string();
        match &cfg.mixed_account[slash_idx + 1..] {
            "0" => cfg.mixed_branch = 0,
            "1" => cfg.mixed_branch = 1,
            _ => {
                let msg = "--mixedaccount branch must be 0 or 1".to_string();
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        }
    }

    // Step 24: Default `--ticketsplitaccount` to parsed `mixed_account_name`.
    if cfg.ticket_split_account.is_empty() {
        cfg.ticket_split_account = cfg.mixed_account_name.clone();
    }

    // Step 25: Normalize `--rpcconnect`.
    if cfg.rpc_connect.is_empty() {
        cfg.rpc_connect = join_host_port("localhost", active_net.json_rpc_client_port());
    }
    match normalize_address(&cfg.rpc_connect, active_net.json_rpc_client_port()) {
        Ok(norm) => cfg.rpc_connect = norm,
        Err(err) => {
            return LoadOutcome::Error(LoadError {
                stderr: format!("Invalid rpcconnect network address: {err}\n"),
                message: err,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }
    let rpc_host = match split_host_port(&cfg.rpc_connect) {
        Ok((h, _)) => h.to_string(),
        Err(err) => {
            return LoadOutcome::Error(LoadError {
                stderr: String::new(),
                message: err,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    };

    // Step 26: dcrd TLS & CA fallback (ADR-0005 item 2).
    if cfg.disable_client_tls {
        if !is_localhost_name(&rpc_host) {
            let msg = format!(
                "loadConfig: the --noclienttls option may not be used when connecting RPC to non localhost addresses: {}",
                cfg.rpc_connect
            );
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n{usage_message}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    } else if !cfg.ca_file.explicitly_set() {
        cfg.ca_file.value =
            filepath_join(&[&cfg.app_data_dir.value, DEFAULT_CA_FILENAME], is_windows);
        let cert_exists = match (env.file_exists)(&cfg.ca_file.value) {
            Ok(exists) => exists,
            Err(msg) => {
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        };
        if !cert_exists && is_localhost_name(&rpc_host) {
            let dcrd_exists = match (env.file_exists)(&dcrd_default_ca) {
                Ok(exists) => exists,
                Err(msg) => {
                    return LoadOutcome::Error(LoadError {
                        stderr: format!("{msg}\n"),
                        message: msg,
                        log_error: None,
                        exit_code: 1,
                        file_logging,
                    });
                }
            };
            if dcrd_exists {
                cfg.ca_file.value = dcrd_default_ca;
            } else if env.brand.check_dcroxide_ca() {
                let dcroxide_exists = match (env.file_exists)(&dcroxide_default_ca) {
                    Ok(exists) => exists,
                    Err(msg) => {
                        return LoadOutcome::Error(LoadError {
                            stderr: format!("{msg}\n"),
                            message: msg,
                            log_error: None,
                            exit_code: 1,
                            file_logging,
                        });
                    }
                };
                if dcroxide_exists {
                    cfg.ca_file.value = dcroxide_default_ca;
                }
            }
        }
    }

    // Step 27: Mode conflicts.
    if cfg.spv && cfg.offline {
        let msg = "SPV and Offline mode cannot be specified at the same time".to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }
    if cfg.spv && cfg.enable_voting {
        let msg = "SPV voting is not possible: disable --spv or --enablevoting".to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }
    if !cfg.spv && !cfg.spv_connect.is_empty() {
        let msg = "--spvconnect requires --spv".to_string();
        return LoadOutcome::Error(LoadError {
            stderr: format!("{msg}\n"),
            message: msg,
            log_error: None,
            exit_code: 1,
            file_logging,
        });
    }

    // Step 28: Normalize `--spvconnect` (fails silently on stderr like Go).
    for p in &mut cfg.spv_connect {
        match normalize_address(p, active_net.default_p2p_port()) {
            Ok(norm) => *p = norm,
            Err(err) => {
                return LoadOutcome::Error(LoadError {
                    stderr: String::new(),
                    message: err,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        }
    }

    // Step 29: Default listeners from `localhost` resolution.
    let localhost_addrs = match (env.lookup_localhost)() {
        Ok(addrs) => addrs,
        Err(err) => {
            return LoadOutcome::Error(LoadError {
                stderr: String::new(),
                message: err,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    };
    if cfg.grpc_listeners.is_empty() && !cfg.no_grpc {
        cfg.grpc_listeners = localhost_addrs
            .iter()
            .map(|a| join_host_port(a, active_net.grpc_server_port()))
            .collect();
    } else if cfg.no_grpc {
        cfg.grpc_listeners.clear();
    }
    if cfg.legacy_rpc_listeners.is_empty() && !cfg.no_legacy_rpc {
        cfg.legacy_rpc_listeners = localhost_addrs
            .iter()
            .map(|a| join_host_port(a, active_net.json_rpc_server_port()))
            .collect();
    } else if cfg.no_legacy_rpc {
        cfg.legacy_rpc_listeners.clear();
    }

    // Step 30: Normalize listeners (JSON-RPC first, then gRPC).
    match normalize_addresses(&cfg.legacy_rpc_listeners, active_net.json_rpc_server_port()) {
        Ok(norm) => cfg.legacy_rpc_listeners = norm,
        Err(err) => {
            return LoadOutcome::Error(LoadError {
                stderr: format!("Invalid network address in legacy RPC listeners: {err}\n"),
                message: err,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }
    match normalize_addresses(&cfg.grpc_listeners, active_net.grpc_server_port()) {
        Ok(norm) => cfg.grpc_listeners = norm,
        Err(err) => {
            return LoadOutcome::Error(LoadError {
                stderr: format!("Invalid network address in RPC listeners: {err}\n"),
                message: err,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }

    // Step 31: Shared listeners conflict (except `:0`).
    if !cfg.legacy_rpc_listeners.is_empty() && !cfg.grpc_listeners.is_empty() {
        let seen: HashSet<&str> = cfg
            .legacy_rpc_listeners
            .iter()
            .map(String::as_str)
            .collect();
        for addr in &cfg.grpc_listeners {
            if seen.contains(addr.as_str()) && !addr.ends_with(":0") {
                let msg = format!(
                    "Address `{addr}` may not be used as a listener address for both RPC servers"
                );
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        }
    }

    // Step 32: `--noservertls` localhost restriction.
    if cfg.disable_server_tls {
        for addr in cfg
            .legacy_rpc_listeners
            .iter()
            .chain(cfg.grpc_listeners.iter())
        {
            let host = match split_host_port(addr) {
                Ok((h, _)) => h,
                Err(err) => {
                    let msg =
                        format!("loadConfig: RPC listen interface '{addr}' is invalid: {err}");
                    return LoadOutcome::Error(LoadError {
                        stderr: format!("{msg}\n{usage_message}\n"),
                        message: msg,
                        log_error: None,
                        exit_code: 1,
                        file_logging,
                    });
                }
            };
            if !is_localhost_name(host) {
                let msg = format!(
                    "loadConfig: the --noservertls option may not be used when binding RPC to non localhost addresses: {addr}"
                );
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n{usage_message}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        }
    }

    // Step 33: VSP options validation.
    if !cfg.vsp_opts.pub_key.is_empty() || !cfg.vsp_opts.url.is_empty() {
        if cfg.vsp_opts.pub_key.is_empty() {
            let msg = "vsp pubkey can not be null".to_string();
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
        if cfg.vsp_opts.url.is_empty() {
            let msg = "vsp URL can not be null".to_string();
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
        if cfg.vsp_opts.max_fee == 0 {
            let msg = "vsp max fee must be greater than zero".to_string();
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }

    // Step 34: Expand TLS/CA paths (not csppsolver, cpuprofile, memprofile).
    cfg.ca_file.value = expand(&cfg.ca_file.value);
    cfg.rpc_cert.value = expand(&cfg.rpc_cert.value);
    cfg.rpc_key.value = expand(&cfg.rpc_key.value);
    cfg.dcrd_client_cert.value = expand(&cfg.dcrd_client_cert.value);
    cfg.dcrd_client_key.value = expand(&cfg.dcrd_client_key.value);
    cfg.client_ca_file.value = expand(&cfg.client_ca_file.value);

    // Step 35: dcrd credentials fallback.
    if cfg.dcrd_username.is_empty() {
        cfg.dcrd_username = cfg.username.clone();
    }
    if cfg.dcrd_password.is_empty() {
        cfg.dcrd_password = cfg.password.clone();
    }

    // Step 36: `--dcrdauthtype`.
    match cfg.dcrd_auth_type.as_str() {
        AUTH_TYPE_BASIC => {}
        AUTH_TYPE_CLIENT_CERT => {
            if cfg.disable_client_tls {
                let msg =
                    "dcrdauthtype=clientcert is incompatible with disableclienttls".to_string();
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
            if !(env.file_exists)(&cfg.dcrd_client_cert.value).unwrap_or(false) {
                let msg = format!(
                    "dcrdclientcert {} is required by dcrdauthtype=clientcert but does not exist",
                    go_quote(&cfg.dcrd_client_cert.value)
                );
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
            if !(env.file_exists)(&cfg.dcrd_client_key.value).unwrap_or(false) {
                let msg = format!(
                    "dcrdclientkey {} is required by dcrdauthtype=clientcert but does not exist",
                    go_quote(&cfg.dcrd_client_key.value)
                );
                return LoadOutcome::Error(LoadError {
                    stderr: format!("{msg}\n"),
                    message: msg,
                    log_error: None,
                    exit_code: 1,
                    file_logging,
                });
            }
        }
        other => {
            let msg = format!("unknown dcrd authtype {}", go_quote(other));
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n{usage_message}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }

    // Step 37: `--jsonrpcauthtype`.
    match cfg.json_rpc_auth_type.as_str() {
        AUTH_TYPE_BASIC | AUTH_TYPE_CLIENT_CERT => {}
        other => {
            let msg = format!("unknown JSON-RPC authtype {}", go_quote(other));
            return LoadOutcome::Error(LoadError {
                stderr: format!("{msg}\n{usage_message}\n"),
                message: msg,
                log_error: None,
                exit_code: 1,
                file_logging,
            });
        }
    }

    // Step 38: Warn if old `<appdata>/testnet` directory exists.
    let old_testnet = filepath_join(&[&cfg.app_data_dir.value, "testnet"], is_windows);
    if (env.file_exists)(&old_testnet).unwrap_or(false) {
        warnings.push(format!(
            "Wallet data from previous testnet found ({old_testnet}) and can probably be removed."
        ));
    }

    // Step 39: Done.
    LoadOutcome::Ready(Box::new(LoadedConfig {
        config: cfg,
        remaining_args,
        active_net,
        net_dir,
        db_path,
        subsystem_levels,
        file_logging,
        warnings,
        create_temp_action,
    }))
}

fn is_localhost_name(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn test_env(args: &[&str], files: HashMap<String, String>) -> ConfigEnv {
        let files = Arc::new(files);
        let f_exists = Arc::clone(&files);
        let f_read = Arc::clone(&files);
        ConfigEnv {
            argv0: "/usr/bin/dcr-purse".to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            goos: "linux".to_string(),
            brand: Brand::DcrPurse,
            terminal_cols: 80,
            getenv: Box::new(|k| match k {
                "HOME" => Some("/home/alice".to_string()),
                _ => None,
            }),
            current_home: Box::new(|| Some("/home/alice".to_string())),
            lookup_home: Box::new(|_| None),
            file_exists: Box::new(move |p| Ok(f_exists.contains_key(p))),
            read_file: Box::new(move |p| {
                f_read.get(p).cloned().ok_or_else(|| FileReadError {
                    message: format!("open {p}: no such file or directory"),
                })
            }),
            lookup_localhost: Box::new(|| Ok(vec!["127.0.0.1".to_string(), "::1".to_string()])),
        }
    }

    #[test]
    fn dcr_purse_defaults_and_dcroxide_ca_fallback() {
        let mut files = HashMap::new();
        files.insert(
            "/home/alice/.dcr-purse/simnet/wallet.redb".to_string(),
            String::new(),
        );
        files.insert(
            "/home/alice/.dcroxide/rpc.cert".to_string(),
            "CERT".to_string(),
        );
        let env = test_env(&["--simnet"], files);
        let LoadOutcome::Ready(loaded) = load_config(&env) else {
            panic!("expected Ready");
        };
        assert_eq!(loaded.active_net, ActiveNet::SimNet);
        assert_eq!(loaded.db_path, "/home/alice/.dcr-purse/simnet/wallet.redb");
        assert_eq!(
            loaded.config.ca_file.value,
            "/home/alice/.dcroxide/rpc.cert"
        );
        assert_eq!(
            loaded.file_logging.as_ref().unwrap().log_file,
            "/home/alice/.dcr-purse/logs/simnet/dcr-purse.log"
        );
        assert_eq!(loaded.file_logging.as_ref().unwrap().size_kib, 10_240);
    }

    #[test]
    fn oq5_and_oq6_divergences_enforced_for_dcr_purse() {
        // OQ6 (a): --gaplimit=0 rejected in dcr-purse
        let env = test_env(&["--noinitialload", "--gaplimit=0"], HashMap::new());
        let LoadOutcome::Error(err) = load_config(&env) else {
            panic!("expected error");
        };
        assert_eq!(
            err.message,
            "loadConfig: gaplimit must be greater than zero"
        );
        assert_eq!(err.exit_code, 1);

        // OQ5 (a): --createtemp without --appdata exits 1 in dcr-purse
        let env = test_env(&["--simnet", "--createtemp"], HashMap::new());
        let LoadOutcome::Error(err) = load_config(&env) else {
            panic!("expected error");
        };
        assert_eq!(err.exit_code, 1);
        assert!(err.stderr.contains("failed to specify data directory!"));
    }

    #[test]
    fn parse_log_size_matches_go_trailing_space() {
        assert_eq!(parse_log_size_kib("10M").unwrap(), 10_240);
        assert_eq!(parse_log_size_kib("2GiB").unwrap(), 2 << 20);
        assert_eq!(parse_log_size_kib("0k").unwrap(), 0);
        assert_eq!(
            parse_log_size_kib("10MB").unwrap_err(),
            "loadConfig: Invalid logsize: 10MB "
        );
        assert_eq!(
            parse_log_size_kib("100").unwrap_err(),
            "loadConfig: Invalid logsize: 100 "
        );
    }

    #[cfg(unix)]
    #[test]
    fn system_env_expands_tilde_user_paths() {
        // Parse /etc/passwd independently to find a real user with a non-empty home dir
        // (preferring "root", which exists on every Unix system).
        let passwd = fs::read_to_string("/etc/passwd").expect("read /etc/passwd");
        let (user, expected_home) = passwd
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    return None;
                }
                let mut parts = trimmed.split(':');
                let name = parts.next()?;
                let _pw = parts.next()?;
                let _uid = parts.next()?;
                let _gid = parts.next()?;
                let _gecos = parts.next()?;
                let home = parts.next()?;
                if name == "root" && !home.is_empty() {
                    Some((name.to_string(), home.to_string()))
                } else {
                    None
                }
            })
            .next()
            .expect("root entry in /etc/passwd");

        let env = ConfigEnv::system(
            "dcr-purse".to_string(),
            vec![
                "--noinitialload".to_string(),
                format!("--cafile=~{user}/rpc.cert"),
                "--clientcafile=~nonexistent_purse_user_xyz/clients.pem".to_string(),
            ],
        );
        let LoadOutcome::Ready(loaded) = load_config(&env) else {
            panic!("expected Ready");
        };
        let expected_ca = format!("{}/rpc.cert", expected_home.trim_end_matches('/'));
        assert_eq!(
            loaded.config.ca_file.value, expected_ca,
            "~{user}/rpc.cert must resolve to {user}'s home directory, not CWD"
        );
        assert_eq!(
            loaded.config.client_ca_file.value, "clients.pem",
            "unknown ~user/path must still fall back to CWD"
        );
    }

    #[test]
    fn lookup_passwd_home_parses_entries_and_rejects_malformed() {
        let sample = "\
# comment line
+::::::
malformed_short:x:100
alice:x:1000:1000:Alice:/home/alice:/bin/bash
emptyhome:x:1001:1001:::/sbin/nologin
sixfield:x:1002:1002:Six:/var/six
";
        assert_eq!(
            lookup_passwd_home(sample, "alice").as_deref(),
            Some("/home/alice")
        );
        assert_eq!(lookup_passwd_home(sample, "emptyhome"), None);
        assert_eq!(
            lookup_passwd_home(sample, "sixfield").as_deref(),
            Some("/var/six")
        );
        assert_eq!(lookup_passwd_home(sample, "malformed_short"), None);
        assert_eq!(lookup_passwd_home(sample, "bob"), None);
        assert_eq!(lookup_passwd_home(sample, ""), None);
        assert_eq!(lookup_passwd_home(sample, "+"), None);
        assert_eq!(lookup_passwd_home(sample, "alice:x"), None);
        assert_eq!(lookup_passwd_home(sample, "alice\0"), None);
    }
}
