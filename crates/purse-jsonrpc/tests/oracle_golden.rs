// SPDX-License-Identifier: ISC
//! Live raw-byte golden-capture differential tests comparing `purse-jsonrpc`
//! against upstream `decred.org/dcrwallet/v5/internal/rpc/jsonrpc.Server`
//! (`tools/oracle/cmd/jsonrpc`, parity pin `54b85b33`).

#![allow(clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dcroxide_chaincfg::{mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::decode_address;
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType};
use purse_ctx::Ctx;
use purse_dcrutil::{Amount, SignatureType, Wif};
use purse_jsonrpc::{AuthConfig, Loggers, Server, ServerConfig, StaticWalletSource, WalletSource};
use purse_snacl::{Limits, OsRandom};
use purse_store::OpenOptions;
use purse_testutil::serde_json::{self, Value, json};
use purse_testutil::{Oracle, oracle_or_skip};
use purse_wallet::{Config as WalletConfig, Wallet, current_agendas};

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";

fn bind_ephemeral() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0")
}

fn temp_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "purse-jsonrpc-golden-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct TestLoggers {
    subsystems: Vec<String>,
}

impl Loggers for TestLoggers {
    fn subsystems(&self) -> Vec<String> {
        self.subsystems.clone()
    }

    fn set_levels(&self, level_spec: &str) -> Result<(), String> {
        if level_spec == "invalid" {
            return Err(format!("invalid level \"{level_spec}\""));
        }
        Ok(())
    }
}

/// Raw HTTP POST returning `(status_line, raw_headers, raw_body)`.
fn post_raw(addr: SocketAddr, body: &str, auth_header: Option<&str>) -> (String, String, String) {
    let mut req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(auth) = auth_header {
        req.push_str(&format!("Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    let mut s = TcpStream::connect(addr).expect("connect tcp");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(req.as_bytes()).expect("write http");
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf).into_owned();
    let (head, resp_body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid HTTP response from {addr}: {raw:?}"));
    let status_line = head.lines().next().unwrap_or("").to_string();
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let body_out = if is_chunked {
        decode_chunked_body(resp_body)
    } else {
        resp_body.to_string()
    };
    (status_line, head.to_string(), body_out)
}

fn decode_chunked_body(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size_line, rest)) = s.split_once("\r\n") {
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(size_hex, 16).expect("valid chunk hex size");
        if len == 0 {
            break;
        }
        out.push_str(&rest[..len]);
        s = &rest[len + 2..];
    }
    out
}

fn post_rpc_raw(addr: SocketAddr, method: &str, params_json: &str, auth: Option<&str>) -> String {
    let body = format!(r#"{{"jsonrpc":"1.0","id":1,"method":"{method}","params":{params_json}}}"#);
    let (status, _headers, resp_body) = post_raw(addr, &body, auth);
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "expected HTTP 200 for {method}({params_json}) from {addr}, got {status}: {resp_body}"
    );
    resp_body
}

/// Assert raw response bytes match Go byte-for-byte (normalizing only trailing
/// newline, since Go's `json.Marshal` omits trailing newline while both emit
/// compact JSON).
fn assert_raw_eq(
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    method: &str,
    params_json: &str,
    auth: Option<&str>,
) -> Value {
    let go_raw = post_rpc_raw(go_addr, method, params_json, auth);
    let rust_raw = post_rpc_raw(rust_addr, method, params_json, auth);
    assert_eq!(
        rust_raw, go_raw,
        "raw-byte mismatch for {method}({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    serde_json::from_str(&rust_raw).expect("valid json")
}

/// Assert error code matches Go exactly (used where stdlib/wire leaf text is
/// best-effort per ADR-0011).
fn assert_err_code_eq(
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    method: &str,
    params_json: &str,
    auth: Option<&str>,
) -> (Value, Value) {
    let go_raw = post_rpc_raw(go_addr, method, params_json, auth);
    let rust_raw = post_rpc_raw(rust_addr, method, params_json, auth);
    let go_v: Value = serde_json::from_str(&go_raw).expect("go json");
    let rust_v: Value = serde_json::from_str(&rust_raw).expect("rust json");
    assert!(
        !go_v["error"].is_null() && !rust_v["error"].is_null(),
        "expected error on both sides for {method}({params_json}):\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    assert_eq!(
        rust_v["error"]["code"], go_v["error"]["code"],
        "error code mismatch for {method}({params_json}):\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    (go_v, rust_v)
}

fn ws_connect_and_exchange(addr: SocketAddr, messages: &[&str]) -> Vec<String> {
    let mut s = TcpStream::connect(addr).expect("ws connect");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    s.write_all(req.as_bytes()).unwrap();
    let mut hdr_buf = Vec::new();
    let mut b = [0u8; 1];
    while !hdr_buf.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        hdr_buf.push(b[0]);
    }
    let hdr_str = String::from_utf8_lossy(&hdr_buf);
    assert!(
        hdr_str.starts_with("HTTP/1.1 101"),
        "ws upgrade failed: {hdr_str}"
    );

    let mut replies = Vec::with_capacity(messages.len());
    for msg in messages {
        ws_write_masked_text(&mut s, msg.as_bytes());
        replies.push(ws_read_text(&mut s));
    }
    replies
}

fn ws_write_masked_text(s: &mut TcpStream, payload: &[u8]) {
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x81); // FIN + Text
    if payload.len() < 126 {
        frame.push(0x80 | (payload.len() as u8));
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[i % 4]);
    }
    s.write_all(&frame).unwrap();
}

fn ws_read_text(s: &mut TcpStream) -> String {
    let mut hdr = [0u8; 2];
    s.read_exact(&mut hdr).unwrap();
    let opcode = hdr[0] & 0x0f;
    assert_eq!(opcode, 1, "expected ws text frame, got opcode {opcode}");
    let mut len = (hdr[1] & 0x7f) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        s.read_exact(&mut ext).unwrap();
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        s.read_exact(&mut ext).unwrap();
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut payload = vec![0u8; len];
    s.read_exact(&mut payload).unwrap();
    String::from_utf8(payload).unwrap()
}

fn basic_auth_header(user: &str, pass: &str) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let raw = format!("{user}:{pass}");
    let input = raw.as_bytes();
    let mut out = String::from("Basic ");
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
        out.push(B64[(n & 63) as usize] as char);
        i += 3;
    }
    match input.len() - i {
        1 => {
            let n = (input[i] as u32) << 16;
            out.push(B64[((n >> 18) & 63) as usize] as char);
            out.push(B64[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
            out.push(B64[((n >> 18) & 63) as usize] as char);
            out.push(B64[((n >> 12) & 63) as usize] as char);
            out.push(B64[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn go_start(oracle: &mut Oracle, args: Value) -> (i64, SocketAddr) {
    let resp = oracle.call("start", args);
    let sid = resp["session_id"].as_i64().expect("session_id");
    let addr: SocketAddr = resp["addr"].as_str().expect("addr").parse().unwrap();
    (sid, addr)
}

fn go_stop(oracle: &mut Oracle, sid: i64) {
    let _ = oracle.call("stop", json!({ "session_id": sid }));
}

fn create_rust_simnet_wallet(dir: &Path, seed: &[u8; 32]) -> Arc<Wallet> {
    let params = simnet_params();
    let store = OpenOptions::new()
        .create(&dir.join("wallet.redb"))
        .expect("create store");
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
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
    .expect("open wallet");
    Arc::new(w)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[test]
fn golden_unloaded_transport_auth_help_version_dead_names() {
    let Some(mut oracle) = oracle_or_skip("jsonrpc") else {
        return;
    };

    let subs = vec!["WLLT".to_string(), "RPCS".to_string()];
    let (go_sid, go_addr) = go_start(
        &mut oracle,
        json!({
            "db_dir": "",
            "network": "simnet",
            "load_wallet": false,
            "auth_user": "alice",
            "auth_pass": "secret-pass",
            "subsystems": subs,
        }),
    );

    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: "alice".to_string(),
        password: "secret-pass".to_string(),
    };
    cfg.loggers = Some(Arc::new(TestLoggers { subsystems: subs }));
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(None));
    let rust_srv = Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()])
        .expect("start rust server");
    let rust_addr = rust_srv.listen_addrs()[0];

    let good_auth = basic_auth_header("alice", "secret-pass");
    let bad_auth = basic_auth_header("alice", "wrong");

    // 1. HTTP 401 Basic Auth + WWW-Authenticate parity
    for auth_opt in [None, Some(bad_auth.as_str())] {
        let (go_st, go_hdr, _) = post_raw(
            go_addr,
            r#"{"jsonrpc":"1.0","id":1,"method":"getcurrentnet","params":[]}"#,
            auth_opt,
        );
        let (rs_st, rs_hdr, _) = post_raw(
            rust_addr,
            r#"{"jsonrpc":"1.0","id":1,"method":"getcurrentnet","params":[]}"#,
            auth_opt,
        );
        assert!(go_st.starts_with("HTTP/1.1 401") && rs_st.starts_with("HTTP/1.1 401"));
        assert!(
            go_hdr.contains(r#"Basic realm="dcrwallet RPC""#)
                && rs_hdr.contains(r#"Basic realm="dcrwallet RPC""#),
            "WWW-Authenticate header mismatch\n  rust: {rs_hdr}\n  go:   {go_hdr}"
        );
    }

    // 2. Core no-wallet RPCs: exact raw-byte equality
    assert_raw_eq(go_addr, rust_addr, "getcurrentnet", "[]", Some(&good_auth));
    assert_raw_eq(
        go_addr,
        rust_addr,
        "debuglevel",
        r#"["show"]"#,
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "debuglevel",
        r#"["info"]"#,
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "debuglevel",
        r#"["invalid"]"#,
        Some(&good_auth),
    );
    assert_raw_eq(go_addr, rust_addr, "help", "[]", Some(&good_auth));
    for m in [
        "getbalance",
        "sendtoaddress",
        "signrawtransaction",
        "sendtomultisig",
        "createrawtransaction",
        "walletinfo",
        "no_such_method",
    ] {
        assert_raw_eq(
            go_addr,
            rust_addr,
            "help",
            &format!(r#"["{m}"]"#),
            Some(&good_auth),
        );
    }

    // 3. `version`: exact `dcrwalletjsonrpcapi` parity + ADR-0005 `dcr-purse` & `dcrwallet` shape
    let go_ver: Value =
        serde_json::from_str(&post_rpc_raw(go_addr, "version", "[]", Some(&good_auth))).unwrap();
    let rs_ver: Value =
        serde_json::from_str(&post_rpc_raw(rust_addr, "version", "[]", Some(&good_auth))).unwrap();
    assert_eq!(
        rs_ver["result"]["dcrwalletjsonrpcapi"],
        go_ver["result"]["dcrwalletjsonrpcapi"]
    );
    assert_eq!(rs_ver["result"]["dcrwallet"]["major"], 2);
    assert_eq!(rs_ver["result"]["dcrwallet"]["minor"], 2);
    assert_eq!(rs_ver["result"]["dcr-purse"]["major"], 0);
    assert_eq!(rs_ver["result"]["dcr-purse"]["minor"], 1);

    // 4. All 7 dead method names + bad params -> exact raw-byte -32600 parity
    for dead in [
        "dumpwallet",
        "encryptwallet",
        "getwalletinfo",
        "importwallet",
        "listaddressgroupings",
        "move",
        "setaccount",
    ] {
        assert_raw_eq(go_addr, rust_addr, dead, "[]", Some(&good_auth));
    }
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getbalance",
        "[1,2,3,4,5]",
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getblockhash",
        r#"["not-an-int"]"#,
        Some(&good_auth),
    );

    // 5. Unloaded wallet errors: exact raw-byte parity
    for (m, p) in [
        ("getbalance", "[]"),
        ("getbestblock", "[]"),
        ("getbestblockhash", "[]"),
        ("getblockcount", "[]"),
        ("getwalletfee", "[]"),
        ("disapprovepercent", "[]"),
        ("listaccounts", "[]"),
        ("listunspent", "[]"),
        ("walletinfo", "[]"),
        ("walletislocked", "[]"),
        ("walletlock", "[]"),
        ("syncstatus", "[]"),
        ("getstakeinfo", "[]"),
        ("gettickets", "[true]"),
        ("ticketinfo", "[]"),
        ("getvotechoices", "[]"),
        ("treasurypolicy", "[]"),
        ("tspendpolicy", "[]"),
        ("getcoinjoinsbyacct", "[]"),
        ("validatepredcp0005cf", "[]"),
        ("createnewaccount", r#"["x"]"#),
        (
            "sendtoaddress",
            r#"["SsWKp7wtdTZYabYFYSc9cnxhwFEjA5g4pFc", 1.0]"#,
        ),
        ("sendtomultisig", r#"["default", 1.0, []]"#),
        ("purchaseticket", r#"["default"]"#),
        ("mixaccount", "[]"),
        (
            "mixoutput",
            r#"["0000000000000000000000000000000000000000000000000000000000000000:0"]"#,
        ),
    ] {
        assert_raw_eq(go_addr, rust_addr, m, p, Some(&good_auth));
    }

    // 6. createrawtransaction without wallet: exact raw-byte parity (success + errors)
    let simnet_addr = "SsWKp7wtdTZYabYFYSc9cnxhwFEjA5g4pFc";
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{simnet_addr}": 1.5}}]"#),
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{simnet_addr}": 1.5}}, 0, -1]"#),
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{simnet_addr}": 1.5}}, -1]"#),
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{simnet_addr}": 0.0}}]"#),
        Some(&good_auth),
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(
            r#"[[{{"txid":"0000000000000000000000000000000000000000000000000000000000000001","vout":0,"tree":2,"amount":1.0}}], {{"{simnet_addr}": 1.0}}]"#
        ),
        Some(&good_auth),
    );

    // 7. Unknown method passthrough error when disconnected from dcrd
    assert_raw_eq(go_addr, rust_addr, "getrawmempool", "[]", Some(&good_auth));

    // 8. HTTP POST `stop` ("dcrwallet stopping" without period)
    assert_raw_eq(go_addr, rust_addr, "stop", "[]", Some(&good_auth));

    // 9. WebSocket `authenticate`, `getcurrentnet`, `stop` ("dcrwallet stopping." with period)
    let ws_msgs = [
        r#"{"jsonrpc":"1.0","id":1,"method":"authenticate","params":["alice","secret-pass"]}"#,
        r#"{"jsonrpc":"1.0","id":2,"method":"getcurrentnet","params":[]}"#,
        r#"{"jsonrpc":"1.0","id":3,"method":"stop","params":[]}"#,
    ];
    let go_ws = ws_connect_and_exchange(go_addr, &ws_msgs);
    let rs_ws = ws_connect_and_exchange(rust_addr, &ws_msgs);
    assert_eq!(rs_ws, go_ws, "WebSocket raw-byte mismatch");

    go_stop(&mut oracle, go_sid);
    rust_srv.stop();

    // 10. OQ4 (a) / Q36: max_post_clients = 0 returns HTTP 429 on both servers
    let (go_sid2, go_addr2) = go_start(
        &mut oracle,
        json!({
            "db_dir": "",
            "network": "simnet",
            "load_wallet": false,
            "max_post_clients": 0,
        }),
    );
    let mut cfg2 = ServerConfig::new(simnet_params());
    cfg2.max_post_clients = 0;
    let rust_srv2 = Server::start(
        Ctx::background(),
        cfg2,
        Arc::new(StaticWalletSource::new(None)),
        vec![bind_ephemeral()],
    )
    .expect("start rust server 2");
    let (go_429, _, _) = post_raw(
        go_addr2,
        r#"{"jsonrpc":"1.0","id":1,"method":"getcurrentnet","params":[]}"#,
        None,
    );
    let (rs_429, _, _) = post_raw(
        rust_srv2.listen_addrs()[0],
        r#"{"jsonrpc":"1.0","id":1,"method":"getcurrentnet","params":[]}"#,
        None,
    );
    assert!(go_429.starts_with("HTTP/1.1 429") && rs_429.starts_with("HTTP/1.1 429"));
    go_stop(&mut oracle, go_sid2);
    rust_srv2.stop();

    // 11. OQ7 (a): setdisapprovepercent on mainnet returns exact -32600 raw bytes
    let (go_sid3, go_addr3) = go_start(
        &mut oracle,
        json!({
            "db_dir": "",
            "network": "mainnet",
            "load_wallet": false,
        }),
    );
    let rust_srv3 = Server::start(
        Ctx::background(),
        ServerConfig::new(mainnet_params()),
        Arc::new(StaticWalletSource::new(None)),
        vec![bind_ephemeral()],
    )
    .expect("start mainnet rust server");
    assert_raw_eq(
        go_addr3,
        rust_srv3.listen_addrs()[0],
        "setdisapprovepercent",
        "[10]",
        None,
    );
    go_stop(&mut oracle, go_sid3);
    rust_srv3.stop();
}

#[test]
fn golden_same_seed_wallet_lifecycle_and_divergence_pins() {
    let Some(mut oprunner) = oracle_or_skip("oprunner") else {
        return;
    };
    let Some(mut rpc_oracle) = oracle_or_skip("jsonrpc") else {
        return;
    };

    let seed_bytes = [0x42u8; 32];
    let seed_hex = hex_encode(&seed_bytes);
    let go_dir = temp_test_dir("go-wallet");
    let rust_dir = temp_test_dir("rust-wallet");

    // Prepare Go wallet.db with exact same seed/passphrases via oprunner.
    let setup_script = json!({
        "format": "purse-opscript 1",
        "name": "jsonrpc-golden-same-seed",
        "setup": {
            "network": "simnet",
            "seed": seed_hex,
            "pubpass": "public",
            "privpass": "private",
            "rand": "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20",
            "clock": 1_700_000_000_i64
        },
        "ops": []
    });
    let _ = oprunner.call(
        "run",
        json!({
            "script": setup_script,
            "dir": go_dir.to_string_lossy(),
        }),
    );

    let (go_sid, go_addr) = go_start(
        &mut rpc_oracle,
        json!({
            "db_dir": go_dir.to_string_lossy(),
            "network": "simnet",
            "pub_pass": "public",
            "load_wallet": true,
            "gap_limit": 20,
            "account_gap_limit": 10,
            "relay_fee": 10_000,
        }),
    );

    let w = create_rust_simnet_wallet(&rust_dir, &seed_bytes);
    let rust_srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        Arc::new(StaticWalletSource::new(Some(Arc::clone(&w)))),
        vec![bind_ephemeral()],
    )
    .expect("start rust server");
    let rust_addr = rust_srv.listen_addrs()[0];

    // Exact raw-byte parity across initial read & query RPCs on empty same-seed wallet
    for (m, p) in [
        ("walletislocked", "[]"),
        ("getbalance", "[]"),
        ("getbalance", r#"["default", 0]"#),
        ("getunconfirmedbalance", "[]"),
        ("getbestblock", "[]"),
        ("getbestblockhash", "[]"),
        ("getblockcount", "[]"),
        ("getblockhash", "[0]"),
        (
            "getblockheader",
            r#"["5f5a4a4e268c89e4b4c6f9c92a003a2a19b2d3072d85f8c8f5938c1496e40964", true]"#,
        ),
        ("getwalletfee", "[]"),
        ("disapprovepercent", "[]"),
        ("listaccounts", "[]"),
        ("listunspent", "[]"), // OQ7 (a): both emit null!
        ("listlockunspent", "[]"),
        ("listtransactions", "[]"),
        ("listalltransactions", "[]"),
        ("listsinceblock", "[]"),
        ("listreceivedbyaccount", "[]"),
        ("listreceivedbyaddress", "[]"),
        ("getreceivedbyaccount", r#"["default"]"#),
        ("getstakeinfo", "[]"),
        ("gettickets", "[true]"),
        ("ticketinfo", "[]"),
        ("getvotechoices", "[]"),
        ("treasurypolicy", "[]"),
        ("tspendpolicy", "[]"),
        ("getcoinjoinsbyacct", "[]"),
        ("auditreuse", "[]"),
        ("walletinfo", "[]"),
        ("syncstatus", "[]"),
        ("getmasterpubkey", "[]"),
        ("accountaddressindex", r#"["default", 0]"#),
        ("accountaddressindex", r#"["default", 1]"#),
        ("accountunlocked", r#"["default"]"#),
        ("validatepredcp0005cf", "[]"),
    ] {
        if m == "getblockheader" {
            // Use actual genesis hash from getbestblockhash
            let genesis_raw = post_rpc_raw(go_addr, "getbestblockhash", "[]", None);
            let gen_v: Value = serde_json::from_str(&genesis_raw).unwrap();
            let gh = gen_v["result"].as_str().unwrap();
            assert_raw_eq(
                go_addr,
                rust_addr,
                "getblockheader",
                &format!(r#"["{gh}", true]"#),
                None,
            );
            assert_raw_eq(
                go_addr,
                rust_addr,
                "getblockheader",
                &format!(r#"["{gh}", false]"#),
                None,
            );
            assert_raw_eq(
                go_addr,
                rust_addr,
                "getcfilterv2",
                &format!(r#"["{gh}"]"#),
                None,
            );
            continue;
        }
        assert_raw_eq(go_addr, rust_addr, m, p, None);
    }

    // Locking & unlocking parity
    assert_raw_eq(go_addr, rust_addr, "createnewaccount", r#"["*"]"#, None);
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createnewaccount",
        r#"["savings"]"#,
        None,
    );
    assert_err_code_eq(
        go_addr,
        rust_addr,
        "walletpassphrase",
        r#"["wrong", 0]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "walletpassphrase",
        r#"["private", 0]"#,
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "walletislocked", "[]", None);
    assert_raw_eq(
        go_addr,
        rust_addr,
        "createnewaccount",
        r#"["savings"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "renameaccount",
        r#"["savings", "vault"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "renameaccount",
        r#"["vault", "*"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "renameaccount",
        r#"["no-such", "x"]"#,
        None,
    );

    // Deterministic address derivation & queries match byte-for-byte
    let a0 = assert_raw_eq(go_addr, rust_addr, "getnewaddress", "[]", None)["result"]
        .as_str()
        .unwrap()
        .to_string();
    let a1 = assert_raw_eq(
        go_addr,
        rust_addr,
        "getnewaddress",
        r#"["default", "wrap"]"#,
        None,
    )["result"]
        .as_str()
        .unwrap()
        .to_string();
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getnewaddress",
        r#"["default", "bogus"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getrawchangeaddress",
        r#"["default"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getaccountaddress",
        r#"["default"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getaccount",
        &format!(r#"["{a0}"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "getaddressesbyaccount",
        r#"["default"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "validateaddress",
        &format!(r#"["{a0}"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "validateaddress",
        r#"["not-an-addr"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "dumpprivkey",
        &format!(r#"["{a0}"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "accountsyncaddressindex",
        r#"["default", 0, 5]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "accountsyncaddressindex",
        r#"["default", 0, 2147483648]"#,
        None,
    );

    // Deterministic RFC 6979 message signing & verification match Go byte-for-byte!
    let sig_b64 = assert_raw_eq(
        go_addr,
        rust_addr,
        "signmessage",
        &format!(r#"["{a0}", "golden message"]"#),
        None,
    )["result"]
        .as_str()
        .unwrap()
        .to_string();
    assert_raw_eq(
        go_addr,
        rust_addr,
        "verifymessage",
        &format!(r#"["{a0}", "{sig_b64}", "golden message"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "verifymessage",
        &format!(r#"["{a0}", "{sig_b64}", "tampered"]"#),
        None,
    );

    // Multisig creation & OQ7 (a) addmultisigaddress `{}` parity!
    let cm = assert_raw_eq(
        go_addr,
        rust_addr,
        "createmultisig",
        &format!(r#"[1, ["{a0}", "{a1}"]]"#),
        None,
    );
    let p2sh_addr = cm["result"]["address"].as_str().unwrap().to_string();
    assert_raw_eq(
        go_addr,
        rust_addr,
        "addmultisigaddress",
        &format!(r#"[1, ["{a0}", "{a1}"], "default"]"#),
        None,
    );
    let am = assert_raw_eq(
        go_addr,
        rust_addr,
        "addmultisigaddress",
        &format!(r#"[1, ["{a0}", "{a1}"], "imported"]"#),
        None,
    );
    assert_eq!(am["result"], json!({}));
    assert_raw_eq(
        go_addr,
        rust_addr,
        "validateaddress",
        &format!(r#"["{p2sh_addr}"]"#),
        None,
    );

    // Imports (rescan=false)
    let fresh_wif = Wif::new(
        &[0x33u8; 32],
        simnet_params().private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .unwrap()
    .string();
    assert_raw_eq(
        go_addr,
        rust_addr,
        "importprivkey",
        &format!(r#"["{}", "imported", true]"#, *fresh_wif),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "importprivkey",
        &format!(r#"["{}", "default", false]"#, *fresh_wif),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "importprivkey",
        &format!(r#"["{}", "imported", false]"#, *fresh_wif),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "importprivkey",
        &format!(r#"["{}", "imported", false]"#, *fresh_wif),
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "importscript", r#"["", false]"#, None);
    assert_raw_eq(go_addr, rust_addr, "importscript", r#"["51", false]"#, None);
    assert_raw_eq(go_addr, rust_addr, "importscript", r#"["51", false]"#, None);

    // Policies, fees, outpoint locks, account passphrases, wallet passphrase changes
    assert_raw_eq(go_addr, rust_addr, "settxfee", "[-0.001]", None);
    assert_raw_eq(go_addr, rust_addr, "settxfee", "[0.0002]", None);
    assert_raw_eq(go_addr, rust_addr, "getwalletfee", "[]", None);
    assert_raw_eq(go_addr, rust_addr, "setdisapprovepercent", "[101]", None);
    assert_raw_eq(go_addr, rust_addr, "setdisapprovepercent", "[20]", None);
    assert_raw_eq(go_addr, rust_addr, "disapprovepercent", "[]", None);

    let pikey_hex = "02".to_string() + &"ab".repeat(32);
    assert_raw_eq(
        go_addr,
        rust_addr,
        "settreasurypolicy",
        r#"["02ab", "yes"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "settreasurypolicy",
        &format!(r#"["{pikey_hex}", "yes"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "treasurypolicy",
        &format!(r#"["{pikey_hex}"]"#),
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "treasurypolicy", "[]", None);

    let tspend_h = Hash([0x55; 32]).to_string();
    assert_raw_eq(
        go_addr,
        rust_addr,
        "settspendpolicy",
        r#"["1234", "yes"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "settspendpolicy",
        &format!(r#"["{tspend_h}", "no"]"#),
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "tspendpolicy",
        &format!(r#"["{tspend_h}"]"#),
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "tspendpolicy", "[]", None);

    let simnet = simnet_params();
    let (_, deployments) = current_agendas(&simnet);
    if let Some(first) = deployments.first() {
        assert_raw_eq(
            go_addr,
            rust_addr,
            "setvotechoice",
            &format!(r#"["{}", "{}"]"#, first.vote.id, first.vote.choices[0].id),
            None,
        );
        assert_raw_eq(go_addr, rust_addr, "getvotechoices", "[]", None);
    }

    assert_raw_eq(
        go_addr,
        rust_addr,
        "setaccountpassphrase",
        r#"["vault", "acct-pass"]"#,
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "lockaccount", r#"["vault"]"#, None);
    assert_raw_eq(go_addr, rust_addr, "accountunlocked", r#"["vault"]"#, None);
    assert_err_code_eq(
        go_addr,
        rust_addr,
        "unlockaccount",
        r#"["vault", "bad"]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "unlockaccount",
        r#"["vault", "acct-pass"]"#,
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "accountunlocked", r#"["vault"]"#, None);

    // OQ7 (a): walletpassphrasechange ("incorrect passphrase") vs walletpubpassphrasechange (raw error)
    assert_raw_eq(
        go_addr,
        rust_addr,
        "walletpassphrasechange",
        r#"["wrong", "new-priv"]"#,
        None,
    );
    let (go_pub_err, rs_pub_err) = assert_err_code_eq(
        go_addr,
        rust_addr,
        "walletpubpassphrasechange",
        r#"["wrong-pub", "new-pub"]"#,
        None,
    );
    assert_eq!(go_pub_err["error"]["code"], -14);
    assert_ne!(go_pub_err["error"]["message"], "incorrect passphrase");
    assert_ne!(rs_pub_err["error"]["message"], "incorrect passphrase");

    // Pre-backend errors on Phase 9/11 & network-requiring RPCs match Go byte-for-byte
    assert_raw_eq(go_addr, rust_addr, "rescanwallet", "[0]", None);
    assert_raw_eq(go_addr, rust_addr, "discoverusage", "[]", None);
    assert_raw_eq(go_addr, rust_addr, "purchaseticket", r#"["default"]"#, None);
    assert_raw_eq(
        go_addr,
        rust_addr,
        "processunmanagedticket",
        r#"[""]"#,
        None,
    );
    assert_raw_eq(
        go_addr,
        rust_addr,
        "processunmanagedticket",
        &format!(r#"["{tspend_h}"]"#),
        None,
    );
    assert_raw_eq(go_addr, rust_addr, "mixaccount", "[]", None);
    assert_raw_eq(
        go_addr,
        rust_addr,
        "mixoutput",
        &format!(r#"["{tspend_h}:0"]"#),
        None,
    );

    // Pinning test for 2026-12-02 owner carry-over on sendtomultisig (QK-0505/0806/0807/0808):
    // Rust rejects with -8 BEFORE touching the wallet backend; Go reaches CreateMultisigTx
    // (returning -9 no network on an offline wallet instead of -8 invalid parameter!).
    for (label, params) in [
        (
            "negative amount (QK-0505/0806)",
            format!(r#"["default", -1.0, ["{a0}"], 1]"#),
        ),
        (
            "above MAX_AMOUNT (QK-0808)",
            format!(r#"["default", 21000001.0, ["{a0}"], 1]"#),
        ),
        (
            "nrequired=0 (QK-0807)",
            format!(r#"["default", 1.0, ["{a0}"], 0]"#),
        ),
        (
            "nrequired=257 wraps to 1 in Go (QK-0807)",
            format!(r#"["default", 1.0, ["{a0}"], 257]"#),
        ),
    ] {
        let go_v: Value =
            serde_json::from_str(&post_rpc_raw(go_addr, "sendtomultisig", &params, None)).unwrap();
        let rs_v: Value =
            serde_json::from_str(&post_rpc_raw(rust_addr, "sendtomultisig", &params, None))
                .unwrap();
        assert_eq!(
            rs_v["error"]["code"], -8,
            "rust must reject {label} with -8: {rs_v}"
        );
        assert_eq!(
            go_v["error"]["code"], -9,
            "pin Go reaches NetworkBackend (-9) instead of rejecting {label} early: {go_v}"
        );
    }

    // Pinning test for QK-0201: signrawtransaction WIF redaction
    let decoded_a0 = decode_address(&a0, &simnet_params()).unwrap();
    let (_, a0_pk) = decoded_a0.payment_script();
    let dummy_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x11; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 100_000_000,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 99_990_000,
            version: 0,
            pk_script: a0_pk.clone(),
        }],
        lock_time: 0,
        expiry: 0,
    };
    let dummy_hex = hex_encode(&dummy_tx.serialize());
    let wrong_wif = Wif::new(
        &[0x88u8; 32],
        simnet_params().private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .unwrap()
    .string();
    let srt_params = format!(
        r#"["{dummy_hex}", [{{"txid":"{}","vout":0,"tree":0,"scriptPubKey":"{}","redeemScript":""}}], ["{}"]]"#,
        Hash([0x11; 32]),
        hex_encode(&a0_pk),
        *wrong_wif
    );
    let go_srt: Value = serde_json::from_str(&post_rpc_raw(
        go_addr,
        "signrawtransaction",
        &srt_params,
        None,
    ))
    .unwrap();
    let rs_srt: Value = serde_json::from_str(&post_rpc_raw(
        rust_addr,
        "signrawtransaction",
        &srt_params,
        None,
    ))
    .unwrap();
    let go_err = go_srt["result"]["errors"][0]["error"].as_str().unwrap();
    let rs_err = rs_srt["result"]["errors"][0]["error"].as_str().unwrap();
    assert!(
        go_err.contains(wrong_wif.as_str()),
        "pin Go leaks raw WIF in signrawtransaction error: {go_err}"
    );
    assert!(
        !rs_err.contains(wrong_wif.as_str()) && rs_err.contains("[redacted]"),
        "QK-0201: Rust must redact WIF: {rs_err}"
    );

    go_stop(&mut rpc_oracle, go_sid);
    rust_srv.stop();
}
