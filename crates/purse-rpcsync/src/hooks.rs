// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Optional voting, mixing, and logging hooks for [`Syncer`](crate::Syncer)
//! (decided Phase 6 OQ9 (a), Spec 15 §5.2, §5.6, §8.3).

use dcroxide_chainhash::Hash;
use purse_ctx::Ctx;
use purse_dcrd_client::MixMessage;
use purse_errors::AnyError;
use purse_wallet::VoteBits;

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
