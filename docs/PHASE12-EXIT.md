# Phase 12 exit record (gRPC 10.0.0 & Decrediton — Milestone M7)

The brief's Phase 12 exit (section 6, Phase 12, Milestone M7, governed by
[ADR-0004](adr/0004-grpc-transport.md) / D5,
[ADR-0005 item 10](adr/0005-name-data-directory-and-import-front-end.md),
[ADR-0008](adr/0008-concurrency-model.md),
[ADR-0014](adr/0014-performance.md),
[ADR-0015](adr/0015-notification-delivery.md), and
[PHASE12-QUESTIONS.md](PHASE12-QUESTIONS.md) OQ1–OQ8) requires:

1. Protobuf wire and service bindings (`purse-walletrpc`) generated from the
   verbatim pinned `rpc/api.proto` (`dcrwallet 54b85b33`), checked in so
   builds never require `protoc`, with wire-level Go differential verification
   (`tools/oracle/cmd/grpc`) and ASan libFuzzer coverage
   (`fuzz/fuzz_targets/grpc_proto.rs`).
2. Complete gRPC `10.0.0` server (`purse-grpc`) implementing all **11**
   `walletrpc` services and all **88** RPCs over confined `tokio` +
   `hyper`/`h2` + `tonic` (`ADR-0004`), `dcroxide-gotls` mTLS across all 4
   curves (Ed25519, P-256, P-384, P-521), thin `GrpcParityService` wire-parity
   layer, `ADR-0008` blocking bridge with drop-guard `Ctx`, `ADR-0015` bounded
   notification queues (`ResourceExhausted` on overflow), and Go
   `errorCode`/RAW error-translation parity.
3. Daemon assembly in `dcr-purse` (`--grpclisten`, `--nogrpc`, `--nolegacyrpc`,
   `grpclistener` + `issuedclientcertificate` pipe IPC, `GRPC` logger,
   dynamic `Loader` rebind, and ADR-0005 item 10 `dcrwallet` compatibility
   alias support).
4. Live 11-service Go `dcrwallet 54b85b33` simnet differential verification
   (`crates/dcr-purse/tests/m7_grpc_diff.rs`).
5. Milestone M7 Decrediton `release-v2.1.7` acceptance covering creation,
   restore, RPC/SPV sync, transactions, staking/VSP, StakeShuffle mixing,
   notification streams, `wallet.redb`-only storage (ADR-0005 / ADR-0013),
   `CloseWallet` → `OpenWallet` rebind, and clean shutdown.
6. ADR-0014 Phase 12 gRPC concurrency benchmarks (`grpc.*`, `p50`/`p99`/
   `per_req` at 1 and 8 concurrent clients; non-secret paths `≤ 1.00×` Go,
   secret paths `≤ 1.15×` Go) against verbatim pinned Go
   `internal/rpc/rpcserver`, with 4-platform CI green.

*Status: **closed** (2026-12-09, decided, project owner, Phase 13 OQ6 (a)): all
implementation slices (`P0–P5`), automated headless `@grpc/grpc-js@1.13.6`
Decrediton `release-v2.1.7` M7 acceptance (`P6`), the dedicated quiet `machine
d1` ADR-0014 Phase 12 `grpc.*` run of record achieving 36/36 metrics strictly
faster than Go (`0.006×`–`0.898×`, `P7`), desktop ASan libFuzzer soak on
`grpc_proto`, documentation (`P8`), and 16/16 4-platform GitHub Actions CI run
`48410344731` at `3d46220` (`Constant time` run `48410344637` green) are
complete. `purse-walletrpc` and `purse-grpc` are promoted to `pinned` in
[PARITY.md](PARITY.md) and [README.md](../README.md).*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`.
Acceptance `dcrd` / `dcrctl` / Decrediton release: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate keeps
`#![forbid(unsafe_code)]`, `missing_docs = "deny"`, and passes
`cargo deny check` cleanly (with the approved ADR-0004 `[[bans.skip]]` entry
for `base64:0.22` in `deny.toml`).

All eight Phase 12 open questions (OQ1–OQ8) were decided by the project owner
on 2026-12-09 as recommended `(a)` ([PHASE12-QUESTIONS.md](PHASE12-QUESTIONS.md)).

## 1. Protobuf bindings (`purse-walletrpc`), Go wire oracle, and fuzz soak

- **Code (`crates/purse-walletrpc`, slice P0):**
  - Vendors `rpc/api.proto` byte-for-byte from `dcrwallet 54b85b33` into
    `crates/purse-walletrpc/proto/api.proto`, with checked-in `prost`/`tonic`
    generated code (`src/walletrpc.rs`) so normal builds never invoke `protoc`.
  - Pins `BlockDetails` ascending wire field order `1..6` and all enum /
    message wire encodings against Go (`tools/oracle/cmd/grpc`).
- **Go oracle (`tools/oracle/cmd/grpc`):**
  - `crates/purse-walletrpc/tests/oracle_proto.rs` (**4/4** green under
    `PURSE_REQUIRE_ORACLE=1`): verifies byte-exact protobuf round-trips,
    `BlockDetails` wire field ordering, service/method paths, and Go
    `errorCode` / `translateError` parity across all 21 `purse-errors` kinds
    and RAW handlers.
  - `tools/oracle/cmd/grpc/copies_test.go::TestCopiesAreVerbatim` verifies that
    `tools/oracle/internal/rpcserver/{log.go, server.go}` match pinned
    `decred.org/dcrwallet/v5` byte-for-byte apart from the 3 internal package
    import rewrites.
- **ASan libFuzzer soak (`fuzz/fuzz_targets/grpc_proto.rs`):**
  - Covers protobuf wire decode/re-encode round-tripping across core
    `walletrpc` request and response types, wired into CI `fuzz smoke`.
  - Executed a 60-second desktop ASan libFuzzer soak on an x86_64 Linux
    desktop (nightly Rust + ASan): **`8,235,746` runs in `61 s`** (`cov: 3417`,
    `ft: 10033`, `corp: 2475`, `135,012 exec/s`, peak RSS `614 MiB`), **`0`
    crashes/timeouts**.

## 2. gRPC `10.0.0` server (`purse-grpc`, slices P1–P3)

- **Transport, TLS, caps, and parity layer (`ADR-0004`, `ADR-0008`):**
  - Confined `tokio` runtime strictly inside `GrpcServer`; all wallet work
    runs on blocking worker threads via `bridge::run_blocking` and
    `bridge::spawn_stream_blocking` with drop-guard `Ctx` cancellation (plus
    inlined lock-free pure-local read-only handlers for `Balance`,
    `ValidateAddress`, and passphrase-less `SignMessage`).
  - `GrpcTlsConfig` builds `dcroxide-gotls` `GoServerConfigs` +
    `tokio-rustls` + `dcroxide-tlscrypto` mTLS supporting all 4 curves
    (Ed25519, P-256, P-384, P-521), honoring `ADR-0004` limits (1,024 active
    connections, 128 handshake slots, 120 s handshake timeout, 4,096
    advertised streams, 64 concurrent handler calls/connection, adaptive
    HTTP/2 flow-control window, 4 MiB max inbound message size).
  - Thin `GrpcParityService` enforces grpc-go-compatible oversize
    `ResourceExhausted` text, unknown service/method `Unimplemented` text,
    unsupported `grpc-encoding` `Unimplemented`, `grpc-timeout` deadline
    enforcement, and `application/grpc` content-type echo; `h2` transport
    deltas are documented in [PARITY.md](PARITY.md).
- **All 11 services / 88 RPCs (`specs 19 & 20`):**
  - `VersionService` (`10.0.0`), `SeedService`, `AgendaService`,
    `MessageVerificationService`, `DecodeMessageService`,
    `WalletLoaderService` (`WalletExists`, `CreateWallet`,
    `CreateWatchingOnlyWallet`, `OpenWallet`, `CloseWallet`, `RescanPoint`,
    `RpcSync`, `SpvSync`), `VotingService`, `TicketBuyerService`,
    `AccountMixerService`, `NetworkService`, and `WalletService` (all 65
    RPCs including all 3 notification streams over `ADR-0015` bounded queues
    returning `ResourceExhausted` on overflow, `ConfirmationNotifications`
    empty tip batch `QK-0529` and client half-close → `Unknown`/`EOF`).
  - Owner-approved dispositions enforced and tested: OQ3 `Q1` (`CreateWallet`
    birthday flags fixed), OQ3 `Q3`/`Q4` (`CloseWallet` revokes readiness and
    `OpenWallet` cleanly rebinds all 5 wallet-dependent services), OQ4
    configured `DialFn` (`--proxy`/`--torisolation`) + `--spvdisablerelaytx`
    applied to gRPC `RpcSync`/`SpvSync` + atomic sync exclusion guard, OQ6
    deterministic sorting of map-ordered outputs (`ADR-0012` Rule 3(a)), and
    secret zeroization with zero seed/passphrase logging (`QK-0729`).
- **Crate test suites (`crates/purse-grpc/tests/`):**
  - `transport_and_errors.rs` (**3/3**), `spec20_services.rs` (**5/5**),
    `spec19_wallet_service.rs` (**2/2**), plus unit tests — all green under
    `PURSE_REQUIRE_ORACLE=1`.

## 3. Daemon assembly & pipe IPC (`dcr-purse`, slice P4)

- Wired live `purse-grpc` listeners in `crates/dcr-purse/src/{rpcsetup.rs,run.rs}`,
  supporting `--grpclisten`, `--nogrpc`, `--nolegacyrpc` (gRPC-only
  Decrediton mode), `GRPC` logger subsystem, `grpclistener` +
  `issuedclientcertificate` v1 pipe IPC framing, dynamic `Loader` rebind on
  `CreateWallet`/`OpenWallet`/`CloseWallet`, and clean reverse-order teardown
  on `--piperx` EOF or signal.
- `crates/dcr-purse/tests/daemon_e2e.rs` (**8/8** green, including
  `pipe_ipc_grpc_only_decrediton_flow_and_shutdown`).

## 4. Live 11-service Go `dcrwallet 54b85b33` differential (slice P5)

- `crates/dcr-purse/tests/m7_grpc_diff.rs` (env-gated `#[ignore]` live simnet
  suite against `dcrd release-v2.1.7` and unmodified Go `dcrwallet 54b85b33`):
  - **PASSED** side-by-side across all 11 `walletrpc` services on an
    identical same-seed simnet wallet: `VersionService`, `SeedService`,
    `AgendaService`, `MessageVerificationService`, `DecodeMessageService`,
    `WalletLoaderService` (`WalletExists`, `CreateWallet`, `OpenWallet`,
    `CloseWallet`, `RescanPoint`, `RpcSync`, `SpvSync`), `WalletService`
    (queries across coinbase, regular, ticket, and vote transactions;
    accounts/addresses/keys/imports; authoring, signing, publishing, sweeps,
    ticket purchase, and committed-ticket queries; all 3 notification streams
    `TransactionNotifications`, `AccountNotifications`, and bidirectional
    `ConfirmationNotifications`), `NetworkService.GetRawBlock`,
    `VotingService`, `TicketBuyerService`, `AccountMixerService`, and the
    full 4-curve mTLS matrix (Ed25519, P-256, P-384, P-521).

## 5. Milestone M7 Decrediton `release-v2.1.7` acceptance (slice P6)

- Executed automated headless Decrediton `release-v2.1.7` acceptance using
  the exact Decrediton Node.js gRPC client stack (`@grpc/grpc-js@1.13.6` +
  `@grpc/proto-loader@0.7.15` over vendored `api.proto`) against live
  `dcrd release-v2.1.7` and a `dcrwallet`-symlinked `dcr-purse` binary
  (ADR-0005 item 10):
  - **PASSED** with Decrediton's exact launch flags (`tlscurve=P-256`,
    `noinitialload=1`, `onetimetlskey=1`, `grpclisten=127.0.0.1:0`,
    `nolegacyrpc=1`, `--issueclientcert`, `--rpclistenerevents`, real Unix
    fd 4 `--pipetx=4`): verified `issuedclientcertificate` + `grpclistener`
    pipe framing, `VersionService` `10.0.0`, `WalletExists` → `CreateWallet`
    → `RpcSync` → funded transactions, `TransactionNotifications`,
    `AccountNotifications`, `ConfirmationNotifications`, staking/ticket
    purchase, `wallet.redb`-only storage (zero `wallet.db` created per
    ADR-0005 / ADR-0013), `CloseWallet` → `FailedPrecondition` gate →
    `OpenWallet` rebind, and clean `SIGTERM` exit `0`.
  - Optional interactive desktop GUI check with unmodified Decrediton
    `release-v2.1.7` (`--custombinpath`) is left to owner preference.

## 6. ADR-0014 Phase 12 gRPC concurrency benchmark (slice P7)

- **Harness & verbatim Go baseline:**
  - `tools/oracle/cmd/bench/grpc.go` runs unmodified verbatim pinned Go
    `dcrwallet 54b85b33` `internal/rpc/rpcserver` (`TestCopiesAreVerbatim`
    checked) over HTTP/2 + mTLS against the same deterministic seeded simnet
    wallet (100 funded blocks, 300 regular transactions, 5 accounts) as
    `crates/purse-bench/src/grpc.rs`, cross-checking **6** SHA-256 / count
    `CHECK`s (`balance_sha256`, `accounts_sha256`, `validateaddress_sha256`,
    `signmessage_sha256`, `gettransactions_count`, `gettransactions_sha256`)
    equal across every run of both sides.
  - All 128 workspace benchmark workloads (63 `CHECK`s) pass
    `crates/purse-bench/tests/smoke.rs` (`5/5`).
- **Profile-driven optimizations landed (zero behavioral change, constant-time
  secret operations preserved):**
  - `crates/purse-hdkeychain/src/lib.rs`: `ExtendedKey::child_priv_key_bytes`
    and `ExtendedKey::grandchild_priv_key_bytes` (constant-time derivation
    skipping unused intermediate `public_point()` EC multiplications).
  - `crates/purse-udb/src/addrmgr/{mod.rs, addresses.rs}`: read-lock fast
    path (`Manager::read()` + `AccountInfo.branch_pubs` + lock-free key
    derivation) in `address` and `private_key`, plus `Manager::addr_meta()`
    avoiding discarded public-key derivations.
  - `crates/purse-wallet/src/queries.rs`: `lookup_output_chain` switched to
    `Manager::addr_meta()`.
  - `crates/purse-grpc/src/{bridge.rs, services_wallet_read.rs,
    services_wallet_write.rs}`: warm blocking-pool streaming via
    `spawn_stream_blocking`, single-read `ValidateAddress`, and inlined fast
    pure-local read-only handlers (`Balance`, `ValidateAddress`, and
    passphrase-less `SignMessage`).
- **Dedicated quiet `machine d1` run of record (commit `091fbf5`, 2026-12-09
  `07:22:46–07:24:48 UTC`):** `--runs 5 --reps 5 --cpus 8-15 --only grpc.`,
  `rustc 1.100.0`, `go1.27.4`, 6/6 `CHECK`s equal across all 10 processes; full
  tables, process ranges, load averages, `top` snapshots, and binary SHA-256s
  recorded in [bench-ledger.md](bench-ledger.md) and
  [ADR-0014](adr/0014-performance.md). **36/36 timed metrics strictly faster
  than Go (`0.006×`–`0.898×`)**, peak anonymous RSS `15,980 KiB` vs Go
  `35,800 KiB` (**`0.446×`**), `VmHWM` `29,892 KiB` vs Go `56,488 KiB`
  (**`0.529×`**):

| Workload (1 / 8 clients) | `p50` Rust / Go | `p99` Rust / Go | `per_req` Rust / Go |
|---|---|---|---|
| `grpc.c1.balance` | `25.70 µs` / `246.84 µs` (**0.104×**) | `46.33 µs` / `546.61 µs` (**0.085×**) | `27.23 µs` / `278.64 µs` (**0.098×**) |
| `grpc.c8.balance` | `60.73 µs` / `797.81 µs` (**0.076×**) | `139.86 µs` / `1.49 ms` (**0.094×**) | `8.75 µs` / `104.08 µs` (**0.084×**) |
| `grpc.c1.accounts` | `104.85 µs` / `312.51 µs` (**0.336×**) | `152.17 µs` / `641.66 µs` (**0.237×**) | `108.00 µs` / `354.50 µs` (**0.305×**) |
| `grpc.c8.accounts` | `613.12 µs` / `2.38 ms` (**0.258×**) | `721.74 µs` / `2.92 ms` (**0.247×**) | `77.43 µs` / `299.45 µs` (**0.259×**) |
| `grpc.c1.validateaddress` | `71.01 µs` / `100.84 µs` (**0.704×**) | `114.60 µs` / `190.03 µs` (**0.603×**) | `73.70 µs` / `105.88 µs` (**0.696×**) |
| `grpc.c8.validateaddress` | `111.73 µs` / `474.62 µs` (**0.235×**) | `349.78 µs` / `959.57 µs` (**0.365×**) | `16.24 µs` / `60.22 µs` (**0.270×**) |
| `grpc.c1.gettransactions` | `416.90 µs` / `10.40 ms` (**0.040×**) | `638.52 µs` / `11.65 ms` (**0.055×**) | `436.48 µs` / `10.44 ms` (**0.042×**) |
| `grpc.c8.gettransactions` | `652.97 µs` / `46.87 ms` (**0.014×**) | `1.30 ms` / `229.73 ms` (**0.006×**) | `91.67 µs` / `9.84 ms` (**0.009×**) |
| `grpc.c1.signmessage` (secret) | `52.36 µs` / `96.08 µs` (**0.545×**) | `81.71 µs` / `193.35 µs` (**0.423×**) | `55.42 µs` / `101.87 µs` (**0.544×**) |
| `grpc.c8.signmessage` (secret) | `89.57 µs` / `99.78 µs` (**0.898×**) | `205.07 µs` / `1.25 ms` (**0.164×**) | `12.83 µs` / `47.12 µs` (**0.272×**) |
| `grpc.c1.nextaddress` | `165.65 µs` / `319.32 µs` (**0.519×**) | `226.99 µs` / `571.11 µs` (**0.397×**) | `168.72 µs` / `338.70 µs` (**0.498×**) |
| `grpc.c8.nextaddress` | `987.62 µs` / `1.52 ms` (**0.650×**) | `1.10 ms` / `2.41 ms` (**0.457×**) | `124.99 µs` / `197.98 µs` (**0.631×**) |

## 7. Owner sign-off checklist (completed 2026-12-09, Phase 13 OQ6 (a))

Verified on **16/16 4-platform GitHub Actions CI run `48410344731` at `3d46220`**
(`ubuntu-latest`, `ubuntu-26.04-arm`, `macos-latest`, `windows-latest`,
`overflow checks off`, 20-target `fuzz smoke`, `FLINT`, `mixsolver speed gate`,
`cargo-deny`, `benchmark ratios`, `no-cc`, `constant time` disassembly,
`clippy`, `doc`, `tools/oracle`, `tools/pinmove`; plus `Constant time` timing
run `48410344637` green):

1. **Done:** Promoted `purse-walletrpc` and `purse-grpc` from `ported` to
   `pinned` in [PARITY.md](PARITY.md) and [README.md](../README.md).
2. **Done:** Marked Phase 12 (Milestone M7) formally **closed** in
   `PHASE12-EXIT.md`, `PARITY.md`, and `README.md`, citing 16/16 4-platform CI
   run `48410344731` at `3d46220`.

## 8. Carried to Phase 13 (Hardening & 1.0)

- Extended multi-hour ASan fuzz soaks across all fuzz targets (including
  `grpc_proto`, `mix_msg`, `sntrup_decapsulate`, `jsonrpc_parse`,
  `purse-store`, and `p2p_peer`).
- `cmd/treasurykey` and `cmd/repaircfilters` in `crates/purse-tools`.
- Mainnet soak, release packaging, migration guide (`ADR-0013` Open point 4),
  and 1.0 release checklist.
