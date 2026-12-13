// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Account lifecycle, key/script imports, coin-type upgrade, passphrase
//! changes, balances, and watching-only conversion (`wallet/wallet.go`,
//! `wallet/cointype.go`).

use std::collections::HashMap;
use std::sync::PoisonError;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript;
use purse_dcrutil::{Amount, SignatureType, Wif};
use purse_errors::{AnyError, Kind, Op, e};
use purse_hdkeychain::{ExtendedKey, MAX_SEED_BYTES, MIN_SEED_BYTES};
use purse_udb::addrmgr::{
    AccountProperties as UdbAccountProperties, ChainParams, EXTERNAL_BRANCH, IMPORTED_ADDR_ACCOUNT,
    INTERNAL_BRANCH, ReducedPrivateKey, hd_keys_from_seed,
};
use purse_udb::txstore::Balances as UdbAccountBalance;
use zeroize::Zeroizing;

use crate::addresses::{
    AccountData, AddressBuffer, BranchCursor, derive_branches, derive_child_addresses,
};
use crate::ctx::Ctx;
use crate::sign::SCRIPT_VERSION_ASSUMED;
use crate::wallet::Wallet;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

fn wrap_hd(op: Op) -> impl Fn(purse_hdkeychain::Error) -> AnyError {
    move |err| e!(op.clone(), AnyError::foreign(err)).into()
}

/// Go's `wallet.Balances` (`wallet/wallet.go:1899-1908`): breakdown of an
/// account's balance across categories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Balances {
    /// The account number.
    pub account: u32,
    /// Unmatured coinbase rewards.
    pub immature_coinbase_rewards: Amount,
    /// Unmatured stake generation (votes and revocations).
    pub immature_stake_generation: Amount,
    /// Funds locked in unspent tickets.
    pub locked_by_tickets: Amount,
    /// Spendable balance at the requested confirmation depth.
    pub spendable: Amount,
    /// Total balance across all categories.
    pub total: Amount,
    /// Value of voting-authority ticket outputs.
    pub voting_authority: Amount,
    /// Unconfirmed balance not spendable at the requested depth.
    pub unconfirmed: Amount,
}

impl From<UdbAccountBalance> for Balances {
    fn from(b: UdbAccountBalance) -> Self {
        Self {
            account: b.account,
            immature_coinbase_rewards: Amount(b.immature_coinbase_rewards),
            immature_stake_generation: Amount(b.immature_stake_generation),
            locked_by_tickets: Amount(b.locked_by_tickets),
            spendable: Amount(b.spendable),
            total: Amount(b.total),
            voting_authority: Amount(b.voting_authority),
            unconfirmed: Amount(b.unconfirmed),
        }
    }
}

/// Go's `wallet.AccountResult` (`wallet/wallet.go:3352-3355`): one account's
/// properties and total balance as returned by [`Wallet::accounts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountResult {
    /// Account metadata and derivation indexes.
    pub properties: UdbAccountProperties,
    /// Sum of unspent outputs belonging to this account.
    pub total_balance: Amount,
}

/// Go's `wallet.AccountsResult` (`wallet/wallet.go:3359-3363`): all accounts
/// and the main-chain tip observed in the same snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountsResult {
    /// Accounts in ascending account-number order.
    pub accounts: Vec<AccountResult>,
    /// Main-chain tip hash observed in the snapshot.
    pub current_block_hash: Hash,
    /// Main-chain tip height observed in the snapshot.
    pub current_block_height: i32,
}

/// Go's `votingXprivFromSeed` (`wallet/wallet.go:3814-3833`): derives the
/// SLIP0044 account-0 extended private key from `seed` for `params`.
///
/// # Errors
///
/// Returns `Kind::Invalid` (`wallet.VotingXprivFromSeed: invalid operation:
/// invalid seed length`) if `seed.len()` is outside `[MIN_SEED_BYTES,
/// MAX_SEED_BYTES]`, or propagates [`hd_keys_from_seed`]'s error unwrapped as
/// Go does.
pub fn voting_xpriv_from_seed(seed: &[u8], params: &Params) -> Result<ExtendedKey, AnyError> {
    const OP: Op = Op::new("wallet.VotingXprivFromSeed");
    if seed.len() < usize::from(MIN_SEED_BYTES) || seed.len() > usize::from(MAX_SEED_BYTES) {
        return Err(e!(OP, Kind::Invalid, "invalid seed length").into());
    }
    let chain = ChainParams::from(params);
    let keys = hd_keys_from_seed(seed, &chain)?;
    // Legacy and coin-type keys are wiped on drop.
    Ok(keys.account0_slip0044)
}

impl Wallet {
    /// Go's `CoinType` (`wallet/wallet.go:1070-1082`): returns the active
    /// BIP0044 coin type.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CoinType` (including `Kind::WatchingOnly` on
    /// watching-only wallets).
    pub fn coin_type(&self) -> Result<u32, AnyError> {
        const OP: Op = Op::new("wallet.CoinType");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().coin_type(&mut r)
            })
            .map_err(wrap(OP))
    }

    /// Go's `CoinTypePrivKey` (`wallet/wallet.go:1085-1097`): returns the
    /// active BIP0044 coin-type extended private key.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CoinTypePrivKey`.
    pub fn coin_type_priv_key(&self) -> Result<ExtendedKey, AnyError> {
        const OP: Op = Op::new("wallet.CoinTypePrivKey");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().coin_type_priv_key(&mut r)
            })
            .map_err(wrap(OP))
    }

    /// Go's `UpgradeToSLIP0044CoinType` (`wallet/cointype.go:23-61`): upgrades
    /// the wallet from the legacy coin type to SLIP0044 and replaces account
    /// 0's in-memory address buffer with the new SLIP0044 branch keys.
    ///
    /// Does not register addresses with the network backend, matching Go.
    /// Keeps `purse-udb`'s QK-0760 disposition (OQ11 (a)): account 0's legacy
    /// key and rows are replaced by the SLIP0044 derivations.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.UpgradeToSLIP0044CoinType`.
    pub fn upgrade_to_slip0044_coin_type(&self) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.UpgradeToSLIP0044CoinType");
        let (ext_xpub, int_xpub) = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let _ = self.manager().upgrade_to_slip0044_coin_type(tx)?;
                let _acct_xpub = self.manager().account_extended_pub_key(tx, 0)?;
                let ext = self
                    .manager()
                    .account_branch_extended_pub_key(tx, 0, EXTERNAL_BRANCH)?;
                let int = self
                    .manager()
                    .account_branch_extended_pub_key(tx, 0, INTERNAL_BRANCH)?;
                Ok((ext, int))
            })
            .map_err(wrap(OP))?;

        let mut bufs = self
            .address_buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        bufs.insert(
            0,
            AccountData {
                ext: AddressBuffer {
                    branch_xpub: ext_xpub,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched: 0,
                    },
                },
                int: AddressBuffer {
                    branch_xpub: int_xpub,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched: 0,
                    },
                },
            },
        );
        Ok(())
    }

    /// Go's `ChangePrivatePassphrase` (`wallet/wallet.go:1870-1882`): changes
    /// the wallet's private passphrase, serialized with `Unlock`/`Lock` under
    /// `passphraseUsedMu`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChangePrivatePassphrase`.
    pub fn change_private_passphrase(&self, old: &[u8], new: &[u8]) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ChangePrivatePassphrase");
        self.with_passphrase_write_lock(|| {
            self.manager()
                .change_passphrase(self.store(), old, new, true)
        })
        .map_err(wrap(OP))
    }

    /// Go's `ChangePublicPassphrase` (`wallet/wallet.go:1885-1895`): changes
    /// the wallet's public passphrase.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ChangePublicPassphrase`.
    pub fn change_public_passphrase(&self, old: &[u8], new: &[u8]) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ChangePublicPassphrase");
        self.manager()
            .change_passphrase(self.store(), old, new, false)
            .map_err(wrap(OP))
    }

    /// Converts the wallet to watching-only through
    /// [`purse_udb::Manager::convert_to_watching_only`], serialized with
    /// `Unlock`/`Lock`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ConvertToWatchingOnly`.
    pub fn convert_to_watching_only(&self) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ConvertToWatchingOnly");
        self.with_passphrase_write_lock(|| self.manager().convert_to_watching_only(self.store()))
            .map_err(wrap(OP))
    }

    /// Go's `AccountUnlocked` (`wallet/wallet.go:1773-1789`): returns whether
    /// an individually-encrypted account is currently unlocked.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Invalid` (`account is not individually encrypted`) if
    /// the account has no per-account passphrase, wrapped in
    /// `wallet.AccountUnlocked`.
    pub fn account_unlocked(&self, account: u32) -> Result<bool, AnyError> {
        const OP: Op = Op::new("wallet.AccountUnlocked");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (encrypted, unlocked) = self.manager().account_has_passphrase(&mut r, account);
                if !encrypted {
                    return Err(e!(Kind::Invalid, "account is not individually encrypted").into());
                }
                Ok(unlocked)
            })
            .map_err(wrap(OP))
    }

    /// Go's `AccountHasPassphrase` (`wallet/wallet.go:1791-1802`): returns
    /// whether `account` has an individual passphrase.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountHasPassphrase`.
    pub fn account_has_passphrase(&self, account: u32) -> Result<bool, AnyError> {
        const OP: Op = Op::new("wallet.AccountHasPassphrase");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (encrypted, _) = self.manager().account_has_passphrase(&mut r, account);
                Ok(encrypted)
            })
            .map_err(wrap(OP))
    }

    /// Go's `AccountBalance` (`wallet/wallet.go:1911-1924`): returns the
    /// balance breakdown for a single account at `confirms` confirmations.
    ///
    /// Note that Go wraps errors in `wallet.CalculateAccountBalance`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.CalculateAccountBalance`.
    pub fn account_balance(&self, account: u32, confirms: i32) -> Result<Balances, AnyError> {
        const OP: Op = Op::new("wallet.CalculateAccountBalance");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let bal = self.tx_store().account_balance(&mut r, confirms, account)?;
                Ok(Balances::from(bal))
            })
            .map_err(wrap(OP))
    }

    /// Go's `AccountBalances` (`wallet/wallet.go:1927-1946`): returns the
    /// balance breakdown for every account in ascending account-number order.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountBalances`.
    pub fn account_balances(&self, confirms: i32) -> Result<Vec<Balances>, AnyError> {
        const OP: Op = Op::new("wallet.AccountBalances");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let accts = self.manager().for_each_account(&mut r)?;
                let mut out = Vec::with_capacity(accts.len());
                for acct in accts {
                    let bal = self.tx_store().account_balance(&mut r, confirms, acct)?;
                    out.push(Balances::from(bal));
                }
                Ok(out)
            })
            .map_err(wrap(OP))
    }

    /// Go's `Accounts` (`wallet/wallet.go:3371-3432`): returns every account's
    /// properties and total unspent balance along with the chain tip.
    ///
    /// Takes `locked_outpoints` before opening the read transaction, matching
    /// Go's lock order.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.Accounts`.
    pub fn accounts(&self) -> Result<AccountsResult, AnyError> {
        const OP: Op = Op::new("wallet.Accounts");
        let _held = self.hold_outpoints();
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let (tip_hash, tip_height) = self.tx_store().main_chain_tip(&mut r)?;
                let accts = self.manager().for_each_account(&mut r)?;

                let mut accounts = Vec::with_capacity(accts.len());
                let mut idx_by_acct = HashMap::with_capacity(accts.len());
                let mut has_imported_keys = false;
                for acct in accts {
                    let props = self.manager().account_properties(&mut r, acct)?;
                    if props.imported_key_count > 0 {
                        has_imported_keys = true;
                    }
                    idx_by_acct.insert(props.account_number, accounts.len());
                    accounts.push(AccountResult {
                        properties: props,
                        total_balance: Amount(0),
                    });
                }

                if !has_imported_keys
                    && let Some((mined_totals, unmined)) =
                        self.tx_store().fast_accounts_unspent_summary(&mut r)?
                {
                    for (acct, sum) in mined_totals {
                        if let Some(&idx) = idx_by_acct.get(&acct) {
                            accounts[idx].total_balance =
                                Amount(accounts[idx].total_balance.0.wrapping_add(sum));
                        }
                    }
                    for output in &unmined {
                        let (_, addrs) = stdscript::extract_addrs(
                            SCRIPT_VERSION_ASSUMED,
                            &output.pk_script,
                            self.chain_params(),
                        );
                        let Some(first) = addrs.first() else {
                            continue;
                        };
                        if let Ok(output_acct) = self.manager().addr_account(&mut r, first)
                            && let Some(&idx) = idx_by_acct.get(&output_acct)
                        {
                            accounts[idx].total_balance =
                                Amount(accounts[idx].total_balance.0.wrapping_add(output.amount));
                        }
                    }
                } else {
                    let unspent = self.tx_store().unspent_outputs(&mut r)?;
                    for output in &unspent {
                        let (_, addrs) = stdscript::extract_addrs(
                            SCRIPT_VERSION_ASSUMED,
                            &output.pk_script,
                            self.chain_params(),
                        );
                        let Some(first) = addrs.first() else {
                            continue;
                        };
                        if let Ok(output_acct) = self.manager().addr_account(&mut r, first)
                            && let Some(&idx) = idx_by_acct.get(&output_acct)
                        {
                            accounts[idx].total_balance =
                                Amount(accounts[idx].total_balance.0.wrapping_add(output.amount));
                        }
                    }
                }

                Ok(AccountsResult {
                    accounts,
                    current_block_hash: Hash(tip_hash.0),
                    current_block_height: tip_height,
                })
            })
            .map_err(wrap(OP))
    }

    /// Go's `HaveAddress` (`wallet/wallet.go:2066-2080`): returns whether the
    /// wallet knows `addr`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.HaveAddress` (missing address returns `Ok(false)`).
    pub fn have_address(&self, addr: &Address) -> Result<bool, AnyError> {
        const OP: Op = Op::new("wallet.HaveAddress");
        let res = self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            self.manager().address(&mut r, addr).map(|_| ())
        });
        match res {
            Ok(()) => Ok(true),
            Err(err) if err.is_kind(Kind::NotExist) => Ok(false),
            Err(err) => Err(e!(OP, err).into()),
        }
    }

    /// Go's `AccountNumber` (`wallet/wallet.go:2083-2096`): looks up an
    /// account number by name.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountNumber`.
    pub fn account_number(&self, account_name: &[u8]) -> Result<u32, AnyError> {
        const OP: Op = Op::new("wallet.AccountNumber");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().lookup_account(&mut r, account_name)
            })
            .map_err(wrap(OP))
    }

    /// Go's `AccountProperties` wrapper over [`purse_udb::Manager::account_properties`].
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountProperties`.
    pub fn account_properties(&self, account: u32) -> Result<UdbAccountProperties, AnyError> {
        const OP: Op = Op::new("wallet.AccountProperties");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().account_properties(&mut r, account)
            })
            .map_err(wrap(OP))
    }

    /// Go's `RenameAccount` (`wallet/wallet.go:2115-2132`): renames `account`
    /// to `new_name` and notifies account properties after commit.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.RenameAccount`.
    pub fn rename_account(&self, account: u32, new_name: &[u8]) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.RenameAccount");
        let props = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                self.manager().rename_account(tx, account, new_name)?;
                self.manager().account_properties(tx, account)
            })
            .map_err(wrap(OP))?;
        self.notify_account_properties(&props);
        Ok(())
    }

    /// Go's `NextAccount` (`wallet/wallet.go:2139-2239`): creates the next
    /// BIP0044 account if at least one of the last `account_gap_limit`
    /// accounts has transaction history (or fewer than `account_gap_limit`
    /// accounts exist), initializes its address buffers, loads its initial
    /// gap-limit addresses into the active network backend if connected, and
    /// notifies account properties.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.NextAccount`.
    pub fn next_account(&self, ctx: &Ctx, name: &[u8]) -> Result<u32, AnyError> {
        const OP: Op = Op::new("wallet.NextAccount");
        // Match Go's `maxEmptyAccounts := uint32(w.accountGapLimit)`
        // (`wallet/wallet.go:2141`, QK-0147): negative values wrap to u32 so
        // empty account creation is permitted rather than clamped to 0.
        let max_empty_accounts = self.account_gap_limit() as u32;

        let (account, props, xpub) = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let last_acct = self.manager().last_account(tx)?;
                let mut can_create = false;
                for i in 0..max_empty_accounts {
                    let a = last_acct.wrapping_sub(i);
                    if a == 0 && i < max_empty_accounts.saturating_sub(1) {
                        can_create = true;
                        break;
                    }
                    let p = self.manager().account_properties(tx, a)?;
                    if p.last_used_external_index != u32::MAX
                        || p.last_used_internal_index != u32::MAX
                    {
                        can_create = true;
                        break;
                    }
                }
                if !can_create {
                    return Err(e!(format!(
                        "last {max_empty_accounts} accounts have no transaction history"
                    ))
                    .into());
                }

                let account = self.manager().new_account(tx, name)?;
                let props = self.manager().account_properties(tx, account)?;
                let xpub = self.manager().account_extended_pub_key(tx, account)?;
                self.manager().sync_account_to_addr_index(
                    tx,
                    account,
                    self.gap_limit(),
                    EXTERNAL_BRANCH,
                )?;
                self.manager().sync_account_to_addr_index(
                    tx,
                    account,
                    self.gap_limit(),
                    INTERNAL_BRANCH,
                )?;
                Ok((account, props, xpub))
            })
            .map_err(wrap(OP))?;

        let (ext_key, int_key) = derive_branches(&xpub).map_err(wrap_hd(OP))?;
        {
            let mut bufs = self
                .address_buffers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            bufs.insert(
                account,
                AccountData {
                    ext: AddressBuffer {
                        branch_xpub: ext_key.clone(),
                        state: BranchCursor {
                            last_used: u32::MAX,
                            cursor: 0,
                            last_watched: 0,
                        },
                    },
                    int: AddressBuffer {
                        branch_xpub: int_key.clone(),
                        state: BranchCursor {
                            last_used: u32::MAX,
                            cursor: 0,
                            last_watched: 0,
                        },
                    },
                },
            );
        }

        if let Ok(n) = self.network_backend() {
            let params = self.chain_params();
            let gap = self.gap_limit();
            let ext_work = || -> Result<(), AnyError> {
                let addrs =
                    derive_child_addresses(&ext_key, 0, gap, params).map_err(AnyError::foreign)?;
                n.load_tx_filter(ctx, false, &addrs, &[])
            };
            let int_work = || -> Result<(), AnyError> {
                let addrs =
                    derive_child_addresses(&int_key, 0, gap, params).map_err(AnyError::foreign)?;
                n.load_tx_filter(ctx, false, &addrs, &[])
            };
            let (ext_res, int_res) = std::thread::scope(|s| {
                let spawned_ext = std::thread::Builder::new()
                    .name("wallet-next-acct-filter".into())
                    .spawn_scoped(s, ext_work);
                let r2 = int_work();
                let r1 = match spawned_ext {
                    Ok(h) => h.join().unwrap_or_else(|_| {
                        Err(e!(Kind::Bug, "filter load thread panicked").into())
                    }),
                    Err(_) => ext_work(),
                };
                (r1, r2)
            });
            ext_res.map_err(wrap(OP))?;
            int_res.map_err(wrap(OP))?;
        }

        self.notify_account_properties(&props);
        Ok(account)
    }

    /// Go's `AccountXpub` (`wallet/wallet.go:2242-2256`): returns a BIP0044
    /// (or imported xpub/voting) account's extended public key.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountXpub`.
    pub fn account_xpub(&self, account: u32) -> Result<ExtendedKey, AnyError> {
        const OP: Op = Op::new("wallet.AccountXpub");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().account_extended_pub_key(&mut r, account)
            })
            .map_err(wrap(OP))
    }

    /// Go's `AccountXpriv` (`wallet/wallet.go:2260-2274`): returns a BIP0044
    /// (or voting) account's extended private key.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.AccountXpriv`.
    pub fn account_xpriv(&self, account: u32) -> Result<ExtendedKey, AnyError> {
        const OP: Op = Op::new("wallet.AccountXpriv");
        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                self.manager().account_extended_priv_key(&mut r, account)
            })
            .map_err(wrap(OP))
    }

    /// Go's `LoadPrivateKey`: loads the private key for `addr` in a read
    /// transaction. The returned [`ReducedPrivateKey`] wipes its scalar on
    /// drop.
    ///
    /// # Errors
    ///
    /// Propagates [`purse_udb::Manager::private_key`] unwrapped.
    pub fn load_private_key(&self, addr: &Address) -> Result<ReducedPrivateKey, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            self.manager().private_key(&mut r, addr)
        })
    }

    /// Go's `DumpWIFPrivateKey` (`wallet/wallet.go:3688-3701`): returns the
    /// WIF-encoded private key for `addr`.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.DumpWIFPrivateKey`.
    pub fn dump_wif_private_key(&self, addr: &Address) -> Result<Zeroizing<String>, AnyError> {
        const OP: Op = Op::new("wallet.DumpWIFPrivateKey");
        let priv_key = self.load_private_key(addr).map_err(wrap(OP))?;
        let raw = Zeroizing::new(priv_key.serialize());
        drop(priv_key);
        let wif = Wif::new(
            &raw[..],
            self.chain_params().private_key_id,
            SignatureType::ECDSA_SECP256K1,
        )
        .map_err(|err| AnyError::from(e!(OP, AnyError::new(err.to_string()))))?;
        Ok(wif.string())
    }

    /// Go's `ImportPrivateKey` (`wallet/wallet.go:3705-3738`): imports a WIF
    /// private key into the imported account, loads its address into the
    /// active network backend after commit, notifies account properties, and
    /// returns the address string.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportPrivateKey`.
    pub fn import_private_key(&self, ctx: &Ctx, wif: &Wif) -> Result<String, AnyError> {
        const OP: Op = Op::new("wallet.ImportPrivateKey");
        let (addr, props) = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let maddr = self.manager().import_private_key(tx, wif)?;
                let addr = maddr.address().clone();
                let props = self
                    .manager()
                    .account_properties(tx, IMPORTED_ADDR_ACCOUNT)?;
                Ok((addr, props))
            })
            .map_err(wrap(OP))?;

        if let Ok(n) = self.network_backend() {
            n.load_tx_filter(ctx, false, std::slice::from_ref(&addr), &[])
                .map_err(wrap(OP))?;
        }
        self.notify_account_properties(&props);
        Ok(addr.to_string())
    }

    /// Go's `ImportPublicKey` (`wallet/wallet.go:3742-3775`): imports a
    /// compressed secp256k1 public key into a watching-only wallet, loads its
    /// address into the active network backend after commit, notifies account
    /// properties, and returns the address string.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportPublicKey`.
    pub fn import_public_key(&self, ctx: &Ctx, pubkey: &[u8]) -> Result<String, AnyError> {
        const OP: Op = Op::new("wallet.ImportPublicKey");
        let (addr, props) = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let maddr = self.manager().import_public_key(tx, pubkey)?;
                let addr = maddr.address().clone();
                let props = self
                    .manager()
                    .account_properties(tx, IMPORTED_ADDR_ACCOUNT)?;
                Ok((addr, props))
            })
            .map_err(wrap(OP))?;

        if let Ok(n) = self.network_backend() {
            n.load_tx_filter(ctx, false, std::slice::from_ref(&addr), &[])
                .map_err(wrap(OP))?;
        }
        self.notify_account_properties(&props);
        Ok(addr.to_string())
    }

    /// Go's `ImportScript` (`wallet/wallet.go:3780-3805`): imports a redeem
    /// script and loads its P2SH address into the network backend inside the
    /// write transaction (so a filter-load failure rolls back the import, as
    /// in Go).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportScript`.
    pub fn import_script(&self, ctx: &Ctx, rs: &[u8]) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ImportScript");
        self.store()
            .update(|tx| -> Result<_, AnyError> {
                let mscript = self.manager().import_script(tx, rs)?;
                let addr = mscript.address().clone();
                if let Ok(n) = self.network_backend() {
                    n.load_tx_filter(ctx, false, &[addr], &[])?;
                }
                Ok(())
            })
            .map_err(wrap(OP))
    }

    /// Go's `VotingXprivFromSeed` (`wallet/wallet.go:3808-3810`): derives a
    /// voting extended private key from `seed` for this wallet's chain params.
    ///
    /// # Errors
    ///
    /// See [`voting_xpriv_from_seed`].
    pub fn voting_xpriv_from_seed(&self, seed: &[u8]) -> Result<ExtendedKey, AnyError> {
        voting_xpriv_from_seed(seed, self.chain_params())
    }

    /// Go's `ImportVotingAccount` (`wallet/wallet.go:3838-3891`): imports an
    /// individually-encrypted voting account, loads external gap-limit
    /// addresses into the network backend if connected, and registers its
    /// address buffers.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportVotingAccount`.
    pub fn import_voting_account(
        &self,
        ctx: &Ctx,
        xpriv: &ExtendedKey,
        passphrase: &[u8],
        name: &[u8],
    ) -> Result<u32, AnyError> {
        const OP: Op = Op::new("wallet.ImportVotingAccount");
        let account_n = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                self.manager()
                    .import_voting_account(tx, xpriv, passphrase, name)
            })
            .map_err(wrap(OP))?;

        let xpub = xpriv.neuter();
        let (ext_key, int_key) = derive_branches(&xpub).map_err(wrap_hd(OP))?;

        if let Ok(n) = self.network_backend() {
            let ext_addrs =
                derive_child_addresses(&ext_key, 0, self.gap_limit(), self.chain_params())
                    .map_err(wrap_hd(OP))?;
            n.load_tx_filter(ctx, false, &ext_addrs, &[])
                .map_err(wrap(OP))?;
        }

        let last_watched = self.gap_limit().wrapping_sub(1);
        let mut bufs = self
            .address_buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        bufs.insert(
            account_n,
            AccountData {
                ext: AddressBuffer {
                    branch_xpub: ext_key,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched,
                    },
                },
                int: AddressBuffer {
                    branch_xpub: int_key,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched,
                    },
                },
            },
        );
        Ok(account_n)
    }

    /// Go's `ImportXpubAccount` (`wallet/wallet.go:3893-3952`): imports a
    /// watching-only extended public key account, loading both branches'
    /// initial gap-limit addresses into the network backend before updating
    /// the database (matching Go), and registers its address buffers.
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.ImportXpubAccount`.
    pub fn import_xpub_account(
        &self,
        ctx: &Ctx,
        name: &[u8],
        xpub: &ExtendedKey,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.ImportXpubAccount");
        if xpub.is_private() {
            return Err(e!(OP, "extended key must be an xpub").into());
        }

        let (ext_key, int_key) = derive_branches(xpub).map_err(wrap_hd(OP))?;

        if let Ok(n) = self.network_backend() {
            let mut watch =
                derive_child_addresses(&ext_key, 0, self.gap_limit(), self.chain_params())
                    .map_err(wrap_hd(OP))?;
            let int_addrs =
                derive_child_addresses(&int_key, 0, self.gap_limit(), self.chain_params())
                    .map_err(wrap_hd(OP))?;
            watch.extend(int_addrs);
            n.load_tx_filter(ctx, false, &watch, &[])
                .map_err(wrap(OP))?;
        }

        let account = self
            .store()
            .update(|tx| -> Result<_, AnyError> {
                self.manager().import_xpub_account(tx, name, xpub)?;
                self.manager().lookup_account(tx, name)
            })
            .map_err(wrap(OP))?;

        let last_watched = self.gap_limit().wrapping_sub(1);
        let mut bufs = self
            .address_buffers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        bufs.insert(
            account,
            AccountData {
                ext: AddressBuffer {
                    branch_xpub: ext_key,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched,
                    },
                },
                int: AddressBuffer {
                    branch_xpub: int_key,
                    state: BranchCursor {
                        last_used: u32::MAX,
                        cursor: 0,
                        last_watched,
                    },
                },
            },
        );
        Ok(())
    }

    /// Go's `NeedsAccountsSync` (`wallet/wallet.go:5196-5223`): returns `true`
    /// if the wallet has only account 0 and zero recorded addresses in account
    /// 0, indicating account discovery should run.
    ///
    /// # Errors
    ///
    /// Propagates store/manager errors unwrapped, as Go does.
    pub fn needs_accounts_sync(&self) -> Result<bool, AnyError> {
        self.store().view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            let last_acct = self.manager().last_account(&mut r)?;
            if last_acct != 0 {
                return Ok(false);
            }
            let mut found = false;
            let res = self.manager().for_each_account_address(&mut r, 0, |_| {
                found = true;
                Err(e!("break").into())
            });
            if found { Ok(false) } else { res.map(|()| true) }
        })
    }
}
