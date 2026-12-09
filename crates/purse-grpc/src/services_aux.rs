// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Six Spec 20 gRPC services: `SeedService`, `AgendaService`, `VotingService`,
//! `MessageVerificationService`, `DecodeMessageService`, and `NetworkService`
//! (`internal/rpc/rpcserver/server.go:3177-3846`, spec 20 §5.8–§5.13).

use std::collections::BTreeMap;
use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_stake::{TxType as StakeTxType, addr_from_sstx_pk_scr_commitment, determine_tx_type};
use dcroxide_standalone::is_coin_base_tx;
use dcroxide_txscript::disasm_string;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_txscript::stdscript::{ScriptType, determine_required_sigs, extract_addrs};
use dcroxide_wire::{Cursor, MsgTx};
use purse_errors::AnyError;
use purse_seed::{SeedErrorExt, walletseed};
use purse_udb::treasury::{TREASURY_VOTE_INVALID, TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_wallet::{BlockIdentifier, TransactionType, current_agendas, verify_message};
use purse_walletrpc as pb;
use tonic::{Request, Response, Status};
use zeroize::Zeroizing;

use crate::bridge::run_blocking;
use crate::errors::{
    decode_grpc_address, decode_hash, encode_hex_lower, go_quote, raw_error_to_status,
    translate_error,
};
use crate::state::GrpcServiceContext;

const MIN_SEED_BYTES: u32 = 16;
const RECOMMENDED_SEED_BYTES: u32 = 32;
const MAX_SEED_BYTES: u32 = 64;
const COMPRESSED_PUBKEY_LEN: usize = 33;

/// Maps wallet [`TransactionType`] to proto [`pb::transaction_details::TransactionType`]
/// (`marshalTxType`, spec 19 §4.7, spec 20 §4.4).
#[must_use]
pub const fn marshal_tx_type(ty: TransactionType) -> i32 {
    match ty {
        TransactionType::Coinbase => pb::transaction_details::TransactionType::Coinbase as i32,
        TransactionType::TicketPurchase => {
            pb::transaction_details::TransactionType::TicketPurchase as i32
        }
        TransactionType::Vote => pb::transaction_details::TransactionType::Vote as i32,
        TransactionType::Revocation => pb::transaction_details::TransactionType::Revocation as i32,
        TransactionType::Regular => pb::transaction_details::TransactionType::Regular as i32,
    }
}

/// Classifies a wire [`MsgTx`] identically to `wallet.TxTransactionType`
/// (`wallet/notifications.go:430-442`, spec 20 §5.12 & Q33).
#[must_use]
pub fn tx_transaction_type(tx: &MsgTx) -> TransactionType {
    if is_coin_base_tx(tx, false) || is_coin_base_tx(tx, true) {
        return TransactionType::Coinbase;
    }
    match determine_tx_type(tx) {
        StakeTxType::SStx => TransactionType::TicketPurchase,
        StakeTxType::SSGen => TransactionType::Vote,
        StakeTxType::SSRtx => TransactionType::Revocation,
        StakeTxType::Regular
        | StakeTxType::TAdd
        | StakeTxType::TSpend
        | StakeTxType::TreasuryBase => TransactionType::Regular,
    }
}

/// Maps `dcroxide_txscript::stdscript::ScriptType` to `DecodedTransaction.Output.ScriptClass`
/// (`scProto`, spec 20 §4.4).
#[must_use]
pub const fn sc_proto_output(st: ScriptType) -> i32 {
    use pb::decoded_transaction::output::ScriptClass as SC;
    match st {
        ScriptType::PubKeyEcdsaSecp256k1 => SC::PubKey as i32,
        ScriptType::PubKeyHashEcdsaSecp256k1 => SC::PubKeyHash as i32,
        ScriptType::ScriptHash => SC::ScriptHash as i32,
        ScriptType::MultiSig => SC::MultiSig as i32,
        ScriptType::NullData => SC::NullData as i32,
        ScriptType::StakeSubmissionPubKeyHash | ScriptType::StakeSubmissionScriptHash => {
            SC::StakeSubmission as i32
        }
        ScriptType::StakeGenPubKeyHash | ScriptType::StakeGenScriptHash => SC::StakeGen as i32,
        ScriptType::StakeRevocationPubKeyHash | ScriptType::StakeRevocationScriptHash => {
            SC::StakeRevocation as i32
        }
        ScriptType::StakeChangePubKeyHash | ScriptType::StakeChangeScriptHash => {
            SC::StakeSubChange as i32
        }
        ScriptType::PubKeyEd25519 | ScriptType::PubKeySchnorrSecp256k1 => SC::PubKeyAlt as i32,
        ScriptType::PubKeyHashEd25519 | ScriptType::PubKeyHashSchnorrSecp256k1 => {
            SC::PubKeyHashAlt as i32
        }
        ScriptType::TreasuryGenPubKeyHash | ScriptType::TreasuryGenScriptHash => SC::Tgen as i32,
        ScriptType::TreasuryAdd => SC::Tadd as i32,
        ScriptType::NonStandard => SC::NonStandard as i32,
    }
}

/// Maps `dcroxide_txscript::stdscript::ScriptType` to `ValidateAddressResponse.ScriptType`
/// (`scProto`, spec 19 §4.7).
#[must_use]
pub const fn sc_proto_validate(st: ScriptType) -> i32 {
    sc_proto_output(st)
}

fn parse_policy_str(policy: &str) -> Result<u8, Status> {
    match policy {
        "" | "abstain" | "invalid" => Ok(TREASURY_VOTE_INVALID),
        "yes" => Ok(TREASURY_VOTE_YES),
        "no" => Ok(TREASURY_VOTE_NO),
        other => Err(Status::invalid_argument(format!(
            "unknown policy {}",
            go_quote(other)
        ))),
    }
}

fn policy_byte_to_str(policy: u8, unset_is_abstain: bool) -> String {
    match policy {
        TREASURY_VOTE_YES => "yes".to_string(),
        TREASURY_VOTE_NO => "no".to_string(),
        _ if unset_is_abstain => "abstain".to_string(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// SeedService (spec 20 §5.8)
// ---------------------------------------------------------------------------

/// `walletrpc.SeedService` implementation.
#[derive(Clone, Default)]
pub struct SeedServiceImpl;

#[tonic::async_trait]
impl pb::seed_service_server::SeedService for SeedServiceImpl {
    async fn generate_random_seed(
        &self,
        request: Request<pb::GenerateRandomSeedRequest>,
    ) -> Result<Response<pb::GenerateRandomSeedResponse>, Status> {
        let req = request.into_inner();
        let size = if req.seed_length == 0 {
            RECOMMENDED_SEED_BYTES
        } else {
            req.seed_length
        };
        if !(MIN_SEED_BYTES..=MAX_SEED_BYTES).contains(&size) {
            return Err(Status::invalid_argument("invalid seed length"));
        }
        let seed = walletseed::generate_random_seed(size as usize).map_err(|err| {
            let ae: AnyError = err.into();
            Status::internal(ae.render(":: "))
        })?;
        let seed_hex = encode_hex_lower(seed.as_bytes());
        let seed_mnemonic = walletseed::encode_mnemonic(seed.as_bytes());
        Ok(Response::new(pb::GenerateRandomSeedResponse {
            seed_bytes: seed.as_bytes().to_vec(),
            seed_hex,
            seed_mnemonic: seed_mnemonic.as_str().to_string(),
        }))
    }

    async fn decode_seed(
        &self,
        request: Request<pb::DecodeSeedRequest>,
    ) -> Result<Response<pb::DecodeSeedResponse>, Status> {
        let input = Zeroizing::new(request.into_inner().user_input);
        match walletseed::decode_user_input(input.as_str()) {
            Ok(seed) => Ok(Response::new(pb::DecodeSeedResponse {
                decoded_seed: seed.as_bytes().to_vec(),
            })),
            Err(err) => {
                // QK-0729 / OQ6 (a): render via zeroizing helper and return exact Go status text.
                let rendered = err.render_zeroizing(":: ");
                Err(Status::invalid_argument(rendered.as_str()))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// AgendaService (spec 20 §5.9)
// ---------------------------------------------------------------------------

/// `walletrpc.AgendaService` implementation.
#[derive(Clone)]
pub struct AgendaServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl AgendaServiceImpl {
    /// Creates an [`AgendaServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::agenda_service_server::AgendaService for AgendaServiceImpl {
    async fn agendas(
        &self,
        _request: Request<pb::AgendasRequest>,
    ) -> Result<Response<pb::AgendasResponse>, Status> {
        let (version, deployments) = current_agendas(&self.ctx.params);
        let agendas = deployments
            .iter()
            .map(|d| pb::agendas_response::Agenda {
                id: d.vote.id.to_string(),
                description: d.vote.description.to_string(),
                mask: u32::from(d.vote.mask),
                choices: d
                    .vote
                    .choices
                    .iter()
                    .map(|c| pb::agendas_response::Choice {
                        id: c.id.to_string(),
                        description: c.description.to_string(),
                        bits: u32::from(c.bits),
                        is_abstain: c.is_abstain,
                        is_no: c.is_no,
                    })
                    .collect(),
                #[allow(
                    clippy::cast_possible_wrap,
                    reason = "Spec 20 §5.9 reinterprets uint64 timestamp as int64"
                )]
                start_time: d.start_time as i64,
                #[allow(
                    clippy::cast_possible_wrap,
                    reason = "Spec 20 §5.9 reinterprets uint64 timestamp as int64"
                )]
                expire_time: d.expire_time as i64,
            })
            .collect();
        Ok(Response::new(pb::AgendasResponse { version, agendas }))
    }
}

// ---------------------------------------------------------------------------
// VotingService (spec 20 §5.10)
// ---------------------------------------------------------------------------

/// `walletrpc.VotingService` implementation (gated by readiness).
#[derive(Clone)]
pub struct VotingServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl VotingServiceImpl {
    /// Creates a [`VotingServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::voting_service_server::VotingService for VotingServiceImpl {
    async fn vote_choices(
        &self,
        request: Request<pb::VoteChoicesRequest>,
    ) -> Result<Response<pb::VoteChoicesResponse>, Status> {
        let req = request.into_inner();
        let ticket_hash = if req.ticket_hash.is_empty() {
            None
        } else {
            Some(Hash::new(&req.ticket_hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid hash length of {}, want 32",
                    req.ticket_hash.len()
                ))
            })?)
        };
        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        let resp = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            let (version, agendas) = current_agendas(wallet.chain_params());
            let (choices_map, vote_bits) = wallet
                .agenda_choices(ticket_hash.as_ref())
                .map_err(|err| translate_error(&err))?;
            let choices = agendas
                .iter()
                .map(|d| {
                    let choice_id = choices_map
                        .get(d.vote.id)
                        .cloned()
                        .unwrap_or_else(|| "abstain".to_string());
                    let choice_description = d
                        .vote
                        .choices
                        .iter()
                        .find(|c| c.id == choice_id)
                        .map(|c| c.description.to_string())
                        .unwrap_or_default();
                    pb::vote_choices_response::Choice {
                        agenda_id: d.vote.id.to_string(),
                        agenda_description: d.vote.description.to_string(),
                        choice_id,
                        choice_description,
                    }
                })
                .collect();
            Ok(pb::VoteChoicesResponse {
                version,
                choices,
                votebits: u32::from(vote_bits),
            })
        })
        .await?;
        Ok(Response::new(resp))
    }

    async fn set_vote_choices(
        &self,
        request: Request<pb::SetVoteChoicesRequest>,
    ) -> Result<Response<pb::SetVoteChoicesResponse>, Status> {
        let req = request.into_inner();
        let ticket_hash = if req.ticket_hash.is_empty() {
            None
        } else {
            Some(Hash::new(&req.ticket_hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid hash length of {}, want 32",
                    req.ticket_hash.len()
                ))
            })?)
        };
        let mut choice_map = BTreeMap::new();
        for c in req.choices {
            choice_map.insert(c.agenda_id, c.choice_id);
        }
        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        let votebits = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            let bits = wallet
                .set_agenda_choices(ticket_hash.as_ref(), &choice_map)
                .map_err(|err| translate_error(&err))?;
            Ok(u32::from(bits))
        })
        .await?;
        Ok(Response::new(pb::SetVoteChoicesResponse { votebits }))
    }

    async fn t_spend_policies(
        &self,
        request: Request<pb::TSpendPoliciesRequest>,
    ) -> Result<Response<pb::TSpendPoliciesResponse>, Status> {
        let req = request.into_inner();
        let ticket_hash = if req.ticket_hash.is_empty() {
            None
        } else {
            Some(Hash::new(&req.ticket_hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid hash length of {}, want 32",
                    req.ticket_hash.len()
                ))
            })?)
        };
        let single_hash = if req.hash.is_empty() {
            None
        } else {
            Some(Hash::new(&req.hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid hash length of {}, want 32",
                    req.hash.len()
                ))
            })?)
        };

        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        let ticket_bytes = req.ticket_hash;
        let policies = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            if let Some(h) = single_hash {
                let p = wallet.tspend_policy(&h, ticket_hash.as_ref());
                return Ok(vec![pb::t_spend_policies_response::Policy {
                    hash: h.0.to_vec(),
                    policy: policy_byte_to_str(p, true),
                    ticket_hash: ticket_bytes,
                }]);
            }
            // Wallet::get_all_tspends returns cached tspends in deterministic ascending hash order (OQ6 (a)).
            let tspends = wallet.get_all_tspends();
            let mut out = Vec::with_capacity(tspends.len());
            for tx in tspends {
                let h = tx.tx_hash();
                let p = wallet.tspend_policy(&h, ticket_hash.as_ref());
                out.push(pb::t_spend_policies_response::Policy {
                    hash: h.0.to_vec(),
                    policy: policy_byte_to_str(p, false),
                    ticket_hash: ticket_bytes.clone(),
                });
            }
            Ok(out)
        })
        .await?;

        Ok(Response::new(pb::TSpendPoliciesResponse { policies }))
    }

    async fn set_t_spend_policy(
        &self,
        request: Request<pb::SetTSpendPolicyRequest>,
    ) -> Result<Response<pb::SetTSpendPolicyResponse>, Status> {
        let req = request.into_inner();
        if req.hash.len() != 32 {
            return Err(Status::invalid_argument(format!(
                "invalid tspend hash length, expected 32 got {}",
                req.hash.len()
            )));
        }
        let hash = Hash::new(&req.hash).map_err(|_| {
            Status::invalid_argument(format!(
                "invalid tspend hash length, expected 32 got {}",
                req.hash.len()
            ))
        })?;
        let ticket_hash = if req.ticket_hash.is_empty() {
            None
        } else if req.ticket_hash.len() != 32 {
            return Err(Status::invalid_argument(format!(
                "invalid ticket hash length, expected 32 got {}",
                req.ticket_hash.len()
            )));
        } else {
            Some(Hash::new(&req.ticket_hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid ticket hash length, expected 32 got {}",
                    req.ticket_hash.len()
                ))
            })?)
        };
        let policy = parse_policy_str(&req.policy)?;
        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            // Spec 20 Q15 / OQ2 (a): SetTSpendPolicy returns wallet errors RAW (untranslated).
            wallet
                .set_tspend_policy(&hash, policy, ticket_hash.as_ref())
                .map_err(|err| raw_error_to_status(&err))
        })
        .await?;
        Ok(Response::new(pb::SetTSpendPolicyResponse {}))
    }

    async fn treasury_policies(
        &self,
        _request: Request<pb::TreasuryPoliciesRequest>,
    ) -> Result<Response<pb::TreasuryPoliciesResponse>, Status> {
        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        let policies = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            // Deterministic order: wallet-wide first, then per-ticket, sorted by (key, ticket) (OQ6 (a)).
            let raw = wallet.treasury_key_policies();
            let mut wallet_wide = Vec::new();
            let mut per_ticket = Vec::new();
            for item in raw {
                if item.ticket.is_none() {
                    wallet_wide.push(item);
                } else {
                    per_ticket.push(item);
                }
            }
            wallet_wide.sort_by(|a, b| a.pi_key.cmp(&b.pi_key));
            per_ticket.sort_by(|a, b| {
                a.pi_key
                    .cmp(&b.pi_key)
                    .then_with(|| a.ticket.map(|h| h.0).cmp(&b.ticket.map(|h| h.0)))
            });
            let out = wallet_wide
                .into_iter()
                .chain(per_ticket)
                .map(|p| pb::treasury_policies_response::Policy {
                    key: p.pi_key,
                    policy: policy_byte_to_str(p.policy, false),
                    ticket_hash: p.ticket.map(|h| h.0.to_vec()).unwrap_or_default(),
                })
                .collect();
            Ok(out)
        })
        .await?;
        Ok(Response::new(pb::TreasuryPoliciesResponse { policies }))
    }

    async fn set_treasury_policy(
        &self,
        request: Request<pb::SetTreasuryPolicyRequest>,
    ) -> Result<Response<pb::SetTreasuryPolicyResponse>, Status> {
        let req = request.into_inner();
        let ticket_hash = if req.ticket_hash.is_empty() {
            None
        } else {
            Some(Hash::new(&req.ticket_hash).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid hash length of {}, want 32",
                    req.ticket_hash.len()
                ))
            })?)
        };
        if req.key.len() != COMPRESSED_PUBKEY_LEN {
            return Err(Status::invalid_argument("treasury key must be 33 bytes"));
        }
        let policy = parse_policy_str(&req.policy)?;
        let key = req.key;
        let wallet = self.ctx.require_wallet("walletrpc.VotingService")?;
        run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            wallet
                .set_treasury_key_policy(&key, policy, ticket_hash.as_ref())
                .map_err(|err| translate_error(&err))
        })
        .await?;
        Ok(Response::new(pb::SetTreasuryPolicyResponse {}))
    }
}

// ---------------------------------------------------------------------------
// MessageVerificationService (spec 20 §5.11)
// ---------------------------------------------------------------------------

/// `walletrpc.MessageVerificationService` implementation.
#[derive(Clone)]
pub struct MessageVerificationServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl MessageVerificationServiceImpl {
    /// Creates a [`MessageVerificationServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::message_verification_service_server::MessageVerificationService
    for MessageVerificationServiceImpl
{
    async fn verify_message(
        &self,
        request: Request<pb::VerifyMessageRequest>,
    ) -> Result<Response<pb::VerifyMessageResponse>, Status> {
        let req = request.into_inner();
        let addr = decode_grpc_address(&req.address, &self.ctx.params)?;
        if !matches!(addr, Address::PubKeyHashEcdsaSecp256k1V0 { .. }) {
            return Err(Status::invalid_argument(
                "address must be secp256k1 pay-to-pubkey-hash",
            ));
        }
        let valid = verify_message(&req.message, &addr, &req.signature, &self.ctx.params)
            .map_err(|err| translate_error(&err))?;
        Ok(Response::new(pb::VerifyMessageResponse { valid }))
    }
}

// ---------------------------------------------------------------------------
// DecodeMessageService (spec 20 §5.12)
// ---------------------------------------------------------------------------

/// `walletrpc.DecodeMessageService` implementation.
#[derive(Clone)]
pub struct DecodeMessageServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl DecodeMessageServiceImpl {
    /// Creates a [`DecodeMessageServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::decode_message_service_server::DecodeMessageService for DecodeMessageServiceImpl {
    async fn decode_raw_transaction(
        &self,
        request: Request<pb::DecodeRawTransactionRequest>,
    ) -> Result<Response<pb::DecodeRawTransactionResponse>, Status> {
        let raw = request.into_inner().serialized_transaction;
        let mut cursor = Cursor::new(&raw);
        let tx = MsgTx::decode(&mut cursor)
            .map_err(|err| Status::invalid_argument(format!("Could not decode Tx: {err}")))?;
        let tx_hash = tx.tx_hash();
        let tx_type = tx_transaction_type(&tx);
        let stake_type = determine_tx_type(&tx);

        let inputs = tx
            .tx_in
            .iter()
            .map(|tx_in| {
                let asm = disasm_string(&tx_in.signature_script).0;
                pb::decoded_transaction::Input {
                    previous_transaction_hash: tx_in.previous_out_point.hash.0.to_vec(),
                    previous_transaction_index: tx_in.previous_out_point.index,
                    tree: i32::from(tx_in.previous_out_point.tree),
                    sequence: tx_in.sequence,
                    amount_in: tx_in.value_in,
                    block_height: tx_in.block_height,
                    block_index: tx_in.block_index,
                    signature_script: tx_in.signature_script.clone(),
                    signature_script_asm: asm,
                }
            })
            .collect();

        let mut outputs = Vec::with_capacity(tx.tx_out.len());
        for (idx, tx_out) in tx.tx_out.iter().enumerate() {
            let asm = disasm_string(&tx_out.pk_script).0;
            let (script_class, addresses, required_signatures) = if stake_type == StakeTxType::SStx
                && idx % 2 == 1
            {
                // Spec 20 Q2 & Q10 / OQ6 (a): odd ticket commitment outputs report
                // STAKE_SUBMISSION, single commitment address, required_signatures=0,
                // and commitment_amount=0.
                let addr_str = match addr_from_sstx_pk_scr_commitment(
                    &tx_out.pk_script,
                    &self.ctx.params,
                ) {
                    Ok(a) => a.to_string(),
                    Err(_) => format!(
                        "[error] failed to decode ticket commitment addr output for tx hash {tx_hash}, output idx {idx}"
                    ),
                };
                (
                    pb::decoded_transaction::output::ScriptClass::StakeSubmission as i32,
                    vec![addr_str],
                    0i32,
                )
            } else {
                let (st, addrs) =
                    extract_addrs(tx_out.version, &tx_out.pk_script, &self.ctx.params);
                let req_sigs =
                    i32::from(determine_required_sigs(tx_out.version, &tx_out.pk_script));
                let addr_strs = addrs.into_iter().map(|a| a.to_string()).collect();
                (sc_proto_output(st), addr_strs, req_sigs)
            };

            outputs.push(pb::decoded_transaction::Output {
                value: tx_out.value,
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "Output index fits u32 in Decred MsgTx"
                )]
                index: idx as u32,
                version: i32::from(tx_out.version),
                script: tx_out.pk_script.clone(),
                script_asm: asm,
                required_signatures,
                script_class,
                addresses,
                commitment_amount: 0,
            });
        }

        Ok(Response::new(pb::DecodeRawTransactionResponse {
            transaction: Some(pb::DecodedTransaction {
                transaction_hash: tx_hash.0.to_vec(),
                version: i32::from(tx.version),
                lock_time: tx.lock_time,
                expiry: tx.expiry,
                transaction_type: marshal_tx_type(tx_type),
                inputs,
                outputs,
            }),
        }))
    }
}

// ---------------------------------------------------------------------------
// NetworkService (spec 20 §5.13)
// ---------------------------------------------------------------------------

/// `walletrpc.NetworkService` implementation (gated by readiness).
#[derive(Clone)]
pub struct NetworkServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl NetworkServiceImpl {
    /// Creates a [`NetworkServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::network_service_server::NetworkService for NetworkServiceImpl {
    async fn get_raw_block(
        &self,
        request: Request<pb::GetRawBlockRequest>,
    ) -> Result<Response<pb::GetRawBlockResponse>, Status> {
        let req = request.into_inner();
        let wallet = self.ctx.require_wallet("walletrpc.NetworkService")?;
        let block_bytes = run_blocking(&self.ctx.parent_ctx, move |rpc_ctx| {
            let n = wallet
                .network_backend()
                .map_err(|err| translate_error(&err))?;
            let hash = if req.block_hash.is_empty() {
                let info = wallet
                    .block_info(BlockIdentifier::Height(req.block_height))
                    .map_err(|err| translate_error(&err))?;
                info.hash
            } else {
                decode_hash(&req.block_hash, "invalid blockhash")?
            };
            let blocks = n
                .blocks(&rpc_ctx, &[hash])
                .map_err(|err| translate_error(&err))?;
            let Some(blk) = blocks.first() else {
                return Err(Status::internal("network returned 0 blocks"));
            };
            Ok(blk.serialize())
        })
        .await?;
        Ok(Response::new(pb::GetRawBlockResponse {
            block: block_bytes,
        }))
    }
}
