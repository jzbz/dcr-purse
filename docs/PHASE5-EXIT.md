# Phase 5 exit record (chain processing and wallet core)

The brief's Phase 5 exit (section 6) has five clauses in its exit sentence,
as dated notes of 2026-11-21, 2026-11-22, and 2026-11-28 place them,
together with ADR-0014's Phase 5 performance row, ADR-0002's open items 3
and 4, ADR-0015 / D11's bounded notification server, ADR-0019's birthday
filter rules (FB2/FB3/FB6/FB9/FB11–FB13), and the upstream `wallet/`
unit tests belonging to Phase 5. This record names, for each, the tests
that hold it, what they compare, the benchmark run of record, the owner
decisions recorded during Phase 5 (OQ1–OQ12), the local and 4-platform CI
runs cited, and what is left to later phases.

*Closed by the project owner on 2026-12-06, on the terms under "Verdict"
below: every exit clause, ADR-0014's Phase 5 performance row, all Phase 5
upstream tests, and ADR-0002 open items 3 and 4 are held by the tests and
runs cited; `purse-chain` is promoted to `pinned` in [PARITY.md](PARITY.md);
and what section 8 lists as carried stays carried to the phases named.*

The code is `crates/purse-chain` (OQ1 (a)), Phase 5's slice of
`crates/purse-wallet` (over `purse-udb` and `purse-store`), ADR-0019 FB6's
`[cfilters]` export projection in `crates/purse-export-check`, the Phase 5
operation-script runner additions and Go chain/wallet oracles in
`tools/oracle/cmd/chain` and `tools/oracle/cmd/oprunner`, the nightly
reopen-after-write workflow in `.github/workflows/nightly.yml`, and the
`restore.*` benchmarks in `crates/purse-bench` and
`tools/oracle/cmd/bench`. Parity pin: dcrwallet `54b85b33`
(`54b85b336077587eaf20112dc695355ce06fc76e`). dcroxide pin: `1587ca1`
(`1587ca1917c120f18e9be40917b1ebc6f3b197fa`). Reference Go: `go1.27.4`.
Store engine: `redb = "=5.0.0"`.

This record was written at `6eeb505` plus the documentation-only change
that adds it and updates cross-references in
`docs/dcr-purse-project-brief.md`, `docs/PHASE5-QUESTIONS.md`,
`docs/PARITY.md`, and `README.md`. Every code test, local run, benchmark
run of record (`f29f3f6`, which differs from `6eeb505` only in P9b's
documentation commit and `fuzz/Cargo.lock`), and 4-platform CI run cited
below ran on `6eeb505` (or `f29f3f6`).

All suite counts below are for the default sizes run by the normal test
suite (`PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked
--no-fail-fast`, as CI runs it on four platforms) with `PURSE_TEST_SEED`
and `PURSE_TEST_CPU_QUOTA` unset.

## 1. Recorded simnet history replay (equal exports and notification sequences)

> replaying a recorded simnet history (including reorgs, tickets, votes and revocations) through Go and Rust wallets with a scripted fake backend yields equal logical exports *(for a wallet born after genesis, under the projection of ADR-0019's open question FB6, the store keeping no fetched committed filter below the birthday)* and equal notification sequences

**Held by** `crates/purse-wallet/tests/p8_exit_scenarios_oracle.rs`
(`simnet_history_reorg_tickets_votes_revocations_matches_go`) against
`tools/oracle/cmd/chain` (`wallet.p8.simnet_history` in `p8.go`),
supplemented by:

- `crates/purse-wallet/tests/p4_oracle.rs` (`wallet.p4.notifications`,
  live Go differential across all four networks for `NotificationServer`
  streams: `TransactionNotifications`, `AccountNotifications`,
  `ConfirmationNotifications`, `MainTipChangedNotifications`, and
  `RemovedTransactionNotifications`, OQ6 (a)) and `tests/p4_notifications.rs`
  (7 tests covering ADR-0015 / D11 bounded per-client 8 MiB queues, 256 MiB
  global budget, drop-furthest-behind overflow with `ResourceExhausted`,
  rendezvous `MainTipChangedNotifications`, and `Ctx::after_func`
  cancellation).
- `crates/purse-wallet/tests/p5_oracle.rs` (`wallet.p5.chain_switch`, live
  Go differential across all four networks covering `ChainSwitch`, mined
  `AddTransaction`, competing forks, and pinning OQ5 (b) rollback
  notification discard and OQ9 (a) detached empty-block rescan marker
  advancement) and `tests/p5_chain_proc.rs` (5 tests including upstream
  `TestReorg` and ADR-0019 FB11/FB12/FB13 filter resolution).
- `crates/purse-export-check/src/lib.rs`
  (`fb6_cfilters_projection_matches_adr_0019`) verifying `Export::project_cfilters_fb6()`.
- `crates/purse-udb/tests/oracle.rs` (`go_corpus_scripts_match_go`, now
  running 21 whole Go corpus scripts / 988 operations equal including
  `23-wallet-phase5.json` with 13 Phase 5 wallet-session ops and scripted
  backend replay).

### What `simnet_history_reorg_tickets_votes_revocations_matches_go` checks

Replays a deterministic 20-block simnet chain history with two accounts
(`default` and `account-1`), regular receives and spends, stake ticket
purchases (`SStx`), votes (`SSGen`, passing simnet `TicketMaturity = 16`),
revocations (`SSRtx`), a competing-fork reorg, an unmined double-spend
eviction, an explicit `AbandonTransaction` (`RemovedTransactionNotification`),
and `RescanFromHeight(0)` in two modes:

1. **Genesis-birthday mode:** exact Go/Rust equality on all four
   notification streams (transaction, account, confirmation, removed
   transaction), per-account balances, `StakeInfo` (`voted = 1`,
   `revoked = 1`, `total_subsidy = 500_000`), and observable logical
   exports (ADR-0001).
2. **Post-genesis height-3 birthday mode:** node-side cfilters below height
   3 withheld from storage and fetched on demand during rescan without
   persisting (ADR-0019 FB2/FB3), with Go and Rust logical exports equal
   under `Export::project_cfilters_fb6()` and equal notification streams,
   balances, and `StakeInfo`.

## 2. Mainnet and testnet3 header validation (EMA, ASERT, and transition)

> header validation agrees with Go on mainnet and testnet3 header ranges covering both difficulty algorithms and the transition

**Held by** `crates/purse-chain/tests/oracle.rs` (7 live Go oracle tests
against `tools/oracle/cmd/chain`), `crates/purse-chain/tests/unit.rs`
(6 tests), and `crates/purse-chain/tests/upstream_sidechains.rs` (5 tests):

- `mainnet_and_testnet3_ema_to_asert_transition_matches_go`: exercises
  mainnet and testnet3 header ranges spanning both the pre-DCP0011
  BLAKE-256 EMA difficulty algorithm and the post-DCP0011 BLAKE3 ASERT
  algorithm across the transition boundary, including ASERT transition-block
  bad-bits rejection and post-transition BLAKE3 PoW verification on both
  networks.
- `unmodified_mainnet_and_testnet3_pow_and_sdiff_match_go`: verifies PoW
  header checks and DCP0001 PoS stake difficulty (`CalcNextRequiredStakeDifficulty`)
  on unmodified mainnet and testnet3 chain parameters against Go.
- `regnet_ema_difficulty_matches_go` and
  `simnet_asert_and_pos_difficulty_matches_go`: additional network coverage
  for EMA, ASERT, and PoS stake difficulty.
- `validate_functions_match_go`, `deployments_and_checkpoints_match_go`,
  and `sidechain_evaluate_best_chain_matches_go`: differential coverage for
  DCP0005 cfilter v2 commitments, pre-DCP0005 cfilter hashes, hardcoded
  deployments (`DCP0001`–`DCP0003`, `DCP0010`, `DCP0012`), checkpoints, and
  sidechain forest evaluation across all four networks.

## 3. Same-seed restore across both discovery variants and gap limits

> restoring the same seed against the same scripted history finds, on both sides, the same accounts, last-used indexes and coin type, through both discovery variants (exists-address index and committed filters, spec 09 §4.16), at the default gap limits and at small and raised ones

**Held by** `crates/purse-wallet/tests/p8_exit_scenarios_oracle.rs`
(`same_seed_restore_discovery_matrix_matches_go`) against
`tools/oracle/cmd/chain` (`wallet.p8.same_seed_restore`), supplemented by
`crates/purse-wallet/tests/p6_oracle.rs` (`wallet.p6.rescan_discovery`,
all four networks, including live pinning of OQ2 (b) true binary search
past account 20 and OQ3 (b) `continue` past 500 matching blocks) and
`crates/purse-wallet/tests/p6_rescan_discovery.rs` (6 tests).

The matrix restores fresh Go and Rust wallets from the same seed across
**4 cases × 2 discovery variants (`exists-address` + `cfilter`) = 8
differentials**, asserting identical `CoinType`, account properties,
last-used external/internal indexes, balances, and observable logical
exports (pinning QK-0760 / OQ11 (a) on legacy-to-SLIP0044 auto-upgrade):

| Case | Gap / acct gap | Coin type path | What it checks |
|---|---|---|---|
| Default + auto-upgrade | `20 / 10` | Legacy → SLIP0044 | Auto-upgrades unused legacy wallet to SLIP0044 and discovers accounts/addresses |
| Default legacy preserved | `20 / 10` | Legacy kept | Finds legacy usage and preserves legacy coin type |
| Small gap cutoff | `5 / 3` | SLIP0044 | Stops discovery at small address and account gap boundaries (hidden account beyond `[0, 2*3)` not found on either side) |
| Raised gap past defaults | `35 / 15` | SLIP0044 | Discovers addresses and accounts beyond default `20 / 10` gaps |

## 4. `wallet`-level query sweep over Phase 3's wallet shapes

> also a sweep of the `wallet`-level query methods returning equal results on the wallet shapes Phase 3 builds, moved here from Phase 3's exit

**Held by** `crates/purse-wallet/tests/p3_queries.rs`
(`p3_wallet_query_sweep_over_phase3_shapes_matches_go`, plus
`list_unspent_tie_order_is_deterministic_oq8`) against `tools/oracle/cmd/chain`
(`wallet.p3.query_sweep`), supplemented by
`crates/purse-wallet/tests/p2_oracle.rs` (`wallet.p2.lifecycle`,
`wallet.p2.filters`, `wallet.p2.policies` across all four networks) and
`crates/purse-wallet/tests/p2_lifecycle.rs` (5 tests).

Runs the wallet-level query surface (`AccountProperties`, `Accounts`,
`AccountBalances`, `ListTransactions`, `GetTransactions`, `GetTransaction`,
`ListSinceBlock`, `ListUnspent`, `ListAddressTransactions`,
`TotalReceivedForAccounts`, `TxConfirms`, `GetTickets`,
`ForUnspentUnexpiredTickets`, `StakeInfo`, `StakeInfoPrecise`,
`UnspentOutputs`, `UnminedTransactions`, `OutputInfo`, `TransactionSummary`)
over all **18** Phase 3 wallet shape scripts (`42-shape-accounts` through
`59-shape-combined-testnet3`, simnet and testnet3), verifying exact
Go/Rust equality (with OQ7 (a) and OQ8 (a) pinned).

## 5. Performance measurement (ADR-0014 Phase 5 row)

ADR-0014 §4's Phase 5 row requires:

- **Discovery (`restore.discovery`):** no slower than Go (**≤ 1.00× Go**).
- **Rescan (`restore.rescan`):** no slower than Go (**≤ 1.00× Go**).
- **Discovery + rescan from genesis, local work only (`restore.discovery_rescan`):**
  at least **3× faster** than Go (**≤ 0.333× Go**).
- **Peak memory (`restore_peak_rss_anon_kib`):** no higher than Go
  (**≤ 1.00× Go**, Linux `/proc/self/status` `RssAnon` sampled every 2 ms).

**The run of record** (2026-12-05 local / 2026-12-06 UTC;
[bench-ledger.md](bench-ledger.md), entry "2026-12-05 — Phase 5 restore
(`discovery`, `rescan`, `discovery + rescan`, peak memory) on the
dedicated machine"; [ADR-0014](adr/0014-performance.md), addendum "Phase
5's run of record"): run on quiet `machine d1` (99.1% idle before and
after; frequency governor `powersave`; load average 0.76 → 2.65;
`taskset -c 12-15`) at clean commit `f29f3f6` (`dcroxide 1587ca1`,
`redb 5.0.0`, `rustc 1.100.0`, release profile) against Go `1.27.4` /
dcrwallet `54b85b33` over bbolt, 5 alternating runs per side (10 processes)
on a 50,000-block / 200-transaction / 3-account SLIP0044 simnet chain
served from memory. All 3 `CHECK` outputs (`restore.fixture_sha256`,
`restore.discovery_state`, and `restore.rescan_state`) were equal across
all 10 processes.

| Workload / metric | Go median (5 runs) | Rust median (5 runs) | Rust/Go | Criterion | Verdict |
|---|---|---|---|---|---|
| `restore.discovery` | 4.100 s (4.095–4.107 s) | 945.30 ms (939.94–971.62 ms) | **0.231** | ≤ 1.00 | **met** (4.34× faster) |
| `restore.rescan` | 617.36 ms (607.06–621.81 ms) | 100.19 ms (98.61–106.17 ms) | **0.162** | ≤ 1.00 | **met** (6.16× faster) |
| `restore.discovery_rescan` | 4.715 s (4.704–4.747 s) | 1.051 s (1.044–1.067 s) | **0.223** | ≤ 0.333 (≥ 3×) | **met** (4.49× faster) |
| `restore_peak_rss_anon_kib` | 56,128 KiB (55,612–57,908 KiB) | 53,956 KiB (53,952–53,984 KiB) | **0.961** | ≤ 1.00 | **met** (3.9% lower) |
| `restore_vm_hwm_kib` *(reported)* | 135,708 KiB (132,536–136,552 KiB) | 60,324 KiB (60,280–60,356 KiB) | 0.445 | reported only | — |

Every clause is met with wide margin (4.34×–6.16× faster than Go on local
work and 3.9% lower peak anonymous RSS).

**What the measurement does not show** (recorded in `bench-ledger.md` and
ADR-0014): live P2P wire latency, multi-peer fetching, and real mainnet
block/filter distributions (>128 entries fall back to `FilterV2::matches_any`;
gated in Phase 10); 1M+ block chains; exists-address-index discovery
(Phase 6/8); multi-session pooling; other machines, architectures (ARM),
OSes, and file systems. Phase 13 re-measures every exit's performance row.

## 6. Upstream Phase 5 tests and Phase 0/3/4 carry-overs closed

### Upstream `wallet/*_test.go` ported in Phase 5

Every upstream `wallet/*_test.go` test deferred from Phase 4 to Phase 5
passes in the normal suite on all four platforms:

| Upstream file (`decred.org/dcrwallet/v5`) | Upstream test | Rust port | Status |
|---|---|---|---|
| `wallet/sidechains_test.go` | `TestPruneChainFromSRT` | `crates/purse-chain/tests/upstream_sidechains.rs` (`test_prune_chain_from_srt`) | ported, passes |
| `wallet/wallet_test.go` | `TestVotingXprivFromSeed`, `TestSetBirthStateAndScan` | `crates/purse-wallet/tests/upstream_wallet.rs` (2 tests) | ported, passes |
| `wallet/reorg_test.go` | `TestReorg` | `crates/purse-wallet/tests/p5_chain_proc.rs` (`test_reorg`) | ported, passes |
| `wallet/discovery_test.go` | `TestDiscoveryCursorPos` | `crates/purse-wallet/src/discovery.rs` (`tests::test_discovery_cursor_pos`) | ported, passes |

Only `TestIsMixTx` (`wallet/mixing_test.go`, Phase 11) remains among
`wallet/*_test.go` upstream tests.

### Carry-overs from Phases 0, 3, and 4 closed in Phase 5

- **ADR-0002 open item 3 (`rt.reopen` after every write):** `reopen_after_every_write`
  smoke check added in CI and full nightly sweep wired in
  `.github/workflows/nightly.yml` (`nightly_reopen_after_every_write_matches_go`, P7).
- **ADR-0002 open item 4 (missing-cfilters state against Go):** live
  four-network differential `crates/purse-wallet/tests/p7_missing_cfilters_oracle.rs`
  (`wallet.p7.missing_cfilters`) covering genesis-birthday parity, bad
  cfilter commitments, and ADR-0019 FB9 (a) / FB6 resolved-birthday behavior
  (P7; caught and fixed `havecfilters raw=00` in `purse-udb/src/export.rs`).
- **Phase 4 carry-overs:** `NotificationServer` with ADR-0015 bounded
  queues and Go notification comparisons (P4/P8); mined `AddTransaction`
  and `ChainSwitch` (P5); `wallet`-level 18-shape query sweep (P3);
  `OpenOptions::check_integrity` (off by default, wired in `Config`, P2);
  ADR-0019 FB2/FB3/FB6/FB9/FB11–FB13 birthday filter handling (P5/P6/P7/P8).
- **Phase 5 owner decisions (OQ1–OQ12):** all twelve questions in
  [PHASE5-QUESTIONS.md](PHASE5-QUESTIONS.md) were decided by the project
  owner on 2026-12-05, built, pinned against Go where divergent (OQ2 (b),
  OQ3 (b), OQ5 (b), OQ7 (a), OQ8 (a), OQ9 (a)), and recorded in
  [PARITY.md](PARITY.md).

## 7. Runs

**The local run of record.** On 2026-12-06 UTC (2026-12-05 local), on an
x86_64 Linux desktop, at clean commit `6eeb505`, with `PURSE_TEST_SEED`
and `PURSE_TEST_CPU_QUOTA` unset and the oracle required:

```text
PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast
cargo test --locked --manifest-path tools/mempool-dcroxide/Cargo.toml
(cd tools/oracle && go vet ./... && go test -count=1 ./...)
(cd tools/pinmove && go vet ./... && go test -count=1 ./...)
```

Results:

- **Workspace (`PURSE_REQUIRE_ORACLE=1`):** **passed** — 151 test result
  lines, **1,174 tests passed, 0 failed, 67 ignored** (ignored tests are
  measurements, timing checks, frozen-vector regenerators, and manual
  `dcrd`-tree reproduction runs). Phase 5 crate totals:
  - `purse-chain`: 18 passed, 0 failed, 0 ignored (`oracle`: 7, `unit`: 6,
    `upstream_sidechains`: 5)
  - `purse-wallet`: 265 passed, 0 failed, 0 ignored (33 unit + 232 across
    28 integration binaries, including `p2_lifecycle`, `p2_oracle`,
    `p3_queries`, `p4_notifications`, `p4_oracle`, `p5_chain_proc`,
    `p5_oracle`, `p6_rescan_discovery`, `p6_oracle`,
    `p7_missing_cfilters_oracle`, `p8_exit_scenarios_oracle`, and
    `upstream_wallet`)
  - `purse-udb`: 267 passed, 0 failed, 25 ignored (including
    `23-wallet-phase5.json`, 21 whole Go corpus scripts / 988 ops equal,
    and `reopen_after_every_write` smoke check)
  - `purse-export-check`: 29 passed, 0 failed, 0 ignored (including
    `fb6_cfilters_projection_matches_adr_0019`)
  - `purse-bench`: 15 passed, 0 failed, 0 ignored (10 unit + 5 smoke across
    all 40 workloads and 48 equal `CHECK` outputs)
- **`tools/mempool-dcroxide`:** **passed** — 3 passed, 0 failed, 0 ignored.
- **`tools/oracle` and `tools/pinmove`:** **passed** (all Go test packages
  green).

**CI.** GitHub Actions run **`47606249777`** at `6eeb505` (2026-12-06 UTC):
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

## 8. What else Phase 5 built, and what is carried to later phases

| Brief §6 Phase 5 item | Status |
|---|---|
| Sidechain forest, header and difficulty validation (EMA & ASERT via `dcroxide-standalone`), checkpoints, deployments, validate | built in `crates/purse-chain` (OQ1 (a)); upstream `TestPruneChainFromSRT` + 4-network Go oracle differentials (`0abfc53`, `c7fdc73`) |
| Chain switch, mined transaction ingestion, processed-blocks marker, birthday state, ADR-0019 FB2/FB3/FB6/FB9/FB11–FB13 | built in `crates/purse-wallet` (`src/chain_proc.rs`, `src/unmined.rs`, `src/chain_read.rs`, `src/rescan.rs`) + `purse-export-check` FB6 projection; upstream `TestReorg` + 4-network differentials (`31ba1bd`, `c9f2c89`, `23558bc`, `5b45993`, `c7fdc73`) |
| Rescan, account and address discovery (exists-address index and committed filters), ADR-0014 R1–R4 + fast GCS v2 matcher | built in `crates/purse-wallet` (`src/rescan.rs`, `src/discovery.rs`, `src/gcs_fast.rs`); upstream `TestDiscoveryCursorPos` + 8-case restore matrix + Phase 5 run of record (`23558bc`, `c7fdc73`, `f29f3f6`, `1e5c7d6`) |
| Remaining wallet lifecycle, accounts, policies, 18-shape wallet query sweep, `NotificationServer` (ADR-0015 / D11) | built in `crates/purse-wallet` (`src/accounts.rs`, `src/policies.rs`, `src/queries.rs`, `src/tickets_utxos.rs`, `src/notifications.rs`); upstream `TestVotingXprivFromSeed` & `TestSetBirthStateAndScan` + 4-network differentials (`31ba1bd`, `ca42740`, `0a9f146`) |

**Carried to later phases (none gates Phase 5):**

- **Phase 6:** RPC-mode sync (`purse-wsrpc`, `purse-dcrd-client`,
  `purse-rpcsync`) and live simnet/testnet3 sync parity against `dcrd` and
  `dcroxide` (milestone M2).
- **Phase 7:** JSON-RPC server (`getreceivedbyaccount` lookup by
  `AccountNumber` per OQ7 (a) / QK-0197; `Lock` cancelling armed unlock
  timeout per QK-0137; `sendtomultisig` bounds per QK-0505/0806/0807/0808;
  QK-0054 disposition with `redeemmultisigouts`).
- **Phase 8:** Daemon assembly, config validation (`--gaplimit=0`
  disposition, QK-0270/0800), and wiring logging for Go's log lines.
- **Phase 9:** Staking, VSP client, ticket/vote/revocation construction
  (`makeTicket`, `purchaseTickets`, vote/revocation builders), and
  recording `vspd`'s D12 release.
- **Phase 10:** SPV P2P sync over live 20–150 ms links and public
  testnet3/mainnet (ADR-0014 wire gains S1–S15, R6–R8).
- **Phase 11:** StakeShuffle mixing (`mixedSplit`, `TestIsMixTx`).
- **Phases 12–13:** gRPC server, `Decrediton` D12 release, and full
  multi-platform ADR-0014 re-measurement across larger wallets.
- **Outside Phase 5's exit:** `purse-chain` pinning promotion (decision at
  Phase 5 close, on CI run `47606249777` and 4-network differentials) and
  fuzz soaks of `sntrup4591761` and `purse-store`. (`purse-wallet` stays
  `in progress` until Phases 9 and 11 complete staking and mixing.)

## Verdict

Every clause of the brief's Phase 5 exit — recorded 20-block simnet history
replay with reorgs, tickets, votes, revocations, unmined double-spend
eviction, abandoned tx, and rescan yielding equal logical exports (both
genesis-birthday and post-genesis FB6-projected) and equal notification
sequences across all four streams; mainnet and testnet3 header validation
matching Go across EMA, ASERT, transition bad-bits, and BLAKE3 PoW;
same-seed restore finding identical accounts, last-used indexes, and coin
type across both discovery variants and default/small/raised gap limits
(8 differentials); the 18-shape `wallet`-level query sweep matching Go;
and ADR-0014's Phase 5 performance row (`restore.discovery` 0.231× / 4.34×
faster, `restore.rescan` 0.162× / 6.16× faster, `restore.discovery_rescan`
0.223× / 4.49× faster against ≥ 3×, peak anonymous RSS 0.961×) — together
with all Phase 5 upstream tests (`TestPruneChainFromSRT`,
`TestVotingXprivFromSeed`, `TestSetBirthStateAndScan`, `TestReorg`,
`TestDiscoveryCursorPos`) and ADR-0002 open items 3 and 4, is held by the
tests and runs named above in the local run of record (`1,174` workspace
tests + `tools/mempool-dcroxide`, `tools/oracle`, `tools/pinmove`) and in
GitHub Actions run **`47606249777`** at `6eeb505` (all 15 jobs green
across Linux x86-64, Linux arm64, macOS, and Windows).

No Phase 5 question remains pending owner. Closing Phase 5 on these terms
— carrying the items listed in section 8 to the phases named (and deciding
whether to promote `purse-chain` to `pinned` in `docs/PARITY.md` on the
4-platform CI run cited) — is the project owner's call.

**Closed (project owner, 2026-12-06).** Phase 5 is closed on these terms:
each clause of the brief's Phase 5 exit, ADR-0014's Phase 5 performance
row, all Phase 5 upstream tests, and ADR-0002 open items 3 and 4 are held
by the tests and runs named above, in the local run of record (`1,174`
workspace tests + `tools/mempool-dcroxide`, `tools/oracle`, `tools/pinmove`)
and in GitHub Actions run `47606249777` at `6eeb505` (all 15 jobs green
across Linux x86-64, Linux arm64, macOS, and Windows); `purse-chain` is
promoted to **`pinned`** in [PARITY.md](PARITY.md) (`purse-wallet` stays
`in progress` until Phases 9 and 11); and what section 8 lists as left or
deferred stays carried to the phases named.
