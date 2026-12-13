// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Shared cancellation context across `dcr-purse` crates, in place of Go's
//! `context.Context` (ADR-0008, "Cancellation, time and timeouts").
//!
//! Provides a background context, cancellable children (`context.WithCancel`),
//! a `done_rx` channel (`<-ctx.Done()`), synchronous `after_func` callbacks,
//! and Go's `context.Canceled` sentinel error (`CANCELED`).
//!
//! As in Go, cancelling a context cancels its children synchronously before
//! [`Cancel::cancel`] returns, and a child made from a cancelled context is
//! cancelled from the start. Dropping a [`Cancel`] cancels its context.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use crossbeam_channel::{Receiver, Sender};
use purse_errors::AnyError;

/// Go's `context.Canceled`: the error of a context cancelled through its
/// [`Cancel`]. A sentinel: compare with [`AnyError::is`].
pub static CANCELED: LazyLock<AnyError> = LazyLock::new(|| AnyError::new("context canceled"));

/// A cancellation context (Go's `context.Context`, without values).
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

/// Handle returned by [`Ctx::after_func`] to deregister a callback before the
/// context cancels (Go's `context.AfterFunc` `stop func() bool`).
#[derive(Debug)]
pub struct AfterFuncStop {
    node: Option<Weak<Node>>,
    id: u64,
}

impl AfterFuncStop {
    /// Deregisters the callback if it has not yet run or been stopped.
    ///
    /// Returns `true` if the callback was removed before execution (dropping
    /// its closure and captured state immediately outside the context lock),
    /// or `false` if the context had already been cancelled, was
    /// [`Ctx::background()`], or the callback was already stopped.
    pub fn stop(self) -> bool {
        let Some(weak) = self.node else {
            return false;
        };
        let Some(node) = weak.upgrade() else {
            return false;
        };
        let removed = {
            let mut st = node.lock();
            st.callbacks.remove(&self.id)
        };
        removed.is_some()
    }
}

#[derive(Debug)]
struct Node {
    done_rx: Receiver<()>,
    state: Mutex<State>,
}

struct State {
    err: Option<AnyError>,
    done_tx: Option<Sender<()>>,
    children: Vec<Weak<Node>>,
    next_cb_id: u64,
    callbacks: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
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
    fn new_live() -> Arc<Self> {
        let (tx, rx) = crossbeam_channel::bounded(0);
        Arc::new(Self {
            done_rx: rx,
            state: Mutex::new(State {
                err: None,
                done_tx: Some(tx),
                children: Vec::new(),
                next_cb_id: 1,
                callbacks: BTreeMap::new(),
            }),
        })
    }

    fn new_cancelled(err: AnyError) -> Arc<Self> {
        let (tx, rx) = crossbeam_channel::bounded(0);
        drop(tx);
        Arc::new(Self {
            done_rx: rx,
            state: Mutex::new(State {
                err: Some(err),
                done_tx: None,
                children: Vec::new(),
                next_cb_id: 1,
                callbacks: BTreeMap::new(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets `err` unless the node is already done, closes `done_rx` by
    /// dropping `done_tx`, then cancels the children and invokes registered
    /// `after_func` callbacks outside this node's lock.
    fn cancel(&self, err: &AnyError) {
        let (children, callbacks) = {
            let mut st = self.lock();
            if st.err.is_some() {
                return;
            }
            st.err = Some(err.clone());
            // Dropping the sole Sender immediately wakes all receivers on `done_rx`.
            drop(st.done_tx.take());
            (
                std::mem::take(&mut st.children),
                std::mem::take(&mut st.callbacks),
            )
        };
        for child in children.iter().filter_map(Weak::upgrade) {
            child.cancel(err);
        }
        for cb in callbacks.into_values() {
            cb();
        }
    }
}

impl Ctx {
    /// Go's `context.Background()`: never cancelled.
    #[must_use]
    pub fn background() -> Ctx {
        Ctx { node: None }
    }

    /// Go's `context.WithCancel(ctx)`: a child context cancelled by the
    /// returned [`Cancel`] or when this context is cancelled.
    #[must_use]
    pub fn with_cancel(&self) -> (Ctx, Cancel) {
        let child = if let Some(parent) = &self.node {
            let mut st = parent.lock();
            match &st.err {
                Some(err) => Node::new_cancelled(err.clone()),
                None => {
                    let node = Node::new_live();
                    st.children.retain(|w| w.strong_count() > 0);
                    st.children.push(Arc::downgrade(&node));
                    node
                }
            }
        } else {
            Node::new_live()
        };
        (
            Ctx {
                node: Some(Arc::clone(&child)),
            },
            Cancel { node: Some(child) },
        )
    }

    /// Like [`Ctx::with_cancel`], except the returned child context is
    /// cancelled when *either* `self` *or* `other` is cancelled (or when the
    /// returned [`Cancel`] handle is invoked/dropped). Uses weak child links
    /// with zero background threads (used by `NetworkBackend::wrap_context`).
    #[must_use]
    pub fn with_cancel_on(&self, other: &Ctx) -> (Ctx, Cancel) {
        let (child, cancel) = self.with_cancel();
        if let (Some(child_node), Some(other_node)) = (&child.node, &other.node) {
            let mut st = other_node.lock();
            if let Some(err) = &st.err {
                let err = err.clone();
                drop(st);
                child_node.cancel(&err);
            } else {
                st.children.retain(|w| w.strong_count() > 0);
                st.children.push(Arc::downgrade(child_node));
            }
        }
        (child, cancel)
    }

    /// Go's `ctx.Err()`: `None` while the context is live, else the error
    /// it was cancelled with ([`CANCELED`]).
    #[must_use]
    pub fn err(&self) -> Option<AnyError> {
        self.node.as_ref().and_then(|n| n.lock().err.clone())
    }

    /// Whether the context has been cancelled (Go's `ctx.Err() != nil`).
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.node.as_ref().is_some_and(|n| n.lock().err.is_some())
    }

    /// Go's `<-ctx.Done()`: returns a `crossbeam_channel::Receiver<()>` that
    /// closes (returning `Err(RecvError)`) as soon as this context is
    /// cancelled, or `None` for [`Ctx::background()`] (which is never
    /// cancelled). Cloning this receiver is O(1) and never grows state on the
    /// context node.
    #[must_use]
    pub fn done_rx(&self) -> Option<Receiver<()>> {
        self.node.as_ref().map(|n| n.done_rx.clone())
    }

    /// Registers `f` to run synchronously when this context is cancelled
    /// (Go's `context.AfterFunc`, without spawning a thread) and returns an
    /// [`AfterFuncStop`] handle that can deregister `f` before cancellation.
    ///
    /// If the context is already cancelled, `f` runs immediately before
    /// returning and the returned handle's [`AfterFuncStop::stop`] returns
    /// `false`; for [`Ctx::background()`], `f` is never called and dropped
    /// immediately.
    pub fn after_func<F: FnOnce() + Send + 'static>(&self, f: F) -> AfterFuncStop {
        let Some(node) = &self.node else {
            return AfterFuncStop { node: None, id: 0 };
        };
        let run_now = {
            let mut st = node.lock();
            if st.err.is_some() {
                true
            } else {
                let id = st.next_cb_id;
                st.next_cb_id = st.next_cb_id.wrapping_add(1);
                st.callbacks.insert(id, Box::new(f));
                return AfterFuncStop {
                    node: Some(Arc::downgrade(node)),
                    id,
                };
            }
        };
        if run_now {
            f();
        }
        AfterFuncStop { node: None, id: 0 }
    }
}

impl Cancel {
    /// A cancel handle that cancels nothing (the no-op `CancelFunc` Go's
    /// `OfflineNetworkBackend.WrapContext` returns).
    #[must_use]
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
        assert!(ctx.done_rx().is_none());
    }

    #[test]
    fn cancel_reaches_children_and_wakes_done_rx() {
        let (a, cancel_a) = Ctx::background().with_cancel();
        let (b, _cancel_b) = a.with_cancel();
        let (c, _cancel_c) = b.with_cancel();
        let rx_c = c.done_rx().expect("done_rx");
        assert!(rx_c.try_recv().is_err());
        assert!(!c.is_done());
        cancel_a.cancel();
        assert_eq!(
            rx_c.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        );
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
        assert_eq!(
            b.done_rx().expect("done_rx").try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn noop_cancel_cancels_nothing() {
        let (a, _cancel_a) = Ctx::background().with_cancel();
        Cancel::noop().cancel();
        assert!(!a.is_done());
    }

    #[test]
    fn with_cancel_on_cancels_from_either_parent() {
        let (p1, c1) = Ctx::background().with_cancel();
        let (p2, c2) = Ctx::background().with_cancel();
        let (child, _cc) = p1.with_cancel_on(&p2);
        assert!(!child.is_done());
        c2.cancel();
        assert!(child.is_done());
        assert!(!p1.is_done());
        c1.cancel();

        let (p3, _c3) = Ctx::background().with_cancel();
        let (already, c_already) = Ctx::background().with_cancel();
        c_already.cancel();
        let (child2, _cc2) = p3.with_cancel_on(&already);
        assert!(child2.is_done());
    }

    #[test]
    fn after_func_stop_deregisters_and_drops_captured_arcs() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (ctx, cancel) = Ctx::background().with_cancel();
        let token = Arc::new(());
        let ran = Arc::new(AtomicUsize::new(0));

        let t1 = Arc::clone(&token);
        let r1 = Arc::clone(&ran);
        let stop1 = ctx.after_func(move || {
            let _keep = t1;
            r1.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(Arc::strong_count(&token), 2);

        // Deregistering before cancel returns true and drops captured state immediately.
        assert!(stop1.stop());
        assert_eq!(Arc::strong_count(&token), 1);

        // A second callback that is NOT stopped still runs on cancel.
        let r2 = Arc::clone(&ran);
        let stop2 = ctx.after_func(move || {
            r2.fetch_add(1, Ordering::SeqCst);
        });
        cancel.cancel();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert!(!stop2.stop());

        // Background and already-cancelled contexts return no-op handles.
        let bg_stop = Ctx::background().after_func(|| {});
        assert!(!bg_stop.stop());

        let r3 = Arc::clone(&ran);
        let done_stop = ctx.after_func(move || {
            r3.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(ran.load(Ordering::SeqCst), 2);
        assert!(!done_stop.stop());
    }
}
