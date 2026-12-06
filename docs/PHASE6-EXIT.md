# Phase 6 exit record (RPC-mode sync — milestone M2)

The brief's Phase 6 exit (section 6, milestone M2) has three clauses:
restoring a Go-created simnet wallet from its seed and syncing through
**both** `dcrd` and `dcroxide` (tracking sends and receives, surviving
restarts and reorgs, and matching Go `dcrwallet` and the originating Go
wallet on balances, history, and logical exports); doing the same on
**testnet3**, compared account by account with Go `dcrwallet`; and
ADR-0014 §4's Phase 6 performance clause (`RPC-mode sync and rescan` no
slower than Go). This record names, for each clause, the tests and runs
that hold it, the upstream tests ported, the owner decisions recorded
during Phase 6 (OQ1–OQ9), the local and 4-platform CI runs cited, and what
is left to later phases.

*Closed by the project owner on 2026-12-06, on the terms under "Verdict"
below: every milestone M2 exit clause, ADR-0014's Phase 6 performance
clause, and all Phase 6 upstream tests are held by the tests and runs
cited; `purse-wsrpc`, `purse-dcrd-client`, and `purse-rpcsync` are
promoted to `pinned` in [PARITY.md](PARITY.md); and what section 6 lists
as carried stays carried to the phases named.*

The code is `crates/purse-wsrpc`, `crates/purse-dcrd-client`,
`crates/purse-rpcsync`, the lightweight `TSpend` cache and RPC-discovery
optimizations in `crates/purse-wallet`, the Go oracles
`tools/oracle/cmd/wsrpc`, `tools/oracle/cmd/dcrdclient`, and
`tools/oracle/cmd/rpcsync`, and the `rpcsync.*` workloads in
`crates/purse-bench` and `tools/oracle/cmd/bench`. Parity pin: dcrwallet
`54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`). dcroxide pin:
`1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`). Reference Go:
`go1.27.4`. Acceptance `dcrd` / `dcrctl` release: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`.

This record was written at `7342c97` plus the change that fixes
`m2_testnet3`'s export projection for `cfmissing` / `received:i@` /
OQ4 (b) `extret` and adds this exit record, the Phase 6 benchmark ledger
entry, the ADR-0014 Phase 6 addendum, and cross-reference updates in
`docs/PARITY.md`, `docs/dcr-purse-project-brief.md`, and `README.md`.
GitHub Actions run `47626470337` ran on `7342c97`; the local full-workspace
run of record, the live testnet3 M2 run, and the quiet `machine d1`
ADR-0014 Phase 6 benchmark sessions ran on `7342c97` with the `m2_testnet3`
test-file projection fix (which is not compiled into `purse-bench` or any
library crate).

All suite counts below are for the default sizes run by the normal test
suite (`PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked
--no-fail-fast`, as CI runs it on four platforms) with `PURSE_TEST_SEED`
and `PURSE_TEST_CPU_QUOTA` unset.

## 1. Live simnet milestone M2 (`dcrd release-v2.1.7` and `dcroxide 1587ca1`)

> dcr-purse restores a Go-created simnet wallet from its seed, syncs through dcrd **and** through dcroxide, tracks sends and receives, survives dcrd restarts and reorgs, and agrees on balances and history with a Go dcrwallet restored from the same seed against the same chain. The scenario wallet holds only seed-derived state within the default gap limits, so both also agree on balances and mined history with the Go wallet the seed came from.

**Held by** `crates/purse-rpcsync/tests/m2_simnet.rs`
(`m2_simnet_dcrd_v2_1_7` and `m2_simnet_dcroxide_1587ca1`, env-gated
`#[ignore]` live-node tests per decided OQ8 (a)) against
`tools/oracle/cmd/rpcsync` (real Go `dcrwallet 54b85b33` `chain.Syncer` +
`wallet.Wallet` over bbolt), supplemented in 4-platform CI by:

- `crates/purse-wsrpc/tests/oracle.rs` (4 live Go oracle tests against
  `tools/oracle/cmd/wsrpc`: JSON-RPC 2.0 request/response/error/notification
  framing parity, RFC 6455 fragmentation and control frames, Basic auth,
  and live P-521 TLS + mTLS interop against Go's `crypto/tls` +
  `gorilla/websocket`).
- `crates/purse-dcrd-client/tests/oracle.rs` (3 live Go oracle tests
  against `tools/oracle/cmd/dcrdclient`: all 25 typed `dcrd` RPC request
  frames, result decoding, all 5 notification decoders, error ops/kinds,
  and live WebSocket interop).
- `crates/purse-rpcsync/tests/sync_integration.rs` (6 CI-safe in-process
  mock-`dcrd` RFC 6455 WebSocket integration tests covering genesis sync,
  discovery, `Callbacks` ordering, ADR-0019 FB1/FB11/FB13 post-genesis
  birthdays, competing-fork reorgs, `< 2000` and `2000`-header
  `getMissingHeaders` fallback with 2,000 pipelined `getcfilterv2` calls,
  unmined `relevanttxaccepted` / `manual_tickets`, `tspend`,
  `VotingHook`, `MixingHook` / `MissingOwnPr`, Q16 clean shutdown,
  `Arc`-cycle leak check, IBD polling, and `rpc_sync_loop`
  disconnect/reconnect recovery).

### What `m2_simnet` checks on both `dcrd release-v2.1.7` and `dcroxide 1587ca1`

Both live runs (2026-12-06, commit `0062928`, on an x86-64 Linux desktop
against locally built `dcrd release-v2.1.7` and `dcroxide 1587ca1` over
P-521 TLS `wss://`) passed every phase end-to-end:

1. **Originating Go wallet (Phase A):** creates Go `dcrwallet 54b85b33`
   wallet #1 from a seed on simnet, creates a second account (`acct1`),
   mines 26 blocks (maturing coinbase rewards), and sends regular
   transactions across accounts and to an external address.
2. **Same-seed restore (Phase B):** restores both Rust `purse-wallet` +
   `purse-rpcsync` and Go `dcrwallet` wallet #2 from the same seed over
   real P-521 TLS `wss://`; verifies exact equality of tip hash/height,
   discovered accounts (`0` and `1`), per-account balances (`confirms=1`
   and `confirms=0`), transaction history, and unmined sets across Rust,
   Go wallet #2, and originating Go wallet #1.
3. **Live sends and receives (Phase C):** executes live sends from Go
   wallet #2 while both wallets stay connected, mines blocks, and verifies
   equal snapshots before and after confirmation.
4. **Node restart recovery (Phase D):** stops and restarts the live `dcrd`
   / `dcroxide` daemon, mines blocks, executes another live send, and
   verifies `rpc_sync_loop` reconnects automatically and converges to
   identical balances and history.
5. **Live node reorg (Phase E):** calls `invalidateblock` to detach a
   block containing a wallet transaction, mines a 5-block competing chain
   (`height 30 → 35`), and verifies Rust logs `Reorganize from` and
   matches Go identically at `confirms=1` and `confirms=0`.
6. **Logical export parity (Phase F):** shuts down cleanly and verifies
   `purse-export 2` section counts match across `[headers]`, `[cfilters]`,
   `[blocks]`, `[txs]`, `[credits]`, `[debits]`, and `[derived]`.

## 2. Live testnet3 milestone M2 (account-by-account vs Go `dcrwallet`)

> Then the same on testnet3, compared account by account with Go.

**Held by** `crates/purse-rpcsync/tests/m2_testnet3.rs`
(`m2_testnet3_account_by_account_with_go`, env-gated `#[ignore]`
live-node test per decided OQ8 (a)) against `tools/oracle/cmd/rpcsync`.

### Live testnet3 run of record (2026-12-06)

Run in `--release` against a freshly synced local testnet3 `dcroxide
1587ca1` node over P-521 TLS `wss://`, using a fresh random 32-byte seed
funded by CPU-mining a real testnet3 block (`height 2,061,826`, hash
`be638b5a06a06e9d65d94fcf9a892c459fa1b940fff2b8ece5bbfacc09697f5e`,
coinbase tx
`0699a17a1ae1acf06dbff47fb0ad3f5bdcf4f8b96df4444e7e5dbf4bc17133cb`,
`1,123` atoms to account `0` external address `0`):

- **Converged tip:** height `2,061,834`, hash
  `44d00b920e3018ebee38582a7d615bfe7953149254814ed460ebc67fb1b734cd`
  (`birth_height = 2,036,832`).
- **Sync speed:** Rust **92.75 s** vs Go **364.60 s** (**3.93× faster**).
- **Verified equal against Go `dcrwallet 54b85b33`:**
  - All 3 BIP0044 accounts (`default` = 0, `savings` = 1, `checking` = 2)
    and all 15 derived `Ts…` external addresses (5 per account).
  - Account-by-account balances at `confirms=1` and `confirms=0`
    (`account 0`: `total = 1,123`, `immature_coinbase = 1,123`; accounts
    `1`, `2`, and `2147483647` all `0`), transaction history (`txs = 1`),
    and unmined tx set.
  - Live `NetworkBackend` capability queries (`DeploymentsQuerier`
    confirming `blake3pow`, `UsedAddressesQuerier` via live
    `existsaddresses`) and live RPC-mode rescan across 2,000 blocks.
  - Logical exports (`purse-export 2`): all **`2,061,835` `[headers]`**
    and **`2,061,835` `[blocks]`** byte-for-byte identical; all
    **`25,004` real `[cfilters]`** (genesis + `>= birth_height`, ADR-0019
    FB6 projection) byte-for-byte identical; `[credits]` and `[debits]`
    byte-for-byte identical; `[txs]` identical modulo volatile wall-clock
    `received:i@`; `[derived]` identical modulo OQ4 (b) / QK-0253
    `extret`/`intret`.

## 3. Performance measurement (ADR-0014 Phase 6 row)

ADR-0014 §4's Phase 6/8 row requires:

- **`RPC-mode sync and rescan`:** no slower than Go (**≤ 1.00× Go**).
- *`open to RPC ready`* belongs to Phase 8 once the daemon binary exists.

**The run of record** (2026-12-06 UTC; [bench-ledger.md](bench-ledger.md),
entry "2026-12-06 — Phase 6 RPC-mode sync and rescan (`rpcsync.sync`,
`rpcsync.rescan`) on the dedicated machine";
[ADR-0014](adr/0014-performance.md), addendum "Phase 6's run of record"):
run on quiet `machine d1` (frequency governor `powersave`; `taskset -c
12-15`) at `7342c97` (`dcroxide 1587ca1`, `redb 5.0.0`, `rustc 1.100.0`,
release profile, binary SHA-256
`0bbe1ff76493b3c68621998167eb6ea9ca55e75f7568824a53bb1b8e4bfd4591`)
against Go `1.27.4` / dcrwallet `54b85b33` over bbolt.

### Session 1 — 10,000-block from-genesis run of record (5 runs per side, `birth_height = rescan_from = 0`)

Shared loopback RFC 6455 mock `dcrd` (100 wallet txs across 3 SLIP0044
accounts from genesis; neither side skips cfilters; desktop 98.5%–99.1%
idle; all 2 `CHECK` outputs equal across all 10 processes):

| Workload / metric | Go median (5 runs) | Rust median (5 runs) | Rust/Go | Criterion | Verdict |
|---|---|---|---|---|---|
| `rpcsync.sync` | 525.31 ms (521.50–528.38 ms) | 347.91 ms (344.19–357.40 ms) | **0.662** | ≤ 1.00 | **met** (1.51× faster) |
| `rpcsync.rescan` | 21.46 ms (20.90–21.80 ms) | 16.28 ms (15.90–17.47 ms) | **0.759** | ≤ 1.00 | **met** (1.32× faster) |
| `rpcsync_peak_rss_anon_kib` *(reported)* | 31,096 KiB (29,852–35,452 KiB) | 13,928 KiB (13,280–14,784 KiB) | 0.448 | reported only | — |
| `rpcsync_vm_hwm_kib` *(reported)* | 49,920 KiB (46,448–54,460 KiB) | 22,100 KiB (21,432–22,880 KiB) | 0.443 | reported only | — |

### Session 2 — Live testnet3 against synced `dcroxide` (3 runs per side, ~2.06M blocks, `birth_height = rescan_from = 2,036,844`)

Synced `dcroxide 1587ca1` pinned to `taskset -c 0-7`, P-521 TLS `wss://`,
funded seed holding one mature 1,123-atom coinbase (desktop 99.2% idle
before; all 6 processes exited 0 with identical wallet digest
`1123:1123:1`, while live testnet3 advanced from `2,061,845` to
`2,061,855` across the 15-minute session):

| Workload / metric | Go median (3 runs) | Rust median (3 runs) | Rust/Go | Notes |
|---|---|---|---|---|
| `rpcsync.sync` | 104.40 s (101.61–104.88 s) | 36.03 s (35.95–37.47 s) | **0.345** | 2.90× faster (Rust skips below-birthday cfilters per ADR-0019 FB1/FB6; Go fetches all 2.06M) |
| `rpcsync.rescan` | 425.14 ms (424.20–429.18 ms) | 431.13 ms (430.70–441.49 ms) | 1.014 | ~98% server-side `dcroxide` `rescan` RPC across ~25,005 blocks (6 ms spread) |
| `rpcsync_peak_rss_anon_kib` *(reported)* | 2,511,136 KiB (2,506,560–2,523,864 KiB) | 940,752 KiB (706,232–944,056 KiB) | 0.375 | 62.5% lower peak anonymous RSS |
| `rpcsync_vm_hwm_kib` *(reported)* | 2,524,460 KiB (2,520,264–2,537,324 KiB) | 949,784 KiB (715,248–953,044 KiB) | 0.376 | — |

Both Phase 6 criteria (`rpcsync.sync` and `rpcsync.rescan`) are met on
the apples-to-apples from-genesis run of record (1.51× and 1.32× faster
than Go, at 0.448× Go's peak anonymous RSS), and confirmed at 2.06M-block
live testnet3 scale (2.90× faster sync at 0.375× Go's peak anonymous RSS).

## 4. Upstream Phase 6 tests and owner decisions (OQ1–OQ9)

### Upstream tests ported in Phase 6

Every upstream test in dcrwallet's `rpc/client/dcrd` and `chain` packages
is ported verbatim and passes on all four platforms:

| Upstream file (`decred.org/dcrwallet/v5`) | Upstream test | Rust port | Status |
|---|---|---|---|
| `rpc/client/dcrd/json_test.go` | `TestJSONCodecs` (hex, cfilter v2, hashes, headers, transactions, message arrays) | `crates/purse-dcrd-client/src/json.rs` (unit suite) | ported, passes |
| `chain/semver_test.go` | `TestSemverCompatible` | `crates/purse-rpcsync/src/semver.rs` (unit suite) | ported, passes |

### Owner decisions recorded in Phase 6 (OQ1–OQ9)

All nine open questions in [PHASE6-QUESTIONS.md](PHASE6-QUESTIONS.md)
were decided by the project owner on 2026-12-06 ("accept all
recommendations"), implemented, tested, and recorded in
[PARITY.md](PARITY.md):

- **OQ1 (a):** three separate crates (`purse-wsrpc`, `purse-dcrd-client`,
  `purse-rpcsync`) with a self-contained pure-Rust RFC 6455 client over
  `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` + `crossbeam-channel`
  (zero dcroxide pin bump, zero C deps).
- **OQ2 (a):** omit `permessage-deflate` offer; send
  `User-Agent: dcr-purse/0.1.0`.
- **OQ3 (a):** deterministic numeric-key sort for `winningtickets` (Q7);
  `json_test.go` codec parity with `Kind::Encoding` errors instead of
  panics on Q9/Q46 null/missing replies.
- **OQ4 (a):** reproduce Go's `(0, nil)` on the dead pre-DCP0001
  `dcrd.RPC.StakeDifficulty` path (Q1).
- **OQ5 (a):** configure `ClientCert`/`ClientKey` whenever non-empty
  rather than silently dropping mTLS auth when `CA` is empty (Q11).
- **OQ6 (a):** unconditional websocket close on `Syncer::run` exit (fixing
  Q16 deadlock), deterministic drop of still-queued notifications on
  client failure (Q35), and join of in-flight notification handler before
  `run` returns (Q17).
- **OQ7 (a):** explicit `CA` PEM required for `wss://` in Phase 6
  (`Kind::Invalid` if empty; optional OS root-store fallback deferred to
  Phase 12 if needed).
- **OQ8 (a):** deterministic mock-`dcrd` WebSocket suite in 4-platform CI
  plus reproducible local live-node M2 harnesses for simnet (`dcrd
  release-v2.1.7` + `dcroxide 1587ca1`) and testnet3.
- **OQ9 (a):** optional `VotingHook` / `MixingHook` traits on `Syncer` +
  lightweight `TSpend` cache in `purse-wallet` so all 5 notification paths
  are built and tested without premature Phase 9/11 code.

## 5. Runs

**The local run of record.** On 2026-12-06 UTC, on an x86-64 Linux
desktop, at `7342c97` (plus the `m2_testnet3.rs` test-projection edit and
Phase 6 documentation updates), with `PURSE_TEST_SEED` and
`PURSE_TEST_CPU_QUOTA` unset and the oracle required:

```text
PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast
cargo test --locked --manifest-path tools/mempool-dcroxide/Cargo.toml
(cd tools/oracle && go vet ./... && go test -count=1 ./...)
(cd tools/pinmove && go vet ./... && go test -count=1 ./...)
```

Results:

- **Workspace (`PURSE_REQUIRE_ORACLE=1`):** **passed** — 164 test result
  lines, **1,209 tests passed, 0 failed, 70 ignored** (ignored tests are
  live-node M2 harnesses, measurements, timing checks, frozen-vector
  regenerators, and manual `dcrd`-tree reproduction runs). Phase 6 crate
  totals:
  - `purse-wsrpc`: 11 passed, 0 failed, 0 ignored (7 unit + 4 live Go
    oracle/TLS/interop tests in `tests/oracle.rs`)
  - `purse-dcrd-client`: 12 passed, 0 failed, 0 ignored (9 unit including
    upstream `json_test.go` + 3 live Go oracle/WebSocket interop tests in
    `tests/oracle.rs`)
  - `purse-rpcsync`: 11 passed, 0 failed, 3 ignored (5 unit including
    upstream `semver_test.go` + 6 mock-`dcrd` WebSocket integration tests
    in `tests/sync_integration.rs`; the 3 ignored live-node tests —
    `m2_simnet_dcrd_v2_1_7`, `m2_simnet_dcroxide_1587ca1`, and
    `m2_testnet3_account_by_account_with_go` — all passed live as
    documented in sections 1 and 2)
  - `purse-bench`: 15 passed, 0 failed, 0 ignored (10 unit + 5 smoke
    across all 42 workloads and 50 equal `CHECK` outputs)
- **`tools/mempool-dcroxide`:** **passed** — 3 passed, 0 failed, 0 ignored.
- **`tools/oracle` and `tools/pinmove`:** **passed** (all Go packages
  green under `go vet` and `go test -count=1`).

**CI.** GitHub Actions run **`47626470337`** at `7342c97` (2026-12-06 UTC):
**all 15 jobs green**:

- `test (ubuntu-latest)` — Linux x86-64 (`cargo test --workspace` with
  `PURSE_REQUIRE_ORACLE=1` + `tools/mempool-dcroxide`)
- `test (ubuntu-24.04-arm)` — Linux arm64 (same)
- `test (macos-latest)` — macOS (same)
- `test (windows-latest)` — Windows (same)
- `test (overflow checks off, as release ships)` — Linux x86-64 with
  overflow checks disabled (same)
- `rustfmt + clippy` (root workspace, `fuzz/` locked metadata, and
  `tools/mempool-dcroxide`)
- `cargo-deny (licenses, advisories, sources, bans)`
- `cargo doc (-D warnings)`
- `go vet and go test (tools/oracle)`
- `go vet and go test (tools/pinmove)`
- `fuzz smoke (60s per target)`
- `benchmark ratios against Go (ADR-0014, 2x)`
- `constant time, disassembly (wiped base58 codecs, ADR-0012)`
- `mixsolver speed gate (ADR-0010)`
- `FLINT differential (purse-mixsolver)`

## 6. What Phase 6 built, and what is carried to later phases

| Brief §6 Phase 6 item | Status |
|---|---|
| `purse-wsrpc` (RFC 6455 WebSocket + JSON-RPC 2.0 client over `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls`) | built (`df7f6c4`, `a92fb64`, `7342c97`); Go framing + P-521/mTLS interop oracle green in 4-platform CI |
| `purse-dcrd-client` (25 typed `dcrd` RPC methods, custom codecs, 5 notification decoders, upstream `json_test.go`) | built (`767721a`); Go codec + WebSocket interop oracle green in 4-platform CI |
| `purse-rpcsync` (`Syncer`, `RpcOptions`, `Callbacks`, `semver_compatible`, `get_headers`, `get_missing_headers`, ADR-0019 FB1/FB11/FB13, 5 notification handlers, `NetworkBackend` + capability traits, `rpc_sync_loop`) | built (`13275ed`, `1411884`, `a92fb64`, `7342c97`); mock-`dcrd` 4-platform CI suite + live simnet M2 (`0062928`) + live testnet3 M2 green |
| ADR-0014 Phase 6 RPC-mode sync and rescan benchmark + optimizations | built (`a92fb64`) and measured on quiet `machine d1` (1.51× faster sync, 1.32× faster rescan from genesis; 2.90× faster live 2.06M-block testnet3 sync) |

**Carried to later phases (none gates Phase 6):**

- **Phase 7:** JSON-RPC server (`purse-rpctypes`, `purse-jsonrpc`, golden
  capture suite, and carried Phase 4/5 RPC-edge validations).
- **Phase 8:** Daemon assembly (`dcr-purse` binary, config/CLI/logging,
  SOCKS5 `Dial` wiring for `purse-wsrpc`, and ADR-0014 `open to RPC ready`
  measurement).
- **Phase 9:** Staking, VSP client, and wiring real `Wallet` voting into
  `purse-rpcsync`'s `VotingHook` (OQ9 (a)).
- **Phase 10:** SPV P2P sync (`purse-p2p`, `purse-spv`).
- **Phase 11:** StakeShuffle mixing and wiring real `Wallet` mixing into
  `purse-rpcsync`'s `MixingHook` (OQ9 (a)).
- **Phases 12–13:** gRPC server, optional OS root-store fallback for
  `wss://` with empty `CA` if gRPC `RpcSync` needs it (OQ7 (a)),
  Decrediton acceptance, and full multi-platform ADR-0014 re-measurement.
- **Outside Phase 6's exit:** promoting `purse-wsrpc`, `purse-dcrd-client`,
  and `purse-rpcsync` to `pinned` in `docs/PARITY.md` (decision at Phase 6
  close on CI run `47626470337`), and fuzz soaks of `sntrup4591761` and
  `purse-store`.

## Verdict

Every clause of the brief's Phase 6 exit (milestone M2) — restoring a
Go-created simnet wallet from seed and syncing through both `dcrd
release-v2.1.7` and `dcroxide 1587ca1` with live sends/receives, daemon
restart recovery, live reorg recovery, and logical export parity against
Go `dcrwallet 54b85b33` and the originating Go wallet; live testnet3
account-by-account parity against Go `dcrwallet 54b85b33` across
2,061,835 real headers, 25,004 real cfilters, and a real mined coinbase
(Rust 92.75 s vs Go 364.60 s, 3.93× faster); and ADR-0014's Phase 6
performance clause (`rpcsync.sync` 0.662× / 1.51× faster, `rpcsync.rescan`
0.759× / 1.32× faster, peak anonymous RSS 0.448× on 10,000 blocks from
genesis; live 2.06M-block testnet3 `rpcsync.sync` 0.345× / 2.90× faster
at 0.375× peak anonymous RSS) — together with all Phase 6 upstream tests
(`json_test.go`, `semver_test.go`) and all nine Phase 6 owner decisions
(OQ1–OQ9), is held by the tests and runs named above in the local run of
record (`1,209` workspace tests + `tools/mempool-dcroxide`, `tools/oracle`,
`tools/pinmove`) and in GitHub Actions run **`47626470337`** at `7342c97`
(all 15 jobs green across Linux x86-64, Linux arm64, macOS, and Windows).

No Phase 6 question remains pending owner. Closing Phase 6 on these terms
— carrying the items listed in section 6 to the phases named, and deciding
whether to promote `purse-wsrpc`, `purse-dcrd-client`, and `purse-rpcsync`
to `pinned` in `docs/PARITY.md` on the 4-platform CI run cited — is the
project owner's call.

**Closed (project owner, 2026-12-06).** Phase 6 is closed on these terms:
every clause of the brief's Phase 6 exit (milestone M2), ADR-0014's Phase 6
performance clause, all Phase 6 upstream tests, and all nine Phase 6 owner
decisions (OQ1–OQ9) are held by the tests and runs named above, in the
local run of record (`1,209` workspace tests + `tools/mempool-dcroxide`,
`tools/oracle`, `tools/pinmove`), live simnet and testnet3 M2 runs, and
GitHub Actions run `47626470337` at `7342c97` (all 15 jobs green across
Linux x86-64, Linux arm64, macOS, and Windows); `purse-wsrpc`,
`purse-dcrd-client`, and `purse-rpcsync` are promoted to **`pinned`** in
[PARITY.md](PARITY.md); and what section 6 lists as carried stays carried
to the phases named.
