// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differential for Phase 5 Slice P6 (`RescanProgressFromHeight`,
//! `DiscoverActiveAddresses` in both exists-address-index and cfilter variants,
//! legacy-to-SLIP0044 coin type auto-upgrade, raised gap limits, and OQ4 (a)
//! post-discovery `NewExternalAddress` via `tools/oracle/cmd/chain`, op
//! `wallet.p6.rescan_discovery`), plus side-by-side pinning of OQ2 (b)
//! (QK-0229) and OQ3 (b) (QK-0230) against unmodified Go `dcrwallet`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and amounts"
)]

mod support;

use std::collections::{HashMap, HashSet};

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut,
};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, e};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_store::{Hash32, HeaderBytes};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::addrmgr::{
    ChainParams, EXTERNAL_BRANCH, IMPORTED_ADDR_ACCOUNT, INTERNAL_BRANCH, coin_types,
};
use purse_wallet::{
    Cancel, Ctx, FilterProof, GapPolicy, MixMessage, NetworkBackend, RescanSave,
    UsedAddressesQuerier, Wallet, derive_branches, derive_child_address,
};
use serde_json::{Value, json};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn empty_filter_bytes() -> Vec<u8> {
    FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[])
        .expect("empty filter")
        .bytes()
        .to_vec()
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

struct EmptyPrevScripts;
impl blockcf2::PrevScripter for EmptyPrevScripts {
    fn prev_script(&self, _outpoint: &OutPoint) -> Option<(u16, &[u8])> {
        Some((0, &[]))
    }
}

fn make_block_with_filter(mut header: BlockHeader, txs: Vec<MsgTx>) -> (MsgBlock, FilterV2) {
    let mut blk = MsgBlock {
        header,
        transactions: txs,
        stransactions: Vec::new(),
    };
    let cf = blockcf2::regular(&blk, &EmptyPrevScripts).expect("regular filter");
    header.stake_root = cf.hash();
    blk.header = header;
    (blk, cf)
}

fn derive_addr(
    params: &Params,
    seed: &[u8],
    coin_type: u32,
    acct: u32,
    branch: u32,
    child: u32,
) -> Address {
    let master = ExtendedKey::new_master(seed, params).expect("master");
    let purpose = master.child(HARDENED_KEY_START + 44).expect("purpose");
    let ct = purpose.child(HARDENED_KEY_START + coin_type).expect("ct");
    let acct_k = ct.child(HARDENED_KEY_START + acct).expect("acct");
    let (ext, int) = derive_branches(&acct_k.neuter()).expect("branches");
    let br = if branch == EXTERNAL_BRANCH {
        &ext
    } else {
        &int
    };
    derive_child_address(br, child, params).expect("child addr")
}

struct OracleMockBackend {
    blocks: HashMap<Hash, MsgBlock>,
    rescan_txs: HashMap<Hash, Vec<MsgTx>>,
    used_addrs: Option<HashSet<String>>,
}

impl UsedAddressesQuerier for OracleMockBackend {
    fn used_addresses(&self, _ctx: &Ctx, addrs: &[Address]) -> Result<Vec<bool>, AnyError> {
        let set = self.used_addrs.as_ref().expect("used_addrs");
        Ok(addrs.iter().map(|a| set.contains(&a.encode())).collect())
    }
}

impl NetworkBackend for OracleMockBackend {
    fn blocks(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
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
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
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

fn dump_accounts(w: &Wallet) -> Vec<Value> {
    let mut accts = w.accounts().expect("accounts").accounts;
    accts.sort_by_key(|a| a.properties.account_number);
    accts
        .into_iter()
        .map(|a| {
            let props = w
                .account_properties(a.properties.account_number)
                .expect("props");
            json!({
                "account": a.properties.account_number,
                "name": String::from_utf8_lossy(&a.properties.account_name),
                "last_used_ext": props.last_used_external_index,
                "last_used_int": props.last_used_internal_index,
                "last_ret_ext": props.last_returned_external_index,
                "last_ret_int": props.last_returned_internal_index,
            })
        })
        .collect()
}

fn max_bip44_account(w: &Wallet) -> u32 {
    w.accounts()
        .expect("accounts")
        .accounts
        .into_iter()
        .map(|a| a.properties.account_number)
        .filter(|&n| n != IMPORTED_ADDR_ACCOUNT)
        .max()
        .unwrap_or(0)
}

fn extend_chain_with_cfs(w: &Wallet, chain: &[(BlockHeader, Vec<u8>)]) {
    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for (hdr, cf) in chain {
                let bh = hdr.block_hash();
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(hdr.serialize()),
                    &Hash32(bh.0),
                    Some(cf.as_slice()),
                )?;
            }
            Ok(())
        })
        .expect("extend");
}

fn run_network_p6_differential(
    oracle: &mut purse_testutil::Oracle,
    net: &str,
    params: Params,
    run_oq_pins: bool,
) {
    let seed = [0x42u8; 32];
    let gap_limit = 20u32;
    let raised_gap_limit = 35u32;
    let account_gap_limit = 10i64;
    let mut cfg = support::basic_config();
    cfg.gap_limit = gap_limit;
    cfg.account_gap_limit = account_gap_limit;
    cfg.disable_coin_type_upgrades = false;

    let (_, slip0044) = coin_types(&ChainParams::from(&params));
    let bits = params.pow_limit_bits;
    let ctx = Ctx::background();

    // --- Part 1: Exists-address-index discovery + RescanProgressFromHeight ---
    // SLIP0044 acct 0 ext 24 (found via raised_gap_limit=35) and acct 2 int 3
    // (internal-only so OQ4 (a) NewExternalAddress on acct 2 is compared vs Go).
    let ex_a0_ext24 = derive_addr(&params, &seed, slip0044, 0, EXTERNAL_BRANCH, 24);
    let ex_a2_int3 = derive_addr(&params, &seed, slip0044, 2, INTERNAL_BRANCH, 3);
    let tx_ex1 = pay_tx(&[(&ex_a0_ext24, 350_000)], 1);
    let tx_ex2 = pay_tx(&[(&ex_a2_int3, 450_000)], 2);

    let mut prev = params.genesis_block.header;
    let mut ex_headers = Vec::with_capacity(5);
    let empty_cf = empty_filter_bytes();
    for i in 1..=5u32 {
        let h = make_child_header(&prev, bits, i, 60);
        ex_headers.push(h);
        prev = h;
    }

    let w1 = support::test_wallet(params.clone(), cfg, Some(&seed));
    w1.unlock(b"private", None).expect("unlock w1");
    let ex_chain: Vec<(BlockHeader, Vec<u8>)> =
        ex_headers.iter().map(|h| (*h, empty_cf.clone())).collect();
    extend_chain_with_cfs(&w1, &ex_chain);

    let mut ex_used = HashSet::new();
    ex_used.insert(ex_a0_ext24.encode());
    ex_used.insert(ex_a2_int3.encode());
    let mut ex_rescan_map = HashMap::new();
    ex_rescan_map.insert(ex_headers[1].block_hash(), vec![tx_ex1.clone()]);
    ex_rescan_map.insert(ex_headers[3].block_hash(), vec![tx_ex2.clone()]);
    let ex_backend = OracleMockBackend {
        blocks: HashMap::new(),
        rescan_txs: ex_rescan_map,
        used_addrs: Some(ex_used),
    };
    w1.discover_active_addresses(
        &ctx,
        &ex_backend,
        &params.genesis_hash,
        true,
        raised_gap_limit,
    )
    .expect("w1 discover");
    let ct1 = w1.coin_type().expect("ct1");
    let accts1 = dump_accounts(&w1);
    let next_addr_acct2 = w1
        .new_external_address(&ctx, 2, GapPolicy::Error)
        .expect("next acct2")
        .address()
        .encode();

    let (p_tx, p_rx) = std::sync::mpsc::channel();
    w1.rescan_progress_from_height(&ctx, &ex_backend, 0, p_tx);
    let prog1: Vec<i32> = p_rx
        .into_iter()
        .map(|p| {
            assert!(p.err.is_none());
            p.scanned_through
        })
        .collect();
    let rp1 = w1.rescan_point().expect("rp1").map(|h| h.to_string());
    let bal0 = w1.account_balance(0, 1).expect("bal0");
    let bal2 = w1.account_balance(2, 1).expect("bal2");
    let tx_blocks1: Vec<Value> = [&tx_ex1, &tx_ex2]
        .iter()
        .map(|tx| {
            let th = tx.tx_hash();
            let (bh, height) = w1.tx_block(&th).expect("tx_block");
            json!({
                "tx": th.to_string(),
                "block": bh.to_string(),
                "height": height,
            })
        })
        .collect();
    let rust_exists_parity = json!({
        "coin_type": ct1,
        "accounts": accts1,
        "next_addr_acct2": next_addr_acct2,
        "rescan_progress": prog1,
        "rescan_point": rp1,
        "bal0_total": bal0.total.0,
        "bal2_total": bal2.total.0,
        "tx_blocks": tx_blocks1,
    });

    // --- Part 2: Cfilter (SPV) discovery parity (accounts <= 12, legacy -> SLIP0044) ---
    let cf_a0_ext5 = derive_addr(&params, &seed, slip0044, 0, EXTERNAL_BRANCH, 5);
    let cf_a2_ext1 = derive_addr(&params, &seed, slip0044, 2, EXTERNAL_BRANCH, 1);
    let cf_a12_int2 = derive_addr(&params, &seed, slip0044, 12, INTERNAL_BRANCH, 2);

    let mut cf_blocks_data = Vec::new();
    let mut cf_block_map = HashMap::new();
    cf_block_map.insert(params.genesis_hash, params.genesis_block.clone());
    let mut cf_chain = Vec::new();
    let mut prev = params.genesis_block.header;
    for i in 1..=3u32 {
        let hdr = make_child_header(&prev, bits, 100 + i, 60);
        let txs = match i {
            1 => vec![pay_tx(&[(&cf_a0_ext5, 100_000)], 11)],
            2 => vec![pay_tx(&[(&cf_a2_ext1, 200_000)], 12)],
            3 => vec![pay_tx(&[(&cf_a12_int2, 300_000)], 13)],
            _ => Vec::new(),
        };
        let (blk, cf) = make_block_with_filter(hdr, txs);
        let committed_hdr = blk.header;
        cf_blocks_data.push(json!({
            "block": hex(&blk.serialize()),
            "cfilter": hex(cf.bytes()),
        }));
        cf_block_map.insert(committed_hdr.block_hash(), blk);
        cf_chain.push((committed_hdr, cf.bytes().to_vec()));
        prev = committed_hdr;
    }

    let w2 = support::test_wallet(params.clone(), cfg, Some(&seed));
    w2.unlock(b"private", None).expect("unlock w2");
    extend_chain_with_cfs(&w2, &cf_chain);
    let cf_backend = OracleMockBackend {
        blocks: cf_block_map,
        rescan_txs: HashMap::new(),
        used_addrs: None,
    };
    w2.discover_active_addresses(&ctx, &cf_backend, &params.genesis_hash, true, gap_limit)
        .expect("w2 cfilter discover");
    let ct2 = w2.coin_type().expect("ct2");
    let accts2 = dump_accounts(&w2);
    let next_addr_acct12 = w2
        .new_external_address(&ctx, 12, GapPolicy::Error)
        .expect("next acct12")
        .address()
        .encode();
    let rust_cfilter_parity = json!({
        "coin_type": ct2,
        "accounts": accts2,
        "next_addr_acct12": next_addr_acct12,
    });

    // --- Part 3 & 4 (on simnet & testnet3): OQ2 (b) and OQ3 (b) live Go pins ---
    let mut oq2_json = Vec::new();
    let mut rust_oq2_max = None;
    let mut oq3_json = Vec::new();
    let mut rust_oq3_max = None;

    if run_oq_pins {
        // OQ2 (b): accounts 0..=31 paid in block 1 -> Go stops at 29, Rust finds 31.
        let txs_oq2: Vec<MsgTx> = (0..=31u32)
            .map(|acct| {
                let a = derive_addr(&params, &seed, slip0044, acct, EXTERNAL_BRANCH, 0);
                pay_tx(&[(&a, 50_000)], 200 + acct)
            })
            .collect();
        let h1 = make_child_header(&params.genesis_block.header, bits, 500, 60);
        let (blk1, cf1) = make_block_with_filter(h1, txs_oq2);
        let h1 = blk1.header;
        oq2_json.push(json!({
            "block": hex(&blk1.serialize()),
            "cfilter": hex(cf1.bytes()),
        }));
        let mut blks3 = HashMap::new();
        blks3.insert(params.genesis_hash, params.genesis_block.clone());
        blks3.insert(h1.block_hash(), blk1);

        let w3 = support::test_wallet(params.clone(), cfg, Some(&seed));
        w3.unlock(b"private", None).expect("unlock w3");
        w3.upgrade_to_slip0044_coin_type().expect("upgrade w3");
        extend_chain_with_cfs(&w3, &[(h1, cf1.bytes().to_vec())]);
        let b3 = OracleMockBackend {
            blocks: blks3,
            rescan_txs: HashMap::new(),
            used_addrs: None,
        };
        w3.discover_active_addresses(&ctx, &b3, &params.genesis_hash, true, gap_limit)
            .expect("w3 discover oq2");
        rust_oq2_max = Some(max_bip44_account(&w3));

        // OQ3 (b): 500 blocks paying acct 0 + acct 20 (plus block 1 paying acct 19),
        // then block 501 paying ONLY acct 25 -> Go stops at 20, Rust finds 25.
        let a0 = derive_addr(&params, &seed, slip0044, 0, EXTERNAL_BRANCH, 0);
        let a19 = derive_addr(&params, &seed, slip0044, 19, EXTERNAL_BRANCH, 0);
        let a20 = derive_addr(&params, &seed, slip0044, 20, EXTERNAL_BRANCH, 0);
        let a25 = derive_addr(&params, &seed, slip0044, 25, EXTERNAL_BRANCH, 0);

        let mut blks4 = HashMap::new();
        blks4.insert(params.genesis_hash, params.genesis_block.clone());
        let mut chain4 = Vec::with_capacity(501);
        let mut prev4 = params.genesis_block.header;
        for i in 1..=501u32 {
            let hdr = make_child_header(&prev4, bits, 1000 + i, 60);
            let txs = if i == 1 {
                vec![pay_tx(&[(&a0, 50_000), (&a19, 50_000), (&a20, 50_000)], i)]
            } else if i <= 500 {
                vec![pay_tx(&[(&a0, 50_000), (&a20, 50_000)], i)]
            } else {
                vec![pay_tx(&[(&a25, 50_000)], i)]
            };
            let (blk, cf) = make_block_with_filter(hdr, txs);
            let chdr = blk.header;
            oq3_json.push(json!({
                "block": hex(&blk.serialize()),
                "cfilter": hex(cf.bytes()),
            }));
            blks4.insert(chdr.block_hash(), blk);
            chain4.push((chdr, cf.bytes().to_vec()));
            prev4 = chdr;
        }
        let w4 = support::test_wallet(params.clone(), cfg, Some(&seed));
        w4.unlock(b"private", None).expect("unlock w4");
        w4.upgrade_to_slip0044_coin_type().expect("upgrade w4");
        extend_chain_with_cfs(&w4, &chain4);
        let b4 = OracleMockBackend {
            blocks: blks4,
            rescan_txs: HashMap::new(),
            used_addrs: None,
        };
        w4.discover_active_addresses(&ctx, &b4, &params.genesis_hash, true, gap_limit)
            .expect("w4 discover oq3");
        rust_oq3_max = Some(max_bip44_account(&w4));
    }

    let ex_rescan_json: Vec<Value> = ex_headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let txs: Vec<String> = match i {
                1 => vec![hex(&tx_ex1.serialize())],
                3 => vec![hex(&tx_ex2.serialize())],
                _ => Vec::new(),
            };
            json!({
                "header": hex(&h.serialize()),
                "txs": txs,
            })
        })
        .collect();

    let req = json!({
        "net": net,
        "seed": hex(&seed),
        "gap_limit": gap_limit,
        "raised_gap_limit": raised_gap_limit,
        "account_gap_limit": account_gap_limit,
        "exists_used_addrs": [ex_a0_ext24.encode(), ex_a2_int3.encode()],
        "exists_rescan_blocks": ex_rescan_json,
        "cfilter_blocks": cf_blocks_data,
        "oq2_blocks": oq2_json,
        "oq3_blocks": oq3_json,
    });
    let go_val: Value = oracle.call("wallet.p6.rescan_discovery", req);

    assert_eq!(
        rust_exists_parity, go_val["exists_parity"],
        "{net}: exists-address discovery + rescan parity mismatch vs Go"
    );
    assert_eq!(
        rust_cfilter_parity, go_val["cfilter_parity"],
        "{net}: cfilter discovery parity mismatch vs Go"
    );

    if run_oq_pins {
        assert_eq!(
            go_val["oq2_pin"]["last_account"],
            json!(29),
            "{net}: Go QK-0229 pin should stop at account 29"
        );
        assert_eq!(
            rust_oq2_max,
            Some(31),
            "{net}: OQ2 (b) should find account 31"
        );
        assert_eq!(
            go_val["oq3_pin"]["last_account"],
            json!(20),
            "{net}: Go QK-0230 pin should stop at account 20"
        );
        assert_eq!(
            rust_oq3_max,
            Some(25),
            "{net}: OQ3 (b) should find account 25"
        );
    }
}

#[test]
fn rescan_and_discovery_match_go_and_pin_oq2_oq3_across_all_four_networks() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    for (net, params, run_pins) in [
        ("simnet", simnet_params(), true),
        ("testnet3", testnet3_params(), false),
        ("regnet", regnet_params(), false),
        ("mainnet", mainnet_params(), false),
    ] {
        run_network_p6_differential(&mut oracle, net, params, run_pins);
    }
}
