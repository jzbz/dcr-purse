// Copyright (c) 2017-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! dcrwallet's `wallet/network.go`: the [`NetworkBackend`] trait through
//! which the wallet reaches the Decred network, the offline backend, and
//! the optional deployments querier (`deployments.Querier`).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    MsgBlock, MsgMixCiphertexts, MsgMixConfirm, MsgMixDCNet, MsgMixFactoredPoly, MsgMixKeyExchange,
    MsgMixPairReq, MsgMixSecrets, MsgMixSlotReserve, MsgTx, OutPoint,
};
use purse_dcrutil::Amount;
use purse_errors::AnyError;

use crate::ctx::{Cancel, Ctx};

/// Go's `FilterProof`: a block's version 2 committed filter with its
/// header-commitment inclusion proof, one per hash a
/// [`NetworkBackend::cfilters_v2`] call asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterProof {
    /// The filter.
    pub filter: FilterV2,
    /// The index of the filter's leaf in the header commitment tree.
    pub proof_index: u32,
    /// The inclusion proof.
    pub proof: Vec<Hash>,
}

/// A mixing message (Go's `mixing.Message`, an interface the eight
/// `wire.MsgMix*` types implement), as
/// [`NetworkBackend::publish_mix_messages`] takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixMessage {
    /// `wire.MsgMixPairReq`.
    PairReq(MsgMixPairReq),
    /// `wire.MsgMixKeyExchange`.
    KeyExchange(Box<MsgMixKeyExchange>),
    /// `wire.MsgMixCiphertexts`.
    Ciphertexts(MsgMixCiphertexts),
    /// `wire.MsgMixSlotReserve`.
    SlotReserve(MsgMixSlotReserve),
    /// `wire.MsgMixFactoredPoly`.
    FactoredPoly(MsgMixFactoredPoly),
    /// `wire.MsgMixDCNet`.
    DcNet(MsgMixDCNet),
    /// `wire.MsgMixConfirm`.
    Confirm(MsgMixConfirm),
    /// `wire.MsgMixSecrets`.
    Secrets(MsgMixSecrets),
}

/// The callback [`NetworkBackend::rescan`] hands each block's matching
/// transactions to (Go's `save func(block *chainhash.Hash, txs
/// []*wire.MsgTx) error`).
pub type RescanSave<'a> = dyn FnMut(&Hash, &[MsgTx]) -> Result<(), AnyError> + 'a;

/// Go's `NetworkBackend` (`wallet/network.go:35-56`): the wallet's access
/// to the Decred network. Some wallet operations need a backend and fail
/// with kind `NoPeers` while none is set
/// ([`Wallet::network_backend`](crate::Wallet::network_backend)).
///
/// The nine methods are Go's, in Go's order, each taking the caller's
/// [`Ctx`] (ADR-0008). They are synchronous: an implementation blocks the
/// calling thread until it has an answer or the context is cancelled.
/// Arguments are borrowed for the call only, as Go's wallet reuses the
/// slices it passes to `LoadTxFilter` once the call returns (spec 06
/// §3.5).
///
/// Go's wallet finds a deployments querier by asserting the backend's
/// type (`n.(deployments.Querier)`, `wallet/wallet.go:1636`); here a
/// backend that is one says so through
/// [`deployments_querier`](NetworkBackend::deployments_querier), whose
/// default answers that it is not.
pub trait NetworkBackend: Send + Sync {
    /// Go's `Blocks`: the full blocks of `block_hashes`.
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError>;

    /// Go's `CFiltersV2`: the version 2 committed filters of
    /// `block_hashes` with their inclusion proofs, one per hash, in order.
    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError>;

    /// Go's `PublishTransactions`: broadcasts `txs`.
    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError>;

    /// Go's `PublishMixMessages`: broadcasts mixing messages.
    fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError>;

    /// Go's `LoadTxFilter`: adds `addrs` and `outpoints` to the
    /// transaction filter, clearing it first when `reload` is true.
    fn load_tx_filter(
        &self,
        ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError>;

    /// Go's `Rescan`: scans `blocks` for filter matches, handing each
    /// block's matching transactions to `save`.
    fn rescan(&self, ctx: &Ctx, blocks: &[Hash], save: &mut RescanSave<'_>)
    -> Result<(), AnyError>;

    /// Rescans `blocks`, invoking `on_subrange_done(end_idx_exclusive)` as
    /// contiguous prefixes `blocks[..end_idx_exclusive]` complete so backends
    /// with large [`Self::max_blocks_per_rescan`] windows (e.g. SPV's 3-stage
    /// `R6`/`R7` pipeline) can keep wide multi-chunk overlap while still
    /// advancing the wallet's processed marker and emitting 2,000-block
    /// progress notifications incrementally.
    fn rescan_with_progress(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
        on_subrange_done: &mut dyn FnMut(usize) -> Result<(), AnyError>,
    ) -> Result<(), AnyError> {
        self.rescan(ctx, blocks, save)?;
        if !blocks.is_empty() {
            on_subrange_done(blocks.len())?;
        }
        Ok(())
    }

    /// Preferred maximum number of main-chain block hashes per [`Self::rescan`]
    /// / [`Self::rescan_with_progress`] call. Defaults to 2,000 (matching
    /// `dcrd`'s RPC `rescan` cap); SPV backends raise this so ADR-0014
    /// `R6`/`R7` overlap filter scanning with multi-peer block fetching across
    /// wider ranges.
    fn max_blocks_per_rescan(&self) -> usize {
        2000
    }

    /// Go's `StakeDifficulty`: the next ticket price as the network
    /// reports it. Over the wire protocol this always fails (spec 06
    /// §3.5).
    fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError>;

    /// Go's `Synced`: whether the backend considers the wallet synced, and
    /// the height it is syncing to (the tip height when synced).
    fn synced(&self, ctx: &Ctx) -> (bool, i32);

    /// Go's `WrapContext`: a context derived from `ctx` that is also
    /// cancelled when the backend disconnects, with its cancel handle.
    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel);

    /// The backend as a deployments querier, when it is one (Go's type
    /// assertion to `deployments.Querier`). `None` by default.
    fn deployments_querier(&self) -> Option<&dyn DeploymentsQuerier> {
        None
    }

    /// The backend as a trusted exists-address-index querier, when it is one
    /// (Go's type assertion to `usedAddressesQuerier`, `wallet/discovery.go:29`).
    /// `None` by default (SPV / cfilter discovery).
    fn used_addresses_querier(&self) -> Option<&dyn UsedAddressesQuerier> {
        None
    }
}

/// Go's `usedAddressesQuerier` (`wallet/discovery.go:29-31`): a trusted
/// network backend (such as dcrd RPC) that answers which addresses have been
/// used on the chain via the exists-address index.
pub trait UsedAddressesQuerier: Send + Sync {
    /// Go's `UsedAddresses(ctx, addrs) (bitset.Bytes, error)`: returns a
    /// boolean per address in `addrs` indicating whether it has been seen on
    /// the chain.
    fn used_addresses(&self, ctx: &Ctx, addrs: &[Address]) -> Result<Vec<bool>, AnyError>;
}

/// dcrd's `AgendaInfo` (`rpc/jsonrpc/types`), as a deployments querier
/// reports each agenda.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgendaInfo {
    /// The deployment status (`status`).
    pub status: String,
    /// The height the status was entered at (`since`).
    pub since: i64,
    /// The start time (`starttime`).
    pub start_time: u64,
    /// The expiry time (`expiretime`).
    pub expire_time: u64,
}

/// dcrwallet's `deployments.Querier` (`deployments/deployments.go:82-86`):
/// a backend that can be trusted to report agenda deployments (the RPC
/// syncer; an SPV backend is not one).
pub trait DeploymentsQuerier: Send + Sync {
    /// Go's `Deployments`: every agenda by id, with its status. Go returns
    /// a map; the ids are sorted here.
    fn deployments(&self, ctx: &Ctx) -> Result<BTreeMap<String, AgendaInfo>, AnyError>;
}

/// Go's `errOfflineNetworkBackend`, the error of every failing
/// [`OfflineNetworkBackend`] call: the bare text `operation not supported
/// in offline mode`. A sentinel: compare with [`AnyError::is`].
pub static ERR_OFFLINE_NETWORK_BACKEND: LazyLock<AnyError> =
    LazyLock::new(|| AnyError::new("operation not supported in offline mode"));

fn offline() -> AnyError {
    ERR_OFFLINE_NETWORK_BACKEND.clone()
}

/// Go's `OfflineNetworkBackend` (`wallet/network.go:94-140`): a backend
/// for wallets that only do local work. Every call fails with
/// [`ERR_OFFLINE_NETWORK_BACKEND`] but `synced`, which answers `(true,
/// 0)`, and `wrap_context`, which returns the caller's context and a
/// cancel handle that cancels nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct OfflineNetworkBackend;

impl NetworkBackend for OfflineNetworkBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Err(offline())
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        Err(offline())
    }

    fn publish_transactions(&self, _ctx: &Ctx, _txs: &[MsgTx]) -> Result<(), AnyError> {
        Err(offline())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Err(offline())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Err(offline())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Err(offline())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Err(offline())
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 0)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        (ctx.clone(), Cancel::noop())
    }
}
