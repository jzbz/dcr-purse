// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

#![allow(clippy::arithmetic_side_effects)]
//! Deterministic multi-peer & adversarial fake-peer integration suite for
//! `purse-spv` (Slices P2–P3, Spec 14, ADR-0014, ADR-0019).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_standalone::{calc_combined_tx_tree_merkle_root, compact_to_big, hash_to_big};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, InvType, InvVect, MAX_BLOCK_HEADER_PAYLOAD, Message, MsgBlock,
    MsgCFilterV2, MsgCFiltersV2, MsgHeaders, MsgInitState, MsgInv, MsgNotFound, MsgTx, MsgVersion,
    NetAddress, ServiceFlag, TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType, read_message,
    read_message_header, write_message,
};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_errors::Kind;
use purse_p2p::{AddrBook, LocalPeer, PVER, PeerConfig};
use purse_snacl::Limits;
use purse_spv::{Notifications, Syncer, SyncerConfig};
use purse_store::{BirthState, Hash32, Store};
use purse_wallet::{Config as WalletConfig, NetworkBackend, ProcessRandom, Wallet};

#[derive(Clone)]
struct FakeBlock {
    header: BlockHeader,
    hash: Hash,
    block: MsgBlock,
    filter: FilterV2,
}

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .unwrap()
        .0
}

fn coinbase_tx(height: u32, extra_seed: u32) -> MsgTx {
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: dcroxide_wire::OutPoint {
                hash: Hash::ZERO,
                index: u32::MAX,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 1_000_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: height
                .to_le_bytes()
                .into_iter()
                .chain(extra_seed.to_le_bytes())
                .collect(),
        }],
        tx_out: vec![TxOut {
            value: 1_000_000_000,
            version: 0,
            pk_script: vec![0x6a, 0x04, 1, 2, 3, 4],
        }],
        lock_time: 0,
        expiry: 0,
    }
}

fn pay_tx(addr: &Address, value: i64, tag: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: dcroxide_wire::OutPoint {
                hash: Hash([tag as u8; 32]),
                index: tag,
                tree: TX_TREE_REGULAR,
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
        lock_time: 0,
        expiry: 0,
    }
}

fn mine_simnet_block(
    prev: &BlockHeader,
    time_delta: u32,
    extra_txs: Vec<MsgTx>,
    extra_seed: u32,
) -> FakeBlock {
    let params = simnet_params();
    let height = prev.height + 1;
    let mut txs = Vec::with_capacity(extra_txs.len() + 1);
    txs.push(coinbase_tx(height, extra_seed));
    txs.extend(extra_txs);

    let merkle_root = calc_combined_tx_tree_merkle_root(&txs, &[]);
    let cf_key = blockcf2::key(&merkle_root);

    let mut filter_items: Vec<Vec<u8>> = Vec::new();
    for tx in &txs {
        for out in &tx.tx_out {
            if !out.pk_script.is_empty() && out.pk_script[0] != 0x6a {
                filter_items.push(out.pk_script.clone());
            }
        }
    }
    let item_refs: Vec<&[u8]> = filter_items.iter().map(Vec::as_slice).collect();
    let filter = FilterV2::new(blockcf2::B, blockcf2::M, cf_key, &item_refs).expect("FilterV2");

    let mut hdr = zero_header();
    hdr.version = 10;
    hdr.vote_bits = 1;
    hdr.prev_block = prev.block_hash();
    hdr.merkle_root = merkle_root;
    // Empty inclusion proof (proof_index = 0, proof_hashes = []) verifies when
    // stake_root == filter.hash().
    hdr.stake_root = filter.hash();
    hdr.height = height;
    hdr.timestamp = prev.timestamp + time_delta;
    hdr.bits = params.pow_limit_bits;
    hdr.sbits = params.minimum_stake_diff;
    hdr.stake_version = 10;
    hdr.size = 512;

    let target = compact_to_big(hdr.bits);
    let mut nonce = extra_seed.wrapping_mul(1000);
    loop {
        hdr.nonce = nonce;
        let hash = hdr.block_hash();
        if hash_to_big(&hash) <= target {
            let block = MsgBlock {
                header: hdr,
                transactions: txs,
                stransactions: Vec::new(),
            };
            return FakeBlock {
                header: hdr,
                hash,
                block,
                filter,
            };
        }
        nonce = nonce.wrapping_add(1);
    }
}

#[derive(Clone, Default)]
struct PeerBehavior {
    corrupt_cfilters: bool,
    corrupt_pow_headers: bool,
    stall_cfilters: bool,
    advertised_height_override: Option<i32>,
}

struct FakePeerState {
    chain: Vec<FakeBlock>,
    by_hash: HashMap<Hash, FakeBlock>,
    mempool_txs: HashMap<Hash, MsgTx>,
    mix_msgs: HashMap<Hash, Message>,
    behavior: PeerBehavior,
    cfilter_requests: Vec<Hash>,
    received_invs: Vec<Hash>,
    received_txs: Vec<Hash>,
    sendheaders_seen: bool,
}

struct FakePeerHandle {
    addr: SocketAddr,
    state: Arc<Mutex<FakePeerState>>,
    push_tx: Sender<Message>,
    stop: Arc<AtomicBool>,
    disconnect_count: Arc<AtomicUsize>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FakePeerHandle {
    fn spawn(chain: Vec<FakeBlock>, behavior: PeerBehavior) -> Self {
        let params = simnet_params();
        let net = params.net;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();

        let mut by_hash = HashMap::new();
        for b in &chain {
            by_hash.insert(b.hash, b.clone());
        }
        let state = Arc::new(Mutex::new(FakePeerState {
            chain,
            by_hash,
            mempool_txs: HashMap::new(),
            mix_msgs: HashMap::new(),
            behavior,
            cfilter_requests: Vec::new(),
            received_invs: Vec::new(),
            received_txs: Vec::new(),
            sendheaders_seen: false,
        }));
        let (push_tx, push_rx) = unbounded::<Message>();
        let stop = Arc::new(AtomicBool::new(false));
        let disconnect_count = Arc::new(AtomicUsize::new(0));

        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let dc_bg = Arc::clone(&disconnect_count);

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        serve_fake_peer_conn(stream, net, &st_bg, &push_rx, &stop_bg);
                        dc_bg.fetch_add(1, Ordering::AcqRel);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            state,
            push_tx,
            stop,
            disconnect_count,
            thread: Some(handle),
        }
    }

    fn addr_string(&self) -> String {
        self.addr.to_string()
    }

    fn add_block(&self, blk: FakeBlock) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.by_hash.insert(blk.hash, blk.clone());
        st.chain.push(blk);
    }

    fn replace_chain(&self, new_chain: Vec<FakeBlock>) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for b in &new_chain {
            st.by_hash.insert(b.hash, b.clone());
        }
        st.chain = new_chain;
    }

    fn add_mempool_tx(&self, tx: MsgTx) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.mempool_txs.insert(tx.tx_hash(), tx);
    }

    fn push(&self, msg: Message) {
        let _ = self.push_tx.send(msg);
    }

    fn cfilter_requests(&self) -> Vec<Hash> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cfilter_requests
            .clone()
    }

    fn sendheaders_seen(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sendheaders_seen
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for FakePeerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn write_wire(s: &mut TcpStream, msg: &Message, net: CurrencyNet) -> bool {
    let Ok(bytes) = write_message(msg, PVER, net) else {
        return false;
    };
    s.write_all(&bytes).and_then(|()| s.flush()).is_ok()
}

fn read_wire_timeout(s: &mut TcpStream, net: CurrencyNet) -> Option<Result<Message, ()>> {
    let mut hdr_buf = [0u8; 24];
    match s.read_exact(&mut hdr_buf) {
        Ok(()) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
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

fn serve_fake_peer_conn(
    mut s: TcpStream,
    net: CurrencyNet,
    state: &Arc<Mutex<FakePeerState>>,
    push_rx: &Receiver<Message>,
    stop: &AtomicBool,
) {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));

    // 1. Handshake: read version, reply version + verack, read verack.
    let Some(Ok(Message::Version(_))) = read_wire_timeout(&mut s, net) else {
        return;
    };
    let init_h = {
        let st = state.lock().unwrap_or_else(PoisonError::into_inner);
        st.behavior
            .advertised_height_override
            .unwrap_or_else(|| st.chain.last().map_or(0, |b| b.header.height as i32))
    };
    let ver = Message::Version(MsgVersion {
        protocol_version: PVER as i32,
        services: ServiceFlag::NODE_NETWORK,
        timestamp: 1_760_000_000,
        addr_you: NetAddress::default(),
        addr_me: NetAddress::default(),
        nonce: 99,
        user_agent: "/dcrd:2.1.7/".to_string(),
        last_block: init_h,
        disable_relay_tx: false,
    });
    if !write_wire(&mut s, &ver, net) || !write_wire(&mut s, &Message::VerAck, net) {
        return;
    }

    let _ = s.set_read_timeout(Some(Duration::from_millis(10)));

    while !stop.load(Ordering::Acquire) {
        // Flush any pushed server messages (announcements, invs, etc.).
        while let Ok(pushed) = push_rx.try_recv() {
            if !write_wire(&mut s, &pushed, net) {
                return;
            }
        }

        let msg = match read_wire_timeout(&mut s, net) {
            None => continue,
            Some(Err(())) => return,
            Some(Ok(m)) => m,
        };

        match msg {
            Message::VerAck | Message::GetAddr => {}
            Message::Ping(p) => {
                if !write_wire(
                    &mut s,
                    &Message::Pong(dcroxide_wire::MsgPong { nonce: p.nonce }),
                    net,
                ) {
                    return;
                }
            }
            Message::SendHeaders => {
                state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .sendheaders_seen = true;
            }
            Message::GetInitState(_) => {
                let reply = Message::InitState(MsgInitState {
                    block_hashes: Vec::new(),
                    vote_hashes: Vec::new(),
                    tspend_hashes: Vec::new(),
                });
                if !write_wire(&mut s, &reply, net) {
                    return;
                }
            }
            Message::GetHeaders(gh) => {
                let hdrs = {
                    let st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut start_idx = 0usize;
                    let genesis = simnet_params().genesis_hash;
                    for loc in &gh.0.block_locator_hashes {
                        if *loc == genesis {
                            start_idx = 0;
                            break;
                        }
                        if let Some(pos) = st.chain.iter().position(|b| b.hash == *loc) {
                            start_idx = pos + 1;
                            break;
                        }
                    }
                    let mut out: Vec<BlockHeader> = Vec::new();
                    for b in st.chain[start_idx..].iter().take(2000) {
                        out.push(b.header);
                        if gh.0.hash_stop != Hash::ZERO && b.hash == gh.0.hash_stop {
                            break;
                        }
                    }
                    if st.behavior.corrupt_pow_headers && !out.is_empty() {
                        // Set impossible difficulty target so PoW check fails.
                        out[0].bits = 0x0101_0000;
                    }
                    out
                };
                if !write_wire(&mut s, &Message::Headers(MsgHeaders { headers: hdrs }), net) {
                    return;
                }
            }
            Message::GetCFsV2(req) => {
                let (stall, corrupt, batch) = {
                    let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    let stall = st.behavior.stall_cfilters;
                    let corrupt = st.behavior.corrupt_cfilters;
                    let mut out = Vec::new();
                    if let (Some(s_idx), Some(e_idx)) = (
                        st.chain.iter().position(|b| b.hash == req.start_hash),
                        st.chain.iter().position(|b| b.hash == req.end_hash),
                    ) {
                        for i in s_idx..=e_idx {
                            let b = st.chain[i].clone();
                            st.cfilter_requests.push(b.hash);
                            let data = if corrupt {
                                FilterV2::new(
                                    blockcf2::B,
                                    blockcf2::M,
                                    blockcf2::key(&b.header.merkle_root),
                                    &[b"bogus-script-commitment-mismatch"],
                                )
                                .unwrap()
                                .bytes()
                                .to_vec()
                            } else {
                                b.filter.bytes().to_vec()
                            };
                            out.push(MsgCFilterV2 {
                                block_hash: b.hash,
                                data,
                                proof_index: 0,
                                proof_hashes: Vec::new(),
                            });
                        }
                    }
                    (stall, corrupt, out)
                };
                let _ = corrupt;
                if stall {
                    continue; // Intentionally stall to trigger watchdog!
                }
                if !batch.is_empty()
                    && !write_wire(
                        &mut s,
                        &Message::CFiltersV2(MsgCFiltersV2 { cfilters: batch }),
                        net,
                    )
                {
                    return;
                }
            }
            Message::GetCFilterV2(req) => {
                let (stall, maybe_cf) = {
                    let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.cfilter_requests.push(req.block_hash);
                    let stall = st.behavior.stall_cfilters;
                    let corrupt = st.behavior.corrupt_cfilters;
                    let cf = st.by_hash.get(&req.block_hash).map(|b| {
                        let data = if corrupt {
                            FilterV2::new(
                                blockcf2::B,
                                blockcf2::M,
                                blockcf2::key(&b.header.merkle_root),
                                &[b"bogus-script-commitment-mismatch"],
                            )
                            .unwrap()
                            .bytes()
                            .to_vec()
                        } else {
                            b.filter.bytes().to_vec()
                        };
                        MsgCFilterV2 {
                            block_hash: b.hash,
                            data,
                            proof_index: 0,
                            proof_hashes: Vec::new(),
                        }
                    });
                    (stall, cf)
                };
                if stall {
                    continue;
                }
                if let Some(cf) = maybe_cf
                    && !write_wire(&mut s, &Message::CFilterV2(cf), net)
                {
                    return;
                }
            }
            Message::GetData(gd) => {
                let mut not_found = Vec::new();
                for iv in gd.inv_list {
                    if iv.inv_type == InvType::BLOCK {
                        let maybe_b = state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .by_hash
                            .get(&iv.hash)
                            .map(|b| b.block.clone());
                        if let Some(blk) = maybe_b {
                            if !write_wire(&mut s, &Message::Block(blk), net) {
                                return;
                            }
                        } else {
                            not_found.push(iv);
                        }
                    } else if iv.inv_type == InvType::TX {
                        let maybe_tx = state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .mempool_txs
                            .get(&iv.hash)
                            .cloned();
                        if let Some(tx) = maybe_tx {
                            if !write_wire(&mut s, &Message::Tx(tx), net) {
                                return;
                            }
                        } else {
                            not_found.push(iv);
                        }
                    } else if iv.inv_type == InvType::MIX {
                        let maybe_mix = state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .mix_msgs
                            .get(&iv.hash)
                            .cloned();
                        if let Some(mix_msg) = maybe_mix {
                            if !write_wire(&mut s, &mix_msg, net) {
                                return;
                            }
                        } else {
                            not_found.push(iv);
                        }
                    } else {
                        not_found.push(iv);
                    }
                }
                if !not_found.is_empty()
                    && !write_wire(
                        &mut s,
                        &Message::NotFound(MsgNotFound {
                            inv_list: not_found,
                        }),
                        net,
                    )
                {
                    return;
                }
            }
            Message::Inv(inv) => {
                let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                for iv in inv.inv_list {
                    st.received_invs.push(iv.hash);
                }
            }
            Message::Tx(tx) => {
                state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .received_txs
                    .push(tx.tx_hash());
            }
            _ => {}
        }
    }
}

fn create_simnet_wallet(
    dir: &std::path::Path,
    seed: [u8; 32],
    birth: Option<BirthState>,
) -> Arc<Wallet> {
    let params = simnet_params();
    let store = Arc::new(Store::create(&dir.join("wallet.db")).unwrap());
    let mut rng = ProcessRandom;
    purse_wallet::create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(&seed),
        &mut rng,
        &Limits::DEFAULT,
    )
    .unwrap();
    let wallet = Arc::new(
        Wallet::open(
            store,
            params,
            b"pub",
            WalletConfig {
                gap_limit: 20,
                account_gap_limit: 10,
                ..WalletConfig::default()
            },
            Box::new(ProcessRandom),
            Limits::DEFAULT,
        )
        .unwrap(),
    );
    if let Some(bs) = birth {
        wallet.set_birth_state(&bs).unwrap();
    }
    wallet
}

fn fast_syncer(
    wallet: Arc<Wallet>,
    dir: &std::path::Path,
    peers: Vec<String>,
    cfg: SyncerConfig,
) -> Arc<Syncer> {
    let book = Arc::new(AddrBook::new(dir, None));
    let lp = LocalPeer::with_config(
        wallet.chain_params(),
        book,
        None,
        PeerConfig {
            stall_timeout: Duration::from_secs(5),
            handshake_read_timeout: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            pong_timeout: Duration::from_secs(5),
            ..PeerConfig::default()
        },
    );
    let s = Syncer::with_config(wallet, lp, None, cfg);
    s.set_persistent_peers(peers);
    s
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    pred()
}

fn acct0_total(wallet: &Wallet, confirms: i32) -> Amount {
    wallet
        .account_balances(confirms)
        .unwrap()
        .into_iter()
        .find(|b| b.account == 0)
        .map_or(Amount(0), |b| b.total)
}

#[test]
fn initial_sync_discovery_rescan_steady_state_and_relay() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x11u8; 32];
    let bg = Ctx::background();

    // Pre-derive external addresses 0, 1, 2 from a scratch wallet with the same
    // seed so the restored wallet must discover them via SPV cfilters!
    let scratch_dir = tempfile::tempdir().unwrap();
    let scratch = create_simnet_wallet(scratch_dir.path(), seed, None);
    scratch.unlock(b"priv", None).unwrap();
    let addr0 = scratch
        .new_external_address(&bg, 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    let addr1 = scratch
        .new_external_address(&bg, 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    let addr2 = scratch
        .new_external_address(&bg, 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    let addr3 = scratch
        .new_external_address(&bg, 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    drop(scratch);

    // Mine a 24-block simnet chain with wallet txs at blocks 5 and 12.
    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=24u32 {
        let extra = match h {
            5 => vec![pay_tx(&addr0, 200_000_000, 1)],
            12 => vec![pay_tx(&addr1, 300_000_000, 2)],
            _ => Vec::new(),
        };
        let blk = mine_simnet_block(&prev, 10, extra, h);
        prev = blk.header;
        chain.push(blk);
    }

    let mut peer1 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer2 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    wallet.unlock(b"priv", None).unwrap();

    let cfg = SyncerConfig {
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![peer1.addr_string(), peer2.addr_string()],
        cfg,
    );

    let synced_flag = Arc::new(AtomicBool::new(false));
    let tip_events = Arc::new(AtomicUsize::new(0));
    let mempool_events = Arc::new(AtomicUsize::new(0));
    let sf = Arc::clone(&synced_flag);
    let te = Arc::clone(&tip_events);
    let me = Arc::clone(&mempool_events);
    syncer.set_notifications(Some(Notifications {
        synced: Some(Arc::new(move |v| sf.store(v, Ordering::SeqCst))),
        tip_changed: Some(Arc::new(move |_hdr, _depth, _txs| {
            te.fetch_add(1, Ordering::SeqCst);
        })),
        mempool_txs: Some(Arc::new(move |_txs| {
            me.fetch_add(1, Ordering::SeqCst);
        })),
        ..Notifications::default()
    }));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(15), || synced_flag
            .load(Ordering::SeqCst)),
        "syncer did not reach synced state"
    );
    assert_eq!(wallet.main_chain_tip().1, 24);
    assert_eq!(acct0_total(&wallet, 1), Amount(500_000_000));
    assert!(
        wait_until(Duration::from_secs(5), || peer1.sendheaders_seen()
            && peer2.sendheaders_seen()),
        "both peers should enter sendheaders mode"
    );
    let snaps = syncer.peer_info_snapshots();
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0].version, PVER);
    assert_eq!(snaps[0].services, "00000001");

    // Steady-state pushed header: block 25 paying 150_000_000 to addr2.
    let blk25 = mine_simnet_block(&prev, 10, vec![pay_tx(&addr2, 150_000_000, 3)], 25);
    peer1.add_block(blk25.clone());
    peer2.add_block(blk25.clone());
    peer1.push(Message::Headers(MsgHeaders {
        headers: vec![blk25.header],
    }));

    assert!(
        wait_until(Duration::from_secs(5), || wallet.main_chain_tip().1 == 25),
        "steady-state block 25 not connected"
    );
    assert!(
        wait_until(Duration::from_secs(5), || tip_events.load(Ordering::SeqCst)
            >= 1),
        "steady-state block 25 did not emit tip_changed notification"
    );
    assert_eq!(acct0_total(&wallet, 1), Amount(650_000_000));

    // Steady-state mempool tx inv -> wallet fetches and records unmined tx.
    let unmined_tx = pay_tx(&addr3, 40_000_000, 4);
    let unmined_hash = unmined_tx.tx_hash();
    peer1.add_mempool_tx(unmined_tx.clone());
    peer1.push(Message::Inv(MsgInv {
        inv_list: vec![InvVect {
            inv_type: InvType::TX,
            hash: unmined_hash,
        }],
    }));
    assert!(
        wait_until(Duration::from_secs(5), || mempool_events
            .load(Ordering::SeqCst)
            >= 1),
        "unmined tx inv was not processed"
    );
    assert_eq!(acct0_total(&wallet, 0), Amount(690_000_000));

    // Publish a non-relevant transaction -> syncer announces inv to both peers.
    let pub_tx = pay_tx(&addr3, 12_345, 77);
    let pub_hash = pub_tx.tx_hash();
    syncer.publish_transactions(&ctx, &[pub_tx]).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            peer1
                .state
                .lock()
                .unwrap()
                .received_invs
                .contains(&pub_hash)
                && peer2
                    .state
                    .lock()
                    .unwrap()
                    .received_invs
                    .contains(&pub_hash)
        }),
        "publish_transactions did not reach all peers"
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer1.shutdown();
    peer2.shutdown();
}

#[test]
fn steady_state_reorg_and_loss_of_all_peers_teardown() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x22u8; 32];

    let scratch_dir = tempfile::tempdir().unwrap();
    let scratch = create_simnet_wallet(scratch_dir.path(), seed, None);
    scratch.unlock(b"priv", None).unwrap();
    let addr0 = scratch
        .new_external_address(&Ctx::background(), 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    drop(scratch);

    // Branch A: heights 1..=12, block 11 pays 100_000_000.
    let mut chain_a = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=12u32 {
        let extra = if h == 11 {
            vec![pay_tx(&addr0, 100_000_000, 11)]
        } else {
            Vec::new()
        };
        let blk = mine_simnet_block(&prev, 10, extra, h);
        prev = blk.header;
        chain_a.push(blk);
    }

    // Branch B forks after height 10: heights 11..=13 (strictly more work),
    // block 12 pays 250_000_000.
    let mut chain_b = chain_a[..10].to_vec();
    let mut prev_b = chain_b[9].header;
    let b11 = mine_simnet_block(&prev_b, 12, Vec::new(), 111);
    prev_b = b11.header;
    let b12 = mine_simnet_block(&prev_b, 12, vec![pay_tx(&addr0, 250_000_000, 112)], 112);
    prev_b = b12.header;
    let b13 = mine_simnet_block(&prev_b, 12, Vec::new(), 113);
    chain_b.push(b11.clone());
    chain_b.push(b12.clone());
    chain_b.push(b13.clone());

    let mut peer = FakePeerHandle::spawn(chain_a, PeerBehavior::default());

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    wallet.unlock(b"priv", None).unwrap();

    let cfg = SyncerConfig {
        require_tip_agreement: false,
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![peer.addr_string()],
        cfg,
    );

    let reorg_depth_seen = Arc::new(AtomicUsize::new(0));
    let rd = Arc::clone(&reorg_depth_seen);
    let synced_flag = Arc::new(AtomicBool::new(false));
    let sf = Arc::clone(&synced_flag);
    syncer.set_notifications(Some(Notifications {
        synced: Some(Arc::new(move |v| sf.store(v, Ordering::SeqCst))),
        tip_changed: Some(Arc::new(move |_hdr, depth, _txs| {
            if depth > 0 {
                rd.store(depth as usize, Ordering::SeqCst);
            }
        })),
        ..Notifications::default()
    }));

    let (ctx, _cancel) = Ctx::background().with_cancel();
    let (wrapped_ctx, _wcancel) = syncer.wrap_context(&ctx);
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(wait_until(Duration::from_secs(10), || {
        synced_flag.load(Ordering::SeqCst) && peer.sendheaders_seen()
    }));
    assert_eq!(wallet.main_chain_tip().1, 12);
    assert_eq!(acct0_total(&wallet, 1), Amount(100_000_000));

    // Push competing Branch B -> reorg of depth 2!
    peer.replace_chain(chain_b);
    peer.push(Message::Headers(MsgHeaders {
        headers: vec![b11.header, b12.header, b13.header],
    }));

    assert!(wait_until(Duration::from_secs(5), || {
        wallet.main_chain_tip().1 == 13 && reorg_depth_seen.load(Ordering::SeqCst) == 2
    }));
    assert_eq!(wallet.main_chain_tip().0, b13.hash);
    // Branch A's detached tx (100_000_000) moves back to unmined while Branch B's
    // confirmed tx (250_000_000) is spendable at 1 confirmation.
    let bal_reorg = wallet
        .account_balances(1)
        .unwrap()
        .into_iter()
        .find(|b| b.account == 0)
        .unwrap();
    assert_eq!(bal_reorg.spendable, Amount(250_000_000));
    assert_eq!(bal_reorg.total, Amount(350_000_000));

    // Now drop the sole peer after synced -> Syncer::run MUST exit with Kind::NoPeers
    // and wrapped_ctx MUST cancel!
    peer.shutdown();
    for rp in syncer.get_remote_peers().into_values() {
        rp.disconnect(None);
    }

    let err = run_handle.join().unwrap().unwrap_err();
    assert!(err.is_kind(Kind::NoPeers), "expected NoPeers, got {err:?}");
    assert!(!synced_flag.load(Ordering::SeqCst));
    assert!(wrapped_ctx.is_done());
}

#[test]
fn adversarial_corrupt_cfilter_and_bad_pow_disconnected_honest_peer_completes() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x33u8; 32];

    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=10u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    // Subcase A: single peer serving invalid PoW headers MUST be disconnected.
    {
        let mut bad_pow_peer = FakePeerHandle::spawn(
            chain.clone(),
            PeerBehavior {
                corrupt_pow_headers: true,
                ..PeerBehavior::default()
            },
        );
        let dir_a = tempfile::tempdir().unwrap();
        let wallet_a = create_simnet_wallet(dir_a.path(), seed, None);
        let cfg = SyncerConfig {
            require_tip_agreement: false,
            max_backoff_override: Some(Duration::from_millis(80)),
            ..SyncerConfig::default()
        };
        let syncer_a = fast_syncer(
            Arc::clone(&wallet_a),
            dir_a.path(),
            vec![bad_pow_peer.addr_string()],
            cfg,
        );
        let (ctx, cancel) = Ctx::background().with_cancel();
        let s_bg = Arc::clone(&syncer_a);
        let c_bg = ctx.clone();
        let run_h = thread::spawn(move || s_bg.run(&c_bg));
        assert!(
            wait_until(Duration::from_secs(10), || {
                bad_pow_peer.disconnect_count.load(Ordering::Acquire) > 0
            }),
            "bad-PoW peer was not disconnected"
        );
        assert_eq!(wallet_a.main_chain_tip().1, 0);
        cancel.cancel();
        let _ = run_h.join().unwrap();
        bad_pow_peer.shutdown();
    }

    // Subcase B: corrupt-cfilter peer starts corrupt -> gets disconnected on
    // commitment proof check; once repaired/replaced by honest peer, sync finishes!
    let mut bad_cf_peer = FakePeerHandle::spawn(
        chain.clone(),
        PeerBehavior {
            corrupt_cfilters: true,
            ..PeerBehavior::default()
        },
    );
    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let cfg = SyncerConfig {
        require_tip_agreement: false,
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![bad_cf_peer.addr_string()],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(10), || {
            bad_cf_peer.disconnect_count.load(Ordering::Acquire) > 0
        }),
        "corrupt-cfilter peer was not disconnected"
    );
    // Now switch peer to honest responses on reconnect -> sync completes cleanly.
    bad_cf_peer
        .state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .behavior
        .corrupt_cfilters = false;

    assert!(
        wait_until(Duration::from_secs(15), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 10
        }),
        "syncer did not finish sync after honest peer reconnected"
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    bad_cf_peer.shutdown();
}

#[test]
fn adr0019_below_birthday_skips_initial_cfilters_and_rescan_fetches_on_demand() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x44u8; 32];

    let scratch_dir = tempfile::tempdir().unwrap();
    let scratch = create_simnet_wallet(scratch_dir.path(), seed, None);
    scratch.unlock(b"priv", None).unwrap();
    let addr0 = scratch
        .new_external_address(&Ctx::background(), 0, purse_wallet::GapPolicy::Ignore)
        .unwrap()
        .address()
        .clone();
    drop(scratch);

    // Mine 20 blocks: tx below birthday at block 5 (70_000_000), tx above
    // birthday at block 17 (130_000_000).
    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=20u32 {
        let extra = match h {
            5 => vec![pay_tx(&addr0, 70_000_000, 5)],
            17 => vec![pay_tx(&addr0, 130_000_000, 17)],
            _ => Vec::new(),
        };
        let blk = mine_simnet_block(&prev, 10, extra, h);
        prev = blk.header;
        chain.push(blk);
    }

    let mut peer = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());

    // Set resolved height birthday at height 14 (blocks 1..14 need NO cfilters
    // during initial sync per ADR-0019 FB1 / ADR-0014 S15).
    let birth = BirthState {
        hash: Hash32([0u8; 32]),
        height: 14,
        time: 0,
        set_from_height: true,
        set_from_time: false,
    };
    let wallet = create_simnet_wallet(tmp.path(), seed, Some(birth));
    wallet.unlock(b"priv", None).unwrap();

    let cfg = SyncerConfig {
        require_tip_agreement: false,
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![peer.addr_string()],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(15), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 20
        }),
        "birthday wallet failed to sync"
    );

    // Initial sync MUST NOT have fetched cfilters for heights 1..14, and store
    // MUST NOT hold cfilters below height 14!
    let initial_cf_reqs = peer.cfilter_requests();
    for h in 1..14usize {
        let blk_hash = chain[h - 1].hash;
        assert!(
            !initial_cf_reqs.contains(&blk_hash),
            "ADR-0019 FB1 violation: initial sync fetched cfilter for below-birthday height {h}"
        );
        assert!(
            wallet.cfilter_v2(&blk_hash).is_err(),
            "ADR-0019 violation: store kept cfilter below birthday height {h}"
        );
    }
    for h in 14..=20usize {
        assert!(
            wallet.cfilter_v2(&chain[h - 1].hash).is_ok(),
            "store missing cfilter at/above birthday height {h}"
        );
    }
    // Only block 17 (above birthday) was seen during initial sync.
    assert_eq!(acct0_total(&wallet, 1), Amount(130_000_000));

    // Now run an explicit rescan from height 1 (ADR-0019 FB2): Syncer::rescan
    // fetches below-birthday cfilters on demand, verifies commitments, finds
    // block 5's tx, and STILL does not persist below-birthday cfilters!
    wallet.rescan_from_height(&ctx, &*syncer, 1).unwrap();
    assert_eq!(acct0_total(&wallet, 1), Amount(200_000_000));
    for h in 1..14usize {
        assert!(
            wallet.cfilter_v2(&chain[h - 1].hash).is_err(),
            "ADR-0019 FB2 violation: on-demand rescan persisted below-birthday filter at height {h}"
        );
    }

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer.shutdown();
}

#[test]
fn cfilter_watchdog_recovers_after_stall_and_straggler_disconnected() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x55u8; 32];

    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=12u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    // Peer 1 starts stalled on cfilters (triggers short 250 ms watchdog),
    // then un-stalls so the invalidated pipeline retries and completes!
    let mut peer = FakePeerHandle::spawn(
        chain.clone(),
        PeerBehavior {
            stall_cfilters: true,
            ..PeerBehavior::default()
        },
    );
    // Straggler peer advertising height 2 (will be disconnected once tip > 8).
    let mut straggler = FakePeerHandle::spawn(
        chain[..2].to_vec(),
        PeerBehavior {
            advertised_height_override: Some(2),
            ..PeerBehavior::default()
        },
    );

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let cfg = SyncerConfig {
        require_tip_agreement: false,
        cfilter_watchdog: Duration::from_millis(250),
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        // List honest peer first so a slow runner cannot complete a 2-block
        // initial sync against `straggler` before `peer` finishes its handshake.
        vec![peer.addr_string(), straggler.addr_string()],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    // Wait until `peer` has received a stalled cfilter request, then wait past
    // the 250 ms watchdog so at least one watchdog cycle fires before unstalling.
    assert!(
        wait_until(Duration::from_secs(5), || {
            !peer
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .cfilter_requests
                .is_empty()
        }),
        "peer never received initial cfilter request"
    );
    thread::sleep(Duration::from_millis(350));
    peer.state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .behavior
        .stall_cfilters = false;

    assert!(
        wait_until(Duration::from_secs(15), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 12
        }),
        "syncer did not recover after cfilter watchdog"
    );
    assert!(
        wait_until(Duration::from_secs(5), || {
            straggler.disconnect_count.load(Ordering::Acquire) > 0
        }),
        "straggler peer was not disconnected"
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer.shutdown();
    straggler.shutdown();
}

#[test]
fn pipelined_multi_batch_sync_keeps_healthy_peers_and_deduplicates_cfilters() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x66u8; 32];

    // 4,050-block simnet chain -> 3 authentic Decred `getheaders` batches
    // (2000 + 2000 + 50) across 2 healthy peers. Exercises multi-batch
    // Stage 1->2 pipelining and `disconnect_stragglers` when an earlier-batch
    // peer has `last_height = 2000 < tip_height - 6` while `initial_height = 4050`.
    let mut chain = Vec::with_capacity(4050);
    let mut prev = params.genesis_block.header;
    for h in 1..=4050u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let mut peer1 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer2 = FakePeerHandle::spawn(chain, PeerBehavior::default());

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let cfg = SyncerConfig {
        header_pipeline_depth: 4,
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![peer1.addr_string(), peer2.addr_string()],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(30), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 4050
        }),
        "multi-batch pipelined sync did not reach height 4050"
    );

    // Regression 1: neither healthy peer was falsely disconnected by
    // `disconnect_stragglers` despite earlier batches setting `last_height` < tip - 6.
    assert_eq!(
        peer1.disconnect_count.load(Ordering::Acquire),
        0,
        "healthy peer1 was unexpectedly disconnected during multi-batch sync"
    );
    assert_eq!(
        peer2.disconnect_count.load(Ordering::Acquire),
        0,
        "healthy peer2 was unexpectedly disconnected during multi-batch sync"
    );

    // Regression 2: Stage 1->2 prefix trimming ensures each block's cfilter is
    // requested at most once across pipelined batches (exact count == 4050).
    let total_cf_reqs = peer1.cfilter_requests().len() + peer2.cfilter_requests().len();
    assert_eq!(
        total_cf_reqs, 4050,
        "expected exactly 4050 unique cfilter requests across 3 pipelined batches, got {total_cf_reqs}"
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer1.shutdown();
    peer2.shutdown();
}

#[test]
fn steady_state_announcement_recovers_after_cfilter_stall_without_poisoning_sidechain() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x77u8; 32];

    let mut chain = Vec::with_capacity(6);
    let mut prev = params.genesis_block.header;
    for h in 1..=6u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let mut peer = FakePeerHandle::spawn(chain[..2].to_vec(), PeerBehavior::default());
    // Second peer stays at height 2 so disconnecting `peer` does not drop
    // peer count to 0 (which intentionally tears down `Syncer::run`).
    let mut keepalive = FakePeerHandle::spawn(chain[..2].to_vec(), PeerBehavior::default());
    let wallet = create_simnet_wallet(tmp.path(), seed, None);

    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(
        wallet.chain_params(),
        book,
        None,
        PeerConfig {
            stall_timeout: Duration::from_millis(400),
            handshake_read_timeout: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            pong_timeout: Duration::from_secs(5),
            ..PeerConfig::default()
        },
    );
    let cfg = SyncerConfig {
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = Syncer::with_config(Arc::clone(&wallet), lp, None, cfg);
    syncer.set_persistent_peers(vec![peer.addr_string(), keepalive.addr_string()]);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(10), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 2 && peer.sendheaders_seen()
        }),
        "syncer did not reach initial steady state at height 2"
    );

    // Extend peer to height 6 while stalling its cfilter replies, then announce
    // headers 3..=6. The first steady-state `handle_block_announcements` will
    // stall and fail; pruning `best` out of the sidechain forest ensures the
    // reconnected peer's `headers_async` retry attaches blocks 3..=6 cleanly.
    let blk3_hash = chain[2].hash;
    {
        let mut st = peer.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.behavior.stall_cfilters = true;
    }
    peer.replace_chain(chain.clone());
    let announced: Vec<BlockHeader> = chain[2..].iter().map(|b| b.header).collect();
    peer.push(Message::Headers(MsgHeaders { headers: announced }));

    assert!(
        wait_until(Duration::from_secs(5), || {
            peer.cfilter_requests().contains(&blk3_hash)
        }),
        "peer never received steady-state cfilter request for block 3"
    );
    assert!(
        wait_until(Duration::from_secs(5), || {
            peer.disconnect_count.load(Ordering::Acquire) > 0
        }),
        "stalled peer was not disconnected after steady-state cfilter timeout"
    );
    peer.state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .behavior
        .stall_cfilters = false;

    assert!(
        wait_until(Duration::from_secs(10), || {
            wallet.main_chain_tip().1 == 6
        }),
        "wallet remained stuck at height {} after steady-state cfilter stall",
        wallet.main_chain_tip().1
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer.shutdown();
    keepalive.shutdown();
}

#[test]
fn handle_mix_invs_deduplicates_missing_prs() {
    use dcroxide_wire::{MsgMixKeyExchange, MsgMixPairReq};
    use purse_errors::AnyError;
    use purse_spv::{SpvMixAcceptError, SpvMixingHook};

    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x44u8; 32];
    let params = simnet_params();
    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=2u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let id_a = [0x02u8; 33];
    let id_b = [0x03u8; 33];
    let pr1 = Message::MixPairReq(MsgMixPairReq {
        signature: [0u8; 64],
        identity: id_a,
        expiry: 100,
        mix_amount: 1 << 20,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1 << 22,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    });
    let pr2 = Message::MixPairReq(MsgMixPairReq {
        signature: [0u8; 64],
        identity: id_b,
        expiry: 101,
        mix_amount: 1 << 20,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1 << 22,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    });
    let pr1_hash = pr1.mix_hash().unwrap().unwrap();
    let pr2_hash = pr2.mix_hash().unwrap().unwrap();

    // Two distinct KEs referencing the SAME missing pr1_hash, plus one KE referencing pr2_hash.
    let ke1 = Message::MixKeyExchange(Box::new(MsgMixKeyExchange {
        signature: [0u8; 64],
        identity: id_a,
        session_id: [0x11; 32],
        epoch: 1_760_000_000,
        run: 0,
        pos: 0,
        ecdh: [0u8; 33],
        pqpk: [0u8; 1218],
        commitment: [0x01; 32],
        seen_prs: vec![pr1_hash],
    }));
    let ke2 = Message::MixKeyExchange(Box::new(MsgMixKeyExchange {
        signature: [0u8; 64],
        identity: id_a,
        session_id: [0x22; 32],
        epoch: 1_760_000_000,
        run: 0,
        pos: 1,
        ecdh: [0u8; 33],
        pqpk: [0u8; 1218],
        commitment: [0x02; 32],
        seen_prs: vec![pr1_hash],
    }));
    let ke3 = Message::MixKeyExchange(Box::new(MsgMixKeyExchange {
        signature: [0u8; 64],
        identity: id_b,
        session_id: [0x33; 32],
        epoch: 1_760_000_000,
        run: 0,
        pos: 0,
        ecdh: [0u8; 33],
        pqpk: [0u8; 1218],
        commitment: [0x03; 32],
        seen_prs: vec![pr2_hash],
    }));
    let ke1_hash = ke1.mix_hash().unwrap().unwrap();
    let ke2_hash = ke2.mix_hash().unwrap().unwrap();
    let ke3_hash = ke3.mix_hash().unwrap().unwrap();

    struct MockMixHook {
        missing_by_ke: HashMap<Hash, Hash>,
        accepted_prs: Arc<Mutex<Vec<Hash>>>,
    }

    impl SpvMixingHook for MockMixHook {
        fn mixing_enabled(&self) -> bool {
            true
        }

        fn mix_message(&self, _hash: &Hash) -> Result<Message, AnyError> {
            Err(AnyError::new("not found"))
        }

        fn accept_mix_message_by_source(
            &self,
            msg: &Message,
            _source_id: u64,
        ) -> Result<(), SpvMixAcceptError> {
            let h = msg.mix_hash().unwrap().unwrap();
            if let Some(&missing_pr) = self.missing_by_ke.get(&h) {
                return Err(SpvMixAcceptError::MissingOwnPr {
                    missing_pr,
                    err: AnyError::new("missing own pr"),
                });
            }
            if matches!(msg, Message::MixPairReq(_)) {
                self.accepted_prs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(h);
            }
            Ok(())
        }
    }

    let accepted_prs = Arc::new(Mutex::new(Vec::new()));
    let mut missing_by_ke = HashMap::new();
    missing_by_ke.insert(ke1_hash, pr1_hash);
    missing_by_ke.insert(ke2_hash, pr1_hash);
    missing_by_ke.insert(ke3_hash, pr2_hash);

    let mut peer = FakePeerHandle::spawn(chain, PeerBehavior::default());
    {
        let mut st = peer.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.mix_msgs.insert(ke1_hash, ke1);
        st.mix_msgs.insert(ke2_hash, ke2);
        st.mix_msgs.insert(ke3_hash, ke3);
        st.mix_msgs.insert(pr1_hash, pr1);
        st.mix_msgs.insert(pr2_hash, pr2);
    }

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(
        wallet.chain_params(),
        book,
        None,
        PeerConfig {
            stall_timeout: Duration::from_secs(2),
            handshake_read_timeout: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            pong_timeout: Duration::from_secs(5),
            ..PeerConfig::default()
        },
    );
    let syncer = Syncer::with_config(Arc::clone(&wallet), lp, None, SyncerConfig::default());
    syncer.set_mixing_hook(Some(Arc::new(MockMixHook {
        missing_by_ke,
        accepted_prs: Arc::clone(&accepted_prs),
    })));
    syncer.set_persistent_peers(vec![peer.addr_string()]);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(10), || {
            syncer.synced_status().0 && peer.sendheaders_seen()
        }),
        "syncer did not reach steady state"
    );

    // Announce [ke1, ke3, ke2]: ke1 and ke2 both report MissingOwnPr(pr1_hash).
    peer.push(Message::Inv(MsgInv {
        inv_list: vec![
            InvVect {
                inv_type: InvType::MIX,
                hash: ke1_hash,
            },
            InvVect {
                inv_type: InvType::MIX,
                hash: ke3_hash,
            },
            InvVect {
                inv_type: InvType::MIX,
                hash: ke2_hash,
            },
        ],
    }));

    assert!(
        wait_until(Duration::from_secs(3), || {
            let got = accepted_prs.lock().unwrap_or_else(PoisonError::into_inner);
            got.contains(&pr1_hash) && got.contains(&pr2_hash)
        }),
        "both missing PRs must be recovered despite duplicate MissingOwnPr hashes; accepted={:?}",
        accepted_prs.lock().unwrap_or_else(PoisonError::into_inner)
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer.shutdown();
}

#[test]
fn handle_mix_invs_deduplicates_duplicate_hashes_and_refetches_seen_missing_pr() {
    use dcroxide_wire::{MsgMixKeyExchange, MsgMixPairReq};
    use purse_errors::AnyError;
    use purse_spv::{SpvMixAcceptError, SpvMixingHook};
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x45u8; 32];
    let params = simnet_params();
    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=2u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let id_a = [0x02u8; 33];
    let pr1 = Message::MixPairReq(MsgMixPairReq {
        signature: [0u8; 64],
        identity: id_a,
        expiry: 100,
        mix_amount: 1 << 20,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1 << 22,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    });
    let pr1_hash = pr1.mix_hash().unwrap().unwrap();
    let ke1 = Message::MixKeyExchange(Box::new(MsgMixKeyExchange {
        signature: [0u8; 64],
        identity: id_a,
        session_id: [0x11; 32],
        epoch: 1_760_000_000,
        run: 0,
        pos: 0,
        ecdh: [0u8; 33],
        pqpk: [0u8; 1218],
        commitment: [0x01; 32],
        seen_prs: vec![pr1_hash],
    }));
    let ke1_hash = ke1.mix_hash().unwrap().unwrap();

    struct RefetchHook {
        pr1_hash: Hash,
        ke1_hash: Hash,
        pr_accepts: Arc<AtomicUsize>,
    }

    impl SpvMixingHook for RefetchHook {
        fn mixing_enabled(&self) -> bool {
            true
        }

        fn mix_message(&self, _hash: &Hash) -> Result<Message, AnyError> {
            Err(AnyError::new("not found"))
        }

        fn accept_mix_message_by_source(
            &self,
            msg: &Message,
            _source_id: u64,
        ) -> Result<(), SpvMixAcceptError> {
            let h = msg.mix_hash().unwrap().unwrap();
            if h == self.ke1_hash {
                return Err(SpvMixAcceptError::MissingOwnPr {
                    missing_pr: self.pr1_hash,
                    err: AnyError::new("evicted pr"),
                });
            }
            if h == self.pr1_hash {
                self.pr_accepts.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    let pr_accepts = Arc::new(AtomicUsize::new(0));
    let mut peer = FakePeerHandle::spawn(chain, PeerBehavior::default());
    {
        let mut st = peer.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.mix_msgs.insert(pr1_hash, pr1);
        st.mix_msgs.insert(ke1_hash, ke1);
    }

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(
        wallet.chain_params(),
        book,
        None,
        PeerConfig {
            stall_timeout: Duration::from_secs(2),
            handshake_read_timeout: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            pong_timeout: Duration::from_secs(5),
            ..PeerConfig::default()
        },
    );
    let syncer = Syncer::with_config(Arc::clone(&wallet), lp, None, SyncerConfig::default());
    syncer.set_mixing_hook(Some(Arc::new(RefetchHook {
        pr1_hash,
        ke1_hash,
        pr_accepts: Arc::clone(&pr_accepts),
    })));
    syncer.set_persistent_peers(vec![peer.addr_string()]);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(10), || {
            syncer.synced_status().0 && peer.sendheaders_seen()
        }),
        "syncer did not reach steady state"
    );

    // Step 1: announce pr1 so `seen_mix_msgs` records it.
    peer.push(Message::Inv(MsgInv {
        inv_list: vec![InvVect {
            inv_type: InvType::MIX,
            hash: pr1_hash,
        }],
    }));
    assert!(
        wait_until(Duration::from_secs(3), || {
            pr_accepts.load(Ordering::SeqCst) == 1
        }),
        "initial pr1 must be accepted and marked seen"
    );

    // Step 2: announce DUPLICATE [ke1, ke1] in one inv (Q41), and have ke1
    // trigger MissingOwnPr(pr1) even though pr1 is already in seen_mix_msgs (Q42).
    peer.push(Message::Inv(MsgInv {
        inv_list: vec![
            InvVect {
                inv_type: InvType::MIX,
                hash: ke1_hash,
            },
            InvVect {
                inv_type: InvType::MIX,
                hash: ke1_hash,
            },
        ],
    }));
    assert!(
        wait_until(Duration::from_secs(3), || {
            pr_accepts.load(Ordering::SeqCst) == 2
        }),
        "duplicate inv hash must deduplicate and MissingOwnPr must bypass seen_mix_msgs (got {})",
        pr_accepts.load(Ordering::SeqCst)
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer.shutdown();
}

#[test]
fn publish_mix_messages_succeeds_when_one_peer_disconnects() {
    use dcroxide_wire::MsgMixPairReq;
    use purse_wallet::MixMessage;

    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x46u8; 32];
    let params = simnet_params();
    let mut chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=2u32 {
        let blk = mine_simnet_block(&prev, 10, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let mut peer1 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer2 = FakePeerHandle::spawn(chain, PeerBehavior::default());

    let wallet = create_simnet_wallet(tmp.path(), seed, None);
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(
        wallet.chain_params(),
        book,
        None,
        PeerConfig {
            stall_timeout: Duration::from_secs(2),
            handshake_read_timeout: Duration::from_secs(3),
            ping_interval: Duration::from_secs(60),
            pong_timeout: Duration::from_secs(5),
            ..PeerConfig::default()
        },
    );
    let syncer = Syncer::with_config(Arc::clone(&wallet), lp, None, SyncerConfig::default());
    syncer.set_persistent_peers(vec![peer1.addr_string(), peer2.addr_string()]);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(10), || {
            let (synced, count) = syncer.synced_status();
            synced && count == 2
        }),
        "syncer did not connect to both peers"
    );

    // Tear down peer2 so one peer fails while peer1 stays live.
    peer2.shutdown();

    let pr = MsgMixPairReq {
        signature: [0u8; 64],
        identity: [0x02u8; 33],
        expiry: 100,
        mix_amount: 1 << 20,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1 << 22,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    };
    let pr_hash = pr.mix_hash().unwrap();
    syncer
        .publish_mix_messages(&ctx, &[MixMessage::PairReq(pr)])
        .expect("publish_mix_messages must succeed when at least one peer accepts the inv");

    assert!(
        wait_until(Duration::from_secs(3), || {
            peer1
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .received_invs
                .contains(&pr_hash)
        }),
        "live peer1 must still receive the mix inv"
    );

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer1.shutdown();
}

#[test]
fn stage2_resets_resolved_birth_height_on_pipeline_invalidation() {
    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x66u8; 32];

    // 1. Unit check for PendingBoth (set_from_height=true, height=4; set_from_time=true,
    //    resolves at height 9): updated resolved_birth_height must be capped at b.height (4).
    let mut pb_headers = Vec::new();
    let mut prev_pb = params.genesis_block.header;
    for h in 1..=12u32 {
        let blk = mine_simnet_block(&prev_pb, 10, Vec::new(), h);
        prev_pb = blk.header;
        pb_headers.push(blk.header);
    }
    let pb_birth = BirthState {
        hash: Hash32([0u8; 32]),
        height: 4,
        time: i64::from(pb_headers[8].timestamp), // height 10 resolves -> parent is height 9
        set_from_height: true,
        set_from_time: true,
    };
    let (mask1, rbh1) = purse_spv::compute_cfilter_need_mask(Some(&pb_birth), None, &pb_headers);
    assert_eq!(
        rbh1,
        Some(4),
        "PendingBoth resolved height must be capped by b.height=4"
    );
    assert!(mask1[3], "height 4 must need cfilter in first batch");
    let (mask2, _) = purse_spv::compute_cfilter_need_mask(Some(&pb_birth), rbh1, &pb_headers);
    assert!(
        mask2[3] && mask2[4] && mask2[8],
        "PendingBoth subsequent batch must not drop cfilters between b.height and time-resolved height"
    );

    // 2. End-to-end Stage 2 invalidation check:
    //    Time birthday at genesis + 55.
    //    - Bad chain A (10 blocks, advertised height 15, corrupt_cfilters=true):
    //      blocks 1..8 step by 5s (h8 = genesis+40), block 9 steps by 25s (h9 = genesis+65 > b.time)
    //      -> resolves birthday at height 8! Stage 3 rejects corrupt cfilter, disconnects bad_peer,
    //      and increments inv_gen.
    //    - Honest chain B (12 blocks, honest):
    //      blocks 1..3 step by 10s (h3 = genesis+30), block 4 steps by 35s (h4 = genesis+65 > b.time)
    //      -> resolves birthday at height 3!
    //    Stage 2 must reset resolved_birth_height on inv_gen advance so honest_peer is NOT
    //    disconnected for missing filters 3..7.
    let birth_time = i64::from(params.genesis_block.header.timestamp) + 55;
    let mut chain_a = Vec::new();
    let mut prev_a = params.genesis_block.header;
    for h in 1..=10u32 {
        let delta = if h == 9 { 25 } else { 5 };
        let blk = mine_simnet_block(&prev_a, delta, Vec::new(), h);
        prev_a = blk.header;
        chain_a.push(blk);
    }

    let mut chain_b = Vec::new();
    let mut prev_b = params.genesis_block.header;
    for h in 1..=12u32 {
        let delta = if h == 4 { 35 } else { 10 };
        let blk = mine_simnet_block(&prev_b, delta, Vec::new(), h);
        prev_b = blk.header;
        chain_b.push(blk);
    }

    let mut bad_peer = FakePeerHandle::spawn(
        chain_a,
        PeerBehavior {
            corrupt_cfilters: true,
            advertised_height_override: Some(15),
            ..PeerBehavior::default()
        },
    );
    let mut honest_peer = FakePeerHandle::spawn(chain_b.clone(), PeerBehavior::default());

    let birth = BirthState {
        hash: Hash32([0u8; 32]),
        height: 0,
        time: birth_time,
        set_from_height: false,
        set_from_time: true,
    };
    let wallet = create_simnet_wallet(tmp.path(), seed, Some(birth));
    let cfg = SyncerConfig {
        require_tip_agreement: false,
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![bad_peer.addr_string(), honest_peer.addr_string()],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(15), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 12
        }),
        "syncer did not recover onto honest peer chain B (tip={:?}, bad_dc={}, honest_dc={})",
        wallet.main_chain_tip(),
        bad_peer.disconnect_count.load(Ordering::Acquire),
        honest_peer.disconnect_count.load(Ordering::Acquire),
    );
    assert_eq!(
        honest_peer.disconnect_count.load(Ordering::Acquire),
        0,
        "honest peer must not be disconnected due to stale resolved_birth_height"
    );
    for h in 3..=12usize {
        assert!(
            wallet.cfilter_v2(&chain_b[h - 1].hash).is_ok(),
            "missing cfilter at honest birthday-or-above height {h}"
        );
    }

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    bad_peer.shutdown();
    honest_peer.shutdown();
}

#[test]
fn s8_parallel_anchor_header_streams_and_untrusted_anchor_hint_safety() {
    let tmp = tempfile::tempdir().unwrap();
    let seed = [0x91u8; 32];
    let params = simnet_params();

    // Build a 4,200-block chain (> 2 getheaders batches of 2,000) so S8 anchor
    // prefetch streams activate above `tip + 2,000`.
    let mut chain = Vec::with_capacity(4_200);
    let mut prev = params.genesis_block.header;
    for h in 1..=4_200u32 {
        let blk = mine_simnet_block(&prev, 1, Vec::new(), h);
        prev = blk.header;
        chain.push(blk);
    }

    let anchor_2500_hash = chain[2_499].hash;
    let anchor_3100_hash = chain[3_099].hash;
    let bogus_anchor_hash = Hash([0xee; 32]);

    let mut peer1 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer2 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer3 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());
    let mut peer4 = FakePeerHandle::spawn(chain.clone(), PeerBehavior::default());

    let birth = BirthState {
        hash: Hash32([0u8; 32]),
        height: 4_190,
        time: 0,
        set_from_height: true,
        set_from_time: false,
    };
    let wallet = create_simnet_wallet(tmp.path(), seed, Some(birth));
    wallet.unlock(b"priv", None).unwrap();

    // Include one bogus unlinked anchor hint (height 2,100) alongside two
    // valid non-2000-aligned anchor hints (heights 2,500 and 3,100, only 600
    // blocks apart below peer tip 4,200). S8 must treat anchors strictly as
    // locator hints, never pass a below-tip `hash_stop` that would trigger
    // `peer sent too few headers`, never cancel in-flight `GetHeaders` on
    // Stream 0 completion, and link + validate prefetched segments seamlessly.
    let cfg = SyncerConfig {
        header_anchors_override: Some(vec![
            (2_100, bogus_anchor_hash),
            (2_500, anchor_2500_hash),
            (3_100, anchor_3100_hash),
        ]),
        max_backoff_override: Some(Duration::from_millis(50)),
        ..SyncerConfig::default()
    };
    let syncer = fast_syncer(
        Arc::clone(&wallet),
        tmp.path(),
        vec![
            peer1.addr_string(),
            peer2.addr_string(),
            peer3.addr_string(),
            peer4.addr_string(),
        ],
        cfg,
    );

    let (ctx, cancel) = Ctx::background().with_cancel();
    let s_bg = Arc::clone(&syncer);
    let c_bg = ctx.clone();
    let run_handle = thread::spawn(move || s_bg.run(&c_bg));

    assert!(
        wait_until(Duration::from_secs(20), || {
            syncer.synced_status().0 && wallet.main_chain_tip().1 == 4_200
        }),
        "S8 parallel anchor sync did not reach height 4,200 (tip={:?})",
        wallet.main_chain_tip()
    );
    for (idx, p) in [&peer1, &peer2, &peer3, &peer4].iter().enumerate() {
        assert_eq!(
            p.disconnect_count.load(Ordering::Acquire),
            0,
            "peer {} unexpectedly disconnected during S8 sync",
            idx + 1
        );
    }

    // Also exercise multi-peer sliding-window `NetworkBackend::cfilters_v2`
    // across 350 below-birthday blocks (> 3 chunks of 100 filters).
    let below_hashes: Vec<Hash> = chain[0..350].iter().map(|b| b.hash).collect();
    let proofs = purse_wallet::NetworkBackend::cfilters_v2(&*syncer, &ctx, &below_hashes)
        .expect("sliding-window cfilters_v2");
    assert_eq!(proofs.len(), 350);
    for (blk, fp) in chain[0..350].iter().zip(proofs.iter()) {
        assert_eq!(fp.filter.bytes(), blk.filter.bytes());
    }

    cancel.cancel();
    let _ = run_handle.join().unwrap();
    peer1.shutdown();
    peer2.shutdown();
    peer3.shutdown();
    peer4.shutdown();
}
