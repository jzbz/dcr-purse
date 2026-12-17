// SPDX-License-Identifier: ISC
//! Pure-Rust HTTP/1.1 and RFC 6455 WebSocket server transport over plain TCP
//! or `dcroxide-gotls` (`rustls::ServerConnection`).
//!
//! Uses a lock-ordered full-duplex TLS wrapper (`TlsShared`) identical in
//! structure to `purse-wsrpc`'s client transport: `write_state` is always
//! acquired before `conn`, and `conn` is never held across blocking TCP reads.
//! On Windows, reads use a short poll timeout with a shared `closed` flag so
//! shutdown wakes promptly even when cross-thread `TcpStream::shutdown` does
//! not interrupt `recv()`.

#![allow(clippy::arithmetic_side_effects)]

use std::io::{self, Cursor, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dcroxide_gotls::GoServerConfigs;
use rustls::ServerConnection;
use sha1::{Digest, Sha1};

use crate::auth::base64_std_encode;

/// RFC 6455 section 1.3 handshake GUID.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Maximum HTTP request body size matching Go `server.go:531` (4 MiB).
pub(crate) const MAX_REQUEST_SIZE: usize = 4 * 1024 * 1024;

/// Maximum HTTP header block size (64 KiB, well above any RPC request header).
const MAX_HEADER_SIZE: usize = 64 * 1024;

/// Maximum incoming WebSocket message size (4 MiB, matching `maxRequestSize`).
pub(crate) const MAX_WS_MESSAGE_SIZE: usize = 4 * 1024 * 1024;

/// Maximum incoming WebSocket message size prior to `authenticate` (64 KiB, RV-007).
pub(crate) const MAX_PREAUTH_WS_MESSAGE_SIZE: usize = 64 * 1024;

/// Handshake and HTTP request read timeout (Go `rpcAuthTimeoutSeconds = 10`).
pub(crate) const RPC_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// WebSocket response write deadline (Go `server.go:475`: 2 seconds).
pub(crate) const WS_WRITE_DEADLINE: Duration = Duration::from_secs(2);

#[cfg(windows)]
const WINDOWS_READ_POLL: Duration = Duration::from_millis(50);

/// Compact byte buffer with cursor for buffered stream reading.
pub(crate) struct ReadBuf {
    data: Vec<u8>,
    pos: usize,
}

impl ReadBuf {
    fn new(cap: usize) -> Self {
        Self {
            data: Vec::with_capacity(cap),
            pos: 0,
        }
    }

    fn available(&self) -> &[u8] {
        &self.data[self.pos..]
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
        if self.pos >= self.data.len() {
            self.data.clear();
            self.pos = 0;
        } else if self.pos >= 16 * 1024 {
            let rem = self.data.len() - self.pos;
            self.data.copy_within(self.pos.., 0);
            self.data.truncate(rem);
            self.pos = 0;
        }
    }

    fn push_slice(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
    }
}

/// Cap per-syscall `SO_SNDTIMEO` and write chunk size (`64 KiB`) so stalled
/// writers notice shutdown (`closed`) and wall-clock deadlines promptly (and
/// never lock multi-megabyte user buffers into a single Windows `WSASend` IRP).
const WRITE_POLL_SLICE: Duration = Duration::from_millis(100);
const WRITE_CHUNK_CAP: usize = 64 * 1024;

/// Write `buf` completely to `tcp` within an absolute wall-clock `timeout`,
/// aborting promptly if `closed` is set (unless `ignore_closed` is true for
/// the final RFC 6455 Close frame).
fn write_all_deadline(
    tcp: &mut TcpStream,
    mut buf: &[u8],
    timeout: Option<Duration>,
    closed: &AtomicBool,
    ignore_closed: bool,
    last_timeout: &mut Option<Duration>,
) -> io::Result<()> {
    let deadline = timeout.and_then(|d| Instant::now().checked_add(d));
    while !buf.is_empty() {
        if !ignore_closed && closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "connection closed",
            ));
        }
        let slice = match deadline {
            Some(dl) => {
                let Some(rem) = dl.checked_duration_since(Instant::now()) else {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "write deadline exceeded",
                    ));
                };
                if rem.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "write deadline exceeded",
                    ));
                }
                // Clamp >= 1 ms so sub-microsecond remainders never round down
                // to {0, 0} (which disables SO_SNDTIMEO on POSIX).
                Some(rem.min(WRITE_POLL_SLICE).max(Duration::from_millis(1)))
            }
            None => Some(WRITE_POLL_SLICE),
        };
        if *last_timeout != slice {
            tcp.set_write_timeout(slice)?;
            *last_timeout = slice;
        }
        let chunk = &buf[..buf.len().min(WRITE_CHUNK_CAP)];
        match tcp.write(chunk) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "write deadline exceeded",
                    ));
                }
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Lock-ordered full-duplex TLS server state.
pub(crate) struct TlsShared {
    conn: Mutex<ServerConnection>,
    write_state: Mutex<(TcpStream, Option<Duration>, Vec<u8>)>,
    closed: Arc<AtomicBool>,
}

impl TlsShared {
    fn lock_conn(&self) -> std::sync::MutexGuard<'_, ServerConnection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_write_state(
        &self,
    ) -> std::sync::MutexGuard<'_, (TcpStream, Option<Duration>, Vec<u8>)> {
        self.write_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write_plain(
        &self,
        plain: &[u8],
        timeout: Option<Duration>,
        ignore_closed: bool,
    ) -> io::Result<()> {
        if !ignore_closed && self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "connection closed",
            ));
        }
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
            write_all_deadline(
                tcp,
                cipher,
                timeout,
                &self.closed,
                ignore_closed,
                last_timeout,
            )?;
        }
        Ok(())
    }

    fn flush_tls_writes(&self) -> io::Result<()> {
        self.write_plain(&[], Some(WS_WRITE_DEADLINE), false)
    }
}

/// Handle capable of shutting down the underlying TCP socket from any thread.
#[derive(Clone)]
pub(crate) struct SocketCloser {
    tcp: Arc<TcpStream>,
    closed: Arc<AtomicBool>,
}

impl SocketCloser {
    /// Wake any thread blocked in `TransportReader::fill_buf` while leaving the
    /// TCP write half open so WebSocket sessions can still flush an RFC 6455
    /// Close frame (OQ3 (a) Q3) before calling [`Self::close`].
    pub(crate) fn wake_reader(&self) {
        self.closed.store(true, Ordering::SeqCst);
        #[cfg(not(windows))]
        {
            let _ = self.tcp.shutdown(Shutdown::Read);
        }
    }

    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.tcp.shutdown(Shutdown::Both);
    }

    pub(crate) fn closed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.closed)
    }
}

/// Reader half of a plain or TLS server connection.
pub(crate) enum TransportReader {
    Plain {
        tcp: TcpStream,
        buf: ReadBuf,
        raw_buf: Vec<u8>,
        closed: Arc<AtomicBool>,
        read_deadline: Option<Instant>,
    },
    Tls {
        shared: Arc<TlsShared>,
        read_tcp: TcpStream,
        plain: ReadBuf,
        raw_buf: Vec<u8>,
        eof: bool,
        closed: Arc<AtomicBool>,
        read_deadline: Option<Instant>,
    },
}

/// Writer half of a plain or TLS server connection.
pub(crate) enum TransportWriter {
    Plain {
        tcp: TcpStream,
        last_timeout: Option<Duration>,
        closed: Arc<AtomicBool>,
    },
    Tls {
        shared: Arc<TlsShared>,
    },
}

impl TransportWriter {
    pub(crate) fn write_all_timeout(
        &mut self,
        data: &[u8],
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        self.write_all_timeout_inner(data, timeout, false)
    }

    fn write_all_timeout_ignore_closed(
        &mut self,
        data: &[u8],
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        self.write_all_timeout_inner(data, timeout, true)
    }

    fn write_all_timeout_inner(
        &mut self,
        data: &[u8],
        timeout: Option<Duration>,
        ignore_closed: bool,
    ) -> io::Result<()> {
        match self {
            Self::Plain {
                tcp,
                last_timeout,
                closed,
            } => write_all_deadline(tcp, data, timeout, closed, ignore_closed, last_timeout),
            Self::Tls { shared } => shared.write_plain(data, timeout, ignore_closed),
        }
    }
}

impl TransportReader {
    /// Set or clear the logical read deadline (used for OQ2 10 s header/body
    /// read timeout, then cleared for WebSocket / handler execution).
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

    fn fill_buf(&mut self) -> io::Result<usize> {
        match self {
            Self::Plain {
                tcp,
                buf,
                raw_buf,
                closed,
                read_deadline,
            } => {
                if !buf.available().is_empty() {
                    return Ok(buf.available().len());
                }
                loop {
                    if closed.load(Ordering::SeqCst) {
                        return Ok(0);
                    }
                    if let Some(dl) = *read_deadline
                        && Instant::now() >= dl
                    {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "read timed out"));
                    }
                    match tcp.read(raw_buf) {
                        Ok(0) => return Ok(0),
                        Ok(n) => {
                            buf.push_slice(&raw_buf[..n]);
                            return Ok(n);
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            if closed.load(Ordering::SeqCst) {
                                return Ok(0);
                            }
                            if let Some(dl) = *read_deadline {
                                if Instant::now() >= dl {
                                    return Err(io::Error::new(
                                        io::ErrorKind::TimedOut,
                                        "read timed out",
                                    ));
                                }
                            } else {
                                #[cfg(windows)]
                                continue;
                            }
                            #[cfg(windows)]
                            continue;
                            #[cfg(not(windows))]
                            return Err(e);
                        }
                        Err(e) => return Err(e),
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
                if !plain.available().is_empty() {
                    return Ok(plain.available().len());
                }
                // Drain any plaintext already decrypted inside `rustls` (e.g.
                // TLS 1.3 application data coalesced with the client's final
                // handshake flight and read by `dcroxide_gotls::handshake`)
                // BEFORE blocking on `read_tcp.read`.
                let mut need_flush = false;
                {
                    let mut conn = shared.lock_conn();
                    let mut tmp = [0u8; 8192];
                    loop {
                        match conn.reader().read(&mut tmp) {
                            Ok(0) => {
                                *eof = true;
                                break;
                            }
                            Ok(k) => plain.push_slice(&tmp[..k]),
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                                *eof = true;
                                break;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    if conn.wants_write() {
                        need_flush = true;
                    }
                }
                if need_flush {
                    let _ = shared.flush_tls_writes();
                }
                if !plain.available().is_empty() {
                    return Ok(plain.available().len());
                }
                if *eof {
                    return Ok(0);
                }
                loop {
                    if closed.load(Ordering::SeqCst) {
                        return Ok(0);
                    }
                    if let Some(dl) = *read_deadline
                        && Instant::now() >= dl
                    {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "read timed out"));
                    }
                    let n = match read_tcp.read(raw_buf) {
                        Ok(0) => {
                            *eof = true;
                            return Ok(0);
                        }
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) =>
                        {
                            if closed.load(Ordering::SeqCst) {
                                return Ok(0);
                            }
                            if let Some(dl) = *read_deadline {
                                if Instant::now() >= dl {
                                    return Err(io::Error::new(
                                        io::ErrorKind::TimedOut,
                                        "read timed out",
                                    ));
                                }
                            } else {
                                #[cfg(windows)]
                                continue;
                            }
                            #[cfg(windows)]
                            continue;
                            #[cfg(not(windows))]
                            return Err(e);
                        }
                        Err(e) => return Err(e),
                    };

                    let mut need_flush = false;
                    let mut tmp = [0u8; 8192];
                    let mut cursor = Cursor::new(&raw_buf[..n]);
                    {
                        let mut conn = shared.lock_conn();
                        while (cursor.position() as usize) < n {
                            let before = cursor.position();
                            conn.read_tls(&mut cursor)?;
                            let io_state = conn
                                .process_new_packets()
                                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                            if io_state.peer_has_closed() {
                                *eof = true;
                            }
                            if conn.wants_write() {
                                need_flush = true;
                            }
                            loop {
                                match conn.reader().read(&mut tmp) {
                                    Ok(0) => {
                                        *eof = true;
                                        break;
                                    }
                                    Ok(k) => plain.push_slice(&tmp[..k]),
                                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                                        *eof = true;
                                        break;
                                    }
                                    Err(e) => return Err(e),
                                }
                            }
                            if cursor.position() == before {
                                break;
                            }
                        }
                    }
                    if need_flush {
                        let _ = shared.flush_tls_writes();
                    }
                    if !plain.available().is_empty() {
                        return Ok(plain.available().len());
                    }
                    if *eof {
                        return Ok(0);
                    }
                }
            }
        }
    }

    fn available(&self) -> &[u8] {
        match self {
            Self::Plain { buf, .. } => buf.available(),
            Self::Tls { plain, .. } => plain.available(),
        }
    }

    /// Whether unread bytes from a pipelined request are already buffered.
    pub(crate) fn has_buffered_bytes(&self) -> bool {
        !self.available().is_empty()
    }

    fn consume(&mut self, n: usize) {
        match self {
            Self::Plain { buf, .. } => buf.consume(n),
            Self::Tls { plain, .. } => plain.consume(n),
        }
    }

    pub(crate) fn read_exact_bytes(&mut self, out: &mut [u8]) -> io::Result<()> {
        let mut filled = 0;
        while filled < out.len() {
            if self.available().is_empty() && self.fill_buf()? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
            }
            let avail = self.available();
            let take = avail.len().min(out.len() - filled);
            out[filled..filled + take].copy_from_slice(&avail[..take]);
            self.consume(take);
            filled += take;
        }
        Ok(())
    }

    fn read_line_crlf(&mut self, max_len: usize) -> io::Result<Option<String>> {
        let mut line = Vec::new();
        loop {
            if self.available().is_empty() && self.fill_buf()? == 0 {
                if line.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in HTTP line",
                ));
            }
            let avail = self.available();
            if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                if line.len() + pos + 1 > max_len {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "HTTP header line too long",
                    ));
                }
                line.extend_from_slice(&avail[..=pos]);
                self.consume(pos + 1);
                while matches!(line.last(), Some(b'\n' | b'\r')) {
                    line.pop();
                }
                let s = String::from_utf8(line)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 header"))?;
                return Ok(Some(s));
            }
            if line.len() + avail.len() > max_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP header line too long",
                ));
            }
            line.extend_from_slice(avail);
            let n = avail.len();
            self.consume(n);
        }
    }
}

/// Accept a raw TCP connection and perform optional `dcroxide-gotls` handshake,
/// returning split full-duplex reader, writer, and closer handles.
pub(crate) fn accept_transport(
    tcp: TcpStream,
    tls: Option<&Arc<GoServerConfigs>>,
) -> Result<(TransportReader, TransportWriter, SocketCloser), String> {
    let _ = tcp.set_nodelay(true);
    let closed = Arc::new(AtomicBool::new(false));

    let (mut reader, writer, closer) = if let Some(configs) = tls {
        let deadline = Instant::now() + RPC_READ_TIMEOUT;
        let configs = Arc::clone(configs);
        let stream =
            dcroxide_gotls::handshake(tcp, deadline, Duration::from_millis(50), move || configs)?;
        let (conn, sock) = stream.into_parts();
        let closer_tcp = sock
            .try_clone()
            .map_err(|e| format!("clone closer socket: {e}"))?;
        let write_tcp = sock
            .try_clone()
            .map_err(|e| format!("clone write socket: {e}"))?;
        let shared = Arc::new(TlsShared {
            conn: Mutex::new(conn),
            write_state: Mutex::new((write_tcp, None, Vec::with_capacity(16 * 1024))),
            closed: Arc::clone(&closed),
        });
        let reader = TransportReader::Tls {
            shared: Arc::clone(&shared),
            read_tcp: sock,
            plain: ReadBuf::new(8192),
            raw_buf: vec![0u8; 16 * 1024],
            eof: false,
            closed: Arc::clone(&closed),
            read_deadline: None,
        };
        let writer = TransportWriter::Tls { shared };
        let closer = SocketCloser {
            tcp: Arc::new(closer_tcp),
            closed,
        };
        (reader, writer, closer)
    } else {
        let closer_tcp = tcp
            .try_clone()
            .map_err(|e| format!("clone closer socket: {e}"))?;
        let write_tcp = tcp
            .try_clone()
            .map_err(|e| format!("clone write socket: {e}"))?;
        let reader = TransportReader::Plain {
            tcp,
            buf: ReadBuf::new(8192),
            raw_buf: vec![0u8; 16 * 1024],
            closed: Arc::clone(&closed),
            read_deadline: None,
        };
        let writer = TransportWriter::Plain {
            tcp: write_tcp,
            last_timeout: None,
            closed: Arc::clone(&closed),
        };
        let closer = SocketCloser {
            tcp: Arc::new(closer_tcp),
            closed,
        };
        (reader, writer, closer)
    };

    let _ = reader.set_read_timeout(Some(RPC_READ_TIMEOUT));
    Ok((reader, writer, closer))
}

// -----------------------------------------------------------------------------
// HTTP/1.1 request parsing & response writing
// -----------------------------------------------------------------------------

/// Parsed HTTP/1.1 request head (without body yet).
pub(crate) struct HttpRequestHead {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) headers: Vec<(String, String)>,
}

impl HttpRequestHead {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn has_header_token(&self, name: &str, token: &str) -> bool {
        self.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case(name)
                && v.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    }
}

/// Read an HTTP/1.1 request line and headers. Returns `Ok(None)` on clean EOF
/// before any bytes of the request line.
pub(crate) fn read_http_head(reader: &mut TransportReader) -> io::Result<Option<HttpRequestHead>> {
    let Some(req_line) = reader.read_line_crlf(8192)? else {
        return Ok(None);
    };
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP method"))?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP target"))?;
    let path = target.split('?').next().unwrap_or(target).to_string();

    let mut headers = Vec::new();
    let mut total_bytes = req_line.len();
    loop {
        let Some(line) = reader.read_line_crlf(8192)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before end of HTTP headers",
            ));
        };
        if line.is_empty() {
            break;
        }
        total_bytes += line.len() + 2;
        if total_bytes > MAX_HEADER_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP headers too large",
            ));
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    Ok(Some(HttpRequestHead {
        method,
        path,
        headers,
    }))
}

/// Error returned when reading an HTTP request body.
pub(crate) enum BodyReadError {
    TooLarge,
    Io,
}

/// Read an HTTP/1.1 request body (supporting `Content-Length` and
/// `Transfer-Encoding: chunked`) up to `max_bytes`.
pub(crate) fn read_http_body(
    reader: &mut TransportReader,
    head: &HttpRequestHead,
    max_bytes: usize,
) -> Result<Vec<u8>, BodyReadError> {
    let is_chunked = head.has_header_token("transfer-encoding", "chunked");
    if is_chunked {
        let mut body = Vec::new();
        loop {
            let line = reader
                .read_line_crlf(1024)
                .map_err(|_| BodyReadError::Io)?
                .ok_or(BodyReadError::Io)?;
            let size_hex = line.split(';').next().unwrap_or("").trim();
            let chunk_len = usize::from_str_radix(size_hex, 16).map_err(|_| BodyReadError::Io)?;
            if chunk_len == 0 {
                // Consume trailer headers until blank line.
                while let Some(trailer) =
                    reader.read_line_crlf(4096).map_err(|_| BodyReadError::Io)?
                {
                    if trailer.is_empty() {
                        break;
                    }
                }
                return Ok(body);
            }
            if body.len().saturating_add(chunk_len) > max_bytes {
                return Err(BodyReadError::TooLarge);
            }
            let start = body.len();
            body.resize(start + chunk_len, 0);
            reader
                .read_exact_bytes(&mut body[start..])
                .map_err(|_| BodyReadError::Io)?;
            // Consume trailing CRLF after chunk payload.
            let mut crlf = [0u8; 2];
            reader
                .read_exact_bytes(&mut crlf)
                .map_err(|_| BodyReadError::Io)?;
        }
    }

    let content_len = match head.header("content-length") {
        Some(v) => v.trim().parse::<usize>().map_err(|_| BodyReadError::Io)?,
        None => 0,
    };
    if content_len > max_bytes {
        return Err(BodyReadError::TooLarge);
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader
            .read_exact_bytes(&mut body)
            .map_err(|_| BodyReadError::Io)?;
    }
    Ok(body)
}

/// Write an HTTP/1.1 plain-text error response matching Go's `http.Error`
/// (`Content-Type: text/plain; charset=utf-8`, `X-Content-Type-Options: nosniff`,
/// trailing `\n` on body).
pub(crate) fn write_http_error(
    writer: &mut TransportWriter,
    status_code: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body_line: &str,
) -> io::Result<()> {
    let body = format!("{body_line}\n");
    let mut resp = format!(
        "HTTP/1.1 {status_code} {reason}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n"
    );
    for (k, v) in extra_headers {
        resp.push_str(k);
        resp.push_str(": ");
        resp.push_str(v);
        resp.push_str("\r\n");
    }
    resp.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    resp.push_str(&body);
    writer.write_all_timeout(resp.as_bytes(), Some(RPC_READ_TIMEOUT))
}

/// Write an HTTP/1.1 200 OK JSON-RPC response matching Go's POST handler
/// (`Connection: close`, `Content-Type: application/json`).
pub(crate) fn write_http_json_ok(writer: &mut TransportWriter, body: &[u8]) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\n\
         Connection: close\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    );
    let mut buf = Vec::with_capacity(header.len() + body.len());
    buf.extend_from_slice(header.as_bytes());
    buf.extend_from_slice(body);
    writer.write_all_timeout(&buf, Some(RPC_READ_TIMEOUT))
}

// -----------------------------------------------------------------------------
// RFC 6455 Server WebSocket handshake & framing
// -----------------------------------------------------------------------------

/// Compute `Sec-WebSocket-Accept` from `Sec-WebSocket-Key`.
pub(crate) fn ws_accept_key(client_key: &str) -> String {
    let mut sha1 = Sha1::new();
    sha1.update(client_key.trim().as_bytes());
    sha1.update(WS_GUID.as_bytes());
    let digest = sha1.finalize();
    base64_std_encode(&digest)
}

/// Validate a WebSocket upgrade request and send `101 Switching Protocols`.
pub(crate) fn ws_upgrade_handshake(
    head: &HttpRequestHead,
    writer: &mut TransportWriter,
) -> Result<(), String> {
    if !head.method.eq_ignore_ascii_case("GET") {
        let _ = write_http_error(
            writer,
            405,
            "Method Not Allowed",
            &[],
            "405 Method Not Allowed",
        );
        return Err("websocket upgrade requires GET".to_string());
    }
    if !head.has_header_token("upgrade", "websocket")
        || !head.has_header_token("connection", "upgrade")
    {
        let _ = write_http_error(writer, 400, "Bad Request", &[], "Bad Request");
        return Err("missing Upgrade: websocket / Connection: Upgrade".to_string());
    }
    if head.header("sec-websocket-version").map(str::trim) != Some("13") {
        let _ = write_http_error(
            writer,
            400,
            "Bad Request",
            &[("Sec-WebSocket-Version", "13")],
            "Bad Request",
        );
        return Err("unsupported Sec-WebSocket-Version".to_string());
    }
    let Some(key) = head.header("sec-websocket-key").map(str::trim) else {
        let _ = write_http_error(writer, 400, "Bad Request", &[], "Bad Request");
        return Err("missing Sec-WebSocket-Key".to_string());
    };
    if key.is_empty() {
        let _ = write_http_error(writer, 400, "Bad Request", &[], "Bad Request");
        return Err("empty Sec-WebSocket-Key".to_string());
    }

    let accept = ws_accept_key(key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    writer
        .write_all_timeout(resp.as_bytes(), Some(RPC_READ_TIMEOUT))
        .map_err(|e| format!("write 101 response: {e}"))?;
    Ok(())
}

/// Incoming decoded WebSocket event from a client.
pub(crate) enum WsIncoming {
    Message(Vec<u8>),
    Ping(Vec<u8>),
    Close,
}

/// Read the next complete WebSocket message (handling RFC 6455 client masking,
/// fragmentation, and ping/pong/close control frames).
///
/// `assembled` is owned by the session loop so RFC 6455 control frames (`Ping`)
/// interleaved between data fragments do not discard in-progress fragments
/// (RV-008), and `max_msg_size` enforces a smaller pre-auth cap (RV-007).
pub(crate) fn ws_read_next(
    reader: &mut TransportReader,
    assembled: &mut Option<Vec<u8>>,
    max_msg_size: usize,
) -> io::Result<WsIncoming> {
    loop {
        let mut hdr = [0u8; 2];
        reader.read_exact_bytes(&mut hdr)?;
        let fin = (hdr[0] & 0x80) != 0;
        let rsv = hdr[0] & 0x70;
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let len7 = (hdr[1] & 0x7f) as u64;

        if rsv != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-zero RSV bits",
            ));
        }
        // RFC 6455 §5.1: client-to-server frames MUST be masked.
        if !masked {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unmasked client websocket frame",
            ));
        }

        let payload_len = match len7 {
            0..=125 => len7 as usize,
            126 => {
                let mut b = [0u8; 2];
                reader.read_exact_bytes(&mut b)?;
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                reader.read_exact_bytes(&mut b)?;
                let len = u64::from_be_bytes(b);
                if (len >> 63) != 0 || len > max_msg_size as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "websocket frame too large",
                    ));
                }
                len as usize
            }
            _ => unreachable!(),
        };

        let is_control = (opcode & 0x08) != 0;
        if is_control && (!fin || payload_len > 125) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid websocket control frame",
            ));
        }
        if payload_len > max_msg_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket message exceeds max size",
            ));
        }

        // Validate opcode, fragmentation state, and cumulative fragmented size
        // immediately from the header before reading or allocating payload bytes.
        match opcode {
            0x8..=0xA => {}
            0x1 | 0x2 => {
                if assembled.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "new data frame before fragmented message ended",
                    ));
                }
            }
            0x0 => {
                let Some(buf) = assembled.as_ref() else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected continuation frame",
                    ));
                };
                if buf.len().saturating_add(payload_len) > max_msg_size {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "fragmented websocket message exceeds max size",
                    ));
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown websocket opcode",
                ));
            }
        }

        let mut mask_key = [0u8; 4];
        reader.read_exact_bytes(&mut mask_key)?;

        // Read payload incrementally in <= 64 KiB chunks rather than pre-allocating
        // up to 4 MiB from a wire-declared header length before bytes arrive.
        const WS_READ_CHUNK: usize = 64 * 1024;
        let mut payload = Vec::with_capacity(payload_len.min(WS_READ_CHUNK));
        if payload_len > 0 {
            let mut chunk = [0u8; 8192];
            let mut read_so_far = 0usize;
            while read_so_far < payload_len {
                let take = payload_len.saturating_sub(read_so_far).min(chunk.len());
                reader.read_exact_bytes(&mut chunk[..take])?;
                for (j, byte) in chunk[..take].iter_mut().enumerate() {
                    *byte ^= mask_key[read_so_far.saturating_add(j) & 3];
                }
                payload.extend_from_slice(&chunk[..take]);
                read_so_far = read_so_far.saturating_add(take);
            }
        }

        match opcode {
            // Close
            0x8 => return Ok(WsIncoming::Close),
            // Ping
            0x9 => return Ok(WsIncoming::Ping(payload)),
            // Pong
            0xA => continue,
            // Text or Binary
            0x1 | 0x2 => {
                if fin {
                    return Ok(WsIncoming::Message(payload));
                }
                *assembled = Some(payload);
            }
            // Continuation
            0x0 => {
                let buf = assembled.as_mut().expect("validated above");
                buf.extend_from_slice(&payload);
                if fin {
                    return Ok(WsIncoming::Message(
                        assembled.take().expect("validated above"),
                    ));
                }
            }
            _ => unreachable!("opcode validated above"),
        }
    }
}

/// Write an unmasked RFC 6455 server frame (text, pong, or close).
pub(crate) fn ws_write_frame_inner(
    writer: &mut TransportWriter,
    opcode: u8,
    payload: &[u8],
    timeout: Duration,
    ignore_closed: bool,
) -> io::Result<()> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        frame.push(len as u8);
    } else if len <= 65535 {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    if ignore_closed {
        writer.write_all_timeout_ignore_closed(&frame, Some(timeout))
    } else {
        writer.write_all_timeout(&frame, Some(timeout))
    }
}

/// Write a WebSocket text message frame (opcode 0x1).
pub(crate) fn ws_write_text(
    writer: &mut TransportWriter,
    payload: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    ws_write_frame_inner(writer, 0x1, payload, timeout, false)
}

/// Write a WebSocket pong control frame (opcode 0xA).
pub(crate) fn ws_write_pong(
    writer: &mut TransportWriter,
    payload: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    ws_write_frame_inner(writer, 0xA, payload, timeout, false)
}

/// Write a WebSocket normal-closure frame (opcode 0x8, status 1000) per
/// Phase 7 OQ3 (a) (fixing Go Q3).
pub(crate) fn ws_write_close(writer: &mut TransportWriter, timeout: Duration) -> io::Result<()> {
    let code: [u8; 2] = 1000u16.to_be_bytes();
    ws_write_frame_inner(writer, 0x8, &code, timeout, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn write_all_timeout_enforces_wall_clock_deadline_and_shutdown_interrupt() {
        // 1. Slow-drip peer reading 1 byte every 50ms against a 250ms total
        //    write deadline must time out near 250ms rather than resetting
        //    SO_SNDTIMEO on every partial write.
        let lis = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = lis.local_addr().expect("addr");
        let client = TcpStream::connect(addr).expect("connect");
        let (server, _) = lis.accept().expect("accept");
        let (_reader, mut writer, closer) =
            accept_transport(server, None).expect("split plain transport");

        let stop_reader = Arc::new(AtomicBool::new(false));
        let stop_reader_bg = Arc::clone(&stop_reader);
        let reader_handle = std::thread::spawn(move || {
            let mut client = client;
            let _ = client.set_read_timeout(Some(Duration::from_millis(80)));
            // Read 1 byte per interval so Windows loopback receive-window
            // autotuning does not expand the window to absorb the entire write.
            let mut b = [0u8; 1];
            while !stop_reader_bg.load(Ordering::Relaxed) {
                let _ = client.read(&mut b);
                std::thread::sleep(Duration::from_millis(80));
            }
        });

        let payload = vec![0xABu8; 64 * 1024 * 1024];
        let (tx, rx) = mpsc::channel();
        let writer_handle = std::thread::spawn(move || {
            let start = Instant::now();
            let res = writer.write_all_timeout(&payload, Some(Duration::from_millis(250)));
            let _ = tx.send((res, start.elapsed()));
        });

        let recv = rx.recv_timeout(Duration::from_millis(1200));
        stop_reader.store(true, Ordering::Relaxed);
        closer.close();
        let _ = reader_handle.join();
        let _ = writer_handle.join();

        let (res, elapsed) = recv
            .expect("write_all_timeout must enforce 250ms wall-clock deadline against slow drip");
        let err = res.expect_err("slow-drip write must fail with TimedOut");
        assert_eq!(
            err.kind(),
            io::ErrorKind::TimedOut,
            "expected TimedOut, got {err:?} after {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1000),
            "wall-clock deadline exceeded too slowly: {elapsed:?}"
        );

        // 2. Shutdown (`SocketCloser::wake_reader`) must interrupt an active
        //    stalled write promptly rather than waiting for the 10s timeout.
        let lis2 = TcpListener::bind("127.0.0.1:0").expect("bind 2");
        let addr2 = lis2.local_addr().expect("addr 2");
        let _stalled_client = TcpStream::connect(addr2).expect("connect 2");
        let (server2, _) = lis2.accept().expect("accept 2");
        let (_reader2, mut writer2, closer2) =
            accept_transport(server2, None).expect("split plain transport 2");

        let payload2 = vec![0xCDu8; 64 * 1024 * 1024];
        let (tx2, rx2) = mpsc::channel();
        let writer_handle2 = std::thread::spawn(move || {
            let start = Instant::now();
            let res = writer2.write_all_timeout(&payload2, Some(Duration::from_secs(10)));
            let _ = tx2.send((res, start.elapsed()));
        });

        std::thread::sleep(Duration::from_millis(100));
        closer2.wake_reader();

        let recv2 = rx2.recv_timeout(Duration::from_millis(1200));
        closer2.close();
        drop(_stalled_client);
        let _ = writer_handle2.join();

        let (res2, elapsed2) =
            recv2.expect("write_all_timeout must abort promptly after wake_reader() on shutdown");
        assert!(
            res2.is_err(),
            "stalled write must return error on shutdown, got Ok after {elapsed2:?}"
        );

        // 3. After wake_reader(), ws_write_close still delivers the RFC 6455
        //    Close frame on a non-stalled peer (preserving OQ3 (a) Q3).
        let lis3 = TcpListener::bind("127.0.0.1:0").expect("bind 3");
        let addr3 = lis3.local_addr().expect("addr 3");
        let mut client3 = TcpStream::connect(addr3).expect("connect 3");
        let (server3, _) = lis3.accept().expect("accept 3");
        let (_reader3, mut writer3, closer3) =
            accept_transport(server3, None).expect("split plain transport 3");
        closer3.wake_reader();
        ws_write_close(&mut writer3, Duration::from_millis(500))
            .expect("ws_write_close must flush Close frame after wake_reader()");
        let mut close_bytes = [0u8; 4];
        client3
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("set read timeout");
        client3
            .read_exact(&mut close_bytes)
            .expect("read Close frame");
        assert_eq!(close_bytes, [0x88, 0x02, 0x03, 0xE8]);
    }

    #[test]
    fn ws_read_next_preserves_fragments_across_interleaved_ping() {
        use std::io::Write as _;
        use std::net::TcpListener;

        fn masked_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
            let mask = [0x12u8, 0x34, 0x56, 0x78];
            let mut out = Vec::with_capacity(6 + payload.len());
            out.push((if fin { 0x80 } else { 0x00 }) | (opcode & 0x0f));
            assert!(payload.len() <= 125);
            out.push(0x80 | (payload.len() as u8));
            out.extend_from_slice(&mask);
            for (i, &b) in payload.iter().enumerate() {
                out.push(b ^ mask[i & 3]);
            }
            out
        }

        let lis = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = lis.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).expect("connect");
        let (server, _) = lis.accept().expect("accept");
        let (mut reader, _writer, _closer) = accept_transport(server, None).expect("transport");

        // Send: Text(FIN=0) "hel", Ping(FIN=1) "ok", Cont(FIN=1) "lo".
        client
            .write_all(&masked_frame(false, 0x1, b"hel"))
            .expect("write frag 1");
        client
            .write_all(&masked_frame(true, 0x9, b"ok"))
            .expect("write ping");
        client
            .write_all(&masked_frame(true, 0x0, b"lo"))
            .expect("write frag 2");
        client.flush().expect("flush");

        let mut assembled: Option<Vec<u8>> = None;
        match ws_read_next(&mut reader, &mut assembled, MAX_WS_MESSAGE_SIZE).expect("read ping") {
            WsIncoming::Ping(p) => assert_eq!(p, b"ok"),
            _ => panic!("expected interleaved Ping"),
        }
        assert!(
            assembled.is_some(),
            "partial fragment buffer must survive interleaved Ping"
        );
        match ws_read_next(&mut reader, &mut assembled, MAX_WS_MESSAGE_SIZE).expect("read msg") {
            WsIncoming::Message(m) => assert_eq!(m, b"hello"),
            _ => panic!("expected reassembled Message"),
        }
        assert!(assembled.is_none());
    }
}
