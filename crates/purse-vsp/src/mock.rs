// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! In-process mock VSP HTTP server for deterministic unit and state-machine
//! testing (spec 11 §11).
//!
//! Signs 200 responses with a real Ed25519 key via `dcroxide_tlscrypto` so
//! tests exercise the full HTTP framing, base64 encoding, and Ed25519 response
//! verification path end-to-end.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use dcroxide_tlscrypto::sign::KEY_PROVIDER;
use rustls::SignatureScheme;
use rustls::pki_types::PrivateKeyDer;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::sign::SigningKey;

use crate::ed25519::base64_std_encode;

/// Recorded HTTP request received by [`MockVspServer`].
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    /// HTTP method (`"GET"`, `"POST"`).
    pub method: String,
    /// Request path (e.g. `"/api/v3/feeaddress"`).
    pub path: String,
    /// Lowercase HTTP headers.
    pub headers: HashMap<String, String>,
    /// Raw request body bytes.
    pub body: Vec<u8>,
}

/// Response returned by a [`MockVspServer`] handler callback.
#[derive(Clone, Debug)]
pub struct MockResponse {
    /// HTTP status code (e.g. `200`, `400`, `500`).
    pub status: u16,
    /// Response body bytes.
    pub body: Vec<u8>,
    /// Optional explicit `VSP-Server-Signature` header override.
    /// When `None` and `status == 200`, the mock server signs `body` with its
    /// Ed25519 private key automatically.
    pub signature_override: Option<Option<String>>,
    /// Extra response headers.
    pub extra_headers: Vec<(String, String)>,
}

impl MockResponse {
    /// Builds a 200 OK JSON response automatically signed by the mock VSP.
    #[must_use]
    pub fn ok_signed(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            body: body.into(),
            signature_override: None,
            extra_headers: Vec::new(),
        }
    }

    /// Builds a non-200 HTTP response with no signature header.
    #[must_use]
    pub fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            signature_override: Some(None),
            extra_headers: Vec::new(),
        }
    }

    /// Builds a `vspd` JSON error response for the given error code and message.
    #[must_use]
    pub fn vsp_error(status: u16, code: i64, message: &str) -> Self {
        let body = serde_json::json!({ "code": code, "message": message })
            .to_string()
            .into_bytes();
        Self::status(status, body)
    }
}

/// Ed25519 keypair backed by `dcroxide_tlscrypto` for signing mock VSP responses.
pub struct MockEd25519Key {
    signing_key: Arc<dyn SigningKey>,
    pub_key: [u8; 32],
}

impl MockEd25519Key {
    /// Creates an Ed25519 keypair from a deterministic 32-byte seed.
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        // RFC 8410 Ed25519 PKCS#8 v1 wrapper (16-byte prefix + 32-byte seed).
        const PKCS8_PREFIX: [u8; 16] = [
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        let mut der = Vec::with_capacity(48);
        der.extend_from_slice(&PKCS8_PREFIX);
        der.extend_from_slice(&seed);

        let priv_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der));
        let signing_key = KEY_PROVIDER
            .load_private_key(priv_der)
            .expect("load Ed25519 signing key");
        let spki = signing_key
            .public_key()
            .expect("Ed25519 signing key exposes SPKI");
        let spki_bytes = spki.as_ref();
        // Ed25519 SPKI is 12-byte header + 32-byte raw public key.
        assert!(spki_bytes.len() >= 32, "unexpected Ed25519 SPKI length");
        let mut pub_key = [0u8; 32];
        pub_key.copy_from_slice(&spki_bytes[spki_bytes.len().saturating_sub(32)..]);
        Self {
            signing_key,
            pub_key,
        }
    }

    /// Returns the 32-byte raw Ed25519 public key.
    #[must_use]
    pub const fn pub_key(&self) -> &[u8; 32] {
        &self.pub_key
    }

    /// Signs `msg` using Ed25519.
    #[must_use]
    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let signer = self
            .signing_key
            .choose_scheme(&[SignatureScheme::ED25519])
            .expect("Ed25519 scheme");
        signer.sign(msg).expect("Ed25519 sign")
    }
}

type HandlerFn = Arc<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

/// In-process HTTP/1.1 mock VSP server listening on `127.0.0.1:<ephemeral>`.
pub struct MockVspServer {
    addr: SocketAddr,
    pub_key: [u8; 32],
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockVspServer {
    /// Starts a mock VSP server on `127.0.0.1:0` with a deterministic Ed25519
    /// seed and custom request handler.
    pub fn start(
        seed: [u8; 32],
        handler: impl Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    ) -> Self {
        let key = Arc::new(MockEd25519Key::from_seed(seed));
        let pub_key = *key.pub_key();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock VSP");
        listener
            .set_nonblocking(true)
            .expect("set nonblocking mock VSP");
        let addr = listener.local_addr().expect("mock VSP local_addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handler: HandlerFn = Arc::new(handler);

        let reqs_bg = Arc::clone(&requests);
        let stop_bg = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("mock-vsp".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = handle_conn(stream, &key, &handler, &reqs_bg);
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("spawn mock VSP thread");

        Self {
            addr,
            pub_key,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    /// Returns the base URL (e.g. `"http://127.0.0.1:12345"`).
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Returns the 32-byte raw Ed25519 public key.
    #[must_use]
    pub const fn pub_key(&self) -> &[u8; 32] {
        &self.pub_key
    }

    /// Returns the base64-encoded Ed25519 public key (suitable for `--vsp.pubkey`).
    #[must_use]
    pub fn pub_key_base64(&self) -> String {
        base64_std_encode(&self.pub_key)
    }

    /// Returns a snapshot of all requests received so far in arrival order.
    #[must_use]
    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for MockVspServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(
    mut stream: TcpStream,
    key: &MockEd25519Key,
    handler: &HandlerFn,
    requests: &Mutex<Vec<RecordedRequest>>,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    let recorded = RecordedRequest {
        method,
        path,
        headers,
        body,
    };
    requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(recorded.clone());

    let resp = handler(&recorded);
    let sig_hdr = match resp.signature_override {
        Some(explicit) => explicit,
        None if resp.status == 200 => Some(base64_std_encode(&key.sign(&resp.body))),
        None => None,
    };

    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        crate::errors::go_http_status_text(resp.status),
        resp.body.len()
    );
    if let Some(sig) = sig_hdr {
        head.push_str(&format!("VSP-Server-Signature: {sig}\r\n"));
    }
    for (k, v) in resp.extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");

    stream.write_all(head.as_bytes())?;
    stream.write_all(&resp.body)?;
    stream.flush()?;
    Ok(())
}
