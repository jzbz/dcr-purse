# Phase 10 — Open Questions and Decisions (SPV — Milestone M5)

Every open question in [spec 14 §12](specs/14-spv-p2p.md) (items 1–12),
ADR-0009 Open point 3 (`dcroxide-addrmgr` vs `addrmgr v3.0.0`), and the
Phase 0–9 SPV carry-overs was triaged on 2026-12-08 and **decided by the
project owner on 2026-12-08**, each as recommended **(a)** ("accept all
recommendations").

Prior ADRs already govern the fixed invariants carried into Phase 10:
- [ADR-0008](adr/0008-concurrency-model.md) + ADR-0014 addendum: pure OS
  threads + `crossbeam-channel` + `Ctx`/`Clock` (no async runtime in
  `purse-p2p` or `purse-spv`).
- [ADR-0009](adr/0009-version-skew-against-dcroxide.md) Decision 5:
  `chaincfg v3.3.0`'s 3 mainnet + 3 testnet3 HTTPS seeders as a `purse-p2p`
  constant; reuse `dcroxide-addrmgr` with an IPv4/IPv6 filter conditional on a
  Phase 10 differential against Go `dcrd/addrmgr/v3@v3.0.0`.
- [ADR-0019](adr/0019-filters-below-the-birthday.md) FB1–FB13: initial SPV
  sync fetches no filters below the wallet's birthday; rescans/discovery below
  it fetch on demand from peers, verify DCP0005 commitments, and never persist
  them.
- [ADR-0014](adr/0014-performance.md) §4 & Open point 1: Phase 10 speed target
  `≥ 1.5×` faster than Go on sync from genesis at 20–150 ms RTT, peak anonymous
  RSS `≤ 1.00×` Go, zero bans/disconnects/dropped replies; `S9 (unsplit)` and
  `R10` rejected; `S14` opt-in only.
- [ADR-0005](adr/0005-name-data-directory-and-import-front-end.md) addendum:
  P2P user agent uses `/dcrwire:1.0.0/dcr-purse:<version>/`.

## Decisions (OQ1–OQ9)

| # | Spec / Source | Question | Decision (project owner, 2026-12-08) |
|---|---|---|---|
| **OQ1** | Spec 14 §11, ADR-0008, ADR-0009 | Crate layout & dependencies | **(a)** Add two new crates: `crates/purse-p2p` (`lru::Cache` with `limit+1` per Q-01, `LocalPeer`, `RemotePeer`, pver-11 handshake, OS-threaded reader/writer/trickler/pinger, `dcroxide-connmgr::DynamicBanScore`, `dcroxide-addrmgr` + v3.0.0 Go differential, and pure-Rust HTTPS seeder over `DialFn` reusing `rustls`/`dcroxide-tlscrypto`/`webpki-roots`/`flate2` — zero new HTTP/TLS deps) and `crates/purse-spv` (`Syncer` implementing `NetworkBackend`, ADR-0014 pipeline, announcement/relay/rescan); wire `--spv`/`--spvconnect`/`--spvdisablerelaytx` in `dcr-purse` and `spv_peers` into `purse-jsonrpc`. |
| **OQ2** | Spec 14 §12 #1, #5; Q-02, Q-20(c) | Address manager restart lifetime & corrupt `peers.json` | **(a)** Fix both: load `peers.json` on start and save periodically (10 min when dirty) + on every clean `Syncer::run` stop/restart (fixing Go's one-shot counter bug), and rely on `dcroxide-addrmgr`'s non-spinning corrupt-file reset; verify `peers.json` v1 round-trip both ways against Go `addrmgr v3.0.0`. |
| **OQ3** | Spec 14 §12 #2, #3; Q-03, Q-12 | Proxy DNS leak & gRPC proxy inheritance | **(a)** Fix both privacy leaks (ADR-0012 Rule 6): when `--proxy` is active, skip local DNS resolution on non-IP `--spvconnect` hostnames and pass `host:port` directly through the SOCKS5 `DialFn`; always close the socket on failed handshake; construct `LocalPeer` so Phase 12 gRPC `SpvSync` inherits `DialFn` and `--spvdisablerelaytx`. |
| **OQ4** | Spec 14 §12 #4; Q-07, Q-10, Q-22, Q-23, Q-33(b), Q-38 | Internal hangs, leaks & `notfound` for mix messages | **(a)** Fix under ADR-0012 Rules 2 & 3: condvar/channel wait with `Ctx` in `wait_for_remote` (`Q-10`); snapshot peers outside `remotesMu` and announce to all peers in `Publish*` (`Q-22`); wake `send_message` immediately on disconnect and join writer cleanly (`Q-23`/`Q-38`); return real error on `CFiltersV2` early exit instead of nil filters (`Q-33(b)`); match `notfound` against both tx and mix request tables so `MixMessages` returns `ErrNotFound` as documented while unrequested hashes still disconnect (`Q-07`). |
| **OQ5** | Spec 14 §12 #7, #8; Q-21, ADR-0005 | UserAgent build metadata & seeder HTTP handling | **(a)** Emit `/dcrwire:1.0.0/dcr-purse:<version>/` using `purse_config::version` (e.g. `0.1.0-pre+<rev9>` in git builds, matching Go's grammar); for HTTPS seeders use HTTP/1.1 + `Accept-Encoding: gzip`, 1 min timeout, 4096-byte / 16-entry cap, clear decoded struct per object, and reject non-200 status with a warning. |
| **OQ6** | Spec 14 §12 #9, #10; Q-05, Q-26 | Protocol version & unknown-command discipline | **(a)** Advertise `Pver = 11` (never 12), `minPver = 9`, disconnect on unknown/undecodable wire commands (`Q-05`), keep `LastBlock = 0` / `Services = 0` / `getinfo.protocolversion = 11`, and guard negative `initHeight` against unsigned wrap in `Q-26` (Rule 2). |
| **OQ7** | Spec 14 §12 #12, ADR-0014 | ADR-0014 SPV pipeline scope (`S1–S15`, `R6–R8`) | **(a)** Ship ADR-0014's DO set directly in `purse-spv`: `S1–S6` (unlocked validation & `ChainSwitch`, relaxed batch durability, pipelined `getheaders`, sliding window `K = 40` `getcfsv2` `≤ 6`/peer excluding active header peer), `S10` (latency-weighted peer pick with uniform-random exploration share + ≥2-peer tip agreement when ≥2 peers connected), `S12` (keep peers after sync), `S13` (`getcfsv2` batched), `S15` + ADR-0019 `FB1`/`FB2`/`FB11–13`, and `R6–R8` (overlapped parallel matching + multi-peer block fetch `≤ 500`/getdata + discovery block reuse). Add `S8` (parallel anchor header streams) only if profiling shows `S1–S6 + S10 + S12–S15 + R6–R8` doesn't already clear `≥ 1.5×` at 20–150 ms RTT (and keep `S7`/`S9`/`S11` measure-first). |
| **OQ8** | Spec 14 §2, §4.8, §4.18 | Mixing wire seam before Phase 11 | **(a)** Include full mix wire plumbing in `purse-p2p` (`MixMessages`, `PublishMixMessages`, `InvTypeMix`, `mix_hash`, `pver >= 10`) and the `MixingHook` trait seam in `purse-spv` (matching `purse-rpcsync`), keeping `--mixing`/`--mixchange` CLI deferral until Phase 11. |
| **OQ9** | Brief §6 M5, §7 Layer 5, ADR-0014 §4 | Milestone M5 acceptance & ADR-0014 benchmark scope | **(a)** (1) 4-platform CI: `tools/oracle/cmd/spv` (`addrmgr v3.0.0` differential + `version`/locator/backoff/banscore/seeder/rescan vectors) + deterministic fake-peer adversarial harness in `purse-spv` + `fuzz/fuzz_targets/p2p_peer.rs`; (2) Live desktop acceptance: simnet paired Go vs Rust SPV against mixed `dcrd release-v2.1.7` + `dcroxide 1587ca1` peers (restore with/without birthday, sends/receives, reorg, `tspend`, `getpeerinfo`, export parity) + live `testnet3` SPV sync from genesis against public peers paired with Go; (3) ADR-0014 Phase 10 benchmark on quiet `machine d1` (on owner's go-ahead): 8 local serving nodes (`dcrd` + `dcroxide`) through a 20 / 50 / 150 ms RTT + bandwidth-cap relay (plus live testnet3 arm), gating `≥ 1.5×` speed, `≤ 1.00×` peak anonymous RSS, zero bans/disconnects/dropped replies. |

## Slice Ledger (P0–P7)

| Slice | Scope | Status |
|---|---|---|
| **P0** | Record OQ1–OQ9 (`PHASE10-QUESTIONS.md`, spec 14 §12, brief), add `dcroxide-addrmgr`/`dcroxide-connmgr` to workspace, build `tools/oracle/cmd/spv` (`addrmgr v3.0.0`, `version`, `lru`, `backoff`, `banscore`, `seeders`), verify `dcroxide-addrmgr` differential (ADR-0009 Open point 3) | done |
| **P1** | `crates/purse-p2p` (`lru::Cache`, `AddrBook` over `dcroxide-addrmgr`, HTTPS seeder, `LocalPeer`, `RemotePeer`, pver-11 handshake, OS-threaded reader/writer/trickler/pinger, request/handler state machines, `DynamicBanScore`) + fake-peer tests + `fuzz/fuzz_targets/p2p_peer.rs` | done |
| **P2** | `crates/purse-spv` core (`rescan.rs` filter matching, `NetworkBackend` impl, peer management & backoff, `getinitstate` tspend validation, `inv`/`getdata` relay, `sendheaders` announcement & reorg handling, `Notifications`) | pending |
| **P3** | `crates/purse-spv` ADR-0014 initial-sync pipeline (`S1–S6`, `S10`, `S12`, `S13`, `S15` + ADR-0019 `FB1`/`FB2`/`FB11–13`, `R6–R8`) + adversarial fake-peer integration test suite | pending |
| **P4** | Wire `--spv`, `--spvconnect`, `--spvdisablerelaytx`, `spv_loop`, `PEER`/`SYNC`/`AMGR` loggers, and `spv_peers` into `crates/dcr-purse` & `crates/purse-jsonrpc` + `daemon_e2e` SPV tests | pending |
| **P5** | Live Milestone M5 acceptance (`dcrd release-v2.1.7` + `dcroxide 1587ca1` mixed simnet + live `testnet3` paired SPV sync against Go `dcrwallet 54b85b33`) | pending |
| **P6** | ADR-0014 Phase 10 SPV benchmark harness (8 local nodes + 20/50/150 ms RTT + bandwidth-cap relay + Go counterpart) + quiet `machine d1` run of record | pending |
| **P7** | `docs/PARITY.md`, `docs/QUIRKS.md`, `docs/SKEW.md`, `docs/PHASE10-EXIT.md`, `docs/bench-ledger.md`, `README.md`, and 4-platform CI verification | pending |
