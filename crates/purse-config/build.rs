// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Captures git commit metadata, rustc version, and target OS/arch at build
//! time for `-V` and the daemon startup banner (ADR-0005 addendum 2026-11-19).

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PURSE_BUILD_METADATA");
    println!("cargo:rerun-if-env-changed=PURSE_RELEASE_BUILD");

    // Re-run if git HEAD moves (workspace root is two levels up from crates/purse-config).
    let git_head = std::path::Path::new("../../.git/HEAD");
    if git_head.exists() {
        println!("cargo:rerun-if-changed=../../.git/HEAD");
        if let Ok(head) = std::fs::read_to_string(git_head)
            && let Some(ref_path) = head.trim().strip_prefix("ref: ")
        {
            let full_ref = std::path::Path::new("../../.git").join(ref_path);
            if full_ref.exists() {
                println!("cargo:rerun-if-changed={}", full_ref.display());
            }
        }
    }

    let build_meta = if let Ok(explicit) = std::env::var("PURSE_BUILD_METADATA") {
        explicit
    } else if std::env::var("PURSE_RELEASE_BUILD").is_ok_and(|v| !v.is_empty() && v != "0") {
        String::new()
    } else {
        git_short_rev().unwrap_or_default()
    };
    println!("cargo:rustc-env=PURSE_BUILD_METADATA={build_meta}");

    let rustc_ver = rustc_version().unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=PURSE_RUSTC_VERSION={rustc_ver}");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_else(|_| "unknown".to_string());
    let target_arch =
        std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "unknown".to_string());
    let goos = match target_os.as_str() {
        "macos" => "darwin",
        other => other,
    };
    let goarch = match target_arch.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    };
    println!("cargo:rustc-env=PURSE_GOOS={goos}");
    println!("cargo:rustc-env=PURSE_GOARCH={goarch}");
}

fn git_short_rev() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let rev = String::from_utf8(out.stdout).ok()?;
    let trimmed = rev.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(9).collect())
}

fn rustc_version() -> Option<String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let out = Command::new(rustc).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    // "rustc 1.100.0 (hash date)" -> "1.100.0"
    s.split_whitespace().nth(1).map(ToString::to_string)
}
