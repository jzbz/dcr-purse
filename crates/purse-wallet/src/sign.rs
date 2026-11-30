// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Transaction signing (`wallet/wallet.go:4645-4948`; spec 08 §5.5 and
//! §5.6): `SignTransaction` and `CreateSignature`, and the two signing
//! helpers of `wallet/createtx.go` the transaction construction code calls,
//! `signP2PKHMsgTx` (`:1989-2023`) and `validateMsgTx` with its
//! `validateTxInput` (`:726-757`).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::sign::{SignatureType, raw_tx_in_signature, signature_script};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript::{self, ScriptType};
use dcroxide_txscript::{
    Engine, ErrorKind, SIG_HASH_ALL, SIG_HASH_ANY_ONE_CAN_PAY, SIG_HASH_SINGLE, ScriptError,
    ScriptFlags, SigHashType,
};
use dcroxide_wire::{MsgTx, OutPoint, TxOut};
use purse_dcrutil::wif::Wif;
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_store::{Hash32, ReadTx};
use purse_txauthor::{SecretsSource, sign_tx_input};
use purse_udb::addrmgr::StoreRead;
use zeroize::Zeroizing;

use crate::Wallet;
use crate::secrets::{ManagerSecrets, key_bytes};

/// Go's `sanityVerifyFlags` (`wallet/createtx.go:45-49`): the script
/// flags the wallet checks its own signatures with, upgradable NOPs
/// discouraged, a clean stack, `OP_CHECKLOCKTIMEVERIFY`,
/// `OP_CHECKSEQUENCEVERIFY` and the treasury opcodes.
pub const SANITY_VERIFY_FLAGS: ScriptFlags = ScriptFlags::DISCOURAGE_UPGRADABLE_NOPS
    .union(ScriptFlags::VERIFY_CLEAN_STACK)
    .union(ScriptFlags::VERIFY_CHECK_LOCK_TIME_VERIFY)
    .union(ScriptFlags::VERIFY_CHECK_SEQUENCE_VERIFY)
    .union(ScriptFlags::VERIFY_TREASURY);

/// Go's `scriptVersionAssumed` (`wallet/wallet.go:83`): the script version
/// the checks run at and previous scripts are read at.
pub const SCRIPT_VERSION_ASSUMED: u16 = 0;

/// The text [`Wallet::sign_transaction`] returns where Go indexes a
/// previous transaction's outputs past their end and panics (QK-0493):
/// `<hash>:<index> not found: the previous transaction has <n> outputs`.
pub const PREV_OUTPUT_OUT_OF_RANGE: &str = "not found: the previous transaction has";

/// The text Go's error for a supplied key map without a key for an address
/// puts in place of each WIF it would print (QK-0201; ADR-0011 Open point
/// 2): the map's shape is kept, its values redacted.
pub const REDACTED: &str = "[redacted]";

/// The key [`PrevScripts`] uses for an outpoint: Go's `wire.OutPoint` map
/// key, the transaction hash, the output index and the tree.
pub fn outpoint_key(op: &OutPoint) -> (Hash, u32, i8) {
    (op.hash, op.index, op.tree)
}

/// Go's `map[wire.OutPoint][]byte` of caller-supplied previous output
/// scripts, keyed by [`outpoint_key`] (the hash, index **and** tree, as
/// Go's map key compares them).
pub type PrevScripts = HashMap<(Hash, u32, i8), Vec<u8>>;

/// Go's `SignatureError` (`wallet/wallet.go:4645-4650`): one input
/// [`Wallet::sign_transaction`] could not sign or whose script check
/// failed. Not itself an error, as in Go.
#[derive(Clone, Debug)]
pub struct SignatureError {
    /// The input's index.
    pub input_index: u32,
    /// The failure, under the operation `wallet.SignTransaction`.
    pub error: AnyError,
}

/// Go's `%v` of the supplied key map, `map[<addr>:<wif> ...]` with the
/// keys in Go's sorted order, each WIF replaced by [`REDACTED`] (QK-0201).
fn redacted_key_map(keys: &BTreeMap<String, Wif>) -> String {
    let mut out = String::from("map[");
    for (n, addr) in keys.keys().enumerate() {
        if n != 0 {
            out.push(' ');
        }
        let _ = write!(out, "{addr}:{REDACTED}");
    }
    out.push(']');
    out
}

/// The `source` value Go's `SignTransaction` builds for each input, its
/// `key` and `script` closures (`wallet/wallet.go:4814-4848`): with a
/// nonempty supplied key map only the supplied keys and redeem scripts are
/// used, otherwise the address manager's.
struct SignSource<'a, S: ?Sized> {
    wallet: ManagerSecrets<'a, S>,
    keys: &'a BTreeMap<String, Wif>,
    scripts: &'a HashMap<String, Vec<u8>>,
}

impl<S: StoreRead + ?Sized> SecretsSource for SignSource<'_, S> {
    fn chain_params(&self) -> &Params {
        self.wallet.params
    }

    fn get_key(&mut self, addr: &Address) -> Result<(Vec<u8>, SignatureType, bool), AnyError> {
        if self.keys.is_empty() {
            return Ok((self.wallet.key(addr)?, SignatureType::EcdsaSecp256k1, true));
        }
        match self.keys.get(&addr.encode()) {
            // Go returns the WIF's key bytes as an ECDSA key, its public
            // key compressed, whatever the WIF's own type (spec 08 Q7).
            Some(wif) => Ok((wif.priv_key().to_vec(), SignatureType::EcdsaSecp256k1, true)),
            None => Err(errorf!(
                "no key for address (needed: {addr}, have {})",
                redacted_key_map(self.keys)
            )),
        }
    }

    fn get_script(&mut self, addr: &Address) -> Result<Vec<u8>, AnyError> {
        if self.keys.is_empty() {
            return self.wallet.script(addr);
        }
        self.scripts
            .get(&addr.encode())
            .cloned()
            .ok_or_else(|| purse_errors::new("no script for address"))
    }
}

/// Go's `uint32(i)` of an input index.
fn input_index(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(u32::MAX)
}

impl Wallet {
    /// Go's `SignTransaction` (`wallet/wallet.go:4773-4909`; spec 08
    /// §5.5): signs every input of `tx` it can with `hash_type`, in place,
    /// then runs the script engine over every input, and returns the
    /// inputs that failed with the fatal error, both, as Go returns both.
    ///
    /// For each input, in one read transaction:
    ///
    /// 1. The first input of a vote is skipped (the stakebase).
    /// 2. The previous output script is the one supplied in
    ///    `additional_prev_scripts` under the input's outpoint (hash,
    ///    index and tree), an empty one included; otherwise the output of
    ///    the transaction the store holds. A previous transaction the
    ///    store does not hold is fatal, `<hash>:<index> not found`, and
    ///    so is an index past its outputs, where Go panics (QK-0493;
    ///    `docs/PARITY.md`): `<hash>:<index> not found: the previous
    ///    transaction has <n> outputs`. Inputs after the fatal one are
    ///    left as they were.
    /// 3. Unless `hash_type` is `SigHashSingle` (with or without
    ///    `SigHashAnyOneCanPay`) and no output has the input's index, the
    ///    input is signed with dcrd's `SignTxOutput` and merged with its
    ///    existing signature script, treasury rules enabled. Keys and
    ///    redeem scripts come from `additional_keys_by_address` and
    ///    `p2sh_redeem_scripts_by_address`, by the address's string, when
    ///    the key map is not empty; otherwise from the address manager.
    ///    Every key is used as an ECDSA key with its public key compressed
    ///    (spec 08 Q7). A failure is recorded for the input, which is not
    ///    checked.
    /// 4. The input is checked by the script engine with
    ///    [`SANITY_VERIFY_FLAGS`]. A stack underflow is never fatal: it is
    ///    silent for a pay-to-script-hash multisig input whose previous
    ///    script was **supplied**, the case of a multisig input still short
    ///    of signatures, and recorded for the input in every other case,
    ///    a multisig whose script was read from the store and a script
    ///    that is not pay-to-script-hash included (spec 08 Q7, QK-0202).
    ///    Every other engine failure is recorded for the input and is also
    ///    the fatal error, the last one if several (QK-0202).
    ///
    /// The returned list is empty when no input failed (Go's nil).
    ///
    /// # Errors
    ///
    /// Each recorded failure and the fatal error are under the operation
    /// `wallet.SignTransaction`. Recorded: the address manager's
    /// (`Locked`, `NotExist`, `WatchingOnly`, an imported key's `Crypto`
    /// while locked, QK-0040), the supplied maps' `no key for address
    /// (needed: <addr>, have map[<addr>:[redacted] ...])` (Go prints
    /// every supplied WIF there; the values are redacted, QK-0201,
    /// `docs/PARITY.md`) and `no script for address`, the signer's, the
    /// two errors `purse_txauthor` returns where Go panics or recurses
    /// (QK-0745, QK-0746), `invalid privkey` for a key that reduces to
    /// zero (QK-0682: Go signs with it, its check of the input then fails
    /// with `false stack entry at end of script execution`, and that is
    /// also Go's fatal error, which is therefore absent here), and the
    /// script engine's. Fatal: as step 2, the last engine failure, and
    /// the store's.
    pub fn sign_transaction(
        &self,
        tx: &mut MsgTx,
        hash_type: SigHashType,
        additional_prev_scripts: &PrevScripts,
        additional_keys_by_address: &BTreeMap<String, Wif>,
        p2sh_redeem_scripts_by_address: &HashMap<String, Vec<u8>>,
    ) -> (Vec<SignatureError>, Result<(), AnyError>) {
        const OP: Op = Op::new("wallet.SignTransaction");
        let mut sign_errors = Vec::new();
        let errs = &mut sign_errors;
        let res = self.store().view(|rtx: &ReadTx| -> Result<(), AnyError> {
            let mut err_eval: Option<AnyError> = None;
            for i in 0..tx.tx_in.len() {
                if i == 0 && dcroxide_stake::is_ssgen(tx) {
                    continue;
                }
                let prev_op = tx.tx_in[i].previous_out_point;
                let key = outpoint_key(&prev_op);
                let prev_out_script = match additional_prev_scripts.get(&key) {
                    Some(script) => script.clone(),
                    None => self.prev_out_script(rtx, &prev_op)?,
                };

                let mut r = rtx;
                let mut source = SignSource {
                    wallet: ManagerSecrets {
                        manager: self.manager(),
                        params: self.chain_params(),
                        tx: &mut r,
                    },
                    keys: additional_keys_by_address,
                    scripts: p2sh_redeem_scripts_by_address,
                };

                if hash_type.0 & SIG_HASH_SINGLE.0 != SIG_HASH_SINGLE.0 || i < tx.tx_out.len() {
                    let signed = sign_tx_input(
                        tx,
                        i,
                        &prev_out_script,
                        hash_type,
                        &mut source,
                        &tx.tx_in[i].signature_script,
                        true,
                    );
                    match signed {
                        Ok(script) => tx.tx_in[i].signature_script = script,
                        Err(err) => {
                            errs.push(SignatureError {
                                input_index: input_index(i),
                                error: e!(OP, err).into(),
                            });
                            continue;
                        }
                    }
                }

                let checked = Engine::new(&prev_out_script, tx, i, SANITY_VERIFY_FLAGS, 0)
                    .and_then(|mut vm| vm.execute());
                let Err(err) = checked else {
                    continue;
                };
                let mut multisig_not_enough_sigs = false;
                if err.kind == ErrorKind::InvalidStackOperation {
                    // Only the supplied map is read here, never the script
                    // read from the store (spec 08 Q7).
                    let pk_script = additional_prev_scripts
                        .get(&key)
                        .map_or(&[][..], Vec::as_slice);
                    let (class, addrs) = stdscript::extract_addrs(
                        SCRIPT_VERSION_ASSUMED,
                        pk_script,
                        self.chain_params(),
                    );
                    if class == ScriptType::ScriptHash
                        && let Some(first) = addrs.first()
                    {
                        let redeem = source.get_script(first).unwrap_or_default();
                        multisig_not_enough_sigs = stdscript::is_multi_sig_script_v0(&redeem);
                    }
                    let err = AnyError::foreign(err);
                    if !multisig_not_enough_sigs {
                        errs.push(SignatureError {
                            input_index: input_index(i),
                            error: e!(OP, err).into(),
                        });
                    }
                } else {
                    let err = AnyError::foreign(err);
                    errs.push(SignatureError {
                        input_index: input_index(i),
                        error: e!(OP, err.clone()).into(),
                    });
                    err_eval = Some(err);
                }
            }
            match err_eval {
                Some(err) => Err(err),
                None => Ok(()),
            }
        });
        let res = res.map_err(|err| AnyError::from(e!(OP, err)));
        (sign_errors, res)
    }

    /// The previous output script of `prev_op` from the transaction the
    /// store holds (`wallet/wallet.go:4799-4810`).
    fn prev_out_script(&self, rtx: &ReadTx, prev_op: &OutPoint) -> Result<Vec<u8>, AnyError> {
        let mut r = rtx;
        let details = match self.tx_store().tx_details(&mut r, &Hash32(prev_op.hash.0)) {
            Ok(d) => d,
            Err(err) if err.is_kind(Kind::NotExist) => {
                return Err(errorf!("{prev_op} not found"));
            }
            Err(err) => return Err(err),
        };
        let outputs = &details.record.msg_tx().tx_out;
        match usize::try_from(prev_op.index)
            .ok()
            .and_then(|i| outputs.get(i))
        {
            Some(output) => Ok(output.pk_script.clone()),
            // Go indexes past the end and panics (QK-0493): an error with
            // the kind of Go's missing-transaction error (none) and a
            // text of dcr-purse's own.
            None => Err(errorf!(
                "{prev_op} {PREV_OUTPUT_OUT_OF_RANGE} {} outputs",
                outputs.len()
            )),
        }
    }

    /// Go's `CreateSignature` (`wallet/wallet.go:4914-4948`; spec 08
    /// §5.6): the signature of input `idx` of `tx` by the private key of
    /// `addr`, over the previous output script `prev_pk_script` with
    /// `hash_type` (DER, then the hash type byte), and the key's
    /// compressed public key.
    ///
    /// The key is read in one read transaction and the signature made
    /// after it ends, as in Go. `idx` is not checked against the inputs,
    /// as in Go: without `SigHashAnyOneCanPay` an index past them signs a
    /// hash that commits the script to no input, and the signature is
    /// returned (spec 08 §13 item 11, ADR-0012 Rule 1). With it, where Go
    /// slices past the inputs and panics, an `Invalid` error is returned
    /// (ADR-0012 Rule 2(a)).
    ///
    /// # Errors
    ///
    /// Under the operation `wallet.CreateSignature`: the address
    /// manager's (`Locked`, `NotExist`, `WatchingOnly`, an imported key's
    /// `Crypto` while locked, QK-0040; `invalid operation: no private key
    /// for P2SH address`); the signature hash's (`prev_pk_script` does not
    /// parse; `attempt to sign single input at index <idx> >= <n>
    /// outputs`); with `SigHashAnyOneCanPay` and `idx` past the inputs,
    /// kind `Invalid` over dcroxide's `cannot sign input <idx> of a
    /// transaction with <n> inputs: the input index is out of range`; a
    /// key that reduces to zero, `invalid privkey` from dcroxide's
    /// `raw_tx_in_signature`, where Go signs with it (QK-0682,
    /// `docs/PARITY.md`); and the store's.
    pub fn create_signature(
        &self,
        tx: &MsgTx,
        idx: u32,
        addr: &Address,
        hash_type: SigHashType,
        prev_pk_script: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), AnyError> {
        const OP: Op = Op::new("wallet.CreateSignature");
        let priv_key = self
            .store()
            .view(|rtx: &ReadTx| {
                let mut r = rtx;
                self.manager().private_key(&mut r, addr)
            })
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        let pub_key = priv_key.public_point().serialize_compressed();
        let key = Zeroizing::new(key_bytes(&priv_key));
        drop(priv_key);

        let idx = usize::try_from(idx).unwrap_or(usize::MAX);
        let sig = raw_tx_in_signature(
            tx,
            idx,
            prev_pk_script,
            hash_type,
            &key,
            SignatureType::EcdsaSecp256k1,
        )
        .map_err(|err| {
            let text = err.to_string();
            let anyone_can_pay = hash_type.0 & SIG_HASH_ANY_ONE_CAN_PAY.0 != 0;
            if anyone_can_pay && idx >= tx.tx_in.len() && text == out_of_range_text(idx, tx) {
                AnyError::from(e!(OP, Kind::Invalid, text))
            } else {
                AnyError::from(e!(OP, text))
            }
        })?;
        Ok((sig, pub_key.to_vec()))
    }

    /// Go's unexported `signP2PKHMsgTx` (`wallet/createtx.go:1989-2023`):
    /// signs every input of `msgtx` whose previous output, at the same
    /// index of `prev_outputs`, pays a single P2PKH address, with
    /// `SigHashAll` and the address manager's key, read in `tx`.
    ///
    /// Go takes the previous outputs as `[]Input` and reads only their
    /// `PrevOut`; they are taken here as the outputs themselves.
    ///
    /// An input whose previous script does not yield exactly one address
    /// is left unsigned without an error (QK-0266, reproduced: ADR-0012
    /// Rule 1; the transaction then fails the caller's
    /// [`validate_msg_tx`]).
    ///
    /// # Errors
    ///
    /// - `Number of prevOutputs (<n>) does not match number of tx inputs
    ///   (<m>)`, a plain error; nothing is signed.
    /// - A single address of another type: kind `Bug`, `previous output
    ///   address is not P2PKH`. Inputs before it stay signed, as in Go.
    /// - The address manager's, unwrapped.
    /// - The signer's under the operation `txscript.SignatureScript`;
    ///   inputs before it stay signed. For a key of zero the address
    ///   manager holds (an imported zero key) that is
    ///   `txscript.SignatureScript: invalid privkey`, kind-less, where Go
    ///   signs the input with it for the point at infinity and returns nil
    ///   (QK-0682; `docs/PARITY.md`, `purse-wallet` signing, item (6)).
    pub fn sign_p2pkh_msg_tx<S: StoreRead + ?Sized>(
        &self,
        msgtx: &mut MsgTx,
        prev_outputs: &[TxOut],
        tx: &mut S,
    ) -> Result<(), AnyError> {
        if prev_outputs.len() != msgtx.tx_in.len() {
            return Err(errorf!(
                "Number of prevOutputs ({}) does not match number of tx inputs ({})",
                prev_outputs.len(),
                msgtx.tx_in.len()
            ));
        }
        for (i, output) in prev_outputs.iter().enumerate() {
            let (_, addrs) =
                stdscript::extract_addrs(output.version, &output.pk_script, self.chain_params());
            let [addr] = addrs.as_slice() else {
                // QK-0266: skipped without an error, as in Go.
                continue;
            };
            if !matches!(addr, Address::PubKeyHashEcdsaSecp256k1V0 { .. }) {
                return Err(e!(Kind::Bug, "previous output address is not P2PKH").into());
            }
            let priv_key = self.manager().private_key(&mut *tx, addr)?;
            let key = Zeroizing::new(key_bytes(&priv_key));
            drop(priv_key);
            let sig_script = signature_script(
                msgtx,
                i,
                &output.pk_script,
                SIG_HASH_ALL,
                &key,
                SignatureType::EcdsaSecp256k1,
                true,
            )
            .map_err(|err| {
                AnyError::from(e!(Op::new("txscript.SignatureScript"), err.to_string()))
            })?;
            msgtx.tx_in[i].signature_script = sig_script;
        }
        Ok(())
    }
}

/// dcroxide's text for a signature hash computed for `idx` past the inputs
/// under `SigHashAnyOneCanPay`, where dcrd panics (dcroxide QK-0035).
fn out_of_range_text(idx: usize, tx: &MsgTx) -> String {
    format!(
        "cannot sign input {idx} of a transaction with {} inputs: the input index is out of range",
        tx.tx_in.len()
    )
}

/// Go's `validateTxInput` (`wallet/createtx.go:726-744`): checks that input
/// `i` of `tx` satisfies `prev_script`, the previous output script it
/// redeems, with [`SANITY_VERIFY_FLAGS`] at script version 0.
///
/// Go logs a failed execution at error level, with the outpoint and both
/// scripts, before returning; that log line is not written here (the
/// wallet has no logger until Phase 8).
///
/// # Errors
///
/// The script engine's, under `op`: one creating the engine (`i` past the
/// inputs among them) unwrapped further; one executing it with kind
/// `ScriptFailure`.
pub fn validate_tx_input(
    op: &Op,
    tx: &MsgTx,
    i: usize,
    prev_script: &[u8],
) -> Result<(), AnyError> {
    let script_err = |err: ScriptError| AnyError::foreign(err);
    let mut vm = Engine::new(
        prev_script,
        tx,
        i,
        SANITY_VERIFY_FLAGS,
        SCRIPT_VERSION_ASSUMED,
    )
    .map_err(|err| AnyError::from(e!(op, script_err(err))))?;
    vm.execute()
        .map_err(|err| AnyError::from(e!(op, Kind::ScriptFailure, script_err(err))))
}

/// Go's `validateMsgTx` (`wallet/createtx.go:746-757`): checks each input of
/// `tx` against the previous output script at the same index of
/// `prev_scripts`, stopping at the first failure. Only as many inputs as
/// there are scripts are checked; a script past the inputs fails as
/// [`validate_tx_input`] fails for an index past them.
///
/// # Errors
///
/// [`validate_tx_input`]'s, for the first input that fails.
pub fn validate_msg_tx(op: &Op, tx: &MsgTx, prev_scripts: &[Vec<u8>]) -> Result<(), AnyError> {
    for (i, prev_script) in prev_scripts.iter().enumerate() {
        validate_tx_input(op, tx, i, prev_script)?;
    }
    Ok(())
}
