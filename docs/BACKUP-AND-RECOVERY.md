# Backup and Recovery Guide (`dcr-purse`)

This guide documents the supported, tested procedures for backing up,
verifying, and restoring a `dcr-purse` wallet database (`wallet.redb`,
[ADR-0018](adr/0018-backup-and-recovery.md)).

## 1. Seed phrase vs. database backup

Your **33-word wallet seed** (and optional private passphrase if you record an
encrypted backup) can always recover all BIP0044 HD keys, addresses, confirmed
funds, and mined transaction history through a fresh restore (`dcr-purse
--create`).

A **`wallet.redb` backup** additionally preserves local state that is **not**
derived from the seed:

- Account names and per-account passphrases
- Imported private keys, redeem scripts, and extended public keys
- Voting accounts
- Agenda, tspend, and treasury-key voting preferences
- VSP ticket registration and fee-payment records
- StakeShuffle mixed-account assignments
- Unmined / unpublished transactions and outpoint locks
- Last-returned address counters and wallet birthday metadata

Always keep your seed phrase backed up offline first; use `wallet.redb` backups
to avoid losing non-seed metadata and to recover quickly without re-scanning
the chain.

> **Never copy a running `wallet.redb` directly.** Empirical testing on
> `redb 5.0.0` (ADR-0018) showed that raw file copies (`cp`, `rsync`, or
> filesystem copy tools) taken while the wallet is open for writing frequently
> produce unopenable or inconsistent snapshots (28 of 45 plain copies under an
> active writer failed to open, and every copy that opened required repair).
> Always use `backupwallet` while running, or stop `dcr-purse` cleanly before
> copying `wallet.redb`.

## 2. Taking an online backup (`backupwallet`)

While `dcr-purse` is running, invoke the `backupwallet` JSON-RPC method:

```bash
dcrctl --wallet backupwallet 2026-12-09.redb
```

How `backupwallet` works (ADR-0018):

1. **Path confinement:** Backups are written strictly inside
   `<appdata>/<network>/backups/`. Subdirectory traversal (`..`), absolute
   paths, and separator characters are rejected.
2. **Consistent snapshot & compaction:** `dcr-purse` opens a single read
   transaction of the live `redb` store, copies every table in canonical order
   into a fresh compacted temporary file under `backups/.partial/`, writes a
   `BackupRecord` (network, schema version, `dcr-purse` version, UTC timestamp,
   row count, and BLAKE-256 digest over every row), flushes with
   `Durability::Immediate`, and atomically renames the file into place.
3. **Completion guarantee:** Once started, a backup ignores client-side HTTP
   read timeouts or cancellation and runs to completion before publishing the
   final filename. Once `backupwallet` returns without error, the file at
   `<appdata>/<network>/backups/<filename>` is complete and self-contained on
   Linux, macOS, and Windows.

## 3. Taking an offline backup (stopped wallet)

1. Stop `dcr-purse` cleanly (`dcrctl --wallet stop` or `SIGINT`/`SIGTERM`) and
   wait for the process to exit.
2. Copy `<appdata>/<network>/wallet.redb` to offline storage.

Default `<appdata>` locations (ADR-0005):

- **Linux / BSD:** `~/.dcr-purse`
- **macOS:** `~/Library/Application Support/Dcr-purse`
- **Windows:** `%LOCALAPPDATA%\Dcr-purse`

## 4. Verifying a backup (`purse-backup verify`)

Run `purse-backup verify` on any backup before trusting it. Verification is
non-destructive and can be run while `dcr-purse` is running against the live
wallet:

```bash
purse-backup verify --network mainnet /path/to/2026-12-09.redb
```

Optional flags:

- `--network <mainnet|testnet3|simnet>`: assert that the backup's recorded
  network matches the expected network.
- `--scratch <dir>`: directory for temporary verification workspace (defaults
  to the system temporary directory).

What `purse-backup verify` checks:

1. Copies the candidate file into a temporary scratch workspace so the backup
   artifact is never modified.
2. Opens the file with `redb` and checks database integrity.
3. For `backupwallet` snapshots, verifies the embedded `BackupRecord` schema
   version, network, row count, and full-database BLAKE-256 digest. For plain
   file copies of a stopped store, reports `plain copy of stopped store`.
4. Runs full `purse-udb` semantic and balance-consistency checks across every
   account, address, transaction, credit, and maintained balance table.

Exit status is `0` on full pass and `1` on any integrity, digest, network, or
consistency failure.

## 5. Restoring a backup (`purse-backup restore`)

1. Stop `dcr-purse` and confirm no wallet process holds `wallet.redb` open.
2. Move or archive any existing `<appdata>/<network>/wallet.redb` —
   `purse-backup restore` **refuses to overwrite an existing `wallet.redb`**.
3. Run `purse-backup restore`:

```bash
purse-backup restore --appdata ~/.dcr-purse --network mainnet /path/to/2026-12-09.redb
```

Or specify the exact network directory directly:

```bash
purse-backup restore --dir ~/.dcr-purse/mainnet --network mainnet /path/to/2026-12-09.redb
```

What `purse-backup restore` does:

1. Runs the full `verify` pipeline first; if verification fails, nothing is
   written to the destination directory.
2. Copies the verified database into the destination directory, strips the
   `backup` metadata record so the restored file behaves as a live store,
   flushes it to disk, and moves it into place as `wallet.redb`.
3. Start `dcr-purse` normally. The wallet will sync from the restored chain tip
   to the current network tip. If the backup predates recent VSP ticket fee
   payments, start once with `--vsp.sync` so the VSP client reconciles tracked
   ticket fee status with each configured VSP.

## 6. Confidentiality and encryption

A `wallet.redb` backup carries the exact same encryption boundary as the live
wallet:

- **Private keys and account xprivs** remain sealed under the wallet's private
  passphrase (and per-account Argon2id passphrases, if configured).
- **Public data** (addresses, balances, transaction history, account names,
  voting preferences) is protected only by the public passphrase (by default
  the well-known string `"public"` unless you set a custom public passphrase).

Treat every backup file with the same confidentiality and offline storage
hygiene as `wallet.redb` itself. If storing backups on untrusted or cloud media,
encrypt the backup file externally (e.g., with `age` or `gpg`) before upload.
