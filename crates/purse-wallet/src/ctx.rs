// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The cancellation context the [`NetworkBackend`](crate::NetworkBackend)
//! methods take, in place of Go's `context.Context` (ADR-0008,
//! "Cancellation, time and timeouts").
//!
//! ADR-0008 places `Ctx`, `Clock` and the spawn helper in one crate of
//! their own, which does not exist yet. This module holds the part the
//! wallet skeleton needs now: a background context, cancellable children
//! (`context.WithCancel`), and Go's `Err` with Go's text. Deadlines,
//! `Done` channels and `AfterFunc` come with the clock; when that crate
//! lands, this type moves there and the wallet re-exports it.
//!
//! As in Go, cancelling a context cancels its children synchronously,
//! before [`Cancel::cancel`] returns, and a child made from a cancelled
//! context is cancelled from the start. Dropping a [`Cancel`] cancels its
//! context, as ADR-0008 prescribes; Go's `go vet` asks for the same of a
//! `CancelFunc`.

use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use purse_errors::AnyError;

/// Go's `context.Canceled`: the error of a context cancelled through its
/// [`Cancel`]. A sentinel: compare with [`AnyError::is`].
pub static CANCELED: LazyLock<AnyError> = LazyLock::new(|| AnyError::new("context canceled"));

/// A cancellation context (Go's `context.Context`, without deadlines or
/// values).
///
/// Cloning shares the context: every clone is cancelled together.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    node: Option<Arc<Node>>,
}

/// The cancel handle of a context made by [`Ctx::with_cancel`] (Go's
/// `CancelFunc`). Dropping it cancels the context.
#[derive(Debug)]
pub struct Cancel {
    node: Option<Arc<Node>>,
}

#[derive(Debug, Default)]
struct Node {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    err: Option<AnyError>,
    children: Vec<Weak<Node>>,
    callbacks: Vec<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("err", &self.err)
            .field("children", &self.children.len())
            .field("callbacks", &self.callbacks.len())
            .finish()
    }
}

impl Node {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets `err` unless the node is already done, then cancels the
    /// children and invokes registered `after_func` callbacks outside this
    /// node's lock.
    fn cancel(&self, err: &AnyError) {
        let (children, callbacks) = {
            let mut st = self.lock();
            if st.err.is_some() {
                return;
            }
            st.err = Some(err.clone());
            (
                std::mem::take(&mut st.children),
                std::mem::take(&mut st.callbacks),
            )
        };
        for child in children.iter().filter_map(Weak::upgrade) {
            child.cancel(err);
        }
        for cb in callbacks {
            cb();
        }
    }
}

impl Ctx {
    /// Go's `context.Background()`: never cancelled.
    pub fn background() -> Ctx {
        Ctx { node: None }
    }

    /// Go's `context.WithCancel(ctx)`: a child context cancelled by the
    /// returned [`Cancel`] or when this context is cancelled.
    pub fn with_cancel(&self) -> (Ctx, Cancel) {
        let child = Arc::new(Node::default());
        if let Some(parent) = &self.node {
            let mut st = parent.lock();
            match &st.err {
                Some(err) => child.lock().err = Some(err.clone()),
                None => {
                    st.children.retain(|w| w.strong_count() > 0);
                    st.children.push(Arc::downgrade(&child));
                }
            }
        }
        (
            Ctx {
                node: Some(Arc::clone(&child)),
            },
            Cancel { node: Some(child) },
        )
    }

    /// Go's `ctx.Err()`: `None` while the context is live, else the error
    /// it was cancelled with ([`CANCELED`]).
    pub fn err(&self) -> Option<AnyError> {
        self.node.as_ref().and_then(|n| n.lock().err.clone())
    }

    /// Whether the context has been cancelled (Go's `ctx.Err() != nil`).
    pub fn is_done(&self) -> bool {
        self.node.as_ref().is_some_and(|n| n.lock().err.is_some())
    }

    /// Registers `f` to run synchronously when this context is cancelled
    /// (Go's `context.AfterFunc`, without spawning a thread). If the context
    /// is already cancelled, `f` runs immediately before returning; for
    /// [`Ctx::background()`], `f` is never called and dropped immediately.
    pub fn after_func<F: FnOnce() + Send + 'static>(&self, f: F) {
        let Some(node) = &self.node else {
            return;
        };
        let run_now = {
            let mut st = node.lock();
            if st.err.is_some() {
                true
            } else {
                st.callbacks.push(Box::new(f));
                return;
            }
        };
        if run_now {
            f();
        }
    }
}

impl Cancel {
    /// A cancel handle that cancels nothing (the no-op `CancelFunc` Go's
    /// `OfflineNetworkBackend.WrapContext` returns).
    pub fn noop() -> Cancel {
        Cancel { node: None }
    }

    /// Cancels the context and every context made from it, with
    /// [`CANCELED`]. Cancelling twice changes nothing.
    pub fn cancel(self) {
        drop(self);
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        if let Some(node) = self.node.take() {
            node.cancel(&CANCELED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_is_never_done() {
        let ctx = Ctx::background();
        assert!(!ctx.is_done());
        assert!(ctx.err().is_none());
    }

    #[test]
    fn cancel_reaches_children_and_grandchildren() {
        let (a, cancel_a) = Ctx::background().with_cancel();
        let (b, _cancel_b) = a.with_cancel();
        let (c, _cancel_c) = b.with_cancel();
        assert!(!c.is_done());
        cancel_a.cancel();
        for ctx in [&a, &b, &c] {
            let err = ctx.err().expect("cancelled");
            assert!(err.is(&CANCELED));
            assert_eq!(err.to_string(), "context canceled");
        }
    }

    #[test]
    fn cancelling_a_child_leaves_the_parent() {
        let (a, _cancel_a) = Ctx::background().with_cancel();
        let (b, cancel_b) = a.with_cancel();
        drop(cancel_b);
        assert!(b.is_done());
        assert!(!a.is_done());
    }

    #[test]
    fn child_of_a_cancelled_context_starts_cancelled() {
        let (a, cancel_a) = Ctx::background().with_cancel();
        cancel_a.cancel();
        let (b, _cancel_b) = a.with_cancel();
        assert!(b.err().is_some_and(|e| e.is(&CANCELED)));
    }

    #[test]
    fn noop_cancel_cancels_nothing() {
        let (a, _cancel_a) = Ctx::background().with_cancel();
        Cancel::noop().cancel();
        assert!(!a.is_done());
    }
}
