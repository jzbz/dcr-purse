// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Protocol-11 constants, user-agent formatting (ADR-0005 / Phase 10 OQ5),
//! and `version` message construction (`p2p/peering.go`, spec 14 §2.1, §3.2).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use dcroxide_wire::{
    BATCHED_CFILTERS_V2_VERSION, MIX_VERSION, MsgVersion, NetAddress, REMOVE_REJECT_VERSION,
    ServiceFlag,
};

/// Protocol version advertised by `dcr-purse` (11, `BatchedCFiltersV2Version`;
/// never 12 so peers never send `addrv2`, OQ6 (a)).
pub const PVER: u32 = BATCHED_CFILTERS_V2_VERSION;

/// Minimum remote protocol version accepted (9, `RemoveRejectVersion`).
pub const MIN_PVER: u32 = REMOVE_REJECT_VERSION;

/// Minimum protocol version required for StakeShuffle mix messages (10).
pub const MIX_PVER: u32 = MIX_VERSION;

/// Per-request reply deadline (30 s, `p2p/peering.go:52`).
pub const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Keep-alive ping interval (2 min after previous exchange completes).
pub const PING_INTERVAL: Duration = Duration::from_secs(120);

/// Keep-alive pong reply deadline (15 s).
pub const PONG_TIMEOUT: Duration = Duration::from_secs(15);

/// Minimum inventory trickle interval (100 ms).
pub const MIN_INV_TRICKLE: Duration = Duration::from_millis(100);

/// Maximum inventory trickle interval (500 ms).
pub const MAX_INV_TRICKLE: Duration = Duration::from_millis(500);

/// Ban score threshold above which a peer is disconnected (`> 100`).
pub const BAN_THRESHOLD: u32 = 100;

/// Limit parameter of per-peer `InvsSent` LRU (effective capacity 5001, Q-01).
pub const INV_LRU_SIZE: usize = 5000;

/// User agent prefix matching `dcrd/wire` (`DefaultUserAgent`).
const WIRE_UA_PREFIX: &str = "/dcrwire:1.0.0/";

/// Default P2P user agent per ADR-0005 addendum (2026-11-19) and Phase 10
/// OQ5 (a): `/dcrwire:1.0.0/dcr-purse:<semver>/`.
#[must_use]
pub fn default_user_agent() -> String {
    let raw = purse_config::version::version_string();
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        .collect();
    let ver = if clean.is_empty() { "0.1.0" } else { &clean };
    format!("{WIRE_UA_PREFIX}dcr-purse:{ver}/")
}

/// Reports whether `ip` is in IPv4 CGNAT `100.64.0.0/10` (`p2p/peering.go:201-206`).
#[must_use]
pub fn is_cgnat(ip: IpAddr) -> bool {
    let v4 = match ip {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    if let Some(v4) = v4 {
        let o = v4.octets();
        return o[0] == 100 && (64..=127).contains(&o[1]);
    }
    false
}

/// Mirrors Go `net.IP.IsPrivate()` (`net/ip.go`: RFC 1918 + RFC 4193).
#[must_use]
fn is_go_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_private();
            }
            (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Mirrors Go `net.IP.IsGlobalUnicast()` (`net/ip.go`).
#[must_use]
pub fn is_public_global_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_multicast()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_private()
                && !is_cgnat(IpAddr::V4(v4))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_global_unicast(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            let is_link_local_unicast = (seg0 & 0xffc0) == 0xfe80;
            let is_interface_local_multicast = (seg0 & 0xff0f) == 0xff01;
            let is_link_local_multicast = (seg0 & 0xff0f) == 0xff02;
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_multicast()
                && !is_link_local_unicast
                && !is_interface_local_multicast
                && !is_link_local_multicast
                && !is_go_private(IpAddr::V6(v6))
        }
    }
}

/// Encodes an `IpAddr` into the 16-byte wire format (IPv4 as `::ffff:a.b.c.d`).
#[must_use]
pub fn ip_to_wire_bytes(ip: IpAddr) -> [u8; 16] {
    match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped().octets(),
        IpAddr::V6(v6) => v6.octets(),
    }
}

/// Decodes a 16-byte wire IP address into `IpAddr` (mapping `::ffff:a.b.c.d`
/// back to `IpAddr::V4`).
#[must_use]
pub fn wire_bytes_to_ip(bytes: [u8; 16]) -> IpAddr {
    let v6 = Ipv6Addr::from(bytes);
    if let Some(v4) = v6.to_ipv4_mapped() {
        IpAddr::V4(v4)
    } else if bytes == [0u8; 16] {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V6(v6)
    }
}

/// Builds `AddrYou` for outgoing `MsgVersion` (`p2p/peering.go:208-228`),
/// hiding loopback, RFC 1918/4193 private, CGNAT, and non-global-unicast IPs.
#[must_use]
pub fn wire_addr_you(remote_ip: Option<IpAddr>, port: u16) -> NetAddress {
    match remote_ip {
        Some(ip) if is_public_global_unicast(ip) => NetAddress {
            timestamp: 0,
            services: ServiceFlag(0),
            ip: ip_to_wire_bytes(ip),
            port,
        },
        _ => NetAddress::default(),
    }
}

/// Builds an outgoing `MsgVersion` matching `p2p/peering.go:230-242` (spec 14
/// §3.2): `Services = 0`, `LastBlock = 0`, zero `AddrMe`, hidden non-public
/// `AddrYou`, `ProtocolVersion = pver`, `DisableRelayTx = disable_relay_tx`.
#[must_use]
pub fn build_version_msg(
    pver: u32,
    remote_ip: Option<IpAddr>,
    remote_port: u16,
    nonce: u64,
    timestamp: i64,
    user_agent: String,
    disable_relay_tx: bool,
) -> MsgVersion {
    MsgVersion {
        protocol_version: pver as i32,
        services: ServiceFlag(0),
        timestamp,
        addr_you: wire_addr_you(remote_ip, remote_port),
        addr_me: NetAddress::default(),
        nonce,
        user_agent,
        last_block: 0,
        disable_relay_tx,
    }
}
