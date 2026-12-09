// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Optional voting, mixing, and logging hooks for [`Syncer`](crate::Syncer)
//! (decided Phase 6 OQ9 (a), Spec 15 §5.2, §5.6, §8.3).

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_mixing::{PoolError, PoolMessage};
use purse_ctx::Ctx;
use purse_dcrd_client::MixMessage;
use purse_errors::AnyError;
use purse_wallet::{VoteBits, Wallet};

/// Source ID attributed to mixing messages relayed by `dcrd`
/// (`mixpool.ZeroSource`, Spec 15 §6).
pub const ZERO_MIX_SOURCE: u64 = 0;

/// Optional voting hook supplied to [`Syncer`](crate::Syncer) before Phase 9
/// lands full wallet voting (decided Phase 6 OQ9 (a)).
pub trait VotingHook: Send + Sync {
    /// Returns whether automatic voting is enabled (`wallet.VotingEnabled`).
    fn voting_enabled(&self) -> bool {
        false
    }

    /// Returns whether manual-ticket mode is enabled (`wallet.ManualTickets`).
    /// When `true`, unmined ticket purchases reported via `relevanttxaccepted`
    /// are ignored.
    fn manual_tickets(&self) -> bool {
        false
    }

    /// Returns the configured vote bits logged at startup when voting is
    /// enabled (`wallet.VoteBits`).
    fn vote_bits(&self) -> VoteBits {
        VoteBits {
            bits: 0,
            extended_bits: Vec::new(),
        }
    }

    /// Handles a `winningtickets` notification (`wallet.VoteOnOwnedTickets`).
    fn vote_on_owned_tickets(
        &self,
        ctx: &Ctx,
        winners: &[Hash],
        block_hash: &Hash,
        height: i32,
    ) -> Result<(), AnyError>;
}

/// Live [`VotingHook`] backed by [`Wallet`] (Phase 9 Slice P5): forwards
/// `voting_enabled`, `manual_tickets`, `vote_bits`, and `vote_on_owned_tickets`
/// directly to the loaded wallet.
pub struct WalletVotingHook {
    wallet: Arc<Wallet>,
}

impl WalletVotingHook {
    /// Creates a voting hook backed by `wallet`.
    #[must_use]
    pub fn new(wallet: Arc<Wallet>) -> Self {
        Self { wallet }
    }
}

impl VotingHook for WalletVotingHook {
    fn voting_enabled(&self) -> bool {
        self.wallet.voting_enabled()
    }

    fn manual_tickets(&self) -> bool {
        self.wallet.manual_tickets()
    }

    fn vote_bits(&self) -> VoteBits {
        self.wallet.vote_bits()
    }

    fn vote_on_owned_tickets(
        &self,
        ctx: &Ctx,
        winners: &[Hash],
        block_hash: &Hash,
        height: i32,
    ) -> Result<(), AnyError> {
        self.wallet
            .vote_on_owned_tickets(ctx, winners, block_hash, height)
    }
}

/// Outcome error from [`MixingHook::accept_mix_message_by_source`],
/// distinguishing Go's `*mixpool.MissingOwnPRError` from other errors
/// (`chain/sync.go:947-963`).
#[derive(Debug)]
pub enum MixAcceptError {
    /// Mirrors `*mixpool.MissingOwnPRError`: triggers `getmixmessage` when the
    /// triggering message is a `MsgMixKeyExchange` with `run == 0`.
    MissingOwnPr {
        /// Hash of the missing pair request message to fetch from `dcrd`.
        missing_pr: Hash,
        /// Underlying error returned if the message is not a run-0 key exchange.
        err: AnyError,
    },
    /// Any other mixpool acceptance error.
    Other(AnyError),
}

impl From<AnyError> for MixAcceptError {
    fn from(err: AnyError) -> Self {
        Self::Other(err)
    }
}

/// Optional mixing hook supplied to [`Syncer`](crate::Syncer) before Phase 11
/// lands `purse-mixclient` and `wallet/mixing.go` (decided Phase 6 OQ9 (a)).
pub trait MixingHook: Send + Sync {
    /// Returns whether mixing is enabled (`wallet.MixingEnabled`).
    fn mixing_enabled(&self) -> bool {
        false
    }

    /// Runs background mixing tasks while the RPC connection is live
    /// (`wallet.Run(walletCtx)`).
    fn run(&self, _ctx: &Ctx) -> Result<(), AnyError> {
        Ok(())
    }

    /// Feeds a `mixmessage` notification (or fetched missing PR) into the
    /// wallet's mixpool (`wallet.AcceptMixMessageBySource`).
    fn accept_mix_message_by_source(
        &self,
        msg: MixMessage,
        source: u64,
    ) -> Result<(), MixAcceptError>;
}

/// Live [`MixingHook`] backed by [`Wallet`] (Phase 11 Slice P3): forwards
/// `mixing_enabled`, `run`, and `accept_mix_message_by_source` (translating
/// `PoolError::MissingOwnPR` to [`MixAcceptError::MissingOwnPr`]) directly to
/// the loaded wallet.
pub struct WalletMixingHook {
    wallet: Arc<Wallet>,
}

impl WalletMixingHook {
    /// Creates a mixing hook backed by `wallet`.
    #[must_use]
    pub fn new(wallet: Arc<Wallet>) -> Self {
        Self { wallet }
    }
}

fn rpc_mix_to_pool(msg: MixMessage) -> PoolMessage {
    match msg {
        MixMessage::PairReq(m) => PoolMessage::PR(m),
        MixMessage::KeyExchange(m) => PoolMessage::KE(m),
        MixMessage::Ciphertexts(m) => PoolMessage::CT(m),
        MixMessage::SlotReserve(m) => PoolMessage::SR(m),
        MixMessage::FactoredPoly(m) => PoolMessage::FP(m),
        MixMessage::DcNet(m) => PoolMessage::DC(m),
        MixMessage::Confirm(m) => PoolMessage::CM(m),
        MixMessage::Secrets(m) => PoolMessage::RS(m),
    }
}

impl MixingHook for WalletMixingHook {
    fn mixing_enabled(&self) -> bool {
        self.wallet.mixing_enabled()
    }

    fn run(&self, ctx: &Ctx) -> Result<(), AnyError> {
        self.wallet.run(ctx)
    }

    fn accept_mix_message_by_source(
        &self,
        msg: MixMessage,
        source: u64,
    ) -> Result<(), MixAcceptError> {
        let pm = rpc_mix_to_pool(msg);
        match self.wallet.accept_mix_message_by_source(&pm, source) {
            Ok(()) => Ok(()),
            Err(PoolError::MissingOwnPR(missing_pr)) => Err(MixAcceptError::MissingOwnPr {
                missing_pr,
                err: AnyError::new(PoolError::MissingOwnPR(missing_pr).to_string()),
            }),
            Err(err) => Err(MixAcceptError::Other(AnyError::new(err.to_string()))),
        }
    }
}

/// Log severity levels for Spec 15 §8.3 `SYNC` log lines.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LogLevel {
    /// `Trace` level (`TSpends in mempool: <n>`).
    Trace,
    /// `Debug` level (`Ignoring mixmessage notification: mixing disabled`).
    Debug,
    /// `Info` level (progress, block connections, reorgs, ready).
    Info,
    /// `Warn` level (2000 missing headers fallback, unmined republish error).
    Warn,
    /// `Error` level (notification handler errors, sync loop stop errors).
    Error,
}

/// Optional structured log sink receiving Spec 15 §8.3 `SYNC` log lines.
pub trait SyncLogger: Send + Sync {
    /// Records one `SYNC` subsystem log line.
    fn log(&self, level: LogLevel, message: &str);
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use dcroxide_chaincfg::testnet3_params;
    use dcroxide_dcrec::secp256k1::PrivateKey;
    use dcroxide_mixing::{SCRIPT_CLASS_P2PKH_V0, sign_message, sort_prs_for_session};
    use dcroxide_wire::{MsgMixKeyExchange, MsgMixPairReq};
    use purse_snacl::{Limits, OsRandom};
    use purse_store::{OpenOptions, Store};
    use purse_wallet::Config;
    use redb::backends::InMemoryBackend;

    use super::*;

    fn test_wallet(mixing_enabled: bool) -> Arc<Wallet> {
        let params = testnet3_params();
        let store: Store = OpenOptions::new()
            .create_on_backend(InMemoryBackend::new(), |_| Ok(()))
            .expect("in-memory store");
        let store = Arc::new(store);
        purse_wallet::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&[0x42; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let cfg = Config {
            mixing_enabled,
            ..Config::default()
        };
        Arc::new(
            Wallet::open(
                store,
                params,
                b"public",
                cfg,
                Box::new(OsRandom),
                Limits::DEFAULT,
            )
            .expect("open"),
        )
    }

    #[test]
    fn wallet_mixing_hook_forwards_flags_and_missing_own_pr() {
        let disabled = WalletMixingHook::new(test_wallet(false));
        assert!(!disabled.mixing_enabled());
        disabled.run(&Ctx::background()).expect("disabled run");

        let enabled = WalletMixingHook::new(test_wallet(true));
        assert!(enabled.mixing_enabled());

        let mut key_bytes = [0u8; 32];
        key_bytes[31] = 7;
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

        match enabled.accept_mix_message_by_source(MixMessage::KeyExchange(Box::new(ke)), 0) {
            Err(MixAcceptError::MissingOwnPr {
                missing_pr: got, ..
            }) => assert_eq!(got, missing_pr),
            other => panic!("expected MissingOwnPr({missing_pr}), got {other:?}"),
        }
    }
}
