// Copyright (c) 2017-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Synchronous sync-progress callbacks (`chain.Callbacks`, `chain/sync.go:89-102`,
//! Spec 15 §3.1, §7.5).

use std::fmt;
use std::sync::Arc;

/// Optional synchronous callbacks invoked by [`Syncer`](crate::Syncer) during
/// initial sync and re-syncs (mirrors Go's `chain.Callbacks`).
///
/// All callbacks run synchronously on the syncing thread; a blocking callback
/// blocks sync progression.
#[derive(Clone, Default)]
pub struct Callbacks {
    /// Fired on transitions of `wallet_synced` (`false -> true` and `true -> false`).
    pub synced: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    /// Fired before fetching missing main-chain cfilters.
    pub fetch_missing_cfilters_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired for each fetched missing-cfilter height range `(start, end)`.
    pub fetch_missing_cfilters_progress: Option<Arc<dyn Fn(i32, i32) + Send + Sync>>,
    /// Fired after missing-cfilter fetch finishes.
    pub fetch_missing_cfilters_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired before header catch-up starts.
    pub fetch_headers_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired per header batch with `(added_count, last_header_unix_time)`.
    pub fetch_headers_progress: Option<Arc<dyn Fn(i32, i64) + Send + Sync>>,
    /// Fired after header catch-up finishes.
    pub fetch_headers_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired before active address discovery starts.
    pub discover_addresses_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired after active address discovery finishes.
    pub discover_addresses_finished: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired before wallet rescan starts.
    pub rescan_started: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Fired as rescan advances (`rescanned_through` height).
    pub rescan_progress: Option<Arc<dyn Fn(i32) + Send + Sync>>,
    /// Fired after wallet rescan finishes.
    pub rescan_finished: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for Callbacks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Callbacks")
            .field("synced", &self.synced.is_some())
            .field(
                "fetch_missing_cfilters_started",
                &self.fetch_missing_cfilters_started.is_some(),
            )
            .field(
                "fetch_missing_cfilters_progress",
                &self.fetch_missing_cfilters_progress.is_some(),
            )
            .field(
                "fetch_missing_cfilters_finished",
                &self.fetch_missing_cfilters_finished.is_some(),
            )
            .field(
                "fetch_headers_started",
                &self.fetch_headers_started.is_some(),
            )
            .field(
                "fetch_headers_progress",
                &self.fetch_headers_progress.is_some(),
            )
            .field(
                "fetch_headers_finished",
                &self.fetch_headers_finished.is_some(),
            )
            .field(
                "discover_addresses_started",
                &self.discover_addresses_started.is_some(),
            )
            .field(
                "discover_addresses_finished",
                &self.discover_addresses_finished.is_some(),
            )
            .field("rescan_started", &self.rescan_started.is_some())
            .field("rescan_progress", &self.rescan_progress.is_some())
            .field("rescan_finished", &self.rescan_finished.is_some())
            .finish()
    }
}
