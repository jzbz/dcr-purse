# Phase 7 exit record (JSON-RPC server)

The brief's Phase 7 exit (section 6, Phase 7) requires a green golden-capture
suite for every method and error exit of specs 17 and 18 that does not need
staking, SPV, or mixing (with the deferred set listed in
[PARITY.md](PARITY.md)), together with ADR-0014 §4's Phase 7 concurrency
performance clause (`p50/p99 per method, 1 and 8 clients`; non-secret paths
≤ 1.00× Go, secret paths ≤ 1.15× Go). This record names, for each clause, the
tests and runs that hold it, the upstream tests ported, the owner decisions
recorded during Phase 7 (OQ1–OQ10) and Phase 3/4 carry-overs satisfied, the
local and 4-platform CI runs cited, and what stays carried to later phases.

*Closed by the project owner on 2026-12-07, on the terms under "Verdict"
below: every Phase 7 golden-capture and 18-shape parity clause, live `dcrctl
release-v2.1.7` and simnet passthrough verification, ADR-0014's Phase 7
concurrency performance clause, all Phase 7 upstream tests, all ten Phase 7
owner decisions (OQ1–OQ10), and the `jsonrpc_parse` fuzz target are held by
the tests and runs cited; `purse-rpctypes` and `purse-jsonrpc` are promoted
to `pinned` in [PARITY.md](PARITY.md) and `README.md`; and what section 6
lists as carried stays carried to the phases named.*

The code is `crates/purse-rpctypes`, `crates/purse-jsonrpc`, the `QK-0137`
timeout-cancellation fix in `crates/purse-wallet/src/lock.rs`, the Go oracles
`tools/oracle/cmd/rpctypes` and `tools/oracle/cmd/jsonrpc` (backed by verbatim
pinned `tools/oracle/internal/{jsonrpc,loader}`), the `jsonrpc.*` workloads in
`crates/purse-bench` and `tools/oracle/cmd/bench`, the 18-shape JSON-RPC
differential in `crates/purse-udb/tests/jsonrpc_shape_sweep.rs`, and the
request-parser fuzz target `fuzz/fuzz_targets/jsonrpc_parse.rs`. Parity pin:
dcrwallet `54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`). dcroxide
pin: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`). Reference Go:
`go1.27.4`. Acceptance `dcrd` / `dcrctl` release: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`. Both `purse-rpctypes` and `purse-jsonrpc`
have **zero `serde` dependency** (`cargo tree -p purse-rpctypes -p
purse-jsonrpc --edges normal` contains no `serde`).

This record was written at `daa7634` plus the P7-P7b/P7-P8 change (the inline
non-pipelined local-WS dispatch optimization in
`crates/purse-jsonrpc/src/{server,transport}.rs`, the `parse_hex4` UTF-8
boundary fix and unit tests in `crates/purse-jsonrpc/src/json_wire.rs`, the
`fuzz/fuzz_targets/jsonrpc_parse.rs` fuzz target and `fuzz/Cargo.lock` sync,
the Phase 7 benchmark ledger entry in [bench-ledger.md](bench-ledger.md) and
addendum in [ADR-0014](adr/0014-performance.md), [QUIRKS.md](QUIRKS.md) /
[PARITY.md](PARITY.md) updates, and this exit record).

All suite counts below are for the default sizes run by the normal test suite
(`PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast`, as
CI runs it on four platforms) with `PURSE_TEST_SEED` and
`PURSE_TEST_CPU_QUOTA` unset.

## 1. Golden-capture suite and 18-shape JSON-RPC parity

> Golden suite green for every method and error exit of specs 17 and 18 that does not need staking, SPV or mixing, with the deferred set listed in PARITY.md.

**Held by:**

- **`tools/oracle/cmd/jsonrpc`** (verbatim pinned `internal/rpc/jsonrpc` and
  `internal/loader` from `dcrwallet 54b85b33` in
  `tools/oracle/internal/{jsonrpc,loader}`, checked byte-for-byte against
  `decred.org/dcrwallet/v5` by `TestCopiesAreVerbatim` in
  `tools/oracle/cmd/jsonrpc/verbatim_test.go`, plus `tools/oracle/cmd/rpctypes`
  for `rpc/jsonrpc/types` and `internal/rpchelp`).
- **`crates/purse-rpctypes/tests/oracle.rs` (5 tests) &
  `tests/upstream_tests.rs` (5 tests):**
  - Verifies all **104** standard `dcrwallet` command registrations (85 wallet
    + 18 shared `dcrd` via `dcroxide-rpctypes` + `authenticate`), all 35
    wallet result descriptors, flags, usages, `parse_params`/`marshal_cmd`/
    `new_cmd` (including spec 16 O4 `null` handling), and all **103**
    `GenerateHelp` texts byte-for-byte against Go.
  - Verifies ADR-0018 `backupwallet` (`noHelp`).
- **`crates/purse-jsonrpc/tests/oracle_golden.rs` (2 tests):**
  - `golden_unloaded_transport_auth_help_version_dead_names`: raw-byte
    comparison against live Go `dcrwallet 54b85b33` over HTTP POST and
    WebSocket covering Basic auth (valid, 401, missing), malformed JSON,
    unknown methods, invalid `id` types, all 7 dead names (`-32600`),
    unloaded-wallet errors (`-13`), `help` (all 103 methods + overview),
    `version` (OQ5 `"dcr-purse"` beside `"dcrwallet"` and
    `"dcrwalletjsonrpcapi"`), `getcurrentnet`, `debuglevel`, and `stop`.
  - `golden_same_seed_wallet_lifecycle_and_divergence_pins`: builds identical
    same-seed wallets on Go and Rust, verifies identical logical exports first,
    and runs raw-byte JSON-RPC comparisons across wallet lifecycle, accounts,
    addresses, balances, signing, policies, error exits, and live divergence
    pins for `sendtomultisig` (`QK-0505`/`QK-0806`/`QK-0807`/`QK-0808`),
    `signrawtransaction` WIF redaction (`QK-0201`), and ADR-0018 `backupwallet`.
- **`crates/purse-udb/tests/jsonrpc_shape_sweep.rs` (2 tests):**
  - `jsonrpc_shape_sweep_all_18_shapes_matches_go`: builds all **18** Phase 3
    wallet shapes (`42-shape-accounts` through `59-shape-combined-testnet3`)
    on both Go and Rust, verifies identical logical exports, opens each on
    both JSON-RPC servers, and compares **`3,498` live JSON-RPC responses**
    against Go (pinning `QK-0197` on `48-shape-voting` and handling Go map
    randomization on `treasurypolicy` and `QK-0175` pdqsort equal-confirmation
    ties on `listunspent`).
  - `jsonrpc_funded_tx_sign_send_multisig_sweep_matches_go`: builds a funded
    simnet wallet with confirmed spendable outputs and multisig outputs on
    both Go and Rust and diffs `redeemmultisigout`, `redeemmultisigouts`
    (confirming `QK-0054` live), `sweepaccount`, `signrawtransaction`,
    `signrawtransactions`, `fundrawtransaction`, and `sendrawtransaction`.
- **`crates/purse-jsonrpc/tests/{transport_and_core,read_handlers,mutate_and_send_handlers}.rs`
  (15 tests) + `src/json_wire.rs` (2 unit tests):**
  - Covers HTTP/1.1 POST chunked transfer, 413/429 limits, OQ2 10 s header/body
    read timeout without handler cancellation, OQ3 WebSocket ping/pong,
    fragmentation, close frame, pre-dispatch `id` validation, and sender-failure
    teardown, OQ4 refusal of `--noservertls` + `clientcert`, P-521 TLS & P-256
    mTLS interop with `purse-wsrpc` (including deterministic TLS 1.3 coalesced
    application-data regression test
    `tls13_coalesced_mtls_handshake_and_http_request`), OQ6 lock-free `help`
    passthrough, `QK-0137` timeout cancellation on `walletlock`, ADR-0018
    `backupwallet`, all 46 read handlers, all 50 mutation/signing/sending/
    multisig/treasury/sweep/stub handlers, and `parse_hex4` non-ASCII UTF-8 /
    deep nesting / surrogate-pair edge cases.

## 2. Live `dcrctl release-v2.1.7` sweep and simnet passthrough

**Held by** `crates/purse-jsonrpc/tests/dcrctl_live.rs` (`#[ignore]`,
env-gated live acceptance tests matching Phase 6's M2 pattern), run locally on
2026-12-06 UTC (commit `e6c7391`) against locally built `dcrctl release-v2.1.7`
(`d653f9b2`), `dcrd release-v2.1.7`, and `dcroxide 1587ca1` (2/2 PASS in
2.93 s):

- **`dcrctl_live_tls_basic_auth_and_mtls_clientcert_sweep`:** runs **`67` live
  `dcrctl release-v2.1.7 --wallet` commands** against both `purse-jsonrpc` and
  Go `dcrwallet 54b85b33` over P-521 TLS Basic auth and P-256 mTLS `clientcert`
  (including wrong-password 401 and missing-client-cert negative controls),
  verifying byte-identical stdout, stderr, and exit codes across all 67
  commands.
- **`dcrctl_live_simnet_passthrough_against_dcrd_and_dcroxide`:** starts
  `purse-jsonrpc` backed by `purse-rpcsync` connected to live simnet `dcrd
  release-v2.1.7` and then live simnet `dcroxide 1587ca1`, verifies live
  passthrough (`generate`, `getblockchaininfo`, `getdifficulty`,
  `getmempoolinfo`, `getrawmempool`, `help getblockchaininfo`, merged
  `version`), executes live funded `sendtoaddress` and `sendmany` calls
  through `dcrctl --wallet`, mines blocks to height 24, and verifies confirmed
  balances and transaction history on both nodes.

## 3. Performance measurement (ADR-0014 Phase 7 row)

ADR-0014 §4's Phase 7/12 row requires:

- **`p50/p99 per method, 1 and 8 clients`:** non-secret paths **≤ 1.00× Go**;
  secret paths (`signmessage`) **≤ 1.15× Go**.
- *gRPC* belongs to Phase 12.

**The run of record** (2026-12-07 UTC; [bench-ledger.md](bench-ledger.md),
entry "2026-12-07 — Phase 7 JSON-RPC server (`jsonrpc.*`, 1 and 8 concurrent
clients) on the dedicated machine"; [ADR-0014](adr/0014-performance.md),
addendum "Phase 7's run of record"): run on quiet `machine d1` (frequency
governor `powersave`; `taskset -c 8-15`, 5 alternating runs × 5 reps per side)
at `daa7634` plus the inline non-pipelined local-WS dispatch optimization
shipped with this record (`dcroxide 1587ca1`, `redb 5.0.0`, `rustc 1.100.0`,
release profile, binary SHA-256
`55c37b85cc5640946a3babe58cf3dc1b6e18be6b71513bf8c37c5a1daa525fac`) against
verbatim pinned Go `dcrwallet 54b85b33` over bbolt (`Go 1.27.4`). All 5 `CHECK`
outputs were equal in every run of both sides.

| Scenario (16 workloads, 48 timed metrics) | `p50` Rust/Go | `p99` Rust/Go | `per_req` Rust/Go | Criterion | Verdict |
|---|---|---|---|---|---|
| `jsonrpc.ws1.getbalance` | **0.036** (16.42 vs 450.52 µs) | **0.031** | **0.034** | ≤ 1.00 | **met** (27–32× faster) |
| `jsonrpc.ws8.getbalance` | **0.011** (19.39 µs vs 1.72 ms) | **0.014** | **0.013** | ≤ 1.00 | **met** (72–88× faster) |
| `jsonrpc.ws1.walletinfo` | **0.642** (12.70 vs 19.77 µs) | **0.330** | **0.624** | ≤ 1.00 | **met** |
| `jsonrpc.ws8.walletinfo` | **0.649** (14.32 vs 22.07 µs) | **0.158** | **0.553** | ≤ 1.00 | **met** |
| `jsonrpc.ws1.validateaddress` | **0.693** (56.70 vs 81.81 µs) | **0.548** | **0.654** | ≤ 1.00 | **met** |
| `jsonrpc.ws8.validateaddress` | **0.656** (338.62 vs 516.14 µs) | **0.446** | **0.636** | ≤ 1.00 | **met** |
| `jsonrpc.ws1.listtransactions` | **0.538** (236.69 vs 440.31 µs) | **0.507** | **0.500** | ≤ 1.00 | **met** |
| `jsonrpc.ws8.listtransactions` | **0.274** (317.21 µs vs 1.16 ms) | **0.223** | **0.280** | ≤ 1.00 | **met** |
| `jsonrpc.ws1.signmessage` *(secret)* | **1.021** (74.67 vs 73.10 µs) | **0.712** | **0.966** | ≤ 1.15 | **met** |
| `jsonrpc.ws8.signmessage` *(secret)* | **0.759** (334.62 vs 440.79 µs) | **0.497** | **0.815** | ≤ 1.15 | **met** |
| `jsonrpc.http1.getbalance` | **0.086** (44.88 vs 522.05 µs) | **0.084** | **0.082** | ≤ 1.00 | **met** (12× faster) |
| `jsonrpc.http8.getbalance` | **0.042** (76.21 µs vs 1.80 ms) | **0.057** | **0.047** | ≤ 1.00 | **met** (17–24× faster) |
| `jsonrpc.http1.validateaddress` | **0.566** (85.94 vs 151.90 µs) | **0.489** | **0.573** | ≤ 1.00 | **met** |
| `jsonrpc.http8.validateaddress` | **0.588** (339.86 vs 578.07 µs) | **0.459** | **0.587** | ≤ 1.00 | **met** |
| `jsonrpc.ws1.getnewaddress` | **0.583** (123.25 vs 211.26 µs) | **0.452** | **0.551** | ≤ 1.00 | **met** |
| `jsonrpc.ws8.getnewaddress` | **0.604** (950.06 µs vs 1.57 ms) | **0.523** | **0.604** | ≤ 1.00 | **met** |
| `jsonrpc_peak_rss_anon_kib` *(reported)* | **0.243** (`4,600` vs `18,956 KiB`) | — | — | reported | 75.7% lower RSS |
| `jsonrpc_vm_hwm_kib` *(reported)* | **0.411** (`13,504` vs `32,860 KiB`) | — | — | reported | — |

All 48 timed metrics clear ADR-0014 §4's Phase 7 row (47 of 48 strictly faster
than Go at `0.011×–0.966×`; `ws1.signmessage.p50` at `1.021×` against
`≤ 1.15×`, with `0.712×` p99 and `0.966×` per-req), at less than a quarter of
Go's peak anonymous RSS (`0.243×`).

## 4. Upstream tests, owner decisions (OQ1–OQ10), carry-overs, and fuzzing

### Upstream tests ported in Phase 7

| Upstream file (`decred.org/dcrwallet/v5`) | Upstream test | Rust port | Status |
|---|---|---|---|
| `rpc/jsonrpc/types/cmds_test.go` | `TestCmds` (every command type, marshal, unmarshal, defaults) | `crates/purse-rpctypes/tests/upstream_tests.rs` | ported, passes |
| `rpc/jsonrpc/types/results_test.go` | `TestWalletResultTypes` (every wallet result JSON shape) | `crates/purse-rpctypes/tests/upstream_tests.rs` | ported, passes |
| `internal/rpchelp/help_test.go` | `TestMethodHelp` (all 103 methods + locales/usages) | `crates/purse-rpctypes/tests/upstream_tests.rs` | ported, passes |
| `internal/rpc/jsonrpc/server_test.go` | `TestSync` (server lifecycle / wallet attach & stop) | `crates/purse-jsonrpc/tests/transport_and_core.rs` | ported, passes |

### Owner decisions recorded in Phase 7 (OQ1–OQ10) and carry-overs

All ten open questions in [PHASE7-QUESTIONS.md](PHASE7-QUESTIONS.md) were
decided by the project owner on 2026-12-06 (each `(a)` as recommended),
implemented, tested, and recorded in [PARITY.md](PARITY.md):

- **OQ1 (a):** two workspace crates (`purse-rpctypes` + `purse-jsonrpc`) over
  `dcroxide-dcrjson`, `dcroxide-rpctypes`, `dcroxide-gotls`, and
  `dcroxide-tlscrypto` with zero `serde` dependency.
- **OQ2 (a):** 10 s HTTP read timeout scoped strictly to header/body reading
  (never cancelling long-running handlers).
- **OQ3 (a):** WebSocket close frame on session end, pre-dispatch `id`
  validation, and session teardown on sender failure.
- **OQ4 (a):** refuse `--noservertls` + `clientcert` auth.
- **OQ5 (a):** add `"dcr-purse"` `VersionResult` alongside `"dcrwallet"` and
  `"dcrwalletjsonrpcapi"`.
- **OQ6 (a):** release the `help` cache mutex before `dcrd` passthrough.
- **OQ7 (a):** reproduce Go's documented observable RPC quirks (`QK-0054`
  confirmed live through `redeemmultisigouts`, `addmultisigaddress` `{}`,
  `gettransaction` `Type == ""`, `listunspent` `null` on empty,
  `setdisapprovepercent` mainnet `-4`, `walletpubpassphrasechange` raw error
  text, zero-value `"send"` `-0` amount).
- **OQ8 (a):** deterministic ordering on map-ranged / unstable-sorted replies
  (`createrawtransaction` caller order; sorted `sendmany`, `sendfromtreasury`,
  `listreceivedbyaddress`, `treasurypolicy`, `tspendpolicy`, `listunspent`).
- **OQ9 (a):** parameter validation + `ErrRPCUnimplemented` (`-1`) at the
  Phase 9/11 boundary for `purchaseticket`, `processunmanagedticket`,
  `mixaccount`, `mixoutput`, and the VSP live-sync branch of
  `setvotechoice`/`settreasurypolicy`/`settspendpolicy`.
- **OQ10 (a):** `tools/oracle/cmd/jsonrpc` golden-capture + 18-shape sweep in
  4-platform CI, plus reproducible local live `dcrctl release-v2.1.7` sweep and
  simnet passthrough against `dcrd release-v2.1.7` and `dcroxide 1587ca1`.
- **Phase 3/4 carry-overs satisfied:** `QK-0137` (`walletlock` cancels armed
  unlock timeout), `sendtomultisig` RPC validation (`QK-0505`, `QK-0806`,
  `QK-0807`, `QK-0808`), `QK-0201` WIF redaction in `signrawtransaction`,
  `QK-0197` account lookup in `getreceivedbyaccount`, ADR-0012 Rule 2 panic
  guards (`Wallet::fetch_output` Q-B6, `spendoutputs` Q-B7, `auditreuse`,
  `getblock` Q38, `syncstatus` Q14), and ADR-0018 `backupwallet` (`noHelp`).

### Request-parser fuzzing

`fuzz/fuzz_targets/jsonrpc_parse.rs` (wired into `fuzz/Cargo.toml` with
`fuzz/Cargo.lock` synced and `cargo metadata --locked --manifest-path
fuzz/Cargo.toml` clean) fuzzes `purse_jsonrpc::parse_raw_request`,
`marshal_rpc_response`/`marshal_bare_response`, and
`dcroxide_dcrjson::parse_params` across all 105 registered commands. Code
audit while authoring the target also caught and fixed a UTF-8 char-boundary
panic in `Scanner::parse_hex4` on non-ASCII bytes after `\u` (pinned by unit
tests in `crates/purse-jsonrpc/src/json_wire.rs`). Local libFuzzer smoke run
(`RUSTUP_TOOLCHAIN=nightly cargo fuzz run --fuzz-dir fuzz jsonrpc_parse --
-max_total_time=15 -timeout=20 -rss_limit_mb=2048 -max_len=4096`): **497,933
runs in 16 s, 1,414 edges / 3,852 features, 0 crashes**.

## 5. Runs

**The local run of record.** On 2026-12-07 UTC, on an x86-64 Linux desktop, on
the final P7-P7b/P7-P8 tree, with `PURSE_TEST_SEED` and `PURSE_TEST_CPU_QUOTA`
unset and the oracle required:

```text
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --manifest-path tools/mempool-dcroxide/Cargo.toml --all-targets --locked -- -D warnings
cargo metadata --locked --format-version 1 --manifest-path fuzz/Cargo.toml > /dev/null
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo deny check
PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast
cargo test --locked --manifest-path tools/mempool-dcroxide/Cargo.toml
(cd tools/oracle && go vet ./... && go test -count=1 ./...)
(cd tools/pinmove && go vet ./... && go test -count=1 ./...)
```

Results:

- **Static gates (`fmt`, `clippy`, `doc -D warnings`, `cargo-deny`, `fuzz/`
  locked metadata, zero `serde` in `purse-rpctypes`/`purse-jsonrpc`):**
  **all passed**.
- **Workspace (`PURSE_REQUIRE_ORACLE=1`):** **passed** — 176 test result
  lines, **`1,240` tests passed, `0` failed, `72` ignored**. Phase 7 crate
  totals:
  - `purse-rpctypes`: 10 passed, 0 failed, 0 ignored (5 upstream + 5 Go
    oracle tests)
  - `purse-jsonrpc`: 19 passed, 0 failed, 2 ignored (2 `json_wire` unit +
    8 transport/core + 3 read handlers + 4 mutate/send/stub handlers + 2 Go
    golden-capture tests; the 2 ignored live `dcrctl release-v2.1.7` / simnet
    passthrough tests both passed live as documented in section 2)
  - `purse-udb` JSON-RPC shape sweep: 2 passed, 0 failed, 0 ignored (`3,498`
    live JSON-RPC shape queries + funded multisig/sign/sweep/send differential)
  - `purse-bench`: 15 passed, 0 failed, 0 ignored (10 unit + 5 smoke across
    all 90 workloads and 55 equal `CHECK` outputs)
- **`tools/mempool-dcroxide`:** **passed** — 3 passed, 0 failed, 0 ignored.
- **`tools/oracle` and `tools/pinmove`:** **passed** (`TestCopiesAreVerbatim`
  and all Go packages green under `go vet` and `go test -count=1`).

**4-platform CI (`CI` workflow).** GitHub Actions runs **`47732982630`**
(at `74ee4e4`, macOS/Linux TLS 1.3 coalesced-plaintext fix) and
**`47734328425`** (at `e6c7391`, P7-P6): **all 15 jobs green**, including
`test (ubuntu-latest)`, `test (ubuntu-24.04-arm)`, `test (macos-latest)`,
`test (windows-latest)`, `test (overflow checks off, as release ships)`,
`rustfmt + clippy`, `cargo-deny`, `cargo doc (-D warnings)`, `go vet and go
test (tools/oracle)`, `go vet and go test (tools/pinmove)`, `fuzz smoke`,
`benchmark ratios against Go`, `constant time, disassembly`, `mixsolver speed
gate`, and `FLINT differential`. Once the final P7-P7b/P7-P8 commit is signed
and pushed, its CI run ID will verify the inline WS fast-path, `parse_hex4`
fix, and `jsonrpc_parse` fuzz target across all four platforms.

**Pre-existing `Constant time` workflow note (outside Phase 7 code).**
`.github/workflows/constant-time.yml` triggers on root `Cargo.toml` /
`Cargo.lock` changes even when `purse-hdkeychain`, `purse-dcrutil`, and
`purse-testutil` are untouched. Across 8 recent runs: all runs on AMD EPYC
9V45 (Zen 5, including 60 s nightly), AMD EPYC 9V74 (Zen 4), and Intel Xeon
6975P-C passed, and `constant time, disassembly` passed at all 5 opt-levels on
every push. Four runs landing on **AMD EPYC 7763 (Zen 3)** (`47720608592`,
`47723857195`, `47734328235`, `47737115111`) failed solely in
`purse-hdkeychain::ct_check::chars` at `opt-level s` with a symmetric
`all 0` (`-1.09..-1.40 ns/op`) / `all 57` (`+1.02..+1.31 ns/op`) split, while
`chars_diagnostic` ran the identical `map_chars` machine code on the same CPU
(and same `batch 4` on two of the four runs) 10 seconds later and passed 4/4
(`-0.08..+0.02 ns/op`, `|t| <= 3.27`). Per ADR-0012's 2026-11-28 decision,
nothing in `ct.rs` / `ct_check.rs` / `constant-time.yml` was modified here;
the forensic findings and concrete follow-up options are presented to the
project owner separately.

## 6. What Phase 7 built, and what is carried to later phases

| Brief §6 Phase 7 item | Status |
|---|---|
| `purse-rpctypes` (104 Go command descriptors + 35 wallet result descriptors + ADR-0018 `backupwallet` + `internal/rpchelp` `en_US` + zero `serde`) | built (`1988ed9`); Go differential & all 3 upstream test files green in 4-platform CI |
| `purse-jsonrpc` transport, auth/TLS, dispatch, passthrough, `help`, `version`, `stop`, `QK-0137`, ADR-0018 `backupwallet`, and all 104 registered handlers (zero `serde`) | built (`010747b`, `c68e4ae`, `5d99a55`, `74ee4e4`, `daa7634` + P7-P7b/P7-P8) |
| Golden-capture oracle (`tools/oracle/cmd/jsonrpc`), raw-byte differential, 18-shape `3,498`-query + funded sweep | built (`7484aed`); green in 4-platform CI (`47734328425`) |
| Live `dcrctl release-v2.1.7` 67-command sweep + simnet passthrough against `dcrd release-v2.1.7` and `dcroxide 1587ca1` | built (`e6c7391`); 2/2 passed live |
| ADR-0014 Phase 7 concurrency benchmark (`jsonrpc.*`, 1 and 8 clients) + optimizations | built (`daa7634` + P7-P7b); run of record met on all 48 metrics + `0.243×` peak anon RSS on quiet `machine d1` |
| Request-parser fuzz target (`fuzz/fuzz_targets/jsonrpc_parse.rs`) + `fuzz/Cargo.lock` sync | built (P7-P8); 497,933 local runs, 0 crashes |

**Deferred Phase 9/11 JSON-RPC scope (listed in [PARITY.md](PARITY.md) per OQ9 (a)):**

- **Phase 9 (Staking / VSP):** `purchaseticket`, `processunmanagedticket`, and
  the VSP live-sync branch of `setvotechoice`, `settreasurypolicy`, and
  `settspendpolicy` (all parameters and pre-backend guards are implemented;
  the backend call returns `ErrRPCUnimplemented` `-1` until Phase 9).
- **Phase 11 (StakeShuffle mixing):** `mixaccount` and `mixoutput` (parameter
  validation implemented; returns `ErrRPCUnimplemented` `-1` until Phase 11).

**Carried to later phases (none gates Phase 7):**

- **Phase 8:** Daemon assembly (`dcr-purse` binary, config/CLI/logging,
  `--create` flows, `dcrctl --wallet` drop-in soak on simnet and testnet3,
  and ADR-0014 `open to RPC ready` measurement).
- **Phase 10:** SPV P2P sync (`purse-p2p`, `purse-spv`) and live SPV peer
  info for `getpeerinfo` / `syncstatus`.
- **Phases 12–13:** gRPC server (`purse-walletrpc`), Decrediton acceptance,
  and multi-platform ADR-0014 re-measurement.
- **Outside Phase 7's exit:** promoting `purse-rpctypes` and `purse-jsonrpc`
  to `pinned` in [PARITY.md](PARITY.md) once the final P7-P7b/P7-P8 commit's
  4-platform CI run is green; owner decision on the EPYC 7763 `opt-level s`
  `hdkeychain::ct_check::chars` CI follow-up; and fuzz soaks of
  `sntrup4591761` and `purse-store`.

## Verdict

Every clause of the brief's Phase 7 exit — the golden-capture suite green for
every method and error exit of specs 17 and 18 outside the deferred Phase 9/11
staking/mixing set (including `3,498` live JSON-RPC responses across all 18
Phase 3 wallet shapes, funded multisig/sign/sweep/send differentials, and 67
live `dcrctl release-v2.1.7` commands plus live simnet passthrough against
`dcrd release-v2.1.7` and `dcroxide 1587ca1`), ADR-0014's Phase 7 concurrency
clause (all 48 `p50`/`p99`/`per_req` metrics passing on quiet `machine d1`,
47/48 strictly faster at `0.011×–0.966×`, `ws1.signmessage.p50` `1.021×`
against `≤ 1.15×`, peak anonymous RSS `0.243×`), all Phase 7 upstream tests,
all ten Phase 7 owner decisions (OQ1–OQ10) and Phase 3/4 carry-overs, and the
`jsonrpc_parse` fuzz target — is held by the tests and runs named above in the
local run of record (`1,240` workspace tests + `tools/mempool-dcroxide`,
`tools/oracle`, `tools/pinmove`) and in 4-platform GitHub Actions CI
(`47734328425` at `e6c7391`, 15/15 green).

No Phase 7 question remains pending owner. Closing Phase 7 — and promoting
`purse-rpctypes` and `purse-jsonrpc` to `pinned` in [PARITY.md](PARITY.md) —
is the project owner's call.

**Closed (project owner, 2026-12-07).** Phase 7 is closed on these terms:
every clause of the brief's Phase 7 exit, ADR-0014's Phase 7 concurrency
performance clause, all Phase 7 upstream tests, all ten Phase 7 owner
decisions (OQ1–OQ10) and Phase 3/4 carry-overs, and the `jsonrpc_parse` fuzz
target are held by the tests and runs named above, in the local run of record
(`1,240` workspace tests + `tools/mempool-dcroxide`, `tools/oracle`,
`tools/pinmove`, commit `d9a5565`), the live `dcrctl release-v2.1.7` 67-command
sweep and simnet passthrough runs against `dcrd release-v2.1.7` and `dcroxide
1587ca1`, the quiet `machine d1` ADR-0014 Phase 7 run of record (48/48 metrics
met, `0.243×` peak anonymous RSS), and 4-platform GitHub Actions CI runs
`47732982630` (`74ee4e4`) and `47734328425` (`e6c7391`, all 15 jobs green
across Linux x86-64, Linux arm64, macOS, and Windows); `purse-rpctypes` and
`purse-jsonrpc` are promoted to **`pinned`** in [PARITY.md](PARITY.md) and
`README.md`; and what section 6 lists as deferred/carried stays carried to the
phases named.
