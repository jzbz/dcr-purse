# Phase 8 exit record (Daemon assembly — Milestone M3)

The brief's Phase 8 exit (section 6, Phase 8, and Milestone M3) requires:

1. Config/CLI compatibility across all 81 options and the 39-step `loadConfig`
   pipeline (`docs/specs/21-config-cli-lifecycle.md`), verified differentially
   against Go `dcrwallet` across all four platforms.
2. Daemon plumbing: 13-subsystem `slog` logging + gzip `logrotate`, v1 parent
   pipe IPC (`--pipetx`/`--piperx`/`--rpclistenerevents`/`--issueclientcert`),
   TLS server/client cert generation (`--tlscurve`, `--onetimetlskey`),
   interactive creation wizards (`--create`, `--createwatchingonly`,
   `--createtemp`), `Loader` lifecycle over `wallet.redb`, Unix/Windows signal
   handling, and reverse-order graceful teardown.
3. Standalone `purse-backup` (`verify <file>` and `restore <file>` per
   ADR-0018 Decision item 5) plus cross-platform Windows CI verification
   (ADR-0018 Open point 7).
4. Milestone M3 live `dcrctl release-v2.1.7 --wallet` acceptance against live
   `dcrd release-v2.1.7`, `dcroxide 1587ca1`, and testnet3, confirming an
   existing `dcrctl.conf` works unchanged once `rpccert` names `dcr-purse`'s
   `rpc.cert`, plus a paired-daemon soak validation alongside Go
   `dcrwallet 54b85b33`.
5. ADR-0014 §4's Phase 8 performance clause (`open to RPC ready ≤ 1.00× Go`)
   measured on quiet `machine d1`.

*Status: **closed (project owner, 2026-12-07)** — all exit gates met
(15/15 4-platform CI run `47761333635` at `1f62453` green; quiet `machine d1`
ADR-0014 Phase 8 run of record met and recorded in `04eef88`; `purse-config`
promoted to `pinned`; Milestone M3 reached). Carried items stay assigned to
Phases 9–13 in §6 below.*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`. Acceptance `dcrd` / `dcrctl`: `release-v2.1.7` (D12).
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate keeps
`#![forbid(unsafe_code)]`, `missing_docs = "deny"`, and passes
`cargo deny check` with zero duplicate versions.

All ten Phase 8 open questions (OQ1–OQ10) were decided by the project owner on
2026-12-07 as recommended `(a)` ([PHASE8-QUESTIONS.md](PHASE8-QUESTIONS.md)).

## 1. Config, CLI, and 80-column help oracle parity (`purse-config`)

- **Code:** `crates/purse-config` (`goflags.rs`, `gostd.rs`, `version.rs` +
  `build.rs`, `netparams.rs`, `debuglevel.rs`, `config.rs`, `socks.rs`,
  `tlscert.rs`) and Go oracle `tools/oracle/cmd/config` (running verbatim
  `dcrwallet 54b85b33` `config.go` + `internal/{cfgutil,loggers,netparams}`
  against `github.com/jessevdk/go-flags@v1.5.0`, verified by
  `TestCopiesAreVerbatim`).
- **Verification:** `crates/purse-config/tests/oracle_config.rs` (3 suites,
  80+ CLI/INI/39-step validation cases + byte-for-byte 80-column `-h`/`--help`
  comparison against Go `dcrwallet 54b85b33`), plus 18 unit tests in
  `crates/purse-config` covering `Brand::DcrPurse` defaults, `dcrd`/`dcroxide`
  CA fallback, OQ5/OQ6 divergences (`--gaplimit=0` rejection, `--createtemp`
  exit 1), SOCKS5 + RFC 1929 + `--torisolation` + private-net bypass, and
  all four TLS curves (`Ed25519`, `P-256`, `P-384`, `P-521`), `--onetimetlskey`,
  and `--issueclientcert`.

## 2. Logging, pipe IPC, prompts, loader, and creation transcript parity

- **`crates/purse-logging`** (4 unit tests): 13-subsystem `slog` v1.2.0 format,
  `LOGFLAGS` (`UTC`, `nodatetime`), local UTC offset (Unix TZif + Windows
  `dcroxide-winsvc::time_zone_information`), non-panicking stdout writes, and
  pure-Rust `flate2` gzip `logrotate` (`1000 * KiB` threshold, `max_rolls = 0`,
  background gzip worker joined cleanly on `close`).
- **`crates/purse-ipc`** (5 unit tests including real OS pipe roundtrip): v1
  pipe framing (`jsonrpclistener`, `grpclistener`, `issuedclientcertificate`),
  non-blocking `PipeTx` writer/drain loop, `start_pipe_rx` shutdown trigger,
  and unsafe-free inherited fd/handle adoption (Linux `pidfd_getfd` +
  `/proc/self/fd` / `/dev/fd` fallback; Windows
  `dcroxide-winsvc::adopt_inherited_handle`).
- **`crates/purse-prompt`** (7 unit tests) & **`crates/purse-loader`** (9
  integration tests): safe Unix `rustix::termios` `Drop` echo-restore guard +
  `restore_terminal_echo()` and Windows `readpass`, OQ5 (a) quirk 14 EOF fix,
  OQ6 (a) quirk 36 `mix_split_limit` fix in `create_new_wallet`, and all
  creation wizards (`--create`, `--createwatchingonly`, `--createtemp`).
- **Live Go transcript parity (2026-12-07 against Go `dcrwallet 54b85b33`):**
  4 of 4 scripted creation transcripts matched Go **byte-for-byte** (excluding
  timestamped `slog` lines):
  - `--create --simnet` existing hex seed + birthday block height (`1,068` bytes)
  - `--create --simnet` existing hex seed + birthday date `2020-01-01` + custom
    public passphrase (`1,234` bytes)
  - `--create --simnet` existing hex seed + same public/private passphrase
    confirmation warning (`1,276` bytes)
  - `--createwatchingonly --simnet` (`196` bytes)

## 3. Daemon binary (`dcr-purse`) and `purse-backup` (`purse-tools`)

- **`crates/dcr-purse`** (`sample-dcr-purse.conf` + 5 real-binary integration
  tests in `crates/dcr-purse/tests/daemon_e2e.rs`):
  - `-V`, `--help`, `--debuglevel=show`
  - OQ5 (a) `--createtemp` misuse and `--create` EOF exit `1`
  - OQ7 (a) explicit Phase 9/10/11 deferral errors (`--spv`, `--enablevoting`,
    `--enableticketbuyer`, `--vsp.*`, `--mixing`/`--mixchange`) and Phase 12
    gRPC warning
  - OQ4 (a) profiling flag warning + continue cleanly
  - Full `--createtemp --simnet --offline` TLS JSON-RPC lifecycle (`version`,
    `walletinfo`, `listaccounts`, `debuglevel`, `backupwallet`, graceful `stop`
    -> exit `0`)
  - Real Unix OS pipe IPC (`--piperx=0 --pipetx=1 --rpclistenerevents
    --issueclientcert --jsonrpcauthtype=clientcert --onetimetlskey`) verifying
    `issuedclientcertificate` precedes `jsonrpclistener`, live mTLS `version`
    using the issued client key/cert/CA, and clean exit `0` when parent closes
    `--piperx`.
- **`crates/purse-tools`** (`purse-backup verify` / `restore`, ADR-0018 item 5
  & Open point 7):
  - `crates/purse-store/src/backup.rs` (`restore_backup_with`) and
    `crates/purse-udb/src/txstore/check.rs` (`restore_backup`) verify on a
    same-filesystem staging copy with redb integrity checks, strip the `backup`
    meta record in a durable write transaction, close cleanly, and publish to
    `wallet.redb` without overwriting an existing store.
  - `crates/purse-tools/tests/backup_verify_restore.rs` runs on Linux x86-64,
    Linux arm64, macOS, and Windows CI, exercising live online backup while
    open (Windows mandatory locks), `verify` (with record, plain stopped copy,
    wrong network, and 1-byte corruption), and `restore` (success, `backup`
    meta row stripped, open-dir refusal, existing-store overwrite refusal).

## 4. Milestone M3 live `dcrctl release-v2.1.7 --wallet` acceptance & paired soak

Executed on 2026-12-07 on an x86_64 Linux desktop (`81c6a20`, release
`dcr-purse` & `purse-backup`, Go `dcrwallet 54b85b33`, `dcrd release-v2.1.7`,
`dcroxide 1587ca1`, `dcrctl release-v2.1.7`):

- **Arm A (Paired `dcrd release-v2.1.7` + live `dcr-purse` & Go `dcrwallet 54b85b33`):**
  - Existing-style `dcrctl.conf` (`simnet=1`, `wallet=1`, `rpcuser`, `rpcpass`,
    `rpcserver`, `rpccert=<wallet>/rpc.cert`) connected unchanged to both
    daemons.
  - Both wallets created from the same seed derived identical SLIP0044 mining
    address (`SsiyjRg7k8hF8We3Fui1k8nkwRrhFvbXD3B`), synced to heights 2, 40,
    45, and 50, ran `version` (with merged `"dcrd"`, `"dcrwallet"`,
    `"dcr-purse"`, `"dcrwalletjsonrpcapi"` 11.0.0), `walletinfo`,
    `getblockhash`, `getblockcount`, `syncstatus`, `getbalance`,
    `createnewaccount`, `renameaccount`, `listaccounts`, `getnewaddress`,
    `validateaddress`, `signmessage`, `verifymessage`, `sendtoaddress`,
    `sendmany`, `gettransaction`, `listunspent`, `getmasterpubkey`,
    `debuglevel`, `walletlock`, and `stop` with **100% balance and 31-UTXO
    equality** against Go `dcrwallet 54b85b33`.
  - Live `backupwallet` + `purse-backup verify` + `purse-backup restore`
    passed, graceful `stop` exited `0` on both daemons, and restarting
    `dcr-purse` preserved exact height 50 balances.
- **Arm B (Live `dcroxide 1587ca1` + `dcr-purse` + `dcrctl release-v2.1.7 --wallet`):**
  - Synced to height 25 (40 DCR spendable), sent 5.0 DCR via `sendtoaddress`,
    confirmed on-chain at height 28, and stopped cleanly (exit `0`).
- **Testnet3 2.06M-block wallet check:**
  - `dcr-purse --testnet --offline` opened a copy of the synced 2,061,834-block
    Phase 6 testnet3 store (`rust.redb`, 1.09 GiB) and served
    `dcrctl release-v2.1.7 --testnet --wallet getbestblock` / `getbalance` /
    `stop` identically to Go `dcrwallet 54b85b33` (`go.db`, 2.16 GiB).

## 5. ADR-0014 Phase 8 benchmark (`open to RPC ready`) and 4-platform CI

- **Dedicated quiet `machine d1` run of record (2026-12-07, `1f62453`, 5
  alternating processes per side, `taskset -c 12-15`, `top` 99.1% idle at
  start, 100% `CHECK` equality; [bench-ledger.md](bench-ledger.md),
  [ADR-0014](adr/0014-performance.md)):**
  - `open.simnet_fresh`: Go `12.10 ms` (`12.01–14.40 ms`) vs Rust `5.35 ms`
    (`5.22–5.39 ms`) — **`0.442×`** (**2.26× faster**, criterion `≤ 1.00×`
    **met**); `RssAnon` `1,160 KiB` vs `8,712 KiB` (**`0.133×`**); `VmHWM`
    `11,800 KiB` vs `29,848 KiB` (**`0.395×`**).
  - `open.testnet3_2m` (2,061,834 blocks, `go.db` 2.16 GiB vs `rust.redb`
    1.09 GiB, `N = 2^18, r = 8` scrypt): Go `392.74 ms` (`391.88–394.26 ms`) vs
    Rust `272.46 ms` (`272.34–272.78 ms`) — **`0.694×`** (**1.44× faster**,
    criterion `≤ 1.00×` **met**); post-scrypt `RssAnon` `1,340 KiB` vs
    `11,720 KiB` (**`0.114×`**); `VmHWM` `270,008 KiB` vs `289,548 KiB`
    (**`0.933×`**).
- **4-platform CI verification:** GitHub Actions CI run `47761333635` at
  `1f62453` passed **15/15 jobs**, including `test (ubuntu-latest)`,
  `test (ubuntu-24.04-arm)`, `test (macos-latest)`, `test (windows-latest)`
  (verifying `oracle_config` 80-col Windows help parity, `dcr-purse`
  `daemon_e2e`, and ADR-0018 Open point 7 `purse-backup` live backup/verify/
  restore under Windows mandatory locking), `test (overflow checks off)`,
  `rustfmt + clippy`, `cargo doc (-D warnings)`, `cargo-deny`, `tools/oracle`,
  `tools/pinmove`, `FLINT differential`, `mixsolver speed gate`, `bench-gate`,
  `constant-time` disassembly, and `fuzz smoke`.

## 6. Carried to later phases

- **Phase 9 (Staking & VSP):** `--enablevoting`, `--enableticketbuyer`,
  `--vsp.url`, `--vsp.sync`, ticket buyer loop, and VSP client startup wiring.
- **Phase 10 (SPV):** `--spv` mode and `spvLoop` wiring.
- **Phase 11 (Mixing):** `--mixing` / `--mixchange` wiring and in-process
  `purse-mixsolver` integration.
- **Phase 12 (gRPC & Decrediton):** gRPC server listeners, Decrediton launcher
  reading, and ADR-0005 item 10 `dcrwallet` compatibility alias addendum
  (OQ8 (a)).
- **Phase 13 (Hardening & 1.0):** `cmd/treasurykey` and `cmd/repaircfilters`
  subtools in `crates/purse-tools` (OQ9 (a)), plus multi-month paired mainnet
  soak.
- **Asynchronous background soak (OQ10 (a)):** Multi-week paired testnet3
  daemon soak runs asynchronously in the background without blocking Phase 9
  entry.
