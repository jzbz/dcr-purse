// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 12 P1 tests:
//! - Go oracle differential for `error_code` / `translate_error` across all 21
//!   `purse_errors::Kind` variants, nested kinds, `ErrInvalidSeedLen`,
//!   `context.Canceled`, `context.DeadlineExceeded`, and wrapped gRPC statuses.
//! - Live `grpcclient` (unmodified grpc-go v1.83.2) mTLS, ALPN, key-type,
//!   self-signed CA-flagged `clients.pem`, parity-layer (unknown service/method,
//!   readiness gate, unsupported `grpc-encoding`, 4 MiB oversize ->
//!   `ResourceExhausted`), and ADR-0004 I/O concurrency tests against
//!   [`purse_grpc::GrpcServer`].

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use dcroxide_chaincfg::simnet_params;
use purse_ctx::Ctx;
use purse_errors::{AnyError, Kind, Op, e};
use purse_grpc::{
    GrpcRouter, GrpcServer, GrpcServerConfig, GrpcTlsConfig, ServiceReadiness, bridge, error_code,
    go_code_name, parse_grpc_timeout, translate_error, translate_nested_status,
};
use purse_hdkeychain::Error as HdError;
use purse_testutil::{hex, oracle_or_skip};
use serde_json::json;
use tonic::{Code, Status};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ToggleReadiness(AtomicBool);

impl ServiceReadiness for ToggleReadiness {
    fn is_ready(&self, _full_service: &str) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn oracle_error_code_and_translate_error_match_go() {
    let Some(mut oracle) = oracle_or_skip("grpc") else {
        return;
    };

    let all_kinds: &[(i32, Kind)] = &[
        (0, Kind::Other),
        (1, Kind::Bug),
        (2, Kind::Invalid),
        (3, Kind::Permission),
        (4, Kind::Io),
        (5, Kind::Exist),
        (6, Kind::NotExist),
        (7, Kind::Encoding),
        (8, Kind::Crypto),
        (9, Kind::Locked),
        (10, Kind::Passphrase),
        (11, Kind::Seed),
        (12, Kind::WatchingOnly),
        (13, Kind::InsufficientBalance),
        (14, Kind::ScriptFailure),
        (15, Kind::Policy),
        (16, Kind::Consensus),
        (17, Kind::DoubleSpend),
        (18, Kind::Protocol),
        (19, Kind::NoPeers),
        (20, Kind::Deployment),
    ];

    for &(go_kind, rust_kind) in all_kinds {
        let resp = oracle.call("error_code", json!({ "case": "kind", "kind": go_kind }));
        let err: AnyError = e!(Op::new("op.test"), rust_kind, "leaf").into();
        let st = translate_error(&err);
        assert_eq!(
            go_code_name(st.code()),
            resp["code_name"].as_str().unwrap(),
            "kind mismatch for {rust_kind:?}"
        );
        assert_eq!(
            st.message(),
            resp["message"].as_str().unwrap(),
            "message mismatch for {rust_kind:?}"
        );
    }

    // Nested outer kind wins.
    let resp = oracle.call("error_code", json!({ "case": "nested_outer_wins" }));
    let inner: AnyError = e!(Op::new("inner"), Kind::NotExist, "missing").into();
    let outer: AnyError = e!(Op::new("outer"), Kind::Locked, inner).into();
    let st = translate_error(&outer);
    assert_eq!(go_code_name(st.code()), resp["code_name"].as_str().unwrap());
    assert_eq!(st.message(), resp["message"].as_str().unwrap());

    // Nested Other falls through to inner Kind.
    let resp = oracle.call(
        "error_code",
        json!({ "case": "nested_other_falls_to_inner" }),
    );
    let inner: AnyError = e!(Op::new("inner"), Kind::Permission, "denied").into();
    let outer: AnyError = e!(Op::new("outer"), inner).into();
    let st = translate_error(&outer);
    assert_eq!(go_code_name(st.code()), resp["code_name"].as_str().unwrap());
    assert_eq!(st.message(), resp["message"].as_str().unwrap());

    // hdkeychain.ErrInvalidSeedLen -> InvalidArgument.
    let resp = oracle.call("error_code", json!({ "case": "invalid_seed_len" }));
    let err: AnyError = e!(
        Op::new("wallet.Create"),
        AnyError::foreign(HdError::InvalidSeedLen)
    )
    .into();
    assert_eq!(
        go_code_name(error_code(&err)),
        resp["code_name"].as_str().unwrap()
    );

    // context.Canceled -> Canceled.
    let resp = oracle.call("error_code", json!({ "case": "ctx_canceled" }));
    let err: AnyError = e!(Op::new("wallet.Op"), &*purse_ctx::CANCELED).into();
    let st = translate_error(&err);
    assert_eq!(go_code_name(st.code()), resp["code_name"].as_str().unwrap());
    assert_eq!(st.message(), resp["message"].as_str().unwrap());

    // context.DeadlineExceeded -> Unknown (not mapped by errorCode, spec 19 §5.3.1).
    let resp = oracle.call("error_code", json!({ "case": "ctx_deadline_exceeded" }));
    let err: AnyError = e!(Op::new("wallet.Op"), "context deadline exceeded").into();
    let st = translate_error(&err);
    assert_eq!(go_code_name(st.code()), resp["code_name"].as_str().unwrap());
    assert_eq!(st.message(), resp["message"].as_str().unwrap());

    // Nested status string (Spec 19 Q5).
    let resp = oracle.call("error_code", json!({ "case": "wrapped_status" }));
    let st = translate_nested_status(&Status::invalid_argument("bad arg"));
    assert_eq!(go_code_name(st.code()), resp["code_name"].as_str().unwrap());
    assert_eq!(st.message(), resp["message"].as_str().unwrap());
}

#[test]
fn error_code_matches_invalid_seed_len_by_identity_not_substring() {
    use tonic::Code;

    // 1. Genuine HdError::InvalidSeedLen -> InvalidArgument.
    let hd_err: AnyError = e!(
        Op::new("wallet.Create"),
        AnyError::foreign(HdError::InvalidSeedLen)
    )
    .into();
    assert_eq!(error_code(&hd_err), Code::InvalidArgument);

    // 2. Genuine purse_seed::ERR_INVALID_SEED_LEN (direct and wrapped) -> InvalidArgument.
    assert_eq!(
        error_code(&purse_seed::ERR_INVALID_SEED_LEN),
        Code::InvalidArgument
    );
    let wrapped_seed_err: AnyError =
        e!(Op::new("seed.Decode"), &*purse_seed::ERR_INVALID_SEED_LEN).into();
    assert_eq!(error_code(&wrapped_seed_err), Code::InvalidArgument);

    // 3. Unrelated error whose message contains the same text (e.g., an account named
    //    "seed length must be between 128 and 512 bits") -> Unknown, matching Go's errors.Is.
    let lookalike: AnyError = e!(
        Op::new("wallet.DumpWIFPrivateKey"),
        "no private key for seed length must be between 128 and 512 bits/0/0"
    )
    .into();
    assert_eq!(
        error_code(&lookalike),
        Code::Unknown,
        "lookalike error text must not match ErrInvalidSeedLen by substring"
    );
}

#[test]
fn parse_grpc_timeout_and_cancel_on_drop_unit_checks() {
    assert_eq!(parse_grpc_timeout("5S").unwrap(), Duration::from_secs(5));
    assert_eq!(
        parse_grpc_timeout("250m").unwrap(),
        Duration::from_millis(250)
    );
    assert_eq!(parse_grpc_timeout("1H").unwrap(), Duration::from_secs(3600));
    assert_eq!(parse_grpc_timeout("2M").unwrap(), Duration::from_secs(120));
    assert_eq!(
        parse_grpc_timeout("500u").unwrap(),
        Duration::from_micros(500)
    );
    assert_eq!(parse_grpc_timeout("99n").unwrap(), Duration::from_nanos(99));
    assert!(parse_grpc_timeout("").is_err());
    assert!(parse_grpc_timeout("S").is_err());
    assert!(parse_grpc_timeout("10X").is_err());
    assert!(parse_grpc_timeout("123456789S").is_err());

    let parent = Ctx::background();
    let (child, guard) = bridge::CancelOnDrop::child_of(&parent);
    assert!(!child.is_done());
    drop(guard);
    assert!(child.is_done());

    // Direct GrpcParityService header checks (grpc-encoding, malformed path, content-type echo).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        use std::net::SocketAddr;
        use tower_service::Service;
        let readiness = Arc::new(ToggleReadiness(AtomicBool::new(false)));
        let mut svc = purse_grpc::GrpcParityService::new(
            GrpcRouter::new_minimal(),
            SocketAddr::from(([127, 0, 0, 1], 12345)),
            readiness,
            64,
            None,
        );

        let req = http::Request::builder()
            .method(http::Method::POST)
            .uri("/walletrpc.VersionService/Version")
            .header(http::header::CONTENT_TYPE, "application/grpc+proto")
            .header("grpc-encoding", "gzip")
            .body(tonic::body::Body::empty())
            .unwrap();
        let resp = svc.call(req).await.unwrap();
        assert_eq!(resp.headers().get("grpc-status").unwrap(), "12");
        assert_eq!(
            resp.headers().get(http::header::CONTENT_TYPE).unwrap(),
            "application/grpc+proto"
        );
        let msg = purse_grpc::parity::percent_decode_grpc_msg(
            resp.headers()
                .get("grpc-message")
                .unwrap()
                .to_str()
                .unwrap(),
        );
        assert_eq!(
            msg,
            "grpc: Decompressor is not installed for grpc-encoding \"gzip\""
        );

        let bad_path = http::Request::builder()
            .method(http::Method::POST)
            .uri("/badpath")
            .header(http::header::CONTENT_TYPE, "application/grpc")
            .body(tonic::body::Body::empty())
            .unwrap();
        let resp = svc.call(bad_path).await.unwrap();
        assert_eq!(resp.headers().get("grpc-status").unwrap(), "12");
        let msg = purse_grpc::parity::percent_decode_grpc_msg(
            resp.headers()
                .get("grpc-message")
                .unwrap()
                .to_str()
                .unwrap(),
        );
        assert_eq!(msg, "malformed method name: \"/badpath\"");
    });
}

fn start_test_server(
    cert_pem: &[u8],
    key_pem: &[u8],
    client_ca_pem: &[u8],
    ready: bool,
) -> (GrpcServer, String, Arc<ToggleReadiness>) {
    let (tls, added) = GrpcTlsConfig::from_pem(cert_pem, key_pem, Some(client_ca_pem))
        .expect("build GrpcTlsConfig");
    assert!(added, "expected at least one client CA cert");
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0");
    let cfg = GrpcServerConfig::new(simnet_params(), tls);
    let readiness = Arc::new(ToggleReadiness(AtomicBool::new(ready)));
    let server = GrpcServer::start(
        Ctx::background(),
        cfg,
        Arc::clone(&readiness) as Arc<dyn ServiceReadiness>,
        GrpcRouter::new_minimal(),
        vec![lis],
    )
    .expect("start GrpcServer");
    let addr = server.listen_addrs()[0].to_string();
    (server, addr, readiness)
}

#[test]
fn oracle_grpc_go_mtls_parity_and_io_interop() {
    let Some(mut client) = oracle_or_skip("grpcclient") else {
        return;
    };
    let dir = TempDir::new("p12-p1-grpc");

    // 1. Ed25519 server + Ed25519 client PKI (includes CA-signed, self-signed
    //    leaf, self-signed CA-flagged certgen shape, expired, and untrusted CA).
    let pki = client.call(
        "pki",
        json!({
            "dir": dir.path().to_str().unwrap(),
            "server_key": "Ed25519",
            "client_key": "Ed25519",
        }),
    );

    let srv_cert = fs::read(pki["rpc.cert"].as_str().unwrap()).unwrap();
    let srv_key = fs::read(pki["rpc.key"].as_str().unwrap()).unwrap();
    let ca_bundle = fs::read(pki["clients.pem"].as_str().unwrap()).unwrap();

    let (mut server, addr, _readiness) = start_test_server(&srv_cert, &srv_key, &ca_bundle, false);
    let rootca = pki["rpc.cert"].as_str().unwrap();
    let issued_cert = pki["client.pem"].as_str().unwrap();
    let issued_key = pki["client.key"].as_str().unwrap();

    // 2. Issued Ed25519 client cert over TLS 1.3 and TLS 1.2 -> OK 10.0.0.
    for tls_max in ["1.3", "1.2"] {
        let resp = client.call(
            "version",
            json!({
                "addr": addr,
                "rootca": rootca,
                "cert": issued_cert,
                "key": issued_key,
                "n": 2,
                "tls_max": tls_max,
            }),
        );
        assert!(resp["status"].is_null(), "tls {tls_max}: {resp}");
        assert_eq!(resp["reply"]["version_string"].as_str().unwrap(), "10.0.0");
        assert_eq!(resp["reply"]["major"].as_u64().unwrap(), 10);
    }

    // 3. Self-signed client cert WITH CA basic constraints (certgen shape) in
    //    clients.pem -> ACCEPTED by GoClientCertVerifier!
    let resp = client.call(
        "version",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": pki["selfsigned-ca.pem"].as_str().unwrap(),
            "key": pki["selfsigned-ca.key"].as_str().unwrap(),
            "n": 1,
        }),
    );
    assert!(
        resp["status"].is_null(),
        "self-signed CA-flagged client cert must be accepted by GoClientCertVerifier: {resp}"
    );

    // 4. Negative TLS cases: no client cert, other CA, expired, plaintext, HTTP/1.1 ALPN.
    for (label, args) in [
        (
            "no client cert",
            json!({ "addr": addr, "rootca": rootca, "n": 1, "timeout_ms": 2000 }),
        ),
        (
            "other CA",
            json!({
                "addr": addr,
                "rootca": rootca,
                "cert": pki["wrongca-client.pem"].as_str().unwrap(),
                "key": pki["wrongca-client.key"].as_str().unwrap(),
                "n": 1,
                "timeout_ms": 2000,
            }),
        ),
        (
            "expired cert",
            json!({
                "addr": addr,
                "rootca": rootca,
                "cert": pki["expired-client.pem"].as_str().unwrap(),
                "key": pki["expired-client.key"].as_str().unwrap(),
                "n": 1,
                "timeout_ms": 2000,
            }),
        ),
        (
            "plaintext",
            json!({ "addr": addr, "rootca": rootca, "insecure": true, "n": 1, "timeout_ms": 2000 }),
        ),
    ] {
        let r = client.call("version", args);
        assert_eq!(
            r["status"]["code"].as_i64().unwrap(),
            i64::from(Code::Unavailable as i32),
            "{label} should fail Unavailable: {r}"
        );
    }

    let h1 = client.call(
        "http1",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
        }),
    );
    assert!(
        h1["error"].as_str().is_some_and(|s| !s.is_empty()),
        "HTTP/1.1 over TLS must be closed by gRPC ALPN enforcement: {h1}"
    );

    // 5. Parity-layer statuses matching grpc-go verbatim.
    let unk_svc = client.call(
        "call",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "method": "/walletrpc.NoSuchService/Foo",
        }),
    );
    assert_eq!(
        unk_svc["status"]["code"].as_i64().unwrap(),
        i64::from(Code::Unimplemented as i32)
    );
    assert_eq!(
        unk_svc["status"]["message"].as_str().unwrap(),
        "unknown service walletrpc.NoSuchService"
    );

    let unk_method = client.call(
        "call",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "method": "/walletrpc.VersionService/NoSuchMethod",
        }),
    );
    assert_eq!(
        unk_method["status"]["code"].as_i64().unwrap(),
        i64::from(Code::Unimplemented as i32)
    );
    assert_eq!(
        unk_method["status"]["message"].as_str().unwrap(),
        "unknown method NoSuchMethod for service walletrpc.VersionService"
    );

    // Gated WalletService while no wallet loaded -> FailedPrecondition.
    let not_ready = client.call(
        "call",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "method": "/walletrpc.WalletService/Ping",
        }),
    );
    assert_eq!(
        not_ready["status"]["code"].as_i64().unwrap(),
        i64::from(Code::FailedPrecondition as i32)
    );
    assert_eq!(
        not_ready["status"]["message"].as_str().unwrap(),
        "service walletrpc.WalletService is not ready"
    );

    // Oversize 5 MiB request -> ResourceExhausted matching grpc-go text.
    // Encode as unknown length-delimited field 99 so bytes are syntactically valid.
    let mut oversize = vec![0u8; 5 * 1024 * 1024];
    oversize[0] = 0xfa;
    oversize[1] = 0x06;
    let oversize_resp = client.call(
        "call",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "method": "/walletrpc.VersionService/Version",
            "body_hex": hex(&oversize),
        }),
    );
    assert_eq!(
        oversize_resp["status"]["code"].as_i64().unwrap(),
        i64::from(Code::ResourceExhausted as i32),
        "oversize must be ResourceExhausted: {oversize_resp}"
    );
    assert!(
        oversize_resp["status"]["message"]
            .as_str()
            .unwrap()
            .starts_with("grpc: received message larger than max ("),
        "unexpected oversize message: {oversize_resp}"
    );

    // 6. ADR-0004 I/O concurrency: 500 concurrent unary calls + 3 MiB metadata + 4 MiB bigcalls.
    let burst = client.call(
        "version",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "n": 1,
            "total": 500,
            "concurrency": 64,
        }),
    );
    assert!(burst["status"].is_null(), "concurrent calls: {burst}");

    let meta = client.call(
        "metacall",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "meta_key": "x-big",
            "size": 3_000_000,
        }),
    );
    assert_eq!(
        meta["status"]["code"].as_i64().unwrap(),
        0,
        "3 MiB metadata: {meta}"
    );

    let big = client.call(
        "bigcalls",
        json!({
            "addr": addr,
            "rootca": rootca,
            "cert": issued_cert,
            "key": issued_key,
            "total": 8,
            "concurrency": 4,
            "size": 4_000_000,
            "timeout_ms": 15_000,
        }),
    );
    assert_eq!(
        big["codes"]["OK"].as_u64().unwrap_or(0),
        8,
        "bigcalls: {big}"
    );

    server.shutdown();

    // 7. P-256 server + P-521 client (Decrediton uses P-256; ADR-0004 verifies P-521).
    let dir2 = TempDir::new("p12-p1-curves");
    let pki2 = client.call(
        "pki",
        json!({
            "dir": dir2.path().to_str().unwrap(),
            "server_key": "P-256",
            "client_key": "P-521",
        }),
    );
    let (mut server2, addr2, _) = start_test_server(
        &fs::read(pki2["rpc.cert"].as_str().unwrap()).unwrap(),
        &fs::read(pki2["rpc.key"].as_str().unwrap()).unwrap(),
        &fs::read(pki2["clients.pem"].as_str().unwrap()).unwrap(),
        true,
    );
    let resp2 = client.call(
        "version",
        json!({
            "addr": addr2,
            "rootca": pki2["rpc.cert"].as_str().unwrap(),
            "cert": pki2["client.pem"].as_str().unwrap(),
            "key": pki2["client.key"].as_str().unwrap(),
            "n": 1,
        }),
    );
    assert!(resp2["status"].is_null(), "P-256/P-521: {resp2}");
    server2.shutdown();
}

#[test]
fn grpc_timeout_enforced_across_stream_and_handler_semaphore() {
    use std::convert::Infallible;
    use std::future::Future;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use bytes::Bytes;
    use futures_core::Stream;
    use http::{Method, Request, Response, header};
    use http_body::Frame;
    use http_body_util::{BodyExt, StreamBody};
    use tokio::sync::{Notify, mpsc};
    use tonic::body::Body as TonicBody;
    use tower_service::Service;

    struct GuardedFrameStream {
        inner: bridge::GuardedStream<Bytes>,
    }

    impl Stream for GuardedFrameStream {
        type Item = Result<Frame<Bytes>, Status>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            match Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }
        }
    }

    type StreamTx = mpsc::Sender<bridge::GuardedStreamItem<Bytes>>;

    #[derive(Clone)]
    struct MockService {
        stream_ctx: Arc<std::sync::Mutex<Option<Ctx>>>,
        stream_tx: Arc<std::sync::Mutex<Option<StreamTx>>>,
        unary_entered: Arc<Notify>,
        unary_release: Arc<Notify>,
    }

    impl Service<Request<TonicBody>> for MockService {
        type Response = Response<TonicBody>;
        type Error = Infallible;
        type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: Request<TonicBody>) -> Self::Future {
            let path = req.uri().path().to_string();
            let stream_ctx = Arc::clone(&self.stream_ctx);
            let stream_tx = Arc::clone(&self.stream_tx);
            let unary_entered = Arc::clone(&self.unary_entered);
            let unary_release = Arc::clone(&self.unary_release);

            Box::pin(async move {
                if path.ends_with("/TransactionNotifications") {
                    let parent = Ctx::background();
                    let (rpc_ctx, guard) = bridge::CancelOnDrop::child_of(&parent);
                    let (tx, rx) = mpsc::channel(4);
                    *stream_ctx.lock().unwrap() = Some(rpc_ctx);
                    *stream_tx.lock().unwrap() = Some(tx);
                    let guarded = bridge::guarded_stream_from_parts(rx, guard);
                    let body =
                        TonicBody::new(StreamBody::new(GuardedFrameStream { inner: guarded }));
                    Ok(Response::new(body))
                } else {
                    unary_entered.notify_one();
                    unary_release.notified().await;
                    Ok(Response::new(TonicBody::empty()))
                }
            })
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let readiness: Arc<dyn ServiceReadiness> = Arc::new(ToggleReadiness(AtomicBool::new(true)));
        let mock = MockService {
            stream_ctx: Arc::new(std::sync::Mutex::new(None)),
            stream_tx: Arc::new(std::sync::Mutex::new(None)),
            unary_entered: Arc::new(Notify::new()),
            unary_release: Arc::new(Notify::new()),
        };

        // 1. Streaming RPC with grpc-timeout must cancel the producer Ctx and
        //    emit grpc-status: 4 (DeadlineExceeded) trailers when the deadline elapses.
        let mut svc = purse_grpc::GrpcParityService::new(
            mock.clone(),
            SocketAddr::from(([127, 0, 0, 1], 12345)),
            Arc::clone(&readiness),
            4,
            None,
        );
        let stream_req = Request::builder()
            .method(Method::POST)
            .uri("/walletrpc.WalletService/TransactionNotifications")
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-timeout", "50m")
            .body(TonicBody::empty())
            .unwrap();
        let resp = svc.call(stream_req).await.unwrap();
        let mut body = resp.into_body();
        let frame = tokio::time::timeout(Duration::from_millis(500), body.frame())
            .await
            .expect("streaming RPC body must terminate when grpc-timeout expires")
            .expect("expected DeadlineExceeded trailers frame, got None")
            .expect("expected trailers frame, got error");
        let trailers = frame
            .into_trailers()
            .expect("expected trailers frame on deadline expiry");
        assert_eq!(trailers.get("grpc-status").unwrap(), "4");
        assert_eq!(
            purse_grpc::parity::percent_decode_grpc_msg(
                trailers.get("grpc-message").unwrap().to_str().unwrap()
            ),
            "context deadline exceeded"
        );
        assert!(
            mock.stream_ctx
                .lock()
                .unwrap()
                .as_ref()
                .expect("stream ctx recorded")
                .is_done(),
            "stream producer Ctx must be cancelled on deadline expiry"
        );
        assert!(body.frame().await.is_none(), "body must end after trailers");

        // 2. Queued unary RPC waiting on handler_sem must count wait time
        //    against its grpc-timeout budget and fail with DeadlineExceeded.
        let mut cap1_svc = purse_grpc::GrpcParityService::new(
            mock.clone(),
            SocketAddr::from(([127, 0, 0, 1], 12345)),
            readiness,
            1,
            None,
        );
        let first_req = Request::builder()
            .method(Method::POST)
            .uri("/walletrpc.VersionService/Version")
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(TonicBody::empty())
            .unwrap();
        let first_fut = cap1_svc.call(first_req);
        let first_task = tokio::spawn(first_fut);
        mock.unary_entered.notified().await;

        let queued_req = Request::builder()
            .method(Method::POST)
            .uri("/walletrpc.VersionService/Version")
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-timeout", "50m")
            .body(TonicBody::empty())
            .unwrap();
        let queued_resp =
            tokio::time::timeout(Duration::from_millis(500), cap1_svc.call(queued_req))
                .await
                .expect("queued unary RPC must time out while waiting on handler_sem")
                .unwrap();
        assert_eq!(queued_resp.headers().get("grpc-status").unwrap(), "4");
        assert_eq!(
            purse_grpc::parity::percent_decode_grpc_msg(
                queued_resp
                    .headers()
                    .get("grpc-message")
                    .unwrap()
                    .to_str()
                    .unwrap()
            ),
            "context deadline exceeded"
        );

        mock.unary_release.notify_one();
        let _ = first_task.await.unwrap().unwrap();

        // 3. RV-010: Active streaming RPC must hold its handler_sem permit
        //    inside ParityBody until the response body is dropped.
        let active_stream_req = Request::builder()
            .method(Method::POST)
            .uri("/walletrpc.WalletService/TransactionNotifications")
            .header(header::CONTENT_TYPE, "application/grpc")
            .body(TonicBody::empty())
            .unwrap();
        let active_stream_resp = cap1_svc.call(active_stream_req).await.unwrap();
        let blocked_req = Request::builder()
            .method(Method::POST)
            .uri("/walletrpc.VersionService/Version")
            .header(header::CONTENT_TYPE, "application/grpc")
            .header("grpc-timeout", "40m")
            .body(TonicBody::empty())
            .unwrap();
        let blocked_resp = cap1_svc.call(blocked_req).await.unwrap();
        assert_eq!(
            blocked_resp.headers().get("grpc-status").unwrap(),
            "4",
            "active stream must hold handler_sem permit until body drops"
        );
        drop(active_stream_resp);
    });
}
