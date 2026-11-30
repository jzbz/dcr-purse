// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session of the Rust runner (ADR-0002 section 2, "The wallet
//! session", and its addendum "The wallet's configuration, lock state and
//! outpoint locks"), over [`purse_wallet::Wallet`], with Go's arguments,
//! result shapes and session rules (`tools/oracle/cmd/oprunner`:
//! `ops_wallet.go`, `ops_wallet_lock.go`, `script.go`'s `sessionAllows`).
//!
//! `wallet.open` opens a [`Wallet`] over the runner's store with the
//! script's configuration and drops the runner's own [`Manager`]: the two
//! must not run interleaved, as Go's runner closes its copied udb's
//! `Manager` for the session. Until `wallet.close` only the session's
//! operations, `rt.checkpoint` and the clock run; `wallet.close` drops the
//! wallet and opens a [`Manager`] on the same store again (locked, every
//! cache rebuilt), as Go's runner opens its copied udb on the same handle.
//! A failing `wallet.open` is the operation's result and leaves the
//! runner's [`Manager`] open.
//!
//! `wallet.network_backend` reports `"recording"` when the wallet's backend
//! is the [`ScriptedBackend`] `wallet.open` installed, and the wallet's
//! `NoPeers` error when none is set, as Go's runner reports its own
//! recording backend.
//!
//! `wallet.unlock` passes no timeout, as Go's runner passes a nil channel,
//! and its result is the lock state's log lines in order
//! ([`purse_wallet::LockEvent::message`]), which Go's runner reads from the
//! wallet package's logger.
//!
//! The address issuance operations (`wallet.new_external_address`,
//! `wallet.new_internal_address`, `wallet.branch_next_indexes`) come with
//! the address buffers (brief Phase 4, P3); the runner refuses them as it
//! refuses every operation not ported.

use std::sync::{Arc, Mutex, PoisonError};

use purse_dcrutil::Amount;
use purse_errors::AnyError;
use purse_snacl::Limits;
use purse_store::Hash32;
use purse_testutil::serde_json::{Value, json};
use purse_udb::Manager;
use purse_wallet::{Config, LockEvent, ScriptedBackend, Wallet};

use super::txops::hs;
use super::{Args, OpResult, Runner, fault, source};

/// This module's operations, `wallet.open` and `wallet.close` included.
pub const WALLET_OPS: &[&str] = &[
    "wallet.open",
    "wallet.close",
    "wallet.relay_fee",
    "wallet.set_relay_fee",
    "wallet.allows_high_fees",
    "wallet.gap_limit",
    "wallet.initial_height",
    "wallet.watching_only",
    "wallet.network_backend",
    "wallet.unlock",
    "wallet.lock",
    "wallet.locked",
    "wallet.unlock_account",
    "wallet.lock_account",
    "wallet.lock_outpoint",
    "wallet.unlock_outpoint",
    "wallet.locked_outpoint",
    "wallet.reset_locked_outpoints",
    "wallet.locked_outpoints",
];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    WALLET_OPS.contains(&name)
}

/// `wallet.DefaultGapLimit` (`wallet/addresses.go:385`), `wallet.open`'s
/// default gap limit.
const DEFAULT_GAP_LIMIT: u32 = 20;

/// An open wallet session.
pub struct Session {
    wallet: Wallet,
    /// The lock state's log lines since the last `wallet.unlock` began.
    log: Arc<Mutex<Vec<&'static str>>>,
    /// The recording backend `wallet.open` installed, if it was asked
    /// for one: `wallet.network_backend` checks that the wallet's backend
    /// is this one, and the operations that read its records come with
    /// the wallet calls that reach it (brief Phase 4, P3 on).
    backend: Option<Arc<ScriptedBackend>>,
}

/// Go's `sessionAllows`: inside a session, only the session's operations,
/// `rt.checkpoint` and the clock; outside one, no session operation but
/// `wallet.open`.
pub fn session_allows(in_session: bool, name: &str) -> Result<(), String> {
    let session_op = name.starts_with("wallet.") && name != "wallet.open";
    if !in_session {
        if session_op {
            return Err(fault(format!(
                "{name} needs an open wallet session (wallet.open)"
            )));
        }
        return Ok(());
    }
    if session_op || ["rt.checkpoint", "rt.clock_set", "rt.clock_advance"].contains(&name) {
        return Ok(());
    }
    Err(fault(format!(
        "{name} is not allowed inside a wallet session (wallet.close first)"
    )))
}

impl Runner {
    pub(super) fn wallet(&self) -> &Wallet {
        &self.session.as_ref().expect("a wallet session").wallet
    }

    /// Go's `walletOpen`: the options are read (script faults first), then
    /// [`Wallet::open`]; on success the runner's manager is dropped. No
    /// operation observes `account_gap_limit` or `watch_last`, as none on
    /// the Go side can (ADR-0002, addendum of 2026-11-29).
    fn wallet_open(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "gap_limit",
            "relay_fee",
            "allow_high_fees",
            "account_gap_limit",
            "watch_last",
            "backend",
        ])?;
        let opt_u32 =
            |k: &str| -> Result<Option<u32>, String> { a.has(k).then(|| a.u32(k)).transpose() };
        let opt_i64 =
            |k: &str| -> Result<Option<i64>, String> { a.has(k).then(|| a.i64(k)).transpose() };
        let cfg = Config {
            gap_limit: opt_u32("gap_limit")?.unwrap_or(DEFAULT_GAP_LIMIT),
            account_gap_limit: opt_i64("account_gap_limit")?.unwrap_or(0),
            relay_fee: Amount(opt_i64("relay_fee")?.unwrap_or(0)),
            allow_high_fees: match a.map.get("allow_high_fees") {
                None => false,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| fault(format!("{}: allow_high_fees must be a boolean", a.op)))?,
            },
            watch_last: opt_u32("watch_last")?.unwrap_or(0),
        };
        let recording = match a.has("backend").then(|| a.str("backend")).transpose()? {
            None | Some("none") => false,
            Some("recording") => true,
            Some(_) => {
                return Err(fault(format!(
                    "{}: backend must be none or recording",
                    a.op
                )));
            }
        };
        let store = Arc::clone(self.store.as_ref().ok_or_else(|| fault("no store open"))?);
        let rng = source(&mut self.rng, &self.drawn);
        let opened = Wallet::open(
            store,
            self.params.clone(),
            &self.pub_pass,
            cfg,
            rng,
            Limits::DEFAULT,
        );
        Ok(opened.map(|wallet| {
            let log: Arc<Mutex<Vec<&'static str>>> = Arc::default();
            let sink = Arc::clone(&log);
            wallet.set_lock_log(Some(Arc::new(move |ev: LockEvent| {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(ev.message());
            })));
            let backend = recording.then(|| Arc::new(ScriptedBackend::new()));
            if let Some(b) = &backend {
                wallet.set_network_backend(Some(Arc::clone(b) as _));
            }
            drop(self.mgr.take());
            self.session = Some(Session {
                wallet,
                log,
                backend,
            });
            Value::Null
        }))
    }

    /// Go's `walletClose`: the session ends and a manager is opened on the
    /// same store, as Go's `udb.Open` on the same handle. Its failure is
    /// the runner's.
    fn wallet_close(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[])?;
        drop(self.session.take());
        let rng = source(&mut self.rng, &self.drawn);
        let opened = self
            .store()
            .view(|tx| -> Result<Manager, AnyError> {
                let mut r = tx;
                Manager::open(&mut r, &self.chain, &self.pub_pass, rng, Limits::DEFAULT)
            })
            .map_err(|e| {
                fault(format!(
                    "wallet.close: {}",
                    e.render(purse_errors::DAEMON_SEPARATOR)
                ))
            })?;
        self.mgr = Some(opened.with_num_cpu(self.ncpu));
        Ok(Ok(Value::Null))
    }

    /// `wallet.network_backend`: Go's `NetworkBackend` error (kind
    /// `NoPeers`) when no backend is set, and `"recording"` when the
    /// wallet's backend is the one `wallet.open` installed; any other is
    /// a runner fault, as in Go's runner (only `wallet.open` sets one).
    fn wallet_network_backend(&self) -> Result<OpResult, String> {
        let session = self.session.as_ref().expect("a wallet session");
        Ok(match session.wallet.network_backend() {
            Err(err) => Err(err),
            Ok(n) => match &session.backend {
                Some(b) if std::ptr::addr_eq(Arc::as_ptr(&n), Arc::as_ptr(b)) => {
                    Ok(json!("recording"))
                }
                _ => {
                    return Err(fault(
                        "wallet.network_backend: a backend wallet.open did not install",
                    ));
                }
            },
        })
    }

    /// Runs one operation of the wallet session.
    pub(super) fn wallet_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let ok_null = |r: Result<(), AnyError>| r.map(|()| Value::Null);
        Ok(match a.op {
            "wallet.open" => return self.wallet_open(a),
            "wallet.close" => return self.wallet_close(a),
            "wallet.relay_fee" => {
                a.check(&[])?;
                Ok(json!(self.wallet().relay_fee().0))
            }
            "wallet.set_relay_fee" => {
                a.check(&["fee"])?;
                let fee = a.i64("fee")?;
                self.wallet().set_relay_fee(Amount(fee));
                Ok(Value::Null)
            }
            "wallet.allows_high_fees" => {
                a.check(&[])?;
                Ok(json!(self.wallet().allows_high_fees()))
            }
            "wallet.gap_limit" => {
                a.check(&[])?;
                Ok(json!(self.wallet().gap_limit()))
            }
            "wallet.initial_height" => {
                a.check(&[])?;
                Ok(json!(self.wallet().initial_height()))
            }
            "wallet.watching_only" => {
                a.check(&[])?;
                Ok(json!(self.wallet().watching_only()))
            }
            "wallet.network_backend" => {
                a.check(&[])?;
                return self.wallet_network_backend();
            }
            "wallet.unlock" => {
                a.check(&["pass"])?;
                let pass = a.str("pass")?.as_bytes().to_vec();
                let session = self.session.as_ref().expect("a wallet session");
                session
                    .log
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
                let r = session.wallet.unlock(&pass, None);
                let lines = std::mem::take(
                    &mut *session.log.lock().unwrap_or_else(PoisonError::into_inner),
                );
                r.map(|()| json!(lines))
            }
            "wallet.lock" => {
                a.check(&[])?;
                self.wallet().lock();
                Ok(Value::Null)
            }
            "wallet.locked" => {
                a.check(&[])?;
                Ok(json!(self.wallet().locked()))
            }
            "wallet.unlock_account" => {
                a.check(&["account", "pass"])?;
                let acct = a.u32("account")?;
                let pass = a.str("pass")?.as_bytes().to_vec();
                ok_null(self.wallet().unlock_account(acct, &pass))
            }
            "wallet.lock_account" => {
                a.check(&["account"])?;
                let acct = a.u32("account")?;
                ok_null(self.wallet().lock_account(acct))
            }
            "wallet.lock_outpoint" => {
                a.check(&["outpoint"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                self.wallet().lock_outpoint(&op.hash, op.index);
                Ok(Value::Null)
            }
            "wallet.unlock_outpoint" => {
                a.check(&["outpoint"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                self.wallet().unlock_outpoint(&op.hash, op.index);
                Ok(Value::Null)
            }
            "wallet.locked_outpoint" => {
                a.check(&["outpoint"])?;
                let op = self.arg_outpoint(a, "outpoint")?;
                Ok(json!(self.wallet().locked_outpoint(&op.hash, op.index)))
            }
            "wallet.reset_locked_outpoints" => {
                a.check(&[])?;
                self.wallet().reset_locked_outpoints();
                Ok(Value::Null)
            }
            "wallet.locked_outpoints" => {
                a.check(&["account"])?;
                let name = if a.has("account") {
                    a.str("account")?.to_owned()
                } else {
                    String::new()
                };
                // The library answers in the hash's internal byte order
                // (ADR-0012 Rule 3(a)); a result lists a map with hashes in
                // display order (ADR-0002 section 3, "Map order"), as Go's
                // runner sorts by the txid string, then the index.
                self.wallet().locked_outpoints(&name).map(|all| {
                    let mut rows: Vec<(String, u32, Value)> = all
                        .iter()
                        .map(|o| {
                            let txid = hs(&Hash32(o.txid.0));
                            let v = json!({
                                "amount": o.amount.0,
                                "txid": txid,
                                "vout": o.vout,
                                "tree": o.tree,
                            });
                            (txid, o.vout, v)
                        })
                        .collect();
                    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
                    Value::Array(rows.into_iter().map(|(_, _, v)| v).collect())
                })
            }
            other => return Err(fault(format!("{other} is not a wallet operation"))),
        })
    }
}
