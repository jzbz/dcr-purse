// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's individual split transaction: `individualSplit`
//! (`wallet/createtx.go:1095-1150`; spec 10 §4.16), the plain transaction
//! whose outputs each fund one ticket, and the per-ticket amount
//! `purchaseTickets` passes it (`wallet/createtx.go:1219-1242`).
//!
//! # Scope (OQ9 (a))
//!
//! Only `individualSplit` is ported in Phase 4. `makeTicket`
//! (`wallet/createtx.go:923-992`), `purchaseTickets` and the vote builder
//! (`:2027-2176`) belong to ticket purchase and voting (Phase 9), and
//! `mixedSplit` (`:1000-1093`) to mixing (Phase 11); none of them is here.
//! [`PurchaseTicketsRequest`] carries only the fields `individualSplit`
//! reads; Phase 9's ticket purchase extends it.
//!
//! # The steps, in Go's order
//!
//! 1. The split address: the source account's next internal address under
//!    the wrap gap policy, recorded in a write transaction of its own
//!    ([`Wallet::new_internal_address`], `wallet/createtx.go:1104`). An
//!    error is returned as it comes, under `wallet.NewInternalAddress`.
//! 2. `count` outputs, each paying `needed_per_ticket` to that one address
//!    with its script version, and the indexes `0..count`
//!    (`:1109-1120`). No output is checked (no `CheckOutput`), as in Go.
//! 3. Go's `authorTx` (`:1122-1136`) over the source account and its
//!    minimum confirmations, change to the change account's next internal
//!    address under the wrap gap policy and left last (no position is
//!    drawn), at the wallet's relay fee, signing unless `dont_sign_tx`:
//!    the store's input source, the authoring loop, the inputs added to
//!    the lock set, the signatures, the high-fee check and, when signed,
//!    the script check.
//! 4. Unless `dont_sign_tx`: Go's `recordAuthoredTx` (the deferred change
//!    row and the unmined record, committed) and `publishAndWatch` with
//!    the wallet's own backend (`:1137-1146`): a failed publish abandons
//!    the transaction (its change row and the change address marked used
//!    stay, QK-0804); no backend leaves it recorded (QK-0204).
//!
//! Every error after step 1 is wrapped in the operation `individualSplit`,
//! as Go's `authorTx`, `recordAuthoredTx` and `publishAndWatch` wrap it.
//!
//! # QK-0272, fixed (decided 2026-12-02)
//!
//! In Go, with `DontSignTx`, the change row `authorTx` deferred is never
//! written, since only `recordAuthoredTx` writes it: neither the change
//! address's row nor (OQ4 (b)) its branch's last returned child is
//! recorded, while the in-memory cursor stays advanced past it. Once the
//! caller has signed the transaction and published it through the wallet,
//! the wallet records it and credits its change only if the change child
//! has an address row by then (`wallet/chainntfns.go:580-588`), leaving
//! the change unrecognised whenever nothing has recorded an address at or
//! past that child of its branch (no address issued and recorded before
//! the split or between it and the publish, no used mark through the gap
//! limit, and neither `NextAccount` nor address discovery).
//!
//! dcr-purse writes the deferred change row in a write transaction of its
//! own when an unsigned split is authored (and raises the branch's last
//! returned child, OQ4 (b)), as `NewUnsignedTransaction` does
//! (`wallet/createtx.go:154-159`), before returning the unsigned
//! transaction unrecorded and unpublished, with the inputs removed from
//! the lock set (`docs/PARITY.md`, `purse-wallet`, individual splits). If
//! authoring produced no change output, or failed before returning (for
//! example at the high-fee guard), no change row is written.
//!
//! # The random stream
//!
//! Only the store's input source draws (`RandomUTXO` and `ShuffleSlice`
//! through the source made over the source account): the change position
//! is not randomized (`randomizeChangeIdx: false`), and neither the split
//! address, the change source, signing, the record nor the publish draws.
//!
//! # Locks
//!
//! The split address is issued with no lock held but its own write
//! transaction and then the address-buffer lock, as Go's
//! `NewInternalAddress` is. Authoring and recording then take the locks as
//! a send does (module `createtx`): the outpoint lock set, held from the
//! start of authoring until the record's write transaction (or, with
//! `dont_sign_tx`, the change row's write transaction) has ended
//! (QK-0259's design row), then a store transaction, then the
//! address-buffer lock; with `dont_sign_tx` the authored inputs leave the
//! set before the change row's write so a failed write does not leave
//! them locked. The publish runs with no lock held.
//!
//! # The count
//!
//! Go's `int`: a count of 0 or below builds no output and goes on to
//! author a transaction, as Go does. At a relay fee above 0 it pays only
//! change, or nothing when the change would be dust, and fails with an
//! insufficient balance when no output is eligible. At a relay fee of 0 the
//! target is 0, for which the store's input source gives every eligible
//! output of the account (`wallet/udb/txmined.go:3101`), paid to one change
//! output; with none eligible the transaction has no inputs and no outputs,
//! and is recorded and published all the same.
//!
//! The output total, the count times the per-ticket amount, is an `int64`
//! that wraps and that nothing checks. Where Go's authoring loop never ends
//! for it (above `math.MaxInt64` less the fee of the transaction without
//! inputs, or exactly `math.MinInt64`; QK-0744, QK-0753),
//! `purse_txauthor` answers with an insufficient balance. The outputs are
//! appended one by one, as Go appends them; a count whose outputs do not
//! fit in memory ends the process in both (Go's runtime reports it out of
//! memory), and no test runs one.

use std::sync::Arc;

use dcroxide_wire::{MsgTx, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Op, e};
use purse_snacl::RandomSource;
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_SIG_SCRIPT_SIZE, TICKET_COMMITMENT_SCRIPT_SIZE,
    estimate_serialize_size_from_script_sizes,
};

use crate::addresses::GapPolicy;
use crate::createtx::AuthorTx;
use crate::ctx::Ctx;
use crate::select::{Input, ProcessRandom};
use crate::unmined::unix_now;
use crate::vsp::VspClient;
use crate::wallet::Wallet;

/// Go's `PurchaseTicketsRequest` (`wallet/wallet.go:1550-1575`): parameters
/// controlling ticket purchase, split transaction authoring, and optional VSP
/// registration.
#[derive(Clone, Debug, Default)]
pub struct PurchaseTicketsRequest {
    /// `Count` (Go's `int`): how many tickets / split outputs to create.
    pub count: i64,
    /// `SourceAccount`: the account funding the split transaction and (when
    /// not mixing) receiving ticket reward commitments.
    pub source_account: u32,
    /// `VotingAccount`: the account deriving internal-branch voting addresses.
    pub voting_account: u32,
    /// `ChangeAccount`: the account whose next internal address takes change
    /// (account 0 for the imported account, as the change source maps it).
    pub change_account: u32,
    /// `MinConf`: minimum confirmations required for selected inputs.
    pub min_conf: i32,
    /// `Expiry`: block height after which tickets expire (`0` means no expiry).
    pub expiry: i32,
    /// `DontSignTx`: author without signing, recording, or publishing.
    pub dont_sign_tx: bool,
    /// `Mixing`: whether to mix split outputs via CoinShuffle++ (Phase 11).
    pub mixing: bool,
    /// `MixedAccount`: account receiving commitments when mixing.
    pub mixed_account: u32,
    /// `MixedAccountBranch`: branch of `mixed_account` (`0` or `1`).
    pub mixed_account_branch: u32,
    /// `MixedSplitAccount`: account receiving mixed split outputs.
    pub mixed_split_account: u32,
    /// `VSPClient`: optional VSP client to register purchased tickets with.
    pub vsp_client: Option<Arc<VspClient>>,
    /// Funding output populated internally by the UTXO-split retry path
    /// (`PurchaseTickets`, spec 11 §5.2); callers leave this as `None`.
    pub extra_split_output: Option<Input>,
}

/// The amount `purchaseTickets` asks of each split output
/// (`wallet/createtx.go:1219-1242`): `ticket_price` plus the fee at
/// `relay_fee` for a ticket's worst-case size, one input redeeming a
/// P2PKH output and three outputs (a stake submission script of a P2PKH
/// script's size plus one, a ticket commitment, an `OP_SSTXCHANGE`-tagged
/// P2PKH change script), with no change. Go's `int64` sum, which wraps.
pub fn needed_per_ticket(ticket_price: Amount, relay_fee: Amount) -> Amount {
    // `stakeSubmissionPkScriptSize`, `P2PKHPkScriptSize + 1`: constants.
    let tagged = P2PKH_PK_SCRIPT_SIZE.wrapping_add(1);
    let est_size = estimate_serialize_size_from_script_sizes(
        &[REDEEM_P2PKH_SIG_SCRIPT_SIZE],
        &[tagged, TICKET_COMMITMENT_SCRIPT_SIZE, tagged],
        0,
    );
    let ticket_fee = purse_txrules::fee_for_serialize_size(relay_fee, est_size);
    Amount(ticket_fee.0.wrapping_add(ticket_price.0))
}

/// Safety ceiling on requested split outputs before allocating `TxOut` vectors
/// (`W1-RV-115`). Kept above 30,000 so Go oracle vectors verifying PRNG draws on
/// oversize splits (`89-wallet-split`, `a_split_past_the_size_limit_is_refused`)
/// reach `author_tx` identically to Go while `u32::MAX`/`i64::MAX` RPC inputs
/// cannot trigger OOM.
pub(crate) const MAX_SPLIT_OUTPUTS: usize = 65_536;

impl Wallet {
    /// Go's `individualSplit` (`wallet/createtx.go:1095-1150`): creates a
    /// transaction with `req.count` outputs of `needed_per_ticket` each,
    /// all paying one new internal address of the source account, with
    /// change last when there is any; signs, records and publishes it
    /// unless `req.dont_sign_tx`. Returns the transaction and the indexes
    /// of the split outputs. Draws from the process-wide generator
    /// ([`ProcessRandom`]) and records at the system clock's time; see
    /// [`individual_split_with`](Self::individual_split_with).
    ///
    /// # Errors
    ///
    /// As [`individual_split_with`](Self::individual_split_with).
    pub fn individual_split(
        &self,
        ctx: &Ctx,
        req: &PurchaseTicketsRequest,
        needed_per_ticket: Amount,
    ) -> Result<(MsgTx, Vec<usize>), AnyError> {
        self.individual_split_with(ctx, req, needed_per_ticket, &mut ProcessRandom, unix_now())
    }

    /// [`individual_split`](Self::individual_split) drawing from `rng`
    /// (the store's input source only) and recording the transaction with
    /// `received` (Unix seconds) as its received time, where Go reads its
    /// clock; the oracle runner passes its stream and its injected clock.
    /// The steps are listed in the module documentation (`split`).
    ///
    /// # Errors
    ///
    /// The split address's, unwrapped as Go returns it, under
    /// `wallet.NewInternalAddress`: an imported voting account (kind
    /// `Invalid`), an account without address buffers (the imported
    /// account, a missing one: kind `NotExist`), an exhausted branch.
    /// Then, each wrapped in `individualSplit`: the store's and the input
    /// source's; an insufficient balance or a transaction past the size
    /// limit (`purse_txauthor`'s); the change source's (a voting account,
    /// an exhausted branch); unless `dont_sign_tx`, a signing failure (a
    /// locked wallet: kind `Locked`; a watching-only wallet: the address
    /// manager's); kind `Policy`, `high fee`, unless the wallet allows
    /// high fees; with `dont_sign_tx`, the change row's write; unless
    /// `dont_sign_tx`, a script check failure, the record's, no network
    /// backend (kind `NoPeers`; the transaction stays recorded, QK-0204)
    /// and a failed publish (the transaction abandoned first). The
    /// in-memory cursors stay advanced past every address taken before a
    /// failure (QK-0796).
    pub fn individual_split_with(
        &self,
        ctx: &Ctx,
        req: &PurchaseTicketsRequest,
        needed_per_ticket: Amount,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<(MsgTx, Vec<usize>), AnyError> {
        self.individual_split_with_backend(ctx, req, needed_per_ticket, rng, received, None)
    }

    /// Like [`Self::individual_split_with`], publishing and watching on
    /// `backend` when supplied instead of falling back to
    /// `self.network_backend()`.
    pub(crate) fn individual_split_with_backend(
        &self,
        ctx: &Ctx,
        req: &PurchaseTicketsRequest,
        needed_per_ticket: Amount,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
        backend: Option<&dyn crate::network::NetworkBackend>,
    ) -> Result<(MsgTx, Vec<usize>), AnyError> {
        // Go's `NewInternalAddress(ctx, req.SourceAccount,
        // WithGapPolicyWrap())`, its error returned as it comes.
        let split_addr = self.new_internal_address(ctx, req.source_account, GapPolicy::Wrap)?;
        let (version, split_pk_script) = split_addr.payment_script();

        const OP: Op = Op::new("individualSplit");
        let count_usize = match usize::try_from(req.count.max(0)) {
            Ok(c) if c <= MAX_SPLIT_OUTPUTS => c,
            _ => {
                return Err(e!(
                    OP,
                    purse_errors::Kind::Invalid,
                    "signed tx size exceeds allowed maximum"
                )
                .into());
            }
        };

        let mut split_outs = Vec::with_capacity(count_usize);
        let mut out_indexes = Vec::with_capacity(count_usize);
        for i in 0..count_usize {
            split_outs.push(TxOut {
                value: needed_per_ticket.0,
                version,
                pk_script: split_pk_script.clone(),
            });
            out_indexes.push(i);
        }
        let a = AuthorTx {
            outputs: &split_outs,
            account: req.source_account,
            change_account: req.change_account,
            minconf: req.min_conf,
            randomize_change_idx: false,
            tx_fee: self.relay_fee(),
            dont_sign_tx: req.dont_sign_tx,
            is_treasury: false,
        };
        let (tx, watch) = {
            let mut locked = self.outpoints();
            let authored = self.author_tx(ctx, &OP, &a, &mut locked, rng)?;
            if req.dont_sign_tx {
                // Go's `authorTx` removed the inputs from the lock set as
                // it returned and dropped the deferred change row
                // (QK-0272). dcr-purse writes the change row in a write
                // transaction of its own, as `NewUnsignedTransaction` does.
                for k in &authored.inputs {
                    locked.remove(k);
                }
                if !authored.updates.is_empty() {
                    authored
                        .updates
                        .update_db(self, None)
                        .map_err(|err| AnyError::from(e!(OP, err)))?;
                }
                return Ok((authored.atx.tx, out_indexes));
            }
            let watch = self.record_authored_tx(ctx, &OP, &authored, &mut locked, received)?;
            (authored.atx.tx, watch)
        };
        let split_hash = tx.tx_hash();
        self.mark_recently_published(split_hash);
        if let Err(err) = self.publish_and_watch(ctx, &OP, backend, &tx, &watch) {
            self.unmark_recently_published(&split_hash);
            return Err(err);
        }
        Ok((tx, out_indexes))
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small amounts and indexes"
)]
mod tests {
    use dcroxide_crypto::rand::Prng;
    use dcroxide_txscript::stdaddr::Address;
    use purse_errors::Kind;

    use super::*;
    use crate::consolidate::tests::{has_row, mined, recorded};
    use crate::select::prng_source;

    fn req(count: i64) -> PurchaseTicketsRequest {
        PurchaseTicketsRequest {
            count,
            source_account: 0,
            change_account: 0,
            min_conf: 1,
            dont_sign_tx: false,
            ..PurchaseTicketsRequest::default()
        }
    }

    fn internal(w: &Wallet, child: u32) -> Address {
        w.address_at_idx(0, 1, child)
            .expect("address")
            .address()
            .clone()
    }

    /// Go's ticket fee for the worst-case ticket of `purchaseTickets`: an
    /// estimated 298 bytes (12, two one-byte input varints and one output
    /// varint, a 166-byte input, outputs of 36, 43 and 36 bytes).
    #[test]
    fn needed_per_ticket_is_the_price_and_the_fee_for_298_bytes() {
        assert_eq!(
            needed_per_ticket(Amount(0), Amount(10_000)),
            Amount(2_980),
            "10,000 atoms/kB"
        );
        assert_eq!(
            needed_per_ticket(Amount(200_000_000), Amount(100_000)),
            Amount(200_029_800)
        );
        // A fee that rounds to 0 at a positive rate is the whole rate.
        assert_eq!(needed_per_ticket(Amount(5), Amount(3)), Amount(8));
        assert_eq!(needed_per_ticket(Amount(5), Amount(0)), Amount(5));
        // Go's int64 sum wraps.
        assert_eq!(
            needed_per_ticket(Amount(i64::MAX), Amount(10_000)),
            Amount(i64::MAX.wrapping_add(2_980))
        );
    }

    /// A split of three with change: the split address is internal child
    /// 0, the change child 1, change last, and the transaction recorded
    /// and published with its inputs released.
    #[test]
    fn a_split_pays_one_internal_address_with_change_last() {
        let (w, backend, funding) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        let mut prng = Prng::from_seed([9; 32]);
        let (tx, indexes) = w
            .individual_split_with(
                &Ctx::background(),
                &req(3),
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .expect("split");
        assert_eq!(indexes, vec![0, 1, 2]);
        let split = internal(&w, 0).payment_script().1;
        let change = internal(&w, 1).payment_script().1;
        assert_eq!(tx.tx_out.len(), 4);
        for o in &tx.tx_out[..3] {
            assert_eq!((o.value, o.version, &o.pk_script), (20_000_000, 0, &split));
        }
        assert_eq!(tx.tx_out[3].pk_script, change, "change last");
        assert!(tx.tx_in.iter().all(|i| !i.signature_script.is_empty()));
        assert_eq!(backend.published(), vec![vec![tx.clone()]]);
        assert!(recorded(&w, &tx.tx_hash()));
        assert!(has_row(&w, &internal(&w, 1)), "the change row recorded");
        assert!(!w.locked_outpoint(&funding, 0));
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 2);
    }

    /// QK-0272, fixed: with `dont_sign_tx` nothing is signed, recorded or
    /// published and the inputs leave the lock set, while both the split
    /// address's row (by its own issue) and the change address's row (by
    /// its own write transaction, with OQ4 (b)'s last-returned child) are
    /// written and the cursor stays past both.
    #[test]
    fn dont_sign_tx_writes_the_change_row() {
        let (w, backend, funding) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        let mut prng = Prng::from_seed([9; 32]);
        let r = PurchaseTicketsRequest {
            dont_sign_tx: true,
            ..req(2)
        };
        let (tx, indexes) = w
            .individual_split_with(
                &Ctx::background(),
                &r,
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .expect("split");
        assert_eq!(indexes, vec![0, 1]);
        assert_eq!(tx.tx_out.len(), 3, "two splits and change");
        assert!(tx.tx_in.iter().all(|i| i.signature_script.is_empty()));
        assert!(backend.published().is_empty());
        assert!(!recorded(&w, &tx.tx_hash()));
        assert!(has_row(&w, &internal(&w, 0)), "the split address's row");
        assert!(has_row(&w, &internal(&w, 1)), "the change row (QK-0272)");
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 2);
        assert!(!w.locked_outpoint(&funding, 0), "released by authoring");
        let last_returned = w
            .store()
            .view(|t| {
                let mut r = t;
                w.manager().account_properties(&mut r, 0)
            })
            .expect("properties")
            .last_returned_internal_index;
        assert_eq!(last_returned, 1, "both the split and change children");
    }

    /// With `dont_sign_tx` and no change output (a dust remainder), only
    /// the split address's row and last-returned child are written.
    #[test]
    fn dont_sign_tx_without_change_writes_no_change_row() {
        let (w, backend, funding) = mined(&[20_005_000]);
        w.set_relay_fee(Amount(10_000));
        let mut prng = Prng::from_seed([9; 32]);
        let r = PurchaseTicketsRequest {
            dont_sign_tx: true,
            ..req(1)
        };
        let (tx, indexes) = w
            .individual_split_with(
                &Ctx::background(),
                &r,
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .expect("split");
        assert_eq!(indexes, vec![0]);
        assert_eq!(tx.tx_out.len(), 1, "no change output");
        assert!(tx.tx_in.iter().all(|i| i.signature_script.is_empty()));
        assert!(backend.published().is_empty());
        assert!(!recorded(&w, &tx.tx_hash()));
        assert!(has_row(&w, &internal(&w, 0)), "the split address's row");
        assert!(!has_row(&w, &internal(&w, 1)), "no change address taken");
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 1);
        assert!(!w.locked_outpoint(&funding, 0), "released by authoring");
        let last_returned = w
            .store()
            .view(|t| {
                let mut r = t;
                w.manager().account_properties(&mut r, 0)
            })
            .expect("properties")
            .last_returned_internal_index;
        assert_eq!(last_returned, 0, "only the split address's");
    }

    /// With `dont_sign_tx`, a split refused by the high-fee guard fails
    /// inside `author_tx` before the change row's write, so the change
    /// row is not written while the cursor stays past both (QK-0796).
    #[test]
    fn dont_sign_tx_refused_for_high_fee_writes_no_change_row() {
        let (w, backend, funding) = mined(&[200_000_000]);
        w.set_relay_fee(Amount(100_000_000));
        let mut prng = Prng::from_seed([9; 32]);
        let r = PurchaseTicketsRequest {
            dont_sign_tx: true,
            ..req(1)
        };
        let err = w
            .individual_split_with(
                &Ctx::background(),
                &r,
                Amount(10_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .unwrap_err();
        assert_eq!(
            err.render(purse_errors::DAEMON_SEPARATOR),
            "individualSplit: policy violation: high fee"
        );
        assert!(err.is_kind(Kind::Policy));
        assert!(backend.published().is_empty());
        assert!(has_row(&w, &internal(&w, 0)), "the split address's row");
        assert!(!has_row(&w, &internal(&w, 1)), "change row not written");
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 2);
        assert!(!w.locked_outpoint(&funding, 0), "released on error");
        let last_returned = w
            .store()
            .view(|t| {
                let mut r = t;
                w.manager().account_properties(&mut r, 0)
            })
            .expect("properties")
            .last_returned_internal_index;
        assert_eq!(last_returned, 0, "only the split address's");
    }

    /// An insufficient balance after the split address was taken: the
    /// error is wrapped in `individualSplit` and the cursor stays past
    /// the split address (QK-0796), whose row its own issue wrote.
    #[test]
    fn an_insufficient_balance_is_wrapped_and_keeps_the_split_address() {
        let (w, backend, _) = mined(&[50_000_000]);
        let mut prng = Prng::from_seed([9; 32]);
        let err = w
            .individual_split_with(
                &Ctx::background(),
                &req(4),
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .unwrap_err();
        assert_eq!(
            err.render(purse_errors::DAEMON_SEPARATOR),
            "individualSplit: insufficient balance:: txauthor.NewUnsignedTransaction",
            "Go's rendering of the kind lifted from the wrapped error"
        );
        assert!(err.is_kind(Kind::InsufficientBalance));
        assert!(backend.published().is_empty());
        assert!(has_row(&w, &internal(&w, 0)));
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 1);
    }

    /// The split address's error is Go's `NewInternalAddress` error,
    /// unwrapped, before anything is drawn.
    #[test]
    fn the_split_address_error_is_returned_unwrapped() {
        let (w, _, _) = mined(&[50_000_000]);
        let mut prng = Prng::from_seed([9; 32]);
        let mut twin = Prng::from_seed([9; 32]);
        let r = PurchaseTicketsRequest {
            source_account: 7,
            ..req(1)
        };
        let err = w
            .individual_split_with(
                &Ctx::background(),
                &r,
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .unwrap_err();
        let text = err.render(purse_errors::DAEMON_SEPARATOR);
        assert!(
            text.starts_with("wallet.NewInternalAddress: "),
            "unwrapped: {text}"
        );
        assert_eq!(prng.uint64(), twin.uint64(), "nothing drawn");
    }

    /// A refused publish abandons the recorded split (QK-0804: the change
    /// row stays) and returns the publish's error under `individualSplit`.
    #[test]
    fn a_failed_publish_abandons_the_split() {
        let (w, backend, funding) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        backend.script_publish(Err(crate::ScriptedError::new(Kind::Other, "refused")));
        let mut prng = Prng::from_seed([9; 32]);
        let err = w
            .individual_split_with(
                &Ctx::background(),
                &req(1),
                Amount(20_000_000),
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .unwrap_err();
        assert_eq!(
            err.render(purse_errors::DAEMON_SEPARATOR),
            "individualSplit: refused"
        );
        let tx = &backend.published()[0][0];
        assert!(!recorded(&w, &tx.tx_hash()), "abandoned");
        assert!(has_row(&w, &internal(&w, 1)), "the change row stays");
        assert!(!w.locked_outpoint(&funding, 0));
    }
}
