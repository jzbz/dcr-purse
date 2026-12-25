// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Coinjoin transaction assembly, constant-time slot/output search, merged
//! signature validation, and `MsgMixSecrets::Commitment`
//! (`dcrd/mixing@v0.7.5/mixclient/coinjoin.go`, `client.go:2263-2288,2585-2606`,
//! Spec 12 §4.7, §5.8, §5.9.4).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PrivateKey;
use dcroxide_mixing::Secp256k1KeyPair;
use dcroxide_txscript::{
    Engine, OP_CHECKSIG, OP_DATA_20, OP_DUP, OP_EQUALVERIFY, OP_HASH160, OP_SSGEN, OP_SSRTX,
    OP_TGEN, ScriptFlags, stdaddr,
};
use dcroxide_wire::{
    MixPairReqUTXO, MsgMixConfirm, MsgMixPairReq, MsgMixSecrets, MsgTx, NULL_VALUE_IN, OutPoint,
    TxIn, TxOut,
};
use purse_dcrutil::txsort::in_place_sort;
use zeroize::Zeroize;

/// Size of a mixed message (HASH160 of a compressed P2PKH pubkey, 20 bytes).
pub const MSIZE: usize = 20;

/// Width in bytes of a canonical field element in `F = 2^127 - 1` (`16` bytes).
const FIELD_LEN: usize = 16;

/// Callback supplying `count` fresh 20-byte HASH160 mixed-output messages
/// (`mixclient.GenFunc`).
pub type GenFunc = Box<dyn Fn(u32) -> Result<Vec<[u8; MSIZE]>, String> + Send + Sync>;

/// Callback signing a single coinjoin input (`mixclient.Wallet.SignInput`).
pub trait CoinJoinSigner {
    /// Set `tx.tx_in[index].signature_script` for `prev_script`.
    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String>;
}

/// Errors from [`CoinJoin`] construction, confirmation, or signature merging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoinJoinError {
    /// One or more of the local peer's generated mixed outputs is missing from
    /// the assembled coinjoin (triggers blame assignment).
    MissingGen,
    /// A remote peer's CM signed a different transaction hash.
    SignedWrongTx,
    /// `GenFunc` returned an error.
    Gen(String),
    /// `GenFunc` returned a count different from `mcount`.
    GenWrongCount {
        /// Returned count.
        got: usize,
        /// Expected `mcount`.
        want: u32,
    },
    /// Failed to sign a UTXO ownership proof or coinjoin input.
    Sign(String),
    /// Merged coinjoin failed script validation on an input.
    ScriptValidation {
        /// Index of the failing input in the sorted coinjoin.
        input_index: usize,
        /// Identity of the peer that contributed the failing input.
        contributor: [u8; 33],
        /// Script engine error description.
        detail: String,
    },
}

impl fmt::Display for CoinJoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingGen => f.write_str("coinjoin is missing gen output"),
            Self::SignedWrongTx => f.write_str("peer signed incorrect mix transaction"),
            Self::Gen(e) => write!(f, "{e}"),
            Self::GenWrongCount { got, want } => {
                write!(
                    f,
                    "gen returned wrong message count: got {got}, want {want}"
                )
            }
            Self::Sign(e) => write!(f, "{e}"),
            Self::ScriptValidation {
                input_index,
                detail,
                ..
            } => write!(f, "input {input_index} failed script validation: {detail}"),
        }
    }
}

impl std::error::Error for CoinJoinError {}

/// Build a version-0 P2PKH pkScript for a 20-byte `hash160`.
#[must_use]
pub fn p2pkh_script(hash160: &[u8; MSIZE]) -> Vec<u8> {
    let mut script = Vec::with_capacity(25);
    script.push(OP_DUP);
    script.push(OP_HASH160);
    script.push(OP_DATA_20);
    script.extend_from_slice(hash160);
    script.push(OP_EQUALVERIFY);
    script.push(OP_CHECKSIG);
    script
}

/// Compute `MsgMixSecrets::Commitment` (`dcrd/wire@v1.8.0/msgmixsecrets.go:203-209`,
/// Spec 12 §4.7): hash of a copy of the secrets message with zeroed signature
/// and empty `seen_secrets`.
#[must_use]
pub fn secrets_commitment(
    identity: [u8; 33],
    session_id: [u8; 32],
    run: u32,
    seed: [u8; 32],
    sr_msgs: Vec<Vec<u8>>,
    dc_msgs: Vec<[u8; MSIZE]>,
) -> Hash {
    let msg = MsgMixSecrets {
        signature: [0u8; 64],
        identity,
        session_id,
        run,
        seed,
        slot_reserve_msgs: sr_msgs,
        dc_net_msgs: dc_msgs,
        seen_secrets: Vec::new(),
    };
    msg.mix_hash()
        .expect("secrets commitment hashing cannot fail for valid dimensions")
}

/// Constant-time search for `secret` among `roots` (`mixclient/client.go:2585-2606`,
/// Spec 12 §5.9.4).
///
/// Left-pads each value to 16 bytes (width of `F = 2^127 - 1`) and returns the
/// index of the **last** matching root, or `-1` if absent.
#[must_use]
pub fn const_time_slot_search(secret: &[u8], roots: &[Vec<u8>]) -> i32 {
    let mut s_pad = [0u8; FIELD_LEN];
    if secret.len() <= FIELD_LEN {
        s_pad[FIELD_LEN.saturating_sub(secret.len())..].copy_from_slice(secret);
    } else {
        // Canonical field elements fit in 16 bytes; copy low 16 if oversized.
        s_pad.copy_from_slice(&secret[secret.len().saturating_sub(FIELD_LEN)..]);
    }

    let mut slot: i32 = -1;
    let mut r_pad = [0u8; FIELD_LEN];
    for (i, root) in roots.iter().enumerate() {
        r_pad.fill(0);
        if root.len() <= FIELD_LEN {
            r_pad[FIELD_LEN.saturating_sub(root.len())..].copy_from_slice(root);
        } else {
            // An oversized (> 16 byte) root cannot equal a canonical 16-byte secret.
            continue;
        }
        let eq = ct_bytes_eq(&s_pad, &r_pad);
        slot = ct_select_i32(eq, i as i32, slot);
    }
    s_pad.zeroize();
    r_pad.zeroize();
    slot
}

/// Constant-time search for each script in `scripts` among `tx.tx_out` matching
/// `value`, `script_ver`, and script length (`mixclient/coinjoin.go:213-243`,
/// Spec 12 §5.8.4).
pub fn constant_time_output_search(
    tx: &MsgTx,
    value: i64,
    script_ver: u16,
    scripts: &[Vec<u8>],
) -> Result<Vec<usize>, CoinJoinError> {
    if scripts.is_empty() {
        return Ok(Vec::new());
    }
    let target_len = scripts[0].len();
    let mut scan: Vec<usize> = Vec::new();
    for (i, out) in tx.tx_out.iter().enumerate() {
        if out.value == value && out.version == script_ver && out.pk_script.len() == target_len {
            scan.push(i);
        }
    }

    let mut indices = Vec::with_capacity(scripts.len());
    let mut missing: u8 = 0;
    for s in scripts {
        let mut idx: i32 = -1;
        for &i in &scan {
            let eq = ct_bytes_eq(&tx.tx_out[i].pk_script, s);
            idx = ct_select_i32(eq, i as i32, idx);
        }
        let is_missing = u8::from(idx == -1);
        missing |= is_missing;
        indices.push(idx.max(0) as usize);
    }
    if missing != 0 {
        return Err(CoinJoinError::MissingGen);
    }
    Ok(indices)
}

#[inline]
fn ct_bytes_eq(a: &[u8], b: &[u8]) -> u8 {
    if a.len() != b.len() {
        return 0;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    // Returns 1 iff diff == 0, else 0 without branching on secret bytes.
    let nz = ((diff as u16).wrapping_sub(1) >> 8) as u8;
    core::hint::black_box(nz & 1)
}

#[inline]
fn ct_select_i32(cond: u8, a: i32, b: i32) -> i32 {
    let mask = i32::from(cond).wrapping_neg();
    core::hint::black_box((a & mask) | (b & !mask))
}

type OutPointKey = (Hash, u32, i8);

struct UtxoInfo {
    contributor: [u8; 33],
    h160: [u8; 20],
    opcode: u8,
}

/// Validate every input of a merged coinjoin transaction against the P2PKH
/// public keys declared in `prs` (`mixclient/client.go:2263-2288`, Spec 12 §5.8.5).
///
/// Returns `Ok(())` when every input passes script verification, or
/// `Err(CoinJoinError::ScriptValidation)` naming the failing input and peer.
pub fn validate_merged_coinjoin(tx: &MsgTx, prs: &[MsgMixPairReq]) -> Result<(), CoinJoinError> {
    let mut utxo_info: HashMap<OutPointKey, UtxoInfo> = HashMap::new();
    for pr in prs {
        for u in &pr.utxos {
            let h160 = stdaddr::hash160(&u.pub_key);
            utxo_info.insert(
                (u.out_point.hash, u.out_point.index, u.out_point.tree),
                UtxoInfo {
                    contributor: pr.identity,
                    h160,
                    opcode: u.opcode,
                },
            );
        }
    }

    let flags = ScriptFlags::DISCOURAGE_UPGRADABLE_NOPS
        | ScriptFlags::VERIFY_CHECK_LOCK_TIME_VERIFY
        | ScriptFlags::VERIFY_CHECK_SEQUENCE_VERIFY
        | ScriptFlags::VERIFY_CLEAN_STACK
        | ScriptFlags::VERIFY_SHA256
        | ScriptFlags::VERIFY_SIG_PUSH_ONLY
        | ScriptFlags::VERIFY_TREASURY;

    let mut script_buf = [0u8; 26];
    for (idx, tx_in) in tx.tx_in.iter().enumerate() {
        let key = (
            tx_in.previous_out_point.hash,
            tx_in.previous_out_point.index,
            tx_in.previous_out_point.tree,
        );
        let Some(&UtxoInfo {
            contributor,
            h160,
            opcode,
        }) = utxo_info.get(&key)
        else {
            return Err(CoinJoinError::ScriptValidation {
                input_index: idx,
                contributor: [0u8; 33],
                detail: "unknown coinjoin input outpoint".to_string(),
            });
        };

        // Build either plain 25-byte P2PKH or 26-byte stake/treasury-tagged
        // P2PKH (Spec 12 §5.8.5, Q46).
        script_buf[1] = OP_DUP;
        script_buf[2] = OP_HASH160;
        script_buf[3] = OP_DATA_20;
        script_buf[4..24].copy_from_slice(&h160);
        script_buf[24] = OP_EQUALVERIFY;
        script_buf[25] = OP_CHECKSIG;
        let pk_script: &[u8] = if opcode == 0 {
            &script_buf[1..]
        } else if opcode == OP_SSGEN || opcode == OP_SSRTX || opcode == OP_TGEN {
            script_buf[0] = opcode;
            &script_buf[..]
        } else {
            return Err(CoinJoinError::ScriptValidation {
                input_index: idx,
                contributor,
                detail: format!("unsupported coinjoin input opcode 0x{opcode:02x}"),
            });
        };

        let mut engine = Engine::new(pk_script, tx, idx, flags, 0).map_err(|e| {
            CoinJoinError::ScriptValidation {
                input_index: idx,
                contributor,
                detail: e.to_string(),
            }
        })?;
        engine
            .execute()
            .map_err(|e| CoinJoinError::ScriptValidation {
                input_index: idx,
                contributor,
                detail: e.to_string(),
            })?;
    }

    Ok(())
}

/// Validate every input of a merged coinjoin transaction against the P2PKH
/// public keys declared in `prs`, collecting **all** failing contributor
/// identities in `prs` order (`mixclient/client.go:2260-2340`, Spec 12 §5.8.5).
///
/// Returns an empty `Vec` when every input passes script validation.
#[must_use]
pub fn validate_merged_coinjoin_all_blamed(tx: &MsgTx, prs: &[MsgMixPairReq]) -> Vec<[u8; 33]> {
    let mut utxo_info: HashMap<OutPointKey, UtxoInfo> = HashMap::new();
    for pr in prs {
        for u in &pr.utxos {
            let h160 = stdaddr::hash160(&u.pub_key);
            utxo_info.insert(
                (u.out_point.hash, u.out_point.index, u.out_point.tree),
                UtxoInfo {
                    contributor: pr.identity,
                    h160,
                    opcode: u.opcode,
                },
            );
        }
    }

    let flags = ScriptFlags::DISCOURAGE_UPGRADABLE_NOPS
        | ScriptFlags::VERIFY_CHECK_LOCK_TIME_VERIFY
        | ScriptFlags::VERIFY_CHECK_SEQUENCE_VERIFY
        | ScriptFlags::VERIFY_CLEAN_STACK
        | ScriptFlags::VERIFY_SHA256
        | ScriptFlags::VERIFY_SIG_PUSH_ONLY
        | ScriptFlags::VERIFY_TREASURY;

    let mut blamed_outpoints: HashSet<OutPointKey> = HashSet::new();
    let mut script_buf = [0u8; 26];
    for (idx, tx_in) in tx.tx_in.iter().enumerate() {
        let key = (
            tx_in.previous_out_point.hash,
            tx_in.previous_out_point.index,
            tx_in.previous_out_point.tree,
        );
        let Some(&UtxoInfo { h160, opcode, .. }) = utxo_info.get(&key) else {
            blamed_outpoints.insert(key);
            continue;
        };

        script_buf[1] = OP_DUP;
        script_buf[2] = OP_HASH160;
        script_buf[3] = OP_DATA_20;
        script_buf[4..24].copy_from_slice(&h160);
        script_buf[24] = OP_EQUALVERIFY;
        script_buf[25] = OP_CHECKSIG;
        let pk_script: &[u8] = if opcode == 0 {
            &script_buf[1..]
        } else if opcode == OP_SSGEN || opcode == OP_SSRTX || opcode == OP_TGEN {
            script_buf[0] = opcode;
            &script_buf[..]
        } else {
            blamed_outpoints.insert(key);
            continue;
        };

        let ok = Engine::new(pk_script, tx, idx, flags, 0)
            .and_then(|mut eng| eng.execute())
            .is_ok();
        if !ok {
            blamed_outpoints.insert(key);
        }
    }

    if blamed_outpoints.is_empty() {
        return Vec::new();
    }

    let mut blamed = Vec::new();
    for pr in prs {
        if pr.utxos.iter().any(|u| {
            blamed_outpoints.contains(&(u.out_point.hash, u.out_point.index, u.out_point.tree))
        }) {
            blamed.push(pr.identity);
        }
    }
    if blamed.is_empty() {
        // An unknown input outpoint not belonging to any PR failed validation;
        // never return an empty Vec ("all valid").
        blamed.push([0u8; 33]);
    }
    blamed
}

type SharedGenFunc = Arc<dyn Fn(u32) -> Result<Vec<[u8; MSIZE]>, String> + Send + Sync>;

/// Per-request StakeShuffle coinjoin descriptor and assembly state
/// (`dcrd/mixing@v0.7.5/mixclient/coinjoin.go:39-295`).
pub struct CoinJoin {
    gen_func: SharedGenFunc,
    tx: MsgTx,
    tx_hash: Hash,
    change: Option<TxOut>,
    prev_scripts: HashMap<(Hash, u32, i8), Vec<u8>>,
    contributed: HashMap<(Hash, u32, i8), [u8; 33]>,
    pr_utxos: Vec<MixPairReqUTXO>,
    my_inputs: Vec<usize>,
    gen_scripts: Vec<Vec<u8>>,
    mixed_indices: Vec<usize>,
    mix_value: i64,
    input_value: i64,
    pr_expiry: u32,
    mcount: u32,
}

impl fmt::Debug for CoinJoin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoinJoin")
            .field("mix_value", &self.mix_value)
            .field("input_value", &self.input_value)
            .field("pr_expiry", &self.pr_expiry)
            .field("mcount", &self.mcount)
            .field("utxo_count", &self.pr_utxos.len())
            .field("has_change", &self.change.is_some())
            .finish_non_exhaustive()
    }
}

impl CoinJoin {
    /// Create a new [`CoinJoin`] descriptor (`mixclient.NewCoinJoin`,
    /// version 1, lock time 0, expiry 0).
    #[must_use]
    pub fn new(
        gen_func: GenFunc,
        change: Option<TxOut>,
        mix_value: i64,
        pr_expiry: u32,
        mcount: u32,
    ) -> Self {
        let tx = MsgTx {
            ser_type: dcroxide_wire::TxSerializeType::Full,
            version: 1,
            tx_in: Vec::new(),
            tx_out: Vec::new(),
            lock_time: 0,
            expiry: 0,
        };
        Self {
            gen_func: Arc::from(gen_func),
            tx,
            tx_hash: Hash::ZERO,
            change,
            prev_scripts: HashMap::new(),
            contributed: HashMap::new(),
            pr_utxos: Vec::new(),
            my_inputs: Vec::new(),
            gen_scripts: Vec::new(),
            mixed_indices: Vec::new(),
            mix_value,
            input_value: 0,
            pr_expiry,
            mcount,
        }
    }

    /// Add a wallet input to this coinjoin request, generating its UTXO
    /// ownership proof over `pr_expiry` (`mixclient/coinjoin.go:86-117`).
    ///
    /// Does not retain `priv_key`. Sets `opcode` to `prev_script[0]` when it
    /// is `OP_SSGEN`, `OP_SSRTX`, or `OP_TGEN`, else `0`.
    pub fn add_input(
        &mut self,
        out_point: OutPoint,
        value_in: i64,
        prev_script: &[u8],
        priv_key: &PrivateKey,
    ) -> Result<(), CoinJoinError> {
        let pub_bytes = priv_key.public_key().serialize_compressed();
        let kp = Secp256k1KeyPair {
            pub_key: pub_bytes.to_vec(),
            priv_key: priv_key.clone(),
        };
        let sig = kp
            .sign_utxo_proof(self.pr_expiry)
            .map_err(|e| CoinJoinError::Sign(e.to_string()))?;

        let opcode = prev_script.first().copied().unwrap_or(0);
        let opcode = if opcode == OP_SSGEN || opcode == OP_SSRTX || opcode == OP_TGEN {
            opcode
        } else {
            0
        };

        self.pr_utxos.push(MixPairReqUTXO {
            out_point,
            script: Vec::new(),
            pub_key: pub_bytes.to_vec(),
            signature: sig.to_vec(),
            opcode,
        });
        self.prev_scripts.insert(
            (out_point.hash, out_point.index, out_point.tree),
            prev_script.to_vec(),
        );
        self.input_value = self.input_value.wrapping_add(value_in);
        Ok(())
    }

    /// Configured mixed output denomination (atoms).
    #[must_use]
    pub fn mix_value(&self) -> i64 {
        self.mix_value
    }

    /// Total contributed input value (atoms).
    #[must_use]
    pub fn input_value(&self) -> i64 {
        self.input_value
    }

    /// Pair request expiry height.
    #[must_use]
    pub fn pr_expiry(&self) -> u32 {
        self.pr_expiry
    }

    /// Number of mixed outputs requested.
    #[must_use]
    pub fn mcount(&self) -> u32 {
        self.mcount
    }

    /// Optional change output.
    #[must_use]
    pub fn change(&self) -> Option<&TxOut> {
        self.change.as_ref()
    }

    /// Contributed PR UTXO descriptors.
    #[must_use]
    pub fn pr_utxos(&self) -> &[MixPairReqUTXO] {
        &self.pr_utxos
    }

    /// Current coinjoin transaction (fully signed after successful run, OQ4 (a)).
    #[must_use]
    pub fn tx(&self) -> &MsgTx {
        &self.tx
    }

    /// Replace the stored transaction with the fully signed merged transaction
    /// after session completion (OQ4 (a), fixing Go's Q41/Q3 half-signed copy
    /// on 2nd+ local requests in the same session).
    pub fn set_final_tx(&mut self, tx: MsgTx) {
        self.tx_hash = tx.tx_hash();
        self.tx = tx;
    }

    /// Replace the recorded output indices of this request's mixed outputs in
    /// [`Self::tx`], in `gen` order.
    pub fn set_mixed_indices(&mut self, indices: Vec<usize>) {
        self.mixed_indices = indices;
    }

    /// Clone a clean per-run coinjoin template sharing the same `gen_func`,
    /// PR inputs, change output, and denomination but an empty transaction
    /// (OQ2 `Q14`: per-run coinjoin isolation).
    pub(crate) fn clone_template(&self) -> Self {
        Self {
            gen_func: Arc::clone(&self.gen_func),
            tx: MsgTx {
                ser_type: dcroxide_wire::TxSerializeType::Full,
                version: self.tx.version,
                tx_in: Vec::new(),
                tx_out: Vec::new(),
                lock_time: self.tx.lock_time,
                expiry: self.tx.expiry,
            },
            tx_hash: Hash::ZERO,
            change: self.change.clone(),
            prev_scripts: self.prev_scripts.clone(),
            contributed: HashMap::new(),
            pr_utxos: self.pr_utxos.clone(),
            my_inputs: Vec::new(),
            gen_scripts: self.gen_scripts.clone(),
            mixed_indices: Vec::new(),
            mix_value: self.mix_value,
            input_value: self.input_value,
            pr_expiry: self.pr_expiry,
            mcount: self.mcount,
        }
    }

    /// Set the expected generated mixed output scripts directly from a peer's
    /// `dc_msg` vector (`p2pkh_script` of each 20-byte message).
    pub(crate) fn set_gen_scripts_from_msgs(&mut self, msgs: &[[u8; MSIZE]]) {
        self.gen_scripts = msgs.iter().map(p2pkh_script).collect();
    }

    /// Output indexes of this request's mixed outputs in [`Self::tx`], in `gen`
    /// order.
    #[must_use]
    pub fn mixed_indices(&self) -> &[usize] {
        &self.mixed_indices
    }

    /// Reset transaction inputs/outputs from all session `prs`
    /// (`mixclient/coinjoin.go:121-151`, Spec 12 §5.8.1 & Q22 null witness
    /// values: `value_in = -1`, `block_height = 0`, `block_index = 0xffffffff`).
    pub fn reset_unmixed(&mut self, prs: &[MsgMixPairReq]) {
        self.tx.tx_in.clear();
        self.tx.tx_out.clear();
        self.mixed_indices.clear();
        self.my_inputs.clear();
        self.contributed.clear();
        self.tx.version = 1;
        self.tx.lock_time = 0;
        self.tx.expiry = 0;

        for pr in prs {
            for u in &pr.utxos {
                self.tx.tx_in.push(TxIn {
                    value_in: NULL_VALUE_IN,
                    block_height: 0,
                    block_index: u32::MAX,
                    previous_out_point: u.out_point,
                    sequence: u32::MAX,
                    signature_script: Vec::new(),
                });
                self.contributed.insert(
                    (u.out_point.hash, u.out_point.index, u.out_point.tree),
                    pr.identity,
                );
            }
            if let Some(ch) = &pr.change {
                self.tx.tx_out.push(ch.clone());
            }
        }
    }

    /// Invoke `gen_func` to produce `mcount` fresh HASH160 messages and record
    /// their P2PKH scripts for later constant-time confirmation
    /// (`mixclient/coinjoin.go:155-171`).
    pub fn generate(&mut self) -> Result<Vec<[u8; MSIZE]>, CoinJoinError> {
        let gens = (self.gen_func)(self.mcount).map_err(CoinJoinError::Gen)?;
        if gens.len() != self.mcount as usize {
            return Err(CoinJoinError::GenWrongCount {
                got: gens.len(),
                want: self.mcount,
            });
        }
        self.gen_scripts = gens.iter().map(p2pkh_script).collect();
        Ok(gens)
    }

    /// Append a P2PKH mixed output for a 20-byte HASH160 message; other lengths
    /// are ignored (`mixclient/coinjoin.go:174-187`).
    pub fn add_mixed_message(&mut self, msg: &[u8]) {
        let Ok(arr): Result<&[u8; MSIZE], _> = msg.try_into() else {
            return;
        };
        self.tx.tx_out.push(TxOut {
            value: self.mix_value,
            version: 0,
            pk_script: p2pkh_script(arr),
        });
    }

    /// Sort the coinjoin transaction canonically (`txsort::in_place_sort`),
    /// record local input indices, and cache `tx_hash`
    /// (`mixclient/coinjoin.go:195-207`).
    pub fn sort(&mut self) {
        in_place_sort(&mut self.tx);
        self.my_inputs.clear();
        for (i, tx_in) in self.tx.tx_in.iter().enumerate() {
            let key = (
                tx_in.previous_out_point.hash,
                tx_in.previous_out_point.index,
                tx_in.previous_out_point.tree,
            );
            if self.prev_scripts.contains_key(&key) {
                self.my_inputs.push(i);
            }
        }
        self.tx_hash = self.tx.tx_hash();
    }

    /// Verify in constant time that all generated mixed outputs are present in
    /// the sorted coinjoin, then sign all local inputs via `signer`
    /// (`mixclient/coinjoin.go:248-264`).
    pub fn confirm(&mut self, signer: &dyn CoinJoinSigner) -> Result<(), CoinJoinError> {
        let gen_indices =
            constant_time_output_search(&self.tx, self.mix_value, 0, &self.gen_scripts)?;
        for &idx in &self.my_inputs {
            let op = self.tx.tx_in[idx].previous_out_point;
            let key = (op.hash, op.index, op.tree);
            let prev_script = self
                .prev_scripts
                .get(&key)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            signer
                .sign_input(&mut self.tx, idx, prev_script)
                .map_err(CoinJoinError::Sign)?;
        }
        self.mixed_indices = gen_indices;
        Ok(())
    }

    /// Merge input signatures contributed by `cm.identity` from a peer's
    /// confirmation message (`mixclient/coinjoin.go:271-285`).
    pub fn merge_signatures(&mut self, cm: &MsgMixConfirm) -> Result<(), CoinJoinError> {
        if cm.mix.tx_hash() != self.tx_hash {
            return Err(CoinJoinError::SignedWrongTx);
        }
        if cm.mix.tx_in.len() != self.tx.tx_in.len() {
            return Err(CoinJoinError::SignedWrongTx);
        }
        for (i, tx_in) in cm.mix.tx_in.iter().enumerate() {
            let op = tx_in.previous_out_point;
            let key = (op.hash, op.index, op.tree);
            if self.contributed.get(&key) == Some(&cm.identity) {
                self.tx.tx_in[i].signature_script = tx_in.signature_script.clone();
            }
        }
        Ok(())
    }

    /// Cached sorted transaction hash.
    #[must_use]
    pub fn tx_hash(&self) -> Hash {
        self.tx_hash
    }
}
