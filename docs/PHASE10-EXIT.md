# Phase 10 exit record (SPV — Milestone M5)

The brief's Phase 10 exit (section 6, Phase 10, Milestone M5, amended by
[ADR-0014](adr/0014-performance.md) §5 item 5 and
[ADR-0019](adr/0019-filters-below-the-birthday.md)) requires:

1. SPV peer protocol (`purse-p2p`) and SPV syncer (`purse-spv`) speaking
   Decred protocol 11 (`minPver = 9`, `Pver = 11`, never `12`), wired into
   `dcr-purse --spv` / `--spvconnect` / `--spvdisablerelaytx` and
   `purse-jsonrpc` (`getpeerinfo`, `walletinfo`).
2. ADR-0009 Open point 3 (`dcroxide-addrmgr` vs `dcrd/addrmgr/v3@v3.0.0`)
   settled by a live Go differential plus bidirectional `peers.json` v1
   interoperability.
3. Deterministic adversarial fake-peer harness (`crates/purse-spv/tests/sync_harness.rs`)
   and P2P wire/parser fuzz target (`fuzz/fuzz_targets/p2p_peer.rs`).
4. Live Milestone M5 acceptance:
   - Paired `dcr-purse --spv` vs Go `dcrwallet 54b85b33 --spv` on simnet
     against mixed live `dcrd release-v2.1.7` + `dcroxide 1587ca1` peers
     (initial sync, discovery, `walletinfo`/`getpeerinfo`/`getinfo`/`getbalance`,
     steady-state `sendheaders` receive & `inv`/`getdata` `sendtoaddress` relay,
     live `invalidateblock` reorg, birthday skip + ADR-0019 `FB2` on-demand
     `rescanwallet(1)`, zero bans/disconnects).
   - Live public `testnet3` SPV sync from genesis via live HTTPS seeders
     paired with Go `dcrwallet 54b85b33` (full 2.06M-header sync through all
     checkpoints + BLAKE3 switch + ADR-0019 below-birthday skip + steady-state
     announcements, tip/filter/balance parity, valid `peers.json`).
5. ADR-0014 Phase 10 performance run of record on a quiet dedicated machine
   (`machine d1`, on owner go-ahead): `spv.sync` **≥ 1.5× faster than Go** at
   20–150 ms RTT (plus bandwidth-capped arm), peak anonymous RSS **≤ 1.00× Go**,
   and **zero bans, unexpected disconnects, or dropped replies** across 8 live
   mixed `dcrd` + `dcroxide` serving nodes.
6. Full 4-platform CI green across Linux x86-64, Linux arm64, macOS, and
   Windows (`PURSE_REQUIRE_ORACLE=1`).

*Status: **closed (project owner, 2026-12-08)** — all exit gates met
(15/15 4-platform CI run `48168290320` at `5cc4b08` green across Linux x86-64,
Linux arm64, macOS, and Windows; ADR-0009 Open point 3 settled as Option (a);
live Milestone M5 mixed-fleet simnet and 2.06M-block public `testnet3`
acceptance passed against `dcrd release-v2.1.7`, `dcroxide 1587ca1`, and Go
`dcrwallet 54b85b33`; ADR-0014 Phase 10 quiet `machine d1` run of record met on
every clause; `purse-p2p` and `purse-spv` promoted to `pinned`; Milestone M5
reached). Carried items stay assigned to Phases 11–13 in §7 below.*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`.
Acceptance `dcrd` / `dcrctl`: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate keeps
`#![forbid(unsafe_code)]`, `missing_docs = "deny"`, and passes
`cargo deny check` with zero duplicate versions.

All nine Phase 10 open questions (OQ1–OQ9) were decided by the project owner on
2026-12-08 as recommended `(a)` ([PHASE10-QUESTIONS.md](PHASE10-QUESTIONS.md)).

## 1. P2P peer layer (`purse-p2p`), Go SPV oracle (`tools/oracle/cmd/spv`), ADR-0009 settlement, and fuzz target

- **Code (`crates/purse-p2p`):**
  - `lru::Cache` reproducing `dcrwallet/v5/lru` `limit+1` capacity (`QK-0367`,
    OQ1 (a)).
  - `AddrBook` over `dcroxide-addrmgr` with IPv4/IPv6 filtering and clean
    restart persistence (loads `peers.json` on start, saves every 10 min when
    dirty and on every clean `Syncer::run` stop/restart, fixing `QK-0362`, and
    resets corrupt files without spinning, fixing `QK-0379`, OQ2 (a)).
  - Pure-Rust HTTPS seeder (`seeder.rs`) carrying `chaincfg v3.3.0`'s three
    mainnet and three testnet3 seeder hosts (ADR-0009) over `DialFn` +
    `rustls`/`dcroxide-tlscrypto`/`webpki-roots`/`flate2` (zero new HTTP/TLS
    deps), HTTP/1.1 + `Accept-Encoding: gzip`, 1 min timeout, 4096-byte /
    16-entry cap, fresh decode struct per object, and non-200 rejection
    (OQ5 (a), `QK-0380`).
  - `LocalPeer` and `RemotePeer` speaking protocol 11 (`minPver = 9`,
    `Pver = 11`, never `12`, `/dcrwire:1.0.0/dcr-purse:<version>/` per
    ADR-0005 / OQ5 (a), `LastBlock = 0`, `Services = 0`, disconnecting on
    unknown/undecodable wire commands per OQ6 (a) / `QK-0365`, guarding
    negative `initHeight` against unsigned wrap per `QK-0377`), OS-threaded
    reader/writer/trickler/pinger (`ADR-0008`), `dcroxide-connmgr::DynamicBanScore`,
    proxy-safe dialing (skipping local DNS on non-IP `--spvconnect` hostnames
    under `--proxy` and closing sockets on failed handshakes per OQ3 (a) /
    `QK-0381`), and full transaction + mix wire request/relay plumbing
    (`MixMessages`, `PublishMixMessages`, `InvTypeMix`, `mix_hash`, `notfound`
    matching both tx and mix request tables per OQ4 (a) / OQ8 (a) / `QK-0366`).
- **Go oracle (`tools/oracle/cmd/spv`) & ADR-0009 Open point 3 settlement:**
  - `crates/purse-p2p/tests/oracle_p2p.rs` verifies protocol-11 `MsgVersion`
    payload and frame bytes across all four networks
    (`oracle_p2p_version_payloads_byte_equal`), exact `chaincfg v3.3.0` seeder
    lists (`oracle_seeders_match_chaincfg_v3_3_0`), `lru::Cache` `limit+1`
    parity (`oracle_lru_cache_q01_parity`), `DynamicBanScore` parity against
    `connmgr/v3@v3.1.4` (`oracle_ban_score_getdata_parity`), and the full
    spec 14 §12 item 6 `addrmgr v3.0.0` differential + bidirectional
    `peers.json` v1 interop (`oracle_addrmgr_v3_parity_and_peers_json_interop`).
  - **ADR-0009 Open point 3 is settled as Option (a)** ([SKEW.md](SKEW.md),
    2026-12-08 section): no new divergence beyond the four already accepted
    under ADR-0009 item 5 was found.
- **Fuzz target (`fuzz/fuzz_targets/p2p_peer.rs`):** exercises `purse-p2p` wire
  framing, `MsgVersion` / handshake decoding, `peers.json` parsing, and seeder
  HTTP/JSON response parsing cleanly (`cargo metadata --locked --manifest-path
  fuzz/Cargo.toml` verified).

## 2. SPV syncer (`purse-spv`) and adversarial harness

- **Code (`crates/purse-spv`):**
  - `Syncer` implementing `purse_wallet::NetworkBackend`, `MixingHook` seam
    (OQ8 (a)), and `Notifications` (`Synced`, `PeerConnected`,
    `PeerDisconnected`, `FetchHeadersProgress`, `FetchMissingCFilters*`,
    `DiscoverAddresses*`, `Rescan*`, `MempoolTxs`, `TipChanged`).
  - **ADR-0014 pipeline (OQ7 (a)):** unlocked header & cfilter validation and
    `ChainSwitch` (`S1–S3`), height-keyed contiguous `cfilters_in` range scans
    (`S4`), pipelined `getheaders` with `last_sent_tip` prefix deduplication
    (`S5`), sliding window `K = 40` batched `getcfsv2` (`≤ 6`/peer excluding
    the active header peer, `S6`/`S13`), latency-weighted peer pick with
    uniform-random exploration and ≥2-peer tip agreement when ≥2 peers are
    connected (`S10`), peer retention after sync (`S12`, comparing
    `peer_h = last_h.max(init_h)` and guarding `initial_sync_target_height`),
    `S15` + ADR-0019 `FB1`/`FB2`/`FB11–13` below-birthday filter skip and
    on-demand rescan/discovery fetch, and rescan optimizations `R3`/`R4`/`R5`
    (relaxed empty-range markers via `SyncBatch::set_processed_marker`)/`R6`
    (overlapped 10k-block chunks, 20k-block SPV rescan ranges when
    `progress.is_none()`)/`R7` (distinct-peer first multi-peer block fetch
    `≤ 500`/getdata)/`R8` (discovery block reuse).
  - **Steady-state & safety fixes (OQ4 (a)):** `getinitstate` tspend
    validation, `sendheaders` announcement & reorg handling, `inv`/`getdata`
    relay, condvar/deadline `acquire_cfilter_peer` without busy-spin or
    per-chunk watchdog thread spawn (`QK-0370`), unlocked `Publish*`
    broadcasting to all connected peers (`QK-0371`), and immediate disconnect
    wakeup on pending sends.
- **Adversarial deterministic integration suite (`crates/purse-spv/tests/sync_harness.rs`):**
  - `initial_sync_discovery_rescan_steady_state_and_relay`
  - `steady_state_reorg_and_loss_of_all_peers_teardown`
  - `adversarial_corrupt_cfilter_and_bad_pow_disconnected_honest_peer_completes`
  - `adr0019_below_birthday_skips_initial_cfilters_and_rescan_fetches_on_demand`
  - `cfilter_watchdog_recovers_after_stall_and_straggler_disconnected`
  - `pipelined_multi_batch_sync_keeps_healthy_peers_and_deduplicates_cfilters`
    (4,050-block 3-batch sync pinning the three live `testnet3` fixes).

## 3. Daemon and JSON-RPC wiring (`dcr-purse`, `purse-jsonrpc`, `purse-wallet`)

- **`crates/dcr-purse`:** Enabled `--spv`, `--spvconnect`, and
  `--spvdisablerelaytx` (removing the Phase 10 deferral error), wired
  `spv_loop`, `PEER`/`SYNC`/`AMGR` loggers, SOCKS5 `DialFn` propagation, and
  clean shutdown joins; verified in `crates/dcr-purse/tests/daemon_e2e.rs`.
- **`crates/purse-jsonrpc`:** Wired live `spv_peers` into `getpeerinfo` and
  `walletinfo` (`spv = true` / peer counts / versions / starting heights).
- **`crates/purse-wallet`:** Added `determine_relevant_txs`,
  `chain_switch_initial_sync`, `NetworkBackend::max_blocks_per_rescan`, and
  ADR-0014 `R5` relaxed empty-range marker commits in `rescan.rs`.

## 4. Milestone M5 live acceptance (`crates/dcr-purse/tests/m5_simnet.rs`)

Executed live on 2026-12-08 on an x86_64 Linux desktop (`dcrd release-v2.1.7`,
`dcroxide 1587ca1`, Go `dcrwallet 54b85b33`, release `dcr-purse`; env-gated
`#[ignore]` integration suite with zero hardcoded paths):

1. **`m5_live_simnet_mixed_fleet_spv_parity` — PASSED (8.70 s):**
   - Paired `dcr-purse --spv` and Go `dcrwallet 54b85b33 --spv` against live
     `dcrd release-v2.1.7` + `dcroxide 1587ca1` peers with banning enabled.
   - Verified initial sync + discovery, `walletinfo`/`getpeerinfo`/`getinfo`/
     `getbalance` parity, steady-state `sendheaders` receive + SPV
     `inv`/`getdata` `sendtoaddress` relay, live 2-block `invalidateblock`
     reorg recovery, height-25 birthday skip (pre-rescan skipping block 21) +
     ADR-0019 `FB2` on-demand `rescanwallet(1)` recovering full balance, and
     zero `banscore` / disconnects on either serving node.
2. **`m5_live_testnet3_spv_sync_from_genesis` — PASSED (release build, birth
   height `2,050,000`, paired with Go `dcrwallet 54b85b33`):**
   - Discovered live public `testnet3` peers via the live HTTPS seeders and
     synced all **2,063,243** headers from genesis through all checkpoints and
     the BLAKE3 PoW switch + ADR-0019 `FB1`/S15 below-birthday filter skip +
     cfilters `2,050,000..=2,063,243` + 12 live steady-state `sendheaders`
     blocks through `2,063,255`.
   - **Wall time:** Rust **`570.5 s`** vs Go **`1,241.3 s`** (**`0.460×` /
     2.18× faster**).
   - **Store size:** `wallet.redb` **`1.1 GiB`** vs Go `wallet.db`
     **`2.1 GiB`**.
   - Exact tip hash
     (`c5262979e9c43acdfcf1d37533447e0f46a21829c4e039944168dc047f8ed6a0`),
     `getcfilterv2`, and balance parity; valid `testnet3/peers.json`
     (`7.9 KiB`); zero warnings, errors, or disconnects across 30 minutes.

## 5. Performance (ADR-0014) — Quiet `machine d1` run of record

Executed on 2026-12-08 on quiet `machine d1` with explicit owner go-ahead
(`taskset -c 12-15`, `powersave` governor, `99.0%–99.7%` CPU idle, `0.0%`
iowait; full tables, ranges, binary SHA-256 hashes, and load averages in
[bench-ledger.md](bench-ledger.md) and [ADR-0014](adr/0014-performance.md)
Addendum 2026-12-08):

- **Session 1 (10,000-block / 100-tx 8-peer protocol-11 fleet through
  `SpvTcpRelay`, 5 alternating runs/side per arm = 40 processes,
  `birth_height = rescan_from = 0`, 100% `CHECK` equality,
  `spv_unexpected_disconnects = 0`):**
  - **20 ms RTT:** `spv.sync` **`0.369×`** (**2.71× faster**); `spv.rescan`
    **`0.486×`** (**2.06× faster**); peak `RssAnon` **`0.459×`** (`27.1 MiB` vs
    `59.2 MiB`).
  - **50 ms RTT:** `spv.sync` **`0.322×`** (**3.11× faster**); `spv.rescan`
    **`0.227×`** (**4.41× faster**); peak `RssAnon` **`0.409×`** (`24.3 MiB` vs
    `59.5 MiB`).
  - **150 ms RTT:** `spv.sync` **`0.323×`** (**3.09× faster**); `spv.rescan`
    **`0.210×`** (**4.77× faster**); peak `RssAnon` **`0.401×`** (`23.8 MiB` vs
    `59.4 MiB`).
  - **50 ms RTT + 10 Mbps/peer BW cap:** `spv.sync` **`0.536×`** (**1.87×
    faster**); `spv.rescan` **`0.325×`** (**3.07× faster**); peak `RssAnon`
    **`0.409×`** (`24.1 MiB` vs `58.8 MiB`).
- **Session 2 (8 live mixed serving nodes: 4× `dcrd release-v2.1.7` with
  banning enabled + 4× `dcroxide 1587ca1` serving 500 real PoW+PoS voted simnet
  blocks / 20 funded txs through `SpvTcpRelay`, 3 alternating runs/side per arm
  = 24 processes, 100% `CHECK` equality):** `spv.sync` **`0.570×–0.763×`**,
  peak `RssAnon` **`0.195×–0.227×`**, **`max_banscore = 0`**,
  **`ban_hits = 0`**, **`drop_hits = 0`**, **`spv_unexpected_disconnects = 0`**.
- **`S8` (parallel anchor header streams):** not needed under OQ7 (a), as
  `S1–S6 + S10 + S12–S15 + R3–R8` clears ADR-0014's `≥ 1.5×` gate by a wide
  margin on every multi-batch arm (`1.87×–3.11×`) and `2.18×` on live
  2.06M-block public `testnet3`.

## 6. 4-platform CI verification

GitHub Actions CI run `48168290320` at `5cc4b08` passed **15/15 jobs**,
including `test (ubuntu-latest)`, `test (ubuntu-24.04-arm)`,
`test (macos-latest)`, `test (windows-latest)`,
`test (overflow checks off, as release ships)`, `rustfmt + clippy`,
`cargo doc (-D warnings)`, `cargo-deny`, `tools/oracle`, `tools/pinmove`,
`FLINT differential`, `mixsolver speed gate`, `benchmark ratios against Go`,
`constant time`, and `fuzz smoke` (including `p2p_peer`).

## 7. Carried to later phases

- **Phase 11 (Mixing):** `--mixing` / `--mixchange`, `mixedSplit`, mixed
  `ticketbuyer` path, `mixaccount`/`mixoutput` JSON-RPC handlers,
  `purse-mixclient`, `dcroxide-mixing` key agreement, and in-process
  `purse-mixsolver` integration (wired onto the `purse-p2p` / `purse-spv`
  `MixingHook` seam delivered here).
- **Phase 12 (gRPC & Decrediton):** gRPC server listeners (`SpvSync` inheriting
  `LocalPeer` `DialFn` and `--spvdisablerelaytx` per OQ3 (a)), Decrediton
  launcher integration, and ADR-0005 item 10 `dcrwallet` compatibility alias
  addendum.
- **Phase 13 (Hardening & 1.0):** packet-loss SPV relay arm, paired mainnet SPV
  soak and alternating benchmark, `S14` opt-in multi-connection local-node arm,
  `cmd/treasurykey` and `cmd/repaircfilters` subtools in `crates/purse-tools`,
  and `sntrup4591761` / `purse-store` / `p2p_peer` extended fuzz soaks.
