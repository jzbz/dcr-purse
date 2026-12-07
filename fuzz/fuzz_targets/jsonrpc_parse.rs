// SPDX-License-Identifier: ISC
//! JSON-RPC 1.0/2.0 request parser and typed parameter unmarshaler fuzz target:
//! exercises `purse_jsonrpc::parse_raw_request`, `marshal_rpc_response`,
//! `marshal_bare_response`, and `dcroxide_dcrjson::parse_params` across every
//! registered wallet, shared `dcrd`, WebSocket, and extension command in
//! `purse_rpctypes::wallet_registry_with_extensions()`.
//!
//! Nothing may panic on arbitrary bytes, invalid UTF-8, partial/non-ASCII
//! `\u` escapes, deeply nested JSON, extreme numbers, invalid `id` types, or
//! malformed method parameter arrays.

#![no_main]

use std::sync::OnceLock;

use dcroxide_dcrjson::{RPCError, Registry, RpcId, parse_params};
use libfuzzer_sys::fuzz_target;
use purse_jsonrpc::json_wire::{
    is_valid_rpc_id, marshal_bare_response, marshal_rpc_response, parse_raw_request,
};
use purse_rpctypes::{METHOD_TYPE_NAME, method, wallet_registry_with_extensions};

static REGISTRY_AND_METHODS: OnceLock<(Registry, Vec<String>)> = OnceLock::new();

fn registry_and_methods() -> &'static (Registry, Vec<String>) {
    REGISTRY_AND_METHODS.get_or_init(|| {
        let reg = wallet_registry_with_extensions();
        let mut names: Vec<String> = reg.registered_methods(METHOD_TYPE_NAME);
        names.sort();
        names.dedup();
        (reg, names)
    })
}

fuzz_target!(|data: &[u8]| {
    let (reg, methods) = registry_and_methods();

    // 1. Feed raw bytes directly to the zero-serde JSON-RPC request parser.
    match parse_raw_request(data) {
        Ok(req) => {
            let param_refs: Vec<&str> = req.params.iter().map(String::as_str).collect();
            let _ = parse_params(reg, &method(&req.method), &param_refs);

            // Also test parameter unmarshaling against a fuzzer-chosen registered
            // method so structured params reach every command's GoType decoder.
            if let Some(&first) = data.first()
                && !methods.is_empty()
            {
                let chosen = &methods[usize::from(first) % methods.len()];
                let _ = parse_params(reg, &method(chosen), &param_refs);
            }

            let id = if is_valid_rpc_id(&req.id) {
                &req.id
            } else {
                &RpcId::Null
            };
            let _ = marshal_rpc_response(&req.jsonrpc, id, Some("null"), None);
            let _ = marshal_bare_response(id, Some("null"), None);
        }
        Err(err) => {
            let id = if is_valid_rpc_id(&err.id) {
                &err.id
            } else {
                &RpcId::Null
            };
            let rpc_err = RPCError::new(-32700, &err.message);
            let _ = marshal_rpc_response(&err.jsonrpc, id, None, Some(&rpc_err));
            let _ = marshal_bare_response(id, None, Some(&rpc_err));
        }
    }

    // 2. Also treat the input (after a 1-byte method selector) as a raw JSON
    //    params array so libFuzzer mutates typed parameter payloads directly.
    if let Some((&sel, rest)) = data.split_first()
        && !methods.is_empty()
        && let Ok(rest_str) = std::str::from_utf8(rest)
    {
        let chosen = &methods[usize::from(sel) % methods.len()];
        let wrapped =
            format!(r#"{{"jsonrpc":"1.0","id":1,"method":"{chosen}","params":{rest_str}}}"#);
        if let Ok(req) = parse_raw_request(wrapped.as_bytes()) {
            let param_refs: Vec<&str> = req.params.iter().map(String::as_str).collect();
            let _ = parse_params(reg, &method(chosen), &param_refs);
        }
    }
});
