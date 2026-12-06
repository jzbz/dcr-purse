// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differentials for Phase 5 Slice P2 against unmodified
//! `decred.org/dcrwallet/v5/wallet` via `tools/oracle/cmd/chain`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, and counts"
)]

mod support;

use std::collections::BTreeMap;

use dcroxide_chaincfg::{mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{BlockHeader, MAX_BLOCK_HEADER_PAYLOAD};
use purse_chain::BlockNode;
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_store::{BirthState, Hash32, HeaderBytes};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_wallet::{BlockIdentifier, Config, Ctx, current_agendas};
use serde_json::{Value, json};

const ORACLE_NAME: &str = "chain";

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn check_err<T>(ctx: &str, rust_res: &Result<T, AnyError>, go_err: &Value) {
    match (rust_res, go_err.is_null()) {
        (Ok(_), true) => {}
        (Err(err), false) => {
            let want_kind = go_err["kind"].as_str().unwrap_or("");
            let want_text = go_err["text"].as_str().unwrap_or("");
            assert_eq!(
                err.as_kind().unwrap_or(Kind::Other).to_string(),
                want_kind,
                "{ctx}: kind mismatch (rust: {}, go: {want_text})",
                err.render(DAEMON_SEPARATOR)
            );
            assert_eq!(
                err.render(DAEMON_SEPARATOR),
                want_text,
                "{ctx}: text mismatch"
            );
        }
        (Ok(_), false) => panic!("{ctx}: Rust Ok where Go failed: {go_err}"),
        (Err(err), true) => panic!(
            "{ctx}: Rust failed ({}) where Go Ok",
            err.render(DAEMON_SEPARATOR)
        ),
    }
}

#[test]
fn p2_policies_match_go_across_all_networks() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    let pikey = [0x03u8; 33];
    let tsh = Hash::from([0x11; 32]);
    let th = Hash::from([0x22; 32]);
    let unk_tix = Hash::from([0x33; 32]);

    for (net_name, params) in [
        ("mainnet", mainnet_params()),
        ("testnet3", testnet3_params()),
        ("simnet", simnet_params()),
        ("regnet", regnet_params()),
    ] {
        let (_, agendas) = current_agendas(&params);
        let (agenda_id, choice_id) = agendas
            .first()
            .map(|a| {
                let c = a
                    .vote
                    .choices
                    .iter()
                    .find(|c| !c.is_abstain)
                    .expect("non-abstain");
                (a.vote.id.to_string(), c.id.to_string())
            })
            .unwrap_or_default();

        let go = oracle.call(
            "wallet.p2.policies",
            json!({
                "net": net_name,
                "agenda_id": agenda_id,
                "choice_id": choice_id,
                "pi_key": hex(&pikey),
                "tspend_hash": tsh.to_string(),
                "ticket_hash": th.to_string(),
                "unknown_tix": unk_tix.to_string(),
            }),
        );

        let w = support::test_wallet(params, support::basic_config(), Some(&[0x42; 32]));
        let vb0 = w.vote_bits();
        assert_eq!(
            u64::from(vb0.bits),
            go["vb0_bits"].as_u64().unwrap(),
            "{net_name} vb0_bits"
        );
        assert_eq!(
            hex(&vb0.extended_bits),
            go["vb0_ext"].as_str().unwrap(),
            "{net_name} vb0_ext"
        );

        let init = w.agenda_choices(None);
        check_err(&format!("{net_name}_init"), &init, &go["init_err"]);
        let (init_choices, init_vb) = init.expect("init ok");
        assert_eq!(
            u64::from(init_vb),
            go["init_vb"].as_u64().unwrap(),
            "{net_name} init_vb"
        );
        let go_choices = go["init_choices"].as_object().unwrap();
        assert_eq!(
            init_choices.len(),
            go_choices.len(),
            "{net_name} choice count"
        );
        for (k, v) in &init_choices {
            assert_eq!(
                v.as_str(),
                go_choices[k].as_str().unwrap(),
                "{net_name} choice {k}"
            );
        }

        check_err(
            &format!("{net_name}_unk_tix"),
            &w.agenda_choices(Some(&unk_tix)),
            &go["unk_tix_err"],
        );

        let mut bad_a = BTreeMap::new();
        bad_a.insert("nosuchagenda".to_string(), "yes".to_string());
        check_err(
            &format!("{net_name}_bad_agenda"),
            &w.set_agenda_choices(None, &bad_a),
            &go["bad_agenda_err"],
        );

        if !agenda_id.is_empty() {
            let mut bad_c = BTreeMap::new();
            bad_c.insert(agenda_id.clone(), "maybe".to_string());
            check_err(
                &format!("{net_name}_bad_choice"),
                &w.set_agenda_choices(None, &bad_c),
                &go["bad_choice_err"],
            );

            let mut ok_c = BTreeMap::new();
            ok_c.insert(agenda_id, choice_id);
            let res = w.set_agenda_choices(None, &ok_c);
            check_err(&format!("{net_name}_set_ok"), &res, &go["set_ok_err"]);
            assert_eq!(
                u64::from(res.unwrap()),
                go["set_ok_bits"].as_u64().unwrap(),
                "{net_name} set_ok_bits"
            );
        }
        assert_eq!(
            u64::from(w.vote_bits().bits),
            go["vb1_bits"].as_u64().unwrap(),
            "{net_name} vb1_bits"
        );

        check_err(
            &format!("{net_name}_bad_pol"),
            &w.set_treasury_key_policy(&pikey, 3, None),
            &go["bad_pol_err"],
        );
        w.set_treasury_key_policy(&pikey, TREASURY_VOTE_YES, None)
            .expect("key yes");
        w.set_treasury_key_policy(&pikey, TREASURY_VOTE_NO, Some(&th))
            .expect("key vsp no");
        w.set_tspend_policy(&tsh, TREASURY_VOTE_YES, None)
            .expect("tspend yes");
        w.set_tspend_policy(&tsh, TREASURY_VOTE_NO, Some(&th))
            .expect("tspend vsp no");

        assert_eq!(
            u64::from(w.treasury_key_policy(&pikey, None)),
            go["key_pol_default"].as_u64().unwrap()
        );
        assert_eq!(
            u64::from(w.treasury_key_policy(&pikey, Some(&th))),
            go["key_pol_vsp"].as_u64().unwrap()
        );
        assert_eq!(
            u64::from(w.tspend_policy(&tsh, None)),
            go["tspend_pol_default"].as_u64().unwrap()
        );
        assert_eq!(
            u64::from(w.tspend_policy(&tsh, Some(&th))),
            go["tspend_pol_vsp"].as_u64().unwrap()
        );
    }
}

#[test]
fn p2_locators_blockinfo_and_birth_scan_match_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    let params = simnet_params();
    let w = support::test_wallet(params.clone(), support::basic_config(), Some(&[0x42; 32]));
    let empty_cf = FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("cf");

    let mut main_headers = Vec::new();
    let mut prev = params.genesis_block.header;
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            for height in 1..=18u32 {
                let mut h = zero_header();
                h.version = 1;
                h.prev_block = prev.block_hash();
                h.height = height;
                h.timestamp = prev.timestamp + 60;
                h.bits = params.pow_limit_bits;
                let bh = h.block_hash();
                w.tx_store().extend_main_chain(
                    tx,
                    &HeaderBytes(h.serialize()),
                    &Hash32(bh.0),
                    Some(empty_cf.bytes()),
                )?;
                main_headers.push(h);
                prev = h;
            }
            Ok(())
        })
        .expect("extend");

    let mut side_headers = Vec::new();
    let mut sprev = main_headers[14]; // fork off height 15
    for height in 16..=18u32 {
        let mut h = zero_header();
        h.version = 1;
        h.prev_block = sprev.block_hash();
        h.height = height;
        h.timestamp = sprev.timestamp + 75;
        h.bits = params.pow_limit_bits;
        h.nonce = height;
        side_headers.push(h);
        sprev = h;
    }

    let birth_time = i64::from(main_headers[11].timestamp) + 5;
    let go = oracle.call(
        "wallet.p2.locators_and_blockinfo",
        json!({
            "net": "simnet",
            "main_headers": main_headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
            "side_headers": side_headers.iter().map(|h| hex(&h.serialize())).collect::<Vec<_>>(),
            "info_height": 10,
            "birth_height": 6,
            "birth_time": birth_time,
        }),
    );

    let (main_locs, main_first) = w.block_locators(&[]).expect("main locs");
    let want_main: Vec<String> = go["main_locs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        main_locs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        want_main
    );
    assert_eq!(i64::from(main_first), go["main_first"].as_i64().unwrap());

    let side_nodes: Vec<BlockNode> = side_headers
        .iter()
        .map(|h| BlockNode::new(*h, None, None))
        .collect();
    let (side_locs, side_first) = w.block_locators(&side_nodes).expect("side locs");
    let want_side: Vec<String> = go["side_locs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        side_locs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        want_side
    );
    assert_eq!(i64::from(side_first), go["side_first"].as_i64().unwrap());

    let binfo = w
        .block_info(BlockIdentifier::from_height(10))
        .expect("block info");
    assert_eq!(binfo.hash.to_string(), go["info_hash"].as_str().unwrap());
    assert_eq!(i64::from(binfo.height), go["info_height"].as_i64().unwrap());
    assert_eq!(
        i64::from(binfo.confirmations),
        go["info_confs"].as_i64().unwrap()
    );
    assert_eq!(binfo.timestamp, go["info_timestamp"].as_i64().unwrap());
    assert_eq!(
        binfo.stake_invalidated,
        go["info_invalid"].as_bool().unwrap()
    );
    assert_eq!(hex(&binfo.header), go["info_header"].as_str().unwrap());

    let mut bs_h = BirthState {
        set_from_height: true,
        set_from_time: false,
        hash: Hash32([0; 32]),
        height: 6,
        time: 0,
    };
    w.set_birth_state_and_scan(&mut bs_h).expect("scan height");
    let got_h = w.birth_state().expect("bs").expect("some");
    assert_eq!(
        Hash(got_h.hash.0).to_string(),
        go["birth_h_hash"].as_str().unwrap()
    );
    assert_eq!(
        u64::from(got_h.height),
        go["birth_h_height"].as_u64().unwrap()
    );

    let mut bs_t = BirthState {
        set_from_height: false,
        set_from_time: true,
        hash: Hash32([0; 32]),
        height: 0,
        time: birth_time,
    };
    w.set_birth_state_and_scan(&mut bs_t).expect("scan time");
    let got_t = w.birth_state().expect("bs").expect("some");
    assert_eq!(
        Hash(got_t.hash.0).to_string(),
        go["birth_t_hash"].as_str().unwrap()
    );
    assert_eq!(
        u64::from(got_t.height),
        go["birth_t_height"].as_u64().unwrap()
    );

    let mut empty_bs = BirthState {
        set_from_height: false,
        set_from_time: false,
        hash: Hash32([0; 32]),
        height: 0,
        time: 0,
    };
    check_err(
        "birth_nothing",
        &w.set_birth_state_and_scan(&mut empty_bs),
        &go["nothing_err"],
    );
    check_err(
        "pre_dcp5_simnet",
        &w.validate_pre_dcp0005_cfilters(),
        &go["pre_dcp5_err"],
    );
}

#[test]
fn p2_accounts_upgrade_and_voting_xpriv_match_go() {
    let Some(mut oracle) = oracle_or_skip(ORACLE_NAME) else {
        return;
    };

    let seed = [0x42u8; 32];
    let go = oracle.call(
        "wallet.p2.accounts",
        json!({
            "net": "simnet",
            "gap_limit": 5,
            "account_gap_limit": 2,
            "seed": hex(&seed),
        }),
    );

    let cfg = Config {
        gap_limit: 5,
        account_gap_limit: 2,
        relay_fee: Amount(100_000),
        ..Config::default()
    };
    let w = support::test_wallet(simnet_params(), cfg, Some(&seed));
    w.unlock(support::PRIV_PASS, None).expect("unlock");

    assert_eq!(
        w.needs_accounts_sync().expect("needs before"),
        go["needs_before"].as_bool().unwrap()
    );
    check_err(
        "account_unlocked_0",
        &w.account_unlocked(0),
        &go["acct_unlocked_err"],
    );
    assert_eq!(
        u64::from(w.coin_type().expect("ct before")),
        go["ct_before"].as_u64().unwrap()
    );
    assert_eq!(
        w.current_address(0).expect("addr before").to_string(),
        go["addr_before"].as_str().unwrap()
    );

    let ctx = Ctx::background();
    let acct1 = w.next_account(&ctx, b"acct1").expect("acct1");
    assert_eq!(u64::from(acct1), go["acct1"].as_u64().unwrap());
    assert_eq!(
        w.needs_accounts_sync().expect("needs after"),
        go["needs_after"].as_bool().unwrap()
    );
    check_err(
        "next_account_gap_limit",
        &w.next_account(&ctx, b"acct2"),
        &go["gap_err"],
    );
    check_err(
        "upgrade_after_acct",
        &w.upgrade_to_slip0044_coin_type(),
        &go["upgrade_after_acct_err"],
    );

    let w2 = support::test_wallet(simnet_params(), cfg, Some(&seed));
    w2.unlock(support::PRIV_PASS, None).expect("unlock w2");
    w2.upgrade_to_slip0044_coin_type().expect("upgrade");
    assert_eq!(
        u64::from(w2.coin_type().expect("ct after")),
        go["ct_after"].as_u64().unwrap()
    );
    assert_eq!(
        w2.current_address(0).expect("addr after").to_string(),
        go["addr_after"].as_str().unwrap()
    );

    let vxpriv = w.voting_xpriv_from_seed(&seed).expect("voting xpriv");
    assert_eq!(
        vxpriv.string().as_str(),
        go["voting_xpriv"].as_str().unwrap()
    );
    check_err(
        "voting_xpriv_bad_seed",
        &w.voting_xpriv_from_seed(&seed[..1]),
        &go["bad_seed_err"],
    );
}
