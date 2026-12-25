// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 7 JSON-RPC server concurrency workloads (ADR-0008 Open point 4,
//! ADR-0014 §4 Phase 7 row, Phase 7 OQ10 (a)), mirroring
//! `tools/oracle/cmd/bench/jsonrpc.go` fixture-for-fixture and
//! check-for-check over `purse-jsonrpc`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_wire::{MsgTx, OutPoint, TxIn, TxOut};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_jsonrpc::{AuthConfig, Server, ServerConfig, StaticWalletSource, WalletSource};
use purse_snacl::{Limits, OsRandom};
use purse_store::OpenOptions;
use purse_testutil::{SplitMix64, hex};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_wallet::{Config as WalletConfig, GapPolicy, Wallet};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::harness::Harness;

const RPC_USER: &str = "benchuser";
const RPC_PASS: &str = "benchpass";
/// Base64("benchuser:benchpass")
const AUTH_HEADER: &str = "Basic YmVuY2h1c2VyOmJlbmNocGFzcw==";
const RELAY_FEE: Amount = Amount(10_000);

const ALL_WORKLOADS: &[&str] = &[
    "jsonrpc.ws1.getbalance.p50",
    "jsonrpc.ws1.getbalance.p99",
    "jsonrpc.ws1.getbalance.per_req",
    "jsonrpc.ws8.getbalance.p50",
    "jsonrpc.ws8.getbalance.p99",
    "jsonrpc.ws8.getbalance.per_req",
    "jsonrpc.ws1.walletinfo.p50",
    "jsonrpc.ws1.walletinfo.p99",
    "jsonrpc.ws1.walletinfo.per_req",
    "jsonrpc.ws8.walletinfo.p50",
    "jsonrpc.ws8.walletinfo.p99",
    "jsonrpc.ws8.walletinfo.per_req",
    "jsonrpc.ws1.validateaddress.p50",
    "jsonrpc.ws1.validateaddress.p99",
    "jsonrpc.ws1.validateaddress.per_req",
    "jsonrpc.ws8.validateaddress.p50",
    "jsonrpc.ws8.validateaddress.p99",
    "jsonrpc.ws8.validateaddress.per_req",
    "jsonrpc.ws1.listtransactions.p50",
    "jsonrpc.ws1.listtransactions.p99",
    "jsonrpc.ws1.listtransactions.per_req",
    "jsonrpc.ws8.listtransactions.p50",
    "jsonrpc.ws8.listtransactions.p99",
    "jsonrpc.ws8.listtransactions.per_req",
    "jsonrpc.ws1.signmessage.p50",
    "jsonrpc.ws1.signmessage.p99",
    "jsonrpc.ws1.signmessage.per_req",
    "jsonrpc.ws8.signmessage.p50",
    "jsonrpc.ws8.signmessage.p99",
    "jsonrpc.ws8.signmessage.per_req",
    "jsonrpc.ws1.getnewaddress.p50",
    "jsonrpc.ws1.getnewaddress.p99",
    "jsonrpc.ws1.getnewaddress.per_req",
    "jsonrpc.ws8.getnewaddress.p50",
    "jsonrpc.ws8.getnewaddress.p99",
    "jsonrpc.ws8.getnewaddress.per_req",
    "jsonrpc.http1.getbalance.p50",
    "jsonrpc.http1.getbalance.p99",
    "jsonrpc.http1.getbalance.per_req",
    "jsonrpc.http8.getbalance.p50",
    "jsonrpc.http8.getbalance.p99",
    "jsonrpc.http8.getbalance.per_req",
    "jsonrpc.http1.validateaddress.p50",
    "jsonrpc.http1.validateaddress.p99",
    "jsonrpc.http1.validateaddress.per_req",
    "jsonrpc.http8.validateaddress.p50",
    "jsonrpc.http8.validateaddress.p99",
    "jsonrpc.http8.validateaddress.per_req",
];

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

fn build_fixture(dir: &std::path::Path, smoke: bool) -> (Arc<Wallet>, String) {
    let params = simnet_params();
    let store = OpenOptions::new()
        .create(&dir.join("wallet.redb"))
        .expect("create jsonrpc bench store");
    let seed: [u8; 32] = std::array::from_fn(|i| i as u8);
    purse_wallet::create(
        &store,
        &params,
        b"public",
        b"private",
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create bench wallet");
    let w = Arc::new(
        Wallet::open(
            Arc::new(store),
            params,
            b"public",
            WalletConfig {
                gap_limit: 20,
                account_gap_limit: 10,
                relay_fee: RELAY_FEE,
                ..WalletConfig::default()
            },
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open bench wallet"),
    );
    w.unlock(b"private", None).expect("unlock bench wallet");

    let ctx = Ctx::background();
    let mut scripts = Vec::with_capacity(20);
    let mut addr0 = String::new();
    for i in 0..20 {
        let addr = w
            .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
            .expect("derive fixture address");
        if i == 0 {
            addr0 = addr.to_string();
        }
        let (_ver, pk) = addr.payment_script();
        scripts.push(pk);
    }

    let tx_count: usize = if smoke { 32 } else { 200 };
    let mut rng = SplitMix64(0x6a72_7063);
    for i in 0..tx_count {
        let mut prev = [0u8; 32];
        rng.fill(&mut prev);
        let value = 10_000_000_i64 + (i as i64) * 100_000;
        let tx = MsgTx {
            ser_type: dcroxide_wire::TxSerializeType::Full,
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash(prev),
                    index: i as u32,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: value + RELAY_FEE.0,
                block_height: 0,
                block_index: u32::MAX,
                signature_script: vec![0x51],
            }],
            tx_out: vec![TxOut {
                value,
                version: 0,
                pk_script: scripts[i % scripts.len()].clone(),
            }],
            lock_time: 0,
            expiry: 0,
        };
        w.add_transaction(&ctx, &tx)
            .expect("add fixture funding tx");
    }

    (w, addr0)
}

fn http_post_raw(addr: SocketAddr, req_bytes: &[u8]) -> String {
    let mut s = TcpStream::connect(addr).expect("connect http");
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(req_bytes).expect("write http");
    let mut buf = Vec::with_capacity(4096);
    let _ = s.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid HTTP response: {raw:?}"));
    assert!(head.starts_with("HTTP/1.1 200"), "non-200 HTTP: {head}");
    if head
        .lines()
        .any(|l| l.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(body)
    } else {
        body.to_string()
    }
}

fn decode_chunked(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((sz, rest)) = s.split_once("\r\n") {
        let len = usize::from_str_radix(sz.split(';').next().unwrap_or("").trim(), 16)
            .expect("chunk size");
        if len == 0 {
            break;
        }
        out.push_str(&rest[..len]);
        s = &rest[len + 2..];
    }
    out
}

fn build_http_request(addr: SocketAddr, body: &str) -> Vec<u8> {
    format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {AUTH_HEADER}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn build_ws_masked_text_frame(payload: &[u8]) -> Vec<u8> {
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    let mut out = Vec::with_capacity(14 + payload.len());
    out.push(0x81); // FIN + text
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

struct WsConn {
    writer: TcpStream,
    reader: std::io::BufReader<TcpStream>,
    buf: Vec<u8>,
}

impl WsConn {
    fn connect(addr: SocketAddr) -> Self {
        let mut s = TcpStream::connect(addr).expect("connect ws");
        let _ = s.set_nodelay(true);
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let upgrade = format!(
            "GET /ws HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Authorization: {AUTH_HEADER}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        s.write_all(upgrade.as_bytes()).expect("write ws upgrade");
        let r_clone = s.try_clone().expect("clone ws stream");
        let mut reader = std::io::BufReader::with_capacity(16 * 1024, r_clone);
        let mut hdr = Vec::with_capacity(256);
        let mut b = [0u8; 1];
        while !hdr.ends_with(b"\r\n\r\n") {
            reader.read_exact(&mut b).expect("read ws upgrade header");
            hdr.push(b[0]);
        }
        assert!(
            hdr.starts_with(b"HTTP/1.1 101"),
            "ws upgrade failed: {}",
            String::from_utf8_lossy(&hdr)
        );
        Self {
            writer: s,
            reader,
            buf: Vec::with_capacity(8192),
        }
    }

    fn send_and_read(&mut self, frame: &[u8]) -> usize {
        self.writer.write_all(frame).expect("write ws frame");
        self.buf.clear();
        loop {
            let mut hdr = [0u8; 2];
            self.reader.read_exact(&mut hdr).expect("read ws hdr");
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let len7 = (hdr[1] & 0x7f) as usize;
            let len = if len7 == 126 {
                let mut ext = [0u8; 2];
                self.reader.read_exact(&mut ext).expect("read ws len16");
                u16::from_be_bytes(ext) as usize
            } else if len7 == 127 {
                let mut ext = [0u8; 8];
                self.reader.read_exact(&mut ext).expect("read ws len64");
                u64::from_be_bytes(ext) as usize
            } else {
                len7
            };
            let start = self.buf.len();
            self.buf.resize(start + len, 0);
            self.reader
                .read_exact(&mut self.buf[start..])
                .expect("read ws payload");
            if opcode == 0x8 {
                panic!("unexpected ws close");
            }
            if opcode == 0x9 {
                // Reply to ping if any.
                self.buf.truncate(start);
                continue;
            }
            if fin {
                break;
            }
        }
        assert!(
            self.buf.windows(12).any(|w| w == br#""error":null"#),
            "ws rpc error: {}",
            String::from_utf8_lossy(&self.buf)
        );
        self.buf.len()
    }
}

fn percentile_ns(sorted: &[f64], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (sorted.len() * pct / 100).min(sorted.len() - 1);
    sorted[idx]
}

fn bench_ws_concurrent<W: Write>(
    h: &mut Harness<W>,
    base_name: &str,
    addr: SocketAddr,
    clients: usize,
    total_reqs: usize,
    rpc_body: &str,
) {
    let p50_name = format!("{base_name}.p50");
    let p99_name = format!("{base_name}.p99");
    let per_name = format!("{base_name}.per_req");
    if !h.any_selected(&[p50_name.as_str(), p99_name.as_str(), per_name.as_str()]) {
        return;
    }

    let reqs_per_client = (total_reqs / clients).max(1);
    let actual_total = reqs_per_client * clients;
    let frame = Arc::new(build_ws_masked_text_frame(rpc_body.as_bytes()));
    let reps = h.config().reps;
    let smoke = h.config().smoke;

    let mut conns: Vec<WsConn> = (0..clients).map(|_| WsConn::connect(addr)).collect();
    // Untimed warmup on every connection.
    for c in &mut conns {
        let warm = if smoke { 1 } else { 4 };
        for _ in 0..warm {
            h.mix_sink(c.send_and_read(&frame) as u64);
        }
    }

    let mut p50_reps = Vec::with_capacity(reps);
    let mut p99_reps = Vec::with_capacity(reps);
    let mut per_reps = Vec::with_capacity(reps);

    for _ in 0..reps {
        let ready = Arc::new(Barrier::new(clients + 1));
        let done = Arc::new(Barrier::new(clients + 1));
        let mut lats = Vec::with_capacity(actual_total);
        let mut sink_acc = 0u64;
        let mut wall_ns = 0.0;

        thread::scope(|s| {
            let mut handles = Vec::with_capacity(clients);
            for c in &mut conns {
                let rb = Arc::clone(&ready);
                let db = Arc::clone(&done);
                let fr = Arc::clone(&frame);
                handles.push(s.spawn(move || {
                    let mut local = Vec::with_capacity(reqs_per_client);
                    let mut s_acc = 0u64;
                    rb.wait();
                    for _ in 0..reqs_per_client {
                        let t0 = Instant::now();
                        s_acc ^= c.send_and_read(&fr) as u64;
                        local.push(t0.elapsed().as_nanos() as f64);
                    }
                    db.wait();
                    (local, s_acc)
                }));
            }
            ready.wait();
            let start_wall = Instant::now();
            done.wait();
            wall_ns = start_wall.elapsed().as_nanos() as f64;
            for handle in handles {
                let (local, s_acc) = handle.join().expect("ws worker");
                lats.extend(local);
                sink_acc ^= s_acc;
            }
        });
        h.mix_sink(sink_acc);
        lats.sort_by(f64::total_cmp);
        p50_reps.push(percentile_ns(&lats, 50));
        p99_reps.push(percentile_ns(&lats, 99));
        per_reps.push(wall_ns / actual_total as f64);
    }

    h.record_series(&p50_name, &p50_reps, actual_total as u64);
    h.record_series(&p99_name, &p99_reps, actual_total as u64);
    h.record_series(&per_name, &per_reps, actual_total as u64);
}

fn bench_http_concurrent<W: Write>(
    h: &mut Harness<W>,
    base_name: &str,
    addr: SocketAddr,
    clients: usize,
    total_reqs: usize,
    rpc_body: &str,
) {
    let p50_name = format!("{base_name}.p50");
    let p99_name = format!("{base_name}.p99");
    let per_name = format!("{base_name}.per_req");
    if !h.any_selected(&[p50_name.as_str(), p99_name.as_str(), per_name.as_str()]) {
        return;
    }

    let reqs_per_client = (total_reqs / clients).max(1);
    let actual_total = reqs_per_client * clients;
    let req_bytes = Arc::new(build_http_request(addr, rpc_body));
    let reps = h.config().reps;
    let smoke = h.config().smoke;

    // Warmup
    let warm = if smoke { 1 } else { 4 };
    for _ in 0..warm {
        let body = http_post_raw(addr, &req_bytes);
        assert!(body.contains(r#""error":null"#), "http warmup err: {body}");
        h.mix_sink(body.len() as u64);
    }

    let mut p50_reps = Vec::with_capacity(reps);
    let mut p99_reps = Vec::with_capacity(reps);
    let mut per_reps = Vec::with_capacity(reps);

    for _ in 0..reps {
        let ready = Arc::new(Barrier::new(clients + 1));
        let done = Arc::new(Barrier::new(clients + 1));
        let mut lats = Vec::with_capacity(actual_total);
        let mut sink_acc = 0u64;
        let mut wall_ns = 0.0;

        thread::scope(|s| {
            let mut handles = Vec::with_capacity(clients);
            for _ in 0..clients {
                let rdy = Arc::clone(&ready);
                let dn = Arc::clone(&done);
                let rb = Arc::clone(&req_bytes);
                handles.push(s.spawn(move || {
                    let mut local = Vec::with_capacity(reqs_per_client);
                    let mut s_acc = 0u64;
                    rdy.wait();
                    for _ in 0..reqs_per_client {
                        let t0 = Instant::now();
                        let resp = http_post_raw(addr, &rb);
                        assert!(resp.contains(r#""error":null"#), "http err: {resp}");
                        s_acc ^= resp.len() as u64;
                        local.push(t0.elapsed().as_nanos() as f64);
                    }
                    dn.wait();
                    (local, s_acc)
                }));
            }
            ready.wait();
            let start_wall = Instant::now();
            done.wait();
            wall_ns = start_wall.elapsed().as_nanos() as f64;
            for handle in handles {
                let (local, s_acc) = handle.join().expect("http worker");
                lats.extend(local);
                sink_acc ^= s_acc;
            }
        });
        h.mix_sink(sink_acc);
        lats.sort_by(f64::total_cmp);
        p50_reps.push(percentile_ns(&lats, 50));
        p99_reps.push(percentile_ns(&lats, 99));
        per_reps.push(wall_ns / actual_total as f64);
    }

    h.record_series(&p50_name, &p50_reps, actual_total as u64);
    h.record_series(&p99_name, &p99_reps, actual_total as u64);
    h.record_series(&per_name, &per_reps, actual_total as u64);
}

#[cfg(target_os = "linux")]
fn proc_status_kib(field: &str) -> u64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

#[cfg(not(target_os = "linux"))]
fn proc_status_kib(_field: &str) -> u64 {
    0
}

fn spawn_rss_sampler() -> (Arc<AtomicBool>, Arc<AtomicU64>, thread::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicU64::new(proc_status_kib("RssAnon:")));
    let s = Arc::clone(&stop);
    let p = Arc::clone(&peak);
    let h = thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let cur = proc_status_kib("RssAnon:");
            p.fetch_max(cur, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(2));
        }
    });
    (stop, peak, h)
}

/// Runs the Phase 7 `jsonrpc.*` concurrency workloads.
pub fn run<W: Write>(h: &mut Harness<W>) {
    if !h.any_selected(ALL_WORKLOADS) {
        return;
    }
    let smoke = h.config().smoke;
    let tmp = std::env::temp_dir().join(format!("purse-bench-jsonrpc-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create jsonrpc bench temp dir");

    let (rss_stop, rss_peak, rss_handle) = spawn_rss_sampler();
    let (wallet, addr0) = build_fixture(&tmp, smoke);

    let mut cfg = ServerConfig::new(simnet_params());
    cfg.auth = AuthConfig::Basic {
        username: RPC_USER.to_string(),
        password: RPC_PASS.to_string(),
    };
    cfg.max_post_clients = 64;
    cfg.max_websocket_clients = 64;
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&wallet))));
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind jsonrpc bench listener");
    let srv = Server::start(Ctx::background(), cfg, src, vec![lis]).expect("start jsonrpc server");
    let addr = srv.listen_addrs()[0];

    let req_getbalance = r#"{"jsonrpc":"1.0","id":1,"method":"getbalance","params":["*",0]}"#;
    let req_walletinfo = r#"{"jsonrpc":"1.0","id":1,"method":"walletinfo","params":[]}"#;
    let req_validate =
        format!(r#"{{"jsonrpc":"1.0","id":1,"method":"validateaddress","params":["{addr0}"]}}"#);
    let req_listtx = r#"{"jsonrpc":"1.0","id":1,"method":"listtransactions","params":["*",50,0]}"#;
    let req_signmsg = format!(
        r#"{{"jsonrpc":"1.0","id":1,"method":"signmessage","params":["{addr0}","bench-payload"]}}"#
    );
    let req_newaddr =
        r#"{"jsonrpc":"1.0","id":1,"method":"getnewaddress","params":["default","ignore"]}"#;

    // Cross-check identical fixture responses against Go!
    let bal_resp = http_post_raw(addr, &build_http_request(addr, req_getbalance));
    let wi_resp = http_post_raw(addr, &build_http_request(addr, req_walletinfo));
    let val_resp = http_post_raw(addr, &build_http_request(addr, &req_validate));
    let sign_resp = http_post_raw(addr, &build_http_request(addr, &req_signmsg));
    let ltx_resp = http_post_raw(addr, &build_http_request(addr, req_listtx));
    let ltx_json: Value = serde_json::from_str(&ltx_resp).expect("listtransactions json");
    let ltx_len = ltx_json["result"].as_array().map_or(0, Vec::len);

    h.check("jsonrpc.getbalance_sha256", sha256_hex(bal_resp.as_bytes()));
    h.check("jsonrpc.walletinfo_sha256", sha256_hex(wi_resp.as_bytes()));
    h.check(
        "jsonrpc.validateaddress_sha256",
        sha256_hex(val_resp.as_bytes()),
    );
    h.check(
        "jsonrpc.signmessage_sha256",
        sha256_hex(sign_resp.as_bytes()),
    );
    h.check("jsonrpc.listtransactions_count", ltx_len);

    let fast_ws = if smoke { 8 } else { 800 };
    let med_ws = if smoke { 8 } else { 160 };
    let http_n = if smoke { 8 } else { 400 };

    // WebSocket 1-client & 8-client read workloads
    bench_ws_concurrent(
        h,
        "jsonrpc.ws1.getbalance",
        addr,
        1,
        fast_ws,
        req_getbalance,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws8.getbalance",
        addr,
        8,
        fast_ws,
        req_getbalance,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws1.walletinfo",
        addr,
        1,
        fast_ws,
        req_walletinfo,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws8.walletinfo",
        addr,
        8,
        fast_ws,
        req_walletinfo,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws1.validateaddress",
        addr,
        1,
        fast_ws,
        &req_validate,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws8.validateaddress",
        addr,
        8,
        fast_ws,
        &req_validate,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws1.listtransactions",
        addr,
        1,
        med_ws,
        req_listtx,
    );
    bench_ws_concurrent(
        h,
        "jsonrpc.ws8.listtransactions",
        addr,
        8,
        med_ws,
        req_listtx,
    );

    // WebSocket 1-client & 8-client secret-path signing workload (ADR-0014 <= 1.15x Go)
    bench_ws_concurrent(h, "jsonrpc.ws1.signmessage", addr, 1, med_ws, &req_signmsg);
    bench_ws_concurrent(h, "jsonrpc.ws8.signmessage", addr, 8, med_ws, &req_signmsg);

    // HTTP POST 1-client & 8-client workloads
    bench_http_concurrent(
        h,
        "jsonrpc.http1.getbalance",
        addr,
        1,
        http_n,
        req_getbalance,
    );
    bench_http_concurrent(
        h,
        "jsonrpc.http8.getbalance",
        addr,
        8,
        http_n,
        req_getbalance,
    );
    bench_http_concurrent(
        h,
        "jsonrpc.http1.validateaddress",
        addr,
        1,
        http_n,
        &req_validate,
    );
    bench_http_concurrent(
        h,
        "jsonrpc.http8.validateaddress",
        addr,
        8,
        http_n,
        &req_validate,
    );

    // WebSocket 1-client & 8-client write/derivation workload (run last so reads see fixed DB)
    bench_ws_concurrent(h, "jsonrpc.ws1.getnewaddress", addr, 1, med_ws, req_newaddr);
    bench_ws_concurrent(h, "jsonrpc.ws8.getnewaddress", addr, 8, med_ws, req_newaddr);

    srv.stop();
    rss_stop.store(true, Ordering::Relaxed);
    let _ = rss_handle.join();
    if cfg!(target_os = "linux") {
        h.meta(
            "jsonrpc_peak_rss_anon_kib",
            rss_peak.load(Ordering::Relaxed),
        );
        h.meta("jsonrpc_vm_hwm_kib", proc_status_kib("VmHWM:"));
    }

    drop(wallet);
    let _ = std::fs::remove_dir_all(&tmp);
}
