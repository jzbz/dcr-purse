// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Subsystem tags and `--debuglevel` grammar (`config.go:254-322`,
//! `log.go:30-44`, spec 21 §4.4 & §5.2.2).

use std::collections::BTreeMap;

/// Sorted list of all 13 supported logging subsystem tags (`--debuglevel=show`).
pub const SUPPORTED_SUBSYSTEMS: [&str; 13] = [
    "AMGR", "CMGR", "DCRW", "GRPC", "LODR", "MIXC", "MIXP", "PEER", "RPCS", "SYNC", "TKBY", "VSPC",
    "WLLT",
];

/// `decred/slog` v1.2.0 log levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// `trace` / `trc`
    Trace = 0,
    /// `debug` / `dbg`
    Debug = 1,
    /// `info` / `inf`
    Info = 2,
    /// `warn` / `wrn`
    Warn = 3,
    /// `error` / `err`
    Error = 4,
    /// `critical` / `crt`
    Critical = 5,
    /// `off`
    Off = 6,
}

impl LogLevel {
    /// Parses a level name case-insensitively (`slog.LevelFromString`,
    /// `slog@v1.2.0/log.go:110-129`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "trace" | "trc" => Some(Self::Trace),
            "debug" | "dbg" => Some(Self::Debug),
            "info" | "inf" => Some(Self::Info),
            "warn" | "wrn" => Some(Self::Warn),
            "error" | "err" => Some(Self::Error),
            "critical" | "crt" => Some(Self::Critical),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Returns the 3-character uppercase `slog` tag printed inside `[LVL]`.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Trace => "TRC",
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
            Self::Critical => "CRT",
            Self::Off => "OFF",
        }
    }
}

/// Formats the Go slice representation `[AMGR CMGR ... WLLT]` printed by
/// `--debuglevel=show` and invalid-subsystem error messages.
#[must_use]
pub fn format_supported_subsystems() -> String {
    format!("[{}]", SUPPORTED_SUBSYSTEMS.join(" "))
}

/// Default per-subsystem level map (every subsystem initialized to `Info`).
#[must_use]
pub fn default_subsystem_levels() -> BTreeMap<String, LogLevel> {
    SUPPORTED_SUBSYSTEMS
        .iter()
        .map(|&s| (s.to_string(), LogLevel::Info))
        .collect()
}

/// Parses `--debuglevel` and updates `levels` in place using dcrwallet's exact
/// validation order and error messages (`config.go:276-322`, spec 21 §5.2.2).
///
/// Pieces are applied as validated, matching Go's partial-update behaviour on
/// a later error.
pub fn parse_and_set_debug_levels(
    debug_level: &str,
    levels: &mut BTreeMap<String, LogLevel>,
) -> Result<(), String> {
    if !debug_level.contains(',') && !debug_level.contains('=') {
        let Some(lvl) = LogLevel::parse(debug_level) else {
            return Err(format!(
                "The specified debug level [{debug_level}] is invalid"
            ));
        };
        for &subsys in &SUPPORTED_SUBSYSTEMS {
            levels.insert(subsys.to_string(), lvl);
        }
        return Ok(());
    }

    for pair in debug_level.split(',') {
        if !pair.contains('=') {
            return Err(format!(
                "The specified debug level contains an invalid subsystem/level pair [{pair}]"
            ));
        }
        let mut fields = pair.split('=');
        let subsys_id = fields.next().unwrap_or("");
        let level_str = fields.next().unwrap_or("");

        if !SUPPORTED_SUBSYSTEMS.contains(&subsys_id) {
            return Err(format!(
                "The specified subsystem [{subsys_id}] is invalid -- supported subsystems {}",
                format_supported_subsystems()
            ));
        }
        let Some(lvl) = LogLevel::parse(level_str) else {
            return Err(format!(
                "The specified debug level [{level_str}] is invalid"
            ));
        };
        levels.insert(subsys_id.to_string(), lvl);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_level_applies_to_all() {
        let mut levels = default_subsystem_levels();
        parse_and_set_debug_levels("DBG", &mut levels).unwrap();
        assert!(levels.values().all(|&v| v == LogLevel::Debug));
    }

    #[test]
    fn subsystem_pairs_and_errors_match_go() {
        let mut levels = default_subsystem_levels();
        parse_and_set_debug_levels("DCRW=trace,SYNC=wrn=ignored", &mut levels).unwrap();
        assert_eq!(levels["DCRW"], LogLevel::Trace);
        assert_eq!(levels["SYNC"], LogLevel::Warn);
        assert_eq!(levels["WLLT"], LogLevel::Info);

        let err = parse_and_set_debug_levels("NOPE=debug", &mut levels).unwrap_err();
        assert_eq!(
            err,
            "The specified subsystem [NOPE] is invalid -- supported subsystems [AMGR CMGR DCRW GRPC LODR MIXC MIXP PEER RPCS SYNC TKBY VSPC WLLT]"
        );

        let err = parse_and_set_debug_levels("DCRW=info,badpair", &mut levels).unwrap_err();
        assert_eq!(
            err,
            "The specified debug level contains an invalid subsystem/level pair [badpair]"
        );
    }
}
