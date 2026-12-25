// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Standalone offline maintenance utilities for `dcr-purse` (brief §5,
//! ADR-0018 Decision item 5, Spec 22 §5.9 & §5.11):
//!
//! - `purse-backup` (`verify <file>` and `restore <file>`)
//! - `treasurykey` (secp256k1 Schnorr-typed treasury key generator)
//! - `repaircfilters` (pre-DCP0005 committed filter batch importer over
//!   TLS WebSocket JSON-RPC)

pub mod repaircfilters;
pub mod treasurykey;

use std::io::Write;
use std::path::{Path, PathBuf};

use purse_config::gostd::app_data_dir;
use purse_config::version;
use purse_snacl::{OsRandom, RandomSource};
use purse_store::{STORE_FILE_NAME, Verified};

struct TempScratchDir(PathBuf);

impl Drop for TempScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_unique_scratch_dir() -> Result<TempScratchDir, String> {
    let base = std::env::temp_dir();
    let mut rng = OsRandom;
    for _ in 0..64 {
        let mut rnd = [0u8; 16];
        rng.fill(&mut rnd)
            .map_err(|e| format!("cannot draw randomness for scratch directory: {e}"))?;
        let mut hex = String::with_capacity(32);
        for b in rnd {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        let candidate = base.join(format!("purse-backup-verify-{hex}"));
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&candidate) {
            Ok(()) => return Ok(TempScratchDir(candidate)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "cannot create temporary scratch directory {}: {e}",
                    candidate.display()
                ));
            }
        }
    }
    Err("cannot allocate unique temporary scratch directory after 64 attempts".to_string())
}

/// Runs the `purse-backup` CLI (`verify <file>` / `restore <file>`) against
/// `args` (excluding `argv[0]`), writing output to `stdout` and errors to
/// `stderr`, returning the process exit code (`0` or `1`).
pub fn run_backup_cli(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let Some((cmd, rest)) = args.split_first() else {
        let _ = write!(stderr, "{}", usage());
        return 1;
    };

    match cmd.as_str() {
        "-h" | "--help" | "help" => {
            let _ = write!(stdout, "{}", usage());
            0
        }
        "-V" | "--version" => {
            let _ = writeln!(stdout, "{}", version::format_cli_version("purse-backup"));
            0
        }
        "verify" => run_verify(rest, stdout, stderr),
        "restore" => run_restore(rest, stdout, stderr),
        other => {
            let _ = writeln!(stderr, "purse-backup: unknown command `{other}`\n");
            let _ = write!(stderr, "{}", usage());
            1
        }
    }
}

fn usage() -> &'static str {
    "Usage:\n\
     \x20 purse-backup verify [--network <mainnet|testnet3|simnet>] [--scratch <dir>] <file>\n\
     \x20 purse-backup restore [--dir <net-dir> | --appdata <dir> [--testnet|--simnet]] [--network <name>] <file>\n\
     \x20 purse-backup --version\n\
     \x20 purse-backup --help\n"
}

fn run_verify(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut network: Option<String> = None;
    let mut scratch: Option<PathBuf> = None;
    let mut file: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                let _ = write!(stdout, "{}", usage());
                return 0;
            }
            "--network" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    let _ = writeln!(stderr, "purse-backup verify: --network requires a value");
                    return 1;
                };
                network = Some(val.clone());
                i = i.saturating_add(2);
            }
            "--scratch" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    let _ = writeln!(stderr, "purse-backup verify: --scratch requires a value");
                    return 1;
                };
                scratch = Some(PathBuf::from(val));
                i = i.saturating_add(2);
            }
            arg if arg.starts_with("--network=") => {
                network = Some(arg["--network=".len()..].to_string());
                i = i.saturating_add(1);
            }
            arg if arg.starts_with("--scratch=") => {
                scratch = Some(PathBuf::from(&arg["--scratch=".len()..]));
                i = i.saturating_add(1);
            }
            arg if arg.starts_with('-') => {
                let _ = writeln!(stderr, "purse-backup verify: unknown flag `{arg}`");
                return 1;
            }
            pos => {
                if file.is_some() {
                    let _ = writeln!(
                        stderr,
                        "purse-backup verify: unexpected extra argument `{pos}`"
                    );
                    return 1;
                }
                file = Some(PathBuf::from(pos));
                i = i.saturating_add(1);
            }
        }
    }

    let Some(file) = file else {
        let _ = writeln!(stderr, "purse-backup verify: missing backup file path");
        return 1;
    };

    let (scratch_dir, _temp_scratch) = match scratch {
        Some(dir) => (dir, None),
        None => match create_unique_scratch_dir() {
            Ok(temp) => {
                let p = temp.0.clone();
                (p, Some(temp))
            }
            Err(msg) => {
                let _ = writeln!(stderr, "purse-backup verify: {msg}");
                return 1;
            }
        },
    };

    match purse_udb::txstore::verify_backup(&file, &scratch_dir, network.as_deref()) {
        Ok(verified) => {
            write_verified_report(stdout, &file, &verified);
            0
        }
        Err(err) => {
            report_store_error(stderr, "verify", &err);
            1
        }
    }
}

fn run_restore(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let mut target_dir: Option<PathBuf> = None;
    let mut appdata: Option<PathBuf> = None;
    let mut network: Option<String> = None;
    let mut testnet = false;
    let mut simnet = false;
    let mut file: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                let _ = write!(stdout, "{}", usage());
                return 0;
            }
            "--dir" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    let _ = writeln!(stderr, "purse-backup restore: --dir requires a value");
                    return 1;
                };
                target_dir = Some(PathBuf::from(val));
                i = i.saturating_add(2);
            }
            "--appdata" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    let _ = writeln!(stderr, "purse-backup restore: --appdata requires a value");
                    return 1;
                };
                appdata = Some(PathBuf::from(val));
                i = i.saturating_add(2);
            }
            "--network" => {
                let Some(val) = args.get(i.saturating_add(1)) else {
                    let _ = writeln!(stderr, "purse-backup restore: --network requires a value");
                    return 1;
                };
                network = Some(val.clone());
                i = i.saturating_add(2);
            }
            "--testnet" => {
                testnet = true;
                i = i.saturating_add(1);
            }
            "--simnet" => {
                simnet = true;
                i = i.saturating_add(1);
            }
            arg if arg.starts_with("--dir=") => {
                target_dir = Some(PathBuf::from(&arg["--dir=".len()..]));
                i = i.saturating_add(1);
            }
            arg if arg.starts_with("--appdata=") => {
                appdata = Some(PathBuf::from(&arg["--appdata=".len()..]));
                i = i.saturating_add(1);
            }
            arg if arg.starts_with("--network=") => {
                network = Some(arg["--network=".len()..].to_string());
                i = i.saturating_add(1);
            }
            arg if arg.starts_with('-') => {
                let _ = writeln!(stderr, "purse-backup restore: unknown flag `{arg}`");
                return 1;
            }
            pos => {
                if file.is_some() {
                    let _ = writeln!(
                        stderr,
                        "purse-backup restore: unexpected extra argument `{pos}`"
                    );
                    return 1;
                }
                file = Some(PathBuf::from(pos));
                i = i.saturating_add(1);
            }
        }
    }

    if testnet && simnet {
        let _ = writeln!(
            stderr,
            "purse-backup restore: --testnet and --simnet cannot be used together"
        );
        return 1;
    }
    if (testnet || simnet) && network.is_some() {
        let _ = writeln!(
            stderr,
            "purse-backup restore: --network cannot be combined with --testnet or --simnet"
        );
        return 1;
    }
    if target_dir.is_some() && appdata.is_some() {
        let _ = writeln!(
            stderr,
            "purse-backup restore: --dir and --appdata cannot be used together"
        );
        return 1;
    }

    let Some(file) = file else {
        let _ = writeln!(stderr, "purse-backup restore: missing backup file path");
        return 1;
    };

    let inferred_net = if testnet {
        Some("testnet3")
    } else if simnet {
        Some("simnet")
    } else {
        network.as_deref()
    };

    let dest_dir = match target_dir {
        Some(dir) => dir,
        None => {
            let base = appdata.unwrap_or_else(|| {
                PathBuf::from(app_data_dir(version::GOOS, "dcr-purse", false, &|k| {
                    std::env::var(k).ok()
                }))
            });
            base.join(inferred_net.unwrap_or("mainnet"))
        }
    };

    match purse_udb::txstore::restore_backup(&file, &dest_dir, inferred_net) {
        Ok(verified) => {
            let restored = dest_dir.join(STORE_FILE_NAME);
            let _ = writeln!(stdout, "Restored backup to {}", restored.display());
            write_verified_report(stdout, &file, &verified);
            0
        }
        Err(err) => {
            report_store_error(stderr, "restore", &err);
            1
        }
    }
}

fn write_verified_report(out: &mut dyn Write, file: &Path, v: &Verified) {
    let _ = writeln!(out, "Verified backup: {}", file.display());
    if let Some(ref rec) = v.record {
        let _ = writeln!(out, "  network:        {}", rec.network());
        let _ = writeln!(out, "  version:        {}", rec.version());
        let _ = writeln!(out, "  taken (unix ns): {}", rec.time());
    } else {
        let _ = writeln!(out, "  record:         none (plain copy of stopped store)");
    }
    let _ = writeln!(out, "  schema version: {}", v.schema_version);
    let _ = writeln!(out, "  rows:           {}", v.rows);
    let _ = writeln!(out, "  digest:         {}", hex_lower(&v.digest));
    let _ = writeln!(
        out,
        "  consistency:    {}",
        if v.consistency_checked {
            "passed"
        } else {
            "deferred (older schema version)"
        }
    );
}

fn report_store_error(stderr: &mut dyn Write, subcmd: &str, err: &purse_store::Error) {
    if matches!(err.engine(), Some(redb::Error::UpgradeRequired(_))) {
        let _ = writeln!(
            stderr,
            "purse-backup {subcmd}: backup uses an older redb file format ({err}); \
             restore or convert it with the dcr-purse release that created it, or \
             with the standalone ADR-0003 migrator once published (see \
             docs/BACKUP-AND-RECOVERY.md)"
        );
        return;
    }
    let _ = writeln!(stderr, "purse-backup {subcmd}: {err}");
    if subcmd == "verify" {
        let msg = err.to_string();
        let is_no_space = std::error::Error::source(err)
            .and_then(|s| s.downcast_ref::<std::io::Error>())
            .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
            || msg.contains("No space left on device")
            || msg.contains("storage full");
        if is_no_space {
            let _ = writeln!(
                stderr,
                "hint: pass --scratch <dir> on a filesystem with enough free space for a copy of the backup"
            );
        }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        s.push(HEX[usize::from(b >> 4)] as char);
        s.push(HEX[usize::from(b & 0x0f)] as char);
    }
    s
}
