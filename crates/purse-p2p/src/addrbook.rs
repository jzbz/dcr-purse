// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Thread-safe peer address book backed by `dcroxide-addrmgr` with `peers.json`
//! v1 persistence (ADR-0009 Decision 5, Phase 10 OQ2 (a)).
//!
//! Fixes Go's `Q-02` (one-shot `Start`/`Stop` counter preventing `peers.json`
//! saves after the first syncer restart) and `Q-20(c)` (infinite spin on stale
//! bucket counters after corrupt file reset), while enforcing an IPv4/IPv6-only
//! filter so no Tor v3 entries are ever persisted or returned for protocol-11
//! peers.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Sender, bounded, select};
use dcroxide_addrmgr::{AddrManager, KnownAddressRef, NetAddress, NetAddressType, PeersLoad};
use dcroxide_wire::ServiceFlag;
use purse_logging::SubsystemLogger;

/// Periodic `peers.json` dump interval (10 minutes, matching `addrmgr`).
const DUMP_INTERVAL: Duration = Duration::from_secs(600);

/// Builds a `dcroxide_addrmgr::NetAddress` from an `IpAddr`, port, service
/// flags, and Unix-second timestamp.
#[must_use]
pub fn net_addr_from_ip_port(
    ip: IpAddr,
    port: u16,
    services: ServiceFlag,
    timestamp_secs: i64,
) -> NetAddress {
    let (addr_type, bytes) = match ip {
        IpAddr::V4(v4) => (NetAddressType::IPv4, v4.octets().to_vec()),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                (NetAddressType::IPv4, v4.octets().to_vec())
            } else {
                (NetAddressType::IPv6, v6.octets().to_vec())
            }
        }
    };
    NetAddress {
        addr_type,
        ip: bytes,
        port,
        timestamp: timestamp_secs.saturating_mul(1_000_000_000),
        services,
    }
}

/// Returns current Unix seconds.
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Thread-safe peer address book wrapping `dcroxide_addrmgr::AddrManager`.
///
/// Unlike Go's `addrmgr.AddrManager` (`Q-02`), [`AddrBook::start`] and
/// [`AddrBook::stop`] can be called across multiple `Syncer::run` cycles:
/// `peers.json` is loaded once on first start and persisted whenever dirty on
/// every 10-minute tick and on every `stop()`.
pub struct AddrBook {
    data_dir: PathBuf,
    mgr: Arc<Mutex<AddrManager>>,
    dirty: Arc<AtomicBool>,
    loaded: AtomicBool,
    log: Option<SubsystemLogger>,
    bg: Mutex<Option<(Sender<()>, JoinHandle<()>)>>,
}

impl std::fmt::Debug for AddrBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddrBook")
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl AddrBook {
    /// Creates a new address book whose `peers.json` lives in `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path, log: Option<SubsystemLogger>) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            mgr: Arc::new(Mutex::new(AddrManager::new(data_dir))),
            dirty: Arc::new(AtomicBool::new(false)),
            loaded: AtomicBool::new(false),
            log,
            bg: Mutex::new(None),
        }
    }

    /// Loads `peers.json` (if present and not already loaded) and starts the
    /// periodic 10-minute save loop. Calling `start` again after `stop`
    /// cleanly restarts the save loop (OQ2 (a), fixing `Q-02`).
    pub fn start(&self) {
        let mut bg = self.bg.lock().unwrap_or_else(PoisonError::into_inner);
        if bg.is_some() {
            return;
        }
        if !self.loaded.swap(true, Ordering::AcqRel) {
            let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
            match mgr.load_peers() {
                PeersLoad::Loaded(n) => {
                    if let Some(l) = &self.log {
                        l.info(&format!(
                            "Loaded {n} addresses from file '{}'",
                            mgr.peers_file().display()
                        ));
                    }
                }
                PeersLoad::Failed {
                    err: parse_err,
                    remove_err,
                } => {
                    if let Some(l) = &self.log {
                        l.error(&format!(
                            "Failed to parse file {}: {parse_err}",
                            mgr.peers_file().display()
                        ));
                        if let Some(rerr) = remove_err {
                            l.warn(&format!(
                                "Failed to remove corrupt peers file {}: {rerr}",
                                mgr.peers_file().display()
                            ));
                        }
                    }
                }
            }
        }

        let (stop_tx, stop_rx) = bounded::<()>(1);
        let mgr = Arc::clone(&self.mgr);
        let dirty = Arc::clone(&self.dirty);
        let log = self.log.clone();
        if let Ok(handle) = thread::Builder::new()
            .name("amgr-dump".to_string())
            .spawn(move || {
                let tick = crossbeam_channel::tick(DUMP_INTERVAL);
                loop {
                    select! {
                        recv(stop_rx) -> _ => break,
                        recv(tick) -> _ => {
                            if dirty.swap(false, Ordering::AcqRel) {
                                let mut m = mgr.lock().unwrap_or_else(PoisonError::into_inner);
                                if let Err(err) = m.save_peers() {
                                    dirty.store(true, Ordering::Release);
                                    if let Some(l) = &log {
                                        l.error(&format!("Failed to save peers.json: {err}"));
                                    }
                                }
                            }
                        }
                    }
                }
            })
        {
            *bg = Some((stop_tx, handle));
        }
    }

    /// Stops the periodic dump thread and saves `peers.json` if any changes
    /// occurred since the last save.
    pub fn stop(&self) {
        let pair = self
            .bg
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((stop_tx, handle)) = pair {
            let _ = stop_tx.send(());
            let _ = handle.join();
        }
        if let Some(l) = &self.log {
            l.info("Address manager shutting down");
        }
        if self.dirty.swap(false, Ordering::AcqRel) {
            let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
            if let Err(err) = mgr.save_peers() {
                self.dirty.store(true, Ordering::Release);
                if let Some(l) = &self.log {
                    l.error(&format!("Failed to save peers.json: {err}"));
                }
            }
        }
    }

    /// Forces a synchronous save of `peers.json` (used by tests and explicit
    /// persistence checks).
    ///
    /// # Errors
    ///
    /// Returns any file I/O or serialization error from `dcroxide-addrmgr`.
    pub fn save_now(&self) -> Result<(), String> {
        let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        mgr.save_peers()?;
        self.dirty.store(false, Ordering::Release);
        Ok(())
    }

    /// Path to `peers.json`.
    #[must_use]
    pub fn peers_file(&self) -> PathBuf {
        self.mgr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .peers_file()
            .to_path_buf()
    }

    /// Adds routable IPv4/IPv6 addresses from `src` (dropping non-IP types so
    /// protocol-11 `peers.json` never stores Tor v3 keys per ADR-0009).
    pub fn add_addresses(&self, addrs: &[NetAddress], src: &NetAddress) {
        let filtered: Vec<NetAddress> = addrs
            .iter()
            .filter(|a| matches!(a.addr_type, NetAddressType::IPv4 | NetAddressType::IPv6))
            .cloned()
            .collect();
        if filtered.is_empty() {
            return;
        }
        let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        mgr.add_addresses(&filtered, src);
        self.dirty.store(true, Ordering::Release);
    }

    /// Selects a weighted-random IPv4/IPv6 peer candidate (ADR-0009 Decision 5).
    #[must_use]
    pub fn get_address(&self) -> Option<KnownAddressRef> {
        let mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        mgr.get_address(|ty| matches!(ty, NetAddressType::IPv4 | NetAddressType::IPv6))
    }

    /// Reports whether the address book holds fewer than 1,000 addresses.
    #[must_use]
    pub fn need_more_addresses(&self) -> bool {
        self.mgr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .need_more_addresses()
    }

    /// Records a connection attempt to `na` (ignoring `ErrAddressNotFound`,
    /// matching Go `p2p/peering.go:620`).
    pub fn attempt(&self, na: &NetAddress) {
        let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        if mgr.attempt(na).is_ok() {
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// Records a completed TCP connect to `na` (ignoring `ErrAddressNotFound`).
    pub fn connected(&self, na: &NetAddress) {
        let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        if mgr.connected(na).is_ok() {
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// Promotes `na` to the tried table after handshake + policy checks pass
    /// (ignoring `ErrAddressNotFound`).
    pub fn good(&self, na: &NetAddress) {
        let mut mgr = self.mgr.lock().unwrap_or_else(PoisonError::into_inner);
        if mgr.good(na).is_ok() {
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// Convenience helper building a `NetAddress` stamped with current wall
    /// time.
    #[must_use]
    pub fn new_net_address(ip: IpAddr, port: u16, services: ServiceFlag) -> NetAddress {
        net_addr_from_ip_port(ip, port, services, now_unix_secs())
    }
}
