// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `repaircfilters` CLI tool (Spec 22 §5.9, §5.10.1): streams a binary file
//! of length-prefixed pre-DCP0005 committed filters to a running wallet over
//! TLS WebSocket JSON-RPC (`importcfiltersv2`) and prints the BLAKE-256 hash
//! and highest imported height.

use std::fs::{self, File};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

use dcroxide_chainhash::Hash;
use dcroxide_crypto::blake256::Blake256;
use purse_config::goflags::{
    CliParseError, GroupSpec, OptKind, OptSpec, ParsedValue, ValueSink, parse_cli, render_help,
    terminal_columns,
};
use purse_config::gostd::{app_data_dir, join_host_port, split_host_port};
use purse_config::version;
use purse_ctx::Ctx;
use purse_prompt::{PromptIo, pass_prompt};
use purse_wsrpc::{DialOptions, TlsOptions, dial};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

const MAINNET_RPC_PORT: &str = "9110";
const TESTNET_RPC_PORT: &str = "19110";
const READ_BUF_SIZE: usize = 65_537;

/// Runs `repaircfilters` against real stdio and default `dcrwallet` appdata.
pub fn run_repaircfilters_cli(
    argv0: &str,
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let default_ca = PathBuf::from(app_data_dir(version::GOOS, "dcrwallet", false, &|k| {
        std::env::var(k).ok()
    }))
    .join("rpc.cert");
    let mut prompt_io = PromptIo::stdio();
    run_repaircfilters_with_io(
        argv0,
        args,
        default_ca,
        terminal_columns(),
        &mut prompt_io,
        stdout,
        stderr,
    )
}

struct RepairOpts {
    testnet: bool,
    connect: String,
    rpcuser: String,
    rpcpass: Zeroizing<String>,
    cafile: String,
    cfiltersfile: String,
}

impl ValueSink for RepairOpts {
    fn apply(&mut self, spec: &OptSpec, val: ParsedValue, _clear_slice_first: bool) {
        match (spec.long, val) {
            ("testnet", ParsedValue::Bool(b)) => self.testnet = b,
            ("connect", ParsedValue::String(s)) => self.connect = s,
            ("rpcuser", ParsedValue::String(s)) => self.rpcuser = s,
            ("rpcpass", ParsedValue::String(s)) => self.rpcpass = Zeroizing::new(s),
            ("cafile", ParsedValue::String(s)) => self.cafile = s,
            ("cfiltersfile", ParsedValue::String(s)) => self.cfiltersfile = s,
            _ => {}
        }
    }
}

/// Runs `repaircfilters` with injectable default CA path, terminal width, and
/// [`PromptIo`] for deterministic unit and integration tests.
#[allow(clippy::too_many_arguments)]
pub fn run_repaircfilters_with_io<R: BufRead, W: Write>(
    argv0: &str,
    args: &[String],
    default_ca_path: PathBuf,
    term_cols: usize,
    prompt_io: &mut PromptIo<R, W>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let default_ca_exists = default_ca_path.exists();
    let default_connect = if default_ca_exists {
        "localhost".to_string()
    } else {
        String::new()
    };
    let default_ca_str = if default_ca_exists {
        default_ca_path.to_string_lossy().into_owned()
    } else {
        String::new()
    };

    let specs = option_specs();
    let groups = [GroupSpec {
        name: "Application Options",
        namespace: "",
    }];
    let is_windows = cfg!(windows);

    let mut opts = RepairOpts {
        testnet: false,
        connect: default_connect.clone(),
        rpcuser: String::new(),
        rpcpass: Zeroizing::new(String::new()),
        cafile: default_ca_str.clone(),
        cfiltersfile: String::new(),
    };

    if let Err(err) = parse_cli(args, &specs, is_windows, &mut opts) {
        match err {
            CliParseError::HelpRequested => {
                let help = render_help(
                    argv0,
                    &groups,
                    &specs,
                    is_windows,
                    term_cols,
                    true,
                    &|spec| match spec.long {
                        "connect" => default_connect.clone(),
                        "cafile" => default_ca_str.clone(),
                        _ => String::new(),
                    },
                );
                let _ = stdout.write_all(&help);
                let _ = writeln!(stdout);
                return 1;
            }
            CliParseError::Message(msg) => {
                let _ = writeln!(stderr, "{msg}");
                return 1;
            }
        }
    }

    // Spec 22 §5.9 startup validation steps 3-8.
    let default_port = if opts.testnet {
        TESTNET_RPC_PORT
    } else {
        MAINNET_RPC_PORT
    };
    if opts.connect.is_empty() {
        let _ = writeln!(stderr, "RPC hostname[:port] is required");
        return 1;
    }
    let normalized_addr = match normalize_address(&opts.connect, default_port) {
        Ok(addr) => addr,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "Invalid RPC network address `{}`: {err}",
                opts.connect
            );
            return 1;
        }
    };
    if opts.rpcuser.is_empty() {
        let _ = writeln!(stderr, "RPC username is required");
        return 1;
    }
    if opts.cafile.is_empty() || !std::path::Path::new(&opts.cafile).exists() {
        let _ = writeln!(stderr, "RPC certificate file `{}` not found", opts.cafile);
        return 1;
    }
    if opts.cfiltersfile.is_empty() {
        let _ = writeln!(stderr, "CFilters file is required");
        return 1;
    }

    // Step 1: password prompt when -P / --rpcpass was not supplied.
    if opts.rpcpass.is_empty() {
        match pass_prompt(prompt_io, "Wallet RPC password", false) {
            Ok(bytes) => {
                let text = Zeroizing::new(String::from_utf8_lossy(bytes.as_slice()).into_owned());
                opts.rpcpass = text;
            }
            Err(err) => {
                let _ = writeln!(stderr, "failed to read RPC password: {err}");
                return 1;
            }
        }
    }

    // Step 2: open cfilters file.
    let mut file = match File::open(&opts.cfiltersfile) {
        Ok(f) => f,
        Err(err) => {
            let _ = writeln!(stderr, "failed to open cfilters file: {err}");
            return 1;
        }
    };

    // Step 3: read certificate.
    let ca_pem = match fs::read(&opts.cafile) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(stderr, "failed to read RPC certificate: {err}");
            return 1;
        }
    };

    // Step 4: dial wss://<host:port>/ws with Basic auth and no pong deadline.
    let url = format!("wss://{normalized_addr}/ws");
    let ctx = Ctx::background();
    let dial_opts = DialOptions::default()
        .with_basic_auth(opts.rpcuser, opts.rpcpass.as_str().to_string())
        .with_tls(TlsOptions {
            ca_pem,
            client_cert_pem: Vec::new(),
            client_key_pem: Vec::new(),
        })
        .without_pong_deadline();

    let client = match dial(&ctx, &url, dial_opts) {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(stderr, "failed to connect to the wallet: {err}");
            return 1;
        }
    };

    // Steps 5-6: stream records in 65,536-byte chunks and send sequential
    // `importcfiltersv2` batches.
    let mut height: i32 = 0;
    let mut buf = vec![0u8; READ_BUF_SIZE];
    let mut read_offset: usize = 0;
    let mut hasher = Blake256::new();

    let mut list_json = String::with_capacity(READ_BUF_SIZE.saturating_mul(2).saturating_add(1024));

    let stream_res: Result<(), String> = (|| {
        loop {
            let n = file
                .read(&mut buf[read_offset..])
                .map_err(|e| format!("cfiltersfile read error: {e}"))?;
            let total = read_offset.saturating_add(n);
            let mut pos: usize = 0;
            let mut batch_count: usize = 0;
            list_json.clear();
            list_json.push('[');

            while total.saturating_sub(pos) >= 2 {
                let len_hi = buf[pos];
                let len_lo = buf[pos.saturating_add(1)];
                let len = usize::from(u16::from_be_bytes([len_hi, len_lo]));
                let data_start = pos.saturating_add(2);
                let rec_end = data_start.saturating_add(len);
                if rec_end > total {
                    break;
                }
                let filter_bytes = &buf[data_start..rec_end];
                hasher.update(filter_bytes);
                if batch_count > 0 {
                    list_json.push(',');
                }
                list_json.push('"');
                push_hex_lower(&mut list_json, filter_bytes);
                list_json.push('"');
                batch_count = batch_count.saturating_add(1);
                pos = rec_end;
            }

            if batch_count > 0 {
                list_json.push(']');
                let h_raw = RawValue::from_string(height.to_string())
                    .map_err(|e| format!("failed to import cfilters: {e}"))?;
                let list_raw = RawValue::from_string(list_json.clone())
                    .map_err(|e| format!("failed to import cfilters: {e}"))?;
                client
                    .call_void(&ctx, "importcfiltersv2", &[h_raw, list_raw])
                    .map_err(|e| format!("failed to import cfilters: {e}"))?;
                let batch_len = i32::try_from(batch_count).unwrap_or(i32::MAX);
                height = height.wrapping_add(batch_len);
            }

            let tail_len = total.saturating_sub(pos);
            if tail_len > 0 && pos > 0 {
                buf.copy_within(pos..total, 0);
            }
            read_offset = tail_len;

            if n == 0 {
                break;
            }
        }
        Ok(())
    })();

    client.close_and_wait();

    if let Err(msg) = stream_res {
        let _ = writeln!(stderr, "{msg}");
        return 1;
    }

    let hash = Hash(hasher.finalize());
    let _ = writeln!(stdout, "Hash of cf data sent: {hash}");
    let _ = writeln!(stdout, "Height: {}", height.wrapping_sub(1));
    0
}

/// Go `cmd/repaircfilters/main.go:63-78` address normalization.
fn normalize_address(addr: &str, default_port: &str) -> Result<String, String> {
    match split_host_port(addr) {
        Ok((host, port)) => Ok(join_host_port(host, port)),
        Err(orig_err) => {
            let joined = join_host_port(addr, default_port);
            match split_host_port(&joined) {
                Ok((host, port)) => Ok(join_host_port(host, port)),
                Err(_) => Err(orig_err.to_string()),
            }
        }
    }
}

fn option_specs() -> [OptSpec; 6] {
    [
        OptSpec {
            index: 0,
            group: 0,
            long: "testnet",
            short: None,
            field: "TestNet",
            kind: OptKind::Bool,
            hide_default: false,
            description: "Use the test decred network",
        },
        OptSpec {
            index: 1,
            group: 0,
            long: "connect",
            short: Some('c'),
            field: "Connect",
            kind: OptKind::String,
            hide_default: false,
            description: "Hostname[:port] of wallet RPC server",
        },
        OptSpec {
            index: 2,
            group: 0,
            long: "rpcuser",
            short: Some('u'),
            field: "RPCUser",
            kind: OptKind::String,
            hide_default: false,
            description: "Wallet RPC username",
        },
        OptSpec {
            index: 3,
            group: 0,
            long: "rpcpass",
            short: Some('P'),
            field: "RPCPass",
            kind: OptKind::String,
            hide_default: false,
            description: "Wallet RPC password",
        },
        OptSpec {
            index: 4,
            group: 0,
            long: "cafile",
            short: None,
            field: "CAFile",
            kind: OptKind::String,
            hide_default: false,
            description: "Wallet RPC TLS certificate",
        },
        OptSpec {
            index: 5,
            group: 0,
            long: "cfiltersfile",
            short: None,
            field: "CFiltersFile",
            kind: OptKind::String,
            hide_default: false,
            description: "Binary file with pre-dcp0005 filter data",
        },
    ]
}

fn push_hex_lower(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
}
