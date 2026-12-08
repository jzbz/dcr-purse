// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Decred SPV P2P protocol-11 client (`dcrwallet` `p2p/` and `lru/`), address
//! book (`dcroxide-addrmgr` verified differentially against Go `addrmgr v3.0.0`
//! per ADR-0009 Decision 5), and pure-Rust HTTPS seeder client (Phase 10,
//! spec 14, [PHASE10-QUESTIONS.md](../../docs/PHASE10-QUESTIONS.md) OQ1–OQ8).
//!
//! - **Concurrency (ADR-0008):** pure OS threads + `crossbeam-channel` + `Ctx`
//!   (zero async runtime).
//! - **Protocol discipline (OQ6 (a)):** advertises `Pver = 11` (never 12),
//!   requires `minPver = 9`, disconnects on unknown/undecodable wire commands.
//! - **Privacy & safety (OQ2–OQ5):** fixes `Q-02` (address manager saves on
//!   every restart), `Q-12` (no local DNS leak behind `--proxy`, sockets closed
//!   on failed handshake), `Q-07` (`notfound` matches both tx and mix requests),
//!   `Q-23`/`Q-38` (immediate disconnect wakeup and clean writer join), and
//!   `Q-33(b)` (`cfilters_v2` returns real errors on early sender exit).

#![forbid(unsafe_code)]

pub mod addrbook;
pub mod lru;
pub mod peer;
pub mod seeder;
pub mod version;

pub use addrbook::{AddrBook, net_addr_from_ip_port};
pub use lru::LruCache;
pub use peer::{
    DialFn, ERR_DISCONNECTED, ERR_NOT_FOUND, FilterProof, LocalPeer, MASK_GETDATA, MASK_INV,
    MessageMask, PeerConfig, RemotePeer, validate_headers_msg,
};
pub use seeder::{
    MAINNET_SEEDERS, MAX_SEEDER_BODY_BYTES, MAX_SEEDER_ENTRIES, TESTNET3_SEEDERS,
    parse_seeder_response, seed_peers, seeders_for_net,
};
pub use version::{
    BAN_THRESHOLD, INV_LRU_SIZE, MAX_INV_TRICKLE, MIN_INV_TRICKLE, MIN_PVER, MIX_PVER,
    PING_INTERVAL, PONG_TIMEOUT, PVER, STALL_TIMEOUT, build_version_msg, default_user_agent,
    is_cgnat, is_public_global_unicast, wire_addr_you,
};
