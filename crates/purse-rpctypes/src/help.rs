// SPDX-License-Identifier: ISC
//! JSON-RPC help method list, result-type descriptors, and rendering
//! helpers mirroring dcrwallet's `internal/rpchelp/methods.go` and
//! `internal/rpchelp/genrpcserverhelp.go`.

use std::collections::HashMap;

use dcroxide_dcrjson::{DcrjsonError, GoType, Registry};

use crate::helpdescs::HELP_DESCS_EN_US;
use crate::{method, results};

/// Every method included in dcrwallet's `help` listing, in the exact order
/// of `internal/rpchelp/methods.go` (which determines `requestUsages` order).
pub static HELP_METHODS: &[&str] = &[
    "abandontransaction",
    "accountaddressindex",
    "accountsyncaddressindex",
    "accountunlocked",
    "addmultisigaddress",
    "addtransaction",
    "auditreuse",
    "consolidate",
    "createmultisig",
    "createnewaccount",
    "createrawtransaction",
    "createsignature",
    "debuglevel",
    "disapprovepercent",
    "discoverusage",
    "dumpprivkey",
    "fundrawtransaction",
    "getaccount",
    "getaccountaddress",
    "getaddressesbyaccount",
    "getbalance",
    "getbestblock",
    "getbestblockhash",
    "getblockcount",
    "getblockhash",
    "getblockheader",
    "getblock",
    "getcoinjoinsbyacct",
    "getcurrentnet",
    "getinfo",
    "getmasterpubkey",
    "getmultisigoutinfo",
    "getnewaddress",
    "getpeerinfo",
    "getrawchangeaddress",
    "getreceivedbyaccount",
    "getreceivedbyaddress",
    "getstakeinfo",
    "gettickets",
    "gettransaction",
    "gettxout",
    "getunconfirmedbalance",
    "getvotechoices",
    "getwalletfee",
    "getcfilterv2",
    "help",
    "importcfiltersv2",
    "importprivkey",
    "importpubkey",
    "importscript",
    "importxpub",
    "listaccounts",
    "listaddresstransactions",
    "listalltransactions",
    "listlockunspent",
    "listreceivedbyaccount",
    "listreceivedbyaddress",
    "listsinceblock",
    "listtransactions",
    "listunspent",
    "lockaccount",
    "lockunspent",
    "mixaccount",
    "mixoutput",
    "processunmanagedticket",
    "purchaseticket",
    "redeemmultisigout",
    "redeemmultisigouts",
    "renameaccount",
    "rescanwallet",
    "sendfrom",
    "sendfromtreasury",
    "sendmany",
    "sendrawtransaction",
    "sendtoaddress",
    "sendtomultisig",
    "sendtotreasury",
    "setaccountpassphrase",
    "setdisapprovepercent",
    "settreasurypolicy",
    "settspendpolicy",
    "settxfee",
    "setvotechoice",
    "signmessage",
    "signrawtransaction",
    "signrawtransactions",
    "spendoutputs",
    "sweepaccount",
    "syncstatus",
    "ticketinfo",
    "treasurypolicy",
    "tspendpolicy",
    "unlockaccount",
    "validateaddress",
    "validatepredcp0005cf",
    "verifymessage",
    "version",
    "walletinfo",
    "walletislocked",
    "walletlock",
    "walletpassphrase",
    "walletpassphrasechange",
    "walletpubpassphrasechange",
];

/// Build the `en_US` help description lookup map.
pub fn help_descs_en_us() -> HashMap<String, String> {
    HELP_DESCS_EN_US
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

/// Return the expected result-type descriptors for `name` (each wrapped as a
/// pointer [`GoType`], matching `internal/rpchelp/methods.go`), or `None` if
/// `name` is not in [`HELP_METHODS`].
pub fn rpc_result_types(name: &str) -> Option<Vec<Option<GoType>>> {
    fn p(t: GoType) -> Option<GoType> {
        Some(t.ptr())
    }
    Some(match name {
        "abandontransaction" => vec![],
        "accountaddressindex" => vec![p(GoType::Int)],
        "accountsyncaddressindex" => vec![],
        "accountunlocked" => vec![p(results::account_unlocked_result())],
        "addmultisigaddress" => vec![p(GoType::String)],
        "addtransaction" => vec![],
        "auditreuse" => vec![p(GoType::Map(
            Box::new(GoType::String),
            Box::new(GoType::String.slice()),
        ))],
        "consolidate" => vec![p(GoType::String)],
        "createmultisig" => vec![p(results::create_multisig_result())],
        "createnewaccount" => vec![],
        "createrawtransaction" => vec![p(GoType::String)],
        "createsignature" => vec![p(results::create_signature_result())],
        "debuglevel" => vec![p(GoType::String)],
        "disapprovepercent" => vec![p(GoType::Uint32)],
        "discoverusage" => vec![],
        "dumpprivkey" => vec![p(GoType::String)],
        "fundrawtransaction" => vec![p(results::fund_raw_transaction_result())],
        "getaccount" => vec![p(GoType::String)],
        "getaccountaddress" => vec![p(GoType::String)],
        "getaddressesbyaccount" => vec![p(GoType::String.slice())],
        "getbalance" => vec![p(results::get_balance_result())],
        "getbestblock" => vec![p(
            dcroxide_rpctypes::chainsvrresults::get_best_block_result(),
        )],
        "getbestblockhash" => vec![p(GoType::String)],
        "getblockcount" => vec![p(GoType::Float64)],
        "getblockhash" => vec![p(GoType::String)],
        "getblockheader" => vec![p(
            dcroxide_rpctypes::chainsvrresults::get_block_header_verbose_result(),
        )],
        "getblock" => vec![p(
            dcroxide_rpctypes::chainsvrresults::get_block_verbose_result(),
        )],
        "getcoinjoinsbyacct" => vec![p(GoType::Map(
            Box::new(GoType::String),
            Box::new(GoType::Uint32),
        ))],
        "getcurrentnet" => vec![p(GoType::Uint32)],
        "getinfo" => vec![p(results::info_wallet_result())],
        "getmasterpubkey" => vec![p(GoType::String)],
        "getmultisigoutinfo" => vec![p(results::get_multisig_out_info_result())],
        "getnewaddress" => vec![p(GoType::String)],
        "getpeerinfo" => vec![p(results::get_peer_info_result())],
        "getrawchangeaddress" => vec![p(GoType::String)],
        "getreceivedbyaccount" => vec![p(GoType::Float64)],
        "getreceivedbyaddress" => vec![p(GoType::Float64)],
        "getstakeinfo" => vec![p(results::get_stake_info_result())],
        "gettickets" => vec![p(results::get_tickets_result())],
        "gettransaction" => vec![p(results::get_transaction_result())],
        "gettxout" => vec![p(dcroxide_rpctypes::chainsvrresults::get_tx_out_result())],
        "getunconfirmedbalance" => vec![p(GoType::Float64)],
        "getvotechoices" => vec![p(results::get_vote_choices_result())],
        "getwalletfee" => vec![p(GoType::Float64)],
        "getcfilterv2" => vec![p(results::get_cfilter_v2_result())],
        "help" => vec![p(GoType::String), p(GoType::String)],
        "importcfiltersv2" => vec![],
        "importprivkey" => vec![],
        "importpubkey" => vec![],
        "importscript" => vec![],
        "importxpub" => vec![],
        "listaccounts" => vec![p(GoType::Map(
            Box::new(GoType::String),
            Box::new(GoType::Float64),
        ))],
        "listaddresstransactions" => vec![p(results::list_transactions_result().slice())],
        "listalltransactions" => vec![p(results::list_transactions_result().slice())],
        "listlockunspent" => vec![p(
            dcroxide_rpctypes::chainsvrcmds::transaction_input().slice()
        )],
        "listreceivedbyaccount" => vec![p(results::list_received_by_account_result().slice())],
        "listreceivedbyaddress" => vec![p(results::list_received_by_address_result().slice())],
        "listsinceblock" => vec![p(results::list_since_block_result())],
        "listtransactions" => vec![p(results::list_transactions_result().slice())],
        "listunspent" => vec![p(results::list_unspent_result())],
        "lockaccount" => vec![],
        "lockunspent" => vec![p(GoType::Bool)],
        "mixaccount" => vec![],
        "mixoutput" => vec![],
        "processunmanagedticket" => vec![],
        "purchaseticket" => vec![p(GoType::String)],
        "redeemmultisigout" => vec![p(results::redeem_multisig_out_result())],
        "redeemmultisigouts" => vec![p(results::redeem_multisig_out_result())],
        "renameaccount" => vec![],
        "rescanwallet" => vec![],
        "sendfrom" => vec![p(GoType::String)],
        "sendfromtreasury" => vec![p(GoType::String)],
        "sendmany" => vec![p(GoType::String)],
        "sendrawtransaction" => vec![p(GoType::String)],
        "sendtoaddress" => vec![p(GoType::String)],
        "sendtomultisig" => vec![p(GoType::String)],
        "sendtotreasury" => vec![p(GoType::String)],
        "setaccountpassphrase" => vec![],
        "setdisapprovepercent" => vec![],
        "settreasurypolicy" => vec![],
        "settspendpolicy" => vec![],
        "settxfee" => vec![p(GoType::Bool)],
        "setvotechoice" => vec![],
        "signmessage" => vec![p(GoType::String)],
        "signrawtransaction" => vec![p(results::sign_raw_transaction_result())],
        "signrawtransactions" => vec![p(results::sign_raw_transactions_result())],
        "spendoutputs" => vec![p(GoType::String)],
        "sweepaccount" => vec![p(results::sweep_account_result())],
        "syncstatus" => vec![p(results::sync_status_result())],
        "ticketinfo" => vec![p(results::ticket_info_result().slice())],
        "treasurypolicy" => vec![
            p(results::treasury_policy_result().slice()),
            p(results::treasury_policy_result()),
        ],
        "tspendpolicy" => vec![
            p(results::tspend_policy_result().slice()),
            p(results::tspend_policy_result()),
        ],
        "unlockaccount" => vec![],
        "validateaddress" => vec![p(results::validate_address_wallet_result())],
        "validatepredcp0005cf" => vec![p(GoType::Bool)],
        "verifymessage" => vec![p(GoType::Bool)],
        "version" => vec![p(GoType::Map(
            Box::new(GoType::String),
            Box::new(dcroxide_rpctypes::chainsvrresults::version_result()),
        ))],
        "walletinfo" => vec![p(results::wallet_info_result())],
        "walletislocked" => vec![p(GoType::Bool)],
        "walletlock" => vec![],
        "walletpassphrase" => vec![],
        "walletpassphrasechange" => vec![],
        "walletpubpassphrasechange" => vec![],
        _ => return None,
    })
}

/// Generate the multi-line one-line usage listing for all wallet commands
/// (`requestUsages` in dcrwallet's `internal/rpc/jsonrpc/rpcserverhelp.go`).
pub fn generate_request_usages(registry: &Registry) -> Result<String, DcrjsonError> {
    let mut lines = Vec::with_capacity(HELP_METHODS.len());
    for &m in HELP_METHODS {
        lines.push(registry.method_usage_text(&method(m))?);
    }
    Ok(lines.join("\n"))
}

/// Generate detailed help text for a single wallet method using the given
/// description map. Returns `Ok(None)` if `name` is not in [`HELP_METHODS`].
pub fn generate_method_help(
    registry: &Registry,
    descs: &HashMap<String, String>,
    name: &str,
) -> Result<Option<String>, DcrjsonError> {
    let Some(result_types) = rpc_result_types(name) else {
        return Ok(None);
    };
    let (text, err) = registry.generate_help(&method(name), descs, &result_types);
    if let Some(e) = err {
        return Err(e);
    }
    Ok(Some(text))
}
