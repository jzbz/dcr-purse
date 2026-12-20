// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! 13-subsystem `decred/slog` v1.2.0 logger and gzip log rotator for
//! `dcr-purse` (spec 21 §4.3–§4.4, Phase 8 slice P2).

pub mod rotator;
pub mod timefmt;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

pub use purse_config::{LogLevel, SUPPORTED_SUBSYSTEMS};

use crate::rotator::Rotator;
use crate::timefmt::{format_timestamp, local_offset_secs};

/// Parsed `LOGFLAGS` environment options (`slog@v1.2.0/log.go:72-88`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogFlags {
    /// Emit timestamps in UTC instead of local time (`LOGFLAGS=UTC`).
    pub utc: bool,
    /// Omit the timestamp prefix entirely (`LOGFLAGS=nodatetime`).
    pub no_datetime: bool,
}

impl LogFlags {
    /// Parses a comma-separated `LOGFLAGS` string (`UTC`, `nodatetime`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut flags = Self::default();
        for tok in raw.split(',') {
            match tok.trim() {
                "UTC" => flags.utc = true,
                "nodatetime" => flags.no_datetime = true,
                _ => {}
            }
        }
        flags
    }

    /// Reads `LOGFLAGS` from the process environment.
    #[must_use]
    pub fn from_env() -> Self {
        std::env::var("LOGFLAGS")
            .map(|v| Self::parse(&v))
            .unwrap_or_default()
    }
}

struct BackendSink {
    stdout: Box<dyn Write + Send>,
    rotator: Option<Rotator>,
}

/// Shared logging backend managing all 13 subsystem levels, atomic stdout
/// writes (ignoring closed-pipe errors instead of panicking), and the optional
/// gzip log rotator.
pub struct LogBackend {
    levels: [AtomicU8; 13],
    flags: LogFlags,
    offset_secs: i64,
    sink: Mutex<BackendSink>,
}

impl LogBackend {
    /// Creates a new backend writing to real `std::io::stdout()` with `LOGFLAGS`
    /// and the process's local UTC offset.
    #[must_use]
    pub fn new_stdout() -> Arc<Self> {
        Self::with_writer(
            Box::new(io::stdout()),
            LogFlags::from_env(),
            local_offset_secs(),
        )
    }

    /// Creates a backend with an injected writer, `LogFlags`, and UTC offset
    /// (for deterministic unit tests).
    #[must_use]
    pub fn with_writer(
        writer: Box<dyn Write + Send>,
        flags: LogFlags,
        offset_secs: i64,
    ) -> Arc<Self> {
        let levels = std::array::from_fn(|_| AtomicU8::new(LogLevel::Info as u8));
        Arc::new(Self {
            levels,
            flags,
            offset_secs,
            sink: Mutex::new(BackendSink {
                stdout: writer,
                rotator: None,
            }),
        })
    }

    /// Initializes the rotating log file (`loggers.InitLogRotator`).
    pub fn init_log_rotator(&self, path: impl Into<PathBuf>, size_kib: i64) -> io::Result<()> {
        let rot = Rotator::new(path, size_kib, 0)?;
        let mut guard = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        guard.rotator = Some(rot);
        Ok(())
    }

    /// Closes the rotating log file, waiting for in-flight gzip jobs to finish
    /// (`loggers.CloseLogRotator`, spec 21 §5.3.1 D1).
    pub fn close_log_rotator(&self) -> io::Result<()> {
        let mut rot = {
            let mut guard = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
            guard.rotator.take()
        };
        if let Some(ref mut r) = rot {
            r.close()?;
        }
        Ok(())
    }

    /// Sets the level of one subsystem tag (unknown tags are ignored).
    pub fn set_level(&self, tag: &str, level: LogLevel) {
        if let Some(idx) = subsystem_index(tag) {
            self.levels[idx].store(level as u8, Ordering::Relaxed);
        }
    }

    /// Applies a parsed subsystem-level map from `purse_config::LoadedConfig`.
    pub fn apply_levels(&self, levels: &BTreeMap<String, LogLevel>) {
        for (tag, &lvl) in levels {
            self.set_level(tag, lvl);
        }
    }

    /// Sets every subsystem to `level`.
    pub fn set_all_levels(&self, level: LogLevel) {
        for slot in &self.levels {
            slot.store(level as u8, Ordering::Relaxed);
        }
    }

    /// Returns the configured level of `tag` (defaulting to `Info` if unknown).
    #[must_use]
    pub fn level(&self, tag: &str) -> LogLevel {
        let Some(idx) = subsystem_index(tag) else {
            return LogLevel::Info;
        };
        level_from_u8(self.levels[idx].load(Ordering::Relaxed))
    }

    /// Creates a lightweight handle bound to one subsystem tag (e.g. `"DCRW"`).
    #[must_use]
    pub fn logger(self: &Arc<Self>, tag: &'static str) -> SubsystemLogger {
        SubsystemLogger {
            tag,
            idx: subsystem_index(tag),
            backend: Arc::clone(self),
        }
    }

    /// Formats and writes one log record if `level` is enabled for `tag`.
    pub fn log_at(&self, tag: &str, idx: Option<usize>, level: LogLevel, msg: &str) {
        if level == LogLevel::Off {
            return;
        }
        let min_lvl = idx
            .map(|i| level_from_u8(self.levels[i].load(Ordering::Relaxed)))
            .unwrap_or(LogLevel::Info);
        if level < min_lvl {
            return;
        }
        let line = self.format_line(SystemTime::now(), tag, level, msg);
        let mut guard = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        // Never panic on closed stdout pipe (spec 21 §12.3 hazard 1).
        let _ = guard.stdout.write_all(line.as_bytes());
        let _ = guard.stdout.flush();
        if let Some(ref mut rot) = guard.rotator {
            let _ = rot.write_log(line.as_bytes());
        }
    }

    /// Renders a single slog line (`YYYY-MM-DD hh:mm:ss.mmm [LVL] TAG: msg\n`).
    #[must_use]
    pub fn format_line(&self, now: SystemTime, tag: &str, level: LogLevel, msg: &str) -> String {
        if self.flags.no_datetime {
            format!("[{}] {tag}: {msg}\n", level.tag())
        } else {
            let offset = if self.flags.utc { 0 } else { self.offset_secs };
            let ts = format_timestamp(now, offset);
            format!("{ts} [{}] {tag}: {msg}\n", level.tag())
        }
    }
}

/// Subsystem-scoped logger handle (mirrors `slog.Logger`).
#[derive(Clone)]
pub struct SubsystemLogger {
    tag: &'static str,
    idx: Option<usize>,
    backend: Arc<LogBackend>,
}

impl SubsystemLogger {
    /// Returns the current configured [`LogLevel`] for this subsystem
    /// (mirrors `slog.Logger.Level()`).
    #[must_use]
    pub fn level(&self) -> LogLevel {
        self.backend.level(self.tag)
    }

    /// Returns whether a record at `level` would be emitted for this subsystem.
    #[inline]
    #[must_use]
    pub fn is_enabled(&self, level: LogLevel) -> bool {
        if level == LogLevel::Off {
            return false;
        }
        let min_lvl = self
            .idx
            .map(|i| level_from_u8(self.backend.levels[i].load(Ordering::Relaxed)))
            .unwrap_or(LogLevel::Info);
        level >= min_lvl
    }

    /// Logs a `TRC` message.
    pub fn trace(&self, msg: &str) {
        self.backend
            .log_at(self.tag, self.idx, LogLevel::Trace, msg);
    }

    /// Logs a `DBG` message.
    pub fn debug(&self, msg: &str) {
        self.backend
            .log_at(self.tag, self.idx, LogLevel::Debug, msg);
    }

    /// Logs an `INF` message.
    pub fn info(&self, msg: &str) {
        self.backend.log_at(self.tag, self.idx, LogLevel::Info, msg);
    }

    /// Logs a `WRN` message.
    pub fn warn(&self, msg: &str) {
        self.backend.log_at(self.tag, self.idx, LogLevel::Warn, msg);
    }

    /// Logs an `ERR` message.
    pub fn error(&self, msg: &str) {
        self.backend
            .log_at(self.tag, self.idx, LogLevel::Error, msg);
    }

    /// Logs a `CRT` message.
    pub fn critical(&self, msg: &str) {
        self.backend
            .log_at(self.tag, self.idx, LogLevel::Critical, msg);
    }
}

static GLOBAL_BACKEND: OnceLock<Arc<LogBackend>> = OnceLock::new();

/// Returns the process-global [`LogBackend`] (initialized lazily to stdout).
#[must_use]
pub fn global() -> &'static Arc<LogBackend> {
    GLOBAL_BACKEND.get_or_init(LogBackend::new_stdout)
}

/// Returns a [`SubsystemLogger`] backed by the process-global backend.
#[must_use]
pub fn subsystem(tag: &'static str) -> SubsystemLogger {
    global().logger(tag)
}

fn subsystem_index(tag: &str) -> Option<usize> {
    SUPPORTED_SUBSYSTEMS.iter().position(|&s| s == tag)
}

fn level_from_u8(v: u8) -> LogLevel {
    match v {
        0 => LogLevel::Trace,
        1 => LogLevel::Debug,
        2 => LogLevel::Info,
        3 => LogLevel::Warn,
        4 => LogLevel::Error,
        5 => LogLevel::Critical,
        _ => LogLevel::Off,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn slog_format_level_filtering_and_logflags() {
        let buf = SharedBuf::default();
        let backend =
            LogBackend::with_writer(Box::new(buf.clone()), LogFlags::parse("nodatetime"), 0);
        let dcrw = backend.logger("DCRW");
        dcrw.debug("hidden");
        dcrw.info("hello");
        backend.set_level("DCRW", LogLevel::Debug);
        dcrw.debug("visible");
        backend.set_level("DCRW", LogLevel::Off);
        dcrw.critical("silenced");

        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert_eq!(out, "[INF] DCRW: hello\n[DBG] DCRW: visible\n");
    }

    #[test]
    fn utc_timestamp_format_matches_slog() {
        let backend =
            LogBackend::with_writer(Box::new(io::sink()), LogFlags::parse("UTC"), -5 * 3600);
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_796_618_712_345);
        assert_eq!(
            backend.format_line(t, "DCRW", LogLevel::Warn, "test msg"),
            "2026-12-07 04:45:12.345 [WRN] DCRW: test msg\n"
        );
    }
}
