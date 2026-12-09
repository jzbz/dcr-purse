// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `repaircfilters` standalone binary (Spec 22 §5.9).

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut all_args = std::env::args();
    let argv0 = all_args
        .next()
        .unwrap_or_else(|| "repaircfilters".to_string());
    let rest: Vec<String> = all_args.collect();
    let code = purse_tools::repaircfilters::run_repaircfilters_cli(
        &argv0,
        &rest,
        &mut io::stdout(),
        &mut io::stderr(),
    );
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
