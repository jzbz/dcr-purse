// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! CI-safe, 4-platform in-process mock `dcrd` RFC 6455 WebSocket server
//! integration suite for `purse-rpcsync` (Phase 6 Slice P4):
//!
//! 1. Full genesis sync with account/address discovery, `Callbacks` order,
//!    balance/history agreement, `NetworkBackend` / `DeploymentsQuerier` /
//!    `UsedAddressesQuerier` / `PreciseStakeQuerier`, mempool tspends, and
//!    `WrapContext` cancellation on shutdown.
//! 2. Post-genesis birthday ADR-0019 FB1 below-birthday `getcfilterv2` skipping
//!    (both resolved height birthday and pending time birthday resolving across
//!    batches via FB11/FB13).
//! 3. Live `blockconnected` ingestion, competing-fork reorganization, and
//!    unknown-parent `getMissingHeaders` (< 2000 per-block rescan AND 2000
//!    header full-sync fallback).
//! 4. Unmined `relevanttxaccepted` (including `manual_tickets` SStx drop),
//!    `tspend` (including duplicate error tolerance), OQ9 (a) `VotingHook`
//!    (`winningtickets`) and `MixingHook` (`mixmessage` + `MissingOwnPr`
//!    `getmixmessage` fetch), plus OQ6 (a) Q16 clean exit on
//!    `notifymixmessages` error.
//! 5. Network/version gates, `wait_rpc_sync` IBD polling, and `rpc_sync_loop`
//!    disconnect/reconnect recovery.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test harness block heights, timestamps, nonces, frame lengths, and amounts"
)]

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_standalone::{compact_to_big, hash_to_big};
use dcroxide_txscript::stdaddr::{Address, decode_address};
use dcroxide_wire::{
    BlockHeader, CurrencyNet, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgMixKeyExchange, MsgMixPairReq,
    MsgTx, OutPoint, TxIn, TxOut, TxSerializeType,
};
use purse_ctx::Ctx;
use purse_dcrd_client::MixMessage;
use purse_dcrd_client::json::encode_hex_lower;
use purse_errors::{AnyError, Kind};
use purse_rpcsync::{
    Callbacks, LogLevel, MixAcceptError, MixingHook, RpcOptions, SyncLogger, Syncer, VotingHook,
    rpc_sync_loop,
};
use purse_snacl::{Limits, OsRandom};
use purse_store::{BirthState, Hash32, OpenOptions};
use purse_udb::addrmgr::{DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH};
use purse_wallet::{Config, GapPolicy, PreciseStakeQuerier, VoteBits, Wallet};
use redb::backends::InMemoryBackend;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

// =============================================================================
// Minimal RFC 6455 WebSocket server + base64 helper (zero external server deps)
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

fn server_handshake(stream: &mut TcpStream, expected_auth: Option<&str>) -> io::Result<()> {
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
    let mut auth = None;
    for line in req.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("authorization") {
                auth = Some(v.trim().to_string());
            }
        }
    }
    if let Some(want) = expected_auth
        && auth.as_deref() != Some(want)
    {
        let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "401"));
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
            return if e.kind() == io::ErrorKind::UnexpectedEof {
                Ok(None)
            } else {
                Err(e)
            };
        }
        let fin = (h[0] & 0x80) != 0;
        let opcode = h[0] & 0x0f;
        let masked = (h[1] & 0x80) != 0;
        let len7 = (h[1] & 0x7f) as u64;
        let len = match len7 {
            0..=125 => len7 as usize,
            126 => {
                let mut b = [0u8; 2];
                r.read_exact(&mut b)?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                r.read_exact(&mut b)?;
                u64::from_be_bytes(b) as usize
            }
            _ => unreachable!(),
        };
        let mask = if masked {
            let mut m = [0u8; 4];
            r.read_exact(&mut m)?;
            Some(m)
        } else {
            None
        };
        let mut data = vec![0u8; len];
        r.read_exact(&mut data)?;
        if let Some(m) = mask {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        match opcode {
            0x8 => {
                // Close frame
                let mut w = w_mu.lock().unwrap();
                let _ = write_server_frame(&mut w, 0x8, &data[..data.len().min(2)]);
                return Ok(None);
            }
            0x9 => {
                // Ping -> Pong
                let mut w = w_mu.lock().unwrap();
                let _ = write_server_frame(&mut w, 0xA, &data);
            }
            0xA => {} // Pong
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

// =============================================================================
// Synthetic simnet chain builder (valid PoW, valid sbits, valid cfilterv2)
// =============================================================================

#[derive(Clone)]
struct MockBlock {
    header: BlockHeader,
    hash: Hash,
    txs: Vec<MsgTx>,
    filter: FilterV2,
}

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .unwrap()
        .0
}

fn mine_simnet_block(
    prev: &BlockHeader,
    time_delta: u32,
    txs: Vec<MsgTx>,
    extra_seed: u32,
) -> MockBlock {
    let params = simnet_params();
    // Build a real FilterV2 covering all tx output scripts.
    let mut filter_items: Vec<Vec<u8>> = Vec::new();
    for tx in &txs {
        for out in &tx.tx_out {
            if !out.pk_script.is_empty() {
                filter_items.push(out.pk_script.clone());
            }
        }
    }
    let item_refs: Vec<&[u8]> = filter_items.iter().map(Vec::as_slice).collect();

    let mut hdr = zero_header();
    hdr.version = 10;
    hdr.vote_bits = 1;
    hdr.prev_block = prev.block_hash();
    hdr.height = prev.height + 1;
    hdr.timestamp = prev.timestamp + time_delta;
    hdr.bits = params.pow_limit_bits;
    hdr.sbits = params.minimum_stake_diff;
    hdr.stake_version = 10;
    // Distinct merkle_root per block/fork so cfilter key and block hash are unique.
    hdr.merkle_root = Hash([
        (hdr.height & 0xff) as u8,
        ((hdr.height >> 8) & 0xff) as u8,
        (extra_seed & 0xff) as u8,
        ((extra_seed >> 8) & 0xff) as u8,
        0x5a,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    let cf_key = blockcf2::key(&hdr.merkle_root);
    let filter = FilterV2::new(blockcf2::B, blockcf2::M, cf_key, &item_refs).expect("FilterV2");
    // Empty inclusion proof (proofindex=0, proofhashes=[]) verifies iff stake_root == filter.hash().
    hdr.stake_root = filter.hash();

    let target = compact_to_big(hdr.bits);
    let mut nonce = extra_seed.wrapping_mul(1000);
    loop {
        hdr.nonce = nonce;
        let hash = hdr.block_hash();
        if hash_to_big(&hash) <= target {
            return MockBlock {
                header: hdr,
                hash,
                txs,
                filter,
            };
        }
        nonce = nonce.wrapping_add(1);
    }
}

fn pay_tx(addr: &Address, value: i64, tag: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([tag as u8; 32]),
                index: tag,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x51],
        }],
        tx_out: vec![TxOut {
            value,
            version: 0,
            pk_script,
        }],
        lock_time: tag,
        expiry: 0,
    }
}

fn sample_tspend_tx(expiry: u32, tag: u8) -> MsgTx {
    // Minimal distinct tx for AddTSpend caching (Wallet::add_tspend keys by tx_hash).
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 3,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([tag; 32]),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 100_000_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x01, tag],
        }],
        tx_out: vec![TxOut {
            value: 100_000_000,
            version: 0,
            pk_script: vec![0xc1], // OP_TGEN marker
        }],
        lock_time: 0,
        expiry,
    }
}

fn sample_sstx_ticket(addr: &Address, value: i64, tag: u32) -> MsgTx {
    // Minimal SStx matching dcroxide_stake::is_sstx:
    // version 1, >=1 inputs, 3 outputs (OP_SSTX p2pkh, OP_RETURN 30-byte commitment, OP_SSTXCHANGE p2pkh).
    let (_, p2pkh) = addr.payment_script();
    let mut sstx_pk = vec![0xba]; // OP_SSTX
    sstx_pk.extend_from_slice(&p2pkh);
    let mut commit = vec![0x6a, 30]; // OP_RETURN <30 bytes>
    commit.extend_from_slice(&[0u8; 30]);
    let mut change_pk = vec![0xbd]; // OP_SSTXCHANGE
    change_pk.extend_from_slice(&p2pkh);

    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([tag as u8; 32]),
                index: tag,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x51],
        }],
        tx_out: vec![
            TxOut {
                value,
                version: 0,
                pk_script: sstx_pk,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: commit,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: change_pk,
            },
        ],
        lock_time: tag,
        expiry: 0,
    }
}

// =============================================================================
// Mock dcrd RPC server state
// =============================================================================

struct MockDcrdState {
    net: u32,
    api_version: (u32, u32, u32),
    /// Main chain starting at height 0 (genesis).
    main_chain: Vec<MockBlock>,
    /// All known blocks by hash (including forks / sidechains).
    blocks_by_hash: HashMap<Hash, MockBlock>,
    /// Scripted `getblockchaininfo` IBD / blocks overrides (popped FIFO if non-empty).
    ibd_polls: Vec<(i64, i64, bool)>,
    /// Addresses considered used by `existsaddresses`.
    used_addrs: HashSet<String>,
    /// Mempool tspends returned by `getrawmempool false "tspend"`.
    mempool_tspends: Vec<MsgTx>,
    /// Scripted `getmixmessage` replies by hash.
    mix_messages: HashMap<Hash, MixMessage>,
    /// Optional error returned for `notifymixmessages` (for Q16 test).
    fail_notify_mix: bool,
    /// Optional batch cap for `getheaders` (to simulate multi-batch sync).
    max_headers_per_reply: usize,
    /// Currently loaded server-side filter scripts (from `loadtxfilter`).
    loaded_addrs: HashSet<String>,
    /// Recorded RPC methods in call order.
    method_log: Vec<String>,
    /// Recorded `getcfilterv2` requested block hashes.
    cfilter_requests: Vec<Hash>,
    /// Recorded `loadtxfilter` reloads (`reload` flag).
    filter_reloads: Vec<bool>,
    /// Recorded `sendrawtransaction` raw hex strings.
    published_txs: Vec<String>,
    /// Active server connection writers (for pushing notifications or kicking client).
    active_conn: Option<Arc<Mutex<TcpStream>>>,
    /// Number of accepted WebSocket connections.
    connections: usize,
}

impl MockDcrdState {
    fn new_simnet() -> Self {
        let params = simnet_params();
        let genesis = MockBlock {
            header: params.genesis_block.header,
            hash: params.genesis_hash,
            txs: Vec::new(),
            filter: FilterV2::new(
                blockcf2::B,
                blockcf2::M,
                blockcf2::key(&params.genesis_block.header.merkle_root),
                &[],
            )
            .unwrap(),
        };
        let mut blocks_by_hash = HashMap::new();
        blocks_by_hash.insert(genesis.hash, genesis.clone());
        Self {
            net: CurrencyNet::SIM_NET.0,
            api_version: (8, 3, 0),
            main_chain: vec![genesis],
            blocks_by_hash,
            ibd_polls: Vec::new(),
            used_addrs: HashSet::new(),
            mempool_tspends: Vec::new(),
            mix_messages: HashMap::new(),
            fail_notify_mix: false,
            max_headers_per_reply: 2000,
            loaded_addrs: HashSet::new(),
            method_log: Vec::new(),
            cfilter_requests: Vec::new(),
            filter_reloads: Vec::new(),
            published_txs: Vec::new(),
            active_conn: None,
            connections: 0,
        }
    }

    fn append_block(&mut self, time_delta: u32, txs: Vec<MsgTx>, seed: u32) -> MockBlock {
        let prev = self.main_chain.last().unwrap().header;
        let blk = mine_simnet_block(&prev, time_delta, txs, seed);
        self.blocks_by_hash.insert(blk.hash, blk.clone());
        self.main_chain.push(blk.clone());
        blk
    }

    fn switch_main_chain(&mut self, fork_height: usize, new_branch: Vec<MockBlock>) {
        self.main_chain.truncate(fork_height + 1);
        for b in new_branch {
            self.blocks_by_hash.insert(b.hash, b.clone());
            self.main_chain.push(b);
        }
    }
}

struct MockDcrdServer {
    addr: String,
    state: Arc<Mutex<MockDcrdState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockDcrdServer {
    fn start(state: MockDcrdState, user: &str, pass: &str) -> Self {
        let ln = TcpListener::bind("127.0.0.1:0").expect("bind mock dcrd");
        let addr = ln.local_addr().unwrap().to_string();
        ln.set_nonblocking(true).unwrap();

        let expected_auth = if user.is_empty() {
            None
        } else {
            Some(format!(
                "Basic {}",
                base64_encode(format!("{user}:{pass}").as_bytes())
            ))
        };

        let state = Arc::new(Mutex::new(state));
        let stop = Arc::new(AtomicBool::new(false));
        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match ln.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_nodelay(true);
                        if server_handshake(&mut stream, expected_auth.as_deref()).is_err() {
                            continue;
                        }
                        let st_conn = Arc::clone(&st_bg);
                        thread::spawn(move || serve_ws_conn(stream, st_conn));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn push_notification(&self, method: &str, params: Value) {
        let conn = self
            .state
            .lock()
            .unwrap()
            .active_conn
            .clone()
            .expect("active server connection");
        let msg = json!({
            "jsonrpc": "1.0",
            "method": method,
            "params": params,
            "id": null
        });
        let mut w = conn.lock().unwrap();
        write_server_frame(&mut w, 0x1, msg.to_string().as_bytes()).expect("write ntfn");
    }

    fn drop_active_connection(&self) {
        let conn = self.state.lock().unwrap().active_conn.take();
        if let Some(c) = conn {
            let w = c.lock().unwrap();
            let _ = w.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for MockDcrdServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.drop_active_connection();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_ws_conn(stream: TcpStream, state: Arc<Mutex<MockDcrdState>>) {
    let mut reader = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let writer = Arc::new(Mutex::new(stream));
    {
        let mut st = state.lock().unwrap();
        st.connections += 1;
        st.active_conn = Some(Arc::clone(&writer));
    }

    while let Ok(Some(text)) = read_client_message(&mut reader, &writer) {
        let req: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => break,
        };
        let method = req["method"].as_str().unwrap_or("");
        let id = req["id"].as_u64().unwrap_or(0);
        let params = req["params"].as_array().cloned().unwrap_or_default();

        let (result, error) = dispatch_mock_rpc(&state, method, &params);
        let reply = json!({
            "result": result,
            "error": error,
            "id": id
        });
        let mut w = writer.lock().unwrap();
        if write_server_frame(&mut w, 0x1, reply.to_string().as_bytes()).is_err() {
            break;
        }
    }
}

fn dispatch_mock_rpc(
    state: &Arc<Mutex<MockDcrdState>>,
    method: &str,
    params: &[Value],
) -> (Value, Value) {
    let mut st = state.lock().unwrap();
    st.method_log.push(method.to_string());

    match method {
        "getcurrentnet" => (json!(st.net), Value::Null),
        "version" => {
            let (maj, min, pat) = st.api_version;
            (
                json!({
                    "dcrdjsonrpcapi": {
                        "versionstring": format!("{maj}.{min}.{pat}"),
                        "major": maj,
                        "minor": min,
                        "patch": pat,
                        "prerelease": "",
                        "buildmetadata": ""
                    }
                }),
                Value::Null,
            )
        }
        "getblockchaininfo" => {
            let tip_h = (st.main_chain.len() - 1) as i64;
            let (blocks, headers, ibd) = if !st.ibd_polls.is_empty() {
                st.ibd_polls.remove(0)
            } else {
                (tip_h, tip_h, false)
            };
            let best = st.main_chain.last().unwrap().hash.to_string();
            (
                json!({
                    "chain": "simnet",
                    "blocks": blocks,
                    "headers": headers,
                    "syncheight": headers,
                    "bestblockhash": best,
                    "difficulty": 1,
                    "difficultyratio": 1.0,
                    "verificationprogress": 1.0,
                    "chainwork": "0001",
                    "initialblockdownload": ibd,
                    "maxblocksize": 393216,
                    "deployments": {
                        "changesubsidysplitr2": {
                            "status": "active",
                            "since": 0,
                            "starttime": 0,
                            "expiretime": 0
                        }
                    }
                }),
                Value::Null,
            )
        }
        "getheaders" => {
            let locators: Vec<Hash> = params
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().and_then(|s| Hash::from_str(s).ok()))
                        .collect()
                })
                .unwrap_or_default();

            let mut start_idx = 1usize;
            for loc in &locators {
                if let Some(pos) = st.main_chain.iter().position(|b| b.hash == *loc) {
                    start_idx = pos + 1;
                    break;
                }
            }
            let end_idx = (start_idx + st.max_headers_per_reply).min(st.main_chain.len());
            let hdrs: Vec<String> = if start_idx < st.main_chain.len() {
                st.main_chain[start_idx..end_idx]
                    .iter()
                    .map(|b| encode_hex_lower(&b.header.serialize()))
                    .collect()
            } else {
                Vec::new()
            };
            (json!({ "headers": hdrs }), Value::Null)
        }
        "getcfilterv2" => {
            let h_str = params.first().and_then(Value::as_str).unwrap_or("");
            let Ok(h) = Hash::from_str(h_str) else {
                return (Value::Null, json!({"code": -8, "message": "invalid hash"}));
            };
            st.cfilter_requests.push(h);
            let Some(blk) = st.blocks_by_hash.get(&h) else {
                return (
                    Value::Null,
                    json!({"code": -5, "message": "block not found"}),
                );
            };
            (
                json!({
                    "blockhash": h.to_string(),
                    "data": encode_hex_lower(blk.filter.bytes()),
                    "proofindex": 0,
                    "proofhashes": []
                }),
                Value::Null,
            )
        }
        "existsaddresses" => {
            let addrs: Vec<String> = params
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut bytes = vec![0u8; addrs.len().div_ceil(8)];
            for (i, a) in addrs.iter().enumerate() {
                if st.used_addrs.contains(a) {
                    bytes[i >> 3] |= 1u8 << (i & 7);
                }
            }
            (json!(encode_hex_lower(&bytes)), Value::Null)
        }
        "loadtxfilter" => {
            let reload = params.first().and_then(Value::as_bool).unwrap_or(false);
            st.filter_reloads.push(reload);
            if reload {
                st.loaded_addrs.clear();
            }
            if let Some(arr) = params.get(1).and_then(Value::as_array) {
                for a in arr {
                    if let Some(s) = a.as_str() {
                        st.loaded_addrs.insert(s.to_string());
                    }
                }
            }
            (Value::Null, Value::Null)
        }
        "rescan" => {
            let hashes: Vec<Hash> = params
                .first()
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().and_then(|s| Hash::from_str(s).ok()))
                        .collect()
                })
                .unwrap_or_default();

            // Match output pkScripts of loaded addresses.
            let loaded_scripts: HashSet<Vec<u8>> = st
                .loaded_addrs
                .iter()
                .filter_map(|s| decode_address(s, &simnet_params()).ok())
                .map(|a| a.payment_script().1)
                .collect();

            let mut discovered = Vec::new();
            for h in hashes {
                let Some(blk) = st.blocks_by_hash.get(&h) else {
                    continue;
                };
                let matched: Vec<String> = blk
                    .txs
                    .iter()
                    .filter(|tx| {
                        tx.tx_out
                            .iter()
                            .any(|out| loaded_scripts.contains(&out.pk_script))
                    })
                    .map(|tx| encode_hex_lower(&tx.serialize()))
                    .collect();
                if !matched.is_empty() {
                    discovered.push(json!({
                        "hash": h.to_string(),
                        "transactions": matched
                    }));
                }
            }
            (json!({ "discovereddata": discovered }), Value::Null)
        }
        "notifyblocks" | "notifywinningtickets" | "rebroadcastwinners" | "notifytspend" => {
            (Value::Null, Value::Null)
        }
        "notifymixmessages" => {
            if st.fail_notify_mix {
                (
                    Value::Null,
                    json!({"code": -1, "message": "mixing disabled on dcrd"}),
                )
            } else {
                (Value::Null, Value::Null)
            }
        }
        "getrawmempool" => {
            let kind = params.get(1).and_then(Value::as_str).unwrap_or("");
            if kind == "tspend" {
                let hs: Vec<String> = st
                    .mempool_tspends
                    .iter()
                    .map(|tx| tx.tx_hash().to_string())
                    .collect();
                (json!(hs), Value::Null)
            } else if kind == "tickets" {
                (json!(["aa", "bb"]), Value::Null)
            } else {
                (json!([]), Value::Null)
            }
        }
        "getrawtransaction" => {
            let h_str = params.first().and_then(Value::as_str).unwrap_or("");
            for tx in &st.mempool_tspends {
                if tx.tx_hash().to_string() == h_str {
                    return (json!(encode_hex_lower(&tx.serialize())), Value::Null);
                }
            }
            (Value::Null, json!({"code": -5, "message": "tx not found"}))
        }
        "sendrawtransaction" => {
            if let Some(hex_s) = params.first().and_then(Value::as_str) {
                st.published_txs.push(hex_s.to_string());
            }
            (json!("00".repeat(32)), Value::Null)
        }
        "getmixmessage" => {
            let h_str = params.first().and_then(Value::as_str).unwrap_or("");
            if let Ok(h) = Hash::from_str(h_str)
                && let Some(m) = st.mix_messages.get(&h)
            {
                let payload = encode_hex_lower(&m.encode_payload().unwrap());
                return (
                    json!({ "type": m.command(), "message": payload }),
                    Value::Null,
                );
            }
            (
                Value::Null,
                json!({"code": -5, "message": "mix message not found"}),
            )
        }
        "getblock" => {
            let h_str = params.first().and_then(Value::as_str).unwrap_or("");
            if let Ok(h) = Hash::from_str(h_str)
                && let Some(blk) = st.blocks_by_hash.get(&h)
            {
                let msg = MsgBlock {
                    header: blk.header,
                    transactions: blk.txs.clone(),
                    stransactions: Vec::new(),
                };
                return (json!(encode_hex_lower(&msg.serialize())), Value::Null);
            }
            (
                Value::Null,
                json!({"code": -5, "message": "block not found"}),
            )
        }
        _ => (
            Value::Null,
            json!({"code": -32601, "message": format!("unknown method {method}")}),
        ),
    }
}

// =============================================================================
// Wallet + test helpers
// =============================================================================

fn open_simnet_wallet(seed: &[u8], unlocked: bool) -> Arc<Wallet> {
    let store = OpenOptions::new()
        .create_on_backend(InMemoryBackend::new(), |_| Ok(()))
        .expect("in-memory store");
    let params = simnet_params();
    purse_wallet::create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
    let cfg = Config {
        gap_limit: 20,
        account_gap_limit: 10,
        ..Config::default()
    };
    let w = Wallet::open(
        Arc::new(store),
        params,
        b"pub",
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open wallet");
    if unlocked {
        w.unlock(b"priv", None).expect("unlock wallet");
    }
    Arc::new(w)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("condition not met within {timeout:?}");
}

#[derive(Default)]
struct RecordingLogger {
    entries: Mutex<Vec<(LogLevel, String)>>,
}

impl SyncLogger for RecordingLogger {
    fn log(&self, level: LogLevel, message: &str) {
        self.entries
            .lock()
            .unwrap()
            .push((level, message.to_string()));
    }
}

impl RecordingLogger {
    fn contains(&self, needle: &str) -> bool {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .any(|(_, m)| m.contains(needle))
    }
}

// =============================================================================
// 1. Full genesis sync, Callbacks order, discovery, balance, WrapContext
// =============================================================================

#[test]
fn full_sync_from_genesis_callbacks_order_and_balance() {
    let seed = [0x42u8; 32];
    // Derive the first external address from the seed using a temporary wallet,
    // then restore a fresh unlocked wallet from the SAME seed to exercise real
    // BIP0044 address discovery over `existsaddresses`.
    let addr0 = {
        let tmp = open_simnet_wallet(&seed, true);
        tmp.address_at_idx(DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH, 0)
            .expect("derive addr0")
            .address()
            .clone()
    };

    let mut dcrd = MockDcrdState::new_simnet();
    dcrd.used_addrs.insert(addr0.to_string());
    let tspend0 = sample_tspend_tx(500, 0xaa);
    dcrd.mempool_tspends.push(tspend0.clone());

    for h in 1..=8u32 {
        let txs = match h {
            3 => vec![pay_tx(&addr0, 500_000_000, 3)], // 5 DCR
            6 => vec![pay_tx(&addr0, 200_000_000, 6)], // 2 DCR
            _ => Vec::new(),
        };
        dcrd.append_block(10, txs, h);
    }

    let srv = MockDcrdServer::start(dcrd, "rpcuser", "rpcpass");
    let wallet = open_simnet_wallet(&seed, true);
    let syncer = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv.addr.clone(),
            default_port: "19556".to_string(),
            user: "rpcuser".to_string(),
            pass: "rpcpass".to_string(),
            insecure: true,
            ..Default::default()
        },
    );

    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let push_ev = |name: &'static str| {
        let ev = Arc::clone(&events);
        Arc::new(move || ev.lock().unwrap().push(name.to_string()))
    };
    let ev_sync = Arc::clone(&events);
    let ev_hp = Arc::clone(&events);
    let ev_rp = Arc::clone(&events);
    syncer.set_callbacks(Some(Callbacks {
        synced: Some(Arc::new(move |b| {
            ev_sync.lock().unwrap().push(format!("synced({b})"));
        })),
        fetch_missing_cfilters_started: Some(push_ev("missing_cf_start")),
        fetch_missing_cfilters_progress: None,
        fetch_missing_cfilters_finished: Some(push_ev("missing_cf_finish")),
        fetch_headers_started: Some(push_ev("headers_start")),
        fetch_headers_progress: Some(Arc::new(move |added, _| {
            ev_hp
                .lock()
                .unwrap()
                .push(format!("headers_progress({added})"));
        })),
        fetch_headers_finished: Some(push_ev("headers_finish")),
        discover_addresses_started: Some(push_ev("discover_start")),
        discover_addresses_finished: Some(push_ev("discover_finish")),
        rescan_started: Some(push_ev("rescan_start")),
        rescan_progress: Some(Arc::new(move |through| {
            ev_rp
                .lock()
                .unwrap()
                .push(format!("rescan_progress({through})"));
        })),
        rescan_finished: Some(push_ev("rescan_finish")),
    }));

    let logger = Arc::new(RecordingLogger::default());
    syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let syncer_bg = Arc::clone(&syncer);
    let ctx_bg = ctx.clone();
    let runner = thread::spawn(move || syncer_bg.run(&ctx_bg));

    wait_until(Duration::from_secs(30), || {
        logger.contains("Blockchain sync completed, wallet ready for general usage.")
    });

    // Verify synced status, tip, rescan point, balance, tspend cache, and capability traits.
    assert_eq!(syncer.synced_status(), (true, 8));
    assert_eq!(wallet.main_chain_tip().1, 8);
    assert!(wallet.rescan_point().unwrap().is_none());
    let bal = wallet.account_balance(DEFAULT_ACCOUNT_NUM, 1).unwrap();
    assert_eq!(bal.total.0, 700_000_000, "5 DCR + 2 DCR = 7 DCR");
    assert!(wallet.is_tspend_cached(&tspend0.tx_hash()));

    let backend = wallet.network_backend().expect("backend set while running");
    let deps = backend
        .deployments_querier()
        .expect("deployments querier")
        .deployments(&ctx)
        .unwrap();
    assert_eq!(deps["changesubsidysplitr2"].status, "active");
    let used = backend
        .used_addresses_querier()
        .expect("used addresses querier")
        .used_addresses(&ctx, std::slice::from_ref(&addr0))
        .unwrap();
    assert_eq!(used, vec![true]);
    assert_eq!(syncer.mempool_ticket_count(&ctx).unwrap(), 2);

    // WrapContext cancels automatically when Syncer.Run exits.
    let (wrapped_ctx, _wrapped_cancel) = backend.wrap_context(&Ctx::background());
    assert!(!wrapped_ctx.is_done());

    // Stop Syncer cleanly via caller cancellation.
    cancel.cancel();
    let err = runner.join().unwrap().unwrap_err();
    assert!(err.to_string().contains("rpcsyncer.Run"));
    assert!(wrapped_ctx.is_done(), "WrapContext must cancel on Run exit");
    assert!(
        wallet
            .network_backend()
            .err()
            .expect("no backend after Run exit")
            .is_kind(Kind::NoPeers)
    );

    // Verify exact Callbacks ordering (Spec 15 §7.5 item 3).
    let evs = events.lock().unwrap().clone();
    let pos = |s: &str| {
        evs.iter()
            .position(|e| e == s)
            .unwrap_or_else(|| panic!("missing {s} in {evs:?}"))
    };
    assert!(pos("missing_cf_start") < pos("missing_cf_finish"));
    assert!(pos("missing_cf_finish") < pos("headers_start"));
    assert!(pos("headers_start") < pos("headers_progress(8)"));
    assert!(pos("headers_progress(8)") < pos("headers_finish"));
    assert!(pos("headers_finish") < pos("discover_start"));
    assert!(pos("discover_start") < pos("discover_finish"));
    assert!(pos("discover_finish") < pos("rescan_start"));
    assert!(pos("rescan_start") < pos("rescan_finish"));
    assert!(pos("rescan_finish") < pos("synced(true)"));
    assert!(pos("synced(true)") < pos("synced(false)"));

    // Verify subscription order on the wire (Spec 15 §5.2).
    let methods = srv.state.lock().unwrap().method_log.clone();
    let mpos = |m: &str| {
        methods
            .iter()
            .position(|x| x == m)
            .unwrap_or_else(|| panic!("missing {m} in {methods:?}"))
    };
    assert!(mpos("getcurrentnet") < mpos("version"));
    assert!(mpos("loadtxfilter") < mpos("notifyblocks"));
    assert!(mpos("notifyblocks") < mpos("rebroadcastwinners"));
    assert!(mpos("rebroadcastwinners") < mpos("notifytspend"));
}

// =============================================================================
// 2. Post-genesis birthday ADR-0019 FB1 cfilter skipping (height & pending time)
// =============================================================================

#[test]
fn post_genesis_birthday_skips_below_birthday_cfilters_fb1() {
    let seed = [0x43u8; 32];

    // --- Part A: Resolved height birthday at height 5 ---
    {
        let mut dcrd = MockDcrdState::new_simnet();
        let mut heights = Vec::new();
        for h in 1..=8u32 {
            heights.push(dcrd.append_block(10, Vec::new(), 100 + h).hash);
        }
        let srv = MockDcrdServer::start(dcrd, "", "");
        let wallet = open_simnet_wallet(&seed, true);
        wallet
            .set_birth_state(&BirthState {
                hash: Hash32([0; 32]),
                height: 5,
                time: 0,
                set_from_height: false,
                set_from_time: false,
            })
            .expect("set height birthday");

        let syncer = Syncer::new(
            Arc::clone(&wallet),
            RpcOptions {
                address: srv.addr.clone(),
                default_port: "19556".to_string(),
                insecure: true,
                ..Default::default()
            },
        );
        let logger = Arc::new(RecordingLogger::default());
        syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

        let (ctx, cancel) = Ctx::background().with_cancel();
        let s_bg = Arc::clone(&syncer);
        let c_bg = ctx.clone();
        let runner = thread::spawn(move || s_bg.run(&c_bg));
        wait_until(Duration::from_secs(30), || {
            logger.contains("Blockchain sync completed")
        });
        cancel.cancel();
        let _ = runner.join().unwrap();

        assert_eq!(wallet.main_chain_tip().1, 8);
        assert!(wallet.rescan_point().unwrap().is_none());
        let requested: HashSet<Hash> = srv
            .state
            .lock()
            .unwrap()
            .cfilter_requests
            .iter()
            .copied()
            .collect();
        // Heights 1..=4 (indices 0..4) MUST NOT have requested getcfilterv2!
        for (h_idx, hash) in heights.iter().enumerate().take(4) {
            assert!(
                !requested.contains(hash),
                "height {} below birthday 5 must not request getcfilterv2 (ADR-0019 FB1)",
                h_idx + 1
            );
        }
        // Heights 5..=8 (indices 4..8) MUST have requested getcfilterv2!
        for (h_idx, hash) in heights.iter().enumerate().skip(4) {
            assert!(
                requested.contains(hash),
                "height {} at/above birthday 5 must request getcfilterv2",
                h_idx + 1
            );
        }
    }

    // --- Part B: Pending time birthday resolving across TWO batches (FB11/FB13) ---
    {
        let mut dcrd = MockDcrdState::new_simnet();
        dcrd.max_headers_per_reply = 4; // Batch 1 = heights 1..=4, Batch 2 = heights 5..=8
        let mut blocks = Vec::new();
        for h in 1..=8u32 {
            blocks.push(dcrd.append_block(100, Vec::new(), 200 + h));
        }
        // Birthday time between block 4 and block 5:
        // Batch 1 (1..=4) all have timestamp <= birth_time -> 0 cfilters fetched!
        // Batch 2 (5..=8) block 5 resolves birthday at height 4 -> ChainSwitch FB11
        // pre-fetches height 4's filter, and get_headers fetches heights 5..=8!
        let birth_time = i64::from(blocks[3].header.timestamp) + 50;

        let srv = MockDcrdServer::start(dcrd, "", "");
        let wallet = open_simnet_wallet(&seed, true);
        wallet
            .set_birth_state(&BirthState {
                hash: Hash32([0; 32]),
                height: 0,
                time: birth_time,
                set_from_height: false,
                set_from_time: true,
            })
            .expect("set time birthday");

        let syncer = Syncer::new(
            Arc::clone(&wallet),
            RpcOptions {
                address: srv.addr.clone(),
                default_port: "19556".to_string(),
                insecure: true,
                ..Default::default()
            },
        );
        let logger = Arc::new(RecordingLogger::default());
        syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

        let (ctx, cancel) = Ctx::background().with_cancel();
        let s_bg = Arc::clone(&syncer);
        let c_bg = ctx.clone();
        let runner = thread::spawn(move || s_bg.run(&c_bg));
        wait_until(Duration::from_secs(30), || {
            logger.contains("Blockchain sync completed")
        });
        cancel.cancel();
        let _ = runner.join().unwrap();

        assert_eq!(wallet.main_chain_tip().1, 8);
        let bs = wallet.birth_state().unwrap().expect("resolved birth state");
        assert!(!bs.set_from_time);
        assert_eq!(bs.height, 4, "birthday must resolve to height 4");
        // Height 4 (resolved birthday block) MUST have its cfilter stored!
        assert!(wallet.cfilter_v2(&blocks[3].hash).is_ok());
        // Heights 1..=3 MUST NOT have requested getcfilterv2!
        let requested: HashSet<Hash> = srv
            .state
            .lock()
            .unwrap()
            .cfilter_requests
            .iter()
            .copied()
            .collect();
        for blk in blocks.iter().take(3) {
            assert!(!requested.contains(&blk.hash));
        }
        assert!(requested.contains(&blocks[3].hash)); // FB11 pre-fetched birthday block 4
    }
}

// =============================================================================
// 3. Live blockconnected, competing-fork reorg, and getMissingHeaders (<2000 & 2000)
// =============================================================================

#[test]
fn live_blockconnected_reorg_and_unknown_parent_get_missing_headers() {
    let seed = [0x44u8; 32];
    let wallet = open_simnet_wallet(&seed, true);
    let addr0 = wallet
        .new_external_address(&Ctx::background(), DEFAULT_ACCOUNT_NUM, GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();

    let mut dcrd = MockDcrdState::new_simnet();
    dcrd.used_addrs.insert(addr0.to_string());
    for h in 1..=4u32 {
        dcrd.append_block(10, Vec::new(), 300 + h);
    }
    let blk3_hdr = dcrd.main_chain[3].header;

    let srv = MockDcrdServer::start(dcrd, "", "");
    let syncer = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    let logger = Arc::new(RecordingLogger::default());
    syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let runner = thread::spawn(move || s_bg.run(&c_bg));
    wait_until(Duration::from_secs(30), || {
        logger.contains("Blockchain sync completed")
    });
    assert_eq!(wallet.main_chain_tip().1, 4);

    // 1) Push live blockconnected for block 5 paying 3 DCR.
    let tx5 = pay_tx(&addr0, 300_000_000, 50);
    let blk5 = srv
        .state
        .lock()
        .unwrap()
        .append_block(10, vec![tx5.clone()], 305);
    srv.push_notification(
        "blockconnected",
        json!([
            encode_hex_lower(&blk5.header.serialize()),
            [encode_hex_lower(&tx5.serialize())]
        ]),
    );
    wait_until(Duration::from_secs(30), || wallet.main_chain_tip().1 == 5);
    assert_eq!(
        wallet
            .account_balance(DEFAULT_ACCOUNT_NUM, 1)
            .unwrap()
            .total
            .0,
        300_000_000
    );

    // 2) Reorg via competing fork branching from block 3: 4b -> 5b (9 DCR) -> 6b!
    let blk4b = mine_simnet_block(&blk3_hdr, 12, Vec::new(), 904);
    let tx5b = pay_tx(&addr0, 900_000_000, 51);
    let blk5b = mine_simnet_block(&blk4b.header, 12, vec![tx5b.clone()], 905);
    let blk6b = mine_simnet_block(&blk5b.header, 12, Vec::new(), 906);
    {
        let mut st = srv.state.lock().unwrap();
        st.switch_main_chain(3, vec![blk4b.clone(), blk5b.clone(), blk6b.clone()]);
    }
    srv.push_notification(
        "blockconnected",
        json!([encode_hex_lower(&blk4b.header.serialize()), null]),
    );
    srv.push_notification(
        "blockconnected",
        json!([
            encode_hex_lower(&blk5b.header.serialize()),
            [encode_hex_lower(&tx5b.serialize())]
        ]),
    );
    srv.push_notification(
        "blockconnected",
        json!([encode_hex_lower(&blk6b.header.serialize()), null]),
    );
    wait_until(Duration::from_secs(30), || {
        wallet.main_chain_tip() == (blk6b.hash, 6) && logger.contains("Reorganize from")
    });
    // Balance at confirms=1 must now be 9 DCR (tx5 was rolled back to unmined
    // since it does not double-spend tx5b; tx5b is confirmed on the new main chain).
    let bal_reorg = wallet.account_balance(DEFAULT_ACCOUNT_NUM, 1).unwrap();
    assert_eq!(bal_reorg.spendable.0, 900_000_000);
    assert_eq!(bal_reorg.unconfirmed.0, 300_000_000);

    // 3) Unknown-parent `getMissingHeaders` (< 2000): mine 7b, 8b (1 DCR), 9b on server
    //    WITHOUT pushing 7b or 8b, then push blockconnected(9b)!
    let tx8b = pay_tx(&addr0, 100_000_000, 80);
    let blk9b = {
        let mut st = srv.state.lock().unwrap();
        st.append_block(10, Vec::new(), 907);
        st.append_block(10, vec![tx8b], 908);
        st.append_block(10, Vec::new(), 909)
    };
    srv.push_notification(
        "blockconnected",
        json!([encode_hex_lower(&blk9b.header.serialize()), null]),
    );
    wait_until(Duration::from_secs(30), || {
        wallet.main_chain_tip() == (blk9b.hash, 9)
    });
    assert!(logger.contains("Re-requesting missing headers."));
    assert_eq!(
        wallet
            .account_balance(DEFAULT_ACCOUNT_NUM, 1)
            .unwrap()
            .spendable
            .0,
        1_000_000_000,
        "9 DCR + 1 DCR confirmed via getMissingHeaders per-block rescan"
    );

    cancel.cancel();
    let _ = runner.join().unwrap();
}

// =============================================================================
// 4. relevanttxaccepted, manual_tickets, tspend, VotingHook, MixingHook, Q16
// =============================================================================

struct FakeVotingHook {
    manual: bool,
    calls: Mutex<Vec<(Hash, i32, Vec<Hash>)>>,
}

impl VotingHook for FakeVotingHook {
    fn voting_enabled(&self) -> bool {
        true
    }
    fn manual_tickets(&self) -> bool {
        self.manual
    }
    fn vote_bits(&self) -> VoteBits {
        VoteBits {
            bits: 1,
            extended_bits: vec![0x01, 0x02],
        }
    }
    fn vote_on_owned_tickets(
        &self,
        _ctx: &Ctx,
        winners: &[Hash],
        block_hash: &Hash,
        height: i32,
    ) -> Result<(), AnyError> {
        self.calls
            .lock()
            .unwrap()
            .push((*block_hash, height, winners.to_vec()));
        Ok(())
    }
}

struct FakeMixingHook {
    missing_pr: Hash,
    accepted: Mutex<Vec<MixMessage>>,
    ran: AtomicBool,
}

impl MixingHook for FakeMixingHook {
    fn mixing_enabled(&self) -> bool {
        true
    }
    fn run(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.ran.store(true, Ordering::Release);
        if let Some(rx) = ctx.done_rx() {
            let _ = rx.recv();
        }
        Ok(())
    }
    fn accept_mix_message_by_source(
        &self,
        msg: MixMessage,
        _source: u64,
    ) -> Result<(), MixAcceptError> {
        if matches!(&msg, MixMessage::KeyExchange(ke) if ke.run == 0) {
            return Err(MixAcceptError::MissingOwnPr {
                missing_pr: self.missing_pr,
                err: AnyError::new("missing own PR"),
            });
        }
        self.accepted.lock().unwrap().push(msg);
        Ok(())
    }
}

#[test]
fn notifications_hooks_manual_tickets_tspend_and_q16_clean_shutdown() {
    let seed = [0x45u8; 32];
    let wallet = open_simnet_wallet(&seed, true);
    let addr0 = wallet
        .new_external_address(&Ctx::background(), DEFAULT_ACCOUNT_NUM, GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();

    let pr = MsgMixPairReq {
        identity: [0x11; 33],
        signature: [0x22; 64],
        expiry: 100,
        mix_amount: 1_000_000_000,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1_000_100_000,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    };
    let pr_msg = MixMessage::PairReq(pr);
    let pr_hash = Hash([0x77; 32]);

    let mut dcrd = MockDcrdState::new_simnet();
    dcrd.append_block(10, Vec::new(), 401);
    dcrd.mix_messages.insert(pr_hash, pr_msg.clone());
    let srv = MockDcrdServer::start(dcrd, "", "");

    let syncer = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    let vh = Arc::new(FakeVotingHook {
        manual: true,
        calls: Mutex::new(Vec::new()),
    });
    let mh = Arc::new(FakeMixingHook {
        missing_pr: pr_hash,
        accepted: Mutex::new(Vec::new()),
        ran: AtomicBool::new(false),
    });
    let logger = Arc::new(RecordingLogger::default());
    syncer.set_voting_hook(Some(Arc::clone(&vh) as Arc<dyn VotingHook>));
    syncer.set_mixing_hook(Some(Arc::clone(&mh) as Arc<dyn MixingHook>));
    syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let runner = thread::spawn(move || s_bg.run(&c_bg));
    wait_until(Duration::from_secs(30), || {
        logger.contains("Blockchain sync completed") && mh.ran.load(Ordering::Acquire)
    });

    // 1) relevanttxaccepted: regular tx recorded unmined; SStx dropped under manual_tickets!
    let unmined_reg = pay_tx(&addr0, 400_000_000, 91);
    let unmined_sstx = sample_sstx_ticket(&addr0, 200_000_000, 92);
    srv.push_notification(
        "relevanttxaccepted",
        json!([encode_hex_lower(&unmined_sstx.serialize())]),
    );
    srv.push_notification(
        "relevanttxaccepted",
        json!([encode_hex_lower(&unmined_reg.serialize())]),
    );
    wait_until(Duration::from_secs(30), || {
        wallet
            .unmined_transactions()
            .unwrap()
            .iter()
            .any(|t| t.tx_hash() == unmined_reg.tx_hash())
    });
    assert!(
        !wallet
            .unmined_transactions()
            .unwrap()
            .iter()
            .any(|t| t.tx_hash() == unmined_sstx.tx_hash()),
        "manual_tickets=true must drop unmined SStx"
    );

    // 2) tspend + duplicate tspend (logged at Error, connection stays alive).
    let ts = sample_tspend_tx(999, 0xbb);
    let ts_hex = encode_hex_lower(&ts.serialize());
    srv.push_notification("tspend", json!([ts_hex]));
    srv.push_notification("tspend", json!([ts_hex]));
    wait_until(Duration::from_secs(30), || {
        logger.contains("tspend already cached")
    });
    assert!(wallet.is_tspend_cached(&ts.tx_hash()));

    // 3) winningtickets -> VotingHook receives OQ3-sorted winners.
    let bh = Hash([0x12; 32]);
    let w0 = Hash([0x01; 32]);
    let w2 = Hash([0x02; 32]);
    let w10 = Hash([0x0a; 32]);
    srv.push_notification(
        "winningtickets",
        json!([
            bh.to_string(),
            42,
            {"10": w10.to_string(), "2": w2.to_string(), "0": w0.to_string()}
        ]),
    );
    wait_until(Duration::from_secs(30), || {
        !vh.calls.lock().unwrap().is_empty()
    });
    assert_eq!(vh.calls.lock().unwrap()[0], (bh, 42, vec![w0, w2, w10]));

    // 4) mixmessage (KeyExchange run=0 -> MissingOwnPr -> getmixmessage -> PairReq accepted!).
    let ke = MixMessage::KeyExchange(Box::new(MsgMixKeyExchange {
        identity: [0x33; 33],
        signature: [0x44; 64],
        session_id: [0x55; 32],
        epoch: 1,
        run: 0,
        pos: 0,
        ecdh: [0x66; 33],
        pqpk: [0x77; 1218],
        commitment: [0x88; 32],
        seen_prs: vec![pr_hash],
    }));
    srv.push_notification(
        "mixmessage",
        json!([
            ke.command(),
            encode_hex_lower(&ke.encode_payload().unwrap())
        ]),
    );
    wait_until(Duration::from_secs(30), || {
        !mh.accepted.lock().unwrap().is_empty()
    });
    assert_eq!(mh.accepted.lock().unwrap()[0], pr_msg);

    cancel.cancel();
    let _ = runner.join().unwrap();

    // 5) OQ6 (a) Q16 fix: notifymixmessages failure exits promptly without hanging!
    let mut dcrd_q16 = MockDcrdState::new_simnet();
    dcrd_q16.append_block(10, Vec::new(), 401);
    dcrd_q16.fail_notify_mix = true;
    let srv_q16 = MockDcrdServer::start(dcrd_q16, "", "");
    let syncer_q16 = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv_q16.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    syncer_q16.set_mixing_hook(Some(Arc::clone(&mh) as Arc<dyn MixingHook>));
    let start = Instant::now();
    let err = syncer_q16.run(&Ctx::background()).unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "Q16 fix: must not hang on notifymixmessages failure (elapsed {:?})",
        start.elapsed()
    );
    assert!(err.to_string().contains("mixing disabled on dcrd"));
    drop(syncer);
    drop(syncer_q16);
    assert_eq!(
        Arc::strong_count(&wallet),
        1,
        "Syncer must not leak Arc<Wallet> via a SyncNotifier reference cycle"
    );
}

// =============================================================================
// 5. Gates (network/version/waitRPCSync) & rpc_sync_loop disconnect/reconnect
// =============================================================================

#[test]
fn gates_ibd_polling_and_reconnect_loop_recovery() {
    let seed = [0x46u8; 32];
    let wallet = open_simnet_wallet(&seed, true);

    // 1) Network mismatch gate.
    let mut bad_net = MockDcrdState::new_simnet();
    bad_net.net = CurrencyNet::TEST_NET3.0;
    let srv_net = MockDcrdServer::start(bad_net, "", "");
    let s_net = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv_net.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    let err = s_net.run(&Ctx::background()).unwrap_err();
    assert!(err.to_string().contains("mismatched networks"));

    // 2) API semver incompatibility gate.
    let mut bad_ver = MockDcrdState::new_simnet();
    bad_ver.api_version = (8, 2, 9);
    let srv_ver = MockDcrdServer::start(bad_ver, "", "");
    let s_ver = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv_ver.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    let err = s_ver.run(&Ctx::background()).unwrap_err();
    assert!(
        err.to_string()
            .contains("advertised API version 8.2.9 incompatible with required version 8.3.0")
    );

    // 3) wait_rpc_sync polling + rpc_sync_loop disconnect/reconnect recovery!
    let mut dcrd = MockDcrdState::new_simnet();
    dcrd.append_block(10, Vec::new(), 501);
    dcrd.append_block(10, Vec::new(), 502);
    // First two getblockchaininfo polls report blocks < headers -> wait_rpc_sync loops!
    dcrd.ibd_polls = vec![(0, 2, true), (1, 2, true)];
    let srv = MockDcrdServer::start(dcrd, "", "");

    let logger = Arc::new(RecordingLogger::default());
    let (ctx, cancel) = Ctx::background().with_cancel();
    let addr = srv.addr.clone();
    let w_loop = Arc::clone(&wallet);
    let ctx_loop = ctx.clone();
    let log_loop = Arc::clone(&logger);
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_bg = Arc::clone(&attempts);

    let loop_handle = thread::spawn(move || {
        rpc_sync_loop(
            &ctx_loop,
            w_loop,
            || RpcOptions {
                address: addr.clone(),
                default_port: "19556".to_string(),
                insecure: true,
                wait_poll_short: Duration::from_millis(10),
                wait_poll_long: Duration::from_millis(10),
                ..Default::default()
            },
            |_| {
                attempts_bg.fetch_add(1, Ordering::AcqRel);
            },
            Duration::from_millis(20),
            Some(log_loop as Arc<dyn SyncLogger>),
        );
    });

    // Wait for first connection to finish full sync (including loadtxfilter reload=true).
    wait_until(Duration::from_secs(30), || {
        wallet.main_chain_tip().1 == 2 && logger.contains("Blockchain sync completed")
    });
    assert!(logger.contains("Waiting for dcrd instance to catch up"));

    // Mine block 3 while dropping the active TCP connection to simulate dcrd restart!
    srv.state.lock().unwrap().append_block(10, Vec::new(), 503);
    srv.drop_active_connection();

    // rpc_sync_loop must reconnect, reload filter (reload=true twice), and sync to height 3!
    wait_until(Duration::from_secs(30), || {
        wallet.main_chain_tip().1 == 3
            && srv
                .state
                .lock()
                .unwrap()
                .filter_reloads
                .iter()
                .filter(|&&r| r)
                .count()
                >= 2
    });
    assert!(attempts.load(Ordering::Acquire) >= 2);

    cancel.cancel();
    loop_handle.join().unwrap();
    assert!(logger.contains("RPC synchronization stopped"));
}

// =============================================================================
// 6. Unknown-parent 2,000-header fallback to full sync (pipelined getcfilterv2)
// =============================================================================

#[test]
fn unknown_parent_2000_headers_falls_back_to_full_sync() {
    let seed = [0x47u8; 32];
    let wallet = open_simnet_wallet(&seed, true);
    let addr0 = wallet
        .new_external_address(&Ctx::background(), DEFAULT_ACCOUNT_NUM, GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();

    let mut dcrd = MockDcrdState::new_simnet();
    dcrd.used_addrs.insert(addr0.to_string());
    dcrd.append_block(1, Vec::new(), 601);
    let srv = MockDcrdServer::start(dcrd, "", "");

    let syncer = Syncer::new(
        Arc::clone(&wallet),
        RpcOptions {
            address: srv.addr.clone(),
            default_port: "19556".to_string(),
            insecure: true,
            ..Default::default()
        },
    );
    let logger = Arc::new(RecordingLogger::default());
    syncer.set_logger(Some(Arc::clone(&logger) as Arc<dyn SyncLogger>));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let runner = thread::spawn(move || s_bg.run(&c_bg));
    wait_until(Duration::from_secs(30), || {
        wallet.main_chain_tip().1 == 1 && logger.contains("Blockchain sync completed")
    });

    // Append 2,000 blocks on the server (heights 2..=2001), with a payment in block 1500.
    let tip_blk = {
        let mut st = srv.state.lock().unwrap();
        let mut last = None;
        for h in 2..=2001u32 {
            let txs = if h == 1500 {
                vec![pay_tx(&addr0, 750_000_000, 1500)]
            } else {
                Vec::new()
            };
            last = Some(st.append_block(1, txs, 10_000 + h));
        }
        last.unwrap()
    };

    // Push blockconnected for height 2001 (parent 2000 unknown -> getMissingHeaders sees
    // 2000 headers -> falls back to full get_headers + 2,000 pipelined getcfilterv2!).
    srv.push_notification(
        "blockconnected",
        json!([encode_hex_lower(&tip_blk.header.serialize()), null]),
    );

    wait_until(Duration::from_secs(15), || {
        wallet.main_chain_tip() == (tip_blk.hash, 2001) && wallet.rescan_point().unwrap().is_none()
    });
    assert!(logger.contains("Too many (2000) missing headers. Performing full header sync."));
    assert_eq!(
        wallet
            .account_balance(DEFAULT_ACCOUNT_NUM, 1)
            .unwrap()
            .spendable
            .0,
        750_000_000,
        "7.5 DCR in block 1500 discovered via 2000-header fallback rescan"
    );

    cancel.cancel();
    let _ = runner.join().unwrap();
}
