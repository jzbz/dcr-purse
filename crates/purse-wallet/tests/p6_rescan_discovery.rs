// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Integration tests for Phase 5 Slice P6 (`Rescan`, `RescanFromHeight`,
//! `RescanProgressFromHeight`, `RescanFilter`, `DiscoverActiveAddresses` in
//! both exists-address-index and cfilter modes, ADR-0019 FB2 below-birthday
//! on-demand filter fetch, OQ2 (b), OQ3 (b), OQ4 (a), OQ10 (b), OQ12 item 4,
//! and legacy-to-SLIP0044 coin type auto-upgrade).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and amounts"
)]

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::{Address, new_address_pub_key_ecdsa_secp256k1_v0_raw};
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut,
};
use purse_chain::{BlockNode, SidechainForest};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, e};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_store::{BirthState, Hash32, HeaderBytes};
use purse_udb::addrmgr::{ChainParams, DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH, INTERNAL_BRANCH};
use purse_wallet::{
    Cancel, Ctx, FilterProof, GapPolicy, MixMessage, NetworkBackend, RescanFilter, RescanSave,
    UsedAddressesQuerier, derive_branches, derive_child_address,
};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn make_child_header(prev: &BlockHeader, bits: u32, nonce: u32, time_delta: u32) -> BlockHeader {
    let mut h = zero_header();
    h.version = 1;
    h.vote_bits = 1;
    h.prev_block = prev.block_hash();
    h.height = prev.height + 1;
    h.timestamp = prev.timestamp + time_delta;
    h.bits = bits;
    h.nonce = nonce;
    h
}

fn pay_tx(outputs: &[(&Address, i64)], lock_time: u32) -> MsgTx {
    let total_out: i64 = outputs.iter().map(|(_, v)| *v).sum();
    MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([(lock_time & 0xff) as u8; 32]),
                index: lock_time,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: total_out + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: outputs
            .iter()
            .map(|(addr, v)| {
                let (_, pk_script) = addr.payment_script();
                TxOut {
                    value: *v,
                    version: 0,
                    pk_script,
                }
            })
            .collect(),
        lock_time,
        expiry: 0,
    }
}

struct NoPrevScripts;
impl blockcf2::PrevScripter for NoPrevScripts {
    fn prev_script(&self, _outpoint: &OutPoint) -> Option<(u16, &[u8])> {
        Some((0, &[]))
    }
}

fn make_block_with_filter(mut header: BlockHeader, txs: Vec<MsgTx>) -> (MsgBlock, FilterV2) {
    let mut block = MsgBlock {
        header,
        transactions: txs,
        stransactions: Vec::new(),
    };
    let cf = blockcf2::regular(&block, &NoPrevScripts).expect("regular filter");
    // Commit cfilter v2 hash into stake_root (valid inclusion proof with
    // proof_index = 0, proof = []).
    header.stake_root = cf.hash();
    block.header = header;
    (block, cf)
}

/// In-memory mock backend supporting `blocks`, `cfilters_v2`, `rescan`, and
/// optionally `UsedAddressesQuerier`.
struct MockDiscoveryBackend {
    blocks: HashMap<Hash, MsgBlock>,
    filters: HashMap<Hash, FilterProof>,
    rescan_txs: HashMap<Hash, Vec<MsgTx>>,
    used_addrs: Option<HashSet<String>>,
    rescan_batches: Mutex<Vec<Vec<Hash>>>,
    cfilter_requests: Mutex<Vec<Vec<Hash>>>,
    block_requests: Mutex<Vec<Vec<Hash>>>,
}

impl MockDiscoveryBackend {
    fn new() -> Self {
        Self {
            blocks: HashMap::new(),
            filters: HashMap::new(),
            rescan_txs: HashMap::new(),
            used_addrs: None,
            rescan_batches: Mutex::new(Vec::new()),
            cfilter_requests: Mutex::new(Vec::new()),
            block_requests: Mutex::new(Vec::new()),
        }
    }

    fn insert_block(&mut self, block: MsgBlock, cf: FilterV2) {
        let bh = block.header.block_hash();
        let fp = FilterProof {
            filter: cf,
            proof_index: 0,
            proof: Vec::new(),
        };
        self.filters.insert(bh, fp);
        self.blocks.insert(bh, block);
    }
}

impl UsedAddressesQuerier for MockDiscoveryBackend {
    fn used_addresses(&self, ctx: &Ctx, addrs: &[Address]) -> Result<Vec<bool>, AnyError> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        let set = self.used_addrs.as_ref().expect("used_addrs");
        Ok(addrs.iter().map(|a| set.contains(&a.encode())).collect())
    }
}

impl NetworkBackend for MockDiscoveryBackend {
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        self.block_requests
            .lock()
            .unwrap()
            .push(block_hashes.to_vec());
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let b = self
                .blocks
                .get(h)
                .ok_or_else(|| AnyError::from(e!(Kind::NotExist, "missing mock block")))?;
            out.push(b.clone());
        }
        Ok(out)
    }

    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        self.cfilter_requests
            .lock()
            .unwrap()
            .push(block_hashes.to_vec());
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let fp = self
                .filters
                .get(h)
                .ok_or_else(|| AnyError::from(e!(Kind::NotExist, "missing mock cfilter")))?;
            out.push(fp.clone());
        }
        Ok(out)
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
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        self.rescan_batches.lock().unwrap().push(blocks.to_vec());
        for bh in blocks {
            if let Some(txs) = self.rescan_txs.get(bh) {
                save(bh, txs)?;
            }
        }
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(0))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 0)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }

    fn used_addresses_querier(&self) -> Option<&dyn UsedAddressesQuerier> {
        self.used_addrs
            .as_ref()
            .map(|_| self as &dyn UsedAddressesQuerier)
    }
}

/// Derive the SLIP0044 (or legacy) coin-type master xpriv for a seed on simnet.
fn derive_addr_from_seed(
    seed: &[u8],
    coin_type: u32,
    acct: u32,
    branch: u32,
    child: u32,
) -> Address {
    let params = simnet_params();
    let master = ExtendedKey::new_master(seed, &params).expect("master");
    let purpose = master.child(HARDENED_KEY_START + 44).expect("purpose");
    let ct = purpose.child(HARDENED_KEY_START + coin_type).expect("ct");
    let acct_k = ct.child(HARDENED_KEY_START + acct).expect("acct");
    let (ext, int) = derive_branches(&acct_k.neuter()).expect("branches");
    let br = if branch == EXTERNAL_BRANCH {
        &ext
    } else {
        &int
    };
    derive_child_address(br, child, &params).expect("child addr")
}

#[test]
fn rescan_filter_addresses_and_outpoints() {
    let params = simnet_params();
    let seed = [0x11u8; 32];
    let w = support::test_wallet(params.clone(), support::basic_config(), Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");

    let xaddr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");
    let p2pkh = xaddr.address().clone();
    let p2pk = new_address_pub_key_ecdsa_secp256k1_v0_raw(xaddr.pub_key(), &params).expect("p2pk");
    let p2sh = Address::ScriptHashV0 {
        net_id: params.script_hash_addr_id,
        hash: [0xab; 20],
    };

    let op0 = OutPoint {
        hash: Hash::from([0x01; 32]),
        index: 0,
        tree: 0,
    };
    let op1 = OutPoint {
        hash: Hash::from([0x01; 32]),
        index: 0,
        tree: 1,
    };

    let mut f = RescanFilter::new(&[p2pkh.clone(), p2sh.clone()], &[op0]);
    assert!(f.exists_address(&p2pkh));
    // Compressed P2PK matches when its P2PKH hash160 is in the filter.
    assert!(f.exists_address(&p2pk));
    assert!(f.exists_address(&p2sh));
    assert!(f.exists_unspent_outpoint(&op0));
    assert!(!f.exists_unspent_outpoint(&op1));

    f.add_address(&p2pk);
    f.remove_address(&p2pkh);
    assert!(!f.exists_address(&p2pkh));
    assert!(f.exists_address(&p2pk));
    f.remove_address(&p2pk);
    assert!(!f.exists_address(&p2pk));

    f.remove_address(&p2sh);
    assert!(!f.exists_address(&p2sh));

    f.add_unspent_outpoint(op1);
    assert!(f.exists_unspent_outpoint(&op1));
    f.remove_unspent_outpoint(&op0);
    assert!(!f.exists_unspent_outpoint(&op0));
}

#[test]
fn rescan_from_height_progress_and_batching() {
    let params = simnet_params();
    let seed = [0x22u8; 32];
    let w = support::test_wallet(params.clone(), support::basic_config(), Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    let addr0 = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");

    // Extend main chain by 2,005 blocks (> maxBlocksPerRescan = 2,000).
    let bits = params.pow_limit_bits;
    let empty_cf = FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[])
        .expect("empty cf")
        .bytes()
        .to_vec();
    let mut headers = Vec::with_capacity(2005);
    let mut prev = params.genesis_block.header;
    for i in 1..=2005u32 {
        let h = make_child_header(&prev, bits, i, 60);
        headers.push(h);
        prev = h;
    }
    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for h in &headers {
                let bh = h.block_hash();
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    Some(&empty_cf),
                )?;
            }
            Ok(())
        })
        .expect("extend 2005");

    let tx1 = pay_tx(&[(addr0.address(), 100_000)], 1);
    let tx2 = pay_tx(&[(addr0.address(), 250_000)], 2);
    let tx3 = pay_tx(&[(addr0.address(), 400_000)], 3);

    let mut backend = MockDiscoveryBackend::new();
    backend
        .rescan_txs
        .insert(headers[0].block_hash(), vec![tx1.clone()]);
    backend
        .rescan_txs
        .insert(headers[1499].block_hash(), vec![tx2.clone()]);
    backend
        .rescan_txs
        .insert(headers[2004].block_hash(), vec![tx3.clone()]);

    let (tx_ch, rx_ch) = std::sync::mpsc::channel();
    w.rescan_progress_from_height(&ctx, &backend, 0, tx_ch);

    let progress: Vec<i32> = rx_ch
        .into_iter()
        .map(|p| {
            assert!(p.err.is_none(), "unexpected progress error: {:?}", p.err);
            p.scanned_through
        })
        .collect();
    // Batch 1 covers heights [0..1999] (genesis skipped -> scanned [1..=1999],
    // scanned_through = 1999); batch 2 covers [2000..=2005].
    assert_eq!(progress, vec![1999, 2005]);

    let batches = backend.rescan_batches.lock().unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].len(), 1999, "genesis block must be skipped");
    assert_eq!(batches[0][0], headers[0].block_hash());
    assert_eq!(batches[1].len(), 6);
    assert_eq!(batches[1][0], headers[1999].block_hash());
    assert_eq!(batches[1][5], headers[2004].block_hash());

    assert_eq!(w.rescan_point().expect("rp"), None);
    let bal = w.account_balance(DEFAULT_ACCOUNT_NUM, 1).expect("bal");
    assert_eq!(bal.total, Amount(750_000));
    assert_eq!(
        w.tx_block(&tx1.tx_hash()).expect("tx1"),
        (headers[0].block_hash(), 1)
    );
    assert_eq!(
        w.tx_block(&tx2.tx_hash()).expect("tx2"),
        (headers[1499].block_hash(), 1500)
    );
    assert_eq!(
        w.tx_block(&tx3.tx_hash()).expect("tx3"),
        (headers[2004].block_hash(), 2005)
    );
}

#[test]
fn adr_0019_below_birthday_on_demand_filter_fetch_in_rescan_and_discovery() {
    let params = simnet_params();
    let seed = [0x33u8; 32];
    let mut cfg = support::basic_config();
    cfg.disable_coin_type_upgrades = true;
    let w = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    w.upgrade_to_slip0044_coin_type().expect("upgrade");

    let (_, slip0044) = purse_udb::addrmgr::coin_types(&ChainParams::from(&params));
    let addr_ext5 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 5);
    let tx_b2 = pay_tx(&[(&addr_ext5, 500_000)], 2);

    // Build 5 blocks: blocks 1..=3 below birthday (stored WITHOUT cfilters),
    // blocks 4..=5 at/above birthday (stored WITH cfilters).
    let bits = params.pow_limit_bits;
    let mut prev = params.genesis_block.header;
    let mut headers = Vec::new();
    let mut backend = MockDiscoveryBackend::new();
    let (gen_block, gen_cf) = make_block_with_filter(params.genesis_block.header, Vec::new());
    backend.insert_block(gen_block, gen_cf);

    let mut cfs = Vec::new();
    for h_num in 1..=5u32 {
        let hdr = make_child_header(&prev, bits, h_num, 60);
        let txs = if h_num == 2 {
            vec![tx_b2.clone()]
        } else {
            Vec::new()
        };
        let (blk, cf) = make_block_with_filter(hdr, txs);
        let committed_hdr = blk.header;
        backend.insert_block(blk, cf.clone());
        headers.push(committed_hdr);
        cfs.push(cf);
        prev = committed_hdr;
    }

    // Set resolved birthday at height 4.
    let h4_hash = headers[3].block_hash();
    w.set_birth_state(&BirthState {
        hash: Hash32(h4_hash.0),
        time: i64::from(headers[3].timestamp),
        height: 4,
        set_from_time: false,
        set_from_height: false,
    })
    .expect("set birth");

    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for (i, hdr) in headers.iter().enumerate() {
                let bh = hdr.block_hash();
                let cf_opt = if i + 1 >= 4 {
                    Some(cfs[i].bytes())
                } else {
                    None
                };
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(hdr.serialize()),
                    &Hash32(bh.0),
                    cf_opt,
                )?;
            }
            Ok(())
        })
        .expect("extend below/above birthday");

    // 1. Direct cfilter_v2_or_fetch on block 2 (below birthday) fetches on
    //    demand and does NOT persist it below birthday.
    let b2_hash = headers[1].block_hash();
    assert!(
        w.cfilter_v2(&b2_hash)
            .expect_err("not stored")
            .is_kind(Kind::NotExist)
    );
    let (_key, cf2) = w
        .cfilter_v2_or_fetch(&ctx, &backend, &b2_hash)
        .expect("fetch on demand");
    assert_eq!(cf2.bytes(), cfs[1].bytes());
    assert!(
        w.cfilter_v2(&b2_hash)
            .expect_err("must not persist below birthday")
            .is_kind(Kind::NotExist)
    );

    // 2. Cfilter discovery starting at genesis fetches missing filters 1..=3
    //    on demand, finds ext index 5 in block 2, and leaves 1..=3 unpersisted.
    w.discover_active_addresses(&ctx, &backend, &params.genesis_hash, false, w.gap_limit())
        .expect("discover below birthday");
    let props = w
        .account_properties(DEFAULT_ACCOUNT_NUM)
        .expect("acct0 props");
    assert_eq!(props.last_used_external_index, 5);
    for h in &headers[0..3] {
        assert!(
            w.cfilter_v2(&h.block_hash())
                .expect_err("below-birthday filter must stay unpersisted")
                .is_kind(Kind::NotExist)
        );
    }

    // 3. A missing filter when the backend fails MUST error (ADR-0019 Decision
    //    item 4: never silently treated as "no match").
    let empty_backend = MockDiscoveryBackend::new();
    let err = w
        .discover_active_addresses(
            &ctx,
            &empty_backend,
            &params.genesis_hash,
            false,
            w.gap_limit(),
        )
        .expect_err("missing filter must not be skipped");
    assert!(err.is_kind(Kind::NotExist), "unexpected err: {err}");
}

#[test]
fn oq2_cfilter_discovery_finds_accounts_30_31_and_oq4_and_oq12_collision() {
    let params = simnet_params();
    let seed = [0x44u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 20;
    cfg.account_gap_limit = 10;
    let w = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    w.upgrade_to_slip0044_coin_type().expect("upgrade");

    let (_, slip0044) = purse_udb::addrmgr::coin_types(&ChainParams::from(&params));

    // Pay accounts 0..=31: put account 31 on INTERNAL branch only (no external
    // usage) to also verify OQ4 (a) `last_used == 0` on newly discovered
    // accounts.
    let mut txs = Vec::new();
    for acct in 0..=31u32 {
        let branch = if acct == 31 {
            INTERNAL_BRANCH
        } else {
            EXTERNAL_BRANCH
        };
        let addr = derive_addr_from_seed(&seed, slip0044, acct, branch, 0);
        txs.push(pay_tx(&[(&addr, 100_000)], acct + 1));
    }

    let h1 = make_child_header(&params.genesis_block.header, params.pow_limit_bits, 1, 60);
    let (blk1, cf1) = make_block_with_filter(h1, txs);
    let h1 = blk1.header;
    let mut backend = MockDiscoveryBackend::new();
    let gen_cf = blockcf2::regular(&params.genesis_block, &NoPrevScripts).expect("gen cf");
    backend.insert_block(params.genesis_block.clone(), gen_cf);
    backend.insert_block(blk1, cf1.clone());

    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            w.tx_store().extend_main_chain(
                dbtx,
                &HeaderBytes(h1.serialize()),
                &Hash32(h1.block_hash().0),
                Some(cf1.bytes()),
            )
        })
        .expect("extend");

    w.discover_active_addresses(&ctx, &backend, &params.genesis_hash, true, w.gap_limit())
        .expect("discover 0..=31");

    // OQ2 (b): all 32 accounts 0..=31 discovered (Go's broken probe stops at 29).
    let accts = w.accounts().expect("accounts");
    // Account 0..=31 plus imported account.
    assert!(
        accts
            .accounts
            .iter()
            .any(|a| a.properties.account_number == 31),
        "OQ2 (b) violated: account 31 not discovered"
    );
    let props31 = w.account_properties(31).expect("acct 31 props");
    assert_eq!(props31.last_used_internal_index, 0);
    assert_eq!(props31.last_used_external_index, u32::MAX);

    // OQ4 (a): newly discovered account 31's external buffer has last_used = 0
    // (reproducing Go's zero-initialized addressBuffer).
    let [ext31, _int31] = w.address_buffer_state(31).expect("buf 31");
    assert_eq!(ext31.last_used, 0);
    assert_eq!(ext31.cursor, 0);

    // OQ12 item 4 (QK-0249): existing account named "account-1" causes Exist
    // error during discovery.
    let w_col = support::test_wallet(params.clone(), cfg, Some(&seed));
    w_col.unlock(b"private", None).expect("unlock");
    w_col.upgrade_to_slip0044_coin_type().expect("upgrade");
    w_col.rename_account(0, b"account-1").expect("rename");
    w_col
        .store()
        .update(|dbtx| -> Result<(), AnyError> {
            w_col.tx_store().extend_main_chain(
                dbtx,
                &HeaderBytes(h1.serialize()),
                &Hash32(h1.block_hash().0),
                Some(cf1.bytes()),
            )
        })
        .expect("extend");
    let err = w_col
        .discover_active_addresses(
            &ctx,
            &backend,
            &params.genesis_hash,
            true,
            w_col.gap_limit(),
        )
        .expect_err("OQ12 collision must return Exist");
    assert!(err.is_kind(Kind::Exist), "unexpected err: {err}");
}

#[test]
fn oq3_cache_missing_commitments_fetches_past_500_matching_blocks() {
    let params = simnet_params();
    let seed = [0x55u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 20;
    cfg.account_gap_limit = 10;
    let w = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    w.upgrade_to_slip0044_coin_type().expect("upgrade");

    let (_, slip0044) = purse_udb::addrmgr::coin_types(&ChainParams::from(&params));
    let a0 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 0);
    let a19 = derive_addr_from_seed(&seed, slip0044, 19, EXTERNAL_BRANCH, 0);
    let a20 = derive_addr_from_seed(&seed, slip0044, 20, EXTERNAL_BRANCH, 0);
    let a25 = derive_addr_from_seed(&seed, slip0044, 25, EXTERNAL_BRANCH, 0);

    // 500 blocks paying account 0 and account 20 (plus block 1 paying 19), then
    // block 501 paying ONLY account 25. During linear scan [0, 20), all 500
    // blocks 1..=500 are cached. When [20, 30) runs, all 501 blocks match;
    // chunk 1 [1..=500] is fully cached -> OQ3 (b) continues to chunk 2 [501].
    let bits = params.pow_limit_bits;
    let mut prev = params.genesis_block.header;
    let mut backend = MockDiscoveryBackend::new();
    let gen_cf = blockcf2::regular(&params.genesis_block, &NoPrevScripts).expect("gen cf");
    backend.insert_block(params.genesis_block.clone(), gen_cf);
    let mut to_extend = Vec::with_capacity(501);

    for i in 1..=501u32 {
        let hdr = make_child_header(&prev, bits, i, 60);
        let txs = if i == 1 {
            vec![pay_tx(&[(&a0, 50_000), (&a19, 50_000), (&a20, 50_000)], i)]
        } else if i <= 500 {
            vec![pay_tx(&[(&a0, 50_000), (&a20, 50_000)], i)]
        } else {
            vec![pay_tx(&[(&a25, 50_000)], i)]
        };
        let (blk, cf) = make_block_with_filter(hdr, txs);
        let committed_hdr = blk.header;
        backend.insert_block(blk, cf.clone());
        to_extend.push((committed_hdr, cf));
        prev = committed_hdr;
    }

    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for (hdr, cf) in &to_extend {
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(hdr.serialize()),
                    &Hash32(hdr.block_hash().0),
                    Some(cf.bytes()),
                )?;
            }
            Ok(())
        })
        .expect("extend 501");

    w.discover_active_addresses(&ctx, &backend, &params.genesis_hash, true, w.gap_limit())
        .expect("discover oq3");

    let accts = w.accounts().expect("accounts");
    assert!(
        accts
            .accounts
            .iter()
            .any(|a| a.properties.account_number == 25),
        "OQ3 (b) violated: account 25 in 501st matching block missed"
    );
}

#[test]
fn oq10_detached_start_block_and_coin_type_auto_upgrade_and_exists_variant() {
    let params = simnet_params();
    let seed = [0x66u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 10;
    cfg.account_gap_limit = 5;
    cfg.disable_coin_type_upgrades = false;

    // 1. OQ10 (b): detached start block must fail with Kind::NotExist.
    let w = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    let bits = params.pow_limit_bits;
    let empty_cf = FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("cf");
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let h2a = make_child_header(&h1, bits, 2, 60);
    let h2b = make_child_header(&h1, bits, 20, 61);
    let h3b = make_child_header(&h2b, bits, 30, 61);
    let mut forest = SidechainForest::new();
    for h in [h1, h2a] {
        forest.add_block_node(BlockNode::new(h, Some(empty_cf.clone()), Some(Vec::new())));
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval");
    w.chain_switch(&ctx, &mut forest, &best).expect("attach a");
    for h in [h2b, h3b] {
        forest.add_block_node(BlockNode::new(h, Some(empty_cf.clone()), Some(Vec::new())));
    }
    let best = w.evaluate_best_chain(&mut forest).expect("eval b");
    w.chain_switch(&ctx, &mut forest, &best).expect("reorg b");

    let backend = MockDiscoveryBackend::new();
    let err = w
        .discover_active_addresses(&ctx, &backend, &h2a.block_hash(), false, w.gap_limit())
        .expect_err("OQ10 (b) must reject detached start block");
    assert!(err.is_kind(Kind::NotExist), "unexpected err: {err}");

    // 2. Legacy -> SLIP0044 auto-upgrade via exists-address-index discovery
    //    with raised gap limit (address at index 24 found only with gap_limit=30).
    let (_, slip0044) = purse_udb::addrmgr::coin_types(&ChainParams::from(&params));
    let a0_ext24 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 24);
    let a2_int3 = derive_addr_from_seed(&seed, slip0044, 2, INTERNAL_BRANCH, 3);
    let mut used = HashSet::new();
    used.insert(a0_ext24.encode());
    used.insert(a2_int3.encode());

    let mut rpc_backend = MockDiscoveryBackend::new();
    rpc_backend.used_addrs = Some(used);

    // Initially on legacy coin type.
    assert_ne!(w.coin_type().expect("ct before"), slip0044);

    // Note: `existsAddrIndexFinder.branchUsed` uses `w.gap_limit()` (10), so
    // `a2_int3` (index 3 < 10) makes account 2 visible; `a0_ext24` is found
    // because we pass raised `gap_limit = 30`.
    w.discover_active_addresses(&ctx, &rpc_backend, &params.genesis_hash, true, 30)
        .expect("exists discover + upgrade");

    assert_eq!(w.coin_type().expect("ct after"), slip0044);
    assert_eq!(
        w.account_properties(0)
            .expect("acct0")
            .last_used_external_index,
        24
    );
    assert_eq!(
        w.account_properties(2)
            .expect("acct2")
            .last_used_internal_index,
        3
    );
}

#[test]
fn validate_pre_dcp0005_cfilters_fetches_below_birthday_when_connected() {
    use std::sync::Arc;

    let params = dcroxide_chaincfg::testnet3_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), None);
    let bits = params.pow_limit_bits;

    let mut backend = MockDiscoveryBackend::new();
    let mut prev = params.genesis_block.header;
    let mut headers = Vec::new();
    let mut cfs = Vec::new();
    for h in 1..=5u32 {
        let mut hdr = make_child_header(&prev, bits, h + 300, 60);
        let cf = FilterV2::new(
            blockcf2::B,
            blockcf2::M,
            blockcf2::key(&hdr.merkle_root),
            &[],
        )
        .expect("empty cf");
        hdr.stake_root = cf.hash();
        let bh = hdr.block_hash();
        backend.filters.insert(
            bh,
            FilterProof {
                filter: cf.clone(),
                proof_index: 0,
                proof: Vec::new(),
            },
        );
        headers.push(hdr);
        cfs.push(cf);
        prev = hdr;
    }

    // Set resolved birthday at height 4 so heights 1..=3 are stored without filters.
    w.set_birth_state(&BirthState {
        hash: Hash32(headers[3].block_hash().0),
        time: i64::from(headers[3].timestamp),
        height: 4,
        set_from_time: false,
        set_from_height: false,
    })
    .expect("set birth");

    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for (i, hdr) in headers.iter().enumerate() {
                let bh = hdr.block_hash();
                let cf_opt = if i + 1 >= 4 {
                    Some(cfs[i].bytes())
                } else {
                    None
                };
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(hdr.serialize()),
                    &Hash32(bh.0),
                    cf_opt,
                )?;
            }
            Ok(())
        })
        .expect("extend below/above birthday");

    // 1. Disconnected: must fail with Kind::NotExist on the first missing below-birthday filter.
    let offline_err = w
        .validate_pre_dcp0005_cfilters()
        .expect_err("offline validate must fail");
    assert!(
        offline_err.is_kind(Kind::NotExist),
        "expected NotExist when disconnected, got: {offline_err}"
    );

    // 2. Connected: must fetch filters 1..=3 on demand without persisting them,
    //    advancing past NotExist to the pre-DCP0005 digest check.
    let backend = Arc::new(backend);
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    let connected_err = w
        .validate_pre_dcp0005_cfilters()
        .expect_err("5-block synthetic chain must fail digest check, not NotExist");
    assert!(
        !connected_err.is_kind(Kind::NotExist),
        "connected validate_pre_dcp0005_cfilters must fetch below-birthday filters on demand instead of failing with NotExist: {connected_err}"
    );
    assert!(
        connected_err.to_string().contains("cfilter"),
        "expected pre-DCP0005 digest mismatch error, got: {connected_err}"
    );

    // Below-birthday filters 1..=3 must NOT have been persisted.
    for hdr in &headers[0..3] {
        assert!(
            w.cfilter_v2(&hdr.block_hash())
                .expect_err("must remain unpersisted")
                .is_kind(Kind::NotExist)
        );
    }
}

#[test]
fn incremental_cfilter_discovery_advances_past_prior_last_used_segment() {
    let params = simnet_params();
    let seed = [0x44u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 20;
    cfg.disable_coin_type_upgrades = true;
    let w = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    w.upgrade_to_slip0044_coin_type().expect("upgrade");

    let (_, slip0044) = purse_udb::addrmgr::coin_types(&ChainParams::from(&params));
    let addr_ext5 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 5);
    let addr_ext25 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 25);
    let addr_ext35 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 35);
    let addr_ext45 = derive_addr_from_seed(&seed, slip0044, 0, EXTERNAL_BRANCH, 45);

    let bits = params.pow_limit_bits;
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let (blk1, cf1) = make_block_with_filter(h1, vec![pay_tx(&[(&addr_ext5, 100_000)], 1)]);
    let h1 = blk1.header;

    let h2 = make_child_header(&h1, bits, 2, 60);
    let (blk2, cf2) = make_block_with_filter(
        h2,
        vec![pay_tx(&[(&addr_ext25, 100_000), (&addr_ext35, 200_000)], 2)],
    );
    let h2 = blk2.header;

    let h3 = make_child_header(&h2, bits, 3, 60);
    let (blk3, cf3) = make_block_with_filter(h3, vec![pay_tx(&[(&addr_ext45, 300_000)], 3)]);
    let h3 = blk3.header;

    let mut backend = MockDiscoveryBackend::new();
    let (gen_blk, gen_cf) = make_block_with_filter(params.genesis_block.header, Vec::new());
    backend.insert_block(gen_blk, gen_cf);
    backend.insert_block(blk1, cf1.clone());
    backend.insert_block(blk2, cf2.clone());
    backend.insert_block(blk3, cf3.clone());

    let mut forest = SidechainForest::new();
    forest.add_block_node(BlockNode::new(h1, Some(cf1), Some(Vec::new())));
    let best = w.evaluate_best_chain(&mut forest).expect("eval b1");
    w.chain_switch(&ctx, &mut forest, &best).expect("attach b1");

    // Initial discovery through block 1 finds external index 5 (ext_lo = 0).
    w.discover_active_addresses(&ctx, &backend, &params.genesis_hash, false, 20)
        .expect("initial discover through b1");
    assert_eq!(
        w.account_properties(DEFAULT_ACCOUNT_NUM)
            .expect("props after b1")
            .last_used_external_index,
        5
    );

    // Case 1 (ext_lo = 0): attach block 2 (hits in segment 1: indices 25 & 35;
    // nothing in segment 0) and run incremental discovery starting at block 2.
    forest.add_block_node(BlockNode::new(h2, Some(cf2), Some(Vec::new())));
    let best = w.evaluate_best_chain(&mut forest).expect("eval b2");
    w.chain_switch(&ctx, &mut forest, &best).expect("attach b2");
    w.discover_active_addresses(&ctx, &backend, &h2.block_hash(), false, 20)
        .expect("incremental discover from b2");
    assert_eq!(
        w.account_properties(DEFAULT_ACCOUNT_NUM)
            .expect("props after b2")
            .last_used_external_index,
        35,
        "incremental discovery from block 2 must advance past segment 0 (prior last_used=5) into segment 1"
    );

    // Case 2 (ext_lo = 1): attach block 3 (hit in segment 2: index 45; nothing
    // in segment 1) and run incremental discovery starting at block 3.
    forest.add_block_node(BlockNode::new(h3, Some(cf3), Some(Vec::new())));
    let best = w.evaluate_best_chain(&mut forest).expect("eval b3");
    w.chain_switch(&ctx, &mut forest, &best).expect("attach b3");
    w.discover_active_addresses(&ctx, &backend, &h3.block_hash(), false, 20)
        .expect("incremental discover from b3");
    assert_eq!(
        w.account_properties(DEFAULT_ACCOUNT_NUM)
            .expect("props after b3")
            .last_used_external_index,
        45,
        "incremental discovery from block 3 must advance past segment 1 (prior last_used=35) into segment 2"
    );
}
