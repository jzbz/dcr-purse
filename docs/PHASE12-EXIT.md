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

*Status: **verified locally — awaiting quiet `machine d1` run of record,
4-platform CI green, optional live Decrediton GUI check, and formal owner
closure** (2026-12-09): all implementation slices (`P0–P5`), automated
headless `@grpc/grpc-js@1.13.6` Decrediton `release-v2.1.7` M7 acceptance
(`P6`), gRPC concurrency benchmark harness + lock-free optimizations
achieving 36/36 indicative metrics strictly faster than Go (`0.006×`–`0.93×`,
`P7`), desktop ASan libFuzzer soak on `grpc_proto`, and documentation (`P8`)
are complete. `purse-walletrpc` and `purse-grpc` remain `ported` until formal
owner Phase 12 / Milestone M7 closure.*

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
- **Indicative release measurement** (`--runs 3 --reps 5 --cpus 8-15 --only
  grpc.`, x86_64 Linux desktop, `rustc 1.100.0`, `go1.27.4`, 6/6 `CHECK`s
  equal; **not** the quiet `machine d1` run of record): **36/36 metrics
  strictly faster than Go (`0.006×`–`0.93×`)**, peak anonymous RSS ~`15.9 MiB`
  vs Go ~`37.5 MiB` (`0.42×`), total run wall time `2.1 s` vs Go `22.4 s`:

| Workload (1 / 8 clients) | `p50` Rust / Go | `p99` Rust / Go | `per_req` Rust / Go |
|---|---|---|---|
| `grpc.c1.balance` | `25.84 µs` / `250.40 µs` (`0.10×`) | `55.53 µs` / `538.62 µs` (`0.10×`) | `28.47 µs` / `284.28 µs` (`0.10×`) |
| `grpc.c8.balance` | `62.10 µs` / `811.74 µs` (`0.08×`) | `141.15 µs` / `1.53 ms` (`0.09×`) | `8.91 µs` / `105.34 µs` (`0.08×`) |
| `grpc.c1.accounts` | `106.53 µs` / `319.07 µs` (`0.33×`) | `182.16 µs` / `649.48 µs` (`0.28×`) | `112.72 µs` / `360.23 µs` (`0.31×`) |
| `grpc.c8.accounts` | `634.29 µs` / `2.42 ms` (`0.26×`) | `801.85 µs` / `3.05 ms` (`0.26×`) | `80.01 µs` / `303.77 µs` (`0.26×`) |
| `grpc.c1.validateaddress` | `72.06 µs` / `103.30 µs` (`0.70×`) | `127.30 µs` / `207.42 µs` (`0.61×`) | `77.09 µs` / `109.69 µs` (`0.70×`) |
| `grpc.c8.validateaddress` | `112.65 µs` / `487.84 µs` (`0.23×`) | `382.49 µs` / `1.05 ms` (`0.36×`) | `16.42 µs` / `62.09 µs` (`0.26×`) |
| `grpc.c1.gettransactions` | `421.30 µs` / `10.57 ms` (`0.04×`) | `640.99 µs` / `11.86 ms` (`0.05×`) | `443.07 µs` / `10.61 ms` (`0.04×`) |
| `grpc.c8.gettransactions` | `677.97 µs` / `44.96 ms` (`0.02×`) | `1.36 ms` / `230.69 ms` (`0.01×`) | `96.48 µs` / `9.93 ms` (`0.01×`) |
| `grpc.c1.signmessage` (secret) | `52.69 µs` / `96.11 µs` (`0.55×`) | `76.54 µs` / `198.52 µs` (`0.39×`) | `55.91 µs` / `101.75 µs` (`0.55×`) |
| `grpc.c8.signmessage` (secret) | `94.41 µs` / `102.01 µs` (`0.93×`) | `248.72 µs` / `1.38 ms` (`0.18×`) | `13.66 µs` / `47.18 µs` (`0.29×`) |
| `grpc.c1.nextaddress` | `170.33 µs` / `324.27 µs` (`0.53×`) | `252.56 µs` / `550.79 µs` (`0.46×`) | `174.77 µs` / `339.89 µs` (`0.51×`) |
| `grpc.c8.nextaddress` | `999.78 µs` / `1.53 ms` (`0.65×`) | `1.16 ms` / `2.50 ms` (`0.46×`) | `126.82 µs` / `203.34 µs` (`0.62×`) |

- The dedicated quiet `machine d1` run of record (`--runs 5 --reps 5 --cpus
  8-15 --only grpc.`) and its [bench-ledger.md](bench-ledger.md) /
  [ADR-0014](adr/0014-performance.md) addendum await owner go-ahead that the
  machine is quiet.

## 7. Owner sign-off checklist (for formal Phase 12 / Milestone M7 closure)

On explicit owner approval (after the quiet `machine d1` run of record,
optional live Decrediton GUI check, and passing 15/15 4-platform CI run):

1. Record the quiet `machine d1` `grpc.*` run of record in
   [bench-ledger.md](bench-ledger.md) and [ADR-0014](adr/0014-performance.md).
2. Promote `purse-walletrpc` and `purse-grpc` from `ported` to `pinned` in
   [PARITY.md](PARITY.md) and [README.md](../README.md).
3. Mark Phase 12 (Milestone M7) formally **closed** in `PHASE12-EXIT.md`,
   `PARITY.md`, and `README.md`, citing the passing 15/15 4-platform CI run ID
   and commit hash.

## 8. Carried to Phase 13 (Hardening & 1.0)

- Extended multi-hour ASan fuzz soaks across all fuzz targets (including
  `grpc_proto`, `mix_msg`, `sntrup_decapsulate`, `jsonrpc_parse`,
  `purse-store`, and `p2p_peer`).
- `cmd/treasurykey` and `cmd/repaircfilters` in `crates/purse-tools`.
- Mainnet soak, release packaging, migration guide (`ADR-0013` Open point 4),
  and 1.0 release checklist.
