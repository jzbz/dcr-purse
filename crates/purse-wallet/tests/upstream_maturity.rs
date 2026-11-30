// Copyright (c) 2018 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Upstream's `TestCoinbaseMatured`, `TestTicketMatured` and
//! `TestTicketExpired` (`wallet/wallet_test.go:21-101` at the parity pin),
//! on the mainnet parameters as upstream runs them, with their tables
//! unchanged; and the same three tests over every network's parameters at
//! each network's boundary, with the `int32` wrap Go's subtraction has.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: heights from small parameters"
)]

use dcroxide_chaincfg::Params;
use purse_wallet::maturity::{
    coinbase_matured, confirmed, confirms, ticket_change_matured, ticket_expired, ticket_matured,
};

fn check(
    name: &str,
    f: fn(&Params, i32, i32) -> bool,
    params: &Params,
    table: &[(i32, i32, bool)],
) {
    for (i, &(tx, tip, want)) in table.iter().enumerate() {
        assert_eq!(f(params, tx, tip), want, "{name}: test {i}: ({tx}, {tip})");
    }
}

/// `TestCoinbaseMatured`.
#[test]
fn coinbase_matured_upstream() {
    let params = dcroxide_chaincfg::mainnet_params();
    let maturity = i32::from(params.coinbase_maturity);
    check(
        "coinbaseMatured",
        coinbase_matured,
        &params,
        &[
            (0, 0, false),
            (0, maturity - 1, false),
            (0, maturity, true),
            (0, maturity + 1, true),
            (1, 0, false),
            (maturity, 0, false),
            (0, -1, false),
            (-1, maturity, false),
            (-1, i32::MAX, false),
        ],
    );
}

/// `TestTicketMatured`.
#[test]
fn ticket_matured_upstream() {
    let params = dcroxide_chaincfg::mainnet_params();
    let maturity = i32::from(params.ticket_maturity);
    check(
        "ticketMatured",
        ticket_matured,
        &params,
        &[
            (0, 0, false),
            (0, maturity - 1, false),
            // dcrd's off-by-one makes this false (QK-0656).
            (0, maturity, false),
            (0, maturity + 1, true),
            (1, 0, false),
            (maturity, 0, false),
            (0, -1, false),
            (-1, maturity, false),
            (-1, i32::MAX, false),
        ],
    );
}

/// `TestTicketExpired`.
#[test]
fn ticket_expired_upstream() {
    let params = dcroxide_chaincfg::mainnet_params();
    let expiry = i32::from(params.ticket_maturity) + params.ticket_expiry.cast_signed();
    check(
        "ticketExpired",
        ticket_expired,
        &params,
        &[
            (0, 0, false),
            (0, expiry - 1, false),
            // The off-by-one carries into the expiry depth.
            (0, expiry, false),
            (0, expiry + 1, true),
            (1, 0, false),
            (expiry, 0, false),
            (0, -1, false),
            (-1, expiry, false),
            (-1, i32::MAX, false),
        ],
    );
}

fn networks() -> [Params; 4] {
    [
        dcroxide_chaincfg::mainnet_params(),
        dcroxide_chaincfg::testnet3_params(),
        dcroxide_chaincfg::simnet_params(),
        dcroxide_chaincfg::regnet_params(),
    ]
}

/// Each test at each network's boundary, around a height far from zero,
/// and the coinbase and ticket change tests one block apart from the
/// ticket tests (QK-0656).
#[test]
fn boundaries_on_every_network() {
    for p in networks() {
        let cbm = i32::from(p.coinbase_maturity);
        let scm = i32::from(p.sstx_change_maturity);
        let tm = i32::from(p.ticket_maturity);
        let te = tm + p.ticket_expiry.cast_signed();
        for h in [0, 1, 1_000, 2_000_000] {
            assert!(!coinbase_matured(&p, h, h + cbm - 2), "{}", p.name);
            assert!(coinbase_matured(&p, h, h + cbm), "{}", p.name);
            assert!(!coinbase_matured(&p, h, h + cbm - 1), "{}", p.name);
            assert!(!ticket_change_matured(&p, h, h + scm - 1), "{}", p.name);
            assert!(ticket_change_matured(&p, h, h + scm), "{}", p.name);
            assert!(!ticket_matured(&p, h, h + tm), "{}", p.name);
            assert!(ticket_matured(&p, h, h + tm + 1), "{}", p.name);
            assert!(!ticket_expired(&p, h, h + te), "{}", p.name);
            assert!(ticket_expired(&p, h, h + te + 1), "{}", p.name);
        }
    }
}

/// Go's `int32` subtraction wraps: a tip far below the transaction's height
/// gives a large positive difference, so the output counts as mature (as
/// QK-0784 records for the store's copy). No caller passes such a tip.
#[test]
fn the_subtraction_wraps_as_go_s() {
    let p = dcroxide_chaincfg::simnet_params();
    // -2147483647 - 2 wraps to 2147483647, and the + 1 to i32::MIN: not
    // mature.
    assert!(!coinbase_matured(&p, 2, i32::MIN + 1));
    // i32::MAX - 0 + 1 wraps to i32::MIN: not mature.
    assert!(!coinbase_matured(&p, 0, i32::MAX));
    // -2147483648 - 2 wraps to 2147483646 > maturity.
    assert!(ticket_matured(&p, 2, i32::MIN));
    assert!(ticket_expired(&p, 2, i32::MIN));
    // confirms wraps too, and an unmined or future height has none.
    assert_eq!(confirms(0, i32::MAX), i32::MIN);
    assert_eq!(confirms(-1, 100), 0);
    assert_eq!(confirms(101, 100), 0);
    assert_eq!(confirms(100, 100), 1);
    assert!(confirmed(0, -1, 100));
    assert!(confirmed(-5, 101, 100));
    assert!(!confirmed(1, -1, 100));
    assert!(confirmed(1, 100, 100));
    assert!(!confirmed(2, 100, 100));
}
