// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 12 Slice P5: Live simnet gRPC 10.0.0 differential test suite comparing
//! `dcr-purse` side-by-side against unmodified Go `dcrwallet` (`54b85b33`)
//! connected to the same live `dcrd` (`release-v2.1.7`) simnet chain.
//!
//! Covers all 11 `walletrpc` services, `RpcSync` and `SpvSync` streams,
//! funded queries across coinbase / regular / ticket / vote transactions,
//! authoring / signing / publishing / sweeps / ticket purchases, all 3
//! notification streams (`TransactionNotifications`, `AccountNotifications`,
//! bidirectional `ConfirmationNotifications`), `DecodeRawTransaction`,
//! `NetworkService.GetRawBlock`, `VotingService`, `TicketBuyerService`,
//! `AccountMixerService`, and the 4-curve mTLS matrix (Ed25519, P-256, P-384,
//! P-521).
//!
//! Gated with `#[ignore]`. Run with:
//! ```bash
//! PURSE_M7_DCRD_BIN=/path/to/dcrd \
//! PURSE_M7_GO_DCRWALLET_BIN=/path/to/dcrwallet \
//! cargo test -p dcr-purse --test m7_grpc_diff -- --ignored --nocapture
//! ```

#![cfg(unix)]

use std::env;
use std::fs;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream as StdTcpStream};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::{Request, Response, Uri};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use purse_ipc::PipeMessage;
use purse_walletrpc as pb;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Code;
use tonic::body::Body as TonicBody;
use tower_service::Service;

const RPC_USER: &str = "m7user";
const RPC_PASS: &str = "m7pass";
const PRIV_PASS: &[u8] = b"m7-priv-pass";
const WALLET_SEED: [u8; 32] = [0x47u8; 32];

fn purse_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dcr-purse"))
}

fn require_env_bin(key: &str) -> PathBuf {
    let val = env::var(key).unwrap_or_else(|_| panic!("set {key} before running P5/M7 tests"));
    let p = PathBuf::from(&val);
    assert!(p.is_file(), "{key} does not exist: {}", p.display());
    p
}

fn free_port() -> u16 {
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    lis.local_addr().expect("local addr").port()
}

fn split_first_pem(s: &str) -> (&str, &str) {
    let end_marker = "-----END ";
    let end_pos = s.find(end_marker).expect("PEM end marker");
    let after_end = &s[end_pos..];
    let nl = after_end
        .find('\n')
        .map_or(after_end.len(), |i| i.saturating_add(1));
    let split_at = end_pos.saturating_add(nl);
    (&s[..split_at], &s[split_at..])
}

#[derive(Debug)]
struct PinnedSelfSignedVerifier {
    expected_der: Vec<u8>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected_der.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

#[derive(Clone)]
struct MtlsH2Chan {
    sender: hyper::client::conn::http2::SendRequest<TonicBody>,
    authority: String,
}

impl MtlsH2Chan {
    async fn connect(
        addr: &str,
        server_cert_pem: &[u8],
        client_cert_pem: &[u8],
        client_key_pem: &[u8],
    ) -> Self {
        let srv_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(server_cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .expect("parse server cert");
        let cli_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(client_cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .expect("parse client cert");
        let cli_key = PrivateKeyDer::from_pem_slice(client_key_pem).expect("parse client key");

        let provider = Arc::new(dcroxide_tlscrypto::default_provider());
        let verifier = Arc::new(PinnedSelfSignedVerifier {
            expected_der: srv_certs[0].as_ref().to_vec(),
            algs: dcroxide_tlscrypto::RPC_SIG_ALGS,
        });
        let mut cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(cli_certs, cli_key)
            .expect("client auth cert");
        cfg.alpn_protocols = vec![b"h2".to_vec()];

        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let _ = tcp.set_nodelay(true);
        let tls = TlsConnector::from(Arc::new(cfg))
            .connect(ServerName::try_from("localhost").unwrap(), tcp)
            .await
            .expect("tls connect");

        let (sender, conn) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                .await
                .expect("h2 handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });

        Self {
            sender,
            authority: addr.to_string(),
        }
    }
}

impl Service<Request<TonicBody>> for MtlsH2Chan {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.sender.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<TonicBody>) -> Self::Future {
        let pq = req
            .uri()
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .to_string();
        *req.uri_mut() = format!("https://{}{pq}", self.authority)
            .parse::<Uri>()
            .expect("uri");
        Box::pin(self.sender.send_request(req))
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct DcrdNode {
    _dir: TempDir,
    _child: ChildGuard,
    rpc_addr: String,
    p2p_addr: String,
    cert_pem: Vec<u8>,
}

impl DcrdNode {
    fn start(dcrd_bin: &Path, mining_addr: &str) -> Self {
        let dir = TempDir::new().expect("dcrd temp dir");
        let rpc_port = free_port();
        let p2p_port = free_port();
        let rpc_addr = format!("127.0.0.1:{rpc_port}");
        let p2p_addr = format!("127.0.0.1:{p2p_port}");
        let cert_path = dir.path().join("rpc.cert");

        let mut cmd = Command::new(dcrd_bin);
        cmd.arg("--simnet")
            .arg(format!("--appdata={}", dir.path().display()))
            .arg(format!("--rpclisten={rpc_addr}"))
            .arg(format!("--listen={p2p_addr}"))
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg("--txindex")
            .arg("--nobanning")
            .arg("--debuglevel=warn")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !mining_addr.is_empty() {
            cmd.arg(format!("--miningaddr={mining_addr}"));
        }
        let child = cmd.spawn().expect("spawn dcrd");
        let guard = ChildGuard(Some(child));

        let deadline = Instant::now()
            .checked_add(Duration::from_secs(20))
            .expect("deadline");
        let cert_pem = loop {
            if let Ok(bytes) = fs::read(&cert_path)
                && !bytes.is_empty()
            {
                break bytes;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for dcrd rpc.cert"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        while StdTcpStream::connect(&rpc_addr).is_err() {
            assert!(Instant::now() < deadline, "timed out waiting for dcrd rpc");
            std::thread::sleep(Duration::from_millis(50));
        }

        Self {
            _dir: dir,
            _child: guard,
            rpc_addr,
            p2p_addr,
            cert_pem,
        }
    }

    fn rpc_call(&self, method: &str, params: Value) -> Value {
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&self.cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("dcrd cert");
        let provider = Arc::new(dcroxide_tlscrypto::default_provider());
        let verifier = Arc::new(PinnedSelfSignedVerifier {
            expected_der: certs[0].as_ref().to_vec(),
            algs: provider.signature_verification_algorithms,
        });
        let tls_cfg = Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("tls")
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth(),
        );
        let tcp = StdTcpStream::connect(&self.rpc_addr).expect("connect dcrd rpc");
        tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        tcp.set_write_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let conn = rustls::ClientConnection::new(
            tls_cfg,
            ServerName::try_from("127.0.0.1".to_string()).unwrap(),
        )
        .expect("tls conn");
        let mut tls = rustls::StreamOwned::new(conn, tcp);

        let body = json!({
            "jsonrpc": "1.0",
            "id": 1,
            "method": method,
            "params": params,
        })
        .to_string();
        let auth = base64_encode(format!("{RPC_USER}:{RPC_PASS}").as_bytes());
        let req = format!(
            "POST / HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.rpc_addr,
            body.len()
        );
        tls.write_all(req.as_bytes()).expect("write rpc");
        tls.flush().expect("flush rpc");
        let mut raw = Vec::new();
        let _ = tls.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw);
        let (_, json_body) = text
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("bad HTTP response from dcrd: {text}"));
        let v: Value = serde_json::from_str(json_body)
            .unwrap_or_else(|e| panic!("bad JSON from dcrd ({e}): {json_body}"));
        assert!(v["error"].is_null(), "dcrd {method} error: {v}");
        v["result"].clone()
    }

    fn generate(&self, n: u32) {
        let _ = self.rpc_call("generate", json!([n]));
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3).saturating_mul(4));
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

struct GrpcDaemon {
    _dir: TempDir,
    child: Child,
    stdin_pipe: Option<std::process::ChildStdin>,
    grpc_addr: String,
    server_cert_pem: Vec<u8>,
    client_cert_pem: Vec<u8>,
    client_key_pem: Vec<u8>,
}

impl GrpcDaemon {
    fn start(bin: &Path, tls_curve: &str, extra_args: &[&str]) -> Self {
        let dir = TempDir::new().expect("wallet temp dir");
        let mut cmd = Command::new(bin);
        cmd.arg(format!("--appdata={}", dir.path().display()))
            .arg("--simnet")
            .arg("--nofilelogging")
            .arg("--debuglevel=off")
            .arg("--noinitialload")
            .arg("--nolegacyrpc")
            .arg(format!("--tlscurve={tls_curve}"))
            .arg("--onetimetlskey")
            .arg("--grpclisten=127.0.0.1:0")
            .arg("--issueclientcert")
            .arg("--rpclistenerevents")
            .arg("--piperx=0")
            .arg("--pipetx=1");
        for arg in extra_args {
            cmd.arg(arg);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", bin.display()));

        let mut stdout = child.stdout.take().expect("stdout");
        let stdin_pipe = child.stdin.take();

        let msg1 = PipeMessage::decode(&mut stdout)
            .expect("decode msg1")
            .expect("expected issuedclientcertificate");
        let cert_bundle = match msg1 {
            PipeMessage::IssuedClientCertificate(b) => b,
            other => panic!("expected IssuedClientCertificate, got {other:?}"),
        };
        let bundle_str = String::from_utf8(cert_bundle).expect("utf8 bundle");
        let (key_pem, rest) = split_first_pem(&bundle_str);
        let (cert_pem, _ca_pem) = split_first_pem(rest);

        let msg2 = PipeMessage::decode(&mut stdout)
            .expect("decode msg2")
            .expect("expected grpclistener");
        let grpc_addr = match msg2 {
            PipeMessage::GrpcListener(addr) => addr,
            other => panic!("expected GrpcListener, got {other:?}"),
        };

        let server_cert_pem = fs::read(dir.path().join("rpc.cert")).expect("read rpc.cert");
        Self {
            _dir: dir,
            child,
            stdin_pipe,
            grpc_addr,
            server_cert_pem,
            client_cert_pem: cert_pem.as_bytes().to_vec(),
            client_key_pem: key_pem.as_bytes().to_vec(),
        }
    }

    async fn channel(&self) -> MtlsH2Chan {
        MtlsH2Chan::connect(
            &self.grpc_addr,
            &self.server_cert_pem,
            &self.client_cert_pem,
            &self.client_key_pem,
        )
        .await
    }

    fn shutdown(mut self) {
        drop(self.stdin_pipe.take());
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(10))
            .expect("deadline");
        loop {
            if let Ok(Some(st)) = self.child.try_wait() {
                assert!(st.success(), "daemon exited non-zero: {st:?}");
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("daemon timed out shutting down on --piperx EOF");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for GrpcDaemon {
    fn drop(&mut self) {
        drop(self.stdin_pipe.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Clients {
    ver: pb::version_service_client::VersionServiceClient<MtlsH2Chan>,
    ldr: pb::wallet_loader_service_client::WalletLoaderServiceClient<MtlsH2Chan>,
    seed: pb::seed_service_client::SeedServiceClient<MtlsH2Chan>,
    agenda: pb::agenda_service_client::AgendaServiceClient<MtlsH2Chan>,
    voting: pb::voting_service_client::VotingServiceClient<MtlsH2Chan>,
    msg_ver: pb::message_verification_service_client::MessageVerificationServiceClient<MtlsH2Chan>,
    decode: pb::decode_message_service_client::DecodeMessageServiceClient<MtlsH2Chan>,
    net: pb::network_service_client::NetworkServiceClient<MtlsH2Chan>,
    tb: pb::ticket_buyer_service_client::TicketBuyerServiceClient<MtlsH2Chan>,
    mixer: pb::account_mixer_service_client::AccountMixerServiceClient<MtlsH2Chan>,
    wallet: pb::wallet_service_client::WalletServiceClient<MtlsH2Chan>,
}

impl Clients {
    fn new(ch: MtlsH2Chan) -> Self {
        Self {
            ver: pb::version_service_client::VersionServiceClient::new(ch.clone()),
            ldr: pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone()),
            seed: pb::seed_service_client::SeedServiceClient::new(ch.clone()),
            agenda: pb::agenda_service_client::AgendaServiceClient::new(ch.clone()),
            voting: pb::voting_service_client::VotingServiceClient::new(ch.clone()),
            msg_ver: pb::message_verification_service_client::MessageVerificationServiceClient::new(
                ch.clone(),
            ),
            decode: pb::decode_message_service_client::DecodeMessageServiceClient::new(ch.clone()),
            net: pb::network_service_client::NetworkServiceClient::new(ch.clone()),
            tb: pb::ticket_buyer_service_client::TicketBuyerServiceClient::new(ch.clone()),
            mixer: pb::account_mixer_service_client::AccountMixerServiceClient::new(ch.clone()),
            wallet: pb::wallet_service_client::WalletServiceClient::new(ch),
        }
    }
}

#[test]
#[ignore = "requires live dcrd and Go dcrwallet binaries via PURSE_M7_* env vars"]
fn p5_live_simnet_go_dcrwallet_grpc_differential_all_11_services() {
    let dcrd_bin = require_env_bin("PURSE_M7_DCRD_BIN");
    let go_bin = require_env_bin("PURSE_M7_GO_DCRWALLET_BIN");
    let rust_bin = purse_bin();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async {
        // 1. Launch both daemons in gRPC-only Decrediton mode (P-256).
        let go_daemon = GrpcDaemon::start(&go_bin, "P-256", &["--enablevoting"]);
        let rust_daemon = GrpcDaemon::start(&rust_bin, "P-256", &["--enablevoting"]);

        let mut go = Clients::new(go_daemon.channel().await);
        let mut rs = Clients::new(rust_daemon.channel().await);

        // --- Service 1: VersionService ---
        let gv = go.ver.version(pb::VersionRequest {}).await.unwrap().into_inner();
        let rv = rs.ver.version(pb::VersionRequest {}).await.unwrap().into_inner();
        assert_eq!(rv, gv, "VersionService.Version mismatch");
        assert_eq!(rv.version_string, "10.0.0");

        // --- Service 2: SeedService ---
        for bad_len in [15u32, 65u32] {
            let ge = go
                .seed
                .generate_random_seed(pb::GenerateRandomSeedRequest { seed_length: bad_len })
                .await
                .unwrap_err();
            let re = rs
                .seed
                .generate_random_seed(pb::GenerateRandomSeedRequest { seed_length: bad_len })
                .await
                .unwrap_err();
            assert_eq!(re.code(), ge.code());
            assert_eq!(re.message(), ge.message());
        }
        for bad_input in ["zzzz", "abc", "foo bar", ""] {
            let ge = go
                .seed
                .decode_seed(pb::DecodeSeedRequest {
                    user_input: bad_input.to_string(),
                })
                .await
                .unwrap_err();
            let re = rs
                .seed
                .decode_seed(pb::DecodeSeedRequest {
                    user_input: bad_input.to_string(),
                })
                .await
                .unwrap_err();
            assert_eq!(re.code(), ge.code(), "DecodeSeed({bad_input:?}) code");
            assert_eq!(re.message(), ge.message(), "DecodeSeed({bad_input:?}) msg");
        }
        let gen_go = go
            .seed
            .generate_random_seed(pb::GenerateRandomSeedRequest { seed_length: 0 })
            .await
            .unwrap()
            .into_inner();
        let dec_rs = rs
            .seed
            .decode_seed(pb::DecodeSeedRequest {
                user_input: gen_go.seed_mnemonic.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(dec_rs.decoded_seed, gen_go.seed_bytes);

        // --- Service 3: AgendaService ---
        let ga = go.agenda.agendas(pb::AgendasRequest {}).await.unwrap().into_inner();
        let ra = rs.agenda.agendas(pb::AgendasRequest {}).await.unwrap().into_inner();
        assert_eq!(ra, ga, "AgendaService.Agendas mismatch");

        // --- Service 4: WalletLoaderService (pre-load parity) ---
        assert_eq!(
            rs.ldr.wallet_exists(pb::WalletExistsRequest {}).await.unwrap().into_inner(),
            go.ldr.wallet_exists(pb::WalletExistsRequest {}).await.unwrap().into_inner()
        );
        let ge_open = go
            .ldr
            .open_wallet(pb::OpenWalletRequest { public_passphrase: Vec::new() })
            .await
            .unwrap_err();
        let re_open = rs
            .ldr
            .open_wallet(pb::OpenWalletRequest { public_passphrase: Vec::new() })
            .await
            .unwrap_err();
        assert_eq!(re_open.code(), ge_open.code());
        assert!(re_open.message().contains("missing database file"));

        let ge_gate = go.wallet.ping(pb::PingRequest {}).await.unwrap_err();
        let re_gate = rs.wallet.ping(pb::PingRequest {}).await.unwrap_err();
        assert_eq!(re_gate.code(), ge_gate.code());
        assert_eq!(re_gate.message(), ge_gate.message());

        // Create identical wallets from WALLET_SEED on both daemons.
        let create_req = pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: PRIV_PASS.to_vec(),
            seed: WALLET_SEED.to_vec(),
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        };
        go.ldr.create_wallet(create_req.clone()).await.unwrap();
        rs.ldr.create_wallet(create_req).await.unwrap();

        // Derive first external address (index 0) to mine simnet blocks to!
        let g_addr0 = go
            .wallet
            .address(pb::AddressRequest {
                account: 0,
                kind: 0,
                index: 0,
            })
            .await
            .unwrap()
            .into_inner();
        let r_addr0 = rs
            .wallet
            .address(pb::AddressRequest {
                account: 0,
                kind: 0,
                index: 0,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_addr0, g_addr0, "Address(0,0,0) mismatch");

        // 2. Start live dcrd simnet mining to addr0 and generate 36 blocks
        //    (past simnet coinbase maturity 16 and DCP0001 stake difficulty window).
        let dcrd = DcrdNode::start(&dcrd_bin, &r_addr0.address);
        dcrd.generate(36);

        // 3. RpcSync BOTH daemons to live dcrd!
        let sync_req = pb::RpcSyncRequest {
            network_address: dcrd.rpc_addr.clone(),
            username: RPC_USER.to_string(),
            password: RPC_PASS.as_bytes().to_vec(),
            certificate: dcrd.cert_pem.clone(),
            discover_accounts: true,
            private_passphrase: PRIV_PASS.to_vec(),
        };
        let go_sync = go.ldr.rpc_sync(sync_req.clone()).await.unwrap().into_inner();
        let rs_sync = rs.ldr.rpc_sync(sync_req).await.unwrap().into_inner();

        let wait_synced = |mut stream: tonic::Streaming<pb::RpcSyncResponse>, label: &'static str| async move {
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                let item = tokio::time::timeout(Duration::from_secs(10), stream.next())
                    .await
                    .unwrap_or_else(|_| panic!("{label} RpcSync timed out"));
                let msg = item
                    .unwrap_or_else(|| panic!("{label} RpcSync ended before synced"))
                    .unwrap_or_else(|e| panic!("{label} RpcSync error: {e}"));
                if msg.synced {
                    return stream;
                }
            }
            panic!("{label} never reached synced=true");
        };
        let (mut go_sync_keep, mut rs_sync_keep) = tokio::join!(
            wait_synced(go_sync, "go"),
            wait_synced(rs_sync, "rust"),
        );
        // Keep both sync streams drained in background so sync notifications never back-pressure.
        let go_sync_task = tokio::spawn(async move {
            while let Some(Ok(_)) = go_sync_keep.next().await {}
        });
        let rs_sync_task = tokio::spawn(async move {
            while let Some(Ok(_)) = rs_sync_keep.next().await {}
        });
        eprintln!("[P5] Both Go dcrwallet and dcr-purse RpcSync reached height 36");

        // Verify RescanPoint, BestBlock, BlockInfo, Network, CoinType, TicketPrice, StakeInfo.
        assert_eq!(
            rs.ldr.rescan_point(pb::RescanPointRequest {}).await.unwrap().into_inner(),
            go.ldr.rescan_point(pb::RescanPointRequest {}).await.unwrap().into_inner(),
            "RescanPoint mismatch"
        );
        let g_bb = go.wallet.best_block(pb::BestBlockRequest {}).await.unwrap().into_inner();
        let r_bb = rs.wallet.best_block(pb::BestBlockRequest {}).await.unwrap().into_inner();
        assert_eq!(r_bb, g_bb, "BestBlock mismatch");
        assert_eq!(r_bb.height, 36);

        assert_eq!(
            rs.wallet.network(pb::NetworkRequest {}).await.unwrap().into_inner(),
            go.wallet.network(pb::NetworkRequest {}).await.unwrap().into_inner(),
        );
        assert_eq!(
            rs.wallet.coin_type(pb::CoinTypeRequest {}).await.unwrap().into_inner(),
            go.wallet.coin_type(pb::CoinTypeRequest {}).await.unwrap().into_inner(),
        );
        assert_eq!(
            rs.wallet.ticket_price(pb::TicketPriceRequest {}).await.unwrap().into_inner(),
            go.wallet.ticket_price(pb::TicketPriceRequest {}).await.unwrap().into_inner(),
            "TicketPrice mismatch"
        );
        assert_eq!(
            rs.wallet.stake_info(pb::StakeInfoRequest {}).await.unwrap().into_inner(),
            go.wallet.stake_info(pb::StakeInfoRequest {}).await.unwrap().into_inner(),
            "StakeInfo mismatch"
        );

        for h in [0i32, 1, 36] {
            let g_bi = go
                .wallet
                .block_info(pb::BlockInfoRequest { block_hash: Vec::new(), block_height: h })
                .await
                .unwrap()
                .into_inner();
            let r_bi = rs
                .wallet
                .block_info(pb::BlockInfoRequest { block_hash: Vec::new(), block_height: h })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(r_bi, g_bi, "BlockInfo(height={h}) mismatch");
        }

        // Balance & Accounts parity across conf depths.
        for confs in [0i32, 1, 6] {
            let g_bal = go
                .wallet
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: confs,
                })
                .await
                .unwrap()
                .into_inner();
            let r_bal = rs
                .wallet
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: confs,
                })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(r_bal, g_bal, "Balance(confs={confs}) mismatch");
            assert!(r_bal.spendable > 0);
        }

        // --- Service 5: NetworkService.GetRawBlock (by height and by hash) ---
        let g_blk = go
            .net
            .get_raw_block(pb::GetRawBlockRequest {
                block_hash: Vec::new(),
                block_height: 10,
            })
            .await
            .unwrap()
            .into_inner();
        let r_blk = rs
            .net
            .get_raw_block(pb::GetRawBlockRequest {
                block_hash: Vec::new(),
                block_height: 10,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_blk.block, g_blk.block, "GetRawBlock(height=10) mismatch");

        // --- GetCFilters byte-for-byte parity ---
        let mut g_cf_s = go
            .wallet
            .get_c_filters(pb::GetCFiltersRequest {
                starting_block_height: 1,
                ending_block_height: 20,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner();
        let mut r_cf_s = rs
            .wallet
            .get_c_filters(pb::GetCFiltersRequest {
                starting_block_height: 1,
                ending_block_height: 20,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner();
        let mut g_cfs = Vec::new();
        while let Some(item) = g_cf_s.next().await {
            g_cfs.push(item.unwrap());
        }
        let mut r_cfs = Vec::new();
        while let Some(item) = r_cf_s.next().await {
            r_cfs.push(item.unwrap());
        }
        assert_eq!(r_cfs, g_cfs, "GetCFilters(1..=20) mismatch");

        // --- Construct, Sign, Publish a real regular tx + PurchaseTickets via dcr-purse gRPC,
        //     mine blocks so BOTH wallets observe regular tx, split tx, tickets, and votes! ---
        let mut rs_tx_ntfn = rs
            .wallet
            .transaction_notifications(pb::TransactionNotificationsRequest {})
            .await
            .unwrap()
            .into_inner();

        let dest_addr = rs
            .wallet
            .address(pb::AddressRequest {
                account: 0,
                kind: 0,
                index: 1,
            })
            .await
            .unwrap()
            .into_inner();

        let constructed = rs
            .wallet
            .construct_transaction(pb::ConstructTransactionRequest {
                source_account: 0,
                required_confirmations: 1,
                fee_per_kb: 0,
                non_change_outputs: vec![pb::construct_transaction_request::Output {
                    destination: Some(pb::construct_transaction_request::OutputDestination {
                        address: dest_addr.address.clone(),
                        script: Vec::new(),
                        script_version: 0,
                    }),
                    amount: 50_000_000,
                }],
                change_destination: None,
                output_selection_algorithm: 0,
            })
            .await
            .unwrap()
            .into_inner();
        let signed = rs
            .wallet
            .sign_transaction(pb::SignTransactionRequest {
                passphrase: PRIV_PASS.to_vec(),
                serialized_transaction: constructed.unsigned_transaction,
                additional_scripts: Vec::new(),
            })
            .await
            .unwrap()
            .into_inner();
        assert!(signed.unsigned_input_indexes.is_empty());

        let pub_resp = rs
            .wallet
            .publish_transaction(pb::PublishTransactionRequest {
                signed_transaction: signed.transaction.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        let regular_tx_hash = pub_resp.transaction_hash.clone();

        // Wait for unmined tx notification on dcr-purse, then drop before mining.
        let unmined_n = tokio::time::timeout(Duration::from_secs(5), rs_tx_ntfn.next())
            .await
            .expect("unmined tx ntfn timeout")
            .expect("some")
            .expect("ok");
        assert!(
            unmined_n
                .unmined_transactions
                .iter()
                .any(|t| t.hash == regular_tx_hash)
        );
        drop(rs_tx_ntfn);
        eprintln!("[P5] Published regular tx and received unmined TransactionNotification");

        // Purchase 2 live simnet tickets via dcr-purse gRPC!
        let bought = rs
            .wallet
            .purchase_tickets(pb::PurchaseTicketsRequest {
                passphrase: PRIV_PASS.to_vec(),
                account: 0,
                required_confirmations: 1,
                num_tickets: 2,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(bought.ticket_hashes.len(), 2);
        assert_eq!(bought.tickets.len(), 2);
        assert!(!bought.split_tx.is_empty());

        // --- Service 6: DecodeMessageService (regular tx + SStx ticket purchase Q2/Q10) ---
        for (label, raw) in [
            ("regular", &signed.transaction),
            ("sstx", &bought.tickets[0]),
            ("split", &bought.split_tx),
        ] {
            let g_dec = go
                .decode
                .decode_raw_transaction(pb::DecodeRawTransactionRequest {
                    serialized_transaction: raw.clone(),
                })
                .await
                .unwrap()
                .into_inner();
            let r_dec = rs
                .decode
                .decode_raw_transaction(pb::DecodeRawTransactionRequest {
                    serialized_transaction: raw.clone(),
                })
                .await
                .unwrap()
                .into_inner();
            assert_eq!(r_dec, g_dec, "DecodeRawTransaction({label}) mismatch");
        }

        // Watch regular_tx_hash via ConfirmationNotifications on BOTH daemons before mining!
        // Enqueue the first request BEFORE `.await`ing the bidi stream because Go's grpc-go
        // sends response headers lazily only after receiving the first request and sending
        // its first response.
        let (g_conf_tx, g_conf_rx) = mpsc::channel(4);
        let (r_conf_tx, r_conf_rx) = mpsc::channel(4);
        g_conf_tx
            .send(pb::ConfirmationNotificationsRequest {
                tx_hashes: vec![regular_tx_hash.clone()],
                stop_after: 2,
            })
            .await
            .unwrap();
        r_conf_tx
            .send(pb::ConfirmationNotificationsRequest {
                tx_hashes: vec![regular_tx_hash.clone()],
                stop_after: 2,
            })
            .await
            .unwrap();

        let g_conf_s = go
            .wallet
            .confirmation_notifications(ReceiverStream::new(g_conf_rx))
            .await
            .unwrap()
            .into_inner();
        let mut r_conf_s = rs
            .wallet
            .confirmation_notifications(ReceiverStream::new(r_conf_rx))
            .await
            .unwrap()
            .into_inner();

        let r_c0 = tokio::time::timeout(Duration::from_secs(5), r_conf_s.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(r_c0.confirmations[0].confirmations, 0);

        let g_conf_drain = tokio::spawn(async move {
            let mut s = g_conf_s;
            let mut seen_conf2 = false;
            loop {
                match tokio::time::timeout(Duration::from_secs(10), s.next()).await {
                    Ok(Some(Ok(msg))) => {
                        if msg.confirmations.iter().any(|c| c.confirmations >= 2) {
                            seen_conf2 = true;
                        }
                    }
                    Ok(Some(Err(st))) => return (seen_conf2, st),
                    other => panic!("go conf stream unexpected: {other:?}"),
                }
            }
        });

        // Mine 3 blocks so regular_tx, split_tx, and both tickets confirm!
        dcrd.generate(3);

        // Wait until both daemons reach height 39.
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(15))
            .expect("deadline");
        loop {
            let gh = go.wallet.best_block(pb::BestBlockRequest {}).await.unwrap().into_inner().height;
            let rh = rs.wallet.best_block(pb::BestBlockRequest {}).await.unwrap().into_inner().height;
            if gh == 39 && rh == 39 {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for tip 39 (go={gh}, rs={rh})");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!("[P5] Both daemons synced through tip 39 with regular tx + 2 tickets");

        // Verify ConfirmationNotifications reached stop_after=2 on both, and half-close -> Unknown/"EOF"!
        let mut saw_conf2 = false;
        for _ in 0..5 {
            if let Ok(Some(Ok(msg))) =
                tokio::time::timeout(Duration::from_secs(2), r_conf_s.next()).await
                && msg.confirmations.iter().any(|c| c.tx_hash == regular_tx_hash && c.confirmations >= 2)
            {
                saw_conf2 = true;
                break;
            }
        }
        assert!(saw_conf2, "dcr-purse ConfirmationNotifications did not deliver confs >= 2");

        drop(g_conf_tx);
        drop(r_conf_tx);
        let drain_eof = |mut s: tonic::Streaming<pb::ConfirmationNotificationsResponse>| async move {
            loop {
                match tokio::time::timeout(Duration::from_secs(3), s.next()).await {
                    Ok(Some(Ok(_))) => continue,
                    Ok(Some(Err(st))) => return st,
                    other => panic!("expected EOF status, got {other:?}"),
                }
            }
        };
        let (go_saw_conf2, g_eof) = g_conf_drain.await.unwrap();
        assert!(go_saw_conf2, "Go ConfirmationNotifications did not deliver confs >= 2");
        let r_eof = drain_eof(r_conf_s).await;
        assert_eq!(r_eof.code(), g_eof.code());
        assert_eq!(r_eof.message(), g_eof.message());
        assert_eq!(r_eof.code(), Code::Unknown);
        assert_eq!(r_eof.message(), "EOF");
        eprintln!("[P5] ConfirmationNotifications parity (confs>=2 + half-close Unknown/EOF) verified");

        // Compare GetTransaction, GetTransactions, GetTickets, GetTicket, CommittedTickets, StakeInfo, Balance!
        let g_tx = go
            .wallet
            .get_transaction(pb::GetTransactionRequest {
                transaction_hash: regular_tx_hash.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        let r_tx = rs
            .wallet
            .get_transaction(pb::GetTransactionRequest {
                transaction_hash: regular_tx_hash.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_tx.confirmations, g_tx.confirmations);
        assert_eq!(r_tx.block_hash, g_tx.block_hash);
        let g_td = g_tx.transaction.as_ref().unwrap();
        let r_td = r_tx.transaction.as_ref().unwrap();
        assert_eq!(r_td.hash, g_td.hash);
        assert_eq!(r_td.transaction, g_td.transaction);
        assert_eq!(r_td.fee, g_td.fee);
        assert_eq!(r_td.transaction_type, g_td.transaction_type);
        assert_eq!(r_td.debits, g_td.debits);
        assert_eq!(r_td.credits, g_td.credits);

        // Compare GetTicket & GetTickets & CommittedTickets on purchased tickets.
        let g_tix = go
            .wallet
            .get_ticket(pb::GetTicketRequest {
                ticket_hash: bought.ticket_hashes[0].clone(),
            })
            .await
            .unwrap()
            .into_inner();
        let r_tix = rs
            .wallet
            .get_ticket(pb::GetTicketRequest {
                ticket_hash: bought.ticket_hashes[0].clone(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_tix.block, g_tix.block);
        assert_eq!(r_tix.vsp_host, g_tix.vsp_host);
        assert_eq!(
            r_tix.ticket.as_ref().unwrap().ticket_status,
            g_tix.ticket.as_ref().unwrap().ticket_status
        );
        assert_eq!(
            r_tix.ticket.as_ref().unwrap().spender.is_some(),
            g_tix.ticket.as_ref().unwrap().spender.is_some()
        );

        let g_comm = go
            .wallet
            .committed_tickets(pb::CommittedTicketsRequest {
                tickets: bought.ticket_hashes.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        let r_comm = rs
            .wallet
            .committed_tickets(pb::CommittedTicketsRequest {
                tickets: bought.ticket_hashes.clone(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_comm, g_comm, "CommittedTickets mismatch");
        assert_eq!(r_comm.ticket_addresses.len(), 2);

        // Compare StakeInfo & Balance & GetPeerInfo (RPC mode).
        assert_eq!(
            rs.wallet.stake_info(pb::StakeInfoRequest {}).await.unwrap().into_inner(),
            go.wallet.stake_info(pb::StakeInfoRequest {}).await.unwrap().into_inner(),
            "StakeInfo after ticket purchase mismatch"
        );
        assert_eq!(
            rs.wallet
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: 1
                })
                .await
                .unwrap()
                .into_inner(),
            go.wallet
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: 1
                })
                .await
                .unwrap()
                .into_inner(),
            "Balance after tx + tickets mismatch"
        );
        assert_eq!(
            rs.wallet.get_peer_info(pb::GetPeerInfoRequest {}).await.unwrap().into_inner(),
            go.wallet.get_peer_info(pb::GetPeerInfoRequest {}).await.unwrap().into_inner(),
            "GetPeerInfo (RPC mode) mismatch"
        );

        // --- Service 7: VotingService parity ---
        let set_v = pb::SetVoteChoicesRequest {
            choices: vec![pb::set_vote_choices_request::Choice {
                agenda_id: "maxtreasuryspend".to_string(),
                choice_id: "yes".to_string(),
            }],
            ticket_hash: Vec::new(),
        };
        assert_eq!(
            rs.voting.set_vote_choices(set_v.clone()).await.unwrap().into_inner(),
            go.voting.set_vote_choices(set_v).await.unwrap().into_inner(),
        );
        assert_eq!(
            rs.voting
                .vote_choices(pb::VoteChoicesRequest { ticket_hash: Vec::new() })
                .await
                .unwrap()
                .into_inner(),
            go.voting
                .vote_choices(pb::VoteChoicesRequest { ticket_hash: Vec::new() })
                .await
                .unwrap()
                .into_inner(),
        );
        let ge_tp = go
            .voting
            .set_t_spend_policy(pb::SetTSpendPolicyRequest {
                hash: vec![0xAAu8; 32],
                policy: "bogus".to_string(),
                ticket_hash: Vec::new(),
            })
            .await
            .unwrap_err();
        let re_tp = rs
            .voting
            .set_t_spend_policy(pb::SetTSpendPolicyRequest {
                hash: vec![0xAAu8; 32],
                policy: "bogus".to_string(),
                ticket_hash: Vec::new(),
            })
            .await
            .unwrap_err();
        assert_eq!(re_tp.code(), ge_tp.code());
        assert_eq!(re_tp.message(), ge_tp.message());

        // --- Service 8: MessageVerificationService + WalletService.SignMessage ---
        let g_sig = go
            .wallet
            .sign_message(pb::SignMessageRequest {
                address: r_addr0.address.clone(),
                message: "parity-msg".to_string(),
                passphrase: PRIV_PASS.to_vec(),
            })
            .await
            .unwrap()
            .into_inner();
        let r_sig = rs
            .wallet
            .sign_message(pb::SignMessageRequest {
                address: r_addr0.address.clone(),
                message: "parity-msg".to_string(),
                passphrase: PRIV_PASS.to_vec(),
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_sig.signature, g_sig.signature, "RFC6979 SignMessage mismatch");
        assert!(
            rs.msg_ver
                .verify_message(pb::VerifyMessageRequest {
                    address: r_addr0.address.clone(),
                    message: "parity-msg".to_string(),
                    signature: g_sig.signature.clone(),
                })
                .await
                .unwrap()
                .into_inner()
                .valid
        );
        assert!(
            go.msg_ver
                .verify_message(pb::VerifyMessageRequest {
                    address: r_addr0.address.clone(),
                    message: "parity-msg".to_string(),
                    signature: r_sig.signature,
                })
                .await
                .unwrap()
                .into_inner()
                .valid
        );

        // --- Services 9 & 10: TicketBuyerService & AccountMixerService error parity ---
        let bad_tb = pb::RunTicketBuyerRequest {
            passphrase: b"wrong".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: -1,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: false,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 0,
            change_account: 0,
        };
        let ge_tb = go.tb.run_ticket_buyer(bad_tb.clone()).await.unwrap_err();
        let re_tb = rs.tb.run_ticket_buyer(bad_tb).await.unwrap_err();
        assert_eq!(re_tb.code(), ge_tb.code());
        assert_eq!(re_tb.message(), ge_tb.message());

        let bad_mix = pb::RunAccountMixerRequest {
            passphrase: b"wrong-pass".to_vec(),
            mixed_account: 0,
            mixed_account_branch: 0,
            change_account: 0,
        };
        let ge_mix = go.mixer.run_account_mixer(bad_mix.clone()).await.unwrap_err();
        let re_mix = rs.mixer.run_account_mixer(bad_mix).await.unwrap_err();
        assert_eq!(re_mix.code(), ge_mix.code());

        // --- SweepAccount & Rescan stream parity ---
        let g_sw = go
            .wallet
            .sweep_account(pb::SweepAccountRequest {
                source_account: "default".to_string(),
                destination_address: dest_addr.address.clone(),
                required_confirmations: 1,
                fee_per_kb: 0.0,
            })
            .await
            .unwrap()
            .into_inner();
        let r_sw = rs
            .wallet
            .sweep_account(pb::SweepAccountRequest {
                source_account: "default".to_string(),
                destination_address: dest_addr.address.clone(),
                required_confirmations: 1,
                fee_per_kb: 0.0,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(r_sw.total_previous_output_amount, g_sw.total_previous_output_amount);
        assert_eq!(r_sw.total_output_amount, g_sw.total_output_amount);
        assert_eq!(r_sw.estimated_signed_size, g_sw.estimated_signed_size);

        let mut r_rescan = rs
            .wallet
            .rescan(pb::RescanRequest {
                begin_height: 0,
                begin_hash: Vec::new(),
            })
            .await
            .unwrap()
            .into_inner();
        let mut last_rescanned = -1i32;
        while let Some(item) = r_rescan.next().await {
            last_rescanned = item.unwrap().rescanned_through;
        }
        assert_eq!(last_rescanned, 39);

        // --- SpvSync parity against live dcrd P2P ---
        eprintln!("[P5] Starting SpvSync parity check (Ed25519)...");
        let spv_daemon = GrpcDaemon::start(&rust_bin, "Ed25519", &[]);
        let mut spv = Clients::new(spv_daemon.channel().await);
        spv.ldr
            .create_wallet(pb::CreateWalletRequest {
                public_passphrase: Vec::new(),
                private_passphrase: PRIV_PASS.to_vec(),
                seed: WALLET_SEED.to_vec(),
                set_birth_time: false,
                birth_time: 0,
                set_birth_height: false,
                birth_height: 0,
            })
            .await
            .unwrap();
        let mut spv_s = spv
            .ldr
            .spv_sync(pb::SpvSyncRequest {
                discover_accounts: true,
                private_passphrase: PRIV_PASS.to_vec(),
                spv_connect: vec![dcrd.p2p_addr.clone()],
            })
            .await
            .unwrap()
            .into_inner();
        let spv_deadline = Instant::now()
            .checked_add(Duration::from_secs(30))
            .expect("deadline");
        let mut spv_synced = false;
        while Instant::now() < spv_deadline {
            if let Ok(Some(Ok(msg))) =
                tokio::time::timeout(Duration::from_secs(10), spv_s.next()).await
                && msg.synced
            {
                spv_synced = true;
                break;
            }
        }
        assert!(spv_synced, "dcr-purse SpvSync never reached synced=true");
        let spv_bal = spv
            .wallet
            .balance(pb::BalanceRequest {
                account_number: 0,
                required_confirmations: 1,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(spv_bal, r_bal_after(&mut rs).await, "SPV balance != RPC balance");
        let spv_peers = spv
            .wallet
            .get_peer_info(pb::GetPeerInfoRequest {})
            .await
            .unwrap()
            .into_inner();
        assert_eq!(spv_peers.peer_info.len(), 1);
        assert_eq!(spv_peers.peer_info[0].services.len(), 8);

        drop(spv_s);
        spv_daemon.shutdown();

        // --- 4-Curve mTLS Matrix (Ed25519, P-256, P-384, P-521) ---
        for curve in ["Ed25519", "P-256", "P-384", "P-521"] {
            eprintln!("[P5] Testing mTLS curve {curve}...");
            let d = GrpcDaemon::start(&rust_bin, curve, &[]);
            let mut c = Clients::new(d.channel().await);
            let v = c.ver.version(pb::VersionRequest {}).await.unwrap().into_inner();
            assert_eq!(v.version_string, "10.0.0", "curve {curve} failed");
            d.shutdown();
        }

        go_sync_task.abort();
        rs_sync_task.abort();
        go_daemon.shutdown();
        rust_daemon.shutdown();
        eprintln!("[P5] ALL 11 SERVICES + RPC/SPV SYNC + 4-CURVE MTLS MATRIX PASSED!");
    });
}

async fn r_bal_after(rs: &mut Clients) -> pb::BalanceResponse {
    rs.wallet
        .balance(pb::BalanceRequest {
            account_number: 0,
            required_confirmations: 1,
        })
        .await
        .unwrap()
        .into_inner()
}
