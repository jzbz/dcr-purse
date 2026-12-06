// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 6 RPC-mode sync and rescan workloads (ADR-0014 §4 Phase 6 row:
//! `RPC-mode sync and rescan` no slower than Go), mirroring
//! `tools/oracle/cmd/bench/rpcsync.go` input-for-input and check-for-check.
//!
//! When `PURSE_BENCH_RPC_ADDR` is set, both sides connect to that live `dcrd`
//! (or `dcroxide`) node over WebSocket (`wss://` with `PURSE_BENCH_RPC_CA`, or
//! `ws://` when `PURSE_BENCH_RPC_INSECURE=1`). When unset, `drive` starts a
//! single shared loopback RFC 6455 mock `dcrd` server serving a deterministic
//! seeded simnet chain so both Rust and Go benchmark against the exact same
//! WebSocket server on every platform without requiring an external node.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dcroxide_chaincfg::{Params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_standalone::{compact_to_big, hash_to_big};
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut,
    TxSerializeType,
};
use purse_ctx::Ctx;
use purse_dcrd_client::json::encode_hex_lower;
use purse_dcrutil::Amount;
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START, HdVersions};
use purse_rpcsync::{Callbacks, RpcOptions, Syncer};
use purse_snacl::{Limits, OsRandom};
use purse_store::{BirthState, Hash32, OpenOptions};
use purse_testutil::SplitMix64;
use purse_wallet::{BlockIdentifier, Config as WalletConfig, Wallet};
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};

use crate::harness::Harness;

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";
const MOCK_USER: &str = "benchuser";
const MOCK_PASS: &str = "benchpass";

/// Default 32-byte benchmark seed (`0, 1, ..., 31`), matching `workloads.rs`.
fn default_seed() -> [u8; 32] {
    let mut s = [0u8; 32];
    for (i, b) in s.iter_mut().enumerate() {
        *b = i as u8;
    }
    s
}

fn parse_seed_hex(s: &str) -> [u8; 32] {
    let t = s.trim();
    assert_eq!(
        t.len(),
        64,
        "PURSE_BENCH_RPC_SEED_HEX must be 64 hex chars (32 bytes)"
    );
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).expect("valid hex seed");
    }
    out
}

/// Number of blocks served by the built-in loopback mock `dcrd` server when
/// `PURSE_BENCH_RPC_ADDR` is not set.
pub fn mock_block_count(smoke: bool) -> u32 {
    if smoke { 128 } else { 10_000 }
}

fn mock_tx_count(smoke: bool) -> u32 {
    if smoke { 16 } else { 100 }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("create bench tempdir");
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// =============================================================================
// Shared RFC 6455 loopback mock `dcrd` server (used when PURSE_BENCH_RPC_ADDR
// is unset so both Rust and Go benchmark against the exact same server)
// =============================================================================

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn ws_accept_key(sec_key: &str) -> String {
    let mut h = Sha1::new();
    h.update(sec_key.trim().as_bytes());
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(&h.finalize())
}

fn server_handshake(stream: &mut TcpStream) -> io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let req = String::from_utf8_lossy(&buf);
    let mut ws_key = None;
    for line in req.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("sec-websocket-key")
        {
            ws_key = Some(v.trim().to_string());
        }
    }
    let key = ws_key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no ws key"))?;
    let accept = ws_accept_key(&key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn write_server_frame(w: &mut TcpStream, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut hdr = Vec::with_capacity(10);
    hdr.push(0x80 | (opcode & 0x0f));
    if payload.len() <= 125 {
        hdr.push(payload.len() as u8);
    } else if payload.len() <= 65535 {
        hdr.push(126);
        hdr.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        hdr.push(127);
        hdr.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    w.write_all(&hdr)?;
    w.write_all(payload)?;
    w.flush()
}

fn read_client_message(r: &mut TcpStream, w_mu: &Mutex<TcpStream>) -> io::Result<Option<String>> {
    let mut acc = Vec::new();
    loop {
        let mut h = [0u8; 2];
        if let Err(e) = r.read_exact(&mut h) {
            return if e.kind() == io::ErrorKind::UnexpectedEof
                || e.kind() == io::ErrorKind::ConnectionReset
            {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let fin = (h[0] & 0x80) != 0;
        let opcode = h[0] & 0x0f;
        let masked = (h[1] & 0x80) != 0;
        let mut len = u64::from(h[1] & 0x7f);
        if len == 126 {
            let mut ext = [0u8; 2];
            r.read_exact(&mut ext)?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            r.read_exact(&mut ext)?;
            len = u64::from_be_bytes(ext);
        }
        let mut mask = [0u8; 4];
        if masked {
            r.read_exact(&mut mask)?;
        }
        let mut data = vec![0u8; len as usize];
        r.read_exact(&mut data)?;
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        match opcode {
            0x8 => {
                let _ = write_server_frame(&mut w_mu.lock().unwrap(), 0x8, &[]);
                return Ok(None);
            }
            0x9 => {
                let _ = write_server_frame(&mut w_mu.lock().unwrap(), 0xa, &data);
            }
            0xa => {}
            0x0..=0x2 => {
                acc.extend_from_slice(&data);
                if fin {
                    let s = String::from_utf8(acc)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    return Ok(Some(s));
                }
            }
            _ => {}
        }
    }
}

struct MockChainData {
    net_id: u32,
    headers_hex: Vec<String>,
    hashes_hex: Vec<String>,
    hash_to_height: HashMap<String, usize>,
    cfilters_hex: Vec<String>,
    /// Block height -> serialized hex transactions relevant to the wallet.
    wallet_txs_by_height: HashMap<usize, Vec<(String, Vec<u8>)>>,
    /// Raw block hex for blocks that contain wallet transactions.
    blocks_hex_by_hash: HashMap<String, String>,
    /// Used testnet/simnet address strings (for `existsaddresses`).
    used_addrs: HashSet<String>,
}

fn p2pkh_addr_and_script(pub_key: &[u8], params: &Params) -> (String, Vec<u8>) {
    let addr =
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(pub_key), params)
            .expect("20-byte hash");
    (addr.encode(), addr.payment_script().1)
}

fn build_mock_chain(smoke: bool) -> Arc<MockChainData> {
    let params = simnet_params();
    let n_blocks = mock_block_count(smoke) as usize;
    let n_txs = mock_tx_count(smoke) as usize;
    let seed = default_seed();

    // Derive target addresses on SLIP0044 coin type 115' (simnet):
    // Account 0 external 0..8, Account 0 internal 0..4, Account 1 external 0..4.
    let hd_ver = HdVersions {
        private: params.hd_private_key_id,
        public: params.hd_public_key_id,
    };
    let master = ExtendedKey::new_master(&seed, &hd_ver).expect("master key");
    let purpose = master.child(44 + HARDENED_KEY_START).expect("44'");
    let coin = purpose
        .child(params.slip0044_coin_type + HARDENED_KEY_START)
        .expect("coin'");

    let mut targets: Vec<(String, Vec<u8>)> = Vec::new();
    for (acct, branch, count) in [(0u32, 0u32, 8u32), (0, 1, 4), (1, 0, 4)] {
        let acct_key = coin.child(acct + HARDENED_KEY_START).expect("acct'");
        let br_key = acct_key.child(branch).expect("branch");
        for idx in 0..count {
            let k = br_key.child(idx).expect("idx");
            targets.push(p2pkh_addr_and_script(k.serialized_pub_key(), &params));
        }
    }

    let mut used_addrs = HashSet::new();
    let mut wallet_txs_by_height: HashMap<usize, Vec<(MsgTx, String, Vec<u8>)>> = HashMap::new();
    let mut rng = SplitMix64(0x7270_6373_796e_6301);

    let step = (n_blocks - 2).max(1) / n_txs.max(1);
    for i in 0..n_txs {
        let ht = (1 + i * step.max(1)).min(n_blocks);
        let (ref addr_str, ref pk_script) = targets[i % targets.len()];
        used_addrs.insert(addr_str.clone());

        let mut prev_hash = [0u8; 32];
        for chunk in prev_hash.as_chunks_mut::<8>().0 {
            *chunk = rng.next_u64().to_le_bytes();
        }
        let tx = MsgTx {
            ser_type: TxSerializeType::Full,
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash(prev_hash),
                    index: 0,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 100_000_000,
                block_height: 0,
                block_index: u32::MAX,
                signature_script: Vec::new(),
            }],
            tx_out: vec![TxOut {
                value: 10_000_000 + (i as i64) * 100_000,
                version: 0,
                pk_script: pk_script.clone(),
            }],
            lock_time: 0,
            expiry: 0,
        };
        let tx_hex = encode_hex_lower(&tx.serialize());
        wallet_txs_by_height
            .entry(ht)
            .or_default()
            .push((tx, tx_hex, pk_script.clone()));
    }

    let genesis = params.genesis_block.header;
    let genesis_hash = genesis.block_hash();
    let genesis_cf = FilterV2::new(
        blockcf2::B,
        blockcf2::M,
        blockcf2::key(&genesis.merkle_root),
        &[] as &[&[u8]],
    )
    .expect("genesis cf");

    let mut headers_hex = Vec::with_capacity(n_blocks + 1);
    let mut hashes_hex = Vec::with_capacity(n_blocks + 1);
    let mut hash_to_height = HashMap::with_capacity(n_blocks + 1);
    let mut cfilters_hex = Vec::with_capacity(n_blocks + 1);
    let mut blocks_hex_by_hash = HashMap::new();

    headers_hex.push(encode_hex_lower(&genesis.serialize()));
    let gh_str = genesis_hash.to_string();
    hash_to_height.insert(gh_str.clone(), 0);
    hashes_hex.push(gh_str);
    cfilters_hex.push(encode_hex_lower(genesis_cf.bytes()));

    let mut prev_hash = genesis_hash;
    let mut prev_ts = genesis.timestamp;
    let bits = params.pow_limit_bits;
    let target = compact_to_big(bits);

    for ht in 1..=n_blocks {
        let mut hdr = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
            .expect("zero header")
            .0;
        hdr.version = 1;
        hdr.prev_block = prev_hash;
        hdr.height = ht as u32;
        hdr.bits = bits;
        hdr.sbits = params.minimum_stake_diff;
        hdr.timestamp = prev_ts + 1;
        hdr.voters = if i64::from(ht as u32) >= params.stake_validation_height {
            5
        } else {
            0
        };

        let mut block_txs: Vec<MsgTx> = Vec::new();
        let mut cf_entries: Vec<&[u8]> = Vec::new();
        if let Some(list) = wallet_txs_by_height.get(&ht) {
            for (tx, _tx_hex, pk_script) in list {
                block_txs.push(tx.clone());
                cf_entries.push(pk_script.as_slice());
            }
        }
        let mut blk = MsgBlock {
            header: hdr,
            transactions: block_txs,
            stransactions: Vec::new(),
        };
        blk.header.merkle_root = dcroxide_standalone::calc_combined_tx_tree_merkle_root(
            &blk.transactions,
            &blk.stransactions,
        );
        let cf = FilterV2::new(
            blockcf2::B,
            blockcf2::M,
            blockcf2::key(&blk.header.merkle_root),
            &cf_entries,
        )
        .expect("regular cf");
        let cf_hash = cf.hash();
        // DCP0005 cfilterv2 commitment lives in `header.stake_root`; with
        // `proof_index = 0` and empty `proofhashes`, `verify_inclusion_proof`
        // checks `header.stake_root == cf.hash()`.
        blk.header.stake_root = cf_hash;

        // Solve trivial simnet PoW (`0x207fffff`, succeeds in ~1-2 nonces).
        let mut nonce = 0u32;
        let hash = loop {
            blk.header.nonce = nonce;
            let h = blk.header.block_hash();
            if hash_to_big(&h) <= target {
                break h;
            }
            nonce = nonce.wrapping_add(1);
        };

        let h_str = hash.to_string();
        headers_hex.push(encode_hex_lower(&blk.header.serialize()));
        hash_to_height.insert(h_str.clone(), ht);
        hashes_hex.push(h_str.clone());
        cfilters_hex.push(encode_hex_lower(cf.bytes()));
        if !blk.transactions.is_empty() {
            blocks_hex_by_hash.insert(h_str, encode_hex_lower(&blk.serialize()));
        }

        prev_hash = hash;
        prev_ts = blk.header.timestamp;
    }

    let wallet_txs_hex: HashMap<usize, Vec<(String, Vec<u8>)>> = wallet_txs_by_height
        .into_iter()
        .map(|(ht, list)| {
            (
                ht,
                list.into_iter().map(|(_tx, hex, scr)| (hex, scr)).collect(),
            )
        })
        .collect();

    Arc::new(MockChainData {
        net_id: CurrencyNet::SIM_NET.0,
        headers_hex,
        hashes_hex,
        hash_to_height,
        cfilters_hex,
        wallet_txs_by_height: wallet_txs_hex,
        blocks_hex_by_hash,
        used_addrs,
    })
}

fn handle_mock_rpc(
    chain: &MockChainData,
    watched_addrs: &mut HashSet<String>,
    req: &Value,
) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req
        .get("params")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let result = match method {
        "getcurrentnet" => json!(chain.net_id),
        "version" => json!({
            "dcrdjsonrpcapi": {
                "versionstring": "8.3.0",
                "major": 8,
                "minor": 3,
                "patch": 0
            }
        }),
        "getblockchaininfo" => {
            let tip = (chain.headers_hex.len() - 1) as i64;
            json!({
                "chain": "simnet",
                "blocks": tip,
                "headers": tip,
                "syncheight": tip,
                "bestblockhash": chain.hashes_hex.last().unwrap(),
                "difficulty": 545_259_519u32,
                "difficultyratio": 1.0,
                "verificationprogress": 1.0,
                "initialblockdownload": false,
                "deployments": {}
            })
        }
        "getheaders" => {
            let locs = params
                .first()
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut start_idx = 0usize;
            for loc in locs {
                if let Some(h) = loc.as_str()
                    && let Some(&ht) = chain.hash_to_height.get(h)
                {
                    start_idx = ht + 1;
                    break;
                }
            }
            let end_idx = (start_idx + 2000).min(chain.headers_hex.len());
            let slice = if start_idx < chain.headers_hex.len() {
                &chain.headers_hex[start_idx..end_idx]
            } else {
                &[]
            };
            json!({ "headers": slice })
        }
        "getcfilterv2" => {
            let h = params.first().and_then(Value::as_str).unwrap_or("");
            if let Some(&ht) = chain.hash_to_height.get(h) {
                json!({
                    "blockhash": h,
                    "data": chain.cfilters_hex[ht],
                    "proofindex": 0,
                    "proofhashes": []
                })
            } else {
                return json!({
                    "jsonrpc": "1.0",
                    "id": id,
                    "result": null,
                    "error": { "code": -5, "message": "block not found" }
                });
            }
        }
        "existsaddresses" => {
            let addrs = params
                .first()
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut bits = vec![0u8; addrs.len().div_ceil(8)];
            for (i, a) in addrs.iter().enumerate() {
                if let Some(s) = a.as_str()
                    && chain.used_addrs.contains(s)
                {
                    bits[i / 8] |= 1u8 << (i % 8);
                }
            }
            json!(encode_hex_lower(&bits))
        }
        "loadtxfilter" => {
            let reload = params.first().and_then(Value::as_bool).unwrap_or(false);
            if reload {
                watched_addrs.clear();
            }
            if let Some(addrs) = params.get(1).and_then(Value::as_array) {
                for a in addrs {
                    if let Some(s) = a.as_str() {
                        watched_addrs.insert(s.to_owned());
                    }
                }
            }
            Value::Null
        }
        "rescan" => {
            let hashes = params
                .first()
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut discovered = Vec::new();
            for h_val in hashes {
                if let Some(h) = h_val.as_str()
                    && let Some(&ht) = chain.hash_to_height.get(h)
                    && let Some(txs) = chain.wallet_txs_by_height.get(&ht)
                {
                    let tx_hexes: Vec<&str> = txs.iter().map(|(hex, _)| hex.as_str()).collect();
                    discovered.push(json!({
                        "hash": h,
                        "transactions": tx_hexes
                    }));
                }
            }
            json!({ "discovereddata": discovered })
        }
        "getblock" => {
            let h = params.first().and_then(Value::as_str).unwrap_or("");
            if let Some(hex) = chain.blocks_hex_by_hash.get(h) {
                json!(hex)
            } else {
                return json!({
                    "jsonrpc": "1.0",
                    "id": id,
                    "result": null,
                    "error": { "code": -5, "message": "block not found" }
                });
            }
        }
        "getrawmempool" | "getmempooltspends" => json!([]),
        "getstakedifficulty" => json!({ "current": 2.0, "next": 2.0 }),
        "notifyblocks"
        | "rebroadcastwinners"
        | "notifytspend"
        | "notifywinningtickets"
        | "notifymixmessages" => Value::Null,
        other => {
            return json!({
                "jsonrpc": "1.0",
                "id": id,
                "result": null,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            });
        }
    };

    json!({
        "jsonrpc": "1.0",
        "id": id,
        "result": result,
        "error": null
    })
}

/// Shared loopback RFC 6455 mock `dcrd` server started by `purse-bench drive`
/// when `PURSE_BENCH_RPC_ADDR` is not already provided.
pub struct MockRpcServer {
    addr: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockRpcServer {
    /// Starts the mock server on an ephemeral loopback port.
    pub fn start(smoke: bool) -> Self {
        let chain = build_mock_chain(smoke);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock rpcsync server");
        let addr = listener.local_addr().unwrap().to_string();
        listener
            .set_nonblocking(true)
            .expect("nonblocking mock listener");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        let chain_c = Arc::clone(&chain);
                        workers.push(thread::spawn(move || {
                            if server_handshake(&mut stream).is_err() {
                                return;
                            }
                            let mut reader = match stream.try_clone() {
                                Ok(r) => r,
                                Err(_) => return,
                            };
                            let writer = Mutex::new(stream);
                            let mut watched = HashSet::new();
                            while let Ok(Some(msg)) = read_client_message(&mut reader, &writer) {
                                let Ok(req) = serde_json::from_str::<Value>(&msg) else {
                                    continue;
                                };
                                let resp = handle_mock_rpc(&chain_c, &mut watched, &req);
                                let body = serde_json::to_vec(&resp).unwrap();
                                if write_server_frame(&mut writer.lock().unwrap(), 0x1, &body)
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    /// Environment variables to pass to Rust and Go benchmark child processes.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            ("PURSE_BENCH_RPC_ADDR".to_owned(), self.addr.clone()),
            ("PURSE_BENCH_RPC_USER".to_owned(), MOCK_USER.to_owned()),
            ("PURSE_BENCH_RPC_PASS".to_owned(), MOCK_PASS.to_owned()),
            ("PURSE_BENCH_RPC_INSECURE".to_owned(), "1".to_owned()),
            ("PURSE_BENCH_RPC_NETWORK".to_owned(), "simnet".to_owned()),
        ]
    }
}

impl Drop for MockRpcServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// =============================================================================
// Peak anonymous RSS / VmHWM sampler (Linux, matching restore.rs)
// =============================================================================

#[cfg(target_os = "linux")]
struct MemSampler {
    stop: Arc<AtomicBool>,
    peak_anon_kib: Arc<AtomicU64>,
    peak_hwm_kib: Arc<AtomicU64>,
    handle: Option<thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl MemSampler {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak_anon_kib = Arc::new(AtomicU64::new(0));
        let peak_hwm_kib = Arc::new(AtomicU64::new(0));
        let s = Arc::clone(&stop);
        let pa = Arc::clone(&peak_anon_kib);
        let ph = Arc::clone(&peak_hwm_kib);
        let handle = thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                if let Ok(txt) = std::fs::read_to_string("/proc/self/status") {
                    for line in txt.lines() {
                        if let Some(v) = line.strip_prefix("RssAnon:") {
                            if let Some(n) =
                                v.split_whitespace().next().and_then(|x| x.parse().ok())
                            {
                                pa.fetch_max(n, Ordering::Relaxed);
                            }
                        } else if let Some(v) = line.strip_prefix("VmHWM:")
                            && let Some(n) =
                                v.split_whitespace().next().and_then(|x| x.parse().ok())
                        {
                            ph.fetch_max(n, Ordering::Relaxed);
                        }
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
        });
        Self {
            stop,
            peak_anon_kib,
            peak_hwm_kib,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        (
            self.peak_anon_kib.load(Ordering::Relaxed),
            self.peak_hwm_kib.load(Ordering::Relaxed),
        )
    }
}

// =============================================================================
// Benchmark configuration & execution
// =============================================================================

struct RpcBenchConfig {
    addr: String,
    user: String,
    pass: String,
    ca_pem: Vec<u8>,
    insecure: bool,
    network: String,
    params: Params,
    default_port: String,
    birth_height: u32,
    rescan_from: i32,
    seed: [u8; 32],
    _owned_mock: Option<MockRpcServer>,
}

impl RpcBenchConfig {
    fn from_env(smoke: bool) -> Self {
        let owned_mock = if std::env::var_os("PURSE_BENCH_RPC_ADDR").is_none() {
            Some(MockRpcServer::start(smoke))
        } else {
            None
        };
        let addr = match &owned_mock {
            Some(m) => m.addr.clone(),
            None => std::env::var("PURSE_BENCH_RPC_ADDR").expect("PURSE_BENCH_RPC_ADDR"),
        };
        let user = std::env::var("PURSE_BENCH_RPC_USER").unwrap_or_else(|_| MOCK_USER.to_owned());
        let pass = std::env::var("PURSE_BENCH_RPC_PASS").unwrap_or_else(|_| MOCK_PASS.to_owned());
        let insecure = owned_mock.is_some()
            || std::env::var("PURSE_BENCH_RPC_INSECURE")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
        let ca_pem = if insecure {
            Vec::new()
        } else {
            let p = std::env::var("PURSE_BENCH_RPC_CA")
                .expect("PURSE_BENCH_RPC_CA must be set when PURSE_BENCH_RPC_INSECURE != 1");
            std::fs::read(&p).expect("read PURSE_BENCH_RPC_CA")
        };
        let network =
            std::env::var("PURSE_BENCH_RPC_NETWORK").unwrap_or_else(|_| "simnet".to_owned());
        let (params, default_port) = match network.as_str() {
            "simnet" => (simnet_params(), "19556".to_owned()),
            "testnet3" => (testnet3_params(), "19109".to_owned()),
            other => panic!("unsupported PURSE_BENCH_RPC_NETWORK={other:?}"),
        };
        let birth_height: u32 = std::env::var("PURSE_BENCH_RPC_BIRTH_HEIGHT")
            .ok()
            .map(|s| s.parse().expect("PURSE_BENCH_RPC_BIRTH_HEIGHT u32"))
            .unwrap_or(0);
        let rescan_from: i32 = std::env::var("PURSE_BENCH_RPC_RESCAN_FROM")
            .ok()
            .map(|s| s.parse().expect("PURSE_BENCH_RPC_RESCAN_FROM i32"))
            .unwrap_or_else(|| i32::try_from(birth_height).unwrap_or(0));
        let seed = std::env::var("PURSE_BENCH_RPC_SEED_HEX")
            .ok()
            .map(|s| parse_seed_hex(&s))
            .unwrap_or_else(default_seed);

        Self {
            addr,
            user,
            pass,
            ca_pem,
            insecure,
            network,
            params,
            default_port,
            birth_height,
            rescan_from,
            seed,
            _owned_mock: owned_mock,
        }
    }

    fn rpc_options(&self) -> RpcOptions {
        RpcOptions {
            address: self.addr.clone(),
            default_port: self.default_port.clone(),
            user: self.user.clone(),
            pass: self.pass.clone(),
            ca: self.ca_pem.clone(),
            insecure: self.insecure,
            ..RpcOptions::default()
        }
    }
}

fn create_fresh_wallet(path: &Path, cfg: &RpcBenchConfig) -> Arc<Wallet> {
    let store = Arc::new(OpenOptions::new().create(path).expect("create redb store"));
    purse_wallet::create(
        &store,
        &cfg.params,
        PUB_PASS,
        PRIV_PASS,
        Some(&cfg.seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
    let wcfg = WalletConfig {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..WalletConfig::default()
    };
    let w = Wallet::open(
        store,
        cfg.params.clone(),
        PUB_PASS,
        wcfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open wallet");
    w.unlock(PRIV_PASS, None).expect("unlock wallet");
    if cfg.birth_height > 0 {
        w.set_birth_state(&BirthState {
            hash: Hash32([0; 32]),
            height: cfg.birth_height,
            time: 0,
            set_from_height: true,
            set_from_time: false,
        })
        .expect("set birth state");
    }
    Arc::new(w)
}

fn open_existing_wallet(path: &Path, cfg: &RpcBenchConfig) -> Arc<Wallet> {
    let store = Arc::new(OpenOptions::new().open(path).expect("open redb store"));
    let wcfg = WalletConfig {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..WalletConfig::default()
    };
    let w = Wallet::open(
        store,
        cfg.params.clone(),
        PUB_PASS,
        wcfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open existing wallet");
    w.unlock(PRIV_PASS, None).expect("unlock existing wallet");
    Arc::new(w)
}

/// Runs `Syncer::run` until `Callbacks.synced(true)` fires, then cancels and
/// waits for `Syncer::run` to exit cleanly.
fn sync_once(wallet: &Arc<Wallet>, cfg: &RpcBenchConfig) {
    let (ctx, cancel) = Ctx::background().with_cancel();
    let syncer = Syncer::new(Arc::clone(wallet), cfg.rpc_options());
    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let synced_tx = Mutex::new(Some(ev_tx.clone()));
    let cbs = Callbacks {
        synced: Some(Arc::new(move |synced: bool| {
            if synced && let Some(sender) = synced_tx.lock().unwrap().take() {
                let _ = sender.send(Ok(()));
            }
        })),
        ..Callbacks::default()
    };
    syncer.set_callbacks(Some(cbs));

    let run_ctx = ctx.clone();
    let s_bg = Arc::clone(&syncer);
    let handle = thread::spawn(move || {
        let res = s_bg.run(&run_ctx);
        if let Err(ref e) = res {
            let _ = ev_tx.send(Err(e.to_string()));
        }
        res
    });

    match ev_rx.recv_timeout(Duration::from_secs(3600)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            cancel.cancel();
            let _ = handle.join();
            panic!("rpcsync syncer failed before synced: {e}");
        }
        Err(_) => {
            cancel.cancel();
            let _ = handle.join();
            panic!("rpcsync synced callback timeout");
        }
    }
    cancel.cancel();
    let _ = handle.join().expect("join syncer");
}

fn wallet_state_digest(w: &Wallet) -> String {
    let (tip_hash, tip_height) = w.main_chain_tip();
    let bals = w.account_balances(1).expect("account_balances");
    let mut total = 0i64;
    let mut spendable = 0i64;
    for b in &bals {
        total += b.total.0;
        spendable += b.spendable.0;
    }
    let mut tx_count = 0usize;
    w.get_transactions(
        Some(BlockIdentifier::Height(0)),
        Some(BlockIdentifier::Height(-1)),
        |b| {
            tx_count += b.transactions.len();
            Ok(false)
        },
    )
    .expect("get_transactions");
    format!("{tip_height}:{tip_hash}:{total}:{spendable}:{tx_count}")
}

/// Runs the Phase 6 `rpcsync.*` workloads (`rpcsync.sync` and `rpcsync.rescan`).
pub fn run_rpcsync<W: Write>(h: &mut Harness<W>) {
    if !h.any_selected(&["rpcsync.sync", "rpcsync.rescan"]) {
        return;
    }
    let smoke = h.config().smoke;
    let cfg = RpcBenchConfig::from_env(smoke);
    h.meta("rpcsync_network", &cfg.network);
    h.meta("rpcsync_birth_height", cfg.birth_height);
    h.meta("rpcsync_rescan_from", cfg.rescan_from);

    #[cfg(target_os = "linux")]
    let sampler = MemSampler::start();

    let base_dir = TempDir::new("purse-bench-rpcsync-base");
    let base_synced_db = base_dir.path().join("synced.redb");
    let want_rescan = h.selected("rpcsync.rescan");
    let mut have_base = false;

    if h.selected("rpcsync.sync") {
        let mut last_state = String::new();
        h.bench_once_with_setup(
            "rpcsync.sync",
            |_tag| {
                let td = TempDir::new("purse-bench-rpcsync-sync");
                let db_path = td.path().join("wallet.redb");
                let wallet = create_fresh_wallet(&db_path, &cfg);
                (td, db_path, wallet)
            },
            |(_td, _db_path, wallet), _rep| {
                sync_once(wallet, &cfg);
                let (_, ht) = wallet.main_chain_tip();
                ht as u64
            },
            |(td, db_path, wallet)| {
                if last_state.is_empty() {
                    last_state = wallet_state_digest(&wallet);
                }
                drop(wallet);
                if want_rescan && !have_base {
                    std::fs::copy(&db_path, &base_synced_db).expect("copy synced base db");
                    have_base = true;
                }
                drop(td);
            },
        );
        h.check("rpcsync.sync_state", &last_state);
    }

    if h.selected("rpcsync.rescan") {
        if !have_base {
            let wallet = create_fresh_wallet(&base_synced_db, &cfg);
            sync_once(&wallet, &cfg);
            drop(wallet);
        }

        let mut last_state = String::new();
        h.bench_once_with_setup(
            "rpcsync.rescan",
            |_tag| {
                let td = TempDir::new("purse-bench-rpcsync-rescan");
                let db_path = td.path().join("wallet.redb");
                std::fs::copy(&base_synced_db, &db_path).expect("copy base db for rescan");
                let wallet = open_existing_wallet(&db_path, &cfg);

                // Connect syncer outside the timer so only RPC-mode Rescan is timed.
                let (ctx, cancel) = Ctx::background().with_cancel();
                let syncer = Syncer::new(Arc::clone(&wallet), cfg.rpc_options());
                let (ev_tx, ev_rx) = std::sync::mpsc::channel::<Result<(), String>>();
                let synced_tx = Mutex::new(Some(ev_tx.clone()));
                let cbs = Callbacks {
                    synced: Some(Arc::new(move |synced: bool| {
                        if synced && let Some(sender) = synced_tx.lock().unwrap().take() {
                            let _ = sender.send(Ok(()));
                        }
                    })),
                    ..Callbacks::default()
                };
                syncer.set_callbacks(Some(cbs));
                let run_ctx = ctx.clone();
                let s_bg = Arc::clone(&syncer);
                let handle = thread::spawn(move || {
                    let res = s_bg.run(&run_ctx);
                    if let Err(ref e) = res {
                        let _ = ev_tx.send(Err(e.to_string()));
                    }
                    res
                });
                match ev_rx.recv_timeout(Duration::from_secs(3600)) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        cancel.cancel();
                        let _ = handle.join();
                        panic!("rpcsync rescan pre-connect failed: {e}");
                    }
                    Err(_) => {
                        cancel.cancel();
                        let _ = handle.join();
                        panic!("rpcsync rescan pre-connect timeout");
                    }
                }
                (td, wallet, syncer, ctx, cancel, handle)
            },
            |(_td, wallet, syncer, ctx, _cancel, _handle), _rep| {
                wallet
                    .rescan_from_height(ctx, syncer.as_ref(), cfg.rescan_from)
                    .expect("rpc rescan_from_height");
                let (_, ht) = wallet.main_chain_tip();
                ht as u64
            },
            |(td, wallet, syncer, _ctx, cancel, handle)| {
                if last_state.is_empty() {
                    last_state = wallet_state_digest(&wallet);
                }
                cancel.cancel();
                let _ = handle.join().expect("join syncer after rescan");
                drop(syncer);
                drop(wallet);
                drop(td);
            },
        );
        h.check("rpcsync.rescan_state", &last_state);
    }

    #[cfg(target_os = "linux")]
    {
        let (peak_anon, peak_hwm) = sampler.finish();
        h.meta("rpcsync_peak_rss_anon_kib", peak_anon);
        h.meta("rpcsync_vm_hwm_kib", peak_hwm);
    }
}
