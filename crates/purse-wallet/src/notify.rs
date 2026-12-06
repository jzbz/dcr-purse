// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The notification sink: where the wallet hands the notifications Go's
//! `NotificationServer` sends (`wallet/notifications.go`), and
//! [`RecordingSink`], which keeps them.
//!
//! Phase 4 builds only the sending side of the two notifications its
//! paths send (OQ2 (a), decided 2026-11-29). The first is the unmined
//! record path's: `processTransactionRecord` calls Go's
//! `notifyUnminedTransaction(dbtx, details)` with the open database
//! transaction and the new record's details, and here
//! [`NotificationSink::unmined_transaction`] receives both: a [`TxView`]
//! of the write transaction and the same details. Go's server reads its
//! subscribers' `TransactionNotifications` from that transaction
//! (`wallet/notifications.go:225-261`: the transaction summary, whose
//! input accounts `lookupInputAccount` looks up, the unmined hashes and
//! the balances), so the new transaction's hash and credits are in them
//! though nothing has committed (spec 08 section 5.23); a read
//! transaction of the store, a snapshot of the last commit, would see
//! neither. The second is `AbandonTransaction`'s: Go calls
//! `notifyRemovedTransaction(hash)` after its `walletdb.Update` returned
//! (`wallet/wallet.go:5073-5092`), with the abandoned hash alone, and
//! [`NotificationSink::removed_transaction`] receives it after the
//! store's write transaction committed, with no lock held and no view.
//! What the server builds from either is Phase 5's, as are the
//! comparison of the notifications with Go's and spec 08's open
//! questions on delivery (section 13 items 1 to 3).

use std::fmt;
use std::ops::Bound;
use std::sync::{Mutex, MutexGuard, PoisonError};

use dcroxide_chainhash::Hash;
use purse_store::wallet::WalletRecord;
use purse_store::{BirthState, Hash32, Table, TableId, Tip, WriteTx};
use purse_udb::addrmgr::{AccountProperties as UdbAccountProperties, StoreRead};
use purse_udb::txstore::{TxDetails, TxRead};

/// A read-only view of the write transaction a notification is sent in,
/// Go's `walletdb.ReadTx` argument of `notifyUnminedTransaction`: it reads
/// the transaction's uncommitted state, the record being notified
/// included, through the transaction store's [`TxRead`] and the address
/// manager's [`StoreRead`], and cannot write.
///
/// It is not a snapshot ([`StoreRead::is_snapshot`] is false): the
/// transaction may still roll back, so the address manager caches nothing
/// read through it, as for the write transaction itself.
pub struct TxView<'a, 't> {
    tx: &'a mut WriteTx<'t>,
}

impl fmt::Debug for TxView<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TxView").finish_non_exhaustive()
    }
}

impl<'a, 't> TxView<'a, 't> {
    /// The view of `tx`.
    pub fn new(tx: &'a mut WriteTx<'t>) -> TxView<'a, 't> {
        TxView { tx }
    }
}

impl TxRead for TxView<'_, '_> {
    fn get<T: Table>(&mut self, key: &T::Key) -> purse_store::Result<Option<T::Value>> {
        TxRead::get::<T>(&mut *self.tx, key)
    }
    fn contains<T: Table>(&mut self, key: &T::Key) -> purse_store::Result<bool> {
        TxRead::contains::<T>(&mut *self.tx, key)
    }
    fn rows<T: Table>(
        &mut self,
        lo: Bound<&T::Key>,
        hi: Bound<&T::Key>,
        rev: bool,
        limit: usize,
    ) -> purse_store::Result<Vec<(T::Key, T::Value)>> {
        TxRead::rows::<T>(&mut *self.tx, lo, hi, rev, limit)
    }
    fn keys<T: Table>(
        &mut self,
        lo: Bound<&T::Key>,
        hi: Bound<&T::Key>,
        rev: bool,
        limit: usize,
    ) -> purse_store::Result<Vec<T::Key>> {
        TxRead::keys::<T>(&mut *self.tx, lo, hi, rev, limit)
    }
    fn table_is_empty(&mut self, table: TableId) -> purse_store::Result<bool> {
        TxRead::table_is_empty(&mut *self.tx, table)
    }
    fn table_len(&mut self, table: TableId) -> purse_store::Result<u64> {
        TxRead::table_len(&mut *self.tx, table)
    }
    fn tip_row(&mut self) -> purse_store::Result<Option<Tip>> {
        TxRead::tip_row(&mut *self.tx)
    }
    fn birth_row(&mut self) -> purse_store::Result<Option<BirthState>> {
        TxRead::birth_row(&mut *self.tx)
    }
    fn have_cfilters_row(&mut self) -> purse_store::Result<bool> {
        TxRead::have_cfilters_row(&mut *self.tx)
    }
    fn processed_row(&mut self) -> purse_store::Result<Option<Hash32>> {
        TxRead::processed_row(&mut *self.tx)
    }
}

impl StoreRead for TxView<'_, '_> {
    fn wallet_row<R: WalletRecord>(&mut self) -> purse_store::Result<Option<R::Value>> {
        StoreRead::wallet_row::<R>(&mut *self.tx)
    }
    fn get<T: Table>(&mut self, key: &T::Key) -> purse_store::Result<Option<T::Value>> {
        StoreRead::get::<T>(&mut *self.tx, key)
    }
    fn account_numbers(&mut self) -> purse_store::Result<Vec<u32>> {
        StoreRead::account_numbers(&mut *self.tx)
    }
    fn count_prefix<T: Table>(&mut self, prefix: &[u8]) -> purse_store::Result<u64> {
        StoreRead::count_prefix::<T>(&mut *self.tx, prefix)
    }
    fn table_len(&mut self, table: TableId) -> purse_store::Result<u64> {
        StoreRead::table_len(&mut *self.tx, table)
    }
    fn rows_with_prefix<T: Table>(
        &mut self,
        prefix: &[u8],
    ) -> purse_store::Result<Vec<(T::Key, T::Value)>> {
        StoreRead::rows_with_prefix::<T>(&mut *self.tx, prefix)
    }
    fn is_snapshot(&self) -> bool {
        false
    }
}

/// The receiver of the notifications the wallet sends, in two call
/// contexts, each where Go calls its notification server.
///
/// [`unmined_transaction`](Self::unmined_transaction) comes inside the
/// write transaction that recorded the transaction, with the outpoint
/// lock set held (`wallet/chainntfns.go:658-675`). The sink reads that
/// transaction through the [`TxView`] it is passed, with the wallet's
/// [`manager`](crate::Wallet::manager) and
/// [`tx_store`](crate::Wallet::tx_store), as Go's server reads `dbtx`
/// through `w.manager` and `w.txStore`; it must not call the wallet's
/// methods that take the outpoint lock set or begin a store transaction,
/// or it waits for itself. That notification is sent before the
/// transaction commits, so one whose commit then fails has still been
/// sent, as in Go; and the call that sent it can still fail after the
/// commit (Go's `AddTransaction` returns `watchHDAddrs`' error,
/// `:423-427`).
///
/// [`removed_transaction`](Self::removed_transaction) comes after the
/// abandon's write transaction committed, with no lock held and no view
/// (`wallet/wallet.go:5073-5092`); a sink may begin its own store
/// transaction there.
pub trait NotificationSink: Send + Sync {
    /// Go's `notifyUnminedTransaction(dbtx, details)`
    /// (`wallet/notifications.go:225`): an unmined transaction was
    /// recorded. `dbtx` is the view of the write transaction that
    /// recorded it; `details` are the store's details of its unmined
    /// record (`UniqueTxDetails` with no block), read in that transaction.
    fn unmined_transaction(&self, dbtx: &mut TxView<'_, '_>, details: &TxDetails);

    /// Go's `notifyRemovedTransaction(hash)`
    /// (`wallet/notifications.go:574-587`): the wallet removed the
    /// unmined transaction `hash` ([`Wallet::abandon_transaction`](crate::Wallet::abandon_transaction),
    /// after its write transaction committed, with no lock held). Only
    /// the abandoned hash is notified, not the spenders removed with it
    /// (QK-0203). The default does nothing.
    fn removed_transaction(&self, hash: &Hash) {
        let _ = hash;
    }

    /// Go's `notifyAccountProperties(props)`
    /// (`wallet/notifications.go:600`): an account was created, renamed,
    /// or had a single key imported (`NextAccount`, `RenameAccount`,
    /// `ImportPrivateKey`, `ImportPublicKey`), called after the store's
    /// write transaction committed. The default does nothing.
    fn account_properties(&self, props: &UdbAccountProperties) {
        let _ = props;
    }
}

/// One notification a [`RecordingSink`] kept.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[allow(
    clippy::large_enum_variant,
    reason = "a test recorder's entries, kept in a vector; boxing the details would only change the match sites"
)]
pub enum Notification {
    /// [`NotificationSink::unmined_transaction`]'s details.
    UnminedTransaction(TxDetails),
    /// [`NotificationSink::removed_transaction`]'s hash.
    RemovedTransaction(Hash),
    /// [`NotificationSink::account_properties`]'s snapshot.
    AccountProperties(UdbAccountProperties),
}

/// A [`NotificationSink`] that keeps every notification, in the order the
/// wallet sent them.
#[derive(Debug, Default)]
pub struct RecordingSink {
    recorded: Mutex<Vec<Notification>>,
}

impl RecordingSink {
    /// A sink with nothing recorded.
    pub fn new() -> RecordingSink {
        RecordingSink::default()
    }

    fn recorded(&self) -> MutexGuard<'_, Vec<Notification>> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every notification recorded so far.
    pub fn notifications(&self) -> Vec<Notification> {
        self.recorded().clone()
    }

    /// Every notification recorded so far, leaving none.
    pub fn take(&self) -> Vec<Notification> {
        std::mem::take(&mut *self.recorded())
    }
}

/// The recording sink keeps the details only: no notification is built
/// from the transaction before Phase 5.
impl NotificationSink for RecordingSink {
    fn unmined_transaction(&self, _dbtx: &mut TxView<'_, '_>, details: &TxDetails) {
        self.recorded()
            .push(Notification::UnminedTransaction(details.clone()));
    }

    fn removed_transaction(&self, hash: &Hash) {
        self.recorded()
            .push(Notification::RemovedTransaction(*hash));
    }

    fn account_properties(&self, props: &UdbAccountProperties) {
        self.recorded()
            .push(Notification::AccountProperties(props.clone()));
    }
}
