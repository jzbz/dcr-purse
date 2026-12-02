// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session's transaction creation and sends of the Rust runner
//! (ADR-0002, addendum "The wallet's transaction creation and sends"), over
//! `purse-wallet`'s `send_outputs_with`, `send_outputs_to_treasury_with`,
//! `new_unsigned_transaction`, `publish_transaction_received`,
//! `abandon_transaction` and `set_published`, with Go's arguments and result
//! shapes (`tools/oracle/cmd/oprunner/ops_wallet_send.go`).
//!
//! The three authoring operations draw from the runner's stream, restarted
//! under their `rand` argument as Go's injected stream is, every byte added
//! to `drawn`; they are in `RANDOM_OPS` (`compare.rs`), so their records and
//! `drawn` are compared exactly. The record path's received time is the
//! injected clock, the time Go's copy reads through `seam.Now()`.
//!
//! `wallet.backend_published` and `wallet.backend_fail_publish` call nothing
//! in the wallet: the first reports the recording backend's
//! `PublishTransactions` calls since the session's `wallet.open` or the
//! previous report, the second queues a failure for a later call
//! ([`ScriptedBackend::script_publish`]), as Go's runner queues one on its
//! recording backend.
//!
//! The session's [`RecordingSink`] receives the unmined transaction
//! notification of each record and the removed transaction notification of
//! each abandon. Go's runner registers no notification client, so no record
//! shows them (Phase 5 compares them); the runner empties the sink after
//! each operation, so that `wallet.add_transaction`'s check sees its own
//! call's only, and holds a successful send to Go's control flow: exactly
//! one unmined transaction notification, of the sent transaction
//! (`recordAuthoredTx` records every send through
//! `processTransactionRecord`, `wallet/createtx.go:510-540`, which notifies
//! at its end, `wallet/chainntfns.go:658-664`), and a successful abandon to
//! one removed transaction notification of its hash
//! (`wallet/wallet.go:5090`). A breach is a runner fault.
//!
//! [`RecordingSink`]: purse_wallet::RecordingSink

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_wire::{MsgTx, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_store::Hash32;
use purse_testutil::hex;
use purse_testutil::serde_json::{Value, json};
use purse_txauthor::ChangeSource;
use purse_udb::txstore::TxRecord;
use purse_wallet::{
    Ctx, FilterLoad, Notification, OutputSelectionAlgorithm, ScriptedBackend, ScriptedError,
};

use super::txops::{Stream, hs};
use super::walletops::{filter_loads_value, loads_taken};
use super::{Args, KIND_NAMES, OpResult, Runner, fault};

/// This module's operations.
pub const SEND_OPS: &[&str] = &[
    "wallet.send_outputs",
    "wallet.send_outputs_to_treasury",
    "wallet.new_unsigned_transaction",
    "wallet.publish_transaction",
    "wallet.abandon_transaction",
    "wallet.set_published",
    "wallet.backend_published",
    "wallet.backend_fail_publish",
];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    SEND_OPS.contains(&name)
}

/// Go's `scriptChangeSource`, dcrwallet's RPC servers' change source of a
/// fixed script: its size is the script's length.
struct ScriptChange {
    script: Vec<u8>,
    version: u16,
}

impl ChangeSource for ScriptChange {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        Ok((self.script.clone(), self.version))
    }

    fn script_size(&self) -> i64 {
        i64::try_from(self.script.len()).unwrap_or(i64::MAX)
    }
}

/// Where the recording backend's records stood before a call.
pub(super) struct Mark {
    backend: Option<Arc<ScriptedBackend>>,
    published: usize,
    loads: Vec<FilterLoad>,
}

impl Mark {
    pub(super) fn new(backend: Option<Arc<ScriptedBackend>>) -> Mark {
        let (published, loads) = backend
            .as_ref()
            .map(|b| (b.published().len(), b.filter_loads()))
            .unwrap_or_default();
        Mark {
            backend,
            published,
            loads,
        }
    }

    /// The `PublishTransactions` calls since the mark.
    pub(super) fn calls(&self) -> Vec<Vec<MsgTx>> {
        self.backend.as_ref().map_or_else(Vec::new, |b| {
            b.published().into_iter().skip(self.published).collect()
        })
    }

    /// Go's `callRecord`: `published` and `loads` since the mark, both
    /// empty with no backend.
    pub(super) fn record(&self) -> (Value, Value) {
        match &self.backend {
            None => (json!([]), json!([])),
            Some(b) => (
                published_value(&self.calls()),
                filter_loads_value(loads_taken(&self.loads, b.filter_loads())),
            ),
        }
    }
}

/// Go's `publishedValue`: each call as the list of its transactions' hex.
fn published_value(calls: &[Vec<MsgTx>]) -> Value {
    Value::Array(
        calls
            .iter()
            .map(|txs| Value::Array(txs.iter().map(|tx| json!(hex(&tx.serialize()))).collect()))
            .collect(),
    )
}

/// The display form of a hash.
pub(super) fn hash_str(h: &Hash) -> String {
    hs(&Hash32(h.0))
}

impl Runner {
    /// Go's `sessionBackend`: the recording backend `wallet.open`
    /// installed, `None` with no backend; any other is a runner fault.
    pub(super) fn session_backend(&self, op: &str) -> Result<Option<Arc<ScriptedBackend>>, String> {
        let session = self.session.as_ref().expect("a wallet session");
        let Ok(n) = session.wallet.network_backend() else {
            return Ok(None);
        };
        match &session.backend {
            Some(b) if std::ptr::addr_eq(Arc::as_ptr(&n), Arc::as_ptr(b)) => {
                Ok(Some(Arc::clone(b)))
            }
            _ => Err(fault(format!(
                "{op}: a backend wallet.open did not install"
            ))),
        }
    }

    /// Go's `sendOutputs`: the outputs argument, every entry read before a
    /// derived address resolves through the wallet (whose error is the
    /// operation's result).
    fn send_outputs_arg(&self, a: &Args<'_>) -> Result<Result<Vec<TxOut>, AnyError>, String> {
        let list = a
            .value("outputs")?
            .as_array()
            .ok_or_else(|| fault(format!("{}: outputs must be a list", a.op)))?;
        let mut outs = Vec::with_capacity(list.len());
        let mut pays = Vec::new();
        for (i, o) in list.iter().enumerate() {
            let what = format!("{} output {i}", a.op);
            let m = o
                .as_object()
                .ok_or_else(|| fault(format!("{what}: an output is an object")))?;
            for k in m.keys() {
                if !["value", "pay", "script", "version"].contains(&k.as_str()) {
                    return Err(fault(format!("{what}: unknown field {k:?}")));
                }
            }
            let value = match m.get("value") {
                None => 0,
                Some(v) => v
                    .as_i64()
                    .ok_or_else(|| fault(format!("{what}: value must be an integer")))?,
            };
            let version = match m.get("version") {
                None => 0,
                Some(v) => v
                    .as_u64()
                    .and_then(|v| u16::try_from(v).ok())
                    .ok_or_else(|| fault(format!("{what}: version must be a uint16")))?,
            };
            let mut out = TxOut {
                value,
                version,
                pk_script: Vec::new(),
            };
            match (m.get("pay"), m.get("script")) {
                (Some(_), None) => pays.push((i, what)),
                (None, Some(s)) => {
                    let s = s
                        .as_str()
                        .filter(|s| s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or_else(|| fault(format!("{what}: script is not hex")))?;
                    out.pk_script = purse_testutil::unhex(s);
                }
                _ => {
                    return Err(fault(format!(
                        "{what}: an output needs exactly one of pay, script"
                    )));
                }
            }
            outs.push(out);
        }
        for (i, what) in pays {
            let obj = list[i].as_object().expect("checked above");
            let args = Args {
                op: &what,
                map: obj,
            };
            match self.session_addr(&args, "pay")? {
                Ok(addr) => outs[i].pk_script = addr.payment_script().1,
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(Ok(outs))
    }

    /// Go's `optLabel`.
    pub(super) fn opt_label(&self, a: &Args<'_>) -> Result<String, String> {
        let label = if a.has("label") {
            a.str("label")?.to_owned()
        } else {
            String::new()
        };
        if !label.is_empty() && self.txs.contains_key(&label) {
            return Err(fault(format!("{}: label {label:?} already used", a.op)));
        }
        Ok(label)
    }

    /// Go's `labelTx`: `tx` recorded under `label` with the injected clock.
    pub(super) fn label_tx(&mut self, label: String, tx: MsgTx) -> Result<(), AnyError> {
        if label.is_empty() {
            return Ok(());
        }
        let rec = TxRecord::from_msg_tx(tx, self.clock)?;
        self.txs.insert(label, rec);
        Ok(())
    }

    /// Empties the session's sink and holds what it received to `want`,
    /// when given: the notifications Go's control flow sends.
    pub(super) fn check_notifications(
        &self,
        op: &str,
        want: Option<Notified>,
    ) -> Result<(), String> {
        let session = self.session.as_ref().expect("a wallet session");
        let sent = session.sink.take();
        let Some(want) = want else {
            return Ok(());
        };
        let ok = match want {
            Notified::Nothing => sent.is_empty(),
            Notified::Unmined(h) => {
                sent.len() == 1
                    && matches!(&sent[0], Notification::UnminedTransaction(d) if d.record.hash().0 == h.0)
            }
            Notified::Removed(h) => {
                sent.len() == 1
                    && matches!(&sent[0], Notification::RemovedTransaction(x) if *x == h)
            }
        };
        if ok {
            Ok(())
        } else {
            Err(fault(format!(
                "{op}: {} notification(s) sent where Go's control flow sends one ({want:?})",
                sent.len()
            )))
        }
    }

    /// `wallet.send_outputs` and `wallet.send_outputs_to_treasury`, Go's
    /// `walletSend`.
    fn send_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "outputs",
            "account",
            "change_account",
            "minconf",
            "rand",
            "label",
        ])?;
        let treasury = a.op == "wallet.send_outputs_to_treasury";
        let account = a.u32("account")?;
        let change_account = if a.has("change_account") {
            a.u32("change_account")?
        } else {
            account
        };
        let min_conf = i32::try_from(a.i64("minconf")?)
            .map_err(|_| fault(format!("{}: minconf must be an int32", a.op)))?;
        let label = self.opt_label(a)?;
        let outputs = match self.send_outputs_arg(a)? {
            Ok(o) => o,
            Err(err) => return Ok(Err(err)),
        };
        let mark = Mark::new(self.session_backend(a.op)?);
        let mut prng = self.take_stream(a)?;
        let drawn = Arc::clone(&self.drawn);
        let mut s = Stream {
            prng: &mut prng,
            drawn: &drawn,
        };
        let received = self.clock;
        let ctx = Ctx::background();
        let w = self.wallet();
        let r = if treasury {
            w.send_outputs_to_treasury_with(
                &ctx,
                &outputs,
                account,
                change_account,
                min_conf,
                &mut s,
                received,
            )
        } else {
            w.send_outputs_with(
                &ctx,
                &outputs,
                account,
                change_account,
                min_conf,
                &mut s,
                received,
            )
        };
        self.put_stream(prng);
        let hash = match r {
            Ok(h) => h,
            Err(err) => {
                self.check_notifications(a.op, None)?;
                return Ok(Err(err));
            }
        };
        self.check_notifications(a.op, Some(Notified::Unmined(hash)))?;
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

    /// `wallet.new_unsigned_transaction`, Go's
    /// `walletNewUnsignedTransaction`.
    fn new_unsigned_transaction_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "outputs",
            "relay_fee",
            "account",
            "minconf",
            "algo",
            "change",
            "change_script",
            "change_version",
            "change_addr",
            "rand",
            "label",
        ])?;
        let fee = a.i64("relay_fee")?;
        let account = a.u32("account")?;
        let min_conf = i32::try_from(a.i64("minconf")?)
            .map_err(|_| fault(format!("{}: minconf must be an int32", a.op)))?;
        let algo = match a.has("algo").then(|| a.str("algo")).transpose()? {
            None | Some("default") => OutputSelectionAlgorithm::Default,
            Some("all") => OutputSelectionAlgorithm::All,
            Some(_) => return Err(fault(format!("{}: algo must be default or all", a.op))),
        };
        enum Change {
            Default,
            Script(ScriptChange),
            Address,
        }
        let change = match a.has("change").then(|| a.str("change")).transpose()? {
            None | Some("default") => {
                if a.has("change_script") || a.has("change_version") || a.has("change_addr") {
                    return Err(fault(format!(
                        "{}: change_script, change_version and change_addr need change script or address",
                        a.op
                    )));
                }
                Change::Default
            }
            Some("script") => {
                let script = a.hex("change_script")?;
                let version = if a.has("change_version") {
                    u16::try_from(a.u32("change_version")?)
                        .map_err(|_| fault(format!("{}: change_version must be a uint16", a.op)))?
                } else {
                    0
                };
                if a.has("change_addr") {
                    return Err(fault(format!("{}: change_addr needs change address", a.op)));
                }
                Change::Script(ScriptChange { script, version })
            }
            Some("address") => {
                a.value("change_addr")?;
                if a.has("change_script") || a.has("change_version") {
                    return Err(fault(format!(
                        "{}: change_script and change_version need change script",
                        a.op
                    )));
                }
                Change::Address
            }
            Some(_) => {
                return Err(fault(format!(
                    "{}: change must be default, script or address",
                    a.op
                )));
            }
        };
        let label = self.opt_label(a)?;
        let outputs = match self.send_outputs_arg(a)? {
            Ok(o) => o,
            Err(err) => return Ok(Err(err)),
        };
        let mut change = match change {
            Change::Default => None,
            Change::Script(s) => Some(s),
            Change::Address => match self.session_addr(a, "change_addr")? {
                Ok(addr) => {
                    let (version, script) = addr.payment_script();
                    Some(ScriptChange { script, version })
                }
                Err(err) => return Ok(Err(err)),
            },
        };
        let mut prng = self.take_stream(a)?;
        let drawn = Arc::clone(&self.drawn);
        let mut s = Stream {
            prng: &mut prng,
            drawn: &drawn,
        };
        let r = self.wallet().new_unsigned_transaction(
            &outputs,
            Amount(fee),
            account,
            min_conf,
            algo,
            change.as_mut().map(|c| c as &mut dyn ChangeSource),
            None,
            &mut s,
        );
        self.put_stream(prng);
        self.check_notifications(a.op, None)?;
        let atx = match r {
            Ok(atx) => atx,
            Err(err) => return Ok(Err(err)),
        };
        let v = json!({
            "tx": hex(&atx.tx.serialize()),
            "hash": hash_str(&atx.tx.tx_hash()),
            "changeindex": atx.change_index,
            "totalinput": atx.total_input.0,
            "prevscripts": atx.prev_scripts.iter().map(|s| hex(s)).collect::<Vec<_>>(),
            "estimatedsize": atx.estimated_signed_serialize_size,
        });
        if let Err(err) = self.label_tx(label, atx.tx) {
            return Ok(Err(err));
        }
        Ok(Ok(v))
    }

    /// `wallet.publish_transaction`, Go's `walletPublishTransaction`.
    fn publish_transaction_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["tx"])?;
        let s = a.str("tx")?;
        let rec = self
            .txs
            .get(s)
            .cloned()
            .ok_or_else(|| fault(format!("{}: unknown transaction label {s:?}", a.op)))?;
        let n = match self.wallet().network_backend() {
            Ok(n) => n,
            Err(err) => return Ok(Err(err)),
        };
        let mark = Mark::new(self.session_backend(a.op)?);
        let r = self.wallet().publish_transaction_received(
            &Ctx::background(),
            rec.msg_tx(),
            n.as_ref(),
            self.clock,
        );
        self.check_notifications(a.op, None)?;
        Ok(r.map(|hash| {
            let (published, loads) = mark.record();
            json!({"hash": hash_str(&hash), "published": published, "loads": loads})
        }))
    }

    /// `wallet.backend_published`, Go's `walletBackendPublished`.
    fn backend_published_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[])?;
        if let Err(err) = self.wallet().network_backend() {
            return Ok(Err(err));
        }
        let b = self
            .session_backend(a.op)?
            .expect("a backend NetworkBackend answers with");
        let all = b.published();
        let session = self.session.as_mut().expect("a wallet session");
        let calls: Vec<Vec<MsgTx>> = all
            .iter()
            .skip(session.reported_published)
            .cloned()
            .collect();
        session.reported_published = all.len();
        Ok(Ok(published_value(&calls)))
    }

    /// `wallet.backend_fail_publish`, Go's `walletBackendFailPublish`.
    fn backend_fail_publish_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let fail = queued_failure(a)?;
        if let Err(err) = self.wallet().network_backend() {
            return Ok(Err(err));
        }
        let b = self
            .session_backend(a.op)?
            .expect("a backend NetworkBackend answers with");
        b.script_publish(Err(fail));
        Ok(Ok(Value::Null))
    }

    /// Runs one operation of this module.
    pub(super) fn send_ops(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        match a.op {
            "wallet.send_outputs" | "wallet.send_outputs_to_treasury" => self.send_op(a),
            "wallet.new_unsigned_transaction" => self.new_unsigned_transaction_op(a),
            "wallet.publish_transaction" => self.publish_transaction_op(a),
            "wallet.abandon_transaction" => {
                a.check(&["hash"])?;
                let h = self.arg_hash(a, "hash")?;
                let hash = Hash(h.0);
                let r = self.wallet().abandon_transaction(&hash);
                let want = r.is_ok().then_some(Notified::Removed(hash));
                self.check_notifications(a.op, want)?;
                Ok(r.map(|()| Value::Null))
            }
            "wallet.set_published" => {
                a.check(&["hash", "published"])?;
                let h = self.arg_hash(a, "hash")?;
                let published = a
                    .value("published")?
                    .as_bool()
                    .ok_or_else(|| fault(format!("{}: published must be a boolean", a.op)))?;
                Ok(self
                    .wallet()
                    .set_published(&Hash(h.0), published)
                    .map(|()| Value::Null))
            }
            "wallet.backend_published" => self.backend_published_op(a),
            "wallet.backend_fail_publish" => self.backend_fail_publish_op(a),
            other => Err(fault(format!("{other} is not a send operation"))),
        }
    }
}

/// Go's `queuedFailure`: `{kind?, text}`, a kind named as Go names it
/// (`Other` by default).
pub(super) fn queued_failure(a: &Args<'_>) -> Result<ScriptedError, String> {
    a.check(&["kind", "text"])?;
    let kind_name = if a.has("kind") {
        a.str("kind")?
    } else {
        "Other"
    };
    let text = a.str("text")?.to_owned();
    let kind = KIND_NAMES
        .iter()
        .position(|k| *k == kind_name)
        .and_then(|i| Kind::from_code(i64::try_from(i).ok()?))
        .ok_or_else(|| fault(format!("{}: unknown kind {kind_name:?}", a.op)))?;
    Ok(ScriptedError::new(kind, text))
}

/// The notification Go's control flow sends for a successful operation.
#[derive(Clone, Copy, Debug)]
pub(super) enum Notified {
    /// None at all (`runner/msops.rs`: neither the multisig send nor the
    /// consolidation notifies, QK-0794).
    Nothing,
    /// One unmined transaction notification, of this hash.
    Unmined(Hash),
    /// One removed transaction notification, of this hash.
    Removed(Hash),
}
