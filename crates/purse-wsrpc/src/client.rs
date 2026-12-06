// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Synchronous OS-thread JSON-RPC 2.0 WebSocket client (`jrick/wsrpc/v2`
//! semantics, Spec 15 §3.3, §5.10, OQ1, OQ2, OQ5, OQ6, OQ7).

use std::collections::HashMap;
use std::io;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, never, select, tick, unbounded};
use purse_ctx::{CANCELED, Ctx};
use purse_errors::AnyError;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use crate::frame::{
    CLOSE_NORMAL, PONG_WRITE_WAIT, SocketCloser, TransportReader, TransportWriter,
    WRITE_FRAGMENT_SIZE, WRITE_WAIT, WsEvent, append_small_text_frame, format_close_error,
    handshake, read_ws_event, write_close_frame, write_ping_frame, write_pong_frame,
    write_text_message,
};
use crate::jsonrpc::{ERR_UNKNOWN_RESPONSE_ID, IncomingFrame, decode_incoming, encode_request};
use crate::tls::{TlsOptions, build_client_config};
use crate::url::WsUrl;

/// Default keep-alive ping interval (60 s, matching `wsrpc/v2`).
pub const DEFAULT_PING_PERIOD: Duration = Duration::from_secs(60);

/// Default pong read deadline (`10 * 60s / 9 ≈ 66.666 s`, matching `wsrpc/v2`).
pub const DEFAULT_PONG_WAIT: Duration = Duration::from_nanos(66_666_666_666);

/// Pluggable TCP dialer callback (mirrors Go's `wsrpc.DialFunc`).
pub type DialFn = Arc<dyn Fn(&Ctx, &str) -> io::Result<TcpStream> + Send + Sync>;

/// Server notification sink (mirrors `wsrpc.Notifier` + optional `io.Closer`).
///
/// [`Notifier::notify`] is never called concurrently: notifications are
/// delivered strictly in arrival order on a dedicated worker thread while the
/// reader thread continues receiving responses, so handlers may make
/// re-entrant RPC calls on the same [`Client`]. Returning `Err` closes the
/// client with that error as the final error.
pub trait Notifier: Send + Sync + 'static {
    /// Handles one incoming server notification.
    fn notify(&self, method: &str, params: Option<Box<RawValue>>) -> Result<(), AnyError>;

    /// Invoked once when the client transitions to its final error state
    /// (mirrors `wsrpc` calling `io.Closer.Close()` on the notifier).
    fn close(&self) {}
}

/// Configuration for [`dial`].
#[derive(Clone)]
pub struct DialOptions {
    /// Optional HTTP Basic credentials (`Authorization: Basic ...`).
    pub basic_auth: Option<(String, String)>,
    /// TLS configuration for `wss://` endpoints (required for `wss://`, OQ7 (a)).
    pub tls: Option<TlsOptions>,
    /// Optional custom TCP dial function (e.g. SOCKS5 proxy in Phases 8/10).
    pub dial: Option<DialFn>,
    /// Optional server notification sink.
    pub notifier: Option<Arc<dyn Notifier>>,
    /// Keep-alive ping interval; `None` or `Duration::ZERO` disables pings and
    /// pong deadlines (matching `wsrpc.WithPingPeriod(0)`).
    pub ping_period: Option<Duration>,
    /// Pong read deadline; `None` disables read deadlines while still sending
    /// periodic pings (matching `wsrpc.WithoutPongDeadline()`, Q50).
    pub pong_wait: Option<Duration>,
}

impl Default for DialOptions {
    fn default() -> Self {
        Self {
            basic_auth: None,
            tls: None,
            dial: None,
            notifier: None,
            ping_period: Some(DEFAULT_PING_PERIOD),
            pong_wait: Some(DEFAULT_PONG_WAIT),
        }
    }
}

impl DialOptions {
    /// Sets HTTP Basic authentication credentials (`wsrpc.WithBasicAuth`).
    #[must_use]
    pub fn with_basic_auth(mut self, user: impl Into<String>, pass: impl Into<String>) -> Self {
        self.basic_auth = Some((user.into(), pass.into()));
        self
    }

    /// Configures TLS for `wss://` (`wsrpc.WithTLSConfig`).
    #[must_use]
    pub fn with_tls(mut self, tls: TlsOptions) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Sets a custom TCP dial function (`wsrpc.WithDial`).
    #[must_use]
    pub fn with_dial(mut self, dial: DialFn) -> Self {
        self.dial = Some(dial);
        self
    }

    /// Installs a server notification sink (`wsrpc.WithNotifier`).
    #[must_use]
    pub fn with_notifier(mut self, notifier: Arc<dyn Notifier>) -> Self {
        self.notifier = Some(notifier);
        self
    }

    /// Sets the ping period and proportional pong deadline (`10 * d / 9`),
    /// disabling both when `d.is_zero()` (`wsrpc.WithPingPeriod`).
    #[must_use]
    pub fn with_ping_period(mut self, period: Duration) -> Self {
        if period.is_zero() {
            self.ping_period = None;
            self.pong_wait = None;
        } else {
            self.ping_period = Some(period);
            let pw_nanos = period.as_nanos().saturating_mul(10) / 9;
            let pw = Duration::from_nanos(u64::try_from(pw_nanos).unwrap_or(u64::MAX));
            self.pong_wait = Some(pw);
        }
        self
    }

    /// Disables the pong read deadline while keeping periodic pings enabled
    /// (`wsrpc.WithoutPongDeadline()`, used by dcrwallet's RPC syncer).
    #[must_use]
    pub fn without_pong_deadline(mut self) -> Self {
        self.pong_wait = None;
        self
    }
}

type CallOutcome = Result<Option<Box<RawValue>>, AnyError>;

enum ControlCmd {
    Pong(Vec<u8>),
    CloseCode(u16),
}

struct WriteReq {
    payload: Vec<u8>,
}

struct ClientInner {
    url: String,
    next_id: AtomicU32,
    calls: Mutex<Option<HashMap<u32, Sender<CallOutcome>>>>,
    err_state: Mutex<ErrState>,
    done_rx: Receiver<()>,
    closed_flag: Arc<AtomicBool>,
    notifier: Option<Arc<dyn Notifier>>,
    closer: SocketCloser,
    req_tx: Sender<WriteReq>,
    ctrl_tx: Sender<ControlCmd>,
}

struct ErrState {
    err: Option<AnyError>,
    done_tx: Option<Sender<()>>,
}

impl ClientInner {
    fn lock_calls(&self) -> std::sync::MutexGuard<'_, Option<HashMap<u32, Sender<CallOutcome>>>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_err(&self) -> std::sync::MutexGuard<'_, ErrState> {
        self.err_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn is_done(&self) -> bool {
        self.closed_flag.load(Ordering::Acquire)
    }

    fn current_err(&self) -> Option<AnyError> {
        self.lock_err().err.clone()
    }

    /// Allocates the next non-zero request ID (wrapping `u32::MAX -> 1`, Spec 15 §4.1.4).
    fn allocate_id(&self) -> u32 {
        loop {
            let prev = self.next_id.fetch_add(1, Ordering::Relaxed);
            let id = prev.wrapping_add(1);
            if id != 0 {
                return id;
            }
        }
    }

    /// First-caller-wins final error transition (Spec 15 §5.10.5):
    /// records `err`, closes `done_rx`, calls `notifier.close()`, fails all
    /// pending calls with `err`, clears `calls` to `None`, and shuts down the
    /// underlying socket.
    fn set_err(&self, err: AnyError) {
        let won = {
            let mut st = self.lock_err();
            if st.err.is_some() {
                false
            } else {
                st.err = Some(err.clone());
                self.closed_flag.store(true, Ordering::Release);
                drop(st.done_tx.take());
                true
            }
        };
        if !won {
            return;
        }
        if let Some(n) = &self.notifier {
            n.close();
        }
        let pending = {
            let mut map = self.lock_calls();
            map.take()
        };
        if let Some(map) = pending {
            for (_, tx) in map {
                let _ = tx.send(Err(err.clone()));
            }
        }
        self.closer.shutdown();
    }
}

/// Handle to an in-flight pipelined JSON-RPC request returned by
/// [`Client::send_async`].
///
/// Allows callers such as `dcrd.RPC.Blocks` and `dcrd.RPC.CFiltersV2` to
/// pipeline up to 2,000 concurrent requests on the single websocket connection
/// without spawning one thread per request (Spec 15 §12.3 hazard 2).
pub struct PendingCall {
    id: u32,
    rx: Receiver<CallOutcome>,
    inner: Arc<ClientInner>,
}

impl PendingCall {
    /// Returns the JSON-RPC request ID assigned to this call.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Blocks until the response arrives, `ctx` is cancelled, or the client
    /// fails. Matches Spec 15 §5.10.2 step 6: if `ctx` is cancelled at return
    /// time, the context error wins.
    pub fn wait_raw(self, ctx: &Ctx) -> Result<Option<Box<RawValue>>, AnyError> {
        let outcome = if let Some(ctx_rx) = ctx.done_rx() {
            select! {
                recv(self.rx) -> res => match res {
                    Ok(v) => v,
                    Err(_) => Err(self.inner.current_err().unwrap_or_else(|| AnyError::new("wsrpc: client closed"))),
                },
                recv(ctx_rx) -> _ => {
                    return Err(ctx.err().unwrap_or_else(|| CANCELED.clone()));
                }
            }
        } else {
            match self.rx.recv() {
                Ok(v) => v,
                Err(_) => Err(self
                    .inner
                    .current_err()
                    .unwrap_or_else(|| AnyError::new("wsrpc: client closed"))),
            }
        };

        // Spec 15 §5.10.2 step 6 (Q18): if ctx is done when returning, return ctx.err().
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        outcome
    }

    /// Waits for the response and deserializes the JSON `result` into `T`.
    /// An absent `result` key yields `EOF` (Spec 15 §4.1.5, §8.1).
    pub fn wait<T: DeserializeOwned>(self, ctx: &Ctx) -> Result<T, AnyError> {
        let raw = self.wait_raw(ctx)?;
        decode_result(raw)
    }

    /// Waits for the response, discarding any `result` payload (Spec 15 §4.1.5:
    /// a nil target ignores `result` entirely).
    pub fn wait_void(self, ctx: &Ctx) -> Result<(), AnyError> {
        let _ = self.wait_raw(ctx)?;
        Ok(())
    }
}

/// Decodes a JSON-RPC `result` raw value into `T`, returning `"EOF"` when the
/// `result` key was absent (Spec 15 §4.1.5, §8.1).
pub fn decode_result<T: DeserializeOwned>(raw: Option<Box<RawValue>>) -> Result<T, AnyError> {
    let Some(raw) = raw else {
        return Err(AnyError::new("EOF"));
    };
    serde_json::from_str(raw.get()).map_err(|err| AnyError::new(err.to_string()))
}

struct WorkerThreads {
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    notifier: Option<JoinHandle<()>>,
}

/// Active JSON-RPC 2.0 WebSocket client (`*wsrpc.Client`).
pub struct Client {
    inner: Arc<ClientInner>,
    threads: Mutex<WorkerThreads>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("url", &self.inner.url)
            .field("done", &self.inner.is_done())
            .finish()
    }
}

/// Dials a WebSocket JSON-RPC 2.0 endpoint (`ws://` or `wss://`), performs the
/// optional TLS handshake and HTTP/1.1 Upgrade handshake, and starts the
/// reader, writer, and optional notification worker threads.
pub fn dial(ctx: &Ctx, raw_url: &str, opts: DialOptions) -> Result<Arc<Client>, AnyError> {
    if let Some(err) = ctx.err() {
        return Err(err);
    }

    let parsed = WsUrl::parse(raw_url)?;
    let tls_config = if parsed.is_tls {
        let tls_opts = opts.tls.as_ref().ok_or_else(|| {
            AnyError::from(purse_errors::e!(
                purse_errors::Kind::Invalid,
                "wss connection requires an explicit CA certificate (OQ7 (a))"
            ))
        })?;
        Some(build_client_config(tls_opts)?)
    } else {
        None
    };

    let tcp = if let Some(dial_fn) = &opts.dial {
        dial_fn(ctx, &parsed.dial_addr).map_err(|err| AnyError::new(err.to_string()))?
    } else {
        TcpStream::connect(&parsed.dial_addr).map_err(|err| AnyError::new(err.to_string()))?
    };

    if let Some(err) = ctx.err() {
        let _ = tcp.shutdown(std::net::Shutdown::Both);
        return Err(err);
    }

    let basic_auth = opts
        .basic_auth
        .as_ref()
        .map(|(u, p)| (u.as_str(), p.as_str()));
    let (reader, writer, closer) = handshake(tcp, &parsed, tls_config, basic_auth)?;

    let (done_tx, done_rx) = bounded::<()>(0);
    // Unbuffered request channel matches Go's unbuffered `send` channel (Spec 15 §5.10.2).
    let (req_tx, req_rx) = bounded::<WriteReq>(0);
    let (ctrl_tx, ctrl_rx) = unbounded::<ControlCmd>();

    let inner = Arc::new(ClientInner {
        url: raw_url.to_owned(),
        next_id: AtomicU32::new(0),
        calls: Mutex::new(Some(HashMap::new())),
        err_state: Mutex::new(ErrState {
            err: None,
            done_tx: Some(done_tx),
        }),
        done_rx,
        closed_flag: Arc::new(AtomicBool::new(false)),
        notifier: opts.notifier.clone(),
        closer,
        req_tx,
        ctrl_tx,
    });

    // Optional notification worker thread (unbounded FIFO, strict arrival order,
    // deterministic drop on failure per OQ6 (a) / Q35).
    let (notif_tx, notifier_handle) = if let Some(notifier) = opts.notifier {
        let (tx, rx) = unbounded::<(String, Option<Box<RawValue>>)>();
        let inner_n = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("wsrpc-notifier".to_owned())
            .spawn(move || {
                while let Ok((method, params)) = rx.recv() {
                    if inner_n.is_done() {
                        break;
                    }
                    if let Err(err) = notifier.notify(&method, params) {
                        inner_n.set_err(err);
                        break;
                    }
                }
            })
            .map_err(|err| AnyError::new(format!("spawn notifier thread: {err}")))?;
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    let ping_period = opts.ping_period.filter(|d| !d.is_zero());
    let pong_wait = if ping_period.is_some() {
        opts.pong_wait.filter(|d| !d.is_zero())
    } else {
        None
    };

    // Writer thread.
    let inner_w = Arc::clone(&inner);
    let writer_handle = thread::Builder::new()
        .name("wsrpc-writer".to_owned())
        .spawn(move || {
            writer_loop(writer, inner_w, req_rx, ctrl_rx, ping_period);
        })
        .map_err(|err| AnyError::new(format!("spawn writer thread: {err}")))?;

    // Reader thread.
    let mut reader = reader;
    reader.set_closed_flag(Arc::clone(&inner.closed_flag));
    let inner_r = Arc::clone(&inner);
    let reader_handle = thread::Builder::new()
        .name("wsrpc-reader".to_owned())
        .spawn(move || {
            reader_loop(reader, inner_r, notif_tx, ping_period, pong_wait);
        })
        .map_err(|err| AnyError::new(format!("spawn reader thread: {err}")))?;

    Ok(Arc::new(Client {
        inner,
        threads: Mutex::new(WorkerThreads {
            reader: Some(reader_handle),
            writer: Some(writer_handle),
            notifier: notifier_handle,
        }),
    }))
}

fn writer_loop(
    mut writer: TransportWriter,
    inner: Arc<ClientInner>,
    req_rx: Receiver<WriteReq>,
    ctrl_rx: Receiver<ControlCmd>,
    ping_period: Option<Duration>,
) {
    let ping_rx = ping_period.map_or_else(never, tick);
    let done_rx = inner.done_rx.clone();

    let handle_ctrl = |cmd: ControlCmd, w: &mut TransportWriter| -> io::Result<bool> {
        match cmd {
            ControlCmd::Pong(data) => {
                // Spec 15 §4.1.3: pong write errors are ignored if closing/failed.
                let _ = write_pong_frame(w, &data, PONG_WRITE_WAIT);
                Ok(false)
            }
            ControlCmd::CloseCode(code) => {
                let _ = write_close_frame(w, code, WRITE_WAIT);
                Ok(true)
            }
        }
    };

    loop {
        // Priority 1: control frames (pongs and close).
        while let Ok(cmd) = ctrl_rx.try_recv() {
            match handle_ctrl(cmd, &mut writer) {
                Ok(true) => {
                    inner.closer.shutdown();
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    inner.set_err(AnyError::new(err.to_string()));
                    return;
                }
            }
        }
        // Priority 2: pending ping tick (Spec 15 §4.1.3 / §5.10.3).
        if ping_rx.try_recv().is_ok() {
            if let Err(err) = write_ping_frame(&mut writer, WRITE_WAIT) {
                inner.set_err(AnyError::new(err.to_string()));
                return;
            }
            continue;
        }
        if inner.is_done() {
            inner.closer.shutdown();
            return;
        }

        select! {
            recv(done_rx) -> _ => {
                // Drain any final close frame enqueued right before shutdown.
                while let Ok(cmd) = ctrl_rx.try_recv() {
                    let _ = handle_ctrl(cmd, &mut writer);
                }
                inner.closer.shutdown();
                return;
            }
            recv(ctrl_rx) -> msg => match msg {
                Ok(cmd) => match handle_ctrl(cmd, &mut writer) {
                    Ok(true) => {
                        inner.closer.shutdown();
                        return;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        inner.set_err(AnyError::new(err.to_string()));
                        return;
                    }
                },
                Err(_) => {
                    inner.closer.shutdown();
                    return;
                }
            },
            recv(ping_rx) -> _ => {
                if let Err(err) = write_ping_frame(&mut writer, WRITE_WAIT) {
                    inner.set_err(AnyError::new(err.to_string()));
                    return;
                }
            }
            recv(req_rx) -> msg => match msg {
                Ok(req) => {
                    let res = if req.payload.len() <= WRITE_FRAGMENT_SIZE {
                        let mut batch = Vec::with_capacity(64 * 1024);
                        let mut r = append_small_text_frame(&mut writer, &req.payload, &mut batch);
                        let mut oversized: Option<WriteReq> = None;
                        while r.is_ok() && batch.len() < 48 * 1024 && ctrl_rx.is_empty() {
                            match req_rx.try_recv() {
                                Ok(next) if next.payload.len() <= WRITE_FRAGMENT_SIZE => {
                                    r = append_small_text_frame(
                                        &mut writer,
                                        &next.payload,
                                        &mut batch,
                                    );
                                }
                                Ok(next) => {
                                    oversized = Some(next);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        if r.is_ok() {
                            r = writer.write_all_timeout(&batch, WRITE_WAIT);
                        }
                        if r.is_ok()
                            && let Some(big) = oversized
                        {
                            r = write_text_message(&mut writer, &big.payload, |w| {
                                while let Ok(cmd) = ctrl_rx.try_recv() {
                                    if handle_ctrl(cmd, w)? {
                                        return Ok(true);
                                    }
                                }
                                Ok(false)
                            });
                        }
                        r
                    } else {
                        write_text_message(&mut writer, &req.payload, |w| {
                            while let Ok(cmd) = ctrl_rx.try_recv() {
                                if handle_ctrl(cmd, w)? {
                                    return Ok(true);
                                }
                            }
                            Ok(false)
                        })
                    };
                    if let Err(err) = res {
                        inner.set_err(AnyError::new(err.to_string()));
                        return;
                    }
                }
                Err(_) => {
                    inner.closer.shutdown();
                    return;
                }
            }
        }
    }
}

fn reader_loop(
    mut reader: TransportReader,
    inner: Arc<ClientInner>,
    notif_tx: Option<Sender<(String, Option<Box<RawValue>>)>>,
    ping_period: Option<Duration>,
    pong_wait: Option<Duration>,
) {
    // Spec 15 §3.3 / Q50: when pong_wait is active, initial read deadline is
    // pingPeriod + pongWait, refreshed to pongWait on every Pong.
    if let (Some(pp), Some(pw)) = (ping_period, pong_wait) {
        let _ = reader.set_read_timeout(Some(pp.saturating_add(pw)));
    }

    let mut pending_msg: Option<Vec<u8>> = None;
    loop {
        match read_ws_event(&mut reader, &mut pending_msg) {
            Ok(WsEvent::Ping(data)) => {
                let _ = inner.ctrl_tx.send(ControlCmd::Pong(data));
            }
            Ok(WsEvent::Pong) => {
                if let Some(pw) = pong_wait {
                    let _ = reader.set_read_timeout(Some(pw));
                }
            }
            Ok(WsEvent::Close { code, reason }) => {
                let _ = inner.ctrl_tx.send(ControlCmd::CloseCode(code));
                inner.set_err(AnyError::new(format_close_error(code, &reason)));
                break;
            }
            Ok(WsEvent::Message(bytes)) => match decode_incoming(&bytes) {
                Ok(IncomingFrame::Notification { method, params }) => {
                    if let Some(tx) = &notif_tx
                        && !inner.is_done()
                    {
                        let _ = tx.send((method, params));
                    }
                }
                Ok(IncomingFrame::Response { id, result, error }) => {
                    let sender = {
                        let mut guard = inner.lock_calls();
                        guard.as_mut().and_then(|map| map.remove(&id))
                    };
                    let Some(tx) = sender else {
                        // Spec 15 §4.1.5 & Q36: unknown response ID (including id == 0)
                        // is connection-fatal.
                        inner.set_err(AnyError::new(ERR_UNKNOWN_RESPONSE_ID));
                        break;
                    };
                    let outcome = match error {
                        Some(rpc_err) => Err(rpc_err.into_any()),
                        None => Ok(result),
                    };
                    let _ = tx.send(outcome);
                }
                Err(err) => {
                    inner.set_err(err);
                    break;
                }
            },
            Err(err) => {
                inner.set_err(err);
                break;
            }
        }
    }
    drop(notif_tx);
}

impl Client {
    /// Returns the dialed WebSocket URL (`(*wsrpc.Client).String`).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.inner.url
    }

    /// Returns a channel that closes as soon as the client transitions to its
    /// final error state (`(*wsrpc.Client).Done`).
    #[must_use]
    pub fn done_rx(&self) -> Receiver<()> {
        self.inner.done_rx.clone()
    }

    /// Returns the client's final error if it has failed, or `None` while live.
    #[must_use]
    pub fn err(&self) -> Option<AnyError> {
        self.inner.current_err()
    }

    /// Blocks until the client fails and returns its final error
    /// (`(*wsrpc.Client).Err`).
    #[must_use]
    pub fn wait_err(&self) -> AnyError {
        let _ = self.inner.done_rx.recv();
        self.inner
            .current_err()
            .unwrap_or_else(|| AnyError::new("wsrpc: client closed"))
    }

    /// Sends a JSON-RPC 2.0 request asynchronously, returning a [`PendingCall`]
    /// handle that resolves when the server responds.
    ///
    /// Matches Spec 15 §5.10.2:
    /// - Returns `ctx.err()` immediately if `ctx` is already cancelled (no ID
    ///   allocated).
    /// - Allocates a sequential non-zero `u32` ID, registers the call, and
    ///   hands the encoded frame to the writer while racing against `ctx` and
    ///   client failure.
    pub fn send_async(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<PendingCall, AnyError> {
        // Step 1: pre-send context check (no ID consumed).
        if let Some(err) = ctx.err() {
            return Err(err);
        }

        // Step 2: allocate non-zero ID and encode request.
        let id = self.inner.allocate_id();
        let payload = encode_request(method, params, id)?;

        // Step 3: register pending call under lock (reject if client already failed).
        let (tx, rx) = bounded::<CallOutcome>(1);
        {
            let mut guard = self.inner.lock_calls();
            let Some(map) = guard.as_mut() else {
                return Err(self
                    .inner
                    .current_err()
                    .unwrap_or_else(|| AnyError::new("wsrpc: client closed")));
            };
            map.insert(id, tx);
        }

        // Step 4: hand request to writer, racing against ctx cancellation and client failure.
        let req = WriteReq { payload };
        let done_rx = self.inner.done_rx.clone();
        let send_err = if let Some(ctx_rx) = ctx.done_rx() {
            select! {
                send(self.inner.req_tx, req) -> res => res.err().map(|_| {
                    self.inner.current_err().unwrap_or_else(|| AnyError::new("wsrpc: client closed"))
                }),
                recv(done_rx) -> _ => Some(
                    self.inner.current_err().unwrap_or_else(|| AnyError::new("wsrpc: client closed"))
                ),
                recv(ctx_rx) -> _ => Some(ctx.err().unwrap_or_else(|| CANCELED.clone())),
            }
        } else {
            select! {
                send(self.inner.req_tx, req) -> res => res.err().map(|_| {
                    self.inner.current_err().unwrap_or_else(|| AnyError::new("wsrpc: client closed"))
                }),
                recv(done_rx) -> _ => Some(
                    self.inner.current_err().unwrap_or_else(|| AnyError::new("wsrpc: client closed"))
                ),
            }
        };

        if let Some(err) = send_err {
            let mut guard = self.inner.lock_calls();
            if let Some(map) = guard.as_mut() {
                map.remove(&id);
            }
            return Err(err);
        }

        Ok(PendingCall {
            id,
            rx,
            inner: Arc::clone(&self.inner),
        })
    }

    /// Sends a JSON-RPC 2.0 request and returns the raw JSON `result` field
    /// (`None` if the server omitted `result`).
    pub fn call_raw(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<Option<Box<RawValue>>, AnyError> {
        self.send_async(ctx, method, params)?.wait_raw(ctx)
    }

    /// Sends a JSON-RPC 2.0 request and deserializes its `result` into `T`.
    pub fn call<T: DeserializeOwned>(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<T, AnyError> {
        self.send_async(ctx, method, params)?.wait(ctx)
    }

    /// Sends a JSON-RPC 2.0 request and ignores its `result` payload.
    pub fn call_void(
        &self,
        ctx: &Ctx,
        method: &str,
        params: &[Box<RawValue>],
    ) -> Result<(), AnyError> {
        self.send_async(ctx, method, params)?.wait_void(ctx)
    }

    /// Sends a Close frame (status 1000, empty reason) and closes the
    /// underlying socket (`(*wsrpc.Client).Close`). Safe to call repeatedly
    /// and concurrently.
    pub fn close(&self) {
        let _ = self.inner.ctrl_tx.send(ControlCmd::CloseCode(CLOSE_NORMAL));
        self.inner.set_err(AnyError::new("wsrpc: client closed"));
    }

    /// Closes the client and waits for the reader, writer, and notification
    /// worker threads to exit (OQ6 (a) — prevents Q16 deadlocks and ensures
    /// any in-flight notification handler finishes cleanly per Q17).
    pub fn close_and_wait(&self) {
        self.close();
        let (r, w, n) = {
            let mut guard = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
            (
                guard.reader.take(),
                guard.writer.take(),
                guard.notifier.take(),
            )
        };
        let me = thread::current().id();
        for handle in [r, w, n].into_iter().flatten() {
            if handle.thread().id() != me {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close_and_wait();
    }
}
