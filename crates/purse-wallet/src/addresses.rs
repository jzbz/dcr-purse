// Copyright (c) 2017-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The address buffers and address issuance (`wallet/addresses.go`): the
//! per-account [`AddressBuffer`]s built at open (`wallet/wallet.go:
//! 5455-5494`), `nextAddress` with its three [`GapPolicy`]s and the
//! database update that records each issued child (`UpdateDB`), the
//! exported issuers, the readers of the buffers and of the address
//! manager, the change sources, and the derivation helpers.
//!
//! # Lock order
//!
//! Every site that holds both takes the store's write transaction before
//! the address-buffer lock, the order dcrwallet documents in `nextAddress`
//! (QK-0255; ADR-0008 open point 2). A read transaction may be open while
//! the lock is held (the deferred updates of the change sources), as in
//! Go.
//!
//! # Persistence of the last returned child (OQ4 (b), QK-0253)
//!
//! [`AccountBranchChildUpdates::update_db`] records each issued child's
//! address rows (`SyncAccountToAddrIndex`) and raises the branch's last
//! returned child (`MarkReturnedChildIndex`) in the same write
//! transaction. dcrwallet at the pin makes the first write only, since
//! upstream commit bea91d63 removed the second, so after a restart it
//! issues again the addresses it handed out but saw no payment to, and it
//! leaves unwatched the ones issued under the ignore policy past the
//! database's bound (QK-0792). The divergence is recorded in
//! `docs/PARITY.md` (`purse-wallet`).

use std::collections::HashMap;
use std::sync::{MutexGuard, PoisonError};

use dcroxide_chaincfg::Params;
use dcroxide_txscript::stdaddr::{Address, hash160};
use dcroxide_txscript::{
    OP_CHECKSIG, OP_DATA_20, OP_DATA_30, OP_DUP, OP_EQUAL, OP_EQUALVERIFY, OP_HASH160, OP_RETURN,
    OP_SSGEN, OP_SSRTX, OP_SSTX, OP_SSTXCHANGE,
};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_store::WriteTx;
use purse_txauthor::ChangeSource;
use purse_txrules::txsizes::{P2PKH_PK_SCRIPT_SIZE, P2PKH_PK_TREASURY_SCRIPT_SIZE};
use purse_udb::Manager;
use purse_udb::addrmgr::{
    DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH, IMPORTED_ADDR_ACCOUNT, INTERNAL_BRANCH, ManagedAddress,
    StoreRead, is_imported_voting,
};

use crate::ctx::Ctx;
use crate::wallet::Wallet;

/// Go's `DefaultGapLimit`: the unused address gap limit BIP0044 defines.
pub const DEFAULT_GAP_LIMIT: u32 = 20;

/// Go's `DefaultAccountGapLimit`: how many accounts may be created in a
/// row without any of them being used.
pub const DEFAULT_ACCOUNT_GAP_LIMIT: i64 = 10;

/// What the issuers do when issuing the next address would pass the gap
/// limit (Go's `gapPolicy`, chosen with `WithGapPolicyError`,
/// `WithGapPolicyIgnore` and `WithGapPolicyWrap`). Go's zero value, and
/// the default, is [`GapPolicy::Error`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GapPolicy {
    /// Fail with kind `Policy`.
    #[default]
    Error,
    /// Issue the next address anyway, loading each new run of `gap_limit`
    /// addresses into the network backend's filter when one is set.
    Ignore,
    /// Start again at the child after the branch's last used one.
    Wrap,
}

/// Go's `AccountKind`: the purpose and type of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountKind {
    /// `AccountKindBIP0044`: an account derived from the wallet seed.
    Bip0044,
    /// `AccountKindImported`: the account of single imported keys and
    /// scripts.
    Imported,
    /// `AccountKindImportedXpub`: an account created from an imported
    /// extended key (or an imported voting account).
    ImportedXpub,
}

impl AccountKind {
    /// The kind Go's `KnownAddress` gives an account number.
    pub fn of_account(account: u32) -> AccountKind {
        match account.cmp(&IMPORTED_ADDR_ACCOUNT) {
            std::cmp::Ordering::Less => AccountKind::Bip0044,
            std::cmp::Ordering::Equal => AccountKind::Imported,
            std::cmp::Ordering::Greater => AccountKind::ImportedXpub,
        }
    }
}

/// One branch's issuance state (Go's `addressBuffer`), less the branch's
/// extended public key.
///
/// `cursor` is added to `last_used + 1` to give the next child; like Go's
/// it is not moved back after a failure, so it may name children past the
/// last returned child the database records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BranchCursor {
    /// The branch's last used child, `0xFFFFFFFF` when none.
    pub last_used: u32,
    /// The distance from `last_used + 1` to the next child issued.
    pub cursor: u32,
    /// The last child the network filter was loaded with.
    pub last_watched: u32,
}

/// Go's `addressBuffer`.
#[derive(Clone, Debug)]
pub(crate) struct AddressBuffer {
    pub(crate) branch_xpub: ExtendedKey,
    pub(crate) state: BranchCursor,
}

/// Go's `bip0044AccountData`.
#[derive(Clone, Debug)]
pub(crate) struct AccountData {
    pub(crate) ext: AddressBuffer,
    pub(crate) int: AddressBuffer,
}

impl AccountData {
    fn branch_mut(&mut self, branch: u32) -> Option<&mut AddressBuffer> {
        match branch {
            EXTERNAL_BRANCH => Some(&mut self.ext),
            INTERNAL_BRANCH => Some(&mut self.int),
            _ => None,
        }
    }
}

/// The wallet's address buffers, keyed by account (Go's `addressBuffers`
/// under `addressBuffersMu`).
pub(crate) type Buffers = HashMap<u32, AccountData>;

/// Builds the buffers of every BIP0044 account and every imported xpub or
/// voting account, as Go's `Open` does (`wallet/wallet.go:5446-5494`),
/// the cursor at each branch's last returned child minus its last used
/// one.
pub(crate) fn load_buffers<S: StoreRead + ?Sized>(
    manager: &Manager,
    tx: &mut S,
) -> Result<Buffers, AnyError> {
    let last_acct = manager.last_account(tx)?;
    let last_imported = manager.last_imported_account(tx)?;
    let mut buffers = Buffers::new();
    let accounts = (0..=last_acct).chain(IMPORTED_ADDR_ACCOUNT.saturating_add(1)..=last_imported);
    for acct in accounts {
        // An account number of 0x7FFFFFFF only comes from the first range
        // when the last account is the reserved one, which no account
        // number can be (MaxAccountNum is 0x7FFFFFFE).
        let xpub = manager.account_extended_pub_key(tx, acct)?;
        let (ext, int) = derive_branches(&xpub).map_err(AnyError::foreign)?;
        let props = manager.account_properties(tx, acct)?;
        buffers.insert(
            acct,
            AccountData {
                ext: AddressBuffer {
                    branch_xpub: ext,
                    state: BranchCursor {
                        last_used: props.last_used_external_index,
                        cursor: props
                            .last_returned_external_index
                            .wrapping_sub(props.last_used_external_index),
                        last_watched: 0,
                    },
                },
                int: AddressBuffer {
                    branch_xpub: int,
                    state: BranchCursor {
                        last_used: props.last_used_internal_index,
                        cursor: props
                            .last_returned_internal_index
                            .wrapping_sub(props.last_used_internal_index),
                        last_watched: 0,
                    },
                },
            },
        );
    }
    Ok(buffers)
}

/// An address issued from an account's extended public key (Go's
/// `xpubAddress`): a version 0 P2PKH (ECDSA secp256k1) address with the
/// account, branch and child it was derived at, its account's name and
/// its public key.
///
/// Go's `xpubAddress` keeps the account's extended key and derives the
/// public key again each time `PubKey` is called, panicking on an error
/// that cannot happen for a path the address was built from (spec 10
/// quirk 37); here the key is kept when the address is built, so there is
/// no failure path (ADR-0012 Rule 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XpubAddress {
    address: Address,
    hash: [u8; 20],
    pub_key: Vec<u8>,
    account_name: Vec<u8>,
    account: u32,
    branch: u32,
    child: u32,
}

impl std::fmt::Display for XpubAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.address.encode())
    }
}

fn p2pkh_script(hash: &[u8; 20]) -> Vec<u8> {
    let mut s = Vec::with_capacity(25);
    s.extend_from_slice(&[OP_DUP, OP_HASH160, OP_DATA_20]);
    s.extend_from_slice(hash);
    s.extend_from_slice(&[OP_EQUALVERIFY, OP_CHECKSIG]);
    s
}

fn tagged_p2pkh_script(tag: u8, hash: &[u8; 20]) -> Vec<u8> {
    let mut s = Vec::with_capacity(26);
    s.push(tag);
    s.extend_from_slice(&p2pkh_script(hash));
    s
}

impl XpubAddress {
    /// The address.
    pub fn address(&self) -> &Address {
        &self.address
    }

    /// Go's `PaymentScript`: script version 0 and the P2PKH script.
    pub fn payment_script(&self) -> (u16, Vec<u8>) {
        (0, p2pkh_script(&self.hash))
    }

    /// Go's `ScriptLen`: `txsizes.P2PKHPkScriptSize`, 25.
    pub fn script_len(&self) -> i64 {
        P2PKH_PK_SCRIPT_SIZE
    }

    /// Go's `AccountName`: the name the issuer read for the account, empty
    /// when it could not be read and for [`Wallet::address_at_idx`]'s
    /// addresses, which Go builds without one.
    pub fn account_name(&self) -> &[u8] {
        &self.account_name
    }

    /// Go's `AccountKind`: [`AccountKind::ImportedXpub`] for an account
    /// above the reserved imported account, [`AccountKind::Bip0044`]
    /// otherwise.
    pub fn account_kind(&self) -> AccountKind {
        if self.account > IMPORTED_ADDR_ACCOUNT {
            AccountKind::ImportedXpub
        } else {
            AccountKind::Bip0044
        }
    }

    /// Go's `Path`: the account (0 for an account above the reserved
    /// imported account), the branch and the child.
    pub fn path(&self) -> (u32, u32, u32) {
        let account = if self.account > IMPORTED_ADDR_ACCOUNT {
            0
        } else {
            self.account
        };
        (account, self.branch, self.child)
    }

    /// The account number the address was issued from, as the wallet keys
    /// it (Go's unexported `account` field).
    pub fn account(&self) -> u32 {
        self.account
    }

    /// Go's `PubKey`: the 33-byte compressed public key.
    pub fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    /// Go's `PubKeyHash`: the key's HASH160.
    pub fn pub_key_hash(&self) -> &[u8; 20] {
        &self.hash
    }

    /// Go's `voteRights`: the ticket's `OP_SSTX`-tagged P2PKH script and
    /// version 0.
    pub fn vote_rights(&self) -> (Vec<u8>, u16) {
        (tagged_p2pkh_script(OP_SSTX, &self.hash), 0)
    }

    /// Go's `ticketChange`: the `OP_SSTXCHANGE`-tagged P2PKH script.
    pub fn ticket_change(&self) -> (Vec<u8>, u16) {
        (tagged_p2pkh_script(OP_SSTXCHANGE, &self.hash), 0)
    }

    /// Go's `rewardCommitment`: `OP_RETURN`, a 30-byte push of the hash,
    /// the amount (8 bytes) and the fee limits (2 bytes), little-endian.
    pub fn reward_commitment(&self, amount: Amount, limits: u16) -> (Vec<u8>, u16) {
        let mut s = Vec::with_capacity(32);
        s.extend_from_slice(&[OP_RETURN, OP_DATA_30]);
        s.extend_from_slice(&self.hash);
        s.extend_from_slice(&amount.0.to_le_bytes());
        s.extend_from_slice(&limits.to_le_bytes());
        (s, 0)
    }

    /// Go's `payVoteCommitment`: the `OP_SSGEN`-tagged P2PKH script.
    pub fn pay_vote_commitment(&self) -> (Vec<u8>, u16) {
        (tagged_p2pkh_script(OP_SSGEN, &self.hash), 0)
    }

    /// Go's `payRevokeCommitment`: the `OP_SSRTX`-tagged P2PKH script.
    pub fn pay_revoke_commitment(&self) -> (Vec<u8>, u16) {
        (tagged_p2pkh_script(OP_SSRTX, &self.hash), 0)
    }
}

/// An address the address manager records (Go's `KnownAddress`, with the
/// three wrappers of `wrapManagedAddress`: `managedP2PKHAddress` for an
/// imported key, `managedBIP0044Address` for a derived key and
/// `managedP2SHAddress` for an imported script).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownAddress {
    managed: ManagedAddress,
    account_name: Vec<u8>,
    kind: AccountKind,
}

impl std::fmt::Display for KnownAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.managed.address().encode())
    }
}

impl KnownAddress {
    /// The address manager's record of the address.
    pub fn managed(&self) -> &ManagedAddress {
        &self.managed
    }

    /// The address.
    pub fn address(&self) -> &Address {
        self.managed.address()
    }

    /// Go's `PaymentScript`: version 0 and the P2PKH script of the key's
    /// HASH160, or the P2SH script of the script's.
    pub fn payment_script(&self) -> (u16, Vec<u8>) {
        let hash = self.managed.addr_hash();
        match &self.managed {
            ManagedAddress::PubKey { .. } => (0, p2pkh_script(&hash)),
            ManagedAddress::Script { .. } => {
                let mut s = Vec::with_capacity(23);
                s.extend_from_slice(&[OP_HASH160, OP_DATA_20]);
                s.extend_from_slice(&hash);
                s.push(OP_EQUAL);
                (0, s)
            }
        }
    }

    /// Go's `ScriptLen`: 25 for a P2PKH address, 23 for a P2SH one.
    pub fn script_len(&self) -> i64 {
        match &self.managed {
            ManagedAddress::PubKey { .. } => P2PKH_PK_SCRIPT_SIZE,
            ManagedAddress::Script { .. } => 23,
        }
    }

    /// Go's `AccountName`.
    pub fn account_name(&self) -> &[u8] {
        &self.account_name
    }

    /// Go's `AccountKind`.
    pub fn account_kind(&self) -> AccountKind {
        self.kind
    }

    /// Go's `PubKeyHashAddress.PubKey`: the public key of a P2PKH address.
    pub fn pub_key(&self) -> Option<&[u8]> {
        self.managed.pub_key()
    }

    /// Go's `PubKeyHashAddress.PubKeyHash`: the HASH160 of a P2PKH
    /// address's key.
    pub fn pub_key_hash(&self) -> Option<[u8; 20]> {
        match &self.managed {
            ManagedAddress::PubKey { .. } => Some(self.managed.addr_hash()),
            ManagedAddress::Script { .. } => None,
        }
    }

    /// Go's `BIP0044Address.Path`, for a derived key of an account that is
    /// not the imported one: the account (0 unless the account is a
    /// BIP0044 one), the branch and the child.
    pub fn path(&self) -> Option<(u32, u32, u32)> {
        match &self.managed {
            ManagedAddress::PubKey {
                account,
                index,
                internal,
                ..
            } if self.kind != AccountKind::Imported => {
                let account = if self.kind == AccountKind::Bip0044 {
                    *account
                } else {
                    0
                };
                Some((account, u32::from(*internal), *index))
            }
            _ => None,
        }
    }

    /// Go's `P2SHAddress.RedeemScript`: the script and its version.
    pub fn redeem_script(&self) -> Option<(u16, &[u8])> {
        self.managed.redeem_script()
    }
}

/// One issued child to record (Go's `accountBranchChild`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountBranchChild {
    /// The account.
    pub account: u32,
    /// The branch.
    pub branch: u32,
    /// The child.
    pub child: u32,
}

/// Issued children whose database update was deferred (Go's
/// `accountBranchChildUpdates`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountBranchChildUpdates(pub Vec<AccountBranchChild>);

impl AccountBranchChildUpdates {
    /// Whether nothing is to be recorded.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Go's `UpdateDB`: records each child's address rows
    /// ([`Manager::sync_account_to_addr_index`]) and raises its branch's
    /// last returned child ([`Manager::mark_returned_child_index`]), in
    /// `tx`, or in a write transaction of its own when `tx` is `None`.
    /// Nothing is done when there is nothing to record.
    ///
    /// The second write is OQ4 (b) (QK-0253): dcrwallet at the pin makes
    /// the first only.
    ///
    /// # Errors
    ///
    /// The address manager's and the store's, unwrapped, as in Go.
    pub fn update_db(&self, w: &Wallet, tx: Option<&mut WriteTx<'_>>) -> Result<(), AnyError> {
        if self.0.is_empty() {
            return Ok(());
        }
        match tx {
            Some(tx) => self.write(w.manager(), tx),
            None => w
                .store()
                .update(|tx| -> Result<(), AnyError> { self.write(w.manager(), tx) }),
        }
    }

    fn write(&self, manager: &Manager, tx: &mut WriteTx<'_>) -> Result<(), AnyError> {
        for u in &self.0 {
            manager.sync_account_to_addr_index(tx, u.account, u.child, u.branch)?;
            manager.mark_returned_child_index(tx, u.account, u.branch, u.child)?;
        }
        Ok(())
    }
}

/// Where the issuers record an issued child: Go's `nextAddress` takes a
/// slice of deferred updates, an open write transaction, or neither.
/// Go's fourth combination, both, is an error of kind `Bug` there and
/// cannot be expressed here (ADR-0012 Rule 4).
pub enum AddressUpdates<'a, 'tx> {
    /// Neither: the issuer opens a write transaction before taking the
    /// address-buffer lock and records the child in it.
    Own,
    /// Appended here, for the caller to record later
    /// ([`AccountBranchChildUpdates::update_db`]).
    Deferred(&'a mut AccountBranchChildUpdates),
    /// Recorded in the caller's open write transaction.
    Tx(&'a mut WriteTx<'tx>),
}

impl std::fmt::Debug for AddressUpdates<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AddressUpdates::Own => f.write_str("Own"),
            AddressUpdates::Deferred(u) => f.debug_tuple("Deferred").field(u).finish(),
            AddressUpdates::Tx(_) => f.write_str("Tx(..)"),
        }
    }
}

/// Go's `deriveChildAddresses`: the P2PKH addresses of `count` children
/// of `key` from `start`, skipping invalid children. Indexes wrap as Go's
/// 32-bit sums do.
///
/// # Errors
///
/// hdkeychain's for a child other than an invalid one (a hardened index
/// of a public key).
pub fn derive_child_addresses(
    key: &ExtendedKey,
    start: u32,
    count: u32,
    params: &Params,
) -> Result<Vec<Address>, purse_hdkeychain::Error> {
    let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(4096));
    let mut deriver = key.public_child_deriver();
    for i in 0..count {
        match deriver.child_pub_key(start.wrapping_add(i)) {
            Ok(pub_key) => out.push(Address::PubKeyHashEcdsaSecp256k1V0 {
                net_id: params.pub_key_hash_addr_id,
                hash: hash160(&pub_key),
            }),
            Err(purse_hdkeychain::Error::InvalidChild) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

/// Go's `deriveChildAddress`: the P2PKH address of child `child` of
/// `key`.
///
/// # Errors
///
/// hdkeychain's, an invalid child included.
pub fn derive_child_address(
    key: &ExtendedKey,
    child: u32,
    params: &Params,
) -> Result<Address, purse_hdkeychain::Error> {
    Ok(hd_to_address(&key.child(child)?, params))
}

/// Go's `deriveBranches`: the external and internal branch keys of an
/// account key.
///
/// # Errors
///
/// hdkeychain's.
pub fn derive_branches(
    acct_xpub: &ExtendedKey,
) -> Result<(ExtendedKey, ExtendedKey), purse_hdkeychain::Error> {
    Ok((
        acct_xpub.child(EXTERNAL_BRANCH)?,
        acct_xpub.child(INTERNAL_BRANCH)?,
    ))
}

/// dcrwallet's `compat.HD2Address`: the version 0 P2PKH address of the
/// key's compressed public key.
pub fn hd_to_address(key: &ExtendedKey, params: &Params) -> Address {
    Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: hash160(key.serialized_pub_key()),
    }
}

fn wrap_op(op: &Op) -> impl Fn(AnyError) -> AnyError + '_ {
    move |err| e!(op, err).into()
}

fn bad_branch(op: &Op) -> AnyError {
    e!(
        op,
        Kind::Invalid,
        "branch must be external (0) or internal (1)"
    )
    .into()
}

impl Wallet {
    pub(crate) fn buffers(&self) -> MutexGuard<'_, Buffers> {
        self.address_buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The issuance state of an account's external and internal branches,
    /// in that order, or `None` for an account without address buffers.
    /// Go's tests read the buffers directly (`TestAccountIndexes`); this
    /// is that view.
    pub fn address_buffer_state(&self, account: u32) -> Option<[BranchCursor; 2]> {
        self.buffers()
            .get(&account)
            .map(|ad| [ad.ext.state, ad.int.state])
    }

    /// Go's `AccountName` (`wallet/wallet.go:2099-2112`): the name of an
    /// account, in one read transaction.
    ///
    /// # Errors
    ///
    /// The address manager's (`item does not exist: no account <n>`) and
    /// the store's, wrapped in the operation `wallet.AccountName`.
    pub fn account_name(&self, account: u32) -> Result<Vec<u8>, AnyError> {
        const OP: Op = Op::new("wallet.AccountName");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().account_name(&mut r, account)
            })
            .map_err(wrap_op(&OP))
    }

    /// Go's `notVotingAcct`: fails for an imported voting account, which
    /// must not receive funds.
    fn not_voting_acct(&self, op: &Op, account: u32) -> Result<(), AnyError> {
        let account_type = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                Ok(self
                    .manager()
                    .account_properties(&mut r, account)?
                    .account_type)
            })
            .map_err(wrap_op(op))?;
        if is_imported_voting(account_type) {
            return Err(e!(
                op,
                Kind::Invalid,
                "cannot use voting accounts for normal transactions"
            )
            .into());
        }
        Ok(())
    }

    /// Go's `nextAddress` (`wallet/addresses.go:505-649`): issues the next
    /// address of an account branch under `policy`, recording the child
    /// as `updates` says.
    ///
    /// The cursor is advanced in memory before the child is recorded and
    /// is not moved back if recording or the commit fails, as in Go (spec
    /// 10, N6).
    ///
    /// # Errors
    ///
    /// Go's, wrapped in `op` unless said otherwise: a store failure
    /// opening or committing the transaction, unwrapped (Go wraps a
    /// failure to open it); a cancelled `ctx`, unwrapped; no buffers for
    /// the account, `item does not exist: account <n>`; a branch other
    /// than 0 or 1, kind `Invalid`; the gap limit reached under the error
    /// policy, kind `Policy`, `generating next address violates the unused
    /// address gap limit policy`; under the ignore policy with a gap limit
    /// of 0, kind `Policy`, `the ignore gap policy cannot be used with a
    /// gap limit of 0`, where Go divides by zero (QK-0270, ADR-0012 Rule
    /// 2); the backend's `LoadTxFilter` failure, unwrapped; a branch past
    /// its last child, `account <n> branch <b> exhausted`; hdkeychain's;
    /// recording in the caller's transaction; with [`AddressUpdates::Own`],
    /// the recording's error unwrapped.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's nextAddress takes the same arguments"
    )]
    pub(crate) fn next_address(
        &self,
        ctx: &Ctx,
        op: &Op,
        updates: &mut AddressUpdates<'_, '_>,
        account_name: &[u8],
        account: u32,
        branch: u32,
        policy: GapPolicy,
    ) -> Result<XpubAddress, AnyError> {
        match updates {
            AddressUpdates::Own => self.store().update(|tx| -> Result<_, AnyError> {
                let mut deferred = AccountBranchChildUpdates::default();
                let addr = self.next_address_locked(
                    ctx,
                    op,
                    &mut AddressUpdates::Deferred(&mut deferred),
                    account_name,
                    account,
                    branch,
                    policy,
                )?;
                deferred.update_db(self, Some(tx))?;
                Ok(addr)
            }),
            other => {
                self.next_address_locked(ctx, op, other, account_name, account, branch, policy)
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Go's nextAddress takes the same arguments"
    )]
    fn next_address_locked(
        &self,
        ctx: &Ctx,
        op: &Op,
        updates: &mut AddressUpdates<'_, '_>,
        account_name: &[u8],
        account: u32,
        branch: u32,
        policy: GapPolicy,
    ) -> Result<XpubAddress, AnyError> {
        let gap_limit = self.gap_limit();
        let mut buffers = self.buffers();
        let Some(ad) = buffers.get_mut(&account) else {
            return Err(e!(op, Kind::NotExist, format!("account {account}")).into());
        };
        let Some(alb) = ad.branch_mut(branch) else {
            return Err(bad_branch(op));
        };
        loop {
            if let Some(err) = ctx.err() {
                return Err(err);
            }
            if alb.state.cursor >= gap_limit {
                match policy {
                    GapPolicy::Error => {
                        return Err(e!(
                            op,
                            Kind::Policy,
                            "generating next address violates the unused address gap limit policy"
                        )
                        .into());
                    }
                    GapPolicy::Ignore => {
                        // Go: `alb.cursor%w.gapLimit`, a division by zero
                        // for a gap limit of 0 (QK-0270).
                        let Some(rem) = alb.state.cursor.checked_rem(gap_limit) else {
                            return Err(e!(
                                op,
                                Kind::Policy,
                                "the ignore gap policy cannot be used with a gap limit of 0"
                            )
                            .into());
                        };
                        if rem == 0
                            && let Ok(n) = self.network_backend()
                        {
                            let start = alb
                                .state
                                .last_used
                                .wrapping_add(1)
                                .wrapping_add(alb.state.cursor);
                            let addrs = derive_child_addresses(
                                &alb.branch_xpub,
                                start,
                                gap_limit,
                                self.chain_params(),
                            )
                            .map_err(|err| AnyError::from(e!(op, AnyError::foreign(err))))?;
                            n.load_tx_filter(ctx, false, &addrs, &[])?;
                        }
                    }
                    GapPolicy::Wrap => alb.state.cursor = 0,
                }
            }

            let child_index = alb
                .state
                .last_used
                .wrapping_add(1)
                .wrapping_add(alb.state.cursor);
            if child_index >= HARDENED_KEY_START {
                return Err(e!(op, format!("account {account} branch {branch} exhausted")).into());
            }
            let child = match alb.branch_xpub.child(child_index) {
                Ok(c) => c,
                Err(purse_hdkeychain::Error::InvalidChild) => {
                    alb.state.cursor = alb.state.cursor.wrapping_add(1);
                    continue;
                }
                Err(err) => return Err(e!(op, AnyError::foreign(err)).into()),
            };
            let record = AccountBranchChild {
                account,
                branch,
                child: child_index,
            };
            match updates {
                AddressUpdates::Deferred(list) => list.0.push(record),
                AddressUpdates::Tx(tx) => AccountBranchChildUpdates(vec![record])
                    .update_db(self, Some(&mut **tx))
                    .map_err(wrap_op(op))?,
                // `next_address` turns `Own` into `Deferred`.
                AddressUpdates::Own => {
                    return Err(e!(op, Kind::Bug, "no method to update DB with addresses").into());
                }
            }
            alb.state.cursor = alb.state.cursor.wrapping_add(1);
            let hash = hash160(child.serialized_pub_key());
            return Ok(XpubAddress {
                address: Address::PubKeyHashEcdsaSecp256k1V0 {
                    net_id: self.chain_params().pub_key_hash_addr_id,
                    hash,
                },
                hash,
                pub_key: child.serialized_pub_key().to_vec(),
                account_name: account_name.to_vec(),
                account,
                branch,
                child: child_index,
            });
        }
    }

    /// The name Go's issuers read for an account, ignoring an error
    /// (`accountName, _ := w.AccountName(ctx, account)`).
    fn account_name_or_empty(&self, account: u32) -> Vec<u8> {
        self.account_name(account).unwrap_or_default()
    }

    /// Go's `NewExternalAddress` (`wallet/addresses.go:749-760`): issues
    /// the next external address of `account` under `policy`, recording
    /// the child in a write transaction of its own.
    ///
    /// # Errors
    ///
    /// Wrapped in the operation `wallet.NewExternalAddress`: reading the
    /// account's properties (no such account); an imported voting
    /// account, kind `Invalid`, `cannot use voting accounts for normal
    /// transactions`; then `nextAddress`'s (see
    /// [`AddressUpdates`] and the crate documentation).
    pub fn new_external_address(
        &self,
        ctx: &Ctx,
        account: u32,
        policy: GapPolicy,
    ) -> Result<XpubAddress, AnyError> {
        const OP: Op = Op::new("wallet.NewExternalAddress");
        self.not_voting_acct(&OP, account)?;
        let name = self.account_name_or_empty(account);
        self.next_address(
            ctx,
            &OP,
            &mut AddressUpdates::Own,
            &name,
            account,
            EXTERNAL_BRANCH,
            policy,
        )
    }

    /// Go's `NewInternalAddress` (`wallet/addresses.go:763-774`): as
    /// [`new_external_address`](Self::new_external_address) on the
    /// internal branch, the operation `wallet.NewInternalAddress`.
    ///
    /// # Errors
    ///
    /// As [`new_external_address`](Self::new_external_address)'s.
    pub fn new_internal_address(
        &self,
        ctx: &Ctx,
        account: u32,
        policy: GapPolicy,
    ) -> Result<XpubAddress, AnyError> {
        const OP: Op = Op::new("wallet.NewInternalAddress");
        self.not_voting_acct(&OP, account)?;
        let name = self.account_name_or_empty(account);
        self.next_address(
            ctx,
            &OP,
            &mut AddressUpdates::Own,
            &name,
            account,
            INTERNAL_BRANCH,
            policy,
        )
    }

    /// Go's `newChangeAddress` (`wallet/addresses.go:795-811`): refuses an
    /// imported voting account, issues from account 0 for the imported
    /// account (which cannot derive addresses), on the internal branch.
    ///
    /// # Errors
    ///
    /// As [`new_external_address`](Self::new_external_address)'s, wrapped
    /// in `op`.
    pub fn new_change_address_with(
        &self,
        ctx: &Ctx,
        op: &Op,
        updates: &mut AddressUpdates<'_, '_>,
        account_name: &[u8],
        account: u32,
        policy: GapPolicy,
    ) -> Result<XpubAddress, AnyError> {
        self.not_voting_acct(op, account)?;
        let account = if account == IMPORTED_ADDR_ACCOUNT {
            DEFAULT_ACCOUNT_NUM
        } else {
            account
        };
        self.next_address(
            ctx,
            op,
            updates,
            account_name,
            account,
            INTERNAL_BRANCH,
            policy,
        )
    }

    /// Go's `NewChangeAddress` (`wallet/addresses.go:813-822`): an internal
    /// address under the wrap policy, from account 0 for the imported
    /// account, recorded in a write transaction of its own. The name
    /// carried is the requested account's.
    ///
    /// # Errors
    ///
    /// As [`new_change_address_with`](Self::new_change_address_with)'s,
    /// in the operation `wallet.NewChangeAddress`.
    pub fn new_change_address(&self, ctx: &Ctx, account: u32) -> Result<XpubAddress, AnyError> {
        const OP: Op = Op::new("wallet.NewChangeAddress");
        let name = self.account_name_or_empty(account);
        self.new_change_address_with(
            ctx,
            &OP,
            &mut AddressUpdates::Own,
            &name,
            account,
            GapPolicy::Wrap,
        )
    }

    /// Go's `AddressAtIdx` (`wallet/addresses.go:671-713`): the address at
    /// `child` of an account branch, without recording anything. Go builds
    /// it with no account name, so [`XpubAddress::account_name`] is empty.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AddressAtIdx`: no buffers for the account, `item
    /// does not exist: account <n>`; a branch other than 0 or 1, kind
    /// `Invalid`; a child of 2^31 or more, `child out of range`;
    /// hdkeychain's (an invalid child).
    pub fn address_at_idx(
        &self,
        account: u32,
        branch: u32,
        child: u32,
    ) -> Result<XpubAddress, AnyError> {
        const OP: Op = Op::new("wallet.AddressAtIdx");
        let buffers = self.buffers();
        let Some(ad) = buffers.get(&account) else {
            return Err(e!(OP, Kind::NotExist, format!("account {account}")).into());
        };
        let alb = match branch {
            0 => &ad.ext,
            1 => &ad.int,
            _ => return Err(bad_branch(&OP)),
        };
        if child >= HARDENED_KEY_START {
            return Err(e!(OP, "child out of range").into());
        }
        let key = alb
            .branch_xpub
            .child(child)
            .map_err(|err| AnyError::from(e!(OP, AnyError::foreign(err))))?;
        let hash = hash160(key.serialized_pub_key());
        Ok(XpubAddress {
            address: Address::PubKeyHashEcdsaSecp256k1V0 {
                net_id: self.chain_params().pub_key_hash_addr_id,
                hash,
            },
            hash,
            pub_key: key.serialized_pub_key().to_vec(),
            account_name: Vec::new(),
            account,
            branch,
            child,
        })
    }

    /// Go's unexported `signingAddressAtIdx` (`wallet/addresses.go:654-
    /// 669`): the external address at `child`, recorded as issued in a
    /// write transaction of its own. Go calls it only from ticket purchase
    /// (`purchaseTickets`, `wallet/createtx.go:1522`, under the exported
    /// `PurchaseTickets`), for the address whose key signs the messages
    /// sent to a VSP (Phase 9).
    ///
    /// # Errors
    ///
    /// [`address_at_idx`](Self::address_at_idx)'s and the recording's,
    /// wrapped in `op`.
    pub fn signing_address_at_idx(
        &self,
        op: &Op,
        account: u32,
        child: u32,
    ) -> Result<XpubAddress, AnyError> {
        let addr = self
            .address_at_idx(account, EXTERNAL_BRANCH, child)
            .map_err(wrap_op(op))?;
        AccountBranchChildUpdates(vec![AccountBranchChild {
            account,
            branch: EXTERNAL_BRANCH,
            child,
        }])
        .update_db(self, None)
        .map_err(wrap_op(op))?;
        Ok(addr)
    }

    /// Go's `markUsedAddress` (`wallet/addresses.go:718-746`): marks a
    /// looked-up address used in `tx`, then, for an address not of the
    /// imported account, records the branch's addresses up to its last
    /// used child plus the gap limit (at most 2^31 − 1, the sum wrapping
    /// as Go's does).
    ///
    /// # Errors
    ///
    /// The address manager's, wrapped in `op`.
    pub fn mark_used_address(
        &self,
        op: &Op,
        tx: &mut WriteTx<'_>,
        addr: &ManagedAddress,
    ) -> Result<(), AnyError> {
        let account = addr.account();
        let m = self.manager();
        m.mark_used(tx, addr.address()).map_err(wrap_op(op))?;
        if account == IMPORTED_ADDR_ACCOUNT {
            return Ok(());
        }
        let props = m.account_properties(tx, account).map_err(wrap_op(op))?;
        let (last_used, branch) = if addr.internal() {
            (props.last_used_internal_index, INTERNAL_BRANCH)
        } else {
            (props.last_used_external_index, EXTERNAL_BRANCH)
        };
        let to = (HARDENED_KEY_START.wrapping_sub(1)).min(last_used.wrapping_add(self.gap_limit()));
        m.sync_account_to_addr_index(tx, account, to, branch)
            .map_err(wrap_op(op))
    }

    /// Go's `BIP0044BranchNextIndexes` (`wallet/addresses.go:824-840`): the
    /// next external and internal children of an account.
    ///
    /// # Errors
    ///
    /// No buffers for the account: `wallet.BIP0044BranchNextIndexes: item
    /// does not exist: account <n>`.
    pub fn bip0044_branch_next_indexes(&self, account: u32) -> Result<(u32, u32), AnyError> {
        const OP: Op = Op::new("wallet.BIP0044BranchNextIndexes");
        let buffers = self.buffers();
        let Some(ad) = buffers.get(&account) else {
            return Err(e!(OP, Kind::NotExist, format!("account {account}")).into());
        };
        let next = |s: &BranchCursor| s.last_used.wrapping_add(1).wrapping_add(s.cursor);
        Ok((next(&ad.ext.state), next(&ad.int.state)))
    }

    /// Go's `SyncLastReturnedAddress` (`wallet/addresses.go:842-912`) as
    /// OQ6 (b) has it: records the branch's addresses up to `child` and
    /// raises its last returned child to `child` in one write transaction,
    /// then, once that has committed, moves the in-memory cursor so that
    /// the next address is `child + 1` when the branch has a used address
    /// and `child` is past it (backward too, Go's rewind, kept); then
    /// loads the backend's filter, when one is set, with the children past
    /// the last watched one (`last_used + gap_limit`) up to `child`.
    ///
    /// Go moves the cursor before the write, so a failing write (a child
    /// past `MaxAddressesPerAccount`, reachable only through the library,
    /// or a store failure) leaves it moved; here memory is unchanged when
    /// the write fails (OQ6 (b); `docs/PARITY.md`, `purse-wallet`). A
    /// branch with no used address keeps its cursor, as in Go (QK-0256).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.SyncLastReturnedAddress`: no buffers for the
    /// account, `item does not exist: account <n>`; a branch other than 0
    /// or 1, kind `Invalid`. Unwrapped: the address manager's and the
    /// store's. Wrapped again: deriving the addresses to watch and the
    /// backend's `LoadTxFilter` failure.
    pub fn sync_last_returned_address(
        &self,
        ctx: &Ctx,
        account: u32,
        branch: u32,
        child: u32,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.SyncLastReturnedAddress");
        /// Maximum single-call index jump above the current branch cursor to
        /// prevent a single RPC call from driving 2^31 EC derivations and
        /// unbounded DB writes in one WriteTx.
        const MAX_SYNC_STEP: u64 = 100_000;
        let (mut guard, branch_xpub, last_used) =
            self.store().update(|tx| -> Result<_, AnyError> {
                let buffers = self.buffers();
                let Some(ad) = buffers.get(&account) else {
                    return Err(e!(OP, Kind::NotExist, format!("account {account}")).into());
                };
                let alb = match branch {
                    EXTERNAL_BRANCH => &ad.ext,
                    INTERNAL_BRANCH => &ad.int,
                    _ => return Err(bad_branch(&OP)),
                };
                let xpub = alb.branch_xpub.clone();
                let last_used = alb.state.last_used;
                if child <= purse_udb::addrmgr::MAX_ADDRESSES_PER_ACCOUNT {
                    let current_base: u64 = if last_used == u32::MAX {
                        u64::from(alb.state.cursor)
                    } else {
                        u64::from(last_used).saturating_add(u64::from(alb.state.cursor))
                    };
                    if u64::from(child).saturating_sub(current_base) > MAX_SYNC_STEP {
                        return Err(e!(
                            OP,
                            Kind::Invalid,
                            format!(
                                "child index jump ({child} from {current_base}) exceeds maximum step {MAX_SYNC_STEP}"
                            )
                        )
                        .into());
                    }
                }
                self.manager()
                    .sync_account_to_addr_index(tx, account, child, branch)?;
                self.manager()
                    .mark_returned_child_index(tx, account, branch, child)?;
                // Held through the commit: memory changes only once it
                // has succeeded, and no other issuer runs in between.
                Ok((buffers, xpub, last_used))
            })?;
        if last_used != u32::MAX
            && child > last_used
            && let Some(alb) = guard.get_mut(&account).and_then(|ad| ad.branch_mut(branch))
        {
            alb.state.cursor = child.wrapping_sub(last_used);
        }
        drop(guard);

        if let Ok(n) = self.network_backend() {
            let gap = self.gap_limit();
            let last_watched = last_used.wrapping_add(gap);
            if child <= last_watched {
                return Ok(());
            }
            let additional = child.wrapping_sub(last_watched);
            let addrs = derive_child_addresses(
                &branch_xpub,
                last_used.wrapping_add(1).wrapping_add(gap),
                additional,
                self.chain_params(),
            )
            .map_err(|err| AnyError::from(e!(OP, AnyError::foreign(err))))?;
            n.load_tx_filter(ctx, false, &addrs, &[])
                .map_err(wrap_op(&OP))?;
        }
        Ok(())
    }

    /// Go's `KnownAddress` (`wallet/addresses.go:223-252`): the address
    /// manager's record of `addr` with its account's name and kind, in one
    /// read transaction.
    ///
    /// # Errors
    ///
    /// The address manager's (an address it does not record: `item does
    /// not exist: no address <addr>`) and the store's, wrapped in
    /// `wallet.KnownAddress`.
    pub fn known_address(&self, addr: &Address) -> Result<KnownAddress, AnyError> {
        const OP: Op = Op::new("wallet.KnownAddress");
        let (managed, name) = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let ma = self.manager().address(&mut r, addr)?;
                let name = self.manager().account_name(&mut r, ma.account())?;
                Ok((ma, name))
            })
            .map_err(wrap_op(&OP))?;
        let kind = AccountKind::of_account(managed.account());
        Ok(KnownAddress {
            managed,
            account_name: name,
            kind,
        })
    }

    /// Go's `ImportedAddresses` (`wallet/addresses.go:914-942`): every
    /// address of the imported account, in the address manager's order
    /// ([`Manager::for_each_account_address`]), each named `account`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportedAddresses(<account quoted as Go's %q>)`:
    /// an account other than `imported`, `account does not record imported
    /// keys`; the address manager's and the store's.
    pub fn imported_addresses(&self, account: &str) -> Result<Vec<KnownAddress>, AnyError> {
        let op = || {
            Op::from_string(format!(
                "wallet.ImportedAddresses({})",
                dcroxide_dcrjson::gojson::go_quote(account)
            ))
        };
        if account != purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT_NAME {
            return Err(e!(
                op(),
                AnyError::from(e!("account does not record imported keys"))
            )
            .into());
        }
        let mut addrs = Vec::new();
        self.store()
            .view(|tx| -> Result<(), AnyError> {
                let mut r = tx;
                self.manager()
                    .for_each_account_address(&mut r, IMPORTED_ADDR_ACCOUNT, |a| {
                        addrs.push(KnownAddress {
                            managed: a,
                            account_name: account.as_bytes().to_vec(),
                            kind: AccountKind::Imported,
                        });
                        Ok(())
                    })
            })
            .map_err(|err| AnyError::from(e!(op(), err)))?;
        Ok(addrs)
    }

    /// Go's `CurrentAddress` (`wallet/wallet.go:1948-1973`): the external
    /// address at the account's next child, without issuing it.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CurrentAddress`: no buffers for the account,
    /// `item does not exist: no account <n>`; hdkeychain's (an invalid
    /// child, or a child of 2^31 or more).
    pub fn current_address(&self, account: u32) -> Result<Address, AnyError> {
        const OP: Op = Op::new("wallet.CurrentAddress");
        let buffers = self.buffers();
        let Some(ad) = buffers.get(&account) else {
            return Err(e!(OP, Kind::NotExist, format!("no account {account}")).into());
        };
        let buf = &ad.ext;
        let child_index = buf
            .state
            .last_used
            .wrapping_add(1)
            .wrapping_add(buf.state.cursor);
        let child = buf
            .branch_xpub
            .child(child_index)
            .map_err(|err| AnyError::from(e!(OP, AnyError::foreign(err))))?;
        Ok(hd_to_address(&child, self.chain_params()))
    }
}

/// Go's `p2PKHChangeSource` (`wallet/addresses.go:944-966`): change paid
/// to the next internal address of `account` (account 0 for the imported
/// account) under `gap_policy`, recorded as `updates` says.
///
/// Go's transaction builders set the wrap policy, except
/// `NewUnsignedTransaction`, which leaves Go's zero value, the error
/// policy (`wallet/createtx.go:134`).
#[derive(Debug)]
pub struct P2pkhChangeSource<'a, 'tx> {
    /// The wallet issuing the address.
    pub wallet: &'a Wallet,
    /// The context `nextAddress` checks and the backend calls take.
    pub ctx: &'a Ctx,
    /// The account to issue from.
    pub account: u32,
    /// The gap policy.
    pub gap_policy: GapPolicy,
    /// Where the issued child is recorded.
    pub updates: AddressUpdates<'a, 'tx>,
}

impl ChangeSource for P2pkhChangeSource<'_, '_> {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        // Go: `const accountName = ""`, not returned, and op "".
        let addr = self.wallet.new_change_address_with(
            self.ctx,
            &Op::new(""),
            &mut self.updates,
            b"",
            self.account,
            self.gap_policy,
        )?;
        let (version, script) = addr.payment_script();
        Ok((script, version))
    }

    fn script_size(&self) -> i64 {
        P2PKH_PK_SCRIPT_SIZE
    }
}

/// Go's `p2PKHTreasuryChangeSource` (`wallet/addresses.go:968-1002`): as
/// [`P2pkhChangeSource`], the script prefixed with `OP_SSTXCHANGE`, for
/// the change of a treasury add (`OP_TADD`).
#[derive(Debug)]
pub struct P2pkhTreasuryChangeSource<'a, 'tx> {
    /// The wallet issuing the address.
    pub wallet: &'a Wallet,
    /// The context `nextAddress` checks and the backend calls take.
    pub ctx: &'a Ctx,
    /// The account to issue from.
    pub account: u32,
    /// The gap policy (Go's treasury builder leaves the error policy).
    pub gap_policy: GapPolicy,
    /// Where the issued child is recorded.
    pub updates: AddressUpdates<'a, 'tx>,
}

impl ChangeSource for P2pkhTreasuryChangeSource<'_, '_> {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        let addr = self.wallet.new_change_address_with(
            self.ctx,
            &Op::new(""),
            &mut self.updates,
            b"",
            self.account,
            self.gap_policy,
        )?;
        let (version, script) = addr.payment_script();
        let mut s = Vec::with_capacity(script.len().saturating_add(1));
        s.push(OP_SSTXCHANGE);
        s.extend_from_slice(&script);
        Ok((s, version))
    }

    fn script_size(&self) -> i64 {
        P2PKH_PK_TREASURY_SCRIPT_SIZE
    }
}
