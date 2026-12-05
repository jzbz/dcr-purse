// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! In-process `dcroxide-mempool` acceptance harness for `dcr-purse` case files.
//!
//! Mirrors `tools/mempoolgen/verdicts_export_test.go` one-for-one using
//! `dcroxide_mempool::TxPool` on simnet:
//!
//! - `dcroxide_chaincfg::simnet_params()`;
//! - `Policy::min_relay_tx_fee = 10_000` atoms/kB (`1e4`, dcrd's default);
//! - `Policy::accept_non_std = false` (standardness enforced);
//! - `Policy::max_sig_ops_per_tx = MAX_SIG_OPS_PER_BLOCK / 5`;
//! - `Policy::enable_ancestor_tracking = true`, `max_orphan_txs = 5`,
//!   `max_orphan_tx_size = 1000`, `allow_old_votes = false`,
//!   `max_vote_age = params.coinbase_maturity`;
//! - `best_height = case.tip_height`, `past_median_time = 1_767_225_600`,
//!   treasury agenda active per `case.treasury` (and `VERIFY_TREASURY` toggled
//!   on `StandardVerifyFlags` as dcrd's `SetTreasuryAgendaActive` does);
//! - every funding transaction checked with `check_transaction` under the
//!   pool's `determine_check_tx_flags()` before its outputs are inserted as
//!   fake mined UTXOs (`add_tx_outs(&ftx, height, 0, false)`);
//! - `process_transaction(&tx, false, case.allow_high_fees, 0)`.

use std::collections::{BTreeMap, BTreeSet};

use dcroxide_blockchain::sequencelock::SequenceLock;
use dcroxide_blockchain::utxoview::UtxoView;
use dcroxide_blockchain::validate::{MAX_SIG_OPS_PER_BLOCK, check_transaction};
use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_mempool::{
    BASE_STANDARD_VERIFY_FLAGS, Policy, PoolChain, PoolError, RuleErrorSource, TxPool,
    UNMINED_HEIGHT,
};
use dcroxide_txscript::ScriptFlags;
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, SEQUENCE_LOCK_TIME_DISABLED,
    SEQUENCE_LOCK_TIME_GRANULARITY, SEQUENCE_LOCK_TIME_IS_SECONDS, SEQUENCE_LOCK_TIME_MASK,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// dcrd's default minimum relay fee, in atoms/kB (`purseMinRelayTxFee`).
pub const MIN_RELAY_TX_FEE: i64 = 10_000;

/// Fixed past median time in Unix seconds (`2026-01-01T00:00:00Z`,
/// `purseMedianTime`).
pub const PAST_MEDIAN_TIME: i64 = 1_767_225_600;

/// One funding transaction entry in a case line.
#[derive(Clone, Debug)]
pub struct FundingCase {
    /// Hex-encoded serialized transaction.
    pub tx: String,
    /// Height at which the funding transaction's outputs are mined.
    pub height: i64,
}

/// One parsed case line from a `tools/mempoolgen` case file.
#[derive(Clone, Debug)]
pub struct MempoolCase {
    /// Unique case name.
    pub name: String,
    /// Whether the treasury agenda is active for this case.
    pub treasury: bool,
    /// Chain tip height for this case.
    pub tip_height: i64,
    /// Funding transactions providing the UTXOs spent by `tx`.
    pub funding: Vec<FundingCase>,
    /// Hex-encoded serialized transaction under test.
    pub tx: String,
    /// Whether `ProcessTransaction` allows fees above `maxRelayFeeMultiplier`.
    pub allow_high_fees: bool,
}

/// The verdict produced by [`judge_case`], matching the fields of
/// `tools/mempoolgen/verdicts_export_test.go`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerdictKind {
    /// The transaction entered the pool and is present in it.
    Accepted,
    /// The transaction was refused by `process_transaction`.
    Rejected {
        /// Mempool `ErrorKind` name, or empty if the error is a chain rule error.
        kind: String,
        /// Blockchain `RuleErrorKind` name, or empty if the error is a mempool error.
        chain: String,
        /// Error description.
        error: String,
    },
    /// Funding transaction `funding` failed `check_transaction`.
    FundingInvalid {
        /// Zero-based index of the refused funding transaction.
        funding: usize,
        /// Always empty (funding checks come from `blockchain::check_transaction`).
        kind: String,
        /// Blockchain `RuleErrorKind` name.
        chain: String,
        /// Error description.
        error: String,
    },
}

/// One case verdict paired with its name and transaction hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// Case name.
    pub name: String,
    /// Transaction hash in display order (`Hash::to_string()`).
    pub hash: String,
    /// Outcome.
    pub outcome: VerdictKind,
}

impl Verdict {
    /// Formats the verdict outcome as `crates/purse-txauthor/tests/mempool.rs`'s
    /// `outcome()` helper does: `"accepted"`, `"<kind>/<chain>"`, or
    /// `"funding-invalid:<kind>/<chain>"`.
    pub fn outcome_tag(&self) -> String {
        match &self.outcome {
            VerdictKind::Accepted => "accepted".to_owned(),
            VerdictKind::Rejected { kind, chain, .. } => format!("{kind}/{chain}"),
            VerdictKind::FundingInvalid { kind, chain, .. } => {
                format!("funding-invalid:{kind}/{chain}")
            }
        }
    }
}

/// Decodes an even-length hex string.
pub fn unhex(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err(format!("odd hex length {}", s.len()));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for pair in chunks {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("invalid hex byte 0x{b:02x}")),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Decodes a hex-encoded `MsgTx`, refusing trailing bytes.
pub fn decode_tx(s: &str) -> Result<MsgTx, String> {
    let raw = unhex(s)?;
    let (tx, consumed) = MsgTx::from_bytes(&raw).map_err(|e| format!("deserialize tx: {e}"))?;
    if consumed != raw.len() {
        return Err(format!(
            "{} bytes after the transaction",
            raw.len() - consumed
        ));
    }
    Ok(tx)
}

/// Extracts non-comment, non-empty body lines and their SHA-256 hex digest
/// (each line followed by `\n`), matching `purseBody` in
/// `tools/mempoolgen/verdicts_export_test.go`.
pub fn parse_body(text: &str) -> (Vec<&str>, String) {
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
    (lines, hex_encode(&hasher.finalize()))
}

/// Returns the trimmed value of the first comment header line starting with `key`.
pub fn header_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
}

/// Parses and integrity-checks a `tools/mempoolgen` case file, returning its
/// body SHA-256 digest and parsed cases.
pub fn parse_cases_file(text: &str) -> Result<(String, Vec<MempoolCase>), String> {
    let (lines, body_hash) = parse_body(text);
    let want_entries =
        header_value(text, "# entries:").ok_or_else(|| "missing '# entries:' header".to_owned())?;
    if want_entries != lines.len().to_string() {
        return Err(format!(
            "case file has {} entries, header says {want_entries:?}",
            lines.len()
        ));
    }
    let want_hash = header_value(text, "# body-sha256:")
        .ok_or_else(|| "missing '# body-sha256:' header".to_owned())?;
    if want_hash != body_hash {
        return Err(format!(
            "case file body hash {body_hash}, header says {want_hash:?}"
        ));
    }

    let mut seen = BTreeSet::new();
    let mut cases = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("case {idx}: json: {e}"))?;
        let name = v["name"]
            .as_str()
            .ok_or_else(|| format!("case {idx}: missing string name"))?
            .to_owned();
        if name.is_empty() || !seen.insert(name.clone()) {
            return Err(format!("case {idx}: empty or repeated name {name:?}"));
        }
        let treasury = v["treasury"]
            .as_bool()
            .ok_or_else(|| format!("case {name}: missing bool treasury"))?;
        let tip_height = v["tip_height"]
            .as_i64()
            .ok_or_else(|| format!("case {name}: missing i64 tip_height"))?;
        let allow_high_fees = v["allow_high_fees"]
            .as_bool()
            .ok_or_else(|| format!("case {name}: missing bool allow_high_fees"))?;
        let tx = v["tx"]
            .as_str()
            .ok_or_else(|| format!("case {name}: missing string tx"))?
            .to_owned();
        let funding_arr = v["funding"]
            .as_array()
            .ok_or_else(|| format!("case {name}: missing array funding"))?;
        let mut funding = Vec::with_capacity(funding_arr.len());
        for (fi, fv) in funding_arr.iter().enumerate() {
            let ftx = fv["tx"]
                .as_str()
                .ok_or_else(|| format!("case {name}: funding {fi}: missing string tx"))?
                .to_owned();
            let height = fv["height"]
                .as_i64()
                .ok_or_else(|| format!("case {name}: funding {fi}: missing i64 height"))?;
            funding.push(FundingCase { tx: ftx, height });
        }
        cases.push(MempoolCase {
            name,
            treasury,
            tip_height,
            funding,
            tx,
            allow_high_fees,
        });
    }
    Ok((body_hash, cases))
}

/// Fake chain mirroring dcrd's `internal/mempool/mempool_test.go` `fakeChain`
/// as configured by `tools/mempoolgen/verdicts_export_test.go`.
struct FakeChain {
    utxos: UtxoView,
    utxo_times: BTreeMap<([u8; 32], u32, i8), i64>,
    best_header: BlockHeader,
    best_hash: Hash,
    best_height: i64,
    median_time: i64,
    treasury_active: bool,
    script_flags: ScriptFlags,
}

impl FakeChain {
    fn new(tip_height: i64, treasury_active: bool) -> Self {
        let mut script_flags = BASE_STANDARD_VERIFY_FLAGS;
        if treasury_active {
            script_flags = script_flags.union(ScriptFlags::VERIFY_TREASURY);
        }
        // Mirror dcrd's `newPoolHarness`: mock best block is an empty
        // `wire.MsgBlock{}` whose zero header is stored under its block hash.
        let (best_header, _) =
            BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD]).expect("zeroed block header");
        let best_hash = best_header.block_hash();
        Self {
            utxos: UtxoView::new(),
            utxo_times: BTreeMap::new(),
            best_header,
            best_hash,
            best_height: tip_height,
            median_time: PAST_MEDIAN_TIME,
            treasury_active,
            script_flags,
        }
    }
}

impl PoolChain for FakeChain {
    fn next_stake_difficulty(&self) -> Result<i64, String> {
        Ok(0)
    }

    fn fetch_utxo_view(
        &self,
        tx: &MsgTx,
        tx_hash: &Hash,
        tree: i8,
        _tree_valid: bool,
    ) -> Result<UtxoView, String> {
        let mut view = UtxoView::new();
        for tx_out_idx in 0..tx.tx_out.len() as u32 {
            let outpoint = OutPoint {
                hash: *tx_hash,
                index: tx_out_idx,
                tree,
            };
            if let Some(entry) = self.utxos.lookup_entry(&outpoint) {
                view.insert_entry(&outpoint, entry.clone());
            }
        }
        for tx_in in &tx.tx_in {
            if let Some(entry) = self.utxos.lookup_entry(&tx_in.previous_out_point) {
                view.insert_entry(&tx_in.previous_out_point, entry.clone());
            }
        }
        Ok(view)
    }

    fn best_hash(&self) -> Hash {
        self.best_hash
    }

    fn best_height(&self) -> i64 {
        self.best_height
    }

    fn winning_tickets_by_hash(&self, _hash: &Hash) -> Result<Vec<Hash>, String> {
        Ok(Vec::new())
    }

    fn header_by_hash(&self, hash: &Hash) -> Option<BlockHeader> {
        if *hash == self.best_hash {
            Some(self.best_header)
        } else {
            None
        }
    }

    fn past_median_time(&self) -> i64 {
        self.median_time
    }

    fn calc_sequence_lock(
        &self,
        tx: &MsgTx,
        _tx_hash: &Hash,
        view: &UtxoView,
    ) -> Result<SequenceLock, PoolError> {
        let mut lock = SequenceLock {
            min_height: -1,
            min_time: -1,
        };
        if tx.version < 2
            || dcroxide_standalone::is_coin_base_tx(tx, false)
            || dcroxide_stake::is_ssgen(tx)
        {
            return Ok(lock);
        }
        for tx_in in &tx.tx_in {
            let sequence_num = tx_in.sequence;
            if sequence_num & SEQUENCE_LOCK_TIME_DISABLED != 0 {
                continue;
            }
            let Some(utxo) = view.lookup_entry(&tx_in.previous_out_point) else {
                return Err(PoolError::Other(format!(
                    "output {:?} referenced from transaction does not exist",
                    tx_in.previous_out_point
                )));
            };
            let mut input_height = utxo.block_height();
            if input_height == UNMINED_HEIGHT {
                input_height = self.best_height + 1;
            }
            let relative_lock = i64::from(sequence_num & SEQUENCE_LOCK_TIME_MASK);
            if sequence_num & SEQUENCE_LOCK_TIME_IS_SECONDS != 0 {
                let key = (
                    tx_in.previous_out_point.hash.0,
                    tx_in.previous_out_point.index,
                    tx_in.previous_out_point.tree,
                );
                let median_time = self.utxo_times.get(&key).copied().unwrap_or(0);
                let relative_secs = relative_lock << SEQUENCE_LOCK_TIME_GRANULARITY;
                let min_time = median_time + relative_secs - 1;
                if min_time > lock.min_time {
                    lock.min_time = min_time;
                }
            } else {
                let min_height = input_height + relative_lock - 1;
                if min_height > lock.min_height {
                    lock.min_height = min_height;
                }
            }
        }
        Ok(lock)
    }

    fn is_treasury_agenda_active(&self) -> Result<bool, String> {
        Ok(self.treasury_active)
    }

    fn is_auto_revocations_agenda_active(&self) -> Result<bool, String> {
        Ok(false)
    }

    fn is_subsidy_split_agenda_active(&self) -> Result<bool, String> {
        Ok(false)
    }

    fn is_subsidy_split_r2_agenda_active(&self) -> Result<bool, String> {
        Ok(false)
    }

    fn tspend_mined_on_ancestor(&self, _tspend: &Hash) -> Result<(), String> {
        Ok(())
    }

    fn standard_verify_flags(&self) -> Result<ScriptFlags, String> {
        Ok(self.script_flags)
    }

    fn now_unix(&self) -> i64 {
        PAST_MEDIAN_TIME
    }

    fn now_mono_nanos(&self) -> i64 {
        0
    }

    fn random_u64(&self) -> u64 {
        0
    }
}

/// Extracts `(mempool_kind, chain_kind)` from a [`PoolError`], matching
/// `purseRefuse` in `tools/mempoolgen/verdicts_export_test.go`.
fn pool_error_kinds(err: &PoolError) -> (String, String) {
    match err {
        PoolError::Rule(rule) => match &rule.err {
            RuleErrorSource::Mempool(kind) => (kind.kind_name().to_owned(), String::new()),
            RuleErrorSource::Chain(chain) => (String::new(), chain.kind.kind_name().to_owned()),
        },
        PoolError::Other(_) => (String::new(), String::new()),
    }
}

/// Runs one [`MempoolCase`] on a fresh simnet `dcroxide_mempool::TxPool` with
/// `MinRelayTxFee = 1e4` atoms/kB and `AcceptNonStd = false`.
pub fn judge_case(case: &MempoolCase) -> Result<Verdict, String> {
    let params = simnet_params();
    let chain = FakeChain::new(case.tip_height, case.treasury);
    let policy = Policy {
        accept_non_std: false,
        max_orphan_txs: 5,
        max_orphan_tx_size: 1000,
        max_sig_ops_per_tx: MAX_SIG_OPS_PER_BLOCK / 5,
        min_relay_tx_fee: MIN_RELAY_TX_FEE,
        allow_old_votes: false,
        max_vote_age: params.coinbase_maturity,
        enable_ancestor_tracking: true,
    };
    let mut pool = TxPool::new(chain, policy, &params);

    let tx = decode_tx(&case.tx).map_err(|e| format!("{}: tx: {e}", case.name))?;
    let tx_hash = tx.tx_hash();
    let hash = tx_hash.to_string();

    let flags = pool
        .determine_check_tx_flags()
        .map_err(|e| format!("{}: determine_check_tx_flags: {e:?}", case.name))?;

    let mut funding_txs = Vec::with_capacity(case.funding.len());
    for (idx, f) in case.funding.iter().enumerate() {
        let ftx = decode_tx(&f.tx).map_err(|e| format!("{}: funding {idx}: {e}", case.name))?;
        if let Err(err) = check_transaction(&ftx, &params, flags) {
            return Ok(Verdict {
                name: case.name.clone(),
                hash,
                outcome: VerdictKind::FundingInvalid {
                    funding: idx,
                    kind: String::new(),
                    chain: err.kind.kind_name().to_owned(),
                    error: format!("{err}"),
                },
            });
        }
        funding_txs.push((ftx, f.height));
    }

    for (ftx, height) in &funding_txs {
        // Mirror dcrd `AddFakeUTXO`: block_index = 0, noTreasury = false.
        pool.chain.utxos.add_tx_outs(ftx, *height, 0, false);
    }

    match pool.process_transaction(&tx, false, case.allow_high_fees, 0) {
        Ok(accepted) => {
            if accepted.len() != 1 || !pool.have_transaction(&tx_hash) {
                return Err(format!(
                    "{}: accepted {} transactions; in the pool: {}",
                    case.name,
                    accepted.len(),
                    pool.have_transaction(&tx_hash)
                ));
            }
            Ok(Verdict {
                name: case.name.clone(),
                hash,
                outcome: VerdictKind::Accepted,
            })
        }
        Err(err) => {
            let (kind, chain) = pool_error_kinds(&err);
            Ok(Verdict {
                name: case.name.clone(),
                hash,
                outcome: VerdictKind::Rejected {
                    kind,
                    chain,
                    error: format!("{err}"),
                },
            })
        }
    }
}
