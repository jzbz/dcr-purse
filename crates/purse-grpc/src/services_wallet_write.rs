// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Mutating, authoring, signing, publishing, ticket, rescan, and VSP RPC
//! handlers for `walletrpc.WalletService` (spec 19 §5.6.26–§5.6.46,
//! §5.6.49–§5.6.51, §5.6.53–§5.6.57, §5.6.59–§5.6.65).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::mpsc::channel;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{
    new_address_pub_key_ecdsa_secp256k1_v0_raw, new_address_script_hash_v0,
};
use dcroxide_txscript::stdscript::{ScriptType, determine_required_sigs, extract_addrs};
use dcroxide_txscript::{SIG_HASH_ALL, SigHashType};
use dcroxide_wire::{MsgTx, TxOut};
use purse_ctx::Ctx;
use purse_dcrutil::{Amount, Wif, new_amount};
use purse_errors::{AnyError, Kind, Op, e};
use purse_hdkeychain::ExtendedKey;
use purse_txauthor::ChangeSource;
use purse_txrules::{DEFAULT_RELAY_FEE_PER_KB, tx_pays_high_fees};
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_wallet::{
    BlockIdentifier, GapPolicy, OutputSelectionAlgorithm, PrevScripts, ProcessRandom,
    PurchaseTicketsRequest, VspClientConfig, VspPolicy,
};
use purse_walletrpc as pb;
use tonic::Status;
use zeroize::Zeroizing;

use crate::bridge::{GuardedStream, StreamSender, run_blocking, spawn_stream_thread};
use crate::errors::{
    decode_destination, decode_grpc_address, decode_hash, encode_hex_lower, format_grpc_status,
    raw_error_to_status, require_network_backend, translate_error, translate_nested_status,
};
use crate::services_wallet_helpers::{
    StaticChangeSource, check_secp256k1_sign_addr, decode_msg_tx, format_additional_script_err,
    marshal_vsp_tracked_tickets,
};
use crate::state::{GrpcServiceContext, TempUnlockGuard};

const WALLET_SVC: &str = "walletrpc.WalletService";
const INSECURE_PUB_PASSPHRASE: &[u8] = b"public";
const SCRIPT_VERSION_ASSUMED: u16 = 0;

/// `WalletService.ChangePassphrase` (spec 19 §5.6.26).
pub(crate) async fn change_passphrase(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ChangePassphraseRequest,
) -> Result<pb::ChangePassphraseResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let key = req.key;
    let old = Zeroizing::new(req.old_passphrase);
    let new = Zeroizing::new(req.new_passphrase);

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        match key {
            0 => wallet
                .change_private_passphrase(old.as_slice(), new.as_slice())
                .map_err(|err| translate_error(&err))?,
            1 => {
                let eff_old = if old.is_empty() {
                    INSECURE_PUB_PASSPHRASE
                } else {
                    old.as_slice()
                };
                let eff_new = if new.is_empty() {
                    INSECURE_PUB_PASSPHRASE
                } else {
                    new.as_slice()
                };
                wallet
                    .change_public_passphrase(eff_old, eff_new)
                    .map_err(|err| translate_error(&err))?;
            }
            other => {
                return Err(Status::invalid_argument(format!(
                    "Unknown key type ({other})"
                )));
            }
        }
        Ok(pb::ChangePassphraseResponse {})
    })
    .await
}

/// `WalletService.RenameAccount` (spec 19 §5.6.27).
pub(crate) async fn rename_account(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::RenameAccountRequest,
) -> Result<pb::RenameAccountResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet
            .rename_account(req.account_number, req.new_name.as_bytes())
            .map_err(|err| translate_error(&err))?;
        Ok(pb::RenameAccountResponse {})
    })
    .await
}

/// `WalletService.Rescan` (server-streaming, spec 19 §5.6.28).
pub(crate) async fn rescan(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::RescanRequest,
) -> Result<GuardedStream<pb::RescanResponse>, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let n = require_network_backend(&wallet)?;

    let id = if !req.begin_hash.is_empty() && req.begin_height != 0 {
        return Err(Status::invalid_argument(
            "begin hash and height must not be set together",
        ));
    } else if req.begin_height < 0 {
        return Err(Status::invalid_argument(
            "begin height must be non-negative",
        ));
    } else if !req.begin_hash.is_empty() {
        if req.begin_hash.len() != 32 {
            return Err(Status::invalid_argument("block hash has invalid length"));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&req.begin_hash);
        BlockIdentifier::Hash(Hash(arr))
    } else {
        BlockIdentifier::Height(req.begin_height)
    };

    let wallet_bi = Arc::clone(&wallet);
    let start_height = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let info = wallet_bi
            .block_info(id)
            .map_err(|err| translate_error(&err))?;
        Ok(info.height)
    })
    .await?;

    spawn_stream_thread(
        "grpc-rescan",
        &ctx.parent_ctx,
        1,
        move |stream_ctx, sender: StreamSender<pb::RescanResponse>| {
            let (prog_tx, prog_rx) = channel();
            let w_worker = Arc::clone(&wallet);
            let ctx_worker = stream_ctx.clone();
            let handle = std::thread::Builder::new()
                .name("grpc-rescan-work".to_string())
                .spawn(move || {
                    w_worker.rescan_progress_from_height(
                        &ctx_worker,
                        n.as_ref(),
                        start_height,
                        prog_tx,
                    );
                });

            let Ok(worker_handle) = handle else {
                let _ = sender.send(Err(Status::internal("failed to spawn rescan worker")));
                return;
            };

            let mut sent_err = false;
            for p in prog_rx {
                if let Some(err) = p.err {
                    let _ = sender.send(Err(translate_error(&err)));
                    sent_err = true;
                    break;
                }
                if !sender.send(Ok(pb::RescanResponse {
                    rescanned_through: p.scanned_through,
                })) {
                    sent_err = true;
                    break;
                }
            }
            if !sent_err && stream_ctx.is_done() {
                let _ = sender.send(Err(Status::cancelled("rescan canceled")));
            }
            // Wait briefly or let worker notice stream_ctx cancellation if still winding down.
            let _ = worker_handle.join();
        },
    )
}

/// `WalletService.NextAccount` (spec 19 §5.6.29).
pub(crate) async fn next_account(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::NextAccountRequest,
) -> Result<pb::NextAccountResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    if req.account_name.is_empty() {
        return Err(Status::invalid_argument("account name may not be empty"));
    }
    let account_number = run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        wallet
            .next_account(&rpc_ctx, req.account_name.as_bytes())
            .map_err(|err| translate_error(&err))
    })
    .await?;
    Ok(pb::NextAccountResponse { account_number })
}

/// `WalletService.NextAddress` (spec 19 §5.6.30).
pub(crate) async fn next_address(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::NextAddressRequest,
) -> Result<pb::NextAddressResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    // Validate gap_policy before kind (spec 19 §5.6.30).
    let policy = match req.gap_policy {
        0 => GapPolicy::default(),
        1 => GapPolicy::Error,
        2 => GapPolicy::Ignore,
        3 => GapPolicy::Wrap,
        other => return Err(Status::invalid_argument(format!("gap_policy={other}"))),
    };
    let kind = req.kind;
    if kind != 0 && kind != 1 {
        return Err(Status::invalid_argument(format!("kind={kind}")));
    }

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let xaddr = if kind == 0 {
            wallet.new_external_address(&rpc_ctx, req.account, policy)
        } else {
            wallet.new_internal_address(&rpc_ctx, req.account, policy)
        }
        .map_err(|err| translate_error(&err))?;

        let addr_str = xaddr.address().to_string();
        let pk_addr =
            new_address_pub_key_ecdsa_secp256k1_v0_raw(xaddr.pub_key(), wallet.chain_params())
                .map_err(|err| {
                    let ae: AnyError =
                        e!(Op::new("stdaddr.NewAddressPubKey"), err.to_string()).into();
                    translate_error(&ae)
                })?;
        Ok(pb::NextAddressResponse {
            address: addr_str,
            public_key: pk_addr.to_string(),
        })
    })
    .await
}

/// `WalletService.ImportPrivateKey` (spec 19 §5.6.31 & Q10 / Q11).
pub(crate) async fn import_private_key(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ImportPrivateKeyRequest,
) -> Result<pb::ImportPrivateKeyResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let wif_str = Zeroizing::new(req.private_key_wif);
    let wif =
        Wif::decode(wif_str.as_str(), wallet.chain_params().private_key_id).map_err(|err| {
            Status::invalid_argument(format!("Invalid WIF-encoded private key: {err}"))
        })?;

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        // Spec 19 §5.6.31 step 2 / Q11: unlock happens before account/scan validation.
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;

        if req.account != IMPORTED_ADDR_ACCOUNT {
            return Err(Status::invalid_argument(
                "Only the imported account accepts private key imports",
            ));
        }
        if req.scan_from < 0 {
            return Err(Status::invalid_argument(
                "Attempted to scan from a negative block height",
            ));
        }
        // Spec 19 Q10 / Phase 12 OQ6 (a): inverted scan_from check.
        if req.scan_from > 0 && req.rescan {
            return Err(Status::invalid_argument(
                "Passed a rescan height without rescan set",
            ));
        }
        let n = require_network_backend(&wallet)?;
        let _ = wallet
            .import_private_key(&rpc_ctx, &wif)
            .map_err(|err| translate_error(&err))?;

        if req.rescan {
            let w_bg = Arc::clone(&wallet);
            let scan_from = req.scan_from;
            let _ = std::thread::Builder::new()
                .name("grpc-import-rescan".to_string())
                .spawn(move || {
                    let _ = w_bg.rescan_from_height(&Ctx::background(), n.as_ref(), scan_from);
                });
        }
        Ok(pb::ImportPrivateKeyResponse {})
    })
    .await
}

/// `WalletService.ImportExtendedPublicKey` (spec 19 §5.6.32, RAW xpub parse).
pub(crate) async fn import_extended_public_key(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ImportExtendedPublicKeyRequest,
) -> Result<pb::ImportExtendedPublicKeyResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let xpub = ExtendedKey::new_key_from_string(&req.xpub, wallet.chain_params())
        .map_err(|err| Status::unknown(err.to_string()))?;

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let n = require_network_backend(&wallet)?;
        wallet
            .import_xpub_account(&rpc_ctx, req.account_name.as_bytes(), &xpub)
            .map_err(|err| translate_error(&err))?;
        if req.rescan {
            let w_bg = Arc::clone(&wallet);
            let scan_from = req.scan_from;
            let _ = std::thread::Builder::new()
                .name("grpc-import-rescan".to_string())
                .spawn(move || {
                    let _ = w_bg.rescan_from_height(&Ctx::background(), n.as_ref(), scan_from);
                });
        }
        Ok(pb::ImportExtendedPublicKeyResponse {})
    })
    .await
}

/// `WalletService.ImportVotingAccountFromSeed` (spec 19 §5.6.33 & Q10).
pub(crate) async fn import_voting_account_from_seed(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ImportVotingAccountFromSeedRequest,
) -> Result<pb::ImportVotingAccountFromSeedResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let seed = Zeroizing::new(req.seed);
    let passphrase = Zeroizing::new(req.passphrase);

    if !(16..=64).contains(&seed.len()) {
        return Err(Status::invalid_argument("invalid seed length"));
    }
    if req.scan_from < 0 {
        return Err(Status::invalid_argument(
            "Attempted to scan from a negative block height",
        ));
    }
    if req.scan_from > 0 && req.rescan {
        return Err(Status::invalid_argument(
            "Passed a rescan height without rescan set",
        ));
    }
    if req.discover_from < 0 {
        return Err(Status::invalid_argument(
            "Attempted to discover usage from a negative block height",
        ));
    }
    if req.discover_from > 0 && req.discover_usage {
        return Err(Status::invalid_argument(
            "Passed a discover usage height without discover usage set",
        ));
    }

    let account = run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let backend = if req.discover_usage || req.rescan {
            let n = require_network_backend(&wallet).map_err(|st| {
                Status::unknown(format!(
                    "Unable to retrieve network backend. Error: {}",
                    format_grpc_status(&st)
                ))
            })?;
            Some(n)
        } else {
            None
        };

        let xpriv = wallet
            .voting_xpriv_from_seed(seed.as_slice())
            .map_err(|err| translate_error(&err))?;
        let acct_num = wallet
            .import_voting_account(&rpc_ctx, &xpriv, passphrase.as_slice(), req.name.as_bytes())
            .map_err(|err| translate_error(&err))?;

        if req.discover_usage
            && let Some(ref n) = backend
        {
            let start = wallet.chain_params().genesis_hash;
            #[allow(
                clippy::cast_sign_loss,
                reason = "Spec 19 §5.6.33 reinterprets negative discover_gap_limit as uint32"
            )]
            let gap_limit = if req.discover_gap_limit != 0 {
                req.discover_gap_limit as u32
            } else {
                wallet.gap_limit()
            };
            wallet
                .discover_active_addresses(&rpc_ctx, n.as_ref(), &start, false, gap_limit)
                .map_err(|err| raw_error_to_status(&err))?;
        }
        if req.rescan
            && let Some(n) = backend
        {
            let w_bg = Arc::clone(&wallet);
            let scan_from = req.scan_from;
            let _ = std::thread::Builder::new()
                .name("grpc-import-rescan".to_string())
                .spawn(move || {
                    let _ = w_bg.rescan_from_height(&Ctx::background(), n.as_ref(), scan_from);
                });
        }
        Ok(acct_num)
    })
    .await?;

    Ok(pb::ImportVotingAccountFromSeedResponse { account })
}

/// `WalletService.ImportScript` (spec 19 §5.6.34 & Q10 / Q12).
pub(crate) async fn import_script(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ImportScriptRequest,
) -> Result<pb::ImportScriptResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let _ignored_passphrase = Zeroizing::new(req.passphrase);

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let (st, addrs) = extract_addrs(SCRIPT_VERSION_ASSUMED, &req.script, wallet.chain_params());
        let req_sigs = determine_required_sigs(SCRIPT_VERSION_ASSUMED, &req.script);

        let mut own_addrs: u16 = 0;
        for a in &addrs {
            let have = wallet
                .have_address(a)
                .map_err(|err| translate_error(&err))?;
            if have {
                own_addrs = own_addrs.saturating_add(1);
            }
        }
        let redeemable = st == ScriptType::MultiSig && own_addrs >= req_sigs;
        if !redeemable && req.require_redeemable {
            return Err(Status::failed_precondition(
                "The script is not redeemable by the wallet",
            ));
        }
        if req.scan_from < 0 {
            return Err(Status::invalid_argument(
                "Attempted to scan from a negative block height",
            ));
        }
        if req.scan_from > 0 && req.rescan {
            return Err(Status::invalid_argument(
                "Passed a rescan height without rescan set",
            ));
        }

        let n = require_network_backend(&wallet)?;
        let already_existed = match wallet.import_script(&rpc_ctx, &req.script) {
            Ok(()) => false,
            Err(err) if err.is_kind(Kind::Exist) => true,
            Err(err) => return Err(translate_error(&err)),
        };

        if !already_existed && req.rescan {
            let w_bg = Arc::clone(&wallet);
            let scan_from = req.scan_from;
            let _ = std::thread::Builder::new()
                .name("grpc-import-rescan".to_string())
                .spawn(move || {
                    let _ = w_bg.rescan_from_height(&Ctx::background(), n.as_ref(), scan_from);
                });
        }

        let p2sh =
            new_address_script_hash_v0(&req.script, wallet.chain_params()).map_err(|err| {
                let ae: AnyError =
                    e!(Op::new("stdaddr.NewAddressScriptHashV0"), err.to_string()).into();
                translate_error(&ae)
            })?;
        Ok(pb::ImportScriptResponse {
            p2sh_address: p2sh.to_string(),
            redeemable,
        })
    })
    .await
}

/// `WalletService.FundTransaction` (spec 19 §5.6.35 & Q14).
pub(crate) async fn fund_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::FundTransactionRequest,
) -> Result<pb::FundTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let mut rng = ProcessRandom;
        let detail = match wallet.select_inputs(
            Amount(req.target_amount),
            req.account,
            req.required_confirmations,
            &mut rng,
        ) {
            Ok(d) => d,
            Err(err) if err.is_kind(Kind::InsufficientBalance) => {
                purse_txauthor::InputDetail::default()
            }
            Err(err) => return Err(translate_error(&err)),
        };

        let mut selected_outputs = Vec::with_capacity(detail.inputs.len());
        for (i, tx_in) in detail.inputs.iter().enumerate() {
            let info = wallet
                .output_info(&tx_in.previous_out_point)
                .map_err(|err| translate_error(&err))?;
            let pk_script = detail.scripts.get(i).cloned().unwrap_or_default();
            selected_outputs.push(pb::fund_transaction_response::PreviousOutput {
                transaction_hash: tx_in.previous_out_point.hash.0.to_vec(),
                output_index: tx_in.previous_out_point.index,
                tree: i32::from(tx_in.previous_out_point.tree),
                amount: info.amount.0,
                pk_script,
                receive_time: info.received,
                from_coinbase: info.from_coinbase,
            });
        }

        let change_pk_script = if req.include_change_script && detail.amount.0 > req.target_amount {
            let change_addr = wallet
                .new_change_address(&rpc_ctx, req.account)
                .map_err(|err| translate_error(&err))?;
            change_addr.payment_script().1
        } else {
            Vec::new()
        };

        Ok(pb::FundTransactionResponse {
            selected_outputs,
            total_amount: detail.amount.0,
            change_pk_script,
        })
    })
    .await
}

/// `WalletService.UnspentOutputs` (server-streaming, spec 19 §5.6.36).
pub(crate) async fn unspent_outputs(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::UnspentOutputsRequest,
) -> Result<GuardedStream<pb::UnspentOutputResponse>, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let wallet_sel = Arc::clone(&wallet);
    let detail = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let mut rng = ProcessRandom;
        match wallet_sel.select_inputs(
            Amount(req.target_amount),
            req.account,
            req.required_confirmations,
            &mut rng,
        ) {
            Ok(d) => Ok(d),
            Err(err) if err.is_kind(Kind::InsufficientBalance) => {
                Ok(purse_txauthor::InputDetail::default())
            }
            Err(err) => Err(translate_error(&err)),
        }
    })
    .await?;

    spawn_stream_thread(
        "grpc-unspent",
        &ctx.parent_ctx,
        16,
        move |stream_ctx, sender: StreamSender<pb::UnspentOutputResponse>| {
            let mut amount_sum: i64 = 0;
            for (i, tx_in) in detail.inputs.iter().enumerate() {
                if stream_ctx.is_done() {
                    let _ = sender.send(Err(Status::cancelled("unspentoutputs cancelled")));
                    return;
                }
                let info = match wallet.output_info(&tx_in.previous_out_point) {
                    Ok(info) => info,
                    Err(err) => {
                        let _ = sender.send(Err(translate_error(&err)));
                        return;
                    }
                };
                amount_sum = amount_sum.wrapping_add(info.amount.0);
                let pk_script = detail.scripts.get(i).cloned().unwrap_or_default();
                let msg = pb::UnspentOutputResponse {
                    transaction_hash: tx_in.previous_out_point.hash.0.to_vec(),
                    output_index: tx_in.previous_out_point.index,
                    tree: i32::from(tx_in.previous_out_point.tree),
                    amount: info.amount.0,
                    pk_script,
                    receive_time: info.received,
                    from_coinbase: info.from_coinbase,
                    amount_sum,
                };
                if !sender.send(Ok(msg)) {
                    return;
                }
            }
        },
    )
}

/// `WalletService.ConstructTransaction` (spec 19 §5.6.37 & Q5 / Q15).
pub(crate) async fn construct_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ConstructTransactionRequest,
) -> Result<pb::ConstructTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    if req.non_change_outputs.is_empty() && req.change_destination.is_none() {
        return Err(Status::invalid_argument(
            "non_change_outputs and change_destination may not both be empty or null",
        ));
    }

    let mut outputs = Vec::with_capacity(req.non_change_outputs.len());
    for out in &req.non_change_outputs {
        let (pk_script, version) =
            decode_destination(out.destination.as_ref(), wallet.chain_params())?;
        outputs.push(TxOut {
            value: out.amount,
            version,
            pk_script,
        });
    }

    let algo = match req.output_selection_algorithm {
        0 => OutputSelectionAlgorithm::Default,
        1 => OutputSelectionAlgorithm::All,
        _ => {
            return Err(Status::invalid_argument(
                "unknown output selection algorithm",
            ));
        }
    };

    let fee_rate = if req.fee_per_kb != 0 {
        Amount(i64::from(req.fee_per_kb))
    } else {
        DEFAULT_RELAY_FEE_PER_KB
    };

    let mut static_change = match req.change_destination.as_ref() {
        Some(dest) => {
            // Spec 19 §5.6.37 step 5 & Q5: failure passes through T() (nested status string).
            let (script, version) = decode_destination(Some(dest), wallet.chain_params())
                .map_err(|st| translate_nested_status(&st))?;
            Some(StaticChangeSource::new(script, version))
        }
        None => None,
    };

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let mut rng = ProcessRandom;
        let change_ref: Option<&mut dyn ChangeSource> =
            static_change.as_mut().map(|cs| cs as &mut dyn ChangeSource);

        let mut authored = wallet
            .new_unsigned_transaction(
                &outputs,
                fee_rate,
                req.source_account,
                req.required_confirmations,
                algo,
                change_ref,
                None,
                &mut rng,
            )
            .map_err(|err| translate_error(&err))?;

        if authored.change_index >= 0 {
            let _ = authored.randomize_change_position();
        }
        let total_output_amount = authored
            .tx
            .tx_out
            .iter()
            .fold(0i64, |acc, o| acc.wrapping_add(o.value));

        #[allow(
            clippy::cast_possible_truncation,
            reason = "Spec 19 §5.6.37 proto fields are uint32/int32"
        )]
        Ok(pb::ConstructTransactionResponse {
            unsigned_transaction: authored.tx.serialize(),
            total_previous_output_amount: authored.total_input.0,
            total_output_amount,
            estimated_signed_size: authored.estimated_signed_serialize_size as u32,
            change_index: authored.change_index as i32,
        })
    })
    .await
}

fn parse_additional_scripts(
    scripts: &[pb::sign_transaction_request::AdditionalScript],
) -> Result<PrevScripts, Status> {
    let mut map: PrevScripts = HashMap::with_capacity(scripts.len());
    for sc in scripts {
        if sc.transaction_hash.len() != 32 {
            return Err(format_additional_script_err(
                sc.output_index,
                sc.tree,
                sc.transaction_hash.len(),
            ));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&sc.transaction_hash);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "Spec 19 §5.6.38 truncates tree to int8"
        )]
        let tree = sc.tree as i8;
        map.insert((Hash(arr), sc.output_index, tree), sc.pk_script.clone());
    }
    Ok(map)
}

fn parse_additional_scripts_batch(
    scripts: &[pb::sign_transactions_request::AdditionalScript],
) -> Result<PrevScripts, Status> {
    let mut map: PrevScripts = HashMap::with_capacity(scripts.len());
    for sc in scripts {
        if sc.transaction_hash.len() != 32 {
            return Err(format_additional_script_err(
                sc.output_index,
                sc.tree,
                sc.transaction_hash.len(),
            ));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&sc.transaction_hash);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "Spec 19 §5.6.39 truncates tree to int8"
        )]
        let tree = sc.tree as i8;
        map.insert((Hash(arr), sc.output_index, tree), sc.pk_script.clone());
    }
    Ok(map)
}

/// `WalletService.SignTransaction` (spec 19 §5.6.38).
pub(crate) async fn sign_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SignTransactionRequest,
) -> Result<pb::SignTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let mut tx = decode_msg_tx(&req.serialized_transaction)?;

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let additional_scripts = parse_additional_scripts(&req.additional_scripts)?;
        let no_keys = BTreeMap::new();
        let no_redeem = HashMap::new();
        let (sig_errs, res) = wallet.sign_transaction(
            &mut tx,
            SIG_HASH_ALL,
            &additional_scripts,
            &no_keys,
            &no_redeem,
        );
        res.map_err(|err| translate_error(&err))?;
        let unsigned_input_indexes = sig_errs.into_iter().map(|e| e.input_index).collect();
        Ok(pb::SignTransactionResponse {
            transaction: tx.serialize(),
            unsigned_input_indexes,
        })
    })
    .await
}

/// `WalletService.SignTransactions` (spec 19 §5.6.39).
pub(crate) async fn sign_transactions(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SignTransactionsRequest,
) -> Result<pb::SignTransactionsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let additional_scripts = parse_additional_scripts_batch(&req.additional_scripts)?;
        let no_keys = BTreeMap::new();
        let no_redeem = HashMap::new();

        let mut signed = Vec::with_capacity(req.transactions.len());
        for raw in &req.transactions {
            let mut tx = decode_msg_tx(&raw.serialized_transaction)?;
            let (sig_errs, res) = wallet.sign_transaction(
                &mut tx,
                SIG_HASH_ALL,
                &additional_scripts,
                &no_keys,
                &no_redeem,
            );
            res.map_err(|err| translate_error(&err))?;
            signed.push(pb::sign_transactions_response::SignedTransaction {
                transaction: tx.serialize(),
                unsigned_input_indexes: sig_errs.into_iter().map(|e| e.input_index).collect(),
            });
        }
        Ok(pb::SignTransactionsResponse {
            transactions: signed,
        })
    })
    .await
}

/// `WalletService.CreateSignature` (spec 19 §5.6.40 & Q16).
pub(crate) async fn create_signature(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::CreateSignatureRequest,
) -> Result<pb::CreateSignatureResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let tx = decode_msg_tx(&req.serialized_transaction)?;
    if usize::try_from(req.input_index).unwrap_or(usize::MAX) >= tx.tx_in.len() {
        return Err(Status::invalid_argument(format!(
            "transaction input {} does not exist",
            req.input_index
        )));
    }

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let addr = decode_grpc_address(&req.address, wallet.chain_params())?;
        // Spec 19 §5.6.40 & Q16: truncate enum value to u8 unchecked.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "Spec 19 Q16 truncates hash_type to byte"
        )]
        let hash_type = SigHashType(req.hash_type as u8);
        let (signature, public_key) = wallet
            .create_signature(
                &tx,
                req.input_index,
                &addr,
                hash_type,
                &req.previous_pk_script,
            )
            .map_err(|err| translate_error(&err))?;
        Ok(pb::CreateSignatureResponse {
            signature,
            public_key,
        })
    })
    .await
}

/// `WalletService.PublishTransaction` (spec 19 §5.6.41).
pub(crate) async fn publish_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::PublishTransactionRequest,
) -> Result<pb::PublishTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let n = require_network_backend(&wallet)?;
    let tx = decode_msg_tx(&req.signed_transaction)?;

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        if !wallet.allows_high_fees() {
            let high = tx_pays_high_fees(&tx).map_err(|err| {
                let ae: AnyError = err.into();
                translate_error(&ae)
            })?;
            if high {
                let ae: AnyError = e!(Kind::Policy, "high fees").into();
                return Err(translate_error(&ae));
            }
        }
        let tx_hash = wallet
            .publish_transaction(&rpc_ctx, &tx, n.as_ref())
            .map_err(|err| translate_error(&err))?;
        Ok(pb::PublishTransactionResponse {
            transaction_hash: tx_hash.0.to_vec(),
        })
    })
    .await
}

/// `WalletService.PublishUnminedTransactions` (spec 19 §5.6.42).
pub(crate) async fn publish_unmined_transactions(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::PublishUnminedTransactionsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let n = require_network_backend(&wallet)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        wallet
            .publish_unmined_transactions(&rpc_ctx, n.as_ref())
            .map_err(|err| translate_error(&err))?;
        Ok(pb::PublishUnminedTransactionsResponse {})
    })
    .await
}

/// `WalletService.PurchaseTickets` (spec 19 §5.6.43, RAW backend & purchase errors).
pub(crate) async fn purchase_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::PurchaseTicketsRequest,
) -> Result<pb::PurchaseTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        // Step 1: NetworkBackend (RAW -> Unknown).
        let n = wallet
            .network_backend()
            .map_err(|err| raw_error_to_status(&err))?;

        // Step 2: Optional VSP client.
        let vsp_client = if !req.vsp_host.is_empty() || !req.vsp_pubkey.is_empty() {
            let vcfg = VspClientConfig {
                url: req.vsp_host,
                pub_key: req.vsp_pubkey,
                policy: VspPolicy {
                    max_fee: wallet.vsp_max_fee(),
                    fee_acct: req.account,
                    change_acct: req.change_account,
                },
            };
            let client = wallet.vsp(vcfg).map_err(|err| {
                Status::invalid_argument(format!(
                    "VSP client failed to start. Error: {}",
                    err.render(":: ")
                ))
            })?;
            Some(client)
        } else {
            None
        };

        // Step 3: num_tickets > 0.
        if req.num_tickets == 0 {
            return Err(Status::invalid_argument(
                "Zero or negative number of tickets given",
            ));
        }

        // Step 4: tx_fee >= 0 (otherwise unused per Spec 19 Q13).
        if req.tx_fee < 0 {
            return Err(Status::invalid_argument("Negative fees per KB given"));
        }

        // Step 5: mixing validation.
        let (mixed_account, mixed_account_branch, mixed_split_account) = if req.enable_mixing {
            wallet.account_name(req.mixed_account).map_err(|err| {
                Status::invalid_argument(format!(
                    "Mixing requested, but error on mixed account: {}",
                    err.render(":: ")
                ))
            })?;
            if req.mixed_account_branch > 1 {
                return Err(Status::invalid_argument(
                    "MixedAccountBranch should be 0 or 1.",
                ));
            }
            wallet
                .account_name(req.mixed_split_account)
                .map_err(|err| {
                    Status::invalid_argument(format!(
                        "Mixing requested, but error on mixedSplitAccount: {}",
                        err.render(":: ")
                    ))
                })?;
            wallet.account_name(req.change_account).map_err(|err| {
                Status::invalid_argument(format!(
                    "Mixing requested, but error on changeAccount: {}",
                    err.render(":: ")
                ))
            })?;
            (
                req.mixed_account,
                req.mixed_account_branch,
                req.mixed_split_account,
            )
        } else {
            (0, 0, 0)
        };

        // Step 6: build wallet PurchaseTicketsRequest.
        let voting_account = if req.use_voting_account {
            req.voting_account
        } else if req.enable_mixing {
            req.mixed_account
        } else {
            req.account
        };

        #[allow(
            clippy::cast_possible_wrap,
            reason = "Spec 19 §5.6.43 casts required_confirmations/expiry to int32"
        )]
        let mut wreq = PurchaseTicketsRequest {
            count: i64::from(req.num_tickets),
            source_account: req.account,
            voting_account,
            change_account: req.change_account,
            min_conf: req.required_confirmations as i32,
            expiry: req.expiry as i32,
            dont_sign_tx: req.dont_sign_tx,
            mixing: req.enable_mixing,
            mixed_account,
            mixed_account_branch,
            mixed_split_account,
            vsp_client,
            extra_split_output: None,
        };

        // Step 7: P-UNLOCK when signing (zero passphrase even on dont_sign_tx).
        let _guard = if req.dont_sign_tx {
            let _zero = Zeroizing::new(req.passphrase);
            None
        } else {
            Some(TempUnlockGuard::acquire(&wallet, req.passphrase)?)
        };

        // Step 8: PurchaseTickets (RAW -> Unknown).
        let resp = wallet
            .purchase_tickets(&rpc_ctx, n.as_ref(), &mut wreq)
            .map_err(|err| raw_error_to_status(&err))?;

        let ticket_hashes = resp
            .ticket_hashes
            .into_iter()
            .map(|h| h.0.to_vec())
            .collect();
        let tickets = resp.tickets.iter().map(MsgTx::serialize).collect();
        let split_tx = resp
            .split_tx
            .as_ref()
            .map(MsgTx::serialize)
            .unwrap_or_default();

        Ok(pb::PurchaseTicketsResponse {
            ticket_hashes,
            tickets,
            split_tx,
        })
    })
    .await
}

/// `WalletService.LoadActiveDataFilters` (spec 19 §5.6.44).
pub(crate) async fn load_active_data_filters(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::LoadActiveDataFiltersResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let n = require_network_backend(&wallet)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        wallet
            .load_active_data_filters(&rpc_ctx, n.as_ref(), false)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::LoadActiveDataFiltersResponse {})
    })
    .await
}

fn sign_one_message(
    wallet: &purse_wallet::Wallet,
    address: &str,
    message: &str,
) -> Result<Vec<u8>, Status> {
    let addr = decode_grpc_address(address, wallet.chain_params())?;
    check_secp256k1_sign_addr(&addr)?;
    wallet
        .sign_message(message, &addr)
        .map_err(|err| translate_error(&err))
}

/// `WalletService.SignMessage` (spec 19 §5.6.45).
pub(crate) async fn sign_message(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SignMessageRequest,
) -> Result<pb::SignMessageResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let signature = if req.passphrase.is_empty() {
        // Pure local read-only lookup + constant-time signing (no KDF or
        // network I/O): run inline to avoid a cross-thread spawn_blocking hop.
        sign_one_message(&wallet, &req.address, &req.message)?
    } else {
        run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
            let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
            sign_one_message(&wallet, &req.address, &req.message)
        })
        .await?
    };
    Ok(pb::SignMessageResponse { signature })
}

/// `WalletService.SignMessages` (spec 19 §5.6.46 & Q5).
pub(crate) async fn sign_messages(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SignMessagesRequest,
) -> Result<pb::SignMessagesResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let mut replies = Vec::with_capacity(req.messages.len());
        for m in &req.messages {
            match sign_one_message(&wallet, &m.address, &m.message) {
                Ok(signature) => replies.push(pb::sign_messages_response::SignReply {
                    signature,
                    error: String::new(),
                }),
                Err(st) => replies.push(pb::sign_messages_response::SignReply {
                    signature: Vec::new(),
                    error: format_grpc_status(&st),
                }),
            }
        }
        Ok(pb::SignMessagesResponse { replies })
    })
    .await
}

/// `WalletService.SweepAccount` (spec 19 §5.6.49 & Q5 / Q15).
pub(crate) async fn sweep_account(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SweepAccountRequest,
) -> Result<pb::SweepAccountResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let mut fee_rate = wallet.relay_fee();
        if req.fee_per_kb < 0.0 {
            return Err(Status::invalid_argument(
                "fee per kb argument cannot be negative",
            ));
        }
        if req.fee_per_kb > 0.0 {
            fee_rate = new_amount(req.fee_per_kb)
                .map_err(|_| Status::invalid_argument("invalid coin amount"))?;
        }
        let account = wallet
            .account_number(req.source_account.as_bytes())
            .map_err(|err| translate_error(&err))?;

        // Spec 19 §5.6.49 step 5 & Q5: invalid address passes through T() (nested status).
        let addr = decode_grpc_address(&req.destination_address, wallet.chain_params())
            .map_err(|st| translate_nested_status(&st))?;
        let (ver, pk_script) = addr.payment_script();
        let mut cs = StaticChangeSource::new(pk_script, ver);
        let mut rng = ProcessRandom;

        #[allow(
            clippy::cast_possible_wrap,
            reason = "Spec 19 §5.6.49 casts required_confirmations to int32"
        )]
        let authored = wallet
            .new_unsigned_transaction(
                &[],
                fee_rate,
                account,
                req.required_confirmations as i32,
                OutputSelectionAlgorithm::All,
                Some(&mut cs as &mut dyn ChangeSource),
                None,
                &mut rng,
            )
            .map_err(|err| translate_error(&err))?;

        let total_output_amount = authored
            .tx
            .tx_out
            .iter()
            .fold(0i64, |acc, o| acc.wrapping_add(o.value));

        #[allow(
            clippy::cast_possible_truncation,
            reason = "Spec 19 §5.6.49 estimated_signed_size is uint32"
        )]
        Ok(pb::SweepAccountResponse {
            unsigned_transaction: authored.tx.serialize(),
            total_previous_output_amount: authored.total_input.0,
            total_output_amount,
            estimated_signed_size: authored.estimated_signed_serialize_size as u32,
        })
    })
    .await
}

/// `WalletService.AbandonTransaction` (spec 19 §5.6.50).
pub(crate) async fn abandon_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::AbandonTransactionRequest,
) -> Result<pb::AbandonTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let hash = decode_hash(&req.transaction_hash, "invalid transaction hash")?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet
            .abandon_transaction(&hash)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::AbandonTransactionResponse {})
    })
    .await
}

/// `WalletService.SignHashes` (spec 19 §5.6.51).
pub(crate) async fn sign_hashes(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SignHashesRequest,
) -> Result<pb::SignHashesResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let addr = decode_grpc_address(&req.address, wallet.chain_params())?;
        check_secp256k1_sign_addr(&addr)?;
        let (signatures, public_key) = wallet
            .sign_hashes(&req.hashes, &addr)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::SignHashesResponse {
            signatures,
            public_key,
        })
    })
    .await
}

/// `WalletService.SetAccountPassphrase` (spec 19 §5.6.53 & Q26).
pub(crate) async fn set_account_passphrase(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SetAccountPassphraseRequest,
) -> Result<pb::SetAccountPassphraseResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let acct_pass = Zeroizing::new(req.account_passphrase);
    let new_pass = Zeroizing::new(req.new_account_passphrase);

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        if let Err(err) = wallet.account_name(req.account_number) {
            if err.is_kind(Kind::NotExist) {
                return Err(Status::not_found("account not found"));
            }
            return Err(raw_error_to_status(&err));
        }
        let has_pass = wallet
            .account_has_passphrase(req.account_number)
            .map_err(|err| raw_error_to_status(&err))?;

        let mut unlock_acct_guard = false;
        let _wallet_guard = if has_pass && !acct_pass.is_empty() {
            wallet
                .unlock_account(req.account_number, acct_pass.as_slice())
                .map_err(|err| translate_error(&err))?;
            unlock_acct_guard = true;
            None
        } else if !req.wallet_passphrase.is_empty() {
            Some(TempUnlockGuard::acquire(&wallet, req.wallet_passphrase)?)
        } else {
            None
        };

        let res = wallet
            .set_account_passphrase(req.account_number, new_pass.as_slice())
            .map_err(|err| translate_error(&err));
        if unlock_acct_guard {
            // Spec 19 §5.6.53 & Q26: deferred LockAccount discards error.
            let _ = wallet.lock_account(req.account_number);
        }
        res?;
        Ok(pb::SetAccountPassphraseResponse {})
    })
    .await
}

/// `WalletService.UnlockAccount` (spec 19 §5.6.54).
pub(crate) async fn unlock_account(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::UnlockAccountRequest,
) -> Result<pb::UnlockAccountResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let pass = Zeroizing::new(req.passphrase);
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        if let Err(err) = wallet.account_name(req.account_number) {
            if err.is_kind(Kind::NotExist) {
                return Err(Status::not_found("account not found"));
            }
            return Err(raw_error_to_status(&err));
        }
        wallet
            .unlock_account(req.account_number, pass.as_slice())
            .map_err(|err| translate_error(&err))?;
        Ok(pb::UnlockAccountResponse {})
    })
    .await
}

/// `WalletService.LockAccount` (spec 19 §5.6.55).
pub(crate) async fn lock_account(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::LockAccountRequest,
) -> Result<pb::LockAccountResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        if let Err(err) = wallet.account_name(req.account_number) {
            if err.is_kind(Kind::NotExist) {
                return Err(Status::not_found("account not found"));
            }
            return Err(translate_error(&err));
        }
        wallet
            .lock_account(req.account_number)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::LockAccountResponse {})
    })
    .await
}

/// `WalletService.UnlockWallet` (spec 19 §5.6.56).
pub(crate) async fn unlock_wallet(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::UnlockWalletRequest,
) -> Result<pb::UnlockWalletResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let pass = Zeroizing::new(req.passphrase);
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet
            .unlock(pass.as_slice(), None)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::UnlockWalletResponse {})
    })
    .await
}

/// `WalletService.LockWallet` (spec 19 §5.6.57).
pub(crate) async fn lock_wallet(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::LockWalletResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet.lock();
        Ok(pb::LockWalletResponse {})
    })
    .await
}

/// `WalletService.SyncVSPFailedTickets` (spec 19 §5.6.59 & Q27).
pub(crate) async fn sync_vsp_failed_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SyncVspTicketsRequest,
) -> Result<pb::SyncVspTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let hashes = wallet
            .get_vsp_tickets_by_fee_status(2)
            .map_err(|err| raw_error_to_status(&err))?;
        let vcfg = VspClientConfig {
            url: req.vsp_host,
            pub_key: req.vsp_pubkey,
            policy: VspPolicy {
                max_fee: wallet.vsp_max_fee(),
                fee_acct: req.account,
                change_acct: req.change_account,
            },
        };
        let vsp_client = wallet.vsp(vcfg).map_err(|err| {
            Status::invalid_argument(format!(
                "VSP client failed to start. Error: {}",
                err.render(":: ")
            ))
        })?;
        for h in hashes {
            if let Ok(ticket) = wallet.new_vsp_ticket(h) {
                let _ = vsp_client.process(&rpc_ctx, ticket, None);
            }
        }
        Ok(pb::SyncVspTicketsResponse {})
    })
    .await
}

/// `WalletService.GetVSPTicketsByFeeStatus` (spec 19 §5.6.60, RAW error;
/// deterministic sorted hashes per Phase 12 OQ6 (a) / ADR-0012 Rule 3(a)).
pub(crate) async fn get_vsp_tickets_by_fee_status(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetVspTicketsByFeeStatusRequest,
) -> Result<pb::GetVspTicketsByFeeStatusResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    if !(0..=3).contains(&req.fee_status) {
        return Err(Status::invalid_argument(format!(
            "fee status={}",
            req.fee_status
        )));
    }
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let mut hashes = wallet
            .get_vsp_tickets_by_fee_status(i64::from(req.fee_status))
            .map_err(|err| raw_error_to_status(&err))?;
        hashes.sort_by_key(|a| a.0);
        Ok(pb::GetVspTicketsByFeeStatusResponse {
            tickets_hashes: hashes.into_iter().map(|h| h.0.to_vec()).collect(),
        })
    })
    .await
}

/// `WalletService.ProcessManagedTickets` (spec 19 §5.6.61).
pub(crate) async fn process_managed_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ProcessManagedTicketsRequest,
) -> Result<pb::ProcessManagedTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let vcfg = VspClientConfig {
            url: req.vsp_host,
            pub_key: req.vsp_pubkey,
            policy: VspPolicy {
                max_fee: wallet.vsp_max_fee(),
                fee_acct: req.fee_account,
                change_acct: req.change_account,
            },
        };
        let vsp_client = wallet.vsp(vcfg).map_err(|err| {
            Status::invalid_argument(format!(
                "VSP client failed to start. Error: {}",
                err.render(":: ")
            ))
        })?;
        let tickets = wallet.processed_tickets().map_err(|err| {
            Status::unknown(format!(
                "ProcessedTickets failed. Error: {}",
                err.render(":: ")
            ))
        })?;
        vsp_client
            .process_managed_tickets(&rpc_ctx, tickets)
            .map_err(|err| {
                Status::unknown(format!(
                    "ProcessManagedTickets failed. Error: {}",
                    err.render(":: ")
                ))
            })?;
        Ok(pb::ProcessManagedTicketsResponse {})
    })
    .await
}

/// `WalletService.ProcessUnmanagedTickets` (spec 19 §5.6.62).
pub(crate) async fn process_unmanaged_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ProcessUnmanagedTicketsRequest,
) -> Result<pb::ProcessUnmanagedTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let vcfg = VspClientConfig {
            url: req.vsp_host,
            pub_key: req.vsp_pubkey,
            policy: VspPolicy {
                max_fee: wallet.vsp_max_fee(),
                fee_acct: req.fee_account,
                change_acct: req.change_account,
            },
        };
        let vsp_client = wallet.vsp(vcfg).map_err(|err| {
            Status::invalid_argument(format!(
                "VSP client failed to start. Error: {}",
                err.render(":: ")
            ))
        })?;
        let tickets = wallet.unprocessed_tickets().map_err(|err| {
            Status::unknown(format!(
                "failed to retrieve unmanaged tickets. Error: {}",
                err.render(":: ")
            ))
        })?;
        vsp_client.process_unprocessed_tickets(&rpc_ctx, tickets);
        Ok(pb::ProcessUnmanagedTicketsResponse {})
    })
    .await
}

/// `WalletService.SetVspdVoteChoices` (spec 19 §5.6.63 & Q27).
pub(crate) async fn set_vspd_vote_choices(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SetVspdVoteChoicesRequest,
) -> Result<pb::SetVspdVoteChoicesResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let target_host = req.vsp_host.clone();
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let vcfg = VspClientConfig {
            url: req.vsp_host,
            pub_key: req.vsp_pubkey,
            policy: VspPolicy {
                max_fee: wallet.vsp_max_fee(),
                fee_acct: req.fee_account,
                change_acct: req.change_account,
            },
        };
        let vsp_client = wallet.vsp(vcfg).map_err(|err| {
            Status::invalid_argument(format!(
                "VSP client failed to start. Error: {}",
                err.render(":: ")
            ))
        })?;

        let mut treasury_choices = BTreeMap::new();
        for p in wallet.treasury_key_policies() {
            let pol = match p.policy {
                TREASURY_VOTE_YES => "yes",
                TREASURY_VOTE_NO => "no",
                _ => "abstain",
            };
            treasury_choices.insert(encode_hex_lower(&p.pi_key), pol.to_string());
        }

        let mut tspend_choices = BTreeMap::new();
        for tx in wallet.get_all_tspends() {
            let hash = tx.tx_hash();
            let pol = match wallet.tspend_policy(&hash, None) {
                TREASURY_VOTE_YES => "yes",
                TREASURY_VOTE_NO => "no",
                _ => "",
            };
            tspend_choices.insert(hash.to_string(), pol.to_string());
        }

        wallet
            .for_unspent_unexpired_tickets(|hash| {
                let (choices, _) = wallet.agenda_choices(Some(hash))?;
                let host = wallet.vsp_host_for_ticket(hash)?;
                if host == target_host {
                    let ticket = wallet.new_vsp_ticket(*hash)?;
                    vsp_client.set_vote_choice(
                        &rpc_ctx,
                        &ticket,
                        &choices,
                        &tspend_choices,
                        &treasury_choices,
                    )?;
                }
                Ok(())
            })
            .map_err(|err| {
                Status::unknown(format!(
                    "ForUnspentUnexpiredTickets failed. Error: {}",
                    err.render(":: ")
                ))
            })?;

        Ok(pb::SetVspdVoteChoicesResponse {})
    })
    .await
}

/// `WalletService.GetTrackedVSPTickets` (spec 19 §5.6.64; deterministic host
/// and ticket ordering per Phase 12 OQ6 (a) / ADR-0012 Rule 3(a)).
pub(crate) async fn get_tracked_vsp_tickets(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::GetTrackedVspTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let vsps = wallet
            .all_vsps()
            .into_iter()
            .map(|(host, client)| pb::get_tracked_vsp_tickets_response::Vsp {
                host,
                tickets: marshal_vsp_tracked_tickets(client.tracked_tickets()),
            })
            .collect();
        Ok(pb::GetTrackedVspTicketsResponse { vsps })
    })
    .await
}

/// `WalletService.DiscoverUsage` (spec 19 §5.6.65 & Q5).
pub(crate) async fn discover_usage(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::DiscoverUsageRequest,
) -> Result<pb::DiscoverUsageResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let n = require_network_backend(&wallet).map_err(|st| {
            Status::unknown(format!(
                "Unable to retrieve network backend. Error: {}",
                format_grpc_status(&st)
            ))
        })?;
        let start = if req.starting_block_hash.is_empty() {
            wallet.chain_params().genesis_hash
        } else {
            decode_hash(&req.starting_block_hash, "").map_err(|st| {
                Status::unknown(format!(
                    "Invalid starting block hash provided. Error: {}",
                    st.message()
                ))
            })?
        };
        let gap_limit = if req.gap_limit != 0 {
            req.gap_limit
        } else {
            wallet.gap_limit()
        };
        wallet
            .discover_active_addresses(
                &rpc_ctx,
                n.as_ref(),
                &start,
                req.discover_accounts,
                gap_limit,
            )
            .map_err(|err| raw_error_to_status(&err))?;
        Ok(pb::DiscoverUsageResponse {})
    })
    .await
}
