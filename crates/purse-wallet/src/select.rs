// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's selection wrappers over the transaction store:
//! `findEligibleOutputs` and `findEligibleOutputsAmount`
//! (`wallet/createtx.go:1731-1987`), `reserveOutputs` and
//! `ReserveOutputsForAmount` (`:1670-1729`), and `SelectInputs`
//! (`wallet/utxos.go:20-52`).
//!
//! # The random stream
//!
//! Go draws from dcrd's `crypto/rand` package generator, one stream for
//! the whole process: `findEligibleOutputsAmount`'s random phase through
//! the store's `RandomUTXO` (33 bytes and one `IntN` per try), its scan
//! phase through `rand.ShuffleSlice` (`wallet/createtx.go:1957`), and
//! `SelectInputs` through the store's input source. Here every draw comes
//! from one [`RandomSource`], the seam the store's selection already takes
//! (`purse-udb`'s `txstore`, "The random stream"): the store's draws go to
//! it unchanged, and the shuffle is `crypto/rand`'s `ShuffleSlice` over it
//! (for `i` from the top down to 1, swap `i` with `Uint64N(i + 1)`, each
//! `Uint64` eight little-endian bytes into a zeroed buffer), so a source
//! that yields the bytes Go's generator yields makes the same choices,
//! draw for draw.
//!
//! [`prng_source`] bridges one [`Prng`] (dcroxide's port of the generator,
//! which `purse-txauthor` draws its change position from) to that seam, so
//! a selection and the change position that follows it can draw from one
//! keyed stream, as Go's do from one process-wide generator.
//! [`ProcessRandom`] bridges dcroxide's process-wide generator. Go's
//! `ShuffleSlice` holds the generator's lock for the whole shuffle, and its
//! `IntN` for the whole bounded draw; through the seam each eight-byte read
//! takes the lock on its own. A single thread draws the same bytes in the
//! same order either way; only draws interleaved from several threads could
//! be split differently, and those are not reproducible in Go either.
//!
//! # The outpoint lock set
//!
//! Go's callers hold `lockedOutpointMu` across the whole selection and its
//! database transaction, and the reserving functions add what they chose
//! to the set before releasing it. Here the set's mutex is taken first and
//! held across the read transaction, in Go's order (the mutex, then the
//! database, then the address manager's lock). `SelectInputs` holds it too
//! but excludes nothing (QK-0205, reproduced).

use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_txscript::stdscript::{self, ScriptType};
use dcroxide_wire::{OutPoint, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_snacl::{RandomSource, RandomSourceError};
use purse_txauthor::InputDetail;
use purse_udb::addrmgr::{IMPORTED_ADDR_ACCOUNT, StoreRead};
use purse_udb::txstore::{Credit, TxRead};

use crate::maturity::{coinbase_matured, confirmed, ticket_change_matured};
use crate::wallet::{HeldOutpoints, Wallet};

/// Go's `scriptVersionAssumed` (`wallet/wallet.go:83`): every output
/// script is classified at version 0.
const SCRIPT_VERSION_ASSUMED: u16 = 0;

/// An output chosen to be spent, as Go's `Input`
/// (`wallet/createtx.go:53-56`): the outpoint (with the tree the store derives from the
/// output's stake tag) and the previous output, its script version always
/// 0, as Go writes it (`wire.DefaultPkScriptVersion`, marked `XXX`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// The output spent.
    pub outpoint: OutPoint,
    /// Its value and script.
    pub prev_out: TxOut,
}

impl From<Credit> for Input {
    fn from(c: Credit) -> Input {
        Input {
            outpoint: c.outpoint,
            prev_out: TxOut {
                value: c.amount,
                version: 0,
                pk_script: c.pk_script,
            },
        }
    }
}

/// A [`RandomSource`] over `prng`, dcroxide's port of dcrd's generator:
/// each fill zeroes the buffer and XORs the keystream into it, so it
/// yields the stream's bytes in order.
///
/// This is the one stream a selection and anything drawn after it (the
/// change position of a transaction, `purse-txauthor`'s
/// `randomize_change_position_with`) share: the bridge borrows the
/// [`Prng`], and the next draw from the [`Prng`] itself takes the bytes
/// that follow those the bridge handed out.
pub fn prng_source(prng: &mut Prng) -> impl RandomSource + '_ {
    move |buf: &mut [u8]| -> Result<(), RandomSourceError> {
        buf.fill(0);
        prng.read(buf);
        Ok(())
    }
}

/// A [`RandomSource`] over dcroxide's process-wide generator (dcrd's
/// `rand.Read`, which every draw of Go's wallet reaches): each fill zeroes
/// the buffer and XORs the keystream into it under the generator's lock.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessRandom;

impl RandomSource for ProcessRandom {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
        buf.fill(0);
        dcroxide_crypto::rand::read(buf);
        Ok(())
    }
}

// ------------------------------------------------------------ the stream

/// One read of `buf.len()` bytes, into a zeroed buffer, as Go's callers
/// pass fresh buffers to a `Read` that XORs. A failing source is an error
/// of kind `Crypto`, as the store's draws report it; Go's generator does
/// not fail.
fn read(rng: &mut (impl RandomSource + ?Sized), buf: &mut [u8]) -> Result<(), AnyError> {
    buf.fill(0);
    rng.fill(buf)
        .map_err(|err| e!(Kind::Crypto, format!("random source: {err}")).into())
}

/// `crypto/rand`'s `Uint64`: eight bytes, little endian.
fn uint64(rng: &mut (impl RandomSource + ?Sized)) -> Result<u64, AnyError> {
    let mut b = [0u8; 8];
    read(rng, &mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// The double-width product `x * n` as `(hi, lo)` (`bits.Mul64`).
fn mul64(x: u64, n: u64) -> (u64, u64) {
    let wide = u128::from(x).wrapping_mul(u128::from(n));
    ((wide >> 64) as u64, wide as u64)
}

/// `crypto/rand`'s `Uint64N` on a 64-bit platform (`uniform.go:102-148`):
/// a mask for a power of two, else the high half of `Uint64() * n`, drawn
/// again while the low half is below `2⁶⁴ mod n` (computed only when the
/// low half is below `n`, which changes no draw).
pub(crate) fn uint64n(rng: &mut (impl RandomSource + ?Sized), n: u64) -> Result<u64, AnyError> {
    if n & n.wrapping_sub(1) == 0 {
        return Ok(uint64(rng)? & n.wrapping_sub(1));
    }
    let (mut hi, mut lo) = mul64(uint64(rng)?, n);
    if lo < n {
        // -n % n; n is not zero on this branch.
        let thresh = n.wrapping_neg().checked_rem(n).unwrap_or(0);
        while lo < thresh {
            (hi, lo) = mul64(uint64(rng)?, n);
        }
    }
    Ok(hi)
}

/// `crypto/rand`'s `ShuffleSlice` (`Shuffle`, `uniform.go:214-230`): for
/// `i` from `len - 1` down to 1, swap `i` with `Uint64N(i + 1)`. A slice
/// of fewer than two elements draws nothing.
fn shuffle<T>(rng: &mut (impl RandomSource + ?Sized), s: &mut [T]) -> Result<(), AnyError> {
    for i in (1..s.len()).rev() {
        let bound = u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1);
        let j = usize::try_from(uint64n(rng, bound)?).unwrap_or(0);
        s.swap(i, j);
    }
    Ok(())
}

// ------------------------------------------------------------ eligibility

/// The outpoint lock set's key: the hash and index, the tree ignored.
type Locked = HashSet<(Hash, u32)>;

/// The arguments of Go's two `skip` tests that do not change during one
/// selection.
#[derive(Clone, Copy)]
struct Filter {
    account: u32,
    min_conf: i32,
    current_height: i32,
    /// `minAmount`: 0 for none (and always 0 for `findEligibleOutputs`,
    /// which has no such test).
    min_amount: i64,
}

impl Wallet {
    /// Go's eligibility test, as both `findEligibleOutputs`
    /// (`wallet/createtx.go:1751-1810`) and `findEligibleOutputsAmount`'s
    /// `skip` (`:1838-1906`, its `seen` test apart) make it, in Go's
    /// order: not locked; confirmed at `min_conf`; at least `min_amount`
    /// when that is not 0; a version 0 script with exactly one address;
    /// a class Go spends with its maturity test passed (coinbase maturity
    /// for votes, revocations and treasury outputs, ticket change
    /// maturity for ticket change, coinbase maturity for a coinbase's
    /// P2PKH output, and no other class); and the address's account,
    /// looked up in the address manager, is `account` (any failure of the
    /// lookup excludes the output, as in Go).
    fn eligible<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        locked: &Locked,
        c: &Credit,
        f: Filter,
    ) -> bool {
        if locked.contains(&(c.outpoint.hash, c.outpoint.index)) {
            return false;
        }
        let height = c.block.block.height;
        if !confirmed(f.min_conf, height, f.current_height) {
            return false;
        }
        if f.min_amount != 0 && c.amount < f.min_amount {
            return false;
        }
        let params = self.chain_params();
        let (class, addrs) = stdscript::extract_addrs(SCRIPT_VERSION_ASSUMED, &c.pk_script, params);
        let [addr] = addrs.as_slice() else {
            return false;
        };
        let cur = f.current_height;
        let mature = match class {
            ScriptType::StakeGenPubKeyHash
            | ScriptType::StakeGenScriptHash
            | ScriptType::StakeRevocationPubKeyHash
            | ScriptType::StakeRevocationScriptHash
            | ScriptType::TreasuryAdd
            | ScriptType::TreasuryGenPubKeyHash
            | ScriptType::TreasuryGenScriptHash => coinbase_matured(params, height, cur),
            ScriptType::StakeChangePubKeyHash | ScriptType::StakeChangeScriptHash => {
                ticket_change_matured(params, height, cur)
            }
            ScriptType::PubKeyHashEcdsaSecp256k1 => {
                !c.from_coinbase || coinbase_matured(params, height, cur)
            }
            _ => false,
        };
        if !mature {
            return false;
        }
        matches!(self.manager().addr_account(r, addr), Ok(a) if a == f.account)
    }

    /// `findEligibleOutputs` over the lock set `locked`, which the caller
    /// holds.
    fn eligible_outputs<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        locked: &Locked,
        f: Filter,
    ) -> Result<Vec<Input>, AnyError> {
        let unspent = self.tx_store().unspent_outputs(r)?;
        let mut out = Vec::with_capacity(unspent.len());
        for c in unspent {
            if self.eligible(r, locked, &c, f) {
                out.push(Input::from(c));
            }
        }
        Ok(out)
    }

    /// `findEligibleOutputsAmount` over the lock set `locked`, which the
    /// caller holds.
    #[allow(
        clippy::too_many_arguments,
        reason = "the reader, the lock set, the filter, the target, the count and the stream"
    )]
    fn eligible_outputs_amount<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        locked: &Locked,
        f: Filter,
        amount: Amount,
        max_results: i64,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<Vec<Input>, AnyError> {
        let amount = amount.0;
        // Go compares `len(eligible) == maxResults`, an `int`.
        let full = |n: usize| max_results != 0 && i64::try_from(n).is_ok_and(|n| n == max_results);
        let mut eligible: Vec<Input> = Vec::new();
        let mut total: i64 = 0;

        // The random phase: up to half the unspent outputs' number of
        // tries, each one `RandomUTXO`, whether or not its output is
        // kept; an empty answer ends the phase.
        let mut max_tries: u64 = 0;
        if (amount != 0 || max_results != 0) && f.min_conf > 0 {
            max_tries = self.tx_store().unspent_output_count(r)? / 2;
        }
        let mut seen: HashSet<(Hash, u32)> = HashSet::new();
        let mut tries: u64 = 0;
        while tries < max_tries {
            let Some(c) = self
                .tx_store()
                .random_utxo(r, rng, f.min_conf, f.current_height)?
            else {
                break;
            };
            tries = tries.saturating_add(1);
            let key = (c.outpoint.hash, c.outpoint.index);
            if seen.contains(&key) || !self.eligible(r, locked, &c, f) {
                continue;
            }
            seen.insert(key);
            total = total.wrapping_add(c.amount);
            eligible.push(Input::from(c));
            if amount != 0 && total >= amount {
                return Ok(eligible);
            }
            if full(eligible.len()) {
                return Ok(eligible);
            }
        }

        // The scan phase: the random phase's picks are dropped (QK-0268),
        // and so is `seen`, so nothing here tests for an outpoint met
        // twice (QK-0798); every unspent output, shuffled, is tested in
        // turn.
        eligible.clear();
        drop(seen);
        total = 0;
        let mut unspent = self.tx_store().unspent_outputs(r)?;
        shuffle(rng, &mut unspent)?;
        for c in unspent {
            if !self.eligible(r, locked, &c, f) {
                continue;
            }
            total = total.wrapping_add(c.amount);
            eligible.push(Input::from(c));
            if amount != 0 && total >= amount {
                return Ok(eligible);
            }
            if full(eligible.len()) {
                return Ok(eligible);
            }
        }
        if amount != 0 && total < amount {
            return Err(Kind::InsufficientBalance.into());
        }
        Ok(eligible)
    }

    /// Go's `findEligibleOutputs` (`wallet/createtx.go:1731-1825`): every
    /// unspent output ([`TxStore::unspent_outputs`]: mined outputs no
    /// unmined transaction spends in outpoint order, then unmined credits
    /// of published transactions no unmined transaction spends) that is
    /// eligible for `account` at `min_conf` confirmations with the main
    /// chain at `current_height`, in that order, read through `r`, with
    /// the outpoint lock set `held`.
    ///
    /// Eligible, tested in Go's order: not in the outpoint lock set;
    /// confirmed; a version 0 script with exactly one address; P2PKH
    /// (mature when from a coinbase), a stake-tagged P2PKH or P2SH vote,
    /// revocation, treasury generation (all past coinbase maturity) or
    /// ticket change (past ticket change maturity) output, no other class
    /// (P2PK, plain P2SH, multisig and ticket submissions among the
    /// classes left out, QK-0267); and the address belongs to `account`.
    /// Zero-value outputs are kept, as in Go.
    ///
    /// Go's callers hold the outpoint lock set's mutex from before their
    /// database transaction begins, and Go's function reads the set
    /// without locking it; here the caller passes the set it holds
    /// ([`hold_outpoints`](Self::hold_outpoints)), taken before `r`'s
    /// transaction began. Taking the set inside a write transaction instead
    /// would reverse the order [`add_transaction`](Self::add_transaction)
    /// takes the two in, and could deadlock against it. No draw.
    ///
    /// # Errors
    ///
    /// [`TxStore::unspent_outputs`]'s, unwrapped, as in Go.
    ///
    /// [`TxStore::unspent_outputs`]: purse_udb::txstore::TxStore::unspent_outputs
    pub fn find_eligible_outputs<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        held: &HeldOutpoints<'_>,
        account: u32,
        min_conf: i32,
        current_height: i32,
    ) -> Result<Vec<Input>, AnyError> {
        self.eligible_outputs(
            r,
            held.set(),
            Filter {
                account,
                min_conf,
                current_height,
                min_amount: 0,
            },
        )
    }

    /// Go's `findEligibleOutputsAmount` (`wallet/createtx.go:1827-1987`):
    /// eligible outputs of `account` (as
    /// [`find_eligible_outputs`](Self::find_eligible_outputs), and of at
    /// least `min_amount` when that is not 0) whose total reaches `amount`
    /// (every eligible output when `amount` is 0), or at most
    /// `max_results` of them when that is not 0, drawing from `rng`.
    ///
    /// With a target or a count and `min_conf` above 0, a random phase
    /// first tries [`TxStore::random_utxo`] up to half the number of
    /// unspent outputs ([`TxStore::unspent_output_count`]) times; a try
    /// whose output is not eligible or was already taken still counts,
    /// and a try that finds nothing ends the phase. When the phase reaches
    /// the target or the count, its picks are the answer, in the order
    /// drawn. Otherwise they are dropped (QK-0268) and every unspent
    /// output, shuffled with `crypto/rand`'s `ShuffleSlice` (the
    /// ineligible ones included, so the draws depend on the store and not
    /// on the account), is taken in turn while eligible, until the target
    /// or the count is reached. The scan keeps no record of outpoints met,
    /// so an outpoint the store lists twice is taken twice (QK-0798).
    ///
    /// A negative `amount` is reached by the first eligible output, which
    /// is then the answer (QK-0799); a negative `max_results` is never
    /// reached but enters the random phase, as Go's `int` does.
    ///
    /// The outpoint lock set is `held`, passed by the caller as for
    /// [`find_eligible_outputs`](Self::find_eligible_outputs), taken
    /// before `r`'s transaction began.
    ///
    /// # Errors
    ///
    /// A target the eligible outputs do not reach: the bare kind
    /// `InsufficientBalance`, Go's `errors.InsufficientBalance`. The
    /// store's, from [`TxStore::random_utxo`] and
    /// [`TxStore::unspent_outputs`], unwrapped. A failing random source:
    /// `Crypto` (Go's generator does not fail).
    ///
    /// [`TxStore::random_utxo`]: purse_udb::txstore::TxStore::random_utxo
    /// [`TxStore::unspent_output_count`]: purse_udb::txstore::TxStore::unspent_output_count
    /// [`TxStore::unspent_outputs`]: purse_udb::txstore::TxStore::unspent_outputs
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's seven parameters (the reader for its dbtx), the held lock set and the stream"
    )]
    pub fn find_eligible_outputs_amount<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        held: &HeldOutpoints<'_>,
        account: u32,
        min_conf: i32,
        amount: Amount,
        current_height: i32,
        min_amount: Amount,
        max_results: i64,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<Vec<Input>, AnyError> {
        self.eligible_outputs_amount(
            r,
            held.set(),
            Filter {
                account,
                min_conf,
                current_height,
                min_amount: min_amount.0,
            },
            amount,
            max_results,
            rng,
        )
    }

    /// [`find_eligible_outputs`](Self::find_eligible_outputs) over the lock
    /// set `locked`, which the caller holds from before `r`'s transaction
    /// began and may change afterwards (`txToMultisig` and
    /// `compressWallet` add what they chose to it).
    pub(crate) fn find_eligible_outputs_locked<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        locked: &Locked,
        account: u32,
        min_conf: i32,
        current_height: i32,
    ) -> Result<Vec<Input>, AnyError> {
        self.eligible_outputs(
            r,
            locked,
            Filter {
                account,
                min_conf,
                current_height,
                min_amount: 0,
            },
        )
    }

    /// [`find_eligible_outputs_amount`](Self::find_eligible_outputs_amount)
    /// over the lock set `locked`, held by the caller as for
    /// [`find_eligible_outputs_locked`](Self::find_eligible_outputs_locked).
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's seven parameters (the reader for its dbtx), the lock set and the stream"
    )]
    pub(crate) fn find_eligible_outputs_amount_locked<R: TxRead + StoreRead + ?Sized>(
        &self,
        r: &mut R,
        locked: &Locked,
        account: u32,
        min_conf: i32,
        amount: Amount,
        current_height: i32,
        min_amount: Amount,
        max_results: i64,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<Vec<Input>, AnyError> {
        self.eligible_outputs_amount(
            r,
            locked,
            Filter {
                account,
                min_conf,
                current_height,
                min_amount: min_amount.0,
            },
            amount,
            max_results,
            rng,
        )
    }

    /// Go's `reserveOutputs` (`wallet/createtx.go:1703-1729`): with the
    /// outpoint lock set held, in one read transaction, every output
    /// [`find_eligible_outputs`](Self::find_eligible_outputs) gives for
    /// `account` at `min_conf` with the main chain tip's height, each
    /// added to the lock set. The caller unlocks them. No draw.
    ///
    /// # Errors
    ///
    /// [`find_eligible_outputs`](Self::find_eligible_outputs)'s and the
    /// store's, unwrapped; nothing is locked then.
    pub fn reserve_outputs(&self, account: u32, min_conf: i32) -> Result<Vec<Input>, AnyError> {
        let mut locked = self.outpoints();
        let outputs = self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
            self.eligible_outputs(
                &mut r,
                &locked,
                Filter {
                    account,
                    min_conf,
                    current_height: tip,
                    min_amount: 0,
                },
            )
        })?;
        for o in &outputs {
            locked.insert((o.outpoint.hash, o.outpoint.index));
        }
        Ok(outputs)
    }

    /// Go's `ReserveOutputsForAmount` (`wallet/createtx.go:1670-1701`):
    /// with the outpoint lock set held, in one read transaction, the
    /// outputs
    /// [`find_eligible_outputs_amount`](Self::find_eligible_outputs_amount)
    /// gives for `account`, `amount` and `min_conf` with the main chain
    /// tip's height, no minimum amount and no count, drawing from `rng`;
    /// each is added to the lock set. The caller unlocks them.
    ///
    /// An `amount` of 0 reserves every eligible output, in shuffled order;
    /// a negative one reserves one (QK-0799).
    ///
    /// # Errors
    ///
    /// [`find_eligible_outputs_amount`](Self::find_eligible_outputs_amount)'s
    /// (the bare kind `InsufficientBalance` among them) and the store's,
    /// unwrapped, as in Go; nothing is locked then.
    pub fn reserve_outputs_for_amount(
        &self,
        account: u32,
        amount: Amount,
        min_conf: i32,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<Vec<Input>, AnyError> {
        let mut locked = self.outpoints();
        let outputs = self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
            self.eligible_outputs_amount(
                &mut r,
                &locked,
                Filter {
                    account,
                    min_conf,
                    current_height: tip,
                    min_amount: 0,
                },
                amount,
                0,
                rng,
            )
        })?;
        for o in &outputs {
            locked.insert((o.outpoint.hash, o.outpoint.index));
        }
        Ok(outputs)
    }

    /// Go's `SelectInputs` (`wallet/utxos.go:20-52`): with the outpoint
    /// lock set held, in one read transaction, the inputs the store's
    /// input source ([`TxStore::make_input_source`], at
    /// `required_confs` confirmations with the main chain tip's height)
    /// selects for `target` from `account`'s outputs (every eligible one
    /// when `target` is 0), drawing from `rng`.
    ///
    /// The source is made with no ignore function, so outputs in the
    /// outpoint lock set are selected like any other, though the set is
    /// held (QK-0205, reproduced). A total short of the target is not an
    /// error: the caller compares [`InputDetail::amount`].
    ///
    /// # Errors
    ///
    /// Wrapped in the operation `wallet.SelectInputs`: an account other
    /// than the imported account (`0x7fffffff`) above the last account,
    /// kind `NotExist`, `account not found` (imported extended public key
    /// accounts among them, QK-0205); the address manager's, the input
    /// source's and the store's.
    ///
    /// [`TxStore::make_input_source`]: purse_udb::txstore::TxStore::make_input_source
    pub fn select_inputs(
        &self,
        target: Amount,
        account: u32,
        required_confs: i32,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<InputDetail, AnyError> {
        const OP: Op = Op::new("wallet.SelectInputs");
        let _locked = self.outpoints();
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
                if account != IMPORTED_ADDR_ACCOUNT {
                    let last = self.manager().last_account(&mut r)?;
                    if account > last {
                        return Err(e!(Kind::NotExist, "account not found").into());
                    }
                }
                let mut source = self.tx_store().make_input_source(
                    &mut r,
                    rng,
                    account,
                    required_confs,
                    tip,
                    None,
                )?;
                source.select_inputs(target).cloned()
            })
            .map_err(|err| e!(OP, err).into())
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "test code: reference arithmetic on bounded values"
)]
mod tests {
    use super::*;

    /// A source over a fixed byte string, recording how much was drawn.
    struct Bytes<'a> {
        rest: &'a [u8],
        drawn: usize,
    }

    impl RandomSource for Bytes<'_> {
        fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
            if buf.len() > self.rest.len() {
                return Err(RandomSourceError::new("stream exhausted"));
            }
            let (head, tail) = self.rest.split_at(buf.len());
            buf.copy_from_slice(head);
            self.rest = tail;
            self.drawn += buf.len();
            Ok(())
        }
    }

    fn words(ws: &[u64]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// `Uint64N` by hand: a power of two masks; otherwise the high half of
    /// the product, a low half under the threshold drawing again.
    #[test]
    fn uint64n_follows_go() {
        let b = words(&[0xffff_ffff_ffff_fff5]);
        let mut s = Bytes { rest: &b, drawn: 0 };
        assert_eq!(uint64n(&mut s, 4).unwrap(), 1);
        assert_eq!(s.drawn, 8);
        // n = 3: 2⁶⁴ mod 3 = 1. x = 0 gives lo 0 < 1: drawn again; then
        // x = 2⁶³ gives hi 1, lo 2⁶³.
        let b = words(&[0, 1 << 63]);
        let mut s = Bytes { rest: &b, drawn: 0 };
        assert_eq!(uint64n(&mut s, 3).unwrap(), 1);
        assert_eq!(s.drawn, 16);
        // n = 1 is a power of two: one draw, masked to 0.
        let b = words(&[u64::MAX]);
        let mut s = Bytes { rest: &b, drawn: 0 };
        assert_eq!(uint64n(&mut s, 1).unwrap(), 0);
        assert_eq!(s.drawn, 8);
    }

    /// The shuffle walks from the top: for three elements, `Uint64N(3)`
    /// for position 2, then `Uint64N(2)` for position 1.
    #[test]
    fn shuffle_walks_from_the_top() {
        // Uint64N(3) of 2⁶³ is 1: swap 2 and 1, [a, c, b]; Uint64N(2) of
        // 1 is 1: position 1 stays, [a, c, b].
        let b = words(&[1 << 63, 1]);
        let mut s = Bytes { rest: &b, drawn: 0 };
        let mut v = ['a', 'b', 'c'];
        shuffle(&mut s, &mut v).unwrap();
        assert_eq!(v, ['a', 'c', 'b']);
        assert_eq!(s.drawn, 16);
        // Fewer than two elements: no draw.
        let mut one = ['x'];
        shuffle(&mut s, &mut one).unwrap();
        let mut none: [char; 0] = [];
        shuffle(&mut s, &mut none).unwrap();
        assert_eq!(s.drawn, 16);
    }

    /// Over the bridge, the shuffle is dcroxide's `Prng::shuffle` draw for
    /// draw: a twin keyed alike gives the same permutation and is left at
    /// the same place in its stream.
    #[test]
    fn shuffle_over_the_bridge_is_prng_shuffle() {
        for len in [0usize, 1, 2, 3, 5, 17, 64, 100, 1000] {
            let key = [u8::try_from(len % 256).unwrap(); 32];
            let mut ours = Prng::from_seed(key);
            let mut theirs = Prng::from_seed(key);
            let mut a: Vec<usize> = (0..len).collect();
            let mut b = a.clone();
            shuffle(&mut prng_source(&mut ours), &mut a).unwrap();
            theirs.shuffle(&mut b);
            assert_eq!(a, b, "len {len}");
            assert_eq!(ours.uint64(), theirs.uint64(), "len {len}: stream position");
        }
    }

    /// The bridges fill rather than XOR: a buffer holding bytes gets the
    /// stream's bytes, not their XOR with it.
    #[test]
    fn bridges_fill() {
        let mut p = Prng::from_seed([3; 32]);
        let mut twin = Prng::from_seed([3; 32]);
        let mut buf = [0xa5u8; 40];
        prng_source(&mut p).fill(&mut buf).unwrap();
        let mut want = [0u8; 40];
        twin.read(&mut want);
        assert_eq!(buf, want);
        let mut dirty = [0xa5u8; 16];
        ProcessRandom.fill(&mut dirty).unwrap();
        // Sixteen 0xa5 bytes after a fill would mean the XOR kept them: a
        // one in 2¹²⁸ chance for a true fill.
        assert_ne!(dirty, [0xa5u8; 16]);
    }

    /// A failing source is a `Crypto` error, as the store's draws report
    /// one.
    #[test]
    fn a_failing_source_is_crypto() {
        let mut s = Bytes {
            rest: &[1, 2, 3],
            drawn: 0,
        };
        let err = uint64(&mut s).unwrap_err();
        assert!(err.is_kind(Kind::Crypto));
    }
}
