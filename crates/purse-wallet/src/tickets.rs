// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Stake ticket construction and purchase orchestration (`wallet/createtx.go:
//! 922-992,1152-1668`, `wallet/wallet.go:1549-1701`; spec 11 §3.1, §4.1,
//! §5.2, §5.3; Phase 9 OQ2 (a)).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::select;
use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_stake::{check_sstx, sstx_null_output_amounts};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_mixclient::CoinJoin;
use purse_snacl::RandomSource;
use purse_txrules::poolfees::stake_pool_ticket_fee;
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_INPUT_SIZE, estimate_serialize_size,
};
use purse_udb::addrmgr::INTERNAL_BRANCH;
use purse_udb::txstore::TxRecord;

use crate::addresses::{AccountBranchChildUpdates, AddressUpdates, GapPolicy, P2pkhChangeSource};
use crate::createtx::AuthorTx;
use crate::ctx::{Cancel, Ctx};
use crate::mixing::smallest_mix_change;
use crate::network::NetworkBackend;
use crate::select::{Input, ProcessRandom, uint64n};
use crate::sign::validate_msg_tx;
use crate::split::{PurchaseTicketsRequest, needed_per_ticket};
use crate::unmined::unix_now;
use crate::voting::query_subsidy_split_flags;
use crate::wallet::Wallet;

/// Go's `revocationFeeLimit` (`wallet/createtx.go:40`): `1 << 14` (16,384
/// atoms), committed in bytes 30–31 of every ticket reward commitment (`00 4e`).
pub const REVOCATION_FEE_LIMIT: i64 = 1 << 14;

/// Sentinel error message for Go's `errVSPFeeRequiresUTXOSplit` (spec 11 §3.1,
/// §5.2).
pub const ERR_VSP_FEE_REQUIRES_UTXO_SPLIT: &str = "paying VSP fee requires UTXO split";

/// Returns `true` if `err` is the UTXO-split retry sentinel
/// [`ERR_VSP_FEE_REQUIRES_UTXO_SPLIT`].
#[must_use]
pub fn is_vsp_fee_requires_utxo_split(err: &AnyError) -> bool {
    err.to_string().contains(ERR_VSP_FEE_REQUIRES_UTXO_SPLIT)
}

/// Go's `PurchaseTicketsResponse` (`wallet/wallet.go:1578-1582`): tickets and
/// split transaction produced by [`Wallet::purchase_tickets`] /
/// [`Wallet::purchase_tickets_detailed`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PurchaseTicketsResponse {
    /// Ticket hashes in split-output order.
    pub ticket_hashes: Vec<Hash>,
    /// Ticket transactions in split-output order.
    pub tickets: Vec<MsgTx>,
    /// The funding split transaction, if created.
    pub split_tx: Option<MsgTx>,
}

fn new_msg_tx() -> MsgTx {
    MsgTx {
        version: 1,
        ..MsgTx::default()
    }
}

fn new_tx_in(outpoint: OutPoint, value_in: i64) -> TxIn {
    TxIn {
        previous_out_point: outpoint,
        sequence: u32::MAX,
        value_in,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    }
}

/// Go's `makeTicket` (`wallet/createtx.go:923-992`, spec 11 §4.1): builds an
/// unsigned 1-input, 3-output stake ticket transaction (`SStx`) spending
/// `input` (value `ticket_cost + ticket_fee`) with voting rights paid to
/// `addr_vote`, reward commitment to `addr_subsidy` (vote fee limit 0,
/// revocation fee limit [`REVOCATION_FEE_LIMIT`]), and zero-value stake change
/// to the all-zero P2PKH hash.
///
/// # Errors
///
/// Returns `Kind::Invalid` if `addr_vote` or `addr_subsidy` cannot produce
/// stake scripts, `dcroxide_stake::sstx_null_output_amounts` errors for a
/// non-positive `ticket_cost`, or `Kind::Bug` under `stake.CheckSStx` if the
/// resulting transaction fails consensus structural validation.
pub fn make_ticket(
    params: &Params,
    input: &Input,
    addr_vote: &Address,
    addr_subsidy: &Address,
    ticket_cost: Amount,
) -> Result<MsgTx, AnyError> {
    let mut mtx = new_msg_tx();
    let outpoint = OutPoint {
        hash: input.outpoint.hash,
        index: input.outpoint.index,
        tree: TX_TREE_REGULAR,
    };
    mtx.tx_in.push(new_tx_in(outpoint, input.prev_out.value));

    let Some((vote_ver, vote_script)) = addr_vote.voting_rights_script() else {
        return Err(e!(
            Kind::Invalid,
            "account does not return compatible stake addresses"
        )
        .into());
    };
    mtx.tx_out.push(TxOut {
        value: ticket_cost.0,
        version: vote_ver,
        pk_script: vote_script,
    });

    let (_, amounts_committed) =
        sstx_null_output_amounts(&[input.prev_out.value], &[0], ticket_cost.0)
            .map_err(|err| AnyError::new(err.to_string()))?;

    let Some((commit_ver, commit_script)) =
        addr_subsidy.reward_commitment_script(amounts_committed[0], 0, REVOCATION_FEE_LIMIT)
    else {
        return Err(e!(
            Kind::Invalid,
            "account does not return compatible stake addresses"
        )
        .into());
    };
    mtx.tx_out.push(TxOut {
        value: 0,
        version: commit_ver,
        pk_script: commit_script,
    });

    let addr_zeroed = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [0u8; 20],
    };
    let Some((change_ver, change_script)) = addr_zeroed.stake_change_script() else {
        return Err(e!(Kind::Bug, "zeroed P2PKH address failed stake_change_script").into());
    };
    mtx.tx_out.push(TxOut {
        value: 0,
        version: change_ver,
        pk_script: change_script,
    });

    check_sstx(&mtx).map_err(|err| {
        AnyError::from(e!(Op::new("stake.CheckSStx"), Kind::Bug, err.to_string()))
    })?;
    Ok(mtx)
}

/// RAII guard cancelling a wrapped network context on return.
struct CancelGuard(Option<Cancel>);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            c.cancel();
        }
    }
}

/// RAII guard running Go's deferred `watchHDAddrs` + `LoadTxFilter` at exit of
/// `purchaseTickets` using a fresh non-cancellable context (spec 11 §5.3 step 6).
struct WatchAfterPurchaseGuard<'a> {
    wallet: &'a Wallet,
    n: &'a dyn NetworkBackend,
    watch_outpoints: Vec<OutPoint>,
}

impl Drop for WatchAfterPurchaseGuard<'_> {
    fn drop(&mut self) {
        let bg = Ctx::background();
        let log = self.wallet.wallet_logger();
        if let Err(err) = self.wallet.watch_hd_addrs(&bg, false, self.n)
            && let Some(l) = &log
        {
            l.error(&format!(
                "Failed to watch for future addresses after ticket purchases: {err}"
            ));
        }
        if !self.watch_outpoints.is_empty()
            && let Err(err) = self
                .n
                .load_tx_filter(&bg, false, &[], &self.watch_outpoints)
            && let Some(l) = &log
        {
            l.error(&format!("Failed to watch outpoints: {err}"));
        }
    }
}

/// RAII guard unlocking every VSP fee credit set that was not handed off to
/// `VspClient::process` (Phase 9 OQ2 (a) / Q6 fix — eliminates leaked UTXO
/// locks on early exit, publish error, cancellation, or `dont_sign_tx`).
struct FeeCreditsGuard<'a> {
    wallet: &'a Wallet,
    sets: Vec<Option<Vec<Input>>>,
}

impl<'a> FeeCreditsGuard<'a> {
    fn new(wallet: &'a Wallet) -> Self {
        Self {
            wallet,
            sets: Vec::new(),
        }
    }

    fn push(&mut self, inputs: Vec<Input>) {
        self.sets.push(Some(inputs));
    }

    fn clear_and_replace(&mut self, new_sets: Vec<Vec<Input>>) {
        self.sets = new_sets.into_iter().map(Some).collect();
    }

    fn drop_first_and_unlock(&mut self) {
        if !self.sets.is_empty()
            && let Some(inputs) = self.sets.remove(0)
        {
            self.unlock_slice(&inputs);
        }
    }

    fn take(&mut self, idx: usize) -> Option<Vec<Input>> {
        self.sets.get_mut(idx).and_then(Option::take)
    }

    fn unlock_slice(&self, inputs: &[Input]) {
        let log = self.wallet.wallet_logger();
        for c in inputs {
            self.wallet
                .unlock_outpoint(&c.outpoint.hash, c.outpoint.index);
            if let Some(l) = &log {
                l.debug(&format!(
                    "Unlocked unneeded credit for VSP fee tx: {}",
                    c.outpoint
                ));
            }
        }
    }
}

impl Drop for FeeCreditsGuard<'_> {
    fn drop(&mut self) {
        let sets = std::mem::take(&mut self.sets);
        for mut slot in sets {
            if let Some(inputs) = slot.take() {
                self.unlock_slice(&inputs);
            }
        }
    }
}

fn sum_inputs(inputs: &[Input]) -> i64 {
    inputs
        .iter()
        .map(|i| i.prev_out.value)
        .fold(0i64, i64::wrapping_add)
}

impl Wallet {
    /// Go's `(*Wallet).PurchaseTickets` (`wallet/wallet.go:1585-1701`, spec 11
    /// §5.2 & §5.3): purchases `req.count` tickets (with optional VSP fee
    /// reservation, UTXO-split retry, signing, recording, publishing, and VSP
    /// handoff).
    ///
    /// Mutates `req.count`, `req.min_conf`, and `req.extra_split_output` in
    /// the same way Go does. Returns only the error on failure; callers that
    /// also need partial progress (such as `purse-ticketbuyer`) should call
    /// [`Self::purchase_tickets_detailed`].
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.PurchaseTickets` (or unwrapped for UTXO-split
    /// funding helpers matching Go §5.2).
    pub fn purchase_tickets(
        self: &Arc<Self>,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        req: &mut PurchaseTicketsRequest,
    ) -> Result<PurchaseTicketsResponse, AnyError> {
        let (resp, res) =
            self.purchase_tickets_detailed(ctx, n, req, &mut ProcessRandom, unix_now());
        res.map(|()| resp)
    }

    /// [`Self::purchase_tickets`] returning both the (possibly partial)
    /// [`PurchaseTicketsResponse`] and the result, with injectable `rng` and
    /// `received` timestamp.
    pub fn purchase_tickets_detailed(
        self: &Arc<Self>,
        ctx: &Ctx,
        n: &dyn NetworkBackend,
        req: &mut PurchaseTicketsRequest,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> (PurchaseTicketsResponse, Result<(), AnyError>) {
        const OP: Op = Op::new("wallet.PurchaseTickets");
        if req.mixing && !self.mixing_enabled() {
            return (
                PurchaseTicketsResponse::default(),
                Err(e!(OP, Kind::Invalid, "wallet mixing support is disabled").into()),
            );
        }

        let (wrapped_ctx, cancel) = n.wrap_context(ctx);
        let _cancel_guard = CancelGuard(Some(cancel));

        let (resp, res) = self.purchase_tickets_inner(&wrapped_ctx, &OP, n, req, rng, received);
        let Err(err) = res else {
            return (resp, Ok(()));
        };
        if !is_vsp_fee_requires_utxo_split(&err) || req.dont_sign_tx {
            return (resp, Err(err));
        }

        // Spec 11 §5.2 UTXO-split retry path: create a single UTXO sized for
        // one VSP fee + fee-tx mining fee, then retry purchase for 1 ticket.
        if let Err(split_err) =
            self.split_utxo_for_vsp_fee(&wrapped_ctx, &OP, n, req, rng, received)
        {
            return (PurchaseTicketsResponse::default(), Err(split_err));
        }

        self.purchase_tickets_inner(&wrapped_ctx, &OP, n, req, rng, received)
    }

    fn split_utxo_for_vsp_fee(
        &self,
        ctx: &Ctx,
        op: &Op,
        n: &dyn NetworkBackend,
        req: &mut PurchaseTicketsRequest,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<(), AnyError> {
        let Some(vsp) = req.vsp_client.as_ref() else {
            return Err(AnyError::new(ERR_VSP_FEE_REQUIRES_UTXO_SPLIT));
        };
        let fee_percent = vsp.fee_percentage(ctx)?;
        let sdiff = self.next_stake_difficulty()?;
        let (_, height) = self.main_chain_tip();
        let (dcp0010, dcp0012) = query_subsidy_split_flags(
            ctx,
            height,
            self.chain_params(),
            n.deployments_querier(),
            true,
        )?;
        let relay_fee = self.relay_fee();
        // Spec 11 §5.2 step 8 (Q3): Go passes relay_fee here rather than ticket_fee.
        let vsp_fee = stake_pool_ticket_fee(
            sdiff,
            relay_fee,
            height,
            fee_percent,
            self.chain_params(),
            dcp0010,
            dcp0012,
        )
        .map_err(AnyError::from)?;

        let addr = self.new_internal_address(ctx, req.source_account, GapPolicy::Error)?;
        let (ver, pk_script) = addr.payment_script();
        let placeholder_out = TxOut {
            value: 0,
            version: ver,
            pk_script: pk_script.clone(),
        };
        // Spec 11 §5.2 step 9 (Q4): Go passes REDEEM_P2PKH_INPUT_SIZE (166).
        let est_size = estimate_serialize_size(&[REDEEM_P2PKH_INPUT_SIZE], &[placeholder_out], 0);
        let txfee = purse_txrules::fee_for_serialize_size(relay_fee, est_size);

        let split_out = TxOut {
            value: vsp_fee.0.wrapping_add(txfee.0),
            version: ver,
            pk_script,
        };
        let a = AuthorTx {
            outputs: &[split_out],
            account: req.source_account,
            change_account: req.source_account,
            minconf: req.min_conf,
            randomize_change_idx: true,
            tx_fee: relay_fee,
            dont_sign_tx: false,
            is_treasury: false,
        };
        let (tx, change_index, watch) = {
            let mut locked = self.outpoints();
            let authored = self.author_tx(ctx, op, &a, &mut locked, rng)?;
            let change_index = authored.atx.change_index;
            let watch = self.record_authored_tx(ctx, op, &authored, &mut locked, received)?;
            (authored.atx.tx, change_index, watch)
        };
        self.publish_and_watch(ctx, op, Some(n), &tx, &watch)?;

        let index: usize = if change_index == 0 { 1 } else { 0 };
        let Some(prev_out) = tx.tx_out.get(index).cloned() else {
            return Err(e!(op, Kind::Bug, "UTXO split transaction missing output").into());
        };
        let tx_hash = tx.tx_hash();
        req.min_conf = 0;
        req.count = 1;
        req.extra_split_output = Some(Input {
            outpoint: OutPoint {
                hash: tx_hash,
                index: index as u32,
                tree: TX_TREE_REGULAR,
            },
            prev_out,
        });
        Ok(())
    }

    fn purchase_tickets_inner(
        self: &Arc<Self>,
        ctx: &Ctx,
        op: &Op,
        n: &dyn NetworkBackend,
        req: &mut PurchaseTicketsRequest,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> (PurchaseTicketsResponse, Result<(), AnyError>) {
        let mut response = PurchaseTicketsResponse::default();
        if req.min_conf < 0 {
            return (
                response,
                Err(e!(op, Kind::Invalid, "negative minconf").into()),
            );
        }
        if req.expiry < 0 {
            return (
                response,
                Err(e!(op, Kind::Invalid, "negative expiry").into()),
            );
        }
        if usize::try_from(req.count.max(0)).map_or(true, |c| c > crate::split::MAX_SPLIT_OUTPUTS) {
            return (
                response,
                Err(e!(op, Kind::Invalid, "signed tx size exceeds allowed maximum").into()),
            );
        }

        let (_, tip_height) = self.main_chain_tip();
        if req.expiry > 0 && req.expiry <= tip_height.wrapping_add(1) {
            return (
                response,
                Err(e!(
                    op,
                    Kind::Invalid,
                    "expiry height must be above next block height"
                )
                .into()),
            );
        }

        let ticket_price = match self.next_stake_difficulty() {
            Ok(p) => p,
            Err(err) if err.is_kind(Kind::Deployment) => match n.stake_difficulty(ctx) {
                Ok(p) => p,
                Err(rpc_err) => return (response, Err(rpc_err)),
            },
            Err(err) => return (response, Err(err)),
        };

        let relay_fee = self.relay_fee();
        let needed = needed_per_ticket(ticket_price, relay_fee);
        let ticket_fee = Amount(needed.0.wrapping_sub(ticket_price.0));

        let mut watch_guard = WatchAfterPurchaseGuard {
            wallet: self,
            n,
            watch_outpoints: Vec::new(),
        };
        let mut fee_credits = FeeCreditsGuard::new(self);
        let log = self.wallet_logger();

        // Step 7: VSP fee reservation (spec 11 §5.3).
        if let Some(vsp) = req.vsp_client.as_ref() {
            let fee_price = match vsp.fee_percentage(ctx) {
                Ok(p) => p,
                Err(err) => return (response, Err(err)),
            };
            let (dcp0010, dcp0012) = match query_subsidy_split_flags(
                ctx,
                tip_height,
                self.chain_params(),
                n.deployments_querier(),
                true,
            ) {
                Ok(flags) => flags,
                Err(err) => return (response, Err(err)),
            };
            let fee = match stake_pool_ticket_fee(
                ticket_price,
                ticket_fee,
                tip_height,
                fee_price,
                self.chain_params(),
                dcp0010,
                dcp0012,
            ) {
                Ok(f) => f,
                Err(err) => return (response, Err(AnyError::from(err))),
            };

            if let Some(extra) = req.extra_split_output.clone() {
                self.lock_outpoint(&extra.outpoint.hash, extra.outpoint.index);
                fee_credits.push(vec![extra]);
            }

            let mut ticket_credits: Vec<Vec<Input>> = Vec::new();
            let mut low_balance = false;
            let target_count = req.count.max(0);
            for _ in 0..target_count {
                if req.extra_split_output.is_none() {
                    match self.reserve_outputs_for_amount(
                        req.source_account,
                        fee,
                        req.min_conf,
                        rng,
                    ) {
                        Ok(inputs) => fee_credits.push(inputs),
                        Err(err) if err.is_kind(Kind::InsufficientBalance) => {
                            low_balance = true;
                            break;
                        }
                        Err(err) => {
                            if let Some(l) = &log {
                                l.error(&format!("ReserveOutputsForAmount failed: {err}"));
                            }
                            for tc in &ticket_credits {
                                for c in tc {
                                    self.unlock_outpoint(&c.outpoint.hash, c.outpoint.index);
                                }
                            }
                            return (response, Err(err));
                        }
                    }
                }

                match self.reserve_outputs_for_amount(
                    req.source_account,
                    ticket_price,
                    req.min_conf,
                    rng,
                ) {
                    Ok(inputs) => ticket_credits.push(inputs),
                    Err(err) if err.is_kind(Kind::InsufficientBalance) => {
                        low_balance = true;
                        if let Ok(rest) = self.reserve_outputs(req.source_account, req.min_conf)
                            && !rest.is_empty()
                        {
                            ticket_credits.push(rest);
                        }
                        break;
                    }
                    Err(err) => {
                        if let Some(l) = &log {
                            l.error(&format!("ReserveOutputsForAmount failed: {err}"));
                        }
                        for tc in &ticket_credits {
                            for c in tc {
                                self.unlock_outpoint(&c.outpoint.hash, c.outpoint.index);
                            }
                        }
                        return (response, Err(err));
                    }
                }
            }

            // Unlock ticket credits (they were locked only to separate them from
            // fee credits during reservation).
            for tc in &ticket_credits {
                for c in tc {
                    self.unlock_outpoint(&c.outpoint.hash, c.outpoint.index);
                    if let Some(l) = &log {
                        l.debug(&format!("Unlocked credit for ticket tx: {}", c.outpoint));
                    }
                }
            }

            // Step 7.8: Reallocate under UTXO contention.
            if low_balance {
                let mut credits: Vec<Vec<Input>> = Vec::new();
                for slot in &mut fee_credits.sets {
                    if let Some(s) = slot.take() {
                        credits.push(s);
                    }
                }
                credits.extend(ticket_credits);
                credits.sort_by_key(|c| std::cmp::Reverse(sum_inputs(c)));

                if credits.is_empty() {
                    return (response, Err(e!(Kind::InsufficientBalance).into()));
                }

                let max_count = (credits.len().saturating_sub(1)) as i64;
                req.count = req.count.min(max_count);

                let mut freed_balance: i64 = 0;
                let mut extra_split = true;
                while req.count > 1 && !credits.is_empty() {
                    let top = credits.remove(0);
                    for c in &top {
                        self.unlock_outpoint(&c.outpoint.hash, c.outpoint.index);
                    }
                    freed_balance = freed_balance.wrapping_add(sum_inputs(&top));
                    if freed_balance > ticket_price.0.saturating_mul(req.count) {
                        extra_split = false;
                        break;
                    }
                    req.count = req.count.saturating_sub(1);
                }

                let mut remaining: i64 = 0;
                for set in &credits {
                    for c in set {
                        self.lock_outpoint(&c.outpoint.hash, c.outpoint.index);
                    }
                    remaining = remaining.wrapping_add(sum_inputs(set));
                }
                fee_credits.clear_and_replace(credits);

                if req.count < 2 && extra_split {
                    if ticket_price.0 > freed_balance.wrapping_add(remaining) {
                        return (response, Err(e!(Kind::InsufficientBalance).into()));
                    }
                    return (
                        response,
                        Err(AnyError::new(ERR_VSP_FEE_REQUIRES_UTXO_SPLIT)),
                    );
                }
            }

            let total_fee_value: i64 = fee_credits
                .sets
                .iter()
                .flatten()
                .map(|s| sum_inputs(s))
                .fold(0i64, i64::wrapping_add);
            if let Some(l) = &log {
                l.info(&format!(
                    "Reserved credits for {} tickets: total fee: {}",
                    req.count,
                    Amount(total_fee_value)
                ));
                for set in fee_credits.sets.iter().flatten() {
                    for c in set {
                        l.debug(&format!("{} reserved for vsp fee transaction", c.outpoint));
                    }
                }
            }
        }

        // Step 8: Split loop (decrement count on InsufficientBalance when > 1).
        let (split_tx, out_indexes) = loop {
            let split_res = if req.mixing {
                self.mixed_split(ctx, req, needed, rng)
            } else {
                self.individual_split_with(ctx, req, needed, rng, received)
            };
            match split_res {
                Ok(pair) => break pair,
                Err(err) => {
                    if err.is_kind(Kind::InsufficientBalance) && req.count > 1 {
                        req.count = req.count.saturating_sub(1);
                        fee_credits.drop_first_and_unlock();
                        continue;
                    }
                    return (response, Err(e!(op, err).into()));
                }
            }
        };

        // Step 9: Record and publish split tx (if signing).
        response.split_tx = Some(split_tx.clone());
        let split_hash = split_tx.tx_hash();
        if !req.dont_sign_tx {
            let rec = match TxRecord::from_msg_tx(split_tx.clone(), received) {
                Ok(r) => r,
                Err(err) => return (PurchaseTicketsResponse::default(), Err(err)),
            };
            let watch = {
                let mut locked = self.outpoints();
                self.store()
                    .update(|dbtx| self.process_transaction_record(ctx, dbtx, &mut locked, &rec))
            };
            match watch {
                Ok(ops) => watch_guard.watch_outpoints.extend(ops),
                Err(err) => return (PurchaseTicketsResponse::default(), Err(err)),
            }
            self.mark_recently_published(split_hash);
            if let Err(err) = n.publish_transactions(ctx, std::slice::from_ref(&split_tx)) {
                // OQ4 (a): for mixed splits, `dicemix` already published the
                // coinjoin; tolerate idempotent duplicate / already-mined errors.
                if !(req.mixing && is_duplicate_tx_publish_err(&err)) {
                    return (PurchaseTicketsResponse::default(), Err(err));
                }
            }
        }

        // Step 10: Calculate ascending trickle times for mixed tickets
        // (`wallet/createtx.go:1487-1500`: 20s..60s from now by default).
        let mut trickle_tickets: Vec<Instant> = Vec::new();
        if req.mixing && !req.dont_sign_tx {
            let (min_wait, span_wait) = self.mix_trickle_range();
            let now = Instant::now();
            let span_nanos = u64::try_from(span_wait.as_nanos()).unwrap_or(0);
            trickle_tickets.reserve(out_indexes.len());
            for _ in 0..out_indexes.len() {
                let jitter = if span_nanos > 0 {
                    Duration::from_nanos(uint64n(rng, span_nanos).unwrap_or(0))
                } else {
                    Duration::ZERO
                };
                let offset = min_wait.saturating_add(jitter);
                trickle_tickets.push(now.checked_add(offset).unwrap_or(now));
            }
            trickle_tickets.sort();
        }

        // Step 11: Create and sign tickets.
        let params = self.chain_params();
        for out_idx in out_indexes {
            let Some(prev_out) = split_tx.tx_out.get(out_idx).cloned() else {
                return (
                    response,
                    Err(e!(op, Kind::Bug, "split output index out of range").into()),
                );
            };
            let split_input = Input {
                outpoint: OutPoint {
                    hash: split_hash,
                    index: out_idx as u32,
                    tree: TX_TREE_REGULAR,
                },
                prev_out,
            };
            if let Some(l) = &log {
                l.info(&format!("Split output is {}", split_input.outpoint));
            }

            let addr_vote = match self.next_address(
                ctx,
                op,
                &mut AddressUpdates::Own,
                &[],
                req.voting_account,
                INTERNAL_BRANCH,
                GapPolicy::Ignore,
            ) {
                Ok(a) => a,
                Err(err) => return (PurchaseTicketsResponse::default(), Err(err)),
            };
            let child_idx = addr_vote.path().2;
            if let Err(err) = self.signing_address_at_idx(op, req.voting_account, child_idx) {
                return (PurchaseTicketsResponse::default(), Err(err));
            }

            let (subsidy_account, subsidy_branch) = if req.mixing {
                (req.mixed_account, req.mixed_account_branch)
            } else {
                (req.source_account, INTERNAL_BRANCH)
            };
            let addr_subsidy = match self.next_address(
                ctx,
                op,
                &mut AddressUpdates::Own,
                &[],
                subsidy_account,
                subsidy_branch,
                GapPolicy::Ignore,
            ) {
                Ok(a) => a,
                Err(err) => return (PurchaseTicketsResponse::default(), Err(err)),
            };

            let mut locked = self.outpoints();
            let mut ticket_slot_idx = None;
            let update_res = self
                .store()
                .update(|dbtx| -> Result<Vec<OutPoint>, AnyError> {
                    let mut ticket = make_ticket(
                        params,
                        &split_input,
                        addr_vote.address(),
                        addr_subsidy.address(),
                        ticket_price,
                    )?;
                    ticket.expiry = req.expiry as u32;
                    let ticket_hash = ticket.tx_hash();
                    // Append before signing (matching Go Q7); overwritten with the
                    // signed transaction below once signed.
                    ticket_slot_idx = Some(response.tickets.len());
                    response.ticket_hashes.push(ticket_hash);
                    response.tickets.push(ticket.clone());

                    if req.dont_sign_tx {
                        return Ok(Vec::new());
                    }

                    self.sign_p2pkh_msg_tx(
                        &mut ticket,
                        std::slice::from_ref(&split_input.prev_out),
                        dbtx,
                    )?;
                    validate_msg_tx(
                        op,
                        &ticket,
                        std::slice::from_ref(&split_input.prev_out.pk_script),
                    )?;
                    self.check_high_fees(Amount(split_input.prev_out.value), &ticket)?;
                    if let Some(idx) = ticket_slot_idx {
                        response.tickets[idx] = ticket.clone();
                    }

                    let rec = TxRecord::from_msg_tx(ticket, received)?;
                    let ops = self.process_transaction_record(ctx, dbtx, &mut locked, &rec)?;
                    self.mark_recently_published(ticket_hash);
                    Ok(ops)
                });
            drop(locked);

            match update_res {
                Ok(ops) => watch_guard.watch_outpoints.extend(ops),
                Err(err) => return (response, Err(e!(op, err).into())),
            }
        }

        // Step 12: Unsigned return (FeeCreditsGuard drops and unlocks all VSP fee credits).
        if req.dont_sign_tx {
            return (response, Ok(()));
        }

        // Step 13: Publish tickets sequentially (with ascending trickle when
        // mixing) and hand off to VSP.
        for (i, ticket) in response.tickets.iter().enumerate() {
            if let Some(&trickle_at) = trickle_tickets.get(i) {
                let wait = trickle_at.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    let timer = crossbeam_channel::after(wait);
                    if let Some(done_rx) = ctx.done_rx() {
                        select! {
                            recv(done_rx) -> _ => {
                                let cancel_err = ctx.err().unwrap_or_else(|| crate::ctx::CANCELED.clone());
                                return (response, Err(e!(op, cancel_err).into()));
                            }
                            recv(timer) -> _ => {}
                        }
                    } else {
                        let _ = timer.recv();
                    }
                }
            }
            if let Some(cancel_err) = ctx.err() {
                return (response, Err(e!(op, cancel_err).into()));
            }
            if let Err(err) = n.publish_transactions(ctx, std::slice::from_ref(ticket)) {
                return (response, Err(e!(op, err).into()));
            }
            let ticket_hash = response.ticket_hashes[i];
            if let Some(l) = &log {
                l.info(&format!("Published ticket purchase {ticket_hash}"));
            }

            let Some(vsp) = req.vsp_client.as_ref() else {
                continue;
            };
            // OQ2 (a) / Q6 fix: take only THIS ticket's fee credits; remaining
            // tickets' credits stay guarded in `fee_credits` until published.
            let Some(credits) = fee_credits.take(i) else {
                continue;
            };
            let mut fee_tx = new_msg_tx();
            for c in &credits {
                fee_tx.tx_in.push(new_tx_in(c.outpoint, c.prev_out.value));
            }

            let vsp_ticket = match self.new_vsp_ticket(ticket_hash) {
                Ok(t) => t,
                Err(err) => {
                    if let Some(l) = &log {
                        l.error(&format!(
                            "Failed to create VSP ticket for {ticket_hash}: {err}"
                        ));
                    }
                    fee_credits.unlock_slice(&credits);
                    continue;
                }
            };

            if let Err(err) = vsp.process(ctx, vsp_ticket, Some(fee_tx)) {
                if let Some(l) = &log {
                    l.error(&format!(
                        "Failed to process VSP fee payment for {ticket_hash}: {err}"
                    ));
                }
                fee_credits.unlock_slice(&credits);
            }
        }

        (response, Ok(()))
    }

    /// Go's `mixedSplit` (`wallet/createtx.go:1000-1093`, Spec 13 §7):
    /// participates in a CoinShuffle++ mixing session to create `req.count`
    /// outputs sized to `needed_per_ticket` (plus optional change) paying
    /// `(req.mixed_split_account, req.mixed_account_branch)`.
    fn mixed_split(
        self: &Arc<Self>,
        ctx: &Ctx,
        req: &PurchaseTicketsRequest,
        needed_per_ticket: Amount,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> Result<(MsgTx, Vec<usize>), AnyError> {
        let max_tx_size_usize = self.chain_params().max_tx_size;
        let p2pkh_len = usize::try_from(P2PKH_PK_SCRIPT_SIZE).unwrap_or(25);
        // Each serialized P2PKH TxOut is 8 (value) + 2 (version) + 1 (varint) + 25 = 36 bytes.
        let max_outputs = max_tx_size_usize
            .checked_div(11usize.saturating_add(p2pkh_len))
            .unwrap_or(0);
        let count_usize = match usize::try_from(req.count.max(0)) {
            Ok(c) if c <= max_outputs => c,
            _ => {
                return Err(e!(Kind::Invalid, "signed tx size exceeds allowed maximum").into());
            }
        };
        let placeholder_script = vec![0u8; p2pkh_len];
        let mix_outs: Vec<TxOut> = (0..count_usize)
            .map(|_| TxOut {
                value: needed_per_ticket.0,
                version: 0,
                pk_script: placeholder_script.clone(),
            })
            .collect();

        let relay_fee = self.relay_fee();
        let max_tx_size = i64::try_from(self.chain_params().max_tx_size).unwrap_or(i64::MAX);
        let mut change_updates = AccountBranchChildUpdates::default();

        struct UnlockMany<'a> {
            wallet: &'a Wallet,
            outpoints: Vec<OutPoint>,
        }
        impl Drop for UnlockMany<'_> {
            fn drop(&mut self) {
                for op in &self.outpoints {
                    self.wallet.unlock_outpoint(&op.hash, op.index);
                }
            }
        }

        let mut unlock_guard = UnlockMany {
            wallet: self,
            outpoints: Vec::new(),
        };

        let atx = {
            let mut locked = self.outpoints();
            let authored = self.store().view(|dbtx| -> Result<_, AnyError> {
                let mut r = dbtx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let ignore = |op: &OutPoint| locked.contains(&(op.hash, op.index));
                let mut input_source = self.tx_store().make_input_source(
                    &mut r,
                    rng,
                    req.source_account,
                    req.min_conf,
                    tip_height,
                    Some(&ignore),
                )?;
                let mut change_source = P2pkhChangeSource {
                    wallet: self,
                    ctx,
                    account: req.change_account,
                    gap_policy: GapPolicy::Ignore,
                    updates: AddressUpdates::Deferred(&mut change_updates),
                };
                Ok(purse_txauthor::new_unsigned_transaction(
                    mix_outs,
                    relay_fee,
                    &mut input_source,
                    &mut change_source,
                    max_tx_size,
                )?)
            })?;
            for tx_in in &authored.tx.tx_in {
                let op = tx_in.previous_out_point;
                locked.insert((op.hash, op.index));
                unlock_guard.outpoints.push(op);
            }
            authored
        };

        let log = self.wallet_logger();
        if let Some(l) = &log {
            for tx_in in &atx.tx.tx_in {
                l.info(&format!(
                    "Selected input {} ({}) for ticket purchase split transaction",
                    tx_in.previous_out_point,
                    Amount(tx_in.value_in)
                ));
            }
        }

        let mut change = if atx.change_index >= 0 {
            atx.tx.tx_out.get(atx.change_index as usize).cloned()
        } else {
            None
        };
        if let Some(ch) = &change
            && ch.value < smallest_mix_change(relay_fee).0
        {
            change = None;
        }

        let gen_fn = self.make_gen(
            ctx.clone(),
            req.mixed_split_account,
            req.mixed_account_branch,
        );
        let expires = self.dicemix_expiry();
        let mut cj = CoinJoin::new(
            gen_fn,
            change,
            needed_per_ticket.0,
            expires,
            count_usize as u32,
        );
        for (i, tx_in) in atx.tx.tx_in.iter().enumerate() {
            let prev_script = atx.prev_scripts.get(i).map(Vec::as_slice).unwrap_or(&[]);
            self.add_coinjoin_input(
                &mut cj,
                tx_in.previous_out_point,
                tx_in.value_in,
                prev_script,
                0,
            )?;
        }

        self.dicemix(ctx, &mut cj)?;
        change_updates.update_db(self, None)?;

        let split_tx = cj.tx().clone();
        let split_hash = split_tx.tx_hash();
        if let Some(l) = &log {
            l.info(&format!(
                "Completed CoinShuffle++ mix of ticket split transaction {split_hash}"
            ));
        }
        Ok((split_tx, cj.mixed_indices().to_vec()))
    }
}

/// Idempotent duplicate-transaction detection for mixed split re-publishing
/// (Phase 11 OQ4 (a)).
fn is_duplicate_tx_publish_err(err: &AnyError) -> bool {
    if err.is_kind(Kind::Exist) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("-40")
        || msg.contains("already have transaction")
        || msg.contains("already in block chain")
        || msg.contains("duplicate")
}
