// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Live differential tests comparing `purse-dcrd-client` against upstream
//! `decred.org/dcrwallet/v5/rpc/client/dcrd` (`tools/oracle/cmd/dcrdclient`)
//! and live WebSocket interop against `tools/oracle/cmd/wsrpc`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_gcs::blockcf2::{B as BLOCKCF2_B, M as BLOCKCF2_M};
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::{
    BlockHeader, MsgBlock, MsgMixConfirm, MsgMixPairReq, MsgTx, OutPoint, TxIn, TxOut,
    TxSerializeType,
};
use purse_ctx::Ctx;
use purse_dcrd_client::json::encode_hex_lower;
use purse_dcrd_client::{
    CODE_DUPLICATE_TX, Caller, MixMessage, Rpc, block_connected, mix_message, relevant_tx_accepted,
    tspend, winning_tickets,
};
use purse_errors::{AnyError, Kind};
use purse_testutil::{Oracle, oracle_or_skip};
use purse_wsrpc::{DialOptions, RpcError, dial};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

// -----------------------------------------------------------------------------
// Shared mock Caller mirroring tools/oracle/cmd/dcrdclient/main.go
// -----------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecordedCall {
    method: String,
    params: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
struct ScriptedReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "is_false")]
    absent_result: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    rpc_error: Option<ScriptedRpcErr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plain_error: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Serialize)]
struct ScriptedRpcErr {
    code: i64,
    message: String,
}

impl ScriptedReply {
    fn ok(json_str: &str) -> Self {
        Self {
            result: Some(RawValue::from_string(json_str.to_string()).expect("valid json")),
            ..Default::default()
        }
    }

    fn absent() -> Self {
        Self {
            absent_result: true,
            ..Default::default()
        }
    }

    fn rpc_err(code: i64, msg: &str) -> Self {
        Self {
            rpc_error: Some(ScriptedRpcErr {
                code,
                message: msg.to_string(),
            }),
            ..Default::default()
        }
    }
}

struct MockCaller {
    state: Mutex<MockState>,
}

struct MockState {
    replies: Vec<ScriptedReply>,
    idx: usize,
    by_key: HashMap<String, ScriptedReply>,
    calls: Vec<RecordedCall>,
}

impl MockCaller {
    fn new(replies: Vec<ScriptedReply>) -> Self {
        Self {
            state: Mutex::new(MockState {
                replies,
                idx: 0,
                by_key: HashMap::new(),
                calls: Vec::new(),
            }),
        }
    }

    fn with_by_key(by_key: HashMap<String, ScriptedReply>) -> Self {
        Self {
            state: Mutex::new(MockState {
                replies: Vec::new(),
                idx: 0,
                by_key,
                calls: Vec::new(),
            }),
        }
    }

    fn recorded_calls(&self) -> Vec<RecordedCall> {
        self.state.lock().unwrap().calls.clone()
    }
}

impl Caller for MockCaller {
    fn call_raw(
        &self,
        _ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError> {
        let param_strings: Vec<String> = params.iter().map(|p| p.get().to_string()).collect();
        let rep = {
            let mut st = self.state.lock().unwrap();
            st.calls.push(RecordedCall {
                method: method.to_string(),
                params: param_strings.clone(),
            });
            if let Some(p0) = param_strings.first()
                && let Some(r) = st.by_key.get(&format!("{method}:{p0}"))
            {
                r.clone()
            } else {
                let i = st.idx;
                assert!(i < st.replies.len(), "unexpected extra call {method}");
                st.idx = i.saturating_add(1);
                st.replies[i].clone()
            }
        };

        if let Some(re) = rep.rpc_error {
            return Err(AnyError::foreign(RpcError {
                code: re.code,
                message: re.message,
                data: None,
            }));
        }
        if let Some(msg) = rep.plain_error {
            return Err(AnyError::new(msg));
        }
        if rep.absent_result {
            return Ok(None);
        }
        Ok(rep.result)
    }

    fn caller_string(&self) -> &str {
        "ws://oracle-mock/ws"
    }
}

#[derive(Debug, Deserialize)]
struct GoCallResp {
    calls: Vec<RecordedCall>,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    err: Option<Value>,
    #[serde(default)]
    panicked: bool,
    #[serde(default)]
    outer_op: String,
    #[serde(default)]
    is_encoding: bool,
}

#[derive(Debug, Deserialize)]
struct GoNtfnResp {
    #[serde(default)]
    value: Value,
    #[serde(default)]
    err: Option<Value>,
    #[serde(default)]
    panicked: bool,
    #[serde(default)]
    is_encoding: bool,
}

fn go_call(oracle: &mut Oracle, req: &Value) -> GoCallResp {
    serde_json::from_value(oracle.call("dcrd.call", req.clone())).expect("decode GoCallResp")
}

fn go_ntfn(oracle: &mut Oracle, method: &str, params: Option<&str>) -> GoNtfnResp {
    let req = match params {
        Some(p) => {
            let raw = RawValue::from_string(p.to_string()).expect("valid json");
            json!({ "method": method, "params": raw })
        }
        None => json!({ "method": method }),
    };
    serde_json::from_value(oracle.call("dcrd.ntfn", req)).expect("decode GoNtfnResp")
}

fn sample_hash(byte: u8) -> Hash {
    Hash([byte; 32])
}

fn sample_simnet_addr(seed: u8) -> Address {
    let mut pkh = [0u8; 20];
    pkh[0] = seed;
    pkh[19] = seed.wrapping_mul(3).wrapping_add(7);
    Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: simnet_params().pub_key_hash_addr_id,
        hash: pkh,
    }
}

fn sample_header(height: u32, nonce: u32) -> BlockHeader {
    let mut h = BlockHeader::from_bytes(&[0u8; 180]).unwrap().0;
    h.version = 10;
    h.height = height;
    h.timestamp = 1_700_000_000u32.wrapping_add(height);
    h.bits = 0x207f_ffff;
    h.sbits = 200_000_000;
    h.nonce = nonce;
    h.stake_version = 10;
    h
}

fn sample_tx(lock_time: u32) -> MsgTx {
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: sample_hash(0x11),
                index: 0,
                tree: 0,
            },
            sequence: 0xffff_ffff,
            value_in: -1,
            block_height: 0,
            block_index: 0xffff_ffff,
            signature_script: vec![0x51],
        }],
        tx_out: vec![TxOut {
            value: 50_000_000,
            version: 0,
            pk_script: vec![
                0x76, 0xa9, 0x14, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
                19, 20, 0x88, 0xac,
            ],
        }],
        lock_time,
        expiry: 0,
    }
}

fn sample_block(height: u32) -> MsgBlock {
    MsgBlock {
        header: sample_header(height, height.wrapping_mul(17)),
        transactions: vec![sample_tx(height)],
        stransactions: Vec::new(),
    }
}

fn sample_filter(seed: u8) -> FilterV2 {
    let key = [seed; 16];
    let items: [&[u8]; 2] = [&[seed, 1, 2, 3], &[seed, 4, 5, 6]];
    FilterV2::new(BLOCKCF2_B, BLOCKCF2_M, key, &items).expect("build filter")
}

fn sample_mix_pair_req(expiry: u32) -> MsgMixPairReq {
    MsgMixPairReq {
        identity: [0x22; 33],
        signature: [0x33; 64],
        expiry,
        mix_amount: 1_000_000_000,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 1_000_100_000,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    }
}

fn sample_mix_confirm(run: u32) -> MsgMixConfirm {
    MsgMixConfirm {
        identity: [0x44; 33],
        signature: [0x55; 64],
        session_id: [0x66; 32],
        run,
        mix: sample_tx(run),
        seen_dc_nets: vec![sample_hash(0x77)],
    }
}

fn err_outer_op(err: &AnyError) -> String {
    err.as_error()
        .map(|e| e.op.as_str().to_string())
        .unwrap_or_default()
}

// -----------------------------------------------------------------------------
// 1. Typed RPC differential against Go dcrd.RPC
// -----------------------------------------------------------------------------

#[test]
fn rpc_methods_match_go_dcrd_client() {
    let Some(mut oracle) = oracle_or_skip("dcrdclient") else {
        return;
    };
    let ctx = Ctx::background();

    // --- ExistsLiveTicket ---
    {
        let h = sample_hash(0xab);
        let replies = vec![ScriptedReply::ok("true")];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "ExistsLiveTicket", "hash": h.to_string(), "replies": replies }),
        );
        let mc = MockCaller::new(replies);
        let rpc = Rpc::new(mc);
        let res = rpc.exists_live_ticket(&ctx, &h).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(json!(res), go.value);
        assert!(go.err.is_none());

        // Error op check
        let err_replies = vec![ScriptedReply::rpc_err(-5, "not found")];
        let go_e = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "ExistsLiveTicket", "hash": h.to_string(), "replies": err_replies }),
        );
        let rpc_e = Rpc::new(MockCaller::new(err_replies));
        let err = rpc_e.exists_live_ticket(&ctx, &h).unwrap_err();
        assert_eq!(err_outer_op(&err), go_e.outer_op);
        assert_eq!(go_e.outer_op, "dcrd.ExistsLiveTicket");
    }

    // --- UsedAddresses (empty, normal uppercase hex, bad hex) ---
    {
        let go_empty = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "UsedAddresses", "addrs": [] }),
        );
        let rpc_empty = Rpc::new(MockCaller::new(vec![]));
        let bits = rpc_empty.used_addresses(&ctx, &[]).unwrap();
        assert_eq!(rpc_empty.caller().recorded_calls(), go_empty.calls);
        assert!(go_empty.calls.is_empty());
        assert_eq!(
            encode_hex_lower(bits.as_bytes()),
            go_empty.value.as_str().unwrap()
        );

        let addrs = vec![
            sample_simnet_addr(1),
            sample_simnet_addr(2),
            sample_simnet_addr(3),
        ];
        let addr_strs: Vec<String> = addrs.iter().map(ToString::to_string).collect();
        let replies = vec![ScriptedReply::ok(r#""05""#)]; // bits 0 and 2 set
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "UsedAddresses", "addrs": addr_strs, "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let bits = rpc.used_addresses(&ctx, &addrs).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(
            encode_hex_lower(bits.as_bytes()),
            go.value.as_str().unwrap()
        );
        assert_eq!(bits.to_bools(3), vec![true, false, true]);

        let bad_replies = vec![ScriptedReply::ok(r#""zz""#)];
        let go_bad = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "UsedAddresses", "addrs": addr_strs, "replies": bad_replies }),
        );
        let rpc_bad = Rpc::new(MockCaller::new(bad_replies));
        let err = rpc_bad.used_addresses(&ctx, &addrs).unwrap_err();
        assert_eq!(err_outer_op(&err), go_bad.outer_op);
        assert_eq!(err.is_kind(Kind::Encoding), go_bad.is_encoding);
        assert!(go_bad.is_encoding);
    }

    // --- ExistsLiveTickets (empty still sends [[]], non-empty) ---
    {
        let replies = vec![ScriptedReply::ok(r#""""#)];
        let go_empty = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "ExistsLiveTickets", "hashes": [], "replies": replies }),
        );
        let rpc_empty = Rpc::new(MockCaller::new(replies));
        let bits = rpc_empty.exists_live_tickets(&ctx, &[]).unwrap();
        assert_eq!(rpc_empty.caller().recorded_calls(), go_empty.calls);
        assert_eq!(go_empty.calls.len(), 1);
        assert_eq!(go_empty.calls[0].params, vec!["[]"]);
        assert_eq!(
            encode_hex_lower(bits.as_bytes()),
            go_empty.value.as_str().unwrap()
        );

        let hs = vec![sample_hash(1), sample_hash(2)];
        let h_strs: Vec<String> = hs.iter().map(ToString::to_string).collect();
        let replies = vec![ScriptedReply::ok(r#""02""#)];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "ExistsLiveTickets", "hashes": h_strs, "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let bits = rpc.exists_live_tickets(&ctx, &hs).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(
            encode_hex_lower(bits.as_bytes()),
            go.value.as_str().unwrap()
        );
        assert_eq!(bits.to_bools(2), vec![false, true]);
    }

    // --- MempoolCount ---
    {
        let replies = vec![ScriptedReply::ok(r#"["aa","bb","cc"]"#)];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "MempoolCount", "kind": "tickets", "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let n = rpc.mempool_count(&ctx, "tickets").unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(json!(n), go.value);
    }

    // --- GetMempoolTSpends ---
    {
        let tx0 = sample_tx(10);
        let tx1 = sample_tx(20);
        let h0 = tx0.tx_hash().to_string();
        let h1 = tx1.tx_hash().to_string();
        let replies = vec![
            ScriptedReply::ok(&format!(r#"["{h0}","{h1}"]"#)),
            ScriptedReply::ok(&format!(r#""{}""#, encode_hex_lower(&tx0.serialize()))),
            ScriptedReply::ok(&format!(r#""{}""#, encode_hex_lower(&tx1.serialize()))),
        ];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "GetMempoolTSpends", "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let got = rpc.get_mempool_tspends(&ctx).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        let got_hex: Vec<String> = got
            .iter()
            .map(|t| encode_hex_lower(&t.serialize()))
            .collect();
        assert_eq!(json!(got_hex), go.value);
    }

    // --- PublishTransaction (success, duplicate -40 -> ok, other error -> err) ---
    {
        let tx = sample_tx(77);
        let tx_hex = encode_hex_lower(&tx.serialize());
        for replies in [
            vec![ScriptedReply::ok(&format!(r#""{}""#, tx.tx_hash()))],
            vec![ScriptedReply::rpc_err(CODE_DUPLICATE_TX, "duplicate tx")],
            vec![ScriptedReply::rpc_err(-26, "rejected")],
        ] {
            let go = go_call(
                &mut oracle,
                &json!({ "op": "dcrd.call", "method": "PublishTransaction", "txs_hex": [tx_hex], "replies": replies }),
            );
            let rpc = Rpc::new(MockCaller::new(replies));
            let res = rpc.publish_transaction(&ctx, &tx);
            assert_eq!(rpc.caller().recorded_calls(), go.calls);
            assert_eq!(res.is_err(), go.err.is_some());
            if let Err(err) = res {
                assert_eq!(err_outer_op(&err), go.outer_op);
            }
        }
    }

    // --- PublishTransactions (attempts all even when first fails; ignores -40) ---
    {
        let txs = vec![sample_tx(1), sample_tx(2), sample_tx(3)];
        let hexes: Vec<String> = txs
            .iter()
            .map(|t| encode_hex_lower(&t.serialize()))
            .collect();
        let replies = vec![
            ScriptedReply::rpc_err(-1, "first boom"),
            ScriptedReply::rpc_err(CODE_DUPLICATE_TX, "dup"),
            ScriptedReply::ok(r#""ok""#),
        ];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "PublishTransactions", "txs_hex": hexes, "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let err = rpc.publish_transactions(&ctx, &txs).unwrap_err();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(go.calls.len(), 3, "every tx must be attempted");
        assert_eq!(err_outer_op(&err), go.outer_op);
        assert!(err.to_string().contains("first boom"));
    }

    // --- PublishMixMessages, MixMessage, MixPairRequests ---
    {
        let pr = sample_mix_pair_req(500);
        let cf = sample_mix_confirm(3);
        let m0 = MixMessage::PairReq(pr.clone());
        let m1 = MixMessage::Confirm(cf.clone());
        let p0_hex = encode_hex_lower(&m0.encode_payload().unwrap());
        let p1_hex = encode_hex_lower(&m1.encode_payload().unwrap());

        let replies = vec![ScriptedReply::ok("null"), ScriptedReply::ok("null")];
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "PublishMixMessages",
                "mix_cmds": [m0.command(), m1.command()],
                "mix_payloads": [p0_hex, p1_hex],
                "replies": replies
            }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        rpc.publish_mix_messages(&ctx, &[m0.clone(), m1.clone()])
            .unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert!(go.err.is_none());

        // MixMessage valid
        let mh = sample_hash(0x99);
        let replies = vec![ScriptedReply::ok(&format!(
            r#"{{"type":"mixconfirm","message":"{p1_hex}"}}"#
        ))];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "MixMessage", "hash": mh.to_string(), "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let got = rpc.mix_message(&ctx, &mh).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(got.command(), go.value["command"].as_str().unwrap());
        assert_eq!(
            encode_hex_lower(&got.encode_payload().unwrap()),
            go.value["payload"].as_str().unwrap()
        );

        // MixMessage unrecognized type
        let bad_ty = vec![ScriptedReply::ok(r#"{"type":"bogus","message":""}"#)];
        let go_bt = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "MixMessage", "hash": mh.to_string(), "replies": bad_ty }),
        );
        let rpc_bt = Rpc::new(MockCaller::new(bad_ty));
        let err = rpc_bt.mix_message(&ctx, &mh).unwrap_err();
        assert_eq!(err_outer_op(&err), go_bt.outer_op);
        assert!(err.to_string().contains("unrecognized mixing message type"));

        // MixMessage Q9 null pinning: Go panics, Rust returns Kind::Encoding (OQ3 (a)).
        let null_rep = vec![ScriptedReply::ok("null")];
        let go_null = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "MixMessage", "hash": mh.to_string(), "replies": null_rep }),
        );
        assert!(
            go_null.panicked,
            "Go panics on null getmixmessage reply (Q9)"
        );
        let rpc_null = Rpc::new(MockCaller::new(null_rep));
        let err = rpc_null.mix_message(&ctx, &mh).unwrap_err();
        assert!(err.is_kind(Kind::Encoding));

        // MixPairRequests
        let replies = vec![ScriptedReply::ok(&format!(r#"["{p0_hex}"]"#))];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "MixPairRequests", "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let got = rpc.mix_pair_requests(&ctx).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(got, vec![pr]);
    }

    // --- Blocks ---
    {
        let b0 = sample_block(1);
        let b1 = sample_block(2);
        let h0 = b0.block_hash();
        let h1 = b1.block_hash();
        let mut by_key = HashMap::new();
        by_key.insert(
            format!(r#"getblock:"{h0}""#),
            ScriptedReply::ok(&format!(r#""{}""#, encode_hex_lower(&b0.serialize()))),
        );
        by_key.insert(
            format!(r#"getblock:"{h1}""#),
            ScriptedReply::ok(&format!(r#""{}""#, encode_hex_lower(&b1.serialize()))),
        );
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Blocks",
                "hashes": [h0.to_string(), h1.to_string()],
                "replies_by_key": by_key
            }),
        );
        let rpc = Rpc::new(MockCaller::with_by_key(by_key));
        let got = rpc.blocks(&ctx, &[h0, h1]).unwrap();
        let got_hex: Vec<String> = got
            .iter()
            .map(|b| encode_hex_lower(&b.serialize()))
            .collect();
        assert_eq!(json!(got_hex), go.value);
    }

    // --- CFilterV2 & CFiltersV2 (valid, partial failure, Q9 missing data) ---
    {
        let f0 = sample_filter(0x11);
        let f1 = sample_filter(0x22);
        let h0 = sample_hash(0x31);
        let h1 = sample_hash(0x32);
        let p0 = sample_hash(0xa1);
        let p1 = sample_hash(0xa2);

        let reply0 = ScriptedReply::ok(&format!(
            r#"{{"blockhash":"{h0}","data":"{}","proofindex":3,"proofhashes":["{p0}","{p1}"]}}"#,
            encode_hex_lower(f0.bytes())
        ));
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "CFilterV2", "hash": h0.to_string(), "replies": [reply0.clone()] }),
        );
        let rpc = Rpc::new(MockCaller::new(vec![reply0.clone()]));
        let fp = rpc.cfilter_v2(&ctx, &h0).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(
            encode_hex_lower(fp.filter.bytes()),
            go.value["filter_hex"].as_str().unwrap()
        );
        assert_eq!(
            u64::from(fp.proof_index),
            go.value["proof_index"].as_u64().unwrap()
        );
        assert_eq!(fp.proof, vec![p0, p1]);

        // Q9 missing data: Go panics, Rust returns Kind::Encoding (OQ3 (a)).
        let missing = vec![ScriptedReply::ok(r#"{"proofindex":0}"#)];
        let go_miss = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "CFilterV2", "hash": h0.to_string(), "replies": missing }),
        );
        assert!(go_miss.panicked, "Go panics on missing cfilterv2 data (Q9)");
        let rpc_miss = Rpc::new(MockCaller::new(missing));
        let err = rpc_miss.cfilter_v2(&ctx, &h0).unwrap_err();
        assert!(err.is_kind(Kind::Encoding));
        assert_eq!(err_outer_op(&err), format!("dcrd.CFilterV2({h0})"));

        // CFiltersV2 partial failure
        let mut by_key = HashMap::new();
        by_key.insert(format!(r#"getcfilterv2:"{h0}""#), reply0);
        by_key.insert(
            format!(r#"getcfilterv2:"{h1}""#),
            ScriptedReply::rpc_err(-5, "missing filter"),
        );
        let go_p = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "CFiltersV2",
                "hashes": [h0.to_string(), h1.to_string()],
                "replies_by_key": by_key
            }),
        );
        let rpc_p = Rpc::new(MockCaller::with_by_key(by_key));
        let (partial, err) = rpc_p.cfilters_v2_partial(&ctx, &[h0, h1]);
        assert!(partial[0].is_some());
        assert!(partial[1].is_none());
        let err = err.expect("partial error");
        assert_eq!(err_outer_op(&err), go_p.outer_op);
        assert_eq!(go_p.outer_op, format!("dcrd.CFiltersV2({h1})"));
        assert_eq!(f1.n(), f1.n()); // keep f1 used cleanly
    }

    // --- Headers (normal, nil locators, {}, Q46 {"headers":null}) ---
    {
        let hdr0 = sample_header(100, 1);
        let hdr1 = sample_header(101, 2);
        let loc = vec![sample_hash(0x55)];
        let stop = Hash::default();
        let replies = vec![ScriptedReply::ok(&format!(
            r#"{{"headers":["{}","{}"]}}"#,
            encode_hex_lower(&hdr0.serialize()),
            encode_hex_lower(&hdr1.serialize()),
        ))];
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Headers",
                "hashes": [loc[0].to_string()],
                "hash_stop": stop.to_string(),
                "replies": replies
            }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let got = rpc.headers(&ctx, &loc, &stop).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(got, vec![hdr0, hdr1]);

        // nil locators -> null first param, empty {} reply -> empty vec
        let empty_rep = vec![ScriptedReply::ok("{}")];
        let go_nil = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Headers",
                "nil_hashes": true,
                "hash_stop": stop.to_string(),
                "replies": empty_rep
            }),
        );
        let rpc_nil = Rpc::new(MockCaller::new(empty_rep));
        let got_nil = rpc_nil.headers_opt(&ctx, None, &stop).unwrap();
        assert_eq!(rpc_nil.caller().recorded_calls(), go_nil.calls);
        assert_eq!(go_nil.calls[0].params[0], "null");
        assert!(got_nil.is_empty());

        // Q46 {"headers":null}: Go panics, Rust returns Kind::Encoding (OQ3 (a)).
        let null_hdrs = vec![ScriptedReply::ok(r#"{"headers":null}"#)];
        let go_q46 = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Headers",
                "hashes": [],
                "hash_stop": stop.to_string(),
                "replies": null_hdrs
            }),
        );
        assert!(go_q46.panicked, "Go panics on {{\"headers\":null}} (Q46)");
        let rpc_q46 = Rpc::new(MockCaller::new(null_hdrs));
        let err = rpc_q46.headers(&ctx, &[], &stop).unwrap_err();
        assert!(err.is_kind(Kind::Encoding));
    }

    // --- LoadTxFilter ---
    {
        let addrs = vec![sample_simnet_addr(9)];
        let ops = vec![OutPoint {
            hash: sample_hash(0xee),
            index: 2,
            tree: 1,
        }];
        let replies = vec![ScriptedReply::ok("null")];
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "LoadTxFilter",
                "reload": true,
                "addrs": [addrs[0].to_string()],
                "outpoints": [{"hash": ops[0].hash.to_string(), "index": 2, "tree": 1}],
                "replies": replies
            }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        rpc.load_tx_filter(&ctx, true, &addrs, &ops).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);

        // Empty slices must serialize as [], never null.
        let replies = vec![ScriptedReply::ok("null")];
        let go_e = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "LoadTxFilter",
                "reload": false,
                "addrs": [],
                "outpoints": [],
                "replies": replies
            }),
        );
        let rpc_e = Rpc::new(MockCaller::new(replies));
        rpc_e.load_tx_filter(&ctx, false, &[], &[]).unwrap();
        assert_eq!(rpc_e.caller().recorded_calls(), go_e.calls);
        assert_eq!(go_e.calls[0].params, vec!["false", "[]", "[]"]);
    }

    // --- Rescan (multi-block, empty txs, save error unwrapped, bad 2nd block keeps 1st save) ---
    {
        let b0 = sample_hash(0x61);
        let b1 = sample_hash(0x62);
        let tx0 = sample_tx(100);
        let tx0_hex = encode_hex_lower(&tx0.serialize());
        let reply_json = format!(
            r#"{{"discovereddata":[{{"hash":"{b0}","transactions":["{tx0_hex}"]}},{{"hash":"{b1}","transactions":null}}]}}"#
        );
        let replies = vec![ScriptedReply::ok(&reply_json)];
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Rescan",
                "hashes": [b0.to_string(), b1.to_string()],
                "replies": replies
            }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let mut saved = Vec::new();
        rpc.rescan(&ctx, &[b0, b1], |h, txs| {
            let hexes: Vec<String> = txs
                .iter()
                .map(|t| encode_hex_lower(&t.serialize()))
                .collect();
            saved.push(json!({"hash": h.to_string(), "txs": hexes}));
            Ok(())
        })
        .unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(json!(saved), go.value);

        // Save error returned unwrapped (outer_op == "")
        let replies = vec![ScriptedReply::ok(&reply_json)];
        let go_se = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "Rescan",
                "hashes": [b0.to_string(), b1.to_string()],
                "save_fail_at": 2,
                "replies": replies
            }),
        );
        let rpc_se = Rpc::new(MockCaller::new(replies));
        let mut count = 0;
        let err = rpc_se
            .rescan(&ctx, &[b0, b1], |_, _| {
                count += 1;
                if count == 2 {
                    return Err(AnyError::new("save callback failed"));
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err_outer_op(&err), go_se.outer_op);
        assert!(go_se.outer_op.is_empty());
    }

    // --- StakeDifficulty (OQ4 (a): Go & Rust both return 0 on dcrd's {"current","next"}) ---
    {
        for body in [
            r#"{"current":12.5,"next":13.25}"#,
            r#"{"nextstakedifficulty":12.5}"#,
        ] {
            let replies = vec![ScriptedReply::ok(body)];
            let go = go_call(
                &mut oracle,
                &json!({ "op": "dcrd.call", "method": "StakeDifficulty", "replies": replies }),
            );
            let rpc = Rpc::new(MockCaller::new(replies));
            let amt = rpc.stake_difficulty(&ctx).unwrap();
            assert_eq!(rpc.caller().recorded_calls(), go.calls);
            assert_eq!(amt.0, go.value.as_i64().unwrap());
        }
    }

    // --- GetBlockchainInfo (full reply + Q9 null pinning) ---
    {
        let body = r#"{
            "chain":"simnet","blocks":123,"headers":123,"syncheight":123,
            "bestblockhash":"0000000000000000000000000000000000000000000000000000000000000001",
            "difficulty":1,"difficultyratio":1.0,"verificationprogress":1.0,
            "chainwork":"00ff","initialblockdownload":false,"maxblocksize":393216,
            "deployments":{"changesubsidysplitr2":{"status":"active","since":64,"starttime":0,"expiretime":99999}}
        }"#;
        let replies = vec![ScriptedReply::ok(body)];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "GetBlockchainInfo", "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let info = rpc.get_blockchain_info(&ctx).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(info.chain, go.value["chain"].as_str().unwrap());
        assert_eq!(info.blocks, go.value["blocks"].as_i64().unwrap());
        assert_eq!(info.headers, go.value["headers"].as_i64().unwrap());
        assert_eq!(info.deployments["changesubsidysplitr2"].status, "active");
        assert_eq!(info.deployments["changesubsidysplitr2"].since, 64);

        // Q9 null: Go returns nil pointer, Rust returns Kind::Encoding (OQ3 (a)).
        let null_rep = vec![ScriptedReply::ok("null")];
        let go_null = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "GetBlockchainInfo", "replies": null_rep }),
        );
        assert!(go_null.value.is_null() && go_null.err.is_none());
        let rpc_null = Rpc::new(MockCaller::new(null_rep));
        assert!(
            rpc_null
                .get_blockchain_info(&ctx)
                .unwrap_err()
                .is_kind(Kind::Encoding)
        );
    }

    // --- GetTxOut (present + null -> None) ---
    {
        let h = sample_hash(0x88);
        let body = r#"{
            "bestblock":"0000000000000000000000000000000000000000000000000000000000000002",
            "confirmations":5,"value":1.25,"coinbase":false,
            "scriptPubKey":{"asm":"OP_DUP","hex":"76","reqSigs":1,"type":"pubkeyhash","addresses":["Ss1"],"commitamt":0.5,"version":0}
        }"#;
        let replies = vec![ScriptedReply::ok(body)];
        let go = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "GetTxOut",
                "hash": h.to_string(),
                "index": 1,
                "tree": 0,
                "include_mempool": true,
                "replies": replies
            }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let out = rpc.get_tx_out(&ctx, &h, 1, 0, true).unwrap().expect("some");
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(
            out.confirmations,
            go.value["confirmations"].as_i64().unwrap()
        );
        assert_eq!(out.script_pub_key.commitamt, Some(0.5));

        let null_rep = vec![ScriptedReply::ok("null")];
        let go_null = go_call(
            &mut oracle,
            &json!({
                "op": "dcrd.call",
                "method": "GetTxOut",
                "hash": h.to_string(),
                "index": 1,
                "tree": 0,
                "include_mempool": false,
                "replies": null_rep
            }),
        );
        let rpc_null = Rpc::new(MockCaller::new(null_rep));
        assert!(
            rpc_null
                .get_tx_out(&ctx, &h, 1, 0, false)
                .unwrap()
                .is_none()
        );
        assert!(go_null.value.is_null() && go_null.err.is_none());
    }

    // --- GetConfirmationHeight (present, absent -> 0, error -> Op("dcrd.GetRawTransaction")) ---
    {
        let h = sample_hash(0x42);
        let replies = vec![ScriptedReply::ok(r#"{"blockheight":777}"#)];
        let go = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "GetConfirmationHeight", "hash": h.to_string(), "replies": replies }),
        );
        let rpc = Rpc::new(MockCaller::new(replies));
        let bh = rpc.get_confirmation_height(&ctx, &h).unwrap();
        assert_eq!(rpc.caller().recorded_calls(), go.calls);
        assert_eq!(i64::from(bh), go.value.as_i64().unwrap());

        let err_rep = vec![ScriptedReply::absent()];
        let go_e = go_call(
            &mut oracle,
            &json!({ "op": "dcrd.call", "method": "GetConfirmationHeight", "hash": h.to_string(), "replies": err_rep }),
        );
        let rpc_e = Rpc::new(MockCaller::new(err_rep));
        let err = rpc_e.get_confirmation_height(&ctx, &h).unwrap_err();
        assert_eq!(err_outer_op(&err), go_e.outer_op);
        assert_eq!(go_e.outer_op, "dcrd.GetRawTransaction");
    }
}

// -----------------------------------------------------------------------------
// 2. Notification decoders differential against Go dcrd notifications
// -----------------------------------------------------------------------------

#[test]
fn notifications_match_go_dcrd_client() {
    let Some(mut oracle) = oracle_or_skip("dcrdclient") else {
        return;
    };

    // --- WinningTickets ---
    let blk = sample_hash(0xaa);
    let w0 = sample_hash(0x01);
    let w2 = sample_hash(0x02);
    let w10 = sample_hash(0x0a);
    let params_str = format!(r#"["{blk}",55,{{"10":"{w10}","2":"{w2}","0":"{w0}"}}]"#);
    let go = go_ntfn(&mut oracle, "WinningTickets", Some(&params_str));
    let raw = RawValue::from_string(params_str).unwrap();
    let rs = winning_tickets(Some(&raw)).unwrap();
    assert_eq!(rs.block.to_string(), go.value["block"].as_str().unwrap());
    assert_eq!(i64::from(rs.height), go.value["height"].as_i64().unwrap());
    let go_set: BTreeSet<String> = go.value["winners"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let rs_set: BTreeSet<String> = rs.winners.iter().map(ToString::to_string).collect();
    assert_eq!(rs_set, go_set);
    // OQ3 (a) deterministic numeric key order in Rust:
    assert_eq!(rs.winners, vec![w0, w2, w10]);

    // Q9 null block hash in WinningTickets: Go panics, Rust returns Kind::Encoding.
    let go_q9 = go_ntfn(&mut oracle, "WinningTickets", Some("[null,1,{}]"));
    assert!(
        go_q9.panicked,
        "Go panics on null winningtickets block hash (Q9)"
    );
    let raw_q9 = RawValue::from_string("[null,1,{}]".to_string()).unwrap();
    assert!(
        winning_tickets(Some(&raw_q9))
            .unwrap_err()
            .is_kind(Kind::Encoding)
    );

    // --- BlockConnected (with txs, with null txs, with null params, extra elements) ---
    let hdr = sample_header(90, 9);
    let tx = sample_tx(90);
    let hdr_hex = encode_hex_lower(&hdr.serialize());
    let tx_hex = encode_hex_lower(&tx.serialize());
    for p in [
        format!(r#"["{hdr_hex}",["{tx_hex}"]]"#),
        format!(r#"["{hdr_hex}",null]"#),
        format!(r#"["{hdr_hex}",[],123,"extra"]"#),
        format!(r#"["{hdr_hex}"]"#),
    ] {
        let go = go_ntfn(&mut oracle, "BlockConnected", Some(&p));
        let raw = RawValue::from_string(p).unwrap();
        let rs = block_connected(Some(&raw)).unwrap();
        assert_eq!(
            encode_hex_lower(&rs.header.serialize()),
            go.value["header"].as_str().unwrap()
        );
        match (&rs.relevant, &go.value["relevant"]) {
            (None, Value::Null) => {}
            (Some(txs), Value::Array(arr)) => {
                let got_hex: Vec<String> = txs
                    .iter()
                    .map(|t| encode_hex_lower(&t.serialize()))
                    .collect();
                let exp_hex: Vec<String> = arr
                    .iter()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect();
                assert_eq!(got_hex, exp_hex);
            }
            other => panic!("mismatch: {other:?}"),
        }
    }
    // null params: Go returns zero-value wire.BlockHeader (whose zero time.Time{} serializes
    // timestamp as uint32(-62135596800) = 0x886e0900); Rust returns timestamp = 0, no error.
    let go_null_bc = go_ntfn(&mut oracle, "BlockConnected", Some("null"));
    assert!(go_null_bc.err.is_none());
    let rs_null_bc =
        block_connected(Some(&RawValue::from_string("null".to_string()).unwrap())).unwrap();
    assert_eq!(rs_null_bc.header.height, 0);
    assert!(rs_null_bc.relevant.is_none());

    // --- RelevantTxAccepted & TSpend (valid + trailing hex + bad) ---
    let tx_trail = format!("{tx_hex}deadbeef");
    for method in ["RelevantTxAccepted", "TSpend"] {
        let p = format!(r#"["{tx_trail}"]"#);
        let go = go_ntfn(&mut oracle, method, Some(&p));
        let raw = RawValue::from_string(p).unwrap();
        let rs = if method == "TSpend" {
            tspend(Some(&raw)).unwrap()
        } else {
            relevant_tx_accepted(Some(&raw)).unwrap()
        };
        assert_eq!(
            encode_hex_lower(&rs.serialize()),
            go.value.as_str().unwrap()
        );

        // Absent params -> Kind::Encoding on both sides
        let go_abs = go_ntfn(&mut oracle, method, None);
        assert!(go_abs.is_encoding);
        let rs_abs = if method == "TSpend" {
            tspend(None)
        } else {
            relevant_tx_accepted(None)
        };
        assert!(rs_abs.unwrap_err().is_kind(Kind::Encoding));
    }

    // --- MixMessage ---
    let cf = MixMessage::Confirm(sample_mix_confirm(7));
    let cf_hex = encode_hex_lower(&cf.encode_payload().unwrap());
    let p_mix = format!(r#"["mixconfirm","{cf_hex}"]"#);
    let go = go_ntfn(&mut oracle, "MixMessage", Some(&p_mix));
    let raw = RawValue::from_string(p_mix).unwrap();
    let rs = mix_message(Some(&raw)).unwrap();
    assert_eq!(rs.command(), go.value["command"].as_str().unwrap());
    assert_eq!(
        encode_hex_lower(&rs.encode_payload().unwrap()),
        go.value["payload"].as_str().unwrap()
    );

    let go_bad_mix = go_ntfn(&mut oracle, "MixMessage", Some(r#"["unknown","00"]"#));
    let raw_bad_mix = RawValue::from_string(r#"["unknown","00"]"#.to_string()).unwrap();
    let rs_bad_mix = mix_message(Some(&raw_bad_mix)).unwrap_err();
    assert_eq!(
        rs_bad_mix.to_string(),
        go_bad_mix.err.unwrap()["message"].as_str().unwrap()
    );
}

// -----------------------------------------------------------------------------
// 3. End-to-end live WebSocket interop via purse_wsrpc::Client + Go wsrpc server
// -----------------------------------------------------------------------------

#[test]
fn live_wsrpc_pipelined_cfilters_blocks_and_duplicate_tx() {
    let Some(mut oracle) = oracle_or_skip("dcrdclient") else {
        return;
    };

    // Script replies on Go's live gorilla/websocket server for 64 pipelined
    // getcfilterv2 requests + 16 pipelined getblock requests + duplicate
    // sendrawtransaction (-40) + getstakedifficulty.
    let f = sample_filter(0x5a);
    let f_hex = encode_hex_lower(f.bytes());
    let blk = sample_block(42);
    let blk_hex = encode_hex_lower(&blk.serialize());
    let mut script: BTreeMap<String, ScriptedReply> = BTreeMap::new();
    script.insert(
        "getcfilterv2".to_string(),
        ScriptedReply::ok(&format!(
            r#"{{"blockhash":"{}","data":"{f_hex}","proofindex":0,"proofhashes":[]}}"#,
            sample_hash(1)
        )),
    );
    script.insert(
        "getblock".to_string(),
        ScriptedReply::ok(&format!(r#""{blk_hex}""#)),
    );
    script.insert(
        "sendrawtransaction".to_string(),
        ScriptedReply::rpc_err(CODE_DUPLICATE_TX, "already in mempool"),
    );
    script.insert(
        "getstakedifficulty".to_string(),
        ScriptedReply::ok(r#"{"current":10.0,"next":11.0}"#),
    );

    #[derive(Deserialize)]
    struct StartResp {
        addr: String,
    }
    let start: StartResp = serde_json::from_value(oracle.call(
        "dcrd.start_server",
        json!({
            "user": "u",
            "pass": "p",
            "script": script,
        }),
    ))
    .expect("decode StartResp");

    let ctx = Ctx::background();
    let client = Arc::new(
        dial(
            &ctx,
            &format!("ws://{}/ws", start.addr),
            DialOptions::default()
                .with_basic_auth("u", "p")
                .without_pong_deadline(),
        )
        .expect("dial live Go dcrdclient server"),
    );
    let rpc = Rpc::new(Arc::clone(&client));

    // 64 pipelined concurrent getcfilterv2 calls on 1 websocket (no thread-per-call).
    let hashes: Vec<Hash> = (0u8..64).map(sample_hash).collect();
    let fps = rpc
        .cfilters_v2(&ctx, &hashes)
        .expect("64 pipelined cfilters_v2");
    assert_eq!(fps.len(), 64);
    for fp in &fps {
        assert_eq!(fp.filter.bytes(), f.bytes());
    }

    // 16 pipelined concurrent getblock calls on 1 websocket.
    let blks = rpc
        .blocks(&ctx, &hashes[..16])
        .expect("16 pipelined blocks");
    assert_eq!(blks.len(), 16);
    for b in &blks {
        assert_eq!(b.serialize(), blk.serialize());
    }

    // Duplicate tx (-40) returns Ok(()) over real wsrpc RpcError downcast.
    rpc.publish_transaction(&ctx, &sample_tx(1))
        .expect("duplicate -40 treated as success");

    // OQ4 (a) StakeDifficulty returns 0 atoms on dcrd's {"current","next"}.
    let sdiff = rpc.stake_difficulty(&ctx).expect("stake_difficulty");
    assert_eq!(sdiff.0, 0);

    client.close_and_wait();
    let _: Value = oracle.call("dcrd.stop_server", json!({}));
}
