// Copyright (c) 2018-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Peer reconnect backoff arithmetic (`spv/sync.go:615-624`) and ADR-0019
//! below-birthday committed-filter need masks (`FB1`, `FB11`, `FB12`).

use std::time::Duration;

use dcroxide_crypto::rand::Prng;
use dcroxide_wire::BlockHeader;
use purse_store::BirthState;

/// Base additive term in [`next_backoff`] (5 seconds).
const BACKOFF_BASE_NS: u64 = 5_000_000_000;

/// Maximum backoff cap (90 seconds).
const BACKOFF_MAX_NS: u64 = 90_000_000_000;

/// Jitter half-width in nanoseconds (200 ms).
const JITTER_HALF_NS: i64 = 200_000_000;

/// Exact port of Go's `nextBackoff(d time.Duration) time.Duration`
/// (`spv/sync.go:615-619`):
/// `min(5s + d * 95 / 100, 90s)` using integer nanosecond arithmetic.
#[must_use]
pub fn next_backoff(d: Duration) -> Duration {
    let d_ns = d.as_nanos();
    let scaled = d_ns
        .saturating_mul(95)
        .checked_div(100)
        .unwrap_or(u128::from(BACKOFF_MAX_NS));
    let total = u128::from(BACKOFF_BASE_NS).saturating_add(scaled);
    let capped = total.min(u128::from(BACKOFF_MAX_NS));
    Duration::from_nanos(u64::try_from(capped).unwrap_or(BACKOFF_MAX_NS))
}

/// Exact port of Go's `backoffJitter() time.Duration` (`spv/sync.go:621-624`):
/// returns a uniformly random signed nanosecond offset in `[-200 ms, +200 ms)`.
#[must_use]
pub fn backoff_jitter() -> i64 {
    let mut prng = Prng::new().unwrap_or_else(|_| Prng::from_seed([0x5au8; 32]));
    let span: u64 = 400_000_000;
    let r = prng.uint64() % span;
    #[allow(clippy::cast_possible_wrap, reason = "r < 400_000_000 fits in i64")]
    {
        (r as i64).saturating_sub(JITTER_HALF_NS)
    }
}

/// Uniformly random initial candidate jitter in `[0, 200 ms)` (`spv/sync.go:694`).
#[must_use]
pub(crate) fn initial_candidate_jitter() -> Duration {
    let mut prng = Prng::new().unwrap_or_else(|_| Prng::from_seed([0xa5u8; 32]));
    Duration::from_nanos(prng.uint64() % 200_000_000)
}

/// Computes which headers in a `getheaders` batch need committed filters under
/// ADR-0019 `FB1`, `FB11`, `FB12` and ADR-0014 `S15`.
///
/// `resolved_birth_height` carries forward a time-based birthday height that
/// already resolved in an earlier in-flight pipeline batch (before Stage 3
/// commits the resolved `BirthState` to the store). Returns `(need_mask,
/// updated_resolved_birth_height)`.
#[must_use]
pub fn compute_cfilter_need_mask(
    birth: Option<&BirthState>,
    resolved_birth_height: Option<u32>,
    headers: &[BlockHeader],
) -> (Vec<bool>, Option<u32>) {
    if let Some(rbh) = resolved_birth_height {
        let mask = headers.iter().map(|h| h.height >= rbh).collect();
        return (mask, Some(rbh));
    }

    let Some(b) = birth else {
        return (vec![true; headers.len()], None);
    };
    if !b.set_from_time {
        return (headers.iter().map(|h| h.height >= b.height).collect(), None);
    }

    // Pending time-based birthday (or PendingBoth).
    // If a header in this batch resolves the birthday (`timestamp > b.time`
    // and `height > 0`), then its parent (`height - 1`, if present in this
    // batch with `height > 0`) is the resolved birthday block and MUST also
    // carry its filter so ChainSwitch writes it without an extra round-trip.
    let resolve_idx = headers
        .iter()
        .position(|h| i64::from(h.timestamp) > b.time && h.height != 0);

    let mut mask = vec![false; headers.len()];
    if let Some(ri) = resolve_idx {
        let resolved_h = headers[ri].height.saturating_sub(1);
        let effective_h = if b.set_from_height {
            resolved_h.min(b.height)
        } else {
            resolved_h
        };
        for (i, h) in headers.iter().enumerate() {
            if i >= ri
                || (h.height >= effective_h && h.height > 0)
                || (b.set_from_height && h.height >= b.height)
            {
                mask[i] = true;
            }
        }
        (mask, Some(effective_h))
    } else if b.set_from_height {
        for (i, h) in headers.iter().enumerate() {
            if h.height >= b.height {
                mask[i] = true;
            }
        }
        (mask, None)
    } else {
        (mask, None)
    }
}
