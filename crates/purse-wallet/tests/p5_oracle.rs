// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differential for Phase 5 Slice P5 (`ChainSwitch`, mined and
//! non-main-chain `AddTransaction`, `EvaluateBestChain`, `BlockInMainChain`,
//! `RescanPoint`, `TxBlock`, `AccountBalance`, `TransactionNotifications`,
//! `MainTipChangedNotifications`, and `RemovedTransactionNotifications` via
//! `tools/oracle/cmd/chain`, op `wallet.p5.chain_switch`), plus side-by-side
//! pinning of OQ5 (b) (QK-0199 / QK-0235) and OQ9 (a) (QK-0231) across all
//! four networks.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and amounts"
)]

mod support;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_chain::{BlockNode, SidechainForest};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_wallet::{Ctx, GapPolicy, TransactionSummary, TransactionType, Wallet};
use serde_json::{Value, json};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn empty_filter() -> FilterV2 {
    FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("empty filter")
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

fn make_node(header: BlockHeader, txs: Vec<MsgTx>) -> BlockNode {
    BlockNode::new(header, Some(empty_filter()), Some(txs))
}

fn pay_tx(addr: &Address, value: i64, lock_time: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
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
            value_in: value + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![TxOut {
            value,
            version: 0,
            pk_script,
        }],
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

fn encode_summary(s: &TransactionSummary) -> Value {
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
}

fn run_network_chain_switch_differential(
    oracle: &mut purse_testutil::Oracle,
    net: &str,
    params: Params,
) {
    let seed = [0x42u8; 32];
    let mut cfg = support::basic_config();
    cfg.gap_limit = 20;
    cfg.account_gap_limit = 10;
    let bits = params.pow_limit_bits;

    // Build shared header DAG off genesis.
    let h1 = make_child_header(&params.genesis_block.header, bits, 1, 60);
    let h2a = make_child_header(&h1, bits, 2, 60);
    let h3a = make_child_header(&h2a, bits, 3, 60);
    let h4a = make_child_header(&h3a, bits, 4, 60);
    let h5a = make_child_header(&h4a, bits, 5, 60);
    let h2b = make_child_header(&h1, bits, 20, 61);
    let h3b = make_child_header(&h2b, bits, 30, 61);
    let h4b = make_child_header(&h3b, bits, 40, 61);

    // --- Part 1: Parity scenario ---
    let w1: Wallet = support::test_wallet(params.clone(), cfg, Some(&seed));
    let ctx = Ctx::background();
    w1.unlock(b"private", None).expect("unlock");
    let acct1 = w1.next_account(&ctx, b"acct1").expect("next_account");
    let addr0 = w1
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");
    let addr1 = w1
        .new_external_address(&ctx, acct1, GapPolicy::Error)
        .expect("addr1");

    let tx_a = pay_tx(addr0.address(), 300_000, 1);
    let tx_direct = pay_tx(addr1.address(), 400_000, 2);
    let tx_not_main = pay_tx(addr0.address(), 110_000, 3);
    let tx_unmined = pay_tx(addr0.address(), 120_000, 4);
    let tx_b = pay_tx(addr1.address(), 500_000, 5);

    let tx_client = w1.ntfn_server().transaction_notifications();
    let tip_client = w1.ntfn_server().main_tip_changed_notifications();
    let rem_client = w1.ntfn_server().removed_transaction_notifications();

    // MainTipChangedNotifications is a synchronous rendezvous channel (matching
    // Go's unbuffered channel), so drain the 3 expected ChainSwitch events on a
    // concurrent thread.
    let tip_handle = std::thread::spawn(move || {
        let mut tip_events = Vec::new();
        for _ in 0..3 {
            let n = tip_client.recv().expect("tip event");
            let att: Vec<String> = n.attached_blocks.iter().map(ToString::to_string).collect();
            let det: Vec<String> = n.detached_blocks.iter().map(ToString::to_string).collect();
            tip_events.push(json!({
                "attached": att,
                "detached": det,
                "new_height": n.new_height,
            }));
        }
        tip_events
    });

    let mut forest1 = SidechainForest::new();
    forest1.add_block_node(make_node(h1, Vec::new()));
    let best = w1.evaluate_best_chain(&mut forest1).expect("eval h1");
    w1.chain_switch(&ctx, &mut forest1, &best)
        .expect("switch h1");

    w1.add_transaction(&ctx, &tx_unmined)
        .expect("add unmined tx");

    forest1.add_block_node(make_node(h2a, vec![tx_a.clone()]));
    forest1.add_block_node(make_node(h3a, Vec::new()));
    let best = w1.evaluate_best_chain(&mut forest1).expect("eval 2a-3a");
    w1.chain_switch(&ctx, &mut forest1, &best)
        .expect("switch 2a-3a");

    w1.add_transaction_in_block(&ctx, &tx_direct, Some(&h3a.block_hash()))
        .expect("add direct mined tx");
    w1.add_transaction_in_block(&ctx, &tx_not_main, Some(&h2b.block_hash()))
        .expect("add non-main-chain tx");

    let all_blocks = [h1, h2a, h3a, h2b, h3b, h4b];
    let all_txs = [&tx_a, &tx_direct, &tx_not_main, &tx_unmined, &tx_b];
    let snapshot = |w: &Wallet| -> Value {
        let (tip_hash, tip_height) = w.main_chain_tip();
        let rp = w.rescan_point().expect("rescan_point");
        let in_main: Vec<Value> = all_blocks
            .iter()
            .map(|h| {
                let bh = h.block_hash();
                let (have, inv) = w.block_in_main_chain(&bh).expect("block_in_main_chain");
                json!({
                    "hash": bh.to_string(),
                    "have": have,
                    "invalidated": inv,
                })
            })
            .collect();
        let tx_blocks: Vec<Value> = all_txs
            .iter()
            .map(|tx| {
                let th = tx.tx_hash();
                match w.tx_block(&th) {
                    Ok((bh, height)) => json!({
                        "tx": th.to_string(),
                        "block": bh.to_string(),
                        "height": height,
                    }),
                    Err(err) => json!({
                        "tx": th.to_string(),
                        "err": {
                            "kind": err.as_kind().unwrap_or(purse_errors::Kind::Other).to_string(),
                            "text": err.to_string(),
                        },
                    }),
                }
            })
            .collect();
        let bal0 = w.account_balance(DEFAULT_ACCOUNT_NUM, 1).expect("bal0");
        let bal1 = w.account_balance(acct1, 1).expect("bal1");
        json!({
            "tip_hash": tip_hash.to_string(),
            "tip_height": tip_height,
            "rescan_point": rp.map(|h| h.to_string()),
            "in_main": in_main,
            "tx_blocks": tx_blocks,
            "bal0": {
                "total": bal0.total.0,
                "spendable": bal0.spendable.0,
                "unconfirmed": bal0.unconfirmed.0,
            },
            "bal1": {
                "total": bal1.total.0,
                "spendable": bal1.spendable.0,
                "unconfirmed": bal1.unconfirmed.0,
            },
        })
    };

    let snap_a = snapshot(&w1);

    // Reorg onto 2b -> 3b (tx_b + tx_unmined) -> 4b.
    forest1.add_block_node(make_node(h2b, Vec::new()));
    forest1.add_block_node(make_node(h3b, vec![tx_b.clone(), tx_unmined.clone()]));
    forest1.add_block_node(make_node(h4b, Vec::new()));
    let best = w1.evaluate_best_chain(&mut forest1).expect("eval 2b-4b");
    let prev = w1
        .chain_switch(&ctx, &mut forest1, &best)
        .expect("reorg 2b-4b");
    let prev_hashes: Vec<String> = prev.iter().map(|n| n.hash.to_string()).collect();
    for n in prev {
        forest1.add_block_node(n);
    }

    let snap_reorg = snapshot(&w1);

    let mut tx_events = Vec::new();
    while let Some(n) = tx_client.try_recv().expect("tx") {
        let attached: Vec<Value> = n
            .attached_blocks
            .iter()
            .map(|b| {
                let bh = b.header.map(|h| h.block_hash().to_string());
                let txs: Vec<Value> = b.transactions.iter().map(encode_summary).collect();
                json!({
                    "hash": bh,
                    "txs": txs,
                })
            })
            .collect();
        let detached: Vec<String> = n
            .detached_blocks
            .iter()
            .map(|h| h.block_hash().to_string())
            .collect();
        let unmined: Vec<Value> = n.unmined_transactions.iter().map(encode_summary).collect();
        let mut uhashes: Vec<String> = n
            .unmined_transaction_hashes
            .iter()
            .map(ToString::to_string)
            .collect();
        uhashes.sort();
        let bals: Vec<Value> = n
            .new_balances
            .iter()
            .map(|b| json!({"account": b.account, "total": b.total_balance.0}))
            .collect();
        tx_events.push(json!({
            "attached_blocks": attached,
            "detached_blocks": detached,
            "unmined": unmined,
            "unmined_hashes": uhashes,
            "new_balances": bals,
        }));
    }

    let tip_events = tip_handle.join().expect("tip thread");

    let mut rem_events = Vec::new();
    while let Some(r) = rem_client.try_recv().expect("rem") {
        rem_events.push(r.tx_hash.to_string());
    }

    let rust_parity = json!({
        "after_a": snap_a,
        "after_reorg": snap_reorg,
        "prev_hashes": prev_hashes,
        "tx_events": tx_events,
        "tip_events": tip_events,
        "removed_events": rem_events,
    });

    // --- Part 2: OQ5 (b) pinning ---
    let w2 = support::test_wallet(params.clone(), cfg, Some(&seed));
    let mut forest2 = SidechainForest::new();
    forest2.add_block_node(make_node(h1, Vec::new()));
    forest2.add_block_node(make_node(h2a, Vec::new()));
    forest2.add_block_node(make_node(h3a, Vec::new()));
    let best2 = w2.evaluate_best_chain(&mut forest2).expect("eval oq5");
    w2.chain_switch(&ctx, &mut forest2, &best2)
        .expect("attach 1-3a");
    let tx_client2 = w2.ntfn_server().transaction_notifications();
    let b2b = make_node(h2b, Vec::new());
    forest2.add_block_node(b2b.clone());
    let rust_oq5_err = w2
        .chain_switch(&ctx, &mut forest2, &[b2b])
        .expect_err("lower-work switch must fail");
    let b4a = make_node(h4a, Vec::new());
    forest2.add_block_node(b4a.clone());
    w2.chain_switch(&ctx, &mut forest2, &[b4a])
        .expect("attach 4a");
    let mut rust_oq5_detached = Vec::new();
    while let Some(n) = tx_client2.try_recv().expect("oq5 tx") {
        let det: Vec<String> = n
            .detached_blocks
            .iter()
            .map(|h| h.block_hash().to_string())
            .collect();
        rust_oq5_detached.push(det);
    }

    // --- Part 3: OQ9 (a) pinning ---
    let w3 = support::test_wallet(params, cfg, Some(&seed));
    let mut forest3 = SidechainForest::new();
    forest3.add_block_node(make_node(h1, Vec::new()));
    forest3.add_block_node(make_node(h2a, Vec::new()));
    forest3.add_block_node(make_node(h3a, Vec::new()));
    let best3 = w3.evaluate_best_chain(&mut forest3).expect("eval oq9 1");
    w3.chain_switch(&ctx, &mut forest3, &best3)
        .expect("attach oq9 1-3a");
    forest3.add_block_node(make_node(h2b, Vec::new()));
    forest3.add_block_node(make_node(h3b, Vec::new()));
    forest3.add_block_node(make_node(h4b, Vec::new()));
    let best3 = w3.evaluate_best_chain(&mut forest3).expect("eval oq9 2");
    let prev3 = w3
        .chain_switch(&ctx, &mut forest3, &best3)
        .expect("reorg oq9 2b-4b");
    for n in prev3 {
        forest3.add_block_node(n);
    }
    forest3.add_block_node(make_node(h4a, Vec::new()));
    forest3.add_block_node(make_node(h5a, Vec::new()));
    let best3 = w3.evaluate_best_chain(&mut forest3).expect("eval oq9 3");
    w3.chain_switch(&ctx, &mut forest3, &best3)
        .expect("reorg back oq9");
    let rust_oq9_rp = w3.rescan_point().expect("oq9 rescan_point");

    // Call live Go oracle with identical inputs.
    let req = json!({
        "net": net,
        "gap_limit": 20,
        "account_gap_limit": 10,
        "seed": hex(&seed),
        "h1": hex(&h1.serialize()),
        "h2a": hex(&h2a.serialize()),
        "h3a": hex(&h3a.serialize()),
        "h4a": hex(&h4a.serialize()),
        "h5a": hex(&h5a.serialize()),
        "h2b": hex(&h2b.serialize()),
        "h3b": hex(&h3b.serialize()),
        "h4b": hex(&h4b.serialize()),
        "tx_a": hex(&tx_a.serialize()),
        "tx_direct": hex(&tx_direct.serialize()),
        "tx_not_main": hex(&tx_not_main.serialize()),
        "tx_unmined": hex(&tx_unmined.serialize()),
        "tx_b": hex(&tx_b.serialize()),
    });
    let go_val: Value = oracle.call("wallet.p5.chain_switch", req);

    // 1. Parity scenario MUST match Go byte-for-byte.
    assert_eq!(
        rust_parity, go_val["parity"],
        "{net}: ChainSwitch parity mismatch vs Go"
    );

    // 2. Pin OQ5 (b) divergence against Go (QK-0199 / QK-0235):
    // Both fail with "has less total work", Go leaks [h3a, h2a] into the next
    // notification, while dcr-purse discards staged notifications cleanly.
    assert!(
        rust_oq5_err.to_string().contains("has less total work"),
        "{net}: unexpected rust oq5 error: {rust_oq5_err}"
    );
    let go_oq5_text = go_val["oq5_pin"]["err"]["text"]
        .as_str()
        .expect("go oq5 error text");
    assert!(
        go_oq5_text.contains("has less total work"),
        "{net}: unexpected go oq5 error: {go_oq5_text}"
    );
    assert_eq!(
        go_val["oq5_pin"]["detached_events"],
        json!([[h3a.block_hash().to_string(), h2a.block_hash().to_string()]]),
        "{net}: Go QK-0199/QK-0235 pin should leak [h3a, h2a]"
    );
    assert_eq!(
        json!(rust_oq5_detached),
        json!([[]]),
        "{net}: OQ5 (b) should emit zero detached blocks after failed switch"
    );

    // 3. Pin OQ9 (a) divergence against Go (QK-0231):
    // Reorging back onto detached scanned-empty blocks stalls Go's RescanPoint
    // at h2a while dcr-purse advances it to None.
    assert_eq!(
        go_val["oq9_pin"]["rescan_point"],
        json!(h2a.block_hash().to_string()),
        "{net}: Go QK-0231 pin should stall RescanPoint at h2a"
    );
    assert_eq!(
        rust_oq9_rp, None,
        "{net}: OQ9 (a) should advance RescanPoint to None"
    );
}

#[test]
fn chain_switch_matches_go_and_pins_oq5_oq9_across_all_four_networks() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    for (net, params) in [
        ("simnet", simnet_params()),
        ("regnet", regnet_params()),
        ("testnet3", testnet3_params()),
        ("mainnet", mainnet_params()),
    ] {
        run_network_chain_switch_differential(&mut oracle, net, params);
    }
}
