// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet session's individual split transaction of the Rust runner
//! (ADR-0002, addendum "The wallet's individual split transactions"), over
//! `purse-wallet`'s `individual_split_with` and `needed_per_ticket`, with
//! Go's arguments and result shape
//! (`tools/oracle/cmd/oprunner/ops_wallet_split.go`, which calls the
//! private `individualSplit` through the wallet copy's test helper,
//! OQ9 (a)).
//!
//! The operation takes the optional `rand` key: the runner's shared stream
//! restarts under it right before the call, as Go's injected stream does,
//! and the call draws from that one stream (only the store's input source
//! draws), every byte added to `drawn`. `wallet.individual_split` is in
//! `RANDOM_OPS` (`compare.rs`): its record and `drawn` are compared
//! exactly. The record path's received time is the injected clock.
//!
//! A signed split records through Go's `recordAuthoredTx`, which notifies
//! the unmined transaction at the end of `processTransactionRecord`
//! (`wallet/chainntfns.go:658-664`): the runner holds a successful signed
//! split to exactly that one notification, and an unsigned one
//! (`dont_sign_tx`, nothing recorded, QK-0272) to none. A breach is a
//! runner fault.

use dcroxide_wire::MsgTx;
use purse_dcrutil::Amount;
use purse_testutil::hex;
use purse_testutil::serde_json::json;
use purse_wallet::{Ctx, PurchaseTicketsRequest, needed_per_ticket};

use super::sendops::{Mark, Notified, hash_str};
use super::{Args, OpResult, Runner, fault, source};

/// This module's operations.
pub const SPLIT_OPS: &[&str] = &["wallet.individual_split"];

/// Whether `name` is one of this module's operations.
pub fn handles(name: &str) -> bool {
    SPLIT_OPS.contains(&name)
}

impl Runner {
    /// `wallet.individual_split`, Go's `walletIndividualSplit`.
    fn individual_split_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        a.check(&[
            "count",
            "source_account",
            "change_account",
            "minconf",
            "dont_sign_tx",
            "needed",
            "ticket_price",
            "rand",
            "label",
        ])?;
        let count = a.i64("count")?;
        let source_account = a.u32("source_account")?;
        let change_account = if a.has("change_account") {
            a.u32("change_account")?
        } else {
            source_account
        };
        let min_conf = i32::try_from(a.i64("minconf")?)
            .map_err(|_| fault(format!("{}: minconf must be an int32", a.op)))?;
        let dont_sign_tx = if a.has("dont_sign_tx") {
            a.value("dont_sign_tx")?
                .as_bool()
                .ok_or_else(|| fault(format!("{}: dont_sign_tx must be a boolean", a.op)))?
        } else {
            false
        };
        if a.has("needed") == a.has("ticket_price") {
            return Err(fault(format!(
                "{}: needs exactly one of needed, ticket_price",
                a.op
            )));
        }
        let needed = if a.has("needed") {
            Amount(a.i64("needed")?)
        } else {
            // Go's helper `NeededPerTicket`: purchaseTickets' statements
            // at the wallet's relay fee.
            needed_per_ticket(Amount(a.i64("ticket_price")?), self.wallet().relay_fee())
        };
        let label = self.opt_label(a)?;
        if a.has("rand") {
            a.hex("rand")?;
        }
        let req = PurchaseTicketsRequest {
            count,
            source_account,
            change_account,
            min_conf,
            dont_sign_tx,
            ..PurchaseTicketsRequest::default()
        };
        let mark = Mark::new(self.session_backend(a.op)?);
        self.restart_stream(a)?;
        let mut rng = source(&self.rng, &self.drawn);
        let r = self.wallet().individual_split_with(
            &Ctx::background(),
            &req,
            needed,
            &mut *rng,
            self.clock,
        );
        let (tx, out_indexes): (MsgTx, Vec<usize>) = match r {
            Ok(v) => v,
            Err(err) => {
                self.check_notifications(a.op, None)?;
                // Go's lastPublished: the transaction handed to the
                // publish, labelled all the same.
                let handed = mark.calls().pop().and_then(|txs| txs.into_iter().next());
                if let (false, Some(tx)) = (label.is_empty(), handed)
                    && let Err(lerr) = self.label_tx(label, tx)
                {
                    return Ok(Err(lerr));
                }
                return Ok(Err(err));
            }
        };
        let hash = tx.tx_hash();
        let want = if dont_sign_tx {
            Notified::Nothing
        } else {
            Notified::Unmined(hash)
        };
        self.check_notifications(a.op, Some(want))?;
        let (published, loads) = mark.record();
        let v = json!({
            "tx": hex(&tx.serialize()),
            "hash": hash_str(&hash),
            "outindexes": out_indexes,
            "needed": needed.0,
            "published": published,
            "loads": loads,
        });
        if let Err(err) = self.label_tx(label, tx) {
            return Ok(Err(err));
        }
        Ok(Ok(v))
    }

    /// Runs one operation of this module.
    pub(super) fn split_op(&mut self, a: &Args<'_>) -> Result<OpResult, String> {
        match a.op {
            "wallet.individual_split" => self.individual_split_op(a),
            other => Err(fault(format!("{other} is not a split operation"))),
        }
    }
}
