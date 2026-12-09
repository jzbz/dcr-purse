// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Go differential tests against `tools/oracle/cmd/mixing` (`dcrd/mixing@v0.7.5`,
//! `dcrd/wire@v1.8.0`, `dcrd/mixing/mixpool`, `dcrd/mixing/utxoproof`) plus
//! multithreaded `MixPool::receive` and `CoinJoin` assembly/validation tests.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test code: small deterministic loops and slice indexing"
)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::{PrivateKey, PublicKey};
use dcroxide_mixing::{
    ChaCha20Prng, MAX_MCOUNT, MAX_MTOT, MAX_PEERS, MixBlockChain, PR_FLAG_CAN_SOLVE_ROOTS,
    PoolError, PoolMessage, SCRIPT_CLASS_P2PKH_V0, sign_message, sort_prs_for_session,
    validate_secp256k1_p2pkh,
};
use dcroxide_txscript::sign::{SignatureType, signature_script};
use dcroxide_txscript::{OP_SSGEN, OP_SSRTX, SIG_HASH_ALL, stdaddr};
use dcroxide_wire::{
    MIX_VERSION, Message, MixPairReqUTXO, MsgMixConfirm, MsgMixKeyExchange, MsgMixPairReq,
    MsgMixSecrets, MsgTx, OutPoint, TxOut,
};
use purse_ctx::Ctx;
use purse_mixclient::{
    CoinJoin, CoinJoinError, CoinJoinSigner, CoinJoinSize, DecapsulateError, KeyAgreementError, Kx,
    MSIZE, MixPool, ReceiveKind, RevealedKeys, const_time_slot_search, constant_time_output_search,
    secrets_commitment, size_limit_prs, validate_merged_coinjoin,
};
use purse_testutil::serde_json::json;
use purse_testutil::{SplitMix64, hex, oracle_or_skip, unhex};

#[derive(Clone)]
struct MockChain {
    params: Params,
    height: Arc<AtomicI64>,
}

impl MockChain {
    fn new(params: Params, height: i64) -> Self {
        Self {
            params,
            height: Arc::new(AtomicI64::new(height)),
        }
    }
}

impl MixBlockChain for MockChain {
    fn current_tip(&self) -> (Hash, i64) {
        (Hash::ZERO, self.height.load(Ordering::Relaxed))
    }

    fn chain_params(&self) -> &Params {
        &self.params
    }
}

fn priv_from_seed(seed_byte: u8) -> PrivateKey {
    let mut b = [0u8; 32];
    b[31] = seed_byte.max(1);
    b[0] = seed_byte.wrapping_mul(37);
    PrivateKey::from_bytes(&b).expect("non-zero secp256k1 key")
}

#[allow(clippy::too_many_arguments)]
fn make_signed_pr(
    id_priv: &PrivateKey,
    utxo_priv: &PrivateKey,
    out_point: OutPoint,
    expiry: u32,
    mix_amount: i64,
    mcount: u32,
    change: Option<TxOut>,
    opcode: u8,
) -> MsgMixPairReq {
    let id_pub = id_priv.public_key().serialize_compressed();
    let mut cj = CoinJoin::new(
        Box::new(|n| Ok(vec![[0u8; MSIZE]; n as usize])),
        change.clone(),
        mix_amount,
        expiry,
        mcount,
    );
    let h160 = stdaddr::hash160(&utxo_priv.public_key().serialize_compressed());
    let mut prev_script = purse_mixclient::coinjoin::p2pkh_script(&h160);
    if opcode != 0 {
        prev_script.insert(0, opcode);
    }
    let input_val =
        mix_amount * i64::from(mcount) + change.as_ref().map_or(0, |c| c.value) + 10_000;
    cj.add_input(out_point, input_val, &prev_script, utxo_priv)
        .expect("add_input");

    let mut pr = MsgMixPairReq {
        signature: [0u8; 64],
        identity: id_pub,
        expiry,
        mix_amount,
        script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: mcount,
        input_value: cj.input_value(),
        utxos: cj.pr_utxos().to_vec(),
        change,
        flags: PR_FLAG_CAN_SOLVE_ROOTS,
        pairing_flags: 0,
    };
    sign_message(&mut pr, id_priv).expect("sign PR");
    pr
}

#[test]
fn oracle_new_kx_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    let mut rng = SplitMix64::from_env("oracle_new_kx_matches_go");
    for &(case_idx, run) in &[(0usize, 0u32), (1, 1), (2, 7), (3, 42), (4, 0), (5, 99)] {
        let mut seed = [0u8; 32];
        rng.fill(&mut seed);

        let go = oracle.call(
            "new_kx",
            json!({
                "seed_hex": hex(&seed),
                "run": run,
            }),
        );

        let mut prng = ChaCha20Prng::new(&seed, run);
        let kx = Kx::from_prng(&mut prng).expect("Kx::from_prng");
        let next32 = prng.next_bytes(32);

        assert_eq!(
            hex(&kx.ecdh_public_key.serialize_compressed()),
            go["ecdh_pub_hex"].as_str().unwrap(),
            "case {case_idx} run {run}: ecdh_pub mismatch"
        );
        assert_eq!(
            hex(&*kx.ecdh_private_key.serialize()),
            go["ecdh_priv_hex"].as_str().unwrap(),
            "case {case_idx} run {run}: ecdh_priv mismatch"
        );
        assert_eq!(
            hex(&*kx.pq_public_key),
            go["pq_pub_hex"].as_str().unwrap(),
            "case {case_idx} run {run}: pq_pub mismatch"
        );
        assert_eq!(
            hex(kx.pq_private_key.as_bytes()),
            go["pq_priv_hex"].as_str().unwrap(),
            "case {case_idx} run {run}: pq_priv mismatch"
        );
        assert_eq!(
            hex(&next32),
            go["next32_hex"].as_str().unwrap(),
            "case {case_idx} run {run}: PRNG stream offset mismatch"
        );
    }
}

#[test]
fn oracle_shared_secrets_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    let mut rng = SplitMix64::from_env("oracle_shared_secrets_matches_go");
    let configs: &[(&str, u32, &[u32])] = &[
        ("four_single", 0, &[1, 1, 1, 1]),
        ("mixed_multi", 1, &[2, 1, 3, 1]),
        ("higher_run_multi", 3, &[4, 2, 1, 3]),
    ];

    for &(label, run, mcounts) in configs {
        let n = mcounts.len();
        let mut sid = [0u8; 32];
        rng.fill(&mut sid);

        let mut seeds = Vec::with_capacity(n);
        for _ in 0..n {
            let mut s = [0u8; 32];
            rng.fill(&mut s);
            seeds.push(s);
        }

        let go = oracle.call(
            "shared_secrets",
            json!({
                "seeds_hex": seeds.iter().map(|s| hex(s)).collect::<Vec<_>>(),
                "sid_hex": hex(&sid),
                "run": run,
                "mcounts": mcounts,
            }),
        );

        let mut kxs = Vec::with_capacity(n);
        let mut prngs = Vec::with_capacity(n);
        for s in &seeds {
            let mut prng = ChaCha20Prng::new(s, run);
            let kx = Kx::from_prng(&mut prng).expect("Kx::from_prng");
            kxs.push(kx);
            prngs.push(prng);
        }
        let ecdh_pubs: Vec<PublicKey> = kxs.iter().map(|k| k.ecdh_public_key).collect();
        let pq_pubs_owned: Vec<[u8; 1218]> = kxs.iter().map(|k| *k.pq_public_key).collect();
        let pq_pub_refs: Vec<&[u8; 1218]> = pq_pubs_owned.iter().collect();

        let mut all_cts = Vec::with_capacity(n);
        for i in 0..n {
            let cts = kxs[i]
                .encapsulate_prng(&mut prngs[i], &pq_pub_refs)
                .expect("encapsulate");
            let next32 = prngs[i].next_bytes(32);
            assert_eq!(
                hex(&next32),
                go["after_encap_next32"][i].as_str().unwrap(),
                "{label} peer {i}: after_encap_next32 mismatch"
            );
            for j in 0..n {
                assert_eq!(
                    hex(&cts[j]),
                    go["cts_hex"][i][j].as_str().unwrap(),
                    "{label} peer {i}->{j}: ciphertext mismatch"
                );
                assert_eq!(
                    hex(kxs[i].pq_cleartexts[j].as_bytes()),
                    go["cleartexts_hex"][i][j].as_str().unwrap(),
                    "{label} peer {i}->{j}: cleartext mismatch"
                );
            }
            all_cts.push(cts);
        }

        for i in 0..n {
            let cts_for_me: Vec<[u8; 1047]> = (0..n).map(|from| all_cts[from][i]).collect();
            let rk = RevealedKeys {
                ecdh_public_keys: ecdh_pubs.clone(),
                ciphertexts: cts_for_me.clone(),
                my_index: i as u32,
            };
            let ss = kxs[i]
                .shared_secrets(&rk, &sid, mcounts)
                .expect("shared_secrets");

            let go_peer = &go["peers"][i];
            let go_sr = go_peer["sr_secrets"].as_array().unwrap();
            assert_eq!(
                ss.sr_secrets.len(),
                go_sr.len(),
                "{label} peer {i}: sr rows"
            );
            for (a, row) in ss.sr_secrets.iter().enumerate() {
                let go_row = go_sr[a].as_array().unwrap();
                assert_eq!(row.len(), go_row.len());
                for (b, cell) in row.iter().enumerate() {
                    assert_eq!(
                        hex(cell),
                        go_row[b].as_str().unwrap(),
                        "{label} peer {i} sr[{a}][{b}]"
                    );
                }
            }

            let go_dc = go_peer["dc_secrets"].as_array().unwrap();
            assert_eq!(
                ss.dc_secrets.len(),
                go_dc.len(),
                "{label} peer {i}: dc rows"
            );
            for (a, row) in ss.dc_secrets.iter().enumerate() {
                let go_row = go_dc[a].as_array().unwrap();
                assert_eq!(row.len(), go_row.len());
                for (b, vec) in row.iter().enumerate() {
                    if go_row[b].is_null() {
                        assert!(
                            vec.is_empty(),
                            "{label} peer {i} dc[{a}][{b}] expected empty"
                        );
                        continue;
                    }
                    let go_vec = go_row[b].as_array().unwrap();
                    assert_eq!(vec.len(), go_vec.len());
                    for (c, elem) in vec.iter().enumerate() {
                        assert_eq!(
                            hex(elem),
                            go_vec[c].as_str().unwrap(),
                            "{label} peer {i} dc[{a}][{b}][{c}]"
                        );
                    }
                }
            }

            // Verify DecapsulateError reports the exact submitting peer index
            // when a peer's ciphertext is corrupted.
            let bad_peer = (i + 1) % n;
            let mut bad_cts = cts_for_me;
            bad_cts[bad_peer][0] ^= 0xff;
            let bad_rk = RevealedKeys {
                ecdh_public_keys: ecdh_pubs.clone(),
                ciphertexts: bad_cts,
                my_index: i as u32,
            };
            let err = kxs[i]
                .shared_secrets(&bad_rk, &sid, mcounts)
                .expect_err("corrupted ciphertext must fail decapsulation");
            assert!(
                matches!(
                    err,
                    KeyAgreementError::Decapsulate(DecapsulateError { submitting_index })
                        if submitting_index == bad_peer as u32
                ),
                "{label} peer {i}: expected DecapsulateError({bad_peer}), got {err:?}"
            );
        }
    }
}

#[test]
fn oracle_commitment_and_pairing_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    let id_priv = priv_from_seed(11);
    let utxo_priv = priv_from_seed(22);
    let pr = make_signed_pr(
        &id_priv,
        &utxo_priv,
        OutPoint {
            hash: Hash([0x42; 32]),
            index: 1,
            tree: 0,
        },
        1_234,
        1 << 24,
        2,
        Some(TxOut {
            value: 500_000,
            version: 0,
            pk_script: purse_mixclient::coinjoin::p2pkh_script(&[0xaa; 20]),
        }),
        0,
    );
    let pr_bytes = Message::MixPairReq(pr.clone())
        .encode_payload(MIX_VERSION)
        .expect("encode PR");

    let sid = [0x55; 32];
    let seed = [0x77; 32];
    let sr_msgs = vec![vec![0x11; 16], vec![0x22; 15]];
    let dc_msgs = vec![[0x33; MSIZE], [0x44; MSIZE]];

    let go = oracle.call(
        "commitment_and_pairing",
        json!({
            "identity_hex": hex(&pr.identity),
            "sid_hex": hex(&sid),
            "run": 2,
            "seed_hex": hex(&seed),
            "sr_msgs_hex": sr_msgs.iter().map(|v| hex(v)).collect::<Vec<_>>(),
            "dc_msgs_hex": dc_msgs.iter().map(|v| hex(v)).collect::<Vec<_>>(),
            "pr_hex": hex(&pr_bytes),
        }),
    );

    let comm = secrets_commitment(pr.identity, sid, 2, seed, sr_msgs, dc_msgs);
    assert_eq!(hex(comm.as_bytes()), go["commitment_hex"].as_str().unwrap());
    assert_eq!(
        hex(pr.mix_hash().expect("mix_hash").as_bytes()),
        go["pr_hash_hex"].as_str().unwrap()
    );
    assert_eq!(hex(&pr.pairing()), go["pr_pairing_hex"].as_str().unwrap());
}

#[test]
fn oracle_coinjoin_size_and_q4_truncation() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    // Build a peer list that crosses 100,000 bytes (600 inputs * 166 = 99,600),
    // rejects a heavy peer, then has a small tail peer that fits individually.
    let peers: Vec<(usize, usize, Option<usize>)> = vec![
        (200, 16, Some(25)),
        (200, 16, Some(25)),
        (190, 16, None),
        // This heavy peer pushes estimated size >= 100_000 (excluded).
        (30, 16, Some(25)),
        // This tiny peer fits individually after the excluded one.
        (1, 1, None),
    ];

    let go_peers: Vec<_> = peers
        .iter()
        .map(|&(inputs, mcount, change)| {
            json!({
                "inputs": inputs,
                "mcount": mcount,
                "has_change": change.is_some(),
                "change_script_size": change.unwrap_or(0),
            })
        })
        .collect();
    let go = oracle.call("coinjoin_size", json!({ "peers": go_peers }));

    let mut cjs = CoinJoinSize::new();
    let go_results = go["results"].as_array().unwrap();
    for (i, &(inputs, mcount, change)) in peers.iter().enumerate() {
        let ch_txout = change.map(|sz| TxOut {
            value: 100_000,
            version: 0,
            pk_script: vec![0u8; sz],
        });
        let res = cjs.join(inputs, mcount, ch_txout.as_ref());
        let go_acc = go_results[i]["accepted"].as_bool().unwrap();
        let go_est = go_results[i]["estimated"].as_u64().unwrap() as usize;
        assert_eq!(res.is_ok(), go_acc, "peer {i} accepted mismatch");
        if let Ok(est) = res {
            assert_eq!(est, go_est, "peer {i} estimated size mismatch");
        }
    }
    assert_eq!(
        cjs.current_inputs,
        go["final_inputs"].as_u64().unwrap() as usize
    );
    assert_eq!(
        cjs.current_output_script_sizes.len(),
        go["final_outputs"].as_u64().unwrap() as usize
    );
    assert_eq!(
        cjs.estimated_size(),
        go["final_size"].as_u64().unwrap() as usize
    );

    // Verify Quirk Q4 truncation in `size_limit_prs`: the excluded peer is at
    // index 3, so index 4 (which fits individually) is dropped from `kept` too!
    let dummy_prs: Vec<MsgMixPairReq> = peers
        .iter()
        .enumerate()
        .map(|(i, &(inputs, mcount, change))| MsgMixPairReq {
            signature: [0u8; 64],
            identity: [i as u8; 33],
            expiry: 100,
            mix_amount: 1 << 20,
            script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
            tx_version: 1,
            lock_time: 0,
            message_count: mcount as u32,
            input_value: 1 << 25,
            utxos: vec![
                MixPairReqUTXO {
                    out_point: OutPoint {
                        hash: Hash::ZERO,
                        index: 0,
                        tree: 0,
                    },
                    script: Vec::new(),
                    pub_key: vec![0x02; 33],
                    signature: vec![0u8; 64],
                    opcode: 0,
                };
                inputs
            ],
            change: change.map(|sz| TxOut {
                value: 100_000,
                version: 0,
                pk_script: vec![0u8; sz],
            }),
            flags: PR_FLAG_CAN_SOLVE_ROOTS,
            pairing_flags: 0,
        })
        .collect();
    let (kept, excluded) = size_limit_prs(&dummy_prs).expect("must size-limit");
    assert_eq!(
        kept.len(),
        3,
        "Q4 must truncate tail after last excluded PR"
    );
    assert_eq!(excluded.len(), 1);
    assert_eq!(excluded[0].identity, [3u8; 33]);

    // Also verify MAX_PEERS and MAX_MTOT caps trigger size_limit_prs.
    let too_many_peers: Vec<MsgMixPairReq> = (0..=MAX_PEERS)
        .map(|i| {
            let mut pr = dummy_prs[4].clone();
            pr.identity = [i as u8; 33];
            pr
        })
        .collect();
    let (kept_p, exc_p) = size_limit_prs(&too_many_peers).expect("must cap MAX_PEERS");
    assert_eq!(kept_p.len(), MAX_PEERS as usize);
    assert_eq!(exc_p.len(), 1);

    let per_peer = MAX_MCOUNT;
    let count_for_mtot = (MAX_MTOT / per_peer) + 1;
    // Use 65 peers if MAX_MTOT/16 == 64; verify MAX_MTOT with 64 peers? 64*16 == 1024 exact.
    // A 65th peer hits both MAX_PEERS and MAX_MTOT.
    let too_many_msgs: Vec<MsgMixPairReq> = (0..count_for_mtot)
        .map(|i| {
            let mut pr = dummy_prs[4].clone();
            pr.identity = [i as u8; 33];
            pr.message_count = per_peer;
            pr
        })
        .collect();
    let (kept_m, exc_m) = size_limit_prs(&too_many_msgs).expect("must cap MAX_MTOT");
    assert_eq!(kept_m.len(), (MAX_MTOT / per_peer) as usize);
    assert_eq!(exc_m.len(), 1);
}

#[test]
fn oracle_utxo_proof_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    for &(seed_byte, expires) in &[(1u8, 100u32), (7, 50_000), (42, 999_999)] {
        let priv_key = priv_from_seed(seed_byte);
        let go = oracle.call(
            "utxo_proof",
            json!({
                "priv_hex": hex(&*priv_key.serialize()),
                "expires": expires,
            }),
        );
        assert!(go["valid"].as_bool().unwrap());

        let mut cj = CoinJoin::new(Box::new(|_| Ok(Vec::new())), None, 1 << 22, expires, 1);
        let pub_bytes = priv_key.public_key().serialize_compressed();
        let h160 = stdaddr::hash160(&pub_bytes);
        let prev_script = purse_mixclient::coinjoin::p2pkh_script(&h160);
        cj.add_input(
            OutPoint {
                hash: Hash([seed_byte; 32]),
                index: 0,
                tree: 0,
            },
            1 << 23,
            &prev_script,
            &priv_key,
        )
        .expect("add_input");

        let u = &cj.pr_utxos()[0];
        assert_eq!(hex(&u.pub_key), go["pub_hex"].as_str().unwrap());
        assert_eq!(hex(&u.signature), go["sig_hex"].as_str().unwrap());
        assert!(validate_secp256k1_p2pkh(&u.pub_key, &u.signature, expires));
        assert!(!validate_secp256k1_p2pkh(
            &u.pub_key,
            &u.signature,
            expires + 1
        ));
    }
}

#[test]
fn oracle_mixpool_accept_matches_go() {
    let Some(mut oracle) = oracle_or_skip("mixing") else {
        return;
    };

    let params = simnet_params();
    let tip = 100u32;
    let expiry = 150u32;
    let mix_amount = 1 << 22;

    // 4 honest peers + 1 duplicate outpoint with higher expiry + 1 bad-sig PR.
    let mut prs = Vec::new();
    let mut id_privs = Vec::new();
    for i in 0..4u8 {
        let id_priv = priv_from_seed(10 + i);
        let utxo_priv = priv_from_seed(30 + i);
        let pr = make_signed_pr(
            &id_priv,
            &utxo_priv,
            OutPoint {
                hash: Hash([100 + i; 32]),
                index: 0,
                tree: 0,
            },
            expiry,
            mix_amount,
            1,
            None,
            0,
        );
        id_privs.push(id_priv);
        prs.push(pr);
    }

    // Build a valid KE from peer 0 referencing the 4 sorted PRs at the current epoch.
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let epoch = (now_secs / 600) * 600;
    let mut sorted_prs = prs.clone();
    let sid = sort_prs_for_session(&mut sorted_prs, epoch);
    let peer0_pos = sorted_prs
        .iter()
        .position(|p| p.identity == prs[0].identity)
        .unwrap() as u32;
    let mut prng = ChaCha20Prng::new(&[0x11; 32], 0);
    let kx0 = Kx::from_prng(&mut prng).expect("kx0");
    let mut ke0 = MsgMixKeyExchange {
        signature: [0u8; 64],
        identity: prs[0].identity,
        session_id: sid,
        epoch,
        run: 0,
        pos: peer0_pos,
        ecdh: kx0.ecdh_public_key.serialize_compressed(),
        pqpk: *kx0.pq_public_key,
        commitment: [0x99; 32],
        seen_prs: sorted_prs.iter().map(|p| p.mix_hash().unwrap()).collect(),
    };
    sign_message(&mut ke0, &id_privs[0]).expect("sign KE");

    // A bad-signature PR.
    let mut bad_pr = prs[0].clone();
    bad_pr.signature[0] ^= 0xff;

    let sequence: Vec<(&str, PoolMessage, Vec<u8>, u64)> = vec![
        (
            "mixpairreq",
            PoolMessage::PR(prs[0].clone()),
            Message::MixPairReq(prs[0].clone())
                .encode_payload(MIX_VERSION)
                .unwrap(),
            1,
        ),
        (
            "mixpairreq",
            PoolMessage::PR(prs[1].clone()),
            Message::MixPairReq(prs[1].clone())
                .encode_payload(MIX_VERSION)
                .unwrap(),
            2,
        ),
        (
            "mixpairreq",
            PoolMessage::PR(prs[2].clone()),
            Message::MixPairReq(prs[2].clone())
                .encode_payload(MIX_VERSION)
                .unwrap(),
            3,
        ),
        (
            "mixpairreq",
            PoolMessage::PR(prs[3].clone()),
            Message::MixPairReq(prs[3].clone())
                .encode_payload(MIX_VERSION)
                .unwrap(),
            4,
        ),
        (
            "mixpairreq",
            PoolMessage::PR(bad_pr.clone()),
            Message::MixPairReq(bad_pr)
                .encode_payload(MIX_VERSION)
                .unwrap(),
            5,
        ),
        (
            "mixkeyxchg",
            PoolMessage::KE(Box::new(ke0.clone())),
            Message::MixKeyExchange(Box::new(ke0))
                .encode_payload(MIX_VERSION)
                .unwrap(),
            1,
        ),
    ];

    let pairing = prs[0].pairing();
    let go = oracle.call(
        "mixpool_accept",
        json!({
            "net": "simnet",
            "tip_height": tip,
            "messages": sequence.iter().map(|(cmd, _, raw, src)| json!({
                "cmd": cmd,
                "hex": hex(raw),
                "src": src,
            })).collect::<Vec<_>>(),
            "pairing_hex": hex(&pairing),
            "epoch": epoch,
            "expire_at": expiry,
        }),
    );

    let rust_pool = MixPool::new(MockChain::new(params, i64::from(tip)));
    assert_eq!(rust_pool.epoch_secs(), go["epoch_secs"].as_i64().unwrap());

    let go_verdicts = go["verdicts"].as_array().unwrap();
    for (i, (_, pm, _, src)) in sequence.iter().enumerate() {
        let rust_res = rust_pool.accept_message(pm, *src);
        let go_v = &go_verdicts[i];
        let go_ok = go_v.get("err").is_none();
        assert_eq!(
            rust_res.is_ok(),
            go_ok,
            "msg {i} verdict mismatch: rust_err={:?} go={go_v:?}",
            rust_res.as_ref().err()
        );
        if let Ok(acc) = rust_res {
            let mut rust_hashes: Vec<String> = acc
                .iter()
                .map(|m| hex(m.mix_hash().unwrap().as_bytes()))
                .collect();
            let mut go_hashes: Vec<String> = go_v["accepted"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            rust_hashes.sort();
            go_hashes.sort();
            assert_eq!(rust_hashes, go_hashes, "msg {i} accepted hashes");
        }
    }

    let mut rust_compat: Vec<String> = rust_pool
        .compatible_prs(&pairing)
        .iter()
        .map(|p| hex(p.mix_hash().unwrap().as_bytes()))
        .collect();
    let mut go_compat: Vec<String> = go["compat_prs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    rust_compat.sort();
    go_compat.sort();
    assert_eq!(rust_compat, go_compat, "compatible_prs mismatch");

    let mut rust_kes: Vec<String> = rust_pool
        .receive_kes_by_pairing(&pairing, epoch)
        .iter()
        .map(|k| hex(k.mix_hash().unwrap().as_bytes()))
        .collect();
    let mut go_kes: Vec<String> = go["kes_by_pair"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    rust_kes.sort();
    go_kes.sort();
    assert_eq!(rust_kes.len(), 1, "KE must be accepted at current epoch");
    assert_eq!(rust_kes, go_kes, "receive_kes_by_pairing mismatch");

    rust_pool.expire_messages(expiry);
    assert_eq!(
        rust_pool.mix_prs().len(),
        go["remaining_prs"].as_array().unwrap().len(),
        "remaining_prs after expire mismatch"
    );
}

#[test]
fn mixpool_receive_blocking_wakeup_rs_and_cancel() {
    let pool = MixPool::new(MockChain::new(simnet_params(), 100));
    let expiry = 150u32;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let epoch = (now_secs / 600) * 600;

    let mut prs = Vec::new();
    let mut id_privs = Vec::new();
    for i in 0..4u8 {
        let id_priv = priv_from_seed(50 + i);
        let utxo_priv = priv_from_seed(70 + i);
        let pr = make_signed_pr(
            &id_priv,
            &utxo_priv,
            OutPoint {
                hash: Hash([200 + i; 32]),
                index: 0,
                tree: 0,
            },
            expiry,
            1 << 22,
            1,
            None,
            0,
        );
        pool.accept_message(&PoolMessage::PR(pr.clone()), u64::from(i) + 1)
            .expect("accept PR");
        id_privs.push(id_priv);
        prs.push(pr);
    }

    let mut sorted_prs = prs.clone();
    let sid = sort_prs_for_session(&mut sorted_prs, epoch);
    let seen_prs: Vec<Hash> = sorted_prs.iter().map(|p| p.mix_hash().unwrap()).collect();

    let make_ke = |idx: usize| {
        let pos = sorted_prs
            .iter()
            .position(|p| p.identity == prs[idx].identity)
            .unwrap() as u32;
        let mut prng = ChaCha20Prng::new(&[idx as u8 + 1; 32], 0);
        let kx = Kx::from_prng(&mut prng).unwrap();
        let mut ke = MsgMixKeyExchange {
            signature: [0u8; 64],
            identity: prs[idx].identity,
            session_id: sid,
            epoch,
            run: 0,
            pos,
            ecdh: kx.ecdh_public_key.serialize_compressed(),
            pqpk: *kx.pq_public_key,
            commitment: [0x22; 32],
            seen_prs: seen_prs.clone(),
        };
        sign_message(&mut ke, &id_privs[idx]).unwrap();
        ke
    };

    // Accept KE 0 so session exists.
    let ke0 = make_ke(0);
    pool.accept_message(&PoolMessage::KE(Box::new(ke0.clone())), 1)
        .expect("accept KE 0");

    // 1. Deadline expiry returns partial results with Ok (no timeout error).
    let partial = pool
        .receive(
            &Ctx::background(),
            sid,
            ReceiveKind::Ke,
            4,
            Some(Instant::now() + Duration::from_millis(30)),
        )
        .expect("deadline returns Ok(partial)");
    assert_eq!(partial.kes.len(), 1);

    // 2. Ctx cancellation wakes blocked receiver immediately with partial.
    let (ctx, cancel) = Ctx::background().with_cancel();
    let pool_c = pool.clone();
    let handle = thread::spawn(move || {
        pool_c.receive(
            &ctx,
            sid,
            ReceiveKind::Ke,
            4,
            Some(Instant::now() + Duration::from_secs(10)),
        )
    });
    thread::sleep(Duration::from_millis(25));
    let start = Instant::now();
    cancel.cancel();
    let res = handle
        .join()
        .expect("join")
        .expect("cancel returns Ok(partial)");
    assert_eq!(res.kes.len(), 1);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "ctx cancel must wake promptly"
    );

    // 3. Accept all 4 KEs, then block waiting for 4 CTs: peers 0..3 send CTs
    //    and peer 3 sends an RS instead. The RS counts toward expected=4
    //    distinct senders, wakes the waiter promptly, and surfaces
    //    PoolError::SecretsRevealed with the 3 partial CTs intact.
    let ke1 = make_ke(1);
    let ke2 = make_ke(2);
    let ke3 = make_ke(3);
    let ke_hashes: Vec<Hash> = [&ke0, &ke1, &ke2, &ke3]
        .iter()
        .map(|k| k.mix_hash().unwrap())
        .collect();
    pool.accept_message(&PoolMessage::KE(Box::new(ke1)), 2)
        .expect("accept KE 1");
    pool.accept_message(&PoolMessage::KE(Box::new(ke2)), 3)
        .expect("accept KE 2");
    pool.accept_message(&PoolMessage::KE(Box::new(ke3)), 4)
        .expect("accept KE 3");

    let make_ct = |idx: usize| {
        let mut ct = dcroxide_wire::MsgMixCiphertexts {
            signature: [0u8; 64],
            identity: prs[idx].identity,
            session_id: sid,
            run: 0,
            ciphertexts: vec![[idx as u8; 1047]; 4],
            seen_key_exchanges: ke_hashes.clone(),
        };
        sign_message(&mut ct, &id_privs[idx]).unwrap();
        ct
    };
    let ct0 = make_ct(0);
    let ct1 = make_ct(1);
    let ct2 = make_ct(2);
    let mut rs3 = MsgMixSecrets {
        signature: [0u8; 64],
        identity: prs[3].identity,
        session_id: sid,
        run: 0,
        seed: [0x33; 32],
        slot_reserve_msgs: vec![vec![0x01; 16]],
        dc_net_msgs: vec![[0x02; MSIZE]],
        seen_secrets: Vec::new(),
    };
    sign_message(&mut rs3, &id_privs[3]).unwrap();

    let pool_w = pool.clone();
    let start_wait = Instant::now();
    let wait_handle = thread::spawn(move || {
        pool_w.receive(
            &Ctx::background(),
            sid,
            ReceiveKind::Ct,
            4,
            Some(Instant::now() + Duration::from_secs(5)),
        )
    });
    thread::sleep(Duration::from_millis(25));
    let a0 = pool
        .accept_message(&PoolMessage::CT(ct0), 1)
        .expect("accept CT 0");
    assert_eq!(a0.len(), 1);
    let a1 = pool
        .accept_message(&PoolMessage::CT(ct1), 2)
        .expect("accept CT 1");
    assert_eq!(a1.len(), 1);
    let a2 = pool
        .accept_message(&PoolMessage::CT(ct2), 3)
        .expect("accept CT 2");
    assert_eq!(a2.len(), 1);
    let a3 = pool
        .accept_message(&PoolMessage::RS(rs3), 4)
        .expect("accept RS 3");
    assert_eq!(a3.len(), 1);

    let recv_err = wait_handle
        .join()
        .expect("join")
        .expect_err("RS must trigger SecretsRevealed");
    assert!(matches!(recv_err.error, PoolError::SecretsRevealed));
    assert_eq!(recv_err.partial.cts.len(), 3);
    assert!(
        start_wait.elapsed() < Duration::from_secs(2),
        "RS must wake ReceiveKind::Ct promptly without waiting for deadline"
    );

    // ReceiveKind::Rs succeeds and returns the RS message.
    let rs_stage = pool
        .receive(&Ctx::background(), sid, ReceiveKind::Rs, 1, None)
        .expect("ReceiveKind::Rs");
    assert_eq!(rs_stage.rss.len(), 1);
}

struct KeyMapSigner {
    keys: HashMap<Vec<u8>, PrivateKey>,
}

impl CoinJoinSigner for KeyMapSigner {
    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String> {
        let priv_key = self
            .keys
            .get(prev_script)
            .ok_or_else(|| "missing key for prev_script".to_string())?;
        let sig_script = signature_script(
            tx,
            index,
            prev_script,
            SIG_HASH_ALL,
            &*priv_key.serialize(),
            SignatureType::EcdsaSecp256k1,
            true,
        )
        .map_err(|e| e.to_string())?;
        tx.tx_in[index].signature_script = sig_script;
        Ok(())
    }
}

#[test]
fn coinjoin_assembly_ct_search_and_merged_validation() {
    // 1. Constant-time slot search (including short big-endian slices and last-match rule).
    let roots = vec![
        vec![0x01, 0x02],
        vec![0x00, 0x01, 0x02], // same field element as roots[0]
        vec![0x7f; 16],
    ];
    assert_eq!(const_time_slot_search(&[0x01, 0x02], &roots), 1);
    assert_eq!(const_time_slot_search(&[0x7f; 16], &roots), 2);
    assert_eq!(const_time_slot_search(&[0x03], &roots), -1);

    // 2. Full 4-peer CoinJoin assembly with plain P2PKH + OP_SSGEN + OP_SSRTX inputs.
    let opcodes = [0u8, OP_SSGEN, OP_SSRTX, 0u8];
    let expiry = 200u32;
    let mix_amount = 1 << 22;

    let mut id_privs = Vec::new();
    let mut utxo_privs = Vec::new();
    let mut prs = Vec::new();
    let mut cjs = Vec::new();
    let mut signers = Vec::new();
    let mut all_msgs = Vec::new();

    for (i, &opcode) in opcodes.iter().enumerate() {
        let id_priv = priv_from_seed(90 + i as u8);
        let utxo_priv = priv_from_seed(110 + i as u8);
        let out_point = OutPoint {
            hash: Hash([150 + i as u8; 32]),
            index: i as u32,
            tree: if opcode != 0 { 1 } else { 0 },
        };
        let msg = [0xa0 + i as u8; MSIZE];
        let mut cj = CoinJoin::new(
            Box::new(move |_| Ok(vec![msg])),
            None,
            mix_amount,
            expiry,
            1,
        );
        let h160 = stdaddr::hash160(&utxo_priv.public_key().serialize_compressed());
        let mut prev_script = purse_mixclient::coinjoin::p2pkh_script(&h160);
        if opcode != 0 {
            prev_script.insert(0, opcode);
        }
        cj.add_input(out_point, mix_amount + 10_000, &prev_script, &utxo_priv)
            .expect("add_input");

        let mut pr = MsgMixPairReq {
            signature: [0u8; 64],
            identity: id_priv.public_key().serialize_compressed(),
            expiry,
            mix_amount,
            script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
            tx_version: 1,
            lock_time: 0,
            message_count: 1,
            input_value: cj.input_value(),
            utxos: cj.pr_utxos().to_vec(),
            change: None,
            flags: PR_FLAG_CAN_SOLVE_ROOTS,
            pairing_flags: 0,
        };
        sign_message(&mut pr, &id_priv).unwrap();

        let mut map = HashMap::new();
        map.insert(prev_script, utxo_priv.clone());
        signers.push(KeyMapSigner { keys: map });
        id_privs.push(id_priv);
        utxo_privs.push(utxo_priv);
        prs.push(pr);
        cjs.push(cj);
        all_msgs.push(msg);
    }

    // All 4 peers reset, generate, add all 4 mixed messages, sort, confirm.
    let mut cms = Vec::new();
    for i in 0..4usize {
        cjs[i].reset_unmixed(&prs);
        let gens = cjs[i].generate().expect("generate");
        assert_eq!(gens, vec![all_msgs[i]]);
        for m in &all_msgs {
            cjs[i].add_mixed_message(m);
        }
        cjs[i].sort();
        cjs[i].confirm(&signers[i]).expect("confirm");
        assert_eq!(cjs[i].mixed_indices().len(), 1);

        let cm = MsgMixConfirm {
            signature: [0u8; 64],
            identity: prs[i].identity,
            session_id: [0x11; 32],
            run: 0,
            mix: cjs[i].tx().clone(),
            seen_dc_nets: Vec::new(),
        };
        cms.push(cm);
    }

    // Peer 0 merges all 4 CMs and validates the merged coinjoin.
    for cm in &cms {
        cjs[0].merge_signatures(cm).expect("merge");
    }
    validate_merged_coinjoin(cjs[0].tx(), &prs).expect("valid merged coinjoin");

    // Verify OQ4 (a) `set_final_tx` updates another CoinJoin cleanly.
    let final_tx = cjs[0].tx().clone();
    cjs[1].set_final_tx(final_tx.clone());
    assert_eq!(cjs[1].tx_hash(), cjs[0].tx_hash());
    validate_merged_coinjoin(cjs[1].tx(), &prs).expect("set_final_tx valid");

    // Verify constant_time_output_search returns MissingGen on an absent script.
    let absent = purse_mixclient::coinjoin::p2pkh_script(&[0xff; MSIZE]);
    assert_eq!(
        constant_time_output_search(&final_tx, mix_amount, 0, &[absent]),
        Err(CoinJoinError::MissingGen)
    );

    // Verify merge_signatures rejects a different transaction.
    let mut wrong_cm = cms[1].clone();
    wrong_cm.mix.lock_time = 999;
    assert_eq!(
        cjs[0].merge_signatures(&wrong_cm),
        Err(CoinJoinError::SignedWrongTx)
    );

    // Verify validate_merged_coinjoin blames the exact contributor on a bad sig.
    let mut bad_tx = final_tx;
    let target_idx = 2usize;
    let target_op = bad_tx.tx_in[target_idx].previous_out_point;
    let expected_contributor = prs
        .iter()
        .find(|p| p.utxos.iter().any(|u| u.out_point == target_op))
        .unwrap()
        .identity;
    bad_tx.tx_in[target_idx].signature_script = unhex("00");
    let err = validate_merged_coinjoin(&bad_tx, &prs).expect_err("bad sig must fail");
    assert!(
        matches!(
            err,
            CoinJoinError::ScriptValidation {
                input_index,
                contributor,
                ..
            } if input_index == target_idx && contributor == expected_contributor
        ),
        "expected ScriptValidation on input {target_idx}, got {err:?}"
    );
}
