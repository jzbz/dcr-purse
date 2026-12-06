// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wire result types, bitset representation, and mixing message wrapper for
//! `dcrd` JSON-RPC calls (Spec 15 §3.2, §4.3).

use std::collections::BTreeMap;

use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_wire::{
    MIX_VERSION, Message, MsgMixCiphertexts, MsgMixConfirm, MsgMixDCNet, MsgMixFactoredPoly,
    MsgMixKeyExchange, MsgMixPairReq, MsgMixSecrets, MsgMixSlotReserve, WireError,
    decode_message_payload_prefix,
};
use serde::{Deserialize, Deserializer, Serialize};

/// `dcrd` `ErrRPCDuplicateTx` JSON-RPC error code (`rpc/client/dcrd/codes.go:9`).
pub const CODE_DUPLICATE_TX: i64 = -40;

/// Deserializes `null` as `T::default()`, matching Go `encoding/json`'s rule
/// that JSON `null` leaves a map/slice/string/number at its zero value.
pub(crate) fn null_as_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

/// LSB-first byte bitset matching `github.com/jrick/bitset` (`bitset.Bytes`)
/// returned by `existsaddresses` and `existslivetickets`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bitset(pub Vec<u8>);

impl Bitset {
    /// Returns whether bit `index` is set (`(bytes[index >> 3] & (1 << (index & 7))) != 0`),
    /// returning `false` if `index` is past the end of the backing bytes.
    #[must_use]
    pub fn get(&self, index: usize) -> bool {
        let byte_idx = index >> 3;
        let bit = 1u8 << (index & 7);
        self.0.get(byte_idx).is_some_and(|&b| (b & bit) != 0)
    }

    /// Expands the first `len` bits into a `Vec<bool>`.
    #[must_use]
    pub fn to_bools(&self, len: usize) -> Vec<bool> {
        (0..len).map(|i| self.get(i)).collect()
    }

    /// Returns the raw underlying bitset bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// A block's version 2 committed filter together with its header-commitment
/// inclusion proof (Go's `dcrd.filterProof`, Spec 15 §3.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterProof {
    /// The version 2 Golomb-coded set filter.
    pub filter: FilterV2,
    /// Leaf index in the header commitment Merkle tree (`proofindex`).
    pub proof_index: u32,
    /// Inclusion proof sibling hashes (`proofhashes`).
    pub proof: Vec<Hash>,
}

/// A mixing message (Go's `mixing.Message` interface implemented by the eight
/// `wire.MsgMix*` types).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixMessage {
    /// `wire.MsgMixPairReq` (`mixpairreq`).
    PairReq(MsgMixPairReq),
    /// `wire.MsgMixKeyExchange` (`mixkeyxchg`).
    KeyExchange(Box<MsgMixKeyExchange>),
    /// `wire.MsgMixCiphertexts` (`mixcphrtxt`).
    Ciphertexts(MsgMixCiphertexts),
    /// `wire.MsgMixSlotReserve` (`mixslotres`).
    SlotReserve(MsgMixSlotReserve),
    /// `wire.MsgMixFactoredPoly` (`mixfactpoly`).
    FactoredPoly(MsgMixFactoredPoly),
    /// `wire.MsgMixDCNet` (`mixdcnet`).
    DcNet(MsgMixDCNet),
    /// `wire.MsgMixConfirm` (`mixconfirm`).
    Confirm(MsgMixConfirm),
    /// `wire.MsgMixSecrets` (`mixsecrets`).
    Secrets(MsgMixSecrets),
}

impl MixMessage {
    /// Returns the Decred P2P wire command string for this mixing message.
    #[must_use]
    pub fn command(&self) -> &'static str {
        match self {
            Self::PairReq(_) => "mixpairreq",
            Self::KeyExchange(_) => "mixkeyxchg",
            Self::Ciphertexts(_) => "mixcphrtxt",
            Self::SlotReserve(_) => "mixslotres",
            Self::FactoredPoly(_) => "mixfactpoly",
            Self::DcNet(_) => "mixdcnet",
            Self::Confirm(_) => "mixconfirm",
            Self::Secrets(_) => "mixsecrets",
        }
    }

    /// Encodes the mixing message payload at `wire.MixVersion` (10).
    pub fn encode_payload(&self) -> Result<Vec<u8>, WireError> {
        self.to_wire_message().encode_payload(MIX_VERSION)
    }

    /// Computes the BLAKE-256 hash of this mixing message (Go's `msg.Hash()`).
    pub fn mix_hash(&self) -> Result<Hash, WireError> {
        self.to_wire_message()
            .mix_hash()
            .expect("MixMessage always converts to a mixing wire::Message")
    }

    /// Converts into `dcroxide_wire::Message`.
    #[must_use]
    pub fn to_wire_message(&self) -> Message {
        match self {
            Self::PairReq(m) => Message::MixPairReq(m.clone()),
            Self::KeyExchange(m) => Message::MixKeyExchange(m.clone()),
            Self::Ciphertexts(m) => Message::MixCiphertexts(m.clone()),
            Self::SlotReserve(m) => Message::MixSlotReserve(m.clone()),
            Self::FactoredPoly(m) => Message::MixFactoredPoly(m.clone()),
            Self::DcNet(m) => Message::MixDCNet(m.clone()),
            Self::Confirm(m) => Message::MixConfirm(m.clone()),
            Self::Secrets(m) => Message::MixSecrets(m.clone()),
        }
    }

    /// Decodes a mixing message payload by wire command string at `wire.MixVersion` (10).
    ///
    /// Returns `Ok(None)` when `command` is not one of the eight mixing commands,
    /// allowing callers (`getmixmessage` vs `mixmessage` notification) to emit
    /// their exact respective Go error strings.
    pub fn decode_by_command(command: &str, payload: &[u8]) -> Result<Option<Self>, WireError> {
        if !matches!(
            command,
            "mixpairreq"
                | "mixkeyxchg"
                | "mixcphrtxt"
                | "mixslotres"
                | "mixdcnet"
                | "mixconfirm"
                | "mixfactpoly"
                | "mixsecrets"
        ) {
            return Ok(None);
        }
        let wire_msg = decode_message_payload_prefix(command, payload, MIX_VERSION)?;
        let msg = match wire_msg {
            Message::MixPairReq(m) => Self::PairReq(m),
            Message::MixKeyExchange(m) => Self::KeyExchange(m),
            Message::MixCiphertexts(m) => Self::Ciphertexts(m),
            Message::MixSlotReserve(m) => Self::SlotReserve(m),
            Message::MixFactoredPoly(m) => Self::FactoredPoly(m),
            Message::MixDCNet(m) => Self::DcNet(m),
            Message::MixConfirm(m) => Self::Confirm(m),
            Message::MixSecrets(m) => Self::Secrets(m),
            _ => unreachable!("validated command matched a non-mix variant"),
        };
        Ok(Some(msg))
    }
}

/// Entry in `dcrd`'s `version` reply map (`dcrdtypes.VersionResult`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionResult {
    /// Full version string.
    #[serde(default, deserialize_with = "null_as_default")]
    pub versionstring: String,
    /// Semver major number.
    #[serde(default, deserialize_with = "null_as_default")]
    pub major: u32,
    /// Semver minor number.
    #[serde(default, deserialize_with = "null_as_default")]
    pub minor: u32,
    /// Semver patch number.
    #[serde(default, deserialize_with = "null_as_default")]
    pub patch: u32,
    /// Optional pre-release tag.
    #[serde(default, deserialize_with = "null_as_default")]
    pub prerelease: String,
    /// Optional build metadata.
    #[serde(default, deserialize_with = "null_as_default")]
    pub buildmetadata: String,
}

/// Agenda deployment status entry in `getblockchaininfo` (`dcrdtypes.AgendaInfo`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgendaInfo {
    /// Agenda status (`defined`, `started`, `lockedin`, `failed`, `active`).
    #[serde(default, deserialize_with = "null_as_default")]
    pub status: String,
    /// Block height at which the agenda entered `status`.
    #[serde(default, deserialize_with = "null_as_default")]
    pub since: i64,
    /// Agenda voting start timestamp (seconds).
    #[serde(default, deserialize_with = "null_as_default")]
    pub starttime: u64,
    /// Agenda voting expiry timestamp (seconds).
    #[serde(default, deserialize_with = "null_as_default")]
    pub expiretime: u64,
}

/// Reply to `getblockchaininfo` (`dcrdtypes.GetBlockChainInfoResult`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GetBlockChainInfoResult {
    /// Chain name (`mainnet`, `testnet3`, `simnet`, `regnet`).
    #[serde(default, deserialize_with = "null_as_default")]
    pub chain: String,
    /// Number of validated blocks.
    #[serde(default, deserialize_with = "null_as_default")]
    pub blocks: i64,
    /// Number of validated headers.
    #[serde(default, deserialize_with = "null_as_default")]
    pub headers: i64,
    /// Best known peer sync height.
    #[serde(default, deserialize_with = "null_as_default")]
    pub syncheight: i64,
    /// Hash of the best block (reversed hex string).
    #[serde(default, deserialize_with = "null_as_default")]
    pub bestblockhash: String,
    /// Compact proof-of-work difficulty target.
    #[serde(default, deserialize_with = "null_as_default")]
    pub difficulty: u32,
    /// Proof-of-work difficulty ratio.
    #[serde(default, deserialize_with = "null_as_default")]
    pub difficultyratio: f64,
    /// Estimated chain verification progress (`0.0..=1.0`).
    #[serde(default, deserialize_with = "null_as_default")]
    pub verificationprogress: f64,
    /// Cumulative chain work as hex string.
    #[serde(default, deserialize_with = "null_as_default")]
    pub chainwork: String,
    /// Whether the node is still in initial block download.
    #[serde(default, deserialize_with = "null_as_default")]
    pub initialblockdownload: bool,
    /// Maximum allowed block size in bytes.
    #[serde(default, deserialize_with = "null_as_default")]
    pub maxblocksize: i64,
    /// Consensus agenda deployments keyed by vote ID.
    #[serde(default, deserialize_with = "null_as_default")]
    pub deployments: BTreeMap<String, AgendaInfo>,
}

/// Script pubkey details inside `gettxout` (`dcrdtypes.ScriptPubKeyResult`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ScriptPubKeyResult {
    /// Human-readable disassembly.
    #[serde(default, deserialize_with = "null_as_default")]
    pub asm: String,
    /// Hex-encoded script bytes.
    #[serde(default, deserialize_with = "null_as_default")]
    pub hex: String,
    /// Required signatures (optional).
    #[serde(default, rename = "reqSigs", deserialize_with = "null_as_default")]
    pub req_sigs: i32,
    /// Script class (`pubkeyhash`, `scripthash`, etc.).
    #[serde(default, rename = "type", deserialize_with = "null_as_default")]
    pub script_type: String,
    /// Decoded addresses (optional).
    #[serde(default, deserialize_with = "null_as_default")]
    pub addresses: Vec<String>,
    /// Stake commitment amount in DCR, if applicable.
    #[serde(default)]
    pub commitamt: Option<f64>,
    /// Script version.
    #[serde(default, deserialize_with = "null_as_default")]
    pub version: u16,
}

/// Reply to `gettxout` (`dcrdtypes.GetTxOutResult`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GetTxOutResult {
    /// Hash of the best block at query time.
    #[serde(default, deserialize_with = "null_as_default")]
    pub bestblock: String,
    /// Number of confirmations (0 if mempool).
    #[serde(default, deserialize_with = "null_as_default")]
    pub confirmations: i64,
    /// Output value in DCR.
    #[serde(default, deserialize_with = "null_as_default")]
    pub value: f64,
    /// Output script information.
    #[serde(default, rename = "scriptPubKey", deserialize_with = "null_as_default")]
    pub script_pub_key: ScriptPubKeyResult,
    /// Whether the transaction is a coinbase.
    #[serde(default, deserialize_with = "null_as_default")]
    pub coinbase: bool,
}

/// Wire reply to `getmixmessage` (`dcrdtypes.GetMixMessageResult`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetMixMessageResult {
    /// Wire command name (e.g. `mixpairreq`).
    #[serde(default, rename = "type", deserialize_with = "null_as_default")]
    pub msg_type: String,
    /// Hex-encoded serialized message payload.
    #[serde(default, deserialize_with = "null_as_default")]
    pub message: String,
}
