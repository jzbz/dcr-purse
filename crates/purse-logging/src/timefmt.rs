// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Local and UTC `YYYY-MM-DD hh:mm:ss.mmm` timestamp formatting for `slog`
//! (spec 21 §4.3).
//!
//! Resolves the process's local UTC offset once at startup (matching
//! `dcroxide-node`'s fixed-offset rule) without `unsafe` code: reads
//! `/etc/localtime` TZif v1/v2/v3 on Unix and `dcroxide-winsvc`
//! `time_zone_information` on Windows, falling back to UTC on any failure.

#![allow(clippy::arithmetic_side_effects)]

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Cached local UTC offset in seconds east of UTC.
static LOCAL_OFFSET_SECS: OnceLock<i64> = OnceLock::new();

/// Returns the cached local UTC offset in seconds (positive east of UTC).
#[must_use]
pub fn local_offset_secs() -> i64 {
    *LOCAL_OFFSET_SECS.get_or_init(detect_local_offset_secs)
}

/// Formats a `SystemTime` as `YYYY-MM-DD hh:mm:ss.mmm` with milliseconds
/// truncated (not rounded), shifted by `offset_secs`.
#[must_use]
pub fn format_timestamp(now: SystemTime, offset_secs: i64) -> String {
    let (secs, millis) = match now.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_millis()),
        Err(e) => {
            let d = e.duration();
            let s = d.as_secs() as i64;
            let ns = d.subsec_nanos();
            if ns == 0 {
                (-s, 0)
            } else {
                (-s - 1, (1_000_000_000 - ns) / 1_000_000)
            }
        }
    };
    format_unix_millis(secs, millis, offset_secs)
}

/// Formats `(unix_secs, millis, offset_secs)` as `YYYY-MM-DD hh:mm:ss.mmm`.
#[must_use]
pub fn format_unix_millis(unix_secs: i64, millis: u32, offset_secs: i64) -> String {
    let local = unix_secs.saturating_add(offset_secs);
    let days = local.div_euclid(86_400);
    let sod = local.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn detect_local_offset_secs() -> i64 {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    #[cfg(unix)]
    {
        if let Ok(tz) = std::env::var("TZ") {
            let tz_trim = tz.trim();
            if tz_trim.is_empty() || tz_trim == "UTC" || tz_trim == "GMT" || tz_trim == "Z" {
                return 0;
            }
            if let Some(path) = tz_trim.strip_prefix(':') {
                if let Ok(bytes) = std::fs::read(path)
                    && let Some(off) = parse_tzif_offset(&bytes, now_unix)
                {
                    return off;
                }
            } else {
                let candidate = format!("/usr/share/zoneinfo/{tz_trim}");
                if let Ok(bytes) = std::fs::read(&candidate)
                    && let Some(off) = parse_tzif_offset(&bytes, now_unix)
                {
                    return off;
                }
            }
        }
        if let Ok(bytes) = std::fs::read("/etc/localtime")
            && let Some(off) = parse_tzif_offset(&bytes, now_unix)
        {
            return off;
        }
        0
    }

    #[cfg(windows)]
    {
        let _ = now_unix;
        if let Some(tzi) = dcroxide_winsvc::time_zone_information() {
            // Windows bias: UTC = local + bias (in minutes), so offset = -bias * 60.
            // Use standard_bias as a stable baseline offset.
            let total_mins = i64::from(tzi.bias) + i64::from(tzi.standard_bias);
            return -total_mins * 60;
        }
        0
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = now_unix;
        0
    }
}

/// Minimal RFC 8536 TZif v1/v2/v3 parser returning the UTC offset in seconds
/// active at `now_unix`.
#[cfg(unix)]
fn parse_tzif_offset(data: &[u8], now_unix: i64) -> Option<i64> {
    if data.len() < 44 || &data[0..4] != b"TZif" {
        return None;
    }
    let version = data[4];
    let read_u32 = |off: usize| -> Option<usize> {
        let slice: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(slice) as usize)
    };

    let parse_block = |base: usize, wide: bool| -> Option<(i64, usize)> {
        let isutcnt = read_u32(base + 20)?;
        let isstdcnt = read_u32(base + 24)?;
        let leapcnt = read_u32(base + 28)?;
        let timecnt = read_u32(base + 32)?;
        let typecnt = read_u32(base + 36)?;
        let charcnt = read_u32(base + 40)?;
        if typecnt == 0 {
            return None;
        }

        let time_size = if wide { 8 } else { 4 };
        let leap_size = if wide { 12 } else { 8 };
        let times_start = base + 44;
        let types_start = times_start.checked_add(timecnt.checked_mul(time_size)?)?;
        let ttinfo_start = types_start.checked_add(timecnt)?;
        let ttinfo_end = ttinfo_start.checked_add(typecnt.checked_mul(6)?)?;
        let end = ttinfo_end
            .checked_add(charcnt)?
            .checked_add(leapcnt.checked_mul(leap_size)?)?
            .checked_add(isstdcnt)?
            .checked_add(isutcnt)?;
        if end > data.len() {
            return None;
        }

        let mut chosen_type: usize = 0;
        for i in 0..timecnt {
            let off = times_start + i * time_size;
            let t = if wide {
                i64::from_be_bytes(data[off..off + 8].try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(data[off..off + 4].try_into().ok()?))
            };
            if t <= now_unix {
                chosen_type = usize::from(data[types_start + i]);
            } else {
                break;
            }
        }
        if chosen_type >= typecnt {
            return None;
        }
        let info_off = ttinfo_start + chosen_type * 6;
        let utoff = i32::from_be_bytes(data[info_off..info_off + 4].try_into().ok()?);
        Some((i64::from(utoff), end))
    };

    let (v1_off, v1_end) = parse_block(0, false)?;
    if (version == b'2' || version == b'3')
        && data.get(v1_end..v1_end + 4) == Some(b"TZif")
        && let Some((v2_off, _)) = parse_block(v1_end, true)
    {
        return Some(v2_off);
    }
    Some(v1_off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_unix_millis_utc_and_offset() {
        // 1970-01-01 00:00:00.000
        assert_eq!(format_unix_millis(0, 0, 0), "1970-01-01 00:00:00.000");
        // 2026-12-07 04:45:12.345 UTC = 1796618712
        assert_eq!(
            format_unix_millis(1_796_618_712, 345, 0),
            "2026-12-07 04:45:12.345"
        );
        // -05:00 EST
        assert_eq!(
            format_unix_millis(1_796_618_712, 345, -5 * 3600),
            "2026-12-06 23:45:12.345"
        );
    }
}
