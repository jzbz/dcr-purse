// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session's legacy multisig and consolidation paths and the
//! multisig output helpers of the Rust runner (ADR-0002, addendum "The
//! wallet's multisig and consolidation paths"), over `purse-wallet`'s
//! `create_multisig_tx_with`, `consolidate_with`,
//! `fetch_p2sh_multisig_output` and `prepare_redeem_multisig_out_tx_output`,
//! with Go's arguments and result shapes
//! (`tools/oracle/cmd/oprunner/ops_wallet_multisig.go`).
//!
//! Each of the four takes the optional `rand` key: the runner's shared
//! stream restarts under it right before the call, as Go's injected stream
//! does, and the call draws from that one stream, so the selection's draws
//! and the address manager's (the imported multisig script's seal) come in
//! Go's order, every byte added to `drawn`. `wallet.create_multisig_tx` is
//! in `RANDOM_OPS` (`compare.rs`): its record and `drawn` are compared
//! exactly. The record paths' received time is the injected clock.
//!
//! `wallet.backend_fail_filter_load` calls nothing in the wallet: it queues
//! a failure for a later `LoadTxFilter` call
//! ([`ScriptedBackend::script_load_tx_filter`]), as Go's runner queues one
//! on its recording backend.
//!
//! Neither path sends a notification (QK-0794: Go's `txToMultisig` and
//! `compressWallet` record through `insertIntoTxMgr`, not
//! `processTransactionRecord`, and so does `purse-wallet`): the runner
//! holds every call to none.
//!
//! `purse-wallet` departs from Go's control flow on two points (OQ5 (b),
//! OQ7 (c); PARITY.md): a successful multisig send records its transaction
//! and credits, and a failure after either publish commits the write
//! transaction. The records are the same on both sides; the stores differ,
//! and the scripts and tests of `tests/oracle.rs` state or show it.
//!
//! [`ScriptedBackend::script_load_tx_filter`]: purse_wallet::ScriptedBackend::script_load_tx_filter

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{self, Address};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Op, e};
use purse_store::ReadTx;
use purse_testutil::hex;
use purse_testutil::serde_json::{Value, json};
use purse_wallet::{BlockIdentity, Ctx, P2shMultiSigOutput};

use super::sendops::{Mark, Notified, hash_str, queued_failure};
use super::txops::outpoint_value;
use super::{Args, OpResult, Runner, fault, resolve_err, source};

/// This module's operations.
pub const MULTISIG_OPS: &[&str] = &[
    "wallet.create_multisig_tx",
    "wallet.consolidate",
    "wallet.fetch_p2sh_multisig_output",
    "wallet.prepare_redeem_multisig_out_tx_output",
    "wallet.backend_fail_filter_load",
];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    MULTISIG_OPS.contains(&name)
}

/// Go's `p2shMultisigOutputValue`.
fn p2sh_multisig_output_value(m: &P2shMultiSigOutput) -> Value {
    json!({
        "outpoint": outpoint_value(&m.out_point),
        "amount": m.output_amount.0,
        "block": {"hash": hash_str(&m.containing_block.hash), "height": m.containing_block.height},
        "address": m.p2sh_address.encode(),
        "redeemscript": hex(&m.redeem_script),
        "m": m.m,
        "n": m.n,
        "redeemer": m.redeemer.map(|r| json!({"hash": hash_str(&r.tx_hash), "index": r.input_index})),
    })
}

/// A `pubkeys` entry: a key given as hex, or a derived reference.
enum PubKeyArg {
    Hex(Vec<u8>),
    Derived { acct: u32, branch: u32, index: u32 },
}

impl Runner {
    /// Go's `streamKey` for this module and `runner/splitops.rs`: with
    /// `rand`, the runner's shared stream restarts under it (Go's
    /// `rand.Reseed`, right before the call), so whatever the call draws,
    /// the address manager included, comes from it.
    pub(super) fn restart_stream(&mut self, a: &Args<'_>) -> Result<(), String> {
        if a.has("rand") {
            let k: [u8; 32] = a
                .hex("rand")?
                .try_into()
                .map_err(|_| fault(format!("{}: rand must be 32 bytes of hex", a.op)))?;
            self.put_stream(dcroxide_crypto::rand::Prng::from_seed(k));
        }
        Ok(())
    }

    /// Go's `sessionPubKeys`: every entry read, then each derived one
    /// resolved through the account's extended public key, read as Go's
    /// `Wallet.AccountXpub` reads it.
    fn session_pub_keys(&self, a: &Args<'_>) -> Result<Result<Vec<Vec<u8>>, AnyError>, String> {
        let list = a
            .value("pubkeys")?
            .as_array()
            .ok_or_else(|| fault(format!("{}: pubkeys must be a list", a.op)))?;
        let mut args = Vec::with_capacity(list.len());
        for (i, v) in list.iter().enumerate() {
            let what = format!("{} pubkeys {i}", a.op);
            if let Some(s) = v.as_str() {
                if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(fault(format!("{what}: not hex")));
                }
                args.push(PubKeyArg::Hex(purse_testutil::unhex(s)));
                continue;
            }
            let bad = || {
                fault(format!(
                    "{what}: a public key is hex or {{acct, branch, index}}"
                ))
            };
            let o = v.as_object().ok_or_else(bad)?;
            if o.keys()
                .any(|k| !["acct", "branch", "index"].contains(&k.as_str()))
            {
                return Err(bad());
            }
            let num = |k: &str| {
                o.get(k)
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(bad)
            };
            args.push(PubKeyArg::Derived {
                acct: num("acct")?,
                branch: num("branch")?,
                index: num("index")?,
            });
        }
        let mut keys = Vec::with_capacity(args.len());
        for (i, arg) in args.into_iter().enumerate() {
            match arg {
                PubKeyArg::Hex(k) => keys.push(k),
                PubKeyArg::Derived {
                    acct,
                    branch,
                    index,
                } => {
                    let what = format!("{} pubkeys {i}", a.op);
                    match self.session_pub_key(acct, branch, index, &what) {
                        Ok(k) => keys.push(k),
                        Err(err) => return Ok(Err(err)),
                    }
                }
            }
        }
        Ok(Ok(keys))
    }

    /// The compressed public key of child `index` of branch `branch` of
    /// account `acct`'s extended public key.
    fn session_pub_key(
        &self,
        acct: u32,
        branch: u32,
        index: u32,
        what: &str,
    ) -> Result<Vec<u8>, AnyError> {
        let w = self.wallet();
        let xpub = w
            .store()
            .view(|rtx: &ReadTx| {
                let mut r = rtx;
                w.manager().account_extended_pub_key(&mut r, acct)
            })
            .map_err(|err| AnyError::from(e!(Op::new("wallet.AccountXpub"), err)))
            .map_err(|err| resolve_err(what, "AccountXpub", err))?;
        let b = xpub.child(branch).map_err(|err| {
            resolve_err(what, &format!("Child({branch})"), AnyError::foreign(err))
        })?;
        let c = b
            .child(index)
            .map_err(|err| resolve_err(what, &format!("Child({index})"), AnyError::foreign(err)))?;
        Ok(c.serialized_pub_key().to_vec())
    }

    /// `wallet.create_multisig_tx`, Go's `walletCreateMultisigTx`.
    fn create_multisig_tx_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "account",
            "amount",
            "pubkeys",
            "nrequired",
            "minconf",
            "rand",
            "label",
        ])?;
        let account = a.u32("account")?;
        let amount = a.i64("amount")?;
        let n_required = i8::try_from(a.i64("nrequired")?)
            .map_err(|_| fault(format!("{}: argument \"nrequired\" out of range", a.op)))?;
        let min_conf = i32::try_from(a.i64("minconf")?)
            .map_err(|_| fault(format!("{}: minconf must be an int32", a.op)))?;
        let label = self.opt_label(a)?;
        if a.has("rand") {
            a.hex("rand")?;
        }
        let keys = match self.session_pub_keys(a)? {
            Ok(k) => k,
            Err(err) => return Ok(Err(err)),
        };
        let mark = Mark::new(self.session_backend(a.op)?);
        self.restart_stream(a)?;
        let mut rng = source(&self.rng, &self.drawn);
        let refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let r = self.wallet().create_multisig_tx_with(
            &Ctx::background(),
            account,
            Amount(amount),
            &refs,
            n_required,
            min_conf,
            &mut *rng,
            self.clock,
        );
        self.check_notifications(a.op, Some(Notified::Nothing))?;
        let (created, addr, script) = match r {
            Ok(v) => v,
            Err(err) => {
                // Go's lastPublished: the transaction handed to the
                // publish, labelled all the same.
                let handed = mark.calls().pop().and_then(|txs| txs.into_iter().next());
                if let (false, Some(tx)) = (label.is_empty(), handed)
                    && let Err(lerr) = self.label_tx(label, tx)
                {
                    return Ok(Err(lerr));
                }
                return Ok(Err(err));
            }
        };
        let (published, loads) = mark.record();
        let v = json!({
            "tx": hex(&created.msg_tx.serialize()),
            "hash": hash_str(&created.msg_tx.tx_hash()),
            "address": addr.encode(),
            "script": hex(&script),
            "changeaddr": created.change_addr.as_ref().map(Address::encode),
            "changeindex": created.change_index,
            "fee": created.fee.0,
            "published": published,
            "loads": loads,
        });
        if let Err(err) = self.label_tx(label, created.msg_tx) {
            return Ok(Err(err));
        }
        Ok(Ok(v))
    }

    /// `wallet.consolidate`, Go's `walletConsolidate`.
    fn consolidate_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["inputs", "account", "address", "rand", "label"])?;
        let inputs = a.i64("inputs")?;
        let account = a.u32("account")?;
        let label = self.opt_label(a)?;
        if a.has("rand") {
            a.hex("rand")?;
        }
        let addr = if a.has("address") {
            match self.session_addr(a, "address")? {
                Ok(addr) => Some(addr),
                Err(err) => return Ok(Err(err)),
            }
        } else {
            None
        };
        let mark = Mark::new(self.session_backend(a.op)?);
        self.restart_stream(a)?;
        let r = self.wallet().consolidate_with(
            &Ctx::background(),
            inputs,
            account,
            addr.as_ref(),
            self.clock,
        );
        self.check_notifications(a.op, Some(Notified::Nothing))?;
        let hash = match r {
            Ok(h) => h,
            Err(err) => return Ok(Err(err)),
        };
        let (published, loads) = mark.record();
        if !label.is_empty() {
            let tx = mark
                .calls()
                .into_iter()
                .flatten()
                .find(|tx| tx.tx_hash() == hash)
                .ok_or_else(|| {
                    fault(format!(
                        "{}: label: the backend holds no published transaction {}",
                        a.op,
                        hash_str(&hash)
                    ))
                })?;
            if let Err(err) = self.label_tx(label, tx) {
                return Ok(Err(err));
            }
        }
        Ok(Ok(
            json!({"hash": hash_str(&hash), "published": published, "loads": loads}),
        ))
    }

    /// `wallet.fetch_p2sh_multisig_output`, Go's
    /// `walletFetchP2SHMultisigOutput`.
    fn fetch_p2sh_multisig_output_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["outpoint", "rand"])?;
        let op = self.arg_outpoint(a, "outpoint")?;
        self.restart_stream(a)?;
        let r = self.wallet().fetch_p2sh_multisig_output(&op);
        self.check_notifications(a.op, Some(Notified::Nothing))?;
        Ok(r.map(|m| p2sh_multisig_output_value(&m)))
    }

    /// `wallet.prepare_redeem_multisig_out_tx_output`, Go's
    /// `walletPrepareRedeemMultisigOutTxOutput`: the output given carries
    /// only the amount, the one field the function reads.
    fn prepare_redeem_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["tx", "amount", "pay", "script", "rand", "label"])?;
        let s = a.str("tx")?;
        let mut tx = self
            .txs
            .get(s)
            .map(|rec| rec.msg_tx().clone())
            .ok_or_else(|| fault(format!("{}: unknown transaction label {s:?}", a.op)))?;
        let amount = a.i64("amount")?;
        let label = self.opt_label(a)?;
        if a.has("rand") {
            a.hex("rand")?;
        }
        if a.has("pay") == a.has("script") {
            return Err(fault(format!("{}: needs exactly one of pay, script", a.op)));
        }
        let pk_script = if a.has("pay") {
            match self.session_addr(a, "pay")? {
                Ok(addr) => addr.payment_script().1,
                Err(err) => return Ok(Err(err)),
            }
        } else {
            a.hex("script")?
        };
        self.restart_stream(a)?;
        // Go's P2SHMultiSigOutput{OutputAmount: amount}: every other field
        // its zero value, which the function does not read.
        let output = P2shMultiSigOutput {
            out_point: dcroxide_wire::OutPoint {
                hash: Hash([0; 32]),
                index: 0,
                tree: 0,
            },
            output_amount: Amount(amount),
            containing_block: BlockIdentity {
                hash: Hash([0; 32]),
                height: 0,
            },
            p2sh_address: stdaddr::new_address_script_hash_v0_from_hash(&[0; 20], &self.chain)
                .map_err(|err| fault(format!("{}: {err}", a.op)))?,
            redeem_script: Vec::new(),
            m: 0,
            n: 0,
            redeemer: None,
        };
        let r = self
            .wallet()
            .prepare_redeem_multisig_out_tx_output(&mut tx, &output, &pk_script);
        self.check_notifications(a.op, Some(Notified::Nothing))?;
        if let Err(err) = r {
            return Ok(Err(err));
        }
        let v = json!({"tx": hex(&tx.serialize())});
        if let Err(err) = self.label_tx(label, tx) {
            return Ok(Err(err));
        }
        Ok(Ok(v))
    }

    /// `wallet.backend_fail_filter_load`, Go's
    /// `walletBackendFailFilterLoad`.
    fn backend_fail_filter_load_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let fail = queued_failure(a)?;
        if let Err(err) = self.wallet().network_backend() {
            return Ok(Err(err));
        }
        let b = self
            .session_backend(a.op)?
            .expect("a backend NetworkBackend answers with");
        b.script_load_tx_filter(Err(fail));
        Ok(Ok(Value::Null))
    }

    /// Runs one operation of this module.
    pub(super) fn multisig_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        match a.op {
            "wallet.create_multisig_tx" => self.create_multisig_tx_op(a),
            "wallet.consolidate" => self.consolidate_op(a),
            "wallet.fetch_p2sh_multisig_output" => self.fetch_p2sh_multisig_output_op(a),
            "wallet.prepare_redeem_multisig_out_tx_output" => self.prepare_redeem_op(a),
            "wallet.backend_fail_filter_load" => self.backend_fail_filter_load_op(a),
            other => Err(fault(format!("{other} is not a multisig operation"))),
        }
    }
}
