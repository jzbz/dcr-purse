// SPDX-License-Identifier: ISC
//! Wallet JSON-RPC result descriptors mirroring dcrwallet's
//! `rpc/jsonrpc/types/results.go`.

use dcroxide_dcrjson::GoType;

use crate::{f, named_str, strukt};

/// `ListTransactionsTxType` value for a regular transaction (`LTTTRegular`).
pub const LTTT_REGULAR: &str = "regular";
/// `ListTransactionsTxType` value for a ticket (`LTTTTicket`).
pub const LTTT_TICKET: &str = "ticket";
/// `ListTransactionsTxType` value for a vote (`LTTTVote`).
pub const LTTT_VOTE: &str = "vote";
/// `ListTransactionsTxType` value for a revocation (`LTTTRevocation`).
pub const LTTT_REVOCATION: &str = "revocation";

/// Descriptor for dcrwallet `types.ListTransactionsTxType`.
pub fn list_transactions_tx_type() -> GoType {
    named_str("ListTransactionsTxType")
}

/// Descriptor for dcrwallet `types.FundRawTransactionResult`.
pub fn fund_raw_transaction_result() -> GoType {
    strukt(
        "FundRawTransactionResult",
        vec![
            f("Hex", GoType::String).with_json_tag("hex"),
            f("Fee", GoType::Float64).with_json_tag("fee"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetAccountBalanceResult`.
pub fn get_account_balance_result() -> GoType {
    strukt(
        "GetAccountBalanceResult",
        vec![
            f("AccountName", GoType::String).with_json_tag("accountname"),
            f("ImmatureCoinbaseRewards", GoType::Float64).with_json_tag("immaturecoinbaserewards"),
            f("ImmatureStakeGeneration", GoType::Float64).with_json_tag("immaturestakegeneration"),
            f("LockedByTickets", GoType::Float64).with_json_tag("lockedbytickets"),
            f("Spendable", GoType::Float64).with_json_tag("spendable"),
            f("Total", GoType::Float64).with_json_tag("total"),
            f("Unconfirmed", GoType::Float64).with_json_tag("unconfirmed"),
            f("VotingAuthority", GoType::Float64).with_json_tag("votingauthority"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetBalanceResult`.
pub fn get_balance_result() -> GoType {
    strukt(
        "GetBalanceResult",
        vec![
            f("Balances", get_account_balance_result().slice()).with_json_tag("balances"),
            f("BlockHash", GoType::String).with_json_tag("blockhash"),
            f("TotalImmatureCoinbaseRewards", GoType::Float64)
                .with_json_tag("totalimmaturecoinbaserewards,omitempty"),
            f("TotalImmatureStakeGeneration", GoType::Float64)
                .with_json_tag("totalimmaturestakegeneration,omitempty"),
            f("TotalLockedByTickets", GoType::Float64)
                .with_json_tag("totallockedbytickets,omitempty"),
            f("TotalSpendable", GoType::Float64).with_json_tag("totalspendable,omitempty"),
            f("CumulativeTotal", GoType::Float64).with_json_tag("cumulativetotal,omitempty"),
            f("TotalUnconfirmed", GoType::Float64).with_json_tag("totalunconfirmed,omitempty"),
            f("TotalVotingAuthority", GoType::Float64)
                .with_json_tag("totalvotingauthority,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetMultisigOutInfoResult`.
pub fn get_multisig_out_info_result() -> GoType {
    strukt(
        "GetMultisigOutInfoResult",
        vec![
            f("Address", GoType::String).with_json_tag("address"),
            f("RedeemScript", GoType::String).with_json_tag("redeemscript"),
            f("M", GoType::Uint8).with_json_tag("m"),
            f("N", GoType::Uint8).with_json_tag("n"),
            f("Pubkeys", GoType::String.slice()).with_json_tag("pubkeys"),
            f("TxHash", GoType::String).with_json_tag("txhash"),
            f("BlockHeight", GoType::Uint32).with_json_tag("blockheight"),
            f("BlockHash", GoType::String).with_json_tag("blockhash"),
            f("Spent", GoType::Bool).with_json_tag("spent"),
            f("SpentBy", GoType::String).with_json_tag("spentby"),
            f("SpentByIndex", GoType::Uint32).with_json_tag("spentbyindex"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateMultiSigResult`.
pub fn create_multisig_result() -> GoType {
    strukt(
        "CreateMultiSigResult",
        vec![
            f("Address", GoType::String).with_json_tag("address"),
            f("RedeemScript", GoType::String).with_json_tag("redeemScript"),
        ],
    )
}

/// Descriptor for dcrwallet `types.CreateSignatureResult`.
pub fn create_signature_result() -> GoType {
    strukt(
        "CreateSignatureResult",
        vec![
            f("Signature", GoType::String).with_json_tag("signature"),
            f("PublicKey", GoType::String).with_json_tag("publickey"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetPeerInfoResult`.
pub fn get_peer_info_result() -> GoType {
    strukt(
        "GetPeerInfoResult",
        vec![
            f("ID", GoType::Int32).with_json_tag("id"),
            f("Addr", GoType::String).with_json_tag("addr"),
            f("AddrLocal", GoType::String).with_json_tag("addrlocal"),
            f("Services", GoType::String).with_json_tag("services"),
            f("Version", GoType::Uint32).with_json_tag("version"),
            f("SubVer", GoType::String).with_json_tag("subver"),
            f("StartingHeight", GoType::Int64).with_json_tag("startingheight"),
            f("BanScore", GoType::Int32).with_json_tag("banscore"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetStakeInfoResult`.
pub fn get_stake_info_result() -> GoType {
    strukt(
        "GetStakeInfoResult",
        vec![
            f("BlockHeight", GoType::Int64).with_json_tag("blockheight"),
            f("Difficulty", GoType::Float64).with_json_tag("difficulty"),
            f("TotalSubsidy", GoType::Float64).with_json_tag("totalsubsidy"),
            f("OwnMempoolTix", GoType::Uint32).with_json_tag("ownmempooltix"),
            f("Immature", GoType::Uint32).with_json_tag("immature"),
            f("Unspent", GoType::Uint32).with_json_tag("unspent"),
            f("Voted", GoType::Uint32).with_json_tag("voted"),
            f("Revoked", GoType::Uint32).with_json_tag("revoked"),
            f("UnspentExpired", GoType::Uint32).with_json_tag("unspentexpired"),
            f("PoolSize", GoType::Uint32).with_json_tag("poolsize,omitempty"),
            f("AllMempoolTix", GoType::Uint32).with_json_tag("allmempooltix,omitempty"),
            f("Live", GoType::Uint32).with_json_tag("live,omitempty"),
            f("ProportionLive", GoType::Float64).with_json_tag("proportionlive,omitempty"),
            f("Missed", GoType::Uint32).with_json_tag("missed,omitempty"),
            f("ProportionMissed", GoType::Float64).with_json_tag("proportionmissed,omitempty"),
            f("Expired", GoType::Uint32).with_json_tag("expired,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetTicketsResult`.
pub fn get_tickets_result() -> GoType {
    strukt(
        "GetTicketsResult",
        vec![f("Hashes", GoType::String.slice()).with_json_tag("hashes")],
    )
}

/// Descriptor for dcrwallet `types.GetTransactionDetailsResult`.
pub fn get_transaction_details_result() -> GoType {
    strukt(
        "GetTransactionDetailsResult",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Address", GoType::String).with_json_tag("address,omitempty"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("Category", GoType::String).with_json_tag("category"),
            f("InvolvesWatchOnly", GoType::Bool).with_json_tag("involveswatchonly,omitempty"),
            f("Fee", GoType::Float64.ptr()).with_json_tag("fee,omitempty"),
            f("Vout", GoType::Uint32).with_json_tag("vout"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetTransactionResult`.
pub fn get_transaction_result() -> GoType {
    strukt(
        "GetTransactionResult",
        vec![
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("Fee", GoType::Float64).with_json_tag("fee,omitempty"),
            f("Confirmations", GoType::Int64).with_json_tag("confirmations"),
            f("BlockHash", GoType::String).with_json_tag("blockhash"),
            f("BlockIndex", GoType::Int64).with_json_tag("blockindex"),
            f("BlockTime", GoType::Int64).with_json_tag("blocktime"),
            f("TxID", GoType::String).with_json_tag("txid"),
            f("WalletConflicts", GoType::String.slice()).with_json_tag("walletconflicts"),
            f("Time", GoType::Int64).with_json_tag("time"),
            f("TimeReceived", GoType::Int64).with_json_tag("timereceived"),
            f("Details", get_transaction_details_result().slice()).with_json_tag("details"),
            f("Hex", GoType::String).with_json_tag("hex"),
            f("Type", GoType::String).with_json_tag("type"),
            f("TicketStatus", GoType::String).with_json_tag("ticketstatus,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetCFilterV2Result`.
pub fn get_cfilter_v2_result() -> GoType {
    strukt(
        "GetCFilterV2Result",
        vec![
            f("BlockHash", GoType::String).with_json_tag("blockhash"),
            f("Filter", GoType::String).with_json_tag("filter"),
            f("Key", GoType::String).with_json_tag("key"),
        ],
    )
}

/// Descriptor for dcrwallet `types.VoteChoice`.
pub fn vote_choice() -> GoType {
    strukt(
        "VoteChoice",
        vec![
            f("AgendaID", GoType::String).with_json_tag("agendaid"),
            f("AgendaDescription", GoType::String).with_json_tag("agendadescription,omitempty"),
            f("ChoiceID", GoType::String).with_json_tag("choiceid"),
            f("ChoiceDescription", GoType::String).with_json_tag("choicedescription,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.GetVoteChoicesResult`.
pub fn get_vote_choices_result() -> GoType {
    strukt(
        "GetVoteChoicesResult",
        vec![
            f("Version", GoType::Uint32).with_json_tag("version"),
            f("Choices", vote_choice().slice()).with_json_tag("choices"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SyncStatusResult`.
pub fn sync_status_result() -> GoType {
    strukt(
        "SyncStatusResult",
        vec![
            f("Synced", GoType::Bool).with_json_tag("synced"),
            f("InitialBlockDownload", GoType::Bool).with_json_tag("initialblockdownload"),
            f("HeadersFetchProgress", GoType::Float32).with_json_tag("headersfetchprogress"),
        ],
    )
}

/// Descriptor for dcrwallet `types.InfoResult`.
pub fn info_result() -> GoType {
    strukt(
        "InfoResult",
        vec![
            f("Version", GoType::Int32).with_json_tag("version"),
            f("ProtocolVersion", GoType::Int32).with_json_tag("protocolversion"),
            f("WalletVersion", GoType::Int32).with_json_tag("walletversion"),
            f("Balance", GoType::Float64).with_json_tag("balance"),
            f("Blocks", GoType::Int32).with_json_tag("blocks"),
            f("TimeOffset", GoType::Int64).with_json_tag("timeoffset"),
            f("Connections", GoType::Int32).with_json_tag("connections"),
            f("Proxy", GoType::String).with_json_tag("proxy"),
            f("Difficulty", GoType::Float64).with_json_tag("difficulty"),
            f("TestNet", GoType::Bool).with_json_tag("testnet"),
            f("KeypoolOldest", GoType::Int64).with_json_tag("keypoololdest"),
            f("KeypoolSize", GoType::Int32).with_json_tag("keypoolsize"),
            f("UnlockedUntil", GoType::Int64).with_json_tag("unlocked_until"),
            f("PaytxFee", GoType::Float64).with_json_tag("paytxfee"),
            f("RelayFee", GoType::Float64).with_json_tag("relayfee"),
            f("Errors", GoType::String).with_json_tag("errors"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListTransactionsResult`.
pub fn list_transactions_result() -> GoType {
    strukt(
        "ListTransactionsResult",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Address", GoType::String).with_json_tag("address,omitempty"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("BlockHash", GoType::String).with_json_tag("blockhash,omitempty"),
            f("BlockIndex", GoType::Int64.ptr()).with_json_tag("blockindex,omitempty"),
            f("BlockTime", GoType::Int64).with_json_tag("blocktime,omitempty"),
            f("Category", GoType::String).with_json_tag("category"),
            f("Confirmations", GoType::Int64).with_json_tag("confirmations"),
            f("Fee", GoType::Float64.ptr()).with_json_tag("fee,omitempty"),
            f("Generated", GoType::Bool).with_json_tag("generated,omitempty"),
            f("InvolvesWatchOnly", GoType::Bool).with_json_tag("involveswatchonly,omitempty"),
            f("Time", GoType::Int64).with_json_tag("time"),
            f("TimeReceived", GoType::Int64).with_json_tag("timereceived"),
            f("TxID", GoType::String).with_json_tag("txid"),
            f("TxType", list_transactions_tx_type().ptr()).with_json_tag("txtype,omitempty"),
            f("Vout", GoType::Uint32).with_json_tag("vout"),
            f("WalletConflicts", GoType::String.slice()).with_json_tag("walletconflicts"),
            f("Comment", GoType::String).with_json_tag("comment,omitempty"),
            f("OtherAccount", GoType::String).with_json_tag("otheraccount,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListReceivedByAccountResult`.
pub fn list_received_by_account_result() -> GoType {
    strukt(
        "ListReceivedByAccountResult",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("Confirmations", GoType::Uint64).with_json_tag("confirmations"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListReceivedByAddressResult`.
pub fn list_received_by_address_result() -> GoType {
    strukt(
        "ListReceivedByAddressResult",
        vec![
            f("Account", GoType::String).with_json_tag("account"),
            f("Address", GoType::String).with_json_tag("address"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("Confirmations", GoType::Uint64).with_json_tag("confirmations"),
            f("TxIDs", GoType::String.slice()).with_json_tag("txids,omitempty"),
            f("InvolvesWatchonly", GoType::Bool).with_json_tag("involvesWatchonly,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListSinceBlockResult`.
pub fn list_since_block_result() -> GoType {
    strukt(
        "ListSinceBlockResult",
        vec![
            f("Transactions", list_transactions_result().slice()).with_json_tag("transactions"),
            f("LastBlock", GoType::String).with_json_tag("lastblock"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ListUnspentResult`.
pub fn list_unspent_result() -> GoType {
    strukt(
        "ListUnspentResult",
        vec![
            f("TxID", GoType::String).with_json_tag("txid"),
            f("Vout", GoType::Uint32).with_json_tag("vout"),
            f("Tree", GoType::Int8).with_json_tag("tree"),
            f("TxType", GoType::Int).with_json_tag("txtype"),
            f("Address", GoType::String).with_json_tag("address"),
            f("Account", GoType::String).with_json_tag("account"),
            f("ScriptPubKey", GoType::String).with_json_tag("scriptPubKey"),
            f("RedeemScript", GoType::String).with_json_tag("redeemScript,omitempty"),
            f("Amount", GoType::Float64).with_json_tag("amount"),
            f("Confirmations", GoType::Int64).with_json_tag("confirmations"),
            f("Spendable", GoType::Bool).with_json_tag("spendable"),
        ],
    )
}

/// Descriptor for dcrwallet `types.RedeemMultiSigOutResult`.
pub fn redeem_multisig_out_result() -> GoType {
    strukt(
        "RedeemMultiSigOutResult",
        vec![
            f("Hex", GoType::String).with_json_tag("hex"),
            f("Complete", GoType::Bool).with_json_tag("complete"),
            f("Errors", sign_raw_transaction_error().slice()).with_json_tag("errors,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.RedeemMultiSigOutsResult`.
pub fn redeem_multisig_outs_result() -> GoType {
    strukt(
        "RedeemMultiSigOutsResult",
        vec![f("Results", redeem_multisig_out_result().slice()).with_json_tag("results")],
    )
}

/// Descriptor for dcrwallet `types.SendToMultiSigResult`.
pub fn send_to_multisig_result() -> GoType {
    strukt(
        "SendToMultiSigResult",
        vec![
            f("TxHash", GoType::String).with_json_tag("txhash"),
            f("Address", GoType::String).with_json_tag("address"),
            f("RedeemScript", GoType::String).with_json_tag("redeemscript"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignRawTransactionError`.
pub fn sign_raw_transaction_error() -> GoType {
    strukt(
        "SignRawTransactionError",
        vec![
            f("TxID", GoType::String).with_json_tag("txid"),
            f("Vout", GoType::Uint32).with_json_tag("vout"),
            f("ScriptSig", GoType::String).with_json_tag("scriptSig"),
            f("Sequence", GoType::Uint32).with_json_tag("sequence"),
            f("Error", GoType::String).with_json_tag("error"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignRawTransactionResult`.
pub fn sign_raw_transaction_result() -> GoType {
    strukt(
        "SignRawTransactionResult",
        vec![
            f("Hex", GoType::String).with_json_tag("hex"),
            f("Complete", GoType::Bool).with_json_tag("complete"),
            f("Errors", sign_raw_transaction_error().slice()).with_json_tag("errors,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignedTransaction`.
pub fn signed_transaction() -> GoType {
    strukt(
        "SignedTransaction",
        vec![
            f("SigningResult", sign_raw_transaction_result()).with_json_tag("signingresult"),
            f("Sent", GoType::Bool).with_json_tag("sent"),
            f("TxHash", GoType::String.ptr()).with_json_tag("txhash,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.SignRawTransactionsResult`.
pub fn sign_raw_transactions_result() -> GoType {
    strukt(
        "SignRawTransactionsResult",
        vec![f("Results", signed_transaction().slice()).with_json_tag("results")],
    )
}

/// Descriptor for dcrwallet `types.SweepAccountResult`.
pub fn sweep_account_result() -> GoType {
    strukt(
        "SweepAccountResult",
        vec![
            f("UnsignedTransaction", GoType::String).with_json_tag("unsignedtransaction"),
            f("TotalPreviousOutputAmount", GoType::Float64)
                .with_json_tag("totalpreviousoutputamount"),
            f("TotalOutputAmount", GoType::Float64).with_json_tag("totaloutputamount"),
            f("EstimatedSignedSize", GoType::Uint32).with_json_tag("estimatedsignedsize"),
        ],
    )
}

/// Descriptor for dcrwallet `types.TicketInfoResult`.
pub fn ticket_info_result() -> GoType {
    strukt(
        "TicketInfoResult",
        vec![
            f("Hash", GoType::String).with_json_tag("hash"),
            f("Cost", GoType::Float64).with_json_tag("cost"),
            f("VotingAddress", GoType::String).with_json_tag("votingaddress"),
            f("Status", GoType::String).with_json_tag("status"),
            f("BlockHash", GoType::String).with_json_tag("blockhash,omitempty"),
            f("BlockHeight", GoType::Int32).with_json_tag("blockheight"),
            f("Vote", GoType::String).with_json_tag("vote,omitempty"),
            f("Revocation", GoType::String).with_json_tag("revocation,omitempty"),
            f("Choices", vote_choice().slice()).with_json_tag("choices,omitempty"),
            f("VSPHost", GoType::String).with_json_tag("vsphost,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.TreasuryPolicyResult`.
pub fn treasury_policy_result() -> GoType {
    strukt(
        "TreasuryPolicyResult",
        vec![
            f("Key", GoType::String).with_json_tag("key"),
            f("Policy", GoType::String).with_json_tag("policy"),
            f("Ticket", GoType::String).with_json_tag("ticket,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.TSpendPolicyResult`.
pub fn tspend_policy_result() -> GoType {
    strukt(
        "TSpendPolicyResult",
        vec![
            f("Hash", GoType::String).with_json_tag("hash"),
            f("Policy", GoType::String).with_json_tag("policy"),
            f("Ticket", GoType::String).with_json_tag("ticket,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.ValidateAddressResult`.
pub fn validate_address_result() -> GoType {
    strukt(
        "ValidateAddressResult",
        vec![
            f("IsValid", GoType::Bool).with_json_tag("isvalid"),
            f("Address", GoType::String).with_json_tag("address,omitempty"),
            f("IsMine", GoType::Bool).with_json_tag("ismine,omitempty"),
            f("IsWatchOnly", GoType::Bool).with_json_tag("iswatchonly,omitempty"),
            f("IsScript", GoType::Bool).with_json_tag("isscript,omitempty"),
            f("PubKeyAddr", GoType::String).with_json_tag("pubkeyaddr,omitempty"),
            f("PubKey", GoType::String).with_json_tag("pubkey,omitempty"),
            f("IsCompressed", GoType::Bool).with_json_tag("iscompressed,omitempty"),
            f("Account", GoType::String).with_json_tag("account,omitempty"),
            f("Addresses", GoType::String.slice()).with_json_tag("addresses,omitempty"),
            f("Hex", GoType::String).with_json_tag("hex,omitempty"),
            f("Script", GoType::String).with_json_tag("script,omitempty"),
            f("SigsRequired", GoType::Int32).with_json_tag("sigsrequired,omitempty"),
            f("AccountN", GoType::Uint32.ptr()).with_json_tag("accountn,omitempty"),
            f("Branch", GoType::Uint32.ptr()).with_json_tag("branch,omitempty"),
            f("Index", GoType::Uint32.ptr()).with_json_tag("index,omitempty"),
        ],
    )
}

/// Descriptor for dcrwallet `types.WalletInfoResult`.
pub fn wallet_info_result() -> GoType {
    strukt(
        "WalletInfoResult",
        vec![
            f("DaemonConnected", GoType::Bool).with_json_tag("daemonconnected"),
            f("SPV", GoType::Bool).with_json_tag("spv"),
            f("Unlocked", GoType::Bool).with_json_tag("unlocked"),
            f("CoinType", GoType::Uint32).with_json_tag("cointype,omitempty"),
            f("TxFee", GoType::Float64).with_json_tag("txfee"),
            f("VoteBits", GoType::Uint16).with_json_tag("votebits"),
            f("VoteBitsExtended", GoType::String).with_json_tag("votebitsextended"),
            f("VoteVersion", GoType::Uint32).with_json_tag("voteversion"),
            f("Voting", GoType::Bool).with_json_tag("voting"),
            f("VSP", GoType::String).with_json_tag("vsp"),
            f("ManualTickets", GoType::Bool).with_json_tag("manualtickets"),
            f("BirthHash", GoType::String).with_json_tag("birthhash"),
            f("BirthHeight", GoType::Uint32).with_json_tag("birthheight"),
        ],
    )
}

/// Descriptor for dcrwallet `types.AccountUnlockedResult`.
pub fn account_unlocked_result() -> GoType {
    strukt(
        "AccountUnlockedResult",
        vec![
            f("Encrypted", GoType::Bool).with_json_tag("encrypted"),
            f("Unlocked", GoType::Bool.ptr()).with_json_tag("unlocked,omitempty"),
        ],
    )
}

/// Descriptor alias for dcrwallet `types.InfoWalletResult = InfoResult`.
pub fn info_wallet_result() -> GoType {
    info_result()
}

/// Descriptor alias for dcrwallet `types.ValidateAddressWalletResult = ValidateAddressResult`.
pub fn validate_address_wallet_result() -> GoType {
    validate_address_result()
}

/// Process-wide [`OnceLock`](std::sync::OnceLock)-cached immutable `&'static GoType`
/// descriptors for every JSON-RPC result type and slice wrapper, avoiding
/// per-response heap allocation of descriptor trees.
pub mod cached {
    use std::sync::OnceLock;

    use dcroxide_dcrjson::GoType;

    macro_rules! cached_result {
        ($(#[$meta:meta])* $name:ident => $ctor:expr) => {
            $(#[$meta])*
            #[must_use]
            pub fn $name() -> &'static GoType {
                static CACHE: OnceLock<GoType> = OnceLock::new();
                CACHE.get_or_init(|| $ctor)
            }
        };
    }

    cached_result!(/// Cached [`super::fund_raw_transaction_result`].
        fund_raw_transaction_result => super::fund_raw_transaction_result());
    cached_result!(/// Cached [`super::get_account_balance_result`].
        get_account_balance_result => super::get_account_balance_result());
    cached_result!(/// Cached [`super::get_balance_result`].
        get_balance_result => super::get_balance_result());
    cached_result!(/// Cached [`super::get_multisig_out_info_result`].
        get_multisig_out_info_result => super::get_multisig_out_info_result());
    cached_result!(/// Cached [`super::create_multisig_result`].
        create_multisig_result => super::create_multisig_result());
    cached_result!(/// Cached [`super::create_signature_result`].
        create_signature_result => super::create_signature_result());
    cached_result!(/// Cached [`super::get_peer_info_result`].
        get_peer_info_result => super::get_peer_info_result());
    cached_result!(/// Cached slice of [`super::get_peer_info_result`].
        get_peer_info_result_slice => super::get_peer_info_result().slice());
    cached_result!(/// Cached [`super::get_stake_info_result`].
        get_stake_info_result => super::get_stake_info_result());
    cached_result!(/// Cached [`super::get_tickets_result`].
        get_tickets_result => super::get_tickets_result());
    cached_result!(/// Cached [`super::get_transaction_result`].
        get_transaction_result => super::get_transaction_result());
    cached_result!(/// Cached [`super::get_cfilter_v2_result`].
        get_cfilter_v2_result => super::get_cfilter_v2_result());
    cached_result!(/// Cached [`super::get_vote_choices_result`].
        get_vote_choices_result => super::get_vote_choices_result());
    cached_result!(/// Cached [`super::sync_status_result`].
        sync_status_result => super::sync_status_result());
    cached_result!(/// Cached [`super::info_result`].
        info_result => super::info_result());
    cached_result!(/// Cached [`super::list_transactions_result`].
        list_transactions_result => super::list_transactions_result());
    cached_result!(/// Cached slice of [`super::list_transactions_result`].
        list_transactions_result_slice => super::list_transactions_result().slice());
    cached_result!(/// Cached [`super::list_received_by_account_result`].
        list_received_by_account_result => super::list_received_by_account_result());
    cached_result!(/// Cached slice of [`super::list_received_by_account_result`].
        list_received_by_account_result_slice => super::list_received_by_account_result().slice());
    cached_result!(/// Cached [`super::list_received_by_address_result`].
        list_received_by_address_result => super::list_received_by_address_result());
    cached_result!(/// Cached slice of [`super::list_received_by_address_result`].
        list_received_by_address_result_slice => super::list_received_by_address_result().slice());
    cached_result!(/// Cached [`super::list_since_block_result`].
        list_since_block_result => super::list_since_block_result());
    cached_result!(/// Cached [`super::list_unspent_result`].
        list_unspent_result => super::list_unspent_result());
    cached_result!(/// Cached slice of [`super::list_unspent_result`].
        list_unspent_result_slice => super::list_unspent_result().slice());
    cached_result!(/// Cached [`super::redeem_multisig_out_result`].
        redeem_multisig_out_result => super::redeem_multisig_out_result());
    cached_result!(/// Cached [`super::redeem_multisig_outs_result`].
        redeem_multisig_outs_result => super::redeem_multisig_outs_result());
    cached_result!(/// Cached [`super::send_to_multisig_result`].
        send_to_multisig_result => super::send_to_multisig_result());
    cached_result!(/// Cached [`super::sign_raw_transaction_result`].
        sign_raw_transaction_result => super::sign_raw_transaction_result());
    cached_result!(/// Cached [`super::sign_raw_transactions_result`].
        sign_raw_transactions_result => super::sign_raw_transactions_result());
    cached_result!(/// Cached [`super::sweep_account_result`].
        sweep_account_result => super::sweep_account_result());
    cached_result!(/// Cached [`super::ticket_info_result`].
        ticket_info_result => super::ticket_info_result());
    cached_result!(/// Cached slice of [`super::ticket_info_result`].
        ticket_info_result_slice => super::ticket_info_result().slice());
    cached_result!(/// Cached [`super::treasury_policy_result`].
        treasury_policy_result => super::treasury_policy_result());
    cached_result!(/// Cached slice of [`super::treasury_policy_result`].
        treasury_policy_result_slice => super::treasury_policy_result().slice());
    cached_result!(/// Cached [`super::tspend_policy_result`].
        tspend_policy_result => super::tspend_policy_result());
    cached_result!(/// Cached slice of [`super::tspend_policy_result`].
        tspend_policy_result_slice => super::tspend_policy_result().slice());
    cached_result!(/// Cached [`super::validate_address_result`].
        validate_address_result => super::validate_address_result());
    cached_result!(/// Cached [`super::wallet_info_result`].
        wallet_info_result => super::wallet_info_result());
    cached_result!(/// Cached [`super::account_unlocked_result`].
        account_unlocked_result => super::account_unlocked_result());
    cached_result!(/// Cached [`crate::methods::create_unsigned_ticket_result`].
        create_unsigned_ticket_result => crate::methods::create_unsigned_ticket_result());
}
