// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live Go oracle differentials for the Phase 5 exit scenarios
//! (`docs/dcr-purse-project-brief.md`, Phase 5 Exit) via
//! `tools/oracle/cmd/chain`:
//!
//! 1. **Recorded simnet chain history (`wallet.p8.simnet_history`):**
//!    Replays a deterministic simnet chain history with multiple accounts,
//!    regular funding/spends, tickets (`SStx`), votes (`SSGen`), revocations
//!    (`SSRtx`), an unmined double-spent transaction (`RemovedTransactionNotification`),
//!    a competing-fork reorg that detaches a voted block and switches onto a
//!    longer branch with a re-vote + revocation + mined conflict, and a final
//!    `RescanFromHeight(0)` against a scripted fake backend:
//!    - **Genesis birthday:** asserts exact Go/Rust equality of every captured
//!      notification (`tx_events`, `account_events`, `tip_events`,
//!      `removed_events`), tip, rescan point, detached hashes, balances,
//!      `StakeInfo`, and full observable logical exports (`purse-export 2`).
//!    - **Post-genesis resolved birthday (height 3, ADR-0019 FB6 / FB2-FB3):**
//!      replays the same history with Rust omitting below-birthday cfilters
//!      `1..=2` and fetching them on demand during `RescanFromHeight(0)` without
//!      persisting them; asserts equal notifications, raw observable export
//!      divergence in `[cfilters]`, and exact observable export equality under
//!      `Export::project_cfilters_fb6()`.
//! 2. **Same-seed restore discovery matrix (`wallet.p8.same_seed_restore`):**
//!    Restores fresh wallets from the same seed against scripted histories
//!    across **both** discovery variants (`exists-address index` via
//!    `UsedAddressesQuerier` and `committed filters` SPV) and all four matrix
//!    points:
//!    - Default gap limits (`gap_limit = 20, account_gap_limit = 10`) on SLIP0044
//!      (verifying legacy-to-SLIP0044 auto-upgrade on both sides),
//!    - Default gap limits (`gap_limit = 20, account_gap_limit = 10`) with
//!      legacy-only activity (verifying both sides preserve legacy coin type),
//!    - Small gap limits (`gap_limit = 5, account_gap_limit = 3`) verifying both
//!      sides stop at the identical address-gap and account-gap cutoffs,
//!    - Raised gap limits (`gap_limit = 35, account_gap_limit = 15`) verifying
//!      both sides discover addresses past default gap 20 and accounts past
//!      default account gap 10.
//!
//!    Asserts exact Go/Rust equality of `CoinType`, every discovered account's
//!    `AccountName`, `LastUsedExternalIndex`, `LastUsedInternalIndex`,
//!    `LastReturnedExternalIndex`, `LastReturnedInternalIndex`, `TotalBalance`,
//!    and full observable logical exports (`purse-export 2`).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, timestamps, nonces, and amounts"
)]

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_stake::{is_ssgen, is_ssrtx, is_sstx};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgBlock, MsgTx, OutPoint, TxIn, TxOut, TxSerializeType,
};
use purse_chain::{BlockNode, SidechainForest};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, e};
use purse_export_check::{Export, Profile};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_snacl::Limits;
use purse_store::{BirthState, Hash32, HeaderBytes};
use purse_testutil::{hex, oracle_or_skip};
use purse_udb::addrmgr::{ChainParams, EXTERNAL_BRANCH, INTERNAL_BRANCH, coin_types};
use purse_udb::export::{ExportOptions, export as export_store};
use purse_wallet::{
    Cancel, Config, Ctx, FilterProof, MixMessage, NetworkBackend, RescanSave,
    TransactionNotifications, TransactionSummary, UsedAddressesQuerier, Wallet, derive_branches,
    derive_child_address,
};
use serde_json::{Value, json};

fn zero_header() -> BlockHeader {
    BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
        .expect("zero header")
        .0
}

fn push_op_return(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= 75);
    let mut s = Vec::with_capacity(2 + payload.len());
    s.push(0x6a); // OP_RETURN
    s.push(payload.len() as u8);
    s.extend_from_slice(payload);
    s
}

fn tagged_script(tag: u8, addr: &Address) -> Vec<u8> {
    let (_, mut s) = addr.payment_script();
    s.insert(0, tag);
    s
}

fn p2pkh_hash160(addr: &Address) -> [u8; 20] {
    match addr {
        Address::PubKeyHashEcdsaSecp256k1V0 { hash, .. } => *hash,
        other => panic!("expected P2PKH address, got {other:?}"),
    }
}

fn make_txin(
    hash: Hash,
    index: u32,
    tree: i8,
    value_in: i64,
    block_height: u32,
    block_index: u32,
    signature_script: Vec<u8>,
) -> TxIn {
    TxIn {
        previous_out_point: OutPoint { hash, index, tree },
        sequence: u32::MAX,
        value_in,
        block_height,
        block_index,
        signature_script,
    }
}

fn make_txout(value: i64, version: u16, pk_script: Vec<u8>) -> TxOut {
    TxOut {
        value,
        version,
        pk_script,
    }
}

fn build_regular_tx(
    prev_hash: Hash,
    prev_idx: u32,
    prev_tree: i8,
    prev_value: i64,
    outputs: &[(&Address, i64)],
) -> MsgTx {
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![make_txin(
            prev_hash,
            prev_idx,
            prev_tree,
            prev_value,
            1,
            0,
            vec![0x51],
        )],
        tx_out: outputs
            .iter()
            .map(|&(addr, val)| {
                let (ver, script) = addr.payment_script();
                make_txout(val, ver, script)
            })
            .collect(),
        lock_time: 0,
        expiry: 0,
    }
}

#[allow(clippy::too_many_arguments, reason = "test ticket helper")]
fn build_ticket_tx(
    prev_hash: Hash,
    prev_idx: u32,
    prev_value: i64,
    vote_addr: &Address,
    commit_addr: &Address,
    change_addr: &Address,
    ticket_price: i64,
    change_amount: i64,
) -> MsgTx {
    let h160 = p2pkh_hash160(commit_addr);
    let mut payload = Vec::with_capacity(30);
    payload.extend_from_slice(&h160);
    payload.extend_from_slice(&ticket_price.to_le_bytes());
    payload.extend_from_slice(&0x5800u16.to_le_bytes());

    let tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![make_txin(
            prev_hash,
            prev_idx,
            0,
            prev_value,
            1,
            0,
            vec![0x51],
        )],
        tx_out: vec![
            // Output 0: OP_SSTX P2PKH voting rights.
            make_txout(ticket_price, 0, tagged_script(0xba, vote_addr)),
            // Output 1: OP_RETURN 30-byte commitment (h160[20] || amount[8] || limits[2]).
            make_txout(0, 0, push_op_return(&payload)),
            // Output 2: OP_SSTXCHANGE P2PKH change.
            make_txout(change_amount, 0, tagged_script(0xbd, change_addr)),
        ],
        lock_time: 0,
        expiry: 0,
    };

    assert!(is_sstx(&tx), "ticket tx must satisfy stake::is_sstx");
    tx
}

fn build_vote_tx(
    ticket_hash: Hash,
    ticket_value: i64,
    voted_block_hash: Hash,
    voted_block_height: u32,
    reward_addr: &Address,
    reward_amount: i64,
) -> MsgTx {
    let mut block_ref = Vec::with_capacity(36);
    block_ref.extend_from_slice(&voted_block_hash.0);
    block_ref.extend_from_slice(&voted_block_height.to_le_bytes());

    let tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![
            // Input 0: stakebase.
            make_txin(
                Hash::ZERO,
                u32::MAX,
                0,
                reward_amount - ticket_value,
                0,
                u32::MAX,
                vec![0x00; 2],
            ),
            // Input 1: spends ticket output 0 (stake tree = 1).
            make_txin(ticket_hash, 0, 1, ticket_value, 2, 0, vec![0x51]),
        ],
        tx_out: vec![
            // Output 0: OP_RETURN 36-byte block hash + height.
            make_txout(0, 0, push_op_return(&block_ref)),
            // Output 1: OP_RETURN 2-byte vote bits.
            make_txout(0, 0, push_op_return(&[0x01, 0x00])),
            // Output 2: OP_SSGEN P2PKH reward.
            make_txout(reward_amount, 0, tagged_script(0xbb, reward_addr)),
        ],
        lock_time: 0,
        expiry: 0,
    };

    assert!(is_ssgen(&tx), "vote tx must satisfy stake::is_ssgen");
    tx
}

fn build_revocation_tx(
    ticket_hash: Hash,
    ticket_value: i64,
    revoke_addr: &Address,
    revoke_amount: i64,
) -> MsgTx {
    let tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![make_txin(ticket_hash, 0, 1, ticket_value, 2, 0, vec![0x51])],
        tx_out: vec![make_txout(
            revoke_amount,
            0,
            tagged_script(0xbc, revoke_addr),
        )],
        lock_time: 0,
        expiry: 0,
    };
    assert!(is_ssrtx(&tx), "revocation tx must satisfy stake::is_ssrtx");
    tx
}

struct EmptyPrevScripts;
impl blockcf2::PrevScripter for EmptyPrevScripts {
    fn prev_script(&self, _outpoint: &OutPoint) -> Option<(u16, &[u8])> {
        Some((0, &[]))
    }
}

fn build_block_and_cfilter(
    prev_header: &BlockHeader,
    bits: u32,
    nonce: u32,
    time_delta: u32,
    txs: Vec<MsgTx>,
) -> (MsgBlock, FilterV2) {
    let mut h = zero_header();
    h.version = 1;
    h.vote_bits = 1;
    h.prev_block = prev_header.block_hash();
    h.height = prev_header.height + 1;
    h.bits = bits;
    h.timestamp = prev_header.timestamp + time_delta;
    h.nonce = nonce;
    h.merkle_root = Hash([nonce as u8; 32]);

    let mut reg = Vec::new();
    let mut stx = Vec::new();
    for tx in txs {
        if is_sstx(&tx) || is_ssgen(&tx) || is_ssrtx(&tx) {
            stx.push(tx);
        } else {
            reg.push(tx);
        }
    }
    let mut blk = MsgBlock {
        header: h,
        transactions: reg,
        stransactions: stx,
    };
    let cf = blockcf2::regular(&blk, &EmptyPrevScripts).expect("build blockcf2");
    // Valid commitment for proof_index = 0, proof = []: stake_root == cf.hash().
    blk.header.stake_root = cf.hash();
    (blk, cf)
}

fn derive_seed_addr(
    seed: &[u8],
    params: &Params,
    slip0044: bool,
    acct: u32,
    branch: u32,
    index: u32,
) -> Address {
    let chain = ChainParams::from(params);
    let master = ExtendedKey::new_master(seed, &chain.hd).expect("master");
    let purpose = master.child(HARDENED_KEY_START + 44).expect("purpose");
    let (legacy_ct, slip_ct) = coin_types(&chain);
    let ct = if slip0044 { slip_ct } else { legacy_ct };
    let coin_key = purpose.child(HARDENED_KEY_START + ct).expect("coin");
    let acct_key = coin_key.child(HARDENED_KEY_START + acct).expect("acct");
    let (ext_b, int_b) = derive_branches(&acct_key.neuter()).expect("branches");
    let b = if branch == INTERNAL_BRANCH {
        &int_b
    } else {
        &ext_b
    };
    derive_child_address(b, index, params).expect("addr")
}

fn export_rust(w: &Wallet) -> Export {
    let chain = ChainParams::from(w.chain_params());
    let opts = ExportOptions {
        pub_pass: Some(support::PUB_PASS),
        priv_pass: Some(support::PRIV_PASS),
        acct_pass: &[],
        exporter: "purse-wallet-p8-test",
        limits: Limits::DEFAULT,
        digest: false,
    };
    let text = w
        .store()
        .view(|tx| export_store(tx, &chain, &opts))
        .expect("rust export");
    let parsed = purse_export_check::parse(&text).expect("parse rust export");
    parsed
        .check_sealed_secrets()
        .expect("rust export privcheck");
    parsed
}

fn assert_exports_observable_eq(label: &str, go: &Export, rust: &Export) {
    assert_exports_observable_eq_inner(label, go, rust, false);
}

/// Compares Go and Rust observable exports, optionally stating QK-0760 / OQ11 (a)
/// when a fresh wallet auto-upgraded from legacy to SLIP0044 during
/// `DiscoverActiveAddresses`: Go leaves stranded legacy address rows
/// (`id=- addr=-` in `[addresses]` and `reason=unreached` in `[bad]`), while
/// `dcr-purse` deletes the legacy key and replaces account 0's rows cleanly.
fn assert_exports_observable_eq_allowing_qk0760(
    label: &str,
    go: &Export,
    rust: &Export,
    upgraded_from_legacy: bool,
) {
    assert_exports_observable_eq_inner(label, go, rust, upgraded_from_legacy);
}

fn assert_exports_observable_eq_inner(label: &str, go: &Export, rust: &Export, allow_qk0760: bool) {
    let profile = Profile::MASKED_CLOCK.observable();
    go.check_sealed_secrets()
        .unwrap_or_else(|e| panic!("{label}: go privcheck failed: {e}"));
    rust.check_sealed_secrets()
        .unwrap_or_else(|e| panic!("{label}: rust privcheck failed: {e}"));
    if !allow_qk0760 && go.digest(profile) == rust.digest(profile) {
        return;
    }
    let mut diffs = Vec::new();
    for gs in go.sections.iter().filter(|s| s.compared) {
        let Some(rs) = rust.section(&gs.name) else {
            diffs.push(format!("missing section [{}] in rust", gs.name));
            continue;
        };
        if allow_qk0760 && gs.name == "addresses" {
            let mut gl: Vec<String> = Vec::new();
            let mut stranded = 0usize;
            for r in &gs.records {
                let line = purse_export_check::render_with(&gs.types[r.ty], &r.values, profile);
                if line.contains(" id=- addr=- ") {
                    stranded += 1;
                } else {
                    gl.push(line);
                }
            }
            let rl: Vec<String> = rs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&rs.types[r.ty], &r.values, profile))
                .collect();
            assert!(
                stranded > 0,
                "{label}: expected Go QK-0760 stranded legacy rows in [addresses]"
            );
            assert!(
                rl.iter().all(|l| !l.contains(" id=- addr=- ")),
                "{label}: Rust must have no stranded legacy rows in [addresses]"
            );
            if gl != rl {
                diffs.push(format!(
                    "section [addresses] differs (after filtering {stranded} Go QK-0760 rows):\n  go:   {gl:?}\n  rust: {rl:?}"
                ));
            }
            continue;
        }
        if allow_qk0760 && gs.name == "bad" {
            let gl: Vec<String> = gs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&gs.types[r.ty], &r.values, profile))
                .collect();
            let rl: Vec<String> = rs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&rs.types[r.ty], &r.values, profile))
                .collect();
            assert!(
                !gl.is_empty() && gl.iter().all(|l| l.contains("reason=unreached")),
                "{label}: expected Go QK-0760 unreached rows in [bad], got {gl:?}"
            );
            assert!(
                rl.is_empty(),
                "{label}: Rust must have empty [bad], got {rl:?}"
            );
            continue;
        }
        if gs.digest(profile) != rs.digest(profile) {
            let gl: Vec<String> = gs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&gs.types[r.ty], &r.values, profile))
                .collect();
            let rl: Vec<String> = rs
                .records
                .iter()
                .map(|r| purse_export_check::render_with(&rs.types[r.ty], &r.values, profile))
                .collect();
            diffs.push(format!(
                "section [{}] differs:\n  go:   {gl:?}\n  rust: {rl:?}",
                gs.name
            ));
        }
    }
    if !diffs.is_empty() {
        panic!("{label}: observable exports differ:\n{}", diffs.join("\n"));
    }
}

struct MockP8Backend {
    blocks: HashMap<Hash, MsgBlock>,
    cfilters: HashMap<Hash, FilterV2>,
    rescan_txs: HashMap<Hash, Vec<MsgTx>>,
}

impl NetworkBackend for MockP8Backend {
    fn blocks(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let b = self
                .blocks
                .get(h)
                .ok_or_else(|| AnyError::from(e!(Kind::NotExist, format!("missing block {h}"))))?;
            out.push(b.clone());
        }
        Ok(out)
    }

    fn cfilters_v2(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        let mut out = Vec::with_capacity(block_hashes.len());
        for h in block_hashes {
            let cf = self
                .cfilters
                .get(h)
                .ok_or_else(|| AnyError::from(e!(Kind::NotExist, format!("missing cf {h}"))))?;
            out.push(FilterProof {
                filter: cf.clone(),
                proof_index: 0,
                proof: Vec::new(),
            });
        }
        Ok(out)
    }

    fn publish_transactions(&self, _ctx: &Ctx, _txs: &[MsgTx]) -> Result<(), AnyError> {
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        for bh in blocks {
            if let Some(txs) = self.rescan_txs.get(bh)
                && !txs.is_empty()
            {
                save(bh, txs)?;
            }
        }
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(0))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 0)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        Ctx::with_cancel(ctx)
    }
}

struct MockP8ExistsBackend {
    base: MockP8Backend,
    used: HashSet<String>,
}

impl NetworkBackend for MockP8ExistsBackend {
    fn blocks(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        self.base.blocks(ctx, block_hashes)
    }
    fn cfilters_v2(&self, ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        self.base.cfilters_v2(ctx, block_hashes)
    }
    fn publish_transactions(&self, ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.base.publish_transactions(ctx, txs)
    }
    fn publish_mix_messages(&self, ctx: &Ctx, msgs: &[MixMessage]) -> Result<(), AnyError> {
        self.base.publish_mix_messages(ctx, msgs)
    }
    fn load_tx_filter(
        &self,
        ctx: &Ctx,
        reload: bool,
        addrs: &[Address],
        outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        self.base.load_tx_filter(ctx, reload, addrs, outpoints)
    }
    fn rescan(
        &self,
        ctx: &Ctx,
        blocks: &[Hash],
        save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        self.base.rescan(ctx, blocks, save)
    }
    fn stake_difficulty(&self, ctx: &Ctx) -> Result<Amount, AnyError> {
        self.base.stake_difficulty(ctx)
    }
    fn synced(&self, ctx: &Ctx) -> (bool, i32) {
        self.base.synced(ctx)
    }
    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        self.base.wrap_context(ctx)
    }
    fn used_addresses_querier(&self) -> Option<&dyn UsedAddressesQuerier> {
        Some(self)
    }
}

impl UsedAddressesQuerier for MockP8ExistsBackend {
    fn used_addresses(&self, _ctx: &Ctx, addrs: &[Address]) -> Result<Vec<bool>, AnyError> {
        Ok(addrs
            .iter()
            .map(|a| self.used.contains(&a.encode()))
            .collect())
    }
}

fn encode_summary(s: &TransactionSummary) -> Value {
    let ins: Vec<Value> = s
        .my_inputs
        .iter()
        .map(|i| {
            json!({
                "index": i.index,
                "prev_amount": i.previous_amount.0,
                "prev_acct": i.previous_account,
            })
        })
        .collect();
    let outs: Vec<Value> = s
        .my_outputs
        .iter()
        .map(|o| {
            json!({
                "index": o.index,
                "account": o.account,
                "internal": o.internal,
                "amount": o.amount.0,
                "addr": o.address.as_ref().map_or_else(String::new, Address::encode),
            })
        })
        .collect();
    json!({
        "hash": s.hash.to_string(),
        "tx_type": s.tx_type as i32,
        "fee": s.fee.0,
        "my_inputs": ins,
        "my_outputs": outs,
    })
}

fn encode_tx_ntfn(n: &TransactionNotifications) -> Value {
    let attached: Vec<Value> = n
        .attached_blocks
        .iter()
        .map(|b| {
            let bh = b.header.map(|h| h.block_hash().to_string());
            let txs: Vec<Value> = b.transactions.iter().map(encode_summary).collect();
            json!({"hash": bh, "txs": txs})
        })
        .collect();
    let detached: Vec<String> = n
        .detached_blocks
        .iter()
        .map(|h| h.block_hash().to_string())
        .collect();
    let unmined: Vec<Value> = n.unmined_transactions.iter().map(encode_summary).collect();
    let mut uhashes: Vec<String> = n
        .unmined_transaction_hashes
        .iter()
        .map(ToString::to_string)
        .collect();
    uhashes.sort();
    let mut bals = n.new_balances.clone();
    bals.sort_by_key(|b| b.account);
    let bal_vals: Vec<Value> = bals
        .iter()
        .map(|b| json!({"account": b.account, "total": b.total_balance.0}))
        .collect();
    json!({
        "attached_blocks": attached,
        "detached_blocks": detached,
        "unmined": unmined,
        "unmined_hashes": uhashes,
        "new_balances": bal_vals,
    })
}

fn encode_block_spec(blk: &MsgBlock, cf: &FilterV2, txs: &[MsgTx]) -> Value {
    json!({
        "header": hex(&blk.header.serialize()),
        "cfilter": hex(cf.bytes()),
        "txs": txs.iter().map(|t| hex(&t.serialize())).collect::<Vec<_>>(),
    })
}

// =============================================================================
// Scenario 1: Recorded simnet chain history with reorgs, tickets, votes,
// revocations, notifications, and genesis + ADR-0019 FB6 post-genesis exports.
// =============================================================================

#[test]
fn simnet_history_reorg_tickets_votes_revocations_matches_go() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    let params = simnet_params();
    let seed = [0x81u8; 32];
    let bits = params.pow_limit_bits;

    // Derive deterministic SLIP0044 addresses for account 0 and account 1 ("staking").
    let a0_ext0 = derive_seed_addr(&seed, &params, true, 0, EXTERNAL_BRANCH, 0);
    let a0_ext1 = derive_seed_addr(&seed, &params, true, 0, EXTERNAL_BRANCH, 1);
    let a0_ext2 = derive_seed_addr(&seed, &params, true, 0, EXTERNAL_BRANCH, 2);
    let a0_ext3 = derive_seed_addr(&seed, &params, true, 0, EXTERNAL_BRANCH, 3);
    let a0_int0 = derive_seed_addr(&seed, &params, true, 0, INTERNAL_BRANCH, 0);
    let a0_int1 = derive_seed_addr(&seed, &params, true, 0, INTERNAL_BRANCH, 1);
    let a1_ext0 = derive_seed_addr(&seed, &params, true, 1, EXTERNAL_BRANCH, 0);
    let a1_ext1 = derive_seed_addr(&seed, &params, true, 1, EXTERNAL_BRANCH, 1);
    let a1_ext2 = derive_seed_addr(&seed, &params, true, 1, EXTERNAL_BRANCH, 2);
    let a1_int0 = derive_seed_addr(&seed, &params, true, 1, INTERNAL_BRANCH, 0);
    let a1_int1 = derive_seed_addr(&seed, &params, true, 1, INTERNAL_BRANCH, 1);

    // Build transactions: funding, regular spend, 2 tickets, 2 votes (fork A & fork B),
    // 1 revocation, 1 unmined double-spent tx, and 1 conflicting mined spend.
    let tx_fund_a0 = build_regular_tx(
        Hash([0x11; 32]),
        0,
        0,
        20_100_000,
        &[(&a0_ext0, 10_000_000), (&a0_ext1, 10_000_000)],
    );
    let tx_fund_a1 = build_regular_tx(Hash([0x12; 32]), 0, 0, 8_100_000, &[(&a1_ext0, 8_000_000)]);
    let tx_spend_reg = build_regular_tx(
        tx_fund_a0.tx_hash(),
        0,
        0,
        10_000_000,
        &[(&a0_ext2, 4_000_000), (&a0_int0, 5_900_000)],
    );
    let tx_ticket_1 = build_ticket_tx(
        tx_fund_a0.tx_hash(),
        1,
        10_000_000,
        &a1_ext1,
        &a1_int0,
        &a0_int1,
        5_000_000,
        4_900_000,
    );
    let tx_ticket_2 = build_ticket_tx(
        tx_fund_a1.tx_hash(),
        0,
        8_000_000,
        &a1_ext2,
        &a1_int1,
        &a1_int1,
        5_000_000,
        2_900_000,
    );

    // Build blocks b1 and b2 (shared ancestor chain).
    let b1_txs = vec![tx_fund_a0.clone(), tx_fund_a1.clone()];
    let (b1, cf1) =
        build_block_and_cfilter(&params.genesis_block.header, bits, 1, 60, b1_txs.clone());
    let b2_txs = vec![
        tx_spend_reg.clone(),
        tx_ticket_1.clone(),
        tx_ticket_2.clone(),
    ];
    let (b2, cf2) = build_block_and_cfilter(&b1.header, bits, 2, 60, b2_txs.clone());

    // Branch A: b3a votes on b2 for ticket 1; b4a is empty.
    let tx_vote_a = build_vote_tx(
        tx_ticket_1.tx_hash(),
        5_000_000,
        b2.header.block_hash(),
        b2.header.height,
        &a1_int0,
        5_500_000,
    );
    let b3a_txs = vec![tx_vote_a];
    let (b3a, cf3a) = build_block_and_cfilter(&b2.header, bits, 31, 60, b3a_txs.clone());
    let b4a_txs: Vec<MsgTx> = Vec::new();
    let (b4a, cf4a) = build_block_and_cfilter(&b3a.header, bits, 41, 60, b4a_txs.clone());

    // Unmined tx spending tx_spend_reg:0, then conflicted by tx_conflict_mined on fork B.
    let tx_unmined_ds = build_regular_tx(
        tx_spend_reg.tx_hash(),
        0,
        0,
        4_000_000,
        &[(&a0_ext3, 3_900_000)],
    );
    // Unmined tx explicitly abandoned to exercise RemovedTransactionNotification.
    let tx_unmined_abandon = build_regular_tx(
        tx_spend_reg.tx_hash(),
        1,
        0,
        5_900_000,
        &[(&a0_ext3, 5_800_000)],
    );
    let tx_conflict_mined = build_regular_tx(
        tx_spend_reg.tx_hash(),
        0,
        0,
        4_000_000,
        &[(&a0_ext3, 3_800_000)],
    );

    // Competing Branch B (heights 3..=6): b3b mines conflict (evicts tx_unmined_ds),
    // b4b re-votes ticket 1 on b3b, b5b revokes ticket 2, b6b mines a regular spend.
    let b3b_txs = vec![tx_conflict_mined.clone()];
    let (b3b, cf3b) = build_block_and_cfilter(&b2.header, bits, 32, 65, b3b_txs.clone());
    let tx_vote_b = build_vote_tx(
        tx_ticket_1.tx_hash(),
        5_000_000,
        b3b.header.block_hash(),
        b3b.header.height,
        &a1_int0,
        5_500_000,
    );
    let b4b_txs = vec![tx_vote_b];
    let (b4b, cf4b) = build_block_and_cfilter(&b3b.header, bits, 42, 65, b4b_txs.clone());
    let tx_revoke_2 = build_revocation_tx(tx_ticket_2.tx_hash(), 5_000_000, &a1_int1, 4_950_000);
    let b5b_txs = vec![tx_revoke_2];
    let (b5b, cf5b) = build_block_and_cfilter(&b4b.header, bits, 52, 65, b5b_txs.clone());
    let tx_post_spend = build_regular_tx(
        tx_conflict_mined.tx_hash(),
        0,
        0,
        3_800_000,
        &[(&a0_ext3, 3_700_000)],
    );
    let b6b_txs = vec![tx_post_spend];
    let (b6b, cf6b) = build_block_and_cfilter(&b5b.header, bits, 62, 65, b6b_txs.clone());

    // Extend branch B through height 20 so the tickets mined at height 2 pass
    // simnet's TicketMaturity (16) and StakeInfo reports voted=1, revoked=1,
    // total_subsidy=500_000 on both Go and Rust.
    let mut tail_blocks: Vec<(MsgBlock, FilterV2, Vec<MsgTx>)> = Vec::new();
    let mut tail_prev = b6b.header;
    for h in 7u32..=20 {
        let (blk, cf) = build_block_and_cfilter(&tail_prev, bits, 62 + h, 60, Vec::new());
        tail_prev = blk.header;
        tail_blocks.push((blk, cf, Vec::new()));
    }

    let branch_a = vec![
        (&b1, &cf1, &b1_txs),
        (&b2, &cf2, &b2_txs),
        (&b3a, &cf3a, &b3a_txs),
        (&b4a, &cf4a, &b4a_txs),
    ];
    let mut branch_b = vec![
        (&b3b, &cf3b, &b3b_txs),
        (&b4b, &cf4b, &b4b_txs),
        (&b5b, &cf5b, &b5b_txs),
        (&b6b, &cf6b, &b6b_txs),
    ];
    for (blk, cf, txs) in &tail_blocks {
        branch_b.push((blk, cf, txs));
    }
    let mut final_chain = vec![
        (&b1, &cf1, &b1_txs),
        (&b2, &cf2, &b2_txs),
        (&b3b, &cf3b, &b3b_txs),
        (&b4b, &cf4b, &b4b_txs),
        (&b5b, &cf5b, &b5b_txs),
        (&b6b, &cf6b, &b6b_txs),
    ];
    for (blk, cf, txs) in &tail_blocks {
        final_chain.push((blk, cf, txs));
    }

    let req = json!({
        "seed": hex(&seed),
        "branch_a": branch_a.iter().map(|(b, cf, txs)| encode_block_spec(b, cf, txs)).collect::<Vec<_>>(),
        "unmined_double_spent": hex(&tx_unmined_ds.serialize()),
        "unmined_abandoned": hex(&tx_unmined_abandon.serialize()),
        "branch_b": branch_b.iter().map(|(b, cf, txs)| encode_block_spec(b, cf, txs)).collect::<Vec<_>>(),
        "rescan_blocks": final_chain.iter().map(|(b, cf, txs)| encode_block_spec(b, cf, txs)).collect::<Vec<_>>(),
        "post_genesis_birth_hash": b3b.header.block_hash().to_string(),
        "post_genesis_birth_height": b3b.header.height,
    });
    let go = oracle.call("wallet.p8.simnet_history", req);

    // Run both genesis birthday and post-genesis (height 3, ADR-0019 FB6) birthday on Rust.
    let run_rust_history = |birth: &BirthState| -> (Value, Export) {
        let cfg = Config {
            gap_limit: 20,
            account_gap_limit: 10,
            disable_coin_type_upgrades: true,
            ..support::basic_config()
        };
        let w = support::test_wallet(params.clone(), cfg, Some(&seed));
        w.set_birth_state(birth).expect("set birth state");
        let ctx = Ctx::background();
        w.unlock(support::PRIV_PASS, None).expect("unlock");
        w.upgrade_to_slip0044_coin_type().expect("upgrade slip0044");

        // Subscribe to all 4 notification streams.
        let tx_client = w.ntfn_server().transaction_notifications();
        let acct_client = w.ntfn_server().account_notifications();
        let rem_client = w.ntfn_server().removed_transaction_notifications();
        let tip_client = w.ntfn_server().main_tip_changed_notifications();
        let (tip_tx, tip_rx) = mpsc::channel();
        let tip_thread = std::thread::spawn(move || {
            while let Some(n) = tip_client.recv() {
                if tip_tx.send(n).is_err() {
                    break;
                }
            }
        });

        let acct1 = w.next_account(&ctx, b"staking").expect("next_account");
        assert_eq!(acct1, 1);

        let mut forest = SidechainForest::new();
        for &(blk, cf, txs) in &branch_a {
            // Under ADR-0019, dcr-purse sync omits cfilters below the wallet birthday.
            let node_cf = (blk.header.height >= birth.height).then(|| cf.clone());
            let mut n = BlockNode::new(blk.header, node_cf, None);
            n.relevant_txs = Some(txs.clone());
            forest.add_block_node(n);
        }
        let best_a = w.evaluate_best_chain(&mut forest).expect("eval A");
        let _ = w
            .chain_switch(&ctx, &mut forest, &best_a)
            .expect("switch A");

        w.add_transaction(&ctx, &tx_unmined_ds)
            .expect("add unmined double-spent");
        w.add_transaction(&ctx, &tx_unmined_abandon)
            .expect("add unmined abandoned");
        w.abandon_transaction(&tx_unmined_abandon.tx_hash())
            .expect("abandon unmined tx");

        for &(blk, cf, txs) in &branch_b {
            let node_cf = (blk.header.height >= birth.height).then(|| cf.clone());
            let mut n = BlockNode::new(blk.header, node_cf, None);
            n.relevant_txs = Some(txs.clone());
            forest.add_block_node(n);
        }
        let best_b = w.evaluate_best_chain(&mut forest).expect("eval B");
        let prev_chain = w
            .chain_switch(&ctx, &mut forest, &best_b)
            .expect("switch B");
        let detached: Vec<String> = prev_chain.iter().map(|n| n.hash.to_string()).collect();

        // Rescan from height 0 (for post_genesis birthday, MockP8Backend serves
        // below-birthday cfilters 1..=2 on demand per ADR-0019 FB2/FB3).
        let mut blocks_map = HashMap::new();
        blocks_map.insert(params.genesis_hash, params.genesis_block.clone());
        let mut cf_map = HashMap::new();
        let mut rescan_map = HashMap::new();
        for &(blk, cf, txs) in &final_chain {
            let bh = blk.header.block_hash();
            blocks_map.insert(bh, blk.clone());
            cf_map.insert(bh, cf.clone());
            rescan_map.insert(bh, txs.clone());
        }
        let backend = MockP8Backend {
            blocks: blocks_map,
            cfilters: cf_map,
            rescan_txs: rescan_map,
        };
        w.rescan_from_height(&ctx, &backend, 0)
            .expect("rescan from 0");

        // Drain all 4 notification streams deterministically.
        let mut tx_events = Vec::new();
        while let Ok(Some(n)) = tx_client.try_recv() {
            tx_events.push(encode_tx_ntfn(&n));
        }
        let mut acct_events = Vec::new();
        while let Ok(Some(n)) = acct_client.try_recv() {
            acct_events.push(json!({
                "account": n.account_number,
                "name": String::from_utf8_lossy(&n.account_name),
                "ext_cnt": n.external_key_count,
                "int_cnt": n.internal_key_count,
                "imp_cnt": n.imported_key_count,
            }));
        }
        let mut rem_events = Vec::new();
        while let Ok(Some(n)) = rem_client.try_recv() {
            rem_events.push(n.tx_hash.to_string());
        }
        w.ntfn_server().close();
        let _ = tip_thread.join();
        let mut tip_events = Vec::new();
        while let Ok(n) = tip_rx.try_recv() {
            tip_events.push(json!({
                "attached": n.attached_blocks.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "detached": n.detached_blocks.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "new_height": n.new_height,
            }));
        }

        let (tip_hash, tip_height) = w.main_chain_tip();
        let rp = w.rescan_point().expect("rescan_point");
        let mut bals: Vec<Value> = w
            .account_balances(1)
            .expect("balances")
            .into_iter()
            .map(|b| {
                json!({
                    "account": b.account,
                    "total": b.total.0,
                    "spendable": b.spendable.0,
                    "immature": b.immature_coinbase_rewards.0 + b.immature_stake_generation.0,
                    "locked": b.locked_by_tickets.0,
                })
            })
            .collect();
        bals.sort_by_key(|v| v["account"].as_u64().unwrap());
        let si = w.stake_info().expect("stake_info");
        let exp = export_rust(&w);

        let snap = json!({
            "tip_hash": tip_hash.to_string(),
            "tip_height": tip_height,
            "rescan_point": rp.map(|h| h.to_string()),
            "detached": detached,
            "balances": bals,
            "stake_info": {
                "all_mempool_tix": si.all_mempool_tix,
                "own_mempool_tix": si.own_mempool_tix,
                "immature": si.immature,
                "live": si.live,
                "voted": si.voted,
                "missed": si.missed,
                "revoked": si.revoked,
                "expired": si.expired,
                "total_subsidy": si.total_subsidy.0,
            },
            "notifications": {
                "tx_events": tx_events,
                "account_events": acct_events,
                "tip_events": tip_events,
                "removed_events": rem_events,
            },
        });
        (snap, exp)
    };

    // --- Mode A: Genesis birthday (exact observable exports + equal notifications) ---
    let genesis_birth = BirthState {
        hash: Hash32(params.genesis_hash.0),
        height: 0,
        time: 0,
        set_from_height: false,
        set_from_time: false,
    };
    let (rust_gen_snap, rust_gen_exp) = run_rust_history(&genesis_birth);
    let mut go_gen_snap = go["genesis"].clone();
    let go_gen_exp_str = go_gen_snap
        .as_object_mut()
        .unwrap()
        .remove("export")
        .unwrap();
    assert_eq!(
        rust_gen_snap, go_gen_snap,
        "genesis mode snapshot/notifications mismatch"
    );
    // Sanity check that the scenario actually exercised reorg, vote, revocation, and removal!
    assert_eq!(rust_gen_snap["tip_height"], 20);
    assert_eq!(rust_gen_snap["detached"].as_array().unwrap().len(), 2);
    assert_eq!(rust_gen_snap["stake_info"]["voted"], 1);
    assert_eq!(rust_gen_snap["stake_info"]["revoked"], 1);
    assert_eq!(rust_gen_snap["stake_info"]["total_subsidy"], 500_000);
    assert_eq!(
        rust_gen_snap["notifications"]["removed_events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        rust_gen_snap["notifications"]["account_events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let go_gen_exp =
        purse_export_check::parse(go_gen_exp_str.as_str().unwrap()).expect("parse go gen export");
    assert_exports_observable_eq("p8 simnet genesis export", &go_gen_exp, &rust_gen_exp);

    // --- Mode B: Post-genesis birthday at height 3 (ADR-0019 FB6 projection + equal notifications) ---
    let post_birth = BirthState {
        hash: Hash32(b3b.header.block_hash().0),
        height: b3b.header.height,
        time: 0,
        set_from_height: false,
        set_from_time: false,
    };
    let (rust_post_snap, rust_post_exp) = run_rust_history(&post_birth);
    let mut go_post_snap = go["post_genesis"].clone();
    let go_post_exp_str = go_post_snap
        .as_object_mut()
        .unwrap()
        .remove("export")
        .unwrap();
    assert_eq!(
        rust_post_snap, go_post_snap,
        "post-genesis mode snapshot/notifications mismatch"
    );
    let go_post_exp =
        purse_export_check::parse(go_post_exp_str.as_str().unwrap()).expect("parse go post export");
    let profile = Profile::MASKED_CLOCK.observable();
    assert_ne!(
        go_post_exp.digest(profile),
        rust_post_exp.digest(profile),
        "raw post-genesis exports must differ in [cfilters] before ADR-0019 FB6 projection"
    );
    assert_exports_observable_eq(
        "p8 simnet post-genesis FB6 projected export",
        &go_post_exp.project_cfilters_fb6(),
        &rust_post_exp.project_cfilters_fb6(),
    );
}

// =============================================================================
// Scenario 2: Same-seed restore across both discovery variants (exists-address
// index & committed filters) and default / small / raised gap limits, plus
// legacy-coin-type preservation vs SLIP0044 auto-upgrade.
// =============================================================================

#[test]
fn same_seed_restore_discovery_matrix_matches_go() {
    let Some(mut oracle) = oracle_or_skip("chain") else {
        return;
    };
    let params = simnet_params();
    let bits = params.pow_limit_bits;

    struct MatrixCase {
        name: &'static str,
        seed: [u8; 32],
        slip0044: bool,
        gap_limit: u32,
        account_gap_limit: i64,
        /// (account, branch, index, amount) payments to include in the scripted chain.
        payments: &'static [(u32, u32, u32, i64)],
        /// Expected number of discovered BIP0044 accounts (including account 0).
        expected_accounts: usize,
    }

    let cases = [
        MatrixCase {
            name: "default_gap_slip0044_upgrade",
            seed: [0x91u8; 32],
            slip0044: true,
            gap_limit: 20,
            account_gap_limit: 10,
            payments: &[
                (0, EXTERNAL_BRANCH, 0, 1_000_000),
                (0, EXTERNAL_BRANCH, 4, 1_100_000),
                (0, EXTERNAL_BRANCH, 15, 1_200_000),
                (0, INTERNAL_BRANCH, 0, 500_000),
                (0, INTERNAL_BRANCH, 3, 600_000),
                (1, EXTERNAL_BRANCH, 2, 2_000_000),
                (1, EXTERNAL_BRANCH, 11, 2_100_000),
                (1, INTERNAL_BRANCH, 1, 700_000),
                // Account 2 left unused (tests non-zero account gap).
                (3, EXTERNAL_BRANCH, 0, 3_000_000),
                (3, EXTERNAL_BRANCH, 7, 3_100_000),
            ],
            expected_accounts: 4, // accounts 0, 1, 2, 3
        },
        MatrixCase {
            name: "default_gap_legacy_preserved",
            seed: [0x92u8; 32],
            slip0044: false,
            gap_limit: 20,
            account_gap_limit: 10,
            payments: &[
                (0, EXTERNAL_BRANCH, 0, 1_500_000),
                (0, EXTERNAL_BRANCH, 5, 1_600_000),
                (0, INTERNAL_BRANCH, 1, 800_000),
                (1, EXTERNAL_BRANCH, 3, 2_500_000),
            ],
            expected_accounts: 2, // accounts 0, 1 on legacy coin type
        },
        MatrixCase {
            name: "small_gap_5_acct_gap_3_cutoff",
            seed: [0x93u8; 32],
            slip0044: true,
            gap_limit: 5,
            account_gap_limit: 3,
            payments: &[
                (0, EXTERNAL_BRANCH, 0, 1_000_000),
                (0, EXTERNAL_BRANCH, 3, 1_100_000),
                // Beyond gap 5 from index 3 (indices 4..=8 unused -> index 12 is past gap).
                (0, EXTERNAL_BRANCH, 12, 9_999_000),
                (1, EXTERNAL_BRANCH, 1, 2_000_000),
                (1, INTERNAL_BRANCH, 2, 500_000),
                // Accounts 2..=6 empty (past initial [0, 2*account_gap_limit) = [0, 6)
                // scan and past account_gap_limit = 3), so account 7 is not discovered.
                (7, EXTERNAL_BRANCH, 0, 8_888_000),
            ],
            expected_accounts: 2, // accounts 0, 1 only
        },
        MatrixCase {
            name: "raised_gap_35_acct_gap_15",
            seed: [0x94u8; 32],
            slip0044: true,
            gap_limit: 35,
            account_gap_limit: 15,
            payments: &[
                (0, EXTERNAL_BRANCH, 0, 1_000_000),
                // Past default gap 20, within raised gap 35.
                (0, EXTERNAL_BRANCH, 28, 1_500_000),
                (0, INTERNAL_BRANCH, 25, 900_000),
                // Accounts 1..=11 empty (11 consecutive empty -> past default 10,
                // within raised account_gap_limit 15 and Go's [0, 2*15) scan).
                (12, EXTERNAL_BRANCH, 22, 4_000_000),
                (12, INTERNAL_BRANCH, 0, 400_000),
            ],
            expected_accounts: 13, // accounts 0..=12
        },
    ];

    for case in &cases {
        // Build one block per payment so both cfilter discovery and rescan exercise
        // multi-block history cleanly.
        let mut prev_hdr = params.genesis_block.header;
        let mut blocks_cfs: Vec<(MsgBlock, FilterV2)> = Vec::new();
        let mut used_addrs: Vec<String> = Vec::new();
        let mut blk_map: HashMap<Hash, MsgBlock> = HashMap::new();
        let mut cf_map: HashMap<Hash, FilterV2> = HashMap::new();
        let mut rescan_map: HashMap<Hash, Vec<MsgTx>> = HashMap::new();
        blk_map.insert(params.genesis_hash, params.genesis_block.clone());

        for (i, &(acct, branch, idx, amt)) in case.payments.iter().enumerate() {
            let addr = derive_seed_addr(&case.seed, &params, case.slip0044, acct, branch, idx);
            used_addrs.push(addr.encode());
            let mut src = [0u8; 32];
            src[0] = (i as u8).wrapping_add(1);
            src[1] = acct as u8;
            src[2] = branch as u8;
            src[3] = idx as u8;
            let tx = build_regular_tx(Hash(src), 0, 0, amt + 10_000, &[(&addr, amt)]);
            let (blk, cf) =
                build_block_and_cfilter(&prev_hdr, bits, (i as u32) + 1, 60, vec![tx.clone()]);
            let bh = blk.header.block_hash();
            prev_hdr = blk.header;
            blk_map.insert(bh, blk.clone());
            cf_map.insert(bh, cf.clone());
            rescan_map.insert(bh, vec![tx]);
            blocks_cfs.push((blk, cf));
        }

        let req = json!({
            "seed": hex(&case.seed),
            "gap_limit": case.gap_limit,
            "account_gap_limit": case.account_gap_limit,
            "blocks": blocks_cfs.iter().map(|(b, cf)| json!({
                "block": hex(&b.serialize()),
                "cfilter": hex(cf.bytes()),
            })).collect::<Vec<_>>(),
            "used_addrs": used_addrs,
        });
        let go = oracle.call("wallet.p8.same_seed_restore", req);

        let used_set: HashSet<String> = used_addrs.iter().cloned().collect();
        for (variant, use_exists) in [("exists", true), ("cfilter", false)] {
            let cfg = Config {
                gap_limit: case.gap_limit,
                account_gap_limit: case.account_gap_limit,
                ..support::basic_config()
            };
            let w = support::test_wallet(params.clone(), cfg, Some(&case.seed));
            w.store()
                .update(|tx| -> Result<(), AnyError> {
                    for (blk, cf) in &blocks_cfs {
                        let bh = blk.header.block_hash();
                        w.tx_store().extend_main_chain(
                            tx,
                            &HeaderBytes(blk.header.serialize()),
                            &Hash32(bh.0),
                            Some(cf.bytes()),
                        )?;
                    }
                    Ok(())
                })
                .expect("extend main chain");

            let ctx = Ctx::background();
            w.unlock(support::PRIV_PASS, None).expect("unlock");
            let base = MockP8Backend {
                blocks: blk_map.clone(),
                cfilters: cf_map.clone(),
                rescan_txs: rescan_map.clone(),
            };
            if use_exists {
                let backend = MockP8ExistsBackend {
                    base,
                    used: used_set.clone(),
                };
                w.discover_active_addresses(
                    &ctx,
                    &backend,
                    &params.genesis_hash,
                    true,
                    case.gap_limit,
                )
                .expect("discover exists");
                w.rescan_from_height(&ctx, &backend, 0)
                    .expect("rescan exists");
            } else {
                w.discover_active_addresses(
                    &ctx,
                    &base,
                    &params.genesis_hash,
                    true,
                    case.gap_limit,
                )
                .expect("discover cfilter");
                w.rescan_from_height(&ctx, &base, 0)
                    .expect("rescan cfilter");
            }

            let ct = w.coin_type().expect("coin_type");
            let accts_res = w.accounts().expect("accounts");
            let mut rust_accts: Vec<Value> = accts_res
                .accounts
                .iter()
                .map(|a| {
                    json!({
                        "num": a.properties.account_number,
                        "name": String::from_utf8_lossy(&a.properties.account_name),
                        "last_ext": a.properties.last_used_external_index,
                        "last_int": a.properties.last_used_internal_index,
                        "last_ret_ext": a.properties.last_returned_external_index,
                        "last_ret_int": a.properties.last_returned_internal_index,
                        "total": a.total_balance.0,
                    })
                })
                .collect();
            rust_accts.sort_by_key(|v| v["num"].as_u64().unwrap());

            let go_v = &go[variant];
            assert_eq!(
                u64::from(ct),
                go_v["coin_type"].as_u64().unwrap(),
                "{}/{variant}: coin_type mismatch",
                case.name
            );
            assert_eq!(
                json!(rust_accts),
                go_v["accounts"],
                "{}/{variant}: accounts mismatch",
                case.name
            );
            // Verify expected BIP0044 account count (+1 for imported account).
            assert_eq!(
                rust_accts.len(),
                case.expected_accounts + 1,
                "{}/{variant}: unexpected account count",
                case.name
            );

            let rust_exp = export_rust(&w);
            let go_exp = purse_export_check::parse(go_v["export"].as_str().unwrap())
                .expect("parse go restore export");
            assert_exports_observable_eq_allowing_qk0760(
                &format!("p8 restore {}/{variant}", case.name),
                &go_exp,
                &rust_exp,
                case.slip0044,
            );
        }
    }
}
