// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! gRPC wire-parity layer, `ServiceReady` gate, `GRPC` interceptor logging,
//! `grpc-timeout` enforcement, and per-connection handler capping
//! (ADR-0004, spec 19 §4.1 & §5.2, spec 20 §5.1–§5.2 & Q40, Phase 12 OQ2 (a)).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, header};
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt;
use purse_logging::SubsystemLogger;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tonic::body::Body as TonicBody;
use tonic::{Code, Status};
use tower_service::Service;

use crate::errors::{
    MAX_RECV_MESSAGE_SIZE, MAX_SEND_MESSAGE_SIZE, format_grpc_status, go_quote, service_not_ready,
};

/// Classification of a known `walletrpc` method path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodLookup {
    /// Known service and method.
    Known {
        /// Fully-qualified service name (e.g. `walletrpc.WalletService`).
        service: &'static str,
        /// Whether this RPC is server-streaming or bidirectional.
        streaming: bool,
        /// Whether this service requires a loaded wallet (`ServiceReady`).
        gated: bool,
    },
    /// Path does not have the `/<service>/<method>` structure (spec 20 Q40).
    MalformedPath,
    /// Service is not registered.
    UnknownService,
    /// Service is registered, method is not.
    UnknownMethod,
}

/// Validates and classifies a raw HTTP/2 `:path` against the 11 registered
/// `walletrpc` services and 88 methods (spec 19 §3.1, spec 20 §3.1 & Q40).
#[must_use]
pub fn classify_method_path(path: &str) -> (MethodLookup, &str, &str) {
    let Some(rest) = path.strip_prefix('/') else {
        return (MethodLookup::MalformedPath, "", "");
    };
    let Some((svc, method)) = rest.split_once('/') else {
        return (MethodLookup::MalformedPath, "", "");
    };
    if svc.is_empty() || method.is_empty() || method.contains('/') {
        return (MethodLookup::MalformedPath, svc, method);
    }

    let Some((canon_svc, gated, methods)) = service_methods(svc) else {
        return (MethodLookup::UnknownService, svc, method);
    };

    for &(name, streaming) in methods {
        if name == method {
            return (
                MethodLookup::Known {
                    service: canon_svc,
                    streaming,
                    gated,
                },
                canon_svc,
                method,
            );
        }
    }
    (MethodLookup::UnknownMethod, canon_svc, method)
}

#[allow(clippy::type_complexity)]
fn service_methods(svc: &str) -> Option<(&'static str, bool, &'static [(&'static str, bool)])> {
    match svc {
        "walletrpc.VersionService" => {
            Some(("walletrpc.VersionService", false, &[("Version", false)]))
        }
        "walletrpc.WalletService" => Some((
            "walletrpc.WalletService",
            true,
            &[
                ("Ping", false),
                ("Network", false),
                ("CoinType", false),
                ("AccountNumber", false),
                ("Accounts", false),
                ("Address", false),
                ("Balance", false),
                ("GetTransaction", false),
                ("GetTransactions", true),
                ("GetTicket", false),
                ("GetTickets", true),
                ("TicketPrice", false),
                ("StakeInfo", false),
                ("BlockInfo", false),
                ("ChangePassphrase", false),
                ("RenameAccount", false),
                ("Rescan", true),
                ("NextAccount", false),
                ("NextAddress", false),
                ("ImportPrivateKey", false),
                ("ImportExtendedPublicKey", false),
                ("ImportVotingAccountFromSeed", false),
                ("ImportScript", false),
                ("DumpPrivateKey", false),
                ("BirthBlock", false),
                ("FundTransaction", false),
                ("UnspentOutputs", true),
                ("ConstructTransaction", false),
                ("SignTransaction", false),
                ("SignTransactions", false),
                ("CreateSignature", false),
                ("PublishTransaction", false),
                ("PublishUnminedTransactions", false),
                ("PurchaseTickets", false),
                ("LoadActiveDataFilters", false),
                ("SignMessage", false),
                ("SignMessages", false),
                ("TransactionNotifications", true),
                ("AccountNotifications", true),
                ("ConfirmationNotifications", true),
                ("ValidateAddress", false),
                ("CommittedTickets", false),
                ("GetAccountExtendedPubKey", false),
                ("GetAccountExtendedPrivKey", false),
                ("BestBlock", false),
                ("SweepAccount", false),
                ("AbandonTransaction", false),
                ("SignHashes", false),
                ("Spender", false),
                ("GetCFilters", true),
                ("GetCoinjoinOutputspByAcct", false),
                ("SetAccountPassphrase", false),
                ("UnlockAccount", false),
                ("LockAccount", false),
                ("AccountUnlocked", false),
                ("UnlockWallet", false),
                ("LockWallet", false),
                ("GetPeerInfo", false),
                ("SyncVSPFailedTickets", false),
                ("GetVSPTicketsByFeeStatus", false),
                ("ProcessManagedTickets", false),
                ("ProcessUnmanagedTickets", false),
                ("SetVspdVoteChoices", false),
                ("GetTrackedVSPTickets", false),
                ("DiscoverUsage", false),
            ],
        )),
        "walletrpc.WalletLoaderService" => Some((
            "walletrpc.WalletLoaderService",
            false,
            &[
                ("WalletExists", false),
                ("CreateWallet", false),
                ("CreateWatchingOnlyWallet", false),
                ("OpenWallet", false),
                ("CloseWallet", false),
                ("RescanPoint", false),
                ("RpcSync", true),
                ("SpvSync", true),
            ],
        )),
        "walletrpc.SeedService" => Some((
            "walletrpc.SeedService",
            false,
            &[("GenerateRandomSeed", false), ("DecodeSeed", false)],
        )),
        "walletrpc.AccountMixerService" => Some((
            "walletrpc.AccountMixerService",
            true,
            &[("RunAccountMixer", true)],
        )),
        "walletrpc.TicketBuyerService" => Some((
            "walletrpc.TicketBuyerService",
            true,
            &[("RunTicketBuyer", true)],
        )),
        "walletrpc.AgendaService" => {
            Some(("walletrpc.AgendaService", false, &[("Agendas", false)]))
        }
        "walletrpc.VotingService" => Some((
            "walletrpc.VotingService",
            true,
            &[
                ("VoteChoices", false),
                ("SetVoteChoices", false),
                ("TSpendPolicies", false),
                ("SetTSpendPolicy", false),
                ("TreasuryPolicies", false),
                ("SetTreasuryPolicy", false),
            ],
        )),
        "walletrpc.MessageVerificationService" => Some((
            "walletrpc.MessageVerificationService",
            false,
            &[("VerifyMessage", false)],
        )),
        "walletrpc.DecodeMessageService" => Some((
            "walletrpc.DecodeMessageService",
            false,
            &[("DecodeRawTransaction", false)],
        )),
        "walletrpc.NetworkService" => {
            Some(("walletrpc.NetworkService", true, &[("GetRawBlock", false)]))
        }
        _ => None,
    }
}

/// Parses a gRPC `grpc-timeout` header value (`<digits><unit>` where unit is
/// `H`, `M`, `S`, `m`, `u`, or `n`, per gRPC over HTTP/2 spec).
///
/// # Errors
///
/// Returns `Err` if the syntax is invalid or the integer overflows.
pub fn parse_grpc_timeout(raw: &str) -> Result<Duration, String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 {
        return Err(format!("timeout {raw:?} is too short"));
    }
    let unit_byte = *bytes.last().expect("len >= 2");
    if !unit_byte.is_ascii() {
        return Err(format!("invalid timeout unit in {raw:?}"));
    }
    let (digits, unit) = raw.split_at(bytes.len().saturating_sub(1));
    if digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid timeout digits in {raw:?}"));
    }
    let val: u64 = digits
        .parse()
        .map_err(|err| format!("parse timeout {raw:?}: {err}"))?;
    let dur = match unit {
        "H" => Duration::from_secs(val.saturating_mul(3600)),
        "M" => Duration::from_secs(val.saturating_mul(60)),
        "S" => Duration::from_secs(val),
        "m" => Duration::from_millis(val),
        "u" => Duration::from_micros(val),
        "n" => Duration::from_nanos(val),
        _ => return Err(format!("invalid timeout unit {unit:?}")),
    };
    Ok(dur)
}

/// Readiness oracle queried by [`GrpcParityService`] for gated services.
pub trait ServiceReadiness: Send + Sync {
    /// Returns `true` when `full_service` is ready to handle RPCs.
    fn is_ready(&self, full_service: &str) -> bool;
}

/// Per-connection Tower service wrapping the inner gRPC router with grpc-go's
/// observable wire behaviors (OQ2 (a), ADR-0004, spec 19 §5.2).
pub struct GrpcParityService<S> {
    inner: S,
    peer_addr: SocketAddr,
    readiness: Arc<dyn ServiceReadiness>,
    handler_sem: Arc<Semaphore>,
    logger: Option<SubsystemLogger>,
}

impl<S: Clone> Clone for GrpcParityService<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            peer_addr: self.peer_addr,
            readiness: Arc::clone(&self.readiness),
            handler_sem: Arc::clone(&self.handler_sem),
            logger: self.logger.clone(),
        }
    }
}

impl<S> GrpcParityService<S> {
    /// Wraps `inner` for one accepted HTTP/2 connection from `peer_addr`.
    pub fn new(
        inner: S,
        peer_addr: SocketAddr,
        readiness: Arc<dyn ServiceReadiness>,
        max_handlers_per_conn: usize,
        logger: Option<SubsystemLogger>,
    ) -> Self {
        Self {
            inner,
            peer_addr,
            readiness,
            handler_sem: Arc::new(Semaphore::new(max_handlers_per_conn.max(1))),
            logger,
        }
    }
}

/// Response body that rewrites tonic's oversize `OutOfRange` status to
/// grpc-go's `ResourceExhausted`, enforces `grpc-timeout` across streaming
/// response lifetimes, and logs completed stream errors.
pub struct ParityBody {
    inner: TonicBody,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    logger: Option<SubsystemLogger>,
    full_method: String,
    peer_addr: SocketAddr,
    streaming: bool,
    logged_error: bool,
    _permit: Option<OwnedSemaphorePermit>,
}

impl ParityBody {
    fn from_status(status: Status, content_type: HeaderValue) -> Response<Self> {
        let mut resp = status.into_http();
        resp.headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
        resp.map(|body| Self {
            inner: body,
            deadline: None,
            logger: None,
            full_method: String::new(),
            peer_addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            streaming: false,
            logged_error: true,
            _permit: None,
        })
    }

    fn deadline_exceeded_response(
        logger: Option<&SubsystemLogger>,
        streaming: bool,
        full_method: &str,
        peer_addr: SocketAddr,
        content_type: HeaderValue,
    ) -> Response<Self> {
        let status = Status::deadline_exceeded("context deadline exceeded");
        if let Some(log) = logger {
            let kind = if streaming { "Streaming" } else { "Unary" };
            log.error(&format!(
                "{kind} method {full_method} invoked by {peer_addr} errored: {}",
                format_grpc_status(&status)
            ));
        }
        Self::from_status(status, content_type)
    }

    fn rewrite_trailers(&mut self, trailers: &mut HeaderMap) {
        let Some(code_val) = trailers.get("grpc-status").and_then(|v| v.to_str().ok()) else {
            return;
        };
        let Ok(code_num) = code_val.parse::<i32>() else {
            return;
        };
        let mut code = Code::from(code_num);
        let raw_msg = trailers
            .get("grpc-message")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        // Rewrite tonic's OutOfRange oversize message to grpc-go's ResourceExhausted.
        if code == Code::OutOfRange
            && let Some(new_msg) = rewrite_tonic_oversize_msg(&raw_msg)
        {
            code = Code::ResourceExhausted;
            trailers.insert("grpc-status", HeaderValue::from_static("8"));
            if let Ok(encoded) = HeaderValue::from_str(&percent_encode_grpc_msg(&new_msg)) {
                trailers.insert("grpc-message", encoded);
            }
        }

        if code != Code::Ok && !self.logged_error {
            self.logged_error = true;
            if let Some(ref log) = self.logger {
                let decoded = percent_decode_grpc_msg(
                    trailers
                        .get("grpc-message")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(""),
                );
                let redacted = redact_grpc_log_message(&self.full_method, &decoded);
                let status = Status::new(code, redacted);
                let formatted = format_grpc_status(&status);
                if self.streaming {
                    if code == Code::Cancelled {
                        log.debug(&format!(
                            "Streaming method {} invoked by {} errored: {formatted}",
                            self.full_method, self.peer_addr
                        ));
                    } else {
                        log.error(&format!(
                            "Streaming method {} invoked by {} errored: {formatted}",
                            self.full_method, self.peer_addr
                        ));
                    }
                } else {
                    log.error(&format!(
                        "Unary method {} invoked by {} errored: {formatted}",
                        self.full_method, self.peer_addr
                    ));
                }
            }
        }
    }
}

impl Body for ParityBody {
    type Data = Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Some(sleep) = self.deadline.as_mut()
            && sleep.as_mut().poll(cx).is_ready()
        {
            self.deadline = None;
            // Drop the inner body immediately so `GuardedStream`'s `CancelOnDrop`
            // cancels the streaming producer's `Ctx`.
            self.inner = TonicBody::empty();
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("4"));
            trailers.insert(
                "grpc-message",
                HeaderValue::from_static("context deadline exceeded"),
            );
            self.rewrite_trailers(&mut trailers);
            return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
        }

        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => {
                self.deadline = None;
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(err))) => {
                self.deadline = None;
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(Some(Ok(mut frame))) => {
                if let Some(trailers) = frame.trailers_mut() {
                    self.deadline = None;
                    self.rewrite_trailers(trailers);
                }
                Poll::Ready(Some(Ok(frame)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl<S, B> Service<Request<B>> for GrpcParityService<S>
where
    S: Service<Request<TonicBody>, Response = Response<TonicBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Response = Response<ParityBody>;
    type Error = std::convert::Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<B>) -> Self::Future {
        let mut inner = self.inner.clone();
        let peer_addr = self.peer_addr;
        let readiness = Arc::clone(&self.readiness);
        let handler_sem = Arc::clone(&self.handler_sem);
        let logger = self.logger.clone();

        Box::pin(async move {
            // Check HTTP method: gRPC requires POST.
            if req.method() != Method::POST {
                let mut resp = Response::new(ParityBody {
                    inner: TonicBody::empty(),
                    deadline: None,
                    logger: None,
                    full_method: String::new(),
                    peer_addr,
                    streaming: false,
                    logged_error: true,
                    _permit: None,
                });
                *resp.status_mut() = StatusCode::METHOD_NOT_ALLOWED;
                return Ok(resp);
            }

            // Check content-type and echo subtype (e.g. `application/grpc+proto`).
            let req_ct = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let valid_ct = req_ct == "application/grpc"
                || req_ct.starts_with("application/grpc+")
                || req_ct.starts_with("application/grpc;");
            if !valid_ct {
                let mut resp = Response::new(ParityBody {
                    inner: TonicBody::empty(),
                    deadline: None,
                    logger: None,
                    full_method: String::new(),
                    peer_addr,
                    streaming: false,
                    logged_error: true,
                    _permit: None,
                });
                *resp.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
                return Ok(resp);
            }
            let echo_ct = HeaderValue::from_str(req_ct)
                .unwrap_or_else(|_| HeaderValue::from_static("application/grpc"));

            // Parse optional grpc-timeout header and anchor an absolute deadline
            // across permit acquisition, call dispatch, and stream lifetime.
            let timeout = if let Some(val) = req.headers().get("grpc-timeout") {
                match val.to_str().ok().and_then(|s| parse_grpc_timeout(s).ok()) {
                    Some(dur) => Some(dur),
                    None => {
                        return Ok(ParityBody::from_status(
                            Status::internal("malformed grpc-timeout header"),
                            echo_ct,
                        ));
                    }
                }
            } else {
                None
            };
            let deadline = timeout.and_then(|dur| tokio::time::Instant::now().checked_add(dur));

            // Reject unsupported grpc-encoding before dispatch (spec 19 §4.1).
            if let Some(enc_val) = req.headers().get("grpc-encoding") {
                let enc = enc_val.to_str().unwrap_or("");
                if !enc.is_empty() && enc != "identity" {
                    return Ok(ParityBody::from_status(
                        Status::unimplemented(format!(
                            "grpc: Decompressor is not installed for grpc-encoding {}",
                            go_quote(enc)
                        )),
                        echo_ct,
                    ));
                }
            }

            let full_method = req.uri().path().to_string();
            let (lookup, svc_name, method_name) = classify_method_path(&full_method);
            let (service, streaming, gated) = match lookup {
                MethodLookup::Known {
                    service,
                    streaming,
                    gated,
                } => (service, streaming, gated),
                MethodLookup::MalformedPath => {
                    return Ok(ParityBody::from_status(
                        Status::unimplemented(format!(
                            "malformed method name: {}",
                            go_quote(&full_method)
                        )),
                        echo_ct,
                    ));
                }
                MethodLookup::UnknownService => {
                    return Ok(ParityBody::from_status(
                        Status::unimplemented(format!("unknown service {svc_name}")),
                        echo_ct,
                    ));
                }
                MethodLookup::UnknownMethod => {
                    return Ok(ParityBody::from_status(
                        Status::unimplemented(format!(
                            "unknown method {method_name} for service {svc_name}"
                        )),
                        echo_ct,
                    ));
                }
            };

            // Interceptor step 1: log invocation BEFORE ServiceReady (spec 19 §5.2).
            if let Some(ref log) = logger {
                if streaming {
                    log.debug(&format!(
                        "Streaming method {full_method} invoked by {peer_addr}"
                    ));
                } else {
                    log.debug(&format!(
                        "Unary method {full_method} invoked by {peer_addr}"
                    ));
                }
            }

            // Interceptor step 2: readiness gate (not logged on failure, spec 19 §5.2).
            if gated && !readiness.is_ready(service) {
                return Ok(ParityBody::from_status(service_not_ready(service), echo_ct));
            }

            // Per-connection in-flight handler cap (ADR-0004), bounded by the
            // RPC's grpc-timeout deadline so queued calls do not bypass it.
            let permit_res = if let Some(dl) = deadline {
                match tokio::time::timeout_at(dl, handler_sem.acquire_owned()).await {
                    Ok(res) => res,
                    Err(_) => {
                        return Ok(ParityBody::deadline_exceeded_response(
                            logger.as_ref(),
                            streaming,
                            &full_method,
                            peer_addr,
                            echo_ct,
                        ));
                    }
                }
            } else {
                handler_sem.acquire_owned().await
            };
            let Ok(permit) = permit_res else {
                return Ok(ParityBody::from_status(
                    Status::unavailable("connection closing"),
                    echo_ct,
                ));
            };

            // Convert hyper incoming body into tonic's BoxBody.
            let (parts, incoming) = req.into_parts();
            let tonic_body = TonicBody::new(
                incoming.map_err(|e| Status::unknown(format!("request body error: {}", e.into()))),
            );
            let tonic_req = Request::from_parts(parts, tonic_body);

            let call_fut = async move {
                if let Err(err) = std::future::poll_fn(|cx| inner.poll_ready(cx)).await {
                    return Status::internal(format!("service not ready: {}", err.into()))
                        .into_http();
                }
                match inner.call(tonic_req).await {
                    Ok(resp) => resp,
                    Err(err) => {
                        Status::internal(format!("service error: {}", err.into())).into_http()
                    }
                }
            };

            let mut resp = if let Some(dl) = deadline {
                match tokio::time::timeout_at(dl, call_fut).await {
                    Ok(r) => r,
                    Err(_) => {
                        return Ok(ParityBody::deadline_exceeded_response(
                            logger.as_ref(),
                            streaming,
                            &full_method,
                            peer_addr,
                            echo_ct,
                        ));
                    }
                }
            } else {
                call_fut.await
            };

            // Echo request content-type (e.g. `application/grpc+proto`) on headers.
            resp.headers_mut().insert(header::CONTENT_TYPE, echo_ct);

            // Check trailers-only status in response headers (for immediate errors).
            let mut logged_error = false;
            if let Some(code_val) = resp
                .headers()
                .get("grpc-status")
                .and_then(|v| v.to_str().ok())
                && let Ok(code_num) = code_val.parse::<i32>()
            {
                let mut code = Code::from(code_num);
                if code == Code::OutOfRange {
                    let raw = resp
                        .headers()
                        .get("grpc-message")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if let Some(new_msg) = rewrite_tonic_oversize_msg(&raw) {
                        code = Code::ResourceExhausted;
                        resp.headers_mut()
                            .insert("grpc-status", HeaderValue::from_static("8"));
                        if let Ok(v) = HeaderValue::from_str(&percent_encode_grpc_msg(&new_msg)) {
                            resp.headers_mut().insert("grpc-message", v);
                        }
                    }
                }
                if code != Code::Ok {
                    logged_error = true;
                    if let Some(ref log) = logger {
                        let decoded = percent_decode_grpc_msg(
                            resp.headers()
                                .get("grpc-message")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or(""),
                        );
                        let redacted = redact_grpc_log_message(&full_method, &decoded);
                        let status = Status::new(code, redacted);
                        let formatted = format_grpc_status(&status);
                        if streaming && code == Code::Cancelled {
                            log.debug(&format!(
                                "Streaming method {full_method} invoked by {peer_addr} errored: {formatted}"
                            ));
                        } else if streaming {
                            log.error(&format!(
                                "Streaming method {full_method} invoked by {peer_addr} errored: {formatted}"
                            ));
                        } else {
                            log.error(&format!(
                                "Unary method {full_method} invoked by {peer_addr} errored: {formatted}"
                            ));
                        }
                    }
                }
            }

            let ended_immediately =
                resp.headers().contains_key("grpc-status") || resp.body().is_end_stream();
            let stream_deadline = if ended_immediately {
                None
            } else {
                deadline.map(|dl| Box::pin(tokio::time::sleep_until(dl)))
            };
            // RV-010: Keep the per-connection concurrency permit alive on the
            // response body until streaming RPCs complete or drop.
            let body_permit = if ended_immediately {
                drop(permit);
                None
            } else {
                Some(permit)
            };

            Ok(resp.map(|body| ParityBody {
                inner: body,
                deadline: stream_deadline,
                logger,
                full_method,
                peer_addr,
                streaming,
                logged_error,
                _permit: body_permit,
            }))
        })
    }
}

/// Rewrites tonic's percent-encoded or plain oversize receive/send message to
/// grpc-go's `ResourceExhausted` text.
fn rewrite_tonic_oversize_msg(msg: &str) -> Option<String> {
    let decoded = percent_decode_grpc_msg(msg);
    for (marker, label, limit) in [
        (
            "decoded message length too large: found ",
            "received",
            MAX_RECV_MESSAGE_SIZE,
        ),
        (
            "encoded message length too large: found ",
            "trying to send",
            MAX_SEND_MESSAGE_SIZE,
        ),
    ] {
        if let Some(idx) = decoded.find(marker) {
            let rest = &decoded[idx.saturating_add(marker.len())..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(got) = digits.parse::<usize>() {
                return Some(format!(
                    "grpc: {label} message larger than max ({got} vs. {limit})"
                ));
            }
        }
    }
    None
}

/// Percent-encodes a `grpc-message` per the gRPC over HTTP/2 specification
/// (printable ASCII `0x20..=0x7e` except `%`, leaving spaces unencoded as
/// grpc-go does; ADR-0004).
#[must_use]
pub fn percent_encode_grpc_msg(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if (0x20..=0x7e).contains(b) && *b != b'%' {
            out.push(char::from(*b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Percent-decodes a `grpc-message` header value.
#[must_use]
pub fn percent_decode_grpc_msg(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i.saturating_add(2) < bytes.len()
            && let (Some(hi), Some(lo)) = (
                hex_nibble(bytes[i.saturating_add(1)]),
                hex_nibble(bytes[i.saturating_add(2)]),
            )
        {
            out.push((hi << 4) | lo);
            i = i.saturating_add(3);
            continue;
        }
        out.push(bytes[i]);
        i = i.saturating_add(1);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sanitizes control characters (`\r`, `\n`, and other ASCII controls) from a
/// gRPC status log message so untrusted error strings cannot forge log lines.
fn sanitize_log_controls(msg: &str) -> String {
    if !msg.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return msg.to_owned();
    }
    let mut out = String::with_capacity(msg.len());
    for ch in msg.chars() {
        match ch {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{{{:04x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Redacts sensitive seed words from `GRPC` error logs for `DecodeSeed`
/// (ADR-0017 S7 / `QK-0729`). The wire status returned to the caller is
/// untouched. Scrubs both quoted substrings (`"..."`) and unquoted
/// `WordError::Display` text (`word <word> is not in the PGP word list` /
/// `word <word> is not valid at position <n>, ...`) and escapes control chars.
fn redact_grpc_log_message(full_method: &str, msg: &str) -> String {
    if full_method != "/walletrpc.SeedService/DecodeSeed" {
        return sanitize_log_controls(msg);
    }
    // First redact unquoted `word <anything> is not ...` patterns emitted by
    // `purse_seed::WordError::Display` (which may contain spaces or newlines).
    let mut work = msg.to_owned();
    for suffix in [" is not in the PGP word list", " is not valid at position "] {
        let mut rebuilt = String::with_capacity(work.len());
        let mut rest = work.as_str();
        while let Some(end_idx) = rest.find(suffix) {
            let prefix = &rest[..end_idx];
            if let Some(word_pos) = prefix.rfind("word ") {
                rebuilt.push_str(&prefix[..word_pos]);
                rebuilt.push_str("word <REDACTED>");
                rebuilt.push_str(suffix);
                rest = &rest[end_idx.saturating_add(suffix.len())..];
            } else {
                rebuilt.push_str(&rest[..end_idx.saturating_add(suffix.len())]);
                rest = &rest[end_idx.saturating_add(suffix.len())..];
            }
        }
        rebuilt.push_str(rest);
        work = rebuilt;
    }

    // Also redact any quoted substrings (`"..."`).
    let mut out = String::with_capacity(work.len());
    let mut chars = work.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == '"' {
                in_quotes = false;
                out.push('"');
            }
        } else if ch == '"' {
            in_quotes = true;
            out.push('"');
            out.push_str("<REDACTED>");
        } else {
            out.push(ch);
        }
    }
    sanitize_log_controls(&out)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.saturating_sub(b'0')),
        b'a'..=b'f' => Some(b.saturating_sub(b'a').saturating_add(10)),
        b'A'..=b'F' => Some(b.saturating_sub(b'A').saturating_add(10)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_grpc_timeout_rejects_multibyte_utf8_without_panicking() {
        assert_eq!(parse_grpc_timeout("5S").unwrap(), Duration::from_secs(5));
        assert!(parse_grpc_timeout("5\u{00e9}").is_err());
        assert!(parse_grpc_timeout("\u{1f600}").is_err());
    }

    #[test]
    fn redact_grpc_log_message_scrubs_decode_seed_words_only() {
        let quoted = r#"word "aardvark" is not in the wordlist"#;
        let scrubbed = redact_grpc_log_message("/walletrpc.SeedService/DecodeSeed", quoted);
        assert!(!scrubbed.contains("aardvark"));
        assert!(scrubbed.contains("\"<REDACTED>\""));

        // Actual unquoted purse_seed::WordError::Display formats (ADR-0017 S7 / QK-0729).
        let unquoted_unknown = "word topsecretword is not in the PGP word list";
        let s1 = redact_grpc_log_message("/walletrpc.SeedService/DecodeSeed", unquoted_unknown);
        assert!(!s1.contains("topsecretword"));
        assert_eq!(s1, "word <REDACTED> is not in the PGP word list");

        let unquoted_pos =
            "word aardvark\nforged is not valid at position 1, check for missing words";
        let s2 = redact_grpc_log_message("/walletrpc.SeedService/DecodeSeed", unquoted_pos);
        assert!(!s2.contains("aardvark"));
        assert!(!s2.contains("forged"));
        assert!(!s2.contains('\n'));
        assert_eq!(
            s2,
            "word <REDACTED> is not valid at position 1, check for missing words"
        );

        let other = redact_grpc_log_message("/walletrpc.WalletService/Balance", quoted);
        assert_eq!(other, quoted);

        let injected = redact_grpc_log_message("/walletrpc.WalletService/Balance", "bad\r\nforged");
        assert_eq!(injected, r"bad\r\nforged");
    }

    #[test]
    fn rewrite_tonic_oversize_msg_handles_recv_and_send() {
        let recv = "Error, decoded message length too large: found 5000000 bytes, the limit is: 4194304 bytes";
        assert_eq!(
            rewrite_tonic_oversize_msg(recv).as_deref(),
            Some("grpc: received message larger than max (5000000 vs. 4194304)")
        );
        let send = "Error, encoded message length too large: found 2147483648 bytes, the limit is: 2147483647 bytes";
        assert_eq!(
            rewrite_tonic_oversize_msg(send).as_deref(),
            Some("grpc: trying to send message larger than max (2147483648 vs. 2147483647)")
        );
    }
}
