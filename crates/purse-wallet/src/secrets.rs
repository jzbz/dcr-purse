// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's sources of keys and redeem scripts for signing
//! (`wallet/createtx.go:163-238`): Go's unexported `secretSource` over the
//! address manager in an open read transaction, and the exported
//! `SecretsSource`, which opens a read transaction of its own.

use dcroxide_chaincfg::Params;
use dcroxide_txscript::sign::SignatureType;
use dcroxide_txscript::stdaddr::Address;
use purse_errors::AnyError;
use purse_store::ReadTx;
use purse_udb::Manager;
use purse_udb::addrmgr::StoreRead;

use crate::Wallet;

/// Go's `secretSource` (`wallet/createtx.go:163-182`): the address
/// manager's private keys and redeem scripts, read in the transaction `tx`
/// the caller holds open, for `purse_txauthor`'s signing loop.
///
/// Go collects a `done` function for each key it hands out and zeroes the
/// keys when the caller is finished; here each key is wiped when the
/// address manager's value is dropped, after its 32 bytes are copied into
/// the `Vec` the signer's key lookup returns (see [`key_bytes`]), which
/// `purse_txauthor`'s signing bridge wipes once it has read it.
pub(crate) struct ManagerSecrets<'a, S: ?Sized> {
    pub(crate) manager: &'a Manager,
    pub(crate) params: &'a Params,
    pub(crate) tx: &'a mut S,
}

/// The bytes Go's `privKey.Serialize()` gives for an address manager key:
/// the 32 bytes of the reduced key, 32 zero bytes for a key that reduces
/// to zero (which the signer then refuses with `invalid privkey`, where
/// Go signs with it; QK-0682, recorded by `purse-txauthor`).
///
/// The returned `Vec` is a plain copy. In `SignTransaction` and the
/// secrets sources it is moved into `purse_txauthor`'s signing bridge,
/// which wipes it once read and hands dcroxide's `KeyDb` trait a fresh
/// copy that dcroxide drops unwiped; `CreateSignature` and
/// `signP2PKHMsgTx` hold it in `Zeroizing` (`docs/PARITY.md`,
/// `purse-wallet` signing).
pub(crate) fn key_bytes(key: &purse_udb::addrmgr::ReducedPrivateKey) -> Vec<u8> {
    key.serialize().to_vec()
}

impl<S: StoreRead + ?Sized> ManagerSecrets<'_, S> {
    /// Go's `GetKey`: the address manager's private key for `addr`, ECDSA
    /// over secp256k1, its public key compressed.
    ///
    /// # Errors
    ///
    /// [`Manager::private_key`]'s, unwrapped: kind `Locked` for a derived
    /// address of a locked account, kind `Crypto` for an imported key
    /// while the wallet is locked (QK-0040, as in Go), `NotExist` for an
    /// address the wallet does not hold, and the rest it documents.
    pub(crate) fn key(&mut self, addr: &Address) -> Result<Vec<u8>, AnyError> {
        let key = self.manager.private_key(&mut *self.tx, addr)?;
        Ok(key_bytes(&key))
    }

    /// Go's `GetScript`: the redeem script of an imported script address.
    ///
    /// # Errors
    ///
    /// [`Manager::redeem_script`]'s, unwrapped.
    pub(crate) fn script(&mut self, addr: &Address) -> Result<Vec<u8>, AnyError> {
        self.manager.redeem_script(&mut *self.tx, addr)
    }
}

impl<S: StoreRead + ?Sized> purse_txauthor::SecretsSource for ManagerSecrets<'_, S> {
    fn chain_params(&self) -> &Params {
        self.params
    }

    fn get_key(&mut self, addr: &Address) -> Result<(Vec<u8>, SignatureType, bool), AnyError> {
        Ok((self.key(addr)?, SignatureType::EcdsaSecp256k1, true))
    }

    fn get_script(&mut self, addr: &Address) -> Result<Vec<u8>, AnyError> {
        self.script(addr)
    }
}

/// Go's `SecretsSource` (`wallet/createtx.go:184-238`): the wallet's keys
/// and redeem scripts for `purse_txauthor`'s signing loop, read in a read
/// transaction opened by [`Wallet::secrets_source`] and held until
/// [`close`](Self::close) or drop.
///
/// Go's `Close` zeroes every key handed out and rolls the transaction
/// back; here the address manager's key is wiped as soon as its bytes are
/// copied out for the signer, the copy is wiped by `purse_txauthor`'s
/// signing bridge once read (a caller that reads the key through
/// [`get_key`](purse_txauthor::SecretsSource::get_key) itself owns a plain
/// `Vec`), and the transaction ends on `close` or drop. A
/// lookup after `Close`, which panics in Go on the cleared transaction, is
/// not expressible: `close` takes the value.
pub struct SecretsSource<'w> {
    wallet: &'w Wallet,
    tx: ReadTx,
}

impl std::fmt::Debug for SecretsSource<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretsSource").finish_non_exhaustive()
    }
}

impl SecretsSource<'_> {
    fn secrets(&mut self) -> ManagerSecrets<'_, ReadTx> {
        ManagerSecrets {
            manager: self.wallet.manager(),
            params: self.wallet.chain_params(),
            tx: &mut self.tx,
        }
    }

    /// Go's `Close`: ends the read transaction.
    ///
    /// # Errors
    ///
    /// The store's, unwrapped, as Go returns the rollback's error.
    pub fn close(self) -> Result<(), AnyError> {
        self.tx.close().map_err(AnyError::from)
    }
}

impl purse_txauthor::SecretsSource for SecretsSource<'_> {
    /// Go's `ChainParams`: the wallet's network.
    fn chain_params(&self) -> &Params {
        self.wallet.chain_params()
    }

    /// Go's `GetKey`: the address manager's private key for `addr`, ECDSA
    /// over secp256k1, its public key compressed, whatever the address
    /// (spec 08 Q7). Errors as the address manager's `PrivateKey`,
    /// unwrapped: kind `Locked` for a derived address of a locked
    /// account, `Crypto` for an imported key while the wallet is locked
    /// (QK-0040).
    fn get_key(&mut self, addr: &Address) -> Result<(Vec<u8>, SignatureType, bool), AnyError> {
        purse_txauthor::SecretsSource::get_key(&mut self.secrets(), addr)
    }

    /// Go's `GetScript`: the redeem script of an imported script address,
    /// errors as the address manager's `RedeemScript`, unwrapped.
    fn get_script(&mut self, addr: &Address) -> Result<Vec<u8>, AnyError> {
        self.secrets().script(addr)
    }
}

impl Wallet {
    /// Go's `SecretsSource` (`wallet/createtx.go:194-202`): a source of the
    /// wallet's keys and redeem scripts for `purse_txauthor`'s signing
    /// loop, over a read transaction opened now and held until the value
    /// is closed or dropped.
    ///
    /// # Errors
    ///
    /// The store's, beginning the read transaction, unwrapped.
    pub fn secrets_source(&self) -> Result<SecretsSource<'_>, AnyError> {
        let tx = self.store().read().map_err(AnyError::from)?;
        Ok(SecretsSource { wallet: self, tx })
    }
}
