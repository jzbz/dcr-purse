// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Rotating, gzip-compressing log file mirroring `github.com/jrick/logrotate`
//! v1.0.0 (`rotator/rotator.go`, spec 21 §4.3).

#![allow(clippy::arithmetic_side_effects)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use flate2::Compression;
use flate2::write::GzEncoder;

/// Rotating log file writer with asynchronous gzip compression.
pub struct Rotator {
    path: PathBuf,
    threshold_bytes: u64,
    max_rolls: usize,
    file: Option<File>,
    size: u64,
    compress_tx: Option<mpsc::Sender<PathBuf>>,
    compress_worker: Option<JoinHandle<()>>,
}

impl Rotator {
    /// Opens or creates `path` for appending and starts the background gzip
    /// compression worker (`rotator.New(filename, sizeKiB, false, maxRolls)`).
    ///
    /// Threshold in bytes is `1000 * size_kib` (reproducing `logrotate`
    /// `rotator.go:75`, spec 21 §4.3). Parent directories are created with
    /// mode `0700` on Unix.
    pub fn new(path: impl Into<PathBuf>, size_kib: i64, max_rolls: usize) -> io::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            create_dir_all_owner_only(parent)?;
        }
        let file = open_log_file(&path, true)?;
        let size = file.metadata()?.len();
        let threshold_bytes = u64::try_from(size_kib.max(0))
            .unwrap_or(0)
            .saturating_mul(1000);

        let (tx, rx) = mpsc::channel::<PathBuf>();
        let worker = thread::Builder::new()
            .name("log-compress".to_string())
            .spawn(move || {
                while let Ok(roll_path) = rx.recv() {
                    let _ = compress_roll(&roll_path);
                }
            })?;

        Ok(Self {
            path,
            threshold_bytes,
            max_rolls,
            file: Some(file),
            size,
            compress_tx: Some(tx),
            compress_worker: Some(worker),
        })
    }

    /// Writes `bytes` to the active log file and rotates if the running size
    /// reaches the threshold on a newline-terminated write.
    pub fn write_log(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "rotator closed"));
        };
        file.write_all(bytes)?;
        self.size = self.size.saturating_add(bytes.len() as u64);

        if self.size >= self.threshold_bytes && bytes.last() == Some(&b'\n') {
            self.rotate()?;
        }
        Ok(())
    }

    /// Closes the active log file and waits for all queued gzip jobs to finish
    /// (spec 21 §5.3.1 deferred action D1).
    pub fn close(&mut self) -> io::Result<()> {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        drop(self.compress_tx.take());
        if let Some(handle) = self.compress_worker.take() {
            let _ = handle.join();
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        let next_roll = next_roll_number(&self.path)?;
        // Drop/close active file before renaming (required on Windows).
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }

        let mut roll_os = self.path.as_os_str().to_os_string();
        roll_os.push(format!(".{next_roll}"));
        let roll_path = PathBuf::from(roll_os);

        fs::rename(&self.path, &roll_path)?;

        if self.max_rolls > 0 && next_roll > self.max_rolls as u64 {
            let oldest_keep = next_roll - self.max_rolls as u64;
            for n in 1..=oldest_keep {
                let mut old_gz = self.path.as_os_str().to_os_string();
                old_gz.push(format!(".{n}.gz"));
                let _ = fs::remove_file(PathBuf::from(old_gz));
            }
        }

        let fresh = open_log_file(&self.path, false)?;
        self.file = Some(fresh);
        self.size = 0;

        if let Some(tx) = &self.compress_tx {
            let _ = tx.send(roll_path);
        }
        Ok(())
    }
}

impl Drop for Rotator {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn open_log_file(path: &Path, append: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE
        opts.share_mode(0x0000_0001 | 0x0000_0002);
    }
    opts.open(path)
}

fn create_dir_all_owner_only(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn next_roll_number(log_path: &Path) -> io::Result<u64> {
    let Some(file_name) = log_path.file_name().and_then(|s| s.to_str()) else {
        return Ok(1);
    };
    let parent = match log_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let prefix = format!("{file_name}.");
    let mut highest: u64 = 0;

    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(rest) = name_str.strip_prefix(&prefix) else {
                continue;
            };
            let num_part = rest.strip_suffix(".gz").unwrap_or(rest);
            if let Ok(n) = num_part.parse::<u64>() {
                highest = highest.max(n);
            }
        }
    }
    Ok(highest + 1)
}

fn compress_roll(roll_path: &Path) -> io::Result<()> {
    let mut gz_os = roll_path.as_os_str().to_os_string();
    gz_os.push(".gz");
    let gz_path = PathBuf::from(gz_os);

    let mut src = File::open(roll_path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644);
    }
    let dst = opts.open(&gz_path)?;
    let mut encoder = GzEncoder::new(dst, Compression::default());
    io::copy(&mut src, &mut encoder)?;
    encoder.finish()?;
    drop(src);
    let _ = fs::remove_file(roll_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tempfile::TempDir;

    #[test]
    fn rotator_rolls_and_gzips_at_1000_bytes_per_kib() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("logs").join("dcr-purse.log");
        let mut rot = Rotator::new(&log_path, 1, 0).unwrap();

        // Write 600 bytes (< 1000): no rotation yet.
        let line = format!("{}\n", "a".repeat(599));
        rot.write_log(line.as_bytes()).unwrap();
        assert!(!dir.path().join("logs").join("dcr-purse.log.1.gz").exists());

        // Second 600 bytes crosses 1000 -> rotates to .1 and compresses to .1.gz.
        rot.write_log(line.as_bytes()).unwrap();
        // Write a third line into the fresh active log file.
        rot.write_log(b"fresh line\n").unwrap();
        rot.close().unwrap();

        let gz_path = dir.path().join("logs").join("dcr-purse.log.1.gz");
        assert!(gz_path.exists());
        assert!(!dir.path().join("logs").join("dcr-purse.log.1").exists());

        let mut gz = GzDecoder::new(File::open(&gz_path).unwrap());
        let mut decompressed = String::new();
        gz.read_to_string(&mut decompressed).unwrap();
        assert_eq!(decompressed, format!("{line}{line}"));

        let active = fs::read_to_string(&log_path).unwrap();
        assert_eq!(active, "fresh line\n");
    }
}
