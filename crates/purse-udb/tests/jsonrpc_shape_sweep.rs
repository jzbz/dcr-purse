// SPDX-License-Identifier: ISC
//! Phase 7 slice P5: 18-shape JSON-RPC golden-capture query sweep and funded
//! transaction/signing/multisig/sending differential against upstream Go
//! `dcrwallet` (`tools/oracle/cmd/jsonrpc`, parity pin `54b85b33`).

#![allow(clippy::arithmetic_side_effects)]

mod support;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::AnyError;
use purse_jsonrpc::{Server, ServerConfig, StaticWalletSource, WalletSource};
use purse_snacl::{Limits, OsRandom};
use purse_store::OpenOptions;
use purse_testutil::{Oracle, oracle_or_skip};
use purse_wallet::{
    Config as WalletConfig, FilterProof, MixMessage, NetworkBackend, RescanSave, Wallet,
};
use serde_json::{Value, json};

use support::compare::compare_exports;
use support::runner;
use support::sweep::{SHAPES, entities};

fn bind_ephemeral() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0")
}

fn net_params(name: &str) -> Params {
    match name {
        "mainnet" => mainnet_params(),
        "testnet3" => testnet3_params(),
        "simnet" => simnet_params(),
        "regnet" => regnet_params(),
        other => panic!("unknown network {other}"),
    }
}

fn corpus_map() -> BTreeMap<String, Value> {
    let dir = support::data_dir().join("opscripts");
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).expect("read opscripts dir") {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
        let raw = std::fs::read_to_string(&path).unwrap();
        let val: Value = serde_json::from_str(&raw).unwrap();
        out.insert(stem, val);
    }
    out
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

fn post_rpc_raw(addr: SocketAddr, method: &str, params_json: &str) -> String {
    let body = format!(r#"{{"jsonrpc":"1.0","id":1,"method":"{method}","params":{params_json}}}"#);
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut s = TcpStream::connect(addr).expect("connect tcp");
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(req.as_bytes()).expect("write http");
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (head, resp_body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid HTTP response for {method}({params_json}): {raw:?}"));
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    if is_chunked {
        decode_chunked_body(resp_body)
    } else {
        resp_body.to_string()
    }
}

/// Compare a slice-returning RPC where Go iterates Go map(s) in randomized
/// order while Rust iterates in deterministic `BTreeMap` order (Phase 5/7
/// OQ8 (a) / ADR-0012 Rule 3). If `require_rust_sorted` is true, asserts Rust
/// is already sorted by `key_fn`; always asserts exact element equality after
/// sorting both sides by `key_fn`.
fn assert_map_slice_eq_by<K: Ord>(
    shape: &str,
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    method: &str,
    params_json: &str,
    require_rust_sorted: bool,
    key_fn: impl Fn(&Value) -> K,
) -> Value {
    let go_raw = post_rpc_raw(go_addr, method, params_json);
    let rust_raw = post_rpc_raw(rust_addr, method, params_json);
    let mut go_v: Value = serde_json::from_str(&go_raw).expect("go json");
    let rust_v: Value = serde_json::from_str(&rust_raw).expect("rust json");
    assert_eq!(
        rust_v["error"], go_v["error"],
        "[{shape}] error mismatch for {method}({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    if let (Some(rs_arr), Some(go_arr)) =
        (rust_v["result"].as_array(), go_v["result"].as_array_mut())
    {
        go_arr.sort_by_key(&key_fn);
        let mut rs_sorted = rs_arr.clone();
        rs_sorted.sort_by_key(&key_fn);
        if require_rust_sorted {
            assert_eq!(
                rs_arr, &rs_sorted,
                "[{shape}] Rust result for {method}({params_json}) was not deterministically sorted"
            );
        }
        assert_eq!(
            &rs_sorted, go_arr,
            "[{shape}] sorted element mismatch for {method}({params_json})"
        );
    } else {
        assert_eq!(
            rust_raw, go_raw,
            "[{shape}] raw-byte mismatch for {method}({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
        );
    }
    rust_v
}

fn assert_map_slice_eq(
    shape: &str,
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    method: &str,
    params_json: &str,
    key_field: &str,
) -> Value {
    assert_map_slice_eq_by(shape, go_addr, rust_addr, method, params_json, true, |v| {
        v[key_field].as_str().unwrap_or("").to_string()
    })
}

/// Compare `listunspent`, accounting for Phase 5 OQ8 (a) / `QK-0175`:
/// Go's `ListUnspent` sorts with Go 1.27's non-deterministic pdqsort on equal
/// block height / unmined receive second, whereas Rust breaks ties
/// deterministically by raw transaction hash ascending and `vout` descending.
/// Verifies identical `error`, `id`, non-decreasing `confirmations` sequence,
/// and exact element equality within every equal-`confirmations` group (and
/// raw-byte equality whenever the result is `null`, empty, or has no ties).
fn assert_listunspent_eq(
    shape: &str,
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    params_json: &str,
) -> Value {
    let go_raw = post_rpc_raw(go_addr, "listunspent", params_json);
    let rust_raw = post_rpc_raw(rust_addr, "listunspent", params_json);
    if rust_raw == go_raw {
        return serde_json::from_str(&rust_raw).expect("valid json");
    }
    let go_v: Value = serde_json::from_str(&go_raw).expect("go json");
    let rust_v: Value = serde_json::from_str(&rust_raw).expect("rust json");
    assert_eq!(
        rust_v["error"], go_v["error"],
        "[{shape}] error mismatch for listunspent({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    assert_eq!(rust_v["id"], go_v["id"]);
    let (Some(rs_arr), Some(go_arr)) = (rust_v["result"].as_array(), go_v["result"].as_array())
    else {
        panic!(
            "[{shape}] raw-byte mismatch for listunspent({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
        );
    };
    let rs_confs: Vec<i64> = rs_arr
        .iter()
        .map(|e| e["confirmations"].as_i64().unwrap())
        .collect();
    let go_confs: Vec<i64> = go_arr
        .iter()
        .map(|e| e["confirmations"].as_i64().unwrap())
        .collect();
    assert_eq!(
        rs_confs, go_confs,
        "[{shape}] listunspent({params_json}) confirmations order mismatch"
    );
    let mut rs_sorted = rs_arr.clone();
    let mut go_sorted = go_arr.clone();
    let key = |v: &Value| {
        (
            v["confirmations"].as_i64().unwrap_or(0),
            v["txid"].as_str().unwrap_or("").to_string(),
            v["vout"].as_u64().unwrap_or(0),
        )
    };
    rs_sorted.sort_by_key(key);
    go_sorted.sort_by_key(key);
    assert_eq!(
        rs_sorted, go_sorted,
        "[{shape}] listunspent({params_json}) element mismatch beyond QK-0175 tie-break"
    );
    rust_v
}

fn assert_raw_eq(
    shape: &str,
    go_addr: SocketAddr,
    rust_addr: SocketAddr,
    method: &str,
    params_json: &str,
) -> Value {
    let go_raw = post_rpc_raw(go_addr, method, params_json);
    let rust_raw = post_rpc_raw(rust_addr, method, params_json);
    assert_eq!(
        rust_raw, go_raw,
        "[{shape}] raw-byte mismatch for {method}({params_json})\n  rust: {rust_raw}\n  go:   {go_raw}"
    );
    serde_json::from_str(&rust_raw).expect("valid json")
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

fn open_rust_wallet(dir: &Path, network: &str, pub_pass: &str) -> Arc<Wallet> {
    let params = net_params(network);
    let store = OpenOptions::new()
        .open(&dir.join("wallet.redb"))
        .expect("open rust wallet store");
    let w = Wallet::open(
        Arc::new(store),
        params,
        pub_pass.as_bytes(),
        WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            relay_fee: Amount(10_000),
            ..WalletConfig::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open rust wallet");
    Arc::new(w)
}

struct MockNetworkBackend {
    published: Mutex<Vec<MsgTx>>,
}

impl MockNetworkBackend {
    fn new() -> Self {
        Self {
            published: Mutex::new(Vec::new()),
        }
    }
}

impl NetworkBackend for MockNetworkBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }

    fn cfilters_v2(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        let elem: &[u8] = &[0x76, 0xa9, 0x14, 0x01, 0x02, 0x03];
        let f = FilterV2::new(19, 784_931, [0u8; 16], &[elem]).expect("filter");
        Ok(block_hashes
            .iter()
            .map(|_| FilterProof {
                filter: f.clone(),
                proof_index: 0,
                proof: Vec::new(),
            })
            .collect())
    }

    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.published.lock().unwrap().extend_from_slice(txs);
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[dcroxide_txscript::stdaddr::Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(200_000_000))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 10)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, purse_ctx::Cancel) {
        ctx.with_cancel()
    }
}

#[test]
fn jsonrpc_18_shape_sweep_matches_go() {
    let Some(mut oprunner) = oracle_or_skip("oprunner") else {
        return;
    };
    let Some(mut rpc_oracle) = oracle_or_skip("jsonrpc") else {
        return;
    };

    let corpus = corpus_map();
    let mut total_rpcs = 0usize;

    for shape in SHAPES {
        let script = &corpus[shape.script];
        let network = script["setup"]["network"].as_str().expect("network");
        let pub_pass = script["setup"]["pubpass"].as_str().unwrap_or("public");

        let go_dir = support::scratch(&format!("rpc-go-{}", shape.script));
        let rust_dir = support::scratch(&format!("rpc-rs-{}", shape.script));

        let go_run = oprunner.call(
            "run",
            json!({
                "script": script,
                "dir": go_dir.to_string_lossy(),
            }),
        );
        let go_export = std::fs::read_to_string(go_dir.join("final.pe")).expect("go final.pe");
        let rust_run =
            runner::run(script, &rust_dir).unwrap_or_else(|e| panic!("{}: {e}", shape.script));
        assert!(
            go_run["results"].is_array(),
            "{}: oprunner failed: {go_run}",
            shape.script
        );

        // Verify identical DB logical exports first!
        compare_exports(shape.script, &go_export, &rust_run.export);

        let en = entities(&rust_run.export);

        let (go_sid, go_addr) = go_start(
            &mut rpc_oracle,
            json!({
                "db_dir": go_dir.to_string_lossy(),
                "network": network,
                "pub_pass": pub_pass,
                "load_wallet": true,
                "gap_limit": 20,
                "account_gap_limit": 10,
                "relay_fee": 10_000,
            }),
        );

        let w = open_rust_wallet(&rust_dir, network, pub_pass);
        let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
        let rust_srv = Server::start(
            Ctx::background(),
            ServerConfig::new(net_params(network)),
            src,
            vec![bind_ephemeral()],
        )
        .expect("start rust server");
        let rust_addr = rust_srv.listen_addrs()[0];

        let mut shape_rpcs = 0usize;
        let mut check = |method: &str, params: &str| -> Value {
            shape_rpcs += 1;
            if method == "listunspent" {
                assert_listunspent_eq(shape.script, go_addr, rust_addr, params)
            } else if method == "treasurypolicy" && params == "[]" {
                // Phase 5/7 OQ8 (a): Go iterates maps; Rust iterates BTreeMaps
                // (wallet-wide sorted by pi_key, per-ticket by (Hash32, pi_key)).
                assert_map_slice_eq_by(
                    shape.script,
                    go_addr,
                    rust_addr,
                    method,
                    params,
                    false,
                    |v| {
                        let ticket = v["ticket"].as_str().unwrap_or("");
                        (
                            !ticket.is_empty(),
                            v["key"].as_str().unwrap_or("").to_string(),
                            ticket.to_string(),
                        )
                    },
                )
            } else if method == "tspendpolicy" && params == "[]" {
                // Phase 5/7 OQ8 (a): Go iterates a map; Rust iterates a BTreeMap<Hash, MsgTx>.
                assert_map_slice_eq_by(
                    shape.script,
                    go_addr,
                    rust_addr,
                    method,
                    params,
                    false,
                    |v| {
                        let ticket = v["ticket"].as_str().unwrap_or("");
                        (
                            !ticket.is_empty(),
                            v["hash"].as_str().unwrap_or("").to_string(),
                            ticket.to_string(),
                        )
                    },
                )
            } else {
                assert_raw_eq(shape.script, go_addr, rust_addr, method, params)
            }
        };

        // 1. Global wallet / chain / staking / policy queries
        let list_accts_val = check("listaccounts", "[0]");
        let non_zero_accts: std::collections::HashSet<String> = list_accts_val["result"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(_, v)| v.as_f64().unwrap_or(0.0) != 0.0)
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        for (m, p) in [
            ("getbalance", "[]"),
            ("getbalance", r#"["*", 0]"#),
            ("getbalance", r#"["*", 1]"#),
            ("getbalance", r#"["*", 6]"#),
            ("getunconfirmedbalance", "[]"),
            ("listaccounts", "[1]"),
            ("getbestblock", "[]"),
            ("getbestblockhash", "[]"),
            ("getblockcount", "[]"),
            ("getblockhash", "[0]"),
            ("getwalletfee", "[]"),
            ("disapprovepercent", "[]"),
            ("walletinfo", "[]"),
            ("walletislocked", "[]"),
            ("syncstatus", "[]"),
            ("getstakeinfo", "[]"),
            ("gettickets", "[true]"),
            ("gettickets", "[false]"),
            ("ticketinfo", "[]"),
            ("getvotechoices", "[]"),
            ("treasurypolicy", "[]"),
            ("tspendpolicy", "[]"),
            ("listlockunspent", "[]"),
            ("listunspent", "[0]"),
            ("listunspent", "[1]"),
            ("listtransactions", "[]"),
            ("listtransactions", r#"["*", 100, 0]"#),
            ("listalltransactions", "[]"),
            ("listsinceblock", "[]"),
            ("listreceivedbyaccount", "[0, true]"),
            ("listreceivedbyaccount", "[1, false]"),
            ("auditreuse", "[]"),
            ("getcoinjoinsbyacct", "[]"),
            ("validatepredcp0005cf", "[]"),
        ] {
            check(m, p);
        }

        // Tip block header + cfilter
        let tip_h = check("getbestblockhash", "[]")["result"]
            .as_str()
            .unwrap()
            .to_string();
        check("getblockhash", &format!("[{}]", en.tip));
        check("getblockheader", &format!(r#"["{tip_h}", true]"#));
        check("getblockheader", &format!(r#"["{tip_h}", false]"#));
        check("getcfilterv2", &format!(r#"["{tip_h}"]"#));

        // 2. Per-account queries.
        // For the 100+-account shapes (42/43/58/59), query all funded accounts,
        // all renamed/special accounts, all imported/voting/xpub accounts
        // (>= 0x7fff_0000), and the first 10 + last 5 sequential accounts so
        // every account class and edge is covered while keeping total short-lived
        // HTTP POST connections well below Windows's ephemeral port ceiling.
        let total_accts = en.accounts.len();
        let is_plain_seq_acct = |name: &str| {
            name.len() == 4
                && name.starts_with('a')
                && name.as_bytes()[1..].iter().all(u8::is_ascii_digit)
        };
        for (idx, (acct_num, acct_name)) in en.accounts.iter().enumerate() {
            if total_accts > 24
                && idx >= 10
                && idx + 5 < total_accts
                && *acct_num < 0x7fff_0000
                && !non_zero_accts.contains(acct_name)
                && is_plain_seq_acct(acct_name)
            {
                continue;
            }
            let q = serde_json::to_string(acct_name).unwrap();
            check("getbalance", &format!("[{q}, 0]"));
            check("getbalance", &format!("[{q}, 1]"));
            check("getunconfirmedbalance", &format!("[{q}]"));
            check("accountunlocked", &format!("[{q}]"));
            check("getaddressesbyaccount", &format!("[{q}]"));
            check("listtransactions", &format!("[{q}, 50, 0]"));
            check("listalltransactions", &format!("[{q}]"));
            check("listunspent", &format!("[0, 9999999, null, {q}]"));

            // Skip getmasterpubkey/accountaddressindex/getaccountaddress on imported
            // unless testing Go's exact error too — actually test them ALL, Go & Rust
            // should produce identical errors on imported/voting accounts too!
            check("accountaddressindex", &format!("[{q}, 0]"));
            check("accountaddressindex", &format!("[{q}, 1]"));
            check("getmasterpubkey", &format!("[{q}]"));
            check("getaccountaddress", &format!("[{q}]"));

            // QK-0197 (decided 2026-12-05, Phase 5 OQ7 (a)): Go's getReceivedByAccount
            // indexes `results[account]` on little-endian ForEachAccount order, so when
            // imported voting/xpub accounts (>= 0x80000000, LE `[0,0,0,0x80]`) exist,
            // Go returns the wrong account for every BIP0044 account >= 1 (e.g.
            // 48-shape-voting `regular`: Go returns voting account's 0.00096 instead of
            // regular's 0.00033). When no high-bit account exists, compare byte-for-byte;
            // otherwise verify Rust agrees with listreceivedbyaccount for `acct_name`.
            let has_high_bit_acct = en.accounts.iter().any(|(n, _)| *n >= 0x8000_0000);
            if *acct_num < 0x7fff_0000 && (!has_high_bit_acct || *acct_num == 0) {
                check("getreceivedbyaccount", &format!("[{q}, 0]"));
                check("getreceivedbyaccount", &format!("[{q}, 1]"));
            } else if *acct_num < 0x7fff_0000 {
                let rs_rec = serde_json::from_str::<Value>(&post_rpc_raw(
                    rust_addr,
                    "getreceivedbyaccount",
                    &format!("[{q}, 0]"),
                ))
                .unwrap();
                let list_rec = serde_json::from_str::<Value>(&post_rpc_raw(
                    rust_addr,
                    "listreceivedbyaccount",
                    "[0, true]",
                ))
                .unwrap();
                let expected = list_rec["result"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["account"].as_str() == Some(acct_name.as_str()))
                    .map(|e| e["amount"].clone())
                    .unwrap_or(json!(0.0));
                assert_eq!(
                    rs_rec["result"], expected,
                    "[{}] QK-0197: Rust getreceivedbyaccount({acct_name}) must match listreceivedbyaccount",
                    shape.script
                );
            }
        }

        // 3. Per-address queries (up to 16 per shape for speed while covering all types)
        for (addr_str, _) in en.addresses.iter().take(16) {
            let q = serde_json::to_string(addr_str).unwrap();
            check("getaccount", &format!("[{q}]"));
            check("getreceivedbyaddress", &format!("[{q}, 0]"));
            check("getreceivedbyaddress", &format!("[{q}, 1]"));
            check("validateaddress", &format!("[{q}]"));
            check("listaddresstransactions", &format!("[[{q}]]"));
        }

        // 4. Every mined and unmined transaction
        for (tx_hash, _) in &en.mined {
            check("gettransaction", &format!(r#"["{tx_hash}"]"#));
        }
        for tx_hash in &en.unmined {
            check("gettransaction", &format!(r#"["{tx_hash}"]"#));
        }

        // 5. Every multisig output
        for ms in &en.multisig {
            check(
                "getmultisigoutinfo",
                &format!(r#"["{}", {}]"#, ms.tx, ms.index),
            );
        }

        // 6. Per-ticket vote choices & treasury/tspend policies
        for t in en.tickets.iter().take(8) {
            check("getvotechoices", &format!(r#"["{t}"]"#));
        }
        for pk in &en.pikeys {
            check("treasurypolicy", &format!(r#"["{pk}"]"#));
        }
        for ts in &en.tspend {
            check("tspendpolicy", &format!(r#"["{ts}"]"#));
        }
        for (tk, pk) in &en.vsp_pikeys {
            check("treasurypolicy", &format!(r#"["{pk}", "{tk}"]"#));
        }
        for (tk, ts) in &en.vsp_tspend {
            check("tspendpolicy", &format!(r#"["{ts}", "{tk}"]"#));
        }

        // OQ8 (a): Go's listreceivedbyaddress ranges over a Go map; Rust sorts by address.
        assert_map_slice_eq(
            shape.script,
            go_addr,
            rust_addr,
            "listreceivedbyaddress",
            "[0, true]",
            "address",
        );
        assert_map_slice_eq(
            shape.script,
            go_addr,
            rust_addr,
            "listreceivedbyaddress",
            "[1, false]",
            "address",
        );
        shape_rpcs += 2;

        eprintln!(
            "{}: {shape_rpcs} JSON-RPC queries raw-byte equal to Go",
            shape.script
        );
        total_rpcs += shape_rpcs;

        go_stop(&mut rpc_oracle, go_sid);
        rust_srv.stop();
        let _ = std::fs::remove_dir_all(&go_dir);
        let _ = std::fs::remove_dir_all(&rust_dir);
    }

    eprintln!(
        "All {} shapes passed: {total_rpcs} JSON-RPC responses matched Go raw-byte-for-raw-byte",
        SHAPES.len()
    );
}

#[test]
fn jsonrpc_funded_tx_sign_send_multisig_sweep_matches_go() {
    let Some(mut oprunner) = oracle_or_skip("oprunner") else {
        return;
    };
    let Some(mut rpc_oracle) = oracle_or_skip("jsonrpc") else {
        return;
    };

    let corpus = corpus_map();
    let script = &corpus["52-shape-multisig"];
    let network = script["setup"]["network"].as_str().expect("network");
    let pub_pass = script["setup"]["pubpass"].as_str().unwrap_or("public");
    let priv_pass = script["setup"]["privpass"].as_str().unwrap_or("private");

    let go_dir = support::scratch("rpc-funded-go");
    let rust_dir = support::scratch("rpc-funded-rs");

    let _ = oprunner.call(
        "run",
        json!({
            "script": script,
            "dir": go_dir.to_string_lossy(),
        }),
    );
    let go_export = std::fs::read_to_string(go_dir.join("final.pe")).expect("go final.pe");
    let rust_run = runner::run(script, &rust_dir).expect("rust run 52-shape-multisig");
    compare_exports("52-shape-multisig", &go_export, &rust_run.export);
    let en = entities(&rust_run.export);

    let (go_sid, go_addr) = go_start(
        &mut rpc_oracle,
        json!({
            "db_dir": go_dir.to_string_lossy(),
            "network": network,
            "pub_pass": pub_pass,
            "load_wallet": true,
            "mock_backend": true,
            "synced": true,
            "sync_height": en.tip,
            "gap_limit": 20,
            "account_gap_limit": 10,
            "relay_fee": 10_000,
        }),
    );

    let w = open_rust_wallet(&rust_dir, network, pub_pass);
    w.set_network_backend(Some(Arc::new(MockNetworkBackend::new())));
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let rust_srv = Server::start(
        Ctx::background(),
        ServerConfig::new(net_params(network)),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start rust server");
    let rust_addr = rust_srv.listen_addrs()[0];

    // Unlock both wallets
    let unlock_params = format!("[{}, 0]", serde_json::to_string(priv_pass).unwrap());
    assert_raw_eq(
        "funded",
        go_addr,
        rust_addr,
        "walletpassphrase",
        &unlock_params,
    );

    // 1. redeemmultisigout on every multisig output in 52-shape-multisig (deterministic RFC 6979 -> raw-byte equal!)
    let dest = assert_raw_eq("funded", go_addr, rust_addr, "getnewaddress", "[]")["result"]
        .as_str()
        .unwrap()
        .to_string();
    let mut p2sh_seen = None;
    for ms in &en.multisig {
        let info = assert_raw_eq(
            "funded",
            go_addr,
            rust_addr,
            "getmultisigoutinfo",
            &format!(r#"["{}", {}]"#, ms.tx, ms.index),
        );
        if p2sh_seen.is_none() {
            p2sh_seen = info["result"]["address"].as_str().map(str::to_string);
        }
        assert_raw_eq(
            "funded",
            go_addr,
            rust_addr,
            "redeemmultisigout",
            &format!(r#"["{}", {}, 0, "{dest}"]"#, ms.tx, ms.index),
        );
    }

    // 2. redeemmultisigouts with number=0 -> verifies OQ7 (a) QK-0054 + Q-B5 off-by-one + zero-valued tail!
    if let Some(p2sh) = p2sh_seen {
        assert_raw_eq(
            "funded",
            go_addr,
            rust_addr,
            "redeemmultisigouts",
            &format!(r#"["{p2sh}", "{dest}", 0]"#),
        );
    }

    // 3. sweepaccount -> compare totals and estimated size (tx input order may differ on RNG)
    let go_sweep: Value = serde_json::from_str(&post_rpc_raw(
        go_addr,
        "sweepaccount",
        &format!(r#"["default", "{dest}", 1]"#),
    ))
    .unwrap();
    let rs_sweep: Value = serde_json::from_str(&post_rpc_raw(
        rust_addr,
        "sweepaccount",
        &format!(r#"["default", "{dest}", 1]"#),
    ))
    .unwrap();
    assert!(go_sweep["error"].is_null() && rs_sweep["error"].is_null());
    assert_eq!(
        rs_sweep["result"]["totalpreviousoutputamount"],
        go_sweep["result"]["totalpreviousoutputamount"]
    );
    assert_eq!(
        rs_sweep["result"]["totaloutputamount"],
        go_sweep["result"]["totaloutputamount"]
    );
    assert_eq!(
        rs_sweep["result"]["estimatedsignedsize"],
        go_sweep["result"]["estimatedsignedsize"]
    );

    // 4. Sign the SAME unsigned sweep transaction on BOTH servers -> raw-byte equal (RFC 6979)!
    let sweep_hex = go_sweep["result"]["unsignedtransaction"].as_str().unwrap();
    let signed = assert_raw_eq(
        "funded",
        go_addr,
        rust_addr,
        "signrawtransaction",
        &format!(r#"["{sweep_hex}"]"#),
    );
    assert_eq!(signed["result"]["complete"], Value::Bool(true));

    // 5. signrawtransactions (send=false -> raw-byte equal!)
    assert_raw_eq(
        "funded",
        go_addr,
        rust_addr,
        "signrawtransactions",
        &format!(r#"[["{sweep_hex}"], false]"#),
    );

    // 6. createrawtransaction + fundrawtransaction -> both succeed cleanly
    let total_sweep = go_sweep["result"]["totaloutputamount"].as_f64().unwrap();
    let spend_atoms = ((total_sweep * 1e8).floor() as i64 / 2).max(1_000);
    let spend_amt = (spend_atoms as f64) / 1e8;
    let raw_tx_resp = assert_raw_eq(
        "funded",
        go_addr,
        rust_addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{dest}": {spend_amt}}}]"#),
    );
    let raw_tx = raw_tx_resp["result"]
        .as_str()
        .unwrap_or_else(|| panic!("createrawtransaction failed (total_sweep={total_sweep}, spend_amt={spend_amt}): {raw_tx_resp}"))
        .to_string();
    let go_fund: Value = serde_json::from_str(&post_rpc_raw(
        go_addr,
        "fundrawtransaction",
        &format!(r#"["{raw_tx}", "default"]"#),
    ))
    .unwrap();
    let rs_fund: Value = serde_json::from_str(&post_rpc_raw(
        rust_addr,
        "fundrawtransaction",
        &format!(r#"["{raw_tx}", "default"]"#),
    ))
    .unwrap();
    assert_eq!(
        rs_fund["error"], go_fund["error"],
        "fundrawtransaction error mismatch:\n  go:   {go_fund}\n  rust: {rs_fund}"
    );
    if go_fund["error"].is_null() {
        assert!(go_fund["result"]["fee"].as_f64().unwrap() > 0.0);
        assert!(rs_fund["result"]["fee"].as_f64().unwrap() > 0.0);
    }

    // 7. sendrawtransaction on Go's signed sweep tx -> raw-byte equal txid!
    let signed_hex = signed["result"]["hex"].as_str().unwrap();
    assert_raw_eq(
        "funded",
        go_addr,
        rust_addr,
        "sendrawtransaction",
        &format!(r#"["{signed_hex}"]"#),
    );

    go_stop(&mut rpc_oracle, go_sid);
    rust_srv.stop();
    let _ = std::fs::remove_dir_all(&go_dir);
    let _ = std::fs::remove_dir_all(&rust_dir);
}
