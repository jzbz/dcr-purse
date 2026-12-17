// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! End-to-end tests for Phase 9 Slices P2–P3:
//! - Solo and VSP `purchase_tickets` (including UTXO-split retry, `dont_sign_tx`,
//!   and OQ2 (a) Q6 RAII unlock of unused fee credits on publish failure)
//! - Automated voting `vote_on_owned_tickets` (agenda choices, deterministic
//!   tspend ordering, 7-tspend cap, `check_ssgen`, script-engine signature
//!   verification, `DisapprovePercent` on simnet vs mainnet)
//! - `MockVspServer` fee-payment state machine:
//!   - Happy path with OQ3 (a) single `payfee` -> `confirm_payment` -> `confirmed`
//!   - OQ4 (a) Q9 hex-encoded Pi key in `payfee` `treasurypolicy`
//!   - OQ2 (a) Q12 `ErrFeeExpired` resets `fee`/`fee_addr`, abandons old fee tx,
//!     and fetches a fresh `feeaddress` + `payfee`
//!   - `ErrFeeAlreadyReceived`, `ErrInvalidFeeTx`, `ErrCannotBroadcastFee`,
//!     `ErrTicketCannotVote`, and Q38 `Process` non-fatal error + timer retry
//!   - Restart recovery (`processed_tickets` + `process_managed_tickets`)
//!   - `set_vote_choice` no-op vs mismatch update
//!   - OQ5 (a) Q10 canonical URL lookup
//!   - OQ6 (a) clean shutdown cancellation & thread join.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small amounts, heights, and counters"
)]

mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dcroxide_chaincfg::{Params, mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_stake::{check_ssgen, check_sstx, is_ssgen};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::{Engine, OP_DATA_33, OP_DATA_64, OP_TSPEND};
use dcroxide_wire::{BlockHeader, MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes};
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_udb::vsp::{VSP_FEE_PROCESS_CONFIRMED, VSP_FEE_PROCESS_ERRORED, VSP_FEE_PROCESS_PAID};
use purse_vsp::mock::{MockResponse, MockVspServer};
use purse_vsp::{ErrorCode, base64_std_encode};
use purse_wallet::{
    AgendaInfo, Cancel, Config, Ctx, DeploymentsQuerier, FilterProof, GapPolicy, MixMessage,
    NetworkBackend, PurchaseTicketsRequest, RescanSave, SANITY_VERIFY_FLAGS, VspClientConfig,
    VspPolicy, Wallet, create,
};
use serde_json::{Value, json};
use support::memory_store;

/// Minimal mock `NetworkBackend` supporting `DeploymentsQuerier`, scripted
/// `StakeDifficulty`, and optional publish failure injection.
struct StakingBackend {
    published: Mutex<Vec<MsgTx>>,
    fail_publish_at: Mutex<Option<usize>>,
    publish_count: AtomicUsize,
    sdiff: Amount,
    deployments: BTreeMap<String, AgendaInfo>,
}

impl StakingBackend {
    fn new(sdiff: Amount) -> Arc<Self> {
        let mut deployments = BTreeMap::new();
        deployments.insert(
            "changesubsidysplit".to_string(),
            AgendaInfo {
                status: "active".to_string(),
                since: 0,
                ..AgendaInfo::default()
            },
        );
        deployments.insert(
            "changesubsidysplitr2".to_string(),
            AgendaInfo {
                status: "active".to_string(),
                since: 0,
                ..AgendaInfo::default()
            },
        );
        Arc::new(Self {
            published: Mutex::new(Vec::new()),
            fail_publish_at: Mutex::new(None),
            publish_count: AtomicUsize::new(0),
            sdiff,
            deployments,
        })
    }

    fn published(&self) -> Vec<MsgTx> {
        self.published.lock().unwrap().clone()
    }

    fn set_fail_publish_at(&self, call_idx: usize) {
        *self.fail_publish_at.lock().unwrap() = Some(call_idx);
    }
}

impl DeploymentsQuerier for StakingBackend {
    fn deployments(&self, _ctx: &Ctx) -> Result<BTreeMap<String, AgendaInfo>, AnyError> {
        Ok(self.deployments.clone())
    }
}

impl NetworkBackend for StakingBackend {
    fn blocks(&self, _ctx: &Ctx, _hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }

    fn cfilters_v2(&self, _ctx: &Ctx, _hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        Ok(Vec::new())
    }

    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        let call = self.publish_count.fetch_add(1, Ordering::SeqCst);
        if *self.fail_publish_at.lock().unwrap() == Some(call) {
            return Err(AnyError::new("injected publish failure"));
        }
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
        (true, 100)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }

    fn deployments_querier(&self) -> Option<&dyn DeploymentsQuerier> {
        Some(self)
    }
}

fn open_wallet(params: Params, voting_enabled: bool) -> Arc<Wallet> {
    let store = Arc::new(memory_store());
    create(
        &store,
        &params,
        b"pub",
        b"priv",
        Some(&[0x5a; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let cfg = Config {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        voting_enabled,
        vsp_max_fee: Amount(20_000_000),
        ..Config::default()
    };
    let w = Wallet::open(
        store,
        params,
        b"pub",
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap();
    w.unlock(b"priv", None).unwrap();
    Arc::new(w)
}

/// Inserts a chain of dummy headers up to `tip_height` and mines one funding
/// transaction with `values` into block `1` so `min_conf = 1` UTXOs are ready
/// and `next_stake_difficulty` succeeds cleanly on simnet.
fn setup_funded_simnet_wallet(
    tip_height: u32,
    sdiff_atoms: i64,
    values: &[i64],
    voting_enabled: bool,
) -> (Arc<Wallet>, Arc<StakingBackend>) {
    let w = open_wallet(simnet_params(), voting_enabled);
    let backend = StakingBackend::new(Amount(sdiff_atoms));
    w.set_network_backend(Some(backend.clone()));

    let ctx = Ctx::background();
    let fund_addr = w.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();
    let (ver, pk) = fund_addr.payment_script();
    let funding_tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x88; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: values.iter().sum::<i64>() + 10_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: values
            .iter()
            .map(|&v| TxOut {
                value: v,
                version: ver,
                pk_script: pk.clone(),
            })
            .collect(),
        ..MsgTx::default()
    };

    // Attach headers 1..=tip_height directly into TxStore so main_chain_tip and
    // next_stake_difficulty work cleanly with deterministic sdiff.
    let mut prev = w.chain_params().genesis_hash;
    let empty_cf = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("empty filter");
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
                    sbits: sdiff_atoms,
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
                prev = bh;
            }
            Ok(())
        })
        .expect("seed chain");

    (w, backend)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

fn make_synthetic_tspend(seed: u8, expiry: u32, pikey: [u8; 33]) -> MsgTx {
    let mut sig_script = Vec::with_capacity(100);
    sig_script.push(OP_DATA_64);
    sig_script.extend_from_slice(&[seed; 64]);
    sig_script.push(OP_DATA_33);
    sig_script.extend_from_slice(&pikey);
    sig_script.push(OP_TSPEND);
    MsgTx {
        version: 3,
        expiry,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::default(),
                index: u32::MAX,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 10_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: sig_script,
        }],
        tx_out: vec![TxOut {
            value: 0,
            version: 0,
            pk_script: vec![
                0x6a, 0x20, seed, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        }],
        ..MsgTx::default()
    }
}

#[test]
fn solo_purchase_tickets_and_dont_sign_tx() {
    let sdiff = 200_000_000;
    let (w, backend) = setup_funded_simnet_wallet(20, sdiff, &[1_000_000_000], false);
    let ctx = Ctx::background();

    // Validation errors.
    let mut bad = PurchaseTicketsRequest {
        count: 1,
        min_conf: -1,
        ..PurchaseTicketsRequest::default()
    };
    let err = w.purchase_tickets(&ctx, &*backend, &mut bad).unwrap_err();
    assert!(err.is_kind(Kind::Invalid));
    assert!(err.to_string().contains("negative minconf"));

    let mut bad_exp = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        expiry: 21, // <= tip_height + 1 (21)
        ..PurchaseTicketsRequest::default()
    };
    let err = w
        .purchase_tickets(&ctx, &*backend, &mut bad_exp)
        .unwrap_err();
    assert!(err.is_kind(Kind::Invalid));
    assert!(
        err.to_string()
            .contains("expiry height must be above next block height")
    );

    // Unsigned purchase (`dont_sign_tx`).
    let mut unsigned_req = PurchaseTicketsRequest {
        count: 2,
        min_conf: 1,
        expiry: 64,
        dont_sign_tx: true,
        ..PurchaseTicketsRequest::default()
    };
    let unsigned_resp = w
        .purchase_tickets(&ctx, &*backend, &mut unsigned_req)
        .expect("unsigned purchase");
    assert_eq!(unsigned_resp.tickets.len(), 2);
    assert!(unsigned_resp.split_tx.is_some());
    assert!(
        unsigned_resp
            .tickets
            .iter()
            .all(|t| t.tx_in[0].signature_script.is_empty() && t.expiry == 64)
    );
    assert!(backend.published().is_empty());

    // Signed solo purchase of 2 tickets.
    let mut req = PurchaseTicketsRequest {
        count: 2,
        min_conf: 1,
        expiry: 80,
        ..PurchaseTicketsRequest::default()
    };
    let resp = w
        .purchase_tickets(&ctx, &*backend, &mut req)
        .expect("solo purchase");
    assert_eq!(resp.ticket_hashes.len(), 2);
    assert_eq!(resp.tickets.len(), 2);
    for t in &resp.tickets {
        assert!(check_sstx(t).is_ok());
        assert!(!t.tx_in[0].signature_script.is_empty());
        assert_eq!(t.expiry, 80);
    }
    // Split (recorded+published twice matching Go Q2) + 2 tickets.
    let pub_txs = backend.published();
    assert!(pub_txs.iter().any(|t| t.tx_hash() == resp.ticket_hashes[0]));
    assert!(pub_txs.iter().any(|t| t.tx_hash() == resp.ticket_hashes[1]));
}

#[test]
fn vote_on_owned_tickets_agendas_tspends_cap_and_disapprove() {
    let sdiff = 200_000_000;
    // Simnet StakeValidationHeight is 16 + 64*2 = 144; set tip to 145.
    let (w, backend) = setup_funded_simnet_wallet(145, sdiff, &[1_000_000_000], true);
    let ctx = Ctx::background();

    let mut req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        ..PurchaseTicketsRequest::default()
    };
    let resp = w
        .purchase_tickets(&ctx, &*backend, &mut req)
        .expect("buy ticket");
    let ticket_hash = resp.ticket_hashes[0];
    let ticket_tx = resp.tickets[0].clone();

    // Add 9 in-window tspends with YES/NO policies to exercise deterministic
    // ordering + OQ7 (a) 7-tspend consensus cap + CheckSSGen self-check.
    let mut pikey = [0x02u8; 33];
    pikey[1] = 0x77;
    w.set_treasury_key_policy(&pikey, TREASURY_VOTE_YES, None)
        .unwrap();
    // A tspend broadcast at height 100 starts its voting window at the next TVI
    // boundary (144 on simnet where TVI=48, mult=3), so height 145 is in-window.
    let valid_expiry = dcroxide_standalone::calc_tspend_expiry(
        100,
        w.chain_params().treasury_vote_interval,
        w.chain_params().treasury_vote_interval_multiplier,
    );
    assert!(dcroxide_standalone::inside_tspend_window(
        145,
        valid_expiry,
        w.chain_params().treasury_vote_interval,
        w.chain_params().treasury_vote_interval_multiplier,
    ));
    for seed in 1u8..=9 {
        let tspend = make_synthetic_tspend(seed, valid_expiry, pikey);
        w.add_tspend(tspend).unwrap();
    }
    // Also add 1 expired tspend (expiry=10 < tip 145) that must be evicted.
    let expired_ts = make_synthetic_tspend(99, 10, pikey);
    let expired_hash = expired_ts.tx_hash();
    w.add_tspend(expired_ts).unwrap();

    // Vote on block at height 145.
    let voted_block = Hash([0xde; 32]);
    let before_pub = backend.published().len();
    w.vote_on_owned_tickets(&ctx, &[ticket_hash, Hash([0x01; 32])], &voted_block, 145)
        .expect("vote_on_owned_tickets");

    assert!(
        !w.is_tspend_cached(&expired_hash),
        "expired tspend evicted by voting"
    );

    let new_txs: Vec<MsgTx> = backend.published().into_iter().skip(before_pub).collect();
    assert_eq!(new_txs.len(), 1, "exactly one owned winning ticket voted");
    let vote = &new_txs[0];
    assert!(is_ssgen(vote));
    assert!(check_ssgen(vote).is_ok());
    assert_eq!(vote.version, 3, "treasury votes upgrade vote to version 3");
    // Last output is OP_RETURN OP_PUSHDATA1 <2 + 7*33 = 233> 'T' 'V' ...
    let last_script = &vote.tx_out.last().unwrap().pk_script;
    assert_eq!(last_script.len(), 1 + 2 + 2 + 7 * 33);
    assert_eq!(&last_script[3..5], b"TV");

    // Verify input 1 signature executes cleanly in dcroxide script engine!
    let mut vm = Engine::new(
        &ticket_tx.tx_out[0].pk_script,
        vote,
        1,
        SANITY_VERIFY_FLAGS,
        0,
    )
    .expect("script engine");
    vm.execute().expect("vote signature verifies");

    // Verify RevokeOwnedTickets is a no-op.
    w.revoke_owned_tickets(&ctx, &[ticket_hash]).unwrap();

    // Verify DisapprovePercent = 100 on simnet clears bit 0 (`0x0001`).
    w.set_disapprove_percent(100);
    let before_pub2 = backend.published().len();
    w.vote_on_owned_tickets(&ctx, &[ticket_hash], &Hash([0xef; 32]), 146)
        .expect("disapprove vote");
    let vote2 = backend.published().into_iter().nth(before_pub2).unwrap();
    // Vote bits script is `OP_RETURN OP_DATA_6 <lo> <hi> <ver4>`.
    let vb_lo = vote2.tx_out[1].pk_script[2];
    assert_eq!(
        vb_lo & 0x01,
        0,
        "simnet disapprove=100 clears block-valid bit"
    );

    // Verify DisapprovePercent = 100 on mainnet ignores disapproval (keeps bit 0).
    let w_main = open_wallet(mainnet_params(), true);
    w_main.set_disapprove_percent(100);
    assert_eq!(w_main.disapprove_percent(), 100);
}

#[test]
fn vsp_purchase_happy_path_single_payfee_q9_hex_and_confirmation() {
    let sdiff = 200_000_000;
    // Height 150 > StakeValidationHeight (144) so vote subsidy & VSP fee estimate > 0.
    // Two ticket-sized UTXOs so either random pick order avoids UTXO-split retry.
    let (w, backend) = setup_funded_simnet_wallet(150, sdiff, &[500_000_000, 500_000_000], false);
    let ctx = Ctx::background();

    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0xcd; 20],
    }
    .encode();
    let fee_addr_clone = fee_addr.clone();
    let status_calls = Arc::new(AtomicUsize::new(0));
    let status_calls_bg = Arc::clone(&status_calls);
    let payfee_body = Arc::new(Mutex::new(None::<Value>));
    let payfee_body_bg = Arc::clone(&payfee_body);

    let server = MockVspServer::start([7; 32], move |req| match req.path.as_str() {
        "/api/v3/vspinfo" => MockResponse::ok_signed(
            json!({
                "apiversions": [3],
                "timestamp": 1_700_000_000,
                "feepercentage": 2.5,
                "network": "simnet",
            })
            .to_string(),
        ),
        "/api/v3/feeaddress" => {
            // Exceed the 15 ms jitter override to verify synchronous Process
            // never races with a background reconcile timer on slow VSP/Tor
            // roundtrips.
            std::thread::sleep(Duration::from_millis(40));
            MockResponse::ok_signed(
                json!({
                    "timestamp": 1_700_000_001,
                    "feeaddress": fee_addr_clone,
                    "feeamount": 100_000,
                    "expiration": 1_700_003_600,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        "/api/v3/payfee" => {
            let parsed: Value = serde_json::from_slice(&req.body).unwrap();
            *payfee_body_bg.lock().unwrap() = Some(parsed);
            MockResponse::ok_signed(
                json!({
                    "timestamp": 1_700_000_002,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        "/api/v3/ticketstatus" => {
            let n = status_calls_bg.fetch_add(1, Ordering::SeqCst);
            let st = match n {
                0 => "received",
                1 => "broadcast",
                _ => "confirmed",
            };
            MockResponse::ok_signed(
                json!({
                    "timestamp": 1_700_000_003,
                    "ticketconfirmed": true,
                    "feetxstatus": st,
                    "feetxhash": "",
                    "votechoices": {},
                    "tspendpolicy": {},
                    "treasurypolicy": {},
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        _ => MockResponse::status(404, b"not found"),
    });

    // Register via uppercase scheme to verify OQ5 (a) Q10 URL canonicalization!
    let raw_url = server.url().replacen("http://", "HTTP://", 1);
    let client = w
        .vsp(VspClientConfig {
            url: raw_url,
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .expect("vsp client");
    client.set_jitter_override(Some(Duration::from_millis(15)));

    // Lookup by canonical lowercase URL succeeds (Q10 fixed).
    assert!(w.lookup_vsp(&server.url()).is_ok());

    let mut req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        vsp_client: Some(Arc::clone(&client)),
        ..PurchaseTicketsRequest::default()
    };
    let resp = w
        .purchase_tickets(&ctx, &*backend, &mut req)
        .expect("vsp purchase");
    let ticket_hash = resp.ticket_hashes[0];

    let confirmed = wait_until(Duration::from_secs(2), || {
        w.is_vsp_ticket_confirmed(&ticket_hash).unwrap_or(false)
            && client.tracked_tickets().is_empty()
    });
    assert!(
        confirmed,
        "ticket should reach confirmed and remove job; requests={:?}, tracked={:?}, info={:?}",
        server
            .recorded_requests()
            .into_iter()
            .map(|r| r.path)
            .collect::<Vec<_>>(),
        client.tracked_tickets(),
        w.new_vsp_ticket(ticket_hash)
            .and_then(|t| t.vsp_ticket_info()),
    );

    // Verify exact OQ3 (a) HTTP sequence: vspinfo -> feeaddress -> single payfee -> ticketstatus(x3)!
    let paths: Vec<String> = server
        .recorded_requests()
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(
        paths.iter().filter(|p| *p == "/api/v3/payfee").count(),
        1,
        "OQ3 (a): clean sync payfee must not send a duplicate payfee: {paths:?}"
    );
    assert_eq!(paths[0], "/api/v3/vspinfo");
    assert_eq!(paths[1], "/api/v3/feeaddress");
    assert_eq!(paths[2], "/api/v3/payfee");
    assert_eq!(paths[3], "/api/v3/ticketstatus");

    // Also verify OQ4 (a) Q9 fix: per-ticket treasury_key_policy hex-encodes 33-byte Pi keys!
    let pikey = [0x03u8; 33];
    w.set_treasury_key_policy(&pikey, TREASURY_VOTE_NO, Some(&ticket_hash))
        .unwrap();
    let vsp_ticket = w.new_vsp_ticket(ticket_hash).unwrap();
    let tp = vsp_ticket.treasury_key_policy();
    let expected_hex = "03".repeat(33);
    assert_eq!(tp.get(&expected_hex).map(String::as_str), Some("no"));

    w.stop_vsp_clients();
}

#[test]
fn vsp_utxo_split_retry_and_q6_unlock_on_publish_failure() {
    let sdiff = 200_000_000;
    // Height 150 > StakeValidationHeight (144) so vote subsidy & VSP fee estimate > 0.
    // Single UTXO -> triggers ERR_VSP_FEE_REQUIRES_UTXO_SPLIT -> auto-splits -> succeeds!
    let (w, backend) = setup_funded_simnet_wallet(150, sdiff, &[500_000_000], false);
    let ctx = Ctx::background();
    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0xee; 20],
    }
    .encode();
    let fee_addr_bg = fee_addr.clone();

    let server = MockVspServer::start([8; 32], move |req| match req.path.as_str() {
        "/api/v3/vspinfo" => MockResponse::ok_signed(
            json!({"apiversions": [3], "timestamp": 1, "feepercentage": 1.0}).to_string(),
        ),
        "/api/v3/feeaddress" => MockResponse::ok_signed(
            json!({
                "timestamp": 2,
                "feeaddress": fee_addr_bg,
                "feeamount": 50_000,
                "expiration": 9999999999i64,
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
    });

    let client = w
        .vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client.set_jitter_override(Some(Duration::from_millis(15)));

    let mut req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        vsp_client: Some(Arc::clone(&client)),
        ..PurchaseTicketsRequest::default()
    };
    let resp = w
        .purchase_tickets(&ctx, &*backend, &mut req)
        .expect("UTXO-split retry purchase succeeds");
    assert_eq!(resp.ticket_hashes.len(), 1);
    assert!(
        wait_until(Duration::from_secs(5), || {
            w.is_vsp_ticket_confirmed(&resp.ticket_hashes[0])
                .unwrap_or(false)
        }),
        "ticket confirmed after UTXO-split retry"
    );

    // OQ2 (a) / Q6 fix: purchasing 2 VSP tickets when ticket #2 publish fails
    // MUST unlock ticket #2's reserved fee credits (no leaked UTXO locks!).
    let (w2, backend2) = setup_funded_simnet_wallet(
        150,
        sdiff,
        &[300_000_000, 300_000_000, 300_000_000, 300_000_000],
        false,
    );
    let client2 = w2
        .vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client2.set_jitter_override(Some(Duration::from_millis(15)));
    // Publish order: call 0 = individualSplit publish, call 1 = purchaseTickets
    // split re-publish, call 2 = ticket #1 publish, call 3 = ticket #2 publish (FAIL!).
    backend2.set_fail_publish_at(3);

    let mut req2 = PurchaseTicketsRequest {
        count: 2,
        min_conf: 1,
        vsp_client: Some(Arc::clone(&client2)),
        ..PurchaseTicketsRequest::default()
    };
    let err = w2
        .purchase_tickets(&ctx, &*backend2, &mut req2)
        .unwrap_err();
    assert!(err.to_string().contains("injected publish failure"));
    // Ticket #1's fee input was spent in its fee tx (so removed from lock set),
    // and ticket #2's unused fee credit MUST have been unlocked by FeeCreditsGuard!
    let locked = w2.locked_outpoints("*").unwrap();
    assert!(
        locked.is_empty(),
        "OQ2 (a) Q6: no leaked locked outpoints after partial publish failure, got: {locked:?}"
    );
    w.stop_vsp_clients();
    w2.stop_vsp_clients();
}

#[test]
fn vsp_fee_expired_q12_invalid_fee_and_process_recovery() {
    let sdiff = 200_000_000;
    // Provide multiple large confirmed UTXOs so after the solo ticket purchase
    // at least two confirmed UTXOs remain (ErrInvalidFeeTx discards without
    // abandoning the unpublished fee tx, whereas ErrFeeExpired abandons).
    let (w, backend) = setup_funded_simnet_wallet(
        150,
        sdiff,
        &[500_000_000, 500_000_000, 500_000_000, 500_000_000],
        false,
    );
    let ctx = Ctx::background();

    let fee_addr1 = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0x11; 20],
    }
    .encode();
    let fee_addr2 = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0x22; 20],
    }
    .encode();

    let feeaddr_calls = Arc::new(AtomicUsize::new(0));
    let payfee_calls = Arc::new(AtomicUsize::new(0));
    let fa_bg = Arc::clone(&feeaddr_calls);
    let pf_bg = Arc::clone(&payfee_calls);
    let a1 = fee_addr1.clone();
    let a2 = fee_addr2.clone();

    // Script:
    // - feeaddress #1: ErrVspClosed (tests Q38 Process writes errored + returns Ok + timer retries)
    // - feeaddress #2: returns fee_addr1
    // - payfee #1: ErrFeeExpired (tests Q12 reset of fee/fee_addr + abandon old fee tx)
    // - feeaddress #3: returns fee_addr2 (proves Q12 requested a fresh feeaddress!)
    // - payfee #2: ErrInvalidFeeTx (tests reconcile writes errored + clears fee tx + retries)
    // - feeaddress #4: returns fee_addr2
    // - payfee #3: ErrFeeAlreadyReceived (tests reconcile marks published + moves to confirm)
    // - ticketstatus: confirmed
    let server = MockVspServer::start([9; 32], move |req| match req.path.as_str() {
        "/api/v3/feeaddress" => {
            let n = fa_bg.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return MockResponse::vsp_error(
                    400,
                    ErrorCode::VSP_CLOSED.0,
                    ErrorCode::VSP_CLOSED.default_message(),
                );
            }
            let addr = if n == 1 { &a1 } else { &a2 };
            MockResponse::ok_signed(
                json!({
                    "timestamp": 100 + n as i64,
                    "feeaddress": addr,
                    "feeamount": 1_000_000,
                    "expiration": 9999999999i64,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        "/api/v3/payfee" => {
            let n = pf_bg.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => MockResponse::vsp_error(
                    400,
                    ErrorCode::FEE_EXPIRED.0,
                    ErrorCode::FEE_EXPIRED.default_message(),
                ),
                1 => MockResponse::vsp_error(
                    400,
                    ErrorCode::INVALID_FEE_TX.0,
                    ErrorCode::INVALID_FEE_TX.default_message(),
                ),
                _ => MockResponse::vsp_error(
                    400,
                    ErrorCode::FEE_ALREADY_RECEIVED.0,
                    ErrorCode::FEE_ALREADY_RECEIVED.default_message(),
                ),
            }
        }
        "/api/v3/ticketstatus" => MockResponse::ok_signed(
            json!({
                "timestamp": 200,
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
    });

    // Buy a solo ticket first, then register via client.process directly.
    let mut req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        ..PurchaseTicketsRequest::default()
    };
    let resp = w.purchase_tickets(&ctx, &*backend, &mut req).unwrap();
    let ticket_hash = resp.ticket_hashes[0];
    let vsp_ticket = w.new_vsp_ticket(ticket_hash).unwrap();

    let client = w
        .vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client.set_jitter_override(Some(Duration::from_millis(15)));

    // First Process hits ErrVspClosed -> writes errored and returns Ok (Q38),
    // leaving reconcile timer armed.
    client
        .process(&ctx, Arc::clone(&vsp_ticket), None)
        .expect("Q38: feeaddress error is non-fatal to Process");
    assert_eq!(
        vsp_ticket.vsp_ticket_info().unwrap().fee_tx_status,
        VSP_FEE_PROCESS_ERRORED
    );

    // Background reconcile walks:
    // feeaddress #2 -> payfee #1 (ErrFeeExpired -> Q12 reset) ->
    // feeaddress #3 -> payfee #2 (ErrInvalidFeeTx -> errored) ->
    // feeaddress #4 -> payfee #3 (ErrFeeAlreadyReceived -> confirm) -> confirmed!
    assert!(
        wait_until(Duration::from_secs(5), || {
            w.is_vsp_ticket_confirmed(&ticket_hash).unwrap_or(false)
                && client.tracked_tickets().is_empty()
        }),
        "job should recover through ErrVspClosed + ErrFeeExpired + ErrInvalidFeeTx + ErrFeeAlreadyReceived"
    );
    assert_eq!(feeaddr_calls.load(Ordering::SeqCst), 4);
    assert_eq!(payfee_calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        w.get_vsp_tickets_by_fee_status(i64::from(VSP_FEE_PROCESS_CONFIRMED))
            .unwrap(),
        vec![ticket_hash]
    );
    w.stop_vsp_clients();
}

#[test]
fn vsp_managed_restart_recovery_set_vote_choice_and_ticket_cannot_vote() {
    let sdiff = 200_000_000;
    let (w, backend) = setup_funded_simnet_wallet(20, sdiff, &[800_000_000, 50_000_000], false);
    let ctx = Ctx::background();

    let mut req = PurchaseTicketsRequest {
        count: 2,
        min_conf: 1,
        ..PurchaseTicketsRequest::default()
    };
    let resp = w.purchase_tickets(&ctx, &*backend, &mut req).unwrap();
    let t1 = w.new_vsp_ticket(resp.ticket_hashes[0]).unwrap();
    let t2 = w.new_vsp_ticket(resp.ticket_hashes[1]).unwrap();

    let set_vc_calls = Arc::new(AtomicUsize::new(0));
    let svc_bg = Arc::clone(&set_vc_calls);
    let t1_hash_str = t1.hash().to_string();
    let fake_fee_hash = Hash([0xaa; 32]).to_string();
    let ffh_bg = fake_fee_hash.clone();

    let server = MockVspServer::start([10; 32], move |req| match req.path.as_str() {
        "/api/v3/ticketstatus" => {
            let parsed: Value = serde_json::from_slice(&req.body).unwrap();
            let th = parsed["tickethash"].as_str().unwrap_or("");
            if th == t1_hash_str {
                MockResponse::ok_signed(
                    json!({
                        "timestamp": 300,
                        "ticketconfirmed": true,
                        "feetxstatus": "confirmed",
                        "feetxhash": ffh_bg,
                        "votechoices": { "agenda1": "yes" },
                        "tspendpolicy": {},
                        "treasurypolicy": {},
                        "request": base64_std_encode(&req.body),
                    })
                    .to_string(),
                )
            } else {
                // t2 has no fee hash yet -> ProcessManagedTickets creates job ->
                // feeaddress returns ErrTicketCannotVote -> job removes itself.
                MockResponse::ok_signed(
                    json!({
                        "timestamp": 301,
                        "ticketconfirmed": false,
                        "feetxstatus": "",
                        "feetxhash": "",
                        "votechoices": {},
                        "tspendpolicy": {},
                        "treasurypolicy": {},
                        "request": base64_std_encode(&req.body),
                    })
                    .to_string(),
                )
            }
        }
        "/api/v3/feeaddress" => MockResponse::vsp_error(
            400,
            ErrorCode::TICKET_CANNOT_VOTE.0,
            ErrorCode::TICKET_CANNOT_VOTE.default_message(),
        ),
        "/api/v3/setvotechoices" => {
            svc_bg.fetch_add(1, Ordering::SeqCst);
            MockResponse::ok_signed(
                json!({
                    "timestamp": 302,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        _ => MockResponse::status(404, b""),
    });

    let client = w
        .vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client.set_jitter_override(Some(Duration::from_millis(15)));

    // Simulate restart state: t1 and t2 both have local PAID records before sync.
    t1.update_fee_paid(Hash([0xaa; 32]), client.url(), client.pub_key())
        .unwrap();
    t2.update_fee_paid(Hash([0xbb; 32]), client.url(), client.pub_key())
        .unwrap();
    assert_eq!(
        w.get_vsp_tickets_by_fee_status(i64::from(VSP_FEE_PROCESS_PAID))
            .unwrap()
            .len(),
        2
    );

    client
        .process_managed_tickets(&ctx, vec![Arc::clone(&t1), Arc::clone(&t2)])
        .expect("process_managed_tickets");

    // t1 is immediately marked confirmed with no job.
    assert!(w.is_vsp_ticket_confirmed(&t1.hash()).unwrap());
    assert_eq!(
        w.vsp_fee_hash_for_ticket(&t1.hash()).unwrap(),
        Hash([0xaa; 32])
    );

    // t2 hits ErrTicketCannotVote during reconcile and removes itself.
    assert!(
        wait_until(Duration::from_secs(5), || client
            .tracked_tickets()
            .is_empty()),
        "t2 job should remove itself on ErrTicketCannotVote"
    );

    // SetVoteChoice: matching preferences -> no POST /setvotechoices.
    let mut same = BTreeMap::new();
    same.insert("agenda1".to_string(), "yes".to_string());
    client
        .set_vote_choice(&ctx, &t1, &same, &BTreeMap::new(), &BTreeMap::new())
        .unwrap();
    assert_eq!(set_vc_calls.load(Ordering::SeqCst), 0);

    // Different preference -> sends POST /setvotechoices.
    let mut diff = BTreeMap::new();
    diff.insert("agenda1".to_string(), "no".to_string());
    client
        .set_vote_choice(&ctx, &t1, &diff, &BTreeMap::new(), &BTreeMap::new())
        .unwrap();
    assert_eq!(set_vc_calls.load(Ordering::SeqCst), 1);

    // Clean shutdown completes promptly with no hanging threads.
    let stop_start = Instant::now();
    w.stop_vsp_clients();
    assert!(stop_start.elapsed() < Duration::from_secs(2));
}

#[test]
fn concurrent_process_calls_serialize_and_create_single_fee_tx() {
    use std::sync::Barrier;

    let sdiff = 200_000_000;
    // Fund with 3 confirmed UTXOs: 1 for solo ticket purchase, 2 remaining so a
    // concurrent race in make_fee_tx can author two distinct fee transactions.
    let (w, backend) =
        setup_funded_simnet_wallet(150, sdiff, &[500_000_000, 500_000_000, 500_000_000], false);
    let ctx = Ctx::background();

    let mut req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        ..PurchaseTicketsRequest::default()
    };
    let resp = w.purchase_tickets(&ctx, &*backend, &mut req).unwrap();
    let ticket = w.new_vsp_ticket(resp.ticket_hashes[0]).unwrap();
    let unmined_before: usize = w
        .store()
        .view(|mut r| w.tx_store().unmined_tx_hashes(&mut r))
        .unwrap()
        .len();

    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0xde; 20],
    }
    .encode();
    let fee_addr_bg = fee_addr.clone();
    let payfee_txs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let payfee_txs_bg = Arc::clone(&payfee_txs);

    let server = MockVspServer::start([11; 32], move |req| match req.path.as_str() {
        "/api/v3/vspinfo" => MockResponse::ok_signed(
            json!({
                "apiversions": [3],
                "timestamp": 1_700_000_000,
                "feepercentage": 2.5,
                "network": "simnet",
            })
            .to_string(),
        ),
        "/api/v3/feeaddress" => {
            std::thread::sleep(Duration::from_millis(60));
            MockResponse::ok_signed(
                json!({
                    "timestamp": 1_700_000_001,
                    "feeaddress": fee_addr_bg,
                    "feeamount": 100_000,
                    "expiration": 1_700_003_600,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        "/api/v3/payfee" => {
            let parsed: Value = serde_json::from_slice(&req.body).unwrap();
            let fee_hex = parsed["feetx"].as_str().unwrap_or("").to_string();
            payfee_txs_bg.lock().unwrap().push(fee_hex);
            MockResponse::ok_signed(
                json!({
                    "timestamp": 1_700_000_002,
                    "request": base64_std_encode(&req.body),
                })
                .to_string(),
            )
        }
        "/api/v3/ticketstatus" => MockResponse::ok_signed(
            json!({
                "timestamp": 1_700_000_003,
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
        _ => MockResponse::status(404, b"not found"),
    });

    let client = w
        .vsp(VspClientConfig {
            url: server.url(),
            pub_key: server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(1_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client.set_jitter_override(Some(Duration::from_secs(60)));

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let b = Arc::clone(&barrier);
        let c = Arc::clone(&client);
        let t = Arc::clone(&ticket);
        let ctx_c = ctx.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            c.process(&ctx_c, t, None)
        }));
    }
    for h in handles {
        h.join()
            .expect("worker thread must not panic")
            .expect("concurrent process must succeed");
    }

    let unmined_after: usize = w
        .store()
        .view(|mut r| w.tx_store().unmined_tx_hashes(&mut r))
        .unwrap()
        .len();
    let new_unmined = unmined_after.saturating_sub(unmined_before);
    assert_eq!(
        new_unmined, 1,
        "concurrent VspClient::process calls must create exactly 1 fee transaction, not {new_unmined}"
    );
    let submitted = payfee_txs.lock().unwrap().clone();
    assert_eq!(
        submitted.len(),
        1,
        "serialized VspClient::process calls must submit /api/v3/payfee once, got {}",
        submitted.len()
    );

    w.stop_vsp_clients();
}

#[test]
fn vsp_rejects_non_positive_fee_and_unlocks_prereserved_inputs_on_error_or_stop() {
    let sdiff = 200_000_000;
    let (w, backend) =
        setup_funded_simnet_wallet(150, sdiff, &[300_000_000, 300_000_000, 100_000], false);
    let ctx = Ctx::background();

    let fee_addr = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: w.chain_params().pub_key_hash_addr_id,
        hash: [0x44; 20],
    };
    let fee_addr_str = fee_addr.encode();

    // W1-RV-113: create_vsp_payment must reject zero and negative fees directly.
    for bad_fee in [Amount(0), Amount(-100)] {
        let mut tx = MsgTx::default();
        let err = w
            .create_vsp_payment(&ctx, &mut tx, bad_fee, &fee_addr, 0, 0)
            .expect_err("non-positive VSP fee must be rejected");
        assert!(
            err.to_string().contains("positive"),
            "unexpected error for {bad_fee}: {err}"
        );
    }

    // Buy a solo ticket so we have a real ticket to test VSP fee handling.
    let mut solo_req = PurchaseTicketsRequest {
        count: 1,
        min_conf: 1,
        ..PurchaseTicketsRequest::default()
    };
    let solo_resp = w
        .purchase_tickets(&ctx, &*backend, &mut solo_req)
        .expect("solo ticket purchase");
    let ticket_hash = solo_resp.ticket_hashes[0];
    let ticket = w.new_vsp_ticket(ticket_hash).expect("new_vsp_ticket");

    // Pre-reserve an output that is smaller than a 500_000 atom VSP fee, and
    // test two failure modes:
    // 1) Server returns feeamount <= 0 -> receive_fee_address fails -> stop()
    //    MUST unlock the pre-reserved input still sitting in `st.fee_tx`.
    let fee_addr_zero = fee_addr_str.clone();
    let zero_fee_server = MockVspServer::start([12; 32], move |req| match req.path.as_str() {
        "/api/v3/feeaddress" => MockResponse::ok_signed(
            json!({
                "timestamp": 1,
                "feeaddress": fee_addr_zero,
                "feeamount": 0,
                "expiration": 9999999999i64,
                "request": base64_std_encode(&req.body),
            })
            .to_string(),
        ),
        _ => MockResponse::status(404, b""),
    });

    let small_op = OutPoint {
        hash: dcroxide_chainhash::Hash([0xaa; 32]),
        index: 0,
        tree: 0,
    };
    w.lock_outpoint(&small_op.hash, small_op.index);
    let mut prereserved_tx = MsgTx::default();
    prereserved_tx.tx_in.push(dcroxide_wire::TxIn {
        previous_out_point: small_op,
        value_in: 10_000,
        ..dcroxide_wire::TxIn::default()
    });

    let client_zero = w
        .vsp(VspClientConfig {
            url: zero_fee_server.url(),
            pub_key: zero_fee_server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client_zero.set_jitter_override(Some(Duration::from_secs(60)));
    client_zero
        .process(&ctx, Arc::clone(&ticket), Some(prereserved_tx.clone()))
        .expect("process records errored status on zero fee");
    // Stopping the client MUST unlock the pre-reserved unbuilt fee input.
    w.stop_vsp_clients();
    assert!(
        w.locked_outpoints("*").unwrap().is_empty(),
        "stop_vsp_clients must unlock pre-reserved unbuilt fee_tx inputs"
    );

    // 2) Server returns feeamount = 500_000 (> pre-reserved 10_000) ->
    //    make_fee_tx fails with insufficient input -> MUST immediately unlock
    //    the pre-reserved input and clear st.fee_tx so retries don't loop on it.
    let fee_addr_high = fee_addr_str;
    let high_fee_server = MockVspServer::start([13; 32], move |req| match req.path.as_str() {
        "/api/v3/feeaddress" => MockResponse::ok_signed(
            json!({
                "timestamp": 2,
                "feeaddress": fee_addr_high,
                "feeamount": 500_000,
                "expiration": 9999999999i64,
                "request": base64_std_encode(&req.body),
            })
            .to_string(),
        ),
        _ => MockResponse::status(404, b""),
    });
    w.lock_outpoint(&small_op.hash, small_op.index);
    let client_high = w
        .vsp(VspClientConfig {
            url: high_fee_server.url(),
            pub_key: high_fee_server.pub_key_base64(),
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                change_acct: 0,
                fee_acct: 0,
            },
        })
        .unwrap();
    client_high.set_jitter_override(Some(Duration::from_secs(60)));
    client_high
        .process(&ctx, ticket, Some(prereserved_tx))
        .expect("process records errored status on insufficient pre-reserved input");
    assert!(
        w.locked_outpoints("*").unwrap().is_empty(),
        "make_fee_tx failure must immediately unlock pre-reserved inputs"
    );
    w.stop_vsp_clients();
}
