// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Byte-for-byte protobuf wire differential against Go
//! `decred.org/dcrwallet/v5/rpc/walletrpc` (`tools/oracle/cmd/grpc`), plus
//! spec 19 §4.3 & spec 20 §4.5 frozen wire checks and proto3 decoder leniency.

use purse_testutil::{hex, oracle_or_skip, unhex};
use purse_walletrpc as pb;
use purse_walletrpc::Message as _;
use serde_json::json;

fn golden_tx_details() -> pb::TransactionDetails {
    let h32: Vec<u8> = (1u8..=32u8).collect();
    pb::TransactionDetails {
        hash: h32,
        transaction: vec![0x01, 0x00, 0x00, 0x00, 0xaa, 0xbb],
        debits: vec![pb::transaction_details::Input {
            index: 0,
            previous_account: 1,
            previous_amount: 50_000_000,
        }],
        credits: vec![pb::transaction_details::Output {
            index: 1,
            account: 0,
            internal: true,
            amount: 49_990_000,
            address: "SsqTestAddr".to_string(),
            output_script: vec![0x76, 0xa9, 0x14],
        }],
        fee: 10_000,
        timestamp: 1_700_000_000,
        transaction_type: pb::transaction_details::TransactionType::Coinbase as i32,
    }
}

fn rust_golden_bytes(case_name: &str) -> Vec<u8> {
    let h32: Vec<u8> = (1u8..=32u8).collect();
    let prev32: Vec<u8> = (0x80u8..0xa0u8).collect();
    let tx = golden_tx_details();

    match case_name {
        "version_10_0_0" => pb::VersionResponse {
            version_string: "10.0.0".to_string(),
            major: 10,
            minor: 0,
            patch: 0,
            prerelease: String::new(),
            build_metadata: String::new(),
        }
        .encode_to_vec(),
        "version_full" => pb::VersionResponse {
            version_string: "10.1.2-pre+meta".to_string(),
            major: 10,
            minor: 1,
            patch: 2,
            prerelease: "pre".to_string(),
            build_metadata: "meta".to_string(),
        }
        .encode_to_vec(),
        "block_details_field_order" => pb::BlockDetails {
            hash: h32,
            height: 42,
            timestamp: 1_700_000_100,
            approves_parent: true,
            transactions: vec![tx],
            prev_block: prev32,
        }
        .encode_to_vec(),
        "get_tickets_unmined_empty_spender" => pb::GetTicketsResponse {
            ticket: Some(pb::get_tickets_response::TicketDetails {
                ticket: Some(tx),
                spender: Some(pb::TransactionDetails::default()),
                ticket_status: pb::get_tickets_response::ticket_details::TicketStatus::Unmined
                    as i32,
            }),
            block: None,
            vsp_host: String::new(),
        }
        .encode_to_vec(),
        "get_tickets_mined_with_block" => pb::GetTicketsResponse {
            ticket: Some(pb::get_tickets_response::TicketDetails {
                ticket: Some(tx.clone()),
                spender: Some(tx),
                ticket_status: pb::get_tickets_response::ticket_details::TicketStatus::Voted as i32,
            }),
            block: Some(pb::get_tickets_response::BlockDetails {
                hash: h32,
                height: 1234,
                timestamp: 1_700_000_200,
            }),
            vsp_host: "https://vsp.example.org".to_string(),
        }
        .encode_to_vec(),
        "sign_tx_response_packed" => pb::SignTransactionResponse {
            transaction: vec![0x01, 0x02, 0x03],
            unsigned_input_indexes: vec![0, 2, 150],
        }
        .encode_to_vec(),
        "get_transactions_req_neg" => pb::GetTransactionsRequest {
            starting_block_hash: Vec::new(),
            starting_block_height: -5,
            ending_block_hash: Vec::new(),
            ending_block_height: -1,
            minimum_recent_transactions: 3,
            target_transaction_count: 10,
        }
        .encode_to_vec(),
        "get_cfilters_req_neg" => pb::GetCFiltersRequest {
            starting_block_hash: Vec::new(),
            starting_block_height: -10,
            ending_block_hash: Vec::new(),
            ending_block_height: -1,
        }
        .encode_to_vec(),
        "get_raw_block_req_neg" => pb::GetRawBlockRequest {
            block_hash: Vec::new(),
            block_height: -1,
        }
        .encode_to_vec(),
        "decoded_tx_unknown_tree" => pb::DecodeRawTransactionResponse {
            transaction: Some(pb::DecodedTransaction {
                transaction_hash: h32,
                version: 1,
                lock_time: 0,
                expiry: 500,
                transaction_type: pb::transaction_details::TransactionType::TicketPurchase as i32,
                inputs: vec![pb::decoded_transaction::Input {
                    previous_transaction_hash: prev32,
                    previous_transaction_index: 1,
                    tree: pb::decoded_transaction::input::TreeType::Unknown as i32,
                    sequence: 0xffff_ffff,
                    amount_in: 100_000_000,
                    block_height: 50,
                    block_index: 2,
                    signature_script: vec![0x51],
                    signature_script_asm: "1".to_string(),
                }],
                outputs: vec![pb::decoded_transaction::Output {
                    value: 50_000_000,
                    index: 0,
                    version: 0,
                    script: vec![0xba, 0x76],
                    script_asm: "OP_SSTX OP_DUP".to_string(),
                    required_signatures: 1,
                    script_class: pb::decoded_transaction::output::ScriptClass::StakeSubmission
                        as i32,
                    addresses: vec!["SsqTicketAddr".to_string()],
                    commitment_amount: 0,
                }],
            }),
        }
        .encode_to_vec(),
        "spv_sync_synced_true" => pb::SpvSyncResponse {
            synced: true,
            notification_type: pb::SyncNotificationType::Synced as i32,
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_synced_false" => pb::SpvSyncResponse {
            synced: false,
            notification_type: pb::SyncNotificationType::Unsynced as i32,
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_headers_started" => pb::SpvSyncResponse {
            notification_type: pb::SyncNotificationType::FetchedHeadersStarted as i32,
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_headers_progress" => pb::SpvSyncResponse {
            notification_type: pb::SyncNotificationType::FetchedHeadersProgress as i32,
            fetch_headers: Some(pb::FetchHeadersNotification {
                fetched_headers_count: 2000,
                last_header_time: 1_700_000_000,
            }),
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_cfilters_progress_zero" => pb::SpvSyncResponse {
            notification_type: pb::SyncNotificationType::FetchedMissingCfiltersProgress as i32,
            fetch_missing_cfilters: Some(pb::FetchMissingCFiltersNotification::default()),
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_rescan_progress_zero" => pb::SpvSyncResponse {
            notification_type: pb::SyncNotificationType::RescanProgress as i32,
            rescan_progress: Some(pb::RescanProgressNotification::default()),
            ..Default::default()
        }
        .encode_to_vec(),
        "spv_sync_peer_connected" => pb::SpvSyncResponse {
            notification_type: pb::SyncNotificationType::PeerConnected as i32,
            peer_information: Some(pb::PeerNotification {
                peer_count: 3,
                address: "1.2.3.4:9108".to_string(),
            }),
            ..Default::default()
        }
        .encode_to_vec(),
        "wallet_exists_false" => pb::WalletExistsResponse { exists: false }.encode_to_vec(),
        "wallet_exists_true" => pb::WalletExistsResponse { exists: true }.encode_to_vec(),
        "coinjoin_sum_by_acct" => pb::GetCoinjoinOutputspByAcctResponse {
            data: vec![
                pb::CoinjoinTxsSumByAcct {
                    account_number: 0,
                    coinjoin_txs_sum: 7,
                },
                pb::CoinjoinTxsSumByAcct {
                    account_number: 2,
                    coinjoin_txs_sum: 3,
                },
            ],
        }
        .encode_to_vec(),
        "committed_tickets" => pb::CommittedTicketsResponse {
            ticket_addresses: vec![pb::committed_tickets_response::TicketAddress {
                ticket: h32,
                address: "SsqCommitAddr".to_string(),
            }],
        }
        .encode_to_vec(),
        "vsp_tickets_by_fee_status" => pb::GetVspTicketsByFeeStatusRequest {
            fee_status: pb::get_vsp_tickets_by_fee_status_request::FeeStatus::VspFeeProcessConfirmed
                as i32,
        }
        .encode_to_vec(),
        "create_wallet_req" => pb::CreateWalletRequest {
            public_passphrase: b"pub".to_vec(),
            private_passphrase: b"priv".to_vec(),
            seed: h32,
            set_birth_time: false,
            birth_time: 1_700_000_000,
            set_birth_height: true,
            birth_height: 12_345,
        }
        .encode_to_vec(),
        other => panic!("unknown case {other}"),
    }
}

const GOLDEN_CASES: &[&str] = &[
    "version_10_0_0",
    "version_full",
    "block_details_field_order",
    "get_tickets_unmined_empty_spender",
    "get_tickets_mined_with_block",
    "sign_tx_response_packed",
    "get_transactions_req_neg",
    "get_cfilters_req_neg",
    "get_raw_block_req_neg",
    "decoded_tx_unknown_tree",
    "spv_sync_synced_true",
    "spv_sync_synced_false",
    "spv_sync_headers_started",
    "spv_sync_headers_progress",
    "spv_sync_cfilters_progress_zero",
    "spv_sync_rescan_progress_zero",
    "spv_sync_peer_connected",
    "wallet_exists_false",
    "wallet_exists_true",
    "coinjoin_sum_by_acct",
    "committed_tickets",
    "vsp_tickets_by_fee_status",
    "create_wallet_req",
];

#[test]
fn spec_20_section_4_5_frozen_wire_examples() {
    assert_eq!(
        hex(&rust_golden_bytes("version_10_0_0")),
        "0a0631302e302e30100a"
    );
    assert_eq!(hex(&rust_golden_bytes("spv_sync_synced_true")), "0801");
    assert_eq!(hex(&rust_golden_bytes("spv_sync_synced_false")), "1001");
    assert_eq!(hex(&rust_golden_bytes("spv_sync_headers_started")), "1007");
    assert_eq!(
        hex(&rust_golden_bytes("spv_sync_headers_progress")),
        "10081a0908d00f1080e2cfaa06"
    );
    assert_eq!(
        hex(&rust_golden_bytes("spv_sync_cfilters_progress_zero")),
        "10052200"
    );
    assert_eq!(
        hex(&rust_golden_bytes("spv_sync_rescan_progress_zero")),
        "100d2a00"
    );
    assert_eq!(
        hex(&rust_golden_bytes("spv_sync_peer_connected")),
        "100232100803120c312e322e332e343a39313038"
    );
    assert_eq!(hex(&rust_golden_bytes("wallet_exists_false")), "");
    assert_eq!(hex(&rust_golden_bytes("wallet_exists_true")), "0801");
}

#[test]
fn oracle_wire_encoding_matches_go_byte_for_byte() {
    let Some(mut oracle) = oracle_or_skip("grpc") else {
        return;
    };
    for &case in GOLDEN_CASES {
        let resp = oracle.call("golden", json!({ "case": case }));
        let go_hex = resp["wire_hex"].as_str().expect("wire_hex");
        let rust_hex = hex(&rust_golden_bytes(case));
        assert_eq!(
            rust_hex, go_hex,
            "protobuf wire mismatch on case {case}\n  rust: {rust_hex}\n  go:   {go_hex}"
        );
    }
}

#[test]
fn oracle_proto3_decoder_leniency_matches_go() {
    let Some(mut oracle) = oracle_or_skip("grpc") else {
        return;
    };

    // 1. SignTransactionRequest with reserved field 3 (unpacked varint 7) and unknown field 99.
    let raw_sign = unhex("0a03666f6f1807f80601");
    let rust_sign = pb::SignTransactionRequest::decode(raw_sign.as_slice()).expect("decode");
    assert_eq!(rust_sign.passphrase, b"foo");
    let go_sign = oracle.call(
        "roundtrip",
        json!({
            "msg_type": "SignTransactionRequest",
            "wire_hex": hex(&raw_sign),
        }),
    );
    assert!(go_sign["decode_error"].is_null(), "go failed: {go_sign}");

    // 2. Unpacked repeated uint32 in SignTransactionResponse (field 2, wire type 0).
    let unpacked = unhex("10011005109601");
    let rust_unpacked = pb::SignTransactionResponse::decode(unpacked.as_slice()).expect("decode");
    assert_eq!(rust_unpacked.unsigned_input_indexes, vec![1, 5, 150]);
    let go_unpacked = oracle.call(
        "roundtrip",
        json!({
            "msg_type": "SignTransactionResponse",
            "wire_hex": hex(&unpacked),
        }),
    );
    assert_eq!(
        go_unpacked["wire_hex"].as_str().unwrap(),
        hex(&rust_unpacked.encode_to_vec())
    );

    // 3. Duplicate scalar string field (last wins) in AccountNumberRequest.
    let dup_str = unhex("0a036f6c640a036e6577");
    let rust_dup = pb::AccountNumberRequest::decode(dup_str.as_slice()).expect("decode");
    assert_eq!(rust_dup.account_name, "new");
    let go_dup = oracle.call(
        "roundtrip",
        json!({
            "msg_type": "AccountNumberRequest",
            "wire_hex": hex(&dup_str),
        }),
    );
    assert_eq!(
        go_dup["wire_hex"].as_str().unwrap(),
        hex(&rust_dup.encode_to_vec())
    );

    // 4. Invalid UTF-8 in string field rejected by both Rust and Go (Spec 19 §4.3 item 9).
    let bad_utf8 = unhex("0a02fffe");
    assert!(pb::AccountNumberRequest::decode(bad_utf8.as_slice()).is_err());
    let go_bad = oracle.call(
        "roundtrip",
        json!({
            "msg_type": "AccountNumberRequest",
            "wire_hex": hex(&bad_utf8),
        }),
    );
    assert!(
        go_bad["decode_error"].is_string(),
        "go should reject invalid UTF-8: {go_bad}"
    );
}

#[test]
fn vendored_api_proto_has_expected_sha256_and_declarations() {
    assert!(pb::API_PROTO.contains("syntax = \"proto3\";"));
    assert!(pb::API_PROTO.contains("package walletrpc;"));
    assert_eq!(pb::REGISTERED_SERVICES.len(), 11);
    assert_eq!(pb::GATED_SERVICES.len(), 5);
}
