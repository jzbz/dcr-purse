// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust HTTPS peer seeder client (`p2p/peering.go:347-434`, spec 14 §3.5
//! & §4.1, ADR-0009 Decision 5, Phase 10 OQ5 (a)).
//!
//! Uses `chaincfg v3.3.0`'s exact three mainnet and three testnet3 seeder
//! hosts (ADR-0009), routes through `LocalPeer`'s `DialFn` (so `--proxy`
//! resolves hostnames remotely with zero ambient proxy), and reuses
//! `rustls` + `dcroxide-tlscrypto` + `webpki-roots` + `flate2`.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{bounded, never, select};
use dcroxide_addrmgr::NetAddress;
use dcroxide_wire::{CurrencyNet, ServiceFlag};
use flate2::read::GzDecoder;
use purse_ctx::{Cancel, Ctx};
use purse_logging::SubsystemLogger;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::addrbook::{AddrBook, net_addr_from_ip_port};
use crate::peer::DialFn;

/// Exact mainnet HTTPS seeders from `dcrd/chaincfg/v3@v3.3.0` (ADR-0009
/// Decision 5).
pub const MAINNET_SEEDERS: &[&str] = &[
    "mainnet-seed-1.decred.org",
    "mainnet-seed-2.decred.org",
    "mainnet-seed.jholdstock.uk",
];

/// Exact testnet3 HTTPS seeders from `dcrd/chaincfg/v3@v3.3.0`.
pub const TESTNET3_SEEDERS: &[&str] = &[
    "testnet-seed-1.decred.org",
    "testnet-seed-2.decred.org",
    "testnet-seed.jholdstock.uk",
];

/// Maximum seeder HTTP response body bytes read (`p2p/peering.go:391`).
pub const MAX_SEEDER_BODY_BYTES: usize = 4096;

/// Maximum JSON objects decoded per seeder (`p2p/peering.go:396`).
pub const MAX_SEEDER_ENTRIES: usize = 16;

/// Per-seeder request timeout (1 minute, `p2p/peering.go:365`).
pub const SEEDER_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum socket timeout slice per I/O call while polling deadline / `Ctx`.
const SEEDER_POLL_SLICE: Duration = Duration::from_millis(50);

/// Returns the `chaincfg v3.3.0` seeder host list for `net`.
#[must_use]
pub fn seeders_for_net(net: CurrencyNet) -> &'static [&'static str] {
    if net == CurrencyNet::MAIN_NET {
        MAINNET_SEEDERS
    } else if net == CurrencyNet::TEST_NET3 {
        TESTNET3_SEEDERS
    } else {
        &[]
    }
}

/// Parses a seeder response body (stream of concatenated JSON objects
/// `{"host": "<ip>:<port>", "services": <u64>}`) up to [`MAX_SEEDER_BODY_BYTES`]
/// and [`MAX_SEEDER_ENTRIES`], clearing the object per iteration (OQ5 (a) /
/// Q-21 fix).
#[must_use]
pub fn parse_seeder_response(
    body: &[u8],
    services: ServiceFlag,
    host_label: &str,
    log: Option<&SubsystemLogger>,
) -> Vec<NetAddress> {
    let capped = &body[..body.len().min(MAX_SEEDER_BODY_BYTES)];
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);

    let mut out = Vec::new();
    let stream = serde_json::Deserializer::from_slice(capped).into_iter::<serde_json::Value>();
    for item in stream.take(MAX_SEEDER_ENTRIES) {
        let val = match item {
            Ok(v) => v,
            Err(err) => {
                if let Some(l) = log {
                    l.warn(&format!("Invalid seeder {host_label} API response: {err}"));
                }
                break;
            }
        };
        let Some(host_str) = val.get("host").and_then(|v| v.as_str()) else {
            if let Some(l) = log {
                l.warn(&format!(
                    "Invalid host in seeder {host_label} API: missing host field"
                ));
            }
            continue;
        };
        let Some((ip_str, port_str)) = split_host_port(host_str) else {
            if let Some(l) = log {
                l.warn(&format!(
                    "Invalid host in seeder {host_label} API: {host_str}"
                ));
            }
            continue;
        };
        let Ok(ip) = ip_str.parse::<IpAddr>() else {
            if let Some(l) = log {
                l.warn(&format!(
                    "Invalid IP address \"{ip_str}\" in seeder {host_label} API host field"
                ));
            }
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            if let Some(l) = log {
                l.warn(&format!(
                    "Invalid port \"{port_str}\" in seeder {host_label} API host field"
                ));
            }
            continue;
        };
        if let Some(l) = log {
            l.debug(&format!(
                "Discovered peer {ip}:{port} from seeder {host_label}"
            ));
        }
        out.push(net_addr_from_ip_port(ip, port, services, now_secs));
    }
    out
}

/// Splits `host:port` (supporting bracketed IPv6 `[::1]:9108`).
pub(crate) fn split_host_port(s: &str) -> Option<(&str, &str)> {
    if let Some(rest) = s.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end.checked_add(1)?..];
        let port = after.strip_prefix(':')?;
        if host.is_empty() || port.is_empty() {
            return None;
        }
        return Some((host, port));
    }
    let idx = s.rfind(':')?;
    let host = &s[..idx];
    let port = &s[idx.checked_add(1)?..];
    if host.is_empty() || port.is_empty() || host.contains(':') {
        return None;
    }
    Some((host, port))
}

/// Queries every seeder in `seeders` concurrently over HTTPS using `dial`,
/// adding discovered IPv4/IPv6 peers to `addr_book` (spec 14 §4.1, OQ5 (a)).
///
/// `override_endpoints`, when `Some`, maps each seeder string to `(scheme,
/// host_port, tls_server_name)` for local mock tests; in production `None`
/// dials `https://<seeder>:443` with `webpki-roots`.
pub fn seed_peers(
    ctx: &Ctx,
    dial: &DialFn,
    seeders: &[String],
    services: ServiceFlag,
    addr_book: &AddrBook,
    custom_ca_pem: Option<&[u8]>,
    log: Option<&SubsystemLogger>,
) {
    seed_peers_with_timeout(
        ctx,
        dial,
        seeders,
        services,
        addr_book,
        custom_ca_pem,
        log,
        SEEDER_TIMEOUT,
    );
}

/// Queries every seeder in `seeders` concurrently over HTTPS using `dial` with
/// an explicit per-seeder total wall-clock `timeout`.
#[allow(clippy::too_many_arguments)]
pub fn seed_peers_with_timeout(
    ctx: &Ctx,
    dial: &DialFn,
    seeders: &[String],
    services: ServiceFlag,
    addr_book: &AddrBook,
    custom_ca_pem: Option<&[u8]>,
    log: Option<&SubsystemLogger>,
    timeout: Duration,
) {
    if seeders.is_empty() || ctx.is_done() {
        return;
    }

    let tls_cfg = match build_seeder_tls_config(custom_ca_pem) {
        Ok(c) => Arc::new(c),
        Err(err) => {
            if let Some(l) = log {
                l.error(&format!("Bad seeder request: {err}"));
            }
            return;
        }
    };

    let (tx, rx) = bounded::<(String, Result<Vec<u8>, String>)>(seeders.len());
    let mut handles = Vec::with_capacity(seeders.len());
    let (req_ctx, cancel) = ctx.with_cancel();

    for seeder in seeders {
        let seeder_host = seeder.clone();
        let dial_fn = Arc::clone(dial);
        let tls = Arc::clone(&tls_cfg);
        let tx = tx.clone();
        let thread_ctx = req_ctx.clone();
        if let Ok(h) = thread::Builder::new()
            .name("p2p-seeder".to_string())
            .spawn(move || {
                let res =
                    fetch_seeder(&thread_ctx, &dial_fn, &tls, &seeder_host, services, timeout);
                let _ = tx.send((seeder_host, res));
            })
        {
            handles.push(h);
        }
    }
    drop(tx);

    let ctx_done = ctx.done_rx().unwrap_or_else(never);
    let total = handles.len();
    for _ in 0..total {
        select! {
            recv(ctx_done) -> _ => break,
            recv(rx) -> msg => {
                let Ok((host, res)) = msg else { break };
                match res {
                    Ok(body) => {
                        let list = parse_seeder_response(&body, services, &host, log);
                        if !list.is_empty() {
                            addr_book.add_addresses(&list, &list[0]);
                        }
                    }
                    Err(err) => {
                        if let Some(l) = log {
                            l.warn(&format!("Failed to seed addresses from {host}: {err}"));
                        }
                    }
                }
            }
        }
    }

    // Cancel all in-flight seeder requests (shutting down their sockets) before
    // joining worker threads so caller cancellation returns promptly.
    cancel.cancel();
    for h in handles {
        let _ = h.join();
    }
}

fn build_seeder_tls_config(custom_ca_pem: Option<&[u8]>) -> Result<ClientConfig, String> {
    let mut roots = RootCertStore::empty();
    if let Some(pem) = custom_ca_pem {
        let mut cursor = io::Cursor::new(pem);
        let mut added = 0usize;
        for cert in rustls_pemfile_certs(&mut cursor)? {
            roots
                .add(cert)
                .map_err(|e| format!("invalid custom seeder CA cert: {e}"))?;
            added = added.saturating_add(1);
        }
        if added == 0 {
            return Err("custom seeder CA PEM contained no certificates".to_string());
        }
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }

    let provider = Arc::new(dcroxide_tlscrypto::default_provider());
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("tls versions: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth()
        .pipe_ok()
}

trait PipeOk: Sized {
    fn pipe_ok<E>(self) -> Result<Self, E> {
        Ok(self)
    }
}
impl PipeOk for ClientConfig {}

/// Minimal PEM `CERTIFICATE` block extractor (avoids an extra crate dep).
fn rustls_pemfile_certs(
    r: &mut impl io::BufRead,
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
    let mut text = String::new();
    r.read_to_string(&mut text)
        .map_err(|e| format!("read PEM: {e}"))?;
    let mut out = Vec::new();
    let mut in_cert = false;
    let mut b64 = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN CERTIFICATE-----" {
            in_cert = true;
            b64.clear();
        } else if trimmed == "-----END CERTIFICATE-----" && in_cert {
            in_cert = false;
            let der = decode_b64(&b64).map_err(|e| format!("base64 PEM cert: {e}"))?;
            out.push(rustls::pki_types::CertificateDer::from(der));
        } else if in_cert {
            b64.push_str(trimmed);
        }
    }
    Ok(out)
}

fn decode_b64(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length");
    }
    let mut out = Vec::with_capacity((bytes.len() / 4).saturating_mul(3));
    for chunk in bytes.as_chunks::<4>().0 {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk[2] != b'=' {
            let v2 = b64_val(chunk[2])?;
            out.push((v1 << 4) | (v2 >> 2));
            if chunk[3] != b'=' {
                let v3 = b64_val(chunk[3])?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, &'static str> {
    match b {
        b'A'..=b'Z' => Ok(b.wrapping_sub(b'A')),
        b'a'..=b'z' => Ok(b.wrapping_sub(b'a').wrapping_add(26)),
        b'0'..=b'9' => Ok(b.wrapping_sub(b'0').wrapping_add(52)),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err("invalid base64 character"),
    }
}

struct SeederCancelGuard {
    completed: Arc<AtomicBool>,
    _cancel: Cancel,
}

impl SeederCancelGuard {
    fn new(ctx: &Ctx, stream: &TcpStream) -> Self {
        let (child_ctx, child_cancel) = ctx.with_cancel();
        let completed = Arc::new(AtomicBool::new(false));
        if let Ok(shutdown_stream) = stream.try_clone() {
            let completed_cb = Arc::clone(&completed);
            child_ctx.after_func(move || {
                if !completed_cb.load(Ordering::Acquire) {
                    let _ = shutdown_stream.shutdown(Shutdown::Both);
                }
            });
        }
        Self {
            completed,
            _cancel: child_cancel,
        }
    }

    fn disarm(self) {
        self.completed.store(true, Ordering::Release);
        drop(self);
    }
}

fn fetch_seeder(
    ctx: &Ctx,
    dial: &DialFn,
    tls_cfg: &Arc<ClientConfig>,
    seeder: &str,
    services: ServiceFlag,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    if ctx.is_done() {
        return Err("context canceled".to_string());
    }
    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);

    // Allow `http://host:port` for local unit tests; production seeders are bare
    // hostnames dialed over HTTPS port 443.
    let (use_tls, host_header, dial_addr, sni_host) =
        if let Some(rest) = seeder.strip_prefix("http://") {
            let hp = rest.trim_end_matches('/');
            let sni = split_host_port(hp).map_or(hp, |(h, _)| h).to_string();
            (false, hp.to_string(), hp.to_string(), sni)
        } else if let Some(rest) = seeder.strip_prefix("https://") {
            let hp = rest.trim_end_matches('/');
            let (sni, addr) = match split_host_port(hp) {
                Some((h, _)) => (h.to_string(), hp.to_string()),
                None => (hp.to_string(), format!("{hp}:443")),
            };
            (true, hp.to_string(), addr, sni)
        } else {
            (
                true,
                seeder.to_string(),
                format!("{seeder}:443"),
                seeder.to_string(),
            )
        };

    let stream = dial(ctx, &dial_addr).map_err(|e| format!("dial {dial_addr}: {e}"))?;
    let cancel_guard = SeederCancelGuard::new(ctx, &stream);

    let path = format!("/api/addrs?services={}", services.0);
    let req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         User-Agent: dcr-purse/0.1.0\r\n\
         Accept-Encoding: gzip\r\n\
         Connection: close\r\n\r\n"
    );

    let res = if use_tls {
        let server_name = ServerName::try_from(sni_host.clone())
            .map_err(|e| format!("invalid seeder server name {sni_host}: {e}"))?;
        let conn = ClientConnection::new(Arc::clone(tls_cfg), server_name)
            .map_err(|e| format!("tls init: {e}"))?;
        let mut tls_stream = StreamOwned::new(conn, stream);
        http_exchange(&mut tls_stream, ctx, deadline, &req)
    } else {
        let mut plain: TcpStream = stream;
        http_exchange(&mut plain, ctx, deadline, &req)
    };
    cancel_guard.disarm();
    res
}

/// Accesses the active `TcpStream` handle performing I/O so `SO_RCVTIMEO` /
/// `SO_SNDTIMEO` are applied directly to that Winsock `SOCKET` handle (on
/// Windows `WSADuplicateSocketW` / `try_clone()`, user-mode `msafd.dll`
/// timeouts are per-handle and do not propagate from a cloned control handle).
trait TimedIo: Read + Write {
    fn tcp(&self) -> &TcpStream;
}

impl TimedIo for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

impl TimedIo for StreamOwned<ClientConnection, TcpStream> {
    fn tcp(&self) -> &TcpStream {
        self.get_ref()
    }
}

fn apply_io_slice(socket: &TcpStream, ctx: &Ctx, deadline: Instant) -> Result<(), String> {
    if ctx.is_done() {
        return Err("context canceled".to_string());
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("seeder request deadline exceeded".to_string());
    }
    let slice = remaining
        .min(SEEDER_POLL_SLICE)
        .max(Duration::from_millis(1));
    let _ = socket.set_read_timeout(Some(slice));
    let _ = socket.set_write_timeout(Some(slice));
    Ok(())
}

fn http_exchange<S: TimedIo>(
    stream: &mut S,
    ctx: &Ctx,
    deadline: Instant,
    req: &str,
) -> Result<Vec<u8>, String> {
    let mut pending = req.as_bytes();
    while !pending.is_empty() {
        apply_io_slice(stream.tcp(), ctx, deadline)?;
        match stream.write(pending) {
            Ok(0) => return Err("write request: unexpected zero-byte write".to_string()),
            Ok(n) => pending = &pending[n..],
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(format!("write request: {err}")),
        }
    }
    loop {
        apply_io_slice(stream.tcp(), ctx, deadline)?;
        match stream.flush() {
            Ok(()) => break,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(format!("flush request: {err}")),
        }
    }

    // Read headers first, then read only the declared Content-Length (or until
    // chunked terminator / EOF / 64 KiB cap) under the single total deadline.
    const MAX_RAW_HTTP: usize = 65_536;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;
    let mut header_chunked = false;

    while raw.len() < MAX_RAW_HTTP {
        apply_io_slice(stream.tcp(), ctx, deadline)?;
        let to_read = MAX_RAW_HTTP.saturating_sub(raw.len()).min(buf.len());
        let n = match stream.read(&mut buf[..to_read]) {
            Ok(n) => n,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(err) => return Err(format!("read response: {err}")),
        };
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none()
            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos);
            if let Ok(head_str) = std::str::from_utf8(&raw[..pos]) {
                for line in head_str.split("\r\n").skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length")
                            && let Ok(cl) = v.trim().parse::<usize>()
                        {
                            content_len = Some(cl);
                        } else if k.eq_ignore_ascii_case("transfer-encoding")
                            && v.to_ascii_lowercase().contains("chunked")
                        {
                            header_chunked = true;
                        }
                    }
                }
            }
        }
        if let Some(he) = header_end {
            let body_start = he.saturating_add(4);
            if let Some(cl) = content_len
                && raw.len() >= body_start.saturating_add(cl)
            {
                break;
            }
            if header_chunked && chunked_body_complete(&raw[body_start..]) {
                break;
            }
        }
    }

    let header_end = header_end
        .ok_or_else(|| "malformed HTTP response (missing header terminator)".to_string())?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| "non-UTF-8 HTTP response headers".to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;
    // Phase 10 OQ5 (a): reject non-200 HTTP status codes with a warning.
    if status_code != 200 {
        return Err(format!("unexpected HTTP status {status_code}"));
    }

    let mut is_gzip = false;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-encoding") && v.to_ascii_lowercase().contains("gzip")
            {
                is_gzip = true;
            } else if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body_raw = &raw[header_end.saturating_add(4)..];
    let unchunked = if is_chunked {
        decode_chunked(body_raw)?
    } else {
        body_raw.to_vec()
    };

    if is_gzip {
        let gz = GzDecoder::new(unchunked.as_slice());
        let mut out = Vec::new();
        gz.take(MAX_SEEDER_BODY_BYTES as u64)
            .read_to_end(&mut out)
            .map_err(|e| format!("gzip decode: {e}"))?;
        Ok(out)
    } else {
        Ok(unchunked[..unchunked.len().min(MAX_SEEDER_BODY_BYTES)].to_vec())
    }
}

/// Returns `true` when `raw` holds a complete HTTP/1.1 chunked body through
/// its terminating zero-length chunk and trailer CRLF.
fn chunked_body_complete(raw: &[u8]) -> bool {
    let mut i = 0usize;
    while i < raw.len() {
        let Some(rel) = raw[i..].windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let Ok(line) = std::str::from_utf8(&raw[i..i.saturating_add(rel)]) else {
            return false;
        };
        let size_hex = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            return false;
        };
        i = i.saturating_add(rel).saturating_add(2);
        if size == 0 {
            return raw[i..].starts_with(b"\r\n") || raw[i..].windows(4).any(|w| w == b"\r\n\r\n");
        }
        let next = i.saturating_add(size).saturating_add(2);
        if next > raw.len() {
            return false;
        }
        i = next;
    }
    false
}

fn decode_chunked(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let rel = raw[i..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "truncated chunked body".to_string())?;
        let line = std::str::from_utf8(&raw[i..i.saturating_add(rel)])
            .map_err(|_| "invalid chunk size".to_string())?;
        let size_hex = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size hex: {size_hex}"))?;
        i = i.saturating_add(rel).saturating_add(2);
        if size == 0 {
            break;
        }
        let end = i.saturating_add(size);
        if end > raw.len() {
            return Err("chunk exceeds body length".to_string());
        }
        out.extend_from_slice(&raw[i..end]);
        i = end.saturating_add(2);
        if out.len() >= 65_536 {
            break;
        }
    }
    Ok(out)
}
