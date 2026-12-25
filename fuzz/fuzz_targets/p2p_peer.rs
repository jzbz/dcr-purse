// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

#![no_main]

use dcroxide_addrmgr::AddrManager;
use dcroxide_chainhash::Hash;
use dcroxide_wire::{CurrencyNet, Message, ServiceFlag, decode_message_payload, read_message};
use libfuzzer_sys::fuzz_target;
use purse_p2p::{parse_seeder_response, validate_headers_msg};

const P2P_CMDS: [&str; 10] = [
    "headers",
    "cfilterv2",
    "cfsv2",
    "version",
    "addr",
    "inv",
    "tx",
    "block",
    "getheaders",
    "notfound",
];

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let selector = data[0] % 4;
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
        2 => {
            // Hostile peers.json deserialization.
            if let Ok(s) = std::str::from_utf8(body) {
                let mut mgr = AddrManager::new(std::path::Path::new("/nonexistent"));
                let _ = mgr.deserialize_peers(s);
            }
        }
        _ => {
            // Direct payload decode bypass (without framed header checksum) to
            // exercise command parsers and `validate_headers_msg` deeply.
            if body.len() < 3 {
                return;
            }
            let cmd = P2P_CMDS[usize::from(body[0]) % P2P_CMDS.len()];
            let pver = match body[1] % 3 {
                0 => 9,
                1 => 10,
                _ => 11,
            };
            let flags = body[2];
            let payload = &body[3..];
            if let Ok(msg) = decode_message_payload(cmd, payload, pver) {
                let _ = msg.encode_payload(pver);
                if let Message::Headers(h) = msg {
                    let is_expected = (flags & 1) != 0;
                    let init_height = if (flags & 2) != 0 {
                        i32::from(flags >> 2)
                    } else {
                        -1
                    };
                    let loc = [h
                        .headers
                        .first()
                        .map_or_else(Hash::default, |hdr| hdr.prev_block)];
                    let loc_opt = if (flags & 4) != 0 {
                        Some(&loc[..])
                    } else {
                        None
                    };
                    let _ = validate_headers_msg(&h.headers, is_expected, init_height, loc_opt);
                }
            }
        }
    }
});
