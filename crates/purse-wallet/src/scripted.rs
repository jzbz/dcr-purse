// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! [`ScriptedBackend`]: a [`NetworkBackend`] for tests and for the
//! operation-script runner, which records what the wallet asks of the
//! network and answers from a script.
//!
//! Brief Phase 4 asks for "the `NetworkBackend` trait with a scripted fake
//! implementation"; Go's oracle runner installs a recording backend of the
//! same behaviour through `SetNetworkBackend`, so the two runners can
//! compare what each wallet published and which filter loads it made.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};

use crate::ctx::{Cancel, Ctx};
use crate::network::{
    AgendaInfo, DeploymentsQuerier, FilterProof, MixMessage, NetworkBackend, RescanSave,
};

/// The text of the error a [`ScriptedBackend`] returns for a call no
/// script can answer: `Blocks`, `CFiltersV2`, `Rescan` and
/// `PublishMixMessages`. The error's operation names the method
/// (`scriptedBackend.Blocks`, ...), and it has no kind.
pub const NOT_SCRIPTED_TEXT: &str = "not scripted";

/// An error a script makes a call return: [`e!`]`(kind, text)`, which
/// renders as the kind's text, `: ` and `text` (`text` alone for
/// [`Kind::Other`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptedError {
    /// The error's kind.
    pub kind: Kind,
    /// The error's text.
    pub text: String,
}

impl ScriptedError {
    /// The error of `kind` with `text`.
    pub fn new(kind: Kind, text: impl Into<String>) -> ScriptedError {
        ScriptedError {
            kind,
            text: text.into(),
        }
    }

    /// The wallet-wide error it stands for.
    pub fn to_error(&self) -> AnyError {
        e!(self.kind, self.text.as_str()).into()
    }
}

/// One recorded `LoadTxFilter` call: the reload flag, the addresses in
/// their string encoding and the outpoints as (hash, index, tree), each in
/// the order the wallet passed them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilterLoad {
    /// Whether the call cleared the filter first.
    pub reload: bool,
    /// The addresses, encoded.
    pub addrs: Vec<String>,
    /// The outpoints.
    pub outpoints: Vec<(Hash, u32, i8)>,
}

#[derive(Debug, Default)]
struct Recorded {
    published: Vec<Vec<MsgTx>>,
    filter_loads: Vec<FilterLoad>,
    publish_results: VecDeque<Result<(), ScriptedError>>,
    load_results: VecDeque<Result<(), ScriptedError>>,
    stake_difficulty_results: VecDeque<Result<Amount, ScriptedError>>,
    cfilters_v2_results: VecDeque<Result<Vec<FilterProof>, ScriptedError>>,
    synced: (bool, i32),
}

/// A recording [`NetworkBackend`] answering from a script.
///
/// - `PublishTransactions` records each call's transactions, calls in
///   order, then answers with the next scripted result
///   ([`script_publish`](Self::script_publish)), `Ok` when none is left.
///   A call that fails is recorded too.
/// - `LoadTxFilter` records each call as a [`FilterLoad`] and answers like
///   `PublishTransactions` ([`script_load_tx_filter`](Self::script_load_tx_filter)).
///   Go's wallet loads filters from parallel tasks (`watchHDAddrs`), so
///   the order of the calls is not reproducible and only their multiset
///   is meant to be compared: [`filter_loads`](Self::filter_loads)
///   returns them sorted.
/// - `StakeDifficulty` answers the next scripted result, `Ok(0)` when none
///   is left, and `Synced` the scripted pair, `(false, 0)` until set, as
///   upstream's `mockNetwork` answers both.
/// - `Blocks`, `CFiltersV2`, `Rescan` and `PublishMixMessages` fail with
///   [`NOT_SCRIPTED_TEXT`]: no script carries blocks, filters or mixing
///   messages yet.
/// - `WrapContext` derives a cancellable child of the caller's context;
///   the backend never disconnects.
/// - It is a deployments querier only when made with
///   [`with_deployments`](Self::with_deployments).
///
/// Every call but `Synced` and `WrapContext` made with a cancelled
/// context returns the context's error and records nothing, as the Go
/// oracle runner's recording backend does.
#[derive(Debug, Default)]
pub struct ScriptedBackend {
    recorded: Mutex<Recorded>,
    deployments: Option<BTreeMap<String, AgendaInfo>>,
}

impl ScriptedBackend {
    /// A backend with nothing scripted and nothing recorded.
    pub fn new() -> ScriptedBackend {
        ScriptedBackend::default()
    }

    /// A backend that is also a deployments querier, reporting
    /// `deployments`.
    pub fn with_deployments(deployments: BTreeMap<String, AgendaInfo>) -> ScriptedBackend {
        ScriptedBackend {
            recorded: Mutex::default(),
            deployments: Some(deployments),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the result of a later `PublishTransactions` call.
    pub fn script_publish(&self, result: Result<(), ScriptedError>) {
        self.lock().publish_results.push_back(result);
    }

    /// Queues the result of a later `LoadTxFilter` call.
    pub fn script_load_tx_filter(&self, result: Result<(), ScriptedError>) {
        self.lock().load_results.push_back(result);
    }

    /// Queues the result of a later `StakeDifficulty` call.
    pub fn script_stake_difficulty(&self, result: Result<Amount, ScriptedError>) {
        self.lock().stake_difficulty_results.push_back(result);
    }

    /// Queues the result of a later `CFiltersV2` call.
    pub fn script_cfilters_v2(&self, result: Result<Vec<FilterProof>, ScriptedError>) {
        self.lock().cfilters_v2_results.push_back(result);
    }

    /// Sets what `Synced` answers.
    pub fn set_synced(&self, synced: bool, target_height: i32) {
        self.lock().synced = (synced, target_height);
    }

    /// The transactions of every `PublishTransactions` call, calls in
    /// order.
    pub fn published(&self) -> Vec<Vec<MsgTx>> {
        self.lock().published.clone()
    }

    /// Every recorded `LoadTxFilter` call, sorted (the multiset of calls).
    pub fn filter_loads(&self) -> Vec<FilterLoad> {
        let mut v = self.lock().filter_loads.clone();
        v.sort();
        v
    }
}

fn not_scripted(op: &'static str) -> AnyError {
    e!(Op::new(op), NOT_SCRIPTED_TEXT).into()
}

fn live(ctx: &Ctx) -> Result<(), AnyError> {
    match ctx.err() {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

impl NetworkBackend for ScriptedBackend {
    fn blocks(&self, ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        live(ctx)?;
        Err(not_scripted("scriptedBackend.Blocks"))
    }

    fn cfilters_v2(&self, ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        live(ctx)?;
        match self.lock().cfilters_v2_results.pop_front() {
            Some(Ok(v)) => Ok(v),
            Some(Err(err)) => Err(err.to_error()),
            None => Err(not_scripted("scriptedBackend.CFiltersV2")),
        }
    }

    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        live(ctx)?;
        let mut r = self.lock();
        r.published.push(txs.to_vec());
        match r.publish_results.pop_front() {
            None | Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(e.to_error()),
        }
    }

    fn publish_mix_messages(&self, ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        live(ctx)?;
        Err(not_scripted("scriptedBackend.PublishMixMessages"))
    }

    fn load_tx_filter(
        &self,
        ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        live(ctx)?;
        let mut r = self.lock();
        r.filter_loads.push(FilterLoad {
            reload,
            addrs: addrs.iter().map(Address::encode).collect(),
            outpoints: outpoints
                .iter()
                .map(|op| (op.hash, op.index, op.tree))
                .collect(),
        });
        match r.load_results.pop_front() {
            None | Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(e.to_error()),
        }
    }

    fn rescan(
        &self,
        ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        live(ctx)?;
        Err(not_scripted("scriptedBackend.Rescan"))
    }

    fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError> {
        live(ctx)?;
        match self.lock().stake_difficulty_results.pop_front() {
            None => Ok(Amount(0)),
            Some(r) => r.map_err(|e| e.to_error()),
        }
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        self.lock().synced
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }

    fn deployments_querier(&self) -> Option<&dyn DeploymentsQuerier> {
        self.deployments
            .as_ref()
            .map(|_| self as &dyn DeploymentsQuerier)
    }
}

impl DeploymentsQuerier for ScriptedBackend {
    fn deployments(&self, ctx: &Ctx) -> Result<BTreeMap<String, AgendaInfo>, AnyError> {
        live(ctx)?;
        Ok(self.deployments.clone().unwrap_or_default())
    }
}
