// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Hash and message signing and message verification against dcrwallet's
//! behaviour as the pinned source and spec 06 §5.12 give it: `SignHashes`
//! over hashes of every length (spec 24 quirk Q-31), `SignMessage`,
//! `VerifyMessage` (its address comparison by string, spec 06 Q22, and
//! dcrd's text for every `RecoverCompact` failure, spec 24 §8), the locked,
//! imported-key, script-address and watching-only cases, on all four
//! networks where the network matters; that message and hash signing
//! draw nothing; and a property test that every message signature
//! verifies for its address and for no other.
//!
//! Expected texts are Go's from the pinned source; the oracle runner's
//! `wallet.sign_hashes`, `sign_message` and `verify_message` compare them
//! with Go's (`crates/purse-udb/tests/wallet_sign.rs`).
//!
//! `PURSE_WALLET_SIGN_CASES` (default 1) multiplies the property test's
//! random instances; `PURSE_TEST_SEED` varies or reproduces them.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts and indexes"
)]

mod support;

use std::sync::Arc;

use dcroxide_chaincfg::Params;
use dcroxide_dcrec::secp256k1::ecdsa;
use dcroxide_dcrec::secp256k1::{PrivateKey, PublicKey};
use dcroxide_txscript::stdaddr::{self, Address};
use purse_dcrutil::wif::{SignatureType as WifType, Wif};
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_snacl::{Limits, OsRandom};
use purse_testutil::SplitMix64;
use purse_wallet::{
    SIGNED_MESSAGE_MAGIC, Wallet, message_hash, normalize_hash, recover_compact_error_text,
    verify_message,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store, test_wallet};

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

const SEED: [u8; 32] = [0x5b; 32];

fn networks() -> [Params; 4] {
    [
        dcroxide_chaincfg::mainnet_params(),
        dcroxide_chaincfg::testnet3_params(),
        dcroxide_chaincfg::simnet_params(),
        dcroxide_chaincfg::regnet_params(),
    ]
}

fn unlocked(params: Params) -> Wallet {
    let w = test_wallet(params, basic_config(), Some(&SEED));
    w.unlock(PRIV_PASS, None).expect("unlock");
    w
}

/// The compressed public key and P2PKH address of account 0's external
/// address `index`, recorded in the address manager.
fn derived(w: &Wallet, index: u32) -> ([u8; 33], Address) {
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            w.manager().sync_account_to_addr_index(tx, 0, index, 0)
        })
        .expect("sync");
    let tx = w.store().read().expect("read");
    let child = w
        .manager()
        .account_branch_extended_pub_key(&mut &tx, 0, 0)
        .expect("branch")
        .child(index)
        .expect("child");
    let pk: [u8; 33] = child.serialized_pub_key().try_into().expect("33 bytes");
    let addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
        &stdaddr::hash160(&pk),
        w.chain_params(),
    )
    .expect("p2pkh");
    (pk, addr)
}

fn import(w: &Wallet, fill: u8) -> (Wif, Address) {
    let wif = Wif::new(
        &[fill; 32],
        w.chain_params().private_key_id,
        WifType::ECDSA_SECP256K1,
    )
    .expect("wif");
    let addr = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_private_key(tx, &wif)?.address().clone())
        })
        .expect("import");
    (wif, addr)
}

#[test]
fn message_hash_is_blake256_of_two_var_strings() {
    // A message of 253 bytes takes the three-byte varint (0xfd, length).
    let msg = "m".repeat(253);
    let mut pre = vec![23u8];
    pre.extend_from_slice(SIGNED_MESSAGE_MAGIC.as_bytes());
    pre.extend_from_slice(&[0xfd, 253, 0]);
    pre.extend_from_slice(msg.as_bytes());
    assert_eq!(message_hash(&msg), dcroxide_chainhash::hash_b(&pre));
}

#[test]
fn sign_hashes_normalizes_every_length_and_verifies() {
    let w = unlocked(dcroxide_chaincfg::simnet_params());
    let (pk, addr) = derived(&w, 0);
    let long: Vec<u8> = (0u8..64).collect();
    let hashes: Vec<Vec<u8>> = vec![
        vec![],
        vec![1],
        vec![0xff; 31],
        vec![0x5a; 32],
        long.clone(),
        long[..32].to_vec(),
    ];
    let (sigs, pub_key) = w.sign_hashes(&hashes, &addr).expect("sign");
    assert_eq!(pub_key, pk.to_vec());
    assert_eq!(sigs.len(), hashes.len());
    let public = PublicKey::parse(&pk).expect("key");
    for (h, s) in hashes.iter().zip(&sigs) {
        let sig = ecdsa::parse_der_signature(s).expect("DER");
        assert!(sig.verify(&normalize_hash(h), &public), "{h:02x?}");
    }
    // A 64-byte hash signs its first 32 bytes.
    assert_eq!(sigs[4], sigs[5]);
    // With no hash: no signature, the key still read.
    let (none, pub_key) = w.sign_hashes(&[], &addr).expect("empty");
    assert!(none.is_empty());
    assert_eq!(pub_key, pk.to_vec());
}

#[test]
fn sign_message_verifies_on_four_networks() {
    for params in networks() {
        let w = unlocked(params.clone());
        let (_, addr) = derived(&w, 1);
        let (_, other) = derived(&w, 2);
        for msg in ["", "hello", "\u{e9}\u{4e2d}"] {
            let sig = w.sign_message(msg, &addr).expect("sign");
            assert_eq!(sig.len(), 65);
            assert!(
                (31..=34).contains(&sig[0]),
                "compressed recovery code {}",
                sig[0]
            );
            assert!(verify_message(msg, &addr, &sig, &params).unwrap());
            assert!(!verify_message("other", &addr, &sig, &params).unwrap());
            assert!(!verify_message(msg, &other, &sig, &params).unwrap());
            // Marked uncompressed, the key hashes to another address.
            let mut un = sig.clone();
            un[0] -= 4;
            assert!(!verify_message(msg, &addr, &un, &params).unwrap());
        }
        // The same key's pay-to-pubkey address never verifies (spec 06
        // Q22): the comparison is of address strings.
        let (pk, _) = derived(&w, 1);
        let p2pk = stdaddr::new_address_pub_key_ecdsa_secp256k1_v0_raw(&pk, &params).unwrap();
        let sig = w.sign_message("hello", &addr).unwrap();
        assert!(!verify_message("hello", &p2pk, &sig, &params).unwrap());
    }
}

#[test]
fn verify_message_reports_dcrds_recover_compact_texts() {
    let params = dcroxide_chaincfg::simnet_params();
    let w = unlocked(params.clone());
    let (_, addr) = derived(&w, 0);
    let good = w.sign_message("hello", &addr).unwrap();
    let with = |code: u8, r: &[u8], s: &[u8]| {
        let mut v = vec![code];
        v.extend_from_slice(r);
        v.extend_from_slice(s);
        v
    };
    let (r, s) = (&good[1..33], &good[33..65]);
    let n: Vec<u8> =
        purse_testutil::unhex("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141");
    let mut five = [0u8; 32];
    five[31] = 5;
    let mut p_minus_n = [0u8; 32];
    p_minus_n[15..].copy_from_slice(&purse_testutil::unhex("014551231950b75fc4402da1722fc9baee"));
    let cases: Vec<(Vec<u8>, String)> = vec![
        (
            good[..64].to_vec(),
            "malformed signature: wrong size: 64 != 65".into(),
        ),
        (
            Vec::new(),
            "malformed signature: wrong size: 0 != 65".into(),
        ),
        (
            with(26, r, s),
            "invalid signature: public key recovery code 26 is not in the valid range [27, 34]"
                .into(),
        ),
        (
            with(35, r, s),
            "invalid signature: public key recovery code 35 is not in the valid range [27, 34]"
                .into(),
        ),
        (with(31, &[0; 32], s), "invalid signature: R is 0".into()),
        (
            with(31, &n, s),
            "invalid signature: R >= group order".into(),
        ),
        (with(31, r, &[0; 32]), "invalid signature: S is 0".into()),
        (
            with(31, r, &n),
            "invalid signature: S >= group order".into(),
        ),
        (
            with(29, &p_minus_n, s),
            "invalid signature: signature R + N >= P".into(),
        ),
        (
            with(31, &five, s),
            "invalid signature: not for a valid curve point".into(),
        ),
    ];
    for (sig, text) in cases {
        let err = verify_message("hello", &addr, &sig, &params).unwrap_err();
        assert_eq!(render(&err), format!("wallet.VerifyMessage: {text}"));
        assert_eq!(
            err.as_kind(),
            None,
            "no kind, as Go's errors.E of a foreign error"
        );
    }
    // dcroxide's one kind for both of dcrd's point failures: the text
    // follows the x coordinate.
    assert_eq!(
        recover_compact_error_text(ecdsa::Error::PointNotOnCurve, &with(31, r, s)),
        "invalid signature: recovered pubkey is the point at infinity"
    );
}

/// The compact signature of `msg` whose recovered key is the point at
/// infinity: with R = e*G for the message hash e, r = R.x, s = 1 and the
/// recovery code of R's y parity (compressed), dcrd's `RecoverCompact`
/// computes Q = r^-1 * (s*R - e*G), the point at infinity. Every check
/// before it passes (r and s in [1, N), R on the curve), so any message
/// reaches dcrd's ninth text.
fn infinity_signature(msg: &str) -> Vec<u8> {
    let e = PrivateKey::from_bytes(&message_hash(msg)).expect("hash in [1, N)");
    let point = e.public_key().serialize_compressed();
    let mut sig = vec![27 + 4 + u8::from(point[0] == 0x03)];
    sig.extend_from_slice(&point[1..]);
    sig.extend_from_slice(&[0; 31]);
    sig.push(1);
    sig
}

#[test]
fn a_signature_built_from_the_message_hash_recovers_the_point_at_infinity() {
    // The signing scripts verify this signature of "point at infinity"
    // against Go on every network (`crates/purse-udb/tests/data/signscripts`).
    let sig = infinity_signature("point at infinity");
    assert_eq!(
        purse_testutil::hex(&sig),
        "20c7c87eecab9b6b4e33442bac42bc355e41911570f9b6c797c1425a358e2b7b38\
         0000000000000000000000000000000000000000000000000000000000000001"
    );
    for params in networks() {
        let w = unlocked(params.clone());
        let (_, addr) = derived(&w, 0);
        for msg in ["point at infinity", "", "hello"] {
            let err = verify_message(msg, &addr, &infinity_signature(msg), &params).unwrap_err();
            assert_eq!(
                render(&err),
                "wallet.VerifyMessage: invalid signature: recovered pubkey is the point at infinity",
                "{msg:?}"
            );
            assert_eq!(err.as_kind(), None);
        }
    }
}

#[test]
fn locked_imported_script_and_unknown_addresses() {
    let params = dcroxide_chaincfg::simnet_params();
    let w = unlocked(params.clone());
    let (_, addr) = derived(&w, 0);
    let (wif, imported) = import(&w, 9);
    let script = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_script(tx, &[0x51])?.address().clone())
        })
        .unwrap();
    // Unlocked, the imported key signs and its signature verifies.
    let sig = w.sign_message("x", &imported).unwrap();
    assert!(verify_message("x", &imported, &sig, &params).unwrap());
    let (_, pk) = w.sign_hashes(&[vec![1; 32]], &imported).unwrap();
    assert_eq!(pk, wif.pub_key());

    let err = w.sign_hashes(&[vec![1; 32]], &script).unwrap_err();
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        render(&err),
        "invalid operation: no private key for P2SH address"
    );
    let err = w.sign_message("x", &script).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.SignMessage: invalid operation: no private key for P2SH address"
    );
    let unknown = {
        let k = PrivateKey::from_bytes(&[3; 32]).unwrap();
        let pk = k.public_key().serialize_compressed();
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(&pk), &params)
            .unwrap()
    };
    let err = w.sign_hashes(&[], &unknown).unwrap_err();
    assert!(err.is_kind(Kind::NotExist), "{}", render(&err));
    assert!(render(&err).starts_with("item does not exist: no address with id "));

    // Locked: a derived key is Locked, an imported key Crypto (QK-0040).
    w.lock();
    let err = w.sign_hashes(&[vec![1; 32]], &addr).unwrap_err();
    assert!(err.is_kind(Kind::Locked));
    assert_eq!(render(&err), "wallet locked: default");
    let err = w.sign_message("x", &addr).unwrap_err();
    assert_eq!(render(&err), "wallet.SignMessage: wallet locked: default");
    let err = w.sign_hashes(&[], &imported).unwrap_err();
    assert!(err.is_kind(Kind::Crypto), "{}", render(&err));
    assert!(render(&err).starts_with("encryption/decryption error: decrypt imported privkey: "));
    let err = w.sign_message("x", &imported).unwrap_err();
    assert!(err.is_kind(Kind::Crypto));
    // Verification needs no key.
    assert!(verify_message("x", &imported, &sig, &params).unwrap());
}

#[test]
fn watching_only_wallet_cannot_sign_messages() {
    let params = dcroxide_chaincfg::simnet_params();
    let full = unlocked(params.clone());
    let (_, addr) = derived(&full, 0);
    let sig = full.sign_message("hi", &addr).unwrap();
    let xpub = {
        let tx = full.store().read().unwrap();
        full.manager()
            .account_extended_pub_key(&mut &tx, 0)
            .unwrap()
            .string()
            .to_string()
    };
    let store = memory_store();
    purse_wallet::create_watch_only(
        &store,
        &params,
        xpub.as_bytes(),
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let w = Wallet::open(
        Arc::new(store),
        params.clone(),
        PUB_PASS,
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap();
    assert_eq!(derived(&w, 0).1, addr);
    let err = w.sign_message("hi", &addr).unwrap_err();
    assert!(err.is_kind(Kind::Locked), "{}", render(&err));
    assert_eq!(render(&err), "wallet.SignMessage: wallet locked: default");
    let err = w.sign_hashes(&[], &addr).unwrap_err();
    assert_eq!(render(&err), "wallet locked: default");
    assert!(verify_message("hi", &addr, &sig, &params).unwrap());
}

#[test]
fn message_signing_draws_nothing() {
    let params = dcroxide_chaincfg::simnet_params();
    let store = memory_store();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&SEED),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .unwrap();
    let rng = support::Seeded::new(11);
    let w = Wallet::open(
        Arc::new(store),
        params.clone(),
        PUB_PASS,
        basic_config(),
        Box::new(rng.clone()),
        Limits::DEFAULT,
    )
    .unwrap();
    w.unlock(PRIV_PASS, None).unwrap();
    let (_, addr) = derived(&w, 0);
    let before = rng.drawn();
    let sig = w.sign_message("m", &addr).unwrap();
    assert_eq!(w.sign_message("m", &addr).unwrap(), sig, "deterministic");
    w.sign_hashes(&[vec![7; 32], vec![]], &addr).unwrap();
    verify_message("m", &addr, &sig, &params).unwrap();
    assert_eq!(rng.drawn(), before);
}

fn cases() -> usize {
    std::env::var("PURSE_WALLET_SIGN_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

/// Random messages signed by random derived and imported keys verify for
/// the signing address and fail for another address; random hashes of
/// any length signed by `SignHashes` verify over their normalized form.
#[test]
fn every_message_signature_verifies_for_its_address_only() {
    let mut rng = SplitMix64::from_env("purse-wallet-message-every-signature");
    for params in networks() {
        let w = unlocked(params.clone());
        let mut addrs = Vec::new();
        for i in 0..3 {
            addrs.push(derived(&w, i).1);
        }
        for i in 0..2u8 {
            addrs.push(import(&w, 0x30 + i).1);
        }
        for _ in 0..(8 * cases()) {
            let len = usize::try_from(rng.next_u64() % 300).unwrap();
            let msg: String = (0..len)
                .map(|_| char::from(b' ' + u8::try_from(rng.next_u64() % 95).unwrap()))
                .collect();
            let a = usize::try_from(rng.next_u64() % 5).unwrap();
            let b = (a + 1 + usize::try_from(rng.next_u64() % 4).unwrap()) % 5;
            let sig = w.sign_message(&msg, &addrs[a]).unwrap();
            assert!(verify_message(&msg, &addrs[a], &sig, &params).unwrap());
            assert!(!verify_message(&msg, &addrs[b], &sig, &params).unwrap());
            let hlen = usize::try_from(rng.next_u64() % 70).unwrap();
            let hash: Vec<u8> = (0..hlen).map(|_| rng.next_u64().to_le_bytes()[0]).collect();
            let (sigs, pk) = w
                .sign_hashes(std::slice::from_ref(&hash), &addrs[a])
                .unwrap();
            let public = PublicKey::parse(&pk).unwrap();
            let s = ecdsa::parse_der_signature(&sigs[0]).unwrap();
            assert!(s.verify(&normalize_hash(&hash), &public));
        }
    }
}
