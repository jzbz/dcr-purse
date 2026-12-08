// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Milestone M4 live simnet acceptance tests (Phase 9 Slice P6, OQ10 (a)).
//!
//! Exercises live `dcrd release-v2.1.7`, live `vspd release-v1.5.0`, live Go
//! `dcrwallet 54b85b33`, and `dcr-purse` across:
//! 1. Solo and real-`vspd` ticket purchases, VSP vote-choice propagation, and
//!    `--vsp.sync` restart recovery.
//! 2. Live simnet voting on every block called for across an agenda vote
//!    (`maxtreasuryspend=yes`) and a `tspend` vote, verifying 100% byte-equal
//!    signed vote transactions between `dcr-purse` and Go `dcrwallet 54b85b33`
//!    given identical seed, keys, preferences, and blocks.
//! 3. Scripted VSP request-sequence parity against Go `dcrwallet`, including
//!    fee expiry (`ErrFeeExpired`) recovery and `--vsp.sync` restart recovery.
//!
//! Invoked explicitly with:
//! ```bash
//! PURSE_M4_DCRD_BIN=/path/to/dcrd \
//! PURSE_M4_VSPD_BIN=/path/to/vspd \
//! PURSE_M4_VSPADMIN_BIN=/path/to/vspadmin \
//! PURSE_M4_DCRWALLET_BIN=/path/to/dcrwallet \
//! PURSE_M4_WORK_DIR=/path/to/work_dir \
//! cargo test -p dcr-purse --test m4_simnet -- --ignored --nocapture --test-threads=1
//! ```

#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_stake::{is_ssgen, ssgen_block_voted_on, ssgen_vote_bits};
use dcroxide_wire::{Cursor, MsgTx};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_vsp::mock::{MockResponse, MockVspServer};
use purse_vsp::{ErrorCode, base64_std_encode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};

const RPC_USER: &str = "m4user";
const RPC_PASS: &str = "m4pass";
const PRIV_PASS: &str = "privpw";
const SIMNET_PI_WIF: &str = "PsUUktzTqNKDRudiz3F4Chh5CKqqmp5W3ckRDhwECbwrSuWZ9m5fk";
const SIMNET_PI_PUBKEY: &str = "02a36b785d584555696b69d1b2bbeff4010332b301e3edd316d79438554cacb3e7";

fn purse_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dcr-purse"))
}

fn require_env(key: &str) -> PathBuf {
    PathBuf::from(
        env::var(key).unwrap_or_else(|_| panic!("set {key} before running M4 acceptance tests")),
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
struct PinnedSelfSignedVerifier {
    expected_der: Vec<u8>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected_der.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

fn build_tls_client_config(ca_pem: &[u8]) -> Arc<ClientConfig> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(ca_pem)
        .collect::<Result<Vec<_>, _>>()
        .expect("parse server cert");
    assert!(!certs.is_empty(), "expected at least one server cert");
    let provider = Arc::new(dcroxide_tlscrypto::default_provider());
    let verifier = Arc::new(PinnedSelfSignedVerifier {
        expected_der: certs[0].as_ref().to_vec(),
        algs: provider.signature_verification_algorithms,
    });
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth(),
    )
}

fn read_http_response<R: Read>(stream: &mut R) -> (u16, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    loop {
        let n = stream.read(&mut tmp).expect("read HTTP");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            break;
        }
    }
    let header_end = header_end.expect("HTTP header terminator");
    let header_str = String::from_utf8_lossy(&buf[..header_end]);
    let status: u16 = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let content_len: Option<usize> = header_str.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse().ok())
            .flatten()
    });
    let is_chunked = header_str.lines().any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });

    let mut body = buf[header_end..].to_vec();
    if let Some(cl) = content_len {
        while body.len() < cl {
            let n = stream.read(&mut tmp).expect("read HTTP body");
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(cl);
    } else if is_chunked {
        while !body.ends_with(b"0\r\n\r\n") {
            let n = stream.read(&mut tmp).expect("read chunked HTTP body");
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body = decode_chunked(&body);
    } else {
        let _ = stream.read_to_end(&mut body);
    }
    (status, body)
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let Some(rel) = raw[i..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let line = std::str::from_utf8(&raw[i..i + rel]).unwrap_or("");
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        i += rel + 2;
        if size == 0 {
            break;
        }
        let end = (i + size).min(raw.len());
        out.extend_from_slice(&raw[i..end]);
        i = (end + 2).min(raw.len());
    }
    out
}

fn http_get_json(addr: &str, path: &str) -> Value {
    let mut stream = TcpStream::connect(addr).expect("connect HTTP");
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("set read timeout");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write HTTP GET");
    let (status, body) = read_http_response(&mut stream);
    assert_eq!(
        status,
        200,
        "GET {path} returned {status}: {}",
        String::from_utf8_lossy(&body)
    );
    serde_json::from_slice(&body).expect("parse GET JSON")
}

#[derive(Clone)]
struct RpcClient {
    addr: String,
    ca_pem: Option<Vec<u8>>,
    user: String,
    pass: String,
}

impl RpcClient {
    fn plain(addr: impl Into<String>) -> Self {
        Self {
            addr: addr.into(),
            ca_pem: None,
            user: RPC_USER.to_string(),
            pass: RPC_PASS.to_string(),
        }
    }

    fn tls(addr: impl Into<String>, ca_pem: Vec<u8>) -> Self {
        Self {
            addr: addr.into(),
            ca_pem: Some(ca_pem),
            user: RPC_USER.to_string(),
            pass: RPC_PASS.to_string(),
        }
    }

    fn call_raw(&self, method: &str, params: Value) -> Value {
        let body = json!({
            "jsonrpc": "1.0",
            "id": 1,
            "method": method,
            "params": params,
        })
        .to_string();
        let auth = base64_std_encode(format!("{}:{}", self.user, self.pass).as_bytes());
        let req = format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.addr,
            body.len()
        );
        let (_status, resp_bytes) = if let Some(ref ca) = self.ca_pem {
            let cfg = build_tls_client_config(ca);
            let tcp = TcpStream::connect(&self.addr).expect("connect TLS RPC");
            tcp.set_read_timeout(Some(Duration::from_secs(90)))
                .expect("read timeout");
            let server_name = ServerName::try_from("127.0.0.1").expect("server name");
            let conn = ClientConnection::new(cfg, server_name).expect("tls conn");
            let mut tls = StreamOwned::new(conn, tcp);
            tls.write_all(req.as_bytes()).expect("write TLS RPC");
            tls.flush().expect("flush TLS RPC");
            read_http_response(&mut tls)
        } else {
            let mut tcp = TcpStream::connect(&self.addr).expect("connect plain RPC");
            tcp.set_read_timeout(Some(Duration::from_secs(90)))
                .expect("read timeout");
            tcp.write_all(req.as_bytes()).expect("write plain RPC");
            tcp.flush().expect("flush plain RPC");
            read_http_response(&mut tcp)
        };
        serde_json::from_slice(&resp_bytes).unwrap_or_else(|e| {
            panic!(
                "JSON-RPC {method} parse error {e}; raw={}",
                String::from_utf8_lossy(&resp_bytes)
            )
        })
    }

    fn call(&self, method: &str, params: Value) -> Value {
        let resp = self.call_raw(method, params);
        assert!(
            resp["error"].is_null(),
            "RPC {method} failed on {}: {resp}",
            self.addr
        );
        resp["result"].clone()
    }

    fn wait_ready(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if TcpStream::connect(&self.addr).is_ok() {
                let try_call = std::panic::catch_unwind(|| self.call_raw("getinfo", json!([])));
                if let Ok(v) = try_call
                    && v["error"].is_null()
                    && v["result"].is_object()
                {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("timed out waiting for RPC readiness at {}", self.addr);
    }

    fn wait_best_block(&self, min_height: i64, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let try_call = std::panic::catch_unwind(|| self.call_raw("getbestblock", json!([])));
            if let Ok(v) = try_call
                && v["error"].is_null()
                && v["result"]["height"].as_i64().unwrap_or(-1) >= min_height
            {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "timed out waiting for {} to reach height {min_height}",
            self.addr
        );
    }
}

fn create_purse_wallet(appdata: &Path, seed_hex: &str) {
    fs::create_dir_all(appdata).expect("create appdata");
    let mut c = Command::new(purse_bin())
        .arg(format!("--appdata={}", appdata.display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse --create");
    {
        let mut stdin = c.stdin.take().expect("stdin");
        writeln!(stdin, "{PRIV_PASS}").unwrap();
        writeln!(stdin, "{PRIV_PASS}").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "yes").unwrap();
        writeln!(stdin, "{seed_hex}").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "no").unwrap();
    }
    let out = c.wait_with_output().expect("wait dcr-purse --create");
    assert!(
        out.status.success(),
        "dcr-purse --create failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn create_go_wallet(dcrwallet_bin: &Path, appdata: &Path, seed_hex: &str) {
    fs::create_dir_all(appdata).expect("create go appdata");
    let mut c = Command::new(dcrwallet_bin)
        .arg(format!("--appdata={}", appdata.display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcrwallet --create");
    {
        let mut stdin = c.stdin.take().expect("stdin");
        writeln!(stdin, "{PRIV_PASS}").unwrap();
        writeln!(stdin, "{PRIV_PASS}").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "yes").unwrap();
        writeln!(stdin, "{seed_hex}").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "no").unwrap();
    }
    let out = c.wait_with_output().expect("wait dcrwallet --create");
    assert!(
        out.status.success(),
        "dcrwallet --create failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Derives account 0 external address 0 for a simnet BIP32 seed using
/// `purse-hdkeychain` + `dcroxide_txscript` via a quick offline `dcr-purse`
/// boot (so `--miningaddr` matches `getnewaddress` deterministically).
fn derive_simnet_first_addr(appdata: &Path) -> String {
    let port = free_port();
    let rpc_addr = format!("127.0.0.1:{port}");
    let mut guard = ChildGuard::new(
        "dcr-purse-addr",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", appdata.display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nofilelogging")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg(format!("--rpclisten={rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn offline dcr-purse"),
    );
    wait_for_tcp(&rpc_addr, Duration::from_secs(10));
    let client = RpcClient::plain(&rpc_addr);
    client.wait_ready(Duration::from_secs(10));
    let addr = client
        .call("getnewaddress", json!(["default", "ignore"]))
        .as_str()
        .expect("address string")
        .to_string();
    let _ = client.call_raw("stop", json!([]));
    guard.stop_and_wait(Duration::from_secs(10));
    addr
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0, "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex byte"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Mines `count` blocks on `dcrd`, waiting for at least 3 mempool votes
/// (consensus majority; allows 1–2 offline tickets during `--vsp.sync` tests)
/// before each block once tip height >= 143 (`StakeValidationHeight - 1`).
fn mine_voting_blocks(dcrd_rpc: &RpcClient, count: usize) {
    for _ in 0..count {
        let best = dcrd_rpc.call("getbestblock", json!([]));
        let height = best["height"].as_i64().unwrap_or(0);
        if height >= 143 {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let votes = dcrd_rpc
                    .call("getrawmempool", json!([false, "votes"]))
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0);
                if votes >= 5 {
                    break;
                }
                if votes >= 3 {
                    // Brief grace window so any 4th/5th online voter finishes too.
                    thread::sleep(Duration::from_millis(250));
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for >= 3 votes at height {height} (got {votes})"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
        dcrd_rpc.call("generate", json!([1]));
    }
}

/// Boots a background simnet voter (`dcr-purse --enablevoting`) that buys
/// enough solo tickets and advances `dcrd` to `target_height` (>= 145) so
/// `StakePoolTicketFee` is non-zero and blocks past SVH 144 mine smoothly even
/// when the subject wallet stops and restarts.
fn boot_simnet_chain_voter(
    work_dir: &Path,
    voter_dir: &Path,
    dcrd_rpc_addr: &str,
    dcrd_cert_path: Option<&Path>,
    dcrd_rpc: &RpcClient,
    ticket_rounds: usize,
    target_height: i64,
) -> (ChildGuard, RpcClient) {
    let voter_rpc_port = free_port();
    let voter_rpc_addr = format!("127.0.0.1:{voter_rpc_port}");
    let log_f = fs::File::create(work_dir.join("chain-voter.log")).unwrap();
    let err_f = log_f.try_clone().unwrap();
    let mut cmd = Command::new(purse_bin());
    cmd.arg(format!("--appdata={}", voter_dir.display()))
        .arg("--simnet")
        .arg("--enablevoting")
        .arg("--nogrpc")
        .arg("--noservertls")
        .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
        .arg(format!("--dcrdusername={RPC_USER}"))
        .arg(format!("--dcrdpassword={RPC_PASS}"))
        .arg(format!("--rpclisten={voter_rpc_addr}"))
        .arg(format!("--username={RPC_USER}"))
        .arg(format!("--password={RPC_PASS}"))
        .arg(format!("--pass={PRIV_PASS}"))
        .stdout(Stdio::from(log_f))
        .stderr(Stdio::from(err_f));
    if let Some(ca) = dcrd_cert_path {
        cmd.arg(format!("--cafile={}", ca.display()));
    } else {
        cmd.arg("--noclienttls");
    }
    let guard = ChildGuard::new("chain-voter", cmd.spawn().expect("spawn chain voter"));
    let rpc = RpcClient::plain(&voter_rpc_addr);
    rpc.wait_ready(Duration::from_secs(15));

    // Confirm rpc-sync-loop is live-connected (height 1 arrives via blockconnected)
    // before mining coinbases so FB1 birthday filtering never skips initial blocks.
    dcrd_rpc.call("generate", json!([1]));
    rpc.wait_best_block(1, Duration::from_secs(15));
    dcrd_rpc.call("generate", json!([30]));
    rpc.wait_best_block(31, Duration::from_secs(15));
    for r in 0..ticket_rounds {
        rpc.call("purchaseticket", json!(["default", 1, 5]));
        dcrd_rpc.call("generate", json!([1]));
        rpc.wait_best_block(32 + r as i64, Duration::from_secs(15));
    }
    let cur = 31 + ticket_rounds as i64;
    if cur < 143 {
        dcrd_rpc.call("generate", json!([143 - cur]));
        rpc.wait_best_block(143, Duration::from_secs(20));
    }
    if target_height > 143 {
        mine_voting_blocks(dcrd_rpc, (target_height - 143) as usize);
        rpc.wait_best_block(target_height, Duration::from_secs(20));
    }
    (guard, rpc)
}

/// Captured live SSGen vote constructed by Go `dcrwallet` and intercepted by the
/// WebSocket tee proxy before reaching `dcrd`.
#[derive(Clone, Debug)]
struct CapturedVote {
    voted_block: Hash,
    voted_height: u32,
    ticket_hash: Hash,
    raw_bytes: Vec<u8>,
}

/// Transparent plain-TCP WebSocket/JSON-RPC tee proxy between a wallet and
/// `dcrd --notls`.
///
/// Always records every `sendrawtransaction` carrying a Stake-Split Generation
/// (`is_ssgen`) vote transaction (raw pre-mine wire bytes). When `intercept` is
/// `true` (used for Go `dcrwallet`), the vote is acknowledged synthetically
/// without forwarding to `dcrd` and `relevanttxaccepted` SSGen notifications
/// from `dcrd` are filtered out so Go does not race `dcr-purse`. When
/// `intercept` is `false` (used for `dcr-purse`), all traffic is forwarded
/// verbatim to `dcrd` while still capturing `dcr-purse`'s exact raw pre-mine
/// vote bytes before `dcrd` populates post-mempool fraud proofs.
struct WsVoteTeeProxy {
    listen_addr: SocketAddr,
    captured_votes: Arc<Mutex<Vec<CapturedVote>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WsVoteTeeProxy {
    fn start(dcrd_addr: String, intercept: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tee proxy");
        listener
            .set_nonblocking(true)
            .expect("set proxy nonblocking");
        let listen_addr = listener.local_addr().expect("proxy local addr");
        let captured_votes = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let votes_bg = Arc::clone(&captured_votes);

        let handle = thread::Builder::new()
            .name("m4-ws-tee-proxy".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((client, _)) => {
                            let dcrd = dcrd_addr.clone();
                            let votes = Arc::clone(&votes_bg);
                            let stop_conn = Arc::clone(&stop_bg);
                            let _ = thread::spawn(move || {
                                handle_tee_conn(client, &dcrd, intercept, votes, stop_conn);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn tee proxy");

        Self {
            listen_addr,
            captured_votes,
            stop,
            handle: Some(handle),
        }
    }

    fn captured_votes(&self) -> Vec<CapturedVote> {
        self.captured_votes.lock().unwrap().clone()
    }
}

impl Drop for WsVoteTeeProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_http_headers(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof in headers",
            ));
        }
        buf.push(byte[0]);
    }
    Ok(buf)
}

fn read_ws_frame(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>, Vec<u8>)> {
    let mut raw = Vec::new();
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr)?;
    raw.extend_from_slice(&hdr);
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = u64::from(hdr[1] & 0x7f);
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext)?;
        raw.extend_from_slice(&ext);
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext)?;
        raw.extend_from_slice(&ext);
        len = u64::from_be_bytes(ext);
    }
    let mut mask_key = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask_key)?;
        raw.extend_from_slice(&mask_key);
    }
    let mut payload = vec![0u8; len as usize];
    stream.read_exact(&mut payload)?;
    raw.extend_from_slice(&payload);
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask_key[i % 4];
        }
    }
    Ok((opcode, payload, raw))
}

fn build_unmasked_ws_text_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x81); // FIN | text
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    frame
}

fn handle_tee_conn(
    mut client: TcpStream,
    dcrd_addr: &str,
    intercept: bool,
    captured_votes: Arc<Mutex<Vec<CapturedVote>>>,
    stop: Arc<AtomicBool>,
) {
    let _ = client.set_nonblocking(false);
    let Ok(mut server) = TcpStream::connect(dcrd_addr) else {
        return;
    };

    // Relay HTTP upgrade request & response headers verbatim.
    let Ok(req_hdrs) = read_http_headers(&mut client) else {
        return;
    };
    if server.write_all(&req_hdrs).is_err() {
        return;
    }
    let is_ws = String::from_utf8_lossy(&req_hdrs)
        .to_ascii_lowercase()
        .contains("upgrade: websocket");
    if !is_ws {
        // Plain HTTP JSON-RPC fallback splice.
        let mut c2 = client.try_clone().expect("clone client");
        let mut s2 = server.try_clone().expect("clone server");
        let t = thread::spawn(move || {
            let _ = std::io::copy(&mut s2, &mut c2);
        });
        let _ = std::io::copy(&mut client, &mut server);
        let _ = t.join();
        return;
    }

    let Ok(resp_hdrs) = read_http_headers(&mut server) else {
        return;
    };
    if client.write_all(&resp_hdrs).is_err() {
        return;
    }

    let client_write = Arc::new(Mutex::new(client.try_clone().expect("clone client write")));
    let cw_server = Arc::clone(&client_write);
    let mut server_read = server.try_clone().expect("clone server read");
    let stop_s2c = Arc::clone(&stop);

    // Server -> Client: forward every WS frame verbatim EXCEPT
    // `relevanttxaccepted` notifications for SSGen votes (which `dcr-purse`
    // submits faster than Go `dcrwallet`, otherwise Go marks the winning
    // tickets spent in mempool before its own `winningtickets` handler runs).
    let s2c = thread::spawn(move || {
        while !stop_s2c.load(Ordering::Relaxed) {
            let Ok((opcode, payload, raw)) = read_ws_frame(&mut server_read) else {
                break;
            };
            if intercept
                && opcode == 0x1
                && let Ok(val) = serde_json::from_slice::<Value>(&payload)
            {
                let m = val["method"].as_str().unwrap_or("");
                if m == "relevanttxaccepted"
                    && let Some(hex_str) = val["params"]
                        .as_array()
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                {
                    let tx_bytes = hex_decode(hex_str);
                    let mut cur = Cursor::new(&tx_bytes);
                    if let Ok(tx) = MsgTx::decode(&mut cur)
                        && is_ssgen(&tx)
                    {
                        continue;
                    }
                }
            }
            let mut guard = cw_server.lock().unwrap();
            if guard.write_all(&raw).is_err() {
                break;
            }
            let _ = guard.flush();
        }
    });

    // Client -> Server: intercept sendrawtransaction carrying a vote (is_ssgen).
    while !stop.load(Ordering::Relaxed) {
        let Ok((opcode, payload, raw)) = read_ws_frame(&mut client) else {
            break;
        };
        if opcode == 0x1
            && let Ok(val) = serde_json::from_slice::<Value>(&payload)
            && val["method"].as_str() == Some("sendrawtransaction")
            && let Some(hex_str) = val["params"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        {
            let tx_bytes = hex_decode(hex_str);
            let mut cur = Cursor::new(&tx_bytes);
            if let Ok(tx) = MsgTx::decode(&mut cur)
                && is_ssgen(&tx)
                && tx.tx_in.len() >= 2
            {
                let (voted_block, voted_height) = ssgen_block_voted_on(&tx);
                let ticket_hash = tx.tx_in[1].previous_out_point.hash;
                let tx_hash = tx.tx_hash();
                captured_votes.lock().unwrap().push(CapturedVote {
                    voted_block,
                    voted_height,
                    ticket_hash,
                    raw_bytes: tx_bytes,
                });
                if intercept {
                    let synthetic = json!({
                        "result": tx_hash.to_string(),
                        "error": Value::Null,
                        "id": val["id"],
                    })
                    .to_string();
                    let frame = build_unmasked_ws_text_frame(synthetic.as_bytes());
                    let mut guard = client_write.lock().unwrap();
                    if guard.write_all(&frame).is_err() {
                        break;
                    }
                    let _ = guard.flush();
                    continue;
                }
            }
        }
        if server.write_all(&raw).is_err() {
            break;
        }
        let _ = server.flush();
    }

    let _ = server.shutdown(std::net::Shutdown::Both);
    let _ = s2c.join();
}

/// Milestone M4 Test 1: Solo ticket purchase, real `vspd release-v1.5.0` ticket
/// purchase -> `confirmed`, VSP vote-choice propagation, `--vsp.sync` restart
/// recovery, and empirical OQ8 `Q47` check against live `vspd`.
#[test]
#[ignore = "live Milestone M4 simnet acceptance; set PURSE_M4_*_BIN and PURSE_M4_WORK_DIR"]
fn m4_solo_and_live_vspd_ticket_purchase_vote_choices_and_vsp_sync() {
    let dcrd_bin = require_env("PURSE_M4_DCRD_BIN");
    let vspd_bin = require_env("PURSE_M4_VSPD_BIN");
    let vspadmin_bin = require_env("PURSE_M4_VSPADMIN_BIN");
    let dcrwallet_bin = require_env("PURSE_M4_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M4_WORK_DIR").join("test1-vspd");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("create work dir");

    let voter_seed_hex = "77".repeat(32);
    let voter_dir = work_dir.join("chain-voter");
    create_purse_wallet(&voter_dir, &voter_seed_hex);
    let mining_addr = derive_simnet_first_addr(&voter_dir);

    let purse_dir = work_dir.join("dcr-purse");
    let seed_hex = "11".repeat(32);
    create_purse_wallet(&purse_dir, &seed_hex);

    // 1. Start live dcrd (TLS enabled, txindex enabled for vspd).
    let dcrd_dir = work_dir.join("dcrd");
    fs::create_dir_all(&dcrd_dir).unwrap();
    let dcrd_rpc_port = free_port();
    let dcrd_p2p_port = free_port();
    let dcrd_rpc_addr = format!("127.0.0.1:{dcrd_rpc_port}");
    let _dcrd = ChildGuard::new(
        "dcrd",
        Command::new(&dcrd_bin)
            .arg("--simnet")
            .arg("--txindex")
            .arg(format!("--appdata={}", dcrd_dir.display()))
            .arg(format!("--listen=127.0.0.1:{dcrd_p2p_port}"))
            .arg(format!("--rpclisten={dcrd_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--miningaddr={mining_addr}"))
            .arg("--nobanning")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dcrd"),
    );
    let dcrd_cert_path = dcrd_dir.join("rpc.cert");
    let dcrd_ca = wait_for_file(&dcrd_cert_path, Duration::from_secs(15));
    wait_for_tcp(&dcrd_rpc_addr, Duration::from_secs(15));
    let dcrd_rpc = RpcClient::tls(&dcrd_rpc_addr, dcrd_ca.clone());
    dcrd_rpc.wait_ready(Duration::from_secs(15));

    // Advance simnet to height 145 via dedicated chain voter (300 solo tickets)
    // so StakePoolTicketFee is non-zero and vspd's /vspinfo cache initializes.
    let (_voter_guard, voter_rpc) = boot_simnet_chain_voter(
        &work_dir,
        &voter_dir,
        &dcrd_rpc_addr,
        Some(&dcrd_cert_path),
        &dcrd_rpc,
        60,
        145,
    );

    // 2. Start Go dcrwallet voting backend for vspd (TLS enabled, --enablevoting --manualtickets).
    let vsp_wallet_dir = work_dir.join("vsp-voting-wallet");
    fs::create_dir_all(&vsp_wallet_dir).unwrap();
    let vsp_wallet_rpc_port = free_port();
    let vsp_wallet_rpc_addr = format!("127.0.0.1:{vsp_wallet_rpc_port}");
    let _vsp_wallet = ChildGuard::new(
        "vsp-voting-wallet",
        Command::new(&dcrwallet_bin)
            .arg("--simnet")
            .arg("--createtemp")
            .arg("--enablevoting")
            .arg("--manualtickets")
            .arg("--nogrpc")
            .arg(format!("--appdata={}", vsp_wallet_dir.display()))
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_cert_path.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={vsp_wallet_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg("--pass=password")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn vsp voting wallet"),
    );
    let vsp_wallet_cert_path = vsp_wallet_dir.join("rpc.cert");
    let vsp_wallet_ca = wait_for_file(&vsp_wallet_cert_path, Duration::from_secs(15));
    wait_for_tcp(&vsp_wallet_rpc_addr, Duration::from_secs(15));
    let vsp_wallet_rpc = RpcClient::tls(&vsp_wallet_rpc_addr, vsp_wallet_ca);
    vsp_wallet_rpc.wait_ready(Duration::from_secs(15));
    vsp_wallet_rpc.wait_best_block(145, Duration::from_secs(15));

    // 3. Part A: Solo ticket purchase via subject dcr-purse (no --vsp.url).
    let purse_rpc_port = free_port();
    let purse_rpc_addr = format!("127.0.0.1:{purse_rpc_port}");
    let mut purse_solo = ChildGuard::new(
        "dcr-purse-solo",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_cert_path.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn solo dcr-purse"),
    );
    let purse_rpc = RpcClient::plain(&purse_rpc_addr);
    purse_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_best_block(145, Duration::from_secs(15));

    // Fund subject dcr-purse with 40 DCR from chain voter and mine 2 voting blocks.
    let subject_addr = purse_rpc
        .call("getnewaddress", json!(["default"]))
        .as_str()
        .unwrap()
        .to_string();
    voter_rpc.call("sendtoaddress", json!([subject_addr, 40.0]));
    mine_voting_blocks(&dcrd_rpc, 2);
    purse_rpc.wait_best_block(147, Duration::from_secs(15));

    let solo_hashes = purse_rpc.call("purchaseticket", json!(["default", 1, 1]));
    let solo_ticket = solo_hashes[0]
        .as_str()
        .expect("solo ticket hash")
        .to_string();
    assert_eq!(solo_ticket.len(), 64);
    mine_voting_blocks(&dcrd_rpc, 3);
    purse_rpc.wait_best_block(150, Duration::from_secs(15));
    vsp_wallet_rpc.wait_best_block(150, Duration::from_secs(15));
    let tickets_list = purse_rpc.call("gettickets", json!([true]));
    assert!(
        tickets_list["hashes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h.as_str() == Some(solo_ticket.as_str())),
        "solo ticket {solo_ticket} missing from gettickets: {tickets_list}"
    );
    let stake_info = purse_rpc.call("getstakeinfo", json!([]));
    assert!(
        stake_info["immature"].as_u64().unwrap_or(0) >= 1,
        "expected >= 1 immature solo ticket: {stake_info}"
    );
    eprintln!("[M4-1A] solo ticket mined and verified at height 150: {solo_ticket}");
    let _ = purse_rpc.call_raw("stop", json!([]));
    purse_solo.stop_and_wait(Duration::from_secs(15));

    // 4. Initialize and start real vspd release-v1.5.0 on simnet (now that
    //    dcrd has a live ticket in the pool for vspd's /vspinfo cache).
    let vspd_dir = work_dir.join("vspd");
    fs::create_dir_all(&vspd_dir).unwrap();
    let fee_master = ExtendedKey::new_master(&[0x77u8; 32], &simnet_params()).expect("fee master");
    let fee_acct = fee_master
        .child(44 + HARDENED_KEY_START)
        .unwrap()
        .child(1 + HARDENED_KEY_START)
        .unwrap()
        .child(HARDENED_KEY_START)
        .unwrap();
    let fee_xpub = fee_acct.neuter().string();

    let vspadmin_out = Command::new(&vspadmin_bin)
        .arg(format!("--homedir={}", vspd_dir.display()))
        .arg("--network=simnet")
        .arg("createdatabase")
        .arg(&*fee_xpub)
        .output()
        .expect("run vspadmin createdatabase");
    assert!(
        vspadmin_out.status.success(),
        "vspadmin createdatabase failed: stdout={} stderr={}",
        String::from_utf8_lossy(&vspadmin_out.stdout),
        String::from_utf8_lossy(&vspadmin_out.stderr)
    );

    let vspd_port = free_port();
    let vspd_listen = format!("127.0.0.1:{vspd_port}");
    let vspd_conf = format!(
        "network = simnet\n\
         listen = {vspd_listen}\n\
         loglevel = debug\n\
         vspfee = 1.0\n\
         dcrdhost = {dcrd_rpc_addr}\n\
         dcrduser = {RPC_USER}\n\
         dcrdpass = {RPC_PASS}\n\
         dcrdcert = {}\n\
         wallethost = {vsp_wallet_rpc_addr}\n\
         walletuser = {RPC_USER}\n\
         walletpass = {RPC_PASS}\n\
         walletcert = {}\n\
         supportemail = m4@example.com\n\
         adminpass = adminpass\n\
         designation = M4SimnetVSP\n",
        dcrd_cert_path.display(),
        vsp_wallet_cert_path.display()
    );
    fs::write(vspd_dir.join("vspd.conf"), vspd_conf).expect("write vspd.conf");
    let vspd_src_dir = vspd_bin
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("src"))
        .expect("vspd src dir");
    let vspd_log_file = fs::File::create(work_dir.join("vspd.log")).expect("vspd log");
    let vspd_err_file = vspd_log_file.try_clone().expect("clone vspd log");
    let _vspd = ChildGuard::new(
        "vspd",
        Command::new(&vspd_bin)
            .current_dir(&vspd_src_dir)
            .arg(format!("--homedir={}", vspd_dir.display()))
            .stdout(Stdio::from(vspd_log_file))
            .stderr(Stdio::from(vspd_err_file))
            .spawn()
            .expect("spawn vspd"),
    );
    wait_for_tcp(&vspd_listen, Duration::from_secs(15));
    let vspinfo = http_get_json(&vspd_listen, "/api/v3/vspinfo");
    let vsp_pubkey = vspinfo["pubkey"]
        .as_str()
        .expect("vspinfo pubkey")
        .to_string();
    assert!(!vsp_pubkey.is_empty(), "empty vspinfo pubkey: {vspinfo}");
    eprintln!(
        "[M4-1] live vspd up on http://{vspd_listen} (network={}, pubkey={vsp_pubkey})",
        vspinfo["network"]
    );

    // 5. Part B: Real-vspd ticket purchase + confirmation + vote-choice sync.
    let vsp_url = format!("http://{vspd_listen}");
    let purse_vsp_log = work_dir.join("purse-vsp-1.log");
    let purse_vsp_out = fs::File::create(&purse_vsp_log).unwrap();
    let purse_vsp_err = purse_vsp_out.try_clone().unwrap();
    let mut purse_vsp = ChildGuard::new(
        "dcr-purse-vsp",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--debuglevel=VSPC=debug,WLLT=info")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_cert_path.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={vsp_url}"))
            .arg(format!("--vsp.pubkey={vsp_pubkey}"))
            .arg("--vsp.maxfee=0.2")
            .stdout(Stdio::from(purse_vsp_out))
            .stderr(Stdio::from(purse_vsp_err))
            .spawn()
            .expect("spawn vsp dcr-purse"),
    );
    purse_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_best_block(150, Duration::from_secs(15));

    let vsp_hashes = purse_rpc.call("purchaseticket", json!(["default", 1, 1]));
    let vsp_ticket1 = vsp_hashes[0].as_str().expect("vsp ticket 1").to_string();
    eprintln!("[M4-1B] purchased VSP ticket 1: {vsp_ticket1}");

    // Wait briefly for synchronous payfee to land on vspd, then mine 9 voting
    // blocks so split + ticket mine and reach >= 6 confs -> vspd broadcasts
    // fee tx (which may already be mined in block 9!), then mine 8 more voting
    // blocks so vspd confirms the fee tx!
    thread::sleep(Duration::from_secs(1));
    mine_voting_blocks(&dcrd_rpc, 9);
    let fee_broadcast_deadline = Instant::now() + Duration::from_secs(20);
    let mut fee_seen = false;
    while Instant::now() < fee_broadcast_deadline {
        let log_txt = fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default();
        if log_txt.contains(&format!(
            "Fee tx broadcast for ticket (ticketHash={vsp_ticket1}"
        )) {
            fee_seen = true;
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    assert!(
        fee_seen,
        "vspd did not broadcast fee tx after 9 blocks; vspd.log:\n{}",
        fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default()
    );
    mine_voting_blocks(&dcrd_rpc, 8);
    purse_rpc.wait_best_block(167, Duration::from_secs(15));

    // Wait for vspd's update loop to confirm the fee tx & import into voting wallet.
    let vsp_confirm_deadline = Instant::now() + Duration::from_secs(20);
    let mut vsp_confirmed = false;
    while Instant::now() < vsp_confirm_deadline {
        let log_txt = fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default();
        if log_txt.contains("Fee tx confirmed") && log_txt.contains(&vsp_ticket1) {
            vsp_confirmed = true;
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    assert!(
        vsp_confirmed,
        "vspd did not confirm fee tx for {vsp_ticket1}; vspd.log:\n{}",
        fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default()
    );
    eprintln!("[M4-1B] live vspd confirmed fee tx for {vsp_ticket1}");

    // Propagate agenda choice + tspend policy via dcr-purse JSON-RPC -> live vspd!
    // Sleep 2s between updates because live vspd rejects two setvotechoices
    // requests with the same integer-second timestamp ("old or reused timestamp").
    purse_rpc.call(
        "setvotechoice",
        json!(["maxtreasuryspend", "yes", vsp_ticket1]),
    );
    thread::sleep(Duration::from_secs(2));
    let dummy_tspend = Hash([0x42u8; 32]).to_string();
    purse_rpc.call("settspendpolicy", json!([dummy_tspend, "yes", vsp_ticket1]));
    let vspd_log_after_choices = fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default();
    assert!(
        vspd_log_after_choices.contains("setvotechoices")
            || vspd_log_after_choices.contains("Vote choices updated"),
        "expected live vspd vote-choice update in vspd.log:\n{vspd_log_after_choices}"
    );
    eprintln!("[M4-1B] vote choice & tspend policy propagated to live vspd");

    // 6. Part C: --vsp.sync restart recovery against live vspd.
    let vsp_hashes2 = purse_rpc.call("purchaseticket", json!(["default", 1, 1]));
    let vsp_ticket2 = vsp_hashes2[0].as_str().expect("vsp ticket 2").to_string();
    eprintln!("[M4-1C] purchased VSP ticket 2 before restart: {vsp_ticket2}");

    // Mine 3 blocks so ticket 2 is mined in dcr-purse's DB (needed for
    // ProcessedTickets), while still < 6 confs so vspd has NOT broadcast or
    // confirmed its fee tx yet, then stop dcr-purse cleanly.
    thread::sleep(Duration::from_secs(1));
    mine_voting_blocks(&dcrd_rpc, 3);
    purse_rpc.wait_best_block(170, Duration::from_secs(15));
    let _ = purse_rpc.call_raw("stop", json!([]));
    purse_vsp.stop_and_wait(Duration::from_secs(15));

    // Mine remaining ticket2 confirmations + fee tx confirmations while dcr-purse is offline.
    mine_voting_blocks(&dcrd_rpc, 6);
    let fee2_deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < fee2_deadline {
        let log_txt = fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default();
        if log_txt.contains(&format!(
            "Fee tx broadcast for ticket (ticketHash={vsp_ticket2}"
        )) {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    mine_voting_blocks(&dcrd_rpc, 8);

    let vsp_confirm2_deadline = Instant::now() + Duration::from_secs(20);
    let mut vsp_confirmed2 = false;
    while Instant::now() < vsp_confirm2_deadline {
        let log_txt = fs::read_to_string(work_dir.join("vspd.log")).unwrap_or_default();
        if log_txt.contains(&format!("Fee tx confirmed (ticketHash={vsp_ticket2})")) {
            vsp_confirmed2 = true;
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    assert!(
        vsp_confirmed2,
        "vspd did not confirm fee tx for {vsp_ticket2}"
    );

    // Restart dcr-purse WITH --vsp.sync and verify immediate startup confirmation!
    let purse_sync_log = work_dir.join("purse-vsp-sync.log");
    let sync_out = fs::File::create(&purse_sync_log).unwrap();
    let sync_err = sync_out.try_clone().unwrap();
    let mut purse_vsp_sync = ChildGuard::new(
        "dcr-purse-vsp-sync",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--debuglevel=VSPC=debug,WLLT=info")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--cafile={}", dcrd_cert_path.display()))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={vsp_url}"))
            .arg(format!("--vsp.pubkey={vsp_pubkey}"))
            .arg("--vsp.maxfee=0.2")
            .arg("--vsp.sync")
            .stdout(Stdio::from(sync_out))
            .stderr(Stdio::from(sync_err))
            .spawn()
            .expect("spawn dcr-purse --vsp.sync"),
    );
    purse_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_best_block(184, Duration::from_secs(15));

    let sync_log_deadline = Instant::now() + Duration::from_secs(15);
    let mut synced_confirmed = false;
    while Instant::now() < sync_log_deadline {
        let log_txt = fs::read_to_string(&purse_sync_log).unwrap_or_default();
        if log_txt.contains(&format!("Ticket {vsp_ticket2} already confirmed by vsp")) {
            synced_confirmed = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        synced_confirmed,
        "--vsp.sync did not confirm {vsp_ticket2}; log:\n{}",
        fs::read_to_string(&purse_sync_log).unwrap_or_default()
    );
    eprintln!("[M4-1C] --vsp.sync resumed and confirmed {vsp_ticket2} on startup");

    // Part D: Empirical OQ8 Q47 probe — call processunmanagedticket on already-paid ticket1.
    let q47_resp = purse_rpc.call_raw("processunmanagedticket", json!([vsp_ticket1]));
    eprintln!("[M4-1D] empirical Q47 processunmanagedticket on confirmed ticket1: {q47_resp}");

    let _ = purse_rpc.call_raw("stop", json!([]));
    purse_vsp_sync.stop_and_wait(Duration::from_secs(15));
}

/// Milestone M4 Test 2: Live simnet voting on every block called for across an
/// agenda vote (`maxtreasuryspend=yes`) and a `tspend` vote, verifying 100%
/// byte-equal votes between `dcr-purse` and Go `dcrwallet 54b85b33`.
#[test]
#[ignore = "live Milestone M4 simnet acceptance; set PURSE_M4_*_BIN and PURSE_M4_WORK_DIR"]
fn m4_live_simnet_voting_byte_equal_with_go_across_agenda_and_tspend() {
    let dcrd_bin = require_env("PURSE_M4_DCRD_BIN");
    let dcrwallet_bin = require_env("PURSE_M4_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M4_WORK_DIR").join("test2-voting");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("create work dir");

    let seed_hex = "22".repeat(32);
    let purse_dir = work_dir.join("dcr-purse");
    let go_dir = work_dir.join("go-dcrwallet");
    create_purse_wallet(&purse_dir, &seed_hex);
    create_go_wallet(&dcrwallet_bin, &go_dir, &seed_hex);
    let mining_addr = derive_simnet_first_addr(&purse_dir);

    // 1. Start live dcrd (--simnet --notls --txindex).
    let dcrd_dir = work_dir.join("dcrd");
    fs::create_dir_all(&dcrd_dir).unwrap();
    let dcrd_rpc_port = free_port();
    let dcrd_p2p_port = free_port();
    let dcrd_rpc_addr = format!("127.0.0.1:{dcrd_rpc_port}");
    let dcrd_log_f = fs::File::create(work_dir.join("dcrd.log")).unwrap();
    let dcrd_err_f = dcrd_log_f.try_clone().unwrap();
    let _dcrd = ChildGuard::new(
        "dcrd",
        Command::new(&dcrd_bin)
            .arg("--simnet")
            .arg("--notls")
            .arg("--txindex")
            .arg("--debuglevel=MINR=debug,RPCS=debug,CHAN=info")
            .arg(format!("--appdata={}", dcrd_dir.display()))
            .arg(format!("--listen=127.0.0.1:{dcrd_p2p_port}"))
            .arg(format!("--rpclisten={dcrd_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--miningaddr={mining_addr}"))
            .arg("--nobanning")
            .stdout(Stdio::from(dcrd_log_f))
            .stderr(Stdio::from(dcrd_err_f))
            .spawn()
            .expect("spawn dcrd"),
    );
    wait_for_tcp(&dcrd_rpc_addr, Duration::from_secs(15));
    let dcrd_rpc = RpcClient::plain(&dcrd_rpc_addr);
    dcrd_rpc.wait_ready(Duration::from_secs(15));

    // 2. Start WebSocket vote tee proxies:
    //    - `rust_tee` (passthrough-record) for dcr-purse: captures exact raw
    //      pre-mine vote bytes while forwarding every vote live to dcrd.
    //    - `go_tee` (intercept) for Go dcrwallet: captures Go's raw pre-mine
    //      vote bytes without racing dcr-purse on dcrd's mempool.
    let rust_tee = WsVoteTeeProxy::start(dcrd_rpc_addr.clone(), false);
    let rust_tee_addr = rust_tee.listen_addr.to_string();
    let go_tee = WsVoteTeeProxy::start(dcrd_rpc_addr.clone(), true);
    let go_tee_addr = go_tee.listen_addr.to_string();

    // 3. Start dcr-purse (--enablevoting) via rust_tee and Go dcrwallet
    //    (--enablevoting) via go_tee.
    let purse_rpc_port = free_port();
    let purse_rpc_addr = format!("127.0.0.1:{purse_rpc_port}");
    let purse_log_f = fs::File::create(work_dir.join("dcr-purse.log")).unwrap();
    let purse_err_f = purse_log_f.try_clone().unwrap();
    let mut purse_guard = ChildGuard::new(
        "dcr-purse",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--enablevoting")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg(format!("--rpcconnect={rust_tee_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .stdout(Stdio::from(purse_log_f))
            .stderr(Stdio::from(purse_err_f))
            .spawn()
            .expect("spawn dcr-purse"),
    );

    let go_rpc_port = free_port();
    let go_rpc_addr = format!("127.0.0.1:{go_rpc_port}");
    let go_log_f = fs::File::create(work_dir.join("go-dcrwallet.log")).unwrap();
    let go_err_f = go_log_f.try_clone().unwrap();
    let mut go_guard = ChildGuard::new(
        "go-dcrwallet",
        Command::new(&dcrwallet_bin)
            .arg(format!("--appdata={}", go_dir.display()))
            .arg("--simnet")
            .arg("--enablevoting")
            .arg("--gaplimit=2500")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg(format!("--rpcconnect={go_tee_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={go_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .stdout(Stdio::from(go_log_f))
            .stderr(Stdio::from(go_err_f))
            .spawn()
            .expect("spawn go dcrwallet"),
    );

    let purse_rpc = RpcClient::plain(&purse_rpc_addr);
    let go_rpc = RpcClient::plain(&go_rpc_addr);
    purse_rpc.wait_ready(Duration::from_secs(15));
    go_rpc.wait_ready(Duration::from_secs(15));

    // 4. Mine 30 blocks, set agenda choice BEFORE StakeValidationHeight so block
    //    143 votes already carry maxtreasuryspend=yes, fund treasury early (50 DCR),
    //    advance to height 60, then purchase 520 tickets (8 per block) across
    //    heights 61..=125 (all maturing by 125+17=142 < 143, none expiring before
    //    61+17+128=206 > 202, and keeping pool size >= 225 >> 80 so dcrd's
    //    ticket-exhaustion miner guard never triggers through height 202!).
    dcrd_rpc.call("generate", json!([30]));
    purse_rpc.wait_best_block(30, Duration::from_secs(15));
    go_rpc.wait_best_block(30, Duration::from_secs(15));

    purse_rpc.call("setvotechoice", json!(["maxtreasuryspend", "yes"]));
    go_rpc.call("setvotechoice", json!(["maxtreasuryspend", "yes"]));

    let tadd = purse_rpc.call("sendtotreasury", json!([50.0]));
    eprintln!("[M4-2] funded simnet treasury: tadd={tadd}");
    dcrd_rpc.call("generate", json!([30]));
    purse_rpc.wait_best_block(60, Duration::from_secs(15));

    for round in 0..65 {
        purse_rpc.call("purchaseticket", json!(["default", 1, 8]));
        dcrd_rpc.call("generate", json!([1]));
        let h = 61 + round;
        purse_rpc.wait_best_block(h, Duration::from_secs(15));
    }

    // Sync Go dcrwallet's on-disk addrmgr internal branch cursor to cover all
    // internal voting/subsidy addresses derived by dcr-purse, then rescan so
    // Go's `ExistsHash160` recognizes all 520 owned tickets before SVH 144.
    go_rpc.call("accountsyncaddressindex", json!(["default", 1, 2500]));
    go_rpc.call("rescanwallet", json!([60]));

    // Advance to height 143 (next block height = 144 = StakeValidationHeight,
    // the earliest height dcrd accepts a tspend in mempool).
    dcrd_rpc.call("generate", json!([143 - 125]));
    purse_rpc.wait_best_block(143, Duration::from_secs(20));
    go_rpc.wait_best_block(143, Duration::from_secs(20));
    eprintln!(
        "[M4-2] stakeinfo at 143: purse={} go={}",
        purse_rpc.call("getstakeinfo", json!([])),
        go_rpc.call("getstakeinfo", json!([]))
    );

    // 5. Import simnet Pi key 0 into dcr-purse and publish a live tspend at
    //    tip 143 (next_block_height = 144 -> expiry = 338, voting window [192, 336]).
    purse_rpc.call("importprivkey", json!([SIMNET_PI_WIF, "imported", false]));
    let tspend_hash_str = purse_rpc
        .call(
            "sendfromtreasury",
            json!([SIMNET_PI_PUBKEY, { mining_addr.clone(): 1.0 }]),
        )
        .as_str()
        .expect("tspend hash")
        .to_string();
    let tspend_hash: Hash = tspend_hash_str.parse().expect("parse tspend hash");
    eprintln!("[M4-2] published live simnet tspend at height 143: {tspend_hash_str}");

    // 6. Set IDENTICAL tspend policy on BOTH wallets (agenda choice already set
    //    before block 143).
    purse_rpc.call("settspendpolicy", json!([tspend_hash_str, "yes"]));
    go_rpc.call("settspendpolicy", json!([tspend_hash_str, "yes"]));

    // 7. Mine blocks 144..=202 one block at a time (59 StakeValidation blocks:
    //    blocks 144..=192 vote on agenda maxtreasuryspend=yes; blocks 193..=202
    //    vote on BOTH agenda maxtreasuryspend=yes AND tspend YES OP_RETURN),
    //    verifying every single vote is 100% byte-equal to Go dcrwallet 54b85b33.
    let mut total_blocks_voted = 0usize;
    let mut total_votes_compared = 0usize;
    let mut tspend_votes_verified = 0usize;

    for target_height in 144..=202_i64 {
        let voted_on_height = (target_height - 1) as u32;
        let voted_on_hash_str = dcrd_rpc
            .call("getblockhash", json!([voted_on_height]))
            .as_str()
            .unwrap()
            .to_string();
        let voted_on_hash: Hash = voted_on_hash_str.parse().unwrap();

        // Wait until dcr-purse has submitted 5 votes to dcrd mempool AND BOTH
        // tee proxies have captured all 5 raw pre-mine votes for `voted_on_height`.
        let vote_deadline = Instant::now() + Duration::from_secs(20);
        let (rust_votes_for_block, go_votes_for_block) = loop {
            let mempool_votes = dcrd_rpc
                .call("getrawmempool", json!([false, "votes"]))
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            let rust_captured: Vec<CapturedVote> = rust_tee
                .captured_votes()
                .into_iter()
                .filter(|v| v.voted_block == voted_on_hash && v.voted_height == voted_on_height)
                .collect();
            let go_captured: Vec<CapturedVote> = go_tee
                .captured_votes()
                .into_iter()
                .filter(|v| v.voted_block == voted_on_hash && v.voted_height == voted_on_height)
                .collect();
            if mempool_votes >= 5 && rust_captured.len() >= 5 && go_captured.len() >= 5 {
                break (rust_captured, go_captured);
            }
            assert!(
                Instant::now() < vote_deadline,
                "timed out waiting for 5 votes on block {voted_on_height}: dcrd_mempool={mempool_votes}, rust_captured={}, go_captured={}",
                rust_captured.len(),
                go_captured.len()
            );
            thread::sleep(Duration::from_millis(50));
        };

        // Mine target_height containing dcr-purse's live votes!
        let mined_hashes = dcrd_rpc.call("generate", json!([1]));
        let mined_hash = mined_hashes[0].as_str().unwrap();
        let blk = dcrd_rpc.call("getblock", json!([mined_hash, true]));
        let stx = blk["stx"].as_array().expect("stx array");

        // Index BOTH Rust's and Go's exact pre-mine wire bytes by ticket hash.
        let mut rust_by_ticket: HashMap<Hash, Vec<u8>> = HashMap::new();
        for v in rust_votes_for_block {
            rust_by_ticket.insert(v.ticket_hash, v.raw_bytes);
        }
        let mut go_by_ticket: HashMap<Hash, Vec<u8>> = HashMap::new();
        for v in go_votes_for_block {
            go_by_ticket.insert(v.ticket_hash, v.raw_bytes);
        }

        let mut rust_votes_in_block = 0usize;
        for txid_val in stx {
            let txid = txid_val.as_str().unwrap();
            let raw_hex = dcrd_rpc
                .call("getrawtransaction", json!([txid, 0]))
                .as_str()
                .unwrap()
                .to_string();
            let mined_bytes = hex_decode(&raw_hex);
            let mut cur = Cursor::new(&mined_bytes);
            let tx = MsgTx::decode(&mut cur).expect("decode mined stx");
            if !is_ssgen(&tx) {
                continue;
            }
            rust_votes_in_block += 1;

            let (vb, vh) = ssgen_block_voted_on(&tx);
            assert_eq!(vb, voted_on_hash);
            assert_eq!(vh, voted_on_height);

            // Check agenda vote bits: 0x0001 (approve) | 0x0004 (maxtreasuryspend=yes) = 0x0005.
            let vote_bits = ssgen_vote_bits(&tx);
            assert_eq!(
                vote_bits, 0x0005,
                "expected agenda vote bits 0x0005 at block {voted_on_height}, got {vote_bits:#06x}"
            );

            // For blocks >= 192 (inside tspend window [192, 336]), verify the
            // treasury vote OP_RETURN carries "TV" + tspend_hash + 0x01 (yes).
            if voted_on_height >= 192 {
                let mut expected_tv = Vec::with_capacity(37);
                expected_tv.push(0x6a); // OP_RETURN
                expected_tv.push(35); // OP_DATA_35 ("TV" + 32-byte hash + 1-byte vote)
                expected_tv.extend_from_slice(b"TV");
                expected_tv.extend_from_slice(&tspend_hash.0);
                expected_tv.push(0x01); // yes
                let has_tv = tx.tx_out.iter().any(|o| o.pk_script == expected_tv);
                assert!(
                    has_tv,
                    "missing tspend YES OP_RETURN in vote {txid} at height {voted_on_height}"
                );
                tspend_votes_verified += 1;
            }

            // 100% raw wire byte-for-byte equality against Go dcrwallet 54b85b33!
            let ticket_hash = tx.tx_in[1].previous_out_point.hash;
            let rust_bytes = rust_by_ticket.get(&ticket_hash).unwrap_or_else(|| {
                panic!(
                    "dcr-purse tee did not capture vote for ticket {ticket_hash} at height {voted_on_height}"
                )
            });
            let go_bytes = go_by_ticket.get(&ticket_hash).unwrap_or_else(|| {
                panic!(
                    "Go dcrwallet did not produce vote for ticket {ticket_hash} at height {voted_on_height}"
                )
            });
            assert_eq!(
                rust_bytes,
                go_bytes,
                "BYTE MISMATCH between dcr-purse and Go dcrwallet 54b85b33 for block {voted_on_height} ticket {ticket_hash}:\n  rust={}\n  go  ={}",
                hex_encode(rust_bytes),
                hex_encode(go_bytes)
            );
            total_votes_compared += 1;
        }
        assert_eq!(
            rust_votes_in_block, 5,
            "expected 5 mined votes in block {target_height}, got {rust_votes_in_block}"
        );
        total_blocks_voted += 1;
    }

    assert_eq!(total_blocks_voted, 59);
    assert_eq!(total_votes_compared, 295);
    assert_eq!(tspend_votes_verified, 50);
    eprintln!(
        "[M4-2] VERIFIED: {total_blocks_voted} consecutive StakeValidation blocks, \
         {total_votes_compared}/295 live votes 100% byte-equal to Go dcrwallet 54b85b33 \
         (agenda maxtreasuryspend=yes on all 295, tspend YES OP_RETURN on all {tspend_votes_verified})"
    );

    let _ = purse_rpc.call_raw("stop", json!([]));
    let _ = go_rpc.call_raw("stop", json!([]));
    purse_guard.stop_and_wait(Duration::from_secs(15));
    go_guard.stop_and_wait(Duration::from_secs(15));
}

/// Milestone M4 Test 3: Scripted VSP request sequence parity against Go
/// `dcrwallet 54b85b33`, including `ErrFeeExpired` recovery and `--vsp.sync`
/// restart recovery.
#[test]
#[ignore = "live Milestone M4 simnet acceptance; set PURSE_M4_*_BIN and PURSE_M4_WORK_DIR"]
fn m4_scripted_vsp_sequence_fee_expiry_and_restart_parity() {
    let dcrd_bin = require_env("PURSE_M4_DCRD_BIN");
    let dcrwallet_bin = require_env("PURSE_M4_DCRWALLET_BIN");
    let work_dir = require_env("PURSE_M4_WORK_DIR").join("test3-scripted-vsp");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("create work dir");

    let voter_seed_hex = "88".repeat(32);
    let voter_dir = work_dir.join("chain-voter");
    create_purse_wallet(&voter_dir, &voter_seed_hex);
    let mining_addr = derive_simnet_first_addr(&voter_dir);

    let purse_dir = work_dir.join("dcr-purse");
    let go_dir = work_dir.join("go-dcrwallet");
    create_purse_wallet(&purse_dir, &"33".repeat(32));
    create_go_wallet(&dcrwallet_bin, &go_dir, &"44".repeat(32));
    let purse_addr = derive_simnet_first_addr(&purse_dir);

    // 1. Start dcrd (--simnet --notls --txindex) mining to chain voter.
    let dcrd_dir = work_dir.join("dcrd");
    fs::create_dir_all(&dcrd_dir).unwrap();
    let dcrd_rpc_port = free_port();
    let dcrd_p2p_port = free_port();
    let dcrd_rpc_addr = format!("127.0.0.1:{dcrd_rpc_port}");
    let dcrd_log_f = fs::File::create(work_dir.join("dcrd.log")).unwrap();
    let dcrd_err_f = dcrd_log_f.try_clone().unwrap();
    let _dcrd = ChildGuard::new(
        "dcrd",
        Command::new(&dcrd_bin)
            .arg("--simnet")
            .arg("--notls")
            .arg("--txindex")
            .arg("--debuglevel=MINR=debug,RPCS=debug,CHAN=info")
            .arg(format!("--appdata={}", dcrd_dir.display()))
            .arg(format!("--listen=127.0.0.1:{dcrd_p2p_port}"))
            .arg(format!("--rpclisten={dcrd_rpc_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg(format!("--miningaddr={mining_addr}"))
            .arg("--nobanning")
            .stdout(Stdio::from(dcrd_log_f))
            .stderr(Stdio::from(dcrd_err_f))
            .spawn()
            .expect("spawn dcrd"),
    );
    wait_for_tcp(&dcrd_rpc_addr, Duration::from_secs(15));
    let dcrd_rpc = RpcClient::plain(&dcrd_rpc_addr);
    dcrd_rpc.wait_ready(Duration::from_secs(15));

    // Advance simnet to height 145 via background chain voter so
    // StakePoolTicketFee is non-zero (~0.0499 DCR >> 0.001 DCR mock fee).
    let (_voter_guard, voter_rpc) = boot_simnet_chain_voter(
        &work_dir,
        &voter_dir,
        &dcrd_rpc_addr,
        None,
        &dcrd_rpc,
        40,
        145,
    );

    // Derive a valid simnet fee address for the scripted MockVspServer.
    let fee_addr = purse_addr.clone();

    // Helper: build a scripted MockVspServer with configurable ErrFeeExpired on first payfee.
    let start_scripted_vsp = |expire_first_payfee: bool, fee_addr_str: String| {
        let payfee_calls = Arc::new(AtomicUsize::new(0));
        let last_fee_hash: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let confirmed_mode = Arc::new(AtomicBool::new(false));
        let confirmed_bg = Arc::clone(&confirmed_mode);
        let hashes_bg = Arc::clone(&last_fee_hash);
        let server = MockVspServer::start([0x55u8; 32], move |req| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            let req_b64 = base64_std_encode(&req.body);
            let req_json: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            match req.path.as_str() {
                "/api/v3/vspinfo" => {
                    let resp = json!({
                        "apiversions": [3],
                        "timestamp": now,
                        "pubkey": "",
                        "feepercentage": 1.0,
                        "vspclosed": false,
                        "network": "simnet",
                        "vspdversion": "1.5.0",
                        "voting": 0,
                        "voted": 0,
                        "revoked": 0,
                        "blockheight": 32,
                    });
                    MockResponse::ok_signed(resp.to_string().into_bytes())
                }
                "/api/v3/feeaddress" => {
                    let ts = req_json["timestamp"].as_i64().unwrap_or(now);
                    let resp = json!({
                        "timestamp": ts,
                        "feeaddress": fee_addr_str,
                        "feeamount": 299,
                        "expiration": ts + 3600,
                        "request": req_b64,
                    });
                    MockResponse::ok_signed(resp.to_string().into_bytes())
                }
                "/api/v3/payfee" => {
                    let n = payfee_calls.fetch_add(1, Ordering::SeqCst);
                    if expire_first_payfee && n == 0 {
                        return MockResponse::vsp_error(
                            400,
                            ErrorCode::FEE_EXPIRED.0,
                            "fee address expired",
                        );
                    }
                    let ts = req_json["timestamp"].as_i64().unwrap_or(now);
                    let ticket_hash = req_json["tickethash"].as_str().unwrap_or("").to_string();
                    let fee_hex = req_json["feetx"].as_str().unwrap_or("");
                    let tx_bytes = hex_decode(fee_hex);
                    let mut cur = Cursor::new(&tx_bytes);
                    let tx = MsgTx::decode(&mut cur).expect("decode fee tx");
                    hashes_bg
                        .lock()
                        .unwrap()
                        .insert(ticket_hash, tx.tx_hash().to_string());
                    let resp = json!({
                        "timestamp": ts,
                        "request": req_b64,
                    });
                    MockResponse::ok_signed(resp.to_string().into_bytes())
                }
                "/api/v3/ticketstatus" => {
                    let ticket_hash = req_json["tickethash"].as_str().unwrap_or("");
                    let fee_hash = hashes_bg
                        .lock()
                        .unwrap()
                        .get(ticket_hash)
                        .cloned()
                        .unwrap_or_default();
                    let is_conf = confirmed_bg.load(Ordering::SeqCst);
                    let resp = json!({
                        "timestamp": now,
                        "ticketconfirmed": is_conf,
                        "feetxstatus": if is_conf { "confirmed" } else { "received" },
                        "feetxhash": fee_hash,
                        "altsignaddress": "",
                        "votechoices": {},
                        "tspendpolicy": {},
                        "treasurypolicy": {},
                        "request": req_b64,
                    });
                    MockResponse::ok_signed(resp.to_string().into_bytes())
                }
                other => MockResponse::status(404, format!("unexpected path {other}")),
            }
        });
        (server, confirmed_mode)
    };

    // --- Scenario A: Compare Go dcrwallet vs dcr-purse normal purchase + --vsp.sync ---
    let (mock_go, go_confirmed) = start_scripted_vsp(false, fee_addr.clone());
    let (mock_rust, rust_confirmed) = start_scripted_vsp(false, fee_addr.clone());

    // Start purse first to fund go_wallet with 20 DCR.
    let purse_rpc_port = free_port();
    let purse_rpc_addr = format!("127.0.0.1:{purse_rpc_port}");
    let go_rpc_port = free_port();
    let go_rpc_addr = format!("127.0.0.1:{go_rpc_port}");

    let go_vsp_log_f = fs::File::create(work_dir.join("go-vsp.log")).unwrap();
    let go_vsp_err_f = go_vsp_log_f.try_clone().unwrap();
    let mut go_guard = ChildGuard::new(
        "go-vsp",
        Command::new(&dcrwallet_bin)
            .arg(format!("--appdata={}", go_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg("--debuglevel=VSPC=debug,WLLT=debug")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={go_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={}", mock_go.url()))
            .arg(format!("--vsp.pubkey={}", mock_go.pub_key_base64()))
            .arg("--vsp.maxfee=0.2")
            .stdout(Stdio::from(go_vsp_log_f))
            .stderr(Stdio::from(go_vsp_err_f))
            .spawn()
            .expect("spawn go vsp wallet"),
    );
    let rust_vsp_log_f = fs::File::create(work_dir.join("purse-vsp.log")).unwrap();
    let rust_vsp_err_f = rust_vsp_log_f.try_clone().unwrap();
    let mut purse_guard = ChildGuard::new(
        "purse-vsp",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg("--debuglevel=VSPC=debug,WLLT=debug")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={}", mock_rust.url()))
            .arg(format!("--vsp.pubkey={}", mock_rust.pub_key_base64()))
            .arg("--vsp.maxfee=0.2")
            .stdout(Stdio::from(rust_vsp_log_f))
            .stderr(Stdio::from(rust_vsp_err_f))
            .spawn()
            .expect("spawn purse vsp wallet"),
    );

    let go_rpc = RpcClient::plain(&go_rpc_addr);
    let purse_rpc = RpcClient::plain(&purse_rpc_addr);
    go_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_best_block(145, Duration::from_secs(15));
    go_rpc.wait_best_block(145, Duration::from_secs(15));
    // Wait until both wallets finish initial address discovery / rescan and
    // register `notifyblocks` before mining funding blocks 146–147.
    let sync_deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < sync_deadline {
        let go_done = fs::read_to_string(work_dir.join("go-vsp.log"))
            .unwrap_or_default()
            .contains("Blockchain sync completed");
        let rust_done = fs::read_to_string(work_dir.join("purse-vsp.log"))
            .unwrap_or_default()
            .contains("Blockchain sync completed");
        if go_done && rust_done {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let go_addr = go_rpc
        .call("getnewaddress", json!(["default"]))
        .as_str()
        .unwrap()
        .to_string();
    let rust_addr = purse_rpc
        .call("getnewaddress", json!(["default"]))
        .as_str()
        .unwrap()
        .to_string();
    voter_rpc.call("sendtoaddress", json!([go_addr, 20.0]));
    voter_rpc.call("sendtoaddress", json!([rust_addr, 20.0]));
    mine_voting_blocks(&dcrd_rpc, 2);
    purse_rpc.wait_best_block(147, Duration::from_secs(15));
    go_rpc.wait_best_block(147, Duration::from_secs(15));

    // Purchase 1 VSP ticket on each wallet.
    go_rpc.call("purchaseticket", json!(["default", 1, 1]));
    purse_rpc.call("purchaseticket", json!(["default", 1, 1]));
    thread::sleep(Duration::from_secs(1));

    let go_paths_before: Vec<String> = mock_go
        .recorded_requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    let rust_paths_before: Vec<String> = mock_rust
        .recorded_requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    eprintln!("[M4-3A] Go purchase requests:   {go_paths_before:?}");
    eprintln!("[M4-3A] Rust purchase requests: {rust_paths_before:?}");
    assert_eq!(
        rust_paths_before, go_paths_before,
        "Rust VSP purchase request sequence must match Go dcrwallet"
    );
    let non_info: Vec<&str> = rust_paths_before
        .iter()
        .map(String::as_str)
        .filter(|p| *p != "GET /api/v3/vspinfo")
        .collect();
    assert_eq!(
        non_info,
        vec!["POST /api/v3/feeaddress", "POST /api/v3/payfee"],
        "unexpected non-vspinfo sequence: {rust_paths_before:?}"
    );

    // Mine 3 voting blocks so both tickets are mined before stopping for --vsp.sync
    // (ProcessedTickets only selects mined unspent tickets in both Go and Rust).
    mine_voting_blocks(&dcrd_rpc, 3);
    purse_rpc.wait_best_block(150, Duration::from_secs(15));
    go_rpc.wait_best_block(150, Duration::from_secs(15));

    // Stop both, switch both mock VSPs to confirmed, restart both WITH --vsp.sync!
    let _ = go_rpc.call_raw("stop", json!([]));
    let _ = purse_rpc.call_raw("stop", json!([]));
    go_guard.stop_and_wait(Duration::from_secs(15));
    purse_guard.stop_and_wait(Duration::from_secs(15));

    go_confirmed.store(true, Ordering::SeqCst);
    rust_confirmed.store(true, Ordering::SeqCst);
    let go_count_pre = mock_go.recorded_requests().len();
    let rust_count_pre = mock_rust.recorded_requests().len();

    let mut go_sync = ChildGuard::new(
        "go-vsp-sync",
        Command::new(&dcrwallet_bin)
            .arg(format!("--appdata={}", go_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={go_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={}", mock_go.url()))
            .arg(format!("--vsp.pubkey={}", mock_go.pub_key_base64()))
            .arg("--vsp.maxfee=0.2")
            .arg("--vsp.sync")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn go vsp --vsp.sync"),
    );
    let mut purse_sync = ChildGuard::new(
        "purse-vsp-sync",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={}", mock_rust.url()))
            .arg(format!("--vsp.pubkey={}", mock_rust.pub_key_base64()))
            .arg("--vsp.maxfee=0.2")
            .arg("--vsp.sync")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn purse vsp --vsp.sync"),
    );
    go_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_ready(Duration::from_secs(15));

    let go_sync_paths: Vec<String> = mock_go.recorded_requests()[go_count_pre..]
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    let rust_sync_paths: Vec<String> = mock_rust.recorded_requests()[rust_count_pre..]
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    eprintln!("[M4-3A] Go --vsp.sync requests:   {go_sync_paths:?}");
    eprintln!("[M4-3A] Rust --vsp.sync requests: {rust_sync_paths:?}");
    assert_eq!(go_sync_paths, vec!["POST /api/v3/ticketstatus"]);
    assert_eq!(rust_sync_paths, vec!["POST /api/v3/ticketstatus"]);

    let _ = go_rpc.call_raw("stop", json!([]));
    let _ = purse_rpc.call_raw("stop", json!([]));
    go_sync.stop_and_wait(Duration::from_secs(15));
    purse_sync.stop_and_wait(Duration::from_secs(15));

    // --- Scenario B: ErrFeeExpired recovery on dcr-purse (OQ2 Q12 fix) ---
    let (mock_expire, expire_confirmed) = start_scripted_vsp(true, fee_addr);
    expire_confirmed.store(true, Ordering::SeqCst);

    let expire_log = work_dir.join("purse-expire.log");
    let exp_out = fs::File::create(&expire_log).unwrap();
    let exp_err = exp_out.try_clone().unwrap();
    let mut purse_exp = ChildGuard::new(
        "purse-expire",
        Command::new(purse_bin())
            .arg(format!("--appdata={}", purse_dir.display()))
            .arg("--simnet")
            .arg("--nogrpc")
            .arg("--noservertls")
            .arg("--noclienttls")
            .arg("--debuglevel=VSPC=debug")
            .arg(format!("--rpcconnect={dcrd_rpc_addr}"))
            .arg(format!("--dcrdusername={RPC_USER}"))
            .arg(format!("--dcrdpassword={RPC_PASS}"))
            .arg(format!("--rpclisten={purse_rpc_addr}"))
            .arg(format!("--username={RPC_USER}"))
            .arg(format!("--password={RPC_PASS}"))
            .arg(format!("--pass={PRIV_PASS}"))
            .arg(format!("--vsp.url={}", mock_expire.url()))
            .arg(format!("--vsp.pubkey={}", mock_expire.pub_key_base64()))
            .arg("--vsp.maxfee=0.2")
            .stdout(Stdio::from(exp_out))
            .stderr(Stdio::from(exp_err))
            .spawn()
            .expect("spawn purse expire test"),
    );
    purse_rpc.wait_ready(Duration::from_secs(15));
    purse_rpc.wait_best_block(150, Duration::from_secs(15));

    // Purchase 1 ticket and mine 3 voting blocks so split + ticket are mined &
    // immature (making simnet fee_jitter <= 17s for fast ErrFeeExpired retry).
    purse_rpc.call("purchaseticket", json!(["default", 1, 1]));
    mine_voting_blocks(&dcrd_rpc, 3);
    purse_rpc.wait_best_block(153, Duration::from_secs(15));

    // Wait for feeaddress -> payfee (ErrFeeExpired) -> feeaddress -> payfee (200) -> ticketstatus
    // (after leading GET /api/v3/vspinfo calls).
    let exp_deadline = Instant::now() + Duration::from_secs(135);
    let mut exp_paths: Vec<String> = Vec::new();
    let mut exp_non_info: Vec<String> = Vec::new();
    while Instant::now() < exp_deadline {
        exp_paths = mock_expire
            .recorded_requests()
            .iter()
            .map(|r| format!("{} {}", r.method, r.path))
            .collect();
        exp_non_info = exp_paths
            .iter()
            .filter(|p| p.as_str() != "GET /api/v3/vspinfo")
            .cloned()
            .collect();
        if exp_non_info.len() >= 5 {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    eprintln!("[M4-3B] Rust ErrFeeExpired recovery sequence: {exp_paths:?}");
    assert!(
        exp_non_info.len() >= 5,
        "expected >= 5 non-vspinfo requests for ErrFeeExpired recovery, got {exp_paths:?}; log:\n{}",
        fs::read_to_string(&expire_log).unwrap_or_default()
    );
    assert_eq!(
        &exp_non_info[..5],
        &[
            "POST /api/v3/feeaddress",
            "POST /api/v3/payfee",
            "POST /api/v3/feeaddress",
            "POST /api/v3/payfee",
            "POST /api/v3/ticketstatus",
        ]
    );

    let _ = purse_rpc.call_raw("stop", json!([]));
    purse_exp.stop_and_wait(Duration::from_secs(15));
}
