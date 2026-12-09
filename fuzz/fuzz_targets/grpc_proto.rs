#![no_main]

use libfuzzer_sys::fuzz_target;
use purse_walletrpc as pb;
use purse_walletrpc::Message as _;

fn roundtrip<M: prost::Message + Default + PartialEq>(data: &[u8]) {
    if let Ok(msg) = M::decode(data) {
        let encoded = msg.encode_to_vec();
        let decoded = M::decode(encoded.as_slice()).expect("re-decode valid encoded message");
        assert_eq!(msg, decoded);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, payload)) = data.split_first() else {
        return;
    };
    match selector % 16 {
        0 => roundtrip::<pb::BlockDetails>(payload),
        1 => roundtrip::<pb::TransactionDetails>(payload),
        2 => roundtrip::<pb::GetTransactionsRequest>(payload),
        3 => roundtrip::<pb::GetTicketsRequest>(payload),
        4 => roundtrip::<pb::GetTicketsResponse>(payload),
        5 => roundtrip::<pb::ConstructTransactionRequest>(payload),
        6 => roundtrip::<pb::SignTransactionRequest>(payload),
        7 => roundtrip::<pb::SignTransactionResponse>(payload),
        8 => roundtrip::<pb::PurchaseTicketsRequest>(payload),
        9 => roundtrip::<pb::DecodeRawTransactionResponse>(payload),
        10 => roundtrip::<pb::CreateWalletRequest>(payload),
        11 => roundtrip::<pb::RpcSyncRequest>(payload),
        12 => roundtrip::<pb::SpvSyncRequest>(payload),
        13 => roundtrip::<pb::SpvSyncResponse>(payload),
        14 => roundtrip::<pb::TransactionNotificationsResponse>(payload),
        _ => roundtrip::<pb::ConfirmationNotificationsRequest>(payload),
    }
});
