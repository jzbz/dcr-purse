# Phase 7 questions for the owner

The brief starts a phase once its specs' open questions are triaged (§6):
each answered, deferred to a named phase, or put to the owner. For Phase 7
(JSON-RPC server — specs 16, 17, 18: `purse-rpctypes`, `purse-jsonrpc`,
103 wallet handlers plus ADR-0018 `backupwallet`, golden-capture harness,
`dcrctl` sweep, and ADR-0008/ADR-0014 multi-client RPC concurrency
benchmark), the triage of every open question and decision in
[spec 16 §13](specs/16-jsonrpc-transport-types-help.md),
[spec 17 §13](specs/17-jsonrpc-methods-part1.md), and
[spec 18 §13](specs/18-jsonrpc-methods-part2.md), together with the Phase 7
carry-overs from Phases 0–6 (ADR-0005 `dcr-purse` version key shape,
ADR-0003 R4 `QK-0054`, ADR-0018 `backupwallet`, Phase 4 `sendtomultisig`
and `Lock` timeout cancellation, Phase 5 `getreceivedbyaccount`, ADR-0008
Open point 4), is recorded as dated notes of 2026-12-06 there.

This file lays out the ten questions that triage puts to the project owner,
**OQ1 to OQ10**, each with a short summary, verified source evidence at
dcrwallet `54b85b33` and dcroxide `1587ca1`, options, and a recommendation,
followed by the already-settled Phase 7 carry-overs and the Phase 7 slice
plan.

**Status.** All ten questions (**OQ1 to OQ10**) are **decided (project owner,
2026-12-06)**, each as recommended below ("accept all recommendations"). None
of the ten remains pending owner.

## Summary

| Question | In short | Status | Recommendation |
|---|---|---|---|
| OQ1 | Crate layout (`purse-rpctypes`, `purse-jsonrpc`) and reusing `dcroxide-dcrjson` at pin `1587ca1` without bumping the pin (brief §5/§6, spec 16 §12) | decided (project owner, 2026-12-06): (a) | (a) two crates (`crates/purse-rpctypes` + `crates/purse-jsonrpc`), reusing `dcroxide-dcrjson` at `1587ca1` (no `serde` in RPC crates, no `redb`/`dcroxide-database` pulled) with a self-contained pure-Rust HTTP/1.1 + WebSocket server over `std::net` + `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` |
| OQ2 | HTTP POST 10 s `ReadTimeout` handler cancellation (spec 16 O1/D5, QK-0447) | decided (project owner, 2026-12-06): (a) | (a) apply the 10 s timeout strictly to reading HTTP request headers/body (do **not** cancel in-flight POST handlers such as `rescanwallet`, `discoverusage`, `importprivkey`, or `backupwallet` after 10 s); pin Go's behaviour in the oracle and record in `PARITY.md` |
| OQ3 | Websocket transport quirks: close frame on session end (D2/Q3), invalid `id` before execution (D6/Q9), teardown on sender failure (D8/Q28) | decided (project owner, 2026-12-06): (a) | (a) send a WebSocket close frame and close the socket on auth failure / `stop` (Q3), reject invalid JSON-RPC `id` types (`bool`/`array`/`object`) with `-32600` *before* running the handler (Q9), and tear down the session if the sender fails rather than executing further mutating RPCs (Q28) |
| OQ4 | `--noservertls` + `--jsonrpcauthtype=clientcert` (D3/Q5) and zero/negative client limits (D9/Q36) | decided (project owner, 2026-12-06): (a) | (a) refuse to start when `clientcert` auth is requested without TLS (prevents silent unauthenticated spending server, ADR-0012 Rule 6/7); keep `max_clients <= 0` rejecting in `Server` and defer CLI rejection to Phase 8 config validation |
| OQ5 | JSON-RPC `version` reply: value shape under the `dcr-purse` key (ADR-0005 addendum 2026-11-19/20; brief §9 D1) | decided (project owner, 2026-12-06): (a) | (a) same `VersionResult` object shape as `dcrwallet` (`versionstring`, `major`, `minor`, `patch`, `prerelease`, `buildmetadata`) reporting `0.1.0` + git revision build metadata, beside `dcrwallet` (`2.2.0-pre+dcr-purse.0.1.0`) and `dcrwalletjsonrpcapi` (`11.0.0`) |
| OQ6 | `help` text generation and lock scope across `dcrd` forwarding (spec 16 D7, spec 18 #11/Q-B41) | decided (project owner, 2026-12-06): (a) | (a) embed the extracted Go `dcrwallet` English description map and render per-method `help` + `requestUsages` from `purse-rpctypes` / `dcroxide-dcrjson` descriptors (byte-verified against Go `help` oracle), and release the help cache mutex before forwarding unknown methods to `dcrd` (Q-B41) |
| OQ7 | Six observable non-crashing `methods.go` quirks & Phase 3 carry-over `QK-0054` (spec 17 Q2/Q11; spec 18 D2/D3/D6/D7/D8; ADR-0003 R4) | decided (project owner, 2026-12-06): (a) | (a) reproduce all six observable quirks (`addmultisigaddress` `{}`, `gettransaction` `Details[i].Type == ""`, `listunspent` `null` on empty, `redeemmultisigouts` off-by-one + zero tail, `setdisapprovepercent` mainnet `-32600` & `walletpubpassphrasechange` raw error text, `signrawtransactions`/`sendfromtreasury` publish-without-record) and keep `QK-0054` as pinned in Phase 3 for strict W4 drop-in parity — or selectively fix `addmultisigaddress` `{}` and/or `redeemmultisigouts` (`QK-0054` / Q-B5) if preferred |
| OQ8 | Deterministic ordering for map-iterated JSON-RPC inputs/outputs (spec 17 #2/Q6, spec 18 D5/Q-R2) | decided (project owner, 2026-12-06): (a) | (a) preserve JSON document order for `createrawtransaction` outputs; sort all map-backed result objects/slices deterministically by key / address / agenda ID (ADR-0012 Rule 3); for `sendmany`, sort recipient outputs deterministically by address (`txauthor` already randomizes change position) — or (b) CSPRNG-shuffle `sendmany` outputs via the wallet's injected `Prng` |
| OQ9 | Scope of Phase 9/10/11-backed handlers in Phase 7 (brief §6 Phase 7, spec 17/18) | decided (project owner, 2026-12-06): (a) | (a) implement full success paths for all non-staking/non-SPV/non-mixing methods (including read-only/policy methods already backed by `purse-wallet`/`purse-udb`: `getstakeinfo`, `gettickets`, `ticketinfo`, `getvotechoices`, `setvotechoice`, `treasurypolicy`, `settreasurypolicy`, `tspendpolicy`, `settspendpolicy`, plus ADR-0018 `backupwallet`); wire descriptors, argument validation, help, and clean pre-backend / `NotImplemented` exits for Phase 9/10/11 live paths (`purchaseticket`, `revoketickets`, `processunmanagedticket`, `mixaccount`, `mixoutput`, SPV `getpeerinfo`/`syncstatus`) |
| OQ10 | Golden-capture harness, 18-shape & `dcrctl release-v2.1.7` sweeps, and ADR-0008/ADR-0014 multi-client RPC concurrency benchmark | decided (project owner, 2026-12-06): (a) | (a) Go JSON-RPC oracle (`tools/oracle/cmd/jsonrpc` running real `dcrwallet 54b85b33` `internal/rpc/jsonrpc.Server` over loopback against `oprunner`-prepared wallet states with injected clock/rand) in 4-platform CI + 18-shape JSON-RPC query sweep + live `dcrctl --wallet` sweep against `dcrctl release-v2.1.7` (D12) + `jsonrpc.*` 1-client and 8-client p50/p99 concurrency benchmarks in `purse-bench` on quiet `machine d1` at Phase 7 exit |

---

## OQ1. Crate layout and `dcroxide-dcrjson` reuse (brief §5/§6, spec 16 §12)

*In short:* Brief §5 and §8 specify two Phase 7 crates — `purse-rpctypes`
(command/result descriptors over `dcroxide-dcrjson`, no `serde`) and
`purse-jsonrpc` (HTTP/1.1 POST + WebSocket server, auth, dispatch,
passthrough, and handlers) — while spec 16 §12 asks whether to extract
dcroxide's HTTP/WebSocket framing into a new dcroxide crate first.

Evidence:
- At dcroxide pin `1587ca1`, `dcroxide-dcrjson` is already a standalone
  library crate exporting `parse_params`, `marshal_cmd`, `marshal_response`,
  `Registry`, `GoType`/`GoValue`, `gojson`, and `TabWriter`.
- `dcroxide-tlscrypto` and `dcroxide-gotls` are also standalone library
  crates at `1587ca1` (already used by `purse-wsrpc` in Phase 6), and
  neither pulls `dcroxide-database` nor `redb` (ADR-0006 rule 5).
- `dcroxide-node`'s HTTP/1.1 and WebSocket server framing lives inside the
  `dcroxide-node` binary crate, not a library crate. Extracting it would
  require a dcroxide repo change and pin bump (ADR-0006).

Options:
- **(a)** Create `crates/purse-rpctypes` and `crates/purse-jsonrpc`
  directly at dcroxide pin `1587ca1`. Build `purse-rpctypes` on
  `dcroxide-dcrjson` (zero `serde` in RPC crates, matching brief §8), and
  implement a focused, pure-Rust HTTP/1.1 + RFC 6455 server transport in
  `purse-jsonrpc` over `std::net::TcpListener` + `rustls` +
  `dcroxide-tlscrypto` + `dcroxide-gotls` + `crossbeam-channel` (following
  dcroxide's in-tree style and ADR-0008, with zero pin churn and zero C
  dependencies).
- **(b)** Bump the dcroxide pin first to extract `dcroxide-node`'s server
  framing into a shared library crate.

Recommendation: **(a)**. Mirrors Phase 6's clean OQ1 (a) pattern, keeps
dcroxide pinned at `1587ca1`, avoids new dependencies, and gives exact
control over dcrwallet's HTTP/1.1 framing, Basic / client-cert auth, rate
limiting, and `/ws` handshake semantics.

## OQ2. HTTP POST 10 s `ReadTimeout` cancellation (spec 16 O1/D5, QK-0447)

*In short:* In `dcrwallet/internal/rpc/jsonrpc/server.go:95,109`,
`http.Server{ReadTimeout: 10 * time.Second}` sets a single 10 s read
deadline on the underlying TCP connection for each request. Source analysis
of Go `net/http` (spec 16 §7.3, O1) indicates that once a POST handler runs
past 10 s, Go's background read-close detector hits the expired read
deadline and cancels `r.Context()`, aborting long-running POST calls such
as `rescanwallet`, `discoverusage`, `importprivkey` (with rescan), or
`purchaseticket` when invoked from `dcrctl` (HTTP POST). ADR-0018 item 4
already exempted `backupwallet` from request context cancellation because
of this quirk.

Options:
- **(a)** Apply the 10 s read timeout strictly to reading the HTTP request
  line, headers, and body (matching Go's comment's intent), and do **not**
  cancel in-flight POST handlers after 10 s (still cancel if the client
  disconnects or the server shuts down). Verify Go's actual behaviour in a
  Phase 7 oracle test and record the divergence in `docs/PARITY.md` and
  `docs/QUIRKS.md`.
- **(b)** Reproduce the 10 s in-flight cancellation on HTTP POST handlers
  (still exempting `backupwallet` per ADR-0018 item 4) if the Go oracle
  confirms it happens.

Recommendation: **(a)**. Cancelling `rescanwallet` or `discoverusage` at
10 s over `dcrctl` is an accidental `net/http` side effect of `ReadTimeout`
(Go's newer `ReadHeaderTimeout` did not exist when the code was written);
not aborting legitimate long-running POST calls breaks no well-behaved
client and avoids surprising `dcrctl` failures.

## OQ3. Websocket transport quirks: Q3 (close frame), Q9 (invalid `id`), Q28 (sender failure) (spec 16 D2, D6, D8)

*In short:* Three related WebSocket server edge cases in
`dcrwallet/internal/rpc/jsonrpc/server.go`:
- **D2 / Q3:** When a WebSocket session ends (e.g., server `stop` or
  shutdown), Go stops answering without sending an RFC 6455 close frame,
  leaving clients waiting until TCP close or timeout.
- **D6 / Q9:** When a JSON-RPC request has an `id` type that `dcrjson`
  rejects (`bool`, `array`, or `object`), Go parses `id` *after* executing
  the handler — so a mutating RPC (`sendtoaddress`, `walletlock`, `stop`)
  actually executes and then fails to marshal a response.
- **D8 / Q28:** If the WebSocket response sender encounters a write error /
  timeout, Go exits the sender goroutine without closing the reader, so the
  session continues accepting and executing mutating RPCs whose replies are
  silently dropped.

Options:
- **(a)** Fix all three cleanly (recording each in `PARITY.md` and pinning
  Go's behaviour in oracle tests):
  1. Send a WebSocket close frame and close the TCP socket cleanly on
     session termination (Q3).
  2. Validate JSON-RPC `id` (`null`, string, or number per `dcrjson`
     rules) *before* dispatching the handler, returning `-32600` on invalid
     `id` types without executing mutating handlers (Q9, ADR-0012 Rule 7).
  3. Tear down the WebSocket session (closing the reader) as soon as the
     sender fails, so a dead connection cannot keep mutating wallet state
     (Q28).
- **(b)** Reproduce Go's exact behaviour for all three.

Recommendation: **(a)**. None of the three changes anything observable to a
well-behaved client; Q9 and Q28 prevent silent wallet mutations on
malformed/dead sessions, and Q3 gives clean disconnect behaviour.

## OQ4. `--noservertls` + `--jsonrpcauthtype=clientcert` (D3/Q5) and zero/negative client limits (D9/Q36) (spec 16 D3, D9)

*In short:*
- **D3 / Q5:** When `--noservertls` is combined with
  `--jsonrpcauthtype=clientcert` (no Basic auth configured), Go's auth
  middleware checks `r.TLS != nil` and falls through without rejecting when
  TLS is disabled — silently serving an **unauthenticated** spending RPC
  server.
- **D9 / Q36:** When `rpcmaxclients` or `rpcmaxwebsockets` is `<= 0`, Go
  accepts the config and rejects every incoming request with HTTP 429 /
  WebSocket refusal.

Options:
- **(a)** Refuse to construct/start `purse-jsonrpc::Server` when
  `clientcert` auth is selected without TLS (returning a clear config error;
  ADR-0012 Rule 6/7 — never silently open an unauthenticated spending
  server). For `max_clients <= 0`, keep `Server` rejecting all clients
  (matching Go's runtime semantics for `Server` unit tests) and defer
  whether CLI rejects `<= 0` to Phase 8's 39-step config validation.
- **(b)** Reproduce Q5 (allow unauthenticated server) and Q36 verbatim.

Recommendation: **(a)**. Q5 is a silent authentication bypass on a spending
API (clearly prohibited by ADR-0012 Rule 6/7); keeping Q36's runtime
semantics in `Server` avoids surprising Phase 8's config-compatibility suite.

## OQ5. `version` reply: value shape under the `dcr-purse` key (ADR-0005; brief §9 D1)

*In short:* ADR-0005 (addendum of 2026-11-19) settled that JSON-RPC
`version` keeps:
- `"dcrwallet"` with `versionstring` `"2.2.0-pre+dcr-purse.0.1.0"`,
  `major: 2`, `minor: 2`, `patch: 0`, `prerelease: "pre"`, `buildmetadata:
  "dcr-purse.0.1.0"`,
- `"dcrwalletjsonrpcapi"` with `versionstring: "11.0.0"`, `major: 11`,
  `minor: 0`, `patch: 0`, `prerelease: ""`, `buildmetadata: ""`,
- and adds a `"dcr-purse"` key so tools can identify the daemon over RPC.

On 2026-11-20, the project owner decided that the **shape of the value
under the `"dcr-purse"` key** is fixed in Phase 7 when the JSON-RPC server
is written.

Options:
- **(a)** Use the exact same `VersionResult` object shape as `"dcrwallet"`
  and `"dcrwalletjsonrpcapi"` (Decred's standard `map[string]VersionResult`
  wire schema, which `dcrctl` and typed JSON-RPC clients unmarshal directly):
  ```json
  "dcr-purse": {
    "versionstring": "0.1.0+<9-hex-rev>",
    "major": 0,
    "minor": 1,
    "patch": 0,
    "prerelease": "",
    "buildmetadata": "<9-hex-rev>"
  }
  ```
  (with empty `buildmetadata` and `"0.1.0"` on release builds without git
  metadata).
- **(b)** Use a plain string (`"0.1.0"`) under `"dcr-purse"` — note that
  this would break typed clients unmarshaling `version` into
  `map[string]types.VersionResult` (including Go `dcrwallet`/`dcrd` clients).

Recommendation: **(a)**. Every typed Decred RPC client (including `dcrctl`
and Go `rpcclient`) decodes `version` as `map[string]VersionResult`; using
`VersionResult` ensures `"dcr-purse"` never breaks strict unmarshalers.

## OQ6. `help` text generation and lock scope across `dcrd` forwarding (spec 16 D7, spec 18 #11/Q-B41)

*In short:*
- **Spec 16 D7:** `help` returns single-line summaries for all registered
  wallet commands (sorted alphabetically) and detailed multi-section usage
  for `help <command>` (plus forwarding unknown commands to `dcrd`).
- **Spec 18 #11 / Q-B41:** Go's `help` handler holds `helpCacher.mu` across
  the network round trip to `dcrd` when looking up an unknown method,
  serializing concurrent `help` calls behind a slow `dcrd`.

Options:
- **(a)** Embed the extracted Go `dcrwallet` English description map (for
  commands, arguments, and return descriptions) in `purse-rpctypes` /
  `purse-jsonrpc` and render both the one-line usage list (`requestUsages`)
  and per-command help from the `dcroxide-dcrjson` command descriptors
  (matching `dcroxide-rpc::HelpCacher` and `dcrwallet`'s `helpCacher`,
  byte-verified against the Go `help` oracle for `help` and every
  `help <cmd>`, with `backupwallet` excluded via `noHelp` per ADR-0018).
  Release the help cache lock before forwarding unknown methods to `dcrd`
  (fixing Q-B41).
- **(b)** Embed pre-rendered static text blobs for every command (no
  descriptor-driven rendering) and hold the lock across `dcrd` calls.

Recommendation: **(a)**. Descriptor-driven rendering over the extracted
description map keeps help guaranteed in sync with `purse-rpctypes` command
signatures, stays byte-identical to Go `help` (verified by oracle), and
avoids holding a mutex across network I/O.

## OQ7. Six observable non-crashing `methods.go` quirks & Phase 3 carry-over `QK-0054` (spec 17 Q2/Q11; spec 18 D2/D3/D6/D7/D8; ADR-0003 R4)

*In short:* Six non-crashing, client-observable upstream quirks in
`internal/rpc/jsonrpc/methods.go` plus one Phase 3 carry-over (`QK-0054`)
await a parity-vs-fix call:
1. **`addmultisigaddress` returns `{}` (spec 17 Q2, `methods.go:430-457`):**
   Go returns `*stdaddr.AddressScriptHashV0` directly (a struct with only
   unexported fields and no `MarshalJSON`, forgetting `.String()`), which
   `encoding/json` marshals as `{}` instead of the P2SH address string.
2. **`gettransaction` `Details[i].Type == ""` (spec 17 Q11):** `Type` is
   never populated by `getTransaction`, so `omitempty` omits it or emits
   `""` exactly as Go does.
3. **`listunspent` returns `null` when empty (spec 18 D8 / Q-B2):** Go
   returns `var results []ListUnspentResult` (nil slice → JSON `null`)
   instead of `[]`.
4. **`redeemmultisigouts` off-by-one + zero-valued tail (spec 18 D6 /
   Q-B5) & `QK-0054` (ADR-0003 R4, Phase 3 carry-over):**
   - `QK-0054`: `udb.UnspentMultisigCreditsForAddress` skips checking the
     `Spent` flag and returns already-spent multisig outputs; Phase 2/3
     reproduced Go and deferred the disposition to Phase 7 when
     `redeemmultisigouts` is ported and run against the Go oracle.
   - `Q-B5`: `redeemmultisigouts` caps output count with an off-by-one
     limit and leaves a zero-valued tail entry in its result slice.
5. **`setdisapprovepercent` malformed mainnet error (spec 18 D2 / Q-B1) &
   `walletpubpassphrasechange` raw error text (spec 18 D3 / Q-B8):**
   `setdisapprovepercent` returns `-32600` with Go's exact mainnet message;
   `walletpubpassphrasechange` returns code `-14` with the raw address
   manager error string.
6. **`signrawtransactions` (Q-B9) & `sendfromtreasury` (Q-B18) publish
   without recording in wallet DB (spec 18 D7):** both publish directly to
   the backend without calling `addTransaction`, leaving the wallet to learn
   about the tx when the network relays/mines it.

Options:
- **(a)** Reproduce **all six** observable quirks and keep **`QK-0054`** as
  pinned in Phase 3 (ADR-0012 Rule 1: none loses funds or leaks secrets,
  and reproducing them gives exact W4 drop-in / golden-capture parity with
  `dcrwallet 54b85b33` and `dcrctl`).
- **(b)** Reproduce (2), (3), (5), (6), but **fix** `addmultisigaddress`
  (returning the address string) and/or `redeemmultisigouts` (`QK-0054`
  filtering spent credits + fixing Q-B5's off-by-one/zero tail), recording
  divergences in `PARITY.md` and pinning Go's behaviour in oracle tests.

Recommendation: **(a)** under ADR-0012 Rule 1 (no funds lost, no secrets
leaked, zero golden-capture masks needed, strict drop-in compatibility for
existing callers). If you prefer fixing `QK-0054` / `redeemmultisigouts` or
`addmultisigaddress` under **(b)**, say which ones and we will pin Go's
behaviour and document the divergence.

## OQ8. Deterministic ordering for map-iterated JSON-RPC inputs/outputs (spec 17 #2/Q6, spec 18 D5/Q-R2)

*In short:* Go iterates Go maps in randomized order in several RPCs:
- `createrawtransaction` outputs (`map[string]float64`),
- `sendmany` recipient outputs (`map[string]float64`),
- map-backed result slices/objects (e.g. `listaccounts`, `getvotechoices`,
  `getbalance` / multi-account maps, `auditreuse` map output).

Options:
- **(a)** Follow ADR-0012 Rule 3:
  - Preserve **JSON document order** for `createrawtransaction` outputs
    (exact order the caller sent in the JSON object).
  - Sort all map-backed **result** objects and slices deterministically by
    key / address / agenda ID.
  - For `sendmany`, sort recipient outputs deterministically by address
    (`txauthor` already randomizes change-output position using the wallet's
    `Prng`), which also makes `sendmany` golden captures deterministic
    without extra masks.
- **(b)** Same as (a), except CSPRNG-shuffle `sendmany` recipient outputs
  using the wallet's injected `Prng` (closer to Go's runtime map
  randomization for on-chain privacy, still deterministic in tests under
  injected `Prng`).

Recommendation: **(a)** for simplicity and exact reproducibility (and
`createrawtransaction` preserving caller JSON order), though **(b)** is
also clean and deterministic under injected `Prng` if you prefer shuffling
`sendmany` recipient outputs on-chain.

## OQ9. Scope of Phase 9/10/11-backed handlers in Phase 7 (brief §6 Phase 7)

*In short:* Brief §6 Phase 7 states that all 103 dcrwallet JSON-RPC
handlers are registered in Phase 7 (plus ADR-0018 `backupwallet`), while
handlers whose wallet backend belongs to Phases 9 (Staking/VSP), 10 (SPV),
or 11 (Mixing) get their descriptors, argument parsing, help entries, and
pre-backend error exits in Phase 7, with their full success paths closing
in Phases 9, 10, and 11.

Note that `purse-udb` and `purse-wallet` (Phases 3–5) **already** store and
query ticket records, stake info, vote choices, and treasury/tspend
policies, so those read/policy handlers can already implement their full
success paths in Phase 7!

Options:
- **(a)** Implement **full success paths** in Phase 7 for every method
  whose backing logic already exists in `purse-udb` / `purse-wallet` /
  `purse-rpcsync` / `purse-store` — including read-only and policy staking
  RPCs (`getstakeinfo`, `gettickets`, `ticketinfo`, `getvotechoices`,
  `setvotechoice`, `treasurypolicy`, `settreasurypolicy`, `tspendpolicy`,
  `settspendpolicy`, `getticketfee`, `setticketfee`) and ADR-0018
  `backupwallet` — and wire full descriptors, argument parsing, help, and
  pre-backend / `NotImplemented` error exits for the genuinely Phase
  9/10/11-only live operations (`purchaseticket`, `revoketickets`,
  `processunmanagedticket`, `mixaccount`, `mixoutput`, and the SPV-only
  branches of `getpeerinfo` / `syncstatus`), listing the exact deferred set
  in `docs/PARITY.md`.
- **(b)** Stub all staking/voting policy RPCs until Phase 9 even where
  `purse-udb`/`purse-wallet` already implement them.

Recommendation: **(a)**. Covers ~95+ of the 103 methods end-to-end in
Phase 7 (including all wallet balance, address, tx, multisig, rescan,
passthrough, and voting-policy RPCs) and keeps the deferred list in
`PARITY.md` strictly minimal.

## OQ10. Golden-capture harness, sweeps, and Phase 7 concurrency benchmark (brief §6, ADR-0008 Open point 4, ADR-0014)

*In short:* Phase 7's exit requires:
1. Golden-capture parity (brief §6 Phase 7, §7 Layer 3, ADR-0013 Open
   point 6): every implemented method's success and documented error exits
   compared raw-byte-for-raw-byte against Go `dcrwallet 54b85b33` on
   `oprunner`-prepared wallet states (with logical exports checked equal
   first, and documented masks for unavoidable nondeterminism such as
   `version` build metadata or fresh random signatures).
2. Phase 3 carry-over: 18-shape wallet sweep through JSON-RPC.
3. Ecosystem client check: `dcrctl --wallet` sweep against pinned
   `dcrctl release-v2.1.7` (D12).
4. ADR-0008 Open point 4 & ADR-0014 §4 Phase 7 row: multi-client RPC
   concurrency latency/throughput benchmark against Go at Phase 7 exit.

Options:
- **(a)** Build all four cleanly:
  1. `tools/oracle/cmd/jsonrpc` (Go oracle linking real `dcrwallet
     54b85b33` `internal/rpc/jsonrpc.Server` over loopback on
     `oprunner`-prepared `wallet.db` states with injected clock/rand) and
     an automated Rust golden-capture suite running in **4-platform CI**
     (HTTP POST + WebSocket, auth, error codes/messages, `help`, all
     in-scope methods, and the 18-shape JSON-RPC query sweep).
  2. Live `dcrctl --wallet` sweep (env-gated / local acceptance harness
     using `dcrctl release-v2.1.7` built into the artifacts dir, verifying
     real `dcrctl` wire compatibility over TLS Basic auth and clientcert).
  3. `jsonrpc.*` benchmarks in `purse-bench` + `tools/oracle/cmd/bench`
     (1-client and 8-client concurrent HTTP POST & WebSocket workloads:
     `getbalance`, `listtransactions`, `getinfo`, `validateaddress`,
     `getnewaddress`, reporting p50/p99 latency, throughput, and peak anon
     RSS), run on quiet `machine d1` for the Phase 7 run of record in
     `docs/bench-ledger.md`.
- **(b)** Skip the live `dcrctl` sweep until Phase 8 and benchmark only
  single-client latency in Phase 7.

Recommendation: **(a)**. Satisfies brief §6 Phase 7, Phase 3's JSON-RPC
18-shape carry-over, ADR-0008 Open point 4, and ADR-0014 in one clean,
reproducible exit package (and catches any `dcrctl` wire quirk early before
Phase 8 daemon assembly).

---

## Already-settled Phase 7 requirements (not re-asked)

Recorded here so nothing from Phases 0–6 is dropped during implementation:

- **ADR-0005 (`version`):** keep `"dcrwallet"` (`2.2.0-pre+dcr-purse.0.1.0`)
  and `"dcrwalletjsonrpcapi"` (`11.0.0`), add `"dcr-purse"` (shape per OQ5).
- **ADR-0008 item 5 & ADR-0012 Rule 2:** release builds keep `panic =
  "abort"` (`catch_unwind` is not recovery); never panic on external input
  (`auditreuse` Q3, `syncstatus` Q14, `getblock` empty tree Q38,
  `FetchOutput`/`SignTransaction` bad index Q-B6 → `-8`, `spendoutputs` no
  change Q-B7 → skip change randomization and succeed).
- **ADR-0011:** byte-exact dcrwallet-authored error strings; code-identical
  + best-effort text for Go stdlib/wire leaves (recorded in `PARITY.md`).
- **ADR-0012 Rule 1 (spec 16 D4):** reproduce `-32600` for parameter errors
  and the 7 remaining dead method names.
- **ADR-0018 item 4:** implement `backupwallet "name"` writing into
  `<appdata>/<net>/backups/` via `purse-store`'s atomic backup API,
  rejecting path separators/`..`/leading dot/existing files with invalid
  parameter code, returning the absolute path, ignoring request context
  cancellation, and omitting it from `help` (`noHelp`).
- **Phase 4 carry-overs (2026-11-29, 2026-12-02):**
  - `sendtomultisig` rejects `nrequired` outside `1..=16`, `> 16` keys
    (`QK-0807`), negative amounts (`QK-0505`/`QK-0806`), and amounts above
    network max atoms (`QK-0808`), each with a `PARITY.md` row and test.
  - `walletlock` / `Lock` cancels any armed `walletpassphrase` unlock
    timeout (`QK-0137`).
- **Phase 5 carry-over (2026-12-05, OQ7 (a)):**
  - `getreceivedbyaccount` looks up accounts by `AccountNumber` instead of
    mis-indexing `AccountProperties` (`QK-0197` / spec 17 Q4).

---

## Phase 7 slice plan

| Slice | Scope |
|---|---|
| **P0** | Open-question triage of specs 16, 17, 18 + carry-overs (dated notes + this document, OQ1–OQ10). |
| **P1** | `crates/purse-rpctypes`: all dcrwallet JSON-RPC command & result descriptors over `dcroxide-dcrjson` (no `serde`), custom JSON marshaling/unmarshaling parity (optional `null` handling verified against Go `dcrjson` v4), extracted English help description map, and ported upstream `rpc/jsonrpc/types` unit tests. |
| **P2** | `crates/purse-jsonrpc` transport core: pure-Rust HTTP/1.1 POST + RFC 6455 WebSocket server over `std::net` + `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` + `crossbeam-channel`, Basic & client-cert auth (with OQ4 refusal on `--noservertls` + `clientcert`), connection/request limits & HTTP 429, request parsing & dispatch, `dcrd` passthrough forwarding, `help` cacher (OQ6), `version` (OQ5), `stop`, `walletlock`/`walletpassphrase` timer management (`QK-0137`), and `backupwallet` (ADR-0018). |
| **P3** | `crates/purse-jsonrpc` read & query handlers (spec 17): account, address, balance, UTXO, transaction, block/header/txout, wallet info, `getpeerinfo`/`syncstatus`, `validateaddress`, `verifymessage`, `auditreuse`, `getreceivedbyaccount` (`QK-0197`), `getstakeinfo`, `gettickets`, `ticketinfo`, `getvotechoices`, `treasurypolicy`, `tspendpolicy`. |
| **P4** | `crates/purse-jsonrpc` mutation, signing, sending, import & policy handlers (specs 17–18): `createnewaccount`, `renameaccount`, `getnewaddress`, `getrawchangeaddress`, `getaccountaddress`, `importprivkey`, `importpubkey`, `importscript`, `importxpub`, `dumpprivkey`, `rescanwallet`, `discoverusage`, `walletpassphrasechange`, `walletpubpassphrasechange`, `setaccountpassphrase`, `lockunspent`, `listlockunspent`, `settxfee`, `setticketfee`, `setvotechoice`, `settreasurypolicy`, `settspendpolicy`, `setdisapprovepercent`, `createrawtransaction`, `signmessage`, `signrawtransaction`, `signrawtransactions`, `sendrawtransaction`, `sendtoaddress`, `sendfrom`, `sendmany`, `spendoutputs`, `consolidate`, `addmultisigaddress`, `createmultisig`, `sendtomultisig` (`QK-0505/0806/0807/0808`), `redeemmultisigout`, `redeemmultisigouts` (`QK-0054`/Q-B5), `sendfromtreasury`, `sweepaccount`, plus Phase 9/10/11 descriptor/error stubs (`purchaseticket`, `revoketickets`, `processunmanagedticket`, `mixaccount`, `mixoutput`). |
| **P5** | Go JSON-RPC oracle (`tools/oracle/cmd/jsonrpc`) and full golden-capture differential suite (HTTP POST + WebSocket, raw-byte response comparison with documented masks, all in-scope methods + documented error exits + transport/auth/rate-limit/passthrough/help edge cases + Phase 3 18-shape JSON-RPC query sweep). |
| **P6** | Live `dcrctl --wallet` sweep against `dcrctl release-v2.1.7` (D12) over TLS Basic auth & clientcert + live simnet passthrough check against `dcrd release-v2.1.7` / `dcroxide 1587ca1`. |
| **P7** | ADR-0008 Open point 4 / ADR-0014 Phase 7 multi-client RPC concurrency benchmark (`jsonrpc.*` in `purse-bench` + `tools/oracle/cmd/bench`, 1-client & 8-client HTTP POST and WebSocket p50/p99 latency, throughput, and peak anon RSS) run on quiet `machine d1` and recorded in `docs/bench-ledger.md` and `docs/adr/0014-performance.md`. |
| **P8** | 4-platform CI green (including `fuzz/Cargo.lock` sync + JSON-RPC request parser fuzz target), `docs/PARITY.md` & `docs/QUIRKS.md` updates, and `docs/PHASE7-EXIT.md`. |
