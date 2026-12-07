// SPDX-License-Identifier: ISC
//! Help cache for JSON-RPC `help` (Phase 7 OQ6 (a)): renders one-line usages
//! and per-command help from `purse-rpctypes` descriptors + extracted Go
//! `en_US` description map, and releases the cache mutex before forwarding
//! unknown commands to `dcrd` (fixing Go Q-B41).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use dcroxide_dcrjson::Registry;
use purse_rpctypes::help::{
    HELP_METHODS, generate_method_help, generate_request_usages, help_descs_en_us,
};

/// Lazily populated help text cache for wallet JSON-RPC commands.
pub(crate) struct HelpCache {
    inner: Mutex<Option<HelpCacheInner>>,
}

struct HelpCacheInner {
    usages: String,
    methods: HashMap<String, String>,
}

impl HelpCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    fn ensure_init<'a>(
        guard: &'a mut Option<HelpCacheInner>,
        registry: &Registry,
    ) -> &'a HelpCacheInner {
        guard.get_or_insert_with(|| {
            let descs = help_descs_en_us();
            let usages = generate_request_usages(registry)
                .expect("purse-rpctypes requestUsages must generate cleanly");
            let mut methods = HashMap::with_capacity(HELP_METHODS.len());
            for &m in HELP_METHODS {
                let text = generate_method_help(registry, &descs, m)
                    .unwrap_or_else(|e| panic!("purse-rpctypes help for {m} failed: {e}"))
                    .unwrap_or_else(|| panic!("missing help result types for {m}"));
                methods.insert(m.to_string(), text);
            }
            HelpCacheInner { usages, methods }
        })
    }

    /// Return the wallet's one-line `requestUsages` string (lock released
    /// before returning so callers never hold it across a `dcrd` round trip).
    pub(crate) fn request_usages(&self, registry: &Registry) -> String {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        Self::ensure_init(&mut guard, registry).usages.clone()
    }

    /// Look up detailed help for a single wallet method, releasing the lock
    /// immediately before any `dcrd` forwarding (fixing Go Q-B41).
    pub(crate) fn method_help(&self, registry: &Registry, command: &str) -> Option<String> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        Self::ensure_init(&mut guard, registry)
            .methods
            .get(command)
            .cloned()
    }
}
