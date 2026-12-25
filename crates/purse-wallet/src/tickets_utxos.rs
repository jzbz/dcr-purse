// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet UTXO queries (`OutputInfo`, `UnspentOutput`, `UnspentOutputs`,
//! `ListUnspent`), ticket queries (`GetTicketInfo`, `GetTicketInfoPrecise`,
//! `GetTickets`, `GetTicketsPrecise`, `ForUnspentUnexpiredTickets`), and
//! staking statistics (`StakeInfo`, `StakeInfoPrecise`)
//! (`wallet/wallet.go`, `wallet/utxos.go`).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_stake::{
    TxType, addr_from_sstx_pk_scr_commitment, amount_from_sstx_pk_scr_commitment, is_ssgen,
    is_ssrtx, is_sstx,
};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript::{self, ScriptType};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint};
use purse_chain::{DCP0001, HeaderSource};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_store::Hash32;
use purse_udb::addrmgr::{DEFAULT_ACCOUNT_NUM, StoreRead};
use purse_udb::txstore::{Credit, TicketDetails, TxRead, TxStore};

use crate::chain_read::BlockIdentifier;
use crate::ctx::Ctx;
use crate::maturity::{
    coinbase_matured, confirms, ticket_change_matured, ticket_expired, ticket_matured,
};
use crate::queries::{TransactionSummary, is_either_coinbase_tx, make_tx_summary};
use crate::sign::SCRIPT_VERSION_ASSUMED;
use crate::wallet::Wallet;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `wallet.OutputInfo` (`wallet/utxos.go:56-60`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputInfo {
    /// Transaction receive time in Unix seconds.
    pub received: i64,
    /// Output value.
    pub amount: Amount,
    /// Whether the transaction is a regular or treasury-enabled coinbase.
    pub from_coinbase: bool,
}

/// Go's `types.ListUnspentResult` (`wallet/wallet.go:3639-3657`), with amounts
/// in atoms (`Amount`) and raw script bytes so callers can encode hex/coins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListUnspentResult {
    /// Transaction hash.
    pub txid: Hash,
    /// Output index.
    pub vout: u32,
    /// Transaction tree (`0` regular, `1` stake).
    pub tree: i8,
    /// First extracted address string (empty if none).
    pub address: String,
    /// Account name bytes.
    pub account: Vec<u8>,
    /// Output `PkScript` bytes.
    pub script_pub_key: Vec<u8>,
    /// P2SH redeem script bytes (empty for non-P2SH).
    pub redeem_script: Vec<u8>,
    /// Transaction type (`stake.TxType`).
    pub tx_type: TxType,
    /// Output value.
    pub amount: Amount,
    /// Confirmations relative to tip.
    pub confirmations: i64,
    /// Whether the wallet controls spending keys/scripts for this output.
    pub spendable: bool,
}

/// Go's `wallet.TicketStatus` (`wallet/wallet.go:2847-2886`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TicketStatus {
    /// Status could not be determined (`"unknown"`).
    Unknown = 0,
    /// Ticket not yet mined (`"unmined"`).
    Unmined = 1,
    /// Mined ticket not yet matured (`"immature"`).
    Immature = 2,
    /// Matured live ticket (`"live"`, precise/RPC mode).
    Live = 3,
    /// Ticket spent by a vote (`"voted"`).
    Voted = 4,
    /// Ticket revoked before expiry (`"missed"`).
    Missed = 5,
    /// Ticket revoked at or after expiry (`"expired"`).
    Expired = 6,
    /// Matured unspent ticket in SPV/non-precise mode (`"unspent"`).
    Unspent = 7,
    /// Deprecated revoked status (`"revoked"`).
    Revoked = 8,
}

impl TicketStatus {
    /// Go's `TicketStatus.String`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Unmined => "unmined",
            Self::Immature => "immature",
            Self::Live => "live",
            Self::Voted => "voted",
            Self::Missed => "missed",
            Self::Expired => "expired",
            Self::Unspent => "unspent",
            Self::Revoked => "revoked",
        }
    }
}

/// Go's `wallet.TicketSummary` (`wallet/wallet.go:2840-2844`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketSummary {
    /// Summary of the ticket purchase transaction.
    pub ticket: TransactionSummary,
    /// Summary of the spending vote or revocation, if spent.
    pub spender: Option<TransactionSummary>,
    /// Ticket status at the snapshot tip.
    pub status: TicketStatus,
}

/// Go's `wallet.StakeInfoData` (`wallet/wallet.go:3954-3971`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StakeInfoData {
    /// Main-chain tip height.
    pub block_height: i64,
    /// Cumulative vote subsidy earned by owned voted tickets.
    pub total_subsidy: Amount,
    /// Next required DCP0001 stake difficulty (`0` if DCP0001 is inactive).
    pub sdiff: Amount,
    /// Owned tickets currently in mempool.
    pub own_mempool_tix: u32,
    /// Owned matured unspent tickets.
    pub unspent: u32,
    /// Owned voted tickets.
    pub voted: u32,
    /// Owned revoked tickets.
    pub revoked: u32,
    /// Owned unspent tickets past expiry (populated by `StakeInfo`).
    pub unspent_expired: u32,
    /// Live ticket pool size estimate from tip header.
    pub pool_size: u32,
    /// Network mempool ticket count (populated by `StakeInfoPrecise`).
    pub all_mempool_tix: u32,
    /// Owned immature tickets.
    pub immature: u32,
    /// Owned live tickets (populated by `StakeInfoPrecise`).
    pub live: u32,
    /// Owned missed-and-revoked tickets (populated by `StakeInfoPrecise`).
    pub missed: u32,
    /// Owned expired-and-revoked tickets (populated by `StakeInfoPrecise`).
    pub expired: u32,
}

/// Network mempool ticket count hook for [`Wallet::stake_info_precise`] (Go's
/// `rpc.MempoolCount(ctx, "tickets")`).
pub trait PreciseStakeQuerier: Send + Sync {
    /// Returns the count of tickets currently in the consensus node's mempool.
    fn mempool_ticket_count(&self, ctx: &Ctx) -> Result<u32, AnyError>;
}

/// Live ticket pool query hook for [`Wallet::live_ticket_hashes`] (Go's
/// `wallet.LiveTicketQuerier`, `wallet/tickets.go:18-23`).
pub trait LiveTicketQuerier: Send + Sync {
    /// Returns a boolean per ticket hash indicating whether it is currently in
    /// the consensus node's live ticket pool (`existslivetickets`).
    fn exists_live_tickets(&self, ctx: &Ctx, tickets: &[Hash]) -> Result<Vec<bool>, AnyError>;
}

/// Single-threaded [`HeaderSource`] adapter over a [`TxStore`] read handle.
pub(crate) struct StoreHeaderSource<'a, R: TxRead + ?Sized> {
    tx_store: &'a TxStore,
    r: RefCell<&'a mut R>,
}

impl<'a, R: TxRead + ?Sized> StoreHeaderSource<'a, R> {
    pub(crate) fn new(tx_store: &'a TxStore, r: &'a mut R) -> Self {
        Self {
            tx_store,
            r: RefCell::new(r),
        }
    }
}

impl<R: TxRead + ?Sized> HeaderSource for StoreHeaderSource<'_, R> {
    fn block_in_main_chain(&self, hash: &Hash) -> Result<bool, AnyError> {
        let mut r = self.r.borrow_mut();
        let (in_main, _) = self.tx_store.block_in_main_chain(*r, &Hash32(hash.0))?;
        Ok(in_main)
    }

    fn main_chain_block_hash_for_height(&self, height: i32) -> Result<Hash, AnyError> {
        let mut r = self.r.borrow_mut();
        let h = self
            .tx_store
            .get_main_chain_block_hash_for_height(*r, height)?;
        Ok(Hash(h.0))
    }

    fn block_header(&self, hash: &Hash) -> Result<BlockHeader, AnyError> {
        let mut r = self.r.borrow_mut();
        let raw = self.tx_store.get_block_header(*r, &Hash32(hash.0))?;
        BlockHeader::from_bytes(&raw.0)
            .map(|(h, _)| h)
            .map_err(|err| AnyError::new(err.to_string()))
    }

    fn main_chain_block_header_for_height(&self, height: i32) -> Result<BlockHeader, AnyError> {
        let mut r = self.r.borrow_mut();
        let raw = self
            .tx_store
            .get_main_chain_block_header_for_height(*r, height)?;
        BlockHeader::from_bytes(&raw.0)
            .map(|(h, _)| h)
            .map_err(|err| AnyError::new(err.to_string()))
    }

    fn main_chain_block_header_time_for_height(&self, height: i32) -> Result<i64, AnyError> {
        let mut r = self.r.borrow_mut();
        self.tx_store
            .get_main_chain_block_header_time_for_height(*r, height)
    }
}

/// Deterministic sort order for `ListUnspent` (Go's `sort.Reverse(creditSlice)`
/// with OQ8 (a) / QK-0175 deterministic tie-break by raw tx hash ascending
/// within the same height or unmined receive second):
/// 1. Unmined (`height == -1`) before mined (`height >= 0`).
/// 2. Both unmined: `received` descending; ties by raw tx hash ascending, then
///    `vout` descending (matching Go's reversed `Index < Index` for same tx).
/// 3. Both mined: `height` descending; ties by raw tx hash ascending, then
///    `vout` descending.
fn cmp_unspent_desc(a: &Credit, b: &Credit) -> Ordering {
    if a.outpoint.hash == b.outpoint.hash {
        return b.outpoint.index.cmp(&a.outpoint.index);
    }
    let ah = a.block.block.height;
    let bh = b.block.block.height;
    match (ah == -1, bh == -1) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (true, true) => b
            .received
            .cmp(&a.received)
            .then_with(|| a.outpoint.hash.0.cmp(&b.outpoint.hash.0))
            .then_with(|| b.outpoint.index.cmp(&a.outpoint.index)),
        (false, false) => bh
            .cmp(&ah)
            .then_with(|| a.outpoint.hash.0.cmp(&b.outpoint.hash.0))
            .then_with(|| b.outpoint.index.cmp(&a.outpoint.index)),
    }
}

fn fetch_ticket_details<R: TxRead + ?Sized>(
    w: &Wallet,
    r: &mut R,
    hash: &Hash,
) -> Result<TicketDetails, AnyError> {
    let tx_detail = w.tx_store().tx_details(r, &Hash32(hash.0))?;
    if tx_detail.record.tx_type() != TxType::SStx {
        return Err(e!(format!("{hash} is not a ticket")).into());
    }
    let Some(td) = w.tx_store().ticket_details(r, &tx_detail)? else {
        return Err(e!(format!(
            "missing ticket details while trying to get ticket details for txhash: {hash}"
        ))
        .into());
    };
    Ok(td)
}

fn make_ticket_summary<R: TxRead + StoreRead + ?Sized>(
    r: &mut R,
    w: &Wallet,
    details: &TicketDetails,
    tip_height: i32,
    precise: bool,
) -> TicketSummary {
    let ticket_height = details.ticket.height();
    let ticket_summary = make_tx_summary(r, w, &details.ticket);
    let mut status = if precise {
        TicketStatus::Live
    } else {
        TicketStatus::Unspent
    };
    if ticket_height == -1 {
        status = TicketStatus::Unmined;
    } else if !ticket_matured(w.chain_params(), ticket_height, tip_height) {
        status = TicketStatus::Immature;
    }

    let mut spender_summary = None;
    if let Some(spender) = &details.spender {
        spender_summary = Some(make_tx_summary(r, w, spender));
        match spender.record.tx_type() {
            TxType::SSGen => status = TicketStatus::Voted,
            TxType::SSRtx => {
                let params = w.chain_params();
                let revocation_height = spender.height();
                let expiry_depth =
                    (params.ticket_expiry as i32).wrapping_add(i32::from(params.ticket_maturity));
                let expired = revocation_height.wrapping_sub(ticket_height) >= expiry_depth;
                status = if expired {
                    TicketStatus::Expired
                } else {
                    TicketStatus::Missed
                };
            }
            _ => {}
        }
    }

    TicketSummary {
        ticket: ticket_summary,
        spender: spender_summary,
        status,
    }
}

pub(crate) fn has_voting_authority<R: StoreRead + ?Sized>(
    w: &Wallet,
    r: &mut R,
    ticket_purchase: &MsgTx,
) -> Result<(bool, bool), AnyError> {
    let Some(out) = ticket_purchase.tx_out.first() else {
        return Ok((false, false));
    };
    let (_, addrs) = stdscript::extract_addrs(out.version, &out.pk_script, w.chain_params());
    for a in &addrs {
        let Some(hash160) = a.hash160() else {
            continue;
        };
        if w.manager().exists_hash160(r, hash160)? {
            let have_key = w.manager().have_private_key(r, a)?;
            return Ok((true, have_key));
        }
    }
    Ok((false, false))
}

impl Wallet {
    /// Go's `OutputInfo` (`wallet/utxos.go:64-87`): returns receive time,
    /// output amount, and coinbase flag for `out`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.OutputInfo`.
    pub fn output_info(&self, out: &OutPoint) -> Result<OutputInfo, AnyError> {
        const OP: Op = Op::new("wallet.OutputInfo");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let details = self.tx_store().tx_details(&mut r, &Hash32(out.hash.0))?;
                let msg_tx = details.record.msg_tx();
                let Some(tx_out) = msg_tx.tx_out.get(out.index as usize) else {
                    return Err(e!(format!("transaction has no output {}", out.index)).into());
                };
                Ok(OutputInfo {
                    received: details.record.received(),
                    amount: Amount(tx_out.value),
                    from_coinbase: is_either_coinbase_tx(msg_tx),
                })
            })
            .map_err(wrap(OP))
    }

    /// Go's `UnspentOutput` (`wallet/wallet.go:3323-3332`): returns the
    /// unspent credit for `op`, unwrapped as in Go.
    ///
    /// # Errors
    ///
    /// Propagates [`purse_udb::txstore::TxStore::unspent_output`] unwrapped.
    pub fn unspent_output(&self, op: &OutPoint, include_mempool: bool) -> Result<Credit, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            self.tx_store().unspent_output(&mut r, op, include_mempool)
        })
    }

    /// Returns all unspent credits from the transaction store.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.UnspentOutputs`.
    pub fn unspent_outputs(&self) -> Result<Vec<Credit>, AnyError> {
        const OP: Op = Op::new("wallet.UnspentOutputs");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.tx_store().unspent_outputs(&mut r)
            })
            .map_err(wrap(OP))
    }

    /// Go's `ListUnspent` (`wallet/wallet.go:3477-3667`): lists mature,
    /// unlocked unspent outputs within `[minconf, maxconf]`, optionally
    /// filtered by `addresses` and/or `account_name`.
    ///
    /// Uses deterministic tie-breaking by raw tx hash ascending within the
    /// same height or unmined receive second (OQ8 (a), QK-0175, Rule 3(a)).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ListUnspent`.
    pub fn list_unspent(
        &self,
        minconf: i32,
        maxconf: i32,
        addresses: &HashSet<String>,
        account_name: &[u8],
    ) -> Result<Vec<ListUnspentResult>, AnyError> {
        const OP: Op = Op::new("wallet.ListUnspent");
        let filter_addrs = !addresses.is_empty();
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let mut unspent = self.tx_store().unspent_outputs(&mut r)?;
                unspent.sort_by(cmp_unspent_desc);

                let default_account_name =
                    self.manager().account_name(&mut r, DEFAULT_ACCOUNT_NUM)?;
                let mut results = Vec::new();

                for output in &unspent {
                    let details = self
                        .tx_store()
                        .tx_details(&mut r, &Hash32(output.outpoint.hash.0))?;
                    let out_height = output.block.block.height;
                    let confs = confirms(out_height, tip_height);
                    if confs < minconf || confs > maxconf {
                        continue;
                    }
                    if output.from_coinbase
                        && !coinbase_matured(self.chain_params(), out_height, tip_height)
                    {
                        continue;
                    }

                    match details.record.tx_type() {
                        TxType::SStx => {
                            if output.outpoint.index == 0
                                && !ticket_matured(
                                    self.chain_params(),
                                    details.height(),
                                    tip_height,
                                )
                            {
                                continue;
                            }
                            if output.outpoint.index > 0
                                && output.outpoint.index % 2 == 0
                                && !ticket_change_matured(
                                    self.chain_params(),
                                    details.height(),
                                    tip_height,
                                )
                            {
                                continue;
                            }
                        }
                        TxType::SSGen | TxType::SSRtx => {
                            if !coinbase_matured(self.chain_params(), details.height(), tip_height)
                            {
                                continue;
                            }
                        }
                        TxType::Regular | TxType::TAdd | TxType::TSpend | TxType::TreasuryBase => {}
                    }

                    let out_hash = Hash(output.outpoint.hash.0);
                    if self.locked_outpoint(&out_hash, output.outpoint.index) {
                        continue;
                    }

                    let mut acct_name = default_account_name.clone();
                    let (sc, addrs) = stdscript::extract_addrs(
                        SCRIPT_VERSION_ASSUMED,
                        &output.pk_script,
                        self.chain_params(),
                    );
                    if let Some(first) = addrs.first()
                        && let Ok(acct) = self.manager().addr_account(&mut r, first)
                        && let Ok(name) = self.manager().account_name(&mut r, acct)
                    {
                        acct_name = name;
                    }
                    if !account_name.is_empty() && account_name != acct_name.as_slice() {
                        continue;
                    }
                    if filter_addrs && !addrs.iter().any(|a| addresses.contains(&a.to_string())) {
                        continue;
                    }

                    let mut spendable = false;
                    let mut redeem_script = Vec::new();
                    match sc {
                        ScriptType::PubKeyHashEcdsaSecp256k1
                        | ScriptType::PubKeyEcdsaSecp256k1
                        | ScriptType::StakeGenPubKeyHash
                        | ScriptType::StakeGenScriptHash
                        | ScriptType::StakeRevocationPubKeyHash
                        | ScriptType::StakeRevocationScriptHash
                        | ScriptType::StakeChangePubKeyHash
                        | ScriptType::StakeChangeScriptHash => {
                            spendable = true;
                        }
                        ScriptType::ScriptHash => {
                            spendable = true;
                            if addrs.len() != 1 {
                                return Err(e!(
                                    "invalid address count for pay-to-script-hash output"
                                )
                                .into());
                            }
                            redeem_script = self.manager().redeem_script(&mut r, &addrs[0])?;
                        }
                        ScriptType::MultiSig => {
                            let mut all_owned = true;
                            for a in &addrs {
                                match self.manager().address(&mut r, a) {
                                    Ok(_) => {}
                                    Err(err) if err.is_kind(Kind::NotExist) => {
                                        all_owned = false;
                                        break;
                                    }
                                    Err(err) => return Err(err),
                                }
                            }
                            spendable = all_owned;
                        }
                        _ => {}
                    }
                    spendable = spendable && !addrs.is_empty();

                    let address = addrs.first().map(ToString::to_string).unwrap_or_default();
                    results.push(ListUnspentResult {
                        txid: out_hash,
                        vout: output.outpoint.index,
                        tree: output.outpoint.tree,
                        address,
                        account: acct_name,
                        script_pub_key: output.pk_script.clone(),
                        redeem_script,
                        tx_type: details.record.tx_type(),
                        amount: Amount(output.amount),
                        confirmations: i64::from(confs),
                        spendable,
                    });
                }
                Ok(results)
            })
            .map_err(wrap(OP))
    }

    fn get_ticket_info_inner(
        &self,
        hash: &Hash,
        precise: bool,
    ) -> Result<(TicketSummary, Option<BlockHeader>), AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
            let td = fetch_ticket_details(self, &mut r, hash)?;
            let summary = make_ticket_summary(&mut r, self, &td, tip_height, precise);
            if td.ticket.height() == -1 {
                return Ok((summary, None));
            }
            let raw = self
                .tx_store()
                .get_block_header(&mut r, &td.ticket.block.block.hash)?;
            let (hdr, _) =
                BlockHeader::from_bytes(&raw.0).map_err(|err| AnyError::new(err.to_string()))?;
            Ok((summary, Some(hdr)))
        })
    }

    /// Go's `GetTicketInfo` (`wallet/wallet.go:2995-3035`): returns ticket
    /// summary and optional mining block header (`None` if unmined) in
    /// non-precise (SPV) mode (`TicketStatus::Unspent` for matured unspent).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetTicketInfo`.
    pub fn get_ticket_info(
        &self,
        hash: &Hash,
    ) -> Result<(TicketSummary, Option<BlockHeader>), AnyError> {
        const OP: Op = Op::new("wallet.GetTicketInfo");
        self.get_ticket_info_inner(hash, false).map_err(wrap(OP))
    }

    /// Go's `GetTicketInfoPrecise` (`wallet/wallet.go:2947-2987`): returns
    /// ticket summary and optional mining block header in precise mode
    /// (`TicketStatus::Live` for matured unspent).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetTicketInfoPrecise`.
    pub fn get_ticket_info_precise(
        &self,
        hash: &Hash,
    ) -> Result<(TicketSummary, Option<BlockHeader>), AnyError> {
        const OP: Op = Op::new("wallet.GetTicketInfoPrecise");
        self.get_ticket_info_inner(hash, true).map_err(wrap(OP))
    }

    fn get_tickets_inner(
        &self,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        precise: bool,
        mut f: impl FnMut(Vec<TicketSummary>, Option<BlockHeader>) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
            let (start, end) = self.block_range(&mut r, start_block, end_block)?;
            self.tx_store()
                .range_transactions_with(&mut r, start, end, |r, details| {
                    let mut tickets = Vec::new();
                    for d in details {
                        let td = self.tx_store().ticket_details(r, d).map_err(|err| {
                            AnyError::from(e!(format!(
                                "{err} while trying to get ticket details for txhash: {}",
                                Hash(d.record.hash().0)
                            )))
                        })?;
                        let Some(td) = td else {
                            continue;
                        };
                        tickets.push(make_ticket_summary(r, self, &td, tip_height, precise));
                    }
                    if tickets.is_empty() {
                        return Ok(false);
                    }
                    let header = if details[0].height() == -1 {
                        None
                    } else {
                        let raw = self
                            .tx_store()
                            .get_block_header(r, &details[0].block.block.hash)?;
                        let (hdr, _) = BlockHeader::from_bytes(&raw.0)
                            .map_err(|err| AnyError::new(err.to_string()))?;
                        Some(hdr)
                    };
                    f(tickets, header)
                })
        })
    }

    /// Go's `GetTickets` (`wallet/wallet.go:3176-3231`): iterates blocks with
    /// tickets in `[start_block, end_block]` in non-precise mode.
    ///
    /// Keeps Go's negative-start semantics (OQ7 (a)).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetTickets`.
    pub fn get_tickets(
        &self,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        f: impl FnMut(Vec<TicketSummary>, Option<BlockHeader>) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.GetTickets");
        self.get_tickets_inner(start_block, end_block, false, f)
            .map_err(wrap(OP))
    }

    /// Go's `GetTicketsPrecise` (`wallet/wallet.go:3102-3157`): iterates
    /// blocks with tickets in `[start_block, end_block]` in precise mode.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.GetTicketsPrecise`.
    pub fn get_tickets_precise(
        &self,
        start_block: Option<BlockIdentifier>,
        end_block: Option<BlockIdentifier>,
        f: impl FnMut(Vec<TicketSummary>, Option<BlockHeader>) -> Result<bool, AnyError>,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.GetTicketsPrecise");
        self.get_tickets_inner(start_block, end_block, true, f)
            .map_err(wrap(OP))
    }

    /// Go's `ForUnspentUnexpiredTickets` (`wallet/wallet.go:5705-5747`):
    /// invokes `f` for every owned unspent unexpired ticket (`Live`,
    /// `Immature`, or `Unspent`), collecting any errors returned by `f`.
    ///
    /// Clamps `start_block_num` to `max(0, ...)` on short chains (OQ7 (a),
    /// QK-0198) so it walks forward from genesis instead of backward from
    /// mempool.
    ///
    /// # Errors
    ///
    /// Returns the combined error if `f` or [`Self::get_tickets`] failed.
    pub fn for_unspent_unexpired_tickets(
        &self,
        mut f: impl FnMut(&Hash) -> Result<(), AnyError>,
    ) -> Result<(), AnyError> {
        const REQUIRED_CONFS: i32 = 6 + 2;
        let params = self.chain_params();
        let (_, block_height) = self.main_chain_tip();
        let window = (params.ticket_expiry as i32)
            .wrapping_add(i32::from(params.ticket_maturity))
            .wrapping_sub(REQUIRED_CONFS);
        let start_block_num = block_height.wrapping_sub(window).max(0);

        let mut errs: Vec<AnyError> = Vec::new();
        let res = self.get_tickets(
            Some(BlockIdentifier::from_height(start_block_num)),
            Some(BlockIdentifier::from_height(block_height)),
            |summaries, _| {
                for ts in &summaries {
                    if !matches!(
                        ts.status,
                        TicketStatus::Live | TicketStatus::Immature | TicketStatus::Unspent
                    ) {
                        continue;
                    }
                    if let Err(err) = f(&ts.ticket.hash) {
                        errs.push(err);
                    }
                }
                Ok(false)
            },
        );
        if let Err(err) = res {
            errs.push(err);
        }
        match errs.len() {
            0 => Ok(()),
            1 => Err(errs.remove(0)),
            _ => {
                let joined = errs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                Err(e!(joined).into())
            }
        }
    }

    fn stake_info_inner(&self, precise: bool) -> Result<StakeInfoData, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let (tip_hash32, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
            let mut res = StakeInfoData {
                block_height: i64::from(tip_height),
                ..StakeInfoData::default()
            };

            let raw_tip = self.tx_store().get_block_header(&mut r, &tip_hash32)?;
            let (tip_header, _) = BlockHeader::from_bytes(&raw_tip.0)
                .map_err(|err| AnyError::new(err.to_string()))?;

            if DCP0001.active(tip_height, self.chain_params().net) {
                let src = StoreHeaderSource::new(self.tx_store(), &mut r);
                res.sdiff = self
                    .difficulty_validator()
                    .next_required_dcp0001_pos_difficulty(&src, Some(&tip_header), &[])?;
            }

            let tickets = self.tx_store().iterate_tickets(&mut r)?;
            for ticket in &tickets {
                let (owned, _) = has_voting_authority(self, &mut r, ticket.record.msg_tx())?;
                if !owned {
                    continue;
                }
                if ticket.block.height == -1 {
                    res.own_mempool_tix = res.own_mempool_tix.saturating_add(1);
                    continue;
                }
                if !ticket_matured(self.chain_params(), ticket.block.height, tip_height) {
                    res.immature = res.immature.saturating_add(1);
                    continue;
                }

                if ticket.spender != Hash32::default() {
                    if precise {
                        let spender = self.tx_store().tx_details(&mut r, &ticket.spender)?;
                        let spender_tx = spender.record.msg_tx();
                        if is_ssgen(spender_tx) {
                            res.voted = res.voted.saturating_add(1);
                            if let Some(in0) = spender_tx.tx_in.first() {
                                res.total_subsidy =
                                    Amount(res.total_subsidy.0.wrapping_add(in0.value_in));
                            }
                        } else if is_ssrtx(spender_tx) {
                            res.revoked = res.revoked.saturating_add(1);
                            let params = self.chain_params();
                            let expiry_depth = (params.ticket_expiry as i32)
                                .wrapping_add(i32::from(params.ticket_maturity));
                            let expired =
                                spender.height().wrapping_sub(ticket.block.height) >= expiry_depth;
                            if expired {
                                res.expired = res.expired.saturating_add(1);
                            } else {
                                res.missed = res.missed.saturating_add(1);
                            }
                        } else {
                            return Err(e!(
                                Kind::Io,
                                format!(
                                    "ticket spender {} is neither vote nor revocation",
                                    Hash(ticket.spender.0)
                                )
                            )
                            .into());
                        }
                    } else {
                        let spender_tx = self.tx_store().tx(&mut r, &ticket.spender)?;
                        if is_ssgen(&spender_tx) {
                            res.voted = res.voted.saturating_add(1);
                            if let Some(in0) = spender_tx.tx_in.first() {
                                res.total_subsidy =
                                    Amount(res.total_subsidy.0.wrapping_add(in0.value_in));
                            }
                        } else if is_ssrtx(&spender_tx) {
                            res.revoked = res.revoked.saturating_add(1);
                        } else {
                            return Err(e!(
                                Kind::Io,
                                format!(
                                    "ticket spender {} is neither vote nor revocation",
                                    Hash(ticket.spender.0)
                                )
                            )
                            .into());
                        }
                    }
                    continue;
                }

                res.unspent = res.unspent.saturating_add(1);
                if precise {
                    res.live = res.live.saturating_add(1);
                } else if ticket_expired(self.chain_params(), ticket.block.height, tip_height) {
                    res.unspent_expired = res.unspent_expired.saturating_add(1);
                }
            }

            res.pool_size = tip_header.pool_size;
            Ok(res)
        })
    }

    /// Go's `StakeInfo` (`wallet/wallet.go:4008-4111`): collects staking
    /// statistics for this wallet in SPV/non-precise mode.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.StakeInfo`.
    pub fn stake_info(&self) -> Result<StakeInfoData, AnyError> {
        const OP: Op = Op::new("wallet.StakeInfo");
        self.stake_info_inner(false).map_err(wrap(OP))
    }

    /// Go's `StakeInfoPrecise` (`wallet/wallet.go:4115-4246`): collects
    /// staking statistics for this wallet in precise mode, querying the
    /// network mempool ticket count from `querier`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.StakeInfoPrecise`.
    pub fn stake_info_precise(
        &self,
        ctx: &Ctx,
        querier: &dyn PreciseStakeQuerier,
    ) -> Result<StakeInfoData, AnyError> {
        const OP: Op = Op::new("wallet.StakeInfoPrecise");
        let mut res = self.stake_info_inner(true).map_err(wrap(OP))?;
        res.all_mempool_tix = querier.mempool_ticket_count(ctx).map_err(wrap(OP))?;
        Ok(res)
    }

    /// Go's `LiveTicketHashes` (`wallet/tickets.go:28-93`): returns the hashes
    /// of live (and optionally immature) tickets tracked by the wallet. When
    /// `rpc` is `None` (SPV mode), possibly-live tickets cannot be evaluated
    /// and only immature tickets (when `include_immature` is true) are returned.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.LiveTicketHashes`.
    pub fn live_ticket_hashes(
        &self,
        ctx: &Ctx,
        rpc: Option<&dyn LiveTicketQuerier>,
        include_immature: bool,
    ) -> Result<Vec<Hash>, AnyError> {
        const OP: Op = Op::new("wallet.LiveTicketHashes");
        let mut ticket_hashes = Vec::new();
        let mut maybe_live = Vec::new();

        self.store()
            .view(|tx| -> Result<(), AnyError> {
                let mut r = tx;
                let (_, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let tickets = self.tx_store().iterate_tickets(&mut r)?;
                for ticket in &tickets {
                    if ticket_expired(self.chain_params(), ticket.block.height, tip_height) {
                        continue;
                    }
                    let hash = Hash(ticket.record.hash().0);
                    if !ticket_matured(self.chain_params(), ticket.block.height, tip_height) {
                        if include_immature {
                            ticket_hashes.push(hash);
                        }
                        continue;
                    }
                    maybe_live.push(hash);
                }
                Ok(())
            })
            .map_err(wrap(OP))?;

        let Some(rpc) = rpc else {
            return Ok(ticket_hashes);
        };
        if maybe_live.is_empty() {
            return Ok(ticket_hashes);
        }

        let live = rpc
            .exists_live_tickets(ctx, &maybe_live)
            .map_err(wrap(OP))?;
        for (i, h) in maybe_live.into_iter().enumerate() {
            if live.get(i).copied().unwrap_or(false) {
                ticket_hashes.push(h);
            }
        }
        Ok(ticket_hashes)
    }

    /// Go's `VSPHostForTicket` (`wallet/wallet.go:5670-5684`): returns the VSP
    /// host string associated with `ticket_hash`, or `Kind::NotExist` when the
    /// ticket has no recorded VSP host.
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` if the ticket has no VSP record or empty host.
    pub fn vsp_host_for_ticket(&self, ticket_hash: &Hash) -> Result<String, AnyError> {
        let host = self.store().view(|tx| -> Result<Vec<u8>, AnyError> {
            let mut r = tx;
            purse_udb::vsp::get_vsp_ticket_host(&mut r, &Hash32(ticket_hash.0))
        })?;
        if host.is_empty() {
            return Err(e!(Kind::NotExist).into());
        }
        Ok(String::from_utf8_lossy(&host).into_owned())
    }

    /// Go's `FetchOutput` (`wallet/wallet.go:219-238`): returns the transaction
    /// output at `outpoint` from the wallet's transaction store.
    ///
    /// Unlike Go (which slices `outTx.TxOut[outPoint.Index]` and panics on an
    /// out-of-range index — spec 18 Q-B6 / ADR-0012 Rule 2), an out-of-range
    /// index returns an `Invalid` error.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.FetchOutput`: `Kind::NotExist` when the transaction
    /// is not stored, `Kind::Invalid` when `outpoint.index` is out of range, or
    /// any store error.
    pub fn fetch_output(&self, outpoint: &OutPoint) -> Result<dcroxide_wire::TxOut, AnyError> {
        const OP: Op = Op::new("wallet.FetchOutput");
        self.store()
            .view(|tx| -> Result<dcroxide_wire::TxOut, AnyError> {
                let mut r = tx;
                let out_tx = self.tx_store().tx(&mut r, &Hash32(outpoint.hash.0))?;
                let idx = usize::try_from(outpoint.index).unwrap_or(usize::MAX);
                out_tx.tx_out.get(idx).cloned().ok_or_else(|| {
                    e!(
                        Kind::Invalid,
                        format!(
                            "output index {} out of range for transaction {}",
                            outpoint.index, outpoint.hash
                        )
                    )
                    .into()
                })
            })
            .map_err(wrap(OP))
    }

    /// Go's `CommittedTickets` (`wallet/wallet.go`): filters `tickets` to
    /// stored SStx ticket purchases whose highest-value P2PKH commitment
    /// address belongs to this wallet, returning matching `(hashes, addresses)`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CommittedTickets` on database read failure.
    pub fn committed_tickets(
        &self,
        tickets: &[Hash],
    ) -> Result<(Vec<Hash>, Vec<Address>), AnyError> {
        const OP: Op = Op::new("wallet.CommittedTickets");
        let mut hashes = Vec::with_capacity(tickets.len());
        let mut addresses = Vec::with_capacity(tickets.len());
        let params = self.chain_params();

        self.store()
            .view(|tx| -> Result<(), AnyError> {
                let mut r = tx;
                let log = self.wallet_logger();
                for &v in tickets {
                    let msg_tx = match self.tx_store().tx(&mut r, &Hash32(v.0)) {
                        Ok(tx) => tx,
                        Err(err) if err.is_kind(Kind::NotExist) => continue,
                        Err(err) => {
                            if let Some(l) = &log {
                                l.error(&format!("Failed to load ticket {v}: {err}"));
                            }
                            return Err(err);
                        }
                    };
                    if !is_sstx(&msg_tx) {
                        continue;
                    }
                    let mut best_addr: Option<(Address, [u8; 20])> = None;
                    let mut best_amount = Amount(0);
                    let mut idx = 1usize;
                    while idx < msg_tx.tx_out.len() {
                        let scr = &msg_tx.tx_out[idx].pk_script;
                        let Ok(addr) = addr_from_sstx_pk_scr_commitment(scr, params) else {
                            break;
                        };
                        let Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } = addr else {
                            idx = idx.saturating_add(2);
                            continue;
                        };
                        let Ok(amt) = amount_from_sstx_pk_scr_commitment(scr) else {
                            break;
                        };
                        if amt > best_amount.0 {
                            best_addr = Some((addr, hash));
                            best_amount = Amount(amt);
                        }
                        idx = idx.saturating_add(2);
                    }
                    let Some((addr, hash160)) = best_addr else {
                        continue;
                    };
                    if !self.manager().exists_hash160(&mut r, &hash160)? {
                        continue;
                    }
                    hashes.push(v);
                    addresses.push(addr);
                }
                Ok(())
            })
            .map_err(wrap(OP))?;

        Ok((hashes, addresses))
    }

    /// Go's `UnstableAPI(w).UnspentMultisigCreditsForAddress`: returns all
    /// multisig credits stored for P2SH address `addr` (reproducing `QK-0054`
    /// per Phase 7 OQ7 (a)).
    ///
    /// # Errors
    ///
    /// Propagates `purse_udb::TxStore::unspent_multisig_credits_for_address`.
    pub fn unspent_multisig_credits_for_address(
        &self,
        addr: &dcroxide_txscript::stdaddr::Address,
    ) -> Result<Vec<purse_udb::txstore::MultisigCredit>, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            self.tx_store()
                .unspent_multisig_credits_for_address(&mut r, addr)
        })
    }
}
