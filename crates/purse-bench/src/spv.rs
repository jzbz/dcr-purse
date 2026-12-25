// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 10 SPV sync and rescan workloads (ADR-0014 §4 Phase 10 row:
//! `spv.sync` ≥ 1.5× faster than Go at 20–150 ms RTT, peak anonymous RSS
//! ≤ 1.00× Go, zero bans/disconnects/dropped replies), mirroring
//! `tools/oracle/cmd/bench/spv.go` input-for-input and check-for-check.
//!
//! Supports three modes:
//! 1. **Built-in 8-peer protocol-11 mock fleet** (when `PURSE_BENCH_SPV_PEERS`
//!    is unset): `drive` spawns 8 independent loopback protocol-11 SPV peer
//!    listeners serving a deterministic seeded simnet chain (`128` blocks /
//!    `16` txs in `--smoke`, `10_000` blocks / `100` txs by default, or
//!    `PURSE_BENCH_SPV_BLOCKS`).
//! 2. **Live 8-node mixed `dcrd` + `dcroxide` fleet** (when
//!    `PURSE_BENCH_SPV_PEERS` is set to comma-separated `host:port` peers):
//!    both Rust and Go connect directly to those 8 serving nodes (or through
//!    [`SpvTcpRelay`] when `PURSE_BENCH_SPV_RTT_MS` or
//!    `PURSE_BENCH_SPV_BW_KBPS` is non-zero).
//! 3. **Live `testnet3` arm** (`PURSE_BENCH_SPV_NETWORK=testnet3`, optional
//!    `PURSE_BENCH_SPV_BIRTH_HEIGHT`, optional `PURSE_BENCH_SPV_PEERS`).

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{after, bounded, select, unbounded};
use dcroxide_chaincfg::{Params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_standalone::{calc_combined_tx_tree_merkle_root, compact_to_big, hash_to_big};
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, InvType, MAX_BLOCK_HEADER_PAYLOAD, Message, MsgBlock, MsgCFilterV2,
    MsgCFiltersV2, MsgHeaders, MsgInitState, MsgNotFound, MsgPong, MsgTx, MsgVersion, NetAddress,
    OutPoint, ServiceFlag, TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType, read_message,
    read_message_header, write_message,
};
use purse_ctx::Ctx;
use purse_dcrd_client::json::encode_hex_lower;
use purse_dcrutil::Amount;
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START, HdVersions};
use purse_p2p::{AddrBook, LocalPeer, PVER, PeerConfig};
use purse_snacl::{Limits, OsRandom};
use purse_spv::{Notifications, Syncer, SyncerConfig};
use purse_store::{BirthState, Hash32, OpenOptions};
use purse_testutil::SplitMix64;
use purse_wallet::{BlockIdentifier, Config as WalletConfig, Wallet};

use crate::harness::Harness;

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";
const MOCK_PEER_COUNT: usize = 8;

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
        "PURSE_BENCH_SPV_SEED_HEX must be 64 hex chars (32 bytes)"
    );
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).expect("valid hex seed");
    }
    out
}

/// Number of blocks served by [`MockSpvFleet`] when `PURSE_BENCH_SPV_PEERS` is
/// unset.
pub fn mock_block_count(smoke: bool) -> u32 {
    if smoke {
        return 128;
    }
    std::env::var("PURSE_BENCH_SPV_BLOCKS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n >= 16)
        .unwrap_or(10_000)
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
        std::fs::create_dir_all(&p).expect("create spv bench tempdir");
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
// In-process TCP RTT + bandwidth-cap relay (ADR-0014 §4: 20 / 50 / 150 ms RTT
// and bandwidth-cap arms over loopback without requiring root / tc netem)
// =============================================================================

/// Loopback TCP relay fronting `N` upstream SPV peer endpoints with symmetric
/// propagation delay (`rtt / 2` per direction via pipelined reader -> delay
/// channel -> writer threads), an optional per-peer directional bandwidth
/// cap (`bw_kbps` KiB/s), and an optional packet-loss arm (`loss_ppm` parts
/// per million, emulating TCP fast-retransmit head-of-line stalls of
/// `max(1.5 * RTT, 20 ms)` per 1,460-byte MSS segment).
pub struct SpvTcpRelay {
    listen_addrs: Vec<SocketAddr>,
    stop: Arc<AtomicBool>,
    handles: Vec<thread::JoinHandle<()>>,
    total_bytes: Arc<AtomicU64>,
    connections: Arc<AtomicU64>,
    loss_events: Arc<AtomicU64>,
}

impl SpvTcpRelay {
    /// Starts one loopback relay listener per upstream peer address.
    pub fn start(upstreams: &[String], rtt_ms: u64, bw_kbps: u64, loss_ppm: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let connections = Arc::new(AtomicU64::new(0));
        let loss_events = Arc::new(AtomicU64::new(0));
        let one_way = Duration::from_micros(rtt_ms.saturating_mul(500));
        let bytes_per_sec = bw_kbps.saturating_mul(1024);

        let mut listen_addrs = Vec::with_capacity(upstreams.len());
        let mut handles = Vec::with_capacity(upstreams.len());

        for (peer_idx, upstream) in upstreams.iter().enumerate() {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind SpvTcpRelay listener");
            let local_addr = listener.local_addr().expect("relay local_addr");
            listener
                .set_nonblocking(true)
                .expect("set_nonblocking relay");
            listen_addrs.push(local_addr);

            let upstream_addr = upstream.clone();
            let stop_bg = Arc::clone(&stop);
            let bytes_bg = Arc::clone(&total_bytes);
            let conns_bg = Arc::clone(&connections);
            let loss_bg = Arc::clone(&loss_events);
            let h = thread::Builder::new()
                .name(format!("spv-relay-{}", local_addr.port()))
                .spawn(move || {
                    while !stop_bg.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((client, _)) => {
                                if stop_bg.load(Ordering::Acquire) {
                                    break;
                                }
                                let conn_id = conns_bg.fetch_add(1, Ordering::AcqRel);
                                let up = upstream_addr.clone();
                                let sb = Arc::clone(&stop_bg);
                                let bb = Arc::clone(&bytes_bg);
                                let lb = Arc::clone(&loss_bg);
                                let seed = ((peer_idx as u64) << 32) ^ conn_id ^ 0x5105_5001;
                                let _ = thread::Builder::new()
                                    .name("spv-relay-conn".to_owned())
                                    .spawn(move || {
                                        relay_connection(
                                            client,
                                            &up,
                                            one_way,
                                            bytes_per_sec,
                                            loss_ppm,
                                            seed,
                                            &sb,
                                            &bb,
                                            &lb,
                                        );
                                    });
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn spv relay");
            handles.push(h);
        }

        Self {
            listen_addrs,
            stop,
            handles,
            total_bytes,
            connections,
            loss_events,
        }
    }

    /// Returns the comma-separated `127.0.0.1:<port>` relay addresses.
    pub fn peer_list_csv(&self) -> String {
        self.listen_addrs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Total bytes forwarded across all connections.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes.load(Ordering::Acquire)
    }

    /// Total client connections accepted.
    pub fn connections(&self) -> u64 {
        self.connections.load(Ordering::Acquire)
    }

    /// Total simulated TCP packet-loss recovery events injected.
    pub fn loss_events(&self) -> u64 {
        self.loss_events.load(Ordering::Acquire)
    }
}

impl Drop for SpvTcpRelay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for addr in &self.listen_addrs {
            let _ = TcpStream::connect(*addr);
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn relay_connection(
    client: TcpStream,
    upstream_addr: &str,
    one_way: Duration,
    bytes_per_sec: u64,
    loss_ppm: u64,
    seed: u64,
    stop: &Arc<AtomicBool>,
    total_bytes: &Arc<AtomicU64>,
    loss_events: &Arc<AtomicU64>,
) {
    let Ok(upstream) = TcpStream::connect(upstream_addr) else {
        return;
    };
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);

    let (Ok(c_read), Ok(c_write), Ok(u_read), Ok(u_write)) = (
        client.try_clone(),
        client.try_clone(),
        upstream.try_clone(),
        upstream.try_clone(),
    ) else {
        return;
    };

    let sb1 = Arc::clone(stop);
    let bb1 = Arc::clone(total_bytes);
    let lb1 = Arc::clone(loss_events);
    let t_c2u = thread::spawn(move || {
        relay_half(
            c_read,
            u_write,
            one_way,
            bytes_per_sec,
            loss_ppm,
            seed ^ 0x1,
            &sb1,
            &bb1,
            &lb1,
        );
    });

    let sb2 = Arc::clone(stop);
    let bb2 = Arc::clone(total_bytes);
    let lb2 = Arc::clone(loss_events);
    let t_u2c = thread::spawn(move || {
        relay_half(
            u_read,
            c_write,
            one_way,
            bytes_per_sec,
            loss_ppm,
            seed ^ 0x2,
            &sb2,
            &bb2,
            &lb2,
        );
    });

    let _ = t_c2u.join();
    let _ = t_u2c.join();
}

/// Pipelined one-way delayed, bandwidth-paced, and loss-emulating TCP forwarder:
/// reader thread timestamps each chunk with `now + one_way`, while writer
/// thread sleeps until `release_at.max(next_bw_slot)` (and injects deterministic
/// seeded TCP fast-retransmit stalls when `loss_ppm > 0`) so pipelined frames
/// preserve true wire propagation delay without artificial per-packet RTT
/// serialization.
#[allow(clippy::too_many_arguments)]
fn relay_half(
    mut src: TcpStream,
    mut dst: TcpStream,
    one_way: Duration,
    bytes_per_sec: u64,
    loss_ppm: u64,
    seed: u64,
    stop: &Arc<AtomicBool>,
    total_bytes: &Arc<AtomicU64>,
    loss_events: &Arc<AtomicU64>,
) {
    let (tx, rx) = unbounded::<(Instant, Vec<u8>)>();
    let sb = Arc::clone(stop);
    let bb = Arc::clone(total_bytes);
    let lb = Arc::clone(loss_events);
    let writer = thread::spawn(move || {
        let mut next_bw_slot = Instant::now();
        let mut rng = SplitMix64(seed);
        let retransmit_delay = one_way.saturating_mul(3).max(Duration::from_millis(20));
        while let Ok((release_at, chunk)) = rx.recv() {
            if sb.load(Ordering::Acquire) {
                break;
            }
            if loss_ppm > 0 {
                // One Bernoulli trial per 1,460-byte TCP MSS segment.
                let segments = chunk.len().div_ceil(1_460).max(1);
                for _ in 0..segments {
                    if rng.next_u64() % 1_000_000 < loss_ppm {
                        lb.fetch_add(1, Ordering::Relaxed);
                        next_bw_slot = next_bw_slot
                            .max(Instant::now())
                            .checked_add(retransmit_delay)
                            .unwrap_or(next_bw_slot);
                    }
                }
            }
            let target = if bytes_per_sec > 0 || loss_ppm > 0 {
                release_at.max(next_bw_slot)
            } else {
                release_at
            };
            let now = Instant::now();
            if target > now {
                thread::sleep(target.duration_since(now));
            }
            if sb.load(Ordering::Acquire) {
                break;
            }
            if dst.write_all(&chunk).is_err() {
                break;
            }
            bb.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            if bytes_per_sec > 0 {
                let pacing_ns = (chunk.len() as u128 * 1_000_000_000) / (bytes_per_sec as u128);
                next_bw_slot = Instant::now() + Duration::from_nanos(pacing_ns as u64);
            }
        }
        let _ = dst.shutdown(std::net::Shutdown::Both);
    });

    let mut buf = [0u8; 16 * 1024];
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let release_at = Instant::now() + one_way;
                if tx.send((release_at, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    drop(tx);
    let _ = src.shutdown(std::net::Shutdown::Read);
    let _ = writer.join();
}

// =============================================================================
// Built-in 8-peer protocol-11 mock SPV fleet (used when PURSE_BENCH_SPV_PEERS
// is unset so CI smoke and self-contained runs work identically on Rust & Go)
// =============================================================================

struct MockBlock {
    header: BlockHeader,
    hash: Hash,
    block: MsgBlock,
    filter_bytes: Vec<u8>,
}

struct MockChain {
    net: CurrencyNet,
    genesis_hash: Hash,
    blocks: Vec<MockBlock>,
    by_hash: HashMap<Hash, usize>,
}

impl MockChain {
    fn build(num_blocks: u32, num_wallet_txs: u32, seed: [u8; 32]) -> Self {
        let params = simnet_params();
        let target = compact_to_big(params.pow_limit_bits);

        // Derive first 20 SLIP0044 external P2PKH scripts for account 0.
        let hd_ver = HdVersions {
            private: params.hd_private_key_id,
            public: params.hd_public_key_id,
        };
        let master = ExtendedKey::new_master(&seed, &hd_ver).expect("master");
        let purpose = master.child(HARDENED_KEY_START + 44).expect("purpose");
        let coin = purpose
            .child(HARDENED_KEY_START + params.slip0044_coin_type)
            .expect("coin");
        let acct0 = coin.child(HARDENED_KEY_START).expect("acct0");
        let ext0 = acct0.child(0).expect("ext0");
        let mut wallet_scripts: Vec<Vec<u8>> = Vec::with_capacity(20);
        for idx in 0..20u32 {
            let k = ext0.child(idx).expect("child");
            let pkh = stdaddr::hash160(k.serialized_pub_key());
            let addr =
                stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&pkh, &params).expect("p2pkh");
            wallet_scripts.push(addr.payment_script().1);
        }

        // Choose deterministic heights for the funded wallet transactions.
        let mut rng = SplitMix64(0x7370_765f_6265_6e63); // "spv_benc"
        let mut tx_heights: HashMap<u32, Vec<usize>> = HashMap::new();
        let span = num_blocks.saturating_sub(2).max(1);
        for i in 0..num_wallet_txs {
            let h = 2 + (i * span / num_wallet_txs.max(1)).min(num_blocks - 1);
            tx_heights
                .entry(h)
                .or_default()
                .push((i as usize) % wallet_scripts.len());
        }

        let mut blocks = Vec::with_capacity(num_blocks as usize);
        let mut by_hash = HashMap::with_capacity(num_blocks as usize);
        let mut prev_hdr = params.genesis_block.header;
        let mut prev_hash = params.genesis_hash;
        let mut tx_seq: u32 = 1;

        for ht in 1..=num_blocks {
            let mut block_txs: Vec<MsgTx> = Vec::with_capacity(4);
            let mut cf_entries: Vec<Vec<u8>> = Vec::with_capacity(8);

            // Coinbase transaction.
            let mut cb_script = Vec::with_capacity(8);
            cb_script.extend_from_slice(&ht.to_le_bytes());
            cb_script.extend_from_slice(&0x5350_5642u32.to_le_bytes());
            let mut cb_pk = [0u8; 25];
            cb_pk[0] = 0x76;
            cb_pk[1] = 0xa9;
            cb_pk[2] = 0x14;
            let mut h20 = [0u8; 20];
            rng.fill(&mut h20);
            cb_pk[3..23].copy_from_slice(&h20);
            cb_pk[23] = 0x88;
            cb_pk[24] = 0xac;
            cf_entries.push(cb_pk.to_vec());

            block_txs.push(MsgTx {
                ser_type: TxSerializeType::Full,
                version: 1,
                tx_in: vec![TxIn {
                    previous_out_point: OutPoint {
                        hash: Hash::ZERO,
                        index: u32::MAX,
                        tree: TX_TREE_REGULAR,
                    },
                    sequence: u32::MAX,
                    value_in: 1_000_000_000,
                    block_height: 0,
                    block_index: u32::MAX,
                    signature_script: cb_script,
                }],
                tx_out: vec![TxOut {
                    value: 1_000_000_000,
                    version: 0,
                    pk_script: cb_pk.to_vec(),
                }],
                lock_time: 0,
                expiry: 0,
            });

            // 6 extra synthetic filter entries per block so cfilters have
            // realistic GCS size and false-positive behavior.
            for _ in 0..6 {
                let mut pk = [0u8; 25];
                pk[0] = 0x76;
                pk[1] = 0xa9;
                pk[2] = 0x14;
                let mut r20 = [0u8; 20];
                rng.fill(&mut r20);
                pk[3..23].copy_from_slice(&r20);
                pk[23] = 0x88;
                pk[24] = 0xac;
                cf_entries.push(pk.to_vec());
            }

            if let Some(addr_idxs) = tx_heights.get(&ht) {
                for &ai in addr_idxs {
                    let pk_script = wallet_scripts[ai].clone();
                    cf_entries.push(pk_script.clone());
                    let mut prev_txh = [0u8; 32];
                    prev_txh[0..4].copy_from_slice(&tx_seq.to_le_bytes());
                    prev_txh[4..8].copy_from_slice(&ht.to_le_bytes());
                    tx_seq = tx_seq.wrapping_add(1);
                    block_txs.push(MsgTx {
                        ser_type: TxSerializeType::Full,
                        version: 1,
                        tx_in: vec![TxIn {
                            previous_out_point: OutPoint {
                                hash: Hash(prev_txh),
                                index: 0,
                                tree: TX_TREE_REGULAR,
                            },
                            sequence: u32::MAX,
                            value_in: 500_000_000,
                            block_height: 0,
                            block_index: 0,
                            signature_script: vec![0x51],
                        }],
                        tx_out: vec![TxOut {
                            value: 100_000_000 + i64::from(ht),
                            version: 0,
                            pk_script,
                        }],
                        lock_time: 0,
                        expiry: 0,
                    });
                }
            }

            let merkle_root = calc_combined_tx_tree_merkle_root(&block_txs, &[]);
            let entry_refs: Vec<&[u8]> = cf_entries.iter().map(Vec::as_slice).collect();
            let cf = FilterV2::new(
                blockcf2::B,
                blockcf2::M,
                blockcf2::key(&merkle_root),
                &entry_refs,
            )
            .expect("FilterV2");

            let mut hdr = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
                .expect("zero header")
                .0;
            hdr.version = 10;
            hdr.vote_bits = 1;
            hdr.prev_block = prev_hash;
            hdr.merkle_root = merkle_root;
            hdr.stake_root = cf.hash();
            hdr.height = ht;
            hdr.timestamp = prev_hdr.timestamp.saturating_add(10);
            hdr.bits = params.pow_limit_bits;
            hdr.sbits = params.minimum_stake_diff;
            hdr.stake_version = 10;
            hdr.size = 512;

            let mut nonce = 0u32;
            let hash = loop {
                hdr.nonce = nonce;
                let h = hdr.block_hash();
                if hash_to_big(&h) <= target {
                    break h;
                }
                nonce = nonce.wrapping_add(1);
            };

            let block = MsgBlock {
                header: hdr,
                transactions: block_txs,
                stransactions: Vec::new(),
            };
            by_hash.insert(hash, blocks.len());
            blocks.push(MockBlock {
                header: hdr,
                hash,
                block,
                filter_bytes: cf.bytes().to_vec(),
            });
            prev_hdr = hdr;
            prev_hash = hash;
        }

        Self {
            net: params.net,
            genesis_hash: params.genesis_hash,
            blocks,
            by_hash,
        }
    }
}

/// Shared 8-peer protocol-11 mock SPV fleet (optionally fronted by
/// [`SpvTcpRelay`] when RTT or bandwidth limits are configured).
pub struct MockSpvFleet {
    peer_addrs: Vec<SocketAddr>,
    relay: Option<SpvTcpRelay>,
    stop: Arc<AtomicBool>,
    handles: Vec<thread::JoinHandle<()>>,
    rtt_ms: u64,
    bw_kbps: u64,
    loss_ppm: u64,
}

impl MockSpvFleet {
    /// Starts 8 protocol-11 mock SPV peer listeners serving `num_blocks` simnet
    /// blocks, optionally wrapped by [`SpvTcpRelay`].
    pub fn start(smoke: bool, rtt_ms: u64, bw_kbps: u64, loss_ppm: u64) -> Self {
        let num_blocks = mock_block_count(smoke);
        let num_txs = mock_tx_count(smoke);
        let chain = Arc::new(MockChain::build(num_blocks, num_txs, default_seed()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut peer_addrs = Vec::with_capacity(MOCK_PEER_COUNT);
        let mut handles = Vec::with_capacity(MOCK_PEER_COUNT);

        for idx in 0..MOCK_PEER_COUNT {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock spv peer");
            let addr = listener.local_addr().expect("mock spv peer addr");
            listener
                .set_nonblocking(true)
                .expect("set_nonblocking mock spv peer");
            peer_addrs.push(addr);

            let chain_bg = Arc::clone(&chain);
            let stop_bg = Arc::clone(&stop);
            let h = thread::Builder::new()
                .name(format!("mock-spv-peer-{idx}"))
                .spawn(move || {
                    while !stop_bg.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                if stop_bg.load(Ordering::Acquire) {
                                    break;
                                }
                                let c = Arc::clone(&chain_bg);
                                let sb = Arc::clone(&stop_bg);
                                let _ = thread::Builder::new()
                                    .name(format!("mock-spv-conn-{idx}"))
                                    .spawn(move || serve_mock_spv_conn(stream, &c, &sb));
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn mock spv peer");
            handles.push(h);
        }

        let relay = if rtt_ms > 0 || bw_kbps > 0 || loss_ppm > 0 {
            let upstreams: Vec<String> = peer_addrs.iter().map(ToString::to_string).collect();
            Some(SpvTcpRelay::start(&upstreams, rtt_ms, bw_kbps, loss_ppm))
        } else {
            None
        };

        Self {
            peer_addrs,
            relay,
            stop,
            handles,
            rtt_ms,
            bw_kbps,
            loss_ppm,
        }
    }

    /// Environment variables passed to both Rust and Go benchmark children.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let peers_csv = match &self.relay {
            Some(r) => r.peer_list_csv(),
            None => self
                .peer_addrs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
        };
        vec![
            ("PURSE_BENCH_SPV_PEERS".to_owned(), peers_csv),
            ("PURSE_BENCH_SPV_NETWORK".to_owned(), "simnet".to_owned()),
            ("PURSE_BENCH_SPV_RTT_MS".to_owned(), self.rtt_ms.to_string()),
            (
                "PURSE_BENCH_SPV_BW_KBPS".to_owned(),
                self.bw_kbps.to_string(),
            ),
            (
                "PURSE_BENCH_SPV_LOSS_PPM".to_owned(),
                self.loss_ppm.to_string(),
            ),
        ]
    }
}

impl Drop for MockSpvFleet {
    fn drop(&mut self) {
        self.relay.take();
        self.stop.store(true, Ordering::Release);
        for addr in &self.peer_addrs {
            let _ = TcpStream::connect(*addr);
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

fn read_wire_msg(s: &mut TcpStream, net: CurrencyNet) -> Option<Result<Message, ()>> {
    let mut hdr_buf = [0u8; 24];
    match s.read_exact(&mut hdr_buf) {
        Ok(()) => {}
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            return None;
        }
        Err(_) => return Some(Err(())),
    }
    let Ok(hdr) = read_message_header(&hdr_buf, PVER, net) else {
        return Some(Err(()));
    };
    let mut full = Vec::with_capacity(24 + hdr.payload_len as usize);
    full.extend_from_slice(&hdr_buf);
    full.resize(24 + hdr.payload_len as usize, 0);
    if s.read_exact(&mut full[24..]).is_err() {
        return Some(Err(()));
    }
    match read_message(&full, PVER, net) {
        Ok((m, _)) => Some(Ok(m)),
        Err(_) => Some(Err(())),
    }
}

fn write_wire_msg(s: &mut TcpStream, msg: &Message, net: CurrencyNet) -> bool {
    let Ok(bytes) = write_message(msg, PVER, net) else {
        return false;
    };
    s.write_all(&bytes).and_then(|()| s.flush()).is_ok()
}

fn serve_mock_spv_conn(mut s: TcpStream, chain: &MockChain, stop: &AtomicBool) {
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));

    let Some(Ok(Message::Version(_))) = read_wire_msg(&mut s, chain.net) else {
        return;
    };
    let ver = Message::Version(MsgVersion {
        protocol_version: PVER as i32,
        services: ServiceFlag::NODE_NETWORK,
        timestamp: 1_760_000_000,
        addr_you: NetAddress::default(),
        addr_me: NetAddress::default(),
        nonce: 42,
        user_agent: "/dcrwire:1.0.0/dcrd:2.1.7/".to_owned(),
        last_block: chain.blocks.len() as i32,
        disable_relay_tx: false,
    });
    if !write_wire_msg(&mut s, &ver, chain.net)
        || !write_wire_msg(&mut s, &Message::VerAck, chain.net)
    {
        return;
    }

    let _ = s.set_read_timeout(Some(Duration::from_millis(50)));
    while !stop.load(Ordering::Acquire) {
        let msg = match read_wire_msg(&mut s, chain.net) {
            None => continue,
            Some(Err(())) => return,
            Some(Ok(m)) => m,
        };
        match msg {
            Message::VerAck | Message::GetAddr | Message::SendHeaders => {}
            Message::Ping(p) => {
                if !write_wire_msg(
                    &mut s,
                    &Message::Pong(MsgPong { nonce: p.nonce }),
                    chain.net,
                ) {
                    return;
                }
            }
            Message::GetInitState(_) => {
                let reply = Message::InitState(MsgInitState {
                    block_hashes: Vec::new(),
                    vote_hashes: Vec::new(),
                    tspend_hashes: Vec::new(),
                });
                if !write_wire_msg(&mut s, &reply, chain.net) {
                    return;
                }
            }
            Message::GetHeaders(gh) => {
                let mut start_idx = 0usize;
                for loc in &gh.0.block_locator_hashes {
                    if *loc == chain.genesis_hash {
                        start_idx = 0;
                        break;
                    }
                    if let Some(&pos) = chain.by_hash.get(loc) {
                        start_idx = pos + 1;
                        break;
                    }
                }
                let hdrs: Vec<BlockHeader> = chain.blocks[start_idx..]
                    .iter()
                    .take(2000)
                    .map(|b| b.header)
                    .collect();
                if !write_wire_msg(
                    &mut s,
                    &Message::Headers(MsgHeaders { headers: hdrs }),
                    chain.net,
                ) {
                    return;
                }
            }
            Message::GetCFsV2(req) => {
                let mut out = Vec::new();
                if let (Some(&s_idx), Some(&e_idx)) = (
                    chain.by_hash.get(&req.start_hash),
                    chain.by_hash.get(&req.end_hash),
                ) {
                    for b in &chain.blocks[s_idx..=e_idx] {
                        out.push(MsgCFilterV2 {
                            block_hash: b.hash,
                            data: b.filter_bytes.clone(),
                            proof_index: 0,
                            proof_hashes: Vec::new(),
                        });
                    }
                }
                if !write_wire_msg(
                    &mut s,
                    &Message::CFiltersV2(MsgCFiltersV2 { cfilters: out }),
                    chain.net,
                ) {
                    return;
                }
            }
            Message::GetCFilterV2(req) => {
                if let Some(&idx) = chain.by_hash.get(&req.block_hash) {
                    let b = &chain.blocks[idx];
                    let cf = MsgCFilterV2 {
                        block_hash: b.hash,
                        data: b.filter_bytes.clone(),
                        proof_index: 0,
                        proof_hashes: Vec::new(),
                    };
                    if !write_wire_msg(&mut s, &Message::CFilterV2(cf), chain.net) {
                        return;
                    }
                }
            }
            Message::GetData(gd) => {
                let mut nf = Vec::new();
                for iv in gd.inv_list {
                    if iv.inv_type == InvType::BLOCK
                        && let Some(&idx) = chain.by_hash.get(&iv.hash)
                    {
                        if !write_wire_msg(
                            &mut s,
                            &Message::Block(chain.blocks[idx].block.clone()),
                            chain.net,
                        ) {
                            return;
                        }
                    } else {
                        nf.push(iv);
                    }
                }
                if !nf.is_empty()
                    && !write_wire_msg(
                        &mut s,
                        &Message::NotFound(MsgNotFound { inv_list: nf }),
                        chain.net,
                    )
                {
                    return;
                }
            }
            _ => {}
        }
    }
}

// =============================================================================
// Rust SPV benchmark workloads (`spv.sync`, `spv.rescan`)
// =============================================================================

struct SpvBenchConfig {
    peers: Vec<String>,
    network: String,
    params: Params,
    birth_height: u32,
    rescan_from: i32,
    seed: [u8; 32],
    rtt_ms: u64,
    bw_kbps: u64,
    skip_warmup: bool,
}

impl SpvBenchConfig {
    fn load() -> Self {
        let peers_raw = std::env::var("PURSE_BENCH_SPV_PEERS").unwrap_or_default();
        let peers: Vec<String> = peers_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let network =
            std::env::var("PURSE_BENCH_SPV_NETWORK").unwrap_or_else(|_| "simnet".to_owned());
        let params = match network.as_str() {
            "simnet" => simnet_params(),
            "testnet3" => testnet3_params(),
            other => panic!("unsupported PURSE_BENCH_SPV_NETWORK={other:?}"),
        };
        assert!(
            !peers.is_empty() || network == "testnet3",
            "PURSE_BENCH_SPV_PEERS must be set for non-testnet3 SPV benchmarks"
        );
        let birth_height = std::env::var("PURSE_BENCH_SPV_BIRTH_HEIGHT")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let rescan_from = std::env::var("PURSE_BENCH_SPV_RESCAN_FROM")
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(birth_height as i32);
        let seed = std::env::var("PURSE_BENCH_SPV_SEED_HEX")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(default_seed, |s| parse_seed_hex(&s));
        let rtt_ms = std::env::var("PURSE_BENCH_SPV_RTT_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let bw_kbps = std::env::var("PURSE_BENCH_SPV_BW_KBPS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let skip_warmup = std::env::var("PURSE_BENCH_SPV_SKIP_WARMUP")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Self {
            peers,
            network,
            params,
            birth_height,
            rescan_from,
            seed,
            rtt_ms,
            bw_kbps,
            skip_warmup,
        }
    }
}

fn create_fresh_spv_wallet(db_path: &Path, cfg: &SpvBenchConfig) -> Arc<Wallet> {
    let store = Arc::new(OpenOptions::new().create(db_path).expect("create store"));
    let mut rng = OsRandom;
    purse_wallet::create(
        &store,
        &cfg.params,
        PUB_PASS,
        PRIV_PASS,
        Some(&cfg.seed),
        &mut rng,
        &Limits::DEFAULT,
    )
    .expect("Wallet::create");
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
    .expect("Wallet::open");
    w.unlock(PRIV_PASS, None).expect("Wallet::unlock");
    if cfg.birth_height > 0 {
        w.set_birth_state(&BirthState {
            hash: Hash32([0u8; 32]),
            time: 0,
            height: cfg.birth_height,
            set_from_time: false,
            set_from_height: true,
        })
        .expect("set_birth_state");
    }
    Arc::new(w)
}

fn open_existing_spv_wallet(db_path: &Path, cfg: &SpvBenchConfig) -> Arc<Wallet> {
    let store = Arc::new(OpenOptions::new().open(db_path).expect("open store"));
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
    .expect("Wallet::open");
    w.unlock(PRIV_PASS, None).expect("Wallet::unlock");
    Arc::new(w)
}

fn build_spv_syncer(wallet: Arc<Wallet>, work_dir: &Path, cfg: &SpvBenchConfig) -> Arc<Syncer> {
    let amgr = Arc::new(AddrBook::new(work_dir, None));
    let lp = LocalPeer::with_config(&cfg.params, amgr, None, PeerConfig::default());
    let syncer = Syncer::with_config(wallet, lp, None, SyncerConfig::default());
    if !cfg.peers.is_empty() {
        syncer.set_persistent_peers(cfg.peers.clone());
    }
    syncer
}

fn sync_spv_once(
    wallet: Arc<Wallet>,
    work_dir: &Path,
    cfg: &SpvBenchConfig,
    unexpected_disconnects: &Arc<AtomicU64>,
) {
    let syncer = build_spv_syncer(wallet, work_dir, cfg);
    let (synced_tx, synced_rx) = bounded::<()>(1);
    let armed = Arc::new(AtomicBool::new(true));
    let armed_disc = Arc::clone(&armed);
    let disc_counter = Arc::clone(unexpected_disconnects);
    syncer.set_notifications(Some(Notifications {
        synced: Some(Arc::new(move |is_synced| {
            if is_synced {
                let _ = synced_tx.try_send(());
            }
        })),
        peer_disconnected: Some(Arc::new(move |_, _| {
            if armed_disc.load(Ordering::Acquire) {
                disc_counter.fetch_add(1, Ordering::AcqRel);
            }
        })),
        ..Notifications::default()
    }));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let (done_tx, done_rx) = bounded::<Result<(), String>>(1);
    let run_h = thread::spawn(move || {
        let res = s_bg.run(&c_bg).map_err(|e| e.to_string());
        let _ = done_tx.send(res);
    });

    crossbeam_channel::select! {
        recv(synced_rx) -> _ => {}
        recv(done_rx) -> r => {
            armed.store(false, Ordering::Release);
            cancel.cancel();
            let _ = run_h.join();
            panic!("SPV syncer exited before synced: {r:?}");
        }
        default(Duration::from_secs(3600)) => {
            armed.store(false, Ordering::Release);
            cancel.cancel();
            let _ = run_h.join();
            panic!("SPV synced callback timeout");
        }
    }
    armed.store(false, Ordering::Release);
    cancel.cancel();
    let _ = run_h.join();
}

fn spv_wallet_state_digest(w: &Wallet) -> String {
    let (tip_hash, tip_height) = w.main_chain_tip();
    let bals = w.account_balances(1).expect("account_balances");
    let mut total: i64 = 0;
    let mut spendable: i64 = 0;
    for b in bals {
        total += b.total.0;
        spendable += b.spendable.0;
    }
    let mut tx_count: usize = 0;
    w.get_transactions(
        Some(BlockIdentifier::Height(0)),
        Some(BlockIdentifier::Height(-1)),
        |blk| {
            tx_count += blk.transactions.len();
            Ok(false)
        },
    )
    .expect("get_transactions");
    let cf_hex = w
        .cfilter_v2(&tip_hash)
        .map(|(_, f)| encode_hex_lower(f.bytes()))
        .unwrap_or_default();
    format!(
        "{tip_height}:{tip_hash}:{}:{}:{tx_count}:{cf_hex}",
        Amount(total).0,
        Amount(spendable).0
    )
}

#[cfg(target_os = "linux")]
fn read_linux_proc_status_kib() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let mut anon = 0u64;
    let mut hwm = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("RssAnon:")
            && let Some(tok) = rest.split_whitespace().next()
        {
            anon = tok.parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("VmHWM:")
            && let Some(tok) = rest.split_whitespace().next()
        {
            hwm = tok.parse().unwrap_or(0);
        }
    }
    Some((anon, hwm))
}

#[cfg(not(target_os = "linux"))]
fn read_linux_proc_status_kib() -> Option<(u64, u64)> {
    None
}

fn start_mem_sampler() -> Box<dyn FnOnce() -> (u64, u64)> {
    let stop = Arc::new(AtomicBool::new(false));
    let peak_anon = Arc::new(AtomicU64::new(0));
    let peak_hwm = Arc::new(AtomicU64::new(0));
    let s = Arc::clone(&stop);
    let pa = Arc::clone(&peak_anon);
    let ph = Arc::clone(&peak_hwm);
    let handle = thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            if let Some((a, h)) = read_linux_proc_status_kib() {
                pa.fetch_max(a, Ordering::Relaxed);
                ph.fetch_max(h, Ordering::Relaxed);
            }
            thread::sleep(Duration::from_millis(2));
        }
    });
    Box::new(move || {
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        (
            peak_anon.load(Ordering::Relaxed),
            peak_hwm.load(Ordering::Relaxed),
        )
    })
}

/// Runs the Phase 10 SPV workloads (`spv.sync`, `spv.rescan`).
pub fn run_spv<W: Write>(h: &mut Harness<W>) {
    if !h.any_selected(&["spv.sync", "spv.rescan"]) {
        return;
    }
    let sc = SpvBenchConfig::load();
    h.meta("spv_network", &sc.network);
    h.meta("spv_peer_count", sc.peers.len());
    h.meta("spv_rtt_ms", sc.rtt_ms);
    h.meta("spv_bw_kbps", sc.bw_kbps);
    h.meta("spv_birth_height", sc.birth_height);
    h.meta("spv_rescan_from", sc.rescan_from);

    let stop_mem = start_mem_sampler();
    let unexpected_disconnects = Arc::new(AtomicU64::new(0));

    let base_dir = TempDir::new("purse-bench-spv-base");
    let base_db = base_dir.path().join("synced.redb");
    let have_base = Arc::new(AtomicBool::new(false));

    if h.selected("spv.sync") {
        let last_state: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let want_rescan = h.selected("spv.rescan");

        struct SyncState {
            dir: TempDir,
            db_path: PathBuf,
            wallet: Arc<Wallet>,
        }

        let reps = h.config().reps;
        let do_warmup = !h.config().smoke && !sc.skip_warmup;
        let run_iter = |idx_label: &str| -> u64 {
            let dir = TempDir::new(&format!("purse-bench-spv-sync-{idx_label}"));
            let db_path = dir.path().join("wallet.redb");
            let wallet = create_fresh_spv_wallet(&db_path, &sc);
            let st = SyncState {
                dir,
                db_path,
                wallet,
            };
            let t0 = Instant::now();
            sync_spv_once(
                Arc::clone(&st.wallet),
                st.dir.path(),
                &sc,
                &unexpected_disconnects,
            );
            let ns = t0.elapsed().as_nanos() as u64;
            let digest = spv_wallet_state_digest(&st.wallet);
            {
                let mut g = last_state.lock().unwrap_or_else(PoisonError::into_inner);
                if g.is_empty() {
                    *g = digest;
                }
            }
            drop(st.wallet);
            if want_rescan && !have_base.load(Ordering::Acquire) {
                std::fs::copy(&st.db_path, &base_db).expect("copy spv base db");
                have_base.store(true, Ordering::Release);
            }
            drop(st.dir);
            ns
        };

        if do_warmup {
            let _ = run_iter("warm");
        }
        let mut samples = Vec::with_capacity(reps);
        for r in 0..reps {
            samples.push(run_iter(&format!("r{r}")) as f64);
        }
        h.record_series("spv.sync", &samples, 1);
        let st_str = last_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        h.check("spv.sync_state", st_str);
    }

    if h.selected("spv.rescan") {
        if !have_base.load(Ordering::Acquire) {
            let dir = TempDir::new("purse-bench-spv-pre");
            let w = create_fresh_spv_wallet(&base_db, &sc);
            sync_spv_once(Arc::clone(&w), dir.path(), &sc, &unexpected_disconnects);
            drop(w);
            have_base.store(true, Ordering::Release);
        }

        let last_state: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let reps = h.config().reps;
        let do_warmup = !h.config().smoke && !sc.skip_warmup;

        let run_rescan = |idx_label: &str| -> u64 {
            let dir = TempDir::new(&format!("purse-bench-spv-rescan-{idx_label}"));
            let db_path = dir.path().join("wallet.redb");
            std::fs::copy(&base_db, &db_path).expect("copy spv base db for rescan");
            let wallet = open_existing_spv_wallet(&db_path, &sc);
            let syncer = build_spv_syncer(Arc::clone(&wallet), dir.path(), &sc);
            let (synced_tx, synced_rx) = bounded::<()>(1);
            let armed = Arc::new(AtomicBool::new(true));
            let armed_disc = Arc::clone(&armed);
            let disc_counter = Arc::clone(&unexpected_disconnects);
            syncer.set_notifications(Some(Notifications {
                synced: Some(Arc::new(move |is_synced| {
                    if is_synced {
                        let _ = synced_tx.try_send(());
                    }
                })),
                peer_disconnected: Some(Arc::new(move |_, _| {
                    if armed_disc.load(Ordering::Acquire) {
                        disc_counter.fetch_add(1, Ordering::AcqRel);
                    }
                })),
                ..Notifications::default()
            }));
            let (ctx, cancel) = Ctx::background().with_cancel();
            let s_bg = Arc::clone(&syncer);
            let c_bg = ctx.clone();
            let (done_tx, done_rx) = bounded::<Result<(), String>>(1);
            let run_h = thread::spawn(move || {
                let res = s_bg.run(&c_bg).map_err(|e| e.to_string());
                let _ = done_tx.try_send(res);
            });
            let pre_connect_res: Result<(), String> = select! {
                recv(synced_rx) -> r => r.map_err(|_| "spv rescan pre-connect channel closed".to_string()),
                recv(done_rx) -> r => match r {
                    Ok(Ok(())) => Err("spv syncer exited before syncing".to_string()),
                    Ok(Err(e)) => Err(format!("spv syncer exited with error: {e}")),
                    Err(_) => Err("spv syncer thread panicked before syncing".to_string()),
                },
                recv(after(Duration::from_secs(120))) -> _ => {
                    Err("spv rescan pre-connect synced timed out after 120s".to_string())
                }
            };
            if let Err(err) = pre_connect_res {
                armed.store(false, Ordering::Release);
                cancel.cancel();
                let _ = run_h.join();
                panic!("{err}");
            }

            let t0 = Instant::now();
            wallet
                .rescan_from_height(&ctx, &*syncer, sc.rescan_from)
                .expect("Wallet::rescan_from_height");
            let ns = t0.elapsed().as_nanos() as u64;

            let digest = spv_wallet_state_digest(&wallet);
            {
                let mut g = last_state.lock().unwrap_or_else(PoisonError::into_inner);
                if g.is_empty() {
                    *g = digest;
                }
            }
            armed.store(false, Ordering::Release);
            cancel.cancel();
            let _ = run_h.join();
            drop(syncer);
            drop(wallet);
            drop(dir);
            ns
        };

        if do_warmup {
            let _ = run_rescan("warm");
        }
        let mut samples = Vec::with_capacity(reps);
        for r in 0..reps {
            samples.push(run_rescan(&format!("r{r}")) as f64);
        }
        h.record_series("spv.rescan", &samples, 1);
        let st_str = last_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        h.check("spv.rescan_state", st_str);
    }

    h.meta(
        "spv_unexpected_disconnects",
        unexpected_disconnects.load(Ordering::Acquire),
    );
    let (peak_anon, peak_hwm) = stop_mem();
    if peak_anon > 0 || peak_hwm > 0 {
        h.meta("spv_peak_rss_anon_kib", peak_anon);
        h.meta("spv_vm_hwm_kib", peak_hwm);
    }
}
