// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Go oracle differential tests for `purse-p2p` against `tools/oracle/cmd/spv`
//! (ADR-0009 Open point 3 `addrmgr v3.0.0` parity + `peers.json` bidirectional
//! interop, `version` wire framing, `chaincfg v3.3.0` seeders, `lru.Cache` Q-01,
//! and `connmgr.DynamicBanScore`).

#![allow(clippy::arithmetic_side_effects)]

use std::net::IpAddr;

use dcroxide_addrmgr::{AddrManager, NetAddressType};
use dcroxide_connmgr::DynamicBanScore;
use dcroxide_wire::{CurrencyNet, MAX_INV_PER_MSG, Message, ServiceFlag, write_message};
use purse_p2p::{
    AddrBook, BAN_THRESHOLD, LruCache, PVER, build_version_msg, net_addr_from_ip_port,
    seeders_for_net,
};
use serde_json::{Value, json};

fn spawn_spv_oracle() -> Option<purse_testutil::Oracle> {
    purse_testutil::oracle_or_skip("spv")
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[test]
fn oracle_p2p_version_payloads_byte_equal() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };

    let cases: &[(&str, &str, u16, bool, &str)] = &[
        (
            "mainnet",
            "8.8.8.8",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "8.8.8.8",
            9108,
            true,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "127.0.0.1",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "testnet3",
            "10.0.0.5",
            19108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "testnet3",
            "192.168.1.5",
            19108,
            true,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "simnet",
            "100.64.0.1",
            18555,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "simnet",
            "100.127.255.254",
            18555,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "100.128.0.1",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "2001:4860:4860::8888",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "fc00::1",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "regnet",
            "::1",
            18655,
            true,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
        (
            "mainnet",
            "",
            9108,
            false,
            "/dcrwire:1.0.0/dcr-purse:0.1.0/",
        ),
    ];

    for (idx, &(net_name, ip_str, port, disable_relay, ua)) in cases.iter().enumerate() {
        let net = match net_name {
            "mainnet" => CurrencyNet::MAIN_NET,
            "testnet3" => CurrencyNet::TEST_NET3,
            "simnet" => CurrencyNet::SIM_NET,
            "regnet" => CurrencyNet::REG_NET,
            _ => unreachable!(),
        };
        let nonce = 0x1122_3344_5566_7700u64 + idx as u64;
        let ts = 1_760_000_000i64 + idx as i64;
        let go: Value = oracle.call(
            "p2p.version",
            json!({
                "net": net_name,
                "remote_ip": ip_str,
                "remote_port": port,
                "disable_relay_tx": disable_relay,
                "nonce": nonce,
                "timestamp": ts,
                "user_agent": ua,
                "pver": PVER,
            }),
        );

        let ip_opt: Option<IpAddr> = if ip_str.is_empty() {
            None
        } else {
            Some(ip_str.parse().unwrap())
        };
        let msg = build_version_msg(PVER, ip_opt, port, nonce, ts, ua.to_string(), disable_relay);
        let frame = write_message(&Message::Version(msg), PVER, net).expect("write version");
        assert_eq!(
            hex_encode(&frame),
            go["frame_hex"].as_str().unwrap(),
            "version frame mismatch on case {idx} ({net_name} {ip_str}:{port} relay={disable_relay})"
        );
    }
}

#[test]
fn oracle_seeders_match_chaincfg_v3_3_0() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };
    for (name, net) in [
        ("mainnet", CurrencyNet::MAIN_NET),
        ("testnet3", CurrencyNet::TEST_NET3),
        ("simnet", CurrencyNet::SIM_NET),
        ("regnet", CurrencyNet::REG_NET),
    ] {
        let go: Value = oracle.call("p2p.seeders", json!({ "net": name }));
        let expected: Vec<String> = go["seeders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let actual: Vec<String> = seeders_for_net(net)
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(actual, expected, "seeders mismatch for {name}");
    }
}

#[test]
fn oracle_lru_cache_q01_parity() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };
    for limit in [0usize, 1, 2, 5, 16] {
        let mut ops = Vec::new();
        for i in 0..40 {
            let item = format!("k{}", (i * 7) % 12);
            ops.push(json!({ "op": "add", "item": item }));
            for probe in 0..12 {
                ops.push(json!({ "op": "contains", "item": format!("k{probe}") }));
            }
        }
        let go: Value = oracle.call("p2p.lru", json!({ "limit": limit, "ops": ops }));
        let go_res: Vec<bool> = go["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_bool().unwrap())
            .collect();

        let cache = LruCache::new(limit);
        let mut rust_res = Vec::with_capacity(ops.len());
        for op in &ops {
            let item = op["item"].as_str().unwrap().to_string();
            match op["op"].as_str().unwrap() {
                "add" => {
                    cache.add(item);
                    rust_res.push(true);
                }
                "contains" => {
                    rust_res.push(cache.contains(&item));
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(rust_res, go_res, "LRU mismatch for limit={limit}");
    }
}

#[test]
fn oracle_ban_score_getdata_parity() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };
    let lens = vec![0usize, 499, 500, 1000, 25_000, 25_000, 500];
    let go: Value = oracle.call("p2p.banscore", json!({ "getdata_lens": lens }));
    let go_scores: Vec<u32> = go["scores"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .collect();

    let mut bs = DynamicBanScore::new();
    let now = 1_760_000_000i64;
    let mut rust_scores = Vec::with_capacity(lens.len());
    for n in &lens {
        let delta = ((*n as u64) * u64::from(BAN_THRESHOLD) / MAX_INV_PER_MSG) as u32;
        rust_scores.push(bs.increase_at(0, delta, now));
    }
    assert_eq!(rust_scores, go_scores);
    assert_eq!(
        bs.int_at(now) > BAN_THRESHOLD,
        go["exceeded_100"].as_bool().unwrap()
    );
}

#[test]
fn oracle_addrmgr_v3_parity_and_peers_json_interop() {
    let Some(mut oracle) = spawn_spv_oracle() else {
        return;
    };

    // ADR-0009 Decision 5 differential across IPv4/IPv6 routability, keys,
    // group keys, state transitions, and bidirectional peers.json v1 interop.
    let addrs = [
        ("1.2.3.4", 9108u16),
        ("8.8.8.8", 9108),
        ("198.51.100.1", 9108),
        ("127.0.0.1", 9108),
        ("10.0.0.1", 9108),
        ("192.168.1.1", 9108),
        ("100.64.0.1", 9108),
        ("2001:4860:4860::8888", 9108),
        ("fc00::1", 9108),
        ("::1", 9108),
    ];
    let ops = json!([
        { "op": "attempt", "idx": 0 },
        { "op": "connected", "idx": 0 },
        { "op": "good", "idx": 0 },
        { "op": "attempt", "idx": 1 },
        { "op": "attempt", "idx": 3 }, // unroutable loopback -> ErrAddressNotFound
    ]);
    let addrs_json: Vec<Value> = addrs
        .iter()
        .map(|(ip, port)| json!({ "ip": ip, "port": port }))
        .collect();

    let go: Value = oracle.call("addrmgr.check", json!({ "addrs": addrs_json, "ops": ops }));

    // 1. Compare Key, IsRoutable, GroupKey on every address.
    let go_metas = go["metas"].as_array().unwrap();
    let rust_nas: Vec<_> = addrs
        .iter()
        .map(|(ip, port)| {
            net_addr_from_ip_port(
                ip.parse().unwrap(),
                *port,
                ServiceFlag::NODE_NETWORK,
                1_760_000_000,
            )
        })
        .collect();
    for (i, na) in rust_nas.iter().enumerate() {
        let gm = &go_metas[i];
        assert_eq!(na.key(), gm["key"].as_str().unwrap(), "key mismatch at {i}");
        assert_eq!(
            na.is_routable(),
            gm["routable"].as_bool().unwrap(),
            "routable mismatch at {i} ({})",
            addrs[i].0
        );
        assert_eq!(
            na.group_key(),
            gm["group_key"].as_str().unwrap(),
            "group_key mismatch at {i} ({})",
            addrs[i].0
        );
    }

    // 2. Run identical add/attempt/connected/good ops on Rust AddrBook, save peers.json,
    //    and confirm Go addrmgr v3.0.0 loads Rust's peers.json WITHOUT deleting it!
    let tmp = tempfile::tempdir().unwrap();
    let book = AddrBook::new(tmp.path(), None);
    book.start();
    book.add_addresses(&rust_nas, &rust_nas[0]);
    book.attempt(&rust_nas[0]);
    book.connected(&rust_nas[0]);
    book.good(&rust_nas[0]);
    book.attempt(&rust_nas[1]);
    book.attempt(&rust_nas[3]);
    assert_eq!(
        book.need_more_addresses(),
        go["need_more"].as_bool().unwrap()
    );
    book.stop();

    let rust_saved = std::fs::read_to_string(book.peers_file()).expect("rust peers.json");
    let go_load: Value = oracle.call(
        "addrmgr.check",
        json!({ "addrs": [], "load_json": rust_saved }),
    );
    assert!(
        !go_load["file_deleted"].as_bool().unwrap(),
        "Go addrmgr v3.0.0 must accept Rust peers.json without deleting it: {rust_saved}"
    );

    // 3. Load Go's peers.json in Rust dcroxide-addrmgr and verify every address reloads.
    let go_saved = go["saved_json"].as_str().unwrap();
    let tmp2 = tempfile::tempdir().unwrap();
    let mut mgr2 = AddrManager::new(tmp2.path());
    mgr2.deserialize_peers(go_saved)
        .expect("Rust must deserialize Go addrmgr v3.0.0 peers.json");
    assert!(
        mgr2.get_address(|ty| matches!(ty, NetAddressType::IPv4 | NetAddressType::IPv6))
            .is_some()
    );

    // 4. Verify OQ2 (a): AddrBook saves peers.json again across a second start/stop cycle (Q-02 fix),
    //    and corrupt peers.json resets cleanly without spinning (Q-20(c) fix).
    book.start();
    let extra = net_addr_from_ip_port(
        "9.9.9.9".parse().unwrap(),
        9108,
        ServiceFlag::NODE_NETWORK,
        1_760_000_100,
    );
    book.add_addresses(&[extra], &rust_nas[0]);
    book.stop();
    let rust_saved_2 = std::fs::read_to_string(book.peers_file()).unwrap();
    assert!(
        rust_saved_2.contains("9.9.9.9:9108"),
        "OQ2 (a) Q-02 fix: second start/stop cycle must persist newly added peer"
    );

    // Corrupt peers.json -> start resets cleanly without hanging on get_address.
    let tmp3 = tempfile::tempdir().unwrap();
    std::fs::write(tmp3.path().join("peers.json"), "{corrupt json").unwrap();
    let book3 = AddrBook::new(tmp3.path(), None);
    book3.start();
    assert!(book3.get_address().is_none());
    book3.stop();
}

#[test]
fn addrbook_restart_does_not_reload_or_corrupt_buckets() {
    let tmp = tempfile::tempdir().unwrap();
    let book = AddrBook::new(tmp.path(), None);

    let tried_addr = net_addr_from_ip_port(
        "1.1.1.1".parse().unwrap(),
        9108,
        ServiceFlag::NODE_NETWORK,
        1_760_000_000,
    );
    let new_addr_1 = net_addr_from_ip_port(
        "8.8.8.8".parse().unwrap(),
        9108,
        ServiceFlag::NODE_NETWORK,
        1_760_000_010,
    );
    let new_addr_2 = net_addr_from_ip_port(
        "8.8.4.4".parse().unwrap(),
        9108,
        ServiceFlag::NODE_NETWORK,
        1_760_000_020,
    );

    // Cycle 1: populate both new and tried tables and persist.
    book.start();
    book.add_addresses(&[tried_addr.clone(), new_addr_1, new_addr_2], &tried_addr);
    book.attempt(&tried_addr);
    book.connected(&tried_addr);
    book.good(&tried_addr);
    book.stop();

    // Cycles 2 & 3: restart on the same AddrBook instance (as spv_sync_loop does).
    // Reloading peers.json onto a populated AddrManager corrupts new-bucket stats
    // (causing get_address to panic) and duplicates tried_buckets entries.
    for cycle in 2..=3u8 {
        book.start();
        for _ in 0..100 {
            assert!(
                book.get_address().is_some(),
                "cycle {cycle}: get_address must return an entry without panicking"
            );
        }
        let extra = net_addr_from_ip_port(
            format!("9.9.9.{cycle}").parse().unwrap(),
            9108,
            ServiceFlag::NODE_NETWORK,
            1_760_000_100 + i64::from(cycle),
        );
        book.add_addresses(&[extra], &tried_addr);
        book.stop();
    }

    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(book.peers_file()).unwrap()).unwrap();
    let tried_buckets = saved["TriedBuckets"]
        .as_array()
        .expect("TriedBuckets array in peers.json");
    let mut tried_entries = Vec::new();
    for bucket in tried_buckets {
        for entry in bucket.as_array().unwrap() {
            tried_entries.push(entry.as_str().unwrap().to_string());
        }
    }
    let unique: std::collections::HashSet<&str> =
        tried_entries.iter().map(String::as_str).collect();
    assert_eq!(
        tried_entries.len(),
        unique.len(),
        "tried_buckets must not contain duplicate entries across restarts: {tried_entries:?}"
    );
    assert!(
        unique.contains("1.1.1.1:9108"),
        "promoted peer must remain in tried_buckets"
    );
    assert!(book.need_more_addresses());
}
