# Phase 8 questions for the owner

The brief starts a phase once its specs' open questions are triaged (§6):
each answered, deferred to a named phase, or put to the owner. For Phase 8
(Daemon assembly, Milestone M3 — [spec 21](specs/21-config-cli-lifecycle.md):
`purse-config`, `purse-logging`, `purse-ipc`, `purse-prompt`, `purse-loader`,
`dcr-purse` daemon binary, `purse-tools` ADR-0018 backup `verify`/`restore`,
Go config-compatibility oracle, scripted `--create` transcripts, live
`dcrctl --wallet` acceptance & paired simnet/testnet3 soak, and ADR-0014
`open to RPC ready` measurement), the triage of every open question in
[spec 21 §13](specs/21-config-cli-lifecycle.md) together with the Phase 8
carry-overs from Phases 0–7 (ADR-0005, ADR-0010, ADR-0013, ADR-0014,
ADR-0018, Phase 4 `--gaplimit=0`, Phase 7 OQ4 client-limit validation) is
recorded as dated notes of 2026-12-07 there.

This file lays out the ten questions that triage puts to the project owner,
**OQ1 to OQ10**, each with a short summary, verified source evidence at
dcrwallet `54b85b33` and dcroxide `1587ca1`, options, and a recommendation,
followed by the already-settled Phase 8 carry-overs and the Phase 8 slice
plan.

**Status.** All ten questions (**OQ1 to OQ10**) are **decided (project owner,
2026-12-07)**, each as recommended below ("accept all recommendations"). None
of the ten remains pending owner.

## Summary

| Question | In short | Status | Recommendation |
|---|---|---|---|
| OQ1 | Workspace crate layout and reusing `dcroxide` crates at pin `1587ca1` without bumping the pin (brief §5, spec 21 §12.1–12.2) | decided (project owner, 2026-12-07): (a) | (a) keep `dcroxide` pinned at `1587ca1` (adding `dcroxide-winsvc` on Windows only); create brief §5's crates (`purse-config`, `purse-logging`, `purse-ipc`, `purse-prompt`, `purse-loader`, `dcr-purse` bin, `purse-tools` bin) with go-flags v1.5.0, Go std helpers, SOCKS5 dialer/pool, and version in `purse-config` |
| OQ2 | Unix signals, Windows console events, and no-echo terminal password entry under `#![forbid(unsafe_code)]` (spec 21 §13 #7, §12.2–12.3) | decided (project owner, 2026-12-07): (a) | (a) keep `#![forbid(unsafe_code)]` in every `dcr-purse` crate; use `signal-hook` on Unix (exact `interrupt`/`terminated`/`hangup` names) and `dcroxide-winsvc::install_console_handler` + `ctrlc` on Windows; use safe `termios` (`rustix`) on Unix with a `Drop` echo-restore guard and a safe Windows console helper (`rpassword` or equivalent `cargo-deny`-clean crate) on Windows |
| OQ3 | Help text parity and terminal-width probe (spec 21 §13 #12, §4.1.6) | decided (project owner, 2026-12-07): (a) | (a) byte-exact go-flags v1.5.0 layout/wrapping (47-byte description column, `dcr-purse` defaults, Windows `/` and `:` style, safe `TIOCGWINSZ` width probe with fallback 80), pinned against a Go 80-column golden |
| OQ4 | Profiling options `--profile`, `--cpuprofile`, `--memprofile` (spec 21 §13 #4) | decided (project owner, 2026-12-07): (a) | (a) follow `dcroxide`'s precedent (`dcroxide-node/src/profiler.rs`): accept all three flags in config parsing, log a `[WRN] DCRW:` line that Go pprof profiling is not built in, and continue cleanly |
| OQ5 | Prompt EOF spin (quirk 14), `--createtemp` / cancelled-`--create` exit status 0 (quirks 10 & 12), and terminal echo restoration (spec 21 §13 #5, #6) | decided (project owner, 2026-12-07): (a) | (a) fail cleanly with EOF on non-terminal EOF at required prompts (keep EOF = "no" on optional `Birthday`/`ImportedAccounts`), always restore terminal echo on Ctrl-C, and exit **1** (not 0) on `--createtemp` misuse and cancelled `--create`, recording all three in `PARITY.md` |
| OQ6 | Config/loader carry-overs: `--gaplimit=0` (Phase 4), `--rpcmaxclients <= 0` / `--rpcmaxwebsockets <= 0` (Phase 7 OQ4), and `MixSplitLimit` omission in `CreateNewWallet` (spec 21 §13 #10 / quirk 36) | decided (project owner, 2026-12-07): (a) | (a) reject `--gaplimit=0` in `loadConfig`, keep `--rpcmaxclients <= 0` / `--rpcmaxwebsockets <= 0` accepted in `loadConfig` (exact Go compat), and fix quirk 36 by passing `MixSplitLimit` in `CreateNewWallet` |
| OQ7 | Handling Phase 9/10/11/12 options (`--spv`, `--enablevoting`, `--enableticketbuyer`, `--vsp.*`, `--mixing`/`--mixchange`/`--csppsolver`, `--grpclisten`) during Phase 8 | decided (project owner, 2026-12-07): (a) | (a) parse and validate all 81 options in `loadConfig` (skipping external `csppsolver` spawn in step 22 per ADR-0010 D8); in `run`, fail explicitly with a clear phase-deferred error for `--spv`, `--enablevoting`, `--enableticketbuyer`, `--vsp.sync`, and `--mixchange` (never silently skip active modes), warn on gRPC until Phase 12 while serving JSON-RPC + full pipe IPC (`--pipetx`/`--piperx`/`--rpclistenerevents`/`--issueclientcert`) |
| OQ8 | Decrediton launcher reading and `dcrwallet` install alias (ADR-0005 item 10; spec 21 §13 #1; brief §6 Phase 0) | decided (project owner, 2026-12-07): (a) | (a) build full pipe IPC (`--pipetx`, `--piperx`, `--rpclistenerevents`, `--issueclientcert`), `--noinitialload`, and `--onetimetlskey` in Phase 8 per spec 21, and defer reading Decrediton's launcher/gRPC inventory + ADR-0005 item 10's `dcrwallet` alias addendum to Phase 12 (when gRPC and Decrediton M7 land) |
| OQ9 | `purse-tools` scope in Phase 8: ADR-0018 backup `verify`/`restore` tool vs spec 22 tools (`treasurykey`, `repaircfilters`) (ADR-0018 item 5 & Open point 7; brief §5) | decided (project owner, 2026-12-07): (a) | (a) create `crates/purse-tools` in Phase 8 shipping `purse-backup` (`verify <file>` and `restore <file>` per ADR-0018 item 5) plus the Windows CI backup/verify/restore test (ADR-0018 Open point 7), and defer spec 22's `treasurykey` and `repaircfilters` to Phase 13 |
| OQ10 | Milestone M3 exit scope: Go config-compat oracle, scripted `--create` transcripts, `dcrctl --wallet` live sweep, ADR-0014 `open to RPC ready` benchmark, and the multi-week simnet/testnet3 soak (brief §6 Phase 8, ADR-0014 §4) | decided (project owner, 2026-12-07): (a) | (a) gate Phase 8 exit on the 4-platform Go config-compat oracle, scripted `--create`/`--createwatchingonly`/`--createtemp` transcripts, live `dcrctl release-v2.1.7 --wallet` sweep (simnet & testnet3), quiet `machine d1` `open to RPC ready` run of record (≤ 1.00× Go), and a short live run of the paired-daemon soak harness; run the multi-week testnet3 soak asynchronously in the background without blocking Phase 9 |

---

## OQ1. Workspace crate layout and `dcroxide` reuse at pin `1587ca1` (brief §5, spec 21 §12.1–12.2)

*In short:* Brief §5 names `purse-config`, `purse-logging`, `purse-ipc`,
`purse-prompt`, `purse-loader`, `dcr-purse` (bin), and `purse-tools` (bins).
Spec 21 §12.1 additionally sketches `goflags`, `gostd`, and `purse-version`,
and §12.2 notes that `dcroxide-node` contains private modules for go-flags
v1.6.1, `gostd`, `logging`, `logrotate`, `ipc`/`pipeserve`, `socks`, and
`secretfile`.

Verified evidence at `dcroxide` pin `1587ca1`:
- **`dcroxide-certgen`** is already a workspace dependency and its `gentool`
  module **already exports** `ToolKeyPair` for all four curves (`P256`,
  `P384`, `P521`, `Ed25519`), `generate_authority`, `create_issued_cert`,
  `marshal_pkcs8`, and `pem_private_key`, alongside `new_tls_cert_pair` and
  `new_ed25519_tls_cert_pair`. No `dcroxide` pin bump is needed for
  `--tlscurve` or `--issueclientcert`.
- **`dcroxide-gotls`** and **`dcroxide-tlscrypto`** are already workspace
  dependencies (used by `purse-wsrpc` and `purse-jsonrpc`).
- **`dcroxide-winsvc`** already exists as a standalone crate at `1587ca1`
  and exports `install_console_handler`, `shutdown_complete`,
  `adopt_inherited_handle`, and `time_zone_information` — the exact three
  Windows FFI primitives `dcr-purse` needs while keeping `#![forbid(unsafe_code)]`
  in every `dcr-purse` crate.
- **`flate2`** (`miniz_oxide` pure Rust) is already in `Cargo.lock`, so gzip
  log rotation adds zero new crates.
- `dcroxide-node`'s `flags.rs` targets go-flags **v1.6.1** (base-0 ints,
  dcrd's single option table, no nested group namespaces, no custom
  unmarshalers or `ExplicitlySet`), whereas `dcrwallet` pins go-flags
  **v1.5.0** (base-10 ints, nested groups `ticketbuyer`/`vsp`,
  `*ExplicitString`/`*AmountFlag`/`*CurveFlag`). Extracting and generalizing
  `dcroxide-node` would require a `dcroxide` pin bump (ADR-0006).

Options:
- **(a)** Keep `dcroxide` pinned at `1587ca1` (adding `dcroxide-winsvc` at
  the same rev under `[target.'cfg(windows)'.dependencies]`). Follow brief
  §5's crate layout:
  - `crates/purse-config`: generalized go-flags v1.5.0 engine, Go std path /
    number / quote / hostport helpers, version constants, 81-option registry,
    39-step `load_config` pipeline, and pure-Rust SOCKS5 dialer + Tor circuit
    pool (plugging directly into `purse_wsrpc::DialFn`).
  - `crates/purse-logging`: 13-subsystem `slog` logger, `LOGFLAGS`, local
    offset, stdout writer, and gzip `logrotate` rotator.
  - `crates/purse-ipc`: pipe v1 framing, writer/drain, reader, and safe
    inherited fd/handle adoption.
  - `crates/purse-prompt`: interactive/scripted prompts over `purse-seed`.
  - `crates/purse-loader`: `Loader` state machine over `purse-wallet` /
    `purse-store` (`wallet.redb`).
  - `crates/dcr-purse`: daemon binary (`main`, `run`, creation wizards,
    signals, TLS certgen via `dcroxide-certgen`, RPC/sync wiring).
  - `crates/purse-tools`: standalone CLI tools (ADR-0018 backup tool; see OQ9).
- **(b)** Bump the `dcroxide` pin first to extract `goflags`/`gostd`/
  `logrotate`/`socks` into shared `dcroxide` library crates.
- **(c)** Collapse all Phase 8 library crates into one `purse-daemon` crate.

Recommendation: **(a)**. Matches Phase 6 and Phase 7's clean zero-pin-churn
pattern, keeps crate boundaries aligned with brief §5 and `PARITY.md`,
reuses every standalone `dcroxide` crate already at `1587ca1` (including
`dcroxide-certgen::gentool` and `dcroxide-winsvc`), and avoids bloating
`dcr-purse`'s dependency graph with `dcroxide-node` or `dcroxide-database`.

---

## OQ2. Signals, Windows console events, and no-echo terminal prompts under `#![forbid(unsafe_code)]` (spec 21 §13 #7, §12.2–12.3)

*In short:* Every crate in `dcr-purse` inherits `unsafe_code = "forbid"`
(brief §4 principle 4). Two daemon features need OS primitives outside `std`:
1. **Signals & Windows console events (spec 21 §13 #7):** `dcrwallet`
   catches `SIGINT`, `SIGTERM`, and `SIGHUP` on Unix and logs Go's signal
   name (`Received signal (interrupt|terminated|hangup).  Shutting down...`).
   On Windows, Go's `runtime/os_windows.go` turns `CTRL_CLOSE_EVENT`,
   `CTRL_LOGOFF_EVENT`, and `CTRL_SHUTDOWN_EVENT` into `SIGTERM` and blocks
   the OS console handler until graceful shutdown completes, while `Ctrl-C`
   and `Ctrl-Break` arrive as `interrupt`. `ctrlc` alone cannot distinguish
   signal names on Unix, and returns immediately on Windows console close
   before the wallet database closes.
2. **No-echo terminal password entry (`PassPrompt`, spec 21 §5.4.7 & §12.3
   #4):** When stdin is a TTY, `PassPrompt` reads directly from the terminal
   descriptor with echo disabled and restores terminal state afterwards
   (without consuming look-ahead from a buffered reader); when stdin is not
   a TTY, it reads from the line reader. `dcroxide-node`'s `promptsecret`
   invoked `stty` on Unix and left Windows unsupported.

Verified evidence:
- `dcroxide-winsvc::install_console_handler` (at pin `1587ca1`,
  `dcroxide-winsvc/src/console.rs`) already intercepts Windows
  `CTRL_CLOSE_EVENT`, `CTRL_LOGOFF_EVENT`, and `CTRL_SHUTDOWN_EVENT`, invokes
  a `Terminate` callback (`terminated`), holds Windows up to 30 s until
  `shutdown_complete()`, and passes `CTRL_C_EVENT` / `CTRL_BREAK_EVENT`
  through to `ctrlc` (`interrupt`).
- On Unix, `signal-hook` (pure Rust safe API over `libc`, which is already
  in `Cargo.lock`) delivers exact signal numbers (`SIGINT` → `interrupt`,
  `SIGTERM` → `terminated`, `SIGHUP` → `hangup`) with zero `unsafe` in
  `dcr-purse`.
- On Unix, `rustix` (`termios` + `stdio` features, same crate `dcroxide-node`
  uses, pure Rust, zero `unsafe` in our crates) provides safe `isatty`,
  `tcgetattr`/`tcsetattr` (echo off/on with a `Drop` guard that restores
  echo even on Ctrl-C), and `tcgetwinsize` (for OQ3 help wrapping). On
  Windows, a small `cargo-deny`-clean safe wrapper (such as `rpassword` /
  `rtoolbox` or `crossterm`-free Windows console crate, checked against
  `deny.toml` license/duplicate rules before adding) provides safe echo-off
  console password reading on Windows TTYs without introducing `unsafe` into
  `dcr-purse`.

Options:
- **(a)** Keep `#![forbid(unsafe_code)]` across every `dcr-purse` crate. Use
  `signal-hook` on Unix (exact `interrupt`/`terminated`/`hangup` log lines)
  and `dcroxide-winsvc::install_console_handler` + `ctrlc` on Windows (exact
  `interrupt` on Ctrl-C/Break and `terminated` with clean DB close on
  console close/logoff/shutdown). For `PassPrompt`, use safe `rustix`
  termios with a `Drop` echo-restore guard on Unix and a `cargo-deny`-clean
  safe console-mode password reader on Windows (falling back to line reader
  when stdin is not a terminal).
- **(b)** Mirror `dcroxide-node` (`ctrlc` without signal names on Unix;
  `stty` subprocess on Unix and no-echo unsupported on Windows).

Recommendation: **(a)**. Gives exact `dcrwallet` signal log parity on Unix,
crash-safe graceful DB close on Windows console close/logoff/shutdown, clean
in-process no-echo password entry on both Unix and Windows with echo
guaranteed restored on Ctrl-C, and keeps `#![forbid(unsafe_code)]` intact
throughout the workspace.

---

## OQ3. Help text parity and terminal-width probe (spec 21 §13 #12, §4.1.6)

*In short:* go-flags v1.5.0 formats `-h`/`--help` with a 47-byte description
column, `(default: <val>)` suffixes on options with a non-dash default,
space word-wrapping to `max(columns - 47, 10)`, `/` + `:` option syntax on
Windows, and a `TIOCGWINSZ` width probe on fd 0 (fallback 80).

Options:
- **(a)** Implement go-flags v1.5.0's exact layout and wrapping algorithm
  (following `dcroxide-node/src/flags.rs`, with `dcr-purse` default paths
  and binary name per ADR-0005, safe `rustix::termios::tcgetwinsize` width
  probe on Unix with fallback 80, and injected width in tests), and pin the
  80-column help output against a Go oracle golden (substituting only the
  ADR-0005 app/path names).
- **(b)** Render semantically equivalent help text at a fixed 80 columns
  without exact go-flags wrapping or terminal-width probing.

Recommendation: **(a)**. The wrapping algorithm is small (~100 lines, model
already proven in `dcroxide-node`), makes `dcr-purse --help` indistinguishable
from `dcrwallet --help`, and gives a crisp oracle-pinned golden test.

---

## OQ4. Profiling options `--profile`, `--cpuprofile`, `--memprofile` (spec 21 §13 #4)

*In short:* `dcrwallet` wires `--profile` to Go's `net/http/pprof` (303 from
`/` to `/debug/pprof`) and `--cpuprofile`/`--memprofile` to `runtime/pprof`.
`dcroxide-node/src/profiler.rs` accepts all three flags in config parsing so
existing config files keep working, logs a warning that Go pprof profiling
is not built in, and continues startup.

Options:
- **(a)** Follow `dcroxide`'s precedent: accept `--profile`, `--cpuprofile`,
  and `--memprofile` in `loadConfig` (keeping all 81 options and carried-over
  config files valid), log a `[WRN] DCRW:` line noting Go pprof profiling is
  not available in `dcr-purse`, and continue cleanly; record in `PARITY.md`.
- **(b)** Reject `--profile`, `--cpuprofile`, and `--memprofile` with a
  startup error.
- **(c)** Add a Rust profiler crate (`pprof`) and serve an HTTP endpoint.

Recommendation: **(a)**. Zero extra C/signal dependencies, matches
`dcroxide`, and never breaks an operator's existing config file that has
`profile=:6062` uncommented.

---

## OQ5. Prompt EOF spin (quirk 14), `--createtemp` / cancelled-`--create` exit status 0 (quirks 10 & 12), and terminal echo restoration (spec 21 §13 #5, #6)

*In short:* Three CLI defects in `dcrwallet`:
1. **Quirk 14 (infinite loop on EOF):** At required prompts (`PassPrompt`,
   `Seed`, `OK`), Go ignores `io.EOF` and retries on empty input, spinning
   forever and flooding stdout when a pipe closes early. Optional prompts
   (`Birthday`, `ImportedAccounts`) already treat `io.EOF` as `"no"`.
2. **Quirk 10 (`--createtemp` misuse exits 0):** Passing `--createtemp`
   without `--appdata` or without `--simnet` prints an error to stderr
   (`config.go:577-588`) and calls `os.Exit(0)`.
3. **Quirk 12 (Ctrl-C during `--create` exits 0 and leaves echo off):**
   Cancelling `--create` returns `context.Canceled`, which `main` maps to
   exit **0**, and abandons `term.ReadPassword` without restoring echo.

Options:
- **(a)** Fix all three cleanly (recording each in `PARITY.md`):
  1. Return a clean EOF error on non-terminal EOF at required prompts
     (`PassPrompt`, `Seed`, `OK`, `promptList` when required) instead of
     looping forever, while preserving Go's `EOF` → `"no"` on optional
     `Birthday` and `ImportedAccounts` prompts.
  2. Always restore terminal echo on Ctrl-C / cancellation (`Drop` guard).
  3. Exit with status **1** (not 0) on `--createtemp` misuse (missing
     `--appdata` or missing `--simnet`) and on cancelled `--create` (so
     scripts never mistake an aborted creation for a created wallet).
- **(b)** Fix quirk 14 and terminal echo restoration, but reproduce exit
  status **0** for quirks 10 and 12.

Recommendation: **(a)**. An infinite EOF spin and a broken terminal are
clear bugs; returning exit 0 when `--createtemp` refused to run or `--create`
was aborted before creating a wallet breaks shell scripts (`&&` chains) and
contradicts standard CLI semantics.

---

## OQ6. Numeric validation carry-overs (`--gaplimit=0`, `--rpcmaxclients <= 0`) and `MixSplitLimit` in `CreateNewWallet` (Phase 4, Phase 7 OQ4, spec 21 §13 #10 / quirk 36)

*In short:* Three small validation/loader boundary items carried into Phase 8:
1. **Phase 4 carry-over (`--gaplimit=0`):** Brief §6 Phase 4 left rejecting
   `--gaplimit=0` at startup pending owner for Phase 8. In `dcrwallet`,
   `loadConfig` accepts `--gaplimit=0` (step 39 does not validate it), which
   later causes zero-sized gap windows / panics in discovery.
2. **Phase 7 OQ4 (`--rpcmaxclients <= 0` / `--rpcmaxwebsockets <= 0`):**
   `dcrwallet` accepts `<= 0` in `loadConfig` and rejects every client at
   runtime with HTTP 429 / WS refusal. `purse-jsonrpc::Server` already
   reproduces that runtime behaviour.
3. **Spec 21 §13 #10 (quirk 36 — `MixSplitLimit` omitted in
   `loader.CreateNewWallet`):** `dcrwallet` sets `MixSplitLimit` in
   `OpenExistingWallet` and `CreateWatchingOnlyWallet`, but omits it in
   `CreateNewWallet` (leaving it `0`).

Options:
- **(a)**
  1. Reject `--gaplimit=0` in `loadConfig` with a clear error (record in
     `PARITY.md` and exclude that input from Go-exact error matching).
  2. Keep `--rpcmaxclients <= 0` and `--rpcmaxwebsockets <= 0` accepted in
     `loadConfig` (exact Go config-compat and runtime semantics, matching
     Phase 7 OQ4 (a)).
  3. Fix quirk 36 by passing `MixSplitLimit` consistently in
     `CreateNewWallet` alongside `OpenExistingWallet` and
     `CreateWatchingOnlyWallet` (record in `PARITY.md`).
- **(b)** Reproduce Go verbatim on all three (`--gaplimit=0` accepted by
  `loadConfig`, `MixSplitLimit` omitted in `CreateNewWallet`).

Recommendation: **(a)**. `--gaplimit=0` can never operate sensibly and
rejecting it at startup fails fast instead of breaking discovery; fixing
quirk 36 prevents a freshly `--noinitialload`-created wallet from behaving
differently from a reopened one once Phase 11 mixing lands; keeping
`--rpcmaxclients <= 0` avoids surprising the config-compat suite.

---

## OQ7. Handling Phase 9 / 10 / 11 / 12 options during Phase 8

*In short:* All 81 options must parse and run through the 39-step
`loadConfig` validation pipeline in Phase 8 (W6 and the Go config-compat
oracle). Several options activate subsystems not built until Phases 9–12:
- **Phase 9 (Staking / VSP):** `--enableticketbuyer`, `--enablevoting`,
  `--vsp.url`/`--vsp.pubkey`/`--vsp.sync`/`--vsp.maxfee`, `--ticketbuyer.*`
- **Phase 10 (SPV):** `--spv`, `--spvconnect`, `--spvdisablerelaytx`
- **Phase 11 (Mixing):** `--mixing`, `--mixchange`, `--csppsolver`,
  `--mixedaccount`, `--ticketsplitaccount`, `--changeaccount`,
  `--mixsplitlimit`
- **Phase 12 (gRPC):** `--grpclisten`, `--nogrpc`

Options:
- **(a)** Parse and run every applicable `loadConfig` validation step for
  all 81 options (matching the Go config-compat oracle), **except** skip
  spawning an external `csppsolver` process in step 22 (ADR-0010 D8 built-in
  `purse-mixsolver`). In `run`:
  - Fail explicitly (exit 1) with a clear phase-deferred error when an
    operator enables an unimplemented active mode: `--spv` (Phase 10),
    `--enablevoting` / `--enableticketbuyer` / `--vsp.sync` (Phase 9), or
    `--mixing` / `--mixchange` (Phase 11). Never silently ignore an explicit
    request to vote, buy tickets, sync via SPV, or mix (ADR-0012 Rule 6/7).
    Passive defaults (`vsp.maxfee`, `ticketbuyer.limit`, `purchaseaccount`,
    `mixsplitlimit`) remain accepted as in Go.
  - For gRPC (`--grpclisten` without `--nogrpc`): since gRPC is Phase 12,
    log `[WRN] DCRW: gRPC server is not yet implemented (Phase 12)` when
    gRPC listeners would otherwise start (TLS enabled + client CA or
    `--issueclientcert`), and start JSON-RPC normally (still failing with
    `no suitable RPC services can be started` if JSON-RPC is also disabled
    or lacks credentials/CA). Pipe IPC (`--pipetx`, `--piperx`,
    `--rpclistenerevents` emitting `jsonrpclistener`, `--issueclientcert`
    emitting `issuedclientcertificate` and authorizing JSON-RPC `clientcert`
    clients) works live in Phase 8.
- **(b)** Silently accept `--spv` / `--enablevoting` / `--enableticketbuyer`
  / `--mixing` with a warning and run without them.

Recommendation: **(a)**. Full 81-option config-compat parity is preserved,
JSON-RPC + pipe IPC work end-to-end, and no operator can accidentally run an
unvoting or non-SPV daemon when they explicitly configured otherwise.

---

## OQ8. Decrediton launcher reading and `dcrwallet` install alias (ADR-0005 item 10; spec 21 §13 #1; brief §6 Phase 0)

*In short:* Brief §6 Phase 0 noted reading Decrediton's wallet launcher and
gRPC call inventory before Phase 8, and ADR-0005 item 10 deferred installing
or running as `dcrwallet` for Decrediton to a Phase 8 addendum. However,
Decrediton drives the wallet exclusively over **gRPC** (`WalletLoaderService`
and the 10 other services of specs 19–20, Milestone M7 in Phase 12), while
the daemon-side launcher plumbing (`--pipetx`, `--piperx`,
`--rpclistenerevents`, `--issueclientcert`, `--noinitialload`,
`--onetimetlskey`) is already specified in full in spec 21 and built in
Phase 8.

Options:
- **(a)** Build the full pipe IPC (`--pipetx`, `--piperx`,
  `--rpclistenerevents`, `--issueclientcert`), `--noinitialload`, and
  `--onetimetlskey` in Phase 8 per spec 21, and formally defer reading
  Decrediton's wallet launcher / gRPC inventory and writing ADR-0005 item
  10's `dcrwallet`-alias addendum to **Phase 12** (when gRPC and Decrediton
  M7 acceptance are built together).
- **(b)** Read Decrediton's launcher repository now in Phase 8 before
  starting P1 and write ADR-0005 item 10's addendum now.

Recommendation: **(a)**. Keeps Phase 8 focused on shipping the working
JSON-RPC drop-in daemon (Milestone M3) without pulling Phase 12's gRPC/
Decrediton surface forward, while implementing every pipe/TLS flag Decrediton
uses according to spec 21.

---

## OQ9. `purse-tools` scope in Phase 8: ADR-0018 backup tool vs spec 22 tools (ADR-0018 item 5 & Open point 7; brief §5)

*In short:* ADR-0018 (Decision item 5 + Consequences) assigns the stopped-
wallet backup tool (`verify <file>` and `restore <file>`) to `purse-tools` in
**Phase 8**, and Open point 7 assigns measuring/verifying backup and rename
behaviour on the Windows CI runner to **Phase 8**. Brief §5 also lists spec
22's two working `cmd/` tools (`treasurykey`, `repaircfilters`) under
`purse-tools`.

Options:
- **(a)** Create `crates/purse-tools` in Phase 8 shipping **`purse-backup`**
  with `verify <file>` and `restore <file>` (calling
  `purse_store::backup::verify_backup_with` + `purse_udb::txstore::verify_backup`
  on a scratch copy, removing the `backup` record on `restore`, refusing to
  overwrite an existing `wallet.redb` or touch an open live store, and
  naming ADR-0003's standalone migrator on an older redb format), plus an
  automated Windows CI test verifying backup/verify/restore end-to-end
  (closing ADR-0018 Open point 7). Defer spec 22's `treasurykey` and
  `repaircfilters` to Phase 13.
- **(b)** Ship all three binaries (`purse-backup`, `treasurykey`,
  `repaircfilters`) in `crates/purse-tools` during Phase 8.
- **(c)** Defer `crates/purse-tools` entirely to Phase 13.

Recommendation: **(a)**. Delivers everything ADR-0018 committed for Phase 8
(including the Windows CI check) without expanding Phase 8 into spec 22's
operator utilities (`repaircfilters` is a legacy pre-DCP0005 repair tool).

---

## OQ10. Milestone M3 exit scope: config oracle, `--create` transcripts, `dcrctl` sweep, `open to RPC ready` benchmark, and multi-week soak (brief §6 Phase 8, ADR-0014 §4)

*In short:* Brief §6 Phase 8 (Milestone M3) requires:
1. A Go-generated config-compatibility suite (argv + INI → resolved config
   or exact error);
2. Scripted `--create` flows matching Go terminal transcripts;
3. `dcrctl --wallet` sweep against Go and Rust with no unexplained
   difference, and confirming an existing `dcrctl --wallet` config connects
   once `rpccert` names `dcr-purse`'s `rpc.cert` (ADR-0005 addendum
   2026-11-22);
4. ADR-0014 §4's Phase 8 performance clause: **`open to RPC ready`** ≤ 1.00×
   Go (with ADR-0014 O4 parallel scrypt/store-open if profiling shows a gap);
5. A **multi-week** paired soak on simnet and testnet3 alongside Go
   `dcrwallet` on a copy of the same seed with periodic logical-export
   comparison.

Clearly, waiting multiple wall-clock weeks on item (5) before starting
Phase 9 would stall the rest of the project unnecessarily.

Options:
- **(a)** Gate Phase 8's exit on:
  1. Go config-compatibility oracle (`tools/oracle/cmd/config`) running in
     4-platform CI;
  2. Automated scripted `--create`, `--createwatchingonly`, and
     `--createtemp` transcript + logical-export parity tests against Go
     `dcrwallet`;
  3. Live `dcrctl release-v2.1.7 --wallet` sweep against the assembled
     `dcr-purse` daemon (simnet `dcrd release-v2.1.7` + `dcroxide 1587ca1`,
     and testnet3), verifying existing `dcrctl` configs connect once
     `rpccert` points to `dcr-purse`'s generated `rpc.cert`;
  4. Quiet `machine d1` ADR-0014 `open to RPC ready` run of record (≤ 1.00×
     Go, recorded in `docs/bench-ledger.md` and `docs/adr/0014-performance.md`);
  5. Building and verifying the automated paired-daemon simnet + testnet3
     soak harness over a short live validation run at Phase 8 exit, while
     running the **multi-week** testnet3 soak asynchronously in the
     background across Phases 9–12 (closing the soak record once it finishes,
     without blocking Phase 9 start).
- **(b)** Hold Phase 8 open until a full multi-week wall-clock soak finishes.

Recommendation: **(a)**. Delivers every technical artifact and automated
verification of Milestone M3 cleanly and keeps the Phase 9–12 schedule
moving while the multi-week soak accumulates wall-clock runtime.

---

## Already-settled Phase 8 carry-overs (no ruling needed)

These items from spec 21 §13 and earlier phases are already decided by
accepted ADRs and prior owner rulings:

1. **Binary, data directory, config, log, and store names (spec 21 §13 #11;
   ADR-0005 items 1–2 & addenda 2026-11-18/2026-11-22; ADR-0013 Open point
   3; ADR-0018 BK1):** `dcr-purse`, default data dir `~/.dcr-purse` /
   `%LOCALAPPDATA%\Dcr-purse` / `~/Library/Application Support/Dcr-purse`,
   config `dcr-purse.conf`, log `logs/<net>/dcr-purse.log`, store
   `<net>/wallet.redb`. Never looks for a `dcrwallet` data dir; if
   `--appdata` explicitly points at a `dcrwallet` directory, uses its TLS
   files in place and keeps `wallet.redb` beside `wallet.db` without opening
   `wallet.db`. Default dcrd CA fallback tries `<appdata>/dcrd.cert`, then
   dcrd's default dir `rpc.cert`, then dcroxide's default dir `rpc.cert`
   when `RPCHost` is `localhost`, `127.0.0.1`, or `::1`.
2. **Version string, build metadata, `-V`, and startup banner (spec 21 §13
   #2, #3; ADR-0005 item 9 & addendum 2026-11-19; Phase 7 OQ5):** `-V` prints
   `<appName> version 0.1.0+<9-hex-rev> (Rust version <rustc> <os>/<arch>)`
   (omitting `+<rev>` when built without git metadata); startup banner logs
   `[INF] DCRW: Version 0.1.0+<9-hex-rev> (Rust version <rustc> <os>/<arch>)`;
   JSON-RPC `version` keeps `"dcrwallet"` (`2.2.0-pre+dcr-purse.0.1.0`),
   `"dcr-purse"` (`0.1.0+<9-hex-rev>`), and `"dcrwalletjsonrpcapi"` (`11.0.0`).
3. **Built-in mixing solver (spec 21 §13 #8; ADR-0010 D8):** `purse-mixsolver`
   is in-process; no external `csppsolver` binary or gob RPC is spawned.
4. **`Syncer::run` return contract (spec 21 §13 #9; Phase 6):**
   `purse-rpcsync::Syncer::run` returns `Result<(), SyncError>`, returning
   `Ok(())` only on clean context cancellation (never a silent nil busy-loop).
5. **`--noservertls` + `--jsonrpcauthtype=clientcert` (Phase 7 OQ4):**
   Refused at startup (never silently open an unauthenticated spending RPC
   server).
6. **Panic behaviour (ADR-0012; root `Cargo.toml`):** Release builds ship
   `panic = "abort"`, so a panicked daemon never touches `wallet.redb` during
   unwinding.

---

## Phase 8 slice plan

Once OQ1–OQ10 are decided, Phase 8 proceeds in eight focused slices:

- **P0 (this slice):** Open-question triage (`docs/PHASE8-QUESTIONS.md`,
  dated notes in `docs/specs/21-config-cli-lifecycle.md` §13, and brief
  status update).
- **P1 — `purse-config` + Go config-compat oracle (`tools/oracle/cmd/config`):**
  go-flags v1.5.0 parser (POSIX & Windows styles, nested groups, base-10
  ints, custom unmarshalers, INI parser, byte-exact help), Go std helpers,
  version metadata, all 81 options, 39-step `load_config` pipeline, pure-Rust
  SOCKS5 dialer + Tor circuit isolation pool (`purse_wsrpc::DialFn`), and
  4-platform CI differential against real `dcrwallet 54b85b33` `loadConfig`.
- **P2 — `purse-logging`, `purse-ipc`, and TLS certgen:**
  13-subsystem `slog` logger + `LOGFLAGS` + local TZ + gzip `logrotate`,
  pipe IPC v1 (`--pipetx`/`--piperx` with safe fd/handle adoption), and TLS
  server/ephemeral-client-CA generation over `dcroxide-certgen` (Ed25519,
  P-256, P-384, P-521, `--onetimetlskey`, `--issueclientcert`).
- **P3 — `purse-prompt` and `purse-loader`:**
  Interactive/scripted prompts (safe no-echo + `Drop` restore, EOF fix),
  `Loader` state machine over `wallet.redb`, `--create` /
  `--createwatchingonly` / `--createtemp` / `displaySimnetMiningAddrs`, and
  scripted terminal transcript + logical-export parity tests against Go.
- **P4 — `dcr-purse` daemon binary (`crates/dcr-purse`):**
  `main` + `run` startup/shutdown, `errors.Separator = ":: "`, Unix/Windows
  signals with exact signal names, `startPromptPass`, RPC server enablement
  matrix (JSON-RPC TLS/mTLS/Basic + pipe listener events + `stop`),
  `rpcSyncLoop` with SOCKS5 `DialFn` & `--offline`, reverse-order teardown,
  `sample-dcr-purse.conf`, and end-to-end daemon integration tests.
- **P5 — `purse-tools` (`purse-backup` ADR-0018 `verify`/`restore`):**
  Standalone `verify <file>` and `restore <file>` CLI over `purse-store` /
  `purse-udb` plus Windows CI end-to-end backup/verify/restore test.
- **P6 — Milestone M3 live acceptance, soak harness, and ADR-0014 `open to RPC ready` benchmark:**
  Live `dcrctl release-v2.1.7 --wallet` drop-in sweep against `dcr-purse`
  (`dcrd release-v2.1.7` and `dcroxide 1587ca1`, simnet and testnet3),
  paired-daemon simnet + testnet3 soak harness with periodic logical-export
  comparison, and quiet `machine d1` `open to RPC ready` benchmark run of
  record (applying ADR-0014 O4 if profiled worthwhile).
- **P7 — Phase 8 exit record & 4-platform CI:**
  Update `docs/QUIRKS.md`, `docs/PARITY.md`, `docs/dcr-purse-project-brief.md`,
  `README.md`, write `docs/PHASE8-EXIT.md`, verify full local + 4-platform CI
  green, and present Phase 8 for project owner closure.
