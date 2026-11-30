// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Transaction signing against dcrwallet's behaviour as the pinned source
//! and spec 08 §5.5, §5.6 and §8 give it: `SignTransaction` over outputs
//! the store holds or the caller supplies (P2PKH, P2PK, P2SH multisig,
//! every hash type, the supplied key and script maps, the locked,
//! imported-key and watching-only cases, spec 08 Q7's asymmetries, the
//! redacted WIF values of QK-0201 and the error of QK-0493),
//! `CreateSignature` (spec 08 §13 item 11's two outcomes), the secrets
//! sources, `signP2PKHMsgTx` (QK-0266) and `validateMsgTx`, on all four
//! networks where the network matters; and a property test that every
//! input the wallet signs verifies in dcroxide's script engine.
//!
//! Expected texts are Go's, rendered with the daemon's separator `:: `,
//! from the pinned source and the specs; this file does not run Go. The
//! oracle runner's signing operations compare them with Go's.
//!
//! `PURSE_WALLET_SIGN_CASES` (default 1) multiplies the property test's
//! random instances; `PURSE_TEST_SEED` varies or reproduces them.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts and indexes"
)]

mod support;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_txscript::stdscript;
use dcroxide_txscript::{
    Engine, SIG_HASH_ALL, SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_NONE, SIG_HASH_SINGLE, ScriptError,
    SigHashType,
};
use dcroxide_wire::{MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::wif::{SignatureType as WifType, Wif};
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind, Op};
use purse_snacl::{Limits, OsRandom};
use purse_testutil::SplitMix64;
use purse_txauthor::{SecretsSource as _, add_all_input_scripts};
use purse_udb::txstore::TxRecord;
use purse_wallet::{
    PREV_OUTPUT_OUT_OF_RANGE, PrevScripts, REDACTED, SANITY_VERIFY_FLAGS, SignatureError, Wallet,
    outpoint_key, validate_msg_tx, validate_tx_input,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store, test_wallet};

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

const SEED: [u8; 32] = [0x5a; 32];

fn networks() -> [Params; 4] {
    [
        dcroxide_chaincfg::mainnet_params(),
        dcroxide_chaincfg::testnet3_params(),
        dcroxide_chaincfg::simnet_params(),
        dcroxide_chaincfg::regnet_params(),
    ]
}

/// Every hash type `SignTransaction` is asked for by dcrwallet's callers
/// (`ALL`, `NONE`, `SINGLE`, each with and without `ANYONECANPAY`).
const HASH_TYPES: [SigHashType; 6] = [
    SIG_HASH_ALL,
    SIG_HASH_NONE,
    SIG_HASH_SINGLE,
    SigHashType(SIG_HASH_ALL.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
    SigHashType(SIG_HASH_NONE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
    SigHashType(SIG_HASH_SINGLE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
];

/// A wallet from [`SEED`] on `params`, unlocked.
fn unlocked(params: Params) -> Wallet {
    let w = test_wallet(params, basic_config(), Some(&SEED));
    w.unlock(PRIV_PASS, None).expect("unlock");
    w
}

/// One simnet wallet shared by the tests that do not lock it or change
/// what it holds in ways another test sees.
fn shared_simnet() -> &'static Wallet {
    static W: OnceLock<Wallet> = OnceLock::new();
    W.get_or_init(|| unlocked(dcroxide_chaincfg::simnet_params()))
}

/// The compressed public key of account 0's external address `index`,
/// recorded in the address manager.
fn wallet_pub_key(w: &Wallet, index: u32) -> [u8; 33] {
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
    child.serialized_pub_key().try_into().expect("33 bytes")
}

fn p2pkh(w: &Wallet, index: u32) -> Address {
    let pk = wallet_pub_key(w, index);
    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(&pk), w.chain_params())
        .expect("p2pkh")
}

fn script_of(addr: &Address) -> Vec<u8> {
    addr.payment_script().1
}

/// A key the wallet does not hold, as a WIF on `params`.
fn foreign_wif(params: &Params, fill: u8) -> Wif {
    Wif::new(&[fill; 32], params.private_key_id, WifType::ECDSA_SECP256K1).expect("wif")
}

fn foreign_pub_key(params: &Params, fill: u8) -> [u8; 33] {
    foreign_wif(params, fill)
        .pub_key()
        .try_into()
        .expect("33 bytes")
}

/// Records, unmined, a transaction paying `value` to each script, and
/// returns its hash.
fn fund(w: &Wallet, scripts: &[Vec<u8>], salt: u32) -> Hash {
    let mut msg = MsgTx::default();
    msg.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0xee; 32]),
            index: salt,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 0,
        block_height: 0,
        block_index: 0,
        signature_script: vec![0x51],
    });
    for script in scripts {
        msg.tx_out.push(TxOut {
            value: 100_000_000,
            version: 0,
            pk_script: script.clone(),
        });
    }
    let hash = msg.tx_hash();
    let rec = TxRecord::from_msg_tx(msg, 1_700_000_000).expect("record");
    w.store()
        .update(|tx| -> Result<(), AnyError> { w.tx_store().insert_mem_pool_tx(tx, &rec) })
        .expect("insert");
    hash
}

/// A transaction spending each outpoint, with `n_out` outputs.
fn spend(outpoints: &[OutPoint], n_out: usize) -> MsgTx {
    let mut tx = MsgTx::default();
    for op in outpoints {
        tx.tx_in.push(TxIn {
            previous_out_point: *op,
            sequence: u32::MAX,
            value_in: 100_000_000,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        });
    }
    for k in 0..n_out {
        tx.tx_out.push(TxOut {
            value: 1_000_000 + i64::try_from(k).unwrap(),
            version: 0,
            pk_script: vec![
                0x76, 0xa9, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x88,
                0xac,
            ],
        });
    }
    tx
}

fn outpoint(hash: Hash, index: u32) -> OutPoint {
    OutPoint {
        hash,
        index,
        tree: 0,
    }
}

fn verify(tx: &MsgTx, i: usize, prev: &[u8]) -> Result<(), ScriptError> {
    Engine::new(prev, tx, i, SANITY_VERIFY_FLAGS, 0)?.execute()
}

fn no_keys() -> BTreeMap<String, Wif> {
    BTreeMap::new()
}

fn no_scripts() -> HashMap<String, Vec<u8>> {
    HashMap::new()
}

fn sign(
    w: &Wallet,
    tx: &mut MsgTx,
    hash_type: SigHashType,
    prev: &PrevScripts,
) -> (Vec<SignatureError>, Result<(), AnyError>) {
    w.sign_transaction(tx, hash_type, prev, &no_keys(), &no_scripts())
}

fn rendered(errs: &[SignatureError]) -> Vec<(u32, String)> {
    errs.iter()
        .map(|e| (e.input_index, render(&e.error)))
        .collect()
}

// ---- SignTransaction: script classes and hash types ----

#[test]
fn p2pkh_from_the_store_signs_with_every_hash_type_on_four_networks() {
    for params in networks() {
        let w = unlocked(params.clone());
        let scripts: Vec<_> = (0..3).map(|i| script_of(&p2pkh(&w, i))).collect();
        let hash = fund(&w, &scripts, 0);
        for hash_type in HASH_TYPES {
            let ops: Vec<_> = (0..3).map(|i| outpoint(hash, i)).collect();
            let mut tx = spend(&ops, 3);
            let (errs, res) = sign(&w, &mut tx, hash_type, &PrevScripts::new());
            assert!(
                errs.is_empty(),
                "{} {hash_type:?}: {:?}",
                params.name,
                rendered(&errs)
            );
            res.unwrap();
            for (i, script) in scripts.iter().enumerate() {
                verify(&tx, i, script).unwrap();
                // The last byte of the signature push is the hash type.
                let sig_len = usize::from(tx.tx_in[i].signature_script[0]);
                assert_eq!(tx.tx_in[i].signature_script[sig_len], hash_type.0);
            }
        }
    }
}

#[test]
fn p2pk_and_supplied_scripts_sign() {
    let w = shared_simnet();
    let pk = wallet_pub_key(w, 40);
    let p2pk = stdaddr::new_address_pub_key_ecdsa_secp256k1_v0(pk, w.chain_params());
    let script = script_of(&p2pk);
    // A previous transaction the store does not hold, its script supplied.
    let op = outpoint(Hash([0x11; 32]), 3);
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&op), script.clone());
    let mut tx = spend(&[op], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &prev);
    assert!(errs.is_empty(), "{:?}", rendered(&errs));
    res.unwrap();
    verify(&tx, 0, &script).unwrap();
    // A P2PK signature script is the signature alone.
    assert_eq!(
        usize::from(tx.tx_in[0].signature_script[0]) + 1,
        tx.tx_in[0].signature_script.len()
    );
}

#[test]
fn supplied_script_keyed_by_tree_too() {
    let w = shared_simnet();
    let script = script_of(&p2pkh(w, 41));
    let op = outpoint(Hash([0x12; 32]), 0);
    let mut prev = PrevScripts::new();
    // Supplied under the stake tree: the regular-tree input does not match
    // it, and the store does not hold the transaction.
    prev.insert((op.hash, op.index, 1), script);
    let mut tx = spend(&[op], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &prev);
    assert!(errs.is_empty());
    assert_eq!(
        render(&res.unwrap_err()),
        format!("wallet.SignTransaction: {op} not found")
    );
}

/// A 2-of-2 multisig of two wallet keys, imported as a script: signed
/// complete from the store and from a supplied script.
#[test]
fn p2sh_multisig_of_wallet_keys_completes() {
    for params in [
        dcroxide_chaincfg::simnet_params(),
        dcroxide_chaincfg::mainnet_params(),
    ] {
        let w = unlocked(params.clone());
        let (a, b) = (wallet_pub_key(&w, 50), wallet_pub_key(&w, 51));
        let redeem = stdscript::multi_sig_script_v0(2, &[&a, &b]).unwrap();
        let p2sh = w
            .store()
            .update(|tx| -> Result<_, AnyError> {
                Ok(w.manager().import_script(tx, &redeem)?.address().clone())
            })
            .unwrap();
        let script = script_of(&p2sh);
        let hash = fund(&w, std::slice::from_ref(&script), 7);
        for supplied in [false, true] {
            let op = outpoint(hash, 0);
            let mut prev = PrevScripts::new();
            if supplied {
                prev.insert(outpoint_key(&op), script.clone());
            }
            let mut tx = spend(&[op], 1);
            let (errs, res) = sign(&w, &mut tx, SIG_HASH_ALL, &prev);
            assert!(errs.is_empty(), "{}: {:?}", params.name, rendered(&errs));
            res.unwrap();
            verify(&tx, 0, &script).unwrap();
        }
    }
}

/// Spec 08 Q7 (QK-0202): a multisig input short of signatures is silent
/// only when its P2SH script was supplied; read from the store, the stack
/// underflow is reported for the input, and it is never fatal.
#[test]
fn partial_multisig_is_silent_only_when_its_script_was_supplied() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let a = wallet_pub_key(w, 60);
    let f = foreign_pub_key(&params, 3);
    let redeem = stdscript::multi_sig_script_v0(2, &[&a, &f]).unwrap();
    let p2sh = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_script(tx, &redeem)?.address().clone())
        })
        .unwrap();
    let script = script_of(&p2sh);
    let hash = fund(w, std::slice::from_ref(&script), 8);
    let op = outpoint(hash, 0);

    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&op), script.clone());
    let mut tx = spend(&[op], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &prev);
    assert!(errs.is_empty(), "{:?}", rendered(&errs));
    res.unwrap();
    // One signature, then the redeem script.
    assert!(!tx.tx_in[0].signature_script.is_empty());

    let mut tx = spend(&[op], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    res.unwrap();
    assert_eq!(errs.len(), 1);
    assert_eq!(errs[0].input_index, 0);
    let underflow = verify(&tx, 0, &script).unwrap_err();
    assert_eq!(
        underflow.kind,
        dcroxide_txscript::ErrorKind::InvalidStackOperation
    );
    assert_eq!(
        render(&errs[0].error),
        format!("wallet.SignTransaction: {}", underflow.description)
    );
}

#[test]
fn sighash_single_without_an_output_is_checked_but_not_signed() {
    let w = shared_simnet();
    let scripts: Vec<_> = (70..72).map(|i| script_of(&p2pkh(w, i))).collect();
    let hash = fund(w, &scripts, 9);
    for hash_type in [
        SIG_HASH_SINGLE,
        SigHashType(SIG_HASH_SINGLE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0),
    ] {
        let mut tx = spend(&[outpoint(hash, 0), outpoint(hash, 1)], 1);
        let (errs, res) = sign(w, &mut tx, hash_type, &PrevScripts::new());
        // Input 1 has no output: left unsigned; the engine's stack
        // underflow on its empty script is reported but not fatal.
        res.unwrap();
        assert!(tx.tx_in[1].signature_script.is_empty());
        verify(&tx, 0, &scripts[0]).unwrap();
        let underflow = verify(&tx, 1, &scripts[1]).unwrap_err();
        assert_eq!(
            rendered(&errs),
            vec![(
                1,
                format!("wallet.SignTransaction: {}", underflow.description)
            )]
        );
    }
}

/// Spec 08 Q7 (QK-0202): an engine failure other than a stack underflow is
/// reported for its input and is also the fatal error, the last one.
#[test]
fn other_engine_failures_are_also_fatal_the_last_one_kept() {
    let w = shared_simnet();
    let scripts: Vec<_> = (80..83).map(|i| script_of(&p2pkh(w, i))).collect();
    let hash = fund(w, &scripts, 10);
    let mut tx = spend(
        &[outpoint(hash, 0), outpoint(hash, 1), outpoint(hash, 2)],
        1,
    );
    // Inputs 1 and 2 are not signed under SigHashSingle (no output); each
    // carries a script that pushes a wrong key hash's preimage, so that
    // OP_EQUALVERIFY fails.
    tx.tx_in[1].signature_script = vec![0x01, 0x01];
    tx.tx_in[2].signature_script = vec![0x01, 0x02];
    let (errs, res) = sign(w, &mut tx, SIG_HASH_SINGLE, &PrevScripts::new());
    let e1 = verify(&tx, 1, &scripts[1]).unwrap_err();
    let e2 = verify(&tx, 2, &scripts[2]).unwrap_err();
    assert_ne!(e1.kind, dcroxide_txscript::ErrorKind::InvalidStackOperation);
    assert_eq!(
        rendered(&errs),
        vec![
            (1, format!("wallet.SignTransaction: {}", e1.description)),
            (2, format!("wallet.SignTransaction: {}", e2.description)),
        ]
    );
    assert_eq!(
        render(&res.unwrap_err()),
        format!("wallet.SignTransaction: {}", e2.description)
    );
}

/// Spec 08 Q7 (QK-0202): a stack underflow is never the fatal error
/// (`wallet/wallet.go:4877-4900` sets `errEval` only for other failures).
/// Over a supplied script that is not pay-to-script-hash (`OP_DROP`) it is
/// recorded for its input, and coming after another engine failure it
/// leaves that failure fatal.
#[test]
fn a_stack_underflow_is_never_fatal() {
    let w = shared_simnet();
    let scripts: Vec<_> = (84..86).map(|i| script_of(&p2pkh(w, i))).collect();
    let hash = fund(w, &scripts, 17);
    let supplied = outpoint(Hash([0x43; 32]), 0);
    let drop_script = vec![0x75];
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&supplied), drop_script.clone());

    // Alone: recorded, not fatal.
    let mut tx = spend(&[outpoint(hash, 0), supplied], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_SINGLE, &prev);
    res.unwrap();
    let underflow = verify(&tx, 1, &drop_script).unwrap_err();
    assert_eq!(
        underflow.kind,
        dcroxide_txscript::ErrorKind::InvalidStackOperation
    );
    let underflow_text = format!("wallet.SignTransaction: {}", underflow.description);
    assert_eq!(rendered(&errs), vec![(1, underflow_text.clone())]);

    // After an engine failure that is not an underflow: both recorded, and
    // the earlier one is the fatal error.
    let mut tx = spend(&[outpoint(hash, 0), outpoint(hash, 1), supplied], 1);
    tx.tx_in[1].signature_script = vec![0x01, 0x01];
    let (errs, res) = sign(w, &mut tx, SIG_HASH_SINGLE, &prev);
    let e1 = verify(&tx, 1, &scripts[1]).unwrap_err();
    assert_ne!(e1.kind, dcroxide_txscript::ErrorKind::InvalidStackOperation);
    let e1_text = format!("wallet.SignTransaction: {}", e1.description);
    assert_eq!(
        rendered(&errs),
        vec![(1, e1_text.clone()), (2, underflow_text)]
    );
    assert_eq!(render(&res.unwrap_err()), e1_text);
}

// ---- SignTransaction: missing outputs and keys ----

#[test]
fn missing_previous_transaction_is_fatal_and_keeps_earlier_failures() {
    let w = shared_simnet();
    let good = script_of(&p2pkh(w, 90));
    let hash = fund(w, std::slice::from_ref(&good), 11);
    let unknown = outpoint(Hash([0x77; 32]), 2);
    // Input 0 signs; input 1's supplied script is nulldata, which does
    // not sign; input 2's transaction is unknown.
    let nulldata_op = outpoint(Hash([0x78; 32]), 0);
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&nulldata_op), vec![0x6a, 0x02, 0xab, 0xcd]);
    let mut tx = spend(
        &[outpoint(hash, 0), nulldata_op, unknown, outpoint(hash, 0)],
        4,
    );
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &prev);
    assert_eq!(
        rendered(&errs),
        vec![(
            1,
            "wallet.SignTransaction: can't sign NULLDATA transactions".to_string()
        )]
    );
    assert_eq!(
        render(&res.unwrap_err()),
        format!("wallet.SignTransaction: {unknown} not found")
    );
    // Input 0 was signed; input 3, after the fatal one, was not.
    verify(&tx, 0, &good).unwrap();
    assert!(tx.tx_in[3].signature_script.is_empty());
}

/// QK-0493: an index past the previous transaction's outputs, where Go
/// panics, is a fatal error with Go's kind for a missing transaction
/// (none) and dcr-purse's text.
#[test]
fn previous_output_index_past_the_outputs_is_an_error_not_a_panic() {
    let w = shared_simnet();
    let hash = fund(w, &[script_of(&p2pkh(w, 91))], 12);
    let op = outpoint(hash, 1);
    let mut tx = spend(&[op], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    assert!(errs.is_empty());
    let err = res.unwrap_err();
    assert_eq!(
        render(&err),
        format!("wallet.SignTransaction: {op} {PREV_OUTPUT_OUT_OF_RANGE} 1 outputs")
    );
    assert_eq!(err.as_kind(), None);
}

#[test]
fn address_the_wallet_does_not_hold() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let pk = foreign_pub_key(&params, 4);
    let addr =
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(&pk), &params)
            .unwrap();
    let hash = fund(w, &[script_of(&addr)], 13);
    let mut tx = spend(&[outpoint(hash, 0)], 1);
    let (errs, res) = sign(w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    res.unwrap();
    assert_eq!(errs.len(), 1);
    assert!(
        errs[0].error.is_kind(Kind::NotExist),
        "{}",
        render(&errs[0].error)
    );
    assert_eq!(
        render(&errs[0].error),
        format!(
            "wallet.SignTransaction: item does not exist: no address with id {}",
            purse_testutil::hex(&stdaddr::hash160(&pk))
        )
    );
}

#[test]
fn locked_wallet_and_imported_keys() {
    let params = dcroxide_chaincfg::simnet_params();
    let w = unlocked(params.clone());
    let derived = script_of(&p2pkh(&w, 0));
    let wif = foreign_wif(&params, 5);
    let imported = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_private_key(tx, &wif)?.address().clone())
        })
        .unwrap();
    let imported_script = script_of(&imported);
    let hash = fund(&w, &[derived.clone(), imported_script.clone()], 14);
    let ops = [outpoint(hash, 0), outpoint(hash, 1)];

    // Unlocked, the imported key signs.
    let mut tx = spend(&ops, 2);
    let (errs, res) = sign(&w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    assert!(errs.is_empty(), "{:?}", rendered(&errs));
    res.unwrap();
    verify(&tx, 1, &imported_script).unwrap();

    // Locked: the derived key is Locked; the imported key is Crypto
    // (QK-0040, as in Go).
    w.lock();
    let mut tx = spend(&ops, 2);
    let (errs, res) = sign(&w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    res.unwrap();
    assert_eq!(errs.len(), 2);
    assert!(
        errs[0].error.is_kind(Kind::Locked),
        "{}",
        render(&errs[0].error)
    );
    assert_eq!(
        render(&errs[0].error),
        "wallet.SignTransaction: wallet locked: default"
    );
    assert!(
        errs[1].error.is_kind(Kind::Crypto),
        "{}",
        render(&errs[1].error)
    );
    assert!(
        render(&errs[1].error).starts_with(
            "wallet.SignTransaction: encryption/decryption error: decrypt imported privkey: "
        ),
        "{}",
        render(&errs[1].error)
    );
    assert!(tx.tx_in.iter().all(|i| i.signature_script.is_empty()));

    // CreateSignature reports the same.
    let err = w
        .create_signature(&tx, 0, &imported, SIG_HASH_ALL, &imported_script)
        .unwrap_err();
    assert!(err.is_kind(Kind::Crypto));
    assert!(render(&err).starts_with("wallet.CreateSignature: encryption/decryption error: "));
}

#[test]
fn watching_only_wallet_cannot_sign() {
    let params = dcroxide_chaincfg::simnet_params();
    let full = unlocked(params.clone());
    let script = script_of(&p2pkh(&full, 0));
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
        params,
        PUB_PASS,
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .unwrap();
    assert_eq!(p2pkh(&w, 0), p2pkh(&full, 0));
    let hash = fund(&w, std::slice::from_ref(&script), 15);
    let mut tx = spend(&[outpoint(hash, 0)], 1);
    let (errs, res) = sign(&w, &mut tx, SIG_HASH_ALL, &PrevScripts::new());
    res.unwrap();
    assert_eq!(errs.len(), 1);
    let text = render(&errs[0].error);
    // A derived address of a watching-only wallet: the account's private
    // key is never loaded, so the derivation reports the account locked
    // (`deriveKeyFromPath`, QK-0030), not WatchingOnly.
    assert!(errs[0].error.is_kind(Kind::Locked), "{text}");
    assert_eq!(text, "wallet.SignTransaction: wallet locked: default");
    let addr = p2pkh(&w, 0);
    let err = w
        .create_signature(&tx, 0, &addr, SIG_HASH_ALL, &script)
        .unwrap_err();
    assert_eq!(
        render(&err).strip_prefix("wallet.CreateSignature: "),
        text.strip_prefix("wallet.SignTransaction: ")
    );
}

// ---- SignTransaction: supplied keys and scripts ----

#[test]
fn supplied_wif_keys_sign_and_the_missing_key_error_redacts_them() {
    for params in networks() {
        // Signing with supplied keys reads nothing of the wallet's keys, so
        // a locked wallet is enough.
        let w = test_wallet(params.clone(), basic_config(), Some(&SEED));
        let (wa, wb) = (foreign_wif(&params, 6), foreign_wif(&params, 7));
        let addr_of = |wif: &Wif| {
            stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
                &stdaddr::hash160(wif.pub_key()),
                &params,
            )
            .unwrap()
        };
        let (aa, ab) = (addr_of(&wa), addr_of(&wb));
        let ops = [outpoint(Hash([0x21; 32]), 0), outpoint(Hash([0x22; 32]), 0)];
        let mut prev = PrevScripts::new();
        prev.insert(outpoint_key(&ops[0]), script_of(&aa));
        prev.insert(outpoint_key(&ops[1]), script_of(&ab));

        let mut keys = BTreeMap::new();
        keys.insert(aa.encode(), wa.clone());
        keys.insert(ab.encode(), wb.clone());
        let mut tx = spend(&ops, 2);
        let (errs, res) = w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &keys, &no_scripts());
        assert!(errs.is_empty(), "{}: {:?}", params.name, rendered(&errs));
        res.unwrap();
        verify(&tx, 0, &script_of(&aa)).unwrap();
        verify(&tx, 1, &script_of(&ab)).unwrap();

        // Only B's key supplied: A's input fails; Go's text prints the map
        // with every WIF (QK-0201); here its values are redacted.
        let mut only_b = BTreeMap::new();
        only_b.insert(ab.encode(), wb.clone());
        let mut tx = spend(&ops, 2);
        let (errs, res) = w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &only_b, &no_scripts());
        res.unwrap();
        let want = format!(
            "wallet.SignTransaction: no key for address (needed: {aa}, have map[{ab}:{REDACTED}])"
        );
        assert_eq!(rendered(&errs), vec![(0, want)]);
        // Go's text would hold the WIF string.
        let go_text = format!(
            "wallet.SignTransaction: no key for address (needed: {aa}, have map[{ab}:{}])",
            wb.string().as_str()
        );
        assert_ne!(render(&errs[0].error), go_text);
        assert!(!render(&errs[0].error).contains(wb.string().as_str()));
        verify(&tx, 1, &script_of(&ab)).unwrap();

        // A key map of another network: the addresses do not match the
        // wallet's encoding of the previous scripts' addresses.
        let other = if params.name == "mainnet" {
            dcroxide_chaincfg::testnet3_params()
        } else {
            dcroxide_chaincfg::mainnet_params()
        };
        let foreign_addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
            &stdaddr::hash160(wa.pub_key()),
            &other,
        )
        .unwrap();
        let mut wrong_net = BTreeMap::new();
        wrong_net.insert(foreign_addr.encode(), foreign_wif(&other, 6));
        let mut tx = spend(&ops[..1], 1);
        let (errs, res) =
            w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &wrong_net, &no_scripts());
        res.unwrap();
        assert_eq!(
            rendered(&errs),
            vec![(
                0,
                format!(
                    "wallet.SignTransaction: no key for address (needed: {aa}, have map[{foreign_addr}:{REDACTED}])"
                )
            )]
        );
    }
}

#[test]
fn redacted_map_lists_every_supplied_address_in_go_order() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let target = foreign_wif(&params, 8);
    let addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
        &stdaddr::hash160(target.pub_key()),
        &params,
    )
    .unwrap();
    let op = outpoint(Hash([0x23; 32]), 0);
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&op), script_of(&addr));
    // Keys that are not addresses at all: the map's keys are strings.
    let mut keys = BTreeMap::new();
    for k in ["b", "a", "Z", "ab"] {
        keys.insert(k.to_string(), target.clone());
    }
    let mut tx = spend(&[op], 1);
    let (errs, _) = w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &keys, &no_scripts());
    assert_eq!(
        rendered(&errs),
        vec![(
            0,
            format!(
                "wallet.SignTransaction: no key for address (needed: {addr}, have map[Z:{REDACTED} a:{REDACTED} ab:{REDACTED} b:{REDACTED}])"
            )
        )]
    );
}

#[test]
fn supplied_keys_use_only_supplied_redeem_scripts() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let (wa, wb) = (foreign_wif(&params, 9), foreign_wif(&params, 10));
    let redeem = stdscript::multi_sig_script_v0(1, &[wa.pub_key(), wb.pub_key()]).unwrap();
    let p2sh = stdaddr::new_address_script_hash_v0(&redeem, &params).unwrap();
    let script = script_of(&p2sh);
    let op = outpoint(Hash([0x24; 32]), 1);
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&op), script.clone());
    // A multisig script's keys are looked up by their pay-to-pubkey
    // addresses.
    let p2pk = |wif: &Wif| {
        stdaddr::new_address_pub_key_ecdsa_secp256k1_v0(wif.pub_key().try_into().unwrap(), &params)
            .encode()
    };
    let mut keys = BTreeMap::new();
    keys.insert(p2pk(&wa), wa.clone());

    let mut tx = spend(&[op], 1);
    let (errs, res) = w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &keys, &no_scripts());
    res.unwrap();
    assert_eq!(
        rendered(&errs),
        vec![(
            0,
            "wallet.SignTransaction: no script for address".to_string()
        )]
    );

    let mut scripts = HashMap::new();
    scripts.insert(p2sh.encode(), redeem.clone());
    let mut tx = spend(&[op], 1);
    let (errs, res) = w.sign_transaction(&mut tx, SIG_HASH_ALL, &prev, &keys, &scripts);
    assert!(errs.is_empty(), "{:?}", rendered(&errs));
    res.unwrap();
    verify(&tx, 0, &script).unwrap();
}

// ---- CreateSignature ----

#[test]
fn create_signature_signs_every_hash_type_on_four_networks() {
    for params in networks() {
        let w = unlocked(params.clone());
        let addr = p2pkh(&w, 3);
        let script = script_of(&addr);
        let pk = wallet_pub_key(&w, 3);
        let tx0 = spend(&[outpoint(Hash([0x31; 32]), 0)], 1);
        for hash_type in HASH_TYPES {
            let (sig, pub_key) = w
                .create_signature(&tx0, 0, &addr, hash_type, &script)
                .unwrap();
            assert_eq!(pub_key, pk);
            assert_eq!(*sig.last().unwrap(), hash_type.0);
            let mut tx = tx0.clone();
            tx.tx_in[0].signature_script = dcroxide_txscript::ScriptBuilder::new()
                .add_data(&sig)
                .add_data(&pub_key)
                .script()
                .unwrap();
            verify(&tx, 0, &script).unwrap();
            // The same signature as SignTransaction makes (RFC 6979).
            let mut prev = PrevScripts::new();
            prev.insert(
                outpoint_key(&tx0.tx_in[0].previous_out_point),
                script.clone(),
            );
            let mut signed = tx0.clone();
            let (errs, res) = sign(&w, &mut signed, hash_type, &prev);
            assert!(errs.is_empty());
            res.unwrap();
            assert_eq!(
                signed.tx_in[0].signature_script,
                tx.tx_in[0].signature_script
            );
        }
    }
}

/// Spec 08 §13 item 11: an index past the inputs signs without
/// `SigHashAnyOneCanPay` (as Go), and is an `Invalid` error with it, where
/// Go panics.
#[test]
fn create_signature_index_past_the_inputs() {
    let w = shared_simnet();
    let addr = p2pkh(w, 4);
    let script = script_of(&addr);
    let tx = spend(&[outpoint(Hash([0x32; 32]), 0)], 3);
    for hash_type in [SIG_HASH_ALL, SIG_HASH_NONE, SIG_HASH_SINGLE] {
        let (sig, _) = w
            .create_signature(&tx, 2, &addr, hash_type, &script)
            .unwrap();
        assert_eq!(*sig.last().unwrap(), hash_type.0);
    }
    let acp = SigHashType(SIG_HASH_ALL.0 | SIG_HASH_ANY_ONE_CAN_PAY.0);
    let err = w.create_signature(&tx, 1, &addr, acp, &script).unwrap_err();
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        render(&err),
        "wallet.CreateSignature: invalid operation: cannot sign input 1 of a transaction with 1 \
         inputs: the input index is out of range"
    );
    // SigHashSingle's own check comes first, as in Go.
    let single_acp = SigHashType(SIG_HASH_SINGLE.0 | SIG_HASH_ANY_ONE_CAN_PAY.0);
    let err = w
        .create_signature(&tx, 5, &addr, single_acp, &script)
        .unwrap_err();
    assert_eq!(err.as_kind(), None);
    assert_eq!(
        render(&err),
        "wallet.CreateSignature: attempt to sign single input at index 5 >= 3 outputs"
    );
}

#[test]
fn create_signature_errors() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let addr = p2pkh(w, 5);
    let tx = spend(&[outpoint(Hash([0x33; 32]), 0)], 1);
    // A script that does not parse.
    let err = w
        .create_signature(&tx, 0, &addr, SIG_HASH_ALL, &[0x4c])
        .unwrap_err();
    assert!(
        render(&err).starts_with("wallet.CreateSignature: "),
        "{}",
        render(&err)
    );
    assert_eq!(err.as_kind(), None);
    // An address the wallet does not hold.
    let pk = foreign_pub_key(&params, 11);
    let foreign =
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(&pk), &params)
            .unwrap();
    let err = w
        .create_signature(&tx, 0, &foreign, SIG_HASH_ALL, &script_of(&foreign))
        .unwrap_err();
    assert!(err.is_kind(Kind::NotExist));
    // A P2SH address the wallet holds.
    let p2sh = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_script(tx, &[0x51])?.address().clone())
        })
        .unwrap();
    let err = w
        .create_signature(&tx, 0, &p2sh, SIG_HASH_ALL, &script_of(&p2sh))
        .unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.CreateSignature: invalid operation: no private key for P2SH address"
    );
}

// ---- the secrets sources ----

#[test]
fn secrets_source_signs_through_txauthor_and_closes() {
    let w = shared_simnet();
    let scripts: Vec<_> = (100..103).map(|i| script_of(&p2pkh(w, i))).collect();
    let hash = fund(w, &scripts, 16);
    let ops: Vec<_> = (0..3).map(|i| outpoint(hash, i)).collect();
    let mut tx = spend(&ops, 1);
    let mut src = w.secrets_source().unwrap();
    assert_eq!(src.chain_params().name, w.chain_params().name);
    add_all_input_scripts(&mut tx, &scripts, &mut src).unwrap();
    src.close().unwrap();
    for (i, s) in scripts.iter().enumerate() {
        verify(&tx, i, s).unwrap();
    }
    validate_msg_tx(&Op::new("wallet.test"), &tx, &scripts).unwrap();
}

#[test]
fn secrets_source_errors_are_the_address_managers() {
    let params = dcroxide_chaincfg::simnet_params();
    let w = test_wallet(params.clone(), basic_config(), Some(&SEED));
    let addr = p2pkh(&w, 0);
    let mut src = w.secrets_source().unwrap();
    let err = src.get_key(&addr).unwrap_err();
    assert!(err.is_kind(Kind::Locked));
    assert_eq!(render(&err), "wallet locked: default");
    let err = src.get_script(&addr).unwrap_err();
    assert_eq!(
        render(&err),
        "invalid operation: redeem script lookup requires P2SH address"
    );
    drop(src);
}

// ---- signP2PKHMsgTx and validateMsgTx ----

#[test]
fn sign_p2pkh_msg_tx_signs_p2pkh_and_skips_others() {
    let w = shared_simnet();
    let params = w.chain_params().clone();
    let s0 = script_of(&p2pkh(w, 110));
    let s2 = script_of(&p2pkh(w, 111));
    let nulldata = vec![0x6a, 0x02, 0xab, 0xcd];
    let outs = vec![
        TxOut {
            value: 1,
            version: 0,
            pk_script: s0.clone(),
        },
        // No address: skipped without an error (QK-0266).
        TxOut {
            value: 1,
            version: 0,
            pk_script: nulldata.clone(),
        },
        TxOut {
            value: 1,
            version: 0,
            pk_script: s2.clone(),
        },
        // A script version the extraction does not know: skipped too.
        TxOut {
            value: 1,
            version: 1,
            pk_script: s0.clone(),
        },
    ];
    let ops: Vec<_> = (0..4).map(|i| outpoint(Hash([0x41; 32]), i)).collect();
    let mut tx = spend(&ops, 1);
    let rtx = w.store().read().unwrap();
    w.sign_p2pkh_msg_tx(&mut tx, &outs, &mut &rtx).unwrap();
    verify(&tx, 0, &s0).unwrap();
    verify(&tx, 2, &s2).unwrap();
    assert!(tx.tx_in[1].signature_script.is_empty());
    assert!(tx.tx_in[3].signature_script.is_empty());

    // The validation then fails at input 1, with kind ScriptFailure.
    let op = Op::new("wallet.test");
    let prev: Vec<_> = outs.iter().map(|o| o.pk_script.clone()).collect();
    let err = validate_msg_tx(&op, &tx, &prev).unwrap_err();
    assert!(err.is_kind(Kind::ScriptFailure), "{}", render(&err));
    let e1 = verify(&tx, 1, &nulldata).unwrap_err();
    assert_eq!(
        render(&err),
        format!(
            "wallet.test: transaction script fails to execute: {}",
            e1.description
        )
    );
    validate_msg_tx(&op, &tx, &prev[..1]).unwrap();

    // A script past the inputs: the engine refuses the index, no kind.
    let mut more = prev.clone();
    more.push(s0.clone());
    let one = spend(&ops[..1], 1);
    let mut signed = one.clone();
    w.sign_p2pkh_msg_tx(&mut signed, &outs[..1], &mut &rtx)
        .unwrap();
    let err = validate_tx_input(&op, &signed, 1, &s0).unwrap_err();
    assert_eq!(err.as_kind(), None);
    assert_eq!(
        render(&err),
        "wallet.test: transaction input index 1 is negative or >= 1"
    );

    // A single address of another type.
    let p2sh = stdaddr::new_address_script_hash_v0(&[0x51], &params).unwrap();
    let mut tx = spend(&ops[..2], 1);
    let outs2 = vec![
        TxOut {
            value: 1,
            version: 0,
            pk_script: s0.clone(),
        },
        TxOut {
            value: 1,
            version: 0,
            pk_script: script_of(&p2sh),
        },
    ];
    let err = w.sign_p2pkh_msg_tx(&mut tx, &outs2, &mut &rtx).unwrap_err();
    assert!(err.is_kind(Kind::Bug));
    assert_eq!(
        render(&err),
        "internal wallet error: previous output address is not P2PKH"
    );
    // Input 0, before the failure, stays signed.
    verify(&tx, 0, &s0).unwrap();

    // Counts that differ.
    let err = w
        .sign_p2pkh_msg_tx(&mut tx, &outs2[..1], &mut &rtx)
        .unwrap_err();
    assert_eq!(
        render(&err),
        "Number of prevOutputs (1) does not match number of tx inputs (2)"
    );
}

/// QK-0682 in `signP2PKHMsgTx` (PARITY.md, `purse-wallet` signing, item
/// (6)): an imported private key of zero is refused with
/// `txscript.SignatureScript: invalid privkey`, kind-less, the inputs
/// before it signed. Go's `signP2PKHMsgTx` passes the key to
/// `sign.SignatureScript` (`wallet/createtx.go:2015-2016`), whose
/// `RawTxInSignature` signs with `ecdsa.Sign` without an error path and
/// whose script carries the point at infinity's encoding, 0x02 and 32 zero
/// bytes, so Go returns nil with the input signed. This test does not run
/// Go: it checks that the key's address is the hash of that encoding and
/// that a signature script of that shape fails the check Go's
/// consolidation and ticket-purchase callers then run (`validateMsgTx`),
/// with kind `ScriptFailure` and `false stack entry at end of script
/// execution`, the engine text the oracle shows for Go's `SignTransaction`
/// over the same key (`a_zero_key_is_refused_where_go_signs`,
/// `crates/purse-udb/tests/wallet_sign.rs`).
#[test]
fn sign_p2pkh_msg_tx_refuses_a_zero_key_where_go_signs() {
    let params = dcroxide_chaincfg::simnet_params();
    let w = unlocked(params.clone());
    let zero = Wif::new(&[0; 32], params.private_key_id, WifType::ECDSA_SECP256K1).unwrap();
    let imported = w
        .store()
        .update(|tx| -> Result<_, AnyError> {
            Ok(w.manager().import_private_key(tx, &zero)?.address().clone())
        })
        .unwrap();
    let mut infinity = [0u8; 33];
    infinity[0] = 0x02;
    let expected =
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(&infinity), &params)
            .unwrap();
    assert_eq!(imported.to_string(), expected.to_string());

    let derived = script_of(&p2pkh(&w, 0));
    let zero_script = script_of(&imported);
    let outs: Vec<_> = [&derived, &zero_script]
        .into_iter()
        .map(|s| TxOut {
            value: 1,
            version: 0,
            pk_script: s.clone(),
        })
        .collect();
    let ops: Vec<_> = (0..2).map(|i| outpoint(Hash([0x42; 32]), i)).collect();
    let mut tx = spend(&ops, 1);
    let rtx = w.store().read().unwrap();
    let err = w.sign_p2pkh_msg_tx(&mut tx, &outs, &mut &rtx).unwrap_err();
    drop(rtx);
    assert_eq!(err.as_kind(), None, "{}", render(&err));
    assert_eq!(render(&err), "txscript.SignatureScript: invalid privkey");
    verify(&tx, 0, &derived).unwrap();
    assert!(tx.tx_in[1].signature_script.is_empty());

    // The shape of Go's script for input 1: a strictly encoded signature
    // with SigHashAll (input 0's; the check fails on the public key before
    // it reads the signature's value), then the point at infinity.
    let own = &tx.tx_in[0].signature_script;
    let sig_len = usize::from(own[0]);
    let mut go_script = own[..=sig_len].to_vec();
    go_script.push(33);
    go_script.extend_from_slice(&infinity);
    tx.tx_in[1].signature_script = go_script;
    let op = Op::new("wallet.test");
    let err = validate_msg_tx(&op, &tx, &[derived, zero_script]).unwrap_err();
    assert!(err.is_kind(Kind::ScriptFailure), "{}", render(&err));
    assert_eq!(
        render(&err),
        "wallet.test: transaction script fails to execute: false stack entry at end of script \
         execution"
    );
}

// ---- the property ----

fn cases() -> usize {
    std::env::var("PURSE_WALLET_SIGN_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1)
}

/// Every input the wallet signs verifies in dcroxide's script engine: a
/// random mix of P2PKH, P2PK and P2SH multisig outputs of the wallet's
/// keys, read from the store or supplied, signed with a random hash type
/// in a transaction with a random number of outputs; an input left
/// unsigned (`SigHashSingle` without an output) is the only one reported.
#[test]
fn every_signed_input_verifies() {
    let w = shared_simnet();
    let mut rng = SplitMix64::from_env("purse-wallet-sign-every-input");
    let mut next_index = 1_000u32;
    let mut salt = 1_000u32;
    for _ in 0..20 * cases() {
        let n_in = 1 + usize::try_from(rng.below(5)).unwrap();
        let n_out = usize::try_from(rng.below(4)).unwrap();
        let mut scripts = Vec::new();
        let mut multisig = Vec::new();
        for _ in 0..n_in {
            let kind = rng.below(4);
            next_index += 3;
            let script = match kind {
                0 => script_of(&p2pkh(w, next_index)),
                1 => script_of(&stdaddr::new_address_pub_key_ecdsa_secp256k1_v0(
                    wallet_pub_key(w, next_index),
                    w.chain_params(),
                )),
                _ => {
                    let keys: Vec<_> = (0..3).map(|k| wallet_pub_key(w, next_index + k)).collect();
                    let refs: Vec<&[u8]> = keys.iter().map(|k| &k[..]).collect();
                    let n = if kind == 2 { 1 } else { 3 };
                    let threshold = 1 + i64::try_from(rng.below(n)).unwrap();
                    let redeem = stdscript::multi_sig_script_v0(
                        threshold,
                        &refs[..usize::try_from(n).unwrap()],
                    )
                    .unwrap();
                    let p2sh = w
                        .store()
                        .update(|tx| -> Result<_, AnyError> {
                            Ok(w.manager().import_script(tx, &redeem)?.address().clone())
                        })
                        .unwrap();
                    script_of(&p2sh)
                }
            };
            multisig.push(kind >= 2);
            scripts.push(script);
        }
        salt += 1;
        let hash = fund(w, &scripts, salt);
        let ops: Vec<_> = (0..n_in)
            .map(|i| outpoint(hash, u32::try_from(i).unwrap()))
            .collect();
        let mut prev = PrevScripts::new();
        for (op, s) in ops.iter().zip(&scripts) {
            if rng.below(2) == 0 {
                prev.insert(outpoint_key(op), s.clone());
            }
        }
        let hash_type = HASH_TYPES[usize::try_from(rng.below(6)).unwrap()];
        let mut tx = spend(&ops, n_out);
        let (errs, res) = sign(w, &mut tx, hash_type, &prev);
        let single = hash_type.0 & SIG_HASH_SINGLE.0 == SIG_HASH_SINGLE.0;
        let mut want_unsigned = Vec::new();
        let mut want_fatal = None;
        for (i, s) in scripts.iter().enumerate() {
            if single && i >= n_out {
                // Left unsigned: a P2PKH or P2PK input fails with a stack
                // underflow, reported only; a P2SH input's empty script
                // has no redeem script, reported and fatal, the last one
                // (spec 08 Q7).
                assert!(tx.tx_in[i].signature_script.is_empty());
                want_unsigned.push(u32::try_from(i).unwrap());
                let err = verify(&tx, i, s).unwrap_err();
                if multisig[i] {
                    assert_eq!(err.kind, dcroxide_txscript::ErrorKind::NotPushOnly);
                    want_fatal = Some(format!("wallet.SignTransaction: {}", err.description));
                } else {
                    assert_eq!(
                        err.kind,
                        dcroxide_txscript::ErrorKind::InvalidStackOperation
                    );
                }
            } else {
                verify(&tx, i, s).unwrap_or_else(|e| {
                    panic!("input {i} of {n_in}, {hash_type:?}, {n_out} outputs: {e}")
                });
            }
        }
        assert_eq!(res.err().map(|e| render(&e)), want_fatal);
        let got: Vec<_> = errs.iter().map(|e| e.input_index).collect();
        assert_eq!(got, want_unsigned, "{hash_type:?}: {:?}", rendered(&errs));
    }
}

/// The first input of a vote, its stakebase, is skipped: neither signed
/// nor looked up (a stakebase's previous transaction exists nowhere) nor
/// checked; its ticket input is signed.
#[test]
fn vote_stakebase_input_is_skipped() {
    let w = shared_simnet();
    let pkh = p2pkh(w, 120);
    let ticket_script = [&[dcroxide_txscript::OP_SSTX][..], &script_of(&pkh)].concat();
    let ticket = OutPoint {
        hash: Hash([0x51; 32]),
        index: 0,
        tree: 1,
    };
    let mut prev = PrevScripts::new();
    prev.insert(outpoint_key(&ticket), ticket_script.clone());
    let mut vote = MsgTx::default();
    vote.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0; 32]),
            index: u32::MAX,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 0,
        block_height: dcroxide_wire::NULL_BLOCK_HEIGHT,
        block_index: dcroxide_wire::NULL_BLOCK_INDEX,
        signature_script: vec![0x00, 0x00],
    });
    vote.tx_in.push(TxIn {
        previous_out_point: ticket,
        sequence: u32::MAX,
        value_in: 0,
        block_height: 0,
        block_index: 0,
        signature_script: Vec::new(),
    });
    let mut block_ref = vec![0x6a, 0x24];
    block_ref.extend_from_slice(&[0x99; 36]);
    let gen_script = [&[dcroxide_txscript::OP_SSGEN][..], &script_of(&pkh)].concat();
    for script in [block_ref, vec![0x6a, 0x02, 0x01, 0x00], gen_script] {
        vote.tx_out.push(TxOut {
            value: 0,
            version: 0,
            pk_script: script,
        });
    }
    assert!(dcroxide_stake::is_ssgen(&vote));
    let (errs, res) = sign(w, &mut vote, SIG_HASH_ALL, &prev);
    assert!(errs.is_empty(), "{:?}", rendered(&errs));
    res.unwrap();
    assert_eq!(vote.tx_in[0].signature_script, vec![0x00, 0x00]);
    verify(&vote, 1, &ticket_script).unwrap();

    // The same transaction with a third input is no vote: its first input
    // is looked up, and its transaction is not found.
    let mut not_vote = vote.clone();
    not_vote.tx_in.push(not_vote.tx_in[1].clone());
    let (_, res) = sign(w, &mut not_vote, SIG_HASH_ALL, &prev);
    assert_eq!(
        render(&res.unwrap_err()),
        format!(
            "wallet.SignTransaction: {} not found",
            not_vote.tx_in[0].previous_out_point
        )
    );
}

/// Signing draws nothing from the wallet's random source: RFC 6979 nonces,
/// as in Go, whose signing paths read no randomness.
#[test]
fn signing_draws_nothing() {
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
    let rng = support::Seeded::new(9);
    let w = Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        basic_config(),
        Box::new(rng.clone()),
        Limits::DEFAULT,
    )
    .unwrap();
    w.unlock(PRIV_PASS, None).unwrap();
    let addr = p2pkh(&w, 0);
    let script = script_of(&addr);
    let hash = fund(&w, std::slice::from_ref(&script), 1);
    let before = rng.drawn();
    let mut tx = spend(&[outpoint(hash, 0)], 1);
    for hash_type in HASH_TYPES {
        let (errs, res) = sign(&w, &mut tx, hash_type, &PrevScripts::new());
        assert!(errs.is_empty());
        res.unwrap();
        w.create_signature(&tx, 0, &addr, hash_type, &script)
            .unwrap();
    }
    let rtx = w.store().read().unwrap();
    w.sign_p2pkh_msg_tx(
        &mut tx,
        &[TxOut {
            value: 1,
            version: 0,
            pk_script: script.clone(),
        }],
        &mut &rtx,
    )
    .unwrap();
    let mut src = w.secrets_source().unwrap();
    add_all_input_scripts(&mut tx, std::slice::from_ref(&script), &mut src).unwrap();
    src.close().unwrap();
    assert_eq!(rng.drawn(), before);
}
