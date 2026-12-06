// SPDX-License-Identifier: ISC
//! Wallet JSON-RPC command descriptors mirroring dcrwallet's
//! `rpc/jsonrpc/types/methods.go`.

use dcroxide_dcrjson::{GoType, Registry, UF_WEBSOCKET_ONLY, UsageFlag};
use dcroxide_rpctypes::{chainsvrcmds, chainsvrwscmds};

use crate::{f, method, strukt};

/// Descriptor for dcrwallet `types.AbandonTransactionCmd`.
pub fn abandon_transaction_cmd() -> GoType {
    strukt(
        "AbandonTransactionCmd",
        vec![f("Hash", GoType::String).with_json_tag("hash")],
    )
}

/// Descriptor for dcrwallet `types.AccountAddressIndexCmd`.
pub fn account_address_index_cmd() -> GoType {
    strukt(
        "AccountAddressIndexCmd",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Branch", GoType::Int).with_json_tag("branch"),
        ],
    )
}

/// Descriptor for dcrwallet `types.AccountSyncAddressIndexCmd`.
pub fn account_sync_address_index_cmd() -> GoType {
    strukt(
        "AccountSyncAddressIndexCmd",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Branch", GoType::Int).with_json_tag("branch"),
            f("Index", GoType::Int).with_json_tag("index"),
        ],
    )
}

/// Descriptor for dcrwallet `types.AddMultisigAddressCmd`.
pub fn add_multisig_address_cmd() -> GoType {
    strukt(
        "AddMultisigAddressCmd",
        vec![
            f("NRequired", GoType::Int),
            f("Keys", GoType::String.slice()),
            f("Account", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.AddTransactionCmd`.
pub fn add_transaction_cmd() -> GoType {
    strukt(
        "AddTransactionCmd",
        vec![
            f("BlockHash", GoType::String).with_json_tag("blockhash"),
            f("Transaction", GoType::String).with_json_tag("transaction"),
        ],
    )
}

/// Descriptor for dcrwallet `types.AuditReuseCmd`.
pub fn audit_reuse_cmd() -> GoType {
    strukt(
        "AuditReuseCmd",
        vec![f("Since", GoType::Int32.ptr()).with_json_tag("since")],
    )
}

/// Descriptor for dcrwallet `types.ConsolidateCmd`.
pub fn consolidate_cmd() -> GoType {
    strukt(
        "ConsolidateCmd",
        vec![
            f("Inputs", GoType::Int).with_json_tag("inputs"),
            f("Account", GoType::String.ptr()),
            f("Address", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateMultisigCmd`.
pub fn create_multisig_cmd() -> GoType {
    strukt(
        "CreateMultisigCmd",
        vec![
            f("NRequired", GoType::Int),
            f("Keys", GoType::String.slice()),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateSignatureCmd`.
pub fn create_signature_cmd() -> GoType {
    strukt(
        "CreateSignatureCmd",
        vec![
            f("Address", GoType::String),
            f("InputIndex", GoType::Int),
            f("HashType", GoType::Int),
            f("PreviousPkScript", GoType::String),
            f("SerializedTransaction", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateNewAccountCmd`.
pub fn create_new_account_cmd() -> GoType {
    strukt("CreateNewAccountCmd", vec![f("Account", GoType::String)])
}

/// Descriptor for dcrwallet `types.DumpPrivKeyCmd`.
pub fn dump_privkey_cmd() -> GoType {
    strukt("DumpPrivKeyCmd", vec![f("Address", GoType::String)])
}

/// Descriptor for dcrwallet `types.FundRawTransactionOptions`.
pub fn fund_raw_transaction_options() -> GoType {
    strukt(
        "FundRawTransactionOptions",
        vec![
            f("ChangeAddress", GoType::String.ptr()).with_json_tag("changeaddress"),
            f("FeeRate", GoType::Float64.ptr()).with_json_tag("feerate"),
            f("ConfTarget", GoType::Int32.ptr()).with_json_tag("conf_target"),
        ],
    )
}

/// Descriptor for dcrwallet `types.FundRawTransactionCmd`.
pub fn fund_raw_transaction_cmd() -> GoType {
    strukt(
        "FundRawTransactionCmd",
        vec![
            f("HexString", GoType::String),
            f("FundAccount", GoType::String),
            f("Options", fund_raw_transaction_options().ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetAccountCmd`.
pub fn get_account_cmd() -> GoType {
    strukt("GetAccountCmd", vec![f("Address", GoType::String)])
}

/// Descriptor for dcrwallet `types.GetAccountAddressCmd`.
pub fn get_account_address_cmd() -> GoType {
    strukt("GetAccountAddressCmd", vec![f("Account", GoType::String)])
}

/// Descriptor for dcrwallet `types.GetAddressesByAccountCmd`.
pub fn get_addresses_by_account_cmd() -> GoType {
    strukt(
        "GetAddressesByAccountCmd",
        vec![f("Account", GoType::String)],
    )
}

/// Descriptor for dcrwallet `types.GetBalanceCmd`.
pub fn get_balance_cmd() -> GoType {
    strukt(
        "GetBalanceCmd",
        vec![
            f("Account", GoType::String.ptr()),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetMasterPubkeyCmd`.
pub fn get_master_pubkey_cmd() -> GoType {
    strukt(
        "GetMasterPubkeyCmd",
        vec![f("Account", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.GetMultisigOutInfoCmd`.
pub fn get_multisig_out_info_cmd() -> GoType {
    strukt(
        "GetMultisigOutInfoCmd",
        vec![f("Hash", GoType::String), f("Index", GoType::Uint32)],
    )
}

/// Descriptor for dcrwallet `types.GetNewAddressCmd`.
pub fn get_new_address_cmd() -> GoType {
    strukt(
        "GetNewAddressCmd",
        vec![
            f("Account", GoType::String.ptr()),
            f("GapPolicy", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetRawChangeAddressCmd`.
pub fn get_raw_change_address_cmd() -> GoType {
    strukt(
        "GetRawChangeAddressCmd",
        vec![f("Account", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.GetReceivedByAccountCmd`.
pub fn get_received_by_account_cmd() -> GoType {
    strukt(
        "GetReceivedByAccountCmd",
        vec![
            f("Account", GoType::String),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetReceivedByAddressCmd`.
pub fn get_received_by_address_cmd() -> GoType {
    strukt(
        "GetReceivedByAddressCmd",
        vec![
            f("Address", GoType::String),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetStakeInfoCmd`.
pub fn get_stake_info_cmd() -> GoType {
    strukt("GetStakeInfoCmd", vec![])
}

/// Descriptor for dcrwallet `types.GetTicketsCmd`.
pub fn get_tickets_cmd() -> GoType {
    strukt("GetTicketsCmd", vec![f("IncludeImmature", GoType::Bool)])
}

/// Descriptor for dcrwallet `types.GetTransactionCmd`.
pub fn get_transaction_cmd() -> GoType {
    strukt(
        "GetTransactionCmd",
        vec![
            f("Txid", GoType::String),
            f("IncludeWatchOnly", GoType::Bool.ptr()).with_default("false"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetUnconfirmedBalanceCmd`.
pub fn get_unconfirmed_balance_cmd() -> GoType {
    strukt(
        "GetUnconfirmedBalanceCmd",
        vec![f("Account", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.GetVoteChoicesCmd`.
pub fn get_vote_choices_cmd() -> GoType {
    strukt(
        "GetVoteChoicesCmd",
        vec![f("TicketHash", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.GetWalletFeeCmd`.
pub fn get_wallet_fee_cmd() -> GoType {
    strukt("GetWalletFeeCmd", vec![])
}

/// Descriptor for dcrwallet `types.ImportPrivKeyCmd`.
pub fn import_privkey_cmd() -> GoType {
    strukt(
        "ImportPrivKeyCmd",
        vec![
            f("PrivKey", GoType::String),
            f("Label", GoType::String.ptr()),
            f("Rescan", GoType::Bool.ptr()).with_default("true"),
            f("ScanFrom", GoType::Int.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.ImportPubKeyCmd`.
pub fn import_pubkey_cmd() -> GoType {
    strukt(
        "ImportPubKeyCmd",
        vec![
            f("PubKey", GoType::String),
            f("Label", GoType::String.ptr()),
            f("Rescan", GoType::Bool.ptr()).with_default("true"),
            f("ScanFrom", GoType::Int.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.ImportScriptCmd`.
pub fn import_script_cmd() -> GoType {
    strukt(
        "ImportScriptCmd",
        vec![
            f("Hex", GoType::String),
            f("Rescan", GoType::Bool.ptr()).with_default("true"),
            f("ScanFrom", GoType::Int.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.ImportXpubCmd`.
pub fn import_xpub_cmd() -> GoType {
    strukt(
        "ImportXpubCmd",
        vec![
            f("Name", GoType::String).with_json_tag("name"),
            f("Xpub", GoType::String).with_json_tag("xpub"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListAccountsCmd`.
pub fn list_accounts_cmd() -> GoType {
    strukt(
        "ListAccountsCmd",
        vec![f("MinConf", GoType::Int.ptr()).with_default("1")],
    )
}

/// Descriptor for dcrwallet `types.ListLockUnspentCmd`.
pub fn list_lock_unspent_cmd() -> GoType {
    strukt(
        "ListLockUnspentCmd",
        vec![f("Account", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.ListReceivedByAccountCmd`.
pub fn list_received_by_account_cmd() -> GoType {
    strukt(
        "ListReceivedByAccountCmd",
        vec![
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("IncludeEmpty", GoType::Bool.ptr()).with_default("false"),
            f("IncludeWatchOnly", GoType::Bool.ptr()).with_default("false"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListReceivedByAddressCmd`.
pub fn list_received_by_address_cmd() -> GoType {
    strukt(
        "ListReceivedByAddressCmd",
        vec![
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("IncludeEmpty", GoType::Bool.ptr()).with_default("false"),
            f("IncludeWatchOnly", GoType::Bool.ptr()).with_default("false"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListAddressTransactionsCmd`.
pub fn list_address_transactions_cmd() -> GoType {
    strukt(
        "ListAddressTransactionsCmd",
        vec![
            f("Addresses", GoType::String.slice()),
            f("Account", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListAllTransactionsCmd`.
pub fn list_all_transactions_cmd() -> GoType {
    strukt(
        "ListAllTransactionsCmd",
        vec![f("Account", GoType::String.ptr())],
    )
}

/// Descriptor for dcrwallet `types.ListSinceBlockCmd`.
pub fn list_since_block_cmd() -> GoType {
    strukt(
        "ListSinceBlockCmd",
        vec![
            f("BlockHash", GoType::String.ptr()),
            f("TargetConfirmations", GoType::Int.ptr()).with_default("1"),
            f("IncludeWatchOnly", GoType::Bool.ptr()).with_default("false"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListTransactionsCmd`.
pub fn list_transactions_cmd() -> GoType {
    strukt(
        "ListTransactionsCmd",
        vec![
            f("Account", GoType::String.ptr()),
            f("Count", GoType::Int.ptr()).with_default("10"),
            f("From", GoType::Int.ptr()).with_default("0"),
            f("IncludeWatchOnly", GoType::Bool.ptr()).with_default("false"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListUnspentCmd`.
pub fn list_unspent_cmd() -> GoType {
    strukt(
        "ListUnspentCmd",
        vec![
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("MaxConf", GoType::Int.ptr()).with_default("9999999"),
            f("Addresses", GoType::String.slice().ptr()),
            f("Account", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.LockUnspentCmd`.
pub fn lock_unspent_cmd() -> GoType {
    strukt(
        "LockUnspentCmd",
        vec![
            f("Unlock", GoType::Bool),
            f(
                "Transactions",
                dcroxide_rpctypes::chainsvrcmds::transaction_input().slice(),
            ),
        ],
    )
}

/// Descriptor for dcrwallet `types.PurchaseTicketCmd`.
pub fn purchase_ticket_cmd() -> GoType {
    strukt(
        "PurchaseTicketCmd",
        vec![
            f("FromAccount", GoType::String),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("NumTickets", GoType::Int.ptr()).with_default("1"),
            f("Expiry", GoType::Int.ptr()),
            f("Comment", GoType::String.ptr()),
            f("DontSignTx", GoType::Bool.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateUnsignedTicketResult`.
pub fn create_unsigned_ticket_result() -> GoType {
    strukt(
        "CreateUnsignedTicketResult",
        vec![
            f("UnsignedTickets", GoType::String.slice()).with_json_tag("unsignedtickets"),
            f("SplitTx", GoType::String).with_json_tag("splittx"),
        ],
    )
}

/// Descriptor for dcrwallet `types.RedeemMultiSigOutCmd`.
pub fn redeem_multisig_out_cmd() -> GoType {
    strukt(
        "RedeemMultiSigOutCmd",
        vec![
            f("Hash", GoType::String),
            f("Index", GoType::Uint32),
            f("Tree", GoType::Int8),
            f("Address", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.RedeemMultiSigOutsCmd`.
pub fn redeem_multisig_outs_cmd() -> GoType {
    strukt(
        "RedeemMultiSigOutsCmd",
        vec![
            f("FromScrAddress", GoType::String),
            f("ToAddress", GoType::String.ptr()),
            f("Number", GoType::Int.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.RenameAccountCmd`.
pub fn rename_account_cmd() -> GoType {
    strukt(
        "RenameAccountCmd",
        vec![
            f("OldAccount", GoType::String),
            f("NewAccount", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.RescanWalletCmd`.
pub fn rescan_wallet_cmd() -> GoType {
    strukt(
        "RescanWalletCmd",
        vec![f("BeginHeight", GoType::Int.ptr()).with_default("0")],
    )
}

/// Descriptor for dcrwallet `types.SendFromCmd`.
pub fn send_from_cmd() -> GoType {
    strukt(
        "SendFromCmd",
        vec![
            f("FromAccount", GoType::String),
            f("ToAddress", GoType::String),
            f("Amount", GoType::Float64),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("Comment", GoType::String.ptr()),
            f("CommentTo", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SendManyCmd`.
pub fn send_many_cmd() -> GoType {
    strukt(
        "SendManyCmd",
        vec![
            f("FromAccount", GoType::String),
            f(
                "Amounts",
                GoType::Map(Box::new(GoType::String), Box::new(GoType::Float64)),
            )
            .with_usage("{\"address\":amount,...}"),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("Comment", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SendToAddressCmd`.
pub fn send_to_address_cmd() -> GoType {
    strukt(
        "SendToAddressCmd",
        vec![
            f("Address", GoType::String),
            f("Amount", GoType::Float64),
            f("Comment", GoType::String.ptr()),
            f("CommentTo", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SendToMultiSigCmd`.
pub fn send_to_multisig_cmd() -> GoType {
    strukt(
        "SendToMultiSigCmd",
        vec![
            f("FromAccount", GoType::String),
            f("Amount", GoType::Float64),
            f("Pubkeys", GoType::String.slice()),
            f("NRequired", GoType::Int.ptr()).with_default("1"),
            f("MinConf", GoType::Int.ptr()).with_default("1"),
            f("Comment", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SendToTreasuryCmd`.
pub fn send_to_treasury_cmd() -> GoType {
    strukt("SendToTreasuryCmd", vec![f("Amount", GoType::Float64)])
}

/// Descriptor for dcrwallet `types.SendFromTreasuryCmd`.
pub fn send_from_treasury_cmd() -> GoType {
    strukt(
        "SendFromTreasuryCmd",
        vec![
            f("Key", GoType::String),
            f(
                "Amounts",
                GoType::Map(Box::new(GoType::String), Box::new(GoType::Float64)),
            ),
        ],
    )
}

/// Descriptor for dcrwallet `types.DisapprovePercentCmd`.
pub fn disapprove_percent_cmd() -> GoType {
    strukt("DisapprovePercentCmd", vec![])
}

/// Descriptor for dcrwallet `types.SetDisapprovePercentCmd`.
pub fn set_disapprove_percent_cmd() -> GoType {
    strukt(
        "SetDisapprovePercentCmd",
        vec![f("Percent", GoType::Uint32)],
    )
}

/// Descriptor for dcrwallet `types.TreasuryPolicyCmd`.
pub fn treasury_policy_cmd() -> GoType {
    strukt(
        "TreasuryPolicyCmd",
        vec![
            f("Key", GoType::String.ptr()),
            f("Ticket", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SetTreasuryPolicyCmd`.
pub fn set_treasury_policy_cmd() -> GoType {
    strukt(
        "SetTreasuryPolicyCmd",
        vec![
            f("Key", GoType::String),
            f("Policy", GoType::String),
            f("Ticket", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.TSpendPolicyCmd`.
pub fn tspend_policy_cmd() -> GoType {
    strukt(
        "TSpendPolicyCmd",
        vec![
            f("Hash", GoType::String.ptr()),
            f("Ticket", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SetTSpendPolicyCmd`.
pub fn set_tspend_policy_cmd() -> GoType {
    strukt(
        "SetTSpendPolicyCmd",
        vec![
            f("Hash", GoType::String),
            f("Policy", GoType::String),
            f("Ticket", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SetTxFeeCmd`.
pub fn set_tx_fee_cmd() -> GoType {
    strukt("SetTxFeeCmd", vec![f("Amount", GoType::Float64)])
}

/// Descriptor for dcrwallet `types.SetVoteChoiceCmd`.
pub fn set_vote_choice_cmd() -> GoType {
    strukt(
        "SetVoteChoiceCmd",
        vec![
            f("AgendaID", GoType::String),
            f("ChoiceID", GoType::String),
            f("TicketHash", GoType::String.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignMessageCmd`.
pub fn sign_message_cmd() -> GoType {
    strukt(
        "SignMessageCmd",
        vec![f("Address", GoType::String), f("Message", GoType::String)],
    )
}

/// Descriptor for dcrwallet `types.RawTxInput`.
pub fn raw_tx_input() -> GoType {
    strukt(
        "RawTxInput",
        vec![
            f("Txid", GoType::String).with_json_tag("txid"),
            f("Vout", GoType::Uint32).with_json_tag("vout"),
            f("Tree", GoType::Int8).with_json_tag("tree"),
            f("ScriptPubKey", GoType::String).with_json_tag("scriptPubKey"),
            f("RedeemScript", GoType::String).with_json_tag("redeemScript"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignRawTransactionCmd`.
pub fn sign_raw_transaction_cmd() -> GoType {
    strukt(
        "SignRawTransactionCmd",
        vec![
            f("RawTx", GoType::String),
            f("Inputs", raw_tx_input().slice().ptr()),
            f("PrivKeys", GoType::String.slice().ptr()),
            f("Flags", GoType::String.ptr()).with_default("\"ALL\""),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignRawTransactionsCmd`.
pub fn sign_raw_transactions_cmd() -> GoType {
    strukt(
        "SignRawTransactionsCmd",
        vec![
            f("RawTxs", GoType::String.slice()),
            f("Send", GoType::Bool.ptr()).with_default("true"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SweepAccountCmd`.
pub fn sweep_account_cmd() -> GoType {
    strukt(
        "SweepAccountCmd",
        vec![
            f("SourceAccount", GoType::String),
            f("DestinationAddress", GoType::String),
            f("RequiredConfirmations", GoType::Uint32.ptr()),
            f("FeePerKb", GoType::Float64.ptr()),
        ],
    )
}

/// Descriptor for dcrwallet `types.SyncStatusCmd`.
pub fn sync_status_cmd() -> GoType {
    strukt("SyncStatusCmd", vec![])
}

/// Descriptor for dcrwallet `types.WalletInfoCmd`.
pub fn wallet_info_cmd() -> GoType {
    strukt("WalletInfoCmd", vec![])
}

/// Descriptor for dcrwallet `types.WalletIsLockedCmd`.
pub fn wallet_is_locked_cmd() -> GoType {
    strukt("WalletIsLockedCmd", vec![])
}

/// Descriptor for dcrwallet `types.WalletLockCmd`.
pub fn wallet_lock_cmd() -> GoType {
    strukt("WalletLockCmd", vec![])
}

/// Descriptor for dcrwallet `types.WalletPassphraseCmd`.
pub fn wallet_passphrase_cmd() -> GoType {
    strukt(
        "WalletPassphraseCmd",
        vec![f("Passphrase", GoType::String), f("Timeout", GoType::Int64)],
    )
}

/// Descriptor for dcrwallet `types.WalletPassphraseChangeCmd`.
pub fn wallet_passphrase_change_cmd() -> GoType {
    strukt(
        "WalletPassphraseChangeCmd",
        vec![
            f("OldPassphrase", GoType::String),
            f("NewPassphrase", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.MixAccountCmd`.
pub fn mix_account_cmd() -> GoType {
    strukt("MixAccountCmd", vec![])
}

/// Descriptor for dcrwallet `types.MixOutputCmd`.
pub fn mix_output_cmd() -> GoType {
    strukt(
        "MixOutputCmd",
        vec![f("Outpoint", GoType::String).with_json_tag("outpoint")],
    )
}

/// Descriptor for dcrwallet `types.DiscoverUsageCmd`.
pub fn discover_usage_cmd() -> GoType {
    strukt(
        "DiscoverUsageCmd",
        vec![
            f("StartBlock", GoType::String.ptr()).with_json_tag("startblock"),
            f("DiscoverAccounts", GoType::Bool.ptr()).with_json_tag("discoveraccounts"),
            f("GapLimit", GoType::Uint32.ptr()).with_json_tag("gaplimit"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ValidatePreDCP0005CFCmd`.
pub fn validate_pre_dcp0005_cf_cmd() -> GoType {
    strukt("ValidatePreDCP0005CFCmd", vec![])
}

/// Descriptor for dcrwallet `types.ImportCFiltersV2Cmd`.
pub fn import_cfilters_v2_cmd() -> GoType {
    strukt(
        "ImportCFiltersV2Cmd",
        vec![
            f("StartHeight", GoType::Int32).with_json_tag("startheight"),
            f("Filters", GoType::String.slice()).with_json_tag("filters"),
        ],
    )
}

/// Descriptor for dcrwallet `types.TicketInfoCmd`.
pub fn ticket_info_cmd() -> GoType {
    strukt(
        "TicketInfoCmd",
        vec![
            f("StartHeight", GoType::Int32.ptr())
                .with_json_tag("startheight")
                .with_default("0"),
        ],
    )
}

/// Descriptor for dcrwallet `types.WalletPubPassphraseChangeCmd`.
pub fn wallet_pub_passphrase_change_cmd() -> GoType {
    strukt(
        "WalletPubPassphraseChangeCmd",
        vec![
            f("OldPassphrase", GoType::String),
            f("NewPassphrase", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.SetAccountPassphraseCmd`.
pub fn set_account_passphrase_cmd() -> GoType {
    strukt(
        "SetAccountPassphraseCmd",
        vec![
            f("Account", GoType::String),
            f("Passphrase", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.UnlockAccountCmd`.
pub fn unlock_account_cmd() -> GoType {
    strukt(
        "UnlockAccountCmd",
        vec![
            f("Account", GoType::String),
            f("Passphrase", GoType::String),
        ],
    )
}

/// Descriptor for dcrwallet `types.LockAccountCmd`.
pub fn lock_account_cmd() -> GoType {
    strukt("LockAccountCmd", vec![f("Account", GoType::String)])
}

/// Descriptor for dcrwallet `types.AccountUnlockedCmd`.
pub fn account_unlocked_cmd() -> GoType {
    strukt("AccountUnlockedCmd", vec![f("Account", GoType::String)])
}

/// Descriptor for dcrwallet `types.ProcessUnmanagedTicketCmd`.
pub fn process_unmanaged_ticket_cmd() -> GoType {
    strukt(
        "ProcessUnmanagedTicketCmd",
        vec![f("TicketHash", GoType::String)],
    )
}

/// Descriptor for dcrwallet `types.GetCoinjoinsByAcctCmd`.
pub fn get_coinjoins_by_acct_cmd() -> GoType {
    strukt("GetCoinjoinsByAcctCmd", vec![])
}

/// Descriptor for dcrwallet `types.SpendOutputsCmd`.
pub fn spend_outputs_cmd() -> GoType {
    strukt(
        "SpendOutputsCmd",
        vec![
            f("Account", GoType::String),
            f("PreviousOutpoints", GoType::String.slice()),
            f("Outputs", address_amount_pair().slice()),
        ],
    )
}

/// Descriptor for dcrwallet `types.AddressAmountPair`.
pub fn address_amount_pair() -> GoType {
    strukt(
        "AddressAmountPair",
        vec![
            f("Address", GoType::String).with_json_tag("address"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
        ],
    )
}

/// Descriptor for shared `dcrd` command `authenticate_cmd`.
pub fn authenticate_cmd() -> GoType {
    chainsvrwscmds::authenticate_cmd()
}

/// Descriptor for shared `dcrd` command `create_raw_transaction_cmd`.
pub fn create_raw_transaction_cmd() -> GoType {
    chainsvrcmds::create_raw_transaction_cmd()
}

/// Descriptor for shared `dcrd` command `debug_level_cmd`.
pub fn debug_level_cmd() -> GoType {
    chainsvrcmds::debug_level_cmd()
}

/// Descriptor for shared `dcrd` command `get_best_block_cmd`.
pub fn get_best_block_cmd() -> GoType {
    chainsvrcmds::get_best_block_cmd()
}

/// Descriptor for shared `dcrd` command `get_best_block_hash_cmd`.
pub fn get_best_block_hash_cmd() -> GoType {
    chainsvrcmds::get_best_block_hash_cmd()
}

/// Descriptor for shared `dcrd` command `get_block_count_cmd`.
pub fn get_block_count_cmd() -> GoType {
    chainsvrcmds::get_block_count_cmd()
}

/// Descriptor for shared `dcrd` command `get_block_hash_cmd`.
pub fn get_block_hash_cmd() -> GoType {
    chainsvrcmds::get_block_hash_cmd()
}

/// Descriptor for shared `dcrd` command `get_block_header_cmd`.
pub fn get_block_header_cmd() -> GoType {
    chainsvrcmds::get_block_header_cmd()
}

/// Descriptor for shared `dcrd` command `get_block_cmd`.
pub fn get_block_cmd() -> GoType {
    chainsvrcmds::get_block_cmd()
}

/// Descriptor for shared `dcrd` command `get_cfilter_v2_cmd`.
pub fn get_cfilter_v2_cmd() -> GoType {
    chainsvrcmds::get_cfilter_v2_cmd()
}

/// Descriptor for shared `dcrd` command `get_current_net_cmd`.
pub fn get_current_net_cmd() -> GoType {
    chainsvrcmds::get_current_net_cmd()
}

/// Descriptor for shared `dcrd` command `get_info_cmd`.
pub fn get_info_cmd() -> GoType {
    chainsvrcmds::get_info_cmd()
}

/// Descriptor for shared `dcrd` command `get_peer_info_cmd`.
pub fn get_peer_info_cmd() -> GoType {
    chainsvrcmds::get_peer_info_cmd()
}

/// Descriptor for shared `dcrd` command `get_tx_out_cmd`.
pub fn get_tx_out_cmd() -> GoType {
    chainsvrcmds::get_tx_out_cmd()
}

/// Descriptor for shared `dcrd` command `help_cmd`.
pub fn help_cmd() -> GoType {
    chainsvrcmds::help_cmd()
}

/// Descriptor for shared `dcrd` command `send_raw_transaction_cmd`.
pub fn send_raw_transaction_cmd() -> GoType {
    chainsvrcmds::send_raw_transaction_cmd()
}

/// Descriptor for shared `dcrd` command `validate_address_cmd`.
pub fn validate_address_cmd() -> GoType {
    chainsvrcmds::validate_address_cmd()
}

/// Descriptor for shared `dcrd` command `verify_message_cmd`.
pub fn verify_message_cmd() -> GoType {
    chainsvrcmds::verify_message_cmd()
}

/// Descriptor for shared `dcrd` command `version_cmd`.
pub fn version_cmd() -> GoType {
    chainsvrcmds::version_cmd()
}

/// Descriptor for dcr-purse's `backupwallet` JSON-RPC extension (ADR-0018).
///
/// Takes one required string parameter (`name`, a filename without directory
/// components) and is omitted from `help` (`noHelp`) so `help` remains
/// byte-identical to dcrwallet.
pub fn backup_wallet_cmd() -> GoType {
    strukt(
        "BackupWalletCmd",
        vec![f("Name", GoType::String).with_json_tag("name")],
    )
}

/// Register all 85 wallet-specific JSON-RPC commands (matching dcrwallet's
/// `rpc/jsonrpc/types/methods.go` `init` order).
pub fn register_wallet_cmds(registry: &mut Registry) {
    let none = UsageFlag(0);
    registry.must_register(
        &method("abandontransaction"),
        &abandon_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("accountaddressindex"),
        &account_address_index_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("accountsyncaddressindex"),
        &account_sync_address_index_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("accountunlocked"),
        &account_unlocked_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("addmultisigaddress"),
        &add_multisig_address_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("addtransaction"),
        &add_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(&method("auditreuse"), &audit_reuse_cmd().ptr(), none);
    registry.must_register(&method("consolidate"), &consolidate_cmd().ptr(), none);
    registry.must_register(
        &method("createmultisig"),
        &create_multisig_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("createnewaccount"),
        &create_new_account_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("createsignature"),
        &create_signature_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("disapprovepercent"),
        &disapprove_percent_cmd().ptr(),
        none,
    );
    registry.must_register(&method("discoverusage"), &discover_usage_cmd().ptr(), none);
    registry.must_register(&method("dumpprivkey"), &dump_privkey_cmd().ptr(), none);
    registry.must_register(
        &method("fundrawtransaction"),
        &fund_raw_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getaccount"), &get_account_cmd().ptr(), none);
    registry.must_register(
        &method("getaccountaddress"),
        &get_account_address_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getaddressesbyaccount"),
        &get_addresses_by_account_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getbalance"), &get_balance_cmd().ptr(), none);
    registry.must_register(
        &method("getcoinjoinsbyacct"),
        &get_coinjoins_by_acct_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getmasterpubkey"),
        &get_master_pubkey_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getmultisigoutinfo"),
        &get_multisig_out_info_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getnewaddress"), &get_new_address_cmd().ptr(), none);
    registry.must_register(
        &method("getrawchangeaddress"),
        &get_raw_change_address_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getreceivedbyaccount"),
        &get_received_by_account_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getreceivedbyaddress"),
        &get_received_by_address_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getstakeinfo"), &get_stake_info_cmd().ptr(), none);
    registry.must_register(&method("gettickets"), &get_tickets_cmd().ptr(), none);
    registry.must_register(
        &method("gettransaction"),
        &get_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getunconfirmedbalance"),
        &get_unconfirmed_balance_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("getvotechoices"),
        &get_vote_choices_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getwalletfee"), &get_wallet_fee_cmd().ptr(), none);
    registry.must_register(
        &method("importcfiltersv2"),
        &import_cfilters_v2_cmd().ptr(),
        none,
    );
    registry.must_register(&method("importprivkey"), &import_privkey_cmd().ptr(), none);
    registry.must_register(&method("importpubkey"), &import_pubkey_cmd().ptr(), none);
    registry.must_register(&method("importscript"), &import_script_cmd().ptr(), none);
    registry.must_register(&method("importxpub"), &import_xpub_cmd().ptr(), none);
    registry.must_register(&method("listaccounts"), &list_accounts_cmd().ptr(), none);
    registry.must_register(
        &method("listaddresstransactions"),
        &list_address_transactions_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listalltransactions"),
        &list_all_transactions_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listlockunspent"),
        &list_lock_unspent_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listreceivedbyaccount"),
        &list_received_by_account_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listreceivedbyaddress"),
        &list_received_by_address_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listsinceblock"),
        &list_since_block_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("listtransactions"),
        &list_transactions_cmd().ptr(),
        none,
    );
    registry.must_register(&method("listunspent"), &list_unspent_cmd().ptr(), none);
    registry.must_register(&method("lockaccount"), &lock_account_cmd().ptr(), none);
    registry.must_register(&method("lockunspent"), &lock_unspent_cmd().ptr(), none);
    registry.must_register(&method("mixaccount"), &mix_account_cmd().ptr(), none);
    registry.must_register(&method("mixoutput"), &mix_output_cmd().ptr(), none);
    registry.must_register(
        &method("purchaseticket"),
        &purchase_ticket_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("processunmanagedticket"),
        &process_unmanaged_ticket_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("redeemmultisigout"),
        &redeem_multisig_out_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("redeemmultisigouts"),
        &redeem_multisig_outs_cmd().ptr(),
        none,
    );
    registry.must_register(&method("renameaccount"), &rename_account_cmd().ptr(), none);
    registry.must_register(&method("rescanwallet"), &rescan_wallet_cmd().ptr(), none);
    registry.must_register(&method("sendfrom"), &send_from_cmd().ptr(), none);
    registry.must_register(
        &method("sendfromtreasury"),
        &send_from_treasury_cmd().ptr(),
        none,
    );
    registry.must_register(&method("sendmany"), &send_many_cmd().ptr(), none);
    registry.must_register(&method("sendtoaddress"), &send_to_address_cmd().ptr(), none);
    registry.must_register(
        &method("sendtomultisig"),
        &send_to_multisig_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("sendtotreasury"),
        &send_to_treasury_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("setaccountpassphrase"),
        &set_account_passphrase_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("setdisapprovepercent"),
        &set_disapprove_percent_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("settreasurypolicy"),
        &set_treasury_policy_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("settspendpolicy"),
        &set_tspend_policy_cmd().ptr(),
        none,
    );
    registry.must_register(&method("settxfee"), &set_tx_fee_cmd().ptr(), none);
    registry.must_register(&method("setvotechoice"), &set_vote_choice_cmd().ptr(), none);
    registry.must_register(&method("signmessage"), &sign_message_cmd().ptr(), none);
    registry.must_register(
        &method("signrawtransaction"),
        &sign_raw_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("signrawtransactions"),
        &sign_raw_transactions_cmd().ptr(),
        none,
    );
    registry.must_register(&method("spendoutputs"), &spend_outputs_cmd().ptr(), none);
    registry.must_register(&method("sweepaccount"), &sweep_account_cmd().ptr(), none);
    registry.must_register(&method("syncstatus"), &sync_status_cmd().ptr(), none);
    registry.must_register(&method("ticketinfo"), &ticket_info_cmd().ptr(), none);
    registry.must_register(
        &method("treasurypolicy"),
        &treasury_policy_cmd().ptr(),
        none,
    );
    registry.must_register(&method("tspendpolicy"), &tspend_policy_cmd().ptr(), none);
    registry.must_register(&method("unlockaccount"), &unlock_account_cmd().ptr(), none);
    registry.must_register(
        &method("validatepredcp0005cf"),
        &validate_pre_dcp0005_cf_cmd().ptr(),
        none,
    );
    registry.must_register(&method("walletinfo"), &wallet_info_cmd().ptr(), none);
    registry.must_register(
        &method("walletislocked"),
        &wallet_is_locked_cmd().ptr(),
        none,
    );
    registry.must_register(&method("walletlock"), &wallet_lock_cmd().ptr(), none);
    registry.must_register(
        &method("walletpassphrase"),
        &wallet_passphrase_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("walletpassphrasechange"),
        &wallet_passphrase_change_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("walletpubpassphrasechange"),
        &wallet_pub_passphrase_change_cmd().ptr(),
        none,
    );
}

/// Register the 18 `dcrd` JSON-RPC commands also implemented by dcrwallet.
pub fn register_dcrd_cmds(registry: &mut Registry) {
    let none = UsageFlag(0);
    registry.must_register(
        &method("createrawtransaction"),
        &create_raw_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(&method("debuglevel"), &debug_level_cmd().ptr(), none);
    registry.must_register(&method("getbestblock"), &get_best_block_cmd().ptr(), none);
    registry.must_register(
        &method("getbestblockhash"),
        &get_best_block_hash_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getblockcount"), &get_block_count_cmd().ptr(), none);
    registry.must_register(&method("getblockhash"), &get_block_hash_cmd().ptr(), none);
    registry.must_register(
        &method("getblockheader"),
        &get_block_header_cmd().ptr(),
        none,
    );
    registry.must_register(&method("getblock"), &get_block_cmd().ptr(), none);
    registry.must_register(&method("getcfilterv2"), &get_cfilter_v2_cmd().ptr(), none);
    registry.must_register(&method("getcurrentnet"), &get_current_net_cmd().ptr(), none);
    registry.must_register(&method("getinfo"), &get_info_cmd().ptr(), none);
    registry.must_register(&method("getpeerinfo"), &get_peer_info_cmd().ptr(), none);
    registry.must_register(&method("gettxout"), &get_tx_out_cmd().ptr(), none);
    registry.must_register(&method("help"), &help_cmd().ptr(), none);
    registry.must_register(
        &method("sendrawtransaction"),
        &send_raw_transaction_cmd().ptr(),
        none,
    );
    registry.must_register(
        &method("validateaddress"),
        &validate_address_cmd().ptr(),
        none,
    );
    registry.must_register(&method("verifymessage"), &verify_message_cmd().ptr(), none);
    registry.must_register(&method("version"), &version_cmd().ptr(), none);
}

/// Register websocket-only JSON-RPC commands implemented by dcrwallet.
pub fn register_ws_cmds(registry: &mut Registry) {
    registry.must_register(
        &method("authenticate"),
        &authenticate_cmd().ptr(),
        UF_WEBSOCKET_ONLY,
    );
}

/// Register every standard dcrwallet JSON-RPC command (85 wallet + 18 `dcrd`
/// + 1 websocket = 104 commands), matching dcrwallet's `init` function.
pub fn register_all(registry: &mut Registry) {
    register_wallet_cmds(registry);
    register_dcrd_cmds(registry);
    register_ws_cmds(registry);
}

/// Register dcr-purse's `backupwallet` JSON-RPC extension (ADR-0018).
pub fn register_backup_wallet_cmd(registry: &mut Registry) {
    registry.must_register(
        &method("backupwallet"),
        &backup_wallet_cmd().ptr(),
        UsageFlag(0),
    );
}
