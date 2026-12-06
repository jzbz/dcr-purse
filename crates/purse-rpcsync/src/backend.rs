// Copyright (c) 2023-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `wallet::NetworkBackend` and optional capability trait implementations on
//! [`Syncer`] (`chain/backend.go`, Spec 15 §3.1.1).

use std::collections::BTreeMap;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint};
use purse_ctx::{Cancel, Ctx};
use purse_dcrd_client::{Bitset, GetTxOutResult, MixMessage as RpcMixMessage};
use purse_dcrutil::Amount;
use purse_errors::AnyError;
use purse_wallet::{
    AgendaInfo, DeploymentsQuerier, FilterProof, MixMessage as WalletMixMessage, NetworkBackend,
    PreciseStakeQuerier, RescanSave, UsedAddressesQuerier,
};

use crate::syncer::Syncer;

fn to_rpc_mix_message(msg: &WalletMixMessage) -> RpcMixMessage {
    match msg {
        WalletMixMessage::PairReq(m) => RpcMixMessage::PairReq(m.clone()),
        WalletMixMessage::KeyExchange(m) => RpcMixMessage::KeyExchange(m.clone()),
        WalletMixMessage::Ciphertexts(m) => RpcMixMessage::Ciphertexts(m.clone()),
        WalletMixMessage::SlotReserve(m) => RpcMixMessage::SlotReserve(m.clone()),
        WalletMixMessage::FactoredPoly(m) => RpcMixMessage::FactoredPoly(m.clone()),
        WalletMixMessage::DcNet(m) => RpcMixMessage::DcNet(m.clone()),
        WalletMixMessage::Confirm(m) => RpcMixMessage::Confirm(m.clone()),
        WalletMixMessage::Secrets(m) => RpcMixMessage::Secrets(m.clone()),
    }
}

impl Syncer {
    /// Concrete `dcrd` `gettxout` wrapper (used by JSON-RPC `signrawtransaction`,
    /// `chain/backend.go:72-74`).
    pub fn get_tx_out(
        &self,
        ctx: &Ctx,
        tx_hash: &Hash,
        index: u32,
        tree: i8,
        include_mempool: bool,
    ) -> Result<Option<GetTxOutResult>, AnyError> {
        self.require_rpc()?
            .get_tx_out(ctx, tx_hash, index, tree, include_mempool)
    }

    /// Concrete `dcrd` verbose `getrawtransaction` confirmation height wrapper
    /// (`chain/backend.go:77-79`).
    pub fn get_confirmation_height(&self, ctx: &Ctx, tx_hash: &Hash) -> Result<i32, AnyError> {
        self.require_rpc()?.get_confirmation_height(ctx, tx_hash)
    }

    /// Concrete `dcrd` `existslivetickets` wrapper (`wallet.LiveTicketQuerier`,
    /// `chain/backend.go:82-84`).
    pub fn exists_live_tickets(&self, ctx: &Ctx, tickets: &[Hash]) -> Result<Bitset, AnyError> {
        self.require_rpc()?.exists_live_tickets(ctx, tickets)
    }
}

impl NetworkBackend for Syncer {
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        self.require_rpc()?.blocks(ctx, block_hashes)
    }

    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        let fps = self.require_rpc()?.cfilters_v2(ctx, block_hashes)?;
        Ok(fps
            .into_iter()
            .map(|fp| FilterProof {
                filter: fp.filter,
                proof_index: fp.proof_index,
                proof: fp.proof,
            })
            .collect())
    }

    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.require_rpc()?.publish_transactions(ctx, txs)
    }

    fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[WalletMixMessage]) -> Result<(), AnyError> {
        let rpc_msgs: Vec<RpcMixMessage> = msgs.iter().map(to_rpc_mix_message).collect();
        self.require_rpc()?.publish_mix_messages(ctx, &rpc_msgs)
    }

    fn load_tx_filter(
        &self,
        ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        self.require_rpc()?
            .load_tx_filter(ctx, reload, addrs, outpoints)
    }

    fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        self.require_rpc()?
            .rescan(ctx, blocks, |h, txs| save(h, txs))
    }

    fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError> {
        self.require_rpc()?.stake_difficulty(ctx)
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        self.synced_status()
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel_on(&self.done_ctx)
    }

    fn deployments_querier(&self) -> Option<&dyn DeploymentsQuerier> {
        Some(self)
    }

    fn used_addresses_querier(&self) -> Option<&dyn UsedAddressesQuerier> {
        Some(self)
    }
}

impl DeploymentsQuerier for Syncer {
    fn deployments(&self, ctx: &Ctx) -> Result<BTreeMap<String, AgendaInfo>, AnyError> {
        let info = self.require_rpc()?.get_blockchain_info(ctx)?;
        Ok(info
            .deployments
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    AgendaInfo {
                        status: v.status,
                        since: v.since,
                        start_time: v.starttime,
                        expire_time: v.expiretime,
                    },
                )
            })
            .collect())
    }
}

impl UsedAddressesQuerier for Syncer {
    fn used_addresses(&self, ctx: &Ctx, addrs: &[Address]) -> Result<Vec<bool>, AnyError> {
        let bits = self.require_rpc()?.used_addresses(ctx, addrs)?;
        Ok(bits.to_bools(addrs.len()))
    }
}

impl PreciseStakeQuerier for Syncer {
    fn mempool_ticket_count(&self, ctx: &Ctx) -> Result<u32, AnyError> {
        let n = self.require_rpc()?.mempool_count(ctx, "tickets")?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }
}
