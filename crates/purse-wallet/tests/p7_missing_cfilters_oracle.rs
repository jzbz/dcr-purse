// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differential for ADR-0002 open item 4 (missing-cfilters state
//! set beside Go's) via `tools/oracle/cmd/chain`, op `wallet.p7.missing_cfilters`:
//!
//! 1. **Genesis birthday parity (all four networks):** extends main chain
//!    heights `1..=5` with valid v2 cfilter header commitments, deletes
//!    cfilters `3..=5` and clears `havecfilters`, and verifies exact Go/Rust
//!    parity on `IsMissingMainChainCFilters`, `MissingCFiltersHeight`,
//!    pre-fetch logical export (`purse-export 2` observable profile),
//!    `Wallet.FetchMissingCFiltersWithProgress` (requested hashes, progress
//!    updates, post-fetch state, stored cfilters `1..=5`, and post-fetch
//!    logical export), plus bad-commitment handling (`Consensus` on
//!    `simnet`/`regnet`; pre-DCP0005 skip on `testnet3`/`mainnet`).
//! 2. **ADR-0019 FB9 (a) / FB6 resolved birthday divergence (all four
//!    networks):** with resolved `BirthState` at height `4`, Go stores all 5
//!    filters while `dcr-purse` stores none below height `4` yet reports
//!    `is_missing_main_chain_cfilters == false`, `missing_cfilters_height ==
//!    NotExist`, fetches 0 filters on `fetch_missing_cfilters`, and matches
//!    Go's logical export after `Export::project_cfilters_fb6()`. Deleting
//!    only height `5`'s filter and clearing `have_cfilters` makes `dcr-purse`
//!    report `missing_cfilters_height == 5` (walking from birthday `4`, not
//!    height `1`) and fetch only `[h5]`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and slice indexing"
)]

mod support;

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc::channel;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint,
};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, e};
use purse_export_check::{Export, Profile};
use purse_snacl::Limits;
use purse_store::{BirthState, CFilters, Hash32, HeaderBytes, Height};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::addrmgr::ChainParams;
use purse_udb::export::{ExportOptions, export as export_store};
use purse_wallet::{Cancel, Ctx, FilterProof, MixMessage, NetworkBackend, RescanSave, Wallet};
use serde_json::{Value, json};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn make_cfilter(merkle_root: &Hash, tag: u8) -> FilterV2 {
    let key = blockcf2::key(merkle_root);
    let data = [vec![0x76, 0xa9, 0x14, tag, tag.wrapping_add(1), 0x88, 0xac]];
    let slices: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
    FilterV2::new(blockcf2::B, blockcf2::M, key, &slices).expect("build filter")
}

struct MockCFiltersBackend {
    filters: HashMap<Hash, FilterV2>,
    requested: Mutex<Vec<String>>,
}

impl MockCFiltersBackend {
    fn new(filters: HashMap<Hash, FilterV2>) -> Self {
        Self {
            filters,
            requested: Mutex::new(Vec::new()),
        }
    }

    fn take_requested(&self) -> Vec<String> {
        std::mem::take(&mut self.requested.lock().unwrap())
    }
}

impl NetworkBackend for MockCFiltersBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Err(e!(Kind::NotExist, "not implemented").into())
    }

    fn cfilters_v2(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        let mut req = self.requested.lock().unwrap();
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            req.push(h.to_string());
            let cf = self.filters.get(h).ok_or_else(|| {
                AnyError::from(e!(Kind::NotExist, format!("missing cfilter {h}")))
            })?;
            out.push(FilterProof {
                filter: cf.clone(),
                proof_index: 0,
                proof: Vec::new(),
            });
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
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(0))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 0)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        Ctx::with_cancel(ctx)
    }
}

fn export_rust(w: &Wallet) -> Export {
    let chain = ChainParams::from(w.chain_params());
    let opts = ExportOptions {
        pub_pass: Some(support::PUB_PASS),
        priv_pass: Some(support::PRIV_PASS),
        acct_pass: &[],
        exporter: "purse-wallet-test",
        limits: Limits::DEFAULT,
        digest: false,
    };
    let text = w
        .store()
        .view(|tx| export_store(tx, &chain, &opts))
        .expect("rust export");
    let parsed = purse_export_check::parse(&text).expect("parse rust export");
    parsed
        .check_sealed_secrets()
        .expect("rust export privcheck");
    parsed
}

fn assert_exports_observable_eq(label: &str, go: &Export, rust: &Export) {
    let profile = Profile::MASKED_CLOCK.observable();
    go.check_sealed_secrets()
        .unwrap_or_else(|e| panic!("{label}: go privcheck failed: {e}"));
    rust.check_sealed_secrets()
        .unwrap_or_else(|e| panic!("{label}: rust privcheck failed: {e}"));
    if go.digest(profile) == rust.digest(profile) {
        return;
    }
    let mut diffs = Vec::new();
    for gs in go.sections.iter().filter(|s| s.compared) {
        let Some(rs) = rust.section(&gs.name) else {
            diffs.push(format!("missing section [{}] in rust", gs.name));
            continue;
        };
        if gs.digest(profile) != rs.digest(profile) {
            let gl: Vec<String> = gs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&gs.types[r.ty], &r.values, profile))
                .collect();
            let rl: Vec<String> = rs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&rs.types[r.ty], &r.values, profile))
                .collect();
            diffs.push(format!(
                "section [{}] differs:\n  go:   {gl:?}\n  rust: {rl:?}",
                gs.name
            ));
        }
    }
    panic!("{label}: observable exports differ:\n{}", diffs.join("\n"));
}

fn build_chain_with_cfilters(params: &Params) -> (Vec<BlockHeader>, Vec<Hash>, Vec<FilterV2>) {
    let mut headers = Vec::with_capacity(5);
    let mut hashes = Vec::with_capacity(5);
    let mut cfs = Vec::with_capacity(5);
    let mut prev_hash = params.genesis_hash;
    let mut prev_time = params.genesis_block.header.timestamp;
    for i in 1u32..=5 {
        let mut h = zero_header();
        h.version = 1;
        h.vote_bits = 1;
        h.prev_block = prev_hash;
        h.merkle_root = Hash([i as u8; 32]);
        let cf = make_cfilter(&h.merkle_root, (i as u8).wrapping_mul(17));
        // Commitment for proof_index = 0, proof = []: stake_root == cf.hash().
        h.stake_root = cf.hash();
        h.height = i;
        h.bits = params.pow_limit_bits;
        h.timestamp = prev_time + 60;
        h.nonce = i * 100;
        let bh = h.block_hash();
        prev_hash = bh;
        prev_time = h.timestamp;
        headers.push(h);
        hashes.push(bh);
        cfs.push(cf);
    }
    (headers, hashes, cfs)
}

fn run_network(oracle: &mut purse_testutil::Oracle, net: &str, params: Params) {
    let seed = [0x47u8; 32];
    let (headers, hashes, cfs) = build_chain_with_cfilters(&params);
    let bad_cf = make_cfilter(&Hash([0xff; 32]), 0xee);
    let delete_from_height: i32 = 3;
    let birthday_height: u32 = 4;

    let req = json!({
        "net": net,
        "seed": hex(&seed),
        "headers": headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
        "cfilters": cfs.iter().map(|cf| hex(cf.bytes())).collect::<Vec<_>>(),
        "bad_cfilter": hex(bad_cf.bytes()),
        "delete_from_height": delete_from_height,
        "birthday_height": birthday_height,
    });
    let go: Value = oracle.call("wallet.p7.missing_cfilters", req);

    let cf_by_hash: HashMap<Hash, FilterV2> =
        hashes.iter().copied().zip(cfs.iter().cloned()).collect();

    // =========================================================================
    // Part 1: Genesis birthday parity (heights 3..=5 missing)
    // =========================================================================
    let genesis_birth = BirthState {
        hash: Hash32(params.genesis_hash.0),
        height: 0,
        time: 0,
        set_from_height: false,
        set_from_time: false,
    };

    let build_rust_missing =
        |birth: &BirthState, delete_from: i32, drop_below_birth: bool| -> Wallet {
            let w = support::test_wallet(params.clone(), support::basic_config(), Some(&seed));
            w.set_birth_state(birth).expect("set birth state");
            w.store()
                .update(|tx| -> Result<(), AnyError> {
                    for (h, cf) in headers.iter().zip(&cfs) {
                        let bh = h.block_hash();
                        let raw_cf = if drop_below_birth && h.height < birth.height {
                            None
                        } else {
                            Some(cf.bytes())
                        };
                        w.tx_store().extend_main_chain(
                            tx,
                            &HeaderBytes(h.serialize()),
                            &Hash32(bh.0),
                            raw_cf,
                        )?;
                    }
                    if delete_from > 0 {
                        for h in &headers {
                            if h.height as i32 >= delete_from {
                                tx.delete::<CFilters>(&Height(h.height))
                                    .map_err(|e| AnyError::from(e.to_purse_error()))?;
                            }
                        }
                        tx.set_have_cfilters(false)
                            .map_err(|e| AnyError::from(e.to_purse_error()))?;
                    }
                    Ok(())
                })
                .expect("setup rust missing cfilters");
            w
        };

    let w1 = build_rust_missing(&genesis_birth, delete_from_height, false);
    let rust_before_export = export_rust(&w1);
    let go_before_export = purse_export_check::parse(
        go["part1"]["before_export"]
            .as_str()
            .expect("go before_export"),
    )
    .expect("parse go before_export");
    assert_exports_observable_eq(
        &format!("{net} part1 before_export"),
        &go_before_export,
        &rust_before_export,
    );

    let (rust_before_missing, rust_before_height) = w1
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let m = w1.tx_store().is_missing_main_chain_cfilters(&mut r)?;
            let h = w1.tx_store().missing_cfilters_height(&mut r)?;
            Ok((m, h))
        })
        .expect("rust before state");
    assert_eq!(
        rust_before_missing,
        go["part1"]["before_missing"].as_bool().unwrap(),
        "{net}: before_missing"
    );
    assert!(rust_before_missing, "{net}: expected missing before fetch");
    assert_eq!(
        i64::from(rust_before_height),
        go["part1"]["before_height"].as_i64().unwrap(),
        "{net}: before_height"
    );
    assert_eq!(rust_before_height, delete_from_height);
    assert!(go["part1"]["before_height_err"].is_null());

    // FetchMissingCFiltersWithProgress parity.
    let backend1 = MockCFiltersBackend::new(cf_by_hash.clone());
    let (ptx, prx) = channel();
    w1.fetch_missing_cfilters_with_progress(&Ctx::background(), &backend1, ptx);
    let rust_progress: Vec<Value> = prx
        .into_iter()
        .map(|p| {
            json!({
                "start": p.block_height_start,
                "end": p.block_height_end,
                "err": p.err.map(|e| json!({
                    "kind": e.as_kind().unwrap_or(Kind::Other).as_str(),
                    "text": e.render(purse_errors::DAEMON_SEPARATOR),
                })),
            })
        })
        .collect();
    assert_eq!(
        json!(backend1.take_requested()),
        go["part1"]["requested"],
        "{net}: requested hashes"
    );
    assert_eq!(
        json!(rust_progress),
        go["part1"]["progress"],
        "{net}: progress updates"
    );

    // Post-fetch state + stored cfilters + post-fetch logical export.
    let (rust_after_missing, rust_after_height_err) = w1
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let m = w1.tx_store().is_missing_main_chain_cfilters(&mut r)?;
            let he = w1.tx_store().missing_cfilters_height(&mut r);
            Ok((m, he))
        })
        .expect("rust after state");
    assert_eq!(
        rust_after_missing,
        go["part1"]["after_missing"].as_bool().unwrap(),
        "{net}: after_missing"
    );
    assert!(!rust_after_missing);
    let rust_after_err = rust_after_height_err.expect_err("no missing cfilters after fetch");
    assert_eq!(
        rust_after_err.as_kind().unwrap_or(Kind::Other).as_str(),
        go["part1"]["after_height_err"]["kind"].as_str().unwrap(),
        "{net}: after_height_err kind"
    );

    let rust_stored_after: Vec<Value> = hashes
        .iter()
        .map(|bh| {
            let (key, cf) = w1.cfilter_v2(bh).expect("stored cfilter after fetch");
            json!({
                "hash": bh.to_string(),
                "key": hex(&key),
                "filter": hex(cf.bytes()),
            })
        })
        .collect();
    assert_eq!(
        json!(rust_stored_after),
        go["part1"]["stored_after"],
        "{net}: stored cfilters after fetch"
    );

    let rust_after_export = export_rust(&w1);
    let go_after_export = purse_export_check::parse(
        go["part1"]["after_export"]
            .as_str()
            .expect("go after_export"),
    )
    .expect("parse go after_export");
    assert_exports_observable_eq(
        &format!("{net} part1 after_export"),
        &go_after_export,
        &rust_after_export,
    );

    // Part 1b: Bad commitment error check.
    let w_bad = build_rust_missing(&genesis_birth, delete_from_height, false);
    let mut bad_map = cf_by_hash.clone();
    bad_map.insert(hashes[(delete_from_height - 1) as usize], bad_cf);
    let backend_bad = MockCFiltersBackend::new(bad_map);
    let rust_bad_res = w_bad.fetch_missing_cfilters(&Ctx::background(), &backend_bad);
    let rust_bad_missing_after = w_bad
        .store()
        .view(|tx| {
            let mut r = tx;
            w_bad.tx_store().is_missing_main_chain_cfilters(&mut r)
        })
        .expect("rust bad_missing_after");
    assert_eq!(
        rust_bad_missing_after,
        go["part1"]["bad_missing_after"].as_bool().unwrap(),
        "{net}: bad_missing_after"
    );
    match params.net {
        CurrencyNet::SIM_NET | CurrencyNet::REG_NET => {
            let err = rust_bad_res.expect_err("expected bad commitment error");
            assert_eq!(
                err.as_kind().unwrap_or(Kind::Other).as_str(),
                go["part1"]["bad_err"]["kind"].as_str().unwrap(),
                "{net}: bad_err kind"
            );
            assert_eq!(err.as_kind(), Some(Kind::Consensus));
            assert!(rust_bad_missing_after);
        }
        _ => {
            // Heights 1..=5 on mainnet/testnet3 are below DCP0005 activation,
            // so both Go and Rust skip the header commitment check.
            assert!(
                rust_bad_res.is_ok() && go["part1"]["bad_err"].is_null(),
                "{net}: pre-DCP0005 should skip commitment check on both sides"
            );
            assert!(!rust_bad_missing_after);
        }
    }

    // =========================================================================
    // Part 2: ADR-0019 FB9 (a) / FB6 resolved birthday divergence
    // =========================================================================
    let resolved_birth = BirthState {
        hash: Hash32(hashes[(birthday_height - 1) as usize].0),
        height: birthday_height,
        time: 0,
        set_from_height: false,
        set_from_time: false,
    };
    let w2 = build_rust_missing(&resolved_birth, 0, true);
    let (fb9_missing, fb9_height_res) = w2
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let m = w2.tx_store().is_missing_main_chain_cfilters(&mut r)?;
            let h = w2.tx_store().missing_cfilters_height(&mut r);
            Ok((m, h))
        })
        .expect("rust fb9 state");
    assert!(
        !fb9_missing,
        "{net}: ADR-0019 FB9 (a) below-birthday omission is not missing"
    );
    assert_eq!(
        fb9_height_res
            .expect_err("no missing cfilter at/above birthday")
            .as_kind(),
        Some(Kind::NotExist)
    );
    // Below birthday (heights 1..=3): absent in Rust.
    for h in &hashes[..(birthday_height as usize - 1)] {
        assert_eq!(
            w2.cfilter_v2(h)
                .expect_err("below-birthday filter omitted")
                .as_kind(),
            Some(Kind::NotExist)
        );
    }
    // At/above birthday (heights 4..=5): present and exact.
    for (h, cf) in hashes[(birthday_height as usize - 1)..]
        .iter()
        .zip(&cfs[(birthday_height as usize - 1)..])
    {
        let (_, got) = w2.cfilter_v2(h).expect("at/above birthday filter stored");
        assert_eq!(got.bytes(), cf.bytes());
    }
    // FetchMissingCFilters is a no-op (0 backend requests).
    let noop_backend = MockCFiltersBackend::new(cf_by_hash.clone());
    w2.fetch_missing_cfilters(&Ctx::background(), &noop_backend)
        .expect("noop fetch");
    assert!(noop_backend.take_requested().is_empty());

    // Logical export comparison: Go has 5 cfilters, Rust has 2 -> raw observable
    // exports differ, and Export::project_cfilters_fb6() makes them equal.
    let rust_fb6_export = export_rust(&w2);
    let go_fb6_export =
        purse_export_check::parse(go["part2"]["fb6_export"].as_str().expect("go fb6_export"))
            .expect("parse go fb6_export");
    let profile = Profile::MASKED_CLOCK.observable();
    assert_ne!(
        go_fb6_export.digest(profile),
        rust_fb6_export.digest(profile),
        "{net}: raw observable exports must differ before FB6 projection"
    );
    assert_exports_observable_eq(
        &format!("{net} part2 fb6_projected_export"),
        &go_fb6_export.project_cfilters_fb6(),
        &rust_fb6_export.project_cfilters_fb6(),
    );

    // Delete tip cfilter (height 5) on the resolved-birthday wallet (where 1..=3
    // are still absent!): MissingCFiltersHeight must report 5 (not 1!), and
    // FetchMissingCFilters must request ONLY [h5], matching Go's tip request.
    let tip_height = headers.last().unwrap().height as i32;
    w2.store()
        .update(|tx| -> Result<(), AnyError> {
            tx.delete::<CFilters>(&Height(tip_height as u32))
                .map_err(|e| AnyError::from(e.to_purse_error()))?;
            tx.set_have_cfilters(false)
                .map_err(|e| AnyError::from(e.to_purse_error()))?;
            Ok(())
        })
        .expect("delete tip cfilter on resolved-birthday wallet");
    let (tip_before_miss, tip_before_height) = w2
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let m = w2.tx_store().is_missing_main_chain_cfilters(&mut r)?;
            let h = w2.tx_store().missing_cfilters_height(&mut r)?;
            Ok((m, h))
        })
        .expect("rust tip miss state");
    assert!(tip_before_miss);
    assert_eq!(tip_before_height, tip_height);
    assert_eq!(
        i64::from(tip_before_height),
        go["part2"]["tip_before_height"].as_i64().unwrap(),
        "{net}: part2 tip_before_height"
    );
    let backend2 = MockCFiltersBackend::new(cf_by_hash);
    w2.fetch_missing_cfilters(&Ctx::background(), &backend2)
        .expect("fetch tip cfilter");
    assert_eq!(
        json!(backend2.take_requested()),
        go["part2"]["tip_requested"],
        "{net}: part2 tip_requested"
    );
    let tip_after_miss = w2
        .store()
        .view(|tx| {
            let mut r = tx;
            w2.tx_store().is_missing_main_chain_cfilters(&mut r)
        })
        .expect("rust tip_after_miss");
    assert!(!tip_after_miss);
    assert_eq!(
        tip_after_miss,
        go["part2"]["tip_after_miss"].as_bool().unwrap(),
        "{net}: part2 tip_after_miss"
    );
}

#[test]
fn missing_cfilters_matches_go_on_all_networks() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    for (name, params) in [
        ("simnet", simnet_params()),
        ("regnet", regnet_params()),
        ("testnet3", testnet3_params()),
        ("mainnet", mainnet_params()),
    ] {
        run_network(&mut oracle, name, params);
    }
}
