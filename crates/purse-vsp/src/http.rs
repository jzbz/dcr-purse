// Copyright (c) 2022-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust HTTP/1.1 + rustls client for VSP communication (Phase 9 OQ1 (a),
//! OQ6 (a)).
//!
//! Honours an optional custom [`DialFn`] (for `--proxy` / Tor), ignores
//! ambient `HTTP_PROXY`/`HTTPS_PROXY` environment variables, applies
//! cancellable connect/read timeouts, decompresses `gzip` responses via
//! `flate2`, follows up to 10 redirects, and scrubs `"votingkey"` from trace
//! dumps.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use purse_ctx::Ctx;
use purse_logging::{LogLevel, SubsystemLogger};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// Dialer callback matching `purse_wsrpc::DialFn` and `purse_config::socks`.
pub type DialFn = Arc<dyn Fn(&Ctx, &str) -> io::Result<TcpStream> + Send + Sync>;

/// Default TCP connect timeout (OQ6 (a)).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default HTTP response read/write timeout (OQ6 (a)).
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum HTTP redirect hops (matches Go `net/http` default).
const MAX_REDIRECTS: usize = 10;
/// Maximum HTTP response body accepted from a VSP (16 MiB safety bound).
const MAX_RESPONSE_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum length of a single HTTP status/header/chunk-size/trailer line.
const MAX_HTTP_LINE_BYTES: usize = 16 * 1024;
/// Maximum number of HTTP response headers accepted from a VSP.
const MAX_HTTP_HEADERS: usize = 128;
/// Maximum cumulative bytes across all HTTP response header lines.
const MAX_HTTP_HEADER_BYTES: usize = 256 * 1024;
/// Maximum number of HTTP chunked trailer lines accepted from a VSP.
const MAX_HTTP_TRAILERS: usize = 64;
/// Poll quantum while waiting on socket I/O so `Ctx` cancellation responds quickly.
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(100);

/// Parsed `http://` or `https://` URL components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Lowercase scheme (`"http"` or `"https"`).
    pub scheme: String,
    /// Hostname or IP literal (without brackets for IPv6).
    pub host: String,
    /// Explicit port, if present in the URL.
    pub explicit_port: Option<u16>,
    /// Path (and optional query) portion (may be empty for base URLs).
    pub path: String,
}

fn contains_unsafe_url_chars(s: &str) -> bool {
    s.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

fn is_non_public_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback()
                    || mapped.is_private()
                    || mapped.is_link_local()
                    || mapped.is_unspecified()
                    || mapped.is_broadcast()
                    || (mapped.octets()[0] == 100 && (mapped.octets()[1] & 0xc0) == 64);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

impl ParsedUrl {
    /// Parses an `http://` or `https://` URL.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if contains_unsafe_url_chars(trimmed) {
            return Err(format!(
                "invalid URL {raw:?}: contains whitespace or control characters"
            ));
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(format!("invalid URL {raw:?}: missing scheme"));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(format!("unsupported URL scheme {scheme_raw:?}"));
        }
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(idx) => {
                let path_part = match rest[idx..].find('#') {
                    Some(h) => &rest[idx..idx.saturating_add(h)],
                    None => &rest[idx..],
                };
                (&rest[..idx], path_part.to_string())
            }
            None => (rest, String::new()),
        };
        if authority.is_empty() {
            return Err(format!("invalid URL {raw:?}: empty host"));
        }
        if authority.contains('@') {
            return Err(format!("invalid URL {raw:?}: userinfo not allowed"));
        }
        let (host, explicit_port) = if let Some(inner) = authority.strip_prefix('[') {
            let Some(end) = inner.find(']') else {
                return Err(format!("invalid URL {raw:?}: unclosed IPv6 host"));
            };
            let h = &inner[..end];
            let after = &inner[end.saturating_add(1)..];
            let port = if after.is_empty() {
                None
            } else if let Some(p) = after.strip_prefix(':') {
                let parsed: u16 = p
                    .parse()
                    .map_err(|_| format!("invalid URL {raw:?}: invalid port {p:?}"))?;
                Some(parsed)
            } else {
                return Err(format!("invalid URL {raw:?}: unexpected authority suffix"));
            };
            (h.to_string(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            if h.contains(':') {
                return Err(format!("invalid URL {raw:?}: unbracketed IPv6 host"));
            }
            let parsed: u16 = p
                .parse()
                .map_err(|_| format!("invalid URL {raw:?}: invalid port {p:?}"))?;
            (h.to_string(), Some(parsed))
        } else {
            (authority.to_string(), None)
        };
        if host.is_empty() {
            return Err(format!("invalid URL {raw:?}: empty host"));
        }
        Ok(Self {
            scheme,
            host,
            explicit_port,
            path,
        })
    }

    /// Returns the effective TCP port (`80` for http, `443` for https when omitted).
    #[must_use]
    pub fn port(&self) -> u16 {
        self.explicit_port
            .unwrap_or_else(|| if self.scheme == "https" { 443 } else { 80 })
    }

    /// Returns the `host:port` dial string (bracketing IPv6 literals).
    #[must_use]
    pub fn dial_addr(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port())
        } else {
            format!("{}:{}", self.host, self.port())
        }
    }

    /// Returns the HTTP `Host` header value (omitting default port unless explicit).
    #[must_use]
    pub fn host_header(&self) -> String {
        let host_fmt = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.explicit_port {
            Some(p) => format!("{host_fmt}:{p}"),
            None => host_fmt,
        }
    }

    /// Canonical string form matching Go's `url.Parse(raw).String()` (OQ5 (a)).
    #[must_use]
    pub fn canonical_string(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host_header(), self.path)
    }

    /// Returns the HTTP request target path (defaulting to `"/"` when empty).
    #[must_use]
    pub fn request_target(&self) -> &str {
        if self.path.is_empty() {
            "/"
        } else {
            &self.path
        }
    }

    /// Returns whether two URLs share the same scheme, host (case-insensitive),
    /// and effective port.
    #[must_use]
    pub fn same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host.eq_ignore_ascii_case(&other.host)
            && self.port() == other.port()
    }

    /// Resolves a redirect `Location` header relative to this URL.
    pub fn resolve_redirect(&self, location: &str) -> Result<Self, String> {
        let loc = location.trim();
        if contains_unsafe_url_chars(loc) {
            return Err(format!(
                "invalid redirect {location:?}: contains whitespace or control characters"
            ));
        }
        if loc
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || loc
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            return Self::parse(loc);
        }
        if loc.starts_with("//") {
            return Self::parse(&format!("{}:{loc}", self.scheme));
        }
        let loc_no_frag = match loc.find('#') {
            Some(h) => &loc[..h],
            None => loc,
        };
        if loc_no_frag.starts_with('/') {
            return Ok(Self {
                scheme: self.scheme.clone(),
                host: self.host.clone(),
                explicit_port: self.explicit_port,
                path: loc_no_frag.to_string(),
            });
        }
        let base_dir = match self.path.rfind('/') {
            Some(i) => &self.path[..=i],
            None => "/",
        };
        Ok(Self {
            scheme: self.scheme.clone(),
            host: self.host.clone(),
            explicit_port: self.explicit_port,
            path: format!("{base_dir}{loc_no_frag}"),
        })
    }
}

/// Normalizes a VSP base URL identically to Go `url.Parse(raw).String()`.
pub fn normalize_vsp_url(raw: &str) -> Result<String, String> {
    ParsedUrl::parse(raw).map(|u| u.canonical_string())
}

/// Raw HTTP response returned by [`execute_http`].
#[derive(Clone, Debug)]
pub(crate) struct RawHttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Configuration for [`execute_http`].
pub(crate) struct HttpRequestOptions<'a> {
    pub base_url_for_log: &'a str,
    pub method: &'static str,
    pub full_url: &'a str,
    pub body: Option<&'a [u8]>,
    pub client_signature_b64: Option<&'a str>,
    pub dialer: Option<&'a DialFn>,
    pub tls_config: Arc<ClientConfig>,
    pub connect_timeout: Duration,
    pub io_timeout: Duration,
    pub log: Option<&'a SubsystemLogger>,
}

/// Builds a `rustls::ClientConfig` backed by `dcroxide-tlscrypto` and Mozilla
/// `webpki-roots`, optionally augmented with extra PEM CA roots (for tests).
pub(crate) fn build_tls_client_config(
    extra_ca_pem: Option<&[u8]>,
) -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = extra_ca_pem {
        for item in CertificateDer::pem_slice_iter(pem) {
            let cert = item.map_err(|e| format!("parse extra VSP CA PEM: {e}"))?;
            roots
                .add(cert)
                .map_err(|e| format!("add extra VSP CA cert: {e}"))?;
        }
    }
    let provider = Arc::new(dcroxide_tlscrypto::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| format!("configure VSP TLS versions: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Scrubs every occurrence of `"<field>" : "..."` (case-insensitive key name,
/// optional JSON whitespace around `:`) from a JSON payload string.
fn redact_json_field(text: &str, field: &str) -> String {
    let bytes = text.as_bytes();
    let field_len = field.len();
    let mut out = String::new();
    let mut copy_from = 0usize;
    let mut i = 0usize;
    let mut matched = false;

    while i < bytes.len() {
        if bytes[i] == b'"' {
            let key_start = i.saturating_add(1);
            let key_end = key_start.saturating_add(field_len);
            if key_end < bytes.len()
                && bytes[key_end] == b'"'
                && text.is_char_boundary(key_start)
                && text.is_char_boundary(key_end)
                && text[key_start..key_end].eq_ignore_ascii_case(field)
            {
                let mut j = key_end.saturating_add(1);
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j = j.saturating_add(1);
                }
                if j < bytes.len() && bytes[j] == b':' {
                    j = j.saturating_add(1);
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j = j.saturating_add(1);
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        let val_start = j.saturating_add(1);
                        if !matched {
                            out.reserve(text.len());
                            matched = true;
                        }
                        out.push_str(&text[copy_from..val_start]);
                        out.push_str("<REDACTED>");
                        let after_val = &text[val_start..];
                        let mut escaped = false;
                        let mut end_rel = after_val.len();
                        for (off, ch) in after_val.char_indices() {
                            if escaped {
                                escaped = false;
                                continue;
                            }
                            if ch == '\\' {
                                escaped = true;
                                continue;
                            }
                            if ch == '"' {
                                end_rel = off;
                                break;
                            }
                        }
                        let val_end = val_start.saturating_add(end_rel);
                        copy_from = val_end;
                        i = val_end.saturating_add(1);
                        continue;
                    }
                }
            }
        }
        i = i.saturating_add(1);
    }
    if !matched {
        return text.to_string();
    }
    out.push_str(&text[copy_from..]);
    out
}

/// Scrubs `"votingkey":"..."` from a request body prior to trace logging (OQ6 (a)).
#[must_use]
pub(crate) fn redact_voting_key(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    redact_json_field(&text, "votingkey")
}

/// Scrubs echoed `"request":"..."` (which may embed `"votingkey"` on `payfee`)
/// and any `"votingkey":"..."` fields from a VSP response body before trace logging.
#[must_use]
pub(crate) fn redact_response_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let scrubbed_req = redact_json_field(&text, "request");
    redact_json_field(&scrubbed_req, "votingkey")
}

/// Executes a single HTTP/1.1 request (following up to 10 redirects).
pub(crate) fn execute_http(
    ctx: &Ctx,
    opts: &HttpRequestOptions<'_>,
) -> Result<RawHttpResponse, io::Error> {
    let initial_url = ParsedUrl::parse(opts.full_url)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let initial_is_non_public = is_non_public_host(&initial_url.host);
    let mut cur_url = initial_url;
    let mut cur_method = opts.method;
    let mut cur_body = opts.body;
    let mut cur_sig = opts.client_signature_b64;

    for hop in 0..=MAX_REDIRECTS {
        if ctx.is_done() {
            return Err(io::Error::other("context canceled"));
        }
        let resp = execute_single_hop(ctx, &cur_url, cur_method, cur_body, cur_sig, opts)?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp.headers.get("location")
        {
            if hop == MAX_REDIRECTS {
                return Err(io::Error::other("stopped after 10 redirects"));
            }
            let next_url = cur_url
                .resolve_redirect(loc)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if cur_url.scheme == "https" && next_url.scheme != "https" {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing HTTPS to HTTP redirect downgrade",
                ));
            }
            if !initial_is_non_public && is_non_public_host(&next_url.host) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing redirect to loopback or private address",
                ));
            }
            let cross_origin = !cur_url.same_origin(&next_url);
            if resp.status == 303
                || ((resp.status == 301 || resp.status == 302) && cur_method == "POST")
            {
                cur_method = "GET";
                cur_body = None;
                cur_sig = None;
            } else if cross_origin && (cur_body.is_some() || cur_sig.is_some()) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "refusing cross-origin redirect with sensitive request body or signature",
                ));
            }
            cur_url = next_url;
            continue;
        }
        return Ok(resp);
    }

    Err(io::Error::other("stopped after 10 redirects"))
}

fn execute_single_hop(
    ctx: &Ctx,
    url: &ParsedUrl,
    method: &'static str,
    body: Option<&[u8]>,
    client_sig: Option<&str>,
    opts: &HttpRequestOptions<'_>,
) -> Result<RawHttpResponse, io::Error> {
    let dial_addr = url.dial_addr();
    let tcp = dial_tcp(ctx, &dial_addr, opts.dialer, opts.connect_timeout)?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(CANCEL_POLL_SLICE));
    let _ = tcp.set_write_timeout(Some(opts.io_timeout));

    let mut req_head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: dcr-purse/0.1.0\r\nAccept-Encoding: gzip\r\nConnection: close\r\n",
        url.request_target(),
        url.host_header()
    );
    if let Some(sig) = client_sig {
        req_head.push_str(&format!("VSP-Client-Signature: {sig}\r\n"));
    }
    if let Some(b) = body {
        req_head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req_head.push_str("\r\n");

    if let Some(log) = opts.log
        && log.level() == LogLevel::Trace
    {
        let body_dump = body.map(redact_voting_key).unwrap_or_default();
        log.trace(&format!(
            "Request to {}\n{req_head}{body_dump}\n",
            opts.base_url_for_log
        ));
    }

    let deadline = Instant::now()
        .checked_add(opts.io_timeout)
        .unwrap_or_else(Instant::now);
    let raw_resp = if url.scheme == "https" {
        let server_name = ServerName::try_from(url.host.clone()).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid TLS host: {e}"),
            )
        })?;
        let conn = ClientConnection::new(Arc::clone(&opts.tls_config), server_name)
            .map_err(|e| io::Error::other(format!("TLS init: {e}")))?;
        let mut tls_stream = StreamOwned::new(conn, tcp);
        write_and_read(ctx, &mut tls_stream, req_head.as_bytes(), body, deadline)?
    } else {
        let mut plain = tcp;
        write_and_read(ctx, &mut plain, req_head.as_bytes(), body, deadline)?
    };

    if let Some(log) = opts.log
        && log.level() == LogLevel::Trace
    {
        let body_str = redact_response_body(&raw_resp.body);
        log.trace(&format!(
            "Response from {}\nHTTP/1.1 {}\n{body_str}\n",
            opts.base_url_for_log, raw_resp.status
        ));
    }

    Ok(raw_resp)
}

fn dial_tcp(
    ctx: &Ctx,
    addr: &str,
    dialer: Option<&DialFn>,
    timeout: Duration,
) -> Result<TcpStream, io::Error> {
    if let Some(d) = dialer {
        return d(ctx, addr);
    }
    let addrs: Vec<_> = addr.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no addresses resolved for {addr}"),
        ));
    }
    let mut last_err = None;
    let per_addr = timeout
        .checked_div(u32::try_from(addrs.len()).unwrap_or(1).max(1))
        .unwrap_or(timeout)
        .max(Duration::from_secs(1));
    for sock in addrs {
        if ctx.is_done() {
            return Err(io::Error::other("context canceled"));
        }
        match TcpStream::connect_timeout(&sock, per_addr) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("connect failed")))
}

/// Wrapper around a stream whose `Read` impl checks `ctx` cancellation and
/// `deadline` between short socket read slices.
///
/// Cancellation MUST NOT return `io::ErrorKind::Interrupted` because std's
/// `BufRead::read_line`, `Read::read_exact`, and `Read::read_to_end` ignore
/// `Interrupted` and retry indefinitely.
struct CancellableReader<'a, R: Read> {
    inner: &'a mut R,
    ctx: &'a Ctx,
    deadline: Instant,
}

impl<R: Read> Read for CancellableReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.ctx.is_done() {
                return Err(io::Error::other("context canceled"));
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "http response timeout",
                ));
            }
            match self.inner.read(buf) {
                Ok(n) => return Ok(n),
                Err(ref e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Reads a single `\n`-terminated line up to `max_bytes` from `reader`.
///
/// Returns `Ok(None)` on clean EOF before reading any bytes, or
/// `io::ErrorKind::InvalidData` if the line exceeds `max_bytes` or is not valid UTF-8.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, io::Error> {
    let mut buf = Vec::new();
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let (take, done) = match avail.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos.saturating_add(1), true),
            None => (avail.len(), false),
        };
        if buf.len().saturating_add(take) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HTTP line exceeds {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(&avail[..take]);
        reader.consume(take);
        if done {
            break;
        }
    }
    String::from_utf8(buf).map(Some).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "HTTP line contains invalid UTF-8",
        )
    })
}

fn write_and_read<S: Read + Write>(
    ctx: &Ctx,
    stream: &mut S,
    head: &[u8],
    body: Option<&[u8]>,
    deadline: Instant,
) -> Result<RawHttpResponse, io::Error> {
    write_all_cancellable(ctx, stream, head, deadline)?;
    if let Some(b) = body {
        write_all_cancellable(ctx, stream, b, deadline)?;
    }
    stream.flush()?;

    let mut reader = BufReader::new(CancellableReader {
        inner: stream,
        ctx,
        deadline,
    });

    // Status line: HTTP/1.x <code> <reason>
    let Some(status_line) = read_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES)? else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "EOF reading HTTP status line",
        ));
    };
    let status = parse_status_code(&status_line)?;

    // Headers
    let mut headers = HashMap::new();
    let mut header_count: usize = 0;
    let mut header_bytes: usize = 0;
    while let Some(line) = read_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES)? {
        header_bytes = header_bytes.saturating_add(line.len());
        if header_bytes > MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response headers exceed total byte limit",
            ));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        header_count = header_count.saturating_add(1);
        if header_count > MAX_HTTP_HEADERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response exceeds header count limit",
            ));
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            headers.entry(key).or_insert(val);
        }
    }

    // Body
    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let content_len: Option<usize> = headers
        .get("content-length")
        .and_then(|v| v.trim().parse::<usize>().ok());

    let raw_body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else if let Some(len) = content_len {
        if len > MAX_RESPONSE_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HTTP response body too large ({len} bytes)"),
            ));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf)?;
        buf
    } else {
        let mut buf = Vec::new();
        let mut limited = reader.take(u64::try_from(MAX_RESPONSE_BODY_BYTES).unwrap_or(u64::MAX));
        limited.read_to_end(&mut buf)?;
        buf
    };

    let is_gzip = headers
        .get("content-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
    let body = if is_gzip && !raw_body.is_empty() {
        let dec = GzDecoder::new(raw_body.as_slice());
        let mut out = Vec::new();
        dec.take(u64::try_from(MAX_RESPONSE_BODY_BYTES).unwrap_or(u64::MAX))
            .read_to_end(&mut out)?;
        out
    } else {
        raw_body
    };

    Ok(RawHttpResponse {
        status,
        headers,
        body,
    })
}

fn write_all_cancellable<W: Write>(
    ctx: &Ctx,
    stream: &mut W,
    mut buf: &[u8],
    deadline: Instant,
) -> Result<(), io::Error> {
    while !buf.is_empty() {
        if ctx.is_done() {
            return Err(io::Error::other("context canceled"));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "http write timeout",
            ));
        }
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "write zero during HTTP request",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(ref e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn parse_status_code(line: &str) -> Result<u16, io::Error> {
    let mut parts = line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed HTTP response line: {line:?}"),
        ));
    }
    let code_str = parts.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing HTTP status code: {line:?}"),
        )
    })?;
    code_str.parse::<u16>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid HTTP status code: {code_str:?}"),
        )
    })
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, io::Error> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_line_bounded(reader, MAX_HTTP_LINE_BYTES)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF in chunked body",
            ));
        };
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid chunk length: {size_hex:?}"),
            )
        })?;
        if chunk_len == 0 {
            // Drain trailer lines through the blank line.
            let mut trailer_count: usize = 0;
            while let Some(trailer) = read_line_bounded(reader, MAX_HTTP_LINE_BYTES)? {
                if trailer == "\r\n" || trailer == "\n" {
                    break;
                }
                trailer_count = trailer_count.saturating_add(1);
                if trailer_count > MAX_HTTP_TRAILERS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "chunked HTTP response exceeds trailer limit",
                    ));
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_RESPONSE_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked HTTP response exceeds size limit",
            ));
        }
        let start = out.len();
        out.resize(start.saturating_add(chunk_len), 0);
        reader.read_exact(&mut out[start..])?;
        // Consume trailing CRLF after chunk payload.
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_voting_key_scrubs_wif_only() {
        let raw = br#"{"timestamp":1,"tickethash":"aa","feetx":"bb","votingkey":"PtSecretWIF123","votechoices":{}}"#;
        let scrubbed = redact_voting_key(raw);
        assert!(!scrubbed.contains("PtSecretWIF123"));
        assert!(scrubbed.contains("\"votingkey\":\"<REDACTED>\""));
        assert!(scrubbed.contains("\"tickethash\":\"aa\""));
    }

    #[test]
    fn redact_response_body_scrubs_echoed_payfee_request() {
        let raw = br#"{"timestamp":1,"request":"{\"tickethash\":\"aa\",\"votingkey\":\"PtSecretWIF123\"}","signature":"sig"}"#;
        let scrubbed = redact_response_body(raw);
        assert!(!scrubbed.contains("PtSecretWIF123"));
        assert!(scrubbed.contains("\"request\":\"<REDACTED>\""));
        assert!(scrubbed.contains("\"signature\":\"sig\""));
    }

    #[test]
    fn read_line_bounded_rejects_unbounded_line() {
        let long = vec![b'A'; MAX_HTTP_LINE_BYTES + 128];
        let mut reader = BufReader::new(long.as_slice());
        let err = read_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn parsed_url_ipv6_and_redirects() {
        let u = ParsedUrl::parse("HTTPS://[::1]:8443/vsp").unwrap();
        assert_eq!(u.canonical_string(), "https://[::1]:8443/vsp");
        assert_eq!(u.dial_addr(), "[::1]:8443");
        let r = u.resolve_redirect("/api/v3/vspinfo").unwrap();
        assert_eq!(r.canonical_string(), "https://[::1]:8443/api/v3/vspinfo");

        // Case-insensitive redirect scheme.
        let r2 = u
            .resolve_redirect("HTTPS://vsp.example.com/api/v3/vspinfo")
            .unwrap();
        assert_eq!(
            r2.canonical_string(),
            "https://vsp.example.com/api/v3/vspinfo"
        );

        // Reject CRLF, whitespace, and userinfo injection.
        assert!(ParsedUrl::parse("https://vsp.example.com/a\r\nX-Bad: 1").is_err());
        assert!(ParsedUrl::parse("https://user@vsp.example.com/a").is_err());
        assert!(u.resolve_redirect("/ok\r\nInjected: yes").is_err());
    }

    #[test]
    fn redact_response_body_handles_whitespace_and_case() {
        let raw = br#"{ "Request" : "{\"VotingKey\" : \"PtSecretWIF123\"}" , "votingkey" : "PtSecret2" }"#;
        let scrubbed = redact_response_body(raw);
        assert!(!scrubbed.contains("PtSecretWIF123"));
        assert!(!scrubbed.contains("PtSecret2"));
        assert!(scrubbed.contains("<REDACTED>"));
    }

    #[test]
    fn non_public_host_detects_loopback_and_rfc1918() {
        assert!(is_non_public_host("localhost"));
        assert!(is_non_public_host("127.0.0.1"));
        assert!(is_non_public_host("::1"));
        assert!(is_non_public_host("10.0.0.1"));
        assert!(is_non_public_host("192.168.1.1"));
        assert!(is_non_public_host("169.254.169.254"));
        assert!(is_non_public_host("fc00::1"));
        assert!(is_non_public_host("::ffff:127.0.0.1"));
        assert!(!is_non_public_host("vsp.example.com"));
        assert!(!is_non_public_host("8.8.8.8"));
    }

    #[test]
    fn execute_http_cancel_during_response_returns_promptly_without_spinning() {
        use std::net::TcpListener;
        use std::sync::mpsc;

        let lis = TcpListener::bind("127.0.0.1:0").expect("bind mock vsp");
        let addr = lis.local_addr().expect("local addr");
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = lis.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                // Hold the connection open without sending any response bytes.
                let _ = done_rx.recv_timeout(Duration::from_secs(5));
            }
        });

        let (ctx, cancel) = Ctx::background().with_cancel();
        let tls_config = build_tls_client_config(None).expect("tls config");
        let base_url = format!("http://{addr}");
        let full_url = format!("{base_url}/api/v3/vspinfo");
        let (res_tx, res_rx) = mpsc::channel();
        let client_handle = std::thread::spawn(move || {
            let opts = HttpRequestOptions {
                base_url_for_log: &base_url,
                method: "GET",
                full_url: &full_url,
                body: None,
                client_signature_b64: None,
                dialer: None,
                tls_config,
                connect_timeout: Duration::from_secs(5),
                io_timeout: Duration::from_secs(10),
                log: None,
            };
            let _ = res_tx.send(execute_http(&ctx, &opts));
        });

        std::thread::sleep(Duration::from_millis(150));
        cancel.cancel();

        let res = res_rx.recv_timeout(Duration::from_secs(2));
        let _ = done_tx.send(());
        let _ = server_handle.join();

        let outcome = res.expect(
            "execute_http must return promptly after ctx cancellation instead of spinning on ErrorKind::Interrupted",
        );
        let _ = client_handle.join();
        let err = outcome.expect_err("canceled request must return error");
        assert!(
            err.to_string().contains("context canceled"),
            "expected 'context canceled' error, got: {err:?}"
        );
        assert_ne!(
            err.kind(),
            io::ErrorKind::Interrupted,
            "cancellation error must not use ErrorKind::Interrupted"
        );
    }
}
