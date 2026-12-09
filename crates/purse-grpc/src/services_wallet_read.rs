// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Read and query RPC handlers for `walletrpc.WalletService` (spec 19
//! §5.6.1–§5.6.22, §5.6.47, §5.6.48, §5.6.52, §5.6.58).

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{Address, new_address_pub_key_ecdsa_secp256k1_v0_raw};
use dcroxide_txscript::stdscript::{ScriptType, determine_required_sigs, extract_addrs};
use dcroxide_wire::{BlockHeader, Cursor, OutPoint};
use purse_errors::{AnyError, Kind, Op, e};
use purse_wallet::BlockIdentifier;
use purse_walletrpc as pb;
use serde::Deserialize;
use tonic::Status;

use crate::bridge::{
    GuardedStream, STREAM_BRIDGE_CAPACITY, StreamSender, run_blocking, spawn_stream_thread,
};
use crate::errors::{
    decode_block_range, decode_grpc_address, decode_hash, decode_hashes, raw_error_to_status,
    translate_error,
};
use crate::services_aux::sc_proto_validate;
use crate::services_wallet_helpers::{
    BLOCK_VALID_FLAG, marshal_block, marshal_get_ticket_block_details, marshal_ticket_details,
    marshal_transaction_details, marshal_transaction_details_slice,
};
use crate::state::{GrpcServiceContext, TempUnlockGuard};

const WALLET_SVC: &str = "walletrpc.WalletService";

/// `WalletService.Ping` (spec 19 §5.6.1).
pub(crate) async fn ping(ctx: &Arc<GrpcServiceContext>) -> Result<pb::PingResponse, Status> {
    let _ = ctx.require_wallet(WALLET_SVC)?;
    Ok(pb::PingResponse {})
}

/// `WalletService.Network` (spec 19 §5.6.2).
pub(crate) async fn network(ctx: &Arc<GrpcServiceContext>) -> Result<pb::NetworkResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    Ok(pb::NetworkResponse {
        active_network: wallet.chain_params().net.0,
    })
}

/// `WalletService.CoinType` (spec 19 §5.6.3).
pub(crate) async fn coin_type(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::CoinTypeResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let coin_type = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet.coin_type().map_err(|err| translate_error(&err))
    })
    .await?;
    Ok(pb::CoinTypeResponse { coin_type })
}

/// `WalletService.AccountNumber` (spec 19 §5.6.4).
pub(crate) async fn account_number(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::AccountNumberRequest,
) -> Result<pb::AccountNumberResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let account_number = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet
            .account_number(req.account_name.as_bytes())
            .map_err(|err| translate_error(&err))
    })
    .await?;
    Ok(pb::AccountNumberResponse { account_number })
}

/// `WalletService.Accounts` (spec 19 §5.6.5).
pub(crate) async fn accounts(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::AccountsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let res = wallet.accounts().map_err(|err| translate_error(&err))?;
        let accounts = res
            .accounts
            .into_iter()
            .map(|a| {
                let props = a.properties;
                pb::accounts_response::Account {
                    account_number: props.account_number,
                    account_name: String::from_utf8_lossy(&props.account_name).into_owned(),
                    total_balance: a.total_balance.0,
                    // Spec 19 §5.6.5: uint32 wraparound (`0xFFFF_FFFF + 1 == 0`).
                    external_key_count: props.last_returned_external_index.wrapping_add(1),
                    internal_key_count: props.last_returned_internal_index.wrapping_add(1),
                    imported_key_count: props.imported_key_count,
                    account_encrypted: props.account_encrypted,
                    account_unlocked: props.account_unlocked,
                }
            })
            .collect();
        Ok(pb::AccountsResponse {
            accounts,
            current_block_hash: res.current_block_hash.0.to_vec(),
            current_block_height: res.current_block_height,
        })
    })
    .await
}

/// `WalletService.Address` (spec 19 §5.6.6).
pub(crate) async fn address(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::AddressRequest,
) -> Result<pb::AddressResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let branch = match req.kind {
        0 => 0u32,
        1 => 1u32,
        other => return Err(Status::invalid_argument(format!("kind={other}"))),
    };
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let xaddr = wallet
            .address_at_idx(req.account, branch, req.index)
            .map_err(|err| translate_error(&err))?;
        let addr_str = xaddr.address().to_string();
        let pk_addr =
            new_address_pub_key_ecdsa_secp256k1_v0_raw(xaddr.pub_key(), wallet.chain_params())
                .map_err(|err| {
                    let ae: AnyError =
                        e!(Op::new("stdaddr.NewAddressPubKey"), err.to_string()).into();
                    translate_error(&ae)
                })?;
        Ok(pb::AddressResponse {
            address: addr_str,
            public_key: pk_addr.to_string(),
        })
    })
    .await
}

/// `WalletService.Balance` (spec 19 §5.6.7).
pub(crate) async fn balance(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::BalanceRequest,
) -> Result<pb::BalanceResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let b = wallet
            .account_balance(req.account_number, req.required_confirmations)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::BalanceResponse {
            total: b.total.0,
            spendable: b.spendable.0,
            immature_reward: b.immature_coinbase_rewards.0,
            immature_stake_generation: b.immature_stake_generation.0,
            locked_by_tickets: b.locked_by_tickets.0,
            voting_authority: b.voting_authority.0,
            unconfirmed: b.unconfirmed.0,
        })
    })
    .await
}

/// `WalletService.GetAccountExtendedPubKey` (spec 19 §5.6.8, RAW error).
pub(crate) async fn get_account_extended_pub_key(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetAccountExtendedPubKeyRequest,
) -> Result<pb::GetAccountExtendedPubKeyResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let xpub = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let key = wallet
            .account_xpub(req.account_number)
            .map_err(|err| raw_error_to_status(&err))?;
        Ok(key.string().as_str().to_string())
    })
    .await?;
    Ok(pb::GetAccountExtendedPubKeyResponse {
        acc_extended_pub_key: xpub,
    })
}

/// `WalletService.GetAccountExtendedPrivKey` (spec 19 §5.6.9).
pub(crate) async fn get_account_extended_priv_key(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetAccountExtendedPrivKeyRequest,
) -> Result<pb::GetAccountExtendedPrivKeyResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let xpriv = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let _guard = TempUnlockGuard::acquire(&wallet, req.passphrase)?;
        let key = wallet
            .account_xpriv(req.account_number)
            .map_err(|err| translate_error(&err))?;
        Ok(key.string().as_str().to_string())
    })
    .await?;
    Ok(pb::GetAccountExtendedPrivKeyResponse {
        acc_extended_priv_key: xpriv,
    })
}

/// `WalletService.GetTransaction` (spec 19 §5.6.10).
pub(crate) async fn get_transaction(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetTransactionRequest,
) -> Result<pb::GetTransactionResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    if req.transaction_hash.len() != 32 {
        return Err(Status::invalid_argument(
            "transaction_hash has invalid length",
        ));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&req.transaction_hash);
    let tx_hash = Hash(arr);

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let (summary, confs, block_hash) = wallet
            .transaction_summary(&tx_hash)
            .map_err(|err| translate_error(&err))?;
        Ok(pb::GetTransactionResponse {
            transaction: Some(marshal_transaction_details(&summary)),
            confirmations: confs,
            block_hash: if confs > 0 {
                block_hash.map(|h| h.0.to_vec()).unwrap_or_default()
            } else {
                Vec::new()
            },
        })
    })
    .await
}

/// `WalletService.GetTransactions` (server-streaming, spec 19 §5.6.11).
pub(crate) async fn get_transactions(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetTransactionsRequest,
) -> Result<GuardedStream<pb::GetTransactionsResponse>, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let (start_block, end_block) = decode_block_range(
        &req.starting_block_hash,
        req.starting_block_height,
        &req.ending_block_hash,
        req.ending_block_height,
    )?;

    if req.minimum_recent_transactions != 0 {
        if end_block.is_some() {
            return Err(Status::invalid_argument(
                "ending block and minimum number of recent transactions may not be specified simultaneously",
            ));
        }
        if req.minimum_recent_transactions < 0 {
            return Err(Status::invalid_argument(
                "minimum number of recent transactions may not be negative",
            ));
        }
    }
    if req.target_transaction_count < 0 {
        return Err(Status::invalid_argument(
            "maximum transaction count may not be negative",
        ));
    }
    let target_count = req.target_transaction_count;

    spawn_stream_thread(
        "grpc-get-txs",
        &ctx.parent_ctx,
        STREAM_BRIDGE_CAPACITY,
        move |stream_ctx, sender: StreamSender<pb::GetTransactionsResponse>| {
            let mut tx_count: usize = 0;
            let res = wallet.get_transactions(start_block, end_block, |block| {
                let msg = if block.header.is_some() {
                    pb::GetTransactionsResponse {
                        mined_transactions: Some(marshal_block(&block)),
                        unmined_transactions: Vec::new(),
                    }
                } else {
                    pb::GetTransactionsResponse {
                        mined_transactions: None,
                        unmined_transactions: marshal_transaction_details_slice(
                            &block.transactions,
                        ),
                    }
                };
                tx_count = tx_count.saturating_add(block.transactions.len());
                if let Some(err) = stream_ctx.err() {
                    return Err(err);
                }
                if !sender.send(Ok(msg)) {
                    return Err((*purse_ctx::CANCELED).clone());
                }
                if target_count > 0 && usize::try_from(target_count).is_ok_and(|t| tx_count >= t) {
                    return Ok(true);
                }
                Ok(false)
            });
            if let Err(err) = res {
                let _ = sender.send(Err(translate_error(&err)));
            }
        },
    )
}

/// `WalletService.GetTicket` (spec 19 §5.6.12).
pub(crate) async fn get_ticket(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetTicketRequest,
) -> Result<pb::GetTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let ticket_hash = decode_hash(&req.ticket_hash, "")?;
    let is_rpc = ctx.active_rpc_syncer().is_some();

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let (summary, header) = if is_rpc {
            wallet.get_ticket_info_precise(&ticket_hash)
        } else {
            wallet.get_ticket_info(&ticket_hash)
        }
        .map_err(|err| translate_error(&err))?;

        let vsp_host = match wallet.vsp_host_for_ticket(&ticket_hash) {
            Ok(host) => host,
            Err(err) if err.is_kind(Kind::NotExist) => String::new(),
            Err(err) => return Err(raw_error_to_status(&err)),
        };

        Ok(pb::GetTicketsResponse {
            ticket: Some(marshal_ticket_details(&summary)),
            block: marshal_get_ticket_block_details(header.as_ref()),
            vsp_host,
        })
    })
    .await
}

/// `WalletService.GetTickets` (server-streaming, spec 19 §5.6.13).
pub(crate) async fn get_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetTicketsRequest,
) -> Result<GuardedStream<pb::GetTicketsResponse>, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let (start_block, end_block) = decode_block_range(
        &req.starting_block_hash,
        req.starting_block_height,
        &req.ending_block_hash,
        req.ending_block_height,
    )?;
    if req.target_ticket_count < 0 {
        return Err(Status::invalid_argument(
            "target ticket count may not be negative",
        ));
    }
    let target_count = req.target_ticket_count;
    let is_rpc = ctx.active_rpc_syncer().is_some();

    spawn_stream_thread(
        "grpc-get-tickets",
        &ctx.parent_ctx,
        STREAM_BRIDGE_CAPACITY,
        move |stream_ctx, sender: StreamSender<pb::GetTicketsResponse>| {
            let mut ticket_count: usize = 0;
            let mut range_fn = |tickets: Vec<purse_wallet::TicketSummary>,
                                header: Option<BlockHeader>|
             -> Result<bool, AnyError> {
                let block = marshal_get_ticket_block_details(header.as_ref());
                let batch_len = tickets.len();
                for t in &tickets {
                    let vsp_host = match wallet.vsp_host_for_ticket(&t.ticket.hash) {
                        Ok(host) => host,
                        Err(err) if err.is_kind(Kind::NotExist) => String::new(),
                        Err(err) => return Err(err),
                    };
                    let msg = pb::GetTicketsResponse {
                        ticket: Some(marshal_ticket_details(t)),
                        block: block.clone(),
                        vsp_host,
                    };
                    if !sender.send(Ok(msg)) {
                        return Err((*purse_ctx::CANCELED).clone());
                    }
                }
                ticket_count = ticket_count.saturating_add(batch_len);
                if let Some(err) = stream_ctx.err() {
                    return Err(err);
                }
                Ok(target_count > 0
                    && usize::try_from(target_count).is_ok_and(|t| ticket_count >= t))
            };

            let res = if is_rpc {
                wallet.get_tickets_precise(start_block, end_block, &mut range_fn)
            } else {
                wallet.get_tickets(start_block, end_block, &mut range_fn)
            };
            if let Err(err) = res {
                let _ = sender.send(Err(translate_error(&err)));
            }
        },
    )
}

/// `WalletService.TicketPrice` (spec 19 §5.6.14).
pub(crate) async fn ticket_price(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::TicketPriceResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let sdiff = wallet
            .next_stake_difficulty()
            .map_err(|err| translate_error(&err))?;
        let (_, height) = wallet.main_chain_tip();
        Ok(pb::TicketPriceResponse {
            ticket_price: sdiff.0,
            height,
        })
    })
    .await
}

/// `WalletService.StakeInfo` (spec 19 §5.6.15).
pub(crate) async fn stake_info(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::StakeInfoResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let rpc_syncer = ctx.active_rpc_syncer();
    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        let info = if let Some(syncer) = rpc_syncer {
            wallet.stake_info_precise(&rpc_ctx, syncer.as_ref())
        } else {
            wallet.stake_info()
        }
        .map_err(|err| translate_error(&err))?;

        Ok(pb::StakeInfoResponse {
            pool_size: info.pool_size,
            all_mempool_tix: info.all_mempool_tix,
            own_mempool_tix: info.own_mempool_tix,
            immature: info.immature,
            live: info.live,
            voted: info.voted,
            missed: info.missed,
            revoked: info.revoked,
            expired: info.expired,
            total_subsidy: info.total_subsidy.0,
            unspent: info.unspent,
        })
    })
    .await
}

/// `WalletService.BlockInfo` (spec 19 §5.6.16).
pub(crate) async fn block_info(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::BlockInfoRequest,
) -> Result<pb::BlockInfoResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let id = if !req.block_hash.is_empty() && req.block_height != 0 {
        return Err(Status::invalid_argument(
            "block hash and height must not be set together",
        ));
    } else if !req.block_hash.is_empty() {
        if req.block_hash.len() != 32 {
            return Err(Status::invalid_argument("block hash has invalid length"));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&req.block_hash);
        BlockIdentifier::Hash(Hash(arr))
    } else {
        BlockIdentifier::Height(req.block_height)
    };

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let info = wallet.block_info(id).map_err(|err| translate_error(&err))?;
        let mut cur = Cursor::new(&info.header);
        let hdr = BlockHeader::decode(&mut cur).map_err(|err| {
            Status::internal(format!("failed to deserialize saved block header: {err}"))
        })?;
        #[allow(clippy::cast_possible_wrap, reason = "Decred heights fit i32")]
        let block_height = hdr.height as i32;
        Ok(pb::BlockInfoResponse {
            block_hash: info.hash.0.to_vec(),
            block_height,
            confirmations: info.confirmations,
            timestamp: i64::from(hdr.timestamp),
            block_header: info.header.to_vec(),
            stake_invalidated: info.stake_invalidated,
            approves_parent: (hdr.vote_bits & BLOCK_VALID_FLAG) != 0,
        })
    })
    .await
}

/// `WalletService.BestBlock` (spec 19 §5.6.17).
pub(crate) async fn best_block(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::BestBlockResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let (hash, height) = wallet.main_chain_tip();
        #[allow(
            clippy::cast_sign_loss,
            reason = "Spec 19 §5.6.17 casts height to uint32"
        )]
        Ok(pb::BestBlockResponse {
            hash: hash.0.to_vec(),
            height: height as u32,
        })
    })
    .await
}

/// `WalletService.Spender` (spec 19 §5.6.18 & Q7 / Phase 12 OQ2 (a)).
pub(crate) async fn spender(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::SpenderRequest,
) -> Result<pb::SpenderResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let hash = decode_hash(&req.transaction_hash, "invalid transaction hash")?;
    let out = OutPoint {
        hash,
        index: req.index,
        tree: 0,
    };

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        // Spec 19 Q7: always return T(err) verbatim (Go's reversed errors.Is checks are dead).
        let (tx, input_index) = wallet.spender(&out).map_err(|err| translate_error(&err))?;
        Ok(pb::SpenderResponse {
            spender_transaction: tx.serialize(),
            input_index,
        })
    })
    .await
}

/// `WalletService.GetCFilters` (server-streaming, spec 19 §5.6.19).
pub(crate) async fn get_c_filters(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::GetCFiltersRequest,
) -> Result<GuardedStream<pb::GetCFiltersResponse>, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let (start_block, end_block) = decode_block_range(
        &req.starting_block_hash,
        req.starting_block_height,
        &req.ending_block_hash,
        req.ending_block_height,
    )?;

    spawn_stream_thread(
        "grpc-get-cfilters",
        &ctx.parent_ctx,
        STREAM_BRIDGE_CAPACITY,
        move |stream_ctx, sender: StreamSender<pb::GetCFiltersResponse>| {
            let res =
                wallet.range_cfilters_v2(start_block, end_block, |block_hash, key, filter| {
                    // Spec 19 §5.6.19: Send BEFORE checking ctx cancellation.
                    let msg = pb::GetCFiltersResponse {
                        key: key.to_vec(),
                        filter: filter.bytes().to_vec(),
                        block_hash: block_hash.0.to_vec(),
                    };
                    if !sender.send(Ok(msg)) {
                        return Err((*purse_ctx::CANCELED).clone());
                    }
                    if let Some(err) = stream_ctx.err() {
                        return Err(err);
                    }
                    Ok(false)
                });
            if let Err(err) = res {
                let _ = sender.send(Err(translate_error(&err)));
            }
        },
    )
}

#[derive(Deserialize)]
struct DcrdPeerInfo {
    #[serde(default)]
    id: i32,
    #[serde(default)]
    addr: String,
    #[serde(default, rename = "addrlocal")]
    addr_local: String,
    #[serde(default)]
    services: String,
    #[serde(default)]
    version: u32,
    #[serde(default, rename = "subver")]
    sub_ver: String,
    #[serde(default, rename = "startingheight")]
    starting_height: i64,
    #[serde(default, rename = "banscore")]
    ban_score: i32,
}

/// `WalletService.GetPeerInfo` (spec 19 §5.6.20, RAW errors).
pub(crate) async fn get_peer_info(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::GetPeerInfoResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let rpc_syncer = ctx.active_rpc_syncer();
    let spv_syncer = ctx.active_spv_syncer();

    run_blocking(&ctx.parent_ctx, move |rpc_ctx| {
        // Step 1: require active network backend (RAW error -> Unknown).
        let _ = wallet
            .network_backend()
            .map_err(|err| raw_error_to_status(&err))?;

        if let Some(spv) = spv_syncer {
            let mut peers: Vec<pb::get_peer_info_response::PeerInfo> = spv
                .get_remote_peers()
                .into_values()
                .map(|rp| {
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_possible_wrap,
                        reason = "Spec 19 §5.6.20 casts u64 peer id to int32"
                    )]
                    let id = rp.id() as i32;
                    #[allow(
                        clippy::cast_possible_wrap,
                        reason = "Spec 19 §5.6.20 casts ban score to int32"
                    )]
                    let ban_score = rp.ban_score() as i32;
                    pb::get_peer_info_response::PeerInfo {
                        id,
                        addr: rp.remote_addr().to_string(),
                        addr_local: rp.local_addr().to_string(),
                        services: format!("{:08}", rp.services().0),
                        version: rp.pver(),
                        sub_ver: rp.ua().to_string(),
                        starting_height: i64::from(rp.initial_height()),
                        ban_score,
                    }
                })
                .collect();
            peers.sort_by_key(|p| p.id);
            return Ok(pb::GetPeerInfoResponse { peer_info: peers });
        }

        if let Some(rpc_sync) = rpc_syncer
            && let Some(rpc) = rpc_sync.rpc()
        {
            let raw = rpc
                .call_raw(&rpc_ctx, "getpeerinfo", &[])
                .map_err(|err| raw_error_to_status(&err))?;
            let peers = match raw {
                Some(rv) => {
                    let parsed: Vec<DcrdPeerInfo> = serde_json::from_str(rv.get())
                        .map_err(|err| Status::unknown(err.to_string()))?;
                    parsed
                        .into_iter()
                        .map(|p| pb::get_peer_info_response::PeerInfo {
                            id: p.id,
                            addr: p.addr,
                            addr_local: p.addr_local,
                            services: p.services,
                            version: p.version,
                            sub_ver: p.sub_ver,
                            starting_height: p.starting_height,
                            ban_score: p.ban_score,
                        })
                        .collect()
                }
                None => Vec::new(),
            };
            return Ok(pb::GetPeerInfoResponse { peer_info: peers });
        }

        Ok(pb::GetPeerInfoResponse {
            peer_info: Vec::new(),
        })
    })
    .await
}

/// `WalletService.DumpPrivateKey` (spec 19 §5.6.21).
pub(crate) async fn dump_private_key(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::DumpPrivateKeyRequest,
) -> Result<pb::DumpPrivateKeyResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let addr = decode_grpc_address(&req.address, wallet.chain_params())?;
    let wif = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        wallet
            .dump_wif_private_key(&addr)
            .map_err(|err| translate_error(&err))
    })
    .await?;
    Ok(pb::DumpPrivateKeyResponse {
        private_key_wif: wif.as_str().to_string(),
    })
}

/// `WalletService.BirthBlock` (spec 19 §5.6.22).
pub(crate) async fn birth_block(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::BirthBlockResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let bs = wallet.birth_state().map_err(|err| {
            Status::internal(format!("failed to get birth state: {}", err.render(":: ")))
        })?;
        let Some(bs) = bs else {
            return Err(Status::not_found("birth block not set"));
        };
        if bs.set_from_time || bs.set_from_height {
            return Err(Status::not_found("birth block is pending..."));
        }
        Ok(pb::BirthBlockResponse {
            hash: bs.hash.0.to_vec(),
            height: bs.height,
        })
    })
    .await
}

/// `WalletService.ValidateAddress` (spec 19 §5.6.47, RAW errors).
pub(crate) async fn validate_address(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::ValidateAddressRequest,
) -> Result<pb::ValidateAddressResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let Ok(addr) = decode_grpc_address(&req.address, wallet.chain_params()) else {
        return Ok(pb::ValidateAddressResponse::default());
    };

    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let (script_ver, pay_script) = addr.payment_script();
        let st = dcroxide_txscript::stdscript::determine_script_type(script_ver, &pay_script);
        let mut resp = pb::ValidateAddressResponse {
            is_valid: true,
            is_mine: false,
            account_number: 0,
            pub_key_addr: String::new(),
            pub_key: Vec::new(),
            is_script: st == ScriptType::ScriptHash,
            script_type: sc_proto_validate(st),
            pk_script_addrs: Vec::new(),
            sigs_required: 0,
            is_internal: false,
            index: 0,
            pay_to_addr_script: pay_script,
        };

        // Public-key addresses populate pub_key and pub_key_addr even when unowned (Q24).
        match &addr {
            Address::PubKeyEcdsaSecp256k1V0 {
                serialized_pub_key, ..
            }
            | Address::PubKeyEd25519V0 {
                serialized_pub_key, ..
            }
            | Address::PubKeySchnorrSecp256k1V0 {
                serialized_pub_key, ..
            } => {
                resp.pub_key = serialized_pub_key.clone();
                resp.pub_key_addr = addr.to_string();
            }
            _ => {}
        }

        let ka = match wallet.known_address(&addr) {
            Ok(ka) => ka,
            Err(err) if err.is_kind(Kind::NotExist) => return Ok(resp),
            Err(err) => return Err(raw_error_to_status(&err)),
        };

        let acct_num = wallet
            .account_number(ka.account_name())
            .map_err(|err| raw_error_to_status(&err))?;
        resp.is_mine = true;
        resp.account_number = acct_num;

        if let Some(pk) = ka.pub_key() {
            resp.pub_key = pk.to_vec();
            let pk_addr = new_address_pub_key_ecdsa_secp256k1_v0_raw(pk, wallet.chain_params())
                .map_err(|err| Status::unknown(err.to_string()))?;
            resp.pub_key_addr = pk_addr.to_string();
        }
        if let Some((rs_ver, redeem_script)) = ka.redeem_script() {
            let (rs_type, addrs) = extract_addrs(rs_ver, redeem_script, wallet.chain_params());
            resp.pk_script_addrs = addrs.into_iter().map(|a| a.to_string()).collect();
            resp.script_type = sc_proto_validate(rs_type);
            if rs_type == ScriptType::MultiSig {
                resp.sigs_required = u32::from(determine_required_sigs(rs_ver, redeem_script));
            }
        }
        if let Some((_acct, branch, child)) = ka.path() {
            resp.is_internal = branch == 1;
            resp.index = child;
        }
        Ok(resp)
    })
    .await
}

/// `WalletService.CommittedTickets` (spec 19 §5.6.48).
pub(crate) async fn committed_tickets(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::CommittedTicketsRequest,
) -> Result<pb::CommittedTicketsResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let hashes = decode_hashes(&req.tickets)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let (matched_hashes, matched_addrs) = wallet
            .committed_tickets(&hashes)
            .map_err(|err| translate_error(&err))?;
        if matched_hashes.len() != matched_addrs.len() {
            return Err(Status::internal(
                "impossible condition: ticket and address count unequal",
            ));
        }
        let ticket_addresses = matched_hashes
            .into_iter()
            .zip(matched_addrs)
            .map(|(h, a)| pb::committed_tickets_response::TicketAddress {
                ticket: h.0.to_vec(),
                address: a.to_string(),
            })
            .collect();
        Ok(pb::CommittedTicketsResponse { ticket_addresses })
    })
    .await
}

/// `WalletService.GetCoinjoinOutputspByAcct` (spec 19 §5.6.52; deterministic
/// ascending account order per Phase 12 OQ6 (a) / ADR-0012 Rule 3(a)).
pub(crate) async fn get_coinjoin_outputsp_by_acct(
    ctx: &Arc<GrpcServiceContext>,
) -> Result<pb::GetCoinjoinOutputspByAcctResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        let map = wallet
            .get_coinjoin_txs_sum_by_acct()
            .map_err(|err| translate_error(&err))?;
        let data = map
            .into_iter()
            .map(|(acct, count)| pb::CoinjoinTxsSumByAcct {
                account_number: acct,
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "Spec 19 §5.6.52 casts count to int32"
                )]
                coinjoin_txs_sum: count as i32,
            })
            .collect();
        Ok(pb::GetCoinjoinOutputspByAcctResponse { data })
    })
    .await
}

/// `WalletService.AccountUnlocked` (spec 19 §5.6.58).
pub(crate) async fn account_unlocked(
    ctx: &Arc<GrpcServiceContext>,
    req: pb::AccountUnlockedRequest,
) -> Result<pb::AccountUnlockedResponse, Status> {
    let wallet = ctx.require_wallet(WALLET_SVC)?;
    let unlocked = run_blocking(&ctx.parent_ctx, move |_rpc_ctx| {
        if let Err(err) = wallet.account_name(req.account_number) {
            if err.is_kind(Kind::NotExist) {
                return Err(Status::not_found("account not found"));
            }
            return Err(translate_error(&err));
        }
        wallet
            .account_unlocked(req.account_number)
            .map_err(|err| translate_error(&err))
    })
    .await?;
    Ok(pb::AccountUnlockedResponse { unlocked })
}
