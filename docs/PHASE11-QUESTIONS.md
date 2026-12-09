# Phase 11 — Open Questions and Decisions (StakeShuffle Mixing — Milestone M6)

Every open question in [spec 12 §13](specs/12-mixclient-protocol.md) (items
1–17), [spec 13 §13](specs/13-wallet-mixing-integration.md) (items 1–9),
`docs/SKEW.md` (`dcrd/mixing v0.7.5` vs `dcroxide-mixing`), and the Phase 1–10
mixing carry-overs was triaged on 2026-12-08 and **decided by the project owner
on 2026-12-08**, each as recommended **(a)** ("accept all and start please!").

Prior ADRs and phases already govern the fixed invariants carried into Phase 11:
- [ADR-0010](adr/0010-mixing-root-solver.md) (D8): native in-process solver
  (`crates/purse-mixsolver`, FLINT-verified, CI speed-gated); `--csppsolver`
  accepted and never executed, emitting one warning under `--mixing`
  (`--csppsolver is ignored: mixing roots are solved in process`);
  `PRFlagCanSolveRoots` always set; non-solving FP wait ported behind a
  test-only switch (Open point 5).
- `sntrup4591761` sort variant (`Q40`, project owner 2026-11-19): unsigned sort
  matching Go ≥ 1.26 on 64-bit targets (`crates/sntrup4591761`).
- [ADR-0008](adr/0008-concurrency-model.md): pure OS threads +
  `crossbeam-channel` + `Ctx` (no async runtime in `purse-mixclient`).
- Phase 8 OQ6 (a): `purse-loader::Loader::create_new_wallet` already forwards
  `mix_split_limit` (fixing Spec 13 Q1).
- Phase 9 OQ8 (a): `purse-ticketbuyer` already preserves Go's `limit == 0`
  under mixing (`Q7`).
- Phase 10 OQ4 (a): `purse-p2p` already matches `notfound` against both tx and
  mix request tables (fixing Spec 13 Q5 / `QK-0366`).

## Decisions (OQ1–OQ8)

| # | Spec / Source | Question | Decision (project owner, 2026-12-08) |
|---|---|---|---|
| **OQ1** | Spec 12 §12.2, §13 #7/#11; Spec 13 §13 #1; `SKEW.md` | Crate layout, `keyagreement`/ECDH, and `dcroxide-mixing` reuse | **(a)** Add `crates/purse-mixclient` linking `dcroxide-mixing` at the pinned `1587ca1` rev (`utxo_fetcher = None`, `no_mempool_spent`, plus `Mutex`+`Condvar` blocking `receive` wrapper), `sntrup4591761`, and `purse-mixsolver`; implement `keyagreement` inside `purse-mixclient` using constant-time secp256k1 ECDH via `k256` (already in `Cargo.lock` 0.14.0 — zero new crates or pin bump); verify `dcroxide-mixing` `Pool` + primitives + `keyagreement` differentially against Go `dcrd/mixing@v0.7.5` via `tools/oracle/cmd/mixing`. |
| **OQ2** | Spec 12 §13 #1, #2, #12 (`Q3`, `Q5`, `Q6`, `Q10`, `Q14`, `Q32`, `Q33`) | Secret hygiene & reliability fixes in `purse-mixclient` | **(a)** Fix under ADR-0012 Rules 2/6/7: seek ChaCha20 back to post-keygen offset before every `Encapsulate` pass so ciphertexts remain blame-verifiable after non-fresh re-formation (`Q3`); track `revealed_any` across pairing iterations so revealed secrets are never re-queued (`Q6`); avoid orphaned/hung `Dicemix` calls (`Q10`/`Q32`/`Q33`); per-run coinjoin builder (`Q14`); condvar/deadline wait instead of busy-spin in test-only non-solving FP path (`Q5` / ADR-0010 Open point 5). |
| **OQ3** | Spec 12 §13 #3, #12, #13, #17 (`Q1`, `Q2`, `Q4`, `Q8`, `Q11`, `Q12`, `Q19`, `Q22`, `Q28`, `Q34`, `Q35`, `Q37`, reveal-before-recording) | Protocol-agreement quirks affecting session IDs, exclusion sets, or tx bytes | **(a)** Reproduce every wire/exclusion-visible rule strictly (`Run == 0`, post-DC `begin + 5T` wait, `Q4` size-limit truncation, `Q8` wire `mtot <= 512` SR cap, `Q11` 3 min testnet3 / 10 min other, `Q12` decap blame on decapsulating peer, `Q19` `totalPRs / 2` integer threshold, `Q22` null witness fields, `Q28` duplicate blame count arithmetic, `Q34` `RemoveConfirmedSessions` at epoch tick, `Q35` unreduced SR comparison in blame, `Q37` non-gating send errors, reveal-before-recording). |
| **OQ4** | Spec 12 §13 #16 (`Q41`); Spec 13 §13 #4 (`Q3`) | `CoinJoin.Tx()` signature completeness for 2nd+ local request in same session | **(a)** Hand every local `CoinJoin` in a completed session the **fully signed** merged transaction (same tx hash and `MixedIndices`, fixing half-signed `SplitTx` in multi-ticket mixed buys while keeping idempotent publish handling for `-40` duplicate / already-mined replies). |
| **OQ5** | Spec 13 §13 #2, #6 (`Q2`, `Q15`, `Q16`) | `--mixsplitlimit` validation & `OP_SSTXCHANGE` eligibility | **(a)** Reject negative `--mixsplitlimit` cleanly instead of panicking (ADR-0012 Rule 2; `0` stays valid as non-acquiring semaphores); preserve exact `splitPoints` / `smallestMixChange` / `findEligibleOutputsAmount` parity; empirically test `OP_SSTXCHANGE` against live `dcrd` mixpool in M6 and exclude from automatic `MixAccount` selection if confirmed rejected by `dcrd`. |
| **OQ6** | Spec 12 §13 #9, #10, #15; Spec 13 §13 #8 | Shutdown latency & `MIXC`/`MIXP` logging | **(a)** Match Go's clean-stop contract in `Client::run(ctx)`: stop forming new sessions immediately, return `ErrStopping` to pending unpaired callers, and allow in-progress sessions to finish (bounded by stage/epoch deadline) before backend teardown; wire `MIXC`/`MIXP` logs cleanly (fixing `Q16`'s wrong log variable / missing arg). |
| **OQ7** | `PARITY.md` line 25 (`sntrup4591761` soak) | Fuzz soak & pinning for mixing crates at Phase 11 exit | **(a)** Add `fuzz/fuzz_targets/mix_msg.rs`, run a targeted desktop fuzz soak on `sntrup4591761` (and `mix_msg` / `mixsolver`), and promote `sntrup4591761`, `purse-mixsolver`, and `purse-mixclient` to `pinned` on formal Phase 11 / Milestone M6 owner closure. |
| **OQ8** | Brief §6 M6, §7 Layer 5 & Layer 7 | Milestone M6 acceptance & verification scope | **(a)** (1) **4-platform CI:** `tools/oracle/cmd/mixing` full byte/transcript/blame/pool/wallet-math differential + ported upstream `mixclient` honest & CT/SR/DC disruption tests + wallet/ticketbuyer/JSON-RPC mixing suites + `mix_msg` fuzz target; (2) **Live M6 desktop acceptance (`m6_mixing.rs`, env-gated):** live simnet (RPC + SPV against `dcrd release-v2.1.7` and `dcroxide 1587ca1`) and live `testnet3` (3-minute epochs) mixing with unmodified Go `dcrwallet 54b85b33` peers across denominations, mixed ticket purchases (`mixedSplit` + trickle), and induced per-stage failure runs verifying identical blame sets and `dcr-purse` never blamed. |

## Slice Ledger (P0–P7)

| Slice | Scope | Status |
|---|---|---|
| **P0** | Record OQ1–OQ8 (`PHASE11-QUESTIONS.md`, brief), add `dcroxide-mixing`/`k256` to workspace, build `tools/oracle/cmd/mixing` (`NewKX`, `Encapsulate`, `SharedSecrets`, `Commitment`, `dcnet`/`sid`/`signatures`/`utxoproof`, `coinjoinSize`, `mixpool`, `PossibleCoinJoin`, denomination selection, `smallestMixChange`, `dicemixExpiry`) | done |
| **P1** | `crates/purse-mixclient` core crypto, pool, coinjoin & limits (`keyagreement`, blocking `MixPool`, `CoinJoin`, `limits`, `constantTimeOutputSearch`, `constTimeSlotSearch`, `validateMergedCoinjoin`) + `fuzz/fuzz_targets/mix_msg.rs` + Go oracle differentials | done |
| **P2** | `crates/purse-mixclient` protocol engine (OS-threaded `Client`, epoch ticker + injectable test hooks, pairing, KE/CT/SR/FP/DC/CM state machine, size limiting, alternate sessions, blame verification, non-solving FP test wait) + ported upstream honest & CT/SR/DC disruption + timeout/blame suites | done |
| **P3** | `crates/purse-wallet` mixing integration (`src/mixing.rs`, `Wallet::run`, `MixOutput`, `MixAccount`, `PossibleCoinJoin`, `GetCoinjoinTxsSumbByAcct`, semaphores, `mixed_split` + trickle in `src/tickets.rs`, `MixingHook` adapters for `purse-rpcsync` and `purse-spv`) | done |
| **P4** | End-to-end wiring in `purse-ticketbuyer`, `purse-jsonrpc` (`mixaccount`, `mixoutput`, `getcoinjoinsbyacct`, `purchaseticket --mixing`), and `dcr-purse` (`--mixing`, `--mixchange`, `--csppsolver` warning, `MIXC`/`MIXP` loggers, `Wallet::run` in RPC and SPV loops) + `daemon_e2e` tests | done |
| **P5** | Cross-language Go + Rust `mixclient` interop suite (fast-epoch 4-peer honest + per-stage failure/blame runs directly between Rust `purse-mixclient` and Go `dcrd/mixing/mixclient`) + `sntrup4591761` fuzz soak | done |
| **P6** | Live Milestone M6 acceptance (`crates/dcr-purse/tests/m6_mixing.rs`): live simnet (RPC & SPV against `dcrd release-v2.1.7`, `dcroxide 1587ca1`, Go `dcrwallet 54b85b33`) + live `Q16` `OP_SSTXCHANGE` proof + `testnet3` 3-minute epoch harness | done |
| **P7** | `docs/PARITY.md`, `docs/QUIRKS.md`, `docs/SKEW.md`, `docs/PHASE11-EXIT.md`, `README.md`, 4-platform CI verification, and formal Phase 11 / Milestone M6 owner closure | pending |
