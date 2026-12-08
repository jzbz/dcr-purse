// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Thread-safe bounded LRU set mirroring `dcrwallet/v5/lru.Cache[T]`
//! (`lru/cache.go`, spec 14 §2.3 & Q-01).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};

/// Bounded LRU set holding up to `limit + 1` entries to match Go
/// `dcrwallet/v5/lru.Cache[T]` (`lru/cache.go:47-54`, spec 14 Q-01).
#[derive(Debug)]
pub struct LruCache<T>
where
    T: Eq + Hash + Clone,
{
    limit: usize,
    inner: Mutex<LruInner<T>>,
}

#[derive(Debug)]
struct LruInner<T> {
    /// Front = most recently added; back = oldest.
    order: VecDeque<T>,
    /// Fast membership map (value is unit; `order` tracks recency).
    set: HashMap<T, ()>,
}

impl<T> LruCache<T>
where
    T: Eq + Hash + Clone,
{
    /// Creates a new LRU set with Go's `limit` parameter (effective capacity
    /// `limit + 1`, matching `len > limit` eviction before insert).
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            inner: Mutex::new(LruInner {
                order: VecDeque::with_capacity(limit.saturating_add(1)),
                set: HashMap::with_capacity(limit.saturating_add(1)),
            }),
        }
    }

    /// Inserts `item` at the front (most-recent position).
    ///
    /// If `item` is already present, moves it to the front without evicting.
    /// Otherwise, if the cache currently holds strictly more than `limit`
    /// items (i.e. `limit + 1`), evicts the oldest (back) item before pushing
    /// `item` to the front — reproducing `lru/cache.go:36-59` (Q-01).
    pub fn add(&self, item: T) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.set.contains_key(&item) {
            if let Some(pos) = g.order.iter().position(|x| x == &item) {
                g.order.remove(pos);
            }
            g.order.push_front(item);
            return;
        }
        if g.set.len() > self.limit
            && let Some(oldest) = g.order.pop_back()
        {
            g.set.remove(&oldest);
        }
        g.set.insert(item.clone(), ());
        g.order.push_front(item);
    }

    /// Reports whether `item` is currently in the cache without changing its
    /// recency (`lru/cache.go:62-67`).
    #[must_use]
    pub fn contains(&self, item: &T) -> bool {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.set.contains_key(item)
    }

    /// Number of items currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set
            .len()
    }

    /// Whether the cache currently holds zero items.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q01_capacity_is_limit_plus_one() {
        let c = LruCache::new(2);
        c.add("a");
        c.add("b");
        c.add("c");
        // Holds limit + 1 = 3 entries before evicting.
        assert_eq!(c.len(), 3);
        assert!(c.contains(&"a"));
        assert!(c.contains(&"b"));
        assert!(c.contains(&"c"));

        // Touching "a" via add moves it to front; next insert evicts "b".
        c.add("a");
        c.add("d");
        assert_eq!(c.len(), 3);
        assert!(c.contains(&"a"));
        assert!(!c.contains(&"b"));
        assert!(c.contains(&"c"));
        assert!(c.contains(&"d"));

        // contains does not refresh recency.
        assert!(c.contains(&"c"));
        c.add("e");
        assert!(!c.contains(&"c"));
    }
}
