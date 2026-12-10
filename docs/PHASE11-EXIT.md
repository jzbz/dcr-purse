# Phase 11 exit record (StakeShuffle Mixing — Milestone M6)

The brief's Phase 11 exit (section 6, Phase 11, Milestone M6, governed by
[ADR-0010](adr/0010-mixing-root-solver.md) / D8,
[ADR-0008](adr/0008-concurrency-model.md), and
[PHASE11-QUESTIONS.md](PHASE11-QUESTIONS.md) OQ1–OQ8) requires:

1. StakeShuffle / DiceMix Light mixing client (`purse-mixclient`) linking
   `dcroxide-mixing` (client-side pool with `utxo_fetcher = None` and
   `no_mempool_spent`, plus blocking `Mutex`+`Condvar` `receive` wrapper),
   `sntrup4591761`, `purse-mixsolver` (in-process root solving per ADR-0010,
   always advertising `PRFlagCanSolveRoots`), and constant-time secp256k1 ECDH
   `keyagreement` via `k256`.
2. Byte-exact differential verification against pinned Go
   `github.com/decred/dcrd/mixing@v0.7.5` (`tools/oracle/cmd/mixing`), ported
   honest and per-stage disruption/blame protocol suites, and direct
   cross-language Go + Rust `mixclient` 4-peer interoperability
   (`tools/oracle/cmd/mixinterop` + `crates/purse-mixclient/tests/go_interop.rs`).
3. Wallet, ticketbuyer, JSON-RPC, RPC/SPV sync hook, and daemon wiring
   (`crates/purse-wallet/src/mixing.rs`, `mixed_split` + trickle in
   `crates/purse-wallet/src/tickets.rs`, `WalletMixingHook` in `purse-rpcsync`,
   `WalletSpvMixingHook` in `purse-spv`, `mix_change` in `purse-ticketbuyer`,
   live `mixaccount`/`mixoutput`/`getcoinjoinsbyacct`/mixed `purchaseticket` in
   `purse-jsonrpc`, and `--mixing`/`--mixchange`/`--csppsolver` warning +
   `MIXC`/`MIXP` logging in `dcr-purse`).
4. Fuzz coverage and desktop ASan fuzz soaks on `sntrup_decapsulate` and
   `fuzz/fuzz_targets/mix_msg.rs` (OQ7 (a)).
5. Live Milestone M6 acceptance (`crates/dcr-purse/tests/m6_mixing.rs`):
   - Live mixed-fleet simnet acceptance against `dcrd release-v2.1.7`,
     `dcroxide 1587ca1`, and unmodified Go `dcrwallet 54b85b33` across RPC and
     SPV peers concurrently running `mixaccount` and mixed `purchaseticket` in
     a real 10-minute epoch, plus empirical OQ5 (a) `Q16` `OP_SSTXCHANGE`
     verification directly against live `dcrd`.
   - Live public `testnet3` 3-minute-epoch SPV mixing harness (2 Rust + 2 Go
     SPV peers).
6. Full 4-platform CI green across Linux x86-64, Linux arm64, macOS, and
   Windows (`PURSE_REQUIRE_ORACLE=1`).

*Status: **closed** (2026-12-09, decided, project owner, Phase 13 OQ6 (a)): all
implementation slices (`P0–P7`), Go oracle differentials, direct cross-language
Go/Rust `mixinterop` honest & CT/SR/DC/CM disruption tests, desktop ASan fuzz
soaks (`sntrup_decapsulate` & `mix_msg`), live Milestone M6 mixed-fleet simnet
acceptance (`dcrd release-v2.1.7` + `dcroxide 1587ca1` + Go `dcrwallet
54b85b33`), live empirical `Q16` `OP_SSTXCHANGE` proof, and 16/16 4-platform
GitHub Actions CI run `48410344731` at `3d46220` (`Constant time` run
`48410344637` green) are complete. Live public `testnet3` 3-minute-epoch SPV
sync and epoch ticking passed, while optional live 4-peer `testnet3` coinjoin
broadcast remains deferred pending tDCR faucet funding (see §5 below).
`sntrup4591761`, `purse-mixsolver`, and `purse-mixclient` are promoted to
`pinned` in [PARITY.md](PARITY.md) and [README.md](../README.md).*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`.
Acceptance `dcrd` / `dcrctl`: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate keeps
`#![forbid(unsafe_code)]`, `missing_docs = "deny"`, and passes
`cargo deny check` with zero duplicate versions.

All eight Phase 11 open questions (OQ1–OQ8) were decided by the project owner
on 2026-12-08 as recommended `(a)` ([PHASE11-QUESTIONS.md](PHASE11-QUESTIONS.md)).

## 1. Mixing protocol crate (`purse-mixclient`) and Go differentials

- **Code (`crates/purse-mixclient`, slices P0–P2):**
  - `keyagreement.rs`: constant-time secp256k1 ECDH via `k256` (`0.14.0`,
    already in `Cargo.lock`) combined with `sntrup4591761` KEM, reproducing Go
    `dcrd/mixing@v0.7.5/keyagreement` (`NewKX`, `Encapsulate`, `SharedSecrets`,
    `Commitment`).
  - `pool.rs`: client-side `MixPool` wrapping `dcroxide-mixing::Pool`
    (`utxo_fetcher = None`, `no_mempool_spent`) with `Mutex`+`Condvar` blocking
    `receive` waiters and teardown grace (`recent_message`).
  - `coinjoin.rs` & `limits.rs`: `CoinJoin` builder, Schnorr UTXO ownership
    proofs, `constant_time_output_search`, `const_time_slot_search`,
    `validate_merged_coinjoin_all_blamed`, size/fee limits, and OQ4 (a)
    fully-signed merged transaction delivery for all local session peers.
  - `client.rs` & `blame.rs`: OS-threaded CoinShuffle++ / DiceMix Light
    `Client` (`ADR-0008`), epoch ticker + injectable test hooks, pairing,
    KE/CT/SR/FP/DC/CM state machine, in-process `purse-mixsolver` root solving
    (ADR-0010, always advertising `PRFlagCanSolveRoots`, with non-solving FP
    wait behind a test-only switch), size-limiting truncation, alternate
    sessions, blame verification and secret reveal (`RS`), OQ2 (a) secret
    hygiene & reliability fixes (`Q3` ChaCha20 offset rewind, `Q5`
    condvar/deadline wait, `Q6` `revealed_any` guard, `Q10`/`Q32`/`Q33`
    non-hanging callers, `Q14` per-run builder), OQ3 (a) strict wire/exclusion
    rules (`Run == 0`, `begin + 5T`, `Q4`, `Q8`, `Q11`, `Q12`, `Q19`, `Q22`,
    `Q28`, `Q34`, `Q35`, `Q37`, reveal-before-recording), and OQ6 (a) bounded
    clean shutdown + `MIXC` logging.
- **Go oracle (`tools/oracle/cmd/mixing`) & protocol suites:**
  - `crates/purse-mixclient/tests/oracle_mixing.rs`: **8/8** byte-exact
    differentials against pinned `github.com/decred/dcrd/mixing@v0.7.5`
    (`NewKX`, `Encapsulate`, `SharedSecrets`, `Commitment`, `dcnet`,
    `SortPRsForSession`, `SignMessage`/`VerifyMessage`, UTXO proofs, coinjoin
    size/limits, and `mixpool`).
  - `crates/purse-mixclient/tests/client_protocol.rs`: **11/11** deterministic
    protocol tests covering honest multi-peer sessions, non-solving FP wait,
    CT/SR/DC/CM disruption with blame recovery, alternate sessions, and clean
    shutdown.
- **Cross-language Go + Rust `mixclient` interop (`tools/oracle/cmd/mixinterop`,
  slice P5):**
  - `crates/purse-mixclient/tests/go_interop.rs`: **6/6** cross-language
    4-peer tests directly bridging Rust `purse-mixclient` and pinned Go
    `dcrd/mixing@v0.7.5/mixclient` + `mixpool` over NDJSON wire payloads:
    - `go_rust_honest_4peer`: Rust `purse-mixsolver` solves FP for non-solving
      Go peers (`csppsolver` absent) and merges a fully secp256k1-verified
      coinjoin across all Go and Rust inputs.
    - Rust CT / SR / DC / CM disruption tests: blamed identically by both Go
      and Rust with 4-peer recovery on the next run.
    - Go CT disruption test (`go_rust_go_peer_ct_disruption_blamed_by_rust`):
      Go disruptor blamed by Rust with 4-peer recovery.
  - Total `purse-mixclient` suite: **25/25 green**.

## 2. Wallet, ticketbuyer, JSON-RPC, sync hook, and daemon wiring

- **`crates/purse-wallet` (slices P3 & P6):**
  - `src/mixing.rs`: `Wallet::run`, `MixOutput`, `MixAccount` (excluding
    `OP_SSTXCHANGE` outputs per OQ5 (a) / `Q16`), `PossibleCoinJoin`,
    `GetCoinjoinTxsSumbByAcct`, `SPLIT_POINTS` / `select_mix_denomination` /
    `smallest_mix_change` / `dicemix_expiry`, per-denomination semaphores, and
    negative `mix_split_limit` rejection (`wallet.rs`, OQ5 (a)).
  - `src/tickets.rs`: `mixed_split`, mixed ticket trickle, mixed subsidy
    commitment, and OQ4 (a) `-40` duplicate/already-mined split publish
    tolerance.
  - `src/chain_proc.rs`: `expire_mix_messages` hooked into tip updates.
  - `crates/purse-wallet/tests/mixing.rs`: **6/6** tests green under
    `PURSE_REQUIRE_ORACLE=1` (`oracle_possible_coinjoin_matches_go`,
    `oracle_denom_select_and_expiry_matches_go`,
    `wallet_open_rejects_negative_mix_split_limit`,
    `mix_account_skips_op_sstxchange_outputs`,
    `wallet_mixed_ticket_purchase_e2e`,
    `wallet_mix_account_and_mix_output_e2e`).
- **`crates/purse-rpcsync` & `crates/purse-spv` (slices P3 & P4):**
  - `WalletMixingHook` (`purse-rpcsync`) and `WalletSpvMixingHook` (`purse-spv`)
    forwarding incoming mix messages into `Wallet::accept_mix_message_by_source`
    and serving `mix_message` for `getdata`, plus spawning `Wallet::run` inside
    `purse-spv::Syncer::run_inner` when `mixing_enabled()`.
- **`crates/purse-ticketbuyer` (slice P4):**
  - Wired `mix_change` to dispatch `Wallet::mix_account` on `run_ctx` at tip
    changes (`tb_run_mix_change_dispatches_mix_account_on_tip_change`).
- **`crates/purse-jsonrpc` (slice P4):**
  - Replaced Phase 11 stubs with live `mixaccount`, `mixoutput` (returning
    `null`), `getcoinjoinsbyacct`, and mixed `purchaseticket`
    (`test_mixing_jsonrpc_live_mixaccount_mixoutput_and_getcoinjoins`).
- **`crates/dcr-purse` (slice P4):**
  - Removed the Phase 11 startup block on `--mixing` / `--mixchange`, attached
    `WalletMixingHook` / `WalletSpvMixingHook` and `MIXC` logger, emitted the
    ADR-0010 `--csppsolver is ignored: mixing roots are solved in process`
    warning, fixed `rpcsetup.rs` to pass parsed `cfg.mixed_account_name`, and
    aligned ticketbuyer/mixchange account lookup & `--votingaccount`
    enforcement with `dcrwallet.go:289-355` (`tests/daemon_e2e.rs` **7/7**).

## 3. Fuzzing and ASan desktop soak (OQ7 (a))

- Added `fuzz/fuzz_targets/mix_msg.rs` covering wire decode/encode and
  `dcroxide-mixing` / `purse-mixclient` pool/message validation
  (`cargo metadata --locked --manifest-path fuzz/Cargo.toml` verified, wired
  into CI `fuzz smoke`).
- Executed targeted desktop ASan fuzz soaks on an x86_64 Linux desktop
  (nightly Rust + ASan, zero crashes/timeouts/artifacts):
  - `sntrup_decapsulate`: **`3,709`** runs in `61 s` (`cov: 1317`, `ft: 2489`,
    `corp: 43`), `0` crashes.
  - `mix_msg`: **`362,582`** runs in `61 s` (`cov: 3772`, `ft: 7958`,
    `corp: 512`, `5,943 exec/s`), `0` crashes.

## 4. Empirical OQ5 (a) `Q16` (`OP_SSTXCHANGE`) verdict

- Upstream `dcrd/mixing@v0.7.5/mixpool/mixpool.go:1485-1501` (`validatePairRequest`)
  only accepts `utxo.Opcode` in `{0, OP_SSGEN, OP_SSRTX, OP_TGEN}`: an
  `OP_SSTXCHANGE` (`0xbd`) P2PKH output with `Opcode = 0` fails
  `stdscript.ExtractPubKeyHashV0` and triggers bannable `ErrInvalidUTXOProof`.
- Live empirical verification in `m6_live_simnet_q16_op_sstxchange` against
  `dcrd release-v2.1.7` and unmodified Go `dcrwallet 54b85b33` (**PASSED**):
  - Explicit `mixoutput <sstx_txid>:2` on both Go `dcrwallet` and `dcr-purse`
    defaults to `Tree = TX_TREE_REGULAR` (`0`) and is rejected identically with
    `output <txid>:2 is not unspent`.
  - Automatic `mixaccount` on a confirmed `OP_SSTXCHANGE` (`Tree =
    TX_TREE_STAKE`) output on unmodified Go `dcrwallet 54b85b33` fails with
    `dcrd.PublishMixMessages: Rejected mix message: invalid UTXO ownership proof`.
  - `dcr-purse`'s `Wallet::mix_account` excludes `OP_SSTXCHANGE` credits per
    approved OQ5 (a) and returns `Ok(Null)` cleanly without touching `dcrd`'s
    mixpool.

## 5. Milestone M6 live acceptance (`crates/dcr-purse/tests/m6_mixing.rs`)

Executed live on 2026-12-08 on an x86_64 Linux desktop (`dcrd release-v2.1.7`,
`dcroxide 1587ca1`, unmodified Go `dcrwallet 54b85b33`, `dcr-purse`; env-gated
`#[ignore]` integration suite with zero hardcoded paths):

1. **`m6_live_simnet_mixed_fleet_rpc_and_spv` — PASSED (3 consecutive live
   10-minute-epoch runs):**
   - Topology: live `dcrd release-v2.1.7` peered over P2P with live `dcroxide
     1587ca1`, serving 4 concurrent live mixing daemons: `rust-rpc` (`dcr-purse`
     RPC on `dcrd`), `rust-spv` (`dcr-purse --spv` on `dcroxide`), `go-rpc`
     (Go `dcrwallet 54b85b33` RPC on `dcrd`), and `go-spv` (Go `dcrwallet --spv`
     on `dcroxide`).
   - All 4 concurrently completed `mixaccount` across two UTXOs (`4× 1<<18` and
     `2× 1<<18`, returning `Ok(Null)`) and mixed `purchaseticket` (returning
     valid ticket hashes after trickle) in a single real 10-minute epoch, with
     `dcr-purse`'s in-process `purse-mixsolver` solving FP for the non-solving
     Go `dcrwallet` peers.
   - All 4 peers reported identical `getcoinjoinsbyacct: {"mixed": 7}` and
     atom-identical `mixed` balances (`spendable: 0.01572864`,
     `lockedbytickets: 0.0002298`, `total: 0.01595844`, `votingauthority:
     0.0002`).
   - All 4 mixed tickets (2 Rust + 2 Go) spent distinct outputs of 1 shared
     cross-client CoinShuffle++ split transaction (`bcb78878...` in the latest
     run; `b4c5d5b5...` and `d3e16225...` in prior runs), with zero bans and
     zero unexpected disconnects in `dcrd` and `dcroxide` logs.
2. **`m6_live_simnet_q16_op_sstxchange` — PASSED:**
   - Confirmed live OQ5 (a) `Q16` behavior side-by-side between `dcr-purse`
     (`Ok(Null)`) and Go `dcrwallet 54b85b33` (`Rejected mix message: invalid
     UTXO ownership proof`) on `dcrd release-v2.1.7`.
3. **`m6_live_testnet3_3min_epoch_mixing` — harness ready, live coinjoin
   broadcast pending tDCR faucet funding:**
   - Verified `dcr-purse --testnet --spv --mixing` syncing all `2,063,759`
     public `testnet3` headers from genesis (~3× faster than Go `dcrwallet`)
     and ticking 3-minute `MIXC` epochs live on public `testnet3`.
   - Live 4-peer coinjoin broadcast on public `testnet3` was deferred at owner
     direction until the test seed is funded via faucet (the prior M2 seed holds
     `0.00001123` tDCR from one mined block, and `testnet3`'s 1% PoW subsidy at
     height `2,063,770` is `1,111` atoms/block, making PoW funding impractical).
   - The harness supports `PURSE_M6_TESTNET_REUSE_DIR=1` so it can be executed
     directly once funded without re-syncing 2.06M headers.

## 6. 4-platform CI verification

- **GitHub Actions CI run `48410344731` at `3d46220` (2026-12-09) — 16/16
  GREEN:** `rustfmt + clippy`, `cargo doc (-D warnings)`, `test (ubuntu-latest)`,
  `test (ubuntu-26.04-arm)`, `test (macos-latest)`, `test (windows-latest)`,
  `test (overflow checks off, as release ships)`, `FLINT differential
  (purse-mixsolver)`, `mixsolver speed gate (ADR-0010)`, `fuzz smoke (60s per
  target)` (all 20 targets), `go vet and go test (tools/oracle)`, `go vet and
  go test (tools/pinmove)`, `benchmark ratios against Go (ADR-0014, 2x)`,
  `cargo-deny (licenses, advisories, sources, bans)`, `pure-Rust build check
  (no C compiler, dcroxide ADR-0014)`, and `constant time, disassembly (wiped
  base58 codecs, ADR-0012)` — plus `Constant time` timing workflow run
  `48410344637` green on `3d46220`.

## 7. Owner sign-off checklist (completed 2026-12-09, Phase 13 OQ6 (a))

1. **Done:** Promoted `sntrup4591761`, `purse-mixsolver`, and `purse-mixclient`
   from `ported` to `pinned` in [PARITY.md](PARITY.md) and
   [README.md](../README.md) per Phase 11 OQ7 (a) and Phase 13 OQ6 (a).
2. **Done:** Marked Phase 11 (Milestone M6) formally **closed** in
   `PHASE11-EXIT.md`, `PARITY.md`, and `README.md`, citing 16/16 4-platform CI
   run `48410344731` at `3d46220`.

## 8. Carried to later phases

- **Phase 11 optional follow-up:** Execute `m6_live_testnet3_3min_epoch_mixing`
  against live public `testnet3` once the test seed is funded with ≥ `0.10`
  tDCR.
- **Phase 12 (gRPC & Decrediton):** `purse-walletrpc` and `purse-grpc`
  (including mixing gRPC RPCs `MixAccount`/`MixOutput`/mixed ticket purchase
  forwarding onto `purse-wallet`), Decrediton launcher integration, and
  ADR-0005 item 10 `dcrwallet` compatibility alias addendum.
- **Phase 13 (Hardening & 1.0):** extended multi-hour fuzz soaks on
  `sntrup4591761`, `mix_msg`, `purse-store`, and `p2p_peer`, `cmd/treasurykey`
  and `cmd/repaircfilters` in `crates/purse-tools`, and mainnet soak.
