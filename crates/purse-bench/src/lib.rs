// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The benchmark harness of ADR-0014 (section 4, "Enforcement"): dcr-purse's
//! workloads and their Go counterparts (`tools/oracle/cmd/bench`, which
//! links the packages dcrwallet links at the parity pin) on the same
//! inputs, run alternately in one session, with the results recorded in
//! `docs/bench-ledger.md` under its rules. Not shipped.
//!
//! # Running it
//!
//! ```text
//! cargo build --release -p purse-bench
//! target/release/purse-bench drive --out <new directory> --runs 3 \
//!     --cpus 12-15 --go-tags flint
//! ```
//!
//! `drive` builds the Go side from `tools/oracle` (with `--go-tags flint`
//! the mixing solver's reference, cgo over FLINT, is included; without it
//! those workloads are reported as skipped on the Go side), then runs
//! `--runs` processes per side, alternating (Rust then Go in odd runs, Go
//! then Rust in even ones), each pinned with `taskset -c` when `--cpus` is
//! given. Every process's output is kept in the directory, with the
//! session's notes and `table.md`, the table printed at the end. `--smoke`
//! runs one repetition of one operation each at reduced sizes, to check
//! that the workloads run and agree; it is what the test suite runs, and
//! its times mean nothing. `--gate <baseline>` compares each ratio with a
//! baseline and fails above twice it (ADR-0014's CI gate). `--only` takes
//! comma-separated substrings of workload names. `run` is one side's
//! process, which `drive` starts.
//!
//! # Workloads
//!
//! Inputs are fixed: the seed is the bytes 0 to 31 on mainnet, the account
//! `m/44'/42'/0'`, and every other input comes from SplitMix64 with a seed
//! per group. Calibrated workloads repeat an operation for about `--ms`
//! milliseconds per repetition; the others (marked once) time single
//! operations.
//!
//! | name | operation | Phase 1 criterion |
//! |---|---|---|
//! | `hd.master` | master key from a 32-byte seed, with its public key | secret path, ≤ 1.15× Go |
//! | `hd.hardened_child` | hardened child of the account key, with its public key | secret path, ≤ 1.15× Go |
//! | `hd.priv_child` | normal child of the private branch key, with its public key | secret path, ≤ 1.15× Go |
//! | `hd.pub_child` | normal child of the public branch key | no slower |
//! | `hd.address` | public child, then its P2PKH address string | no slower |
//! | `hd.script` | public child, then its P2PKH script | no slower |
//! | `hd.addr20k` (once) | the first 20,000 addresses of a branch, one thread | ≥ 1.5× faster |
//! | `hd.xpub_string` | an extended public key as a string, cycling through the first 16,384 keys of the public branch | — |
//! | `hd.parse_xpub` | parse of those keys' strings, in turn | — |
//! | `crypto.hmac_sha512` | HMAC-SHA512, 32-byte key, 37-byte message (one derivation step) | no slower |
//! | `crypto.hash160` | RIPEMD160(BLAKE256) of a 33-byte key | no slower |
//! | `crypto.base58check_encode` | base58check of a 20-byte hash, 2-byte version (a mainnet address), cycling through 16,384 drawn hashes | no slower |
//! | `crypto.base58check_decode` | the reverse, cycling through those 16,384 addresses | no slower |
//! | `crypto.base58check_decode_one` | the reverse of one address, the same string every time (what `crypto.base58check_decode` timed until 2026-11-21) | — |
//! | `snacl.derive` (once) | a master key's scrypt derivation at snacl's defaults (N = 16384, r = 8, p = 1) and digest check | — |
//! | `snacl.seal_32`, `snacl.seal_111` | secretbox seal under a crypto key, fresh nonce from the default source | — |
//! | `snacl.open_32`, `snacl.open_111` | secretbox open | — |
//! | `kdf.argon2id_t1`, `kdf.argon2id_t4` (once) | an account passphrase's Argon2id at dcrwallet's cost (time 1, 256 MiB), 1 and 4 lanes | — |
//! | `dcrutil.amount_string` | `Amount`'s string form, amounts of every magnitude | — |
//! | `mix.roots_20`, `mix.roots_64`, `mix.roots_512` (once) | the mixing root solver at three degrees | — |
//! | `sign.tx_1`, `sign.tx_2`, `sign.tx_16` | `SignTransaction` of a transaction spending 1, 2 or 16 P2PKH outputs the wallet holds, `SigHashAll`, keys from the address manager and previous scripts from the store | — (Phase 4's signing clause: `sign.tx_2` and `sign.tx_16` gated at ≤ 1.15× Go; `sign.tx_1` reported only) |
//! | `sign.create_signature` | `CreateSignature` of one input of the two-input transaction | — |
//! | `sign.hashes_4` | `SignHashes` of four 32-byte hashes | — |
//! | `sign.message`, `sign.verify_message` | `SignMessage` and `VerifyMessage` of a 44-byte message | — |
//! | `createtx.unsigned_1` | `NewUnsignedTransaction` (`Default`) selecting 1 input from a 200-UTXO pool, fixed caller change source (no DB write) | — (Phase 4's `createtx` clause, not judged by the driver) |
//! | `createtx.unsigned_all` | `NewUnsignedTransaction` (`All`) sweeping 16 UTXOs, fixed caller change source (no DB write) | — |
//! | `createtx.send_1` | end-to-end `SendOutputs` selecting 1 input from 200 UTXOs (selection, change derivation, signing, script validation, durable disk record, publish) | — (Phase 4's `createtx` clause: no slower than Go) |
//! | `createtx.send_16` | end-to-end `SendOutputs` selecting all 16 inputs from a 16-UTXO wallet (selection, change derivation, 16-input signing and validation, durable disk record, publish) | — (Phase 4's `createtx` clause: no slower than Go) |
//! | `createtx.send_treasury` | end-to-end `SendOutputsToTreasury` (v3 `OP_TADD` + treasury change) selecting 1 input from 200 UTXOs | — (Phase 4's `createtx` clause: no slower than Go) |
//! | `restore.discovery` (once) | `DiscoverActiveAddresses` from genesis across 50,000 blocks / 200 wallet transactions across 3 SLIP0044 accounts (legacy→SLIP0044 auto-upgrade + cfilter discovery) | — (Phase 5's restore clause: no slower than Go) |
//! | `restore.rescan` (once) | `Rescan` from genesis over those 50,000 blocks using an in-memory SPV-style cfilter backend | — (Phase 5's restore clause: no slower than Go) |
//! | `restore.discovery_rescan` (once) | `DiscoverActiveAddresses` followed by `Rescan` from genesis (local work only; emits `restore_peak_rss_anon_kib` and `restore_vm_hwm_kib` on Linux) | — (Phase 5's restore clause: ≥ 3× faster than Go, peak anonymous RSS no higher than Go) |
//! | `rpcsync.sync` (once) | end-to-end RPC-mode `Syncer::run` (headers, pipelined `getcfilterv2`, difficulty/commitment validation, `ChainSwitch`, `existsaddresses` discovery, `loadtxfilter`, RPC `rescan`) against a live `dcrd` node (`PURSE_BENCH_RPC_ADDR`) or shared loopback mock `dcrd` server (10,000 blocks / 100 txs; 128 blocks / 16 txs in smoke mode) | — (Phase 6's RPC-mode sync clause: no slower than Go) |
//! | `rpcsync.rescan` (once) | RPC-mode `Wallet::rescan_from_height` on an already-synced wallet over the live WebSocket `rescan` RPC (emits `rpcsync_peak_rss_anon_kib` and `rpcsync_vm_hwm_kib` on Linux) | — (Phase 6's RPC-mode rescan clause: no slower than Go) |
//! | `spv.sync` (once) | end-to-end SPV initial sync (`LocalPeer` + `Syncer::run` through `Synced`) against 8 serving nodes (`PURSE_BENCH_SPV_PEERS`, optionally fronted by the in-process RTT + bandwidth-cap TCP relay via `PURSE_BENCH_SPV_RTT_MS` and `PURSE_BENCH_SPV_BW_KBPS`) or the built-in 8-peer protocol-11 mock fleet (10,000 blocks / 100 txs; 128 blocks / 16 txs in smoke mode) | — (Phase 10's SPV clause: ≥ 1.5× faster than Go at 20–150 ms RTT, peak anonymous RSS ≤ 1.00× Go, zero bans/disconnects/dropped replies) |
//! | `spv.rescan` (once) | SPV `Wallet::rescan_from_height` on an already-synced wallet across the 8 peers (emits `spv_peak_rss_anon_kib`, `spv_vm_hwm_kib`, and `spv_unexpected_disconnects` on Linux) | — (Phase 10's SPV rescan clause) |
//! | `grpc.c{1,8}.{balance,accounts,validateaddress,gettransactions,signmessage,nextaddress}.{p50,p99,per_req}` | Phase 12 gRPC 10.0.0 server concurrency over loopback P-256 mTLS HTTP/2 (1 and 8 concurrent clients, 200-UTXO simnet wallet; 32 UTXOs in smoke mode; emits `grpc_peak_rss_anon_kib` and `grpc_vm_hwm_kib` on Linux) | — (Phase 12's gRPC clause: non-secret methods ≤ 1.00× Go, `signmessage` ≤ 1.15× Go at 1 and 8 clients) |
//!
//! The base58 workloads (`crypto.base58check_*` and the two `hd.*xpub*`)
//! take a different string, or the input of a different string, on every
//! call, cycling through a fixed set the two sides build alike and
//! cross-check (`*_set_*` checks: the strings' digest and the digest of
//! what each side decodes them to): with one string repeated, the
//! per-character branches of a conversion are learnt by the branch
//! predictor and replayed, which favours a decoder whose cost lies in
//! such branches (dcroxide's ledger, the base58 entry of 2026-11-20).
//!
//! The signing workloads (`sign.*`, ADR-0014's Phase 4 row) run
//! `purse-wallet` against dcrwallet's upstream wallet package (the Go
//! side's `sign.go` says why not the oracle's copy of it). Each side
//! builds the same fixture outside the timed loops, and its cost is not
//! timed: a simnet wallet (whose scrypt cost is negligible; signing does
//! not depend on the network) created from the bytes 0 to 31 in a store on
//! disk under the system's temporary directory (redb here, bbolt through
//! the bdb driver there), opened and unlocked; the first 16 external
//! addresses of account 0; and for each, an unmined transaction paying
//! it, recorded with `AddTransaction`, its previous outpoint and value
//! drawn from SplitMix64. The transactions signed spend those outputs to
//! two drawn P2PKH hashes; each `SignTransaction` call starts from empty
//! signature scripts. The cross-checks cover the fixture (the addresses'
//! and funding transactions' digests) and every output: the SHA-256 of
//! each signed transaction's serialization (signature scripts included),
//! `CreateSignature`'s signature and public key, the digest of the
//! `SignHashes` signatures and public key, the `SignMessage` signature and
//! the `VerifyMessage` verdict. Signatures are RFC 6979 deterministic on
//! both sides, so any divergence in what either side signs, or how, fails
//! the session. The directory is removed at the end.
//!
//! The transaction-creation workloads (`createtx.*`, ADR-0014's Phase 4 row,
//! slice P12b) likewise run `purse-wallet` against dcrwallet's upstream wallet
//! package on three simnet wallets created from the bytes 0 to 31 in a
//! temporary directory on disk (redb here, bbolt through the bdb driver there)
//! with an in-memory no-op `NetworkBackend` and `RelayFee = 1e4` atoms/kB:
//! a 200-UTXO pool wallet (`createtx.unsigned_1`, `createtx.send_1`,
//! `createtx.send_treasury`), a 16-UTXO wallet (`createtx.unsigned_all`,
//! `createtx.send_16`), and a 1-UTXO wallet for deterministic end-to-end
//! cross-checks (`createtx.send_exact_sha256` for an exact-fee no-change
//! `SendOutputs` and `createtx.send_treasury_exact_sha256` for
//! `SendOutputsToTreasury`, whose change position is not randomized, proving
//! byte-identical end-to-end signed transactions between Go and Rust). Each
//! `SendOutputs` and `SendOutputsToTreasury` timed call is followed outside
//! the timed interval by `AbandonTransaction`, so every call sees the exact
//! same UTXO count and database size regardless of calibration iterations.
//!
//! The restore workloads (`restore.*`, ADR-0014's Phase 5 row, slice P9) run
//! `purse-wallet` against dcrwallet's upstream wallet package on a seeded
//! 50,000-block simnet chain (200 wallet transactions spread across 3 SLIP0044
//! accounts, 8 synthetic P2PKH scripts per block filter, non-wallet
//! false-positive blocks synthesized lazily from headers) served from memory.
//! A base wallet database containing all 50,000 headers and v2 cfilters is
//! built once outside the timed region and copied into a fresh directory per
//! repetition (also outside the timed region) so each measurement starts from
//! an identical un-discovered wallet. On Linux, `/proc/self/status` `RssAnon`
//! is sampled every 2 ms across the `restore.*` workloads and emitted as
//! `META <side> restore_peak_rss_anon_kib` alongside `restore_vm_hwm_kib`.
//!
//! Smoke mode reduces 20,000 addresses to 200, the extended keys the
//! `hd.*xpub*` workloads cycle through to 256 (the 16,384 addresses of the
//! base58check workloads are not reduced), scrypt's N to 1024, Argon2id's
//! memory to 1 MiB, the solver's degrees to 4, 8 and 32, the signing
//! workloads' 16 inputs (and addresses and funding transactions) to 4
//! (`sign.tx_4`), the `createtx.*` pool from 200 to 32 UTXOs and 16
//! inputs to 4 (`createtx.send_4`), and the `restore.*` chain from 50,000
//! blocks / 200 transactions across 3 accounts to 500 blocks / 20
//! transactions across 2 accounts.
//!
//! # Output
//!
//! Each side prints tab-separated lines: `META side key value`,
//! `CHECK side name value` (an output both sides must give; the driver
//! refuses a session where any differs), `RESULT side name median min max
//! ops-per-rep reps all-reps` (nanoseconds per operation), and
//! `SKIP side name reason`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    reason = "a measurement tool, not shipped: counters, statistics and input generation"
)]

pub mod drive;
pub mod grpc;
pub mod harness;
pub mod jsonrpc;
pub mod report;
pub mod restore;
pub mod rpcsync;
pub mod spv;
pub mod workloads;
