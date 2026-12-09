// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Go oracle differential tests for ticket buyer window arithmetic and
//! end-to-end [`TB::run`] tests (spec 11 §5.13, §11).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small heights and amounts"
)]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::{mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
use purse_ctx::{Cancel, Ctx};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_logging::{LogBackend, LogFlags};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes, OpenOptions};
use purse_testutil::oracle_or_skip;
use purse_ticketbuyer::{Config as TbConfig, TB, WindowState};
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    Config as WalletConfig, FilterProof, GapPolicy, MainTipChangedNotification, MixMessage,
    NetworkBackend, RescanSave, Wallet, create,
};
use serde_json::json;

#[test]
fn oracle_ticketbuyer_window_arithmetic_parity() {
    let Some(mut oracle) = oracle_or_skip("staking") else {
        return;
    };

    for (net, window_size, heights) in [
        (
            "mainnet",
            mainnet_params().stake_diff_window_size as i32,
            (0..=300i32).collect::<Vec<_>>(),
        ),
        (
            "simnet",
            simnet_params().stake_diff_window_size as i32,
            // Include a reorg lowering height midway through a window.
            (0..=40i32).chain(28..=64i32).collect::<Vec<_>>(),
        ),
    ] {
        let go = oracle.call(
            "ticketbuyer_window",
            json!({
                "network": net,
                "heights": heights,
            }),
        );
        let go_steps = go.as_array().expect("steps array");
        assert_eq!(go_steps.len(), heights.len());

        let mut st = WindowState::default();
        for (i, &h) in heights.iter().enumerate() {
            let rust = st.advance(h, window_size);
            let g = &go_steps[i];
            assert_eq!(
                rust.cancelled,
                g["cancelled"].as_bool().unwrap(),
                "net={net} i={i} h={h} cancelled"
            );
            assert_eq!(
                rust.skipped,
                g["skipped"].as_bool().unwrap(),
                "net={net} i={i} h={h} skipped"
            );
            assert_eq!(
                rust.next_interval_start,
                g["next_interval_start"].as_i64().unwrap() as i32,
                "net={net} i={i} h={h} next_interval_start"
            );
            assert_eq!(
                rust.expiry,
                g["expiry"].as_i64().unwrap() as i32,
                "net={net} i={i} h={h} expiry"
            );
        }
    }
}

struct RecordingBackend {
    published: Mutex<Vec<MsgTx>>,
    sdiff: Amount,
}

impl RecordingBackend {
    fn new(sdiff: Amount) -> Arc<Self> {
        Arc::new(Self {
            published: Mutex::new(Vec::new()),
            sdiff,
        })
    }

    fn published(&self) -> Vec<MsgTx> {
        self.published.lock().unwrap().clone()
    }
}

impl NetworkBackend for RecordingBackend {
    fn blocks(&self, _ctx: &Ctx, _hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }
    fn cfilters_v2(&self, _ctx: &Ctx, _hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        Ok(Vec::new())
    }
    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.published.lock().unwrap().extend(txs.iter().cloned());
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
        Ok(self.sdiff)
    }
    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 160)
    }
    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }
}

fn setup_wallet_at_height(
    tip_height: u32,
    sdiff: i64,
    utxos: &[i64],
) -> (Arc<Wallet>, Arc<RecordingBackend>, Hash) {
    let store = Arc::new(
        OpenOptions::new()
            .create_on_backend(redb::backends::InMemoryBackend::new(), |_| Ok(()))
            .expect("memory store"),
    );
    let params = simnet_params();
    create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(&[0x77; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let cfg = WalletConfig {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..WalletConfig::default()
    };
    let w = Arc::new(
        Wallet::open(
            store,
            params,
            b"pub",
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .unwrap(),
    );
    let backend = RecordingBackend::new(Amount(sdiff));
    w.set_network_backend(Some(backend.clone()));

    let ctx = Ctx::background();
    w.unlock(b"priv", None).unwrap();
    let addr = w.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();
    let (ver, pk) = addr.payment_script();
    let funding_tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x55; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: utxos.iter().sum::<i64>() + 10_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: utxos
            .iter()
            .map(|&v| TxOut {
                value: v,
                version: ver,
                pk_script: pk.clone(),
            })
            .collect(),
        ..MsgTx::default()
    };

    let mut prev = w.chain_params().genesis_hash;
    let empty_cf = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).unwrap();
    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for h in 1..=tip_height {
                let hdr = BlockHeader {
                    version: 1,
                    prev_block: prev,
                    merkle_root: Hash::ZERO,
                    stake_root: Hash::ZERO,
                    vote_bits: 1,
                    final_state: [0; 6],
                    voters: 0,
                    fresh_stake: 0,
                    revocations: 0,
                    pool_size: 0,
                    bits: 0,
                    sbits: sdiff,
                    height: h,
                    size: 0,
                    timestamp: 1_700_000_000u32 + h * 10,
                    nonce: 0,
                    extra_data: [0; 32],
                    stake_version: 0,
                };
                let bh = hdr.block_hash();
                let bh32 = Hash32(bh.0);
                let bytes = HeaderBytes(hdr.serialize());
                let meta = BlockMeta::from_header(&bh32, &bytes);
                w.tx_store()
                    .extend_main_chain(dbtx, &bytes, &bh32, Some(empty_cf.bytes()))?;
                if h == 1 {
                    let rec = TxRecord::from_msg_tx(funding_tx.clone(), 1_700_000_010).unwrap();
                    w.tx_store().insert_mined_tx(dbtx, &rec, &bh32)?;
                    for idx in 0..funding_tx.tx_out.len() {
                        w.tx_store()
                            .add_credit(dbtx, &rec, Some(&meta), idx as u32, false, 0)?;
                    }
                }
                if h == tip_height {
                    w.tx_store()
                        .update_processed_txs_block_marker(dbtx, &bh32)?;
                }
                prev = bh;
            }
            Ok(())
        })
        .unwrap();

    (w, backend, prev)
}

#[test]
fn tb_run_buys_on_tip_change_respects_window_edge_maintain_limit_and_shutdown() {
    // Simnet window size W = 16.
    // Height 158 = 16*10 - 2 (W-2 -> skip!), height 159 = 16*10 - 1 (buy with expiry 176!),
    // height 160 = 16*10 (buy with expiry 176!).
    let sdiff = 200_000_000;
    // Start at height 160 with 10 DCR spendable; maintain = 6 DCR -> allows at most
    // (10 - 6) / 2 = 2 tickets, further capped by limit = 1.
    let (w, backend, tip_160) = setup_wallet_at_height(160, sdiff, &[1_000_000_000]);

    // Wrong passphrase fails immediately with Kind::Passphrase.
    let tb_bad = TB::new(
        Arc::clone(&w),
        TbConfig {
            buy_tickets: true,
            limit: 1,
            ..TbConfig::default()
        },
    );
    let err = tb_bad.run(&Ctx::background(), b"wrong").unwrap_err();
    assert!(err.is_kind(Kind::Passphrase));

    let tb = Arc::new(TB::new(
        Arc::clone(&w),
        TbConfig {
            buy_tickets: true,
            account: 0,
            voting_account: 0,
            change_account: 0,
            maintain: Amount(600_000_000),
            limit: 1,
            ..TbConfig::default()
        },
    ));

    let (ctx, cancel) = Ctx::background().with_cancel();
    let tb_bg = Arc::clone(&tb);
    let ctx_bg = ctx.clone();
    let handle = thread::spawn(move || tb_bg.run(&ctx_bg, b"priv"));

    // Give TB a moment to subscribe to main_tip_changed_notifications.
    thread::sleep(Duration::from_millis(30));

    // Send W-2 (height 158) notification -> must be skipped!
    let hash_158 = w
        .store()
        .view(|tx| {
            let mut r = tx;
            w.tx_store()
                .get_main_chain_block_hash_for_height(&mut r, 158)
        })
        .unwrap();
    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![Hash(hash_158.0)],
            detached_blocks: Vec::new(),
            new_height: 158,
        });
    thread::sleep(Duration::from_millis(50));
    assert!(
        backend.published().is_empty(),
        "height W-2 (158) must skip purchase"
    );

    // Send height 160 notification -> buys 1 ticket with expiry = 176!
    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![tip_160],
            detached_blocks: Vec::new(),
            new_height: 160,
        });

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if backend.published().iter().any(dcroxide_stake::is_sstx) {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    let tickets: Vec<MsgTx> = backend
        .published()
        .into_iter()
        .filter(dcroxide_stake::is_sstx)
        .collect();
    assert_eq!(tickets.len(), 1, "limit=1 must buy exactly 1 ticket");
    assert_eq!(
        tickets[0].expiry, 168,
        "height 160 with simnet W=8 must set expiry to next window start 168"
    );

    // Shutdown cancels and joins promptly.
    let stop_t0 = Instant::now();
    cancel.cancel();
    let res = handle.join().expect("TB thread join");
    assert!(res.is_err(), "cancelled TB::run returns context error");
    assert!(stop_t0.elapsed() < Duration::from_secs(2));
}

#[test]
fn tb_run_mix_change_dispatches_mix_account_on_tip_change() {
    let sdiff = 200_000_000;
    let store = Arc::new(
        OpenOptions::new()
            .create_on_backend(redb::backends::InMemoryBackend::new(), |_| Ok(()))
            .expect("memory store"),
    );
    let params = simnet_params();
    create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(&[0x78; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let cfg = WalletConfig {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        mixing_enabled: true,
        mix_split_limit: 4,
        ..WalletConfig::default()
    };
    let w = Arc::new(
        Wallet::open(
            store,
            params,
            b"pub",
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .unwrap(),
    );
    let backend = RecordingBackend::new(Amount(sdiff));
    w.set_network_backend(Some(backend));

    let ctx = Ctx::background();
    w.unlock(b"priv", None).unwrap();
    let addr = w.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();
    let (ver, pk) = addr.payment_script();
    let funding_tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x56; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 100_010_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 100_000_000,
            version: ver,
            pk_script: pk,
        }],
        ..MsgTx::default()
    };
    let mut prev = w.chain_params().genesis_hash;
    let empty_cf = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).unwrap();
    w.store()
        .update(|dbtx| -> Result<(), AnyError> {
            for h in 1..=3u32 {
                let hdr = BlockHeader {
                    version: 1,
                    prev_block: prev,
                    merkle_root: Hash::ZERO,
                    stake_root: Hash::ZERO,
                    vote_bits: 1,
                    final_state: [0; 6],
                    voters: 0,
                    fresh_stake: 0,
                    revocations: 0,
                    pool_size: 0,
                    bits: 0,
                    sbits: sdiff,
                    height: h,
                    size: 0,
                    timestamp: 1_700_000_000u32 + h * 10,
                    nonce: 0,
                    extra_data: [0; 32],
                    stake_version: 0,
                };
                let bh = hdr.block_hash();
                let bh32 = Hash32(bh.0);
                let bytes = HeaderBytes(hdr.serialize());
                let meta = BlockMeta::from_header(&bh32, &bytes);
                w.tx_store()
                    .extend_main_chain(dbtx, &bytes, &bh32, Some(empty_cf.bytes()))?;
                if h == 1 {
                    let rec = TxRecord::from_msg_tx(funding_tx.clone(), 1_700_000_010).unwrap();
                    w.tx_store().insert_mined_tx(dbtx, &rec, &bh32)?;
                    w.tx_store()
                        .add_credit(dbtx, &rec, Some(&meta), 0, false, 0)?;
                }
                if h == 3 {
                    w.tx_store()
                        .update_processed_txs_block_marker(dbtx, &bh32)?;
                }
                prev = bh;
            }
            Ok(())
        })
        .unwrap();

    // Capture TKBY logs into a shared buffer to verify mix_change invokes
    // Wallet::mix_account (which reaches dicemix -> "mixing client is not running").
    struct BufWriter(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for BufWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log_buf = Arc::new(Mutex::new(Vec::new()));
    let log_backend = LogBackend::with_writer(
        Box::new(BufWriter(Arc::clone(&log_buf))),
        LogFlags::default(),
        0,
    );
    let tkby_log = log_backend.logger("TKBY");

    let tb = Arc::new(
        TB::new(
            Arc::clone(&w),
            TbConfig {
                buy_tickets: false,
                account: 0,
                voting_account: 0,
                change_account: 0,
                mixing: true,
                mixed_account: 0,
                mixed_account_branch: 0,
                ticket_split_account: 0,
                mix_change: true,
                ..TbConfig::default()
            },
        )
        .with_logger(Some(tkby_log)),
    );

    let (run_ctx, cancel) = Ctx::background().with_cancel();
    let tb_bg = Arc::clone(&tb);
    let ctx_bg = run_ctx.clone();
    let handle = thread::spawn(move || tb_bg.run(&ctx_bg, b"priv"));
    thread::sleep(Duration::from_millis(30));

    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![prev],
            detached_blocks: Vec::new(),
            new_height: 3,
        });

    let start = Instant::now();
    let mut saw_mix = false;
    while start.elapsed() < Duration::from_secs(3) {
        let text = String::from_utf8_lossy(&log_buf.lock().unwrap()).into_owned();
        if text.contains("Account mixing failed") && text.contains("mixing client is not running") {
            saw_mix = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_mix,
        "mix_change must dispatch Wallet::mix_account on tip change; logs: {}",
        String::from_utf8_lossy(&log_buf.lock().unwrap())
    );

    cancel.cancel();
    let _ = handle.join().expect("tb thread join");
}
