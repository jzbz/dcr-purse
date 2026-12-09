# Phase 12 — Open Questions and Decisions (gRPC 10.0.0 & Decrediton — Milestone M7)

Every open question in [spec 19 §13](specs/19-grpc-wallet-service.md)
(unverified items 1–8 and decisions 1–11),
[spec 20 §13](specs/20-grpc-other-services.md) (unverified items 1–8 and
decisions D1–D10), [ADR-0004](adr/0004-grpc-transport.md) (D5 open points and
tonic gRPC-layer deltas), [ADR-0005 item 10](adr/0005-name-data-directory-and-import-front-end.md)
(`dcrwallet` compatibility alias for Decrediton),
[ADR-0015 Open point 2](adr/0015-notification-delivery.md) (notification
overflow status against Decrediton), and the Phases 5–11 gRPC carry-overs was
triaged on 2026-12-09 (including a direct source read of
`decred/decrediton@release-v2.1.7`) and **decided by the project owner on
2026-12-09**, each as recommended **(a)** ("yes please accept all and let's
go!").

## Prior ADRs and `decred/decrediton@release-v2.1.7` empirical findings

- **[ADR-0004](adr/0004-grpc-transport.md) (D5, accepted 2026-11-19):** Option
  **(A)** — `tonic` and `prost` over `hyper`'s HTTP/2 server (`h2`) on a
  `tokio` runtime confined strictly to `purse-grpc`'s listener (`ADR-0008`'s
  permitted seam); everything behind the listener stays on OS threads and the
  wallet's blocking API via a drop-guard `Ctx` bridge. `h2`'s invalid-input
  deltas, lack of PING-strike policy, one-phase GOAWAY, advertised
  `SETTINGS_MAX_CONCURRENT_STREAMS` (4,096), and adaptive window are accepted
  as `PARITY.md` entries; 120 s handshake timeout kept.
- **[ADR-0015](adr/0015-notification-delivery.md) (D11, accepted 2026-11-19):**
  Bounded byte-counted queues (8 MiB/client, 256 MiB global) in
  `purse-wallet`'s `NotificationServer` for `TransactionNotifications`,
  `AccountNotifications`, and `ConfirmationNotifications`; Go's back-pressure
  kept for `RpcSync` and `SpvSync`.
- **Direct read of `decred/decrediton@release-v2.1.7` (2026-12-09):**
  - Client stack (`package.json`, `app/middleware/grpc/client.js`):
    `@grpc/grpc-js` `1.13.6` + `google-protobuf` `3.21.2` over Node.js HTTP/2 +
    mTLS, default channel options (no custom keepalive pings).
  - Version check (`app/index.js`, `app/actions/VersionActions.js`): requires
    strict 3-part semver `version_string` compatible with
    `requiredVersion: "10.0.0"`.
  - Launch sequence (`app/main_dev/launch.js`, `app/config.js`): spawns
    `<custombinpath>/dcrwallet` (`.exe` on Windows) with
    `--configfile=<walletDir>/dcrwallet.conf` (`tlscurve=P-256`,
    `noinitialload=1`, `onetimetlskey=1`, `grpclisten=127.0.0.1:0`,
    `appdata=<walletDir>`, `testnet=0|1`, `nolegacyrpc=1`), `--gaplimit`,
    `--issueclientcert`, `--rpclistenerevents`, `--pipetx=4` (Unix) /
    `--piperx` + `--pipetx` (Windows), and optional `--proxy` /
    `--mixing --mixchange`. Reads wallet logs from stdout/stderr pipes rather
    than `dcrwallet.log`.
  - Notification error handling (`app/actions/NotificationActions.js`): on any
    error from `TransactionNotifications` or `AccountNotifications` (except
    `"Cancelled"`), logs `console.error(...)` and dispatches `*_END` (no
    status-code branching or auto-retry).
  - `wallet.db` checks (`app/main_dev/ipc.js`, `app/actions/DaemonActions.js`,
    `app/components/views/GetStartedPage/hooks.js`,
    `app/components/views/GetStartedPage/WalletSelection/Form/Form.jsx`):
    `OpenWallet` specifically matches substring `"missing database file"` to
    enter the creation wizard; the wallet-selector list checks
    `fs.existsSync("<walletDir>/<net>/wallet.db")` to set `wallet.finished`,
    showing a cosmetic `"Setup incomplete"` badge when absent even though
    clicking the wallet opens `wallet.redb` normally via `OpenWallet`.

## Decisions (OQ1–OQ8)

| # | Spec / Source | Question | Decision (project owner, 2026-12-09) |
|---|---|---|---|
| **OQ1** | ADR-0004; Spec 19 §13 D1–D2; Spec 20 §13 D3; ADR-0006 rule 5 | Crate layout, `api.proto` codegen, `BlockDetails` field order, and `deny.toml` | **(a)** Add `crates/purse-walletrpc` (vendoring `rpc/api.proto` byte-for-byte from `dcrwallet 54b85b33`, checked-in `prost`/`tonic` generated code so builds never require `protoc`, pinning `BlockDetails` ascending wire field order 1..6 against the Go oracle) and `crates/purse-grpc` (`tonic` + `prost` over `hyper`/`h2` + confined `tokio` listener, `dcroxide-gotls` `GoServerConfigs` + `tokio-rustls` + `dcroxide-tlscrypto` mTLS, ADR-0008 blocking bridge with drop-guard `Ctx`, ADR-0004 caps: 1,024 conns, 128 handshake slots, 4,096 advertised streams, 64 handler calls/conn, 120 s handshake timeout, adaptive window on, 4 MiB inbound limit). Add `[[bans.skip]]` for `base64:0.22` in `deny.toml` per ADR-0004 / ADR-0006 rule 5. |
| **OQ2** | ADR-0004 (19 tonic cases); ADR-0011 ET-003; Spec 19 Q3/Q4/Q7/Q22; Spec 20 Q15/Q18/Q26/D4 | `tonic` parity layer and Go error-code / text fidelity | **(a)** Add a thin tower/body parity layer around `tonic` for client-visible gRPC behaviors (4 MiB oversize → `ResourceExhausted` matching grpc-go text, unknown service/method → `Unimplemented` with exact grpc-go text, unsupported `grpc-encoding` → `Unimplemented`, `grpc-timeout` enforcement, `application/grpc` content-type echo) and record `h2`'s deltas in `PARITY.md` per ADR-0004. Reproduce Go's `errorCode` table (including empty `case` arms → `Unknown`), RAW handlers (`PurchaseTickets`, `GetAccountExtendedPubKey`, `ValidateAddress`, `SetTSpendPolicy`, `VerifyMessage` malformed sig), `":: "` rendering, `Spender` rendered messages (`Q7`), deterministic `AdditionalScript` error text (`Q22`), and `ADR-0011` best-effort stdlib leaves. |
| **OQ3** | Spec 19 Q1; Spec 20 D1/D5/Q1/Q3/Q4/Q6/Q7/Q9; ADR-0019 | Loader lifecycle quirks (`CreateWallet` birthday bug, `CloseWallet`→reopen, concurrent `OpenWallet`) | **(a)** Fix `Q1` (`CreateWallet` crossed birthday flags) so `set_birth_height` and `set_birth_time` are honored as intended (important for ADR-0019; Decrediton sets neither flag) and record in `PARITY.md`; fix `Q3`/`Q4` so gated services read `Loader`'s current wallet, `CloseWallet` revokes readiness (`FailedPrecondition: service walletrpc.<Name> is not ready`), and reload cleanly rebinds all 5 wallet-dependent services (record in `PARITY.md`); keep Phase 8 OQ6 (a) `mix_split_limit` on create (`Q7`) and mutex-serialized `OpenWallet` (`Q9`) emitting `"missing database file"` / `wallet already opened`. |
| **OQ4** | Spec 20 D2/D7/D10/Q5/Q13/Q37; Phase 10 OQ3 (a) | gRPC `RpcSync`/`SpvSync` proxy & SPV options, sync exclusion, and `RunTicketBuyer`/`RunAccountMixer` lock state | **(a)** Apply the daemon's configured `DialFn` (`--proxy`/`--torisolation`) and `--spvdisablerelaytx` to gRPC-started `RpcSync` and `SpvSync` (fixing Go's privacy-leaking proxy bypass, `PARITY.md`); hold an atomic sync-in-progress guard from precondition check through stream exit (`D10`, `PARITY.md`); reproduce `Q5` (`D2`: wallet stays unlocked after `RunTicketBuyer`/`RunAccountMixer` when unlocked via passphrase, matching Go and Decrediton UI expectations) while zeroing request secret buffers. |
| **OQ5** | ADR-0015 Open point 2; Spec 19 Q8 | Notification stream overflow status and `ConfirmationNotifications` half-close | **(a)** Close ADR-0015 Open point 2 by returning **`ResourceExhausted`** with a clear `dcr-purse` message on `NotificationServer` `RecvError::Overflow` (verified safe with Decrediton `release-v2.1.7` `NotificationActions.js`); keep Go's back-pressure on `RpcSync`/`SpvSync`; reproduce Spec 19 Q8 (`ConfirmationNotifications` empty batch on tip change `QK-0529`, client half-close → `Unknown`/`EOF`). |
| **OQ6** | Spec 19 Q10/Q20/D10/D11; Spec 20 Q2/Q10/D6/D8; `QK-0729` | Handler quirks (`Import*` `scan_from`, `DecodeRawTransaction`, deterministic order, API version, panics, secret hygiene) | **(a)** Reproduce `Q10` (inverted `scan_from`/`discover_from` checks) and `D8` (`DecodeRawTransaction` `commitment_amount = 0`, odd ticket outputs `STAKE_SUBMISSION`) per ADR-0012 Rule 1; sort map-ordered outputs deterministically (`GetCoinjoinOutputspByAcct`, `GetTrackedVSPTickets`, `GetVSPTicketsByFeeStatus`, `TSpendPolicies`, `TreasuryPolicies`, `ConfirmationNotifications` tip updates) per ADR-0012 Rule 3(a); report `VersionService.Version` as `10.0.0` (`major=10, minor=0, patch=0`); keep workspace `panic = "abort"`; zero all request secrets (`passphrase`, `private_passphrase`, `seed`, `password`) and never log seed words or passphrases (`QK-0729`). |
| **OQ7** | D12; ADR-0005 item 10; ADR-0013 | Decrediton release pin, `dcrwallet` compatibility alias, and Decrediton `wallet.db` `"Setup incomplete"` badge | **(a)** Pin Decrediton acceptance release to **`release-v2.1.7`** in `PARITY.md` (D12); add ADR-0005 item 10 addendum supporting installing/symlinking `dcr-purse` as `dcrwallet` (e.g. via `--custombinpath`) with zero `argv[0]`-dependent behavior since Decrediton passes `--configfile` and `--appdata` explicitly; uphold ADR-0005/ADR-0013 strictly (never create a dummy `wallet.db`), documenting the cosmetic `"Setup incomplete"` card badge on unmodified Decrediton `release-v2.1.7` (clicking still opens `wallet.redb` cleanly via `OpenWallet`). |
| **OQ8** | Brief §6 M7, §7; ADR-0014 Phase 12; Spec 20 D9 | Milestone M7 acceptance, Phase 12 benchmark, and API documentation | **(a)** Build full Go protobuf + 11-service / 88-RPC differential suite (`tools/oracle/cmd/grpc` + `grpcclient`, 18-shape query sweep, sync/notification streams, mTLS curve matrix, ADR-0004 I/O & raw HTTP/2 cases) and `fuzz/fuzz_targets/grpc_proto.rs`; run automated headless `@grpc/grpc-js` `1.13.6` Decrediton-protocol acceptance (M2–M6 via gRPC + pipe IPC) plus live GUI verification with unmodified Decrediton `release-v2.1.7`; measure ADR-0014 Phase 12 concurrency (`p50`/`p99` at 1 and 8 clients, secret paths `≤ 1.15×`, others `≤ 1.00×` Go) on quiet `machine d1` on owner go-ahead; keep `api.proto` vendored verbatim and record `10.0.0` deltas in `PARITY.md`/`QUIRKS.md` rather than forking upstream `api.md`. |

## Slice Ledger (P0–P8)

| Slice | Scope | Status |
|---|---|---|
| **P0** | Record OQ1–OQ8 (`PHASE12-QUESTIONS.md`, `PARITY.md` D12 Decrediton `release-v2.1.7`, ADR-0005 item 10 addendum, `deny.toml` check), build `crates/purse-walletrpc` (vendored `api.proto` + checked-in `prost`/`tonic` codegen), Go protobuf wire oracle (`tools/oracle/cmd/grpc`), and `fuzz/fuzz_targets/grpc_proto.rs` | done |
| **P1** | `crates/purse-grpc` transport & plumbing: confined `tokio` listener, `dcroxide-gotls` mTLS (`GoServerConfigs` + `tokio-rustls`), HTTP/2 + tonic parity layer, ADR-0004 caps, ADR-0008 blocking bridge with drop-guard `Ctx`, readiness gates, `GRPC` interceptors, and `errorCode`/`translateError` Go differential | done |
| **P2** | Spec 20 services (9 services): `VersionService`, `SeedService`, `AgendaService`, `MessageVerificationService`, `DecodeMessageService`, `WalletLoaderService` (`WalletExists`, `CreateWallet`, `CreateWatchingOnlyWallet`, `OpenWallet`, `CloseWallet`, `RescanPoint`, `RpcSync`, `SpvSync`), `VotingService`, `TicketBuyerService`, `AccountMixerService`, `NetworkService` | done |
| **P3** | Spec 19 `WalletService` (65 RPCs): queries, accounts/addresses/keys/imports, balance/tx/ticket/cfilter streams, authoring/signing/publishing/sweeps, VSP & mixing RPCs, and the 3 notification streams (`TransactionNotifications`, `AccountNotifications`, bidi `ConfirmationNotifications` over ADR-0015 queues) | done |
| **P4** | Daemon assembly in `crates/dcr-purse`: wire live gRPC listeners in `rpcsetup.rs`, `--nolegacyrpc` gRPC-only mode, `grpclistener` pipe IPC, `GRPC` logger, `Loader` rebind/shutdown hooks, and `daemon_e2e` gRPC + pipe IPC tests | done |
| **P5** | Full 11-service / 88-RPC Go oracle differential suite against live Go `dcrwallet 54b85b33` on simnet (including 18-shape wallet query sweep, sync stream parity, mTLS curve matrix, and ADR-0004 I/O + raw HTTP/2 tests) | done |
| **P6** | Milestone M7 Decrediton acceptance: automated `@grpc/grpc-js` `1.13.6` Decrediton launcher/flow suite (M2–M6 via gRPC + pipe IPC) + live Decrediton `release-v2.1.7` desktop verification | in progress (automated `@grpc/grpc-js@1.13.6` M7 suite passed; optional live GUI check pending owner preference) |
| **P7** | ADR-0014 Phase 12 gRPC concurrency benchmark (`purse-bench` + `tools/oracle/cmd/bench` at 1 and 8 clients, quiet `machine d1` run of record on owner go-ahead, tuning tonic/hyper if needed) | in progress (harness + Go verbatim `rpcserver` + lock-free optimizations complete; indicative 36/36 metrics strictly faster than Go; quiet `machine d1` run of record awaits owner go-ahead) |
| **P8** | Docs (`PARITY.md`, `QUIRKS.md`, `PHASE12-EXIT.md`, `README.md`), full 4-platform CI verification, and formal Phase 12 / Milestone M7 owner closure | in progress (docs & `PHASE12-EXIT.md` written; awaiting 4-platform CI green & formal owner closure) |
