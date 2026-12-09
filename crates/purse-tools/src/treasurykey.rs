// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! `treasurykey` CLI tool (Spec 22 §4.7, §5.11): generates a fresh secp256k1
//! private key, its compressed public key, and a Schnorr-typed (`0x02`) WIF
//! for mainnet, testnet3, simnet, or regnet.

use std::io::Write;

use dcroxide_chaincfg::{Params, mainnet_params, regnet_params, simnet_params, testnet3_params};
use dcroxide_dcrec::secp256k1::PrivateKey;
use purse_dcrutil::{SignatureType, Wif};
use purse_snacl::{OsRandom, RandomSource};
use zeroize::Zeroizing;

/// Runs `treasurykey` with OS randomness, reproducing Go `cmd/treasurykey`'s
/// `flag` parsing, output layout, and exit codes (`0`, `1`, or `2`).
pub fn run_treasurykey_cli(
    argv0: &str,
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut rng = OsRandom;
    run_treasurykey_with_rng(argv0, args, &mut rng, stdout, stderr)
}

/// Runs `treasurykey` with an injectable [`RandomSource`] for deterministic
/// differential tests.
pub fn run_treasurykey_with_rng<R: RandomSource>(
    argv0: &str,
    args: &[String],
    rng: &mut R,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let mut mainnet = false;
    let mut testnet = false;
    let mut simnet = false;
    let mut regnet = false;

    for raw in args {
        if raw == "--" {
            break;
        }
        if !raw.starts_with('-') || raw == "-" {
            // Go `flag.Parse` stops at the first non-flag positional argument.
            break;
        }
        let stripped = raw.strip_prefix("--").unwrap_or(&raw[1..]);
        if stripped.is_empty() || stripped.starts_with('-') || stripped.starts_with('=') {
            let _ = writeln!(stderr, "bad flag syntax: {raw}");
            write_usage(stderr, argv0);
            return 2;
        }
        let (name, explicit_val) = match stripped.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (stripped, None),
        };
        if name == "h" || name == "help" {
            write_usage(stderr, argv0);
            return 0;
        }
        let parsed = match explicit_val {
            None => true,
            Some(v) => match parse_go_bool(v) {
                Some(b) => b,
                None => {
                    let _ = writeln!(
                        stderr,
                        "invalid boolean value {v:?} for -{name}: parse error"
                    );
                    write_usage(stderr, argv0);
                    return 2;
                }
            },
        };
        match name {
            "mainnet" => mainnet = parsed,
            "testnet" => testnet = parsed,
            "simnet" => simnet = parsed,
            "regnet" => regnet = parsed,
            other => {
                let _ = writeln!(stderr, "flag provided but not defined: -{other}");
                write_usage(stderr, argv0);
                return 2;
            }
        }
    }

    let count = usize::from(mainnet)
        .saturating_add(usize::from(testnet))
        .saturating_add(usize::from(simnet))
        .saturating_add(usize::from(regnet));
    if count != 1 {
        let _ = writeln!(stdout, "One and only one flag must be selected");
        write_usage(stderr, argv0);
        return 1;
    }

    let params: Params = if mainnet {
        mainnet_params()
    } else if testnet {
        testnet3_params()
    } else if simnet {
        simnet_params()
    } else {
        regnet_params()
    };

    let key = match generate_secp256k1_secret(rng) {
        Ok(k) => k,
        Err(err) => {
            let _ = writeln!(stdout, "{err}");
            return 1;
        }
    };

    let wif = match Wif::new(
        key.as_slice(),
        params.private_key_id,
        SignatureType::SCHNORR_SECP256K1,
    ) {
        Ok(w) => w,
        Err(err) => {
            let _ = writeln!(stdout, "{err}");
            return 1;
        }
    };

    let priv_hex = Zeroizing::new(encode_hex_lower(key.as_slice()));
    let pub_hex = encode_hex_lower(wif.pub_key());
    let wif_str = wif.string();

    let _ = writeln!(stdout, "Private key: {}", priv_hex.as_str());
    let _ = writeln!(stdout, "Public  key: {pub_hex}");
    let _ = writeln!(stdout, "WIF        : {}", wif_str.as_str());
    0
}

fn write_usage(w: &mut dyn Write, argv0: &str) {
    let _ = writeln!(w, "Usage of {argv0}:");
    let _ = writeln!(w, "  -mainnet");
    let _ = writeln!(w, "    \tuse mainnet parameters");
    let _ = writeln!(w, "  -regnet");
    let _ = writeln!(w, "    \tuse regnet parameters");
    let _ = writeln!(w, "  -simnet");
    let _ = writeln!(w, "    \tuse simnet parameters");
    let _ = writeln!(w, "  -testnet");
    let _ = writeln!(w, "    \tuse testnet parameters");
}

/// Go's `strconv.ParseBool`: accepts `1`, `t`, `T`, `TRUE`, `true`, `True`,
/// `0`, `f`, `F`, `FALSE`, `false`, `False`.
fn parse_go_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Generates a random secp256k1 private key by drawing 32-byte candidates
/// until one lies in `[1, N-1]`, matching Go `secp256k1.GeneratePrivateKeyFromRand`.
fn generate_secp256k1_secret<R: RandomSource>(rng: &mut R) -> Result<Zeroizing<[u8; 32]>, String> {
    let mut raw = Zeroizing::new([0u8; 32]);
    loop {
        rng.fill(raw.as_mut())
            .map_err(|e| format!("random source failed: {e}"))?;
        if PrivateKey::from_bytes(&raw).is_some() {
            return Ok(raw);
        }
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}
