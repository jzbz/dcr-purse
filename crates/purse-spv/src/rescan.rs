// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! In-memory SPV transaction filter matching (`spv/rescan.go`, Spec 14 §4.24)
//! and treasury-spend verification (`spv/sync.go:955-1012`, Spec 14 §4.19).

use dcroxide_chaincfg::Params;
use dcroxide_dcrec::secp256k1::schnorr;
use dcroxide_stake::{TxType, check_tspend as stake_check_tspend, determine_tx_type};
use dcroxide_txscript::{SIG_HASH_ALL, calc_signature_hash_checked, stdscript};
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TX_TREE_STAKE};
use purse_wallet::{RescanFilter, Wallet};

/// Matches every transaction in `block` against `filter`, mutating `filter` to
/// watch newly discovered outputs during the same pass (`spv/rescan.go:20-86`,
/// Spec 14 §4.24).
///
/// Order: **stake tree first, then regular tree**. Inputs are skipped on
/// `i == 0` when the transaction type is regular (coinbase, or unrecognized
/// first stake-tree tx) and input `0` is skipped on `SSGen` votes (stakebase).
/// Spent outpoints are never removed from `filter`.
#[must_use]
pub fn rescan_block(filter: &mut RescanFilter, params: &Params, block: &MsgBlock) -> Vec<MsgTx> {
    let mut matched = Vec::new();
    rescan_tree(
        filter,
        params,
        &block.stransactions,
        TX_TREE_STAKE,
        &mut matched,
    );
    rescan_tree(
        filter,
        params,
        &block.transactions,
        TX_TREE_REGULAR,
        &mut matched,
    );
    matched
}

fn rescan_tree(
    filter: &mut RescanFilter,
    params: &Params,
    txs: &[MsgTx],
    tree: i8,
    matched: &mut Vec<MsgTx>,
) {
    for (i, tx) in txs.iter().enumerate() {
        let tx_type = if tree == TX_TREE_REGULAR {
            TxType::Regular
        } else {
            determine_tx_type(tx)
        };

        let mut is_match = false;
        let skip_inputs = i == 0 && tx_type == TxType::Regular;
        if !skip_inputs {
            let start_in = usize::from(tx_type == TxType::SSGen);
            for tx_in in tx.tx_in.iter().skip(start_in) {
                if filter.exists_unspent_outpoint(&tx_in.previous_out_point) {
                    is_match = true;
                    break;
                }
            }
        }

        let mut cached_hash = None;
        for (vout, tx_out) in tx.tx_out.iter().enumerate() {
            let (_, addrs) = stdscript::extract_addrs(tx_out.version, &tx_out.pk_script, params);
            for addr in &addrs {
                if filter.exists_address(addr) {
                    let tx_hash = *cached_hash.get_or_insert_with(|| tx.tx_hash());
                    let Ok(index) = u32::try_from(vout) else {
                        continue;
                    };
                    let op = OutPoint {
                        hash: tx_hash,
                        index,
                        tree,
                    };
                    if !filter.exists_unspent_outpoint(&op) {
                        filter.add_unspent_outpoint(op);
                    }
                    is_match = true;
                }
            }
        }

        if is_match {
            matched.push(tx.clone());
        }
    }
}

/// Filters unmined `txs` against `filter` without mutating it
/// (`spv/rescan.go:90-115`, Spec 14 §4.24).
#[must_use]
pub fn filter_relevant(filter: &RescanFilter, params: &Params, txs: &[MsgTx]) -> Vec<MsgTx> {
    let mut out = Vec::new();
    for tx in txs {
        let mut hit = false;
        for tx_in in &tx.tx_in {
            if filter.exists_unspent_outpoint(&tx_in.previous_out_point) {
                hit = true;
                break;
            }
        }
        if !hit {
            'outs: for tx_out in &tx.tx_out {
                let (_, addrs) =
                    stdscript::extract_addrs(tx_out.version, &tx_out.pk_script, params);
                for addr in &addrs {
                    if filter.exists_address(addr) {
                        hit = true;
                        break 'outs;
                    }
                }
            }
        }
        if hit {
            out.push(tx.clone());
        }
    }
    out
}

/// Verifies a treasury-spend Schnorr signature over `tx`
/// (`spv/sync.go:955-981`, Spec 14 §4.19).
#[must_use]
pub fn verify_tspend_signature(tx: &MsgTx, sig_bytes: &[u8], pubkey_bytes: &[u8]) -> bool {
    let Ok(sig) = schnorr::parse_signature(sig_bytes) else {
        return false;
    };
    let Ok(pk) = schnorr::parse_pub_key(pubkey_bytes) else {
        return false;
    };
    let Ok(sighash) = calc_signature_hash_checked(&[], SIG_HASH_ALL, tx, 0) else {
        return false;
    };
    sig.verify(&sighash, &pk)
}

/// Validates whether `tx` is a well-formed, unexpired, Pi-key-signed treasury
/// spend (`spv/sync.go:983-1012`, Spec 14 §4.19).
#[must_use]
pub fn check_tspend(wallet: &Wallet, tx: &MsgTx) -> bool {
    let Ok((sig_bytes, pubkey_bytes)) = stake_check_tspend(tx) else {
        return false;
    };
    let (_, tip_height) = wallet.main_chain_tip();
    let Ok(tip_u32) = u32::try_from(tip_height) else {
        return false;
    };
    if tip_u32 > tx.expiry {
        return false;
    }
    if !wallet.chain_params().pi_key_exists(&pubkey_bytes) {
        return false;
    }
    verify_tspend_signature(tx, &sig_bytes, &pubkey_bytes)
}
