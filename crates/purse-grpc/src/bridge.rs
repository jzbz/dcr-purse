// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Async-to-blocking bridge confining the `tokio` runtime to `purse-grpc`
//! (ADR-0004 & ADR-0008).
//!
//! Every unary and streaming wallet handler executes on OS threads behind this
//! bridge using `purse-ctx::Ctx`. Dropping a handler future or client stream
//! immediately cancels the associated [`Ctx`] via [`CancelOnDrop`].

use std::pin::Pin;
use std::task::{Context, Poll};
use std::thread;

use futures_core::Stream;
use purse_ctx::{Cancel, Ctx};
use tokio::sync::mpsc;
use tonic::Status;

/// Default bounded capacity for synchronous-to-async streaming bridges
/// (holding back-pressure within ADR-0008's per-stream write quota).
pub const STREAM_BRIDGE_CAPACITY: usize = 8;

/// RAII guard that cancels a per-RPC [`Ctx`] whenever dropped (on client
/// cancellation, deadline expiry, connection drop, or normal return).
pub struct CancelOnDrop {
    cancel: Option<Cancel>,
}

impl CancelOnDrop {
    /// Creates a child [`Ctx`] under `parent` paired with a [`CancelOnDrop`]
    /// guard.
    #[must_use]
    pub fn child_of(parent: &Ctx) -> (Ctx, Self) {
        let (ctx, cancel) = parent.with_cancel();
        (
            ctx,
            Self {
                cancel: Some(cancel),
            },
        )
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

/// Runs a blocking wallet operation `f(ctx)` on the runtime's blocking thread
/// pool, cancelling `ctx` immediately if the returned future is dropped.
///
/// # Errors
///
/// Propagates `f`'s [`Status`], or returns `Internal` if the blocking task
/// unexpectedly aborted.
pub async fn run_blocking<T, F>(parent_ctx: &Ctx, f: F) -> Result<T, Status>
where
    T: Send + 'static,
    F: FnOnce(Ctx) -> Result<T, Status> + Send + 'static,
{
    let (rpc_ctx, _guard) = CancelOnDrop::child_of(parent_ctx);
    tokio::task::spawn_blocking(move || f(rpc_ctx))
        .await
        .map_err(|err| Status::internal(format!("blocking handler join failed: {err}")))?
}

/// Channel item carrying an optional RAII guard (such as a notification byte
/// budget token) that stays alive until [`GuardedStream`] yields the item.
pub type GuardedStreamItem<T> = Result<(T, Option<Box<dyn Send + 'static>>), Status>;

/// Sender handle passed to an OS-threaded streaming producer.
///
/// Sending blocks when the bounded channel is full, propagating HTTP/2
/// back-pressure to synchronous producers (used for `RpcSync`, `SpvSync`, and
/// streaming queries; ADR-0008 / ADR-0015 Decision item 7).
pub struct StreamSender<T> {
    tx: mpsc::Sender<GuardedStreamItem<T>>,
}

impl<T> StreamSender<T> {
    /// Wraps a tokio bounded `mpsc::Sender` for synchronous OS-thread sending.
    #[must_use]
    pub fn new(tx: mpsc::Sender<GuardedStreamItem<T>>) -> Self {
        Self { tx }
    }

    /// Sends one item or terminal error, blocking until buffer capacity is
    /// available or the receiver has been dropped.
    ///
    /// Returns `false` if the client stream has closed.
    pub fn send(&self, item: Result<T, Status>) -> bool {
        self.tx.blocking_send(item.map(|v| (v, None))).is_ok()
    }

    /// Sends one item paired with an RAII guard that is held in the channel
    /// until [`GuardedStream::poll_next`] delivers the item to the transport.
    ///
    /// Returns `false` if the client stream has closed.
    pub fn send_guarded(&self, item: T, guard: impl Send + 'static) -> bool {
        self.tx
            .blocking_send(Ok((item, Some(Box::new(guard)))))
            .is_ok()
    }
}

/// Async stream returned by tonic server-streaming and bidirectional RPCs.
///
/// Holds a [`CancelOnDrop`] guard so that dropping the stream (client cancel
/// or disconnect) immediately cancels the producer's [`Ctx`].
pub struct GuardedStream<T> {
    rx: mpsc::Receiver<GuardedStreamItem<T>>,
    _guard: CancelOnDrop,
}

impl<T> GuardedStream<T> {
    /// Wraps an `mpsc::Receiver` and [`CancelOnDrop`] guard into a [`GuardedStream`].
    #[must_use]
    pub fn new(rx: mpsc::Receiver<GuardedStreamItem<T>>, guard: CancelOnDrop) -> Self {
        Self { rx, _guard: guard }
    }
}

impl<T> Stream for GuardedStream<T> {
    type Item = Result<T, Status>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok((val, _item_guard)))) => Poll::Ready(Some(Ok(val))),
            Poll::Ready(Some(Err(st))) => Poll::Ready(Some(Err(st))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Spawns a dedicated OS thread producing a [`GuardedStream`] with bounded
/// back-pressure (`STREAM_BRIDGE_CAPACITY`) and drop-triggered [`Ctx`]
/// cancellation.
///
/// # Errors
///
/// Returns `ResourceExhausted` if the OS refuses thread creation.
pub fn spawn_stream_thread<T, F>(
    thread_name: &str,
    parent_ctx: &Ctx,
    capacity: usize,
    producer: F,
) -> Result<GuardedStream<T>, Status>
where
    T: Send + 'static,
    F: FnOnce(Ctx, StreamSender<T>) + Send + 'static,
{
    let (rpc_ctx, guard) = CancelOnDrop::child_of(parent_ctx);
    let (tx, rx) = mpsc::channel(capacity.max(1));
    let sender = StreamSender { tx };
    thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || producer(rpc_ctx, sender))
        .map_err(|err| Status::resource_exhausted(format!("spawn stream thread: {err}")))?;
    Ok(GuardedStream { rx, _guard: guard })
}

/// Spawns a blocking task on the runtime's warm blocking thread pool producing
/// a [`GuardedStream`] with bounded back-pressure and drop-triggered [`Ctx`]
/// cancellation, avoiding per-RPC OS thread creation overhead on short-lived
/// query streams (`GetTransactions`, `GetTickets`, `UnspentOutputs`, etc.).
#[must_use]
pub fn spawn_stream_blocking<T, F>(
    parent_ctx: &Ctx,
    capacity: usize,
    producer: F,
) -> GuardedStream<T>
where
    T: Send + 'static,
    F: FnOnce(Ctx, StreamSender<T>) + Send + 'static,
{
    let (rpc_ctx, guard) = CancelOnDrop::child_of(parent_ctx);
    let (tx, rx) = mpsc::channel(capacity.max(1));
    let sender = StreamSender { tx };
    tokio::task::spawn_blocking(move || producer(rpc_ctx, sender));
    GuardedStream { rx, _guard: guard }
}

/// Creates a [`GuardedStream`] from an already-constructed `mpsc::Receiver` and
/// [`CancelOnDrop`] guard (useful for bidirectional streams).
#[must_use]
pub fn guarded_stream_from_parts<T>(
    rx: mpsc::Receiver<GuardedStreamItem<T>>,
    guard: CancelOnDrop,
) -> GuardedStream<T> {
    GuardedStream { rx, _guard: guard }
}
