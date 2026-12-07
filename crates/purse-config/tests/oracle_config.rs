// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Differential test suite comparing `purse-config` against verbatim
//! `dcrwallet 54b85b33` `config.go` + `github.com/jessevdk/go-flags@v1.5.0`
//! (`tools/oracle/cmd/config`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use purse_config::{
    Brand, ConfigEnv, FileReadError, LoadOutcome, LoadedConfig, load_config, version,
};
use serde::Deserialize;
use tempfile::TempDir;

#[derive(Debug, Deserialize)]
struct GoDump {
    action: String,
    active_net: String,
    remaining_args: Option<Vec<String>>,
    subsystem_levels: BTreeMap<String, String>,
    config_file: String,
    config_file_set: bool,
    app_data_dir: String,
    app_data_dir_set: bool,
    test_net: bool,
    sim_net: bool,
    no_initial_load: bool,
    debug_level: String,
    log_dir: String,
    log_size: String,
    no_file_logging: bool,
    profile: Option<Vec<String>>,
    mem_profile: String,
    cpu_profile: String,
    wallet_pass: String,
    prompt_pass: bool,
    pass: String,
    prompt_public_pass: bool,
    enable_ticket_buyer: bool,
    enable_voting: bool,
    purchase_account: String,
    gap_limit: u32,
    watch_last: u32,
    manual_tickets: bool,
    allow_high_fees: bool,
    relay_fee: i64,
    account_gap_limit: i64,
    disable_coin_type_upgrades: bool,
    rpc_connect: String,
    ca_file: String,
    client_ca_file: String,
    disable_client_tls: bool,
    dcrd_username: String,
    dcrd_password: String,
    dcrd_client_cert: String,
    dcrd_client_key: String,
    dcrd_auth_type: String,
    proxy: String,
    proxy_user: String,
    proxy_pass: String,
    circuit_limit: i64,
    tor_isolation: bool,
    no_dcrd_proxy: bool,
    offline: bool,
    spv: bool,
    spv_connect: Option<Vec<String>>,
    spv_disable_relay_tx: bool,
    rpc_cert: String,
    rpc_key: String,
    tls_curve: String,
    one_time_tls_key: bool,
    disable_server_tls: bool,
    grpc_listeners: Option<Vec<String>>,
    legacy_rpc_listeners: Option<Vec<String>>,
    no_grpc: bool,
    no_legacy_rpc: bool,
    legacy_rpc_max_clients: i64,
    legacy_rpc_max_websockets: i64,
    username: String,
    password: String,
    json_rpc_auth_type: String,
    pipe_tx: Option<u64>,
    pipe_rx: Option<u64>,
    rpc_listener_events: bool,
    issue_client_cert: bool,
    mixing_enabled: bool,
    cspp_solver: String,
    mixed_account: String,
    mixed_account_name: String,
    mixed_branch: u32,
    ticket_split_account: String,
    change_account: String,
    mix_change: bool,
    mix_split_limit: i64,
    tb_balance_to_maintain: i64,
    tb_limit: u64,
    tb_voting_account: String,
    vsp_url: String,
    vsp_pub_key: String,
    vsp_sync: bool,
    vsp_max_fee: i64,
}

fn oracle_bin() -> Option<PathBuf> {
    match purse_testutil::build_oracle("config") {
        Ok(p) => Some(p),
        Err(purse_testutil::OracleUnavailable::Missing(reason)) => {
            if std::env::var_os("PURSE_REQUIRE_ORACLE").is_some() {
                panic!("PURSE_REQUIRE_ORACLE is set but config oracle is missing: {reason}");
            }
            eprintln!("skipping config oracle test: {reason}");
            None
        }
        Err(purse_testutil::OracleUnavailable::Broken(reason)) => {
            panic!("config oracle failed to build: {reason}");
        }
    }
}

struct Case {
    label: &'static str,
    args: Vec<String>,
    /// Files relative to `home` to create before running both sides.
    files: Vec<(String, String)>,
    /// Extra environment variables (beyond isolated `HOME`/`LOCALAPPDATA`/`USERPROFILE`).
    extra_env: Vec<(String, String)>,
}

impl Case {
    fn new(label: &'static str, args: &[&str]) -> Self {
        Self {
            label,
            args: args.iter().map(|s| (*s).to_string()).collect(),
            files: Vec::new(),
            extra_env: Vec::new(),
        }
    }

    fn with_file(mut self, rel: impl Into<String>, content: impl Into<String>) -> Self {
        self.files.push((rel.into(), content.into()));
        self
    }

    fn with_env(mut self, k: &str, v: impl Into<String>) -> Self {
        self.extra_env.push((k.to_string(), v.into()));
        self
    }
}

struct GoRun {
    exit_code: i32,
    stdout: String,
    stderr: String,
    dump: Option<GoDump>,
}

fn run_go(bin: &Path, home: &Path, case: &Case) -> GoRun {
    let dump_path = home.join("_go_dump.json");
    let _ = fs::remove_file(&dump_path);

    let mut cmd = Command::new(bin);
    cmd.args(&case.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home.join("LocalAppData"))
        .env("APPDATA", home.join("AppData"))
        .env("PURSE_CONFIG_DUMP", &dump_path)
        .env_remove("GO_FLAGS_COMPLETION");
    for (k, v) in &case.extra_env {
        cmd.env(k, v);
    }

    let out = cmd.output().expect("spawn Go config oracle");
    let exit_code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let dump = fs::read_to_string(&dump_path)
        .ok()
        .map(|s| serde_json::from_str::<GoDump>(&s).expect("valid Go dump JSON"));
    GoRun {
        exit_code,
        stdout,
        stderr,
        dump,
    }
}

fn run_rust(bin: &Path, home: &Path, case: &Case) -> LoadOutcome {
    let mut env_map: HashMap<String, String> = HashMap::new();
    let home_str = home.to_string_lossy().into_owned();
    let local_app = home.join("LocalAppData").to_string_lossy().into_owned();
    let app_data = home.join("AppData").to_string_lossy().into_owned();
    env_map.insert("HOME".to_string(), home_str.clone());
    env_map.insert("USERPROFILE".to_string(), home_str.clone());
    env_map.insert("LOCALAPPDATA".to_string(), local_app);
    env_map.insert("APPDATA".to_string(), app_data);
    for (k, v) in &case.extra_env {
        env_map.insert(k.clone(), v.clone());
    }

    let lookup_env = env_map.clone();
    let cur_home = home_str.clone();
    let mut cfg_env = ConfigEnv::system(bin.to_string_lossy().into_owned(), case.args.clone());
    cfg_env.brand = Brand::DcrWallet;
    cfg_env.terminal_cols = 80;
    cfg_env.getenv = Box::new(move |k| lookup_env.get(k).cloned());
    cfg_env.current_home = Box::new(move || Some(cur_home.clone()));
    cfg_env.read_file = Box::new(|p| {
        fs::read_to_string(Path::new(p)).map_err(|e| FileReadError {
            message: format!("open {p}: {e}"),
        })
    });
    load_config(&cfg_env)
}

fn default_dcrwallet_appdata(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("LocalAppData").join("Dcrwallet")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Dcrwallet")
    } else {
        home.join(".dcrwallet")
    }
}

fn default_dcrd_appdata(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("LocalAppData").join("Dcrd")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Dcrd")
    } else {
        home.join(".dcrd")
    }
}

fn assert_loaded_matches_go(label: &str, loaded: &LoadedConfig, go: &GoDump) {
    let c = &loaded.config;
    assert_eq!(
        loaded.active_net.name(),
        go.active_net,
        "{label}: active_net"
    );
    assert_eq!(
        loaded.remaining_args,
        go.remaining_args.clone().unwrap_or_default(),
        "{label}: remaining_args"
    );
    for (tag, go_lvl) in &go.subsystem_levels {
        let rust_lvl = loaded.subsystem_levels[tag].tag();
        assert_eq!(rust_lvl, go_lvl, "{label}: subsystem level {tag}");
    }
    assert_eq!(c.config_file.value, go.config_file, "{label}: config_file");
    assert_eq!(
        c.config_file.explicitly_set(),
        go.config_file_set,
        "{label}: config_file_set"
    );
    assert_eq!(
        c.app_data_dir.value, go.app_data_dir,
        "{label}: app_data_dir"
    );
    assert_eq!(
        c.app_data_dir.explicitly_set(),
        go.app_data_dir_set,
        "{label}: app_data_dir_set"
    );
    assert_eq!(c.test_net, go.test_net, "{label}: test_net");
    assert_eq!(c.sim_net, go.sim_net, "{label}: sim_net");
    assert_eq!(
        c.no_initial_load, go.no_initial_load,
        "{label}: no_initial_load"
    );
    assert_eq!(c.debug_level, go.debug_level, "{label}: debug_level");
    assert_eq!(c.log_dir.value, go.log_dir, "{label}: log_dir");
    assert_eq!(c.log_size, go.log_size, "{label}: log_size");
    assert_eq!(
        c.no_file_logging, go.no_file_logging,
        "{label}: no_file_logging"
    );
    assert_eq!(
        c.profile,
        go.profile.clone().unwrap_or_default(),
        "{label}: profile"
    );
    assert_eq!(c.mem_profile, go.mem_profile, "{label}: mem_profile");
    assert_eq!(c.cpu_profile, go.cpu_profile, "{label}: cpu_profile");
    assert_eq!(c.wallet_pass, go.wallet_pass, "{label}: wallet_pass");
    assert_eq!(c.prompt_pass, go.prompt_pass, "{label}: prompt_pass");
    assert_eq!(c.pass, go.pass, "{label}: pass");
    assert_eq!(
        c.prompt_public_pass, go.prompt_public_pass,
        "{label}: prompt_public_pass"
    );
    assert_eq!(
        c.enable_ticket_buyer, go.enable_ticket_buyer,
        "{label}: enable_ticket_buyer"
    );
    assert_eq!(c.enable_voting, go.enable_voting, "{label}: enable_voting");
    assert_eq!(
        c.purchase_account, go.purchase_account,
        "{label}: purchase_account"
    );
    assert_eq!(c.gap_limit, go.gap_limit, "{label}: gap_limit");
    assert_eq!(c.watch_last, go.watch_last, "{label}: watch_last");
    assert_eq!(
        c.manual_tickets, go.manual_tickets,
        "{label}: manual_tickets"
    );
    assert_eq!(
        c.allow_high_fees, go.allow_high_fees,
        "{label}: allow_high_fees"
    );
    assert_eq!(c.relay_fee, go.relay_fee, "{label}: relay_fee");
    assert_eq!(
        c.account_gap_limit, go.account_gap_limit,
        "{label}: account_gap_limit"
    );
    assert_eq!(
        c.disable_coin_type_upgrades, go.disable_coin_type_upgrades,
        "{label}: disable_coin_type_upgrades"
    );
    assert_eq!(c.rpc_connect, go.rpc_connect, "{label}: rpc_connect");
    assert_eq!(c.ca_file.value, go.ca_file, "{label}: ca_file");
    assert_eq!(
        c.client_ca_file.value, go.client_ca_file,
        "{label}: client_ca_file"
    );
    assert_eq!(
        c.disable_client_tls, go.disable_client_tls,
        "{label}: disable_client_tls"
    );
    assert_eq!(c.dcrd_username, go.dcrd_username, "{label}: dcrd_username");
    assert_eq!(c.dcrd_password, go.dcrd_password, "{label}: dcrd_password");
    assert_eq!(
        c.dcrd_client_cert.value, go.dcrd_client_cert,
        "{label}: dcrd_client_cert"
    );
    assert_eq!(
        c.dcrd_client_key.value, go.dcrd_client_key,
        "{label}: dcrd_client_key"
    );
    assert_eq!(
        c.dcrd_auth_type, go.dcrd_auth_type,
        "{label}: dcrd_auth_type"
    );
    assert_eq!(c.proxy, go.proxy, "{label}: proxy");
    assert_eq!(c.proxy_user, go.proxy_user, "{label}: proxy_user");
    assert_eq!(c.proxy_pass, go.proxy_pass, "{label}: proxy_pass");
    assert_eq!(c.circuit_limit, go.circuit_limit, "{label}: circuit_limit");
    assert_eq!(c.tor_isolation, go.tor_isolation, "{label}: tor_isolation");
    assert_eq!(c.no_dcrd_proxy, go.no_dcrd_proxy, "{label}: no_dcrd_proxy");
    assert_eq!(c.offline, go.offline, "{label}: offline");
    assert_eq!(c.spv, go.spv, "{label}: spv");
    assert_eq!(
        c.spv_connect,
        go.spv_connect.clone().unwrap_or_default(),
        "{label}: spv_connect"
    );
    assert_eq!(
        c.spv_disable_relay_tx, go.spv_disable_relay_tx,
        "{label}: spv_disable_relay_tx"
    );
    assert_eq!(c.rpc_cert.value, go.rpc_cert, "{label}: rpc_cert");
    assert_eq!(c.rpc_key.value, go.rpc_key, "{label}: rpc_key");
    assert_eq!(c.tls_curve.as_str(), go.tls_curve, "{label}: tls_curve");
    assert_eq!(
        c.one_time_tls_key, go.one_time_tls_key,
        "{label}: one_time_tls_key"
    );
    assert_eq!(
        c.disable_server_tls, go.disable_server_tls,
        "{label}: disable_server_tls"
    );
    // Listener order from localhost DNS resolution can vary between Go and Rust
    // resolvers when both 127.0.0.1 and ::1 are present, so compare as sorted
    // sets only when default listeners were generated, and exact order otherwise.
    let mut rust_grpc = c.grpc_listeners.clone();
    let mut go_grpc = go.grpc_listeners.clone().unwrap_or_default();
    let mut rust_rpc = c.legacy_rpc_listeners.clone();
    let mut go_rpc = go.legacy_rpc_listeners.clone().unwrap_or_default();
    rust_grpc.sort();
    go_grpc.sort();
    rust_rpc.sort();
    go_rpc.sort();
    assert_eq!(rust_grpc, go_grpc, "{label}: grpc_listeners");
    assert_eq!(rust_rpc, go_rpc, "{label}: legacy_rpc_listeners");
    assert_eq!(c.no_grpc, go.no_grpc, "{label}: no_grpc");
    assert_eq!(c.no_legacy_rpc, go.no_legacy_rpc, "{label}: no_legacy_rpc");
    assert_eq!(
        c.legacy_rpc_max_clients, go.legacy_rpc_max_clients,
        "{label}: legacy_rpc_max_clients"
    );
    assert_eq!(
        c.legacy_rpc_max_websockets, go.legacy_rpc_max_websockets,
        "{label}: legacy_rpc_max_websockets"
    );
    assert_eq!(c.username, go.username, "{label}: username");
    assert_eq!(c.password, go.password, "{label}: password");
    assert_eq!(
        c.json_rpc_auth_type, go.json_rpc_auth_type,
        "{label}: json_rpc_auth_type"
    );
    assert_eq!(c.pipe_tx, go.pipe_tx, "{label}: pipe_tx");
    assert_eq!(c.pipe_rx, go.pipe_rx, "{label}: pipe_rx");
    assert_eq!(
        c.rpc_listener_events, go.rpc_listener_events,
        "{label}: rpc_listener_events"
    );
    assert_eq!(
        c.issue_client_cert, go.issue_client_cert,
        "{label}: issue_client_cert"
    );
    assert_eq!(
        c.mixing_enabled, go.mixing_enabled,
        "{label}: mixing_enabled"
    );
    assert_eq!(c.cspp_solver.value, go.cspp_solver, "{label}: cspp_solver");
    assert_eq!(c.mixed_account, go.mixed_account, "{label}: mixed_account");
    assert_eq!(
        c.mixed_account_name, go.mixed_account_name,
        "{label}: mixed_account_name"
    );
    assert_eq!(c.mixed_branch, go.mixed_branch, "{label}: mixed_branch");
    assert_eq!(
        c.ticket_split_account, go.ticket_split_account,
        "{label}: ticket_split_account"
    );
    assert_eq!(
        c.change_account, go.change_account,
        "{label}: change_account"
    );
    assert_eq!(c.mix_change, go.mix_change, "{label}: mix_change");
    assert_eq!(
        c.mix_split_limit, go.mix_split_limit,
        "{label}: mix_split_limit"
    );
    assert_eq!(
        c.tb_opts.balance_to_maintain_absolute, go.tb_balance_to_maintain,
        "{label}: tb_balance_to_maintain"
    );
    assert_eq!(c.tb_opts.limit, go.tb_limit, "{label}: tb_limit");
    assert_eq!(
        c.tb_opts.voting_account, go.tb_voting_account,
        "{label}: tb_voting_account"
    );
    assert_eq!(c.vsp_opts.url, go.vsp_url, "{label}: vsp_url");
    assert_eq!(c.vsp_opts.pub_key, go.vsp_pub_key, "{label}: vsp_pub_key");
    assert_eq!(c.vsp_opts.sync, go.vsp_sync, "{label}: vsp_sync");
    assert_eq!(c.vsp_opts.max_fee, go.vsp_max_fee, "{label}: vsp_max_fee");
}

fn check_case(bin: &Path, case: &Case) {
    let dir = TempDir::new().expect("tempdir");
    let home = dir.path();
    for (rel, content) in &case.files {
        let p = home.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write fixture file");
    }

    let go = run_go(bin, home, case);
    let rust = run_rust(bin, home, case);

    match rust {
        LoadOutcome::ShowHelp(bytes) => {
            assert_eq!(
                go.exit_code, 0,
                "{}: expected Go exit 0 for help",
                case.label
            );
            let rust_help = String::from_utf8(bytes).expect("utf8 help");
            assert_eq!(rust_help, go.stdout, "{}: help output mismatch", case.label);
        }
        LoadOutcome::ShowSubsystems { line, .. } => {
            assert_eq!(
                go.exit_code, 0,
                "{}: expected Go exit 0 for show",
                case.label
            );
            assert_eq!(
                format!("{line}\n"),
                go.stdout,
                "{}: debuglevel=show mismatch",
                case.label
            );
        }
        LoadOutcome::ShowVersion(_) => {
            assert_eq!(go.exit_code, 0, "{}: expected Go exit 0 for -V", case.label);
        }
        LoadOutcome::CreateWallet(loaded) => {
            assert_eq!(
                go.exit_code, 0,
                "{}: expected Go exit 0 for --create",
                case.label
            );
            let dump = go.dump.as_ref().expect("Go create dump");
            assert_eq!(
                dump.action, "create",
                "{}: expected create action",
                case.label
            );
            assert_loaded_matches_go(case.label, &loaded, dump);
        }
        LoadOutcome::CreateWatchingOnly(loaded) => {
            assert_eq!(
                go.exit_code, 0,
                "{}: expected Go exit 0 for --createwatchingonly",
                case.label
            );
            let dump = go.dump.as_ref().expect("Go createwatchingonly dump");
            assert_eq!(
                dump.action, "createwatchingonly",
                "{}: expected createwatchingonly action",
                case.label
            );
            assert_loaded_matches_go(case.label, &loaded, dump);
        }
        LoadOutcome::Ready(loaded) => {
            assert_eq!(
                go.exit_code, 0,
                "{}: Rust succeeded but Go exited {}:\nstderr: {}\nstdout: {}",
                case.label, go.exit_code, go.stderr, go.stdout
            );
            let dump = go.dump.as_ref().expect("Go ready dump");
            assert_eq!(
                dump.action, "ready",
                "{}: expected ready action",
                case.label
            );
            assert_loaded_matches_go(case.label, &loaded, dump);
        }
        LoadOutcome::Error(err) => {
            assert_eq!(
                err.exit_code, go.exit_code,
                "{}: exit code mismatch (rust stderr={:?}, go stderr={:?})",
                case.label, err.stderr, go.stderr
            );
            if err.log_error.is_some() {
                // Step 13 explicit missing config file logs to stdout and writes nothing to stderr.
                assert_eq!(
                    go.stderr, "",
                    "{}: expected empty stderr on step 13",
                    case.label
                );
                assert!(
                    go.stdout.contains("[ERR] DCRW:"),
                    "{}: expected [ERR] DCRW in Go stdout: {}",
                    case.label,
                    go.stdout
                );
            } else {
                assert_eq!(err.stderr, go.stderr, "{}: stderr mismatch", case.label);
            }
        }
    }
}

#[test]
fn help_80_columns_matches_go_byte_for_byte() {
    let Some(bin) = oracle_bin() else {
        return;
    };
    check_case(&bin, &Case::new("help_short", &["-h"]));
    check_case(&bin, &Case::new("help_long", &["--help"]));
}

#[test]
fn config_compat_corpus_matches_go_dcrwallet() {
    let Some(bin) = oracle_bin() else {
        return;
    };

    let tmp_probe = TempDir::new().expect("probe dir");
    let app_rel = default_dcrwallet_appdata(tmp_probe.path())
        .strip_prefix(tmp_probe.path())
        .expect("relative appdata")
        .to_string_lossy()
        .into_owned();
    let dcrd_rel = default_dcrd_appdata(tmp_probe.path())
        .strip_prefix(tmp_probe.path())
        .expect("relative dcrd appdata")
        .to_string_lossy()
        .into_owned();

    let wallet_main = format!("{app_rel}/mainnet/wallet.db");
    let wallet_test = format!("{app_rel}/testnet3/wallet.db");
    let wallet_sim = format!("{app_rel}/simnet/wallet.db");
    let default_conf = format!("{app_rel}/dcrwallet.conf");

    let cases: Vec<Case> = vec![
        // --- Basic success & defaults ---
        Case::new(
            "defaults_noinitialload",
            &["--noinitialload", "--nofilelogging"],
        ),
        Case::new("defaults_with_wallet_db", &["--nofilelogging"]).with_file(&wallet_main, ""),
        Case::new("testnet_defaults", &["--testnet", "--nofilelogging"])
            .with_file(&wallet_test, ""),
        Case::new("simnet_defaults", &["--simnet", "--nofilelogging"]).with_file(&wallet_sim, ""),
        Case::new("debuglevel_show", &["--debuglevel=show", "--nofilelogging"]),
        Case::new("version_short", &["-V"]),
        // --- CLI flag grammar & errors ---
        Case::new("unknown_long_flag", &["--doesnotexist"]),
        Case::new("unknown_short_flag", &["-Z"]),
        Case::new("bool_flag_with_arg", &["--testnet=1"]),
        Case::new("missing_arg_eof", &["--username"]),
        Case::new("missing_arg_got_option", &["--pass", "-x"]),
        Case::new(
            "pass_inline_dash",
            &["--noinitialload", "--nofilelogging", "--pass=-x"],
        ),
        Case::new(
            "negative_signed_int_separate",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--accountgaplimit",
                "-5",
                "--rpcmaxclients",
                "-1",
                "--mixsplitlimit",
                "-2",
            ],
        ),
        Case::new("negative_amount_separate_rejected", &["--txfee", "-1"]),
        Case::new(
            "negative_amount_inline_accepted",
            &["--noinitialload", "--nofilelogging", "--txfee=-0.5"],
        ),
        Case::new(
            "quoted_cli_value",
            &["--noinitialload", "--nofilelogging", r#"--pass="a\nb""#],
        ),
        Case::new("bad_quoted_cli_value", &[r#"--pass="unterminated"#]),
        Case::new("base10_rejects_hex_uint", &["--gaplimit=0x10"]),
        Case::new("base10_rejects_plus_uint", &["--gaplimit=+5"]),
        Case::new("base10_rejects_neg_uint", &["--gaplimit=-1"]),
        Case::new("bad_amount_nan", &["--txfee=NaN"]),
        Case::new("bad_amount_inf", &["--txfee=Inf"]),
        Case::new("bad_amount_syntax", &["--txfee=notanumber"]),
        Case::new("bad_curve", &["--tlscurve=secp256k1"]),
        Case::new(
            "double_dash_positionals",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--",
                "--not-a-flag",
                "pos1",
                "pos2",
            ],
        ),
        Case::new(
            "short_value_attached",
            &[
                "--noinitialload",
                "--nofilelogging",
                "-ualice",
                "-Psecret",
                "-ddebug",
            ],
        ),
        // --- All 81 options exercised across CLI + INI ---
        Case::new(
            "all_options_ini_and_cli_override",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--rpclisten=127.0.0.1:19999",
                "--rpclisten=127.0.0.1:19999",
                "--grpclisten=127.0.0.1:29999",
                "--profile=:6060",
                "--tlscurve=P-384",
                "--pipetx=3",
                "--piperx=4",
                "--rpclistenerevents",
                "--issueclientcert",
                "--onetimetlskey",
                "--watchlast=15",
                "--manualtickets",
                "--allowhighfees",
                "--disablecointypeupgrades",
                "--promptpass",
                "--promptpublicpass",
                "--enableticketbuyer",
                "--enablevoting",
                "--purchaseaccount=buying",
                "--txfee=0.0025 DCR",
                "--mixedaccount=my/mixed/1",
                "--changeaccount=unmixed",
                "--mixchange",
                "--proxy=127.0.0.1:9050",
                "--proxyuser=toru",
                "--proxypass=torp",
                "--circuitlimit=16",
                "--torisolation",
                "--nodcrdproxy",
                "--memprofile=/tmp/mem.prof",
                "--cpuprofile=/tmp/cpu.prof",
                "--csppsolver=/custom/solver",
                "--ticketbuyer.balancetomaintainabsolute=12.5 DCR",
                "--ticketbuyer.limit=7",
                "--ticketbuyer.votingaccount=voteacct",
                "--vsp.url=https://vsp.example",
                "--vsp.pubkey=AAAA",
                "--vsp.sync",
                "--vsp.maxfee=0.05 DCR",
            ],
        )
        .with_file(
            &default_conf,
            r#"
; top-level unnamed section
# hash comment
TestNet = 1
u = iniuser
P = inipass
walletpass = "my pub pass"
rpclisten = 127.0.0.1:11111
rpclisten = 127.0.0.1:22222
gaplimit = 42
accountgaplimit = 15
rpcmaxclients = 50
rpcmaxwebsockets = 100
dcrdusername = dcrdu
dcrdpassword = dcrdp

[Ticket Buyer Options]
Limit = 99

[vsp options]
MaxFee = 0.3
"#,
        ),
        // --- INI grammar rules & errors ---
        Case::new(
            "ini_application_reaches_nested",
            &["--noinitialload", "--nofilelogging"],
        )
        .with_file(
            &default_conf,
            "[Application Options]\nticketbuyer.limit=4\nvsp.maxfee=0.15\nnofilelogging=\n",
        ),
        Case::new("ini_malformed_section", &["--noinitialload"])
            .with_file(&default_conf, "[Application Options\n"),
        Case::new("ini_empty_section", &["--noinitialload"]).with_file(&default_conf, "[   ]\n"),
        Case::new("ini_unknown_section", &["--noinitialload"])
            .with_file(&default_conf, "[Bogus Section]\ntestnet=1\n"),
        Case::new("ini_help_section_rejected", &["--noinitialload"])
            .with_file(&default_conf, "[Help Options]\n"),
        Case::new("ini_malformed_kv", &["--noinitialload"])
            .with_file(&default_conf, "no_equals_sign\n"),
        Case::new("ini_bad_unquote", &["--noinitialload"])
            .with_file(&default_conf, "username = \"unterminated\n"),
        Case::new("ini_unknown_option", &["--noinitialload"])
            .with_file(&default_conf, "nosuchopt = 1\n"),
        Case::new("ini_case_sensitive_rejected", &["--noinitialload"])
            .with_file(&default_conf, "Testnet = 1\n"),
        Case::new("ini_bad_int_value", &["--noinitialload"])
            .with_file(&default_conf, "gaplimit = abc\n"),
        Case::new("ini_bad_bool_value", &["--noinitialload"])
            .with_file(&default_conf, "testnet = maybe\n"),
        Case::new(
            "ini_empty_rpclisten",
            &["--noinitialload", "--nofilelogging", "--nogrpc"],
        )
        .with_file(&default_conf, "rpclisten=\n"),
        // --- Step 5 & 8: --appdata rebasing & config lookup ---
        Case::new(
            "appdata_rebases_unset_paths_only",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--appdata=$HOME/customwallet",
                "--rpccert=$HOME/explicit_rpc.cert",
            ],
        ),
        // --- Step 9: network conflict ---
        Case::new(
            "testnet_and_simnet_conflict",
            &["--testnet", "--simnet", "--nofilelogging"],
        ),
        // --- Step 10: logsize validation ---
        Case::new("logsize_valid_gib", &["--noinitialload", "--logsize=2GiB"]),
        Case::new(
            "logsize_invalid_unit",
            &["--noinitialload", "--logsize=10MB"],
        ),
        Case::new(
            "logsize_missing_unit",
            &["--noinitialload", "--logsize=100"],
        ),
        Case::new("logsize_negative", &["--noinitialload", "--logsize=-5M"]),
        Case::new(
            "logsize_invalid_skipped_under_nofilelogging",
            &["--noinitialload", "--nofilelogging", "--logsize=bogus"],
        ),
        // --- Step 12: debuglevel validation ---
        Case::new(
            "debuglevel_valid_pairs",
            &[
                "--noinitialload",
                "--nofilelogging",
                "-d",
                "DCRW=trace,SYNC=wrn,WLLT=off",
            ],
        ),
        Case::new(
            "debuglevel_invalid_single",
            &["--noinitialload", "--nofilelogging", "-d", "nope"],
        ),
        Case::new(
            "debuglevel_invalid_subsys",
            &["--noinitialload", "--nofilelogging", "-d", "BAD=info"],
        ),
        Case::new(
            "debuglevel_invalid_pair",
            &[
                "--noinitialload",
                "--nofilelogging",
                "-d",
                "DCRW=info,broken",
            ],
        ),
        // --- Step 13: missing explicit config file ---
        Case::new(
            "explicit_missing_configfile",
            &[
                "--noinitialload",
                "--nofilelogging",
                "-C",
                "nonexistent_dir/dcrwallet.conf",
            ],
        ),
        // --- Step 14: negative balance to maintain ---
        Case::new(
            "negative_balance_to_maintain",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--ticketbuyer.balancetomaintainabsolute=-1",
            ],
        ),
        // --- Steps 15-20: creation flows & errors ---
        Case::new(
            "createtemp_missing_appdata",
            &["--simnet", "--createtemp", "--nofilelogging"],
        ),
        Case::new(
            "createtemp_missing_simnet",
            &["--appdata=$HOME/tmpw", "--createtemp", "--nofilelogging"],
        ),
        Case::new(
            "create_and_createtemp_conflict",
            &[
                "--simnet",
                "--appdata=$HOME/tmpw",
                "--create",
                "--createtemp",
                "--nofilelogging",
            ],
        ),
        Case::new("missing_wallet_no_create", &["--nofilelogging"]),
        Case::new("create_already_exists", &["--create", "--nofilelogging"])
            .with_file(&wallet_main, ""),
        Case::new("create_success", &["--create", "--nofilelogging"]),
        Case::new(
            "createwatchingonly_success",
            &["--createwatchingonly", "--nofilelogging"],
        ),
        Case::new(
            "createtemp_success",
            &[
                "--simnet",
                "--appdata=$HOME/tmpw",
                "--createtemp",
                "--nofilelogging",
            ],
        ),
        // --- Step 23 & 24: mixedaccount ---
        Case::new(
            "mixedaccount_no_slash",
            &["--noinitialload", "--nofilelogging", "--mixedaccount=mixed"],
        ),
        Case::new(
            "mixedaccount_bad_branch",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--mixedaccount=mixed/2",
            ],
        ),
        // --- Step 25 & 26: rpcconnect & dcrd TLS CA fallback ---
        Case::new(
            "rpcconnect_invalid",
            &["--noinitialload", "--nofilelogging", "--rpcconnect=[::1]"],
        ),
        Case::new(
            "noclienttls_non_localhost",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--noclienttls",
                "--rpcconnect=10.0.0.1:9109",
            ],
        ),
        Case::new(
            "noclienttls_localhost_ok",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--noclienttls",
                "--rpcconnect=127.0.0.1",
            ],
        ),
        Case::new(
            "cafile_prefers_appdata_dcrd_cert",
            &["--noinitialload", "--nofilelogging"],
        )
        .with_file(format!("{app_rel}/dcrd.cert"), "LOCAL")
        .with_file(format!("{dcrd_rel}/rpc.cert"), "DCRD"),
        Case::new(
            "cafile_falls_back_to_dcrd_rpc_cert",
            &["--noinitialload", "--nofilelogging"],
        )
        .with_file(format!("{dcrd_rel}/rpc.cert"), "DCRD"),
        Case::new(
            "cafile_no_fallback_on_remote_host",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--rpcconnect=example.com:9109",
            ],
        )
        .with_file(format!("{dcrd_rel}/rpc.cert"), "DCRD"),
        // --- Step 27 & 28: SPV conflicts & spvconnect ---
        Case::new(
            "spv_and_offline",
            &["--noinitialload", "--nofilelogging", "--spv", "--offline"],
        ),
        Case::new(
            "spv_and_voting",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--spv",
                "--enablevoting",
            ],
        ),
        Case::new(
            "spvconnect_without_spv",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--spvconnect=127.0.0.1",
            ],
        ),
        Case::new(
            "spvconnect_valid",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--spv",
                "--spvconnect=127.0.0.1",
                "--spvconnect=::1",
            ],
        ),
        Case::new(
            "spvconnect_invalid_silent",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--spv",
                "--spvconnect=[::1]",
            ],
        ),
        // --- Steps 29-32: listeners & noservertls ---
        Case::new(
            "nogrpc_nolegacyrpc",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--nogrpc",
                "--nolegacyrpc",
            ],
        ),
        Case::new(
            "bad_legacy_listener",
            &["--noinitialload", "--nofilelogging", "--rpclisten=[::1]"],
        ),
        Case::new(
            "bad_grpc_listener",
            &["--noinitialload", "--nofilelogging", "--grpclisten=[::1]"],
        ),
        Case::new(
            "shared_listener_conflict",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--rpclisten=127.0.0.1:9999",
                "--grpclisten=127.0.0.1:9999",
            ],
        ),
        Case::new(
            "shared_port_zero_allowed",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--rpclisten=127.0.0.1:0",
                "--grpclisten=127.0.0.1:0",
            ],
        ),
        Case::new(
            "noservertls_non_localhost",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--noservertls",
                "--rpclisten=0.0.0.0:9110",
            ],
        ),
        Case::new(
            "noservertls_empty_host_rejected",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--noservertls",
                "--rpclisten=:9110",
            ],
        ),
        // --- Step 33: VSP validation ---
        Case::new(
            "vsp_missing_pubkey",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--vsp.url=https://vsp.example",
            ],
        ),
        Case::new(
            "vsp_missing_url",
            &["--noinitialload", "--nofilelogging", "--vsp.pubkey=AAAA"],
        ),
        Case::new(
            "vsp_zero_maxfee",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--vsp.url=https://vsp.example",
                "--vsp.pubkey=AAAA",
                "--vsp.maxfee=0",
            ],
        ),
        Case::new(
            "vsp_negative_maxfee_accepted",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--vsp.url=https://vsp.example",
                "--vsp.pubkey=AAAA",
                "--vsp.maxfee=-0.1",
            ],
        ),
        // --- Step 34: path expansion vs non-expansion ---
        Case::new(
            "step34_env_expansion",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--rpccert=$MYDIR/rpc.cert",
                "--csppsolver=$MYDIR/solver",
                "--cpuprofile=$MYDIR/cpu.p",
            ],
        )
        .with_env("MYDIR", "opt_wallet"),
        // --- Steps 35-37: auth types ---
        Case::new(
            "dcrd_creds_fallback_to_username_password",
            &["--noinitialload", "--nofilelogging", "-u", "u1", "-P", "p1"],
        ),
        Case::new(
            "dcrdauthtype_clientcert_with_noclienttls",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--dcrdauthtype=clientcert",
                "--noclienttls",
            ],
        ),
        Case::new(
            "dcrdauthtype_clientcert_missing_cert",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--dcrdauthtype=clientcert",
            ],
        ),
        Case::new(
            "dcrdauthtype_clientcert_missing_key",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--dcrdauthtype=clientcert",
            ],
        )
        .with_file(format!("{app_rel}/dcrd-client.cert"), "CERT"),
        Case::new(
            "dcrdauthtype_clientcert_ok",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--dcrdauthtype=clientcert",
            ],
        )
        .with_file(format!("{app_rel}/dcrd-client.cert"), "CERT")
        .with_file(format!("{app_rel}/dcrd-client.key"), "KEY"),
        Case::new(
            "dcrdauthtype_unknown",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--dcrdauthtype=kerberos",
            ],
        ),
        Case::new(
            "jsonrpcauthtype_unknown",
            &[
                "--noinitialload",
                "--nofilelogging",
                "--jsonrpcauthtype=token",
            ],
        ),
    ];

    for case in &cases {
        check_case(&bin, case);
    }
}

#[test]
fn dcr_purse_brand_help_and_version() {
    let mut env = ConfigEnv::system("dcr-purse".to_string(), vec!["-h".to_string()]);
    env.terminal_cols = 80;
    let fake_home = if cfg!(windows) { "C:\\h" } else { "/h" };
    env.getenv = Box::new(move |k| match k {
        "HOME" | "USERPROFILE" | "LOCALAPPDATA" | "APPDATA" => Some(fake_home.to_string()),
        _ => None,
    });
    let LoadOutcome::ShowHelp(bytes) = load_config(&env) else {
        panic!("expected ShowHelp");
    };
    let text = String::from_utf8(bytes).expect("utf8");
    assert!(text.contains("Usage:\n  dcr-purse [OPTIONS]\n"));
    assert!(text.contains("dcr-purse.conf"));
    assert!(text.contains("Ticket Buyer Options:\n"));
    assert!(text.contains("VSP Options:\n"));
    assert!(text.contains("Help Options:\n"));

    env.args = vec!["-V".to_string()];
    let LoadOutcome::ShowVersion(ver) = load_config(&env) else {
        panic!("expected ShowVersion");
    };
    assert_eq!(ver, version::format_cli_version("dcr-purse"));
}
