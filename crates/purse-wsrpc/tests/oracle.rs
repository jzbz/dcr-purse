// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Differential and live interoperability tests for `purse-wsrpc` against
//! Go's `jrick/wsrpc/v2` request encoding and `gorilla/websocket@v1.5.1` +
//! Go `crypto/tls` (P-521 server cert + mTLS client cert) server.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use purse_ctx::{CANCELED, Ctx};
use purse_errors::{AnyError, Kind};
use purse_testutil::{hex, oracle_or_skip};
use purse_wsrpc::{
    Client, DialOptions, ERR_ABNORMAL_EOF, ERR_BAD_HANDSHAKE, ERR_UNKNOWN_RESPONSE_ID, Notifier,
    RpcError, TlsOptions, dial, encode_request,
};
use serde::Deserialize;
use serde_json::json;
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct EncodedOut {
    hex: String,
}

#[derive(Deserialize)]
struct ServerInfo {
    url: String,
    ca_pem: String,
    client_cert_pem: String,
    client_key_pem: String,
}

fn raw(s: &str) -> Box<RawValue> {
    RawValue::from_string(s.to_owned()).expect("valid raw json")
}

#[test]
fn encode_request_matches_go_wsrpc_byte_for_byte() {
    let Some(mut go) = oracle_or_skip("wsrpc") else {
        return;
    };

    let big_str = format!("\"{}\"", "a".repeat(10_000));
    let cases: Vec<(&str, Vec<Box<RawValue>>, u32)> = vec![
        ("getcurrentnet", vec![], 1),
        ("version", vec![], u32::MAX),
        ("loadtxfilter", vec![raw("true"), raw("[]"), raw("[]")], 7),
        (
            "html_escape",
            vec![
                raw(r#"  { "z": "<tag>&", "a": "line\u2028para\u2029" }  "#),
                raw(r#"[ null, false, 12345 ]"#),
            ],
            42,
        ),
        (
            "outpoint_key_order",
            vec![raw(r#"{"hash":"00","index":0,"tree":1}"#)],
            9,
        ),
        ("big_payload", vec![raw(&big_str)], 100),
    ];

    for (method, params, id) in cases {
        let rust_bytes = encode_request(method, &params, id).expect("rust encode");
        let params_raw: Vec<&str> = params.iter().map(|p| p.get()).collect();
        let go_val = go.call(
            "wsrpc.encode_request",
            json!({
                "method": method,
                "params_raw": params_raw,
                "id": id,
            }),
        );
        let go_out: EncodedOut = serde_json::from_value(go_val).expect("go encode");
        assert_eq!(
            hex(&rust_bytes),
            go_out.hex,
            "request bytes differed for method={method} id={id}"
        );
    }
}

#[test]
fn live_interop_plain_ws_auth_fragmentation_pipelining_and_errors() {
    let Some(mut go) = oracle_or_skip("wsrpc") else {
        return;
    };

    let srv: ServerInfo = serde_json::from_value(go.call(
        "wsrpc.start_server",
        json!({
            "tls": false,
            "require_mtls": false,
            "user": "rpcuser",
            "pass": "rpcpass",
        }),
    ))
    .expect("start ws server");

    let ctx = Ctx::background();

    // Wrong credentials -> HTTP 401 -> exact `websocket: bad handshake`.
    let bad_err = dial(
        &ctx,
        &srv.url,
        DialOptions::default()
            .with_basic_auth("rpcuser", "wrong")
            .without_pong_deadline(),
    )
    .unwrap_err();
    assert_eq!(bad_err.to_string(), ERR_BAD_HANDSHAKE);

    // Connect with valid Basic auth.
    let client = dial(
        &ctx,
        &srv.url,
        DialOptions::default()
            .with_basic_auth("rpcuser", "rpcpass")
            .without_pong_deadline(),
    )
    .expect("dial ws");
    assert_eq!(client.url(), srv.url);

    // Check OQ2 (a) handshake headers: User-Agent: dcr-purse/0.1.0, no permessage-deflate.
    #[derive(Deserialize)]
    struct HandshakeInfo {
        user_agent: String,
        extensions: String,
    }
    let hs: HandshakeInfo = client
        .call(&ctx, "handshake_info", &[])
        .expect("handshake_info");
    assert_eq!(hs.user_agent, "dcr-purse/0.1.0");
    assert_eq!(hs.extensions, "");

    // Large fragmented message (> 3x 4096-byte fragments) reassembled by Go gorilla/websocket.
    let big = "x".repeat(12_500);
    let big_param = raw(&serde_json::to_string(&big).unwrap());
    let echoed: Vec<String> = client
        .call(&ctx, "echo", &[big_param])
        .expect("fragmented echo");
    assert_eq!(echoed, vec![big]);

    // Server Ping answered by client Pong echoing application payload.
    let pong: String = client.call(&ctx, "ping_client", &[]).expect("ping_client");
    assert_eq!(pong, "hello-ping");

    // Void call ignores result; missing result key yields "EOF".
    client.call_void(&ctx, "void_ok", &[]).expect("void_ok");
    let eof_err: AnyError = client
        .call::<serde_json::Value>(&ctx, "missing_result", &[])
        .unwrap_err();
    assert_eq!(eof_err.to_string(), "EOF");

    // Structured JSON-RPC error (`code: -40`, `message`, `data`).
    let dup_err = client
        .call::<serde_json::Value>(&ctx, "error_dup", &[])
        .unwrap_err();
    assert_eq!(dup_err.to_string(), "TX rejected: already have transaction");
    let rpc_err = RpcError::from_any(&dup_err).expect("downcast RpcError");
    assert_eq!(rpc_err.code, -40);
    assert_eq!(
        rpc_err.data.as_deref().map(RawValue::get),
        Some("\"extra\"")
    );

    // 200 pipelined concurrent requests answered in reverse order, matched strictly by ID.
    let mut pending = Vec::with_capacity(200);
    for i in 0..200u32 {
        let p = client
            .send_async(&ctx, "batch_reverse_push", &[raw(&i.to_string())])
            .expect("send_async");
        pending.push((i, p));
    }
    let flushed: String = client
        .call(&ctx, "batch_reverse_flush", &[])
        .expect("flush");
    assert_eq!(flushed, "flushed");
    for (i, p) in pending {
        let got: Vec<u32> = p.wait(&ctx).expect("pipelined reply");
        assert_eq!(got, vec![i]);
    }

    // Pre-cancelled context allocates no ID and returns CANCELED immediately.
    let (cancelled_ctx, cancel) = ctx.with_cancel();
    cancel.cancel();
    let err = client
        .call::<serde_json::Value>(&cancelled_ctx, "echo", &[])
        .unwrap_err();
    assert!(err.is(&CANCELED));

    // Mid-call cancellation wakes immediately while server never replies.
    let (mid_ctx, mid_cancel) = ctx.with_cancel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        mid_cancel.cancel();
    });
    let mid_err = client
        .call::<serde_json::Value>(&mid_ctx, "never_reply", &[])
        .unwrap_err();
    assert!(mid_err.is(&CANCELED));

    client.close_and_wait();
}

#[test]
fn live_interop_tls_p521_and_mtls_with_go_server() {
    let Some(mut go) = oracle_or_skip("wsrpc") else {
        return;
    };

    // 1. Standard wss:// with Go P-521 self-signed cert (exact dcrd default curve).
    let srv: ServerInfo = serde_json::from_value(go.call(
        "wsrpc.start_server",
        json!({
            "tls": true,
            "require_mtls": false,
            "user": "u",
            "pass": "p",
        }),
    ))
    .expect("start tls server");

    let ctx = Ctx::background();

    // OQ7 (a): wss:// without explicit CA fails with Kind::Invalid.
    let no_ca_err = dial(
        &ctx,
        &srv.url,
        DialOptions::default().without_pong_deadline(),
    )
    .unwrap_err();
    assert!(no_ca_err.is_kind(Kind::Invalid));

    let client = dial(
        &ctx,
        &srv.url,
        DialOptions::default()
            .with_basic_auth("u", "p")
            .with_tls(TlsOptions {
                ca_pem: srv.ca_pem.into_bytes(),
                client_cert_pem: Vec::new(),
                client_key_pem: Vec::new(),
            })
            .without_pong_deadline(),
    )
    .expect("dial wss p521");
    let got: Vec<String> = client
        .call(&ctx, "echo", &[raw("\"tls-p521-ok\"")])
        .expect("tls echo");
    assert_eq!(got, vec!["tls-p521-ok"]);
    client.close_and_wait();

    // 2. mTLS wss:// requiring client certificate verification (OQ5 (a)).
    let mtls: ServerInfo = serde_json::from_value(go.call(
        "wsrpc.start_server",
        json!({
            "tls": true,
            "require_mtls": true,
            "user": "",
            "pass": "",
        }),
    ))
    .expect("start mtls server");

    // OQ5 (a): providing cert without key fails fast with Kind::Invalid.
    let missing_key = dial(
        &ctx,
        &mtls.url,
        DialOptions::default()
            .with_tls(TlsOptions {
                ca_pem: mtls.ca_pem.as_bytes().to_vec(),
                client_cert_pem: mtls.client_cert_pem.as_bytes().to_vec(),
                client_key_pem: Vec::new(),
            })
            .without_pong_deadline(),
    )
    .unwrap_err();
    assert!(missing_key.is_kind(Kind::Invalid));

    let mtls_client = dial(
        &ctx,
        &mtls.url,
        DialOptions::default()
            .with_tls(TlsOptions {
                ca_pem: mtls.ca_pem.into_bytes(),
                client_cert_pem: mtls.client_cert_pem.into_bytes(),
                client_key_pem: mtls.client_key_pem.into_bytes(),
            })
            .without_pong_deadline(),
    )
    .expect("dial mtls");
    let got: Vec<String> = mtls_client
        .call(&ctx, "echo", &[raw("\"mtls-ok\"")])
        .expect("mtls echo");
    assert_eq!(got, vec!["mtls-ok"]);
    mtls_client.close_and_wait();
}

#[test]
fn live_interop_notifications_reentrancy_and_fatal_error_modes() {
    let Some(mut go) = oracle_or_skip("wsrpc") else {
        return;
    };

    let srv: ServerInfo = serde_json::from_value(go.call(
        "wsrpc.start_server",
        json!({ "tls": false, "require_mtls": false, "user": "", "pass": "" }),
    ))
    .expect("start ws server");

    // 1. Ordered notifications + re-entrant RPC call from inside Notifier::notify.
    struct TestNotifier {
        seen: Mutex<Vec<u32>>,
        client_slot: Mutex<Option<Arc<Client>>>,
        reentrant_ok: AtomicBool,
        closed: AtomicBool,
    }
    impl Notifier for TestNotifier {
        fn notify(&self, method: &str, params: Option<Box<RawValue>>) -> Result<(), AnyError> {
            assert_eq!(method, "test_ntfn");
            let vals: Vec<u32> = serde_json::from_str(params.expect("params").get()).unwrap();
            let idx = vals[0];
            self.seen.lock().unwrap().push(idx);
            if idx == 3 {
                // Re-entrant RPC call on the same Client while reader stays live!
                let c = self.client_slot.lock().unwrap().clone().expect("client");
                let res: String = c.call(&Ctx::background(), "reentrant_check", &[])?;
                assert_eq!(res, "reentrant-ok");
                self.reentrant_ok.store(true, Ordering::SeqCst);
            }
            Ok(())
        }
        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    let notif = Arc::new(TestNotifier {
        seen: Mutex::new(Vec::new()),
        client_slot: Mutex::new(None),
        reentrant_ok: AtomicBool::new(false),
        closed: AtomicBool::new(false),
    });
    let ctx = Ctx::background();
    let client = dial(
        &ctx,
        &srv.url,
        DialOptions::default()
            .with_notifier(notif.clone())
            .without_pong_deadline(),
    )
    .expect("dial");
    *notif.client_slot.lock().unwrap() = Some(Arc::clone(&client));

    let count: u32 = client
        .call(&ctx, "send_notifications", &[raw("10")])
        .expect("send_notifications");
    assert_eq!(count, 10);

    // Wait briefly for the 10 notifications to drain in order.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while notif.seen.lock().unwrap().len() < 10 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*notif.seen.lock().unwrap(), (0..10).collect::<Vec<u32>>());
    assert!(notif.reentrant_ok.load(Ordering::SeqCst));
    client.close_and_wait();
    assert!(notif.closed.load(Ordering::SeqCst));

    // 2. Q36: null-id error reply kills connection with exact ERR_UNKNOWN_RESPONSE_ID.
    let c_q36 = dial(
        &ctx,
        &srv.url,
        DialOptions::default().without_pong_deadline(),
    )
    .expect("dial");
    let err = c_q36
        .call::<serde_json::Value>(&ctx, "send_null_id_error", &[])
        .unwrap_err();
    assert_eq!(err.to_string(), ERR_UNKNOWN_RESPONSE_ID);
    assert_eq!(c_q36.wait_err().to_string(), ERR_UNKNOWN_RESPONSE_ID);

    // 3. Peer Close 1001 ("going away") yields exact gorilla CloseError text.
    let c_close = dial(
        &ctx,
        &srv.url,
        DialOptions::default().without_pong_deadline(),
    )
    .expect("dial");
    let err = c_close
        .call::<serde_json::Value>(&ctx, "close_going_away", &[])
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "websocket: close 1001 (going away): shutting down"
    );

    // 4. Abrupt TCP drop without close frame yields exact gorilla 1006 unexpected EOF text.
    let c_drop = dial(
        &ctx,
        &srv.url,
        DialOptions::default().without_pong_deadline(),
    )
    .expect("dial");
    let err = c_drop
        .call::<serde_json::Value>(&ctx, "abrupt_drop", &[])
        .unwrap_err();
    assert_eq!(err.to_string(), ERR_ABNORMAL_EOF);

    // 5. OQ6 (a) / Q17 / Q35: close_and_wait waits for active handler and drops remaining queued notifications.
    struct SlowNotifier {
        entered: crossbeam_channel::Sender<()>,
        processed: AtomicUsize,
    }
    impl Notifier for SlowNotifier {
        fn notify(&self, _method: &str, _params: Option<Box<RawValue>>) -> Result<(), AnyError> {
            let n = self.processed.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = self.entered.send(());
                std::thread::sleep(Duration::from_millis(80));
            }
            Ok(())
        }
    }
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let slow = Arc::new(SlowNotifier {
        entered: entered_tx,
        processed: AtomicUsize::new(0),
    });
    let c_slow = dial(
        &ctx,
        &srv.url,
        DialOptions::default()
            .with_notifier(slow.clone())
            .without_pong_deadline(),
    )
    .expect("dial");
    let _: u32 = c_slow
        .call(&ctx, "send_notifications", &[raw("20")])
        .expect("send 20");
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("handler entered");
    // Closing while handler #0 is sleeping must wait for #0 to finish and drop queued #1..#19!
    c_slow.close_and_wait();
    assert_eq!(slow.processed.load(Ordering::SeqCst), 1);
}
