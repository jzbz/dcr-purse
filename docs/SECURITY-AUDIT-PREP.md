# Security Audit Preparation & Hardening Report (W1 / W2)

This document records the Phase 13 internal adversarial security audit and
targeted mutation sweep across `dcr-purse`'s critical security surfaces
(**W1**: key derivation, key encryption, signing, storage, balance accounting,
and post-quantum/StakeShuffle mixing; **W2**: JSON-RPC and gRPC TLS/mTLS
authentication, backup/restore path confinement, and pure-Rust build supply
chain), prepared ahead of any external security review (`OQ4 (a)`,
[PHASE13-QUESTIONS.md](PHASE13-QUESTIONS.md)).

- **Parity pin:** `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`)
- **dcroxide pin:** `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`)
- **Store engine:** `redb = "=5.0.0"`
- **Toolchain:** Rust `1.100.0` (edition 2024, `rust-toolchain.toml`)
- **Date:** 2026-12-09

## 1. Workspace-Wide Security Invariants Verified

| Invariant | Mechanism | Audit Result |
|---|---|---|
| **Memory safety (zero `unsafe`)** | `[workspace.lints.rust] unsafe_code = "forbid"` in root `Cargo.toml` inherited by all workspace crates (`[lints] workspace = true`) | **PASS** — `0` `unsafe` blocks or declarations across all 37 workspace crates. |
| **Release panic & overflow policy** | `[profile.release]` / `[profile.dist]` set `panic = "abort"`, `lto = "thin"`, `codegen-units = 1`, `overflow-checks = false`; workspace `clippy::arithmetic_side_effects = "warn"` | **PASS** — CI runs the entire workspace test suite both with overflow checks on and with overflow checks off (`test (overflow checks off, as release ships)`). |
| **Production `.unwrap()` discipline** | Static audit of `.unwrap()` across all 10 W1/W2 crates (`purse-hdkeychain`, `purse-snacl`, `purse-store`, `purse-udb`, `purse-txauthor`, `purse-jsonrpc`, `purse-grpc`, `sntrup4591761`, `purse-mixclient`, `dcr-purse`) | **PASS** — 1 production `.unwrap()` total (`crates/purse-jsonrpc/src/transport.rs`, `assembled.take().unwrap()` immediately dominated by `let Some(buf) = assembled.as_mut() else { ... }` under `MAX_WS_MESSAGE_SIZE`); all other `.unwrap()` sites reside exclusively in `#[cfg(test)]` modules. |
| **Pure-Rust supply chain (`no-cc`)** | CI `no-cc` job (`CC=/bin/false CXX=/bin/false cargo check -p dcr-purse -p purse-tools --locked`) and `tools/repro-build.sh` | **PASS** — zero C/C++ compiler invocations during workspace or dependency builds. |
| **Dependency hygiene (`cargo-deny`)** | `deny.toml` enforces approved licenses, RustSec advisories, allowed git sources, and duplicate-version bans | **PASS** — `advisories ok, bans ok, licenses ok, sources ok`. |
| **Deterministic reproducible releases** | `[profile.dist]` (`strip = "debuginfo"`), `tools/repro-build.sh` (`--remap-path-prefix`, `-Wl,--build-id=none`, fixed `SOURCE_DATE_EPOCH`, deterministic `tar` + `gzip -n`), and `.github/workflows/release.yml` two-path double-build verification | **PASS** — verified locally from two distinct checkout paths and two distinct target directories producing bit-for-bit identical `.tar.gz` SHA-256 digests with `0` host-path strings in `dcr-purse`, `purse-backup`, `treasurykey`, and `repaircfilters`. |
| **Constant-time crypto & disassembly gate** | `subtle` in `purse-snacl`, `purse-udb` passphrase checks, `sntrup4591761` divsteps/decapsulation, `k256` secp256k1 ECDH in `purse-mixclient`, wiped constant-time base58 codecs in `purse-hdkeychain`, `ct_eq_32` in `purse-jsonrpc` | **PASS** — CI disassembly job (`constant time, disassembly`) and `Constant time` workflow verify compiled machine code against timing/branch regressions. |
| **Layer 5 ASan fuzz coverage** | All **20** libFuzzer targets under `fuzz/fuzz_targets/` (`backup_verify`, `boltread_open`, `config_parse`, `grpc_proto`, `hdkeychain_parse`, `jsonrpc_parse`, `mix_msg`, `mixsolver_roots`, `p2p_peer`, `seed_decode`, `sntrup_decapsulate`, `store_decode`, `store_open`, `txauthor`, `udb_account_keys`, `udb_imported_data`, `udb_tx_record`, `vsp_parse`, `wallet_verify_message`, `wif_decode`) | **PASS** — every target runs in PR/push CI (`fuzz smoke`, 60 s/target) and extended daily scheduled soaks (`.github/workflows/nightly.yml`). |

## 2. Adversarial Audit Findings & Immediate Dispositions (F1–F4)

A targeted source review of every secret-bearing type, TLS/mTLS acceptor,
authentication handler, and RPC entry point identified four defense-in-depth
hardening opportunities. All four were fixed in code with regression tests
before closing Slice P6:

| ID | Severity | Crate / Location | Finding | Disposition & Regression Test |
|---|---|---|---|---|
| **F1** | Low (defense-in-depth) | `crates/purse-mixclient/src/keyagreement.rs` (`SharedSecrets`) | `SharedSecrets` properly zeroizes `sr_secrets` and `dc_secrets` on `Drop`, but derived `#[derive(Debug)]`, which would print raw pairwise slot-reservation secrets and DC-net XOR pads if formatted with `{:?}`. | **Fixed:** Replaced derived `Debug` with custom redacted `fmt::Debug` reporting only `sr_rows` / `dc_rows` dimensions (`shared_secrets_debug_redacts_material`). |
| **F2** | Low (defense-in-depth) | `crates/purse-config/src/tlscert.rs` (`RpcKeyPair`, `IssuedClientCert`) | Both structs hold PEM-encoded TLS private keys (`key_pem`) and derived `#[derive(Debug)]`, which could expose private key PEM text in debug logs or panic/error traces. | **Fixed:** Replaced derived `Debug` with custom redacted `fmt::Debug` emitting `key_pem: "<redacted>"` and certificate lengths only (`debug_redacts_tls_private_keys`). |
| **F3** | Low (defense-in-depth) | `crates/purse-jsonrpc/src/auth.rs` (`AuthConfig`, `BasicAuthenticator`) | `AuthConfig::Basic` derived `Debug` (printing plaintext RPC password), `BasicAuthenticator` derived `Debug` (printing `auth_sha`), and temporary base64 `Authorization` strings in `new` / `check_user_pass` were not explicitly zeroized after SHA-256 hashing. | **Fixed:** Replaced both `Debug` impls with redacted output (`password: "<redacted>"`, `enabled: bool`) and zeroized temporary `hdr` strings immediately after hashing (`debug_redacts_rpc_password_and_digest`). |
| **F4** | Low (defense-in-depth) | `crates/purse-grpc/src/services_loader.rs` (`effective_pub_passphrase`) | Private passphrases, seeds, WIFs, and passwords across `purse-grpc` were already wrapped in `Zeroizing`, but `effective_pub_passphrase` returned a plain `Vec<u8>`. | **Fixed:** Changed `effective_pub_passphrase` to return `Zeroizing<Vec<u8>>` so custom public passphrases are also wiped on drop. |

### Surfaces Reviewed with No Defects Found

- **`purse-hdkeychain` & `purse-snacl`:** `ExtendedKey`, `SecretBytes`,
  `AccountKey`, `CryptoKey`, and `SecretKey` all wrap secret buffers in
  `Zeroizing` / explicit `Drop` zeroization and implement redacted `fmt::Debug`.
- **`sntrup4591761`:** `PrivateKey` and `SharedKey` wipe heap buffers on drop,
  implement redacted `Debug`, and run constant-time decapsulation via `subtle`.
- **`purse-store` & `purse-jsonrpc` (`backupwallet`):** Wallet files and
  backups are created with `0o600` (`FILE_MODE`) on Unix; `backupwallet`
  enforces `check_backup_name` (rejecting path separators, `..`, NULs, and
  overwrites), serializes backups behind `backup_mu`, writes atomically via
  `.partial/`, and `verify_backup` operates strictly on an untrusted scratch
  copy.
- **`purse-jsonrpc` & `purse-grpc` TLS/mTLS:** `--noservertls` + `clientcert`
  is explicitly refused at construction (preventing silent unauthenticated
  exposure); `GrpcTlsConfig` enforces mandatory client certificates via
  `GoClientCertVerifier`, bounds ClientHello capture to `32 KiB`, enforces
  handshake timeouts (`120 s`), and applies connection/handshake/stream caps
  (`1,024` / `128` / `4,096` / `64` in-flight handlers per connection).

## 3. Targeted Mutation Testing Sweep (`purse-store`, `purse-udb`, `purse-txauthor`)

To verify that unit and invariant test suites catch high-severity semantic
regressions (not merely happy paths), 12 targeted single-point mutations across
storage integrity, authentication, balance maturity, unmined pruning, and
transaction fee/change authoring were injected into a clean throwaway build
copy and executed against each crate's test suite:

| Mutant | Crate | Mutated Invariant | Initial Result | Final Result (Killing Test) |
|---|---|---|---|---|
| **M1** | `purse-store` | Disable `header.prev_block() != p` chain-link check (`chain.rs`) | **KILLED** | `check_chain_finds_each_broken_invariant` |
| **M2** | `purse-store` | Disable `version > SCHEMA_VERSION` guard in `verify_store_in_place` (`backup.rs`) | **KILLED** | `verify_refuses_hostile_files_without_panicking` |
| **M3** | `purse-store` | Disable `r.schema_version != version` check (`backup.rs`) | **KILLED** | `verify_refuses_hostile_files_without_panicking` |
| **M4** | `purse-store` | Disable `r.network != n` backup network check (`backup.rs`) | **KILLED** | `verify_refuses_hostile_files_without_panicking` |
| **M5** | `purse-udb` | Bypass `ct_eq` passphrase verification in `Manager` (`addrmgr/mod.rs`) | **KILLED** | `locking_matches_upstream_in_create_and_open_modes` |
| **M6** | `purse-udb` | Drop `immature` subtraction from `MinedCoinbase` spendable balance (`txstore/balance.rs`) | **KILLED** | `coinbases` |
| **M7** | `purse-udb` | Off-by-one `m.expiry <= tip_height` -> `<` in `prune_unmined` (`txstore/unmined.rs`) | SURVIVED (`txstore`) | **KILLED** — closed by new regression test `prune_unmined_expiry_boundary_and_stale_vote` |
| **M8** | `purse-udb` | Skip stale `SSGen` vote pruning on non-tip block (`txstore/unmined.rs`) | SURVIVED (`txstore`) | **KILLED** — closed by new regression test `prune_unmined_expiry_boundary_and_stale_vote` |
| **M9** | `purse-txauthor` | Disable `detail.amount.0 < target` insufficient-balance check (`author.rs`) | **KILLED** | `authoring_follows_its_definition` |
| **M10** | `purse-txauthor` | Disable `max_signed_size > max_tx_size` guard (`author.rs`) | **KILLED** | `author::tests::size_limit_error_has_no_op` |
| **M11** | `purse-txauthor` | Disable `!is_dust_amount(...)` change-output dust filter (`author.rs`) | **KILLED** | `author::tests::dust_sweep_has_no_outputs` |
| **M12** | `purse-txauthor` | Omit `max_required_fee` subtraction from `change_amount` (`author.rs`) | **KILLED** | `author::tests::stall_with_inputs_covering_the_outputs_is_insufficient_balance` |

- **Initial kill rate:** `10 / 12` (`83.3%`), uncovering two missing unit-level
  boundary assertions in `crates/purse-udb/tests/txstore.rs` for
  `TxStore::prune_unmined` (`M7` exact `expiry == tip_height` boundary and `M8`
  stale `SSGen` vote pruning).
- **Post-remediation kill rate:** **`12 / 12` (`100%`)** after adding
  `prune_unmined_expiry_boundary_and_stale_vote` to
  `crates/purse-udb/tests/txstore.rs` and re-running `M7` and `M8` against it.

## 4. Recommended Scope for External Security Review

When an external audit is scheduled ahead of `1.0`, reviewers should prioritize:

1. **Key & Passphrase Lifecycle (W1):** `crates/purse-hdkeychain`,
   `crates/purse-snacl`, `crates/purse-udb/src/addrmgr`, and `crates/purse-seed`
   (including Decred's leading-zero stripping and constant-time base58).
2. **Post-Quantum & StakeShuffle Mixing (W1):** `crates/sntrup4591761`,
   `crates/purse-mixsolver`, and `crates/purse-mixclient` (constant-time KEM
   decapsulation, ChaCha20 stream rewind & blame verification, secret zeroization).
3. **Storage Engine, Backup/Restore & Balance Math (W1):** `crates/purse-store`,
   `crates/purse-udb/src/txstore`, and `crates/purse-txauthor` (power-loss
   atomicity, `backupwallet` / `purse-backup`, fee/change/dust invariants).
4. **Network & RPC Auth Boundaries (W2):** `crates/purse-jsonrpc`,
   `crates/purse-grpc`, `crates/purse-p2p`, `crates/purse-spv`, and
   `crates/purse-vsp` (`dcroxide-gotls` mTLS, HTTP Basic auth, P2P ban scoring,
   notification queue bounds).
