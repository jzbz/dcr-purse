// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `walletrpc.WalletService` implementation (all 65 RPCs, spec 19 & ADR-0015).

use std::sync::Arc;

use dcroxide_chainhash::Hash;
use purse_wallet::RecvError;
use purse_walletrpc as pb;
use tokio::sync::{mpsc, watch};
use tonic::{Request, Response, Status, Streaming};

use crate::bridge::{
    CancelOnDrop, GuardedStream, STREAM_BRIDGE_CAPACITY, StreamSender, spawn_stream_thread,
};
use crate::errors::{decode_hashes, notification_recv_error_to_status, translate_error};
use crate::services_wallet_helpers::{
    marshal_account_notification, marshal_confirmation_batch, marshal_transaction_notifications,
};
use crate::services_wallet_read as read;
use crate::services_wallet_write as write;
use crate::state::GrpcServiceContext;

const WALLET_SVC: &str = "walletrpc.WalletService";

/// `walletrpc.WalletService` implementation (gated by readiness).
#[derive(Clone)]
pub struct WalletServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl WalletServiceImpl {
    /// Creates a [`WalletServiceImpl`] backed by `ctx`.
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::wallet_service_server::WalletService for WalletServiceImpl {
    async fn ping(
        &self,
        _request: Request<pb::PingRequest>,
    ) -> Result<Response<pb::PingResponse>, Status> {
        read::ping(&self.ctx).await.map(Response::new)
    }

    async fn network(
        &self,
        _request: Request<pb::NetworkRequest>,
    ) -> Result<Response<pb::NetworkResponse>, Status> {
        read::network(&self.ctx).await.map(Response::new)
    }

    async fn coin_type(
        &self,
        _request: Request<pb::CoinTypeRequest>,
    ) -> Result<Response<pb::CoinTypeResponse>, Status> {
        read::coin_type(&self.ctx).await.map(Response::new)
    }

    async fn account_number(
        &self,
        request: Request<pb::AccountNumberRequest>,
    ) -> Result<Response<pb::AccountNumberResponse>, Status> {
        read::account_number(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn accounts(
        &self,
        _request: Request<pb::AccountsRequest>,
    ) -> Result<Response<pb::AccountsResponse>, Status> {
        read::accounts(&self.ctx).await.map(Response::new)
    }

    async fn address(
        &self,
        request: Request<pb::AddressRequest>,
    ) -> Result<Response<pb::AddressResponse>, Status> {
        read::address(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn balance(
        &self,
        request: Request<pb::BalanceRequest>,
    ) -> Result<Response<pb::BalanceResponse>, Status> {
        read::balance(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_account_extended_pub_key(
        &self,
        request: Request<pb::GetAccountExtendedPubKeyRequest>,
    ) -> Result<Response<pb::GetAccountExtendedPubKeyResponse>, Status> {
        read::get_account_extended_pub_key(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_account_extended_priv_key(
        &self,
        request: Request<pb::GetAccountExtendedPrivKeyRequest>,
    ) -> Result<Response<pb::GetAccountExtendedPrivKeyResponse>, Status> {
        read::get_account_extended_priv_key(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_transaction(
        &self,
        request: Request<pb::GetTransactionRequest>,
    ) -> Result<Response<pb::GetTransactionResponse>, Status> {
        read::get_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    type GetTransactionsStream = GuardedStream<pb::GetTransactionsResponse>;

    async fn get_transactions(
        &self,
        request: Request<pb::GetTransactionsRequest>,
    ) -> Result<Response<Self::GetTransactionsStream>, Status> {
        read::get_transactions(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_ticket(
        &self,
        request: Request<pb::GetTicketRequest>,
    ) -> Result<Response<pb::GetTicketsResponse>, Status> {
        read::get_ticket(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    type GetTicketsStream = GuardedStream<pb::GetTicketsResponse>;

    async fn get_tickets(
        &self,
        request: Request<pb::GetTicketsRequest>,
    ) -> Result<Response<Self::GetTicketsStream>, Status> {
        read::get_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn ticket_price(
        &self,
        _request: Request<pb::TicketPriceRequest>,
    ) -> Result<Response<pb::TicketPriceResponse>, Status> {
        read::ticket_price(&self.ctx).await.map(Response::new)
    }

    async fn stake_info(
        &self,
        _request: Request<pb::StakeInfoRequest>,
    ) -> Result<Response<pb::StakeInfoResponse>, Status> {
        read::stake_info(&self.ctx).await.map(Response::new)
    }

    async fn block_info(
        &self,
        request: Request<pb::BlockInfoRequest>,
    ) -> Result<Response<pb::BlockInfoResponse>, Status> {
        read::block_info(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn best_block(
        &self,
        _request: Request<pb::BestBlockRequest>,
    ) -> Result<Response<pb::BestBlockResponse>, Status> {
        read::best_block(&self.ctx).await.map(Response::new)
    }

    async fn spender(
        &self,
        request: Request<pb::SpenderRequest>,
    ) -> Result<Response<pb::SpenderResponse>, Status> {
        read::spender(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    type GetCFiltersStream = GuardedStream<pb::GetCFiltersResponse>;

    async fn get_c_filters(
        &self,
        request: Request<pb::GetCFiltersRequest>,
    ) -> Result<Response<Self::GetCFiltersStream>, Status> {
        read::get_c_filters(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_peer_info(
        &self,
        _request: Request<pb::GetPeerInfoRequest>,
    ) -> Result<Response<pb::GetPeerInfoResponse>, Status> {
        read::get_peer_info(&self.ctx).await.map(Response::new)
    }

    async fn dump_private_key(
        &self,
        request: Request<pb::DumpPrivateKeyRequest>,
    ) -> Result<Response<pb::DumpPrivateKeyResponse>, Status> {
        read::dump_private_key(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn birth_block(
        &self,
        _request: Request<pb::BirthBlockRequest>,
    ) -> Result<Response<pb::BirthBlockResponse>, Status> {
        read::birth_block(&self.ctx).await.map(Response::new)
    }

    // -----------------------------------------------------------------------
    // Notification Streams (Spec 19 §5.6.23–§5.6.25, ADR-0015, Phase 12 OQ5 (a))
    // -----------------------------------------------------------------------

    type TransactionNotificationsStream = GuardedStream<pb::TransactionNotificationsResponse>;

    async fn transaction_notifications(
        &self,
        _request: Request<pb::TransactionNotificationsRequest>,
    ) -> Result<Response<Self::TransactionNotificationsStream>, Status> {
        let wallet = self.ctx.require_wallet(WALLET_SVC)?;
        let client = Arc::new(wallet.ntfn_server().transaction_notifications());

        let stream = spawn_stream_thread(
            "grpc-tx-ntfn",
            &self.ctx.parent_ctx,
            STREAM_BRIDGE_CAPACITY,
            move |stream_ctx, sender: StreamSender<pb::TransactionNotificationsResponse>| {
                let c_done = Arc::clone(&client);
                stream_ctx.after_func(move || c_done.done());

                loop {
                    match client.recv_guarded() {
                        Ok((item, budget_guard)) => {
                            let msg = marshal_transaction_notifications(&item);
                            drop(item);
                            if !sender.send_guarded(msg, budget_guard) {
                                break;
                            }
                        }
                        Err(err @ RecvError::Overflow(_)) => {
                            let _ = sender.send(Err(notification_recv_error_to_status(
                                err,
                                "TransactionNotifications",
                            )));
                            break;
                        }
                        Err(RecvError::Closed | RecvError::Canceled) => break,
                    }
                }
                client.done();
            },
        )?;
        Ok(Response::new(stream))
    }

    type AccountNotificationsStream = GuardedStream<pb::AccountNotificationsResponse>;

    async fn account_notifications(
        &self,
        _request: Request<pb::AccountNotificationsRequest>,
    ) -> Result<Response<Self::AccountNotificationsStream>, Status> {
        let wallet = self.ctx.require_wallet(WALLET_SVC)?;
        let client = Arc::new(wallet.ntfn_server().account_notifications());

        let stream = spawn_stream_thread(
            "grpc-acct-ntfn",
            &self.ctx.parent_ctx,
            STREAM_BRIDGE_CAPACITY,
            move |stream_ctx, sender: StreamSender<pb::AccountNotificationsResponse>| {
                let c_done = Arc::clone(&client);
                stream_ctx.after_func(move || c_done.done());

                loop {
                    match client.recv_guarded() {
                        Ok((item, budget_guard)) => {
                            let msg = marshal_account_notification(&item);
                            drop(item);
                            if !sender.send_guarded(msg, budget_guard) {
                                break;
                            }
                        }
                        Err(err @ RecvError::Overflow(_)) => {
                            let _ = sender.send(Err(notification_recv_error_to_status(
                                err,
                                "AccountNotifications",
                            )));
                            break;
                        }
                        Err(RecvError::Closed | RecvError::Canceled) => break,
                    }
                }
                client.done();
            },
        )?;
        Ok(Response::new(stream))
    }

    type ConfirmationNotificationsStream = GuardedStream<pb::ConfirmationNotificationsResponse>;

    async fn confirmation_notifications(
        &self,
        request: Request<Streaming<pb::ConfirmationNotificationsRequest>>,
    ) -> Result<Response<Self::ConfirmationNotificationsStream>, Status> {
        let wallet = self.ctx.require_wallet(WALLET_SVC)?;
        let mut in_stream = request.into_inner();

        let (stream_ctx, stream_guard) = CancelOnDrop::child_of(&self.ctx.parent_ctx);
        let (inner_ctx, inner_cancel) = stream_ctx.with_cancel();
        let client = Arc::new(
            wallet
                .ntfn_server()
                .confirmation_notifications(inner_ctx.clone()),
        );
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let stop_tx = Arc::new(stop_tx);
        {
            let c_done = Arc::clone(&client);
            let stop_on_cancel = Arc::clone(&stop_tx);
            inner_ctx.after_func(move || {
                c_done.cancel_nonblocking();
                let _ = stop_on_cancel.send(true);
            });
        }

        let (out_tx, out_rx) = mpsc::channel::<
            crate::bridge::GuardedStreamItem<pb::ConfirmationNotificationsResponse>,
        >(STREAM_BRIDGE_CAPACITY);
        let (watch_tx, mut watch_rx) = mpsc::channel::<(Vec<Hash>, i32)>(STREAM_BRIDGE_CAPACITY);

        // Blocking watch worker executing client.watch in strict arrival order.
        let c_watch = Arc::clone(&client);
        let watch_ctx = inner_ctx.clone();
        std::thread::Builder::new()
            .name("grpc-conf-watch".to_string())
            .spawn(move || {
                while let Some((hashes, stop_after)) = watch_rx.blocking_recv() {
                    if watch_ctx.is_done() {
                        break;
                    }
                    c_watch.watch(&hashes, stop_after);
                }
            })
            .map_err(|err| Status::internal(format!("failed to spawn conf watch worker: {err}")))?;

        // Blocking response worker draining client.recv() -> out_tx.
        let c_resp = Arc::clone(&client);
        let resp_tx = out_tx.clone();
        let stop_resp = stop_tx;
        std::thread::Builder::new()
            .name("grpc-conf-resp".to_string())
            .spawn(move || {
                let sender = StreamSender::new(resp_tx);
                loop {
                    match c_resp.recv_guarded() {
                        Ok((item, budget_guard)) => {
                            if let Some(ref err) = item.error {
                                let _ = sender.send(Err(translate_error(err)));
                                break;
                            }
                            let msg = marshal_confirmation_batch(&item);
                            drop(item);
                            if !sender.send_guarded(msg, budget_guard) {
                                break;
                            }
                        }
                        Err(err @ RecvError::Overflow(_)) => {
                            let _ = sender.send(Err(notification_recv_error_to_status(
                                err,
                                "ConfirmationNotifications",
                            )));
                            break;
                        }
                        Err(RecvError::Closed | RecvError::Canceled) => break,
                    }
                }
                c_resp.done();
                let _ = stop_resp.send(true);
            })
            .map_err(|err| Status::internal(format!("failed to spawn conf resp worker: {err}")))?;

        // Async request reader driving in_stream -> watch_tx (Spec 19 §5.6.25 & Q8).
        let req_ctx = inner_ctx.clone();
        tokio::spawn(async move {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = stop_rx.wait_for(|&stopped| stopped) => break,
                    msg = in_stream.message() => msg,
                };
                match next {
                    Ok(Some(req)) => {
                        let hashes = match decode_hashes(&req.tx_hashes) {
                            Ok(h) => h,
                            Err(st) => {
                                let _ = out_tx.send(Err(st)).await;
                                break;
                            }
                        };
                        if req.stop_after < 0 {
                            let _ = out_tx
                                .send(Err(Status::invalid_argument(
                                    "stop_after must be non-negative",
                                )))
                                .await;
                            break;
                        }
                        let sent = tokio::select! {
                            biased;
                            _ = stop_rx.wait_for(|&stopped| stopped) => false,
                            res = watch_tx.send((hashes, req.stop_after)) => res.is_ok(),
                        };
                        if !sent {
                            break;
                        }
                        // Yield between watch batches so multiple pre-buffered
                        // large ConfirmationNotificationsRequest frames cannot
                        // monopolize a single Tokio worker thread before
                        // `watch_tx` reaches capacity.
                        tokio::task::yield_now().await;
                    }
                    Ok(None) => {
                        // Spec 19 §5.6.25 & Q8: client half-close ends with Unknown / "EOF".
                        if !req_ctx.is_done() && !*stop_rx.borrow() {
                            let _ = out_tx.send(Err(Status::unknown("EOF"))).await;
                        }
                        break;
                    }
                    Err(st) => {
                        if !req_ctx.is_done() && !*stop_rx.borrow() {
                            let _ = out_tx.send(Err(st)).await;
                        }
                        break;
                    }
                }
            }
            drop(watch_tx);
            inner_cancel.cancel();
            drop(out_tx);
        });

        Ok(Response::new(GuardedStream::new(out_rx, stream_guard)))
    }

    // -----------------------------------------------------------------------
    // Control, Accounts, Imports, Authoring, Signing, Publishing, VSP
    // -----------------------------------------------------------------------

    async fn change_passphrase(
        &self,
        request: Request<pb::ChangePassphraseRequest>,
    ) -> Result<Response<pb::ChangePassphraseResponse>, Status> {
        write::change_passphrase(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn rename_account(
        &self,
        request: Request<pb::RenameAccountRequest>,
    ) -> Result<Response<pb::RenameAccountResponse>, Status> {
        write::rename_account(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    type RescanStream = GuardedStream<pb::RescanResponse>;

    async fn rescan(
        &self,
        request: Request<pb::RescanRequest>,
    ) -> Result<Response<Self::RescanStream>, Status> {
        write::rescan(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn next_account(
        &self,
        request: Request<pb::NextAccountRequest>,
    ) -> Result<Response<pb::NextAccountResponse>, Status> {
        write::next_account(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn next_address(
        &self,
        request: Request<pb::NextAddressRequest>,
    ) -> Result<Response<pb::NextAddressResponse>, Status> {
        write::next_address(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn import_private_key(
        &self,
        request: Request<pb::ImportPrivateKeyRequest>,
    ) -> Result<Response<pb::ImportPrivateKeyResponse>, Status> {
        write::import_private_key(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn import_extended_public_key(
        &self,
        request: Request<pb::ImportExtendedPublicKeyRequest>,
    ) -> Result<Response<pb::ImportExtendedPublicKeyResponse>, Status> {
        write::import_extended_public_key(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn import_voting_account_from_seed(
        &self,
        request: Request<pb::ImportVotingAccountFromSeedRequest>,
    ) -> Result<Response<pb::ImportVotingAccountFromSeedResponse>, Status> {
        write::import_voting_account_from_seed(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn import_script(
        &self,
        request: Request<pb::ImportScriptRequest>,
    ) -> Result<Response<pb::ImportScriptResponse>, Status> {
        write::import_script(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn fund_transaction(
        &self,
        request: Request<pb::FundTransactionRequest>,
    ) -> Result<Response<pb::FundTransactionResponse>, Status> {
        write::fund_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    type UnspentOutputsStream = GuardedStream<pb::UnspentOutputResponse>;

    async fn unspent_outputs(
        &self,
        request: Request<pb::UnspentOutputsRequest>,
    ) -> Result<Response<Self::UnspentOutputsStream>, Status> {
        write::unspent_outputs(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn construct_transaction(
        &self,
        request: Request<pb::ConstructTransactionRequest>,
    ) -> Result<Response<pb::ConstructTransactionResponse>, Status> {
        write::construct_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sign_transaction(
        &self,
        request: Request<pb::SignTransactionRequest>,
    ) -> Result<Response<pb::SignTransactionResponse>, Status> {
        write::sign_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sign_transactions(
        &self,
        request: Request<pb::SignTransactionsRequest>,
    ) -> Result<Response<pb::SignTransactionsResponse>, Status> {
        write::sign_transactions(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn create_signature(
        &self,
        request: Request<pb::CreateSignatureRequest>,
    ) -> Result<Response<pb::CreateSignatureResponse>, Status> {
        write::create_signature(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn publish_transaction(
        &self,
        request: Request<pb::PublishTransactionRequest>,
    ) -> Result<Response<pb::PublishTransactionResponse>, Status> {
        write::publish_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn publish_unmined_transactions(
        &self,
        _request: Request<pb::PublishUnminedTransactionsRequest>,
    ) -> Result<Response<pb::PublishUnminedTransactionsResponse>, Status> {
        write::publish_unmined_transactions(&self.ctx)
            .await
            .map(Response::new)
    }

    async fn purchase_tickets(
        &self,
        request: Request<pb::PurchaseTicketsRequest>,
    ) -> Result<Response<pb::PurchaseTicketsResponse>, Status> {
        write::purchase_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn load_active_data_filters(
        &self,
        _request: Request<pb::LoadActiveDataFiltersRequest>,
    ) -> Result<Response<pb::LoadActiveDataFiltersResponse>, Status> {
        write::load_active_data_filters(&self.ctx)
            .await
            .map(Response::new)
    }

    async fn sign_message(
        &self,
        request: Request<pb::SignMessageRequest>,
    ) -> Result<Response<pb::SignMessageResponse>, Status> {
        write::sign_message(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sign_messages(
        &self,
        request: Request<pb::SignMessagesRequest>,
    ) -> Result<Response<pb::SignMessagesResponse>, Status> {
        write::sign_messages(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn validate_address(
        &self,
        request: Request<pb::ValidateAddressRequest>,
    ) -> Result<Response<pb::ValidateAddressResponse>, Status> {
        read::validate_address(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn committed_tickets(
        &self,
        request: Request<pb::CommittedTicketsRequest>,
    ) -> Result<Response<pb::CommittedTicketsResponse>, Status> {
        read::committed_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sweep_account(
        &self,
        request: Request<pb::SweepAccountRequest>,
    ) -> Result<Response<pb::SweepAccountResponse>, Status> {
        write::sweep_account(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn abandon_transaction(
        &self,
        request: Request<pb::AbandonTransactionRequest>,
    ) -> Result<Response<pb::AbandonTransactionResponse>, Status> {
        write::abandon_transaction(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sign_hashes(
        &self,
        request: Request<pb::SignHashesRequest>,
    ) -> Result<Response<pb::SignHashesResponse>, Status> {
        write::sign_hashes(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_coinjoin_outputsp_by_acct(
        &self,
        _request: Request<pb::GetCoinjoinOutputspByAcctRequest>,
    ) -> Result<Response<pb::GetCoinjoinOutputspByAcctResponse>, Status> {
        read::get_coinjoin_outputsp_by_acct(&self.ctx)
            .await
            .map(Response::new)
    }

    async fn set_account_passphrase(
        &self,
        request: Request<pb::SetAccountPassphraseRequest>,
    ) -> Result<Response<pb::SetAccountPassphraseResponse>, Status> {
        write::set_account_passphrase(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn unlock_account(
        &self,
        request: Request<pb::UnlockAccountRequest>,
    ) -> Result<Response<pb::UnlockAccountResponse>, Status> {
        write::unlock_account(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn lock_account(
        &self,
        request: Request<pb::LockAccountRequest>,
    ) -> Result<Response<pb::LockAccountResponse>, Status> {
        write::lock_account(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn unlock_wallet(
        &self,
        request: Request<pb::UnlockWalletRequest>,
    ) -> Result<Response<pb::UnlockWalletResponse>, Status> {
        write::unlock_wallet(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn lock_wallet(
        &self,
        _request: Request<pb::LockWalletRequest>,
    ) -> Result<Response<pb::LockWalletResponse>, Status> {
        write::lock_wallet(&self.ctx).await.map(Response::new)
    }

    async fn account_unlocked(
        &self,
        request: Request<pb::AccountUnlockedRequest>,
    ) -> Result<Response<pb::AccountUnlockedResponse>, Status> {
        read::account_unlocked(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn sync_vsp_failed_tickets(
        &self,
        request: Request<pb::SyncVspTicketsRequest>,
    ) -> Result<Response<pb::SyncVspTicketsResponse>, Status> {
        write::sync_vsp_failed_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_vsp_tickets_by_fee_status(
        &self,
        request: Request<pb::GetVspTicketsByFeeStatusRequest>,
    ) -> Result<Response<pb::GetVspTicketsByFeeStatusResponse>, Status> {
        write::get_vsp_tickets_by_fee_status(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn process_managed_tickets(
        &self,
        request: Request<pb::ProcessManagedTicketsRequest>,
    ) -> Result<Response<pb::ProcessManagedTicketsResponse>, Status> {
        write::process_managed_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn process_unmanaged_tickets(
        &self,
        request: Request<pb::ProcessUnmanagedTicketsRequest>,
    ) -> Result<Response<pb::ProcessUnmanagedTicketsResponse>, Status> {
        write::process_unmanaged_tickets(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn set_vspd_vote_choices(
        &self,
        request: Request<pb::SetVspdVoteChoicesRequest>,
    ) -> Result<Response<pb::SetVspdVoteChoicesResponse>, Status> {
        write::set_vspd_vote_choices(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }

    async fn get_tracked_vsp_tickets(
        &self,
        _request: Request<pb::GetTrackedVspTicketsRequest>,
    ) -> Result<Response<pb::GetTrackedVspTicketsResponse>, Status> {
        write::get_tracked_vsp_tickets(&self.ctx)
            .await
            .map(Response::new)
    }

    async fn discover_usage(
        &self,
        request: Request<pb::DiscoverUsageRequest>,
    ) -> Result<Response<pb::DiscoverUsageResponse>, Status> {
        write::discover_usage(&self.ctx, request.into_inner())
            .await
            .map(Response::new)
    }
}
