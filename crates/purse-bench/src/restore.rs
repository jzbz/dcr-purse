// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 5 restore workloads (ADR-0014 Phase 5 row: discovery, rescan,
//! discovery + rescan from genesis, and peak memory on a mainnet-scale
//! scripted backend served from memory), mirroring
//! `tools/oracle/cmd/bench/restore.go` input-for-input and check-for-check.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut, TxSerializeType,
};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, e};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START, HdVersions};
use purse_snacl::Limits;
use purse_store::{Hash32, HeaderBytes, Store};
use purse_testutil::{SplitMix64, hex};
use purse_udb::addrmgr::ChainParams;
use purse_udb::txstore::TxStore;
use purse_wallet::{
    Cancel, Config as WalletConfig, Ctx, FilterProof, MixMessage, NetworkBackend,
    OfflineNetworkBackend, ProcessRandom, RescanSave, Wallet, match_cfilters_v2_into,
};
use sha2::{Digest, Sha256};

use crate::harness::Harness;

/// Number of main-chain blocks in the restore benchmark (500 in smoke mode).
pub fn restore_block_count(smoke: bool) -> u32 {
    if smoke { 500 } else { 50_000 }
}

/// Number of wallet transactions distributed across the chain (20 in smoke mode).
pub fn restore_tx_count(smoke: bool) -> u32 {
    if smoke { 20 } else { 200 }
}

fn restore_targets(smoke: bool) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    if smoke {
        for i in 0..8 {
            out.push((0, 0, i));
        }
        for i in 0..4 {
            out.push((0, 1, i));
        }
        for i in 0..5 {
            out.push((1, 0, i));
        }
        for i in 0..3 {
            out.push((1, 1, i));
        }
        return out;
    }
    for i in 0..25 {
        out.push((0, 0, i));
    }
    for i in 0..15 {
        out.push((0, 1, i));
    }
    for i in 0..15 {
        out.push((1, 0, i));
    }
    for i in 0..10 {
        out.push((1, 1, i));
    }
    for i in 0..10 {
        out.push((2, 0, i));
    }
    for i in 0..5 {
        out.push((2, 1, i));
    }
    out
}

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn p2pkh_script(pub_key: &[u8], params: &Params) -> Vec<u8> {
    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(pub_key), params)
        .expect("20-byte hash")
        .payment_script()
        .1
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

struct WatchedState {
    wallet: Option<Arc<Wallet>>,
    scripts: Vec<Vec<u8>>,
    seen: HashSet<Vec<u8>>,
}

/// In-memory SPV-style [`NetworkBackend`] for the Phase 5 restore benchmarks.
/// Non-wallet false-positive blocks are synthesized on demand from their
/// header, and [`Self::rescan`] applies ADR-0014 R4 (single read transaction
/// per batch via [`Wallet::load_main_chain_cfilters`]) and R3 (parallel
/// `matches_any` across CPU cores via `std::thread::scope`).
struct RestoreBackend {
    params: Params,
    wallet_blocks: HashMap<Hash, MsgBlock>,
    headers: Vec<BlockHeader>, // 1-indexed by height (0 = genesis)
    hash_to_height: HashMap<Hash, u32>,
    watched: RwLock<WatchedState>,
}

impl RestoreBackend {
    fn new(
        params: Params,
        wallet_blocks: HashMap<Hash, MsgBlock>,
        headers: Vec<BlockHeader>,
        hash_to_height: HashMap<Hash, u32>,
    ) -> Self {
        Self {
            params,
            wallet_blocks,
            headers,
            hash_to_height,
            watched: RwLock::new(WatchedState {
                wallet: None,
                scripts: Vec::new(),
                seen: HashSet::new(),
            }),
        }
    }

    fn attach_wallet(&self, w: Option<Arc<Wallet>>) {
        let mut st = self.watched.write().expect("watched lock");
        st.wallet = w;
        st.scripts.clear();
        st.seen.clear();
    }
}

impl NetworkBackend for RestoreBackend {
    fn blocks(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            if let Some(blk) = self.wallet_blocks.get(h) {
                out.push(blk.clone());
                continue;
            }
            if *h == self.params.genesis_hash {
                out.push(self.params.genesis_block.clone());
                continue;
            }
            let Some(&ht) = self.hash_to_height.get(h) else {
                return Err(e!(Kind::NotExist, format!("missing block {h}")).into());
            };
            out.push(MsgBlock {
                header: self.headers[ht as usize],
                transactions: Vec::new(),
                stransactions: Vec::new(),
            });
        }
        Ok(out)
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        Err(e!(Kind::NotExist, "not implemented").into())
    }

    fn publish_transactions(&self, _ctx: &Ctx, _txs: &[MsgTx]) -> Result<(), AnyError> {
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        let mut st = self.watched.write().expect("watched lock");
        if reload {
            st.scripts.clear();
            st.seen.clear();
        }
        for a in addrs {
            let (_, scr) = a.payment_script();
            if st.seen.insert(scr.clone()) {
                st.scripts.push(scr);
            }
        }
        Ok(())
    }

    fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        if blocks.is_empty() {
            return Ok(());
        }
        let (w, scripts) = {
            let st = self.watched.read().expect("watched lock");
            let Some(w) = st.wallet.clone() else {
                return Ok(());
            };
            if st.scripts.is_empty() {
                return Ok(());
            }
            (w, st.scripts.clone())
        };

        // ADR-0014 R4: load the entire batch's cfilters in one read transaction.
        let filters = w.load_main_chain_cfilters(
            ctx,
            &OfflineNetworkBackend,
            &blocks[0],
            true,
            blocks.len(),
        )?;
        let refs: Vec<&[u8]> = scripts.iter().map(Vec::as_slice).collect();

        // ADR-0014 R3: parallel fast MatchAny across CPU cores in exact block order.
        let mut matched = Vec::new();
        match_cfilters_v2_into(&filters, None, &refs, &mut matched);

        for bh in matched {
            if let Some(blk) = self.wallet_blocks.get(&bh)
                && !blk.transactions.is_empty()
            {
                save(&bh, &blk.transactions)?;
            }
        }
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(0))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, (self.headers.len() - 1) as i32)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        Ctx::with_cancel(ctx)
    }
}

fn read_linux_proc_status_kib() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let mut rss_anon = None;
    let mut vm_hwm = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("RssAnon:") {
            rss_anon = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            vm_hwm = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    rss_anon.map(|a| (a, vm_hwm))
}

struct RssSampler {
    stop: Arc<AtomicBool>,
    peak_anon: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RssSampler {
    fn start() -> Option<Self> {
        let (start_anon, _) = read_linux_proc_status_kib()?;
        let stop = Arc::new(AtomicBool::new(false));
        let peak_anon = Arc::new(AtomicU64::new(start_anon));
        let stop_bg = Arc::clone(&stop);
        let peak_bg = Arc::clone(&peak_anon);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                if let Some((cur, _)) = read_linux_proc_status_kib() {
                    peak_bg.fetch_max(cur, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        Some(Self {
            stop,
            peak_anon,
            handle: Some(handle),
        })
    }

    fn finish(mut self) -> (u64, u64) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let (end_anon, end_hwm) = read_linux_proc_status_kib().unwrap_or((0, 0));
        let peak = self.peak_anon.load(Ordering::Relaxed).max(end_anon);
        (peak, end_hwm)
    }
}

fn restore_discovery_summary(w: &Wallet) -> String {
    let ct = w.coin_type().expect("coin_type");
    let mut accts = w.accounts().expect("accounts").accounts;
    accts.sort_by_key(|a| a.properties.account_number);
    let mut parts = Vec::with_capacity(accts.len() + 1);
    parts.push(format!("ct={ct}"));
    for a in accts {
        parts.push(format!(
            "{}:{}:{}:{}",
            a.properties.account_number,
            String::from_utf8_lossy(&a.properties.account_name),
            a.properties.last_used_external_index,
            a.properties.last_used_internal_index,
        ));
    }
    parts.join("|")
}

fn restore_rescan_summary(w: &Wallet) -> String {
    let (tip_hash, tip_height) = w.main_chain_tip();
    let rp = w.rescan_point().expect("rescan_point");
    let rp_str = rp.map_or_else(|| "none".to_owned(), |h| h.to_string());
    let mut bals = w.account_balances(1).expect("balances");
    bals.sort_by_key(|b| b.account);
    let mut parts = Vec::with_capacity(bals.len() + 1);
    parts.push(format!("tip={tip_height}:{tip_hash}:rp={rp_str}"));
    for b in bals {
        parts.push(format!("{}:{}:{}", b.account, b.total.0, b.spendable.0));
    }
    parts.join("|")
}

/// Runs the Phase 5 `restore.*` workloads (`restore.discovery`,
/// `restore.rescan`, `restore.discovery_rescan`).
pub fn run<W: Write>(bench: &mut Harness<W>) {
    if !bench.any_selected(&[
        "restore.discovery",
        "restore.rescan",
        "restore.discovery_rescan",
    ]) {
        return;
    }

    let smoke = bench.config().smoke;
    let params = simnet_params();
    let chain = ChainParams::from(&params);
    let seed: Vec<u8> = (0..32u8).map(|i| 0x55 + i).collect();
    let n_blocks = restore_block_count(smoke);
    let n_txs = restore_tx_count(smoke);
    let step = n_blocks / n_txs;

    // Derive deterministic SLIP0044 payment target scripts.
    let versions = HdVersions {
        private: params.hd_private_key_id,
        public: params.hd_public_key_id,
    };
    let master = ExtendedKey::new_master(&seed, &versions).expect("master");
    let purpose = master.child(HARDENED_KEY_START | 44).expect("purpose");
    let coin_key = purpose
        .child(HARDENED_KEY_START | params.slip0044_coin_type)
        .expect("coin");

    let mut acct_branches: HashMap<u32, [ExtendedKey; 2]> = HashMap::new();
    let targets = restore_targets(smoke);
    let mut target_scripts = Vec::with_capacity(targets.len());
    for &(acct, branch, idx) in &targets {
        let branches = acct_branches.entry(acct).or_insert_with(|| {
            let ak = coin_key
                .child(HARDENED_KEY_START | acct)
                .expect("acct")
                .neuter();
            [ak.child(0).expect("ext"), ak.child(1).expect("int")]
        });
        let ck = branches[branch as usize].child(idx).expect("child");
        target_scripts.push(p2pkh_script(ck.serialized_pub_key(), &params));
    }

    // Build N deterministic blocks + v2 committed filters and write base.redb once.
    let dir = TempDir::new("purse-bench-restore");
    let base_db_path = dir.path().join("base.redb");
    let tx_store = TxStore::new(&chain).expect("txstore");
    let mut headers = vec![zero_header(); (n_blocks + 1) as usize];
    headers[0] = params.genesis_block.header;
    let mut hash_to_height = HashMap::with_capacity(n_blocks as usize);
    let mut wallet_blocks = HashMap::with_capacity(n_txs as usize);

    let mut fix_hash = Sha256::new();
    fix_hash.update(params.genesis_hash.0);

    {
        let store = Store::create(&base_db_path).expect("create base store");
        let mut rng_init = ProcessRandom;
        purse_wallet::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&seed),
            &mut rng_init,
            &Limits::DEFAULT,
        )
        .expect("create wallet");

        let mut rng = SplitMix64(0x7265_7374_6f72_6505);
        let mut prev_hash = params.genesis_hash;
        let mut prev_time = params.genesis_block.header.timestamp;
        let mut pay_idx: u32 = 0;

        const BATCH_SIZE: usize = 2000;
        let mut batch: Vec<(BlockHeader, Hash, Vec<u8>)> = Vec::with_capacity(BATCH_SIZE);

        let flush_batch = |batch: &mut Vec<(BlockHeader, Hash, Vec<u8>)>| {
            if batch.is_empty() {
                return;
            }
            store
                .update(|dbtx| -> Result<(), AnyError> {
                    for (hdr, bh, cf_bytes) in batch.iter() {
                        tx_store.extend_main_chain(
                            dbtx,
                            &HeaderBytes(hdr.serialize()),
                            &Hash32(bh.0),
                            Some(cf_bytes.as_slice()),
                        )?;
                    }
                    Ok(())
                })
                .expect("flush base batch");
            batch.clear();
        };

        let mut noise_buf = [[0u8; 25]; 8];
        for buf in &mut noise_buf {
            buf[0] = 0x76;
            buf[1] = 0xa9;
            buf[2] = 0x14;
            buf[23] = 0x88;
            buf[24] = 0xac;
        }
        for h in 1..=n_blocks {
            let mut merkle_raw = [0u8; 32];
            rng.fill(&mut merkle_raw);
            let merkle_root = Hash(merkle_raw);

            for buf in &mut noise_buf {
                rng.fill(&mut buf[3..23]);
            }
            let mut scripts: Vec<&[u8]> = Vec::with_capacity(9);
            for buf in &noise_buf {
                scripts.push(buf.as_slice());
            }

            let mut wallet_tx: Option<MsgTx> = None;
            if h.is_multiple_of(step) && pay_idx < n_txs {
                let scr = &target_scripts[(pay_idx as usize) % target_scripts.len()];
                let amt = 100_000i64 + i64::from(pay_idx) * 1_000;
                let mut prev_tx_hash = [0u8; 32];
                prev_tx_hash[0] = pay_idx as u8;
                prev_tx_hash[1] = (pay_idx >> 8) as u8;
                prev_tx_hash[2] = 0xaa;
                let tx = MsgTx {
                    ser_type: TxSerializeType::Full,
                    version: 1,
                    tx_in: vec![TxIn {
                        previous_out_point: OutPoint {
                            hash: Hash(prev_tx_hash),
                            index: 0,
                            tree: 0,
                        },
                        sequence: u32::MAX,
                        value_in: amt + 10_000,
                        block_height: 0,
                        block_index: 0,
                        signature_script: Vec::new(),
                    }],
                    tx_out: vec![TxOut {
                        value: amt,
                        version: 0,
                        pk_script: scr.clone(),
                    }],
                    lock_time: 0,
                    expiry: 0,
                };
                scripts.push(scr.as_slice());
                wallet_tx = Some(tx);
                pay_idx += 1;
            }

            let key = blockcf2::key(&merkle_root);
            let cf = FilterV2::new(blockcf2::B, blockcf2::M, key, &scripts).expect("filter");
            let mut hdr = zero_header();
            hdr.version = 1;
            hdr.vote_bits = 1;
            hdr.prev_block = prev_hash;
            hdr.merkle_root = merkle_root;
            hdr.stake_root = cf.hash();
            hdr.height = h;
            hdr.bits = params.pow_limit_bits;
            hdr.timestamp = prev_time + 60;
            hdr.nonce = h;
            let bh = hdr.block_hash();

            headers[h as usize] = hdr;
            hash_to_height.insert(bh, h);
            prev_hash = bh;
            prev_time = hdr.timestamp;

            if let Some(tx) = wallet_tx {
                let txh = tx.tx_hash();
                fix_hash.update(txh.0);
                wallet_blocks.insert(
                    bh,
                    MsgBlock {
                        header: hdr,
                        transactions: vec![tx],
                        stransactions: Vec::new(),
                    },
                );
            }
            if h == 1 || h == n_blocks || h.is_multiple_of(5000) {
                fix_hash.update(bh.0);
                fix_hash.update(cf.bytes());
            }

            batch.push((hdr, bh, cf.bytes().to_vec()));
            if batch.len() == BATCH_SIZE {
                flush_batch(&mut batch);
            }
        }
        flush_batch(&mut batch);
    }

    bench.check("restore.fixture_sha256", hex(&fix_hash.finalize()));

    let backend = Arc::new(RestoreBackend::new(
        params.clone(),
        wallet_blocks,
        headers,
        hash_to_height,
    ));
    let ctx = Ctx::background();

    let open_cloned = |template: &Path, tag: &str| -> (Arc<Wallet>, PathBuf) {
        let p = dir.path().join(format!("{tag}.redb"));
        std::fs::copy(template, &p).expect("copy template db");
        let store = Arc::new(Store::open(&p).expect("open cloned store"));
        let cfg = WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            ..WalletConfig::default()
        };
        let w = Arc::new(
            Wallet::open(
                store,
                params.clone(),
                b"public",
                cfg,
                Box::new(ProcessRandom),
                Limits::DEFAULT,
            )
            .expect("open wallet"),
        );
        w.unlock(b"private", None).expect("unlock");
        backend.attach_wallet(Some(Arc::clone(&w)));
        (w, p)
    };

    // Build discovered.redb template once and emit CHECK lines.
    let discovered_db_path = dir.path().join("discovered.redb");
    {
        std::fs::copy(&base_db_path, &discovered_db_path).expect("copy base -> discovered");
        let store = Arc::new(Store::open(&discovered_db_path).expect("open discovered"));
        let cfg = WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            ..WalletConfig::default()
        };
        let w = Arc::new(
            Wallet::open(
                store,
                params.clone(),
                b"public",
                cfg,
                Box::new(ProcessRandom),
                Limits::DEFAULT,
            )
            .expect("open discovered wallet"),
        );
        w.unlock(b"private", None).expect("unlock");
        backend.attach_wallet(Some(Arc::clone(&w)));
        w.discover_active_addresses(&ctx, backend.as_ref(), &params.genesis_hash, true, 20)
            .expect("discover check");
        bench.check("restore.discovery_state", restore_discovery_summary(&w));
        backend.attach_wallet(None);
    }
    {
        let (w, p) = open_cloned(&discovered_db_path, "check-rescan");
        w.load_active_data_filters(&ctx, backend.as_ref(), true)
            .expect("load filters check");
        w.rescan_from_height(&ctx, backend.as_ref(), 0)
            .expect("rescan check");
        bench.check("restore.rescan_state", restore_rescan_summary(&w));
        backend.attach_wallet(None);
        drop(w);
        let _ = std::fs::remove_file(&p);
    }

    // 1. restore.discovery
    bench.bench_once_with_setup(
        "restore.discovery",
        |tag| open_cloned(&base_db_path, tag),
        |(w, _), _| {
            w.discover_active_addresses(&ctx, backend.as_ref(), &params.genesis_hash, true, 20)
                .expect("discover");
            u64::from(w.coin_type().expect("ct"))
        },
        |(w, p)| {
            backend.attach_wallet(None);
            drop(w);
            let _ = std::fs::remove_file(&p);
        },
    );

    // 2. restore.rescan
    bench.bench_once_with_setup(
        "restore.rescan",
        |tag| {
            let (w, p) = open_cloned(&discovered_db_path, tag);
            w.load_active_data_filters(&ctx, backend.as_ref(), true)
                .expect("load filters");
            (w, p)
        },
        |(w, _), _| {
            w.rescan_from_height(&ctx, backend.as_ref(), 0)
                .expect("rescan");
            w.main_chain_tip().1 as u64
        },
        |(w, p)| {
            backend.attach_wallet(None);
            drop(w);
            let _ = std::fs::remove_file(&p);
        },
    );

    // 3. restore.discovery_rescan (with Linux RssAnon peak sampling on rep 0).
    let mem_result: Mutex<Option<(u64, u64)>> = Mutex::new(None);
    bench.bench_once_with_setup(
        "restore.discovery_rescan",
        |tag| {
            let (w, p) = open_cloned(&base_db_path, tag);
            let sampler = if tag.ends_with("-r0") {
                RssSampler::start()
            } else {
                None
            };
            (w, p, sampler)
        },
        |(w, _, _), _| {
            w.discover_active_addresses(&ctx, backend.as_ref(), &params.genesis_hash, true, 20)
                .expect("discover");
            w.load_active_data_filters(&ctx, backend.as_ref(), true)
                .expect("load filters");
            w.rescan_from_height(&ctx, backend.as_ref(), 0)
                .expect("rescan");
            w.main_chain_tip().1 as u64
        },
        |(w, p, sampler)| {
            if let Some(s) = sampler {
                *mem_result.lock().expect("mem lock") = Some(s.finish());
            }
            backend.attach_wallet(None);
            drop(w);
            let _ = std::fs::remove_file(&p);
        },
    );
    if let Some((peak_anon, vm_hwm)) = *mem_result.lock().expect("mem lock") {
        bench.meta("restore_peak_rss_anon_kib", peak_anon);
        bench.meta("restore_vm_hwm_kib", vm_hwm);
    }
}
