// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Typed `dcrd` JSON-RPC client, custom wire codecs, and notification decoders
//! ported from dcrwallet's `rpc/client/dcrd` at parity pin `54b85b33`
//! (Spec 15 §3.2, §4.2–§4.5, Phase 6 OQ3/OQ4).

pub mod calls;
pub mod json;
pub mod notifications;
pub mod types;

pub use calls::{Caller, Rpc, USED_ADDRESSES_BATCH_SIZE};
pub use notifications::{
    BlockConnectedNtfn, WinningTicketsNtfn, block_connected, mix_message, relevant_tx_accepted,
    tspend, winning_tickets,
};
pub use types::{
    AgendaInfo, Bitset, CODE_DUPLICATE_TX, FilterProof, GetBlockChainInfoResult,
    GetMixMessageResult, GetTxOutResult, MixMessage, ScriptPubKeyResult, VersionResult,
};
