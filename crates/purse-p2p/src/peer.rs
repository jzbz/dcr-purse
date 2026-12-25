// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Protocol-11 P2P client (`LocalPeer` & `RemotePeer`), mirroring `p2p/peering.go`
//! (spec 14 §2–§4, ADR-0008 OS threads, Phase 10 OQ1–OQ8).

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, after, bounded, never, select, unbounded};
use dcroxide_addrmgr::NetAddress as AddrMgrNetAddress;
use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_connmgr::DynamicBanScore;
use dcroxide_crypto::rand::Prng;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_wire::{
    BlockHeader, BlockLocator, CurrencyNet, InvType, InvVect, MAX_BLOCK_HEADERS_PER_MSG,
    MAX_INV_PER_MSG, MESSAGE_HEADER_SIZE, Message, MsgBlock, MsgCFilterV2, MsgCFiltersV2,
    MsgGetCFilterV2, MsgGetCFsV2, MsgGetData, MsgGetHeaders, MsgGetInitState, MsgHeaders,
    MsgInitState, MsgInv, MsgMiningState, MsgPing, MsgPong, MsgTx, ServiceFlag, read_message,
    read_message_header, write_message,
};
use purse_ctx::{Cancel, Ctx};
use purse_errors::{AnyError, Error, Kind, Op};
use purse_logging::{LogLevel, SubsystemLogger};

fn ctx_done(ctx: &Ctx) -> Receiver<()> {
    ctx.done_rx().unwrap_or_else(never)
}

fn err_kind(kind: Kind, msg: impl Into<String>) -> AnyError {
    AnyError::from(Error::from_parts(
        Op::from(""),
        kind,
        Some(AnyError::new(msg.into())),
    ))
}

fn err_op(op: impl Into<String>, kind: Kind, msg: impl Into<String>) -> AnyError {
    AnyError::from(Error::from_parts(
        Op::from(op.into()),
        kind,
        Some(AnyError::new(msg.into())),
    ))
}

use crate::addrbook::{AddrBook, net_addr_from_ip_port};
use crate::lru::LruCache;
use crate::seeder::{SEEDER_TIMEOUT, seed_peers_with_timeout, seeders_for_net, split_host_port};
use crate::version::{
    BAN_THRESHOLD, INV_LRU_SIZE, MAX_INV_TRICKLE, MIN_INV_TRICKLE, MIN_PVER, MIX_PVER,
    PING_INTERVAL, PONG_TIMEOUT, PVER, STALL_TIMEOUT, build_version_msg, default_user_agent,
    wire_bytes_to_ip,
};

/// Pluggable TCP dialer callback (identical signature to `purse_wsrpc::DialFn`
/// so `purse_config::SocksDialer` plugs in directly).
pub type DialFn = Arc<dyn Fn(&Ctx, &str) -> io::Result<TcpStream> + Send + Sync>;

/// Disconnect reason substituted when `disconnect(None)` is called
/// (`p2p/peering.go:721`).
pub const ERR_DISCONNECTED: &str = "peer has been disconnected";

/// Error text returned when a peer answers `notfound` for a requested tx or
/// mix message (`p2p/peering.go:1567`).
pub const ERR_NOT_FOUND: &str = "transaction not found";

/// Bitmask selecting which unsolicited peer messages are forwarded to
/// `LocalPeer::receive_*` (`p2p/peering.go:870-876`).
pub type MessageMask = u64;

/// Forward unsolicited `getdata` messages to [`LocalPeer::receive_get_data`].
pub const MASK_GETDATA: MessageMask = 1 << 0;

/// Forward unsolicited `inv` messages to [`LocalPeer::receive_inv`].
pub const MASK_INV: MessageMask = 1 << 1;

/// Dial timeout for outbound peer connections (10 s, `p2p/peering.go:623`).
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Total handshake timeout (5 s, `p2p/peering.go:631`).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Initial `version` read deadline during handshake (3 s, `p2p/peering.go:577`).
const HANDSHAKE_READ_TIMEOUT: Duration = Duration::from_secs(3);

/// Read slice timeout so Windows sockets wake promptly on disconnect (ADR-0008).
const READ_POLL_SLICE: Duration = Duration::from_millis(500);

/// Decoded version-2 committed filter and its DCP0005 inclusion proof
/// (identical fields to `purse_wallet::FilterProof`).
#[derive(Debug, Clone)]
pub struct FilterProof {
    /// Decoded version-2 Golomb-coded set filter.
    pub filter: FilterV2,
    /// Leaf index in the header commitment merkle tree.
    pub proof_index: u32,
    /// Merkle inclusion proof hashes.
    pub proof_hashes: Vec<Hash>,
}

/// Tuning knobs for [`LocalPeer`] (defaults match Go `p2p/peering.go`; tests
/// can shorten timeouts for deterministic fast execution).
#[derive(Debug, Clone)]
pub struct PeerConfig {
    /// Per-request stall deadline (default 30 s).
    pub stall_timeout: Duration,
    /// Keep-alive ping interval (default 120 s).
    pub ping_interval: Duration,
    /// Keep-alive pong reply timeout (default 15 s).
    pub pong_timeout: Duration,
    /// Minimum inventory trickle interval (default 100 ms).
    pub min_inv_trickle: Duration,
    /// Maximum inventory trickle interval (default 500 ms).
    pub max_inv_trickle: Duration,
    /// Handshake read timeout (default 3 s).
    pub handshake_read_timeout: Duration,
    /// Outbound dial timeout (default 10 s).
    pub dial_timeout: Duration,
    /// Per-seeder total wall-clock timeout (default 60 s).
    pub seeder_timeout: Duration,
    /// Advertised user agent (default `/dcrwire:1.0.0/dcr-purse:<semver>/`).
    pub user_agent: String,
    /// Optional seeder override list (production defaults to `seeders_for_net`).
    pub seeders_override: Option<Vec<String>>,
    /// Optional custom CA PEM for HTTPS seeders (tests only).
    pub seeder_ca_pem: Option<Vec<u8>>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            stall_timeout: STALL_TIMEOUT,
            ping_interval: PING_INTERVAL,
            pong_timeout: PONG_TIMEOUT,
            min_inv_trickle: MIN_INV_TRICKLE,
            max_inv_trickle: MAX_INV_TRICKLE,
            handshake_read_timeout: HANDSHAKE_READ_TIMEOUT,
            dial_timeout: DIAL_TIMEOUT,
            seeder_timeout: SEEDER_TIMEOUT,
            user_agent: default_user_agent(),
            seeders_override: None,
            seeder_ca_pem: None,
        }
    }
}

/// Outbound queue entry carrying a message and optional write-completion ack.
struct OutMsg {
    msg: Message,
    ack: Option<Sender<Result<(), String>>>,
}

/// Coalesced in-flight block request (`p2p/peering.go:71-76`).
struct BlockRequest {
    hash: Hash,
    deadline: Instant,
    waiters: AtomicUsize,
    state: Mutex<Option<Result<MsgBlock, AnyError>>>,
    cv: Condvar,
}

impl BlockRequest {
    fn new(hash: Hash, deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            hash,
            deadline,
            waiters: AtomicUsize::new(1),
            state: Mutex::new(None),
            cv: Condvar::new(),
        })
    }

    fn resolve(&self, res: Result<MsgBlock, AnyError>) {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(res);
            self.cv.notify_all();
        }
    }

    fn is_resolved(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn take_cloned(&self) -> Option<Result<MsgBlock, AnyError>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|r| match r {
                Ok(b) => Ok(b.clone()),
                Err(e) => Err(AnyError::new(e.to_string())),
            })
    }

    fn wait_timeout(&self, wait: Duration) -> bool {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            let (guard, _) = self
                .cv
                .wait_timeout(g, wait)
                .unwrap_or_else(PoisonError::into_inner);
            g = guard;
        }
        g.is_some()
    }
}

struct PendingHeaders {
    locators: Option<Vec<Hash>>,
    tx: Sender<Vec<BlockHeader>>,
}

struct HeadersState {
    send_headers_sent: bool,
    pending: Option<PendingHeaders>,
}

/// Process-side SPV P2P endpoint (`p2p.LocalPeer`, spec 14 §2.1).
pub struct LocalPeer {
    net: CurrencyNet,
    addr_book: Arc<AddrBook>,
    log: Option<SubsystemLogger>,
    cfg: PeerConfig,
    dial: Mutex<(DialFn, bool)>,
    disable_relay_tx: AtomicBool,
    require_height: AtomicI32,
    handled_mask: AtomicU64,
    rp_id_counter: AtomicU64,
    rp_by_id: Mutex<BTreeMap<u64, Weak<RemotePeer>>>,
    get_data_tx: Sender<(Arc<RemotePeer>, MsgGetData)>,
    get_data_rx: Receiver<(Arc<RemotePeer>, MsgGetData)>,
    inv_tx: Sender<(Arc<RemotePeer>, MsgInv)>,
    inv_rx: Receiver<(Arc<RemotePeer>, MsgInv)>,
    headers_ann_tx: Sender<(Arc<RemotePeer>, Vec<BlockHeader>)>,
    headers_ann_rx: Receiver<(Arc<RemotePeer>, Vec<BlockHeader>)>,
}

impl std::fmt::Debug for LocalPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPeer")
            .field("net", &self.net)
            .field(
                "require_height",
                &self.require_height.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

fn default_direct_dial(ctx: &Ctx, addr: &str) -> io::Result<TcpStream> {
    if ctx.is_done() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "canceled"));
    }
    let addrs: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no resolved addresses for {addr}"),
        ));
    }
    let mut last_err = None;
    for sa in addrs {
        if ctx.is_done() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "canceled"));
        }
        match TcpStream::connect_timeout(&sa, DIAL_TIMEOUT) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("dial failed")))
}

impl LocalPeer {
    /// Creates a new [`LocalPeer`] for `params` backed by `addr_book`.
    #[must_use]
    pub fn new(
        params: &Params,
        addr_book: Arc<AddrBook>,
        log: Option<SubsystemLogger>,
    ) -> Arc<Self> {
        Self::with_config(params, addr_book, log, PeerConfig::default())
    }

    /// Creates a new [`LocalPeer`] with explicit [`PeerConfig`] timing/UA
    /// overrides (useful for fast deterministic tests).
    #[must_use]
    pub fn with_config(
        params: &Params,
        addr_book: Arc<AddrBook>,
        log: Option<SubsystemLogger>,
        cfg: PeerConfig,
    ) -> Arc<Self> {
        // ADR-0008 item 3: unbounded FIFO fan-in channels so the per-peer
        // reader thread never stalls pong or request replies.
        let (get_data_tx, get_data_rx) = unbounded();
        let (inv_tx, inv_rx) = unbounded();
        let (headers_ann_tx, headers_ann_rx) = unbounded();
        let dial: DialFn = Arc::new(default_direct_dial);
        Arc::new(Self {
            net: params.net,
            addr_book,
            log,
            cfg,
            dial: Mutex::new((dial, false)),
            disable_relay_tx: AtomicBool::new(false),
            require_height: AtomicI32::new(0),
            handled_mask: AtomicU64::new(0),
            rp_id_counter: AtomicU64::new(0),
            rp_by_id: Mutex::new(BTreeMap::new()),
            get_data_tx,
            get_data_rx,
            inv_tx,
            inv_rx,
            headers_ann_tx,
            headers_ann_rx,
        })
    }

    /// Replaces the dialer used for outbound peers and HTTPS seeders.
    ///
    /// Set `is_proxied = true` when routing through `--proxy` so non-IP
    /// `--spvconnect` hostnames are never resolved via local DNS (Phase 10
    /// OQ3 (a) / Q-12 fix).
    pub fn set_dial_fn(&self, dial: DialFn, is_proxied: bool) {
        let mut g = self.dial.lock().unwrap_or_else(PoisonError::into_inner);
        *g = (dial, is_proxied);
    }

    /// Sets the `DisableRelayTx` flag sent in outgoing `version` messages and
    /// enforced on received `inv` messages (`--spvdisablerelaytx`).
    pub fn set_disable_relay_tx(&self, disable: bool) {
        self.disable_relay_tx.store(disable, Ordering::Release);
    }

    /// Whether `DisableRelayTx` is currently enabled.
    #[must_use]
    pub fn disable_relay_tx(&self) -> bool {
        self.disable_relay_tx.load(Ordering::Acquire)
    }

    /// Atomically sets the minimum `LastBlock` a newly connected peer must
    /// advertise (`p2p/peering.go:247-249`).
    pub fn require_peer_height(&self, height: i32) {
        self.require_height.store(height, Ordering::Release);
    }

    /// Returns the underlying address book.
    #[must_use]
    pub fn addr_book(&self) -> &Arc<AddrBook> {
        &self.addr_book
    }

    /// Returns the network magic of this local peer.
    #[must_use]
    pub fn net(&self) -> CurrencyNet {
        self.net
    }

    /// Adds bits to the handled-message mask (`MASK_GETDATA`, `MASK_INV`).
    pub fn add_handled_messages(&self, mask: MessageMask) {
        self.handled_mask.fetch_or(mask, Ordering::AcqRel);
    }

    /// Clears bits from the handled-message mask.
    pub fn remove_handled_messages(&self, mask: MessageMask) {
        self.handled_mask.fetch_and(!mask, Ordering::AcqRel);
    }

    fn message_is_masked(&self, mask: MessageMask) -> bool {
        (self.handled_mask.load(Ordering::Acquire) & mask) != 0
    }

    /// Blocks until the next forwarded `getdata` message arrives or `ctx` ends.
    ///
    /// # Errors
    ///
    /// Returns `ctx.err()` on cancellation.
    pub fn receive_get_data(&self, ctx: &Ctx) -> Result<(Arc<RemotePeer>, MsgGetData), AnyError> {
        let cd = ctx_done(ctx);
        select! {
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(self.get_data_rx) -> msg => {
                msg.map_err(|_| AnyError::new("getdata channel closed"))
            }
        }
    }

    /// Blocks until the next forwarded `inv` message arrives or `ctx` ends.
    ///
    /// # Errors
    ///
    /// Returns `ctx.err()` on cancellation.
    pub fn receive_inv(&self, ctx: &Ctx) -> Result<(Arc<RemotePeer>, MsgInv), AnyError> {
        let cd = ctx_done(ctx);
        select! {
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(self.inv_rx) -> msg => {
                msg.map_err(|_| AnyError::new("inv channel closed"))
            }
        }
    }

    /// Blocks until the next `headers` announcement arrives from a peer in
    /// `sendheaders` mode or `ctx` ends.
    ///
    /// # Errors
    ///
    /// Returns `ctx.err()` on cancellation.
    pub fn receive_headers_announcement(
        &self,
        ctx: &Ctx,
    ) -> Result<(Arc<RemotePeer>, Vec<BlockHeader>), AnyError> {
        let cd = ctx_done(ctx);
        select! {
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(self.headers_ann_rx) -> msg => {
                msg.map_err(|_| AnyError::new("headers announcement channel closed"))
            }
        }
    }

    /// Blocking HTTPS peer seeding (`p2p/peering.go:347-434`, spec 14 §4.1).
    pub fn seed_peers(&self, ctx: &Ctx, services: ServiceFlag) {
        let seeders: Vec<String> = match &self.cfg.seeders_override {
            Some(list) => list.clone(),
            None => seeders_for_net(self.net)
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        };
        if seeders.is_empty() {
            return;
        }
        let (dial, _) = self
            .dial
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        seed_peers_with_timeout(
            ctx,
            &dial,
            &seeders,
            services,
            &self.addr_book,
            self.cfg.seeder_ca_pem.as_deref(),
            self.log.as_ref(),
            self.cfg.seeder_timeout,
        );
    }

    /// Dials, handshakes, starts per-peer service threads, enforces required
    /// services and height, promotes in the address book, and optionally sends
    /// `getaddr` (`p2p/peering.go:255-308`, spec 14 §4.2, OQ3 (a)).
    ///
    /// # Errors
    ///
    /// Returns an `errors.Error` wrapped with `localpeer.ConnectOutbound(<addr>)`
    /// on dial, handshake, service, height, or `getaddr` failure.
    pub fn connect_outbound(
        self: &Arc<Self>,
        ctx: &Ctx,
        addr: &str,
        req_svcs: ServiceFlag,
    ) -> Result<Arc<RemotePeer>, AnyError> {
        if let Some(l) = &self.log {
            l.debug(&format!("Attempting connection to peer {addr}"));
        }
        let (dial_fn, is_proxied) = self
            .dial
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        // Phase 10 OQ3 (a) / Q-12 fix: when proxied, avoid local DNS lookup on
        // non-IP hostnames so DNS never leaks outside SOCKS5.
        let (resolved_ip, resolved_port, na) =
            parse_or_resolve_target(addr, is_proxied).map_err(|e| AnyError::new(e.to_string()))?;

        if let Some(na_ref) = &na {
            self.addr_book.attempt(na_ref);
        }

        let op_addr = format!("localpeer.ConnectOutbound({addr})");
        let (dial_ctx, _dial_cancel) = ctx.with_cancel();
        let stream = dial_fn(&dial_ctx, addr)
            .map_err(|e| err_op(op_addr.clone(), Kind::Io, e.to_string()))?;
        let _ = stream.set_nodelay(true);

        if let Some(na_ref) = &na {
            self.addr_book.connected(na_ref);
        }

        let remote_addr_str = if is_proxied && resolved_ip.is_none() {
            addr.to_string()
        } else {
            stream
                .peer_addr()
                .map(|sa| sa.to_string())
                .unwrap_or_else(|_| addr.to_string())
        };
        let local_addr_str = stream
            .local_addr()
            .map(|sa| sa.to_string())
            .unwrap_or_default();
        let peer_ip_for_version = if is_proxied {
            resolved_ip
        } else {
            stream.peer_addr().ok().map(|sa| sa.ip()).or(resolved_ip)
        };
        let peer_port_for_version = if is_proxied {
            resolved_port
        } else {
            stream
                .peer_addr()
                .ok()
                .map(|sa| sa.port())
                .unwrap_or(resolved_port)
        };

        let rp = match self.handshake(
            ctx,
            stream,
            na.clone(),
            peer_ip_for_version,
            peer_port_for_version,
            remote_addr_str,
            local_addr_str,
        ) {
            Ok(rp) => rp,
            Err(err) => {
                // Socket is dropped cleanly on handshake failure (OQ3 (a) Q-12).
                return Err(AnyError::new(format!("{op_addr}: {err}")));
            }
        };

        // Start background service threads (reader, writer, trickler, pinger).
        rp.start_service_threads(ctx);

        let raddr = rp.remote_addr().to_string();
        let op_raddr = format!("localpeer.ConnectOutbound({raddr})");

        if (rp.services().0 & req_svcs.0) != req_svcs.0 {
            let missing = ServiceFlag(req_svcs.0 & !rp.services().0);
            let err = AnyError::new(format!(
                "{op_raddr}: missing required service flags {}",
                format_service_flags(missing)
            ));
            rp.disconnect(Some(AnyError::new(err.to_string())));
            return Err(err);
        }

        let req_h = self.require_height.load(Ordering::Acquire);
        if rp.initial_height() < req_h {
            let err = AnyError::new(format!("{op_raddr}: peer is not synced"));
            rp.disconnect(Some(AnyError::new(err.to_string())));
            return Err(err);
        }

        if let Some(na_ref) = &na {
            self.addr_book.good(na_ref);
        }

        if self.addr_book.need_more_addresses()
            && let Err(err) = rp.addrs(ctx)
        {
            rp.disconnect(Some(AnyError::new(err.to_string())));
            return Err(err);
        }

        Ok(rp)
    }

    #[allow(clippy::too_many_arguments)]
    fn handshake(
        self: &Arc<Self>,
        ctx: &Ctx,
        mut stream: TcpStream,
        mut na: Option<AddrMgrNetAddress>,
        remote_ip: Option<IpAddr>,
        remote_port: u16,
        remote_addr_str: String,
        local_addr_str: String,
    ) -> Result<Arc<RemotePeer>, AnyError> {
        let op = "p2p.handshake";
        if ctx.is_done() {
            return Err(err_op(op, Kind::Io, ctx_err(ctx).to_string()));
        }

        let total_deadline = Instant::now()
            .checked_add(HANDSHAKE_TIMEOUT)
            .unwrap_or_else(Instant::now);
        let cancel_guard = HandshakeCancelGuard::new(ctx, &stream);

        let nonce = random_u64();
        let now_secs = now_unix_secs();
        let ver_msg = build_version_msg(
            PVER,
            remote_ip,
            remote_port,
            nonce,
            now_secs,
            self.cfg.user_agent.clone(),
            self.disable_relay_tx(),
        );
        let ver_bytes = write_message(&Message::Version(ver_msg), PVER, self.net)
            .map_err(|e| err_op(op, Kind::Io, e.to_string()))?;

        write_all_deadline(&mut stream, &ver_bytes, ctx, total_deadline)
            .map_err(|e| err_op(op, Kind::Io, e.to_string()))?;

        let read_deadline = Instant::now()
            .checked_add(self.cfg.handshake_read_timeout)
            .map_or(total_deadline, |d| d.min(total_deadline));
        let first_msg = read_wire_message_deadline(
            &mut stream,
            PVER,
            self.net,
            ctx,
            read_deadline,
            Some("version"),
        )
        .map_err(|err| match err {
            HandshakeReadError::UnexpectedCommand => err_op(
                op,
                Kind::Protocol,
                "first received message was not the version message",
            ),
            HandshakeReadError::Io(e) => err_op(op, Kind::Io, e.to_string()),
        })?;

        let Message::Version(remote_ver) = first_msg else {
            return Err(err_op(
                op,
                Kind::Protocol,
                "first received message was not the version message",
            ));
        };

        let remote_pver = remote_ver.protocol_version as u32;
        if remote_pver < MIN_PVER {
            return Err(err_op(
                op,
                Kind::Protocol,
                "remote peer has pver lower than minimum required",
            ));
        }
        let negotiated_pver = PVER.min(remote_pver);
        let verack_bytes = write_message(&Message::VerAck, negotiated_pver, self.net)
            .map_err(|e| err_op(op, Kind::Io, e.to_string()))?;
        write_all_deadline(&mut stream, &verack_bytes, ctx, total_deadline)
            .map_err(|e| err_op(op, Kind::Io, e.to_string()))?;

        if ctx.is_done() {
            return Err(err_op(op, Kind::Io, ctx_err(ctx).to_string()));
        }
        cancel_guard.disarm();

        // Reset socket timeouts for the steady-state reader/writer loops.
        let _ = stream.set_read_timeout(Some(READ_POLL_SLICE));
        let _ = stream.set_write_timeout(Some(self.cfg.stall_timeout));

        let read_stream = stream
            .try_clone()
            .map_err(|e| err_op(op, Kind::Io, e.to_string()))?;
        let _ = read_stream.set_read_timeout(Some(READ_POLL_SLICE));

        if let Some(ref mut addr_entry) = na {
            addr_entry.services = remote_ver.services;
        }

        let id = self.allocate_peer_id();
        let (out_tx, out_rx) = bounded::<OutMsg>(64);
        let (out_prio_tx, out_prio_rx) = bounded::<OutMsg>(16);
        let (done_tx, done_rx) = bounded::<()>(1);
        let (pongs_tx, pongs_rx) = bounded::<u64>(1);

        let rp = Arc::new(RemotePeer {
            lp: Arc::clone(self),
            id,
            pver: negotiated_pver,
            init_height: remote_ver.last_block,
            last_height: AtomicI32::new(0),
            services: remote_ver.services,
            ua: remote_ver.user_agent,
            na,
            remote_addr: remote_addr_str,
            local_addr: local_addr_str,
            invs_sent: LruCache::new(INV_LRU_SIZE),
            invs_recv: LruCache::new(INV_LRU_SIZE),
            ban_score: Mutex::new(DynamicBanScore::new()),
            stream_shutdown: stream
                .try_clone()
                .map_err(|e| err_op(op, Kind::Io, e.to_string()))?,
            read_stream: Mutex::new(Some(read_stream)),
            write_stream: Mutex::new(Some(stream)),
            out_tx,
            out_rx,
            out_prio_tx,
            out_prio_rx,
            pongs_tx,
            pongs_rx,
            waiting_invs: Mutex::new(Vec::new()),
            requested_blocks: Mutex::new(HashMap::new()),
            requested_txs: Mutex::new(HashMap::new()),
            requested_mix: Mutex::new(HashMap::new()),
            requested_cfilters: Mutex::new(HashMap::new()),
            requested_cfilters_many: Mutex::new(HashMap::new()),
            headers_state: Mutex::new(HeadersState {
                send_headers_sent: false,
                pending: None,
            }),
            requested_init_state: Mutex::new(None),
            disconnected: AtomicBool::new(false),
            disconnect_reason: Mutex::new(None),
            done_tx: Mutex::new(Some(done_tx)),
            done_rx,
            threads: Mutex::new(Vec::new()),
            latency_us: AtomicU64::new(0),
        });

        self.rp_by_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Arc::downgrade(&rp));

        Ok(rp)
    }

    fn allocate_peer_id(&self) -> u64 {
        let map = self.rp_by_id.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let id = self
                .rp_id_counter
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            if id != 0 && !map.contains_key(&id) {
                return id;
            }
        }
    }

    fn unregister_peer(&self, id: u64) {
        self.rp_by_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }
}

/// One live outbound SPV peer connection (`p2p.RemotePeer`, spec 14 §2.1).
pub struct RemotePeer {
    lp: Arc<LocalPeer>,
    id: u64,
    pver: u32,
    init_height: i32,
    last_height: AtomicI32,
    services: ServiceFlag,
    ua: String,
    na: Option<AddrMgrNetAddress>,
    remote_addr: String,
    local_addr: String,
    invs_sent: LruCache<Hash>,
    invs_recv: LruCache<Hash>,
    ban_score: Mutex<DynamicBanScore>,
    stream_shutdown: TcpStream,
    read_stream: Mutex<Option<TcpStream>>,
    write_stream: Mutex<Option<TcpStream>>,
    out_tx: Sender<OutMsg>,
    out_rx: Receiver<OutMsg>,
    out_prio_tx: Sender<OutMsg>,
    out_prio_rx: Receiver<OutMsg>,
    pongs_tx: Sender<u64>,
    pongs_rx: Receiver<u64>,
    waiting_invs: Mutex<Vec<InvVect>>,
    requested_blocks: Mutex<HashMap<Hash, Arc<BlockRequest>>>,
    requested_txs: Mutex<HashMap<Hash, Sender<Option<MsgTx>>>>,
    requested_mix: Mutex<HashMap<Hash, Sender<Option<Message>>>>,
    requested_cfilters: Mutex<HashMap<Hash, Sender<MsgCFilterV2>>>,
    requested_cfilters_many: Mutex<HashMap<Hash, Sender<MsgCFiltersV2>>>,
    headers_state: Mutex<HeadersState>,
    requested_init_state: Mutex<Option<Sender<MsgInitState>>>,
    disconnected: AtomicBool,
    disconnect_reason: Mutex<Option<String>>,
    done_tx: Mutex<Option<Sender<()>>>,
    done_rx: Receiver<()>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// Exponential moving average latency in microseconds (for ADR-0014 S10).
    latency_us: AtomicU64,
}

impl std::fmt::Debug for RemotePeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemotePeer")
            .field("id", &self.id)
            .field("remote_addr", &self.remote_addr)
            .field("pver", &self.pver)
            .field("ua", &self.ua)
            .finish_non_exhaustive()
    }
}

impl RemotePeer {
    /// Per-`LocalPeer` non-zero identifier (`p2p/peering.go:320`).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Negotiated protocol version `min(11, remote)` (`p2p/peering.go:767`).
    #[must_use]
    pub fn pver(&self) -> u32 {
        self.pver
    }

    /// Remote user agent string.
    #[must_use]
    pub fn ua(&self) -> &str {
        &self.ua
    }

    /// Advertised service flags.
    #[must_use]
    pub fn services(&self) -> ServiceFlag {
        self.services
    }

    /// `LastBlock` advertised by the remote peer during handshake.
    #[must_use]
    pub fn initial_height(&self) -> i32 {
        self.init_height
    }

    /// Highest last-header height seen in any accepted `headers` message; 0
    /// until the first non-empty `headers` arrives.
    #[must_use]
    pub fn last_height(&self) -> i32 {
        self.last_height.load(Ordering::Acquire)
    }

    /// Remote address text captured at handshake.
    #[must_use]
    pub fn remote_addr(&self) -> &str {
        &self.remote_addr
    }

    /// Local bound address text captured at handshake.
    #[must_use]
    pub fn local_addr(&self) -> &str {
        &self.local_addr
    }

    /// Address manager entry created at connect (if an IP literal / resolved
    /// address was available).
    #[must_use]
    pub fn na(&self) -> Option<&AddrMgrNetAddress> {
        self.na.as_ref()
    }

    /// Hashes this wallet has announced to this peer (5001-entry LRU, Q-01).
    #[must_use]
    pub fn invs_sent(&self) -> &LruCache<Hash> {
        &self.invs_sent
    }

    /// Mirrors Go's `InvsRecv` accessor (always empty).
    #[must_use]
    pub fn invs_recv(&self) -> &LruCache<Hash> {
        &self.invs_recv
    }

    /// Current decaying dynamic ban score (`dcroxide-connmgr`, spec 14 §3.7).
    #[must_use]
    pub fn ban_score(&self) -> u32 {
        self.ban_score
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .int_at(now_unix_secs())
    }

    /// Whether `sendheaders` has been sent to this peer.
    #[must_use]
    pub fn send_headers_sent(&self) -> bool {
        self.headers_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send_headers_sent
    }

    /// Whether this peer has already been disconnected.
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    /// Receiver that becomes ready (closed) as soon as this peer disconnects.
    #[must_use]
    pub fn done(&self) -> &Receiver<()> {
        &self.done_rx
    }

    /// Observed EMA request latency in microseconds (0 if unmeasured yet),
    /// used by ADR-0014 S10 latency-aware peer selection.
    #[must_use]
    pub fn latency_us(&self) -> u64 {
        self.latency_us.load(Ordering::Relaxed)
    }

    /// Configured per-request stall timeout for this peer.
    #[must_use]
    pub fn stall_timeout(&self) -> Duration {
        self.lp.cfg.stall_timeout
    }

    fn record_latency(&self, elapsed: Duration) {
        let sample = (elapsed.as_micros() as u64).max(1);
        let prev = self.latency_us.load(Ordering::Relaxed);
        let next = if prev == 0 {
            sample
        } else {
            // 3/4 old + 1/4 new EMA without overflow.
            (prev / 4)
                .saturating_mul(3)
                .saturating_add(sample / 4)
                .max(1)
        };
        self.latency_us.store(next, Ordering::Relaxed);
    }

    /// Blocks until disconnected, returning the first disconnect reason.
    #[must_use]
    pub fn wait_err(&self) -> AnyError {
        let _ = self.done_rx.recv();
        self.disconnect_err()
    }

    /// Returns the recorded disconnect reason (or `ERR_DISCONNECTED` if none).
    #[must_use]
    pub fn disconnect_err(&self) -> AnyError {
        let msg = self
            .disconnect_reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| ERR_DISCONNECTED.to_string());
        AnyError::new(msg)
    }

    /// Idempotently disconnects this peer, recording the first reason, closing
    /// the socket, waking all waiters, and unregistering from `LocalPeer`.
    pub fn disconnect(&self, reason: Option<AnyError>) {
        let reason_str = {
            let mut guard = self
                .disconnect_reason
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.is_some() {
                return;
            }
            let reason_str = reason.map_or_else(|| ERR_DISCONNECTED.to_string(), |e| e.to_string());
            *guard = Some(reason_str.clone());
            self.disconnected.store(true, Ordering::Release);
            reason_str
        };
        if let Some(l) = &self.lp.log {
            l.debug(&format!("Disconnecting {}", self.remote_addr));
        }
        // Drop done_tx to broadcast disconnect immediately to all select! waiters.
        let _ = self
            .done_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let _ = self.stream_shutdown.shutdown(Shutdown::Both);

        // Fail any in-flight coalesced block requests immediately.
        {
            let mut blocks = self
                .requested_blocks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (_, req) in blocks.drain() {
                req.resolve(Err(AnyError::new(reason_str.clone())));
            }
        }
        self.lp.unregister_peer(self.id);
    }

    /// Disconnects and joins all background service threads for clean teardown.
    pub fn disconnect_and_join(&self, reason: Option<AnyError>) {
        self.disconnect(reason);
        let handles: Vec<JoinHandle<()>> = {
            let mut g = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *g)
        };
        let me = thread::current().id();
        for h in handles {
            if h.thread().id() != me {
                let _ = h.join();
            }
        }
    }

    fn start_service_threads(self: &Arc<Self>, ctx: &Ctx) {
        let mut handles = Vec::with_capacity(5);

        // Closer: watch parent ctx cancellation.
        let rp_close = Arc::downgrade(self);
        let ctx_close = ctx.clone();
        let done_close = self.done_rx.clone();
        if let Ok(h) = thread::Builder::new()
            .name(format!("p2p-close-{}", self.id))
            .spawn(move || {
                let cd = ctx_done(&ctx_close);
                select! {
                    recv(done_close) -> _ => {}
                    recv(cd) -> _ => {
                        if let Some(rp) = rp_close.upgrade() {
                            rp.disconnect(Some(ctx_err(&ctx_close)));
                        }
                    }
                }
            })
        {
            handles.push(h);
        }

        // Reader thread.
        let rp_read = Arc::clone(self);
        if let Ok(h) = thread::Builder::new()
            .name(format!("p2p-read-{}", self.id))
            .spawn(move || rp_read.read_loop())
        {
            handles.push(h);
        }

        // Writer thread.
        let rp_write = Arc::clone(self);
        if let Ok(h) = thread::Builder::new()
            .name(format!("p2p-write-{}", self.id))
            .spawn(move || rp_write.write_loop())
        {
            handles.push(h);
        }

        // Inventory trickler thread.
        let rp_trickle = Arc::clone(self);
        if let Ok(h) = thread::Builder::new()
            .name(format!("p2p-trickle-{}", self.id))
            .spawn(move || rp_trickle.trickle_loop())
        {
            handles.push(h);
        }

        // Keep-alive pinger thread.
        let rp_ping = Arc::clone(self);
        if let Ok(h) = thread::Builder::new()
            .name(format!("p2p-ping-{}", self.id))
            .spawn(move || rp_ping.ping_loop())
        {
            handles.push(h);
        }

        *self.threads.lock().unwrap_or_else(PoisonError::into_inner) = handles;
    }

    fn read_loop(self: Arc<Self>) {
        let Some(stream) = self
            .read_stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        let mut frame_buf = Vec::with_capacity(4096);

        loop {
            if self.is_disconnected() {
                break;
            }
            match read_wire_message_interruptible(
                &mut reader,
                self.pver,
                self.lp.net,
                &self.disconnected,
                &mut frame_buf,
            ) {
                Ok(None) => break, // disconnected cleanly
                Ok(Some(msg)) => {
                    if let Some(l) = &self.lp.log
                        && l.is_enabled(LogLevel::Debug)
                    {
                        l.debug(&format!("{} <- {}", msg.command(), self.remote_addr));
                    }
                    if let Err(err) = self.handle_inbound(msg) {
                        self.disconnect(Some(err));
                        break;
                    }
                }
                Err(err) => {
                    if !self.is_disconnected() {
                        if let Some(l) = &self.lp.log
                            && l.is_enabled(LogLevel::Debug)
                        {
                            l.debug(&format!(
                                "remotepeer({}).readMessages: {err}",
                                self.remote_addr
                            ));
                        }
                        self.disconnect(Some(err_op(
                            format!("remotepeer({}).readMessages", self.remote_addr),
                            Kind::Io,
                            err.to_string(),
                        )));
                    }
                    break;
                }
            }
        }
        if let Some(l) = &self.lp.log
            && l.is_enabled(LogLevel::Debug)
        {
            l.debug(&format!(
                "Disconnected from outbound peer {}",
                self.remote_addr
            ));
        }
    }

    fn write_loop(self: Arc<Self>) {
        let Some(mut stream) = self
            .write_stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let mut cached_write_timeout: Option<Duration> = None;

        loop {
            if self.is_disconnected() {
                break;
            }
            // Priority queue always checked first (ping/pong jump ahead).
            let next = if let Ok(item) = self.out_prio_rx.try_recv() {
                item
            } else {
                select! {
                    recv(self.done_rx) -> _ => break,
                    recv(self.out_prio_rx) -> res => match res {
                        Ok(item) => item,
                        Err(_) => break,
                    },
                    recv(self.out_rx) -> res => match res {
                        Ok(item) => item,
                        Err(_) => break,
                    },
                }
            };

            if let Some(l) = &self.lp.log
                && l.is_enabled(LogLevel::Debug)
            {
                l.debug(&format!("{} -> {}", next.msg.command(), self.remote_addr));
            }
            let encoded = match write_message(&next.msg, self.pver, self.lp.net) {
                Ok(b) => b,
                Err(err) => {
                    if let Some(ack) = next.ack {
                        let _ = ack.send(Err(err.to_string()));
                    }
                    self.disconnect(Some(err_op(
                        format!("remotepeer({}).writeMessages", self.remote_addr),
                        Kind::Protocol,
                        err.to_string(),
                    )));
                    break;
                }
            };
            let write_deadline = Instant::now()
                .checked_add(self.lp.cfg.stall_timeout)
                .unwrap_or_else(Instant::now);
            let write_res = write_all_peer_deadline(
                &mut stream,
                &encoded,
                &self.disconnected,
                write_deadline,
                &mut cached_write_timeout,
            );
            if let Some(ack) = next.ack {
                let _ = ack.send(write_res.as_ref().copied().map_err(ToString::to_string));
            }
            if let Err(err) = write_res {
                if !self.is_disconnected() {
                    if let Some(l) = &self.lp.log
                        && l.is_enabled(LogLevel::Debug)
                    {
                        l.debug(&format!(
                            "remotepeer({}).writeMessages: {err}",
                            self.remote_addr
                        ));
                    }
                    self.disconnect(Some(err_op(
                        format!("remotepeer({}).writeMessages", self.remote_addr),
                        Kind::Io,
                        err.to_string(),
                    )));
                }
                break;
            }
        }
    }

    fn trickle_loop(self: Arc<Self>) {
        let mut prng = Prng::new().unwrap_or_else(|_| Prng::from_seed([0x42; 32]));
        loop {
            let min_ms = self.lp.cfg.min_inv_trickle.as_millis() as u64;
            let max_ms = self.lp.cfg.max_inv_trickle.as_millis() as u64;
            let span = max_ms.saturating_sub(min_ms).max(1);
            let jitter = prng.uint64n(span);
            let wait = Duration::from_millis(min_ms.saturating_add(jitter));
            let tick = after(wait);
            select! {
                recv(self.done_rx) -> _ => break,
                recv(tick) -> _ => {}
            }
            let pending: Vec<InvVect> = {
                let mut g = self
                    .waiting_invs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if g.is_empty() {
                    continue;
                }
                std::mem::take(&mut *g)
            };
            for chunk in pending.chunks(MAX_INV_PER_MSG as usize) {
                let inv = MsgInv {
                    inv_list: chunk.to_vec(),
                };
                if let Err(err) = self.send_message_ack(&Ctx::background(), Message::Inv(inv)) {
                    self.disconnect(Some(err));
                    return;
                }
            }
        }
    }

    fn ping_loop(self: Arc<Self>) {
        loop {
            let tick = after(self.lp.cfg.ping_interval);
            select! {
                recv(self.done_rx) -> _ => break,
                recv(tick) -> _ => {}
            }
            let nonce = random_u64();
            let deadline = after(self.lp.cfg.pong_timeout);
            let out = OutMsg {
                msg: Message::Ping(MsgPing { nonce }),
                ack: None,
            };
            select! {
                recv(self.done_rx) -> _ => break,
                recv(deadline) -> _ => {
                    self.disconnect(Some(err_kind(Kind::Io, "ping timeout")));
                    break;
                }
                send(self.out_prio_tx, out) -> res => {
                    if res.is_err() {
                        break;
                    }
                }
            }
            select! {
                recv(self.done_rx) -> _ => break,
                recv(deadline) -> _ => {
                    self.disconnect(Some(err_kind(Kind::Io, "ping timeout")));
                    break;
                }
                recv(self.pongs_rx) -> res => {
                    match res {
                        Ok(got) if got == nonce => {}
                        Ok(_) => {
                            self.disconnect(Some(err_kind(
                                Kind::Protocol,
                                "pong contains nonmatching nonce",
                            )));
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    }

    fn handle_inbound(self: &Arc<Self>, msg: Message) -> Result<(), AnyError> {
        match msg {
            Message::Version(_) => Err(err_kind(
                Kind::Protocol,
                "received unexpected version message",
            )),
            Message::VerAck => Ok(()),
            Message::Ping(p) => {
                // Non-blocking enqueue on priority queue so reader never stalls.
                let _ = self.out_prio_tx.try_send(OutMsg {
                    msg: Message::Pong(MsgPong { nonce: p.nonce }),
                    ack: None,
                });
                Ok(())
            }
            Message::Pong(p) => {
                // Spec 14 Q-09 / ADR-0008 item 3: capacity-1 slot; unsolicited
                // pong fills slot and triggers nonce mismatch on next ping.
                let _ = self.pongs_tx.try_send(p.nonce);
                Ok(())
            }
            Message::Addr(addr_msg) => {
                let mut list = Vec::with_capacity(addr_msg.addr_list.len());
                for entry in &addr_msg.addr_list {
                    let ip = wire_bytes_to_ip(entry.ip);
                    list.push(net_addr_from_ip_port(
                        ip,
                        entry.port,
                        entry.services,
                        i64::from(entry.timestamp),
                    ));
                }
                if !list.is_empty() {
                    let src = self.na.clone().unwrap_or_else(|| list[0].clone());
                    self.lp.addr_book.add_addresses(&list, &src);
                }
                Ok(())
            }
            Message::Block(block) => {
                let hash = block.header.block_hash();
                let req = self
                    .requested_blocks
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                let Some(req) = req else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedBlock({hash})", self.remote_addr),
                        Kind::Protocol,
                        "received unrequested block",
                    ));
                };
                req.resolve(Ok(block));
                Ok(())
            }
            Message::CFilterV2(cf) => {
                let hash = cf.block_hash;
                if let Some(l) = &self.lp.log {
                    l.debug(&format!("Received cfilter for block {hash}"));
                }
                let tx = self
                    .requested_cfilters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                let Some(tx) = tx else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedCFilterV2({hash})", self.remote_addr),
                        Kind::Protocol,
                        "received unrequested cfilter",
                    ));
                };
                let _ = tx.send(cf);
                Ok(())
            }
            Message::CFiltersV2(cfs) => {
                let Some(first) = cfs.cfilters.first() else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedCFiltersV2", self.remote_addr),
                        Kind::Protocol,
                        "received empty cfiltersv2 message",
                    ));
                };
                let first_hash = first.block_hash;
                let tx = self
                    .requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&first_hash);
                let Some(tx) = tx else {
                    return Err(err_op(
                        format!(
                            "remotepeer({}).receivedCFiltersV2({first_hash})",
                            self.remote_addr
                        ),
                        Kind::Protocol,
                        "received unrequested many cfilter",
                    ));
                };
                let _ = tx.send(cfs);
                Ok(())
            }
            Message::Headers(hmsg) => self.handle_inbound_headers(hmsg),
            Message::NotFound(nf) => {
                // Phase 10 OQ4 (a) / Q-07: match against BOTH tx and mix
                // request tables so MixMessages returns ErrNotFound cleanly as
                // documented; any unrequested hash still disconnects with exact
                // text `protocol violation: received notfound for unrequested hash`.
                let mut unrequested = false;
                for iv in &nf.inv_list {
                    let tx_hit = self
                        .requested_txs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&iv.hash);
                    if let Some(ch) = tx_hit {
                        let _ = ch.send(None);
                        continue;
                    }
                    let mix_hit = self
                        .requested_mix
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&iv.hash);
                    if let Some(ch) = mix_hit {
                        let _ = ch.send(None);
                        continue;
                    }
                    unrequested = true;
                }
                if unrequested {
                    return Err(err_kind(
                        Kind::Protocol,
                        "received notfound for unrequested hash",
                    ));
                }
                Ok(())
            }
            Message::Tx(tx_msg) => {
                let hash = tx_msg.tx_hash();
                let ch = self
                    .requested_txs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                let Some(ch) = ch else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedTx({hash})", self.remote_addr),
                        Kind::Protocol,
                        "received unrequested tx",
                    ));
                };
                let _ = ch.send(Some(tx_msg));
                Ok(())
            }
            msg @ (Message::MixPairReq(_)
            | Message::MixKeyExchange(_)
            | Message::MixCiphertexts(_)
            | Message::MixSlotReserve(_)
            | Message::MixFactoredPoly(_)
            | Message::MixDCNet(_)
            | Message::MixConfirm(_)
            | Message::MixSecrets(_)) => {
                let hash = match msg.mix_hash() {
                    Some(Ok(h)) => h,
                    Some(Err(e)) => {
                        return Err(err_kind(Kind::Protocol, e.to_string()));
                    }
                    None => {
                        return Err(err_kind(Kind::Protocol, "missing mix hash"));
                    }
                };
                let ch = self
                    .requested_mix
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                let Some(ch) = ch else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedMixMsg({hash})", self.remote_addr),
                        Kind::Protocol,
                        "received unrequested mix msg",
                    ));
                };
                let _ = ch.send(Some(msg));
                Ok(())
            }
            Message::GetData(gd) => {
                let delta = ((gd.inv_list.len() as u64).saturating_mul(u64::from(BAN_THRESHOLD))
                    / MAX_INV_PER_MSG) as u32;
                let score = self
                    .ban_score
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .increase_at(0, delta, now_unix_secs());
                if score > BAN_THRESHOLD {
                    if let Some(l) = &self.lp.log {
                        l.warn(&format!(
                            "{}: ban score reached threshold",
                            self.remote_addr
                        ));
                    }
                    return Err(err_kind(Kind::Protocol, "ban score reached"));
                }
                if self.lp.message_is_masked(MASK_GETDATA) {
                    let _ = self.lp.get_data_tx.send((Arc::clone(self), gd));
                }
                Ok(())
            }
            Message::Inv(inv) => {
                if self.lp.disable_relay_tx()
                    && inv
                        .inv_list
                        .iter()
                        .any(|iv| matches!(iv.inv_type, InvType::TX | InvType::MIX))
                {
                    return Err(err_op(
                        format!("remotepeer({}).receivedInv", self.remote_addr),
                        Kind::Protocol,
                        "received tx in msginv when tx relaying is disabled",
                    ));
                }
                if self.lp.message_is_masked(MASK_INV) {
                    let _ = self.lp.inv_tx.send((Arc::clone(self), inv));
                }
                Ok(())
            }
            Message::GetMiningState => {
                let empty = MsgMiningState {
                    version: 1,
                    height: 0,
                    block_hashes: Vec::new(),
                    vote_hashes: Vec::new(),
                };
                let _ = self.out_tx.try_send(OutMsg {
                    msg: Message::MiningState(empty),
                    ack: None,
                });
                Ok(())
            }
            Message::GetInitState(_) => {
                let empty = MsgInitState::default();
                let _ = self.out_tx.try_send(OutMsg {
                    msg: Message::InitState(empty),
                    ack: None,
                });
                Ok(())
            }
            Message::InitState(init) => {
                let ch = self
                    .requested_init_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                let Some(ch) = ch else {
                    return Err(err_op(
                        format!("remotepeer({}).receivedInitState", self.remote_addr),
                        Kind::Protocol,
                        "received unrequested init state",
                    ));
                };
                let _ = ch.send(init);
                Ok(())
            }
            // Decoded and silently dropped per spec 14 §3.3.
            Message::GetAddr
            | Message::AddrV2(_)
            | Message::GetBlocks(_)
            | Message::GetHeaders(_)
            | Message::MemPool
            | Message::MiningState(_)
            | Message::Reject(_)
            | Message::SendHeaders
            | Message::FeeFilter(_)
            | Message::GetCFilter(_)
            | Message::GetCFHeaders(_)
            | Message::GetCFTypes
            | Message::CFilter(_)
            | Message::CFHeaders(_)
            | Message::CFTypes(_)
            | Message::GetCFilterV2(_)
            | Message::GetCFsV2(_) => Ok(()),
        }
    }

    fn handle_inbound_headers(self: &Arc<Self>, hmsg: MsgHeaders) -> Result<(), AnyError> {
        let op = format!("remotepeer({}).receivedHeaders", self.remote_addr);
        let delivery = {
            let mut st = self
                .headers_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let is_expected = st.send_headers_sent || st.pending.is_some();
            let locators = st.pending.as_ref().and_then(|p| p.locators.as_deref());
            validate_headers_msg(&hmsg.headers, is_expected, self.init_height, locators)
                .map_err(|msg| err_op(op, Kind::Protocol, msg))?;

            if let Some(last) = hmsg.headers.last()
                && last.height > 0
            {
                let h = last.height as i32;
                self.last_height.fetch_max(h, Ordering::AcqRel);
            }

            if st.send_headers_sent {
                None
            } else {
                st.pending.take().map(|p| p.tx)
            }
        };

        if let Some(tx) = delivery {
            let _ = tx.send(hmsg.headers);
        } else {
            let _ = self
                .lp
                .headers_ann_tx
                .send((Arc::clone(self), hmsg.headers));
        }
        Ok(())
    }

    /// Queues a message on the normal outbound queue, waking immediately on
    /// peer disconnect (OQ4 (a) / Q-23 fix), context cancel, or stall timeout.
    ///
    /// # Errors
    ///
    /// Returns disconnect reason, `ctx.err()`, or stall timeout error.
    pub fn send_message(&self, ctx: &Ctx, msg: Message) -> Result<(), AnyError> {
        if self.is_disconnected() {
            return Err(self.disconnect_err());
        }
        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        let out = OutMsg { msg, ack: None };
        select! {
            recv(self.done_rx) -> _ => Err(self.disconnect_err()),
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(deadline) -> _ => {
                let err = err_kind(Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                Err(err)
            }
            send(self.out_tx, out) -> res => {
                res.map_err(|_| self.disconnect_err())
            }
        }
    }

    fn send_message_ack(&self, ctx: &Ctx, msg: Message) -> Result<(), AnyError> {
        if self.is_disconnected() {
            return Err(self.disconnect_err());
        }
        let cd = ctx_done(ctx);
        let (ack_tx, ack_rx) = bounded(1);
        let deadline = after(self.lp.cfg.stall_timeout);
        let out = OutMsg {
            msg,
            ack: Some(ack_tx),
        };
        select! {
            recv(self.done_rx) -> _ => return Err(self.disconnect_err()),
            recv(cd) -> _ => return Err(ctx_err(ctx)),
            recv(deadline) -> _ => {
                let err = err_kind(Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
            send(self.out_tx, out) -> res => {
                if res.is_err() {
                    return Err(self.disconnect_err());
                }
            }
        }
        select! {
            recv(self.done_rx) -> _ => Err(self.disconnect_err()),
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(ack_rx) -> res => match res {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(err_kind(Kind::Io, e)),
                Err(_) => Err(self.disconnect_err()),
            }
        }
    }

    /// Sends `getaddr` (`p2p/peering.go:1388-1408`, spec 14 §4.6).
    ///
    /// # Errors
    ///
    /// Returns stall, context cancel, or disconnect error.
    pub fn addrs(&self, ctx: &Ctx) -> Result<(), AnyError> {
        let op = format!("remotepeer({}).Addrs", self.remote_addr);
        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        let out = OutMsg {
            msg: Message::GetAddr,
            ack: None,
        };
        select! {
            recv(self.done_rx) -> _ => Err(self.disconnect_err()),
            recv(cd) -> _ => Err(ctx_err(ctx)),
            recv(deadline) -> _ => {
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                Err(err)
            }
            send(self.out_tx, out) -> res => res.map_err(|_| self.disconnect_err()),
        }
    }

    /// Fetches a single block by hash (`p2p/peering.go:1411-1421`).
    ///
    /// # Errors
    ///
    /// Returns any stall, disconnect, or cancellation error.
    pub fn block(&self, ctx: &Ctx, hash: Hash) -> Result<MsgBlock, AnyError> {
        let op = format!("remotepeer({}).Block({hash})", self.remote_addr);
        let mut blocks = self
            .blocks(ctx, &[hash])
            .map_err(|e| AnyError::new(format!("{op}: {e}")))?;
        blocks
            .pop()
            .ok_or_else(|| AnyError::new(format!("{op}: missing block in reply")))
    }

    /// Fetches `hashes` in one `getdata` (type `Block`), coalescing any
    /// already-in-flight requests and applying a rolling 30 s per-block stall
    /// deadline in request order (`p2p/peering.go:1425-1563`, spec 14 §4.7).
    ///
    /// # Errors
    ///
    /// Returns stall, disconnect, or cancellation error.
    pub fn blocks(&self, ctx: &Ctx, hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        let op = format!("remotepeer({}).Blocks", self.remote_addr);
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        if hashes.len() as u64 > MAX_INV_PER_MSG {
            return Err(err_op(
                op,
                Kind::Invalid,
                "too many block hashes in getdata",
            ));
        }

        let mut all_reqs = Vec::with_capacity(hashes.len());
        let mut new_reqs = Vec::new();
        {
            let now = Instant::now();
            let req_deadline = now.checked_add(self.lp.cfg.stall_timeout).unwrap_or(now);
            let mut map = self
                .requested_blocks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            map.retain(|_, r| r.waiters.load(Ordering::Acquire) > 0 || now < r.deadline);
            for &h in hashes {
                if let Some(existing) = map.get(&h)
                    && existing.waiters.load(Ordering::Acquire) > 0
                {
                    existing.waiters.fetch_add(1, Ordering::AcqRel);
                    all_reqs.push(Arc::clone(existing));
                } else {
                    let req = BlockRequest::new(h, req_deadline);
                    map.insert(h, Arc::clone(&req));
                    all_reqs.push(Arc::clone(&req));
                    new_reqs.push(req);
                }
            }
        }

        let started = Instant::now();
        if !new_reqs.is_empty() {
            let inv_list: Vec<InvVect> = new_reqs
                .iter()
                .map(|r| InvVect {
                    inv_type: InvType::BLOCK,
                    hash: r.hash,
                })
                .collect();
            let send_res = self.send_message(ctx, Message::GetData(MsgGetData { inv_list }));
            if let Err(err) = send_res {
                let mut map = self
                    .requested_blocks
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for req in &all_reqs {
                    req.waiters.fetch_sub(1, Ordering::AcqRel);
                }
                for req in &new_reqs {
                    if map.get(&req.hash).is_some_and(|cur| Arc::ptr_eq(cur, req)) {
                        map.remove(&req.hash);
                    }
                    req.resolve(Err(AnyError::new(err.to_string())));
                }
                return Err(AnyError::new(format!("{op}: {err}")));
            }
        }

        let mut out = Vec::with_capacity(all_reqs.len());
        for req in &all_reqs {
            let deadline = Instant::now()
                .checked_add(self.lp.cfg.stall_timeout)
                .unwrap_or_else(Instant::now);
            loop {
                if let Some(res) = req.take_cloned() {
                    match res {
                        Ok(blk) => {
                            out.push(blk);
                            break;
                        }
                        Err(err) => {
                            self.cleanup_block_reqs(&all_reqs);
                            return Err(AnyError::new(format!("{op}: {err}")));
                        }
                    }
                }
                if self.is_disconnected() {
                    let err = self.disconnect_err();
                    self.cleanup_block_reqs(&all_reqs);
                    return Err(AnyError::new(format!("{op}: {err}")));
                }
                if ctx.is_done() {
                    self.cleanup_block_reqs(&all_reqs);
                    return Err(AnyError::new(format!("{op}: {}", ctx_err(ctx))));
                }
                let now = Instant::now();
                if now >= deadline {
                    let err = err_kind(Kind::Io, "peer appears stalled");
                    self.disconnect(Some(AnyError::new(err.to_string())));
                    self.cleanup_block_reqs(&all_reqs);
                    return Err(AnyError::new(format!("{op}: {err}")));
                }
                let slice = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(50));
                let _ = req.wait_timeout(slice);
            }
        }

        self.cleanup_block_reqs(&all_reqs);
        self.record_latency(started.elapsed());
        Ok(out)
    }

    fn cleanup_block_reqs(&self, reqs: &[Arc<BlockRequest>]) {
        if reqs.is_empty() {
            return;
        }
        let mut map = self
            .requested_blocks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for r in reqs {
            r.waiters.fetch_sub(1, Ordering::AcqRel);
            if (r.is_resolved() || self.is_disconnected())
                && map.get(&r.hash).is_some_and(|cur| Arc::ptr_eq(cur, r))
            {
                map.remove(&r.hash);
            }
        }
    }

    /// Fetches transactions by hash in one `getdata` (type `Tx`) with one
    /// whole-batch 30 s stall timer (`p2p/peering.go:1575-1637`, spec 14 §4.8).
    ///
    /// Returns `(txs, had_not_found)` where missing entries are `None`; if any
    /// entry was `notfound`, `had_not_found` is `true`.
    ///
    /// # Errors
    ///
    /// Returns duplicate-request, stall, disconnect, or cancellation error.
    pub fn transactions(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
    ) -> Result<(Vec<Option<MsgTx>>, bool), AnyError> {
        let op = format!("remotepeer({}).Transactions", self.remote_addr);
        if hashes.is_empty() {
            return Ok((Vec::new(), false));
        }
        if hashes.len() as u64 > MAX_INV_PER_MSG {
            return Err(err_op(op, Kind::Invalid, "too many tx hashes in getdata"));
        }

        let mut receivers = Vec::with_capacity(hashes.len());
        let mut registered = Vec::with_capacity(hashes.len());
        {
            let mut map = self
                .requested_txs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &h in hashes {
                if map.contains_key(&h) {
                    for prev in &registered {
                        map.remove(prev);
                    }
                    return Err(err_op(
                        op,
                        Kind::Other,
                        format!("tx {h} is already being requested from this peer"),
                    ));
                }
                let (tx, rx) = bounded(1);
                map.insert(h, tx);
                registered.push(h);
                receivers.push((h, rx));
            }
        }

        let inv_list: Vec<InvVect> = hashes
            .iter()
            .map(|&h| InvVect {
                inv_type: InvType::TX,
                hash: h,
            })
            .collect();
        if let Err(err) = self.send_message(ctx, Message::GetData(MsgGetData { inv_list })) {
            let mut map = self
                .requested_txs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for h in &registered {
                map.remove(h);
            }
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let cd = ctx_done(ctx);
        let batch_deadline = after(self.lp.cfg.stall_timeout);
        let mut out = Vec::with_capacity(hashes.len());
        let mut not_found = false;
        for (idx, (_, rx)) in receivers.iter().enumerate() {
            select! {
                recv(rx) -> res => {
                    match res {
                        Ok(Some(tx_msg)) => out.push(Some(tx_msg)),
                        Ok(None) | Err(_) => {
                            out.push(None);
                            not_found = true;
                        }
                    }
                }
                recv(self.done_rx) -> _ => {
                    self.unregister_txs(&registered[idx..]);
                    return Err(self.disconnect_err());
                }
                recv(cd) -> _ => {
                    self.unregister_txs(&registered[idx..]);
                    return Err(ctx_err(ctx));
                }
                recv(batch_deadline) -> _ => {
                    self.unregister_txs(&registered[idx..]);
                    let err = err_op(op, Kind::Io, "peer appears stalled");
                    self.disconnect(Some(AnyError::new(err.to_string())));
                    return Err(err);
                }
            }
        }

        Ok((out, not_found))
    }

    fn unregister_txs(&self, hashes: &[Hash]) {
        let mut map = self
            .requested_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for h in hashes {
            map.remove(h);
        }
    }

    /// Fetches StakeShuffle mix messages by hash in one `getdata` (type `Mix`)
    /// (`p2p/peering.go:1645-1707`, Phase 10 OQ4 (a) / OQ8 (a)).
    ///
    /// # Errors
    ///
    /// Returns duplicate-request, stall, disconnect, or cancellation error.
    pub fn mix_messages(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
    ) -> Result<(Vec<Option<Message>>, bool), AnyError> {
        let op = format!("remotepeer({}).MixMessages", self.remote_addr);
        if hashes.is_empty() {
            return Ok((Vec::new(), false));
        }
        if hashes.len() as u64 > MAX_INV_PER_MSG {
            return Err(err_op(op, Kind::Invalid, "too many mix hashes in getdata"));
        }

        let mut receivers = Vec::with_capacity(hashes.len());
        let mut registered = Vec::with_capacity(hashes.len());
        {
            let mut map = self
                .requested_mix
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &h in hashes {
                if map.contains_key(&h) {
                    for prev in &registered {
                        map.remove(prev);
                    }
                    return Err(err_op(
                        op,
                        Kind::Other,
                        format!("mix msg {h} is already being requested from this peer"),
                    ));
                }
                let (tx, rx) = bounded(1);
                map.insert(h, tx);
                registered.push(h);
                receivers.push((h, rx));
            }
        }

        let inv_list: Vec<InvVect> = hashes
            .iter()
            .map(|&h| InvVect {
                inv_type: InvType::MIX,
                hash: h,
            })
            .collect();
        if let Err(err) = self.send_message(ctx, Message::GetData(MsgGetData { inv_list })) {
            let mut map = self
                .requested_mix
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for h in &registered {
                map.remove(h);
            }
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let cd = ctx_done(ctx);
        let batch_deadline = after(self.lp.cfg.stall_timeout);
        let mut out = Vec::with_capacity(hashes.len());
        let mut not_found = false;
        for (idx, (_, rx)) in receivers.iter().enumerate() {
            select! {
                recv(rx) -> res => {
                    match res {
                        Ok(Some(msg)) => out.push(Some(msg)),
                        Ok(None) | Err(_) => {
                            out.push(None);
                            not_found = true;
                        }
                    }
                }
                recv(self.done_rx) -> _ => {
                    self.unregister_mix(&registered[idx..]);
                    return Err(self.disconnect_err());
                }
                recv(cd) -> _ => {
                    self.unregister_mix(&registered[idx..]);
                    return Err(ctx_err(ctx));
                }
                recv(batch_deadline) -> _ => {
                    self.unregister_mix(&registered[idx..]);
                    let err = err_op(op, Kind::Io, "peer appears stalled");
                    self.disconnect(Some(AnyError::new(err.to_string())));
                    return Err(err);
                }
            }
        }

        Ok((out, not_found))
    }

    fn unregister_mix(&self, hashes: &[Hash]) {
        let mut map = self
            .requested_mix
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for h in hashes {
            map.remove(h);
        }
    }

    /// Fetches one version-2 committed filter (`getcfilterv2`, spec 14 §4.9).
    ///
    /// # Errors
    ///
    /// Returns duplicate-request, stall, disconnect, cancel, or GCS decode error.
    pub fn cfilter_v2(&self, ctx: &Ctx, hash: Hash) -> Result<FilterProof, AnyError> {
        let op = format!("remotepeer({}).CFilterV2({hash})", self.remote_addr);
        let rx = {
            let mut map = self
                .requested_cfilters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if map.contains_key(&hash) {
                return Err(err_op(
                    op,
                    Kind::Invalid,
                    "cfilterv2 is already being requested from this peer for this block",
                ));
            }
            let (tx, rx) = bounded(1);
            map.insert(hash, tx);
            rx
        };

        let started = Instant::now();
        if let Err(err) = self.send_message(
            ctx,
            Message::GetCFilterV2(MsgGetCFilterV2 { block_hash: hash }),
        ) {
            self.requested_cfilters
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&hash);
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        let cf = select! {
            recv(rx) -> res => res.map_err(|_| self.disconnect_err())?,
            recv(self.done_rx) -> _ => {
                self.requested_cfilters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                return Err(self.disconnect_err());
            }
            recv(cd) -> _ => {
                self.requested_cfilters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                return Err(ctx_err(ctx));
            }
            recv(deadline) -> _ => {
                self.requested_cfilters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&hash);
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
        };

        self.record_latency(started.elapsed());
        decode_filter_proof(cf, &op)
    }

    /// Fetches multiple single `getcfilterv2` filters pipelined in order
    /// (`p2p/peering.go:1776-1882`), always returning the real error on early
    /// sender exit (OQ4 (a) / Q-33(b) fix).
    ///
    /// # Errors
    ///
    /// Returns duplicate-request, stall, disconnect, cancel, or GCS decode error.
    pub fn cfilters_v2(&self, ctx: &Ctx, hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        // Register all hashes upfront before sending so duplicates fail cleanly
        // without partial nil entries (Q-33(b) fix).
        let mut entries = Vec::with_capacity(hashes.len());
        {
            let mut map = self
                .requested_cfilters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &h in hashes {
                if map.contains_key(&h) {
                    for (prev, _, _) in &entries {
                        map.remove(prev);
                    }
                    return Err(err_op(
                        format!("remotepeer({}).CFiltersV2({h})", self.remote_addr),
                        Kind::Invalid,
                        "cfilterv2 is already being requested from this peer for this block",
                    ));
                }
                let (tx, rx) = bounded(1);
                map.insert(h, tx);
                entries.push((h, rx, Instant::now()));
            }
        }

        // Send all getcfilterv2 requests (pipelined), recording each send time.
        for (h, _, sent_at) in &mut entries {
            *sent_at = Instant::now();
            if let Err(err) = self.send_message(
                ctx,
                Message::GetCFilterV2(MsgGetCFilterV2 { block_hash: *h }),
            ) {
                self.unregister_cfilters(&entries);
                return Err(err);
            }
        }

        let cd = ctx_done(ctx);
        let mut out = Vec::with_capacity(entries.len());
        for (idx, (h, rx, sent_at)) in entries.iter().enumerate() {
            let op = format!("remotepeer({}).CFiltersV2({h})", self.remote_addr);
            let remaining = self.lp.cfg.stall_timeout.saturating_sub(sent_at.elapsed());
            let deadline = after(remaining);
            let cf = select! {
                recv(rx) -> res => match res {
                    Ok(cf) => cf,
                    Err(_) => {
                        self.unregister_cfilters(&entries[idx..]);
                        return Err(self.disconnect_err());
                    }
                },
                recv(self.done_rx) -> _ => {
                    self.unregister_cfilters(&entries[idx..]);
                    return Err(self.disconnect_err());
                }
                recv(cd) -> _ => {
                    self.unregister_cfilters(&entries[idx..]);
                    return Err(ctx_err(ctx));
                }
                recv(deadline) -> _ => {
                    self.unregister_cfilters(&entries[idx..]);
                    let err = err_op(op, Kind::Io, "peer appears stalled");
                    self.disconnect(Some(AnyError::new(err.to_string())));
                    return Err(err);
                }
            };
            match decode_filter_proof(cf, &op) {
                Ok(fp) => out.push(fp),
                Err(err) => {
                    self.unregister_cfilters(&entries[idx.saturating_add(1)..]);
                    return Err(err);
                }
            }
        }
        Ok(out)
    }

    fn unregister_cfilters(&self, entries: &[(Hash, Receiver<MsgCFilterV2>, Instant)]) {
        let mut map = self
            .requested_cfilters
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (h, _, _) in entries {
            map.remove(h);
        }
    }

    /// Fetches a batch of up to 100 consecutive version-2 committed filters
    /// via `getcfsv2` (pver >= 11, ADR-0014 S13, `p2p/peering.go:1886-1940`).
    ///
    /// # Errors
    ///
    /// Returns protocol-version, duplicate-request, stall, disconnect, cancel,
    /// or GCS decode error.
    pub fn batched_cfilters_v2(
        &self,
        ctx: &Ctx,
        start_hash: Hash,
        end_hash: Hash,
    ) -> Result<Vec<FilterProof>, AnyError> {
        let op = format!("remotepeer({}).CFilterV2({start_hash})", self.remote_addr);
        if self.pver < PVER {
            return Err(err_op(
                op,
                Kind::Protocol,
                format!(
                    "protocol version {} is too low to fetch batched cfiltersv2 from this peer",
                    self.pver
                ),
            ));
        }

        let rx = {
            let mut map = self
                .requested_cfilters_many
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if map.contains_key(&start_hash) {
                return Err(err_op(
                    op,
                    Kind::Invalid,
                    "cfiltersv2 is already being requested from this peer for this block",
                ));
            }
            let (tx, rx) = bounded(1);
            map.insert(start_hash, tx);
            rx
        };

        let started = Instant::now();
        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        if let Err(err) = self.send_message(
            ctx,
            Message::GetCFsV2(MsgGetCFsV2 {
                start_hash,
                end_hash,
            }),
        ) {
            self.requested_cfilters_many
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&start_hash);
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let cfs = select! {
            recv(rx) -> res => res.map_err(|_| self.disconnect_err())?,
            recv(self.done_rx) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                return Err(self.disconnect_err());
            }
            recv(cd) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                return Err(ctx_err(ctx));
            }
            recv(deadline) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
        };

        self.record_latency(started.elapsed());
        if cfs
            .cfilters
            .first()
            .is_none_or(|cf| cf.block_hash != start_hash)
            || cfs
                .cfilters
                .last()
                .is_none_or(|cf| cf.block_hash != end_hash)
        {
            let err = err_op(
                op,
                Kind::Protocol,
                "cfiltersv2 response block hash mismatch",
            );
            self.disconnect(Some(AnyError::new(err.to_string())));
            return Err(err);
        }
        let mut out = Vec::with_capacity(cfs.cfilters.len());
        for cf in cfs.cfilters {
            out.push(decode_filter_proof(cf, &op)?);
        }
        Ok(out)
    }

    /// Fetches a batch of consecutive version-2 committed filters for the exact
    /// block `hashes` via `getcfsv2` and verifies every returned filter's
    /// `block_hash` matches the requested hash in order.
    ///
    /// # Errors
    ///
    /// Returns protocol-version, duplicate-request, stall, disconnect, cancel,
    /// block-hash mismatch, or GCS decode error.
    pub fn batched_cfilters_v2_for_hashes(
        &self,
        ctx: &Ctx,
        hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        let Some(&start_hash) = hashes.first() else {
            return Ok(Vec::new());
        };
        let end_hash = *hashes.last().unwrap_or(&start_hash);
        let op = format!("remotepeer({}).CFilterV2({start_hash})", self.remote_addr);
        if self.pver < PVER {
            return Err(err_op(
                op,
                Kind::Protocol,
                format!(
                    "protocol version {} is too low to fetch batched cfiltersv2 from this peer",
                    self.pver
                ),
            ));
        }

        let rx = {
            let mut map = self
                .requested_cfilters_many
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if map.contains_key(&start_hash) {
                return Err(err_op(
                    op,
                    Kind::Invalid,
                    "cfiltersv2 is already being requested from this peer for this block",
                ));
            }
            let (tx, rx) = bounded(1);
            map.insert(start_hash, tx);
            rx
        };

        let started = Instant::now();
        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        if let Err(err) = self.send_message(
            ctx,
            Message::GetCFsV2(MsgGetCFsV2 {
                start_hash,
                end_hash,
            }),
        ) {
            self.requested_cfilters_many
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&start_hash);
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let cfs = select! {
            recv(rx) -> res => res.map_err(|_| self.disconnect_err())?,
            recv(self.done_rx) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                return Err(self.disconnect_err());
            }
            recv(cd) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                return Err(ctx_err(ctx));
            }
            recv(deadline) -> _ => {
                self.requested_cfilters_many
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&start_hash);
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
        };

        self.record_latency(started.elapsed());
        if cfs.cfilters.len() != hashes.len() {
            let err = err_op(
                op,
                Kind::Protocol,
                format!(
                    "peer returned unexpected number of filters (got {}, want {})",
                    cfs.cfilters.len(),
                    hashes.len()
                ),
            );
            self.disconnect(Some(AnyError::new(err.to_string())));
            return Err(err);
        }
        let mut out = Vec::with_capacity(cfs.cfilters.len());
        for (cf, expected) in cfs.cfilters.into_iter().zip(hashes) {
            if cf.block_hash != *expected {
                let err = err_op(
                    op,
                    Kind::Protocol,
                    format!(
                        "cfiltersv2 block hash mismatch (got {}, want {expected})",
                        cf.block_hash
                    ),
                );
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
            out.push(decode_filter_proof(cf, &op)?);
        }
        Ok(out)
    }

    /// Switches this peer into `sendheaders` mode (`p2p/peering.go:1949-1986`).
    ///
    /// # Errors
    ///
    /// Returns stall, disconnect, or cancellation error.
    pub fn send_headers(&self, ctx: &Ctx) -> Result<(), AnyError> {
        let mut st = self
            .headers_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st.send_headers_sent {
            return Ok(());
        }
        st.send_headers_sent = true;
        drop(st);
        self.send_message(ctx, Message::SendHeaders)
    }

    /// Synchronous `getheaders` request (`p2p/peering.go:1992-2036`, spec 14 §4.10).
    ///
    /// # Errors
    ///
    /// Returns concurrent-request, stall, disconnect, or cancellation error.
    pub fn headers(
        &self,
        ctx: &Ctx,
        locators: Vec<Hash>,
        hash_stop: Hash,
    ) -> Result<Vec<BlockHeader>, AnyError> {
        let op = format!("remotepeer({}).Headers", self.remote_addr);
        let rx = {
            let mut st = self
                .headers_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if st.send_headers_sent {
                return Err(err_op(
                    op,
                    Kind::Protocol,
                    "headers already requested via sendheaders",
                ));
            }
            if st.pending.is_some() {
                return Err(err_op(
                    op,
                    Kind::Invalid,
                    "headers request already in progress",
                ));
            }
            let (tx, rx) = bounded(1);
            st.pending = Some(PendingHeaders {
                locators: Some(locators.clone()),
                tx,
            });
            rx
        };

        let started = Instant::now();
        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        let req = Message::GetHeaders(MsgGetHeaders(BlockLocator {
            protocol_version: self.pver,
            block_locator_hashes: locators,
            hash_stop,
        }));
        if let Err(err) = self.send_message(ctx, req) {
            self.headers_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending = None;
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        let res = select! {
            recv(rx) -> r => r.map_err(|_| self.disconnect_err())?,
            recv(self.done_rx) -> _ => {
                self.headers_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending = None;
                return Err(self.disconnect_err());
            }
            recv(cd) -> _ => {
                self.headers_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending = None;
                return Err(ctx_err(ctx));
            }
            recv(deadline) -> _ => {
                self.headers_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending = None;
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                return Err(err);
            }
        };

        self.record_latency(started.elapsed());
        Ok(res)
    }

    /// Sends an asynchronous `getheaders` whose reply arrives via
    /// [`LocalPeer::receive_headers_announcement`] (used after `sendheaders`
    /// and on orphan announcements, `p2p/peering.go:2043-2077`).
    ///
    /// # Errors
    ///
    /// Returns stall, disconnect, or cancellation error.
    pub fn headers_async(
        &self,
        ctx: &Ctx,
        locators: Vec<Hash>,
        hash_stop: Hash,
    ) -> Result<(), AnyError> {
        let req = Message::GetHeaders(MsgGetHeaders(BlockLocator {
            protocol_version: self.pver,
            block_locator_hashes: locators,
            hash_stop,
        }));
        self.send_message(ctx, req)
    }

    /// Appends transaction inv vectors to this peer's 100–500 ms trickle queue
    /// and records them in `invs_sent` (`p2p/peering.go:2081-2097`).
    pub fn publish_transactions(&self, tx_hashes: &[Hash]) {
        if tx_hashes.is_empty() {
            return;
        }
        let mut q = self
            .waiting_invs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for &h in tx_hashes {
            self.invs_sent.add(h);
            q.push(InvVect {
                inv_type: InvType::TX,
                hash: h,
            });
        }
    }

    /// Appends mix message inv vectors to this peer's trickle queue, rejecting
    /// peers below protocol version 10 (`p2p/peering.go:2101-2121`, OQ8 (a)).
    ///
    /// # Errors
    ///
    /// Returns `Kind::Protocol` if `self.pver < 10`.
    pub fn publish_mix_messages(&self, mix_hashes: &[Hash]) -> Result<(), AnyError> {
        if self.pver < MIX_PVER {
            return Err(err_kind(Kind::Protocol, "peer does not support mixing"));
        }
        if mix_hashes.is_empty() {
            return Ok(());
        }
        let mut q = self
            .waiting_invs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for &h in mix_hashes {
            self.invs_sent.add(h);
            q.push(InvVect {
                inv_type: InvType::MIX,
                hash: h,
            });
        }
        Ok(())
    }

    /// Adds 10 to this peer's transient ban score for an orphan header
    /// announcement (`p2p/peering.go:2154-2162`).
    ///
    /// # Errors
    ///
    /// Returns `Kind::Protocol` ("ban score reached") if score exceeds 100.
    pub fn received_orphan_header(&self) -> Result<(), AnyError> {
        let score = self
            .ban_score
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .increase_at(0, 10, now_unix_secs());
        if score > BAN_THRESHOLD {
            return Err(err_kind(Kind::Protocol, "ban score reached"));
        }
        Ok(())
    }

    /// Synchronous `getinitstate` request (`p2p/peering.go:2174-2210`).
    ///
    /// # Errors
    ///
    /// Returns duplicate-request, stall, disconnect, or cancellation error.
    pub fn get_init_state(&self, ctx: &Ctx, types: Vec<String>) -> Result<MsgInitState, AnyError> {
        let op = format!("remotepeer({}).GetInitState", self.remote_addr);
        let rx = {
            let mut slot = self
                .requested_init_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if slot.is_some() {
                return Err(err_op(
                    op,
                    Kind::Invalid,
                    "init state request already in progress",
                ));
            }
            let (tx, rx) = bounded(1);
            *slot = Some(tx);
            rx
        };

        let cd = ctx_done(ctx);
        let deadline = after(self.lp.cfg.stall_timeout);
        if let Err(err) = self.send_message(ctx, Message::GetInitState(MsgGetInitState { types })) {
            *self
                .requested_init_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            return Err(AnyError::new(format!("{op}: {err}")));
        }

        select! {
            recv(rx) -> res => res.map_err(|_| self.disconnect_err()),
            recv(self.done_rx) -> _ => {
                *self
                    .requested_init_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                Err(self.disconnect_err())
            }
            recv(cd) -> _ => {
                *self
                    .requested_init_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                Err(ctx_err(ctx))
            }
            recv(deadline) -> _ => {
                *self
                    .requested_init_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                let err = err_op(op, Kind::Io, "peer appears stalled");
                self.disconnect(Some(AnyError::new(err.to_string())));
                Err(err)
            }
        }
    }
}

/// Validates a received `headers` payload against the four protocol rules of
/// spec 14 §4.5 (also directly fuzzable by `fuzz/fuzz_targets/p2p_peer.rs`).
///
/// Guards negative `init_height` against unsigned wrap per Phase 10 OQ6 (a) /
/// Q-26 (ADR-0012 Rule 2).
///
/// # Errors
///
/// Returns the exact Go protocol-violation reason string on failure.
pub fn validate_headers_msg(
    headers: &[BlockHeader],
    is_expected: bool,
    init_height: i32,
    locators: Option<&[Hash]>,
) -> Result<(), &'static str> {
    if !is_expected {
        return Err("received unrequested headers");
    }
    if !headers.is_empty()
        && (headers.len() as u64) < MAX_BLOCK_HEADERS_PER_MSG
        && init_height > 0
        && let Some(last) = headers.last()
        && last.height < init_height as u32
    {
        return Err("peer sent too few headers");
    }
    if let (Some(locs), Some(first)) = (locators, headers.first())
        && !locs.contains(&first.prev_block)
    {
        return Err("peer sent headers that do not connect to block locators");
    }
    for pair in headers.windows(2) {
        let prev = &pair[0];
        let curr = &pair[1];
        if curr.height != prev.height.wrapping_add(1) {
            return Err("received out-of-sequence headers");
        }
    }
    if headers.len() >= 2 {
        let hashes = BlockHeader::block_hashes_batch(&headers[..headers.len().saturating_sub(1)]);
        for (hash, curr) in hashes.iter().zip(headers.iter().skip(1)) {
            if curr.prev_block != *hash {
                return Err("received out-of-sequence headers");
            }
        }
    }
    Ok(())
}

fn decode_filter_proof(cf: MsgCFilterV2, op: &str) -> Result<FilterProof, AnyError> {
    let filter = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &cf.data)
        .map_err(|e| err_op(op, Kind::Invalid, e.to_string()))?;
    Ok(FilterProof {
        filter,
        proof_index: cf.proof_index,
        proof_hashes: cf.proof_hashes,
    })
}

fn parse_or_resolve_target(
    addr: &str,
    is_proxied: bool,
) -> io::Result<(Option<IpAddr>, u16, Option<AddrMgrNetAddress>)> {
    if let Some((host, port_str)) = split_host_port(addr)
        && let Ok(port) = port_str.parse::<u16>()
    {
        if let Ok(ip) = host.parse::<IpAddr>() {
            let na = AddrBook::new_net_address(ip, port, ServiceFlag::NODE_NETWORK);
            return Ok((Some(ip), port, Some(na)));
        }
        if is_proxied {
            // OQ3 (a) / Q-12: never resolve non-IP hostname locally behind proxy.
            return Ok((None, port, None));
        }
    }
    if is_proxied {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid proxied peer address (refusing local DNS): {addr}"),
        ));
    }
    let sa = addr.to_socket_addrs()?.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("cannot resolve {addr}"),
        )
    })?;
    let na = AddrBook::new_net_address(sa.ip(), sa.port(), ServiceFlag::NODE_NETWORK);
    Ok((Some(sa.ip()), sa.port(), Some(na)))
}

struct HandshakeCancelGuard {
    completed: Arc<AtomicBool>,
    _cancel: Cancel,
}

impl HandshakeCancelGuard {
    fn new(ctx: &Ctx, stream: &TcpStream) -> Self {
        let (hs_ctx, hs_cancel) = ctx.with_cancel();
        let completed = Arc::new(AtomicBool::new(false));
        if let Ok(shutdown_stream) = stream.try_clone() {
            let completed_cb = Arc::clone(&completed);
            hs_ctx.after_func(move || {
                if !completed_cb.load(Ordering::Acquire) {
                    let _ = shutdown_stream.shutdown(Shutdown::Both);
                }
            });
        }
        Self {
            completed,
            _cancel: hs_cancel,
        }
    }

    fn disarm(self) {
        self.completed.store(true, Ordering::Release);
        drop(self);
    }
}

enum HandshakeReadError {
    UnexpectedCommand,
    Io(io::Error),
}

fn read_wire_message_deadline(
    stream: &mut TcpStream,
    pver: u32,
    net: CurrencyNet,
    ctx: &Ctx,
    deadline: Instant,
    expected_command: Option<&str>,
) -> Result<Message, HandshakeReadError> {
    let mut hdr = [0u8; MESSAGE_HEADER_SIZE];
    read_exact_deadline(stream, &mut hdr, ctx, deadline).map_err(HandshakeReadError::Io)?;
    let parsed_hdr = read_message_header(&hdr, pver, net).map_err(|e| {
        HandshakeReadError::Io(io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    })?;
    if expected_command.is_some_and(|cmd| parsed_hdr.command != cmd) {
        return Err(HandshakeReadError::UnexpectedCommand);
    }
    let total = MESSAGE_HEADER_SIZE.saturating_add(parsed_hdr.payload_len as usize);
    let mut full = vec![0u8; total];
    full[..MESSAGE_HEADER_SIZE].copy_from_slice(&hdr);
    read_exact_deadline(stream, &mut full[MESSAGE_HEADER_SIZE..], ctx, deadline)
        .map_err(HandshakeReadError::Io)?;
    let (msg, _) = read_message(&full, pver, net).map_err(|e| {
        HandshakeReadError::Io(io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
    })?;
    Ok(msg)
}

fn read_exact_deadline(
    stream: &mut TcpStream,
    mut buf: &mut [u8],
    ctx: &Ctx,
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        if ctx.is_done() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                ctx_err(ctx).to_string(),
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "handshake read deadline exceeded",
            ));
        }
        let _ = stream.set_read_timeout(Some(remaining.min(READ_POLL_SLICE)));
        match stream.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                ));
            }
            Ok(n) => {
                buf = &mut buf[n..];
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn write_all_deadline(
    stream: &mut TcpStream,
    mut buf: &[u8],
    ctx: &Ctx,
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        if ctx.is_done() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                ctx_err(ctx).to_string(),
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "handshake write deadline exceeded",
            ));
        }
        let _ = stream.set_write_timeout(Some(remaining.min(READ_POLL_SLICE)));
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => {
                buf = &buf[n..];
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(err),
        }
    }
    stream.flush()
}

fn write_all_peer_deadline(
    stream: &mut TcpStream,
    mut buf: &[u8],
    disconnected: &AtomicBool,
    deadline: Instant,
    cached_timeout: &mut Option<Duration>,
) -> io::Result<()> {
    while !buf.is_empty() {
        if disconnected.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, ERR_DISCONNECTED));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "peer write deadline exceeded",
            ));
        }
        let slice_timeout = remaining.min(READ_POLL_SLICE);
        if *cached_timeout != Some(slice_timeout) {
            let _ = stream.set_write_timeout(Some(slice_timeout));
            *cached_timeout = Some(slice_timeout);
        }
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => {
                buf = &buf[n..];
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(err) => return Err(err),
        }
    }
    stream.flush()
}

fn read_wire_message_interruptible<R: Read>(
    r: &mut R,
    pver: u32,
    net: CurrencyNet,
    disconnected: &AtomicBool,
    buf: &mut Vec<u8>,
) -> io::Result<Option<Message>> {
    const MAX_RETAINED_FRAME_BUF: usize = 256 * 1024;
    const PAYLOAD_CHUNK_SIZE: usize = 64 * 1024;
    const FRAME_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
    const FRAME_TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

    let mut hdr = [0u8; MESSAGE_HEADER_SIZE];
    // Wait indefinitely (subject to `disconnected`) for the first byte of a new
    // frame so idle peers between keep-alive pings are not dropped; once frame
    // bytes start arriving, enforce both per-read idle and total frame deadlines.
    if !read_exact_interruptible(r, &mut hdr[..1], disconnected, None, None)? {
        return Ok(None);
    }
    let frame_deadline = Instant::now().checked_add(FRAME_TOTAL_TIMEOUT);
    if !read_exact_interruptible(
        r,
        &mut hdr[1..],
        disconnected,
        Some(FRAME_IDLE_TIMEOUT),
        frame_deadline,
    )? {
        return Ok(None);
    }
    let parsed_hdr = read_message_header(&hdr, pver, net)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let payload_len = parsed_hdr.payload_len as usize;

    // Grow `buf` incrementally in <= 64 KiB chunks as payload bytes actually
    // arrive rather than eagerly committing up to ~25 MiB from an untrusted
    // 24-byte header.
    buf.clear();
    buf.extend_from_slice(&hdr);
    let mut read_so_far = 0usize;
    while read_so_far < payload_len {
        let step = payload_len
            .saturating_sub(read_so_far)
            .min(PAYLOAD_CHUNK_SIZE);
        let start = MESSAGE_HEADER_SIZE.saturating_add(read_so_far);
        buf.resize(start.saturating_add(step), 0);
        if !read_exact_interruptible(
            r,
            &mut buf[start..start.saturating_add(step)],
            disconnected,
            Some(FRAME_IDLE_TIMEOUT),
            frame_deadline,
        )? {
            return Ok(None);
        }
        read_so_far = read_so_far.saturating_add(step);
    }
    let res = read_message(buf, pver, net)
        .map(|(msg, _)| Some(msg))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
    if buf.capacity() > MAX_RETAINED_FRAME_BUF {
        *buf = Vec::with_capacity(4096);
    }
    res
}

fn read_exact_interruptible<R: Read>(
    r: &mut R,
    mut buf: &mut [u8],
    disconnected: &AtomicBool,
    idle_timeout: Option<Duration>,
    total_deadline: Option<Instant>,
) -> io::Result<bool> {
    let mut last_progress = Instant::now();
    while !buf.is_empty() {
        if disconnected.load(Ordering::Acquire) {
            return Ok(false);
        }
        match r.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                ));
            }
            Ok(n) => {
                buf = &mut buf[n..];
                last_progress = Instant::now();
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let now = Instant::now();
                if total_deadline.is_some_and(|dl| now >= dl)
                    || idle_timeout
                        .is_some_and(|t| now.saturating_duration_since(last_progress) >= t)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "wire frame read timed out",
                    ));
                }
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn format_service_flags(sf: ServiceFlag) -> String {
    if sf.0 == 0 {
        return "0x0".to_string();
    }
    let mut parts = Vec::new();
    if (sf.0 & ServiceFlag::NODE_NETWORK.0) != 0 {
        parts.push("SFNodeNetwork");
    }
    if (sf.0 & ServiceFlag::NODE_BLOOM.0) != 0 {
        parts.push("SFNodeBloom");
    }
    if (sf.0 & ServiceFlag::NODE_CF.0) != 0 {
        parts.push("SFNodeCF");
    }
    let known = ServiceFlag::NODE_NETWORK.0 | ServiceFlag::NODE_BLOOM.0 | ServiceFlag::NODE_CF.0;
    let rem = sf.0 & !known;
    let mut out = parts.join("|");
    if rem != 0 {
        if !out.is_empty() {
            out.push('|');
        }
        out.push_str(&format!("0x{rem:x}"));
    }
    out
}

fn ctx_err(ctx: &Ctx) -> AnyError {
    ctx.err()
        .map_or_else(|| AnyError::new("context canceled"), AnyError::from)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn random_u64() -> u64 {
    let mut prng = Prng::new().unwrap_or_else(|_| Prng::from_seed([0x42; 32]));
    prng.uint64()
}

#[cfg(test)]
mod nodelay_tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn default_direct_dial_sets_tcp_nodelay() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let stream =
            default_direct_dial(&Ctx::background(), &addr.to_string()).expect("direct dial");
        assert!(
            stream.nodelay().expect("nodelay query"),
            "outbound P2P sockets must enable TCP_NODELAY"
        );
    }

    #[test]
    fn proxied_parse_or_resolve_target_never_falls_through_to_local_dns() {
        for bad in [
            ":9108",
            "foo:bar:9108",
            "[foo.onion]extra:9108",
            "example.com:http",
        ] {
            let err = parse_or_resolve_target(bad, true)
                .expect_err("malformed proxied target must return InvalidInput without DNS");
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "for {bad}");
        }
        let (ip, port, na) =
            parse_or_resolve_target("example.onion:9108", true).expect("valid proxied hostname");
        assert!(ip.is_none());
        assert_eq!(port, 9108);
        assert!(na.is_none());
    }
}
