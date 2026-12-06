// SPDX-License-Identifier: ISC
//! Unit tests porting upstream `dcrwallet/rpc/jsonrpc/types/methods_test.go`,
//! `walletsvrwscmds_test.go`, and `internal/rpc/jsonrpc/rpchelp_test.go`, plus
//! ADR-0018 `backupwallet` extension checks.

use dcroxide_dcrjson::{
    Arg, CmdInstance, ErrorKind, GoType, GoValue, RpcId, UF_WEBSOCKET_ONLY, UsageFlag, marshal_cmd,
    new_cmd, parse_params,
};
use purse_rpctypes::help::{
    HELP_METHODS, generate_method_help, generate_request_usages, help_descs_en_us, rpc_result_types,
};
use purse_rpctypes::{
    METHOD_TYPE_NAME, method, methods, wallet_registry, wallet_registry_with_extensions,
};

fn check_roundtrip(
    reg: &dcroxide_dcrjson::Registry,
    name: &str,
    method_name: &str,
    args: &[Arg],
    expected_wire: &str,
    expected_params: &[&str],
    expected_fields: &[GoValue],
) {
    let m = method(method_name);
    let cmd = new_cmd(reg, &m, args).unwrap_or_else(|e| panic!("{name}: new_cmd failed: {e}"));
    let marshaled = marshal_cmd(reg, "1.0", &RpcId::Int(1), &cmd)
        .unwrap_or_else(|e| panic!("{name}: marshal_cmd failed: {e}"));
    assert_eq!(marshaled, expected_wire, "{name}: marshaled JSON mismatch");

    let parsed = parse_params(reg, &m, expected_params)
        .unwrap_or_else(|e| panic!("{name}: parse_params failed: {e}"));
    assert_eq!(
        parsed.fields, expected_fields,
        "{name}: parsed fields mismatch"
    );
}

#[test]
fn registry_counts_and_flags() {
    let reg = wallet_registry();
    let registered = reg.registered_methods(METHOD_TYPE_NAME);
    // 85 wallet + 18 dcrd + 1 ws (authenticate) = 104.
    assert_eq!(registered.len(), 104);
    assert_eq!(
        reg.method_usage_flags(&method("authenticate")).unwrap(),
        UF_WEBSOCKET_ONLY
    );
    for m in &registered {
        if m != "authenticate" {
            assert_eq!(
                reg.method_usage_flags(&method(m)).unwrap(),
                UsageFlag(0),
                "unexpected flags for {m}"
            );
        }
    }
    // backupwallet is not in the standard Go-parity registry.
    assert_eq!(
        reg.method_usage_flags(&method("backupwallet"))
            .unwrap_err()
            .kind,
        ErrorKind::UnregisteredMethod
    );
}

#[test]
fn backupwallet_extension_registration_and_no_help() {
    let reg = wallet_registry_with_extensions();
    let registered = reg.registered_methods(METHOD_TYPE_NAME);
    assert_eq!(registered.len(), 105);
    assert_eq!(
        reg.method_usage_flags(&method("backupwallet")).unwrap(),
        UsageFlag(0)
    );
    // ADR-0018 item 4: backupwallet stays out of help's listing (noHelp).
    assert!(!HELP_METHODS.contains(&"backupwallet"));
    assert!(rpc_result_types("backupwallet").is_none());

    let parsed = parse_params(&reg, &method("backupwallet"), &["\"snap-2026.redb\""]).unwrap();
    assert_eq!(
        parsed.fields,
        vec![GoValue::String("snap-2026.redb".to_string())]
    );
    assert_eq!(
        parse_params(&reg, &method("backupwallet"), &[])
            .unwrap_err()
            .kind,
        ErrorKind::NumParams
    );
    assert_eq!(
        parse_params(&reg, &method("backupwallet"), &["\"a\"", "\"b\""])
            .unwrap_err()
            .kind,
        ErrorKind::NumParams
    );
}

#[test]
fn all_help_methods_and_usages_generate_cleanly() {
    let reg = wallet_registry();
    let descs = help_descs_en_us();
    // 103 non-ws methods (every registered method except authenticate).
    assert_eq!(HELP_METHODS.len(), 103);
    assert!(!HELP_METHODS.contains(&"authenticate"));

    let usages = generate_request_usages(&reg).expect("generate_request_usages");
    assert_eq!(usages.lines().count(), 103);

    for &m in HELP_METHODS {
        let help = generate_method_help(&reg, &descs, m)
            .unwrap_or_else(|e| panic!("generate_method_help({m}) failed: {e}"))
            .unwrap_or_else(|| panic!("missing help result types for {m}"));
        assert!(
            help.starts_with(m),
            "help for {m} should start with method name"
        );
        assert!(
            help.contains("\n\nArguments:\n"),
            "missing Arguments in {m}"
        );
        assert!(help.contains("\nResult"), "missing Result in {m}");
    }
}

#[test]
fn upstream_walletsvrwscmds_cases() {
    let reg = wallet_registry();
    check_roundtrip(
        &reg,
        "getunconfirmedbalance",
        "getunconfirmedbalance",
        &[],
        r#"{"jsonrpc":"1.0","method":"getunconfirmedbalance","params":[],"id":1}"#,
        &[],
        &[GoValue::Null],
    );
    check_roundtrip(
        &reg,
        "getunconfirmedbalance optional1",
        "getunconfirmedbalance",
        &[Arg::str("acct")],
        r#"{"jsonrpc":"1.0","method":"getunconfirmedbalance","params":["acct"],"id":1}"#,
        &[r#""acct""#],
        &[GoValue::String("acct".to_string())],
    );
    check_roundtrip(
        &reg,
        "listaddresstransactions",
        "listaddresstransactions",
        &[Arg::str(r#"["1Address"]"#)],
        r#"{"jsonrpc":"1.0","method":"listaddresstransactions","params":[["1Address"]],"id":1}"#,
        &[r#"["1Address"]"#],
        &[
            GoValue::Array(vec![GoValue::String("1Address".to_string())]),
            GoValue::Null,
        ],
    );
    check_roundtrip(
        &reg,
        "listaddresstransactions optional1",
        "listaddresstransactions",
        &[Arg::str(r#"["1Address"]"#), Arg::str("acct")],
        r#"{"jsonrpc":"1.0","method":"listaddresstransactions","params":[["1Address"],"acct"],"id":1}"#,
        &[r#"["1Address"]"#, r#""acct""#],
        &[
            GoValue::Array(vec![GoValue::String("1Address".to_string())]),
            GoValue::String("acct".to_string()),
        ],
    );
    check_roundtrip(
        &reg,
        "listalltransactions",
        "listalltransactions",
        &[],
        r#"{"jsonrpc":"1.0","method":"listalltransactions","params":[],"id":1}"#,
        &[],
        &[GoValue::Null],
    );
    check_roundtrip(
        &reg,
        "listalltransactions optional",
        "listalltransactions",
        &[Arg::str("acct")],
        r#"{"jsonrpc":"1.0","method":"listalltransactions","params":["acct"],"id":1}"#,
        &[r#""acct""#],
        &[GoValue::String("acct".to_string())],
    );
    check_roundtrip(
        &reg,
        "walletislocked",
        "walletislocked",
        &[],
        r#"{"jsonrpc":"1.0","method":"walletislocked","params":[],"id":1}"#,
        &[],
        &[],
    );
}

#[test]
fn upstream_methods_test_representative_cases() {
    let reg = wallet_registry();

    // addmultisigaddress
    check_roundtrip(
        &reg,
        "addmultisigaddress",
        "addmultisigaddress",
        &[Arg::int(2), Arg::str(r#"["031234","035678"]"#)],
        r#"{"jsonrpc":"1.0","method":"addmultisigaddress","params":[2,["031234","035678"]],"id":1}"#,
        &["2", r#"["031234","035678"]"#],
        &[
            GoValue::Int(2),
            GoValue::Array(vec![
                GoValue::String("031234".to_string()),
                GoValue::String("035678".to_string()),
            ]),
            GoValue::Null,
        ],
    );

    // getbalance default minconf=1
    check_roundtrip(
        &reg,
        "getbalance",
        "getbalance",
        &[],
        r#"{"jsonrpc":"1.0","method":"getbalance","params":[],"id":1}"#,
        &[],
        &[GoValue::Null, GoValue::Int(1)],
    );
    check_roundtrip(
        &reg,
        "getbalance optional1",
        "getbalance",
        &[Arg::str("acct")],
        r#"{"jsonrpc":"1.0","method":"getbalance","params":["acct"],"id":1}"#,
        &[r#""acct""#],
        &[GoValue::String("acct".to_string()), GoValue::Int(1)],
    );
    check_roundtrip(
        &reg,
        "getbalance optional2",
        "getbalance",
        &[Arg::str("acct"), Arg::int(6)],
        r#"{"jsonrpc":"1.0","method":"getbalance","params":["acct",6],"id":1}"#,
        &[r#""acct""#, "6"],
        &[GoValue::String("acct".to_string()), GoValue::Int(6)],
    );

    // importprivkey default rescan=true
    check_roundtrip(
        &reg,
        "importprivkey",
        "importprivkey",
        &[Arg::str(
            "5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ",
        )],
        r#"{"jsonrpc":"1.0","method":"importprivkey","params":["5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ"],"id":1}"#,
        &[r#""5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ""#],
        &[
            GoValue::String("5HueCGU8rMjxEXxiPuD5BDku4MkFqeZyd4dZ1jvhTVqvbTLvyTJ".to_string()),
            GoValue::Null,
            GoValue::Bool(true),
            GoValue::Null,
        ],
    );

    // listtransactions defaults: account=nil (handler defaults to "*"), count=10, from=0, includewatchonly=false
    check_roundtrip(
        &reg,
        "listtransactions",
        "listtransactions",
        &[],
        r#"{"jsonrpc":"1.0","method":"listtransactions","params":[],"id":1}"#,
        &[],
        &[
            GoValue::Null,
            GoValue::Int(10),
            GoValue::Int(0),
            GoValue::Bool(false),
        ],
    );

    // listunspent defaults: minconf=1, maxconf=9999999, addresses=nil, account=nil
    check_roundtrip(
        &reg,
        "listunspent",
        "listunspent",
        &[],
        r#"{"jsonrpc":"1.0","method":"listunspent","params":[],"id":1}"#,
        &[],
        &[
            GoValue::Int(1),
            GoValue::Int(9_999_999),
            GoValue::Null,
            GoValue::Null,
        ],
    );

    // signrawtransaction default flags="ALL"
    check_roundtrip(
        &reg,
        "signrawtransaction",
        "signrawtransaction",
        &[Arg::str("001122")],
        r#"{"jsonrpc":"1.0","method":"signrawtransaction","params":["001122"],"id":1}"#,
        &[r#""001122""#],
        &[
            GoValue::String("001122".to_string()),
            GoValue::Null,
            GoValue::Null,
            GoValue::String("ALL".to_string()),
        ],
    );

    // lockunspent with TransactionInput slice
    let lock_cmd = CmdInstance::new(
        methods::lock_unspent_cmd().ptr(),
        vec![
            GoValue::Bool(true),
            GoValue::Array(vec![GoValue::Struct(vec![
                GoValue::Float64(0.0),
                GoValue::String("123".to_string()),
                GoValue::Uint(1),
                GoValue::Int(0),
            ])]),
        ],
    );
    let marshaled = marshal_cmd(&reg, "1.0", &RpcId::Int(1), &lock_cmd).unwrap();
    assert_eq!(
        marshaled,
        r#"{"jsonrpc":"1.0","method":"lockunspent","params":[true,[{"txid":"123","vout":1,"tree":0}]],"id":1}"#
    );

    // sweepaccount optionals omitted
    check_roundtrip(
        &reg,
        "sweepaccount omitted",
        "sweepaccount",
        &[Arg::str("default"), Arg::str("TsAddr")],
        r#"{"jsonrpc":"1.0","method":"sweepaccount","params":["default","TsAddr"],"id":1}"#,
        &[r#""default""#, r#""TsAddr""#],
        &[
            GoValue::String("default".to_string()),
            GoValue::String("TsAddr".to_string()),
            GoValue::Null,
            GoValue::Null,
        ],
    );

    // verify GoType::Named for ListTransactionsTxType
    assert_eq!(
        purse_rpctypes::results::list_transactions_tx_type(),
        GoType::Named(
            "types".to_string(),
            "ListTransactionsTxType".to_string(),
            Box::new(GoType::String)
        )
    );
}
