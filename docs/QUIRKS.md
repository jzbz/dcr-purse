# Quirks ledger

Behaviours of dcrwallet at the parity pin (`54b85b33`) that a faithful port has to reproduce or consciously diverge from: defects, surprising behaviour, places where documentation and code disagree, and behaviour that depends on the Go runtime. Collected from the quirks sections of the [specifications](specs/README.md) during the deep dive of 2026-11-14.

**Status of every entry: candidate.** Each was found by reading the source, not by running it. Before code depends on one, an oracle run confirms it; then the entry gets a disposition and a pinning test.

Dispositions follow the standing policy in the [project brief](dcr-purse-project-brief.md) (§3 and decision D10): reproduce when an external observer could depend on it; return an error where Go panics; pick a deterministic order where Go's is random; fix what would lose funds or leak secrets, and record the divergence in [PARITY.md](PARITY.md). Since 2026-11-19 a defect that leaves funds unavailable until a restart or a manual unlock is fixed by default too, with a PARITY.md row and a test showing Go's behaviour, and goes to the owner only where a client could observe the difference in a reply ([ADR-0012](adr/0012-standing-quirk-policy.md) Rule 7, addendum of that date). dcr-purse keeps its own database format (project owner, 2026-11-14) and reads no `wallet.db`: migration from dcrwallet is by seed restore only, with no import (2026-11-18, ADR-0013). Entries that concern only the bytes dcrwallet writes into `wallet.db` therefore bind neither dcr-purse's store nor any surface of the wallet. They still describe what Go persists, which the logical export must cover and the tests read: the Go oracle reads those databases with dcrwallet's own code, and Rust tests with `purse-boltread`, a test utility only, not shipped in the wallet, which the owner may later remove (ADR-0013 Open point 2); QK-0730 to QK-0732 concern it.

Entry format: number, title, the spec that documents it in full, a description, and the source citation.

## QK-0001 — Byte-identical files are impossible even between two Go runs

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bucket.go:550, bucket.go:656-661

Dirty sibling buckets are spilled and nodes rebalanced in Go map iteration order, so page id assignment is non-deterministic in bbolt itself. The port should match all deterministic policies (split, inline, rebalance, first-fit allocation, growth) and pick a fixed order (ascending bucket name) where Go uses map order.

## QK-0002 — nil versus empty values are distinguishable and callers test for nil

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/page.go:138-142; wallet/udb/upgrades.go:550,570,645,683,739,787,1511,1604

A zero-length value read from a committed page is a non-nil empty slice; nested buckets and end-of-iteration give nil; a value Put as nil is returned as nil by Get in the same write transaction but as non-nil empty after commit. Eight upgrade loops terminate on v != nil. The Rust API should return Some(empty) consistently and wallet/udb must audit nil tests.

## QK-0003 — KeyN counts committed pages, recursively, and ignores the current transaction's changes

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/internal/bdb/db.go:190-192; bbolt@v1.3.12/bucket.go:420-499; callers wallet/udb/txmined.go:2353,3073

KeyN is Bucket.Stats().KeyN: leaf element counts from pages (not in-memory nodes), plus KeyN of every nested bucket. Inside a write transaction it does not see uncommitted puts/deletes; for a bucket with a sub-bucket created in the same transaction it walks page 0 and returns 0.

Confirmed by a run through the `boltcursor` oracle for puts and deletes in a write transaction (`div_keyn_in_a_write_transaction_ignores_its_writes`, crates/purse-store/tests/conformance.rs). Disposition: not reproduced (accepted by the project owner, 2026-11-19, with the Phase 3 obligation below); `purse-store`'s count (the table's length, which redb keeps in the table's root) includes the transaction's own writes. dcrwallet reaches `KeyN` of `unspent` in read transactions (`MakeInputSource`, txmined.go:3073; `findEligibleOutputsAmount` under `ReserveOutputsForAmount` and `MixAccount`) and in one read-write transaction: `txToMultisig` opens `walletdb.Update` (wallet/createtx.go:553) and reaches `UnspentOutputCount` (txmined.go:2353) through `txToMultisigInternal` and `findEligibleOutputsAmount` (createtx.go:555, :601, :1911) before anything in that transaction writes to `unspent`, so the two counts agree there. Phase 3 (`purse-udb`) must keep that order, or reproduce bbolt's committed-only count for that call (PARITY.md, `purse-store`). The nested-bucket case does not arise: the store has no nested tables.

In the operation-script differential (2026-11-26): an `update` group that counts `unspent` after a member wrote it answers with Go's committed count in Go and with the group's writes counted in the Rust runner. Pinned on both sides (`a_count_after_an_unspent_write_in_a_group_is_gos_committed_count`, crates/purse-udb/tests/guards.rs) and kept out of the generated group scripts by construction; recorded as PARITY.md, `purse-udb` transaction store, item (26), and crate `txstore`, choice 15 (pending owner). *Decided (project owner, 2026-11-28): the generators' exclusion and the pinning test are kept; the runner does not reproduce Go's committed-only count.*

## QK-0004 — Cursor behaviour under mutation depends on whether the leaf was already materialised

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:212-244,387-406; bucket.go:727-749; wallet/walletdb/interface_test.go:99-120,202-205

A cursor on a leaf not yet turned into an in-memory node keeps reading the page snapshot (mutations invisible); on a materialised leaf it reads the live node, so a delete at/before its index makes Next skip an element and an insert makes it repeat one. The cursor-delete conformance test is disabled for this reason (boltdb issue 620). dcrwallet has no live Cursor.Delete caller but iterate-and-mutate code inherits the semantics.

Confirmed by a run through the `boltcursor` oracle: after a Put to the bucket earlier in the transaction, a cursor Delete followed by Next skips the entry after the deleted one (`div_bolt620_delete_then_next_skips_on_a_written_leaf`, crates/purse-store/tests/conformance.rs). Disposition: not reproduced. `purse-store`'s write cursor seeks again from the key it stands on at every move, so a deleted entry is never returned and none is skipped or repeated, whatever was written before; with no write to the cursor's table since its last positioning, its answers are bbolt's, as the conformance test checks (PARITY.md, `purse-store`).

## QK-0005 — walletdb.View never returns a rollback error (dead code)

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/walletdb/interface.go:203-223

The deferred rollback assigns to a local err that is always nil and the function has no named result; View returns exactly what the closure returned. Update does return the commit error.

## QK-0006 — walletdb documentation describes a removed API

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/walletdb/doc.go; wallet/walletdb/example_test.go:7; bbolt@v1.3.12/tx.go:143-149

doc.go describes Namespace, Tx.RootBucket and panics on manual commit inside managed transactions; none exists. View/Update use ordinary transactions; a manual Commit/Rollback inside the closure makes the helper's own call fail with 'tx closed' (kind Invalid). example_test.go uses the removed API and is disabled by a build tag.

## QK-0007 — Open can create and Create can open

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/internal/bdb/db.go:306-323; bbolt@v1.3.12/db.go:234,261-270

Both drivers call bolt.Open with O_CREATE; Create on an existing database opens it; Open creates the file if it vanishes after the pre-check and initialises an existing zero-length file as an empty database; the pre-check treats every stat error except not-exist as 'exists'.

## QK-0008 — DeleteNestedBucket with an empty key returns Invalid on an empty bucket and NotExist otherwise

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bucket.go:222-231; wallet/walletdb/interface_test.go:647

The seek on an empty bucket yields a nil key that compares equal to the empty name, falling through to ErrIncompatibleValue; on a non-empty bucket it is ErrBucketNotFound. The conformance test asserts Invalid on an empty bucket.

## QK-0009 — A second opener blocks silently forever, also within one process

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bolt_unix.go:16-45, db.go:44; internal/loader/loader.go:298-302; dcrwallet.go:206-225

No lock timeout is set, so bolt.Open polls flock every 50 ms indefinitely with no log output; the loader releases its mutex around OpenDB for this reason and the daemon runs the open in a goroutine so a signal can abandon it. gRPC OpenWallet simply does not return while another process holds the file.

## QK-0010 — Recorded file size is 0 after opening an existing file

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/db.go:149,638,1144-1181

db.filesz is set only by init and grow, so the first growing commit of each session re-runs ftruncate (normally to the current size) plus a full fsync; file length follows mmap-size doubling up to 16 MiB then +16 MiB steps.

## QK-0011 — Empty commits still write

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/tx.go:173-185,222-226

A write transaction with no changes still frees and rewrites the freelist page, writes a meta page and increments txid.

## QK-0012 — Rebalance merges unconditionally despite its comment

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/node.go:462-507

The comment says nodes merge only if both are too small; the code always merges an under-threshold node with its sibling (next sibling if first child, else previous) and relies on the later split.

## QK-0013 — Put keeps the caller's value slice by reference until commit

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bucket.go:277-313

bbolt copies the key but not the value; a Go caller that reuses the buffer before commit changes what is written. A port should copy; wallet/udb port should check for buffer reuse.

## QK-0014 — Failed wallet creation unlinks a still-open database

Spec: [01](specs/01-walletdb-bbolt.md). Source: internal/loader/loader.go:146-150,236-240; walletsetup.go:356-363

The loader's deferred os.Remove runs without closing the handle: fd and lock leak until exit; on Windows the remove fails silently and a partial wallet.db remains. createWatchingOnlyWallet also removes before its deferred close.

## QK-0015 — CreateNewWallet omits MixSplitLimit from wallet.Config

Spec: [01](specs/01-walletdb-bbolt.md). Source: internal/loader/loader.go:259-274 vs 169-185 and 318-334

The other two loader paths set MixSplitLimit; CreateNewWallet does not, so a wallet used right after creation has a zero split limit until reopened.

## QK-0016 — Inconsistent loader error texts and kinds; stale loader doc comments

Spec: [01](specs/01-walletdb-bbolt.md). Source: internal/loader/loader.go:115,130,140,205,220,230,284-288,371-393

'wallet already opened' vs 'wallet already loaded'; 'wallet DB exists' vs 'wallet already exists'; not-a-directory has kind Invalid only in the watching-only path. UnloadWallet's comment says it stops the wallet and names LoadExistingWallet; it only closes the DB. OpenExistingWallet's comment mentions a non-existent canConsolePrompt parameter.

## QK-0017 — Close blocks while any transaction is open; daemon skips Close after a panic

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/db.go:646-657; dcrwallet.go:176-189

bbolt Close takes the writer, meta and mmap locks, so it waits for all transactions; dcrwallet deliberately does not unload the wallet when unwinding from a panic to avoid a deadlock.

## QK-0018 — Error classification by identity leaves wrapped bbolt errors unclassified

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/internal/bdb/db.go:18-36; bbolt@v1.3.12/bucket.go:235-240

convertErr uses switch err, so 'delete bucket: <err>' from a nested DeleteBucket failure, OS errors, 'version mismatch' and 'checksum error' get no kind; only ErrInvalid maps to IO.

## QK-0019 — End-of-range cursor moves leave the cursor in place

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:117-133,225-229,257-265

After Next returns nil the cursor is still on the last element; after Prev returns nil it is on the first; after Seek past the end, Prev returns the last element.

Confirmed by a run through the `boltcursor` oracle, including the cursor Delete that follows (it removes that last or first element). Disposition: reproduced by `purse-store`'s read and write cursors (`s5_1_3_*`, `s5_1_4_*` and `s01_delete_after_*` in crates/purse-store/tests/conformance.rs). Every Prev that returns nil from a positioned cursor calls `first`, a fresh descent from the bucket's root, so a second Prev off the start, after writes that changed the bucket's first element, stands on the first element as the bucket then is; the write cursor does the same (the `w_*` named cases, which also cover a Prev after a Seek on an empty bucket and a Next after Next ran off the end of a leaf written in the transaction).

## QK-0020 — Read handles are concretely read-write types

Spec: [01](specs/01-walletdb-bbolt.md). Source: wallet/internal/bdb/db.go:45-47,109-111,194-196

ReadBucket/ReadCursor return the read-write implementation; a Go type assertion to ReadWriteBucket succeeds and writes fail with 'tx not writable' (Invalid). Rust should not reproduce the escape hatch.

## QK-0021 — No bucket-name length limit and CreateTopLevelBucket errors on existing bucket

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bucket.go:153-163; wallet/walletdb/interface.go:40-42; wallet/internal/bdb/db.go:57-63

bbolt's comment promises an error for long bucket names but only empty names are rejected; walletdb's CreateTopLevelBucket comment reads as create-if-missing but returns kind Exist.

## QK-0022 — bbolt panics rather than erroring on corrupt files

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/page.go:56-64, freelist.go:153-182,273-276, node.go:178, db.go:1106-1108

Wrong page id/flags, a bad freelist flag, zero-length keys, double frees and invalid metas after open all panic the Go process. The Rust reader must bounds-check and decide which become kind-IO errors.

## QK-0023 — DeleteBucket can leak nested buckets' pages

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/bucket.go:234-254, cursor.go:212-244, node.go:144-158

If the leaf holding nested-bucket entries of the bucket being deleted was already materialised as a node in the same write transaction, the ForEachBucket cursor skips every second nested bucket after each in-place removal; skipped buckets' pages are never freed and become unreachable but unlisted. File stays valid. Derived by reading, not executed.

## QK-0024 — --createtemp refusals exit 0

Spec: [01](specs/01-walletdb-bbolt.md). Source: config.go:575-589

Missing explicit --appdata or missing --simnet with --createtemp prints to stderr and calls os.Exit(0), unlike other creation failures which return a config error.

## QK-0025 — Upstream TODOs marking real limits

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/db.go:390, db.go:1210, db.go:1371, cursor.go:304, cursor.go:327

Meta-1 page-size probe tops out at 16 MiB pages; meta.write does not reject pgidNoFreelist when freelist sync is on; freepages would proceed after reported corruption were it not for the panic; branch search 'exact' flag relies on unique sorted keys.

## QK-0026 — Tx.Copy deprecated and walletdb Copy uncalled

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/tx.go:335-342, wallet/internal/bdb/db.go:292-296, wallet/udb/testdata/v24.db.go:76-89

bdb's Copy uses the upstream-deprecated Tx.Copy; no dcrwallet code calls DB.Copy (testdata generators io.Copy the closed file).

## QK-0027 — SLIP0044 coin type upgrade writes counters 0 instead of 0xFFFFFFFF

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:796-812; wallet/udb/addressdb.go:586-602; wallet/cointype.go:52-58; wallet/wallet.go:5469-5481

UpgradeToSLIP0044CoinType parses main/slip0044acct0 with the version-1 layout (which has next-index fields, not last-used/last-returned) and copies the unset zero fields into the new account 0, so extused/intused/extret/intret become 0. In the same process the wallet resets its in-memory buffers to 'nothing used', but after a restart it loads 0/0 and the next address is child 1; child 0 is never handed out. Affects every wallet created with a generated seed and every restored wallet upgraded by discovery. Must be reproduced; confirm with a Go oracle run.

Confirmed by the oracle (2026-11-19): corpus scripts `10-cointype-upgrade-locked`, `11-cointype-upgrade-unlocked` and `13-regnet-upgrade-twice` of `crates/purse-udb/tests/data/opscripts` upgrade a new wallet and read account 0's properties right after the upgrade (all four counters 0, the name kept, renamed in `11`); `10` reads them again after a reopen, and so does the port of upstream's `TestCoinTypeUpgrade` in `crates/purse-udb/tests/upstream.rs`, which reopens the manager and checks the four counters are 0. `14-mainnet` also upgrades but reads the properties only after marking external child 2, so it shows only the internal counters at 0 rather than 0xFFFFFFFF. Half the generated scripts of `crates/purse-udb/tests/oracle.rs` begin with the upgrade, as `dcrwallet --create` does, and the exports' `[accounts]` records compare equal. Disposition: reproduced (Rule 1: `getaccount`-style replies and the next address handed out after a restart show it; not Rule 7, since no key or address goes underived and child 0 never received anything the wallet handed out): `purse_udb::Manager::upgrade_to_slip0044_coin_type` writes the counters 0. The wallet crate's in-process buffer reset (wallet/cointype.go:52-58) belongs to the wallet crate.

## QK-0028 — Two hardened-derivation layouts inside one wallet

Spec: [02](specs/02-address-manager.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:243-256,304-311,586-603; wallet/udb/addressmanager.go:2127-2135,2678-2705,2840-2850; wallet/discovery.go:432,567

hdkeychain Child strips leading zero bytes from a derived private key and a stripped parent is left-aligned in the hardened HMAC preimage. HDKeysFromSeed derives coin type keys and account 0 from in-memory (possibly stripped) parents, but NewAccount and account discovery derive from the coin type key re-parsed from its base58 string, which is always zero-padded (BIP32 layout). For a seed whose coin type key starts with 0x00, account 0 and accounts >= 1 use different layouts, and discovery's account-0 key differs from the stored one.

Confirmed for the address manager by the oracle (2026-11-19): `crates/purse-udb/tests/oracle.rs` `seeds_with_stripped_parents_match_go` searches seeds whose purpose key or legacy coin type key `Child` stores stripped and compares `HDKeysFromSeed`, account 0's extended keys after creation, and the export, with `tools/oracle/cmd/oprunner`; the hand-written and generated scripts compare random seeds of 16 to 64 bytes. The same test also creates account 1 with `NewAccount` on each of those seeds, compares its extended private key, and records and lists its first addresses; the generated scripts create accounts on random seeds. Disposition: reproduced (ADR-0012 Rule 1): `purse_udb::addrmgr::hd_keys_from_seed` derives each step with `Child` from the key as the previous step stored it, and `purse_udb::Manager::new_account` derives from the coin type key parsed from its string, as Go does. Discovery's half, deriving from the parsed coin type key, waits for discovery (Phase 5).

## QK-0029 — Creation writes version 1 and upgrades, leaving artefacts

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/initialize.go:15-51; wallet/udb/upgrades.go:247-402,462-521,1364-1417; wallet/udb/addressdb.go:1633-1692

Initialize creates the version-1 layout and runs 25 upgrades. Results: the reserved imported account's counters are 0 while account 0's are 0xFFFFFFFF (the v2 upgrade only recomputes accounts 0..lastaccount), main/mgrver=6 and main/mgrcreated remain forever, slip0044acct0 stays in the v1 legacy format, usedaddrs bucket and addrpool keys are created then deleted. The doc comment claims no upgrades are needed.

Confirmed by the oracle (2026-11-19): the exports of wallets created by `udb.Initialize` and by `purse_udb::Manager::create` from the same seeds are equal under the masked observable profile (`crates/purse-udb/tests/oracle.rs`), the reserved imported account's counters 0 and account 0's 0xFFFFFFFF among them. Disposition: the counters and the version-1 `slip0044acct0` row with its two unconverted counters are reproduced (Rule 1: account properties and, after the coin type upgrade, the next address depend on them); `mgrver`, `mgrcreated`, `usedaddrs` and the `addrpool` keys are not written, being dead or write-only (ADR-0001 section 9; ADR-0003, addendum "Schema version 1 as built"; PARITY.md, `purse-udb`).

## QK-0030 — Locked error message is the account name

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:449-453,2262-2269; errors/errors.go:187-236

errors.E(errors.Locked, "private key %s/%d/%d is locked", acctName, branch, index) is not a format call: the last string argument (the account name) replaces the message and the integers are ignored. Rendered as `wallet locked: <account name>`. Same pattern drops the underlying error in importAccount ("undable to derive external branch").

Confirmed by the oracle (2026-11-19): corpus scripts `06-addresses` and `08-xpub-addresses` of `crates/purse-udb/tests/data/opscripts` (`PrivateKey` of a derived address of a locked account returns `wallet locked: default`, and after `RenameAccount` the new name). Disposition: reproduced (Rule 1): `purse_udb::Manager::private_key`; the name is read from the account's row (PARITY.md, `purse-udb`). The `importAccount` half waits for voting accounts.

## QK-0031 — fetchDBAccount loses account-variable read errors

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressdb.go:823-832

When reading acctvars fails, the code returns errors.E(errors.IO, err) using the outer nil err instead of the reader's error, yielding a bare `I/O error` with no detail.

## QK-0032 — ConvertToWatchingOnly leaves account xprivs on disk

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressdb.go:1483-1589; wallet/udb/addressmanager.go:1167-1218; wallet/addresses_test.go:135

deletePrivateKeys only rewrites account rows of legacy type 0, which do not exist after DB version 17, so encrypted account xprivs stay in the acct bucket. They are undecryptable once cpriv is deleted, except accounts with their own passphrase, which remain recoverable. Imported-key private fields are removed. Only tests call this method.

## QK-0033 — Private/public decided by key data, not version prefix; no IsPrivate checks

Spec: [02](specs/02-address-manager.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:576-596; wallet/udb/addressmanager.go:3103,3163-3164,1409-1410

NewKeyFromString treats a key as private iff the key-data byte is 0x00 and accepts either version prefix. createWatchOnly and ImportXpubAccount never check IsPrivate, so a private key string would be stored encrypted under the PUBLIC crypto key. Whether upper layers reject this is unverified.

Confirmation (2026-11-19, ADR-0017): run in a scratch copy of dcrwallet at the pin, not kept in the repository. `wallet.CreateWatchOnly` given an extended private key (`sprv…`) succeeds; the opened wallet reports watching-only and `AccountXpub(0)` returns the private key. `ImportXpubAccount` does reject private keys (wallet/wallet.go:3895-3896), but neither `--createwatchingonly` (walletsetup.go:356) nor gRPC `CreateWatchingOnlyWallet` (internal/loader/loader.go:163) checks. An upstream-report candidate (ADR-0017, S5).

Disposition for `Manager.ImportXpubAccount` (2026-11-19): reproduced (Rule 1): `purse_udb::Manager::import_xpub_account` checks neither that the key is public nor its network, as Go's does; dcrwallet's wallet layer refuses a private key before the call, which belongs to the wallet crate. The oracle runner hands it neutered keys only, so the private-key case is not compared. The watching-only creation half waits for `InitializeWatchOnly`.

## QK-0034 — Argon2 thread count wraps to 0 at 256+ CPUs and Go panics on bad stored params

Spec: [02](specs/02-address-manager.md). Source: kdf/kdf.go:30-39; x/crypto@v0.57.0/argon2/argon2.go:106-111

NewArgon2idParams uses uint8(min(NumCPU, 256)), which is 0 on machines with >= 256 logical CPUs; argon2 panics on 0 threads or 0 time. The stored thread count otherwise depends on the creating machine and changes the KDF output, so it must be honoured.

## QK-0035 — Wrong passphrase to Unlock locks an unlocked wallet; wallet lock locks unique-passphrase accounts

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:357-377,1533-1542,1561-1568

Unlock on an already-unlocked manager compares a keyed BLAKE2b hash; mismatch calls lock() before returning Passphrase. lock() zeroes acctKeyPriv for every cached account including those with their own passphrase, and Unlock never restores those.

Confirmed by the oracle (2026-11-19): corpus script `02-locking` of `crates/purse-udb/tests/data/opscripts` (an unlocked wallet given a wrong passphrase returns the bare `invalid passphrase` and is locked; a locked one returns `secretkey.DeriveKey: invalid passphrase`), also pinned by the port of upstream's `testLocking` (`crates/purse-udb/tests/upstream.rs`) and QK-0655. Disposition of the first half (project owner, 2026-11-20; ADR-0012, addendum of that date): reproduced (ADR-0012 Rule 1), as dcrwallet's documented and tested behaviour; clients see the lock state and the error. It is not an ADR-0012 Rule 7 case. Before the ruling the entry put it to the owner under Rule 11, with this disposition proposed. The outcome, a wallet that cannot sign until it is unlocked again, is the one the second half of Rule 7 names as it reads since 2026-11-19 (ADR-0012, addendum "Decision by the project owner: Rule 7 and funds unavailable until a restart": a Go defect that leaves funds unavailable until a restart or a manual unlock is fixed by default, and while a case waits for the owner's ruling the code applies the fix). The code does not apply it here, because the behaviour is not a defect: upstream documents it (`Unlock`'s comment, wallet/udb/addressmanager.go:1510-1516: any failure leaves the manager locked, even if it was unlocked) and tests it (wallet/locking_test.go:61-85, `testLockOnBadPassphrase`) as intended, and the owner ruled it intended behaviour, as proposed. The second half (accounts with their own passphrase locked by the wallet lock) waits for per-account passphrases, which `purse-udb` does not write yet; `Inner::lock` already drops every account's key.

## QK-0036 — Reserved imported account is inconsistent

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:494-499,567-602,1857-1861

Its acct row is type 1 with empty keys, its acctvars counters are 0, AccountProperties reports type 0 and zero indexes without reading the DB, loadAccountInfo always fails on it with Crypto `missing nonce`, and accountHasPassphrase swallows that failure.

Confirmed by the oracle (2026-11-19): corpus script `01-create-open` of `crates/purse-udb/tests/data/opscripts` (its `AccountProperties` with type 0 and counters 0, `AccountExtendedPubKey`'s `Invalid`, `AccountHasPassphrase` false and false) and the export's `[accounts]` row (type 1, empty keys, counters 0). Disposition: reproduced (Rule 1).

## QK-0037 — Watching-only wallets store a 'private' master key from the public passphrase

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:3129-3171,2540-2541

createWatchOnly derives masterKeyPriv from the public passphrase, writes mpriv and cpriv, and stores account 0's private field as the xpub string encrypted under the private crypto key. HavePrivateKey still returns true for BIP0044 chained addresses on watching-only wallets.

Confirmed by the oracle (2026-11-22): corpus script `16-watching-only` of `crates/purse-udb/tests/data/opscripts` (`HavePrivateKey` true for a derived address of account 0, `PrivateKey` of it `wallet locked: <name>`) and the exports' `[masterkeys]` and `[cryptokeys]` (both private rows present) and `[accounts]` (account 0's private field present), equal on both sides; the generated watching-only scripts do the same at random. The "private" field holds the account key's string as it was given: an extended public key, or the extended private key itself when `createWatchOnly` is given one (QK-0762). Its master key derives from the public passphrase given at creation, and a public `ChangePassphrase` rewrites only `mpub` and `cpub` (wallet/udb/addressmanager.go:1135-1146), while a private one is refused on a watching-only wallet and a conversion of one returns at once; so after any number of public changes the creation's public passphrase (by default the well-known `public`) no longer opens the wallet but still opens `cpriv` and with it account 0's key string, and no call re-protects that copy. Confirmed (2026-11-22) by `public_change_leaves_account_0_open_to_the_creation_passphrase` in `crates/purse-udb/tests/oracle.rs`, which opens the field after two public changes, for an extended public key from Go's export and dcr-purse's alike, and for an extended private key from Go's export alone, dcr-purse refusing to create that wallet (QK-0762, since its decision of 2026-11-22). Disposition: reproduced (Rule 1: `HavePrivateKey` decides what the wallet layer reports, and the rows show in the logical export). For an extended public key the field holds only public data, so no secret moves and Rule 6 does not apply, though the old public passphrase keeps reading the account key a public change was meant to protect (the account's addresses, a privacy matter, not funds). For an extended private key it is the spending key, and the question is QK-0762's (its Rule 6 analysis covers this copy), decided by the project owner on 2026-11-22: dcr-purse refuses to create a watching-only wallet from an extended private key (ADR-0012 Rules 6 and 11), so this copy holds a spending key only in Go's wallets. `purse_udb::Manager::create_watch_only` derives both master keys from the public passphrase and seals the account key's string under the private crypto key, and `purse_udb::Manager::change_passphrase` leaves both as Go leaves them. `watching_only_wallet_answers_as_the_seed_wallet` in `crates/purse-udb/tests/properties.rs` opens that field with the public passphrase and finds the account key's string, and after a public change still opens it with the creation's passphrase and not with the new one.

## QK-0038 — RenameAccount checks existence before validity

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:2352-2360

Renaming to the reserved name `imported` returns Exist (it is in the name index) rather than Invalid, and renaming an account to its current name fails with Exist.

Confirmed by the oracle (2026-11-19): corpus script `05-accounts` of `crates/purse-udb/tests/data/opscripts` (renaming to `imported`, to another account's name and to the account's own name give `Exist`; to the empty name `Invalid`). Disposition: reproduced (Rule 1): `purse_udb::Manager::rename_account`.

## QK-0039 — MarkReturnedChildIndex doc disagrees with code; marking on unknown account panics

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:1911-1917,1945-1968

The comment says lower indexes are written; the code only raises the value or replaces the sentinel, and treats any branch other than 1 as external. MarkUsedChildIndex/MarkReturnedChildIndex dereference acctvars/<acct> without a nil check, so an unknown account panics in Go.

Confirmed by the oracle (2026-11-19): corpus scripts `06-addresses` and `09-hardened-records` of `crates/purse-udb/tests/data/opscripts` and the generated scripts compare both methods' counters from the "none" value and at 0xFFFFFFFF and 0x80000000, branches other than 0 and 1 included; `counters_follow_gos_rules` in `crates/purse-udb/tests/properties.rs` checks a model of Go's rules over random marks. Disposition of the first half: reproduced (Rule 1): `MarkReturnedChildIndex` only raises the value or replaces "none" and takes every branch but 1 as external. Second half: `MarkUsedChildIndex`, `MarkReturnedChildIndex`, and `MarkUsed` on a derived address whose account has no row (recorded by `RecordDerivedAddress`, which checks no account), panic in Go with a nil dereference; the oracle records the panics (`divergences_from_go_are_as_recorded` in `crates/purse-udb/tests/oracle.rs`). Not reproduced (ADR-0012 Rule 2(a)): `purse-udb` returns kind `IO`, the kind of the methods' other read failure, with dcr-purse's own text `no account <n>` (PARITY.md, `purse-udb`). The generated scripts mark only accounts that exist.

## QK-0040 — ImportPrivateKey zeroes the caller's WIF; PrivateKey on imported key has no lock check

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:1268-1270,2505-2509; dcrd/dcrutil/v4@v4.0.3/wif.go:183-187

After encrypting, ImportPrivateKey zeroes the slice returned by WIF.PrivKey (documented read-only), destroying the WIF. PrivateKey for an imported-key row decrypts with the zeroed crypto key when locked and returns kind Crypto, not Locked.

Confirmed by the oracle (2026-11-19): corpus script `07-imports` of `crates/purse-udb/tests/data/opscripts` (`PrivateKey` of an imported key on a locked wallet, before and after a reopen, returns `encryption/decryption error: decrypt imported privkey: cryptokey.Decrypt: encryption/decryption error`). Disposition of the second half: reproduced (Rule 1): `purse_udb::Manager::private_key` opens an imported key with whatever key it holds, the zero key while locked, as Go does. First half: not reproduced: `purse_udb::Manager::import_private_key` borrows a `purse_dcrutil::Wif`, which never hands out its key bytes mutably; the zeroing shows only to a Go caller holding the WIF (the library API, no surface under Rule 1), and dcrwallet's callers discard it after the import (PARITY.md, `purse-udb`).

*Signing (2026-11-30): the second half reaches the wallet's signing calls unchanged, `SignTransaction`'s per-input error, `CreateSignature`, `SignHashes` and `SignMessage` returning kind `Crypto` for an imported key while locked; equal to Go's records in the signing scripts of `crates/purse-udb/tests/data/signscripts` (`signing_scripts_match_go`).*

## QK-0041 — ImportVotingAccount oddities

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:2181-2318,643-645

Encrypts the xpriv under the zeroed private crypto key when the wallet is locked/watching-only and overwrites it in the same transaction; does not check the key's network (a foreign-network key is stored and the account then never loads); importAccount has no account-number wraparound check, unlike ImportXpubAccount. A locked voting account's AccountExtendedPrivKey returns Invalid `imported xpub account has no extended privkey` instead of Locked.

Confirmed by the oracle (2026-11-22) where an input reaches it: corpus scripts `21-voting-account`, `22-voting-watching-only` and `23-voting-convert` of `crates/purse-udb/tests/data/opscripts` import voting accounts into locked, unlocked and watching-only wallets (Go's first seal under the zeroed key leaves no trace in the committed row, and the exports are equal), and a locked voting account's `AccountExtendedPrivKey` gives Go's `Invalid` text on both sides. Dispositions, for `purse_udb::Manager::import_voting_account`: the seal under the private crypto key in whatever state it is in, reproduced (it draws its nonce and can fail with Go's text, and no committed row ever holds it; where Go holds a nil key after a live conversion, QK-0765); the key's network not checked, reproduced, as for `ImportXpubAccount` (QK-0033; the oracle runner parses keys for the script's network, so no script passes another network's key); `AccountExtendedPrivKey` of a locked voting account, reproduced. The account number: Go's `account++` after `fetchLastImportedAccount` wraps from 0xFFFFFFFF to 0, and the import then overwrites account 0's row with the voting account (its keys gone from the file) and records 0 as the last imported account, which `fetchLastImportedAccount` then refuses; not reproduced (ADR-0012 Rule 7: account 0's keys lost from the wallet): dcr-purse refuses with `ImportXpubAccount`'s `invalid operation: exhausted possible imported accounts` and writes nothing (PARITY.md, `purse-udb`; `voting_account_numbers_never_wrap_onto_account_0` in `crates/purse-udb/tests/properties.rs`). Go's side of the wrap is read from the source (`wallet/udb/addressmanager.go:2278-2282`) and not run: no script reaches 2^31 imported accounts, and the oracle runner cannot set the last imported account directly.

## QK-0042 — Row parsers have no bounds checks

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressdb.go:518-537,745-757,1111-1133,1190-1268

Account and address row deserializers trust embedded length fields; oversized lengths panic in Go (slice bounds) and trailing bytes after the account envelope are ignored. A port must return errors and pick a kind.

Disposition for `purse-udb`'s rows (2026-11-19): dcr-purse's store has its own layouts, typed by `purse-store`, and the one value `purse-udb` decodes itself, an account's key material (`purse_udb::addrmgr::AccountKeys`), is decoded with every length checked: a malformed value fails with kind `IO` and dcr-purse's own text (ADR-0012 Rule 2(a)), never a panic (`crates/purse-udb/tests/properties.rs`). No dcr-purse writer produces one.

## QK-0043 — Data races and non-transactional cache

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:551-568,1453-1469,1122-1128,609-651

AccountProperties and AccountHasPassphrase hold only the read lock while inserting into the account cache; Lock reads watchingOnly without the mutex. Cache/key-state mutations (ChangePassphrase, RenameAccount, SetAccountPassphrase, coin type upgrade) are applied inside the caller's DB transaction and are not undone if the commit fails. Cached key pointers are returned to callers, not copies.

Disposition for the address manager (2026-11-19): the races are not reproduced (ADR-0008): `purse_udb::Manager` takes its write lock where Go's `AccountProperties` and `AccountHasPassphrase` insert into the cache under the read lock, and its watching-only flag is an atomic, written only under the write lock by `convert_to_watching_only` (2026-11-22) and read under the lock by every method that takes it (`Lock` included, which Go checks without the mutex), so it cannot change under such a method. Key-returning methods return owned copies, not the cached keys (PARITY.md, `purse-udb`). The non-transactional cache is QK-0733's, not reproduced by the owner's decision: an account is cached only from a read snapshot, and an account's name is read from its row, never cached, so `RenameAccount` and `NewAccount` change only the store (`loads_in_a_rolled_back_transaction_are_not_cached` in `crates/purse-udb/tests/properties.rs`). `SetAccountPassphrase` (2026-11-22) drops the cached account and caches it again only from a snapshot that holds the new sealed key, and ties the key it leaves unlocked to that sealed value (QK-0733's addendum of that date). `ChangePassphrase` (2026-11-22) installs its new master key, sealed crypto key and passphrase hash only after its own transaction commits (QK-0733's addendum of that date).

For the coin type upgrade: Go replaces account 0's cached keys before the caller's transaction commits and leaves the old ones unzeroed (spec 02 section 5.10 step 9). `purse_udb::Manager::upgrade_to_slip0044_coin_type` drops the cached entry instead (its keys are wiped on drop), and account 0 is loaded again at its next use; after the upgrade it is cached only from a snapshot that no longer holds the legacy coin type key, so a read transaction begun before the commit cannot put the legacy keys back (`coin_type_upgrade_keeps_memory_with_the_store` in `crates/purse-udb/tests/properties.rs`). The upgrade still opens the new keys inside the call, with Go's texts, so a sealed key that does not open fails it as in Go. Not observable: every result after the upgrade is equal (corpus scripts `10`, `11`; the generated scripts).

## QK-0044 — RecordDerivedAddress overwrites and SyncAccountToAddrIndex can wrap

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:2330-2338,2028-2053

RecordDerivedAddress writes a chained row unconditionally, replacing any existing row (including imported keys/scripts) for that HASH160. SyncAccountToAddrIndex's loop, if child 0 is an invalid child, decrements to 0xFFFFFFFF and fails with ErrDeriveHardFromPublic.

Confirmed for the overwrite by the oracle (2026-11-19): corpus scripts `06-addresses` and `07-imports` of `crates/purse-udb/tests/data/opscripts` record derived addresses over an imported key's row and over existing derived rows, and the generated scripts record the public keys of imported keys; results, `[addresses]` and `[orphans]` are equal. Disposition: reproduced (Rule 1): `purse_udb::Manager::record_derived_address` replaces any row, as Go does (the index entries it leaves are QK-0757). The wraparound of `SyncAccountToAddrIndex` is reproduced in code (`purse_udb::Manager::sync_account_to_addr_index` decrements with wrapping arithmetic past an invalid child 0) but no seed reaching it is known, so it is not tested.

## QK-0045 — ForEachAccount order is not numeric

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressdb.go:698-708

Accounts are iterated in bbolt bytewise order of their little-endian keys: 0, 0x80000000, 256, ..., 1, 0x80000001, ..., with the reserved imported account (FF FF FF 7F) near the end. Any RPC that lists accounts without sorting exposes this order.

Disposition (2026-11-19): reproduced (Rule 1) by `purse-store`'s little-endian `accounts` key, whose order is this one (`crates/purse-store` documentation, `AccountKey`); `purse_udb::Manager::for_each_account` returns the store's order. Confirmed by the oracle (2026-11-19): corpus script `05-accounts` of `crates/purse-udb/tests/data/opscripts` (`ForEachAccount` over accounts 0 to 3, two imported xpub accounts and the reserved account, before and after a reopen: `[0, 2147483648, 1, 2147483649, 2, 3, 2147483647]`).

## QK-0046 — Regnet legacy and SLIP0044 coin types are both 1

Spec: [02](specs/02-address-manager.md). Source: dcrd/chaincfg/v3@v3.3.0/regnetparams.go:542-543; wallet/udb/addressmanager.go:737-768

Both key pairs and both account-0 rows hold identical keys under different nonces; the coin type upgrade's 'already upgraded' test cannot distinguish the states and a second upgrade is stopped only by the returned-address check (counters are 0 after the first).

Confirmed by the oracle (2026-11-19): corpus script `03-regnet` of `crates/purse-udb/tests/data/opscripts` compares creation on regnet, whose two `[cointypes]` records then hold the same extended public key, and `13-regnet-upgrade-twice` upgrades a regnet wallet, after which `CoinType` still answers 1 and a second upgrade passes the coin type check and fails with `invalid operation: wallets with returned addresses may not be upgraded to SLIP0044 coin type` on the zeroed counters (QK-0027). Disposition: reproduced (Rule 1).

## QK-0047 — vsphostindex is declared as a wtxmgr root key but is not one

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:162; wallet/udb/vsp.go:53-65; wallet/udb/upgrades.go:1590

The variable rootVSPHostIndex sits in the wtxmgr root-key block but is only ever read/written inside the top-level `vsphost` bucket as a be32 counter. Implement it there.

`purse-store` keeps no counter row: hosts are never deleted and each new id is the highest plus one, so the last key of `vsp_hosts` serves (`WriteTx::add_vsp_host`; ADR-0003, addendum "The remaining records, as built", Open point R2, accepted as recommended by the project owner on 2026-11-21: when `purse-udb` ports the VSP records, it is to reach `SetVSPHost` and `SetVSPPubKey` only through `add_vsp_host`, and its operation-script generator is not to draw them alone; neither is written yet).

For `purse_udb::vsp` (2026-11-26): `set_vsp_ticket` is the only writer of a host, through `add_vsp_host`; `SetVSPHost` and `SetVSPPubKey` are not ported, and the Rust runner refuses `udb.set_vsp_host` and `udb.set_vsp_pub_key` as not ported. `GetVSPHost(0)` answers the empty host upgrade 23 seeds, which the store does not keep. The operation-script generator (`crates/purse-udb/tests/support/auxgen.rs`) draws neither operation. *The two writers stay unported, a recorded divergence (decided, project owner, 2026-11-28).*

## QK-0048 — Unchecked slicing panics on inconsistent rows

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:55-56,359; wallet/udb/txmined.go:2681; wallet/udb/txdb.go:1392-1394,1711-1713

extractRawUnminedTx(nil) panics; it is reached when an `mi` row names a tx missing from `m` (InsertMemPoolTx vote/revocation path, Store.UnspentTickets) or an `m` value is shorter than 8 bytes (PruneUnmined). Many extract*/fetchMultisigOut* helpers and the header field extractors also have no length checks. removeDoubleSpends/RemoveUnconfirmed report the same dangling reference as IO 'tx record len 0' instead.

Disposition for `Store.UnspentTickets` (2026-11-23): not reproduced (ADR-0012 Rule 2(a): `UnspentTickets` returns an error, and the nearest comparable failure is corrupt stored data, `IO`). Go's `serializedSpender == nil` test after `extractRawUnminedTx` is dead, since the slice panics first (spec 04, the panic table); `purse_udb::txstore::TxStore::unspent_tickets` returns `IO` for an unmined-inputs entry naming a spender with no unmined record, as `insert_mem_pool_tx` does for the same dangling reference (PARITY.md, `purse-udb`, items (2) and (17)). No operation of either side writes the entry without its record, so no script reaches it; `unspent_tickets_follow_ticket_matured_and_refuse_a_dangling_spender` in `crates/purse-udb/tests/txstore.rs` writes the entry directly and pins the `IO`, and the Rust runner lists `store.unspent_tickets` with `IO` among its panic stand-ins.

## QK-0049 — Unmined credit iterator leaves OpCode and IsCoinbase unset

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1619-1636

unminedCreditIterator.readElem sets Index, Amount, Change, HasExpiry only. CreditRecord.OpCode is 0 (not OP_NOP10 0xb9) and IsCoinbase false for every unmined credit regardless of the stored flags; mined credits report the expanded opcode.

## QK-0050 — readRawBlockRecord prints the key length for a short value

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:312-314

The 'block record len %d' error raised for a too-short value formats len(k) instead of len(v).

## QK-0051 — fetchMultisigOut error text is unformatted

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1809-1814; errors/errors.go:187-211

errors.E(errors.IO, "multisig output key len %d", len(k)) does not format; the message is the literal string containing %d and the length argument is dropped. Same for 'multisig output len %d'.

## QK-0052 — spendCredit writes a row even when the credit does not exist

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:942-954

No existence check: for a missing key it stores a 94-byte value with amount 0, flags 0x01 and the spender key, and returns amount 0. Only reachable with a broken unspent index.

## QK-0053 — unspendRawCredit leaves the stale spender key and widens legacy values

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:942-974

Only bit 0 of the flags is cleared; bytes [9:81] keep the previous debit key. Both spendCredit and unspendRawCredit copy the old value into a fresh 94-byte buffer, permanently zero-extending short legacy rows. Must be reproduced for byte-identical rows.

## QK-0054 — Multisig spend/unspend clobbers the stake-tree flag

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1896-1910

setMultisigOutSpent assigns v[22]=0x01 and setMultisigOutUnSpent assigns v[22]=0x00, discarding bit 1 (stake tree). After either, the output reads back as regular tree.

The tree reaches a client: `redeemmultisigouts` passes each listed output's tree on to the redemption (internal/rpc/jsonrpc/methods.go:4196-4204). `purse-store`'s multisig row keeps the stake-tree flag apart from the spent flag, so either outcome can be written; the disposition is for Phase 3 (ADR-0003, addendum "The remaining records, as built", Open point R4). *Decided 2026-11-21 (project owner, as recommended; ADR-0003, addendum of that date): the disposition is made in Phase 3 with an oracle run of `redeemmultisigouts`, under ADR-0012 Rule 1; until then it stays open.*

For `purse_udb::txstore` (2026-11-24, the commitment and multisig slice): reproduced, as the code stands, under ADR-0012 Rule 11's interim (the 2026-11-21 decision left the disposition to an oracle run of `redeemmultisigouts`, an RPC no dcr-purse crate has yet): `TxStore::spend_multisig_out` and the unspend of `rollback` and `remove_unconfirmed` (`multisig.rs`, `mark_unspent`) clear the row's stake-tree flag. Confirmed by the oracle on simnet: corpus script `36-txstore-multisig` (`crates/purse-udb/tests/data/opscripts`), records 56 to 58 (a stake-tagged P2SH output, `tree` 1 while unspent at record 26, spent: `tree` 0), 114 to 123 (another stake-tagged output, recorded unmined, `tree` 1 at records 117 and 120 while an unmined transaction spends it, and `tree` 0 at record 122 once `RemoveUnconfirmed` of that transaction has marked the unspent record unspent again) and 124 to 136 (a third, mined and credited, `tree` 1 at records 129 and 133 while a mined transaction debits it, and `tree` 0 at record 135 once `Rollback` of that transaction's block has restored the debit and marked the record unspent), every record and the final export equal on both sides. (Records 61 to 63, which the first version of this paragraph cited for the unspend, unspend an output whose flag the spend at record 56 had already cleared, so they show nothing about it.) *Pending owner* (crate `txstore`, choice 12): recommended to keep the store reproducing Go and to decide with `redeemmultisigouts`'s oracle run when the RPC is ported. *Decided (project owner, 2026-11-28): the disposition and the oracle run of `redeemmultisigouts` move to Phase 7, when the RPC is ported; until then the store keeps reproducing Go.*

*2026-12-07 (Phase 7): confirmed live through `redeemmultisigouts` against Go `dcrwallet 54b85b33` (`tools/oracle/cmd/jsonrpc` in `crates/purse-udb/tests/jsonrpc_shape_sweep.rs`, funded multisig/redeem differential): both sides produce identical `redeemmultisigouts` output and raw transaction bytes; the store and `redeemmultisigouts` keep reproducing Go under ADR-0012 Rule 1 / Phase 7 OQ7 (a).*

## QK-0055 — setMultisigOutUnSpent zeroes only 31 of 32 spender-hash bytes

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1904-1910

copy(v[67:98], empty[:]) leaves byte 98 (last byte of the previous spender hash) untouched; the spender index is set to 0xFFFFFFFF.

Not representable in dcr-purse's store, and not observable (ADR-0003, addendum "The remaining records, as built"): `purse-store`'s multisig row writes an unspent record's spender bytes as zeros. Every reader at the pin reads the spender only while the spent flag is set (`wallet/multisig.go:78-83`; the logical export, ADR-0001 6.19); `GetMultisigOutput` returns `SpentBy` and `SpentByIndex` regardless, so the operation scripts' result gives them only while `spent` is true, on both sides (`tools/oracle/cmd/oprunner/ops_store.go`, `store.get_multisig_output`; ADR-0002 section 4, note of 2026-11-24), and `purse_udb::txstore::MultisigOut::spender` is an `Option` (2026-11-24).

## QK-0056 — tix rows are never deleted and their value is unused

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1715-1746; wallet/udb/txunmined.go:118-128; wallet/udb/upgrades_test.go:279

No delete helper exists for the tickets bucket; pruned or abandoned unmined tickets keep their row (OwnTicket stays true). The 4-byte picked-height value is always -1 and is read only by a test.

## QK-0057 — Dead duplicate-edge check and random order in dependencySort

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/kahnsort.go:23-47,75-95

makeGraph's 'skip duplicate edges' loop compares recorded child hashes against the parent hash and never matches, so one edge is added per input; the sort stays correct because in-degrees are over-counted consistently. Order among independent transactions follows Go map iteration and differs per call.

## QK-0058 — InsertMemPoolTx uses two notions of tx type and ignores Unpublished on re-insert

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:31-34,53,101-106

The vote/revocation conflict exception uses caller-supplied rec.TxType; the stakebase skip and tix insert use a freshly computed stake.DetermineTxType. Re-inserting an existing unmined tx returns nil without touching the `up` marker.

## QK-0059 — PruneUnmined under-reports removals and its errors are swallowed by the caller

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:400-409; wallet/chainntfns.go:255-259

The returned list holds only directly selected hashes, not descendants removed recursively, so no removal notification is sent for those. On a mid-way error earlier removals stay in the transaction, and the wallet logs the error and still commits. A tx both selected and removed as a descendant is processed twice.

## QK-0060 — RemoveUnconfirmed trusts its arguments

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:181-280; wallet/udb/txmined.go:1661-1686

It never checks the tx is in `m`, deletes `mi` rows for all inputs without comparing the recorded spender (including a vote's never-written stakebase key), and for votes/revocations writes cmu=00 for every tracked commitment, re-creating a row a mined spender had deleted. It never touches `tix`.

For the ticket commitments (2026-11-24, the commitment and multisig slice): reproduced by `purse_udb::txstore::TxStore::remove_unconfirmed` (ADR-0012 Rule 1): removing a vote or revocation, mined or not, writes every tracked commitment's unspent entry with the flag clear, re-creating one its mined redemption deleted, and the commitment counts as locked again. Confirmed by the oracle on simnet: corpus script `35-txstore-commitments`, records 77 to 83 (a vote mined in block 4 and redeemed, its ticket's two commitments no longer locked; `RemoveUnconfirmed` of the mined vote: both locked again, 1,100 and 900 atoms), every record and the final export equal on both sides. In the wallet's own flows a mined vote or revocation removes the unmined one as a double spend inside `InsertMinedTx`, before `RedeemTicketCommitments` deletes the entries, so the re-creation needs a removal outside those flows; not an upstream-report candidate.

## QK-0061 — ImportCFiltersV2 is permissive and returns unwrapped errors

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/cfilters.go:34-67; wallet/udb/txdb.go:1988-1990

No header-commitment check, `havecfilters` is not updated, block-iterator decode errors surface as NotExist 'block height of %d unknown', and gcs parse errors and the cf Put error are returned without a wallet error kind.

## QK-0062 — Stack trace printed to stderr on short tx-record key

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:578-604

readRawTxRecordHash, readRawTxRecordBlockHeight and readRawTxRecordBlock call debug.PrintStack() before returning IO 'tx record key len %d'.

## QK-0063 — Comments disagree with code

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:717-721,1435-1440,915-916,2168-2169; wallet/udb/upgrades.go:419-429

Credit comment calls [81:86] a 5-byte optional script location but the value is always 94 bytes with fields to offset 94; unmined-credit comment omits the OP_TGEN tag; fetchRawCreditScriptLength doc says it returns the offset; createStore claims to create 'the latest db version' but creates the v1 layout (with obsolete `sc`, without tix/cf/cmt/cmu/up); votingPreferencesUpgrade comment names ticketsagendaprefs but creates agendaprefs.

## QK-0064 — Zero Go time is stored as a negative second count

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:524; wallet/udb/txmined.go:361; wallet/udb/upgrades.go:1680-1685

Times are be64(uint64(t.Unix())) in whole seconds; time.Time{} becomes ff ff ff f1 88 6e 09 00. The v26 upgrade stores this in `birthstate` and tests insert records with a zero received time.

## QK-0065 — Dead dbVersion branches in credit codecs

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:782-789,895-904,1471-1478

valueUnspentCredit, valueUnminedCredit and fetchRawCreditHasExpiry switch on dbVersion (bit 4 for v8, bit 6 for >=9, nothing below 8) but every call site passes DBVersion=26.

## QK-0066 — Has-expiry bit is lost when an unmined credit is mined (cross-reference)

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txmined.go:1133-1181

moveMinedTx rebuilds the mined credit from a struct whose hasExpiry is never assigned, so bit 0x40 is clear in the resulting `c` row even if the `mc` row had it. Code is in txmined.go but it determines persisted credit bytes.

## QK-0067 — Inconsistent error wrapping

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:455-458,1988-1990; wallet/udb/agendas.go:64-80

deleteBlockRecord and putRawCFilter return the driver error as is, while sibling helpers wrap in IO; exported agenda setters wrap every failure in IO.

For `purse_udb::agendas` (2026-11-26): both setters wrap every failure in `IO`, as Go's do, confirmed by the oracle (`auxiliary_records_at_the_key_limit_match_go`: an agenda id whose version ‖ agenda key is over bbolt's limit, wallet-wide and for a ticket). Disposition: reproduced (Rule 1).

## QK-0068 — existsUnpublished stricter than the writer

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:1401-1412

A transaction is unpublished only if the `up` value is exactly one non-zero byte; a zero byte or a longer value means published. Only 01 is ever written.

## QK-0069 — nil versus empty slices

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:324-335,400-410; wallet/udb/kahnsort.go:75-95

UnminedTxHashes returns a nil slice for an empty set; PruneUnmined returns a non-nil empty slice on success and nil on scan errors; dependencySort returns a non-nil empty slice.

## QK-0070 — Iterator error paths differ

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:386-391,424-430,1069-1073

blockIterator.next drops its cursor without closing on a decode error, prev closes it, and the credit/debit/unmined-credit iterators keep the cursor usable after an error (a further next() continues with the following row).

## QK-0071 — Example tests are never executed

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txexample_test.go:19,107

ExampleStore_Rollback and Example_basicUsage take a *testing.T parameter, so go test runs them neither as examples nor as tests.

## QK-0072 — Reverse block iterator depends on a bbolt cursor property

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:363-433; bbolt@v1.3.12/cursor.go:117-133,212-277

makeReverseBlockIterator seeks to ff ff ff ff (past the last key, returning nil) and then calls Prev, relying on bbolt leaving the cursor positioned so that Prev yields the last key.

## QK-0073 — Unspent ticket commitment iterator errors are silently dropped

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:2124-2159, wallet/udb/txmined.go:3519-3544

`unspentTicketCommitsIterator.next` reassigns `it.err` on every step and leaves the cursor open on error; its only consumer `balanceFullScan` checks `it.err` inside the loop body (always nil there) and never after the loop, so a malformed `cmu` row or a `cmu` key without a 12-byte `cmt` row truncates `LockedByTickets`/`Total` with no error. The message "ticket commitment amount %d" is unreachable.

For `purse_udb::txstore` (2026-11-24): not representable (ADR-0012 Rule 4): the `Locked` balance is a running sum kept with every write of an unspent commitment entry (`commitment.rs`), which is written only for a commitment the store holds and deleted with it, so no entry without its commitment exists to truncate the sum; a row that does not decode is the store's `IO` error. The property tests hold both (`check_commitment_rows`, the balance recomputation in `crates/purse-udb/tests/txstore.rs`).

## QK-0074 — appendRawBlockRecord appends after trailing bytes

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:266-274

The new transaction hash is appended at len(v), not at 47+32n, while the count is incremented; a block record carrying excess bytes (accepted by readers) gets those bytes reinterpreted as a transaction hash.

## QK-0075 — Absent nested bucket panics

Spec: [03](specs/03-txstore-formats.md). Source: wallet/internal/bdb/db.go:49-55, wallet/internal/bdb/db.go:100-111, wallet/udb/agendas.go:55-57

The bbolt driver returns a nil interface for a missing bucket and every txdb/txunmined/cfilters helper calls a method on it without a check; only `agendaPreferencesTy.ticketPreference` nil-checks a bucket.

## QK-0076 — upgradeToVersion3 does not validate block records

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:2382-2425

A legacy `b` value shorter than 42 bytes panics on `kvp.v[:42]`; values of 42-45 bytes are widened into records that all later readers reject; an existing height-0 record is kept without comparing its hash to the genesis hash.

## QK-0077 — mi value decoded inconsistently

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txunmined.go:47-48, wallet/udb/txunmined.go:153-157, wallet/udb/txunmined.go:191-195

`InsertMemPoolTx` slices `v[:32]` (panics on short values) while `removeDoubleSpends` and `RemoveUnconfirmed` use the raw value as the `m` lookup key and zero-pad/truncate it into a hash with `copy`.

## QK-0078 — Account-valid bit is always written

Spec: [03](specs/03-txstore-formats.md). Source: wallet/udb/txdb.go:791-792, wallet/udb/txdb.go:1483-1484

`valueUnspentCredit` and `valueUnminedCredit` OR 0x80 into the script-type byte unconditionally; rows with the bit clear can only come from zero-widened legacy values or old software.

## QK-0079 — hasExpiry flag lost when an unmined tx is mined

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:1133-1181

moveMinedTx never sets cred.hasExpiry, so the mined credit is written with flag bit 6 clear even if the unmined credit had it; a later Rollback copies the cleared flag back. Directly-mined inserts keep the flag. Must be reproduced for byte parity; no consumer outside udb was found.

Confirmed by the oracle (2026-11-23): corpus script `32-txstore-credits` (`crates/purse-udb/tests/data/opscripts`) records the unmined credits of a transaction with expiry 500 (`TxDetails` lists them with `expiry` true) and mines it; the mined credits have `expiry` false in `TxDetails` and in the export's `[credits]`, on both sides. Disposition: reproduced (ADR-0012 Rule 1): `purse_udb::txstore::TxStore::insert_mined_tx` clears the flag when it moves an unmined credit (crate `txstore`, `mined.rs`, `move_mined_tx`); pinned by the corpus script and its frozen vectors.

## QK-0080 — moveMinedTx keeps the unmined record bytes

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:1070, 1087-1125

The mined tx record value is the unmined value verbatim, so rec.Received and rec.SerializedTx from the mined notification are discarded. Its debit branch is dead because InsertMinedTx already consumed the unspent entries; only the unmined-input deletes matter.

## QK-0081 — Rollback ignores stake-invalidated buckets

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2018, 2104

For a detached block whose regular tree was invalidated, credits/debits live in ic/id but Rollback only looks in c/d. The block's regular txs return to unmined with no unmined credits and unrestored debits, and ic/id entries are orphaned forever.

Confirmed by the oracle (2026-11-23): corpus script `32-txstore-credits` rolls back a block whose regular transactions' credits had been invalidated; Go's export still lists them in `[credits]` with `inv=1` under the detached block, and the transactions return to the unmined set with no unmined credit on both sides. Disposition: the invalidated credits and debits of a detached block are deleted, not left (ADR-0003 Decision item 5, decided 2026-11-19; PARITY.md, `purse-udb`): dcr-purse's credit key holds the height and not the block hash, so a row left under a height would be read as the next block's at that height. The rest is reproduced: no unmined credit is made from an invalidated credit, and no invalidated debit is restored. The differential leaves out Go's invalidated `[credits]` and `[debits]` records whose block is a detached one (a `sideheader` of its export; `masked_lines` in `crates/purse-udb/tests/support/compare.rs`). What Go does with the rows it leaves when the same block is connected again is QK-0782.

## QK-0082 — Stake invalidation of a same-block wallet spend chain leaves a dangling unspent entry

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:815-881

If tx A (credit) and tx B (spends it) are regular txs of the invalidated block and A precedes B in the block record, A's spent credit moves to ic, then B's debit loop unconditionally writes an unspent entry for A's output pointing at a credit no longer in c. UnspentOutputs and balance scans then fail with IO errors and ForEachUnspentOutpoint panics until re-validation or rollback. Derived from the code; no upstream test covers it.

Confirmed by the oracle (2026-11-23) on simnet: `a_same_block_spend_chain_invalidated_leaves_no_dangling_unspent` in `crates/purse-udb/tests/oracle.rs` (a transaction paying the wallet and a second spending that credit, both mined in one block and recorded in that order, the block then disapproved: Go's `UnspentOutputCount` is one more than the unspent outputs it holds and `AccountBalances` fails with `IO` `missing credit for unspent output`; after a rollback and the block approved again, both sides hold the same rows and exports). Disposition: not reproduced (ADR-0012 Rule 7, which names this entry: a spend wrongly recorded in persisted state, which leaves the wallet unable to compute its balance or list its outputs until the block is validated again, which a disapproved block normally never is): the debit loop of `purse_udb::txstore::TxStore`'s stake invalidation restores the unspent output of a credit only while that credit is live (PARITY.md, `purse-udb`); the test above shows Go's state beside dcr-purse's. An upstream-report candidate (ADR-0012, "Relation to D13": a Rule 7 divergence); reporting is the project owner's.

## QK-0083 — Unmined CreditRecords are under-populated

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txdb.go:1619-1636; wallet/udb/txmined.go:2275-2300

The unmined credit iterator never sets OpCode or IsCoinbase, so TxDetails.Credits of an unmined tx have OpCode 0 (not OP_NOP10) and IsCoinbase false; outputCreditInfo leaves FromCoinBase false for unmined credits. RPC code branches on these fields, so reproduce.

Confirmed by the oracle (2026-11-23): corpus scripts `32-txstore-credits` and `33-txstore-credit-edges` list unmined credits through `TxDetails` (opcode 0, coinbase false) on both sides. Disposition: reproduced (ADR-0012 Rule 1): `purse_udb::txstore::CreditRecord` of an unmined credit carries opcode 0 and no coinbase flag.

## QK-0084 — Credit.BlockMeta.Time and VoteBits are always zero

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2271, 2331-2336; wallet/udb/txquery.go:71, 443-448

outputCreditInfo declares blockTime and never assigns it; TxDetails.Block.VoteBits is never set either. Only TxDetails.Block.Time is populated (from the block record).

## QK-0085 — LockedByTickets pass swallows iterator errors

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:3519-3542; wallet/udb/txdb.go:2124-2159

balanceFullScan checks it.err only inside the loop body, but next() returns false when it sets err, so a malformed unspent-commitment or missing commitment entry silently truncates LockedByTickets and returns nil error.

See QK-0073 (same defect; not representable in `purse_udb::txstore`, 2026-11-24).

## QK-0086 — Nil-slice panics on stale headers

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:990-991, 1223-1224, 1395-1398, 2232-2233

InsertMinedTx and GetMainChainBlockHashes index the block record at the header's height without a nil check. Headers of detached blocks are never deleted, so a stale header above the tip panics instead of returning 'not in main chain'. AddCredit, MainChainTip, Rollback(height-1 missing) have similar unchecked reads.

Oracle confirmation (`tools/oracle/cmd/oprunner`; corpus scripts `06-chain` and `17-resolution-errors`). With the main chain tip at height t, `Store.Rollback(dbtx, h)` for h ≥ t+2 removes nothing, finds no block record at h-1 (`existsBlockRecord`, wallet/udb/txmined.go:2232) and slices the nil value in `extractRawBlockRecordHash` (wallet/udb/txdb.go:337-339): `runtime error: slice bounds out of range [:32] with capacity 0`. h = t+1 succeeds, returns no transactions and leaves the tip unchanged; h = 0 returns Invalid "cannot rollback the genesis block" (txmined.go:1882-1884). `walletdb.Update` rolls the transaction back on the panic, so the database is unchanged. dcrwallet's own callers pass a side chain's fork height at or below the tip (wallet/chainntfns.go:160) or a checkpoint height that has a main-chain hash (wallet/checkpoints.go:53-62), so only a direct udb caller reaches it. `Store.AddCredit` of a regular transaction with a `BlockMeta` whose header is not stored panics the same way (txmined.go:1394-1396; `extractBlockHeaderHeight` of a nil header, :570): `runtime error: slice bounds out of range [128:0]` on amd64 (arm64 prints `[0:0]`). `Store.TicketDetails` of a non-ticket does not panic: it returns nil details and no error (wallet/udb/txquery.go:206-215).

## QK-0087 — Coinbase detection includes treasurybase and treasury spends

Spec: [04](specs/04-txstore-behavior.md). Source: internal/compat/compat.go:19; wallet/udb/txunmined.go:43-83, 103-114; wallet/udb/txmined.go:1943

IsEitherCoinBaseTx accepts any single-input tx with a null prevout. Treasury-spend payouts are flagged coinbase; Rollback drops treasury spends instead of returning them to unmined; and because InsertMemPoolTx registers the null outpoint in unmined inputs for any non-vote tx, a second unmined treasury spend relevant to the wallet is rejected as DoubleSpend (derived, untested).

Oracle confirmation (2026-11-22), on all four networks, by `an_unmined_coinbase_conflicts_with_votes` (`crates/purse-udb/tests/oracle.rs`): a second unmined coinbase, and a second unmined treasury spend, are refused as `DoubleSpend` against the first, and a treasury spend mined into a block and then rolled back is dropped, not returned to the unmined set (the runner's `tx.build` builds a treasury spend: version 3, a signature and key pushed before `OP_TSPEND` on the null input, an `OP_RETURN` and a `tgen`-tagged payment, which Go's runner reports as stake type `tspend`). The same null input makes every vote a double spend while one is unmined, and a mined vote remove it (QK-0780). The treasurybase case was not added to the test.

## QK-0088 — IsUnspentOutpoint is wrong and unused

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2630-2650

It tests that the unspent bucket exists instead of looking up the key, so it returns true for any outpoint not unpublished and not spent by an unmined tx. No caller exists.

Confirmed by the oracle (2026-11-23) on simnet: corpus script `34-txstore-utxo` (`crates/purse-udb/tests/data/opscripts`) asks it of foreign outpoints on an empty store, of credits unmined, unpublished, spent by an unmined transaction and mined, and of outputs that are no credit, with the same answers on both sides (true for every outpoint not unpublished and not spent by an unmined transaction); the generated credit scripts ask it too. Disposition: reproduced (ADR-0012 Rule 1) in `purse_udb::txstore::TxStore::is_unspent_outpoint`, spec 04 D-1 taken as Go behaves with the credit slice (crate `txstore`, choice 6, with the evidence: no caller in dcrwallet at the pin, none exposed by dcr-purse). *Decided (project owner, 2026-11-24): it stays ported as Go behaves, QK-0088 reproduced; nothing in dcrwallet calls it at the pin, and the question is revisited when a caller exists.* Not an upstream-report candidate on its own: no caller exists.

## QK-0089 — PreviousPkScripts is broken and unused

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txquery.go:542-606

With block == nil it passes a 32-byte key where a 68-byte tx-record key is required (IO error plus a stack dump to stderr) and then dereferences the nil block. Only build-ignored tests call it.

Confirmed by the oracle (2026-11-23) on simnet: corpus script `34-txstore-utxo` calls it without a block for a transaction spending an unmined credit (Go: `IO` `tx record key len 32`, with the stack dump on stderr), for transactions spending only mined outputs or none of the wallet's (Go: a panic, nil pointer dereference), and with a block: the debits' scripts in input order, none for a block that does not hold the record or is not the main-chain block at its height, or for a record whose debits were moved to the invalidated table. Disposition: reproduced (ADR-0012 Rule 1) in `purse_udb::txstore::TxStore::previous_pk_scripts`: the same `IO` error, and an `Invalid` error where Go panics (Rule 2; the comparison accepts any error against Go's `Panic`, and a group member may not tolerate it, `store.previous_pk_scripts` among the runner's panic stand-ins); spec 04 D-1 taken as Go behaves with the credit slice (crate `txstore`, choice 6). *Decided (project owner, 2026-11-24): it stays ported as Go behaves, QK-0089 reproduced; nothing in dcrwallet calls it at the pin (only build-ignored tests), and the question is revisited when a caller exists.* The stack dump has no counterpart (no log is written, choice 5).

## QK-0090 — UnspentTickets never returns unmined tickets

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2670-2718

The first test requires an unspent-bucket entry for output 0, which unmined tickets lack, so includeImmature only adds mined-but-immature tickets despite the comment. Tickets spent by an unmined vote on a non-tip block are included and bypass the maturity test.

## QK-0091 — Ticket queries miss unmined spenders of mined tickets

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2800-2817; wallet/udb/txquery.go:221-234

When the ticket's output 0 is a wallet credit, TicketIterator.Next and TicketDetails consult only the credit's mined-spent bit; an unmined vote/revocation is reported only when output 0 is not a wallet credit.

## QK-0092 — UnminedTxs order depends on Go map iteration

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/kahnsort.go:41-45, 75-84

Roots and independent subtrees come out in randomized order; the duplicate-edge check compares an out-edge with the parent hash and never matches (harmless). Only parents-before-children is guaranteed.

## QK-0093 — Genesis cfilter stored with an all-zero key

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:447-449, 473

InsertMissingCFilters skips key derivation for the genesis block, leaving the 16-byte key zero, while ExtendMainChain and ImportCFiltersV2 use the merkle-root prefix.

## QK-0094 — havecfilters checked three different ways

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:208-209, 402, 433, 499-515

ExtendMainChain requires the value to be exactly 0x01; IsMissingMainChainCFilters and InsertMissingCFilters accept any single non-zero byte. GetMainChainCFilters does not verify the start block is in the main chain despite its comment.

## QK-0095 — InsertMinedTx does work before its duplicate check and mixes type sources

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:1243-1327; wallet/udb/txunmined.go:53

Inputs are debited and 'bal' rewritten before the 'record exists' early return; the tx type is recomputed with DetermineTxType while AddCredit, AddTicketCommitment, RedeemTicketCommitments and InsertMemPoolTx's exception trust rec.TxType.

## QK-0096 — MakeInputSource oddities

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:3046-3058, 3104-3186, 3152-3153, 3227-3230, 3253-3254, 3321-3332

Dead deferred cursor cleanup; random phase is not account-aware (wasted tries count against the budget); any account-resolution error aborts selection for all accounts; P2SH/alt-signature credits log at error on each encounter and are never selected; zero-value skip applies to mined credits only; a nil random result ends the loop without enumerating; dead OP_TADD comparisons.

For `purse_udb::txstore` (2026-11-24, the selection slice): reproduced (ADR-0012 Rule 1) by `TxStore::make_input_source` and `InputSource::select_inputs`, confirmed by the oracle on simnet in corpus script `37-txstore-selection` (every record, the bytes drawn and the export equal): the random phase's tries count whatever account the output belongs to (records 81, 84 and 85 draw Go's tries, `drawn` equal); a P2SH output (mined, and unmined at depth 0) is never selected, and a zero-value unmined credit is selected at depth 0 (records 82 and 88, output 2 of `u1`), while a zero-value mined credit is not. The log line is not written (no logger; crate `txstore`, choice 5). Not observable (Rule 5): the nil random result's early end, since `randomUTXO` walks the whole table before answering nil, so a nil answer means no output passes the skip test, and the enumeration it skips would take none of the unspent outputs (the skip test is the same, the random phase's outputs excluded) and no unmined credit (the random phase runs only at a depth other than 0); the account error, since every credit dcr-purse stores records its account (ADR-0003 Decision item 2), so `fetchAccountForPkScript` never resolves a script; the dead cleanup and comparisons. A second defect of the same function, a source asked for everything and then for more than it holds selecting outputs twice, is QK-0788.

## QK-0097 — Multisig flag byte clobbered

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txdb.go:1809-1814, 1896-1910; wallet/udb/txmined.go:1768-1780

Spending assigns the flags byte 0x01 and unspending 0x00, so the stake-tree bit is lost after the first spend; unspending zeroes 31 of 32 spender-hash bytes; fetchMultisigOut's length errors pass a format string to errors.E unformatted; AddMultisigOut for an unmined record over a mined entry silently resets it.

For `purse_udb::txstore` (2026-11-24): the flag byte as QK-0054 (reproduced; pending owner; *reproduced until the disposition in Phase 7: decided, project owner, 2026-11-28*); the 31 zeroed bytes as QK-0055 (not representable, not observable); the unformatted texts as QK-0051 (unreachable with the store's fixed-size rows); the reset of a mined record by `AddMultisigOut` without a block reproduced (ADR-0012 Rule 1) by `TxStore::add_multisig_out`, confirmed by the oracle on simnet: corpus script `36-txstore-multisig`, records 42 to 46 (a record mined in block 2, written again unmined and unspent, then mined again), every record and the export equal on both sides.

## QK-0098 — Unpublished marker handling

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txunmined.go:31-34, 137-143; wallet/udb/txmined.go:1989

A repeated InsertMemPoolTx does not update the marker; SetPublished does not check existence; Rollback does not restore the marker, so a rolled-back tx is treated as published.

## QK-0099 — PruneUnmined return value omits descendants; expiry compares against tipHeight

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txunmined.go:366, 400-409

Only directly queued hashes are returned, not transactions removed recursively; the expiry rule is Expiry <= tipHeight, not tipHeight+1.

## QK-0100 — Rollback treats amount 0 as 'credit already removed'

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:1966, 2061-2063

After unspending a credit, a returned amount of 0 skips balance and unspent restoration, which would also skip genuine zero-value credits (latent: the wallet does not create them). The coinbase branch caches a database slice without copying.

Confirmed by the oracle (2026-11-23): corpus script `33-txstore-credit-edges` spends a zero-value credit and a second credit in one mined transaction and rolls that block back; on both sides only the second credit returns to the unspent set (the unspent count, and the returned transaction's unmined debits, which list only the second input). Disposition: reproduced (ADR-0012 Rule 1) in `purse_udb::txstore::TxStore::rollback`. The uncopied slice of the coinbase branch has no counterpart: the port copies every row it reads.

## QK-0101 — spendCredit fabricates a credit when none exists

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txdb.go:942-974

A missing credit becomes a 94-byte zero-amount spent value; unspendRawCredit and spendCredit always rewrite to 94 bytes.

Disposition, proposed on 2026-11-23 under ADR-0012 Rule 11 (Go does not panic here, so Rule 2 does not cover it, and no other rule fits) and decided as proposed (project owner, 2026-11-24): not reproduced, a divergence on state no operation of dcr-purse's store can reach except through a spender recorded in a block below its funding transaction's, which a consensus-valid chain never holds: `InsertMinedTx` and `moveMinedTx` find the credit through the unspent output, which dcr-purse never keeps without its credit (the row invariants of `crates/purse-udb/tests/txstore.rs`, `check_credit_rows`); stake validation of a block whose invalidated debit names a credit that is not recorded is refused with `IO` before `ExtendMainChain` writes anything, where Go writes a zero-amount spent credit and goes on; `Rollback` of a debit whose credit is missing gives Go's own `IO` text (`missing credit ...`), before any write where Go has written earlier rows (crate `txstore`, `mined.rs`, `rollback_check`). PARITY.md, `purse-udb`. Confirmed by the oracle (2026-11-23) on simnet: `a_spender_below_its_funder_is_refused_where_go_fabricates_a_credit` in `crates/purse-udb/tests/oracle.rs` (a transaction mined in block 1 spending the credit of one mined in block 2; block 2 rolled back, then block 1: both sides fail with `IO` `missing credit ...`, the texts equal but for the block hash inside the 72-byte key, Go's the detached block's and dcr-purse's zero, since its debit keeps the credit's height and not its block's hash and dcr-purse names the main-chain block now at that height, zero when none stands there, so the texts are equal when one `Rollback` covers both blocks and hold another block's hash when one has been connected at that height since; block 1 disapproved and approved again: Go connects the block and writes the zero-amount credit, dcr-purse refuses the extension with `IO` and writes nothing). The property tests (`random_sequences_keep_the_row_invariants`) also reach the `Rollback` case and hold that it writes nothing. No generated script reaches the state (the generator mines a spender only into the tip). `Rollback`'s "missing credit" has a second route, which does not reach the fabrication: a stake transaction's live debit of a regular credit of its own block, once that block is disapproved, where Go and dcr-purse refuse alike with the same text until the block is approved again (QK-0785); stake validation moves back only the block's regular debits, so it never calls `spendCredit` for that debit. While the ruling waited, Rule 11 had the code reproduce Go; it could not here: Go's zero-amount credit is keyed by the funding transaction's detached block, and dcr-purse's credit key (hash, height, index) cannot hold it apart from the credit of the main-chain block at that height, so the refusal, which writes nothing, was kept (crate `txstore`, choice 8, with the alternatives: connecting the block without the credit, or writing a zero-amount spent credit under the height). Recommendation: keep the refusal. *Decided (project owner, 2026-11-24): the refusal (`IO`, before any write) where Go fabricates a zero-amount credit is kept.* Not an upstream-report candidate: no wallet reaches the state.

## QK-0102 — RangeBlocks discards the iterator error

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txquery.go:763-772

A malformed block record ends the walk silently with a nil error, unlike rangeBlockTransactions which returns it.

## QK-0103 — UnspentOutput ignores unmined spends; outputCreditInfo prefers unmined credit

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2248-2264, 2537-2553

UnspentOutput returns outputs already spent by an unmined tx, and outputCreditInfo returns the unmined credit even when a block is supplied; its 'mined and unmined' inconsistency branch is unreachable.

## QK-0104 — UnspentOutputs documents an undefined order but is deterministic

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2461-2531

The doc comment says order is undefined; the implementation is strict key order over two buckets and callers iterate it.

## QK-0105 — Zero-confirmation coin selection ignores the unmined-inputs index for unmined credits

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:3135-3168, 3277-3309 (contrast 2500-2504, 3459-3461)

MakeInputSource filters mined outputs through skip() (which rejects keys spent by an unmined tx) but enumerates unmined credits at minConf == 0 with only the seen/unpublished/stake-tag tests, so an unmined credit already spent by another unmined transaction is selectable; balances and UnspentOutputs do exclude such credits. Derived from reading; needs an oracle test.

Confirmed by the oracle (2026-11-24) on simnet: corpus script `37-txstore-selection`, records 82 and 88 (output 0 of `u1`, spent by the unmined `u3`, selected at depth 0 on both sides, every record and the export equal). Disposition: reproduced (ADR-0012 Rule 1, the default) by `purse_udb::txstore::InputSource::select_inputs`; the property tests of `crates/purse-udb/tests/txstore.rs` (`check_selection`) recompute the selection from the rows with this rule. A transaction authored from such a selection double-spends the wallet's own unmined transaction, which the network refuses; no funds move. An upstream-report candidate under ADR-0017 (it harms dcrwallet's users of zero-confirmation sends); reporting is the project owner's.

*2026-12-01 (slice P6): the selection reaches the sends. A `SendOutputs` at no confirmations can author a transaction from such a credit; `recordAuthoredTx` then fails with `DoubleSpend` (`processTransactionRecord` refuses the spend of an input another unmined transaction spends), after the change address was taken, so the in-memory change cursor stays advanced (QK-0796) and nothing is recorded or published. Reproduced against Go by the hand-written scripts `79` to `82`, operations 182 and 187, two sends at no confirmations in the second session: the record fails with `DoubleSpend` at 187 on simnet, at 182 on testnet3 and at both on mainnet, while regnet's selection under the same stream keys avoids such a credit; the branch cursor is read before and after, every record and export equal.*

*2026-12-02 (slice P9): the same holds for `individualSplit`, on all four networks whatever the selection's order: the hand-written scripts `89` to `92` spend an unmined credit larger than the account's others together with one split and ask the next for more than the others hold, so it takes the spent credit again and fails at its record with `DoubleSpend`, every record and export equal.*

## QK-0106 — ImportCFiltersV2 stores unvalidated filter bytes verbatim

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/cfilters.go:34-67; dcrd/gcs/v4@v4.1.1/gcs.go:539-566

The blob is checked only by gcs.FromBytesV2 (readable canonical varint prefix; empty blob accepted) and then written as key || blob, overwriting any existing cfilter, with the merkle-root key even for genesis (InsertMissingCFilters uses an all-zero key there).

## QK-0107 — RemoveUnconfirmed rewrites multisig records without the 135-byte padding

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txunmined.go:259-263; wallet/udb/txdb.go:1932-1944

It copies the stored value at its stored length before marking it unspent, while every other writer works on a zero-padded 135-byte copy; identical for normal records, divergent (index panic vs silent padding) for short ones.

Not observable in `purse_udb::txstore` (2026-11-24): every record the store holds is a fixed-size row, so `remove_unconfirmed`'s unspend (`multisig.rs`, `mark_unspent`) works on the same record every other writer does.

## QK-0108 — PruneUnmined can report and re-remove a transaction already removed as a descendant

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txunmined.go:355-409

Removal candidates are collected (with deserialized copies) before any removal; a queued child of a queued parent is removed recursively with the parent and then removed again from the queue, repeating idempotent deletes and re-puts, and its hash is still returned. Walk-phase errors return a nil slice, removal-phase errors a partial one.

## QK-0109 — RangeTransactions(-1, -1) reports no mined transactions

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txquery.go:392-421, 524-537; wallet/udb/txdb.go:396-417

Both bounds map to 0x7FFFFFFF, selecting the backward walk, which positions on the tip record and stops immediately because its height is below end; only the unmined batch is delivered.

## QK-0110 — New wallets are created at version 1 and upgraded 25 times

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/initialize.go:45-51; wallet/udb/txdb.go:2168-2170

Initialize writes initialVersion (1) with a v1 layout (usedaddrs bucket, addrpool keys, `sc` bucket, v1 account rows) and then calls Upgrade. The comment on createStore claims it creates the latest version. Port must reproduce the resulting bytes; the route is free.

## QK-0111 — Legacy `mgrver` key survives forever

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/addressdb.go:1679; wallet/udb/migration.go:59

createManagerNS writes waddrmgr/main/mgrver = 06 00 00 00; only Migrate deletes it, so every database created in the unified layout still has it at v26 (confirmed in the v24 fixture).

## QK-0112 — Imported account index variables are 0, not 0xFFFFFFFF

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:303,510-517; fixture v24.db.gz

Upgrade 2 rewrites only accounts 0..lastAccount; the imported account's v1 'next index' zeros are reinterpreted as last-used = 0, copied to last-returned by upgrade 5 and into acctvars by upgrade 17.

## QK-0113 — `slip0044acct0` stays in the v1 row layout

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/addressmanager.go:3073-3079,796-803

The SLIP0044 account-0 row in waddrmgr/main is written with the version 1 codec and never upgraded; it is later parsed with initialVersion.

## QK-0114 — Upgrade 26 stores Go zero time

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:1680-1685; wallet/udb/txmined.go:361

birthBlockUpgrade leaves BirthdayState.Time unset, so the 8-byte time field is BE64(uint64(-62135596800)) = ff ff ff f1 88 6e 09 00.

## QK-0115 — Wrong function names in error strings and comments

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:475,1561,419-429

Upgrade 5's mismatch error says `accountAddressCursorsUpgrade inappropriately called`; upgrade 23's says `vspStatusUpgrade inappropriately called`. Upgrade 3's comment says it creates `ticketsagendaprefs` but it creates `agendaprefs` (ticketsagendaprefs is created by upgrade 16).

## QK-0116 — Version 0 panics, version > 26 is silently accepted by Upgrade

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:219,1710-1720

upgrades[0] is nil; a stored version 0 passes the gate and calls a nil function. Any version >= 26 returns nil from Upgrade and is only rejected later by udb.Open.

## QK-0117 — Upgrade 14 is not byte-deterministic

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:1238-1252; wallet/udb/addressdb.go:1383-1394

Scripts found only in wtxmgr/sc are added as imported script addresses using a fresh random secretbox nonce and time.Now() as add-time; map iteration order is random. Golden tests must mask these.

## QK-0118 — Upgrade 12 ignores the block iterator error and uses latestTxRecord

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:1056-1071; wallet/udb/txdb.go:386-391,675-685

A malformed block record silently ends the mined pass and the upgrade still succeeds; each mined tx is loaded as the newest record with that hash rather than the record of the block being iterated.

## QK-0119 — Upgrade 17 mutates the bucket it iterates

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:1388-1410; bbolt@v1.3.12/bucket.go:386-402

accountVariablesUpgrade calls Put on waddrmgr/acct inside ForEach over the same bucket, which bbolt documents as undefined; in practice the cursor keeps reading the unmodified page so each account is visited once. Port should collect keys first.

## QK-0120 — Upgrade 9 can drop the OP_SSTXCHANGE tag

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:756-769

For any credit of a tx with expiry it clears bit 0x10 and restores it only if the tx is a real ticket and the output is a stake-change script; a non-ticket tx with such a credit ends with flags 0x42 (seen in fixture v7).

## QK-0121 — Go panics instead of erroring on malformed data

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:666,764,816; wallet/udb/vsp.go:53-54,149-161; wallet/udb/treasury.go:249; wallet/udb/migration.go:39-43

Missing buckets yield nil interfaces (method call panics); credit values shorter than 9 bytes, out-of-range credit indexes, short VSP records, short vsptreasurypolicy keys, a missing vsphostindex and Migrate on a file without waddrmgr all panic. Port should return IO errors.

For `purse_udb::vsp`, `treasury` and `agendas` (2026-11-26): none of the VSP and treasury panics can arise. The store's values are typed (dcrwallet's 40-byte ticket row, one non-zero byte per policy, keys of fixed or checked length) and keep no counter row (QK-0047); a stored row that does not decode is an `IO` error of the store's, and a `vsp_fee_status` entry without its ticket is an `IO` error of `get_vsp_tickets_by_fee_status`. Go's `invalid length` answers of the single policy readers are unreachable for the same reason (PARITY.md, `purse-udb` auxiliary records). Disposition for these files: divergence by construction (Rule 2(d), Rule 4).

## QK-0122 — SetVSPTicket mutates its argument and never updates a host pubkey

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/vsp.go:49-88; wallet/udb/vsp_test.go:177-226

record.VSPHostID is overwritten with the stored host id (upstream test's DeepEqual depends on it). If the host already has a vsppubkey row, a different PubKey in the record is ignored. An empty Host fails with Invalid `key required` after writing host row and counter in the same tx.

Confirmed by the oracle (2026-11-26): corpus script `39-aux-vsp` (`crates/purse-udb/tests/data/opscripts`) gives a known host a second public key and reads back the first, passes a host id that is ignored, and refuses an empty host with `invalid operation: key required`; `auxiliary_records_at_the_key_limit_match_go` refuses a host over bbolt's key limit with `invalid operation: key too large`; `a_tolerated_vsp_ticket_refusal_is_refused_by_the_rust_runner` shows that Go has written the host row and raised the counter by the refusal (a group that tolerates it keeps a host row no public-key row names, and the next host gets id 2). Disposition: the kept public key and the ignored id are reproduced (Rule 1; `set_vsp_ticket` returns the id where Go writes it into the record, a library-API difference, Rule 1); the partial write is not: dcr-purse refuses before writing, the state being one the store's host tables cannot hold (ADR-0003 R2) and Go's caller abandoning its transaction (`wallet/vspticket.go:246-290`), so no surface shows it. The Rust runner refuses a group that tolerates the refusal (PARITY.md, `purse-udb` auxiliary records). *The refusal before writing kept as a recorded divergence (decided, project owner, 2026-11-28).*

## QK-0123 — VSP error strings contain pointers

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/vsp.go:203,254

GetVSPHost formats `&id` with %v (prints a memory address) and GetVSPPubKey formats `&host` (prints `&[104 111 ...]`). Cannot be reproduced exactly; both errors are swallowed by in-tree callers.

For `purse_udb::vsp` (2026-11-26): `get_vsp_pub_key` reproduces Go's text exactly (`no VSP pubkey info for host &[104 116 ...]`, `&[]` for an empty host), confirmed by corpus script `39-aux-vsp`. `get_vsp_host` writes the id in decimal where Go prints the pointer (`no VSP host info for id 3`); both oracle runners rewrite the number or address to `<pointer>` before comparing, so the kind and the rest of the text are compared. Disposition: divergence, no surface (Rule 1: the Go library API; `GetVSPHost` has no caller outside udb at the pin, spec 05 section 2.2). The oprunner's rewrite kept the kind's name but dropped the error it rewrote, so a group member tolerating `NotExist` did not match it in Go and did in the Rust runner; found by the generated group scripts (2026-11-26), the rewritten error now wraps the original (`tools/oracle/cmd/oprunner/ops_aux.go`, `canonPointer`; `TestTolerated`). A fault of the oracle, not of dcrwallet. *`GetVSPHost`'s text kept as a recorded divergence (decided, project owner, 2026-11-28).*

## QK-0124 — GetVSPTicket returns PubKey aliasing bbolt memory

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/vsp.go:121,269; wallet/vspticket.go:331-337

deserializeVSPPubKey returns a sub-slice of the stored value; GetVSPTicket hands it to callers that keep it after the transaction ends. Port must copy.

For `purse_udb::vsp` (2026-11-26): `get_vsp_ticket` and `get_vsp_pub_key` return owned copies. Disposition: divergence in memory layout only (Rule 1, Rule 5: no answer differs).

## QK-0125 — GetVSPTicketsByFeeStatus order is random

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/vsp.go:131-137; wallet/wallet.go:5625-5630

Results are collected in a Go map and converted to a list in map order, so the gRPC TicketsHashes order differs per call; Hash.SetBytes errors are ignored.

For `purse_udb::vsp` (2026-11-26): `get_vsp_tickets_by_fee_status` answers in ticket hash order (internal bytes), one prefix walk of the `vsp_fee_status` index (ADR-0003 R3); its argument is Go's `int` as an `i64`, a value outside `u32` matching nothing as in Go. The oracle runners sort both sides' answers by display hash. The gRPC order is the wallet layer's to fix when it is written (ADR-0012 Rule 3). Disposition: sorted (Rule 3(a)). *The hash order kept as a recorded divergence (decided, project owner, 2026-11-28).*

## QK-0126 — `wstakemgr` is orphaned, Migrate no longer cleans its version key

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:419-423; wallet/udb/migration.go:54 (history a83b85bb)

Since commit a83b85bb the bucket is neither created nor touched; upgrade 3 no longer rewrites sstxrecords, so a DB upgraded from <=2 by the pinned code keeps old-format records there. Nothing reads them.

## QK-0127 — Treasury setter error asymmetry

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/treasury.go:33-45,107-124,151-163; wallet/wallet.go:669-674

Delete errors are wrapped as IO, Put errors returned raw; an empty pi key fails on Put (Invalid `key required`) but succeeds on delete. Setters store any byte; validation to {0,1,2} is only in the wallet layer. Bulk readers return a partial map with the error.

Confirmed by the oracle (2026-11-26): corpus script `40-aux-treasury` stores policies 3, 9, 254 and 255, refuses an empty pi key's put with `invalid operation: key required` (kind `Invalid`, unwrapped) and accepts its delete; `auxiliary_records_at_the_key_limit_match_go` refuses pi keys over bbolt's key limit alone and after a ticket hash and accepts the long key's delete. Disposition: reproduced (Rule 1), except the bulk readers, which answer in key order and return an error alone, without the partial map (Rule 3(a); no caller at the pin uses a map returned with an error, `wallet/wallet.go:377-395` failing `Open` on it). The `agendas.go` setters' wrapping of every failure in `IO` (QK-0067: `I/O error:: invalid operation: key too large`) is reproduced too, confirmed by the same test. *The bulk readers' key order and error without the partial map kept as a recorded divergence (decided, project owner, 2026-11-28).*

## QK-0128 — Dead code in upgrades 14 and 23

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:1262-1265,1580-1582; bbolt@v1.3.12/bucket.go:318-338

Upgrade 14 tolerates NotExist from deleting `cscript` although bbolt Delete never returns it; upgrade 23 builds an unused 4-byte buffer.

## QK-0129 — Test fixture oddities

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades_test.go:24-38,75,287-292; wallet/udb/testdata/v1.db.go:32; wallet/udb/testdata/v7.go:11-31,133; fixture inspection

Fixtures v1-v7 are testnet2 databases upgraded with testnet3 params (tip != genesis hash used for cf/birthstate, havecfilters ends 00); v2.db.gz still has usedaddrs and addrpool keys; v5.db.gz has no stakebase key so that assertion is vacuous; v7.go does not compile as committed (errors.Errorf without import); v24.db.gz is unused.

## QK-0130 — Upgrade is not cancellable and runs in a goroutine at daemon start

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/walletdb/interface.go:203-255; dcrwallet.go:208-230

ctx is used only for trace regions; on interrupt main returns while the upgrade tx is still running and the process exits uncommitted. bbolt atomicity keeps the file at the old version.

## QK-0131 — verifyV5Upgrade passes dbVersion 5 on a version 26 database

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades_test.go:215-225

fetchDBAccount(ns, acct, 5) succeeds only because type 1 rows ignore the version argument; the verifier then requires *dbBIP0044Account, the post-17 form.

## QK-0132 — Version 3 doc comment claims vote bits are removed

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:42-45

votingPreferencesVersion says per-ticket vote bits are removed; the pinned upgrade only creates agendaprefs and leaves wstakemgr untouched.

## QK-0133 — Host known-ness decided only by vsppubkey

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/vsp.go:49-80

SetVSPTicket never searches vsphost by host bytes; the reserved ID 0 (empty host) has no vsppubkey row and cannot get one because bbolt rejects empty keys.

## QK-0134 — Package test set-up calls Upgrade twice

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/common_test.go:46-65

createEmptyDB runs Initialize (which upgrades to 26) and then Upgrade again; the second call is the only upstream exercise of the version >= 26 no-op return.

## QK-0135 — Upgrade 8 opens read-write cursors it only reads through

Spec: [05](specs/05-db-migrations-aux-buckets.md). Source: wallet/udb/upgrades.go:643

hasExpiryUpgrade uses ReadWriteCursor on c and mc but writes through the bucket afterwards; hasExpiryFixedUpgrade uses ReadCursor for the same traversal.

## QK-0136 — Go map iteration order leaks into vote transactions and RPC listings

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:280, :505, :645, :651; wallet/chainntfns.go:806-823; internal/rpc/jsonrpc/methods.go:3832-3850

GetAllTSpends returns cached tspends in map order, which becomes the order of treasury votes in the 'TV' output of every vote the wallet creates and of tspend policy listings; TreasuryKeyPolicies returns two map-ordered groups that become the JSON-RPC treasurypolicy array order; SetAgendaChoices iterates its input map so the reported invalid entry is arbitrary. Votes are not byte-reproducible when two or more tspends are in window.

## QK-0137 — Lock() does not cancel an armed unlock timeout

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1804-1849

Lock sets passphraseTimeoutCancel = nil without signalling the old channel, so the timer task from an earlier timed unlock survives and calls Lock() when it fires. Sequence walletpassphrase p 60, walletlock, walletpassphrase p 0 leaves a wallet 'unlocked without a time limit' that locks about 60 s after the first call, logging 'The wallet has been locked due to timeout.' Not covered by TestLocking.

*Pending owner, deferred to Phase 7 (2026-11-29; spec 06 §13 item 2; owner question OQ10 in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md); ADR-0012 Rule 11). Proposed disposition: `Lock` cancels the armed timeout, a divergence with a PARITY.md row. Until the ruling the code reproduces Go, Phase 4's lock state included.*

*Decided, project owner, 2026-11-29 (OQ10): as proposed. `Lock` cancels an armed unlock timeout, a divergence recorded with a PARITY.md row when it is built, in Phase 7 (spec 06 §13 item 2, quirk Q5); until then the code reproduces Go, Phase 4's lock state included.*

Reproduced meanwhile (2026-11-29), as that ruling has it until Phase 7: `purse-wallet`'s `Wallet::lock` forgets the armed timeout without cancelling its task, which locks the wallet when it fires (`a_timeout_armed_before_lock_still_locks_after_a_later_unlock` in `crates/purse-wallet/tests/wallet.rs`). Building OQ10's ruling in Phase 7 takes one localized change in `LockState::lock` (`crates/purse-wallet/src/lock.rs`): set the forgotten task's cancel flag instead of only clearing the slot. Not made.

*2026-12-07 (Phase 7): implemented per the 2026-11-29 OQ10 ruling. `LockState::lock` cancels any armed unlock timeout (`crates/purse-wallet/src/lock.rs`), verified through JSON-RPC `walletpassphrase`/`walletlock`/`walletpassphrase 0` in `wallet_lock_passphrase_qk0137_and_adr0018_backupwallet` (`crates/purse-jsonrpc/tests/transport_and_core.rs`) and recorded in [PARITY.md](PARITY.md).*

## QK-0138 — --watchlast wraparound watches nothing on never-returned branches

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:931-932, :1004-1006, :1014

For a branch with lastReturned = 0xffffffff, end = gapLimit-1, so end - gapLimit wraps to 0xffffffff; for any nonzero watchLast the start becomes 0xffffffff - watchLast and the load loop never runs. No address of that branch is put in the tx filter on first watch, and children 0..gapLimit-2 stay unwatched by this function afterwards.

*Disposition (decided, project owner, 2026-11-29; spec 06 §13 item 3; [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve"): a Rule 7 case (an address not watched). dcr-purse watches the gap range on a branch that has returned no address, fixed when `watchHDAddrs` is built (Phase 4, slice P3), with a PARITY.md divergence row then. QK-0248 is the same defect.*

*Built, 2026-11-30: `Wallet::watch_hd_addrs` (`crates/purse-wallet/src/watch.rs`) takes `end - gapLimit` only when `end` is at least the gap limit, so a branch that has returned no address has children 0 to `gapLimit - 1` loaded; PARITY.md `purse-wallet` item (8), test `watch_last_watches_branches_with_nothing_returned`. Go's filter loads are not yet shown beside dcr-purse's (the oracle runner's `watch_hd_addrs` operation is still to come).* *2026-12-02: shown since 2026-11-30, through `wallet.load_active_data_filters`, by `watch_last_loads_the_gap_range_go_skips` (`crates/purse-udb/tests/oracle.rs`); PARITY.md `purse-wallet` item (8).*

*2026-11-30: Go's result shown beside dcr-purse's by `watch_last_loads_the_gap_range_go_skips` (`crates/purse-udb/tests/oracle.rs`), through the oracle runner's `wallet.load_active_data_filters` (`LoadActiveDataFilters`, the exported path to `watchHDAddrs`): with a gap limit of 5, `--watchlast` 2 and only account 0's external child 30 returned, Go loads children 28 to 35 of that branch and nothing of the three branches that returned no address, dcr-purse loads the same run and children 0 to 4 of each of those three, which Go itself loads with `--watchlast` 0.*

## QK-0139 — Block locators repeat the tip and may omit genesis

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1510-1532

The locator list is seeded with the tip hash and the loop's first iteration appends the tip again; steps double once the list exceeds 10 entries; genesis is included only if the sequence lands on height 0. The int32 step doubles without overflow check (wraps negative for heights >= 2^30 as the loop exits).

## QK-0140 — CurrentAddress returns the next address, not the most recently returned

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1948-1973; wallet/addresses.go:637

Doc says 'most recently requested'; the index lastUsed + 1 + cursor is what the next NewExternalAddress will return because the cursor is post-incremented. The address is not recorded as returned, no gap policy is applied, and ErrInvalidChild is an error rather than skipped. Exposed by JSON-RPC getaccountaddress.

## QK-0141 — Split-tx fee estimate passes an input size as a script size

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1648-1700; wallet/txsizes/size.go:55, :132-199

PurchaseTickets' retry path calls EstimateSerializeSize with RedeemP2PKHInputSize (166) where a signature-script size (108) is expected, giving 275 bytes instead of 217 (2750 vs 2170 atoms at the default fee). The same path also publishes through w.NetworkBackend() instead of the passed backend, runs changeSourceUpdates.UpdateDB twice, mutates the caller's request (Count=1, MinConf=0) and dereferences VSPClient without a nil check.

## QK-0142 — FetchMissingCFilters op string is a Go struct dump

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1334-1338, :1377, :1411-1413, :1427, :1454

The error op is built with %v of the backend; chain.Syncer (the only real argument) has no String method, so the op text is Go's default struct dump including per-run pointer values. Progress and log always report start+1999 as the end even for a short final batch; height is advanced only on the next iteration; a backend returning more filters than requested panics; the non-progress FetchMissingCFilters has no caller.

## QK-0143 — Panics reachable from unvalidated indexes

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:230, :615; chain/sync.go:702-704, :925-931

FetchOutput indexes TxOut[outPoint.Index] without a bounds check (and ignores the tree); TSpendPolicy slices SignatureScript[66:99] of a cached tspend without validation, and in RPC mode cached tspends come from dcrd unvalidated.

## QK-0144 — watchHDAddrs / account-creation races

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:957-1000, :1023, :1033-1034, :2199-2213

NextAccount and the import functions commit an account before adding its address buffer. If watchHDAddrs reads the DB after the commit but locks addressBuffers before the buffer exists, branch keys are nil and derivation dereferences nil; in the opposite interleaving a zero-valued account record rewrites a fresh buffer's lastUsed from 0xffffffff to 0. Found by code reading, not observed. Also: lastWatched is advanced before loading on first watch, and the returned count includes failed batches.

## QK-0145 — Unlock log lines do not match the action

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1738, :1808-1838

A timed unlock of a wallet already unlocked without limit logs 'The wallet has been temporarily unlocked' although the timeout is ignored; replacing one timeout with another logs nothing. Every failure of manager.Unlock on the locked path is reported as kind Passphrase regardless of cause.

Disposition (2026-11-29): reproduced (ADR-0012 Rule 1). `purse-wallet` hands the same lines, in the same cases, to its lock log hook (`LockEvent`, `lock_events_follow_gos_log_lines`), and its `Unlock` reports every failure on the locked path with kind Passphrase: a wrong passphrase (`unlock_errors_are_gos`, where the manager's error has kind Passphrase already) and a private crypto key that does not open, the manager's error having kind Crypto (`unlock_reports_every_locked_path_failure_as_passphrase`, which damages the stored key; no oracle script reaches that case). *(2026-11-29: the rows a nil timeout reaches, and the `Passphrase` kind and texts, are compared with Go's oracle runner through `wallet.unlock`, whose record is the lines Go's wallet package logged (ADR-0002, addendum of 2026-11-29); the timed rows are not in that differential.)*

## QK-0146 — AccountBalances order and cost; mismatched op name

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1912, :1927-1946; wallet/udb/addressdb.go:269, :698-708; wallet/udb/txmined.go:3561-3583

Iteration is bbolt key order over little-endian account numbers (account 0, 0x80000000, account 1, 0x80000001, ..., imported 0x7fffffff last; account 256 would sort between 0 and 1). Each per-account call does a full scan of all balances (quadratic). AccountBalance wraps errors with op 'wallet.CalculateAccountBalance'.

## QK-0147 — NextAccount comment/code mismatches and partial failure

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:2136-2239

Comments say 'previous 100 accounts' but the limit is accountGapLimit (default 10). gapLimit+1 address rows are stored per branch while gapLimit addresses are loaded into the filter. A filter-load failure returns an error after the account is already committed and buffered, without the account notification. accountGapLimit 0 always refuses; a negative value always permits.

## QK-0148 — Per-ticket agenda preferences: no per-agenda fallback, version-keyed

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:346-375, :436-455, :472-476, :544-545; wallet/udb/agendas.go:23-28

A ticket with any saved preference reports abstain for its other agendas rather than the wallet default; preferences are keyed by vote version so all saved choices silently revert to abstain when the vote version is raised; the version is big-endian in the DB key and little-endian in vote bits. SetAgendaChoices with a ticket and an empty map returns vote bits 0; its doc comment about repeated choices cannot apply to a map argument.

## QK-0149 — Asymmetric fallback between TSpendPolicy and TreasuryKeyPolicy

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:572-628

TSpendPolicy falls back from per-ticket to wallet-wide policies; TreasuryKeyPolicy(pikey, ticket) consults only the per-ticket key map and returns 0 when absent.

## QK-0150 — TSpend cache docs stale; arrival logged before duplicate check

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:259-289

GetAllTSpends' comment says the list is not culled but the code deletes entries whose expiry is below the tip height; AddTSpend logs 'TSpend arrived' before detecting a duplicate and returns a plain 'tspend already cached' error.

## QK-0151 — LoadActiveDataFilters does network I/O inside DB read transactions

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1112-1128, :1140-1150, :1169-1198

LoadTxFilter is called from inside the imported-address and unspent-outpoint View transactions and while holding lockedOutpointMu (blocking tx authoring). Ticket outpoints are sent twice. The last outpoint batch is flushed from a deferred function after the completion log line and after the lock is released.

## QK-0152 — MainChainTip swallows database errors

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:792-802

The View error is discarded; on failure the zero hash and height 0 are returned.

## QK-0153 — Inconsistent error wrapping

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:462, :480, :494, :686, :736, :828, :841, :1752-1769, :1994, :2339

Some exported methods wrap with an op, some return callee errors unchanged (BlockHeader, CFilterV2, SetAccountPassphrase, UnlockAccount, LockAccount, SignHashes, TxBlock, treasury setters), and several originate errors with no op ('ticket not found', 'no agendas to set for this network', 'transaction(s) not found').

## QK-0154 — GetTransactionsByHashes returns data together with an error

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:2319-2342; spv/sync.go:818

Found transactions and the not-found inventory list are returned along with a NotExist error; callers must treat it as partial success.

## QK-0155 — Networks without a vote version

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:291-314, :415-417, :479-481

Regnet and unknown networks get vote version 1 with no deployments: AgendaChoices returns an empty map and bits 0 (not 1), SetAgendaChoices fails with 'no agendas to set for this network'. dcrwallet has no regnet mode.

## QK-0156 — Deployment test asymmetries

Spec: [06](specs/06-wallet-core-part1.md). Source: deployments/deployments.go:92-157; wallet/wallet.go:1633-1647

DCP0010Active is unconditionally true on simnet while DCP0012Active needs a querier there (nil querier is a Bug error); int32(d.Since) truncates dcrd's 64-bit height; SPV callers skip the tests and assume both active.

## QK-0157 — BlockIdentity.None treats height 0 with zero hash as no block

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/common.go:27-32

Documented in source as a bug: both 0 and -1 denote unmined, so genesis cannot be represented.

## QK-0158 — Dead and vestigial code

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/log.go:22-38; wallet/network.go:126-134; wallet/wallet.go:86, :1422, :2300; deployments/deployments.go:41-55; wallet/doc.go:6-9

debugLog/infoLog and their types, closedDone and its init, StakeDifficultyInfo, TxConfirms, FetchMissingCFilters, DCP0002/DCP0003, testnet2 branches; wallet/doc.go is a TODO placeholder; OfflineNetworkBackend.Synced reports (true, 0).

## QK-0159 — SignHashes accepts non-32-byte hashes; VerifyMessage compares strings

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1997-2001, :2062; dcrd/dcrec/secp256k1/v4@v4.4.1/nonce.go:117-141; dcrd/dcrec/secp256k1/v4@v4.4.1/modnscalar.go:360-368

ecdsa.Sign uses the first 32 bytes of longer inputs and left-pads shorter ones, so gRPC SignHashes signs arbitrary-length inputs; VerifyMessage compares address strings, so non-P2PKH address inputs can never verify.

## QK-0160 — Lock() on a locked wallet does not relock individually-unlocked accounts

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1842-1849; wallet/udb/addressmanager.go:357-377, :1453-1469

manager.Lock returns kind Locked before clearing keys when already locked and Wallet.Lock discards the error, so an account unlocked with UnlockAccount while the wallet is locked survives walletlock; when the wallet is unlocked the same Lock() drops every account key including individually-unlocked ones.

Confirmation (2026-11-19, ADR-0017): run on a test wallet in a scratch copy of dcrwallet at the pin, not kept in the repository: an account with its own passphrase, unlocked with `UnlockAccount` while the wallet is locked, is still unlocked after `Lock`. An upstream-report candidate (ADR-0017, S13).

Confirmed by the oracle (2026-11-28) through `oprunner`'s `Manager.Lock`: `lock_drops_account_keys_on_a_locked_wallet` (`crates/purse-udb/tests/oracle.rs`) unlocks a BIP0044 account with its own passphrase and an imported voting account while the wallet is locked, and Go's `Lock` returns `wallet locked` and leaves both unlocked; on a watching-only wallet, whose `Lock` returns `watching only wallet` before it clears anything, an unlocked imported voting account stays unlocked in the same way.

Disposition: not reproduced (ADR-0012 Rule 11, "lock all"; ADR-0017, S13 and Open point 6; decided, project owner, 2026-11-28). `purse-udb`'s `Manager::lock` drops every account's private key on every call, a locked or watching-only wallet's included, and returns Go's error after it, so every result of `Lock` is Go's and only the accounts' lock state afterwards differs (PARITY.md, `purse-udb`; pinned on both sides by the test above). The generated passphrase and passphrase-change scripts draw no lock that may meet it, and corpus script `22-voting-watching-only` was reordered so that it does not. `Wallet.Lock` (Phase 5) and `walletlock`'s reply (Phase 7) are not built yet. *(2026-11-29: `Wallet.Lock` is built in `purse-wallet` and inherits this disposition: `Wallet::lock` calls `Manager::lock` on every call, `account_locks_and_the_inherited_lock_all` in `crates/purse-wallet/tests/wallet.rs`; `walletlock`'s reply is Phase 7's.)* *(2026-11-29, later: confirmed through the oracle's wallet session, `wallet_lock_inherits_lock_all` in `crates/purse-udb/tests/oracle.rs`: after `Wallet.UnlockAccount` and `Wallet.Lock` of a locked or watching-only wallet, Go's `Wallet.LockAccount` succeeds and dcr-purse's is refused, every other record equal.)*

## QK-0161 — Unlock acts on a stale wasLocked flag

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1715-1718, :1740-1743

wasLocked and the passphrase check are sampled under a read lock that is released before the dispatch; on the already-unlocked path no lock is held until replacePassphraseTimeout, so a concurrent Lock can produce a nil return for a locked wallet, a misleading log line and an armed timeout task. Found by reading, not observed.

Disposition (2026-11-29): reproduced. `purse-wallet`'s `Unlock` samples the flag and the check under the read lock and releases it before the dispatch, as Go does; the outcomes of a concurrent `Lock` are interleavings Go's scheduler also permits (ADR-0008 item 3). Not exercised by a test.

## QK-0162 — Filter outpoint sources are asymmetric and duplicate tickets

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:1171-1194; wallet/udb/txmined.go:2557-2627, :2656-2721

ForEachUnspentOutpoint skips outputs of unpublished transactions and yields mined-unspent then unmined credits; UnspentTickets only returns tickets with a mined-unspent output 0, so every such ticket not spent by an unmined tx is sent to LoadTxFilter twice, and only stale-vote tickets come solely from the ticket pass.

## QK-0163 — NetworkBackend.StakeDifficulty comment is wrong for RPC mode

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/network.go:43-46; chain/backend.go:58-60

The interface comment says the call always errors; that is true for the SPV backend only, chain.Syncer forwards dcrd's getstakedifficulty result.

## QK-0164 — Stale or misleading doc comments in scope

Spec: [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:103-104, :120, :218; wallet/log.go:15-17; wallet/network.go:19-25

FetchOutput claims it cannot fetch multisig outputs (no such restriction in code); UseLogger refers to a nonexistent SetLogWriter; FilterProof refers to a Peer interface; tspendKeyPolicy is called 'keyed by politeia key' though the key is the raw treasury pubkey bytes; disapprovePercent is described as simnet/testnet-only though the wallet layer has no network check.

## QK-0165 — Account iteration is little-endian byte order, not numeric

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/udb/addressdb.go:269-273, wallet/udb/addressdb.go:698-708, wallet/wallet.go:3390

ForEachAccount walks the acct bucket whose keys are little-endian uint32 account numbers, so with accounts 0,1,2,256,0x7FFFFFFF,0x80000000,0x80000001 the order is 0, 0x80000000, 256, 1, 0x80000001, 2, imported. Visible in gRPC Accounts, lockaccount *, and TotalReceivedForAccounts.

## QK-0166 — listtransactions paging counts transactions, not entries

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2567-2604

from skips transactions even if they would yield no entries; count limits transactions that yield at least one entry; the returned array can be longer than count; the stop test runs before the skip test so count <= 0 returns []. The list is built newest-first (sends then receives) and reversed, giving receives then sends in descending vout order per transaction.

## QK-0167 — Negative zero amounts in JSON

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2507

Send entries negate the float amount; for zero-value outputs (ticket commitments, vote OP_RETURN outputs) this is IEEE -0.0, which Go's encoding/json writes as -0.

## QK-0168 — fee is emitted as 0 when it cannot be determined

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2426-2440, wallet/wallet.go:2508

Fee points at a float that stays 0.0 unless every input is a wallet debit, and is attached to every send entry; receive entries never carry fee. The value is the negated fee (outputs minus debits).

## QK-0169 — Treasurybases and treasury spends are treated as coinbases

Spec: [07](specs/07-wallet-core-part2.md). Source: internal/compat/compat.go:19-27, dcrd/blockchain/standalone/v2@v2.3.0/tx.go:49-101

compat.IsEitherCoinBaseTx ORs the pre- and post-treasury tests; the pre-treasury test accepts any single-input null-prevout transaction, so treasury spend payouts are listed as generate/immature with generated:true and TxTransactionType reports Coinbase.

## QK-0170 — ListAddressTransactions matches only plain P2PKH credits

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2626-2639, internal/rpc/jsonrpc/methods.go:3242-3256

It tests ExtractPubKeyHashV0 on version-0 scripts only; P2SH, P2PK and stake-tagged outputs never match even though the JSON-RPC handler puts any Hash160er address (including P2SH) into the lookup set. A match returns all entries of the transaction.

## QK-0171 — listsinceblock includes the named block

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2541, internal/rpc/jsonrpc/methods.go:3164-3179

RangeTransactions(-1, height) is inclusive of height, and the handler does not start at the fork point (its own TODO).

## QK-0172 — 'Precise' ticket queries never call dcrd

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2888-2933

makeTicketSummary uses the rpc argument only as a nil test to choose Live versus Unspent; missed/expired come solely from a recorded revocation. The doc comments claim otherwise.

## QK-0173 — Ticket spent by an unmined vote/revocation is reported unspent

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/udb/txquery.go:221-234, wallet/udb/txmined.go:2800-2817, wallet/wallet.go:2917-2928

TicketDetails and TicketIterator consult the unmined-inputs bucket only when no credit exists for output 0; if the credit exists and is not spent by a mined transaction, the spender is treated as absent. Status stays live/unspent and StakeInfo counts it under Unspent. In the no-credit branch an unmined revocation has height -1 and is classified missed.

## QK-0174 — Two different expiry thresholds

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2921-2923, wallet/wallet.go:4193-4195, wallet/wallet.go:4444-4447

makeTicketSummary and StakeInfoPrecise use h_rev - h >= expiry + maturity; ticketExpired (UnspentExpired) uses tip - h > maturity + expiry.

## QK-0175 — listunspent tie order depends on Go's unstable sort

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3435-3470, wallet/wallet.go:3491

sort.Sort(sort.Reverse(creditSlice)) compares different transactions at the same height (or unmined with the same receive second) as equal; the resulting order is whatever Go's sort produces from bucket-key input order.

## QK-0176 — ListUnspent returns nil (JSON null) and uses inclusive bounds, contrary to its doc comment

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3472-3479, wallet/wallet.go:3510

The comment says 'more than minconf, less than maxconf' and 'an empty array will be returned'; the code uses confs < minconf || confs > maxconf to exclude and returns a nil slice.

## QK-0177 — ListUnspent spendability and redeem-script gaps

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3576-3657, internal/rpc/jsonrpc/methods.go:3317-3321

Stake submission, treasury and non-ECDSA script types report spendable:false; redeem scripts are returned only for untagged P2SH; a P2SH output whose redeem script is unknown aborts the whole call with NotExist, which listunspent maps to address-not-in-wallet; only the first address is reported (source BUG comment) while the address filter considers all.

## QK-0178 — Lock-order inversion between Accounts and ListUnspent with a real deadlock window

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3379-3382, wallet/wallet.go:3550, wallet/chainntfns.go:110-112, bbolt@v1.3.12/db.go:433, bbolt@v1.3.12/db.go:735

Accounts takes lockedOutpointMu then a read transaction (and never reads the set); ListUnspent takes a read transaction then lockedOutpointMu per output. Writers such as chain switch hold lockedOutpointMu while opening a write transaction; bbolt read transactions hold the mmap read lock and a growing write transaction needs the mmap write lock.

## QK-0179 — listlockunspent order is random and locks are unvalidated

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:4260-4355

The set is copied by Go map iteration; LockOutpoint accepts any hash/index and ignores the tree; LockedOutpoints silently hides entries that do not resolve and returns its error unwrapped along with a partial slice.

Disposition (2026-11-29): `purse-wallet` accepts any hash and index and ignores the tree, and hides entries that do not resolve, as Go does (reproduced, ADR-0012 Rule 1; `outpoint_locks_ignore_the_tree`, `locked_outpoints_reads_the_store_and_filters_by_account`, and the operation-script differential). The map order is replaced by the key's order, the hash in internal byte order (ADR-0012 Rule 3(a); `locked_outpoints_are_in_internal_byte_order`). A failing `LockedOutpoints` returns its error unwrapped and alone, without the partial slice: Go's partial content depends on map order, and its JSON-RPC handler (`listlockunspent`) drops it, so no client sees it. Both differences are recorded in PARITY.md, `purse-wallet` item (3).

*Decided, project owner, 2026-11-29: both differences are accepted as recorded divergences (PARITY.md, `purse-wallet` item (3)); the rest of this disposition reproduces Go.*

## QK-0180 — ImportPrivateKey/ImportPublicKey can fail after committing

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3710-3729, internal/rpc/jsonrpc/methods.go:2043-2046

A LoadTxFilter failure is returned although the key is already in the database; a retry fails with Exist, which JSON-RPC reports as success while skipping the rescan. No log or notification is produced for the failed attempt.

## QK-0181 — ImportScript does network I/O inside the write transaction and logs before commit

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3782-3800

LoadTxFilter is called inside walletdb.Update and the info log line is emitted before the commit; a failed commit leaves the address in the backend filter. No account notification is sent for script imports.

## QK-0182 — Account import ordering asymmetry

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3838-3951

ImportXpubAccount loads the filter before the DB write (a failed write leaves the addresses watched); ImportVotingAccount writes first and a later failure leaves the account without an in-memory address buffer until reopen; ImportVotingAccount deliberately does not watch the internal branch.

## QK-0183 — ImportPrivateKey does not check the WIF signature scheme

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3705-3738, wallet/udb/addressmanager.go:1253-1291

A WIF with scheme byte 1 or 2 is stored as a secp256k1-ECDSA P2PKH key; neither RPC handler checks wif.DSA(). End-to-end behaviour for Ed25519 is unverified.

## QK-0184 — UnminedTransactions order is only partially defined

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/udb/kahnsort.go:75-116, wallet/wallet.go:4361-4380

dependencySort seeds its queue from a Go map, so unrelated transactions come out in random order; only parent-before-child is guaranteed. Unpublished transactions are excluded.

## QK-0185 — Inconsistent error wrapping in key/account functions

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3817-3827, wallet/wallet.go:3896, wallet/wallet.go:2826-2834, wallet/wallet.go:3308-3332

votingXprivFromSeed attaches op and kind Invalid only to the length check and returns HDKeysFromSeed errors bare; ImportXpubAccount's 'extended key must be an xpub' has kind Other (gRPC default code); fetchTicketDetails errors are plain fmt errors; Spender, UnspentOutput and LockedOutpoints return store errors without an op.

## QK-0186 — GetTickets ignores a header decode error and reuses one header object

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3147, wallet/wallet.go:3221, wallet/wallet.go:3260-3264

header.FromBytes's error is discarded and the same *wire.BlockHeader is passed to every callback; TicketSummary hash pointers alias storage reused by the next callback. GetTransactions copies and checks instead.

## QK-0187 — StakeInfoPrecise can return before its goroutine finishes

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:4119-4127, wallet/wallet.go:4235-4243

On a database error the function returns without errgroup.Wait; the MempoolCount goroutine later writes to a discarded struct.

## QK-0188 — Sdiff is zero on regnet and unknown networks

Spec: [07](specs/07-wallet-core-part2.md). Source: deployments/deployments.go:59-73, wallet/wallet.go:4018

HardcodedDeployment.Active has cases only for mainnet, testnet2, testnet3 and simnet, so StakeInfo never computes the next stake difficulty elsewhere.

## QK-0189 — BlockIdentifier heights are not validated

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3040-3081, internal/rpc/rpcserver/server.go:1366

A negative height flows into RangeTransactions where negative start means 'unmined first, then tip downward' and negative end means 'to tip, then unmined'; gRPC forwards any non-zero request height. Hash identifiers are not checked to be on the main chain.

## QK-0190 — Imported account pseudo-properties

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/udb/addressmanager.go:586-600, internal/rpc/rpcserver/server.go:401-403

For account 0x7FFFFFFF AccountProperties leaves the four index fields at 0 rather than 0xFFFFFFFF, so gRPC Accounts (which adds 1) reports one external and one internal key for the imported account.

## QK-0191 — WIF checksum comment disagrees with code

Spec: [07](specs/07-wallet-core-part2.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:94, dcrd/dcrutil/v4@v4.0.3/wif.go:164-180

dcrutil's DecodeWIF comment says the checksum is double SHA256; the code uses chainhash.HashB (single BLAKE-256).

## QK-0192 — Short chains hide tickets from ForUnspentUnexpiredTickets

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:5734-5741, wallet/udb/txquery.go:388-397, :520-538

start = tip - (TicketExpiry + TicketMaturity - 8) is negative on chains shorter than that span; RangeTransactions treats a negative begin as 'unmined first, then backward from MaxInt32 to end', so only unmined tickets and the tip block are visited. Affects simnet/regnet harnesses (span 392).

## QK-0193 — walletdb.View never reports a rollback error

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/walletdb/interface.go:203-255

The deferred rollback assigns to the local err from BeginReadTx, not to the function result (View has an unnamed return), so rollback failures of read transactions are silently dropped; Update does return commit errors.

## QK-0194 — ListAddressTransactions empty-key match

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:2630-2631

Non-P2PKH credits look up string(nil) == "" in pkHashes; a set containing the empty string would match every version-0 non-P2PKH credit. Unreachable from the JSON-RPC handler.

## QK-0195 — listunspent address filter is form-sensitive

Spec: [07](specs/07-wallet-core-part2.md). Source: wallet/wallet.go:3576-3584, internal/rpc/jsonrpc/methods.go:3288-3299, dcrd/txscript/v4@v4.1.2/stdscript/addressv0.go:55-67

The filter compares addr.String() of extracted addresses with the handler's decoded-address strings; P2PK and multisig keys are extracted in pubkey form, so a pubkey-hash request address never selects a P2PK output of the same key.

## QK-0196 — minConf larger than the chain counts everything, including unmined

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4488-4492, 4540-4544; wallet/udb/txquery.go:394-398, 534-537

TotalReceivedForAccounts/TotalReceivedForAddr compute stopHeight = tip - minConf + 1; when minConf > tip+1 it is negative and the store treats any negative end height as 'to the tip then the unmined set', so a huge minconf returns the full total including unconfirmed transactions instead of zero.

## QK-0197 — Account rows ordered by little-endian key bytes, but getreceivedbyaccount indexes by account number

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4470-4481; wallet/udb/addressdb.go:698-708, 930-934; internal/rpc/jsonrpc/methods.go:2416-2420

TotalReceivedForAccounts appends rows in bbolt order of the 4-byte LE account number (0, 0x80000000, 256, 1, 257, ..., imported 0x7FFFFFFF last). JSON-RPC getreceivedbyaccount uses results[accountNumber] (or the last row for imported), so with >= 256 accounts or any imported-xpub account it returns the wrong account's total.

## QK-0198 — ForUnspentUnexpiredTickets only examines the tip block on short chains

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5734-5741; wallet/udb/txquery.go:394-421, 524-538

When tip < TicketExpiry+TicketMaturity-8 (41208 mainnet, 6152 testnet3, 392 simnet/regnet) the start height is negative; RangeTransactions then visits unmined first and iterates blocks backwards from max height down to the end height (the tip), so only tip-block tickets are seen. UnprocessedTickets, ProcessedTickets and VSP vote-choice updates see almost nothing on simnet/young chains.

## QK-0199 — Stale attached/detached block state survives a failed ChainSwitch

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:263-304; wallet/chainntfns.go:146-154; wallet/rescan.go:200

currentTxNtfn is filled by notifyDetachedBlock/notifyAttachedBlock/notifyMinedTransaction inside the ChainSwitch DB transaction and cleared only by sendAttachedBlockNotification. If the transaction fails (e.g. 'failed reorganize ... less total work' after detached blocks were recorded) the entries are delivered with the next successful switch. Rescan and AddTransaction-with-block leave an empty non-nil currentTxNtfn and their mined transactions are never notified.

## QK-0200 — Latent nil dereference in sendAttachedBlockNotification

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:314-339; wallet/chainntfns.go:118-120; wallet/sidechains.go:417-458

It reads currentTxNtfn.AttachedBlocks without a nil check. ChainSwitch returns early from its DB transaction when the wallet tip already equals the chain tip without creating currentTxNtfn; with a registered transaction client and no stale state the process panics. All four callers pass EvaluateBestChain results (strictly more work than tip), so it needs two concurrent ChainSwitch calls for the same chain to trigger.

## QK-0201 — Private keys printed in a SignTransaction error string

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4816-4823; dcrd/dcrutil@v4.0.3/wif.go:167; internal/rpc/jsonrpc/methods.go:5104-5113

When additionalKeysByAddress is non-empty and lacks a needed address the error is formatted with %v of the whole map[string]*dcrutil.WIF; *WIF implements String(), so the message contains every supplied WIF private key ('no key for address (needed: X, have map[addr:WIF ...])') and is returned in signrawtransaction errors[].error.

Confirmation (2026-11-19, ADR-0017): run in a scratch copy of dcrwallet at the pin, not kept in the repository. `SignTransaction` with a previous script paying one address and a supplied key map holding only another address's WIF returns a signature error whose text contains that WIF. An upstream-report candidate (ADR-0017, S6).

Disposition (project owner, 2026-11-18; ADR-0012 Open point 1, Rule 6): the key values are redacted and the text's shape is kept. To be implemented in `SignTransaction` (Phase 4) with a PARITY.md row and a test showing Go's text. *Pointer added 2026-11-29 (spec 08 §13 item 4).*

*Implemented (2026-11-30): `purse_wallet::Wallet::sign_transaction` writes the redacted text, `no key for address (needed: <addr>, have map[<addr>:[redacted] ...])`, addresses in Go's sorted order; the PARITY.md row is under `purse-wallet` signing, item (1), and `supplied_wif_keys_sign_and_the_missing_key_error_redacts_them` (`crates/purse-wallet/tests/sign.rs`) shows Go's text built from the same format beside it. Confirmed by the oracle (2026-11-30): Go's `SignTransaction`, run by `tools/oracle/cmd/oprunner`'s `wallet.sign_transaction` with a supplied key map that lacks the needed key, prints each supplied WIF's encoding in the map, and `missing_supplied_key_redacts_the_wifs_go_prints` (`crates/purse-udb/tests/wallet_sign.rs`) shows Go's record beside dcr-purse's, equal once each WIF is replaced by `[redacted]`.*

## QK-0202 — SignTransaction validation asymmetries

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4809, 4824, 4832, 4877-4906

The 'multisig, not enough signatures' suppression inspects only the caller-supplied additionalPrevScripts map, never the script fetched from the wallet DB; errEval keeps only the last non-stack-underflow engine error, which is reported both as a SignatureError and as the fatal return; the compressed flag is always true; a missing previous output index panics.

Disposition (2026-11-30, ADR-0012 Rule 1; spec 08 §13 triage of 2026-11-29): reproduced, the three asymmetries shown in the reply. `purse_wallet::Wallet::sign_transaction` reads only the supplied map for the multisig check, keeps the last non-underflow engine failure as the fatal error beside its per-input entry, and uses every key as a compressed ECDSA key; the missing output index is QK-0493's (an error). Tests: `partial_multisig_is_silent_only_when_its_script_was_supplied`, `a_stack_underflow_is_never_fatal` (a supplied script that is not pay-to-script-hash: recorded, never fatal, also after a fatal failure), `other_engine_failures_are_also_fatal_the_last_one_kept` and the property `every_signed_input_verifies` (`crates/purse-wallet/tests/sign.rs`). Confirmed by the oracle (2026-11-30): the signing scripts of `crates/purse-udb/tests/data/signscripts` run a partial multisig input with its script read from the store (reported, `index 0 is invalid for stack size 0`, not fatal) and supplied (silent), and inputs whose existing script fails under `SigHashSingle` without an output (each reported and the last one fatal), every record equal to Go's on four networks (`signing_scripts_match_go`). The last-kept rule is told from a first-kept one by the scripts' transaction `s11`: its second and third inputs, unsigned under `SigHashSingle`, carry existing scripts that fail with `OP_EQUALVERIFY failed` and then `script returned early`, and Go reports both and the second as fatal, equal on four networks (a first-kept mutation of `sign_transaction` fails `signing_scripts_match_go` and `replay_signing_vectors`; no other record has two fatal engine failures with different texts).

## QK-0203 — AbandonTransaction doc vs code

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5062-5092

The comment says it does not error when the transaction does not exist unmined; the code returns NotExist for an unknown hash. Only the requested hash is notified as removed, not recursively removed descendants, and locked input outpoints are not released.

*2026-12-01 (slice P6, the oracle operation `wallet.abandon_transaction`): reproduced against Go by the hand-written scripts `79` to `82`, operations 162 to 165: an unmined send is abandoned, a second abandon of it and an abandon of a hash the wallet does not hold answer `NotExist` (`wallet.AbandonTransaction(<hash>): item does not exist`), and a mined transaction `Invalid`; `wallet.locked_outpoints` after the abandons is unchanged. The removed transaction notification goes to `purse-wallet`'s sink for the hash alone (the Rust runner holds a successful abandon to one notification of its hash); Go's runner has no notification client, so the notifications are not compared.*

## QK-0204 — SendOutputs without a network backend leaves the transaction recorded

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4592-4603; wallet/createtx.go:334-340

The transaction is recorded in the DB (and notified) before publishAndWatch resolves the backend; a missing backend returns NoPeers without abandoning it, so it is broadcast later by PublishUnminedTransactions even though the RPC call failed.

*2026-12-01 (slice P6): reproduced against Go by the hand-written scripts `79` to `82`, operation 198 (a session opened without a backend: the send fails with `NoPeers` after its record, and `store.unmined_tx_hashes` after the session lists it), by `83-wallet-send-watching`'s refusals before it and by the Phase 0 corpus script `21-wallet-select` (a treasury send recorded, then `NoPeers`).*

## QK-0205 — SelectInputs ignores the locked-outpoint set and rejects imported-xpub accounts

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/utxos.go:25-46

It holds lockedOutpointMu but passes a nil ignore function to MakeInputSource, so locked outputs can be selected; any account above LastAccount other than 0x7FFFFFFF fails with NotExist 'account not found'.

*Reproduced (2026-11-30, ADR-0012 Rule 1, the default; slice P5):* `purse_wallet::Wallet::select_inputs` holds the outpoint lock set's mutex and makes the store's input source with no ignore function, and refuses an account above the last one other than the imported account with Go's kind and text (`wallet.SelectInputs: item does not exist: account not found`, Go's `errors.E(op, err)` lifting the inner kind). Pinned by `select_inputs_is_the_store_source_ignoring_the_lock_set` in `crates/purse-wallet/tests/select.rs` (locked outputs selected, the account refusals). *Run through the oracle (2026-11-30, slice P5, second stage):* in `crates/purse-udb/tests/data/opscripts/65-wallet-select.json` to `68` (the four networks), op 76's `wallet.select_inputs` selects every output `wallet.reserve_outputs_for_amount` locked at ops 73 and 75; on mainnet (`68`), where op 73 locks a zero-value output, it selects all of them but that one, which the store's source skips locked or not (`wallet/udb/txmined.go:3227-3230`); and op 70 is refused with Go's text; Go's records and dcr-purse's are equal, the bytes drawn included.

## QK-0206 — Account notification key counts are off and wrap

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:589-627; wallet/wallet.go:2130, 2236, 3734, 3771

ExternalKeyCount/InternalKeyCount = min(2^31, lastUsed + gapLimit) with u32 wraparound: an unused branch (0xFFFFFFFF) with gap limit 20 reports 19, a branch with last used index 0 reports 20 (21 addresses are watched). The type comment claims notifications fire on any property change; only four call sites exist.

## QK-0207 — CreateVspPayment oddities

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4702-4756

Negative change (inputs cover the VSP fee but not the tx fee) is treated as dust and silently dropped; only the last signature error survives in the returned message (leading tab, trailing space); logs 'Failed to sign transaction: <nil>' when only per-input errors occurred; a change address is consumed even if no change output is added; the unpublished flag is written in a separate DB transaction before the tx exists.

## QK-0208 — NewBalances is computed but never transmitted

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:183-212, 246-252, 340-349; internal/rpc/rpcserver/server.go:2397-2403

Every transaction notification scans the whole unspent set to compute per-account balances returned in Go map order, but the gRPC handler does not put them in the response. The only observable effect is that a failure while computing them suppresses the whole notification.

## QK-0209 — Treasury base and treasury spend classify as coinbase

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:430-442; internal/compat/compat.go; dcrd/blockchain/standalone@v2.3.0/tx.go:49-102

TxTransactionType and OutputInfo.FromCoinbase use compat.IsEitherCoinBaseTx, whose first test (isTreasuryEnabled=false) accepts any single-input transaction with a null previous outpoint; treasury adds are 'regular'.

## QK-0210 — Silent zero values in transaction summaries

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:59-112, 146-162

lookupOutputChain returns account 0, amount 0, nil address and nil script when the address lookup fails or the script yields no address (the entry is still emitted); lookupInputAccount returns account 0 on every failure. Account 0 then joins the relevant-accounts set.

## QK-0211 — Confirmation notification details

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:820-988

A result is emitted on every tip change even with an empty watch set; the invalidation test marks any tx (including still-valid stake-tree txs) in a stake-invalidated block as -1 and is skipped at height 0 and for the tip block; Watch reorders results by swap-removal, mutates the caller's slice and still adds remaining hashes to the watch set after a DB error; per-block result order is Go map order; Recv always returns context.Canceled.

## QK-0212 — Notifications sent from inside uncommitted DB transactions

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/chainntfns.go:261-262, 659-672; wallet/notifications.go:225-261

Unmined-transaction notifications and pruning removals are sent before the enclosing write transaction commits (with the server mutex and usually lockedOutpointMu held); if the transaction then fails, subscribers were told about state that never existed, and a slow subscriber holds the wallet's writer open.

Disposition (project owner, 2026-11-19; ADR-0015 Open point 3): reproduced in 1.0 (ADR-0012 Rule 1). The notifications are generated inside the transaction and not held until it commits, so a client can be told of a transaction whose recording then failed; revisited with Phase 5's code. The last clause does not carry over: under ADR-0015 a notification-stream subscriber never holds the writer open, since the producer only pushes onto its queue (QK-0737).

## QK-0213 — NeedsAccountsSync doc vs code

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5191-5223

The comment says the genesis block must be the main chain tip; the code checks only that the last account is 0 and account 0 has no address rows.

## QK-0214 — Relevance by last sigscript push; P2PK outputs not relevant

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:4955-4981

isRelevantTx hashes the final data push of each signature script and looks it up as an address id, so any P2PKH spend from a wallet address matches via its pubkey even if the output is unknown; outputs paying directly to a wallet pubkey are not relevant because pubkey addresses do not implement Hash160er, although processTransactionRecord would credit them.

Confirmed by the oracle (2026-12-01, slice P6) on the four networks, through `PublishTransaction`: the hand-written scripts `79` to `82`, operations 205 to 219 and 243 to 257. A P2PKH spend signed by the imported key `k1` of a mined output that pays it but is not recorded as a credit (`pkspends`) is recorded, its only link to the wallet being the public key pushed last. So are a signed spend of an imported 1-of-1 multisig script's P2SH output, also not a credit (`msspends`), and a foreign input whose signature script ends in a push of that script (`rsonly`). The same push followed by `OP_1` or by a truncated `OP_PUSHDATA1` (`rstail`, `rsbad`: no final data push), and a push of a multisig script the wallet does not record (`msforeign`), are not recorded. A foreign input paying a recorded address is recorded with its credit (`outpay`); a P2PK output of `k1`'s key is not recorded (`p2pkout`). `store.unmined_tx_hashes` after the session and the final export are equal on both sides. Disposition: reproduced (ADR-0012 Rule 1: which transactions `sendrawtransaction` records shows in `listtransactions`). `purse-wallet`'s `publish_transaction_input_relevance_follows_the_final_push` (`tests/createtx.rs`) pins the input branch's cases without the oracle.

## QK-0215 — Partial pre-DCP0005 validation reports a hash mismatch

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5235-5266; validate/validate.go:107-130

On a wallet not yet synced to the activation height ValidatePreDCP0005CFilters hashes whatever filters exist and returns 'hash of provided cfilters ... does not match expected hash ...' rather than a not-synced error; on simnet/regnet it fails with 'The current network does not have pre-DCP0005 cfilters'.

## QK-0216 — MixSplitLimit zero throttles all mixing

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5374-5384, 5418; internal/loader/loader.go:259-274; wallet/mixing.go:240-246, 388-395

Open builds one semaphore channel of capacity Config.MixSplitLimit per split point; the loader's CreateNewWallet path omits the field, so a wallet created and used in the same process gets capacity 0 and every mix request returns the throttled error. Open also panics (not errors) on a duplicate deployment id.

## QK-0217 — Map-ordered results and misspelled names

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5556-5633; internal/rpc/rpcserver/server.go:3855-3861

GetVSPTicketsByFeeStatus returns hashes in Go map order; GetCoinjoinTxsSumbByAcct returns a map that gRPC flattens in map order; the misspellings 'Sumb' and 'Outputsp' are part of the Go and gRPC API names. The coinjoin 'sum' is a count of outputs, not an amount.

## QK-0218 — Dead Live branch and SPV ticket listing

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:2899-2901, 5715-5721; wallet/tickets.go:44-73

GetTickets without an RPC client never yields TicketStatusLive, so that case in ForUnspentUnexpiredTickets is unreachable and unmined tickets are excluded; LiveTicketHashes with a nil querier (SPV) returns no matured tickets at all and treats unmined tickets as immature.

## QK-0219 — Re-publishing a known transaction re-notifies

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5124-5157; wallet/udb/txunmined.go:26-34; wallet/chainntfns.go:450-456

PublishTransaction on a transaction already stored unmined runs processTransactionRecord again (InsertMemPoolTx returns nil for an existing unmined record) and fires a second unmined notification; if it is already mined it logs a warning, still broadcasts, and a failed broadcast triggers an abandon attempt that fails with Invalid (logged at WARN).

*2026-11-30 (slice P4): `AddTransaction` does the same for a transaction already unmined, on the path `purse_wallet::Wallet::add_transaction` ports: the record path runs again, so the inputs leave the lock set again, the addresses are marked used again, a credit for an output that has become the wallet's since the first time is added, the outpoints are loaded into the filter again and a second notification is sent; a transaction already mined ends the path at `InsertMemPoolTx`'s `Exist` with no error and nothing else done. Reproduced (ADR-0012 Rule 1); pinned by `duplicates_run_the_path_again_and_mined_ones_end_it` in `crates/purse-wallet/tests/unmined.rs` and by the property test there (repeated transactions). Run against Go by `wallet.add_transaction` in the hand-written scripts `74` to `77` (`u1`, `sspend_signed` and `u2` recorded twice, and the mined `fund`, whose record is the empty list) and in the generated scripts (repeats drawn).*

## QK-0220 — Nested read transactions can deadlock under bbolt

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5741, 5756-5762, 5799; bbolt@v1.3.12/db.go:433, 735

UnprocessedTickets, ProcessedTickets and RPC callbacks given to ForUnspentUnexpiredTickets open new Views (VSPFeeHashForTicket, IsVSPTicketConfirmed, VSPHostForTicket) while the GetTickets View is open on the same goroutine. bbolt read transactions hold the mmap read lock for their lifetime and a writer growing the mapping takes the write lock, so a writer queued between the outer and inner read deadlocks all three.

## QK-0221 — Go-runtime dependence

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:499-523, 740-745, 927-971; wallet/udb/txdb.go:566

Correctness of &txHash in ConfirmationNotificationsClient.process and of the goroutine-per-client loop in notifyMainChainTipChanged depends on per-iteration loop variables (Go >= 1.22); receive times come from time.Now() and are persisted with one-second resolution; Done() must be called exactly once and removal reorders the client slice.

## QK-0222 — Second Done call is harmless despite the 'exactly once' contract

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:502-523

The remover goroutine finds no matching channel and closes nothing; the drainer exits at once because the channel is already closed. No double-close panic.

## QK-0223 — Confirmation block hash is looked up by height

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:860-872, 956-968

For confs > 0 the reported BlockHash is GetMainChainBlockHashForHeight(TxBlockHeight(hash)), not the block hash stored with the transaction record.

## QK-0224 — TransactionNotificationsClient.C is receive-only, the other three client channels are bidirectional

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/notifications.go:478, 532, 631, 687

Go callers could send on or close the removed-transaction, account and tip-changed channels; no in-tree caller does.

## QK-0225 — Misleading doc comments on PublishTransaction, SetPublished, MixingEnabled, ProcessedTickets/UnprocessedTickets and Open

Spec: [08](specs/08-wallet-core-part3.md). Source: wallet/wallet.go:5100-5102, 5635, 5532-5533, 5749-5751, 5793-5795, 5338-5339

PublishTransaction claims the transaction is not added on send failure (it is added, notified, then removed); SetPublished(false) adds the unpublished marker; MixingEnabled reports only the config flag; the ticket helpers return *VSPTicket, not hashes.

## QK-0226 — CreateSignature has no input-index bounds check

Spec: [08](specs/08-wallet-core-part3.md). Source: dcrd/txscript@v4.1.2/sighash.go:236-251

dcrd's signature hash path errors only for an unparsable script or SigHashSingle with idx >= outputs; idx >= len(TxIn) panics with AnyOneCanPay and is otherwise unchecked (UNVERIFIED by execution).

## QK-0227 — Nil dereference in isAncestorOf during header validation

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/difficulty.go:675-709, wallet/difficulty.go:428-432, wallet/difficulty.go:482-494

ancestorHeaderAtHeight returns (nil, nil) when the requested height exceeds the target's height; isAncestorOf then calls BlockHash() on the nil header and panics (dcrd's equivalent returns false). Triggered when a header reaches the cached-candidate-anchor step (version >= min blake3 version, height >= first possible activation height, blake3 hash <= its own claimed target, which is not range-checked) while its parent is below the cached anchor height, e.g. a header forking off the main chain below the anchor. Reachability from an untrusted SPV peer is unverified. The Rust port must return 'not an ancestor'.

Confirmation (2026-11-19, ADR-0017): the panic was run in a scratch copy of dcrwallet at the pin, not kept in the repository. `checkDifficultyPositional` with mainnet parameters, a cached candidate anchor at height 794367, a parent at 700000 and a version-10 header at 700001 whose `Bits` are `0x207fffff` (its blake3 hash met that target after three nonces) panics with a nil pointer dereference. Reachability, read from the source: during the start-up header sync (`initialSyncHeaders`, spv/sync.go:1616, :1680), `getheaders` goes only to a peer that advertised a height above the wallet's main-chain tip (spv/backend.go:39-46); its reply's first parent must be one of the locators (p2p/peering.go:1125-1144), which reach below the anchor, and the reply must be a full batch of 2,000 headers or end at the advertised height (p2p/peering.go:1112-1121), so for a wallet past the anchor a full batch whose first header alone is crafted. The anchor must already be cached in that run, which an earlier batch with a valid post-activation header does. The panic then happens on the SPV syncer's initial-sync goroutine (spv/backend.go:353), where nothing recovers (dcrwallet.go:180 covers only the main goroutine), so the process exits. Announcements do not reach it in practice: they are refused before the initial sync ends (p2p/peering.go:1100-1106; spv/sync.go:1066), and afterwards `handleBlockAnnouncements` rejects a first header more than 256 blocks below the tip before the parent lookup (spv/sync.go:1398-1405); a synced wallet would need an anchor cached near the tip, about one real block's blake3 work. The path through a peer was not run. This answers spec 09 Q-7. An upstream-report candidate (ADR-0017, S1).

## QK-0228 — Positional-only PoW difficulty; PoW hash not recomputed

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/difficulty.go:363-377, wallet/difficulty.go:883-893, spv/backend.go:327-338

A header is accepted if its bits match EMA or ASERT against any eligible candidate anchor; the 'contextual checks that happen later' mentioned in the comment do not exist in the wallet. The blake256 PoW check uses the caller-supplied BlockNode.Hash (SPV takes it from the next header's PrevBlock) rather than hashing the header, and either blake256 or blake3 PoW passes regardless of which difficulty algorithm matched.

## QK-0229 — Cfilter-based account discovery is not a binary search

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:516-534

After a linear scan of the first 2*accountGapLimit accounts, the fallback loop only lowers hi (lo stays 2), probing a fixed halving sequence of segments. With account gap limit 10 the low end of the sequence is accounts [130,140), [70,80), [40,50), [20,30); used accounts in unprobed segments >= 20 are never discovered on SPV. The dcrd exists-address variant is a real bisect.

## QK-0230 — cacheMissingCommitments returns early instead of continuing

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:82-84

When a 500-hash chunk contains no uncached blocks the function returns nil, leaving later chunks unfetched; their blocks then look like they contain no scripts. Reachable only with more than 500 matching blocks during account discovery.

## QK-0231 — Reorg back onto a detached block without wallet transactions stalls the marker (RPC mode)

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:160-166, wallet/chainntfns.go:212-239, wallet/sidechains.go:88-102, chain/sync.go:874-883

ChainSwitch sets detached nodes' RelevantTxs to removedTxs[hash], which is nil for blocks with no wallet transactions. If such a node is re-attached later (the RPC syncer's AddBlockNode rejects the fresh blockconnected node as a duplicate and keeps the old one), the marker loop stops at it and the gap rule blocks all later advances; RescanPoint stays non-nil (no incremental address watching, ticket buyer idle) until a rescan runs. SPV overwrites RelevantTxs and is unaffected.

## QK-0232 — Discovered accounts' address buffers start at lastUsed = 0

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:811-815, wallet/discovery.go:919-935, wallet/cointype.go:53-55

Buffers for accounts created by discovery use zero values rather than the 0xFFFFFFFF 'none used' sentinel; for a branch with no discovered usage the next address handed out is child 1, not child 0, until the wallet is reopened.

## QK-0233 — Treasury vote bytes depend on Go map iteration

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/wallet.go:274-289, wallet/chainntfns.go:806-824

GetAllTSpends iterates a map, so the order of (tspend hash, vote) pairs in the vote's OP_RETURN output, and therefore the vote transaction hash, is nondeterministic when more than one tspend is voted.

## QK-0234 — RPC account discovery ignores the gapLimit argument

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:627, wallet/discovery.go:649

existsAddrIndexFinder.branchUsed derives wallet.gapLimit (configured) addresses while findLastUsedAddress uses the gapLimit passed to DiscoverActiveAddresses.

## QK-0235 — ChainSwitch side effects are not atomic with the DB transaction

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:261-316, wallet/chainntfns.go:469-473, wallet/chainntfns.go:505-517

lockedOutpoints deletions, queued notifications, VSP RemoveTicket calls and multisig-script filter loads happen inside the update closure and are not undone on failure. After a successful commit a watchHDAddrs error makes ChainSwitch return an error without the detached chain, without pruning the forest and without tip notifications. vspClients is read without its mutex.

## QK-0236 — Rescan saver goroutine leak and blocking progress send

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/rescan.go:296-348, internal/rpc/rpcserver/server.go:472-481

If NetworkBackend.Rescan fails, the saver goroutine still commits the pending partial batch and then blocks forever on an unbuffered channel. Progress sends are not cancellable: a consumer that stops reading leaves the rescan goroutine blocked once the 1-element buffer fills.

## QK-0237 — Vote log pairs the wrong ticket; zero-vote publish

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:735-893

After nil votes are removed by swap-compaction, the 'Voting on block' log indexes ticketHashes and usedVoteBits by the compacted position, so it can name a different ticket/bits. A failed build view is logged, not returned. PublishTransactions is called with zero transactions when nothing was built. GetAllTSpends (nested DB view) runs once per ticket.

## QK-0238 — Forest nondeterminism, root-only best chain, and consistency panic

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/sidechains.go:147-186, wallet/sidechains.go:206-223, wallet/sidechains.go:274-303, chain/sync.go:281-322

Equal-work tips and the order of trees from pruneChain follow Go map iteration; when all tips are invalid best() returns only the root; AddBlockNode panics ('sidechain forest internal consistency error') if a waiting orphan's height is not parent+1; the RPC header sync adds nodes before validating them.

## QK-0239 — Rescan progress doc vs code; first rescan never logs

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/rescan.go:208-218, wallet/rescan.go:346-348

The comment says progress starts with the start height; the code reports only the last height of each 2000-block batch. The first rescan in a process lifetime does not log discovered transactions (flag is set after being read).

## QK-0240 — DCP0001 gate in ChainSwitch uses the pre-switch tip height

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:246

The decision whether the next ticket price is computable for unmined pruning tests the tip height read before the switch, not the new tip.

## QK-0241 — AddTransaction demotes non-main-chain block hashes to unmined; no relevance check before insert

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:365-380, wallet/chainntfns.go:446-462

A non-nil blockHash that is not a main-chain block silently makes the transaction unmined. processTransactionRecord inserts the record before examining any input or output, so unrelated transactions passed by a caller are stored.

*2026-11-30 (slice P4): the second sentence is reproduced by `purse_wallet::Wallet::add_transaction` (Go's nil block hash; a transaction that pays and spends nothing of the wallet's is recorded unmined: `other`, a foreign input whose signature script names a multisig script of foreign keys and a foreign output, in `p2sh_multisig_signature_scripts_import_their_script`, and the property test's foreign-only transactions, in `crates/purse-wallet/tests/unmined.rs`). The block-hash argument, and with it the first sentence, comes with the mined branch in Phase 5.*

## QK-0242 — validate leniency

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: validate/validate.go:74-89, spv/backend.go:82-85

Callers accept a block when either the separate-roots or the combined-root merkle check passes, with no height gate; cfilters below the DCP0005 height are accepted without an inclusion proof.

## QK-0243 — Wrong op string and unused API

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/sidechains.go:363, wallet/rescan.go:532-581

FullSideChain errors carry op 'wallet.EvaluateBestChain'. SetBirthStateAndScan does not scan, returns one error unwrapped, mutates its argument and has no in-repository caller.

## QK-0244 — Testnet ASERT clamp compares compact encodings

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/difficulty.go:335-337, wallet/difficulty.go:259-263

The testnet3 maximum-difficulty clamp on the ASERT path compares uint32 compact bits numerically (not targets) and applies at every height, unlike the EMA path which is gated at height 962928.

## QK-0245 — Mixed ancestor walks

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/difficulty.go:581-600, wallet/difficulty.go:675-695

sumPurchasedTickets and findPrevTestNetDifficulty follow PrevBlock hashes below chain[0] while ancestorHeaderAtHeight and the EMA window walk use main-chain heights; they agree only when the starting header's ancestry is the main chain (NextStakeDifficultyAfterHeader with a stored side-chain header mixes them).

## QK-0246 — Inclusive watch ranges and duplicate filter entries

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/wallet.go:1003-1036, spv/backend.go:423-427

watchHDAddrs loads count+1 children on first watch and re-sends the lastWatched child on each incremental watch; the SPV backend appends every address to its cfilter match-entry list without deduplication.

## QK-0247 — gRPC CreateWallet tests set_birth_time twice

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: internal/rpc/rpcserver/server.go:2713-2752

The second condition should test set_birth_height. set_birth_time therefore stores a height-based birthday at birth_height (time discarded after the 24h validation), and set_birth_height alone falls through to the default SetFromHeight with height 0.

## QK-0248 — --watchlast leaves never-used branches unwatched

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/wallet.go:931-932,1003-1006,1014

For a branch with no returned address end = gapLimit-1, the unsigned end - gapLimit wraps, start becomes 0xFFFFFFFF - watchLast > end, and the load loop does not run; lastWatched is still set to end.

*Disposition: as QK-0138's, a Rule 7 case fixed when `watchHDAddrs` is built, with a PARITY.md divergence row then (decided, project owner, 2026-11-29; spec 09 §12 item 16).*

*Built, 2026-11-30: as QK-0138's note of that date.*

*2026-11-30: Go's result shown, as QK-0138's note of that date.*

## QK-0249 — Discovered account name collision aborts discovery

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:785-789; wallet/udb/addressmanager.go:2100-2105

Accounts are named account-<n> unconditionally; an existing account with that name makes NewAccount fail with kind Exist and the single update creating the whole batch rolls back.

## QK-0250 — filterBlocks leaks workers on a database error

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:397-405

The cfilter batch read error path returns without closing the work channel, leaving runtime.NumCPU() goroutines blocked forever.

## QK-0251 — AddTransaction rejections keyed on blockHash == nil

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:336-380; internal/rpc/jsonrpc/methods.go:459-479

Unmined-tspend and orphan-vote rejections run before the block lookup; with a non-nil hash of a non-main-chain block the transaction is recorded as unmined without them.

*2026-11-30 (slice P4): with a nil block hash both rejections are reproduced by `purse_wallet::Wallet::add_transaction` (`unmined_treasury_spends_are_dropped`, `votes_and_revocations_keep_their_inputs_locked_and_orphan_votes_are_dropped` in `crates/purse-wallet/tests/unmined.rs`); the non-main-chain block case needs the block-hash argument, Phase 5's.*

## QK-0252 — Backend Blocks results trusted by position and length

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/discovery.go:85-91,342-354

Discovery ranges over the returned slice and indexes the request by position; shorter results are silently accepted, longer ones panic, and block hashes are never compared.

## QK-0253 — Last-returned child index is not persisted by address allocation

Spec: [10](specs/10-tx-construction.md). Source: wallet/addresses.go:468-502,623-636; wallet/wallet.go:5471-5480; wallet/udb/addressmanager.go:1949-1970

nextAddress/UpdateDB write only address rows and never call MarkReturnedChildIndex (dropped by commit bea91d63). Since the cursor is initialised at open as LastReturned - LastUsed, addresses handed out but unused are re-issued after a restart, and gRPC account key counts and the watchHDAddrs upper bound do not advance on getnewaddress. Only MarkUsedChildIndex and SyncLastReturnedAddress write extret/intret.

*Pending owner (2026-11-29; spec 10 §12 question 1; owner question OQ4 in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md); ADR-0012 Rule 11). Proposed disposition: restore the `MarkReturnedChildIndex` write in `UpdateDB`, in the same write transaction (option (b)), a divergence with a PARITY.md row; the differential then checks dcr-purse's last-returned indexes against the larger of Go's value and the highest child Go returned on the branch, instead of leaving the fields out. The other options put to the owner: (a) reproduce the pin; (c) restore the write for allocations under the ignore policy only, which is Rule 7's default for QK-0792. Until the ruling the code reproduces the pin, apart from QK-0792 once the oracle confirms it.*

*Decided, project owner, 2026-11-29 (OQ4, option (b)): as proposed. `UpdateDB` makes the `MarkReturnedChildIndex` write again, in the same write transaction, a divergence with a PARITY.md row when built (slice P3); the differential checks dcr-purse's last-returned indexes against the larger of Go's value and the highest child Go returned on the branch. It covers QK-0792.*

*Built, 2026-11-30: `AccountBranchChildUpdates::update_db` (`crates/purse-wallet/src/addresses.rs`) calls `MarkReturnedChildIndex` after `SyncAccountToAddrIndex` for each issued child, in the same write transaction; PARITY.md `purse-wallet` item (5), test `the_last_returned_child_survives_a_reopen`. The differential's check against Go's values is not yet written (the Rust runner's issuance operations are still pending).* *2026-12-02: written since 2026-11-30. Both runners run the issuance operations; `18-wallet-addresses` is checked against the larger of Go's value and the highest child returned, and the generated address scripts state the divergence in Go's input (PARITY.md `purse-wallet` item (5)).*

*2026-11-30, later: the differential's check is written in two forms. The Phase 0 corpus script `18-wallet-addresses` is checked with each last returned child the larger of Go's value and the highest child the Rust run returned (`support::gocorpus`); the generated address scripts (`crates/purse-udb/tests/support/addrgen.rs`, `generated_wallet_address_scripts_match_go`) state the divergence in Go's input, Go running each script with a `SyncLastReturnedAddress` of every address the Rust run issued right after its issuance, every record and export then equal, with Go's run of the script as written shown beside (PARITY.md `purse-wallet` item (5)).*

## QK-0254 — Change-address gap policy differs by call site

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:134-139,413-426,671-676,821-822,1037-1043

authorTx (SendOutputs) uses gapPolicyWrap; the default change source of Wallet.NewUnsignedTransaction, the treasury change source and the multisig change source leave the policy at its zero value (gapPolicyError), so ConstructTransaction, fundrawtransaction without a change address, sendtotreasury and sendtomultisig fail with the gap-limit Policy error once gapLimit unused internal addresses were issued; mixedSplit and consolidate use gapPolicyIgnore.

## QK-0255 — Lock-order inversion between address buffers and DB write transaction

Spec: [10](specs/10-tx-construction.md). Source: wallet/addresses.go:521-552; wallet/discovery.go:893-938

Self-contained nextAddress opens a write transaction then locks addressBuffersMu; DiscoverActiveAddresses locks addressBuffersMu then opens a write transaction (with a comment claiming that is the usual order). Concurrent allocation during discovery can deadlock.

Disposition (project owner, 2026-11-19; ADR-0008 Open point 2): not reproduced. dcr-purse takes the database write transaction before the address-buffer lock at every site, the order dcrwallet documents and uses everywhere but one; `DiscoverActiveAddresses` opens its transaction before the lock. The inversion is a possible deadlock in the Go, and no result an outside observer sees depends on it. To be listed under PARITY.md's deliberate divergences when the address-buffer code is built (Phase 4).

*Built, 2026-11-30: every site in `crates/purse-wallet` that holds both takes the write transaction first; PARITY.md `purse-wallet` item (9).*

## QK-0256 — SyncLastReturnedAddress does not advance the in-memory cursor on a branch with no used address

Spec: [10](specs/10-tx-construction.md). Source: wallet/addresses.go:872-874

The cursor is only set when lastUsed != 0xffffffff; the database is updated regardless, so the documented 'next address is child+1' holds only after restart for fresh branches.

*Reproduced, 2026-11-30 (ADR-0012 Rule 1): `Wallet::sync_last_returned_address` keeps the cursor of a branch with no used address and writes the database; PARITY.md `purse-wallet` item (6). Compared with Go by the oracle runner's `wallet.sync_last_returned_address` in hand-written scripts `70` to `73` (`crates/purse-udb/tests/data/opscripts`: account 1's external branch synced to child 3, its next index unchanged) and in the generated address scripts.*

## QK-0257 — CurrentAddress returns the next address to be issued, not the most recently issued

Spec: [10](specs/10-tx-construction.md). Source: wallet/wallet.go:1948-1973

It derives lastUsed + 1 + cursor without advancing, without gap policy, and without skipping invalid children, contradicting its doc comment.

## QK-0258 — Discovery-created account buffers start with lastUsed = 0

Spec: [10](specs/10-tx-construction.md). Source: wallet/discovery.go:811-815

Buffers for accounts created during account discovery use Go zero values instead of 0xffffffff, so a branch with no on-chain usage issues child 1 first until the next restart.

## QK-0259 — authorTx leaves inputs unreserved between authoring and recording

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:389-400,435-439,516-517

Inputs are added to and removed from the lock set while lockedOutpointMu is held continuously (unobservable). Between authorTx returning and recordAuthoredTx nothing reserves them, so two concurrent sends can pick the same UTXO and the second fails at record/publish.

Disposition (2026-11-29, ADR-0012 Rule 1; spec 10 §12 question 9): not reproduced. Whether two concurrent sends pick the same output depends on how their threads interleave, so the outcome does not repeat for the same input and no external observer can depend on it; timing is not a surface. dcr-purse holds the inputs in the locked-outpoint set from authoring through recording and releases them when recording fails or the transaction is abandoned. A design row in PARITY.md when `createtx` is built (Phase 4); the deterministic differential, which runs one call at a time, cannot reach the window and does not try.

*2026-12-01 (slice P6): handled as spec 10 §12 question 9's design row (PARITY.md, `purse-wallet`, transaction creation and sends): dcr-purse holds the lock set, with the authored inputs in it, from authoring until the record's write transaction ends. The set a send leaves is Go's, so no script can tell the two apart; `crates/purse-wallet/src/createtx.rs`'s unit test `inputs_stay_locked_from_authoring_to_the_record` and `crates/purse-wallet/tests/createtx.rs`'s concurrent lock-order test pin the order (lock set, store transaction, address-buffer lock).*

## QK-0260 — Dust remainder inflates the fee; sweeps can yield zero-output transactions

Spec: [10](specs/10-tx-construction.md). Source: wallet/txauthor/author.go:126-157

When change is zero or dust the loop drops it without recomputing the fee for the smaller size; with no caller outputs (sweep) a dust remainder returns a transaction with no outputs and no error.

Confirmed by the oracle (`tools/oracle/cmd/txauthor`, 2026-11-19): with a zero or dust remainder the loop returns no change output, the fee keeps the remainder, and the size estimate is recomputed without change; a sweep (no outputs) with a dust remainder returns a transaction with no outputs and no error. Disposition: reproduced (ADR-0012 Rule 1). Pinned by the `author` differential and frozen vectors of `crates/purse-txauthor` (the dust edges of `edge_author_cases` in `tests/common/mod.rs`) and by `dust_sweep_has_no_outputs` (`src/author.rs`).

## QK-0261 — Wallet.NewUnsignedTransaction rejects imported-xpub and imported-voting accounts

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:101-109,138

The account existence check compares against LastAccount, so account numbers above 0x7fffffff fail with NotExist 'missing account'; authorTx has no such check. The default change source there also uses context.Background().

*2026-12-01 (slice P6, the oracle operation `wallet.new_unsigned_transaction`): reproduced against Go by the hand-written scripts `79` to `82`: the imported xpub account (`2147483648`) and account 9 answer `wallet.NewUnsignedTransaction: item does not exist: missing account` without drawing, the imported account passes the check, and the same imported xpub account reaches `authorTx` through `SendOutputs`, which has no such check, and fails at signing (`no private key for watched/0/0`).*

## QK-0262 — Misused size constants produce observable fee over-estimates

Spec: [10](specs/10-tx-construction.md). Source: wallet/wallet.go:1665-1666; internal/rpc/jsonrpc/methods.go:4270,4316

PurchaseTickets' fee-split estimate passes RedeemP2PKHInputSize (166, a full input size) as a sigScript size; JSON-RPC spendoutputs passes 166 per input and declares a change ScriptSize of P2PKHOutputSize (36). Fees are higher than the formula intends.

## QK-0263 — Panics reachable from callers

Spec: [10](specs/10-tx-construction.md). Source: internal/rpc/jsonrpc/methods.go:4389; wallet/txauthor/author.go:171-175; wallet/addresses.go:306-318; cmd/movefunds/main.go:189

JSON-RPC spendoutputs calls RandomizeChangePosition unconditionally; with no change output RandomizeOutputPosition indexes -1 and panics. xpubAddress.PubKey panics on derivation error. cmd/movefunds passes a nil ChangeSource, which panics at ScriptSize().

Confirmed by the oracle (`tools/oracle/cmd/txauthor`, 2026-11-19) for the txauthor part: `RandomizeOutputPosition` panics with "rand: invalid argument to Int32N" on an empty slice (before drawing) and with "runtime error: index out of range [i]" ("... with length n" for a too-large index) after drawing, leaving the outputs and `ChangeIndex` unchanged. Disposition for that part: divergence under ADR-0012 Rule 2(c), since `spendoutputs` reaches it from an RPC request (QK-0492); `purse-txauthor`'s `randomize_output_position_with` and `AuthoredTx::randomize_change_position_with` return an error of kind `Invalid` with dcr-purse's own text at exactly those inputs, drawing first where Go draws first, and change nothing. Pinned by `bad_index_draws_then_fails_unchanged` and `no_outputs_draws_nothing` (`src/random.rs`); the `randomize` differential and frozen vectors compare every such call with Go's panic, whose text the oracle cuts after "out of range" (ADR-0002). The nil change source of `cmd/movefunds` cannot be written in Rust (ADR-0012 Rule 4; `cmd/movefunds` is not ported, PARITY.md). `xpubAddress.PubKey` is not in this crate.

Disposition of the `xpubAddress.PubKey` part (2026-11-29, ADR-0012 Rule 2; spec 10 quirk 37): an assertion on the wallet's own state. Its two derivations repeat the ones the address was built from (Go's comment, wallet/addresses.go:307-308), so only a defect in the wallet reaches the panic, and Rule 2 keeps such an assertion as a stop (a Rust panic, aborting in release), with a PARITY.md line under `purse-wallet` when the address wrappers are built (Phase 4). An implementation that keeps the public key it derived when it built the address has no failure path there, and then needs no such line.

## QK-0264 — sendtomultisig legacy path

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:584-594,625-631,659-723

Requires amount + 0.5 DCR selectable on mainnet/testnet3 (keyed on network magic, including retired testnet2 0x48e7a065); estimates P2PKH inputs at 110 bytes; adds change without a dust test; no script self-verification; returns CreatedTx with unset ChangeAddr/ChangeIndex/Fee; publishes inside the open write transaction; records only the multisig output row, not the transaction, so spent inputs stay selectable until the transaction returns from the network.

*Triage (2026-11-29; spec 10 §12 question 5). The unrecorded transaction (spec 10 quirk 28) is pending owner together with what comes with it, the inputs released when the call returns and the change not credited: QK-0797. The parts that reach the transaction's bytes (the allowance by network magic, the 110-byte estimate, change added without a dust test, no script self-verification) are reproduced under ADR-0012 Rule 1, to be confirmed and pinned by the oracle when multisig is built (Phase 4). The unset `ChangeAddr`, `ChangeIndex` and `Fee` are not observable (Rule 5; trace: `grep -rn 'CreateMultisigTx(\|txToMultisig(' --include=*.go` at the pin, tests excluded, finds four lines: the two definitions, wallet/createtx.go:544 and wallet/wallet.go:1544, the wrapper's call, wallet/wallet.go:1546, and the one caller, internal/rpc/jsonrpc/methods.go:4655, `sendtomultisig`, whose result, :4654-4669, reads `MsgTx` alone).*

*Decided, project owner, 2026-11-29 (OQ5, option (b)): quirk 28 is not reproduced. sendtomultisig records its transaction and credits through `InsertMemPoolTx` before publishing, in the same write transaction, and the transaction's bytes are unchanged (QK-0797; slice P7).*

*2026-12-01 (slice P7, Rust side): implemented in `crates/purse-wallet/src/multisig.rs`. Reproduced: the allowance by magic (`multisig_fee_allowance`, the testnet2 magic `0x48e7a065` included), the 110-byte estimate, change estimated against the allowance and added against the fee with no dust test, no script self-verification, the unset `CreatedTx` change fields, the publish inside the write transaction. Quirk 28 is not reproduced, as decided (QK-0797). Checked against a model of `txToMultisigInternal` (`tests/multisig.rs`); not yet confirmed by an oracle script.*

*2026-12-01 (slice P7, oracle): confirmed by the oracle on the four networks. The hand-written scripts `84` to `87` (operations 38 to 89 of each) hold every multisig send's transaction, P2SH address and script, its publish and its filter load, and the bytes drawn, equal on both sides: 1-of-1, 2-of-3 and 3-of-3 sends, a send of two foreign keys, a key off the curve (which `MultiSigScriptV0` takes), the threshold and key refusals, the balance refusals and the high-fee guard (operation 78: kind `Policy` on simnet and regnet, where the allowance is 30,000 atoms, `InsufficientBalance` on testnet3 and mainnet, where it is 50,000,000 and the selection falls short first). `CreatedTx`'s change fields read as Go sets them (`changeaddr` null, `changeindex` −1, `fee` 0) in every record. Quirk 28 is shown in `multisig_sends_record_where_go_does_not` (`crates/purse-udb/tests/oracle.rs`): Go's export after the send holds the multisig row and the change child's row and nothing else of the transaction, printed beside dcr-purse's (QK-0797). Disposition unchanged.*

## QK-0265 — Consolidation is not randomised and publishes inside the write transaction

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:785-920

consolidate always takes the lowest-keyed confirmed outputs (minconf 1), fails with InsufficientBalance when maxNumIns <= 0, publishes before commit, and does not reload the backend filter.

*2026-12-01 (slice P7, Rust side): reproduced in `crates/purse-wallet/src/consolidate.rs`: the store's order, the lowest keys first, minconf 1, the mainnet 100,000-byte cap (`MAINNET_CONSOLIDATION_MAX_TX_SIZE`), the dust output refused with `InsufficientBalance` (also for a count of 0), the publish before the commit, no filter reload. A negative count is QK-0795's. Checked against a model of `compressWalletInternal` (`tests/multisig.rs`); not yet confirmed by an oracle script.*

*2026-12-01 (slice P7, oracle): confirmed by the oracle on the four networks. The hand-written scripts `84` to `87` (operations 110 to 137) consolidate over a block of new outputs: a locked wallet refused at signing after the change address is taken, the dust result refused with `InsufficientBalance` (two outputs of 1,000 and 1,500 atoms), one eligible output refused (`too few outputs to consolidate`), a count of 0 (`InsufficientBalance`), a refused publish rolled back, two inputs of the lowest keys, the rest to a child of the account, an account's outputs to a foreign P2SH address, the imported account's outputs; every record equal, the published transactions' bytes included, and no consolidation draws. The mainnet script `87` adds 610 outputs of 100,000 atoms: its consolidation asked for 1,000 inputs stops at 602 (operation 784), the 100,000-byte cap, and the next takes the 10 left (operation 785). Disposition unchanged.*

## QK-0266 — signP2PKHMsgTx silently leaves inputs unsigned

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:1998-2006

An input whose previous script does not yield exactly one address is skipped without error; non-P2PKH single-address scripts return kind Bug.

Disposition (2026-11-30, ADR-0012 Rule 1): reproduced by `purse_wallet::Wallet::sign_p2pkh_msg_tx`, which skips such an input without an error and returns kind `Bug` for a single address of another type, inputs signed before it staying signed (`sign_p2pkh_msg_tx_signs_p2pkh_and_skips_others`, `crates/purse-wallet/tests/sign.rs`). Its callers (consolidation, multisig, ticket purchase) come with transaction construction; no oracle run yet.

*2026-12-01 (slice P7): consolidation and multisig are built and call it, and their signed transactions equal Go's in the scripts `84` to `88`; ticket purchase is Phase 9's.*

## QK-0267 — Two disagreeing eligibility implementations

Spec: [10](specs/10-tx-construction.md). Source: wallet/udb/txmined.go:3196-3332; wallet/createtx.go:1750-1822,1837-1906

The store input source decides by recorded stake opcode/coinbase flag, accepts P2PK, rejects zero-value credits; findEligibleOutputs* decide by script classification, reject P2PK, accept zero-value credits and stake-tagged P2SH credits that signP2PKHMsgTx then fails on.

*Reproduced (2026-11-30, ADR-0012 Rule 1; slice P5):* `purse_wallet::Wallet::find_eligible_outputs` and `find_eligible_outputs_amount` classify by script as Go's `findEligibleOutputs*` do, beside the store's input source (`purse-udb`), which keeps its own rules; `eligibility_follows_go_s_rules` in `crates/purse-wallet/tests/select.rs` holds them to Go's rules over generated UTXO sets with P2PK, zero-value and stake-tagged P2SH outputs among them. The signing half (`signP2PKHMsgTx` on a stake-tagged P2SH input) comes with signing. *Run through the oracle (2026-11-30, slice P5, second stage):* in scripts `65` to `68` of `crates/purse-udb/tests/data/opscripts`, the store's source (`wallet.select_inputs`) takes the P2PK output, a foreign P2PKH output credited to account 0 and an output to an unrecorded address, and finds nothing for the imported account (op 120), while `wallet.reserve_outputs_for_amount` takes the zero-value output (op 83) and the vote's stake-tagged P2SH output for the imported account (op 121); Go's records and dcr-purse's are equal.

## QK-0268 — findEligibleOutputsAmount discards its random-phase picks

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:1908-1957

If the random budget (numUnspent/2 tries, draws with replacement) does not satisfy the target, all picks are thrown away and selection restarts from a shuffled full scan.

*Reproduced (2026-11-30, ADR-0012 Rule 1; slice P5):* `purse_wallet::Wallet::find_eligible_outputs_amount` drops the random phase's picks and shuffles every unspent output, drawing the same bytes as Go from the same stream; the hand-written streams of `the_try_and_shuffle_order_is_go_s` in `crates/purse-wallet/tests/select.rs` show a pick dropped and taken again in shuffled order, and a repeated draw spending a try. *Run through the oracle (2026-11-30, slice P5, second stage):* the reservations of scripts `65` to `68` whose random phase falls short and whose scan then reaches the target (op 99, an amount equal to the account's eligible total, and ops 107, 113 and 124) and the generated selection scripts (`generate_wallet_select`) are equal to Go's, the bytes drawn included.

## QK-0269 — StakePoolTicketFee float and global-cache behaviour

Spec: [10](specs/10-tx-construction.md). Source: wallet/txrules/poolfees.go:25-26,43-44,54-71; wallet/txrules/doc.go:27

floor(poolFee*100.0) in float64 loses a unit for values such as 0.29 or 1.15; a single process-wide subsidy cache is bound to the first call's params; the parameter named relayFee is the ticket's absolute fee; doc.go's description of the subsidy adjustment does not match the code.

Confirmed by the oracle (`tools/oracle/cmd/txrules`, 2026-11-19): `poolfee.int` gives 28 for 0.29, and a process that first serves mainnet answers testnet3 with mainnet's vote subsidy and testnet3's own reduction count, ceil(1024 / 2048) = 1, where mainnet's is ceil(8192 / 6144) = 2 (`go_subsidy_cache_is_bound_to_the_first_network` in `crates/purse-txrules/tests/oracle.rs`). Disposition, per part: the float64 multiply and floor are reproduced (ADR-0012 Rule 1), pinned by the differential and the frozen vectors. The process-wide cache is not reproduced: `purse-txrules` computes the subsidy from the parameters each call is given (`StakePoolFees` keeps a cache bound to one `Params`), a divergence under ADR-0012 Rule 5 recorded in PARITY.md. Call-site trace at the pin (`grep -rn StakePoolTicketFee --include=*.go`, tests excluded): `wallet/wallet.go:1649` and `wallet/createtx.go:1297`, both passing `w.chainParams`, which is fixed for the life of a dcrwallet process (one network per process, `internal/loader`), so the first call's parameters are every call's and no output depends on the difference. The relayFee naming is the callers' concern (spec 10 §4.4) and changes nothing here; the doc.go mismatch is a comment.

## QK-0270 — Gap limit 0 is unguarded in this scope

Spec: [10](specs/10-tx-construction.md). Source: wallet/addresses.go:572-604

With gapLimit 0, error policy always fails, wrap always returns lastUsed+1, and ignore divides by zero and panics. No validation was found in config.go (unverified elsewhere).

Disposition, in part (2026-11-29, ADR-0012 Rule 2; spec 10 §12 question 6): with a gap limit of 0 the error policy's failure and the wrap policy's `lastUsed + 1` are reproduced (Rule 1: they show in `getnewaddress` replies and in change addresses), to be pinned by the oracle with the address buffers (Phase 4); the ignore policy's `alb.cursor%w.gapLimit` (wallet/addresses.go:584), a division by zero on a value the configuration supplies, returns an error of kind `Policy`, the kind the error policy returns at the same point (:574-576), with dcr-purse's own text, a PARITY.md row and a test (Phase 4). Discovery's `hd.HardenedKeyStart / gapLimit` (wallet/discovery.go:123) gets the same treatment in Phase 5 (spec 09). Whether the daemon rejects `--gaplimit=0` at startup is pending owner, deferred to Phase 8 (spec 21); until then Rule 4 keeps a value Go accepts representable.

*Built, 2026-11-30, the ignore-policy part: kind `Policy`, `the ignore gap policy cannot be used with a gap limit of 0`; PARITY.md `purse-wallet` item (7), test `gap_limit_zero`, which also pins the error and wrap policies' results at a gap limit of 0 as read from the source. The oracle has not yet run them.*

*2026-11-30, later: run against Go. Hand-written scripts `70` to `73` and the generated address scripts reach the ignore policy at a gap limit of 0, where Go's record is a panic (`runtime error: integer divide by zero`) and dcr-purse's the `Policy` error, which the differential's `check_record` accepts for a Go panic; the error and wrap policies' results at a gap limit of 0 are equal to Go's in the same scripts.*

## QK-0271 — watchHDAddrs ordering and state

Spec: [10](specs/10-tx-construction.md). Source: wallet/wallet.go:931-932,957-1062

Marks branches as watched before loading on first watch, re-sends the boundary address on later calls, iterates accounts in Go map order and issues LoadTxFilter calls concurrently, so filter-load order is nondeterministic; bound uses the stale DB last-returned value.

## QK-0272 — individualSplit with DontSignTx drops change-address row updates

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:1137-1149; wallet/wallet.go:1673-1684

authorTx collects deferred address-row updates but they are only written by recordAuthoredTx, which is skipped when DontSignTx is set; the in-memory cursor still advances. PurchaseTickets writes the fee-split change updates twice.

*Built, 2026-12-01, the individualSplit half (OQ9 (a), slice P9): reproduced in `purse-wallet`'s `individual_split` (`crates/purse-wallet/src/split.rs`). With `dont_sign_tx` the deferred change row is dropped, so neither the change address's row nor (OQ4 (b)) its branch's last returned child is written, the in-memory cursor stays past the change address, the inputs leave the lock set as authoring ends, and the unsigned transaction is returned unrecorded and unpublished; the split address's row, written by its own `NewInternalAddress` issue, stays. Pinned by the unit test `dont_sign_tx_drops_the_change_row` and by `tests/split.rs`. The PurchaseTickets half belongs to Phase 9.*

*Confirmed against Go, 2026-12-02 (slice P9, `wallet.individual_split` of ADR-0002's addendum "The wallet's individual split transactions"): the hand-written scripts `89` to `93` author unsigned splits and probe the change child's row, every record, checkpoint and final export equal on both sides. The entry above says what is not written; what follows from it is this. `processTransactionRecord` credits an output only when the address manager holds a row for its address (`wallet/chainntfns.go:580-588`), so when the caller signs the unsigned split and the wallet publishes and records it, the change is credited only if something else has written the change child's row. A row is written with every child before it (`wallet/udb/addressmanager.go:2028-2053`), so the row exists exactly when an address at or past the change child of its branch has been recorded. That is so in these cases. A used mark on the branch writes the rows through the last used child plus the gap limit (`markUsedAddress`, `wallet/addresses.go:738-740`), and the wrap gap policy keeps the change child within them while the gap limit is the one they were written at. The change account is the source account and the split has at least one output of a value other than 0 atoms, a negative one included: that output comes first and its used mark writes the rows before the change output, the last, is read. An address at or past the child was issued and recorded, whether or not it is used: before the split, the wrap policy having come back to the child or, at a gap limit of 1 with the change going to the source account, the split address being that child itself; or between the split and the publish. By the source, not run, `NextAccount` (`wallet/wallet.go:2191-2197`) and address discovery (`wallet/discovery.go:874-884`) write the rows of the gap limit too, as QK-0793's entry has it. The row does not exist on an internal branch with no used address and no row at or past the change child, which a split to the source account does not change when its count is 0 or below or its outputs hold 0 atoms, since `processTransactionRecord` skips those before the used mark (`wallet/chainntfns.go:568`; `an_unsigned_split_s_change_to_its_source_needs_a_used_split_address`, five accounts in one script, both sides alike: counts of 0 and -2 and two outputs of 0 atoms lose the change, outputs of 1,000,000 and of -1,000 atoms do not); nor on a branch with a used address when the child is past the rows its mark wrote at a lower gap limit. `an_unsigned_split_s_change_is_credited_when_its_child_has_a_row` runs seven scripts, both sides alike: on a branch with no used address the change is credited with a later address recorded before the publish, wrapped to a recorded address, and at a gap limit of 1 with a count of 0; it is lost with nothing recorded, with an earlier address alone, wrapped to the child of an earlier unsigned split's change, and past the used mark's rows after the gap limit went from 2 to 6. Without the row the wallet publishes its own transaction and holds none of its change (in `an_unsigned_split_s_change_to_an_unused_branch_is_not_credited`, 79,997,110 atoms, on both sides alike), until something writes the row and the transaction is processed again (the same test: a later address of the branch recorded, then `AddTransaction` of the same transaction, credits it). What a rescan or address discovery does about it was not run. By the source (not run), the case is reachable through the gRPC `PurchaseTickets` method with `dont_sign_tx` and without mixing, which passes the request's `change_account` as it is (`internal/rpc/rpcserver/server.go:1841`, `:1881`; an omitted field is account 0, whatever the source account); the JSON-RPC `purchaseticket` without mixing uses the source account (`internal/rpc/jsonrpc/methods.go:3409`). `NewUnsignedTransaction`, the other way to author an unsigned transaction, writes its change row in a transaction of its own (`wallet/createtx.go:154-159`). Go's behaviour alone is shown by `TestWalletUnsignedSplitChange` (`tools/oracle/cmd/oprunner/ops_wallet_split_test.go`). Disposition: reproduced, as built, for now; proposed, pending owner, not asked yet (ADR-0012 Rule 11): an output of the wallet's own not recognised is an outcome Rule 7 names, so dcr-purse would write the change row in a write transaction of its own when an unsigned split is authored, as `NewUnsignedTransaction` does, with a PARITY.md row. No caller of `individual_split` exists before Phase 9's ticket purchase. The question is in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve".*

*Decided, project owner, 2026-12-02: the proposal, a Rule 7 fix. When an unsigned split is authored, dcr-purse writes the change row in a write transaction of its own, with a PARITY.md row. Not built yet: until it is, the code reproduces Go as described above.*

*Built, 2026-12-04: `Wallet::individual_split_with` (`crates/purse-wallet/src/split.rs`) now writes the deferred change address row (and raises the branch's last returned child, OQ4 (b)) in a write transaction of its own after releasing the authored inputs from the lock set whenever `dont_sign_tx` is set and authoring produced change; no row is written when there is no change output or when authoring fails (for example at the high-fee guard). Recorded in [PARITY.md](PARITY.md) (`purse-wallet`, individual splits, divergence (4)), pinned in `src/split.rs` and `tests/split.rs`, and shown beside Go's missing row and uncredited change in `crates/purse-udb/tests/oracle.rs` (`an_unsigned_split_writes_its_change_row_where_go_drops_it`, `an_unsigned_split_to_its_source_credits_change_without_a_used_split_address`, `an_unsigned_split_credits_its_change_regardless_of_prior_rows`, and `a_refused_split_keeps_its_address_returned_where_go_forgets_it`).*

## QK-0273 — Dead code

Spec: [10](specs/10-tx-construction.md). Source: wallet/createtx.go:120-126,242-247,1785,2056-2059; wallet/addresses.go:256-382,634-636

Revocation branch of signVoteOrRevocation (no caller passes isVote=false), xpubAddress's unexported stakeAddress methods, the 'no method to update DB with addresses' branch, the InsufficientBalance swallow in the select-all wrapper, CreatedTx.Fee/ChangeAddr, and the treasury-add case in the eligibility switch.

## QK-0274 — PrepareRedeemMultiSigOutTxOutput under-estimates and forces version 0

Spec: [10](specs/10-tx-construction.md). Source: wallet/multisig.go:38,46-50,81-90

Assumes a 110-byte sigScript per input regardless of M and N and creates the output with script version 0 regardless of the destination; FetchP2SHMultiSigOutput ignores one address-construction error and returns another unwrapped.

## QK-0275 — Revocation creation removed

Spec: [11](specs/11-staking-vsp.md). Source: wallet/chainntfns.go:927-933; wallet/createtx.go:2053-2059

RevokeOwnedTickets always returns nil (DCP0009 auto-revocations); the revocation branch of signVoteOrRevocation is dead code. The port needs no revocation builder, but the API entry point must remain a no-op.

## QK-0276 — payfee is sent twice; confirmation progresses via ErrFeeAlreadyReceived

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vsp.go:235-267; wallet/feepayment.go:434-475

Process submits payfee synchronously, and the reconcile timer armed at job creation submits the same fee tx again. Only the ErrFeeAlreadyReceived branch marks the fee tx published and moves to confirmPayment. The sequence of HTTP calls seen by the VSP is the compatibility surface.

## QK-0277 — No automatic resume of fee payments after restart

Spec: [11](specs/11-staking-vsp.md). Source: dcrwallet.go:422-432; wallet/vsp.go:118-211

Jobs and timers are in memory only. They are recreated only by --vsp.sync at startup, gRPC ProcessManagedTickets / ProcessUnmanagedTickets / SyncVSPFailedTickets, or JSON-RPC processunmanagedticket.

## QK-0278 — VSP failures during purchase are swallowed

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1649-1659

After a ticket is published, errors from NewVSPTicket and VSPClient.Process are dropped (not returned, not logged at the call site); the purchase reports success and the ticket is left with an errored/absent vsp record.

## QK-0279 — Leaked UTXO locks on partial VSP purchase

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1304-1314,1633

unlockCredits is set false after the first VSP ticket is published; if a later ticket fails to publish or ctx is cancelled during trickle, fee credits reserved for remaining tickets stay in the in-memory locked set until restart or explicit unlock.

Disposition (project owner, 2026-11-18; ADR-0012 Rule 7): fixed, not reproduced. When a later ticket of a VSP purchase fails to publish or the purchase is cancelled, dcr-purse releases the fee credits reserved for the tickets that were not published, instead of leaving them locked until a restart. No external observer depends on the leak. To be implemented and tested with the purchase flow (Phase 9) and listed under PARITY.md's deliberate divergences then.

Since 2026-11-19 (project owner; ADR-0012 Rule 7, addendum of that date) this is an instance of Rule 7's default for funds left unavailable until a restart or a manual unlock, not an exception; the disposition above stands. Under that default the Phase 9 change carries, besides the test pinning dcr-purse's release, a test showing Go's behaviour (the credits still locked after the failed or cancelled purchase).

*2026-12-08 (Phase 9, OQ2 (a)): implemented in `crates/purse-wallet/src/tickets.rs` (unused reserved fee credits are unlocked on early publish failure or cancellation) and pinned by `vsp_utxo_split_retry_and_q6_unlock_on_publish_failure` in `crates/purse-wallet/tests/p9_vsp_state_machine.rs`.*

## QK-0280 — Treasury key policy keys sent as raw bytes in payfee

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vspticket.go:213-234; internal/rpc/rpcserver/server.go:4206

VSPTicket.TreasuryKeyPolicy uses the 33 raw key bytes (as a Go string) as the JSON map key instead of hex; Go's encoder emits U+FFFD for invalid UTF-8. All RPC-driven paths hex-encode. Tickets with a per-ticket treasury key policy send a malformed payfee.

## QK-0281 — VSP client registry keyed by raw URL, first caller wins

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vspclientloader.go:12-40; wallet/vsp.go:67-81

Wallet.VSP returns an existing client for the same URL string without comparing pubkey or policy, so the first caller's FeeAcct/ChangeAcct/MaxFee apply to all later users. The DB stores url.Parse(...).String(); LookupVSP(storedHost) fails if normalization changed the string.

## QK-0282 — Jobs can idle forever

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:412-420,442-455,470-473,604-610

reconcilePayment returns without rescheduling when makeFeeTx fails (e.g. wallet locked, fee too high, insufficient funds) or a status write fails; confirmPayment schedules nothing on an unknown feetxstatus. The idle job stays in the jobs map, and ProcessUnprocessedTickets/ProcessManagedTickets skip tickets that already have a job.

*2026-12-08 (Phase 9, OQ2 (a), decided by project owner 2026-12-07): fixed in `crates/purse-wallet/src/vsp.rs`. `reconcile_payment` reschedules with jittered backoff on transient `make_fee_tx` / DB errors and removes a job only on terminal outcomes (`ErrTicketCannotVote`, expired, spent, confirmed, or pruned); `confirm_payment` treats unknown `feetxstatus` as transient and reschedules. Pinned by `vsp_fee_expired_q12_invalid_fee_and_process_recovery` and `vsp_managed_restart_recovery_set_vote_choice_and_ticket_cannot_vote` in `crates/purse-wallet/tests/p9_vsp_state_machine.rs`.*

## QK-0283 — fee = -1 sentinel and stale fee data after ErrFeeExpired

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:160-168,323-335,535-546

A job rebuilt from an existing fee tx sets fee=-1; makeFeeTx only re-requests a fee address when fee==0. After ErrFeeExpired the fee tx is cleared but fee/feeAddr are kept, so the old address/amount is reused without a new feeaddress call; with fee=-1 and nil feeAddr CreateVspPayment would call a method on a nil interface (crash on the timer goroutine). Unverified by execution.

## QK-0284 — Mixing with ticket buyer Limit 0 buys nothing

Spec: [11](specs/11-staking-vsp.md). Source: ticketbuyer/tb.go:167-171,198-200,282-286

When mixing, multiple = cfg.Limit and the purchase loop runs 'multiple' times, so Limit 0 starts no purchases; the later 'limit == 0 && mixing -> buy = 1' branch is unreachable. CLI default is 1 but gRPC RunTicketBuyer passes the request limit through.

## QK-0285 — Split transaction recorded and published twice

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1137-1146,1459-1482

individualSplit records and publishes the split (and the mixing client publishes the mixed one); purchaseTickets then runs processTransactionRecord and PublishTransactions on it again, producing duplicate notifications and a duplicate broadcast.

## QK-0286 — Inconsistent StakePoolTicketFee argument and wrong size constant in the UTXO-split retry

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1297; wallet/wallet.go:1649,1665

The reservation path passes the absolute ticket fee; the errVSPFeeRequiresUTXOSplit path passes the relay fee rate, and estimates the split tx size by passing RedeemP2PKHInputSize (165) where a sigScript size (108) is expected, overestimating by 57 bytes.

## QK-0287 — Vote log lines can name the wrong ticket; winner and tspend order are random

Spec: [11](specs/11-staking-vsp.md). Source: wallet/chainntfns.go:804-824,862-888; rpc/client/dcrd/notifications.go:31-41

Nil votes are swap-removed without permuting ticketHashes/usedVoteBits, so the info log pairs vote hashes with the wrong ticket. Winners arrive in Go map order; treasury votes are appended in tspend-cache map order with no cap of 7.

## QK-0288 — Voting error handling is best-effort

Spec: [11](specs/11-staking-vsp.md). Source: wallet/chainntfns.go:858-916

A failed DB View is logged and voting continues; PublishTransactions is called even with zero votes; publish failures are ignored and votes are still recorded; lockedOutpointMu is intentionally not held.

## QK-0289 — Permissive VSP error decoding and Ed25519 panic

Spec: [11](specs/11-staking-vsp.md). Source: vspd/client/v4@v4.0.2/client.go:227-235,267; wallet/vsp.go:71-79

Any non-200 JSON body with only code/message keys (including {} or null) decodes as ErrorResponse code 0. ed25519.Verify panics if the configured pubkey is not 32 bytes; length is never validated at configuration.

## QK-0290 — No HTTP timeouts; trace logging leaks the voting key

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vsp.go:76-84; vspd/client/v4@v4.0.2/client.go:189-211

http.Client.Timeout and all Transport timeouts are zero and background jobs use context.Background(), so requests can hang indefinitely. At trace level full request dumps (including the voting WIF in payfee) are logged.

## QK-0291 — SetVoteChoice hides VSP status failures

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vsp.go:297-304; internal/rpc/jsonrpc/methods.go:3925-3928,4059-4062

A failed ticketstatus query (other than wallet locked) is logged and nil is returned, so setvotechoice/settreasurypolicy/settspendpolicy report success with the VSP not updated. Policy strings '', 'invalid', 'abstain' are forwarded verbatim; an empty votechoices map is sent from the treasury/tspend RPCs.

## QK-0292 — Voting address taken from the internal branch, external index bumped

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1518-1525; wallet/addresses.go:654-669

The ticket voting address is the next branch-1 address of the voting account; signingAddressAtIdx then persists the same child index as returned on branch 0 of that account and discards the derived address.

## QK-0293 — ForUnspentUnexpiredTickets never sees unmined tickets

Spec: [11](specs/11-staking-vsp.md). Source: wallet/wallet.go:5705-5747,2888-2908

It ranges mined heights only and filters on status live/immature/unspent; without an RPC client 'live' never occurs and unmined tickets have status unmined. UnprocessedTickets/ProcessedTickets and VSP vote-choice propagation therefore skip unmined tickets.

## QK-0294 — Confirmed status can zero the stored fee hash

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:160-168,588-591

confirmPayment writes UpdateFeeConfirmed with the job's feeHash; when the job never learned one (fee tx not found in the wallet) the stored hash is overwritten with zeros. Creating a job via the started/errored path with an existing fee tx regresses the DB status to started.

## QK-0295 — Prune hook touches VSP state for every pruned tx without locking

Spec: [11](specs/11-staking-vsp.md). Source: wallet/chainntfns.go:261-274

ChainSwitch iterates w.vspClients without vspClientsMu and calls RemoveTicket and DeleteVSPTicket for every pruned unmined transaction, not only tickets.

## QK-0296 — DontSignTx corner cases

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:999,1599-1601; wallet/wallet.go:1600-1602

mixedSplit ignores DontSignTx (it mixes, signs and publishes the split) while tickets come back unsigned; with a VSP client, errVSPFeeRequiresUTXOSplit escapes to the caller verbatim.

## QK-0297 — Doc/code disagreement on trickle delay

Spec: [11](specs/11-staking-vsp.md). Source: wallet/createtx.go:1160-1161,1487-1500

Comment says 20-60 seconds per ticket; code samples each ticket's time independently from the same instant, so all tickets are published within 60 seconds total.

## QK-0298 — Ticket buyer reads VSP client unsynchronised; window-edge skip also skips change mixing

Spec: [11](specs/11-staking-vsp.md). Source: ticketbuyer/tb.go:122-140,173-211,302

buy() reads tb.cfg.VSP from the live config instead of the snapshot and without the mutex. At height == W-2 the loop 'continue's before starting the mixChange goroutine. Purchase attempts from consecutive blocks overlap.

## QK-0299 — Ticket listings for VSP processing are all-or-nothing

Spec: [11](specs/11-staking-vsp.md). Source: wallet/wallet.go:5782-5788,5819-5825; dcrwallet.go:424-431

UnprocessedTickets and ProcessedTickets return the first NewVSPTicket error and discard every ticket built so far; --vsp.sync logs the failure and then calls ProcessManagedTickets with a nil slice.

## QK-0300 — Nil VSP policy is dereferenced

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:271,335; wallet/vsp.go:58-94

NewVSPClient accepts a nil Policy; receiveFeeAddress and makeFeeTx read fp.policy.MaxFee/FeeAcct/ChangeAcct unconditionally and panic.

## QK-0301 — A signed 200 response with body null panics the client

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vsp.go:113; vspd/client/v4@v4.0.2/client.go:59,93,115,149

json.Unmarshal leaves the response pointer nil; FeePercentage reads resp.FeePercentage and the POST methods read resp.Request.

## QK-0302 — Unvalidated tspends from dcrd can crash treasury policy resolution

Spec: [11](specs/11-staking-vsp.md). Source: wallet/wallet.go:611-615; chain/sync.go:697-704,925-931

The RPC syncer caches whatever dcrd reports as a tspend; TSpendPolicy slices SignatureScript[66:99] without a length check.

## QK-0303 — VSP fee transactions can underpay the relay fee

Spec: [11](specs/11-staking-vsp.md). Source: wallet/wallet.go:4693-4731; wallet/txrules/rules.go:43-56

CreateVspPayment requires only input >= fee; when input < fee + mining fee the negative change counts as dust and the transaction is built with a sub-relay or zero mining fee.

## QK-0304 — ProcessManagedTickets cannot recover after a seed restore as documented

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vsp.go:144-147; wallet/wallet.go:5795-5814; dcrwallet.go:424-431

Its comment says it recovers VSP tracking after seed restores, but both in-tree callers pass ProcessedTickets(), which only lists tickets with an existing local vsp record.

## QK-0305 — confirmPayment doc/code disagreement

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:556-611

The comment says a fee tx removed from the wallet schedules another reconcile; the code only inspects the VSP's feetxstatus.

## QK-0306 — task doc/code disagreement

Spec: [11](specs/11-staking-vsp.md). Source: wallet/feepayment.go:213-226

The comment says a failing method puts the payment in an errored state; only the unexported fp.err is set (never read) and the error is logged.

## QK-0307 — GetAllTSpends doc/code disagreement

Spec: [11](specs/11-staking-vsp.md). Source: wallet/wallet.go:272-289

The comment says the tspend list does not get culled; the function deletes entries whose expiry is below the tip height.

## QK-0308 — Votes are not structurally self-checked

Spec: [11](specs/11-staking-vsp.md). Source: wallet/chainntfns.go:793-913; dcrd/blockchain/stake/v5@v5.0.3/staketx.go:269-296,872-950

No CheckSSGen or script execution is run on a constructed vote; a vote rejected by the backend (for example with more than 7 treasury votes) is still recorded in the wallet.

## QK-0309 — Policy maps can exceed the VSP's 3-entry limit

Spec: [11](specs/11-staking-vsp.md). Source: vspd/types/v3@v3.0.0/types.go:54-55,67-68; wallet/feepayment.go:520-528

tspendpolicy and treasurypolicy are tagged binding max=3 in the vspd types, but payfee and setvotechoices send every per-ticket policy and gRPC SetVspdVoteChoices sends every cached tspend.

## QK-0310 — AccessConfig is dead API and Limit is signed

Spec: [11](specs/11-staking-vsp.md). Source: ticketbuyer/tb.go:167-171,282-286,318-322

No caller of TB.AccessConfig exists; a negative Limit means no limit without mixing and zero purchase goroutines with mixing.

## QK-0311 — Policy bucket decoders panic on short keys and VSP record decoders on short values

Spec: [11](specs/11-staking-vsp.md). Source: wallet/udb/treasury.go:131-134,247-251; wallet/udb/vsp.go:149-161,212-220,262-272

VSPTSpendPolicies/VSPTreasuryKeyPolicies slice k[32:] unchecked; deserializeVSPTicket/Host/PubKey index without length checks; GetVSPTicket returns a pubkey sub-slice of the database value.

## QK-0312 — Wallet.VSP documented as package-global

Spec: [11](specs/11-staking-vsp.md). Source: wallet/vspclientloader.go:10-26

The comment calls the client registry package-global; the map is a field of each Wallet.

## QK-0313 — Size-limit kept list is truncated after the last excluded PR

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1674-1685

When the first agreed session exceeds limits, the loop that rebuilds the kept PR list breaks as soon as the last excluded PR is met, dropping all later PRs even though the size walk accepted them. The kept list determines the next session ID, so the Rust client must reproduce this exactly.

## QK-0314 — Run PRNG object is shared across non-fresh re-formed sessions

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:260-277,1759; mixclient/blame.go:237-296

cloneLocalPeer(false) copies the PRNG pointer, so a second Encapsulate (after a timeout re-formation or a later epoch) reads further down the stream, while blame recomputes ciphertexts from the position right after key generation and would blame such peers for 'different ciphertexts'. Derived from code, untested upstream. Restarting the stream per encapsulation pass makes Rust ciphertexts verifiable by Go peers; decision needed.

## QK-0315 — Busy loop while waiting for roots without a solver

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2209-2257

A non-solving client (or one whose solver died) that never receives a valid FP spins in roots() with no sleep once the SR deadline has passed, until the session leaves the mixpool or an RS appears; it also blocks shutdown. A port should wait and give up at the session deadline.

## QK-0316 — Post-DC secrets window is always waited out

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2052-2066; mixpool/mixpool.go:926-1058

The receive for one RS returns early only if an RS arrives, so every successful run idles until begin+5T before CMs are sent; a mainnet mix completes no sooner than about 150 s after the epoch boundary.

## QK-0317 — Revealed secrets can be re-queued for the next epoch

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1172-1187,1275

The exit handler regenerates keys only if the last loop iteration revealed secrets and clones from the pairing's original peer objects; after reveal -> re-form -> non-reveal failure, the request returns to pending with its published seed, SR messages and HASH160s while its CoinJoin holds later scripts. Derived from code; recommend diverging (sticky 'revealed' flag).

## QK-0318 — Dicemix can hang without a result

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1173-1177,1195-1199

On session exit, local peers whose PR is no longer in the mixpool are skipped silently (no result sent, not re-queued); the caller returns only when its own context ends. Recommend delivering the expired-PR error.

## QK-0319 — SR messages cannot be encoded when mtot > 512

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/wire@v1.8.0/msgmixslotreserve.go:81-85,200-203; dcrd/mixing@v0.7.5/limits.go:32-34

The SR encoder/decoder cap the inner matrix dimension at wire.MaxMixPeers (512) although it is mtot, which mixing limits allow up to 1024; such a session passes size limiting, then every SR fails to broadcast and all peers are blamed for an SR timeout. Derived from code, not executed.

## QK-0320 — Wire Run is always 0; run arguments are dead

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1538,1545,1765,1852,1951,2042; keyagreement.go:130; mixpool/mixpool.go:1188-1190

Every message is built with run 0, SharedSecrets ignores its run argument, and mixpool rejects non-zero runs. Reruns are new session IDs.

## QK-0321 — Testnet parameters selected by epoch length

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:428-436

NewClient switches stage timeout, jitter and pairing version when the mixpool epoch equals 3 minutes; simnet and regnet therefore use mainnet values (30 s, pairing version 3).

## QK-0322 — PR timing overshoot

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:731-750

For a request arriving in the quiet window the random delay is measured from now rather than from epoch+T, so the PR can be published inside the next quiet window, contrary to the function comment.

## QK-0323 — removeUnresponsiveDuringEpoch returns at the first quiet pairing

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:857-875

It returns instead of continuing when a pairing group has fewer than MinPeers KEs and iterates groups in Go map order, so which groups are cleaned is non-deterministic.

## QK-0324 — Blame charges decapsulation failure to the decapsulating peer

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/blame.go:369-377

DecapsulateError.SubmittingIndex is ignored; the peer whose secrets are being recomputed is blamed ('unrecoverable secrets'). Must be reproduced for exclusion-set agreement.

## QK-0325 — Solver output trusted; one FP per local peer

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2160-2197; cspp/v2@v2.4.0/solver/solver.go:41-103

A solving client checks only the root count (which is how a non-splitting polynomial is detected, because the solver reports one value per irreducible factor of any degree), never reads other peers' FPs, and every local solver-capable peer publishes an identical FP.

## QK-0326 — Solver is process-global and started once

Spec: [12](specs/12-mixclient-protocol.md). Source: cspp/v2@v2.4.0/solverrpc/rpc.go:48-97,138-168; testsolver.go:18-35; config.go:739-758

sync.Once start; a failed start is never retried; SolverProcess changes after the first start are ignored; the PR capability flag is cleared for good when the child is found dead. A child that already exited passes the config probe (ErrSolverProcessExited is not treated as failure).

## QK-0327 — Null witness values in the published coinjoin

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/coinjoin.go:133-140; dcrd/wire@v1.8.0/msgtx.go:338-347

Inputs are created with ValueIn=-1, BlockHeight=0, BlockIndex=0xffffffff and never updated, so CM transactions and the published transaction carry these values.

## QK-0328 — Shutdown waits for running sessions; client not restartable

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:486-530,697-725

Run's tasks use a background-rooted context; cancelling Run's context only stops new sessions, and Run returns ErrStopping after in-flight sessions finish (up to one epoch). The stopping flag is never reset.

## QK-0329 — Alternate-session majority uses integer division

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2376-2386,2459-2466

PRs are kept when seen count >= totalPRs/2 (integer division); the KE sort comparator before it is not a valid ordering but has no effect since there is one KE per identity.

## QK-0330 — Documentation disagreements

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/message.go:33-36; dcrd/wire@v1.8.0/msgmixfactoredpoly.go:253-255; msgmixslotreserve.go:35; msgmixsecrets.go:232-240; dcrd/mixing@v0.7.5/keyagreement.go:76-80; dcroxide:crates/dcroxide-mixing/src/lib.rs:8-11

mixing.Message says FP PrevMsgs returns nil but it returns SeenSlotReserves; SR struct comment says mcount-by-peers but it is mcount-by-mtot; MsgMixSecrets writer documented as never failing but can fail; key agreement is secp256k1 ECDH, not X25519 (dcroxide-mixing's crate comment says 'X25519-style').

## QK-0331 — Logging defects

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1957-1959; mixclient/blame.go:260

After the DC send the wrong error variable is logged; one blame log call lacks its format argument (unreachable). Matters only if byte-exact MIXC logs are required.

## QK-0332 — resetUnmixed touches every local peer of the pairing

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1628-1633

After pairing completes, the coinjoin of every request in the pairing is reset, including requests not in the run that may concurrently be in the next epoch's session, so two sessions can mutate one CoinJoin object.

## QK-0333 — Blame list may contain duplicates and map-ordered entries

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/blame.go:326-341; mixclient/client.go:1365

Shared-SR-message blame appends an identity once per occurrence and in Go map order; the too-few-peers test subtracts the list length rather than the set size.

## QK-0334 — CoinJoin.Tx() is fully signed for only one local request

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2102-2126; mixclient/coinjoin.go:248-285; wallet/createtx.go:1089-1092,1457-1478

Signatures from all CMs are merged only into the CoinJoin of the first non-remote peer in peer order; other local requests in the same run get nil from Dicemix but their Tx() carries signature scripts only on their own inputs (same tx hash, valid MixedIndices). dcrwallet's mixed ticket-split path records and re-publishes that returned object.

## QK-0335 — RS during the CM stage excludes its sender by timeout without a reveal

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:2074-2093; mixpool/mixpool.go:972-1000

The mixpool counts an RS toward the expected distinct senders; the CM receive ignores ErrSecretsRevealed, so a peer sending an RS instead of a CM after the recvDCRS window is blamed for CM timeout and the re-formed session reuses all remaining peers' keys, SR messages and addresses (freshGen false).

## QK-0336 — Blame entered before remote KEs are recorded blames every remote peer

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:1601-1610,1696-1700; mixclient/blame.go:200-205

With peer agreement already set, a pairing-completion failure of ErrSecretsRevealed returns from run before KEs are stored on remote peer objects; if all RSs then arrive, blame's first pass blames every remote peer for 'missing messages'. Derived from code, untested upstream.

## QK-0337 — Cancelled Dicemix requests keep being cloned into sessions

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/client.go:547-571,958-963,1059-1064,1172-1201

A cancelled request's peer stays in the pending set and is cloned and counted every epoch until its PR leaves the mixpool; with no other active local request the session ends at the KE step with errNoActiveLocalPeers without sending. There is no PR withdrawal message.

## QK-0338 — SRMix uses exact (non-modular) big-integer powers

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/dcnet.go:48-57,137-147

m^(c+1) is computed with a nil modulus and reduced afterwards, giving ~130000-bit intermediates at mtot=1024; result equals the modular power. IsRoot uses modular exponentiation.

## QK-0339 — Empty SeenSecrets when the first RS receive in blame fails

Spec: [12](specs/12-mixclient-protocol.md). Source: dcrd/mixing@v0.7.5/mixclient/blame.go:80-103,154-172

blame discards the error of its first RS receive; if nothing is returned, non-triggering local peers publish RSs with empty SeenSecrets, which other peers' fallback rule classifies as a false failure accusation when their verification finds no culprit.

## QK-0340 — Wallets created through the loader cannot mix outputs until restart

Spec: [13](specs/13-wallet-mixing-integration.md). Source: internal/loader/loader.go:259-274; wallet/mixing.go:240-246, 388-395, 467

Loader.CreateNewWallet builds wallet.Config without MixSplitLimit, so the ten split semaphores are unbuffered. Every MixOutput returns 'throttled mix request for split denomination', and MixAccount selects every eligible output (maxResults 0 means unlimited) and mixes none. Mixed ticket splits are unaffected. A wallet created over gRPC and used in the same process is in this state.

## QK-0341 — --mixsplitlimit is not validated

Spec: [13](specs/13-wallet-mixing-integration.md). Source: config.go:179; wallet/mixing.go:240-246; wallet/wallet.go:5418

A value of 0 means nothing ever mixes through MixOutput. A negative value panics in make(chan struct{}, n) when the wallet is opened.

## QK-0342 — A notfound reply for a mix message disconnects the peer

Spec: [13](specs/13-wallet-mixing-integration.md). Source: p2p/peering.go:1194-1217, 1645-1707; spv/sync.go:1199-1210

receivedNotFound consults only pending transaction requests. A notfound for a mix hash requested via MixMessages is treated as unrequested and the peer is disconnected with 'received notfound for unrequested hash'. The NotExist branch in handleMixInvs and the ErrNotFound return of MixMessages are dead code. The ErrNotFound text is 'transaction not found'.

## QK-0343 — Mixed split transaction is recorded and published twice and may be returned partially signed

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/createtx.go:1089-1092, 1460-1482; dcrd/mixing@v0.7.5/mixclient/client.go:2100-2137; rpc/client/dcrd/calls.go:207-213; wallet/udb/txunmined.go:31-34

The mix client records and publishes the coinjoin; purchaseTickets then records and publishes cj.Tx() again. When several local requests share a session (mixed ticket buyer with limit > 1), only the first local peer's CoinJoin gets the other participants' signatures. The other requests return a transaction signed only on their own inputs, which is re-published and exposed as SplitTx to gRPC/JSON-RPC clients. It is harmless on the network because the hash is identical and dcrd's duplicate reply (-40) is treated as success. dcrd's reply when the coinjoin is already mined is UNVERIFIED.

## QK-0344 — DontSignTx does not stop a mixed split

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/createtx.go:999-1000

mixedSplit ignores req.DontSignTx. The coinjoin is still signed, recorded and published by the mix client before unsigned tickets are returned.

## QK-0345 — Mixed ticket buyer with limit 0 buys nothing

Spec: [13](specs/13-wallet-mixing-integration.md). Source: ticketbuyer/tb.go:167-171, 198, 282-283

Under mixing, the number of purchase goroutines per block is cfg.Limit. So --ticketbuyer.limit=0 (documented as 'no limit') and gRPC RunTicketBuyer with limit=0 start no purchases. The 'limit == 0 && mixing' branch in buy is unreachable from Run.

## QK-0346 — --mixchange alone neither requires --mixing nor obtains the passphrase

Spec: [13](specs/13-wallet-mixing-integration.md). Source: ticketbuyer/tb.go:332-334; dcrwallet.go:241-250, 289-365, 468-498

With --mixchange and no --mixing, the loop starts and demands that --mixedaccount and --changeaccount resolve, but mixChange is a no-op. With --mixchange and a locked wallet (no --pass, --promptpass or ticket buyer), every block logs 'Account mixing failed' with a Locked error.

## QK-0347 — gRPC RunAccountMixer validates nothing

Spec: [13](specs/13-wallet-mixing-integration.md). Source: internal/rpc/rpcserver/server.go:2531-2566

Unknown accounts, a branch other than 0/1, or a wallet opened without mixing only produce a per-block error log. The stream stays open and silent until the client cancels it.

## QK-0348 — --spvdisablerelaytx breaks SPV mixing without any config check

Spec: [13](specs/13-wallet-mixing-integration.md). Source: p2p/peering.go:2214-2236; config.go:146; dcrwallet.go:538

With relay disabled, the local peer disconnects any peer whose inv contains a mix (or transaction) vector, and the version message asks peers not to relay. The combination with --mixing is not rejected at start-up.

## QK-0349 — Unused mixing surface and no initial mixpool sync

Spec: [13](specs/13-wallet-mixing-integration.md). Source: p2p/peering.go:2101-2121; rpc/client/dcrd/calls.go:309-318; wallet/mixing.go:563-570

RemotePeer.PublishMixMessages (trickled inv), RPC.MixPairRequests (getmixpairrequests) and the deprecated Wallet.AcceptMixMessage have no in-tree callers. The wallet never fetches messages that existed before it connected, apart from pair requests fetched for orphan key exchanges.

## QK-0350 — MixOutput trusts its caller; JSON-RPC mixoutput always uses tree 0

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/mixing.go:286-311; internal/rpc/jsonrpc/methods.go:5679-5696

MixOutput does not check that the output is unspent, mature, confirmed or owned by the wallet. The outpoint parsed by JSON-RPC mixoutput always has tree 0, so a stake-tree output named over RPC yields a pair request UTXO and coinjoin input with the wrong tree. The exact dcrd rejection is UNVERIFIED.

## QK-0351 — Stake-change outputs are selected for mixing but get opcode 0

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/createtx.go:1883-1886; dcrd/mixing@v0.7.5/mixclient/coinjoin.go:99-103; dcrd/mixing@v0.7.5/mixpool/mixpool.go:1485-1502

findEligibleOutputsAmount admits matured OP_SSTXCHANGE P2PKH outputs, and addCoinJoinInput accepts them. CoinJoin.AddInput sets opcode 0 for them, and a UTXO-fetching mixpool then uses the plain P2PKH extractor and fails the ownership proof. Derived from the pinned source; UNVERIFIED against a running dcrd.

## QK-0352 — Mix addresses are not durable as 'returned'

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/addresses.go:449-452, 468-502, 623-637; wallet/udb/addressmanager.go:2058-2060; wallet/wallet.go:5471-5480

nextAddress persists only address records, not the last-returned index. After a restart the cursor is rebuilt from account properties, so addresses generated for mixes that never reached the chain are handed out again. Within a process the cursor advances even when the mix fails.

## QK-0353 — Overlapping MixAccount calls can fail on 'already locked'

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/mixing.go:279-284, 460-476, 492-502

MixAccount selects outputs without locking them; each MixOutput locks its own outpoint later. Two overlapping calls can select the same output, and the later MixOutput fails with 'output ... already locked', which MixAccount does not suppress and returns as its error.

## QK-0354 — sendtotreasury fails under --mixing without --mixedaccount

Spec: [13](specs/13-wallet-mixing-integration.md). Source: internal/rpc/jsonrpc/methods.go:3594-3605, 3630-3642

sendAmountToTreasury resolves the mixed account name unconditionally when mixing is enabled, so an empty name makes every call fail. sendPairs guards on non-empty names.

## QK-0355 — --changeaccount 'required when mixing' is not checked at config time

Spec: [13](specs/13-wallet-mixing-integration.md). Source: config.go:177; internal/rpc/jsonrpc/methods.go:3427-3431, 5635-5641

With --mixing and no --changeaccount, the process starts normally. JSON-RPC mixaccount/mixoutput then fail per call with 'account not found', and purchaseticket fails with 'Mixing enabled, but error on changeAccount'.

## QK-0356 — PossibleCoinJoin edge behaviours

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/mixing.go:517-557

The duplicate-script rejection also applies to zero-valued outputs. mixDenom and mixCount are returned non-zero with isMix=false when the half-of-outputs test fails. The result is independent of map iteration order.

## QK-0357 — Misspelled API names and unordered gRPC result

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/wallet.go:5599-5609; rpc/api.proto:78, 1203; internal/rpc/rpcserver/server.go:3848-3866; internal/rpchelp/helpdescs_en_US.go:677-679

GetCoinjoinTxsSumbByAcct, gRPC GetCoinjoinOutputspByAcct, the lower-case proto message coinjoinTxsSumByAcct and JSON-RPC getcoinjoinsbyacct are the public names. The gRPC response order is Go map iteration order. The mixaccount help table has a 'mixaccount-account' entry for a parameter that does not exist.

## QK-0358 — Change mix is not cancelled at stake-difficulty window boundaries

Spec: [13](specs/13-wallet-mixing-integration.md). Source: ticketbuyer/tb.go:122-150, 173-211

mixChange runs with the loop context and is started on every tip without waiting for earlier runs. Purchases use a context cancelled when a new window approaches. The change mix is skipped entirely on the tip where height+2 equals the next interval start.

## QK-0359 — Stale client pointer and nil backend hazards

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/wallet.go:5545-5552; wallet/mixing.go:99-118, 157-169

Wallet.mixClient keeps the stopped client between syncer runs. mixingWallet.PublishTransaction passes the current backend to Wallet.PublishTransaction without a nil check; this is unreachable in-tree only because syncers clear the backend after wallet.Run returns. SubmitMixMessage removes the message from the pool on any failure, including when the pool reported a duplicate.

## QK-0360 — SPV Syncer.Run can return 'mixing client is stopping' at shutdown

Spec: [13](specs/13-wallet-mixing-integration.md). Source: spv/sync.go:374-375, 447-465; dcrwallet.go:543-547; dcrd/mixing@v0.7.5/mixclient/client.go:697-715

The handler group's context is not derived from the caller's context. After cancellation, the first group error may be mixclient.ErrStopping from wallet.Run instead of a context error. The process loop treats any error as a clean stop when its own context is done.

## QK-0361 — Go-runtime-dependent choices

Spec: [13](specs/13-wallet-mixing-integration.md). Source: wallet/mixing.go:342, 388-395, 483-510; spv/backend.go:499-511; spv/sync.go:1253-1256; wallet/createtx.go:1076

Several outcomes depend on the Go runtime: the random pick between a done context and a free semaphore slot; which error MixAccount returns when several outputs fail; peer iteration order in SPV PublishMixMessages; the order of missing pair request hashes requested; and uint32 truncation of amount/mixValue and of req.Count.

## QK-0362 — Address manager only works for the first Syncer.Run in a process

Spec: [14](specs/14-spv-p2p.md). Source: dcrwallet.go:534-545; dcrd/addrmgr/v3@v3.0.0/addrmanager.go:609-639

spvLoop creates one addrmgr.AddrManager and reuses it across syncer restarts. Start/Stop are guarded by never-reset counters, so on the 2nd+ run Start is a no-op (no reload, no 10-minute dump loop) and Stop only logs 'Address manager is already in the process of shutting down'. After the first restart (e.g. NoPeers) peers.json is never written again until the process restarts.

## QK-0363 — gRPC SpvSync ignores --proxy and --spvdisablerelaytx

Spec: [14](specs/14-spv-p2p.md). Source: internal/rpc/rpcserver/server.go:3014-3016 vs dcrwallet.go:536-538

The SpvSync handler builds its LocalPeer without SetDialFunc or SetDisableRelayTx, so peers and seeders are dialled directly even when a SOCKS proxy is configured; the CLI path sets both.

## QK-0364 — No ban list

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1312-1318, 2154-2162; spv/sync.go:626-643

Misbehaving peers are only disconnected; their address stays in the address manager and is retried subject to an in-memory per-address backoff that is lost when Run restarts. DynamicBanScore is used only for oversized getdata (len*100/50000) and orphan header announcements (+10).

## QK-0365 — Any unknown or undecodable message disconnects the peer

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:794-853; dcrd/wire@v1.8.0/message.go:233-236

The read loop treats every wire.ReadMessage error as fatal, including unknown commands, `reject` (not a known command in wire v1.8.0) and addrv2 below pver 12. dcrd's own peer code tolerates unknown commands.

## QK-0366 — notfound for a mix message or a block disconnects the peer

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1194-1217, 1639-1644; spv/sync.go:1199-1210

receivedNotFound consults only the transaction request table and ignores the inv type. MixMessages documents an ErrNotFound-with-nil-entries result that can never occur; the syncer's NotExist branch for mix messages is dead code. A block-typed notfound carrying a pending tx hash resolves that tx request.

## QK-0367 — LRU capacity is limit+1

Spec: [14](specs/14-spv-p2p.md). Source: lru/cache.go:47-54; lru/map.go:45-59

Eviction happens only when len > limit before insert, so InvsSent holds 5001 hashes and seenTxs/seenMixMsgs 2001. lru.Map.Add also keeps the old value for an existing key, and lru.Map has no users.

## QK-0368 — Remote verack never required; nonce never checked

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:580-616

The wallet sends verack after reading the remote version and proceeds; the remote verack is just ignored by the read loop when it arrives. No self-connection detection.

## QK-0369 — Per-message goroutine dispatch gives no handler ordering

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:802-850

Every received message is handled on its own goroutine, so two headers announcements from one peer, or a tx followed by notfound, can be processed in either order.

## QK-0370 — waitForRemote busy-loops and defeats the cfilter watchdog

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:742-773; spv/backend.go:192-205

With waitEligible=true, peers connected and none eligible, the loop re-locks and rescans without sleeping or checking the context, so the 2-minute cfilter watchdog cannot fire until the peer set changes.

## QK-0371 — forRemotes holds the peer-map mutex across network sends

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:716-729; spv/backend.go:469-474; p2p/peering.go:2126-2135

PublishTransactions/PublishMixMessages call SendMessage (up to 30 s per peer, and it does not notice a dead peer) under remotesMu, blocking getpeerinfo, walletinfo, peer registration and peer selection; iteration stops at the first failing peer so later peers (random order) get nothing and the publish reports failure.

## QK-0372 — Stall timers differ per request type

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1457-1497, 1605-1631, 1813-1862

Transactions/mix: one 30 s budget for the whole batch. Blocks: 30 s per block in request order. Pipelined cfilters: 30 s from when each request was queued. Headers/batched cfilters/init state: 30 s from the call including queue wait.

## QK-0373 — Unsolicited pong disconnects on the next ping cycle

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:945-971

A pong with no pending ping sits in the 1-slot buffer and is consumed by the next ping exchange, failing the nonce comparison ('pong contains nonmatching nonce').

## QK-0374 — Checkpoint enforced only during initial sync

Spec: [14](specs/14-spv-p2p.md). Source: spv/backend.go:340-342; spv/sync.go:1465-1486

BadCheckpoint marking (testnet3 height 962928) is applied in getHeaders but not in handleBlockAnnouncements.

## QK-0375 — Initial sync can finish after a failed final chain switch

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:1667-1711, 1786-1817

If stage 3 fails to attach the last real batch it disconnects the source peer and invalidates, but once stage 1 has emitted the done batch the pipeline still completes and the rescan runs from the older tip; missing blocks arrive later via announcements.

## QK-0376 — Announcement handling refetches every filter under a global lock

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:1411-1559

Each announcement producing a better chain requests one getcfilterv2 per node of that chain from the announcing peer (never batched) and may download matching blocks, all while holding sidechainMu, serializing announcements from all peers.

## QK-0377 — 'too few headers' rule also polices announcements

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1112-1121

A sendheaders-mode headers message with <2000 headers whose last height is below the height the peer advertised at handshake disconnects the peer; a negative advertised height wraps to a huge uint32 in the comparison.

## QK-0378 — Block locators repeat the tip and may omit genesis

Spec: [14](specs/14-spv-p2p.md). Source: wallet/wallet.go:1510-1532

wallet.BlockLocators emits the tip hash twice, then h-1..h-9, then doubling gaps; genesis is included only if the descent lands exactly on height 0.

## QK-0379 — addrmgr v3.0.0 load path: timestamps/services not restored, stale counters after corrupt file

Spec: [14](specs/14-spv-p2p.md). Source: dcrd/addrmgr/v3@v3.0.0/addrmanager.go:536-556, 723-741, 766-824

TimeStamp is written but not applied on load; services are not persisted (assumed SFNodeNetwork). A failed load deletes peers.json and reset() does not zero nNew/nTried; v3.0.0 GetAddress retries blindly on empty buckets, so stale counters can make it spin while holding the manager mutex (established by reading, not run).

## QK-0380 — Seeder client laxity

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:348-433

HTTP status is ignored; the decode struct is reused across objects (missing fields inherit previous values); the `services` field in the response is unused; the source address for AddAddresses is the first returned address; Go default HTTP headers (Go-http-client/1.1, gzip) are sent.

## QK-0381 — Persistent-peer host names resolved by the system resolver; failed handshakes leak the socket

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:260, 624-638

ConnectOutbound calls net.ResolveTCPAddr before dialling, so --spvconnect host names leak to local DNS even with --proxy (then the original string is dialled through the proxy). On handshake failure the connection is not closed explicitly.

## QK-0382 — peerStartup strands a peer on a DB error

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:1930-1934

If UnminedTransactions fails, peerStartup logs and returns nil: the peer stays connected but never receives sendheaders.

## QK-0383 — Syncer task group ignores the caller's context

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:374-375, 401-408, 447-459

The errgroup derives from context.Background(); outer cancellation propagates only because the wallet.Run wrapper task returns walletCtx.Err().

## QK-0384 — Go map/select randomness is load-bearing

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:310-318, 722, 760, 1254-1256; p2p/peering.go:1837-1862

Peer selection (waitForRemote/forRemotes), TipChanged tx order, order of missing-PR hashes in follow-up getdata, and element order in peers.json all come from Go map iteration; CFiltersV2 can report a duplicate request either as an Invalid error or as a stall disconnect depending on select order.

## QK-0385 — FetchHeadersProgress reports a height in a field named count

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:263-267; internal/rpc/rpcserver/server.go:3077-3085

The syncer passes the tip height; the gRPC handler maps it to FetchHeadersNotification.fetched_headers_count.

## QK-0386 — Dead code and stale comments

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:127,152-157,2101-2121; spv/backend.go:94,121,405,436

RemotePeer.InvsRecv is never populated; LocalPeer.receivedHeaders/receivedInitState/extaddr unused; RemotePeer.PublishMixMessages and Syncer.DisableDiscoverAccounts have no callers; lru.Map unused; pver guards for cfilterv2/sendheaders/initstate are always true with minPver 9; comments reference a wallet.Peer interface that no longer exists.

## QK-0387 — Duplicate tx hashes in one inv drop the whole inv; MempoolTxs over-reports

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1587-1593; spv/sync.go:1108-1176

Transactions() rejects a repeated hash as 'already being requested' so handleTxInvs gives up on the entire inv. MempoolTxs is called with every filter-relevant tx (including skipped manual tickets and failed inserts) and even with an empty list.

## QK-0388 — --spvconnect entries are not de-duplicated

Spec: [14](specs/14-spv-p2p.md). Source: config.go:860-865; spv/sync.go:546, 560

config uses NormalizeAddress per entry; two identical entries run two connect loops sharing one remotes-map key.

## QK-0389 — sendMessageAck cannot report a write failure

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:466-473, 2139-2150

The write pump sends on the ack channel before examining the wire.WriteMessage result, so the trickler treats a failed inv write as sent and truncates the queue; the failure only surfaces through the writer task.

## QK-0390 — Never-attempted addresses have minimum selection weight

Spec: [14](specs/14-spv-p2p.md). Source: dcrd/addrmgr/v3@v3.0.0/knownaddress.go:63-79; addrmanager.go:766-824

chance() returns 0.01 when lastattempt is zero as well as when attempted within 10 minutes; GetAddress needs many factor*=1.2 rounds on a fresh book and prefers once-failed addresses over untried ones.

## QK-0391 — New bucket holds 65 addresses

Spec: [14](specs/14-spv-p2p.md). Source: dcrd/addrmgr/v3@v3.0.0/addrmanager.go:285-289

Expiry is triggered by len > 64 before insertion, so peers.json can list 65 keys in one NewBuckets element.

## QK-0392 — Discovery cannot find non-routable peers

Spec: [14](specs/14-spv-p2p.md). Source: dcrd/addrmgr/v3@v3.0.0/addrmanager.go:224-228; spv/sync.go:678-686

AddAddresses drops loopback/RFC1918/CGNAT and similar ranges; with no seeders on simnet/regnet the candidate loop silently retries 'no addresses' every 5 s forever.

## QK-0393 — Comments say DNS seeding, code does HTTPS seeding

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:158-159, 368-371; p2p/peering.go:167-168, 345-434

SetPersistentPeers and Run comments mention DNS seeding; only HTTPS /api/addrs requests are made. NewLocalPeer's comment claims external reachability though the wallet never listens.

## QK-0394 — Stage-2 watchdog log names the wrong peer

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:1749-1753

The debug line for a cfilter watchdog trigger prints the peer that supplied the batch's headers, not the peers that failed to serve filters.

## QK-0395 — getHeaders ignores BlockInMainChain error

Spec: [14](specs/14-spv-p2p.md). Source: spv/backend.go:366-374

The error is discarded; on failure the node is treated as not in the main chain and added to the sidechain forest.

## QK-0396 — Same-peer transaction request collision

Spec: [14](specs/14-spv-p2p.md). Source: p2p/peering.go:1587-1593; spv/sync.go:1036, 1118

GetInitState's tspend fetch and handleTxInvs both call rp.Transactions; requesting the same hash concurrently fails the later caller with 'already being requested'.

## QK-0397 — discoverAccounts sampled once

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:141-144, 1870-1874

NewSyncer reads !w.Locked() at construction; later lock state changes do not affect account discovery.

## QK-0398 — Unreachable and unused code

Spec: [14](specs/14-spv-p2p.md). Source: spv/sync.go:1936-1940; spv/backend.go:73-75, 419, 524, 569-573; p2p/peering.go:314, 343, 892, 1411, 1715

peerStartup's resend error branch and log line (PublishTransactions always returns nil), unused op constant in Syncer.Rescan, never-true nil-filter test in LoadTxFilter, dead skips in Rescan and blocksFromPeer, and RemoveHandledMessages / RemotePeer.Block / CFilterV2 / NA / InvsRecv without callers.

## QK-0399 — Good decrements nNew before failing

Spec: [14](specs/14-spv-p2p.md). Source: dcrd/addrmgr/v3@v3.0.0/addrmanager.go:913-933

Good subtracts from nNew before detecting that the address was in no new bucket; the error is ignored by the wallet. Not reachable through the wallet's call sequence.

## QK-0400 — getstakedifficulty decoded with the wrong key

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/calls.go:478-489; dcrd/rpc/jsonrpc/types/v4@v4.4.0/chainsvrresults.go:339-342; wallet/createtx.go:1209-1212

dcrd.RPC.StakeDifficulty reads JSON key 'nextstakedifficulty' but dcrd returns 'current' and 'next', so the RPC backend always returns (0, nil). Only reached when DCP0001 is inactive at the tip (mainnet < 149248), so effectively dead; the NetworkBackend comment says the method 'will always error'.

## QK-0401 — Gap between header sync and notifyblocks

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:670-680,848-858

Blocks dcrd connects after getHeaders finishes but before notifyblocks is issued are not fetched until the next blockconnected arrives with an unknown parent; the wallet can report synced while behind for up to a block interval.

## QK-0402 — blockconnected error policy depends on prior success

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:779-790

Until one blockconnected has succeeded on a connection, failures are logged ('Failed to connect block: ...') and swallowed; after the first success any failure closes the connection and restarts the whole sync.

## QK-0403 — Notified blocks skip PoW/stake-difficulty validation

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:319,860-891

ValidateHeaderChainDifficulties runs only in the bulk getHeaders path; blocks from blockconnected and getMissingHeaders are attached with only the cfilter commitment proof and checkpoint check.

## QK-0404 — blockdisconnected and reorganization are ignored

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:773-807,883-891

Reorgs are inferred solely from blockconnected notifications for the new chain via the sidechain forest; the wallet switches only when EvaluateBestChain finds strictly more work.

## QK-0405 — Winner order is Go map iteration order

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/notifications.go:31-41

WinningTickets collects ticket hashes by ranging over a map[string]*hash, so the winners slice (and the order votes are published) is random per run. A port must choose a deterministic order.

## QK-0406 — Lenient positional notification decoding

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/notifications.go:16-22

unmarshalArray decodes into a []any of pointers: short arrays, null elements, null params and extra elements are accepted silently and leave targets zero-valued (e.g. relevanttxaccepted [null] yields an empty MsgTx passed to AddTransaction).

## QK-0407 — Nil dereference panics on malformed dcrd replies

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/calls.go:281,351,379-383,497-501; rpc/client/dcrd/notifications.go:38-40; chain/sync.go:241,478

getcfilterv2 without a 'data' string, a null ticket value in winningtickets, or a null result for getblockchaininfo/getmixmessage are dereferenced without checks and would crash the Go process; the port should return errors.

## QK-0408 — Streaming hex decoders ignore trailing data

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/json.go:32-44,106-120,128-147,234-281

unhex/headers/transactions feed a streaming hex decoder to Deserialize, so bytes after a complete header/tx/block are never read or validated; upper-case hex is accepted; JSON escapes inside the string are not interpreted; 'hashes' accepts hash strings shorter than 64 digits while 'hash' requires exactly 64.

## QK-0409 — Client certificate only applied when a CA is present

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:555-578; dcrwallet.go:579-584

The tls.X509KeyPair branch is nested inside 'len(CA) != 0 && !Insecure'. With dcrdauthtype=clientcert and an unreadable CA file the connection is attempted with no client cert, no Basic credentials (cleared by rpcSyncLoop) and the system trust store.

## QK-0410 — Password without username sends no auth

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:547-549

WithBasicAuth is added only when User != "".

## QK-0411 — Duplicate tip hash in block locators

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: wallet/wallet.go:1497-1536

wallet.blockLocators puts the tip hash at index 0 and then the loop appends the hash at the tip height again, so every getheaders request carries the tip twice.

## QK-0412 — Unbounded request concurrency

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:253-275; rpc/client/dcrd/calls.go:324-336,368-388; wsrpc/v2@v2.3.8/rpc.go:386-404

Header catch-up launches one goroutine per header (up to 2000 simultaneous getcfilterv2 calls) on the single connection; Blocks and CFiltersV2 do the same. The notification queue is likewise unbounded (one parked goroutine per pending notification).

## QK-0413 — Run can hang in its notifier-drain defer

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:713-742

If notifymixmessages fails with a JSON-RPC error while the connection is healthy, the deferred '<-s.notifier.done' usually blocks until something else closes the connection, because the errgroup context is not yet done when the defer checks it.

## QK-0414 — notifier.done does not mean handlers finished

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:722-723,810-815; wsrpc/v2@v2.3.8/rpc.go:270-281

notifier.Close is invoked by wsrpc when the client's final error is set, not after the last Notify returns; the comment 'Wait for notifications to finish before returning' overstates it and a handler may still be running after Run returns.

## QK-0415 — Call returns the context error even after a successful reply

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: wsrpc/v2@v2.3.8/rpc.go:434-438

wsrpc.Client.Call's deferred check overrides the result with ctx.Err() whenever the context is done at return, so an accepted sendrawtransaction can be reported as cancelled.

## QK-0416 — Error op contains a Go struct dump of the Syncer

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: wallet/wallet.go:1423-1431,1448-1456

wallet.FetchMissingCFilters formats the backend with %v in its op; *chain.Syncer has no String method so the op text is Go's dump of the struct (addresses, internals). Not reproducible; choose a stable rendering.

## QK-0417 — Account discovery flag semantics

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:82,117-119,360-367; internal/rpc/rpcserver/server.go:2848-2872

discoverAccts is set to !w.Locked() at NewSyncer time and DisableDiscoverAccounts has no caller: gRPC RpcSync with discover_accounts=false still discovers accounts if the wallet is unlocked, and each reconnect (new Syncer) re-runs account discovery when unlocked and a rescan point exists.

## QK-0418 — FetchHeadersProgress parameter is misnamed

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:95,176-180,294; internal/rpc/rpcserver/server.go:2913-2922

Callbacks.FetchHeadersProgress declares 'lastHeaderHeight' but receives the count of headers newly added to the forest in that batch; gRPC forwards it as fetched_headers_count.

## QK-0419 — targetSyncHeight is 0 early and frozen on re-sync

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:226-242

Synced() reports target 0 during waitRPCSync and the missing-cfilter phase; a re-sync that starts in the synced state never updates it.

## QK-0420 — Redundant round when no better chain

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:315-317

When EvaluateBestChain returns empty the header loop 'continue's without refreshing locators, repeating one identical getheaders and all its getcfilterv2 calls before exiting on added==0.

## QK-0421 — CA and client cert read once per process

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: dcrwallet.go:563-564

rpcSyncLoop reads the CA file and client key pair before the loop; reconnect attempts reuse the bytes, so a rotated dcrd certificate is not picked up without a restart.

## QK-0422 — HTTP 401 surfaces as 'websocket: bad handshake'

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: gorilla/websocket@v1.5.1/client.go:402-413

Any non-101 upgrade reply, including bad credentials, yields gorilla's generic ErrBadHandshake text in the 'RPC synchronization stopped' log line.

## QK-0423 — permessage-deflate always offered

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: wsrpc/v2@v2.3.8/rpc.go:206-210; gorilla/websocket@v1.5.1/client.go:242-244,415-427

wsrpc sets EnableCompression, so the upgrade request carries Sec-WebSocket-Extensions: permessage-deflate with both no_context_takeover parameters; dcrd never accepts it.

## QK-0424 — JSON-RPC error mapping uses a type switch

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: internal/rpc/jsonrpc/errors.go:16-49

convertError preserves dcrd's code only when the error is itself a *wsrpc.Error; once wrapped by any op it becomes ErrRPCWallet (-4) with the op-prefixed message.

## QK-0425 — rebroadcastwinners sent even when voting is disabled

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:645-647,683

notifywinningtickets is conditional on VotingEnabled but rebroadcastwinners is unconditional.

## QK-0426 — Local-timezone Go time format in a log line

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: chain/sync.go:344-345

'Connected %d blocks, new tip block %v, height %d, date %v' prints the header timestamp with Go's default time.Time format in the process's local zone.

## QK-0427 — Dead or mislabeled API

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/calls.go:85-93,195-198,309-318,526; chain/sync.go:117-119; dcrwallet.go:586-598

dcrd.RPC.PublishTransaction, ExistsLiveTicket, MixPairRequests, cfilterV2.Deserialize and Syncer.DisableDiscoverAccounts have no callers; GetConfirmationHeight reports errors under op 'dcrd.GetRawTransaction'; rpcSyncLoop's no-delay restart on a nil Run error is unreachable.

## QK-0428 — Commitment proof index is not pinned

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: validate/validate.go:69-102

validate.CFilterV2HeaderCommitment accepts any (proofindex, proofhashes) pair from getcfilterv2 that hashes to header.StakeRoot, and on networks other than mainnet/testnet3 (e.g. simnet) the check applies from height 0; below the DCP0005 heights on mainnet/testnet3 no per-header check is done at all.

## QK-0429 — Account discovery depends on startup unlock

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: dcrwallet.go:240-248,468-529; chain/sync.go:82

chain.NewSyncer samples !w.Locked(); on the daemon path the wallet is unlocked beforehand only by --pass or startPromptPass (--promptpass, --enableticketbuyer, NeedsAccountsSync), so account discovery is a side effect of those options rather than a syncer setting.

## QK-0430 — Two pong-deadline modes are exercised in-tree

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: cmd/sweepaccount/main.go:317-322; wsrpc/v2@v2.3.8/rpc.go:201-243

The daemon syncer and cmd/repaircfilters pass WithoutPongDeadline; cmd/sweepaccount does not, so it runs with a ~126.7 s initial and ~66.7 s per-pong read deadline. A shared transport crate must implement both.

## QK-0431 — Lenient winningtickets decoding can yield a nil block hash

Spec: [15](specs/15-dcrd-rpc-sync.md). Source: rpc/client/dcrd/notifications.go:31-41; chain/sync.go:817-823

A null or missing first element leaves the block-hash pointer nil with no error and it is passed to VoteOnOwnedTickets; a port should reject the notification.

## QK-0432 — unimplemented/unsupported handlers are unreachable

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:192-199, 262-266; rpc/jsonrpc/types/methods.go:1189-1312

The 8 noHelp table entries (backupwallet, getwalletinfo, importwallet, listaddressgroupings, dumpwallet, encryptwallet, move, setaccount) have no dcrjson registration, so ParseParams fails first and the client gets -32600 'Invalid request' instead of -1 'Method unimplemented' / 'Request unsupported by dcrwallet'. They are also never forwarded to dcrd.

Disposition for `backupwallet` (project owner, 2026-11-19; ADR-0018): dcr-purse implements it, hidden from `help` as the dead names are, so it answers where dcrwallet answers -32600; a divergence with a PARITY line when Phase 7 builds it. The other seven names keep dcrwallet's reply.

## QK-0433 — All parameter errors collapse to -32600

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:263-266

Any ParseParams error (wrong arity, wrong type, unregistered) is returned as dcrjson.ErrRPCInvalidRequest; the descriptive dcrjson text is discarded. Not -32602.

## QK-0434 — Server never closes a websocket

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:338-352, 375, 401-405, 422-423, 466-470, 501-502

'Disconnect immediately' paths (failed/multiple authenticate, unauthenticated request, stop) only stop the responder goroutine; no close frame is sent and conn.Close() is never called. The client just stops receiving replies; one more client message blocks the reader goroutine forever on an unbuffered channel and the socket leaks until process exit.

## QK-0435 — Websocket special replies have "jsonrpc":""

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:284-306; server.go:378, 408, 429

authenticate success, websocket stop, and invalid-request replies are built by makeResponse without a version, yielding `"jsonrpc":""`, and skip the id-type validation that MarshalResponse applies everywhere else.

## QK-0436 — --noservertls with --jsonrpcauthtype=clientcert is unauthenticated

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: rpcserver.go:350-367; internal/rpc/jsonrpc/server.go:124-127, 263-265

With TLS disabled the client-CA check is skipped and username/password are withheld because authtype is not basic, so authsha is nil and every request is accepted (localhost only, due to the noservertls config rule).

## QK-0437 — Requests with bool/array/object ids execute but cannot be answered

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: dcrd/dcrjson/v4@v4.2.0/jsonrpc.go:135-138; internal/rpc/jsonrpc/server.go:599-605, 452-458

dcrjson.NewResponse rejects such ids after the handler has run: POST returns HTTP 500 '500 Internal Server Error', websocket sends nothing. State-changing calls still take effect.

## QK-0438 — Explicit null suppresses defaults and is accepted for required params

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: dcrd/dcrjson/v4@v4.2.0/cmdparse.go:97-107, 132-160

ParseParams applies jsonrpcdefault values only to positions beyond the supplied count; a JSON null for an optional param leaves it nil (no default), and null for a required param silently yields the zero value. Handlers nil-check even defaulted params.

## QK-0439 — setdisapprovepercent on mainnet returns -4 '-32600: Invalid request'

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:3856-3858; errors.go:17-48

The handler returns the value-typed dcrjson.ErrInvalidRequest; convertError only recognises *RPCError, so it is treated as an unclassified error and its Error() text becomes the message.

## QK-0440 — POST authenticate gets an empty HTTP 200; POST accepts any HTTP method

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:129-144, 585-589

authenticate over POST is logged and dropped without writing a body (200, Content-Type application/json, empty). The `/` handler never checks the HTTP method or path.

## QK-0441 — Stop strings differ by transport

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:430, 593

POST result is 'dcrwallet stopping', websocket result is 'dcrwallet stopping.'; stop skips parameter parsing entirely.

## QK-0442 — Usage text misdocuments object keys

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: dcrd/dcrjson/v4@v4.2.0/cmdinfo.go:55-97; rpc/jsonrpc/types/methods.go:165-169, 781, 862, 977-983

Usage strings use lower-cased Go field names: fundrawtransaction shows "conftarget" (wire key conf_target, which does NOT match case-insensitively), signrawtransaction shows "scriptpubkey"/"redeemscript"; sendfromtreasury shows bare `amounts` (no jsonrpcusage tag).

## QK-0443 — Help text disagrees with code

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpchelp/helpdescs_en_US.go:105, 678-679; internal/rpchelp/methods.go:30-132; internal/rpc/jsonrpc/methods.go:3491, 3514, 4218, 4660, 5849; log.go:47-61

debuglevel help lists 12 subsystems but the daemon has 13 (AMGR missing); mixaccount help implies an account argument but takes none; help result types are wrong for purchaseticket (array or object, not string), sendtomultisig (object), redeemmultisigouts ({results:[...]}), listunspent and getpeerinfo (arrays), getcoinjoinsbyacct; ~32 description keys are dead.

## QK-0444 — getpeerinfo narrows dcrd's reply

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:2500-2509; rpc/jsonrpc/types/results.go:71-80

Under dcrd sync the wallet unmarshals dcrd's getpeerinfo into its own 8-member struct and re-emits it (dropping dcrd-only members, always emitting addrlocal); under a non-SPV, non-dcrd backend the result is null.

## QK-0445 — Unrestricted dcrd passthrough

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/methods.go:231-259, 2884-2886; server.go:585

Any unknown method, including dcrd websocket-only and notification-registration methods, is forwarded over the wallet's own dcrd websocket connection with raw params; UFWebsocketOnly flags are never consulted.

## QK-0446 — Invalid-request reply echoes id only for member type errors

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:557-574, 369-392

Go json.Unmarshal continues after a member type error (e.g. params is an object), so the -32600 reply echoes the decoded id and jsonrpc; syntax errors and non-object top-level values (batches) yield id null and jsonrpc 1.0. No batching support on either transport.

## QK-0447 — ReadTimeout likely cancels long POST handlers

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:95-110; internal/rpc/jsonrpc/methods.go:268-272 (Go net/http server.go connReader.backgroundRead/handleReadErrorLocked)

http.Server.ReadTimeout=10s leaves the connection read deadline armed while the handler runs; net/http's background read then fails and cancels the request context, so POST handlers running >10 s see ctx cancellation ('Canceled RPC method ...'). Derived from Go net/http source; not verified on a live daemon. Websocket requests are unaffected.

## QK-0448 — Throttle precedes authentication

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:129, 146, 287-302

Concurrency counters are incremented before auth, so unauthenticated clients can exhaust slots (429 for others); idle websocket sessions hold a slot for their lifetime.

## QK-0449 — Normal websocket close logged as warning

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:340-346

gorilla reports a close frame as *websocket.CloseError, which is neither io.EOF nor io.ErrUnexpectedEOF, so 'Websocket receive failed from client' is logged at warn for clean disconnects.

## QK-0450 — Stop() does not shut down the HTTP server

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:216-240

Server.Stop closes listeners and waits on a wait group; http.Server.Shutdown/Close is never called and websocket TCP connections are not closed.

## QK-0451 — sample config documents a non-existent option

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: sample-dcrwallet.conf:175; config.go:155

sample-dcrwallet.conf mentions `legacyrpclisten`; the actual flag is `rpclisten`.

## QK-0452 — Handler panic is survivable over POST and fatal over websocket

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:385,412,434,448-459; Go net/http/server.go conn.serve

POST handlers run on the net/http connection goroutine whose deferred recover logs 'http: panic serving <addr>: <value>' to stderr and drops the connection without a response; the same handler reached through /ws runs on a bare goroutine and an unrecovered panic terminates the process. The three panic(err) calls in the websocket responder are likewise unrecovered.

## QK-0453 — Client close frame is echoed but the socket is never closed and becomes write-dead

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: gorilla/websocket@v1.5.1/conn.go:424-480,1162-1173; internal/rpc/jsonrpc/server.go:473-503

gorilla's default close handler echoes a close frame with the client's status code; afterwards every data write fails with 'websocket: close sent', so replies of in-flight requests are dropped and logged as 'Failed websocket send to client'. The wallet still never closes the TCP connection.

## QK-0454 — net/http and gorilla diagnostics bypass the wallet logger

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:97-110; Go net/http/server.go Server.logf

With ErrorLog unset, 'http: TLS handshake error from ...', 'http: panic serving ...' and 'http: Accept error ...' go to stderr through Go's standard logger; rejected client certificates in clientcert mode leave no RPCS log line.

## QK-0455 — 'JSON-RPC server disabled' is logged even with no JSON-RPC listeners

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: rpcserver.go:350-358

The basic-auth credential check precedes the listener-count check in the start decision chain, so --nolegacyrpc without username/password still prints the 'JSON-RPC server disabled (basic auth requires username and password, ...)' info line.

## QK-0456 — Upstream client-cert test uses one key for CA and client certificate

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: x509_test.go:66-88; rpcserver.go:217-231

TestClientCert signs the client certificate for the same public key as the CA, whereas startRPCServers generates a separate client key in generateClientKeyPair; the test therefore does not exercise the production key arrangement.

## QK-0457 — addmultisigaddress returns {} instead of the address

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:456; dcrd/txscript/v4@v4.1.2/stdaddr/addressv0.go:898-901

The handler returns the *stdaddr.AddressScriptHashV0 value itself; it has only unexported fields and no JSON/Text marshaler, so encoding/json emits `{}`. Help documents a string. createmultisig calls String() and is correct.

## QK-0458 — getreceivedbyaccount indexes results by iteration position

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:2415-2419; wallet/udb/addressdb.go:698-708

results[int(account)] assumes TotalReceivedForAccounts returns accounts in numeric order, but the order is bbolt byte order of little-endian u32 keys. With an imported-xpub account (0x80000000) or >=256 accounts the wrong account's total is returned silently.

## QK-0459 — getbalance "*" account ordering is little-endian key order

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/wallet.go:1927-1946; wallet/udb/addressdb.go:698-708

balances array follows forEachAccount bucket order: 0, 0x80000000, 256, 512, ..., 1, 0x80000001, ..., imported last; numeric only for <256 accounts and no imported xpub.

## QK-0460 — auditreuse nil interface dereference

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:509; wallet/notifications.go:96-105

out.Address.String() is called on a nil stdaddr.Address when a wallet credit's script yields no address or the manager lookup fails; POST drops the connection (net/http recover), websocket aborts the process.

## QK-0461 — gettransaction never sets type, ticketstatus, blockindex; ignores includewatchonly

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:2652-2659; internal/rpchelp/helpdescs_en_US.go:448,467

`type` is always "", blockindex always 0, ticketstatus omitted; help documents type as regular/ticket/vote/revocation and category "recv" while code emits "receive".

## QK-0462 — createrawtransaction output order is random

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:685

Outputs are appended while ranging over a Go map (cmd.Amounts); order and which error is reported for multiple bad entries vary between identical calls.

## QK-0463 — scriptPubKey.version always 0 in wallet-built vouts

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1686-1698, 2785-2791

createVoutList assigns only the outer vout.version; scriptPubKey.version is never set (dcrd sets both). SPV gettxout likewise reports version 0.

## QK-0464 — Explicit null for verbose returns hex in SPV getblock/getblockheader

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1252, 1377

Registered default is true, but explicit null leaves the pointer nil and the SPV code treats nil as false.

## QK-0465 — gettickets in SPV mode drops all mature tickets

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/tickets.go:70-73; internal/rpc/jsonrpc/methods.go:2602-2605

With no LiveTicketQuerier (SPV or no backend) LiveTicketHashes returns only immature/unmined tickets (when requested); mature unspent tickets are never listed. Iteration is not filtered by ownership or spent state.

## QK-0466 — syncstatus can be unanswerable

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1747-1754

headersfetchprogress = 1 - float32(blocksToFetch)/float32(target - initialHeight); a zero denominator gives -Inf which encoding/json refuses: HTTP 500 on POST, no reply on websocket. Negative denominator yields progress > 1.

## QK-0467 — SPV getblock retries forever for unknown hashes

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: spv/backend.go:95-111; internal/rpc/jsonrpc/methods.go:1363

spv.Syncer.Blocks loops over peers until success or context cancellation; an unservable hash never yields an error reply.

## QK-0468 — Unchecked integer narrowing of parameters

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:347, 377-378, 1056, 1212, 732, 780, 2021, 2405, 2517

int->uint32 for branch/index, int->int32 for minconf/scanfrom, int64->int32 for getblockhash index, int64->uint32 for expiry, int->8-bit sighash, uint64->int32 peer id. e.g. accountaddressindex with branch 4294967296 returns the external index; getblockhash 4294967296 returns the genesis hash.

## QK-0469 — Large minconf counts everything in getreceivedby*

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/wallet.go:4486-4492, 4540-4544; wallet/udb/txquery.go:391-396, 534

stopHeight = tip - minconf + 1; a negative stop is interpreted by RangeTransactions as 'include unmined', so minconf > tip+1 returns the zero-confirmation total rather than 0.

## QK-0470 — Inconsistent error codes for similar failures

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:899-930, 656, 1994, 2000, 1832-1840

fundrawtransaction reports bad tx hex, bad options and unknown account as -4 (no errAccountNotFound mapping); createrawtransaction bad txid is -8 while others use -22; importcfiltersv2 uses -32602/-32600 for application errors; decodeAddress pubkey path yields -4 vs -5 for base58; importpubkey bad length yields -8 via Encoding kind.

## QK-0471 — addtransaction does not verify block inclusion

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/chainntfns.go:365-380; internal/rpc/jsonrpc/methods.go:471-477

A block hash not on the wallet's main chain silently turns the request into 'add as unmined' (with input signature scrutiny); a main-chain hash is trusted without checking the tx is in that block. Trailing hex after a complete tx is ignored.

## QK-0472 — getunconfirmedbalance returns total - spendable

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1942-1951

Help says value of unmined outputs; code returns everything not spendable at 1 confirmation (immature coinbase, ticket-locked funds included).

## QK-0473 — getaccountaddress is a pure computation

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1890-1919; wallet/wallet.go:1952-1973

Returns external child lastUsed+1+cursor without generating/persisting anything, contrary to the comment and help; imported account yields -32603.

## QK-0474 — consolidate defaults to an internal change address

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/createtx.go:819-822; internal/rpc/jsonrpc/methods.go:587-595

Help says default destination comes from getnewaddress; code derives a new internal-branch address with gap policy ignore. Empty address string is treated as absent.

## QK-0475 — getpeerinfo strips dcrd fields; help type is a single object

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:2500-2510; internal/rpchelp/methods.go:63

In dcrd mode the reply is decoded into the wallet's 8-field struct and re-encoded; help registers a single GetPeerInfoResult though an array is returned; synopsis says SPV only.

## QK-0476 — getstakeinfo field asymmetries

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/wallet.go:4094-4103, 4172-4211; rpc/jsonrpc/types/results.go:96

poolsize is filled in SPV mode despite the 'Not available to SPV wallets' comment; unspentexpired is never set in dcrd mode; live equals unspent in dcrd mode (no liveness query); unmined revocation counts as missed.

## QK-0477 — Negative zero amounts

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/wallet.go:2471, 2507

gettransaction send details compute amount = -float64(value)/1e8; zero-value outputs (ticket commitments) print as `-0`.

## QK-0478 — Go-specific text embedded in error messages

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:700, 714, 1847-1848; dcrd/chaincfg/chainhash@v1.0.5/hash.go:98-129

Messages contain encoding/hex texts (`encoding/hex: invalid byte: U+0067 'g'`), io texts (`EOF`, `unexpected EOF`), Go %q/%#q quoting, %T type names (`*stdaddr.AddressPubKeyEd25519V0`) and Amount.String() (`0 DCR`).

## QK-0479 — Help usage names wrong option key

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: rpc/jsonrpc/types/methods.go:165-169; internal/rpc/jsonrpc/rpcserverhelp.go (requestUsages)

fundrawtransaction usage shows `conftarget` but the JSON member is `conf_target`; the unknown member is silently ignored so confs stays 1.

## QK-0480 — auditreuse help swaps key/value descriptions; since filters addresses not outpoints

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpchelp/helpdescs_en_US.go:50-52; internal/rpc/jsonrpc/methods.go:513-515, 552-560

`--result0--value` is 'Reused address' and `--result0--key` is the array; an address with any output at/after `since` (or unmined) is reported with all its outpoints.

## QK-0481 — Dead entries and dead branches

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:192-218, 263-266, 2443-2445, 1619

unimplemented/unsupported handlers are unreachable (no registered command type -> -32600); errAddressNotInWallet branch in getreceivedbyaddress is dead; createVoutList filter param always nil; makeResponse marshal-failure branch unreachable.

## QK-0482 — Multi-read handlers are not atomic; MainChainTip swallows errors

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: wallet/wallet.go:792-802; internal/rpc/jsonrpc/methods.go:1067-1092, 2634-2692

getbalance, getinfo, getblockheader, getblock, gettransaction, gettxout, syncstatus read several independent DB snapshots; MainChainTip ignores the View error and yields zero hash/height 0.

## QK-0483 — accountsyncaddressindex comments contradict code

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:357-361, 385-388; wallet/addresses.go:872-874

Function comment promises an error if the pool is beyond the index and inline comment says child indexes are no longer changed; code performs no such check and reassigns the in-memory cursor (cursor = index - lastUsed).

## QK-0484 — Passthrough cancellation masks dcrd's answer

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:247-258

In the unknown-method passthrough closure the `ctx.Err() != nil` test precedes the error test, so a request whose context ended is answered -1 with the context error text even when dcrd had already returned a result or an error object.

## QK-0485 — Unguarded Transactions[0] in SPV getblock

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1464; spv/backend.go:67-91

The verbose path reads `blk.Transactions[0].Version` without checking the regular tree is non-empty; a block with no regular transactions would panic (connection drop on POST, process abort on websocket). Reachability through the SPV layer is UNVERIFIED.

## QK-0486 — Default account by name vs by number

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:573, 1931, 2329, 2360, 2463; wallet/udb/addressmanager.go:91-99, 2343-2350

getunconfirmedbalance, getnewaddress and getrawchangeaddress default to the account named `default`; consolidate and getmasterpubkey default to account number 0. After renaming account 0 the first three fail with -11 when called without an account.

## QK-0487 — gettransaction has a TODO'd, absent `generated` member

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:2650-2659, 2696-2707

A TODO and a commented-out `Generated:` assignment show the member was intended but never added; the handler also discards nine members (including txtype) of each ListTransactionsResult it converts.

## QK-0488 — getAccountAddress comment promises ErrRPCWalletKeypoolRanOut

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:1890-1895

The doc comment says the handler returns the keypool-ran-out code (-12); no code path in the range produces it and the wallet has no keypool.

## QK-0489 — getpeerinfo null for an unknown backend type

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/methods.go:2500-2510

When the backend is neither *spv.Syncer nor *chain.Syncer the handler returns a nil slice, encoded as JSON null rather than []. Unreachable at the pin (only two backend types exist).

## QK-0490 — Help tests are one-directional

Spec: [17](specs/17-jsonrpc-methods-part1.md). Source: internal/rpc/jsonrpc/rpchelp_test.go:27-35, 52-73, 90-110

TestRPCMethodHelpGeneration fails for a handler without help text but not for a help entry (rpchelp.Methods) with no handler; the usage test does not report leftovers at all.

## QK-0491 — setdisapprovepercent mainnet error is malformed

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3856-3858; internal/rpc/jsonrpc/errors.go:16-49; dcrd/dcrjson/v4@v4.2.0/jsonerr.go:10-13

Handler returns dcrjson.ErrInvalidRequest, an RPCError value rather than *RPCError; convertError does not recognise it, so the client receives code -4 with message "-32600: Invalid request".

## QK-0492 — spendoutputs panics when no change output is produced

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4389; wallet/txauthor/author.go:171-181

atx.RandomizeChangePosition() is called unconditionally; with ChangeIndex == -1 it indexes outputs[-1]. Over websocket the request goroutine is the server's own, so the process exits; over HTTP POST net/http recovers and drops the connection. Verified by reading only.

The panic itself is in `wallet/txauthor` and is confirmed by the oracle (QK-0263): `purse-txauthor` returns an `Invalid` error there instead. How the `spendoutputs` port reports that error (or whether it skips the randomization without change) is for the JSON-RPC methods to decide; Go's per-transport outcome cannot be kept (ADR-0012 Rule 2).

## QK-0493 — Unchecked output index panics in FetchOutput and SignTransaction

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: wallet/wallet.go:230; wallet/wallet.go:4809

spendoutputs (via w.FetchOutput) and signrawtransaction/signrawtransactions/redeemmultisigout (via SignTransaction) index TxOut[index] of a wallet transaction without bounds checks; an existing txid with an out-of-range index panics inside a database read transaction.

Disposition (2026-11-29, ADR-0012 Rule 2(a); spec 08 §13 item 5): the index comes from a client's request, and both functions return errors for comparable failures, so dcr-purse returns an error where Go panics, with the kind and code Go gives its nearest comparable failure (for `SignTransaction` the missing previous transaction, wallet/wallet.go:4803-4805; for `FetchOutput` the store's error when the transaction is missing, :225-228) and its own text. `SignTransaction`'s part is built in Phase 4 and `FetchOutput`'s with `spendoutputs` in Phase 7, each with a PARITY.md row and a test, Go's outcome shown by the oracle or cited from the source (Rule 10).

*`SignTransaction`'s part built (2026-11-30): `purse_wallet::Wallet::sign_transaction` returns the fatal error `<hash>:<index> not found: the previous transaction has <n> outputs`, with no kind, as Go's error for a missing previous transaction; PARITY.md, `purse-wallet` signing, item (2); `previous_output_index_past_the_outputs_is_an_error_not_a_panic` (`crates/purse-wallet/tests/sign.rs`). Confirmed by the oracle (2026-11-30): Go's `wallet.sign_transaction` record is kind `Panic`, `runtime error: index out of range` (the runner's canonical text), after signing the inputs before it; `previous_output_past_the_outputs_is_an_error_where_go_panics` (`crates/purse-udb/tests/wallet_sign.rs`) shows it beside dcr-purse's result.*

## QK-0494 — listunspent returns null when empty

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: wallet/wallet.go:3479; internal/rpc/jsonrpc/methods.go:3316-3323

ListUnspent declares a nil slice and returns it unchanged, so an empty result marshals as null rather than [].

## QK-0495 — Large minconf widens listreceivedby* instead of narrowing

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3081-3087; wallet/wallet.go:4486-4492; wallet/udb/txquery.go:392-397,533-536

Stop height tip-minconf+1 becomes negative when minconf > tip+1; RangeTransactions treats a negative end as 'through the tip and then unmined', so everything including unmined transactions is counted.

## QK-0496 — redeemmultisigouts off-by-one and zero-valued tail

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4190-4216

Loop breaks on itr > max, so number=N processes N+1 outputs; results array is pre-sized to the full output count so unprocessed entries remain {"hex":"","complete":false}.

## QK-0497 — walletpubpassphrasechange never returns 'incorrect passphrase'

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:5707-5712

errors.Is(errors.Passphrase, err) has its arguments swapped and never matches; a wrong old passphrase yields code -14 from the error kind but with the raw wallet error text.

## QK-0498 — signrawtransactions hides publish failures and bypasses the wallet

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:5152-5190

Complete transactions are published with n.PublishTransactions directly (never recorded by the wallet); on failure the error is discarded and the element is sent:false with txhash present as the empty string; incomplete ones omit txhash.

## QK-0499 — Map-iteration-ordered outputs

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3122,3569,3707,4463; wallet/wallet.go:645-659,280,4291

Element order of listreceivedbyaddress, listlockunspent, treasurypolicy (list), tspendpolicy (list), ticketinfo choices, and the transaction output order built by sendmany (makeOutputs) and sendfromtreasury all follow Go map iteration order, which is randomised per call.

## QK-0500 — tspendpolicy/treasurypolicy list-mode asymmetries

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3813-3851,3959-4000; wallet/wallet.go:274-289

Single queries report abstain as "abstain"; list queries report "". treasurypolicy list mode validates but ignores the ticket argument. tspendpolicy list mode includes abstaining tspends (help says non-abstaining only) and GetAllTSpends deletes expired tspends from the in-memory cache as a side effect.

## QK-0501 — spendoutputs fee is inflated by wrong size constants

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4270,4314-4317; wallet/txsizes/size.go:132-153,198-200; wallet/udb/txmined.go:3326

accountChangeSource.ScriptSize returns P2PKHOutputSize (36) instead of a script size (25), and spendOutputsInputSource records RedeemP2PKHInputSize (166) as the per-input signature-script size (wallet uses 108), so each input is estimated at 224 bytes and change at 47 bytes. The resulting fee is visible in the published transaction.

## QK-0502 — spendoutputs publishes ValueIn = -1 and holds a read tx across a write

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4347,4378-4395; wallet/createtx.go:196-202

Inputs are created with wire.NullValueIn and never updated; outpoints are always tree 0; output amounts are not checked for sign/zero/dust; SecretsSource opens a database read transaction that stays open while NewChangeAddress performs a write and while the transaction is published.

## QK-0503 — sendfromtreasury publishes without recording and checks the backend last

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3775-3785

The tspend is built and signed before s.walletLoader.NetworkBackend() is consulted, then sent with n.PublishTransactions; the wallet never records it and the key is not checked against network Pi keys.

## QK-0504 — signrawtransaction swallows fatal signing errors and ignores WIF suite

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:5035-5068,5094-5119; wallet/wallet.go:4824

The error return of SignTransaction (e.g. previous output not found) is only reflected as complete:false while the unsigned hex is still returned; ed25519/schnorr WIFs are accepted and indexed but SignTransaction always signs as ecdsa-secp256k1; a WIF error returns while gettxout goroutines are still running.

## QK-0505 — Inconsistent sign checks on send amounts

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4512,4603,4732,4761,4635

sendfrom and settxfee test the float before rounding (-1e-9 rejected); sendtoaddress tests after rounding (-1e-9 rounds to 0, passes, then fails as dust); sendtotreasury rejects zero with the text 'negative amount'; sendtomultisig has no sign check.

*2026-12-01 (slice P7): what sendtomultisig's missing sign check leads to in the wallet, a published transaction with a negative output, is QK-0806, confirmed by the oracle.*

*Decided, project owner, 2026-12-02, for sendtomultisig: the JSON-RPC layer, built in Phase 7, rejects a negative amount and an amount above the network's maximum atoms, a divergence from the missing check with a PARITY.md row when it is built; `purse-wallet`'s `create_multisig_tx` keeps taking what Go's takes (QK-0806, QK-0808; [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve"; spec 18 §5.21). The other methods' checks of this entry are not part of that decision.*

*2026-12-07 (Phase 7): implemented in `purse-jsonrpc`'s `sendtomultisig` handler (`crates/purse-jsonrpc/src/handlers_tx_sign_send.rs`), rejecting negative amounts and amounts above `MAX_AMOUNT` with `-8` (`ErrRPCInvalidParameter`) while keeping `purse-wallet::Wallet::create_multisig_tx` unchanged; Go's contrary behaviour (proceeding to `NetworkBackend` `-9`) is pinned live in `golden_same_seed_wallet_lifecycle_and_divergence_pins` (`crates/purse-jsonrpc/tests/oracle_golden.rs`) and recorded in [PARITY.md](PARITY.md).*

## QK-0506 — validateaddress field oddities

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:5321-5377; wallet/udb/address.go:218-220

iscompressed is true for every hash-bearing address including P2SH and false for pubkey addresses; script is the address's own class for all valid addresses and is overwritten with the redeem-script class for wallet P2SH addresses; pubkeyaddr is an address string; redeem-script fields are filled even when the wallet is locked (help says otherwise).

## QK-0507 — listsinceblock is inclusive and height-based

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3164-3179; wallet/wallet.go:2525-2547

The scan runs down to and including the height of the named block, so that block's own transactions are returned although help calls it the parent block; a side-chain hash selects the main-chain range at the same height.

## QK-0508 — listtransactions paging counts transactions and emits -0

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: wallet/wallet.go:2552-2607,2471-2510

count counts transactions that produced at least one entry, from counts all transactions; negative from behaves as 0, count <= 0 returns []. Send entries for zero-value outputs (ticket commitments, OP_RETURN) carry amount -0.

## QK-0509 — Validation before wallet check and early side effects

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3525-3542,5615-5620,4083-4102,3338-3348; wallet/multisig.go:88

processunmanagedticket validates hash and vsphost before checking for a loaded wallet; mixoutput/mixaccount check MixingEnabled first; redeemmultisigout derives and consumes a new internal address of account 0 before validating the hash and always leaves output script version 0; lockunspent applies earlier elements before failing on a later bad txid.

## QK-0510 — updateVSPVoteChoices error semantics

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4810-4864; wallet/wallet.go:5705-5747; wallet/vsp.go:293-306

Runs after the local database commit; per-ticket errors are collected and returned via errors.Join (newline-joined) despite the 'first error' comment; a failure to fetch ticket status from the VSP is logged and treated as success; on chains shorter than the expiry window the negative range start makes the iteration cover only unmined tickets and the tip block (derived by reading).

## QK-0511 — purchaseticket VSP policy fixed by first caller

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3434-3450; wallet/vspclientloader.go:12-26

w.VSP caches the client by URL, so FeeAcct/ChangeAcct from the first purchaseticket (or start-up config) are reused for later calls with a different fromaccount.

## QK-0512 — Float-to-int overflow in NewAmount is platform-dependent

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: dcrd/dcrutil/v4@v4.0.3/amount.go:61-89

round(f*1e8) converts to int64 without a range check; out-of-range values give MinInt64 on amd64 and saturate on arm64, so a huge amount is 'negative' on one and MaxInt64 on the other.

## QK-0513 — walletpassphrase accepts negative and overflowing timeouts

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:5579-5584; wallet/wallet.go:1804-1839

time.Second * Duration(timeout) wraps for values above about 9.2e9 seconds; a negative duration makes time.After fire immediately so the wallet unlocks and re-locks at once.

## QK-0514 — Help text disagreements

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpchelp/helpdescs_en_US.go:448,626,679,692,911; internal/rpchelp/methods.go:89,95,97,105; wallet/wallet.go:2361-2372

About 45 documented mismatches, e.g. category 'recv' vs emitted 'receive'; listunspent/redeemmultisigouts/sendtomultisig/purchaseticket declared result types differ from actual; ticketinfo status list includes values never produced; orphan help keys purchaseticket-nosplittransaction and mixaccount-account; comments documented as unused but rejected with -1 when non-empty.

## QK-0515 — WIF with unknown signature-suite byte surfaces as raw -4

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:138-161; internal/rpc/jsonrpc/methods.go:5036-5047

DecodeWIF's suite switch has no default, returning suite 0 and nil key bytes; signrawtransaction takes its ecdsa branch, NewAddressPubKeyEcdsaSecp256k1V0Raw(nil) fails, and that error is returned unwrapped (code -4) instead of the -22 used for every other bad WIF. No nil dereference occurs.

## QK-0516 — listsinceblock dead guard

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3148-3162

After rejecting targetConf < 1, `if targetConf > 0` is always true, so the tipHash default for lastblock is never returned; lastblock always comes from the BlockInfo lookup.

## QK-0517 — help holds a global mutex across a dcrd call

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:2910-2932

helpDescsMu is locked before the help-map lookup and released by defer at return, so the dcrd `help <command>` round trip for non-wallet commands runs under the lock and serializes concurrent help requests.

## QK-0518 — sendfromtreasury rejects empty amounts only after signing

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:3670-3773; dcrd/blockchain/stake/v5@v5.0.3/treasury.go:155-159

No up-front check on the amounts map; the private key is loaded and the tspend signed before stake.CheckTSpend rejects the single-output transaction with a raw -4 error.

## QK-0519 — ssrtx flag is a no-op

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpc/jsonrpc/methods.go:4931-4934, 5001

`ssgen` and `ssrtx` both map to SigHashAll; the flag string is otherwise consulted only to skip the gettxout for input 0 when it equals `ssgen`.

## QK-0520 — Treasury transactions listed as txtype regular

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: wallet/wallet.go:2410-2423

wallet.listTransactions maps only SStx/SSGen/SSRtx; TAdd, TSpend and treasurybase fall through to `regular` while treasurybase/tspend credits are also generated=true.

## QK-0521 — Orphan help keys

Spec: [18](specs/18-jsonrpc-methods-part2.md). Source: internal/rpchelp/helpdescs_en_US.go:679, 692, 797-800; internal/rpchelp/methods.go:27-135

helpdescs_en_US.go carries keys for parameters and methods that are not registered (purchaseticket-nosplittransaction, mixaccount-account, setbalancetomaintain-*, getbalancetomaintain-*, setticketmaxprice-*, getticketmaxprice-*, setgenerate-*); they never reach generated help.

## QK-0522 — Services stay bound to the first wallet

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:332-342; internal/loader/loader.go:79-104; dcrwallet.go:385-394

Service ready flags are never cleared and the loader drops its callbacks after the first load. After WalletLoaderService.CloseWallet, WalletService still passes the readiness gate and runs against the closed wallet; re-opening does not re-attach. A second StartWalletService call would panic.

## QK-0523 — API version doc mismatch

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:63-68, 322-329; rpc/documentation/api.md:3

Code reports 10.0.0; api.md header says 7.13.x. prerelease/build_metadata fields are documented and never set.

## QK-0524 — Empty case arms in errorCode map seven kinds to Unknown

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:85-119

Bug, IO, Encoding, ScriptFailure, Policy, DoubleSpend, Protocol have empty case bodies; Go does not fall through, so they are Unknown although the layout suggests IO->AlreadyExists, Encoding->DataLoss, the last four->Unavailable. Consensus and Deployment are not listed at all.

## QK-0525 — Raw errors bypass the kind table

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1268-1271, 1908-1911, 2098-2102, 3875-3879, 3985, 4067, 4083, 4308; grpc@v1.83.2/server.go:1443-1451

Twelve handlers return wallet errors untranslated; grpc-go turns them into Unknown (or Canceled/DeadlineExceeded for context errors). GetAccountExtendedPubKey unknown account is Unknown (doc: NotFound); every PurchaseTickets wallet failure is Unknown (doc: FailedPrecondition for low balance).

## QK-0526 — Nested 'rpc error: code = ...' messages

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:991-994, 1234-1237, 826, 4289, 2058

Passing a status error through translateError or %v embeds its string form in the message: SweepAccount bad destination, ConstructTransaction bad change destination, ImportVotingAccountFromSeed/DiscoverUsage backend failures (as Unknown), SignMessages per-message error strings.

## QK-0527 — Aborted is documented but never produced

Spec: [19](specs/19-grpc-wallet-service.md). Source: rpc/documentation/api.md:527, 570, 620 (and others); internal/rpc/rpcserver/server.go:85-136

api.md lists 'Aborted: The wallet database is closed' for about twenty methods; no code path returns Aborted.

## QK-0528 — Spender special cases are dead code

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:2154-2163; wallet/udb/txquery.go:640-725

errors.Is(errors.NotExist, err) and errors.Is(errors.Invalid, err) have reversed arguments and are always false; the intended messages 'output is unspent' / 'output is not relevant to the wallet' are never sent. Codes happen to match via translateError; messages are the wallet's.

## QK-0529 — ConfirmationNotifications half-close and empty tip responses

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:2444-2509; wallet/notifications.go:820-988

A client half-close surfaces as io.EOF and ends the RPC with Unknown 'EOF'. An empty response is sent on every main-chain tip change even with nothing watched. Tip-change entries are in Go map order. Stake-invalidated block yields -1.

## QK-0530 — Temporary unlock replaces an existing unlock timeout

Spec: [19](specs/19-grpc-wallet-service.md). Source: wallet/wallet.go:1712-1839; internal/rpc/rpcserver/server.go:506-515

If the wallet was unlocked with a timeout (JSON-RPC walletpassphrase), any gRPC call carrying a passphrase replaces that timeout and the wallet is locked when the call returns. Two concurrent passphrase RPCs: the wallet locks when the second unlocker returns. A wrong passphrase locks an unlocked wallet.

## QK-0531 — Inverted rescan-height validation

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:684-687, 760-763, 804-817, 842-849

ImportPrivateKey, ImportScript and ImportVotingAccountFromSeed reject scan_from > 0 (and discover_from > 0) exactly when rescan (discover_usage) is true, with a message claiming the flag is unset. Rescan/discovery from a non-zero height is impossible; a non-zero height without the flag is silently accepted; the discover-from lookup is unreachable.

## QK-0532 — Import RPCs require a network backend and unlock before validating

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:661-692, 714-717, 765-776

ImportPrivateKey, ImportExtendedPublicKey and ImportScript fail FailedPrecondition without a backend even when no rescan is requested. ImportPrivateKey unlocks the wallet before validating account and scan arguments. ImportScript ignores its passphrase and treats Exist as success.

## QK-0533 — PurchaseTickets ignored fields and stale docs

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1791-1940; wallet/vspclientloader.go:12-26; rpc/documentation/api.md:1731-1817

tx_fee is sign-checked then unused; ticket_fee is never read; api.md documents a non-existent spend_limit, mixing_enabled (actual enable_mixing), unsigned_tickets (actual tickets), repeated split_tx (actual bytes). VSP clients are cached by URL, so a later request with different pubkey/accounts for the same host reuses the first config.

## QK-0534 — FundTransaction/UnspentOutputs ignore include_immature_coinbases and skip validation

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1057-1140; wallet/udb/txmined.go:3100-3345

The flag is never read; negative target_amount or required_confirmations are not rejected (doc: InvalidArgument); target 0 selects everything, negative selects nothing. The InsufficientBalance tolerance is never exercised by the wallet's input source.

## QK-0535 — Block range semantics differ from both proto comment and api.md

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1346-1386; wallet/udb/txquery.go:388-421, 521-538, 727-761; rpc/api.proto:367-369, 1183

Heights pass through unchanged. Negative start means 'unmined first, then blocks descending from the tip to end' (only unmined if end is unset); start >= end >= 0 iterates descending; height 0 is indistinguishable from unset. Proto says negative = last N blocks; api.md says subtracted from tip. GetCFilters ending height is sint32 while api.md says int32.

## QK-0536 — minimum_recent_transactions validated then ignored

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1388-1412

GetTransactions rejects the field in combination with an end block or when negative, then discards it (source carries a BUGS comment).

## QK-0537 — Go map order and randomness exposed in responses

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:3855, 4274, 1246-1248; wallet/wallet.go:5625-5630; wallet/udb/txmined.go:3104-3172; wallet/txauthor/author.go:171-181

GetCoinjoinOutputspByAcct, GetTrackedVSPTickets (VSP list and ticket lists), GetVSPTicketsByFeeStatus and ConfirmationNotifications tip updates are in map iteration order; FundTransaction/UnspentOutputs order comes from shuffled selection; ConstructTransaction swaps the change output to a random index. Differential tests must compare as sets.

## QK-0538 — Two different 'key count' definitions

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:403-407; wallet/notifications.go:600-627

Accounts reports LastReturnedIndex+1 (0xFFFFFFFF wraps to 0); AccountNotifications reports min(2^31, LastUsedIndex+gapLimit) with uint32 wraparound (unused branch gives gapLimit-1). Accounts also returns account_encrypted/account_unlocked, absent from api.md.

## QK-0539 — Status message embeds unstable protobuf text

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1612-1616, 1667-1671

'Invalid transaction hash length for script <script>, expected 32 got <n>' formats a protobuf message with %v; protobuf-go text output is deliberately unstable across builds, so exact bytes cannot be pinned.

## QK-0540 — CreateSignature hash_type truncated to a byte

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1747; dcrd/txscript/v4@v4.1.2/sighash.go:18

The enum's int32 value is cast to txscript.SigHashType (byte) with no validation.

## QK-0541 — SetAccountPassphrase always relocks the account

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:3884-3892

When it unlocks with account_passphrase, a deferred LockAccount runs regardless of the prior state and its error is assigned to a variable that is not returned.

## QK-0542 — VSP RPCs hide or over-report errors

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:4101-4117, 4225-4249; wallet/wallet.go:5670-5684, 5705-5747

SyncVSPFailedTickets skips every per-ticket error and returns OK. SetVspdVoteChoices returns Unknown whenever any unspent ticket has no VSP record (VSPHostForTicket NotExist is collected), although matching tickets were updated.

## QK-0543 — Streaming reads hold a database read transaction across Send

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1423-1445, 1507-1543, 2186-2204; wallet/wallet.go:855-881, 3248-3276

GetTransactions, GetTickets and GetCFilters call Send from inside the wallet's read-only transaction; a slow client keeps it open. Cancellation is checked before send (GetTransactions), after each block (GetTickets) or after send (GetCFilters).

## QK-0544 — Rescan: two Canceled messages and a possible goroutine leak

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:442-489; wallet/rescan.go:419-443

A cancelled rescan returns either Canceled 'wallet.RescanProgressFromHeight: context canceled' or Canceled 'rescan canceled'. begin_hash is undocumented and is resolved to a main-chain height. If the handler exits on a Send error with a value buffered, the rescan goroutine blocks forever on its final send.

## QK-0545 — All gRPC library logs are info level; Fatal exits the process

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/log.go:26-81; grpc@v1.83.2/grpclog/internal/logger.go:33-87; rpcserver.go:406-448

The legacy grpclog adapter routes library info/warning/error output to slog Info on GRPC, stripping a leading 'grpc: '; Fatal* logs Critical and calls os.Exit(1). Interceptors log every unary error at error level and do not log readiness failures.

## QK-0546 — Client usage examples predate mandatory client certs

Spec: [19](specs/19-grpc-wallet-service.md). Source: rpc/documentation/clientusage.md:115-460; rpcserver.go:321-322; internal/cfgutil/curve.go:29

Non-Go examples in clientusage.md present no client certificate (handshake fails against the current server) and force GRPC_SSL_CIPHER_SUITES=HIGH+ECDSA claiming ECDSA certs are required, while the default --tlscurve is Ed25519.

## QK-0547 — Misc doc-vs-code naming errors

Spec: [19](specs/19-grpc-wallet-service.md). Source: rpc/documentation/api.md:1215, 1881, 2655, 1518, 1681, 881; rpc/documentation/serverchanges.md:76, 88; rpc/regen.sh

api.md names wrong response types (ImportVotingAccountFromSeed, SignMessages), wrong field names (pulic_key, unsigned_transaction, signature, tickets), omits vsp_host and SignedTransaction.unsigned_input_indexes, and lists 'Expected errors: None' for RPCs that can fail. serverchanges.md shows an obsolete protoc command and a dead ../rpcserver link.

## QK-0548 — Negative discover_gap_limit wraps

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:851-854; rpc/documentation/api.md:1230

ImportVotingAccountFromSeed converts a non-zero int32 discover_gap_limit to uint32 without a range check, so -1 becomes 4294967295; api.md documents InvalidArgument.

## QK-0549 — unmined_transactions is empty on reorganization

Spec: [19](specs/19-grpc-wallet-service.md). Source: wallet/notifications.go:318-323; rpc/documentation/api.md:2040-2042; rpc/api.proto:691-695

api.md and the api.proto comment say transactions returned to the mempool by a reorg are included in unmined_transactions; the wallet intentionally leaves the field unset in main-chain notifications, so clients must use unmined_transaction_hashes.

## QK-0550 — Stale SignTransactionRequest comment

Spec: [19](specs/19-grpc-wallet-service.md). Source: rpc/api.proto:560-565; internal/rpc/rpcserver/server.go:1623-1644

The proto comment describes the removed input_indexes field and says the RPC errors when an input cannot be signed; the handler attempts every input and reports failures in unsigned_input_indexes with status OK.

## QK-0551 — Latent nil dereference behind InsufficientBalance tolerance

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:1062-1067, :1105-1110

FundTransaction and UnspentOutputs ignore an InsufficientBalance error from SelectInputs and then dereference the returned input detail unconditionally.

## QK-0552 — Zero-required-signature multisig reported redeemable

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:738-749

ImportScript computes redeemable as multisig && ownAddrs >= requiredSigs with uint16 counters and explicitly does not reject requiredSigs == 0.

## QK-0553 — Misleading enum comment before scProto

Spec: [19](specs/19-grpc-wallet-service.md). Source: internal/rpc/rpcserver/server.go:3646-3697, :2082

The comment block quotes a ScriptClass enum (NON_STANDARD ... TADD) belonging to DecodedTransaction, while scProto's result is also cast to ValidateAddressResponse.ScriptType with CamelCase names.

## QK-0554 — CreateWallet birthday flags are crossed

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2717-2742

The second birthday block tests set_birth_time where set_birth_height was meant. birth_time is validated (must be at least 24h in the past) then discarded; birth_height is honoured only together with set_birth_time; set_birth_height alone writes height 0. Stored value is always 0x01, 32 zero bytes, height BE, then ff ff ff f1 88 6e 09 00 (Go zero time).

## QK-0555 — DecodeRawTransaction never sets commitment_amount

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3612-3615

The commitment amount is assigned only when AmountFromSStxPkScrCommitment returns an error (inverted test), in which case it is 0. The field is always absent for well-formed tickets.

## QK-0556 — Reopened wallet is not rebound to wallet-dependent services

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:81-89; dcrwallet.go:388-394

Loader.onLoaded discards its callbacks after the first load and the gRPC service-start callback is registered once. After CloseWallet then OpenWallet/CreateWallet, WalletService, TicketBuyer, AccountMixer, Network and Voting services still point at the first, closed wallet; only loader RPCs and JSON-RPC see the new one.

## QK-0557 — Service readiness is never revoked

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:303-320, 2518-2528

After CloseWallet the gated services stay ready and fail inside the wallet with database-closed errors instead of FailedPrecondition 'is not ready'.

## QK-0558 — Lock-on-exit of RunTicketBuyer/RunAccountMixer is ineffective

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2542-2557, 2662-2677; ticketbuyer/tb.go:65; wallet/wallet.go:1804-1832

The handler unlocks with a timeout channel, then ticketbuyer.Run unlocks again with a nil timeout, cancelling the first timeout. The deferred lockWallet only feeds a drained channel, so the wallet stays unlocked without a time limit after the RPC ends.

Confirmation (2026-11-19, ADR-0017): run on a test wallet in a scratch copy of dcrwallet at the pin, not kept in the repository. `Unlock` with a timeout channel, `Unlock` with a nil timeout, a pause, then a send on the channel leaves the wallet unlocked; the first unlock and the send alone lock it. Without the pause the result depends on which ready case of the timer goroutine's `select` Go picks (wallet/wallet.go:1823-1829); in the handler the ticket buyer runs between the two. An upstream-report candidate (ADR-0017, S4).

## QK-0559 — CloseWallet stops nothing but the database

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:375-393

UnloadWallet only closes the bbolt handle. Running RpcSync/SpvSync streams, ticket buyers and mixers are not cancelled, the wallet is not locked and its network backend is not cleared, contrary to the comment and api.md.

## QK-0560 — MixSplitLimit dropped for CreateNewWallet

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:259-274

The wallet.Config built in CreateNewWallet omits MixSplitLimit, so a wallet created over gRPC or --create runs with limit 0 until reopened; the other two load paths pass it.

## QK-0561 — Failed creation removes wallet.db without closing it

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:146-150, 236-240

On error after CreateDB the loader calls os.Remove while the bbolt handle is still open and never closes it. Unix leaks the descriptor; Windows behaviour unverified (remove of an open file normally fails).

## QK-0562 — Concurrent OpenWallet can block forever

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:298-302; wallet/internal/bdb/db.go:321

OpenExistingWallet releases the mutex around wallet.OpenDB and does not re-check afterwards; bbolt open has no timeout, so a second concurrent open blocks on the file lock until the first wallet is closed, and is not released by client cancellation.

## QK-0563 — Ticket commitment outputs classed STAKE_SUBMISSION

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3597-3611

Every odd-index output of a ticket is reported with script_class STAKE_SUBMISSION and a single commitment address; the source itself marks this 'Questionable'. JSON-RPC reports sstxcommitment.

## QK-0564 — FetchHeadersNotification differs per syncer and docs are wrong on units

Spec: [20](specs/20-grpc-other-services.md). Source: chain/sync.go:294; spv/sync.go:263-266; rpc/documentation/api.md:2425

RpcSync sends the count of headers newly added in the batch; SpvSync sends the height of the last header. Both send Unix seconds; api.md says nanoseconds.

## QK-0565 — discover_accounts only unlocks the wallet

Spec: [20](specs/20-grpc-other-services.md). Source: chain/sync.go:82; spv/sync.go:144; internal/rpc/rpcserver/server.go:2848-2863

Both syncers decide account discovery from !wallet.Locked() at construction. A wallet already unlocked discovers accounts even with discover_accounts=false. If no rescan is needed, DiscoverAddressesFinished never fires and the wallet stays unlocked until the RPC ends.

## QK-0566 — gRPC-started syncers bypass proxy and most network config

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2865-2872, 3014-3016; p2p/peering.go:169-172; dcrwallet.go:531-600

SpvSync creates a LocalPeer with the default net.Dialer and RpcSync leaves RPCOptions.Dial nil, so --proxy/Tor is bypassed. They also ignore --spvdisablerelaytx, --spvconnect, --rpcconnect, --cafile, dcrd client certs and --noclienttls, and do not retry.

## QK-0567 — Status codes differ from api.md

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2973-2979, 3535-3540; rpc/documentation/api.md:175, 390-407, 2983

Create/Open while loaded is AlreadyExists (doc: FailedPrecondition); RpcSync bad address, bad credentials and unreachable dcrd are all Unknown (doc: InvalidArgument/Unavailable); wrong private passphrase is InvalidArgument; VerifyMessage rejects P2PK; birth_time must be a day in the past, not 'ahead'.

## QK-0568 — SetTSpendPolicy returns wallet errors untranslated

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3439-3442

Unlike SetTreasuryPolicy, the handler returns the raw wallet error, so grpc-go reports Unknown (or Canceled/DeadlineExceeded for context errors) with the raw text.

## QK-0569 — Go map iteration order is observable

Spec: [20](specs/20-grpc-other-services.md). Source: wallet/wallet.go:280, 505, 645-659

SetAgendaChoices iterates the choice map, so with several invalid entries the reported error is random. TSpendPolicies (list form) and TreasuryPolicies return entries in map order.

## QK-0570 — errorCode empty case arms look like fall-through but are not

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:88-118

Bug, IO, Encoding, ScriptFailure, Policy, DoubleSpend and Protocol have empty case bodies; Go does not fall through, so they (and Consensus, Deployment) map to Unknown.

## QK-0571 — Streams withhold headers; send errors ignored

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2883, 2557, 2677

grpc-go sends headers with the first message. RunTicketBuyer/RunAccountMixer never send one, so clients see nothing until the trailers-only terminal status. Sync notification send errors are discarded.

## QK-0572 — api.md, clientusage.md and serverchanges.md are stale

Spec: [20](specs/20-grpc-other-services.md). Source: rpc/documentation/api.md:3, 34-43, 361-386, 2895-2896; rpc/documentation/serverchanges.md:76

api.md omits AccountMixerService from its index and all four treasury/tspend policy RPCs, documents non-existent RpcSync fields spv_connect and syncing_status, and misnames fields. Non-Go client examples present no client certificate and cannot connect. serverchanges.md shows a removed protoc plugin invocation.

## QK-0573 — RunTicketBuyer VSP client cached by URL

Spec: [20](specs/20-grpc-other-services.md). Source: wallet/vspclientloader.go:12-26; internal/rpc/rpcserver/server.go:2596-2613

wallet.VSP returns an existing client for the same URL unchanged, so a later call with a different public key or account policy silently reuses the first. VSP validation runs before the negative-balance check; account and voting_account are never validated.

## QK-0574 — RunAccountMixer validates nothing

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2531-2540

Non-existent accounts and branches other than 0/1 are accepted; failures only appear in the log on each new block.

## QK-0575 — isLoopback edge cases

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2817-2830

Only exact lower-case 'localhost' or a literal loopback IP count; '[::1]' without a port, 'LOCALHOST' and host names resolving to loopback do not, so TLS is attempted for them.

## QK-0576 — GetRawBlock empty request returns genesis

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3813-3827

With no block_hash the handler looks up block_height (default 0) in the main chain; a negative height is representable (sint32) and fails in the lookup.

## QK-0577 — Zero-length vs absent bytes relies on Go protobuf decoding

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3363, 3413, 3814; protobuf@v1.36.11/internal/impl/codec_gen.go:5489-5500

Handlers test request bytes with != nil; this equals a length test only because protobuf-go decodes empty proto3 bytes to nil.

## QK-0578 — Inconsistent loader errors between create paths

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:115, 130, 140, 205, 220, 230

The not-a-directory error has kind Invalid in CreateWatchingOnlyWallet but no kind in CreateNewWallet (InvalidArgument vs Unknown); 'already loaded' and 'file exists' texts differ between entry points.

## QK-0579 — Dead protobuf messages remain in api.proto

Spec: [20](specs/20-grpc-other-services.md). Source: rpc/api.proto:760-788

Ten request/response messages from a removed multi-step loader API (StartConsensusRpc, DiscoverAddresses, FetchMissingCFilters, SubscribeToBlockNotifications, FetchHeaders) are referenced by no RPC but are part of the descriptor.

## QK-0580 — SetTreasuryPolicy comment claims VSP forwarding that gRPC does not do

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:3477-3516; internal/rpc/jsonrpc/methods.go:3924-3928

The handler comment says preferences are also set with a configured VSP; the gRPC code only writes locally. The JSON-RPC handler does forward.

## QK-0581 — Already-synchronizing guard is neither atomic nor permanent

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2843-2846, :2993-2996; chain/sync.go:610-611; spv/sync.go:396-397; dcrwallet.go:531-600

RpcSync/SpvSync test wallet.NetworkBackend() but the backend is set by the syncer only once connected and cleared on return. Two sync RPCs issued close together both pass; the first to exit clears the backend while the other runs; with the main-package loop active the guard is open during its 5 s retry sleeps.

## QK-0582 — Loader doc comments disagree with code

Spec: [20](specs/20-grpc-other-services.md). Source: internal/loader/loader.go:79-80, :91-93, :195-197, :284-287, :371-374; internal/loader/doc.go

onLoaded claims to prevent further loads (it only drops callbacks); OpenExistingWallet documents a non-existent canConsolePrompt parameter; UnloadWallet says it stops the wallet and names a non-existent LoadExistingWallet; RunAfterLoad claims single-goroutine ordered execution but runs late registrations immediately on the caller's goroutine outside the mutex; doc.go claims the package manages services like the ticket buyer.

## QK-0583 — Explicit codes.Unknown bypasses translateError

Spec: [20](specs/20-grpc-other-services.md). Source: internal/rpc/rpcserver/server.go:2562, :2682, :2978

RunAccountMixer, RunTicketBuyer and RpcSync build Unknown statuses directly with a handler prefix, so wallet error kinds inside the wrapped error (Locked, Passphrase, NoPeers, Invalid) are never mapped to their usual gRPC codes for these three RPCs.

## QK-0584 — serviceName slices without checking for a missing slash

Spec: [20](specs/20-grpc-other-services.md). Source: rpcserver.go:399-404; grpc@v1.83.2/server.go:1787, :1830

method[:strings.IndexRune(method, '/')] would panic on -1; unreachable only because grpc-go rejects such paths first with Unimplemented 'malformed method name'. A Rust interceptor on raw paths needs its own guard and the same status.

## QK-0585 — api.md calls itself authoritative but diverges further

Spec: [20](specs/20-grpc-other-services.md). Source: rpc/documentation/api.md:16-17, :122, :273, :349-351, :2792, :2827, :2959-2962, :2994-2997, :3068-3070

Beyond the existing Q14/Q20 lists: WalletExists documented as never failing, ticket buyer/mixer documented with a 'Wallet has not been loaded' error whose real text is the interceptor's 'service ... is not ready', incomplete error lists for SetVoteChoices, VerifyMessage, GetRawBlock and RescanPoint, and a loopback definition narrower than isLoopback.

## QK-0586 — No --lifetimeevents in dcrwallet

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:164-168; ipc.go:116-203

The wallet has only --pipetx, --piperx, --rpclistenerevents and --issueclientcert. There is no lifetime-event message; the listener events are the only readiness signal a parent gets. The task brief's mention of --lifetimeevents applies to dcrd only.

## QK-0587 — Config file located under the unexpanded --appdata

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:423-426 vs config.go:453

When --appdata is given without --configfile, the config path is Join(appdata as typed, dcrwallet.conf) with no ~ or $VAR expansion, while every other path uses the expanded directory.

## QK-0588 — Command-line list options replace config-file lists

Spec: [21](specs/21-config-cli-lifecycle.md). Source: go-flags@v1.5.0/option.go:245-251; go-flags@v1.5.0/parser.go:210-213

go-flags clears a slice option on its first set in each parse pass, so --rpclisten/--grpclisten/--spvconnect/--profile on the command line discard the file's values instead of appending.

## QK-0589 — Values starting with a double quote are Go-unquoted

Spec: [21](specs/21-config-cli-lifecycle.md). Source: go-flags@v1.5.0/ini.go:448-464; go-flags@v1.5.0/parser.go:542-547

In both dcrwallet.conf and argv a value beginning with " is run through strconv.Unquote; a password like "abc is a syntax error and escapes are interpreted.

## QK-0590 — INI sections applied in random order

Spec: [21](specs/21-config-cli-lifecycle.md). Source: go-flags@v1.5.0/ini.go:508

go-flags iterates a Go map of sections; the outcome is random only when one option is set in two sections or two sections both contain errors. Port should use file order (dcroxide made the same choice).

## QK-0591 — Booleans cannot be disabled from the command line

Spec: [21](specs/21-config-cli-lifecycle.md). Source: go-flags@v1.5.0/parser.go:522-526

--flag=false is rejected ('bool flag `--x' cannot have an argument') and there is no negated form, so a boolean set in the config file can only be turned off by editing the file.

## QK-0592 — Cancelled --create exits 0 and may leave the terminal without echo

Spec: [21](specs/21-config-cli-lifecycle.md). Source: walletsetup.go:214-221; dcrwallet.go:52-54; x/term@v0.46.0/term_unix.go:74-91

Ctrl-C during the creation prompts prints 'Unable to create wallet: context canceled' and exits with status 0 because main treats context.Canceled as success; the abandoned prompt goroutine may be inside term.ReadPassword, whose terminal restore only runs on return (derived from code, not run).

## QK-0593 — --createwatchingonly cannot be interrupted while prompting

Spec: [21](specs/21-config-cli-lifecycle.md). Source: walletsetup.go:328-341; signal.go:47-71

Its prompts run on the main goroutine without watching the context; SIGINT is consumed by shutdownListener, which only logs.

## QK-0594 — --createtemp misuse exits 0

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:577-589

Missing explicit --appdata or missing --simnet prints a message to stderr and calls os.Exit(0).

## QK-0595 — Prompt loops spin forever at EOF on non-terminal stdin

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/prompt/prompt.go:133-145; internal/prompt/prompt.go:312-363

PassPrompt treats EOF as an empty passphrase and re-prompts endlessly; the existing-seed loop does the same.

## QK-0596 — Existing-seed prompt swallows subsequent piped answers

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/prompt/prompt.go:316-335; walletsetup.go:160-212

Seed entry reads through a new bufio.Scanner layered on the shared reader; bytes the scanner buffered past the seed are lost, so with fully piped stdin the birthday and account-import prompts hit EOF and take defaults. Depends on OS read chunking.

## QK-0597 — Answering 'no' to public encryption ignores --walletpass

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/prompt/prompt.go:202-212

PublicPass returns the default 'public' when the user declines, even if a different --walletpass is configured.

## QK-0598 — Partial wallet creation is not rolled back

Spec: [21](specs/21-config-cli-lifecycle.md). Source: walletsetup.go:229-262

After loader.CreateNewWallet succeeds, a failure in the SLIP0044 upgrade, xpub account import (e.g. reserved name) or birthday write returns an error but leaves wallet.db, so a retry fails with 'already exists'.

## QK-0599 — --logsize units and edge cases

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:500-534; logrotate@v1.0.0/rotator/rotator.go:75,132-146

A bare number is invalid; K/M/G produce KiB but the rotator multiplies by 1000 (10M = 10,240,000 bytes); '0K' rotates after every line; error text ends with a trailing space; not validated under --nofilelogging.

## QK-0600 — Missing default config file warns on every start

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:429-437,553-565

A missing (or unreadable, or directory) default dcrwallet.conf is only a WRN log line; it is fatal only when --configfile was given explicitly.

## QK-0601 — --debuglevel applies partially on error

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:294-319; slog@v1.2.0/log.go:110-129

Subsystem=level pairs are applied as they are validated; a later invalid pair leaves earlier ones in effect. Extra '=' fields are ignored. 'off' and 3-letter level names are accepted though undocumented.

## QK-0602 — Solver probe passes for a solver that exited

Spec: [21](specs/21-config-cli-lifecycle.md). Source: testsolver.go:18-36; cspp/v2@v2.4.0/solverrpc/rpc.go:83-162

testStartedSolverWorks fails only on io.ErrUnexpectedEOF or rpc.ErrShutdown, but solverrpc substitutes ErrSolverProcessExited once it sees the child exit, so the check is timing-dependent; StartSolver's first result is cached (sync.Once).

## QK-0603 — Dead code

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:357,730; internal/cfgutil/address.go:15-59; internal/prompt/prompt.go:29-72; walletsetup.go:38-39

cfg.lookup (Tor lookup) is assigned and never read; cfgutil.AddressFlag, prompt.ProvideSeed, prompt.ProvidePrivPassphrase and the testnet2 branch of networkDir are unused.

## QK-0604 — Localhost-only checks are textual

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:797-815,912-953

--noclienttls/--noservertls accept only the literal hosts localhost, 127.0.0.1, ::1 (not 127.0.0.2, not an empty host); the shared-listener check compares normalised strings so localhost:9110 vs 127.0.0.1:9110 is not detected.

## QK-0605 — --rpclisten=[::1] rejected

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/cfgutil/normalization.go:12-27

NormalizeAddress returns 'missing port in address' for a bracketed IPv6 literal without a port, while '::1' and '[::1]:9110' work.

## QK-0606 — --noinitialload silently ignores many options

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:194,417

--pass, --promptpass, --promptpublicpass, --enableticketbuyer, --mixchange, VSP options, --spv, --offline and dcrd connection settings have no effect at startup because the whole load/sync block is skipped.

## QK-0607 — Sync loop nil-return behaviour

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:544-547,586-598

rpcSyncLoop re-runs the syncer immediately with no delay or log if Run returns nil; spvLoop stops syncing permanently if Run returns nil.

## QK-0608 — dcrd CA and client cert read once

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:563-564,602-636

readCAFile and readClientCertKey run before the reconnect loop, so certificates created after wallet start are not picked up until restart.

## QK-0609 — loader.CreateNewWallet omits MixSplitLimit

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/loader/loader.go:259-274

The wallet.Config built for a newly created wallet leaves MixSplitLimit at 0, unlike OpenExistingWallet and CreateWatchingOnlyWallet.

## QK-0610 — Loader callbacks fire once and under the mutex

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/loader/loader.go:81-104,299-302

onLoaded runs queued callbacks while holding the loader mutex and then discards them; a wallet reloaded over gRPC after unload triggers no callbacks. OpenExistingWallet also drops the mutex around OpenDB without re-checking state.

## QK-0611 — --issueclientcert without --pipetx

Spec: [21](specs/21-config-cli-lifecycle.md). Source: rpcserver.go:291-308; dcrwallet.go:101-105

An ephemeral client CA is generated and trusted, but the client key/cert message is drained and lost.

## QK-0612 — gRPC listener events are unordered

Spec: [21](specs/21-config-cli-lifecycle.md). Source: rpcserver.go:338-346; config.go:870-891

Each grpclistener message is sent from its listener's goroutine; order among them and relative to jsonrpclistener messages is nondeterministic. Default listener set order follows net.LookupHost('localhost').

## QK-0613 — Amount parsing leniency

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/cfgutil/amount.go:32-44; dcrd/dcrutil/v4@v4.0.3/amount.go:61-91

AmountFlag accepts negatives, inf/nan spellings (rejected after parse), hex floats; --txfee=-1 passes loadConfig; float-to-int64 overflow is platform-defined in Go.

## QK-0614 — --circuitlimit cast to uint32

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:703; go-socks@v1.1.0/socks/pool.go:39-45

Negative values wrap; 0 makes every proxied dial fail with 'maximum number of connections reached'.

## QK-0615 — Go runtime text in user-visible output

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:410-414; dcrwallet.go:89-90,107-157; slog@v1.2.0/log.go:72-88; go-flags@v1.5.0/parser.go:220-234

-V output and the first log line contain runtime.Version() and GOOS/GOARCH; --profile/--cpuprofile/--memprofile produce Go pprof data; LOGFLAGS=longfile prints Go source positions; GO_FLAGS_COMPLETION turns the process into a completion helper.

## QK-0616 — sample-dcrwallet.conf disagrees with the code

Spec: [21](specs/21-config-cli-lifecycle.md). Source: sample-dcrwallet.conf:27-28,65-67,114,175; config.go:155,363

Documents a non-existent 'legacyrpclisten' key (fatal if uncommented), shows tlscurve=P-256 while the default is Ed25519, names the testnet directory 'testnet' (actual: testnet3), and claims a proxy disables RPC listening (not implemented).

## QK-0617 — --createwatchingonly works without --create

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:631,649-653; docs/offline_wallets.md:12-14

Either flag triggers creation and watching-only wins when both are given; docs/offline_wallets.md documents '--create --createwatchingonly'.

## QK-0618 — Positional arguments silently ignored

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:81

loadConfig returns remaining args and run discards them; 'dcrwallet foo' starts normally.

## QK-0619 — Imported xpub accounts are dropped when stdin ends without a final 'no'

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/prompt/prompt.go:419-422, walletsetup.go:207-212

prompt.ImportedAccounts returns (nil, nil, err) on every read error and createWallet converts io.EOF to success, so accounts already accepted (and announced with 'Importing account ...') are not imported.

## QK-0620 — Startup passphrase prompts lose piped read-ahead

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:451-464

passPrompt builds a new bufio.Reader over stdin for every prompt; with non-terminal stdin the first reader can swallow the next prompt's line, leaving the following prompt at EOF (where it spins).

## QK-0621 — localhost listener accepted by config, unbindable at runtime

Spec: [21](specs/21-config-cli-lifecycle.md). Source: config.go:797-801,943; rpcserver.go:484-487

loadConfig normalises and whitelists the host name 'localhost', but makeListeners skips any non-IP-literal host with a warning; a sole rpclisten=localhost yields 'failed to create listeners for JSON-RPC server'.

## QK-0622 — Shutdown during wallet open

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:207-230; internal/loader/loader.go:291-342

run returns on cancellation while the open goroutine continues; the deferred UnloadWallet either blocks on the loader mutex until wallet.Open finishes, or (in the OpenDB window where the mutex is released) returns Invalid silently and main returns with the open still in flight.

## QK-0623 — --mixing requirements are not enforced at config time

Spec: [21](specs/21-config-cli-lifecycle.md). Source: dcrwallet.go:326-338; config.go:760-782

Neither --mixedaccount nor --changeaccount is required by loadConfig despite the help text; the only enforcement is an account lookup of the empty name ('mixedaccount: account "" does not exist') when the ticket buyer or change mixer starts.

## QK-0624 — grpc-go fatal log records exit the process without cleanup

Spec: [21](specs/21-config-cli-lifecycle.md). Source: internal/rpc/rpcserver/log.go:56-81

The grpclog adapter maps Fatal/Fatalf/Fatalln to a CRT log line followed by os.Exit(1); the log rotator is not closed and no deferred shutdown runs. All other library levels are emitted at INF.

## QK-0625 — Error separator is set by package main, not the library

Spec: [22](specs/22-aux-packages-tools.md). Source: errors/errors.go:27; dcrwallet.go:36-39

errors.Separator defaults to ":\n\t" (multi-line); the daemon overrides it to ":: " in init. Tests, tools and library users therefore see different renderings from RPC clients. A port needs a process-wide setting with the daemon value ":: " and the multi-line form for ported tests.

Disposition: reproduced. `purse-errors` keeps one process-wide separator, defaulting to the multi-line form; `render` takes one explicitly. Confirmed against the oracle under both separators.

## QK-0626 — E() kind promotion leaks from discarded errors

Spec: [22](specs/22-aux-packages-tools.md). Source: errors/errors.go:202-207; errors/errors_test.go:72-81

An *Error argument copies its Kind into the new error immediately; if a later string/error argument replaces Err, the kind stays (E(E(Invalid,"abc"),"def") = {Invalid,"def"}). With two *Error arguments the first one's kind wins. Pinned by an upstream test.

## QK-0627 — E() ignores unknown argument types including nil error

Spec: [22](specs/22-aux-packages-tools.md). Source: errors/errors.go:194-211

E(op, err) with err == nil returns a non-nil *Error that renders as the Op alone; unknown-typed args are silently dropped. A port must not convert this to 'returns nil/None'.

## QK-0628 — errors.match and E can panic on edge inputs

Spec: [22](specs/22-aux-packages-tools.md). Source: errors/errors.go:204-205,376,385

match() calls Error() on a nil interface when the template has a non-*Error Err and the candidate's Err is nil (e.g. Is(E(Op("x"),Invalid), E("text"))), and uses interface equality that panics on uncomparable dynamic types; E((*Error)(nil)) dereferences nil. None occur at the pin; a Rust port should return false and record the divergence.

Disposition: diverges, as the standing rule on Go panics requires, but not by returning false outright: the `*Error` level at which Go's `match` would panic does not match and the walk continues, so `is` can be true where Go panics (for example when a later member of a join matches). The differential excludes exactly those queries; unit tests pin the Rust result. A typed-nil `*Error` cannot be constructed.

## QK-0629 — RPC error code comes from the outermost classified kind

Spec: [22](specs/22-aux-packages-tools.md). Source: errors/errors.go:295-323; internal/rpc/jsonrpc/errors.go:27-44

errors.As(err,&kind) stops at the first *Error with a non-Other Kind walking outward-in; leaf *Errors unwrap to their Kind value. An intermediate caller that sets its own kind therefore overrides the inner classification for JSON-RPC/gRPC code mapping.

## QK-0630 — Argon2 thread count truncates to 0 on machines with >=256 CPUs

Spec: [22](specs/22-aux-packages-tools.md). Source: kdf/kdf.go:31,35,56-65; x/crypto@v0.57.0/argon2/argon2.go:106-111

NewArgon2idParams uses uint8(min(NumCPU,256)); 256 becomes 0 and DeriveKey then panics with 'argon2: parallelism degree too low'. UnmarshalBinary also accepts any 25 bytes without range checks, so a corrupted record panics at unlock.

For the address manager (2026-11-22): confirmed by the oracle. `argon2_parameters_record_the_processor_count` in `crates/purse-udb/tests/oracle.rs` runs `SetAccountPassphrase` and `ImportVotingAccount` with `setup.ncpu` at 1, 3, 255, 256 and 300: the stored thread count is the processor count up to 255, as Go stores it (compared unmasked, since the masked profile masks `kdfthreads`), and at 256 or more Go stores 0 and its Argon2id panics (`oprunner` records kind `Panic`; the transaction rolls back). Disposition there: not reproduced (ADR-0012 Rules 2(a) and 9(b)): `purse_udb::Manager` takes the processor count from `purse_snacl::num_cpu` (or `Manager::with_num_cpu`), which was `available_parallelism` and, unlike Go's `runtime.NumCPU`, also honoured a cgroup CPU quota, so it could be lower than Go's in a container with one (*since 2026-11-22, counted as Go counts it on Linux and Android, the affinity mask without the quota, by the project owner's decision; what still differs on other systems is in PARITY.md, `purse-udb`*), truncates it as Go does, and returns Argon2id's refusal (kind `Other`, `argon2: parallelism degree too low`) from `set_account_passphrase` and `import_voting_account`, writing nothing; `unlock_account` returns the same refusal for stored parameters with 0 threads or 0 rounds, which only a corrupt or foreign row holds (PARITY.md, `purse-udb`).

## QK-0631 — lru capacity is limit+1 and Map.Add keeps stale values

Spec: [22](specs/22-aux-packages-tools.md). Source: lru/cache.go:48; lru/map.go:46-53,94-101

Eviction is tested with len > limit before inserting, so the structure holds limit+1 entries; Map.Add on an existing key only promotes it and does not store the new value; Map.Contains doc says it modifies priority but it does not. Not interchangeable with dcrd container/lru (dcroxide-containers).

## QK-0632 — Mnemonic input split on ASCII space only; one word means hex

Spec: [22](specs/22-aux-packages-tools.md). Source: walletseed/seed.go:73-82

DecodeUserInput splits on ' ' only, so newline/tab separated mnemonics fail (hex error or 'word a\nb is not in the PGP word list'); a single-word input is always parsed as hex. gRPC DecodeSeed callers get this raw behaviour; the interactive prompt joins lines first.

Disposition: reproduced. Confirmed against the oracle, including the consequence that an unknown-word error can quote a whole run of newline- or tab-separated seed words (see QK-0729).

## QK-0633 — Mnemonic case folding uses Go simple Unicode lowercasing

Spec: [22](specs/22-aux-packages-tools.md). Source: pgpwordlist/pgpwordlist.go:46; go1.27.4/src/strings/strings.go ToLower

strings.ToLower maps U+212A (Kelvin sign) to 'k' and U+0130 to 'i', so e.g. 'İstanbul' matches. Rust str::to_lowercase maps U+0130 to two code points and would reject it.

## QK-0634 — Seed-length error carries different kinds

Spec: [22](specs/22-aux-packages-tools.md). Source: walletseed/seed.go:23-28,98-100; internal/prompt/prompt.go:271; internal/rpc/rpcserver/server.go:3177-3197

GenerateRandomSeed wraps ErrInvalidSeedLen as Invalid, DecodeUserInput as Encoding; the 'size >= 255' check in GenerateRandomSeed is dead code. The daemon itself never calls GenerateRandomSeed (prompt, simnet setup and gRPC generate seeds directly).

## QK-0635 — cmd/movefunds panics at the pin

Spec: [22](specs/22-aux-packages-tools.md). Source: cmd/movefunds/main.go:173,189,223-224; wallet/txauthor/author.go:97

It passes a nil ChangeSource to txauthor.NewUnsignedTransaction, which calls fetchChange.ScriptSize() unconditionally (nil-pointer panic, exit 2). Also: handled errors print without newline and exit 0; config 'txfee' is converted as DCR (sample value = 10,000,000 DCR); sign.sh's 'scriptpubkey' carries the empty signature script.

## QK-0636 — cmd/sweepaccount cannot work at the pin

Spec: [22](specs/22-aux-packages-tools.md). Source: cmd/sweepaccount/main.go:189,231,322,420,446,452; gorilla/websocket@v1.5.1/client.go:173-185

(a) wsrpc.Dial is given 'host:port' with no wss:// scheme or /ws path, which gorilla rejects; (b) signrawtransaction is sent a *wire.MsgTx (JSON object, no marshaller) instead of hex; (c) redeemScriptSizes is never filled so the fee is computed for a 51-byte tx (510 atoms at default rate) regardless of inputs. Also summary noun chosen by error count, skipped groups counted as published, TxOut[0] panic when change is dust. The wallet's own sweepaccount RPC supersedes it.

## QK-0637 — repaircfilters latent bugs and doc drift

Spec: [22](specs/22-aux-packages-tools.md). Source: cmd/repaircfilters/main.go:94-104,193-195,204-211; cmd/repaircfilters/README.md:25,33

Read-error check tests 'err' instead of 'ioErr' (non-EOF read errors ignored, can spin); uint16 arithmetic overflows for record lengths 65534/65535; README shows '-p' but the flag is '-P' and says 'Requires go 1.13'; --cafile alone is insufficient when the default cert is missing because the --connect default was cleared; -h exits with status 1; empty file prints 'Height: -1'.

## QK-0638 — treasurykey WIF checksum is single BLAKE-256

Spec: [22](specs/22-aux-packages-tools.md). Source: dcrutil/v4@v4.0.3/wif.go:94-95,178-179; cmd/treasurykey/treasurykey.go:21-22,59-63

dcrutil's WIF doc comment says double SHA-256 but the code uses chainhash.HashB (one BLAKE-256). The 'one flag' error goes to stdout while usage goes to stderr; signature type byte is 2 (Schnorr secp256k1).

## QK-0639 — Typed Go client has drifted from the server

Spec: [22](specs/22-aux-packages-tools.md). Source: rpc/client/dcrwallet/methods.go:258-287,492,505,516,694; internal/rpc/jsonrpc/methods.go:85-200; rpc/jsonrpc/types/methods.go:666-673

ListReceivedByAccount* call 'listreceivedbyacccount' (three c's) and AddTicket calls 'addticket'; neither is in the server handler table. PurchaseTicket sends a bool and a number where the server expects comment (string) and dontsigntx (bool). GetRawChangeAddress has an unused parameter.

## QK-0640 — version ignores vcs.modified and only truncates git revisions

Spec: [22](specs/22-aux-packages-tools.md). Source: version/version.go:40-67; README.md:100

BuildMetadata comes from Go build info (first 9 chars of vcs.revision for git); dirty trees report the clean revision; 'go install pkg@version' builds have no build metadata. README still tells users to install the latest release from the v4 module path.

## QK-0641 — Tooling/documentation drift on Go versions

Spec: [22](specs/22-aux-packages-tools.md). Source: flake.nix:21; go.mod:3; README.md:77; debug.go:13-15; rpc/rpc_example/main.go:19

flake.nix provides go_1_25 while go.mod requires go 1.26.0 and README/CI say 1.26 or 1.27; debug.go pins GODEBUG defaults to go1.25 under a go1.25 build tag; rpc_example targets port 9113 which is not a dcrwallet default.

## QK-0642 — assets.Path, errors.WithStack/Stacks and lru.Map are dead code

Spec: [22](specs/22-aux-packages-tools.md). Source: assets/assets.go:10-25; errors/errors.go:241-245,390-400; lru/map.go

None has a caller in the module at the pin; assets.Path only works on the build host without -trimpath; WithStack stores Go-runtime-specific debug.Stack() bytes.

## QK-0643 — version.String comments say invalid strings are not appended; code strips invalid characters and appends the rest

Spec: [22](specs/22-aux-packages-tools.md). Source: version/version.go:75-91,100-113

PreRelease 'rc_1' renders as 2.2.0-rc1; the part is omitted only when nothing survives normalization. Added as Q37.

## QK-0644 — Help text of the flag-based tools depends on file system state

Spec: [22](specs/22-aux-packages-tools.md). Source: cmd/sweepaccount/main.go:113-118; go-flags@v1.5.0/option.go:507-540

The --connect and --cafile defaults are cleared before parsing when the default certificate is missing, and go-flags shows a default only for non-zero struct values at parse time. Added as Q39.

## QK-0645 — sweepaccount accepts --feerate NaN at start-up

Spec: [22](specs/22-aux-packages-tools.md). Source: cmd/sweepaccount/main.go:152-157,376-379

Both range checks are float comparisons that NaN passes; the failure ('invalid fee rate') appears only after the passphrase prompt.

## QK-0646 — Typed client LockUnspent never sends null

Spec: [22](specs/22-aux-packages-tools.md). Source: rpc/client/dcrwallet/methods.go:129-156

The outputs slice is allocated with make, so nil ops becomes [] and LockUnspent(true, nil) is the documented unlock-all request.

## QK-0647 — Server behaviours asserted only in typed-client doc comments

Spec: [22](specs/22-aux-packages-tools.md). Source: rpc/client/dcrwallet/methods.go:129-145,557-590,899-901

Several JSON-RPC semantics (lockunspent persistence, walletpassphrase timeout 0, lockaccount error code, accountunlocked field presence) are stated in comments and need confirmation by the JSON-RPC spec. Added as Q38.

## QK-0648 — CI never runs TestManager

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: run_tests.sh:9; wallet/udb/addressmanager_test.go:1212-1214

run_tests.sh passes -short and TestManager skips under it, so the API checks on a reopened non-watching address manager run nowhere in upstream CI.

## QK-0649 — 1,163 test lines are dead code

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/txquery_test.go:6; wallet/udb/txexample_test.go:6; wallet/walletdb/example_test.go:7

Three test files are excluded by build tags and written against APIs that no longer exist (s.InsertTx, testStore(), db.Namespace). They are useful only as a list of query cases to regenerate.

## QK-0650 — TestCoinbases never checks the spendable balance

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/tx_test.go:416-424

The second assertion repeats the immature-coinbase condition instead of comparing bal.Spendable, so every spendable value in the test's tables is unverified upstream. The port should assert both and take spendable values from the oracle.

Taken from the oracle (2026-11-26): the hand-written operation script `crates/purse-udb/tests/data/opscripts/38-upstream-tx-tests.json` replays the test's steps on testnet3 through dcrwallet's udb and the Rust runner, and Go returns, at blocks 1, 7, 13 and 16, 5,000,000,000 atoms immature and 0 spendable; at block 17, 0 and 5,000,000,000; after the spend in block 17, 0 and 3,000,000,000; after rolling back block 17, 3,000,000,000 and 0; after rolling back block 1, 0 and 0. These are the port's values (`crates/purse-udb/tests/txstore.rs`, `coinbases`), and `crates/purse-udb/tests/guards.rs`, `the_coinbase_port_asserts_gos_balances`, holds them to Go's frozen records.

## QK-0651 — v24.db.gz fixture is unused

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/upgrades_test.go:24-38

No entry of dbUpgradeTests names the version-24 fixture; upgrade steps 12->13 through 25->26 are observed only as not failing on the older fixtures.

## QK-0652 — Fixtures cross networks and are not reproducible

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/testdata/v1.db.go:32,53; wallet/udb/upgrades_test.go:75

Six fixtures were created with testnet2 parameters from a random seed and are upgraded by the test with testnet3 parameters. All contain random salts and nonces.

## QK-0653 — Generator v7.go does not compile as written

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/testdata/v7.go:11-31,133,154,160,178

It calls errors.Errorf at four places without importing any errors package; all generators import long-gone module paths and are documentation only.

## QK-0654 — txauthor test outputs carry 36-byte scripts

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/txauthor/author_test.go:34

p2pkhOutputs allocates txsizes.P2PKHOutputSize (36) bytes as the script, not 25. Expectations are self-consistent because they are computed from the same outputs, but a port that substitutes real 25-byte P2PKH scripts gets different fees.

`crates/purse-txauthor/tests/upstream_author.rs` ports the test with the same 36-byte scripts, and its 13 cases pass.

## QK-0655 — A failed Unlock locks an unlocked wallet

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/locking_test.go:61-85

Passing a wrong passphrase to Unlock while the wallet is unlocked returns kind Passphrase and leaves the wallet locked.

## QK-0656 — Ticket maturity is one block later than coinbase maturity

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/wallet.go:4422-4447; wallet/wallet_test.go:58

coinbaseMatured uses tip-tx+1 > maturity while ticketMatured and ticketExpired use tip-tx > maturity, documented as mirroring a dcrd off-by-one.

## QK-0657 — Known address-buffer off-by-one after coin-type upgrade is avoided, not tested

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/discovery_test.go:20-33

TestDiscoveryCursorPos sets DisableCoinTypeUpgrades because the buffers record off-by-ones after the upgrade; the upgrade call is commented out. Behaviour after a SLIP0044 upgrade is untested and admitted to be off.

## QK-0658 — snacl tests depend on source order

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/internal/snacl/snacl_test.go:14-20

Ten tests share package-level variables set by earlier tests; no fixed ciphertext or marshalled-parameter vector exists because salts and nonces are random.

## QK-0659 — Cursor deletion during iteration is untested

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/walletdb/interface_test.go:99-101,202-205

testCursorDelete exists in the walletdb conformance suite but is skipped with a reference to a bolt defect.

## QK-0660 — Seed generation bypasses the wallet's randomness package

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:15,630; wallet/wallet.go:5298; walletsetup.go:278; internal/prompt/prompt.go:271; walletseed/seed.go:29

hdkeychain.GenerateSeed reads the standard crypto/rand directly, so a seeded replacement of dcrd/crypto/rand does not make seed generation deterministic; four callers. Deterministic scenarios must always supply the seed.

## QK-0661 — Upstream random stream XORs into the caller's buffer

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: dcrd/crypto/rand@v1.0.1/prng.go:85-110

crypto/rand Read does XORKeyStream(s, s); a replacement stream that overwrote the buffer would differ for any caller passing a non-zero buffer.

## QK-0662 — chaingen output differs on every run

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: dcrd/blockchain/v5@v5.1.1/chaingen/generator.go:564,3167-3170

Block one takes its timestamp from time.Now() and coinbases carry a random extra nonce, so TestReorg and TestSetBirthStateAndScan assert relations only. Chain fixtures must be generated once and frozen.

## QK-0663 — Re-importing the same account key is allowed until an address is indexed

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/addressmanager_test.go:627-647,673-678

TestImportAccount imports the same tprv twice under different names successfully; Exist is returned only after SyncAccountToAddrIndex on the first copy.

## QK-0664 — Watching-only expectations in test helpers are never reached

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/addressmanager_test.go:768-781,818-828,1100-1107

testNewAccount returns early unless create is set and no caller sets create with watchingOnly; testChangePassphrase's watching-only branches have no caller. RenameAccount is the write that is shown to succeed on a watching-only manager.

## QK-0665 — Upgrade test reads version-5 account rows from a version-26 database

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/upgrades_test.go:215-218

verifyV5Upgrade calls fetchDBAccount(ns, acct, 5) after the full upgrade and expects last-used/last-returned fields there.

## QK-0666 — Release tag families disagree on DB version

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: local tags of the dcrwallet repository, wallet/udb/upgrades.go at each tag

Tag v1.7.0 reports DB version 22 while release-v1.7.0 reports 25; only the release- family was used for the historical version table.

## QK-0667 — dcrdtest harness defaults to dcrd v1.8.0

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: dcrtest/dcrdtest@v1.0.1-0.20240404170936-a2529e936df1/go.mod:8; chain/sync.go:33

Used without SetPathToDCRD it builds and starts a node far older than the JSON-RPC API 8.3.0 the wallet at the pin requires.

## QK-0668 — Tests write into the package directory and mutate shared config

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/common_test.go:70-97; wallet/setup_test.go:47

bdb, walletdb and udb tests create database files by relative name; testWallet stores the opened DB handle in the package-level basicWalletConfig, leaving a closed handle in the global between tests.

## QK-0669 — chaingen proof-of-work race

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: dcrd/blockchain/v5@v5.1.1/chaingen/generator.go:2068-2085

The nonce range is split across runtime.NumCPU() goroutines and the first reported solution is used, so block hashes depend on core count and scheduling even with a seeded random stream and fixed clock.

## QK-0670 — Malformed P2SH script in reorg test helper

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/reorg_test.go:43-58

chaingenPrevScripter returns OP_HASH160, 20 hash bytes, OP_EQUAL (22 bytes) with no 0x14 push opcode, although described as the chaingen OP_TRUE p2sh script.

## QK-0671 — Zero received time in store tests and fixtures

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/tx_test.go:37; wallet/udb/txdb.go:524; wallet/udb/testdata/v7.go:36,136

NewTxRecordFromMsgTx is called with time.Time{} in udb tests and with a zero epoch in the v5, v7, v11 generators; the current writer stores uint64(Received.Unix()) = 0xFFFFFFF1886E0900.

## QK-0672 — Synthetic block hashes in v5 and v7 fixtures

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/testdata/v5.db.go:127-135; wallet/udb/testdata/v7.go:111

Headers are inserted under chainhash.Hash{31: byte(height)} rather than their real hash, and PrevBlock chains through those invented hashes.

## QK-0673 — Create on an existing file opens it

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/internal/bdb/db.go:316-323; wallet/setup_test.go:29-34

bdb openDB checks existence only for Open; Create calls bolt.Open on whatever is there, and all test helpers pre-create an empty temp file before calling walletdb.Create.

## QK-0674 — Conformance suite copies have drifted

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/walletdb/interface_test.go:59,167,198; wallet/internal/bdb/interface_test.go:14

Only the walletdb copy re-puts keys before nested-bucket checks and compares with reflect.DeepEqual (so an absent key must read as nil); the bdb copy uses bytes.Equal and carries a 'Test must be updated for API changes' note.

## QK-0675 — Mis-named 'ok watching only' import cases

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: wallet/udb/addressmanager_test.go:495-499,532,662

The watchingOnly flag in TestImportVotingAccount/TestImportAccount only reaches the test context; the manager is an ordinary one and is even unlocked in TestImportAccount.

## QK-0676 — Client certificate issued to the authority's own key

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: x509_test.go:67-77,134-144

TestClientCert and TestUntrustedClientCert pass the same public key to generateAuthority and createSignedClientCert; a client key distinct from the CA key is never tested.

## QK-0677 — Usage test never checks its handler set

Spec: [23](specs/23-upstream-tests-oracle-plan.md). Source: internal/rpc/jsonrpc/rpchelp_test.go:65-67,91-110

TestRPCMethodUsageGeneration builds serverMethods() and deletes entries but never reports leftovers; both help tests stop comparing after the first mismatch.

## QK-0678 — Two go.mod requirements are not in the binary

Spec: [24](specs/24-reuse-dcroxide.md). Source: rpc/rpc_example/main.go:15; wallet/reorg_test.go:12

rpcclient/v8 is imported only by a standalone example program and blockchain/v5 only by one test (chaingen). Neither needs a Rust counterpart; the reorg test chains should be regenerated by a Go tool and stored as vectors.

## QK-0679 — dcroxide's mainnet seeder list has one more host than chaincfg v3.3.0

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-chaincfg/src/mainnet.rs:286-291; p2p/peering.go:348

dcroxide-chaincfg carries four mainnet seeders (one added by a later dcrd commit); dcrwallet's pin has three. A wallet built on dcroxide-chaincfg queries one more seeder than dcrwallet at the pin, a network-visible difference to reproduce or accept.

## QK-0680 — WIF checksum is a single BLAKE-256

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:93-94,129,178

Addresses and extended keys use a double BLAKE-256 checksum; WIF uses chainhash.HashB once. dcroxide_base58::check_encode therefore cannot produce a WIF; the 39 bytes must be built by hand and passed to plain encode. The Go doc comment wrongly says 'double SHA256'.

## QK-0681 — Extended key kind comes from the key data byte, not the version

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:574-612; dcr-rs:src/hd.rs:480-485

NewKeyFromString treats a key as private iff keyData[0]==0x00 whatever the version bytes say, and re-serializes with the version matching the data. dcr-rs rejects such strings instead.

## QK-0682 — secp256k1.PrivKeyFromBytes never fails; dcroxide rejects

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrec/secp256k1/v4@v4.4.1/privkey.go:27-46; dcroxide:crates/dcroxide-dcrec/src/secp256k1.rs:353; dcroxide:crates/dcroxide-txscript/src/sign.rs:92-99

Go reduces any input modulo the group order and accepts zero, so DecodeWIF and importprivkey accept out-of-range keys. dcroxide's PrivateKey::from_bytes returns None and sign returns 'invalid privkey' for zero or >= N. Bug-for-bug parity needs a reducing constructor added to dcroxide-dcrec.

Extended 2026-11-19 (spec 10 §4.6): `PrivKeyFromBytes` also takes any length, keeping at most the first 32 bytes and left-padding shorter input, and `sign.RawTxInSignature` and `SignatureScript` pass every secp256k1 key through it (`txscript/v4@v4.1.2/sign/sign.go:41-60,85-101`). So Go signs with a 14-, 31-, 33- or 40-byte key, with N + 1 or 32 bytes of 0xff, where dcroxide's `sign_tx_output` (rev 5c6742f, `crates/dcroxide-txscript/src/sign.rs:94-98`) needs exactly 32 bytes in [1, N) and returns 'invalid privkey'. For a key that reduces to zero (zero, N, empty), Go's ECDSA signs, for the point at infinity (the P2PKH signature script carries 0x02 and 32 zero bytes; `ecdsa.Sign` would never return for a hash that is zero modulo N), and Go's Schnorr fails with 'cannot sign tx input: private key is zero'. Disposition in `purse-txauthor`: a secp256k1 key from a `SecretsSource` is reduced with dcroxide-dcrec's `ReducedPrivateKey` before signing, so every key that reduces to a nonzero value signs exactly as in Go, and a Schnorr key that reduces to zero returns Go's error (ADR-0012 Rule 1; oracle-confirmed by `odd_key_cases` in `signing_matches_go` and the frozen vectors); an ECDSA key that reduces to zero is refused with 'invalid privkey', in P2PK and P2PKH scripts an error where Go signs, in a multisig script a skipped key where Go adds a signature (divergence, ADR-0012 Rule 7: the zero scalar is a key everyone knows; Go's answer shown by `zero_ecdsa_keys_diverge`; accepted by the project owner, 2026-11-19). Reach: dcrwallet's own `secretSource` returns `privKey.Serialize()`, 32 bytes, already reduced, ECDSA and compressed (`wallet/createtx.go:171-177`), so from the wallet only a zero key the address manager holds, through the importprivkey path above, reaches the divergence; the other lengths and values need a library caller's own `SecretsSource`. Proposed dcroxide addition: signing entry points that read secp256k1 keys as `PrivKeyFromBytes` does (spec 24 D-7), which would make the local reduction unnecessary.

*Extended 2026-11-30 (the wallet's signing calls): the same refusal applies wherever the wallet signs with an address manager key of zero (an imported zero key, which `ImportPrivateKey` accepts on both sides). Go's `SignHashes`, `SignMessage`, `CreateSignature` and `signP2PKHMsgTx` sign with it; `purse_wallet::Wallet::sign_hashes`, `sign_message` and `create_signature` return `invalid privkey` (`create_signature` from dcroxide's `raw_tx_in_signature`, which it calls directly), and `sign_p2pkh_msg_tx` returns `txscript.SignatureScript: invalid privkey` from dcroxide's `signature_script`, which it calls directly, where Go's returns nil with the input signed for the point at infinity (its consolidation and ticket-purchase callers then fail `validateMsgTx` with `ScriptFailure`, `false stack entry at end of script execution`; `txToMultisig` validates nothing); with no hash to sign, `SignHashes` returns the point at infinity's encoding on both sides. In `SignTransaction` the call's outcome changes too: Go signs the input, its script check fails with `false stack entry at end of script execution`, and Go returns that text as the input's error and as the fatal error; `purse_wallet::Wallet::sign_transaction` records `invalid privkey` for the input, leaves it unsigned and unchecked, and returns no fatal error. Go's records shown beside dcr-purse's for `SignHashes`, `SignMessage`, `CreateSignature` and `SignTransaction` by `a_zero_key_is_refused_where_go_signs` (`crates/purse-udb/tests/wallet_sign.rs`); no oracle operation runs `signP2PKHMsgTx`, whose Go result is the pinned source's (`wallet/createtx.go:2015-2016`), its refusal pinned by `sign_p2pkh_msg_tx_refuses_a_zero_key_where_go_signs` (`crates/purse-wallet/tests/sign.rs`); PARITY.md, `purse-wallet` signing, item (6). The disposition above covers it (the zero scalar is a key everyone knows).*

## QK-0683 — Stripped child keys change hardened children after a string round trip

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:248,309-311,595-603

Child stores private keys with leading zeros removed (about 1 in 256 keys) and uses the short form left-aligned in hardened derivation; NewKeyFromString always restores 32 bytes. Serializing and reparsing such a key yields different hardened children. The Rust type must keep the stored-length form.

## QK-0684 — SerializedPrivKey can return fewer than 32 bytes

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:422-428

It returns the stored (possibly stripped) key slice, 1 to 32 bytes; callers pad or pass it to PrivKeyFromBytes, which accepts short input.

## QK-0685 — Zero private child sum is not rejected

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:300-312,442-444

Child checks Il but not the sum Il+parent; a zero sum becomes an empty key that String renders as 'zeroed extended key'. Probability about 2^-256; dcr-rs rejects it.

## QK-0686 — Neuter shares buffers with the private key; Zero corrupts the neutered key

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:157-171,396-408,488-497

Neuter's result aliases the private key's memoized public key, chain code and parent fingerprint slices; Zero on the private key overwrites them in place. Whether any dcrwallet call site depends on this was not traced; a Rust port with owned buffers differs exactly there.

## QK-0687 — DecodeWIF with an unknown scheme byte succeeds

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:138-161

The switch has no default, so a scheme byte other than 0, 1 or 2 returns a WIF with nil keys and scheme 0 (ECDSA) and no error; the caller fails later with a call-site-specific message.

## QK-0688 — dcroxide MsgTx hashing and serialization are infallible

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:docs/PARITY.md:1019

dcrd's Bytes returns ErrNegativeTxTree and TxHash panics for a negative outpoint tree; dcroxide writes the byte. Wallet sites that build inputs from RPC parameters must validate the tree first where Go errors or crashes.

## QK-0689 — dcroxide's mixpool is deliberately stricter than dcrd's in three places

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-mixing/src/mixpool.rs:9-15,225

A cap of 64 key exchanges per identity (MAX_KES_PER_IDENTITY), the one-message-per-type rule applied to un-orphaned messages, and an expiry latch that keeps the newest height. Chosen for a relaying node; a wallet pool refusing what dcrwallet accepts changes which peers a mix sees.

## QK-0690 — The wallet's mixpool validates no UTXOs

Spec: [24](specs/24-reuse-dcroxide.md). Source: wallet/mixing.go:38-49; dcrd/mixing@v0.7.5/mixpool/mixpool.go:294-296

mixpool.NewPool enables UTXO validation only if its BlockChain argument also implements UtxoFetcher; dcrwallet's mixpoolBlockchain has only CurrentTip and ChainParams, so pair requests are accepted without input checks. The Rust wallet must pass None for the fetcher.

## QK-0691 — Invalid base58 surfaces as a length error

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:559-562; dcrd/dcrutil/v4@v4.0.3/wif.go:120-124

base58.Decode returns an empty slice on any invalid character, so a mistyped extended key reports ErrInvalidKeyLen and a mistyped WIF 'malformed private key', never a character error.

## QK-0692 — ErrWrongWIFNetwork names the expected network

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:34-40,134-136

The error value carries the network the caller asked for, not the one found in the string; text is 'WIF is not for the network identified by ' + %#04x of the [2]byte (derived as 0x22de on mainnet, not executed).

## QK-0693 — hdkeychain.GenerateSeed uses Go's standard crypto/rand and a uint8 length

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:14-16,623-632

Seeds come from the standard library generator, not dcrd's crypto/rand package, and the length parameter is uint8 so wider caller values truncate before the 16..64 check.

## QK-0694 — dcroxide ecdsa::Error displays kind names, not Go's sentences

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-dcrec/src/secp256k1/ecdsa.rs:111-115

RecoverCompact and DER parse errors print names such as ErrSigTooShort; wherever dcrwallet returns such an error to a client the Go sentence must be supplied. SignError strings in dcroxide_txscript::sign were not compared with Go's.

## QK-0695 — dcroxide ports are synchronous where Go's types lock themselves

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-standalone/src/subsidy.rs:91-97; dcrd/addrmgr/v3@v3.0.0/addrmanager.go:401-420,609-640; dcroxide:crates/dcroxide-mixing/src/mixpool.rs:14-18

SubsidyCache, AddrManager, DynamicBanScore and mixpool Pool take &mut self with injected clocks; Go's are safe for concurrent use with internal goroutines and timers (addrmgr saves peers.json every 10 minutes and once at Stop; mixpool Receive blocks). The wallet must add the mutexes, timers and the wait loop.

## QK-0696 — Ed25519 WIF yields a key the signer cannot use

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrutil/v4@v4.0.3/wif.go:146-153; dcroxide:crates/dcroxide-txscript/src/sign.rs:101-114; internal/rpc/jsonrpc/methods.go:5049-5054

DecodeWIF returns a 32-byte scalar for scheme 1, while the sign package (Go and dcroxide alike) requires the 64-byte seed||pubkey form, so signrawtransaction with an Ed25519 WIF fails at signing. That is dcrwallet's behaviour and its error text must be matched.

## QK-0697 — dcroxide's SOCKS port drops two go-socks behaviours dcrwallet uses

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-node/src/socks.rs:11-14; config.go:693-705; p2p/peering.go:208-228

No connection pool with a maximum (socks.NewPool behind --circuitlimit) and no ProxiedAddr: the port returns the raw stream and discards the address, while dcrwallet reads RemoteAddr() as the dialed host/port for the version message.

## QK-0698 — mixclient.UseLogger does not exist

Spec: [24](specs/24-reuse-dcroxide.md). Source: log.go:42; wallet/wallet.go:5540

dcrwallet keeps a commented-out XXX call; the mix client's logger is set per instance with SetLogger, but the subsystem tag still exists so --debuglevel accepts it.

## QK-0699 — dcroxide has two Tor resolvers

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:docs/PARITY.md:1123; dcroxide:crates/dcroxide-addrmgr/src/tordns.rs:58

dcroxide_addrmgr::tor_lookup_ip reproduces dcrd's TorLookupIP exactly (single unchecked read) and is only vector-tested; the node runs a different, stricter one in the node crate. dcrwallet calls connmgr/v3's TorLookupIP.

## QK-0700 — dcroxide-certgen has P-384 in gentool but not in certgen::Curve

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-certgen/src/certgen.rs:19-26; dcroxide:crates/dcroxide-certgen/src/gentool.rs:59-70; internal/cfgutil/curve.go:21-30

certgen::Curve has P256 and P521 only (dcrd's two curves); the gentool module in the same crate generates, signs with and PKCS#8-marshals P-384. dcrwallet accepts P-384 for --tlscurve.

## QK-0701 — dcrutil.NewAmount's error is not a sentinel

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrutil/v4@v4.0.3/amount.go:85

Each call builds a fresh errors.New("invalid coin amount"); it can only be matched by text.

## QK-0702 — dcroxide Params constructors allocate per call and reshape Go types

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-chaincfg/src/lib.rs:138-229

mainnet_params() etc. build a fresh owned Params each call (including the 3,146-entry block-one ledger); Deployments is a sorted Vec of pairs, PowLimit a Uint256, durations are i64 seconds, Vote::vote_index returns Option. Build once and share.

## QK-0703 — ecdsa.Sign accepts any hash length

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcrd/dcrec/secp256k1/v4@v4.4.1/nonce.go:135-141; ecdsa/signature.go:641; modnscalar.go:360-368; internal/rpc/rpcserver/server.go:3763; wallet/wallet.go:1998-2000

NonceRFC6979 truncates the hash to its first 32 bytes and left-pads shorter input; ModNScalar.SetByteSlice does the same for the signed scalar. dcrwallet exposes this through gRPC SignHashes with no length check. dcroxide's ecdsa::sign requires exactly 32 bytes.

## QK-0704 — Three websocket replies carry an empty jsonrpc version

Spec: [24](specs/24-reuse-dcroxide.md). Source: internal/rpc/jsonrpc/methods.go:284-306; internal/rpc/jsonrpc/server.go:378-380, :408-410, :429-431; dcroxide:crates/dcroxide-dcrjson/src/jsonrpc.rs:277-287

makeResponse builds a dcrjson.Response without setting Jsonrpc and the websocket loop marshals it with json.Marshal directly (invalid request to an authenticated client, authenticate acknowledgement, stop reply), producing "jsonrpc":"". dcroxide's marshal_response normalizes the version to 1.0 or 2.0 and cannot emit it.

## QK-0705 — mixing.F type differs

Spec: [24](specs/24-reuse-dcroxide.md). Source: testsolver.go:29; dcroxide:crates/dcroxide-mixing/src/field.rs:17

Go's mixing.F is a *big.Int that dcrwallet passes to solverrpc.Roots; dcroxide's F is a u128 constant.

## QK-0706 — Go transactions alias inputs and outputs

Spec: [24](specs/24-reuse-dcroxide.md). Source: wire@v1.8.0/msgtx.go; dcroxide:crates/dcroxide-wire/src/msgtx.rs:160-296

MsgTx.TxIn and TxOut are slices of pointers, so elements can be shared between transactions or retained by callers; dcroxide-wire owns the values. MsgTx.Copy is not called by dcrwallet's non-test code. Whether any call site relies on the aliasing is untraced.

## QK-0707 — Static strings in dcroxide vote types

Spec: [24](specs/24-reuse-dcroxide.md). Source: dcroxide:crates/dcroxide-chaincfg/src/lib.rs:59-88

Vote.id/description, Choice.id/description and ConsensusDeployment.forced_choice_id are &'static str in dcroxide-chaincfg where Go has string.

## QK-0708 — Stripping is slice length, and a dprv round trip undoes it

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:248, :309-311, :464-465, :599

dcrd has no stripped flag; a Child-derived private key that began with zero bytes is simply a shorter slice, which changes the hardened HMAC preimage layout. String() pads to 32 and NewKeyFromString stores 32, so serialize-then-parse changes the hardened children of roughly 1 key in 256. The Rust key type must carry a stored-length/stripped state set by child() and cleared by parse and by new_master.

## QK-0709 — ChildBIP32Std from a stripped parent is not strict BIP32

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:248, :309

The strictBIP32 flag controls only whether the produced child is stored stripped; the preimage layout comes from how the parent is already stored. Not reachable from dcrwallet (it never calls ChildBIP32Std) but must be reproduced if the API is ported.

## QK-0710 — Zero private child sum and infinity public child sum are not rejected

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:277-311, :337-341; dcr-rs:src/hd.rs:116-121

dcrd checks Il for overflow/zero but not Il+parent. A zero private sum is stripped to an empty key that prints 'zeroed extended key' while IsPrivate() is true; a public sum at infinity is serialized. dcr-rs returns an error in both cases. Probability about 2^-256; needs a recorded reproduce-or-diverge decision.

## QK-0711 — Key type on parse comes from the data byte, not the version

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:593-614; dcr-rs:src/hd.rs:506-518

NewKeyFromString sets isPrivate = keyData[0]==0x00 and returns a key carrying the network's own versions, so a dpub-versioned string with private data parses as a private key and re-serializes as dprv, and the reverse. dcr-rs rejects both; the wallet port must accept them as dcrd does.

## QK-0712 — Depth is uint16 in memory, one byte on the wire

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:125, :347-348, :447, :587; dcr-rs:src/hd.rs:302

Depth() can exceed 255 for a key derived in memory while String() writes depth % 256; depth wraps at 65,536. dcr-rs uses u8 and errors on the 256th level.

## QK-0713 — Neuter aliases the private key's buffers; Zero propagates

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:396-407, :488-497; wallet/discovery.go:436-443; wallet/udb/addressmanager.go:2136-2140

The neutered key's key is the private key's memoized pubKey slice and it shares chainCode and parentFP slices. Zero() on the private key leaves the neutered key with all-zero key, chain code and fingerprint; Zero() on the neutered key clears the private key's chain code and cached pubkey. Neuter on a public key returns the same pointer. dcrwallet does Neuter then Zero on the private key in discovery and account creation; at the sites traced no output depends on it, but the remaining sites need confirming since Rust value semantics cannot alias.

Disposition: not reproduced. `purse-hdkeychain` keys own their bytes; a neutered key or a clone survives `zero()` on the original. The remaining call sites were traced (walletsetup, discovery, address manager): each uses or serializes the public key before zeroing, so no output depends on the aliasing.

## QK-0714 — SerializedPrivKey returns the stored (possibly short) slice

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:422-428; wallet/udb/addressmanager.go:2498-2503

For a stripped key the returned slice is shorter than 32 bytes and is the key's own storage; dcrwallet's one caller passes it to PrivKeyFromBytes (which left-pads and reduces) and then zeroes it, zeroing the extended key itself.

Disposition: the stored-length slice is reproduced and compared with Go, but it is lent read-only. `priv_key_bytes` returns the left-padded 32 bytes that `PrivKeyFromBytes` makes of it, compared with Go on the leading-zero corpus.

## QK-0715 — Invalid base58 reports as a length error

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:559-562; dcroxide:crates/dcroxide-base58/src/lib.rs:38

decred/base58 Decode returns an empty slice for any invalid character, so NewKeyFromString reports ErrInvalidKeyLen, not a base58 error. dcroxide-base58 reproduces the empty-slice behaviour; dcr-rs (bs58) returns a distinct Base58 error.

## QK-0716 — DecodeUserInput edge cases

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: walletseed/seed.go:73-100

Any single token is treated as hex (a one-word mnemonic attempt yields a hex error); an input of only spaces reaches the length check and reports the seed-length error; exactly one decoded mnemonic byte skips the checksum test and reports the seed-length error; only the space character splits words, so tab or newline separated words fail as unknown words.

## QK-0717 — Mnemonic position counts accepted words

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: pgpwordlist/pgpwordlist.go:40-57

DecodeMnemonics reports 'position <idx>' as the count of words accepted so far, not the index in the input slice, and echoes the trimmed word as typed (not lower-cased). Lookup is case-insensitive via strings.ToLower.

Disposition: reproduced. Confirmed against the oracle.

## QK-0718 — GenerateRandomSeed's size >= 255 guard and the gRPC bypass

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: walletseed/seed.go:23-28; internal/rpc/rpcserver/server.go:3177-3196

walletseed.GenerateRandomSeed rejects size >= 255 before the 16..64 range check (uint8 narrowing guard, redundant with the range check). The gRPC GenerateRandomSeed handler does not call it and validates length itself with its own message.

## QK-0719 — dcr-rs calls its seed a BIP39 seed and binds key type to prefix

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcr-rs:src/hd.rs:200-201, :482-488, :728-757; dcr-rs:src/hashing.rs:45; dcr-rs:src/lib.rs:65-103

dcr-rs makes BIP39 a default feature, detects the network from the version among four hard-coded networks (no expected-network parameter, so no ErrWrongNetwork), gates string length at 128 not 113, and collapses dcrd's sentinels into Derivation/Parse/Base58/BadChecksum/UnknownPrefix. All deliberate for a hardware-signer audience; all parity gaps for the wallet.

## QK-0720 — dcroxide PrivateKey::from_bytes rejects where dcrd reduces

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcroxide:crates/dcroxide-dcrec/src/secp256k1.rs:335-359; wallet/udb/addressmanager.go:2498-2510

dcrd PrivKeyFromBytes accepts any length up to 32, left-pads and reduces mod N; dcroxide rejects zero and >= N and takes exactly 32 bytes, recorded there as unobservable for a node. For a wallet it is observable: stripped HD keys and imported private keys reach PrivKeyFromBytes.

## QK-0721 — dcroxide ADR bodies are stale by design

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcroxide:docs/adr/README.md:3-5, :13, :15; dcroxide:docs/adr/0005-concurrency-model.md:28-39, :53-60

ADRs are immutable; ADR-0005's Decision still says tokio and ADR-0007's still says serde, while the shipped decisions (OS threads, no serde) are in the status line and addenda. Read status and addenda first.

## QK-0722 — dcr-rs format_amount is not dcrutil.Amount.String

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcr-rs:src/amount.rs:11-24

It trims trailing zeros and omits the fraction for whole coins ('1 DCR', '1.2 DCR'); must not be used for any dcrwallet-compatible output.

## QK-0723 — EncodeMnemonic vs EncodeMnemonicSlice on an empty seed

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: walletseed/seed.go:44-67

EncodeMnemonic writes a space before the checksum word unconditionally, so for an empty seed it returns ' exceed' while the slice form returns ['exceed']. Unreachable through the daemon.

## QK-0724 — Zeroed ExtendedKey is a public key with an empty key

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:488-497

After Zero: IsPrivate false, String 'zeroed extended key', SerializedPrivKey ErrNotPrivExtKey, hardened Child ErrDeriveHardFromPublic, normal Child fails in secp256k1.ParsePubKey of the empty key. Versions are not cleared.

## QK-0725 — NewMaster doc names ErrUnusable

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcrd/hdkeychain/v3@v3.1.3/extendedkey.go:503-506

The comment refers to an ErrUnusable error; the identifier is ErrUnusableSeed.

## QK-0726 — Prompt and DecodeUserInput disagree on hex and splitting

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: internal/prompt/prompt.go:318-360; walletseed/seed.go:71-82

Prompt collapses all Unicode whitespace and pads odd-length hex; DecodeUserInput splits on U+0020 only and rejects odd-length hex, so tab/newline-separated mnemonics over gRPC fail.

## QK-0727 — dcr-rs Error::Derivation semantics oppose dcrwallet's

Spec: [25](specs/25-reuse-dcr-rs-and-conventions.md). Source: dcr-rs:src/lib.rs:66-69

dcr-rs documents its single derivation error as fatal/retry, folding in the invalid-child case that dcrwallet skips on.

## QK-0728 — purse-errors does not look inside a foreign error

Spec: [22](specs/22-aux-packages-tools.md). Source: go/src/errors/wrap.go (`is`, `as`)

Go's `errors.Is` and `errors.As` call `Unwrap`, `Is` and `As` on every node whatever its type, so a wallet `*Error` or a sentinel nested under a foreign wrapper is found. In `purse-errors` a foreign error is a leaf. Disposition: diverges by design. A wallet error or a matchable sentinel is never placed behind a foreign type's `source()`; wrapping is written with `e!` or `AnyError::wrap`, and a Go pointer sentinel is ported as one shared `AnyError`. No call site at the pin needs more.

## QK-0729 — Seed words reach the wallet log through decode errors

Spec: [22](specs/22-aux-packages-tools.md), [20](specs/20-grpc-other-services.md). Source: pgpwordlist/pgpwordlist.go:47-55; internal/rpc/rpcserver/server.go:3199-3204; rpcserver.go:443-445

`DecodeMnemonics` quotes the caller's word in its unknown-word and wrong-position errors; the latter always quotes a valid seed word with its position. gRPC `DecodeSeed` wraps that text and the unary interceptor logs every failed call at error level, so seed words are written to the log at the default level. Disposition (project owner, 2026-11-18): the reply is reproduced and the log is not. `purse-seed` keeps the text, so the client that sent the words gets dcrwallet's exact error. The daemon's log line for a failed `DecodeSeed` call must not carry it: the quoted word is redacted there, under the standing rule on leaked secrets. The redaction belongs to the gRPC server's logging, which does not exist yet; it needs a test when it does.

## QK-0730 — bbolt panics or reads outside the page on a malformed file

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/page.go:56-64; cursor.go:304; bucket.go:727-749; freelist.go:284

On a damaged file bbolt panics (page id or type mismatch, a meta or freelist page inside a tree, a branch with no elements, an empty bucket value, an inline page without the leaf bit, a root bucket at page 0, a freelist count that overflows), reads adjacent mapped memory (element counts, offsets, keys or values outside the page), faults (pages beyond the end of the file) or recurses without bound (cycles). Disposition: `purse-boltread` returns an error in each case, with tests. It also refuses what bbolt accepts on such files: trees deeper than 64 levels, a page reached twice in a walk, keys out of order under a cursor. Scope since 2026-11-18 (ADR-0013): `purse-boltread` is a test utility and dcr-purse reads no `wallet.db`, so this disposition governs what tests read, not a surface of the wallet.

## QK-0731 — Prev landing on an empty leaf ends the walk

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:248-277

`Cursor.Prev` returns nil when it steps onto an empty leaf even though earlier entries exist; `Next` skips empty leaves. bbolt never writes an empty non-root leaf, so on disk this shows only on crafted files. A write transaction reaches the same code without one: deleting every key of a leaf leaves an empty in-memory node until commit (QK-0747, and its relatives QK-0749 and QK-0750). Disposition: reproduced, compared op for op with Go. Scope since 2026-11-18 (ADR-0013): in `purse-boltread`, a test utility that reads files only; dcr-purse reads no `wallet.db`. The write-transaction form is `purse-store`'s, where it is not reproduced (QK-0747).

## QK-0732 — Meta page 1's own page-size field is never used

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/db.go:322-407

The page size comes from meta 0 or, failing that, from probing for a valid meta 1 at each candidate size; the size recorded inside meta 1 is not compared with where it was found. Disposition: reproduced. Rejecting an inconsistent meta 1, as spec 01 §4.3 suggests, would differ from Go. Scope since 2026-11-18 (ADR-0013): in `purse-boltread`, a test utility; dcr-purse reads no `wallet.db`.

## QK-0733 — The address manager's memory keeps what a rolled-back transaction changed

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go (`ChangePassphrase`, `SetAccountPassphrase`, `ConvertToWatchingOnly`); found by the oracle (`tools/oracle/cmd/oprunner`, corpus script `15-rollback-bookkeeping`)

The manager updates its in-memory state inside the database transaction and does not restore it when the transaction rolls back. After a rolled-back private passphrase change, `Unlock` rejects the old passphrase and accepts the new one although the store still holds keys sealed under the old; `AccountHasPassphrase` and `WatchingOnly` likewise keep the values the rolled-back transaction set. dcrwallet reaches this only when one of its own write transactions fails after the manager call. Disposition (project owner, 2026-11-19; ADR-0002): not reproduced. dcr-purse keeps memory consistent with the store (ADR-0012 Rule 2).

For `SetAccountPassphrase` (2026-11-22): `purse_udb::Manager::set_account_passphrase` takes the caller's transaction, as Go's does, and changes no cached state before the commit: it drops the account's cached entry, which is cached again only from a snapshot whose row holds the new sealed key, and the account's private key, which Go keeps unlocked in its cache, is kept tied to the new sealed value, so it unlocks the account only once that value is the row's. After a rolled-back `SetAccountPassphrase` the account reads as the store has it: its old passphrase (or none), unlocked or not as before; Go's memory keeps the new passphrase's parameters, sealed key and hash (`AccountHasPassphrase` reports a passphrase the store does not hold, and `UnlockAccount` accepts the passphrase of the rolled-back change). The same holds for a removal. `account_passphrases_follow_gos_state_machine` and `a_snapshot_from_before_a_passphrase_change_keeps_the_cache_current` in `crates/purse-udb/tests/properties.rs` check it; the Rust runner refused `update` groups with address manager members until 2026-11-27, so the differential did not reach Go's side (corpus script `15-rollback-bookkeeping` shows it for Go; compared since, below).

For `ConvertToWatchingOnly` (2026-11-22): `purse_udb::Manager::convert_to_watching_only` takes the store, not the caller's transaction, and runs its own write transaction; it locks the manager inside that transaction (so no private key is sealed or opened between the deletion and the commit) and becomes watching-only, dropping the private master key and every sealed private key it holds, only after the commit. A conversion that fails or rolls back leaves the manager not watching-only, locked if the failure came after the lock (`a_failed_conversion_changes_nothing` in `crates/purse-udb/tests/properties.rs`); a commit whose outcome the store cannot know is taken as made, the restrictive side, and the store must be reopened as that error requires. The method's signature differs from Go's (a store, not a bucket), so a conversion cannot share a caller's transaction; Go's only caller is a test (spec 02 section 5.9), and Go's documentation tells callers to convert a copy of the database. The Rust runner refused `update` groups with address manager members until 2026-11-27, so corpus script `15-rollback-bookkeeping` was not run on the Rust side (refused since for its conversion and passphrase-change members, below).

For `ChangePassphrase` (2026-11-22): `purse_udb::Manager::change_passphrase` takes the store, not the caller's transaction, as `convert_to_watching_only` does, and runs its own write transaction; it installs the new master key, the re-sealed crypto key and, for the private passphrase, the new hasher and hash, only after that transaction commits. `Unlock` takes no transaction and answers from memory, so memory changed before the commit would accept a passphrase the store does not hold after a rollback (Go's case above), and memory changed only on a commit hook the store does not have; holding the change in the manager's own transaction is the one way left. A change that fails or rolls back leaves the store and the manager as they were (`passphrase_changes_follow_gos_rules` in `crates/purse-udb/tests/properties.rs` checks that a failed change writes nothing and the old passphrases still work); a commit whose outcome the store cannot know is taken as made, and the store must be reopened as that error requires. On that path the store releases the manager's lock with the transaction, so the change takes the lock again before it installs and re-checks the manager's state, which another thread may have changed in the gap: a private change is not installed on a manager that has become watching-only, and one staged on an unlocked manager that has since been locked, or on a locked one since unlocked, leaves the manager locked with the new parameters and no derived key or hash (the restrictive side, as `convert_to_watching_only` takes on the same path), so a locked manager never holds a derived private master key and the new passphrase unlocks it. `an_unconfirmed_change_fits_the_lock_state_it_finds` in `crates/purse-udb/src/addrmgr/mod.rs` drives the staging and that install with a lock or an unlock between them; the store's report of an unknown outcome itself is not exercised, since it needs storage fault injection that `purse-store` does not offer outside its own tests. The signature differs from Go's (a store, not a bucket), so a change cannot share a caller's transaction; Go's production callers, `Wallet.ChangePrivatePassphrase` and `ChangePublicPassphrase` (wallet/wallet.go:1866-1895), run it alone in a `walletdb.Update` of their own, which is what the Rust method does. Go's side of a rolled-back change is shown by corpus script `15-rollback-bookkeeping`, which the Rust runner refuses as written (below).

In the operation-script differential (2026-11-27): the Rust runner runs an `update` or `view` group as one `purse-store` transaction and takes address manager operations as members (`crates/purse-udb/tests/support/runner/groups.rs`), so Go's side and dcr-purse's are now compared after a rolled-back group, and `rolled_back_groups_follow_the_store_where_go_keeps_its_memory` in `crates/purse-udb/tests/groups.rs` pins each case on both sides, every other record equal. For `SetAccountPassphrase` (case `account-passphrase`): after the rollback Go's `AccountHasPassphrase` reports the passphrase as set and unlocked, `AccountProperties` reports the account encrypted and unlocked, and `UnlockAccount` accepts the rolled-back passphrase, where dcr-purse reports no passphrase and refuses the unlock (`account is not encrypted with a unique passphrase`, kind `Crypto`); after a wallet lock and unlock, Go refuses the account's private key (`Locked`) and a new `SetAccountPassphrase` (`account must be unlocked to set a unique account passphrase`), so the two stores then differ (dcr-purse sets it). For a removal, `SetAccountPassphrase` with an empty passphrase (cases `remove-account-passphrase` and `remove-account-passphrase-unlock`; Go's `removeAccountPassphrase`, `wallet/udb/addressmanager.go:1837-1840`, replaces the cached sealed key with the copy sealed by the private crypto key and drops the account passphrase's key, hasher and hash before the commit): after the rollback Go's `AccountHasPassphrase` reports no passphrase, `AccountProperties` the account not encrypted, and `UnlockAccount` refuses the passphrase the store still holds (`account is not encrypted with a unique passphrase`, kind `Crypto`), where dcr-purse reports the passphrase, still unlocked, and accepts it; after a wallet lock and unlock, Go returns the account's extended private key although the store seals it under the account passphrase, where dcr-purse refuses it (`Locked`), and Go takes a new `SetAccountPassphrase` that dcr-purse refuses (`account must be unlocked to set a unique account passphrase`, kind `Locked`), so after a reopen Go's store opens the account with the new passphrase and refuses the old, and dcr-purse's the reverse. The two stores then hold the account sealed under different passphrases of its own, which the masked export comparison does not see (both exports compare equal); without that new passphrase a reopen makes Go answer from its store as dcr-purse does. The 2026-11-22 statement above that the same holds for a removal rested on the Rust-only property tests; this is its comparison with Go. For `RenameAccount` (case `rename`; `wallet/udb/addressmanager.go:2395-2397`, the cached name updated before the commit): after the rollback Go's `AccountProperties` reports the new name, `AccountName` and `LookupAccount` the old one, as dcr-purse does everywhere; a reopen restores Go's. For `ChangePassphrase` and `ConvertToWatchingOnly` the Rust runner refuses a group member as a script fault, since dcr-purse's methods commit a transaction of their own (above); corpus script `15-rollback-bookkeeping` is refused as written and runs without those four groups, equal on both sides but for `AccountHasPassphrase` after its rolled-back `SetAccountPassphrase`, and Go's results of the whole script are asserted (`go_corpus_15_is_a_pinned_divergence`, same file); since 2026-11-28 the same is checked without Go from Go's frozen results of both scripts (`replay_go_corpus_15_vectors` in `crates/purse-udb/tests/frozen.rs`, `crates/purse-udb/tests/data/go_corpus15_vectors.txt`; ADR-0002, freeze decided, project owner, 2026-11-28). The same mechanism has two more consequences, recorded on their own: an account read inside the rolled-back transaction stays cached (QK-0790), and a rolled-back SLIP0044 upgrade leaves account 0's new keys cached (QK-0791). Disposition unchanged: not reproduced (ADR-0002, decision by the project owner of 2026-11-19, item 2).

The address manager members of dcrwallet's `processTransactionRecord` (wallet/chainntfns.go:438-676 and `markUsedAddress`, wallet/addresses.go:718-746: `Address`, `MarkUsed`, `AccountProperties`, `SyncAccountToAddrIndex`, `RedeemScript`, `ImportScript`) and the other imports leave nothing in Go's memory after a rollback: they write only the store, and the one cache Go's manager keeps, `acctInfo`, holds accounts, which they read as the committed store has them when the account was created outside the transaction. Evidence (2026-11-27): the generated scripts of `crates/purse-udb/tests/support/ptrgen.rs`, which put those members in the transaction store's `update` groups beside `InsertMinedTx`, `AddCredit`, `AddTicketCommitment` and `AddMultisigOut`, ran equal against Go, every record and the final exports: 600 scripts at `PURSE_TEST_SEED=0x7a3e0b01` to `0x7a3e0b04`, 1,952 groups rolled back, in which 1,325 address manager members had succeeded first (283 `MarkUsed`, 265 `SyncAccountToAddrIndex`, 245 imports among them; PARITY.md, `purse-udb`, "Groups"). The scripts create accounts only at the top level, so QK-0790 is not reached by them. A tolerated manager error that has written part of its work cannot arise from these members in a script: `SyncAccountToAddrIndex` checks the branch and the index before its first write, the imports refuse before writing, and `MarkUsedChildIndex` reads before it writes; only a store failure, which no script makes, comes later.

## QK-0734 — An outpoint both mined and unmined is reported and counted twice

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txunmined.go:26-29; found by the store spike (ADR-0003, Decision item 5)

When a block is disapproved and its regular transactions are later revalidated while an unmined copy rolled back from another block also exists, one outpoint is held both as a mined and as an unmined credit. `UnspentOutputs` reports it twice and the balance counts it twice; the transaction stays unmined, and `InsertMemPoolTx` refuses it as already mined. Confirmed by a run of the store spike, and by the oracle (2026-11-23) on simnet: `a_revalidated_transaction_also_unmined_is_counted_twice` in `crates/purse-udb/tests/oracle.rs` (a transaction paying the wallet 900 atoms mined in block 3, block 3 disapproved by block 4, the transaction mined again in block 5 with its credit, blocks 4 and 5 rolled back, block 3 approved by another block 4: one unspent row, `UnspentOutputs` lists the outpoint twice, both at height −1, `AccountBalances` gives 1,800 spendable at depth 0 and 900 spendable with 900 unconfirmed at depth 1, `ExistsTxMinedOrUnmined` answers unmined only, `InsertMemPoolTx` answers `Exist`; every record and the final exports equal). Reachable on a consensus-valid chain: a disapproved block's transaction mined again, then a reorganisation that approves the first block; the state outlasts a restart. Disposition: reproduced by `purse_udb::txstore::TxStore` as the code stands (ADR-0012 Rule 11's interim: the code reproduces Go until the ruling); proposed on 2026-11-23 (crate `txstore`, choice 10): fixed under Rule 7's first half in the slice after the credit slice, stake validation dropping the unmined copy, its unmined credits and its unmined-input entries, of a transaction whose record it revalidates, with a PARITY.md line and Go's state shown by the same test; the alternative is to keep it reproduced under Rule 1 (ADR-0003 Open point 2 left the choice to an oracle run, which this is). The schema represents both outcomes. *Decided as proposed (project owner, 2026-11-24): fixed under ADR-0012 Rule 7 in the next transaction-store slice, with a PARITY.md line and Go's state shown beside dcr-purse's (crate `txstore`, "The next slice"). The change that records the decision does not make the fix; until that slice the code still reproduces Go, and `a_revalidated_transaction_also_unmined_is_counted_twice` pins Go's state on both sides.* *Implemented (2026-11-24, the selection slice): `purse_udb::txstore::TxStore`'s stake validation merges the unmined copy of a transaction whose record it revalidates into that record, as `moveMinedTx` merges an unmined transaction into the block it is mined in, each row through the balance mutators (`mined.rs`, `merge_unmined_copy`): the unmined-inputs entries of its inputs that name it are deleted (an entry naming another transaction stays, where `moveMinedTx` deletes it whichever transaction it names: decided, project owner, 2026-11-25, crate `txstore`, choice 14; Go merges nothing and keeps that entry too, so this reading adds no difference from Go's rows); an input the record holds no debit for whose output is an unspent wallet credit naming no spender, which happens when the output was credited only after the record's first mining, is debited at the record's block, as `moveMinedTx` debits it (without the debit, the output would be listed and selected as unspent while the mined record spends it); an unmined credit the record also holds is deleted, and one it does not hold, made only by the later mining, is moved into a mined credit and an unspent output at the record's block; the unpublished mark and the unmined record are deleted; PARITY.md, `purse-udb`, item (23). The multisig records the later block's `Rollback` left are marked mined and spent again (QK-0789; the re-marking kept, a decided divergence from Go, which leaves them as its `Rollback` cleared them: decided, project owner, 2026-11-25, crate `txstore`, choice 13). `a_revalidated_transaction_merges_what_only_its_unmined_copy_holds` in the same file shows Go's state beside dcr-purse's for those rows: an input debited only by the later mining (Go: the output kept out of the lists by its unmined-inputs entry and `Spender` naming the unmined transaction; dcr-purse: debited at block 3), an output credited only by it (Go: 2,300 atoms counted for 1,400; dcr-purse: 1,400, both outputs mined at block 3), the two multisig records, the copy's unpublished mark and an entry naming another transaction (Go keeps both entries and the mark; dcr-purse keeps the other transaction's entry only), each with every record up to the approval equal, and, where the sequence then detaches block 3 again, every later record and the final exports equal. The oracle test, renamed `a_revalidated_transaction_drops_its_unmined_copy`, runs the same sequence on both sides: every record up to the approval equal; after it, Go lists the outpoint twice as unmined, counts 1,800 atoms at depth 0 (900 spendable and 900 unconfirmed at depth 1), answers unmined only, keeps the transaction among its unmined hashes and selects the one output twice in `SelectInputs` at depth 0 (1,800 atoms in two identical inputs, a transaction no network accepts), where dcr-purse lists it once from block 3, counts 900 atoms, answers mined only, holds no unmined transaction and selects it once. QK-0736 is unchanged on both sides. The fix covers this path only, stake validation revalidating a record whose transaction is also unmined: the same rows, and the same output listed, counted and selected twice, stay reachable through QK-0781 (a transaction recorded mined in two blocks, the higher one rolled back, the output then credited without a block), which stays reproduced (decided, project owner, 2026-11-22) and whose client-visible effects that entry records, confirmed by `a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice` in the same file.* An upstream-report candidate (ADR-0017), whether or not fixed; reporting is the project owner's, delivered privately. *Decided (project owner, 2026-11-25): the merge keeps re-marking the revalidated transaction's multisig records mined and spent again, so that the multisig rows agree with the credit rows it merges (QK-0789, crate `txstore`, choice 13); and it keeps an unmined-inputs entry that names another unmined transaction, which belongs to a live double spend, where `moveMinedTx` deletes such an entry whichever transaction it names (crate `txstore`, choice 14). QK-0781, which reaches the same rows by another path, is added to ADR-0017's candidate table beside this entry.*

## QK-0735 — stakeInvalidate restores an unspent entry for a credit the disapproved block spends

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:857-878, 728; wallet/udb/txdb.go:942-953

`stakeInvalidate` restores an unspent entry for a credit it has just moved to the invalidated bucket when the disapproved block also spends that credit, and `stakeValidate`'s `spendCredit` then writes a zero-filled credit for it. Read from the source at the pin; not run. Disposition (2026-11-23): the first half is QK-0082 under another number (the same debit loop, txmined.go:857-878 inside QK-0082's 815-881), confirmed by the oracle and fixed with it under ADR-0012 Rule 7. The second half does not hold for the sequence run: in `a_same_block_spend_chain_invalidated_leaves_no_dangling_unspent` (`crates/purse-udb/tests/oracle.rs`) the block is rolled back and approved again by another block, and Go's credit is then the real one, spent, with the records and exports of both sides equal; `stakeValidate` handles each transaction's credits and then its debits, so with the funding transaction recorded before its spender, as there, the funder's credit is back by the time the spender's debit loop calls `spendCredit` (txmined.go:680-736). A zero-amount credit from `spendCredit` needs a credit that is not recorded at all, which is QK-0101; spec 04 Q-26, which named this sequence, is corrected (ADR-0012 Rule 12). No disposition of its own.

## QK-0736 — A regular transaction of a block disapproved and never mined again keeps its mined record

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go (`stakeInvalidate`); wallet/udb/txunmined.go:26-29

Such a transaction keeps its mined record, so `InsertMemPoolTx` refuses it as already mined and the wallet cannot track it in the mempool again. Confirmed by the oracle (2026-11-23) on simnet: `a_revalidated_transaction_also_unmined_is_counted_twice` (since the selection slice `a_revalidated_transaction_drops_its_unmined_copy`, which also shows the refusal after the approval on both sides, QK-0734's fix not reaching it) in `crates/purse-udb/tests/oracle.rs`, record 7 (after block 4 disapproves block 3, `InsertMemPoolTx` of block 3's transaction answers `Exist` "transaction already exists mined" on both sides). Disposition: reproduced (ADR-0012 Rule 1, the default): `purse_udb::txstore::TxStore::insert_mem_pool_tx` refuses it as Go's does. The transaction is still recorded mined in the disapproved block, which a later approval revalidates, and `InsertMinedTx` records it again when it is mined in another block (the oracle test above does so), so what is lost is the mempool view in between (how the wallet handles the refusal was not examined). Its re-mining is where QK-0734 starts.

## QK-0737 — One client that stops reading a notification stream stalls the wallet

Spec: [08](specs/08-wallet-core-part3.md), [19](specs/19-grpc-wallet-service.md). Source: wallet/notifications.go:40-51, 258-260, 351-355, 584-586, 624-626, 730-750; wallet/chainntfns.go:110, 659-672, 312-313; internal/rpc/rpcserver/server.go:2388-2509; grpc v1.83.2 internal/transport/defaults.go:46, flowcontrol.go:54-67

Every notification is sent on an unbuffered channel while the notification server's mutex is held, and the gRPC handler forwards it with `Send`, which blocks once grpc-go's per-stream write quota and the client's receive window are full: about 200 KB of messages, measured with a grpc-go client that never reads (ADR-0015). From then on the wallet's next send to that client blocks with the mutex held, so every other notification of any kind, every registration and deregistration, and every unmined-transaction notification waits; the last runs inside a write transaction with `lockedOutpointMu` held, so all writes, sends and coin selection wait too, and a stalled tip-change or block notification holds the syncer in `ChainSwitch` (in SPV mode with `sidechainMu` held). A confirmation client that stops reading blocks every tip change. The stall lasts until the client reads, cancels or disconnects; a peer that is alive but does not read is never cut. The transport buffering was measured; the wallet-level stall is read from the source and was not run against dcrwallet. Disposition (project owner, 2026-11-19; ADR-0015): not reproduced for the notification streams: a byte-bounded queue per client (8 MiB) within a budget for all notification streams (256 MiB), a full queue or a full budget ending the stream of the client furthest behind with a status, so that no such client stalls the wallet; the sync streams keep Go's back-pressure, and the ticket buyer Go's rendezvous. The PARITY lines come with the code (Phases 5 and 12). On ADR-0017's list of other defects, which the owner passes on privately.

## QK-0738 — The JSON-RPC websocket accepts any Origin

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:116-118, 146-171; rpcserver.go:350-373

The upgrader's `CheckOrigin` returns true, so a web page in a browser on the same host can open the wallet's websocket; browsers apply no same-origin rule to websockets. With TLS and HTTP Basic authentication the page cannot complete a handshake against the self-signed certificate or authenticate without the password, though with `--noservertls` it can try passwords through the `authenticate` method. With `--noservertls` and `--jsonrpcauthtype=clientcert` the server authenticates nobody (QK-0436), and such a page can call every method. Spec 16 records the missing origin check (§4.11). Read from the source at the pin; not run. An upstream-report candidate (ADR-0017, S2).

## QK-0739 — Websocket messages have no size limit, before authentication too

Spec: [16](specs/16-jsonrpc-transport-types-help.md). Source: internal/rpc/jsonrpc/server.go:146-171, 338-350, 510-514, 529-537; gorilla/websocket@v1.5.1/conn.go:279, 941, 1118-1126

A client that sends no `Authorization` header is upgraded and may authenticate in-band later; its messages are read with gorilla's `ReadMessage`, which reads a whole message into memory, and the server never calls `SetReadLimit`, while HTTP POST bodies are capped at 4 MiB. The read deadline is cleared on upgrade and nothing bounds how long a connection may stay unauthenticated, so idle connections also hold the websocket slots (QK-0448). Anyone who can reach a JSON-RPC listener can exhaust the process's memory with one large frame. Read from the source at the pin; not run. An upstream-report candidate (ADR-0017, S8).

## QK-0740 — sntrup4591761 accepts other encodings of a ciphertext's last three bytes

Spec: [12](specs/12-mixclient-protocol.md) §4.12, §5.10.3. Source: sntrup4591761@9e0f3af2/rq/encoding.go:213-230; sntrup4591761.go:121-164; found while porting (`crates/sntrup4591761`)

`rq.DecodeRounded` does not check that its input is an encoding `EncodeRounded` can produce, and `Decapsulate` never compares the ciphertext bytes, only the decoded coefficients and the confirmation hash. The four-byte groups are injective on valid output (exhaustively, all 2^32 values), but the last three bytes, which hold coefficients 759 and 760, are not: of the 2^24 values, 3,308,491 decode to a pair of valid rounded coefficients where the encoder produces only 1531² = 2,343,961, and the other 964,530 decode to the same pair as some canonical value. 724,163 canonical tails (about 31%) have one (483,796) or two (240,367) aliases, so about 31% of honest ciphertexts have one or two other byte strings that decapsulate as valid to the same shared key. Confirmed by a run: the Go oracle accepts every alias the live differential and the frozen vectors present. In the mix this lets a peer publish an altered but valid ciphertext; it cannot let anyone else alter one, since CT messages are signed, and blame assignment compares the published ciphertexts with those recomputed from the revealed seed byte for byte (`mixing@v0.7.5/mixclient/blame.go:300-318`), so an alias is blamed there like any other mismatch. Disposition: reproduced; the KEM is byte-compatible with Go on every input, and rejecting the aliases would make a dcr-purse peer fail a key exchange that Go peers complete.

## QK-0741 — IsDustAmount divides by zero for a script size of -184

Spec: [10](specs/10-tx-construction.md). Source: wallet/txrules/rules.go:43-56

The estimated cost `8 + 2 + VarIntSerializeSize(uint64(scriptSize)) + scriptSize + 165` is 0 for `scriptSize` = -184 (a negative size takes the 9-byte varint), and `int64(amount)*1000/(3*0)` panics with "runtime error: integer divide by zero". No other size reaches 0: 3 is invertible modulo 2^64, so `3*totalSize` wraps to 0 only when `totalSize` is 0. Confirmed by the oracle (`dust.amount`). Disposition: divergence under ADR-0012 Rule 5; `purse-txrules`' `is_dust_amount` answers `true` (dust, the answer that drops the output) instead of panicking, so the function is total. Call-site trace at the pin (`grep -rn "IsDustAmount\|ScriptSize() int" --include=*.go`, tests excluded): `wallet/txrules/rules.go:72` passes `len(output.PkScript)`; `wallet/txauthor/author.go:136-137` passes a change source's `ScriptSize()`, and every implementation returns a constant or a length (`wallet/addresses.go:965` 25, `:1001` 26, `internal/rpc/jsonrpc/methods.go:4316` 36, `:5217`, `internal/rpc/rpcserver/server.go:946`, `:1176` and `cmd/sweepaccount/main.go:264`, `:284` lengths or 25); `wallet/wallet.go:4730` passes `txsizes.P2PKHPkScriptSize`; `wallet/udb/testdata/v5.db.go:426` (a fixture generator) passes a length. No size below 0 reaches the function, so no output depends on the difference. Pinned by `zero_cost_script_size_is_dust` (`src/rules.rs`), and the differential and frozen vectors compare it with Go's panic (`tests/common/mod.rs`).

The same division is reached from `txauthor.NewUnsignedTransaction` when a change source declares `ScriptSize()` = -184 and the change amount is not zero: Go panics there, and `purse-txauthor` authors the transaction without change (the dust answer). Confirmed by the `author` differential (`tools/oracle/cmd/txauthor`, 2026-11-19); `tests/common/mod.rs` `go_dust_panic` checks the crate's answer before reporting Go's panic. The call-site trace above covers every `ScriptSize` implementation at the pin.

## QK-0742 — StakePoolTicketFee panics when the ticket price cancels the vote subsidy

Spec: [10](specs/10-tx-construction.md). Source: wallet/txrules/poolfees.go:86-91; wallet/wallet.go:1649; wallet/createtx.go:1297

The denominator `(s + v) * 10000` is 0 when the ticket price `v` equals minus the adjusted vote subsidy `s`, in particular a price of 0 at a height below stake validation, where the subsidy is 0; `big.Int.Div` then panics with "division by zero". Confirmed by the oracle (`poolfee.ticket`). The price is the network backend's stake difficulty (`wallet/wallet.go:1649`, `wallet/createtx.go:1297`), external input to the wallet. Disposition: divergence under ADR-0012 Rule 2(c); `stake_pool_ticket_fee` and `StakePoolFees::ticket_fee` return an error of kind `Invalid` with dcr-purse's own text, "stake pool ticket fee: ticket price plus vote subsidy is zero". Pinned by `zero_denominator_is_an_error` (`src/poolfees.rs`); the differential and frozen vectors compare every such case with Go's panic.

## QK-0743 — StakePoolTicketFee's percentage conversion depends on the CPU

Spec: [10](specs/10-tx-construction.md). Source: wallet/txrules/poolfees.go:43-44,73-94

`int64(math.Floor(poolFee * 100.0))` of a NaN or of a value outside [-2^63, 2^63) is `0x8000000000000000` on amd64 (`CVTTSD2SQ`) and saturating, with 0 for a NaN, on arm64 (`FCVTZS`); the percentage comes from a VSP's advertised fee, and JSON can carry 1e300. Confirmed on amd64 by the oracle (`poolfee.int`; the arm64 model is checked when the oracle runs there). For negative or overflowing operands the quotient follows `big.Int`'s Euclidean `Div`, flooring `Rsh` and `Int64`, which keeps the low 64 bits of the magnitude and applies the sign; the oracle confirms all three on negative prices, fee terms, percentages and heights. The Euclidean correction of the truncated quotient changes the floored result only when the quotient lies within 2^-64 of a multiple of 2^64 without being one, which needs a divisor beyond 2^64 (a ticket price near ±2^62); random inputs never land there, so engineered cases pin it against Go for a negative divisor and for a positive divisor with a negative numerator beyond 2^127 (`shift_boundary_cases`, added 2026-11-19 after a review found that removing either correction passed every test but one unit test). Disposition: the big-integer semantics are reproduced (ADR-0012 Rule 1); the conversion gives amd64's answer on every target (Rule 9(a)), as `purse-dcrutil` does for `NewAmount` (QK-0512). On an arm64 oracle the differential excludes exactly those percentages and counts them; the frozen vectors pin amd64's answers for every platform.

## QK-0744 — NewUnsignedTransaction loops forever when the output total plus the fee overflows

Spec: [10](specs/10-tx-construction.md). Source: wallet/txauthor/author.go:95-120; wallet/udb/txmined.go:3100-3101; internal/rpc/rpcserver/server.go:1202-1241; wallet/createtx.go:143

The loop asks the input source for `targetAmount + targetFee`, both `int64`, without an overflow check. When the output total lies within the fee of `math.MaxInt64` the target wraps negative; the wallet's input source (`udb` `MakeInputSource`, `for currentTotal < target || target == 0`) then returns no inputs, `Amount` 0 is not below the negative target, `remainingAmount = -targetAmount` is below the fee, and the loop retries with the fee for a transaction with no inputs, which wraps again. The target never changes and the loop never ends, holding `lockedOutpointMu` (spec 10 §4.7) so that no other transaction can be authored. It is also not true that each retry raises the target (spec 10 §4.5): the first estimate assumes one P2PKH input, so a source answering with none makes the second target smaller. gRPC `ConstructTransaction` passes request amounts unchecked (`server.go:1202-1213`), so one output of `math.MaxInt64` atoms reaches it from an authenticated client; `SendOutputs` checks each output against `MaxAmount` (`wallet/wallet.go:4575-4580`), so the JSON-RPC send methods need about 4,400 outputs summing into the window. Confirmed with the oracle's scripted source (`tools/oracle/cmd/txauthor`, 2026-11-19): with outputs totalling `math.MaxInt64` at 10,000 atoms/kB, Go asks for -9223372036854773279 and then -9223372036854774939 on every call until the test source's call limit ends it. The wallet's own source and the RPC paths were traced by reading only, not run. Disposition (project owner, 2026-11-19; put under ADR-0012 Rule 11, since no rule names an endless loop, though Rule 2 names unbounded recursion): not reproduced. As proposed, it is treated as Rule 2(a): `purse-txauthor` returns an error, `txauthor.NewUnsignedTransaction: insufficient balance`, when `targetAmount + targetFee` overflows, with a PARITY row and a test of its own. *Implemented (2026-11-20), at another point than the ruling names:* `purse-txauthor`'s `new_unsigned_transaction` returns its own insufficient-balance error, `txauthor.NewUnsignedTransaction: insufficient balance` (kind `InsufficientBalance`, the loop's operation), as the entry proposed, at the point where a retry would ask the source for the target it was just asked for, without making that call. The condition the ruling names, an overflow of `targetAmount + targetFee`, was not adopted, for two reasons the frozen vectors show: Go ends normally after some overflowing targets (an output total of `math.MaxInt64` - 870 at 10,000 atoms/kB wraps the first target, the empty answer lowers the fee to 870, and Go asks for exactly `math.MaxInt64` and returns insufficient balance after its second call), so a check on the overflow would diverge where Go answers; and the same loop is reached without the target overflowing (QK-0753). *Confirmed (project owner, 2026-11-20): the condition as implemented, the insufficient-balance error where a retry would repeat the target just asked for, stands; QK-0753 falls under the same ruling, and loops with a period of two or more stay as in Go.* Without a wrapped sum each retry raises the target (the source's amount met the last target, so the remaining amount is at least the last fee and the new fee exceeds it), so a repeat needs a wrap; at a repeat Go's loop ends only if the source fails or answers the repeated target differently, and the wallet's default source answers a negative target, and its all-outputs wrapper (`OutputSelectionAlgorithmAll`, `wallet/createtx.go:118-126`) every target, with its previous answer (read, not run). Where a source does fail at the repeat (the scripted test source's call limit, or a database error on that call), Go ends with that error and the crate, which does not make the call, with insufficient balance. Every other answer is Go's, including the calls before the repeat. The wrap need not leave the remaining amount negative: with one output of `math.MaxInt64` - 3,000 at 10,000 atoms/kB and a source whose one input of `math.MaxInt64` atoms has a 1,000-byte signature script, the first target (`math.MaxInt64` - 470) does not wrap, the input covers it, the remaining 3,000 atoms are below the input's fee of 11,470, the retry for that fee wraps, and the source answers the wrapped target with the same input; Go asks for it forever (the oracle, 2026-11-19). Only gRPC's unchecked amounts and a source reporting more than any real balance reach that shape. Only a stall of period 1 is refused. It is the only one a source whose answer settles can cause (equal answers give equal retry targets; a cumulative source, the wallet's among them, settles within as many calls as it has outputs to add), but a source that answers each target afresh can make the targets alternate, for example nothing for the output total plus the one-input fee and a worthless input for any other target, and both Go and the crate then ask forever (`longer_cycles_keep_go_s_loop` in `src/author.rs`). Refusing every revisited target would diverge wherever such a source answers a revisit differently and Go ends. The differential and the frozen vectors keep Go's answers unchanged: where the crate refuses, `tests/common/mod.rs` `go_endless_loop` checks the error, then asks the scripted source for the repeated target until its call limit or `fail_at` ends it, checking that each answer equals the last, and compares the result, every target included, with Go's (45 of the 3,208 cases of `authoring_matches_go` at the default seed, 9 of them edge cases; the frozen file regenerated byte for byte unchanged when the divergence was introduced, then regenerated again with four more edge cases, two of the covering shape above, its boundary (one atom more of room, where Go ends with a transaction) and one of a wrapped change size, whose lines are the only change, 2026-11-19). `div_qk0744_endless_loop_is_an_error` (`tests/oracle.rs`) shows both behaviours on 4,393 outputs that `SendOutputs` accepts one by one and on the covering shape above: the crate's error after two calls, and Go, given a source without a call limit, answering nothing within five seconds; `stall_with_inputs_covering_the_outputs_is_insufficient_balance` (`src/author.rs`) pins the covering shape; `authoring_ends_without_a_call_limit` (`tests/properties.rs`) checks that a cumulative source over n UTXOs is asked at most n + 2 times, its call limit set one call beyond so that a loop reintroduced in the crate fails the bound instead of running on. An upstream-report candidate (decision D13).

*2026-12-02 (slice P9): run through the wallet's own input source for the first time. `individualSplit` checks no output, so its output total, the wrapped `int64` sum of count outputs of the per-ticket amount, reaches the loop in both ways, this entry's and QK-0753's. At 10,000 atoms/kB and one output, the oracle's `wallet.individual_split` does not answer within ten seconds for a total of `math.MaxInt64` or `math.MaxInt64` - 869, and answers with an insufficient balance at `math.MaxInt64` - 870: the edge is the fee of the transaction without inputs, which the retry uses, and not the 2,530 atoms of the first estimate. Three outputs of -3,074,457,345,618,258,603 atoms, whose sum wraps to `math.MaxInt64`, do not answer either. `purchaseTickets` passes the ticket price plus a ticket fee, which no network brings near it. dcr-purse's split returns `individualSplit: insufficient balance:: txauthor.NewUnsignedTransaction` (`split_totals_that_never_end_in_go_are_refused` in `crates/purse-udb/tests/oracle.rs`, Go beside dcr-purse; `totals_near_the_int64_ends_are_refused_where_go_never_ends` in `crates/purse-wallet/tests/split.rs`); no script holds such a split, since the Go side would not end.*

## QK-0745 — SignTxOutput panics on a pay-to-pubkey script whose key does not parse

Spec: [10](specs/10-tx-construction.md). Source: txscript/v4@v4.1.2/sign/sign.go:222-250; wallet/txauthor/author.go:205-226; wallet/wallet.go:3780-3784

`stdscript` classifies a pay-to-pubkey script by its shape (a 33- or 65-byte push of the right prefix, or a 32-byte push with the alternative signature type, then the check opcode) without parsing the key, while `ExtractAddrs` drops a key that does not parse. `sign` then indexes `addresses[0]` of an empty slice and panics with "runtime error: index out of range [0] with length 0" (on amd64; the oracle cuts the text after "out of range", ADR-0002), for a previous output script of that shape or for the redeem script of a pay-to-script-hash output. `AddAllInputScripts` passes both through. A redeem script reaches the wallet from `importscript` (`Wallet.ImportScript` stores it through `Manager.ImportScript`; whether that refuses such a script was not checked), and its P2SH address is then watched, so a payment to it makes the next spend panic: over gRPC and websocket the process ends (ADR-0012 Rule 2). Confirmed by the oracle (`sign` command, 2026-11-19) for the previous-script and the redeem-script case, in all four shapes (compressed and uncompressed ECDSA, Schnorr, Ed25519). Disposition: divergence under ADR-0012 Rule 2(a); `purse-txauthor`'s `add_all_input_scripts` returns the kind-less error "cannot sign a pay-to-pubkey script whose public key is not valid" at the same point (before any lookup for a previous script, after the redeem-script lookup for a P2SH one), inputs signed before it staying signed as in Go. Pinned by the `sign` differential and frozen vectors, where `tests/common/mod.rs` checks the crate's error before reporting Go's panic. dcroxide's `sign_tx_output` has the same unguarded index (its doc comment says so); a guard there is a proposed dcroxide change, queued by the project owner on 2026-11-19 (ADR-0006, addendum of that date).

## QK-0746 — Merging into a nested pay-to-script-hash signature script recurses until the stack overflows

Spec: [10](specs/10-tx-construction.md). Source: txscript/v4@v4.1.2/sign/sign.go:157-210,496-540,605-631; txscript/v4@v4.1.2/scriptbuilder.go:104,219; wallet/txauthor/author.go:214-219

`mergeScripts` handles a pay-to-script-hash output by taking the last push of the new signature script as the redeem script, classifying it, and recursing with the same two signature scripts. When that push is itself a pay-to-script-hash script, the recursion takes the same push again and never ends; Go's runtime stops it with "fatal error: stack overflow" and the process exits (not a recoverable panic). The exact condition: the previous output is pay-to-script-hash, plain or stake-tagged (`SignTxOutput` maps the stake types to their sub-type before merging), and its redeem script R1 is pay-to-script-hash, plain or stake-tagged, so that signing R1 looks up a second script X and returns it unsigned (`handleStakeOutSign` does this for the stake-tagged forms); the new signature script S is built as `AddOps(X)` then `AddData(R1)`, where a step that would exceed the 16384-byte script limit or the 2048-byte element limit records an error and is dropped with every later step, the script so far kept, and the error discarded; and S is nonempty and parses, the existing signature script is nonempty and parses, and the data of S's final opcode classifies as a plain version 0 pay-to-script-hash script (a stake-tagged one takes the default branch and returns). So the final push is usually R1, but when the push of R1 overflows the builder it is X's own last push, which a stake-tagged R1 can reach as well as a plain one; and an X that misaligns the pushes (`0x01`, `0x17`), does not parse after R1 is appended (`0x4d`), or is too long for `AddOps` leaves Go returning normally. Confirmed by the oracle: every case meeting the condition killed a fresh oracle process with that message, and Go answered every other nested case with the crate's transaction (`nested_p2sh_cases` in `signing_matches_go` and the frozen vectors, 2026-11-19); the oracle lowers Go's goroutine stack limit to 16 MB so that each such case ends in seconds, which changes only when the overflow is reported. Corrected 2026-11-19 after review: the first statement of this entry required only that R1 be plain pay-to-script-hash and that S parse, which refused cases Go signs (a misaligned or empty S) and missed a stake-tagged R1 whose X fills the builder, where dcroxide's `merge_scripts` then overflowed the Rust stack and aborted the process. Through `AddAllInputScripts` it is not reached at the pin, because every caller signs a transaction whose inputs carry nil signature scripts (`wallet/udb/txmined.go:3315`, `internal/rpc/jsonrpc/methods.go:4347`, `cmd/sweepaccount`); JSON-RPC `signrawtransaction` calls `sign.SignTxOutput` with the client's transaction and redeem scripts, which spec 18 owns. Disposition: divergence under ADR-0012 Rule 2(a), since `add_all_input_scripts` takes any transaction; it returns the kind-less error "cannot merge signature scripts of a pay-to-script-hash input whose redeem script is itself pay-to-script-hash" after the second script lookup, exactly when the condition holds, where Go goes on to recurse. dcroxide's `merge_scripts` recurses the same way and would overflow the Rust stack; a bound on that recursion is a proposed dcroxide change, which would also cover any shape this guard missed. An upstream-report candidate for the `signrawtransaction` path (decision D13).

## QK-0747 — Prev into a leaf emptied earlier in the write transaction returns nil

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:248-277 (`prev`), :187-208 (`last`), :212-244 (`next`, which skips empty leaves, bolt#450)

The path QK-0731 records for crafted files, reached here without one. Deleting every key of a leaf leaves an empty in-memory node until commit. `Next` steps over such a node, but `Prev` descends into it with `last`, sets the index to -1 and returns nil as if the bucket had no smaller key; a second `Prev` returns nil again, and `Next` then returns the key the walk started from. With 400 two-byte keys spread over three leaves, deleting keys 100 to 299 and seeking 300, `Prev` returns nil instead of 99. The emptied leaf must be one of several, so whether a bucket can reach it depends on bbolt's page size, and a dcrwallet database takes the page size of the host that created it: the bdb driver opens with `bolt.Open(path, 0600, nil)` (wallet/internal/bdb/db.go:321), bbolt's default is `os.Getpagesize()` (bbolt@v1.3.12/db.go:41, :255-258), and an existing file keeps the size recorded in its meta page (db.go:271-279). That is 4096 bytes on x86-64 Linux and Windows and 16384 on Apple silicon (spec 01 section 4.1). bbolt splits a leaf whose entries exceed a page into pieces of about half a page (`DefaultFillPercent`), so a bucket needs about four times as many entries to span two leaves at 16384 as at 4096: the 400 keys above (about 7.6 KiB of leaf elements) take three 4 KiB leaves but one 16 KiB leaf, where bbolt's `Prev` returns 99, as the store's does; at 16384 with 1600 keys, deleting 400 to 1199 and seeking 1200, it returns nil again. A read transaction never sees an empty leaf, and dcrwallet's reverse walk (`Rollback`'s block iterator) deletes only after the walk, so dcrwallet does not reach it. Found by the cursor-conformance test against the `boltcursor` oracle, and confirmed by a run (`div_qk0747_prev_into_an_emptied_leaf_is_nil`, crates/purse-store/tests/conformance.rs), at 4096-byte pages, which the oracle sets whatever the host's page size; the same script and its key-scaled form are run at 16384 and 65536 (`multileaf_defects_at_16_kib_pages`, `multileaf_defects_at_64_kib_pages`). The page-size dependence was found on 2026-11-19, when the macOS CI runner (16 KiB pages, which the oracle then took from the host) put the 400-key bucket in one leaf and bbolt answered as the store does. Disposition: not reproduced (accepted by the project owner, 2026-11-19); `purse-store`'s write cursor returns the key below (PARITY.md, `purse-store`).

## QK-0748 — Cursor Delete after Last on a bucket emptied in the transaction panics once a key is put

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:63-87 (`Last`), :137-152 (`Delete`), :367-383 (`keyValue`)

`Last` on a bucket whose root leaf is an empty in-memory node leaves the index at -1. After a Put into that bucket the node holds one element, so `keyValue`'s bounds check passes and a cursor `Delete` indexes element -1: runtime panic, index out of range [-1] (the `boltcursor` oracle reports the text cut after "out of range", ADR-0002). Minimal case: a one-key bucket, Delete of that key, Last, Put of another key, cursor Delete. It needs no second leaf, so unlike QK-0747, QK-0749 and QK-0750 it does not depend on the page size: the oracle panics at 4096, 16384 and 65536-byte pages alike. dcrwallet never calls a cursor's `Delete`, so it does not reach it. Found by the cursor-conformance test against the `boltcursor` oracle, and confirmed by a run (`div_qk0748_delete_after_last_on_an_emptied_bucket_panics`, crates/purse-store/tests/conformance.rs, also in `multileaf_defects_at_16_kib_pages` and `multileaf_defects_at_64_kib_pages`). Disposition: not reproduced, as the standing rule on Go panics requires (accepted by the project owner, 2026-11-19); `purse-store`'s cursor stands on nothing after `last` on an empty table and its `delete` removes nothing.

## QK-0749 — After Next runs off the end over leaves emptied in the transaction, Delete removes nothing and Prev repeats the entry

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:211-243 (`next`), :137-152 (`Delete`), :248-277 (`prev`), :367-383 (`keyValue`)

A sibling of QK-0747. `next` skips empty leaves, but when it climbs to the root without finding an entry it returns nil with its stack left on the last leaf it reached, which is an empty in-memory node when every key after the cursor was deleted earlier in the transaction. The cursor then stands on nothing rather than on the entry it ran off from: a cursor `Delete` calls `del` with `keyValue`'s nil key and removes nothing, and `Prev` climbs back out of the empty leaf to the last element of the leaf before it, the entry `Next` ran off from, returned a second time. With 400 two-byte keys spread over several leaves, deleting keys 200 to 399, seeking 199 and calling `Next` (nil): `Prev` returns 199 again and then 198; a `Delete` instead leaves 199 in the bucket. Whether it shows depends on the page layout: in that bucket at 4096-byte pages (leaves of keys 0 to 105, 106 to 211 and 212 to 399) it does when the deleted range starts at 200, 205 or 210 (every leaf after 199's empty), and not from 215 on. The layout follows the page size, which a dcrwallet database takes from the host that created it (QK-0747): at 16384 bytes the 400-key bucket is one leaf, and bbolt's `Prev` returns 198 and its `Delete` removes 199, as the store's do; with 1600 keys, deleting 800 to 1599 and seeking 799, it shows again. dcrwallet never calls a cursor's `Delete`, and its block iterator closes its cursor at the first nil (wallet/udb/txdb.go:369-430), so it does not reach it; the other cursor walks read at the pin stop at the first nil too, though not every one was traced. Found by review of the cursor-conformance rule and confirmed by a run through the `boltcursor` oracle (`div_qk0749_prev_after_next_over_emptied_leaves_repeats`, `div_qk0749_delete_after_next_over_emptied_leaves_removes_nothing`, crates/purse-store/tests/conformance.rs; frozen in `tests/data/cursor_vectors.jsonl`; at 4096-byte pages, and at 16384 and 65536 as they are and key-scaled in `multileaf_defects_at_16_kib_pages` and `multileaf_defects_at_64_kib_pages`). Disposition: not reproduced (accepted by the project owner, 2026-11-19); `purse-store`'s write cursor stays on the entry it ran off from, so `delete` removes it and `prev` returns the key below it, as it does when no leaf was emptied (PARITY.md, `purse-store`). The conformance rule does not compare a cursor's moves or `Delete` after such a `Next`.

## QK-0750 — Last on a bucket of several leaves emptied in the transaction never returns

Spec: [01](specs/01-walletdb-bbolt.md). Source: bbolt@v1.3.12/cursor.go:63-87 (`Last`), :248-277 (`prev`, which calls `first` at :262), :211-243 (`next`)

A sibling of QK-0747 and QK-0748. `Last` descends to the last leaf and, while that leaf is empty and the stack is deeper than the root, calls `prev`. When every key of a bucket that spans several leaves was deleted earlier in the transaction, `prev` walks the stack down to index 0 and calls `first`, which steps through the empty leaves with `next`; `next` returns at the root with its stack left on the last, empty leaf, so `Last`'s loop condition holds again and the loop never ends. A bucket of one leaf is not affected (the root leaf ends the loop), and neither is a bucket with one key left. So whether a bucket can reach it depends on the page size, which a dcrwallet database takes from the host that created it (QK-0747): 400 two-byte keys span three leaves at 4096-byte pages and hang, fit one leaf at 16384 (and are stored inline in the parent at 65536, under a quarter of a page), where `Last` returns nil at once, and hang again at 16384 with 1600 keys and at 65536 with 6400. `First`, `Seek` and `Prev` on the same emptied bucket return nil at once. A reverse walk without an upper bound starts with `Last` and hangs the same way. No dcrwallet code outside the bdb driver calls a cursor's `Last` at the pin (its reverse block iterator seeks past the end and steps back, wallet/udb/txmined.go:1903, spec 04 §5.1 item 3), so it does not reach it. Found by review and confirmed by a run: the `boltcursor` oracle given 400 keys, all deleted, then `last`, gives no answer and is killed by a time limit (`bbolt_last_on_an_emptied_multileaf_bucket_never_returns`, crates/purse-store/tests/conformance.rs, at 4096-byte pages; the other sizes in `multileaf_defects_at_16_kib_pages` and `multileaf_defects_at_64_kib_pages`); there is no Go answer for the frozen vectors to hold. Disposition: not reproduced (accepted by the project owner, 2026-11-19): an endless loop gives no answer anyone could depend on, which is how ADR-0012 Rule 2 treats a panic or unbounded recursion; `purse-store`'s `last` on an empty table returns `None` (PARITY.md, `purse-store`). Every oracle call of the conformance test has a time limit, so a script that reaches this fails naming QK-0750 instead of hanging.

## QK-0751 — GetMainChainCFilters does not check that its start block is in the main chain

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:499-543 (`GetMainChainCFilters`), :978-1010 (`GetMainChainBlockHashes`, which does check); callers wallet/discovery.go:185-196 (`addrFinder.find`, the slice at :194), :387-400

The comment says "If the start hash is not in the main chain, this function errors", but the code reads the start block's header from the `h` bucket, which also holds every header detached by a reorganisation (nothing prunes it), takes the height from that header, and returns the main chain's filters from that height on, with no check that the main-chain block at that height is the start block. `GetMainChainBlockHashes`, written the same way, compares the hashes and fails with `Invalid` "block %v not in main chain". So a detached start block yields the filters of whatever main-chain blocks stand at and above its height, not an error. In `addrFinder.find` the storage slice is `make([]*udb.BlockCFilter, tipHeight-int32(h.Height)+1)`, the height again from the possibly detached header, so a detached start block two or more blocks above the current tip (a reorganisation onto a branch of more work but at least two fewer blocks) makes the length negative and `make` panics (`makeslice: len out of range`). A detached start exactly one block above the tip gives length 0: `make` returns an empty slice, `GetMainChainCFilters`'s loop (`for storageUsed < len(storage)`) never runs, and `find` goes on with no filters and no error. Read from the source at the pin; the slice length alone was evaluated in a small Go program (tip 100: start 101 gives length 0, start 102 panics), `addrFinder.find` itself was not run. Found while designing `purse-store`'s height-keyed chain tables, which keep detached headers by hash (`ReadTx::header` finds one, as the `h` bucket does) and the main chain's hash index (`ReadTx::block_height`), so either behaviour can be built on them. Disposition: none yet; it is `purse-udb`'s and discovery's (Phases 3 and 5), the panic under ADR-0012 Rule 2 (an error where Go panics), the missing check to be decided with an oracle run.

*Placed (decided, project owner, 2026-11-29; [PHASE3-EXIT.md](PHASE3-EXIT.md), "Verdict", item 1): the store keeps reproducing Go (crate `txstore`, choice 3); the missing check is decided in Phase 5 with sync, address discovery being the only caller path.*

## QK-0752 — ExtendMainChain refuses a header stating 2^31 or more as "block 0 cannot be added"

Spec: [04](specs/04-txstore-behavior.md) (step 1 of `ExtendMainChain`). Source: wallet/udb/txmined.go:204-207 (`ExtendMainChain`)

`ExtendMainChain` converts the header's `uint32` height with `int32(header.Height)` and refuses a result below 1 with `Invalid` "block 0 cannot be added". A header stating 2^31 or more becomes negative, so it gets the same text as a second genesis block, before the parent or the height above the tip is looked at; at 2^31 - 1 the refusal is the ordinary "invalid height for next block". Only the text misleads: no such height is reachable by a real chain, and the refusal itself is right. Confirmed by a run: the `oprunner` oracle extending a one-block simnet chain with headers stating 2^31, 2^31 + 4, 2^32 - 2 and 2^32 - 1 gets `invalid operation: block 0 cannot be added` for each (`heights_past_int32_are_refused_as_extend_main_chain_refuses_them`, crates/purse-store/tests/store.rs, run live; no frozen vector). Disposition: reproduced; `purse-store`'s chain operations refuse such a header with the same kind and text, before the height the caller gives, and so never put a block above height 2^31 - 1 (PARITY.md, `purse-store`).

## QK-0753 — NewUnsignedTransaction also loops forever when the inputs exceed a wrapped output total by more than math.MaxInt64

Spec: [10](specs/10-tx-construction.md). Source: wallet/txauthor/author.go:95-120; wallet/udb/txmined.go:3100-3101; internal/rpc/rpcserver/server.go:1202-1213; wallet/wallet.go:4575-4580

The second path into QK-0744's loop. `remainingAmount := inputDetail.Amount - targetAmount` wraps too. With an output total of `math.MinInt64` (one output of that value, or outputs summing to 2^63, which the `int64` sum wraps to it), the target `math.MinInt64 + fee` does not overflow but is negative, the wallet's input source returns no inputs, and the remaining amount `0 - math.MinInt64` wraps to `math.MinInt64`, below any fee; the loop retries with the fee for no inputs, the next target is again negative, and from the second call on Go asks for the same target forever, holding `lockedOutpointMu`. In general the loop retries whenever the source's amount minus the wrapped output total exceeds `math.MaxInt64`: with the default source, whose answer to a negative target is empty, only for a total of exactly `math.MinInt64`; with the all-outputs wrapper, whose answer is the whole balance B, for any total in the B atoms above `math.MinInt64`. gRPC `ConstructTransaction` passes request amounts unchecked, negative ones included (`server.go:1202-1213`), so one output of `math.MinInt64` reaches it; `SendOutputs` refuses negative outputs and outputs above `MaxAmount` but not a total, so 4,393 outputs, 4,392 of `MaxAmount` and one of 172,036,854,775,808 atoms, summing to 2^63, reach it from the JSON-RPC send methods. Confirmed with the oracle's scripted source (`tools/oracle/cmd/txauthor`, 2026-11-19): with one output of `math.MinInt64` at 10,000 atoms/kB Go asks for -9223372036854773278 and then -9223372036854774938 on every call until the test source's call limit ends it (the frozen vectors, `edge_author_cases`, held these answers before this entry, under QK-0744), and with the 4,393 outputs, given a source without a call limit, Go answers nothing within five seconds (`div_qk0744_endless_loop_is_an_error`). The wallet's own sources and the RPC paths were traced by reading only, not run; whether the JSON-RPC send methods accept 4,393 outputs in one request was not checked. Disposition: divergence under ADR-0012 Rule 2(a), applying the owner's ruling on QK-0744 (2026-11-19) to the same loop reached through the other wrapped sum; the ruling's text names only the overflow of the output total plus the fee, so the owner's confirmation was requested. *Confirmed (project owner, 2026-11-20): this entry falls under the same ruling (QK-0744).* `new_unsigned_transaction` refuses it by the same check and with the same error as QK-0744, pinned by the same tests (`endless_loop_is_insufficient_balance` in `src/author.rs`). An upstream-report candidate with QK-0744 (decision D13).

*2026-12-02 (slice P9): run through the wallet's own input source, by `individualSplit`, which checks no output: one output of `math.MinInt64` atoms and two of 2^62, whose total wraps to it, do not answer within ten seconds in the oracle's `wallet.individual_split`, while one of `math.MinInt64` + 1 answers (`Policy`, the high fee). The tests are those of the note of this date under QK-0744.*

## QK-0754 — NewUnsignedTransaction can report a signed-size estimate above maxTxSize when the change size wraps

Spec: [10](specs/10-tx-construction.md). Source: wallet/txauthor/author.go:97-98, :114, :122, :155-156; wallet/txsizes/size.go (`EstimateOutputSize`, `EstimateSerializeSize`)

The size limit is checked against the estimate that counts a change output (`maxSignedSize > maxTxSize`, line 122), and when no change output is added the estimate is recomputed without it (line 155) and returned without a second check. Normally that estimate is the smaller of the two, so it is within the limit too. But `EstimateOutputSize(changeScriptSize)` is `8 + 2 + VarIntSerializeSize(uint64(size)) + size` in `int`, which wraps negative for a change size within about 19 of `math.MaxInt64`, and with it the estimate the limit is checked against: with no outputs, no inputs, a relay fee of 0, a limit of 0 and a change size of `math.MaxInt64` - 10, the check passes on a negative estimate, no change is added, and Go returns a 15-byte transaction with `EstimatedSignedSerializeSize` 15, above the limit of 0. Confirmed by the oracle (`tools/oracle/cmd/txauthor`, 2026-11-19; the case is in `edge_author_cases` and the frozen vectors). dcrwallet's change sources declare constants or the lengths of real scripts (the call-site trace of QK-0741), so no wallet path passes such a size; read, not run. Found when the cargo-fuzz target `txauthor` asserted the reported estimate within the limit and a review showed that Go and the crate both break it. Disposition: reproduced (ADR-0012 Rule 1; confirmed by the project owner, 2026-11-20); `purse-txauthor` gives Go's answer, and the frozen vectors and the differential compare it. The fuzz target asserts the limit for the reported estimate only where the change output's cost does not wrap.

## QK-0755 — Unlock opens the cached accounts' keys in map order

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:1559-1582

`Unlock` ranges over the account cache, a Go map, decrypting each cached account's private key; the first account whose key fails to decrypt or parse locks the wallet and is named in the error (`decrypt account <n> privkey: ...`). With two failing accounts the account named depends on map order. No account written by dcrwallet itself fails. Found by reading (spec 02 section 10 item 25); no input at the pin reaches two failing accounts, so there is no oracle run. Disposition: not reproduced (ADR-0012 Rule 3(a)): `purse_udb::Manager::unlock` opens the cached accounts in ascending account order, so the lowest failing account is named (PARITY.md, `purse-udb`). Pinned by `unlock_names_the_lowest_failing_account` in `crates/purse-udb/tests/properties.rs`: accounts 1 and 256, whose sealed private keys do not open, cached in that order and in the store's (256 first), make `Unlock` fail naming account 1 and leave the wallet locked.

## QK-0756 — HDKeysFromSeed and deriveCoinTypeKey leave the master and purpose keys in memory

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:2678-2689,2809-2826

`HDKeysFromSeed` zeroes the four keys it returns on an error, but never the master key it derives from the seed, nor the purpose key (`m/44'`) that `deriveCoinTypeKey` derives twice; both are left to the garbage collector, holding private key bytes and chain codes from which every key of the wallet derives. No output depends on it. Found by reading (spec 02 section 10 item 38). Disposition: not reproduced (no output changes, so no divergence a test can observe): every key in `purse_udb::addrmgr::hd_keys_from_seed` is a `purse_hdkeychain::ExtendedKey`, wiped when dropped, on success and error alike.

## QK-0757 — Address inserts leave stale per-account index entries

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressdb.go:907-926,1337-1350,1420-1449; wallet/udb/addressmanager.go:567-602,2330-2338

`putAddress` writes `addr[h]`, repoints the flat `addracctidx[h]` and adds `h` to the nested `addracctidx/<account>/` set, but never removes `h` from the set of the account the row belonged to before (spec 02 section 10 item 29). An address that is recorded again under another account, which only `RecordDerivedAddress` can do (QK-0044), stays in the old account's set: `ForEachAccountAddress` of that account still yields it, as an address of its new account, and when the old account is the reserved imported account `AccountProperties.ImportedKeyCount` still counts it. Confirmed by the oracle (2026-11-19): corpus script `07-imports` of `crates/purse-udb/tests/data/opscripts` records an imported key's public key as a derived address of account 0, then lists the imported account (the key as a derived address of account 0, at index 50), its properties (two imported keys counted) and the export's `[orphans]` (the entry, index `acctaddrs`), all equal; the generated scripts do the same at random. Disposition: reproduced (Rule 1: both results show on RPC surfaces, `getaddressesbyaccount` and the account's imported key count): `purse-udb`'s address insert adds the entry to `addr_by_acct_sha` and removes none.

## QK-0758 — AddrAccount and Address name a missing address in different forms

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:982-999,1007-1013,1016-1030

`Address` normalizes its argument before `loadAddress` formats the miss (`no address %s`), so a pay-to-pubkey address is named in its pay-to-pubkey-hash form; `AddrAccount` formats the miss with the argument as passed (`no address %v`), so the same address is named in its pubkey form (spec 02 section 10 item 42). Confirmed by the oracle (2026-11-19): the generated scripts of `crates/purse-udb/tests/oracle.rs` pass pay-to-pubkey addresses of keys a script may or may not have imported to both methods, and `07-imports` passes P2SH addresses of scripts it never imported. Disposition: reproduced (Rule 1: the texts reach RPC clients): `purse_udb::Manager::address` and `addr_account`.

## QK-0759 — RecordDerivedAddress records any branch

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:2320-2338

`RecordDerivedAddress` validates none of its arguments (spec 02 section 5.19): a branch other than 0 or 1 is written into the chained row, after which `Address` derives that branch's child, `MarkUsed` fails with `account branch <n>`, and a branch at or above 0x80000000 derives a hardened child only while unlocked. dcr-purse's store keeps a derived address's branch in one byte (`purse_store::AddrRow::Derived`). Call-site trace (Rule 5), `grep -rn RecordDerivedAddress` over decred.org/dcrwallet/v5 at 54b85b33: wallet/udb/addressmanager.go:2320 (the doc comment) and :2330 (the definition); no caller, in the wallet or its tests. Go's result is shown by the oracle (`divergences_from_go_are_as_recorded` in `crates/purse-udb/tests/oracle.rs`: branch 2 is recorded). Disposition: not reproduced (ADR-0012 Rules 4 and 5: the value can arise only from a Go caller, and there is none): `purse_udb::Manager::record_derived_address` refuses a branch other than 0 or 1 with `invalid operation: account branch <n>`, Go's text for that check in `MarkUsedChildIndex` and `SyncAccountToAddrIndex` (PARITY.md, `purse-udb`). The generated scripts record branches 0 and 1 only.

## QK-0760 — Addresses recorded before the SLIP0044 upgrade keep their legacy keys' HASH160 and resolve to the SLIP0044 child

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:736-866,890-948,1007-1030,2017-2053,2428-2468,2470-2523; wallet/discovery.go:852-890,952-975; wallet/wallet.go:1101-1160

The coin type upgrade checks only account 0's last-returned indexes and the last account; it neither refuses nor rewrites the address rows that `SyncAccountToAddrIndex` or `RecordDerivedAddress` recorded under the legacy coin type. Those rows stay keyed by the SHA-256 of the legacy child's HASH160 and hold only the path, so afterwards `Address`, `AddrAccount`, `ExistsHash160` and `PrivateKey` still find the legacy address and answer with the SLIP0044 child at the same path (another address, another key), while `ForEachAccountAddress` lists the SLIP0044 children at those paths, addresses that `Address` reports as `no address`. A later `SyncAccountToAddrIndex` records those children again under their own HASH160s, so the account's walk then lists each of them twice.

Reachability: every restore of a legacy-coin-type seed that discovery upgrades. Discovery records account 0's addresses on both branches up to the gap limit under the legacy coin type (wallet/discovery.go:852-890) before it upgrades (:952-975), which it does only when no account 0 address was found used; it then discovers again under the SLIP0044 coin type. No address this wallet handed out loses its key (the upgrade refuses a returned index), but an address an earlier instance of the same seed handed out, unpaid at the restore, is among the recorded rows. The wallet's transaction filter watches addresses derived from the current extended public keys (`watchHDAddrs`, wallet/wallet.go:1101-1160), so a later payment to it is not matched through the filter; if the transaction is recorded some other way, the lookups claim the output and `PrivateKey` hands out another address's key, so it cannot be spent, after a restart included. Either outcome is one W1 forbids (an address not recognised, funds unspendable after a restart), which is ADR-0012 Rule 7's trigger as written on 2026-11-18. A fresh restore of the seed would find the payment under the legacy coin type and skip the upgrade, so the funds are recoverable, but only by a user who knows to restore; that does not take the case outside Rule 7, which is decided by the outcome.

Confirmed by the oracle (2026-11-19): `coin_type_upgrade_rederives_legacy_rows` in `crates/purse-udb/tests/oracle.rs` syncs account 0 under the legacy coin type, records an imported key's public key as a derived address of account 0 (QK-0757), upgrades, reopens and unlocks, and pins Go's answers: `Address` of a legacy address returns the SLIP0044 child at its path, `PrivateKey` returns a key whose HASH160 is not the address's, `AddrAccount` and `ExistsHash160` claim the legacy address and the shadowed key, `Address` and `PrivateKey` of the SLIP0044 children fail with `no address`, the imported account still lists and counts the shadowed key, and after a later sync account 0's walk lists children twice. Disposition: not reproduced (ADR-0012 Rule 7): `purse_udb::Manager::upgrade_to_slip0044_coin_type` replaces, in the upgrade's transaction, every derived row of account 0 by the SLIP0044 child at the same branch and index (leaving a row already recorded for that child's HASH160, such as an imported key, in place), and removes every `addr_by_acct_sha` entry that pointed at a replaced row, the stale entries of QK-0757 in other accounts' sets included. A row at a hardened or invalid child, which only `RecordDerivedAddress` writes and which has no caller at the pin (QK-0759), is removed and not replaced. On regnet both coin types are 1 and the two account keys are the same key (QK-0046), so every row already derives from the new key and nothing is rewritten, as in Go (corpus script `13-regnet-upgrade-twice` records addresses before the upgrade and compares equal). Afterwards a legacy address is no address of the wallet, the SLIP0044 children at the recorded paths are, account 0's walk lists the same addresses as Go's after the upgrade (in the order of the new HASH160s) and each once after a later sync, and the exports' `[addresses]` hold the new rows (PARITY.md, `purse-udb`). Tested by `coin_type_upgrade_leaves_no_address_with_another_key` in `crates/purse-udb/tests/properties.rs` (random seeds and sync depths, a restart between the upgrade and the checks: every address account 0 claims is signed for with its own key; the hardened row and the stale entry are gone; an imported key at a SLIP0044 child is kept) and by the oracle test above. The live differential excludes this input and slightly more: the generated scripts draw no upgrade after any operation that may record an account 0 address, on every network and whether or not the operation recorded one (`tests/support/generator.rs`), and corpus script `11-cointype-upgrade-unlocked` records its addresses after the upgrade. Not tested: discovery itself (Phase 5), and the cost of the upgrade with a large address set (one walk of account 0's set and, when it holds a derived row, one walk of the whole `addr_by_acct_sha` table, plus one derivation per recorded row). Recorded here, not reported upstream (upstream reports are the owner's).

Residual case, pending owner until 2026-11-22 (ADR-0012 Rules 7 and 11; decided that day, below): the disposition removes the second of the two outcomes the Reachability paragraph names, not the first. After the upgrade nothing in the manager can derive or recognise a legacy address: the legacy coin type key is deleted in the upgrade's transaction (`crates/purse-udb/src/addrmgr/cointype.rs`, `delete_wallet_row::<CoinTypeLegacy>`), account 0's keys are the SLIP0044 ones, and every row recorded under the legacy key is replaced (`rederive_account_rows` in `crates/purse-udb/src/addrmgr/addresses.rs`). So a payment to a legacy address that an earlier instance of the seed handed out is, after the upgrade, neither recognised nor spendable until the seed is restored again. That is no regression from Go: Go's filter derives only from the current extended public keys (`watchHDAddrs`) and misses the payment too, and where Go records it some other way its lookups claim it and `PrivateKey` returns another address's key. A fresh restore recovers the funds in both. `coin_type_upgrade_leaves_no_address_with_another_key` (`crates/purse-udb/tests/properties.rs`) asserts this outcome after a reopen and unlock: `Address` of every legacy address fails with kind `NotExist` and `ExistsHash160` answers false. The alternative, which would close W1 for this case, keeps account 0's legacy sealed account keys and its legacy rows beside the SLIP0044 account, recognised and signed for under the legacy key, and never hands out a new legacy address. It is not written: it needs a second key set for account 0 in the store and in the logical export, lookups and `PrivateKey` that choose the key by row, and the wallet's transaction filter (Phase 5) to watch the legacy rows, without which the kept rows recognise no payment. Proposed: keep the disposition above for this slice and decide the alternative with discovery and the filter in Phase 5, where its recognition can be tested end to end. *(2026-11-22: not yet ruled on and the deferral not yet accepted. Rule 11 asks that the case be named in the change submitted for signing; the change that added this entry named QK-0760's fix but not this case, so the "pending owner" mark was added and the case named with the Phase 0 exit record, [PHASE0-EXIT.md](PHASE0-EXIT.md), section 3, which lists it as left and does not count it against D10.)* *Decided (project owner, 2026-11-22): deferred to Phase 5, as proposed. The disposition above stands for the address manager, and whether account 0's legacy keys and rows are kept after the upgrade is decided in Phase 5, with discovery and the wallet's transaction filter, as QK-0203 is; until then dcr-purse's outcome in this case is Go's, and `coin_type_upgrade_leaves_no_address_with_another_key` keeps asserting it.*

## QK-0761 — ConvertToWatchingOnly keeps every account's sealed private key

Spec: [02](specs/02-address-manager.md) section 5.9. Source: wallet/udb/addressdb.go:1483-1589 (`deletePrivateKeys`), wallet/udb/addressmanager.go:1167-1218

`deletePrivateKeys` collects only account rows of the version-1 type `actBIP0044Legacy` (0) to strip their private keys. At database version 26 every account row has type 1 (`actBIP0044`, written by upgrade 17) or 2 (imported voting), so no account row is rewritten and every account's sealed extended private key stays in the converted database; the parked SLIP0044 account 0 row (`main/slip0044acct0`) keeps its sealed private key too, since the function never looks at it. The private master key's parameters, the sealed private crypto key, both coin types' private keys and the imported keys' private halves are deleted. The keys left are sealed by the private crypto key the conversion deletes, so the converted file alone does not open them; a copy of the same wallet made before the conversion (a backup) holds that crypto key and opens them. Accounts whose private key is sealed by their own passphrase (`SetAccountPassphrase`, imported voting accounts, Argon2id) are not sealed by the deleted key and stay open to that passphrase (2026-11-22: confirmed by corpus script `23-voting-convert` as it then stood, where a BIP0044 account with its own passphrase and a voting account keep their sealed keys in Go's export and the voting account still unlocks; since the owner's decision below, by `a_conversion_removes_keys_bip0044_account_passphrases_seal` in `crates/purse-udb/tests/oracle.rs`, which opens the BIP0044 account's key from Go's export with its passphrase).

Confirmed by the oracle (2026-11-22): corpus scripts `18-convert-to-watching-only` and `19-convert-after-slip0044` and the generated watching-only scripts convert wallets with BIP0044 accounts, an imported xpub account, imported keys and scripts, on both coin types, and Go's exports keep every account's `encpriv` and the `slip0044acct0` row's while the `[masterkeys]` and `[cryptokeys]` private rows, the coin types' `encpriv` and the imported keys' `encpriv` are gone; the Rust exports are equal under the masked profile. Disposition: reproduced (Rule 1: the rows show in the logical export; what stays is sealed by a key no row of the converted wallet holds, so nothing secret moves to a new sink, Rule 6 does not apply to the keys sealed by the private crypto key). `purse_udb::Manager::convert_to_watching_only` leaves the account rows and the parked row as they are (`conversion_keeps_public_answers_and_removes_private_keys` in `crates/purse-udb/tests/properties.rs` checks the account rows unchanged and every other private key gone). The question this entry left open, whether a conversion should remove the private keys of accounts sealed by their own passphrase (which Go keeps openable in the converted file, and which Go's `UnlockAccount` still opens for an imported voting account of a watching-only wallet, by design, but not for a BIP0044 account given its own passphrase, which no API of a watching-only wallet opens), is decided (project owner, 2026-11-22; ADR-0012 Rules 6 and 11): disposition for those keys, not reproduced. `purse_udb::Manager::convert_to_watching_only` empties the sealed private key of every BIP0044 account that has Argon2id parameters and keeps the parameters, so `AccountHasPassphrase` still reports a passphrase, locked, and every reply is Go's; an imported voting account keeps its key, as in Go; keys sealed by the private crypto key stay as Go leaves them (reproduced, above) (PARITY.md, `purse-udb`); an account row whose key material does not decode is left as it is, as Go, which reads no key field of a current account row there, leaves it (`a_conversion_leaves_an_account_row_that_does_not_decode` in `crates/purse-udb/tests/properties.rs`). Go's side and dcr-purse's are pinned by `a_conversion_removes_keys_bip0044_account_passphrases_seal` (every operation equal; Go's export opens the account's key under its passphrase, dcr-purse's holds none, the exports otherwise equal) and `conversion_keeps_public_answers_and_removes_private_keys` in `crates/purse-udb/tests/properties.rs` (random wallets with accounts given their own passphrase and voting accounts: each row emptied or kept as the rule says, parameters kept, `AccountHasPassphrase` unchanged, live and after a reopen). Corpus script `23-voting-convert` no longer gives account 1 a passphrase, and no generator converts a wallet with an account passphrase (the passphrase generator converts none; the change generator's converted wallets set none).

The removal is from the store's rows, not from its file's pages (2026-11-22, found in review): redb writes a changed row to new pages and frees the old ones without clearing them, as bbolt does for Go (`freelist.free` records the freed page ids and leaves the pages; read from bbolt v1.3.12's source, no Go file scanned), so until later commits reuse those pages a converted file may still hold earlier copies of every value the conversion removes, on both sides: the key an account's own passphrase seals, and also the private master key's parameters and the sealed private crypto key, which the wallet's private passphrase opens, and with them every key that crypto key seals. A probe in review converted a simnet wallet whose account 1 had its own passphrase: the converted `wallet.redb` still held the account's 151-byte sealed key once, and it opened with the passphrase and the Argon2id parameters the export keeps; with a reopen and one more operation (`AccountProperties`) after the conversion, the copy had been overwritten. No row, reply, export or backup of the converted store holds a removed value (a backup, ADR-0018, is written from the rows into a new file): `a_conversion_leaves_no_removed_value_in_rows_or_a_backup` in `crates/purse-udb/tests/properties.rs` scans every row of every table and the backup's whole file over random wallets, and prints, without asserting, how many removed values the live file still holds: in its run at the default seed and case count, all 44 values removed from six wallets were still in the live files just after the conversion. Recorded under ADR-0012 Rule 6, not fixed here: the narrowest point that keeps a removed value out of the file is a rewrite of the store from its rows in place of the live file, a change of the store (ADR-0003, ADR-0018) that would serve every row a change replaces (a passphrase change's old sealed crypto key, in Go too), not the conversion alone. Proposed: keep the conversion as it is, its documentation saying that a backup of the converted store is the file without the removed keys; take up a rewrite of the store file with ADR-0018's restore work (Phase 8) if one is wanted. Brought to the project owner under ADR-0012 Rule 11. *Decided (project owner, 2026-11-24): left as it is until Phase 8, when the store file's lifecycle is designed. Until then stale copies of removed values may remain in freed pages of the store file after a conversion until later commits overwrite them, as in Go's bbolt file, and the conversion and its documentation stay as they are.*

## QK-0762 — createWatchOnly accepts an extended private key and seals it under the public passphrase

Spec: [02](specs/02-address-manager.md) section 5.4 step 3. Source: wallet/udb/addressmanager.go:3090-3216; callers walletsetup.go:315-356 (`promptHDPublicKey`, `createWatchingOnlyWallet`), internal/loader/loader.go:108-170 (`CreateWatchingOnlyWallet`), internal/rpc/rpcserver/server.go:2757-2770 (gRPC `CreateWatchingOnlyWallet`)

`createWatchOnly` parses its key string with `hdkeychain.NewKeyFromString` and never checks that the key is public. Given an extended private key (`dprv`, `tprv`, `sprv`), it stores the private key's string as account 0's public field, sealed by the public crypto key, so the wallet file holds a spending key that the public passphrase (by default the well-known `public`) opens; the wallet calls itself watching-only, yet `AccountExtendedPubKey` returns the private key's string, and through it the JSON-RPC `getmasterpubkey` and the logical export's `[accounts]` `xpub` field show it. Addresses are those of the matching public key, and `PrivateKey` still refuses (the account has no cached private key), so the wallet behaves as watching-only otherwise. Both callers pass the key as the user typed it: the `--create` prompt for a watching-only wallet trims spaces only, and the gRPC loader passes the request's string. Confirmed by the oracle (2026-11-22): corpus script `17-watching-only-private-key` (removed from the corpus with the owner's decision below) creates a testnet3 wallet from an account's `tprv` string (through the setup form `{"raw": ...}`, ADR-0002, added for this) and Go's `AccountExtendedPubKey` returns that `tprv` string, before and after a reopen, as does dcr-purse's; the exports are equal. The key is stored twice: in account 0's public field, sealed by the public crypto key, which the current public passphrase opens, and in account 0's private field, sealed by the private crypto key, whose master key `createWatchOnly` also derives from the public passphrase (wallet/udb/addressmanager.go:3129-3133, :3163-3171; QK-0037). A public `ChangePassphrase` re-seals only the public crypto key (:1135-1146), a private one is refused on a watching-only wallet, and `ConvertToWatchingOnly` returns at once on one, so a user who changes the public passphrase to protect the file re-protects only the first copy: the creation's public passphrase, by default `public`, keeps opening the second, and no call can re-protect or remove it. Confirmed (2026-11-22) by `public_change_leaves_account_0_open_to_the_creation_passphrase` in `crates/purse-udb/tests/oracle.rs`: on simnet, a wallet created from account 0's `sprv` with the public passphrase `public`, changed twice, gives that `sprv` string from account 0's private field under `public`, from Go's export and dcr-purse's alike (since the decision below, from Go's export alone), while `public` no longer opens the public master key. Disposition until 2026-11-22: reproduced, pending the owner (ADR-0012 Rule 11). Rule 6 is not clearly met: the key goes into the wallet file of the user who supplied it, and the replies that show it go to that wallet's authenticated clients (QK-0729's ruling), though a file protected only by the default public passphrase is a weaker sink than the user may expect of a watching-only wallet, and the second copy stays behind that passphrase even after the user changes it. Proposed then: refuse an extended private key in `create_watch_only` with kind `Invalid` and a text of dcr-purse's own, a divergence under Rule 6 recorded in PARITY.md; the copy a public change cannot re-protect makes the refusal the stronger choice, since after creation no call can take the key back out of the file. The alternative, neutering the key before storing it, would accept the input silently and keep a wallet Go could not have made.

Decided as proposed (project owner, 2026-11-22; ADR-0012 Rules 6 and 11). Disposition: not reproduced. `purse_udb::Manager::create_watch_only` refuses an extended private key with kind `Invalid` and the text `invalid operation: extended key must be an xpub`, the words dcrwallet's `Wallet.ImportXpubAccount` uses for the same refusal (wallet/wallet.go:3895-3896), Go's `createWatchOnly` having no such error (ADR-0011: dcr-purse's own text, ADR-0012 Rule 2(a)'s kind). The check follows the parse, so a key that does not parse fails with hdkeychain's error as in Go, and precedes every draw and write (PARITY.md, `purse-udb`). Go's side and dcr-purse's are pinned by `watching_only_creation_refuses_an_extended_private_key` in `crates/purse-udb/tests/oracle.rs` (on all four networks, for both coin types' account 0: Go creates the wallet and `AccountExtendedPubKey` returns the private key's string before and after a reopen; dcr-purse refuses; the same script from the neutered key is equal on both sides), by `public_change_leaves_account_0_open_to_the_creation_passphrase` (for the `sprv`, Go's export alone, whose private field the creation's public passphrase opens after two public changes, and dcr-purse's refusal), and by `watching_only_wallet_answers_as_the_seed_wallet` in `crates/purse-udb/tests/properties.rs` (the refusal, on every network and coin type, writes nothing even in a transaction that commits, and draws nothing from the random source, where the creation from the public key then draws Go's sizes: two salts and two crypto keys of 32 bytes, four nonces of 24). Corpus script `17-watching-only-private-key`, a setup only Go now accepts, was removed from the corpus with its frozen vector; its testnet3 case is one of the oracle test's eight. Go's `AccountBranchExtendedPubKey` on such a wallet returns a private branch key too (`tprv...`, seen in that script's vector), which dcr-purse, refusing the wallet, never holds. No generator draws a private key for a watching-only setup. Not tested: what Decrediton or other gRPC clients send (whether any lets a private key through).

## QK-0763 — PrivateKey of an imported key panics after ConvertToWatchingOnly until a reopen

Spec: [02](specs/02-address-manager.md) sections 5.9 and 5.18. Source: wallet/udb/addressmanager.go:1206-1213 (`ConvertToWatchingOnly` sets `m.cryptoKeyPriv = nil`), :2505-2511 (`PrivateKey` calls `m.cryptoKeyPriv.Decrypt` for an imported key row)

`ConvertToWatchingOnly` sets the manager's private crypto key to a nil interface. `PrivateKey` of an imported key's address does not check the lock state (QK-0040) and calls `Decrypt` on it, which dereferences nil and panics (`runtime error: invalid memory address or nil pointer dereference`). After a reopen `loadManager` gives the manager an all-zero key object again, and the same call fails with `Crypto` `decrypt imported privkey: cryptokey.Decrypt: invalid operation: missing nonce` (the conversion emptied the private half). Every other use of the private crypto key on a converted manager is behind a lock or watching-only check. Confirmed by the oracle (2026-11-22): `private_keys_after_a_conversion_answer_from_the_store` in `crates/purse-udb/tests/oracle.rs` (Go's runner records the recovered panic with kind `Panic`, for a key imported before the conversion and one imported after it). Reachability: `ConvertToWatchingOnly` has no production caller at the pin (spec 02 section 5.9; `grep -rn ConvertToWatchingOnly` over decred.org/dcrwallet/v5 at 54b85b33 finds the definition, wallet/addresses_test.go:135 and wallet/udb/addressmanager_test.go:1172), so no RPC reaches the panic. Disposition: not reproduced (ADR-0012 Rule 2(a)): `purse_udb::Manager::private_key` opens an imported key with the zero key whenever it holds no private crypto key, so on a converted manager it returns, before and after a reopen, the error Go returns after one (PARITY.md, `purse-udb`). The generated watching-only scripts draw no `PrivateKey` between a conversion and the next reopen (QK-0764 is the other reason).

## QK-0764 — After ConvertToWatchingOnly a private derivation's error depends on the account cache

Spec: [02](specs/02-address-manager.md) sections 5.9 and 5.18. Source: wallet/udb/addressmanager.go:1200-1203 (`ConvertToWatchingOnly` empties every cached account's `acctKeyEncrypted`), :438-456 (`deriveKey`), :475-541 (`loadAccountInfo` reads `acctKeyEncrypted` from the row), wallet/udb/addressdb.go:1500-1543 (QK-0761: the rows keep their sealed private keys)

`ConvertToWatchingOnly` empties the sealed private key of every account in the manager's cache, while the database keeps every account's (QK-0761). `deriveKey` with a private request on an account without a private key distinguishes the two: an empty sealed key gives the plain error `no private key for <name>/<branch>/<index>` (no kind), a sealed key gives `Locked` with the account's name (QK-0030's text, `wallet locked: <name>`). So after a conversion, `PrivateKey` of a derived address answers `no private key for ...` for an account that was in the cache at the conversion, and `wallet locked: <name>` for one first loaded after it, and for every account after a reopen; which accounts are cached depends on every earlier call, write transactions included. Confirmed by the oracle (2026-11-22): `private_keys_after_a_conversion_answer_from_the_store` in `crates/purse-udb/tests/oracle.rs` (account 1, cached before the conversion: `no private key for second/0/2`; account 0, first loaded after it: `wallet locked: default`; account 1 after a reopen: `wallet locked: second`), and a generated watching-only script of the first 2,000-script campaign (seed `0x11220001`, script 683: account 0 cached by the coin type upgrade before the conversion), found before the generator excluded the input. Reachability: as QK-0763, no production caller of `ConvertToWatchingOnly` at the pin. Disposition: not reproduced (dcr-purse's memory follows its store, ADR-0002 decision item 2 and QK-0733; the cache of `purse_udb::Manager` differs from Go's anyway, since it caches only from read snapshots and drops account 0 at the coin type upgrade, QK-0043, so Go's answer could not be followed call for call): `purse_udb::Manager::convert_to_watching_only` leaves the cached accounts' sealed private keys as the store has them, so every account answers `wallet locked: <name>`, Go's answer after a reopen (PARITY.md, `purse-udb`). Go's live answer is pinned by the oracle test above; the generated watching-only scripts draw no `PrivateKey` between a conversion and the next reopen.

## QK-0765 — ImportVotingAccount panics after ConvertToWatchingOnly until a reopen

Spec: [02](specs/02-address-manager.md) sections 5.9 and 5.14. Source: wallet/udb/addressmanager.go:1206-1213 (`ConvertToWatchingOnly` sets `m.cryptoKeyPriv = nil`), :2290-2294 (`importAccount` calls `m.cryptoKeyPriv.Encrypt` whatever the lock state, QK-0041)

`importAccount` first seals the voting account's private key under the manager's private crypto key in whatever state it is in (QK-0041). After a live `ConvertToWatchingOnly` that key is a nil interface, and the call dereferences nil and panics (`runtime error: invalid memory address or nil pointer dereference`); after a reopen `loadManager` gives the manager an all-zero key object again, the seal succeeds, and the import with it (`ImportVotingAccount` accepts watching-only wallets). Confirmed by the oracle (2026-11-22): `account_keys_after_a_conversion_answer_from_the_store` in `crates/purse-udb/tests/oracle.rs` (Go's runner records kind `Panic`; after the reopen corpus script `23-voting-convert` imports one on both sides). Reachability: as QK-0763, no production caller of `ConvertToWatchingOnly` at the pin (`grep -rn ConvertToWatchingOnly` over decred.org/dcrwallet/v5 at 54b85b33: the definition, wallet/addresses_test.go:135, wallet/udb/addressmanager_test.go:1172). Disposition: not reproduced (ADR-0012 Rule 2(a)): `purse_udb::Manager::import_voting_account` seals under the zero key whenever it holds no private crypto key, so it imports on a converted manager before and after a reopen, as Go does after one (PARITY.md, `purse-udb`). The generated scripts convert no wallet that then imports a voting account (the passphrase generator converts none).

## QK-0766 — ConvertToWatchingOnly keeps keys that account passphrases opened, and empties cached voting accounts' sealed keys

Spec: [02](specs/02-address-manager.md) sections 5.9 and 5.15. Source: wallet/udb/addressmanager.go:1187-1203 (`ConvertToWatchingOnly`: `if !m.locked { m.lock() }`, then every cached account's `acctKeyEncrypted` emptied), :1590-1649 (`UnlockAccount`), :2241-2318

`ConvertToWatchingOnly` locks the manager only if the wallet is unlocked, though its comment says it removes all clear text private key material. A key that `UnlockAccount` opened while the wallet was locked, of a BIP0044 account with its own passphrase or of a voting account, stays in memory: afterwards `AccountHasPassphrase` reports the account unlocked and `AccountExtendedPrivKey` and `PrivateKey` answer with it, on a wallet that calls itself watching-only. For a BIP0044 account (below the reserved imported account) nothing can drop it again until the manager closes: the wallet's `Lock` and `LockAccount` both refuse a watching-only wallet. And since every cached account's sealed private key is emptied in memory while the store keeps it (QK-0761, QK-0764), a voting account that was cached and locked at the conversion fails to unlock until a reopen (`Crypto` `ciphertext too short (len 0) to encode nonce and MAC tag`), where an uncached one, or any after a reopen, unlocks. Confirmed by the oracle (2026-11-22): `account_keys_after_a_conversion_answer_from_the_store` in `crates/purse-udb/tests/oracle.rs` (account 1 and voting account 0x80000000 unlocked by their passphrases while the wallet is locked: Go reports both unlocked and returns both private keys after the conversion; voting account 0x80000001, cached locked: Go's unlock fails; after a reopen Go reports both locked and unlocks 0x80000001). Reachability: as QK-0763, no production caller of `ConvertToWatchingOnly` at the pin. Disposition: not reproduced (ADR-0012 Rule 5, the call-site trace being QK-0763's and QK-0765's: no caller outside tests, so no surface shows the difference; and dcr-purse's memory follows its store, QK-0733): `purse_udb::Manager::convert_to_watching_only` locks the manager whatever its state, dropping every key an account passphrase opened, and leaves the cached accounts' sealed keys as the store has them, so every account answers as Go's do after a reopen (PARITY.md, `purse-udb`; `conversion_erases_secrets` in `crates/purse-udb/src/addrmgr/mod.rs`). Go's live answers are pinned by the oracle test above; the passphrase generator converts no wallet, and corpus script `23-voting-convert` converts an unlocked wallet with no voting account cached. *Decided (project owner, 2026-11-22; ADR-0012 Rules 6 and 11): the private key a BIP0044 account's own passphrase seals is also removed from the store's rows by the conversion, its Argon2id parameters kept; an imported voting account keeps its key; see QK-0761's disposition of that date (and its note on the file's freed pages, which may keep earlier copies until reused) and PARITY.md, `purse-udb`.*

## QK-0767 — After the SLIP0044 upgrade, an account 0 with its own passphrase can never be unlocked

Spec: [02](specs/02-address-manager.md) sections 5.11 and 5.15, section 9 item 27. Source: wallet/udb/addressmanager.go:736-866 (`UpgradeToSLIP0044CoinType`), wallet/udb/addressdb.go:956-1006 (`putNewBIP0044Account` writes `kdf-params` only for an account that carries them, :998-1003), :1037 (`acctVarKDF`); callers wallet/cointype.go:23-36, wallet/discovery.go:952-975, internal/rpc/jsonrpc/methods.go:5729 (`setaccountpassphrase`), internal/rpc/rpcserver/server.go:3868-3905

The coin type upgrade rewrites account 0 from the parked SLIP0044 row, whose private key is sealed by the private crypto key, through `putNewBIP0044Account`, which leaves the account's `kdf-params` alone when the written account carries none. An account 0 given its own passphrase before the upgrade keeps its Argon2id parameters over a private key they do not seal: `AccountHasPassphrase` reports a passphrase, the wallet's `Unlock` skips the account (it has parameters), `UnlockAccount` fails with `invalid passphrase` whatever the passphrase (the blob does not authenticate under any Argon2id key), and `SetAccountPassphrase` cannot remove the parameters (the account must be unlocked first). Until the manager closes, its cache holds the key the upgrade opened if the wallet was unlocked; after a restart no call signs for account 0, and every address it hands out after the upgrade receives funds the wallet cannot spend (a restore from the seed recovers them). Reachability: `setaccountpassphrase` (JSON-RPC or gRPC) on account 0 of a wallet still on the legacy coin type, before discovery upgrades it (`wallet/discovery.go:952-975` upgrades when no account 0 address was found used). Confirmed by the oracle (2026-11-22): `coin_type_upgrade_drops_account_0s_own_passphrase` in `crates/purse-udb/tests/oracle.rs` (after the upgrade and a reopen, Go's `AccountHasPassphrase` reports `(true, false)`, `UnlockAccount` with the account's passphrase fails with `invalid passphrase`, `AccountExtendedPrivKey` and `PrivateKey` of an account 0 address fail with `Locked`, and removing the passphrase fails with `Locked`). Disposition: not reproduced (ADR-0012 Rule 7: funds unspendable after a restart): `purse_udb::Manager::upgrade_to_slip0044_coin_type` writes account 0's key material without Argon2id parameters, so after the upgrade account 0 is protected by the wallet passphrase, as the parked row is, and its own passphrase is gone (PARITY.md, `purse-udb`). The upgrade's other answers are Go's, and both sides are pinned by the oracle test above; the generated passphrase scripts draw no upgrade after a `SetAccountPassphrase` of account 0. Open for the owner: the upgrade drops a protection the user asked for without saying so. The alternatives are to refuse the upgrade while account 0 has its own passphrase (discovery then reports an error on every run until the passphrase is removed), or to seal the SLIP0044 key under the account's passphrase when the account is unlocked at the upgrade and refuse otherwise. Proposed: keep the disposition above (the key stays as protected as every other account's), and have the wallet crate's discovery (Phase 5) log that account 0's passphrase was removed. *Decided (project owner, 2026-11-22): the fix stands, and the upgrade still succeeds; that an account passphrase was dropped is reported to the caller through the operation's result. `purse_udb::Manager::upgrade_to_slip0044_coin_type` returns `true` when account 0 had a passphrase of its own, which it removed, and `false` otherwise, valid once the caller's transaction commits; Go's call returns only an error. The operation scripts carry the report as the upgrade's result `{"passphrase_dropped": true}` (otherwise `null`, Go's result), and `oprunner` states the same report from Go's state, reading account 0's `kdf-params` from the bucket before the call without the Manager, so the record of the upgrade is equal on both sides wherever Go answers. Pinned by `coin_type_upgrade_drops_account_0s_own_passphrase` in `crates/purse-udb/tests/oracle.rs` (the report on both sides; a passphrase set and removed before the upgrade reports nothing, every operation and the exports equal) and `coin_type_upgrade_reports_a_dropped_passphrase` in `crates/purse-udb/tests/properties.rs` (the report exactly when account 0 had its own passphrase, in a transaction that rolls back as in one that commits; no passphrase afterwards, live and after a reopen; a second upgrade refused, writing nothing). How discovery tells the user is the wallet crate's (Phase 5). Not decided by this ruling, and still open: the alternative of refusing the upgrade while account 0 has its own passphrase.*

## QK-0768 — ChangePassphrase accepts an empty new private passphrase, which creation refuses

Spec: [02](specs/02-address-manager.md) section 5.8 step 3, section 10 quirk 34. Source: wallet/udb/addressmanager.go:1038-1155 (`ChangePassphrase`), :2903-2905 (`createAddressManager` refuses an empty private passphrase); callers wallet/wallet.go:1866-1881 (`ChangePrivatePassphrase`), internal/rpc/jsonrpc/methods.go:5595-5612 (`walletpassphrasechange`), internal/rpc/rpcserver/server.go:1551-1583 (gRPC `ChangePassphrase`, which substitutes the default only for an empty public passphrase)

`ChangePassphrase` checks neither passphrase: a new private passphrase that is empty, or equal to the old one, is accepted, and the private crypto key is sealed under a key scrypt derives from the empty string. Creation refuses an empty private passphrase (`invalid operation: private passphrase may not be empty`), so the change makes a wallet creation could not have made: anyone holding the wallet file can then open every private key with the empty passphrase, and `Unlock` accepts it. Both RPC front ends pass the user's input through: JSON-RPC `walletpassphrasechange` and gRPC `ChangePassphrase` with key `PRIVATE`. Confirmed by the oracle (2026-11-22): corpus script `24-change-passphrase`, as it then stood, changes the private passphrase to the empty one, reopens, unlocks with it and changes it back, and changes it to the same passphrase, with equal results and exports on both sides; the generated passphrase-change scripts draw empty and repeated new passphrases. Disposition until 2026-11-22: reproduced, pending the owner (ADR-0012 Rule 11): the passphrase is the user's choice and the key stays in the user's own file (Rule 6 is not clearly met), but the result contradicts creation's own rule. Proposed then: keep Go's behaviour in `purse-udb` and have the RPC layers (Phase 7) refuse an empty new private passphrase with creation's text, or refuse it in `change_passphrase` itself, a divergence under Rule 6 recorded in PARITY.md.

Decided (project owner, 2026-11-22; ADR-0012 Rules 6 and 11): `ChangePassphrase` refuses an empty new private passphrase with the error wallet creation gives for an empty private passphrase. Disposition: not reproduced. `purse_udb::Manager::change_passphrase` refuses it with kind `Invalid` and `invalid operation: private passphrase may not be empty` after Go's own checks (a private change on a watching-only wallet, then the old passphrase), so every change Go refuses is refused with Go's error, and before any draw or write; an empty new public passphrase is accepted, as in Go (PARITY.md, `purse-udb`). Go's side and dcr-purse's are pinned by `an_empty_new_private_passphrase_is_refused` in `crates/purse-udb/tests/oracle.rs` (Go accepts the change, and afterwards the empty passphrase unlocks its wallet across a reopen and the old one does not; dcr-purse refuses, and the old passphrase still unlocks it; a wrong old passphrase with an empty new one, and a public change to the empty passphrase, are equal on both sides, as are the masked exports; the records' `drawn` shows Go's accepted change drawing and dcr-purse's refusal drawing nothing, the Rust runner counting what the manager's source hands out) and by `passphrase_changes_follow_gos_rules` in `crates/purse-udb/tests/properties.rs` (the refusal writes nothing, draws nothing from the manager's random source and keeps the lock state, where every successful change draws Go's sizes). Corpus script `24-change-passphrase` no longer changes the private passphrase to the empty one (it keeps a refused empty change with a wrong old passphrase), and the generated passphrase-change scripts draw an empty new private passphrase only where Go also refuses it. Not tested: what Decrediton sends for an empty field.

## QK-0769 — walletpubpassphrasechange tests its error with errors.Is's arguments swapped

Spec: [17](specs/17-jsonrpc-methods-part1.md) section 3 (`walletpubpassphrasechange`). Source: internal/rpc/jsonrpc/methods.go:5700-5713 (`walletPubPassphraseChange`), :5595-5612 (`walletPassphraseChange`, the correct form), internal/rpc/jsonrpc/errors.go:16-50 (`convertError`); errors/errors.go:330-343

`walletPubPassphraseChange` checks `errors.Is(errors.Passphrase, err)` where `walletPassphraseChange` checks `errors.Is(err, errors.Passphrase)`. With the arguments swapped the standard library asks whether the kind `Passphrase` is or wraps the returned `*errors.Error`, which it never is (a `Kind` has no `Is` or `Unwrap` method and is never equal to a pointer), so the branch that answers `ErrRPCWalletPassphraseIncorrect` with the message `incorrect passphrase` is dead. A wrong old public passphrase falls through to the server's `convertError`, which finds the kind `Passphrase` and gives the same code, -14, with the error's own text (`wallet.ChangePublicPassphrase: secretkey.DeriveKey: invalid passphrase`) as the message. Read from the source at the pin; not run. Disposition: open, for the JSON-RPC methods (Phase 7): reproduced by default (ADR-0012 Rule 1: the message a client sees), unless the owner prefers `walletpassphrasechange`'s message for both. `purse-udb` returns the address manager's error, which both handlers receive. *Decided (project owner, 2026-11-22): decided in Phase 7, when the JSON-RPC methods are written, reproduced by default.*

## QK-0780 — An unmined coinbase or treasury spend makes InsertMemPoolTx refuse every vote

Spec: [04](specs/04-txstore-behavior.md) (Q-13). Source: wallet/udb/txunmined.go:43-83 (`InsertMemPoolTx`'s double-spend check, every input), :103-114 (the unmined-inputs rows, a vote's stakebase skipped); wallet/udb/txmined.go:1352-1358, txunmined.go:149-173 (`removeDoubleSpends`, every input); internal/compat/compat.go:19 (`IsEitherCoinBaseTx`); callers wallet/chainntfns.go:890-914 (`VoteOnOwnedTickets` records every vote of a block in one transaction after publishing them), :436-458 (`processTransactionRecord`)

A consequence of QK-0087's null outpoint. `InsertMemPoolTx` records the null previous outpoint of any unmined transaction that is not a vote in the unmined-inputs index, so a coinbase, a treasurybase or a treasury spend recorded unmined holds it. Its double-spend check looks up every input of the transaction being inserted, a vote's stakebase included, whose previous outpoint is that same null outpoint (the skip applies only to the rows written afterwards). The spender found is not a vote, so the vote-eviction exception does not apply, and every vote is refused with `DoubleSpend` (`<vote> conflicts with <coinbase> by double spending 0000…0000:4294967295`) for as long as the coinbase or treasury spend stays unmined. A second such transaction is refused the same way (QK-0087's own case). In the other direction `InsertMinedTx` of a vote (or of any coinbase) passes its null input to `removeDoubleSpends`, which removes the unmined coinbase or treasury spend, and the transactions spending it, from the unmined set. Confirmed by the oracle (2026-11-22) on all four networks: `an_unmined_coinbase_conflicts_with_votes` in `crates/purse-udb/tests/oracle.rs` (an unmined coinbase, a vote on the tip refused with `DoubleSpend`, a second coinbase refused, the vote mined into the tip removing the first coinbase, the second then accepted); the generated transaction store scripts draw unmined coinbases and votes. The same test runs the treasury-spend case on all four networks (an unmined treasury spend paying a wallet address, a vote refused with `DoubleSpend` against it, a second treasury spend refused, the vote mined into the tip removing the first, and `Rollback` dropping it once mined, QK-0087); a treasurybase was not run. Reachability, read from the source and not run against a wallet: dcrd keeps coinbases and treasurybases out of its mempool, so the realistic case is a treasury spend paying a wallet address, which the wallet records unmined while it waits in the mempool for its voting window. `VoteOnOwnedTickets` publishes a block's votes and then records them all in one `walletdb.Update`; one refused vote abandons the records of all of them and returns the error, so the wallet holds none of its own votes as unmined until each is mined, and the mined vote then removes the treasury spend's unmined record. No funds are lost (the votes are published first; the treasury spend is recorded again when mined). Disposition: reproduced (ADR-0012 Rule 1): `purse_udb::txstore::TxStore::insert_mem_pool_tx` and `insert_mined_tx` look up the same inputs; pinned by the oracle test above. Whether it is an upstream-report candidate as a reproduced defect that harms dcrwallet's users (ADR-0012, "Relation to D13") is the project owner's to judge. *Judged (project owner, 2026-11-22): an upstream-report candidate.*

## QK-0781 — A transaction recorded mined in two blocks becomes mined and unmined at once after a Rollback

Spec: [03](specs/03-txstore-formats.md) I7, [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:1213-1375 (`InsertMinedTx`: `existsTxRecord` keyed by transaction and block, so another block's record is not found), :1874-2240 (`Rollback` puts every record of a detached block into the unmined set), txunmined.go:23-34 (`InsertMemPoolTx` refuses only through `latestTxRecord`); wallet/udb/txquery.go (`ExistsTxMinedOrUnmined` and `TxBlockHeight` look at the unmined set first)

Spec 03's invariant I7, that a transaction is never unmined while a mined record of it exists, is not kept by `InsertMinedTx`: its record key holds the block, so inserting one transaction into two main-chain blocks records it in both, and a `Rollback` of the higher block returns it to the unmined set (with its unmined-inputs rows) while the lower block keeps its record. Afterwards `ExistsTxMinedOrUnmined` answers unmined only, `TxBlockHeight` answers −1, `UnminedTxs` and `RangeTransactions` list it in both places, and `InsertMemPoolTx` of it answers `Exist`. Confirmed by the oracle (2026-11-22) on all four networks: `a_transaction_mined_twice_and_rolled_back_is_mined_and_unmined` in `crates/purse-udb/tests/oracle.rs`; the generated transaction store scripts insert transactions into lower blocks as well as the tip. Reachability, read from the source and not run against a wallet: a consensus-valid chain never holds one transaction in two blocks (the second would spend the first's inputs again), and the wallet inserts a transaction mined only into the block whose transactions it is processing, so only a caller passing a block that does not hold the transaction reaches it. Disposition: reproduced (ADR-0012 Rule 1; decided, project owner, 2026-11-22): `purse_udb::txstore::TxStore::insert_mined_tx` and `rollback` key and move records as Go does (crate `txstore`, "Rows", which does not list I7 among the invariants it checks). Spec 03's I7 is corrected by this entry (ADR-0012 Rule 12). *Seen by the selection slice (2026-11-24): with the output credited at the lower block and then, after the `Rollback`, credited again by an `AddCredit` without a block, the outpoint is an unspent output and an unmined credit at once, the rows of QK-0734, and the clients see it twice: `UnspentOutputs` lists it twice, both times as unmined; `AccountBalances` counts it twice (10,000 atoms spendable and in total for one 5,000-atom output); and `SelectInputs` at depth 0 selects it twice, also for a 6,000-atom target, a transaction no network accepts (`MakeInputSource` walks the unspent outputs and then the unmined credits, and its `seen` set, filled only by the random phase, which never runs at depth 0, does not stop the second; txmined.go:3101-3168, in `MakeInputSource` at 3030-3351). At depth 1 the unmined credit is not walked and the output is selected once. A credit added at the higher block before the `Rollback` gives no such rows: it rewrites the outpoint's unspent row, which the `Rollback` deletes as it moves that credit to the unmined set, leaving the lower block's credit without one (listed, counted and selected once). Confirmed by the oracle (2026-11-24) on simnet: `a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice` in `crates/purse-udb/tests/oracle.rs`, both sequences, every record and the final exports equal and Go's results pinned; on the Rust side under the property tests' row, query, selection and reopen checks by `a_transaction_mined_twice_and_rolled_back_is_selected_twice_as_go_does` in `crates/purse-udb/tests/txstore.rs`. The random sequences of `random_sequences_keep_the_row_invariants` reach the state at some seeds (a recorded transaction inserted into a lower recorded block, the higher block rolled back, then a credit without a block), and their selection checks take such an outpoint twice, as Go does. QK-0734's fix (PARITY.md, `purse-udb` transaction store, item (23)) merges an unmined copy only when stake validation revalidates its record, so it does not reach this state, which stays reproduced under the decision above. Reachability is as above: the wallet makes an `AddCredit` without a block only after `InsertMemPoolTx` has accepted the transaction (wallet/chainntfns.go:450-456, wallet/createtx.go:258-261), which refuses it in this state, so only a caller of the store that does neither reaches the doubled output.* *Decided (project owner, 2026-11-25): an upstream-report candidate under ADR-0017, beside QK-0734, with `a_transaction_mined_twice_and_rolled_back_is_listed_counted_and_selected_twice` as its sequence; it stays reproduced. The candidate table only marks it; reporting is the project owner's, delivered privately.*

## QK-0782 — Invalidated credits left by Rollback come back when their block is connected again

Spec: [04](specs/04-txstore-behavior.md) (Q-5). Source: wallet/udb/txmined.go:2018, 2104 (`Rollback` reads only `c` and `d`), :631-765 (`stakeValidate` moves every `ic` row of the block's regular transactions back to `c` with an unspent entry), :203-272 (`ExtendMainChain` writes a new, empty block record)

A consequence of QK-0081. The `ic` and `id` rows `Rollback` leaves are keyed by transaction, height and block hash. When the same block is connected again (the same header, so the same hash; a reorganisation back to the old chain), the block record is new and lists no transaction, so nothing reads the rows; but once the transaction is recorded mined in that block again (`InsertMinedTx`, which moves it from the unmined set, where `Rollback` put it without unmined credits) and the block is disapproved and then approved again, `stakeValidate` finds the old `ic` rows under that block and moves them to `c` with unspent entries, beside any credits recorded since, and moves the old `id` rows to `d`, spending their credits again. Confirmed by the oracle (2026-11-23) on simnet: `invalidated_credits_of_a_detached_block_do_not_come_back` in `crates/purse-udb/tests/oracle.rs` (a transaction's credit invalidated with its block, the block rolled back and connected again, the transaction mined in it again, the block disapproved and then approved: Go then holds one unspent output, an account balance of the old credit's 900 atoms and that credit in `TxDetails`, where dcr-purse holds none; every record before the approval is equal). dcr-purse deletes the rows at the rollback (QK-0081's disposition), so the old credits never come back. Disposition: a consequence of the decided divergence of ADR-0003 Decision item 5 (PARITY.md, `purse-udb`), whose premise that the difference shows to no client this entry contradicts; whether the item stands was put to the project owner (ADR-0003, note of 2026-11-23 at item 5; crate `txstore`, choice 9), the recommendation being that it stands, since the wallet adds a re-mined transaction's credits again under the keys of the rows left (read from the source, not run). *Decided (project owner, 2026-11-24): Decision item 5 stands; `Rollback` deletes a detached block's invalidated rows, and the client-visible difference this entry records is an accepted, recorded divergence (PARITY.md, `purse-udb`, item (11)).* The generated credit scripts avoid the sequence by never connecting a detached block again (`generate_txstore_credits` in `crates/purse-udb/tests/support/txgen.rs` draws `extend.again` as a plain extension; the first slice's generated scripts, which record no credit, still reconnect detached blocks).

## QK-0783 — AddCredit writes a credit under any block for a transaction that is not regular, and without a record

Spec: [04](specs/04-txstore-behavior.md) §7 (the precondition that a mined `AddCredit` follows `InsertMinedTx`). Source: wallet/udb/txmined.go:1384-1431 (`AddCredit` reads the header and the block record only for a regular transaction), :1482-1558 (`addCredit` keys the credit and its unspent entry by the block hash and height it is given, and reads no record)

`AddCredit` with a block checks nothing about the block for a ticket, vote or revocation: the credit and its unspent entry are written under the hash and height of the `BlockMeta` given, whether or not that block is the main-chain block at that height, or a block at all; and for every transaction type it writes the credit without checking that the transaction is recorded mined in that block. The credit then makes later queries fail (spec 04 §7: `outputCreditInfo` panics on the missing record's received time; `fastCreditPkScriptLookup` fails with `IO`). Confirmed by the oracle (2026-11-23) on simnet: `credits_off_the_main_chain_or_without_a_record_are_refused` in `crates/purse-udb/tests/oracle.rs` (a ticket's credit under a block hash that names no block, and in a main-chain block that holds no record of it: Go answers nil to both). The wallet calls `AddCredit` only after recording the transaction in the block it is processing (`processTransactionRecord`, `wallet/chainntfns.go:438-676`), so no wallet reaches it. dcr-purse's credit key holds the height and not the block hash, so it cannot hold such a credit: `purse_udb::txstore::TxStore::add_credit` refuses both with `Invalid` and writes nothing. Disposition: a divergence (ADR-0012 Rule 2(a) by analogy: a caller's input Go turns into a store that later panics), recorded in PARITY.md, `purse-udb`; whether the refusal stands or the store should accept such credits by keeping the block hash was brought to the project owner under Rule 11 (crate `txstore`, choice 7). *Decided (project owner, 2026-11-24): the refusal of a block that is not the main-chain block at its height, or that holds no record of the transaction, is kept.*

## QK-0784 — UnspentTickets subtracts heights in int32, so a sync height far below a ticket's counts it as mature

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:2700-2713 (`UnspentTickets` reads the record's height as `int32` and calls `ticketMatured` when `includeImmature` is false), :2962-2967 (`ticketMatured`: `txHeight >= 0 && curHeight-txHeight > int32(params.TicketMaturity)`); txdb.go:587-594 (`readRawTxRecordBlockHeight`); caller wallet/wallet.go:1178

`ticketMatured` subtracts in `int32`, which wraps: for a ticket mined at height h, a `syncHeight` below h − 2^31 gives a large positive difference, so `UnspentTickets(syncHeight, false)` returns the ticket as mature (with h = 2, `syncHeight` −2147483647 gives −2147483649, which wraps to 2147483647). At h − 2^31 exactly the difference is −2^31 and the ticket is immature. Found by review on 2026-11-23 (the port first computed the difference in 64 bits and answered `[]`); confirmed by the oracle on simnet: corpus script `32-txstore-credits` (`crates/purse-udb/tests/data/opscripts`) asks `UnspentTickets` without immature tickets, for a ticket mined at height 25, at sync heights 41 (immature: the difference equals `TicketMaturity`, 16), 42 (mature), 2147483647, −2147483623 (h − 2^31: immature), −2147483624, −2147483647 and −2147483648 (wrapped: mature), with the same answers on both sides; the generated credit scripts draw sync heights at the maturity boundary and at the `int32` extremes. Reachability (ADR-0012 Rule 5 trace, searched at the pin for `.UnspentTickets(` and `ticketMatured(` outside tests): the only caller of `Store.UnspentTickets` is wallet/wallet.go:1178, which passes the tip height with `includeImmature` true, so the maturity test is never reached from the wallet; the `wallet` package's own `ticketMatured` (wallet/wallet.go:4435; callers wallet/tickets.go:51, wallet/wallet.go:2906, :3525, :4048, :4164) is a different function, given the tip height, which is never negative. Disposition: reproduced (ADR-0012 Rule 1, the default, at no cost): `purse_udb::txstore::TxStore::unspent_tickets` reads the stored height as Go's `int32` and subtracts with Go's wrap (`balance.rs`, `ticket_matured`); pinned by the corpus script and its frozen vectors and by `unspent_tickets_follow_ticket_matured_and_refuse_a_dangling_spender` in `crates/purse-udb/tests/txstore.rs`. Not an upstream-report candidate: no caller reaches it.

## QK-0785 — A disapproved block's regular credit whose spender's debit invalidation leaves blocks Rollback and comes back unspent

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:767-885 (`stakeInvalidate` moves only regular transactions' credits and debits), :631-765 (`stakeValidate`: :691 `putRawCredit` keeps the stored value, spender included, and :697 `putUnspent` follows with no condition), :1874-2240 (`Rollback` looks a debit's credit up with `existsRawCredit`, live credits only, then in `removedCredits`)

When a stake transaction (a ticket, say) records a debit of a regular transaction's credit in the same block, disapproving the block moves the credit, its spender kept, to the invalidated bucket and leaves the stake transaction's debit live. Until the block is approved again, `Rollback` over it fails with `IO` "missing credit ..., spent by ..." (QK-0081's blindness to the invalidated buckets). Once the block is approved again, `stakeValidate` moves the credit back and writes an unspent entry for it although it is still spent: `UnspentOutputs` lists the output, `AccountBalances` counts it as spendable, and `TxDetails` reports the credit spent. The approval does the same for a credit spent by a transaction recorded in a block below the credit's (QK-0101's state), whose debit invalidation leaves live too (found by the property tests, `random_sequences_keep_the_row_invariants` at `PURSE_TEST_SEED=214`, once the row checker looked for it). A consensus-valid chain holds neither, since a stake transaction cannot spend a regular-tree output of its own block and no transaction spends an output of a later block; the store accepts both from a caller that records such a pair. Found by review on 2026-11-23. Confirmed by the oracle on simnet: `a_revalidated_credit_a_ticket_of_its_block_spends_is_unspent_again` in `crates/purse-udb/tests/oracle.rs` (a regular transaction paying the wallet 1,100 atoms and a ticket spending that output, both mined in block 3 with their credits; block 4 disapproves block 3; `Rollback` to height 3 fails with the same `IO` text on both sides, the key naming block 3, still the main-chain block at that height; block 4 rolled back and another block 4 approving block 3: two unspent rows, the spent output among `UnspentOutputs`, a spendable balance of 1,100 atoms beside 1,000 of voting authority, the credit spent in `TxDetails`; `Rollback` to height 3 then succeeds; and, in a second script, the same transaction spent by a regular one recorded in block 2, the approval making the same unspent entry; every record and the final exports equal). Disposition: reproduced by `purse_udb::txstore::TxStore` (the validation branch of its stake move, and `rollback_check`), as ADR-0012 Rule 11's interim has it; proposed on 2026-11-23 (crate `txstore`, choice 11): reproduced under Rule 1, since no wallet reaches the state; the alternative, Rule 7's first half (a spend wrongly recorded in persisted state), would add one condition to stake validation. *Decided as proposed (project owner, 2026-11-24): reproduced (ADR-0012 Rule 1); no consensus-valid chain reaches it.* The row checker of `crates/purse-udb/tests/txstore.rs` (`check_credit_rows`) holds that an unspent output's credit names no spender except in this state (a live debit of a stake transaction, or of one recorded at another height), and `a_revalidated_credit_a_ticket_of_its_block_spends_is_unspent_again` there drives it, with the refused `Rollback` writing nothing; the generated credit scripts never mine a spender into a block a transaction it spends may be in, nor below it. Not an upstream-report candidate: no wallet reaches it.

## QK-0786 — A multisig output is marked unspent while a transaction still spends it

Spec: [04](specs/04-txstore-behavior.md) (5.8, 5.11, 5.15). Source: wallet/udb/txunmined.go:248-271 (`RemoveUnconfirmed` marks the multisig record of every input unspent and adds it to `mu`, whichever transaction spent the output); wallet/udb/txmined.go:2080-2094 (`Rollback` marks the record of a restored debit unspent while the rolled-back transaction, returned to the unmined set, still spends it)

Two paths leave a multisig output listed by `UnspentMultisigCreditsForAddress` (and so by `redeemmultisigouts`) while a transaction spends it. `RemoveUnconfirmed` of an unmined transaction spending an output a mined transaction has spent (`SpendMultisigOut` by the mined one) marks the record unspent: Go's `InsertMemPoolTx` checks only unmined spenders, so such a double spend can be recorded unmined. `Rollback` of a block whose transaction spent a multisig credit restores the debit and marks the record unspent, while the transaction, now unmined, still spends the output (the credit itself is excluded from the balance and the unspent outputs by its unmined-inputs entry; the multisig record has no such exclusion). Found by review of the source on 2026-11-24 and confirmed by the oracle on simnet: corpus script `36-txstore-multisig` (`crates/purse-udb/tests/data/opscripts`), records 66 to 75 (a mined spender recorded by `SpendMultisigOut`, an unmined double spend inserted and removed: the record unspent and listed) and 77 to 81 (the mined spender's block rolled back: the record unspent and listed while the unmined spender stays), every record and the final export equal on both sides. Reachability: the rollback path on a consensus-valid chain (a reorganisation of the block that spent a multisig output), until the transaction is mined again, when `processTransactionRecord` spends the record again; in QK-0734's sequence (the transaction mined in a block later disapproved, mined again in a later block, which the `Rollback` detaches, and the first block approved again) it is never mined again, and Go's record stays unspent for good (dcr-purse's too, up to the approval); dcr-purse's fix of QK-0734 marks it spent again at the approval (QK-0789; the re-marking kept: decided, project owner, 2026-11-25, crate `txstore`, choice 13), as `a_revalidated_transaction_merges_what_only_its_unmined_copy_holds` in `crates/purse-udb/tests/oracle.rs` shows beside Go's. The removal path needs an unmined double spend of a mined spend, which a peer's mempool does not relay. Disposition: reproduced (ADR-0012 Rule 1, the default): `purse_udb::txstore::TxStore::remove_unconfirmed` and `rollback` (`multisig.rs`, `mark_unspent`). A `redeemmultisigouts` call in that window builds a double spend the network refuses; no funds move. An upstream-report candidate under ADR-0017 for the rollback path (it harms dcrwallet's users of `redeemmultisigouts` after any reorganisation); reporting is the project owner's.

## QK-0787 — A multisig record outlives the output it describes

Spec: [04](specs/04-txstore-behavior.md) (5.8, 5.11, 5.15). Source: wallet/udb/txunmined.go:181-280 (`RemoveUnconfirmed` deletes the transaction's unmined credits and record but never its outputs' multisig records); wallet/udb/txmined.go:1972-1984 (`Rollback`'s coinbase branch marks a dropped coinbase's multisig records unmined and keeps them)

When an unmined transaction with a multisig output is removed (a double spend mined, expiry, `PruneUnmined`), and when a coinbase paying one is dropped by `Rollback`, the multisig record stays, unmined and unspent: `GetMultisigOutput` answers for it and `UnspentMultisigCreditsForAddress` lists it, though the transaction exists nowhere in the store. Found by review of the source on 2026-11-24 and confirmed by the oracle on simnet: corpus script `36-txstore-multisig`, records 90 to 99 (an unmined transaction paying a 2-of-3 script removed: `ExistsTxMinedOrUnmined` false, the record still listed) and 100 to 110 (a coinbase paying the same script mined, credited and recorded, then rolled back: dropped, the record kept unmined and listed), every record and the final export equal on both sides. Reachable on a consensus-valid chain: a reorganisation dropping a coinbase that paid a multisig script the wallet holds, or the removal of an unmined transaction paying one. Disposition: reproduced (ADR-0012 Rule 1, the default) by `purse_udb::txstore::TxStore`, whose `remove_unconfirmed` and `rollback` leave the record as Go's do. A `redeemmultisigouts` call then builds a transaction spending an output that does not exist, which the network refuses; no funds move. An upstream-report candidate under ADR-0017; reporting is the project owner's.

## QK-0788 — An input source asked for everything and then for more than it holds selects outputs twice

Spec: [04](specs/04-txstore-behavior.md). Source: wallet/udb/txmined.go:3098-3170 (`MakeInputSource`: the random phase runs while `randTries < numUnspent/2` whenever `minConf` and the target are not 0; its `skip` excludes the keys `seen` holds, but nothing excludes the keys the enumeration phase already took)

`SelectInputs(0)` skips the random phase and enumerates every qualifying output, so a later `SelectInputs` of the same source for more than it found runs the random phase with its whole budget: each try can return an output the first call already selected, which is appended again. The answer then holds duplicate inputs and an amount above what the outputs hold. Found by review on 2026-11-24 and confirmed by the oracle on simnet: corpus script `37-txstore-selection`, record 89 (targets 0 and 1,000,000,000 at depth 1: the second answer holds five outputs twice, 30,300 atoms from outputs worth 19,750; every record and the bytes drawn equal on both sides). Reachability: no dcrwallet caller asks one source for 0 and then for more (each `Wallet.SelectInputs` and authoring makes a new source, and the all-outputs algorithm asks once for `dcrutil.MaxAmount`, `wallet/createtx.go:121`). Disposition: reproduced (ADR-0012 Rule 1, the default) by `purse_udb::txstore::InputSource::select_inputs`. Not an upstream-report candidate: no caller reaches it.

## QK-0789 — Rollback marks unmined a multisig record that names a block it does not detach

Spec: [04](specs/04-txstore-behavior.md) (5.8, 5.15). Source: wallet/udb/txmined.go:2150-2169 (`Rollback` calls `setMultisigOutUnmined` for every output of each transaction it returns to the unmined set, keyed by outpoint only, whatever block the record names) and :2080-2094 (`setMultisigOutUnSpent` for each restored debit); wallet/udb/txmined.go:1756-1764 (`AddMultisigOut` refuses to write a mined record again, "multisig credit is mined")

A transaction recorded in two blocks has one multisig record per output, naming the block `AddMultisigOut` was first given. QK-0734's sequence makes such a transaction on a consensus-valid chain: mined in block 3, block 3 disapproved by block 4, the transaction mined again in block 5 (where the wallet's `AddMultisigOut` is refused, the record being mined), and blocks 4 and 5 rolled back. `Rollback` detaches only block 5, yet it clears the record naming block 3, which stays the tip, and when block 3 is approved again nothing marks the record mined: Go then holds the transaction as unmined, so the cleared record matches Go's own view, but the record of a transaction mined only in block 3 (dcr-purse's state after its fix of QK-0734) would be wrong. The same `Rollback` marks unspent the record of a multisig output the transaction spends (QK-0786), which no later step spends again, block 3 never being processed again. Found by review on 2026-11-24 and confirmed by the oracle on simnet: `a_revalidated_transaction_merges_what_only_its_unmined_copy_holds` in `crates/purse-udb/tests/oracle.rs`, sequence 3 (the refusal of `AddMultisigOut` for block 5 on both sides; after `Rollback` from height 4, which lists block 5 alone, the record names the zero block at height 0 on both sides while block 3 is the tip; after the approval Go's record is still unmined) and sequence 4 (the spent record unspent on both sides after the `Rollback`, and listed by Go's `UnspentMultisigCreditsForAddress` after the approval). Reachability: QK-0734's sequence on a consensus-valid chain, a disapproved block's transaction paying or spending a multisig output the wallet tracks, mined again and reorganised away. Disposition: the `Rollback` step is reproduced (ADR-0012 Rule 1, the default): `purse_udb::txstore::TxStore::rollback` (`multisig.rs`, `mark_unmined` and `mark_unspent`) clears the record as Go's does, and every record of both sequences up to the approval is equal. What follows the approval is QK-0734's, fixed under Rule 7, and the fix's merge marks the transaction's unmined output records mined in block 3 and the unspent records of the outputs it spends spent by it again (`mined.rs`, `merge_unmined_copy`); no rule decides that part, which was brought to the project owner (crate `txstore`, choice 13) with the recommendation to keep the re-marking, which matches the rest of the merge. *Decided (project owner, 2026-11-25): the re-marking is kept, a decided divergence from Go, which leaves the records as its `Rollback` cleared them, so that the multisig rows agree with the credit rows the merge merges (PARITY.md, `purse-udb` transaction store, item (23)).* An upstream-report candidate under ADR-0017 together with QK-0734; reporting is the project owner's.

## QK-0790 — An account read in a transaction that rolls back stays in the address manager's cache

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:475-541 (`loadAccountInfo` caches what it reads, in whatever transaction), :550-580 (`AccountProperties` takes the name and type from the cache, then reads the row and wraps its absence in `IO`), :1985-2001 (`syncAccountToAddrIndex` relies on `loadAccountInfo` to refuse an account that does not exist); callers wallet/wallet.go:2176-2197 (`NextAccount`: `NewAccount`, `AccountProperties`, `AccountExtendedPubKey` and two `SyncAccountToAddrIndex` calls in one `walletdb.Update`)

`loadAccountInfo` puts every account it loads into the manager's cache, including one it read in a write transaction that later rolls back, and nothing removes it. After an `update` group that creates an account (`NewAccount`, `ImportXpubAccount`, `ImportVotingAccount`), reads it, and rolls back, Go's manager answers for an account its store does not hold until a reopen: `AccountExtendedPubKey` and `AccountBranchExtendedPubKey` return its keys; `AccountProperties` fails with `I/O error:: item does not exist: no account <n>` (kind `IO`) where the store's answer is `NotExist`; an address reference to it resolves and fails as `no address <addr>`; a voting account's `AccountHasPassphrase` reports a passphrase and `UnlockAccount` accepts it; and `SyncAccountToAddrIndex` succeeds and writes address rows for the account that does not exist, which a later account of that number then owns. When a later call creates an account of the same number, the cached entry is kept: a BIP0044 account reports the rolled-back name from `AccountProperties` (its keys are the same, derived from the coin type key), and an imported voting account takes the rolled-back account's keys and passphrase, so `AccountExtendedPubKey` returns the other key and `UnlockAccount` accepts the rolled-back passphrase and refuses the account's own. Found and confirmed by the oracle on simnet on 2026-11-27, when the Rust runner began to take address manager operations in groups: `rolled_back_groups_follow_the_store_where_go_keeps_its_memory` in `crates/purse-udb/tests/groups.rs`, cases `new-account`, `new-account-rows` (the rows written for the missing account, listed by Go after a reopen; the two stores differ in `[addresses]`), `xpub` and `voting`. Reachability: any dcrwallet write transaction that creates an account, reads it and then fails, such as `Wallet.NextAccount` failing in a `SyncAccountToAddrIndex` or in its commit after `AccountProperties` loaded the account; the next account created takes the number. Disposition: not reproduced, the class of ADR-0002's decision by the project owner of 2026-11-19, item 2 (QK-0733): `purse_udb::Manager` caches an account only from a committed snapshot (`StoreRead::is_snapshot`), so after a rollback it answers from the store. An upstream-report candidate under ADR-0017; reporting is the project owner's. *Recorded (decided, project owner, 2026-11-28); any report is the project owner's to deliver.*

## QK-0791 — A rolled-back SLIP0044 upgrade leaves account 0's SLIP0044 keys in the cache, and later addresses are recorded under them

Spec: [02](specs/02-address-manager.md). Source: wallet/udb/addressmanager.go:736-866 (`UpgradeToSLIP0044CoinType` replaces account 0's cached keys with the SLIP0044 account's at its end, :832-866, before the caller's transaction commits); :1985-2050 (`syncAccountToAddrIndex` derives from the cached account key)

When the transaction of an upgrade rolls back, the store keeps the legacy coin type and account 0's legacy keys, but Go's cache, if it held account 0, keeps the SLIP0044 keys until a reopen. `AccountExtendedPubKey`, `AccountBranchExtendedPubKey` and `AccountExtendedPrivKey` of account 0 then return SLIP0044 keys (equal to the keys a committed upgrade gives) while `CoinType` reports the legacy coin type, address references derive from them, and `SyncAccountToAddrIndex` writes address rows under the hashes of SLIP0044-derived addresses: after a reopen Go derives account 0's addresses from the legacy key again, lists the row as the legacy address (the row holds the path only) and fails to find it by that address (`no address <addr>`), so the wallet records addresses its account key does not derive. Found and confirmed by the oracle on simnet on 2026-11-27: `rolled_back_groups_follow_the_store_where_go_keeps_its_memory` in `crates/purse-udb/tests/groups.rs`, cases `upgrade` and `upgrade-rows` (the two stores differ in `[addresses]`). Reachability: dcrwallet runs the upgrade alone in a `walletdb.Update`, so only a failed commit after the call rolls it back. Disposition: not reproduced, the class of ADR-0002's decision by the project owner of 2026-11-19, item 2 (QK-0733): `purse_udb::Manager::upgrade_to_slip0044_coin_type` drops account 0's cached entry instead and caches it again only from a snapshot without the legacy coin type key (crate `addrmgr`, `cointype.rs`). An upstream-report candidate under ADR-0017; reporting is the project owner's. *Recorded (decided, project owner, 2026-11-28); any report is the project owner's to deliver.*

## QK-0792 — Addresses issued past the gap limit under the ignore policy are not watched after a restart or a reconnect

Spec: [10](specs/10-tx-construction.md) (§12 question 1; quirks 1 and 2). Source: wallet/addresses.go:572-599 (`nextAddress` under `gapPolicyIgnore`: at each multiple of the gap limit the next batch is loaded into the backend's filter, :584-596, and only when a backend is set, :587-590), :468-502 (`UpdateDB` writes `SyncAccountToAddrIndex` alone, :496, which leaves the last-returned index as it is, wallet/udb/addressmanager.go:2058-2060); wallet/wallet.go:925-936 (`watchHDAddrs` bounds each branch at the database's last-returned index plus the gap limit, :931-932), :1101 with :1130 (the full load, `firstWatch` true, is made only by `LoadActiveDataFilters`), :891 (`watchHDAddrs` takes the backend as an argument); callers of `LoadActiveDataFilters`: chain/sync.go:368, :390 (the RPC syncer at the start of each run), spv/sync.go:1860, :1881 (the SPV syncer at the start of each run), internal/rpc/rpcserver/server.go:1950 (gRPC `LoadActiveDataFilters`), and nothing on the open or loader path; chain/sync.go:610-611 and spv/sync.go:396-397 (each syncer sets itself as the backend for one run and removes itself when the run ends); callers of the ignore policy: internal/rpc/jsonrpc/methods.go:2321 (`getnewaddress` with gap policy `ignore`), internal/rpc/rpcserver/server.go:534 (gRPC `NextAddress`), wallet/createtx.go:822 (consolidate's change), :1042 (mixed split's change), :1190 (ticket purchase), wallet/mixing.go:61, :402

Under the ignore policy `nextAddress` hands out children beyond the last used index plus the gap limit and, each time its cursor reaches a multiple of the gap limit, loads the next batch of addresses into the backend's filter; with no backend set at that moment it loads nothing and says nothing. These allocations do not move the database's last-returned index (QK-0253). The full load of the filter, `watchHDAddrs` with `firstWatch` true, is made only by `LoadActiveDataFilters`, which runs when a syncer run starts or on the gRPC `LoadActiveDataFilters` call; opening the wallet loads no filter (each syncer removes the backend when its run ends, so a reconnect starts a new run and loads afresh). That load, and the later partial ones with `firstWatch` false, take each branch only up to the database's last-returned index plus the gap limit. An address issued beyond that bound is therefore missing from the filter after a restart or a backend reconnect, once the next syncer run has loaded it, and from the start when it was issued while no backend was set, and payments to it go unseen by the sync: a W1 outcome (ADR-0012 Rule 7, an address not recognised). The rows of those addresses are written (`SyncAccountToAddrIndex`), so a transaction that reaches the wallet by other means is recognised; no path that brings it was traced. Found by reading (2026-11-29), not run; to be confirmed by an oracle script before a disposition (Rule 12): issue addresses under the ignore policy past the gap limit, reopen, start a syncer run against the scripted backend (or call `LoadActiveDataFilters`), and compare the backend's `LoadTxFilter` calls; a reopen alone makes no such call (Phase 4, with the address buffers).

*Pending owner (2026-11-29; owner questions OQ4 and OQ8 in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md)). Proposed disposition, once the oracle confirms the entry: a Rule 7 divergence, fixed by persisting the last-returned index for allocations under the ignore policy, with a PARITY.md row and a test showing Go's filter loads; the fix applies while the ruling is pending, since until a ruling ADR-0012 Rule 11 reproduces Go "unless Rule 6 or 7 applies" and this is a case under Rule 7's first half (W1's outcomes). Restoring the last-returned write for every allocation, the proposal for QK-0253 (OQ4, option (b)), would cover this entry too.*

*Decided, project owner, 2026-11-29 (OQ8: yes; OQ4: option (b)): a Rule 7 case once the oracle confirms it. It needs no separate fix: the `MarkReturnedChildIndex` write restored for every allocation (QK-0253) covers it. Not yet run through the oracle.*

*2026-11-30: the fix that covers it is built (QK-0253's note of that date); the oracle confirmation script is not yet written.*

*Confirmed by the oracle, 2026-11-30: `qk0792_ignore_policy_addresses_are_watched_after_a_reopen` (`crates/purse-udb/tests/oracle.rs`) issues six external addresses of account 0 under the ignore policy with a gap limit of 3, closes and reopens the wallet with a recording backend and runs `LoadActiveDataFilters` (operation `wallet.load_active_data_filters`). Go's filter holds external children 0 to 2 and internal children 0 to 2, so the three addresses issued past the gap are not watched; dcr-purse's holds external children 0 to 8 (its last returned child, 5, plus the gap limit) and internal 0 to 2. The test shows both; PARITY.md `purse-wallet` item (5). Recorded here only; not reported anywhere.*

## QK-0793 — A failure after publishing inside sendtomultisig's or consolidate's write transaction rolls back a change address row that the transaction created

Spec: [10](specs/10-tx-construction.md) (§12 question 5). Source: wallet/createtx.go:553-558 (`txToMultisig` runs in one `walletdb.Update`), :640-646 (the multisig script imported in it, an `Exist` error ignored), :670-688 (the change address allocated in it: a `p2PKHChangeSource` with `dbtx`, :671-676, and no gap policy set), :700 (published), :707-715 (`LoadTxFilter` and `insertMultisigOutIntoTxMgr` after the publish, either failure returned); :774-778 (`compressWallet` runs in one `walletdb.Update`), :819-826 (its change address allocated in it when none is given, under `gapPolicyIgnore`, :821-822), :901 (published), :907-914 (`insertIntoTxMgr` and `insertCreditsIntoTxMgr` after the publish); wallet/addresses.go:944-962 (`p2PKHChangeSource` passes its `gapPolicy` field, left at its zero value by sendtomultisig), :394-398 (the zero value is `gapPolicyError`), :572-576 (under that policy `nextAddress` refuses once its cursor reaches the gap limit; the policy is consulted only from there, :572, so below that point the error and ignore policies take the same child), :606 (the child is the last used index plus one plus the cursor, so at most the last used index plus the gap limit), :627-634 (given an open transaction, `nextAddress` writes the change address's row in it); rows committed before the call up to the last used index plus the gap limit: wallet/addresses.go:738-740 (`markUsedAddress`), wallet/discovery.go:874-884 (address discovery, which on a branch with no used address writes children 0 to gap limit − 1, each batch in a committed transaction of its own; run by a syncer run that finds a rescan point, chain/sync.go:359-362, spv/sync.go:1874), wallet/wallet.go:2191-2197 (`NextAccount`, up to the gap limit on both branches); wallet/walletdb/interface.go:243-247 (an error rolls the transaction back); wallet/udb/addressmanager.go:2028-2053 (a sync writes only the rows missing below its index, so a rolled-back sync removes only rows it created, and a committed sync leaves no missing row below its index), :1359-1363 (`ImportScript` returns `Exist` for a script already recorded, before its write at :1374)

Both paths publish the transaction to the network inside their write transaction and keep working in it afterwards. When a step after the publish fails (the filter load or the multisig row in sendtomultisig; recording the transaction or its credits in consolidate), the call returns the error and the transaction rolls back, while the transaction is already on the network and the in-memory cursor stays advanced. For sendtomultisig the rollback also removes the multisig script's row when this call imported it, that is, when the script was not already recorded; a script recorded earlier, by `importscript` or by an earlier sendtomultisig whose transaction committed, makes `ImportScript` return `Exist` before writing anything, so the rollback has nothing of it to undo. The rollback takes the change address's row only when that row did not exist before the transaction; when it did, the rollback leaves the row in place and the change is credited when the transaction comes back. Marking an address used, address discovery and `NextAccount` commit the rows up to the internal branch's last used index plus the gap limit, and every committed allocation leaves rows for all children up to its own. So the row is new in two cases. In both paths: the change child lies on an internal branch that has no used address, has never been through discovery (a syncer run that finds a rescan point runs it) and belongs to an account `NextAccount` did not create, and no earlier committed allocation on the branch reached that child. Under sendtomultisig's `error` policy that is the only case, since its child is never above the last used index plus the gap limit; consolidate's `ignore` policy takes the same children inside that bound, because the policy is consulted only once the cursor reaches the gap limit. For consolidate alone: a change child beyond the last used index plus the gap limit that no earlier committed allocation reached, on any internal branch. In those cases, when the transaction comes back, from the mempool or in a block, its change output pays an address the database holds no row for, so the output is not credited (a W1 outcome: an output not recognised, ADR-0012 Rule 7). A later allocation on the branch writes the missing row, after which only a rescan would credit it. A client sees the difference: the change is missing from `listunspent` and the balances. Found by reading (2026-11-29), not run through the oracle; the conditions above were read from the source and checked by Go tests against a scratch copy of the module (not in the repository): with internal child 0 committed and marked used, rolled-back children 1 to 19 under the error policy kept their rows, and under the ignore policy child 20 kept its row while children 21 and 22 lost theirs; on a fresh wallet with no discovery, rolled-back children 0 to 19 under the error policy and 20 to 22 under the ignore policy had no row, and in a separate run on a fresh wallet children 0 to 2 under the ignore policy (consolidate's call, wallet/createtx.go:821-822) had no row after the rollback. To be confirmed by an oracle script that sets up one of the two cases (sendtomultisig or consolidate on a wallet with no discovery and no used internal address, or consolidate with its change child past the last used index plus the gap limit) and whose scripted backend fails the filter load after accepting the publish (Phase 4, with multisig and consolidation).

*Pending owner (2026-11-29; owner question OQ7 in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md); a case under ADR-0012 Rule 7's first half that a client can observe, whose choice of fix is brought under Rule 11). Proposed disposition: keep publishing inside the transaction and keep Go's error, but let no step after the publish roll back the change address's row: the row is committed and Go's error still returned (option (c)). The other options put to the owner: (a) reproduce; (b) commit the records and rows before publishing and abandon the transaction when the publish fails, as `publishAndWatch` does. Once the oracle confirms the entry, the code applies the proposed fix while the ruling is pending, since until a ruling Rule 11 reproduces Go "unless Rule 6 or 7 applies", with a PARITY.md row and a test showing Go's rolled-back row.*

*Decided, project owner, 2026-11-29 (OQ7, option (c); OQ8: yes): as proposed. A Rule 7 case once the oracle confirms it; no step after the publish rolls back the change address's row: the row is committed and Go's error still returned, with a PARITY.md row and a test showing Go's rolled-back row (slice P7). Not yet run through the oracle.*

*2026-12-01 (slice P7, Rust side): the fix is applied while the oracle confirmation is pending (OQ7 (c), OQ8): in `crates/purse-wallet/src/multisig.rs` and `src/consolidate.rs` a failure after the publish commits the write transaction (the change row, the imported script, and for sendtomultisig the transaction and credits OQ5 (b) records before the publish) and returns Go's error. Tests: `a_failure_after_the_multisig_publish_keeps_the_change_row` (`tests/multisig.rs`, the scripted backend refusing the filter load after the publish on a wallet with no internal row), and `a_failure_after_the_publish_keeps_the_change_row` with its contrast `a_failed_publish_rolls_the_change_row_back` (`src/consolidate.rs`; the record failure is injected, since in use only a store failure reaches it). The oracle script showing Go's rolled-back row is the slice's second stage.*

*2026-12-01 (slice P7, oracle): confirmed by the oracle for sendtomultisig. `a_failure_after_the_multisig_publish_commits_where_go_rolls_back` (`crates/purse-udb/tests/oracle.rs`) runs a simnet wallet with no internal row whose recording backend refuses the filter load (`wallet.backend_fail_filter_load`) after accepting the publish, sending to a 1-of-2 script of two foreign keys: Go returns `wallet.CreateMultisigTx: protocol violation: refused`, the backend holds the published transaction, and Go's export afterwards equals its export before the call; `wallet.known_address` of the P2SH address and of internal child 0 answers `NotExist` in Go, while dcr-purse returns the same error and holds both rows, the transaction and its credits, each difference printed. Given through Go's own calls what dcr-purse committed (the script, the transaction and its two credits, the rows to child 6 that the used mark writes, the two used marks), Go's export equals dcr-purse's (masked: the script's seal is drawn at another place in Go's stream there). The hand-written scripts `84` to `87` (operations 85 to 89) run the case in which Go's rollback removes nothing that lasts (a script already recorded by an earlier send, a change child whose row the earlier sends' used marks wrote), followed by the transaction coming back; every record and export is equal there. The Go runner's own `TestWalletMultisigOps` checks the rolled-back row without the Rust side. Consolidate's case needs a store failure after its publish, which no script reaches on either side. The disposition is now a Rule 7 case, as decided.*

*2026-12-01 (slice P7, review): the multisig row fails after the publish with no fault at all for a script `AddMultisigOut` refuses: a threshold of 0 (which a client's `nrequired` of 0, or of any other multiple of 256 truncated to `int8`, gives) or more than 16 keys (QK-0807). So sendtomultisig reaches this entry's rollback from client input alone, with the change row's loss in the case above and the imported script's loss whenever the call imported it; the text above, which named a store fault as the multisig row's only failure, is corrected there. Confirmed by the oracle: `an_unrecordable_multisig_script_commits_where_go_rolls_back` (`crates/purse-udb/tests/oracle.rs`) on a wallet with no internal row, and the last session of the hand-written scripts `84` to `87`, where the rollback removes nothing that lasts. OQ7 (c) applies as decided: dcr-purse commits and returns Go's error.*

## QK-0794 — consolidate and sendtomultisig send no unmined-transaction notification

Spec: [10](specs/10-tx-construction.md) (§12 question 5), [08](specs/08-wallet-core-part3.md). Source: wallet/createtx.go:907-914 (consolidate records through `insertIntoTxMgr`, which calls `InsertMemPoolTx`, and `insertCreditsIntoTxMgr`, :249-303), :712 (sendtomultisig records the multisig output row alone, :305-315); wallet/chainntfns.go:659-665 (the unmined-transaction notification is sent only by `processTransactionRecord`); wallet/createtx.go:531 (`recordAuthoredTx`, the `SendOutputs` path, goes through it)

A transaction sent by `SendOutputs` is recorded through `processTransactionRecord`, which notifies the clients subscribed to transaction notifications. The two legacy paths record what they record without it, so their clients learn of a consolidation or a multisig funding transaction only if the backend later reports it and `processTransactionRecord` handles it (not traced). Found by reading (2026-11-29), not run. Disposition by the rules: reproduced (ADR-0012 Rule 1: it repeats for the same calls, and the notifications a client receives are a surface); the proof, an oracle-confirmed pinning test, waits for the notification sequences to be compared (Phase 5). Phase 4 records the notifications without comparing them.

*2026-12-01 (slice P7, Rust side): reproduced: neither `create_multisig_tx` nor `consolidate` notifies the sink (`no_notification_is_sent`, `tests/multisig.rs`); the comparison with Go waits for Phase 5 as above.*

*2026-12-01 (slice P7, oracle stage): the Rust runner holds every `wallet.create_multisig_tx`, `wallet.consolidate` and helper call of the hand-written and generated scripts to no notification (`runner/msops.rs`); Go's runner registers no notification client, so the comparison still waits for Phase 5.*

## QK-0795 — consolidate preallocates from an unchecked input count a client supplies

Spec: [10](specs/10-tx-construction.md) (§12 question 5). Source: internal/rpc/jsonrpc/methods.go:597 (`cmd.Inputs` passed as given; rpc/jsonrpc/types/methods.go:103, a Go `int`); wallet/wallet.go:1539-1541; wallet/createtx.go:850, :852 (`make([]int, 0, maxNumIns)`, `make([]Input, 0, maxNumIns)`), reached after :799-805 (more than one eligible output) and :819-826 (the change address allocated when the call names none), inside the write transaction opened at :774; :877-885 (a count of 0 adds no input, and the output is dust: `InsufficientBalance`); wallet/walletdb/interface.go:242-247 (a panic rolls the transaction back)

A negative `inputs` makes both `make` calls panic (cap out of range). A positive value above the runtime's allocation limit panics the same way; below that limit the runtime is asked for that much memory up front, whatever the number of eligible outputs, and the outcome depends on the host's memory: where the allocation cannot be met, the runtime's fatal out-of-memory error ends the process on every transport. A panic ends the process when the request came over the websocket and drops the connection over HTTP POST (ADR-0012 Rule 2); `walletdb.Update` rolls the transaction back, and a change address allocated by the call stays consumed in memory. Found by reading (2026-11-29), not run.

Disposition (2026-11-29, ADR-0012 Rule 2(a)): the count is an RPC argument and Go returns an error for a comparable input, so a negative count returns `InsufficientBalance`, Go's result for a count of 0, and a positive count bounds the preallocation by the number of eligible outputs, which changes no result. To be implemented with consolidation (Phase 4), with a PARITY.md row and a test; the differential excludes negative counts and says so.

*2026-12-01 (slice P7, Rust side): implemented as disposed in `crates/purse-wallet/src/consolidate.rs`: the preallocation is the count bounded by the eligible outputs (none for a negative count), and a negative count adds no input and returns `InsufficientBalance`, the change address taken first as for 0 (`consolidation_errors_and_counts` in `tests/multisig.rs` with counts −1, −5 and `i64::MIN`; `a_huge_count_spends_every_output` in `src/consolidate.rs`). PARITY.md, "`purse-wallet`, multisig and consolidation", item (3).*

*2026-12-01 (slice P7, oracle): confirmed by the oracle on the four networks: in the hand-written scripts `84` to `87`, operations 119 and 120 (counts −1 and −9223372036854775808, with two or more eligible outputs) make Go panic (`runtime error: makeslice: cap out of range`), which dcr-purse's `InsufficientBalance` matches (`check_record`, ADR-0012 Rule 2); operation 121 then reads account 0's internal cursor three children on from operation 113, as on both sides the change address was taken first. The generated scripts draw a count of −1 among the others.*

*2026-12-01 (slice P7, second review): the disposition's "which changes no result" is wrong for a count Go cannot allocate. Go's first `make` (`[]int`, eight bytes an entry) panics with `makeslice: cap out of range` for every count above 2^45 on a 64-bit host, where the runtime refuses an allocation above 2^48 bytes; a smaller count whose allocation the host cannot meet ends the process with the runtime's fatal out-of-memory error, and one it can meet succeeds. dcr-purse bounds the preallocation by the eligible outputs, so for every positive count it spends up to that many eligible outputs and publishes: for a count Go cannot allocate, a published consolidation where Go panics (a dropped connection over HTTP POST, a stopped process over the websocket) or exits. That is a Rule 2 divergence in the result, not only in memory. Rule 2(a) asks for an error where Go's function returns one; Go's own result for every count it can allocate is this success, and which counts fail in Go depends on the host's memory, so neither the success nor an error at a fixed bound matches Go on every host. The code keeps the success; whether a count above a fixed bound (Go's 2^45, say) should instead return an error is pending owner, not asked yet (ADR-0012 Rule 11; [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve"). Shown against Go by `a_consolidation_count_past_gos_allocation_limit_publishes_where_go_panics` (`crates/purse-udb/tests/oracle.rs`): counts `i64::MAX` and 2^45 + 1 on a simnet wallet with three eligible outputs; Go panics (`runtime error: makeslice: cap out of range`) and its export equals its export without the call; dcr-purse publishes a three-input consolidation and records it with its change, and the export sections that differ are printed. Counts between the host's free memory and 2^45 are not run: they would end the oracle's process or exhaust the host's memory. The script differential cannot hold a count past the limit (`check_record` requires an error where Go panics), and no script sends one; the generated scripts draw counts from 0, 1, 2, 3, 10, 1,000 and −1. PARITY.md item (3) is corrected to match.*

*Decided, project owner, 2026-12-02: the success is kept, as the code stands. A count Go cannot allocate spends every eligible output, up to the count and the size limit, and publishes; no bound on the count is added in `purse-wallet`, and the negative count's `InsufficientBalance` (Rule 2(a)) is unchanged. The divergence stays recorded in PARITY.md, "`purse-wallet`, multisig and consolidation", item (3), and shown against Go by `a_consolidation_count_past_gos_allocation_limit_publishes_where_go_panics`.*

## QK-0796 — A failed send advances the in-memory change cursor

Spec: [10](specs/10-tx-construction.md) (§12; quirk 1). Source: wallet/createtx.go:403, :411-427 (`authorTx`'s change sources defer their row updates to a slice), :429-431 with wallet/txauthor/author.go:136-141 (`Script` is called once the inputs cover the target and the change is not dust); wallet/addresses.go:625-637 (with a deferred slice `nextAddress` appends the update and advances the cursor at once); wallet/createtx.go:448-497 (the treasury version check, signing, the high-fee check and validation come after), :523-536 (`recordAuthoredTx` writes the rows, and its transaction can fail too); wallet/wallet.go:4592-4603 (`SendOutputs`), :5471-5480 (the cursor rebuilt from the database at open, so the next child is the last-returned index plus one); wallet/createtx.go:522-531 (a recorded send writes its change row and runs `processTransactionRecord`), wallet/chainntfns.go:593-599 (which credits the change and marks its address used), wallet/udb/addressmanager.go:1872-1892 with :1896-1943 (`MarkUsed` through `MarkUsedChildIndex` raises the last-used index and, with it, the last-returned index, :1929, :1935-1936), :2028-2053 (a committed sync writes every missing row below its index); internal/rpc/jsonrpc/methods.go:3611-3615 (`sendtoaddress` reports a `Locked` error from `SendOutputs`)

`authorTx` takes the change address before signing, the high-fee check and script validation, each of which can fail (a locked wallet fails at signing), and `recordAuthoredTx`'s transaction can roll back. The cursor then stays advanced in memory while no row is written: the next transaction's change goes to the following child. After a restart the cursor is rebuilt from the database, the next child being the branch's last-returned index plus one, so the skipped child is issued again only if nothing raised that index past it first. A later send on the branch that is recorded does (`SendOutputs`, or consolidate through `insertCreditsIntoTxMgr`, wallet/createtx.go:282-287): its change is credited and its address marked used, which raises the last-used and last-returned indexes to the later child; the skipped child is then never issued again. Its row is written all the same, by the later allocation's sync, so what the skip leaves is a child that no recorded transaction pays, not a missing row; an allocation whose row is written without being marked used (QK-0253) leaves the last-returned index as it was, and the skipped child comes back after a restart. Which address a later transaction's change pays is in its bytes. Found by reading (2026-11-29), not run through the oracle; the restart behaviour was checked by a Go test against a scratch copy of the module (not in the repository): with internal child 0 taken and its update discarded, a later child 1 written and marked used left the next child after a restart at 2, written without being marked used left it at 0, and child 0 had a row in both. Disposition by the rules: reproduced (ADR-0012 Rule 1: it repeats for the same sequence of calls and shows in transaction bytes); the proof, an oracle-confirmed pinning test with failed sends in the scenario corpus, comes with `createtx` (Phase 4).

*2026-12-01 (slice P6): confirmed by the oracle. The hand-written scripts `79` to `82` read the branch cursor (`wallet.branch_next_indexes`) around every failed send: a locked wallet (operation 44, account 0's internal cursor from 0 to 1, signing refused with `Locked`), the imported xpub account as the source (operation 72, refused at signing, the cursor from 6 to 7), the high-fee guard (operation 80, the cursor from 7 to 8 on every network; at the higher fee rates after it the change is at times dust and none is taken), a publish refused by the backend (operation 97, account 1's cursor from 0 to 1, QK-0804), and records refused with `DoubleSpend` (operations 182 and 187, as the network's selection gives them, QK-0105); `83-wallet-send-watching` does the same on a watching-only wallet (each refusal at signing advances the cursor). Every record, every checkpoint and the final export are equal on both sides, so dcr-purse's in-memory cursor advances where Go's does. After the first session the scripts reopen the wallet and read the cursor again, rebuilt from the database (the last returned child plus one); the scripts state OQ4 (b) after each `NewUnsignedTransaction` with the wallet's change source (a `wallet.sync_last_returned_address` of its change child), so the rebuilt cursor is the same on both sides. The generated scripts (`generated_wallet_send_scripts_match_go`) draw failed sends among the others. Disposition unchanged: reproduced (ADR-0012 Rule 1).*

*2026-12-01 (slice P7): confirmed for the legacy paths too: the hand-written scripts `84` to `87` read the cursor around a multisig send refused at signing while locked (operations 34 to 36, from 0 to 1), the high-fee guard (operation 78, account 1's cursor from 1 at operation 45 to 2 at operation 80), a refused publish (operations 81 to 83, account 0's cursor from 7 at operation 76 to 8) and a refused filter load (operations 85 to 87, from 8 to 9), and around a consolidation refused at signing (operations 111 to 113) and the refusals after it; every record and export equal.*

## QK-0797 — sendtomultisig releases its inputs and leaves the spend and the change unrecorded

Spec: [10](specs/10-tx-construction.md) (§12 question 5; quirk 28). Source: wallet/createtx.go:609-618 (the inputs are added to the locked-outpoint set, and a deferred function removes them when `txToMultisigInternal` returns), :670-688 (the change output), :700 (published), :712 with :305-315 (only `AddMultisigOut` is called); wallet/udb/txmined.go:1742-1829 (`AddMultisigOut` writes the multisig output's rows and no transaction record); for comparison wallet/createtx.go:907-914 (consolidate records the transaction and its credits)

The inputs `txToMultisigInternal` spends are locked while it runs and unlocked when it returns, whether it succeeded or not. On success only the multisig output's rows are recorded: the spent outputs stay unspent in the store and the change output is not credited. Right after `sendtomultisig` returns, its inputs are selectable again, so a following send can build a transaction spending outputs of one the wallet has already broadcast, and `listunspent` and the balances still show them, while the change is missing, until the transaction comes back from the network or in a block and `processTransactionRecord` records it. QK-0264 records the unrecorded transaction; this entry adds the released locks and the uncredited change. Found by reading (2026-11-29), not run; to be confirmed by an oracle script showing Go's store after the call (Phase 4, with multisig).

*Pending owner (2026-11-29; owner question OQ5 in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md)). A case under ADR-0012 Rule 7's first half (a spend unrecorded in persisted state, a W1 outcome) whose difference a client sees in `listunspent` and balance replies; the choice of fix is brought to the owner under Rule 11, and since until a ruling Rule 11 reproduces Go "unless Rule 6 or 7 applies", the code applies the proposed fix while the ruling is pending. Proposed disposition: not reproduced; dcr-purse records the funding transaction through `InsertMemPoolTx`, with its credits, before publishing it, in the same write transaction, so the transaction's bytes are unchanged; a PARITY.md row and an oracle test showing Go's unrecorded state beside dcr-purse's. The alternative put to the owner: reproduce.*

*Decided, project owner, 2026-11-29 (OQ5, option (b)): as proposed. sendtomultisig records its transaction and credits through `InsertMemPoolTx` before publishing, in the same write transaction; the transaction's bytes are unchanged (slice P7). Not yet run through the oracle.*

*2026-12-01 (slice P7, Rust side): the decided fix is implemented in `crates/purse-wallet/src/multisig.rs`: after the high-fee check and before the publish, `insertIntoTxMgr` and `insertCreditsIntoTxMgr` record the transaction and its credits in the call's write transaction; the bytes are unchanged. `a_multisig_send_records_its_spend_and_change` (`tests/multisig.rs`) shows the input spent, the change and the P2SH output credited, and a second send spending the change rather than the first send's input again. The oracle test showing Go's unrecorded state beside dcr-purse's is the slice's second stage.*

*2026-12-01 (slice P7, oracle): confirmed by the oracle. `multisig_sends_record_where_go_does_not` (`crates/purse-udb/tests/oracle.rs`) sends 1 DCR to a 1-of-2 script from a simnet wallet of three mined outputs and then asks `wallet.select_inputs` for 6 DCR at one confirmation: every record but that selection is equal on both sides; Go's selection takes all three outputs, the send's input among them, where dcr-purse's takes the two the send left; Go's export holds no transaction record, no unmined credit and no unmined input of the send, and no used mark, where dcr-purse's holds each (printed side by side). Run again with a `wallet.add_transaction` of the sent transaction right after the send in Go's input (the transaction coming back from the network), Go's records, bytes drawn, checkpoint and final export, masked and unmasked, are dcr-purse's. The hand-written and generated scripts state OQ5 (b) the same way, on both sides.*

*2026-12-01 (slice P7, review): one case in which the stated OQ5 (b) does not equal Go's state once the transaction comes back: an amount of 0. The record before the publish credits every output whose address the wallet knows (`insertCreditsIntoTxMgr`, wallet/createtx.go:276-301, which has no zero-value test), so the 0-atom P2SH output is credited to the imported account (the used mark it asks for does nothing for an imported script, wallet/udb/addressmanager.go:1872-1893). Go's `processTransactionRecord` skips every zero-value output that is not a ticket commitment (wallet/chainntfns.go:568-571), so Go never holds that credit, even after the transaction comes back. Confirmed by the oracle: `a_zero_value_multisig_output_is_credited_where_go_never_credits_it` (`crates/purse-udb/tests/oracle.rs`) sends 0 atoms to a 1-of-2 script of foreign keys and states the transaction coming back: every record and the bytes drawn are equal, and the exports differ in that one unmined credit (with the imported account's two balance lines, each 0, which only an account holding a credit has); given the credit through Go's `AddCredit`, Go's export is dcr-purse's. Reachability: a 0-atom P2SH output is dust under dcrd's relay policy, so a dcrd RPC backend refuses the publish and both sides roll back; an SPV backend, which does not wait for a reject, or a miner that takes the transaction leaves dcr-purse holding the credit. A negative amount, which the network refuses, leaves dcr-purse holding a negative credit until the transaction is abandoned (QK-0806). Whether OQ5 (b)'s record should skip zero-value outputs as `processTransactionRecord` does (it names `insertCreditsIntoTxMgr`, which does not) is open (pending owner, not asked yet; [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve"); until then the credit is kept and recorded as a divergence (PARITY.md, `purse-wallet`, multisig and consolidation, item (1)).*

*Decided, project owner, 2026-12-02: OQ5 (b)'s record skips an output of value 0 that is not a ticket commitment, as `processTransactionRecord` does. Implemented the same day in `crates/purse-wallet/src/multisig.rs`: the loop that credits the multisig transaction's outputs passes over one of value 0, so the 0-atom P2SH output is not credited and its address is not looked up or marked used; a multisig transaction carries no ticket commitment, and its change is never 0 (it is added only when the input total exceeds what is needed). A negative value is not skipped, as in Go (QK-0806). The skip is the caller's, not `insert_credits_into_tx_mgr`'s: consolidation, the one caller of Go's `insertCreditsIntoTxMgr` (wallet/createtx.go:911), keeps crediting through the port of that function, which tests no value (`the_credits_test_no_value` in `src/consolidate.rs`; consolidation itself never makes an output of 0, which is dust at every relay fee). The multisig output's row is written with amount 0, as Go writes it, and is fetched; the redeem helper refuses it, since no fee is below 0 atoms. The review's note above is superseded: confirmed by the oracle, `a_zero_value_multisig_output_is_credited_on_neither_side` (`crates/purse-udb/tests/oracle.rs`, in place of the test that note names) sends 0 atoms to a 1-of-2 script of foreign keys, and Go's run with the transaction coming back right after the send, in Go's input alone, equals dcr-purse's run without it in every record, the bytes drawn, the checkpoint and the final export, masked and unmasked; `a_negative_multisig_output_is_credited_as_go_credits_it` holds the same for −1 atom, its negative credit included. The hand-written scripts `84` to `87` gain two sends of 0 atoms, each with the transaction coming back, the fetch, the refused redeem, a spend of one of the two outputs, and both transactions mined (operations 251 to 283; 873 to 905 in `87`), every record and export equal; the generated scripts now draw an amount of 0. In `purse-wallet`: `a_zero_value_multisig_output_is_not_credited` and `a_negative_multisig_output_is_credited` (`tests/multisig.rs`).*

## QK-0798 — findEligibleOutputs and findEligibleOutputsAmount take an outpoint the store lists twice twice

Spec: [10](specs/10-tx-construction.md) (§4.13.4, §4.13.5). Source: wallet/createtx.go:1749-1822 (`findEligibleOutputs` keeps no record of the outpoints it took), :1950-1952 (`findEligibleOutputsAmount` sets `seen` to nil before its scan, and its `skip` closure, :1838-1840, reads the nil map), :1953-1981 (the scan); wallet/udb/txmined.go (`UnspentOutputs`), with QK-0781's or QK-0734's state, in either of which it lists one outpoint twice

The random phase of `findEligibleOutputsAmount` skips an outpoint it has taken, but the scan that follows drops that record, and `findEligibleOutputs` never had one. In QK-0781's state (a transaction recorded mined in two blocks with its credit at the lower one, the higher block rolled back, then the output credited without a block) and in QK-0734's, `UnspentOutputs` lists one outpoint twice, both copies unmined; at no confirmations (`minconf` 0 or below) both are eligible, so `reserveOutputs` returns the output twice and `findEligibleOutputsAmount` counts its amount twice towards the target, and a transaction built from the answer (`txToMultisig`, the ticket purchase's reserved outputs) spends one output twice, which no network accepts. At one confirmation neither copy is eligible. QK-0734 and QK-0781 record the same doubling for the store's input source. Found by reading (2026-11-30). Confirmed by the oracle (2026-11-30) on simnet: `a_transaction_mined_twice_and_rolled_back_is_reserved_twice` in `crates/purse-udb/tests/oracle.rs` (QK-0781's sequence for a 5,000-atom output paying a recorded address of account 0, then a wallet session). Go's `ReserveOutputsForAmount` at `minconf` 0 answers with the outpoint twice, two 5,000-atom inputs, both for a 6,000-atom target and for an amount of 0, and locks the one outpoint; 10,001 atoms are `InsufficientBalance`; at `minconf` 1 the answer is empty; `SelectInputs` at depth 0 selects the output twice (10,000 atoms). Every record, the bytes drawn and the final exports are equal. Reachability: QK-0734's own path, which a reorganisation on a consensus-valid chain reaches, is fixed in dcr-purse's store (its entry; PARITY.md, `purse-udb` transaction store, item (23)), so through dcr-purse only QK-0781's state reaches this, and that only for a caller of the store that inserts one transaction mined into two blocks and then credits it without a block, which the wallet does not do (QK-0781's reachability). Disposition: reproduced (ADR-0012 Rule 1): the wrappers keep Go's loop. Pinned on the Rust side by `an_outpoint_listed_twice_is_taken_twice` in `crates/purse-wallet/tests/select.rs`: in QK-0781's state `find_eligible_outputs`, `find_eligible_outputs_amount` (amounts 0, 6,000 and 10,000), `reserve_outputs_for_amount` (6,000) and `reserve_outputs` each take the outpoint twice, 5,000 atoms take it once, 10,001 are refused, and nothing is eligible at one confirmation. The variant of QK-0781's sequence with the second credit added at the higher block before the `Rollback`, instead of without a block after it, leaves `UnspentOutputs` listing the output once (QK-0781's entry).

## QK-0799 — A negative amount reserves one output

Spec: [10](specs/10-tx-construction.md) (§4.13.5, §4.14). Source: wallet/createtx.go:1910-1914 (`amount != 0` enters the random phase), :1938-1940 and :1975-1977 (`amount != 0 && outTotal >= amount` returns at once), :1982-1984 (the shortfall test), :1672-1701 (`ReserveOutputsForAmount` locks what it returns); callers :601 (`txToMultisig`, the amount plus a fee estimate), :1324, :1338 (ticket purchase: the VSP fee and the ticket price), wallet/wallet.go:4674 (`CreateVspPayment`: the fee)

`findEligibleOutputsAmount` treats any non-zero amount as a target, so a negative one is met by the first eligible output, whose amount is at least 0: the random phase's first eligible pick, or, without a random phase, the first eligible output of the shuffled scan; with no eligible output the answer is empty and no error (the shortfall test, `outTotal < amount`, is false). `ReserveOutputsForAmount` then locks that one output. The fee and ticket-price callers pass positive amounts; whether `sendtomultisig`'s amount can be negative enough to make `txToMultisig`'s target negative depends on the JSON-RPC layer's checks, which were not traced. Found by reading (2026-11-30). Confirmed by the oracle (2026-11-30): op 82 of `crates/purse-udb/tests/data/opscripts/65-wallet-select.json` to `68` (the four networks) reserves an amount of -1, and Go answers with one output found by the random phase (a ticket's change on simnet, regnet and testnet3, a regular P2PKH output on mainnet) and locks it; dcr-purse's record is equal, the bytes drawn included. Disposition: reproduced (ADR-0012 Rule 1: it repeats for the same call and stream); pinned on the Rust side by `a_negative_amount_takes_one_output` in `crates/purse-wallet/tests/select.rs`.

*2026-12-01 (slice P7): the question left open above is answered. `sendtomultisig` passes a negative amount through (internal/rpc/jsonrpc/methods.go:4634-4638, the same missing sign check as QK-0505), so `txToMultisig`'s target (the amount plus the network's fee allowance, wallet/createtx.go:595) is zero or negative for an amount at or below the allowance negated. Confirmed by the oracle on the four networks: the hand-written scripts `84` to `87`, operation 68 (a target of exactly 0 from an account with eligible outputs, which takes every eligible output: three inputs on simnet) and operations 70 to 72 (an account with nothing eligible). What follows in the wallet is QK-0806. A target of exactly 0 is the amount-0 case of this entry's function, not a negative amount: every early return there tests `amount != 0` (wallet/createtx.go:1937, :1967) and the random phase is skipped (:1907-1911), so the scan takes every eligible output.*

## QK-0800 — With a gap limit of 0, watchHDAddrs loads 2^31 addresses of a branch that has returned none

Spec: [10](specs/10-tx-construction.md) (§12 question 6, quirk 39), [06](specs/06-wallet-core-part1.md). Source: wallet/wallet.go:931-932 (`min(props.LastReturnedExternalIndex+w.gapLimit, hdkeychain.HardenedKeyStart-1)`, likewise internal), :1014-1036 (the load loop from `start` through `end` in runs of 256, each derived and passed to `LoadTxFilter`); wallet/udb/addressmanager.go (a branch that has returned no address has last-returned index `0xFFFFFFFF`)

For a branch whose last-returned index is `0xFFFFFFFF`, the watch count is `0xFFFFFFFF + gapLimit`, which wraps to `gapLimit - 1`; with a gap limit of 0 it stays `0xFFFFFFFF` and the clamp makes it `2^31 - 1`. The first watch (`LoadActiveDataFilters`, at the start of every syncer run) then derives every child of that branch from 0 to `2^31 - 1` and hands them to the backend's filter in runs of 256, about 8.4 million `LoadTxFilter` calls for each such branch, on every BIP0044 and imported xpub account; a new wallet has two such branches per account. QK-0270 records the other effects of a gap limit of 0, which no configuration check refuses. Found by a generated test of `crates/purse-wallet` (2026-11-30), which ran for minutes at full load on a branch of a new wallet with gap limit 0 until stopped; Go not run on it.

*Pending owner (2026-11-30). Reproduced for now (ADR-0012 Rule 1, Rule 4 keeping a gap limit of 0 representable, as for QK-0270): `crates/purse-wallet/tests/addresses.rs`, `watch_hd_addrs_with_gap_limit_zero`, pins the start of the load and fails the first call so the test stops. Proposed: settle it with QK-0270's deferred question, rejecting `--gaplimit=0` at startup (Phase 8, spec 21), which removes the case; until then, a library caller can reach it.*

## QK-0801 — A bare multisig output paying several of the wallet's keys is watched once per key

Spec: [09](specs/09-chain-sync-rescan-discovery.md), [08](specs/08-wallet-core-part3.md). Source: wallet/chainntfns.go:544 (`ExtractAddrs` gives every key of a bare multisig script), :579-607 (for each address the wallet holds: `AddCredit`, `markUsedAddress` and, for a credit, the outpoint appended to `watchOutPoints`), :423-433 (`AddTransaction` passes the list to `LoadTxFilter`); wallet/udb/txmined.go (`AddCredit` writes nothing for an unmined credit that exists)

For an output whose script is a bare multisig of several keys the wallet holds, the loop over its addresses credits the output once, to the account and branch of the first key it holds (the later `AddCredit` calls find the credit and write nothing), marks every held key's address used, and appends the outpoint to the list of outpoints to watch once for each held key, so `LoadTxFilter` receives the same outpoint more than once. A backend that adds each entry to its filter holds a duplicate; the credit's account is the first held key's whatever the other keys' accounts. Found by reading (2026-11-30). Disposition: reproduced (ADR-0012 Rule 1: the outpoints a backend is asked to watch, and the account a client sees for the output, repeat for the same transaction). Pinned on the Rust side by `bare_multisig_outputs_are_credited_once_and_watched_per_owned_key` in `crates/purse-wallet/tests/unmined.rs` and by its property test (loads listing an outpoint twice). *2026-11-30 (slice P4, the oracle operation): reproduced against Go by `wallet.add_transaction` in the hand-written scripts `74` to `77` (`crates/purse-udb/tests/data/opscripts`): transaction `u1`'s output 11, a 1-of-2 bare multisig of the imported keys 1 and 2, is credited once and its outpoint is listed twice in the record's outpoint load, on both sides; the generated scripts (`support::unminedgen`) draw the same output.*

## QK-0802 — The unmined record path's lock set removals and script filter loads outlive a rolled-back transaction

Spec: [09](specs/09-chain-sync-rescan-discovery.md), [10](specs/10-tx-construction.md). Source: wallet/chainntfns.go:467-473 (`delete(w.lockedOutpoints, ...)` for each input, inside the database transaction), :503-518 (an imported script's address loaded into the backend's filter inside it, and a failed load returned as the call's error), :428-432 (the outpoint load after the commit, a failure logged only); :342-419 (`AddTransaction`'s `walletdb.Update` under `lockedOutpointMu`); wallet/createtx.go:516-536 (`recordAuthoredTx`'s, around the same call)

`processTransactionRecord` removes each input's outpoint from the in-memory lock set as it goes, and loads an imported multisig script's P2SH address into the backend's filter, before the database transaction that records the transaction commits. When a later step fails (the filter load of an imported script, a later `AddCredit`, `markUsedAddress` or `SpendMultisigOut`) the transaction rolls back: the record, the credits, the imported script and the addresses marked used are gone, but the outpoints stay unlocked and the backend keeps the script's address. A failing filter load of an imported script fails the whole call, while a failing load of the outpoints after the commit is only logged. For `recordAuthoredTx`, a failed recording leaves the transaction's inputs unlocked though it is never published. QK-0235 records the same for `ChainSwitch`. Found by reading (2026-11-30). Disposition: reproduced (ADR-0012 Rule 1). The lock set is memory: an unlocked outpoint is selectable again, which delays nothing and loses no funds, so Rule 7 does not apply. Pinned on the Rust side by `a_failure_after_the_removal_keeps_the_outpoints_unlocked` in `crates/purse-wallet/tests/unmined.rs` (a scripted filter load failure). *2026-11-30 (slice P4, the oracle operation): reproduced against Go by transaction `q802` of the hand-written scripts `74` to `77`: its first input, a locked foreign outpoint, leaves the lock set; its second carries a multisig signature script with imported key 2, whose script is imported and its address loaded into the recording backend's filter; its third spends a multisig output a mined transaction already spent, so `SpendMultisigOut` fails (`DoubleSpend`) and the transaction rolls back. Afterwards, on both sides, `wallet.locked_outpoint` reports the first input unlocked, `wallet.known_address` does not find the script's address, and `wallet.backend_filter_loads` reports the load. The scripts cannot make the backend's own load fail (the recording backend records every call), so the failing filter load stays pinned on the Rust side only.*

## QK-0803 — Whether an output belongs to the wallet depends on the outputs before it

Spec: [09](specs/09-chain-sync-rescan-discovery.md). Source: wallet/chainntfns.go:543-607 (outputs examined in order; each held address marked used before the next output is looked up), wallet/addresses.go:718-746 (`markUsedAddress` syncs the branch's address rows to the last used child plus the gap limit); wallet/udb/addressmanager.go:1007-1013 (`Address` finds only a recorded row)

The wallet recognises an address only when its row is recorded. Marking an output's address used records the branch's rows up to the last used child plus the gap limit before the next output is examined, so a transaction paying child 3 and then child 20 of a branch recorded through child 4 credits both outputs (child 3's sync records child 20 first), while the same payments in the other order credit only child 3's. A client sees the difference in the transaction's credits and the balance. Discovery and rescans find the second payment later in Go; neither is ported. Found by reading (2026-11-30). Disposition: reproduced (ADR-0012 Rule 1). Pinned on the Rust side by `a_later_output_can_be_owned_through_an_earlier_outputs_sync` in `crates/purse-wallet/tests/unmined.rs` and by its property test, whose model reads each output's ownership after the syncs before it. *2026-11-30 (slice P4, the oracle operation): reproduced against Go by transaction `u1` of the hand-written scripts `74` to `77`: account 0's external branch is recorded through child 9 and the gap limit is 5; output 0 pays child 5 and output 10 child 9, whose syncs record child 12 before output 12, which pays it and is credited, while output 13, paying child 40, is not; `store.tx_details` lists the same credits on both sides, and the generated scripts draw children up to five past the recorded range.*

## QK-0804 — A send whose publish fails is abandoned, but its change address stays marked used

Spec: [10](specs/10-tx-construction.md) (§4.9, §4.10). Source: wallet/createtx.go:510-540 (`recordAuthoredTx` commits the change rows and `processTransactionRecord` before the publish), wallet/chainntfns.go:590-599 (`processTransactionRecord` credits the change output and marks its address used), wallet/addresses.go:718-746 (`markUsedAddress`), wallet/udb/addressmanager.go:1872-1943 (`MarkUsed` raises the branch's last used and last returned children); wallet/createtx.go:342-350 (`publishAndWatch` abandons the transaction when the backend refuses it), wallet/wallet.go:5073-5092 (`AbandonTransaction`: `RemoveUnconfirmed` removes the transaction and its credits, and nothing lowers the address manager's indexes)

A send records its transaction, with the change credited and the change address marked used, in a write transaction that commits before the publish. When the backend refuses the publish, the transaction is abandoned: the record and its credits are removed, but the change child stays marked used, its last used and last returned indexes raised. The next send's change goes to the following child, also after a restart (the cursor is rebuilt from the last returned child), and the skipped child is paid by no transaction. Its row and key stay derivable, so a payment to it is still recognised; no funds are lost or held. Found by reading (2026-12-01, slice P6). Confirmed by the oracle (2026-12-01) on the four networks: the hand-written scripts `79` to `82`, operations 95 to 101: a publish failure queued on the recording backend (`wallet.backend_fail_publish`, kind `Protocol`), a send from account 1 at one confirmation refused (`wallet.SendOutputs: protocol violation: rejected by the network`) after its publish was recorded (`wallet.backend_published`), account 1's internal cursor from 0 to 1, the lock set empty, and the checkpoint `afterfail` with account 1's `intused` and `intret` at 0, the change child, while the transaction is gone from the store; every record and export equal on both sides. Disposition: reproduced (ADR-0012 Rule 1: it repeats for the same calls and shows in the export and in later transactions' bytes).

## QK-0805 — PublishTransaction of a relevant transaction whose publish fails releases the user's locks on its inputs

Spec: [08](specs/08-wallet-core-part3.md), [10](specs/10-tx-construction.md). Source: wallet/wallet.go:5124-5146 (`PublishTransaction` records a relevant transaction through `processTransactionRecord` under `lockedOutpointMu` before publishing), wallet/chainntfns.go:467-473 (`processTransactionRecord` removes each input's outpoint from the lock set), wallet/wallet.go:5148-5157 (a failed publish abandons the transaction and returns the error), :5073-5092 (`AbandonTransaction` restores no lock, QK-0203)

A client that locked an outpoint (`lockunspent`) and then publishes a transaction of its own spending it, through `PublishTransaction` (`sendrawtransaction`), loses the lock when the network refuses the transaction: the record removed the outpoint from the lock set, and the abandon that follows the refusal removes the record but does not lock the outpoint again. The output is unspent and unlocked, so the wallet's next send may select it. QK-0802 records the same removal for a record that rolls back. Found by reading (2026-12-01, slice P6). Confirmed by the oracle (2026-12-01) on the four networks: the hand-written scripts `79` to `82`, operations 155 to 161: `wallet.lock_outpoint` of a mined credit, a signed spend of it, a queued `NoPeers` failure, `wallet.publish_transaction` refused (`wallet.PublishTransaction(<hash>): Decred network is unreachable: gone`), then `wallet.locked_outpoint` false and `wallet.locked_outpoints` empty, with the attempt reported by `wallet.backend_published`; every record and export equal on both sides. Disposition: reproduced (ADR-0012 Rule 1: `listlockunspent` shows it). The lock set is memory and a released lock makes funds more available, not less, so Rule 7 does not apply.

## QK-0806 — sendtomultisig takes a negative amount and publishes a transaction with a negative output

Spec: [10](specs/10-tx-construction.md) (§4.11; quirk 29). Source: internal/rpc/jsonrpc/methods.go:4634-4638 (`sendtomultisig` converts the amount with `dcrutil.NewAmount` and checks only its error; `sendtoaddress` rejects a negative amount, :4602-4605), :4655 (`CreateMultisigTx` called with it); wallet/createtx.go:595 (`amountRequired := amount + feeEstForTx`), :601-608 (`findEligibleOutputsAmount` for that sum; an empty answer gives `not enough funds to send to multisig address`), :649-654 (output 0 pays `amount` as it is), :659-688 (the change is the input total less `amount` and the fee, so larger than the inputs), :700 (published)

The RPC handler passes a negative amount through, and `CreateMultisigTx` checks no sign (QK-0505 records the missing RPC check). The selection's target is the amount plus the network's fee allowance (30,000 atoms on simnet and regnet, 50,000,000 on testnet3 and mainnet), and QK-0799 gives the selection's answer for a target of zero or less. Every negative amount whose target the account can fund publishes a transaction whose output 0 has the negative amount as its value and whose change exceeds the input total; how many inputs it spends depends on the target alone. With the amount exactly at the allowance negated (a target of 0), the selection takes every eligible output of the account (script `84`'s operation 68 spends three). Below it (a negative target) the selection returns after the first eligible output, so the transaction spends one. Between the allowance negated and 0 (a positive target below the allowance) the selection is the usual one for that target: usually one input, more when the account holds only small outputs (read from the source; the oracle reported one input for amounts of −1 and −29,999 on simnet in a review run that is not part of the repository's tests). Which error an account that cannot fund the target gets depends on the target alone: a target of zero or less on an account with nothing eligible gets an empty answer and `not enough funds to send to multisig address`, so spec 10 quirk 29's branch is reachable after all; a positive target the account cannot reach gets `InsufficientBalance`.

What each side then holds depends on the backend. A dcrd RPC backend's `sendrawtransaction` fails, since a negative output value fails dcrd's transaction sanity check (read, not run), and `PublishTransactions` returns that error (rpc/client/dcrd/calls.go:224-241, through chain/backend.go:37-39); both sides then roll back, hold nothing of the call and return the error, and the client is told the send failed. A backend that does not wait for a reject (the SPV syncer, which announces the transaction to its peers and returns, spv/backend.go:437-470, and the oracle's recording backend) accepts the publish. Go then holds the multisig row of a negative output and nothing else: its inputs stay unspent and selectable, and the client is told the send succeeded. dcr-purse, which records the transaction before the publish (OQ5 (b), QK-0797), holds besides the multisig row the unmined record of the transaction, its input recorded as spent, a negative unmined credit on output 0 in the imported account, an unmined change credit larger than the input total and the change address's used mark (the P2SH address's used mark does nothing for an imported script), until the transaction is abandoned; the network never takes the transaction, so it never comes back. The scripts state the transaction coming back (operation 69), which brings Go to dcr-purse's state, so the records and exports there are equal; dcr-purse's state without that statement is the one above, read from `crates/purse-wallet/src/multisig.rs` (the record and credits before the publish) and not shown against Go by a test of its own. Found while writing the slice P7 scripts and confirmed by the oracle (2026-12-01) on the four networks: the hand-written scripts `84` to `87`, operation 68 (account 0, the allowance negated: three inputs on simnet, the transaction published, its multisig output negative, every record and export equal once the transaction comes back), operations 70 to 72 (account 4, which holds nothing: the allowance negated and one atom more negative fail with `not enough funds to send to multisig address`; one atom less negative fails with `InsufficientBalance`). Disposition: reproduced (ADR-0012 Rule 1: it repeats and shows in the transaction's bytes); `purse-wallet`'s `create_multisig_tx` takes the amount as Go's does. Whether the JSON-RPC layer, when it is built, rejects a negative amount as `sendtoaddress` does, and whether dcr-purse should then keep recording such a transaction before the publish, are questions for that phase (pending owner, not asked yet).

*2026-12-01 (slice P7, review): the entry restated. Its first text said that a target of zero or less selects one output (a target of exactly 0 selects every eligible output, as operation 68's vector shows) and that a negative amount above the allowance negated gives the usual result (it still publishes a negative output 0 when the account can fund the target). It now cites QK-0505 and QK-0799, which each received a dated note, and gives what dcr-purse holds under OQ5 (b).*

*2026-12-01 (slice P7, second review): an amount above `i64::MAX` less the fee estimate reaches the same outcome from the other side: the sums wrap negative and the call publishes an output of the amount with a negative change. That trigger is QK-0808.*

*Decided, project owner, 2026-12-02: `CreateMultisigTx` keeps Go's behaviour, as disposed above, and dcr-purse keeps recording such a transaction before the publish; the JSON-RPC layer, built in Phase 7, rejects a negative amount for `sendtomultisig`, with a PARITY.md row then (QK-0505; spec 18 §5.21). Only an output of value 0 is skipped by that record (QK-0797's note of this date): the negative P2SH output is credited, and dcr-purse's state without the transaction coming back, which the text above had from reading, is now printed beside Go's by `a_negative_multisig_output_is_credited_as_go_credits_it` (`crates/purse-udb/tests/oracle.rs`, an amount of −1), where Go given the transaction back right after the send reaches it exactly.*

## QK-0807 — sendtomultisig publishes an output to a multisig script AddMultisigOut refuses, then rolls back and returns an error

Spec: [10](specs/10-tx-construction.md) (§4.11; §12 question 5). Source: internal/rpc/jsonrpc/methods.go:4639-4642 (`nrequired = int8(*cmd.NRequired)`: 0 and every other multiple of 256 arrive as 0), :393-426 (`walletPubKeys`: no limit on the number of keys); txscript/v4@v4.1.2 stdscript/scriptv0.go:822-849 (`MultiSigScriptV0` refuses only a negative threshold or one above the number of keys, and writes a key count above 16 as a data push), :277-345 (`ExtractMultiSigScriptDetailsV0`: not valid for a threshold of 0, :299-302, or a key count that is not a small integer, :329-333); wallet/createtx.go:636-646 (the script built and imported; nothing tests it), :700 (published), :707-710 (the filter load of the P2SH address), :712-715 with :304-315 (`insertMultisigOutIntoTxMgr`); wallet/udb/txmined.go:1805-1808 (`AddMultisigOut` returns `errors.E(errors.IO, "invalid m-of-n multisig script")` before writing); wallet/walletdb/interface.go:243-247 (the error rolls the transaction back); for the spend: dcrd at the pin, internal/mempool/policy.go:110-151 (a P2SH input is standard when its precise signature-operation count is at most 15, :23; the redeem script's form is not tested), and dcrd's txscript at the pin (txscript/v4@v4.1.3-0.20261106175134-46e9df48109a) script.go:336-354 (`OP_CHECKMULTISIG` counts as the small integer before it, or 20 when none precedes it)

`sendtomultisig` with a threshold of 0 (a client's `nrequired` of 0, 256, 512 and so on) builds `OP_0 <keys> n OP_CHECKMULTISIG`, and with more than 16 keys builds a script whose key count is a data push; `MultiSigScriptV0` accepts both. Nothing between the script's construction and the publish looks at it: `ImportScript` tests only for a duplicate, and the change, signing and high-fee steps pass. So the call publishes the transaction and loads the P2SH address's filter, and then `insertMultisigOutIntoTxMgr` fails, because `AddMultisigOut` refuses a script `ExtractMultiSigScriptDetailsV0` does not take, and the call returns `wallet.CreateMultisigTx: I/O error: invalid m-of-n multisig script`. No backend or store fault is needed: this is the step after the publish that QK-0793 names ("the multisig row"), reached by client input. Go's rollback removes the change address's row when the call created it, and the imported script when the call imported it, while the network has the transaction. The script is imported by the call unless another call recorded it before (`importscript`, or `addmultisigaddress`, internal/rpc/jsonrpc/methods.go:446), in which case `ImportScript` returns `Exist` and the rollback removes nothing of it; no earlier `sendtomultisig` can have recorded it, since each such send rolls back. The client is told the send failed, although its funds are on the network in a P2SH output. A threshold of 0 needs no signature: anyone who knows the public keys and the threshold can spend the output with a signature script that pushes the redeem script alone, and dcrd relays that spend as standard for up to 15 keys (two signature operations for two keys; read, not run). With more than 16 keys the output needs its signatures and its spend is non-standard (20 signature operations), so it needs a miner that takes non-standard transactions (read, not run). When the transaction comes back from the network, `processTransactionRecord` credits the P2SH output only if the script row exists (`importscript` run before) and writes no multisig row (`ExtractAddrs` does not classify the script as multisig, wallet/chainntfns.go:609-629), so `FetchP2SHMultiSigOutput` never finds it. Found by review of slice P7 (2026-12-01). Confirmed by the oracle (2026-12-01): `an_unrecordable_multisig_script_commits_where_go_rolls_back` (`crates/purse-udb/tests/oracle.rs`) sends 1 DCR from a simnet wallet with no internal row to a 0-of-2 script of two foreign keys and to a 1-of-17 script: Go publishes the transaction (output 0 paying the P2SH address), loads its filter, returns the error above, and its export after the call equals its export before it, `wallet.known_address` of the P2SH address and of internal child 0 answering `NotExist`; the hand-written scripts `84` to `87` end with a session (operations 167 to 185; 789 to 807 in `87`) that imports both scripts first and sends to each from a wallet whose internal branch has rows, where Go's rollback removes nothing that lasts, then states the transaction coming back: every record and export is equal and the multisig output's fetch is refused on both sides. Disposition: the defect is reproduced up to the publish (ADR-0012 Rule 1: the transaction's bytes and the error are Go's); what is kept after the failure is OQ7 (c), decided for every failure after the publish (QK-0793): dcr-purse commits the transaction and its credits (OQ5 (b)), the change row and the imported script, writes no multisig row, and returns Go's error (PARITY.md, `purse-wallet`, multisig and consolidation, item (2); `an_unrecordable_multisig_script_is_published_and_committed` in `crates/purse-wallet/tests/multisig.rs`). Whether dcr-purse should refuse such a script before it publishes (a departure from Go that changes what a client sees: an error and no transaction in place of a published one), and whether the JSON-RPC layer should reject an `nrequired` outside 1 to 16 rather than truncate it to `int8`, are open (pending owner, not asked yet; [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve").

*Decided, project owner, 2026-12-02: `purse-wallet` keeps Go's behaviour up to the publish and OQ7 (c) after it, as disposed above: it does not refuse such a script before it publishes. The JSON-RPC layer, built in Phase 7, rejects an `nrequired` outside 1 to 16, instead of truncating it to `int8`, and more than 16 keys, with a PARITY.md row then (spec 18 §5.21 and Q-B30).*

*2026-12-07 (Phase 7): implemented in `purse-jsonrpc`'s `sendtomultisig` handler (`crates/purse-jsonrpc/src/handlers_tx_sign_send.rs`), rejecting `nrequired` outside `1..=16` (including `0`, negative, and `256`) and `pubkeys.len() > 16` with `-8` (`ErrRPCInvalidParameter`), pinned live against Go in `crates/purse-jsonrpc/tests/oracle_golden.rs` and recorded in [PARITY.md](PARITY.md).*

## QK-0808 — sendtomultisig with an amount near the int64 maximum publishes an output of that amount and a negative change

Spec: [10](specs/10-tx-construction.md) (§4.11). Source: internal/rpc/jsonrpc/methods.go:4634-4638 (`dcrutil.NewAmount(cmd.Amount)`, no bound); dcrutil/v4@v4.0.3 amount.go:61-89 (`NewAmount` rounds `f*1e8` to `int64`, bounding nothing); wallet/createtx.go:595 (`amountRequired := amount + feeEstForTx`), :601-608 (`findEligibleOutputsAmount` for that sum), :661 (`totalInput > amount+feeEstForTx`), :667 (`totalInput < amount+feeEst`), :670, :682 (`change := totalInput - (amount + feeEst)`), :695 with :319-327 and wallet/txrules/rules.go:118-127 (`PaysHighFees`: the input total less the outputs' sum), :700 (published)

Every sum of the amount in `txToMultisigInternal` is an unchecked `int64` sum. For an amount above `i64::MAX` less the fee estimate (`feeEst`, the relay fee for the estimated size: 2,530 atoms at 10,000 atoms per kB for one input with change), both the sum with the allowance and the sum with the fee wrap negative: the selection's target is negative, so the selection returns after the first eligible output (QK-0799); the balance test at :667 is false; change is added (:661, :670), and its value, the input total less the wrapped sum, wraps to a negative value; `PaysHighFees` subtracts the outputs' sum, which wraps the same way, and sees a fee of `feeEst`, so the high-fee check passes; the transaction is signed and published with output 0 paying the amount. For an amount above `i64::MAX` less the allowance but not above `i64::MAX` less `feeEst`, only the selection's target wraps: one input is selected and the call returns `InsufficientBalance`. Through JSON-RPC, `sendtomultisig` takes the amount in DCR as a float: `NewAmount(92233720368.54774)` is 2^63 − 1,024 atoms (`i64::MAX` − 1,023), above `i64::MAX` less the fee at the default relay fee, so a client reaches the publishing range on every network from account 0 (computed with a transcription of `NewAmount`, not run through the RPC server); 92233720368.4 DCR gives `i64::MAX` − 14,776,319 and `InsufficientBalance`; a float that rounds to 2^63 or more converts to `math.MinInt64` on amd64 (QK-0512) and falls under QK-0806. A dcrd RPC backend's `sendrawtransaction` fails, since dcrd's sanity check refuses an output above the maximum atoms or a negative one (read, not run), and both sides roll back and return the error. A backend that does not wait for a reject accepts the publish: Go then holds the multisig row of the output and nothing else; dcr-purse, which records the transaction before the publish (OQ5 (b)), also holds its record, its input spent, a credit of the amount in the imported account and the negative change credit, until the transaction is abandoned, as for QK-0806. Found by review of slice P7 (2026-12-01). Confirmed by the oracle (2026-12-01) on the four networks: the hand-written scripts `84` to `87`, operations 238 and 241 (860 and 863 in `87`), send `i64::MAX` and `i64::MAX` − 1,000 from account 5 at no confirmations: one input, output 0 of the amount, a negative change (−9223372036824769337 for operation 238's input of 30,009,000 atoms), a fee of 2,530 atoms, published; each is stated (`wallet.add_transaction`) and operation 240 fetches the multisig output of `i64::MAX` atoms, every record and export equal; operations 243 to 245 (865 to 867) send `i64::MAX` − 5,000 (only the target wraps), `i64::MAX` less the allowance plus 1, and `i64::MAX` less the allowance: `InsufficientBalance` each. Disposition: reproduced (ADR-0012 Rule 1: it shows in the transaction's bytes); `purse-wallet`'s `create_multisig_tx` makes Go's wrapping sums (`an_amount_whose_sums_wrap_is_published_with_a_negative_change` in `crates/purse-wallet/tests/multisig.rs`). Whether the JSON-RPC layer, when it is built, bounds the amount, and whether `CreateMultisigTx` should refuse such an amount, are pending owner, not asked yet, with the sign check of QK-0505 and QK-0806 ([PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md), "Items found beyond the twelve").

*Decided, project owner, 2026-12-02: `CreateMultisigTx` keeps Go's wrapping sums, as disposed above; the JSON-RPC layer, built in Phase 7, bounds `sendtomultisig`'s amount to the network's maximum atoms, with a PARITY.md row then (QK-0505; spec 18 §5.21).*

*2026-12-07 (Phase 7): implemented in `purse-jsonrpc`'s `sendtomultisig` handler (`crates/purse-jsonrpc/src/handlers_tx_sign_send.rs`), rejecting amounts above `MAX_AMOUNT` with `-8` (`ErrRPCInvalidParameter`), pinned live against Go in `crates/purse-jsonrpc/tests/oracle_golden.rs` and recorded in [PARITY.md](PARITY.md).*

## Phase 8 daemon, config, prompt, and loader dispositions (2026-12-07)

All Phase 8 open questions (OQ1–OQ10) were decided by the project owner on 2026-12-07 ([PHASE8-QUESTIONS.md](PHASE8-QUESTIONS.md), [specs/21-config-cli-lifecycle.md](specs/21-config-cli-lifecycle.md) §13). The following spec 21 quirks were disposed in Phase 8:

- **Spec 21 quirk 14 (`PassPrompt` non-terminal EOF infinite loop, `internal/prompt/prompt.go:133-137`):** Disposition: **fixed** (OQ5 (a), ADR-0012 Rule 2). `purse-prompt::pass_prompt` returns `PromptError::Eof` when 0 bytes are read at EOF instead of clearing `io.EOF` and looping infinitely; `purse-prompt::seed` similarly returns `PromptError::Eof` on immediate EOF at the existing-seed prompt, while optional `Birthday` and `ImportedAccounts` account-name prompts keep clean EOF -> default `"no"` (and `UnexpectedEof` mid-xpub import). Pinned by unit tests in `crates/purse-prompt/src/lib.rs`, `crates/purse-loader/tests/loader_and_wizards.rs`, and `crates/dcr-purse/tests/daemon_e2e.rs`.
- **Spec 21 quirk 23 (`--createtemp` misuse and cancelled `--create` exit 0):** Disposition: **fixed** (OQ5 (a)). Under `Brand::DcrPurse`, `--createtemp` off simnet and cancelled `--create` exit with status code `1` (retained as exit `0` only under `Brand::DcrWallet` for the `tools/oracle/cmd/config` differential). Pinned in `crates/purse-config/src/config.rs` and `crates/dcr-purse/tests/daemon_e2e.rs`.
- **Spec 21 quirk 12 (`--gaplimit=0` accepted in `loadConfig`):** Disposition: **fixed** (OQ6 (a), ADR-0012 Rule 2). Under `Brand::DcrPurse`, `load_config` rejects `--gaplimit=0`; `--rpcmaxclients <= 0` and `--rpcmaxwebsockets <= 0` remain accepted (matching JSON-RPC 429 parity). Pinned in `crates/purse-config/src/config.rs`.
- **Spec 21 quirk 36 (`Loader.CreateNewWallet` omits `MixSplitLimit`, `internal/loader/loader.go:259-274`):** Disposition: **fixed** (OQ6 (a)). `purse-loader`'s `Loader::create_new_wallet` forwards `mix_split_limit` identically to `open_existing_wallet` and `create_watching_only_wallet`. Pinned by `loader_lifecycle_callbacks_and_quirk_36_fix` in `crates/purse-loader/tests/loader_and_wizards.rs`.
- **Spec 21 quirks 1/5 (`--profile`, `--cpuprofile`, `--memprofile` Go pprof flags):** Disposition: **deliberate divergence** (OQ4 (a)). Accepted by `load_config`, logged at `[WRN] DCRW:` noting Go pprof is not built into `dcr-purse`, and execution continues cleanly. Pinned in `crates/dcr-purse/tests/daemon_e2e.rs`.

## Phase 9 staking, voting, VSP, and ticketbuyer dispositions (2026-12-08)

All Phase 9 open questions (OQ1–OQ10) were decided by the project owner on 2026-12-07 ([PHASE9-QUESTIONS.md](PHASE9-QUESTIONS.md), [specs/11-staking-vsp.md](specs/11-staking-vsp.md) §13). The following spec 11 quirks were disposed in Phase 9:

- **`QK-0276` (Double `payfee` submission, spec 11 Q11):** Disposition: **fixed / deliberate divergence** (OQ3 (a)). `VspClient::process` sends `payfee` synchronously; on a clean 200 OK it marks the fee transaction published and schedules `confirm_payment` directly (avoiding a spurious duplicate `payfee` against live `vspd`), while `reconcile_payment` preserves the `ErrFeeAlreadyReceived` -> `confirm_payment` transition for retries and restarts. Pinned in `crates/purse-wallet/tests/p9_vsp_state_machine.rs` (`vsp_purchase_happy_path_single_payfee_q9_hex_and_confirmation`) and verified against live `vspd release-v1.5.0` and scripted Go comparison in `crates/dcr-purse/tests/m4_simnet.rs`.
- **`QK-0277` (No automatic VSP resume after restart, spec 11 Q15):** Disposition: **reproduced** (OQ5 (a)). Restart recovery stays strictly opt-in via `--vsp.sync` (no unsolicited VSP traffic on daemon startup). Verified live in `crates/dcr-purse/tests/m4_simnet.rs`.
- **`QK-0278` (VSP `Process` errors swallowed during `purchaseTickets`, spec 11 Q38):** Disposition: **fixed** (OQ2 (a)). Keeps `purchase_tickets` non-fatal and writes status `errored`, while logging the error and keeping the reconcile timer armed instead of silently dropping the error.
- **`QK-0279` (Leaked UTXO locks on partial VSP purchase, spec 11 Q6):** Disposition: **fixed** (OQ2 (a), ADR-0012 Rule 7). Unused reserved fee credits are unlocked on early publish failure or cancellation (`vsp_utxo_split_retry_and_q6_unlock_on_publish_failure` in `crates/purse-wallet/tests/p9_vsp_state_machine.rs`).
- **`QK-0280` (Raw-byte Pi keys in `payfee`, spec 11 Q9):** Disposition: **fixed** (OQ4 (a)). `VspTicket::treasury_key_policy()` hex-encodes 33-byte Pi keys in `payfee` (matching JSON-RPC, gRPC, and `vspd`). Verbatim policy strings, `votechoices: {}`, and no client-side `max=3` truncation (spec 11 Q52) are preserved. Pinned in `vsp_purchase_happy_path_single_payfee_q9_hex_and_confirmation`.
- **`QK-0281` (Raw URL registry key & first-caller-wins, spec 11 Q10):** Disposition: **partially fixed** (OQ5 (a)). Both `Wallet::vsp` and `Wallet::lookup_vsp` canonicalize URLs via `url.Parse` form so stored hosts always resolve; first-caller-wins policy per URL is preserved.
- **`QK-0282` (Fee jobs idling forever, spec 11 Q14):** Disposition: **fixed** (OQ2 (a)). `reconcile_payment` reschedules on transient `make_fee_tx` / DB errors and `confirm_payment` reschedules on unknown `feetxstatus`; jobs are removed only on terminal outcomes (`ErrTicketCannotVote`, expired, spent, confirmed, pruned).
- **`QK-0283` (`fee = -1` sentinel & nil dereference after `ErrFeeExpired`, spec 11 Q12):** Disposition: **fixed** (OQ2 (a), ADR-0012 Rule 2). On `ErrFeeExpired`, `fee = 0` and `fee_addr = None` are reset alongside `fee_tx` so retry cleanly calls `feeaddress` again without crashing. Pinned in `vsp_fee_expired_q12_invalid_fee_and_process_recovery` and `m4_scripted_vsp_sequence_fee_expiry_and_restart_parity`.
- **`QK-0284` (`ticketbuyer` `Limit` semantics, spec 11 Q19):** Disposition: **reproduced** (OQ8 (a)). Non-mixing `Limit` semantics match Go (`--mixing` ticketbuyer path stays deferred to Phase 11).
- **`QK-0287` (Vote log pairing & tspend order/cap, spec 11 Q16, Q51):** Disposition: **fixed** (OQ7 (a), ADR-0012 Rules 2 & 3). Vote log lines track each built vote's ticket hash directly after skipped tickets; cached tspends iterate in deterministic hash order; treasury votes are capped at 7 (`MaxDataCarrierSize = 256`) and built votes are self-checked with `dcroxide_stake::check_ssgen` before publishing (`vote_on_owned_tickets_agendas_tspends_cap_and_disapprove`).
- **`QK-0289` (Permissive VSP error decoding & Ed25519 pubkey panic, spec 11 Q22):** Disposition: **partially fixed** (OQ5 (a), ADR-0012 Rule 2). Permissive `ErrorResponse` JSON decoding parity is preserved (verified differentially in `crates/purse-vsp/tests/oracle_vsp.rs`), while `new_vsp_client` validates that the configured Ed25519 public key is 32 bytes instead of panicking in `ed25519.Verify`.
- **`QK-0290` (No HTTP timeouts & `votingkey` trace leak, spec 11 Q23):** Disposition: **fixed** (OQ6 (a), ADR-0012 Rule 6). VSP jobs and `TB::run` bind to the daemon/wallet shutdown `Ctx`, HTTP uses cancellable 30 s connect / 60 s read timeouts, and `VSPC` trace dumps redact `votingkey`.
- **Spec 11 Q30, Q40–Q42 (Nested read tx in `VoteOnOwnedTickets` & malformed DB/RPC/VSP panics):** Disposition: **fixed** (OQ7 (a), ADR-0012 Rule 2). `VoteOnOwnedTickets` uses a single read transaction with a cycle-free lock hierarchy, and malformed records return typed errors instead of panicking.
- **Spec 11 Q39, Q43, Q47 (`ProcessedTickets`/`UnprocessedTickets`, `CreateVspPayment` `input >= fee`, `processunmanagedticket`):** Disposition: **reproduced** (OQ8 (a)). Preserves Go's `ProcessedTickets` (mined unspent VSP tickets only), `UnprocessedTickets`, and `CreateVspPayment` `input >= fee` check (`create_vsp_payment_three_regimes_and_insufficient`). Empirical live `vspd release-v1.5.0` verification in `crates/dcr-purse/tests/m4_simnet.rs` confirmed that calling `processunmanagedticket` on an already-confirmed VSP ticket returns `null` cleanly with no error.

## Phase 10 SPV & P2P dispositions (2026-12-08)

All nine Phase 10 open questions (OQ1–OQ9) were decided by the project owner on 2026-12-08 as recommended `(a)` ([PHASE10-QUESTIONS.md](PHASE10-QUESTIONS.md), [specs/14-spv-p2p.md](specs/14-spv-p2p.md) §12). The spec 14 quirks (`QK-0362`–`QK-0399`) were disposed as follows:

- **`QK-0362` (Address manager only works for the first `Syncer.Run`, spec 14 Q-02):** Disposition: **fixed** (OQ2 (a)). `purse_p2p::AddrBook` loads `peers.json` on start and saves periodically (every 10 min when dirty) plus on every clean `Syncer::run` stop and restart, without Go's never-reset start/stop counters.
- **`QK-0363` (gRPC `SpvSync` ignores `--proxy` and `--spvdisablerelaytx`, spec 14 Q-03):** Disposition: **fixed** (OQ3 (a), ADR-0012 Rule 6). `LocalPeer` carries `DialFn` and `disable_relay_tx` by construction so both CLI `--spv` and Phase 12 gRPC `SpvSync` inherit proxy and relay configuration.
- **`QK-0364` (No ban list, `DynamicBanScore` usage, spec 14 Q-04):** Disposition: **reproduced** (OQ1 (a)). Misbehaving peers are disconnected and subject to per-address backoff; `dcroxide-connmgr::DynamicBanScore` matches Go `connmgr/v3@v3.1.4` (`oracle_ban_score_getdata_parity`).
- **`QK-0365` (Unknown or undecodable message disconnects the peer, spec 14 Q-05):** Disposition: **reproduced** (OQ6 (a)). Read loop disconnects on unknown or undecodable wire commands; protocol version is pinned to `11` (`minPver = 9`, never `12`).
- **`QK-0366` (`notfound` for mix messages disconnects peer, spec 14 Q-07):** Disposition: **fixed** (OQ4 (a)). `received_not_found` checks both transaction and mix request tables so `MixMessages` returns `ErrNotFound` as documented while unrequested hashes still disconnect.
- **`QK-0367` (`lru.Cache` capacity is `limit+1`, spec 14 Q-01):** Disposition: **reproduced** (OQ1 (a)). `purse_p2p::lru::Cache` evicts on `len > limit` before insert (`5001` for `invs_sent`, `2001` for `seen_txs`/`seen_mix_msgs`), pinned against Go `dcrwallet/v5/lru` in `oracle_lru_cache_q01_parity`.
- **`QK-0368`, `QK-0372`, `QK-0373`, `QK-0378`, `QK-0385`, `QK-0392`, `QK-0397` (Protocol-11 handshake, stall budgets, unsolicited pong, block locator shape, non-routable peer discovery, `discoverAccounts` snapshot):** Disposition: **reproduced** where observable on W3/W4/W5; block locators match Go's shape, non-routable addresses are dropped by `AddrBook` (while `--spvconnect` allows explicit loopback/LAN peers), and protocol-11 handshake matches Go's `version` payload byte-for-byte (`oracle_p2p_version_payloads_byte_equal`).
- **`QK-0369` (Unordered per-message goroutines, spec 14 Q-08):** Disposition: **improved / deterministic**. `RemotePeer` runs bounded OS reader/writer/trickler/pinger threads (`ADR-0008`), avoiding unbounded per-message thread spawns and preserving per-peer message order.
- **`QK-0370` (`waitForRemote` busy-loop defeating cfilter watchdog, spec 14 Q-10):** Disposition: **fixed** (OQ4 (a), ADR-0012 Rule 2). `wait_for_remote` / `acquire_cfilter_peer` blocks on a condvar/channel with `Ctx` and direct deadline wait instead of spinning. Pinned by `cfilter_watchdog_recovers_after_stall_and_straggler_disconnected` in `crates/purse-spv/tests/sync_harness.rs`.
- **`QK-0371` (`forRemotes` holding `remotesMu` across network sends, spec 14 Q-22):** Disposition: **fixed** (OQ4 (a), ADR-0012 Rule 2). `Publish*` snapshots connected peers outside `remotesMu`, announces to all connected peers without stopping on the first failure, and wakes `send_message` immediately on peer disconnect.
- **`QK-0374`, `QK-0375`, `QK-0376` (Initial sync pipeline & announcement lock, ADR-0014 `S1–S6`, `S10`, `S12`, `S13`, `S15`, `R6–R8`):** Disposition: **deliberate divergence** (project owner, 2026-11-19, ADR-0014; OQ7 (a)). `purse-spv` runs unlocked header/cfilter validation and `ChainSwitch` (`S1–S3`), pipelined `getheaders` with `last_sent_tip` prefix deduplication (`S5`), sliding window `K = 40` batched `getcfsv2` (`≤ 6`/peer, excluding active header peer, `S6`/`S13`), latency-weighted peer selection with uniform-random exploration and ≥2-peer tip agreement (`S10`), peer retention after sync with `peer_h = last_h.max(init_h)` (`S12`), ADR-0019 `FB1`/`FB2`/`FB11–13` below-birthday filter skip & on-demand rescan (`S15`), and overlapped parallel rescan with multi-peer block fetch (`R3–R8`). Verified in `crates/purse-spv/tests/sync_harness.rs`, live M5 simnet/`testnet3` acceptance (`crates/dcr-purse/tests/m5_simnet.rs`), and the 2026-12-08 `machine d1` benchmark ledger entry.
- **`QK-0377` (Negative advertised `initHeight` wrapping unsigned in `'too few headers'` check, spec 14 Q-26):** Disposition: **fixed** (OQ6 (a), ADR-0012 Rule 2). Negative `init_height` is clamped/guarded against unsigned wrap.
- **`QK-0379`, `QK-0390`, `QK-0391`, `QK-0399` (`addrmgr v3.0.0` corrupt-file spin & internals, spec 14 Q-20(c)):** Disposition: **handled via `dcroxide-addrmgr` (Option (a), ADR-0009 Open point 3 settled 2026-12-08)**. Corrupt `peers.json` resets cleanly without spinning; bidirectional `peers.json` v1 interop and `IsRoutable`/`GroupKey`/`AddAddresses`/`GetAddress` parity (with accepted ORCHIDv2 divergence) are pinned in `oracle_addrmgr_v3_parity_and_peers_json_interop`.
- **`QK-0380` (Seeder HTTP laxity, spec 14 Q-21):** Disposition: **fixed** (OQ5 (a)). HTTPS seeder uses HTTP/1.1 + `Accept-Encoding: gzip`, 1 min timeout, 4096-byte / 16-entry cap, fresh decode struct per object, and rejects non-200 responses with a warning while keeping `chaincfg v3.3.0`'s three mainnet and three testnet3 hosts (`oracle_seeders_match_chaincfg_v3_3_0`).
- **`QK-0381` (`--spvconnect` local DNS leak under `--proxy` & failed handshake socket leak, spec 14 Q-12):** Disposition: **fixed** (OQ3 (a), ADR-0012 Rule 6). Skips local DNS resolution on non-IP `--spvconnect` hostnames when `--proxy` is active (forwarding `host:port` through SOCKS5 `DialFn`) and explicitly closes the TCP stream on failed handshakes.
- **`QK-0382`, `QK-0383`, `QK-0384`, `QK-0386`, `QK-0387`, `QK-0388`, `QK-0389`, `QK-0393`, `QK-0394`, `QK-0395`, `QK-0396`, `QK-0398` (Internal SPV/P2P error propagation, `Ctx` scoping, deterministic tie-breaks, unused Go dead code, write ack error visibility):** Disposition: **fixed / clean Rust architecture** under ADR-0008 and ADR-0012 Rules 2 & 3 (`Ctx` propagated throughout `Syncer::run`, `CFiltersV2` early exit returns a real error instead of nil filters, writer errors propagate cleanly, peer selection uses an independent RNG source outside `purse-rand`).

## Phase 11 StakeShuffle mixing dispositions (2026-12-08)

All eight Phase 11 open questions (OQ1–OQ8) were decided by the project owner on 2026-12-08 as recommended `(a)` ([PHASE11-QUESTIONS.md](PHASE11-QUESTIONS.md), [specs/12-mixclient-protocol.md](specs/12-mixclient-protocol.md) §13, [specs/13-wallet-mixing-integration.md](specs/13-wallet-mixing-integration.md) §13):

- **Spec 12 `Q3`, `Q5`, `Q6`, `Q10`, `Q14`, `Q32`, `Q33` (Secret hygiene & reliability in `purse-mixclient`):** Disposition: **fixed / deliberate divergence** (OQ2 (a), ADR-0012 Rules 2/6/7).
  - `Q3` (post-re-formation ChaCha20 offset): `purse-mixclient` records `kx_prng_offset` immediately after `NewKX` and seeks the deterministic session ChaCha20 stream back before every `Encapsulate` pass so ciphertexts remain blame-verifiable after non-fresh session re-formation.
  - `Q6` (never re-queue revealed secrets): tracks `revealed_any` across pairing iterations so any peer that has revealed `MsgMixSecrets` (`RS`) is never re-queued into a later session.
  - `Q10` / `Q32` / `Q33` (orphaned/hung `Dicemix` calls): bounded result delivery and clean shutdown cancellation prevent callers from hanging when sessions terminate or the client stops.
  - `Q14` (per-run coinjoin builder): each protocol run clones a fresh coinjoin template rather than mutating shared template state across retries.
  - `Q5` (ADR-0010 Open point 5 non-solving FP wait): the test-only non-solving FP wait path blocks on a condvar/deadline rather than busy-spinning.
- **Spec 12 `Q1`, `Q2`, `Q4`, `Q8`, `Q11`, `Q12`, `Q19`, `Q22`, `Q28`, `Q34`, `Q35`, `Q37`, reveal-before-recording (Wire & exclusion-set protocol-agreement rules):** Disposition: **reproduced** (OQ3 (a)). `Run == 0` initial run counter, post-DC `begin + 5T` wait, `Q4` size-limit PR truncation, `Q8` wire `mtot <= 512` SR cap, `Q11` 3-minute `testnet3` / 10-minute other epochs, `Q12` decapsulation blame attributed to the decapsulating peer, `Q19` `totalPRs / 2` integer blame-agreement threshold, `Q22` null witness fields in `MsgMixConfirm` unsigned tx hash, `Q28` duplicate blame count arithmetic, `Q34` `RemoveConfirmedSessions` at epoch tick, `Q35` unreduced SR comparison during blame verification, `Q37` non-gating send errors, and reveal-before-recording ordering are all reproduced strictly and verified against Go `dcrd/mixing@v0.7.5` in `crates/purse-mixclient/tests/{oracle_mixing,client_protocol,go_interop}.rs`.
- **Spec 12 `Q41` & Spec 13 `Q3` (Half-signed `CoinJoin.Tx()` on 2nd+ local request in same session):** Disposition: **fixed / deliberate divergence** (OQ4 (a)). Every local `CoinJoin` participating in the same completed session receives the **fully signed** merged transaction (same tx hash and `MixedIndices`), fixing half-signed `SplitTx` in multi-ticket mixed buys while retaining idempotent `-40` duplicate/already-mined publish tolerance (`wallet_mixed_ticket_purchase_e2e` in `crates/purse-wallet/tests/mixing.rs`).
- **Spec 13 `Q2` (Negative `--mixsplitlimit` panic):** Disposition: **fixed** (OQ5 (a), ADR-0012 Rule 2). `Wallet::open` rejects negative `mix_split_limit` with `Kind::Invalid` instead of panicking on negative semaphore capacity; `0` stays valid as non-acquiring semaphores (`wallet_open_rejects_negative_mix_split_limit` in `crates/purse-wallet/tests/mixing.rs`).
- **Spec 13 `Q15` (`splitPoints` / `smallestMixChange` / `findEligibleOutputsAmount`):** Disposition: **reproduced** (OQ5 (a)). Verified differentially against `tools/oracle/cmd/mixing` in `oracle_denom_select_and_expiry_matches_go`.
- **Spec 13 `Q16` (`OP_SSTXCHANGE` eligibility under `MixAccount`):** Disposition: **fixed / deliberate divergence** (OQ5 (a), empirically confirmed against live `dcrd release-v2.1.7`). Upstream `dcrd/mixing@v0.7.5/mixpool/mixpool.go:1485-1501` only accepts `utxo.Opcode` in `{0, OP_SSGEN, OP_SSRTX, OP_TGEN}`; live simnet test `m6_live_simnet_q16_op_sstxchange` confirmed unmodified Go `dcrwallet 54b85b33` `mixaccount` submits confirmed `OP_SSTXCHANGE` (`Tree = TX_TREE_STAKE`) outputs with `Opcode = 0` and is rejected by `dcrd` with bannable `ErrInvalidUTXOProof` (`invalid UTXO ownership proof`), whereas explicit `mixoutput <txid>:2` on both Go and Rust defaults `Tree = TX_TREE_REGULAR` and fails with `output <txid>:2 is not unspent`. `dcr-purse`'s `Wallet::mix_account` excludes `OP_SSTXCHANGE` credits cleanly (`mix_account_skips_op_sstxchange_outputs` in `crates/purse-wallet/tests/mixing.rs` and `m6_live_simnet_q16_op_sstxchange` in `crates/dcr-purse/tests/m6_mixing.rs`).
- **Spec 12 `Q16` (Wrong log variable / missing arg) & shutdown latency:** Disposition: **fixed** (OQ6 (a)). `MIXC` and `MIXP` subsystem loggers are wired cleanly without format mismatches, and `Client::run(ctx)` stops forming new sessions immediately on shutdown, returns `ErrStopping` to unpaired callers, and bounds in-progress session drain by the stage/epoch deadline.
- **ADR-0010 (`--csppsolver` ignored):** Disposition: **deliberate divergence** (D8 / ADR-0010). `--csppsolver` is accepted for CLI compatibility, never executed, and logs one warning under `--mixing` (`--csppsolver is ignored: mixing roots are solved in process`); `PRFlagCanSolveRoots` is always advertised using the in-process `purse-mixsolver`.

## Phase 12 gRPC 10.0.0 and Decrediton dispositions (2026-12-09)

All Phase 12 open questions (OQ1–OQ8) were decided by the project owner on 2026-12-09 ([PHASE12-QUESTIONS.md](PHASE12-QUESTIONS.md), [specs/19-grpc-wallet-service.md](specs/19-grpc-wallet-service.md) §13, [specs/20-grpc-other-services.md](specs/20-grpc-other-services.md) §13, [ADR-0004](adr/0004-grpc-transport.md), [ADR-0015](adr/0015-notification-delivery.md)):

- **Spec 20 `Q1` (`QK-0247`, `CreateWallet` crossed `set_birth_height` / `set_birth_time` flags):** Disposition: **fixed / deliberate divergence** (OQ3 (a)). `WalletLoaderService.CreateWallet` honors `set_birth_height` and `set_birth_time` as named so ADR-0019 birthday-bounded filter omission works accurately over gRPC (Decrediton `release-v2.1.7` sets neither flag). Pinned in `crates/purse-grpc/tests/spec20_services.rs`.
- **Spec 20 `Q3` / `Q4` (Wallet service `CloseWallet` -> reopen panic & stale pointer):** Disposition: **fixed / deliberate divergence** (OQ3 (a), ADR-0012 Rule 2). All 5 wallet-dependent services (`WalletService`, `AccountMixerService`, `TicketBuyerService`, `VotingService`, `NetworkService`) read `Loader`'s current wallet dynamically; `CloseWallet` revokes readiness (`FailedPrecondition: service walletrpc.<Name> is not ready`) and a subsequent `OpenWallet` cleanly rebinds all 5 services. Pinned in `crates/purse-grpc/tests/spec20_services.rs`, `crates/dcr-purse/tests/daemon_e2e.rs`, and headless Decrediton M7 acceptance.
- **Spec 20 `Q7` / `Q9` (`CreateWallet` `mix_split_limit` & concurrent `OpenWallet`):** Disposition: **fixed** (OQ3 (a) / Phase 8 OQ6 (a)). `Loader::create_new_wallet` forwards `mix_split_limit`, and `OpenWallet` stays mutex-serialized emitting `"missing database file"` (matched by Decrediton `release-v2.1.7`) or `wallet already opened`.
- **Spec 20 `D7` / `D10` / `Q13` / `Q37` (gRPC `RpcSync`/`SpvSync` proxy bypass & concurrent sync race):** Disposition: **fixed / deliberate divergence** (OQ4 (a), ADR-0012 Rule 6). gRPC-started `RpcSync` and `SpvSync` apply the daemon's configured SOCKS5/Tor `DialFn` (`--proxy`/`--torisolation`) and `--spvdisablerelaytx`, and hold an atomic `SyncGuard` from precondition check through stream exit.
- **Spec 20 `D2` / `Q5` (`RunTicketBuyer` / `RunAccountMixer` post-call lock state):** Disposition: **reproduced** (OQ4 (a)). When unlocked via request passphrase, the wallet stays unlocked after `RunTicketBuyer`/`RunAccountMixer` (matching Go and Decrediton UI expectations) while request passphrase buffers are zeroed immediately after use.
- **ADR-0015 Open point 2 (`QK-0737`, slow notification stream overflow):** Disposition: **deliberate divergence** (OQ5 (a)). `TransactionNotifications`, `AccountNotifications`, and `ConfirmationNotifications` return gRPC **`ResourceExhausted`** when a slow consumer exceeds ADR-0015's bounded byte queue (8 MiB/client, 256 MiB global), verified safe with `decred/decrediton@release-v2.1.7` `NotificationActions.js`; `RpcSync` and `SpvSync` keep Go's blocking back-pressure.
- **Spec 19 `Q8` (`QK-0529`, `ConfirmationNotifications` empty batch & half-close):** Disposition: **reproduced** (OQ5 (a)). Emits empty confirmation batches on tip change (`QK-0529`) and returns `Unknown`/`EOF` on client half-close. Verified differentially against Go `dcrwallet 54b85b33` in `crates/dcr-purse/tests/m7_grpc_diff.rs`.
- **Spec 19 `Q3` / `Q4` / `Q7` / `Q22` & Spec 20 `Q15` / `Q18` / `Q26` (Error codes, RAW handlers, `Spender` text, `AdditionalScript`):** Disposition: **reproduced** (OQ2 (a), ADR-0011 ET-003). Reproduces Go's `errorCode` table (empty arms -> `Unknown`), RAW error handlers (`PurchaseTickets`, `GetAccountExtendedPubKey`, `ValidateAddress`, `SetTSpendPolicy`, `VerifyMessage` malformed sig), `":: "` rendering, `Spender` messages (`Q7`), and deterministic `AdditionalScript` error text (`Q22`).
- **Spec 19 `Q10` (`Import*` `scan_from`/`discover_from` checks) & Spec 20 `D8` (`DecodeRawTransaction`):** Disposition: **reproduced** (OQ6 (a)). Preserves inverted `scan_from`/`discover_from` checks (`Q10`) and `DecodeRawTransaction` `commitment_amount = 0` / odd ticket outputs `STAKE_SUBMISSION` (`D8`); verified live against Go `dcrwallet 54b85b33` in `m7_grpc_diff.rs`.
- **`QK-0729` (Seed/passphrase redaction in `GRPC` interceptor logs):** Disposition: **fixed / deliberate divergence** (OQ6 (a), ADR-0012 Rule 6). All request secret buffers (`passphrase`, `private_passphrase`, `seed`, `password`) are zeroed on drop and `GRPC` error logs redact seed words and passphrases.
- **Deterministic map-ordered replies (OQ6 (a), ADR-0012 Rule 3(a)):** `GetCoinjoinOutputspByAcct`, `GetTrackedVSPTickets`, `GetVSPTicketsByFeeStatus`, `TSpendPolicies`, `TreasuryPolicies`, and `ConfirmationNotifications` tip updates are returned in deterministic sorted order.
- **ADR-0005 / ADR-0013 (`wallet.db` absence under Decrediton `release-v2.1.7`):** Disposition: **deliberate divergence** (OQ7 (a)). `dcr-purse` writes only `wallet.redb` (never creates a dummy `wallet.db`). Unmodified Decrediton `release-v2.1.7` displays a cosmetic `"Setup incomplete"` badge on the wallet-selector card when `wallet.db` is absent, while clicking the wallet opens `wallet.redb` cleanly via `WalletLoaderService.OpenWallet`.
