# Phase 13 — Open Questions and Plan (Hardening, Performance & 1.0 — Milestone M8)

Phase 13 covers brief §6 Phase 13 (Milestone M8), [ADR-0013 Open point 4](adr/0013-no-import-seed-restore-only.md),
[ADR-0014](adr/0014-performance.md) Phase 13 re-measurement,
[ADR-0018](adr/0018-backup-and-recovery.md) backup/recovery docs & schema CI,
[ADR-0019](adr/0019-filters-below-the-birthday.md) FB6 export projection,
[Spec 22](specs/22-aux-packages-tools.md) tools (`treasurykey`,
`repaircfilters`), and release engineering under `dcroxide`'s ADR-0014 policy.

## Already-decided slices completed in Phase 13 (P1–P3)

| Slice | Scope | Status |
|---|---|---|
| **P1** | `crates/purse-tools`: `treasurykey` (Spec 22 §4.7/§5.11, exact Go `flag` parsing & frozen 4-network Schnorr WIF vectors) and `repaircfilters` (Spec 22 §5.9/§5.10.1, `go-flags v1.5.0` CLI, no-echo `PromptIo` password prompt, TLS WebSocket `importcfiltersv2` batching) | done (`6/6` tests green) |
| **P2** | Complete brief §7 Layer 5 fuzz coverage: added `fuzz/fuzz_targets/vsp_parse.rs` (`2,815,113` ASan runs in 31 s, 0 crashes) and `fuzz/fuzz_targets/config_parse.rs` (`2,025,899` ASan runs in 31 s, 0 crashes) — all 20 Layer 5 fuzz targets live and locked in `fuzz/Cargo.lock` | done |
| **P3** | Required user documentation: [BACKUP-AND-RECOVERY.md](BACKUP-AND-RECOVERY.md) (ADR-0018) and [MIGRATION.md](MIGRATION.md) (ADR-0013 Open point 4 / D14 reframed + ADR-0005 item 10 Decrediton guide) | done |

## Owner Decisions (OQ1–OQ6)

All six Phase 13 open questions (`OQ1–OQ6`) were **decided by the project owner
on 2026-12-09 as recommended `(a)`**.

| # | Source | Question | Decision |
|---|---|---|---|
| **OQ1** | Brief §6 Phase 13; `dcroxide` ADR-0014 | **Release engineering, `[profile.dist]`, pure-Rust no-CC CI check, and `SECURITY.md`** | **Decided `(a)` (2026-12-09) — Implemented in P4:** Added `[profile.dist]` (`inherits = "release"`, `strip = "debuginfo"`), `no-cc` pure-Rust CI job (`CC=/bin/false CXX=/bin/false`), [SECURITY.md](../SECURITY.md), `tools/repro-build.sh` (verified locally across two distinct checkout paths and two distinct target directories with bit-for-bit identical `.tar.gz` SHA-256 and `0` host-path hits in all 4 binaries), and `.github/workflows/release.yml` (two-path double-build verification, single `SHA256SUMS` draft release, `actions/attest-build-provenance`, never creating tags or auto-publishing). |
| **OQ2** | Brief §6 Phase 13, §7 Layer 5–6; ADR-0018 | **Scheduled hardening CI (`nightly.yml`)** | **Decided `(a)` (2026-12-09) — Implemented in P4:** Expanded `.github/workflows/nightly.yml` with `restore-differential`, 3-OS `schema-backup-restore` (`every_released_schema_fixture_opens_and_upgrades_to_current` + `purse-backup`), and `fuzz-soak` across all 20 Layer 5 fuzz targets alongside `reopen-after-every-write`. |
| **OQ3** | Brief §6 Phase 13; `PHASE3-EXIT.md` Verdict #5; `PHASE10-EXIT.md`; ADR-0014 | **Packet-loss SPV relay arm and Phase 13 comprehensive ADR-0014 re-measurement** | **Decided `(a)` (2026-12-09) — Implemented in P5, measured in P7:** Added `PURSE_BENCH_SPV_LOSS_PPM` deterministic per-MSS packet-loss arm to `SpvTcpRelay` (`crates/purse-bench/src/{spv.rs,drive.rs}`) and M3 store follow-ups in `crates/purse-udb/tests/measure.rs` (`Counted` Rust I/O bytes/writes/syncs accounting, active `PruneUnmined` removing expired sends, 8 concurrent reader threads `>4 threads`, and configurable `PURSE_UDB_REORG_EVERY` / `PURSE_UDB_DISAPPROVAL_EVERY`); executed quiet-machine run of record at `d055a41` (`e26feb5`). |
| **OQ4** | Brief §6 Phase 13, §7 Gates | **Mutation testing and internal adversarial security audit (`W1`/`W2`)** | **Decided `(a)` (2026-12-09) — Implemented in P6:** Completed W1/W2 adversarial security audit and 12-mutant targeted mutation sweep across `purse-store`, `purse-udb`, and `purse-txauthor` (**12/12 killed** after closing `M7`/`M8` via `prune_unmined_expiry_boundary_and_stale_vote`), plus 4 defense-in-depth hardening fixes (`F1`–`F4`), recorded in [SECURITY-AUDIT-PREP.md](SECURITY-AUDIT-PREP.md). |
| **OQ5** | Brief §6 Phase 13 Exit; ADR-0019 FB6 | **ADR-0019 FB6 below-birthday export projection and paired mainnet soak harness** | **Decided `(a)` (2026-12-09) — Implemented in P5:** Confirmed `Export::project_cfilters_fb6()` (`crates/purse-export-check/src/lib.rs`) and its live Go oracle differentials (`p7_missing_cfilters_oracle`, `p8_exit_scenarios_oracle`) cover ADR-0019 FB6 + FB12 completely; added reusable paired Go `dcrwallet` vs `dcr-purse` mainnet soak comparator in `tools/soak-mainnet/`. |
| **OQ6** | `PHASE11-EXIT.md`; `PHASE12-EXIT.md` | **Formal closure of Phase 11 (M6) and Phase 12 (M7)** | **Decided `(a)` (2026-12-09) — Closed on 16/16 4-platform CI run `48410344731` at `3d46220` (`Constant time` `48410344637` green):** Promoted `sntrup4591761`, `purse-mixsolver`, `purse-mixclient`, `purse-walletrpc`, and `purse-grpc` from `ported` to `pinned` in `PARITY.md` and `README.md` and marked `PHASE11-EXIT.md` and `PHASE12-EXIT.md` formally closed. |

## Slice Ledger (P1–P7)

| Slice | Scope | Status |
|---|---|---|
| **P1** | `crates/purse-tools`: `treasurykey` + `repaircfilters` (Spec 22) | done (`11ea5aa`) |
| **P2** | Layer 5 fuzz completion: `vsp_parse` + `config_parse` + desktop ASan soaks | done (`11ea5aa`) |
| **P3** | User docs: `docs/BACKUP-AND-RECOVERY.md` (ADR-0018) + `docs/MIGRATION.md` (ADR-0013) | done (`11ea5aa`) |
| **P4** | Release engineering (`[profile.dist]`, `no-cc` CI check, `SECURITY.md`, `release.yml`, `tools/repro-build.sh` verified bit-for-bit reproducible) + scheduled `nightly.yml` hardening (OQ1, OQ2) | done (`d055a41`) |
| **P5** | ADR-0019 FB6 export projection verified + paired mainnet soak harness (`tools/soak-mainnet/`) + packet-loss SPV relay (`PURSE_BENCH_SPV_LOSS_PPM`) & M3 follow-ups (`Counted` I/O, active `PruneUnmined`, 8 concurrent readers) (OQ3, OQ5) | done (`d055a41`) |
| **P6** | Targeted mutation sweep (`purse-store`, `purse-udb`, `purse-txauthor`: 12/12 killed) + internal adversarial W1/W2 audit (`F1`–`F4` fixed, [SECURITY-AUDIT-PREP.md](SECURITY-AUDIT-PREP.md)) (OQ4) | done (`d055a41`) |
| **P7** | Phase 13 consolidated ADR-0014 re-measurement on quiet dedicated machine (`all-workloads` 128 workloads zero regressions, SPV 1% packet-loss `1.52×–2.04×` faster, M3 `Counted` I/O + active `PruneUnmined` + 8 readers `31,166 ops/s`) + [PHASE13-EXIT.md](PHASE13-EXIT.md) + `release.yml` dry-run `48262421532` (3/3 green) | done (`e26feb5`) |
| **P8** | 4-platform CI fixes (`489a9a4`, `ca25525`, `fcda47e`, `0cb4aa0`, `ee14d38`, `3d46220`) achieving 16/16 green CI (`48410344731`) + formal `OQ6 (a)` closure of Phase 11 (M6) and Phase 12 (M7) | done |
