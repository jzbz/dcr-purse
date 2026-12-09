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

## Open questions for project owner (OQ1–OQ6)

| # | Source | Question | Options & Recommendation |
|---|---|---|---|
| **OQ1** | Brief §6 Phase 13; `dcroxide` ADR-0014 | **Release engineering, `[profile.dist]`, pure-Rust no-CC CI check, and `SECURITY.md`** | **(a) Recommended:** Add `[profile.dist]` (`inherits = "release"`, `strip = "debuginfo"`), a `no-cc` pure-Rust CI check (confirming no build script invokes a C compiler), `SECURITY.md` (with release-signing fingerprints and verification steps), `tools/repro-build.sh`, and a `workflow_dispatch`-testable `.github/workflows/release.yml` implementing `dcroxide` ADR-0014 (Tier 1 `x86_64-unknown-linux-gnu` double-build byte-equality check in CI, single `SHA256SUMS` draft release, `actions/attest-build-provenance`, never creating a tag or auto-publishing; owner signs tag + `SHA256SUMS` offline). **(b)** Defer `release.yml` and `repro-build.sh` until `dcrwallet v2.2.0` is tagged. |
| **OQ2** | Brief §6 Phase 13, §7 Layer 5–6; ADR-0018 | **Scheduled hardening CI (`nightly.yml`)** | **(a) Recommended:** Expand `.github/workflows/nightly.yml` (daily cron + `workflow_dispatch`) to add: (1) extended ASan fuzz soak across all 20 targets (rotated or 3–5 min/target), (2) standing Layer 6 simnet restore-from-seed differential (`purse-rpcsync` + `purse-spv` against Go `dcrwallet 54b85b33`), and (3) explicit released-schema upgrade check (`purse-store` `every_released_schema_fixture_opens_and_upgrades_to_current` + `purse-backup` restore). **(b)** Keep `nightly.yml` as `rt.reopen` only. |
| **OQ3** | Brief §6 Phase 13; `PHASE3-EXIT.md` Verdict #5; `PHASE10-EXIT.md`; ADR-0014 | **Packet-loss SPV relay arm and Phase 13 comprehensive ADR-0014 re-measurement** | **(a) Recommended:** Add a configurable packet-loss arm (`PURSE_BENCH_SPV_LOSS_PPM`) to `SpvTcpRelay` (`crates/purse-bench/src/spv.rs`) and add the M3 store-measurement follow-ups (`PruneUnmined` active pruning, disapproval/reorg rates, Rust bytes-written accounting, >4 threads) to `purse-bench`, then run the consolidated Phase 13 re-measurement on quiet `machine d1` on owner go-ahead. **(b)** Skip new benchmark arms and keep existing Phases 1–12 runs of record as final. |
| **OQ4** | Brief §6 Phase 13, §7 Gates | **Mutation testing and internal adversarial security audit (`W1`/`W2`)** | **(a) Recommended:** Run `cargo-mutants` (or targeted mutation sweeps) on `purse-store`, `purse-udb`, and `purse-txauthor`, and perform a structured adversarial audit across all W1/W2 surfaces (key handling/zeroization, constant-time paths, storage engine, JSON-RPC/gRPC mTLS auth, StakeShuffle mixing client), recording findings and dispositions in `docs/SECURITY-AUDIT-PREP.md` ahead of any external review. **(b)** Defer mutation testing until external review. |
| **OQ5** | Brief §6 Phase 13 Exit; ADR-0019 FB6 | **ADR-0019 FB6 below-birthday export projection and paired mainnet soak harness** | **(a) Recommended:** Specify and implement the `ADR-0019` FB6 `[cfilters]` below-birthday export projection in `purse-export-check` and `tools/oracle/cmd/oprunner`, and add a reusable paired Go `dcrwallet` + `dcr-purse` mainnet soak runner (`tools/soak-mainnet/`) that periodically compares logical exports and balances with zero manual intervention. **(b)** Keep the mainnet soak restricted to genesis-born wallets (no FB6 projection yet). |
| **OQ6** | `PHASE11-EXIT.md`; `PHASE12-EXIT.md` | **Formal closure of Phase 11 (M6) and Phase 12 (M7)** | **(a) Recommended:** Once 4-platform CI run `48251330189` (or the Phase 13 P1–P3 commit CI run) finishes 15/15 green across all platforms, formally close Phase 11 (M6) and Phase 12 (M7), promoting `sntrup4591761`, `purse-mixsolver`, `purse-mixclient`, `purse-walletrpc`, and `purse-grpc` from `ported` to `pinned` in `PARITY.md` and `README.md`. **(b)** Keep Phase 11 open until live funded `testnet3` 4-peer coinjoin broadcast is run; close Phase 12 (M7) only. |

## Slice Ledger (P1–P7)

| Slice | Scope | Status |
|---|---|---|
| **P1** | `crates/purse-tools`: `treasurykey` + `repaircfilters` (Spec 22) | done |
| **P2** | Layer 5 fuzz completion: `vsp_parse` + `config_parse` + desktop ASan soaks | done |
| **P3** | User docs: `docs/BACKUP-AND-RECOVERY.md` (ADR-0018) + `docs/MIGRATION.md` (ADR-0013) | done |
| **P4** | Release engineering (`[profile.dist]`, `no-cc` CI check, `SECURITY.md`, `release.yml`, `tools/repro-build.sh`) + scheduled `nightly.yml` hardening (OQ1, OQ2) | pending owner decision |
| **P5** | ADR-0019 FB6 export projection + paired mainnet soak harness + packet-loss SPV relay & M3 gaps (OQ3, OQ5) | pending owner decision |
| **P6** | Mutation testing (`purse-store`, `purse-udb`, `purse-txauthor`) + internal adversarial W1/W2 audit (`docs/SECURITY-AUDIT-PREP.md`) (OQ4) | pending owner decision |
| **P7** | Phase 13 consolidated ADR-0014 re-measurement, multi-month paired mainnet soak kick-off, and `docs/PHASE13-EXIT.md` | pending owner decision |
