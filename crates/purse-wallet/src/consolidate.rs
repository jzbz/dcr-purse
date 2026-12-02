// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2026 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's consolidation: `Consolidate` with `compressWallet` and
//! `compressWalletInternal` (`wallet/wallet.go:1537-1541`,
//! `wallet/createtx.go:767-920`; spec 10 §4.12).
//!
//! # What is reproduced
//!
//! Everything that reaches the transaction's bytes or a result (QK-0265,
//! ADR-0012 Rule 1): every eligible output at one confirmation
//! (`findEligibleOutputs`, no draw), taken in the store's order, the
//! lowest keys first; at least two required; the change address, when the
//! caller names none, the account's next internal address under the
//! ignore gap policy, its row written in the call's write transaction;
//! inputs added while fewer than `max_num_ins` and while the estimate with
//! 108-byte P2PKH signature scripts and no change stays within the
//! maximum size (100,000 bytes on mainnet, the network's `MaxTxSize`
//! elsewhere); one output, the inputs less the fee for that estimate; a
//! dust output refused with `InsufficientBalance`; signing, the script
//! check of every input, the high-fee check; the publish inside the write
//! transaction; then the transaction and its credits recorded
//! (`insertIntoTxMgr`, `insertCreditsIntoTxMgr`), with no notification
//! (QK-0794) and no filter reload.
//!
//! # What is not
//!
//! - QK-0795 (ADR-0012 Rule 2): Go preallocates two slices of
//!   `maxNumIns` entries, which panics for a negative count and for every
//!   count above 2^45 on a 64-bit host (`makeslice: cap out of range`),
//!   and asks for that much memory up front for a smaller one, which ends
//!   the process where the host cannot meet it. Here the preallocation is
//!   bounded by the number of eligible outputs, and a negative count adds
//!   no input, as 0 does, so the call returns Go's result for 0: the
//!   output is dust and the error `InsufficientBalance` (Rule 2(a)). A
//!   positive count spends up to that many eligible outputs and
//!   publishes, also a count Go cannot allocate, where Go panics or exits
//!   (decided 2026-12-02: the success is Go's own result for every count
//!   it can allocate).
//! - QK-0793 (OQ7 (c), decided 2026-11-29): when recording the
//!   transaction or its credits fails after the publish, Go's rollback
//!   removes the change address's row when the call created it. Here no
//!   step after the publish rolls anything back: the write transaction
//!   commits what it holds and Go's error is still returned. The record
//!   steps fail before they write, apart from a store failure; a commit
//!   that then fails returns the store's error in place of Go's.
//!
//! # Memory after a rolled-back call
//!
//! As for the multisig path (module `multisig`): the lock set holds none
//! of the inputs, the internal cursor stays advanced when the change
//! address was taken (QK-0796), and the address manager's cache holds
//! nothing read in the rolled-back transaction.

use std::collections::HashSet;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{CurrencyNet, MsgTx, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_store::WriteTx;
use purse_txrules::txsizes::{REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size};

use crate::addresses::{AddressUpdates, GapPolicy};
use crate::ctx::Ctx;
use crate::multisig::{AfterPublish, new_tx_in};
use crate::sign::validate_msg_tx;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// The size limit consolidation keeps to on mainnet, dcrd's standardness
/// limit (`maxStandardTxSize`, `wallet/createtx.go:841-846`).
pub const MAINNET_CONSOLIDATION_MAX_TX_SIZE: i64 = 100_000;

/// The minimum confirmations consolidation selects at
/// (`wallet/createtx.go:798`).
pub const CONSOLIDATION_MIN_CONF: i32 = 1;

impl Wallet {
    /// Go's `Consolidate` (`wallet/wallet.go:1537-1541`): spends up to
    /// `inputs` of `account`'s confirmed outputs, the lowest keys first,
    /// to one output paying `address`, or the account's next internal
    /// address when it is `None`; records and publishes the transaction
    /// and returns its hash. Records at the system clock's time; see
    /// [`consolidate_with`](Self::consolidate_with).
    ///
    /// # Errors
    ///
    /// As [`consolidate_with`](Self::consolidate_with).
    pub fn consolidate(
        &self,
        ctx: &Ctx,
        inputs: i64,
        account: u32,
        address: Option<&Address>,
    ) -> Result<Hash, AnyError> {
        self.consolidate_with(ctx, inputs, account, address, unix_now())
    }

    /// [`consolidate`](Self::consolidate) recording the transaction with
    /// `received` (Unix seconds) as its received time, where Go reads its
    /// clock. Nothing is drawn: the selection is not random, signing uses
    /// RFC 6979 nonces.
    ///
    /// The steps, in Go's order (`compressWalletInternal`; see the module
    /// documentation), with the outpoint lock set held (a call from the
    /// thread holding [`hold_outpoints`](Self::hold_outpoints) deadlocks)
    /// and in one write transaction: the network backend is read; the main chain tip; every
    /// eligible output of `account` at one confirmation; fewer than two is
    /// an error; each is added to the lock set (removed again when the
    /// internal function returns); with no `address`, the change address
    /// (the account's next internal address, account 0's for the imported
    /// account, under the ignore gap policy, which past the gap limit
    /// loads each new batch of the gap limit's addresses into the
    /// backend's filter); output 0 paying it nothing; inputs added in the
    /// store's order while fewer than `inputs` and while the estimate stays
    /// within the maximum size; output 0 set to the inputs less the fee
    /// for the estimate (Go's `int64` arithmetic, wrapping), refused when
    /// dust; every input signed and checked against its script; the
    /// high-fee check; the publish; then the transaction recorded and its
    /// credits added (a failure there commits the transaction and returns
    /// Go's error, OQ7 (c)).
    ///
    /// `inputs` is Go's `int` (64 bits).
    ///
    /// # Errors
    ///
    /// Each wrapped in `wallet.Consolidate`: no backend set, kind
    /// `NoPeers`; the store's; fewer than two eligible outputs, `too few
    /// outputs to consolidate`; the change address's (a voting account:
    /// kind `Invalid`; the backend's filter load past the gap limit; an
    /// exhausted branch); kind `InsufficientBalance` when the output would
    /// be dust (always for `inputs` of 0 or less, QK-0795); signing's (a
    /// locked wallet: kind `Locked`; a watching-only wallet: the address
    /// manager's); the script check's (kind `ScriptFailure`); kind
    /// `Policy`, `high fee`, unless the wallet allows high fees; the
    /// publish's; after the publish, `InsertMemPoolTx`'s, `AddCredit`'s
    /// and marking used's, the transaction then committed.
    pub fn consolidate_with(
        &self,
        ctx: &Ctx,
        inputs: i64,
        account: u32,
        address: Option<&Address>,
        received: i64,
    ) -> Result<Hash, AnyError> {
        let op = Op::new("wallet.Consolidate");
        let mut locked = self.outpoints();
        let r = self.store().update(|dbtx| -> AfterPublish<Hash> {
            let mut added = Vec::new();
            let r = self.compress_wallet_internal(
                ctx,
                &op,
                dbtx,
                &mut locked,
                &mut added,
                inputs,
                account,
                address,
                received,
            );
            // Go's deferred removal, as compressWalletInternal returns.
            for k in &added {
                locked.remove(k);
            }
            r
        });
        drop(locked);
        match r {
            Ok(Ok(hash)) => Ok(hash),
            Ok(Err(err)) | Err(err) => Err(e!(op, err).into()),
        }
    }

    /// Go's `compressWalletInternal` (`wallet/createtx.go:785-920`) in the
    /// write transaction `dbtx`, with the lock set `locked` held by the
    /// caller; the outpoints it locks are pushed to `added` for the
    /// caller's deferred removal.
    #[allow(
        clippy::too_many_arguments,
        reason = "Go's arguments, the lock set, the outpoints locked and the clock"
    )]
    fn compress_wallet_internal(
        &self,
        ctx: &Ctx,
        op: &Op,
        dbtx: &mut WriteTx<'_>,
        locked: &mut HashSet<(Hash, u32)>,
        added: &mut Vec<(Hash, u32)>,
        max_num_ins: i64,
        account: u32,
        change_addr: Option<&Address>,
        received: i64,
    ) -> AfterPublish<Hash> {
        let wrap = |err: AnyError| -> AnyError { e!(op, err).into() };
        let n = self.network_backend().map_err(wrap)?;

        let (_, tip_height) = self.tx_store().main_chain_tip(dbtx)?;
        let eligible = self
            .find_eligible_outputs_locked(dbtx, locked, account, CONSOLIDATION_MIN_CONF, tip_height)
            .map_err(wrap)?;
        if eligible.len() <= 1 {
            return Err(e!(op, "too few outputs to consolidate").into());
        }
        for e in &eligible {
            let k = (e.outpoint.hash, e.outpoint.index);
            locked.insert(k);
            added.push(k);
        }

        let (vers, pk_script) = match change_addr {
            Some(addr) => addr.payment_script(),
            None => {
                // Go: `const accountName = ""`, not used.
                let addr = self
                    .new_change_address_with(
                        ctx,
                        op,
                        &mut AddressUpdates::Tx(&mut *dbtx),
                        b"",
                        account,
                        GapPolicy::Ignore,
                    )
                    .map_err(wrap)?;
                addr.payment_script()
            }
        };
        let mut msgtx = MsgTx::default();
        msgtx.tx_out.push(TxOut {
            value: 0,
            version: vers,
            pk_script,
        });

        // Mainnet keeps to the standardness limit; other networks to the
        // protocol's.
        let maximum_tx_size = if self.chain_params().net == CurrencyNet::MAIN_NET {
            MAINNET_CONSOLIDATION_MAX_TX_SIZE
        } else {
            i64::try_from(self.chain_params().max_tx_size).unwrap_or(i64::MAX)
        };

        // QK-0795: Go's `make(_, 0, maxNumIns)`, bounded by the eligible
        // outputs (a negative count preallocates nothing).
        let cap = usize::try_from(max_num_ins)
            .unwrap_or(0)
            .min(eligible.len());
        let mut total_added: i64 = 0;
        let mut script_sizes: Vec<i64> = Vec::with_capacity(cap);
        let mut sz_est: i64 = 0;
        let mut for_signing: Vec<TxOut> = Vec::with_capacity(cap);
        let mut prev_scripts: Vec<Vec<u8>> = Vec::with_capacity(cap);
        let mut count: i64 = 0;
        for e in &eligible {
            if count >= max_num_ins {
                break;
            }
            // Break when another input would breach the maximum size.
            script_sizes.push(REDEEM_P2PKH_SIG_SCRIPT_SIZE);
            let new_sz_est = estimate_serialize_size(&script_sizes, &msgtx.tx_out, 0);
            if new_sz_est > maximum_tx_size {
                break;
            }
            sz_est = new_sz_est;
            msgtx.tx_in.push(new_tx_in(&e.outpoint, e.prev_out.value));
            total_added = total_added.wrapping_add(e.prev_out.value);
            for_signing.push(e.prev_out.clone());
            prev_scripts.push(e.prev_out.pk_script.clone());
            count = count.saturating_add(1);
        }

        let fee_rate = self.relay_fee();
        let fee_est = purse_txrules::fee_for_serialize_size(fee_rate, sz_est);
        // Output 0 is the only output.
        for output in msgtx.tx_out.iter_mut().take(1) {
            output.value = total_added.wrapping_sub(fee_est.0);
            if purse_txrules::is_dust_output(output, fee_rate) {
                return Err(e!(op, Kind::InsufficientBalance).into());
            }
        }

        self.sign_p2pkh_msg_tx(&mut msgtx, &for_signing, dbtx)
            .map_err(wrap)?;
        validate_msg_tx(op, &msgtx, &prev_scripts).map_err(wrap)?;

        self.check_high_fees(Amount(total_added), &msgtx)
            .map_err(wrap)?;

        n.publish_transactions(ctx, std::slice::from_ref(&msgtx))
            .map_err(wrap)?;

        // OQ7 (c): from here on a failure commits the transaction.
        let rec = match self.insert_into_tx_mgr(dbtx, &msgtx, received) {
            Ok(rec) => rec,
            Err(err) => return Ok(Err(wrap(err))),
        };
        if let Err(err) = self.insert_credits_into_tx_mgr(op, dbtx, &msgtx, &rec) {
            return Ok(Err(err));
        }

        // Go logs "Successfully consolidated funds in transaction <hash>";
        // not written (no logger before Phase 8).
        Ok(Ok(msgtx.tx_hash()))
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small amounts and heights"
)]
pub(crate) mod tests {
    use std::sync::Arc;

    use dcroxide_gcs::{FilterV2, blockcf2};
    use dcroxide_wire::{BlockHeader, OutPoint, TxIn};
    use purse_snacl::{Limits, OsRandom};
    use purse_store::{Hash32, HeaderBytes, OpenOptions, Store};
    use purse_udb::txstore::{BlockMeta, TxRecord};

    use super::*;
    use crate::createtx::FAIL_INSERT;
    use crate::{Config, ScriptedBackend};

    /// An unlocked simnet wallet on a store in memory with the scripted
    /// backend, account 0's external branch recorded through child 3 and
    /// no internal row, and one mined transaction paying each of
    /// `amounts` to account 0's external child 0; returns the funding
    /// transaction's hash.
    pub(crate) fn mined(amounts: &[i64]) -> (Wallet, Arc<ScriptedBackend>, Hash) {
        let params = dcroxide_chaincfg::simnet_params();
        let store: Store = OpenOptions::new()
            .create_on_backend(redb::backends::InMemoryBackend::new(), |_| Ok(()))
            .expect("store");
        crate::create(
            &store,
            &params,
            b"public",
            b"private",
            Some(&[4; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let cfg = Config {
            gap_limit: 20,
            relay_fee: Amount(100_000),
            ..Config::default()
        };
        let genesis = params.genesis_hash;
        let w = Wallet::open(
            Arc::new(store),
            params,
            b"public",
            cfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open");
        w.unlock(b"private", None).expect("unlock");
        let backend = Arc::new(ScriptedBackend::new());
        w.set_network_backend(Some(backend.clone()));
        let pay = w
            .address_at_idx(0, 0, 0)
            .expect("address")
            .payment_script()
            .1;
        let msg = MsgTx {
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash([0xee; 32]),
                    index: 0,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 0,
                block_height: 0,
                block_index: 0,
                signature_script: Vec::new(),
            }],
            tx_out: amounts
                .iter()
                .map(|&value| TxOut {
                    value,
                    version: 0,
                    pk_script: pay.clone(),
                })
                .collect(),
            ..MsgTx::default()
        };
        let hash = msg.tx_hash();
        let n = u32::try_from(amounts.len()).expect("count");
        let rec = TxRecord::from_msg_tx(msg, 1_800_000_000).expect("record");
        let header = BlockHeader {
            version: 0,
            prev_block: genesis,
            merkle_root: Hash::ZERO,
            stake_root: Hash::ZERO,
            vote_bits: 1,
            final_state: [0; 6],
            voters: 0,
            fresh_stake: 0,
            revocations: 0,
            pool_size: 0,
            bits: 0,
            sbits: 0,
            height: 1,
            size: 0,
            timestamp: 1_700_000_001,
            nonce: 0,
            extra_data: [0; 32],
            stake_version: 0,
        };
        let bh = Hash32(header.block_hash().0);
        let bytes = HeaderBytes(header.serialize());
        let meta = BlockMeta::from_header(&bh, &bytes);
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        w.store()
            .update(|tx| -> Result<(), AnyError> {
                w.manager().sync_account_to_addr_index(tx, 0, 3, 0)?;
                let ts = w.tx_store();
                ts.extend_main_chain(tx, &bytes, &bh, Some(empty.bytes()))?;
                ts.insert_mined_tx(tx, &rec, &bh)?;
                for i in 0..n {
                    ts.add_credit(tx, &rec, Some(&meta), i, false, 0)?;
                }
                Ok(())
            })
            .expect("mine");
        (w, backend, hash)
    }

    pub(crate) fn has_row(w: &Wallet, addr: &Address) -> bool {
        w.store()
            .view(|tx| {
                let mut r = tx;
                w.manager().address(&mut r, addr)
            })
            .is_ok()
    }

    pub(crate) fn recorded(w: &Wallet, hash: &Hash) -> bool {
        w.store()
            .view(|tx| {
                let mut r = tx;
                w.tx_store().tx_details(&mut r, &Hash32(hash.0))
            })
            .is_ok()
    }

    /// OQ7 (c), QK-0793: recording the transaction fails after the
    /// publish. Go rolls the write transaction back, and on this wallet
    /// (no internal row, no used internal address) that removes the change
    /// address's row the call wrote. Here the row is committed and Go's
    /// error returned.
    #[test]
    fn a_failure_after_the_publish_keeps_the_change_row() {
        let (w, backend, funding) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        let change = w
            .address_at_idx(0, 1, 0)
            .expect("address")
            .address()
            .clone();
        assert!(!has_row(&w, &change));
        FAIL_INSERT.with(|f| f.set(true));
        let err = w
            .consolidate_with(&Ctx::background(), 10, 0, None, 1_800_000_000)
            .unwrap_err();
        assert_eq!(
            err.render(purse_errors::DAEMON_SEPARATOR),
            "wallet.Consolidate: I/O error: injected record failure"
        );
        let published = backend.published();
        assert_eq!(published.len(), 1, "published before the failure");
        let hash = published[0][0].tx_hash();
        assert!(has_row(&w, &change), "the change row committed");
        assert!(!recorded(&w, &hash), "the failed record wrote nothing");
        assert!(recorded(&w, &funding));
        assert!(!w.locked_outpoint(&funding, 0), "the lock set released");
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 1);
    }

    /// The same failure before the publish (a refused publish) rolls the
    /// row back, as Go does: the contrast that shows the row above is kept
    /// by OQ7 (c) and not by the wallet's earlier state.
    #[test]
    fn a_failed_publish_rolls_the_change_row_back() {
        let (w, backend, _) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        backend.script_publish(Err(crate::ScriptedError::new(Kind::Other, "refused")));
        let err = w
            .consolidate_with(&Ctx::background(), 10, 0, None, 1_800_000_000)
            .unwrap_err();
        assert_eq!(
            err.render(purse_errors::DAEMON_SEPARATOR),
            "wallet.Consolidate: refused"
        );
        let change = w
            .address_at_idx(0, 1, 0)
            .expect("address")
            .address()
            .clone();
        assert!(!has_row(&w, &change));
        assert_eq!(w.bip0044_branch_next_indexes(0).expect("indexes").1, 1);
    }

    /// QK-0795: a count past Go's allocation limit (Go panics, `makeslice:
    /// cap out of range`) spends every eligible output and publishes; the
    /// preallocation is bounded by the eligible outputs.
    #[test]
    fn a_huge_count_spends_every_output() {
        let (w, backend, funding) = mined(&[50_000_000, 60_000_000, 70_000_000]);
        w.consolidate_with(&Ctx::background(), i64::MAX, 0, None, 1_800_000_000)
            .expect("consolidated");
        let tx = &backend.published()[0][0];
        assert_eq!(tx.tx_in.len(), 3);
        assert!(
            tx.tx_in
                .iter()
                .all(|i| i.previous_out_point.hash == funding)
        );
    }

    /// The credits consolidation records test no value, as Go's
    /// `insertCreditsIntoTxMgr` does not: an output of 0 atoms is credited
    /// and its address marked used. Only the multisig send skips it
    /// (QK-0797). Consolidation itself never makes one: an output of no
    /// value is dust at every relay fee.
    #[test]
    fn the_credits_test_no_value() {
        let (w, _, funding) = mined(&[50_000_000]);
        let addr = w.address_at_idx(0, 0, 2).expect("address");
        let msg = MsgTx {
            tx_in: vec![new_tx_in(
                &OutPoint {
                    hash: funding,
                    index: 0,
                    tree: 0,
                },
                50_000_000,
            )],
            tx_out: vec![TxOut {
                value: 0,
                version: 0,
                pk_script: addr.payment_script().1,
            }],
            ..MsgTx::default()
        };
        let (credits, last_used) = w
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let rec = w.insert_into_tx_mgr(tx, &msg, 1_800_000_000)?;
                w.insert_credits_into_tx_mgr(&Op::new("wallet.Consolidate"), tx, &msg, &rec)?;
                let credits = w.tx_store().unspent_outputs(tx)?;
                let used = w
                    .manager()
                    .account_properties(tx, 0)?
                    .last_used_external_index;
                Ok((credits, used))
            })
            .expect("recorded");
        let held: Vec<_> = credits
            .iter()
            .map(|c| (c.outpoint.hash, c.outpoint.index, c.amount))
            .collect();
        assert_eq!(held, [(msg.tx_hash(), 0, 0)], "the 0-atom credit");
        assert_eq!(last_used, 2, "child 2 marked used");
    }
}
