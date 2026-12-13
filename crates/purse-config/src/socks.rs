// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust SOCKS5 proxy dialer with RFC 1929 authentication, Tor stream
//! isolation (`--torisolation`), circuit pool cap (`--circuitlimit`), and
//! private-network bypass (`config.go:668-737`, spec 21 §5.2 step 21).
//!
//! Produces a [`purse_wsrpc::DialFn`] directly so `dcr-purse` can wire proxy
//! dialing into `purse-rpcsync` / `purse-wsrpc` (and Phase 10 SPV / Phase 9
//! VSP HTTP clients).

#![allow(clippy::arithmetic_side_effects)]

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use purse_ctx::Ctx;
use purse_wsrpc::DialFn;

use crate::gostd::split_host_port;

const SOCKS5_VERSION: u8 = 5;
const AUTH_NONE: u8 = 0;
const AUTH_USER_PASS: u8 = 2;
const AUTH_NO_ACCEPTABLE: u8 = 0xff;
const CMD_CONNECT: u8 = 1;
const ATYP_IPV4: u8 = 1;
const ATYP_DOMAIN: u8 = 3;
const ATYP_IPV6: u8 = 4;

/// Default SOCKS5 handshake timeout when the caller context has no tighter
/// deadline.
const DEFAULT_DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// SOCKS5 proxy configuration (mirrors `decred/go-socks` `socks.Proxy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocksProxy {
    /// Proxy `host:port` (e.g. `127.0.0.1:9050`).
    pub addr: String,
    /// Optional RFC 1929 username.
    pub username: String,
    /// Optional RFC 1929 password.
    pub password: String,
    /// Randomize username/password per connection for Tor stream isolation.
    pub tor_isolation: bool,
    /// Maximum concurrent Tor circuits when `tor_isolation` is enabled
    /// (`--circuitlimit`, default 32). `0` disables the cap.
    pub circuit_limit: u32,
}

/// Bounded concurrency gate mirroring `socks.NewPool(proxy, circuitLimit)` for
/// `--torisolation`.
#[derive(Debug)]
struct CircuitPool {
    limit: u32,
    state: Mutex<u32>,
    cv: Condvar,
}

impl CircuitPool {
    fn new(limit: u32) -> Self {
        Self {
            limit,
            state: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self, ctx: &Ctx) -> io::Result<CircuitPermit<'_>> {
        if self.limit == 0 {
            return Ok(CircuitPermit { pool: None });
        }
        let mut active = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active >= self.limit {
            if ctx.is_done() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "context canceled",
                ));
            }
            let (guard, _) = self
                .cv
                .wait_timeout(active, Duration::from_millis(25))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active = guard;
        }
        *active += 1;
        Ok(CircuitPermit { pool: Some(self) })
    }
}

struct CircuitPermit<'a> {
    pool: Option<&'a CircuitPool>,
}

impl Drop for CircuitPermit<'_> {
    fn drop(&mut self) {
        if let Some(pool) = self.pool {
            let mut active = pool
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *active = active.saturating_sub(1);
            pool.cv.notify_one();
        }
    }
}

/// Returns `true` if `address` targets `localhost` or one of `dcrwallet`'s
/// six private-network bypass CIDRs (`config.go:675-689`, spec 21 §5.2 step 21):
/// `127.0.0.0/8`, `::1/128`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`,
/// `fc00::/7`.
#[must_use]
pub fn bypasses_proxy(address: &str) -> bool {
    let host = match split_host_port(address) {
        Ok((h, _)) => h,
        Err(_) => address,
    };
    if host == "localhost" {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_private_v4(v4);
            }
            is_private_v6(v6)
        }
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
    o[0] == 127
        || o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    // ::1/128 or fc00::/7 (RFC 4193)
    ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00
}

/// Builds a [`DialFn`] matching `dcrwallet`'s `cfg.dial` (direct dial when
/// `proxy` is `None`, or SOCKS5 with private-network bypass when `Some`).
#[must_use]
pub fn build_dial_fn(proxy: Option<SocksProxy>) -> DialFn {
    match proxy {
        None => Arc::new(direct_dial),
        Some(cfg) => {
            let pool = cfg
                .tor_isolation
                .then(|| Arc::new(CircuitPool::new(cfg.circuit_limit)));
            Arc::new(move |ctx: &Ctx, address: &str| {
                if bypasses_proxy(address) {
                    return direct_dial(ctx, address);
                }
                let _permit = match &pool {
                    Some(p) => Some(p.acquire(ctx)?),
                    None => None,
                };
                socks5_connect(ctx, &cfg, address)
                    .map_err(|e| io::Error::new(e.kind(), format!("proxy dial tcp {address}: {e}")))
            })
        }
    }
}

/// Plain TCP dial honoring context cancellation.
pub fn direct_dial(ctx: &Ctx, address: &str) -> io::Result<TcpStream> {
    if ctx.is_done() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "context canceled",
        ));
    }
    let addrs: Vec<SocketAddr> = address.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no addresses found for {address}"),
        ));
    }
    let mut last_err = None;
    for addr in addrs {
        if ctx.is_done() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "context canceled",
            ));
        }
        match TcpStream::connect_timeout(&addr, DEFAULT_DIAL_TIMEOUT) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("dial failed")))
}

/// Performs a SOCKS5 CONNECT handshake to `target` via `proxy`.
pub fn socks5_connect(ctx: &Ctx, proxy: &SocksProxy, target: &str) -> io::Result<TcpStream> {
    let (host, port_str) =
        split_host_port(target).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let port: u16 = port_str.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid port {port_str}"),
        )
    })?;

    let deadline = Instant::now() + DEFAULT_DIAL_TIMEOUT;
    let mut stream = direct_dial(ctx, &proxy.addr)?;

    let (auth_user, auth_pass) = if proxy.tor_isolation {
        random_tor_credentials()?
    } else {
        (proxy.username.clone(), proxy.password.clone())
    };
    let use_auth = !auth_user.is_empty() || !auth_pass.is_empty();

    // 1. Greeting: VER, NMETHODS, METHODS...
    let mut greeting = Vec::with_capacity(4);
    greeting.push(SOCKS5_VERSION);
    if use_auth {
        greeting.push(2);
        greeting.push(AUTH_NONE);
        greeting.push(AUTH_USER_PASS);
    } else {
        greeting.push(1);
        greeting.push(AUTH_NONE);
    }
    write_all_deadline(&mut stream, &greeting, deadline)?;

    let mut method_resp = [0u8; 2];
    read_exact_deadline(&mut stream, &mut method_resp, deadline)?;
    if method_resp[0] != SOCKS5_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid proxy response",
        ));
    }
    match method_resp[1] {
        AUTH_NONE => {}
        AUTH_USER_PASS => {
            if !use_auth {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "no acceptable authentication method",
                ));
            }
            let u = auth_user.as_bytes();
            let p = auth_pass.as_bytes();
            if u.len() > 255 || p.len() > 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "proxy credentials exceed 255 bytes",
                ));
            }
            let mut auth_req = Vec::with_capacity(3 + u.len() + p.len());
            auth_req.push(1); // RFC 1929 subnegotiation version
            auth_req.push(u.len() as u8);
            auth_req.extend_from_slice(u);
            auth_req.push(p.len() as u8);
            auth_req.extend_from_slice(p);
            write_all_deadline(&mut stream, &auth_req, deadline)?;

            let mut auth_resp = [0u8; 2];
            read_exact_deadline(&mut stream, &mut auth_resp, deadline)?;
            if auth_resp[0] != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid proxy response",
                ));
            }
            if auth_resp[1] != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "authentication failed",
                ));
            }
        }
        AUTH_NO_ACCEPTABLE => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "no acceptable authentication method",
            ));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid proxy response",
            ));
        }
    }

    // 2. CONNECT request: VER, CMD, RSV, ATYP, DST.ADDR, DST.PORT
    let mut req = Vec::with_capacity(7 + host.len());
    req.push(SOCKS5_VERSION);
    req.push(CMD_CONNECT);
    req.push(0);
    if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(ATYP_IPV4);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(ATYP_IPV6);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        let hb = host.as_bytes();
        if hb.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination hostname exceeds 255 bytes",
            ));
        }
        req.push(ATYP_DOMAIN);
        req.push(hb.len() as u8);
        req.extend_from_slice(hb);
    }
    req.extend_from_slice(&port.to_be_bytes());
    write_all_deadline(&mut stream, &req, deadline)?;

    // 3. CONNECT reply: VER, REP, RSV, ATYP, BND.ADDR, BND.PORT
    let mut hdr = [0u8; 4];
    read_exact_deadline(&mut stream, &mut hdr, deadline)?;
    if hdr[0] != SOCKS5_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid proxy response",
        ));
    }
    if hdr[1] != 0 {
        return Err(io::Error::other(socks5_reply_error(hdr[1])));
    }
    match hdr[3] {
        ATYP_IPV4 => {
            let mut skip = [0u8; 6];
            read_exact_deadline(&mut stream, &mut skip, deadline)?;
        }
        ATYP_IPV6 => {
            let mut skip = [0u8; 18];
            read_exact_deadline(&mut stream, &mut skip, deadline)?;
        }
        ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            read_exact_deadline(&mut stream, &mut len, deadline)?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            read_exact_deadline(&mut stream, &mut skip, deadline)?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid proxy response",
            ));
        }
    }

    // Clear handshake deadlines before handing the stream back to callers.
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    Ok(stream)
}

fn random_tor_credentials() -> io::Result<(String, String)> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(format!("getrandom failed: {e}")))?;
    let hex = |slice: &[u8]| -> String {
        let mut s = String::with_capacity(slice.len() * 2);
        for b in slice {
            s.push_str(&format!("{b:02x}"));
        }
        s
    };
    Ok((hex(&bytes[..8]), hex(&bytes[8..])))
}

fn arm_timeout(stream: &TcpStream, deadline: Instant) -> io::Result<()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "proxy handshake timed out",
        ));
    }
    let rem = deadline - now;
    stream.set_read_timeout(Some(rem))?;
    stream.set_write_timeout(Some(rem))?;
    Ok(())
}

fn write_all_deadline(stream: &mut TcpStream, mut buf: &[u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        arm_timeout(stream, deadline)?;
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "write: connection closed",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_exact_deadline(
    stream: &mut TcpStream,
    mut buf: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        arm_timeout(stream, deadline)?;
        match stream.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                ));
            }
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn socks5_reply_error(code: u8) -> &'static str {
    match code {
        1 => "general SOCKS server failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown SOCKS5 error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn bypasses_private_and_localhost_only() {
        assert!(bypasses_proxy("localhost:9109"));
        assert!(bypasses_proxy("127.0.0.1:9109"));
        assert!(bypasses_proxy("127.1.2.3:9109"));
        assert!(bypasses_proxy("[::1]:9109"));
        assert!(bypasses_proxy("10.0.0.5:9109"));
        assert!(bypasses_proxy("172.16.0.1:9109"));
        assert!(bypasses_proxy("172.31.255.255:9109"));
        assert!(!bypasses_proxy("172.32.0.1:9109"));
        assert!(bypasses_proxy("192.168.1.1:9109"));
        assert!(bypasses_proxy("[fd00::1]:9109"));
        assert!(!bypasses_proxy("8.8.8.8:9109"));
        assert!(!bypasses_proxy("example.com:9109"));
    }

    #[test]
    fn socks5_handshake_with_user_pass_and_domain() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut greet = [0u8; 4];
            conn.read_exact(&mut greet).unwrap();
            assert_eq!(greet, [5, 2, 0, 2]);
            conn.write_all(&[5, 2]).unwrap();

            // RFC 1929 auth
            let mut ver_ulen = [0u8; 2];
            conn.read_exact(&mut ver_ulen).unwrap();
            assert_eq!(ver_ulen[0], 1);
            let mut u = vec![0u8; usize::from(ver_ulen[1])];
            conn.read_exact(&mut u).unwrap();
            assert_eq!(u, b"alice");
            let mut plen = [0u8; 1];
            conn.read_exact(&mut plen).unwrap();
            let mut p = vec![0u8; usize::from(plen[0])];
            conn.read_exact(&mut p).unwrap();
            assert_eq!(p, b"secret");
            conn.write_all(&[1, 0]).unwrap();

            // CONNECT example.com:9109
            let mut hdr = [0u8; 5];
            conn.read_exact(&mut hdr).unwrap();
            assert_eq!(&hdr[..4], &[5, 1, 0, 3]);
            let mut host = vec![0u8; usize::from(hdr[4])];
            conn.read_exact(&mut host).unwrap();
            assert_eq!(host, b"example.com");
            let mut port = [0u8; 2];
            conn.read_exact(&mut port).unwrap();
            assert_eq!(u16::from_be_bytes(port), 9109);

            // Success reply (IPv4 0.0.0.0:0)
            conn.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
            conn.write_all(b"pong").unwrap();
        });

        let proxy = SocksProxy {
            addr: proxy_addr.to_string(),
            username: "alice".to_string(),
            password: "secret".to_string(),
            tor_isolation: false,
            circuit_limit: 32,
        };
        let dial = build_dial_fn(Some(proxy));
        let mut stream = dial(&Ctx::background(), "example.com:9109").unwrap();
        assert!(
            stream.nodelay().unwrap(),
            "SOCKS5 stream must enable TCP_NODELAY"
        );
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
        server.join().unwrap();
    }
}
