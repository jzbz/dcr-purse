// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Callback notifications (`spv.Notifications`), mixing hook seam (Phase 10
//! OQ8 (a)), and RPC peer-info projection (Spec 14 §3.7).

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_mixing::PoolError;
use dcroxide_wire::{BlockHeader, Message, MsgTx};
use purse_errors::{AnyError, Kind, e};
use purse_p2p::RemotePeer;
use purse_wallet::{Wallet, pool_message_to_wire, wire_to_pool_message};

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

/// Live [`SpvMixingHook`] backed by [`Wallet`] (Phase 11 Slice P3): forwards
/// `mixing_enabled`, `mix_message`, and `accept_mix_message_by_source`
/// (translating `PoolError::MissingOwnPR` to [`SpvMixAcceptError::MissingOwnPr`])
/// directly to the loaded wallet's mixpool.
pub struct WalletSpvMixingHook {
    wallet: Arc<Wallet>,
}

impl WalletSpvMixingHook {
    /// Creates an SPV mixing hook backed by `wallet`.
    #[must_use]
    pub fn new(wallet: Arc<Wallet>) -> Self {
        Self { wallet }
    }
}

impl SpvMixingHook for WalletSpvMixingHook {
    fn mixing_enabled(&self) -> bool {
        self.wallet.mixing_enabled()
    }

    fn mix_message(&self, hash: &Hash) -> Result<Message, AnyError> {
        self.wallet
            .mix_message(hash)
            .map(pool_message_to_wire)
            .map_err(|err| match err {
                PoolError::MessageNotFound => e!(Kind::NotExist, err.to_string()).into(),
                other => AnyError::new(other.to_string()),
            })
    }

    fn accept_mix_message_by_source(
        &self,
        msg: &Message,
        source_id: u64,
    ) -> Result<(), SpvMixAcceptError> {
        let Some(pm) = wire_to_pool_message(msg) else {
            return Err(SpvMixAcceptError::Other(
                e!(Kind::Invalid, "not a mixing message").into(),
            ));
        };
        match self.wallet.accept_mix_message_by_source(&pm, source_id) {
            Ok(()) => Ok(()),
            Err(PoolError::MissingOwnPR(missing_pr)) => Err(SpvMixAcceptError::MissingOwnPr {
                missing_pr,
                err: AnyError::new(PoolError::MissingOwnPR(missing_pr).to_string()),
            }),
            Err(err) => Err(SpvMixAcceptError::Other(AnyError::new(err.to_string()))),
        }
    }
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

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use dcroxide_chaincfg::testnet3_params;
    use dcroxide_dcrec::secp256k1::PrivateKey;
    use dcroxide_mixing::{SCRIPT_CLASS_P2PKH_V0, sign_message, sort_prs_for_session};
    use dcroxide_wire::{MsgMixKeyExchange, MsgMixPairReq, MsgPing};
    use purse_snacl::{Limits, OsRandom};
    use purse_store::{OpenOptions, Store};
    use purse_wallet::Config;

    use super::*;

    fn test_wallet(mixing_enabled: bool) -> (tempfile::TempDir, Arc<Wallet>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wallet.db");
        let params = testnet3_params();
        let store: Store = OpenOptions::new().create(&path).expect("store");
        let store = Arc::new(store);
        purse_wallet::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&[0x43; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let cfg = Config {
            mixing_enabled,
            ..Config::default()
        };
        let w = Arc::new(
            Wallet::open(
                store,
                params,
                b"public",
                cfg,
                Box::new(OsRandom),
                Limits::DEFAULT,
            )
            .expect("open"),
        );
        (dir, w)
    }

    #[test]
    fn wallet_spv_mixing_hook_forwards_lookup_and_missing_own_pr() {
        let (_d0, w_off) = test_wallet(false);
        let disabled = WalletSpvMixingHook::new(w_off);
        assert!(!disabled.mixing_enabled());

        let (_d1, w_on) = test_wallet(true);
        let enabled = WalletSpvMixingHook::new(w_on);
        assert!(enabled.mixing_enabled());

        // Missing hash translates PoolError::MessageNotFound -> Kind::NotExist.
        let err = enabled
            .mix_message(&Hash([0x99; 32]))
            .expect_err("missing mix message");
        assert!(
            err.is_kind(Kind::NotExist),
            "expected NotExist, got {err:?}"
        );

        // Non-mixing wire message rejected with Other.
        match enabled.accept_mix_message_by_source(&Message::Ping(MsgPing { nonce: 1 }), 7) {
            Err(SpvMixAcceptError::Other(err)) => assert!(err.is_kind(Kind::Invalid)),
            other => panic!("expected Other(Invalid), got {other:?}"),
        }

        // Run-0 KE referencing an unknown PR translates PoolError::MissingOwnPR.
        let mut key_bytes = [0u8; 32];
        key_bytes[31] = 9;
        let priv_key = PrivateKey::from_bytes(&key_bytes).expect("priv key");
        let id = priv_key.public_key().serialize_compressed();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let epoch = (now_secs / 180) * 180;

        let mut dummy_pr = MsgMixPairReq {
            signature: [0u8; 64],
            identity: id,
            expiry: 100,
            mix_amount: 1 << 20,
            script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
            tx_version: 1,
            lock_time: 0,
            message_count: 1,
            input_value: 1 << 22,
            utxos: Vec::new(),
            change: None,
            flags: 0,
            pairing_flags: 0,
        };
        sign_message(&mut dummy_pr, &priv_key).expect("sign dummy PR");
        let missing_pr = dummy_pr.mix_hash().expect("pr hash");
        let sid = sort_prs_for_session(std::slice::from_mut(&mut dummy_pr), epoch);

        let mut ke = MsgMixKeyExchange {
            signature: [0u8; 64],
            identity: id,
            session_id: sid,
            epoch,
            run: 0,
            pos: 0,
            ecdh: [0u8; 33],
            pqpk: [0u8; 1218],
            commitment: [0u8; 32],
            seen_prs: vec![missing_pr],
        };
        sign_message(&mut ke, &priv_key).expect("sign KE");

        match enabled.accept_mix_message_by_source(&Message::MixKeyExchange(Box::new(ke)), 7) {
            Err(SpvMixAcceptError::MissingOwnPr {
                missing_pr: got, ..
            }) => assert_eq!(got, missing_pr),
            other => panic!("expected MissingOwnPr({missing_pr}), got {other:?}"),
        }
    }
}
