# Phase 13 exit record (Hardening, Performance & 1.0 Readiness — Milestone M8)

The brief's Phase 13 exit (section 6, Phase 13, Milestone M8, governed by
[ADR-0013 Open point 4](adr/0013-no-import-seed-restore-only.md),
[ADR-0014 §5 item 4](adr/0014-performance.md),
[ADR-0018](adr/0018-backup-and-recovery.md),
[ADR-0019 FB6](adr/0019-filters-below-the-birthday.md),
[Spec 22](specs/22-aux-packages-tools.md), `dcroxide` ADR-0014 release
engineering, and [PHASE13-QUESTIONS.md](PHASE13-QUESTIONS.md) `OQ1–OQ6`)
covers:

1. Standalone maintenance tools (`crates/purse-tools`): `treasurykey`,
   `repaircfilters`, and `purse-backup`.
2. Complete Layer 5 ASan fuzz coverage across all **20** targets under
   `fuzz/fuzz_targets/`, wired into PR/push CI and expanded daily nightly
   hardening CI (`.github/workflows/nightly.yml`).
3. Required user documentation: [BACKUP-AND-RECOVERY.md](BACKUP-AND-RECOVERY.md)
   (ADR-0018), [MIGRATION.md](MIGRATION.md) (ADR-0013 Open point 4 & ADR-0005
   item 10 Decrediton guide), and [SECURITY.md](../SECURITY.md).
4. Pure-Rust reproducible release engineering under `dcroxide` ADR-0014:
   `[profile.dist]`, CI `no-cc` verification (`CC=/bin/false CXX=/bin/false`),
   `tools/repro-build.sh`, and `.github/workflows/release.yml` (two-path
   double-build byte-identity gate, single `SHA256SUMS` draft pre-release,
   `actions/attest-build-provenance@v2`, offline two-signature maintainer
   workflow).
5. ADR-0019 FB6 below-birthday export projection (`Export::project_cfilters_fb6`)
   and reusable paired Go `dcrwallet` ↔ `dcr-purse` mainnet soak harness
   (`tools/soak-mainnet/`).
6. Adversarial W1/W2 internal security audit and targeted mutation testing
   sweep (`purse-store`, `purse-udb`, `purse-txauthor`), recorded in
   [SECURITY-AUDIT-PREP.md](SECURITY-AUDIT-PREP.md).
7. Consolidated dedicated-machine (`machine d1`) ADR-0014 Phase 13
   re-measurement across all phases, plus the SPV 1% packet-loss arms
   (`PURSE_BENCH_SPV_LOSS_PPM`) and `PHASE3-EXIT.md` Verdict #5 M3 store
   follow-ups (`Counted` Rust I/O bytes/writes/syncs, active `PruneUnmined`,
   and 8 concurrent reader threads `>4`).

*Status: **Phases 0–12 formally closed and all Phase 13 engineering slices
(P1–P8) complete — ready for operational pre-1.0 soak, optional external audit,
and `v2.2.0` release** (2026-12-09). All six Phase 13 open questions
(`OQ1–OQ6`) were decided by the project owner on 2026-12-09 as recommended
`(a)` ([PHASE13-QUESTIONS.md](PHASE13-QUESTIONS.md)) and executed in full,
including 16/16 4-platform CI green (`48410344731` at `3d46220`), `release.yml`
reproducibility dry-run (`48262421532`, 3/3 green), and formal `OQ6 (a)`
closure of Phase 11 (M6) and Phase 12 (M7). Operational 1.0 gates that run over
calendar time (multi-month paired mainnet soak via `tools/soak-mainnet/`,
optional external security audit, and upstream `dcrwallet v2.2.0` final tag
pin) are listed in §7 below.*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`.
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate inherits
`unsafe_code = "forbid"` and `missing_docs = "deny"`, passes `cargo deny check`
cleanly, and builds with zero C/C++ compiler invocations (`CC=/bin/false
CXX=/bin/false`).

## 1. Auxiliary tools (`purse-tools`, Slice P1)

- **`treasurykey`** (`crates/purse-tools/src/{treasurykey.rs,bin/treasurykey.rs}`):
  exact Go `flag` parsing (`-testnet`, `-simnet`, `-regnet`, `-h`/`-help`),
  Schnorr `0x02` WIF keygen verified against Go's 4 frozen network vectors.
- **`repaircfilters`** (`crates/purse-tools/src/{repaircfilters.rs,bin/repaircfilters.rs}`):
  `go-flags v1.5.0` CLI, no-echo `PromptIo` private passphrase prompt, and
  live TLS WebSocket `importcfiltersv2` batching (`tests/tools.rs` **5/5**).
- **`purse-backup`** (`crates/purse-tools/src/bin/purse-backup.rs`):
  offline `verify <file>` and `restore <file>` (ADR-0018 item 5,
  `tests/backup_verify_restore.rs` **1/1**, verified cross-platform).

## 2. Complete Layer 5 fuzz coverage & hardening CI (Slices P2 & P4)

- Added `fuzz/fuzz_targets/vsp_parse.rs` (`2,815,113` desktop ASan runs in
  31 s, `0` crashes) and `fuzz/fuzz_targets/config_parse.rs` (`2,025,899`
  desktop ASan runs in 31 s, `0` crashes), completing all **20** Layer 5 fuzz
  targets locked in `fuzz/Cargo.lock`.
- Verified all 20 targets pass in CI `fuzz smoke (60s per target)` (GitHub
  Actions run `48254220210` on `11ea5aa`, passed in `27m8s`, 0 crashes).
- Expanded `.github/workflows/nightly.yml` (daily cron + `workflow_dispatch`)
  with `restore-differential`, 3-OS `schema-backup-restore`
  (`every_released_schema_fixture_opens_and_upgrades_to_current` +
  `purse-backup`), and 20-target `fuzz-soak` alongside
  `reopen-after-every-write`.

## 3. User documentation & release engineering (Slices P3 & P4)

- **[docs/BACKUP-AND-RECOVERY.md](BACKUP-AND-RECOVERY.md):** live
  `backupwallet`, offline `purse-backup verify`/`restore`, cold-copy backup,
  schema-version upgrade recovery, and redb format-transition policy
  (ADR-0018).
- **[docs/MIGRATION.md](MIGRATION.md):** seed-only migration from Go
  `dcrwallet` (ADR-0013 Open point 4), complete list of non-seed state,
  watching-only xpub recreation, birthday/gap-limit guidance, and Decrediton
  `--custombinpath` setup (ADR-0005 item 10).
- **[SECURITY.md](../SECURITY.md):** supported versions, vulnerability
  reporting, offline SSH tag + OpenPGP `SHA256SUMS` verification fingerprints
  and exact `gpg`/`sha256sum`/`gh attestation verify` commands.
- **Pure-Rust reproducible builds (`[profile.dist]`, `tools/repro-build.sh`,
  `.github/workflows/release.yml`, CI `no-cc` job):**
  - CI `pure-Rust build check (no C compiler, dcroxide ADR-0014)` passed on
    GitHub Actions (run `48257714768` at `d055a41` and 16/16 run `48410344731`
    at `3d46220`, `36 s`).
  - GitHub Actions `release.yml` `workflow_dispatch` dry-run (`48262421532` at
    `e26feb5`, `tag=dryrun`, non-`v*`) passed **3/3 GREEN** (`dist build A`,
    `dist build B`, and `verify reproducibility` confirming bit-for-bit
    byte-identical `.tar.gz` archives across two separate runners and checkout
    paths with `CC=/bin/false CXX=/bin/false`).
  - Local two-path double-build of `tools/repro-build.sh` across two distinct
    checkout paths and two distinct `CARGO_TARGET_DIR`s produced bit-for-bit
    identical `.tar.gz` SHA-256 digests (`7906e170...a7979a7`) with `0`
    host-path strings across all four binaries (`dcr-purse`, `purse-backup`,
    `treasurykey`, `repaircfilters`).

## 4. ADR-0019 FB6 projection & paired mainnet soak harness (Slice P5)

- Confirmed `Export::project_cfilters_fb6()` (`crates/purse-export-check/src/lib.rs`,
  `fb6_cfilters_projection_matches_adr_0019`) and its live Go oracle
  differentials (`p7_missing_cfilters_oracle`, `p8_exit_scenarios_oracle`)
  implement ADR-0019 FB6 + FB12 completely.
- Added reusable paired Go `dcrwallet` ↔ `dcr-purse` mainnet soak comparator
  under `tools/soak-mainnet/` (`README.md` + `compare_soak.sh`), checking tip
  alignment, `listaccounts`, `getbalance`, and `listtransactions` on a polling
  interval and documenting weekly offline FB6 logical-export verification.

## 5. Adversarial W1/W2 security audit & mutation sweep (Slice P6)

- Recorded in [docs/SECURITY-AUDIT-PREP.md](SECURITY-AUDIT-PREP.md):
  - Verified `0` `unsafe` tokens across all 37 workspace crates, clean
    `cargo-deny`, constant-time disassembly gate, and single provably-guarded
    production `.unwrap()` across all 10 W1/W2 crates.
  - Remediated 4 defense-in-depth findings (`F1`–`F4`) with regression tests:
    redacted `Debug` for `SharedSecrets`, `RpcKeyPair`, `IssuedClientCert`,
    `AuthConfig`, and `BasicAuthenticator`, plus `Zeroize` on temporary HTTP
    Basic auth strings and `Zeroizing` return on `effective_pub_passphrase`.
  - Executed a 12-mutant semantic sweep across `purse-store`, `purse-udb`,
    and `purse-txauthor`: initial kill rate `10/12`, closing the 2 surviving
    `prune_unmined` boundary/stale-vote mutants (`M7`, `M8`) with
    `prune_unmined_expiry_boundary_and_stale_vote` in
    `crates/purse-udb/tests/txstore.rs` to achieve **`12/12` (100% killed)**.

## 6. Consolidated ADR-0014 Phase 13 run of record (Slice P7)

Executed on quiet dedicated `machine d1` (`taskset -c 8-15`) at `d055a41`
([bench-ledger.md](bench-ledger.md), [ADR-0014](adr/0014-performance.md)):

- **Suite A (all 128 `purse-bench` workloads across Phases 1, 4, 5, 6, 7, 10,
  and 12; 63/63 `CHECK`s equal):** zero regressions across any exit criterion.
  Every gated clause remains met with wide margins (`hd.addr20k` `0.551×` /
  `1.82×` faster; `sign.*` `0.249×–0.788×`; `createtx.*` `0.317×–0.709×`;
  `restore.discovery_rescan` `0.220×` / `4.55×` faster vs `≥ 3×`;
  `rpcsync.sync` `0.651×` / `1.54×` faster; `jsonrpc.*` **48/48** strictly
  faster `0.012×–0.683×` with `ws1.signmessage.p50` now `0.500×`; `grpc.*`
  **36/36** strictly faster `0.006×–0.928×`; `mix.roots_512` `214.67 ms` vs
  `≤ 500 ms`).
- **Suite B (SPV 1% packet-loss arms, `PURSE_BENCH_SPV_LOSS_PPM=10000`):**
  - `50 ms` RTT + 1% loss: `spv.sync` **`0.489×`** (**2.04× faster**),
    `spv.rescan` **`0.396×`** (**2.52× faster**), `RssAnon` **`0.960×`**.
  - `50 ms` RTT + `10 Mbps/peer` + 1% loss: `spv.sync` **`0.659×`** (**1.52×
    faster**), `spv.rescan` **`0.366×`** (**2.73× faster**), `RssAnon`
    **`0.948×`**.
- **Suite C (M3 follow-up `m3_followup_measure`, 40,000 blocks):**
  `Counted` Rust I/O `11.75 MiB` setup (`14` syncs), `656.33 MiB` 40k-block
  history sync (`24` syncs), `102.35 MiB` tip/reorg/unmined ingest (`599`
  syncs), active `PruneUnmined` removing 32 expired sends in **`7.79 ms`**
  (`272.3 KiB`, `1` sync), and 8 concurrent reader threads (`>4 threads`) at
  **`31,166.2 ops/s`** (`51.34 ms` wall for 1,600 balance/range/ticket queries,
  100% snapshot-consistent).

## 7. Completed CI Closure & Remaining Pre-1.0 Operational Gates

All implementation, differential, fuzzing, security-audit-prep, release
engineering, 4-platform CI closure, and dedicated-machine benchmark work for
Phases 0–13 is complete.

- **Completed — Formal `OQ6 (a)` Phase 11 (M6) & Phase 12 (M7) closure
  (2026-12-09):** 4-platform GitHub Actions CI run `48410344731` at `3d46220`
  passed **16/16 GREEN** (`ubuntu-latest`, `ubuntu-26.04-arm`, `macos-latest`,
  `windows-latest`, `overflow checks off`, 20-target `fuzz smoke`, `FLINT`,
  `mixsolver speed gate`, `cargo-deny`, `benchmark ratios`, `no-cc`, `constant
  time` disassembly, `clippy`, `doc`, `tools/oracle`, `tools/pinmove`, plus
  `Constant time` timing run `48410344637` green). Promoted `sntrup4591761`,
  `purse-mixsolver`, `purse-mixclient`, `purse-walletrpc`, and `purse-grpc`
  from `ported` to `pinned` in [PARITY.md](PARITY.md) and
  [README.md](../README.md), and marked [PHASE11-EXIT.md](PHASE11-EXIT.md) and
  [PHASE12-EXIT.md](PHASE12-EXIT.md) formally closed.

The remaining calendar-time / external gates before tagging `1.0.0` are:

1. **Paired mainnet soak (brief §6 Phase 13 Exit):** run Go `dcrwallet` and
   `dcr-purse` side-by-side on mainnet via `tools/soak-mainnet/compare_soak.sh`
   over a multi-month period covering real sends, receives, ticket purchases,
   votes, revocations, StakeShuffle mixing, and reorgs with zero divergence.
2. **Optional external security audit** scoped by
   [docs/SECURITY-AUDIT-PREP.md](SECURITY-AUDIT-PREP.md) and **optional live
   funded `testnet3` 4-peer coinjoin broadcast** (once `tDCR` faucet coins
   are available).
3. **Final upstream `dcrwallet v2.2.0` tag pin & first signed release** via
   `git tag -s` + `.github/workflows/release.yml` + offline `SHA256SUMS.asc`
   signature (`SECURITY.md`).
