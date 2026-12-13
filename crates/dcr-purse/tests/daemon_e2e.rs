// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! End-to-end integration tests for the compiled `dcr-purse` daemon binary:
//! CLI metadata/help/subsystems, OQ4/OQ5/OQ7 behaviors, scripted creation
//! wizards, TLS JSON-RPC + `backupwallet` + `stop`, and OS pipe IPC + mTLS
//! `--issueclientcert` roundtrip.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use purse_hdkeychain::ExtendedKey;
#[cfg(unix)]
use purse_ipc::PipeMessage;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::Value;
use tempfile::TempDir;

/// Verifies that the peer presents the exact pinned self-signed `rpc.cert`
/// (whose `isCA: true` matches dcrwallet/dcrd's `certgen`, which standard
/// webpki rejects as `CaUsedAsEndEntity`).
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

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_dcr-purse")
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

fn tls_jsonrpc_post(
    addr: &str,
    ca_pem: &[u8],
    client_cert_key: Option<(&[u8], &[u8])>,
    basic_auth: Option<(&str, &str)>,
    body: &str,
) -> (u16, Value) {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(ca_pem)
        .collect::<Result<Vec<_>, _>>()
        .expect("parse server cert");
    assert!(!certs.is_empty(), "expected at least one server cert");

    let provider = Arc::new(dcroxide_tlscrypto::default_provider());
    let verifier = Arc::new(PinnedSelfSignedVerifier {
        expected_der: certs[0].as_ref().to_vec(),
        algs: provider.signature_verification_algorithms,
    });
    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .expect("tls versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier);

    let tls_cfg = if let Some((cert_pem, key_pem)) = client_cert_key {
        let cli_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("parse client certs");
        let cli_key = PrivateKeyDer::from_pem_slice(key_pem).expect("parse client key");
        Arc::new(
            builder
                .with_client_auth_cert(cli_certs, cli_key)
                .expect("client auth cert"),
        )
    } else {
        Arc::new(builder.with_no_client_auth())
    };
    let server_name = ServerName::try_from("127.0.0.1".to_string()).expect("server name");
    let conn = rustls::ClientConnection::new(tls_cfg, server_name).expect("tls conn");
    let tcp = TcpStream::connect(addr).expect("tcp connect");
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut stream = rustls::StreamOwned::new(conn, tcp);

    let mut req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some((u, p)) = basic_auth {
        let auth = base64_encode(format!("{u}:{p}").as_bytes());
        req.push_str(&format!("Authorization: Basic {auth}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    stream.write_all(req.as_bytes()).expect("write request");
    stream.flush().expect("flush");

    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp);
    let resp_str = String::from_utf8_lossy(&resp);
    let (head, body_part) = resp_str
        .split_once("\r\n\r\n")
        .expect("HTTP response header/body split");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("HTTP status code");
    let json: Value = serde_json::from_str(body_part).unwrap_or_else(|e| {
        panic!("invalid JSON body ({e}): {body_part:?}");
    });
    (status, json)
}

fn wait_for_file(path: &Path, timeout: Duration) -> Vec<u8> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(bytes) = fs::read(path)
            && !bytes.is_empty()
        {
            return bytes;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {}", path.display());
}

fn wait_for_tcp(addr: &str, timeout: Duration) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for TCP listener at {addr}");
}

fn free_loopback_port() -> u16 {
    let lis = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    lis.local_addr().unwrap().port()
}

#[test]
fn cli_version_help_and_debuglevel_show() {
    let tmp = TempDir::new().unwrap();

    let v = Command::new(bin_path()).arg("-V").output().unwrap();
    assert!(v.status.success());
    let v_out = String::from_utf8(v.stdout).unwrap();
    assert!(v_out.starts_with("dcr-purse version 0.1.0"), "{v_out}");
    assert!(v_out.contains("(Rust version "), "{v_out}");

    let h = Command::new(bin_path()).arg("--help").output().unwrap();
    assert!(h.status.success());
    let h_out = String::from_utf8(h.stdout).unwrap();
    assert!(h_out.contains("Application Options:"), "{h_out}");
    assert!(h_out.contains("Help Options:"), "{h_out}");

    let d = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--nofilelogging")
        .arg("--debuglevel=show")
        .output()
        .unwrap();
    assert!(d.status.success());
    let d_out = String::from_utf8(d.stdout).unwrap();
    assert!(d_out.starts_with("Supported subsystems ["), "{d_out}");
    assert!(d_out.contains("DCRW") && d_out.contains("WLLT"), "{d_out}");
}

#[test]
fn createtemp_misuse_and_phase_deferred_flags_exit_1() {
    let tmp = TempDir::new().unwrap();

    // OQ5 (a): --createtemp without --simnet exits 1 (not 0).
    let out = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--nofilelogging")
        .arg("--createtemp")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    // Phase 11 P4: --enableticketbuyer + --mixing requires --ticketbuyer.votingaccount.
    {
        let out = Command::new(bin_path())
            .arg(format!("--appdata={}", tmp.path().display()))
            .arg("--simnet")
            .arg("--createtemp")
            .arg("--offline")
            .arg("--nofilelogging")
            .arg("--nogrpc")
            .arg("--username=u")
            .arg("--password=p")
            .arg(format!("--rpclisten=127.0.0.1:{}", free_loopback_port()))
            .arg("--enableticketbuyer")
            .arg("--mixing")
            .arg("--mixedaccount=default/0")
            .arg("--changeaccount=default")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(1),
            "mixed ticketbuyer without votingaccount must exit 1"
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("cannot run mixed ticketbuyer without --votingaccount"),
            "expected missing votingaccount message, got: {combined}"
        );
    }

    // Phase 11 P4 + ADR-0010: --mixing starts cleanly, warns on --csppsolver,
    // and serves live mixaccount / getcoinjoinsbyacct over JSON-RPC.
    {
        let mix_tmp = TempDir::new().unwrap();
        let port = free_loopback_port();
        let listen_addr = format!("127.0.0.1:{port}");
        let child = Command::new(bin_path())
            .arg(format!("--appdata={}", mix_tmp.path().display()))
            .arg("--simnet")
            .arg("--createtemp")
            .arg("--offline")
            .arg("--nofilelogging")
            .arg("--nogrpc")
            .arg(format!("--rpclisten={listen_addr}"))
            .arg("--username=mixuser")
            .arg("--password=mixpass")
            .arg("--mixing")
            .arg("--mixedaccount=default/0")
            .arg("--changeaccount=default")
            .arg("--csppsolver=/custom/csppsolver")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mixing dcr-purse");

        let cert_path = mix_tmp.path().join("rpc.cert");
        let ca_pem = wait_for_file(&cert_path, Duration::from_secs(10));
        wait_for_tcp(&listen_addr, Duration::from_secs(10));

        let (status, resp) = tls_jsonrpc_post(
            &listen_addr,
            &ca_pem,
            None,
            Some(("mixuser", "mixpass")),
            r#"{"jsonrpc":"1.0","id":1,"method":"mixaccount","params":[]}"#,
        );
        assert_eq!(status, 200);
        assert!(resp["error"].is_null(), "mixaccount error: {resp}");
        assert!(resp["result"].is_null(), "mixaccount result: {resp}");

        let (status, resp) = tls_jsonrpc_post(
            &listen_addr,
            &ca_pem,
            None,
            Some(("mixuser", "mixpass")),
            r#"{"jsonrpc":"1.0","id":2,"method":"getcoinjoinsbyacct","params":[]}"#,
        );
        assert_eq!(status, 200);
        assert!(resp["error"].is_null(), "getcoinjoinsbyacct error: {resp}");
        assert_eq!(resp["result"].as_object().unwrap().len(), 0);

        let (status, _) = tls_jsonrpc_post(
            &listen_addr,
            &ca_pem,
            None,
            Some(("mixuser", "mixpass")),
            r#"{"jsonrpc":"1.0","id":3,"method":"stop","params":[]}"#,
        );
        assert_eq!(status, 200);

        let out = child.wait_with_output().expect("wait mixing daemon");
        assert_eq!(out.status.code(), Some(0));
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains("--csppsolver is ignored: mixing roots are solved in process"),
            "expected ADR-0010 csppsolver warning, got: {combined}"
        );
    }
}

#[test]
fn createtemp_offline_daemon_tls_jsonrpc_backup_and_stop() {
    let tmp = TempDir::new().unwrap();
    let port = free_loopback_port();
    let listen_addr = format!("127.0.0.1:{port}");

    let child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--createtemp")
        .arg("--offline")
        .arg("--nogrpc")
        .arg(format!("--rpclisten={listen_addr}"))
        .arg("--username=testuser")
        .arg("--password=testpass")
        .arg("--profile=127.0.0.1:0") // OQ4 (a): warn & continue
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse");

    let cert_path = tmp.path().join("rpc.cert");
    let ca_pem = wait_for_file(&cert_path, Duration::from_secs(10));
    wait_for_tcp(&listen_addr, Duration::from_secs(10));

    // 1. version RPC (ADR-0005 keys).
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":1,"method":"version","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");
    assert!(resp["result"]["dcr-purse"].is_object(), "{resp}");
    assert!(resp["result"]["dcrwallet"].is_object(), "{resp}");
    assert_eq!(resp["result"]["dcrwalletjsonrpcapi"]["major"], 11);

    // 2. walletinfo RPC under --offline matches Go's exact `invalid network backend`
    //    error (OfflineNetworkBackend is neither RPCClient nor SPV), while local
    //    wallet queries like getbestblock and listaccounts succeed.
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":2,"method":"walletinfo","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(resp["error"]["code"], -1, "{resp}");
    assert_eq!(
        resp["error"]["message"], "invalid network backend",
        "{resp}"
    );

    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":20,"method":"listaccounts","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");
    assert_eq!(resp["result"]["default"], 0.0, "{resp}");

    // 3. debuglevel RPC.
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":3,"method":"debuglevel","params":["WLLT=debug"]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");

    // 4. ADR-0018 backupwallet RPC writes into <appdata>/simnet/backups/.
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":4,"method":"backupwallet","params":["snap1.redb"]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");
    assert!(
        tmp.path()
            .join("simnet")
            .join("backups")
            .join("snap1.redb")
            .is_file()
    );

    // 5. stop RPC initiates graceful teardown (exit 0).
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":5,"method":"stop","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");

    let out = child.wait_with_output().expect("wait child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("HTTP pprof profiling (--profile) is not built into dcr-purse"),
        "expected OQ4 profiling warning:\n{stdout}"
    );
    assert!(stdout.contains("Stopping JSON-RPC server..."), "{stdout}");
    assert!(stdout.contains("Closed wallet"), "{stdout}");

    // Verify log file was created under logs/simnet/dcr-purse.log.
    assert!(
        tmp.path()
            .join("logs")
            .join("simnet")
            .join("dcr-purse.log")
            .is_file()
    );
}

#[test]
fn scripted_create_and_createwatchingonly_cli() {
    // 1. --create EOF fails cleanly with exit 1 (OQ5 (a)).
    let tmp_eof = TempDir::new().unwrap();
    let mut c = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp_eof.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(c.stdin.take());
    let out = c.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));

    // 2. --create with existing hex seed creates wallet.redb and exits 0.
    let tmp_create = TempDir::new().unwrap();
    let seed_hex = "ab".repeat(32);
    let mut c = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp_create.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = c.stdin.take().unwrap();
        writeln!(stdin, "privpw").unwrap();
        writeln!(stdin, "privpw").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "yes").unwrap();
        writeln!(stdin, "{seed_hex}").unwrap();
        writeln!(stdin, "no").unwrap();
        writeln!(stdin, "no").unwrap();
    }
    let out = c.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        tmp_create
            .path()
            .join("simnet")
            .join("wallet.redb")
            .is_file()
    );

    // 3. --createwatchingonly creates watch-only wallet.redb and exits 0.
    let tmp_wo = TempDir::new().unwrap();
    let master = ExtendedKey::new_master(&[0x44u8; 32], &simnet_params()).unwrap();
    let xpub = master.neuter().string();
    let mut c = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp_wo.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--createwatchingonly")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = c.stdin.take().unwrap();
        writeln!(stdin, "{}", xpub.as_str()).unwrap();
        writeln!(stdin, "no").unwrap();
    }
    let out = c.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(tmp_wo.path().join("simnet").join("wallet.redb").is_file());
}

#[cfg(unix)]
#[test]
fn pipe_ipc_issueclientcert_mtls_and_piperx_shutdown() {
    let tmp = TempDir::new().unwrap();

    // Inherit stdin (fd 0) as --piperx and stdout (fd 1) as --pipetx, with
    // --debuglevel=off so stdout carries exclusively v1 pipe frames.
    let mut child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--debuglevel=off")
        .arg("--noinitialload")
        .arg("--nogrpc")
        .arg("--rpclisten=127.0.0.1:0")
        .arg("--jsonrpcauthtype=clientcert")
        .arg("--issueclientcert")
        .arg("--rpclistenerevents")
        .arg("--onetimetlskey")
        .arg("--piperx=0")
        .arg("--pipetx=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse");

    let mut child_stdout = child.stdout.take().unwrap();
    let child_stdin = child.stdin.take().unwrap();

    // 1. First frame MUST be issuedclientcertificate (key || cert || ca).
    let msg1 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg1")
        .expect("expected issuedclientcertificate");
    let cert_payload = match msg1 {
        PipeMessage::IssuedClientCertificate(bytes) => bytes,
        other => panic!("expected IssuedClientCertificate first, got {other:?}"),
    };
    let payload_str = String::from_utf8(cert_payload).expect("utf-8 PEM bundle");
    let (client_key_pem, rest) = split_first_pem(&payload_str);
    let (client_cert_pem, ca_cert_pem) = split_first_pem(rest);
    assert!(client_key_pem.contains("BEGIN PRIVATE KEY"));
    assert!(client_cert_pem.contains("BEGIN CERTIFICATE"));
    assert!(ca_cert_pem.contains("BEGIN CERTIFICATE"));

    // 2. Second frame MUST be jsonrpclistener with ephemeral 127.0.0.1:<port>.
    let msg2 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg2")
        .expect("expected jsonrpclistener");
    let listen_addr = match msg2 {
        PipeMessage::JsonRpcListener(addr) => addr,
        other => panic!("expected JsonRpcListener second, got {other:?}"),
    };

    // --onetimetlskey wrote rpc.cert but NOT rpc.key.
    let server_cert_pem = fs::read(tmp.path().join("rpc.cert")).expect("rpc.cert written");
    assert!(!tmp.path().join("rpc.key").exists());

    // 3. Call `version` over mTLS using the issued client cert/key and server cert!
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &server_cert_pem,
        Some((client_cert_pem.as_bytes(), client_key_pem.as_bytes())),
        None,
        r#"{"jsonrpc":"1.0","id":1,"method":"version","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");
    assert!(resp["result"]["dcr-purse"].is_object(), "{resp}");

    // 4. Closing --piperx (stdin) triggers graceful shutdown with exit 0.
    drop(child_stdin);
    let status = child.wait().expect("wait child");
    assert!(
        status.success(),
        "expected clean exit 0 on --piperx EOF, got {status:?}"
    );
}

#[test]
fn enablevoting_and_enableticketbuyer_start_and_stop_cleanly() {
    let tmp = TempDir::new().unwrap();
    let port = free_loopback_port();
    let listen_addr = format!("127.0.0.1:{port}");

    let child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--createtemp")
        .arg("--offline")
        .arg("--enablevoting")
        .arg("--enableticketbuyer")
        .arg("--ticketbuyer.limit=1")
        .arg("--nogrpc")
        .arg(format!("--rpclisten={listen_addr}"))
        .arg("--username=testuser")
        .arg("--password=testpass")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse");

    let cert_path = tmp.path().join("rpc.cert");
    let ca_pem = wait_for_file(&cert_path, Duration::from_secs(10));
    wait_for_tcp(&listen_addr, Duration::from_secs(10));

    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":1,"method":"getvotechoices","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");
    assert!(resp["result"]["choices"].is_array(), "{resp}");

    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":2,"method":"stop","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");

    let output = child.wait_with_output().expect("wait child");
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}; stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("Starting auto transaction creator"),
        "expected ticketbuyer startup log, got: {combined}"
    );
}

#[test]
fn spv_daemon_syncs_fake_peer_and_serves_jsonrpc() {
    use dcroxide_chaincfg::simnet_params;
    use dcroxide_chainhash::Hash;
    use dcroxide_gcs::{FilterV2, blockcf2};
    use dcroxide_standalone::{calc_combined_tx_tree_merkle_root, compact_to_big, hash_to_big};
    use dcroxide_wire::{
        BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, Message, MsgBlock, MsgCFilterV2, MsgCFiltersV2,
        MsgHeaders, MsgInitState, MsgTx, MsgVersion, NetAddress, OutPoint, ServiceFlag,
        TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType, read_message, read_message_header,
        write_message,
    };
    use std::collections::HashMap;
    use std::io;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    let params = simnet_params();
    let net = params.net;

    // Mine 6 valid PoW simnet blocks with empty cfilters and valid commitments.
    let mut blocks: Vec<(BlockHeader, Hash, MsgBlock, FilterV2)> = Vec::new();
    let mut prev = params.genesis_block.header;
    for h in 1..=6u32 {
        let cb = MsgTx {
            ser_type: TxSerializeType::Full,
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash::ZERO,
                    index: u32::MAX,
                    tree: TX_TREE_REGULAR,
                },
                sequence: u32::MAX,
                value_in: 1_000_000_000,
                block_height: 0,
                block_index: u32::MAX,
                signature_script: h.to_le_bytes().to_vec(),
            }],
            tx_out: vec![TxOut {
                value: 1_000_000_000,
                version: 0,
                pk_script: vec![0x6a, 0x04, 1, 2, 3, h as u8],
            }],
            lock_time: 0,
            expiry: 0,
        };
        let txs = vec![cb];
        let merkle_root = calc_combined_tx_tree_merkle_root(&txs, &[]);
        let filter =
            FilterV2::new(blockcf2::B, blockcf2::M, blockcf2::key(&merkle_root), &[]).unwrap();
        let mut hdr = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
            .unwrap()
            .0;
        hdr.version = 10;
        hdr.vote_bits = 1;
        hdr.prev_block = prev.block_hash();
        hdr.merkle_root = merkle_root;
        hdr.stake_root = filter.hash();
        hdr.height = h;
        hdr.timestamp = prev.timestamp + 10;
        hdr.bits = params.pow_limit_bits;
        hdr.sbits = params.minimum_stake_diff;
        hdr.stake_version = 10;
        hdr.size = 256;
        let target = compact_to_big(hdr.bits);
        let mut nonce = 0u32;
        loop {
            hdr.nonce = nonce;
            let hash = hdr.block_hash();
            if hash_to_big(&hash) <= target {
                let blk = MsgBlock {
                    header: hdr,
                    transactions: txs,
                    stransactions: Vec::new(),
                };
                blocks.push((hdr, hash, blk, filter));
                prev = hdr;
                break;
            }
            nonce = nonce.wrapping_add(1);
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake spv peer");
    let peer_addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let saw_disable_relay = Arc::new(AtomicBool::new(false));
    let saw_relay_bg = Arc::clone(&saw_disable_relay);
    let blocks_srv = blocks.clone();

    let peer_thread = thread::spawn(move || {
        let mut by_hash = HashMap::new();
        for (_, h, _, f) in &blocks_srv {
            by_hash.insert(*h, f.bytes().to_vec());
        }
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut s, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_millis(20)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));

            let write_m = |s: &mut TcpStream, m: &Message| -> bool {
                write_message(m, 11, net)
                    .ok()
                    .and_then(|b| s.write_all(&b).and_then(|()| s.flush()).ok())
                    .is_some()
            };

            let read_m = |s: &mut TcpStream| -> Option<Result<Message, ()>> {
                let mut hdr = [0u8; 24];
                match s.read_exact(&mut hdr) {
                    Ok(()) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        return None;
                    }
                    Err(_) => return Some(Err(())),
                }
                let Ok(ph) = read_message_header(&hdr, 11, net) else {
                    return Some(Err(()));
                };
                let mut full = vec![0u8; 24 + ph.payload_len as usize];
                full[..24].copy_from_slice(&hdr);
                if s.read_exact(&mut full[24..]).is_err() {
                    return Some(Err(()));
                }
                match read_message(&full, 11, net) {
                    Ok((m, _)) => Some(Ok(m)),
                    Err(_) => Some(Err(())),
                }
            };

            let mut handshaked = false;
            while !stop_bg.load(Ordering::Acquire) {
                let Some(res) = read_m(&mut s) else {
                    continue;
                };
                let Ok(msg) = res else {
                    break;
                };
                if !handshaked {
                    if let Message::Version(v) = msg {
                        if v.disable_relay_tx {
                            saw_relay_bg.store(true, Ordering::SeqCst);
                        }
                        let reply = Message::Version(MsgVersion {
                            protocol_version: 11,
                            services: ServiceFlag::NODE_NETWORK,
                            timestamp: 1_760_000_000,
                            addr_you: NetAddress::default(),
                            addr_me: NetAddress::default(),
                            nonce: 77,
                            user_agent: "/dcrd:2.1.7/".to_string(),
                            last_block: 6,
                            disable_relay_tx: false,
                        });
                        if !write_m(&mut s, &reply) || !write_m(&mut s, &Message::VerAck) {
                            break;
                        }
                        handshaked = true;
                    }
                    continue;
                }
                match msg {
                    Message::GetHeaders(gh) => {
                        let mut start = 0usize;
                        for loc in &gh.0.block_locator_hashes {
                            if *loc == params.genesis_hash {
                                start = 0;
                                break;
                            }
                            if let Some(pos) = blocks_srv.iter().position(|(_, h, _, _)| h == loc) {
                                start = pos + 1;
                                break;
                            }
                        }
                        let hdrs: Vec<BlockHeader> =
                            blocks_srv[start..].iter().map(|(h, _, _, _)| *h).collect();
                        if !write_m(&mut s, &Message::Headers(MsgHeaders { headers: hdrs })) {
                            break;
                        }
                    }
                    Message::GetCFsV2(req) => {
                        if let (Some(si), Some(ei)) = (
                            blocks_srv
                                .iter()
                                .position(|(_, h, _, _)| *h == req.start_hash),
                            blocks_srv
                                .iter()
                                .position(|(_, h, _, _)| *h == req.end_hash),
                        ) {
                            let cfilters = blocks_srv[si..=ei]
                                .iter()
                                .map(|(_, h, _, f)| MsgCFilterV2 {
                                    block_hash: *h,
                                    data: f.bytes().to_vec(),
                                    proof_index: 0,
                                    proof_hashes: Vec::new(),
                                })
                                .collect();
                            if !write_m(&mut s, &Message::CFiltersV2(MsgCFiltersV2 { cfilters })) {
                                break;
                            }
                        }
                    }
                    Message::GetCFilterV2(req) => {
                        if let Some(data) = by_hash.get(&req.block_hash) {
                            let cf = MsgCFilterV2 {
                                block_hash: req.block_hash,
                                data: data.clone(),
                                proof_index: 0,
                                proof_hashes: Vec::new(),
                            };
                            if !write_m(&mut s, &Message::CFilterV2(cf)) {
                                break;
                            }
                        }
                    }
                    Message::GetInitState(_) => {
                        let st = MsgInitState {
                            block_hashes: Vec::new(),
                            vote_hashes: Vec::new(),
                            tspend_hashes: Vec::new(),
                        };
                        if !write_m(&mut s, &Message::InitState(st)) {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let listen_addr = format!("127.0.0.1:{}", free_loopback_port());

    let child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--createtemp")
        .arg("--spv")
        .arg(format!("--spvconnect={peer_addr}"))
        .arg("--spvdisablerelaytx")
        .arg("--nogrpc")
        .arg(format!("--rpclisten={listen_addr}"))
        .arg("--username=testuser")
        .arg("--password=testpass")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse --spv");

    let cert_path = tmp.path().join("rpc.cert");
    let ca_pem = wait_for_file(&cert_path, Duration::from_secs(10));
    wait_for_tcp(&listen_addr, Duration::from_secs(10));

    // Poll syncstatus until synced at height 6.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut synced_ok = false;
    while Instant::now() < deadline {
        let (status, resp) = tls_jsonrpc_post(
            &listen_addr,
            &ca_pem,
            None,
            Some(("testuser", "testpass")),
            r#"{"jsonrpc":"1.0","id":1,"method":"syncstatus","params":[]}"#,
        );
        if status == 200 && resp["result"]["synced"] == serde_json::json!(true) {
            synced_ok = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(synced_ok, "dcr-purse --spv did not reach synced status");
    assert!(
        saw_disable_relay.load(Ordering::SeqCst),
        "--spvdisablerelaytx was not sent in version message"
    );

    // walletinfo: spv == true, daemonconnected == true
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":2,"method":"walletinfo","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(resp["result"]["spv"], serde_json::json!(true), "{resp}");
    assert_eq!(
        resp["result"]["daemonconnected"],
        serde_json::json!(true),
        "{resp}"
    );

    // getpeerinfo: 1 peer with version == 11, services == "00000001", subver == "/dcrd:2.1.7/"
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":3,"method":"getpeerinfo","params":[]}"#,
    );
    assert_eq!(status, 200);
    let peers = resp["result"].as_array().expect("getpeerinfo array");
    assert_eq!(peers.len(), 1, "{resp}");
    assert_eq!(peers[0]["version"], serde_json::json!(11), "{resp}");
    assert_eq!(
        peers[0]["services"],
        serde_json::json!("00000001"),
        "{resp}"
    );
    assert_eq!(
        peers[0]["subver"],
        serde_json::json!("/dcrd:2.1.7/"),
        "{resp}"
    );
    assert_eq!(peers[0]["startingheight"], serde_json::json!(6), "{resp}");

    // getinfo: protocolversion == 11, blocks == 6
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":4,"method":"getinfo","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(
        resp["result"]["protocolversion"],
        serde_json::json!(11),
        "{resp}"
    );
    assert_eq!(resp["result"]["blocks"], serde_json::json!(6), "{resp}");

    // Clean stop via JSON-RPC.
    let (status, resp) = tls_jsonrpc_post(
        &listen_addr,
        &ca_pem,
        None,
        Some(("testuser", "testpass")),
        r#"{"jsonrpc":"1.0","id":5,"method":"stop","params":[]}"#,
    );
    assert_eq!(status, 200);
    assert!(resp["error"].is_null(), "{resp}");

    let output = child.wait_with_output().expect("wait child");
    stop.store(true, Ordering::Release);
    let _ = peer_thread.join();
    assert!(
        output.status.success(),
        "expected exit 0, got {:?}; stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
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

#[cfg(unix)]
#[test]
fn pipe_ipc_grpc_only_decrediton_flow_and_shutdown() {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use http::{Request, Response, Uri};
    use hyper::body::Incoming;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use purse_walletrpc as pb;
    use rustls::pki_types::ServerName;
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;
    use tonic::Code;
    use tonic::body::Body as TonicBody;
    use tower_service::Service;

    #[derive(Clone)]
    struct TestGrpcChan {
        sender: hyper::client::conn::http2::SendRequest<TonicBody>,
        authority: String,
    }

    impl Service<Request<TonicBody>> for TestGrpcChan {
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

    let tmp = TempDir::new().unwrap();

    // Launch `dcr-purse` with Decrediton's exact gRPC-only flags.
    let mut child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--debuglevel=off")
        .arg("--noinitialload")
        .arg("--nolegacyrpc")
        .arg("--tlscurve=P-256")
        .arg("--onetimetlskey")
        .arg("--grpclisten=127.0.0.1:0")
        .arg("--issueclientcert")
        .arg("--rpclistenerevents")
        .arg("--piperx=0")
        .arg("--pipetx=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse");

    let mut child_stdout = child.stdout.take().unwrap();
    let child_stdin = child.stdin.take().unwrap();

    // 1. Frame 1: issuedclientcertificate (key || cert || ca).
    let msg1 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg1")
        .expect("expected issuedclientcertificate");
    let cert_payload = match msg1 {
        PipeMessage::IssuedClientCertificate(bytes) => bytes,
        other => panic!("expected IssuedClientCertificate, got {other:?}"),
    };
    let payload_str = String::from_utf8(cert_payload).expect("utf8 bundle");
    let (client_key_pem, rest) = split_first_pem(&payload_str);
    let (client_cert_pem, _ca_cert_pem) = split_first_pem(rest);

    // 2. Frame 2: grpclistener with ephemeral 127.0.0.1:<port>.
    let msg2 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg2")
        .expect("expected grpclistener");
    let grpc_addr = match msg2 {
        PipeMessage::GrpcListener(addr) => addr,
        other => panic!("expected GrpcListener, got {other:?}"),
    };

    let server_cert_pem = fs::read(tmp.path().join("rpc.cert")).expect("rpc.cert");
    assert!(!tmp.path().join("rpc.key").exists());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async {
        let srv_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(&server_cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .expect("parse server cert");
        let cli_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(client_cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .expect("parse client cert");
        let cli_key =
            PrivateKeyDer::from_pem_slice(client_key_pem.as_bytes()).expect("parse client key");

        let provider = Arc::new(dcroxide_tlscrypto::default_provider());
        let verifier = Arc::new(PinnedSelfSignedVerifier {
            expected_der: srv_certs[0].as_ref().to_vec(),
            algs: provider.signature_verification_algorithms,
        });
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(cli_certs, cli_key)
            .expect("client auth");
        cfg.alpn_protocols = vec![b"h2".to_vec()];

        let tcp = TcpStream::connect(&grpc_addr).await.expect("tcp connect");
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
        let ch = TestGrpcChan {
            sender,
            authority: grpc_addr.clone(),
        };

        let mut ver = pb::version_service_client::VersionServiceClient::new(ch.clone());
        let mut ldr = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
        let mut seed_svc = pb::seed_service_client::SeedServiceClient::new(ch.clone());
        let mut wsvc = pb::wallet_service_client::WalletServiceClient::new(ch.clone());

        // Version 10.0.0.
        let v = ver
            .version(pb::VersionRequest {})
            .await
            .expect("version")
            .into_inner();
        assert_eq!(v.version_string, "10.0.0");
        assert_eq!((v.major, v.minor, v.patch), (10, 0, 0));

        // Wallet does not exist; OpenWallet emits "missing database file"; WalletService not ready.
        assert!(
            !ldr.wallet_exists(pb::WalletExistsRequest {})
                .await
                .unwrap()
                .into_inner()
                .exists
        );
        let open_err = ldr
            .open_wallet(pb::OpenWalletRequest {
                public_passphrase: Vec::new(),
            })
            .await
            .expect_err("open missing");
        assert_eq!(open_err.code(), Code::NotFound);
        assert!(open_err.message().contains("missing database file"));

        let pre = wsvc.ping(pb::PingRequest {}).await.expect_err("not ready");
        assert_eq!(pre.code(), Code::FailedPrecondition);

        // Generate seed & CreateWallet.
        let generated = seed_svc
            .generate_random_seed(pb::GenerateRandomSeedRequest { seed_length: 0 })
            .await
            .unwrap()
            .into_inner();
        ldr.create_wallet(pb::CreateWalletRequest {
            public_passphrase: Vec::new(),
            private_passphrase: b"decrediton-pass".to_vec(),
            seed: generated.seed_bytes,
            set_birth_time: false,
            birth_time: 0,
            set_birth_height: false,
            birth_height: 0,
        })
        .await
        .expect("create wallet");

        // ADR-0005 / ADR-0013 boundary: wallet.redb exists, wallet.db MUST NOT exist.
        assert!(tmp.path().join("simnet").join("wallet.redb").is_file());
        assert!(!tmp.path().join("simnet").join("wallet.db").exists());

        // WalletService is ready and functional.
        wsvc.ping(pb::PingRequest {}).await.expect("ping ready");
        let accts = wsvc
            .accounts(pb::AccountsRequest {})
            .await
            .unwrap()
            .into_inner();
        assert!(accts.accounts.iter().any(|a| a.account_name == "default"));

        // CloseWallet revokes readiness; OpenWallet rebinds it cleanly (OQ3 (a)).
        ldr.close_wallet(pb::CloseWalletRequest {})
            .await
            .expect("close");
        let after_close = wsvc.ping(pb::PingRequest {}).await.expect_err("revoked");
        assert_eq!(after_close.code(), Code::FailedPrecondition);

        let reopened = ldr
            .open_wallet(pb::OpenWalletRequest {
                public_passphrase: Vec::new(),
            })
            .await
            .expect("reopen")
            .into_inner();
        assert!(!reopened.watching_only);
        wsvc.ping(pb::PingRequest {})
            .await
            .expect("ping after reopen");
    });

    // Closing --piperx triggers graceful shutdown with exit 0.
    drop(child_stdin);
    let status = child.wait().expect("wait child");
    assert!(status.success(), "expected clean exit 0, got {status:?}");
}

#[cfg(unix)]
#[test]
fn proxy_dialer_persists_across_close_and_reopen_wallet() {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use dcroxide_chaincfg::simnet_params;
    use dcroxide_chainhash::Hash;
    use dcroxide_txscript::{OP_DATA_30, OP_RETURN, OP_SSTX, OP_SSTXCHANGE};
    use dcroxide_wire::{MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut};
    use http::{Request, Response};
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use purse_ctx::Ctx;
    use purse_ipc::PipeMessage;
    use purse_loader::Loader;
    use purse_snacl::Limits;
    use purse_wallet::{Config as WalletConfig, GapPolicy};
    use purse_walletrpc as pb;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;
    use tonic::body::Body as TonicBody;
    use tower_service::Service;

    #[derive(Clone)]
    struct LocalGrpcChan {
        sender: hyper::client::conn::http2::SendRequest<TonicBody>,
        authority: String,
    }

    impl Service<Request<TonicBody>> for LocalGrpcChan {
        type Response = Response<hyper::body::Incoming>;
        type Error = hyper::Error;
        type Future = std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
        >;

        fn poll_ready(
            &mut self,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            self.sender.poll_ready(cx)
        }

        fn call(&mut self, mut req: Request<TonicBody>) -> Self::Future {
            let path = req
                .uri()
                .path_and_query()
                .map_or("/", http::uri::PathAndQuery::as_str);
            let uri = format!("https://{}{}", self.authority, path)
                .parse::<http::Uri>()
                .expect("grpc uri");
            *req.uri_mut() = uri;
            let mut sender = self.sender.clone();
            Box::pin(async move { sender.send_request(req).await })
        }
    }

    // 1. Pre-create a simnet wallet with one unprocessed SSTx ticket so
    //    ProcessUnmanagedTickets immediately attempts a VSP HTTP connection.
    let tmp = tempfile::tempdir().expect("tempdir");
    let net_dir = tmp.path().join("simnet");
    let params = simnet_params();
    let wcfg = WalletConfig {
        gap_limit: 20,
        ..WalletConfig::default()
    };
    let loader = Loader::new(params, net_dir, wcfg).with_limits(Limits::DEFAULT);
    let w = loader
        .create_new_wallet(b"public", b"priv", Some(&[0x33u8; 32]))
        .expect("create wallet");
    let ctx = Ctx::background();
    let vote_addr = w
        .new_external_address(&ctx, 0, GapPolicy::Ignore)
        .expect("vote addr");
    let (script_ver, p2pkh) = vote_addr.payment_script();
    let genesis_hash = w.chain_params().genesis_hash;
    let parent_tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x66; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 300_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 250_000_000,
            version: script_ver,
            pk_script: p2pkh.clone(),
        }],
        ..MsgTx::default()
    };
    let parent_hash = parent_tx.tx_hash();
    w.add_transaction_in_block(&ctx, &parent_tx, Some(&genesis_hash))
        .expect("add parent tx");

    let mut sstx_script = vec![OP_SSTX];
    sstx_script.extend_from_slice(&p2pkh);
    let mut commit_script = vec![OP_RETURN, OP_DATA_30];
    commit_script.extend_from_slice(&p2pkh[3..23]);
    commit_script.extend_from_slice(&200_000_000i64.to_le_bytes());
    commit_script.extend_from_slice(&0u16.to_le_bytes());
    let mut change_script = vec![OP_SSTXCHANGE];
    change_script.extend_from_slice(&p2pkh);
    let ticket_tx = MsgTx {
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: parent_hash,
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: u32::MAX,
            value_in: 250_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        }],
        tx_out: vec![
            TxOut {
                value: 200_000_000,
                version: script_ver,
                pk_script: sstx_script,
            },
            TxOut {
                value: 0,
                version: script_ver,
                pk_script: commit_script,
            },
            TxOut {
                value: 0,
                version: script_ver,
                pk_script: change_script,
            },
        ],
        ..MsgTx::default()
    };
    w.add_transaction_in_block(&ctx, &ticket_tx, Some(&genesis_hash))
        .expect("add mined ticket");
    w.unlock(b"priv", None).expect("unlock");
    assert_eq!(
        w.unprocessed_tickets().expect("unprocessed").len(),
        1,
        "wallet must hold 1 unprocessed ticket"
    );
    drop(w);
    loader.unload_wallet().expect("unload");

    // 2. Bind a mock SOCKS5 proxy listener to verify the reopened wallet routes
    //    non-loopback VSP traffic through --proxy instead of clearnet DNS.
    let proxy_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock proxy");
    let proxy_addr = proxy_listener.local_addr().unwrap();
    proxy_listener.set_nonblocking(true).unwrap();
    let proxy_hit = Arc::new(AtomicBool::new(false));
    let proxy_hit_bg = Arc::clone(&proxy_hit);
    let stop_proxy = Arc::new(AtomicBool::new(false));
    let stop_proxy_bg = Arc::clone(&stop_proxy);
    let proxy_thread = thread::spawn(move || {
        while !stop_proxy_bg.load(Ordering::Acquire) {
            if let Ok((s, _)) = proxy_listener.accept() {
                proxy_hit_bg.store(true, Ordering::SeqCst);
                drop(s);
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    // 3. Launch dcr-purse with --noinitialload and --proxy=<proxy_addr>.
    let mut child = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--nofilelogging")
        .arg("--debuglevel=off")
        .arg("--noinitialload")
        .arg("--nolegacyrpc")
        .arg("--tlscurve=P-256")
        .arg("--onetimetlskey")
        .arg("--grpclisten=127.0.0.1:0")
        .arg("--issueclientcert")
        .arg("--rpclistenerevents")
        .arg(format!("--proxy={proxy_addr}"))
        .arg("--piperx=0")
        .arg("--pipetx=1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dcr-purse");

    let child_stdin = child.stdin.take().unwrap();
    let mut child_stdout = child.stdout.take().unwrap();

    let msg1 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg1")
        .expect("expected issuedclientcertificate");
    let cert_payload = match msg1 {
        PipeMessage::IssuedClientCertificate(bytes) => bytes,
        other => panic!("expected IssuedClientCertificate, got {other:?}"),
    };
    let payload_str = String::from_utf8(cert_payload).expect("utf8 bundle");
    let (client_key_pem, rest) = split_first_pem(&payload_str);
    let (client_cert_pem, _ca_cert_pem) = split_first_pem(rest);
    let msg2 = PipeMessage::decode(&mut child_stdout)
        .expect("decode msg2")
        .expect("expected grpclistener");
    let grpc_addr = match msg2 {
        PipeMessage::GrpcListener(addr) => addr,
        other => panic!("expected GrpcListener, got {other:?}"),
    };
    let server_cert_pem = fs::read(tmp.path().join("rpc.cert")).expect("rpc.cert");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    rt.block_on(async {
        let srv_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(&server_cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .expect("parse server cert");
        let cli_certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(client_cert_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .expect("parse client cert");
        let cli_key =
            PrivateKeyDer::from_pem_slice(client_key_pem.as_bytes()).expect("parse client key");

        let provider = Arc::new(dcroxide_tlscrypto::default_provider());
        let verifier = Arc::new(PinnedSelfSignedVerifier {
            expected_der: srv_certs[0].as_ref().to_vec(),
            algs: provider.signature_verification_algorithms,
        });
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(cli_certs, cli_key)
            .expect("client auth");
        cfg.alpn_protocols = vec![b"h2".to_vec()];

        let tcp = TcpStream::connect(&grpc_addr).await.expect("tcp connect");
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
        let ch = LocalGrpcChan {
            sender,
            authority: grpc_addr.clone(),
        };

        let mut ldr = pb::wallet_loader_service_client::WalletLoaderServiceClient::new(ch.clone());
        let mut wsvc = pb::wallet_service_client::WalletServiceClient::new(ch);

        // Open -> Close -> Reopen wallet.
        ldr.open_wallet(pb::OpenWalletRequest {
            public_passphrase: b"public".to_vec(),
        })
        .await
        .expect("first open");
        ldr.close_wallet(pb::CloseWalletRequest {})
            .await
            .expect("close");
        ldr.open_wallet(pb::OpenWalletRequest {
            public_passphrase: b"public".to_vec(),
        })
        .await
        .expect("reopen");
        wsvc.unlock_wallet(pb::UnlockWalletRequest {
            passphrase: b"priv".to_vec(),
        })
        .await
        .expect("unlock");

        // Trigger a VSP HTTP attempt on the reopened wallet for a non-loopback
        // hostname. With --proxy configured, the reopened wallet MUST dial the
        // mock SOCKS5 proxy instead of attempting clearnet DNS.
        let _ = wsvc
            .process_unmanaged_tickets(pb::ProcessUnmanagedTicketsRequest {
                vsp_host: "http://vsp-proxy-test.invalid:3000".to_string(),
                vsp_pubkey: base64_encode(&[0x42u8; 32]),
                fee_account: 0,
                change_account: 0,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    });

    drop(child_stdin);
    let status = child.wait().expect("wait child");
    assert!(status.success(), "expected clean exit 0, got {status:?}");
    stop_proxy.store(true, Ordering::Release);
    proxy_thread.join().unwrap();

    assert!(
        proxy_hit.load(Ordering::SeqCst),
        "reopened wallet dropped --proxy dialer and never contacted the configured SOCKS5 proxy!"
    );
}

#[test]
fn mixing_with_vsp_url_requires_changeaccount() {
    use dcroxide_chaincfg::simnet_params;
    #[cfg(unix)]
    use purse_ipc::PipeMessage;
    use purse_loader::Loader;
    use purse_snacl::Limits;
    use purse_wallet::Config as WalletConfig;

    let tmp = tempfile::tempdir().expect("tempdir");
    let net_dir = tmp.path().join("simnet");
    let loader =
        Loader::new(simnet_params(), net_dir, WalletConfig::default()).with_limits(Limits::DEFAULT);
    let w = loader
        .create_new_wallet(b"public", b"priv", Some(&[0x44u8; 32]))
        .expect("create wallet");
    drop(w);
    loader.unload_wallet().expect("unload");

    let vsp_pubkey = base64_encode(&[0x42u8; 32]);

    // 1. --mixing + --vsp.url without --changeaccount must fail startup with exit code 1.
    let out = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--offline")
        .arg("--nofilelogging")
        .arg("--nolegacyrpc")
        .arg("--nogrpc")
        .arg("--mixing")
        .arg("--vsp.url=https://127.0.0.1:3000")
        .arg(format!("--vsp.pubkey={vsp_pubkey}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run dcr-purse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "--mixing + --vsp.url without --changeaccount must exit 1; stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("change account") || stdout.contains("change account"),
        "expected change-account error message; stdout={stdout} stderr={stderr}"
    );

    // 2. Control: without --mixing, omitting --changeaccount falls back to
    //    purchase_acct with a warning and starts cleanly (POSIX fd 0/1 pipes).
    #[cfg(unix)]
    {
        let mut child = Command::new(bin_path())
            .arg(format!("--appdata={}", tmp.path().display()))
            .arg("--simnet")
            .arg("--offline")
            .arg("--nofilelogging")
            .arg("--debuglevel=off")
            .arg("--pass=priv")
            .arg("--nolegacyrpc")
            .arg("--grpclisten=127.0.0.1:0")
            .arg("--issueclientcert")
            .arg("--rpclistenerevents")
            .arg("--piperx=0")
            .arg("--pipetx=1")
            .arg("--vsp.url=https://127.0.0.1:3000")
            .arg(format!("--vsp.pubkey={vsp_pubkey}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn control dcr-purse");
        let child_stdin = child.stdin.take().unwrap();
        let mut child_stdout = child.stdout.take().unwrap();
        let msg1 = PipeMessage::decode(&mut child_stdout)
            .expect("decode issuedcert")
            .expect("expected issuedcert");
        assert!(matches!(msg1, PipeMessage::IssuedClientCertificate(_)));
        let msg2 = PipeMessage::decode(&mut child_stdout)
            .expect("decode grpclistener")
            .expect("expected grpclistener");
        assert!(matches!(msg2, PipeMessage::GrpcListener(_)));
        drop(child_stdin);
        let status = child.wait().expect("wait control child");
        assert!(
            status.success(),
            "control daemon without --mixing must start and exit cleanly: {status:?}"
        );
    }
}

#[test]
fn ticketbuyer_validation_fails_before_rpc_bind_and_listener_events() {
    use dcroxide_chaincfg::simnet_params;
    #[cfg(unix)]
    use purse_ipc::PipeMessage;
    use purse_loader::Loader;
    use purse_snacl::Limits;
    use purse_wallet::Config as WalletConfig;

    let tmp = tempfile::tempdir().expect("tempdir");
    let net_dir = tmp.path().join("simnet");
    let loader =
        Loader::new(simnet_params(), net_dir, WalletConfig::default()).with_limits(Limits::DEFAULT);
    let w = loader
        .create_new_wallet(b"public", b"priv", Some(&[0x57u8; 32]))
        .expect("create wallet");
    drop(w);
    loader.unload_wallet().expect("unload");

    #[cfg(unix)]
    {
        // 1. --enableticketbuyer --purchaseaccount=doesnotexist with --rpclistenerevents
        //    must exit 1 WITHOUT emitting any GrpcListener / JsonRpcListener frames.
        let out1 = Command::new(bin_path())
            .arg(format!("--appdata={}", tmp.path().display()))
            .arg("--simnet")
            .arg("--spv")
            .arg("--nofilelogging")
            .arg("--debuglevel=off")
            .arg("--pass=priv")
            .arg("--nolegacyrpc")
            .arg("--grpclisten=127.0.0.1:0")
            .arg("--issueclientcert")
            .arg("--rpclistenerevents")
            .arg("--pipetx=1")
            .arg("--enableticketbuyer")
            .arg("--purchaseaccount=doesnotexist")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run case 1");
        assert_eq!(out1.status.code(), Some(1), "case 1 must exit 1");
        let mut cur1 = std::io::Cursor::new(&out1.stdout);
        let mut frames1 = Vec::new();
        while let Some(msg) = PipeMessage::decode(&mut cur1).expect("decode pipe 1") {
            frames1.push(msg);
        }
        assert!(
            frames1.is_empty(),
            "case 1 must not bind RPC or emit --pipetx listener events before ticketbuyer validation fails; got {frames1:?}"
        );

        // 2. --enableticketbuyer --mixing without --ticketbuyer.votingaccount must
        //    likewise fail before binding RPC or emitting --pipetx events.
        let out2 = Command::new(bin_path())
            .arg(format!("--appdata={}", tmp.path().display()))
            .arg("--simnet")
            .arg("--spv")
            .arg("--nofilelogging")
            .arg("--debuglevel=off")
            .arg("--pass=priv")
            .arg("--nolegacyrpc")
            .arg("--grpclisten=127.0.0.1:0")
            .arg("--issueclientcert")
            .arg("--rpclistenerevents")
            .arg("--pipetx=1")
            .arg("--enableticketbuyer")
            .arg("--mixing")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run case 2");
        assert_eq!(out2.status.code(), Some(1), "case 2 must exit 1");
        let mut cur2 = std::io::Cursor::new(&out2.stdout);
        let mut frames2 = Vec::new();
        while let Some(msg) = PipeMessage::decode(&mut cur2).expect("decode pipe 2") {
            frames2.push(msg);
        }
        assert!(
            frames2.is_empty(),
            "case 2 must not bind RPC or emit --pipetx listener events before ticketbuyer validation fails; got {frames2:?}"
        );
    }

    // 3. Verify clean error message and "Closed wallet" log without spawning SPV sync.
    let out3 = Command::new(bin_path())
        .arg(format!("--appdata={}", tmp.path().display()))
        .arg("--simnet")
        .arg("--spv")
        .arg("--nofilelogging")
        .arg("--pass=priv")
        .arg("--nolegacyrpc")
        .arg("--grpclisten=127.0.0.1:0")
        .arg("--issueclientcert")
        .arg("--enableticketbuyer")
        .arg("--purchaseaccount=doesnotexist")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run case 3");
    assert_eq!(out3.status.code(), Some(1), "case 3 must exit 1");
    let logs3 = format!(
        "{}{}",
        String::from_utf8_lossy(&out3.stdout),
        String::from_utf8_lossy(&out3.stderr)
    );
    assert!(
        logs3.contains("purchaseaccount: account \"doesnotexist\" does not exist"),
        "expected purchaseaccount error in logs: {logs3}"
    );
    assert!(
        logs3.contains("Closed wallet"),
        "expected clean wallet close in logs: {logs3}"
    );
}
