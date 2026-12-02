// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The seed of the dcrd mempool harness (`tools/mempoolgen`): transactions
//! this crate signs, and dcrd's frozen verdicts on them.
//!
//! The harness feeds each case of `tests/data/mempool_cases.txt` (funding
//! transactions with their heights, and the transaction under test) to
//! dcrd's `TxPool` at commit 46e9df48109a and writes dcrd's verdict on each
//! into `tests/data/mempool_verdicts.txt`. It first runs every funding
//! transaction through dcrd's `blockchain.CheckTransaction` and gives the
//! case the verdict `funding-invalid` if one fails, so no verdict judges a
//! spend of an output that could not be created. What "passes mempool
//! acceptance on simnet" means is decided (OQ3 (a), `docs/PARITY.md`,
//! "Mempool acceptance harness"); this file is the plumbing, seeded with
//! signing cases that are not yet the wallet's own transactions.
//!
//! The cases come from the `sign` entries of `txauthor_vectors.txt` whose
//! Go answer has no error. Those transactions spend made-up outpoints, so
//! as they stand no pool can accept them; each is kept as it is (the
//! `asis` case, which dcrd rejects on its own checks before it looks for the
//! inputs) and is also rebuilt so that it can be judged on its merits: each
//! input is pointed at a funding output that pays its previous script
//! (fraud-proof fields set to the output's amount, height and block index
//! 0), and the result is signed again with this crate's
//! `add_all_input_scripts` and the entry's own keys and scripts. A previous
//! script that is not stake-tagged is paid by one regular funding
//! transaction shared by those inputs; a stake-tagged one is paid by a stake
//! transaction of its own, the only kind dcrd lets create it (`Origin`): a
//! ticket for `OP_SSTX` and `OP_SSTXCHANGE`, a vote for `OP_SSGEN`, a
//! revocation for `OP_SSRTX` and a treasury spend for `OP_TGEN`, with the
//! input in the stake tree. `vector` keeps the entry's outputs, and `pay`
//! replaces them with one pay-to-pubkey-hash output, which is standard, so
//! the verdict turns on the inputs. Every eighth eligible entry also gets
//! `pay` at the exact minimum fee (`pay-min`), one atom under it
//! (`pay-low`), at the exact high-fee limit (`pay-max`), one atom over it
//! with allowHighFees false (`pay-high`) and true (`pay-high-allowed`).
//! `pay-treasury` is `pay` with the treasury agenda active, for every fourth
//! eligible entry and for every entry with a previous script that holds an
//! opcode the agenda gives a meaning to (`OP_TADD`, `OP_TSPEND`, `OP_TGEN`).
//! `pay-regular-funding`, for every entry with a stake-tagged previous
//! script, is `pay` with every funding output in the one regular funding
//! transaction: the construction dcrd refuses to create, kept as a control
//! that the harness checks funding transactions.
//!
//! The corpus is the signing differential's, made to reach the signer's
//! edge cases, so most cases are refused for their own scripts: `asis` and
//! `vector` mostly for output scripts that do not parse (dcrd checks every
//! output script of a regular transaction before it looks at any input),
//! the `pay` variants on their inputs: signature scripts that are not
//! push-only, signatures and keys that do not satisfy the previous script,
//! spends of ticket outputs. The verdicts are dcrd's either way.
//!
//! `mempool_cases_are_the_seed` checks the case file is what this file
//! builds, which also pins the signatures; `mempool_cases_sign_as_go` checks
//! that Go's `AddAllInputScripts` signs every rebuilt transaction to the same
//! bytes. `mempool_verdicts_match_the_cases` checks the verdict file belongs
//! to that case file and pins its counts, and
//! `treasury_agenda_changes_these_verdicts` pins the verdicts the treasury
//! agenda changes. `mempool_verdicts_reproduce` (ignored: it needs Go and a
//! dcrd tree at the commit, `PURSE_MEMPOOL_DCRD`) runs
//! `tools/mempoolgen/run.sh` and compares its output with the frozen
//! verdicts byte for byte.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: fee and size arithmetic on small, bounded values"
)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use common::*;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::{
    OP_DATA_33, OP_DATA_64, OP_SSGEN, OP_SSRTX, OP_SSTX, OP_SSTXCHANGE, OP_TADD, OP_TGEN,
    OP_TSPEND, ScriptTokenizer,
};
use dcroxide_wire::{
    MAX_TX_IN_SEQUENCE_NUM, MsgTx, OutPoint, TX_TREE_REGULAR, TX_TREE_STAKE, TxIn, TxOut,
    TxSerializeType,
};
use purse_dcrutil::MAX_AMOUNT;
use purse_testutil::serde_json::{Value, json};
use purse_testutil::{hex, unhex};
use purse_txauthor::add_all_input_scripts;

/// The case file, in `tests/data`.
const CASES_FILE: &str = "mempool_cases.txt";

/// The verdict file, in `tests/data`.
const VERDICTS_FILE: &str = "mempool_verdicts.txt";

/// The chain tip every case runs at.
const TIP_HEIGHT: i64 = 1000;

/// The height of every funding transaction.
const FUNDING_HEIGHT: i64 = 900;

/// The outpoint the regular funding transaction and the tickets name as
/// their input (at index 0, and 1 more than the case input's index); the
/// harness never looks it up.
const FUNDING_PREV: Hash = Hash([0x01; 32]);

/// The hash160 the `pay` cases pay to.
const PAY_HASH160: [u8; 20] = [0x77; 20];

/// The hash160 of the outputs a stake funding transaction needs besides the
/// one a case spends: a ticket's commitment, change or submission.
const FILLER_HASH160: [u8; 20] = [0x55; 20];

/// What each input of a `pay` case contributes to its one output.
const PAY_PER_INPUT: i64 = 100_000_000;

/// The submission amount of a ticket whose change output a case spends.
const TICKET_PRICE: i64 = 200_000_000;

/// The height of the tickets the votes and revocations spend.
const TICKET_HEIGHT: u32 = 800;

/// The compressed public key in a treasury spend's signature script: the
/// secp256k1 generator, a valid point in strict encoding.
const TSPEND_PUBKEY: [u8; 33] = [
    0x02, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce, 0x87, 0x0b,
    0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81, 0x5b, 0x16, 0xf8, 0x17,
    0x98,
];

/// dcrd's minimum relay fee in the harness, atoms/kB, and the factor above
/// it at which allowHighFees matters (mempool.go maxRelayFeeMultiplier).
const MIN_RELAY_FEE: i64 = 10_000;
const MAX_RELAY_FEE_MULTIPLIER: i64 = 10_000;

/// dcrd's calcMinRequiredTxRelayFee for a size and the harness's rate.
fn min_fee(size: i64, rate: i64) -> i64 {
    let fee = size * rate / 1000;
    if fee == 0 && rate > 0 {
        rate
    } else {
        fee.clamp(0, MAX_AMOUNT)
    }
}

/// The ordinary fee: twice the minimum relay rate.
fn normal_fee(size: i64) -> i64 {
    min_fee(size, 2 * MIN_RELAY_FEE)
}

/// The largest fee dcrd accepts with allowHighFees false.
fn max_fee(size: i64) -> i64 {
    min_fee(size * MAX_RELAY_FEE_MULTIPLIER, MIN_RELAY_FEE)
}

/// The most rounds [`funded`] takes to find a signed size that pays the
/// fee it was priced at.
const ROUNDS: u32 = 64;

/// A case's fee for the signed transaction's size.
type Fee = dyn Fn(i64) -> i64;

/// The transaction that creates the output an input spends, chosen by the
/// tag of the input's previous script: dcrd refuses a regular transaction
/// with a stake-tagged output (`ErrRegTxCreateStakeOut`), so each
/// stake-tagged script comes from the one kind of stake transaction that
/// creates it, built to pass `blockchain.CheckTransaction` when the script
/// is well formed. Every stake output is in the stake tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// An output of the case's one regular funding transaction.
    Regular,
    /// Output 0 of a ticket (`OP_SSTX`).
    Ticket,
    /// Output 2 of a ticket, its change (`OP_SSTXCHANGE`).
    TicketChange,
    /// Output 2 of a vote (`OP_SSGEN`).
    Vote,
    /// Output 0 of a revocation (`OP_SSRTX`).
    Revocation,
    /// Output 1 of a treasury spend (`OP_TGEN`).
    TreasurySpend,
}

impl Origin {
    fn of(script: &[u8]) -> Origin {
        match script.first() {
            Some(&OP_SSTX) => Origin::Ticket,
            Some(&OP_SSTXCHANGE) => Origin::TicketChange,
            Some(&OP_SSGEN) => Origin::Vote,
            Some(&OP_SSRTX) => Origin::Revocation,
            Some(&OP_TGEN) => Origin::TreasurySpend,
            _ => Origin::Regular,
        }
    }
}

/// How [`funded`] makes the funding outputs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Funding {
    /// Each output from its [`Origin`].
    ByOrigin,
    /// Every output from the one regular funding transaction, whatever its
    /// tag (the `pay-regular-funding` control).
    AllRegular,
}

/// A pay-to-pubkey-hash script to `hash`, behind `tag` if given.
fn p2pkh(tag: Option<u8>, hash: &[u8; 20]) -> Vec<u8> {
    let mut script: Vec<u8> = tag.into_iter().collect();
    script.extend_from_slice(&[0x76, 0xa9, 0x14]);
    script.extend_from_slice(hash);
    script.extend_from_slice(&[0x88, 0xac]);
    script
}

/// `OP_RETURN` and one push of `data` (at most 75 bytes, so the push opcode
/// is its length).
fn null_data(data: &[u8]) -> Vec<u8> {
    let mut script = vec![0x6a, u8::try_from(data.len()).expect("a short push")];
    script.extend_from_slice(data);
    script
}

fn output(value: i64, pk_script: Vec<u8>) -> TxOut {
    TxOut {
        value,
        version: 0,
        pk_script,
    }
}

/// An input with its fraud-proof fields.
fn input(prev: OutPoint, value_in: i64, height: u32, index: u32, sig: Vec<u8>) -> TxIn {
    TxIn {
        previous_out_point: prev,
        sequence: MAX_TX_IN_SEQUENCE_NUM,
        value_in,
        block_height: height,
        block_index: index,
        signature_script: sig,
    }
}

/// The null outpoint of a stakebase or a treasury spend's input, with its
/// null fraud proof (wire.NullBlockHeight, wire.NullBlockIndex).
fn null_input(value_in: i64, sig: Vec<u8>) -> TxIn {
    let prev = OutPoint {
        hash: Hash([0; 32]),
        index: u32::MAX,
        tree: TX_TREE_REGULAR,
    };
    input(prev, value_in, 0, u32::MAX, sig)
}

/// The ticket a vote or revocation funding case input `i` spends.
fn ticket_outpoint(i: usize) -> OutPoint {
    let mut hash = [0x02; 32];
    hash[..8].copy_from_slice(&(i as u64).to_le_bytes());
    OutPoint {
        hash: Hash(hash),
        index: 0,
        tree: TX_TREE_STAKE,
    }
}

/// The stake transaction that pays `script` `value` for case input `i`, and
/// the index of that output. `round` is [`funded`]'s, in the lock time.
fn stake_funding(origin: Origin, script: &[u8], value: i64, i: usize, round: u32) -> (MsgTx, u32) {
    let pays = output(value, script.to_vec());
    // A ticket's commitment: the reward address's hash160, the amount
    // committed, and the fee limits dcrwallet writes (0x5800).
    let commitment = |amount: i64| {
        let mut data = FILLER_HASH160.to_vec();
        data.extend_from_slice(&amount.to_le_bytes());
        data.extend_from_slice(&[0x00, 0x58]);
        output(0, null_data(&data))
    };
    let ticket_input = |value_in: i64| {
        let prev = OutPoint {
            hash: FUNDING_PREV,
            index: u32::try_from(i + 1).expect("input index"),
            tree: TX_TREE_REGULAR,
        };
        input(prev, value_in, 0, 0, Vec::new())
    };
    let spent_ticket =
        |value_in: i64| input(ticket_outpoint(i), value_in, TICKET_HEIGHT, 0, Vec::new());
    let (version, tx_in, tx_out, index) = match origin {
        Origin::Ticket => (
            1,
            vec![ticket_input(value)],
            vec![
                pays,
                commitment(value),
                output(0, p2pkh(Some(OP_SSTXCHANGE), &FILLER_HASH160)),
            ],
            0,
        ),
        Origin::TicketChange => (
            1,
            vec![ticket_input(TICKET_PRICE + value)],
            vec![
                output(TICKET_PRICE, p2pkh(Some(OP_SSTX), &FILLER_HASH160)),
                commitment(TICKET_PRICE + value),
                pays,
            ],
            2,
        ),
        Origin::Vote => {
            // The block voted on, at the height below the vote's.
            let mut reference = [0x03; 36].to_vec();
            reference[32..].copy_from_slice(
                &u32::try_from(FUNDING_HEIGHT - 1)
                    .expect("height")
                    .to_le_bytes(),
            );
            (
                1,
                vec![null_input(0, vec![0x00, 0x00]), spent_ticket(value)],
                vec![
                    output(0, null_data(&reference)),
                    output(0, null_data(&[0x01, 0x00])),
                    pays,
                ],
                2,
            )
        }
        Origin::Revocation => (1, vec![spent_ticket(value)], vec![pays], 0),
        Origin::TreasurySpend => {
            let mut sig = vec![OP_DATA_64];
            sig.extend_from_slice(&[0x04; 64]);
            sig.push(OP_DATA_33);
            sig.extend_from_slice(&TSPEND_PUBKEY);
            sig.push(OP_TSPEND);
            // The amount, then bytes that tell the inputs' spends apart.
            let mut data = value.to_le_bytes().to_vec();
            data.extend_from_slice(&(i as u64).to_le_bytes());
            data.extend_from_slice(&[0x05; 16]);
            (
                3,
                vec![null_input(value, sig)],
                vec![output(0, null_data(&data)), pays],
                1,
            )
        }
        Origin::Regular => unreachable!("a regular output is in the regular funding transaction"),
    };
    let tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version,
        tx_in,
        tx_out,
        lock_time: round,
        expiry: 0,
    };
    (tx, index)
}

/// The rebuilt case: the funding transactions, and the transaction before
/// and after signing.
struct Funded {
    funding: Vec<MsgTx>,
    unsigned: MsgTx,
    tx: MsgTx,
}

/// Rebuilds the `sign` entry `case` to spend funding outputs made as
/// `how` says, with `outputs` in place of its own if given, paying
/// `fee(size)` where `size` is the signed transaction's. The fee is part of
/// the funding amounts, which change the funding hashes the inputs commit
/// to and so the lengths of the ECDSA signatures, so the signed size is
/// found by iteration: each round prices the size the previous round signed
/// to, and numbers itself in every funding transaction's lock time, which
/// stays below the funding height, so that rounds do not repeat each other
/// in a cycle. `None` if no round settles or signing fails.
fn funded(case: &Value, outputs: Option<Vec<TxOut>>, fee: &Fee, how: Funding) -> Option<Funded> {
    let (mut template, _) =
        MsgTx::from_bytes(&unhex(case["tx"].as_str().expect("tx"))).expect("tx");
    let prev: Vec<Vec<u8>> = case["prev"]
        .as_array()
        .expect("prev")
        .iter()
        .map(|s| unhex(s.as_str().expect("prev script")))
        .collect();
    if template.tx_in.is_empty() || template.tx_in.len() != prev.len() {
        return None;
    }
    if let Some(outputs) = outputs {
        template.tx_out = outputs;
    }
    let origins: Vec<Origin> = prev
        .iter()
        .map(|script| match how {
            Funding::ByOrigin => Origin::of(script),
            Funding::AllRegular => Origin::Regular,
        })
        .collect();
    let total_out: i128 = template.tx_out.iter().map(|o| i128::from(o.value)).sum();
    let n = template.tx_in.len() as i128;
    let mut size = template.serialize_size() as i64;
    for round in 0..ROUNDS {
        let need = total_out + i128::from(fee(size));
        let values: Vec<i64> = (0..n)
            .map(|i| {
                let share = need / n + if i == 0 { need % n } else { 0 };
                i64::try_from(share.clamp(0, i128::from(MAX_AMOUNT))).expect("clamped")
            })
            .collect();
        // The regular funding transaction, if any input needs it, then one
        // stake transaction per stake-tagged input, in input order; and
        // where each input's output is.
        let mut funding = Vec::new();
        let regular: Vec<(usize, &Vec<u8>)> = prev
            .iter()
            .enumerate()
            .filter(|&(i, _)| origins[i] == Origin::Regular)
            .collect();
        let mut spends = vec![None; prev.len()];
        if !regular.is_empty() {
            let tx = MsgTx {
                ser_type: TxSerializeType::Full,
                version: 1,
                tx_in: vec![input(
                    OutPoint {
                        hash: FUNDING_PREV,
                        index: 0,
                        tree: TX_TREE_REGULAR,
                    },
                    regular.iter().map(|&(i, _)| values[i]).sum(),
                    0,
                    0,
                    Vec::new(),
                )],
                tx_out: regular
                    .iter()
                    .map(|&(i, script)| output(values[i], script.clone()))
                    .collect(),
                lock_time: round,
                expiry: 0,
            };
            let hash = tx.tx_hash();
            for (k, &(i, _)) in regular.iter().enumerate() {
                let index = u32::try_from(k).expect("output index");
                spends[i] = Some((hash, index, TX_TREE_REGULAR));
            }
            funding.push(tx);
        }
        for (i, script) in prev.iter().enumerate() {
            if origins[i] != Origin::Regular {
                let (tx, index) = stake_funding(origins[i], script, values[i], i, round);
                spends[i] = Some((tx.tx_hash(), index, TX_TREE_STAKE));
                funding.push(tx);
            }
        }
        let mut tx = template.clone();
        for (txin, (spend, &value)) in tx.tx_in.iter_mut().zip(spends.iter().zip(&values)) {
            let (hash, index, tree) = spend.expect("every input has a funding output");
            txin.previous_out_point = OutPoint { hash, index, tree };
            txin.value_in = value;
            txin.block_height = u32::try_from(FUNDING_HEIGHT).expect("height");
            txin.block_index = 0;
        }
        let unsigned = tx.clone();
        let mut secrets = ScriptedSecrets::new(case);
        add_all_input_scripts(&mut tx, &prev, &mut secrets).ok()?;
        let signed = tx.serialize_size() as i64;
        if fee(signed) == fee(size) {
            return Some(Funded {
                funding,
                unsigned,
                tx,
            });
        }
        size = signed;
    }
    None
}

/// Whether `script` holds an opcode the treasury agenda gives a meaning to
/// (`OP_TADD`, `OP_TSPEND`, `OP_TGEN`; reserved opcodes while it is
/// inactive), so that dcrd may judge a spend of it differently with the
/// agenda active. A script that does not parse counts up to where it stops.
fn treasury_sensitive(script: &[u8]) -> bool {
    let mut tokens = ScriptTokenizer::new(0, script);
    while tokens.next() {
        if matches!(tokens.opcode(), OP_TADD | OP_TSPEND | OP_TGEN) {
            return true;
        }
    }
    false
}

/// The `pay` output for an `n`-input case.
fn pay_output(n: usize) -> TxOut {
    output(PAY_PER_INPUT * n as i64, p2pkh(None, &PAY_HASH160))
}

fn case_line(
    name: &str,
    source: &str,
    treasury: bool,
    funding: &[MsgTx],
    tx: &MsgTx,
    allow_high_fees: bool,
) -> Value {
    json!({
        "name": name,
        "source": source,
        "treasury": treasury,
        "tip_height": TIP_HEIGHT,
        "funding": funding
            .iter()
            .map(|f| json!({ "tx": hex(&f.serialize()), "height": FUNDING_HEIGHT }))
            .collect::<Vec<_>>(),
        "tx": hex(&tx.serialize()),
        "allow_high_fees": allow_high_fees,
    })
}

/// One case of the seed, and for a rebuilt one the `sign` input it was
/// signed from (the entry's input with the unsigned rebuilt transaction).
struct Seeded {
    line: Value,
    sign: Option<Value>,
}

/// Every case of the seed, in file order.
fn seed() -> Vec<Seeded> {
    let mut cases = Vec::new();
    let mut push = |line: Value, signed: Option<(&Value, &Funded)>| {
        let sign = signed.map(|(case, f)| {
            let mut input = case.clone();
            input["tx"] = json!(hex(&f.unsigned.serialize()));
            input
        });
        cases.push(Seeded { line, sign });
    };
    let mut eligible = 0usize;
    let signs = read_vectors(VECTORS_FILE)
        .into_iter()
        .filter(|e| e["cmd"] == "sign");
    for (k, entry) in signs.enumerate() {
        let (case, out) = (&entry["in"], &entry["out"]);
        if out.get("error") != Some(&Value::Null) || out.get("tx").is_none() {
            continue;
        }
        let e = eligible;
        eligible += 1;
        let net = case["net"].as_str().expect("net");
        let source = format!("{VECTORS_FILE} sign entry {k} ({net})");
        let name = |variant: &str| format!("sign{k:03}-{variant}");
        let prev: Vec<Vec<u8>> = case["prev"]
            .as_array()
            .expect("prev")
            .iter()
            .map(|s| unhex(s.as_str().expect("prev script")))
            .collect();
        let stake_tagged = prev.iter().any(|s| Origin::of(s) != Origin::Regular);
        let treasury = e.is_multiple_of(4) || prev.iter().any(|s| treasury_sensitive(s));
        let (asis, _) =
            MsgTx::from_bytes(&unhex(out["tx"].as_str().expect("tx"))).expect("signed tx");
        push(
            case_line(&name("asis"), &source, false, &[], &asis, false),
            None,
        );
        if let Some(f) = funded(case, None, &normal_fee, Funding::ByOrigin) {
            let line = case_line(&name("vector"), &source, false, &f.funding, &f.tx, false);
            push(line, Some((case, &f)));
        }
        let n = asis.tx_in.len();
        let pay = |fee: &Fee, how| funded(case, Some(vec![pay_output(n)]), fee, how);
        if let Some(f) = pay(&normal_fee, Funding::ByOrigin) {
            push(
                case_line(&name("pay"), &source, false, &f.funding, &f.tx, false),
                Some((case, &f)),
            );
            if treasury {
                let line = case_line(
                    &name("pay-treasury"),
                    &source,
                    true,
                    &f.funding,
                    &f.tx,
                    false,
                );
                push(line, Some((case, &f)));
            }
        }
        if stake_tagged && let Some(f) = pay(&normal_fee, Funding::AllRegular) {
            let line = case_line(
                &name("pay-regular-funding"),
                &source,
                false,
                &f.funding,
                &f.tx,
                false,
            );
            push(line, Some((case, &f)));
        }
        if e.is_multiple_of(8) {
            let boundaries: [(&str, &Fee, bool); 5] = [
                ("pay-min", &|s| min_fee(s, MIN_RELAY_FEE), false),
                ("pay-low", &|s| min_fee(s, MIN_RELAY_FEE) - 1, false),
                ("pay-max", &max_fee, false),
                ("pay-high", &|s| max_fee(s) + 1, false),
                ("pay-high-allowed", &|s| max_fee(s) + 1, true),
            ];
            for (variant, fee, allow) in boundaries {
                if let Some(f) = pay(fee, Funding::ByOrigin) {
                    let line = case_line(&name(variant), &source, false, &f.funding, &f.tx, allow);
                    push(line, Some((case, &f)));
                }
            }
        }
    }
    cases
}

/// The case file as `regenerate_mempool_cases` writes it.
fn cases_text() -> String {
    let mut body = String::new();
    for c in seed() {
        body.push_str(&c.line.to_string());
        body.push('\n');
    }
    let about = format!(
        "Cases for the dcrd mempool harness tools/mempoolgen (run.sh), built by \
         tests/mempool.rs from the sign entries of {VECTORS_FILE} whose Go answer has no \
         error; that file's doc comment says how each case is made. Every transaction under \
         test but the asis ones is signed by this crate; the funding transactions are not \
         signed, and their own inputs are never looked up. Written by `PURSE_TXAUTHOR_REGEN=1 cargo test \
         -p purse-txauthor --test mempool -- --ignored regenerate_mempool_cases`. Each line: \
         {{\"name\", \"source\": the entry it is built from, \"treasury\": the treasury agenda, \
         \"tip_height\": the chain tip, \"funding\": [{{\"tx\", \"height\"}}], \"tx\": the \
         transaction under test, \"allow_high_fees\"}}, transactions in hex."
    );
    format!(
        "# dcrd mempool harness cases.\n#\n{}{}{body}",
        comment(&about),
        integrity_header(&body)
    )
}

fn read_data(name: &str) -> String {
    std::fs::read_to_string(data_dir().join(name))
        .unwrap_or_else(|e| panic!("read tests/data/{name}: {e}"))
}

/// The value of the header line starting with `key`.
fn header<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(key))
        .map(str::trim)
        .unwrap_or_else(|| panic!("no {key:?} header"))
}

/// The verdicts per case variant and outcome, as dcrd at 46e9df48109a gave
/// them ([`outcome`]).
const VERDICT_COUNTS: &[(&str, &str, usize)] = &[
    ("asis", "/ErrRegTxCreateStakeOut", 11),
    ("asis", "/ErrScriptMalformed", 166),
    ("asis", "ErrNonStandard/", 7),
    ("pay", "/ErrScriptMalformed", 23),
    ("pay", "/ErrScriptValidation", 85),
    ("pay", "/ErrTxSStxOutSpend", 14),
    ("pay", "ErrExpired/", 3),
    ("pay", "ErrNonStandard/", 44),
    ("pay", "accepted", 15),
    ("pay-high", "/ErrTxSStxOutSpend", 1),
    ("pay-high", "ErrFeeTooHigh/", 17),
    ("pay-high", "ErrNonStandard/", 5),
    ("pay-high-allowed", "/ErrScriptMalformed", 3),
    ("pay-high-allowed", "/ErrScriptValidation", 12),
    ("pay-high-allowed", "/ErrTxSStxOutSpend", 1),
    ("pay-high-allowed", "ErrNonStandard/", 5),
    ("pay-high-allowed", "accepted", 2),
    ("pay-low", "/ErrTxSStxOutSpend", 1),
    ("pay-low", "ErrInsufficientFee/", 17),
    ("pay-low", "ErrNonStandard/", 5),
    ("pay-max", "/ErrScriptMalformed", 3),
    ("pay-max", "/ErrScriptValidation", 12),
    ("pay-max", "/ErrTxSStxOutSpend", 1),
    ("pay-max", "ErrNonStandard/", 5),
    ("pay-max", "accepted", 2),
    ("pay-min", "/ErrScriptMalformed", 3),
    ("pay-min", "/ErrScriptValidation", 12),
    ("pay-min", "/ErrTxSStxOutSpend", 1),
    ("pay-min", "ErrNonStandard/", 5),
    ("pay-min", "accepted", 2),
    ("pay-regular-funding", "/ErrScriptValidation", 2),
    (
        "pay-regular-funding",
        "funding-invalid:/ErrRegTxCreateStakeOut",
        34,
    ),
    ("pay-treasury", "/ErrScriptMalformed", 7),
    ("pay-treasury", "/ErrScriptValidation", 22),
    ("pay-treasury", "/ErrTxSStxOutSpend", 2),
    ("pay-treasury", "ErrExpired/", 1),
    ("pay-treasury", "ErrNonStandard/", 10),
    ("pay-treasury", "accepted", 6),
    ("vector", "/ErrRegTxCreateStakeOut", 11),
    ("vector", "/ErrScriptMalformed", 166),
    ("vector", "ErrNonStandard/", 7),
];

/// The entries whose `pay` and `pay-treasury` verdicts differ, with the
/// [`outcome`] of each: the treasury agenda off, then on.
const TREASURY_FLIPS: &[(&str, &str, &str)] = &[
    ("sign196", "/ErrScriptValidation", "accepted"),
    ("sign241", "/ErrScriptValidation", "accepted"),
];

/// A verdict line's outcome: "accepted"; "<mempool ErrorKind>/<blockchain
/// ErrorKind>" for a refusal, with either side empty where the error has no
/// kind of that package; or "funding-invalid:" and the same pair for a case
/// whose funding transaction dcrd's `CheckTransaction` refuses.
fn outcome(v: &Value) -> String {
    let kinds = || {
        format!(
            "{}/{}",
            v["kind"].as_str().expect("kind"),
            v["chain"].as_str().expect("chain")
        )
    };
    match v["verdict"].as_str().expect("verdict") {
        "accepted" => "accepted".to_owned(),
        "rejected" => kinds(),
        "funding-invalid" => format!("funding-invalid:{}", kinds()),
        other => panic!("verdict {other}"),
    }
}

/// The cases and their verdicts, checked to belong together.
fn cases_and_verdicts() -> Vec<(Value, Value)> {
    let cases_text = read_data(CASES_FILE);
    let verdicts_text = read_data(VERDICTS_FILE);
    assert_eq!(
        header(&verdicts_text, "# cases-body-sha256:"),
        body_sha256(&cases_text),
        "{VERDICTS_FILE} was made from another case file"
    );
    let cases = read_vectors(CASES_FILE);
    let verdicts = read_vectors(VERDICTS_FILE);
    assert_eq!(cases.len(), verdicts.len(), "one verdict per case");
    cases.into_iter().zip(verdicts).collect()
}

#[test]
fn mempool_cases_are_the_seed() {
    let want = cases_text();
    let got = read_data(CASES_FILE);
    assert!(
        got == want,
        "tests/data/{CASES_FILE} is not what tests/mempool.rs builds; regenerate it"
    );
    let cases = read_vectors(CASES_FILE);
    eprintln!("{CASES_FILE}: {} cases reproduced", cases.len());
}

#[test]
fn mempool_verdicts_match_the_cases() {
    let pairs = cases_and_verdicts();
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (c, v) in &pairs {
        assert_eq!(c["name"], v["name"], "verdicts in case order");
        let (tx, _) = MsgTx::from_bytes(&unhex(c["tx"].as_str().expect("tx"))).expect("tx");
        assert_eq!(
            v["hash"],
            tx.tx_hash().to_string(),
            "{}: dcrd's hash",
            c["name"]
        );
        let outcome = outcome(v);
        if outcome.starts_with("funding-invalid:") {
            let funding = c["funding"].as_array().expect("funding").len();
            let i = v["funding"].as_u64().expect("the funding index");
            assert!(
                i < funding as u64,
                "{}: funding {i} of {funding}",
                c["name"]
            );
        }
        let name = c["name"].as_str().expect("name");
        let variant = name.split_once('-').expect("variant").1;
        *counts.entry((variant.to_owned(), outcome)).or_default() += 1;
    }
    let want: BTreeMap<(String, String), usize> = VERDICT_COUNTS
        .iter()
        .map(|&(variant, outcome, n)| ((variant.to_owned(), outcome.to_owned()), n))
        .collect();
    assert!(counts == want, "verdict counts:\n{counts:#?}");
    eprintln!(
        "{VERDICTS_FILE}: {} verdicts on the cases of {CASES_FILE}",
        pairs.len()
    );
}

/// The treasury agenda changes the verdict of exactly the pinned entries,
/// each in the pinned direction, so a harness that dropped or inverted the
/// case's `treasury` flag would fail here as well as in the counts.
#[test]
fn treasury_agenda_changes_these_verdicts() {
    let pairs = cases_and_verdicts();
    let by_name: BTreeMap<&str, String> = pairs
        .iter()
        .map(|(c, v)| (c["name"].as_str().expect("name"), outcome(v)))
        .collect();
    let mut flips = Vec::new();
    for (name, on) in &by_name {
        let Some(entry) = name.strip_suffix("-pay-treasury") else {
            continue;
        };
        let off = &by_name[format!("{entry}-pay").as_str()];
        if off != on {
            flips.push((entry.to_owned(), off.clone(), on.clone()));
        }
    }
    let want: Vec<(String, String, String)> = TREASURY_FLIPS
        .iter()
        .map(|&(e, off, on)| (e.to_owned(), off.to_owned(), on.to_owned()))
        .collect();
    assert!(!want.is_empty(), "no case shows the treasury agenda");
    assert!(flips == want, "treasury flips:\n{flips:#?}");
    eprintln!(
        "{VERDICTS_FILE}: the treasury agenda changes {} verdicts",
        flips.len()
    );
}

/// Go's `AddAllInputScripts` (the oracle's `sign`) signs every rebuilt
/// case's transaction exactly as this crate did, so the verdicts hold for
/// what dcrwallet would sign as well.
#[test]
fn mempool_cases_sign_as_go() {
    let Some(mut o) = purse_testutil::oracle_or_skip("txauthor") else {
        return;
    };
    let seeded: Vec<(String, Value)> = seed()
        .into_iter()
        .filter_map(|c| Some((c.line["tx"].as_str()?.to_owned(), c.sign?)))
        .collect();
    let inputs: Vec<&Value> = seeded.iter().map(|(_, input)| input).collect();
    let mut failed = Vec::new();
    for (chunk, inputs) in seeded.chunks(500).zip(inputs.chunks(500)) {
        let answer = o.call("sign", json!({ "cases": inputs }));
        let answers = answer.as_array().expect("an array answer");
        assert_eq!(answers.len(), chunk.len(), "sign: answer count");
        for ((signed, input), go) in chunk.iter().zip(answers) {
            if go["error"] != Value::Null || go["tx"] != json!(signed) {
                failed.push(format!("{input}\n  go: {go}\n  rust: {signed}"));
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} differ, the first:\n{}",
        failed.len(),
        failed[0]
    );
    eprintln!(
        "{CASES_FILE}: {} rebuilt cases signed as Go signs them",
        seeded.len()
    );
}

#[test]
#[ignore = "writes tests/data; run with PURSE_TXAUTHOR_REGEN=1"]
fn regenerate_mempool_cases() {
    assert!(
        std::env::var_os("PURSE_TXAUTHOR_REGEN").is_some(),
        "set PURSE_TXAUTHOR_REGEN=1 to rewrite tests/data"
    );
    std::fs::write(data_dir().join(CASES_FILE), cases_text()).expect("write the case file");
}

#[test]
#[ignore = "needs Go and a dcrd tree at 46e9df48109a in PURSE_MEMPOOL_DCRD"]
fn mempool_verdicts_reproduce() {
    let dcrd = std::env::var_os("PURSE_MEMPOOL_DCRD").expect(
        "set PURSE_MEMPOOL_DCRD to a dcrd tree at 46e9df48109a (tools/mempoolgen/fetch.sh)",
    );
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("purse-txauthor-mempool-verdicts.txt");
    let status = std::process::Command::new("sh")
        .arg(root.join("tools/mempoolgen/run.sh"))
        .arg(dcrd)
        .arg(data_dir().join(CASES_FILE))
        .arg(&out)
        .status()
        .expect("run tools/mempoolgen/run.sh");
    assert!(status.success(), "run.sh: {status}");
    let fresh = std::fs::read_to_string(&out).expect("read the fresh verdicts");
    assert!(
        fresh == read_data(VERDICTS_FILE),
        "run.sh's verdicts differ from tests/data/{VERDICTS_FILE}"
    );
    eprintln!("{VERDICTS_FILE}: reproduced by run.sh");
}
