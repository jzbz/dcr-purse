// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The confirmation and maturity tests of dcrwallet's `wallet` package
//! (`wallet/wallet.go:4402-4447`).
//!
//! Go computes every one in `int32` arithmetic, which wraps; so do these,
//! with wrapping operations. The transaction store has its own copies of
//! the first four (`wallet/udb/txmined.go:2931-2967`, `purse-udb`'s
//! `txstore`), as Go's package has; these are the wallet package's, which
//! the selection wrappers use ([`Wallet::find_eligible_outputs`]).
//!
//! The ticket tests count one block more than the coinbase tests do
//! (QK-0656): Go mirrors an off-by-one of dcrd's in the ticket maturity,
//! and carries it into the expiry depth.
//!
//! [`Wallet::find_eligible_outputs`]: crate::Wallet::find_eligible_outputs

use dcroxide_chaincfg::Params;

/// Go's `confirms` (`wallet/wallet.go:4411-4418`): the confirmations of a
/// transaction mined at `tx_height` (-1 for an unmined one) in a chain at
/// `cur_height`: 0 when unmined or above the tip, else
/// `cur_height - tx_height + 1`, wrapping as Go's `int32` does.
pub fn confirms(tx_height: i32, cur_height: i32) -> i32 {
    if tx_height == -1 || tx_height > cur_height {
        0
    } else {
        cur_height.wrapping_sub(tx_height).wrapping_add(1)
    }
}

/// Go's `confirmed` (`wallet/wallet.go:4404-4406`): whether a transaction
/// at `tx_height` has `min_conf` confirmations at `cur_height`. A
/// `min_conf` of 0 or below is met by every transaction.
pub fn confirmed(min_conf: i32, tx_height: i32, cur_height: i32) -> bool {
    confirms(tx_height, cur_height) >= min_conf
}

/// `tx_height >= 0 && cur_height - tx_height + 1 > maturity`, in `int32`.
fn matured_after(maturity: i32, tx_height: i32, cur_height: i32) -> bool {
    tx_height >= 0 && cur_height.wrapping_sub(tx_height).wrapping_add(1) > maturity
}

/// `tx_height >= 0 && cur_height - tx_height > depth`, in `int32`.
fn deeper_than(depth: i32, tx_height: i32, cur_height: i32) -> bool {
    tx_height >= 0 && cur_height.wrapping_sub(tx_height) > depth
}

/// Go's `coinbaseMatured` (`wallet/wallet.go:4422-4424`): whether an
/// output mined at `tx_height` has passed `CoinbaseMaturity` at
/// `cur_height` (coinbase, vote, revocation and treasury outputs).
pub fn coinbase_matured(params: &Params, tx_height: i32, cur_height: i32) -> bool {
    matured_after(i32::from(params.coinbase_maturity), tx_height, cur_height)
}

/// Go's `ticketChangeMatured` (`wallet/wallet.go:4429-4431`): whether a
/// ticket's change mined at `tx_height` has passed `SStxChangeMaturity`
/// at `cur_height`.
pub fn ticket_change_matured(params: &Params, tx_height: i32, cur_height: i32) -> bool {
    matured_after(
        i32::from(params.sstx_change_maturity),
        tx_height,
        cur_height,
    )
}

/// Go's `ticketMatured` (`wallet/wallet.go:4435-4440`): whether a ticket
/// mined at `tx_height` has matured at `cur_height`, one block later than
/// `TicketMaturity` would say (QK-0656).
pub fn ticket_matured(params: &Params, tx_height: i32, cur_height: i32) -> bool {
    deeper_than(i32::from(params.ticket_maturity), tx_height, cur_height)
}

/// Go's `ticketExpired` (`wallet/wallet.go:4444-4447`): whether a ticket
/// mined at `tx_height` has expired at `cur_height`. The depth is
/// `int32(TicketMaturity) + int32(TicketExpiry)`, the expiry narrowed
/// from its `uint32` and the sum wrapping as in Go.
pub fn ticket_expired(params: &Params, tx_height: i32, cur_height: i32) -> bool {
    let depth = i32::from(params.ticket_maturity).wrapping_add(params.ticket_expiry.cast_signed());
    deeper_than(depth, tx_height, cur_height)
}
