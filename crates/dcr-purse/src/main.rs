// Copyright (c) 2013-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `dcr-purse` CLI entry point (`dcrwallet.go:main`).

use std::process::ExitCode;

fn main() -> ExitCode {
    // Match dcrwallet's `init()`: format nested errors on one line for logs.
    purse_errors::set_separator(":: ");

    let args: Vec<String> = std::env::args().collect();
    let code = dcr_purse::run_cli(&args);
    let clamped = u8::try_from(code).unwrap_or(1);
    ExitCode::from(clamped)
}
