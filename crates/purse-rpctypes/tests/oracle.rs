// SPDX-License-Identifier: ISC
//! Live differential tests comparing `purse-rpctypes` + `dcroxide-dcrjson`
//! against upstream `decred.org/dcrwallet/v5/rpc/jsonrpc/types` and
//! `github.com/decred/dcrd/dcrjson/v4` (`tools/oracle/cmd/rpctypes`).

use dcroxide_dcrjson::{
    Arg, GoType, GoValue, Kind, RpcId, gojson, marshal_cmd, new_cmd, parse_params,
};
use purse_rpctypes::help::{HELP_METHODS, generate_method_help, help_descs_en_us};
use purse_rpctypes::{METHOD_TYPE_NAME, method, wallet_registry};
use purse_testutil::serde_json::{self, Value, json};
use purse_testutil::{Oracle, oracle_or_skip};

fn oracle_call(oracle: &mut Oracle, req: Value) -> Value {
    oracle.call("call", req)
}

#[test]
fn registered_methods_flags_and_usages_match_go() {
    let Some(mut oracle) = oracle_or_skip("rpctypes") else {
        return;
    };
    let reg = wallet_registry();
    let resp = oracle_call(&mut oracle, json!({ "op": "registered" }));
    let go_list = resp["registered"].as_array().expect("registered array");

    let rust_methods = reg.registered_methods(METHOD_TYPE_NAME);
    let go_methods: Vec<String> = go_list
        .iter()
        .map(|entry| entry["method"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(rust_methods, go_methods, "registered method list mismatch");

    for entry in go_list {
        let m = entry["method"].as_str().unwrap();
        let go_flags = entry["flags"].as_u64().unwrap() as u32;
        let go_flags_str = entry["flags_str"].as_str().unwrap();
        let go_usage = entry["usage"].as_str().unwrap();

        let rust_flags = reg.method_usage_flags(&method(m)).unwrap();
        assert_eq!(rust_flags.0, go_flags, "flags bits mismatch for {m}");
        assert_eq!(
            rust_flags.to_string(),
            go_flags_str,
            "flags display mismatch for {m}"
        );

        let rust_usage = reg.method_usage_text(&method(m)).unwrap();
        assert_eq!(rust_usage, go_usage, "method_usage_text mismatch for {m}");
    }
}

#[test]
fn all_103_help_texts_match_go_byte_for_byte() {
    let Some(mut oracle) = oracle_or_skip("rpctypes") else {
        return;
    };
    let reg = wallet_registry();
    let descs = help_descs_en_us();
    let descs_json: serde_json::Map<String, Value> = descs
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let descs_val = Value::Object(descs_json);

    for &m in HELP_METHODS {
        let rust_help = generate_method_help(&reg, &descs, m)
            .unwrap_or_else(|e| panic!("rust generate_method_help({m}) failed: {e}"))
            .unwrap_or_else(|| panic!("rust missing help for {m}"));

        let go_resp = oracle_call(
            &mut oracle,
            json!({
                "op": "help",
                "method": m,
                "descs": descs_val,
            }),
        );
        assert!(
            go_resp["err_kind"].is_null(),
            "go GenerateHelp({m}) returned error: {go_resp}"
        );
        let go_help = go_resp["help"].as_str().unwrap();
        assert_eq!(
            rust_help, go_help,
            "GenerateHelp byte mismatch for method {m}"
        );
    }
}

/// Produce a valid JSON literal matching a `GoType` for exercising every
/// registered command through `parse_params`.
fn sample_json_for_type(typ: &GoType) -> String {
    let inner = if typ.kind() == Kind::Ptr {
        typ.elem()
    } else {
        typ
    };
    match inner.kind() {
        Kind::Bool => "true".to_string(),
        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int32 | Kind::Int64 => "7".to_string(),
        Kind::Uint | Kind::Uint8 | Kind::Uint16 | Kind::Uint32 | Kind::Uint64 => "7".to_string(),
        Kind::Float32 | Kind::Float64 => "1.25".to_string(),
        Kind::String => "\"sample\"".to_string(),
        Kind::Slice | Kind::Array => {
            format!("[{}]", sample_json_for_type(inner.elem()))
        }
        Kind::Map => {
            format!("{{\"k\":{}}}", sample_json_for_type(inner.elem()))
        }
        Kind::Struct => {
            let mut parts = Vec::new();
            for f in inner.fields() {
                let key = f
                    .json_tag
                    .as_deref()
                    .and_then(|t| t.split(',').next())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| f.name.to_lowercase());
                parts.push(format!("\"{key}\":{}", sample_json_for_type(&f.typ)));
            }
            format!("{{{}}}", parts.join(","))
        }
        other => panic!("unexpected field kind in command struct: {other:?}"),
    }
}

fn check_parse_matches_go(
    oracle: &mut Oracle,
    reg: &dcroxide_dcrjson::Registry,
    m: &str,
    params: &[String],
    label: &str,
) {
    let param_refs: Vec<&str> = params.iter().map(String::as_str).collect();
    let rust_res = parse_params(reg, &method(m), &param_refs);
    let go_resp = oracle_call(
        oracle,
        json!({
            "op": "parse",
            "method": m,
            "params": params,
        }),
    );

    match rust_res {
        Ok(cmd) => {
            assert!(
                go_resp["err_kind"].is_null(),
                "{label} ({m}): rust succeeded, go failed: {go_resp}"
            );
            let rust_marshaled = marshal_cmd(reg, "1.0", &RpcId::Int(1), &cmd).unwrap();
            let go_marshaled = go_resp["marshaled"].as_str().unwrap();
            assert_eq!(
                rust_marshaled, go_marshaled,
                "{label} ({m}): marshaled mismatch"
            );

            // Also compare the JSON serialization of the parsed command struct
            // (verifies optional fields, nil vs default values, and struct field values!).
            let rust_struct_json = gojson::encode(&cmd.cmd_type, &GoValue::Struct(cmd.fields));
            let go_struct_json = go_resp["struct_json"].as_str().unwrap();
            assert_eq!(
                rust_struct_json, go_struct_json,
                "{label} ({m}): parsed struct JSON mismatch"
            );
        }
        Err(rust_err) => {
            let go_kind = go_resp["err_kind"].as_str().unwrap_or_else(|| {
                panic!("{label} ({m}): rust failed ({rust_err}), go succeeded: {go_resp}")
            });
            let go_msg = go_resp["err_msg"].as_str().unwrap();
            assert_eq!(
                rust_err.kind.kind_name(),
                go_kind,
                "{label} ({m}): error kind mismatch"
            );
            // Note: Go 1.27.4 json v2 wording may differ slightly from dcroxide-dcrjson's
            // go1.26.2 syntax error wording (recorded in docs/SKEW.md); check exact wording
            // on ErrNumParams and dcrjson-authored type errors.
            if rust_err.kind == dcroxide_dcrjson::ErrorKind::NumParams
                || !go_msg.contains("failed to unmarshal:")
            {
                assert_eq!(
                    rust_err.description, go_msg,
                    "{label} ({m}): error description mismatch"
                );
            }
        }
    }
}

#[test]
fn parse_params_all_104_methods_min_max_and_errors_match_go() {
    let Some(mut oracle) = oracle_or_skip("rpctypes") else {
        return;
    };
    let reg = wallet_registry();
    let methods_list = reg.registered_methods(METHOD_TYPE_NAME);

    // Map method name -> command struct GoType by probing via parse_params with valid sample args
    // or by reflecting via wallet_registry's registered commands.
    let cmd_types: Vec<(&str, GoType)> = vec![
        (
            "abandontransaction",
            purse_rpctypes::methods::abandon_transaction_cmd(),
        ),
        (
            "accountaddressindex",
            purse_rpctypes::methods::account_address_index_cmd(),
        ),
        (
            "accountsyncaddressindex",
            purse_rpctypes::methods::account_sync_address_index_cmd(),
        ),
        (
            "accountunlocked",
            purse_rpctypes::methods::account_unlocked_cmd(),
        ),
        (
            "addmultisigaddress",
            purse_rpctypes::methods::add_multisig_address_cmd(),
        ),
        (
            "addtransaction",
            purse_rpctypes::methods::add_transaction_cmd(),
        ),
        ("auditreuse", purse_rpctypes::methods::audit_reuse_cmd()),
        ("authenticate", purse_rpctypes::methods::authenticate_cmd()),
        ("consolidate", purse_rpctypes::methods::consolidate_cmd()),
        (
            "createmultisig",
            purse_rpctypes::methods::create_multisig_cmd(),
        ),
        (
            "createnewaccount",
            purse_rpctypes::methods::create_new_account_cmd(),
        ),
        (
            "createrawtransaction",
            purse_rpctypes::methods::create_raw_transaction_cmd(),
        ),
        (
            "createsignature",
            purse_rpctypes::methods::create_signature_cmd(),
        ),
        ("debuglevel", purse_rpctypes::methods::debug_level_cmd()),
        (
            "disapprovepercent",
            purse_rpctypes::methods::disapprove_percent_cmd(),
        ),
        (
            "discoverusage",
            purse_rpctypes::methods::discover_usage_cmd(),
        ),
        ("dumpprivkey", purse_rpctypes::methods::dump_privkey_cmd()),
        (
            "fundrawtransaction",
            purse_rpctypes::methods::fund_raw_transaction_cmd(),
        ),
        ("getaccount", purse_rpctypes::methods::get_account_cmd()),
        (
            "getaccountaddress",
            purse_rpctypes::methods::get_account_address_cmd(),
        ),
        (
            "getaddressesbyaccount",
            purse_rpctypes::methods::get_addresses_by_account_cmd(),
        ),
        ("getbalance", purse_rpctypes::methods::get_balance_cmd()),
        (
            "getbestblock",
            purse_rpctypes::methods::get_best_block_cmd(),
        ),
        (
            "getbestblockhash",
            purse_rpctypes::methods::get_best_block_hash_cmd(),
        ),
        ("getblock", purse_rpctypes::methods::get_block_cmd()),
        (
            "getblockcount",
            purse_rpctypes::methods::get_block_count_cmd(),
        ),
        (
            "getblockhash",
            purse_rpctypes::methods::get_block_hash_cmd(),
        ),
        (
            "getblockheader",
            purse_rpctypes::methods::get_block_header_cmd(),
        ),
        (
            "getcfilterv2",
            purse_rpctypes::methods::get_cfilter_v2_cmd(),
        ),
        (
            "getcoinjoinsbyacct",
            purse_rpctypes::methods::get_coinjoins_by_acct_cmd(),
        ),
        (
            "getcurrentnet",
            purse_rpctypes::methods::get_current_net_cmd(),
        ),
        ("getinfo", purse_rpctypes::methods::get_info_cmd()),
        (
            "getmasterpubkey",
            purse_rpctypes::methods::get_master_pubkey_cmd(),
        ),
        (
            "getmultisigoutinfo",
            purse_rpctypes::methods::get_multisig_out_info_cmd(),
        ),
        (
            "getnewaddress",
            purse_rpctypes::methods::get_new_address_cmd(),
        ),
        ("getpeerinfo", purse_rpctypes::methods::get_peer_info_cmd()),
        (
            "getrawchangeaddress",
            purse_rpctypes::methods::get_raw_change_address_cmd(),
        ),
        (
            "getreceivedbyaccount",
            purse_rpctypes::methods::get_received_by_account_cmd(),
        ),
        (
            "getreceivedbyaddress",
            purse_rpctypes::methods::get_received_by_address_cmd(),
        ),
        (
            "getstakeinfo",
            purse_rpctypes::methods::get_stake_info_cmd(),
        ),
        ("gettickets", purse_rpctypes::methods::get_tickets_cmd()),
        (
            "gettransaction",
            purse_rpctypes::methods::get_transaction_cmd(),
        ),
        ("gettxout", purse_rpctypes::methods::get_tx_out_cmd()),
        (
            "getunconfirmedbalance",
            purse_rpctypes::methods::get_unconfirmed_balance_cmd(),
        ),
        (
            "getvotechoices",
            purse_rpctypes::methods::get_vote_choices_cmd(),
        ),
        (
            "getwalletfee",
            purse_rpctypes::methods::get_wallet_fee_cmd(),
        ),
        ("help", purse_rpctypes::methods::help_cmd()),
        (
            "importcfiltersv2",
            purse_rpctypes::methods::import_cfilters_v2_cmd(),
        ),
        (
            "importprivkey",
            purse_rpctypes::methods::import_privkey_cmd(),
        ),
        ("importpubkey", purse_rpctypes::methods::import_pubkey_cmd()),
        ("importscript", purse_rpctypes::methods::import_script_cmd()),
        ("importxpub", purse_rpctypes::methods::import_xpub_cmd()),
        ("listaccounts", purse_rpctypes::methods::list_accounts_cmd()),
        (
            "listaddresstransactions",
            purse_rpctypes::methods::list_address_transactions_cmd(),
        ),
        (
            "listalltransactions",
            purse_rpctypes::methods::list_all_transactions_cmd(),
        ),
        (
            "listlockunspent",
            purse_rpctypes::methods::list_lock_unspent_cmd(),
        ),
        (
            "listreceivedbyaccount",
            purse_rpctypes::methods::list_received_by_account_cmd(),
        ),
        (
            "listreceivedbyaddress",
            purse_rpctypes::methods::list_received_by_address_cmd(),
        ),
        (
            "listsinceblock",
            purse_rpctypes::methods::list_since_block_cmd(),
        ),
        (
            "listtransactions",
            purse_rpctypes::methods::list_transactions_cmd(),
        ),
        ("listunspent", purse_rpctypes::methods::list_unspent_cmd()),
        ("lockaccount", purse_rpctypes::methods::lock_account_cmd()),
        ("lockunspent", purse_rpctypes::methods::lock_unspent_cmd()),
        ("mixaccount", purse_rpctypes::methods::mix_account_cmd()),
        ("mixoutput", purse_rpctypes::methods::mix_output_cmd()),
        (
            "processunmanagedticket",
            purse_rpctypes::methods::process_unmanaged_ticket_cmd(),
        ),
        (
            "purchaseticket",
            purse_rpctypes::methods::purchase_ticket_cmd(),
        ),
        (
            "redeemmultisigout",
            purse_rpctypes::methods::redeem_multisig_out_cmd(),
        ),
        (
            "redeemmultisigouts",
            purse_rpctypes::methods::redeem_multisig_outs_cmd(),
        ),
        (
            "renameaccount",
            purse_rpctypes::methods::rename_account_cmd(),
        ),
        ("rescanwallet", purse_rpctypes::methods::rescan_wallet_cmd()),
        ("sendfrom", purse_rpctypes::methods::send_from_cmd()),
        (
            "sendfromtreasury",
            purse_rpctypes::methods::send_from_treasury_cmd(),
        ),
        ("sendmany", purse_rpctypes::methods::send_many_cmd()),
        (
            "sendrawtransaction",
            purse_rpctypes::methods::send_raw_transaction_cmd(),
        ),
        (
            "sendtoaddress",
            purse_rpctypes::methods::send_to_address_cmd(),
        ),
        (
            "sendtomultisig",
            purse_rpctypes::methods::send_to_multisig_cmd(),
        ),
        (
            "sendtotreasury",
            purse_rpctypes::methods::send_to_treasury_cmd(),
        ),
        (
            "setaccountpassphrase",
            purse_rpctypes::methods::set_account_passphrase_cmd(),
        ),
        (
            "setdisapprovepercent",
            purse_rpctypes::methods::set_disapprove_percent_cmd(),
        ),
        (
            "settreasurypolicy",
            purse_rpctypes::methods::set_treasury_policy_cmd(),
        ),
        (
            "settspendpolicy",
            purse_rpctypes::methods::set_tspend_policy_cmd(),
        ),
        ("settxfee", purse_rpctypes::methods::set_tx_fee_cmd()),
        (
            "setvotechoice",
            purse_rpctypes::methods::set_vote_choice_cmd(),
        ),
        ("signmessage", purse_rpctypes::methods::sign_message_cmd()),
        (
            "signrawtransaction",
            purse_rpctypes::methods::sign_raw_transaction_cmd(),
        ),
        (
            "signrawtransactions",
            purse_rpctypes::methods::sign_raw_transactions_cmd(),
        ),
        ("spendoutputs", purse_rpctypes::methods::spend_outputs_cmd()),
        ("sweepaccount", purse_rpctypes::methods::sweep_account_cmd()),
        ("syncstatus", purse_rpctypes::methods::sync_status_cmd()),
        ("ticketinfo", purse_rpctypes::methods::ticket_info_cmd()),
        (
            "treasurypolicy",
            purse_rpctypes::methods::treasury_policy_cmd(),
        ),
        ("tspendpolicy", purse_rpctypes::methods::tspend_policy_cmd()),
        (
            "unlockaccount",
            purse_rpctypes::methods::unlock_account_cmd(),
        ),
        (
            "validateaddress",
            purse_rpctypes::methods::validate_address_cmd(),
        ),
        (
            "validatepredcp0005cf",
            purse_rpctypes::methods::validate_pre_dcp0005_cf_cmd(),
        ),
        (
            "verifymessage",
            purse_rpctypes::methods::verify_message_cmd(),
        ),
        ("version", purse_rpctypes::methods::version_cmd()),
        ("walletinfo", purse_rpctypes::methods::wallet_info_cmd()),
        (
            "walletislocked",
            purse_rpctypes::methods::wallet_is_locked_cmd(),
        ),
        ("walletlock", purse_rpctypes::methods::wallet_lock_cmd()),
        (
            "walletpassphrase",
            purse_rpctypes::methods::wallet_passphrase_cmd(),
        ),
        (
            "walletpassphrasechange",
            purse_rpctypes::methods::wallet_passphrase_change_cmd(),
        ),
        (
            "walletpubpassphrasechange",
            purse_rpctypes::methods::wallet_pub_passphrase_change_cmd(),
        ),
    ];
    assert_eq!(cmd_types.len(), methods_list.len());

    for (m, typ) in &cmd_types {
        let fields = typ.fields();
        let req_count = fields.iter().filter(|f| f.typ.kind() != Kind::Ptr).count();
        let all_params: Vec<String> = fields
            .iter()
            .map(|f| sample_json_for_type(&f.typ))
            .collect();

        // 1. Minimal required params (exercises all jsonrpcdefault population).
        check_parse_matches_go(&mut oracle, &reg, m, &all_params[..req_count], "min");

        // 2. All params populated.
        if all_params.len() > req_count {
            check_parse_matches_go(&mut oracle, &reg, m, &all_params, "max");
        }

        // 3. Too few params (if req_count > 0).
        if req_count > 0 {
            check_parse_matches_go(
                &mut oracle,
                &reg,
                m,
                &all_params[..req_count - 1],
                "too_few",
            );
        }

        // 4. Too many params.
        let mut extra = all_params.clone();
        extra.push("1".to_string());
        check_parse_matches_go(&mut oracle, &reg, m, &extra, "too_many");

        // 5. Wrong type on first param (if any param exists).
        if !fields.is_empty() {
            let mut wrong = all_params.clone();
            wrong[0] = match fields[0].typ.kind() {
                Kind::Ptr if fields[0].typ.elem().kind() == Kind::Bool => "\"notbool\"".to_string(),
                Kind::Bool => "\"notbool\"".to_string(),
                Kind::Ptr if fields[0].typ.elem().kind() == Kind::String => "123".to_string(),
                Kind::String => "123".to_string(),
                _ => "\"wrongtype\"".to_string(),
            };
            check_parse_matches_go(&mut oracle, &reg, m, &wrong, "wrong_type");
        }
    }
}

/// Explicitly settles Spec 16 O4: verify `dcroxide-dcrjson::parse_params`
/// matches Go `dcrjson.ParseParams` when JSON `null` is supplied for optional
/// fields (with and without `jsonrpcdefault`), required scalar/slice/map
/// fields, and trailing optional slots.
#[test]
fn spec16_o4_null_param_semantics_match_go() {
    let Some(mut oracle) = oracle_or_skip("rpctypes") else {
        return;
    };
    let reg = wallet_registry();

    let cases: &[(&str, &[&str], &str)] = &[
        // Optional with default: explicit null leaves nil (does NOT populate default!),
        // whereas omitted trailing optional DOES populate default.
        (
            "getbalance",
            &["null"],
            "null optional without default, omitted default",
        ),
        (
            "getbalance",
            &["null", "null"],
            "null optional with default=1",
        ),
        (
            "listtransactions",
            &["null", "null", "null", "null"],
            "all optional with defaults null",
        ),
        (
            "listtransactions",
            &["null"],
            "first optional null, remaining defaults populated",
        ),
        (
            "importprivkey",
            &["\"wif\"", "null", "null"],
            "null for rescan default=true",
        ),
        (
            "importprivkey",
            &["\"wif\"", "null"],
            "null label, omitted rescan default=true",
        ),
        (
            "listunspent",
            &["null", "null", "null"],
            "null minconf/maxconf/addresses",
        ),
        // Required scalar / slice / map / struct receiving null (Go accepts null as zero value).
        ("getaccount", &["null"], "required string receives null"),
        (
            "accountaddressindex",
            &["null", "null"],
            "required string+int receive null",
        ),
        (
            "addmultisigaddress",
            &["null", "null"],
            "required int+slice receive null",
        ),
        (
            "sendmany",
            &["null", "null"],
            "required string+map receive null",
        ),
        (
            "lockunspent",
            &["null", "null"],
            "required bool+struct-slice receive null",
        ),
        (
            "fundrawtransaction",
            &["null", "null", "null"],
            "required strings + optional struct null",
        ),
        (
            "spendoutputs",
            &["null", "null", "null"],
            "required string + slices receive null",
        ),
    ];

    for (m, raw, label) in cases {
        let params: Vec<String> = raw.iter().map(|s| (*s).to_string()).collect();
        check_parse_matches_go(&mut oracle, &reg, m, &params, label);
    }
}

#[test]
fn new_cmd_matches_go() {
    let Some(mut oracle) = oracle_or_skip("rpctypes") else {
        return;
    };
    let reg = wallet_registry();

    let cases: &[(&str, Vec<Arg>, Value)] = &[
        ("getbalance", vec![], json!([])),
        (
            "getbalance",
            vec![Arg::str("default"), Arg::int(3)],
            json!([{"kind":"string","val":"default"},{"kind":"int","val":3}]),
        ),
        (
            "sendtoaddress",
            vec![Arg::str("TsAddr"), Arg::f64(1.5), Arg::str("note")],
            json!([
                {"kind":"string","val":"TsAddr"},
                {"kind":"float64","val":1.5},
                {"kind":"string","val":"note"}
            ]),
        ),
        (
            "listaddresstransactions",
            vec![Arg::str(r#"["TsAddr"]"#), Arg::str("*")],
            json!([
                {"kind":"string","val":"[\"TsAddr\"]"},
                {"kind":"string","val":"*"}
            ]),
        ),
        (
            "authenticate",
            vec![Arg::str("user"), Arg::str("pass")],
            json!([
                {"kind":"string","val":"user"},
                {"kind":"string","val":"pass"}
            ]),
        ),
    ];

    for (m, rust_args, go_args) in cases {
        let rust_cmd = new_cmd(&reg, &method(m), rust_args).unwrap();
        let rust_marshaled = marshal_cmd(&reg, "1.0", &RpcId::Int(1), &rust_cmd).unwrap();
        let go_resp = oracle_call(
            &mut oracle,
            json!({
                "op": "new_cmd",
                "method": m,
                "args": go_args,
            }),
        );
        assert!(
            go_resp["err_kind"].is_null(),
            "go new_cmd({m}) failed: {go_resp}"
        );
        assert_eq!(rust_marshaled, go_resp["marshaled"].as_str().unwrap());
    }
}
