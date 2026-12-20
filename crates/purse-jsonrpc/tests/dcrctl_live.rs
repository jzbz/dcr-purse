// SPDX-License-Identifier: ISC
//! Phase 7 slice P6: live `dcrctl --wallet` acceptance sweep against pinned
//! `dcrctl release-v2.1.7` (D12) over real P-521 TLS Basic auth and P-256
//! mTLS `clientcert`, plus live simnet passthrough and funded send/mine tests
//! against both `dcrd release-v2.1.7` and `dcroxide 1587ca1`.
//!
//! Marked `#[ignore]` and env-gated for local live-binary acceptance runs
//! (Phase 7 OQ10 (a)):
//! - `PURSE_P7_DCRCTL_BIN`: path to `dcrctl` `release-v2.1.7` binary
//! - `PURSE_P7_DCRD_BIN`: path to `dcrd` `release-v2.1.7` binary
//! - `PURSE_P7_DCROXIDE_BIN`: path to `dcroxide` `1587ca1` binary
//! - `PURSE_P7_WORK_DIR`: artifacts directory for certs, wallets, and logs

#![allow(clippy::arithmetic_side_effects)]

use std::fs;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_certgen::{CertEnv, Curve, new_tls_cert_pair};
use dcroxide_chaincfg::simnet_params;
use dcroxide_dcrjson::RPCErrorCode;
use purse_ctx::Ctx;
use purse_dcrd_client::Rpc;
use purse_dcrutil::Amount;
use purse_errors::e;
use purse_jsonrpc::{
    AuthConfig, BackendKind, PassthroughCaller, PassthroughError, Server, ServerConfig,
    StaticWalletSource, TlsConfig, VersionInfo, WalletSource,
};
use purse_rpcsync::{RpcOptions, rpc_sync_loop};
use purse_snacl::{Limits, OsRandom};
use purse_store::OpenOptions;
use purse_testutil::serde_json::{self, Value, json, value::RawValue};
use purse_testutil::{Oracle, oracle_or_skip};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_wallet::{Config as WalletConfig, GapPolicy, Wallet};
use purse_wsrpc::RpcError;

const RPC_USER: &str = "p7user";
const RPC_PASS: &str = "p7pass";
const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";

fn bind_ephemeral() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0")
}

fn free_port() -> u16 {
    bind_ephemeral().local_addr().unwrap().port()
}

struct TestCertEnv {
    seed: u8,
    now: i64,
}

impl TestCertEnv {
    fn new(seed: u8) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        Self { seed, now }
    }
}

impl CertEnv for TestCertEnv {
    fn now_unix(&mut self) -> i64 {
        self.now
    }

    fn ed25519_seed(&mut self) -> [u8; 32] {
        [self.seed; 32]
    }

    fn ec_private_scalar(&mut self, curve: Curve) -> Vec<u8> {
        let len = match curve {
            Curve::P256 => 32,
            Curve::P384 => 48,
            Curve::P521 => 66,
        };
        let mut v = vec![0u8; len];
        v[len - 1] = self.seed.max(1);
        v
    }

    fn serial_bytes(&mut self) -> Vec<u8> {
        vec![0x01, 0x23, 0x45, self.seed.max(1)]
    }

    fn hostname(&mut self) -> Result<String, String> {
        Ok("localhost".to_string())
    }

    fn interface_addrs(&mut self) -> Result<Vec<String>, String> {
        Ok(vec!["127.0.0.1/8".to_string()])
    }
}

#[derive(Debug)]
struct DcrctlOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_dcrctl(dcrctl_bin: &Path, base_args: &[String], cmd_args: &[&str]) -> DcrctlOutput {
    let out = Command::new(dcrctl_bin)
        .args(base_args)
        .args(cmd_args)
        .output()
        .unwrap_or_else(|e| panic!("spawn dcrctl {}: {e}", dcrctl_bin.display()));
    DcrctlOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn dcrctl_ok(dcrctl_bin: &Path, base_args: &[String], cmd_args: &[&str]) -> String {
    let out = run_dcrctl(dcrctl_bin, base_args, cmd_args);
    assert!(
        out.success,
        "dcrctl {:?} failed:\nstdout: {}\nstderr: {}",
        cmd_args, out.stdout, out.stderr
    );
    out.stdout
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn create_simnet_wallet(dir: &Path, seed: &[u8; 32]) -> Arc<Wallet> {
    fs::create_dir_all(dir).expect("create wallet dir");
    let params = simnet_params();
    let store = OpenOptions::new()
        .create(&dir.join("wallet.redb"))
        .expect("create wallet store");
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create simnet wallet");
    let w = Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            relay_fee: Amount(10_000),
            ..WalletConfig::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open simnet wallet");
    Arc::new(w)
}

fn go_create_simnet_wallet(oprunner: &mut Oracle, go_dir: &Path, seed_hex: &str) {
    fs::create_dir_all(go_dir).expect("create go dir");
    let script = json!({
        "format": "purse-opscript 1",
        "name": "dcrctl-live-same-seed",
        "setup": {
            "network": "simnet",
            "seed": seed_hex,
            "pubpass": String::from_utf8_lossy(PUB_PASS),
            "privpass": String::from_utf8_lossy(PRIV_PASS),
            "rand": "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20",
            "clock": 1_700_000_000_i64,
        },
        "ops": []
    });
    let resp = oprunner.call(
        "run",
        json!({
            "script": script,
            "dir": go_dir.to_string_lossy(),
        }),
    );
    assert!(resp["exports"].is_object(), "oprunner failed: {resp}");
}

/// Live `dcrctl --wallet` acceptance sweep against `dcrctl release-v2.1.7`:
/// - P-521 TLS + Basic auth (positive + 401 negative control)
/// - P-256 TLS + mTLS `clientcert` (positive + missing-cert negative control)
/// - Command-by-command stdout/stderr/exit-code parity against Go `dcrwallet 54b85b33`
///   on identically seeded simnet wallets.
#[test]
#[ignore = "live dcrctl release-v2.1.7 acceptance sweep (set PURSE_P7_DCRCTL_BIN and PURSE_P7_WORK_DIR)"]
fn dcrctl_live_tls_basic_auth_and_mtls_clientcert_sweep() {
    let Some(dcrctl_bin) = env_path("PURSE_P7_DCRCTL_BIN") else {
        eprintln!("skipping: PURSE_P7_DCRCTL_BIN not set");
        return;
    };
    let work_dir = env_path("PURSE_P7_WORK_DIR")
        .unwrap_or_else(|| std::env::temp_dir().join("dcr-purse-p7-dcrctl"))
        .join("basic-and-mtls");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("create work dir");

    let Some(mut oprunner) = oracle_or_skip("oprunner") else {
        panic!("oprunner oracle required for dcrctl live sweep");
    };
    let Some(mut rpc_oracle) = oracle_or_skip("jsonrpc") else {
        panic!("jsonrpc oracle required for dcrctl live sweep");
    };

    let seed = [0x42u8; 32];
    let seed_hex = "42".repeat(32);
    let go_dir = work_dir.join("go-wallet");
    let rust_dir = work_dir.join("rust-wallet");
    go_create_simnet_wallet(&mut oprunner, &go_dir, &seed_hex);
    let rust_wallet = create_simnet_wallet(&rust_dir, &seed);

    // Start Go dcrwallet JSON-RPC oracle on the identical wallet (Basic auth, no TLS).
    let go_resp = rpc_oracle.call(
        "start",
        json!({
            "db_dir": go_dir.to_string_lossy(),
            "network": "simnet",
            "pub_pass": String::from_utf8_lossy(PUB_PASS),
            "load_wallet": true,
            "user": RPC_USER,
            "pass": RPC_PASS,
            "gap_limit": 20,
            "account_gap_limit": 10,
            "relay_fee": 10_000,
        }),
    );
    let go_sid = go_resp["session_id"].as_i64().unwrap();
    let go_addr: SocketAddr = go_resp["addr"].as_str().unwrap().parse().unwrap();

    // Generate P-521 server cert for Basic-auth TLS listener.
    let mut env_p521 = TestCertEnv::new(71);
    let until_p521 = env_p521.now + 86_400;
    let p521_pair = new_tls_cert_pair(
        &mut env_p521,
        Curve::P521,
        "dcr-purse-p7-basic",
        until_p521,
        &["127.0.0.1".to_string()],
    )
    .expect("generate P-521 server cert");
    let p521_cert_path = work_dir.join("rpc-p521.cert");
    fs::write(&p521_cert_path, &p521_pair.cert).expect("write p521 cert");

    let mut cfg_basic = ServerConfig::new(simnet_params());
    cfg_basic.auth = AuthConfig::Basic {
        username: RPC_USER.to_string(),
        password: RPC_PASS.to_string(),
    };
    cfg_basic.tls =
        Some(TlsConfig::from_pem(&p521_pair.cert, &p521_pair.key, None, false).unwrap());
    cfg_basic.version = VersionInfo::default();
    let src_basic: Arc<dyn WalletSource> =
        Arc::new(StaticWalletSource::new(Some(Arc::clone(&rust_wallet))));
    let srv_basic = Server::start(
        Ctx::background(),
        cfg_basic,
        src_basic,
        vec![bind_ephemeral()],
    )
    .expect("start P-521 TLS Basic auth server");
    let basic_addr = srv_basic.listen_addrs()[0];

    // Generate P-256 server + client certs for mTLS `clientcert` listener.
    let mut env_mtls_srv = TestCertEnv::new(73);
    let until_mtls_srv = env_mtls_srv.now + 86_400;
    let mtls_srv_pair = new_tls_cert_pair(
        &mut env_mtls_srv,
        Curve::P256,
        "dcr-purse-p7-mtls-srv",
        until_mtls_srv,
        &["127.0.0.1".to_string()],
    )
    .expect("generate P-256 mTLS server cert");
    let mut env_mtls_cli = TestCertEnv::new(79);
    let until_mtls_cli = env_mtls_cli.now + 86_400;
    let mtls_cli_pair = new_tls_cert_pair(
        &mut env_mtls_cli,
        Curve::P256,
        "dcr-purse-p7-mtls-cli",
        until_mtls_cli,
        &["127.0.0.1".to_string()],
    )
    .expect("generate P-256 mTLS client cert");

    let mtls_srv_cert = work_dir.join("mtls-srv.cert");
    let mtls_cli_cert = work_dir.join("mtls-cli.cert");
    let mtls_cli_key = work_dir.join("mtls-cli.key");
    fs::write(&mtls_srv_cert, &mtls_srv_pair.cert).unwrap();
    fs::write(&mtls_cli_cert, &mtls_cli_pair.cert).unwrap();
    fs::write(&mtls_cli_key, &mtls_cli_pair.key).unwrap();

    let mut cfg_mtls = ServerConfig::new(simnet_params());
    cfg_mtls.auth = AuthConfig::ClientCert;
    cfg_mtls.tls = Some(
        TlsConfig::from_pem(
            &mtls_srv_pair.cert,
            &mtls_srv_pair.key,
            Some(&mtls_cli_pair.cert),
            true,
        )
        .unwrap(),
    );
    let src_mtls: Arc<dyn WalletSource> =
        Arc::new(StaticWalletSource::new(Some(Arc::clone(&rust_wallet))));
    let srv_mtls = Server::start(
        Ctx::background(),
        cfg_mtls,
        src_mtls,
        vec![bind_ephemeral()],
    )
    .expect("start P-256 mTLS server");
    let mtls_addr = srv_mtls.listen_addrs()[0];

    let empty_cfg = work_dir.join("empty-dcrctl.conf");
    fs::write(&empty_cfg, "").unwrap();

    let go_args = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        "--notls".into(),
        format!("--walletrpcserver={go_addr}"),
        format!("--rpcuser={RPC_USER}"),
        format!("--rpcpass={RPC_PASS}"),
    ];
    let rust_basic_args = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        format!("--walletrpcserver={basic_addr}"),
        format!("--rpccert={}", p521_cert_path.display()),
        format!("--rpcuser={RPC_USER}"),
        format!("--rpcpass={RPC_PASS}"),
    ];
    let rust_bad_pass_args = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        format!("--walletrpcserver={basic_addr}"),
        format!("--rpccert={}", p521_cert_path.display()),
        format!("--rpcuser={RPC_USER}"),
        "--rpcpass=wrong-password".into(),
    ];
    let rust_mtls_args = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        "--authtype=clientcert".into(),
        format!("--walletrpcserver={mtls_addr}"),
        format!("--rpccert={}", mtls_srv_cert.display()),
        format!("--clientcert={}", mtls_cli_cert.display()),
        format!("--clientkey={}", mtls_cli_key.display()),
    ];
    let rust_mtls_no_cert_args = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        format!("--walletrpcserver={mtls_addr}"),
        format!("--rpccert={}", mtls_srv_cert.display()),
        format!("--rpcuser={RPC_USER}"),
        format!("--rpcpass={RPC_PASS}"),
    ];

    // 1. Auth negative controls via real dcrctl.
    let bad_auth = run_dcrctl(&dcrctl_bin, &rust_bad_pass_args, &["getcurrentnet"]);
    assert!(
        !bad_auth.success && bad_auth.stderr.contains("401"),
        "expected HTTP 401 on bad Basic auth: {bad_auth:?}"
    );
    let no_mtls = run_dcrctl(&dcrctl_bin, &rust_mtls_no_cert_args, &["getcurrentnet"]);
    assert!(
        !no_mtls.success,
        "expected TLS failure without client cert: {no_mtls:?}"
    );

    // 2. mTLS clientcert positive controls via real dcrctl (no rpcuser/rpcpass!).
    for cmd in [
        &["getcurrentnet"][..],
        &["walletislocked"][..],
        &["getbalance"][..],
        &["help", "getbalance"][..],
    ] {
        let mtls_out = dcrctl_ok(&dcrctl_bin, &rust_mtls_args, cmd);
        let go_out = dcrctl_ok(&dcrctl_bin, &go_args, cmd);
        assert_eq!(
            mtls_out, go_out,
            "mTLS dcrctl {cmd:?} differed from Go dcrwallet"
        );
    }

    // 3. `version` via dcrctl over both P-521 Basic TLS and P-256 mTLS.
    let go_ver_str = dcrctl_ok(&dcrctl_bin, &go_args, &["version"]);
    let rs_ver_str = dcrctl_ok(&dcrctl_bin, &rust_basic_args, &["version"]);
    let mtls_ver_str = dcrctl_ok(&dcrctl_bin, &rust_mtls_args, &["version"]);
    assert_eq!(rs_ver_str, mtls_ver_str);
    let go_ver: Value = serde_json::from_str(&go_ver_str).expect("go version json");
    let rs_ver: Value = serde_json::from_str(&rs_ver_str).expect("rust version json");
    assert_eq!(
        rs_ver["dcrwalletjsonrpcapi"], go_ver["dcrwalletjsonrpcapi"],
        "dcrwalletjsonrpcapi must match Go"
    );
    assert_eq!(
        rs_ver["dcrwallet"]["versionstring"], "2.2.0-pre+dcr-purse.0.1.0",
        "ADR-0005 dcrwallet versionstring"
    );
    assert_eq!(
        rs_ver["dcr-purse"]["versionstring"], "0.1.0",
        "Phase 7 OQ5 dcr-purse key"
    );

    // 4. Read/query/help/error sweep via real dcrctl over P-521 TLS vs Go dcrwallet.
    let read_cmds: &[&[&str]] = &[
        &["getcurrentnet"],
        &["getbestblock"],
        &["getbestblockhash"],
        &["getblockcount"],
        &["getblockhash", "0"],
        &["walletinfo"],
        &["walletislocked"],
        &["syncstatus"],
        &["getwalletfee"],
        &["disapprovepercent"],
        &["getbalance"],
        &["getbalance", "*", "0"],
        &["getbalance", "default", "0"],
        &["getunconfirmedbalance"],
        &["listaccounts"],
        &["listaccounts", "0"],
        &["getaddressesbyaccount", "default"],
        &["getaccountaddress", "default"],
        &["accountaddressindex", "default", "0"],
        &["accountaddressindex", "default", "1"],
        &["accountunlocked", "default"],
        &["getmasterpubkey", "default"],
        &["listunspent"],
        &["listlockunspent"],
        &["listtransactions"],
        &["listalltransactions"],
        &["listsinceblock"],
        &["listreceivedbyaccount", "0", "true"],
        &["listreceivedbyaddress", "0", "true"],
        &["auditreuse"],
        &["getcoinjoinsbyacct"],
        &["getstakeinfo"],
        &["gettickets", "true"],
        &["ticketinfo"],
        &["getvotechoices"],
        &["treasurypolicy"],
        &["tspendpolicy"],
        &["help"],
        &["help", "getbalance"],
        &["help", "sendtoaddress"],
        &["help", "listtransactions"],
        &["help", "walletpassphrase"],
        &["validateaddress", "notanaddress"],
        &["getbalance", "nonexistent"],
        &["getaccount", "notanaddress"],
    ];

    let mut compared = 0usize;
    for cmd in read_cmds {
        let go_out = run_dcrctl(&dcrctl_bin, &go_args, cmd);
        let rs_out = run_dcrctl(&dcrctl_bin, &rust_basic_args, cmd);
        assert_eq!(
            rs_out.success, go_out.success,
            "dcrctl {cmd:?} exit status mismatch:\n  rust: {rs_out:?}\n  go:   {go_out:?}"
        );
        assert_eq!(
            rs_out.stdout, go_out.stdout,
            "dcrctl {cmd:?} stdout mismatch"
        );
        assert_eq!(
            rs_out.stderr, go_out.stderr,
            "dcrctl {cmd:?} stderr mismatch"
        );
        compared += 1;
    }

    // 5. Same-seed address generation, unlock, signing, verification, accounts,
    //    fee/policy mutation, and lock via real dcrctl on both Go & Rust!
    let genesis_hash = dcrctl_ok(&dcrctl_bin, &rust_basic_args, &["getblockhash", "0"])
        .trim()
        .to_string();
    for verbose in ["true", "false"] {
        let cmd = ["getblockheader", &genesis_hash, verbose];
        let go_out = run_dcrctl(&dcrctl_bin, &go_args, &cmd);
        let rs_out = run_dcrctl(&dcrctl_bin, &rust_basic_args, &cmd);
        assert_eq!(rs_out.success, go_out.success, "getblockheader({verbose})");
        assert_eq!(rs_out.stdout, go_out.stdout, "getblockheader({verbose})");
        assert_eq!(rs_out.stderr, go_out.stderr, "getblockheader({verbose})");
        compared += 1;
    }

    let addr0 = dcrctl_ok(&dcrctl_bin, &rust_basic_args, &["getnewaddress"])
        .trim()
        .to_string();
    let go_addr0 = dcrctl_ok(&dcrctl_bin, &go_args, &["getnewaddress"])
        .trim()
        .to_string();
    assert_eq!(addr0, go_addr0, "same-seed getnewaddress must match Go");
    compared += 1;

    let chg0 = dcrctl_ok(&dcrctl_bin, &rust_basic_args, &["getrawchangeaddress"])
        .trim()
        .to_string();
    let go_chg0 = dcrctl_ok(&dcrctl_bin, &go_args, &["getrawchangeaddress"])
        .trim()
        .to_string();
    assert_eq!(chg0, go_chg0, "same-seed getrawchangeaddress must match Go");
    compared += 1;

    let priv_str = std::str::from_utf8(PRIV_PASS).unwrap();
    let mut_cmds: &[&[&str]] = &[
        &["validateaddress", &addr0],
        &["getaccount", &addr0],
        &["getreceivedbyaddress", &addr0],
        &["getreceivedbyaccount", "default"],
        &["walletpassphrase", priv_str, "60"],
        &["walletislocked"],
        &["dumpprivkey", &addr0],
        &["signmessage", &addr0, "hello from dcrctl release-v2.1.7"],
        &["createnewaccount", "acct1"],
        &["renameaccount", "acct1", "renamed1"],
        &["listaccounts", "0"],
        &["settxfee", "0.0002"],
        &["getwalletfee"],
        &["setdisapprovepercent", "30"],
        &["disapprovepercent"],
        &["walletlock"],
        &["walletislocked"],
    ];

    let mut sig = String::new();
    for cmd in mut_cmds {
        let go_out = run_dcrctl(&dcrctl_bin, &go_args, cmd);
        let rs_out = run_dcrctl(&dcrctl_bin, &rust_basic_args, cmd);
        assert_eq!(
            rs_out.success, go_out.success,
            "dcrctl {cmd:?} exit mismatch:\n  rust: {rs_out:?}\n  go:   {go_out:?}"
        );
        assert_eq!(rs_out.stdout, go_out.stdout, "dcrctl {cmd:?} stdout");
        assert_eq!(rs_out.stderr, go_out.stderr, "dcrctl {cmd:?} stderr");
        if cmd[0] == "signmessage" {
            sig = rs_out.stdout.trim().to_string();
        }
        compared += 1;
    }

    let verify_cmd = [
        "verifymessage",
        &addr0,
        &sig,
        "hello from dcrctl release-v2.1.7",
    ];
    let verify_rs = dcrctl_ok(&dcrctl_bin, &rust_basic_args, &verify_cmd);
    let verify_go = dcrctl_ok(&dcrctl_bin, &go_args, &verify_cmd);
    assert_eq!(verify_rs.trim(), "true");
    assert_eq!(verify_rs, verify_go);
    compared += 1;

    eprintln!(
        "dcrctl release-v2.1.7 live sweep PASSED: {compared} commands byte-identical to Go dcrwallet over P-521 TLS Basic auth + P-256 mTLS clientcert"
    );

    srv_mtls.stop();
    srv_basic.stop();
    let _ = rpc_oracle.call("stop", json!({ "session_id": go_sid }));
}

// -----------------------------------------------------------------------------
// Live simnet passthrough & funded send sweep against dcrd & dcroxide
// -----------------------------------------------------------------------------

struct LiveNode {
    bin: PathBuf,
    app_dir: PathBuf,
    rpc_port: u16,
    mining_addr: String,
    child: Option<Child>,
}

impl LiveNode {
    fn start(bin: PathBuf, app_dir: PathBuf, rpc_port: u16, mining_addr: String) -> Self {
        fs::create_dir_all(&app_dir).expect("create node appdir");
        let log_path = app_dir.join("node.log");
        let log_file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open node.log");
        let log_err = log_file.try_clone().expect("clone node.log");

        let child = Command::new(&bin)
            .arg("--simnet")
            .arg(format!("--appdata={}", app_dir.display()))
            .arg(format!("--datadir={}", app_dir.join("data").display()))
            .arg(format!("--rpclisten=127.0.0.1:{rpc_port}"))
            .arg("--nolisten")
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg("--txindex")
            .arg("--nobanning")
            .arg(format!("--miningaddr={mining_addr}"))
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));

        Self {
            bin,
            app_dir,
            rpc_port,
            mining_addr,
            child: Some(child),
        }
    }

    fn rpc_addr(&self) -> String {
        format!("127.0.0.1:{}", self.rpc_port)
    }

    fn cert_path(&self) -> PathBuf {
        self.app_dir.join("rpc.cert")
    }

    fn connect_admin(&self, timeout: Duration) -> (Arc<purse_wsrpc::Client>, Vec<u8>) {
        let deadline = Instant::now() + timeout;
        let cert_path = self.cert_path();
        while Instant::now() < deadline {
            if let Ok(ca_pem) = fs::read(&cert_path)
                && !ca_pem.is_empty()
            {
                let opts = purse_wsrpc::DialOptions::default()
                    .with_basic_auth(RPC_USER, RPC_PASS)
                    .with_tls(purse_wsrpc::TlsOptions {
                        ca_pem: ca_pem.clone(),
                        client_cert_pem: Vec::new(),
                        client_key_pem: Vec::new(),
                    })
                    .without_pong_deadline();
                if let Ok(client) = purse_wsrpc::dial(
                    &Ctx::background(),
                    &format!("wss://{}/ws", self.rpc_addr()),
                    opts,
                ) {
                    let rpc = Rpc::new(Arc::clone(&client));
                    if rpc.get_blockchain_info(&Ctx::background()).is_ok() {
                        return (client, ca_pem);
                    }
                    client.close_and_wait();
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let log_tail = fs::read_to_string(self.app_dir.join("node.log")).unwrap_or_default();
        panic!(
            "timed out connecting to {} at {} (mining_addr={}); node.log:\n{}",
            self.bin.display(),
            self.rpc_addr(),
            self.mining_addr,
            log_tail
        );
    }
}

impl Drop for LiveNode {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Live `PassthroughCaller` forwarding unknown JSON-RPC methods over the
/// connected `purse_wsrpc::Client` to `dcrd` / `dcroxide`.
struct WsrpcPassthrough {
    client: Arc<purse_wsrpc::Client>,
}

impl PassthroughCaller for WsrpcPassthrough {
    fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        raw_params: &[String],
    ) -> Result<String, PassthroughError> {
        let mut params = Vec::with_capacity(raw_params.len());
        for p in raw_params {
            let rv = RawValue::from_string(p.clone()).map_err(|err| {
                PassthroughError::Other(e!(format!("invalid param json: {err}")).into())
            })?;
            params.push(rv);
        }
        match self.client.call_raw(ctx, method, &params) {
            Ok(Some(raw)) => Ok(raw.get().to_string()),
            Ok(None) => Ok("null".to_string()),
            Err(err) => {
                if let purse_errors::AnyError::Foreign(ref f) = err
                    && let Some(rpc_err) = f.downcast_ref::<RpcError>()
                {
                    Err(PassthroughError::Rpc {
                        code: rpc_err.code as RPCErrorCode,
                        message: rpc_err.message.clone(),
                    })
                } else {
                    Err(PassthroughError::Other(err))
                }
            }
        }
    }
}

fn wait_wallet_tip(w: &Wallet, target_height: i32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if w.main_chain_tip().1 >= target_height {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "timed out waiting for wallet tip >= {target_height}; current={:?}",
        w.main_chain_tip()
    );
}

fn run_live_simnet_passthrough_scenario(
    label: &str,
    dcrctl_bin: &Path,
    node_bin: &Path,
    work_dir: &Path,
) {
    let run_dir = work_dir.join(label);
    let _ = fs::remove_dir_all(&run_dir);
    fs::create_dir_all(&run_dir).expect("create run dir");

    let seed = [0x77u8; 32];
    let wallet = create_simnet_wallet(&run_dir.join("wallet"), &seed);
    let mining_addr = wallet
        .new_external_address(&Ctx::background(), DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
        .expect("derive mining address")
        .to_string();

    let node_port = free_port();
    let node = LiveNode::start(
        node_bin.to_path_buf(),
        run_dir.join("node"),
        node_port,
        mining_addr,
    );
    let (admin_client, node_ca_pem) = node.connect_admin(Duration::from_secs(30));

    // Start purse-rpcsync against the live node over real P-521 TLS.
    let (sync_ctx, sync_cancel) = Ctx::background().with_cancel();
    let w_sync = Arc::clone(&wallet);
    let node_rpc_addr = node.rpc_addr();
    let sync_handle = thread::spawn(move || {
        rpc_sync_loop(
            &sync_ctx,
            w_sync,
            || RpcOptions {
                address: node_rpc_addr.clone(),
                default_port: "19556".to_string(),
                user: RPC_USER.to_string(),
                pass: RPC_PASS.to_string(),
                ca: node_ca_pem.clone(),
                insecure: false,
                wait_poll_short: Duration::from_millis(100),
                wait_poll_long: Duration::from_millis(200),
                ..Default::default()
            },
            |_| {},
            Duration::from_millis(150),
            None,
        );
    });

    // Wait until the wallet connects to the live node backend.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if wallet.network_backend().is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        wallet.network_backend().is_ok(),
        "[{label}] wallet did not attach NetworkBackend"
    );

    // Start purse-jsonrpc over P-521 TLS + Basic auth with live dcrd passthrough.
    let mut env_srv = TestCertEnv::new(83);
    let until_srv = env_srv.now + 86_400;
    let srv_pair = new_tls_cert_pair(
        &mut env_srv,
        Curve::P521,
        &format!("dcr-purse-simnet-{label}"),
        until_srv,
        &["127.0.0.1".to_string()],
    )
    .expect("generate P-521 cert");
    let srv_cert_path = run_dir.join("wallet-rpc.cert");
    fs::write(&srv_cert_path, &srv_pair.cert).unwrap();

    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: RPC_USER.to_string(),
        password: RPC_PASS.to_string(),
    };
    cfg.tls = Some(TlsConfig::from_pem(&srv_pair.cert, &srv_pair.key, None, false).unwrap());
    let passthrough: Arc<dyn PassthroughCaller> = Arc::new(WsrpcPassthrough {
        client: Arc::clone(&admin_client),
    });
    let src: Arc<dyn WalletSource> = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&wallet)))
            .with_backend_kind(BackendKind::DcrdRpc)
            .with_passthrough(passthrough),
    );
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()])
        .expect("start purse-jsonrpc");
    let srv_addr = srv.listen_addrs()[0];

    let empty_cfg = run_dir.join("empty-dcrctl.conf");
    fs::write(&empty_cfg, "").unwrap();
    let ctl = vec![
        format!("--configfile={}", empty_cfg.display()),
        "--simnet".into(),
        "--wallet".into(),
        format!("--walletrpcserver={srv_addr}"),
        format!("--rpccert={}", srv_cert_path.display()),
        format!("--rpcuser={RPC_USER}"),
        format!("--rpcpass={RPC_PASS}"),
    ];

    // 1. Mine 20 simnet blocks via dcrctl passthrough (`generate 20`) so
    //    simnet coinbases (CoinbaseMaturity = 16) mature!
    let gen_out = dcrctl_ok(dcrctl_bin, &ctl, &["generate", "20"]);
    let gen_hashes: Vec<String> = serde_json::from_str(&gen_out).expect("generate hashes");
    assert_eq!(gen_hashes.len(), 20, "[{label}] expected 20 mined blocks");
    wait_wallet_tip(&wallet, 20, Duration::from_secs(20));

    // 2. Live passthrough RPCs through `dcrctl --wallet`:
    let bci: Value = serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["getblockchaininfo"]))
        .expect("getblockchaininfo json");
    assert_eq!(bci["blocks"], 20, "[{label}] passthrough getblockchaininfo");

    let diff_str = dcrctl_ok(dcrctl_bin, &ctl, &["getdifficulty"]);
    assert!(
        diff_str.trim().parse::<f64>().is_ok(),
        "[{label}] passthrough getdifficulty: {diff_str}"
    );
    let _ = dcrctl_ok(dcrctl_bin, &ctl, &["getmempoolinfo"]);

    // Passthrough `help` forwarding (OQ6 lock-free):
    let help_bci = dcrctl_ok(dcrctl_bin, &ctl, &["help", "getblockchaininfo"]);
    assert!(
        help_bci.contains("getblockchaininfo"),
        "[{label}] help passthrough failed: {help_bci}"
    );

    // Merged `version` contains both wallet keys and node `dcrd` / `dcrdjsonrpcapi`!
    let ver: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["version"])).expect("version json");
    assert!(
        ver.get("dcrwallet").is_some()
            && ver.get("dcrwalletjsonrpcapi").is_some()
            && ver.get("dcr-purse").is_some()
            && ver.get("dcrdjsonrpcapi").is_some(),
        "[{label}] merged version missing expected keys: {ver}"
    );

    // 3. Live synced wallet queries via `dcrctl --wallet`:
    assert_eq!(
        dcrctl_ok(dcrctl_bin, &ctl, &["getblockcount"]).trim(),
        "20",
        "[{label}] getblockcount"
    );
    let sync_st: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["syncstatus"])).expect("syncstatus");
    assert_eq!(sync_st["synced"], true, "[{label}] syncstatus: {sync_st}");

    let bal: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["getbalance"])).expect("getbalance");
    let spendable = bal["balances"][0]["spendable"].as_f64().unwrap_or(0.0);
    assert!(
        spendable > 10.0,
        "[{label}] expected positive matured coinbase spendable balance, got {bal}"
    );
    let utxos: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["listunspent"])).expect("listunspent");
    assert!(
        !utxos.as_array().unwrap().is_empty(),
        "[{label}] expected unspent matured outputs"
    );

    // 4. Live funded `sendtoaddress` + `getrawmempool` passthrough + `generate 1` + `gettransaction`!
    let priv_str = std::str::from_utf8(PRIV_PASS).unwrap();
    let _ = dcrctl_ok(dcrctl_bin, &ctl, &["walletpassphrase", priv_str, "60"]);
    let dest1 = dcrctl_ok(dcrctl_bin, &ctl, &["getnewaddress"])
        .trim()
        .to_string();
    let txid1 = dcrctl_ok(dcrctl_bin, &ctl, &["sendtoaddress", &dest1, "1.5"])
        .trim()
        .to_string();
    assert_eq!(txid1.len(), 64, "[{label}] sendtoaddress txid: {txid1}");

    let mempool: Vec<String> =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["getrawmempool"]))
            .expect("getrawmempool");
    assert!(
        mempool.contains(&txid1),
        "[{label}] live node mempool missing {txid1}: {mempool:?}"
    );

    // Mine 2 blocks (the second guarantees a fresh block template even if
    // dcrd's background template generator cached block 21's empty template).
    let _ = dcrctl_ok(dcrctl_bin, &ctl, &["generate", "2"]);
    wait_wallet_tip(&wallet, 22, Duration::from_secs(20));

    let mempool_after: Vec<String> =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["getrawmempool"]))
            .expect("getrawmempool after");
    assert!(
        mempool_after.is_empty(),
        "[{label}] expected empty mempool after generate 2, got {mempool_after:?}"
    );
    let tx_info: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["gettransaction", &txid1]))
            .expect("gettransaction");
    assert!(
        tx_info["confirmations"].as_i64().unwrap_or(0) >= 1,
        "[{label}] expected >= 1 confirmation for {txid1}: {tx_info}"
    );

    // 5. Live `sendmany` + `generate 2` + `gettransaction`!
    let dest2 = dcrctl_ok(dcrctl_bin, &ctl, &["getnewaddress"])
        .trim()
        .to_string();
    let dest3 = dcrctl_ok(dcrctl_bin, &ctl, &["getnewaddress"])
        .trim()
        .to_string();
    let amounts_json = format!(r#"{{"{dest2}":0.5,"{dest3}":0.75}}"#);
    let txid2 = dcrctl_ok(dcrctl_bin, &ctl, &["sendmany", "default", &amounts_json])
        .trim()
        .to_string();
    assert_eq!(txid2.len(), 64, "[{label}] sendmany txid: {txid2}");

    let _ = dcrctl_ok(dcrctl_bin, &ctl, &["generate", "2"]);
    wait_wallet_tip(&wallet, 24, Duration::from_secs(20));

    let tx_info2: Value =
        serde_json::from_str(&dcrctl_ok(dcrctl_bin, &ctl, &["gettransaction", &txid2]))
            .expect("gettransaction 2");
    assert!(
        tx_info2["confirmations"].as_i64().unwrap_or(0) >= 1,
        "[{label}] expected >= 1 confirmation for {txid2}: {tx_info2}"
    );

    eprintln!(
        "[{label}] live simnet dcrctl passthrough + sendtoaddress + sendmany + mine PASSED (height 24)"
    );

    srv.stop();
    sync_cancel.cancel();
    let _ = sync_handle.join();
    admin_client.close_and_wait();
    drop(node);
}

/// Live simnet passthrough & funded send sweep through `dcrctl release-v2.1.7`
/// against BOTH `dcrd release-v2.1.7` (D12) and `dcroxide 1587ca1`.
#[test]
#[ignore = "live simnet passthrough sweep against dcrd release-v2.1.7 and dcroxide 1587ca1"]
fn dcrctl_live_simnet_passthrough_against_dcrd_and_dcroxide() {
    let Some(dcrctl_bin) = env_path("PURSE_P7_DCRCTL_BIN") else {
        eprintln!("skipping: PURSE_P7_DCRCTL_BIN not set");
        return;
    };
    let Some(dcrd_bin) = env_path("PURSE_P7_DCRD_BIN") else {
        eprintln!("skipping: PURSE_P7_DCRD_BIN not set");
        return;
    };
    let Some(dcroxide_bin) = env_path("PURSE_P7_DCROXIDE_BIN") else {
        eprintln!("skipping: PURSE_P7_DCROXIDE_BIN not set");
        return;
    };
    let work_dir = env_path("PURSE_P7_WORK_DIR")
        .unwrap_or_else(|| std::env::temp_dir().join("dcr-purse-p7-dcrctl"))
        .join("passthrough");

    run_live_simnet_passthrough_scenario("dcrd-v2.1.7", &dcrctl_bin, &dcrd_bin, &work_dir);
    run_live_simnet_passthrough_scenario("dcroxide-1587ca1", &dcrctl_bin, &dcroxide_bin, &work_dir);
}
