// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet transaction queries, summaries, listings, and received-amount
//! aggregations (`wallet/wallet.go:2276-2817`, `:3248-3332`, `:4357-4568`;
//! `wallet/notifications.go:59-181`, `:384-465`).

use std::collections::{BTreeMap, HashMap, HashSet};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_stake::{TxType, is_ssgen, is_ssrtx, is_sstx};
use dcroxide_standalone::is_coin_base_tx;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript;
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_store::Hash32;
use purse_udb::Manager;
use purse_udb::addrmgr::StoreRead;
use purse_udb::txstore::{DebitRecord, TxDetails, TxRead, TxStore};

use crate::chain_read::BlockIdentifier;
use crate::maturity::{coinbase_matured, confirms};
use crate::wallet::Wallet;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `compat.IsEitherCoinBaseTx` (`internal/compat/compat.go:19-27`).
pub fn is_either_coinbase_tx(tx: &MsgTx) -> bool {
    is_coin_base_tx(tx, false) || is_coin_base_tx(tx, true)
}

/// Go's `wallet.TransactionType` (`wallet/notifications.go:406-427`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i8)]
pub enum TransactionType {
    /// Regular non-coinbase transaction.
    Regular = 0,
    /// Regular or treasury-enabled coinbase transaction.
    Coinbase = 1,
    /// Stake ticket purchase (`SStx`).
    TicketPurchase = 2,
    /// Stake vote (`SSGen`).
    Vote = 3,
    /// Stake revocation (`SSRtx`).
    Revocation = 4,
}

/// Go's `wallet.TxTransactionType` (`wallet/notifications.go:430-442`).
pub fn tx_transaction_type(tx: &MsgTx) -> TransactionType {
    if is_either_coinbase_tx(tx) {
        TransactionType::Coinbase
    } else if is_sstx(tx) {
        TransactionType::TicketPurchase
    } else if is_ssgen(tx) {
        TransactionType::Vote
    } else if is_ssrtx(tx) {
        TransactionType::Revocation
    } else {
        TransactionType::Regular
    }
}

/// Go's `wallet.TransactionSummaryInput` (`wallet/notifications.go:448-452`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransactionSummaryInput {
    /// Input index inside the transaction.
    pub index: u32,
    /// Wallet account debited by this input (`0` if lookup fails, as in Go).
    pub previous_account: u32,
    /// Value debited by this input.
    pub previous_amount: Amount,
}

/// Go's `wallet.TransactionSummaryOutput` (`wallet/notifications.go:457-464`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionSummaryOutput {
    /// Output index inside the transaction.
    pub index: u32,
    /// Owning wallet account (`0` if address lookup fails).
    pub account: u32,
    /// Whether the receiving address is on the internal (change) branch.
    pub internal: bool,
    /// Output value.
    pub amount: Amount,
    /// Decoded address (`None` if non-standard or unowned).
    pub address: Option<Address>,
    /// Output public key script bytes.
    pub output_script: Vec<u8>,
}

/// Go's `wallet.TransactionSummary` (`wallet/notifications.go:393-401`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionSummary {
    /// Transaction hash.
    pub hash: Hash,
    /// Full serialized transaction bytes.
    pub transaction: Vec<u8>,
    /// Wallet-relevant inputs (debits).
    pub my_inputs: Vec<TransactionSummaryInput>,
    /// Wallet-relevant outputs (credits).
    pub my_outputs: Vec<TransactionSummaryOutput>,
    /// Transaction fee (`0` unless every input is a wallet debit).
    pub fee: Amount,
    /// Earliest of receive time and (if mined) block time, in Unix seconds.
    pub timestamp: i64,
    /// Classified transaction type.
    pub tx_type: TransactionType,
}

/// Go's `wallet.Block` (`wallet/notifications.go:386-389`): a block (or
/// mempool when `header` is `None`) with its wallet-relevant transaction
/// summaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// `None` for unmined (mempool) transactions.
    pub header: Option<BlockHeader>,
    /// Wallet-relevant transactions in this block.
    pub transactions: Vec<TransactionSummary>,
}

/// Go's `wallet.CreditCategory` (`wallet/wallet.go:2349-2372`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CreditCategory {
    /// Standard received credit (`"receive"`).
    Receive,
    /// Matured coinbase credit (`"generate"`).
    Generate,
    /// Immature coinbase credit (`"immature"`).
    Immature,
}

impl CreditCategory {
    /// Go's `CreditCategory.String`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Receive => "receive",
            Self::Generate => "generate",
            Self::Immature => "immature",
        }
    }
}

/// Go's `types.ListTransactionsTxType` (`rpc/jsonrpc/types`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListTransactionsTxType {
    /// `"regular"`
    Regular,
    /// `"ticket"`
    Ticket,
    /// `"vote"`
    Vote,
    /// `"revocation"`
    Revocation,
}

impl ListTransactionsTxType {
    /// JSON string representation matching dcrwallet `types.LTTT*`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Ticket => "ticket",
            Self::Vote => "vote",
            Self::Revocation => "revocation",
        }
    }
}

/// Go's `types.ListTransactionsResult` (`wallet/wallet.go:2472-2518`), with
/// amounts kept in atoms (`Amount`) so callers can render exact coins via
/// [`Amount::to_coin`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListTransactionsResult {
    /// Account name bytes (empty for `"send"` entries).
    pub account: Vec<u8>,
    /// Single extracted address string (empty if not exactly 1 address).
    pub address: String,
    /// Positive for credits, negative for `"send"` entries.
    pub amount: Amount,
    /// Mining block hash (`None` if unmined).
    pub block_hash: Option<Hash>,
    /// Mining block timestamp in Unix seconds (`0` if unmined).
    pub block_time: i64,
    /// `"send"`, `"receive"`, `"generate"`, or `"immature"`.
    pub category: String,
    /// Confirmation count (`0` if unmined).
    pub confirmations: i64,
    /// Negative fee for `"send"` entries (`Some(output_total - debit_total)`
    /// when every input is a debit, `Some(Amount(0))` otherwise for sends,
    /// `None` for receive entries — matching Go's `&feeF64`).
    pub fee: Option<Amount>,
    /// Whether the transaction is a coinbase transaction.
    pub generated: bool,
    /// Receive time in Unix seconds.
    pub time: i64,
    /// Receive time in Unix seconds.
    pub time_received: i64,
    /// Transaction hash.
    pub txid: Hash,
    /// Transaction type classification.
    pub tx_type: ListTransactionsTxType,
    /// Output index.
    pub vout: u32,
    /// Wallet conflicts (always empty, matching Go).
    pub wallet_conflicts: Vec<Hash>,
}

/// Go's `wallet.AccountTotalReceivedResult` (`wallet/wallet.go:4451-4456`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountTotalReceivedResult {
    /// Account number.
    pub account_number: u32,
    /// Account name bytes.
    pub account_name: Vec<u8>,
    /// Cumulative received atoms matching `min_conf`.
    pub total_received: Amount,
    /// Confirmations of the last credited transaction for this account.
    pub last_confirmation: i32,
}

fn recv_category(details: &TxDetails, sync_height: i32, params: &Params) -> CreditCategory {
    if is_either_coinbase_tx(details.record.msg_tx()) {
        if coinbase_matured(params, details.height(), sync_height) {
            CreditCategory::Generate
        } else {
            CreditCategory::Immature
        }
    } else {
        CreditCategory::Receive
    }
}

fn lookup_input_account<R: TxRead + StoreRead + ?Sized>(
    r: &mut R,
    tx_store: &TxStore,
    manager: &Manager,
    params: &Params,
    details: &TxDetails,
    deb: &DebitRecord,
) -> u32 {
    let Some(tx_in) = details.record.msg_tx().tx_in.get(deb.index as usize) else {
        return 0;
    };
    let prev_op = &tx_in.previous_out_point;
    let Ok(prev) = tx_store.tx_details(r, &Hash32(prev_op.hash.0)) else {
        return 0;
    };
    let Some(prev_out) = prev.record.msg_tx().tx_out.get(prev_op.index as usize) else {
        return 0;
    };
    let (_, addrs) = stdscript::extract_addrs(prev_out.version, &prev_out.pk_script, params);
    let Some(first) = addrs.first() else {
        return 0;
    };
    manager.addr_account(r, first).unwrap_or(0)
}

fn lookup_output_chain<R: StoreRead + ?Sized>(
    r: &mut R,
    manager: &Manager,
    params: &Params,
    details: &TxDetails,
    cred_index: u32,
) -> (u32, bool, Option<Address>, i64, Vec<u8>) {
    let Some(output) = details.record.msg_tx().tx_out.get(cred_index as usize) else {
        return (0, false, None, 0, Vec::new());
    };
    let (_, addrs) = stdscript::extract_addrs(output.version, &output.pk_script, params);
    let Some(first) = addrs.first() else {
        return (0, false, None, 0, Vec::new());
    };
    let Ok((account, internal, norm_addr)) = manager.addr_meta(r, first) else {
        return (0, false, None, 0, Vec::new());
    };
    (
        account,
        internal,
        Some(norm_addr),
        output.value,
        output.pk_script.clone(),
    )
}

/// Go's `makeTxSummary` (`wallet/notifications.go:114-181`).
pub(crate) fn make_tx_summary<R: TxRead + StoreRead + ?Sized>(
    r: &mut R,
    w: &Wallet,
    details: &TxDetails,
) -> TransactionSummary {
    make_tx_summary_with_parts(r, w.tx_store(), w.manager(), w.chain_params(), details)
}

/// Go's `makeTxSummary` over explicit store/manager/params handles (shared
/// between [`Wallet`] query methods and [`crate::NotificationServer`]).
pub(crate) fn make_tx_summary_with_parts<R: TxRead + StoreRead + ?Sized>(
    r: &mut R,
    tx_store: &TxStore,
    manager: &Manager,
    params: &Params,
    details: &TxDetails,
) -> TransactionSummary {
    let msg_tx = details.record.msg_tx();
    let serialized = if details.record.serialized().is_empty() {
        msg_tx.serialize()
    } else {
        details.record.serialized().to_vec()
    };

    let mut fee: i64 = 0;
    if details.debits.len() == msg_tx.tx_in.len() {
        for deb in &details.debits {
            fee = fee.wrapping_add(deb.amount);
        }
        for tx_out in &msg_tx.tx_out {
            fee = fee.wrapping_sub(tx_out.value);
        }
    }

    let mut inputs = Vec::with_capacity(details.debits.len());
    for d in &details.debits {
        inputs.push(TransactionSummaryInput {
            index: d.index,
            previous_account: lookup_input_account(r, tx_store, manager, params, details, d),
            previous_amount: Amount(d.amount),
        });
    }

    let mut outputs = Vec::new();
    for i in 0..msg_tx.tx_out.len() {
        let cred_idx = outputs.len();
        let i_u32 = u32::try_from(i).unwrap_or(u32::MAX);
        let mine = details
            .credits
            .get(cred_idx)
            .is_some_and(|c| c.index == i_u32);
        if !mine {
            continue;
        }
        let (account, internal, address, amount, output_script) =
            lookup_output_chain(r, manager, params, details, details.credits[cred_idx].index);
        outputs.push(TransactionSummaryOutput {
            index: i_u32,
            account,
            internal,
            amount: Amount(amount),
            address,
            output_script,
        });
    }

    let tx_type = tx_transaction_type(msg_tx);
    let mut receive_time = details.record.received();
    if details.height() >= 0 && details.block.time < receive_time {
        receive_time = details.block.time;
    }

    TransactionSummary {
        hash: Hash(details.record.hash().0),
        transaction: serialized,
        my_inputs: inputs,
        my_outputs: outputs,
        fee: Amount(fee),
        timestamp: receive_time,
        tx_type,
    }
}

fn list_transactions_for_detail<R: StoreRead + ?Sized>(
    r: &mut R,
    w: &Wallet,
    details: &TxDetails,
    sync_height: i32,
) -> (Vec<ListTransactionsResult>, Vec<ListTransactionsResult>) {
    let msg_tx = details.record.msg_tx();
    let params = w.chain_params();
    let (block_hash, block_time, confirmations) = if details.height() != -1 {
        (
            Some(Hash(details.block.block.hash.0)),
            details.block.time,
            i64::from(confirms(details.height(), sync_height)),
        )
    } else {
        (None, 0, 0)
    };

    let txid = Hash(details.record.hash().0);
    let received = details.record.received();
    let generated = is_either_coinbase_tx(msg_tx);
    let recv_cat = recv_category(details, sync_height, params).as_str();
    let send = !details.debits.is_empty();

    let tx_type = match details.record.tx_type() {
        TxType::SStx => ListTransactionsTxType::Ticket,
        TxType::SSGen => ListTransactionsTxType::Vote,
        TxType::SSRtx => ListTransactionsTxType::Revocation,
        _ => ListTransactionsTxType::Regular,
    };

    let mut fee_atoms: i64 = 0;
    if details.debits.len() == msg_tx.tx_in.len() {
        let mut debit_total: i64 = 0;
        for deb in &details.debits {
            debit_total = debit_total.wrapping_add(deb.amount);
        }
        let mut output_total: i64 = 0;
        for output in &msg_tx.tx_out {
            output_total = output_total.wrapping_add(output.value);
        }
        fee_atoms = output_total.wrapping_sub(debit_total);
    }

    let mut sends = Vec::new();
    let mut receives = Vec::new();

    'outputs: for (i, output) in msg_tx.tx_out.iter().enumerate() {
        let i_u32 = u32::try_from(i).unwrap_or(u32::MAX);
        let mut is_credit = false;
        for cred in &details.credits {
            if cred.index == i_u32 {
                if cred.change {
                    continue 'outputs;
                }
                is_credit = true;
                break;
            }
        }

        let mut address = String::new();
        let mut account_name = Vec::new();
        let (_, addrs) = stdscript::extract_addrs(output.version, &output.pk_script, params);
        if addrs.len() == 1 {
            let addr = &addrs[0];
            address = addr.to_string();
            if let Ok(account) = w.manager().addr_account(r, addr)
                && let Ok(name) = w.manager().account_name(r, account)
            {
                account_name = name;
            }
        }

        let base = ListTransactionsResult {
            account: Vec::new(),
            address,
            amount: Amount(0),
            block_hash,
            block_time,
            category: String::new(),
            confirmations,
            fee: None,
            generated,
            time: received,
            time_received: received,
            txid,
            tx_type,
            vout: i_u32,
            wallet_conflicts: Vec::new(),
        };

        if send {
            let mut s = base.clone();
            s.category = "send".to_string();
            s.amount = Amount(output.value.wrapping_neg());
            s.fee = Some(Amount(fee_atoms));
            sends.push(s);
        }
        if is_credit {
            let mut rec = base;
            rec.account = account_name;
            rec.category = recv_cat.to_string();
            rec.amount = Amount(output.value);
            rec.fee = None;
            receives.push(rec);
        }
    }

    (sends, receives)
}

impl Wallet {
    /// Go's `TxBlock` (`wallet/wallet.go:2277-2297`): returns `(block_hash,
    /// height)` of the block that mines `hash`, or `(Hash::ZERO, -1)` if
    /// unmined.
    ///
    /// # Errors
    ///
    /// Propagates store errors unwrapped, matching Go.
    pub fn tx_block(&self, hash: &Hash) -> Result<(Hash, i32), AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let height = self.tx_store().tx_block_height(&mut r, &Hash32(hash.0))?;
            if height == -1 {
                return Ok((Hash::ZERO, -1));
            }
            let bh = self
                .tx_store()
                .get_main_chain_block_hash_for_height(&mut r, height)?;
            Ok((Hash(bh.0), height))
        })
    }

    /// Go's `TxConfirms` (`wallet/wallet.go:2300-2312`): returns the number of
    /// confirmations of `hash` (`0` if unmined).
    ///
    /// # Errors
    ///
    /// Propagates store errors unwrapped, matching Go.
    pub fn tx_confirms(&self, hash: &Hash) -> Result<i32, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (_, tip) = self.tx_store().main_chain_tip(&mut r)?;
            let tx_height = self.tx_store().tx_block_height(&mut r, &Hash32(hash.0))?;
            Ok(confirms(tx_height, tip))
        })
    }

    /// Go's `GetTransactionsByHashes` (`wallet/wallet.go:2319-2342`): returns
    /// `(found_txs, not_found_hashes, err)`. If one or more requested hashes
    /// are missing, `found_txs` holds the found ones, `not_found_hashes` holds
    /// the missing ones, and `err` is `Some(Kind::NotExist("transaction(s) not
    /// found"))`.
    pub fn get_transactions_by_hashes(
        &self,
        tx_hashes: &[Hash],
    ) -> (Vec<MsgTx>, Vec<Hash>, Option<AnyError>) {
        let mut txs = Vec::new();
        let mut not_found = Vec::new();
        let res = self.store().view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            for hash in tx_hashes {
                match self.tx_store().tx(&mut r, &Hash32(hash.0)) {
                    Ok(msg_tx) => txs.push(msg_tx),
                    Err(err) if err.is_kind(Kind::NotExist) => not_found.push(*hash),
                    Err(err) => return Err(err),
                }
            }
            Ok(())
        });
        if let Err(err) = res {
            return (txs, not_found, Some(err));
        }
        let err = if not_found.is_empty() {
            None
        } else {
            Some(e!(Kind::NotExist, "transaction(s) not found").into())
        };
        (txs, not_found, err)
    }

    /// Go's `TransactionSummary` (`wallet/wallet.go:2795-2817`): returns
    /// `(summary, confirmations, block_hash)`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.TransactionSummary(<tx_hash>)`.
    pub fn transaction_summary(
        &self,
        tx_hash: &Hash,
    ) -> Result<(TransactionSummary, i32, Option<Hash>), AnyError> {
        let op = Op::from_string(format!("wallet.TransactionSummary({tx_hash})"));
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let details = self.tx_store().tx_details(&mut r, &Hash32(tx_hash.0))?;
                let summary = make_tx_summary(&mut r, self, &details);
                let confs = confirms(details.height(), tip_height);
                let block_hash = if confs > 0 {
                    Some(Hash(details.block.block.hash.0))
                } else {
                    None
                };
                Ok((summary, confs, block_hash))
            })
            .map_err(wrap(op))
    }

    /// Go's `GetTransactions` (`wallet/wallet.go:3248-3303`): calls `f` for
    /// each block (or mempool with `header == None`) in `[start_block,
    /// end_block]`. Returning `Ok(true)` stops iteration early.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetTransactions`.
    pub fn get_transactions(
        &self,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        mut f: impl FnMut(Block) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.GetTransactions");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (start, end) = self.block_range(&mut r, start_block, end_block)?;
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, start, end, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;

                for details in groups {
                    if details.is_empty() {
                        continue;
                    }
                    let mut txs = Vec::with_capacity(details.len());
                    for d in &details {
                        txs.push(make_tx_summary(&mut r, self, d));
                    }
                    let header = if details[0].height() != -1 {
                        let raw = self
                            .tx_store()
                            .get_block_header(&mut r, &details[0].block.block.hash)?;
                        let (hdr, _) = BlockHeader::from_bytes(&raw.0)
                            .map_err(|err| AnyError::new(err.to_string()))?;
                        Some(hdr)
                    } else {
                        None
                    };
                    if f(Block {
                        header,
                        transactions: txs,
                    })? {
                        break;
                    }
                }
                Ok(())
            })
            .map_err(wrap(OP))
    }

    /// Go's `ListSinceBlock` (`wallet/wallet.go:2525-2547`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListSinceBlock`.
    pub fn list_since_block(
        &self,
        start: i32,
        end: i32,
        sync_height: i32,
    ) -> Result<Vec<ListTransactionsResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListSinceBlock");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, start, end, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;
                let mut tx_list = Vec::new();
                for group in groups {
                    for detail in &group {
                        let (sends, receives) =
                            list_transactions_for_detail(&mut r, self, detail, sync_height);
                        tx_list.extend(receives);
                        tx_list.extend(sends);
                    }
                }
                Ok(tx_list)
            })
            .map_err(wrap(OP))
    }

    /// Go's `ListTransactions` (`wallet/wallet.go:2552-2607`): returns up to
    /// `count` transactions skipping the newest `from` transactions, ordered
    /// from old to new.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListTransactions`.
    pub fn list_transactions(
        &self,
        from: usize,
        count: usize,
    ) -> Result<Vec<ListTransactionsResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListTransactions");
        let mut tx_list = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, -1, 0, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;

                let mut skipped: usize = 0;
                let mut n: usize = 0;
                let mut out = Vec::new();
                'outer: for group in groups {
                    for detail in group.iter().rev() {
                        if n >= count {
                            break 'outer;
                        }
                        if from > skipped {
                            skipped = skipped.saturating_add(1);
                            continue;
                        }
                        let (sends, receives) =
                            list_transactions_for_detail(&mut r, self, detail, tip_height);
                        let any = !sends.is_empty() || !receives.is_empty();
                        out.extend(sends);
                        out.extend(receives);
                        if any {
                            n = n.saturating_add(1);
                        }
                    }
                }
                Ok(out)
            })
            .map_err(wrap(OP))?;
        tx_list.reverse();
        Ok(tx_list)
    }

    /// Go's `ListAllTransactions` (`wallet/wallet.go:2656-2693`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListAllTransactions`.
    pub fn list_all_transactions(&self) -> Result<Vec<ListTransactionsResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListAllTransactions");
        let mut tx_list = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, -1, 0, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;
                let mut out = Vec::new();
                for group in groups {
                    for detail in group.iter().rev() {
                        let (sends, receives) =
                            list_transactions_for_detail(&mut r, self, detail, tip_height);
                        out.extend(sends);
                        out.extend(receives);
                    }
                }
                Ok(out)
            })
            .map_err(wrap(OP))?;
        tx_list.reverse();
        Ok(tx_list)
    }

    /// Go's `ListAddressTransactions` (`wallet/wallet.go:2612-2651`): returns
    /// listing entries for transactions with at least one P2PKH v0 credit
    /// paying a hash160 in `pk_hashes`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListAddressTransactions`.
    pub fn list_address_transactions(
        &self,
        pk_hashes: &HashSet<[u8; 20]>,
    ) -> Result<Vec<ListTransactionsResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListAddressTransactions");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, 0, -1, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;
                let mut out = Vec::new();
                for group in groups {
                    'details: for detail in &group {
                        let tx_out = &detail.record.msg_tx().tx_out;
                        for cred in &detail.credits {
                            let Some(o) = tx_out.get(cred.index as usize) else {
                                continue;
                            };
                            if o.version != crate::sign::SCRIPT_VERSION_ASSUMED {
                                continue;
                            }
                            let Some(pkh) = stdscript::extract_pub_key_hash_v0(&o.pk_script) else {
                                continue;
                            };
                            let Ok(arr): Result<[u8; 20], _> = pkh.try_into() else {
                                continue;
                            };
                            if !pk_hashes.contains(&arr) {
                                continue;
                            }
                            let (sends, receives) =
                                list_transactions_for_detail(&mut r, self, detail, tip_height);
                            out.extend(receives);
                            out.extend(sends);
                            continue 'details;
                        }
                    }
                }
                Ok(out)
            })
            .map_err(wrap(OP))
    }

    /// Go's `ListTransactionDetails` (`wallet/wallet.go:2697-2721`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListTransactionDetails`.
    pub fn list_transaction_details(
        &self,
        tx_hash: &Hash,
    ) -> Result<Vec<ListTransactionsResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListTransactionDetails");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let txd = self.tx_store().tx_details(&mut r, &Hash32(tx_hash.0))?;
                let (sends, receives) =
                    list_transactions_for_detail(&mut r, self, &txd, tip_height);
                let mut out = Vec::with_capacity(sends.len().saturating_add(receives.len()));
                out.extend(receives);
                out.extend(sends);
                Ok(out)
            })
            .map_err(wrap(OP))
    }

    /// Go's `Spender` (`wallet/wallet.go:3308-3317`): returns the transaction
    /// and input index spending `out`.
    ///
    /// # Errors
    ///
    /// Propagates [`purse_udb::txstore::TxStore::spender`] unwrapped, matching Go.
    pub fn spender(&self, out: &OutPoint) -> Result<(MsgTx, u32), AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            self.tx_store().spender(&mut r, out)
        })
    }

    /// Go's `UnminedTransactions` (`wallet/wallet.go:4361-4380`): returns all
    /// published unmined transactions in dependency order.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.UnminedTransactions`.
    pub fn unmined_transactions(&self) -> Result<Vec<MsgTx>, AnyError> {
        const OP: Op = Op::new("wallet.UnminedTransactions");
        let recs = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.tx_store().unmined_txs(&mut r)
            })
            .map_err(wrap(OP))?;
        Ok(recs
            .into_iter()
            .filter(|rec| !rec.unpublished())
            .map(|rec| rec.msg_tx().clone())
            .collect())
    }

    /// Go's `SortedActivePaymentAddresses` (`wallet/wallet.go:4384-4400`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.SortedActivePaymentAddresses`.
    pub fn sorted_active_payment_addresses(&self) -> Result<Vec<String>, AnyError> {
        const OP: Op = Op::new("wallet.SortedActivePaymentAddresses");
        let mut addrs = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mut out = Vec::new();
                self.manager().for_each_active_address(&mut r, |addr| {
                    out.push(addr.to_string());
                    Ok(())
                })?;
                Ok(out)
            })
            .map_err(wrap(OP))?;
        addrs.sort();
        Ok(addrs)
    }

    /// Go's `TotalReceivedForAccounts` (`wallet/wallet.go:4460-4522`): returns
    /// total received atoms per account in little-endian account-number key
    /// order (OQ7 (a), QK-0197).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.TotalReceivedForAccounts`.
    pub fn total_received_for_accounts(
        &self,
        min_conf: i32,
    ) -> Result<Vec<AccountTotalReceivedResult>, AnyError> {
        const OP: Op = Op::new("wallet.TotalReceivedForAccounts");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let accts = self.manager().for_each_account(&mut r)?;
                let mut results = Vec::with_capacity(accts.len());
                let mut result_idxs = HashMap::with_capacity(accts.len());
                for account in accts {
                    let name = self.manager().account_name(&mut r, account)?;
                    result_idxs.insert(account, results.len());
                    results.push(AccountTotalReceivedResult {
                        account_number: account,
                        account_name: name,
                        total_received: Amount(0),
                        last_confirmation: 0,
                    });
                }

                let stop_height = if min_conf > 0 {
                    tip_height.wrapping_sub(min_conf).wrapping_add(1)
                } else {
                    -1
                };
                let mut groups: Vec<Vec<TxDetails>> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, 0, stop_height, |details| {
                        groups.push(details.to_vec());
                        Ok(false)
                    })?;

                for group in groups {
                    for detail in &group {
                        let tx_out = &detail.record.msg_tx().tx_out;
                        for cred in &detail.credits {
                            let Some(o) = tx_out.get(cred.index as usize) else {
                                continue;
                            };
                            let (_, addrs) = stdscript::extract_addrs(
                                o.version,
                                &o.pk_script,
                                self.chain_params(),
                            );
                            let Some(first) = addrs.first() else {
                                continue;
                            };
                            if let Ok(output_acct) = self.manager().addr_account(&mut r, first)
                                && let Some(&idx) = result_idxs.get(&output_acct)
                            {
                                let res = &mut results[idx];
                                res.total_received =
                                    Amount(res.total_received.0.wrapping_add(cred.amount));
                                res.last_confirmation = confirms(detail.height(), tip_height);
                            }
                        }
                    }
                }
                Ok(results)
            })
            .map_err(wrap(OP))
    }

    /// Go's `TotalReceivedForAddr` (`wallet/wallet.go:4527-4568`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.TotalReceivedForAddr`.
    pub fn total_received_for_addr(
        &self,
        addr: &Address,
        min_conf: i32,
    ) -> Result<Amount, AnyError> {
        const OP: Op = Op::new("wallet.TotalReceivedForAddr");
        let addr_str = addr.to_string();
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let stop_height = if min_conf > 0 {
                    tip_height.wrapping_sub(min_conf).wrapping_add(1)
                } else {
                    -1
                };
                let mut amount: i64 = 0;
                self.tx_store()
                    .range_transactions(&mut r, 0, stop_height, |details| {
                        for detail in details {
                            let tx_out = &detail.record.msg_tx().tx_out;
                            for cred in &detail.credits {
                                let Some(o) = tx_out.get(cred.index as usize) else {
                                    continue;
                                };
                                let (_, addrs) = stdscript::extract_addrs(
                                    o.version,
                                    &o.pk_script,
                                    self.chain_params(),
                                );
                                if addrs.iter().any(|a| a.to_string() == addr_str) {
                                    amount = amount.wrapping_add(cred.amount);
                                }
                            }
                        }
                        Ok(false)
                    })?;
                Ok(Amount(amount))
            })
            .map_err(wrap(OP))
    }

    /// Go's `GetCoinjoinTxsSumbByAcct` (`wallet/wallet.go:5556-5609`): counts
    /// mixed outputs matching the detected coinjoin denomination per wallet
    /// account across all main-chain regular transactions.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetCoinjoinTxsSumbByAcct`.
    pub fn get_coinjoin_txs_sum_by_acct(&self) -> Result<BTreeMap<u32, usize>, AnyError> {
        const OP: Op = Op::new("wallet.GetCoinjoinTxsSumbByAcct");
        let mut sums: BTreeMap<u32, usize> = BTreeMap::new();
        self.store()
            .view(|tx| -> Result<(), AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let mut mix_addrs: Vec<Address> = Vec::new();
                self.tx_store()
                    .range_transactions(&mut r, 0, tip_height, |details| {
                        for detail in details {
                            if detail.record.tx_type() != TxType::Regular {
                                continue;
                            }
                            let msg_tx = detail.record.msg_tx();
                            let (is_mix, mix_denom, _) = possible_coinjoin(msg_tx);
                            if !is_mix {
                                continue;
                            }
                            for output in &msg_tx.tx_out {
                                if output.value != mix_denom {
                                    continue;
                                }
                                let (_, addrs) = stdscript::extract_addrs(
                                    output.version,
                                    &output.pk_script,
                                    self.chain_params(),
                                );
                                if addrs.len() == 1 {
                                    mix_addrs.push(addrs[0].clone());
                                }
                            }
                        }
                        Ok(false)
                    })?;
                for addr in &mix_addrs {
                    if let Ok(acct) = self.manager().addr_account(&mut r, addr) {
                        let e = sums.entry(acct).or_insert(0);
                        *e = e.saturating_add(1);
                    }
                }
                Ok(())
            })
            .map_err(wrap(OP))?;
        Ok(sums)
    }
}

/// Go's `PossibleCoinJoin` (`wallet/mixing.go:517-557`): heuristically checks
/// whether `tx` looks like a CoinJoin mix transaction, returning
/// `(is_mix, mix_denom, mix_count)`.
pub fn possible_coinjoin(tx: &MsgTx) -> (bool, i64, u32) {
    let number_of_outputs = tx.tx_out.len();
    let number_of_inputs = tx.tx_in.len();
    if number_of_outputs < 3 || number_of_inputs < 3 {
        return (false, 0, 0);
    }

    let mut mixed_outs: HashMap<i64, u32> = HashMap::new();
    let mut scripts: HashSet<&[u8]> = HashSet::with_capacity(number_of_outputs);
    for o in &tx.tx_out {
        if !scripts.insert(o.pk_script.as_slice()) {
            return (false, 0, 0);
        }
        if o.value == 0 {
            continue;
        }
        let e = mixed_outs.entry(o.value).or_insert(0);
        *e = e.saturating_add(1);
    }

    let mut mix_denom: i64 = 0;
    let mut mix_count: u32 = 0;
    for (val, count) in mixed_outs {
        if count < 3 {
            continue;
        }
        if val > mix_denom {
            mix_denom = val;
            mix_count = count;
        }
        let outputs_with_not_same_amount = (number_of_outputs as u32).saturating_sub(count);
        if outputs_with_not_same_amount > number_of_inputs as u32 {
            return (false, 0, 0);
        }
    }

    let is_mix = mix_count >= (number_of_outputs / 2) as u32;
    (is_mix, mix_denom, mix_count)
}
