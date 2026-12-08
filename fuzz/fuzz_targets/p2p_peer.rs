// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

#![no_main]

use dcroxide_addrmgr::AddrManager;
use dcroxide_chainhash::Hash;
use dcroxide_wire::{CurrencyNet, Message, ServiceFlag, read_message};
use libfuzzer_sys::fuzz_target;
use purse_p2p::{parse_seeder_response, validate_headers_msg};

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let selector = data[0] % 3;
    let body = &data[1..];
    match selector {
        0 => {
            // Hostile peer wire frame decoding across protocol versions 9, 10, 11.
            let pver = match body.first().copied().unwrap_or(0) % 3 {
                0 => 9,
                1 => 10,
                _ => 11,
            };
            let net = match body.get(1).copied().unwrap_or(0) % 4 {
                0 => CurrencyNet::MAIN_NET,
                1 => CurrencyNet::TEST_NET3,
                2 => CurrencyNet::SIM_NET,
                _ => CurrencyNet::REG_NET,
            };
            if body.len() > 2
                && let Ok((msg, _)) = read_message(&body[2..], pver, net)
            {
                let _ = msg.command();
                let _ = msg.mix_hash();
                if let Message::Headers(h) = msg {
                    let loc = [Hash::default()];
                    let _ = validate_headers_msg(&h.headers, true, 100, Some(&loc));
                    let _ = validate_headers_msg(&h.headers, true, -1, None);
                }
            }
        }
        1 => {
            // Hostile HTTPS seeder response parsing.
            let _ = parse_seeder_response(body, ServiceFlag::NODE_NETWORK, "fuzz-seeder", None);
        }
        _ => {
            // Hostile peers.json deserialization.
            if let Ok(s) = std::str::from_utf8(body) {
                let mut mgr = AddrManager::new(std::path::Path::new("/nonexistent"));
                let _ = mgr.deserialize_peers(s);
            }
        }
    }
});
