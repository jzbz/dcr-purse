// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Integration tests for Phase 5 Slice P2: wallet lifecycle, accounts, key &
//! script imports, coin-type upgrade, passphrase changes, block/filter readers
//! & missing-filter fetching, block locators, birthday state, and agenda &
//! treasury policies.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, counts, and timestamps"
)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::channel;

use dcroxide_chaincfg::{mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut};
use purse_chain::BlockNode;
use purse_dcrutil::{Amount, SignatureType, Wif};
use purse_errors::{AnyError, Kind};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes};
use purse_udb::addrmgr::{DEFAULT_ACCOUNT_NUM, IMPORTED_ADDR_ACCOUNT};
use purse_udb::treasury::{TREASURY_VOTE_INVALID, TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_wallet::{
    BlockIdentifier, Config, Ctx, FilterProof, GapPolicy, Notification, RecordingSink,
    ScriptedBackend, ScriptedError, Wallet, current_agendas, vote_version,
};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn empty_filter() -> FilterV2 {
    FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("empty filter")
}

#[test]
fn open_validates_duplicate_deployments_and_check_integrity() {
    let store = Arc::new(support::memory_store());
    let mut params = simnet_params();
    purse_wallet::create(
        &store,
        &params,
        support::PUB_PASS,
        support::PRIV_PASS,
        Some(&[0x11; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");

    // Normal open + check_integrity passes.
    let w = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        support::PUB_PASS,
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open");
    w.check_integrity().expect("integrity ok");
    drop(w);

    // Duplicate deployment ID in params is rejected cleanly with Kind::Invalid.
    let dup = params.deployments[0].1[0].clone();
    params.deployments[0].1.push(dup);
    let err = Wallet::open(
        store,
        params,
        support::PUB_PASS,
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect_err("duplicate deployment ID");
    assert!(err.is_kind(Kind::Invalid), "got {err}");
}

#[test]
fn accounts_lifecycle_gap_limit_notifications_and_passphrases() {
    let store = Arc::new(support::memory_store());
    let params = simnet_params();
    let cfg = Config {
        gap_limit: 5,
        account_gap_limit: 2,
        relay_fee: Amount(100_000),
        ..Config::default()
    };
    purse_wallet::create(
        &store,
        &params,
        support::PUB_PASS,
        support::PRIV_PASS,
        Some(&[0x22; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    let w = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        support::PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open");

    let sink = Arc::new(RecordingSink::new());
    w.set_notification_sink(Some(Arc::clone(&sink) as _));
    let backend = Arc::new(ScriptedBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as _));

    // Fresh wallet needs account sync (account 0 has no addresses yet).
    assert!(w.needs_accounts_sync().expect("needs sync"));

    // Coin type starts at legacy; upgrade to SLIP0044 updates account 0 buffer.
    w.unlock(support::PRIV_PASS, None).expect("unlock");
    let legacy_ct = w.coin_type().expect("coin_type");
    assert_eq!(legacy_ct, params.legacy_coin_type);
    let _ct_priv = w.coin_type_priv_key().expect("coin_type_priv_key");
    let pre_upgrade_addr = w.current_address(0).expect("pre-upgrade addr");
    w.upgrade_to_slip0044_coin_type().expect("upgrade slip0044");
    assert_eq!(w.coin_type().expect("coin_type"), params.slip0044_coin_type);
    let post_upgrade_addr = w.current_address(0).expect("post-upgrade addr");
    assert_ne!(pre_upgrade_addr, post_upgrade_addr);

    // Account 0 has no individual passphrase.
    assert!(!w.account_has_passphrase(0).expect("has passphrase"));
    let err = w.account_unlocked(0).expect_err("not encrypted");
    assert!(err.is_kind(Kind::Invalid));
    assert!(
        err.to_string()
            .contains("account is not individually encrypted")
    );

    // Account gap limit = 2: account 0 has lastUsed = 0 after QK-0027's
    // SLIP0044 upgrade, so accounts 1 and 2 can be created, then account 3 is
    // blocked because the last 2 accounts (1 and 2) have no transaction history.
    let ctx = Ctx::background();
    let acct1 = w.next_account(&ctx, b"savings").expect("next_account 1");
    assert_eq!(acct1, 1);
    assert!(!w.needs_accounts_sync().expect("no longer needs sync"));
    assert_eq!(w.account_number(b"savings").expect("lookup"), 1);
    assert_eq!(w.account_name(1).expect("name"), b"savings");
    assert_eq!(backend.filter_loads().len(), 2); // ext + int branches

    let notifs = sink.take();
    assert_eq!(notifs.len(), 1);
    assert!(matches!(
        &notifs[0],
        Notification::AccountProperties(p) if p.account_number == 1 && p.account_name == b"savings"
    ));

    let acct2 = w.next_account(&ctx, b"checking").expect("next_account 2");
    assert_eq!(acct2, 2);
    let _ = sink.take();

    let err = w
        .next_account(&ctx, b"blocked")
        .expect_err("account gap limit hit");
    assert!(
        err.to_string()
            .contains("last 2 accounts have no transaction history"),
        "got {err}"
    );

    // Rename account 1 and verify notification.
    w.rename_account(1, b"vault").expect("rename");
    assert_eq!(w.account_number(b"vault").expect("lookup"), 1);
    let notifs = sink.take();
    assert!(matches!(
        &notifs[0],
        Notification::AccountProperties(p) if p.account_number == 1 && p.account_name == b"vault"
    ));

    // Account xpub / xpriv and per-account passphrase.
    let xpub1 = w.account_xpub(1).expect("xpub");
    let xpriv1 = w.account_xpriv(1).expect("xpriv");
    assert!(!xpub1.is_private());
    assert!(xpriv1.is_private());
    w.set_account_passphrase(1, b"acct1-pass")
        .expect("set acct pass");
    assert!(w.account_has_passphrase(1).expect("has pass"));
    assert!(w.account_unlocked(1).expect("unlocked after set"));
    w.lock_account(1).expect("lock acct");
    assert!(!w.account_unlocked(1).expect("locked"));
    w.unlock_account(1, b"acct1-pass").expect("unlock acct");
    assert!(w.account_unlocked(1).expect("unlocked"));

    // Issue address in account 0, verify HaveAddress & DumpWIFPrivateKey.
    let addr0 = w
        .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Error)
        .expect("addr0");
    assert!(w.have_address(addr0.address()).expect("have_address"));
    let wif_str = w.dump_wif_private_key(addr0.address()).expect("dump wif");
    let parsed_wif = Wif::decode(&wif_str, params.private_key_id).expect("decode wif");
    assert_eq!(parsed_wif.dsa(), SignatureType::ECDSA_SECP256K1);

    // Balances & Accounts.
    let bal0 = w.account_balance(0, 1).expect("balance 0");
    assert_eq!(bal0.total, Amount(0));
    let bals = w.account_balances(1).expect("all balances");
    assert!(bals.len() >= 2);
    let accts = w.accounts().expect("accounts");
    assert_eq!(accts.current_block_hash, params.genesis_hash);
    assert_eq!(accts.current_block_height, 0);
    assert!(
        accts
            .accounts
            .iter()
            .any(|a| a.properties.account_number == 1)
    );

    // Change private and public passphrases, then reopen with new public pass.
    w.change_private_passphrase(support::PRIV_PASS, b"new-priv")
        .expect("change priv");
    w.lock();
    w.unlock(b"new-priv", None).expect("unlock with new priv");
    w.change_public_passphrase(support::PUB_PASS, b"new-pub")
        .expect("change pub");
    drop(w);

    let w2 = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        b"new-pub",
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("reopen with new pub pass");
    assert_eq!(w2.coin_type().expect("ct"), params.slip0044_coin_type);
    w2.convert_to_watching_only()
        .expect("convert watching only");
    assert!(w2.watching_only());
}

#[test]
fn imports_private_public_script_voting_and_xpub() {
    let params = simnet_params();
    let cfg = Config {
        gap_limit: 4,
        account_gap_limit: 10,
        relay_fee: Amount(100_000),
        ..Config::default()
    };
    let w = support::test_wallet(params.clone(), cfg, Some(&[0x33; 32]));
    w.unlock(support::PRIV_PASS, None).expect("unlock");
    let ctx = Ctx::background();
    let sink = Arc::new(RecordingSink::new());
    w.set_notification_sink(Some(Arc::clone(&sink) as _));
    let backend = Arc::new(ScriptedBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as _));

    // ImportPrivateKey.
    let wif = Wif::new(
        &[0x44; 32],
        params.private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .expect("wif");
    let imported_str = w.import_private_key(&ctx, &wif).expect("import priv");
    assert!(!imported_str.is_empty());
    assert_eq!(backend.filter_loads().len(), 1);
    assert!(matches!(
        sink.take().as_slice(),
        [Notification::AccountProperties(p)] if p.account_number == IMPORTED_ADDR_ACCOUNT
    ));

    // ImportScript rolls back when LoadTxFilter fails (matching Go).
    let script = vec![0x51u8, 0x52, 0x93]; // simple non-empty script
    backend.script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "filter boom")));
    let err = w.import_script(&ctx, &script).expect_err("filter failure");
    assert!(err.to_string().contains("filter boom"));
    // Script was rolled back, so importing again with healthy backend succeeds
    // (does not fail with Duplicate).
    w.import_script(&ctx, &script).expect("import script ok");

    // ImportVotingAccount loads external branch ONLY.
    let loads_before = backend.filter_loads().len();
    let v_xpriv = w.voting_xpriv_from_seed(&[0x55; 32]).expect("voting xpriv");
    let v_acct = w
        .import_voting_account(&ctx, &v_xpriv, b"vote-pass", b"voter1")
        .expect("import voting");
    assert!(v_acct > IMPORTED_ADDR_ACCOUNT);
    assert_eq!(backend.filter_loads().len(), loads_before + 1);
    assert_eq!(backend.filter_loads().last().unwrap().addrs.len(), 4);
    assert!(w.address_buffer_state(v_acct).is_some());

    // ImportXpubAccount rejects xpriv and accepts xpub (loads both branches).
    let err = w
        .import_xpub_account(&ctx, b"bad", &v_xpriv)
        .expect_err("xpriv rejected");
    assert!(err.to_string().contains("extended key must be an xpub"));
    let other_xpub = w
        .voting_xpriv_from_seed(&[0x66; 32])
        .expect("other")
        .neuter();
    let loads_before = backend.filter_loads().len();
    w.import_xpub_account(&ctx, b"watch-acct", &other_xpub)
        .expect("import xpub");
    let loads = backend.filter_loads();
    assert_eq!(loads.len(), loads_before + 1);
    assert!(loads.iter().any(|l| l.addrs.len() == 8)); // ext 4 + int 4

    // ImportPublicKey on a watching-only wallet.
    let wo_store = Arc::new(support::memory_store());
    purse_wallet::create_watch_only(
        &wo_store,
        &params,
        other_xpub.string().as_bytes(),
        support::PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wo");
    let wo = Wallet::open(
        wo_store,
        params,
        support::PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open wo");
    let wo_sink = Arc::new(RecordingSink::new());
    wo.set_notification_sink(Some(Arc::clone(&wo_sink) as _));
    let pk_addr = wo
        .import_public_key(&ctx, wif.pub_key())
        .expect("import pubkey");
    assert_eq!(pk_addr, imported_str);
    assert_eq!(wo_sink.take().len(), 1);
}

#[test]
fn block_readers_locators_cfilters_and_fetch_missing() {
    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), Some(&[0x77; 32]));
    let empty_cf = empty_filter();

    // Extend 15 main-chain blocks with valid DCP0005 filter commitments.
    let mut headers = vec![params.genesis_block.header];
    let mut proofs = Vec::new();
    let mut prev = params.genesis_block.header;
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for height in 1..=15u32 {
                let cf = FilterV2::new(
                    blockcf2::B,
                    blockcf2::M,
                    [height as u8; 16],
                    &[&height.to_le_bytes()],
                )
                .expect("cf");
                // Single-leaf commitment tree: root == cf.hash(), empty proof.
                let root = cf.hash();

                let mut h = zero_header();
                h.version = 1;
                h.prev_block = prev.block_hash();
                h.stake_root = root;
                h.height = height;
                h.timestamp = prev.timestamp + 10;
                h.bits = params.pow_limit_bits;
                let bh = h.block_hash();
                w.tx_store().extend_main_chain(
                    tx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    Some(empty_cf.bytes()),
                )?;
                headers.push(h);
                proofs.push((
                    bh,
                    FilterProof {
                        filter: cf,
                        proof_index: 0,
                        proof: Vec::new(),
                    },
                ));
                prev = h;
            }
            Ok(())
        })
        .expect("extend");

    let (tip_h, tip_ht) = w.main_chain_tip();
    assert_eq!(tip_ht, 15);
    assert_eq!(tip_h, headers[15].block_hash());
    assert_eq!(
        w.block_in_main_chain(&tip_h).expect("in main"),
        (true, false)
    );
    assert_eq!(
        w.block_in_main_chain(&Hash::from([0xee; 32]))
            .expect("missing"),
        (false, false)
    );

    let info = w
        .block_info(BlockIdentifier::from_height(10))
        .expect("block_info by height");
    assert_eq!(info.height, 10);
    assert_eq!(info.confirmations, 6);
    assert_eq!(info.hash, headers[10].block_hash());
    assert_eq!(
        w.block_info(BlockIdentifier::from_hash(info.hash))
            .expect("by hash"),
        info
    );

    // ImportCFiltersV2 + CFilterV2 + RangeCFiltersV2.
    let imported_cf = proofs[4].1.filter.bytes().to_vec();
    w.import_cfilters_v2(5, std::slice::from_ref(&imported_cf))
        .expect("import cfilters");
    let (_, got_cf) = w.cfilter_v2(&headers[5].block_hash()).expect("cfilter_v2");
    assert_eq!(got_cf.bytes(), imported_cf.as_slice());

    let mut ranged = Vec::new();
    w.range_cfilters_v2(
        Some(BlockIdentifier::from_height(3)),
        Some(BlockIdentifier::from_height(6)),
        |bh, _, _| {
            ranged.push(bh);
            Ok(false)
        },
    )
    .expect("range");
    assert_eq!(ranged.len(), 4);
    assert_eq!(ranged[0], headers[3].block_hash());
    assert_eq!(ranged[3], headers[6].block_hash());

    // ValidatePreDCP0005CFilters on simnet returns Go's exact error.
    let err = w
        .validate_pre_dcp0005_cfilters()
        .expect_err("simnet has no pre-dcp0005");
    assert!(
        err.to_string()
            .contains("The current network does not have pre-DCP0005 cfilters"),
        "got {err}"
    );

    // BlockLocators: empty sidechain + non-empty sidechain.
    // Heights: [15, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 3] (step doubles
    // once len > 10, stopping when height < 0 without appending genesis).
    let (locs, first_h) = w.block_locators(&[]).expect("locators");
    assert_eq!(first_h, 15);
    assert_eq!(locs[0], headers[15].block_hash());
    assert_eq!(locs[1], headers[15].block_hash()); // Go duplicates tip at [0] and [1]
    assert_eq!(*locs.last().unwrap(), headers[3].block_hash());

    let mut side1 = zero_header();
    side1.prev_block = headers[15].block_hash();
    side1.height = 16;
    let mut side2 = zero_header();
    side2.prev_block = side1.block_hash();
    side2.height = 17;
    let side = vec![
        BlockNode::new(side1, None, None),
        BlockNode::new(side2, None, None),
    ];
    let (slocs, sfirst) = w.block_locators(&side).expect("side locators");
    assert_eq!(sfirst, 17);
    assert_eq!(slocs[0], side[1].hash);
    assert_eq!(slocs[1], side[1].hash);
    assert_eq!(slocs[2], side[0].hash);
    assert_eq!(slocs[3], headers[15].block_hash());

    // FetchMissingCFilters: build a fresh wallet with birthday height 20 so
    // blocks 1..=15 can be extended without cfilters (ADR-0019), then clear
    // `have_cfilters` so FetchMissingCFilters fetches heights 1..=15.
    let w_miss = support::test_wallet(params.clone(), support::basic_config(), Some(&[0x78; 32]));
    w_miss
        .set_birth_state(&purse_store::BirthState {
            set_from_height: false,
            set_from_time: false,
            hash: Hash32([0u8; 32]),
            height: 20,
            time: 0,
        })
        .expect("set birth state");
    w_miss
        .store()
        .update(|tx| -> Result<(), AnyError> {
            for h in &headers[1..] {
                let bh = h.block_hash();
                w_miss.tx_store().extend_main_chain(
                    tx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    None,
                )?;
            }
            tx.set_have_cfilters(false)
                .map_err(|err| AnyError::from(err.to_purse_error()))?;
            Ok(())
        })
        .expect("extend without cfilters");
    // Now lower birthday to height 0 so heights 1..=15 are at/above birthday
    // and reported missing by `missing_cfilters_height` (ADR-0019 FB9 (a)).
    w_miss
        .set_birth_state(&purse_store::BirthState {
            set_from_height: false,
            set_from_time: false,
            hash: Hash32(params.genesis_hash.0),
            height: 0,
            time: 0,
        })
        .expect("reset birth state");

    let backend = Arc::new(ScriptedBackend::new());
    // Error case first: verify bare op string "wallet.FetchMissingCFilters" (OQ12 item 1).
    backend.script_cfilters_v2(Err(ScriptedError::new(Kind::Other, "peer down")));
    let err = w_miss
        .fetch_missing_cfilters(&Ctx::background(), backend.as_ref())
        .expect_err("peer down");
    assert_eq!(err.to_string(), "wallet.FetchMissingCFilters: peer down");

    // Success case with progress channel.
    let batch: Vec<FilterProof> = proofs.iter().map(|(_, fp)| fp.clone()).collect();
    backend.script_cfilters_v2(Ok(batch));
    let (ptx, prx) = channel();
    w_miss.fetch_missing_cfilters_with_progress(&Ctx::background(), backend.as_ref(), ptx);
    let updates: Vec<_> = prx.into_iter().collect();
    assert_eq!(updates.len(), 1);
    assert!(updates[0].err.is_none());
    assert_eq!(updates[0].block_height_start, 1);

    let (_, fetched15) = w_miss
        .cfilter_v2(&headers[15].block_hash())
        .expect("fetched 15");
    assert_eq!(fetched15.bytes(), proofs[14].1.filter.bytes());
}

#[test]
fn agendas_vote_bits_and_treasury_policies() {
    assert_eq!(vote_version(&mainnet_params()), 11);
    assert_eq!(vote_version(&testnet3_params()), 12);
    assert_eq!(vote_version(&simnet_params()), 12);
    assert_eq!(vote_version(&regnet_params()), 1);

    // RegNet has no agendas for vote version 1.
    let reg = support::test_wallet(regnet_params(), support::basic_config(), Some(&[0x88; 32]));
    let (choices, vb) = reg.agenda_choices(None).expect("regnet empty");
    assert!(choices.is_empty());
    assert_eq!(vb, 0);
    let err = reg
        .set_agenda_choices(None, &BTreeMap::new())
        .expect_err("no agendas on regnet");
    assert_eq!(err.to_string(), "no agendas to set for this network");

    // SimNet has vote version 12 agendas.
    let store = Arc::new(support::memory_store());
    let params = simnet_params();
    let (ver, agendas) = current_agendas(&params);
    assert_eq!(ver, 12);
    assert!(!agendas.is_empty());
    let first_agenda = &agendas[0].vote;
    let non_abstain = first_agenda
        .choices
        .iter()
        .find(|c| !c.is_abstain)
        .expect("non-abstain choice");

    purse_wallet::create(
        &store,
        &params,
        support::PUB_PASS,
        support::PRIV_PASS,
        Some(&[0x99; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    let w = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        support::PUB_PASS,
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open");

    let initial_vb = w.vote_bits();
    assert_eq!(initial_vb.bits, 0x0001);
    assert_eq!(initial_vb.extended_bits, ver.to_le_bytes());

    // Invalid agenda and choice errors match Go %q formatting.
    let mut bad = BTreeMap::new();
    bad.insert("nosuchagenda".to_string(), "yes".to_string());
    let err = w.set_agenda_choices(None, &bad).expect_err("bad agenda");
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        err.to_string(),
        "wallet.SetAgendaChoices: invalid operation: no agenda with ID \"nosuchagenda\""
    );

    let mut bad_choice = BTreeMap::new();
    bad_choice.insert(first_agenda.id.to_string(), "maybe".to_string());
    let err = w
        .set_agenda_choices(None, &bad_choice)
        .expect_err("bad choice");
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        err.to_string(),
        format!(
            "wallet.SetAgendaChoices: invalid operation: agenda \"{}\" has no choice ID \"maybe\"",
            first_agenda.id
        )
    );

    // Unknown ticket returns unwrapped Kind::NotExist.
    let unknown_tix = Hash::from([0xaa; 32]);
    let err = w
        .agenda_choices(Some(&unknown_tix))
        .expect_err("unknown ticket");
    assert!(err.is_kind(Kind::NotExist));
    assert_eq!(err.to_string(), "item does not exist: ticket not found");

    // Set valid default agenda choice & verify cached vote_bits.
    let mut good = BTreeMap::new();
    good.insert(first_agenda.id.to_string(), non_abstain.id.to_string());
    let new_bits = w.set_agenda_choices(None, &good).expect("set choice");
    assert_eq!(new_bits, 0x0001 | non_abstain.bits);
    assert_eq!(w.vote_bits().bits, new_bits);

    // Treasury policies + TSpend cache & precedence.
    let err = w
        .set_treasury_key_policy(&[0x02; 33], 3, None)
        .expect_err("invalid policy");
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        err.to_string(),
        "invalid operation: invalid treasury vote policy 0x3"
    );

    let pikey = [0x03u8; 33];
    let ticket = Hash::from([0xbb; 32]);
    let mut tspend = MsgTx {
        expiry: 100,
        ..MsgTx::default()
    };
    let mut sig_script = vec![0u8; 66 + 33];
    sig_script[66..66 + 33].copy_from_slice(&pikey);
    tspend.tx_in.push(TxIn {
        previous_out_point: OutPoint::default(),
        sequence: 0,
        value_in: 0,
        block_height: 0,
        block_index: 0,
        signature_script: sig_script,
    });
    tspend.tx_out.push(TxOut {
        value: 0,
        version: 0,
        pk_script: vec![],
    });
    let tspend_hash = tspend.tx_hash();

    assert!(!w.is_tspend_cached(&tspend_hash));
    w.add_tspend(tspend.clone()).expect("add tspend");
    assert!(w.is_tspend_cached(&tspend_hash));
    assert_eq!(
        w.add_tspend(tspend.clone()).unwrap_err().to_string(),
        "tspend already cached"
    );
    assert_eq!(w.get_all_tspends().len(), 1);

    // Policy fallback order: key wallet -> key VSP -> tspend wallet -> tspend VSP.
    w.set_treasury_key_policy(&pikey, TREASURY_VOTE_YES, None)
        .expect("set key");
    assert_eq!(w.tspend_policy(&tspend_hash, None), TREASURY_VOTE_YES);
    assert_eq!(
        w.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_YES
    );

    w.set_treasury_key_policy(&pikey, TREASURY_VOTE_NO, Some(&ticket))
        .expect("set vsp key");
    assert_eq!(
        w.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_NO
    );

    w.set_tspend_policy(&tspend_hash, TREASURY_VOTE_YES, None)
        .expect("set tspend");
    assert_eq!(
        w.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_YES
    );

    w.set_tspend_policy(&tspend_hash, TREASURY_VOTE_NO, Some(&ticket))
        .expect("set vsp tspend");
    assert_eq!(
        w.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_NO
    );

    let all_kp = w.treasury_key_policies();
    assert_eq!(all_kp.len(), 2);

    // Persisted settings reload cleanly on Wallet::open!
    drop(w);
    let w2 = Wallet::open(
        store,
        params,
        support::PUB_PASS,
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("reopen");
    assert_eq!(w2.vote_bits().bits, new_bits);
    assert_eq!(w2.treasury_key_policy(&pikey, None), TREASURY_VOTE_YES);
    assert_eq!(
        w2.treasury_key_policy(&pikey, Some(&ticket)),
        TREASURY_VOTE_NO
    );
    assert_eq!(
        w2.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_NO
    );
    w2.set_tspend_policy(&tspend_hash, TREASURY_VOTE_INVALID, Some(&ticket))
        .expect("delete vsp tspend");
    assert_eq!(
        w2.tspend_policy(&tspend_hash, Some(&ticket)),
        TREASURY_VOTE_YES
    );
}

#[test]
fn open_does_not_rollback_invalid_checkpoint_before_pub_pass_check() {
    use purse_store::{BlockByHash, BlockRow, Blocks, Headers, Height, Tip};
    use purse_udb::addrmgr::ChainParams;
    use purse_udb::txstore::TxStore;

    let store = Arc::new(support::memory_store());
    let params = testnet3_params();
    purse_wallet::create(
        &store,
        &params,
        support::PUB_PASS,
        support::PRIV_PASS,
        Some(&[0x77; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create testnet3 wallet");

    // Seed blocks at TestNet3 checkpoint height 962_928 (with a wrong non-checkpoint hash)
    // and its predecessor 962_927.
    let mut h927 = zero_header();
    h927.height = 962_927;
    h927.nonce = 1;
    let hash927 = Hash32(h927.block_hash().0);

    let mut h928 = zero_header();
    h928.height = 962_928;
    h928.prev_block = h927.block_hash();
    h928.nonce = 2;
    let hash928 = Hash32(h928.block_hash().0);

    store
        .update(|tx| -> Result<(), AnyError> {
            for (height, hdr, hash) in [(962_927u32, h927, hash927), (962_928u32, h928, hash928)] {
                tx.put::<Blocks>(
                    &Height(height),
                    &BlockRow {
                        hash,
                        time: 1_700_000_000,
                        vote_bits: 1,
                        invalid: false,
                        wallet_txs: 0,
                    },
                )
                .map_err(|e| AnyError::new(e.to_string()))?;
                tx.put::<BlockByHash>(&hash, &Height(height))
                    .map_err(|e| AnyError::new(e.to_string()))?;
                tx.put::<Headers>(&Height(height), &HeaderBytes(hdr.serialize()))
                    .map_err(|e| AnyError::new(e.to_string()))?;
            }
            tx.set_tip(&Tip {
                height: 962_928,
                hash: hash928,
            })
            .map_err(|e| AnyError::new(e.to_string()))?;
            Ok(())
        })
        .expect("seed non-checkpoint block at 962_928");

    // 1. Opening with a WRONG public passphrase MUST fail AND must NOT mutate/roll back the DB.
    let err = Wallet::open(
        Arc::clone(&store),
        params.clone(),
        b"wrong-public-passphrase",
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect_err("wrong public passphrase must fail");
    assert!(
        err.is_kind(Kind::Passphrase),
        "expected Passphrase error, got: {err}"
    );

    let tx_store = TxStore::new(&ChainParams::from(&params)).expect("tx_store");
    let (tip_hash, tip_height) = store
        .view(|mut r| tx_store.main_chain_tip(&mut r))
        .expect("read tip after failed open");
    assert_eq!(
        tip_height, 962_928,
        "failed Wallet::open with wrong pub_pass must NOT roll back blocks on disk"
    );
    assert_eq!(tip_hash, hash928);

    // 2. Opening with the RIGHT public passphrase authenticates first, then rolls back 962_928.
    let w = Wallet::open(
        Arc::clone(&store),
        params,
        support::PUB_PASS,
        support::basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("valid open must succeed");
    let (post_hash, post_height) = w.main_chain_tip();
    assert_eq!(post_height, 962_927);
    assert_eq!(Hash32(post_hash.0), hash927);
}

#[test]
fn next_account_honors_negative_account_gap_limit_like_go() {
    let params = simnet_params();
    let ctx = Ctx::background();

    // 1. Negative account_gap_limit (-1) wraps to u32::MAX (Go uint32(-1)),
    //    permitting creating multiple empty accounts sequentially.
    let mut cfg_neg = support::basic_config();
    cfg_neg.account_gap_limit = -1;
    let w_neg = support::test_wallet(params.clone(), cfg_neg, None);
    w_neg.unlock(support::PRIV_PASS, None).expect("unlock");
    let a1 = w_neg
        .next_account(&ctx, b"acct1")
        .expect("negative account_gap_limit must permit creating account 1");
    let a2 = w_neg
        .next_account(&ctx, b"acct2")
        .expect("negative account_gap_limit must permit creating account 2");
    assert_eq!(a1, 1);
    assert_eq!(a2, 2);

    // 2. account_gap_limit == 0 still refuses account creation with Go's exact error.
    let mut cfg_zero = support::basic_config();
    cfg_zero.account_gap_limit = 0;
    let w_zero = support::test_wallet(params, cfg_zero, None);
    w_zero.unlock(support::PRIV_PASS, None).expect("unlock");
    let err = w_zero
        .next_account(&ctx, b"blocked")
        .expect_err("account_gap_limit = 0 must refuse");
    assert!(
        err.to_string()
            .contains("last 0 accounts have no transaction history"),
        "unexpected error: {err}"
    );
}

#[test]
fn timeout_after_fires_cancels_and_handles_i64_max_duration() {
    use std::sync::Mutex;
    use std::time::Duration;

    use purse_wallet::{LockEvent, Timeout};

    let w = support::simnet_wallet();
    let events: Arc<Mutex<Vec<LockEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_hook = Arc::clone(&events);
    w.set_lock_log(Some(Arc::new(move |ev| {
        ev_hook.lock().unwrap().push(ev);
    })));

    // 1. Short Timeout::after fires and emits LockedTimeout.
    w.unlock(
        support::PRIV_PASS,
        Some(Timeout::after(Duration::from_millis(60))),
    )
    .expect("short timed unlock");
    assert!(w.unlocked());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !w.locked() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(w.locked(), "short Timeout::after must lock wallet");
    assert!(
        events.lock().unwrap().contains(&LockEvent::LockedTimeout),
        "expected LockedTimeout event"
    );

    // 2. Maximum i64::MAX second duration does not overflow timespec and wakes cleanly on lock().
    #[cfg(target_os = "linux")]
    fn count_unlock_timeout_threads() -> usize {
        // Linux truncates thread comm names to 15 bytes ("wallet-unlock-t").
        // Filtering by comm isolates Timeout::after threads from sibling tests
        // running concurrently in the same test binary.
        std::fs::read_dir("/proc/self/task")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|comm| comm.trim() == "wallet-unlock-t")
            })
            .count()
    }

    for _ in 0..15 {
        w.unlock(
            support::PRIV_PASS,
            Some(Timeout::after(Duration::from_secs(i64::MAX as u64))),
        )
        .expect("max timed unlock");
        assert!(w.unlocked());
        #[cfg(target_os = "linux")]
        {
            // Rust's thread startup sets `pthread_setname_np` inside the child
            // thread's trampoline after `pthread_create` returns; poll briefly
            // until the child thread's `/proc/self/task/<tid>/comm` updates and
            // it enters its wait before cancelling it via `w.lock()`.
            let arm_deadline = std::time::Instant::now() + Duration::from_millis(500);
            let mut active = count_unlock_timeout_threads();
            while active == 0 && std::time::Instant::now() < arm_deadline {
                std::thread::sleep(Duration::from_millis(2));
                active = count_unlock_timeout_threads();
            }
            assert!(
                active >= 1,
                "expected active wallet-unlock-timeout thread while timed unlock is armed"
            );
        }
        w.lock();
        assert!(w.locked());
    }
    #[cfg(target_os = "linux")]
    {
        let reap_deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut remaining = count_unlock_timeout_threads();
        while remaining > 0 && std::time::Instant::now() < reap_deadline {
            std::thread::sleep(Duration::from_millis(10));
            remaining = count_unlock_timeout_threads();
        }
        assert_eq!(
            remaining, 0,
            "cancelled i64::MAX Timeout::after threads leaked: remaining={remaining}"
        );
    }
}
