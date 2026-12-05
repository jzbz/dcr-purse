// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 4 exit scenario corpus and differential (brief §6 Phase 4, slice P10;
//! `docs/PHASE4-QUESTIONS.md`).
//!
//! Each scenario builds a simnet wallet and UTXO set on both Go
//! (`tools/oracle/cmd/oprunner`, the copied wallet package) and Rust
//! (`support::runner`, `purse-wallet`) by running the same ADR-0002 operation
//! script with identically injected randomness and fixed clock
//! (`1_767_225_600`, matching `tools/mempoolgen`'s `purseMedianTime`):
//!
//! - Logical exports are compared before the scenario runs (`rt.checkpoint`
//!   `"before"`) and after it (`rt.checkpoint` `"after"` and final export),
//!   both masked and exact.
//! - Every operation record (including exact `drawn` byte counts and error
//!   kinds/messages) and every produced transaction's serialized bytes are
//!   verified byte-identical between Go and Rust.
//! - Every produced transaction is extracted with its funding transactions and
//!   heights into `tests/data/phase4_mempool_cases.txt` in the exact JSON-lines
//!   format `tools/mempoolgen/verdicts_export_test.go` (P11a/P11b) consumes,
//!   and locally checked for script validity (`dcroxide_txscript::Engine`),
//!   standardness and fee bounds (`1e4` to `1e8` atoms/kB).
//!
//! Classes covered:
//! - `plain-send`: single-input, multi-input, multi-output (P2PKH + P2SH),
//!   `OP_RETURN` null-data, imported-key source, locked-outpoint skip,
//!   non-default relay fee.
//! - `no-change`: exact-fee match and dust-absorbed remainder.
//! - `dust-edge`: output at threshold (`6_030` at `1e4`/kB and `60_300` at
//!   `1e5`/kB), change at threshold (`6_030`), change 1 atom below (`6_029`),
//!   and 1-atom-below output refusals at both fee rates.
//! - `high-fee`: below wallet guard (`0.09` DCR/kB), refused at `0.2` DCR/kB
//!   with `allow_high_fees: false`, and allowed at `0.2` DCR/kB (between
//!   wallet's `0.1` DCR/kB guard and dcrd's `1.0` DCR/kB `maxRelayFeeMultiplier`,
//!   per OQ3) with `allow_high_fees: true`.
//! - `multisig`: 1-of-2 and 2-of-3 P2SH funding sends (`CreateMultisigTx`) and
//!   a 1-of-2 P2SH redemption (`PrepareRedeemMultiSigOutTxOutput` +
//!   `SignTransaction`).
//! - `sweep`: `NewUnsignedTransaction(OutputSelectionAlgorithm::All)` +
//!   `SignTransaction`, and an exact-fee multi-input `SendOutputs` sweep.
//! - `treasury`: `SendOutputsToTreasury` (`OP_TADD`, version 3) with and
//!   without treasury change (`treasury: true` in the mempool case file).
//! - `consolidation`: `Consolidate` to default internal change and capped
//!   count to an explicit external address.
//! - `individual-split`: signed split with change, signed split without
//!   change, and unsigned split (`dont_sign_tx: true`, QK-0272 stated for Go)
//!   signed with `SignTransaction`.
//! - `failed-send`: insufficient balance, locked wallet, refused publish
//!   (abandoned), all outputs locked, and unmet `minconf`.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts, amounts and fee arithmetic"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::{Engine, ScriptFlags};
use dcroxide_wire::{MsgTx, TxOut, TxSerializeType};
use purse_dcrutil::Amount;
use purse_testutil::serde_json::{self, Value, json};
use purse_testutil::{DCRWALLET_PARITY_COMMIT, REFERENCE_GO, hex, oracle_or_skip, unhex};
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size,
};
use purse_txrules::{fee_for_serialize_size, is_dust_amount};
use sha2::{Digest, Sha256};
use support::compare::{
    check_record, check_wallet_draws, compare_checkpoints, compare_exports, compare_exports_exact,
    go_checkpoints, go_run,
};
use support::{data_dir, runner, scratch};

/// The frozen mempool case file for P11b (in `tests/data`).
const CASES_FILE: &str = "phase4_mempool_cases.txt";

/// Frozen `dcrd` mempool verdicts at `46e9df48109a` (in `tests/data`).
const VERDICTS_46E9DF48_FILE: &str = "phase4_mempool_verdicts_46e9df48.txt";

/// Frozen `dcrd` mempool verdicts at `release-v2.1.7` (in `tests/data`).
const VERDICTS_V217_FILE: &str = "phase4_mempool_verdicts_v2.1.7.txt";

/// Fixed Unix timestamp matching `tools/mempoolgen`'s `purseMedianTime`
/// (2026-01-01T00:00:00Z).
const CLOCK: i64 = 1_767_225_600;

/// Chain tip height used by every scenario (funding mined at height 1, giving
/// 10 confirmations by default).
const TIP_HEIGHT: i64 = 10;

/// Height at which setup funding transactions are mined.
const FUNDING_HEIGHT: i64 = 1;

/// dcrd's default minimum relay fee, atoms/kB (OQ3 (a)).
const MIN_RELAY_FEE: i64 = 10_000;

/// dcrd's high-fee ceiling (`maxRelayFeeMultiplier` 1e4 × `MIN_RELAY_FEE`),
/// atoms/kB.
const MAX_RELAY_FEE: i64 = 100_000_000;

/// External recipient P2PKH script (25 bytes).
const RECIPIENT_P2PKH_1: &str = "76a914111111111111111111111111111111111111111188ac";
const RECIPIENT_P2PKH_2: &str = "76a914222222222222222222222222222222222222222288ac";
/// External recipient P2SH script (23 bytes).
const RECIPIENT_P2SH: &str = "a914333333333333333333333333333333333333333387";
/// Standard `OP_RETURN` data-carrying output (`OP_RETURN PUSH5 "purse"`).
const NULL_DATA_SCRIPT: &str = "6a057075727365";
/// Single-byte `OP_TADD` script for `SendOutputsToTreasury`.
const TADD_SCRIPT: &str = "c1";
/// A valid compressed secp256k1 public key outside the wallet (for multisig).
const EXTERNAL_PUBKEY: &str = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
/// Imported account number (`0x7fffffff`).
const IMPORTED_ACCOUNT: u32 = 0x7fff_ffff;
/// Imported private key hex (scalar 1).
const IMPORTED_KEY_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000001";

/// All required scenario classes (brief Phase 4 exit + `PHASE4-QUESTIONS.md`).
const REQUIRED_CLASSES: &[&str] = &[
    "plain-send",
    "no-change",
    "dust-edge",
    "high-fee",
    "multisig",
    "sweep",
    "treasury",
    "consolidation",
    "individual-split",
    "failed-send",
];

/// Expected outcome of a scenario's target transaction operation.
#[derive(Clone, Debug)]
enum Outcome {
    /// Produces a signed transaction at the named label (or from the target op)
    /// that must pass simnet mempool acceptance.
    Produced {
        /// The op index (or label) whose result holds the produced transaction.
        op_name: &'static str,
        /// Whether the treasury agenda must be active for mempool acceptance.
        treasury: bool,
        /// Expected number of outputs (optional sanity assertion).
        expect_outputs: Option<usize>,
        /// Expected minimum input count (optional sanity assertion).
        expect_min_inputs: Option<usize>,
    },
    /// Fails with the expected `purse_errors::Kind` name and produces no
    /// mempool transaction.
    Failed {
        op_name: &'static str,
        err_kind: &'static str,
    },
}

/// One Phase 4 exit scenario.
#[derive(Clone, Debug)]
struct Scenario {
    name: &'static str,
    class: &'static str,
    script: Value,
    outcome: Outcome,
}

/// Extracted mempool case ready for `tools/mempoolgen` and `dcroxide-mempool`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MempoolCase {
    name: String,
    class: String,
    scenario: String,
    treasury: bool,
    tip_height: i64,
    funding: Vec<(i64, String)>,
    tx: String,
    allow_high_fees: bool,
}

/// Computes the estimated P2PKH fee for `n_in` P2PKH inputs, `out_scripts`
/// lengths, and optional P2PKH change at `rate` atoms/kB.
fn est_fee(n_in: usize, out_scripts: &[i64], with_change: bool, rate: i64) -> i64 {
    let ins = vec![REDEEM_P2PKH_SIG_SCRIPT_SIZE; n_in];
    let outs: Vec<TxOut> = out_scripts
        .iter()
        .map(|&len| TxOut {
            value: 0,
            version: 0,
            pk_script: vec![0u8; usize::try_from(len).expect("non-negative script len")],
        })
        .collect();
    let change_size = if with_change { P2PKH_PK_SCRIPT_SIZE } else { 0 };
    let sz = estimate_serialize_size(&ins, &outs, change_size);
    fee_for_serialize_size(Amount(rate), sz).0
}

/// Computes the exact P2PKH dust threshold (lowest non-dust amount) at `rate`.
fn p2pkh_dust_threshold(rate: i64) -> i64 {
    // At 10_000 atoms/kB -> 6_030; at 100_000 -> 60_300.
    let approx = (rate * 603) / 1_000;
    let mut amt = (approx - 10).max(1);
    while is_dust_amount(Amount(amt), P2PKH_PK_SCRIPT_SIZE, Amount(rate)) {
        amt += 1;
    }
    assert!(
        is_dust_amount(Amount(amt - 1), P2PKH_PK_SCRIPT_SIZE, Amount(rate)),
        "dust boundary for rate {rate}"
    );
    assert!(
        !is_dust_amount(Amount(amt), P2PKH_PK_SCRIPT_SIZE, Amount(rate)),
        "non-dust boundary for rate {rate}"
    );
    amt
}

/// Wallet-open configuration for a scenario.
#[derive(Clone, Copy)]
struct OpenCfg {
    relay_fee: i64,
    allow_high_fees: bool,
    unlock: bool,
    tip_blocks: i64,
}

impl Default for OpenCfg {
    fn default() -> Self {
        Self {
            relay_fee: MIN_RELAY_FEE,
            allow_high_fees: false,
            unlock: true,
            tip_blocks: TIP_HEIGHT,
        }
    }
}

/// A funding UTXO specification for [`build_script`].
struct FundOut {
    value: i64,
    account: u32,
    /// `None` => imported key `k1`; `Some(idx)` => external address `idx` of
    /// `account`.
    ext_index: Option<u32>,
}

/// Builds a standard simnet operation script with setup, funding mined at
/// height 1, `tip_blocks` blocks connected (with processed-txs marker at tip),
/// wallet opened/unlocked, `rt.checkpoint("before")`, `scenario_ops`,
/// `rt.checkpoint("after")`, and `wallet.close`.
fn build_script(
    seed_byte: u8,
    name: &str,
    extra_accounts: u32,
    import_key: bool,
    funds: &[FundOut],
    cfg: OpenCfg,
    scenario_ops: Vec<Value>,
) -> Value {
    let hex_byte = |b: u8| format!("{b:02x}").repeat(32);
    let mut ops = Vec::new();

    if extra_accounts > 0 || import_key {
        ops.push(json!({"op": "mgr.unlock", "pass": "private"}));
        for a in 1..=extra_accounts {
            ops.push(json!({"op": "mgr.new_account", "name": format!("acct{a}")}));
        }
        if import_key {
            ops.push(json!({
                "op": "mgr.import_private_key",
                "key": IMPORTED_KEY_HEX,
                "label": "k1"
            }));
        }
        ops.push(json!({"op": "mgr.lock"}));
    }

    // Sync external addresses needed for funding outputs.
    let mut max_ext: BTreeMap<u32, u32> = BTreeMap::new();
    for f in funds {
        if let Some(idx) = f.ext_index {
            let e = max_ext.entry(f.account).or_insert(0);
            *e = (*e).max(idx);
        }
    }
    // Always sync at least external 0..=2 on account 0 for multisig pubkeys/addresses.
    let e0 = max_ext.entry(0).or_insert(0);
    *e0 = (*e0).max(2);
    for (acct, idx) in max_ext {
        ops.push(json!({
            "op": "mgr.sync_account_to_addr_index",
            "account": acct,
            "branch": 0,
            "index": idx + 1
        }));
    }

    // Block 1 holds the funding transaction.
    ops.push(json!({"op": "store.extend_main_chain", "label": "b1"}));
    let total_in: i64 = funds.iter().map(|f| f.value).sum::<i64>() + 10_000;
    let outputs: Vec<Value> = funds
        .iter()
        .map(|f| match f.ext_index {
            Some(idx) => json!({
                "value": f.value,
                "pay": {"acct": f.account, "branch": 0, "index": idx}
            }),
            None => json!({
                "value": f.value,
                "pay": {"ref": "k1"}
            }),
        })
        .collect();
    ops.push(json!({
        "op": "tx.build",
        "label": "fund",
        "inputs": [{"prev": {"tx": hex_byte(seed_byte.wrapping_add(0x80)), "index": 0}, "value": total_in}],
        "outputs": outputs
    }));
    ops.push(json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}));
    for (i, f) in funds.iter().enumerate() {
        ops.push(json!({
            "op": "store.add_credit",
            "tx": "fund",
            "index": i,
            "account": f.account,
            "block": "b1"
        }));
    }

    // Extend to `cfg.tip_blocks` (b1 is already height 1).
    if cfg.tip_blocks > 2 {
        ops.push(json!({
            "op": "store.extend_main_chain",
            "count": cfg.tip_blocks - 2
        }));
    }
    if cfg.tip_blocks > 1 {
        ops.push(json!({
            "op": "store.extend_main_chain",
            "label": "btip"
        }));
        ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "btip"}));
    } else {
        ops.push(json!({"op": "store.update_processed_txs_block_marker", "block": "b1"}));
    }

    let mut open = json!({
        "op": "wallet.open",
        "gap_limit": 20,
        "backend": "recording",
        "relay_fee": cfg.relay_fee
    });
    if cfg.allow_high_fees {
        open["allow_high_fees"] = json!(true);
    }
    ops.push(open);
    if cfg.unlock {
        ops.push(json!({"op": "wallet.unlock", "pass": "private"}));
    }
    ops.push(json!({"op": "rt.checkpoint", "name": "before"}));
    ops.extend(scenario_ops);
    ops.push(json!({"op": "rt.checkpoint", "name": "after"}));
    ops.push(json!({"op": "wallet.close"}));

    json!({
        "format": "purse-opscript 1",
        "name": format!("phase4 scenario: {name}"),
        "setup": {
            "network": "simnet",
            "seed": hex_byte(seed_byte),
            "pubpass": "public",
            "privpass": "private",
            "rand": hex_byte(seed_byte.wrapping_add(0x40)),
            "clock": CLOCK
        },
        "ops": ops
    })
}

/// Builds the full Phase 4 exit scenario corpus.
fn scenarios() -> Vec<Scenario> {
    let rand_key = |b: u8| format!("{b:02x}").repeat(32);
    let dust_10k = p2pkh_dust_threshold(MIN_RELAY_FEE);
    let dust_100k = p2pkh_dust_threshold(100_000);
    let fee_1in_1out_chg = est_fee(1, &[P2PKH_PK_SCRIPT_SIZE], true, MIN_RELAY_FEE);
    let fee_3in_1out_chg = est_fee(3, &[P2PKH_PK_SCRIPT_SIZE], true, MIN_RELAY_FEE);
    // Treasury add: 1-byte OP_TADD script; txauthor always budgets the 26-byte
    // OP_SSTXCHANGE P2PKH treasury change script in its target before omitting
    // zero/dust change.
    let fee_tadd_chg = {
        let ins = vec![REDEEM_P2PKH_SIG_SCRIPT_SIZE];
        let outs = vec![TxOut {
            value: 0,
            version: 0,
            pk_script: vec![0u8; 1],
        }];
        let sz = estimate_serialize_size(&ins, &outs, P2PKH_PK_SCRIPT_SIZE + 1);
        fee_for_serialize_size(Amount(MIN_RELAY_FEE), sz).0
    };

    let f0 = |value: i64, idx: u32| FundOut {
        value,
        account: 0,
        ext_index: Some(idx),
    };
    let f_acct = |account: u32, value: i64, idx: u32| FundOut {
        value,
        account,
        ext_index: Some(idx),
    };

    let mut list = Vec::new();
    let mut seed: u8 = 0x10;
    let mut next_seed = || {
        let s = seed;
        seed += 1;
        s
    };

    // -----------------------------------------------------------------------
    // 1. Plain sends
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "plain-send-single-change",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-single-change",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 40_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x01),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "plain-send-multi-input",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-multi-input",
            0,
            false,
            &[
                f0(50_000_000, 0),
                f0(60_000_000, 1),
                f0(70_000_000, 2),
                f0(80_000_000, 3),
            ],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 150_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x02),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(2),
        },
    });

    list.push(Scenario {
        name: "plain-send-multi-output",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-multi-output",
            0,
            false,
            &[f0(200_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [
                    {"value": 30_000_000, "script": RECIPIENT_P2PKH_1},
                    {"value": 45_000_000, "script": RECIPIENT_P2PKH_2},
                    {"value": 25_000_000, "script": RECIPIENT_P2SH}
                ],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x03),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(4),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "plain-send-null-data",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-null-data",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [
                    {"value": 25_000_000, "script": RECIPIENT_P2PKH_1},
                    {"value": 0, "script": NULL_DATA_SCRIPT}
                ],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x04),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(3),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "plain-send-imported-key",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-imported-key",
            0,
            true,
            &[FundOut {
                value: 100_000_000,
                account: IMPORTED_ACCOUNT,
                ext_index: None,
            }],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 35_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": IMPORTED_ACCOUNT,
                "minconf": 1,
                "rand": rand_key(0x05),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "plain-send-locked-skip",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-locked-skip",
            0,
            false,
            &[f0(200_000_000, 0), f0(80_000_000, 1)],
            OpenCfg::default(),
            vec![
                json!({"op": "wallet.lock_outpoint", "outpoint": {"tx": "fund", "index": 0}}),
                json!({
                    "op": "wallet.send_outputs",
                    "outputs": [{"value": 30_000_000, "script": RECIPIENT_P2PKH_1}],
                    "account": 0,
                    "minconf": 1,
                    "rand": rand_key(0x06),
                    "label": "target"
                }),
            ],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "plain-send-higher-fee",
        class: "plain-send",
        script: build_script(
            next_seed(),
            "plain-send-higher-fee",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg {
                relay_fee: 50_000,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 40_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x07),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    // -----------------------------------------------------------------------
    // 2. Change and no-change
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "no-change-exact",
        class: "no-change",
        script: build_script(
            next_seed(),
            "no-change-exact",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 100_000_000 - fee_1in_1out_chg, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x08),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "no-change-dust-absorbed",
        class: "no-change",
        script: build_script(
            next_seed(),
            "no-change-dust-absorbed",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 100_000_000 - fee_1in_1out_chg - 3_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x09),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(1),
        },
    });

    // -----------------------------------------------------------------------
    // 3. Dust edges
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "dust-edge-output-at-threshold",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-output-at-threshold",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": dust_10k, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0a),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "dust-edge-change-at-threshold",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-change-at-threshold",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 100_000_000 - fee_1in_1out_chg - dust_10k, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0b),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "dust-edge-change-one-below",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-change-one-below",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 100_000_000 - fee_1in_1out_chg - (dust_10k - 1), "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0c),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "dust-edge-output-one-below-fail",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-output-one-below-fail",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": dust_10k - 1, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0d)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "Policy",
        },
    });

    list.push(Scenario {
        name: "dust-edge-100k-output-at-threshold",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-100k-output-at-threshold",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg {
                relay_fee: 100_000,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": dust_100k, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0e),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "dust-edge-100k-output-one-below-fail",
        class: "dust-edge",
        script: build_script(
            next_seed(),
            "dust-edge-100k-output-one-below-fail",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg {
                relay_fee: 100_000,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": dust_100k - 1, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x0f)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "Policy",
        },
    });

    // -----------------------------------------------------------------------
    // 4. High-fee guard
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "high-fee-below-guard",
        class: "high-fee",
        script: build_script(
            next_seed(),
            "high-fee-below-guard",
            0,
            false,
            &[f0(200_000_000, 0)],
            OpenCfg {
                relay_fee: 9_000_000,
                allow_high_fees: false,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 50_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x10),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    // 0.2 DCR/kB sits strictly between wallet's 0.1 DCR/kB guard and dcrd's
    // 1.0 DCR/kB maxRelayFeeMultiplier (OQ3).
    list.push(Scenario {
        name: "high-fee-guard-refused",
        class: "high-fee",
        script: build_script(
            next_seed(),
            "high-fee-guard-refused",
            0,
            false,
            &[f0(200_000_000, 0)],
            OpenCfg {
                relay_fee: 20_000_000,
                allow_high_fees: false,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 50_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x11)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "Policy",
        },
    });

    list.push(Scenario {
        name: "high-fee-guard-allowed",
        class: "high-fee",
        script: build_script(
            next_seed(),
            "high-fee-guard-allowed",
            0,
            false,
            &[f0(200_000_000, 0)],
            OpenCfg {
                relay_fee: 20_000_000,
                allow_high_fees: true,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 50_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x12),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    // -----------------------------------------------------------------------
    // 5. Multisig (1-of-2 send, 2-of-3 send, and 1-of-2 redeem)
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "multisig-send-1of2",
        class: "multisig",
        script: build_script(
            next_seed(),
            "multisig-send-1of2",
            0,
            false,
            &[f0(150_000_000, 0)],
            OpenCfg::default(),
            vec![
                json!({
                    "op": "wallet.create_multisig_tx",
                    "account": 0,
                    "amount": 50_000_000,
                    "pubkeys": [{"acct": 0, "branch": 0, "index": 1}, EXTERNAL_PUBKEY],
                    "nrequired": 1,
                    "minconf": 1,
                    "rand": rand_key(0x13),
                    "label": "target"
                }),
                // OQ5 (b): return the published tx so Go's post-send store matches dcr-purse's.
                json!({"op": "wallet.add_transaction", "tx": "target"}),
            ],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.create_multisig_tx",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "multisig-send-2of3",
        class: "multisig",
        script: build_script(
            next_seed(),
            "multisig-send-2of3",
            0,
            false,
            &[f0(200_000_000, 0)],
            OpenCfg::default(),
            vec![
                json!({
                    "op": "wallet.create_multisig_tx",
                    "account": 0,
                    "amount": 80_000_000,
                    "pubkeys": [
                        {"acct": 0, "branch": 0, "index": 1},
                        {"acct": 0, "branch": 0, "index": 2},
                        EXTERNAL_PUBKEY
                    ],
                    "nrequired": 2,
                    "minconf": 1,
                    "rand": rand_key(0x14),
                    "label": "target"
                }),
                json!({"op": "wallet.add_transaction", "tx": "target"}),
            ],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.create_multisig_tx",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    // Multisig redeem: funds a 1-of-2 P2SH output in setup, then prepares
    // and signs a redeem tx at relay_fee 20_000 atoms/kB (above dcrd's 1e4
    // min even under QK-0274's 110-byte sigScript estimate).
    {
        let s = next_seed();
        let hex_byte = |b: u8| format!("{b:02x}").repeat(32);
        let ops = vec![
            json!({"op": "mgr.sync_account_to_addr_index", "account": 0, "branch": 0, "index": 3}),
            json!({"op": "store.extend_main_chain", "label": "b1"}),
            json!({
                "op": "tx.build",
                "label": "fund",
                "inputs": [{"prev": {"tx": hex_byte(s.wrapping_add(0x80)), "index": 0}, "value": 150_010_000}],
                "outputs": [{"value": 150_000_000, "pay": {"acct": 0, "branch": 0, "index": 0}}]
            }),
            json!({"op": "store.insert_mined_tx", "tx": "fund", "block": "b1"}),
            json!({"op": "store.add_credit", "tx": "fund", "index": 0, "account": 0, "block": "b1"}),
            json!({"op": "store.extend_main_chain", "count": TIP_HEIGHT - 2}),
            json!({"op": "store.extend_main_chain", "label": "btip"}),
            json!({"op": "store.update_processed_txs_block_marker", "block": "btip"}),
            json!({"op": "wallet.open", "gap_limit": 20, "backend": "recording", "relay_fee": 20_000}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({
                "op": "wallet.create_multisig_tx",
                "account": 0,
                "amount": 50_000_000,
                "pubkeys": [{"acct": 0, "branch": 0, "index": 1}, EXTERNAL_PUBKEY],
                "nrequired": 1,
                "minconf": 1,
                "rand": rand_key(0x15),
                "label": "msfund"
            }),
            json!({"op": "wallet.add_transaction", "tx": "msfund"}),
            json!({"op": "wallet.close"}),
            json!({
                "op": "tx.build",
                "label": "redeem_in",
                "inputs": [{"prev": {"tx": "msfund", "index": 0}, "value": 50_000_000}],
                "outputs": []
            }),
            json!({"op": "wallet.open", "gap_limit": 20, "backend": "recording", "relay_fee": 20_000}),
            json!({"op": "wallet.unlock", "pass": "private"}),
            json!({"op": "rt.checkpoint", "name": "before"}),
            json!({
                "op": "wallet.prepare_redeem_multisig_out_tx_output",
                "tx": "redeem_in",
                "amount": 50_000_000,
                "script": RECIPIENT_P2PKH_1,
                "label": "redeem_unsigned"
            }),
            json!({
                "op": "wallet.sign_transaction",
                "tx": "redeem_unsigned",
                "label": "target"
            }),
            json!({"op": "wallet.publish_transaction", "tx": "target"}),
            json!({"op": "rt.checkpoint", "name": "after"}),
            json!({"op": "wallet.close"}),
        ];
        list.push(Scenario {
            name: "multisig-redeem-1of2",
            class: "multisig",
            script: json!({
                "format": "purse-opscript 1",
                "name": "phase4 scenario: multisig-redeem-1of2",
                "setup": {
                    "network": "simnet",
                    "seed": hex_byte(s),
                    "pubpass": "public",
                    "privpass": "private",
                    "rand": hex_byte(s.wrapping_add(0x40)),
                    "clock": CLOCK
                },
                "ops": ops
            }),
            outcome: Outcome::Produced {
                op_name: "wallet.sign_transaction",
                treasury: false,
                expect_outputs: Some(1),
                expect_min_inputs: Some(1),
            },
        });
    }

    // -----------------------------------------------------------------------
    // 6. Sweeps
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "sweep-all-unsigned-then-signed",
        class: "sweep",
        script: build_script(
            next_seed(),
            "sweep-all-unsigned-then-signed",
            1,
            false,
            &[
                f_acct(1, 30_000_000, 0),
                f_acct(1, 40_000_000, 1),
                f_acct(1, 50_000_000, 2),
                f_acct(1, 60_000_000, 3),
            ],
            OpenCfg::default(),
            vec![
                json!({
                    "op": "wallet.new_unsigned_transaction",
                    "outputs": [{"value": 10_000_000, "script": RECIPIENT_P2PKH_1}],
                    "relay_fee": MIN_RELAY_FEE,
                    "account": 1,
                    "minconf": 1,
                    "algo": "all",
                    "rand": rand_key(0x16),
                    "label": "unsigned"
                }),
                // OQ4 (b): NewUnsignedTransaction raises last-returned child in dcr-purse.
                json!({
                    "op": "wallet.sync_last_returned_address",
                    "account": 1,
                    "branch": 1,
                    "child": 0
                }),
                json!({
                    "op": "wallet.sign_transaction",
                    "tx": "unsigned",
                    "label": "target"
                }),
            ],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.sign_transaction",
            treasury: false,
            expect_outputs: Some(2),
            expect_min_inputs: Some(4),
        },
    });

    list.push(Scenario {
        name: "sweep-exact-all-to-recipient",
        class: "sweep",
        script: build_script(
            next_seed(),
            "sweep-exact-all-to-recipient",
            0,
            false,
            &[f0(30_000_000, 0), f0(40_000_000, 1), f0(50_000_000, 2)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 120_000_000 - fee_3in_1out_chg, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x17),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(3),
        },
    });

    // -----------------------------------------------------------------------
    // 7. Treasury
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "treasury-add-with-change",
        class: "treasury",
        script: build_script(
            next_seed(),
            "treasury-add-with-change",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs_to_treasury",
                "outputs": [{"value": 50_000_000, "script": TADD_SCRIPT}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x18),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs_to_treasury",
            treasury: true,
            expect_outputs: Some(2),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "treasury-add-no-change",
        class: "treasury",
        script: build_script(
            next_seed(),
            "treasury-add-no-change",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs_to_treasury",
                "outputs": [{"value": 100_000_000 - fee_tadd_chg, "script": TADD_SCRIPT}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x19),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.send_outputs_to_treasury",
            treasury: true,
            expect_outputs: Some(1),
            expect_min_inputs: Some(1),
        },
    });

    // -----------------------------------------------------------------------
    // 8. Consolidations
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "consolidation-default-change",
        class: "consolidation",
        script: build_script(
            next_seed(),
            "consolidation-default-change",
            0,
            false,
            &[
                f0(20_000_000, 0),
                f0(30_000_000, 1),
                f0(40_000_000, 2),
                f0(50_000_000, 3),
            ],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.consolidate",
                "inputs": 10,
                "account": 0,
                "rand": rand_key(0x1a),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.consolidate",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(4),
        },
    });

    list.push(Scenario {
        name: "consolidation-to-address-capped",
        class: "consolidation",
        script: build_script(
            next_seed(),
            "consolidation-to-address-capped",
            0,
            false,
            &[
                f0(20_000_000, 0),
                f0(30_000_000, 1),
                f0(40_000_000, 2),
                f0(50_000_000, 3),
            ],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.consolidate",
                "inputs": 2,
                "account": 0,
                "address": {"acct": 0, "branch": 0, "index": 0},
                "rand": rand_key(0x1b),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.consolidate",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(2),
        },
    });

    // -----------------------------------------------------------------------
    // 9. Individual splits
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "split-signed-with-change",
        class: "individual-split",
        script: build_script(
            next_seed(),
            "split-signed-with-change",
            0,
            false,
            &[f0(150_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.individual_split",
                "count": 3,
                "source_account": 0,
                "minconf": 1,
                "ticket_price": 20_000_000,
                "rand": rand_key(0x1c),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.individual_split",
            treasury: false,
            expect_outputs: Some(4),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "split-signed-no-change",
        class: "individual-split",
        script: build_script(
            next_seed(),
            "split-signed-no-change",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.individual_split",
                "count": 1,
                "source_account": 0,
                "minconf": 1,
                "needed": 100_000_000 - fee_1in_1out_chg,
                "rand": rand_key(0x1d),
                "label": "target"
            })],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.individual_split",
            treasury: false,
            expect_outputs: Some(1),
            expect_min_inputs: Some(1),
        },
    });

    list.push(Scenario {
        name: "split-unsigned-then-signed",
        class: "individual-split",
        script: build_script(
            next_seed(),
            "split-unsigned-then-signed",
            0,
            false,
            &[f0(120_000_000, 0)],
            OpenCfg::default(),
            vec![
                json!({
                    "op": "wallet.individual_split",
                    "count": 2,
                    "source_account": 0,
                    "minconf": 1,
                    "dont_sign_tx": true,
                    "ticket_price": 25_000_000,
                    "rand": rand_key(0x1e),
                    "label": "unsigned"
                }),
                // QK-0272 + OQ4 (b): dcr-purse wrote change child 1 and marked it returned.
                json!({
                    "op": "wallet.sync_last_returned_address",
                    "account": 0,
                    "branch": 1,
                    "child": 1
                }),
                json!({
                    "op": "wallet.sign_transaction",
                    "tx": "unsigned",
                    "label": "target"
                }),
            ],
        ),
        outcome: Outcome::Produced {
            op_name: "wallet.sign_transaction",
            treasury: false,
            expect_outputs: Some(3),
            expect_min_inputs: Some(1),
        },
    });

    // -----------------------------------------------------------------------
    // 10. Failed sends
    // -----------------------------------------------------------------------
    list.push(Scenario {
        name: "failed-send-insufficient-balance",
        class: "failed-send",
        script: build_script(
            next_seed(),
            "failed-send-insufficient-balance",
            0,
            false,
            &[f0(50_000_000, 0)],
            OpenCfg::default(),
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 80_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x1f)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "InsufficientBalance",
        },
    });

    list.push(Scenario {
        name: "failed-send-locked-wallet",
        class: "failed-send",
        script: build_script(
            next_seed(),
            "failed-send-locked-wallet",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg {
                unlock: false,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 30_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 1,
                "rand": rand_key(0x20)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "Locked",
        },
    });

    list.push(Scenario {
        name: "failed-send-refused-publish",
        class: "failed-send",
        script: build_script(
            next_seed(),
            "failed-send-refused-publish",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![
                json!({"op": "wallet.backend_fail_publish", "kind": "Protocol", "text": "rejected by peer"}),
                json!({
                    "op": "wallet.send_outputs",
                    "outputs": [{"value": 30_000_000, "script": RECIPIENT_P2PKH_1}],
                    "account": 0,
                    "minconf": 1,
                    "rand": rand_key(0x21)
                }),
            ],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "Protocol",
        },
    });

    list.push(Scenario {
        name: "failed-send-all-locked",
        class: "failed-send",
        script: build_script(
            next_seed(),
            "failed-send-all-locked",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg::default(),
            vec![
                json!({"op": "wallet.lock_outpoint", "outpoint": {"tx": "fund", "index": 0}}),
                json!({
                    "op": "wallet.send_outputs",
                    "outputs": [{"value": 30_000_000, "script": RECIPIENT_P2PKH_1}],
                    "account": 0,
                    "minconf": 1,
                    "rand": rand_key(0x22)
                }),
            ],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "InsufficientBalance",
        },
    });

    list.push(Scenario {
        name: "failed-send-minconf",
        class: "failed-send",
        script: build_script(
            next_seed(),
            "failed-send-minconf",
            0,
            false,
            &[f0(100_000_000, 0)],
            OpenCfg {
                tip_blocks: 2,
                ..OpenCfg::default()
            },
            vec![json!({
                "op": "wallet.send_outputs",
                "outputs": [{"value": 30_000_000, "script": RECIPIENT_P2PKH_1}],
                "account": 0,
                "minconf": 6,
                "rand": rand_key(0x23)
            })],
        ),
        outcome: Outcome::Failed {
            op_name: "wallet.send_outputs",
            err_kind: "InsufficientBalance",
        },
    });

    list
}

/// Extracts the serialized transaction hex from a successful op record.
fn extract_tx_hex(rec: &Value, op_name: &str, scenario_name: &str) -> String {
    let ok = rec
        .get("ok")
        .unwrap_or_else(|| panic!("{scenario_name}: {op_name} failed: {rec}"));
    if let Some(tx) = ok.get("tx").and_then(Value::as_str) {
        return tx.to_owned();
    }
    if let Some(tx) = ok
        .get("published")
        .and_then(Value::as_array)
        .and_then(|calls| calls.first())
        .and_then(Value::as_array)
        .and_then(|txs| txs.first())
        .and_then(Value::as_str)
    {
        return tx.to_owned();
    }
    panic!("{scenario_name}: no transaction hex in {op_name} result: {rec}");
}

/// Extracts the scenario's target record, verifies the expected outcome, and
/// builds a [`MempoolCase`] when the scenario produced a transaction.
fn verify_and_extract_case(scenario: &Scenario, results: &[Value]) -> Option<MempoolCase> {
    let ops = scenario.script["ops"].as_array().expect("ops");
    assert_eq!(ops.len(), results.len(), "{}: record count", scenario.name);

    // Collect every transaction produced or built in the script by its hash so
    // we can assemble the exact funding transactions needed by `target`.
    let mut tx_by_hash: BTreeMap<Hash, (i64, String)> = BTreeMap::new();
    for (op, rec) in ops.iter().zip(results) {
        let Some(ok) = rec.get("ok") else {
            continue;
        };
        let op_str = op["op"].as_str().unwrap_or("");
        let tx_hex = match op_str {
            "tx.build"
            | "wallet.create_multisig_tx"
            | "wallet.individual_split"
            | "wallet.sign_transaction" => ok.get("tx").and_then(Value::as_str),
            "wallet.send_outputs" | "wallet.send_outputs_to_treasury" | "wallet.consolidate" => ok
                .get("published")
                .and_then(Value::as_array)
                .and_then(|calls| calls.first())
                .and_then(Value::as_array)
                .and_then(|txs| txs.first())
                .and_then(Value::as_str),
            _ => None,
        };
        if let Some(hex_str) = tx_hex {
            let raw = unhex(hex_str);
            let (msg, _) = MsgTx::from_bytes(&raw).expect("valid tx");
            let height = if op_str == "tx.build" {
                FUNDING_HEIGHT
            } else {
                // Chained funding (e.g. msfund in multisig-redeem-1of2).
                FUNDING_HEIGHT + 1
            };
            tx_by_hash
                .entry(msg.tx_hash())
                .or_insert_with(|| (height, hex_str.to_owned()));
        }
    }

    match &scenario.outcome {
        Outcome::Failed { op_name, err_kind } => {
            let idx = ops
                .iter()
                .rposition(|o| o["op"] == *op_name)
                .unwrap_or_else(|| panic!("{}: missing {op_name}", scenario.name));
            let err = results[idx].get("err").unwrap_or_else(|| {
                panic!("{}: expected error, got {}", scenario.name, results[idx])
            });
            assert_eq!(
                err["kind"].as_str(),
                Some(*err_kind),
                "{}: error kind mismatch: {}",
                scenario.name,
                results[idx]
            );
            None
        }
        Outcome::Produced {
            op_name,
            treasury,
            expect_outputs,
            expect_min_inputs,
        } => {
            let idx = ops
                .iter()
                .rposition(|o| o["op"] == *op_name && o.get("label") == Some(&json!("target")))
                .unwrap_or_else(|| panic!("{}: missing labeled target {op_name}", scenario.name));
            let tx_hex = extract_tx_hex(&results[idx], op_name, scenario.name);
            let raw = unhex(&tx_hex);
            let (tx, consumed) = MsgTx::from_bytes(&raw)
                .unwrap_or_else(|e| panic!("{}: decode tx: {e}", scenario.name));
            assert_eq!(consumed, raw.len(), "{}: trailing tx bytes", scenario.name);
            assert!(
                tx.ser_type == TxSerializeType::Full,
                "{}: expected full tx serialization",
                scenario.name
            );
            if let Some(want_outs) = expect_outputs {
                assert_eq!(
                    tx.tx_out.len(),
                    *want_outs,
                    "{}: output count",
                    scenario.name
                );
            }
            if let Some(min_ins) = expect_min_inputs {
                assert!(
                    tx.tx_in.len() >= *min_ins,
                    "{}: expected at least {min_ins} inputs, got {}",
                    scenario.name,
                    tx.tx_in.len()
                );
            }

            // Collect deduplicated funding txs referenced by `tx`'s inputs.
            let mut funding = Vec::new();
            let mut seen_funding = BTreeSet::new();
            let mut funding_msgs: BTreeMap<Hash, MsgTx> = BTreeMap::new();
            for input in &tx.tx_in {
                let h = input.previous_out_point.hash;
                let (f_height, f_hex) = tx_by_hash.get(&h).unwrap_or_else(|| {
                    panic!("{}: missing funding tx {h} for input", scenario.name)
                });
                if seen_funding.insert(h) {
                    funding.push((*f_height, f_hex.clone()));
                    let (fmsg, _) = MsgTx::from_bytes(&unhex(f_hex)).expect("funding tx");
                    funding_msgs.insert(h, fmsg);
                }
            }

            // Local sanity checks: script verification + fee bounds + dust.
            verify_produced_tx_locally(scenario.name, &tx, &funding_msgs, *treasury);

            Some(MempoolCase {
                name: scenario.name.to_owned(),
                class: scenario.class.to_owned(),
                scenario: scenario.script["name"].as_str().expect("name").to_owned(),
                treasury: *treasury,
                tip_height: TIP_HEIGHT,
                funding,
                tx: tx_hex,
                allow_high_fees: false,
            })
        }
    }
}

/// Verifies every input script of `tx` against its funding outputs using
/// `dcroxide_txscript::Engine`, checks input value sums, fee bounds (`1e4` to
/// `1e8` atoms/kB), and checks that no non-OP_RETURN/non-TADD output is dust.
fn verify_produced_tx_locally(
    name: &str,
    tx: &MsgTx,
    funding: &BTreeMap<Hash, MsgTx>,
    treasury: bool,
) {
    let mut flags = ScriptFlags::DISCOURAGE_UPGRADABLE_NOPS
        .union(ScriptFlags::VERIFY_CLEAN_STACK)
        .union(ScriptFlags::VERIFY_CHECK_LOCK_TIME_VERIFY)
        .union(ScriptFlags::VERIFY_CHECK_SEQUENCE_VERIFY);
    if treasury {
        flags = flags.union(ScriptFlags::VERIFY_TREASURY);
    }
    let mut total_in: i64 = 0;
    for (idx, input) in tx.tx_in.iter().enumerate() {
        let prev_tx = funding
            .get(&input.previous_out_point.hash)
            .unwrap_or_else(|| panic!("{name}: input {idx} missing funding tx"));
        let out_idx = usize::try_from(input.previous_out_point.index).expect("out index");
        let prev_out = prev_tx
            .tx_out
            .get(out_idx)
            .unwrap_or_else(|| panic!("{name}: input {idx} outpoint index {out_idx} out of range"));
        total_in += prev_out.value;

        let mut vm = Engine::new(&prev_out.pk_script, tx, idx, flags, prev_out.version)
            .unwrap_or_else(|e| panic!("{name}: input {idx}: Engine::new: {e}"));
        vm.execute()
            .unwrap_or_else(|e| panic!("{name}: input {idx}: script failed: {e}"));
    }

    let mut total_out: i64 = 0;
    for (i, out) in tx.tx_out.iter().enumerate() {
        assert!(out.value >= 0, "{name}: output {i} negative value");
        total_out += out.value;
        // Skip OP_RETURN (0x6a) and OP_TADD (0xc1) for standard dust check.
        let is_op_return = out.pk_script.first() == Some(&0x6a);
        let is_tadd = out.pk_script.as_slice() == [0xc1];
        if !is_op_return && !is_tadd {
            let slen = i64::try_from(out.pk_script.len()).expect("script len");
            assert!(
                !is_dust_amount(Amount(out.value), slen, Amount(MIN_RELAY_FEE)),
                "{name}: output {i} ({} atoms, len {}) is dust at min relay fee",
                out.value,
                out.pk_script.len()
            );
        }
    }

    let fee = total_in - total_out;
    let size = i64::try_from(tx.serialize().len()).expect("tx size");
    let min_fee = fee_for_serialize_size(Amount(MIN_RELAY_FEE), size).0;
    let max_fee = fee_for_serialize_size(Amount(MAX_RELAY_FEE), size).0;
    assert!(
        fee >= min_fee,
        "{name}: fee {fee} below dcrd min relay fee {min_fee} for {size} bytes"
    );
    assert!(
        fee <= max_fee,
        "{name}: fee {fee} exceeds dcrd max relay fee {max_fee} for {size} bytes"
    );
}

/// Serializes `cases` into the exact `tools/mempoolgen` case-file format
/// (`# entries: N`, `# body-sha256: hex`, one JSON line per case).
fn format_cases_file(cases: &[MempoolCase]) -> String {
    let mut body = String::new();
    let mut hasher = Sha256::new();
    for c in cases {
        let funding: Vec<Value> = c
            .funding
            .iter()
            .map(|(h, tx)| json!({"height": h, "tx": tx}))
            .collect();
        let line = serde_json::to_string(&json!({
            "allow_high_fees": c.allow_high_fees,
            "class": c.class,
            "funding": funding,
            "name": c.name,
            "scenario": c.scenario,
            "tip_height": c.tip_height,
            "treasury": c.treasury,
            "tx": c.tx,
        }))
        .expect("json");
        body.push_str(&line);
        body.push('\n');
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    let body_hash = hex(&hasher.finalize());
    let mut out = String::new();
    let _ = writeln!(out, "# Phase 4 exit scenario corpus mempool cases.");
    let _ = writeln!(out, "#");
    let _ = writeln!(
        out,
        "# Produced transactions from crates/purse-udb/tests/phase4_scenarios.rs"
    );
    let _ = writeln!(
        out,
        "# (brief Phase 4 exit, slice P10), verified byte-identical between"
    );
    let _ = writeln!(
        out,
        "# dcr-purse and Go oprunner at dcrwallet {DCRWALLET_PARITY_COMMIT} ({REFERENCE_GO})."
    );
    let _ = writeln!(
        out,
        "# Every line matches tools/mempoolgen/verdicts_export_test.go's case schema"
    );
    let _ = writeln!(
        out,
        "# for P11b (dcrd 46e9df48109a, dcrd release-v2.1.7, and dcroxide-mempool)."
    );
    let _ = writeln!(
        out,
        "# Regenerate: PURSE_UDB_REGEN=1 PURSE_REQUIRE_ORACLE=1 cargo test -p purse-udb \\"
    );
    let _ = writeln!(
        out,
        "#   --test phase4_scenarios -- --ignored regenerate_phase4_mempool_cases"
    );
    let _ = writeln!(out, "# entries: {}", cases.len());
    let _ = writeln!(out, "# body-sha256: {body_hash}");
    out.push_str(&body);
    out
}

/// Runs every scenario on the Rust runner alone and returns the extracted
/// mempool cases.
fn run_all_rust() -> (Vec<Scenario>, Vec<MempoolCase>) {
    let all = scenarios();
    let mut cases = Vec::new();
    for sc in &all {
        let dir = scratch(&format!("p4-{}", sc.name));
        let run = runner::run(&sc.script, &dir)
            .unwrap_or_else(|e| panic!("{}: Rust runner failed: {e}", sc.name));
        let _ = std::fs::remove_dir_all(&dir);
        if let Some(case) = verify_and_extract_case(sc, &run.results) {
            cases.push(case);
        }
    }
    (all, cases)
}

/// Runs every scenario through both Go (`oprunner`) and Rust (`runner`),
/// comparing pre-scenario exports (`before`), every operation record, exact
/// `drawn` byte counts, post-scenario exports (`after` and final), and
/// byte-identical produced transactions.
fn run_all_differential(o: &mut purse_testutil::Oracle) -> Vec<MempoolCase> {
    let all = scenarios();
    let mut cases = Vec::new();
    for sc in &all {
        let dir = scratch(&format!("p4diff-{}", sc.name));
        let (go_res, go_pe) = go_run(o, &sc.script, &dir.join("go"));
        let rust = runner::run(&sc.script, &dir.join("rust"))
            .unwrap_or_else(|e| panic!("{}: Rust runner failed: {e}", sc.name));

        assert_eq!(
            go_res.len(),
            rust.results.len(),
            "{}: record count",
            sc.name
        );
        for (g, r) in go_res.iter().zip(&rust.results) {
            check_record(sc.name, g, r);
        }
        check_wallet_draws(sc.name, &sc.script, &go_res, &rust.results);

        // Compare both pre-scenario (`before`) and post-scenario (`after`)
        // checkpoints, masked and exact, plus final exports.
        let go_cps = go_checkpoints(&go_res, &dir.join("go"));
        assert_eq!(
            go_cps.len(),
            2,
            "{}: expected before and after checkpoints",
            sc.name
        );
        assert_eq!(go_cps[0].0, "before", "{}: before checkpoint", sc.name);
        assert_eq!(go_cps[1].0, "after", "{}: after checkpoint", sc.name);
        compare_checkpoints(sc.name, &go_cps, &rust.checkpoints);
        for ((cp_name, g_pe), (_, r_pe)) in go_cps.iter().zip(&rust.checkpoints) {
            compare_exports_exact(&format!("{}: checkpoint {cp_name}", sc.name), g_pe, r_pe);
        }
        compare_exports(sc.name, &go_pe, &rust.export);
        compare_exports_exact(sc.name, &go_pe, &rust.export);

        let go_case = verify_and_extract_case(sc, &go_res);
        let rust_case = verify_and_extract_case(sc, &rust.results);
        assert_eq!(
            go_case, rust_case,
            "{}: Go and Rust produced different transactions or funding",
            sc.name
        );
        if let Some(case) = rust_case {
            cases.push(case);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    cases
}

/// Phase 4 exit differential: every scenario runs on both Go and Rust from
/// the same operation script with identical randomness and clock, comparing
/// pre-scenario (`before`) exports, every operation record and draw count,
/// byte-identical transactions, and post-scenario (`after` + final) exports,
/// and checking the extracted mempool cases match the frozen file.
#[test]
fn phase4_scenarios_match_go() {
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let cases = run_all_differential(&mut o);
    let rendered = format_cases_file(&cases);
    let path = data_dir().join(CASES_FILE);
    let frozen =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert_eq!(
        rendered, frozen,
        "{CASES_FILE} is out of date; regenerate with PURSE_UDB_REGEN=1"
    );
    eprintln!(
        "phase4 exit differential: {} scenarios ({} produced transactions) match Go byte-for-byte",
        scenarios().len(),
        cases.len()
    );
}

/// Runs without Go: every required class of the brief's Phase 4 exit is
/// covered, every scenario executes cleanly on `purse-wallet`, every produced
/// transaction passes local script execution and simnet fee/dust checks, and
/// the output matches the frozen `phase4_mempool_cases.txt` byte-for-byte.
#[test]
fn phase4_mempool_cases_match_scenarios() {
    let (all, cases) = run_all_rust();

    // Every required class must appear at least once, and every scenario name
    // must be unique.
    let mut seen_names = BTreeSet::new();
    let mut seen_classes = BTreeSet::new();
    for sc in &all {
        assert!(
            seen_names.insert(sc.name),
            "duplicate scenario name: {}",
            sc.name
        );
        seen_classes.insert(sc.class);
    }
    for req in REQUIRED_CLASSES {
        assert!(
            seen_classes.contains(req),
            "missing required Phase 4 class: {req}"
        );
    }
    assert_eq!(all.len(), 35, "pinned scenario count");
    assert_eq!(cases.len(), 27, "pinned produced transaction count");

    let rendered = format_cases_file(&cases);
    let path = data_dir().join(CASES_FILE);
    let frozen =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(
        frozen.contains(DCRWALLET_PARITY_COMMIT),
        "{CASES_FILE} must name DCRWALLET_PARITY_COMMIT"
    );
    assert_eq!(
        rendered, frozen,
        "{CASES_FILE} differs from what phase4_scenarios builds"
    );
}

/// Regenerates `tests/data/phase4_mempool_cases.txt` after verifying every
/// scenario against Go (`oprunner`).
#[test]
#[ignore = "regenerates tests/data/phase4_mempool_cases.txt from the Go oracle"]
fn regenerate_phase4_mempool_cases() {
    if std::env::var_os("PURSE_UDB_REGEN").is_none() {
        eprintln!("set PURSE_UDB_REGEN=1 to regenerate");
        return;
    }
    let Some(mut o) = oracle_or_skip("oprunner") else {
        return;
    };
    let cases = run_all_differential(&mut o);
    let rendered = format_cases_file(&cases);
    let path = data_dir().join(CASES_FILE);
    std::fs::write(&path, rendered).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
    eprintln!(
        "wrote {} ({} produced transactions from {} scenarios)",
        path.display(),
        cases.len(),
        scenarios().len()
    );
}

/// Returns the non-comment, non-empty body lines and their SHA-256 hex digest,
/// matching `tools/mempoolgen/verdicts_export_test.go`'s `purseBody`.
fn vector_body(text: &str) -> (Vec<&str>, String) {
    let mut lines = Vec::new();
    let mut hasher = Sha256::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines.push(line);
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    (lines, hex(&hasher.finalize()))
}

/// Returns the trimmed value of the first comment line starting with `key`.
fn vector_header<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
        .unwrap_or_else(|| panic!("missing header {key:?}"))
}

/// Checks that both frozen `dcrd` mempool verdict files (`46e9df48109a` and
/// `release-v2.1.7`) match `phase4_mempool_cases.txt` (cases body digest,
/// entry count, body digest, case order, dcrd transaction hash) and that
/// every one of the 27 produced transactions is `"accepted"`.
#[test]
fn phase4_mempool_verdicts_all_accepted() {
    let cases_text = std::fs::read_to_string(data_dir().join(CASES_FILE))
        .unwrap_or_else(|e| panic!("read {CASES_FILE}: {e}"));
    let (case_lines, cases_hash) = vector_body(&cases_text);
    assert_eq!(case_lines.len(), 27, "pinned produced transaction count");
    assert_eq!(
        vector_header(&cases_text, "# body-sha256:"),
        cases_hash,
        "{CASES_FILE}: body-sha256"
    );

    let cases: Vec<Value> = case_lines
        .iter()
        .map(|l| serde_json::from_str(l).expect("case json"))
        .collect();

    for (verdicts_file, rev_tag) in [
        (VERDICTS_46E9DF48_FILE, "commit 46e9df48109a"),
        (VERDICTS_V217_FILE, "release-v2.1.7 (e07b56553d6d)"),
    ] {
        let verdicts_text = std::fs::read_to_string(data_dir().join(verdicts_file))
            .unwrap_or_else(|e| panic!("read {verdicts_file}: {e}"));
        assert!(
            verdicts_text.contains(rev_tag),
            "{verdicts_file}: header must name {rev_tag:?}"
        );
        assert_eq!(
            vector_header(&verdicts_text, "# cases-body-sha256:"),
            cases_hash,
            "{verdicts_file}: cases-body-sha256 mismatch"
        );
        let (verdict_lines, verdicts_hash) = vector_body(&verdicts_text);
        assert_eq!(
            vector_header(&verdicts_text, "# entries:"),
            verdict_lines.len().to_string(),
            "{verdicts_file}: entries header"
        );
        assert_eq!(
            vector_header(&verdicts_text, "# body-sha256:"),
            verdicts_hash,
            "{verdicts_file}: body-sha256"
        );
        assert_eq!(
            verdict_lines.len(),
            cases.len(),
            "{verdicts_file}: one verdict per case"
        );
        for (c, vline) in cases.iter().zip(&verdict_lines) {
            let v: Value = serde_json::from_str(vline).expect("verdict json");
            assert_eq!(v["name"], c["name"], "{verdicts_file}: order mismatch");
            let (tx, _) = MsgTx::from_bytes(&unhex(c["tx"].as_str().expect("tx"))).expect("tx");
            assert_eq!(
                v["hash"].as_str(),
                Some(tx.tx_hash().to_string().as_str()),
                "{verdicts_file}: dcrd hash for {}",
                c["name"]
            );
            assert_eq!(
                v["verdict"].as_str(),
                Some("accepted"),
                "{verdicts_file}: case {} was not accepted: {v}",
                c["name"]
            );
        }
        eprintln!(
            "{verdicts_file}: all {} Phase 4 transactions accepted ({rev_tag})",
            cases.len()
        );
    }
}

fn reproduce_dcrd_verdicts(env_var: &str, verdicts_file: &str, label: &str) {
    let dcrd = std::env::var_os(env_var).unwrap_or_else(|| {
        panic!("set {env_var} to a dcrd tree at {label} (tools/mempoolgen/fetch.sh)")
    });
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(verdicts_file);
    let status = std::process::Command::new("sh")
        .arg(root.join("tools/mempoolgen/run.sh"))
        .arg(dcrd)
        .arg(data_dir().join(CASES_FILE))
        .arg(&out)
        .status()
        .expect("run tools/mempoolgen/run.sh");
    assert!(status.success(), "run.sh ({label}): {status}");
    let fresh = std::fs::read_to_string(&out).expect("read fresh verdicts");
    let frozen = std::fs::read_to_string(data_dir().join(verdicts_file))
        .unwrap_or_else(|e| panic!("read {verdicts_file}: {e}"));
    assert_eq!(
        fresh, frozen,
        "run.sh ({label}) verdicts differ from tests/data/{verdicts_file}"
    );
    eprintln!("{verdicts_file}: reproduced byte-for-byte by run.sh ({label})");
}

#[test]
#[ignore = "needs Go and a dcrd tree at 46e9df48109a in PURSE_MEMPOOL_DCRD"]
fn phase4_mempool_verdicts_46e9df48_reproduce() {
    reproduce_dcrd_verdicts("PURSE_MEMPOOL_DCRD", VERDICTS_46E9DF48_FILE, "46e9df48109a");
}

#[test]
#[ignore = "needs Go and a dcrd tree at release-v2.1.7 in PURSE_MEMPOOL_DCRD_V217"]
fn phase4_mempool_verdicts_v2_1_7_reproduce() {
    reproduce_dcrd_verdicts(
        "PURSE_MEMPOOL_DCRD_V217",
        VERDICTS_V217_FILE,
        "release-v2.1.7",
    );
}
