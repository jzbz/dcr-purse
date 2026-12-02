// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's legacy pay-to-multisig path and its two helpers:
//! `CreateMultisigTx` with `txToMultisig` and `txToMultisigInternal`
//! (`wallet/wallet.go:1543-1547`, `wallet/createtx.go:542-724`; spec 10
//! §4.11), `insertMultisigOutIntoTxMgr` (`wallet/createtx.go:304-315`),
//! and `FetchP2SHMultiSigOutput` and `PrepareRedeemMultiSigOutTxOutput`
//! (`wallet/multisig.go:19-101`; spec 10 §4.19).
//!
//! # What is reproduced
//!
//! Everything that reaches the transaction's bytes or a result (QK-0264,
//! ADR-0012 Rule 1): the fee allowance chosen by network magic (50,000,000
//! atoms for mainnet, the retired testnet2 magic `0x48e7a065` and
//! testnet3, 30,000 for every other network, spec 10 quirk 26); the
//! selection through `findEligibleOutputsAmount` for the amount plus the
//! allowance, in its order and with its draws; every input estimated with
//! the 110-byte P2SH signature script (quirk 27); change paid to the
//! account's next internal address under the error gap policy, its row
//! written in the call's write transaction, with no dust test and also
//! when the input total equals the amount plus the allowance; no script
//! self-verification; the `CreatedTx` with its change fields unset (not
//! observable, Rule 5); the publish inside the write transaction; Go's
//! unchecked `int64` sums of the amount with the allowance and with the
//! fee, which wrap for an amount near `i64::MAX`, so that such an amount
//! is published with a negative change (QK-0808); and Go's error, with
//! its wrapping, at every step.
//!
//! # What is not (OQ5 (b), OQ7 (c))
//!
//! - Quirk 28 (QK-0264, QK-0797): Go records only the multisig output's
//!   rows, so the spent outputs stay unspent and the change uncredited
//!   until the transaction comes back from the network. Here the
//!   transaction is recorded through `InsertMemPoolTx`, with its credits,
//!   in the same write transaction, after the high-fee check and before
//!   the publish (OQ5 (b), decided 2026-11-29). The transaction's bytes do
//!   not change. The credits are those Go's `processTransactionRecord`
//!   adds when the transaction comes back: the change to its internal
//!   address, and the P2SH output to the imported account, whose script
//!   the call imported; each address is marked used (a no-op for the
//!   imported script). An output of no value is skipped, as
//!   `processTransactionRecord` skips every one but a ticket commitment
//!   (`wallet/chainntfns.go:568-571`): an amount of 0 credits no P2SH
//!   output and asks for no used mark, and its multisig row is written all
//!   the same (QK-0797, decided 2026-12-02). Only the value 0 is skipped:
//!   a negative amount (QK-0806) credits a negative output, as Go does.
//!   The skip is in this module's loop and not in
//!   `insert_credits_into_tx_mgr`, through which consolidation records its
//!   credits and which tests no value, as Go's `insertCreditsIntoTxMgr`
//!   does not. No unmined-transaction notification is sent (QK-0794).
//! - QK-0793: after the publish, Go's filter load or multisig row can
//!   fail (the row with no fault at all for a script `AddMultisigOut`
//!   refuses, a threshold of 0 or more than 16 keys, QK-0807; it then
//!   fails before writing, so no multisig row is kept), and the rollback
//!   then removes the change address's row when
//!   the call created it (and the multisig script when the call imported
//!   it) while the network has the transaction. Here no step after the
//!   publish rolls anything back: the write transaction commits what it
//!   holds (the script, the change row, the transaction and its credits)
//!   and Go's error is still returned (OQ7 (c), decided 2026-11-29). The
//!   steps after the publish write nothing before they can fail, apart
//!   from a store failure; a commit that then fails returns the store's
//!   error in place of Go's.
//!
//! # Left to the JSON-RPC layer
//!
//! The arguments are taken as Go's `CreateMultisigTx` takes them: any
//! amount, the sums wrapping (QK-0806, QK-0808), and any threshold and
//! number of keys `MultiSigScriptV0` builds a script of, a script
//! `AddMultisigOut` refuses then ending as above (QK-0807). Both are kept
//! (decided 2026-12-02). `sendtomultisig`, built in Phase 7, is to reject
//! a negative amount, an amount above the network's maximum atoms, an
//! `nrequired` outside 1 to 16, which Go's handler truncates to an `int8`,
//! and more than 16 keys.
//!
//! # Memory after a rolled-back call
//!
//! A failure before or at the publish rolls the write transaction back,
//! as Go's does. What memory holds then (ADR-0002 decision 2): the
//! outpoint lock set holds none of the inputs (Go's deferred removal, run
//! as the internal function returns); the account's internal cursor stays
//! advanced when the change address was taken (QK-0796, as Go, ADR-0012
//! Rule 1: it shows in a later transaction's bytes); the address
//! manager's cache holds nothing read in the rolled-back transaction
//! (it caches only from committed snapshots, so QK-0790's stale entry
//! does not arise). Nothing else is kept in memory.
//!
//! # Locks
//!
//! As Go: the outpoint lock set for the whole call, then the write
//! transaction, then (in the change source) the address buffers; the
//! publish and the filter load run with all of them held but the
//! buffers'. `notVotingAcct`'s read transaction is opened inside the write
//! transaction, as Go's `walletdb.View` is inside its `Update`, and reads
//! the committed state.

use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_txscript::stdscript;
use dcroxide_wire::{
    CurrencyNet, MAX_TX_IN_SEQUENCE_NUM, MsgTx, NULL_BLOCK_HEIGHT, NULL_BLOCK_INDEX, OutPoint,
    TxIn, TxOut,
};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e, errorf};
use purse_snacl::RandomSource;
use purse_store::WriteTx;
use purse_txauthor::ChangeSource;
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2SH_SIG_SCRIPT_SIZE, estimate_serialize_size,
};
use purse_udb::txstore::TxRecord;

use crate::addresses::{AddressUpdates, GapPolicy, P2pkhChangeSource};
use crate::ctx::Ctx;
use crate::select::ProcessRandom;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// The magic of dcrd's retired testnet2, which `txToMultisigInternal`
/// still names (`wallet/createtx.go:588`).
pub const TESTNET2_MAGIC: CurrencyNet = CurrencyNet(0x48e7_a065);

/// The fee allowance `txToMultisigInternal` adds to the amount before
/// selecting (`wallet/createtx.go:582-594`, spec 10 quirk 26): 50,000,000
/// atoms on mainnet, on the retired testnet2 magic and on testnet3, 30,000
/// atoms on every other network, chosen by the network's magic.
pub fn multisig_fee_allowance(net: CurrencyNet) -> Amount {
    if net == CurrencyNet::MAIN_NET || net == TESTNET2_MAGIC || net == CurrencyNet::TEST_NET3 {
        Amount(50_000_000)
    } else {
        Amount(30_000)
    }
}

/// Go's `CreatedTx` (`wallet/createtx.go:242-247`), the first result of
/// [`Wallet::create_multisig_tx`].
///
/// As in Go, only the transaction is set: `change_addr` is `None`,
/// `change_index` −1 and `fee` 0 even when the transaction has change
/// (QK-0264; not observable, ADR-0012 Rule 5: the one caller,
/// `sendtomultisig`, reads the transaction alone).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedTx {
    /// The signed transaction.
    pub msg_tx: MsgTx,
    /// Always `None`.
    pub change_addr: Option<Address>,
    /// Always −1 (Go's "negative if no change").
    pub change_index: i64,
    /// Always 0.
    pub fee: Amount,
}

/// Go's `BlockIdentity` (`wallet/common.go:20-33`) as
/// [`P2shMultiSigOutput`] carries it: the zero hash at height 0 for an
/// output that is not mined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockIdentity {
    /// The block's hash.
    pub hash: Hash,
    /// The block's height (Go's `int32` of the store's `uint32`).
    pub height: i32,
}

/// Go's `OutputRedeemer` (`wallet/common.go:34-38`): the input spending a
/// multisig output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputRedeemer {
    /// The spending transaction's hash.
    pub tx_hash: Hash,
    /// The spending input's index.
    pub input_index: u32,
}

/// Go's `P2SHMultiSigOutput` (`wallet/common.go:41-61`): a P2SH multisig
/// output the wallet tracks, with its redeem script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P2shMultiSigOutput {
    /// The output (its tree always the regular tree, as the store gives
    /// it).
    pub out_point: OutPoint,
    /// Its value.
    pub output_amount: Amount,
    /// The block mining it, or the zero hash at height 0.
    pub containing_block: BlockIdentity,
    /// The P2SH address of the redeem script's HASH160.
    pub p2sh_address: Address,
    /// The redeem script the address manager holds.
    pub redeem_script: Vec<u8>,
    /// Signatures required.
    pub m: u8,
    /// Public keys in the script.
    pub n: u8,
    /// The spending input, `None` unless spent.
    pub redeemer: Option<OutputRedeemer>,
}

/// Go's `wire.NewTxIn(prevOut, valueIn, nil)`.
pub(crate) fn new_tx_in(prev: &OutPoint, value_in: i64) -> TxIn {
    TxIn {
        previous_out_point: *prev,
        sequence: MAX_TX_IN_SEQUENCE_NUM,
        value_in,
        block_height: NULL_BLOCK_HEIGHT,
        block_index: NULL_BLOCK_INDEX,
        signature_script: Vec::new(),
    }
}

/// The result of a write transaction whose path publishes inside it: the
/// outer error rolls the transaction back (a failure before or at the
/// publish); the inner one, a failure after the publish, commits it and is
/// returned after the commit (OQ7 (c)).
pub(crate) type AfterPublish<T> = Result<Result<T, AnyError>, AnyError>;

/// What [`Wallet::create_multisig_tx`] returns: Go's `*CreatedTx`, the
/// P2SH address and the multisig redeem script.
pub type MultisigTx = (CreatedTx, Address, Vec<u8>);

impl Wallet {
    /// Go's `CreateMultisigTx` (`wallet/wallet.go:1543-1547`): pays
    /// `amount` to the P2SH address of an `n_required`-of-`pubkeys`
    /// multisig script from `account`'s outputs with at least `min_conf`
    /// confirmations, records and publishes the transaction, and returns
    /// it with the address and the script. Draws from the process-wide
    /// generator ([`ProcessRandom`]) and records the transaction at the
    /// system clock's time; see
    /// [`create_multisig_tx_with`](Self::create_multisig_tx_with).
    ///
    /// # Errors
    ///
    /// As [`create_multisig_tx_with`](Self::create_multisig_tx_with).
    pub fn create_multisig_tx(
        &self,
        ctx: &Ctx,
        account: u32,
        amount: Amount,
        pubkeys: &[&[u8]],
        n_required: i8,
        min_conf: i32,
    ) -> Result<MultisigTx, AnyError> {
        self.create_multisig_tx_with(
            ctx,
            account,
            amount,
            pubkeys,
            n_required,
            min_conf,
            &mut ProcessRandom,
            unix_now(),
        )
    }

    /// [`create_multisig_tx`](Self::create_multisig_tx) drawing from `rng`
    /// (the selection's draws) and recording the transaction with
    /// `received` (Unix seconds) as its received time, where Go reads its
    /// clock.
    ///
    /// The steps, in Go's order (`txToMultisigInternal`; see the module
    /// documentation for what is and is not reproduced), with the
    /// outpoint lock set held (a call from the thread holding
    /// [`hold_outpoints`](Self::hold_outpoints) deadlocks) and in one
    /// write transaction: the network backend is read; the main chain tip; the fee allowance by network
    /// magic ([`multisig_fee_allowance`]); `findEligibleOutputsAmount` for
    /// the amount plus the allowance (Go's `int64` sum, wrapping), drawing
    /// from `rng`; the chosen outputs added to the lock set (removed again
    /// when the internal function returns); one input per output, in that
    /// order; the multisig script (`MultiSigScriptV0`), imported into the
    /// address manager (one already recorded kept); output 0 paying
    /// `amount` to its P2SH address; the fee estimated with a 110-byte
    /// signature script per input and a change output when the inputs
    /// exceed the amount plus the allowance; change, when the inputs exceed
    /// the amount plus that fee, to the account's next internal address
    /// under the error gap policy, its row written in the transaction;
    /// every input signed (`signP2PKHMsgTx`); the high-fee check; the
    /// transaction and its credits recorded (OQ5 (b)); the publish; the
    /// filter load of the P2SH address; the multisig output's row. A
    /// failure after the publish commits the transaction and returns Go's
    /// error (OQ7 (c)).
    ///
    /// # Errors
    ///
    /// Each wrapped in `wallet.CreateMultisigTx`: no backend set, kind
    /// `NoPeers`; the store's; the selection's (kind `InsufficientBalance`
    /// when the outputs fall short of the amount plus the allowance); no
    /// output chosen (a target, the amount plus the allowance, of zero or
    /// less with no eligible output, QK-0806), `not enough funds to send
    /// to multisig address`; the
    /// script's (`n_required` negative or above the keys' number, a key
    /// that is not a strict compressed public key); `ImportScript`'s other
    /// than `Exist`; kind `InsufficientBalance` when the inputs fall short
    /// of the amount plus the estimated fee; the change source's (a voting
    /// account, the gap limit under the error policy: kind `Policy`, an
    /// exhausted branch); signing's (a locked wallet: kind `Locked`; a
    /// watching-only wallet: the address manager's); kind `Policy`, `high
    /// fee`, unless the wallet allows high fees; the record's
    /// (`InsertMemPoolTx`, `AddCredit`, marking used); the publish's;
    /// after the publish, the filter load's and `AddMultisigOut`'s, the
    /// transaction then committed.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's CreateMultisigTx arguments, the random source and the clock"
    )]
    pub fn create_multisig_tx_with(
        &self,
        ctx: &Ctx,
        account: u32,
        amount: Amount,
        pubkeys: &[&[u8]],
        n_required: i8,
        min_conf: i32,
        rng: &mut (impl RandomSource + ?Sized),
        received: i64,
    ) -> Result<MultisigTx, AnyError> {
        let op = Op::new("wallet.CreateMultisigTx");
        let req = MultisigReq {
            account,
            amount,
            pubkeys,
            n_required,
            min_conf,
            received,
        };
        let mut locked = self.outpoints();
        let r = self.store().update(|dbtx| -> AfterPublish<MultisigTx> {
            let mut added = Vec::new();
            let r =
                self.tx_to_multisig_internal(ctx, &op, dbtx, &mut locked, &mut added, &req, rng);
            // Go's deferred removal, as txToMultisigInternal returns.
            for k in &added {
                locked.remove(k);
            }
            r
        });
        drop(locked);
        match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(err)) | Err(err) => Err(e!(op, err).into()),
        }
    }

    /// Go's `txToMultisigInternal` (`wallet/createtx.go:565-724`) in the
    /// write transaction `dbtx`, with the lock set `locked` held by the
    /// caller; the outpoints it locks are pushed to `added` for the
    /// caller's deferred removal.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's arguments (grouped), the lock set, the outpoints locked and the stream"
    )]
    fn tx_to_multisig_internal(
        &self,
        ctx: &Ctx,
        op: &Op,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        added: &mut Vec<(Hash, u32)>,
        req: &MultisigReq<'_>,
        rng: &mut (impl RandomSource + ?Sized),
    ) -> AfterPublish<MultisigTx> {
        let wrap = |err: AnyError| -> AnyError { e!(op, err).into() };
        // Go returns the backend's error unwrapped here; the caller wraps.
        let n = self.network_backend()?;
        let (_, top_height) = self.tx_store().main_chain_tip(dbtx)?;

        let fee_est_for_tx = multisig_fee_allowance(self.chain_params().net);
        let amount = req.amount.0;
        let amount_required = Amount(amount.wrapping_add(fee_est_for_tx.0));

        let eligible = self
            .find_eligible_outputs_amount_locked(
                dbtx,
                locked,
                req.account,
                req.min_conf,
                amount_required,
                top_height,
                Amount(0),
                0,
                rng,
            )
            .map_err(wrap)?;
        // Go tests for a nil slice, which is what an empty answer is.
        if eligible.is_empty() {
            return Err(e!(op, "not enough funds to send to multisig address").into());
        }
        for e in &eligible {
            let k = (e.outpoint.hash, e.outpoint.index);
            locked.insert(k);
            added.push(k);
        }

        let mut msgtx = MsgTx::default();
        let mut script_sizes = Vec::with_capacity(eligible.len());
        let mut for_signing = Vec::with_capacity(eligible.len());
        let mut total_input: i64 = 0;
        for e in &eligible {
            msgtx.tx_in.push(new_tx_in(&e.outpoint, e.prev_out.value));
            total_input = total_input.wrapping_add(e.prev_out.value);
            for_signing.push(e.prev_out.clone());
            script_sizes.push(REDEEM_P2SH_SIG_SCRIPT_SIZE);
        }

        let ms_script = stdscript::multi_sig_script_v0(i64::from(req.n_required), req.pubkeys)
            .map_err(|err| wrap(AnyError::foreign(err)))?;
        match self.manager().import_script(dbtx, &ms_script) {
            Ok(_) => {}
            // A script already recorded is kept, its error ignored (Go's comment
            // at `wallet/createtx.go:642`).
            Err(err) if err.is_kind(Kind::Exist) => {}
            Err(err) => return Err(wrap(err)),
        }
        let sc_addr = stdaddr::new_address_script_hash_v0(&ms_script, self.chain_params())
            .map_err(|err| wrap(AnyError::foreign(err)))?;
        let (vers, p2sh_script) = sc_addr.payment_script();
        msgtx.tx_out.push(TxOut {
            value: amount,
            version: vers,
            pk_script: p2sh_script,
        });

        // The estimate assumes change when the inputs exceed the amount
        // plus the allowance; the change is added below against the
        // amount plus the estimated fee (quirk 27).
        let change_size = if total_input > amount.wrapping_add(fee_est_for_tx.0) {
            P2PKH_PK_SCRIPT_SIZE
        } else {
            0
        };
        let fee_size = estimate_serialize_size(&script_sizes, &msgtx.tx_out, change_size);
        let fee_est = purse_txrules::fee_for_serialize_size(self.relay_fee(), fee_size);
        let needed = amount.wrapping_add(fee_est.0);

        if total_input < needed {
            return Err(e!(op, Kind::InsufficientBalance).into());
        }
        if total_input > needed {
            let (pk_script, version) = {
                let mut change_source = P2pkhChangeSource {
                    wallet: self,
                    ctx,
                    account: req.account,
                    gap_policy: GapPolicy::Error,
                    updates: AddressUpdates::Tx(&mut *dbtx),
                };
                // Go returns the change source's error unwrapped here.
                change_source.script()?
            };
            // No dust test (quirk 27).
            msgtx.tx_out.push(TxOut {
                value: total_input.wrapping_sub(needed),
                version,
                pk_script,
            });
        }

        self.sign_p2pkh_msg_tx(&mut msgtx, &for_signing, dbtx)
            .map_err(wrap)?;

        self.check_high_fees(Amount(total_input), &msgtx)
            .map_err(wrap)?;

        // OQ5 (b): the transaction and its credits, recorded before the
        // publish in the same write transaction, as consolidation records
        // its own (`wallet/createtx.go:907-914`), but an output of no value
        // skipped, as `processTransactionRecord` skips it when the
        // transaction comes back (`wallet/chainntfns.go:568-571`; its other
        // case, a ticket commitment, is never an output here). The change
        // is never 0: it is added only when the input total differs from
        // what is needed.
        let rec = self
            .insert_into_tx_mgr(dbtx, &msgtx, req.received)
            .map_err(wrap)?;
        for (i, output) in msgtx.tx_out.iter().enumerate() {
            if output.value == 0 {
                continue;
            }
            self.insert_output_credits(op, dbtx, &rec, i, output)?;
        }

        n.publish_transactions(ctx, std::slice::from_ref(&msgtx))
            .map_err(wrap)?;

        // OQ7 (c): from here on a failure commits the transaction.
        if let Err(err) = n.load_tx_filter(ctx, false, std::slice::from_ref(&sc_addr), &[]) {
            return Ok(Err(wrap(err)));
        }
        if let Err(err) = self.insert_multisig_out_into_tx_mgr(dbtx, &msgtx, 0, req.received) {
            return Ok(Err(wrap(err)));
        }

        let created = CreatedTx {
            msg_tx: msgtx,
            change_addr: None,
            change_index: -1,
            fee: Amount(0),
        };
        Ok(Ok((created, sc_addr, ms_script)))
    }

    /// Go's `insertMultisigOutIntoTxMgr` (`wallet/createtx.go:304-315`):
    /// records output `index` of `tx` as a multisig output
    /// (`AddMultisigOut` with no block), the record made with `received`.
    ///
    /// # Errors
    ///
    /// `AddMultisigOut`'s (each before it writes), unwrapped.
    fn insert_multisig_out_into_tx_mgr(
        &self,
        dbtx: &mut WriteTx<'_>,
        tx: &MsgTx,
        index: u32,
        received: i64,
    ) -> Result<(), AnyError> {
        let rec = TxRecord::from_msg_tx(tx.clone(), received)?;
        self.tx_store().add_multisig_out(dbtx, &rec, None, index)
    }

    /// Go's `FetchP2SHMultiSigOutput` (`wallet/multisig.go:19-74`): in one
    /// read transaction, the multisig output the store tracks at `outpoint`
    /// and the redeem script the address manager holds for its script
    /// hash.
    ///
    /// Go's `ctx` reaches only the database call, which takes no context
    /// here (ADR-0008 item 6).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.FetchP2SHMultiSigOutput`: no record, kind
    /// `NotExist`, `no multisig output for outpoint <hash>:<index>`; the
    /// address manager's redeem-script lookup (`NotExist` with no row for
    /// the script hash, `Invalid` for an address that is not an imported
    /// script); the store's.
    pub fn fetch_p2sh_multisig_output(
        &self,
        outpoint: &OutPoint,
    ) -> Result<P2shMultiSigOutput, AnyError> {
        let op = Op::new("wallet.FetchP2SHMultiSigOutput");
        let params = self.chain_params();
        let (mso, redeem_script) = self
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                let mso = self.tx_store().get_multisig_output(&mut r, outpoint)?;
                // Go ignores this construction's error; a 20-byte hash
                // cannot fail it.
                let addr =
                    stdaddr::new_address_script_hash_v0_from_hash(&mso.script_hash.0, params)
                        .map_err(AnyError::foreign)?;
                let redeem_script = self.manager().redeem_script(&mut r, &addr)?;
                Ok((mso, redeem_script))
            })
            .map_err(|err| AnyError::from(e!(op, err)))?;
        // Go returns this construction's error unwrapped; it cannot fail.
        let p2sh_address =
            stdaddr::new_address_script_hash_v0_from_hash(&mso.script_hash.0, params)
                .map_err(AnyError::foreign)?;
        Ok(P2shMultiSigOutput {
            out_point: mso.outpoint,
            output_amount: Amount(mso.amount),
            containing_block: BlockIdentity {
                hash: Hash(mso.block_hash.0),
                // Go's `int32(mso.BlockHeight)`.
                height: mso.block_height.cast_signed(),
            },
            p2sh_address,
            redeem_script,
            m: mso.m,
            n: mso.n,
            redeemer: mso.spender.map(|s| OutputRedeemer {
                tx_hash: Hash(s.hash.0),
                input_index: s.input,
            }),
        })
    }

    /// Go's `PrepareRedeemMultiSigOutTxOutput` (`wallet/multisig.go:76-101`):
    /// appends to `msg_tx` an output paying `p2sh_output`'s value less the
    /// fee for `msg_tx`'s inputs (each estimated with the 110-byte P2SH
    /// signature script, whatever the multisig's M and N) and that one
    /// output, at the wallet's relay fee, to `pk_script` at script version
    /// 0 (whatever the destination's version; spec 10 quirk 44).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.PrepareRedeemMultiSigOutTxOutput`, kind-less: a
    /// fee at least the output's value, `estimated fee <fee> is above
    /// output value <value>` (both as `dcrutil.Amount` prints them);
    /// `msg_tx` is then unchanged.
    pub fn prepare_redeem_multisig_out_tx_output(
        &self,
        msg_tx: &mut MsgTx,
        p2sh_output: &P2shMultiSigOutput,
        pk_script: &[u8],
    ) -> Result<(), AnyError> {
        let op = Op::new("wallet.PrepareRedeemMultiSigOutTxOutput");
        let script_sizes = vec![REDEEM_P2SH_SIG_SCRIPT_SIZE; msg_tx.tx_in.len()];
        let mut tx_out = TxOut {
            value: 0,
            version: 0,
            pk_script: pk_script.to_vec(),
        };
        let fee_size = estimate_serialize_size(&script_sizes, std::slice::from_ref(&tx_out), 0);
        let fee_est = purse_txrules::fee_for_serialize_size(self.relay_fee(), fee_size);
        if fee_est.0 >= p2sh_output.output_amount.0 {
            return Err(e!(
                op,
                errorf!(
                    "estimated fee {} is above output value {}",
                    fee_est,
                    p2sh_output.output_amount
                )
            )
            .into());
        }
        // The fee is at least 0 and below the value: no wrap.
        tx_out.value = p2sh_output.output_amount.0.wrapping_sub(fee_est.0);
        msg_tx.tx_out.push(tx_out);
        Ok(())
    }
}

/// The arguments of `txToMultisig` that pass through unchanged, with the
/// received time.
struct MultisigReq<'a> {
    account: u32,
    amount: Amount,
    pubkeys: &'a [&'a [u8]],
    n_required: i8,
    min_conf: i32,
    received: i64,
}

#[cfg(test)]
mod tests {
    use purse_errors::DAEMON_SEPARATOR;

    use super::*;
    use crate::consolidate::tests::{has_row, mined, recorded};
    use crate::createtx::FAIL_INSERT;
    use crate::select::prng_source;

    /// OQ5 (b): the record precedes the publish, so a failed record
    /// publishes nothing and rolls the call back.
    #[test]
    fn a_failed_record_publishes_nothing() {
        let (w, backend, funding) = mined(&[300_000_000]);
        let key = w
            .address_at_idx(0, 0, 1)
            .expect("address")
            .pub_key()
            .to_vec();
        let script = stdscript::multi_sig_script_v0(1, &[key.as_slice()]).expect("script");
        let p2sh = stdaddr::new_address_script_hash_v0(&script, w.chain_params()).expect("p2sh");
        FAIL_INSERT.with(|f| f.set(true));
        let mut prng = dcroxide_crypto::rand::Prng::from_seed([1; 32]);
        let err = w
            .create_multisig_tx_with(
                &Ctx::background(),
                0,
                Amount(100_000_000),
                &[key.as_slice()],
                1,
                1,
                &mut prng_source(&mut prng),
                1_800_000_000,
            )
            .unwrap_err();
        assert_eq!(
            err.render(DAEMON_SEPARATOR),
            "wallet.CreateMultisigTx: I/O error: injected record failure"
        );
        assert!(backend.published().is_empty(), "nothing published");
        assert!(!has_row(&w, &p2sh), "the script rolled back");
        let change = w
            .address_at_idx(0, 1, 0)
            .expect("address")
            .address()
            .clone();
        assert!(!has_row(&w, &change), "the change row rolled back");
        assert!(recorded(&w, &funding));
        assert!(!w.locked_outpoint(&funding, 0));
    }

    #[test]
    fn new_tx_in_is_go_s() {
        let op = OutPoint {
            hash: Hash([7; 32]),
            index: 3,
            tree: 1,
        };
        let t = new_tx_in(&op, 99);
        assert_eq!(t.previous_out_point, op);
        assert_eq!(t.value_in, 99);
        assert_eq!(t.sequence, u32::MAX);
        assert_eq!(t.block_height, 0);
        assert_eq!(t.block_index, u32::MAX);
        assert!(t.signature_script.is_empty());
    }
}
