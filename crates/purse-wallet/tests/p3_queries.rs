// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Unit and integration tests for Phase 5 Slice P3 wallet query methods,
//! including OQ8 (a) deterministic `ListUnspent` tie-breaking (QK-0175),
//! OQ7 (a) short-chain `ForUnspentUnexpiredTickets` clamping (QK-0198),
//! `OutputInfo`, `GetTransactionsByHashes`, `StakeInfoPrecise`, and
//! `GetTicketInfoPrecise`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, and amounts"
)]

mod support;

use std::collections::HashSet;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_stake::TxType;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_store::{Hash32, HeaderBytes};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    BlockIdentifier, Ctx, GapPolicy, PreciseStakeQuerier, TicketStatus, TransactionType, Wallet,
    is_either_coinbase_tx, tx_transaction_type,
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

fn p2pkh_tx(addr: &Address, value: i64, lock_time: u32) -> MsgTx {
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

fn make_coinbase_tx(addr: &Address, value: i64, height: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
    MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::ZERO,
                index: u32::MAX,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: height.to_le_bytes().to_vec(),
        }],
        tx_out: vec![
            TxOut {
                value: 0,
                version: 0,
                pk_script: vec![
                    dcroxide_txscript::OP_RETURN,
                    0x0c,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            },
            TxOut {
                value,
                version: 0,
                pk_script,
            },
        ],
        lock_time: 0,
        expiry: 0,
    }
}

fn make_ticket_tx(vote_addr: &Address, commit_addr: &Address, price: i64, nonce: u32) -> MsgTx {
    let (_, p2pkh) = vote_addr.payment_script();
    let mut sstx_pk = vec![dcroxide_txscript::OP_SSTX];
    sstx_pk.extend_from_slice(&p2pkh);

    // 30-byte commitment payload: 20-byte hash160 + 8-byte amount + 2-byte fee limits
    let mut commit_data = Vec::with_capacity(30);
    commit_data.extend_from_slice(commit_addr.hash160().expect("p2pkh"));
    commit_data.extend_from_slice(&price.to_le_bytes());
    commit_data.extend_from_slice(&0u16.to_le_bytes());
    let mut commit_script = vec![dcroxide_txscript::OP_RETURN, 30];
    commit_script.extend_from_slice(&commit_data);

    let (_, change_p2pkh) = commit_addr.payment_script();
    let mut change_pk = vec![dcroxide_txscript::OP_SSTXCHANGE];
    change_pk.extend_from_slice(&change_p2pkh);

    MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([0xab; 32]),
                index: nonce,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: price + 50_000,
            block_height: 1,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![
            TxOut {
                value: price,
                version: 0,
                pk_script: sstx_pk,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: commit_script,
            },
            TxOut {
                value: 40_000,
                version: 0,
                pk_script: change_pk,
            },
        ],
        lock_time: 0,
        expiry: 0,
    }
}

fn extend_chain(w: &Wallet, count: u32) -> Vec<BlockHeader> {
    let params = w.chain_params().clone();
    let empty_cf = empty_filter_bytes();
    let mut headers = vec![params.genesis_block.header];
    let mut prev = params.genesis_block.header;
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for height in 1..=count {
                let mut h = zero_header();
                h.version = 1;
                h.vote_bits = 1;
                h.prev_block = prev.block_hash();
                h.height = height;
                h.timestamp = prev.timestamp + 60;
                h.bits = params.pow_limit_bits;
                h.pool_size = 100 + height;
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

#[test]
fn list_unspent_tie_break_oq8_and_output_info_and_by_hashes() {
    let params = simnet_params();
    let w = support::test_wallet(params, support::basic_config(), Some(&[0x11; 32]));
    let ctx = Ctx::background();
    let addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr");

    let headers = extend_chain(&w, 20);

    // Three mined transactions in the SAME block (height 5) to exercise OQ8 (a)
    // deterministic tie-breaking by raw tx hash ascending.
    let tx_a = p2pkh_tx(addr.address(), 100_000, 1);
    let tx_b = p2pkh_tx(addr.address(), 200_000, 2);
    let tx_c = p2pkh_tx(addr.address(), 300_000, 3);
    // Two unmined transactions with the SAME receive timestamp (2000).
    let unmined_1 = p2pkh_tx(addr.address(), 400_000, 10);
    let unmined_2 = p2pkh_tx(addr.address(), 500_000, 11);
    // One immature coinbase at height 15 (simnet coinbase maturity = 16 -> needs height >= 31).
    let cb_immature = make_coinbase_tx(addr.address(), 1_000_000, 15);
    assert!(is_either_coinbase_tx(&cb_immature));
    assert_eq!(tx_transaction_type(&cb_immature), TransactionType::Coinbase);

    let b5_meta = BlockMeta::from_header(
        &Hash32(headers[5].block_hash().0),
        &HeaderBytes(headers[5].serialize()),
    );
    let b15_meta = BlockMeta::from_header(
        &Hash32(headers[15].block_hash().0),
        &HeaderBytes(headers[15].serialize()),
    );

    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for t in [&tx_a, &tx_b, &tx_c] {
                let rec = TxRecord::from_msg_tx(t.clone(), 1000)?;
                w.tx_store()
                    .insert_mined_tx(tx, &rec, &b5_meta.block.hash)?;
                w.tx_store()
                    .add_credit(tx, &rec, Some(&b5_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;
            }
            let cb_rec = TxRecord::from_msg_tx(cb_immature.clone(), 1500)?;
            w.tx_store()
                .insert_mined_tx(tx, &cb_rec, &b15_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &cb_rec, Some(&b15_meta), 1, false, DEFAULT_ACCOUNT_NUM)?;

            for t in [&unmined_1, &unmined_2] {
                let rec = TxRecord::from_msg_tx(t.clone(), 2000)?;
                w.tx_store().insert_mem_pool_tx(tx, &rec)?;
                w.tx_store()
                    .add_credit(tx, &rec, None, 0, false, DEFAULT_ACCOUNT_NUM)?;
            }
            Ok(())
        })
        .expect("insert txs");

    let unspent = w
        .list_unspent(0, i32::MAX, &HashSet::new(), b"")
        .expect("list_unspent");
    // 2 unmined + 3 mined (immature coinbase excluded!).
    assert_eq!(unspent.len(), 5);

    // Unmined come first, sorted by raw tx hash ascending (OQ8 (a)).
    let mut want_unmined = [unmined_1.tx_hash(), unmined_2.tx_hash()];
    want_unmined.sort_by_key(|a| a.0);
    assert_eq!(unspent[0].txid, want_unmined[0]);
    assert_eq!(unspent[1].txid, want_unmined[1]);
    assert_eq!(unspent[0].confirmations, 0);

    // Same-height mined txs follow, sorted by raw tx hash ascending (OQ8 (a)).
    let mut want_mined = [tx_a.tx_hash(), tx_b.tx_hash(), tx_c.tx_hash()];
    want_mined.sort_by_key(|a| a.0);
    assert_eq!(unspent[2].txid, want_mined[0]);
    assert_eq!(unspent[3].txid, want_mined[1]);
    assert_eq!(unspent[4].txid, want_mined[2]);
    assert_eq!(unspent[2].confirmations, 16);

    // Locking an outpoint excludes it from ListUnspent.
    w.lock_outpoint(&want_mined[0], 0);
    let filtered = w
        .list_unspent(0, i32::MAX, &HashSet::new(), b"")
        .expect("list_unspent after lock");
    assert_eq!(filtered.len(), 4);
    assert!(!filtered.iter().any(|u| u.txid == want_mined[0]));
    w.unlock_outpoint(&want_mined[0], 0);

    // OutputInfo: regular, coinbase, and out-of-range vout.
    let info = w
        .output_info(&OutPoint {
            hash: cb_immature.tx_hash(),
            index: 1,
            tree: 0,
        })
        .expect("coinbase output info");
    assert!(info.from_coinbase);
    assert_eq!(info.amount, Amount(1_000_000));
    assert_eq!(info.received, 1500);

    let err = w
        .output_info(&OutPoint {
            hash: tx_a.tx_hash(),
            index: 99,
            tree: 0,
        })
        .expect_err("vout out of range");
    assert_eq!(
        err.to_string(),
        "wallet.OutputInfo: transaction has no output 99"
    );

    // GetTransactionsByHashes: partial hit returns found + missing + Kind::NotExist.
    let missing = Hash::from([0xee; 32]);
    let (found, not_found, err) = w.get_transactions_by_hashes(&[tx_a.tx_hash(), missing]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].tx_hash(), tx_a.tx_hash());
    assert_eq!(not_found, vec![missing]);
    assert!(err.expect("missing err").is_kind(Kind::NotExist));

    // TotalReceivedForAddr matches sum of credits.
    let rec_addr = w
        .total_received_for_addr(addr.address(), 1)
        .expect("total_received_for_addr");
    assert_eq!(rec_addr, Amount(100_000 + 200_000 + 300_000 + 1_000_000));
}

struct MockPrecise(u32);

impl PreciseStakeQuerier for MockPrecise {
    fn mempool_ticket_count(&self, _ctx: &Ctx) -> Result<u32, AnyError> {
        Ok(self.0)
    }
}

#[test]
fn for_unspent_unexpired_tickets_clamps_short_chain_oq7_and_stake_info_precise() {
    let params = simnet_params();
    let w = support::test_wallet(params, support::basic_config(), Some(&[0x22; 32]));
    let ctx = Ctx::background();
    let vote_addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("vote_addr");
    let commit_addr = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("commit_addr");

    // Short chain: tip = 20, well below TicketExpiry(384) + TicketMaturity(16) - 8 = 392.
    let headers = extend_chain(&w, 20);

    // Ticket 1 mined at height 2 -> matured at height 20 (20 - 2 = 18 > 16).
    let tix_live = make_ticket_tx(vote_addr.address(), commit_addr.address(), 2_000_000, 1);
    // Ticket 2 mined at height 10 -> immature at height 20 (20 - 10 = 10 <= 16).
    let tix_imm = make_ticket_tx(vote_addr.address(), commit_addr.address(), 2_000_000, 2);
    // Ticket 3 unmined.
    let tix_unmined = make_ticket_tx(vote_addr.address(), commit_addr.address(), 2_000_000, 3);

    let b2_meta = BlockMeta::from_header(
        &Hash32(headers[2].block_hash().0),
        &HeaderBytes(headers[2].serialize()),
    );
    let b10_meta = BlockMeta::from_header(
        &Hash32(headers[10].block_hash().0),
        &HeaderBytes(headers[10].serialize()),
    );

    w.store()
        .update(|tx| -> Result<(), AnyError> {
            let r1 = TxRecord::from_msg_tx(tix_live.clone(), 1000)?;
            assert_eq!(r1.tx_type(), TxType::SStx);
            w.tx_store().insert_mined_tx(tx, &r1, &b2_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &r1, Some(&b2_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;

            let r2 = TxRecord::from_msg_tx(tix_imm.clone(), 1100)?;
            w.tx_store()
                .insert_mined_tx(tx, &r2, &b10_meta.block.hash)?;
            w.tx_store()
                .add_credit(tx, &r2, Some(&b10_meta), 0, false, DEFAULT_ACCOUNT_NUM)?;

            let r3 = TxRecord::from_msg_tx(tix_unmined.clone(), 1200)?;
            w.tx_store().insert_mem_pool_tx(tx, &r3)?;
            w.tx_store()
                .add_credit(tx, &r3, None, 0, false, DEFAULT_ACCOUNT_NUM)?;
            Ok(())
        })
        .expect("insert tickets");

    // OQ7 (a): on this short chain (tip 20), clamped start = 0 walks forward
    // and finds BOTH matured unspent (tix_live) and immature (tix_imm), while
    // skipping unmined (tix_unmined).
    let mut visited = Vec::new();
    w.for_unspent_unexpired_tickets(|h| {
        visited.push(*h);
        Ok(())
    })
    .expect("for_unspent_unexpired_tickets");
    assert_eq!(visited, vec![tix_live.tx_hash(), tix_imm.tx_hash()]);

    // GetTicketInfo (SPV -> Unspent) vs GetTicketInfoPrecise (RPC -> Live).
    let (spv_info, hdr) = w.get_ticket_info(&tix_live.tx_hash()).expect("spv info");
    assert_eq!(spv_info.status, TicketStatus::Unspent);
    assert_eq!(hdr.expect("mined header").height, 2);

    let (rpc_info, _) = w
        .get_ticket_info_precise(&tix_live.tx_hash())
        .expect("rpc info");
    assert_eq!(rpc_info.status, TicketStatus::Live);

    // GetTicketsPrecise over [0, 20] visits live + immature tickets in height order.
    let mut precise_statuses = Vec::new();
    w.get_tickets_precise(
        Some(BlockIdentifier::from_height(0)),
        Some(BlockIdentifier::from_height(20)),
        |summaries, _| {
            for s in summaries {
                precise_statuses.push((s.ticket.hash, s.status));
            }
            Ok(false)
        },
    )
    .expect("get_tickets_precise");
    assert_eq!(
        precise_statuses,
        vec![
            (tix_live.tx_hash(), TicketStatus::Live),
            (tix_imm.tx_hash(), TicketStatus::Immature),
        ]
    );

    // StakeInfo vs StakeInfoPrecise.
    let si = w.stake_info().expect("stake_info");
    assert_eq!(si.block_height, 20);
    assert_eq!(si.own_mempool_tix, 1);
    assert_eq!(si.immature, 1);
    assert_eq!(si.unspent, 1);
    assert_eq!(si.live, 0); // SPV mode leaves live=0
    assert_eq!(si.pool_size, 120);

    let sip = w
        .stake_info_precise(&ctx, &MockPrecise(42))
        .expect("stake_info_precise");
    assert_eq!(sip.all_mempool_tix, 42);
    assert_eq!(sip.live, 1);
    assert_eq!(sip.unspent, 1);
    assert_eq!(sip.immature, 1);
    assert_eq!(sip.own_mempool_tix, 1);
    assert_eq!(sip.pool_size, 120);
}
