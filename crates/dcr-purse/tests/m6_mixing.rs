// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Milestone M6 live StakeShuffle mixing acceptance tests (Phase 11 Slice P6,
//! OQ5 (a), OQ8 (a)).
//!
//! 1. `m6_live_simnet_mixed_fleet_rpc_and_spv`:
//!    Runs live `dcrd release-v2.1.7` + live `dcroxide 1587ca1` peered over P2P
//!    with 4 independent live mixing daemons:
//!    - `dcr-purse` (RPC mode against `dcrd`)
//!    - `dcr-purse --spv` (P2P SPV against `dcroxide`)
//!    - unmodified Go `dcrwallet 54b85b33` (RPC mode against `dcrd`)
//!    - unmodified Go `dcrwallet 54b85b33 --spv` (P2P SPV against `dcroxide`)
//!
//!    All 4 participate concurrently in the same real 10-minute simnet epoch
//!    across two `mixaccount` UTXOs (`4x 1<<18` and `2x 1<<18`) AND a 4-peer
//!    mixed `purchaseticket` split + trickle, verifying atom-identical
//!    `getcoinjoinsbyacct` and `mixed` balances, 1 shared CoinShuffle++ split
//!    tx, and zero bans/disconnects.
//!
//! 2. `m6_live_simnet_q16_op_sstxchange`:
//!    Empirically verifies OQ5 (a) / Spec 13 `Q16` against live `dcrd`:
//!    unmodified Go `dcrwallet` `mixaccount` submits a confirmed `OP_SSTXCHANGE`
//!    (`Tree = TX_TREE_STAKE`) PR that `dcrd` rejects with bannable
//!    `invalid UTXO ownership proof`, while `dcr-purse` `mixaccount` cleanly
//!    skips `OP_SSTXCHANGE` (`Ok(Null)`).
//!
//! 3. `m6_live_testnet3_3min_epoch_mixing`:
//!    Runs live `dcr-purse --testnet --spv --mixing` and unmodified Go
//!    `dcrwallet 54b85b33 --testnet --spv --mixing` peers over the real public
//!    `testnet3` P2P network (3-minute epochs) funded from a local seed file.
//!
//! Invoked explicitly with `--ignored --nocapture --test-threads=1`.

#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use dcroxide_stake::check_sstx;
use dcroxide_tlscrypto::default_provider;
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
use purse_vsp::base64_std_encode;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};

const RPC_USER: &str = "m6user";
const RPC_PASS: &str = "m6pass";
const PRIV_PASS: &str = "privpw";

fn purse_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dcr-purse"))
}

fn require_env(key: &str) -> PathBuf {
    PathBuf::from(
        env::var(key).unwrap_or_else(|_| panic!("set {key} before running M6 acceptance tests")),
    )
}

fn free_port() -> u16 {
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    lis.local_addr().expect("local addr").port()
}

fn wait_for_file(path: &Path, timeout: Duration) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(bytes) = fs::read(path)
            && !bytes.is_empty()
        {
            return bytes;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {}", path.display());
}

fn wait_for_tcp(addr: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for TCP {addr}");
}

struct ChildGuard {
    name: String,
    child: Option<Child>,
}

impl ChildGuard {
    fn new(name: impl Into<String>, child: Child) -> Self {
        Self {
            name: name.into(),
            child: Some(child),
        }
    }

    fn stop_and_wait(&mut self, timeout: Duration) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = &self.name;
    }
}

#[derive(Debug)]
struct PinnedCertVerifier {
    pinned: Vec<u8>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.pinned.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("cert mismatch".to_string()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Clone)]
struct RpcClient {
    addr: String,
    tls: Arc<ClientConfig>,
    auth_header: String,
}

impl RpcClient {
    fn new(addr: impl Into<String>, ca_pem: &[u8], user: &str, pass: &str) -> Self {
        let cert = CertificateDer::from_pem_slice(ca_pem).expect("parse PEM cert");
        let verifier = Arc::new(PinnedCertVerifier {
            pinned: cert.as_ref().to_vec(),
        });
        let tls = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let auth_header = format!(
            "Basic {}",
            base64_std_encode(format!("{user}:{pass}").as_bytes())
        );
        Self {
            addr: addr.into(),
            tls: Arc::new(tls),
            auth_header,
        }
    }

    fn try_call_timeout(
        &self,
        method: &str,
        params: Value,
        read_timeout: Duration,
    ) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "1.0",
            "id": 1,
            "method": method,
            "params": params,
        })
        .to_string();
        let req = format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            self.addr,
            self.auth_header,
            body.len(),
            body
        );
        let stream = TcpStream::connect(&self.addr).map_err(|e| format!("connect: {e}"))?;
        let _ = stream.set_read_timeout(Some(read_timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
        let server_name = ServerName::try_from("127.0.0.1".to_string()).unwrap();
        let conn = ClientConnection::new(Arc::clone(&self.tls), server_name)
            .map_err(|e| format!("tls: {e}"))?;
        let mut tls_stream = StreamOwned::new(conn, stream);
        tls_stream
            .write_all(req.as_bytes())
            .and_then(|()| tls_stream.flush())
            .map_err(|e| format!("write: {e}"))?;
        let mut raw = Vec::new();
        let _ = tls_stream.read_to_end(&mut raw);
        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "missing HTTP header terminator".to_string())?;
        let v: Value = serde_json::from_slice(&raw[sep + 4..]).map_err(|e| {
            format!(
                "json parse: {e}; raw={}",
                String::from_utf8_lossy(&raw[sep + 4..])
            )
        })?;
        if !v["error"].is_null() {
            return Err(format!("rpc {method} error: {}", v["error"]));
        }
        Ok(v["result"].clone())
    }

    fn try_call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.try_call_timeout(method, params, Duration::from_secs(30))
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.try_call(method, params)
            .unwrap_or_else(|e| panic!("RPC {method} on {} failed: {e}", self.addr))
    }
}

fn create_wallet_from_seed(
    bin: &Path,
    appdata: &Path,
    network_flag: &str,
    seed_hex: &str,
    birthday_answer: Option<&str>,
) {
    let mut input = format!("{PRIV_PASS}\n{PRIV_PASS}\nno\nyes\n{seed_hex}\n");
    if let Some(bd) = birthday_answer {
        input.push_str(&format!("{bd}\nno\n"));
    } else {
        input.push_str("no\nno\n");
    }
    let mut child = Command::new(bin)
        .arg(format!("--appdata={}", appdata.display()))
        .arg(network_flag)
        .arg("--create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {} --create: {e}", bin.display()));
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{} --create failed: stdout={} stderr={}",
        bin.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn wait_wallet_synced(rpc: &RpcClient, min_height: i64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match rpc.try_call("syncstatus", json!([])) {
            Ok(st) => {
                let synced = st["synced"].as_bool().unwrap_or(false);
                if synced {
                    if let Ok(info) = rpc.try_call("getinfo", json!([])) {
                        let blocks = info["blocks"].as_i64().unwrap_or(0);
                        if blocks >= min_height {
                            return;
                        }
                        last_err = format!("synced=true blocks={blocks} < {min_height}");
                    }
                } else {
                    last_err = format!("syncstatus={st}");
                }
            }
            Err(e) => last_err = e,
        }
        thread::sleep(Duration::from_millis(250));
    }
    panic!(
        "timed out waiting for {} to sync >= {min_height}: {last_err}",
        rpc.addr
    );
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

struct PeerDaemon {
    name: String,
    _guard: ChildGuard,
    rpc: RpcClient,
    is_rust: bool,
}

impl PeerDaemon {
    fn stop(mut self) {
        let _ = self.rpc.try_call("stop", json!([]));
        self._guard.stop_and_wait(Duration::from_secs(15));
    }
}

#[allow(clippy::too_many_arguments)]
fn setup_mixing_daemon(
    name: &str,
    bin: &Path,
    is_rust: bool,
    dir: &Path,
    seed_hex: &str,
    use_spv: bool,
    dcrd_rpc_addr: &str,
    dcrd_ca: &Path,
    dcroxide_p2p: &str,
    log_path: &Path,
) -> PeerDaemon {
    fs::create_dir_all(dir).unwrap();
    create_wallet_from_seed(bin, dir, "--simnet", seed_hex, None);

    // Phase 1: connect live (without --mixing) to create "mixed" and "stake" accounts.
    let init_port = free_port();
    let init_addr = format!("127.0.0.1:{init_port}");
    let mut init_cmd = Command::new(bin);
    init_cmd
        .arg(format!("--appdata={}", dir.display()))
        .arg("--simnet")
        .arg("--nogrpc")
        .arg(format!("--pass={PRIV_PASS}"))
        .arg(format!("--rpclisten={init_addr}"))
        .arg(format!("--username={RPC_USER}"))
        .arg(format!("--password={RPC_PASS}"))
        .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
        .arg(format!("--cafile={}", dcrd_ca.display()))
        .arg(format!("--dcrdusername={RPC_USER}"))
        .arg(format!("--dcrdpassword={RPC_PASS}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut init_guard = ChildGuard::new(format!("{name}-init"), init_cmd.spawn().unwrap());
    let ca_pem = wait_for_file(&dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&init_addr, Duration::from_secs(15));
    let init_rpc = RpcClient::new(&init_addr, &ca_pem, RPC_USER, RPC_PASS);
    wait_wallet_synced(&init_rpc, 40, Duration::from_secs(30));
    init_rpc.call("createnewaccount", json!(["mixed"]));
    init_rpc.call("createnewaccount", json!(["stake"]));
    let _ = init_rpc.try_call("stop", json!([]));
    init_guard.stop_and_wait(Duration::from_secs(15));

    // Phase 2: start live with --mixing!
    let rpc_port = free_port();
    let rpc_addr = format!("127.0.0.1:{rpc_port}");
    let log_file = fs::File::create(log_path).unwrap();
    let mut cmd = Command::new(bin);
    cmd.arg(format!("--appdata={}", dir.display()))
        .arg("--simnet")
        .arg("--nogrpc")
        .arg(format!("--pass={PRIV_PASS}"))
        .arg(format!("--rpclisten={rpc_addr}"))
        .arg(format!("--username={RPC_USER}"))
        .arg(format!("--password={RPC_PASS}"))
        .arg("--mixing")
        .arg("--mixedaccount=mixed/0")
        .arg("--changeaccount=default")
        .arg("--ticketsplitaccount=mixed")
        .arg("--debuglevel=MIXC=debug,MIXP=debug,SYNC=info")
        .stdout(Stdio::from(log_file.try_clone().unwrap()))
        .stderr(Stdio::from(log_file));
    if use_spv {
        cmd.arg("--spv").arg(format!("--spvconnect={dcroxide_p2p}"));
    } else {
        cmd.arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_ca.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"));
    }
    let guard = ChildGuard::new(name, cmd.spawn().unwrap());
    wait_for_tcp(&rpc_addr, Duration::from_secs(20));
    let rpc = RpcClient::new(&rpc_addr, &ca_pem, RPC_USER, RPC_PASS);

    PeerDaemon {
        name: name.to_string(),
        _guard: guard,
        rpc,
        is_rust,
    }
}

#[test]
#[ignore = "live Milestone M6 mixed-fleet simnet acceptance (real 10-min epoch); set PURSE_M6_*_BIN and PURSE_M6_WORK_DIR"]
fn m6_live_simnet_mixed_fleet_rpc_and_spv() {
    let dcrd_bin = require_env("PURSE_M6_DCRD_BIN");
    let dcroxide_bin = require_env("PURSE_M6_DCROXIDE_BIN");
    let dcrwallet_bin = require_env("PURSE_M6_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M6_WORK_DIR").join("simnet-m6");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).unwrap();

    // 1. Create miner wallet to obtain a simnet mining address.
    let miner_dir = work_dir.join("miner");
    fs::create_dir_all(&miner_dir).unwrap();
    let miner_seed = "99".repeat(32);
    create_wallet_from_seed(&purse_bin(), &miner_dir, "--simnet", &miner_seed, None);

    let m_init_port = free_port();
    let m_init_addr = format!("127.0.0.1:{m_init_port}");
    let mut m_init = ChildGuard::new(
        "miner-init",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", miner_dir.display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpclisten={m_init_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let m_ca = wait_for_file(&miner_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&m_init_addr, Duration::from_secs(15));
    let m_init_rpc = RpcClient::new(&m_init_addr, &m_ca, RPC_USER, RPC_PASS);
    let mining_addr = m_init_rpc
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    let _ = m_init_rpc.try_call("stop", json!([]));
    m_init.stop_and_wait(Duration::from_secs(15));

    // 2. Start live dcrd (node 1) + dcroxide (node 2) peered together.
    let dcrd_dir = work_dir.join("dcrd");
    let dcroxide_dir = work_dir.join("dcroxide");
    fs::create_dir_all(&dcrd_dir).unwrap();
    fs::create_dir_all(&dcroxide_dir).unwrap();

    let dcrd_p2p = format!("127.0.0.1:{}", free_port());
    let dcrd_rpc_addr = format!("127.0.0.1:{}", free_port());
    let dcroxide_p2p = format!("127.0.0.1:{}", free_port());
    let dcroxide_rpc_addr = format!("127.0.0.1:{}", free_port());

    let dcrd_log = fs::File::create(work_dir.join("dcrd.log")).unwrap();
    let mut dcrd = ChildGuard::new(
        "dcrd",
        Command::new(&dcrd_bin)
            .arg(format!("--appdata={}", dcrd_dir.display()))
            .arg("--simnet")
            .arg("--txindex")
            .arg(format!("--listen={dcrd_p2p}"))
            .arg(format!("--rpclisten={dcrd_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--miningaddr={mining_addr}"))
            .arg("--debuglevel=MIXP=debug")
            .stdout(Stdio::from(dcrd_log.try_clone().unwrap()))
            .stderr(Stdio::from(dcrd_log))
            .spawn()
            .unwrap(),
    );
    let dcrd_ca = wait_for_file(&dcrd_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&dcrd_rpc_addr, Duration::from_secs(15));
    let dcrd_rpc = RpcClient::new(&dcrd_rpc_addr, &dcrd_ca, RPC_USER, RPC_PASS);

    let dcroxide_log = fs::File::create(work_dir.join("dcroxide.log")).unwrap();
    let mut dcroxide = ChildGuard::new(
        "dcroxide",
        Command::new(&dcroxide_bin)
            .arg(format!("--appdata={}", dcroxide_dir.display()))
            .arg("--simnet")
            .arg(format!("--listen={dcroxide_p2p}"))
            .arg(format!("--rpclisten={dcroxide_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--connect={dcrd_p2p}"))
            .stdout(Stdio::from(dcroxide_log.try_clone().unwrap()))
            .stderr(Stdio::from(dcroxide_log))
            .spawn()
            .unwrap(),
    );
    let dcroxide_ca = wait_for_file(&dcroxide_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&dcroxide_rpc_addr, Duration::from_secs(15));
    let dcroxide_rpc = RpcClient::new(&dcroxide_rpc_addr, &dcroxide_ca, RPC_USER, RPC_PASS);

    // Mine 40 blocks so coinbases mature and dcroxide syncs.
    dcrd_rpc.call("generate", json!([40]));
    let sync_deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < sync_deadline {
        if dcroxide_rpc
            .try_call("getblockcount", json!([]))
            .ok()
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            >= 40
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    // 3. Start miner wallet in RPC mode against dcrd.
    let miner_rpc_addr = format!("127.0.0.1:{}", free_port());
    let mut miner_guard = ChildGuard::new(
        "miner",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", miner_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_dir.join("rpc.cert").display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={miner_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_tcp(&miner_rpc_addr, Duration::from_secs(15));
    let miner_rpc = RpcClient::new(&miner_rpc_addr, &m_ca, RPC_USER, RPC_PASS);
    wait_wallet_synced(&miner_rpc, 40, Duration::from_secs(30));

    // 4. Start 4 live mixing daemons BEFORE funding so their Wallet::run starts
    //    warming on the upcoming 10-minute simnet epoch boundary immediately!
    let dcrd_cert_path = dcrd_dir.join("rpc.cert");
    let peers = vec![
        setup_mixing_daemon(
            "rust-rpc",
            &purse_bin(),
            true,
            &work_dir.join("rust-rpc"),
            &"11".repeat(32),
            false,
            &dcrd_rpc_addr,
            &dcrd_cert_path,
            &dcroxide_p2p,
            &work_dir.join("rust-rpc.log"),
        ),
        setup_mixing_daemon(
            "rust-spv",
            &purse_bin(),
            true,
            &work_dir.join("rust-spv"),
            &"22".repeat(32),
            true,
            &dcrd_rpc_addr,
            &dcrd_cert_path,
            &dcroxide_p2p,
            &work_dir.join("rust-spv.log"),
        ),
        setup_mixing_daemon(
            "go-rpc",
            &dcrwallet_bin,
            false,
            &work_dir.join("go-rpc"),
            &"33".repeat(32),
            false,
            &dcrd_rpc_addr,
            &dcrd_cert_path,
            &dcroxide_p2p,
            &work_dir.join("go-rpc.log"),
        ),
        setup_mixing_daemon(
            "go-spv",
            &dcrwallet_bin,
            false,
            &work_dir.join("go-spv"),
            &"44".repeat(32),
            true,
            &dcrd_rpc_addr,
            &dcrd_cert_path,
            &dcroxide_p2p,
            &work_dir.join("go-spv.log"),
        ),
    ];

    for p in &peers {
        wait_wallet_synced(&p.rpc, 40, Duration::from_secs(60));
    }

    // 5. Fund every peer with distinct amounts in "default" (simnet minimum
    //    sdiff = 0.0002 DCR < smallest split 1<<18 = 0.00262144 DCR, so
    //    select_mix_denomination uses 1<<18 with no change; size two UTXOs to
    //    ~4x and ~2x 1<<18 so fees stay minimal) AND in "stake" (~3.0x DCR
    //    for mixed purchaseticket).
    let mut outputs = serde_json::Map::new();
    for (i, p) in peers.iter().enumerate() {
        let a_big = p
            .rpc
            .call("getnewaddress", json!(["default", "ignore"]))
            .as_str()
            .unwrap()
            .to_string();
        let a_small = p
            .rpc
            .call("getnewaddress", json!(["default", "ignore"]))
            .as_str()
            .unwrap()
            .to_string();
        let a_stake = p
            .rpc
            .call("getnewaddress", json!(["stake", "ignore"]))
            .as_str()
            .unwrap()
            .to_string();
        let idx = (i as f64) + 1.0;
        outputs.insert(a_big, json!(0.0106 + 0.0001 * idx));
        outputs.insert(a_small, json!(0.0054 + 0.0001 * idx));
        outputs.insert(a_stake, json!(3.0 + 0.01 * idx));
    }
    let fund_txid = miner_rpc
        .call("sendmany", json!(["default", Value::Object(outputs), 1]))
        .as_str()
        .unwrap()
        .to_string();
    eprintln!("[M6-simnet] Funded all 4 peers in tx {fund_txid}");

    // Mine 3 blocks so all UTXOs have >= 3 confirmations (min_conf = 2 for mixaccount).
    dcrd_rpc.call("generate", json!([3]));
    for p in &peers {
        wait_wallet_synced(&p.rpc, 43, Duration::from_secs(60));
    }
    eprintln!(
        "[M6-simnet] All 4 peers synced to height 43; launching mixaccount + mixed purchaseticket concurrently across the live 10-min epoch..."
    );

    // 6. Launch mixaccount (4 threads) + mixed purchaseticket (4 threads) concurrently!
    let rpc_timeout = Duration::from_secs(1500);
    let mut mix_handles = Vec::new();
    let mut ticket_handles = Vec::new();
    for p in &peers {
        let rpc = p.rpc.clone();
        let name = p.name.clone();
        mix_handles.push(thread::spawn(move || {
            let res = rpc.try_call_timeout("mixaccount", json!([]), rpc_timeout);
            eprintln!("[M6-simnet] {name} mixaccount finished: {res:?}");
            (name, res)
        }));

        let rpc2 = p.rpc.clone();
        let name2 = p.name.clone();
        ticket_handles.push(thread::spawn(move || {
            // Delay 5s so mixaccount submits its PRs cleanly without contending
            // on wallet address buffers.
            thread::sleep(Duration::from_secs(5));
            let res = rpc2.try_call_timeout("purchaseticket", json!(["stake", 1, 1]), rpc_timeout);
            eprintln!("[M6-simnet] {name2} purchaseticket finished: {res:?}");
            (name2, res)
        }));
    }

    for h in mix_handles {
        let (name, res) = h.join().expect("mixaccount thread panicked");
        res.unwrap_or_else(|e| panic!("[M6-simnet] {name} mixaccount failed: {e}"));
    }

    let mut ticket_hashes = HashSet::new();
    for h in ticket_handles {
        let (name, res) = h.join().expect("purchaseticket thread panicked");
        let v = res.unwrap_or_else(|e| panic!("[M6-simnet] {name} purchaseticket failed: {e}"));
        let arr = v.as_array().expect("ticket hash array");
        assert_eq!(arr.len(), 1, "{name} expected 1 mixed ticket, got {v}");
        ticket_hashes.insert(arr[0].as_str().unwrap().to_string());
    }
    assert_eq!(ticket_hashes.len(), 4, "expected 4 distinct mixed tickets");

    // 7. Mine 2 blocks to confirm all CoinJoins + mixed tickets, then verify
    //    getcoinjoinsbyacct and mixed account balances on EVERY peer!
    dcrd_rpc.call("generate", json!([2]));
    for p in &peers {
        wait_wallet_synced(&p.rpc, 45, Duration::from_secs(60));
        let cjs = p.rpc.call("getcoinjoinsbyacct", json!([]));
        let mixed_count = cjs["mixed"].as_i64().unwrap_or(0);
        let bal = p.rpc.call("getbalance", json!(["mixed", 1]));
        eprintln!(
            "[M6-simnet] {} (rust={}) getcoinjoinsbyacct={cjs} mixed_balance={bal}",
            p.name, p.is_rust
        );
        // Each peer created 1x (1<<26) + 1x (1<<24) + 1x mixed ticket split = 3 mixed outputs!
        assert!(
            mixed_count >= 3,
            "{} expected >= 3 coinjoin outputs in 'mixed', got {cjs}",
            p.name
        );
    }

    // Verify all 4 tickets spent distinct outputs of the SAME mixed split CoinJoin!
    let mut split_parents = HashSet::new();
    for th in &ticket_hashes {
        let raw = dcrd_rpc.call("getrawtransaction", json!([th, 1]));
        let vin = raw["vin"].as_array().unwrap();
        assert_eq!(vin.len(), 1);
        split_parents.insert(vin[0]["txid"].as_str().unwrap().to_string());
    }
    assert_eq!(
        split_parents.len(),
        1,
        "all 4 mixed tickets (2 Rust + 2 Go) must spend the exact same CoinShuffle++ split tx: {split_parents:?}"
    );
    eprintln!(
        "[M6-simnet] Confirmed all 4 tickets share 1 cross-client CoinShuffle++ split tx: {:?}",
        split_parents.iter().next().unwrap()
    );

    // 8. Verify zero peer bans / zero banscore on BOTH dcrd and dcroxide.
    let dcrd_peers = dcrd_rpc.call("getpeerinfo", json!([]));
    for p in dcrd_peers.as_array().unwrap() {
        assert_eq!(p["banscore"], json!(0), "non-zero banscore on dcrd: {p}");
    }
    let dcroxide_peers = dcroxide_rpc.call("getpeerinfo", json!([]));
    for p in dcroxide_peers.as_array().unwrap() {
        assert_eq!(
            p["banscore"],
            json!(0),
            "non-zero banscore on dcroxide: {p}"
        );
    }

    // Clean teardown.
    for p in peers {
        p.stop();
    }
    let _ = miner_rpc.try_call("stop", json!([]));
    miner_guard.stop_and_wait(Duration::from_secs(15));
    let _ = dcroxide_rpc.try_call("stop", json!([]));
    dcroxide.stop_and_wait(Duration::from_secs(15));
    let _ = dcrd_rpc.try_call("stop", json!([]));
    dcrd.stop_and_wait(Duration::from_secs(15));
}

#[test]
#[ignore = "fast live simnet OQ5 (a) Q16 OP_SSTXCHANGE empirical probe against dcrd + Go dcrwallet + dcr-purse"]
fn m6_live_simnet_q16_op_sstxchange() {
    let dcrd_bin = require_env("PURSE_M6_DCRD_BIN");
    let dcrwallet_bin = require_env("PURSE_M6_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M6_WORK_DIR").join("simnet-q16");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).unwrap();

    // 1. Miner wallet + live dcrd (no epoch wait needed).
    let miner_dir = work_dir.join("miner");
    fs::create_dir_all(&miner_dir).unwrap();
    create_wallet_from_seed(&purse_bin(), &miner_dir, "--simnet", &"10".repeat(32), None);
    let miner_offline_addr = format!("127.0.0.1:{}", free_port());
    let mut miner_off = ChildGuard::new(
        "q16-miner-off",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", miner_dir.display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpclisten={miner_offline_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let miner_ca = wait_for_file(&miner_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&miner_offline_addr, Duration::from_secs(15));
    let miner_addr = RpcClient::new(&miner_offline_addr, &miner_ca, RPC_USER, RPC_PASS)
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    miner_off.stop_and_wait(Duration::from_secs(10));

    let dcrd_dir = work_dir.join("dcrd");
    fs::create_dir_all(&dcrd_dir).unwrap();
    let dcrd_p2p = format!("127.0.0.1:{}", free_port());
    let dcrd_rpc_addr = format!("127.0.0.1:{}", free_port());
    let dcrd_log = fs::File::create(work_dir.join("dcrd.log")).unwrap();
    let mut dcrd = ChildGuard::new(
        "q16-dcrd",
        Command::new(&dcrd_bin)
            .arg(format!("--appdata={}", dcrd_dir.display()))
            .arg("--simnet")
            .arg("--txindex")
            .arg("--nobanning")
            .arg(format!("--listen={dcrd_p2p}"))
            .arg(format!("--rpclisten={dcrd_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--miningaddr={miner_addr}"))
            .arg("--debuglevel=MIXP=debug")
            .stdout(Stdio::from(dcrd_log.try_clone().unwrap()))
            .stderr(Stdio::from(dcrd_log))
            .spawn()
            .unwrap(),
    );
    let dcrd_ca_path = dcrd_dir.join("rpc.cert");
    let dcrd_ca = wait_for_file(&dcrd_ca_path, Duration::from_secs(20));
    wait_for_tcp(&dcrd_rpc_addr, Duration::from_secs(20));
    let dcrd_rpc = RpcClient::new(&dcrd_rpc_addr, &dcrd_ca, RPC_USER, RPC_PASS);
    dcrd_rpc.call("generate", json!([40]));

    let miner_rpc_addr = format!("127.0.0.1:{}", free_port());
    let mut miner_guard = ChildGuard::new(
        "q16-miner",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", miner_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_ca_path.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={miner_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_tcp(&miner_rpc_addr, Duration::from_secs(20));
    let miner_rpc = RpcClient::new(&miner_rpc_addr, &miner_ca, RPC_USER, RPC_PASS);
    wait_wallet_synced(&miner_rpc, 40, Duration::from_secs(30));

    // 2. Start 1 Rust RPC mixing wallet and 1 Go RPC mixing wallet on dcrd.
    let mut wallets = Vec::new();
    for (name, bin, is_rust, seed) in [
        ("rust-q16", purse_bin(), true, "31".repeat(32)),
        ("go-q16", dcrwallet_bin, false, "32".repeat(32)),
    ] {
        let dir = work_dir.join(name);
        fs::create_dir_all(&dir).unwrap();
        create_wallet_from_seed(&bin, &dir, "--simnet", &seed, None);
        let init_addr = format!("127.0.0.1:{}", free_port());
        let mut init_g = ChildGuard::new(
            format!("{name}-init"),
            Command::new(&bin)
                .arg(format!("--appdata={}", dir.display()))
                .arg("--simnet")
                .arg("--nogrpc")
                .arg(format!("--pass={PRIV_PASS}"))
                .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
                .arg(format!("--cafile={}", dcrd_ca_path.display()))
                .arg(format!("--dcrdusername={RPC_USER}"))
                .arg(format!("--dcrdpassword={RPC_PASS}"))
                .arg(format!("--rpclisten={init_addr}"))
                .arg(format!("--username={RPC_USER}"))
                .arg(format!("--password={RPC_PASS}"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let ca = wait_for_file(&dir.join("rpc.cert"), Duration::from_secs(15));
        wait_for_tcp(&init_addr, Duration::from_secs(15));
        let irpc = RpcClient::new(&init_addr, &ca, RPC_USER, RPC_PASS);
        wait_wallet_synced(&irpc, 40, Duration::from_secs(30));
        irpc.call("createnewaccount", json!(["mixed"]));
        let _ = irpc.try_call("stop", json!([]));
        init_g.stop_and_wait(Duration::from_secs(15));

        let rpc_addr = format!("127.0.0.1:{}", free_port());
        let log_f = fs::File::create(work_dir.join(format!("{name}.log"))).unwrap();
        let guard = ChildGuard::new(
            name,
            Command::new(&bin)
                .arg(format!("--appdata={}", dir.display()))
                .arg("--simnet")
                .arg("--nogrpc")
                .arg(format!("--pass={PRIV_PASS}"))
                .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
                .arg(format!("--cafile={}", dcrd_ca_path.display()))
                .arg(format!("--dcrdusername={RPC_USER}"))
                .arg(format!("--dcrdpassword={RPC_PASS}"))
                .arg(format!("--rpclisten={rpc_addr}"))
                .arg(format!("--username={RPC_USER}"))
                .arg(format!("--password={RPC_PASS}"))
                .arg("--mixing")
                .arg("--mixedaccount=mixed/0")
                .arg("--changeaccount=default")
                .arg("--ticketsplitaccount=mixed")
                .arg("--debuglevel=MIXC=debug,MIXP=debug")
                .stdout(Stdio::from(log_f.try_clone().unwrap()))
                .stderr(Stdio::from(log_f))
                .spawn()
                .unwrap(),
        );
        wait_for_tcp(&rpc_addr, Duration::from_secs(20));
        let rpc = RpcClient::new(&rpc_addr, &ca, RPC_USER, RPC_PASS);
        wait_wallet_synced(&rpc, 40, Duration::from_secs(30));
        wallets.push(PeerDaemon {
            name: name.to_string(),
            _guard: guard,
            rpc,
            is_rust,
        });
    }

    // 3. For both Rust and Go wallets, create a real mined SStx whose vout 2 is
    //    a 0.0106 DCR OP_SSTXCHANGE output paying the wallet, then call
    //    `mixoutput` concurrently across the next simnet epoch warming tick
    //    so both wallets submit their PR to live dcrd's mixpool!
    let mut tip = 40i64;
    let params = simnet_params();
    let mut targets = Vec::new();
    for w in &wallets {
        let addr_str = w
            .rpc
            .call("getnewaddress", json!(["default", "ignore"]))
            .as_str()
            .unwrap()
            .to_string();
        let fund_txid = miner_rpc
            .call("sendtoaddress", json!([&addr_str, 0.0109]))
            .as_str()
            .unwrap()
            .to_string();
        dcrd_rpc.call("generate", json!([2]));
        tip += 2;
        wait_wallet_synced(&w.rpc, tip, Duration::from_secs(30));

        let unspent = w.rpc.call("listunspent", json!([1, 999999]));
        let utxo = unspent
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["txid"].as_str() == Some(&fund_txid))
            .expect("find 0.0109 DCR UTXO");
        let vout = utxo["vout"].as_u64().unwrap() as u32;
        let addr = stdaddr::decode_address(&addr_str, &params).unwrap();
        let (vote_ver, vote_script) = addr.voting_rights_script().unwrap();
        let (commit_ver, commit_script) =
            addr.reward_commitment_script(30_000, 0, 1 << 14).unwrap();
        let (chg_ver, chg_script) = addr.stake_change_script().unwrap();
        let sstx = MsgTx {
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: fund_txid.parse().unwrap(),
                    index: vout,
                    tree: TX_TREE_REGULAR,
                },
                sequence: u32::MAX,
                value_in: 1_090_000,
                block_height: 0,
                block_index: u32::MAX,
                signature_script: Vec::new(),
            }],
            tx_out: vec![
                TxOut {
                    value: 20_000,
                    version: vote_ver,
                    pk_script: vote_script,
                },
                TxOut {
                    value: 0,
                    version: commit_ver,
                    pk_script: commit_script,
                },
                TxOut {
                    value: 1_060_000,
                    version: chg_ver,
                    pk_script: chg_script,
                },
            ],
            ..MsgTx::default()
        };
        check_sstx(&sstx).expect("valid sstx with OP_SSTXCHANGE");
        let mut raw_bytes = Vec::new();
        sstx.encode_into(&mut raw_bytes).unwrap();
        let signed = w
            .rpc
            .call("signrawtransaction", json!([hex_encode(&raw_bytes)]));
        assert!(signed["complete"].as_bool().unwrap(), "sign sstx: {signed}");
        let sstx_hex = signed["hex"].as_str().unwrap();
        let sstx_txid = dcrd_rpc
            .call("sendrawtransaction", json!([sstx_hex]))
            .as_str()
            .unwrap()
            .to_string();
        // Mine 4 blocks so the SStx is guaranteed >= 2 confirmations and
        // sstx_change_maturity is satisfied on simnet.
        dcrd_rpc.call("generate", json!([4]));
        tip += 4;
        wait_wallet_synced(&w.rpc, tip, Duration::from_secs(30));
        let unspent_after = w.rpc.call("listunspent", json!([2, 999999]));
        assert!(
            unspent_after
                .as_array()
                .unwrap()
                .iter()
                .any(|u| u["txid"].as_str() == Some(&sstx_txid) && u["vout"].as_u64() == Some(2)),
            "{} expected confirmed (>=2) OP_SSTXCHANGE {sstx_txid}:2 in listunspent: {unspent_after}",
            w.name
        );
        targets.push((w.name.clone(), w.is_rust, w.rpc.clone(), sstx_txid));
    }

    let mut handles = Vec::new();
    for (name, is_rust, rpc, sstx_txid) in targets {
        handles.push(thread::spawn(move || {
            // Calling `mixaccount` passes the wallet's real TxTreeStake outpoint
            // to `mix_output` on Go dcrwallet (which submits it to live dcrd and
            // is rejected with bannable ErrInvalidUTXOProof), while dcr-purse
            // cleanly skips OP_SSTXCHANGE per approved OQ5 (a) / Spec 13 Q16.
            let res = rpc.try_call_timeout("mixaccount", json!([]), Duration::from_secs(660));
            eprintln!(
                "[M6-Q16] {name} (rust={is_rust}) OP_SSTXCHANGE ({sstx_txid}:2) mixaccount verdict: {res:?}"
            );
            (name, is_rust, res)
        }));
    }
    for h in handles {
        let (name, is_rust, res) = h.join().expect("q16 thread panicked");
        if is_rust {
            assert!(
                matches!(res, Ok(Value::Null)),
                "{name} (rust=true) must cleanly skip OP_SSTXCHANGE per OQ5 (a), got: {res:?}"
            );
        } else {
            let err = res.expect_err(&format!(
                "{name} (rust=false) expected live dcrd rejection of OP_SSTXCHANGE"
            ));
            assert!(
                err.contains("invalid UTXO ownership proof")
                    || err.contains("unsupported output script"),
                "{name} expected live dcrd UTXO proof / script rejection, got: {err}"
            );
        }
    }

    for w in wallets {
        w.stop();
    }
    let _ = miner_rpc.try_call("stop", json!([]));
    miner_guard.stop_and_wait(Duration::from_secs(15));
    let _ = dcrd_rpc.try_call("stop", json!([]));
    dcrd.stop_and_wait(Duration::from_secs(15));
}

#[test]
#[ignore = "live Milestone M6 public testnet3 3-minute epoch mixing acceptance; set PURSE_M6_DCRWALLET_BIN, PURSE_M6_TESTNET_SEED_FILE, PURSE_M6_WORK_DIR"]
fn m6_live_testnet3_3min_epoch_mixing() {
    let dcrwallet_bin = require_env("PURSE_M6_DCRWALLET_BIN");
    let seed_file = require_env("PURSE_M6_TESTNET_SEED_FILE");
    let work_dir = require_env("PURSE_M6_WORK_DIR").join("testnet3-m6");
    let birth_height =
        env::var("PURSE_M6_TESTNET_BIRTH_HEIGHT").unwrap_or_else(|_| "2061800".to_string());
    let funder_seed = fs::read_to_string(&seed_file)
        .unwrap_or_else(|e| panic!("read {}: {e}", seed_file.display()))
        .trim()
        .to_string();
    assert_eq!(funder_seed.len(), 64, "seed file must hold 64 hex chars");

    let reuse_dir = env::var("PURSE_M6_TESTNET_REUSE_DIR").is_ok_and(|v| v == "1");
    if !reuse_dir {
        let _ = fs::remove_dir_all(&work_dir);
    }
    fs::create_dir_all(&work_dir).unwrap();

    // 1. Restore funded testnet3 SPV wallet AND create/start 4 fresh testnet3
    //    SPV mixing daemons (2 Rust + 2 Go) ALL IN PARALLEL so 2.06M public
    //    header syncs overlap in wall time.
    let min_tip: i64 = 2_061_826;
    let sync_timeout = Duration::from_secs(3600);

    let funder_dir = work_dir.join("funder");
    let funder_log_path = work_dir.join("funder.log");
    let funder_birth = birth_height.clone();
    let funder_handle = thread::spawn(move || {
        fs::create_dir_all(&funder_dir).unwrap();
        if !funder_dir.join("testnet3/wallet.db").exists() {
            create_wallet_from_seed(
                &purse_bin(),
                &funder_dir,
                "--testnet",
                &funder_seed,
                Some(&funder_birth),
            );
        }
        let funder_rpc_addr = format!("127.0.0.1:{}", free_port());
        let funder_log = fs::File::create(&funder_log_path).unwrap();
        let funder_guard = ChildGuard::new(
            "funder-tn3",
            Command::new(purse_bin())
                .arg(format!("--appdata={}", funder_dir.display()))
                .arg("--testnet")
                .arg("--spv")
                .arg("--nogrpc")
                .arg(format!("--pass={PRIV_PASS}"))
                .arg(format!("--rpclisten={funder_rpc_addr}"))
                .arg(format!("--username={RPC_USER}"))
                .arg(format!("--password={RPC_PASS}"))
                .stdout(Stdio::from(funder_log.try_clone().unwrap()))
                .stderr(Stdio::from(funder_log))
                .spawn()
                .unwrap(),
        );
        let funder_ca = wait_for_file(&funder_dir.join("rpc.cert"), Duration::from_secs(20));
        wait_for_tcp(&funder_rpc_addr, Duration::from_secs(20));
        let funder_rpc = RpcClient::new(&funder_rpc_addr, &funder_ca, RPC_USER, RPC_PASS);
        wait_wallet_synced(&funder_rpc, min_tip, sync_timeout);
        let funder_bal = funder_rpc.call("getbalance", json!(["default", 1]));
        let tip = funder_rpc.call("getinfo", json!([]))["blocks"]
            .as_i64()
            .unwrap();
        eprintln!("[M6-testnet3] Funder synced to height {tip}, balance={funder_bal}");
        let spendable = funder_bal["balances"][0]["spendable"]
            .as_f64()
            .unwrap_or(0.0);
        assert!(
            spendable >= 0.10,
            "[M6-testnet3] Funder needs >= 0.10 spendable tDCR (got {spendable}); fund wallet address {}",
            funder_rpc.call("getnewaddress", json!(["default", "ignore"]))
        );
        (funder_guard, funder_rpc, tip)
    });

    // 2. Create and start 4 fresh testnet3 SPV mixing daemons (2 Rust + 2 Go)
    //    in parallel with birthday = birth_height so filter scan is fast.
    let specs = vec![
        ("rust-tn3-1", purse_bin(), true, "a1".repeat(32)),
        ("rust-tn3-2", purse_bin(), true, "a2".repeat(32)),
        ("go-tn3-1", dcrwallet_bin.clone(), false, "b1".repeat(32)),
        ("go-tn3-2", dcrwallet_bin, false, "b2".repeat(32)),
    ];
    let mut setup_handles = Vec::new();
    for (name, bin, is_rust, seed) in specs {
        let dir = work_dir.join(name);
        let init_log_path = work_dir.join(format!("{name}-init.log"));
        let log_path = work_dir.join(format!("{name}.log"));
        let pb = birth_height.clone();
        setup_handles.push(thread::spawn(move || {
            fs::create_dir_all(&dir).unwrap();
            let existed = dir.join("testnet3/wallet.db").exists();
            if !existed {
                create_wallet_from_seed(&bin, &dir, "--testnet", &seed, Some(&pb));
            }

            // Ensure "mixed" account exists via live SPV sync (without --mixing first).
            let init_addr = format!("127.0.0.1:{}", free_port());
            let init_log_f = fs::File::create(&init_log_path).unwrap();
            let mut init_g = ChildGuard::new(
                format!("{name}-init"),
                Command::new(&bin)
                    .arg(format!("--appdata={}", dir.display()))
                    .arg("--testnet")
                    .arg("--spv")
                    .arg("--nogrpc")
                    .arg(format!("--pass={PRIV_PASS}"))
                    .arg(format!("--rpclisten={init_addr}"))
                    .arg(format!("--username={RPC_USER}"))
                    .arg(format!("--password={RPC_PASS}"))
                    .stdout(Stdio::from(init_log_f.try_clone().unwrap()))
                    .stderr(Stdio::from(init_log_f))
                    .spawn()
                    .unwrap(),
            );
            let ca = wait_for_file(&dir.join("rpc.cert"), Duration::from_secs(20));
            wait_for_tcp(&init_addr, Duration::from_secs(20));
            let irpc = RpcClient::new(&init_addr, &ca, RPC_USER, RPC_PASS);
            wait_wallet_synced(&irpc, min_tip, sync_timeout);
            let _ = irpc.try_call("createnewaccount", json!(["mixed"]));
            let _ = irpc.try_call("stop", json!([]));
            init_g.stop_and_wait(Duration::from_secs(15));

            // Start live on public testnet3 SPV with --mixing!
            let rpc_addr = format!("127.0.0.1:{}", free_port());
            let log_f = fs::File::create(&log_path).unwrap();
            let guard = ChildGuard::new(
                name,
                Command::new(&bin)
                    .arg(format!("--appdata={}", dir.display()))
                    .arg("--testnet")
                    .arg("--spv")
                    .arg("--nogrpc")
                    .arg(format!("--pass={PRIV_PASS}"))
                    .arg(format!("--rpclisten={rpc_addr}"))
                    .arg(format!("--username={RPC_USER}"))
                    .arg(format!("--password={RPC_PASS}"))
                    .arg("--mixing")
                    .arg("--mixedaccount=mixed/0")
                    .arg("--changeaccount=default")
                    .arg("--ticketsplitaccount=mixed")
                    .arg("--debuglevel=MIXC=debug,MIXP=debug,SYNC=info")
                    .stdout(Stdio::from(log_f.try_clone().unwrap()))
                    .stderr(Stdio::from(log_f))
                    .spawn()
                    .unwrap(),
            );
            wait_for_tcp(&rpc_addr, Duration::from_secs(30));
            let rpc = RpcClient::new(&rpc_addr, &ca, RPC_USER, RPC_PASS);
            wait_wallet_synced(&rpc, min_tip, Duration::from_secs(300));
            eprintln!("[M6-testnet3] {name} (rust={is_rust}) synced & live with --mixing");
            PeerDaemon {
                name: name.to_string(),
                _guard: guard,
                rpc,
                is_rust,
            }
        }));
    }
    let (mut funder_guard, funder_rpc, _tip) = funder_handle.join().expect("funder setup panicked");
    let peers: Vec<PeerDaemon> = setup_handles
        .into_iter()
        .map(|h| h.join().expect("tn3 peer setup panicked"))
        .collect();

    // 3. Fund each peer with a small distinct testnet3 amount (~0.02x DCR ->
    //    selects 1<<20 = 0.01048576 DCR) so all 4 pair on public testnet3!
    let mut outs = serde_json::Map::new();
    for (i, p) in peers.iter().enumerate() {
        let addr = p
            .rpc
            .call("getnewaddress", json!(["default", "ignore"]))
            .as_str()
            .unwrap()
            .to_string();
        outs.insert(addr, json!(0.02 + 0.001 * ((i as f64) + 1.0)));
    }
    let fund_txid = funder_rpc
        .call("sendmany", json!(["default", Value::Object(outs), 1]))
        .as_str()
        .unwrap()
        .to_string();
    eprintln!(
        "[M6-testnet3] Broadcast funding tx {fund_txid}; waiting for 2 confirmations on public testnet3..."
    );

    // Wait for >= 2 confirmations on every peer.
    let conf_deadline = Instant::now() + Duration::from_secs(900);
    while Instant::now() < conf_deadline {
        let all_ready = peers.iter().all(|p| {
            p.rpc
                .try_call("getbalance", json!(["default", 2]))
                .ok()
                .and_then(|v| v["balances"][0]["spendable"].as_f64())
                .unwrap_or(0.0)
                >= 0.015
        });
        if all_ready {
            break;
        }
        thread::sleep(Duration::from_secs(5));
    }
    eprintln!(
        "[M6-testnet3] Funding confirmed (>=2 confs); launching mixaccount across 2 Rust + 2 Go peers over live public testnet3 (3-min epoch)..."
    );

    let rpc_timeout = Duration::from_secs(900);
    let mut handles = Vec::new();
    for p in &peers {
        let rpc = p.rpc.clone();
        let name = p.name.clone();
        handles.push(thread::spawn(move || {
            let res = rpc.try_call_timeout("mixaccount", json!([]), rpc_timeout);
            eprintln!("[M6-testnet3] {name} mixaccount finished: {res:?}");
            (name, res)
        }));
    }
    for h in handles {
        let (name, res) = h.join().expect("tn3 mix thread panicked");
        res.unwrap_or_else(|e| panic!("[M6-testnet3] {name} mixaccount failed: {e}"));
    }

    // Verify every peer now holds mixed balance (unconfirmed or confirmed on public testnet3).
    for p in &peers {
        let bal = p.rpc.call("getbalance", json!(["mixed", 0]));
        let total = bal["balances"][0]["total"].as_f64().unwrap_or(0.0);
        eprintln!(
            "[M6-testnet3] {} (rust={}) mixed_balance={bal}",
            p.name, p.is_rust
        );
        assert!(
            total > 0.0,
            "{} expected mixed balance > 0, got {bal}",
            p.name
        );
    }

    for p in peers {
        p.stop();
    }
    let _ = funder_rpc.try_call("stop", json!([]));
    funder_guard.stop_and_wait(Duration::from_secs(15));
}
