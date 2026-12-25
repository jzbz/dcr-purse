// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Spec 20 lifecycle and streaming services: `WalletLoaderService`,
//! `AccountMixerService`, and `TicketBuyerService`
//! (`internal/rpc/rpcserver/server.go:2531-3175`, spec 20 §5.5–§5.7,
//! Phase 12 OQ3 (a) & OQ4 (a)).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use purse_dcrutil::Amount;
use purse_errors::Kind;
use purse_p2p::{AddrBook, LocalPeer};
use purse_rpcsync::{
    Callbacks as RpcCallbacks, MixingHook, RpcOptions, Syncer as RpcSyncer, VotingHook,
    WalletMixingHook, WalletVotingHook,
};
use purse_spv::{
    Notifications as SpvNotifications, SpvMixingHook, Syncer as SpvSyncer, WalletSpvMixingHook,
};
use purse_store::{BirthState, Hash32};
use purse_ticketbuyer::{Config as TicketBuyerConfig, TB};
use purse_wallet::{VspClientConfig, VspPolicy};
use purse_walletrpc as pb;
use tonic::{Request, Response, Status};
use zeroize::Zeroizing;

use crate::bridge::{
    GuardedStream, STREAM_BRIDGE_CAPACITY, StreamSender, run_blocking, spawn_stream_thread,
};
use crate::errors::{service_not_ready, translate_error};
use crate::state::{GrpcServiceContext, TempUnlockGuard, is_loopback, normalize_spv_address};

/// Default insecure public passphrase (`wallet.InsecurePubPassphrase`, spec 20 §5.5.2).
const INSECURE_PUB_PASSPHRASE: &[u8] = b"public";

/// Minimum age for `CreateWalletRequest.birth_time` (24 hours, spec 20 §5.5.2).
const MIN_BIRTH_TIME_AGE_SECS: i64 = 24 * 60 * 60;

fn effective_pub_passphrase(raw: Vec<u8>) -> Zeroizing<Vec<u8>> {
    if raw.is_empty() {
        Zeroizing::new(INSECURE_PUB_PASSPHRASE.to_vec())
    } else {
        Zeroizing::new(raw)
    }
}

// ---------------------------------------------------------------------------
// WalletLoaderService (spec 20 §5.5)
// ---------------------------------------------------------------------------

/// `walletrpc.WalletLoaderService` implementation.
#[derive(Clone)]
pub struct WalletLoaderServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl WalletLoaderServiceImpl {
    /// Creates a [`WalletLoaderServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::wallet_loader_service_server::WalletLoaderService for WalletLoaderServiceImpl {
    async fn wallet_exists(
        &self,
        _request: Request<pb::WalletExistsRequest>,
    ) -> Result<Response<pb::WalletExistsResponse>, Status> {
        let loader = Arc::clone(&self.ctx.loader);
        let exists = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            loader.wallet_exists().map_err(|err| translate_error(&err))
        })
        .await?;
        Ok(Response::new(pb::WalletExistsResponse { exists }))
    }

    async fn create_wallet(
        &self,
        request: Request<pb::CreateWalletRequest>,
    ) -> Result<Response<pb::CreateWalletResponse>, Status> {
        let req = request.into_inner();
        let pub_pass = effective_pub_passphrase(req.public_passphrase);
        let priv_pass = Zeroizing::new(req.private_passphrase);
        let seed = Zeroizing::new(req.seed);

        if seed.is_empty() {
            return Err(Status::invalid_argument("seed is a required parameter"));
        }
        if req.set_birth_time && req.set_birth_height {
            return Err(Status::invalid_argument(
                "both set birth time and height cannot be set",
            ));
        }

        // Phase 12 OQ3 (a) (fixes Spec 20 Q1 crossed birthday flags):
        // honor set_birth_time and set_birth_height as intended.
        let birth_state = if req.set_birth_time {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0i64, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            if now.saturating_sub(req.birth_time) < MIN_BIRTH_TIME_AGE_SECS {
                return Err(Status::invalid_argument(
                    "birth time cannot be in the future or too close (one day) to the present",
                ));
            }
            BirthState {
                set_from_height: false,
                set_from_time: true,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: req.birth_time,
            }
        } else if req.set_birth_height {
            BirthState {
                set_from_height: true,
                set_from_time: false,
                hash: Hash32([0u8; 32]),
                height: req.birth_height,
                time: -62_135_596_800,
            }
        } else {
            BirthState {
                set_from_height: true,
                set_from_time: false,
                hash: Hash32([0u8; 32]),
                height: 0,
                time: -62_135_596_800,
            }
        };

        let loader = Arc::clone(&self.ctx.loader);
        run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            let wallet = loader
                .create_new_wallet(&pub_pass, priv_pass.as_slice(), Some(seed.as_slice()))
                .map_err(|err| translate_error(&err))?;
            wallet
                .set_birth_state(&birth_state)
                .map_err(|err| Status::internal(format!("unable to set birthday state: {err}")))?;
            Ok(())
        })
        .await?;

        Ok(Response::new(pb::CreateWalletResponse {}))
    }

    async fn create_watching_only_wallet(
        &self,
        request: Request<pb::CreateWatchingOnlyWalletRequest>,
    ) -> Result<Response<pb::CreateWatchingOnlyWalletResponse>, Status> {
        let req = request.into_inner();
        let pub_pass = effective_pub_passphrase(req.public_passphrase);
        let xpub = req.extended_pub_key;
        let loader = Arc::clone(&self.ctx.loader);
        run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            loader
                .create_watching_only_wallet(&xpub, &pub_pass)
                .map_err(|err| translate_error(&err))?;
            Ok(())
        })
        .await?;
        Ok(Response::new(pb::CreateWatchingOnlyWalletResponse {}))
    }

    async fn open_wallet(
        &self,
        request: Request<pb::OpenWalletRequest>,
    ) -> Result<Response<pb::OpenWalletResponse>, Status> {
        let pub_pass = effective_pub_passphrase(request.into_inner().public_passphrase);
        let loader = Arc::clone(&self.ctx.loader);
        let watching_only = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            let wallet = loader
                .open_existing_wallet(&pub_pass)
                .map_err(|err| translate_error(&err))?;
            Ok(wallet.watching_only())
        })
        .await?;
        Ok(Response::new(pb::OpenWalletResponse { watching_only }))
    }

    async fn close_wallet(
        &self,
        _request: Request<pb::CloseWalletRequest>,
    ) -> Result<Response<pb::CloseWalletResponse>, Status> {
        let ctx = Arc::clone(&self.ctx);
        run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            // RV-011: Cancel any active RpcSync/SpvSync stream and wait briefly
            // for SyncGuard release before unloading the wallet.
            ctx.cancel_and_wait_active_sync(std::time::Duration::from_secs(5));
            if let Err(err) = ctx.loader.unload_wallet() {
                if err.is_kind(Kind::Invalid) {
                    return Err(Status::failed_precondition("Wallet is not loaded"));
                }
                return Err(translate_error(&err));
            }
            Ok(())
        })
        .await?;
        Ok(Response::new(pb::CloseWalletResponse {}))
    }

    async fn rescan_point(
        &self,
        _request: Request<pb::RescanPointRequest>,
    ) -> Result<Response<pb::RescanPointResponse>, Status> {
        let loader = Arc::clone(&self.ctx.loader);
        let rescan_point_hash = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            let Some(wallet) = loader.loaded_wallet() else {
                return Err(Status::failed_precondition("Wallet has not been loaded"));
            };
            let pt = wallet.rescan_point().map_err(|err| {
                Status::failed_precondition(format!(
                    "Rescan point failed to be requested {}",
                    err.render(":: ")
                ))
            })?;
            Ok(pt.map(|h| h.0.to_vec()).unwrap_or_default())
        })
        .await?;
        Ok(Response::new(pb::RescanPointResponse { rescan_point_hash }))
    }

    type RpcSyncStream = GuardedStream<pb::RpcSyncResponse>;

    async fn rpc_sync(
        &self,
        request: Request<pb::RpcSyncRequest>,
    ) -> Result<Response<Self::RpcSyncStream>, Status> {
        let req = request.into_inner();
        let password = Zeroizing::new(req.password);
        let priv_pass = Zeroizing::new(req.private_passphrase);

        let Some(wallet) = self.ctx.loader.loaded_wallet() else {
            return Err(Status::failed_precondition("Wallet has not been loaded"));
        };
        if wallet.network_backend().is_ok() {
            return Err(Status::failed_precondition(
                "wallet is loaded and already synchronizing",
            ));
        }
        let sync_guard = self.ctx.try_acquire_sync()?;
        if req.discover_accounts && priv_pass.is_empty() {
            return Err(Status::invalid_argument(
                "private passphrase is required for discovering accounts",
            ));
        }

        // Pre-stream unlock on blocking thread before returning headers (Spec 20 §5.5.7 & hazard 1).
        let wallet_for_unlock = Arc::clone(&wallet);
        let pass_for_unlock = if req.discover_accounts {
            priv_pass.as_slice().to_vec()
        } else {
            Vec::new()
        };
        let unlock_guard = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            TempUnlockGuard::acquire(&wallet_for_unlock, pass_for_unlock)
        })
        .await?;
        let unlock_guard = Arc::new(unlock_guard);

        let ctx = Arc::clone(&self.ctx);
        let network_address = req.network_address;
        let username = req.username;
        let certificate = req.certificate;

        let (sync_parent_ctx, sync_cancel) = self.ctx.parent_ctx.with_cancel();
        sync_guard.register_cancel(sync_cancel);

        let stream = spawn_stream_thread(
            "grpc-rpcsync",
            &sync_parent_ctx,
            STREAM_BRIDGE_CAPACITY,
            move |stream_ctx, sender: StreamSender<pb::RpcSyncResponse>| {
                let _sync_guard = sync_guard;
                let _unlock_guard_drop = Arc::clone(&unlock_guard);
                let insecure = is_loopback(&network_address) && certificate.is_empty();
                let opts = RpcOptions {
                    address: network_address,
                    default_port: ctx.json_rpc_client_port.clone(),
                    user: username,
                    pass: String::from_utf8_lossy(password.as_slice()).into_owned(),
                    dial: if ctx.no_dcrd_proxy {
                        None
                    } else {
                        ctx.dial_fn.clone()
                    },
                    ca: certificate,
                    insecure,
                    ..RpcOptions::default()
                };
                let syncer = RpcSyncer::new(Arc::clone(&wallet), opts);
                if let Some(ref logger) = ctx.rpc_sync_logger {
                    syncer.set_logger(Some(Arc::clone(logger)));
                }
                let voting_hook: Arc<dyn VotingHook> =
                    Arc::new(WalletVotingHook::new(Arc::clone(&wallet)));
                let mixing_hook: Arc<dyn MixingHook> =
                    Arc::new(WalletMixingHook::new(Arc::clone(&wallet)));
                syncer.set_voting_hook(Some(voting_hook));
                syncer.set_mixing_hook(Some(mixing_hook));

                let sender_arc = Arc::new(sender);
                let callbacks = build_rpc_sync_callbacks(Arc::clone(&sender_arc), unlock_guard);
                syncer.set_callbacks(Some(callbacks));

                ctx.set_rpc_syncer(Some(Arc::downgrade(&syncer)));
                if let Some(ref hook) = ctx.active_sync_hook {
                    hook.set_rpc_syncer(Some(Arc::downgrade(&syncer)));
                }
                let res = syncer.run(&stream_ctx);
                ctx.set_rpc_syncer(None);
                if let Some(ref hook) = ctx.active_sync_hook {
                    hook.set_rpc_syncer(None);
                }

                if let Err(err) = res {
                    let msg = err.render(":: ");
                    let st = if stream_ctx.is_done() {
                        Status::cancelled(format!("Wallet synchronization canceled: {msg}"))
                    } else {
                        Status::unknown(format!("Wallet synchronization stopped: {msg}"))
                    };
                    let _ = sender_arc.send(Err(st));
                }
            },
        )?;

        Ok(Response::new(stream))
    }

    type SpvSyncStream = GuardedStream<pb::SpvSyncResponse>;

    async fn spv_sync(
        &self,
        request: Request<pb::SpvSyncRequest>,
    ) -> Result<Response<Self::SpvSyncStream>, Status> {
        let req = request.into_inner();
        let priv_pass = Zeroizing::new(req.private_passphrase);

        let Some(wallet) = self.ctx.loader.loaded_wallet() else {
            return Err(Status::failed_precondition("Wallet has not been loaded"));
        };
        if wallet.network_backend().is_ok() {
            return Err(Status::failed_precondition(
                "wallet is loaded and already synchronizing",
            ));
        }
        let sync_guard = self.ctx.try_acquire_sync()?;
        if req.discover_accounts && priv_pass.is_empty() {
            return Err(Status::invalid_argument(
                "private passphrase is required for discovering accounts",
            ));
        }

        // Unlock before spv_connect validation to match Spec 20 §5.5.8 step 4 -> step 8 order.
        let wallet_for_unlock = Arc::clone(&wallet);
        let pass_for_unlock = if req.discover_accounts {
            priv_pass.as_slice().to_vec()
        } else {
            Vec::new()
        };
        let unlock_guard = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            TempUnlockGuard::acquire(&wallet_for_unlock, pass_for_unlock)
        })
        .await?;

        let default_port = self.ctx.params.default_port.to_string();
        let mut persistent_peers = Vec::with_capacity(req.spv_connect.len());
        for entry in &req.spv_connect {
            match normalize_spv_address(entry, &default_port) {
                Ok(norm) => persistent_peers.push(norm),
                Err(err) => {
                    unlock_guard.release_async().await;
                    return Err(Status::failed_precondition(format!(
                        "SPV Connect address invalid: {err}"
                    )));
                }
            }
        }

        let unlock_guard = Arc::new(unlock_guard);
        let ctx = Arc::clone(&self.ctx);
        let (sync_parent_ctx, sync_cancel) = self.ctx.parent_ctx.with_cancel();
        sync_guard.register_cancel(sync_cancel);

        let stream = spawn_stream_thread(
            "grpc-spvsync",
            &sync_parent_ctx,
            STREAM_BRIDGE_CAPACITY,
            move |stream_ctx, sender: StreamSender<pb::SpvSyncResponse>| {
                let _sync_guard = sync_guard;
                let _unlock_guard_drop = Arc::clone(&unlock_guard);

                let addr_book = Arc::new(AddrBook::new(
                    ctx.loader.db_dir_path(),
                    ctx.amgr_log.clone(),
                ));
                let lp = LocalPeer::new(
                    wallet.chain_params(),
                    Arc::clone(&addr_book),
                    ctx.peer_log.clone(),
                );
                // Phase 12 OQ4 (a) / Phase 10 OQ3 (a): apply configured DialFn & --spvdisablerelaytx.
                if let Some(ref dial) = ctx.dial_fn {
                    lp.set_dial_fn(Arc::clone(dial), ctx.proxy_enabled);
                }
                if ctx.spv_disable_relay_tx {
                    lp.set_disable_relay_tx(true);
                }

                let syncer = SpvSyncer::new(Arc::clone(&wallet), lp, ctx.spv_sync_log.clone());
                if !persistent_peers.is_empty() {
                    syncer.set_persistent_peers(persistent_peers);
                }
                let mixing_hook: Arc<dyn SpvMixingHook> =
                    Arc::new(WalletSpvMixingHook::new(Arc::clone(&wallet)));
                syncer.set_mixing_hook(Some(mixing_hook));

                let sender_arc = Arc::new(sender);
                let ntfns = build_spv_sync_notifications(Arc::clone(&sender_arc), unlock_guard);
                syncer.set_notifications(Some(ntfns));

                ctx.set_spv_syncer(Some(Arc::downgrade(&syncer)));
                if let Some(ref hook) = ctx.active_sync_hook {
                    hook.set_spv_syncer(Some(Arc::downgrade(&syncer)));
                }
                let res = syncer.run(&stream_ctx);
                ctx.set_spv_syncer(None);
                if let Some(ref hook) = ctx.active_sync_hook {
                    hook.set_spv_syncer(None);
                }

                if let Err(err) = res {
                    let msg = err.render(":: ");
                    let st = if err.is(&purse_ctx::CANCELED) || stream_ctx.is_done() {
                        Status::cancelled(format!("SPV synchronization canceled: {msg}"))
                    } else if msg.contains("context deadline exceeded") {
                        Status::deadline_exceeded(format!(
                            "SPV synchronization deadline exceeded: {msg}"
                        ))
                    } else {
                        translate_error(&err)
                    };
                    let _ = sender_arc.send(Err(st));
                }
            },
        )?;

        Ok(Response::new(stream))
    }
}

fn build_rpc_sync_callbacks(
    sender: Arc<StreamSender<pb::RpcSyncResponse>>,
    unlock_guard: Arc<TempUnlockGuard>,
) -> RpcCallbacks {
    let s1 = Arc::clone(&sender);
    let s2 = Arc::clone(&sender);
    let s3 = Arc::clone(&sender);
    let s4 = Arc::clone(&sender);
    let s5 = Arc::clone(&sender);
    let s6 = Arc::clone(&sender);
    let s7 = Arc::clone(&sender);
    let s8 = Arc::clone(&sender);
    let s9 = Arc::clone(&sender);
    let s10 = Arc::clone(&sender);
    let s11 = Arc::clone(&sender);
    let s12 = sender;

    let unlock_synced = Arc::clone(&unlock_guard);

    RpcCallbacks {
        synced: Some(Arc::new(move |synced| {
            // ADR-0017 S14 / QK-0565: relock on synced even when rescan_point
            // was None and discover_addresses_finished did not fire.
            if synced {
                unlock_synced.fire_now();
            }
            let ty = if synced {
                pb::SyncNotificationType::Synced as i32
            } else {
                pb::SyncNotificationType::Unsynced as i32
            };
            let _ = s1.send(Ok(pb::RpcSyncResponse {
                synced,
                notification_type: ty,
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_started: Some(Arc::new(move || {
            let _ = s2.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersStarted as i32,
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_progress: Some(Arc::new(move |start, end| {
            let _ = s3.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersProgress as i32,
                fetch_missing_cfilters: Some(pb::FetchMissingCFiltersNotification {
                    fetched_cfilters_start_height: start,
                    fetched_cfilters_end_height: end,
                }),
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_finished: Some(Arc::new(move || {
            let _ = s4.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersFinished as i32,
                ..Default::default()
            }));
        })),
        fetch_headers_started: Some(Arc::new(move || {
            let _ = s5.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersStarted as i32,
                ..Default::default()
            }));
        })),
        fetch_headers_progress: Some(Arc::new(move |count, last_time| {
            let _ = s6.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersProgress as i32,
                fetch_headers: Some(pb::FetchHeadersNotification {
                    fetched_headers_count: count,
                    last_header_time: last_time,
                }),
                ..Default::default()
            }));
        })),
        fetch_headers_finished: Some(Arc::new(move || {
            let _ = s7.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersFinished as i32,
                ..Default::default()
            }));
        })),
        discover_addresses_started: Some(Arc::new(move || {
            let _ = s8.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::DiscoverAddressesStarted as i32,
                ..Default::default()
            }));
        })),
        discover_addresses_finished: Some(Arc::new(move || {
            unlock_guard.fire_now();
            let _ = s9.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::DiscoverAddressesFinished as i32,
                ..Default::default()
            }));
        })),
        rescan_started: Some(Arc::new(move || {
            let _ = s10.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::RescanStarted as i32,
                ..Default::default()
            }));
        })),
        rescan_progress: Some(Arc::new(move |through| {
            let _ = s11.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::RescanProgress as i32,
                rescan_progress: Some(pb::RescanProgressNotification {
                    rescanned_through: through,
                }),
                ..Default::default()
            }));
        })),
        rescan_finished: Some(Arc::new(move || {
            let _ = s12.send(Ok(pb::RpcSyncResponse {
                notification_type: pb::SyncNotificationType::RescanFinished as i32,
                ..Default::default()
            }));
        })),
    }
}

fn build_spv_sync_notifications(
    sender: Arc<StreamSender<pb::SpvSyncResponse>>,
    unlock_guard: Arc<TempUnlockGuard>,
) -> SpvNotifications {
    let s1 = Arc::clone(&sender);
    let s2 = Arc::clone(&sender);
    let s3 = Arc::clone(&sender);
    let s4 = Arc::clone(&sender);
    let s5 = Arc::clone(&sender);
    let s6 = Arc::clone(&sender);
    let s7 = Arc::clone(&sender);
    let s8 = Arc::clone(&sender);
    let s9 = Arc::clone(&sender);
    let s10 = Arc::clone(&sender);
    let s11 = Arc::clone(&sender);
    let s12 = Arc::clone(&sender);
    let s13 = Arc::clone(&sender);
    let s14 = sender;

    let unlock_synced = Arc::clone(&unlock_guard);

    SpvNotifications {
        synced: Some(Arc::new(move |synced| {
            // ADR-0017 S14 / QK-0565: relock on synced even when rescan_point
            // was None and discover_addresses_finished did not fire.
            if synced {
                unlock_synced.fire_now();
            }
            let ty = if synced {
                pb::SyncNotificationType::Synced as i32
            } else {
                pb::SyncNotificationType::Unsynced as i32
            };
            let _ = s1.send(Ok(pb::SpvSyncResponse {
                synced,
                notification_type: ty,
                ..Default::default()
            }));
        })),
        peer_connected: Some(Arc::new(move |count, addr| {
            let _ = s2.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::PeerConnected as i32,
                peer_information: Some(pb::PeerNotification {
                    peer_count: count,
                    address: addr.to_string(),
                }),
                ..Default::default()
            }));
        })),
        peer_disconnected: Some(Arc::new(move |count, addr| {
            let _ = s3.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::PeerDisconnected as i32,
                peer_information: Some(pb::PeerNotification {
                    peer_count: count,
                    address: addr.to_string(),
                }),
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_started: Some(Arc::new(move || {
            let _ = s4.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersStarted as i32,
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_progress: Some(Arc::new(move |start, end| {
            let _ = s5.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersProgress as i32,
                fetch_missing_cfilters: Some(pb::FetchMissingCFiltersNotification {
                    fetched_cfilters_start_height: start,
                    fetched_cfilters_end_height: end,
                }),
                ..Default::default()
            }));
        })),
        fetch_missing_cfilters_finished: Some(Arc::new(move || {
            let _ = s6.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedMissingCfiltersFinished as i32,
                ..Default::default()
            }));
        })),
        fetch_headers_started: Some(Arc::new(move || {
            let _ = s7.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersStarted as i32,
                ..Default::default()
            }));
        })),
        fetch_headers_progress: Some(Arc::new(move |height, last_time| {
            let _ = s8.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersProgress as i32,
                fetch_headers: Some(pb::FetchHeadersNotification {
                    fetched_headers_count: height,
                    last_header_time: last_time,
                }),
                ..Default::default()
            }));
        })),
        fetch_headers_finished: Some(Arc::new(move || {
            let _ = s9.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::FetchedHeadersFinished as i32,
                ..Default::default()
            }));
        })),
        discover_addresses_started: Some(Arc::new(move || {
            let _ = s10.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::DiscoverAddressesStarted as i32,
                ..Default::default()
            }));
        })),
        discover_addresses_finished: Some(Arc::new(move || {
            unlock_guard.fire_now();
            let _ = s11.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::DiscoverAddressesFinished as i32,
                ..Default::default()
            }));
        })),
        rescan_started: Some(Arc::new(move || {
            let _ = s12.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::RescanStarted as i32,
                ..Default::default()
            }));
        })),
        rescan_progress: Some(Arc::new(move |through| {
            let _ = s13.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::RescanProgress as i32,
                rescan_progress: Some(pb::RescanProgressNotification {
                    rescanned_through: through,
                }),
                ..Default::default()
            }));
        })),
        rescan_finished: Some(Arc::new(move || {
            let _ = s14.send(Ok(pb::SpvSyncResponse {
                notification_type: pb::SyncNotificationType::RescanFinished as i32,
                ..Default::default()
            }));
        })),
        mempool_txs: None,
        tip_changed: None,
    }
}

// ---------------------------------------------------------------------------
// AccountMixerService (spec 20 §5.6)
// ---------------------------------------------------------------------------

/// `walletrpc.AccountMixerService` implementation (gated by readiness).
#[derive(Clone)]
pub struct AccountMixerServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl AccountMixerServiceImpl {
    /// Creates an [`AccountMixerServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::account_mixer_service_server::AccountMixerService for AccountMixerServiceImpl {
    type RunAccountMixerStream = GuardedStream<pb::RunAccountMixerResponse>;

    async fn run_account_mixer(
        &self,
        request: Request<pb::RunAccountMixerRequest>,
    ) -> Result<Response<Self::RunAccountMixerStream>, Status> {
        let req = request.into_inner();
        let wallet = self.ctx.require_wallet("walletrpc.AccountMixerService")?;
        let pass_for_tb = Zeroizing::new(req.passphrase.clone());
        let pass_for_unlock = req.passphrase;

        // Pre-stream unlock matching Spec 20 §5.6 step 2 (and OQ4 (a) Q5: tb.Run unlocks
        // without timeout so wallet stays unlocked after exit).
        let wallet_u = Arc::clone(&wallet);
        let unlock_guard = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            TempUnlockGuard::acquire(&wallet_u, pass_for_unlock)
        })
        .await?;

        let tb_cfg = TicketBuyerConfig {
            mixing: true,
            mixed_account: req.mixed_account,
            mixed_account_branch: req.mixed_account_branch,
            change_account: req.change_account,
            buy_tickets: false,
            mix_change: true,
            ..TicketBuyerConfig::default()
        };
        let mixed_account = req.mixed_account;
        let tkby_log = self.ctx.tkby_log.clone();

        let stream = spawn_stream_thread(
            "grpc-account-mixer",
            &self.ctx.parent_ctx,
            1,
            move |stream_ctx, sender: StreamSender<pb::RunAccountMixerResponse>| {
                let _unlock_guard = unlock_guard;
                let tb = TB::new(wallet, tb_cfg).with_logger(tkby_log);
                if let Err(err) = tb.run(&stream_ctx, pass_for_tb.as_slice()) {
                    let st = if stream_ctx.is_done() {
                        Status::cancelled(format!(
                            "AccountMixer instance canceled, account number: {mixed_account}"
                        ))
                    } else {
                        Status::unknown(format!(
                            "AccountMixer instance errored: {}",
                            err.render(":: ")
                        ))
                    };
                    let _ = sender.send(Err(st));
                }
            },
        )?;
        Ok(Response::new(stream))
    }
}

// ---------------------------------------------------------------------------
// TicketBuyerService (spec 20 §5.7)
// ---------------------------------------------------------------------------

/// `walletrpc.TicketBuyerService` implementation (gated by readiness).
#[derive(Clone)]
pub struct TicketBuyerServiceImpl {
    ctx: Arc<GrpcServiceContext>,
}

impl TicketBuyerServiceImpl {
    /// Creates a [`TicketBuyerServiceImpl`].
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl pb::ticket_buyer_service_server::TicketBuyerService for TicketBuyerServiceImpl {
    type RunTicketBuyerStream = GuardedStream<pb::RunTicketBuyerResponse>;

    async fn run_ticket_buyer(
        &self,
        request: Request<pb::RunTicketBuyerRequest>,
    ) -> Result<Response<Self::RunTicketBuyerStream>, Status> {
        let req = request.into_inner();
        let wallet = self.ctx.require_wallet("walletrpc.TicketBuyerService")?;
        let pass_for_tb = Zeroizing::new(req.passphrase.clone());
        let pass_for_unlock = req.passphrase;
        let account = req.account;

        // Exact validation order of Spec 20 §5.7 steps 1–5 on blocking thread before headers.
        let wallet_v = Arc::clone(&wallet);
        let (tb_cfg, unlock_guard) = run_blocking(&self.ctx.parent_ctx, move |_rpc_ctx| {
            // Step 1: VSP client.
            let vsp_client = if !req.vsp_host.is_empty() || !req.vsp_pubkey.is_empty() {
                let vcfg = VspClientConfig {
                    url: req.vsp_host,
                    pub_key: req.vsp_pubkey,
                    policy: VspPolicy {
                        max_fee: wallet_v.vsp_max_fee(),
                        fee_acct: req.account,
                        change_acct: req.account,
                    },
                };
                let client = wallet_v.vsp(vcfg).map_err(|err| {
                    Status::invalid_argument(format!(
                        "VSP client failed to start. Error: {}",
                        err.render(":: ")
                    ))
                })?;
                Some(client)
            } else {
                None
            };

            // Step 2: balance_to_maintain >= 0.
            if req.balance_to_maintain < 0 {
                return Err(Status::invalid_argument(
                    "Negative balance to maintain given",
                ));
            }

            // Step 3: mixing accounts & branch validation when enable_mixing is set.
            let (mixed_account, mixed_account_branch, ticket_split_account, mix_change) =
                if req.enable_mixing {
                    wallet_v.account_name(req.mixed_account).map_err(|err| {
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
                    wallet_v
                        .account_name(req.mixed_split_account)
                        .map_err(|err| {
                            Status::invalid_argument(format!(
                                "Mixing requested, but error on mixedSplitAccount: {}",
                                err.render(":: ")
                            ))
                        })?;
                    wallet_v.account_name(req.change_account).map_err(|err| {
                        Status::invalid_argument(format!(
                            "Mixing requested, but error on changeAccount: {}",
                            err.render(":: ")
                        ))
                    })?;
                    (
                        req.mixed_account,
                        req.mixed_account_branch,
                        req.mixed_split_account,
                        true,
                    )
                } else {
                    (0, 0, 0, false)
                };

            // Step 5: passphrase unlock.
            let unlock_guard = TempUnlockGuard::acquire(&wallet_v, pass_for_unlock)?;

            let cfg = TicketBuyerConfig {
                buy_tickets: true,
                account: req.account,
                voting_account: req.voting_account,
                maintain: Amount(req.balance_to_maintain),
                vsp: vsp_client,
                mixing: req.enable_mixing,
                mixed_account,
                mix_change,
                change_account: req.change_account,
                mixed_account_branch,
                ticket_split_account,
                limit: i64::from(req.limit),
            };
            Ok((cfg, unlock_guard))
        })
        .await?;

        let tkby_log = self.ctx.tkby_log.clone();
        let stream = spawn_stream_thread(
            "grpc-ticket-buyer",
            &self.ctx.parent_ctx,
            1,
            move |stream_ctx, sender: StreamSender<pb::RunTicketBuyerResponse>| {
                let _unlock_guard = unlock_guard;
                let tb = TB::new(wallet, tb_cfg).with_logger(tkby_log);
                if let Err(err) = tb.run(&stream_ctx, pass_for_tb.as_slice()) {
                    let st = if stream_ctx.is_done() {
                        Status::cancelled(format!(
                            "TicketBuyer instance canceled, account number: {account}"
                        ))
                    } else {
                        Status::unknown(format!(
                            "TicketBuyer instance errored: {}",
                            err.render(":: ")
                        ))
                    };
                    let _ = sender.send(Err(st));
                }
            },
        )?;
        Ok(Response::new(stream))
    }
}

/// Ensures `service_not_ready` import stays used for re-exports / readability.
#[allow(dead_code)]
fn _keep_service_not_ready(s: &str) -> Status {
    service_not_ready(s)
}
