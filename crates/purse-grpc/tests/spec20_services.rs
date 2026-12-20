// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 12 P2 integration tests covering all 9 Spec 20 gRPC services over
//! live TCP + mTLS + HTTP/2 (`GrpcServer` + `GrpcParityService` + `GrpcRouter`
//! + `LoaderReadiness`) using the generated `purse-walletrpc` tonic clients:
//!
//! 1. `SeedService` (`GenerateRandomSeed`, `DecodeSeed`)
//! 2. `AgendaService` (`Agendas`)
//! 3. `WalletLoaderService` (`WalletExists`, `CreateWallet` OQ3 (a) Q1 birthday
//!    fix, `CreateWatchingOnlyWallet`, `OpenWallet` `"missing database file"`,
//!    `CloseWallet` readiness revocation & reload rebind, `RescanPoint`,
//!    `RpcSync` / `SpvSync` pre-validation & exclusive sync guard)
//! 4. `VotingService` (`VoteChoices`, `SetVoteChoices`, `TSpendPolicies`,
//!    `SetTSpendPolicy` including Q15 RAW error, `TreasuryPolicies`,
//!    `SetTreasuryPolicy`)
//! 5. `MessageVerificationService` (`VerifyMessage`)
//! 6. `DecodeMessageService` (`DecodeRawTransaction` including Q2/Q10 odd SStx
//!    commitment outputs)
//! 7. `NetworkService` (`GetRawBlock` with no backend and mock `NetworkBackend`)
//! 8. `TicketBuyerService` (`RunTicketBuyer` exact 1–5 validation order)
//! 9. `AccountMixerService` (`RunAccountMixer` passphrase check & cancel status)
//! 10. `is_loopback` and `normalize_spv_address` helper tables.

use std::fs;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use dcroxide_certgen::{CertEnv, Curve, new_tls_cert_pair};
use dcroxide_chaincfg::{Params, mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PrivateKey;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{BlockHeader, Cursor, MsgBlock, MsgTx, OutPoint, TxIn, TxOut};
use http::{Request, Response, Uri};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use purse_ctx::{Cancel, Ctx};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, Kind, Op, e};
use purse_grpc::{
    GrpcRouter, GrpcServer, GrpcServerConfig, GrpcServiceContext, GrpcTlsConfig, LoaderReadiness,
    is_loopback, normalize_spv_address,
};
use purse_hdkeychain::ExtendedKey;
use purse_loader::Loader;
use purse_wallet::{
    Config as WalletConfig, FilterProof, GapPolicy, MixMessage, NetworkBackend, RescanSave,
};
use purse_walletrpc as pb;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tonic::Code;
use tonic::body::Body as TonicBody;
use tower_service::Service;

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

/// Real mTLS HTTP/2 tonic client channel backed by `hyper` + `tokio-rustls`.
#[derive(Clone)]
struct MtlsH2Channel {
    sender: hyper::client::conn::http2::SendRequest<TonicBody>,
    authority: String,
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_der: Vec<u8>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected_der.as_slice() {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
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
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &dcroxide_tlscrypto::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &dcroxide_tlscrypto::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        dcroxide_tlscrypto::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

impl MtlsH2Channel {
    async fn connect(addr: std::net::SocketAddr, cert_pem: &[u8], key_pem: &[u8]) -> Self {
        let certs = parse_pem_certs(cert_pem);
        let key = parse_pem_key(key_pem);
        let expected_der = certs[0].as_ref().to_vec();

        let provider = Arc::new(dcroxide_tlscrypto::default_provider());
        let mut client_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier { expected_der }))
            .with_client_auth_cert(certs, key)
            .expect("client auth cert");
        client_cfg.alpn_protocols = vec![b"h2".to_vec()];

        let connector = TlsConnector::from(Arc::new(client_cfg));
        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let _ = tcp.set_nodelay(true);
        let server_name = ServerName::try_from("localhost").expect("server name");
        let tls = connector
            .connect(server_name, tcp)
            .await
            .expect("tls handshake");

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

impl Service<Request<TonicBody>> for MtlsH2Channel {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.sender.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<TonicBody>) -> Self::Future {
        let path_and_query = req
            .uri()
            .path_and_query()
            .map_or("/", |pq| pq.as_str())
            .to_string();
        let uri: Uri = format!("https://{}{path_and_query}", self.authority)
            .parse()
            .expect("build uri");
        *req.uri_mut() = uri;
        let fut = self.sender.send_request(req);
        Box::pin(fut)
    }
}

fn parse_pem_certs(pem_bytes: &[u8]) -> Vec<CertificateDer<'static>> {
    let mut out = Vec::new();
    let text = std::str::from_utf8(pem_bytes).expect("utf8 pem");
    for block in text.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let body = block
            .split("-----END CERTIFICATE-----")
            .next()
            .expect("end cert");
        let der = decode_base64_pem(body);
        out.push(CertificateDer::from(der));
    }
    assert!(!out.is_empty(), "parsed at least one cert");
    out
}

fn parse_pem_key(pem_bytes: &[u8]) -> PrivateKeyDer<'static> {
    let text = std::str::from_utf8(pem_bytes).expect("utf8 key pem");
    if let Some(after) = text.split("-----BEGIN PRIVATE KEY-----").nth(1) {
        let body = after
            .split("-----END PRIVATE KEY-----")
            .next()
            .expect("end");
        return PrivateKeyDer::Pkcs8(decode_base64_pem(body).into());
    }
    if let Some(after) = text.split("-----BEGIN EC PRIVATE KEY-----").nth(1) {
        let body = after
            .split("-----END EC PRIVATE KEY-----")
            .next()
            .expect("end");
        return PrivateKeyDer::Sec1(decode_base64_pem(body).into());
    }
    panic!("unsupported key PEM format");
}

fn decode_base64_pem(body: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    for (i, &c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[usize::from(c)] = u8::try_from(i).expect("idx < 64");
    }
    let clean: Vec<u8> = body.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len().saturating_mul(3) / 4);
    for chunk in clean.chunks(4) {
        let a = table[usize::from(chunk[0])];
        let b = table[usize::from(chunk[1])];
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let c = table[usize::from(chunk[2])];
            out.push((b << 4) | (c >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let d = table[usize::from(chunk[3])];
                out.push((c << 6) | d);
            }
        }
    }
    out
}

struct TestCertEnv {
    now: i64,
    seed: u8,
}

impl TestCertEnv {
    fn new(seed: u8) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_secs();
        Self {
            now: i64::try_from(now).expect("i64"),
            seed,
        }
    }
}

impl CertEnv for TestCertEnv {
    fn now_unix(&mut self) -> i64 {
        self.now
    }
    fn ed25519_seed(&mut self) -> [u8; 32] {
        [self.seed; 32]
    }
    fn ec_private_scalar(&mut self, curve: Curve) -> Vec<u8> {
        let len = match curve {
            Curve::P256 => 32,
            Curve::P384 => 48,
            Curve::P521 => 66,
        };
        let mut v = vec![0u8; len];
        if let Some(last) = v.last_mut() {
            *last = self.seed.max(1);
        }
        v
    }
    fn serial_bytes(&mut self) -> Vec<u8> {
        vec![0x01, 0x23, 0x45, self.seed.max(1)]
    }
    fn hostname(&mut self) -> Result<String, String> {
        Ok("localhost".to_string())
    }
    fn interface_addrs(&mut self) -> Result<Vec<String>, String> {
        Ok(vec!["127.0.0.1/8".to_string()])
    }
}

struct TestHarness {
    _dir: TempDir,
    server: Option<GrpcServer>,
    ctx: Arc<GrpcServiceContext>,
    _cancel: Cancel,
    cert_pem: Vec<u8>,
    key_pem: Vec<u8>,
}

impl TestHarness {
    fn start(prefix: &str, params: Params) -> Self {
        let dir = TempDir::new(prefix);
        let db_dir = dir.path().join("db");
        fs::create_dir_all(&db_dir).expect("mkdir db");

        let mut env = TestCertEnv::new(7);
        let valid_until = env.now.saturating_add(3600);
        let pair = new_tls_cert_pair(
            &mut env,
            Curve::P256,
            "purse-grpc-test",
            valid_until,
            &["localhost".to_string(), "127.0.0.1".to_string()],
        )
        .expect("certgen");

        let (tls, added) = GrpcTlsConfig::from_pem(&pair.cert, &pair.key, Some(&pair.cert))
            .expect("build tls config");
        assert!(added, "client CA pool should accept self-signed cert");

        let loader = Arc::new(Loader::new(params.clone(), db_dir, WalletConfig::default()));
        let (parent_ctx, cancel) = Ctx::background().with_cancel();
        let svc_ctx = Arc::new(GrpcServiceContext::new(
            params.clone(),
            "19556".to_string(),
            Arc::clone(&loader),
            parent_ctx.clone(),
        ));

        let readiness = Arc::new(LoaderReadiness::new(loader));
        let router = GrpcRouter::new(Arc::clone(&svc_ctx));
        let lis = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let cfg = GrpcServerConfig::new(params, tls);
        let server = GrpcServer::start(parent_ctx, cfg, readiness, router, vec![lis])
            .expect("start grpc server");

        Self {
            _dir: dir,
            server: Some(server),
            ctx: svc_ctx,
            _cancel: cancel,
            cert_pem: pair.cert,
            key_pem: pair.key,
        }
    }

    async fn channel(&self) -> MtlsH2Channel {
        let addr = self.server.as_ref().expect("running").listen_addrs()[0];
        MtlsH2Channel::connect(addr, &self.cert_pem, &self.key_pem).await
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        if let Some(mut srv) = self.server.take() {
            // Shut down the server's confined tokio runtime off any calling tokio runtime thread.
            let _ = std::thread::spawn(move || srv.shutdown()).join();
        }
    }
}

struct MockNetworkBackend {
    block: MsgBlock,
}

impl NetworkBackend for MockNetworkBackend {
    fn blocks(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        let expected = self.block.block_hash();
        if block_hashes == [expected] {
            Ok(vec![self.block.clone()])
        } else {
            Err(e!(Op::new("mock.Blocks"), Kind::NotExist, "block not found").into())
        }
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        Ok(Vec::new())
    }

    fn publish_transactions(&self, _ctx: &Ctx, _txs: &[MsgTx]) -> Result<(), AnyError> {
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(200_000_000))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 1)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }
}

#[tokio::test]
async fn test_seed_service_roundtrip_and_errors() {
    let h = TestHarness::start("p12-seed", simnet_params());
    let ch = h.channel().await;
    let mut client = pb::seed_service_client::SeedServiceClient::new(ch);

    // Default length (0 -> 32 bytes).
    let resp = client
        .generate_random_seed(pb::GenerateRandomSeedRequest { seed_length: 0 })
        .await
        .expect("default seed")
        .into_inner();
    assert_eq!(resp.seed_bytes.len(), 32);
    assert_eq!(resp.seed_hex.len(), 64);
    assert_eq!(resp.seed_mnemonic.split(' ').count(), 33);

    // Boundary lengths 16 and 64 succeed; 15 and 65 fail.
    for valid_len in [16u32, 64u32] {
        let r = client
            .generate_random_seed(pb::GenerateRandomSeedRequest {
                seed_length: valid_len,
            })
            .await
            .expect("boundary seed")
            .into_inner();
        assert_eq!(r.seed_bytes.len(), valid_len as usize);
    }
    for bad_len in [15u32, 65u32] {
        let err = client
            .generate_random_seed(pb::GenerateRandomSeedRequest {
                seed_length: bad_len,
            })
            .await
            .expect_err("invalid seed length");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), "invalid seed length");
    }

    // Round-trip both hex and mnemonic through DecodeSeed.
    let from_hex = client
        .decode_seed(pb::DecodeSeedRequest {
            user_input: resp.seed_hex.clone(),
        })
        .await
        .expect("decode hex")
        .into_inner();
    assert_eq!(from_hex.decoded_seed, resp.seed_bytes);

    let from_mnem = client
        .decode_seed(pb::DecodeSeedRequest {
            user_input: resp.seed_mnemonic.clone(),
        })
        .await
        .expect("decode mnemonic")
        .into_inner();
    assert_eq!(from_mnem.decoded_seed, resp.seed_bytes);

    // Spec 20 §5.8.2 exact error strings.
    let cases = [
        (
            "zzzz",
            "walletseed.DecodeUserInput: invalid encoding: encoding/hex: invalid byte: U+007A 'z'",
        ),
        (
            "abc",
            "walletseed.DecodeUserInput: invalid encoding: encoding/hex: odd length hex string",
        ),
        (
            "foo bar",
            "walletseed.DecodeUserInput: invalid encoding:: pgpwordlist.DecodeMnemonics: word foo is not in the PGP word list",
        ),
        (
            "",
            "walletseed.DecodeUserInput: invalid encoding: seed length must be between 128 and 512 bits",
        ),
    ];
    for (input, expected_msg) in cases {
        let err = client
            .decode_seed(pb::DecodeSeedRequest {
                user_input: input.to_string(),
            })
            .await
            .expect_err("decode error");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(err.message(), expected_msg, "input={input:?}");
    }
}

#[tokio::test]
async fn test_agenda_service_simnet_and_mainnet() {
    for (prefix, params, expected_ver) in [
        ("p12-agenda-sim", simnet_params(), 12u32),
        ("p12-agenda-main", mainnet_params(), 11u32),
    ] {
        let h = TestHarness::start(prefix, params);
        let ch = h.channel().await;
        let mut client = pb::agenda_service_client::AgendaServiceClient::new(ch);
        let resp = client
            .agendas(pb::AgendasRequest {})
            .await
            .expect("agendas")
            .into_inner();
        assert_eq!(resp.version, expected_ver);
        assert!(!resp.agendas.is_empty());
        let a = &resp.agendas[0];
        assert_eq!(a.id, "maxtreasuryspend");
        assert_eq!(a.mask, 0x0006);
        let ids: Vec<&str> = a.choices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["abstain", "no", "yes"]);
    }
}

#[tokio::test]
async fn test_wallet_loader_lifecycle_birthday_and_readiness() {
    let h = TestHarness::start("p12-loader", simnet_params());
    let ch = h.channel().await;
    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    let mut voting = pb::voting_service_client::VotingServiceClient::new(ch.clone());

    // Pre-creation state.
    assert!(
        !loader
            .wallet_exists(pb::WalletExistsRequest {})
            .await
            .expect("exists")
            .into_inner()
            .exists
    );

    // OpenWallet before creation must include "missing database file" (Decrediton check).
    let open_err = loader
        .open_wallet(pb::OpenWalletRequest {
            public_passphrase: Vec::new(),
        })
        .await
        .expect_err("open missing");
    assert_eq!(open_err.code(), Code::NotFound);
    assert!(
        open_err.message().contains("missing database file"),
        "got: {}",
        open_err.message()
    );

    // CloseWallet & RescanPoint before load.
    let close_err = loader
        .close_wallet(pb::CloseWalletRequest {})
        .await
        .expect_err("close unloaded");
    assert_eq!(close_err.code(), Code::FailedPrecondition);
    assert_eq!(close_err.message(), "Wallet is not loaded");

    let rescan_err = loader
        .rescan_point(pb::RescanPointRequest {})
        .await
        .expect_err("rescan unloaded");
    assert_eq!(rescan_err.code(), Code::FailedPrecondition);
    assert_eq!(rescan_err.message(), "Wallet has not been loaded");

    // Gated VotingService must report FailedPrecondition: service ... is not ready.
    let gated_err = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect_err("gated before load");
    assert_eq!(gated_err.code(), Code::FailedPrecondition);
    assert_eq!(
        gated_err.message(),
        "service walletrpc.VotingService is not ready"
    );

    // CreateWallet validation errors.
    let empty_seed = loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed: Vec::new(),
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect_err("empty seed");
    assert_eq!(empty_seed.code(), Code::InvalidArgument);
    assert_eq!(empty_seed.message(), "seed is a required parameter");

    let seed = vec![0x42u8; 32];
    let both_birth = loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed: seed.clone(),
            set_birth_time: true,
            birth_time: 1_600_000_000,
            set_birth_height: true,
            birth_height: 10,
        })
        .await
        .expect_err("both birth flags");
    assert_eq!(both_birth.code(), Code::InvalidArgument);
    assert_eq!(
        both_birth.message(),
        "both set birth time and height cannot be set"
    );

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_secs();
    let too_recent = loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed: seed.clone(),
            set_birth_time: true,
            birth_time: i64::try_from(now).expect("i64") - 60,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect_err("birth time too recent");
    assert_eq!(too_recent.code(), Code::InvalidArgument);
    assert_eq!(
        too_recent.message(),
        "birth time cannot be in the future or too close (one day) to the present"
    );

    // CreateWallet with set_birth_height = true (OQ3 (a) Q1 fix).
    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed,
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: true,
            birth_height: 42,
        })
        .await
        .expect("create wallet");

    assert!(
        loader
            .wallet_exists(pb::WalletExistsRequest {})
            .await
            .expect("exists after create")
            .into_inner()
            .exists
    );
    let bs = h
        .ctx
        .loader
        .loaded_wallet()
        .expect("loaded")
        .birth_state()
        .expect("birth state")
        .expect("some birth state");
    assert!(bs.set_from_height);
    assert!(!bs.set_from_time);
    assert_eq!(bs.height, 42);

    // RescanPoint succeeds after create.
    let _ = loader
        .rescan_point(pb::RescanPointRequest {})
        .await
        .expect("rescan point");

    // VotingService is now ready.
    let vc = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect("vote choices ready")
        .into_inner();
    assert_eq!(vc.version, 12);

    // CloseWallet revokes readiness (OQ3 (a)).
    loader
        .close_wallet(pb::CloseWalletRequest {})
        .await
        .expect("close wallet");

    let gated_after_close = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect_err("gated after close");
    assert_eq!(gated_after_close.code(), Code::FailedPrecondition);
    assert_eq!(
        gated_after_close.message(),
        "service walletrpc.VotingService is not ready"
    );

    // OpenWallet rebinds readiness (OQ3 (a)).
    let opened = loader
        .open_wallet(pb::OpenWalletRequest {
            public_passphrase: Vec::new(),
        })
        .await
        .expect("reopen wallet")
        .into_inner();
    assert!(!opened.watching_only);

    let vc2 = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect("vote choices after reopen")
        .into_inner();
    assert_eq!(vc2.version, 12);

    // Test set_birth_time = true in a fresh harness (OQ3 (a) Q1 fix).
    let h_time = TestHarness::start("p12-birth-time", simnet_params());
    let mut loader_t =
        pb::wallet_loader_service_client::WalletLoaderServiceClient::new(h_time.channel().await);
    loader_t
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed: vec![0x77u8; 32],
            set_birth_time: true,
            birth_time: 1_600_000_000,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create with birth time");
    let bs_t = h_time
        .ctx
        .loader
        .loaded_wallet()
        .expect("loaded")
        .birth_state()
        .expect("birth state")
        .expect("some");
    assert!(bs_t.set_from_time);
    assert!(!bs_t.set_from_height);
    assert_eq!(bs_t.time, 1_600_000_000);

    // Test CreateWatchingOnlyWallet + OpenWallet returning watching_only = true.
    let h_wo = TestHarness::start("p12-watch-only", simnet_params());
    let mut loader_wo =
        pb::wallet_loader_service_client::WalletLoaderServiceClient::new(h_wo.channel().await);
    let sim = simnet_params();
    let master = ExtendedKey::new_master(&[0x33u8; 32], &sim).expect("master");
    let xpub = master.neuter().string().as_str().to_string();
    loader_wo
        .create_watching_only_wallet(pb::CreateWatchingOnlyWalletRequest {
            extended_pub_key: xpub,
            public_passphrase: Vec::new(),
        })
        .await
        .expect("create watching only");
    loader_wo
        .close_wallet(pb::CloseWalletRequest {})
        .await
        .expect("close wo");
    let reopened = loader_wo
        .open_wallet(pb::OpenWalletRequest {
            public_passphrase: Vec::new(),
        })
        .await
        .expect("open wo")
        .into_inner();
    assert!(reopened.watching_only);
}

#[tokio::test]
async fn test_voting_message_decode_network_mixer_and_ticket_buyer() {
    let h = TestHarness::start("p12-services", simnet_params());
    let ch = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"pass123".to_vec(),
            seed: vec![0x55u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    // --- 1. VotingService ---
    let mut voting = pb::voting_service_client::VotingServiceClient::new(ch.clone());
    let initial = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect("initial vote choices")
        .into_inner();
    assert_eq!(initial.votebits, 1);
    assert_eq!(initial.choices[0].choice_id, "abstain");

    let set_resp = voting
        .set_vote_choices(pb::SetVoteChoicesRequest {
            choices: vec![pb::set_vote_choices_request::Choice {
                agenda_id: "maxtreasuryspend".to_string(),
                choice_id: "yes".to_string(),
            }],
            ticket_hash: Vec::new(),
        })
        .await
        .expect("set vote choices")
        .into_inner();
    assert_eq!(set_resp.votebits, 5);

    let after = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: Vec::new(),
        })
        .await
        .expect("vote choices after")
        .into_inner();
    assert_eq!(after.votebits, 5);
    assert_eq!(after.choices[0].choice_id, "yes");

    // Bad ticket hash length -> InvalidArgument.
    let bad_hash = voting
        .vote_choices(pb::VoteChoicesRequest {
            ticket_hash: vec![1, 2, 3],
        })
        .await
        .expect_err("bad hash");
    assert_eq!(bad_hash.code(), Code::InvalidArgument);
    assert_eq!(bad_hash.message(), "invalid hash length of 3, want 32");

    // TSpend policies + Spec 20 Q15 RAW invalid policy error.
    let tspend_hash = vec![0xAAu8; 32];
    voting
        .set_t_spend_policy(pb::SetTSpendPolicyRequest {
            hash: tspend_hash.clone(),
            policy: "yes".to_string(),
            ticket_hash: Vec::new(),
        })
        .await
        .expect("set tspend policy");
    let got_tp = voting
        .t_spend_policies(pb::TSpendPoliciesRequest {
            hash: tspend_hash.clone(),
            ticket_hash: Vec::new(),
        })
        .await
        .expect("get tspend policy")
        .into_inner();
    assert_eq!(got_tp.policies.len(), 1);
    assert_eq!(got_tp.policies[0].hash, tspend_hash);
    assert_eq!(got_tp.policies[0].policy, "yes");

    let bad_tp = voting
        .set_t_spend_policy(pb::SetTSpendPolicyRequest {
            hash: tspend_hash,
            policy: "maybe".to_string(),
            ticket_hash: Vec::new(),
        })
        .await
        .expect_err("bad tspend policy");
    assert_eq!(bad_tp.code(), Code::InvalidArgument);
    assert_eq!(bad_tp.message(), "unknown policy \"maybe\"");

    // Treasury policies with a valid 33-byte compressed secp256k1 pubkey.
    let sk = PrivateKey::from_bytes(&[0x11u8; 32]).expect("sk");
    let pk_bytes = sk.public_key().serialize_compressed().to_vec();
    voting
        .set_treasury_policy(pb::SetTreasuryPolicyRequest {
            key: pk_bytes.clone(),
            policy: "no".to_string(),
            ticket_hash: Vec::new(),
        })
        .await
        .expect("set treasury policy");
    let got_tr = voting
        .treasury_policies(pb::TreasuryPoliciesRequest {})
        .await
        .expect("get treasury policy")
        .into_inner();
    assert_eq!(got_tr.policies.len(), 1);
    assert_eq!(got_tr.policies[0].key, pk_bytes);
    assert_eq!(got_tr.policies[0].policy, "no");

    // --- 2. MessageVerificationService ---
    let mut msg_verify =
        pb::message_verification_service_client::MessageVerificationServiceClient::new(ch.clone());
    let wallet = h.ctx.loader.loaded_wallet().expect("loaded wallet");
    wallet.unlock(b"pass123", None).expect("unlock");
    let xaddr = wallet
        .new_external_address(&Ctx::background(), 0, GapPolicy::Wrap)
        .expect("new external addr");
    let addr = xaddr.address();
    let sig = wallet
        .sign_message("hello decred grpc", addr)
        .expect("sign message");
    wallet.lock();

    let ok_verify = msg_verify
        .verify_message(pb::VerifyMessageRequest {
            address: addr.to_string(),
            message: "hello decred grpc".to_string(),
            signature: sig.clone(),
        })
        .await
        .expect("verify ok")
        .into_inner();
    assert!(ok_verify.valid);

    let wrong_msg = msg_verify
        .verify_message(pb::VerifyMessageRequest {
            address: addr.to_string(),
            message: "different message".to_string(),
            signature: sig,
        })
        .await
        .expect("verify wrong msg")
        .into_inner();
    assert!(!wrong_msg.valid);

    // --- 3. DecodeMessageService (regular + SStx Q2/Q10 odd commitment output) ---
    let mut decode_client =
        pb::decode_message_service_client::DecodeMessageServiceClient::new(ch.clone());
    let bad_raw = decode_client
        .decode_raw_transaction(pb::DecodeRawTransactionRequest {
            serialized_transaction: vec![0xFF, 0x01],
        })
        .await
        .expect_err("bad raw tx");
    assert_eq!(bad_raw.code(), Code::InvalidArgument);
    assert!(bad_raw.message().starts_with("Could not decode Tx: "));

    // Regular P2PKH tx.
    let mut reg_tx = MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: Vec::new(),
        tx_out: Vec::new(),
        lock_time: 0,
        expiry: 0,
    };
    reg_tx.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0x11u8; 32]),
            index: 0,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 100_000_000,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    });
    let mut p2pkh_script = vec![0x76, 0xa9, 0x14];
    p2pkh_script.extend_from_slice(&[0x22u8; 20]);
    p2pkh_script.extend_from_slice(&[0x88, 0xac]);
    reg_tx.tx_out.push(TxOut {
        value: 99_000_000,
        version: 0,
        pk_script: p2pkh_script,
    });
    let decoded_reg = decode_client
        .decode_raw_transaction(pb::DecodeRawTransactionRequest {
            serialized_transaction: reg_tx.serialize(),
        })
        .await
        .expect("decode regular")
        .into_inner()
        .transaction
        .expect("tx");
    assert_eq!(
        decoded_reg.transaction_type,
        pb::transaction_details::TransactionType::Regular as i32
    );
    assert_eq!(decoded_reg.outputs.len(), 1);
    assert_eq!(
        decoded_reg.outputs[0].script_class,
        pb::decoded_transaction::output::ScriptClass::PubKeyHash as i32
    );
    assert_eq!(decoded_reg.outputs[0].required_signatures, 1);
    assert_eq!(decoded_reg.outputs[0].addresses.len(), 1);

    // SStx ticket purchase with odd commitment output (Spec 20 Q2 & Q10).
    let mut sstx = MsgTx {
        ser_type: dcroxide_wire::TxSerializeType::Full,
        version: 1,
        tx_in: Vec::new(),
        tx_out: Vec::new(),
        lock_time: 0,
        expiry: 0,
    };
    sstx.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0x22u8; 32]),
            index: 0,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 500_000_000,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    });
    // Output 0: OP_SSTX P2PKH
    let mut out0 = vec![0xba, 0x76, 0xa9, 0x14];
    out0.extend_from_slice(&[0x33u8; 20]);
    out0.extend_from_slice(&[0x88, 0xac]);
    sstx.tx_out.push(TxOut {
        value: 200_000_000,
        version: 0,
        pk_script: out0,
    });
    // Output 1 (odd): OP_RETURN <30-byte commitment: 20-byte pkh + 8-byte amount + 2-byte limits>
    let mut out1 = vec![0x6a, 0x1e];
    out1.extend_from_slice(&[0x44u8; 20]);
    out1.extend_from_slice(&200_000_000i64.to_le_bytes());
    out1.extend_from_slice(&0u16.to_le_bytes());
    sstx.tx_out.push(TxOut {
        value: 0,
        version: 0,
        pk_script: out1,
    });
    // Output 2: OP_SSTXCHANGE P2PKH
    let mut out2 = vec![0xbd, 0x76, 0xa9, 0x14];
    out2.extend_from_slice(&[0x55u8; 20]);
    out2.extend_from_slice(&[0x88, 0xac]);
    sstx.tx_out.push(TxOut {
        value: 299_000_000,
        version: 0,
        pk_script: out2,
    });

    let decoded_sstx = decode_client
        .decode_raw_transaction(pb::DecodeRawTransactionRequest {
            serialized_transaction: sstx.serialize(),
        })
        .await
        .expect("decode sstx")
        .into_inner()
        .transaction
        .expect("tx");
    assert_eq!(
        decoded_sstx.transaction_type,
        pb::transaction_details::TransactionType::TicketPurchase as i32
    );
    assert_eq!(decoded_sstx.outputs.len(), 3);
    assert_eq!(
        decoded_sstx.outputs[1].script_class,
        pb::decoded_transaction::output::ScriptClass::StakeSubmission as i32
    );
    assert_eq!(decoded_sstx.outputs[1].required_signatures, 0);
    assert_eq!(decoded_sstx.outputs[1].commitment_amount, 0);
    assert_eq!(decoded_sstx.outputs[1].addresses.len(), 1);
    assert!(decoded_sstx.outputs[1].addresses[0].starts_with('S'));

    // --- 4. NetworkService.GetRawBlock ---
    let mut net_client = pb::network_service_client::NetworkServiceClient::new(ch.clone());
    let no_backend = net_client
        .get_raw_block(pb::GetRawBlockRequest {
            block_hash: vec![0u8; 32],
            block_height: 0,
        })
        .await
        .expect_err("no backend");
    assert_eq!(no_backend.code(), Code::Unavailable);

    let header = BlockHeader::decode(&mut Cursor::new(&[0u8; 180])).expect("zero header");
    let mock_blk = MsgBlock {
        header,
        transactions: vec![reg_tx],
        stransactions: Vec::new(),
    };
    let expected_bytes = mock_blk.serialize();
    let expected_hash = mock_blk.block_hash();
    wallet.set_network_backend(Some(Arc::new(MockNetworkBackend { block: mock_blk })));

    let raw_blk = net_client
        .get_raw_block(pb::GetRawBlockRequest {
            block_hash: expected_hash.0.to_vec(),
            block_height: 0,
        })
        .await
        .expect("get raw block")
        .into_inner();
    assert_eq!(raw_blk.block, expected_bytes);

    let bad_blk_hash = net_client
        .get_raw_block(pb::GetRawBlockRequest {
            block_hash: vec![1, 2],
            block_height: 0,
        })
        .await
        .expect_err("bad blockhash");
    assert_eq!(bad_blk_hash.code(), Code::InvalidArgument);
    assert!(bad_blk_hash.message().starts_with("invalid blockhash: "));

    // --- 5. TicketBuyerService validation order (Spec 20 §5.7) ---
    let mut tb_client = pb::ticket_buyer_service_client::TicketBuyerServiceClient::new(ch.clone());

    // Step 1 beats step 2 (bad VSP host checked before negative balance_to_maintain).
    let err1 = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"wrong".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: -1,
            vsp_host: "://bad-url".to_string(),
            vsp_pubkey: "not-base64!".to_string(),
            limit: 1,
            enable_mixing: false,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 0,
            change_account: 0,
        })
        .await
        .expect_err("step 1 vsp");
    assert_eq!(err1.code(), Code::InvalidArgument);
    assert!(
        err1.message()
            .starts_with("VSP client failed to start. Error: ")
    );

    // Step 2: negative balance_to_maintain.
    let err2 = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"pass123".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: -5,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: false,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 0,
            change_account: 0,
        })
        .await
        .expect_err("step 2 neg balance");
    assert_eq!(err2.code(), Code::InvalidArgument);
    assert_eq!(err2.message(), "Negative balance to maintain given");

    // Step 3.1: missing mixed_account.
    let err3a = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"pass123".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: 0,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: true,
            mixed_account: 99,
            mixed_account_branch: 2,
            mixed_split_account: 99,
            change_account: 99,
        })
        .await
        .expect_err("step 3.1 mixed acct");
    assert_eq!(err3a.code(), Code::InvalidArgument);
    assert!(
        err3a
            .message()
            .starts_with("Mixing requested, but error on mixed account: ")
    );

    // Step 3.2: mixed_account_branch > 1.
    let err3b = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"pass123".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: 0,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: true,
            mixed_account: 0,
            mixed_account_branch: 2,
            mixed_split_account: 99,
            change_account: 99,
        })
        .await
        .expect_err("step 3.2 branch");
    assert_eq!(err3b.code(), Code::InvalidArgument);
    assert_eq!(err3b.message(), "MixedAccountBranch should be 0 or 1.");

    // Step 3.3: missing mixed_split_account.
    let err3c = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"pass123".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: 0,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: true,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 99,
            change_account: 99,
        })
        .await
        .expect_err("step 3.3 split acct");
    assert_eq!(err3c.code(), Code::InvalidArgument);
    assert!(
        err3c
            .message()
            .starts_with("Mixing requested, but error on mixedSplitAccount: ")
    );

    // Step 3.4: missing change_account.
    let err3d = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"pass123".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: 0,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: true,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 0,
            change_account: 99,
        })
        .await
        .expect_err("step 3.4 change acct");
    assert_eq!(err3d.code(), Code::InvalidArgument);
    assert!(
        err3d
            .message()
            .starts_with("Mixing requested, but error on changeAccount: ")
    );

    // Step 5: wrong passphrase.
    let err5 = tb_client
        .run_ticket_buyer(pb::RunTicketBuyerRequest {
            passphrase: b"wrong-pass".to_vec(),
            account: 0,
            voting_account: 0,
            balance_to_maintain: 0,
            vsp_host: String::new(),
            vsp_pubkey: String::new(),
            limit: 1,
            enable_mixing: false,
            mixed_account: 0,
            mixed_account_branch: 0,
            mixed_split_account: 0,
            change_account: 0,
        })
        .await
        .expect_err("step 5 wrong pass");
    assert_eq!(err5.code(), Code::InvalidArgument);

    // --- 6. AccountMixerService wrong passphrase ---
    let mut mixer_client =
        pb::account_mixer_service_client::AccountMixerServiceClient::new(ch.clone());
    let mix_err = mixer_client
        .run_account_mixer(pb::RunAccountMixerRequest {
            passphrase: b"wrong-pass".to_vec(),
            mixed_account: 0,
            mixed_account_branch: 0,
            change_account: 0,
        })
        .await
        .expect_err("mixer wrong pass");
    assert_eq!(mix_err.code(), Code::InvalidArgument);
}

#[tokio::test]
async fn test_sync_pre_validation_and_address_helpers() {
    // Helper tables (Spec 20 §5.5.7 Q25 & §5.5.8).
    assert!(is_loopback("localhost"));
    assert!(is_loopback("localhost:19109"));
    assert!(!is_loopback("LOCALHOST")); // Go exact lowercase check (Q25).
    assert!(is_loopback("127.0.0.1"));
    assert!(is_loopback("127.0.0.1:9109"));
    assert!(is_loopback("127.1.2.3:9109"));
    assert!(is_loopback("::1"));
    assert!(is_loopback("[::1]:9109"));
    assert!(!is_loopback("192.168.1.1:9109"));
    assert!(!is_loopback("example.com:9109"));

    assert_eq!(
        normalize_spv_address("127.0.0.1", "19555").unwrap(),
        "127.0.0.1:19555"
    );
    assert_eq!(
        normalize_spv_address("127.0.0.1:9108", "19555").unwrap(),
        "127.0.0.1:9108"
    );
    assert_eq!(
        normalize_spv_address("::1", "19555").unwrap(),
        "[::1]:19555"
    );
    assert_eq!(
        normalize_spv_address("[::1]:9108", "19555").unwrap(),
        "[::1]:9108"
    );

    // RpcSync & SpvSync pre-validation.
    let h = TestHarness::start("p12-sync-val", simnet_params());
    let ch = h.channel().await;
    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch);

    // No wallet loaded -> FailedPrecondition.
    let rpc_unloaded = loader
        .rpc_sync(pb::RpcSyncRequest {
            network_address: "127.0.0.1:19556".to_string(),
            username: "u".to_string(),
            password: b"p".to_vec(),
            certificate: Vec::new(),
            discover_accounts: false,
            private_passphrase: Vec::new(),
        })
        .await
        .expect_err("rpc_sync unloaded");
    assert_eq!(rpc_unloaded.code(), Code::FailedPrecondition);
    assert_eq!(rpc_unloaded.message(), "Wallet has not been loaded");

    let spv_unloaded = loader
        .spv_sync(pb::SpvSyncRequest {
            discover_accounts: false,
            private_passphrase: Vec::new(),
            spv_connect: Vec::new(),
        })
        .await
        .expect_err("spv_sync unloaded");
    assert_eq!(spv_unloaded.code(), Code::FailedPrecondition);
    assert_eq!(spv_unloaded.message(), "Wallet has not been loaded");

    // Create wallet.
    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"secret".to_vec(),
            seed: vec![0x99u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    // discover_accounts without private passphrase -> InvalidArgument.
    let rpc_no_pass = loader
        .rpc_sync(pb::RpcSyncRequest {
            network_address: "127.0.0.1:19556".to_string(),
            username: "u".to_string(),
            password: b"p".to_vec(),
            certificate: Vec::new(),
            discover_accounts: true,
            private_passphrase: Vec::new(),
        })
        .await
        .expect_err("rpc_sync discover without pass");
    assert_eq!(rpc_no_pass.code(), Code::InvalidArgument);
    assert_eq!(
        rpc_no_pass.message(),
        "private passphrase is required for discovering accounts"
    );

    // Concurrent sync exclusion guard (OQ4 (a)).
    let _guard = h.ctx.try_acquire_sync().expect("acquire sync slot");
    let concurrent = loader
        .spv_sync(pb::SpvSyncRequest {
            discover_accounts: false,
            private_passphrase: Vec::new(),
            spv_connect: Vec::new(),
        })
        .await
        .expect_err("concurrent sync rejected");
    assert_eq!(concurrent.code(), Code::FailedPrecondition);
    assert_eq!(
        concurrent.message(),
        "wallet is loaded and already synchronizing"
    );
}
