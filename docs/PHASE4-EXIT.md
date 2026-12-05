# Phase 4 exit record (transaction construction and signing)

The brief's Phase 4 exit (section 6) has three clauses in its exit sentence,
as dated notes of 2026-11-22 and 2026-11-29 place them, together with
ADR-0014's Phase 4 performance row and Phase 4's pinning upkeep (OQ12).
This record names, for each, the tests that hold it, what they compare, how
many cases and from which seeds or scripts, the mempool acceptance verdicts,
the upstream-test mapping, the benchmark run of record, the fuzz soak, the
decisions recorded during Phase 4, the local and CI runs cited, and what is
left to later phases.

*Closed by the project owner on 2026-12-05, on the terms under "Verdict"
below: every exit clause, ADR-0014's Phase 4 performance row, and Phase 4's
pinning upkeep (`purse-txrules`, `purse-txauthor`) are held by the tests
and runs cited, and what section 8 lists as carried stays carried to the
phases named.*

The code is `crates/purse-txrules`, `crates/purse-txauthor`, and Phase 4's
slice of `crates/purse-wallet` (over `purse-udb` and `purse-store`), with
its differential tests in `crates/purse-udb/tests/` against the copied Go
wallet package in `tools/oracle/cmd/oprunner`, its mempool acceptance
harnesses in `tools/mempoolgen` and `tools/mempool-dcroxide`, and its
benchmarks in `crates/purse-bench` and `tools/oracle/cmd/bench`. Parity
pin: dcrwallet `54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
dcroxide pin: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`. Store engine: `redb = "=5.0.0"`. `dcrd` mempool
pins: master `46e9df48109a` and acceptance release `release-v2.1.7`
(`e07b56553d6d`, Go module `v1.10.9`; D12).

This record was written at `ab69c4d` plus the documentation-only change
that adds it and updates cross-references in `docs/dcr-purse-project-brief.md`,
`docs/PHASE4-QUESTIONS.md` and `README.md`. Every code test, local run,
benchmark, fuzz soak and 4-platform CI run cited below ran on `ab69c4d` (or
`2d29a5b` / `da2a7db`, which differ from `ab69c4d` in documentation only).

All suite counts below are for the default sizes run by the normal test
suite (`PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked
--no-fail-fast`, as CI runs it on four platforms) with `PURSE_TEST_SEED`
and `PURSE_TEST_CPU_QUOTA` unset. Per-test script and operation counts were
read from `--nocapture` runs on the same clean tree (`ab69c4d`) on an
x86_64 Linux desktop.

## 1. Byte-identical transactions for the scenario corpus

> with randomness injected identically and the stores holding the same UTXO set — both sides reaching it by running the same operation script (ADR-0002), or by restoring the same seed against the same recorded chain history through the scripted backend, with their logical exports compared before the scenario runs — Go and Rust build byte-identical transactions for a scenario corpus (plain sends, change and no-change, dust edges, high-fee guard, multisig, sweeps, treasury)

**Held by** `crates/purse-udb/tests/phase4_scenarios.rs`
(`phase4_scenarios_match_go`, `phase4_mempool_cases_match_scenarios`)
against dcrwallet's copied wallet package in `tools/oracle/cmd/oprunner`
(OQ1, option (A); ADR-0002, addendum "The wallet session runs the wallet
copy"), supplemented by the four-network wallet operation-script
differentials in `crates/purse-udb/tests/oracle.rs`, `tests/frozen.rs`,
and `tests/wallet_sign.rs`, and the crate-level differentials in
`crates/purse-txrules` and `crates/purse-txauthor`.

### The Phase 4 exit scenario corpus (`tests/phase4_scenarios.rs`)

Each of the 35 simnet scenarios runs the same ADR-0002 operation script on
Go (`oprunner`) and Rust (`purse-wallet`) with identically injected
randomness and a fixed clock (`1_767_225_600`, matching `tools/mempoolgen`'s
`purseMedianTime`, 2026-01-01T00:00:00Z):

- Logical exports are compared before the scenario runs (`rt.checkpoint`
  `"before"`) and after it (`rt.checkpoint` `"after"` and final export),
  both under the masked observable profile and exact.
- Every operation record — return value, error kind and text, exact `drawn`
  byte count, backend filter loads and published transactions — and every
  produced transaction's serialized bytes are verified byte-identical
  between Go and Rust.
- `phase4_mempool_cases_match_scenarios` also checks every produced
  transaction without Go against `dcroxide_txscript::Engine`, simnet
  standardness, and simnet fee bounds (`1e4` to `1e8` atoms/kB), and ties
  all 27 produced transactions to `tests/data/phase4_mempool_cases.txt`
  (27 entries, body SHA-256 `049a836c…`).
- Where a decided Phase 4 divergence changes post-call store state without
  changing transaction bytes, the scenario states it explicitly for Go so
  both exports compare exact: OQ5 (b) returns each `CreateMultisigTx`
  transaction to Go via `wallet.add_transaction`, and QK-0272 states the
  unsigned split's change child for Go via `wallet.sync_last_returned_address`.

| Class | Scenarios | Produced txs | Failed sends | Scenario names |
|---|---|---|---|---|
| `plain-send` | 7 | 7 | 0 | `plain-send-single-change`, `plain-send-multi-input`, `plain-send-multi-output`, `plain-send-null-data`, `plain-send-imported-key`, `plain-send-locked-skip`, `plain-send-higher-fee` |
| `no-change` | 2 | 2 | 0 | `no-change-exact`, `no-change-dust-absorbed` |
| `dust-edge` | 6 | 4 | 2 | `dust-edge-output-at-threshold`, `dust-edge-change-at-threshold`, `dust-edge-change-one-below`, `dust-edge-output-one-below-fail` (fail), `dust-edge-100k-output-at-threshold`, `dust-edge-100k-output-one-below-fail` (fail) |
| `high-fee` | 3 | 2 | 1 | `high-fee-below-guard`, `high-fee-guard-refused` (fail), `high-fee-guard-allowed` |
| `multisig` | 3 | 3 | 0 | `multisig-send-1of2`, `multisig-send-2of3`, `multisig-redeem-1of2` |
| `sweep` | 2 | 2 | 0 | `sweep-all-unsigned-then-signed`, `sweep-exact-all-to-recipient` |
| `treasury` | 2 | 2 | 0 | `treasury-add-with-change`, `treasury-add-no-change` |
| `consolidation` | 2 | 2 | 0 | `consolidation-default-change`, `consolidation-to-address-capped` |
| `individual-split` | 3 | 3 | 0 | `split-signed-with-change`, `split-signed-no-change`, `split-unsigned-then-signed` |
| `failed-send` | 5 | 0 | 5 | `failed-send-insufficient-balance`, `failed-send-locked-wallet`, `failed-send-refused-publish`, `failed-send-all-locked`, `failed-send-minconf` |
| **Total** | **35** | **27** | **8** | — |

### Broader Phase 4 differential and unit coverage (four networks + watching-only)

Beyond the 35 simnet exit scenarios, every Phase 4 module has live
four-network differentials (simnet, regnet, testnet3, mainnet) plus
watching-only scripts, frozen Go vectors, pinning tests for every recorded
divergence, and crate-local property tests:

| Test / suite | What | Default size |
|---|---|---|
| `hand_written_scripts_match_go` (`purse-udb::oracle`), `replay_frozen_vectors` (`purse-udb::frozen`) | Full hand-written corpus (`01` to `94`, no `17`), including Phase 4 wallet scripts `60`–`64` (lock/outpoints), `65`–`68` (selection), `69`–`73` (addresses/passphrases/filters), `74`–`78` (unmined record), `79`–`83` (createtx/sends/treasury/publish/abandon), `84`–`88` (multisig/consolidation/redeem), `89`–`94` (individual splits and filter loads) | 93 scripts, 11,704 operations equal; frozen in `addrmgr_opvectors.txt` (body SHA-256 `e0e93229…`) |
| `go_corpus_scripts_match_go`, `replay_go_corpus_vectors` (`purse-udb::oracle`, `frozen`) | Phase 0 Go corpus (`crates/purse-export-check/tests/data/opscripts`), including `18-wallet-addresses` (under OQ4 (b)), `19-wallet-lock`, and `21-wallet-select` | 16 of 21 scripts run whole, frozen vectors replayed |
| `signing_scripts_match_go`, `replay_signing_vectors`, `corpus_covers_every_signing_operation_on_four_networks` (`purse-udb::wallet_sign`) | `SignTransaction`, `CreateSignature`, `SignHashes`, `SignMessage`, `VerifyMessage` on simnet, regnet, testnet3, mainnet and watching-only (`tests/data/signscripts/01`–`05`) plus 4 pinning tests (QK-0201 WIF redaction, QK-0493 out-of-range prevout, `SigHashAnyOneCanPay` out-of-range input, QK-0682 zero key) | 5 scripts, 633 operations equal; frozen in `wallet_sign_vectors.txt` (body SHA-256 `ec2bd5bb…`) |
| `generated_wallet_lock_scripts_match_go`, `generated_wallet_address_scripts_match_go`, `generated_wallet_select_scripts_match_go`, `generated_wallet_unmined_scripts_match_go`, `generated_wallet_send_scripts_match_go`, `generated_wallet_multisig_scripts_match_go`, `generated_wallet_split_scripts_match_go` (`purse-udb::oracle`) | Seeded generated wallet scripts on all four networks (2 per network each at default size), comparing records, exact draw counts, filter loads, published txs, checkpoints, and exports | 8 scripts each: 362 lock, 514 address (75 OQ4 (b) statements, 40 filter loads), 796 selection (26,051 bytes drawn), 469 unmined, 508 send (4,846 bytes drawn), 467 multisig/consolidation, 757 split (5,435 bytes drawn) = 3,873 generated operations equal |
| `replay_wallet_lock_vectors`, `replay_wallet_select_vectors` (`purse-udb::frozen`) | Frozen generated wallet session and selection sets replayed without Go | 8 scripts each: 390 entries (`wallet_lock_genvectors.txt`, `3a3688e8…`) and 731 entries (`wallet_select_genvectors.txt`, `92df7991…`) |
| `purse-txrules` (`tests/oracle.rs`, `frozen.rs`, `properties.rs`, unit tests) | `txsizes` and `txrules` against `tools/oracle/cmd/txrules` | 34 tests passed; frozen `txrules_vectors.txt` (3,755 entries, body SHA-256 `825c39e3…`) |
| `purse-txauthor` (`tests/oracle.rs`, `frozen.rs`, `properties.rs`, `mempool.rs`, unit tests) | `txauthor` authoring, seeded change-position randomization, and signing against `tools/oracle/cmd/txauthor` | 31 tests passed; frozen `txauthor_vectors.txt` (617 entries, body SHA-256 `3abbd022…`) |
| `purse-wallet` (`src/lib.rs` unit tests + 16 integration test binaries under `crates/purse-wallet/tests/`) | Lock state, refused threads, address buffers & model, draw alignment, maturity, selection, signing, message signing, unmined record, createtx, multisig/consolidation, splits, upstream tests | 226 tests passed, 0 failed |

**What is not covered here.** Every scenario wallet has its birthday at
genesis (ADR-0019 FB6's filter projection for wallets born after genesis is
not yet implemented and comes in Phase 5). The alternative route the clause
also names — restoring the same seed against a recorded chain history —
comes with Phase 5's sync and discovery. Notifications produced by the
header-less unmined record path are recorded by `RecordingSink` and checked
against Go's control flow, not compared with Go's notification server
until Phase 5 (OQ2 (a)).

## 2. Mempool acceptance on simnet (OQ3 (a) and D12)

> every produced transaction passes dcrd's and dcroxide's mempool acceptance on simnet *(2026-11-29, decided, project owner, OQ3 (a): read as acceptance by dcrd's own pool through its in-process test harness at dcrd master `46e9df48` and by `dcroxide-mempool`, with standardness enforced and a minimum relay fee of 1e4 atoms/kB, dcrd's default; dcrd `release-v2.1.7` is added when D12 is recorded at acceptance)*

**Held by** `crates/purse-udb/tests/phase4_scenarios.rs`
(`phase4_mempool_verdicts_all_accepted`, plus ignored byte-for-byte
reproduction tests `phase4_mempool_verdicts_46e9df48_reproduce` and
`phase4_mempool_verdicts_v2_1_7_reproduce`), `tools/mempoolgen`, and the
standalone Cargo workspace `tools/mempool-dcroxide` (excluded from the root
workspace as `fuzz/` is, per OQ3 (a) and ADR-0006 rule 5; never shipped;
wired into CI `lint`, `test` across all four platforms, and `test-wrapping`).

D12 recorded `dcrd` and `dcrctl` as `release-v2.1.7` on 2026-12-04 (decided,
project owner; [PARITY.md](PARITY.md), "Pins and acceptance releases").
Every produced transaction of `crates/purse-udb/tests/data/phase4_mempool_cases.txt`
(27 entries, body SHA-256 `049a836c677787f631e8faec51fc45ebce9a62e25e0369d507a756311e0b53b5`)
was judged on simnet with `MinRelayTxFee = 1e4` atoms/kB, `AcceptNonStd = false`,
`PastMedianTime = 1_767_225_600`, `allowOrphan = false`, `VERIFY_TREASURY`
set per case (`true` for the two `treasury` cases), `allowHighFees` set per
case (`true` only for `high-fee-guard-allowed`), and funding transactions
checked with `CheckTransaction` and added as fake mined UTXOs:

| Implementation | Revision | Harness / test | Verdict on 27 Phase 4 txs | Frozen file / CI status |
|---|---|---|---|---|
| `dcrd` (`internal/mempool`) | master `46e9df48109a` (dcroxide's dcrd pin) | `tools/mempoolgen/run.sh` (`verdicts_export_test.go`, SHA-256 verified) | **27 / 27 `"accepted"`** | `crates/purse-udb/tests/data/phase4_mempool_verdicts_46e9df48.txt` (body SHA-256 `7eb4cf45…`); checked in CI by `phase4_mempool_verdicts_all_accepted` |
| `dcrd` (`internal/mempool`) | `release-v2.1.7` (`e07b56553d6d`, module `v1.10.9`, D12) | `tools/mempoolgen/run.sh` (`verdicts_export_test.go`, SHA-256 verified) | **27 / 27 `"accepted"`** | `crates/purse-udb/tests/data/phase4_mempool_verdicts_v2.1.7.txt` (identical body SHA-256 `7eb4cf45…`); checked in CI by `phase4_mempool_verdicts_all_accepted` |
| `dcroxide-mempool` | `dcroxide 1587ca1` | `tools/mempool-dcroxide/tests/acceptance.rs` (`phase4_cases_all_accepted_by_dcroxide_mempool`) | **27 / 27 `"accepted"`**, hashes equal to both `dcrd` verdict files | Runs live in every CI `test` job (4 platforms + overflow-checks-off) |

Additional harness checks in `tools/mempool-dcroxide/tests/acceptance.rs`
(run live on all four platforms in CI):

- `phase4_negative_controls_are_rejected`: confirms standardness enforcement
  (non-standard `OP_1` output → `ErrNonStandard/`), script validation
  (corrupted signature byte → `/ErrScriptValidation`), and missing funding
  (`ErrOrphan/`) are rejected rather than rubber-stamped.
- `txauthor_seed_verdicts_match_dcrd`: judges all **751** `purse-txauthor`
  seed cases (`crates/purse-txauthor/tests/data/mempool_cases.txt`, body
  SHA-256 `07e6dc1e…`) through `dcroxide-mempool` and confirms every single
  verdict (`27 accepted`, `690 rejected`, `34 funding-invalid`), mempool/chain
  error kind, funding index, and transaction hash matches `dcrd 46e9df48109a`'s
  frozen `crates/purse-txauthor/tests/data/mempool_verdicts.txt` (body
  SHA-256 `d18d7d12…`).

**What is not covered here.** Acceptance runs in process with fake mined
funding UTXOs (`AddFakeUTXO` / `FakeChain`), as OQ3 (a) specifies; live
simnet `dcrd` and `dcroxide` nodes with mined chain history come in Phase 6
(milestone M2). Byte-for-byte regeneration of the two frozen `dcrd` verdict
files (`phase4_mempool_verdicts_46e9df48_reproduce` and
`phase4_mempool_verdicts_v2_1_7_reproduce`) requires fetched `dcrd` trees
and runs by hand rather than in CI.

## 3. Upstream `txauthor`/`txrules`/`txsizes` (and wallet-level Phase 4) tests

> upstream `txauthor`/`txrules`/`txsizes` vectors pass.

Every upstream test function in `wallet/txsizes`, `wallet/txrules`,
`wallet/txauthor`, and Phase 4's ported parts of `wallet/` at the pin
(`54b85b33`) is ported and passes in the normal suite on all four platforms:

| Upstream file (`decred.org/dcrwallet/v5`) | Upstream test / helper | Rust port | Status |
|---|---|---|---|
| `wallet/txsizes/size_test.go` | `TestEstimateSerializeSize` (17 vectors) | `crates/purse-txrules/tests/upstream_txsizes.rs` (`test_estimate_serialize_size`) | ported, passes |
| `wallet/txrules/poolfees_test.go` | `TestStakePoolTicketFee` (7 mainnet vectors) | `crates/purse-txrules/tests/upstream_poolfees.rs` (`test_stake_pool_ticket_fee`) | ported, passes |
| `wallet/txauthor/author_test.go` | `TestNewUnsignedTransaction` | `crates/purse-txauthor/tests/upstream_author.rs` (2 tests) | ported, passes |
| `wallet/locking_test.go` | `TestLocking` (5 subtests) | `crates/purse-wallet/tests/upstream_locking.rs` (`test_locking`) | ported, passes |
| `wallet/network_test.go` | `mockNetwork` | `crates/purse-wallet/tests/upstream_network.rs` (2 tests) | ported, passes |
| `wallet/addresses_test.go` | `TestAddresses` (wallet-level part; `udb` vectors already in `purse-udb`), `TestAccountIndexes` | `crates/purse-wallet/tests/upstream_addresses.rs` (2 tests) | ported, passes |
| `wallet/wallet_test.go` | `TestCoinbaseMatured`, `TestTicketMatured`, `TestTicketExpired` | `crates/purse-wallet/tests/upstream_maturity.rs` (5 tests: upstream mainnet tables + all-network boundaries) | ported, passes |

Upstream `wallet/createtx.go`, `wallet/multisig.go`, `wallet/utxos.go`, and
`individualSplit` have no Go unit tests at the pin; their coverage is the
oracle differentials and property tests of section 1. The remaining
`Test*` functions in `wallet/*_test.go` at the pin belong to later phases:
`TestDiscoveryCursorPos` (`discovery_test.go`), `TestReorg`
(`reorg_test.go`), `TestPruneChainFromSRT` (`sidechains_test.go`),
`TestVotingXprivFromSeed` and `TestSetBirthStateAndScan` (`wallet_test.go`)
to Phase 5; `TestIsMixTx` (`mixing_test.go`) to Phase 11 (`TestMain` in
`main_test.go` is Go test package setup).

## 4. Performance measurement (ADR-0014 Phase 4 row)

ADR-0014's Phase 4 row requires:

- **Signing (`sign.tx_2`, `sign.tx_16`):** at most **1.15× Go** (decided,
  project owner, 2026-12-04; the other five `sign.*` workloads reported only).
- **`createtx` end to end:** no slower than Go (**≤ 1.00× Go**).

**The run of record** (2026-12-04 local / 2026-12-05 UTC;
[bench-ledger.md](bench-ledger.md), entry "Phase 4's signing and createtx
row on the dedicated machine (`sign.*`, `createtx.*`)";
[ADR-0014](adr/0014-performance.md), addendum "Phase 4's run of record"):
run on quiet `machine d1` (99.4% idle before, 99.7% idle after; load average
1.24 → 1.34; `taskset -c 12-15`) at clean commit `2d29a5b` (`dcroxide
1587ca1`, `redb 5.0.0`, `rustc 1.100.0`, release profile) against Go
`1.27.4` / dcrwallet `54b85b33` over bbolt, 5 alternating runs per side
(10 processes) × 5 repetitions × 200 ms. All 18 `CHECK` outputs — including
byte-identical serialized transaction SHA-256 digests for `sign.tx_1`,
`sign.tx_2`, `sign.tx_16`, `createtx.send_exact_sha256`, and
`createtx.send_treasury_exact_sha256` — were equal across all 10 processes.

| Workload | Go median (5 runs) | Rust median (5 runs) | Rust/Go | Criterion | Verdict |
|---|---|---|---|---|---|
| `sign.tx_1` | 178.29 µs | 110.25 µs | 0.618 | reported only | — |
| `sign.tx_2` | 347.21 µs | 218.38 µs | **0.629** | ≤ 1.15 | **met** (1.59× faster) |
| `sign.tx_16` | 2.83 ms | 1.77 ms | **0.625** | ≤ 1.15 | **met** (1.60× faster) |
| `sign.create_signature` | 71.78 µs | 82.02 µs | 1.143 | reported only | — |
| `sign.hashes_4` | 142.54 µs | 151.21 µs | 1.061 | reported only | — |
| `sign.message` | 49.57 µs | 63.12 µs | 1.273 | reported only | — |
| `sign.verify_message` | 106.93 µs | 26.82 µs | 0.251 | reported only | — |
| `createtx.unsigned_1` | 38.89 µs | 28.69 µs | **0.738** | ≤ 1.00 | **met** (1.36× faster) |
| `createtx.unsigned_all` | 18.90 µs | 5.90 µs | **0.312** | ≤ 1.00 | **met** (3.20× faster) |
| `createtx.send_1` | 690.19 µs | 489.75 µs | **0.710** | ≤ 1.00 | **met** (1.41× faster) |
| `createtx.send_16` | 3.34 ms | 2.16 ms | **0.645** | ≤ 1.00 | **met** (1.55× faster) |
| `createtx.send_treasury` | 689.42 µs | 488.73 µs | **0.709** | ≤ 1.00 | **met** (1.41× faster) |

Every gated clause is met with wide margin (1.36× to 3.20× faster than Go).

**What the measurement does not show** (recorded in `bench-ledger.md` and
ADR-0014): multi-session pooling (one 5-run session rather than three pooled
sessions), wallets larger than 200 UTXOs (ADR-0003 M3 measured selection
and commits on 61,073 UTXOs separately), `Consolidate`, `CreateMultisigTx`
and `individualSplit`, memory use, and other machines, processors,
architectures (ARM), operating systems (macOS, Windows) and file systems.
Phase 13 re-measures every exit's performance row (ADR-0014 section 5,
item 4).

## 5. Pinning upkeep and fuzz soak (P13 / OQ12)

- **`purse-txrules` (`wallet/txsizes`, `wallet/txrules`):** moved from
  `ported` to **`pinned`** on 2026-11-29 (decided, project owner, OQ12) on
  the 25-run four-platform CI history recorded in [PARITY.md](PARITY.md)
  (and GitHub Actions runs `46227901832` and `46237363530`), also green in
  CI run `47481683786`.
- **`purse-txauthor` (`wallet/txauthor`):** moved from `ported` to
  **`pinned`** on 2026-12-04 (`ab69c4d`, OQ12) after four-platform CI
  coverage (`46227901832`, `47481683786`) plus an **8.00 CPU-hour**
  libFuzzer + AddressSanitizer soak of `fuzz/fuzz_targets/txauthor.rs` on
  an x86_64 Linux desktop (`da2a7db`, `rustc 1.102.0-nightly (61893d563
  2026-12-04)`, debug assertions and overflow checks on, 16 workers ×
  1,800 s = 28,816 CPU-s, `-timeout=20 -rss_limit_mb=2048 -max_len=4096`):
  **5,471,260 executions** across all four target modes, `cov 8,065`,
  `ft 32,374`, 11,789 corpus files, peak RSS 507 MiB, slowest unit < 1 s,
  **0 crashes, 0 timeouts, 0 OOMs**.
- **`purse-wallet`** stays **`in progress`** in [PARITY.md](PARITY.md): its
  remaining modules (chain processing, rescan, discovery, notifications,
  staking, mixing) belong to Phases 5, 9 and 11.
- **`sntrup4591761` and `purse-store`** remain unsoaked (outside Phase 4's
  exit) and stay `in progress` until their own fuzz soaks.

## 6. Decisions recorded during Phase 4, Phase 3 carry-over, and divergences

### Phase 3 Verdict carry-over resolved in Phase 4

- **Phase 3 Verdict item 2 (ADR-0002 open item 2 — address manager's later
  draws):** resolved in slice P3 (2026-11-30). `purse-udb` draws Go's
  per-account hasher keys at Go's points and `check_wallet_draws` asserts
  exact equal bytes drawn for every wallet session operation (`wallet.open`
  and `SetAccountPassphrase` included), with no formula and no exception.

### Owner decisions recorded during Phase 4

Every question from [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md) and every
point found during implementation is decided and built (or explicitly
deferred to its named phase):

| Date | Decision | Where recorded |
|---|---|---|
| 2026-11-28 | OQ1 (A): copy the Go wallet package under the copy technique for seeded randomness and clock; OQ11: Phase 4 may start while Phase 3 is open | `PHASE4-QUESTIONS.md`, ADR-0002 addendum |
| 2026-11-29 | OQ2 (a): header-less unmined record path in `purse-wallet` with `NotificationSink` (compared from Phase 5) | `PHASE4-QUESTIONS.md`, brief Phase 4, spec 08 §13 |
| 2026-11-29 | OQ3 (a): in-process mempool acceptance via `dcrd 46e9df48` harness + `dcroxide-mempool` (`AcceptNonStd=false`, `MinRelayTxFee=1e4`), adding `dcrd release-v2.1.7` on D12 | `PHASE4-QUESTIONS.md`, brief Phase 4 exit, `PARITY.md` |
| 2026-11-29 | OQ4 (b): restore `MarkReturnedChildIndex` inside `UpdateDB` (QK-0253, QK-0792); OQ5 (b): `sendtomultisig` records spend and credits before publishing (QK-0264, QK-0797); OQ6 (b): `SyncLastReturnedAddress` keeps rewind, validates first and mutates memory only after commit; OQ7 (c): no post-publish failure rolls back change row (QK-0793); OQ8: QK-0792 and QK-0793 confirmed Rule 7 cases | `PHASE4-QUESTIONS.md`, `PARITY.md`, `QUIRKS.md` |
| 2026-11-29 | OQ9 (a): Phase 4 ports `individualSplit` only; OQ10: `Lock` cancels armed unlock timeout in Phase 7 (QK-0137; reproduces Go until then); OQ12: `purse-txrules` pinned; `--watchlast` wraparound fixed as Rule 7 case (QK-0138, QK-0248) | `PHASE4-QUESTIONS.md`, `PARITY.md`, `QUIRKS.md` |
| 2026-12-02 | Zero-value `sendtomultisig` output skipped in credits (QK-0797); `CreateMultisigTx` keeps Go's behaviour for `nrequired`, key count, negative and near-`i64::MAX` amounts while Phase 7 JSON-RPC rejects them (QK-0505, QK-0806, QK-0807, QK-0808); huge consolidation count keeps success (QK-0795); unsigned `individualSplit` writes its change row (QK-0272, built in `7ea297a`); OQ4 (b)'s `--watchlast` effect kept | `PHASE4-QUESTIONS.md`, `PARITY.md`, `QUIRKS.md`, brief Phase 4 & Phase 7 |
| 2026-12-04 | ADR-0014 Phase 4 signing gate: `sign.tx_2` and `sign.tx_16` ≤ 1.15× Go (other five `sign.*` reported only); benchmark run of record on quiet `machine d1`; `purse-txauthor` fuzz soak before Phase 4 exit; D12 records `dcrd` and `dcrctl` as `release-v2.1.7` (`vspd` and `Decrediton` blank until Phases 9 and 12–13) | `PHASE4-QUESTIONS.md`, ADR-0014, `PARITY.md`, brief Phase 4 |
| 2026-12-05 | Phase 4 closed on this record's terms | this record (opening note and "Verdict"), brief Phase 4 status, `PHASE4-QUESTIONS.md`, `PARITY.md`, `README.md`, `docs/adr/README.md` |

Every deliberate divergence introduced in Phase 4 is documented under
"Deliberate divergences from dcrwallet" in [PARITY.md](PARITY.md)
(`purse-wallet`, address buffers and issuance, signing, selection wrappers,
unmined record path, transaction creation and sends, multisig and
consolidation, and individual splits) and pinned by oracle tests showing
Go's answer beside dcr-purse's.

## 7. Runs

**The local run of record.** On 2026-12-05 (2026-12-04 local), on an x86_64
Linux desktop, at clean commit `ab69c4d`, with `PURSE_TEST_SEED` and
`PURSE_TEST_CPU_QUOTA` unset and the oracle required:

```text
PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast
cargo test --locked --manifest-path tools/mempool-dcroxide/Cargo.toml
(cd tools/oracle && go test -count=1 ./...)
(cd tools/pinmove && go test -count=1 ./...)
```

Results:

- **Workspace (`PURSE_REQUIRE_ORACLE=1`):** **passed** — 134 test result
  lines, **1,113 tests passed, 0 failed, 66 ignored** (ignored tests are
  measurements, timing checks, frozen-vector regenerators, and manual
  `dcrd`-tree reproduction runs). Per-crate Phase 4 totals:
  - `purse-wallet`: 226 passed, 0 failed, 0 ignored (30 unit + 196 across
    16 integration binaries)
  - `purse-txrules`: 34 passed, 0 failed, 2 ignored
  - `purse-txauthor`: 31 passed, 0 failed, 4 ignored
  - `purse-udb`: 276 passed, 0 failed, 24 ignored (including
    `phase4_scenarios`: 3 passed, 3 ignored; `wallet_sign`: 8 passed, 1
    ignored; `oracle`: 86 passed; `frozen`: 35 passed, 16 ignored)
  - `purse-bench`: 15 passed, 0 failed, 0 ignored (10 unit + 5 smoke across
    all 37 workloads and 45 equal `CHECK` outputs)
- **`tools/mempool-dcroxide`:** **passed** — 3 passed, 0 failed, 0 ignored.
- **`tools/oracle` and `tools/pinmove`:** **passed** (all Go test packages
  green).
- Per-test counts in section 1 were read from `--nocapture` runs of
  `phase4_scenarios`, `wallet_sign`, and `oracle` (`generated_wallet_*`) on
  the same tree (`ab69c4d`).

**CI.** GitHub Actions run **`47481683786`** at `ab69c4d` (2026-12-05 UTC):
**all 15 jobs green**:

- `test (ubuntu-latest)` — Linux x86-64 (`cargo test --workspace` with
  `PURSE_REQUIRE_ORACLE=1` + `tools/mempool-dcroxide`)
- `test (ubuntu-24.04-arm)` — Linux arm64 (same)
- `test (macos-latest)` — macOS (same)
- `test (windows-latest)` — Windows (same)
- `test (overflow checks off, as release ships)` — Linux x86-64 with
  overflow checks disabled (same)
- `rustfmt + clippy` (root workspace, `fuzz/` metadata, and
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

## 8. What else the Phase 4 section lists, and what is carried to later phases

| Brief §6 Phase 4 item | Status |
|---|---|
| `NetworkBackend` trait with scripted fake implementation, `Wallet` skeleton with DB handle and passphrase lock state | built in `purse-wallet` (`src/network.rs`, `src/wallet.rs`, `src/lock.rs`), upstream `TestLocking` and `mockNetwork` ported, differential on 4 networks (`725ab5a`) |
| `purse-txrules`, `purse-txauthor` | both **`pinned`** in [PARITY.md](PARITY.md); upstream tests, differentials, frozen vectors, 751-case mempool parity, and `purse-txauthor` 8.00 CPU-hour fuzz soak complete |
| Address buffers, gap policies and `watchHDAddrs` | built in `purse-wallet` (`src/addresses.rs`, `src/watch.rs`), upstream `TestAddresses` (wallet level) and `TestAccountIndexes` ported, differential on 4 networks (`1f9d887`) |
| Unmined record path and notification sink (OQ2 (a)) | built in `purse-wallet` (`src/unmined.rs`, `src/notify.rs`), differential on 4 networks (`e3f3f9b`) |
| `createtx` (selection wrappers, `NewUnsignedTransaction`, `SendOutputs`, treasury adds, publish/abandon, multisig, consolidation, `individualSplit`) | built in `purse-wallet` (`src/select.rs`, `src/maturity.rs`, `src/createtx.rs`, `src/multisig.rs`, `src/consolidate.rs`, `src/split.rs`), differential on 4 networks + 35-scenario Phase 4 exit corpus + 27/27 mempool acceptance (`d78f574`, `a39114a`, `36bacec`, `49507b6`, `f16125e`, `7ea297a`, `ebfb69f`, `1e22aed`) |
| `SignTransaction`, `CreateSignature`, `SignHashes`, `SignMessage`, `VerifyMessage` | built in `purse-wallet` (`src/sign.rs`, `src/secrets.rs`, `src/message.rs`), differential on 4 networks (`be6c91a`) |

**Carried to later phases (placed by the records cited; none gates Phase 4):**

- **Phase 5:** notification server and comparison of notifications against
  Go (OQ2 (a), QK-0794); `AddTransaction` with a block hash and the mined
  branch (QK-0241, QK-0251); the `wallet`-level query sweep (whose thin
  wrappers were optional in Phase 4 and are due at Phase 5's exit;
  [PHASE3-EXIT.md](PHASE3-EXIT.md), "Verdict"); the integrity check on the
  wallet's own open (`OpenOptions::check_integrity`, placed in Phase 4/5,
  off by default; ADR-0003 addendum of 2026-11-28, point 2); ADR-0019 FB6's
  filter projection for post-genesis wallets and the restore-from-seed
  scenario path; remaining `wallet/*_test.go` sync/discovery/reorg tests.
- **Phase 6:** live simnet node mempool and sync testing against `dcrd` and
  `dcroxide` (milestone M2).
- **Phase 7:** `Lock` cancelling an armed unlock timeout (OQ10, QK-0137);
  JSON-RPC `sendtomultisig` bounds (`nrequired` 1 to 16, at most 16 keys,
  non-negative amount ≤ network maximum atoms: QK-0505, QK-0806, QK-0807,
  QK-0808); QK-0054's disposition with `redeemmultisigouts`.
- **Phase 8:** rejecting `--gaplimit=0` at startup (pending owner, deferred
  to Phase 8; QK-0270, QK-0800); wiring the logging crate for Go's log
  lines (`Returning address`, `validateTxInput`, lock log hook, `createtx`
  warnings).
- **Phase 9:** `makeTicket`, `purchaseTickets`, `signingAddressAtIdx`'s
  wallet caller, vote and revocation builders (OQ9 (a)); recording `vspd`'s
  D12 acceptance release.
- **Phase 11:** `mixedSplit` and `TestIsMixTx` (StakeShuffle mixing).
- **Phases 12–13:** recording `Decrediton`'s D12 acceptance release;
  re-measuring every ADR-0014 exit row across platforms, architectures, and
  larger wallets (ADR-0014 section 5, item 4).
- **Outside Phase 4's exit:** fuzz soaks of `sntrup4591761` and
  `purse-store` (for pinning those crates in [PARITY.md](PARITY.md)).

## Verdict

Every clause of the brief's Phase 4 exit — byte-identical transactions for
the 35-scenario corpus (27 produced transactions, 8 failed sends) with
pre- and post-scenario exports equal, 27/27 simnet mempool acceptance
across `dcrd 46e9df48109a`, `dcrd release-v2.1.7` (D12), and
`dcroxide-mempool` with standardness enforced and 1e4 atoms/kB minimum
relay fee, and all upstream `txsizes`, `txrules`, `txauthor` and Phase 4
`wallet` tests passing — together with ADR-0014's Phase 4 performance row
(all gated workloads 1.36× to 3.20× faster than Go on the quiet desktop)
and Phase 4's pinning upkeep (`purse-txrules` and `purse-txauthor` both
`pinned`, `purse-txauthor` after an 8.00 CPU-hour soak with 0 crashes), is
held by the tests and runs named above in the local run of record and in
GitHub Actions run **`47481683786`** at `ab69c4d` (all 15 jobs green across
Linux x86-64, Linux arm64, macOS, and Windows).

No Phase 4 question remains pending owner (rejecting `--gaplimit=0` at
startup is deferred to Phase 8). Closing Phase 4 on these terms — carrying
the items listed in section 8 to the phases named — is the project owner's
call.

**Closed (project owner, 2026-12-05).** Phase 4 is closed on these terms:
each clause of the brief's Phase 4 exit, ADR-0014's Phase 4 performance
row, and Phase 4's pinning upkeep (`purse-txrules` and `purse-txauthor`
pinned) is held by the tests and runs named above, in the local run of
record and in GitHub Actions run `47481683786` at `ab69c4d` (all 15 jobs
green across Linux x86-64, Linux arm64, macOS, and Windows); and what
section 8 lists as left or deferred stays carried to the phases named.
