// Copyright (c) 2019-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet StakeShuffle mixing integration (`dcrwallet/wallet/mixing.go`,
//! `wallet/wallet.go:5545-5552`, Spec 13 §3–§6, Phase 11 OQ1–OQ6).
//!
//! Owns the wallet-side [`MixPool`], per-denomination mix semaphores,
//! [`Wallet::run`] lifecycle for [`purse_mixclient::Client`], [`Wallet::mix_output`],
//! [`Wallet::mix_account`], denomination selection, and wire/pool conversions
//! shared by the RPC and SPV mixing hooks.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, Weak};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PrivateKey;
use dcroxide_mixing::{MixBlockChain, PoolError, PoolMessage, max_expiry};
use dcroxide_txscript::sign::{SignatureType, signature_script};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript;
use dcroxide_txscript::{OP_SSTXCHANGE, SIG_HASH_ALL};
use dcroxide_wire::{Message, MsgTx, OutPoint, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e, errorf, opf};
use purse_logging::SubsystemLogger;
use purse_mixclient::{
    Client as MixClient, ClientError, CoinJoin, GenFunc, MixPool, MixWallet, TestHooks,
};
use purse_store::{Hash32, Store};
use purse_txrules::fee_for_serialize_size;
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size_from_script_sizes,
};
use purse_udb::addrmgr::INTERNAL_BRANCH;
use purse_udb::txstore::TxStore;
use zeroize::Zeroizing;

use crate::addresses::{AccountBranchChildUpdates, AddressUpdates, GapPolicy};
use crate::ctx::{Cancel, Ctx};
use crate::network::MixMessage as NetMixMessage;
use crate::secrets::key_bytes;
use crate::select::ProcessRandom;
use crate::wallet::Wallet;

/// Standard StakeShuffle split denominations in atoms, sorted large to small
/// (`wallet/mixing.go:214-225`).
pub const SPLIT_POINTS: [i64; 10] = [
    1 << 36, // 687.19476736 DCR
    1 << 34, // 171.79869184 DCR
    1 << 32, //  42.94967296 DCR
    1 << 30, //  10.73741824 DCR
    1 << 28, //   2.68435456 DCR
    1 << 26, //   0.67108864 DCR
    1 << 24, //   0.16777216 DCR
    1 << 22, //   0.04194304 DCR
    1 << 20, //   0.01048576 DCR
    1 << 18, //   0.00262144 DCR
];

/// Sentinel error returned by [`Wallet::mix_output`] when an output is too
/// small (after fees) for even the smallest denomination (`errNoSplitDenomination`).
pub static ERR_NO_SPLIT_DENOMINATION: LazyLock<AnyError> =
    LazyLock::new(|| AnyError::new("no suitable split denomination"));

/// Sentinel error returned by [`Wallet::mix_output`] when the per-denomination
/// semaphore is full (`errThrottledMixRequest`).
pub static ERR_THROTTLED_MIX_REQUEST: LazyLock<AnyError> =
    LazyLock::new(|| AnyError::new("throttled mix request for split denomination"));

/// Smallest change output worth keeping on a mixed transaction: the fee to
/// spend a single P2PKH input to a single P2PKH output plus the smallest split
/// denomination (`wallet/mixing.go:227-234`).
#[must_use]
pub fn smallest_mix_change(fee_rate: Amount) -> Amount {
    let size = estimate_serialize_size_from_script_sizes(
        &[REDEEM_P2PKH_SIG_SCRIPT_SIZE],
        &[P2PKH_PK_SCRIPT_SIZE],
        0,
    );
    let fee = fee_for_serialize_size(fee_rate, size);
    Amount(
        fee.0
            .wrapping_add(SPLIT_POINTS[SPLIT_POINTS.len().saturating_sub(1)]),
    )
}

/// Denomination selection result for [`Wallet::mix_output`]
/// (`wallet/mixing.go:319-387`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DenomSelection {
    /// Index into [`SPLIT_POINTS`].
    pub split_idx: usize,
    /// Chosen mixed output denomination (atoms).
    pub mix_value: Amount,
    /// Number of mixed outputs (`1..=4`).
    pub count: u32,
    /// Change output value (atoms), or `Amount(0)` when no change is emitted.
    pub change_value: Amount,
}

/// Select the largest standard split denomination `< sdiff` (or the smallest
/// denomination if none is `< sdiff`) and output count `1..=4` that `amount`
/// can fund at `fee_rate` (`wallet/mixing.go:324-383`, Spec 13 §5.2).
#[must_use]
pub fn select_mix_denomination(
    amount: Amount,
    sdiff: Amount,
    fee_rate: Amount,
) -> Option<DenomSelection> {
    let smallest_change = smallest_mix_change(fee_rate);
    let last_idx = SPLIT_POINTS.len().saturating_sub(1);

    for (i, &mix_val_raw) in SPLIT_POINTS.iter().enumerate() {
        let last = i == last_idx;
        let mix_value = Amount(mix_val_raw);
        if !last && mix_value.0 >= sdiff.0 {
            continue;
        }
        if amount.0 < mix_value.0 {
            continue;
        }
        let max_count = amount.0.checked_div(mix_value.0).unwrap_or(0).min(4) as u32;
        let mut count = max_count;
        while count > 0 {
            let total_mixed = mix_value.0.saturating_mul(i64::from(count));
            let rem_value = amount.0.wrapping_sub(total_mixed);
            if rem_value < 0 {
                count = count.saturating_sub(1);
                continue;
            }
            let out_sizes = vec![P2PKH_PK_SCRIPT_SIZE; count as usize];
            let size_with_change = estimate_serialize_size_from_script_sizes(
                &[REDEEM_P2PKH_SIG_SCRIPT_SIZE],
                &out_sizes,
                P2PKH_PK_SCRIPT_SIZE,
            );
            let fee_with_change = fee_for_serialize_size(fee_rate, size_with_change);
            let mut change_value = rem_value.wrapping_sub(fee_with_change.0);
            if last {
                change_value = 0;
            }
            if change_value <= 0 {
                let size_no_change = estimate_serialize_size_from_script_sizes(
                    &[REDEEM_P2PKH_SIG_SCRIPT_SIZE],
                    &out_sizes,
                    0,
                );
                let fee_no_change = fee_for_serialize_size(fee_rate, size_no_change);
                if rem_value < fee_no_change.0 {
                    count = count.saturating_sub(1);
                    continue;
                }
                change_value = 0;
            }
            if change_value < smallest_change.0 {
                change_value = 0;
            }
            return Some(DenomSelection {
                split_idx: i,
                mix_value,
                count,
                change_value: Amount(change_value),
            });
        }
    }
    None
}

/// Per-denomination concurrency semaphores (`wallet/mixing.go:236-246`).
pub(crate) struct MixSemaphores {
    capacity: usize,
    sems: [(Sender<()>, Receiver<()>); 10],
}

impl MixSemaphores {
    pub(crate) fn new(limit: usize) -> Self {
        let sems = std::array::from_fn(|_| bounded(limit));
        Self {
            capacity: limit,
            sems,
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn try_acquire(&self, idx: usize) -> Option<SemPermit> {
        let (tx, rx) = &self.sems[idx];
        tx.try_send(()).ok()?;
        Some(SemPermit { rx: rx.clone() })
    }
}

pub(crate) struct SemPermit {
    rx: Receiver<()>,
}

impl Drop for SemPermit {
    fn drop(&mut self) {
        let _ = self.rx.try_recv();
    }
}

/// [`MixBlockChain`] adapter backed directly by the wallet's store and chain
/// parameters (`wallet/mixing.go:38-49`), avoiding any `Arc<Wallet>` cycle.
#[derive(Clone)]
pub struct WalletMixChain {
    store: Arc<Store>,
    tx_store: TxStore,
    params: Params,
}

impl WalletMixChain {
    pub(crate) fn new(store: Arc<Store>, tx_store: TxStore, params: Params) -> Self {
        Self {
            store,
            tx_store,
            params,
        }
    }
}

impl MixBlockChain for WalletMixChain {
    fn current_tip(&self) -> (Hash, i64) {
        self.store
            .view(|tx| -> Result<(Hash, i64), AnyError> {
                let mut r = tx;
                let (h, height) = self.tx_store.main_chain_tip(&mut r)?;
                Ok((Hash(h.0), i64::from(height)))
            })
            .unwrap_or((Hash::ZERO, 0))
    }

    fn chain_params(&self) -> &Params {
        &self.params
    }
}

/// [`MixWallet`] implementation bridging [`Wallet`] to [`purse_mixclient::Client`]
/// (`wallet/mixing.go:78-169`).
pub struct WalletMixAdapter {
    wallet: Weak<Wallet>,
    mixpool: MixPool<WalletMixChain>,
}

impl WalletMixAdapter {
    fn new(wallet: &Arc<Wallet>) -> Self {
        Self {
            wallet: Arc::downgrade(wallet),
            mixpool: wallet.mixpool.clone(),
        }
    }

    fn upgrade(&self) -> Result<Arc<Wallet>, String> {
        self.wallet
            .upgrade()
            .ok_or_else(|| "wallet closed".to_string())
    }
}

impl MixWallet for WalletMixAdapter {
    type Chain = WalletMixChain;

    fn best_block(&self) -> (u32, Hash) {
        match self.wallet.upgrade() {
            Some(w) => {
                let (hash, height) = w.main_chain_tip();
                (height.max(0) as u32, hash)
            }
            None => (0, Hash::ZERO),
        }
    }

    fn mixpool(&self) -> &MixPool<Self::Chain> {
        &self.mixpool
    }

    fn submit_mix_message(&self, ctx: &Ctx, msg: &PoolMessage) -> Result<(), String> {
        let w = self.upgrade()?;
        w.mixpool
            .accept_message(msg, 0)
            .map_err(|err| err.to_string())?;

        let nb = match w.network_backend() {
            Ok(n) => n,
            Err(err) => {
                let _ = w.mixpool.remove_message(msg);
                return Err(err.to_string());
            }
        };
        let net_msg = pool_message_to_net(msg);
        if let Err(err) = nb.publish_mix_messages(ctx, std::slice::from_ref(&net_msg)) {
            let _ = w.mixpool.remove_message(msg);
            return Err(err.to_string());
        }
        Ok(())
    }

    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String> {
        let w = self.upgrade()?;
        let (_, addrs) = stdscript::extract_addrs(0, prev_script, w.chain_params());
        let [addr] = addrs.as_slice() else {
            return Err("previous output is not P2PKH".to_string());
        };
        if !matches!(addr, Address::PubKeyHashEcdsaSecp256k1V0 { .. }) {
            return Err("previous output is not P2PKH".to_string());
        }
        let key = w
            .store()
            .view(|dbtx| -> Result<Zeroizing<Vec<u8>>, AnyError> {
                let mut r = dbtx;
                let priv_key = w.manager().private_key(&mut r, addr)?;
                Ok(Zeroizing::new(key_bytes(&priv_key)))
            })
            .map_err(|err| err.to_string())?;
        let sig_script = signature_script(
            tx,
            index,
            prev_script,
            SIG_HASH_ALL,
            &key,
            SignatureType::EcdsaSecp256k1,
            true,
        )
        .map_err(|err| format!("sign.SignatureScript: {err}"))?;
        tx.tx_in[index].signature_script = sig_script;
        Ok(())
    }

    fn publish_transaction(&self, ctx: &Ctx, tx: &MsgTx) -> Result<(), String> {
        let w = self.upgrade()?;
        let nb = w.network_backend().map_err(|err| err.to_string())?;
        if let Err(err) = w.publish_transaction(ctx, tx, &*nb) {
            if let Some(l) = w.wallet_logger() {
                l.error(&format!("Failed to publish mix transaction: {err}"));
            }
            return Err(err.to_string());
        }
        Ok(())
    }
}

/// Convert a [`PoolMessage`] into the wallet's [`NetMixMessage`].
#[must_use]
pub fn pool_message_to_net(msg: &PoolMessage) -> NetMixMessage {
    match msg {
        PoolMessage::PR(m) => NetMixMessage::PairReq(m.clone()),
        PoolMessage::KE(m) => NetMixMessage::KeyExchange(m.clone()),
        PoolMessage::CT(m) => NetMixMessage::Ciphertexts(m.clone()),
        PoolMessage::SR(m) => NetMixMessage::SlotReserve(m.clone()),
        PoolMessage::FP(m) => NetMixMessage::FactoredPoly(m.clone()),
        PoolMessage::DC(m) => NetMixMessage::DcNet(m.clone()),
        PoolMessage::CM(m) => NetMixMessage::Confirm(m.clone()),
        PoolMessage::RS(m) => NetMixMessage::Secrets(m.clone()),
    }
}

/// Convert a wallet [`NetMixMessage`] into a [`PoolMessage`].
#[must_use]
pub fn net_to_pool_message(msg: NetMixMessage) -> PoolMessage {
    match msg {
        NetMixMessage::PairReq(m) => PoolMessage::PR(m),
        NetMixMessage::KeyExchange(m) => PoolMessage::KE(m),
        NetMixMessage::Ciphertexts(m) => PoolMessage::CT(m),
        NetMixMessage::SlotReserve(m) => PoolMessage::SR(m),
        NetMixMessage::FactoredPoly(m) => PoolMessage::FP(m),
        NetMixMessage::DcNet(m) => PoolMessage::DC(m),
        NetMixMessage::Confirm(m) => PoolMessage::CM(m),
        NetMixMessage::Secrets(m) => PoolMessage::RS(m),
    }
}

/// Convert a [`PoolMessage`] into a P2P wire [`Message`].
#[must_use]
pub fn pool_message_to_wire(msg: PoolMessage) -> Message {
    match msg {
        PoolMessage::PR(m) => Message::MixPairReq(m),
        PoolMessage::KE(m) => Message::MixKeyExchange(m),
        PoolMessage::CT(m) => Message::MixCiphertexts(m),
        PoolMessage::SR(m) => Message::MixSlotReserve(m),
        PoolMessage::FP(m) => Message::MixFactoredPoly(m),
        PoolMessage::DC(m) => Message::MixDCNet(m),
        PoolMessage::CM(m) => Message::MixConfirm(m),
        PoolMessage::RS(m) => Message::MixSecrets(m),
    }
}

/// Convert a P2P wire [`Message`] into a [`PoolMessage`], or `None` if it is
/// not one of the eight mixing messages.
#[must_use]
pub fn wire_to_pool_message(msg: &Message) -> Option<PoolMessage> {
    match msg {
        Message::MixPairReq(m) => Some(PoolMessage::PR(m.clone())),
        Message::MixKeyExchange(m) => Some(PoolMessage::KE(m.clone())),
        Message::MixCiphertexts(m) => Some(PoolMessage::CT(m.clone())),
        Message::MixSlotReserve(m) => Some(PoolMessage::SR(m.clone())),
        Message::MixFactoredPoly(m) => Some(PoolMessage::FP(m.clone())),
        Message::MixDCNet(m) => Some(PoolMessage::DC(m.clone())),
        Message::MixConfirm(m) => Some(PoolMessage::CM(m.clone())),
        Message::MixSecrets(m) => Some(PoolMessage::RS(m.clone())),
        _ => None,
    }
}

struct CancelGuard(Option<Cancel>);
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            c.cancel();
        }
    }
}

struct OutpointUnlockGuard<'a> {
    wallet: &'a Wallet,
    outpoint: (Hash, u32),
}

impl Drop for OutpointUnlockGuard<'_> {
    fn drop(&mut self) {
        self.wallet
            .unlock_outpoint(&self.outpoint.0, self.outpoint.1);
    }
}

struct MixClientClearGuard<'a> {
    wallet: &'a Wallet,
}

impl Drop for MixClientClearGuard<'_> {
    fn drop(&mut self) {
        *self
            .wallet
            .mix_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Wallet {
    /// Attach the `MIXC` subsystem logger used by [`Wallet::run`]'s mixing client.
    pub fn set_mixc_logger(&self, logger: SubsystemLogger) {
        *self.mixc_log.lock().unwrap_or_else(PoisonError::into_inner) = Some(logger);
    }

    /// Install test hooks forwarded into [`Wallet::run`]'s mixing client (for
    /// deterministic wallet-level mixing tests).
    pub fn set_mix_test_hooks(&self, hooks: TestHooks) {
        *self
            .mix_test_hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hooks);
    }

    /// Override the mixed-ticket trickle delay range `(min, span)` for fast
    /// deterministic tests (default in production: `(20s, 40s)`).
    pub fn set_mix_trickle_override(&self, range: Option<(Duration, Duration)>) {
        *self
            .mix_trickle_override
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = range;
    }

    pub(crate) fn mix_trickle_range(&self) -> (Duration, Duration) {
        self.mix_trickle_override
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or((Duration::from_secs(20), Duration::from_secs(40)))
    }

    /// Access to the wallet's [`MixPool`].
    #[must_use]
    pub fn mixpool(&self) -> &MixPool<WalletMixChain> {
        &self.mixpool
    }

    /// Run background wallet tasks (`wallet.Run`, `wallet/wallet.go:5545-5552`).
    ///
    /// When `mixing_enabled()` is true, starts the StakeShuffle mixing client
    /// and blocks until `ctx` is canceled (returning `Ok(())` on normal
    /// cancellation/stop, or an error on fatal failure). When mixing is
    /// disabled, returns `Ok(())` immediately.
    pub fn run(self: &Arc<Self>, ctx: &Ctx) -> Result<(), AnyError> {
        if !self.mixing_enabled() {
            return Ok(());
        }
        let adapter = Arc::new(WalletMixAdapter::new(self));
        let client = MixClient::new(adapter);
        if let Some(logger) = self
            .mixc_log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            client.set_logger(logger);
        }
        if let Some(hooks) = self
            .mix_test_hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            client.set_test_hooks(hooks);
        }

        *self
            .mix_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&client));
        let _clear = MixClientClearGuard { wallet: self };

        match client.run(ctx) {
            Ok(()) | Err(ClientError::Stopping) | Err(ClientError::Canceled) => Ok(()),
            Err(err) => Err(AnyError::new(err.to_string())),
        }
    }

    /// Query the wallet's mixpool for a message by hash (`wallet.MixMessage`,
    /// `wallet/mixing.go:34-36`). Falls back to recently removed messages so
    /// SPV `getdata` replies succeed during session teardown grace.
    pub fn mix_message(&self, hash: &Hash) -> Result<PoolMessage, PoolError> {
        match self.mixpool.message(hash) {
            Ok(m) => Ok(m),
            Err(PoolError::MessageNotFound) => self
                .mixpool
                .recent_message(hash)
                .ok_or(PoolError::MessageNotFound),
            Err(err) => Err(err),
        }
    }

    /// Accept a mixing message from the local/RPC source (`0`)
    /// (`wallet.AcceptMixMessage`, `wallet/mixing.go:563-570`).
    pub fn accept_mix_message(&self, msg: &PoolMessage) -> Result<(), PoolError> {
        self.accept_mix_message_by_source(msg, 0)
    }

    /// Accept a mixing message attributed to `source`
    /// (`wallet.AcceptMixMessageBySource`, `wallet/mixing.go:574-581`).
    pub fn accept_mix_message_by_source(
        &self,
        msg: &PoolMessage,
        source: u64,
    ) -> Result<(), PoolError> {
        self.mixpool.accept_message(msg, source).map(|_| ())
    }

    /// Notify the running mixing client of the latest tip height for expiry at
    /// the next epoch tick (`wallet.expireMixMessages`, `wallet/mixing.go:583-589`).
    pub(crate) fn expire_mix_messages(&self, height: u32) {
        let client = self
            .mix_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(c) = client {
            c.expire_messages(height);
        }
    }

    /// Compute PR expiry height for a new mixing request
    /// (`wallet.dicemixExpiry`, `wallet/mixing.go:171-174`).
    #[must_use]
    pub fn dicemix_expiry(&self) -> u32 {
        let (_, height) = self.main_chain_tip();
        max_expiry(height.max(0) as u32, self.chain_params()).wrapping_sub(2)
    }

    /// Construct a [`GenFunc`] deriving fresh P2PKH HASH160s on
    /// `(account, branch)` under `GapPolicy::Ignore` (`wallet.makeGen`,
    /// `wallet/mixing.go:51-75`).
    pub(crate) fn make_gen(self: &Arc<Self>, ctx: Ctx, account: u32, branch: u32) -> GenFunc {
        const OP: Op = Op::new("gen");
        let w = Arc::clone(self);
        Box::new(move |mcount: u32| {
            let mut out = Vec::with_capacity(mcount as usize);
            let mut updates = AccountBranchChildUpdates::default();
            for _ in 0..mcount {
                let xaddr = w
                    .next_address(
                        &ctx,
                        &OP,
                        &mut AddressUpdates::Deferred(&mut updates),
                        &[],
                        account,
                        branch,
                        GapPolicy::Ignore,
                    )
                    .map_err(|err| err.to_string())?;
                let Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } = xaddr.address() else {
                    return Err("address does not have Hash160 method".to_string());
                };
                out.push(*hash);
            }
            updates.update_db(&w, None).map_err(|err| err.to_string())?;
            Ok(out)
        })
    }

    /// Look up the P2PKH private key for `prev_script` and add the input +
    /// Schnorr UTXO ownership proof to `cj` (`wallet.addCoinJoinInput`,
    /// `wallet/mixing.go:180-211`).
    pub(crate) fn add_coinjoin_input(
        &self,
        cj: &mut CoinJoin,
        out_point: OutPoint,
        value_in: i64,
        prev_script: &[u8],
        _prev_script_version: u16,
    ) -> Result<(), AnyError> {
        let (_, addrs) = stdscript::extract_addrs(0, prev_script, self.chain_params());
        let [addr] = addrs.as_slice() else {
            return Err(e!(Kind::Invalid, "previous output is not P2PKH").into());
        };
        if !matches!(addr, Address::PubKeyHashEcdsaSecp256k1V0 { .. }) {
            return Err(e!(Kind::Invalid, "previous output is not P2PKH").into());
        }
        let key = self
            .store()
            .view(|dbtx| -> Result<Zeroizing<Vec<u8>>, AnyError> {
                let mut r = dbtx;
                let priv_key = self.manager().private_key(&mut r, addr)?;
                Ok(Zeroizing::new(key_bytes(&priv_key)))
            })?;
        let key_arr: Zeroizing<[u8; 32]> = Zeroizing::new(
            key.as_slice()
                .try_into()
                .map_err(|_| AnyError::from(e!(Kind::Invalid, "invalid secp256k1 key length")))?,
        );
        let secp_priv = PrivateKey::from_bytes(&key_arr)
            .ok_or_else(|| AnyError::from(e!(Kind::Invalid, "invalid secp256k1 private key")))?;
        cj.add_input(out_point, value_in, prev_script, &secp_priv)
            .map_err(|err| AnyError::new(err.to_string()))
    }

    /// Submit `cj` to the running StakeShuffle mixing client (`wallet.dicemix`,
    /// `wallet/mixing.go:591-597`).
    pub(crate) fn dicemix(&self, ctx: &Ctx, cj: &mut CoinJoin) -> Result<(), AnyError> {
        let client = self
            .mix_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| AnyError::from(e!(Kind::Invalid, "mixing client is not running")))?;
        client.dicemix(ctx, cj).map_err(|err| match err {
            ClientError::Canceled => ctx.err().unwrap_or_else(|| AnyError::new(err.to_string())),
            other => AnyError::new(other.to_string()),
        })
    }

    /// Mix a single UTXO into standard denominations under the current ticket
    /// price (`wallet.MixOutput`, `wallet/mixing.go:256-441`).
    pub fn mix_output(
        self: &Arc<Self>,
        ctx: &Ctx,
        output: &OutPoint,
        change_account: u32,
        mix_account: u32,
        mix_branch: u32,
    ) -> Result<(), AnyError> {
        let op = opf!("wallet.MixOutput({output})");
        if !self.mixing_enabled() {
            return Err(e!(op, Kind::Invalid, "wallet mixing support is disabled").into());
        }

        let nb = self.network_backend()?;
        let (wrapped_ctx, cancel) = nb.wrap_context(ctx);
        let _cancel_guard = CancelGuard(Some(cancel));

        let sdiff = self
            .next_stake_difficulty()
            .map_err(|err| AnyError::from(e!(op.clone(), err)))?;

        // Lock outpoint and fetch previous output script/value under lockedOutpointMu.
        let (prev_script, prev_script_version, amount) = {
            let mut locked = self.outpoints();
            if locked.contains(&(output.hash, output.index)) {
                return Err(e!(op, errorf!("output {output} already locked")).into());
            }
            let out_res = self
                .store()
                .view(|dbtx| -> Result<(Vec<u8>, u16, Amount), AnyError> {
                    let mut r = dbtx;
                    let details = self.tx_store().tx_details(&mut r, &Hash32(output.hash.0))?;
                    let Some(tx_out) = details.record.msg_tx().tx_out.get(output.index as usize)
                    else {
                        return Err(e!(
                            op.clone(),
                            Kind::Invalid,
                            format!(
                                "index out of range: index:{} txouts:{}",
                                output.index,
                                details.record.msg_tx().tx_out.len()
                            )
                        )
                        .into());
                    };
                    Ok((
                        tx_out.pk_script.clone(),
                        tx_out.version,
                        Amount(tx_out.value),
                    ))
                })
                .map_err(|err| AnyError::from(e!(op.clone(), err)))?;
            locked.insert((output.hash, output.index));
            out_res
        };
        let _unlock_guard = OutpointUnlockGuard {
            wallet: self,
            outpoint: (output.hash, output.index),
        };

        let fee_rate = self.relay_fee();
        let Some(sel) = select_mix_denomination(amount, sdiff, fee_rate) else {
            return Err(e!(
                op,
                errorf!("output {output} ({amount}): {}", *ERR_NO_SPLIT_DENOMINATION)
            )
            .into());
        };

        if let Some(cancel_err) = wrapped_ctx.err() {
            return Err(e!(op, cancel_err).into());
        }
        let Some(_permit) = self.mix_sems.try_acquire(sel.split_idx) else {
            return Err(ERR_THROTTLED_MIX_REQUEST.clone());
        };

        let change = if sel.change_value.0 > 0 {
            let mut updates = AccountBranchChildUpdates::default();
            let addr = self
                .next_address(
                    &wrapped_ctx,
                    &op,
                    &mut AddressUpdates::Deferred(&mut updates),
                    &[],
                    change_account,
                    INTERNAL_BRANCH,
                    GapPolicy::Ignore,
                )
                .map_err(|err| AnyError::from(e!(op.clone(), err)))?;
            let (version, pk_script) = addr.payment_script();
            updates.update_db(self, None)?;
            Some(TxOut {
                value: sel.change_value.0,
                version,
                pk_script,
            })
        } else {
            None
        };

        let gen_fn = self.make_gen(wrapped_ctx.clone(), mix_account, mix_branch);
        let expires = self.dicemix_expiry();
        let mut cj = CoinJoin::new(gen_fn, change, sel.mix_value.0, expires, sel.count);
        self.add_coinjoin_input(
            &mut cj,
            *output,
            amount.0,
            &prev_script,
            prev_script_version,
        )
        .map_err(|err| AnyError::from(e!(op.clone(), err)))?;

        if let Some(l) = self.wallet_logger() {
            l.info(&format!("Mixing output {output} ({amount})"));
        }

        self.dicemix(&wrapped_ctx, &mut cj)
            .map_err(|err| AnyError::from(e!(op.clone(), err)))?;

        let cj_hash = cj.tx_hash();
        if let Some(l) = self.wallet_logger() {
            l.info(&format!(
                "Completed CoinShuffle++ mix of output {output} in transaction {cj_hash}"
            ));
        }
        Ok(())
    }

    /// Mix eligible outputs of `change_account` concurrently into standard
    /// denominations for `(mix_account, mix_branch)` (`wallet.MixAccount`,
    /// `wallet/mixing.go:449-512`).
    pub fn mix_account(
        self: &Arc<Self>,
        ctx: &Ctx,
        change_account: u32,
        mix_account: u32,
        mix_branch: u32,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.MixAccount");
        if !self.mixing_enabled() {
            return Err(e!(OP, Kind::Invalid, "wallet mixing support is disabled").into());
        }

        let (_, tip_height) = self.main_chain_tip();
        let credits = {
            let locked = self.outpoints();
            let min_amount = Amount(SPLIT_POINTS[SPLIT_POINTS.len().saturating_sub(1)]);
            let max_results =
                i64::try_from(self.mix_sems.capacity().saturating_mul(SPLIT_POINTS.len()))
                    .unwrap_or(i64::MAX);
            self.store()
                .view(|dbtx| {
                    let mut r = dbtx;
                    self.find_eligible_outputs_amount_locked(
                        &mut r,
                        &locked,
                        change_account,
                        2,
                        Amount(0),
                        tip_height,
                        min_amount,
                        max_results,
                        &mut ProcessRandom,
                    )
                })
                .map_err(|err| AnyError::from(e!(OP, err)))?
        };

        // OQ5 (a) / Spec 13 Q16: exclude OP_SSTXCHANGE outputs from automatic
        // MixAccount selection. Upstream dcrd/mixing mixpool.validatePairRequest
        // only accepts utxo.Opcode in {0, OP_SSGEN, OP_SSRTX, OP_TGEN}; an
        // OP_SSTXCHANGE UTXO is rejected with bannable ErrInvalidUTXOProof.
        let credits: Vec<_> = credits
            .into_iter()
            .filter(|c| c.prev_out.pk_script.first().copied() != Some(OP_SSTXCHANGE))
            .collect();

        if credits.is_empty() {
            if let Some(l) = self.wallet_logger() {
                l.debug(&format!(
                    "Account {change_account} has no outputs eligible for mixing"
                ));
            }
            return Ok(());
        }

        let success = AtomicU32::new(0);
        let first_err: std::sync::Mutex<Option<AnyError>> = std::sync::Mutex::new(None);
        let total = credits.len();

        thread::scope(|s| {
            for credit in &credits {
                let op_ref = credit.outpoint;
                let w = Arc::clone(self);
                let success_ref = &success;
                let err_ref = &first_err;
                s.spawn(move || {
                    match w.mix_output(ctx, &op_ref, change_account, mix_account, mix_branch) {
                        Ok(()) => {
                            success_ref.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(err) => {
                            let text = err.to_string();
                            if text.contains(&ERR_NO_SPLIT_DENOMINATION.to_string()) {
                                if let Some(l) = w.wallet_logger() {
                                    l.debug(&format!(
                                        "Unable to mix output for account {change_account}: {err}"
                                    ));
                                }
                            } else if err.is(&ERR_THROTTLED_MIX_REQUEST) {
                                if let Some(l) = w.wallet_logger() {
                                    l.debug(&format!(
                                        "Temporarily skipped output {op_ref} during account {change_account} mix: {err}"
                                    ));
                                }
                            } else {
                                let mut g = err_ref
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                if g.is_none() {
                                    *g = Some(err);
                                }
                            }
                        }
                    }
                });
            }
        });

        if let Some(l) = self.wallet_logger() {
            l.debug(&format!(
                "Mixed {} of {total} selected outputs of account {change_account}",
                success.load(Ordering::Relaxed)
            ));
        }

        if let Some(err) = first_err
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return Err(e!(OP, err).into());
        }
        Ok(())
    }
}
