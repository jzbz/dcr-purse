// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Application version constants and formatting (spec 21 §5.9, ADR-0005
//! item 9 & addendum 2026-11-19).

/// `dcr-purse` major version number.
pub const MAJOR: u32 = 0;
/// `dcr-purse` minor version number.
pub const MINOR: u32 = 1;
/// `dcr-purse` patch version number.
pub const PATCH: u32 = 0;
/// `dcr-purse` pre-release tag (empty on stable releases).
pub const PRE_RELEASE: &str = "";

/// Build metadata captured at compile time (9-hex git revision in git
/// checkouts, empty in release builds).
pub const BUILD_METADATA: &str = env!("PURSE_BUILD_METADATA");

/// Compiler version captured at compile time (e.g. `"1.100.0"`).
pub const RUSTC_VERSION: &str = env!("PURSE_RUSTC_VERSION");

/// Target OS in Go's `GOOS` convention (e.g. `"linux"`, `"darwin"`, `"windows"`).
pub const GOOS: &str = env!("PURSE_GOOS");

/// Target architecture in Go's `GOARCH` convention (e.g. `"amd64"`, `"arm64"`).
pub const GOARCH: &str = env!("PURSE_GOARCH");

/// Characters permitted in semver pre-release and build-metadata segments
/// (`version/version.go:17`).
const SEMVER_ALPHABET: &str = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-.";

/// Strips every character outside `0-9A-Za-z-.` (mirrors `normalizeVerString`
/// in `dcrwallet/version/version.go:100-113`).
#[must_use]
pub fn normalize_ver_string(input: &str) -> String {
    input
        .chars()
        .filter(|c| SEMVER_ALPHABET.contains(*c))
        .collect()
}

/// Formats a semver string from its components using dcrwallet's normalization
/// rules (`version/version.go:71-94`).
#[must_use]
pub fn format_semver(major: u32, minor: u32, patch: u32, pre: &str, meta: &str) -> String {
    let mut out = format!("{major}.{minor}.{patch}");
    let pre_norm = normalize_ver_string(pre);
    if !pre_norm.is_empty() {
        out.push('-');
        out.push_str(&pre_norm);
    }
    let meta_norm = normalize_ver_string(meta);
    if !meta_norm.is_empty() {
        out.push('+');
        out.push_str(&meta_norm);
    }
    out
}

/// Returns `dcr-purse`'s own semver string (`0.1.0` or `0.1.0+<9-hex-rev>`).
#[must_use]
pub fn version_string() -> String {
    format_semver(MAJOR, MINOR, PATCH, PRE_RELEASE, BUILD_METADATA)
}

/// Returns the `-V` / `--version` output line (without trailing newline) per
/// ADR-0005 addendum 2026-11-19:
/// `<app_name> version <ver> (Rust version <rustc> <os>/<arch>)`.
#[must_use]
pub fn format_cli_version(app_name: &str) -> String {
    format!(
        "{app_name} version {} (Rust version {RUSTC_VERSION} {GOOS}/{GOARCH})",
        version_string()
    )
}

/// Returns the startup log message body (without slog prefix) per ADR-0005
/// addendum 2026-11-19:
/// `Version <ver> (Rust version <rustc> <os>/<arch>)`.
#[must_use]
pub fn format_startup_version() -> String {
    format!(
        "Version {} (Rust version {RUSTC_VERSION} {GOOS}/{GOARCH})",
        version_string()
    )
}

/// Returns the normalized build metadata string for JSON-RPC `"dcr-purse"`.
#[must_use]
pub fn normalized_build_metadata() -> String {
    normalize_ver_string(BUILD_METADATA)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_filters_non_semver_chars() {
        assert_eq!(normalize_ver_string("pre_1+bad!"), "pre1bad");
        assert_eq!(normalize_ver_string("!!!"), "");
        assert_eq!(normalize_ver_string("54b85b336"), "54b85b336");
    }

    #[test]
    fn format_semver_omits_empty_after_normalization() {
        assert_eq!(format_semver(2, 2, 0, "pre", ""), "2.2.0-pre");
        assert_eq!(format_semver(2, 2, 0, "!!!", "???"), "2.2.0");
        assert_eq!(format_semver(0, 1, 0, "", "abcdef123"), "0.1.0+abcdef123");
    }

    #[test]
    fn cli_version_line_matches_adr_0005() {
        let line = format_cli_version("dcr-purse");
        assert!(line.starts_with("dcr-purse version 0.1.0"));
        assert!(line.contains("(Rust version "));
        assert!(line.ends_with(')'));
    }
}
