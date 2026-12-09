// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Integration tests for `treasurykey` and `repaircfilters` (Spec 22 §4.7,
//! §5.9, §5.10.1, §5.11).

use std::fs;
use std::io::Cursor;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use dcroxide_chaincfg::{mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_crypto::blake256::Blake256;
use purse_config::CurveId;
use purse_config::tlscert::generate_server_keypair;
use purse_ctx::Ctx;
use purse_dcrutil::{SignatureType, Wif};
use purse_jsonrpc::{AuthConfig, Server, ServerConfig, StaticWalletSource, TlsConfig};
use purse_prompt::PromptIo;
use purse_snacl::{Limits, OsRandom, RandomSourceError};
use purse_store::OpenOptions;
use purse_tools::repaircfilters::run_repaircfilters_with_io;
use purse_tools::treasurykey::{run_treasurykey_cli, run_treasurykey_with_rng};
use purse_wallet::{Config as WalletConfig, Wallet};
use tempfile::tempdir;

fn s(vals: &[&str]) -> Vec<String> {
    vals.iter().map(|v| (*v).to_string()).collect()
}

#[test]
fn treasurykey_flag_parsing_usage_and_errors() {
    let expected_usage = "\
Usage of treasurykey:
  -mainnet
    \tuse mainnet parameters
  -regnet
    \tuse regnet parameters
  -simnet
    \tuse simnet parameters
  -testnet
    \tuse testnet parameters
";

    // -h prints usage to stderr and exits 0.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &s(&["-h"]), &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert_eq!(String::from_utf8(err).unwrap(), expected_usage);

    // No flags -> stdout message, stderr usage, exit 1.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &[], &mut out, &mut err);
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "One and only one flag must be selected\n"
    );
    assert_eq!(String::from_utf8(err).unwrap(), expected_usage);

    // Two flags -> exit 1.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli(
        "treasurykey",
        &s(&["-mainnet", "-testnet"]),
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "One and only one flag must be selected\n"
    );
    assert_eq!(String::from_utf8(err).unwrap(), expected_usage);

    // -mainnet=false does not count as selected -> exit 1.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &s(&["-mainnet=false"]), &mut out, &mut err);
    assert_eq!(code, 1);

    // Unknown flag -> exit 2 with exact Go flag error text.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &s(&["-bogus"]), &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(out.is_empty());
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("flag provided but not defined: -bogus\n{expected_usage}")
    );

    // Invalid boolean value -> exit 2.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &s(&["-mainnet=maybe"]), &mut out, &mut err);
    assert_eq!(code, 2);
    assert!(
        String::from_utf8(err)
            .unwrap()
            .starts_with("invalid boolean value \"maybe\" for -mainnet: parse error\n")
    );
}

#[test]
fn treasurykey_matches_go_frozen_schnorr_wif_vectors_all_four_networks() {
    // Spec 22 §4.7 & §13 item 12: README private key + Go oracle's frozen
    // Schnorr-typed (0x02) WIFs across all four networks.
    let priv_bytes: [u8; 32] = [
        0x9b, 0xcf, 0x82, 0xe4, 0xb2, 0x67, 0x58, 0x5b, 0x3f, 0x0c, 0x54, 0x63, 0x2d, 0x7e, 0x8e,
        0xef, 0x2f, 0xc1, 0x34, 0x07, 0xdf, 0xdb, 0xf7, 0xa8, 0x03, 0x98, 0x08, 0x5f, 0x58, 0x51,
        0xba, 0xa0,
    ];
    let expected_pub = "03f31aa7013b3c3e8568eb6415a895d8662b5ddceff12a62bf77c01e3e451a332f";
    let expected_priv = "9bcf82e4b267585b3f0c54632d7e8eef2fc13407dfdbf7a80398085f5851baa0";

    let cases = [
        (
            "-mainnet",
            "PmQiLXrEi1vH699K6u7VizxMzvpC14SwbALh3LammWPiBZ4nioiFr",
        ),
        (
            "--testnet",
            "PtWYbybXtRJFguywySkSbDJuNsfqK8XxUyYbJCPQK5MtM4xHbLdPn",
        ),
        (
            "-simnet=true",
            "PsUVByU1bCDqj6MrbaDgLe6Ey8dRkHc4PqTEPHCyee1cN6dvqGF6K",
        ),
        (
            "-regnet",
            "Pr9GWq1mVcqbVKhjgbY8JUXPaticsmqcrNUdDF7roDhpxZf8GCa3e",
        ),
    ];

    for (flag, expected_wif) in cases {
        // First draw is all zeros (invalid scalar 0) to verify redraw loop,
        // second draw returns the README private key.
        let mut attempt = 0usize;
        let mut rng = |buf: &mut [u8]| -> Result<(), RandomSourceError> {
            if attempt == 0 {
                buf.fill(0);
            } else {
                buf.copy_from_slice(&priv_bytes);
            }
            attempt = attempt.saturating_add(1);
            Ok(())
        };

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code =
            run_treasurykey_with_rng("treasurykey", &s(&[flag]), &mut rng, &mut out, &mut err);
        assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
        assert!(err.is_empty());
        let expected_out = format!(
            "Private key: {expected_priv}\n\
             Public  key: {expected_pub}\n\
             WIF        : {expected_wif}\n"
        );
        assert_eq!(String::from_utf8(out).unwrap(), expected_out);
        assert_eq!(attempt, 2, "zero scalar draw must be retried");
    }
}

#[test]
fn treasurykey_os_random_roundtrips_schnorr_wif() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_treasurykey_cli("treasurykey", &s(&["-mainnet"]), &mut out, &mut err);
    assert_eq!(code, 0);
    assert!(err.is_empty());

    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("Private key: "));
    assert!(lines[1].starts_with("Public  key: "));
    assert!(lines[2].starts_with("WIF        : "));

    let wif_str = &lines[2]["WIF        : ".len()..];
    let wif = Wif::decode(wif_str, mainnet_params().private_key_id).expect("decode mainnet WIF");
    assert_eq!(wif.dsa(), SignatureType::SCHNORR_SECP256K1);
    assert_eq!(wif.priv_key().len(), 32);
    assert_eq!(wif.pub_key().len(), 33);
}

#[test]
fn repaircfilters_help_and_startup_validation() {
    let dir = tempdir().unwrap();
    let missing_ca = dir.path().join("nonexistent-rpc.cert");

    // --help prints help to stdout and exits 1 (go-flags Q28).
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut prompt = PromptIo::buffered(Cursor::new(Vec::<u8>::new()), Vec::new()).with_tty(false);
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&["--help"]),
        missing_ca.clone(),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert!(err.is_empty());
    let help = String::from_utf8(out).unwrap();
    assert!(
        help.contains("Usage:\n  repaircfilters [OPTIONS]"),
        "{help}"
    );
    let expected_cfilters_opt = if cfg!(windows) {
        "/cfiltersfile:"
    } else {
        "--cfiltersfile="
    };
    assert!(help.contains(expected_cfilters_opt), "{help}");
    assert!(
        !help.contains("(default: localhost)"),
        "when default cafile does not exist, connect default is cleared: {help}"
    );

    // Missing --connect.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &[],
        missing_ca.clone(),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "RPC hostname[:port] is required\n"
    );

    // Invalid address (unclosed IPv6 bracket fails SplitHostPort even after JoinHostPort).
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&["-c", "[a:b"]),
        missing_ca.clone(),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert!(
        String::from_utf8(err)
            .unwrap()
            .starts_with("Invalid RPC network address `[a:b`:")
    );

    // Missing --rpcuser.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&["-c", "127.0.0.1:9110"]),
        missing_ca.clone(),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "RPC username is required\n"
    );

    // Missing --cafile.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&[
            "-c",
            "127.0.0.1:9110",
            "-u",
            "alice",
            "--cafile",
            missing_ca.to_str().unwrap(),
        ]),
        missing_ca.clone(),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "RPC certificate file `{}` not found\n",
            missing_ca.display()
        )
    );

    // Missing --cfiltersfile.
    let real_ca = dir.path().join("rpc.cert");
    fs::write(&real_ca, b"dummy").unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&[
            "-c",
            "127.0.0.1:9110",
            "-u",
            "alice",
            "--cafile",
            real_ca.to_str().unwrap(),
        ]),
        missing_ca,
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );
    assert_eq!(code, 1);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "CFilters file is required\n"
    );
}

#[test]
fn repaircfilters_live_tls_websocket_import_and_password_prompt() {
    let dir = tempdir().unwrap();
    let params = simnet_params();

    // Create a simnet wallet with genesis block header so `importcfiltersv2`
    // at height 0 can store the imported cfilter in `purse-store`.
    let db_path = dir.path().join("wallet.redb");
    let store = OpenOptions::new().create(&db_path).expect("create store");
    let seed = [0x42u8; 32];
    purse_wallet::create(
        &store,
        &params,
        b"public",
        b"private",
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
    let wallet = Arc::new(
        Wallet::open(
            Arc::new(store),
            params.clone(),
            b"public",
            WalletConfig::default(),
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open wallet"),
    );

    // Generate P-256 TLS cert pair for loopback and start `purse-jsonrpc`.
    let pair = generate_server_keypair(CurveId::P256).expect("generate TLS cert");
    let ca_path = dir.path().join("rpc.cert");
    fs::write(&ca_path, &pair.cert_pem).unwrap();

    let mut cfg = ServerConfig::new(params.clone());
    cfg.auth = AuthConfig::Basic {
        username: "repairuser".to_string(),
        password: "repairpass".to_string(),
    };
    cfg.tls = Some(TlsConfig::from_pem(&pair.cert_pem, &pair.key_pem, None, false).unwrap());

    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&wallet))));
    let lis = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let (ctx, cancel) = Ctx::background().with_cancel();
    let srv = Server::start(ctx, cfg, src, vec![lis]).expect("start jsonrpc server");
    let addr = srv.listen_addrs()[0];

    // Write a binary cfilters file containing 1 valid empty GCS filter record
    // for height 0 (`0x00` = 0 elements) plus an incomplete trailing fragment
    // (Spec 22 §5.9 step 6.5 ignores trailing partial records).
    let filter0: &[u8] = &[0x00];
    let mut cf_bytes = Vec::new();
    cf_bytes.extend_from_slice(&u16::try_from(filter0.len()).unwrap().to_be_bytes());
    cf_bytes.extend_from_slice(filter0);
    // Incomplete trailing record claiming length 50 with only 1 byte present.
    cf_bytes.extend_from_slice(&50u16.to_be_bytes());
    cf_bytes.push(0xff);
    let cf_path = dir.path().join("cfilters.bin");
    fs::write(&cf_path, &cf_bytes).unwrap();

    let mut expected_hasher = Blake256::new();
    expected_hasher.update(filter0);
    let expected_hash = Hash(expected_hasher.finalize());

    // Omit -P to exercise interactive password prompting over PromptIo.
    let mut prompt =
        PromptIo::buffered(Cursor::new(b"repairpass\n".to_vec()), Vec::new()).with_tty(false);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_repaircfilters_with_io(
        "repaircfilters",
        &s(&[
            "-c",
            &addr.to_string(),
            "-u",
            "repairuser",
            "--cafile",
            ca_path.to_str().unwrap(),
            "--cfiltersfile",
            cf_path.to_str().unwrap(),
        ]),
        PathBuf::from("/nonexistent-default-ca"),
        80,
        &mut prompt,
        &mut out,
        &mut err,
    );

    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
    assert!(err.is_empty());
    let (_, prompt_out) = prompt.into_inner();
    assert_eq!(
        String::from_utf8(prompt_out).unwrap(),
        "Wallet RPC password: \n"
    );
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("Hash of cf data sent: {expected_hash}\nHeight: 0\n")
    );

    // Verify the imported cfilter was persisted at genesis height 0 in purse-store.
    let gen_hash = params.genesis_hash;
    let (_, got_cf) = wallet
        .cfilter_v2(&gen_hash)
        .expect("read imported cfilter from wallet");
    assert_eq!(got_cf.bytes(), filter0);

    cancel.cancel();
    srv.stop();
}
