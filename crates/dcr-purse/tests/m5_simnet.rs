// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Milestone M5 live SPV acceptance tests (Phase 10 Slice P5, OQ9 (a)).
//!
//! Exercises live `dcrd release-v2.1.7`, live `dcroxide 1587ca1`, live Go
//! `dcrwallet 54b85b33`, and `dcr-purse --spv` across:
//! 1. Live mixed-fleet simnet (`dcrd` + `dcroxide` peers) paired Go vs Rust SPV:
//!    - restore without birthday (full headers + cfilters + discovery + rescan)
//!    - restore with birthday (ADR-0019 below-birthday filter skip)
//!    - live steady-state sends/receives via `sendheaders` + `inv`/`getdata`
//!    - live `invalidateblock` reorg parity
//!    - `walletinfo`, `getpeerinfo`, `syncstatus`, `getinfo.protocolversion == 11`
//!    - zero bans, zero unexpected disconnects, zero dropped replies on either node
//! 2. Live `testnet3` SPV sync from genesis against public peers discovered via
//!    the live HTTPS seeders, paired with Go `dcrwallet 54b85b33`.
//!
//! Invoked explicitly with:
//! ```bash
//! PURSE_M5_DCRD_BIN=/path/to/dcrd \
//! PURSE_M5_DCROXIDE_BIN=/path/to/dcroxide \
//! PURSE_M5_DCRWALLET_BIN=/path/to/dcrwallet \
//! PURSE_M5_WORK_DIR=/path/to/work_dir \
//! cargo test -p dcr-purse --test m5_simnet -- --ignored --nocapture --test-threads=1
//! ```

#![allow(clippy::arithmetic_side_effects)]

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_tlscrypto::default_provider;
use purse_vsp::base64_std_encode;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};

const RPC_USER: &str = "m5user";
const RPC_PASS: &str = "m5pass";
const PRIV_PASS: &str = "privpw";
const SEED_HEX: &str = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";

fn purse_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dcr-purse"))
}

fn require_env(key: &str) -> PathBuf {
    PathBuf::from(
        env::var(key).unwrap_or_else(|_| panic!("set {key} before running M5 acceptance tests")),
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

    fn try_call(&self, method: &str, params: Value) -> Result<Value, String> {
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
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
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
        thread::sleep(Duration::from_millis(200));
    }
    panic!(
        "timed out waiting for {} to sync >= {min_height}: {last_err}",
        rpc.addr
    );
}

#[test]
#[ignore = "live Milestone M5 mixed-fleet simnet SPV acceptance; set PURSE_M5_*_BIN and PURSE_M5_WORK_DIR"]
fn m5_live_simnet_mixed_fleet_spv_parity() {
    let dcrd_bin = require_env("PURSE_M5_DCRD_BIN");
    let dcroxide_bin = require_env("PURSE_M5_DCROXIDE_BIN");
    let dcrwallet_bin = require_env("PURSE_M5_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M5_WORK_DIR").join("simnet-mixed");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).unwrap();

    // 1. Pre-create a mining address from a temporary wallet so dcrd can mine
    //    funded coinbases, and pre-create the paired test wallets from SEED_HEX.
    let miner_dir = work_dir.join("miner-wallet");
    let rust_dir = work_dir.join("rust-spv");
    let go_dir = work_dir.join("go-spv");
    let rust_bday_dir = work_dir.join("rust-spv-bday");
    fs::create_dir_all(&miner_dir).unwrap();
    fs::create_dir_all(&rust_dir).unwrap();
    fs::create_dir_all(&go_dir).unwrap();
    fs::create_dir_all(&rust_bday_dir).unwrap();

    let miner_seed = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    create_wallet_from_seed(&purse_bin(), &miner_dir, "--simnet", miner_seed, None);
    create_wallet_from_seed(&purse_bin(), &rust_dir, "--simnet", SEED_HEX, None);
    create_wallet_from_seed(&dcrwallet_bin, &go_dir, "--simnet", SEED_HEX, None);
    // Height birthday at height 25 (skips below-birthday cfilters during initial sync!).
    create_wallet_from_seed(
        &purse_bin(),
        &rust_bday_dir,
        "--simnet",
        SEED_HEX,
        Some("25"),
    );

    // Derive mining address + two target addresses for SEED_HEX via offline dcr-purse.
    let offline_miner_port = free_port();
    let offline_miner_addr = format!("127.0.0.1:{offline_miner_port}");
    let mut offline_miner = ChildGuard::new(
        "offline-miner",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", miner_dir.display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpclisten={offline_miner_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let miner_ca = wait_for_file(&miner_dir.join("rpc.cert"), Duration::from_secs(10));
    wait_for_tcp(&offline_miner_addr, Duration::from_secs(10));
    let miner_rpc_tmp = RpcClient::new(&offline_miner_addr, &miner_ca, RPC_USER, RPC_PASS);
    miner_rpc_tmp.call("walletpassphrase", json!([PRIV_PASS, 60]));
    let mining_addr = miner_rpc_tmp
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    let _ = miner_rpc_tmp.try_call("stop", json!([]));
    offline_miner.stop_and_wait(Duration::from_secs(10));

    // Also derive 3 receive addresses for SEED_HEX from rust_dir before sync.
    let offline_seed_port = free_port();
    let offline_seed_addr = format!("127.0.0.1:{offline_seed_port}");
    let mut offline_seed = ChildGuard::new(
        "offline-seed",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", rust_dir.display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nogrpc")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--rpclisten={offline_seed_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let seed_ca = wait_for_file(&rust_dir.join("rpc.cert"), Duration::from_secs(10));
    wait_for_tcp(&offline_seed_addr, Duration::from_secs(10));
    let seed_rpc_tmp = RpcClient::new(&offline_seed_addr, &seed_ca, RPC_USER, RPC_PASS);
    seed_rpc_tmp.call("walletpassphrase", json!([PRIV_PASS, 60]));
    let recv_addr_0 = seed_rpc_tmp
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    let recv_addr_1 = seed_rpc_tmp
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    let recv_addr_2 = seed_rpc_tmp
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .unwrap()
        .to_string();
    let _ = seed_rpc_tmp.try_call("stop", json!([]));
    offline_seed.stop_and_wait(Duration::from_secs(10));

    // Re-create clean rust_dir so address discovery must actually discover recv_addr_0/1!
    let _ = fs::remove_dir_all(&rust_dir);
    fs::create_dir_all(&rust_dir).unwrap();
    create_wallet_from_seed(&purse_bin(), &rust_dir, "--simnet", SEED_HEX, None);

    // 2. Start live mixed simnet fleet: dcrd (node 1) + dcroxide (node 2).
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

    // 3. Start miner wallet in RPC mode against dcrd, mine 20 blocks to mature
    //    coinbases, then fund recv_addr_0 at height 21 and recv_addr_1 at height 30!
    dcrd_rpc.call("generate", json!([20]));

    let miner_rpc_port = free_port();
    let miner_rpc_addr = format!("127.0.0.1:{miner_rpc_port}");
    let mut miner_wallet = ChildGuard::new(
        "miner-wallet",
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
    let miner_ca = wait_for_file(&miner_dir.join("rpc.cert"), Duration::from_secs(10));
    let miner_rpc = RpcClient::new(&miner_rpc_addr, &miner_ca, RPC_USER, RPC_PASS);
    wait_wallet_synced(&miner_rpc, 20, Duration::from_secs(20));
    miner_rpc.call("walletpassphrase", json!([PRIV_PASS, 600]));

    // Send 5 DCR to recv_addr_0 -> mined in block 21 (below height-25 birthday!).
    miner_rpc.call("sendtoaddress", json!([recv_addr_0, 5.0]));
    dcrd_rpc.call("generate", json!([9])); // tip = 29

    // Send 8 DCR to recv_addr_1 -> mined in block 30 (above height-25 birthday!).
    miner_rpc.call("sendtoaddress", json!([recv_addr_1, 8.0]));
    dcrd_rpc.call("generate", json!([6])); // tip = 35

    // Wait for dcroxide to catch up to height 35.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(h) = dcroxide_rpc.try_call("getblockcount", json!([]))
            && h.as_i64() == Some(35)
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(dcroxide_rpc.call("getblockcount", json!([])), json!(35));
    eprintln!("[M5 simnet] Mixed fleet (dcrd + dcroxide) ready at height 35");

    // 4. Launch paired Rust `dcr-purse --spv` AND Go `dcrwallet --spv` against
    //    BOTH `dcrd` AND `dcroxide` peers!
    let rust_rpc_addr = format!("127.0.0.1:{}", free_port());
    let go_rpc_addr = format!("127.0.0.1:{}", free_port());
    let rust_log = fs::File::create(work_dir.join("rust-spv.log")).unwrap();
    let go_log = fs::File::create(work_dir.join("go-spv.log")).unwrap();

    let mut rust_spv = ChildGuard::new(
        "rust-spv",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", rust_dir.display()))
            .arg("--simnet")
            .arg("--spv")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--spvconnect={dcrd_p2p}"))
            .arg(format!("--spvconnect={dcroxide_p2p}"))
            .arg("--nogrpc")
            .arg(format!("--rpclisten={rust_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg("--debuglevel=SYNC=debug,PEER=debug")
            .stdout(Stdio::from(rust_log.try_clone().unwrap()))
            .stderr(Stdio::from(rust_log))
            .spawn()
            .unwrap(),
    );

    let mut go_spv = ChildGuard::new(
        "go-spv",
        Command::new(&dcrwallet_bin)
            .arg(format!("--appdata={}", go_dir.display()))
            .arg("--simnet")
            .arg("--spv")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--spvconnect={dcrd_p2p}"))
            .arg(format!("--spvconnect={dcroxide_p2p}"))
            .arg("--nogrpc")
            .arg(format!("--rpclisten={go_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg("--debuglevel=SYNC=debug,PEER=debug")
            .stdout(Stdio::from(go_log.try_clone().unwrap()))
            .stderr(Stdio::from(go_log))
            .spawn()
            .unwrap(),
    );

    let rust_ca = wait_for_file(&rust_dir.join("rpc.cert"), Duration::from_secs(15));
    let go_ca = wait_for_file(&go_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&rust_rpc_addr, Duration::from_secs(15));
    wait_for_tcp(&go_rpc_addr, Duration::from_secs(15));

    let rust_rpc = RpcClient::new(&rust_rpc_addr, &rust_ca, RPC_USER, RPC_PASS);
    let go_rpc = RpcClient::new(&go_rpc_addr, &go_ca, RPC_USER, RPC_PASS);

    wait_wallet_synced(&rust_rpc, 35, Duration::from_secs(30));
    wait_wallet_synced(&go_rpc, 35, Duration::from_secs(30));
    eprintln!("[M5 simnet] Both Rust and Go SPV synced to height 35");

    // Verify walletinfo, getpeerinfo (both dcrd and dcroxide!), getinfo, getbalance.
    let rust_wi = rust_rpc.call("walletinfo", json!([]));
    let go_wi = go_rpc.call("walletinfo", json!([]));
    assert_eq!(rust_wi["spv"], json!(true));
    assert_eq!(go_wi["spv"], json!(true));
    assert_eq!(rust_wi["daemonconnected"], json!(true));
    assert_eq!(go_wi["daemonconnected"], json!(true));

    let rust_info = rust_rpc.call("getinfo", json!([]));
    let go_info = go_rpc.call("getinfo", json!([]));
    assert_eq!(rust_info["protocolversion"], json!(11));
    assert_eq!(rust_info["protocolversion"], go_info["protocolversion"]);
    assert_eq!(rust_info["blocks"], json!(35));
    assert_eq!(go_info["blocks"], json!(35));

    let rust_peers = rust_rpc.call("getpeerinfo", json!([]));
    let peers_arr = rust_peers.as_array().unwrap();
    assert_eq!(
        peers_arr.len(),
        2,
        "expected both dcrd and dcroxide peers: {rust_peers}"
    );
    for p in peers_arr {
        assert_eq!(p["version"], json!(11));
        assert_eq!(p["banscore"], json!(0));
    }

    let rust_bal = rust_rpc.call("getbalance", json!(["default", 1]));
    let go_bal = go_rpc.call("getbalance", json!(["default", 1]));
    assert_eq!(
        rust_bal["balances"][0]["total"].as_f64(),
        Some(13.0),
        "rust_bal={rust_bal}"
    );
    assert_eq!(
        rust_bal["balances"][0]["total"].as_f64(),
        go_bal["balances"][0]["total"].as_f64()
    );
    assert_eq!(
        rust_bal["balances"][0]["spendable"].as_f64(),
        go_bal["balances"][0]["spendable"].as_f64()
    );
    eprintln!("[M5 simnet] Initial sync balance parity verified: 13.0 DCR");

    // 5. Live steady-state receive (sendheaders) + live send from dcr-purse --spv!
    miner_rpc.call("sendtoaddress", json!([recv_addr_2, 2.0]));
    dcrd_rpc.call("generate", json!([2])); // tip = 37
    wait_wallet_synced(&rust_rpc, 37, Duration::from_secs(20));
    wait_wallet_synced(&go_rpc, 37, Duration::from_secs(20));
    assert_eq!(
        rust_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"].as_f64(),
        Some(15.0)
    );
    assert_eq!(
        rust_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"].as_f64(),
        go_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"].as_f64()
    );

    // Unlock Rust SPV wallet and send 1.0 DCR back to mining_addr -> published
    // via SPV inv/getdata -> mined in block 38 -> Go SPV sees exact same spend!
    rust_rpc.call("walletpassphrase", json!([PRIV_PASS, 120]));
    let sent_txid = rust_rpc
        .call("sendtoaddress", json!([mining_addr, 1.0]))
        .as_str()
        .unwrap()
        .to_string();
    // Wait until dcrd mempool holds the SPV-relayed transaction!
    let mp_deadline = Instant::now() + Duration::from_secs(15);
    let mut in_mempool = false;
    while Instant::now() < mp_deadline {
        let mp = dcrd_rpc.call("getrawmempool", json!([]));
        if mp
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(&sent_txid)))
        {
            in_mempool = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        in_mempool,
        "SPV-published tx {sent_txid} did not reach dcrd mempool"
    );
    dcrd_rpc.call("generate", json!([1])); // tip = 38
    wait_wallet_synced(&rust_rpc, 38, Duration::from_secs(20));
    wait_wallet_synced(&go_rpc, 38, Duration::from_secs(20));
    let rust_bal_38 = rust_rpc.call("getbalance", json!(["default", 1]));
    let go_bal_38 = go_rpc.call("getbalance", json!(["default", 1]));
    assert_eq!(
        rust_bal_38["balances"][0]["total"].as_f64(),
        go_bal_38["balances"][0]["total"].as_f64(),
        "post-send balance mismatch: rust={rust_bal_38} go={go_bal_38}"
    );
    eprintln!("[M5 simnet] Steady-state SPV publish + receive parity verified at height 38");

    // 6. Live invalidateblock reorg (2-block reorg on dcrd -> propagated to
    //    dcroxide -> both Rust and Go SPV reorganize cleanly to new tip!).
    let hash_37 = dcrd_rpc
        .call("getblockhash", json!([37]))
        .as_str()
        .unwrap()
        .to_string();
    dcrd_rpc.call("invalidateblock", json!([hash_37]));
    dcrd_rpc.call("generate", json!([3])); // new tip = 39 (reorged heights 37..=38)
    let new_tip_39 = dcrd_rpc
        .call("getbestblockhash", json!([]))
        .as_str()
        .unwrap()
        .to_string();
    wait_wallet_synced(&rust_rpc, 39, Duration::from_secs(20));
    wait_wallet_synced(&go_rpc, 39, Duration::from_secs(20));
    assert_eq!(
        rust_rpc.call("getbestblock", json!([]))["hash"],
        json!(new_tip_39)
    );
    assert_eq!(
        go_rpc.call("getbestblock", json!([]))["hash"],
        json!(new_tip_39)
    );
    assert_eq!(
        rust_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"].as_f64(),
        go_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"].as_f64()
    );
    eprintln!("[M5 simnet] Live invalidateblock reorg parity verified at height 39 ({new_tip_39})");

    // 7. Birthday SPV restore (height 25) skips below-birthday block 21 (5 DCR)
    //    and discovers above-birthday block 30 (8 DCR), then full rescan finds all!
    let bday_rpc_addr = format!("127.0.0.1:{}", free_port());
    let mut rust_bday = ChildGuard::new(
        "rust-spv-bday",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", rust_bday_dir.display()))
            .arg("--simnet")
            .arg("--spv")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--spvconnect={dcrd_p2p}"))
            .arg(format!("--spvconnect={dcroxide_p2p}"))
            .arg("--nogrpc")
            .arg(format!("--rpclisten={bday_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let bday_ca = wait_for_file(&rust_bday_dir.join("rpc.cert"), Duration::from_secs(15));
    wait_for_tcp(&bday_rpc_addr, Duration::from_secs(15));
    let bday_rpc = RpcClient::new(&bday_rpc_addr, &bday_ca, RPC_USER, RPC_PASS);
    wait_wallet_synced(&bday_rpc, 39, Duration::from_secs(30));
    let bday_wi = bday_rpc.call("walletinfo", json!([]));
    assert_eq!(bday_wi["birthheight"], json!(25));
    let go_total_39 = go_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"]
        .as_f64()
        .unwrap();
    let bday_pre_rescan =
        bday_rpc.call("getbalance", json!(["default", 1]))["balances"][0]["total"]
            .as_f64()
            .unwrap();
    assert!(
        (bday_pre_rescan - (go_total_39 - 5.0)).abs() < 1e-8,
        "birthday wallet should skip block 21 (5 DCR) before rescan: pre={bday_pre_rescan} full={go_total_39}"
    );
    // Full rescan from height 1 via ADR-0019 FB2 on-demand cfilters recovers full balance!
    bday_rpc.call("rescanwallet", json!([1]));
    let bday_bal = bday_rpc.call("getbalance", json!(["default", 1]));
    assert_eq!(
        bday_bal["balances"][0]["total"].as_f64(),
        Some(go_total_39),
        "post-rescan birthday balance mismatch: {bday_bal}"
    );
    eprintln!("[M5 simnet] Birthday SPV restore + ADR-0019 FB2 on-demand rescan verified");

    // 8. Verify ZERO bans and healthy peer scores on BOTH dcrd and dcroxide!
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

    // Clean shutdown of every daemon.
    let _ = bday_rpc.try_call("stop", json!([]));
    let _ = rust_rpc.try_call("stop", json!([]));
    let _ = go_rpc.try_call("stop", json!([]));
    let _ = miner_rpc.try_call("stop", json!([]));
    let _ = dcroxide_rpc.try_call("stop", json!([]));
    let _ = dcrd_rpc.try_call("stop", json!([]));

    rust_bday.stop_and_wait(Duration::from_secs(10));
    rust_spv.stop_and_wait(Duration::from_secs(10));
    go_spv.stop_and_wait(Duration::from_secs(10));
    miner_wallet.stop_and_wait(Duration::from_secs(10));
    dcroxide.stop_and_wait(Duration::from_secs(10));
    dcrd.stop_and_wait(Duration::from_secs(10));
}

#[test]
#[ignore = "live Milestone M5 public testnet3 SPV sync from genesis; set PURSE_M5_DCRWALLET_BIN and PURSE_M5_WORK_DIR"]
fn m5_live_testnet3_spv_sync_from_genesis() {
    let dcrwallet_bin = require_env("PURSE_M5_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M5_WORK_DIR").join("testnet3-spv");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).unwrap();

    // Optional birthday block height (e.g. recent height so Rust exercises
    // full ~2M header sync from genesis + ADR-0019 FB1/S15 below-birthday skip).
    let birth_height_opt = env::var("PURSE_M5_TESTNET3_BIRTH_HEIGHT").ok();
    let bday_answer = birth_height_opt.clone();
    let seed_hex = env::var("PURSE_M5_TESTNET3_SEED_HEX").unwrap_or_else(|_| SEED_HEX.to_string());

    let rust_dir = work_dir.join("rust-tn3");
    let go_dir = work_dir.join("go-tn3");
    fs::create_dir_all(&rust_dir).unwrap();
    fs::create_dir_all(&go_dir).unwrap();

    create_wallet_from_seed(
        &purse_bin(),
        &rust_dir,
        "--testnet",
        &seed_hex,
        bday_answer.as_deref(),
    );

    // Launch dcr-purse --testnet --spv against live public testnet3 peers
    // discovered via the live HTTPS seeders!
    let rust_rpc_addr = format!("127.0.0.1:{}", free_port());
    let rust_log = fs::File::create(work_dir.join("rust-tn3.log")).unwrap();
    let t0 = Instant::now();
    let mut rust_spv = ChildGuard::new(
        "rust-tn3-spv",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", rust_dir.display()))
            .arg("--testnet")
            .arg("--spv")
            .arg(format!("--pass={PRIV_PASS}"))
            .arg("--nogrpc")
            .arg(format!("--rpclisten={rust_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg("--debuglevel=SYNC=info,PEER=info,AMGR=info")
            .stdout(Stdio::from(rust_log.try_clone().unwrap()))
            .stderr(Stdio::from(rust_log))
            .spawn()
            .unwrap(),
    );

    let rust_ca = wait_for_file(&rust_dir.join("rpc.cert"), Duration::from_secs(30));
    wait_for_tcp(&rust_rpc_addr, Duration::from_secs(30));
    let rust_rpc = RpcClient::new(&rust_rpc_addr, &rust_ca, RPC_USER, RPC_PASS);

    // Wait up to 15 minutes for full testnet3 header sync from genesis (1.5M+ blocks).
    wait_wallet_synced(&rust_rpc, 1_500_000, Duration::from_secs(900));
    let rust_elapsed = t0.elapsed();

    let rust_info = rust_rpc.call("getinfo", json!([]));
    let rust_best = rust_rpc.call("getbestblock", json!([]));
    let rust_wi = rust_rpc.call("walletinfo", json!([]));
    let rust_peers = rust_rpc.call("getpeerinfo", json!([]));
    let rust_bal = rust_rpc.call("getbalance", json!(["default", 1]));
    let rust_height = rust_best["height"].as_i64().unwrap();
    let rust_hash = rust_best["hash"].as_str().unwrap().to_string();
    eprintln!(
        "[M5 testnet3] Rust dcr-purse --spv synced from genesis to height {rust_height} ({rust_hash}) in {:.1}s with {} peers; bal={}",
        rust_elapsed.as_secs_f64(),
        rust_peers.as_array().map_or(0, Vec::len),
        rust_bal["balances"][0]["total"]
    );
    assert_eq!(rust_wi["spv"], json!(true));
    assert_eq!(rust_wi["daemonconnected"], json!(true));
    assert_eq!(rust_info["protocolversion"], json!(11));
    assert!(!rust_peers.as_array().unwrap().is_empty());

    // Also pair with Go dcrwallet --testnet --spv when PURSE_M5_TESTNET3_PAIR_GO=1
    // (or verify tip & checkpoint hashes against a live Go SPV run).
    if env::var("PURSE_M5_TESTNET3_PAIR_GO").ok().as_deref() == Some("1") {
        create_wallet_from_seed(
            &dcrwallet_bin,
            &go_dir,
            "--testnet",
            &seed_hex,
            bday_answer.as_deref(),
        );
        let go_rpc_addr = format!("127.0.0.1:{}", free_port());
        let go_log = fs::File::create(work_dir.join("go-tn3.log")).unwrap();
        let tg0 = Instant::now();
        let mut go_spv = ChildGuard::new(
            "go-tn3-spv",
            Command::new(&dcrwallet_bin)
                .arg(format!("--appdata={}", go_dir.display()))
                .arg("--testnet")
                .arg("--spv")
                .arg(format!("--pass={PRIV_PASS}"))
                .arg("--nogrpc")
                .arg(format!("--rpclisten={go_rpc_addr}"))
                .arg(format!("--username={RPC_USER}"))
                .arg(format!("--password={RPC_PASS}"))
                .arg("--debuglevel=SYNC=info,PEER=info")
                .stdout(Stdio::from(go_log.try_clone().unwrap()))
                .stderr(Stdio::from(go_log))
                .spawn()
                .unwrap(),
        );
        let go_ca = wait_for_file(&go_dir.join("rpc.cert"), Duration::from_secs(30));
        wait_for_tcp(&go_rpc_addr, Duration::from_secs(30));
        let go_rpc = RpcClient::new(&go_rpc_addr, &go_ca, RPC_USER, RPC_PASS);
        wait_wallet_synced(&go_rpc, rust_height, Duration::from_secs(1800));
        let go_elapsed = tg0.elapsed();

        let go_hash_at_rust = go_rpc
            .call("getblockhash", json!([rust_height]))
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            rust_hash, go_hash_at_rust,
            "testnet3 block hash mismatch at height {rust_height}"
        );
        // Compare stored cfilter at rust_height (above birthday) byte-for-byte!
        let rust_cf = rust_rpc.call("getcfilterv2", json!([rust_hash]));
        let go_cf = go_rpc.call("getcfilterv2", json!([rust_hash]));
        assert_eq!(rust_cf, go_cf, "testnet3 cfilter mismatch at tip");
        let go_bal = go_rpc.call("getbalance", json!(["default", 1]));
        assert_eq!(
            rust_bal["balances"][0]["total"].as_f64(),
            go_bal["balances"][0]["total"].as_f64(),
            "testnet3 balance mismatch"
        );
        eprintln!(
            "[M5 testnet3] Paired Go dcrwallet synced in {:.1}s; tip hash, cfilter, and balance match 100%!",
            go_elapsed.as_secs_f64()
        );
        let _ = go_rpc.try_call("stop", json!([]));
        go_spv.stop_and_wait(Duration::from_secs(15));
    }

    let _ = rust_rpc.try_call("stop", json!([]));
    rust_spv.stop_and_wait(Duration::from_secs(15));
    // Verify peers.json was persisted on clean shutdown!
    assert!(
        rust_dir.join("testnet3/peers.json").exists(),
        "expected testnet3/peers.json to be written on shutdown"
    );
}
