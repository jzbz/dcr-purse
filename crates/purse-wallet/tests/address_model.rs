// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generated operation sequences on the address buffers against a model of
//! dcrwallet's arithmetic as the source gives it (`wallet/addresses.go`
//! `nextAddress`, `SyncLastReturnedAddress`, `markUsedAddress`;
//! `wallet/wallet.go` `Open` and `watchHDAddrs`; `wallet/udb`'s
//! `MarkUsedChildIndex` and `MarkReturnedChildIndex`), with the two
//! recorded changes: each issuance persists the last returned child (OQ4
//! (b)) and `SyncLastReturnedAddress` changes memory after its commit
//! (OQ6 (b)). Each sequence mixes allocations under the three policies,
//! failed allocations, used addresses, `watchHDAddrs`, syncs up and down
//! and reopens, at gap limits 0 to 5, and checks every result, the next
//! indexes and the stored counters after each step.
//!
//! `PURSE_WALLET_ADDR_SCRIPTS` sets how many sequences run (default 12);
//! `PURSE_TEST_SEED` moves the seed.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: the model's arithmetic is Go's wrapping arithmetic, written out"
)]

mod support;

use std::sync::Arc;

use purse_errors::{AnyError, Kind, Op};
use purse_snacl::{Limits, OsRandom};
use purse_store::Store;
use purse_testutil::SplitMix64;
use purse_wallet::{Config, Ctx, GapPolicy, ScriptedBackend, Wallet};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store};

const NONE: u32 = u32::MAX;

/// One branch: the buffer's state and the database's counters.
#[derive(Clone, Copy, Debug)]
struct Branch {
    last_used: u32,
    cursor: u32,
    db_used: u32,
    db_returned: u32,
}

impl Branch {
    fn new() -> Branch {
        Branch {
            last_used: NONE,
            cursor: 0,
            db_used: NONE,
            db_returned: NONE,
        }
    }

    fn next(&self) -> u32 {
        self.last_used.wrapping_add(1).wrapping_add(self.cursor)
    }

    /// `MarkReturnedChildIndex`.
    fn mark_returned(&mut self, child: u32) {
        if child > self.db_returned || self.db_returned == NONE {
            self.db_returned = child;
        }
    }

    /// `MarkUsedChildIndex`.
    fn mark_used(&mut self, child: u32) {
        if child.wrapping_add(1) <= self.db_used.wrapping_add(1) {
            return;
        }
        self.db_used = child;
        if self.db_returned.wrapping_add(1) < child.wrapping_add(1) {
            self.db_returned = child;
        }
    }

    /// `nextAddress`: the child issued, or `None` for a Policy error.
    fn issue(&mut self, gap: u32, policy: GapPolicy) -> Option<u32> {
        if self.cursor >= gap {
            match policy {
                GapPolicy::Error => return None,
                GapPolicy::Ignore if gap == 0 => return None,
                GapPolicy::Ignore => {}
                GapPolicy::Wrap => self.cursor = 0,
            }
        }
        let child = self.next();
        self.mark_returned(child);
        self.cursor += 1;
        Some(child)
    }

    /// `watchHDAddrs`' buffer update.
    fn watch(&mut self) {
        if self.db_used.wrapping_add(1) > self.last_used.wrapping_add(1) {
            self.cursor = self
                .cursor
                .wrapping_add(self.last_used.wrapping_sub(self.db_used));
            if self.cursor > u32::MAX >> 1 {
                self.cursor = 0;
            }
            self.last_used = self.db_used;
        }
    }

    /// `SyncLastReturnedAddress`.
    fn sync(&mut self, child: u32) {
        self.mark_returned(child);
        if self.last_used != NONE && child > self.last_used {
            self.cursor = child - self.last_used;
        }
    }

    /// `Open`.
    fn reopen(&mut self) {
        self.last_used = self.db_used;
        self.cursor = self.db_returned.wrapping_sub(self.db_used);
    }
}

fn open(store: &Arc<Store>, gap: u32) -> Wallet {
    Wallet::open(
        Arc::clone(store),
        dcroxide_chaincfg::simnet_params(),
        PUB_PASS,
        Config {
            gap_limit: gap,
            ..basic_config()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open")
}

fn check(w: &Wallet, model: &[Branch; 2], what: &str) {
    let (e, i) = w.bip0044_branch_next_indexes(0).expect("next indexes");
    assert_eq!(
        (e, i),
        (model[0].next(), model[1].next()),
        "{what}: next indexes"
    );
    let tx = w.store().read().expect("read");
    let p = w
        .manager()
        .account_properties(&mut &tx, 0)
        .expect("properties");
    assert_eq!(
        (
            p.last_used_external_index,
            p.last_returned_external_index,
            p.last_used_internal_index,
            p.last_returned_internal_index
        ),
        (
            model[0].db_used,
            model[0].db_returned,
            model[1].db_used,
            model[1].db_returned
        ),
        "{what}: stored counters"
    );
}

#[test]
fn generated_sequences_match_the_model() {
    let count: u64 = std::env::var("PURSE_WALLET_ADDR_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let mut rng = SplitMix64::from_env("purse-wallet-address-model");
    let ctx = Ctx::background();
    let mut tally = [0usize; 8];
    for script in 0..count {
        let gap = u32::try_from(rng.below(6)).unwrap();
        let store = memory_store();
        purse_wallet::create(
            &store,
            &dcroxide_chaincfg::simnet_params(),
            PUB_PASS,
            PRIV_PASS,
            None,
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let store = Arc::new(store);
        let mut w = open(&store, gap);
        let mut model = [Branch::new(), Branch::new()];
        let ops = 30 + rng.below(30);
        for step in 0..ops {
            let what = format!("script {script} (gap {gap}) step {step}");
            let branch = usize::try_from(rng.below(2)).unwrap();
            let b = u32::try_from(branch).unwrap();
            let op = rng.below(8);
            tally[usize::try_from(op).unwrap()] += 1;
            match op {
                0..=3 => {
                    let policy = match rng.below(3) {
                        0 => GapPolicy::Error,
                        1 => GapPolicy::Ignore,
                        _ => GapPolicy::Wrap,
                    };
                    let got = if branch == 0 {
                        w.new_external_address(&ctx, 0, policy)
                    } else {
                        w.new_internal_address(&ctx, 0, policy)
                    };
                    match (model[branch].issue(gap, policy), got) {
                        (Some(child), Ok(a)) => assert_eq!(a.path(), (0, b, child), "{what}"),
                        (None, Err(e)) => assert!(e.is_kind(Kind::Policy), "{what}: {e}"),
                        (want, got) => panic!("{what}: {policy:?}: model {want:?}, wallet {got:?}"),
                    }
                }
                4 => {
                    // A payment seen to a child near the issued ones.
                    let child = u32::try_from(rng.below(u64::from(gap) + 8)).unwrap();
                    let addr = w.address_at_idx(0, b, child).expect("address");
                    w.store()
                        .update(|tx| -> Result<(), AnyError> {
                            w.manager().sync_account_to_addr_index(tx, 0, child, b)?;
                            let ma = w.manager().address(tx, addr.address())?;
                            w.mark_used_address(&Op::new("model"), tx, &ma)
                        })
                        .expect("mark used");
                    model[branch].mark_used(child);
                }
                // With a gap limit of 0 Go's watch range on a branch with
                // no returned child wraps to 2^31 children (QK-0800):
                // `watch_hd_addrs_with_gap_limit_zero` in tests/addresses.rs
                // pins its start without deriving it all.
                5 if gap > 0 => {
                    w.watch_hd_addrs(&ctx, true, &ScriptedBackend::default())
                        .expect("watch");
                    model[0].watch();
                    model[1].watch();
                }
                6 => {
                    // Up or down, around the issued children.
                    let child = u32::try_from(rng.below(u64::from(gap) + 12)).unwrap();
                    w.sync_last_returned_address(&ctx, 0, b, child)
                        .expect("sync");
                    model[branch].sync(child);
                }
                5 => {}
                _ => {
                    drop(w);
                    w = open(&store, gap);
                    model[0].reopen();
                    model[1].reopen();
                }
            }
            check(&w, &model, &what);
        }
    }
    // Every kind of step was drawn.
    assert!(
        count < 4 || tally.iter().all(|&n| n > 0),
        "steps by kind: {tally:?}"
    );
}
