// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 11 Slice P3 tests for wallet StakeShuffle mixing integration:
//! - Go differential tests against `tools/oracle/cmd/mixing` for
//!   `possible_coinjoin`, `select_mix_denomination`, `smallest_mix_change`,
//!   and `max_expiry` / `dicemix_expiry`
//! - `Wallet::open` OQ5 (a) negative `mix_split_limit` validation
//! - End-to-end `Wallet::run` + `Wallet::mix_account` + `Wallet::mix_output` +
//!   `Wallet::get_coinjoin_txs_sum_by_acct`
//! - End-to-end concurrent `Wallet::purchase_tickets` (`mixing = true`) with
//!   `mixed_split`, OQ4 (a) duplicate split publish tolerance, ascending
//!   trickle override, and subsidy commitment routing to `(mixed_account, branch)`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test code: small fixed counts, heights, and slice indexing"
)]

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::unbounded;
use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_mixing::max_expiry;
use dcroxide_stake::addr_from_sstx_pk_scr_commitment;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MsgBlock, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_mixclient::{TestHookContext, TestHookFn, TestHooks};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes};
use purse_testutil::{hex, oracle_or_skip, serde_json::json, unhex};
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_vsp::base64_std_encode;
use purse_vsp::mock::{MockResponse, MockVspServer};
use purse_wallet::{
    Cancel, Config, Ctx, ERR_THROTTLED_MIX_REQUEST, FilterProof, MixMessage, NetworkBackend,
    PurchaseTicketsRequest, RescanSave, SPLIT_POINTS, VspClientConfig, VspPolicy, Wallet,
    possible_coinjoin, select_mix_denomination, smallest_mix_change,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store};

const RECEIVED: i64 = 1_800_000_000;

// Upstream `wallet/mixing_test.go` fixtures (`TestIsMixTx`).
// https://dcrdata.decred.org/tx/ab70b9b3fc88feb7be0c1a1b9ba47cac9dea10f158911fd9cfaf3af3f80878f3
const MIX0_HEX: &str = concat!(
    "010000000774cfd12c8a901bd9b0e5cd972c138e181339f3eef3429928e10851ca0bf436d306000000",
    "000000000074cfd12c8a901bd9b0e5cd972c138e181339f3eef3429928e10851ca0bf436d30d000000",
    "000000000074cfd12c8a901bd9b0e5cd972c138e181339f3eef3429928e10851ca0bf436d305000000",
    "000000000042273af8bb2efe115c386772ff5b0d8d0a6575ad15c6041024db801c6fc73ef100000000",
    "000000000074cfd12c8a901bd9b0e5cd972c138e181339f3eef3429928e10851ca0bf436d30f000000",
    "00000000000b3ce6daca6a00d7c5e46a337e2aa90715329571682cf17784ff87c92517602a02000000",
    "000000000074cfd12c8a901bd9b0e5cd972c138e181339f3eef3429928e10851ca0bf436d30e000000",
    "000000000012000000100000000000001976a914409e179d979916e02f62eb50cd78c3ad18e5da7188",
    "ac000000100000000000001976a9141c5ef6cffd8b9bd71307e3e31593dbd9dde8e11b88ac00000010",
    "0000000000001976a914a7e73f5770db11bd485d0ff3207204088640cd7888ac67949b080000000000",
    "001976a91410137cd3bc70bc3e4a5b928ff96d7bd4ceeb900d88ac000000100000000000001976a914",
    "99dc818cef04904c7bd448b3687e39e2e5b1d7f488ac000000100000000000001976a91413449fa707",
    "d58f73cc26dfbbd71ac57be6f471b888ac000000100000000000001976a914c525a4b9fa8044db4188",
    "f549495a4d4820b4227a88ac000000100000000000001976a914d1289d8e26dabeabe6240d077d32db",
    "4c54c0e13688acf384880e0000000000001976a914c687d7fce0075dd2ca7d2c41fb2cf3593d4136f8",
    "88aced745b0a0000000000001976a91445a6a04c897c7b0de650a1e3ff1786b9114f85e388ac74dc1f",
    "030000000000001976a9147173915721ec13a190d0fea40f218cc6630b1fe388ac929b820a00000000",
    "00001976a914dcfe63662b191222cb35bfc3e27eb1a553a528ea88ac000000100000000000001976a9",
    "1479e46b964fc1d630a500254160add87c79249d4288ac8509ab0c0000000000001976a914eba47f95",
    "0415bee6a69333d70972e08ed054f05488ac000000100000000000001976a914017d1e00b46c6bdf85",
    "9a191365b8f0b771434c8688ac3040cc030000000000001976a914a2fb33165f035329e2a065ddcf7a",
    "53374ab102b388ac000000100000000000001976a9142a022b71c68a4b172ded65544f7bdc76b9fc2c",
    "9488ac000000100000000000001976a914e65f8ddc1a9d436f63de09acb353458d5bf4312b88ac0000",
    "0000000000000756e61f1300000000e30b0600020000006b483045022100feba46c31970f59f7a781e",
    "4c7b04108d5a6dd1f717b103e6eda0bd5d4d26becb02207d3b310691196840a7143d529f2653f3693b",
    "1ac512c47a3aa9fbb93c7e40570b0121039156b5ea23156f39e6dec5513ae0c5aad5f200f0e25029e6",
    "439987ce6fc43f3f499e9b1800000000e30b0600020000006b483045022100ceac02bbe68b08734b5c",
    "c5cbbe505fddbd5d7c7c3834bba29060cf7bcfbaf5350220649a6228c3346781b5027fe55c1a7291a8",
    "c52fb78b318044f31f031f9ec75a30012102e69f908fa65d96015f3b9185a40976b61e7c3e7aeec7ff",
    "2056aa70aa22feae33cf14ab2c00000000e30b0600020000006a4730440220186f3006d499120c7ac0",
    "c915b62b4f24eb5f0223ca1238bb4e5bc94acec24e800220168a4b6574c14df2e1e6c8d694c81a4a2d",
    "b7fdb6d4ff3aff5dba5fa8d45f31d4012102a60330816caa5072884476c097fea65a7b2119ff31c7e5",
    "677a4a61195c940580e24ccc3300000000db0b0600050000006b483045022100d173015d3094489a66",
    "db9e3c4df3d6c90cc42410b267abfaf5dbb0e824232c8f02200f33e951f5bb03fafb50a5dcc2dc2289",
    "5eb251f557139b1213100abb440c9bdd012103129bf6311a66c66d53a14bf0339cf02c9335b03bbdbf",
    "4864589c1e1536ba3d1acf7e5b1a00000000e30b0600020000006a473044022057b174cd2e7b94b774",
    "48b414cd6d00416d13795e2fff3056cf94174f471055bc022016279190821ecb5bf128568f6e3e17e5",
    "683837f0ebb4c39e30e07498197ef011012102cf310775b1795eb7dd103efbf016a4d41ebe9ed7b984",
    "ece6874d047e164f17f874a5821a00000000d70b0600070000006b483045022100fd7147d2b7b925e2",
    "56f837dab0eeeb9a3596b730d613b21807b1e385c15a638102206e77ca5c955e13ad05e6d9f2b108eb",
    "e0c0a6a39e7642399826e05361281c71540121024d8eb3ea439f5bd1f352c94be3e35c5f77ad51fec0",
    "400531cbe90e3d70fce8853d90882e00000000e30b0600020000006b48304502210084f10cf8efaf2e",
    "9cc8a04d4a7a50bdc8cb442a0f2f0778ddc2c2f5d5d758ca9d022005c842f757964a4a7a14deff8bc7",
    "6ff61c98a1f9ace3fc4924ba3b4a31f46f1f012102f29679b95edfd36df4cf76a46ac89015a928098f",
    "68808700298357682cad4cd3",
);

const COINBASE_TX_HEX: &str = concat!(
    "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff",
    "00ffffffff037bf5d50900000000000017a914f5916158e3e2c4551c1796708db8367207ed13bb8700",
    "0000000000000000000e6a0c120c0600de23ddae861cb0a3ecec033b0000000000001976a91465b788",
    "9832ade1d1a90c0bb6f582f369cfdc446988ac0000000000000000015eb6d9440000000000000000ff",
    "ffffff0800002f646372642f",
);

fn params_for(net: &str) -> Params {
    match net {
        "mainnet" => mainnet_params(),
        "testnet3" => testnet3_params(),
        "simnet" => simnet_params(),
        "regnet" => regnet_params(),
        other => panic!("unknown net {other}"),
    }
}

fn p2pkh_script(seed: u8) -> Vec<u8> {
    let mut s = Vec::with_capacity(25);
    s.extend_from_slice(&[0x76, 0xa9, 0x14]);
    let mut h = [0u8; 20];
    h[0] = seed;
    h[19] = seed.wrapping_mul(17).wrapping_add(3);
    s.extend_from_slice(&h);
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

fn make_synth_tx(num_inputs: usize, outputs: &[(i64, u8)]) -> MsgTx {
    let tx_in = (0..num_inputs)
        .map(|i| {
            let mut h = [0u8; 32];
            h[0] = (i as u8) + 1;
            TxIn {
                previous_out_point: OutPoint {
                    hash: Hash(h),
                    index: i as u32,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 100_000_000,
                block_height: 10,
                block_index: 1,
                signature_script: Vec::new(),
            }
        })
        .collect();
    let tx_out = outputs
        .iter()
        .map(|&(val, script_seed)| TxOut {
            value: val,
            version: 0,
            pk_script: p2pkh_script(script_seed),
        })
        .collect();
    MsgTx {
        version: 1,
        tx_in,
        tx_out,
        ..MsgTx::default()
    }
}

fn encode_tx_hex(tx: &MsgTx) -> String {
    let mut buf = Vec::new();
    tx.encode_into(&mut buf).expect("encode tx");
    hex(&buf)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// 1. Go oracle differential: PossibleCoinJoin
// ---------------------------------------------------------------------------

#[test]
fn oracle_possible_coinjoin_matches_go() {
    let (tx0, _) = MsgTx::from_bytes(&unhex(MIX0_HEX)).expect("decode mix0");
    assert_eq!(possible_coinjoin(&tx0), (true, 268_435_456, 11));

    let (coinbase, _) = MsgTx::from_bytes(&unhex(COINBASE_TX_HEX)).expect("decode coinbase");
    assert_eq!(possible_coinjoin(&coinbase), (false, 0, 0));

    let synth_cases: Vec<(&str, MsgTx)> = vec![
        ("upstream_mix0", tx0),
        ("upstream_coinbase", coinbase),
        (
            "too_few_inputs",
            make_synth_tx(2, &[(1 << 24, 1), (1 << 24, 2), (1 << 24, 3), (1 << 24, 4)]),
        ),
        (
            "too_few_outputs",
            make_synth_tx(4, &[(1 << 24, 1), (1 << 24, 2)]),
        ),
        (
            "duplicate_script",
            make_synth_tx(4, &[(1 << 24, 1), (1 << 24, 1), (1 << 24, 3), (1 << 24, 4)]),
        ),
        (
            "with_zero_value_outputs",
            make_synth_tx(
                4,
                &[(1 << 24, 1), (1 << 24, 2), (1 << 24, 3), (0, 4), (0, 5)],
            ),
        ),
        (
            "too_many_non_mix_outputs",
            make_synth_tx(
                4,
                &[
                    (1 << 24, 1),
                    (1 << 24, 2),
                    (1 << 24, 3),
                    (1001, 4),
                    (1002, 5),
                    (1003, 6),
                    (1004, 7),
                    (1005, 8),
                ],
            ),
        ),
        (
            "non_majority_count",
            make_synth_tx(
                6,
                &[
                    (1 << 24, 1),
                    (1 << 24, 2),
                    (1 << 24, 3),
                    (1001, 4),
                    (1002, 5),
                    (1003, 6),
                    (1004, 7),
                    (1005, 8),
                ],
            ),
        ),
        (
            "two_equal_groups_highest_wins",
            make_synth_tx(
                6,
                &[
                    (1 << 24, 1),
                    (1 << 24, 2),
                    (1 << 24, 3),
                    (1 << 24, 4),
                    (1 << 22, 5),
                    (1 << 22, 6),
                    (1 << 22, 7),
                ],
            ),
        ),
        (
            "valid_4in_4mix_3change",
            make_synth_tx(
                4,
                &[
                    (1 << 26, 1),
                    (1 << 26, 2),
                    (1 << 26, 3),
                    (1 << 26, 4),
                    (500_000, 5),
                    (600_000, 6),
                    (700_000, 7),
                ],
            ),
        ),
    ];

    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    for (name, tx) in &synth_cases {
        let (is_mix, denom, count) = possible_coinjoin(tx);
        let go = oracle.call("possible_coinjoin", json!({ "tx_hex": encode_tx_hex(tx) }));
        assert_eq!(
            is_mix,
            go["is_mix"].as_bool().unwrap(),
            "{name}: is_mix mismatch"
        );
        assert_eq!(
            denom,
            go["mix_denom"].as_i64().unwrap(),
            "{name}: mix_denom mismatch"
        );
        assert_eq!(
            u64::from(count),
            go["mix_count"].as_u64().unwrap(),
            "{name}: mix_count mismatch"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Go oracle differential: Denomination selection & expiry
// ---------------------------------------------------------------------------

#[test]
fn oracle_denom_select_and_expiry_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    let smallest_denom = SPLIT_POINTS[SPLIT_POINTS.len() - 1];
    let cases: &[(i64, i64, i64, &str, u32)] = &[
        (0, 200_000_000, 10_000, "testnet3", 0),
        (smallest_denom - 1, 200_000_000, 10_000, "testnet3", 10),
        (smallest_denom, 200_000_000, 10_000, "testnet3", 100),
        (smallest_denom + 5_000, 200_000_000, 10_000, "testnet3", 100),
        (
            smallest_denom + 50_000,
            200_000_000,
            10_000,
            "testnet3",
            500,
        ),
        (100_000_000, 200_000_000, 10_000, "testnet3", 1_000),
        (100_000_000, 200_000_000, 100_000, "mainnet", 500_000),
        (500_000_000, 200_000_000, 10_000, "mainnet", 900_000),
        (1_000_000_000, 200_000_000, 10_000, "simnet", 64),
        (10_000_000_000, 15_000_000_000, 10_000, "mainnet", 800_000),
        (100_000_000_000, 15_000_000_000, 10_000, "mainnet", 800_000),
        (
            1_000_000_000_000,
            1_000_000_000_000,
            10_000,
            "mainnet",
            1_000_000,
        ),
        (1 << 24, 200_000_000, 10_000, "regnet", 20),
        ((1 << 24) + 2_500, 200_000_000, 10_000, "regnet", 20),
        ((1 << 24) * 4 + 3_000, 200_000_000, 10_000, "testnet3", 42),
        ((1 << 24) * 4 + 500_000, 200_000_000, 10_000, "testnet3", 42),
        (50_000_000, smallest_denom, 10_000, "simnet", 16),
        (50_000_000, 200_000_000, 0, "simnet", 16),
    ];

    for &(amount, sdiff, fee_rate, net, tip) in cases {
        let go = oracle.call(
            "denom_select",
            json!({
                "amount": amount,
                "sdiff": sdiff,
                "fee_rate": fee_rate,
                "net": net,
                "tip": tip,
            }),
        );

        assert_eq!(
            smallest_mix_change(Amount(fee_rate)).0,
            go["smallest_mix_change"].as_i64().unwrap(),
            "smallest_mix_change({fee_rate})"
        );

        let sel = select_mix_denomination(Amount(amount), Amount(sdiff), Amount(fee_rate));
        let go_found = go["found"].as_bool().unwrap();
        assert_eq!(
            sel.is_some(),
            go_found,
            "found mismatch for amount={amount} sdiff={sdiff} fee={fee_rate}"
        );
        if let Some(s) = sel {
            assert_eq!(
                s.split_idx as i64,
                go["split_idx"].as_i64().unwrap(),
                "split_idx mismatch for amount={amount} sdiff={sdiff} fee={fee_rate}"
            );
            assert_eq!(
                s.mix_value.0,
                go["mix_value"].as_i64().unwrap(),
                "mix_value mismatch for amount={amount} sdiff={sdiff} fee={fee_rate}"
            );
            assert_eq!(
                u64::from(s.count),
                go["count"].as_u64().unwrap(),
                "count mismatch for amount={amount} sdiff={sdiff} fee={fee_rate}"
            );
            assert_eq!(
                s.change_value.0,
                go["change_value"].as_i64().unwrap(),
                "change_value mismatch for amount={amount} sdiff={sdiff} fee={fee_rate}"
            );
        }

        let params = params_for(net);
        let me = max_expiry(tip, &params);
        assert_eq!(
            u64::from(me),
            go["max_expiry"].as_u64().unwrap(),
            "max_expiry mismatch for net={net} tip={tip}"
        );
        assert_eq!(
            u64::from(me.wrapping_sub(2)),
            go["dicemix_expiry"].as_u64().unwrap(),
            "dicemix_expiry mismatch for net={net} tip={tip}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. OQ5 (a): Wallet::open rejects negative mix_split_limit
// ---------------------------------------------------------------------------

#[test]
fn wallet_open_rejects_negative_mix_split_limit() {
    let params = testnet3_params();
    let store = Arc::new(memory_store());
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&[0x55; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");

    let bad_cfg = Config {
        mixing_enabled: true,
        mix_split_limit: -1,
        ..basic_config()
    };
    let Err(err) = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        PUB_PASS,
        bad_cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    ) else {
        panic!("negative mix_split_limit must fail");
    };
    assert!(
        err.is_kind(Kind::Invalid),
        "expected Kind::Invalid, got {err:?}"
    );

    let zero_cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 0,
        ..basic_config()
    };
    let w = Wallet::open(
        Arc::clone(&store),
        params,
        PUB_PASS,
        zero_cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("mix_split_limit == 0 must open");
    assert!(w.mixing_enabled());
}

// ---------------------------------------------------------------------------
// Test harness for wallet-level StakeShuffle E2E tests
// ---------------------------------------------------------------------------

struct LoopbackBackend {
    published_txs: Mutex<Vec<MsgTx>>,
    seen_tx_hashes: Mutex<HashSet<Hash>>,
    published_mix: Mutex<Vec<MixMessage>>,
    reject_duplicate_tx: bool,
    duplicate_rejections: AtomicUsize,
}

impl LoopbackBackend {
    fn new(reject_duplicate_tx: bool) -> Self {
        Self {
            published_txs: Mutex::new(Vec::new()),
            seen_tx_hashes: Mutex::new(HashSet::new()),
            published_mix: Mutex::new(Vec::new()),
            reject_duplicate_tx,
            duplicate_rejections: AtomicUsize::new(0),
        }
    }

    fn txs(&self) -> Vec<MsgTx> {
        self.published_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn mix_count(&self) -> usize {
        self.published_mix
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn duplicate_rejections(&self) -> usize {
        self.duplicate_rejections.load(Ordering::Relaxed)
    }
}

impl NetworkBackend for LoopbackBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        Ok(Vec::new())
    }

    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        let mut seen = self
            .seen_tx_hashes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut out = self
            .published_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for tx in txs {
            let h = tx.tx_hash();
            if !seen.insert(h) && self.reject_duplicate_tx {
                self.duplicate_rejections.fetch_add(1, Ordering::Relaxed);
                return Err(AnyError::new(format!("-40: already have transaction {h}")));
            }
            out.push(tx.clone());
        }
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError> {
        self.published_mix
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(msgs.iter().cloned());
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
        Ok(Amount(testnet3_params().minimum_stake_diff))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 2)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        (ctx.clone(), Cancel::noop())
    }
}

struct MixFx {
    w: Arc<Wallet>,
    backend: Arc<LoopbackBackend>,
    params: Params,
    sbits: i64,
    tip: i32,
    prev: Hash,
    nonce: u32,
    next_ext: u32,
    mixed_acct: u32,
    split_acct: u32,
}

impl MixFx {
    fn new(seed: &[u8], cfg: Config, reject_duplicate_tx: bool) -> Self {
        let params = testnet3_params();
        let store = Arc::new(memory_store());
        purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(seed),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let w = Wallet::open(
            Arc::clone(&store),
            params.clone(),
            PUB_PASS,
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open");
        w.unlock(PRIV_PASS, None).expect("unlock");
        let (mixed_acct, split_acct) = store
            .update(|tx| -> Result<(u32, u32), AnyError> {
                let m = w.manager();
                let mixed = m.new_account(tx, b"mixed")?;
                let split = m.new_account(tx, b"ticketsplit")?;
                for acct in [0, mixed, split] {
                    m.sync_account_to_addr_index(tx, acct, 7, 0)?;
                }
                Ok((mixed, split))
            })
            .expect("accounts");
        drop(w);
        let w = Arc::new(
            Wallet::open(
                store,
                params.clone(),
                PUB_PASS,
                cfg,
                Box::new(OsRandom),
                Limits::DEFAULT,
            )
            .expect("reopen"),
        );
        w.unlock(PRIV_PASS, None).expect("unlock");
        let backend = Arc::new(LoopbackBackend::new(reject_duplicate_tx));
        w.set_network_backend(Some(backend.clone()));
        let genesis = params.genesis_hash;
        let sbits = params.minimum_stake_diff;
        Self {
            w,
            backend,
            params,
            sbits,
            tip: 0,
            prev: genesis,
            nonce: 0,
            next_ext: 0,
            mixed_acct,
            split_acct,
        }
    }

    fn pay(&mut self, acct: u32) -> Vec<u8> {
        let child = self.next_ext % 8;
        self.next_ext += 1;
        self.w
            .address_at_idx(acct, 0, child)
            .expect("addr")
            .address()
            .payment_script()
            .1
    }

    fn foreign_in(&mut self) -> TxIn {
        self.nonce += 1;
        let mut h = [0xeeu8; 32];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        TxIn {
            previous_out_point: OutPoint {
                hash: Hash(h),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 0,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }
    }

    fn make_header(&self, height: i32) -> BlockHeader {
        BlockHeader {
            version: 0,
            prev_block: self.prev,
            merkle_root: Hash::ZERO,
            stake_root: Hash::ZERO,
            vote_bits: 1,
            final_state: [0; 6],
            voters: 0,
            fresh_stake: 0,
            revocations: 0,
            pool_size: 0,
            bits: 0,
            sbits: self.sbits,
            height: u32::try_from(height).unwrap(),
            size: 0,
            timestamp: 1_700_000_000 + u32::try_from(height).unwrap(),
            nonce: 0,
            extra_data: [0; 32],
            stake_version: 0,
        }
    }

    fn fund_mined(&mut self, acct: u32, amounts: &[i64]) -> Hash {
        let tx_in = vec![self.foreign_in()];
        let tx_out: Vec<TxOut> = amounts
            .iter()
            .map(|&v| TxOut {
                value: v,
                version: 0,
                pk_script: self.pay(acct),
            })
            .collect();
        let msg = MsgTx {
            version: 1,
            tx_in,
            tx_out,
            ..MsgTx::default()
        };
        let hash = msg.tx_hash();
        let rec = TxRecord::from_msg_tx(msg, RECEIVED).expect("record");
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        let height = self.tip + 1;
        let h = self.make_header(height);
        let bh = h.block_hash();
        let bytes = HeaderBytes(h.serialize());
        let bh32 = Hash32(bh.0);
        let meta = BlockMeta::from_header(&bh32, &bytes);
        let n = u32::try_from(amounts.len()).unwrap();
        self.w
            .store()
            .update(|tx| -> Result<(), AnyError> {
                let ts = self.w.tx_store();
                ts.extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))?;
                ts.insert_mined_tx(tx, &rec, &bh32)?;
                for i in 0..n {
                    ts.add_credit(tx, &rec, Some(&meta), i, false, acct)?;
                }
                Ok(())
            })
            .expect("mine");
        self.tip = height;
        self.prev = bh;
        hash
    }

    fn mine_empty_block(&mut self) {
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        let height = self.tip + 1;
        let h = self.make_header(height);
        let bh = h.block_hash();
        let bytes = HeaderBytes(h.serialize());
        let bh32 = Hash32(bh.0);
        self.w
            .store()
            .update(|tx| -> Result<(), AnyError> {
                self.w
                    .tx_store()
                    .extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))?;
                Ok(())
            })
            .expect("mine empty");
        self.tip = height;
        self.prev = bh;
    }

    fn mine_tx_into_next_block(&mut self, msg: MsgTx) {
        let rec = TxRecord::from_msg_tx(msg, RECEIVED).expect("record");
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        let height = self.tip + 1;
        let h = self.make_header(height);
        let bh = h.block_hash();
        let bytes = HeaderBytes(h.serialize());
        let bh32 = Hash32(bh.0);
        self.w
            .store()
            .update(|tx| -> Result<(), AnyError> {
                let ts = self.w.tx_store();
                ts.extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))?;
                ts.insert_mined_tx(tx, &rec, &bh32)?;
                Ok(())
            })
            .expect("mine tx");
        self.tip = height;
        self.prev = bh;
    }
}

fn make_fast_hooks(
    wait_tx: crossbeam_channel::Sender<()>,
    tick_rx: crossbeam_channel::Receiver<u64>,
) -> TestHooks {
    let before_run: TestHookFn = Arc::new(|hctx: &mut TestHookContext<'_>| {
        let now = std::time::Instant::now();
        hctx.deadlines.recv_ke = now + Duration::from_secs(5);
        hctx.deadlines.recv_ct = now + Duration::from_secs(10);
        hctx.deadlines.recv_sr = now + Duration::from_secs(15);
        hctx.deadlines.recv_dc = now + Duration::from_secs(20);
        hctx.deadlines.recv_dcrs = now + Duration::from_millis(300);
        hctx.deadlines.recv_cm = now + Duration::from_secs(25);
    });
    TestHooks {
        test_waiting: Some(wait_tx),
        test_tick: Some(tick_rx),
        before_run: Some(before_run),
        stage_timeout_override: Some(Duration::from_secs(10)),
        zero_jitter: true,
        ..TestHooks::default()
    }
}

/// Complete the initial epoch + warming ticks so `Wallet::run`'s mixing client
/// is ready to accept `dicemix` requests.
fn warm_mix_client(
    wait_rx: &crossbeam_channel::Receiver<()>,
    tick_tx: &crossbeam_channel::Sender<u64>,
) {
    // Tick 1: finish initial waitForEpoch.
    wait_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("tick 1 wait");
    tick_tx.send(now_unix_secs()).expect("tick 1 send");
    // Tick 2: finish warming delay.
    wait_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("tick 2 wait");
    tick_tx.send(now_unix_secs()).expect("tick 2 send");
}

fn spawn_epoch_driver(
    w: Arc<Wallet>,
    wait_rx: crossbeam_channel::Receiver<()>,
    tick_tx: crossbeam_channel::Sender<u64>,
    min_prs: usize,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        // Wait for the epoch ticker to enter its post-warming wait.
        if wait_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            return;
        }
        // Wait until all local PRs are submitted into the mixpool before firing
        // the epoch tick so all local peers pair into a single session.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !stop.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            if w.mixpool().mix_prs().len() >= min_prs {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if tick_tx.send(now_unix_secs()).is_err() {
            return;
        }
        // Hold channels open without firing extra ticks until the test stops.
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(25));
        }
    })
}

// ---------------------------------------------------------------------------
// 4. Wallet::mix_account + Wallet::mix_output + disabled / throttled errors
// ---------------------------------------------------------------------------

#[test]
fn wallet_mix_account_and_mix_output_e2e() {
    // (a) Disabled wallet rejects mix_account / mix_output and run() returns Ok immediately.
    {
        let mut cfg = basic_config();
        cfg.mixing_enabled = false;
        let mut fx = MixFx::new(&[0x11; 32], cfg, false);
        let fund_hash = fx.fund_mined(0, &[100_000_000]);
        fx.mine_empty_block();
        let ctx = Ctx::background();
        fx.w.run(&ctx).expect("disabled run returns Ok");
        let err =
            fx.w.mix_account(&ctx, 0, fx.mixed_acct, 0)
                .expect_err("disabled mix_account");
        assert!(err.is_kind(Kind::Invalid), "got {err:?}");
        let op = OutPoint {
            hash: fund_hash,
            index: 0,
            tree: 0,
        };
        let err =
            fx.w.mix_output(&ctx, &op, 0, fx.mixed_acct, 0)
                .expect_err("disabled mix_output");
        assert!(err.is_kind(Kind::Invalid), "got {err:?}");
    }

    // (b) mix_split_limit == 0 throttles mix_output with ERR_THROTTLED_MIX_REQUEST.
    {
        let cfg = Config {
            mixing_enabled: true,
            mix_split_limit: 0,
            relay_fee: Amount(10_000),
            ..basic_config()
        };
        let mut fx = MixFx::new(&[0x22; 32], cfg, false);
        let fund_hash = fx.fund_mined(0, &[100_000_000]);
        fx.mine_empty_block();
        let ctx = Ctx::background();
        let op = OutPoint {
            hash: fund_hash,
            index: 0,
            tree: 0,
        };
        let err =
            fx.w.mix_output(&ctx, &op, 0, fx.mixed_acct, 0)
                .expect_err("throttled mix_output");
        assert!(
            err.is(&ERR_THROTTLED_MIX_REQUEST),
            "expected ERR_THROTTLED_MIX_REQUEST, got {err:?}"
        );
    }

    // (c) Full 4-UTXO CoinShuffle++ mix via Wallet::run + Wallet::mix_account.
    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        relay_fee: Amount(10_000),
        ..basic_config()
    };
    let mut fx = MixFx::new(&[0x33; 32], cfg, false);
    // 4 UTXOs of ~1 DCR each with distinct values (testnet3 minimum sdiff =
    // 0.2 DCR -> selects 1<<24 = 0.16777216 DCR x 4 per peer = 16 mixed outputs
    // + 4 distinct change outputs).
    let _ = fx.fund_mined(0, &[100_000_000, 101_000_000, 102_000_000, 103_000_000]);
    fx.mine_empty_block(); // 2 confirmations (mix_account requires min_conf = 2)

    let (wait_tx, wait_rx) = unbounded();
    let (tick_tx, tick_rx) = unbounded();
    fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let w_run = Arc::clone(&fx.w);
    let run_handle = thread::spawn(move || w_run.run(&run_ctx));
    warm_mix_client(&wait_rx, &tick_tx);

    let stop_driver = Arc::new(AtomicBool::new(false));
    let driver = spawn_epoch_driver(
        Arc::clone(&fx.w),
        wait_rx,
        tick_tx,
        4,
        Arc::clone(&stop_driver),
    );

    let (mix_ctx, _mix_cancel) = Ctx::background().with_cancel();
    fx.w.mix_account(&mix_ctx, 0, fx.mixed_acct, 0)
        .expect("mix_account must complete CoinShuffle++ session");

    stop_driver.store(true, Ordering::Relaxed);
    run_cancel.cancel();
    run_handle
        .join()
        .expect("run thread join")
        .expect("Wallet::run clean shutdown");
    let _ = driver.join();

    let published = fx.backend.txs();
    assert_eq!(published.len(), 1, "expected 1 published coinjoin");
    assert!(
        fx.backend.mix_count() >= 4,
        "expected mix messages published"
    );

    let cj = &published[0];
    let (is_mix, denom, count) = possible_coinjoin(cj);
    let outs_dbg: Vec<(i64, usize)> = cj
        .tx_out
        .iter()
        .map(|o| (o.value, o.pk_script.len()))
        .collect();
    assert!(
        is_mix,
        "published tx must satisfy possible_coinjoin: inputs={} outs={outs_dbg:?} res=({is_mix}, {denom}, {count})",
        cj.tx_in.len()
    );
    assert_eq!(denom, 1 << 24, "expected 1<<24 denomination");
    assert_eq!(count, 16, "expected 16 mixed outputs (4 peers x 4)");

    // Verify wallet recorded the coinjoin in its store, then mine it to check
    // get_coinjoin_txs_sum_by_acct.
    let cj_hash = cj.tx_hash();
    fx.w.store()
        .view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            let _ = fx.w.tx_store().tx_details(&mut r, &Hash32(cj_hash.0))?;
            Ok(())
        })
        .expect("coinjoin must be recorded in wallet store");

    fx.mine_tx_into_next_block(cj.clone());
    let sums =
        fx.w.get_coinjoin_txs_sum_by_acct()
            .expect("get_coinjoin_txs_sum_by_acct");
    assert_eq!(
        sums.get(&fx.mixed_acct).copied().unwrap_or(0),
        16,
        "mixed account must credit all 16 mixed outputs: {sums:?}"
    );
}

// ---------------------------------------------------------------------------
// 5. Concurrent mixed ticket purchase (mixed_split + OQ4 (a) + trickle)
// ---------------------------------------------------------------------------

#[test]
fn wallet_mixed_ticket_purchase_e2e() {
    // (a) Disabled wallet rejects mixing = true ticket purchase.
    {
        let mut cfg = basic_config();
        cfg.mixing_enabled = false;
        let fx = MixFx::new(&[0x44; 32], cfg, false);
        let mut req = PurchaseTicketsRequest {
            count: 1,
            source_account: 0,
            change_account: 0,
            mixing: true,
            mixed_account: fx.mixed_acct,
            mixed_account_branch: 0,
            mixed_split_account: fx.split_acct,
            ..PurchaseTicketsRequest::default()
        };
        let err =
            fx.w.purchase_tickets(&Ctx::background(), &*fx.backend, &mut req)
                .expect_err("disabled mixing purchase_tickets");
        assert!(err.is_kind(Kind::Invalid), "got {err:?}");
    }

    // (b) 4 concurrent mixed ticket purchases share 1 CoinShuffle++ split tx,
    // tolerate OQ4 (a) duplicate split publish errors (-40), trickle fast via
    // override, and route reward commitments to (mixed_account, branch).
    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        relay_fee: Amount(10_000),
        ..basic_config()
    };
    let mut fx = MixFx::new(&[0x55; 32], cfg, true);
    // 4 UTXOs of 3 DCR each (sdiff = 2 DCR on testnet3).
    let _ = fx.fund_mined(0, &[300_000_000, 300_000_000, 300_000_000, 300_000_000]);
    fx.mine_empty_block();

    fx.w.set_mix_trickle_override(Some((Duration::from_millis(5), Duration::from_millis(10))));

    let (wait_tx, wait_rx) = unbounded();
    let (tick_tx, tick_rx) = unbounded();
    fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let w_run = Arc::clone(&fx.w);
    let run_handle = thread::spawn(move || w_run.run(&run_ctx));
    warm_mix_client(&wait_rx, &tick_tx);

    let stop_driver = Arc::new(AtomicBool::new(false));
    let driver = spawn_epoch_driver(
        Arc::clone(&fx.w),
        wait_rx,
        tick_tx,
        4,
        Arc::clone(&stop_driver),
    );

    let mut handles = Vec::new();
    for _ in 0..4 {
        let w = Arc::clone(&fx.w);
        let nb = Arc::clone(&fx.backend);
        let mixed_acct = fx.mixed_acct;
        let split_acct = fx.split_acct;
        handles.push(thread::spawn(move || {
            let (ctx, _cancel) = Ctx::background().with_cancel();
            let mut req = PurchaseTicketsRequest {
                count: 1,
                source_account: 0,
                change_account: 0,
                voting_account: 0,
                min_conf: 1,
                mixing: true,
                mixed_account: mixed_acct,
                mixed_account_branch: 0,
                mixed_split_account: split_acct,
                ..PurchaseTicketsRequest::default()
            };
            w.purchase_tickets(&ctx, &*nb, &mut req)
        }));
    }

    let mut responses = Vec::new();
    for h in handles {
        let resp = h
            .join()
            .expect("purchase thread join")
            .expect("mixed purchase_tickets must succeed");
        responses.push(resp);
    }

    stop_driver.store(true, Ordering::Relaxed);
    run_cancel.cancel();
    run_handle
        .join()
        .expect("run thread join")
        .expect("Wallet::run clean shutdown");
    let _ = driver.join();

    // All 4 callers received the exact same merged split tx.
    let mut split_hashes: HashSet<Hash> = HashSet::new();
    let mut spent_split_indices: HashSet<u32> = HashSet::new();
    let mut ticket_hashes: HashSet<Hash> = HashSet::new();

    for resp in &responses {
        let split_tx = resp.split_tx.as_ref().expect("split_tx present");
        split_hashes.insert(split_tx.tx_hash());
        assert_eq!(resp.tickets.len(), 1, "each caller buys 1 ticket");
        let ticket = &resp.tickets[0];
        ticket_hashes.insert(ticket.tx_hash());
        assert_eq!(ticket.tx_in.len(), 1);
        assert_eq!(ticket.tx_in[0].previous_out_point.hash, split_tx.tx_hash());
        spent_split_indices.insert(ticket.tx_in[0].previous_out_point.index);

        // Verify subsidy commitment address belongs to (mixed_account, branch 0).
        let commit_script = &ticket.tx_out[1].pk_script;
        let commit_addr = addr_from_sstx_pk_scr_commitment(commit_script, &fx.params)
            .expect("valid sstx commitment");
        let commit_acct =
            fx.w.store()
                .view(|tx| -> Result<u32, AnyError> {
                    let mut r = tx;
                    fx.w.manager().addr_account(&mut r, &commit_addr)
                })
                .expect("lookup commitment address account");
        assert_eq!(
            commit_acct, fx.mixed_acct,
            "mixed ticket subsidy commitment must belong to mixed_account"
        );
    }

    assert_eq!(
        split_hashes.len(),
        1,
        "all 4 tickets share 1 CoinShuffle++ split tx"
    );
    assert_eq!(
        spent_split_indices.len(),
        4,
        "each ticket spends a distinct mixed split output"
    );
    assert_eq!(ticket_hashes.len(), 4, "4 distinct tickets published");

    // OQ4 (a): `dicemix` published the split tx once, and all 4 callers' Step 9
    // re-publishes received `-40: already have transaction` and were tolerated.
    assert!(
        fx.backend.duplicate_rejections() >= 4,
        "expected >= 4 duplicate split publish rejections tolerated, got {}",
        fx.backend.duplicate_rejections()
    );

    // Check published tx inventory: 1 split tx + 4 tickets = 5 unique txs.
    let unique_published: HashMap<Hash, MsgTx> = fx
        .backend
        .txs()
        .into_iter()
        .map(|t| (t.tx_hash(), t))
        .collect();
    assert_eq!(unique_published.len(), 5, "1 coinjoin split + 4 tickets");
}

#[test]
fn mix_account_skips_op_sstxchange_outputs() {
    let cfg = Config {
        mixing_enabled: true,
        ..Config::default()
    };
    let mut fx = MixFx::new(b"wallet-q16-op-sstxchange-skip-seed", cfg, false);

    // Mine an SStx paying a 1.0 DCR OP_SSTXCHANGE credit to account 0.
    let xaddr = fx.w.address_at_idx(0, 0, 0).expect("addr");
    let addr = xaddr.address();
    let (vote_ver, vote_script) = addr.voting_rights_script().expect("vote script");
    let (commit_ver, commit_script) = addr
        .reward_commitment_script(20_000_000, 0, 1 << 14)
        .expect("commit script");
    let (chg_ver, chg_script) = addr.stake_change_script().expect("stake change script");
    assert_eq!(chg_script[0], dcroxide_txscript::OP_SSTXCHANGE);

    let sstx = MsgTx {
        version: 1,
        tx_in: vec![fx.foreign_in()],
        tx_out: vec![
            TxOut {
                value: 20_000_000,
                version: vote_ver,
                pk_script: vote_script,
            },
            TxOut {
                value: 0,
                version: commit_ver,
                pk_script: commit_script,
            },
            TxOut {
                value: 100_000_000,
                version: chg_ver,
                pk_script: chg_script,
            },
        ],
        ..MsgTx::default()
    };
    let rec = TxRecord::from_msg_tx(sstx, RECEIVED).expect("record");
    let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
    let height = fx.tip + 1;
    let h = fx.make_header(height);
    let bh = h.block_hash();
    let bytes = HeaderBytes(h.serialize());
    let bh32 = Hash32(bh.0);
    let meta = BlockMeta::from_header(&bh32, &bytes);
    fx.w.store()
        .update(|tx| -> Result<(), AnyError> {
            let ts = fx.w.tx_store();
            ts.extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))?;
            ts.insert_mined_tx(tx, &rec, &bh32)?;
            ts.add_credit(tx, &rec, Some(&meta), 2, false, 0)?;
            Ok(())
        })
        .expect("insert sstxchange credit");
    fx.tip = height;
    fx.prev = bh;

    // Advance 2 blocks so the OP_SSTXCHANGE credit has >= 2 confirmations.
    for _ in 0..2 {
        let next_h = fx.tip + 1;
        let hdr = fx.make_header(next_h);
        let next_bh = hdr.block_hash();
        let hbytes = HeaderBytes(hdr.serialize());
        let next_bh32 = Hash32(next_bh.0);
        fx.w.store()
            .update(|tx| {
                fx.w.tx_store()
                    .extend_main_chain(tx, &hbytes, &next_bh32, Some(empty.bytes()))
            })
            .expect("extend chain");
        fx.tip = next_h;
        fx.prev = next_bh;
    }

    // Without Wallet::run started, any attempted mix_output would fail with
    // "mixing client is not running". Returning Ok(()) proves mix_account
    // skipped the OP_SSTXCHANGE credit cleanly per OQ5 (a) / Spec 13 Q16.
    fx.w.mix_account(&Ctx::background(), 0, fx.mixed_acct, 0)
        .expect("mix_account must cleanly skip OP_SSTXCHANGE outputs");
}

// ---------------------------------------------------------------------------
// 6. Spec 13 §5.8 mixed + VSP UTXO-split guard & small fee UTXO reallocation
// ---------------------------------------------------------------------------

fn start_mock_vsp_for_mix(params: &Params, key_seed: [u8; 32]) -> MockVspServer {
    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [0xcd; 20],
    }
    .encode();
    MockVspServer::start(key_seed, move |req| match req.path.as_str() {
        "/api/v3/vspinfo" => MockResponse::ok_signed(
            json!({"apiversions": [3], "timestamp": 1, "feepercentage": 1.0}).to_string(),
        ),
        "/api/v3/feeaddress" => MockResponse::ok_signed(
            json!({
                "timestamp": 2,
                "feeaddress": fee_addr,
                "feeamount": 50_000,
                "expiration": 9_999_999_999i64,
                "request": base64_std_encode(&req.body),
            })
            .to_string(),
        ),
        "/api/v3/payfee" => MockResponse::ok_signed(
            json!({"timestamp": 3, "request": base64_std_encode(&req.body)}).to_string(),
        ),
        "/api/v3/ticketstatus" => MockResponse::ok_signed(
            json!({
                "timestamp": 4,
                "ticketconfirmed": true,
                "feetxstatus": "confirmed",
                "feetxhash": "",
                "votechoices": {},
                "tspendpolicy": {},
                "treasurypolicy": {},
                "request": base64_std_encode(&req.body),
            })
            .to_string(),
        ),
        _ => MockResponse::status(404, b""),
    })
}

fn new_simnet_mix_fx(seed: &[u8], cfg: Config, reject_duplicate_tx: bool) -> MixFx {
    let params = simnet_params();
    let store = Arc::new(memory_store());
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create simnet");
    let w = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open simnet");
    w.unlock(PRIV_PASS, None).expect("unlock");
    let (mixed_acct, split_acct) = store
        .update(|tx| -> Result<(u32, u32), AnyError> {
            let m = w.manager();
            let mixed = m.new_account(tx, b"mixed")?;
            let split = m.new_account(tx, b"ticketsplit")?;
            for acct in [0, mixed, split] {
                m.sync_account_to_addr_index(tx, acct, 15, 0)?;
            }
            Ok((mixed, split))
        })
        .expect("accounts");
    drop(w);
    let w = Arc::new(
        Wallet::open(
            store,
            params.clone(),
            PUB_PASS,
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("reopen simnet"),
    );
    w.unlock(PRIV_PASS, None).expect("unlock");
    let backend = Arc::new(LoopbackBackend::new(reject_duplicate_tx));
    w.set_network_backend(Some(backend.clone()));
    let genesis = params.genesis_hash;
    let mut fx = MixFx {
        w,
        backend,
        params,
        sbits: 200_000_000,
        tip: 0,
        prev: genesis,
        nonce: 0,
        next_ext: 0,
        mixed_acct,
        split_acct,
    };
    // Advance past simnet StakeValidationHeight (144) so VSP fee estimates are > 0.
    for _ in 0..150 {
        fx.mine_empty_block();
    }
    assert_eq!(
        fx.w.next_stake_difficulty().expect("sdiff"),
        Amount(200_000_000),
        "simnet fixture must exercise a 2 DCR stake difficulty"
    );
    fx
}

#[test]
fn mixed_ticket_purchase_with_vsp_never_authors_unmixed_split_in_mixed_account() {
    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        relay_fee: Amount(10_000),
        vsp_max_fee: Amount(20_000_000),
        ..basic_config()
    };

    // Case A: Single 5 DCR UTXO in `mixed` (sdiff = 2 DCR).
    // Must fail with InsufficientBalance per Spec 13 §5.8 item 2, never publish
    // an unmixed UTXO split tx inside `mixed`, and never leak locked outpoints.
    {
        let mut fx = new_simnet_mix_fx(b"mixed-vsp-no-split-single-utxo-01", cfg, false);
        let _ = fx.fund_mined(fx.mixed_acct, &[500_000_000]);
        fx.mine_empty_block();

        let (wait_tx, wait_rx) = unbounded();
        let (tick_tx, tick_rx) = unbounded();
        fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));
        let (run_ctx, run_cancel) = Ctx::background().with_cancel();
        let w_run = Arc::clone(&fx.w);
        let run_handle = thread::spawn(move || w_run.run(&run_ctx));
        warm_mix_client(&wait_rx, &tick_tx);

        let server = start_mock_vsp_for_mix(&fx.params, [0x21; 32]);
        let client =
            fx.w.vsp(VspClientConfig {
                url: server.url(),
                pub_key: server.pub_key_base64(),
                policy: VspPolicy {
                    max_fee: Amount(20_000_000),
                    change_acct: 0,
                    fee_acct: fx.mixed_acct,
                },
            })
            .expect("vsp client");

        let mut req = PurchaseTicketsRequest {
            count: 1,
            source_account: fx.mixed_acct,
            voting_account: fx.mixed_acct,
            change_account: 0,
            min_conf: 1,
            mixing: true,
            mixed_account: fx.mixed_acct,
            mixed_account_branch: 1,
            mixed_split_account: fx.mixed_acct,
            vsp_client: Some(Arc::clone(&client)),
            ..PurchaseTicketsRequest::default()
        };
        let err =
            fx.w.purchase_tickets(&Ctx::background(), &*fx.backend, &mut req)
                .expect_err("single UTXO in mixed account with VSP must fail cleanly");
        run_cancel.cancel();
        run_handle
            .join()
            .expect("run join")
            .expect("Wallet::run shutdown");
        assert!(
            err.is_kind(Kind::InsufficientBalance),
            "expected Kind::InsufficientBalance, got: {err:?}"
        );
        assert!(
            fx.backend.txs().is_empty(),
            "Spec 13 §5.8: must NEVER broadcast an unmixed UTXO split tx inside mixed account"
        );
        assert!(
            fx.w.locked_outpoints("*").unwrap().is_empty(),
            "no outpoints may remain locked after clean failure"
        );
        fx.w.stop_vsp_clients();
    }

    // Case B: Two sub-sdiff mixed outputs [1.50 DCR, 1.50 DCR] (total 3.00 DCR > 2 DCR
    // sdiff, but reserving either for VSP fee leaves only 1.50 DCR < 2 DCR).
    {
        let mut fx = new_simnet_mix_fx(b"mixed-vsp-no-split-two-sub-sdiff2", cfg, false);
        let _ = fx.fund_mined(fx.mixed_acct, &[150_000_000, 150_000_000]);
        fx.mine_empty_block();

        let (wait_tx, wait_rx) = unbounded();
        let (tick_tx, tick_rx) = unbounded();
        fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));
        let (run_ctx, run_cancel) = Ctx::background().with_cancel();
        let w_run = Arc::clone(&fx.w);
        let run_handle = thread::spawn(move || w_run.run(&run_ctx));
        warm_mix_client(&wait_rx, &tick_tx);

        let server = start_mock_vsp_for_mix(&fx.params, [0x22; 32]);
        let client =
            fx.w.vsp(VspClientConfig {
                url: server.url(),
                pub_key: server.pub_key_base64(),
                policy: VspPolicy {
                    max_fee: Amount(20_000_000),
                    change_acct: 0,
                    fee_acct: fx.mixed_acct,
                },
            })
            .expect("vsp client");

        let mut req = PurchaseTicketsRequest {
            count: 1,
            source_account: fx.mixed_acct,
            voting_account: fx.mixed_acct,
            change_account: 0,
            min_conf: 1,
            mixing: true,
            mixed_account: fx.mixed_acct,
            mixed_account_branch: 1,
            mixed_split_account: fx.mixed_acct,
            vsp_client: Some(Arc::clone(&client)),
            ..PurchaseTicketsRequest::default()
        };
        let err =
            fx.w.purchase_tickets(&Ctx::background(), &*fx.backend, &mut req)
                .expect_err("two sub-sdiff UTXOs in mixed account with VSP must fail cleanly");
        run_cancel.cancel();
        run_handle
            .join()
            .expect("run join")
            .expect("Wallet::run shutdown");
        assert!(
            err.is_kind(Kind::InsufficientBalance),
            "expected Kind::InsufficientBalance, got: {err:?}"
        );
        assert!(
            fx.backend.txs().is_empty(),
            "must NEVER broadcast an unmixed UTXO split tx inside mixed account"
        );
        assert!(
            fx.w.locked_outpoints("*").unwrap().is_empty(),
            "no outpoints may remain locked after clean failure"
        );
        fx.w.stop_vsp_clients();
    }
}

#[test]
fn mixed_ticket_purchase_with_vsp_sub_sdiff_utxos_succeeds_via_reallocation() {
    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        vsp_max_fee: Amount(20_000_000),
        ..basic_config()
    };
    let mut fx = new_simnet_mix_fx(b"mixed-vsp-sub-sdiff-realloc-test!", cfg, true);
    // Create 4 isolated mixed accounts (peer 0 buys 2 tickets from 4x 1.50 DCR +
    // 2x 0.10 DCR; peers 1..3 each buy 1 ticket from 2x 1.50 DCR + 1x 0.10 DCR).
    // Every account's large mixed outputs are strictly below the 2.00 DCR sdiff
    // (mirroring real StakeShuffle denominations), so every peer must reserve
    // its 0.10 DCR output(s) for VSP fees and leave the 1.50 DCR outputs for the
    // CoinShuffle++ split tx — zero unmixed UTXO splits and zero large-output waste.
    let peer_accounts: Vec<(u32, i64)> = {
        let mut accts = vec![(fx.mixed_acct, 2i64)];
        for idx in 1..4u32 {
            let name = format!("mixed_peer_{idx}");
            let acct =
                fx.w.next_account(&Ctx::background(), name.as_bytes())
                    .expect("create peer mixed account");
            fx.w.store()
                .update(|tx| -> Result<(), AnyError> {
                    fx.w.manager().sync_account_to_addr_index(tx, acct, 15, 0)?;
                    Ok(())
                })
                .expect("sync peer account addresses");
            accts.push((acct, 1i64));
        }
        accts
    };
    let mut small_fee_outpoints: HashSet<(Hash, u32)> = HashSet::new();
    let p0_hash = fx.fund_mined(
        peer_accounts[0].0,
        &[
            150_000_000,
            150_000_000,
            150_000_000,
            150_000_000,
            10_000_000,
            10_000_000,
        ],
    );
    small_fee_outpoints.insert((p0_hash, 4));
    small_fee_outpoints.insert((p0_hash, 5));
    for &(acct, _) in &peer_accounts[1..] {
        let h = fx.fund_mined(acct, &[150_000_000, 150_000_000, 10_000_000]);
        small_fee_outpoints.insert((h, 2));
    }
    fx.mine_empty_block();

    fx.w.set_mix_trickle_override(Some((Duration::from_millis(5), Duration::from_millis(10))));

    let server = start_mock_vsp_for_mix(&fx.params, [0x23; 32]);
    let client =
        fx.w.vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: fx.mixed_acct,
            },
        })
        .expect("vsp client");
    client.set_jitter_override(Some(Duration::from_millis(15)));

    let (wait_tx, wait_rx) = unbounded();
    let (tick_tx, tick_rx) = unbounded();
    fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let w_run = Arc::clone(&fx.w);
    let run_handle = thread::spawn(move || w_run.run(&run_ctx));
    warm_mix_client(&wait_rx, &tick_tx);

    let stop_driver = Arc::new(AtomicBool::new(false));
    let driver = spawn_epoch_driver(
        Arc::clone(&fx.w),
        wait_rx,
        tick_tx,
        4,
        Arc::clone(&stop_driver),
    );

    let mut handles = Vec::new();
    for (mixed_acct, count) in peer_accounts {
        let w = Arc::clone(&fx.w);
        let nb = Arc::clone(&fx.backend);
        let vsp = Arc::clone(&client);
        handles.push(thread::spawn(move || {
            let (ctx, _cancel) = Ctx::background().with_cancel();
            let mut req = PurchaseTicketsRequest {
                count,
                source_account: mixed_acct,
                voting_account: mixed_acct,
                change_account: 0,
                min_conf: 1,
                mixing: true,
                mixed_account: mixed_acct,
                mixed_account_branch: 1,
                mixed_split_account: mixed_acct,
                vsp_client: Some(vsp),
                ..PurchaseTicketsRequest::default()
            };
            (count, w.purchase_tickets(&ctx, &*nb, &mut req))
        }));
    }

    let mut ticket_hashes = Vec::new();
    let mut split_txs = Vec::new();
    for h in handles {
        let (expected_count, res) = h.join().expect("purchase thread join");
        let resp = res.expect("mixed VSP ticket purchase with sub-sdiff UTXOs must succeed");
        assert_eq!(resp.ticket_hashes.len(), expected_count as usize);
        if let Some(stx) = resp.split_tx {
            split_txs.push(stx);
        }
        ticket_hashes.extend(resp.ticket_hashes);
    }
    assert_eq!(ticket_hashes.len(), 5, "2 + 1 + 1 + 1 = 5 mixed tickets");
    // None of the 0.10 DCR small outputs may be consumed by the split tx — all
    // five 0.10 DCR outputs were reserved exclusively for VSP fees while the
    // 1.50 DCR outputs funded the CoinShuffle++ ticket split.
    assert!(
        split_txs[0].tx_in.iter().all(|i| !small_fee_outpoints
            .contains(&(i.previous_out_point.hash, i.previous_out_point.index))),
        "split tx must leave all 0.10 DCR outputs for VSP fees"
    );

    stop_driver.store(true, Ordering::Relaxed);
    run_cancel.cancel();
    run_handle
        .join()
        .expect("run thread join")
        .expect("Wallet::run clean shutdown");
    let _ = driver.join();

    // Wait briefly for VSP fee payments to confirm, then stop VSP client.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if ticket_hashes
            .iter()
            .all(|h| fx.w.is_vsp_ticket_confirmed(h).unwrap_or(false))
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        ticket_hashes
            .iter()
            .all(|h| fx.w.is_vsp_ticket_confirmed(h).unwrap_or(false)),
        "all 5 mixed VSP tickets must complete fee payment & confirm"
    );

    // Unique published transactions on the wallet backend must be strictly 1
    // CoinShuffle++ split tx + 5 tickets (zero unmixed UTXO-split transactions!).
    let unique_published: HashMap<Hash, MsgTx> = fx
        .backend
        .txs()
        .into_iter()
        .map(|t| (t.tx_hash(), t))
        .collect();
    assert_eq!(
        unique_published.len(),
        6,
        "expected exactly 1 mixed split tx + 5 tickets (0 unmixed UTXO splits)"
    );
    fx.w.stop_vsp_clients();
}

#[test]
fn mixed_split_excludes_sstxchange_outputs() {
    use dcroxide_txscript::OP_SSTXCHANGE;

    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..basic_config()
    };
    let mut fx = new_simnet_mix_fx(b"mixed-split-exclude-sstxchange!!", cfg, false);

    // Fund `mixed_acct` ONLY with a matured OP_SSTXCHANGE-tagged P2PKH output
    // worth 5 DCR (well above the 2 DCR simnet ticket price). `dcrd`'s mixpool
    // rejects OP_SSTXCHANGE with bannable ErrInvalidUTXOProof, so `mixed_split`
    // must exclude it and return InsufficientBalance instead of building a PR.
    let addr =
        fx.w.new_external_address(
            &Ctx::background(),
            fx.mixed_acct,
            purse_wallet::GapPolicy::Ignore,
        )
        .expect("mixed addr");
    let (_, p2pkh) = addr.payment_script();
    let mut sstxchange_script = Vec::with_capacity(p2pkh.len() + 1);
    sstxchange_script.push(OP_SSTXCHANGE);
    sstxchange_script.extend_from_slice(&p2pkh);
    let mut fake_in = [0u8; 32];
    fake_in[0] = 0x77;
    let tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash(fake_in),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 500_000_000,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 500_000_000,
            version: 0,
            pk_script: sstxchange_script,
        }],
        ..MsgTx::default()
    };
    fx.mine_tx_into_next_block(tx);
    // Advance past SStxChangeMaturity (16 blocks on simnet) so the output is mature.
    for _ in 0..20 {
        fx.mine_empty_block();
    }

    let (wait_tx, wait_rx) = unbounded();
    let (tick_tx, tick_rx) = unbounded();
    fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));
    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let w_run = Arc::clone(&fx.w);
    let run_handle = thread::spawn(move || w_run.run(&run_ctx));
    warm_mix_client(&wait_rx, &tick_tx);

    let mut req = PurchaseTicketsRequest {
        count: 1,
        source_account: fx.mixed_acct,
        voting_account: fx.mixed_acct,
        change_account: 0,
        min_conf: 1,
        mixing: true,
        mixed_account: fx.mixed_acct,
        mixed_account_branch: 1,
        mixed_split_account: fx.mixed_acct,
        ..PurchaseTicketsRequest::default()
    };
    let err =
        fx.w.purchase_tickets(&Ctx::background(), &*fx.backend, &mut req)
            .expect_err("mixed_split must not select OP_SSTXCHANGE outputs");
    run_cancel.cancel();
    let _ = run_handle.join();
    assert!(
        err.is_kind(Kind::InsufficientBalance),
        "expected InsufficientBalance when only OP_SSTXCHANGE is unspent, got: {err:?}"
    );
    assert!(
        fx.w.mixpool().mix_prs().is_empty(),
        "no PR may be submitted for an OP_SSTXCHANGE input"
    );
}

#[test]
fn mixed_split_cancels_promptly_when_ticket_price_changes() {
    use purse_wallet::MainTipChangedNotification;

    let cfg = Config {
        mixing_enabled: true,
        mix_split_limit: 4,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..basic_config()
    };
    let mut fx = new_simnet_mix_fx(b"mixed-split-sdiff-change-cancel!", cfg, false);
    let _ = fx.fund_mined(fx.mixed_acct, &[500_000_000]);
    fx.mine_empty_block();

    let (wait_tx, wait_rx) = unbounded();
    let (tick_tx, tick_rx) = unbounded();
    fx.w.set_mix_test_hooks(make_fast_hooks(wait_tx, tick_rx));
    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let w_run = Arc::clone(&fx.w);
    let run_handle = thread::spawn(move || w_run.run(&run_ctx));
    warm_mix_client(&wait_rx, &tick_tx);

    let w_buy = Arc::clone(&fx.w);
    let nb_buy = Arc::clone(&fx.backend);
    let buy_handle = thread::spawn(move || {
        let mut req = PurchaseTicketsRequest {
            count: 1,
            source_account: fx.mixed_acct,
            voting_account: fx.mixed_acct,
            change_account: 0,
            min_conf: 1,
            mixing: true,
            mixed_account: fx.mixed_acct,
            mixed_account_branch: 1,
            mixed_split_account: fx.mixed_acct,
            ..PurchaseTicketsRequest::default()
        };
        w_buy.purchase_tickets(&Ctx::background(), &*nb_buy, &mut req)
    });

    // Wait until the mixed split submits its PR at the old 2.00 DCR ticket price.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while fx.w.mixpool().mix_prs().is_empty() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fx.w.mixpool().mix_prs().len(), 1);

    // Connect a new block with a higher sdiff (3.00 DCR) and emit the tip
    // change notification (as SPV/RPC sync does at a difficulty window flip).
    fx.sbits = 300_000_000;
    fx.mine_empty_block();
    fx.w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![fx.prev],
            detached_blocks: Vec::new(),
            new_height: fx.tip,
        });

    let err = buy_handle
        .join()
        .expect("purchase thread")
        .expect_err("mixed_split must abort promptly when ticket price changes");
    let msg = err.to_string();
    assert!(
        msg.contains("ticket price changed"),
        "expected ticket price changed error, got: {msg}"
    );
    assert!(
        fx.w.locked_outpoints("*").unwrap().is_empty(),
        "inputs must be unlocked after price-change abort"
    );

    run_cancel.cancel();
    let _ = run_handle.join();
}
