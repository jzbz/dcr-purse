// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differential for Phase 5 Slice P4 (`NotificationServer` via
//! `tools/oracle/cmd/chain`, op `wallet.p4.notifications`): compares
//! `AccountNotifications`, `TransactionNotifications` (including OQ6 (a)
//! `NewBalances` from `purse-store` running sums), `RemovedTransactionNotifications`,
//! and `ConfirmationNotifications` (`Watch` across unknown, stake-invalidated,
//! valid mined, unmined, and abandoned transactions) across all four networks.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, and amounts"
)]

mod support;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_errors::AnyError;
use purse_store::{Hash32, HeaderBytes};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{Ctx, GapPolicy, TransactionType, Wallet};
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

fn tx_type_int(t: TransactionType) -> i64 {
    match t {
        TransactionType::Regular => 0,
        TransactionType::Coinbase => 1,
        TransactionType::TicketPurchase => 2,
        TransactionType::Vote => 3,
        TransactionType::Revocation => 4,
    }
}

fn run_network_notifications_differential(
    oracle: &mut purse_testutil::Oracle,
    net: &str,
    params: Params,
) {
    let seed = [0x42u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 20;
    cfg.account_gap_limit = 10;

    let w: Wallet = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w.unlock(b"private", None).expect("unlock");

    let tx_client = w.ntfn_server().transaction_notifications();
    let acct_client = w.ntfn_server().account_notifications();
    let rem_client = w.ntfn_server().removed_transaction_notifications();
    let (conf_ctx, conf_cancel) = ctx.with_cancel();
    let conf_client = w.ntfn_server().confirmation_notifications(conf_ctx);

    // 1. Account notifications: NextAccount + RenameAccount.
    let acct1 = w.next_account(&ctx, b"acct1").expect("next_account");
    w.rename_account(acct1, b"savings").expect("rename_account");

    let addr0 = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");
    let addr1 = w
        .new_external_address(&ctx, acct1, GapPolicy::Error)
        .expect("addr1");

    // 2. Build 5 headers (block 4 has vote_bits = 0, disapproving block 3).
    let mut headers = Vec::with_capacity(5);
    let mut prev = params.genesis_block.header;
    for height in 1..=5u32 {
        let mut h = zero_header();
        h.version = 1;
        h.vote_bits = if height == 4 { 0 } else { 1 };
        h.prev_block = prev.block_hash();
        h.height = height;
        h.timestamp = prev.timestamp + 60;
        h.bits = params.pow_limit_bits;
        headers.push(h);
        prev = h;
    }

    let tx_inv = pay_tx(&[(addr0.address(), 150_000)], 1);
    let tx_val = pay_tx(&[(addr0.address(), 250_000)], 2);
    let tx_unm = pay_tx(&[(addr1.address(), 700_000), (addr0.address(), 300_000)], 3);
    let tx_unk = Hash::from([0xee; 32]);

    let empty_cf = empty_filter_bytes();
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for h in &headers {
                let bh = h.block_hash();
                w.tx_store().extend_main_chain(
                    tx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    Some(&empty_cf),
                )?;
            }
            let b3 = &headers[2];
            let b3_meta =
                BlockMeta::from_header(&Hash32(b3.block_hash().0), &HeaderBytes(b3.serialize()));
            let r_inv = TxRecord::from_msg_tx(tx_inv.clone(), 1000)?;
            w.tx_store()
                .insert_mined_tx(tx, &r_inv, &b3_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &r_inv, Some(&b3_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;

            let b5 = &headers[4];
            let b5_meta =
                BlockMeta::from_header(&Hash32(b5.block_hash().0), &HeaderBytes(b5.serialize()));
            let r_val = TxRecord::from_msg_tx(tx_val.clone(), 1100)?;
            w.tx_store()
                .insert_mined_tx(tx, &r_val, &b5_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &r_val, Some(&b5_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;
            Ok(())
        })
        .expect("insert chain and mined txs");

    // 3. AddTransaction (unmined multi-account tx).
    w.add_transaction_received(&ctx, &tx_unm, 1_700_000_000)
        .expect("add_transaction");

    // 4. ConfirmationNotifications: Watch [unknown, invalidated, valid, unmined] with stop_after=2.
    conf_client.watch(
        &[tx_unk, tx_inv.tx_hash(), tx_val.tx_hash(), tx_unm.tx_hash()],
        2,
    );
    let r1 = conf_client.recv().expect("conf watch 1");

    // 5. AbandonTransaction + re-watch abandoned tx.
    w.abandon_transaction(&tx_unm.tx_hash()).expect("abandon");
    conf_client.watch(&[tx_unm.tx_hash()], 2);
    let r2 = conf_client.recv().expect("conf watch 2");

    // Collect Rust events into the exact JSON shape Go returns.
    let mut acct_events = Vec::new();
    while let Some(a) = acct_client.try_recv().expect("acct") {
        acct_events.push(json!({
            "account": a.account_number,
            "name": String::from_utf8_lossy(&a.account_name),
            "ext_cnt": a.external_key_count,
            "int_cnt": a.internal_key_count,
            "imp_cnt": a.imported_key_count,
        }));
    }

    let mut tx_events = Vec::new();
    while let Some(n) = tx_client.try_recv().expect("tx") {
        let unmined: Vec<Value> = n
            .unmined_transactions
            .iter()
            .map(|s| {
                let ins: Vec<Value> = s
                    .my_inputs
                    .iter()
                    .map(|i| {
                        json!({
                            "index": i.index,
                            "prev_account": i.previous_account,
                            "prev_amount": i.previous_amount.0,
                        })
                    })
                    .collect();
                let outs: Vec<Value> = s
                    .my_outputs
                    .iter()
                    .map(|o| {
                        json!({
                            "index": o.index,
                            "account": o.account,
                            "internal": o.internal,
                            "amount": o.amount.0,
                            "address": o.address.as_ref().map_or_else(String::new, ToString::to_string),
                            "script": hex(&o.output_script),
                        })
                    })
                    .collect();
                json!({
                    "hash": s.hash.to_string(),
                    "tx": hex(&s.transaction),
                    "inputs": ins,
                    "outputs": outs,
                    "fee": s.fee.0,
                    "type": tx_type_int(s.tx_type),
                })
            })
            .collect();
        let mut uhashes: Vec<String> = n
            .unmined_transaction_hashes
            .iter()
            .map(ToString::to_string)
            .collect();
        uhashes.sort();
        // OQ6 (a): NewBalances is ALREADY sorted ascending by account number on Rust.
        let bals: Vec<Value> = n
            .new_balances
            .iter()
            .map(|b| json!({"account": b.account, "total": b.total_balance.0}))
            .collect();
        tx_events.push(json!({
            "unmined": unmined,
            "unmined_hashes": uhashes,
            "new_balances": bals,
        }));
    }

    let mut removed_events = Vec::new();
    while let Some(r) = rem_client.try_recv().expect("rem") {
        removed_events.push(json!(r.tx_hash.to_string()));
    }

    let encode_conf = |batch: &purse_wallet::ConfirmationBatch| -> Vec<Value> {
        batch
            .results
            .iter()
            .map(|c| {
                json!({
                    "tx_hash": c.tx_hash.to_string(),
                    "confirmations": c.confirmations,
                    "block_hash": c.block_hash.map(|h| h.to_string()),
                    "block_height": c.block_height,
                })
            })
            .collect()
    };

    let rust_val = json!({
        "account_events": acct_events,
        "tx_events": tx_events,
        "removed_events": removed_events,
        "conf_watch_1": encode_conf(&r1),
        "conf_watch_2": encode_conf(&r2),
    });

    conf_cancel.cancel();

    let header_hexes: Vec<String> = headers.iter().map(|h| hex(&h.serialize())).collect();
    let req = json!({
        "net": net,
        "gap_limit": 20,
        "account_gap_limit": 10,
        "seed": hex(&seed),
        "headers": header_hexes,
        "tx_invalidated": hex(&tx_inv.serialize()),
        "tx_valid": hex(&tx_val.serialize()),
        "tx_unmined": hex(&tx_unm.serialize()),
        "tx_unknown": tx_unk.to_string(),
    });
    let go_val: Value = oracle.call("wallet.p4.notifications", req);
    assert_eq!(rust_val, go_val, "{net}: notifications mismatch vs Go");
}

#[test]
fn notification_server_matches_go_across_all_four_networks() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    for (net, params) in [
        ("simnet", simnet_params()),
        ("regnet", regnet_params()),
        ("testnet3", testnet3_params()),
        ("mainnet", mainnet_params()),
    ] {
        run_network_notifications_differential(&mut oracle, net, params);
    }
}
