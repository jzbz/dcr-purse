// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Fuzz target for VSP HTTP response JSON parsers and URL handling
//! (`purse-vsp`, brief §7 Layer 5).

#![no_main]

use libfuzzer_sys::fuzz_target;
use purse_vsp::http::{ParsedUrl, normalize_vsp_url};
use purse_vsp::types::{
    FeeAddressResponse, PayFeeResponse, SetAltSignAddrResponse, SetVoteChoicesResponse,
    TicketStatusResponse, VspInfoResponse, decode_error_response_strict,
};

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 64 * 1024 {
        return;
    }

    let tag = data[0] % 8;
    let payload = &data[1..];

    match tag {
        0 => {
            if let Ok(resp) = VspInfoResponse::from_go_json(payload) {
                let reencoded = resp.to_go_json();
                let _ = VspInfoResponse::from_go_json(&reencoded);
            }
        }
        1 => {
            let _ = FeeAddressResponse::from_go_json(payload);
        }
        2 => {
            let _ = PayFeeResponse::from_go_json(payload);
        }
        3 => {
            let _ = SetVoteChoicesResponse::from_go_json(payload);
        }
        4 => {
            let _ = TicketStatusResponse::from_go_json(payload);
        }
        5 => {
            let _ = SetAltSignAddrResponse::from_go_json(payload);
        }
        6 => {
            let _ = decode_error_response_strict(payload);
        }
        _ => {
            if let Ok(s) = std::str::from_utf8(payload) {
                let (base, loc) = s.split_once('\n').unwrap_or((s, s));
                let _ = normalize_vsp_url(base);
                if let Ok(url) = ParsedUrl::parse(base) {
                    let _ = url.port();
                    let _ = url.dial_addr();
                    let _ = url.host_header();
                    let _ = url.canonical_string();
                    let _ = url.request_target();
                    let _ = url.resolve_redirect(loc);
                }
            }
        }
    }
});
