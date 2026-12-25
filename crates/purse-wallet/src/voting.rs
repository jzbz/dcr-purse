// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Stake vote construction, signing, and automated voting
//! (`wallet/createtx.go:2025-2176`, `wallet/chainntfns.go:678-933`; spec 11
//! §3.2, §4.2, §5.11, §5.12; Phase 9 OQ7 (a)).

use std::collections::{BTreeMap, HashSet};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_stake::{
    TX_VERSION_TREASURY, calculate_rewards, check_ssgen, check_sstx, tx_sstx_stake_output_info,
};
use dcroxide_standalone::{SubsidyCache, SubsidySplitVariant, inside_tspend_window};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript::{self, ScriptType, provably_pruneable_script_v0};
use dcroxide_txscript::{OP_RETURN, SIG_HASH_ALL, ScriptBuilder, generate_ssgen_block_ref};
use dcroxide_wire::{
    CurrencyNet, DEFAULT_PK_SCRIPT_VERSION, MsgTx, OutPoint, TX_TREE_REGULAR, TX_TREE_STAKE, TxIn,
    TxOut,
};
use purse_chain::{AgendaInfo as ChainAgendaInfo, AgendaStatus, dcp0010_active, dcp0012_active};
use purse_errors::{AnyError, Kind, Op, e};
use purse_snacl::RandomSource;
use purse_store::{Hash32, VspTSpendKey, VspTreasuryKey};
use purse_txauthor::sign_tx_input;
use purse_udb::addrmgr::StoreRead;
use purse_udb::treasury::{TREASURY_VOTE_INVALID, TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_udb::txstore::{TxRead, TxRecord};

use crate::ctx::Ctx;
use crate::network::DeploymentsQuerier;
use crate::policies::{StakeSettings, VoteBits, read_db_ticket_vote_bits};
use crate::secrets::ManagerSecrets;
use crate::select::ProcessRandom;
use crate::sign::SCRIPT_VERSION_ASSUMED;
use crate::tickets_utxos::has_voting_authority;
use crate::unmined::unix_now;
use crate::wallet::Wallet;

/// Maximum number of treasury votes that fit inside one `OP_RETURN` null-data
/// script (`(MaxDataCarrierSize - 2) / 33 = (256 - 2) / 33 = 7`, Phase 9
/// OQ7 (a) / spec 11 §3.10.1 rule 9).
pub const MAX_TREASURY_VOTES_PER_SSGEN: usize = 7;

/// Compressed secp256k1 public key byte length.
const PUBKEY_BYTES_LEN_COMPRESSED: usize = 33;
/// Byte offset of the Politeia key inside a TSpend `SignatureScript`.
const TSPEND_PIKEY_OFFSET: usize = 66;

/// Adapter bridging [`crate::DeploymentsQuerier`] (with [`Ctx`] and string
/// statuses) to [`purse_chain::DeploymentsQuerier`], caching the first
/// `deployments()` response so `dcp0010_active` and `dcp0012_active` share one
/// RPC call.
struct CtxDeploymentsAdapter<'a> {
    ctx: &'a Ctx,
    inner: &'a dyn DeploymentsQuerier,
    cache: std::cell::OnceCell<BTreeMap<String, ChainAgendaInfo>>,
}

impl purse_chain::DeploymentsQuerier for CtxDeploymentsAdapter<'_> {
    fn deployments(&self) -> Result<BTreeMap<String, ChainAgendaInfo>, AnyError> {
        if let Some(cached) = self.cache.get() {
            return Ok(cached.clone());
        }
        let raw = self.inner.deployments(self.ctx)?;
        let mut out = BTreeMap::new();
        for (id, info) in raw {
            let status = match info.status.as_str() {
                "defined" => AgendaStatus::Defined,
                "started" => AgendaStatus::Started,
                "lockedin" => AgendaStatus::LockedIn,
                "failed" => AgendaStatus::Failed,
                "active" => AgendaStatus::Active,
                _ => AgendaStatus::Defined,
            };
            out.insert(
                id,
                ChainAgendaInfo {
                    status,
                    since: info.since,
                },
            );
        }
        let _ = self.cache.set(out.clone());
        Ok(out)
    }
}

/// Queries `(dcp0010_active, dcp0012_active)` at `height` using `dq` when
/// present; when `dq` is `None` and `default_when_none` is `true` (SPV fee
/// estimation path, spec 11 §5.2/§5.3), returns `(true, true)`.
pub(crate) fn query_subsidy_split_flags(
    ctx: &Ctx,
    height: i32,
    params: &Params,
    dq: Option<&dyn DeploymentsQuerier>,
    default_when_none: bool,
) -> Result<(bool, bool), AnyError> {
    let Some(dq) = dq else {
        if default_when_none {
            return Ok((true, true));
        }
        return Ok((
            dcp0010_active(height, params, None)?,
            dcp0012_active(height, params, None)?,
        ));
    };
    let adapter = CtxDeploymentsAdapter {
        ctx,
        inner: dq,
        cache: std::cell::OnceCell::new(),
    };
    let d10 = dcp0010_active(height, params, Some(&adapter))?;
    let d12 = dcp0012_active(height, params, Some(&adapter))?;
    Ok((d10, d12))
}

/// Go's `newVoteScript` (`wallet/createtx.go:2076-2090`): builds the
/// `OP_RETURN <LE16 bits || extended_bits>` output script for a vote.
///
/// # Errors
///
/// Returns an error if the payload exceeds the null-data script limit.
pub fn new_vote_script(vote_bits: &VoteBits) -> Result<Vec<u8>, AnyError> {
    let mut payload = Vec::with_capacity(vote_bits.extended_bits.len().saturating_add(2));
    payload.extend_from_slice(&vote_bits.bits.to_le_bytes());
    payload.extend_from_slice(&vote_bits.extended_bits);
    provably_pruneable_script_v0(&payload).map_err(|err| AnyError::new(err.to_string()))
}

/// Appends the optional treasury-vote `OP_RETURN` output (`'T' 'V' ||
/// (<32-byte hash> <policy>)*`) to `vote` and upgrades `vote.version` to
/// [`TX_VERSION_TREASURY`] (`3`) when at least one valid vote is appended
/// (spec 11 §4.2, §5.11; Phase 9 OQ7 (a)).
///
/// Entries with invalid policy bytes (not `0x01` or `0x02`) or duplicate
/// tspend hashes are skipped, and at most [`MAX_TREASURY_VOTES_PER_SSGEN`]
/// (`7`) votes are included so the output always satisfies consensus
/// `MaxDataCarrierSize = 256` (`dcroxide_stake::check_ssgen`).
///
/// # Errors
///
/// Returns an error if canonical script building fails.
pub fn append_treasury_votes(vote: &mut MsgTx, votes: &[(Hash, u8)]) -> Result<usize, AnyError> {
    let mut seen = HashSet::new();
    let mut accepted = Vec::new();
    for &(hash, policy) in votes {
        if policy != TREASURY_VOTE_YES && policy != TREASURY_VOTE_NO {
            continue;
        }
        if !seen.insert(hash) {
            continue;
        }
        accepted.push((hash, policy));
        if accepted.len() == MAX_TREASURY_VOTES_PER_SSGEN {
            break;
        }
    }
    if accepted.is_empty() {
        return Ok(0);
    }

    let mut payload = Vec::with_capacity(accepted.len().saturating_mul(33).saturating_add(2));
    payload.push(b'T');
    payload.push(b'V');
    for &(hash, policy) in &accepted {
        payload.extend_from_slice(&hash.0);
        payload.push(policy);
    }
    let pk_script = ScriptBuilder::new()
        .add_op(OP_RETURN)
        .add_data(&payload)
        .script()
        .map_err(|err| AnyError::new(err.to_string()))?;
    vote.tx_out.push(TxOut {
        value: 0,
        version: DEFAULT_PK_SCRIPT_VERSION,
        pk_script,
    });
    vote.version = TX_VERSION_TREASURY;
    Ok(accepted.len())
}

/// Go's `createUnsignedVote` (`wallet/createtx.go:2093-2176`, spec 11 §4.2):
/// constructs an unsigned stake vote (`SSGen`) transaction for `ticket_hash`
/// voting on `(block_hash, block_height)` with `vote_bits`.
///
/// Validates `ticket_purchase` structurally before indexing commitment outputs
/// (Phase 9 OQ7 (a), ADR-0012 Rule 2) so malformed tickets return an error
/// instead of panicking.
///
/// # Errors
///
/// Returns an error if `ticket_purchase` is not a valid `SStx`, has zero total
/// commitment amount, or if vote script construction fails.
#[allow(
    clippy::too_many_arguments,
    reason = "matches Go's createUnsignedVote parameter set directly"
)]
pub fn create_unsigned_vote(
    ticket_hash: &Hash,
    ticket_purchase: &MsgTx,
    block_height: i32,
    block_hash: &Hash,
    vote_bits: &VoteBits,
    params: &Params,
    dcp0010_active: bool,
    dcp0012_active: bool,
) -> Result<MsgTx, AnyError> {
    let block_height_u32 = u32::try_from(block_height).map_err(|_| {
        AnyError::from(e!(
            Kind::Invalid,
            format!("negative block height {block_height}")
        ))
    })?;
    check_sstx(ticket_purchase)
        .map_err(|err| AnyError::from(e!(Kind::Invalid, err.to_string())))?;
    let Some(ticket_out0) = ticket_purchase.tx_out.first() else {
        return Err(e!(Kind::Invalid, "ticket purchase has no outputs").into());
    };
    let info = tx_sstx_stake_output_info(ticket_purchase);
    let total_commit: i128 = info.amounts.iter().map(|&a| i128::from(a)).sum();
    if total_commit <= 0 {
        return Err(e!(
            Kind::Invalid,
            "ticket purchase has non-positive commitment total"
        )
        .into());
    }

    let ssv = if dcp0012_active {
        SubsidySplitVariant::Dcp0012
    } else if dcp0010_active {
        SubsidySplitVariant::Dcp0010
    } else {
        SubsidySplitVariant::Original
    };
    let mut subsidy_cache = SubsidyCache::new(params);
    let subsidy = subsidy_cache.calc_stake_vote_subsidy_v3(i64::from(block_height), ssv);
    let vote_reward_values = calculate_rewards(&info.amounts, ticket_out0.value, subsidy);

    let mut vote = MsgTx {
        version: 1,
        ..MsgTx::default()
    };

    // Input 0: stakebase.
    let stakebase_outpoint = OutPoint {
        hash: Hash::default(),
        index: u32::MAX,
        tree: TX_TREE_REGULAR,
    };
    vote.tx_in.push(TxIn {
        previous_out_point: stakebase_outpoint,
        sequence: u32::MAX,
        value_in: subsidy,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: params.stake_base_sig_script.to_vec(),
    });

    // Input 1: ticket voting output (index 0, stake tree).
    let ticket_outpoint = OutPoint {
        hash: *ticket_hash,
        index: 0,
        tree: TX_TREE_STAKE,
    };
    vote.tx_in.push(TxIn {
        previous_out_point: ticket_outpoint,
        sequence: u32::MAX,
        value_in: ticket_out0.value,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    });

    // Output 0: block reference.
    let block_ref_script = generate_ssgen_block_ref(*block_hash, block_height_u32)
        .map_err(|err| AnyError::new(err.to_string()))?;
    vote.tx_out.push(TxOut {
        value: 0,
        version: DEFAULT_PK_SCRIPT_VERSION,
        pk_script: block_ref_script,
    });

    // Output 1: vote bits.
    let vote_script = new_vote_script(vote_bits)?;
    vote.tx_out.push(TxOut {
        value: 0,
        version: DEFAULT_PK_SCRIPT_VERSION,
        pk_script: vote_script,
    });

    // Outputs 2..: commitment rewards.
    for (i, hash160) in info.addresses.iter().enumerate() {
        let Ok(h20): Result<[u8; 20], _> = hash160.as_slice().try_into() else {
            return Err(e!(Kind::Invalid, "ticket commitment hash160 must be 20 bytes").into());
        };
        let addr = if info.is_p2sh.get(i).copied().unwrap_or(false) {
            Address::ScriptHashV0 {
                net_id: params.script_hash_addr_id,
                hash: h20,
            }
        } else {
            Address::PubKeyHashEcdsaSecp256k1V0 {
                net_id: params.pub_key_hash_addr_id,
                hash: h20,
            }
        };
        let Some((version, pk_script)) = addr.pay_vote_commitment_script() else {
            return Err(e!(
                Kind::Bug,
                "address does not produce a vote commitment script"
            )
            .into());
        };
        let reward = vote_reward_values.get(i).copied().unwrap_or(0);
        vote.tx_out.push(TxOut {
            value: reward,
            version,
            pk_script,
        });
    }

    Ok(vote)
}

/// Evaluates `TSpendPolicy(tspend_hash, Some(ticket_hash))` against a
/// snapshotted [`StakeSettings`] without taking locks or opening nested DB
/// transactions (Phase 9 OQ7 (a) / Q30 fix).
fn resolve_tspend_policy(settings: &StakeSettings, tspend_hash: &Hash, ticket_hash: &Hash) -> u8 {
    if let Some(&policy) = settings.vsp_tspend_policy.get(&VspTSpendKey {
        ticket: Hash32(ticket_hash.0),
        tspend: Hash32(tspend_hash.0),
    }) {
        return policy;
    }
    if let Some(&policy) = settings.tspend_policy.get(tspend_hash) {
        return policy;
    }
    let Some(tspend) = settings.tspends.get(tspend_hash) else {
        return TREASURY_VOTE_INVALID;
    };
    let Some(tx_in) = tspend.tx_in.first() else {
        return TREASURY_VOTE_INVALID;
    };
    let Some(pikey) = tx_in
        .signature_script
        .get(TSPEND_PIKEY_OFFSET..TSPEND_PIKEY_OFFSET + PUBKEY_BYTES_LEN_COMPRESSED)
    else {
        return TREASURY_VOTE_INVALID;
    };
    if let Some(&policy) = settings.vsp_tspend_key_policy.get(&VspTreasuryKey {
        ticket: Hash32(ticket_hash.0),
        pikey: pikey.to_vec(),
    }) {
        return policy;
    }
    settings
        .tspend_key_policy
        .get(pikey)
        .copied()
        .unwrap_or(TREASURY_VOTE_INVALID)
}

fn uniform_u32_below(bound: u32) -> u32 {
    if bound <= 1 {
        return 0;
    }
    let mut rng = ProcessRandom;
    let mut buf = [0u8; 4];
    if rng.fill(&mut buf).is_err() {
        return 0;
    }
    u32::from_le_bytes(buf).checked_rem(bound).unwrap_or(0)
}

struct BuiltVote {
    ticket_hash: Hash,
    vote: MsgTx,
    bits: u16,
}

impl Wallet {
    /// Go's `selectOwnedTickets` (`wallet/chainntfns.go:678-693`): filters
    /// `tickets` to those owned by this wallet, preserving input order.
    pub(crate) fn select_owned_tickets<R: TxRead + ?Sized>(
        &self,
        r: &mut R,
        tickets: &[Hash],
    ) -> Vec<Hash> {
        let mut owned = Vec::new();
        let log = self.wallet_logger();
        for &h in tickets {
            match self.tx_store().own_ticket(r, &Hash32(h.0)) {
                Ok(true) => owned.push(h),
                Ok(false) => {}
                Err(err) => {
                    if let Some(l) = &log {
                        l.error(&format!("Failed to query ticket ownership for {h}: {err}"));
                    }
                }
            }
        }
        owned
    }

    /// Go's `signVote` (`wallet/createtx.go:2025-2074`): signs input 1 of
    /// `vote` against output 0 of `ticket_purchase` with `SIG_HASH_ALL` and
    /// `is_treasury_enabled = true`.
    ///
    /// # Errors
    ///
    /// Wrapped in `txscript.SignTxOutput` with kind `ScriptFailure` (preserving
    /// inner errors such as `Locked` or `NotExist`).
    pub fn sign_vote<S: StoreRead + ?Sized>(
        &self,
        tx_read: &mut S,
        ticket_purchase: &MsgTx,
        vote: &mut MsgTx,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("txscript.SignTxOutput");
        let Some(ticket_out0) = ticket_purchase.tx_out.first() else {
            return Err(e!(OP, Kind::Invalid, "ticket purchase has no output 0").into());
        };
        if vote.tx_in.len() < 2 {
            return Err(e!(
                OP,
                Kind::Invalid,
                "vote transaction has fewer than 2 inputs"
            )
            .into());
        }
        let mut source = ManagerSecrets {
            manager: self.manager(),
            params: self.chain_params(),
            tx: tx_read,
        };
        let sig_script = sign_tx_input(
            vote,
            1,
            &ticket_out0.pk_script,
            SIG_HASH_ALL,
            &mut source,
            &[],
            true,
        )
        .map_err(|err| AnyError::from(e!(OP, Kind::ScriptFailure, err)))?;
        vote.tx_in[1].signature_script = sig_script;
        Ok(())
    }

    /// Go's `VoteOnOwnedTickets` (`wallet/chainntfns.go:698-925`, spec 11
    /// §5.11): constructs, signs, validates (`check_ssgen`, Phase 9 OQ7 (a)),
    /// publishes, and records votes for all owned winning tickets on
    /// `(block_hash, block_height)`.
    ///
    /// Preserves Go's publish-before-record latency ordering while applying
    /// Phase 9 OQ7 (a) safety fixes:
    /// - No nested read transaction (`Q30`) and cycle-free lock ordering.
    /// - Deterministic tspend hash iteration order capped at 7 treasury votes.
    /// - `check_ssgen` validation before publishing (`Q51`).
    /// - Exact `(ticket_hash, vote, vote_bits)` pairing in log lines (`Q16`).
    ///
    /// # Errors
    ///
    /// Wrapped in `wallet.VoteOnOwnedTickets` for network backend, deployment
    /// query, vote recording, or address watching failures.
    pub fn vote_on_owned_tickets(
        &self,
        ctx: &Ctx,
        winning_ticket_hashes: &[Hash],
        block_hash: &Hash,
        block_height: i32,
    ) -> Result<(), AnyError> {
        const OP: Op = Op::new("wallet.VoteOnOwnedTickets");
        let params = self.chain_params();
        let svh_minus_one = (params.stake_validation_height as i32).wrapping_sub(1);
        if !self.voting_enabled() || block_height < svh_minus_one {
            return Ok(());
        }

        let n = self
            .network_backend()
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        let Some(dq) = n.deployments_querier() else {
            return Err(e!(
                OP,
                "network backend does not provide deployment information"
            )
            .into());
        };
        let (dcp0010, dcp0012) =
            query_subsidy_split_flags(ctx, block_height, params, Some(dq), false)
                .map_err(|err| AnyError::from(e!(OP, err)))?;

        // Cull expired cached tspends and snapshot stake settings BEFORE
        // opening the store read transaction so there is no nested read tx
        // (Q30) and no lock-order inversion with SetTSpendPolicy/SetTreasuryKeyPolicy.
        let (_, tip_height) = self.main_chain_tip();
        let settings_snapshot = {
            let mut settings = self.stake_settings_lock();
            let tip_u32 = tip_height as u32;
            settings.tspends.retain(|_, tx| tip_u32 <= tx.expiry);
            settings.clone()
        };
        let default_vote_bits = settings_snapshot.default_vote_bits.clone();
        let log = self.wallet_logger();

        let mut built_votes: Vec<BuiltVote> = Vec::new();
        let mut watch_outpoints: Vec<OutPoint> = Vec::new();

        let view_res = self.store().view(|tx| -> Result<(), AnyError> {
            let mut r = tx;
            let ticket_hashes = self.select_owned_tickets(&mut r, winning_ticket_hashes);
            if ticket_hashes.is_empty() {
                return Ok(());
            }

            for ticket_hash in ticket_hashes {
                let ticket_tx = match self.tx_store().tx(&mut r, &Hash32(ticket_hash.0)) {
                    Ok(tx) => tx,
                    Err(err) => {
                        if let Some(l) = &log {
                            l.error(&format!(
                                "Failed to read ticket purchase transaction for owned winning ticket {ticket_hash}: {err}"
                            ));
                        }
                        continue;
                    }
                };

                let (mine, have_priv_key) = has_voting_authority(self, &mut r, &ticket_tx)?;
                if !mine || !have_priv_key {
                    continue;
                }

                let (ticket_vb, has_saved_prefs) =
                    read_db_ticket_vote_bits(params, &mut r, &ticket_hash)?;
                let mut vote_bits = if has_saved_prefs {
                    ticket_vb
                } else {
                    default_vote_bits.clone()
                };

                let dp = self.disapprove_percent();
                if dp > 0 {
                    if params.net == CurrencyNet::MAIN_NET {
                        if let Some(l) = &log {
                            l.warn("Block disapprove percent set on mainnet");
                        }
                    } else if dp > uniform_u32_below(100) {
                        if let Some(l) = &log {
                            l.info(&format!(
                                "Disapproving block {block_hash} voted with ticket {ticket_hash}"
                            ));
                        }
                        vote_bits.bits &= !0x0001;
                    }
                }

                let mut vote = match create_unsigned_vote(
                    &ticket_hash,
                    &ticket_tx,
                    block_height,
                    block_hash,
                    &vote_bits,
                    params,
                    dcp0010,
                    dcp0012,
                ) {
                    Ok(v) => v,
                    Err(err) => {
                        if let Some(l) = &log {
                            l.error(&format!(
                                "Failed to create vote transaction for ticket hash {ticket_hash}: {err}"
                            ));
                        }
                        continue;
                    }
                };

                // Deterministic tspend iteration (BTreeMap hash order) capped
                // at 7 votes per consensus MaxDataCarrierSize (OQ7 (a)).
                let mut t_votes: Vec<(Hash, u8)> = Vec::new();
                for (&tspend_hash, tspend) in &settings_snapshot.tspends {
                    if !inside_tspend_window(
                        i64::from(block_height),
                        tspend.expiry,
                        params.treasury_vote_interval,
                        params.treasury_vote_interval_multiplier,
                    ) {
                        continue;
                    }
                    let policy =
                        resolve_tspend_policy(&settings_snapshot, &tspend_hash, &ticket_hash);
                    if policy == TREASURY_VOTE_YES || policy == TREASURY_VOTE_NO {
                        t_votes.push((tspend_hash, policy));
                    }
                }
                if !t_votes.is_empty()
                    && let Err(err) = append_treasury_votes(&mut vote, &t_votes)
                    && let Some(l) = &log
                {
                    l.error(&format!(
                        "Failed to create treasury vote for ticket hash {ticket_hash}: {err}"
                    ));
                }

                if let Err(err) = self.sign_vote(&mut r, &ticket_tx, &mut vote) {
                    if let Some(l) = &log {
                        l.error(&format!(
                            "Failed to sign vote for ticket hash {ticket_hash}: {err}"
                        ));
                    }
                    continue;
                }

                // OQ7 (a) / Q51 self-check before publishing.
                if let Err(err) = check_ssgen(&vote) {
                    if let Some(l) = &log {
                        l.error(&format!(
                            "Vote for ticket hash {ticket_hash} failed CheckSSGen: {err}"
                        ));
                    }
                    continue;
                }

                let vote_hash = vote.tx_hash();
                for (out_idx, tx_out) in vote.tx_out.iter().enumerate() {
                    let (class, addrs) = stdscript::extract_addrs(
                        SCRIPT_VERSION_ASSUMED,
                        &tx_out.pk_script,
                        params,
                    );
                    if matches!(class, ScriptType::NullData | ScriptType::NonStandard) {
                        continue;
                    }
                    let relevant = addrs
                        .iter()
                        .any(|a| self.manager().address(&mut r, a).is_ok());
                    if relevant {
                        watch_outpoints.push(OutPoint {
                            hash: vote_hash,
                            index: u32::try_from(out_idx).unwrap_or(u32::MAX),
                            tree: TX_TREE_STAKE,
                        });
                    }
                }

                built_votes.push(BuiltVote {
                    ticket_hash,
                    vote,
                    bits: vote_bits.bits,
                });
            }
            Ok(())
        });

        if let Err(err) = view_res
            && let Some(l) = &log
        {
            let wrapped = AnyError::from(e!(OP, err));
            l.error(&format!("View failed: {wrapped}"));
        }

        if built_votes.is_empty() {
            return Ok(());
        }

        let received = unix_now();
        let mut vote_txs = Vec::with_capacity(built_votes.len());
        let mut vote_records = Vec::with_capacity(built_votes.len());
        for bv in built_votes {
            let vote_hash = bv.vote.tx_hash();
            match TxRecord::from_msg_tx(bv.vote.clone(), received) {
                Ok(rec) => {
                    self.mark_recently_published(vote_hash);
                    if let Some(l) = &log {
                        l.info(&format!(
                            "Voting on block {block_hash} (height {block_height}) using ticket {} (vote hash: {vote_hash} bits: {})",
                            bv.ticket_hash, bv.bits
                        ));
                    }
                    vote_records.push(rec);
                }
                Err(err) => {
                    if let Some(l) = &log {
                        l.error(&format!("Failed to create transaction record: {err}"));
                    }
                }
            }
            vote_txs.push(bv.vote);
        }

        // Publish BEFORE recording to minimize vote propagation latency.
        if let Err(err) = n.publish_transactions(ctx, &vote_txs)
            && let Some(l) = &log
        {
            l.error(&format!("Failed to send one or more votes: {err}"));
        }

        if !watch_outpoints.is_empty()
            && let Err(err) = n.load_tx_filter(ctx, false, &[], &watch_outpoints)
            && let Some(l) = &log
        {
            l.error(&format!("Failed to watch outpoints: {err}"));
        }

        // Record all votes in one Update WITHOUT taking lockedOutpointMu
        // (process_transaction_record skips locked outpoints for SSGen).
        if !vote_records.is_empty() {
            self.store().update(|dbtx| -> Result<(), AnyError> {
                let mut unused_locked = HashSet::new();
                for rec in &vote_records {
                    let _ = self.process_transaction_record(ctx, dbtx, &mut unused_locked, rec)?;
                }
                Ok(())
            })?;
        }

        if let Ok(n) = self.network_backend() {
            self.watch_hd_addrs(ctx, false, &*n)?;
        }

        Ok(())
    }

    /// Go's `RevokeOwnedTickets` (`wallet/chainntfns.go:927-933`): deprecated
    /// no-op retained for API compatibility (DCP0009 automatic revocations).
    pub fn revoke_owned_tickets(
        &self,
        _ctx: &Ctx,
        _missed_ticket_hashes: &[Hash],
    ) -> Result<(), AnyError> {
        Ok(())
    }
}
