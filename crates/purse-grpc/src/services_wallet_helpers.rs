// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Shared marshaling, validation, and change-source helpers for `WalletService`
//! (`internal/rpc/rpcserver/server.go:936-1190, 2212-2386, 4254-4267`,
//! spec 19 §4.7 & §5.4).

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, Cursor, MsgTx};
use purse_errors::AnyError;
use purse_txauthor::ChangeSource;
use purse_wallet::{
    AccountNotification, Block, ConfirmationBatch, TicketStatus, TicketSummary,
    TransactionNotifications, TransactionSummary, TransactionSummaryInput,
    TransactionSummaryOutput, VspTicketInfo,
};
use purse_walletrpc as pb;
use tonic::Status;

use crate::services_aux::marshal_tx_type;

/// `dcrutil.BlockValid` bit flag (`header.vote_bits & 0x0001 != 0`, spec 19 §6).
pub(crate) const BLOCK_VALID_FLAG: u16 = 0x0001;

/// Deserializes a raw wire transaction or returns Go's exact `InvalidArgument`
/// message (`Bytes do not represent a valid raw transaction: <err>`).
pub(crate) fn decode_msg_tx(raw: &[u8]) -> Result<MsgTx, Status> {
    let mut cursor = Cursor::new(raw);
    MsgTx::decode(&mut cursor).map_err(|err| {
        Status::invalid_argument(format!(
            "Bytes do not represent a valid raw transaction: {err}"
        ))
    })
}

/// Validates that `addr` is a version-0 secp256k1 P2PK or P2PKH address for
/// `SignMessage`, `SignMessages`, and `SignHashes` (spec 19 §5.6.45 & §5.6.51).
pub(crate) fn check_secp256k1_sign_addr(addr: &Address) -> Result<(), Status> {
    if matches!(
        addr,
        Address::PubKeyEcdsaSecp256k1V0 { .. } | Address::PubKeyHashEcdsaSecp256k1V0 { .. }
    ) {
        Ok(())
    } else {
        Err(Status::invalid_argument(
            "address must be secp256k1 P2PK or P2PKH",
        ))
    }
}

/// Maps wallet [`TicketStatus`] to proto
/// [`pb::get_tickets_response::ticket_details::TicketStatus`]
/// (spec 19 §4.7 & Q19: `Unspent` maps to `Live`).
#[must_use]
pub(crate) const fn marshal_ticket_status(st: TicketStatus) -> i32 {
    use pb::get_tickets_response::ticket_details::TicketStatus as TS;
    match st {
        TicketStatus::Unknown => TS::Unknown as i32,
        TicketStatus::Unmined => TS::Unmined as i32,
        TicketStatus::Immature => TS::Immature as i32,
        TicketStatus::Live | TicketStatus::Unspent => TS::Live as i32,
        TicketStatus::Voted => TS::Voted as i32,
        TicketStatus::Missed => TS::Missed as i32,
        TicketStatus::Expired => TS::Expired as i32,
        TicketStatus::Revoked => TS::Revoked as i32,
    }
}

/// Marshals [`TransactionSummaryInput`] slice to proto `Input` list.
pub(crate) fn marshal_transaction_inputs(
    inputs: &[TransactionSummaryInput],
) -> Vec<pb::transaction_details::Input> {
    inputs
        .iter()
        .map(|i| pb::transaction_details::Input {
            index: i.index,
            previous_account: i.previous_account,
            previous_amount: i.previous_amount.0,
        })
        .collect()
}

/// Marshals [`TransactionSummaryOutput`] slice to proto `Output` list.
pub(crate) fn marshal_transaction_outputs(
    outputs: &[TransactionSummaryOutput],
) -> Vec<pb::transaction_details::Output> {
    outputs
        .iter()
        .map(|o| pb::transaction_details::Output {
            index: o.index,
            account: o.account,
            internal: o.internal,
            amount: o.amount.0,
            address: o
                .address
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            output_script: o.output_script.clone(),
        })
        .collect()
}

/// Marshals a wallet [`TransactionSummary`] into proto [`pb::TransactionDetails`]
/// (spec 19 §5.4.6).
#[must_use]
pub(crate) fn marshal_transaction_details(tx: &TransactionSummary) -> pb::TransactionDetails {
    pb::TransactionDetails {
        hash: tx.hash.0.to_vec(),
        transaction: tx.transaction.clone(),
        debits: marshal_transaction_inputs(&tx.my_inputs),
        credits: marshal_transaction_outputs(&tx.my_outputs),
        fee: tx.fee.0,
        timestamp: tx.timestamp,
        transaction_type: marshal_tx_type(tx.tx_type),
    }
}

/// Marshals a slice of [`TransactionSummary`] into proto [`pb::TransactionDetails`] list.
#[must_use]
pub(crate) fn marshal_transaction_details_slice(
    txs: &[TransactionSummary],
) -> Vec<pb::TransactionDetails> {
    txs.iter().map(marshal_transaction_details).collect()
}

/// Marshals a wallet [`Block`] into proto [`pb::BlockDetails`] (spec 19 §5.4.6).
#[must_use]
pub(crate) fn marshal_block(b: &Block) -> pb::BlockDetails {
    match &b.header {
        Some(hdr) => {
            #[allow(clippy::cast_possible_wrap, reason = "Decred heights fit i32")]
            let height = hdr.height as i32;
            pb::BlockDetails {
                hash: hdr.block_hash().0.to_vec(),
                height,
                timestamp: i64::from(hdr.timestamp),
                approves_parent: (hdr.vote_bits & BLOCK_VALID_FLAG) != 0,
                transactions: marshal_transaction_details_slice(&b.transactions),
                prev_block: hdr.prev_block.0.to_vec(),
            }
        }
        None => pb::BlockDetails {
            hash: Vec::new(),
            height: -1,
            timestamp: 0,
            approves_parent: false,
            transactions: marshal_transaction_details_slice(&b.transactions),
            prev_block: Vec::new(),
        },
    }
}

/// Marshals a slice of wallet [`Block`] into proto [`pb::BlockDetails`] list.
#[must_use]
pub(crate) fn marshal_blocks(blocks: &[Block]) -> Vec<pb::BlockDetails> {
    blocks.iter().map(marshal_block).collect()
}

/// Marshals a detached [`BlockHeader`] into proto [`pb::DetachedBlockDetails`].
#[must_use]
pub(crate) fn marshal_detached_block(hdr: &BlockHeader) -> pb::DetachedBlockDetails {
    #[allow(clippy::cast_possible_wrap, reason = "Decred heights fit i32")]
    let height = hdr.height as i32;
    pb::DetachedBlockDetails {
        hash: hdr.block_hash().0.to_vec(),
        height,
        timestamp: i64::from(hdr.timestamp),
        prev_block: hdr.prev_block.0.to_vec(),
    }
}

/// Marshals a slice of detached [`BlockHeader`]s.
#[must_use]
pub(crate) fn marshal_detached_blocks(headers: &[BlockHeader]) -> Vec<pb::DetachedBlockDetails> {
    headers.iter().map(marshal_detached_block).collect()
}

/// Marshals a slice of [`BlockHeader`] hashes.
#[must_use]
pub(crate) fn marshal_header_hashes(headers: &[BlockHeader]) -> Vec<Vec<u8>> {
    headers
        .iter()
        .map(|hdr| hdr.block_hash().0.to_vec())
        .collect()
}

/// Marshals a slice of [`Hash`] values into 32-byte vectors.
#[must_use]
pub(crate) fn marshal_hashes(hashes: &[Hash]) -> Vec<Vec<u8>> {
    hashes.iter().map(|h| h.0.to_vec()).collect()
}

/// Marshals a [`TicketSummary`] into proto [`pb::get_tickets_response::TicketDetails`].
///
/// Per spec 19 §4.3 item 4 & §5.4.6, `spender` is ALWAYS `Some(...)` (an empty
/// `TransactionDetails` when the ticket is unspent).
#[must_use]
pub(crate) fn marshal_ticket_details(
    ts: &TicketSummary,
) -> pb::get_tickets_response::TicketDetails {
    let spender = ts
        .spender
        .as_ref()
        .map_or_else(pb::TransactionDetails::default, marshal_transaction_details);
    pb::get_tickets_response::TicketDetails {
        ticket: Some(marshal_transaction_details(&ts.ticket)),
        spender: Some(spender),
        ticket_status: marshal_ticket_status(ts.status),
    }
}

/// Marshals an optional mining [`BlockHeader`] into
/// [`pb::get_tickets_response::BlockDetails`] (`None` for unmined tickets).
#[must_use]
pub(crate) fn marshal_get_ticket_block_details(
    hdr: Option<&BlockHeader>,
) -> Option<pb::get_tickets_response::BlockDetails> {
    hdr.map(|h| {
        #[allow(clippy::cast_possible_wrap, reason = "Decred heights fit i32")]
        let height = h.height as i32;
        pb::get_tickets_response::BlockDetails {
            hash: h.block_hash().0.to_vec(),
            height,
            timestamp: i64::from(h.timestamp),
        }
    })
}

/// Marshals a wallet [`TransactionNotifications`] event into proto
/// [`pb::TransactionNotificationsResponse`].
#[must_use]
pub(crate) fn marshal_transaction_notifications(
    n: &TransactionNotifications,
) -> pb::TransactionNotificationsResponse {
    pb::TransactionNotificationsResponse {
        attached_blocks: marshal_blocks(&n.attached_blocks),
        detached_blocks: marshal_header_hashes(&n.detached_blocks),
        unmined_transactions: marshal_transaction_details_slice(&n.unmined_transactions),
        unmined_transaction_hashes: marshal_hashes(&n.unmined_transaction_hashes),
        detached_block_headers: marshal_detached_blocks(&n.detached_blocks),
    }
}

/// Marshals a wallet [`AccountNotification`] into proto
/// [`pb::AccountNotificationsResponse`].
#[must_use]
pub(crate) fn marshal_account_notification(
    n: &AccountNotification,
) -> pb::AccountNotificationsResponse {
    pb::AccountNotificationsResponse {
        account_number: n.account_number,
        account_name: String::from_utf8_lossy(&n.account_name).into_owned(),
        external_key_count: n.external_key_count,
        internal_key_count: n.internal_key_count,
        imported_key_count: n.imported_key_count,
    }
}

/// Marshals a [`ConfirmationBatch`] into proto
/// [`pb::ConfirmationNotificationsResponse`].
#[must_use]
pub(crate) fn marshal_confirmation_batch(
    batch: &ConfirmationBatch,
) -> pb::ConfirmationNotificationsResponse {
    let confirmations = batch
        .results
        .iter()
        .map(
            |r| pb::confirmation_notifications_response::TransactionConfirmations {
                tx_hash: r.tx_hash.0.to_vec(),
                confirmations: r.confirmations,
                block_hash: r.block_hash.map(|h| h.0.to_vec()).unwrap_or_default(),
                block_height: r.block_height,
            },
        )
        .collect();
    pb::ConfirmationNotificationsResponse { confirmations }
}

/// Marshals tracked VSP tickets for one VSP host, sorted deterministically by
/// ticket hash (Phase 12 OQ6 (a) / ADR-0012 Rule 3(a)).
#[must_use]
pub(crate) fn marshal_vsp_tracked_tickets(
    mut tickets: Vec<VspTicketInfo>,
) -> Vec<pb::get_tracked_vsp_tickets_response::Ticket> {
    tickets.sort_by_key(|a| a.ticket_hash.0);
    tickets
        .into_iter()
        .map(|t| pb::get_tracked_vsp_tickets_response::Ticket {
            ticket_hash: t.ticket_hash.0.to_vec(),
            commitment_address: t.commitment_addr.to_string(),
            voting_address: t.voting_addr.to_string(),
            state: t.state as u32,
            fee: t.fee.0,
            fee_hash: t.fee_hash.0.to_vec(),
        })
        .collect()
}

/// Deterministic `InvalidArgument` error for invalid `AdditionalScript` hash
/// length (Spec 19 Q22 / Phase 12 OQ2 (a)).
#[must_use]
pub(crate) fn format_additional_script_err(
    output_index: u32,
    tree: i32,
    hash_len: usize,
) -> Status {
    Status::invalid_argument(format!(
        "Invalid transaction hash length for script {{output_index:{output_index} tree:{tree}}}, expected 32 got {hash_len}"
    ))
}

/// Static script [`ChangeSource`] for `SweepAccount` and `ConstructTransaction`
/// when an explicit change destination is provided (spec 19 §3.1).
pub(crate) struct StaticChangeSource {
    script: Vec<u8>,
    version: u16,
}

impl StaticChangeSource {
    /// Creates a [`StaticChangeSource`] paying `(script, version)`.
    #[must_use]
    pub(crate) const fn new(script: Vec<u8>, version: u16) -> Self {
        Self { script, version }
    }
}

impl ChangeSource for StaticChangeSource {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        Ok((self.script.clone(), self.version))
    }

    fn script_size(&self) -> i64 {
        i64::try_from(self.script.len()).unwrap_or(i64::MAX)
    }
}
