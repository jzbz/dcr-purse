// Copyright (c) 2022-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Upstream `vspd/client/v4` & `vspd/types/v3` tests, HTTP/TLS transport
//! tests, and Go 1.27.4 differential tests against `tools/oracle/cmd/staking`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dcroxide_chaincfg::simnet_params;
use dcroxide_txscript::stdaddr::{Address, new_address_pub_key_hash_ecdsa_secp256k1_v0};
use flate2::Compression;
use flate2::write::GzEncoder;
use purse_ctx::Ctx;
use purse_errors::{Kind, e};
use purse_vsp::mock::{MockEd25519Key, MockResponse, MockVspServer};
use purse_vsp::{
    ErrorCode, FeeAddressRequest, PayFeeRequest, SetAltSignAddrRequest, SetVoteChoicesRequest,
    SignFn, TicketStatusRequest, VspClientError, VspHttpClient, VspHttpClientConfig,
    VspInfoResponse, base64_std_encode, normalize_vsp_url, verify_ed25519,
};
use serde_json::{Value, json};

fn dummy_addr() -> Address {
    new_address_pub_key_hash_ecdsa_secp256k1_v0(&[0x11u8; 20], &simnet_params())
        .expect("simnet p2pkh address")
}

fn dummy_signer() -> SignFn {
    Arc::new(|_ctx, body, _addr| Ok(format!("sig:{body}").into_bytes()))
}

fn spawn_staking_oracle() -> Option<purse_testutil::Oracle> {
    purse_testutil::oracle_or_skip("staking")
}

/// Port of upstream `vspd/client/v4@v4.0.2/client_test.go::TestErrorDetails`.
#[test]
fn upstream_client_error_details() {
    let cases = [
        (
            "500, vspd error (generic bad request)",
            500u16,
            br#"{"code": 0, "message": "bad request"}"#.as_slice(),
            "bad request",
            Some(ErrorCode::BAD_REQUEST),
        ),
        (
            "500, vspd error (generic internal error)",
            500,
            br#"{"code": 1, "message": "something terrible happened"}"#.as_slice(),
            "something terrible happened",
            Some(ErrorCode::INTERNAL_ERROR),
        ),
        (
            "428, vspd error (cannot broadcast fee)",
            428,
            br#"{"code": 16, "message": "fee transaction could not be broadcast due to unknown outputs"}"#.as_slice(),
            "fee transaction could not be broadcast due to unknown outputs",
            Some(ErrorCode::CANNOT_BROADCAST_FEE_UNKNOWN_OUTPUTS),
        ),
        (
            "500, no body",
            500,
            b"".as_slice(),
            "http status 500 (Internal Server Error) with no body",
            None,
        ),
        (
            "500, non vspd error",
            500,
            b"an error occurred".as_slice(),
            "http status 500 (Internal Server Error) with body \"an error occurred\"",
            None,
        ),
        (
            "500, non vspd error (json)",
            500,
            br#"{"some": "json"}"#.as_slice(),
            "http status 500 (Internal Server Error) with body \"{\\\"some\\\": \\\"json\\\"}\"",
            None,
        ),
    ];

    for (name, status, body, expected_err, expected_code) in cases {
        let body_vec = body.to_vec();
        let srv = MockVspServer::start([0x11u8; 32], move |_| {
            MockResponse::status(status, body_vec.clone())
        });
        let client = VspHttpClient::new(VspHttpClientConfig::new(
            srv.url(),
            srv.pub_key().to_vec(),
            dummy_signer(),
        ))
        .expect("client");

        let err = client.vsp_info(&Ctx::background()).unwrap_err();
        assert_eq!(err.to_string(), expected_err, "{name}");
        assert_eq!(err.api_code(), expected_code, "{name}");
    }
}

/// Port of upstream `vspd/client/v4@v4.0.2/client_test.go::TestSignatureValidation`.
#[test]
fn upstream_client_signature_validation() {
    let seed = *b"00000000000000000000000000000000";
    let key = MockEd25519Key::from_seed(seed);
    let empty_json = b"{}".to_vec();
    let valid_sig = base64_std_encode(&key.sign(&empty_json));

    let cases: [(&str, Option<String>, Option<&str>); 4] = [
        ("valid signature", Some(valid_sig), None),
        (
            "invalid signature",
            Some("1234".to_string()),
            Some("authenticate server response: invalid signature"),
        ),
        (
            "no signature",
            Some(String::new()),
            Some("authenticate server response: no signature provided"),
        ),
        (
            "failed to decode signature",
            Some("0xp".to_string()),
            Some(
                "authenticate server response: failed to decode signature: illegal base64 data at input byte 0",
            ),
        ),
    ];

    for (name, sig_hdr, want_err) in cases {
        let body_vec = empty_json.clone();
        let srv = MockVspServer::start(seed, move |_| MockResponse {
            status: 200,
            body: body_vec.clone(),
            signature_override: Some(sig_hdr.clone()),
            extra_headers: Vec::new(),
        });
        let client = VspHttpClient::new(VspHttpClientConfig::new(
            srv.url(),
            srv.pub_key().to_vec(),
            dummy_signer(),
        ))
        .expect("client");

        let res = client.vsp_info(&Ctx::background());
        match want_err {
            None => assert!(res.is_ok(), "{name}: unexpected err {:?}", res.err()),
            Some(want) => {
                let err = res.unwrap_err();
                assert_eq!(err.to_string(), want, "{name}");
            }
        }
    }
}

#[test]
fn all_five_endpoints_gzip_dialer_and_safety_checks() {
    let seed = [0x42u8; 32];
    let srv = MockVspServer::start(seed, move |req| match req.path.as_str() {
        "/api/v3/vspinfo" => {
            assert_eq!(req.method, "GET");
            assert!(!req.headers.contains_key("vsp-client-signature"));
            let info = VspInfoResponse {
                api_versions: vec![3],
                timestamp: 1_780_000_000,
                pub_key: vec![0xaa; 32],
                fee_percentage: 2.5,
                network: "simnet".to_string(),
                vspd_version: "1.3.0".to_string(),
                block_height: 1234,
                ..VspInfoResponse::default()
            };
            // Return gzip-encoded body to test transparent decompression.
            let raw = info.to_go_json();
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&raw).unwrap();
            let gz = enc.finish().unwrap();
            // Note: VSP signs the uncompressed body bytes (HTTP server signs before transport compression).
            let key = MockEd25519Key::from_seed(seed);
            let sig = base64_std_encode(&key.sign(&raw));
            MockResponse {
                status: 200,
                body: gz,
                signature_override: Some(Some(sig)),
                extra_headers: vec![("Content-Encoding".to_string(), "gzip".to_string())],
            }
        }
        "/api/v3/feeaddress" => {
            assert_eq!(req.method, "POST");
            assert!(!req.headers.contains_key("content-type"));
            assert!(req.headers.contains_key("vsp-client-signature"));
            let body = json!({
                "timestamp": 1_780_000_001i64,
                "feeaddress": "SsFakeAddr",
                "feeamount": 123_456i64,
                "expiration": 1_780_003_600i64,
                "request": base64_std_encode(&req.body),
            });
            MockResponse::ok_signed(body.to_string().into_bytes())
        }
        "/api/v3/payfee" => {
            let body = json!({
                "timestamp": 1_780_000_002i64,
                "request": base64_std_encode(&req.body),
            });
            MockResponse::ok_signed(body.to_string().into_bytes())
        }
        "/api/v3/ticketstatus" => {
            let body = json!({
                "timestamp": 1_780_000_003i64,
                "ticketconfirmed": true,
                "feetxstatus": "confirmed",
                "feetxhash": "aa".repeat(32),
                "altsignaddress": "",
                "votechoices": {"agenda1": "yes"},
                "tspendpolicy": {},
                "treasurypolicy": {},
                "request": base64_std_encode(&req.body),
            });
            MockResponse::ok_signed(body.to_string().into_bytes())
        }
        "/api/v3/setvotechoices" => {
            let body = json!({
                "timestamp": 1_780_000_004i64,
                "request": base64_std_encode(&req.body),
            });
            MockResponse::ok_signed(body.to_string().into_bytes())
        }
        _ => MockResponse::status(404, b"not found"),
    });

    // Q22 / OQ5 (a): invalid pubkey length rejected at construction (no panic).
    let bad_key = VspHttpClient::new(VspHttpClientConfig::new(
        srv.url(),
        vec![1, 2, 3],
        dummy_signer(),
    ));
    assert!(matches!(bad_key, Err(VspClientError::InvalidPubKey(_))));

    // OQ5 (a): canonical URL normalizes uppercase scheme.
    assert_eq!(
        normalize_vsp_url("HTTPS://Vsp.Example:8443/base").unwrap(),
        "https://Vsp.Example:8443/base"
    );

    let dial_count = Arc::new(AtomicUsize::new(0));
    let dial_count_cb = Arc::clone(&dial_count);
    let mut cfg = VspHttpClientConfig::new(srv.url(), srv.pub_key().to_vec(), dummy_signer());
    cfg.dialer = Some(Arc::new(move |_ctx, addr| {
        dial_count_cb.fetch_add(1, Ordering::SeqCst);
        std::net::TcpStream::connect(addr)
    }));
    let client = VspHttpClient::new(cfg).expect("client");
    let ctx = Ctx::background();
    let addr = dummy_addr();

    let info = client.vsp_info(&ctx).expect("vspinfo");
    assert!((info.fee_percentage - 2.5).abs() < 1e-12);
    assert_eq!(info.network, "simnet");
    assert_eq!(info.block_height, 1234);

    let fa = client
        .fee_address(
            &ctx,
            &FeeAddressRequest {
                timestamp: 1_780_000_001,
                ticket_hash: "11".repeat(32),
                ticket_hex: "0100".to_string(),
                parent_hex: "0200".to_string(),
            },
            &addr,
        )
        .expect("feeaddress");
    assert_eq!(fa.fee_address, "SsFakeAddr");
    assert_eq!(fa.fee_amount, 123_456);

    let pf = client
        .pay_fee(
            &ctx,
            &PayFeeRequest {
                timestamp: 1_780_000_002,
                ticket_hash: "11".repeat(32),
                fee_tx: "0300".to_string(),
                voting_key: "PtSecretWif".to_string(),
                vote_choices: BTreeMap::from([("a".to_string(), "yes".to_string())]),
                tspend_policy: BTreeMap::new(),
                treasury_policy: BTreeMap::new(),
            },
            &addr,
        )
        .expect("payfee");
    assert_eq!(pf.timestamp, 1_780_000_002);

    let ts = client
        .ticket_status(
            &ctx,
            &TicketStatusRequest {
                ticket_hash: "11".repeat(32),
            },
            &addr,
        )
        .expect("ticketstatus");
    assert!(ts.ticket_confirmed);
    assert_eq!(ts.fee_tx_status, "confirmed");
    assert_eq!(
        ts.vote_choices.get("agenda1").map(String::as_str),
        Some("yes")
    );

    let sv = client
        .set_vote_choices(
            &ctx,
            &SetVoteChoicesRequest {
                timestamp: 1_780_000_004,
                ticket_hash: "11".repeat(32),
                vote_choices: BTreeMap::from([("agenda1".to_string(), "no".to_string())]),
                tspend_policy: BTreeMap::new(),
                treasury_policy: BTreeMap::new(),
            },
            &addr,
        )
        .expect("setvotechoices");
    assert_eq!(sv.timestamp, 1_780_000_004);
    assert_eq!(dial_count.load(Ordering::SeqCst), 5);
}

#[test]
fn differing_request_null_body_and_locked_signer_handling() {
    let seed = [0x55u8; 32];
    let srv = MockVspServer::start(seed, |req| {
        if req.path == "/api/v3/vspinfo" {
            // Q41: signed `null` JSON body must return UnmarshalBody error, never panic.
            MockResponse::ok_signed(b"null".to_vec())
        } else {
            let body = json!({
                "timestamp": 1,
                "request": base64_std_encode(b"tampered"),
            });
            MockResponse::ok_signed(body.to_string().into_bytes())
        }
    });

    let client = VspHttpClient::new(VspHttpClientConfig::new(
        srv.url(),
        srv.pub_key().to_vec(),
        dummy_signer(),
    ))
    .unwrap();
    let ctx = Ctx::background();
    let addr = dummy_addr();

    let null_err = client.vsp_info(&ctx).unwrap_err();
    assert!(matches!(null_err, VspClientError::UnmarshalBody(_)));

    let diff_err = client
        .ticket_status(
            &ctx,
            &TicketStatusRequest {
                ticket_hash: "aa".repeat(32),
            },
            &addr,
        )
        .unwrap_err();
    assert!(matches!(diff_err, VspClientError::DifferingRequest));
    assert_eq!(
        diff_err.to_string(),
        "server response contains differing request"
    );

    // Locked signer preserves Kind::Locked through VspClientError::is_locked().
    let locked_client = VspHttpClient::new(VspHttpClientConfig::new(
        srv.url(),
        srv.pub_key().to_vec(),
        Arc::new(|_, _, _| Err(e!(Kind::Locked, "wallet is locked").into())),
    ))
    .unwrap();
    let lock_err = locked_client
        .ticket_status(
            &ctx,
            &TicketStatusRequest {
                ticket_hash: "aa".repeat(32),
            },
            &addr,
        )
        .unwrap_err();
    assert!(lock_err.is_locked());
    assert!(lock_err.to_string().starts_with("sign request: "));
}

/// Differential tests against Go 1.27.4 + pinned `vspd/types/v3` via
/// `tools/oracle/cmd/staking` (spec 11 §11 & Phase 9 OQ9 (a)).
#[test]
fn oracle_vsp_errors_json_and_ed25519_parity() {
    let Some(mut oracle) = spawn_staking_oracle() else {
        return;
    };

    // 1. ErrorCode table parity (0..=18, -1, 9999).
    let codes: Vec<i64> = (-1..=18).chain(std::iter::once(9999)).collect();
    let table_val = oracle.call("vsp_error_table", json!({ "codes": codes }));
    let table = table_val.as_array().expect("vsp_error_table array");
    for entry in table {
        let code = ErrorCode(entry["code"].as_i64().unwrap());
        assert_eq!(
            u64::from(code.http_status()),
            entry["http_status"].as_u64().unwrap(),
            "HTTPStatus mismatch for code {code}"
        );
        assert_eq!(
            code.default_message(),
            entry["default_message"].as_str().unwrap(),
            "DefaultMessage mismatch for code {code}"
        );
    }

    // 2. Byte-exact Go JSON encoding across all 5 VSP request structs,
    //    including HTML-escaped `<`, `>`, `&` and multi-key sorted maps.
    let fa_req = FeeAddressRequest {
        timestamp: 1_780_000_000,
        ticket_hash: "ab".repeat(32),
        ticket_hex: "010203".to_string(),
        parent_hex: "040506".to_string(),
    };
    let go_fa: Value = oracle.call(
        "vsp_json_encode",
        json!({
            "kind": "feeaddress",
            "timestamp": fa_req.timestamp,
            "tickethash": fa_req.ticket_hash,
            "tickethex": fa_req.ticket_hex,
            "parenthex": fa_req.parent_hex,
        }),
    );
    assert_eq!(
        String::from_utf8(fa_req.to_go_json()).unwrap(),
        go_fa["json"].as_str().unwrap()
    );

    let pf_req = PayFeeRequest {
        timestamp: 1_780_000_010,
        ticket_hash: "cd".repeat(32),
        fee_tx: "deadbeef".to_string(),
        voting_key: "Pt<key>&>".to_string(),
        vote_choices: BTreeMap::from([
            ("z_agenda".to_string(), "yes".to_string()),
            ("a_agenda".to_string(), "no&<1>".to_string()),
        ]),
        tspend_policy: BTreeMap::from([("ff".repeat(32), "yes".to_string())]),
        treasury_policy: BTreeMap::new(),
    };
    let go_pf: Value = oracle.call(
        "vsp_json_encode",
        json!({
            "kind": "payfee",
            "timestamp": pf_req.timestamp,
            "tickethash": pf_req.ticket_hash,
            "feetx": pf_req.fee_tx,
            "votingkey": pf_req.voting_key,
            "votechoices": pf_req.vote_choices,
            "tspendpolicy": pf_req.tspend_policy,
            "treasurypolicy": pf_req.treasury_policy,
        }),
    );
    assert_eq!(
        String::from_utf8(pf_req.to_go_json()).unwrap(),
        go_pf["json"].as_str().unwrap()
    );

    let sv_req = SetVoteChoicesRequest {
        timestamp: 1_780_000_020,
        ticket_hash: "ef".repeat(32),
        vote_choices: BTreeMap::new(),
        tspend_policy: BTreeMap::new(),
        treasury_policy: BTreeMap::from([("02".to_string() + &"aa".repeat(32), "no".to_string())]),
    };
    let go_sv: Value = oracle.call(
        "vsp_json_encode",
        json!({
            "kind": "setvotechoices",
            "timestamp": sv_req.timestamp,
            "tickethash": sv_req.ticket_hash,
            "votechoices": sv_req.vote_choices,
            "tspendpolicy": sv_req.tspend_policy,
            "treasurypolicy": sv_req.treasury_policy,
        }),
    );
    assert_eq!(
        String::from_utf8(sv_req.to_go_json()).unwrap(),
        go_sv["json"].as_str().unwrap()
    );

    let ts_req = TicketStatusRequest {
        ticket_hash: "99".repeat(32),
    };
    let go_ts: Value = oracle.call(
        "vsp_json_encode",
        json!({
            "kind": "ticketstatus",
            "tickethash": ts_req.ticket_hash,
        }),
    );
    assert_eq!(
        String::from_utf8(ts_req.to_go_json()).unwrap(),
        go_ts["json"].as_str().unwrap()
    );

    let alt_req = SetAltSignAddrRequest {
        timestamp: 1_780_000_030,
        ticket_hash: "12".repeat(32),
        ticket_hex: "aa".to_string(),
        parent_hex: "bb".to_string(),
        alt_sign_address: "SsAltAddr".to_string(),
    };
    let go_alt: Value = oracle.call(
        "vsp_json_encode",
        json!({
            "kind": "setaltsignaddr",
            "timestamp": alt_req.timestamp,
            "tickethash": alt_req.ticket_hash,
            "tickethex": alt_req.ticket_hex,
            "parenthex": alt_req.parent_hex,
            "altsignaddress": alt_req.alt_sign_address,
        }),
    );
    assert_eq!(
        String::from_utf8(alt_req.to_go_json()).unwrap(),
        go_alt["json"].as_str().unwrap()
    );

    // 3. Ed25519 signing + verification parity vs Go 1.27.4 crypto/ed25519 (OQ9 (a)).
    let seed = [0x37u8; 32];
    let msg = b"{\"timestamp\":1780000000,\"feepercentage\":2.5}";
    let rust_key = MockEd25519Key::from_seed(seed);
    let rust_sig = rust_key.sign(msg);

    let go_signed: Value = oracle.call(
        "ed25519_sign",
        json!({
            "seed_hex": hex_encode(&seed),
            "msg_hex": hex_encode(msg),
        }),
    );
    assert_eq!(
        hex_encode(rust_key.pub_key()),
        go_signed["pubkey_hex"].as_str().unwrap(),
        "Ed25519 pubkey mismatch vs Go"
    );
    assert_eq!(
        hex_encode(&rust_sig),
        go_signed["sig_hex"].as_str().unwrap(),
        "Ed25519 signature mismatch vs Go"
    );

    // Edge cases: valid, flipped bit, non-canonical S (>= L), non-canonical R (y >= p),
    // small-order identity key (01 00..00) with crafted signature, small-order order-2 key.
    let mut bad_msg_sig = rust_sig.clone();
    bad_msg_sig[0] ^= 0x01;

    // Non-canonical S: add L to valid S (S_high >= L, must be rejected by both).
    let mut non_canon_s = rust_sig.clone();
    non_canon_s[32..64].copy_from_slice(&[0xffu8; 32]);

    // Non-canonical R: y = p = 2^255 - 19 (ed ff..ff 7f -> non-canonical encoding of 0).
    let mut non_canon_r = rust_sig.clone();
    non_canon_r[0] = 0xed;
    for b in &mut non_canon_r[1..31] {
        *b = 0xff;
    }
    non_canon_r[31] = 0x7f;

    // Small-order identity public key (compressed Edwards identity = [1, 0, ..., 0])
    // with R = identity and S = 0: [0]B - [k]I = I == R (accepted by Go 1.27 cofactorless Verify!).
    let mut id_point = [0u8; 32];
    id_point[0] = 0x01;
    let mut id_sig = [0u8; 64];
    id_sig[0] = 0x01;

    // Order-2 point: (0, -1) -> compressed [0xec, 0xff, ..., 0xff, 0x7f]
    let mut order2_point = [0xffu8; 32];
    order2_point[0] = 0xec;
    order2_point[31] = 0x7f;

    let ed_cases = [
        ("valid", rust_key.pub_key().to_vec(), msg.to_vec(), rust_sig),
        (
            "flipped_sig",
            rust_key.pub_key().to_vec(),
            msg.to_vec(),
            bad_msg_sig,
        ),
        (
            "non_canonical_S",
            rust_key.pub_key().to_vec(),
            msg.to_vec(),
            non_canon_s,
        ),
        (
            "non_canonical_R",
            rust_key.pub_key().to_vec(),
            msg.to_vec(),
            non_canon_r,
        ),
        (
            "small_order_identity",
            id_point.to_vec(),
            msg.to_vec(),
            id_sig.to_vec(),
        ),
        (
            "small_order_2_invalid",
            order2_point.to_vec(),
            msg.to_vec(),
            id_sig.to_vec(),
        ),
        (
            "short_sig",
            rust_key.pub_key().to_vec(),
            msg.to_vec(),
            vec![0u8; 63],
        ),
    ];

    for (label, pk, m, sig) in ed_cases {
        let go_v: Value = oracle.call(
            "ed25519_verify",
            json!({
                "pubkey_hex": hex_encode(&pk),
                "msg_hex": hex_encode(&m),
                "sig_hex": hex_encode(&sig),
            }),
        );
        let go_valid = go_v["valid"].as_bool().unwrap();
        let rust_valid = verify_ed25519(&pk, &m, &sig);
        assert_eq!(
            rust_valid, go_valid,
            "Ed25519 verify mismatch on case {label}: rust={rust_valid} go={go_valid}"
        );
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
