# dcr-purse

A from-scratch Rust implementation of the Decred wallet daemon, built as a
drop-in replacement for [dcrwallet](https://github.com/decred/dcrwallet),
including SPV, StakeShuffle mixing and staking.

Parity target: **dcrwallet v2.2**, which upstream has not yet released: until
it is tagged, the pin follows dcrwallet master, now **`54b85b33`** (version
2.2.0-pre) — JSON-RPC API 11.0.0, gRPC API 10.0.0.
dcrwallet's behaviour at the pinned commit is the specification. The plan is
in [dcr-purse-project-brief.md](docs/dcr-purse-project-brief.md), the 25
specifications it rests on are in [docs/specs](docs/specs/README.md),
[PARITY.md](docs/PARITY.md) maps every dcrwallet package to its crate and
status, [QUIRKS.md](docs/QUIRKS.md) lists the upstream behaviours that are
reproduced or deliberately not, [bench-ledger.md](docs/bench-ledger.md)
records the performance measurements, and [UPSTREAM.md](docs/UPSTREAM.md)
holds dated notes on what dcrwallet has done past the pin.

**Status: pre-release — Phases 0–12 formally closed and all Phase 13 hardening, audit-prep, reproducible release, and benchmark slices (Milestones M1–M8 engineering) complete with 16/16 4-platform CI green (`48410344731` at `3d46220`); awaiting multi-month paired mainnet soak, optional external audit, and upstream `dcrwallet v2.2.0` release (do not hold mainnet funds).**
The `dcr-purse` wallet daemon binary, JSON-RPC 11.0.0 server, gRPC 10.0.0
server (all 11 services & 88 RPCs, Decrediton `release-v2.1.7` pipe IPC &
`dcrwallet` compatibility alias), RPC-mode chain sync, SPV P2P sync (`--spv`),
StakeShuffle mixing (`--mixing`, `--mixchange`, in-process `purse-mixsolver`),
staking/voting/VSP/ticketbuyer stack, configuration/CLI/logging/IPC/prompt/loader
stack, standalone `purse-backup`/`treasurykey`/`repaircfilters` tools,
20 Layer 5 ASan fuzz targets, pure-Rust reproducible release builds
(`tools/repro-build.sh`, [SECURITY.md](SECURITY.md)), internal W1/W2 security
audit & 12/12 mutation sweep ([SECURITY-AUDIT-PREP.md](docs/SECURITY-AUDIT-PREP.md)),
paired mainnet soak comparator (`tools/soak-mainnet/`), and consolidated
Phase 13 ADR-0014 measurements ([PHASE13-EXIT.md](docs/PHASE13-EXIT.md)) are
complete and interoperating live with `dcrd`, `dcroxide`, `dcrctl --wallet`,
`vspd`, unmodified Go `dcrwallet`, `@grpc/grpc-js@1.13.6` (Decrediton
`release-v2.1.7` client stack), and public `testnet3` SPV peers.
Phase 0 (the oracle rig and decisions D1 to D10) was closed on
2026-11-22 ([PHASE0-EXIT.md](docs/PHASE0-EXIT.md)), and Phases 1 and 2
on 2026-11-21 ([PHASE1-EXIT.md](docs/PHASE1-EXIT.md),
[PHASE2-EXIT.md](docs/PHASE2-EXIT.md)); each record lists what it leaves
to later phases. Phase 0's closing followed the project owner's
decisions of 2026-11-22 on the last open points of D1 to D10, among them
ADR-0019's FB1 to FB13 and ADR-0013's remaining open points, and a rule
that questions arising later in working out ADR-0019 are settled in the
phase that implements it. Phase 3 was closed on 2026-11-29, on the
terms of its exit record ([PHASE3-EXIT.md](docs/PHASE3-EXIT.md)), which
places the items it left open in Phases 4, 5 and 13. Phase 4, transaction construction and signing, was closed on 2026-12-05 on
the terms of its exit record ([PHASE4-EXIT.md](docs/PHASE4-EXIT.md), CI run
`47481683786` at `ab69c4d`), carrying the deferred items listed in section 8
to Phases 5 to 13; the Phase 4 questions and slice ledger are in
[PHASE4-QUESTIONS.md](docs/PHASE4-QUESTIONS.md). Phase 5 (chain processing
and wallet core) was closed on 2026-12-06 on the terms of its exit record
([PHASE5-EXIT.md](docs/PHASE5-EXIT.md), CI run `47606249777` at `6eeb505`,
`purse-chain` promoted to `pinned`; [PHASE5-QUESTIONS.md](docs/PHASE5-QUESTIONS.md)).
Phase 6 (RPC-mode sync — milestone M2) was closed on 2026-12-06 on the
terms of its exit record ([PHASE6-EXIT.md](docs/PHASE6-EXIT.md), CI run
`47626470337` at `7342c97`, live simnet M2 against both `dcrd
release-v2.1.7` and `dcroxide 1587ca1`, live testnet3 M2 account-by-account
against Go `dcrwallet 54b85b33`, ADR-0014 Phase 6 run of record met, and
`purse-wsrpc`, `purse-dcrd-client`, and `purse-rpcsync` promoted to
`pinned`; [PHASE6-QUESTIONS.md](docs/PHASE6-QUESTIONS.md)). Phase 7 (JSON-RPC server) was closed on 2026-12-07 on the terms of its exit
record ([PHASE7-EXIT.md](docs/PHASE7-EXIT.md), 4-platform CI runs
`47732982630` and `47734328425` plus `d9a5565`, `3,498` 18-shape JSON-RPC
responses + 67 live `dcrctl release-v2.1.7` commands & simnet passthrough
against `dcrd release-v2.1.7` and `dcroxide 1587ca1`, ADR-0014 Phase 7 run of
record met across all 48 metrics at `0.243×` peak anonymous RSS,
`jsonrpc_parse` fuzz target, and `purse-rpctypes` and `purse-jsonrpc` promoted
to `pinned`; [PHASE7-QUESTIONS.md](docs/PHASE7-QUESTIONS.md)). Phase 8 (daemon assembly — milestone M3) was closed on 2026-12-07 on the terms
of its exit record ([PHASE8-EXIT.md](docs/PHASE8-EXIT.md),
[PHASE8-QUESTIONS.md](docs/PHASE8-QUESTIONS.md)): 15/15 4-platform CI run
`47761333635` at `1f62453` green (including Windows `oracle_config` 80-col
help parity and ADR-0018 Open point 7 live `purse-backup` verify/restore),
live `dcrctl release-v2.1.7 --wallet` + paired-daemon simnet/testnet3
acceptance passed, ADR-0014 Phase 8 `open to RPC ready` run of record met on
quiet `machine d1` (`0.442×` on fresh simnet, `0.694×` on 2.06M-block
testnet3, recorded in `04eef88`), and `purse-config` promoted to `pinned`. Phase 9 (staking & VSP — milestone M4) was closed on 2026-12-08 on the terms
of its exit record ([PHASE9-EXIT.md](docs/PHASE9-EXIT.md),
[PHASE9-QUESTIONS.md](docs/PHASE9-QUESTIONS.md)): 15/15 4-platform CI run
`48007511180` at `5f08977` green, live Milestone M4 simnet acceptance passed
against `dcrd release-v2.1.7`, `vspd release-v1.5.0`, and Go `dcrwallet
54b85b33` (`295/295` votes 100% byte-equal across 59 StakeValidation blocks
including agenda & live `tspend` voting, solo and live-`vspd` ticket purchases,
`--vsp.sync` recovery, and scripted VSP request-sequence / `ErrFeeExpired`
parity), and `purse-vsp` and `purse-ticketbuyer` promoted to `pinned`. Phase 10 (SPV — milestone M5) was closed on 2026-12-08 on the terms of its exit record ([PHASE10-EXIT.md](docs/PHASE10-EXIT.md), [PHASE10-QUESTIONS.md](docs/PHASE10-QUESTIONS.md)): 15/15 4-platform CI run `48168290320` at `5cc4b08` green, `purse-p2p` and `purse-spv` promoted to `pinned` with `tools/oracle/cmd/spv` differentials (settling ADR-0009 Open point 3 as Option (a)), `p2p_peer` fuzz target, deterministic adversarial harness, live Milestone M5 mixed-fleet (`dcrd release-v2.1.7` + `dcroxide 1587ca1`) simnet and 2.06M-block live public `testnet3` paired acceptance (`570.5 s` vs Go `1,241.3 s`, `2.18×` faster, `wallet.redb` `1.1 GiB` vs Go `2.1 GiB`), and ADR-0014 Phase 10 quiet `machine d1` run of record met on every clause (`spv.sync` `2.71×–3.11×` faster at 20–150 ms RTT and `1.87×` faster at 50 ms + 10 Mbps/peer cap, `spv.rescan` `2.06×–4.77×` faster, peak anonymous RSS `0.401×–0.459×`, zero bans/disconnects/dropped replies across 8 live mixed nodes). Phase 11 (StakeShuffle mixing — milestone M6) was closed on 2026-12-09 on the terms of its exit record ([PHASE11-EXIT.md](docs/PHASE11-EXIT.md), [PHASE11-QUESTIONS.md](docs/PHASE11-QUESTIONS.md), Phase 13 OQ6 (a)): 16/16 4-platform CI run `48410344731` at `3d46220` green, `sntrup4591761`, `purse-mixsolver`, and `purse-mixclient` promoted to `pinned`, `tools/oracle/cmd/mixing` & `tools/oracle/cmd/mixinterop` differentials + direct cross-language Go/Rust honest and CT/SR/DC/CM disruption interop (`25/25`), desktop ASan fuzz soaks (`sntrup_decapsulate` & `mix_msg`, 0 crashes), full `purse-wallet` / `purse-ticketbuyer` / `purse-jsonrpc` / `purse-rpcsync` / `purse-spv` / `dcr-purse` wiring (with empirical OQ5 (a) `Q16` `OP_SSTXCHANGE` filter), and live Milestone M6 mixed-fleet simnet acceptance (`dcrd release-v2.1.7`, `dcroxide 1587ca1`, unmodified Go `dcrwallet 54b85b33`, and `dcr-purse` across RPC + SPV `mixaccount` and mixed `purchaseticket`); live public `testnet3` 3-minute-epoch mixing harness is compiled and ready pending tDCR funding. Phase 12 (gRPC 10.0.0 & Decrediton — milestone M7) was closed on 2026-12-09 on the terms of its exit record ([PHASE12-EXIT.md](docs/PHASE12-EXIT.md), [PHASE12-QUESTIONS.md](docs/PHASE12-QUESTIONS.md), Phase 13 OQ6 (a)): 16/16 4-platform CI run `48410344731` at `3d46220` green, `purse-walletrpc` and `purse-grpc` promoted to `pinned`, all 11 services and 88 RPCs over confined `tokio`/`hyper`/`tonic` + 4-curve `dcroxide-gotls` mTLS, live 11-service Go `dcrwallet 54b85b33` simnet differential, automated `@grpc/grpc-js@1.13.6` Decrediton `release-v2.1.7` acceptance, `grpc_proto` ASan fuzz soak (`8,235,746` runs, 0 crashes), and ADR-0014 quiet `machine d1` run of record (`36/36` strictly faster than Go `0.006×–0.898×`, `0.446×` peak anonymous RSS).

## What "drop-in" means

Everything outside the process matches dcrwallet: the network (a dcrd
JSON-RPC client, an SPV peer at protocol 11, a VSP client, a mixing peer),
both RPC APIs with their exact results and error text, the command line and
the configuration options. The same seed gives the same keys and addresses
and, once the wallet has synced, the same balances and history. dcr-purse
runs under its own name, with its own data directory (`~/.dcr-purse` on Unix),
configuration file (`dcr-purse.conf`) and log (`dcr-purse.log`), and names
itself to peers in its P2P user agent (`/dcrwire:1.0.0/dcr-purse:0.1.0/`),
while the JSON-RPC `version` reply keeps dcrwallet's `dcrwallet` key
([ADR-0005](docs/adr/0005-name-data-directory-and-import-front-end.md)).

The database is the exception. dcr-purse keeps its own format (project
owner, 2026-11-14) and neither opens nor imports dcrwallet's `wallet.db`
(2026-11-18, ADR-0013). A wallet is created new or restored from its seed;
a restore runs account and address discovery and a rescan, as dcrwallet's
does, which takes time. Everything not derived from the seed is not
recovered, and must be re-entered by hand if wanted: imported private keys,
scripts and extended public keys; voting accounts; account names (accounts
are rediscovered by number); per-account passphrases; mixed-account
configuration; agenda, tspend and treasury-key voting preferences; VSP
ticket records and fee-payment state; unmined and unpublished transactions;
outpoint locks; the last-returned address counters as dcrwallet keeps them,
so an address handed out but never paid can be handed out again; and the
birthday, unless one is given at the restore prompt, so that the rescan
starts from genesis (the last two added on 2026-11-22, ADR-0013 Open point
8). A user who no longer has the seed cannot move to dcr-purse,
and coins beyond the discovery gap limit are found only once it is raised.
Under Decrediton, the wallet is created or restored through Decrediton's
own flow. ADR-0013 records the decision and these costs. The store is
also to keep the committed filters the wallet fetches only from the
wallet's birthday on, where dcrwallet keeps one for every block, which
makes a new wallet's file smaller by an amount not yet measured (project
owner, 2026-11-21; ADR-0019); this is not implemented yet. Under the
rules decided on 2026-11-22, a rescan or discovery in SPV mode that
starts below the birthday fetches from peers the filters the store does
not hold, about a million on mainnet for a rescan from height 0, at a
cost not yet measured.

## What exists

| Crate | Ports | State |
|---|---|---|
| `purse-errors` | dcrwallet `errors`: kinds, the Op/Kind/Err model, the rendering that reaches RPC clients | implemented, differential against Go |
| `purse-seed` | `pgpwordlist`, `walletseed`: PGP word list mnemonics, hex and mnemonic seed input, seed generation | implemented, differential against Go |
| `purse-hdkeychain` | dcrd `hdkeychain` v3.1.3: extended keys with Decred's stored-stripped hardened derivation | implemented, differential against Go |
| `purse-boltread` | the read path of bbolt v1.3.12: a read-only, `mmap`-free reader of the format of dcrwallet's `wallet.db`, hardened against corrupt files. A test utility only, not shipped in the wallet and no longer the foundation of an importer: tests use it to read databases that dcrwallet wrote. The owner may later remove it (ADR-0013 Open point 2) | implemented, differential against Go |
| `purse-snacl` | dcrwallet `snacl` and `kdf`: scrypt and secretbox key sealing, Argon2id and XChaCha20-Poly1305 for account passphrases | implemented, differential against Go |
| `purse-dcrutil` | dcrd `dcrutil` v4.0.3: `Amount` with Go's float conversion, WIF, transaction sorting | implemented, differential against Go |
| `purse-txrules` | dcrwallet `wallet/txsizes` and `wallet/txrules`: worst-case transaction sizes, the relay fee, dust, output checks, the high-fee guard and the VSP fee | implemented, differential against Go |
| `purse-txauthor` | dcrwallet `wallet/txauthor`: the fee, input and change loop over abstract input and change sources, change-position randomization drawn through dcroxide's generator (process-wide, or a caller's seeded `Prng`), and the input-signing loop | implemented, differential against Go |
| `purse-mixsolver` | the StakeShuffle root solver over F = 2¹²⁷ − 1, in place of dcrwallet's external `csppsolver` | **pinned** (2026-12-09, [PHASE11-EXIT.md](docs/PHASE11-EXIT.md), 16/16 4-platform CI run `48410344731` green): differential against the FLINT-backed reference, CI speed-gated, and verified solving FP for non-solving Go peers |
| `sntrup4591761` | `companyzero/sntrup4591761`: the Streamlined NTRU Prime 4591^761 KEM of the mixing key exchange, byte-compatible down to the randomness it draws | **pinned** (2026-12-09, [PHASE11-EXIT.md](docs/PHASE11-EXIT.md), 16/16 4-platform CI run `48410344731` green): differential against Go, desktop ASan fuzz-soaked (`0` crashes); 13 to 44 times faster than Go, constant time |
| `purse-mixclient` | dcrd `mixing/mixclient` v0.7.5 + `mixing/keyagreement` + blocking `MixPool` wrapper over `dcroxide-mixing` | **pinned** (2026-12-09, [PHASE11-EXIT.md](docs/PHASE11-EXIT.md), 16/16 4-platform CI run `48410344731` green): Go oracle differential (`tools/oracle/cmd/mixing`), direct Go/Rust cross-language honest & CT/SR/DC/CM disruption interop (`tools/oracle/cmd/mixinterop`), `mix_msg` ASan fuzz soak (`362,582` runs, `0` crashes), and live Milestone M6 mixed-fleet simnet acceptance |
| `purse-store` | the wallet's own store on redb 5 in place of `walletdb` and bbolt (ADR-0003): every table of the schema with documented encodings, main-chain headers and filters keyed by height and detached ones by hash, typed transactions, bbolt-ordered cursors, schema versioning and migrations, relaxed durability confined to initial sync | Phase 2 closed by the project owner on 2026-11-21, its five exit clauses held ([PHASE2-EXIT.md](docs/PHASE2-EXIT.md); what it lists as left carried to later phases): cursors conform to bbolt through the oracle; a power cut at every storage operation, a model-based property test and a migration cut at every write pass (brief Phase 2's exit tests); the multisig, VSP, agenda and treasury records (spec 05's aux buckets) have their tables and typed operations; the VSP, agenda and treasury records are checked against dcrwallet's udb through the `oprunner` oracle, the multisig records only for the one order a client sees, against bbolt through `boltcursor` (their udb differential is `purse-udb`'s, since Phase 3); voting accounts and imported keys and scripts are rows of the existing tables; the backup of ADR-0018 is built as library functions (snapshot copy, backup record, publication through `.partial/`, a verify path that never trusts the file), files created owner-only on Unix as dcrwallet's are, tested with a power cut at every storage operation of a backup, a killed verify and damaged and foreign files; its JSON-RPC method and tool come in Phases 7 and 8; measured against dcrwallet's udb on the same wallet (100,075 transactions), with the transaction-store rows written by the test until Phase 3: balances 36,800 to 102,500 times faster, ranges over blocks 1.86 to 2.05 times, address and account lookups 1.8 to 4.0 times, commits 1.6 to 1.9 times, on a shared desktop ([bench-ledger.md](docs/bench-ledger.md), 2026-11-20); on the dedicated machine on 2026-11-26, ADR-0014's row for Phases 2 and 3 met on every clause (33,966x on a balance and 1.82x on a range query at their lowest, no figure slower than Go), with input selection timed through the transaction store and the other figures still on the test's own rows (bench-ledger.md, 2026-11-26); measured again on the dedicated machine on 2026-11-29 through `purse-udb`'s transaction store over a workload with stake, unmined and reorganisation operations (ADR-0003 M3), the row met on every clause (17,733x on a balance and 1.58x on a range query at their lowest, none of 27 figures slower than Go; bench-ledger.md, 2026-11-29); the store's file name is `wallet.redb` (project owner, 2026-11-21) |
| `purse-udb` | dcrwallet `wallet/udb` over `purse-store`: the address manager and the transaction store, plus the Rust producer of the logical export (ADR-0001) | pinned for the address manager and the transaction store logic (2026-11-29, on [PHASE3-EXIT.md](docs/PHASE3-EXIT.md)'s citation of a green CI run on the four platforms; ported, decided by the project owner on 2026-11-28); the VSP, treasury and agenda records and wallet creation (`initialize`, `initialize_watch_only`) ported. Every `Manager` and `Store` method of dcrwallet's `wallet/udb` at the pin is called by the operation-script differential against Go on all four networks (results and masked exports; the divergences recorded in `docs/PARITY.md` pinned on both sides), with frozen vectors, the portable upstream tests, property tests and a fuzz target; wallets Rust and Go create from the same seed and passphrases have equal exports; the wallet shapes of the brief's Phase 3 exit are built on both sides with a `udb`-level sweep |
| `purse-chain` | dcrwallet `validate`, `deployments`, `wallet/checkpoints.go`, `wallet/sidechains.go`, and `wallet/difficulty.go`: DCP0005 merkle roots and cfilter v2 commitments, hardcoded and RPC deployments (`DCP0001`–`DCP0003`, `DCP0010`, `DCP0012`), network checkpoints, deterministic sidechain forest/tree evaluation, and BLAKE256 EMA / BLAKE3 ASERT PoW + DCP0001 PoS stake difficulty validation | **pinned** (2026-12-06, [PHASE5-EXIT.md](docs/PHASE5-EXIT.md), 4-platform CI run `47606249777` green): upstream `TestPruneChainFromSRT` ported; live Go oracle differentials (`tools/oracle/cmd/chain`) across `simnet`, `regnet`, `mainnet`, and `testnet3` including EMA-to-ASERT transition and BLAKE3 PoW checks |
| `purse-wallet` | dcrwallet `wallet` (Phases 4, 5, 9, and 11): the wallet skeleton over `purse-udb` (creation, opening, configuration), passphrase lock state, relay fee, outpoint locks, `NetworkBackend` trait (offline & scripted), address buffers and gap policies, input selection, transaction and message signing, transaction creation/sends/multisig/consolidation/splits, solo, VSP, and StakeShuffle-mixed ticket purchasing (`make_ticket`, `purchase_tickets`, `mixed_split`), live voting & revocations (`create_unsigned_vote`, `sign_vote`, `vote_on_owned_tickets`, `revoke_owned_tickets`), VSP client/ticket/fee-payment state machine, StakeShuffle mixing (`Wallet::run`, `MixOutput`, `MixAccount` with OQ5 (a) `Q16` `OP_SSTXCHANGE` filter, `PossibleCoinJoin`, `GetCoinjoinTxsSumbByAcct`), accounts and policies, 18-shape wallet query surface, `NotificationServer` (ADR-0015 bounded queues), chain processing (`ChainSwitch`, mined `AddTransaction`), rescan (ADR-0019 below-birthday on-demand fetch), and account/address discovery (exists-address & cfilter with ADR-0014 R1–R3 fast GCS v2 matching) | ported (Phases 4, 5, 9, and 11 complete): upstream `TestLocking`, `TestAccountIndexes`, `TestCoinbaseMatured`, `TestTicketMatured`, `TestTicketExpired`, `mockNetwork`, `TestAddresses` (wallet level), `TestVotingXprivFromSeed`, `TestSetBirthStateAndScan`, `TestReorg`, and `TestDiscoveryCursorPos` ported; 4-network Go oracle differentials, staking/voting & mixing oracles (`tools/oracle/cmd/{staking,mixing}`), mock-VSP state-machine suite, 20-block simnet reorg/tickets/votes/revocations replay, 8-case same-seed restore matrix, and 18-shape query sweep green |
| `purse-vsp` | `vspd/client/v4` v4.0.2 & `vspd/types/v3` v3.0.0: pure-Rust HTTP/1.1 + `rustls`/`dcroxide-tlscrypto`/`webpki-roots` + `flate2` gzip VSP client over `DialFn`, `dcroxide_tlscrypto::verify::ED25519` response verification, cancellable connect/read timeouts, and `votingkey` trace redaction | **pinned** (2026-12-08, [PHASE9-EXIT.md](docs/PHASE9-EXIT.md), 15/15 4-platform CI run `48007511180` green): upstream `vspd/client/v4` tests ported, Go oracle differential (`tools/oracle/cmd/staking`) including Ed25519 edge cases, and live `vspd release-v1.5.0` Milestone M4 simnet acceptance |
| `purse-ticketbuyer` | dcrwallet `ticketbuyer`: automated ticket buyer loop (`Config`, `TB::run`, window arithmetic, balance-to-maintain, concurrent/cancelled purchases, `mix_change` dispatching `Wallet::mix_account`, `TKBY` logging, shutdown-bound `Ctx`) | **pinned** (2026-12-08, [PHASE9-EXIT.md](docs/PHASE9-EXIT.md), 15/15 4-platform CI run `48007511180` green; `mix_change` wired in Phase 11): window arithmetic verified differentially against Go (`tools/oracle/cmd/staking`) |
| `purse-wsrpc` | `jrick/wsrpc` v2.3.8 + websocket client: pure-Rust RFC 6455 WebSocket + JSON-RPC 2.0 multiplexing client over `rustls` + `dcroxide-tlscrypto` + `dcroxide-gotls` (P-521 pinned `dcrd` cert + mTLS, Basic auth, pluggable `Dial`, 4096-byte masked fragmentation, priority control frames, coalesced pipelined writes, ordered notification worker, optional pong deadline) | **pinned** (2026-12-06, [PHASE6-EXIT.md](docs/PHASE6-EXIT.md), 4-platform CI run `47626470337` green): differential against Go (`tools/oracle/cmd/wsrpc`) including P-521/mTLS interop |
| `purse-dcrd-client` | dcrwallet `rpc/client/dcrd`: `Caller` trait with pipelined `call_batch_raw`, all 25 typed `dcrd` RPC wrappers, custom JSON/hex codecs, all 5 notification decoders (`WinningTickets`, `BlockConnected`, `RelevantTxAccepted`, `TSpend`, `MixMessage`), upstream `json_test.go` ported verbatim | **pinned** (2026-12-06, [PHASE6-EXIT.md](docs/PHASE6-EXIT.md), 4-platform CI run `47626470337` green): differential and WebSocket interop against Go (`tools/oracle/cmd/dcrdclient`) |
| `purse-rpcsync` | dcrwallet `chain`: `Syncer`, `RpcOptions`, `Callbacks`, `semver_compatible` (upstream `semver_test.go`), `wait_rpc_sync`, `get_headers` (pipelined `getcfilterv2` + ADR-0019 FB1/FB11/FB13 below-birthday filter skip), `get_missing_headers`, all 5 notification handlers with live `WalletVotingHook` and OQ9 (a) `MixingHook`, `NetworkBackend` + capability traits, zero-thread `WrapContext`, and `rpc_sync_loop` | **pinned** (2026-12-06, [PHASE6-EXIT.md](docs/PHASE6-EXIT.md), 4-platform CI run `47626470337` green; `WalletVotingHook` wired in Phase 9): mock-`dcrd` 4-platform CI suite + live Milestone M2 simnet acceptance against both `dcrd release-v2.1.7` and `dcroxide 1587ca1` + live testnet3 account-by-account acceptance against Go `dcrwallet 54b85b33` + live Milestone M4 voting acceptance green |
| `purse-p2p` | dcrwallet `p2p` and `lru`: protocol-11 `LocalPeer` / `RemotePeer` handshake and OS-threaded reader/writer/trickler/pinger, `lru::Cache` (`limit+1`), `AddrBook` over `dcroxide-addrmgr` with IPv4/IPv6 filter and restart persistence, `DynamicBanScore`, `chaincfg v3.3.0` HTTPS seeders over `DialFn` + `rustls`/`dcroxide-tlscrypto`/`webpki-roots`/`flate2`, full tx + mix wire plumbing, and `p2p_peer` fuzz target | **pinned** (2026-12-08, [PHASE10-EXIT.md](docs/PHASE10-EXIT.md), 15/15 4-platform CI run `48168290320` green): differential against `tools/oracle/cmd/spv` (`addrmgr v3.0.0`, bidirectional `peers.json` interop settling ADR-0009 Open point 3 as Option (a), `chaincfg v3.3.0` seeders, `DynamicBanScore`, `lru.Cache`, protocol-11 `MsgVersion` bytes) |
| `purse-spv` | dcrwallet `spv`: `Syncer` implementing `NetworkBackend`, ADR-0014 pipeline (`S1–S6`, `S10`, `S12`, `S13`, `S15` + ADR-0019 `FB1`/`FB2`/`FB11–13`, `R3–R8`), `getinitstate` tspend validation, `inv`/`getdata` relay, `sendheaders` announcement & reorg handling, and `MixingHook` seam | **pinned** (2026-12-08, [PHASE10-EXIT.md](docs/PHASE10-EXIT.md), 15/15 4-platform CI run `48168290320` green): deterministic adversarial fake-peer harness, live Milestone M5 mixed-fleet simnet + 2.06M-block live public `testnet3` paired acceptance against Go `dcrwallet 54b85b33`, and ADR-0014 Phase 10 quiet `machine d1` run of record (`2.71×–3.11×` faster at 20–150 ms RTT, `1.87×` at 50 ms + 10 Mbps/peer cap, `0.401×–0.459×` peak anonymous RSS, zero bans/disconnects/dropped replies across 8 live mixed nodes) |
| `purse-rpctypes` | dcrwallet `rpc/jsonrpc/types` and `internal/rpchelp`: all 104 Go command descriptors (85 wallet + 18 shared `dcrd` via `dcroxide-rpctypes` + `authenticate`), all 35 wallet result descriptors, ADR-0018 `backupwallet` (`noHelp`), and `en_US` help descriptions over `dcroxide-dcrjson` (zero `serde`) | **pinned** (2026-12-07, [PHASE7-EXIT.md](docs/PHASE7-EXIT.md), 4-platform CI run `47734328425` green): upstream `TestCmds`, `TestWalletResultTypes`, and `TestMethodHelp` ported; byte-for-byte differential against Go (`tools/oracle/cmd/rpctypes`) across all 104 registrations and 103 `GenerateHelp` texts |
| `purse-jsonrpc` | dcrwallet `internal/rpc/jsonrpc`: pure-Rust HTTP/1.1 POST + RFC 6455 WebSocket server over `std::net` + `dcroxide-gotls` (zero `serde`), Basic & mTLS `clientcert` auth, `dcrd` passthrough, lock-free `help`, `version`, `QK-0137` timeout cancellation, ADR-0018 `backupwallet`, all 104 registered wallet handlers (live staking/VSP wired in Phase 9; live `mixaccount`/`mixoutput`/`getcoinjoinsbyacct` and mixed `purchaseticket` wired in Phase 11), and `jsonrpc_parse` fuzz target | **pinned** (2026-12-07, [PHASE7-EXIT.md](docs/PHASE7-EXIT.md), 4-platform CI run `47734328425` green + `d9a5565`; updated Phases 9 & 11): raw-byte Go golden-capture differential (`tools/oracle/cmd/jsonrpc`), 18-shape `3,498`-query + funded sweep, live `dcrctl release-v2.1.7` 67-command sweep + simnet passthrough against `dcrd release-v2.1.7` and `dcroxide 1587ca1`, and ADR-0014 Phase 7 concurrency run of record (48/48 metrics met, `0.243×` peak anonymous RSS) |
| `purse-walletrpc` | dcrwallet `rpc/walletrpc` & `rpc/api.proto`: vendored `api.proto` byte-for-byte from `dcrwallet 54b85b33`, checked-in `prost`/`tonic` generated types & service traits (no `protoc` needed), and `grpc_proto` fuzz target | **pinned** (2026-12-09, [PHASE12-EXIT.md](docs/PHASE12-EXIT.md), 16/16 4-platform CI run `48410344731` green): wire-byte differential against Go (`tools/oracle/cmd/grpc`) pinning `BlockDetails` field order `1..6` |
| `purse-grpc` | dcrwallet `internal/rpc/rpcserver` (gRPC 10.0.0): all 11 `walletrpc` services & 88 RPCs over confined `tokio` + `hyper`/`h2` + `tonic` (ADR-0004), `dcroxide-gotls` 4-curve mTLS, `GrpcParityService` wire-parity layer, ADR-0008 blocking bridge with drop-guard `Ctx`, ADR-0015 bounded notification streams (`ResourceExhausted` on overflow), and OQ3/OQ4 loader & proxy fixes | **pinned** (2026-12-09, [PHASE12-EXIT.md](docs/PHASE12-EXIT.md), 16/16 4-platform CI run `48410344731` green): full unit/integration suites (`transport_and_errors`, `spec20_services`, `spec19_wallet_service`), live 11-service Go `dcrwallet 54b85b33` simnet differential (`m7_grpc_diff`), automated `@grpc/grpc-js@1.13.6` Decrediton `release-v2.1.7` M7 acceptance, and ADR-0014 `grpc.*` concurrency run of record (`36/36` strictly faster than Go) |
| `purse-config` | dcrwallet `config.go`, `internal/cfgutil`, `internal/netparams`, `version`, SOCKS5/Tor dialer, and TLS certificate generation: go-flags v1.5.0 parser & POSIX/Windows help renderer, all 81 options, 39-step `load_config` pipeline, 13-subsystem `--debuglevel`, SOCKS5 + Tor stream isolation/circuit pool, and 4-curve server + `--issueclientcert` cert generation | **pinned** (2026-12-07, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md), 4-platform CI run `47761333635` green): differential against verbatim pinned `dcrwallet 54b85b33` `config.go` (`tools/oracle/cmd/config`) across 80+ CLI/INI/39-step cases and byte-exact 80-column `-h`/`--help` on POSIX and Windows |
| `purse-logging` | dcrwallet `log.go`, `internal/loggers`: 13-subsystem `slog` v1.2.0 logger, `LOGFLAGS` (`UTC`, `nodatetime`), Unix TZif / Windows timezone offset, and pure-Rust gzip `logrotate` | ported (Phase 8, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md)) |
| `purse-ipc` | dcrwallet `ipc.go`: v1 parent/child `--pipetx`/`--piperx` protocol (`jsonrpclistener`, `grpclistener`, `issuedclientcertificate`) with unsafe-free inherited fd/handle adoption | ported (Phase 8, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md)): real OS pipe roundtrips |
| `purse-prompt` | dcrwallet `internal/prompt` & `promptHDPublicKey`: injectable `PromptIo` with safe Unix `rustix::termios` `Drop` echo-restore guard and Windows `readpass`, fixing quirk 14 non-terminal EOF spin | ported (Phase 8, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md)): scripted `--create` and `--createwatchingonly` transcripts byte-for-byte identical to Go `dcrwallet 54b85b33` |
| `purse-loader` | dcrwallet `internal/loader` & `walletsetup.go`: `Loader` over `wallet.redb` (forwarding `mix_split_limit` in `create_new_wallet`, fixing quirk 36) and `--create`/`--createwatchingonly`/`--createtemp` wizards | ported (Phase 8, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md)) |
| `dcr-purse` | dcrwallet `main` daemon (`dcrwallet.go`, `rpcserver.go`, `signal*.go`): full daemon binary assembling Phases 1–12 with `sample-dcr-purse.conf`, Unix/Windows signals, pipe IPC (`jsonrpclistener`, `grpclistener`, `issuedclientcertificate`), TLS/mTLS JSON-RPC 11.0.0 and gRPC 10.0.0 (all 11 services & 88 RPCs, `--nolegacyrpc`, ADR-0005 item-10 `dcrwallet` alias), `dcrd`/`dcroxide` RPC sync, SPV P2P sync (`--spv`, `--spvconnect`, `--spvdisablerelaytx`), StakeShuffle mixing (`--mixing`, `--mixchange`, `--mixedaccount`, `--changeaccount`, `--ticketsplitaccount`, `--mixsplitlimit`), live voting (`--enablevoting`), automated ticket buyer (`--enableticketbuyer`), and VSP integration (`--vsp.*`, `--vsp.sync`) | ported (Phases 8–12, [PHASE8-EXIT.md](docs/PHASE8-EXIT.md), [PHASE9-EXIT.md](docs/PHASE9-EXIT.md), [PHASE10-EXIT.md](docs/PHASE10-EXIT.md), [PHASE11-EXIT.md](docs/PHASE11-EXIT.md), [PHASE12-EXIT.md](docs/PHASE12-EXIT.md)): live Milestone M3 (`dcrctl`), M4 (`vspd`), M5 (`--spv` mixed-fleet simnet + live public `testnet3`), M6 (mixed-fleet simnet RPC+SPV CoinShuffle++ + live `Q16` proof), and M7 (live 11-service Go `dcrwallet 54b85b33` gRPC differential + automated `@grpc/grpc-js@1.13.6` Decrediton `release-v2.1.7` flow) acceptance passed |
| `purse-tools` | standalone offline maintenance tools: `purse-backup` (`verify <file>` and `restore <file>` per ADR-0018 item 5), `treasurykey` (Spec 22 §5.11 Schnorr WIF keygen), and `repaircfilters` (Spec 22 §5.9 pre-DCP0005 cfilter importer over TLS WebSocket JSON-RPC); see [BACKUP-AND-RECOVERY.md](docs/BACKUP-AND-RECOVERY.md) and [MIGRATION.md](docs/MIGRATION.md) | ported (Phase 8 & Phase 13 P1): cross-platform live backup/verify/restore test, Go frozen 4-network Schnorr WIF vectors, and live TLS WebSocket `importcfiltersv2` integration test |
| `purse-export-check` | — | the logical export's strict parser and conformance tests (ADR-0001), and the operation-script corpus run through the Go runner (ADR-0002); a test utility, also used by `purse-udb`'s tests |
| `purse-testutil` | — | the oracle harness, the version-skew checks and test helpers |
| `purse-bench` | — | the benchmark harness of [ADR-0014](docs/adr/0014-performance.md): dcr-purse's workloads against their Go counterparts (`tools/oracle/cmd/bench`) on the same inputs, alternating in one session; not shipped. Results: [bench-ledger.md](docs/bench-ledger.md). Phase 1's speed row met on every clause on the dedicated machine on 2026-11-21, and Phase 1 closed that day ([PHASE1-EXIT.md](docs/PHASE1-EXIT.md)); Phase 4's speed row (`sign.*` and `createtx.*`, through `purse-wallet` against dcrwallet's wallet package) met on every gated clause on the dedicated machine on 2026-12-04 (`sign.tx_2` 0.629×, `sign.tx_16` 0.625×; `createtx.*` 0.312×–0.738×); Phase 5's speed row (`restore.*` discovery, rescan, discovery + rescan, and peak anonymous RSS on a 50,000-block scripted chain) met on every clause on the dedicated machine on 2026-12-05 (`restore.discovery` 0.231×, `restore.rescan` 0.162×, `restore.discovery_rescan` 0.223× / 4.49× faster against ≥ 3×, peak anonymous RSS 0.961×); Phase 6's RPC-mode sync and rescan row (`rpcsync.*`) met on the dedicated machine on 2026-12-06 (`rpcsync.sync` 0.662× / 1.51× faster, `rpcsync.rescan` 0.759× / 1.32× faster, peak anonymous RSS 0.448× on 10,000 blocks from genesis; live 2.06M-block testnet3 `rpcsync.sync` 0.345× / 2.90× faster at 0.375× peak anonymous RSS); Phase 7's JSON-RPC concurrency row (`jsonrpc.*`, 1 and 8 clients over WebSocket and HTTP POST) met on every clause on the dedicated machine on 2026-12-07 (47/48 metrics strictly faster `0.011×–0.966×`, `ws1.signmessage.p50` `1.021×` against ≤ 1.15×, peak anonymous RSS `0.243×`); Phase 8's `open to RPC ready` row (`open.*`) met on every clause on the dedicated machine on 2026-12-07 (`open.simnet_fresh` `0.442×` / 2.26× faster at `0.133×` anonymous RSS, `open.testnet3_2m` `0.694×` / 1.44× faster at `0.114×` post-scrypt anonymous RSS and `0.933×` `VmHWM`); Phase 10's SPV sync & rescan row (`spv.*`, 8-peer fleet + `SpvTcpRelay` across 20/50/150 ms RTT and 50 ms + 10 Mbps/peer BW cap, plus 8 live mixed `dcrd` + `dcroxide` nodes) met on every clause on the dedicated machine on 2026-12-08 (`spv.sync` `0.322×–0.369×` / `2.71×–3.11×` faster at 20–150 ms RTT and `0.536×` / `1.87×` faster with 10 Mbps/peer cap, `spv.rescan` `0.210×–0.486×` / `2.06×–4.77×` faster, peak anonymous RSS `0.401×–0.459×`, zero bans/disconnects/dropped replies); Phase 12's gRPC 10.0.0 concurrency row (`grpc.*`, 1 and 8 concurrent clients over HTTP/2 + P-256 mTLS against verbatim Go `rpcserver`) met on every clause on the dedicated machine on 2026-12-09 (36/36 metrics strictly faster `0.006×–0.898×`, including constant-time `SignMessage` at `0.545×–0.898×` p50 and `c8.gettransactions.p99` at `0.006×` / 176× faster, peak anonymous RSS `0.446×`) |

Decred primitives (BLAKE-256, RIPEMD-160, secp256k1 through `dcroxide-dcrec`,
chain parameters, wire, txscript, the subsidy functions and, later, stake, gcs
and the rest) come from
[dcroxide](https://github.com/jzbz/dcroxide) at one pinned revision.

## How correctness is established

dcrwallet has few tests for most of what must match, so almost nothing here
is pinned by a hand-written expectation.

- **The oracle.** `tools/oracle` is a Go module pinned to dcrwallet at the
  parity commit. Each directory under its `cmd/` is a small binary that links
  dcrwallet's own packages (or the exact dependency versions it links) and
  answers requests over stdin and stdout, one JSON object per line. Rust tests
  build a binary on demand and compare their answers with Go's on generated
  inputs.
- **Frozen vectors.** Each crate also checks in vectors generated by the
  oracle, so the suite has pinned coverage without a Go toolchain. Each file
  records how it was produced.
- **Ported upstream tests**, where upstream has any.
- **Fuzzing.** `fuzz/` holds cargo-fuzz targets for the parsers.
- **Wallet state, from the store on.** dcr-purse's database and dcrwallet's
  share no format, so wallet state is compared through a logical export that
  both sides write (ADR-0001), after both have reached the
  same state by running the same operation script (ADR-0002) or by restoring the same seed against the same chain. No
  comparison imports a Go-written database.

Without Go, differential tests skip with a notice. With
`PURSE_REQUIRE_ORACLE=1`, as in CI, a missing oracle is a failure; an oracle
that is present and does not build is always a failure.

## Building and testing

The toolchain is pinned in `rust-toolchain.toml`. The oracle builds with Go
1.26 or later; where it is required, it must be built with the reference Go,
1.27.4.

```sh
cargo test --workspace
PURSE_REQUIRE_ORACLE=1 cargo test --workspace
```

Environment variables the tests read:

| Variable | Effect |
|---|---|
| `PURSE_REQUIRE_ORACLE` | a missing Go toolchain fails differential tests instead of skipping them, and so does an oracle built with any Go release but the reference one |
| `PURSE_ORACLE_DIR` | use prebuilt `purse-oracle-<name>` binaries from this directory instead of building them |
| `PURSE_TEST_CPU_QUOTA` | set to 1, `purse-snacl`'s `processor_count_is_gos` also runs its quota leg on Linux, which starts a transient scope with a CPU quota in the user's service manager (`systemd-run --user`); unset, that leg is skipped with a message (CI's test jobs set it) |
| `PURSE_TEST_SEED` | run seed for generated test inputs (decimal or `0x` hex); unset, every test uses the same fixed inputs on every run; each test mixes it with its own label, so tests with different labels start from different states; every run prints the value to set to reproduce it; a value recorded before the run seed was mixed with each test's label (2026-11-19) no longer reproduces its inputs, which the project owner accepted |
| `PURSE_HD_SEEDS` | number of random seeds in the `purse-hdkeychain` differential |
| `PURSE_ERRORS_PROGRAMS` | number of random programs in the `purse-errors` differential |
| `PURSE_SNTRUP_CASES` | multiplies the random instances of the `sntrup4591761` differential and property tests |
| `PURSE_SNTRUP_HEAVY` | runs the `sntrup4591761` differential and property tests at their optimised-build sizes in a debug build |
| `PURSE_SNTRUP_BENCH_REPS` | repetitions per round of the ignored `sntrup4591761` timing comparison against Go (`speed_against_go`, default 41) |
| `PURSE_SNTRUP_DUDECT_SAMPLES` | samples per class of the ignored `sntrup4591761` timing-independence check (`secret_independence`, default 20000) |
| `PURSE_TXRULES_SCALE` | size of the random parts of the `purse-txrules` differential corpora (default 10) |
| `PURSE_TXRULES_CASES` | multiplier of the random instances in the `purse-txrules` property tests (default 1) |
| `PURSE_TXAUTHOR_SCALE` | size of the random parts of the `purse-txauthor` differential corpora (default 10) |
| `PURSE_TXAUTHOR_CASES` | multiplier of the random instances in the `purse-txauthor` property tests (default 1) |
| `PURSE_UDB_SCRIPTS` | number of generated operation scripts in the `purse-udb` differential against Go (default 24; all four networks, simnet most often, and half of them upgraded to the SLIP0044 coin type) |
| `PURSE_UDB_CASES` | number of random wallets or generated scripts in each `purse-udb` property test (default 24) |
| `PURSE_STORE_BENCH_DIR` | directory for the files of the ignored store measurements (`purse-store`'s `tests/measure.rs`, `purse-udb`'s `tests/measure.rs`); required by them, and outside the repository |
| `PURSE_UDB_MEASURE_BLOCKS`, `PURSE_UDB_MEASURE_ROUNDS`, `PURSE_UDB_REORG_EVERY`, `PURSE_UDB_DISAPPROVAL_EVERY`, `PURSE_UDB_READER_THREADS` | chain length (default 40,000 blocks), rounds per side (default 3), reorganisation/disapproval cadence, and concurrent reader thread count (default 8 for `m3_followup_measure`) of the ignored measurement of `purse-store` against dcrwallet's udb (`purse-udb`'s `tests/measure.rs`) |
| `PURSE_REQUIRE_FLINT` | the `purse-mixsolver` comparison against the FLINT-backed reference solver fails instead of skipping when that oracle is missing; it needs FLINT installed and the oracle built with `-tags flint` into `PURSE_ORACLE_DIR` |
| `PURSE_M4_DCRD_BIN`, `PURSE_M4_DCRWALLET_BIN`, `PURSE_M4_VSPD_BIN`, `PURSE_M4_VSPADMIN_BIN`, `PURSE_M4_WORK_DIR` | paths to `dcrd`, Go `dcrwallet`, `vspd`, `vspadmin`, and a working directory outside the repository for the ignored Milestone M4 live simnet acceptance suite (`crates/dcr-purse/tests/m4_simnet.rs`) |
| `PURSE_M5_DCRD_BIN`, `PURSE_M5_DCROXIDE_BIN`, `PURSE_M5_DCRWALLET_BIN`, `PURSE_M5_WORK_DIR`, `PURSE_M5_TESTNET3_BIRTH_HEIGHT`, `PURSE_M5_TESTNET3_SEED_HEX` | paths and optional testnet3 seed/birthday for the ignored Milestone M5 live SPV acceptance suite (`crates/dcr-purse/tests/m5_simnet.rs`: mixed `dcrd` + `dcroxide` simnet parity and live public `testnet3` paired sync from genesis) |
| `PURSE_BENCH_SPV_PEERS`, `PURSE_BENCH_SPV_BLOCKS`, `PURSE_BENCH_SPV_RTT_MS`, `PURSE_BENCH_SPV_BW_KBPS`, `PURSE_BENCH_SPV_LOSS_PPM`, `PURSE_BENCH_SPV_NETWORK`, `PURSE_BENCH_SPV_BIRTH_HEIGHT`, `PURSE_BENCH_SPV_SEED_HEX` | optional overrides for `purse-bench`'s Phase 10/13 `spv.*` workloads (live peer addresses, synthetic block count, symmetric `SpvTcpRelay` RTT in ms, directional bandwidth cap in KiB/s, per-MSS packet-loss rate in ppm, network, birth height, and seed) |

Fuzz targets build on nightly with
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz):

```sh
RUSTUP_TOOLCHAIN=nightly cargo fuzz run --fuzz-dir fuzz seed_decode
```

## Benchmarks

Speed is measured against Go on the same machine in one session
([ADR-0014](docs/adr/0014-performance.md)); results are entries in
[bench-ledger.md](docs/bench-ledger.md), under the rules at its top. The
driver builds the Go side from `tools/oracle`, runs the two sides
alternately (at least 3 processes each), checks that both produced the same
outputs, and prints the table; the raw output goes to the directory named,
which must be new or empty:

```sh
cargo build --release -p purse-bench
target/release/purse-bench drive --out <new directory> --runs 5 --cpus 12-15 --go-tags flint
```

`--cpus` pins every measured process with `taskset -c` (Linux);
`--go-tags flint` adds the mixing solver's Go reference, which needs FLINT
installed (see `tools/oracle/cmd/mixsolver`); `--only` takes comma-separated
substrings of workload names; `--smoke` runs each workload once at reduced
sizes, which the test suite does. The CI gate is the same driver with
`--gate crates/purse-bench/gate-baseline.tsv`: it fails when a ratio of
Rust's time to Go's is more than twice its baseline. The workloads and
their criteria are listed in `crates/purse-bench/src/lib.rs`.

The store is measured against dcrwallet's own database code (`wallet/udb`
over bbolt, through `tools/oracle/cmd/storebench`) by an ignored test that
builds the same wallet on both sides, checks that their exports and every
query's answer agree, and alternates the two sides in one session (ADR-0003,
addendum "`purse-store` against dcrwallet on the same workload"):

```sh
PURSE_STORE_BENCH_DIR=<new directory> PURSE_REQUIRE_ORACLE=1 taskset -c 12-15 \
  cargo test --release -p purse-udb --test measure -- --ignored --nocapture --test-threads 1
```

## Moving the pin

The pin moves under [ADR-0016](docs/adr/0016-upstream-tracking.md): until
dcrwallet tags v2.2.0, to master's head when dcrwallet tags a point
release, when master fixes a defect on ADR-0017's list or a
security-relevant one, when a phase about to start needs a change master
made, or on the owner's word; from v2.2.0, to every release tag of the
newest line. A move is one change, made by an engineer and signed by the
owner, following the checklist of ADR-0016 item 5. The acceptance releases
that move with it (dcrd and its `dcrctl`, vspd, Decrediton) are recorded in
the table at the head of [PARITY.md](docs/PARITY.md).

`tools/pinmove` is the tooling for it, a Go module of its own that reads a
dcrwallet clone and never writes to it
([its README](tools/pinmove/README.md)):

```sh
git clone https://github.com/decred/dcrwallet.git ../dcrwallet
cd tools/pinmove
go run . report    -upstream ../../../dcrwallet -to origin/master -o report.md
go run . batteries -upstream ../../../dcrwallet -to origin/master
go run . cite      -upstream ../../../dcrwallet -to origin/master      # list; -w rewrites
```

`report` is the review list a move starts from: the upstream commits in
the range, the files and lines changed, every `path:line` citation in this
README, the Markdown files under `docs/` and the comments of the Rust and
Go files under `crates/`, `fuzz/` and `tools/oracle` (the oracle's copies
of upstream source left out) that resolves to an upstream file, classified
as unchanged, shifted, touched (to re-read) or gone, the QUIRKS entries
citing changed files, the `go.mod` delta (replace directives included),
the frozen files and oracle copies to regenerate, and the text naming the
old pin. A line citation of a name that is a file both upstream and here
(dcrwallet's `README.md`, `go.mod`) is classified against the upstream
file and listed, never rewritten.
Citations that resolve to no one upstream file (a bare name several files
share, a `:N` after prose) are counted but not classified; `pinmove
survey` lists them.
`batteries` lists every frozen file under `crates/*/tests/data`, how it
names the pin and which regenerator a range requires, by the packages each
oracle command links. `cite -w` rewrites the shifted citations in the
specs, QUIRKS.md, PARITY.md, SKEW.md, the brief and this README, except
those whose enclosing declaration differs at the new revision, lists the
rest, the citations in code comments among them, which are corrected by
hand, and leaves a `pinmove-cited-at` comment in each document it covers
so that a second run skips it; ADRs keep the citations of the pin in force
on their date and are never rewritten. `cite` runs at ADR-0016 item 5.8,
after item 5.3 has bumped `DCRWALLET_PARITY_COMMIT`, which `-from`
defaults to, so it is given the old pin as `-from`; it refuses an empty
range, and `report` flags one. Once a month the workflow `upstream.yml`
runs the report against dcrwallet's master and newest release tag and
publishes it as a job artifact; what it shows is written into the dated
read-ahead notes of [UPSTREAM.md](docs/UPSTREAM.md), which are not parity
claims.

## Conventions

- `unsafe` is forbidden in every crate, and every public item is documented.
- No hand-rolled cryptography for standard algorithms; pure Rust only.
- Seeds, private keys and passphrases are wiped on drop and never formatted.
- Where dcrwallet's behaviour is a defect an outside observer could depend
  on, it is reproduced and recorded in [QUIRKS.md](docs/QUIRKS.md). The
  standing exceptions are those of
  [ADR-0012](docs/adr/0012-standing-quirk-policy.md): where Go panics on
  external input an error is returned; where Go's order is random, replies
  are sorted, while orders other parties see on the wire stay shuffled;
  anything that would lose funds or leak secrets is fixed, and so, by
  default, is a defect that leaves funds unavailable until a restart or a
  manual unlock; and where Go's
  answer depends on the CPU, one answer is given on every platform. Each
  divergence is listed in [PARITY.md](docs/PARITY.md).

## License

ISC, as dcrwallet, dcrd and dcroxide. Ported code and vectors keep their
upstream copyright notices; see the `NOTICE` files in the crates that carry
third-party attribution.
