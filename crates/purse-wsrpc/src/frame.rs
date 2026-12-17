// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust RFC 6455 WebSocket client transport (HTTP/1.1 Upgrade handshake,
//! masked/fragmented frame writer, reassembling frame reader, and full-duplex
//! plain TCP / `rustls` split streams).

use std::io::{self, Cursor, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use purse_errors::{AnyError, e};
use rustls::ClientConnection;
use sha1::{Digest, Sha1};

use crate::base64;
use crate::url::WsUrl;

/// RFC 6455 section 1.3 handshake GUID.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Spec 15 §4.1.3 / §6: outgoing text messages fragment at 4096 bytes.
pub(crate) const WRITE_FRAGMENT_SIZE: usize = 4096;

/// Spec 15 §6: write deadline for requests, pings, and close frames (10 s).
pub(crate) const WRITE_WAIT: Duration = Duration::from_secs(10);

/// Spec 15 §6: write deadline for pong replies to server pings (1 s).
pub(crate) const PONG_WRITE_WAIT: Duration = Duration::from_secs(1);

/// OQ2 (a): `User-Agent` header sent in the opening HTTP/1.1 Upgrade request.
pub(crate) const USER_AGENT: &str = "dcr-purse/0.1.0";

/// RFC 6455 opcodes.
const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// Close frame status code 1000 (normal closure).
pub(crate) const CLOSE_NORMAL: u16 = 1000;

/// Exact gorilla/websocket text for a non-101 or invalid upgrade reply.
pub const ERR_BAD_HANDSHAKE: &str = "websocket: bad handshake";

/// Exact gorilla/websocket text for an abrupt EOF without a close frame.
pub const ERR_ABNORMAL_EOF: &str = "websocket: close 1006 (abnormal closure): unexpected EOF";

/// Formats a peer WebSocket close frame identically to gorilla/websocket's
/// `*CloseError.Error()` (Spec 15 §8.1).
#[must_use]
pub fn format_close_error(code: u16, reason: &str) -> String {
    let name = match code {
        1000 => Some("normal"),
        1001 => Some("going away"),
        1002 => Some("protocol error"),
        1003 => Some("unsupported data"),
        1005 => Some("no status"),
        1006 => Some("abnormal closure"),
        1007 => Some("invalid payload data"),
        1008 => Some("policy violation"),
        1009 => Some("message too big"),
        1010 => Some("mandatory extension missing"),
        1011 => Some("internal server error"),
        1015 => Some("TLS handshake error"),
        _ => None,
    };
    let mut s = format!("websocket: close {code}");
    if let Some(n) = name {
        s.push_str(" (");
        s.push_str(n);
        s.push(')');
    }
    if !reason.is_empty() {
        s.push_str(": ");
        s.push_str(reason);
    }
    s
}

/// Flat byte buffer with read cursor (`copy_from_slice` instead of byte-by-byte
/// `VecDeque::pop_front`) for buffered plain TCP and decrypted TLS reads.
pub(crate) struct ReadBuf {
    buf: Vec<u8>,
    pos: usize,
}

impl ReadBuf {
    fn new(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            pos: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn prepend(&mut self, prefix: &[u8]) {
        if prefix.is_empty() {
            return;
        }
        let rem = &self.buf[self.pos..];
        let mut combined = Vec::with_capacity(prefix.len().saturating_add(rem.len()));
        combined.extend_from_slice(prefix);
        combined.extend_from_slice(rem);
        self.buf = combined;
        self.pos = 0;
    }

    fn extend(&mut self, data: &[u8]) {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 32 * 1024 {
            let rem = self.buf.len().saturating_sub(self.pos);
            self.buf.copy_within(self.pos.., 0);
            self.buf.truncate(rem);
            self.pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    fn take_into(&mut self, out: &mut [u8]) -> usize {
        let avail = self.buf.len().saturating_sub(self.pos);
        let take = out.len().min(avail);
        if take > 0 {
            let end = self.pos.saturating_add(take);
            out[..take].copy_from_slice(&self.buf[self.pos..end]);
            self.pos = end;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
        }
        take
    }
}

/// Cryptographic random mask pool: refills 4 KiB per `getrandom` call so
/// pipelined RFC 6455 frames still use fresh OS-random 4-byte masks with
/// 1,024× fewer syscalls.
struct MaskPool {
    buf: [u8; 4096],
    pos: usize,
}

impl MaskPool {
    fn new() -> Self {
        Self {
            buf: [0u8; 4096],
            pos: 4096,
        }
    }

    fn next_mask(&mut self) -> io::Result<[u8; 4]> {
        if self.pos.saturating_add(4) > self.buf.len() {
            getrandom::fill(&mut self.buf).map_err(|err| io::Error::other(err.to_string()))?;
            self.pos = 0;
        }
        let p = self.pos;
        let m = [
            self.buf[p],
            self.buf[p.saturating_add(1)],
            self.buf[p.saturating_add(2)],
            self.buf[p.saturating_add(3)],
        ];
        self.pos = p.saturating_add(4);
        Ok(m)
    }
}

/// Shared lock-ordered TLS state for full-duplex blocking reads and writes.
///
/// Lock order invariant: `write_tcp` is ALWAYS acquired before `conn`, and
/// `conn` is NEVER held across a blocking `read_tcp.read(...)`. That ensures
/// zero deadlocks, zero busy-waiting, and strictly serialized TLS record
/// sequence numbers on the wire.
pub(crate) struct TlsShared {
    conn: Mutex<ClientConnection>,
    write_state: Mutex<(TcpStream, Option<Duration>, Vec<u8>)>,
}

impl TlsShared {
    fn lock_conn(&self) -> std::sync::MutexGuard<'_, ClientConnection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_write_state(
        &self,
    ) -> std::sync::MutexGuard<'_, (TcpStream, Option<Duration>, Vec<u8>)> {
        self.write_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Encrypts `plain` (if non-empty) and flushes all pending TLS output
    /// records to the socket under `write_state` -> `conn` lock order.
    fn write_plain(&self, plain: &[u8], timeout: Duration) -> io::Result<()> {
        let mut st = self.lock_write_state();
        let (tcp, last_timeout, cipher) = &mut *st;
        cipher.clear();
        {
            let mut conn = self.lock_conn();
            if !plain.is_empty() {
                conn.writer().write_all(plain)?;
            }
            while conn.wants_write() {
                conn.write_tls(cipher)?;
            }
        }
        if !cipher.is_empty() {
            if *last_timeout != Some(timeout) {
                tcp.set_write_timeout(Some(timeout))?;
                *last_timeout = Some(timeout);
            }
            tcp.write_all(cipher)?;
        }
        Ok(())
    }

    /// Flushes any TLS protocol records produced during `process_new_packets`
    /// (e.g., handshake replies or alerts) under `write_state` -> `conn` order.
    fn flush_tls_writes(&self, timeout: Duration) -> io::Result<()> {
        self.write_plain(&[], timeout)
    }
}

/// Reader half of a plain TCP or TLS stream, with buffered reads,
/// pre-buffered prefix preservation, and cross-platform close wakeups.
pub(crate) enum TransportReader {
    Plain {
        tcp: TcpStream,
        buf: ReadBuf,
        raw_buf: Vec<u8>,
        closed: Option<Arc<AtomicBool>>,
        read_deadline: Option<Instant>,
    },
    Tls {
        shared: Arc<TlsShared>,
        read_tcp: TcpStream,
        plain: ReadBuf,
        raw_buf: Vec<u8>,
        eof: bool,
        closed: Option<Arc<AtomicBool>>,
        read_deadline: Option<Instant>,
    },
}

#[cfg(windows)]
const WINDOWS_READ_POLL: Duration = Duration::from_millis(50);

impl TransportReader {
    /// Attaches the client's closed flag so blocking reads wake promptly on
    /// close even on platforms (Windows/Winsock2) where cross-thread
    /// `TcpStream::shutdown` may not interrupt an active `recv()`.
    pub(crate) fn set_closed_flag(&mut self, flag: Arc<AtomicBool>) {
        match self {
            Self::Plain { tcp, closed, .. } => {
                *closed = Some(flag);
                #[cfg(windows)]
                let _ = tcp.set_read_timeout(Some(WINDOWS_READ_POLL));
                #[cfg(not(windows))]
                let _ = tcp;
            }
            Self::Tls {
                read_tcp, closed, ..
            } => {
                *closed = Some(flag);
                #[cfg(windows)]
                let _ = read_tcp.set_read_timeout(Some(WINDOWS_READ_POLL));
                #[cfg(not(windows))]
                let _ = read_tcp;
            }
        }
    }

    pub(crate) fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let deadline = timeout.and_then(|d| Instant::now().checked_add(d));
        match self {
            Self::Plain {
                tcp, read_deadline, ..
            } => {
                *read_deadline = deadline;
                #[cfg(windows)]
                {
                    let slice = timeout.map_or(WINDOWS_READ_POLL, |d| d.min(WINDOWS_READ_POLL));
                    tcp.set_read_timeout(Some(slice))
                }
                #[cfg(not(windows))]
                {
                    tcp.set_read_timeout(timeout)
                }
            }
            Self::Tls {
                read_tcp,
                read_deadline,
                ..
            } => {
                *read_deadline = deadline;
                #[cfg(windows)]
                {
                    let slice = timeout.map_or(WINDOWS_READ_POLL, |d| d.min(WINDOWS_READ_POLL));
                    read_tcp.set_read_timeout(Some(slice))
                }
                #[cfg(not(windows))]
                {
                    read_tcp.set_read_timeout(timeout)
                }
            }
        }
    }

    fn read_exact_bytes(&mut self, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.read(buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    ERR_ABNORMAL_EOF,
                ));
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

fn handle_read_timeout(
    err: io::Error,
    closed: &Option<Arc<AtomicBool>>,
    read_deadline: Option<Instant>,
) -> Option<io::Error> {
    if closed
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        return Some(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            ERR_ABNORMAL_EOF,
        ));
    }
    if matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        #[cfg(windows)]
        {
            if read_deadline.is_some_and(|d| Instant::now() >= d) {
                return Some(err);
            }
            return None;
        }
        #[cfg(not(windows))]
        {
            let _ = read_deadline;
            return Some(err);
        }
    }
    Some(err)
}

impl Read for TransportReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        match self {
            Self::Plain {
                tcp,
                buf,
                raw_buf,
                closed,
                read_deadline,
            } => {
                if !buf.is_empty() {
                    return Ok(buf.take_into(out));
                }
                loop {
                    if closed
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Acquire))
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            ERR_ABNORMAL_EOF,
                        ));
                    }
                    let res = if out.len() >= raw_buf.len() {
                        tcp.read(out)
                    } else {
                        tcp.read(raw_buf).map(|n| {
                            let take = out.len().min(n);
                            out[..take].copy_from_slice(&raw_buf[..take]);
                            if take < n {
                                buf.extend(&raw_buf[take..n]);
                            }
                            take
                        })
                    };
                    match res {
                        Ok(n) => return Ok(n),
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            if let Some(fatal) = handle_read_timeout(err, closed, *read_deadline) {
                                return Err(fatal);
                            }
                        }
                    }
                }
            }
            Self::Tls {
                shared,
                read_tcp,
                plain,
                raw_buf,
                eof,
                closed,
                read_deadline,
            } => {
                if !plain.is_empty() {
                    return Ok(plain.take_into(out));
                }
                if *eof {
                    return Ok(0);
                }
                loop {
                    if closed
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Acquire))
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            ERR_ABNORMAL_EOF,
                        ));
                    }
                    // Blocking socket read happens OUTSIDE `shared.conn` lock.
                    let n = match read_tcp.read(raw_buf) {
                        Ok(0) => {
                            *eof = true;
                            return Ok(0);
                        }
                        Ok(n) => n,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => {
                            if let Some(fatal) = handle_read_timeout(err, closed, *read_deadline) {
                                return Err(fatal);
                            }
                            continue;
                        }
                    };

                    let mut tmp = [0u8; 16 * 1024];
                    let (tls_res, needs_write): (io::Result<()>, bool) = {
                        let mut conn = shared.lock_conn();
                        let mut cursor = Cursor::new(&raw_buf[..n]);
                        let mut res = Ok(());
                        while (cursor.position() as usize) < n {
                            match conn.read_tls(&mut cursor) {
                                Ok(0) => break,
                                Ok(_) => {
                                    if let Err(err) = conn.process_new_packets() {
                                        res = Err(io::Error::new(
                                            io::ErrorKind::InvalidData,
                                            err.to_string(),
                                        ));
                                        break;
                                    }
                                    loop {
                                        match conn.reader().read(&mut tmp) {
                                            Ok(0) => {
                                                *eof = true;
                                                break;
                                            }
                                            Ok(k) => plain.extend(&tmp[..k]),
                                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                                                break;
                                            }
                                            Err(err)
                                                if err.kind() == io::ErrorKind::UnexpectedEof =>
                                            {
                                                *eof = true;
                                                break;
                                            }
                                            Err(err) => {
                                                res = Err(err);
                                                break;
                                            }
                                        }
                                    }
                                    if res.is_err() {
                                        break;
                                    }
                                }
                                Err(err) => {
                                    res = Err(err);
                                    break;
                                }
                            }
                        }
                        (res, conn.wants_write())
                    };
                    if needs_write {
                        let _ = shared.flush_tls_writes(WRITE_WAIT);
                    }
                    tls_res?;

                    if !plain.is_empty() {
                        return Ok(plain.take_into(out));
                    }
                    if *eof {
                        return Ok(0);
                    }
                }
            }
        }
    }
}

/// Writer half of a plain TCP or TLS stream.
pub(crate) struct TransportWriter {
    inner: TransportWriterInner,
    masks: MaskPool,
}

enum TransportWriterInner {
    Plain {
        tcp: TcpStream,
        last_timeout: Option<Duration>,
    },
    Tls {
        shared: Arc<TlsShared>,
    },
}

impl TransportWriter {
    pub(crate) fn next_mask(&mut self) -> io::Result<[u8; 4]> {
        self.masks.next_mask()
    }

    pub(crate) fn write_all_timeout(&mut self, data: &[u8], timeout: Duration) -> io::Result<()> {
        match &mut self.inner {
            TransportWriterInner::Plain { tcp, last_timeout } => {
                if *last_timeout != Some(timeout) {
                    tcp.set_write_timeout(Some(timeout))?;
                    *last_timeout = Some(timeout);
                }
                tcp.write_all(data)
            }
            TransportWriterInner::Tls { shared } => shared.write_plain(data, timeout),
        }
    }
}

/// Shutdown handle cloned from the underlying `TcpStream`, callable from any
/// thread without acquiring read/write locks.
#[derive(Clone)]
pub(crate) struct SocketCloser {
    tcp: Arc<TcpStream>,
}

impl SocketCloser {
    pub(crate) fn shutdown(&self) {
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}

/// Performs optional TLS handshake and the RFC 6455 HTTP/1.1 Upgrade handshake,
/// returning split full-duplex reader, writer, and shutdown handles.
pub(crate) fn handshake(
    tcp: TcpStream,
    url: &WsUrl,
    tls_config: Option<Arc<rustls::ClientConfig>>,
    basic_auth: Option<(&str, &str)>,
) -> Result<(TransportReader, TransportWriter, SocketCloser), AnyError> {
    let _ = tcp.set_nodelay(true);
    let closer_tcp = tcp
        .try_clone()
        .map_err(|err| AnyError::from(e!(err.to_string())))?;
    let write_tcp = tcp
        .try_clone()
        .map_err(|err| AnyError::from(e!(err.to_string())))?;
    let closer = SocketCloser {
        tcp: Arc::new(closer_tcp),
    };

    let (mut reader, mut writer) = if let Some(cfg) = tls_config {
        let server_name = crate::tls::server_name_for_host(&url.host)?;
        let mut conn = ClientConnection::new(cfg, server_name)
            .map_err(|err| AnyError::from(e!(err.to_string())))?;
        // Complete the TLS handshake synchronously before splitting.
        let mut tls_tcp = tcp
            .try_clone()
            .map_err(|err| AnyError::from(e!(err.to_string())))?;
        while conn.is_handshaking() {
            conn.complete_io(&mut tls_tcp)
                .map_err(|err| AnyError::from(e!(err.to_string())))?;
        }
        let shared = Arc::new(TlsShared {
            conn: Mutex::new(conn),
            write_state: Mutex::new((write_tcp, None, Vec::with_capacity(64 * 1024))),
        });
        let reader = TransportReader::Tls {
            shared: Arc::clone(&shared),
            read_tcp: tcp,
            plain: ReadBuf::new(64 * 1024),
            raw_buf: vec![0u8; 64 * 1024],
            eof: false,
            closed: None,
            read_deadline: None,
        };
        let writer = TransportWriter {
            inner: TransportWriterInner::Tls { shared },
            masks: MaskPool::new(),
        };
        (reader, writer)
    } else {
        (
            TransportReader::Plain {
                tcp,
                buf: ReadBuf::new(64 * 1024),
                raw_buf: vec![0u8; 64 * 1024],
                closed: None,
                read_deadline: None,
            },
            TransportWriter {
                inner: TransportWriterInner::Plain {
                    tcp: write_tcp,
                    last_timeout: None,
                },
                masks: MaskPool::new(),
            },
        )
    };

    // Generate 16 random bytes for Sec-WebSocket-Key.
    let mut key_raw = [0u8; 16];
    getrandom::fill(&mut key_raw)
        .map_err(|err| AnyError::from(e!(format!("random key: {err}"))))?;
    let ws_key = base64::encode(&key_raw);

    // Build HTTP/1.1 Upgrade request (OQ2 (a): User-Agent: dcr-purse/0.1.0,
    // no permessage-deflate extension).
    let mut req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\n",
        url.path, url.host_header, USER_AGENT
    );
    if let Some((user, pass)) = basic_auth {
        let creds = format!("{user}:{pass}");
        req.push_str("Authorization: Basic ");
        req.push_str(&base64::encode(creds.as_bytes()));
        req.push_str("\r\n");
    }
    req.push_str("Connection: Upgrade\r\nSec-WebSocket-Key: ");
    req.push_str(&ws_key);
    req.push_str("\r\nSec-WebSocket-Version: 13\r\nUpgrade: websocket\r\n\r\n");

    writer
        .write_all_timeout(req.as_bytes(), WRITE_WAIT)
        .map_err(|err| AnyError::from(e!(err.to_string())))?;

    // Read HTTP response headers up to `\r\n\r\n`, preserving trailing bytes.
    let mut resp_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_crlfcrlf(&resp_buf) {
            break pos;
        }
        if resp_buf.len() > 64 * 1024 {
            return Err(AnyError::new(ERR_BAD_HANDSHAKE));
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|err| AnyError::from(e!(err.to_string())))?;
        if n == 0 {
            return Err(AnyError::new(ERR_BAD_HANDSHAKE));
        }
        resp_buf.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = &resp_buf[..header_end];
    let trailing = &resp_buf[header_end.saturating_add(4)..];
    verify_handshake_response(header_bytes, &ws_key)?;

    // Preserve any pipelined WebSocket bytes arriving in the same TCP read.
    if !trailing.is_empty() {
        match &mut reader {
            TransportReader::Plain { buf, .. } => buf.prepend(trailing),
            TransportReader::Tls { plain, .. } => plain.prepend(trailing),
        }
    }

    Ok((reader, writer, closer))
}

fn find_crlfcrlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Computes `base64(SHA-1(key || WS_GUID))` per RFC 6455 §1.3.
#[must_use]
pub(crate) fn compute_accept_key(ws_key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(ws_key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    base64::encode(&hasher.finalize())
}

fn verify_handshake_response(header_bytes: &[u8], ws_key: &str) -> Result<(), AnyError> {
    let text = std::str::from_utf8(header_bytes).map_err(|_| AnyError::new(ERR_BAD_HANDSHAKE))?;
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| AnyError::new(ERR_BAD_HANDSHAKE))?;
    let mut parts = status_line.split_whitespace();
    let http_ver = parts.next().unwrap_or("");
    let status_code = parts.next().unwrap_or("");
    if !http_ver.starts_with("HTTP/1.") || status_code != "101" {
        return Err(AnyError::new(ERR_BAD_HANDSHAKE));
    }

    let mut has_upgrade_ws = false;
    let mut has_conn_upgrade = false;
    let mut accept_value: Option<&str> = None;

    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("upgrade") {
                if header_contains_token(val, "websocket") {
                    has_upgrade_ws = true;
                }
            } else if name.eq_ignore_ascii_case("connection") {
                if header_contains_token(val, "upgrade") {
                    has_conn_upgrade = true;
                }
            } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept_value = Some(val);
            }
        }
    }

    if !has_upgrade_ws || !has_conn_upgrade {
        return Err(AnyError::new(ERR_BAD_HANDSHAKE));
    }
    let expected = compute_accept_key(ws_key);
    if accept_value != Some(expected.as_str()) {
        return Err(AnyError::new(ERR_BAD_HANDSHAKE));
    }
    Ok(())
}

fn header_contains_token(value: &str, token: &str) -> bool {
    value
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

/// Encodes one masked client RFC 6455 frame into `out`.
pub(crate) fn encode_client_frame(
    fin: bool,
    opcode: u8,
    payload: &[u8],
    mask: [u8; 4],
    out: &mut Vec<u8>,
) {
    let b0 = if fin { 0x80 | opcode } else { opcode };
    out.push(b0);

    let len = payload.len();
    if len <= 125 {
        out.push(0x80 | (len as u8));
    } else if len <= usize::from(u16::MAX) {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }

    out.extend_from_slice(&mask);
    let start = out.len();
    out.extend_from_slice(payload);
    for (i, byte) in out[start..].iter_mut().enumerate() {
        *byte ^= mask[i & 3];
    }
}

/// Writes one masked client control frame (Ping, Pong, or Close; payload ≤ 125 bytes).
pub(crate) fn write_control_frame(
    writer: &mut TransportWriter,
    opcode: u8,
    payload: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    let capped = &payload[..payload.len().min(125)];
    let mut buf = Vec::with_capacity(capped.len().saturating_add(14));
    let mask = writer.next_mask()?;
    encode_client_frame(true, opcode, capped, mask, &mut buf);
    writer.write_all_timeout(&buf, timeout)
}

/// Writes a masked client Close frame with status `code` and empty reason.
pub(crate) fn write_close_frame(
    writer: &mut TransportWriter,
    code: u16,
    timeout: Duration,
) -> io::Result<()> {
    write_control_frame(writer, OP_CLOSE, &code.to_be_bytes(), timeout)
}

/// Writes a masked client Ping frame with empty payload.
pub(crate) fn write_ping_frame(writer: &mut TransportWriter, timeout: Duration) -> io::Result<()> {
    write_control_frame(writer, OP_PING, &[], timeout)
}

/// Writes a masked client Pong frame echoing `payload`.
pub(crate) fn write_pong_frame(
    writer: &mut TransportWriter,
    payload: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    write_control_frame(writer, OP_PONG, payload, timeout)
}

/// Encodes a single-fragment (`<= WRITE_FRAGMENT_SIZE`) masked text message
/// directly into `out`, allowing `write_loop` to coalesce pipelined requests
/// into one socket write / TLS record.
pub(crate) fn append_small_text_frame(
    writer: &mut TransportWriter,
    payload: &[u8],
    out: &mut Vec<u8>,
) -> io::Result<()> {
    debug_assert!(payload.len() <= WRITE_FRAGMENT_SIZE);
    let mask = writer.next_mask()?;
    encode_client_frame(true, OP_TEXT, payload, mask, out);
    Ok(())
}

/// Writes a client text message fragmented at `WRITE_FRAGMENT_SIZE` (4096 B),
/// invoking `drain_control` between fragments so control frames (pongs/pings/
/// close) are never starved by a large request (Spec 15 §13.18).
pub(crate) fn write_text_message<F>(
    writer: &mut TransportWriter,
    payload: &[u8],
    mut drain_control: F,
) -> io::Result<()>
where
    F: FnMut(&mut TransportWriter) -> io::Result<bool>,
{
    let mut frame_buf = Vec::with_capacity(WRITE_FRAGMENT_SIZE.saturating_add(16));
    if payload.len() <= WRITE_FRAGMENT_SIZE {
        let mask = writer.next_mask()?;
        encode_client_frame(true, OP_TEXT, payload, mask, &mut frame_buf);
        return writer.write_all_timeout(&frame_buf, WRITE_WAIT);
    }

    let chunks: Vec<&[u8]> = payload.chunks(WRITE_FRAGMENT_SIZE).collect();
    let last_idx = chunks.len().saturating_sub(1);
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let fin = idx == last_idx;
        let opcode = if idx == 0 { OP_TEXT } else { OP_CONT };
        frame_buf.clear();
        let mask = writer.next_mask()?;
        encode_client_frame(fin, opcode, chunk, mask, &mut frame_buf);
        writer.write_all_timeout(&frame_buf, WRITE_WAIT)?;
        if !fin && drain_control(writer)? {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "websocket: close sent",
            ));
        }
    }
    Ok(())
}

/// Incoming reassembled WebSocket event from the server.
#[derive(Debug)]
pub(crate) enum WsEvent {
    Message(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close { code: u16, reason: String },
}

/// Reads the next complete RFC 6455 message or control event from the server,
/// reassembling fragmented data messages (Text or Binary, no read limit per
/// Spec 15 §4.1.3).
pub(crate) fn read_ws_event(
    reader: &mut TransportReader,
    pending_msg: &mut Option<Vec<u8>>,
) -> Result<WsEvent, AnyError> {
    loop {
        let mut hdr = [0u8; 2];
        reader
            .read_exact_bytes(&mut hdr)
            .map_err(|err| map_read_io_error(&err))?;

        let fin = (hdr[0] & 0x80) != 0;
        let rsv = hdr[0] & 0x70;
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = hdr[1] & 0x7f;

        if rsv != 0 {
            return Err(AnyError::new(
                "websocket: protocol error (non-zero RSV bits)",
            ));
        }
        if masked {
            return Err(AnyError::new(
                "websocket: protocol error (masked server frame)",
            ));
        }

        let payload_len: usize = match len_code {
            0..=125 => usize::from(len_code),
            126 => {
                let mut ext = [0u8; 2];
                reader
                    .read_exact_bytes(&mut ext)
                    .map_err(|err| map_read_io_error(&err))?;
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                reader
                    .read_exact_bytes(&mut ext)
                    .map_err(|err| map_read_io_error(&err))?;
                let raw = u64::from_be_bytes(ext);
                if (raw & (1u64 << 63)) != 0 {
                    return Err(AnyError::new(
                        "websocket: protocol error (invalid 64-bit length)",
                    ));
                }
                usize::try_from(raw).map_err(|_| {
                    AnyError::new("websocket: protocol error (frame exceeds address space)")
                })?
            }
            _ => unreachable!(),
        };

        let is_control = (opcode & 0x08) != 0;
        if is_control && (!fin || payload_len > 125) {
            return Err(AnyError::new(
                "websocket: protocol error (invalid control frame)",
            ));
        }

        // RV-013: Validate opcode and fragmentation state before reading or
        // allocating any payload bytes, and read large payloads in <= 64 KiB
        // chunks with fallible allocation (`try_reserve`) so a spoofed 64-bit
        // length header cannot trigger an aborting OOM allocation.
        match opcode {
            OP_PING | OP_PONG | OP_CLOSE => {}
            OP_TEXT | OP_BINARY => {
                if pending_msg.is_some() {
                    return Err(AnyError::new(
                        "websocket: protocol error (new data frame before FIN)",
                    ));
                }
            }
            OP_CONT => {
                if pending_msg.is_none() {
                    return Err(AnyError::new(
                        "websocket: protocol error (unexpected continuation frame)",
                    ));
                }
            }
            _ => {
                return Err(AnyError::new(format!(
                    "websocket: protocol error (unknown opcode {opcode})"
                )));
            }
        }

        const WS_READ_CHUNK: usize = 64 * 1024;
        let mut payload = Vec::new();
        if payload_len > 0 {
            let mut chunk = [0u8; 8192];
            let mut read_so_far = 0usize;
            while read_so_far < payload_len {
                let take = payload_len.saturating_sub(read_so_far).min(chunk.len());
                reader
                    .read_exact_bytes(&mut chunk[..take])
                    .map_err(|err| map_read_io_error(&err))?;
                let reserve_n = take.min(WS_READ_CHUNK);
                payload.try_reserve(reserve_n).map_err(|_| {
                    AnyError::new("websocket: payload allocation exceeded available memory")
                })?;
                payload.extend_from_slice(&chunk[..take]);
                read_so_far = read_so_far.saturating_add(take);
            }
        }

        match opcode {
            OP_PING => return Ok(WsEvent::Ping(payload)),
            OP_PONG => return Ok(WsEvent::Pong),
            OP_CLOSE => {
                let (code, reason) = if payload.len() >= 2 {
                    let code = u16::from_be_bytes([payload[0], payload[1]]);
                    let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
                    (code, reason)
                } else {
                    (1005u16, String::new())
                };
                return Ok(WsEvent::Close { code, reason });
            }
            OP_TEXT | OP_BINARY => {
                if fin {
                    return Ok(WsEvent::Message(payload));
                }
                *pending_msg = Some(payload);
            }
            OP_CONT => {
                let buf = pending_msg.as_mut().expect("validated above");
                buf.try_reserve(payload.len()).map_err(|_| {
                    AnyError::new("websocket: fragmented payload exceeded available memory")
                })?;
                buf.extend_from_slice(&payload);
                if fin {
                    let full = pending_msg.take().unwrap_or_default();
                    return Ok(WsEvent::Message(full));
                }
            }
            _ => unreachable!("opcode validated above"),
        }
    }
}

fn map_read_io_error(err: &io::Error) -> AnyError {
    if err.kind() == io::ErrorKind::UnexpectedEof {
        AnyError::new(ERR_ABNORMAL_EOF)
    } else {
        AnyError::new(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_error_formats_match_gorilla() {
        assert_eq!(
            format_close_error(1000, ""),
            "websocket: close 1000 (normal)"
        );
        assert_eq!(
            format_close_error(1001, "shutting down"),
            "websocket: close 1001 (going away): shutting down"
        );
        assert_eq!(format_close_error(1006, "unexpected EOF"), ERR_ABNORMAL_EOF);
        assert_eq!(
            format_close_error(4000, "custom"),
            "websocket: close 4000: custom"
        );
        assert_eq!(format_close_error(4000, ""), "websocket: close 4000");
    }

    #[test]
    fn accept_key_matches_rfc6455_example() {
        assert_eq!(
            compute_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
