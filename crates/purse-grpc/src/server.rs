// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Confined `tokio` + `hyper` HTTP/2 + `tonic` gRPC server listener
//! (ADR-0004, ADR-0008, spec 19 §4.1 & §5.1, spec 20 §5.1, Phase 12 OQ1–OQ3).

use std::future::Future;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use dcroxide_chaincfg::Params;
use http::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use purse_ctx::Ctx;
use purse_loader::Loader;
use purse_logging::SubsystemLogger;
use purse_walletrpc as pb;
use tokio::sync::{Semaphore, watch};
use tonic::body::Body as TonicBody;
use tonic::{Request as TonicRequest, Response as TonicResponse, Status};
use tower_service::Service;

use crate::errors::{MAX_RECV_MESSAGE_SIZE, MAX_SEND_MESSAGE_SIZE};
use crate::parity::{GrpcParityService, ServiceReadiness};
use crate::services_aux::{
    AgendaServiceImpl, DecodeMessageServiceImpl, MessageVerificationServiceImpl,
    NetworkServiceImpl, SeedServiceImpl, VotingServiceImpl,
};
use crate::services_loader::{
    AccountMixerServiceImpl, TicketBuyerServiceImpl, WalletLoaderServiceImpl,
};
use crate::services_wallet::WalletServiceImpl;
use crate::state::GrpcServiceContext;
use crate::tls::GrpcTlsConfig;

/// Reported gRPC API semantic version (`internal/rpc/rpcserver/version.go`,
/// spec 19 §5.5, Phase 12 OQ6 (a)).
pub const GRPC_API_VERSION_STRING: &str = "10.0.0";
/// Reported gRPC API major version (`10`).
pub const GRPC_API_MAJOR: u32 = 10;
/// Reported gRPC API minor version (`0`).
pub const GRPC_API_MINOR: u32 = 0;
/// Reported gRPC API patch version (`0`).
pub const GRPC_API_PATCH: u32 = 0;

/// Configuration for [`GrpcServer`] (ADR-0004 defaults).
#[derive(Clone)]
pub struct GrpcServerConfig {
    /// Active network parameters.
    pub params: Params,
    /// Built Go-compatible mTLS configuration (`dcroxide-gotls`).
    pub tls: GrpcTlsConfig,
    /// `tokio` runtime worker threads confined to this gRPC listener.
    pub worker_threads: usize,
    /// Maximum simultaneous TCP connections (ADR-0004: 1,024).
    pub max_connections: usize,
    /// Maximum simultaneous in-progress TLS handshakes (ADR-0004: 128).
    pub max_handshakes: usize,
    /// Advertised HTTP/2 `SETTINGS_MAX_CONCURRENT_STREAMS` (ADR-0004: 4,096).
    pub max_concurrent_streams: u32,
    /// Maximum simultaneous in-flight handler calls per connection (ADR-0004: 64).
    pub max_handlers_per_conn: usize,
    /// Absolute deadline for TLS handshake completion (ADR-0004 / grpc-go: 120 s).
    pub handshake_timeout: Duration,
    /// Enable hyper adaptive HTTP/2 flow-control windows (ADR-0004 Q6: on).
    pub adaptive_window: bool,
    /// Server-initiated HTTP/2 keepalive PING idle interval (grpc-go: 2 h).
    pub keep_alive_interval: Duration,
    /// Server-initiated HTTP/2 keepalive PING timeout (grpc-go: 20 s).
    pub keep_alive_timeout: Duration,
    /// Optional `GRPC` subsystem logger for interceptor debug/error lines.
    pub grpc_logger: Option<SubsystemLogger>,
    /// Optional `DCRW` subsystem logger for listener lifecycle lines.
    pub daemon_logger: Option<SubsystemLogger>,
}

impl GrpcServerConfig {
    /// Constructs a [`GrpcServerConfig`] with ADR-0004 defaults for `params`
    /// and `tls`.
    #[must_use]
    pub fn new(params: Params, tls: GrpcTlsConfig) -> Self {
        Self {
            params,
            tls,
            worker_threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            max_connections: 1_024,
            max_handshakes: 128,
            max_concurrent_streams: 4_096,
            max_handlers_per_conn: 64,
            handshake_timeout: Duration::from_secs(120),
            adaptive_window: true,
            keep_alive_interval: Duration::from_secs(2 * 3600),
            keep_alive_timeout: Duration::from_secs(20),
            grpc_logger: None,
            daemon_logger: None,
        }
    }
}

/// Loader-backed readiness gate (Phase 12 OQ3 (a): `CloseWallet` revokes
/// readiness for the 5 wallet-dependent services and reload rebinds them).
pub struct LoaderReadiness {
    loader: Arc<Loader>,
}

impl LoaderReadiness {
    /// Wraps `loader`.
    #[must_use]
    pub fn new(loader: Arc<Loader>) -> Self {
        Self { loader }
    }
}

impl ServiceReadiness for LoaderReadiness {
    fn is_ready(&self, full_service: &str) -> bool {
        match full_service {
            "walletrpc.WalletService"
            | "walletrpc.AccountMixerService"
            | "walletrpc.TicketBuyerService"
            | "walletrpc.VotingService"
            | "walletrpc.NetworkService" => self.loader.loaded_wallet().is_some(),
            _ => true,
        }
    }
}

/// `walletrpc.VersionService` implementation (`internal/rpc/rpcserver/server.go:344-350`,
/// spec 19 §5.5).
#[derive(Debug, Default, Clone, Copy)]
pub struct VersionServiceImpl;

#[tonic::async_trait]
impl pb::version_service_server::VersionService for VersionServiceImpl {
    async fn version(
        &self,
        _request: TonicRequest<pb::VersionRequest>,
    ) -> Result<TonicResponse<pb::VersionResponse>, Status> {
        Ok(TonicResponse::new(pb::VersionResponse {
            version_string: GRPC_API_VERSION_STRING.to_string(),
            major: GRPC_API_MAJOR,
            minor: GRPC_API_MINOR,
            patch: GRPC_API_PATCH,
            prerelease: String::new(),
            build_metadata: String::new(),
        }))
    }
}

#[derive(Clone)]
struct WiredServices {
    wallet: pb::wallet_service_server::WalletServiceServer<WalletServiceImpl>,
    wallet_loader:
        pb::wallet_loader_service_server::WalletLoaderServiceServer<WalletLoaderServiceImpl>,
    seed: pb::seed_service_server::SeedServiceServer<SeedServiceImpl>,
    account_mixer:
        pb::account_mixer_service_server::AccountMixerServiceServer<AccountMixerServiceImpl>,
    ticket_buyer: pb::ticket_buyer_service_server::TicketBuyerServiceServer<TicketBuyerServiceImpl>,
    agenda: pb::agenda_service_server::AgendaServiceServer<AgendaServiceImpl>,
    voting: pb::voting_service_server::VotingServiceServer<VotingServiceImpl>,
    message_verification: pb::message_verification_service_server::MessageVerificationServiceServer<
        MessageVerificationServiceImpl,
    >,
    decode_message:
        pb::decode_message_service_server::DecodeMessageServiceServer<DecodeMessageServiceImpl>,
    network: pb::network_service_server::NetworkServiceServer<NetworkServiceImpl>,
}

/// Router multiplexing all 11 `walletrpc` services on one HTTP/2 connection.
#[derive(Clone)]
pub struct GrpcRouter {
    version: pb::version_service_server::VersionServiceServer<VersionServiceImpl>,
    wired: Option<WiredServices>,
}

impl GrpcRouter {
    /// Builds a [`GrpcRouter`] with `VersionService` active only (for
    /// transport-level unit tests without a wallet loader).
    #[must_use]
    pub fn new_minimal() -> Self {
        let version = pb::version_service_server::VersionServiceServer::new(VersionServiceImpl)
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE);
        Self {
            version,
            wired: None,
        }
    }

    /// Builds a [`GrpcRouter`] wired to `ctx` with `VersionService` and all
    /// implemented `walletrpc` services.
    #[must_use]
    pub fn new(ctx: Arc<GrpcServiceContext>) -> Self {
        let version = pb::version_service_server::VersionServiceServer::new(VersionServiceImpl)
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE);
        let wired = WiredServices {
            wallet: pb::wallet_service_server::WalletServiceServer::new(WalletServiceImpl::new(
                Arc::clone(&ctx),
            ))
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            wallet_loader: pb::wallet_loader_service_server::WalletLoaderServiceServer::new(
                WalletLoaderServiceImpl::new(Arc::clone(&ctx)),
            )
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            seed: pb::seed_service_server::SeedServiceServer::new(SeedServiceImpl)
                .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            account_mixer: pb::account_mixer_service_server::AccountMixerServiceServer::new(
                AccountMixerServiceImpl::new(Arc::clone(&ctx)),
            )
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            ticket_buyer: pb::ticket_buyer_service_server::TicketBuyerServiceServer::new(
                TicketBuyerServiceImpl::new(Arc::clone(&ctx)),
            )
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            agenda: pb::agenda_service_server::AgendaServiceServer::new(AgendaServiceImpl::new(
                Arc::clone(&ctx),
            ))
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            voting: pb::voting_service_server::VotingServiceServer::new(VotingServiceImpl::new(
                Arc::clone(&ctx),
            ))
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            message_verification:
                pb::message_verification_service_server::MessageVerificationServiceServer::new(
                    MessageVerificationServiceImpl::new(Arc::clone(&ctx)),
                )
                .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            decode_message: pb::decode_message_service_server::DecodeMessageServiceServer::new(
                DecodeMessageServiceImpl::new(Arc::clone(&ctx)),
            )
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
            network: pb::network_service_server::NetworkServiceServer::new(
                NetworkServiceImpl::new(ctx),
            )
            .max_decoding_message_size(MAX_RECV_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_SEND_MESSAGE_SIZE),
        };
        Self {
            version,
            wired: Some(wired),
        }
    }
}

fn dispatch_service<S>(
    mut svc: S,
    req: Request<TonicBody>,
) -> Pin<Box<dyn Future<Output = Result<Response<TonicBody>, std::convert::Infallible>> + Send>>
where
    S: Service<
            Request<TonicBody>,
            Response = Response<TonicBody>,
            Error = std::convert::Infallible,
        > + Send
        + 'static,
    S::Future: Send,
{
    Box::pin(async move {
        let _ = std::future::poll_fn(|cx| Service::<Request<TonicBody>>::poll_ready(&mut svc, cx))
            .await;
        Service::<Request<TonicBody>>::call(&mut svc, req).await
    })
}

impl Service<Request<TonicBody>> for GrpcRouter {
    type Response = Response<TonicBody>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<TonicBody>) -> Self::Future {
        let path = req.uri().path();
        if path.starts_with("/walletrpc.VersionService/") {
            return dispatch_service(self.version.clone(), req);
        }
        if let Some(ref wired) = self.wired {
            if path.starts_with("/walletrpc.WalletService/") {
                return dispatch_service(wired.wallet.clone(), req);
            }
            if path.starts_with("/walletrpc.WalletLoaderService/") {
                return dispatch_service(wired.wallet_loader.clone(), req);
            }
            if path.starts_with("/walletrpc.SeedService/") {
                return dispatch_service(wired.seed.clone(), req);
            }
            if path.starts_with("/walletrpc.AccountMixerService/") {
                return dispatch_service(wired.account_mixer.clone(), req);
            }
            if path.starts_with("/walletrpc.TicketBuyerService/") {
                return dispatch_service(wired.ticket_buyer.clone(), req);
            }
            if path.starts_with("/walletrpc.AgendaService/") {
                return dispatch_service(wired.agenda.clone(), req);
            }
            if path.starts_with("/walletrpc.VotingService/") {
                return dispatch_service(wired.voting.clone(), req);
            }
            if path.starts_with("/walletrpc.MessageVerificationService/") {
                return dispatch_service(wired.message_verification.clone(), req);
            }
            if path.starts_with("/walletrpc.DecodeMessageService/") {
                return dispatch_service(wired.decode_message.clone(), req);
            }
            if path.starts_with("/walletrpc.NetworkService/") {
                return dispatch_service(wired.network.clone(), req);
            }
        }
        let method = path.rsplit('/').next().unwrap_or("");
        let status = Status::unimplemented(format!("method {method} not implemented"));
        Box::pin(async move { Ok(status.into_http()) })
    }
}

/// Running gRPC server owning its confined `tokio` runtime (ADR-0004).
pub struct GrpcServer {
    listen_addrs: Vec<SocketAddr>,
    shutdown_tx: Option<watch::Sender<bool>>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl GrpcServer {
    /// Starts serving `router` on every pre-bound `TcpListener` in `listeners`
    /// over Go-compatible mTLS and HTTP/2.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if `listeners` is empty, non-blocking mode fails,
    /// or the confined `tokio` runtime cannot be created.
    pub fn start(
        _ctx: Ctx,
        cfg: GrpcServerConfig,
        readiness: Arc<dyn ServiceReadiness>,
        router: GrpcRouter,
        listeners: Vec<TcpListener>,
    ) -> io::Result<Self> {
        if listeners.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "failed to create listeners for RPC server",
            ));
        }

        let mut listen_addrs = Vec::with_capacity(listeners.len());
        for lis in &listeners {
            lis.set_nonblocking(true)?;
            listen_addrs.push(lis.local_addr()?);
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(cfg.worker_threads.max(1))
            .thread_name("purse-grpc")
            .enable_all()
            .build()?;

        let mut tokio_listeners = Vec::with_capacity(listeners.len());
        {
            let _guard = runtime.enter();
            for lis in listeners {
                tokio_listeners.push(tokio::net::TcpListener::from_std(lis)?);
            }
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let conn_sem = Arc::new(Semaphore::new(cfg.max_connections.max(1)));
        let handshake_sem = Arc::new(Semaphore::new(cfg.max_handshakes.max(1)));

        let mut h2 = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
        h2.timer(TokioTimer::new())
            .max_concurrent_streams(cfg.max_concurrent_streams)
            .initial_stream_window_size(65_535)
            .initial_connection_window_size(65_535)
            .adaptive_window(cfg.adaptive_window)
            .max_frame_size(16_384)
            .max_header_list_size(16 << 20)
            .keep_alive_interval(cfg.keep_alive_interval)
            .keep_alive_timeout(cfg.keep_alive_timeout)
            .auto_date_header(false);
        let h2 = Arc::new(h2);

        for listener in tokio_listeners {
            let tls = cfg.tls.clone();
            let readiness = Arc::clone(&readiness);
            let router = router.clone();
            let h2 = Arc::clone(&h2);
            let conn_sem = Arc::clone(&conn_sem);
            let handshake_sem = Arc::clone(&handshake_sem);
            let mut shutdown_rx = shutdown_rx.clone();
            let handshake_timeout = cfg.handshake_timeout;
            let max_handlers_per_conn = cfg.max_handlers_per_conn;
            let grpc_logger = cfg.grpc_logger.clone();
            let daemon_logger = cfg.daemon_logger.clone();

            runtime.spawn(async move {
                loop {
                    let accepted = tokio::select! {
                        biased;
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                            continue;
                        }
                        res = listener.accept() => res,
                    };

                    let (tcp, peer_addr) = match accepted {
                        Ok(pair) => pair,
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                            continue;
                        }
                    };

                    // Bounded connection and handshake admission (ADR-0004).
                    let Ok(conn_permit) = Arc::clone(&conn_sem).try_acquire_owned() else {
                        drop(tcp);
                        continue;
                    };
                    let Ok(hs_permit) = Arc::clone(&handshake_sem).try_acquire_owned() else {
                        drop(tcp);
                        continue;
                    };

                    let tls = tls.clone();
                    let readiness = Arc::clone(&readiness);
                    let router = router.clone();
                    let h2 = Arc::clone(&h2);
                    let mut conn_shutdown = shutdown_rx.clone();
                    let grpc_logger = grpc_logger.clone();
                    let daemon_logger = daemon_logger.clone();

                    tokio::spawn(async move {
                        let _conn_permit = conn_permit;
                        let _ = tcp.set_nodelay(true);
                        let tls_stream = match tls.accept(tcp, handshake_timeout).await {
                            Ok(stream) => stream,
                            Err(_) => return,
                        };
                        drop(hs_permit);

                        let parity = GrpcParityService::new(
                            router,
                            peer_addr,
                            readiness,
                            max_handlers_per_conn,
                            grpc_logger,
                        );
                        let svc = TowerToHyperService::new(parity);
                        let conn = h2.serve_connection(TokioIo::new(tls_stream), svc);
                        tokio::pin!(conn);

                        let res = tokio::select! {
                            r = &mut conn => r,
                            _ = conn_shutdown.changed() => {
                                conn.as_mut().graceful_shutdown();
                                tokio::time::timeout(Duration::from_secs(2), conn)
                                    .await
                                    .unwrap_or(Ok(()))
                            }
                        };
                        if let Err(err) = res
                            && let Some(ref log) = daemon_logger
                        {
                            log.trace(&format!("Finished serving gRPC: {err}"));
                        }
                    });
                }
            });
        }

        Ok(Self {
            listen_addrs,
            shutdown_tx: Some(shutdown_tx),
            runtime: Some(runtime),
        })
    }

    /// Returns the bound local socket addresses in listener order.
    #[must_use]
    pub fn listen_addrs(&self) -> &[SocketAddr] {
        &self.listen_addrs
    }

    /// Initiates graceful shutdown and waits up to 2 seconds for active
    /// connections to drain before shutting down the confined runtime.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for GrpcServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
