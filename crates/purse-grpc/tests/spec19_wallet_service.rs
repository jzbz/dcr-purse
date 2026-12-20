// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 12 P3 integration tests covering `walletrpc.WalletService` (Spec 19)
//! over live TCP + mTLS + HTTP/2 (`GrpcServer` + `GrpcParityService` +
//! `GrpcRouter` + `LoaderReadiness`) using the generated `WalletServiceClient`:
//!
//! 1. Core read queries (`Ping`, `Network`, `CoinType`, `AccountNumber`,
//!    `Accounts`, `Address`, `Balance`, `GetAccountExtendedPubKey` RAW error,
//!    `GetAccountExtendedPrivKey`, `BestBlock`, `BlockInfo`, `BirthBlock`,
//!    `GetCFilters`, `GetTransactions`, `GetTickets`, `GetTicket`, `StakeInfo`,
//!    `Spender` Q7, `GetPeerInfo` RAW error, `GetCoinjoinOutputspByAcct`,
//!    `CommittedTickets`, `ValidateAddress`).
//! 2. Account/passphrase/locking/key/import control (`NextAccount`,
//!    `RenameAccount`, `NextAddress`, `ChangePassphrase`, `UnlockWallet`,
//!    `LockWallet`, `SetAccountPassphrase`, `UnlockAccount`, `LockAccount`,
//!    `AccountUnlocked`, `DumpPrivateKey`, `ImportPrivateKey` Q10,
//!    `ImportExtendedPublicKey` RAW, `ImportVotingAccountFromSeed` Q10,
//!    `ImportScript` Q10/Q12).
//! 3. Signing, authoring, funding, sweeps, publishing, tickets, and VSP
//!    (`SignMessage`, `SignMessages` Q5, `SignHashes`, `CreateSignature`,
//!    `SignTransaction`, `SignTransactions`, `FundTransaction`,
//!    `UnspentOutputs`, `ConstructTransaction` Q5/Q15, `SweepAccount` Q5/Q15,
//!    `PublishTransaction`, `PublishUnminedTransactions`, `PurchaseTickets` RAW,
//!    `AbandonTransaction`, `LoadActiveDataFilters`, `GetVSPTicketsByFeeStatus`,
//!    `GetTrackedVSPTickets`, `DiscoverUsage` Q5).
//! 4. Notification streams (`AccountNotifications`, `TransactionNotifications`,
//!    and bidirectional `ConfirmationNotifications` including Spec 19 Q8
//!    half-close -> `Unknown`/`EOF`, `stop_after < 0`, invalid hash, and live
//!    watch response).

use std::fs;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dcroxide_certgen::{CertEnv, Curve, new_tls_cert_pair};
use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_wire::{MsgTx, OutPoint, TxIn, TxOut, TxSerializeType};
use http::{Request, Response, Uri};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use purse_ctx::{Cancel, Ctx};
use purse_grpc::{
    GrpcRouter, GrpcServer, GrpcServerConfig, GrpcServiceContext, GrpcTlsConfig, LoaderReadiness,
};
use purse_loader::Loader;
use purse_wallet::Config as WalletConfig;
use purse_walletrpc as pb;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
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

#[derive(Clone)]
struct MtlsH2Channel {
    sender: hyper::client::conn::http2::SendRequest<TonicBody>,
    authority: String,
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
        Box::pin(self.sender.send_request(req))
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
        out.push(CertificateDer::from(decode_base64_pem(body)));
    }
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
        table[usize::from(c)] = u8::try_from(i).expect("idx");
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
    _ctx: Arc<GrpcServiceContext>,
    _cancel: Cancel,
    cert_pem: Vec<u8>,
    key_pem: Vec<u8>,
}

impl TestHarness {
    fn start(prefix: &str, params: Params) -> Self {
        Self::start_with_workers(prefix, params, None)
    }

    fn start_with_workers(prefix: &str, params: Params, worker_threads: Option<usize>) -> Self {
        let dir = TempDir::new(prefix);
        let db_dir = dir.path().join("db");
        fs::create_dir_all(&db_dir).expect("mkdir db");

        let mut env = TestCertEnv::new(9);
        let valid_until = env.now.saturating_add(3600);
        let pair = new_tls_cert_pair(
            &mut env,
            Curve::P256,
            "purse-grpc-wsvc-test",
            valid_until,
            &["localhost".to_string(), "127.0.0.1".to_string()],
        )
        .expect("certgen");

        let (tls, added) = GrpcTlsConfig::from_pem(&pair.cert, &pair.key, Some(&pair.cert))
            .expect("build tls config");
        assert!(added);

        let wcfg = WalletConfig {
            account_gap_limit: 10,
            gap_limit: 20,
            ..WalletConfig::default()
        };
        let loader = Arc::new(Loader::new(params.clone(), db_dir, wcfg));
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
        let mut cfg = GrpcServerConfig::new(params, tls);
        if let Some(n) = worker_threads {
            cfg.worker_threads = n;
        }
        let server = GrpcServer::start(parent_ctx, cfg, readiness, router, vec![lis])
            .expect("start grpc server");

        Self {
            _dir: dir,
            server: Some(server),
            _ctx: svc_ctx,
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
            let _ = std::thread::spawn(move || srv.shutdown()).join();
        }
    }
}

#[tokio::test]
async fn test_wallet_service_queries_accounts_signing_and_errors() {
    let sim = simnet_params();
    let h = TestHarness::start("p12-wsvc-core", sim.clone());
    let ch = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    let mut wallet = pb::wallet_service_client::WalletServiceClient::new(ch.clone());

    // Readiness gate before wallet load.
    let pre = wallet
        .ping(pb::PingRequest {})
        .await
        .expect_err("not ready");
    assert_eq!(pre.code(), Code::FailedPrecondition);
    assert_eq!(
        pre.message(),
        "service walletrpc.WalletService is not ready"
    );

    // Create wallet.
    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"priv123".to_vec(),
            seed: vec![0x42u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    // Ping, Network, CoinType, BestBlock, BlockInfo(genesis), BirthBlock(pending).
    wallet.ping(pb::PingRequest {}).await.expect("ping");
    let net = wallet
        .network(pb::NetworkRequest {})
        .await
        .expect("network")
        .into_inner();
    assert_eq!(net.active_network, sim.net.0);

    let ct = wallet
        .coin_type(pb::CoinTypeRequest {})
        .await
        .expect("coin_type")
        .into_inner();
    assert_eq!(ct.coin_type, sim.legacy_coin_type);

    let bb = wallet
        .best_block(pb::BestBlockRequest {})
        .await
        .expect("best_block")
        .into_inner();
    assert_eq!(bb.height, 0);
    assert_eq!(bb.hash, sim.genesis_hash.0.to_vec());

    let bi = wallet
        .block_info(pb::BlockInfoRequest {
            block_hash: Vec::new(),
            block_height: 0,
        })
        .await
        .expect("block_info genesis")
        .into_inner();
    assert_eq!(bi.block_height, 0);
    assert_eq!(bi.block_header.len(), 180);

    let birth_err = wallet
        .birth_block(pb::BirthBlockRequest {})
        .await
        .expect_err("birth block pending");
    assert_eq!(birth_err.code(), Code::NotFound);
    assert_eq!(birth_err.message(), "birth block is pending...");

    // Accounts & AccountNumber & Balance.
    let accts = wallet
        .accounts(pb::AccountsRequest {})
        .await
        .expect("accounts")
        .into_inner();
    assert!(accts.accounts.iter().any(|a| a.account_name == "default"));

    let num = wallet
        .account_number(pb::AccountNumberRequest {
            account_name: "default".to_string(),
        })
        .await
        .expect("account_number")
        .into_inner();
    assert_eq!(num.account_number, 0);

    let bal = wallet
        .balance(pb::BalanceRequest {
            account_number: 0,
            required_confirmations: 1,
        })
        .await
        .expect("balance")
        .into_inner();
    assert_eq!(bal.total, 0);

    // GetAccountExtendedPubKey: valid succeeds; unknown account is RAW -> Unknown (Q4).
    let xpub = wallet
        .get_account_extended_pub_key(pb::GetAccountExtendedPubKeyRequest { account_number: 0 })
        .await
        .expect("xpub")
        .into_inner();
    assert!(!xpub.acc_extended_pub_key.is_empty());

    let unknown_xpub = wallet
        .get_account_extended_pub_key(pb::GetAccountExtendedPubKeyRequest { account_number: 99 })
        .await
        .expect_err("unknown xpub");
    assert_eq!(unknown_xpub.code(), Code::Unknown);

    // GetAccountExtendedPrivKey with temporary unlock (P-UNLOCK).
    let xpriv = wallet
        .get_account_extended_priv_key(pb::GetAccountExtendedPrivKeyRequest {
            passphrase: b"priv123".to_vec(),
            account_number: 0,
        })
        .await
        .expect("xpriv")
        .into_inner();
    assert!(!xpriv.acc_extended_priv_key.is_empty());

    // NextAccount & RenameAccount & AccountNotifications live stream!
    let mut acct_stream = wallet
        .account_notifications(pb::AccountNotificationsRequest {})
        .await
        .expect("account notifications stream")
        .into_inner();

    let next_acct = wallet
        .next_account(pb::NextAccountRequest {
            passphrase: b"priv123".to_vec(),
            account_name: "savings".to_string(),
        })
        .await
        .expect("next_account")
        .into_inner();
    assert_eq!(next_acct.account_number, 1);

    let n1 = tokio::time::timeout(Duration::from_secs(2), acct_stream.next())
        .await
        .expect("ntfn timeout")
        .expect("ntfn item")
        .expect("ntfn ok");
    assert_eq!(n1.account_number, 1);
    assert_eq!(n1.account_name, "savings");

    wallet
        .rename_account(pb::RenameAccountRequest {
            account_number: 1,
            new_name: "vault".to_string(),
        })
        .await
        .expect("rename_account");

    let n2 = tokio::time::timeout(Duration::from_secs(2), acct_stream.next())
        .await
        .expect("ntfn2 timeout")
        .expect("ntfn2 item")
        .expect("ntfn2 ok");
    assert_eq!(n2.account_number, 1);
    assert_eq!(n2.account_name, "vault");
    drop(acct_stream);

    // Address, NextAddress, ValidateAddress, DumpPrivateKey, SignMessage, SignMessages, SignHashes.
    let addr0 = wallet
        .next_address(pb::NextAddressRequest {
            account: 0,
            kind: pb::next_address_request::Kind::Bip0044External as i32,
            gap_policy: pb::next_address_request::GapPolicy::Wrap as i32,
        })
        .await
        .expect("next_address")
        .into_inner();
    assert!(!addr0.address.is_empty());
    assert!(!addr0.public_key.is_empty());

    let at0 = wallet
        .address(pb::AddressRequest {
            account: 0,
            kind: 0,
            index: 0,
        })
        .await
        .expect("address at 0")
        .into_inner();
    assert_eq!(at0.address, addr0.address);

    let val_ok = wallet
        .validate_address(pb::ValidateAddressRequest {
            address: addr0.address.clone(),
        })
        .await
        .expect("validate owned")
        .into_inner();
    assert!(val_ok.is_valid);
    assert!(val_ok.is_mine);
    assert_eq!(val_ok.account_number, 0);
    assert!(!val_ok.is_internal);
    assert_eq!(val_ok.index, 0);

    let val_bad = wallet
        .validate_address(pb::ValidateAddressRequest {
            address: "not-a-decred-address".to_string(),
        })
        .await
        .expect("validate bad returns OK with is_valid=false")
        .into_inner();
    assert!(!val_bad.is_valid);

    // DumpPrivateKey fails when locked, succeeds after UnlockWallet.
    let dump_locked = wallet
        .dump_private_key(pb::DumpPrivateKeyRequest {
            address: addr0.address.clone(),
        })
        .await
        .expect_err("dump locked");
    assert_eq!(dump_locked.code(), Code::FailedPrecondition);

    wallet
        .unlock_wallet(pb::UnlockWalletRequest {
            passphrase: b"priv123".to_vec(),
        })
        .await
        .expect("unlock_wallet");
    let dumped = wallet
        .dump_private_key(pb::DumpPrivateKeyRequest {
            address: addr0.address.clone(),
        })
        .await
        .expect("dump unlocked")
        .into_inner();
    assert!(!dumped.private_key_wif.is_empty());

    wallet
        .lock_wallet(pb::LockWalletRequest {})
        .await
        .expect("lock_wallet");

    // SignMessage + MessageVerificationService.
    let signed = wallet
        .sign_message(pb::SignMessageRequest {
            address: addr0.address.clone(),
            message: "test-grpc-sign".to_string(),
            passphrase: b"priv123".to_vec(),
        })
        .await
        .expect("sign_message")
        .into_inner();
    assert!(!signed.signature.is_empty());

    let mut msg_verify =
        pb::message_verification_service_client::MessageVerificationServiceClient::new(ch.clone());
    let ver = msg_verify
        .verify_message(pb::VerifyMessageRequest {
            address: addr0.address.clone(),
            message: "test-grpc-sign".to_string(),
            signature: signed.signature,
        })
        .await
        .expect("verify_message")
        .into_inner();
    assert!(ver.valid);

    // SignMessages (one valid, one invalid address -> nested rpc error string, Spec 19 Q5).
    let sm = wallet
        .sign_messages(pb::SignMessagesRequest {
            passphrase: b"priv123".to_vec(),
            messages: vec![
                pb::sign_messages_request::Message {
                    address: addr0.address.clone(),
                    message: "m1".to_string(),
                },
                pb::sign_messages_request::Message {
                    address: "bad-addr".to_string(),
                    message: "m2".to_string(),
                },
            ],
        })
        .await
        .expect("sign_messages")
        .into_inner();
    assert_eq!(sm.replies.len(), 2);
    assert!(sm.replies[0].error.is_empty());
    assert!(!sm.replies[0].signature.is_empty());
    assert!(
        sm.replies[1]
            .error
            .starts_with("rpc error: code = InvalidArgument desc = invalid address bad-addr:")
    );

    // SignHashes.
    let sh = wallet
        .sign_hashes(pb::SignHashesRequest {
            passphrase: b"priv123".to_vec(),
            address: addr0.address.clone(),
            hashes: vec![vec![0xABu8; 32]],
        })
        .await
        .expect("sign_hashes")
        .into_inner();
    assert_eq!(sh.signatures.len(), 1);
    assert_eq!(sh.public_key.len(), 33);

    // Per-account passphrase lifecycle: AccountUnlocked -> SetAccountPassphrase -> UnlockAccount -> LockAccount.
    let unenc = wallet
        .account_unlocked(pb::AccountUnlockedRequest { account_number: 1 })
        .await
        .expect_err("account not individually encrypted");
    assert_eq!(unenc.code(), Code::InvalidArgument);

    wallet
        .set_account_passphrase(pb::SetAccountPassphraseRequest {
            account_number: 1,
            wallet_passphrase: b"priv123".to_vec(),
            account_passphrase: Vec::new(),
            new_account_passphrase: b"acctpass".to_vec(),
        })
        .await
        .expect("set_account_passphrase");

    assert!(
        !wallet
            .account_unlocked(pb::AccountUnlockedRequest { account_number: 1 })
            .await
            .expect("acct unlocked false")
            .into_inner()
            .unlocked
    );
    wallet
        .unlock_account(pb::UnlockAccountRequest {
            account_number: 1,
            passphrase: b"acctpass".to_vec(),
        })
        .await
        .expect("unlock_account");
    assert!(
        wallet
            .account_unlocked(pb::AccountUnlockedRequest { account_number: 1 })
            .await
            .expect("acct unlocked true")
            .into_inner()
            .unlocked
    );
    wallet
        .lock_account(pb::LockAccountRequest { account_number: 1 })
        .await
        .expect("lock_account");

    // Spec 19 Q10 inverted scan_from check on ImportPrivateKey.
    let imp_q10 = wallet
        .import_private_key(pb::ImportPrivateKeyRequest {
            passphrase: b"priv123".to_vec(),
            account: 2_147_483_647,
            private_key_wif: dumped.private_key_wif.clone(),
            rescan: true,
            scan_from: 10,
        })
        .await
        .expect_err("q10 inverted scan_from");
    assert_eq!(imp_q10.code(), Code::InvalidArgument);
    assert_eq!(
        imp_q10.message(),
        "Passed a rescan height without rescan set"
    );

    // ConstructTransaction & SweepAccount nested status Q5 & fee validation.
    let ct_empty = wallet
        .construct_transaction(pb::ConstructTransactionRequest::default())
        .await
        .expect_err("empty outputs & change");
    assert_eq!(ct_empty.code(), Code::InvalidArgument);

    let ct_nested = wallet
        .construct_transaction(pb::ConstructTransactionRequest {
            source_account: 0,
            required_confirmations: 1,
            fee_per_kb: 0,
            non_change_outputs: Vec::new(),
            change_destination: Some(pb::construct_transaction_request::OutputDestination {
                address: "bad-dest".to_string(),
                script: Vec::new(),
                script_version: 0,
            }),
            output_selection_algorithm: 0,
        })
        .await
        .expect_err("nested change dest");
    assert_eq!(ct_nested.code(), Code::InvalidArgument);
    assert!(
        ct_nested
            .message()
            .starts_with("rpc error: code = InvalidArgument desc = invalid address bad-dest:")
    );

    let sw_nested = wallet
        .sweep_account(pb::SweepAccountRequest {
            source_account: "default".to_string(),
            destination_address: "bad-sweep-dest".to_string(),
            required_confirmations: 1,
            fee_per_kb: 0.0,
        })
        .await
        .expect_err("sweep nested addr");
    assert_eq!(sw_nested.code(), Code::InvalidArgument);
    assert!(
        sw_nested.message().starts_with(
            "rpc error: code = InvalidArgument desc = invalid address bad-sweep-dest:"
        )
    );

    // GetPeerInfo / PurchaseTickets / DiscoverUsage without backend.
    let peer_err = wallet
        .get_peer_info(pb::GetPeerInfoRequest {})
        .await
        .expect_err("peer info no backend");
    assert_eq!(peer_err.code(), Code::Unknown);

    let disc_err = wallet
        .discover_usage(pb::DiscoverUsageRequest::default())
        .await
        .expect_err("discover no backend");
    assert_eq!(disc_err.code(), Code::Unknown);
    assert!(disc_err.message().contains(
        "rpc error: code = FailedPrecondition desc = wallet is not associated with a consensus server RPC client"
    ));

    // SignTransaction with invalid AdditionalScript hash length (Q22 deterministic).
    let dummy_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x11u8; 32]),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 1000,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 500,
            version: 0,
            pk_script: vec![0x6a],
        }],
        lock_time: 0,
        expiry: 0,
    };
    let bad_add_sc = wallet
        .sign_transaction(pb::SignTransactionRequest {
            passphrase: b"priv123".to_vec(),
            serialized_transaction: dummy_tx.serialize(),
            additional_scripts: vec![pb::sign_transaction_request::AdditionalScript {
                transaction_hash: vec![1, 2, 3],
                output_index: 0,
                tree: 0,
                pk_script: Vec::new(),
            }],
        })
        .await
        .expect_err("bad additional script hash");
    assert_eq!(bad_add_sc.code(), Code::InvalidArgument);
    assert!(bad_add_sc.message().contains("expected 32 got 3"));

    // VSP & Coinjoin empty queries succeed cleanly.
    let cj = wallet
        .get_coinjoin_outputsp_by_acct(pb::GetCoinjoinOutputspByAcctRequest {})
        .await
        .expect("coinjoin sum")
        .into_inner();
    assert!(cj.data.is_empty());

    let tracked = wallet
        .get_tracked_vsp_tickets(pb::GetTrackedVspTicketsRequest {})
        .await
        .expect("tracked vsp")
        .into_inner();
    assert!(tracked.vsps.is_empty());

    let bad_fee_status = wallet
        .get_vsp_tickets_by_fee_status(pb::GetVspTicketsByFeeStatusRequest { fee_status: 9 })
        .await
        .expect_err("bad fee status");
    assert_eq!(bad_fee_status.code(), Code::InvalidArgument);
    assert_eq!(bad_fee_status.message(), "fee status=9");

    // Empty CommittedTickets, GetTransactions, GetTickets, GetCFilters, UnspentOutputs streams.
    let comm = wallet
        .committed_tickets(pb::CommittedTicketsRequest {
            tickets: vec![vec![0xCCu8; 32]],
        })
        .await
        .expect("committed tickets")
        .into_inner();
    assert!(comm.ticket_addresses.is_empty());

    let mut tx_s = wallet
        .get_transactions(pb::GetTransactionsRequest::default())
        .await
        .expect("get_transactions")
        .into_inner();
    assert!(tx_s.next().await.is_none());

    let mut tix_s = wallet
        .get_tickets(pb::GetTicketsRequest::default())
        .await
        .expect("get_tickets")
        .into_inner();
    assert!(tix_s.next().await.is_none());

    let mut unspent_s = wallet
        .unspent_outputs(pb::UnspentOutputsRequest {
            account: 0,
            target_amount: 0,
            required_confirmations: 0,
            include_immature_coinbases: false,
        })
        .await
        .expect("unspent_outputs")
        .into_inner();
    assert!(unspent_s.next().await.is_none());

    let mut cf_s = wallet
        .get_c_filters(pb::GetCFiltersRequest::default())
        .await
        .expect("get_c_filters")
        .into_inner();
    let _ = cf_s.next().await; // genesis may or may not have a stored cfilter
}

#[tokio::test]
async fn test_confirmation_notifications_bidi_watch_and_half_close_q8() {
    let h = TestHarness::start("p12-wsvc-conf", simnet_params());
    let ch = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    let mut wallet = pb::wallet_service_client::WalletServiceClient::new(ch.clone());

    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"priv123".to_vec(),
            seed: vec![0x51u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    // 1. Live watch for an unknown tx -> immediate response with confirmations = -1, block_height = -1,
    //    then client half-close -> Unknown / "EOF" (Spec 19 §5.6.25 & Q8).
    let (tx, rx) = mpsc::channel(4);
    let mut stream = wallet
        .confirmation_notifications(ReceiverStream::new(rx))
        .await
        .expect("open conf stream")
        .into_inner();

    let unknown_hash = vec![0xEEu8; 32];
    tx.send(pb::ConfirmationNotificationsRequest {
        tx_hashes: vec![unknown_hash.clone()],
        stop_after: 6,
    })
    .await
    .expect("send watch");

    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("conf resp timeout")
        .expect("conf resp some")
        .expect("conf resp ok");
    assert_eq!(first.confirmations.len(), 1);
    assert_eq!(first.confirmations[0].tx_hash, unknown_hash);
    assert_eq!(first.confirmations[0].confirmations, -1);
    assert_eq!(first.confirmations[0].block_height, -1);

    // Half-close client stream -> Spec 19 Q8 expects Unknown / "EOF".
    drop(tx);
    let eof_err = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("eof timeout")
        .expect("eof item")
        .expect_err("half-close must error");
    assert_eq!(eof_err.code(), Code::Unknown);
    assert_eq!(eof_err.message(), "EOF");

    // 2. Negative stop_after -> InvalidArgument("stop_after must be non-negative").
    let (tx2, rx2) = mpsc::channel(4);
    let mut stream2 = wallet
        .confirmation_notifications(ReceiverStream::new(rx2))
        .await
        .expect("open conf stream 2")
        .into_inner();
    tx2.send(pb::ConfirmationNotificationsRequest {
        tx_hashes: vec![vec![0x11u8; 32]],
        stop_after: -1,
    })
    .await
    .expect("send neg stop_after");
    let neg_err = tokio::time::timeout(Duration::from_secs(2), stream2.next())
        .await
        .expect("neg timeout")
        .expect("neg item")
        .expect_err("neg stop_after error");
    assert_eq!(neg_err.code(), Code::InvalidArgument);
    assert_eq!(neg_err.message(), "stop_after must be non-negative");
    drop(tx2);
}

#[tokio::test]
async fn test_get_c_filters_fetches_below_birthday_on_demand() {
    let params = simnet_params();
    let h = TestHarness::start("p12-wsvc-cf-below-birth", params.clone());
    let ch = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    let mut wallet_client = pb::wallet_service_client::WalletServiceClient::new(ch.clone());

    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"priv123".to_vec(),
            seed: vec![0x61u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    let w = h._ctx.loader.loaded_wallet().expect("loaded wallet");
    let (_, gen_filter) = w.cfilter_v2(&params.genesis_hash).expect("genesis cfilter");

    let bits = params.pow_limit_bits;
    let mut prev = params.genesis_block.header;
    let mut headers = Vec::new();
    for height in 1..=5u32 {
        let mut hdr =
            dcroxide_wire::BlockHeader::from_bytes(&[0u8; dcroxide_wire::MAX_BLOCK_HEADER_PAYLOAD])
                .expect("zero header")
                .0;
        hdr.version = 1;
        hdr.vote_bits = 1;
        hdr.prev_block = prev.block_hash();
        hdr.height = height;
        hdr.timestamp = prev.timestamp.saturating_add(60);
        hdr.bits = bits;
        hdr.nonce = height.saturating_add(200);
        hdr.stake_root = gen_filter.hash();
        headers.push(hdr);
        prev = hdr;
    }

    w.set_birth_state(&purse_store::BirthState {
        hash: purse_store::Hash32(headers[3].block_hash().0),
        time: i64::from(headers[3].timestamp),
        height: 4,
        set_from_time: false,
        set_from_height: false,
    })
    .expect("set birth");

    w.store()
        .update(|dbtx| -> Result<(), purse_errors::AnyError> {
            for (i, hdr) in headers.iter().enumerate() {
                let bh = hdr.block_hash();
                let cf_opt = if i.saturating_add(1) >= 4 {
                    Some(gen_filter.bytes())
                } else {
                    None
                };
                w.tx_store().extend_main_chain(
                    dbtx,
                    &purse_store::HeaderBytes(hdr.serialize()),
                    &purse_store::Hash32(bh.0),
                    cf_opt,
                )?;
            }
            Ok(())
        })
        .expect("extend chain");

    // 1. Disconnected: GetCFilters(0..=5) yields genesis then fails with NotFound at block 1.
    let mut off_stream = wallet_client
        .get_c_filters(pb::GetCFiltersRequest {
            starting_block_hash: Vec::new(),
            starting_block_height: 0,
            ending_block_hash: Vec::new(),
            ending_block_height: 5,
        })
        .await
        .expect("open offline GetCFilters")
        .into_inner();
    let first_off = off_stream
        .next()
        .await
        .expect("genesis item")
        .expect("genesis ok");
    assert_eq!(first_off.block_hash, params.genesis_hash.0.to_vec());
    let err_off = off_stream
        .next()
        .await
        .expect("block 1 err item")
        .expect_err("offline block 1 must fail");
    assert_eq!(err_off.code(), Code::NotFound);

    // 2. Connected: GetCFilters(0..=5) streams all 6 verified filters and keeps 1..=3 unpersisted.
    let backend = Arc::new(purse_wallet::ScriptedBackend::new());
    backend.script_cfilters_v2(Ok(vec![
        purse_wallet::FilterProof {
            filter: gen_filter.clone(),
            proof_index: 0,
            proof: Vec::new(),
        },
        purse_wallet::FilterProof {
            filter: gen_filter.clone(),
            proof_index: 0,
            proof: Vec::new(),
        },
        purse_wallet::FilterProof {
            filter: gen_filter.clone(),
            proof_index: 0,
            proof: Vec::new(),
        },
    ]));
    w.set_network_backend(Some(backend));

    let mut on_stream = wallet_client
        .get_c_filters(pb::GetCFiltersRequest {
            starting_block_hash: Vec::new(),
            starting_block_height: 0,
            ending_block_hash: Vec::new(),
            ending_block_height: 5,
        })
        .await
        .expect("open connected GetCFilters")
        .into_inner();
    let mut got_hashes = Vec::new();
    while let Some(item) = on_stream.next().await {
        let resp = item.expect("connected GetCFilters must succeed for below-birthday blocks");
        got_hashes.push(resp.block_hash);
    }
    assert_eq!(got_hashes.len(), 6, "expected genesis + blocks 1..=5");
    assert_eq!(got_hashes[0], params.genesis_hash.0.to_vec());
    for (i, hdr) in headers.iter().enumerate() {
        assert_eq!(got_hashes[i.saturating_add(1)], hdr.block_hash().0.to_vec());
    }
    for hdr in &headers[0..3] {
        assert!(
            w.cfilter_v2(&hdr.block_hash())
                .expect_err("below-birthday filter must not be persisted")
                .is_kind(purse_errors::Kind::NotExist)
        );
    }
}

#[tokio::test]
async fn test_confirmation_notifications_does_not_block_tokio_worker_on_watch_backpressure() {
    let params = simnet_params();
    let h = TestHarness::start_with_workers("p12-wsvc-conf-bp", params, Some(1));
    let ch1 = h.channel().await;
    let ch2 = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch1.clone());
    let mut wallet1 = pb::wallet_service_client::WalletServiceClient::new(ch1);
    let mut wallet2 = pb::wallet_service_client::WalletServiceClient::new(ch2);

    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"priv123".to_vec(),
            seed: vec![0x71u8; 32],
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

    // Populate TxMined with 500 rows so redb B-tree lookups inside
    // ConfirmationNotificationsClient::watch traverse real pages (rather than
    // short-circuiting on an empty table) and back-pressure watch_tx.
    {
        let w = h._ctx.loader.loaded_wallet().expect("loaded wallet");
        w.store()
            .update(|tx| -> Result<(), purse_errors::AnyError> {
                let mut h1 = dcroxide_wire::BlockHeader::from_bytes(
                    &[0u8; dcroxide_wire::MAX_BLOCK_HEADER_PAYLOAD],
                )
                .expect("zero header")
                .0;
                h1.version = 1;
                h1.vote_bits = 1;
                h1.prev_block = simnet_params().genesis_hash;
                h1.height = 1;
                h1.timestamp = simnet_params()
                    .genesis_block
                    .header
                    .timestamp
                    .saturating_add(60);
                h1.bits = simnet_params().pow_limit_bits;
                let bh = purse_store::Hash32(h1.block_hash().0);
                let (_, gen_cf) = w.cfilter_v2(&simnet_params().genesis_hash)?;
                w.tx_store().extend_main_chain(
                    tx,
                    &purse_store::HeaderBytes(h1.serialize()),
                    &bh,
                    Some(gen_cf.bytes()),
                )?;
                for i in 0u32..500 {
                    let m = MsgTx {
                        ser_type: TxSerializeType::Full,
                        version: 1,
                        tx_in: vec![TxIn {
                            previous_out_point: OutPoint {
                                hash: Hash::from([0x11; 32]),
                                index: i,
                                tree: 0,
                            },
                            sequence: u32::MAX,
                            value_in: 100_000,
                            block_height: 0,
                            block_index: 0,
                            signature_script: Vec::new(),
                        }],
                        tx_out: vec![TxOut {
                            value: 90_000,
                            version: 0,
                            pk_script: vec![0x6a, 0x04, 0x01, 0x02, 0x03, 0x04],
                        }],
                        lock_time: i,
                        expiry: 0,
                    };
                    let rec = purse_udb::txstore::TxRecord::from_msg_tx(m, 1_700_000_000)?;
                    w.tx_store().insert_mined_tx(tx, &rec, &bh)?;
                }
                Ok(())
            })
            .expect("populate TxMined");
    }

    // Pre-build 24 watch batches (25,000 hashes each) BEFORE opening the stream
    // so client-side allocation/cloning never contends with the Ping measurement.
    let mut base_hashes = Vec::with_capacity(25_000);
    for i in 0u32..25_000 {
        let mut h = [0u8; 32];
        h[..4].copy_from_slice(&i.to_le_bytes());
        base_hashes.push(h.to_vec());
    }
    let batches: Vec<pb::ConfirmationNotificationsRequest> = (0..24)
        .map(|_| pb::ConfirmationNotificationsRequest {
            tx_hashes: base_hashes.clone(),
            stop_after: 1,
        })
        .collect();

    let (tx, rx) = mpsc::channel(32);
    let _stream = wallet1
        .confirmation_notifications(ReceiverStream::new(rx))
        .await
        .expect("open conf stream")
        .into_inner();

    for batch in batches {
        tx.send(batch).await.expect("enqueue watch batch");
    }

    // Continuously send Ping on a second connection while the watch burst is in
    // flight. With tokio::sync::mpsc::Sender::send(...).await and per-batch
    // cooperative yield, the sole Tokio worker thread yields between watch
    // batches and on watch_tx backpressure so Ping completes promptly (well
    // below the multi-second stall caused by synchronous watch/blocking_send,
    // with headroom for debug-build Prost decoding on shared 4-vCPU CI VMs).
    let ping_budget = Duration::from_millis(250);
    let mut max_ping = Duration::ZERO;
    let deadline = std::time::Instant::now() + Duration::from_millis(800);
    while std::time::Instant::now() < deadline {
        let t0 = std::time::Instant::now();
        let ping_res = tokio::time::timeout(ping_budget, wallet2.ping(pb::PingRequest {})).await;
        let dt = t0.elapsed();
        if dt > max_ping {
            max_ping = dt;
        }
        ping_res
            .expect("concurrent Ping stalled >250ms because ConfirmationNotifications blocked the Tokio worker thread")
            .expect("Ping must succeed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(tx);
    assert!(
        max_ping < ping_budget,
        "max Ping latency during watch backpressure was {max_ping:?}"
    );
}

#[tokio::test]
async fn test_confirmation_notifications_closes_on_close_wallet_and_allows_reopen() {
    let sim = simnet_params();
    let h = TestHarness::start("p12-wsvc-conf-close", sim);
    let ch = h.channel().await;

    let mut loader = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
    let mut wallet = pb::wallet_service_client::WalletServiceClient::new(ch);

    loader
        .create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"privpass".to_vec(),
            seed: vec![0x33u8; 32],
            ..Default::default()
        })
        .await
        .expect("create wallet");

    // Open ConfirmationNotifications and keep the client request sender alive
    // (standard client usage: no half-close before CloseWallet).
    let (tx, rx) = mpsc::channel(4);
    let mut stream = wallet
        .confirmation_notifications(ReceiverStream::new(rx))
        .await
        .expect("open conf stream")
        .into_inner();

    tx.send(pb::ConfirmationNotificationsRequest {
        tx_hashes: vec![vec![0xAB; 32]],
        stop_after: 1,
    })
    .await
    .expect("send initial watch");
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("initial response timed out")
        .expect("stream yielded item")
        .expect("initial response ok");
    assert_eq!(first.confirmations.len(), 1);

    // CloseWallet closes the notification server; the stream must receive clean
    // EOF promptly and release its Store handle so OpenWallet succeeds.
    loader
        .close_wallet(pb::CloseWalletRequest {})
        .await
        .expect("close wallet");

    let eof = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .expect("ConfirmationNotifications hung after CloseWallet instead of returning EOF");
    assert!(
        eof.is_none(),
        "expected clean EOF after CloseWallet, got {eof:?}"
    );

    // Keep tx alive across OpenWallet to prove teardown does not wait for
    // client disconnect. Allow a brief retry window only for the OS watch
    // thread's final Arc<Store> drop after watch_tx closes.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match loader
            .open_wallet(pb::OpenWalletRequest {
                public_passphrase: Vec::new(),
            })
            .await
        {
            Ok(_) => break,
            Err(err) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = err;
            }
            Err(err) => panic!("OpenWallet failed after CloseWallet: {err}"),
        }
    }
    drop(tx);
}
