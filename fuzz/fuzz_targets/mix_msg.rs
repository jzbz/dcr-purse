// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! StakeShuffle mixing message fuzz target: wire decoding, re-encoding,
//! signature verification, mixpool acceptance, PR size limiting, constant-time
//! search, and coinjoin script validation on arbitrary peer-supplied bytes.

#![no_main]

use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_mixing::{MixBlockChain, Pool, PoolMessage, no_mempool_spent, verify_signed_message};
use dcroxide_wire::{MIX_VERSION, Message, decode_message_payload};
use libfuzzer_sys::fuzz_target;
use purse_mixclient::{
    const_time_slot_search, constant_time_output_search, size_limit_prs, validate_merged_coinjoin,
};

struct FuzzChain(Params);

impl MixBlockChain for FuzzChain {
    fn current_tip(&self) -> (Hash, i64) {
        (Hash::ZERO, 100)
    }

    fn chain_params(&self) -> &Params {
        &self.0
    }
}

const MIX_CMDS: [&str; 8] = [
    "mixpairreq",
    "mixkeyxchg",
    "mixcphrtxt",
    "mixslotres",
    "mixfactpoly",
    "mixdcnet",
    "mixconfirm",
    "mixsecrets",
];

fuzz_target!(|data: &[u8]| {
    let Some((&sel, payload)) = data.split_first() else {
        return;
    };
    let cmd = MIX_CMDS[usize::from(sel & 0x07)];
    let pver = if (sel & 0x08) == 0 {
        MIX_VERSION
    } else {
        MIX_VERSION.saturating_sub(1)
    };

    let Ok(msg) = decode_message_payload(cmd, payload, pver) else {
        return;
    };

    // Round-trip encode at the same protocol version must never panic.
    let _ = msg.encode_payload(pver);
    let _ = msg.mix_hash();

    let pm = match msg {
        Message::MixPairReq(m) => {
            let _ = verify_signed_message(&m);
            let _ = m.pairing();
            let _ = size_limit_prs(std::slice::from_ref(&m));
            PoolMessage::PR(m)
        }
        Message::MixKeyExchange(m) => {
            let _ = verify_signed_message(m.as_ref());
            PoolMessage::KE(m)
        }
        Message::MixCiphertexts(m) => {
            let _ = verify_signed_message(&m);
            PoolMessage::CT(m)
        }
        Message::MixSlotReserve(m) => {
            let _ = verify_signed_message(&m);
            PoolMessage::SR(m)
        }
        Message::MixFactoredPoly(m) => {
            let _ = verify_signed_message(&m);
            let secret = payload.get(..16).unwrap_or(payload);
            let _ = const_time_slot_search(secret, &m.roots);
            PoolMessage::FP(m)
        }
        Message::MixDCNet(m) => {
            let _ = verify_signed_message(&m);
            PoolMessage::DC(m)
        }
        Message::MixConfirm(m) => {
            let _ = verify_signed_message(&m);
            let _ = constant_time_output_search(&m.mix, 1 << 22, 0, &[vec![0u8; 25]]);
            let _ = validate_merged_coinjoin(&m.mix, &[]);
            PoolMessage::CM(m)
        }
        Message::MixSecrets(m) => {
            let _ = verify_signed_message(&m);
            PoolMessage::RS(m)
        }
        _ => return,
    };

    // Feeding an arbitrary decoded message to Pool::accept_message must never panic.
    let _ = pm.mix_hash();
    let mut pool = Pool::new(FuzzChain(simnet_params()), None);
    let _ = pool.accept_message(&pm, 1, &no_mempool_spent);
});
