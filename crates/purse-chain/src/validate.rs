// Copyright (c) 2018 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Context-free consensus validation ported from dcrwallet's
//! `validate/validate.go` at parity pin `54b85b33`.

use dcroxide_chainhash::{Hash, hash_slices_x8};
use dcroxide_gcs::FilterV2;
use dcroxide_standalone::{
    calc_combined_tx_tree_merkle_root, calc_tx_tree_merkle_root, verify_inclusion_proof,
};
use dcroxide_wire::{BlockHeader, CurrencyNet, MsgBlock};
use purse_errors::{AnyError, Kind, Op, e};

/// Height of activation for DCP0005 on testnet3 (dcrwallet
/// `validate.DCP0005ActiveHeightTestNet3`).
pub const DCP0005_ACTIVE_HEIGHT_TESTNET3: i32 = 323_328;

/// Height of activation for DCP0005 on mainnet (dcrwallet
/// `validate.DCP0005ActiveHeightMainNet`).
pub const DCP0005_ACTIVE_HEIGHT_MAINNET: i32 = 431_488;

/// Expected cumulative hash of all pre-DCP0005 v2 committed filters on
/// testnet3.
const PRE_DCP0005_CFILTER_HASH_TESTNET3: &str =
    "619c08f5adda6f834212bbdaee3002fdc4efed731477af6c0fed490bbe2488d0";

/// Expected cumulative hash of all pre-DCP0005 v2 committed filters on
/// mainnet.
const PRE_DCP0005_CFILTER_HASH_MAINNET: &str =
    "f95e09f9ded38f8d6c32e5158a1f286633881393659218c63f5ab0fc86b36c83";

/// Recreate the merkle roots of regular and stake transactions from a block
/// and compare them against the header's `merkle_root` and `stake_root`
/// (dcrwallet `validate.MerkleRoots`).
pub fn merkle_roots(block: &MsgBlock) -> Result<(), AnyError> {
    let mroot = calc_tx_tree_merkle_root(&block.transactions);
    if block.header.merkle_root != mroot {
        let block_hash = block.block_hash();
        let op = Op::from_string(format!("validate.MerkleRoots({block_hash})"));
        return Err(e!(op, Kind::Consensus, "invalid regular merkle root").into());
    }
    let sroot = calc_tx_tree_merkle_root(&block.stransactions);
    if block.header.stake_root != sroot {
        let block_hash = block.block_hash();
        let op = Op::from_string(format!("validate.MerkleRoots({block_hash})"));
        return Err(e!(op, Kind::Consensus, "invalid stake merkle root").into());
    }
    Ok(())
}

/// Recreate the DCP0005 combined regular + stake transaction merkle root and
/// compare it against `block.header.merkle_root` (dcrwallet
/// `validate.DCP0005MerkleRoot`).
pub fn dcp0005_merkle_root(block: &MsgBlock) -> Result<(), AnyError> {
    let mroot = calc_combined_tx_tree_merkle_root(&block.transactions, &block.stransactions);
    if block.header.merkle_root != mroot {
        let block_hash = block.block_hash();
        let op = Op::from_string(format!("validate.DCP0005MerkleRoot({block_hash})"));
        return Err(e!(op, Kind::Consensus, "invalid combined merkle root").into());
    }
    Ok(())
}

/// Verify that the given version-2 committed filter is committed to in
/// `header.stake_root` once DCP0005 is active (dcrwallet
/// `validate.CFilterV2HeaderCommitment`).
///
/// For mainnet blocks below [`DCP0005_ACTIVE_HEIGHT_MAINNET`] and testnet3
/// blocks below [`DCP0005_ACTIVE_HEIGHT_TESTNET3`], returns `Ok(())` without
/// checking the proof (those filters are validated cumulatively via
/// [`pre_dcp0005_cfilter_hash`]).
pub fn cfilter_v2_header_commitment(
    net: CurrencyNet,
    header: &BlockHeader,
    filter: &FilterV2,
    leaf_index: u32,
    proof: &[Hash],
) -> Result<(), AnyError> {
    match net {
        CurrencyNet::TEST_NET3 if header.height < DCP0005_ACTIVE_HEIGHT_TESTNET3 as u32 => {
            return Ok(());
        }
        CurrencyNet::MAIN_NET if header.height < DCP0005_ACTIVE_HEIGHT_MAINNET as u32 => {
            return Ok(());
        }
        _ => {}
    }

    let filter_hash = filter.hash();
    let root = header.stake_root;
    if !verify_inclusion_proof(&root, &filter_hash, leaf_index, proof) {
        let block_hash = header.block_hash();
        let op = Op::from_string(format!("validate.CFilterV2HeaderCommitment({block_hash})"));
        return Err(e!(
            op,
            Kind::Consensus,
            "invalid header inclusion proof for cfilterv2"
        )
        .into());
    }
    Ok(())
}

/// Verify that each `(header, filter, leaf_index, proof)` in `items` satisfies
/// [`cfilter_v2_header_commitment`], hashing eligible non-empty filters 8 at a
/// time with multi-buffer BLAKE-256 (`dcroxide_chainhash::hash_slices_x8`).
///
/// Returns the slice index and exact consensus error of the first failing item
/// in input order.
pub fn cfilter_v2_header_commitments_batch(
    net: CurrencyNet,
    items: &[(&BlockHeader, &FilterV2, u32, &[Hash])],
) -> Result<(), (usize, AnyError)> {
    let min_height = match net {
        CurrencyNet::TEST_NET3 => Some(DCP0005_ACTIVE_HEIGHT_TESTNET3 as u32),
        CurrencyNet::MAIN_NET => Some(DCP0005_ACTIVE_HEIGHT_MAINNET as u32),
        _ => None,
    };

    let mut active: Vec<(usize, bool)> = Vec::new();
    let mut non_empty_slices: Vec<&[u8]> = Vec::new();
    for (idx, (header, filter, _, _)) in items.iter().enumerate() {
        if let Some(min_h) = min_height
            && header.height < min_h
        {
            continue;
        }
        let bytes = filter.bytes();
        if bytes.is_empty() {
            active.push((idx, true));
        } else {
            active.push((idx, false));
            non_empty_slices.push(bytes);
        }
    }
    if active.is_empty() {
        return Ok(());
    }

    let mut hashes: Vec<Hash> = Vec::with_capacity(non_empty_slices.len());
    let (chunks, rem) = non_empty_slices.as_chunks::<8>();
    for chunk in chunks {
        hashes.extend_from_slice(&hash_slices_x8(*chunk));
    }
    for slice in rem {
        hashes.push(dcroxide_chainhash::hash_h(slice));
    }

    let mut hash_cursor = 0usize;
    for (idx, is_empty) in active {
        let filter_hash = if is_empty {
            Hash::ZERO
        } else {
            let h = hashes[hash_cursor];
            hash_cursor = hash_cursor.saturating_add(1);
            h
        };
        let (header, _, leaf_index, proof) = items[idx];
        let root = header.stake_root;
        if !verify_inclusion_proof(&root, &filter_hash, leaf_index, proof) {
            let block_hash = header.block_hash();
            let op = Op::from_string(format!("validate.CFilterV2HeaderCommitment({block_hash})"));
            return Err((
                idx,
                e!(
                    op,
                    Kind::Consensus,
                    "invalid header inclusion proof for cfilterv2"
                )
                .into(),
            ));
        }
    }
    Ok(())
}

/// Check that the cumulative hash of pre-DCP0005 v2 committed filters matches
/// the hardcoded target hash for `net` (dcrwallet
/// `validate.PreDCP0005CFilterHash`).
pub fn pre_dcp0005_cfilter_hash(net: CurrencyNet, cf_set_hash: &Hash) -> Result<(), AnyError> {
    let target_hex = match net {
        CurrencyNet::TEST_NET3 => PRE_DCP0005_CFILTER_HASH_TESTNET3,
        CurrencyNet::MAIN_NET => PRE_DCP0005_CFILTER_HASH_MAINNET,
        _ => return Err(e!(format!("unknown network {}", net.0)).into()),
    };

    let target: Hash = target_hex
        .parse()
        .map_err(|err| e!(format!("invalid hardcoded cfilter target hash: {err}")))?;

    if target != *cf_set_hash {
        return Err(e!(format!(
            "hash of provided cfilters {cf_set_hash} does not match expected hash {target}"
        ))
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod batch_cfilter_tests {
    use super::*;
    use dcroxide_gcs::blockcf2;

    #[test]
    fn batch_cfilter_commitments_match_single_including_empty_and_failures() {
        let mut hdrs = Vec::new();
        let mut filters = Vec::new();
        for i in 0..11u32 {
            let (mut hdr, _) = BlockHeader::from_bytes(&[0u8; 180]).expect("hdr");
            hdr.height = (DCP0005_ACTIVE_HEIGHT_MAINNET as u32).wrapping_add(i);
            let f = if i == 4 {
                FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("empty")
            } else {
                let data = [i.to_le_bytes()];
                let refs: [&[u8]; 1] = [&data[0]];
                FilterV2::new(blockcf2::B, blockcf2::M, [i as u8; 16], &refs).expect("filter")
            };
            // Single-leaf merkle tree: stake_root == filter.hash() with empty proof.
            hdr.stake_root = f.hash();
            hdrs.push(hdr);
            filters.push(f);
        }

        let items: Vec<(&BlockHeader, &FilterV2, u32, &[Hash])> = hdrs
            .iter()
            .zip(filters.iter())
            .map(|(h, f)| (h, f, 0u32, &[][..]))
            .collect();
        cfilter_v2_header_commitments_batch(CurrencyNet::MAIN_NET, &items)
            .expect("all valid commitments pass");

        // Corrupt item 9 (after the first 8-lane chunk) and confirm exact index.
        hdrs[9].stake_root = Hash([0xaau8; 32]);
        let bad_items: Vec<(&BlockHeader, &FilterV2, u32, &[Hash])> = hdrs
            .iter()
            .zip(filters.iter())
            .map(|(h, f)| (h, f, 0u32, &[][..]))
            .collect();
        let (bad_idx, err) = cfilter_v2_header_commitments_batch(CurrencyNet::MAIN_NET, &bad_items)
            .expect_err("corrupt item 9 fails");
        assert_eq!(bad_idx, 9);
        assert!(err.is_kind(Kind::Consensus));
    }
}
