// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Tests for Phase 5 Slice P4 (`NotificationServer`, ADR-0015 / D11, OQ5 (b),
//! and OQ6 (a)):
//! - per-client order under concurrent producers;
//! - per-client cap overflow leaving other clients intact;
//! - global budget drop-furthest-behind eviction and shared-value single charge;
//! - stalled client never delaying a concurrent write transaction;
//! - in-process ticket-buyer rendezvous bound on `MainTipChangedNotifications`;
//! - OQ5 (b) `discard_staged_tx_notification`;
//! - OQ6 (a) sorted `NewBalances` from running sums & `RemovedTransactionNotifications`;
//! - `ConfirmationNotifications` (`Watch`, `process`, stake-invalidated, QK-0529
//!   empty tip batch, and `Ctx` cancellation).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, counts, and byte budgets"
)]

mod support;

use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::AnyError;
use purse_store::{Hash32, HeaderBytes};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    AccountBalance, Ctx, GapPolicy, MainTipChangedNotification, NotificationLimits, OverflowReason,
    RecvError, Wallet,
};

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

fn extend_chain(w: &Wallet, count: u32, vote_bits_at: impl Fn(u32) -> u16) -> Vec<BlockHeader> {
    let params = w.chain_params().clone();
    let empty_cf = empty_filter_bytes();
    let mut headers = vec![params.genesis_block.header];
    let mut prev = params.genesis_block.header;
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for height in 1..=count {
                let mut h = zero_header();
                h.version = 1;
                h.vote_bits = vote_bits_at(height);
                h.prev_block = prev.block_hash();
                h.height = height;
                h.timestamp = prev.timestamp + 60;
                h.bits = params.pow_limit_bits;
                let bh = h.block_hash();
                w.tx_store().extend_main_chain(
                    tx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    Some(&empty_cf),
                )?;
                headers.push(h);
                prev = h;
            }
            Ok(())
        })
        .expect("extend");
    headers
}

fn pay_tx(outputs: &[(&Address, i64)], lock_time: u32) -> MsgTx {
    let total_out: i64 = outputs.iter().map(|(_, v)| *v).sum();
    MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([lock_time as u8; 32]),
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

#[test]
fn per_client_order_under_concurrent_producers_and_budget_returns_to_zero() {
    let w = Arc::new(support::test_wallet(
        simnet_params(),
        support::basic_config(),
        Some(&[0x11; 32]),
    ));
    let ntfn = w.ntfn_server().clone();

    let c1 = ntfn.removed_transaction_notifications();
    let c2 = ntfn.removed_transaction_notifications();

    let total_per_thread = 40u8;
    let threads = 4u8;
    let start = Arc::new(Barrier::new(usize::from(threads)));

    std::thread::scope(|s| {
        for t in 0..threads {
            let ntfn = ntfn.clone();
            let start = Arc::clone(&start);
            s.spawn(move || {
                start.wait();
                for i in 0..total_per_thread {
                    let mut raw = [0u8; 32];
                    raw[0] = t;
                    raw[1] = i;
                    ntfn.notify_removed_transaction(Hash::from(raw));
                }
            });
        }
    });

    let expected_count = usize::from(threads) * usize::from(total_per_thread);
    let mut seq1 = Vec::with_capacity(expected_count);
    let mut seq2 = Vec::with_capacity(expected_count);
    for _ in 0..expected_count {
        seq1.push(c1.recv().expect("c1").tx_hash);
        seq2.push(c2.recv().expect("c2").tx_hash);
    }
    // Both clients must see the exact same generation order.
    assert_eq!(seq1, seq2);
    // Once all NotificationItems have been dropped, global budget returns to 0.
    assert_eq!(ntfn.global_used_bytes(), 0);
}

#[test]
fn per_client_cap_overflow_drops_only_stalled_client_and_keeps_others_intact() {
    let w = support::test_wallet(simnet_params(), support::basic_config(), Some(&[0x22; 32]));
    let ntfn = w.ntfn_server();
    // Each RemovedTransactionNotification is 34 bytes; cap at 100 bytes => 2 fit, 3rd overflows.
    ntfn.set_limits(NotificationLimits {
        client_cap_bytes: 100,
        global_budget_bytes: 10_000,
    });

    let slow = ntfn.removed_transaction_notifications();
    let fast = ntfn.removed_transaction_notifications();

    for i in 1..=5u8 {
        let h = Hash::from([i; 32]);
        ntfn.notify_removed_transaction(h);
        let got = fast.recv().expect("fast receives every notification");
        assert_eq!(got.tx_hash, h);
    }

    // Slow never drained, so it overflowed on the 3rd notification.
    let err = slow.recv().expect_err("slow must overflow");
    assert!(matches!(
        err,
        RecvError::Overflow(OverflowReason::ClientCap { cap_bytes: 100, .. })
    ));
    assert_eq!(ntfn.global_used_bytes(), 0);
}

#[test]
fn global_budget_evicts_furthest_behind_and_charges_shared_items_once() {
    let w = support::test_wallet(simnet_params(), support::basic_config(), Some(&[0x33; 32]));
    let ntfn = w.ntfn_server();
    // Shared value test: 2 clients on same removed tx notification should charge only 34 bytes total.
    ntfn.set_limits(NotificationLimits {
        client_cap_bytes: 10_000,
        global_budget_bytes: 200,
    });

    let c_a = ntfn.removed_transaction_notifications();
    let c_b = ntfn.removed_transaction_notifications();
    ntfn.notify_removed_transaction(Hash::from([0xaa; 32]));
    assert_eq!(
        ntfn.global_used_bytes(),
        34,
        "shared notification must be charged to global budget once"
    );

    // Pop from c_a and hold the NotificationItem in flight: global budget stays 34 until dropped.
    let held_a = c_a.recv().expect("c_a");
    let held_b = c_b.recv().expect("c_b");
    assert_eq!(ntfn.global_used_bytes(), 34);
    drop(held_a);
    assert_eq!(ntfn.global_used_bytes(), 34);
    drop(held_b);
    assert_eq!(ntfn.global_used_bytes(), 0);

    // Now create two different client kinds:
    // - `heavy` (removed tx client) accumulates 4 * 34 = 136 bytes.
    // - `light` (account client) accumulates 1 * 32 = 32 bytes.
    // Total = 168 <= 200.
    // Next account notification (+34 bytes -> 202 > 200) must evict `heavy` (136 > 32)
    // and deliver to `light` intact!
    let heavy = ntfn.removed_transaction_notifications();
    c_a.done();
    c_b.done();
    let light = ntfn.account_notifications();

    for i in 1..=4u8 {
        ntfn.notify_removed_transaction(Hash::from([i; 32]));
    }
    assert_eq!(ntfn.global_used_bytes(), 136);

    let props = purse_udb::addrmgr::AccountProperties {
        account_number: 0,
        account_name: b"default".to_vec(),
        account_type: 0,
        last_used_external_index: u32::MAX,
        last_used_internal_index: u32::MAX,
        last_returned_external_index: u32::MAX,
        last_returned_internal_index: u32::MAX,
        imported_key_count: 0,
        account_encrypted: false,
        account_unlocked: true,
    };
    ntfn.notify_account_properties(&props); // 24 + 7 = 31 -> clamped to 32 bytes. Total = 168.
    assert_eq!(ntfn.global_used_bytes(), 168);

    // Next notification pushes 34 bytes (24 + 10 = 34): 168 + 34 = 202 > 200 -> evicts `heavy`!
    let mut props2 = props.clone();
    props2.account_name = b"secondacct".to_vec();
    ntfn.notify_account_properties(&props2);

    let err = heavy.recv().expect_err("heavy must be evicted");
    assert!(matches!(
        err,
        RecvError::Overflow(OverflowReason::GlobalBudget {
            budget_bytes: 200,
            ..
        })
    ));

    let a1 = light.recv().expect("light 1");
    let a2 = light.recv().expect("light 2");
    assert_eq!(a1.account_name, b"default");
    assert_eq!(a2.account_name, b"secondacct");
    // Verify Go's uint32 wrapping addition for newly created account (u32::MAX + gap_limit = gap_limit - 1).
    assert_eq!(a1.external_key_count, w.gap_limit() - 1);
    assert_eq!(a1.internal_key_count, w.gap_limit() - 1);
    drop(a1);
    drop(a2);
    assert_eq!(ntfn.global_used_bytes(), 0);
}

#[test]
fn stalled_subscribers_never_delay_wallet_writes_or_tip_changes() {
    let w = support::test_wallet(simnet_params(), support::basic_config(), Some(&[0x44; 32]));
    let ctx = Ctx::background();
    let addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr");
    extend_chain(&w, 5, |_| 1);

    // Register stalled subscribers that NEVER call recv().
    let _stalled_tx = w.ntfn_server().transaction_notifications();
    let _stalled_acct = w.ntfn_server().account_notifications();
    let _stalled_rem = w.ntfn_server().removed_transaction_notifications();
    let stalled_conf = w.ntfn_server().confirmation_notifications(ctx.clone());

    let t0 = Instant::now();
    for i in 1..=20u32 {
        let tx = pay_tx(&[(addr.address(), 100_000)], i);
        w.add_transaction_received(&ctx, &tx, 1_700_000_000 + i64::from(i))
            .expect("add_transaction");
        stalled_conf.watch(&[tx.tx_hash()], 2);
        w.ntfn_server()
            .notify_main_chain_tip_changed(MainTipChangedNotification {
                attached_blocks: vec![Hash::from([i as u8; 32])],
                detached_blocks: vec![],
                new_height: 5,
            });
    }
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "stalled subscribers delayed wallet operations: {elapsed:?}"
    );
}

#[test]
fn main_tip_changed_keeps_ticket_buyer_rendezvous_bound() {
    let w = Arc::new(support::test_wallet(
        simnet_params(),
        support::basic_config(),
        Some(&[0x55; 32]),
    ));
    let ntfn = w.ntfn_server().clone();
    let mut buyer = ntfn.main_tip_changed_notifications();

    let sent_heights = Arc::new(std::sync::Mutex::new(Vec::<i32>::new()));
    let sent_clone = Arc::clone(&sent_heights);
    let ntfn_prod = ntfn.clone();

    let producer = std::thread::spawn(move || {
        for h in [10, 11, 12] {
            ntfn_prod.notify_main_chain_tip_changed(MainTipChangedNotification {
                attached_blocks: vec![Hash::from([h as u8; 32])],
                detached_blocks: vec![],
                new_height: h,
            });
            sent_clone.lock().unwrap().push(h);
        }
    });

    // Buyer takes tip 10, then holds without reading tip 11.
    let tip10 = buyer.recv().expect("tip 10");
    assert_eq!(tip10.new_height, 10);

    // Give the producer time to attempt tip 11 and block on rendezvous.
    std::thread::sleep(Duration::from_millis(40));
    {
        let done = sent_heights.lock().unwrap();
        // Producer finished tip 10's send and must be blocked in tip 11's send (never reaching 12).
        assert_eq!(*done, vec![10]);
    }

    // Take tip 11, then call done() while producer is blocked in tip 12 -> must unblock cleanly!
    let tip11 = buyer.recv().expect("tip 11");
    assert_eq!(tip11.new_height, 11);
    std::thread::sleep(Duration::from_millis(20));
    buyer.done();

    producer.join().expect("producer finishes cleanly");
    assert_eq!(*sent_heights.lock().unwrap(), vec![10, 11, 12]);
}

#[test]
fn oq5_discard_staged_tx_notification_and_oq6_sorted_new_balances_and_removed() {
    let mut cfg = support::basic_config();
    cfg.account_gap_limit = 10;
    let w = support::test_wallet(simnet_params(), cfg, Some(&[0x66; 32]));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");
    let acct1 = w.next_account(&ctx, b"acct1").expect("acct1");
    let addr0 = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");
    let addr1 = w
        .new_external_address(&ctx, acct1, GapPolicy::Error)
        .expect("addr1");
    let headers = extend_chain(&w, 5, |_| 1);

    let tx_client = w.ntfn_server().transaction_notifications();
    let rem_client = w.ntfn_server().removed_transaction_notifications();

    // Multi-account unmined tx paying both account 1 and account 0 -> NewBalances sorted [0, 1].
    let tx_unmined = pay_tx(&[(addr1.address(), 700_000), (addr0.address(), 300_000)], 1);
    w.add_transaction_received(&ctx, &tx_unmined, 1_700_000_000)
        .expect("add_transaction");

    let n = tx_client.recv().expect("unmined ntfn");
    assert_eq!(n.unmined_transactions.len(), 1);
    assert_eq!(n.unmined_transactions[0].hash, tx_unmined.tx_hash());
    assert_eq!(n.unmined_transaction_hashes, vec![tx_unmined.tx_hash()]);
    assert_eq!(
        n.new_balances,
        vec![
            AccountBalance {
                account: 0,
                total_balance: Amount(300_000),
            },
            AccountBalance {
                account: 1,
                total_balance: Amount(700_000),
            },
        ]
    );

    // AbandonTransaction triggers RemovedTransactionNotification (OQ6 (a)).
    w.abandon_transaction(&tx_unmined.tx_hash())
        .expect("abandon");
    let rem = rem_client.recv().expect("removed ntfn");
    assert_eq!(rem.tx_hash, tx_unmined.tx_hash());

    // OQ5 (b): stage a rolled-back ChainSwitch, discard it, then send a real block -> no phantom blocks!
    w.ntfn_server().notify_detached_block(headers[5]);
    w.ntfn_server()
        .notify_attached_block(headers[4], headers[4].block_hash());
    w.ntfn_server().discard_staged_tx_notification();

    // Real attached block with a mined tx.
    let mined_tx = pay_tx(&[(addr0.address(), 500_000)], 2);
    let b5_meta = BlockMeta::from_header(
        &Hash32(headers[5].block_hash().0),
        &HeaderBytes(headers[5].serialize()),
    );
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            let rec = TxRecord::from_msg_tx(mined_tx.clone(), 1_700_000_100)?;
            w.tx_store()
                .insert_mined_tx(tx, &rec, &b5_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &rec, Some(&b5_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;
            let details = w
                .tx_store()
                .unique_tx_details(tx, rec.hash(), Some(&b5_meta.block))?
                .expect("details");
            w.ntfn_server()
                .notify_attached_block(headers[5], headers[5].block_hash());
            w.ntfn_server()
                .notify_mined_transaction(tx, &details, &headers[5].block_hash());
            Ok(())
        })
        .expect("insert mined");
    w.ntfn_server().send_attached_block_notification();

    let attached = tx_client.recv().expect("attached ntfn");
    assert!(
        attached.detached_blocks.is_empty(),
        "discarded detached block must not leak"
    );
    assert_eq!(attached.attached_blocks.len(), 1);
    assert_eq!(
        attached.attached_blocks[0]
            .header
            .expect("hdr")
            .block_hash(),
        headers[5].block_hash()
    );
    assert_eq!(attached.attached_blocks[0].transactions.len(), 1);
    assert_eq!(
        attached.attached_blocks[0].transactions[0].hash,
        mined_tx.tx_hash()
    );
    assert_eq!(
        attached.new_balances,
        vec![AccountBalance {
            account: 0,
            total_balance: Amount(500_000),
        }]
    );
}

#[test]
fn confirmation_notifications_watch_process_invalidated_qk0529_and_cancel() {
    let w = support::test_wallet(simnet_params(), support::basic_config(), Some(&[0x77; 32]));
    let ctx_bg = Ctx::background();
    let addr = w
        .new_external_address(&ctx_bg, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr");
    // Block 4 has vote_bits = 0 => disapproves block 3's regular tree!
    let headers = extend_chain(&w, 5, |h| if h == 4 { 0 } else { 1 });

    let tx_invalidated = pay_tx(&[(addr.address(), 100_000)], 1);
    let tx_valid = pay_tx(&[(addr.address(), 200_000)], 2);
    let tx_unmined = pay_tx(&[(addr.address(), 300_000)], 3);
    let tx_unknown = Hash::from([0xee; 32]);

    let b3_meta = BlockMeta::from_header(
        &Hash32(headers[3].block_hash().0),
        &HeaderBytes(headers[3].serialize()),
    );
    let b5_meta = BlockMeta::from_header(
        &Hash32(headers[5].block_hash().0),
        &HeaderBytes(headers[5].serialize()),
    );
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            let r_inv = TxRecord::from_msg_tx(tx_invalidated.clone(), 1000)?;
            w.tx_store()
                .insert_mined_tx(tx, &r_inv, &b3_meta.block.hash)?;
            let r_val = TxRecord::from_msg_tx(tx_valid.clone(), 1100)?;
            w.tx_store()
                .insert_mined_tx(tx, &r_val, &b5_meta.block.hash)?;
            let r_unm = TxRecord::from_msg_tx(tx_unmined.clone(), 1200)?;
            w.tx_store().insert_mem_pool_tx(tx, &r_unm)?;
            Ok(())
        })
        .expect("insert txs");

    let (sub_ctx, cancel) = ctx_bg.with_cancel();
    let client = w.ntfn_server().confirmation_notifications(sub_ctx);

    // Watch all 4 hashes with stop_after = 2:
    // - tx_unknown -> confs = -1 (unwatched immediately)
    // - tx_invalidated -> block 3 disapproved by block 4 -> confs = -1 (unwatched immediately)
    // - tx_valid -> height 5 at tip 5 -> confs = 1 < 2 (stays watched)
    // - tx_unmined -> height -1 -> confs = 0 < 2 (stays watched)
    client.watch(
        &[
            tx_unknown,
            tx_invalidated.tx_hash(),
            tx_valid.tx_hash(),
            tx_unmined.tx_hash(),
        ],
        2,
    );
    let b1 = client.recv().expect("immediate watch batch");
    assert!(b1.error.is_none());
    assert_eq!(b1.results.len(), 4);
    // Reproduces Go's in-place swap_remove order:
    // index 0: tx_unknown (-1 -> swapped with last = tx_unmined)
    // index 0: tx_unmined (0 -> kept, i becomes 1)
    // index 1: tx_invalidated (-1 -> swapped with last = tx_valid)
    // index 1: tx_valid (1 -> kept)
    assert_eq!(b1.results[0].tx_hash, tx_unknown);
    assert_eq!(b1.results[0].confirmations, -1);
    assert_eq!(b1.results[0].block_height, -1);
    assert_eq!(b1.results[0].block_hash, None);
    assert_eq!(b1.results[1].tx_hash, tx_unmined.tx_hash());
    assert_eq!(b1.results[1].confirmations, 0);
    assert_eq!(b1.results[1].block_height, -1);
    assert_eq!(b1.results[2].tx_hash, tx_invalidated.tx_hash());
    assert_eq!(b1.results[2].confirmations, -1);
    assert_eq!(b1.results[3].tx_hash, tx_valid.tx_hash());
    assert_eq!(b1.results[3].confirmations, 1);
    assert_eq!(b1.results[3].block_height, 5);
    assert_eq!(b1.results[3].block_hash, Some(headers[5].block_hash()));

    // Advance tip to height 6: tx_valid reaches 2 confs (unwatched!), tx_unmined stays at 0.
    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![Hash::from([6; 32])],
            detached_blocks: vec![],
            new_height: 6,
        });
    let b2 = client.recv().expect("tip 6 batch");
    assert_eq!(b2.results.len(), 2);
    let valid_res = b2
        .results
        .iter()
        .find(|r| r.tx_hash == tx_valid.tx_hash())
        .expect("valid");
    assert_eq!(valid_res.confirmations, 2);
    assert_eq!(valid_res.block_height, 5);

    // Abandon tx_unmined, then notify tip 7 -> tx_unmined reports -1 and is unwatched.
    w.abandon_transaction(&tx_unmined.tx_hash())
        .expect("abandon unmined");
    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![Hash::from([7; 32])],
            detached_blocks: vec![],
            new_height: 7,
        });
    let b3 = client.recv().expect("tip 7 batch");
    assert_eq!(b3.results.len(), 1);
    assert_eq!(b3.results[0].tx_hash, tx_unmined.tx_hash());
    assert_eq!(b3.results[0].confirmations, -1);

    // QK-0529: watched set is now empty, but tip 8 STILL emits an empty batch!
    w.ntfn_server()
        .notify_main_chain_tip_changed(MainTipChangedNotification {
            attached_blocks: vec![Hash::from([8; 32])],
            detached_blocks: vec![],
            new_height: 8,
        });
    let b4 = client.recv().expect("QK-0529 empty batch");
    assert!(b4.results.is_empty());
    assert!(b4.error.is_none());

    // Cancelling ctx wakes a blocked recv() immediately with RecvError::Canceled.
    let handle = std::thread::spawn(move || client.recv());
    std::thread::sleep(Duration::from_millis(20));
    cancel.cancel();
    let res = handle.join().expect("recv thread");
    assert_eq!(res.unwrap_err(), RecvError::Canceled);
}

#[test]
fn confirmation_notifications_done_deregisters_after_func_callback() {
    let w = support::test_wallet(simnet_params(), support::basic_config(), Some(&[0x78; 32]));
    let (long_ctx, _cancel) = Ctx::background().with_cancel();

    for _ in 0..50 {
        let client = w.ntfn_server().confirmation_notifications(long_ctx.clone());
        client.done();
    }

    let dbg = format!("{long_ctx:?}");
    assert!(
        dbg.contains("callbacks: 0"),
        "done() must deregister after_func callbacks on long-lived ctx; got: {dbg}"
    );
}
