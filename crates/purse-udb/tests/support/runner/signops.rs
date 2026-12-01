// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session's signing operations of the Rust runner (ADR-0002,
//! addendum "Signing"), over `purse-wallet`'s `sign_transaction`,
//! `create_signature`, `sign_hashes`, `sign_message` and `verify_message`,
//! with Go's arguments and result shapes
//! (`tools/oracle/cmd/oprunner/ops_wallet_sign.go`).
//!
//! An address argument takes Go's reference forms. A derived address
//! (`{"acct", "branch", "index"}`) resolves through the session's wallet
//! as Go's runner resolves it through `Wallet.AccountXpub`: the account's
//! extended public key, read under the operation `wallet.AccountXpub`, then
//! its branch and index children. `sign_transaction`'s keys are decoded or
//! encoded for the wallet's network and keyed by their public key
//! addresses and those addresses' pubkey-hash forms, as dcrwallet's
//! `signrawtransaction` keys them; its redeem scripts by their P2SH
//! addresses.

use std::collections::{BTreeMap, HashMap};

use dcroxide_txscript::SigHashType;
use dcroxide_txscript::stdaddr::{self, Address, hash160};
use dcroxide_wire::MsgTx;
use purse_dcrutil::SignatureType;
use purse_errors::{AnyError, Op, e};
use purse_store::{Hash32, ReadTx};
use purse_testutil::serde_json::{Map, Value, json};
use purse_testutil::{hex, unhex};
use purse_udb::addrmgr::Wif;
use purse_udb::txstore::TxRecord;
use purse_wallet::{PrevScripts, outpoint_key, verify_message};

use super::txops::hs;
use super::{AddrRef, Args, OpResult, Runner, error_value, fault, resolve_err};

/// This module's operations.
pub const SIGN_OPS: &[&str] = &[
    "wallet.sign_transaction",
    "wallet.create_signature",
    "wallet.sign_hashes",
    "wallet.sign_message",
    "wallet.verify_message",
];

/// The keys of `sign_transaction`'s supplied key map, and each key's
/// encoding in the order given.
type KeyWifs = (BTreeMap<String, Wif>, Vec<String>);

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    SIGN_OPS.contains(&name)
}

/// Whether `s` is hex (an even number of hex digits).
fn is_hex(s: &str) -> bool {
    s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A list argument as Go's `json.Unmarshal` into a slice reads it: `null`
/// is an empty list.
fn go_list<'v>(a: &'v Args<'_>, key: &str) -> Result<&'v [Value], String> {
    match a.value(key)? {
        Value::Null => Ok(&[]),
        Value::Array(list) => Ok(list),
        _ => Err(fault(format!("{}: argument {key:?} must be a list", a.op))),
    }
}

/// A list element as Go's `json.Unmarshal` into a `string` reads it:
/// `null` is the empty string.
fn go_str(v: &Value) -> Option<&str> {
    match v {
        Value::Null => Some(""),
        other => other.as_str(),
    }
}

/// Go's `hashType`: the optional `hash_type`, a byte, `SigHashAll` (1) by
/// default.
fn hash_type(a: &Args<'_>) -> Result<SigHashType, String> {
    let n = Runner::opt_u32(a, "hash_type", 1)?;
    u8::try_from(n)
        .map(SigHashType)
        .map_err(|_| fault(format!("{}: hash_type must be a byte", a.op)))
}

/// Go's `readKeys`: each key a WIF string or `{key, scheme}`, checked
/// before anything runs; `None` when `keys` is absent.
fn read_keys(a: &Args<'_>) -> Result<Option<Vec<Value>>, String> {
    if !a.has("keys") {
        return Ok(None);
    }
    let list = go_list(a, "keys")?;
    for (i, k) in list.iter().enumerate() {
        if go_str(k).is_some() {
            continue;
        }
        let bad = || {
            fault(format!(
                "{} keys {i}: a key is a WIF string or {{key, scheme}}",
                a.op
            ))
        };
        let o = k.as_object().ok_or_else(bad)?;
        if o.keys().any(|k| k != "key" && k != "scheme") {
            return Err(bad());
        }
        let key = o.get("key").map_or(Some(""), go_str).ok_or_else(bad)?;
        if !is_hex(key) {
            return Err(fault(format!("{} keys {i}: key is not hex", a.op)));
        }
        match o.get("scheme") {
            None | Some(Value::Null) => {}
            Some(s) if s.as_u64().is_some_and(|s| s <= 0xff) => {}
            Some(_) => return Err(fault(format!("{} keys {i}: scheme must be a byte", a.op))),
        }
    }
    Ok(Some(list.to_vec()))
}

impl Runner {
    /// Go's `sessionAddress`: an address argument resolved inside the
    /// session; a derived address through the wallet.
    pub(super) fn session_addr(
        &self,
        a: &Args<'_>,
        key: &str,
    ) -> Result<Result<Address, AnyError>, String> {
        let what = format!("{} {key}", a.op);
        Ok(match self.addr_ref(a, key)? {
            AddrRef::Ready(addr) => Ok(addr),
            AddrRef::Derived {
                acct,
                branch,
                index,
            } => self.session_derived(acct, branch, index, &what),
        })
    }

    /// The P2PKH address of child `index` of branch `branch` of account
    /// `acct`'s extended public key, read through the wallet as Go's
    /// `Wallet.AccountXpub` reads it.
    fn session_derived(
        &self,
        acct: u32,
        branch: u32,
        index: u32,
        what: &str,
    ) -> Result<Address, AnyError> {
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
        stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
            &hash160(c.serialized_pub_key()),
            &self.chain,
        )
        .map_err(|err| {
            resolve_err(
                what,
                "NewAddressPubKeyHashEcdsaSecp256k1V0",
                AnyError::foreign(err),
            )
        })
    }

    /// Go's `signTx`: a copy of the transaction the label `tx` names.
    fn sign_tx(&self, a: &Args<'_>) -> Result<MsgTx, String> {
        let s = a.str("tx")?;
        self.txs
            .get(s)
            .map(|rec| rec.msg_tx().clone())
            .ok_or_else(|| fault(format!("{}: unknown transaction label {s:?}", a.op)))
    }

    /// Go's `prevScripts`: `{outpoint, script | pay}` entries, `pay` an
    /// address that resolves without the wallet.
    fn prev_scripts(&self, a: &Args<'_>) -> Result<PrevScripts, String> {
        let mut m = PrevScripts::new();
        if !a.has("prev_scripts") {
            return Ok(m);
        }
        let list = go_list(a, "prev_scripts")?;
        for (i, p) in list.iter().enumerate() {
            let what = format!("{} prev_scripts {i}", a.op);
            let o = p
                .as_object()
                .ok_or_else(|| fault(format!("{what}: an entry is an object")))?;
            if o.keys()
                .any(|k| !["outpoint", "script", "pay"].contains(&k.as_str()))
            {
                return Err(fault(format!("{what}: unknown field")));
            }
            let sub = Args { op: &what, map: o };
            if !sub.has("outpoint") {
                return Err(fault(format!("{what}: missing outpoint")));
            }
            let op = self.arg_outpoint(&sub, "outpoint")?;
            let script = match (o.get("script"), o.get("pay")) {
                (Some(s), None) => {
                    let s = s
                        .as_str()
                        .filter(|s| is_hex(s))
                        .ok_or_else(|| fault(format!("{what}: script is not hex")))?;
                    unhex(s)
                }
                (None, Some(_)) => match self.addr_ref(&sub, "pay")? {
                    AddrRef::Ready(addr) => addr.payment_script().1,
                    AddrRef::Derived { .. } => {
                        return Err(fault(format!(
                            "{what}: a derived address needs a transaction"
                        )));
                    }
                },
                _ => {
                    return Err(fault(format!(
                        "{what}: an entry needs exactly one of script, pay"
                    )));
                }
            };
            m.insert(outpoint_key(&op), script);
        }
        Ok(m)
    }

    /// Go's `keyWIFs`: each key decoded (a WIF string) or encoded (`{key,
    /// scheme}`) for the wallet's network, keyed by its public key address
    /// and that address's pubkey-hash form, and each WIF's encoding in
    /// order.
    fn key_wifs(&self, list: &[Value]) -> Result<Result<KeyWifs, AnyError>, String> {
        let net = self.chain.ids.private_key;
        let mut keys = BTreeMap::new();
        let mut encoded = Vec::with_capacity(list.len());
        for k in list {
            let wif = if let Some(s) = go_str(k) {
                match Wif::decode(s, net) {
                    Ok(w) => w,
                    Err(err) => return Ok(Err(AnyError::foreign(err))),
                }
            } else {
                let key = unhex(k.get("key").and_then(Value::as_str).unwrap_or(""));
                let scheme = k.get("scheme").and_then(Value::as_u64).unwrap_or(0);
                let scheme = SignatureType(i64::try_from(scheme).unwrap_or(i64::MAX));
                match Wif::new(&key, net, scheme) {
                    Ok(w) => w,
                    Err(err) => return Ok(Err(AnyError::foreign(err))),
                }
            };
            encoded.push(wif.string().to_string());
            let addr = match wif.dsa() {
                SignatureType::ECDSA_SECP256K1 => {
                    stdaddr::new_address_pub_key_ecdsa_secp256k1_v0_raw(wif.pub_key(), &self.chain)
                }
                SignatureType::ED25519 => {
                    stdaddr::new_address_pub_key_ed25519_v0_raw(wif.pub_key(), &self.chain)
                }
                SignatureType::SCHNORR_SECP256K1 => {
                    stdaddr::new_address_pub_key_schnorr_secp256k1_v0_raw(
                        wif.pub_key(),
                        &self.chain,
                    )
                }
                other => return Err(fault(format!("keys: signature type {other}"))),
            };
            let addr = match addr {
                Ok(a) => a,
                Err(err) => return Ok(Err(AnyError::foreign(err))),
            };
            if let Some(pkh) = addr.address_pub_key_hash() {
                keys.insert(addr.encode(), wif.clone());
                keys.insert(pkh.encode(), wif);
            } else {
                keys.insert(addr.encode(), wif);
            }
        }
        Ok(Ok((keys, encoded)))
    }

    /// Go's `redeemScripts`: hex scripts keyed by their P2SH addresses.
    fn redeem_scripts(&self, a: &Args<'_>) -> Result<HashMap<String, Vec<u8>>, String> {
        let mut m = HashMap::new();
        if !a.has("redeem_scripts") {
            return Ok(m);
        }
        let list = go_list(a, "redeem_scripts")?;
        for (i, h) in list.iter().enumerate() {
            let s = go_str(h)
                .filter(|s| is_hex(s))
                .ok_or_else(|| fault(format!("{} redeem_scripts {i}: not hex", a.op)))?;
            let script = unhex(s);
            let addr = stdaddr::new_address_script_hash_v0(&script, &self.chain)
                .map_err(|err| fault(format!("{} redeem_scripts {i}: {err}", a.op)))?;
            m.insert(addr.encode(), script);
        }
        Ok(m)
    }

    /// Go's `walletSignTransaction`.
    fn sign_transaction_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "tx",
            "hash_type",
            "prev_scripts",
            "keys",
            "redeem_scripts",
            "label",
        ])?;
        let mut tx = self.sign_tx(a)?;
        let ht = hash_type(a)?;
        let prev = self.prev_scripts(a)?;
        let key_list = read_keys(a)?;
        let scripts = self.redeem_scripts(a)?;
        let label = if a.has("label") {
            a.str("label")?.to_owned()
        } else {
            String::new()
        };
        if !label.is_empty() && self.txs.contains_key(&label) {
            return Err(fault(format!("{}: label {label:?} already used", a.op)));
        }
        let (keys, encoded) = match &key_list {
            Some(list) => match self.key_wifs(list)? {
                Ok((k, enc)) => (k, Some(enc)),
                Err(err) => return Ok(Err(err)),
            },
            None => (BTreeMap::new(), None),
        };
        let (sig_errs, fatal) = self
            .wallet()
            .sign_transaction(&mut tx, ht, &prev, &keys, &scripts);
        let errs: Vec<Value> = sig_errs
            .iter()
            .map(|se| {
                let v = error_value(&se.error);
                json!({"input": se.input_index, "kind": v["kind"], "text": v["text"]})
            })
            .collect();
        let mut out = Map::new();
        out.insert("tx".to_owned(), json!(hex(&tx.serialize())));
        out.insert("hash".to_owned(), json!(hs(&Hash32(tx.tx_hash().0))));
        out.insert("errors".to_owned(), Value::Array(errs));
        out.insert(
            "fatal".to_owned(),
            fatal.err().map_or(Value::Null, |err| error_value(&err)),
        );
        if let Some(enc) = encoded {
            out.insert("keys".to_owned(), json!(enc));
        }
        if !label.is_empty() {
            match TxRecord::from_msg_tx(tx, self.clock) {
                Ok(rec) => {
                    self.txs.insert(label, rec);
                }
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(Ok(Value::Object(out)))
    }

    /// Go's `walletCreateSignature`.
    fn create_signature_op(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "tx",
            "index",
            "hash_type",
            "prev_script",
            "prev_pay",
            "addr",
        ])?;
        let tx = self.sign_tx(a)?;
        let idx = a.u32("index")?;
        let ht = hash_type(a)?;
        let (has_script, has_pay) = (a.has("prev_script"), a.has("prev_pay"));
        if has_script == has_pay {
            return Err(fault(format!(
                "{}: needs exactly one of prev_script, prev_pay",
                a.op
            )));
        }
        let mut prev = if has_script {
            a.hex("prev_script")?
        } else {
            Vec::new()
        };
        if !a.has("addr") {
            return Err(fault(format!("{}: missing argument \"addr\"", a.op)));
        }
        let addr = match self.session_addr(a, "addr")? {
            Ok(addr) => addr,
            Err(err) => return Ok(Err(err)),
        };
        if has_pay {
            match self.session_addr(a, "prev_pay")? {
                Ok(p) => prev = p.payment_script().1,
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(self
            .wallet()
            .create_signature(&tx, idx, &addr, ht, &prev)
            .map(|(sig, pub_key)| json!({"sig": hex(&sig), "pubkey": hex(&pub_key)})))
    }

    /// Go's `walletSignHashes`.
    fn sign_hashes_op(&self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&["hashes", "addr"])?;
        let list = go_list(a, "hashes")?;
        let mut hashes = Vec::with_capacity(list.len());
        for (i, h) in list.iter().enumerate() {
            let s = go_str(h)
                .filter(|s| is_hex(s))
                .ok_or_else(|| fault(format!("{} hashes {i}: not hex", a.op)))?;
            hashes.push(unhex(s));
        }
        let addr = match self.session_addr(a, "addr")? {
            Ok(addr) => addr,
            Err(err) => return Ok(Err(err)),
        };
        Ok(self
            .wallet()
            .sign_hashes(&hashes, &addr)
            .map(|(sigs, pub_key)| {
                json!({
                    "sigs": sigs.iter().map(|s| hex(s)).collect::<Vec<_>>(),
                    "pubkey": hex(&pub_key),
                })
            }))
    }

    /// Runs one of this module's operations.
    pub(super) fn sign_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        match a.op {
            "wallet.sign_transaction" => self.sign_transaction_op(a),
            "wallet.create_signature" => self.create_signature_op(a),
            "wallet.sign_hashes" => self.sign_hashes_op(a),
            "wallet.sign_message" => {
                a.check(&["msg", "addr"])?;
                let msg = a.str("msg")?.to_owned();
                let addr = match self.session_addr(a, "addr")? {
                    Ok(addr) => addr,
                    Err(err) => return Ok(Err(err)),
                };
                Ok(self
                    .wallet()
                    .sign_message(&msg, &addr)
                    .map(|sig| json!(hex(&sig))))
            }
            "wallet.verify_message" => {
                a.check(&["msg", "sig", "addr"])?;
                let msg = a.str("msg")?.to_owned();
                let sig = a.hex("sig")?;
                let addr = match self.session_addr(a, "addr")? {
                    Ok(addr) => addr,
                    Err(err) => return Ok(Err(err)),
                };
                Ok(verify_message(&msg, &addr, &sig, &self.chain).map(|ok| json!(ok)))
            }
            other => Err(fault(format!("{other} is not a signing operation"))),
        }
    }
}
