// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Fuzz target for go-flags v1.5.0 CLI/INI parsing, debuglevel, logsize, and
//! address parsing (`purse-config`, brief §7 Layer 5).

#![no_main]

use libfuzzer_sys::fuzz_target;
use purse_config::{
    GROUPS, OPTIONS, OptSpec, ParsedValue, ValueSink, default_subsystem_levels, gostd,
    parse_and_set_debug_levels, parse_cli, parse_ini, parse_log_size_kib,
};

struct DiscardSink;
impl ValueSink for DiscardSink {
    fn apply(&mut self, _spec: &OptSpec, _val: ParsedValue, _clear_slice_first: bool) {}
}

fuzz_target!(|data: &[u8]| {
    if data.is_empty() || data.len() > 32 * 1024 {
        return;
    }

    let mode = data[0] % 5;
    let body = &data[1..];

    match mode {
        0 | 1 => {
            let is_windows = mode == 1;
            let args: Vec<String> = body
                .split(|&b| b == 0)
                .take(64)
                .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                .collect();
            let mut sink = DiscardSink;
            let _ = parse_cli(&args, &OPTIONS, is_windows, &mut sink);
        }
        2 => {
            if let Ok(s) = std::str::from_utf8(body) {
                let mut sink = DiscardSink;
                let _ = parse_ini(s, "fuzz.conf", &GROUPS, &OPTIONS, &mut sink);
            }
        }
        3 => {
            if let Ok(s) = std::str::from_utf8(body) {
                let mut levels = default_subsystem_levels();
                let _ = parse_and_set_debug_levels(s, &mut levels);
                let _ = parse_log_size_kib(s);
            }
        }
        _ => {
            if let Ok(s) = std::str::from_utf8(body) {
                if let Ok((h, p)) = gostd::split_host_port(s) {
                    let _ = gostd::join_host_port(h, p);
                }
            }
        }
    }
});
