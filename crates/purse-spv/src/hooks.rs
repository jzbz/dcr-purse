// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Callback notifications (`spv.Notifications`), mixing hook seam (Phase 10
//! OQ8 (a)), and RPC peer-info projection (Spec 14 §3.7).

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_wire::{BlockHeader, Message, MsgTx};
use purse_errors::AnyError;
use purse_p2p::RemotePeer;

/// Peer connection/disconnection callback `(peer_count, peer_addr)`.
pub type PeerEventCallback = Arc<dyn Fn(i32, &str) + Send + Sync>;

/// Mempool transactions callback.
pub type MempoolTxsCallback = Arc<dyn Fn(&[MsgTx]) + Send + Sync>;

/// Tip-changed callback `(tip_header, reorg_depth, matched_txs)`.
pub type TipChangedCallback = Arc<dyn Fn(&BlockHeader, i32, &[MsgTx]) + Send + Sync>;

/// Optional synchronous callbacks invoked by [`Syncer`](crate::Syncer)
/// matching Go's `spv.Notifications` (`spv/sync.go:110-138`).
#[derive(Clone, Default)]
pub struct Notifications {
    /// Fired when the wallet transitions between synced and unsynced.
    pub synced: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    /// Fired when a new peer completes handshake and joins the active set.
    pub peer_connected: Option<PeerEventCallback>,
    /// Fired when a peer disconnects and is removed from the active set.
    pub peer_disconnected: Option<PeerEventCallback>,
    /// Fired when missing-cfilter backfill begins.
    pub fetch_missing_cfilters_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired per missing-cfilter backfill batch `(start_height, end_height)`.
    pub fetch_missing_cfilters_progress: Option<Arc<dyn Fn(i32, i32) + Send + Sync>>,
    /// Fired when missing-cfilter backfill ends.
    pub fetch_missing_cfilters_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired when initial header sync begins.
    pub fetch_headers_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired per attached header batch `(last_header_height, last_header_time)`.
    pub fetch_headers_progress: Option<Arc<dyn Fn(i32, i64) + Send + Sync>>,
    /// Fired when initial header sync ends.
    pub fetch_headers_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired when active address discovery starts.
    pub discover_addresses_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired when active address discovery finishes.
    pub discover_addresses_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired when initial rescan begins.
    pub rescan_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired per rescan progress update (`rescanned_through` height).
    pub rescan_progress: Option<Arc<dyn Fn(i32) + Send + Sync>>,
    /// Fired when initial rescan ends.
    pub rescan_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired with relevant unmined transactions received from `inv`.
    pub mempool_txs: Option<MempoolTxsCallback>,
    /// Fired on steady-state tip changes `(tip_header, reorg_depth, matched_txs)`.
    pub tip_changed: Option<TipChangedCallback>,
}

/// Error returned by [`SpvMixingHook::accept_mix_message_by_source`],
/// distinguishing Go's `*mixpool.MissingOwnPRError` from other errors
/// (`spv/sync.go:1232-1244`).
#[derive(Debug)]
pub enum SpvMixAcceptError {
    /// Triggers recursive `MixMessages` fetch of `missing_pr` scoped to the
    /// announcing key-exchange's 33-byte identity.
    MissingOwnPr {
        /// Hash of the missing pair-request message.
        missing_pr: Hash,
        /// Underlying error text for logging.
        err: AnyError,
    },
    /// Any other mixpool rejection.
    Other(AnyError),
}

impl From<AnyError> for SpvMixAcceptError {
    fn from(err: AnyError) -> Self {
        Self::Other(err)
    }
}

/// Optional mixing seam supplied to [`Syncer`](crate::Syncer) before Phase 11
/// lands `purse-mixclient` and wallet mixing (Phase 10 OQ8 (a), matching
/// `purse-rpcsync::MixingHook`).
pub trait SpvMixingHook: Send + Sync {
    /// Reports whether mixing is enabled (`wallet.MixingEnabled`).
    fn mixing_enabled(&self) -> bool {
        false
    }

    /// Looks up a mixpool message by hash for `getdata` replies
    /// (`wallet.MixMessage`).
    fn mix_message(&self, hash: &Hash) -> Result<Message, AnyError>;

    /// Accepts a mix message received from peer `source_id`
    /// (`wallet.AcceptMixMessageBySource`).
    fn accept_mix_message_by_source(
        &self,
        msg: &Message,
        source_id: u64,
    ) -> Result<(), SpvMixAcceptError>;
}

/// Connected-peer projection matching Spec 14 §3.7 (`getpeerinfo` in
/// `purse-jsonrpc` and Phase 12 gRPC `GetPeerInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfoSnapshot {
    /// Peer ID truncated to `i32` (`int32(rp.ID())`).
    pub id: i32,
    /// Remote address string (`rp.RemoteAddr().String()`).
    pub addr: String,
    /// Local address string (`rp.LocalAddr().String()`).
    pub addr_local: String,
    /// Zero-padded 8-digit decimal service flags (`%08d`).
    pub services: String,
    /// Negotiated protocol version.
    pub version: u32,
    /// Remote user agent string.
    pub subver: String,
    /// Peer starting height (`int64(rp.InitialHeight())`).
    pub starting_height: i64,
    /// Current dynamic ban score (`int32(rp.BanScore())`).
    pub ban_score: i32,
}

impl PeerInfoSnapshot {
    /// Projects a live [`RemotePeer`] into a [`PeerInfoSnapshot`].
    #[must_use]
    pub fn from_peer(rp: &RemotePeer) -> Self {
        Self {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_possible_wrap,
                reason = "Spec 14 §3.7 truncates u64 peer id to int32(rp.ID())"
            )]
            id: rp.id() as i32,
            addr: rp.remote_addr().to_string(),
            addr_local: rp.local_addr().to_string(),
            services: format!("{:08}", rp.services().0),
            version: rp.pver(),
            subver: rp.ua().to_string(),
            starting_height: i64::from(rp.initial_height()),
            #[allow(
                clippy::cast_possible_wrap,
                reason = "Spec 14 §3.7 casts ban score to int32"
            )]
            ban_score: rp.ban_score() as i32,
        }
    }
}
