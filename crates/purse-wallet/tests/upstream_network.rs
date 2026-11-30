// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! dcrwallet's `mockNetwork` (`wallet/network_test.go:22-40`), ported: a
//! [`NetworkBackend`] whose every method returns zero values without
//! error, which upstream's tests embed in a struct of their own to
//! override the methods a test needs (`discovery_test.go`,
//! `addresses_test.go`). Go's embedding becomes a wrapper that delegates
//! each method it does not override to the inner `MockNetwork`.
//!
//! The tests check the mock's answers, the wrapper's dispatch, and that
//! either is the backend the wallet hands out once set.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind};
use purse_wallet::{Cancel, Ctx, FilterProof, MixMessage, NetworkBackend, RescanSave};
use support::simnet_wallet;

/// Upstream's `mockNetwork`: every method returns zero values without
/// error.
#[derive(Clone, Copy, Debug, Default)]
struct MockNetwork;

impl NetworkBackend for MockNetwork {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }
    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        Ok(Vec::new())
    }
    fn publish_transactions(&self, _ctx: &Ctx, _txs: &[MsgTx]) -> Result<(), AnyError> {
        Ok(())
    }
    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }
    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }
    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Ok(())
    }
    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(0))
    }
    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (false, 0)
    }
    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        (ctx.clone(), Cancel::noop())
    }
}

/// A backend in the shape upstream's tests write: `mockNetwork` embedded,
/// `LoadTxFilter` overridden to record the addresses it is given.
#[derive(Default)]
struct FilterRecorder {
    inner: MockNetwork,
    loaded: Mutex<Vec<String>>,
    publishes: AtomicUsize,
}

impl NetworkBackend for FilterRecorder {
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        self.inner.blocks(ctx, block_hashes)
    }
    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        self.inner.cfilters_v2(ctx, block_hashes)
    }
    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.publishes.fetch_add(1, Ordering::SeqCst);
        self.inner.publish_transactions(ctx, txs)
    }
    fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError> {
        self.inner.publish_mix_messages(ctx, msgs)
    }
    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        self.loaded
            .lock()
            .unwrap()
            .extend(addrs.iter().map(Address::encode));
        Ok(())
    }
    fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        self.inner.rescan(ctx, blocks, save)
    }
    fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError> {
        self.inner.stake_difficulty(ctx)
    }
    fn synced(&self, ctx: &Ctx) -> (bool, i32) {
        self.inner.synced(ctx)
    }
    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        self.inner.wrap_context(ctx)
    }
}

#[test]
fn mock_network_returns_zero_values_without_error() {
    let ctx = Ctx::background();
    let n = MockNetwork;
    let hashes = [Hash([1; 32])];
    assert!(n.blocks(&ctx, &hashes).unwrap().is_empty());
    assert!(n.cfilters_v2(&ctx, &hashes).unwrap().is_empty());
    n.publish_transactions(&ctx, &[MsgTx::default()]).unwrap();
    n.publish_mix_messages(&ctx, &[]).unwrap();
    n.load_tx_filter(&ctx, true, &[], &[]).unwrap();
    let mut saved = 0;
    n.rescan(&ctx, &[Hash([2; 32])], &mut |_, _| {
        saved += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(saved, 0);
    assert_eq!(n.stake_difficulty(&ctx).unwrap(), Amount(0));
    assert_eq!(n.synced(&ctx), (false, 0));
    assert!(n.deployments_querier().is_none());
    // WrapContext hands back the caller's context.
    let (parent, cancel) = Ctx::background().with_cancel();
    let (wrapped, wrap_cancel) = n.wrap_context(&parent);
    wrap_cancel.cancel();
    assert!(!parent.is_done());
    cancel.cancel();
    assert!(wrapped.is_done());
}

#[test]
fn embedded_mock_dispatches_overrides_and_delegates_the_rest() {
    let w = simnet_wallet();
    let recorder = Arc::new(FilterRecorder::default());
    w.set_network_backend(Some(recorder.clone()));
    let n = w.network_backend().expect("backend set");
    let ctx = Ctx::background();

    let params = dcroxide_chaincfg::simnet_params();
    let addr = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[9; 20], &params).unwrap();
    n.load_tx_filter(&ctx, false, std::slice::from_ref(&addr), &[])
        .unwrap();
    n.publish_transactions(&ctx, &[MsgTx::default()]).unwrap();
    assert_eq!(*recorder.loaded.lock().unwrap(), vec![addr.encode()]);
    assert_eq!(recorder.publishes.load(Ordering::SeqCst), 1);
    // Delegated to the embedded mock.
    assert_eq!(n.synced(&ctx), (false, 0));
    assert_eq!(n.stake_difficulty(&ctx).unwrap(), Amount(0));

    // Cleared, as a syncer clears it when it stops.
    w.set_network_backend(None);
    let err = w.network_backend().err().expect("no backend");
    assert!(err.is_kind(Kind::NoPeers));
}
