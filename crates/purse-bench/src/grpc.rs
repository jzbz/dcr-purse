// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 12 gRPC 10.0.0 server concurrency workloads (ADR-0004, ADR-0008 Open
//! point 4, ADR-0014 §4 Phase 7/12 row, Phase 12 Slice P7), mirroring
//! `tools/oracle/cmd/bench/grpc.go` fixture-for-fixture and check-for-check
//! over `purse-grpc` (`GrpcServer` + `GrpcRouter` + `GrpcTlsConfig`).

use std::future::Future;
use std::io::Write;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dcroxide_certgen::{CertEnv, Curve, new_tls_cert_pair};
use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_wire::{MsgTx, OutPoint, TxIn, TxOut, TxSerializeType};
use http::{Request, Response, Uri};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_grpc::{
    GrpcRouter, GrpcServer, GrpcServerConfig, GrpcServiceContext, GrpcTlsConfig, LoaderReadiness,
};
use purse_loader::Loader;
use purse_snacl::{Limits, OsRandom};
use purse_store::OpenOptions;
use purse_testutil::{SplitMix64, hex};
use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
use purse_wallet::{Config as WalletConfig, GapPolicy, Wallet};
use purse_walletrpc as pb;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::Barrier as AsyncBarrier;
use tokio_rustls::TlsConnector;
use tokio_stream::StreamExt;
use tonic::body::Body as TonicBody;
use tower_service::Service;

use crate::harness::Harness;
use crate::workloads::sha256_lines;

const RELAY_FEE: Amount = Amount(10_000);

const ALL_WORKLOADS: &[&str] = &[
    "grpc.c1.balance.p50",
    "grpc.c1.balance.p99",
    "grpc.c1.balance.per_req",
    "grpc.c8.balance.p50",
    "grpc.c8.balance.p99",
    "grpc.c8.balance.per_req",
    "grpc.c1.accounts.p50",
    "grpc.c1.accounts.p99",
    "grpc.c1.accounts.per_req",
    "grpc.c8.accounts.p50",
    "grpc.c8.accounts.p99",
    "grpc.c8.accounts.per_req",
    "grpc.c1.validateaddress.p50",
    "grpc.c1.validateaddress.p99",
    "grpc.c1.validateaddress.per_req",
    "grpc.c8.validateaddress.p50",
    "grpc.c8.validateaddress.p99",
    "grpc.c8.validateaddress.per_req",
    "grpc.c1.gettransactions.p50",
    "grpc.c1.gettransactions.p99",
    "grpc.c1.gettransactions.per_req",
    "grpc.c8.gettransactions.p50",
    "grpc.c8.gettransactions.p99",
    "grpc.c8.gettransactions.per_req",
    "grpc.c1.signmessage.p50",
    "grpc.c1.signmessage.p99",
    "grpc.c1.signmessage.per_req",
    "grpc.c8.signmessage.p50",
    "grpc.c8.signmessage.p99",
    "grpc.c8.signmessage.per_req",
    "grpc.c1.nextaddress.p50",
    "grpc.c1.nextaddress.p99",
    "grpc.c1.nextaddress.per_req",
    "grpc.c8.nextaddress.p50",
    "grpc.c8.nextaddress.p99",
    "grpc.c8.nextaddress.per_req",
];

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

fn percentile_ns(sorted: &[f64], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (sorted.len() * pct / 100).min(sorted.len() - 1);
    sorted[idx]
}

#[cfg(target_os = "linux")]
fn proc_status_kib(field: &str) -> u64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

#[cfg(not(target_os = "linux"))]
fn proc_status_kib(_field: &str) -> u64 {
    0
}

fn spawn_rss_sampler() -> (Arc<AtomicBool>, Arc<AtomicU64>, thread::JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicU64::new(proc_status_kib("RssAnon:")));
    let s = Arc::clone(&stop);
    let p = Arc::clone(&peak);
    let h = thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let cur = proc_status_kib("RssAnon:");
            p.fetch_max(cur, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(2));
        }
    });
    (stop, peak, h)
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
    async fn connect(addr: SocketAddr, tls_cfg: Arc<ClientConfig>) -> Self {
        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let _ = tcp.set_nodelay(true);
        let tls = TlsConnector::from(tls_cfg)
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

fn build_client_tls_config(
    server_cert_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
) -> Arc<ClientConfig> {
    let srv_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(server_cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .expect("parse server cert");
    let cli_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(client_cert_pem)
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
    Arc::new(cfg)
}

fn build_fixture(dir: &Path, smoke: bool) -> String {
    let params = simnet_params();
    let store = OpenOptions::new()
        .create(&dir.join("wallet.redb"))
        .expect("create grpc bench store");
    let seed: [u8; 32] = std::array::from_fn(|i| i as u8);
    purse_wallet::create(
        &store,
        &params,
        b"public",
        b"private",
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create grpc bench wallet");
    let w = Wallet::open(
        Arc::new(store),
        params,
        b"public",
        WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            relay_fee: RELAY_FEE,
            ..WalletConfig::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open grpc bench wallet");
    w.unlock(b"private", None)
        .expect("unlock grpc bench wallet");

    let ctx = Ctx::background();
    let mut scripts = Vec::with_capacity(20);
    let mut addr0 = String::new();
    for i in 0..20 {
        let addr = w
            .new_external_address(&ctx, DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
            .expect("derive fixture address");
        if i == 0 {
            addr0 = addr.to_string();
        }
        let (_ver, pk) = addr.payment_script();
        scripts.push(pk);
    }

    let tx_count: usize = if smoke { 32 } else { 200 };
    let mut rng = SplitMix64(0x6772_7063);
    for i in 0..tx_count {
        let mut prev = [0u8; 32];
        rng.fill(&mut prev);
        let value = 10_000_000_i64 + (i as i64) * 100_000;
        let tx = MsgTx {
            ser_type: TxSerializeType::Full,
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash(prev),
                    index: i as u32,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: value + RELAY_FEE.0,
                block_height: 0,
                block_index: u32::MAX,
                signature_script: vec![0x51],
            }],
            tx_out: vec![TxOut {
                value,
                version: 0,
                pk_script: scripts[i % scripts.len()].clone(),
            }],
            lock_time: 0,
            expiry: 0,
        };
        w.add_transaction(&ctx, &tx)
            .expect("add fixture funding tx");
    }

    drop(w);
    addr0
}

type WalletClient = pb::wallet_service_client::WalletServiceClient<MtlsH2Chan>;

#[allow(clippy::too_many_arguments)]
fn bench_grpc_concurrent<W, F, Fut>(
    h: &mut Harness<W>,
    rt: &tokio::runtime::Runtime,
    base_name: &str,
    addr: SocketAddr,
    client_tls: &Arc<ClientConfig>,
    clients: usize,
    total_reqs: usize,
    op: F,
) where
    W: Write,
    F: Fn(WalletClient) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = u64> + Send + 'static,
{
    let p50_name = format!("{base_name}.p50");
    let p99_name = format!("{base_name}.p99");
    let per_name = format!("{base_name}.per_req");
    if !h.any_selected(&[p50_name.as_str(), p99_name.as_str(), per_name.as_str()]) {
        return;
    }

    let reqs_per_client = (total_reqs / clients).max(1);
    let actual_total = reqs_per_client * clients;
    let reps = h.config().reps;
    let smoke = h.config().smoke;
    let op = Arc::new(op);

    let (p50_reps, p99_reps, per_reps, sink_acc) = rt.block_on(async {
        let mut clis = Vec::with_capacity(clients);
        let warm = if smoke { 1 } else { 4 };
        let mut sink_acc = 0u64;
        for _ in 0..clients {
            let chan = MtlsH2Chan::connect(addr, Arc::clone(client_tls)).await;
            let cli = pb::wallet_service_client::WalletServiceClient::new(chan);
            for _ in 0..warm {
                sink_acc ^= op(cli.clone()).await;
            }
            clis.push(cli);
        }

        let mut p50_reps = Vec::with_capacity(reps);
        let mut p99_reps = Vec::with_capacity(reps);
        let mut per_reps = Vec::with_capacity(reps);

        for _ in 0..reps {
            let ready = Arc::new(AsyncBarrier::new(clients + 1));
            let done = Arc::new(AsyncBarrier::new(clients + 1));
            let mut handles = Vec::with_capacity(clients);
            for cli in &clis {
                let rb = Arc::clone(&ready);
                let db = Arc::clone(&done);
                let cli = cli.clone();
                let op = Arc::clone(&op);
                handles.push(tokio::spawn(async move {
                    let mut local = Vec::with_capacity(reqs_per_client);
                    let mut s_acc = 0u64;
                    rb.wait().await;
                    for _ in 0..reqs_per_client {
                        let t0 = Instant::now();
                        s_acc ^= op(cli.clone()).await;
                        local.push(t0.elapsed().as_nanos() as f64);
                    }
                    db.wait().await;
                    (local, s_acc)
                }));
            }
            ready.wait().await;
            let start_wall = Instant::now();
            done.wait().await;
            let wall_ns = start_wall.elapsed().as_nanos() as f64;
            let mut lats = Vec::with_capacity(actual_total);
            for handle in handles {
                let (local, s_acc) = handle.await.expect("grpc worker");
                lats.extend(local);
                sink_acc ^= s_acc;
            }
            lats.sort_by(f64::total_cmp);
            p50_reps.push(percentile_ns(&lats, 50));
            p99_reps.push(percentile_ns(&lats, 99));
            per_reps.push(wall_ns / actual_total as f64);
        }

        (p50_reps, p99_reps, per_reps, sink_acc)
    });

    h.mix_sink(sink_acc);
    h.record_series(&p50_name, &p50_reps, actual_total as u64);
    h.record_series(&p99_name, &p99_reps, actual_total as u64);
    h.record_series(&per_name, &per_reps, actual_total as u64);
}

struct BenchCertEnv {
    now: i64,
    seed: u8,
}

impl BenchCertEnv {
    fn new(seed: u8) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            now: i64::try_from(now).unwrap_or(1_700_000_000),
            seed,
        }
    }
}

impl CertEnv for BenchCertEnv {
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

/// Runs the Phase 12 `grpc.*` concurrency workloads.
pub fn run<W: Write>(h: &mut Harness<W>) {
    if !h.any_selected(ALL_WORKLOADS) {
        return;
    }
    let smoke = h.config().smoke;
    let tmp = std::env::temp_dir().join(format!("purse-bench-grpc-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create grpc bench temp dir");

    let (rss_stop, rss_peak, rss_handle) = spawn_rss_sampler();
    let addr0 = build_fixture(&tmp, smoke);

    // Open through real Loader + GrpcServer (exact production path).
    let params = simnet_params();
    let loader = Arc::new(Loader::new(
        params.clone(),
        tmp.clone(),
        WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            relay_fee: RELAY_FEE,
            ..WalletConfig::default()
        },
    ));
    let wallet = loader
        .open_existing_wallet(b"public")
        .expect("loader open existing wallet");
    wallet
        .unlock(b"private", None)
        .expect("unlock loaded wallet");

    // Generate P-256 mTLS server & client cert pairs (matching Decrediton default).
    let mut srv_env = BenchCertEnv::new(11);
    let mut cli_env = BenchCertEnv::new(22);
    let valid_until = srv_env.now.saturating_add(86_400);
    let hosts = ["localhost".to_string(), "127.0.0.1".to_string()];
    let srv_pair = new_tls_cert_pair(
        &mut srv_env,
        Curve::P256,
        "purse-bench-server",
        valid_until,
        &hosts,
    )
    .expect("generate server cert");
    let cli_pair = new_tls_cert_pair(
        &mut cli_env,
        Curve::P256,
        "purse-bench-client",
        valid_until,
        &hosts,
    )
    .expect("generate client cert");

    let (tls_cfg, ca_added) =
        GrpcTlsConfig::from_pem(&srv_pair.cert, &srv_pair.key, Some(&cli_pair.cert))
            .expect("build server GrpcTlsConfig");
    assert!(ca_added, "client CA must be loaded");

    let client_tls = build_client_tls_config(&srv_pair.cert, &cli_pair.cert, &cli_pair.key);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let svc_ctx = Arc::new(GrpcServiceContext::new(
        params.clone(),
        tmp.to_string_lossy().into_owned(),
        Arc::clone(&loader),
        ctx.clone(),
    ));
    let readiness = Arc::new(LoaderReadiness::new(Arc::clone(&loader)));
    let router = GrpcRouter::new(svc_ctx);
    let srv_cfg = GrpcServerConfig::new(params, tls_cfg);
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind grpc bench listener");
    let srv =
        GrpcServer::start(ctx, srv_cfg, readiness, router, vec![lis]).expect("start grpc server");
    let addr = srv.listen_addrs()[0];

    let client_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(std::thread::available_parallelism().map_or(8, |n| n.get()))
        .enable_all()
        .thread_name("purse-bench-grpc-cli")
        .build()
        .expect("build client tokio runtime");

    // Cross-check identical fixture responses against Go.
    let (bal_canon, acct_lines, val_canon, sign_sig, tx_hashes) = client_rt.block_on(async {
        let chan = MtlsH2Chan::connect(addr, Arc::clone(&client_tls)).await;
        let mut cli = pb::wallet_service_client::WalletServiceClient::new(chan);

        let bal = cli
            .balance(pb::BalanceRequest {
                account_number: 0,
                required_confirmations: 0,
            })
            .await
            .expect("balance check")
            .into_inner();
        let bal_canon = format!(
            "{}:{}:{}:{}:{}:{}:{}",
            bal.total,
            bal.spendable,
            bal.immature_reward,
            bal.immature_stake_generation,
            bal.locked_by_tickets,
            bal.voting_authority,
            bal.unconfirmed
        );

        let accts = cli
            .accounts(pb::AccountsRequest {})
            .await
            .expect("accounts check")
            .into_inner();
        let mut acct_lines = Vec::with_capacity(1 + accts.accounts.len());
        acct_lines.push(format!(
            "{}:{}",
            accts.current_block_height,
            hex(&accts.current_block_hash)
        ));
        for a in &accts.accounts {
            acct_lines.push(format!(
                "{}:{}:{}:{}:{}:{}",
                a.account_number,
                a.account_name,
                a.total_balance,
                a.external_key_count,
                a.internal_key_count,
                a.imported_key_count
            ));
        }

        let val = cli
            .validate_address(pb::ValidateAddressRequest {
                address: addr0.clone(),
            })
            .await
            .expect("validate_address check")
            .into_inner();
        let val_canon = format!(
            "{}:{}:{}:{}:{}:{}",
            val.is_valid,
            val.is_mine,
            val.account_number,
            val.pub_key_addr,
            hex(&val.pub_key),
            val.is_script
        );

        let sign = cli
            .sign_message(pb::SignMessageRequest {
                address: addr0.clone(),
                message: "bench-payload".to_string(),
                passphrase: Vec::new(),
            })
            .await
            .expect("sign_message check")
            .into_inner();

        let mut stream = cli
            .get_transactions(pb::GetTransactionsRequest {
                starting_block_hash: Vec::new(),
                starting_block_height: 0,
                ending_block_hash: Vec::new(),
                ending_block_height: 0,
                minimum_recent_transactions: 0,
                target_transaction_count: 50,
            })
            .await
            .expect("get_transactions check")
            .into_inner();
        let mut tx_hashes = Vec::new();
        while let Some(item) = stream.next().await {
            let msg = item.expect("get_transactions stream item");
            if let Some(mined) = msg.mined_transactions {
                for t in mined.transactions {
                    tx_hashes.push(hex(&t.hash));
                }
            }
            for t in msg.unmined_transactions {
                tx_hashes.push(hex(&t.hash));
            }
        }
        tx_hashes.sort();

        (bal_canon, acct_lines, val_canon, sign.signature, tx_hashes)
    });

    h.check("grpc.balance_sha256", sha256_hex(bal_canon.as_bytes()));
    h.check("grpc.accounts_sha256", sha256_lines(&acct_lines));
    h.check(
        "grpc.validateaddress_sha256",
        sha256_hex(val_canon.as_bytes()),
    );
    h.check("grpc.signmessage_sha256", sha256_hex(&sign_sig));
    h.check("grpc.gettransactions_count", tx_hashes.len());
    h.check("grpc.gettransactions_sha256", sha256_lines(&tx_hashes));

    let fast_n = if smoke { 8 } else { 800 };
    let med_n = if smoke { 8 } else { 160 };

    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.balance",
        addr,
        &client_tls,
        1,
        fast_n,
        |mut cli| async move {
            let r = cli
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: 0,
                })
                .await
                .expect("balance")
                .into_inner();
            r.total as u64
        },
    );
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.balance",
        addr,
        &client_tls,
        8,
        fast_n,
        |mut cli| async move {
            let r = cli
                .balance(pb::BalanceRequest {
                    account_number: 0,
                    required_confirmations: 0,
                })
                .await
                .expect("balance")
                .into_inner();
            r.total as u64
        },
    );

    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.accounts",
        addr,
        &client_tls,
        1,
        fast_n,
        |mut cli| async move {
            let r = cli
                .accounts(pb::AccountsRequest {})
                .await
                .expect("accounts")
                .into_inner();
            r.accounts.len() as u64
        },
    );
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.accounts",
        addr,
        &client_tls,
        8,
        fast_n,
        |mut cli| async move {
            let r = cli
                .accounts(pb::AccountsRequest {})
                .await
                .expect("accounts")
                .into_inner();
            r.accounts.len() as u64
        },
    );

    let addr0_val1 = addr0.clone();
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.validateaddress",
        addr,
        &client_tls,
        1,
        fast_n,
        move |mut cli| {
            let a = addr0_val1.clone();
            async move {
                let r = cli
                    .validate_address(pb::ValidateAddressRequest { address: a })
                    .await
                    .expect("validate_address")
                    .into_inner();
                r.pub_key.len() as u64
            }
        },
    );
    let addr0_val8 = addr0.clone();
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.validateaddress",
        addr,
        &client_tls,
        8,
        fast_n,
        move |mut cli| {
            let a = addr0_val8.clone();
            async move {
                let r = cli
                    .validate_address(pb::ValidateAddressRequest { address: a })
                    .await
                    .expect("validate_address")
                    .into_inner();
                r.pub_key.len() as u64
            }
        },
    );

    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.gettransactions",
        addr,
        &client_tls,
        1,
        med_n,
        |mut cli| async move {
            let mut st = cli
                .get_transactions(pb::GetTransactionsRequest {
                    starting_block_hash: Vec::new(),
                    starting_block_height: 0,
                    ending_block_hash: Vec::new(),
                    ending_block_height: 0,
                    minimum_recent_transactions: 0,
                    target_transaction_count: 50,
                })
                .await
                .expect("get_transactions")
                .into_inner();
            let mut count = 0u64;
            while let Some(item) = st.next().await {
                let m = item.expect("get_transactions item");
                count += m.unmined_transactions.len() as u64;
                if let Some(mined) = m.mined_transactions {
                    count += mined.transactions.len() as u64;
                }
            }
            count
        },
    );
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.gettransactions",
        addr,
        &client_tls,
        8,
        med_n,
        |mut cli| async move {
            let mut st = cli
                .get_transactions(pb::GetTransactionsRequest {
                    starting_block_hash: Vec::new(),
                    starting_block_height: 0,
                    ending_block_hash: Vec::new(),
                    ending_block_height: 0,
                    minimum_recent_transactions: 0,
                    target_transaction_count: 50,
                })
                .await
                .expect("get_transactions")
                .into_inner();
            let mut count = 0u64;
            while let Some(item) = st.next().await {
                let m = item.expect("get_transactions item");
                count += m.unmined_transactions.len() as u64;
                if let Some(mined) = m.mined_transactions {
                    count += mined.transactions.len() as u64;
                }
            }
            count
        },
    );

    // Secret-path signing workload (ADR-0014 <= 1.15x Go).
    let addr0_sig1 = addr0.clone();
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.signmessage",
        addr,
        &client_tls,
        1,
        med_n,
        move |mut cli| {
            let a = addr0_sig1.clone();
            async move {
                let r = cli
                    .sign_message(pb::SignMessageRequest {
                        address: a,
                        message: "bench-payload".to_string(),
                        passphrase: Vec::new(),
                    })
                    .await
                    .expect("sign_message")
                    .into_inner();
                r.signature.len() as u64
            }
        },
    );
    let addr0_sig8 = addr0;
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.signmessage",
        addr,
        &client_tls,
        8,
        med_n,
        move |mut cli| {
            let a = addr0_sig8.clone();
            async move {
                let r = cli
                    .sign_message(pb::SignMessageRequest {
                        address: a,
                        message: "bench-payload".to_string(),
                        passphrase: Vec::new(),
                    })
                    .await
                    .expect("sign_message")
                    .into_inner();
                r.signature.len() as u64
            }
        },
    );

    // Write/derivation workload (run last so read workloads see fixed DB).
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c1.nextaddress",
        addr,
        &client_tls,
        1,
        med_n,
        |mut cli| async move {
            let r = cli
                .next_address(pb::NextAddressRequest {
                    account: 0,
                    kind: pb::next_address_request::Kind::Bip0044External as i32,
                    gap_policy: pb::next_address_request::GapPolicy::Ignore as i32,
                })
                .await
                .expect("next_address")
                .into_inner();
            r.address.len() as u64
        },
    );
    bench_grpc_concurrent(
        h,
        &client_rt,
        "grpc.c8.nextaddress",
        addr,
        &client_tls,
        8,
        med_n,
        |mut cli| async move {
            let r = cli
                .next_address(pb::NextAddressRequest {
                    account: 0,
                    kind: pb::next_address_request::Kind::Bip0044External as i32,
                    gap_policy: pb::next_address_request::GapPolicy::Ignore as i32,
                })
                .await
                .expect("next_address")
                .into_inner();
            r.address.len() as u64
        },
    );

    drop(client_rt);
    cancel.cancel();
    drop(srv);
    let _ = loader.unload_wallet();
    drop(wallet);
    drop(loader);

    rss_stop.store(true, Ordering::Relaxed);
    let _ = rss_handle.join();
    if cfg!(target_os = "linux") {
        h.meta("grpc_peak_rss_anon_kib", rss_peak.load(Ordering::Relaxed));
        h.meta("grpc_vm_hwm_kib", proc_status_kib("VmHWM:"));
    }

    let _ = std::fs::remove_dir_all(&tmp);
}
