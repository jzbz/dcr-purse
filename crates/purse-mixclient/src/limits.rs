// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Coinjoin transaction size estimation and PR size limiting
//! (`dcrd/mixing@v0.7.5/mixclient/limits.go` and `client.go:1650-1690`,
//! Spec 12 §5.6.4, Quirk Q4).

use std::fmt;

use dcroxide_mixing::{MAX_MIX_TX_SERIALIZE_SIZE, MAX_MTOT, MAX_PEERS};
use dcroxide_wire::{MsgMixPairReq, TxOut};

/// `const`-compatible mirror of `dcroxide_wire::var_int_serialize_size`.
const fn var_int_size(val: u64) -> usize {
    if val < 0xfd {
        1
    } else if val <= 0xffff {
        3
    } else if val <= 0xffff_ffff {
        5
    } else {
        9
    }
}

/// Worst-case P2PKH v0 signature script size (`1 + 73 + 1 + 33 = 108`).
pub const REDEEM_P2PKH_V0_SIG_SCRIPT_SIZE: usize = 1 + 73 + 1 + 33;
/// P2PKH v0 pkScript size (`1 + 1 + 1 + 20 + 1 + 1 = 25`).
pub const P2PKH_V0_PK_SCRIPT_SIZE: usize = 1 + 1 + 1 + 20 + 1 + 1;
/// Worst-case serialized size of one P2PKH v0 input (`166` bytes).
pub const EST_REDEEM_P2PKH_V0_INPUT_SIZE: usize =
    estimate_input_size(REDEEM_P2PKH_V0_SIG_SCRIPT_SIZE);

/// Returned when adding a peer's inputs and outputs would reach or exceed
/// [`MAX_MIX_TX_SERIALIZE_SIZE`] (`100_000` bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeLimitError;

impl fmt::Display for SizeLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("tx size would exceed standardness rules")
    }
}

impl std::error::Error for SizeLimitError {}

/// Worst-case serialized size of a transaction input with `script_size`-byte
/// signature script (`mixclient/limits.go:25-36`).
#[must_use]
pub const fn estimate_input_size(script_size: usize) -> usize {
    // 32 (prev hash) + 4 (index) + 1 (tree) + 8 (amount) + 4 (height)
    // + 4 (block index) + 4 (sequence) = 57 fixed bytes.
    57usize
        .saturating_add(var_int_size(script_size as u64))
        .saturating_add(script_size)
}

/// Worst-case serialized size of a transaction output with `script_size`-byte
/// pkScript (`mixclient/limits.go:39-44`).
#[must_use]
pub const fn estimate_output_size(script_size: usize) -> usize {
    // 8 (value) + 2 (version) = 10 fixed bytes.
    10usize
        .saturating_add(var_int_size(script_size as u64))
        .saturating_add(script_size)
}

/// Worst-case serialized size of a coinjoin transaction with `inputs` P2PKH v0
/// inputs and `output_script_sizes` outputs (`mixclient/limits.go:46-58`).
#[must_use]
pub fn estimate_p2pkh_v0_serialize_size(inputs: usize, output_script_sizes: &[usize]) -> usize {
    let tx_ins_size = inputs.saturating_mul(EST_REDEEM_P2PKH_V0_INPUT_SIZE);
    let tx_outs_size: usize = output_script_sizes.iter().fold(0usize, |acc, &sz| {
        acc.saturating_add(estimate_output_size(sz))
    });
    12usize
        .saturating_add(2usize.saturating_mul(var_int_size(inputs as u64)))
        .saturating_add(var_int_size(output_script_sizes.len() as u64))
        .saturating_add(tx_ins_size)
        .saturating_add(tx_outs_size)
}

/// Transactional coinjoin transaction size accumulator
/// (`dcrd/mixing@v0.7.5/mixclient/limits.go:60-95`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoinJoinSize {
    /// Accepted input count so far.
    pub current_inputs: usize,
    /// Accepted output script sizes so far.
    pub current_output_script_sizes: Vec<usize>,
}

impl CoinJoinSize {
    /// Create an empty size accumulator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Test whether adding `contributed_inputs`, `mcount` P2PKH mixed outputs,
    /// and an optional `change` output keeps the estimated transaction size
    /// strictly below [`MAX_MIX_TX_SERIALIZE_SIZE`].
    ///
    /// Transactional: on `Err(SizeLimitError)` the accumulator is unchanged.
    pub fn join(
        &mut self,
        contributed_inputs: usize,
        mcount: usize,
        change: Option<&TxOut>,
    ) -> Result<usize, SizeLimitError> {
        let total_inputs = self.current_inputs.saturating_add(contributed_inputs);
        let prev_len = self.current_output_script_sizes.len();
        self.current_output_script_sizes
            .resize(prev_len.saturating_add(mcount), P2PKH_V0_PK_SCRIPT_SIZE);
        if let Some(ch) = change {
            self.current_output_script_sizes.push(ch.pk_script.len());
        }
        let estimated =
            estimate_p2pkh_v0_serialize_size(total_inputs, &self.current_output_script_sizes);
        if estimated >= MAX_MIX_TX_SERIALIZE_SIZE as usize {
            self.current_output_script_sizes.truncate(prev_len);
            return Err(SizeLimitError);
        }
        self.current_inputs = total_inputs;
        Ok(estimated)
    }

    /// Current estimated transaction size.
    #[must_use]
    pub fn estimated_size(&self) -> usize {
        estimate_p2pkh_v0_serialize_size(self.current_inputs, &self.current_output_script_sizes)
    }
}

/// Apply Go's session size-limiting pass over an already session-sorted PR
/// slice, reproducing Spec 12 §5.6.4 and Quirk Q4 (`client.go:1650-1690`).
///
/// Returns `None` when every PR fits (no size limiting needed), or
/// `Some((kept, excluded))` when at least one PR exceeded `MaxPeers` (64),
/// `MaxMtot` (1024), or `MaxMixTxSerializeSize` (100,000 bytes). Under Q4,
/// `kept` stops at the last excluded PR's position (dropping any later PRs that
/// happened to fit after an excluded PR) so every peer derives the exact same
/// next session ID.
#[must_use]
pub fn size_limit_prs(prs: &[MsgMixPairReq]) -> Option<(Vec<MsgMixPairReq>, Vec<MsgMixPairReq>)> {
    let mut cjs = CoinJoinSize::new();
    let mut mtot: u32 = 0;
    let mut accepted_count: u32 = 0;
    let mut excluded_indices: Vec<usize> = Vec::new();

    for (i, pr) in prs.iter().enumerate() {
        let next_mtot = mtot.saturating_add(pr.message_count);
        if accepted_count >= MAX_PEERS || next_mtot > MAX_MTOT {
            excluded_indices.push(i);
            continue;
        }
        if cjs
            .join(
                pr.utxos.len(),
                pr.message_count as usize,
                pr.change.as_ref(),
            )
            .is_err()
        {
            excluded_indices.push(i);
            continue;
        }
        mtot = next_mtot;
        accepted_count = accepted_count.saturating_add(1);
    }

    if excluded_indices.is_empty() {
        return None;
    }

    // Quirk Q4 (`client.go:1674-1685`): walk `prs` advancing through
    // `excluded_indices`, appending non-excluded PRs until all excluded
    // indices have been passed, then stop (dropping any tail PRs after the
    // last excluded index).
    let mut kept = Vec::with_capacity(prs.len().saturating_sub(excluded_indices.len()));
    let mut excluded = Vec::with_capacity(excluded_indices.len());
    let mut exc_pos = 0usize;
    for (i, pr) in prs.iter().enumerate() {
        if exc_pos >= excluded_indices.len() {
            break;
        }
        if i == excluded_indices[exc_pos] {
            excluded.push(pr.clone());
            exc_pos = exc_pos.saturating_add(1);
        } else {
            kept.push(pr.clone());
        }
    }

    Some((kept, excluded))
}
