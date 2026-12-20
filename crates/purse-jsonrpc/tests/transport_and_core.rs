// SPDX-License-Identifier: ISC
//! End-to-end integration tests for `purse-jsonrpc` transport, TLS/mTLS,
//! Basic auth, rate limits, WebSocket session semantics (OQ3), `dcrd`
//! passthrough, `help` (OQ6), `version` (OQ5), `stop`, `debuglevel`,
//! `getcurrentnet`, `walletislocked`/`walletpassphrase`/`walletlock`
//! (`QK-0137`), dead names (`-32600`), and ADR-0018 `backupwallet`.

#![allow(clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dcroxide_certgen::{CertEnv, Curve, new_ed25519_tls_cert_pair, new_tls_cert_pair};
use dcroxide_chaincfg::simnet_params;
use purse_ctx::Ctx;
use purse_jsonrpc::{
    AuthConfig, BackendKind, Loggers, PassthroughCaller, PassthroughError, Server, ServerConfig,
    StaticWalletSource, TlsConfig, VersionInfo,
};
use purse_snacl::{Limits, OsRandom};
use purse_store::{OpenOptions, verify_backup};
use purse_testutil::serde_json::{self, Value};
use purse_wallet::{Config as WalletConfig, Wallet};
use purse_wsrpc::{DialOptions, TlsOptions, dial};

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"test-priv-pass";

fn bind_ephemeral() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0")
}

fn simnet_test_wallet(dir: &std::path::Path) -> Arc<Wallet> {
    let params = simnet_params();
    let db_path = dir.join("wallet.redb");
    let store = OpenOptions::new()
        .create(&db_path)
        .expect("create wallet store");
    let seed = [0x42u8; 32];
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
    let w = Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        WalletConfig::default(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open wallet");
    Arc::new(w)
}

fn temp_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("purse-jsonrpc-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn raw_http_exchange(addr: SocketAddr, req: &[u8]) -> String {
    let mut s = TcpStream::connect(addr).expect("connect tcp");
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(req).expect("write http request");
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn http_post_json(
    addr: SocketAddr,
    auth_header: Option<&str>,
    body: &str,
) -> (u16, String, String) {
    let mut req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(a) = auth_header {
        req.push_str(&format!("Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let raw = raw_http_exchange(addr, req.as_bytes());
    let (hdrs, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = hdrs
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, hdrs.to_string(), resp_body.to_string())
}

fn ws_client_frame(opcode: u8, fin: bool, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        out.push(0x80 | (len as u8));
    } else if len <= 65535 {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

fn ws_read_server_frame(stream: &mut TcpStream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr)?;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    assert!(!masked, "server ws frames must be unmasked");
    let len7 = (hdr[1] & 0x7f) as usize;
    let len = match len7 {
        0..=125 => len7,
        126 => {
            let mut b = [0u8; 2];
            stream.read_exact(&mut b)?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            stream.read_exact(&mut b)?;
            u64::from_be_bytes(b) as usize
        }
        _ => unreachable!(),
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    Ok((opcode, payload))
}

fn ws_connect_raw(addr: SocketAddr, auth_header: Option<&str>) -> (TcpStream, String) {
    let mut s = TcpStream::connect(addr).expect("connect ws tcp");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut req = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    if let Some(a) = auth_header {
        req.push_str(&format!("Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).expect("write ws upgrade");

    let mut hdr_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !hdr_buf.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut byte).expect("read upgrade response");
        hdr_buf.push(byte[0]);
    }
    let resp = String::from_utf8_lossy(&hdr_buf).into_owned();
    (s, resp)
}

struct TestCertEnv {
    now: i64,
    seed: u8,
}

impl TestCertEnv {
    fn new(seed: u8) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        Self { now, seed }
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

struct MockLoggers {
    last: Mutex<Option<String>>,
}

impl Loggers for MockLoggers {
    fn subsystems(&self) -> Vec<String> {
        vec!["RPCS".to_string(), "WLLT".to_string()]
    }
    fn set_levels(&self, level_spec: &str) -> Result<(), String> {
        if level_spec == "badlevel" {
            return Err("unknown level".to_string());
        }
        *self.last.lock().unwrap() = Some(level_spec.to_string());
        Ok(())
    }
}

struct MockDcrd {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    block_help_cmd: Option<(
        crossbeam_channel::Sender<()>,
        crossbeam_channel::Receiver<()>,
    )>,
}

impl PassthroughCaller for MockDcrd {
    fn call_raw(
        &self,
        _ctx: &Ctx,
        method: &str,
        raw_params: &[String],
    ) -> Result<String, PassthroughError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), raw_params.to_vec()));
        match method {
            "help" if raw_params.is_empty() => Ok(r#""getblockchaininfo\ngetdifficulty""#.to_string()),
            "help" if raw_params == [r#""getblockchaininfo""#] => {
                if let Some((entered_tx, release_rx)) = &self.block_help_cmd {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                }
                Ok(r#""getblockchaininfo\n\nReturns blockchain state.""#.to_string())
            }
            "help" => Ok(r#""""#.to_string()),
            "version" => Ok(
                r#"{"dcrd":{"versionstring":"2.1.7","major":2,"minor":1,"patch":7,"prerelease":"","buildmetadata":""}}"#
                    .to_string(),
            ),
            "getdifficulty" => Ok("12345.5".to_string()),
            "failremote" => Err(PassthroughError::Rpc {
                code: -5,
                message: "block not found".to_string(),
            }),
            other => Err(PassthroughError::Rpc {
                code: -32601,
                message: format!("Method {other} not found"),
            }),
        }
    }
}

#[test]
fn oq4_refuses_clientcert_without_tls() {
    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::ClientCert;
    cfg.tls = None;
    let src = Arc::new(StaticWalletSource::new(None));
    let err = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()])
        .err()
        .expect("clientcert without TLS must be refused");
    assert!(
        err.contains("clientcert authentication requires TLS"),
        "unexpected error: {err}"
    );
}

#[test]
fn http_post_basic_auth_version_dead_names_chunked_limits_and_stop() {
    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: "alice".to_string(),
        password: "secret".to_string(),
    };
    cfg.version = VersionInfo {
        major: 0,
        minor: 1,
        patch: 0,
        prerelease: String::new(),
        build_metadata: "abcdef123".to_string(),
    };
    let mock_log = Arc::new(MockLoggers {
        last: Mutex::new(None),
    });
    cfg.loggers = Some(mock_log.clone());

    let src = Arc::new(StaticWalletSource::new(None));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    // 1. Missing auth -> 401 with exact Go WWW-Authenticate realm.
    let (status, hdrs, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":1}"#,
    );
    assert_eq!(status, 401);
    assert!(hdrs.contains(r#"WWW-Authenticate: Basic realm="dcrwallet RPC""#));
    assert!(hdrs.contains("X-Content-Type-Options: nosniff"));
    assert_eq!(body, "401 Unauthorized\n");

    // 2. Wrong auth -> 401.
    let (status, _, _) = http_post_json(
        addr,
        Some("Basic d3Jvbmc6d3Jvbmc="),
        r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":1}"#,
    );
    assert_eq!(status, 401);

    // Valid Basic header for alice:secret -> "Basic YWxpY2U6c2VjcmV0"
    let valid_auth = "Basic YWxpY2U6c2VjcmV0";

    // 3. getcurrentnet -> simnet magic (0x12141c16 = 303307798)
    let (status, hdrs, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":7}"#,
    );
    assert_eq!(status, 200);
    assert!(hdrs.contains("Content-Type: application/json"));
    assert!(hdrs.contains("Connection: close"));
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["jsonrpc"], "1.0");
    assert_eq!(v["id"], 7);
    assert!(v["error"].is_null());
    assert_eq!(v["result"], simnet_params().net.0);

    // 4. version -> ADR-0005 + OQ5 (a) VersionResult under "dcr-purse", "dcrwallet", "dcrwalletjsonrpcapi"
    let (status, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"version","params":[],"id":"v1"}"#,
    );
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["id"], "v1");
    assert_eq!(
        v["result"]["dcrwallet"]["versionstring"],
        "2.2.0-pre+dcr-purse.0.1.0"
    );
    assert_eq!(v["result"]["dcrwallet"]["major"], 2);
    assert_eq!(v["result"]["dcrwallet"]["minor"], 2);
    assert_eq!(v["result"]["dcrwallet"]["prerelease"], "pre");
    assert_eq!(v["result"]["dcrwallet"]["buildmetadata"], "dcr-purse.0.1.0");
    assert_eq!(
        v["result"]["dcrwalletjsonrpcapi"]["versionstring"],
        "11.0.0"
    );
    assert_eq!(v["result"]["dcrwalletjsonrpcapi"]["major"], 11);
    assert_eq!(v["result"]["dcr-purse"]["versionstring"], "0.1.0+abcdef123");
    assert_eq!(v["result"]["dcr-purse"]["major"], 0);
    assert_eq!(v["result"]["dcr-purse"]["minor"], 1);
    assert_eq!(v["result"]["dcr-purse"]["patch"], 0);
    assert_eq!(v["result"]["dcr-purse"]["buildmetadata"], "abcdef123");

    // 5. All 7 dead names return -32600 "Invalid request" (ADR-0012 Rule 1 / Spec 16 D4).
    for dead in [
        "getwalletinfo",
        "importwallet",
        "listaddressgroupings",
        "dumpwallet",
        "encryptwallet",
        "move",
        "setaccount",
    ] {
        let (status, _, body) = http_post_json(
            addr,
            Some(valid_auth),
            &format!(r#"{{"jsonrpc":"1.0","method":"{dead}","params":[],"id":1}}"#),
        );
        assert_eq!(status, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], -32600, "dead method {dead}");
        assert_eq!(
            v["error"]["message"], "Invalid request",
            "dead method {dead}"
        );
    }

    // 6. debuglevel show, valid, and invalid.
    let (_, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"debuglevel","params":["show"],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"], "Supported subsystems [RPCS WLLT]");

    let (_, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"debuglevel","params":["WLLT=debug"],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"], "Done.");
    assert_eq!(mock_log.last.lock().unwrap().as_deref(), Some("WLLT=debug"));

    let (_, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"debuglevel","params":["badlevel"],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -8);

    // 7. Chunked Transfer-Encoding request body works cleanly.
    let payload = r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":99}"#;
    let chunked_req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {valid_auth}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        payload.len(),
        payload
    );
    let raw = raw_http_exchange(addr, chunked_req.as_bytes());
    assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"));
    let (_, resp_body) = raw.split_once("\r\n\r\n").unwrap();
    let v: Value = serde_json::from_str(resp_body).unwrap();
    assert_eq!(v["id"], 99);
    assert_eq!(v["result"], simnet_params().net.0);

    // 8. Body > 4 MiB -> 413 Request Too Large.
    let oversized_req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {valid_auth}\r\nContent-Length: 4194305\r\n\r\n"
    );
    let raw = raw_http_exchange(addr, oversized_req.as_bytes());
    assert!(raw.starts_with("HTTP/1.1 413 Request Entity Too Large\r\n"));
    assert!(raw.ends_with("413 Request Too Large\n"));

    // 9. HTTP POST authenticate is dropped (empty 200 OK).
    let (status, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"authenticate","params":["alice","secret"],"id":1}"#,
    );
    assert_eq!(status, 200);
    assert!(body.is_empty());

    // 10. HTTP POST stop returns "dcrwallet stopping" (NO trailing period) and signals shutdown.
    let (status, _, body) = http_post_json(
        addr,
        Some(valid_auth),
        r#"{"jsonrpc":"1.0","method":"stop","params":[],"id":42}"#,
    );
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"], "dcrwallet stopping");
    assert!(
        srv.request_process_shutdown()
            .recv_timeout(Duration::from_secs(2))
            .is_ok()
    );

    srv.stop();
}

#[test]
fn oq4_zero_client_limit_returns_429() {
    let mut cfg = ServerConfig::new(simnet_params());
    cfg.max_post_clients = 0;
    cfg.max_websocket_clients = 0;
    let src = Arc::new(StaticWalletSource::new(None));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let (status, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":1}"#,
    );
    assert_eq!(status, 429);
    assert_eq!(body, "429 Too Many Requests\n");

    let (_, resp) = ws_connect_raw(addr, None);
    assert!(resp.starts_with("HTTP/1.1 429 Too Many Requests\r\n"));

    srv.stop();
}

#[test]
fn websocket_auth_ping_fragmentation_oq3_and_stop() {
    let tmp = temp_test_dir("ws");
    let w = simnet_test_wallet(&tmp);
    w.unlock(PRIV_PASS, None).unwrap();
    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: "bob".to_string(),
        password: "pw".to_string(),
    };
    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    // 1. Invalid Authorization header on /ws -> 401 before upgrade.
    let (_, resp) = ws_connect_raw(addr, Some("Basic YmFkOmJhZA=="));
    assert!(resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

    // 2. Unauthenticated upgrade -> wrong authenticate -> server sends RFC 6455 close frame (OQ3 Q3).
    let (mut ws, resp) = ws_connect_raw(addr, None);
    assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
    let bad_auth = br#"{"jsonrpc":"1.0","method":"authenticate","params":["bob","nope"],"id":1}"#;
    ws.write_all(&ws_client_frame(0x1, true, bad_auth, [1, 2, 3, 4]))
        .unwrap();
    let (op, _) = ws_read_server_frame(&mut ws).expect("expected close frame");
    assert_eq!(
        op, 0x8,
        "OQ3 Q3: server must send RFC 6455 close frame on auth failure"
    );

    // 3. Unauthenticated upgrade -> valid authenticate -> bare response -> ping/pong -> fragmented msg -> OQ3 Q9 invalid id -> stop.
    let (mut ws, resp) = ws_connect_raw(addr, None);
    assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));

    let ok_auth = br#"{"jsonrpc":"1.0","method":"authenticate","params":["bob","pw"],"id":1}"#;
    ws.write_all(&ws_client_frame(0x1, true, ok_auth, [9, 8, 7, 6]))
        .unwrap();
    let (op, payload) = ws_read_server_frame(&mut ws).unwrap();
    assert_eq!(op, 0x1);
    let txt = String::from_utf8(payload).unwrap();
    // Bare makeResponse emits "jsonrpc":"" matching Go's dcrjson.Response.
    assert_eq!(txt, r#"{"jsonrpc":"","result":null,"error":null,"id":1}"#);

    // Ping -> Pong echo.
    ws.write_all(&ws_client_frame(0x9, true, b"hello", [1, 1, 1, 1]))
        .unwrap();
    let (op, payload) = ws_read_server_frame(&mut ws).unwrap();
    assert_eq!(op, 0xA);
    assert_eq!(payload, b"hello");

    // Fragmented message across two frames (opcode 0x1 FIN=0, then opcode 0x0 FIN=1).
    let frag_msg = br#"{"jsonrpc":"1.0","method":"walletislocked","params":[],"id":2}"#;
    let mid = frag_msg.len() / 2;
    ws.write_all(&ws_client_frame(0x1, false, &frag_msg[..mid], [2, 2, 2, 2]))
        .unwrap();
    ws.write_all(&ws_client_frame(0x0, true, &frag_msg[mid..], [3, 3, 3, 3]))
        .unwrap();
    let (op, payload) = ws_read_server_frame(&mut ws).unwrap();
    assert_eq!(op, 0x1);
    let v: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(v["id"], 2);
    assert_eq!(v["result"], false);

    // OQ3 (a) Q9: invalid id type ("id":true) on mutating `walletlock` is rejected
    // with -32600 BEFORE executing handler -> wallet MUST stay unlocked!
    let bad_id_lock = br#"{"jsonrpc":"1.0","method":"walletlock","params":[],"id":true}"#;
    ws.write_all(&ws_client_frame(0x1, true, bad_id_lock, [4, 4, 4, 4]))
        .unwrap();
    let (op, payload) = ws_read_server_frame(&mut ws).unwrap();
    assert_eq!(op, 0x1);
    let v: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(v["error"]["code"], -32600);
    assert!(
        w.unlocked(),
        "OQ3 Q9: walletlock must NOT execute on invalid id"
    );

    // WebSocket `stop` returns bare response with trailing period + RFC 6455 close frame.
    let stop_msg = br#"{"jsonrpc":"1.0","method":"stop","params":[],"id":9}"#;
    ws.write_all(&ws_client_frame(0x1, true, stop_msg, [5, 5, 5, 5]))
        .unwrap();
    let (op, payload) = ws_read_server_frame(&mut ws).unwrap();
    assert_eq!(op, 0x1);
    assert_eq!(
        String::from_utf8(payload).unwrap(),
        r#"{"jsonrpc":"","result":"dcrwallet stopping.","error":null,"id":9}"#
    );
    let (op, _) = ws_read_server_frame(&mut ws).expect("expected close frame after stop");
    assert_eq!(op, 0x8);
    assert!(
        srv.request_process_shutdown()
            .recv_timeout(Duration::from_secs(2))
            .is_ok()
    );

    srv.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn tls_websocket_interop_with_purse_wsrpc_and_mtls_clientcert() {
    // 1. Ed25519 self-signed server cert + Basic auth over WSS using purse-wsrpc::dial!
    let mut env = TestCertEnv::new(7);
    let until = env.now + 86_400;
    let pair = new_ed25519_tls_cert_pair(
        &mut env,
        "dcr-purse-test",
        until,
        &["127.0.0.1".to_string()],
    )
    .expect("generate ed25519 cert");

    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: "u".to_string(),
        password: "p".to_string(),
    };
    cfg.tls = Some(TlsConfig::from_pem(&pair.cert, &pair.key, None, false).unwrap());
    let src = Arc::new(StaticWalletSource::new(None));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let url = format!("wss://127.0.0.1:{}/ws", addr.port());
    let opts = DialOptions {
        tls: Some(TlsOptions {
            ca_pem: pair.cert.clone(),
            client_cert_pem: Vec::new(),
            client_key_pem: Vec::new(),
        }),
        basic_auth: Some(("u".to_string(), "p".to_string())),
        ..DialOptions::default()
    };
    let client = dial(&Ctx::background(), &url, opts).expect("wss dial to purse-jsonrpc");
    let net: u32 = client
        .call(&Ctx::background(), "getcurrentnet", &[])
        .expect("getcurrentnet over WSS");
    assert_eq!(net, simnet_params().net.0);
    client.close();
    srv.stop();

    // 2. P-256 server cert with clientcert mTLS required (no client cert -> handshake fails;
    //    self-signed client cert in ClientCaPool -> handshake succeeds!).
    let mut env2 = TestCertEnv::new(11);
    let until2 = env2.now + 86_400;
    let srv_pair = new_tls_cert_pair(
        &mut env2,
        Curve::P256,
        "dcr-purse-srv",
        until2,
        &["127.0.0.1".to_string()],
    )
    .expect("generate server p256 cert");
    let mut env3 = TestCertEnv::new(19);
    let until3 = env3.now + 86_400;
    let cli_pair = new_tls_cert_pair(
        &mut env3,
        Curve::P256,
        "dcr-purse-cli",
        until3,
        &["127.0.0.1".to_string()],
    )
    .expect("generate client p256 cert");

    let mut cfg_mtls = ServerConfig::new(simnet_params());
    cfg_mtls.auth = AuthConfig::ClientCert;
    cfg_mtls.tls = Some(
        TlsConfig::from_pem(&srv_pair.cert, &srv_pair.key, Some(&cli_pair.cert), true).unwrap(),
    );
    let src_mtls = Arc::new(StaticWalletSource::new(None));
    let srv_mtls = Server::start(
        Ctx::background(),
        cfg_mtls,
        src_mtls,
        vec![bind_ephemeral()],
    )
    .unwrap();
    let addr_mtls = srv_mtls.listen_addrs()[0];
    let url_mtls = format!("wss://127.0.0.1:{}/ws", addr_mtls.port());

    // Without client cert -> TLS handshake must fail!
    let opts_no_cli = DialOptions {
        tls: Some(TlsOptions {
            ca_pem: srv_pair.cert.clone(),
            client_cert_pem: Vec::new(),
            client_key_pem: Vec::new(),
        }),
        ..DialOptions::default()
    };
    assert!(
        dial(&Ctx::background(), &url_mtls, opts_no_cli).is_err(),
        "mTLS server must reject connection without client cert"
    );

    // With valid client cert -> succeeds without Basic auth!
    let opts_with_cli = DialOptions {
        tls: Some(TlsOptions {
            ca_pem: srv_pair.cert.clone(),
            client_cert_pem: cli_pair.cert.clone(),
            client_key_pem: cli_pair.key.clone(),
        }),
        ..DialOptions::default()
    };
    let cli = dial(&Ctx::background(), &url_mtls, opts_with_cli).expect("mTLS dial");
    let net: u32 = cli
        .call(&Ctx::background(), "getcurrentnet", &[])
        .expect("getcurrentnet over mTLS");
    assert_eq!(net, simnet_params().net.0);
    cli.close();
    srv_mtls.stop();
}

#[test]
fn passthrough_help_oq6_lock_free_and_version_merge() {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let dcrd = Arc::new(MockDcrd {
        calls: Mutex::new(Vec::new()),
        block_help_cmd: Some((entered_tx, release_rx)),
    });

    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(StaticWalletSource::new(None).with_passthrough(dcrd.clone()));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    // 1. Passthrough unknown method -> forwarded verbatim to dcrd.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"getdifficulty","params":[],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"], 12345.5);

    // 2. Remote dcrd RPCError code/message preserved verbatim.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"failremote","params":[],"id":2}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -5);
    assert_eq!(v["error"]["message"], "block not found");

    // 3. `version` merges dcrd + dcr-purse + dcrwallet + dcrwalletjsonrpcapi.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"version","params":[],"id":3}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["dcrd"]["versionstring"], "2.1.7");
    assert_eq!(v["result"]["dcr-purse"]["versionstring"], "0.1.0");
    assert_eq!(
        v["result"]["dcrwallet"]["versionstring"],
        "2.2.0-pre+dcr-purse.0.1.0"
    );

    // 4. `help` prepends chain server usage and excludes backupwallet.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"help","params":[],"id":4}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    let usage = v["result"].as_str().unwrap();
    assert!(usage.starts_with("Chain server usage:\n\ngetblockchaininfo\ngetdifficulty\n\nWallet server usage (overrides chain requests):\n\n"));
    assert!(!usage.contains("backupwallet"));

    // 5. OQ6 (a) / Q-B41: help cache mutex is released before forwarding
    //    `help "getblockchaininfo"` to dcrd, so concurrent `help "getbalance"`
    //    completes immediately while dcrd blocks!
    let h = thread::spawn(move || {
        http_post_json(
            addr,
            None,
            r#"{"jsonrpc":"1.0","method":"help","params":["getblockchaininfo"],"id":5}"#,
        )
    });
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("dcrd help call entered");

    let (_, _, fast_body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"help","params":["getbalance"],"id":6}"#,
    );
    let fv: Value = serde_json::from_str(&fast_body).unwrap();
    assert!(fv["result"].as_str().unwrap().starts_with("getbalance"));

    release_tx.send(()).unwrap();
    let (_, _, slow_body) = h.join().unwrap();
    let sv: Value = serde_json::from_str(&slow_body).unwrap();
    assert!(
        sv["result"]
            .as_str()
            .unwrap()
            .starts_with("getblockchaininfo")
    );

    // 6. Unknown method with no dcrd help -> -8.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"help","params":["nosuchcmd"],"id":7}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -8);
    assert_eq!(v["error"]["message"], r#"no help for method "nosuchcmd""#);

    srv.stop();

    // 7. SPV backend -> passthrough returns exact Go error text.
    let cfg_spv = ServerConfig::new(simnet_params());
    let src_spv = Arc::new(StaticWalletSource::new(None).with_backend_kind(BackendKind::Spv));
    let srv_spv =
        Server::start(Ctx::background(), cfg_spv, src_spv, vec![bind_ephemeral()]).unwrap();
    let (_, _, body) = http_post_json(
        srv_spv.listen_addrs()[0],
        None,
        r#"{"jsonrpc":"1.0","method":"getdifficulty","params":[],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -9);
    assert_eq!(
        v["error"]["message"],
        "RPC passthrough requires dcrd RPC synchronization"
    );
    srv_spv.stop();
}

#[test]
fn wallet_lock_passphrase_qk0137_and_adr0018_backupwallet() {
    let tmp = temp_test_dir("backup");
    let w = simnet_test_wallet(&tmp);
    let backup_dir = tmp.join("backups");
    let scratch_dir = tmp.join("scratch");
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backup_dir(backup_dir.clone())
            .with_fixed_time_nanos(1_700_000_000_000_000_000),
    );
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    // 1. Initially locked.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletislocked","params":[],"id":1}"#,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["result"],
        true
    );

    // 2. Wrong passphrase -> -14.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletpassphrase","params":["wrong",0],"id":2}"#,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        -14
    );

    // 3. Timed unlock (1s) -> walletlock -> indefinite unlock -> QK-0137 ensures
    //    the cancelled 1s timer does NOT re-lock the wallet!
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletpassphrase","params":["test-priv-pass",1],"id":3}"#,
    );
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());

    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletlock","params":[],"id":4}"#,
    );
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());

    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletpassphrase","params":["test-priv-pass",0],"id":5}"#,
    );
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());

    thread::sleep(Duration::from_millis(1200));
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletislocked","params":[],"id":6}"#,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["result"],
        false,
        "QK-0137: cancelled 1s unlock timer must not re-lock wallet"
    );

    // 4. ADR-0018 backupwallet: invalid names refused with -8.
    for bad in ["", "../escape.redb", "sub/file.redb", ".hidden", ".partial"] {
        let (_, _, body) = http_post_json(
            addr,
            None,
            &format!(r#"{{"jsonrpc":"1.0","method":"backupwallet","params":["{bad}"],"id":10}}"#),
        );
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], -8, "expected -8 for bad name {bad:?}");
    }

    // 5. ADR-0018 backupwallet: valid name writes atomic compacted snapshot and
    //    returns its absolute path; verify_backup validates it cleanly.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"backupwallet","params":["snap1.redb"],"id":11}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["error"].is_null(), "backupwallet failed: {v}");
    let written = PathBuf::from(v["result"].as_str().unwrap());
    assert!(
        written.is_absolute(),
        "backupwallet must return absolute path"
    );
    assert!(written.exists(), "backup file must exist");

    let verified = verify_backup(&written, &scratch_dir, Some("simnet"))
        .expect("verify_backup must succeed on backupwallet output");
    let rec = verified.record.expect("backup record present");
    assert_eq!(rec.network(), "simnet");
    assert_eq!(rec.version(), "0.1.0");
    assert_eq!(rec.time(), 1_700_000_000_000_000_000);

    // 6. Calling backupwallet again with the same name is refused with -8.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"backupwallet","params":["snap1.redb"],"id":12}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -8);

    srv.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn backupwallet_creates_private_dir_and_refuses_broken_symlink() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = temp_test_dir("backup-perm");
    let w = simnet_test_wallet(&tmp);
    let backup_dir = tmp.join("backups");

    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backup_dir(backup_dir.clone())
            .with_fixed_time_nanos(1_700_000_000_000_000_000),
    );
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"backupwallet","params":["snap1.redb"],"id":1}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["error"].is_null(), "backupwallet failed: {v}");

    let mode = std::fs::metadata(&backup_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "backups directory must be created with mode 0o700, got 0o{mode:03o}"
    );

    // Pre-existing broken symlink at target name must return -8 (INVALID_PARAMETER),
    // not -4 (WALLET).
    let broken = backup_dir.join("broken.redb");
    std::os::unix::fs::symlink(backup_dir.join("nonexistent-target"), &broken).unwrap();
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"backupwallet","params":["broken.redb"],"id":2}"#,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["error"]["code"], -8,
        "broken symlink at backup destination must return INVALID_PARAMETER (-8), got {v}"
    );

    srv.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn backupwallet_refuses_concurrent_backup_and_aborts_on_shutdown() {
    let tmp = temp_test_dir("backup-conc");
    let w = simnet_test_wallet(&tmp);
    // Populate enough rows so each backup copy+compaction takes tens of ms,
    // ensuring two simultaneous JSON-RPC backupwallet calls reliably overlap.
    w.store()
        .update(|tx| -> Result<(), purse_store::Error> {
            let hdr = purse_store::HeaderBytes([0x55u8; 180]);
            for i in 0u32..4_000 {
                let mut h = [0u8; 32];
                h[..4].copy_from_slice(&i.to_le_bytes());
                h[31] = 0xAA;
                tx.put::<purse_store::HeadersDetached>(&purse_store::Hash32(h), &hdr)?;
            }
            Ok(())
        })
        .expect("populate detached headers");

    let backup_dir = tmp.join("backups");
    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backup_dir(backup_dir.clone())
            .with_fixed_time_nanos(1_700_000_000_000_000_000),
    );
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let h1 = thread::spawn(move || {
        b1.wait();
        http_post_json(
            addr,
            None,
            r#"{"jsonrpc":"1.0","method":"backupwallet","params":["conc1.redb"],"id":1}"#,
        )
    });
    let b2 = Arc::clone(&barrier);
    let h2 = thread::spawn(move || {
        b2.wait();
        http_post_json(
            addr,
            None,
            r#"{"jsonrpc":"1.0","method":"backupwallet","params":["conc2.redb"],"id":2}"#,
        )
    });
    let (_, _, body1) = h1.join().unwrap();
    let (_, _, body2) = h2.join().unwrap();
    let v1: Value = serde_json::from_str(&body1).unwrap();
    let v2: Value = serde_json::from_str(&body2).unwrap();

    let results = [&v1, &v2];
    let ok_count = results.iter().filter(|v| v["error"].is_null()).count();
    let busy_count = results
        .iter()
        .filter(|v| {
            v["error"]["code"] == -8
                && v["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("a backup is already running"))
        })
        .count();
    assert_eq!(
        (ok_count, busy_count),
        (1, 1),
        "expected one backup to succeed and concurrent caller to immediately fail with -8 'a backup is already running'; got v1={v1}, v2={v2}"
    );
    srv.stop();

    // Shutdown cancellation via base_ctx must abort an in-flight backup unpublished.
    let (base_ctx, base_cancel) = Ctx::background().with_cancel();
    let cfg2 = ServerConfig::new(simnet_params());
    let src2 = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backup_dir(backup_dir.clone())
            .with_fixed_time_nanos(1_700_000_000_000_000_000),
    );
    let srv2 = Server::start(base_ctx, cfg2, src2, vec![bind_ephemeral()]).unwrap();
    let addr2 = srv2.listen_addrs()[0];
    base_cancel.cancel();

    let (_, _, stop_body) = http_post_json(
        addr2,
        None,
        r#"{"jsonrpc":"1.0","method":"backupwallet","params":["stopped.redb"],"id":3}"#,
    );
    let sv: Value = serde_json::from_str(&stop_body).unwrap();
    assert_eq!(
        sv["error"]["code"], -4,
        "shutdown-interrupted backup must fail with -4, got {sv}"
    );
    assert!(
        sv["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("backup stopped")),
        "expected 'backup stopped' error message, got {sv}"
    );
    assert!(
        !backup_dir.join("stopped.redb").exists(),
        "stopped backup must not be published"
    );

    srv2.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(target_os = "linux")]
#[test]
fn walletpassphrase_cancels_sleeping_timeout_threads_on_lock() {
    fn count_timeout_threads() -> usize {
        let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
            return 0;
        };
        entries
            .flatten()
            .filter(|e| {
                std::fs::read_to_string(e.path().join("comm"))
                    .ok()
                    .is_some_and(|c| {
                        let name = c.trim();
                        name == "wallet-unlock-t" || name == "wallet-timeout-"
                    })
            })
            .count()
    }

    let tmp = temp_test_dir("unlock-timeout-threads");
    let w = simnet_test_wallet(&tmp);
    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let before_timeout_threads = count_timeout_threads();

    // Initial timed unlock (1 scrypt derivation), followed by 20 fast in-memory
    // timed re-unlocks that replace and cancel each prior 3600s timeout, then lock.
    for i in 0..21 {
        let (_, _, body) = http_post_json(
            addr,
            None,
            &format!(
                r#"{{"jsonrpc":"1.0","method":"walletpassphrase","params":["test-priv-pass",3600],"id":{}}}"#,
                10 + i
            ),
        );
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());
    }
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletlock","params":[],"id":99}"#,
    );
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());

    // Unlock indefinitely, then call walletpassphrase with a long timeout 10 times;
    // ignored duration timeouts must not spawn sleeping drain threads.
    let (_, _, body) = http_post_json(
        addr,
        None,
        r#"{"jsonrpc":"1.0","method":"walletpassphrase","params":["test-priv-pass",0],"id":100}"#,
    );
    assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());
    for i in 0..10 {
        let (_, _, body) = http_post_json(
            addr,
            None,
            &format!(
                r#"{{"jsonrpc":"1.0","method":"walletpassphrase","params":["test-priv-pass",3600],"id":{}}}"#,
                101 + i
            ),
        );
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_null());
    }

    thread::sleep(Duration::from_millis(150));
    let after_timeout_threads = count_timeout_threads();
    let delta = after_timeout_threads.saturating_sub(before_timeout_threads);
    assert!(
        delta < 3,
        "cancelled/ignored walletpassphrase timeouts leaked OS threads: before={before_timeout_threads}, after={after_timeout_threads}, delta={delta}"
    );

    srv.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn websocket_rejects_bad_opcode_and_overlimit_fragment_headers_before_reading_payload() {
    let cfg = ServerConfig::new(simnet_params());
    let src = Arc::new(StaticWalletSource::new(None));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    fn make_header_only(opcode: u8, fin: bool, payload_len: u64, mask: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(14);
        out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
        out.push(0x80 | 127);
        out.extend_from_slice(&payload_len.to_be_bytes());
        out.extend_from_slice(&mask);
        out
    }

    fn assert_prompt_close(ws: &mut TcpStream, what: &str) {
        let mut buf = [0u8; 64];
        let mut first = true;
        loop {
            match ws.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    if first {
                        // Server may send an RFC 6455 Close frame (opcode 0x8) before EOF.
                        assert_eq!(
                            buf[0] & 0x0f,
                            0x8,
                            "{what}: expected Close frame or EOF, got {n} bytes starting with 0x{:02x}",
                            buf[0]
                        );
                        first = false;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return;
                }
                Err(e) => {
                    panic!("{what}: expected immediate disconnect before payload, got {e:?}");
                }
            }
        }
    }

    // 1. Unknown opcode 0x3 declaring 4 MiB payload with ZERO payload bytes sent:
    //    server must reject on the header and close immediately without blocking.
    {
        let (mut ws, resp) = ws_connect_raw(addr, None);
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        ws.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let hdr = make_header_only(0x3, true, 4_194_304, [1, 2, 3, 4]);
        ws.write_all(&hdr).unwrap();
        assert_prompt_close(&mut ws, "unknown opcode 0x3 header");
    }

    // 2. Valid 2.5 MiB non-final fragment followed by a continuation header declaring
    //    another 2.5 MiB (> 4 MiB MAX_WS_MESSAGE_SIZE) with ZERO continuation payload:
    //    server must reject on the continuation header immediately without blocking.
    {
        let (mut ws, resp) = ws_connect_raw(addr, None);
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        ws.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let first_payload = vec![b'x'; 2_500_000];
        let first_frame = ws_client_frame(0x2, false, &first_payload, [5, 6, 7, 8]);
        ws.write_all(&first_frame).unwrap();
        let cont_hdr = make_header_only(0x0, true, 2_500_000, [9, 10, 11, 12]);
        ws.write_all(&cont_hdr).unwrap();
        assert_prompt_close(&mut ws, "over-limit continuation header");
    }

    srv.stop();
}

/// Regression test for macOS CI failure: when a TLS 1.3 mTLS client sends its
/// final handshake flight (`Certificate`, `CertificateVerify`, `Finished`) and
/// its first encrypted HTTP request coalesced in one TCP segment,
/// `dcroxide_gotls::handshake` decrypts the HTTP request into `conn.reader()`.
/// `TransportReader::Tls` must drain that buffered plaintext before blocking on
/// `TcpStream::read`.
#[test]
fn tls13_coalesced_mtls_handshake_and_http_request() {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::verify_tls13_signature;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
    use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};

    #[derive(Debug)]
    struct PinnedCertVerifier {
        expected: Vec<u8>,
        algs: rustls::crypto::WebPkiSupportedAlgorithms,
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
            if end_entity.as_ref() == self.expected.as_slice() {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("unexpected cert".to_string()))
            }
        }
        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("tls12 not used".to_string()))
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

    let mut env_srv = TestCertEnv::new(41);
    let until_srv = env_srv.now + 86_400;
    let srv_pair = new_tls_cert_pair(
        &mut env_srv,
        Curve::P256,
        "dcr-purse-srv-coalesced",
        until_srv,
        &["127.0.0.1".to_string()],
    )
    .expect("generate server p256 cert");

    let mut env_cli = TestCertEnv::new(43);
    let until_cli = env_cli.now + 86_400;
    let cli_pair = new_tls_cert_pair(
        &mut env_cli,
        Curve::P256,
        "dcr-purse-cli-coalesced",
        until_cli,
        &["127.0.0.1".to_string()],
    )
    .expect("generate client p256 cert");

    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::ClientCert;
    cfg.tls = Some(
        TlsConfig::from_pem(&srv_pair.cert, &srv_pair.key, Some(&cli_pair.cert), true).unwrap(),
    );
    let src = Arc::new(StaticWalletSource::new(None));
    let srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).unwrap();
    let addr = srv.listen_addrs()[0];

    let srv_cert = CertificateDer::from_pem_slice(&srv_pair.cert).expect("parse srv cert");
    let cli_cert = CertificateDer::from_pem_slice(&cli_pair.cert).expect("parse cli cert");
    let cli_key = PrivateKeyDer::from_pem_slice(&cli_pair.key).expect("parse cli key");
    let provider = Arc::new(dcroxide_tlscrypto::default_provider());
    let verifier = Arc::new(PinnedCertVerifier {
        expected: srv_cert.as_ref().to_vec(),
        algs: provider.signature_verification_algorithms,
    });

    let client_cfg = Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("tls 1.3")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![cli_cert], cli_key)
            .expect("client auth cert"),
    );

    let server_name = ServerName::try_from("127.0.0.1").expect("ip server name");
    let mut conn = ClientConnection::new(client_cfg, server_name).expect("client conn");
    let mut tcp = TcpStream::connect(addr).expect("connect");
    let _ = tcp.set_nodelay(true);
    tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(3))).unwrap();

    // 1. Send ClientHello.
    while conn.wants_write() {
        conn.write_tls(&mut tcp).expect("write ClientHello");
    }
    // 2. Read server's TLS 1.3 flight until client finishes handshaking,
    //    WITHOUT flushing the client's final flight yet.
    while conn.is_handshaking() {
        let n = conn.read_tls(&mut tcp).expect("read server flight");
        assert!(n > 0, "unexpected EOF during TLS handshake");
        conn.process_new_packets().expect("process server flight");
    }
    assert!(
        conn.wants_write(),
        "TLS 1.3 client must still have final flight queued"
    );

    // 3. Queue the HTTP POST request BEFORE writing the client's final TLS
    //    flight, then flush both in one single TCP write so the server's
    //    handshake read receives Finished + application data together.
    let body = r#"{"jsonrpc":"1.0","method":"getcurrentnet","params":[],"id":77}"#;
    let http_req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    conn.writer()
        .write_all(http_req.as_bytes())
        .expect("queue HTTP POST");

    let mut coalesced = Vec::new();
    while conn.wants_write() {
        conn.write_tls(&mut coalesced).expect("serialize coalesced");
    }
    tcp.write_all(&coalesced)
        .expect("send coalesced Finished + HTTP POST");

    // 4. Read the HTTP response — must succeed immediately without hanging for
    //    RPC_READ_TIMEOUT (10 s).
    let mut tls_stream = rustls::Stream::new(&mut conn, &mut tcp);
    let mut resp = Vec::new();
    let _ = tls_stream.read_to_end(&mut resp);
    let resp_str = String::from_utf8_lossy(&resp);
    let (head, resp_body) = resp_str
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid coalesced TLS HTTP response: {resp_str:?}"));
    assert!(head.starts_with("HTTP/1.1 200 OK"), "head={head:?}");
    let v: Value = serde_json::from_str(resp_body).expect("json body");
    assert_eq!(v["result"], simnet_params().net.0);
    assert_eq!(v["id"], 77);

    srv.stop();
}
