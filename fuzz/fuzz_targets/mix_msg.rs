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
use dcroxide_wire::{MIX_VERSION, Message, MixPairReqUTXO, MsgMixPairReq, decode_message_payload};
use libfuzzer_sys::fuzz_target;
use purse_mixclient::{
    const_time_slot_search, constant_time_output_search, size_limit_prs, validate_merged_coinjoin,
    validate_merged_coinjoin_all_blamed,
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
            // Exercise multi-peer size limiting, MAX_PEERS (64), and Q4 truncation.
            let count = (usize::from(sel >> 4) * 5).clamp(1, 70);
            let mut prs = Vec::with_capacity(count);
            for i in 0..count {
                let mut pr = m.clone();
                pr.identity[0] = pr.identity[0].wrapping_add(i as u8);
                prs.push(pr);
            }
            if let Some((kept, excluded)) = size_limit_prs(&prs) {
                assert!(kept.len() + excluded.len() <= prs.len());
            }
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
            let empty_res = validate_merged_coinjoin(&m.mix, &[]);
            if !m.mix.tx_in.is_empty() {
                assert!(empty_res.is_err());
                assert!(!validate_merged_coinjoin_all_blamed(&m.mix, &[]).is_empty());
            }
            // Synthesize a matching PR covering `m.mix` inputs so script
            // execution and opcode validation paths are exercised.
            let utxos: Vec<MixPairReqUTXO> = m
                .mix
                .tx_in
                .iter()
                .take(16)
                .enumerate()
                .map(|(i, txin)| MixPairReqUTXO {
                    out_point: txin.previous_out_point,
                    script: Vec::new(),
                    pub_key: payload.get(..33).unwrap_or(&[0x02; 33]).to_vec(),
                    signature: Vec::new(),
                    opcode: payload.get(i).copied().unwrap_or(0),
                })
                .collect();
            let synth_pr = MsgMixPairReq {
                signature: [0u8; 64],
                identity: m.identity,
                expiry: 1000,
                mix_amount: 1 << 22,
                script_class: String::from("P2PKH"),
                tx_version: m.mix.version,
                lock_time: m.mix.lock_time,
                message_count: 1,
                input_value: 1 << 22,
                utxos,
                change: None,
                flags: 0,
                pairing_flags: 0,
            };
            let _ = validate_merged_coinjoin(&m.mix, std::slice::from_ref(&synth_pr));
            let _ = validate_merged_coinjoin_all_blamed(&m.mix, std::slice::from_ref(&synth_pr));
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
