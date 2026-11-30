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
//! `wallet.select_inputs` and `wallet.reserve_outputs_for_amount` (ADR-0002,
//! addendum "The wallet's input selection"; Go's `ops_wallet_select.go`)
//! draw from the runner's stream as the random store operations do:
//! restarted under their `rand` argument, as Go's injected stream is, or,
//! without one, where it stands (`txops.rs`), so their `~r` values and
//! `drawn` are Go's exactly.
//!
//! `wallet.set_account_passphrase` records a new passphrase for the
//! export's `[privcheck]` as `mgr.set_account_passphrase` does, and
//! `wallet.load_active_data_filters` returns the `LoadTxFilter` calls the
//! recording backend took during the call, in Go's runner's order (by the
//! reload flag, the encoded addresses, then the outpoints by hash string,
//! index and tree; `ops_wallet_watch.go`). `wallet.backend_filter_loads`
//! calls nothing in the wallet and returns, in that order, every call the
//! recording backend took since the session's `wallet.open` or the
//! previous `wallet.backend_filter_loads`: the loads of the ignore policy
//! and of `wallet.sync_last_returned_address`, which no other record shows,
//! and those of the `wallet.load_active_data_filters` calls in the span.
//!
//! The address issuance operations (`wallet.new_external_address`,
//! `wallet.new_internal_address`, with Go's `policy` argument, and
//! `wallet.branch_next_indexes`) call `purse-wallet`'s address buffers
//! (brief Phase 4, P3) and return Go's `newAddress` shape: the address,
//! its account name and its path.
//!
//! The address readers, the change address and the branch sync
//! (`wallet.current_address`, `wallet.address_at_idx`,
//! `wallet.known_address`, `wallet.imported_addresses`,
//! `wallet.new_change_address`, `wallet.sync_last_returned_address`)
//! return the shape of Go's runner's `walletAddressValue`
//! (`ops_wallet_addr.go`): the address, its payment script, version and
//! length, and, as the address has them, its account name and kind, public
//! key and hash, path and redeem script. `wallet.known_address` takes the
//! address forms that need no transaction; a derived key's reference is a
//! script fault, as in Go's runner, whose session has no manager to derive
//! it with.

use std::sync::{Arc, Mutex, PoisonError};

use purse_dcrutil::Amount;
use purse_errors::AnyError;
use purse_snacl::Limits;
use purse_store::Hash32;
use purse_testutil::hex;
use purse_testutil::serde_json::{Value, json};
use purse_udb::Manager;
use purse_wallet::{
    AccountKind, Config, Ctx, FilterLoad, GapPolicy, KnownAddress, LockEvent, ScriptedBackend,
    Wallet, XpubAddress,
};

use super::txops::{Stream, hs, outpoint_value};
use super::{AddrRef, Args, OpResult, Runner, fault, source};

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
    "wallet.select_inputs",
    "wallet.reserve_outputs_for_amount",
    "wallet.set_account_passphrase",
    "wallet.load_active_data_filters",
    "wallet.backend_filter_loads",
    "wallet.new_external_address",
    "wallet.new_internal_address",
    "wallet.branch_next_indexes",
    "wallet.current_address",
    "wallet.address_at_idx",
    "wallet.known_address",
    "wallet.imported_addresses",
    "wallet.new_change_address",
    "wallet.sync_last_returned_address",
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
    /// The backend's calls `wallet.backend_filter_loads` has reported.
    reported: Vec<FilterLoad>,
}

/// The calls of `after` that `before` does not hold, as multisets (the
/// backend sorts its records, so they are compared as multisets, not by
/// position).
fn loads_taken(before: &[FilterLoad], after: Vec<FilterLoad>) -> Vec<FilterLoad> {
    let mut seen: Vec<&FilterLoad> = before.iter().collect();
    let mut taken = Vec::new();
    for l in after {
        match seen.iter().position(|x| **x == l) {
            Some(k) => {
                seen.swap_remove(k);
            }
            None => taken.push(l),
        }
    }
    taken
}

/// `LoadTxFilter` calls in Go's runner's order (by the reload flag, the
/// encoded addresses, then the outpoints by hash string, index and tree;
/// `ops_wallet_watch.go`'s `filterLoadsValue`), encoded as its records.
fn filter_loads_value(mut loads: Vec<FilterLoad>) -> Value {
    let key = |l: &FilterLoad| {
        (
            l.reload,
            l.addrs.clone(),
            l.outpoints
                .iter()
                .map(|(h, i, t)| (hs(&Hash32(h.0)), *i, *t))
                .collect::<Vec<_>>(),
        )
    };
    loads.sort_by_key(key);
    Value::Array(
        loads
            .iter()
            .map(|l| {
                json!({
                    "reload": l.reload,
                    "addrs": l.addrs,
                    "outpoints": l.outpoints.iter().map(|(h, i, t)| {
                        json!({"hash": hs(&Hash32(h.0)), "index": i, "tree": t})
                    }).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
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

/// Go's runner's `accountKindName`.
fn kind_name(k: AccountKind) -> &'static str {
    match k {
        AccountKind::Bip0044 => "bip0044",
        AccountKind::Imported => "imported",
        AccountKind::ImportedXpub => "importedxpub",
    }
}

/// Go's runner's `walletAddressValue` of an address the issuers and
/// `AddressAtIdx` return (Go's `xpubAddress`, every interface but
/// `P2SHAddress`).
fn xpub_value(a: &XpubAddress) -> Value {
    let (ver, script) = a.payment_script();
    let (account, branch, child) = a.path();
    json!({
        "addr": a.address().encode(),
        "scriptversion": ver,
        "script": hex(&script),
        "scriptlen": a.script_len(),
        "accountname": String::from_utf8_lossy(a.account_name()),
        "accountkind": kind_name(a.account_kind()),
        "pubkey": hex(a.pub_key()),
        "pubkeyhash": hex(a.pub_key_hash()),
        "path": {"account": account, "branch": branch, "child": child},
    })
}

/// Go's runner's `walletAddressValue` of a [`KnownAddress`] (Go's three
/// managed wrappers: the members of the interfaces each implements).
fn known_value(k: &KnownAddress) -> Value {
    let (ver, script) = k.payment_script();
    let mut v = json!({
        "addr": k.address().encode(),
        "scriptversion": ver,
        "script": hex(&script),
        "scriptlen": k.script_len(),
        "accountname": String::from_utf8_lossy(k.account_name()),
        "accountkind": kind_name(k.account_kind()),
    });
    if let (Some(pk), Some(pkh)) = (k.pub_key(), k.pub_key_hash()) {
        v["pubkey"] = json!(hex(pk));
        v["pubkeyhash"] = json!(hex(&pkh));
    }
    if let Some((account, branch, child)) = k.path() {
        v["path"] = json!({"account": account, "branch": branch, "child": child});
    }
    if let Some((ver, script)) = k.redeem_script() {
        v["redeemversion"] = json!(ver);
        v["redeemscript"] = json!(hex(script));
    }
    v
}

impl Runner {
    pub(super) fn wallet(&self) -> &Wallet {
        &self.session.as_ref().expect("a wallet session").wallet
    }

    /// Go's `walletOpen`: the options are read (script faults first), then
    /// [`Wallet::open`]; on success the runner's manager is dropped.
    /// `watch_last` is observed through `wallet.load_active_data_filters`,
    /// whose record is the filter loads `watchHDAddrs` makes; no operation
    /// observes `account_gap_limit`, as none on the Go side can (ADR-0002,
    /// addendum of 2026-11-29).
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
        let rng = source(&self.rng, &self.drawn);
        let opened = Wallet::open_with_num_cpu(
            store,
            self.params.clone(),
            &self.pub_pass,
            cfg,
            rng,
            Limits::DEFAULT,
            self.ncpu,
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
                reported: Vec::new(),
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
        let rng = source(&self.rng, &self.drawn);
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

    /// `wallet.select_inputs` and `wallet.reserve_outputs_for_amount`, Go's
    /// `walletSelectInputs` and `walletReserveOutputsForAmount`: the
    /// arguments are read (script faults first), then the stream is taken
    /// and the wallet draws from it, every byte added to `drawn`.
    fn wallet_select(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let reserve = a.op == "wallet.reserve_outputs_for_amount";
        let amount = if reserve {
            a.check(&["account", "amount", "minconf", "rand"])?;
            a.i64("amount")?
        } else {
            a.check(&["target", "account", "minconf", "rand"])?;
            a.i64("target")?
        };
        let account = a.u32("account")?;
        let min_conf = i32::try_from(a.i64("minconf")?)
            .map_err(|_| fault(format!("{}: argument \"minconf\" out of range", a.op)))?;
        let mut prng = self.take_stream(a)?;
        let drawn = Arc::clone(&self.drawn);
        let mut s = Stream {
            prng: &mut prng,
            drawn: &drawn,
        };
        let wallet = &self.session.as_ref().expect("a wallet session").wallet;
        let r = if reserve {
            wallet
                .reserve_outputs_for_amount(account, Amount(amount), min_conf, &mut s)
                .map(|got| {
                    let inputs: Vec<Value> = got
                        .iter()
                        .map(|i| {
                            json!({
                                "outpoint": outpoint_value(&i.outpoint),
                                "value": i.prev_out.value,
                                "version": i.prev_out.version,
                                "pkscript": hex(&i.prev_out.pk_script),
                            })
                        })
                        .collect();
                    json!({"inputs~r": inputs})
                })
        } else {
            wallet
                .select_inputs(Amount(amount), account, min_conf, &mut s)
                .map(|d| {
                    let inputs: Vec<Value> = d
                        .inputs
                        .iter()
                        .zip(&d.scripts)
                        .zip(&d.redeem_script_sizes)
                        .map(|((input, script), size)| {
                            json!({
                                "outpoint": outpoint_value(&input.previous_out_point),
                                "value": input.value_in,
                                "script": hex(script),
                                "redeemsize": size,
                            })
                        })
                        .collect();
                    json!({"selection~r": {"amount": d.amount.0, "inputs": inputs}})
                })
        };
        self.put_stream(prng);
        Ok(r)
    }

    /// `wallet.load_active_data_filters`: the wallet's `NoPeers` error
    /// with no backend; otherwise the calls the recording backend took
    /// during [`Wallet::load_active_data_filters`] (the multiset
    /// difference of its records after and before), in Go's runner's
    /// order.
    fn wallet_load_active_data_filters(&self, reload: bool) -> Result<OpResult, String> {
        let session = self.session.as_ref().expect("a wallet session");
        let n = match session.wallet.network_backend() {
            Err(err) => return Ok(Err(err)),
            Ok(n) => n,
        };
        let b = match &session.backend {
            Some(b) if std::ptr::addr_eq(Arc::as_ptr(&n), Arc::as_ptr(b)) => b,
            _ => {
                return Err(fault(
                    "wallet.load_active_data_filters: a backend wallet.open did not install",
                ));
            }
        };
        let before = b.filter_loads();
        if let Err(err) =
            session
                .wallet
                .load_active_data_filters(&Ctx::background(), n.as_ref(), reload)
        {
            return Ok(Err(err));
        }
        Ok(Ok(filter_loads_value(loads_taken(
            &before,
            b.filter_loads(),
        ))))
    }

    /// `wallet.backend_filter_loads`: the wallet's `NoPeers` error with no
    /// backend; otherwise the calls the recording backend took since the
    /// session's `wallet.open` or the previous report, in Go's runner's
    /// order, which are then reported.
    fn wallet_backend_filter_loads(&mut self) -> Result<OpResult, String> {
        let session = self.session.as_mut().expect("a wallet session");
        let n = match session.wallet.network_backend() {
            Err(err) => return Ok(Err(err)),
            Ok(n) => n,
        };
        let b = match &session.backend {
            Some(b) if std::ptr::addr_eq(Arc::as_ptr(&n), Arc::as_ptr(b)) => b,
            _ => {
                return Err(fault(
                    "wallet.backend_filter_loads: a backend wallet.open did not install",
                ));
            }
        };
        let now = b.filter_loads();
        let taken = loads_taken(&session.reported, now.clone());
        session.reported = now;
        Ok(Ok(filter_loads_value(taken)))
    }

    /// Runs one operation of the wallet session.
    pub(super) fn wallet_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        let ok_null = |r: Result<(), AnyError>| r.map(|()| Value::Null);
        Ok(match a.op {
            "wallet.open" => return self.wallet_open(a),
            "wallet.select_inputs" | "wallet.reserve_outputs_for_amount" => {
                return self.wallet_select(a);
            }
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
            "wallet.set_account_passphrase" => {
                a.check(&["account", "pass"])?;
                let acct = a.u32("account")?;
                let pass = a.str("pass")?.as_bytes().to_vec();
                let r = self.wallet().set_account_passphrase(acct, &pass);
                if r.is_ok() {
                    if pass.is_empty() {
                        self.acct_pass.remove(&acct);
                    } else {
                        self.acct_pass.insert(acct, pass);
                    }
                }
                ok_null(r)
            }
            "wallet.load_active_data_filters" => {
                a.check(&["reload"])?;
                let reload = match a.map.get("reload") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| fault(format!("{}: reload must be a boolean", a.op)))?,
                };
                return self.wallet_load_active_data_filters(reload);
            }
            "wallet.backend_filter_loads" => {
                a.check(&[])?;
                return self.wallet_backend_filter_loads();
            }
            "wallet.new_external_address" | "wallet.new_internal_address" => {
                a.check(&["account", "policy"])?;
                let acct = a.u32("account")?;
                let policy = match a.has("policy").then(|| a.str("policy")).transpose()? {
                    None | Some("error") => GapPolicy::Error,
                    Some("ignore") => GapPolicy::Ignore,
                    Some("wrap") => GapPolicy::Wrap,
                    Some(_) => {
                        return Err(fault(format!(
                            "{}: policy must be error, ignore or wrap",
                            a.op
                        )));
                    }
                };
                let ctx = Ctx::background();
                let w = self.wallet();
                let r = if a.op == "wallet.new_external_address" {
                    w.new_external_address(&ctx, acct, policy)
                } else {
                    w.new_internal_address(&ctx, acct, policy)
                };
                r.map(|addr| {
                    let (account, branch, child) = addr.path();
                    json!({
                        "addr": addr.address().encode(),
                        "accountname": String::from_utf8_lossy(addr.account_name()),
                        "path": {"account": account, "branch": branch, "child": child},
                    })
                })
            }
            "wallet.branch_next_indexes" => {
                a.check(&["account"])?;
                let acct = a.u32("account")?;
                self.wallet()
                    .bip0044_branch_next_indexes(acct)
                    .map(|(ext, int)| json!({"external": ext, "internal": int}))
            }
            "wallet.current_address" => {
                a.check(&["account"])?;
                let acct = a.u32("account")?;
                self.wallet()
                    .current_address(acct)
                    .map(|addr| json!({"addr": addr.encode()}))
            }
            "wallet.address_at_idx" => {
                a.check(&["account", "branch", "child"])?;
                let (acct, branch, child) = (a.u32("account")?, a.u32("branch")?, a.u32("child")?);
                self.wallet()
                    .address_at_idx(acct, branch, child)
                    .map(|addr| xpub_value(&addr))
            }
            "wallet.known_address" => {
                a.check(&["addr"])?;
                let addr = match self.addr_ref(a, "addr")? {
                    AddrRef::Ready(addr) => addr,
                    AddrRef::Derived { .. } => {
                        return Err(fault(format!(
                            "{} addr: a derived address needs a transaction",
                            a.op
                        )));
                    }
                };
                self.wallet().known_address(&addr).map(|k| known_value(&k))
            }
            "wallet.imported_addresses" => {
                a.check(&["account"])?;
                let name = a.str("account")?;
                self.wallet()
                    .imported_addresses(name)
                    .map(|all| Value::Array(all.iter().map(known_value).collect()))
            }
            "wallet.new_change_address" => {
                a.check(&["account"])?;
                let acct = a.u32("account")?;
                self.wallet()
                    .new_change_address(&Ctx::background(), acct)
                    .map(|addr| xpub_value(&addr))
            }
            "wallet.sync_last_returned_address" => {
                a.check(&["account", "branch", "child"])?;
                let (acct, branch, child) = (a.u32("account")?, a.u32("branch")?, a.u32("child")?);
                ok_null(self.wallet().sync_last_returned_address(
                    &Ctx::background(),
                    acct,
                    branch,
                    child,
                ))
            }
            other => return Err(fault(format!("{other} is not a wallet operation"))),
        })
    }
}
