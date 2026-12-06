# Phase 6 questions for the owner

The brief starts a phase once its specs' open questions are triaged (§6):
each answered, deferred to a named phase, or put to the owner. For Phase 6
(RPC-mode sync — spec 15: `purse-wsrpc`, `purse-dcrd-client`,
`purse-rpcsync`, milestone M2) the triage of all 18 items in
[spec 15 §13](specs/15-dcrd-rpc-sync.md) is recorded as dated notes of
2026-12-06 there. This file lays out the nine questions that triage puts to
the project owner, **OQ1 to OQ9**, each with a short summary, verified
source evidence at dcrwallet `54b85b33` and dcroxide `1587ca1`, options,
and a recommendation, followed by the Phase 6 slice plan.

**Status.** All nine questions (OQ1 to OQ9) are **decided (project owner,
2026-12-06)**, each as recommended below ("accept all recommendations").
The owner also noted that no synced testnet3 node is currently running, so
one will be synced locally when reaching slice P6. None of the nine remains
pending owner.

## Summary

| Question | In short | Status | Recommendation |
|---|---|---|---|
| OQ1 | Crate layout (`purse-wsrpc`, `purse-dcrd-client`, `purse-rpcsync`) and pure-Rust websocket client without bumping dcroxide pin (spec 15 §13.13) | decided (project owner, 2026-12-06): (a) | (a) three separate crates matching brief §6 and `PARITY.md`; self-contained RFC 6455 client in `purse-wsrpc` over `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` + `crossbeam-channel` with pluggable `Dial` |
| OQ2 | Websocket handshake: `permessage-deflate` offer and `User-Agent` header (spec 15 §13.1, §13.2) | decided (project owner, 2026-12-06): (a) | (a) omit `permessage-deflate` (no `flate2` dep; dcrd/dcroxide never accept it) and send `User-Agent: dcr-purse/0.1.0` (consistent with ADR-0005) |
| OQ3 | `winningtickets` winner order (Q7) and lenient vs safe decoding (Q8/Q9/Q10/Q46; spec 15 §13.3, §13.4) | decided (project owner, 2026-12-06): (a) | (a) sort `winningtickets` keys numerically (lexicographic fallback, matching dcrd's `"0","1",...` indices); keep `json_test.go` codec parity while returning `Kind::Encoding` errors instead of panicking on Q9/Q46 null/missing replies |
| OQ4 | `dcrd.RPC.StakeDifficulty` JSON key typo (`nextstakedifficulty` vs `next`, Q1; spec 15 §13.5) | decided (project owner, 2026-12-06): (a) | (a) reproduce Go's `(0, nil)` on the dead pre-DCP0001 path (ADR-0012 Rule 1) — or (b) decode `"next"` and pin Go's zero return in an oracle test |
| OQ5 | Client certificate without CA file (Q11; spec 15 §13.6) | decided (project owner, 2026-12-06): (a) | (a) install `ClientCert`/`ClientKey` whenever non-empty (rather than silently dropping mTLS auth when `CA` is empty) |
| OQ6 | Shutdown hang on `notifymixmessages` failure (Q16), waiting for in-flight handler (Q17), and queued notifications on failure (Q35; spec 15 §13.7, §13.14) | decided (project owner, 2026-12-06): (a) | (a) close websocket unconditionally on `Run` exit (fixing Q16 hang), drop still-queued notifications deterministically on client failure (Q35), and wait for any active handler to finish before `Run` returns (Q17) |
| OQ7 | `wss://` with empty `CA` / system trust store fallback (Q44; spec 15 §13.16) | decided (project owner, 2026-12-06): (a) | (a) require an explicit `CA` PEM for `wss://` in Phase 6 (`Kind::Invalid` if empty) and defer optional platform root-store loading to Phase 12 (`gRPC RpcSync`) if needed |
| OQ8 | Milestone M2 live-node acceptance (`dcrd release-v2.1.7`, `dcroxide 1587ca1`, Go `dcrwallet 54b85b33`) on simnet and testnet3 | decided (project owner, 2026-12-06): (a); sync testnet3 node locally at P6 | (a) automated mock-dcrd websocket tests in 4-platform CI + live simnet harness spawning `dcrd release-v2.1.7` and `dcroxide 1587ca1` locally (artifacts dir) + testnet3 account-by-account comparison against a local/owner testnet3 node (and confirm whether a synced testnet3 node is already available) |
| OQ9 | Voting and mixing hooks on `purse-rpcsync::Syncer` before Phases 9 and 11 | decided (project owner, 2026-12-06): (a) | (a) optional `VotingHook` / `MixingHook` traits on `Syncer` (plus lightweight `TSpendCache` on `Wallet`) so Phase 6 builds and tests all 5 notification paths without premature Phase 9/11 code in `purse-wallet` |

---

## OQ1. Crate layout and websocket/TLS implementation (spec 15 §13.13)

*In short:* Brief §6 and [PARITY.md](PARITY.md) list `purse-wsrpc`,
`purse-dcrd-client`, and `purse-rpcsync`, whereas spec 15 §12.1 suggested
placing `rpc_sync` inside `purse-chain` and asked whether to extract
`dcroxide-node/src/{wsframe.rs,socks.rs}` or write a client in `purse-wsrpc`.

Evidence:
- `purse-wallet` already depends on `purse-chain` (Phase 5 OQ1 (a)); placing
  `Syncer` (which calls `Wallet`) inside `purse-chain` would create a
  circular crate dependency.
- At dcroxide pin `1587ca1`, `dcroxide-tlscrypto` and `dcroxide-gotls` are
  already library crates (pure Rust `rustls` with Go's PEM/key parsing and
  zero `ring`/`aws-lc`/`cc` dependencies), while `wsframe.rs` (server-only)
  and `socks.rs` live inside the `dcroxide-node` binary crate.
- ADR-0008 mandates OS threads + `crossbeam-channel` (no async runtime
  outside tonic's gRPC listener).

Options:
- **(a)** Create three crates matching brief §6 and `PARITY.md`:
  `crates/purse-wsrpc`, `crates/purse-dcrd-client`, and
  `crates/purse-rpcsync`. Implement a focused, pure-Rust RFC 6455 client
  directly in `purse-wsrpc` over `std::net::TcpStream` + `rustls` +
  `dcroxide-tlscrypto` + `dcroxide-gotls` + `crossbeam-channel` (zero
  dcroxide pin bump, zero C dependencies) with a pluggable `Dial` callback
  (SOCKS5 dialer comes in Phase 8/10).
- **(b)** Bump the dcroxide pin first to extract `wsframe` and `socks` into
  new dcroxide library crates.

Recommendation: **(a)**. Clean acyclic workspace layout, zero pin churn,
and full control over client-side masking, 4096-byte fragmentation, ping
priority, and `wsrpc` framing parity.

## OQ2. Websocket opening handshake: `permessage-deflate` and `User-Agent` (spec 15 §13.1, §13.2)

*In short:* Go's `wsrpc` sends `User-Agent: Go-http-client/1.1` and offers
`Sec-WebSocket-Extensions: permessage-deflate; server_no_context_takeover;
client_no_context_takeover`, which neither `dcrd` nor `dcroxide` accepts.

Options:
- **(a)** Do not send `Sec-WebSocket-Extensions: permessage-deflate` (avoiding
  a `flate2` dependency and avoiding breakage behind a reverse proxy that
  accepts compression) and send `User-Agent: dcr-purse/0.1.0` (consistent
  with ADR-0005's identity policy).
- **(b)** Offer `permessage-deflate` (adding pure-Rust deflate support) and
  keep `User-Agent: Go-http-client/1.1` for byte-identical upgrade headers.

Recommendation: **(a)**. Nothing in `dcrd` or `dcroxide` checks `User-Agent`
or negotiates `permessage-deflate`, and ADR-0005 already identifies
`dcr-purse` on the wire.

## OQ3. `winningtickets` winner order (Q7) and decoding safety/leniency (Q8/Q9/Q10/Q46; spec 15 §13.3, §13.4)

*In short:* Go iterates the `winningtickets` JSON object map in randomized
order (Q7), accepts lenient `null`/short arrays in `unmarshalArray` (Q8) and
trailing bytes in streaming hex decoders (Q10), and panics on nil
dereferences for several malformed replies (Q9, Q46).

Options:
- **(a)** Sort `winningtickets` map keys numerically (with lexicographic
  fallback for non-numeric keys), reproducing dcrd's `"0", "1", ...` index
  order deterministically (ADR-0012 Rule 3(a)); preserve `json_test.go`
  wire-codec parity (uppercase hex, `null` → empty for array codecs,
  trailing bytes ignored via `from_bytes` consumed length); return
  `Kind::Encoding` errors instead of panicking on all Q9/Q46 nil/missing
  replies (`getcfilterv2` missing `data`, `winningtickets` null/missing
  block or ticket hash, `getblockchaininfo`/`getmixmessage` `null`,
  `getheaders` `{"headers":null}`).
- **(b)** Also reject trailing bytes and non-canonical hex/array shapes in
  every decoder (stricter than `json_test.go`).

Recommendation: **(a)**. Keeps every upstream `json_test.go` vector and
dcrd/dcroxide compatibility intact while eliminating Go's panics and
non-deterministic map order.

## OQ4. `dcrd.RPC.StakeDifficulty` JSON key typo (Q1; spec 15 §13.5)

*In short:* dcrwallet's `rpc/client/dcrd/calls.go:478-489` decodes JSON key
`nextstakedifficulty`, whereas dcrd returns `{"current": ..., "next": ...}`.
Go therefore silently returns `(0, nil)`. The method is only called when
DCP0001 is inactive (pre-height 149,248 on mainnet; unreachable on modern
mainnet/testnet3/simnet).

Options:
- **(a)** Reproduce Go's `(0, nil)` on this dead path (ADR-0012 Rule 1,
  exact oracle parity with `dcrd.RPC.StakeDifficulty`).
- **(b)** Decode `"next"` (fixing the typo so `StakeDifficulty` returns the
  actual next stake difficulty if called, pinning Go's zero return in an
  oracle test and recording a `PARITY.md` row).

Recommendation: **(a)** under ADR-0012 Rule 1 (no funds lost, unreachable on
live chains, exact Go parity); happy to take **(b)** if preferred.

## OQ5. Client certificate without CA file (Q11; spec 15 §13.6)

*In short:* In `chain/sync.go:555-578`, Go only parses `ClientCert`/`ClientKey`
inside `if len(opts.CA) != 0`. If `ClientCert` is supplied with an empty
`CA`, Go silently drops client-certificate authentication.

Options:
- **(a)** Parse and configure `ClientCert`/`ClientKey` whenever non-empty
  (independent of `CA`), returning an error if `ClientCert` is set without
  valid TLS/CA configuration rather than silently dropping mTLS auth.
- **(b)** Reproduce Go's silent skip.

Recommendation: **(a)**. Silently downgrading mTLS authentication is a
defect with no compatibility value.

## OQ6. Shutdown hang (Q16), handler drain (Q17), and queued notifications on failure (Q35; spec 15 §13.7, §13.14)

*In short:* Three related shutdown quirks in Go's `chain/sync.go` and
`wsrpc`:
- **Q16:** if `notifymixmessages` returns a JSON-RPC error on a healthy
  socket, `Run`'s deferred wait on `notifier.done` can hang indefinitely.
- **Q17:** `notifier.done` closes on client error before an active
  notification handler returns.
- **Q35:** after client failure, Go's two-way `select` randomly drops or
  delivers already-queued notifications.

Options:
- **(a)** On `Run` exit, close the websocket unconditionally before waiting
  (fixing Q16), deterministically drop still-queued notifications once the
  client fails (Q35), and join the notification worker thread so any
  in-flight handler finishes cleanly before `Run` returns (Q17).
- **(b)** Reproduce Go's non-waiting shutdown (still fixing Q16's deadlock).

Recommendation: **(a)**. Deterministic, race-free shutdown with no change
to observable sync behaviour on healthy connections.

## OQ7. `wss://` with empty `CA` / system trust store fallback (Q44; spec 15 §13.16)

*In short:* When `Insecure == false` (`wss://`) and `CA` is empty, Go falls
back to the OS root certificate store (reachable on gRPC `RpcSync` for
non-loopback addresses without a certificate, or daemon mode when `dcrd.cert`
is unreadable).

Options:
- **(a)** Require an explicit `CA` PEM for `wss://` in Phase 6 (returning a
  clear `Kind::Invalid` error if empty) and defer optional OS root-store
  loading to Phase 12 (`gRPC RpcSync`) if needed — avoiding platform-specific
  root-store crates (`rustls-native-certs` / `security-framework` /
  `schannel`) in `Cargo.lock` / `deny.toml` during Phase 6.
- **(b)** Add `rustls-native-certs` now so `wss://` with empty `CA` uses
  system roots immediately.

Recommendation: **(a)**. Every local/dcrd/dcroxide setup uses `dcrd`'s
self-signed `rpc.cert` / `dcrd.cert` (not a public WebPKI CA), and keeping
`Cargo.lock` lean avoids unnecessary platform crate dependencies until
Phase 12 decides if gRPC needs it.

## OQ8. Milestone M2 live-node acceptance (`dcrd release-v2.1.7`, `dcroxide 1587ca1`, Go `dcrwallet 54b85b33`)

*In short:* Brief §6 Phase 6 Exit (Milestone M2) requires:
1. Restoring a Go-created simnet wallet from seed, syncing through **both**
   `dcrd` (`release-v2.1.7`, D12) and `dcroxide` (`1587ca1`), tracking sends
   and receives, surviving `dcrd` restarts and reorgs, and matching Go
   `dcrwallet` (`54b85b33`) on balances and history (and the originating Go
   wallet).
2. Doing the same on **testnet3**, compared account by account with Go.
3. ADR-0014 §4 Phase 6 row: `RPC-mode sync and rescan` no slower than Go.

Options:
- **(a)** Build comprehensive deterministic tests in 4-platform CI (Go oracle
  request/response/notification codec differentials + in-process mock `dcrd`
  websocket server covering TLS, auth, headers/cfilters, ADR-0019 FB1,
  reorgs, disconnects/reconnects, and notifications), **plus** a dedicated
  M2 live-node acceptance harness (`#[ignore]` env-gated tests) run locally
  against real `dcrd release-v2.1.7`, `dcroxide 1587ca1`, and Go `dcrwallet
  54b85b33` binaries (built into the artifacts directory) on simnet, and
  against a synced testnet3 node (plus an ADR-0014 `rpcsync.*` benchmark run
  of record on quiet `machine d1`).
- **(b)** Also build and run live `dcrd`/`dcroxide` simnet processes inside
  GitHub Actions CI on every push (significantly slower CI, needs Go `dcrd`
  source fetch in CI).

Recommendation: **(a)** (matching Phase 4's `mempool_verdicts_*_reproduce`
pattern: fast deterministic 4-platform CI + reproducible local live-node M2
acceptance on both `dcrd release-v2.1.7` and `dcroxide 1587ca1` + testnet3
comparison). Also please let me know if you already have a synced testnet3
`dcrd` or `dcroxide` node available for the testnet3 M2 comparison, or if we
should sync one locally when we reach slice P6.

## OQ9. Voting and mixing hooks in `purse-rpcsync` before Phases 9 and 11

*In short:* Spec 15 §5.2 calls `wallet.VotingEnabled` / `VoteOnOwnedTickets`
(Phase 9), `wallet.MixingEnabled` / `wallet.Run` / `AcceptMixMessageBySource`
(Phase 11), `wallet.ManualTickets` (Phase 9), and `wallet.AddTSpend`.

Options:
- **(a)** Add a lightweight in-memory `TSpend` cache to `purse-wallet` (used
  by `tspend` / `GetMempoolTSpends`), and expose optional `VotingHook` and
  `MixingHook` traits on `purse-rpcsync::Syncer` (defaulting to disabled).
  Phase 6 tests all 5 notification paths (`winningtickets`, `blockconnected`,
  `relevanttxaccepted`, `tspend`, `mixmessage`) including `MissingOwnPR`
  fetch via fake hooks, and Phases 9 and 11 plug in real `Wallet` voting and
  mixing without changing `purse-rpcsync`'s architecture.
- **(b)** Stub no-op voting/mixing methods directly on `Wallet` now.

Recommendation: **(a)**. Keeps `purse-wallet` free of half-implemented
Phase 9/11 stubs while giving `purse-rpcsync` 100% testable coverage of
every spec 15 notification and lifecycle step.

---

## Phase 6 slice plan

| Slice | Scope |
|---|---|
| **P0** | Open-question triage of spec 15 §13 (dated notes + this document, OQ1–OQ9). |
| **P1** | `crates/purse-wsrpc`: pure-Rust RFC 6455 websocket client (framing, 4096-byte fragmentation, masking, ping/pong/close control priority, Basic auth, pluggable `Dial`, TLS via `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls`), JSON-RPC 2.0 multiplexing (`id >= 1`, cancellation, final-error semantics, ordered notification worker, optional pong deadline), unit & mock-server tests + Go `wsrpc` framing oracle differential. |
| **P2** | `crates/purse-dcrd-client`: `Caller` trait, all 25 typed `dcrd` RPC wrappers, custom JSON/hex codecs (`unhex`, `cfilterV2`, `hash`, `hashes`, `hashesContiguous`, `headers`, `transactions`, `messageArray`), all 5 notification decoders (`WinningTickets`, `BlockConnected`, `RelevantTxAccepted`, `TSpend`, `MixMessage`), upstream `json_test.go` ported verbatim, plus live Go oracle differential (`tools/oracle/cmd/dcrdclient`) comparing request frames, decoded results, notifications, and error ops/kinds. |
| **P3** | `crates/purse-rpcsync`: `Syncer`, `RpcOptions`, `Callbacks`, `semverCompatible` (upstream `semver_test.go`), `normalizeAddress`, `waitRPCSync`, `getHeaders` (pipelined `getcfilterv2` + ADR-0019 FB1 below-birthday filter skip + FB11/FB13 support + `CFilterV2HeaderCommitment` + `ValidateHeaderChainDifficulties` + `ChainSwitch`), `getMissingHeaders`, notification dispatch (`blockconnected` `connectingBlocks` rule, `relevanttxaccepted`, `tspend`, `winningtickets`, `mixmessage`), `NetworkBackend` + `DeploymentsQuerier` + `UsedAddressesQuerier` + `PreciseStakeQuerier`, `WrapContext`, `rpc_sync_loop` helper, and lightweight `TSpend` cache in `purse-wallet`. |
| **P4** | In-process mock `dcrd` websocket server integration suite (CI-safe on all 4 platforms): full sync from genesis, post-genesis birthday (ADR-0019 FB1), reorg via competing fork, unknown-parent `getMissingHeaders` (< 2000 and 2000 fallback), unmined `relevanttxaccepted`, disconnect/reconnect recovery, `Callbacks` ordering, `WrapContext` cancellation, and `VotingHook`/`MixingHook` dispatch. |
| **P5** | Milestone M2 simnet live-node acceptance harness: restores Go-created simnet wallet from seed, syncs through real `dcrd release-v2.1.7` **and** real `dcroxide 1587ca1`, tracks sends/receives, survives `dcrd` restarts and reorgs (`invalidateblock` / competing chain), and verifies equal balances, history, and logical exports against Go `dcrwallet 54b85b33` (and the originating Go wallet). |
| **P6** | Milestone M2 testnet3 comparison (account-by-account against Go `dcrwallet`) + ADR-0014 Phase 6 benchmark (`RPC-mode sync and rescan` no slower than Go) recorded in `docs/bench-ledger.md` and `docs/adr/0014-performance.md`. |
| **P7** | 4-platform CI green (including `fuzz/Cargo.lock` sync) and `docs/PHASE6-EXIT.md`. |
