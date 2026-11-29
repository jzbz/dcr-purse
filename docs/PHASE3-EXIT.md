# Phase 3 exit record (wallet database logic)

The brief's Phase 3 exit (section 6) has four clauses that gate the phase,
as the brief's dated note of 2026-11-28 in the exit places them. This
record names, for each, the tests that hold it, what they compare, how
many cases and from which seeds, and what is left. It then gives the
upstream-test table, the shape table, two notes on coverage depth, the
items carried into Phase 3 with their dispositions, the decisions of
2026-11-28 and 2026-11-29 the repository records, the runs this record
cites, the measurement, and what the Phase 3 section asks for beyond its
exit sentence. The exit's sentence that the sweep "is repeated through
JSON-RPC at Phase 7 and gRPC at Phase 12" names later phases' work and
gates nothing here.

*Closed by the project owner on 2026-11-29, on the terms under "Verdict"
below: every exit clause is held by tests that pass, the Verdict's items
1 to 5 are placed in the phases its dated notes name, and what this
record lists as left stays listed as left, carried to the phases named.*

The code is `crates/purse-udb` (the address manager, the transaction
store, the auxiliary records and creation, over `purse-store` schema
version 1). Parity pin: dcrwallet `54b85b33`. dcroxide pin: `1587ca1`.
Reference Go: go1.27.4. The record was written at `98ee361` plus the
uncommitted change that adds it and one Go test of its section 4
(`tools/oracle/cmd/oprunner/exitrecord_test.go`). `98ee361` changes
records and doc comments only against `4f0a392` (`git diff-tree -r
4f0a392 98ee361`: `README.md`; seven files under `docs/`, namely
`PHASE0-EXIT.md`, `PHASE2-EXIT.md`, ADR-0003, ADR-0014, the ADR index,
`bench-ledger.md` and the brief; and comment lines alone in
`crates/purse-udb/src/lib.rs`, `src/txstore/mod.rs` and
`tests/measure.rs`), so `4f0a392`'s code, with that Go test besides, is
the code of this exit, and the CI run at `4f0a392` below runs all of it
but that test.

All counts below are for the default sizes the normal test suite
(`PURSE_REQUIRE_ORACLE=1 cargo test --workspace`, as CI runs it on four
platforms) uses, unless stated otherwise. The suite's totals and the
per-file test counts are the run of record's under "Runs" below; the
per-test counts (scripts, operations, groups, sweep reads) are what the
tests print, which that run does not show, and were read from the
`--nocapture` run of `purse-udb`'s tests made after it on the same tree
(also under "Runs"). Both ran on an x86_64 Linux desktop with
`PURSE_TEST_SEED` unset, so each test's inputs are fixed by its label.
Setting `PURSE_TEST_SEED` varies them, and each test prints the value
that reproduces it. The campaign counts quoted from `docs/PARITY.md` are
that ledger's, run by hand at the seeds it names, and were not run again
for this record.

## 1. The operation-script differential over every method

> the operation-script differential passes on return values and logical export for a corpus covering every `Manager` and `Store` method

**Held by** `crates/purse-udb/tests/oracle.rs` and `tests/frozen.rs`,
against dcrwallet's own `wallet/udb` on bbolt through the oracle
`tools/oracle/cmd/oprunner` (ADR-0002). Each script runs through Go and
through the Rust runner (`tests/support/runner.rs`, over `purse-store`);
every record must be equal (the same value, or an error of the same kind
and text), and the logical exports at every `rt.checkpoint` and at the
end must be equal section by section under the masked observable
profile (ADR-0001 section 8), every `[privcheck]` verdict `yes` on both
sides; the sections no comparison compares (`[bad]`, `[unknown]`,
`[residue]`) may hold only what ADR-0001 section 11's rule names
(`compare::check_uncompared`). `update` and `view` groups run as one
store transaction, address manager members included (ADR-0002, addendum
"Groups in the Rust runner as one store transaction").

**Every method.** At the pin `wallet/udb` exports 146 entry points, 104
of them methods of `*Manager` (48) and `*Store` (56). Go's
`TestVocabularyCoversEveryEntryPoint`
(`tools/oracle/cmd/oprunner/coverage_test.go`) holds that every one is
named by some operation's `calls`, but five package functions listed
with a reason: `Initialize` and `InitializeWatchOnly` (run by the
script's setup), `Upgrade` and `Migrate` (ADR-0013) and `UseLogger`
(logging; crate `txstore`, choice 5). None of the five is a method. On
the Rust side `supported_operations_are_gos_and_all_exercised` holds
that every operation the Rust runner implements is one of Go's and is
run by the hand-written corpus, and that every operation of Go's
vocabulary is implemented or named in `PENDING` with its reason. No
method is named only by a `PENDING` operation (`udb.needs_migration`,
`udb.set_vsp_host`, `udb.set_vsp_pub_key` and the five `wallet.*` ones):
`wallet.open` ends with `Manager.Close` of the copied udb, which
`rt.reopen`, implemented on both sides, also calls; the others call the
package functions `NeedsMigration`, `SetVSPHost`, `SetVSPPubKey` and
`Open`, or methods of the wallet package's `Wallet`. So every one of the
104 methods is called by an operation the hand-written corpus runs on
both sides.

| Test | What | Default size |
|---|---|---|
| `hand_written_scripts_match_go` | the hand-written corpus, `crates/purse-udb/tests/data/opscripts` (`01` to `59`, no `17`), on all four networks: the address manager (`01` to `27`), the transaction store (`28` to `38`, `38-upstream-tx-tests` the upstream transaction store tests' steps), the auxiliary records (`39` to `41`) and the shapes (`42` to `59`, section 3) | 58 scripts, 5,329 operations equal |
| `replay_frozen_vectors`, `vectors_are_the_corpus_and_name_the_pin`, `checkpoint_vectors_are_the_scripts_checkpoints` | Go's records and export digests of the same corpus replayed without Go | 58 scripts, 5,329 entries (`addrmgr_opvectors.txt`, body SHA-256 `8bf771a0…`), and the checkpoint and final exports under `tests/data/opvectors` |
| `generated_scripts_match_go`, `generated_watching_only_scripts_match_go`, `generated_passphrase_scripts_match_go`, `generated_change_scripts_match_go` | seeded generated address manager scripts (seed wallets, watching-only, per-account passphrases and voting accounts, passphrase changes) | 24 seed-wallet scripts (439 operations), 16 watching-only (329), 12 passphrase (253) and 12 passphrase-change (261), every operation equal |
| `generated_txstore_scripts_match_go`, `generated_txstore_credit_scripts_match_go`, `generated_txstore_cms_scripts_match_go`, `generated_txstore_select_scripts_match_go` and their four `_group_` variants | seeded generated transaction store scripts, plain and in groups, the random operations and the bytes they draw compared exactly | 24 scripts (1,130 operations), 12 credit (648), 4 commitment and multisig (313) and 2 selection (104); in groups 8 (460 operations in 81 groups), 4 (191 in 36), 2 (141 in 27) and 1 (54 in 11); every operation equal |
| `generated_aux_scripts_match_go`, `generated_aux_group_scripts_match_go` | seeded generated auxiliary record scripts, plain and in groups | 8 scripts (667 operations); 4 group scripts (427 operations in 66 groups) |
| `generated_process_transaction_record_scripts_match_go` (`tests/groups.rs`) | generated groups shaped like dcrwallet's `processTransactionRecord`, address manager and transaction store members in one transaction | 4 scripts, 325 operations in 14 groups (19 address manager members) |
| the frozen generated sets (`replay_generated_vectors`, `replay_watching_only_vectors`, `replay_passphrase_vectors`, `replay_change_vectors`, `replay_txstore_vectors`, `replay_txstore_credit_vectors`, `replay_txstore_cms_vectors`, `replay_txstore_select_vectors`, `replay_aux_vectors`, `replay_ptr_vectors`), each with its `_are_the_seeded_set` check | fixed generated sets, replayed without Go | 48, 32, 24, 24, 24, 16, 8, 8, 8 and 8 scripts (986, 656, 433, 511, 1,134, 848, 474, 428, 524 and 662 entries) from the fixed seeds `0x5eedf40200000001` to `0x5eedf40200000009` and `0x5eedf40200000b07` |
| `go_corpus_scripts_match_go`, `replay_go_corpus_vectors`, `go_corpus_group_scripts_match_go`, `go_corpus_15_is_a_pinned_divergence`, `replay_go_corpus_15_vectors` | the Phase 0 Go corpus (`crates/purse-export-check/tests/data/opscripts`, ADR-0002 section 6, item 3) | 13 of its 18 scripts whole, 567 records; 67 records before the refused operation of four more; `15-rollback-bookkeeping` pinned (66 frozen records); the six frozen vectors replayed (four whole, two to the refused operation) |
| `generated_scripts_draw_every_ported_operation`, `txstore_generator_draws_only_ported_operations`, `aux_generator_draws_every_auxiliary_operation` | the generators draw every ported operation and only those | — |
| `divergences_from_go_are_as_recorded` and the pinning tests named in PARITY.md's `purse-udb` rows (`tests/oracle.rs`, `tests/groups.rs`, `tests/guards.rs`) | each recorded divergence, Go's answer beside dcr-purse's | named scripts |
| `uncompared_sections_refuse_what_the_rule_does_not_name`, `checkpoint_names_are_refused_as_go_refuses_them`, `a_count_after_an_unspent_write_in_a_group_is_gos_committed_count`, `generated_group_scripts_never_count_after_an_unspent_write`, `quirk_citations_by_record_index_are_pinned` (`tests/guards.rs`) | the differential's own guards | named cases |

The larger campaigns, run by hand at the seeds PARITY.md names for each
(its rows "`wallet/udb` — address manager" and "transaction store logic"
and its items "`purse-udb`", "`purse-udb` transaction store" and
"`purse-udb` auxiliary records"), were not run again for this record;
among them 3,000 seed-wallet scripts at `PURSE_TEST_SEED=0x11200001`,
400 selection scripts (25,801 operations) at `0x7a3e0601` and
`0x7a3e0602`, and 400 auxiliary scripts (31,774 operations) at
`0x7a3e0801` and `0x7a3e0802`, every operation equal.

**Depth of three methods (the Phase 3 audit's note N5).** Every method is
called, but three are only reachable in their refusing or empty path at
the pin: `InsertMissingCFilters`, `IsMissingMainChainCFilters` and
`MissingCFiltersHeight`. In Go only the database upgrades ever write
`have_cfilters` 0, so a wallet `Initialize` creates, like one
`purse_udb::initialize` creates, never has a missing filter; the scripts
(`28-txstore-chain`, `31-txstore-groups` and the generated ones,
`tests/support/txgen.rs`: "Refused by both: have_cfilters is always
set") compare Go's refusal and its "none missing" answers only. The
paths that walk missing filters are held without the oracle by
`filters_below_the_birthday_follow_adr_0019` and
`pending_birthdays_follow_fb11_and_fb12` (`tests/txstore.rs`), and
`MissingCFiltersHeight`'s start at the birthday height is a recorded
divergence (ADR-0019 FB9 (a); PARITY.md, `purse-udb` transaction store,
item (1); crate `txstore`, module documentation). A missing-cfilters
state against Go waits for the simnet harness (ADR-0002, "What remains
open", item 4; "Verdict", item 4). *(Placed in Phase 5, with the simnet
harness: decided, project owner, 2026-11-29.)*

**Not covered:** the address manager's draws after setup in Go's order
(ADR-0002 open item 2, still open: the Rust runner gives the address
manager a stream of its own, so its comparisons stay masked; section 2
for creation); `rt.reopen` after every write in a generated mode
(ADR-0002, "What remains open", item 3, open). Both are listed under
"Verdict", items 2 and 3. *(2026-11-29: the first is placed in Phase 4,
the second in the nightly job from Phase 5: decided, project owner,
2026-11-29; "Verdict", items 2 and 3.)*

## 2. Same-seed creation

> a wallet created by Rust and one created by Go from the same seed and passphrases have equal logical exports

**Held by** `crates/purse-udb/tests/oracle.rs`, through both runners'
creation entry points: Go's `udb.Initialize` and `InitializeWatchOnly`,
and `purse_udb::initialize` and `initialize_watch_only`
(`crates/purse-udb/src/initialize.rs`). The masked observable profile
meets the clause, with the fact of the draws on Go's stream recorded
beside it (decided, project owner, 2026-11-28; ADR-0002 open item 2,
dated note; PARITY.md, "`purse-udb` creation").

| Test | What | Default size |
|---|---|---|
| `same_seed_creation_matches_go` | the creation matrix (`creation_set`, `tests/support/generator.rs`) on all four networks: seeds of 16, 32 and 64 bytes, one with a stripped purpose key and one with a stripped coin type key (QK-0028); empty, ASCII and non-ASCII public passphrases; `Initialize` alone, the three restore birth rows and the new seed's of `dcrwallet --create`, and watching-only creation of each coin type; every record and the export equal, masked | 121 scripts (85 on simnet, 12 on each other network), 105 operations, every record and export equal |
| `creation_flows_write_walletsetups_birth_rows` | Go's birth row of each flow against `walletsetup.go`'s | every simnet script of the set |
| `creation_draws_on_gos_stream` | on Go's stream the setup draws Go's bytes and the flows' operations none, the final exports equal unmasked | 27 scripts, one per network and flow |
| `replay_creation_vectors`, `creation_vectors_are_the_seeded_set` (`tests/frozen.rs`) | the same set frozen | 121 scripts, 105 entries, seed `0x5eedf40200000c00` (`creation_vectors.txt`) |
| `a_failing_initialize_commits_nothing`, `a_random_source_failing_at_each_request_commits_nothing`, `a_failing_commit_leaves_nothing_or_the_whole_wallet` (`tests/initialize.rs`) | a failed creation leaves nothing, or the whole wallet only after a commit of unknown outcome | named cases |
| `refused_setups_fail_both_runs_alike`, `watching_only_creation_refuses_an_extended_private_key` (`tests/oracle.rs`) | refused creations, QK-0762 | named cases |
| `random_seeds_match_go`, `leading_zero_seeds_match_go`, `seed_lengths_match_go`, `frozen_wallet_lines` (`tests/wallet_diff.rs`) | Phase 1's seed differential through `purse-udb`'s address manager: account keys and first addresses | PHASE1-EXIT.md, section 1 (4,000 random seeds; 400,000 screened) |

The same matrix ran against Go on 2026-11-27 at `PURSE_TEST_SEED` 0,
`0x7a3e0b01` and `0x7a3e0b02`, 121 scripts each (PARITY.md, "`purse-udb`
creation"); not run again here.

**Not covered:** the wallet-level flows (`walletsetup.go`'s prompts,
`Wallet.UpgradeToSLIP0044CoinType`, the restore's discovery and rescan),
which are the wallet crate's (Phases 4, 5 and 8). Creation's equality
unmasked is a diagnostic on Go's stream, not the profile the clause is
met by.

## 3. The wallet shapes

> the wallet shapes the import corpus was to cover (many accounts, imported keys and scripts, voting accounts, tickets in every state, multisig, VSP records, unmined and unpublished transactions) are built on both sides by the same operation scripts (ADR-0002), or reached by restoring the same seed on both sides against the same recorded chain history, and for each the logical exports are equal and a sweep of the `wallet`-level query methods returns equal results

As placed on 2026-11-28 (decided, project owner; the brief's dated note
in the exit; PARITY.md, "Wallet shapes"): Phase 3 keeps a `udb`-level
sweep over every shape, the `wallet`-level sweep being placed at Phase
5's exit with its thin wrappers optionally at Phase 4; "for each" is met
by both the separate shape scripts and one combined wallet per network;
tickets "in every state" are both the store-level and the tip-relative
states. The shapes are built by the same operation scripts on both sides;
none is reached by restoring a seed.

| Shape | Script (simnet; testnet3) | Tests | Sweep reads (simnet; testnet3) |
|---|---|---|---|
| Many accounts: 105 BIP0044 and 2 imported xpub accounts, gaps, both branches synced, renames | `42-shape-accounts`; `43-shape-accounts-testnet3` | `hand_written_scripts_match_go`, `shape_sweep_matches_go`, `shape_corpus_is_complete`, `shape_definition_check_catches_a_lost_defining_op`, `accounts_check_does_not_count_voting_accounts_as_xpub_accounts`, `replay_frozen_vectors`, `replay_shape_sweep_vectors` | 1,985; 1,985 |
| Imported private keys and scripts with credits, mined, unmined and spent | `44-shape-imports`; `45-shape-imports-testnet3` | the same | 164; 164 |
| A watching-only wallet's imported public keys and scripts with credits | `46-shape-imports-watching`; `47-shape-imports-watching-testnet3` | the same | 158; 158 |
| Imported voting accounts holding credits | `48-shape-voting`; `49-shape-voting-testnet3` | the same | 195; 195 |
| Tickets in every store-level and tip-relative state: unmined, immature, matured and unspent, voted (vote mined and unmined), missed and revoked, expired and revoked, a revocation unmined, commitments added and redeemed | `50-shape-tickets`; `51-shape-tickets-testnet3` | the same, `ticket_state_check_catches_a_ticket_moved_to_another_block`, `extend_count_is_plain_extends`, `extend_count_in_a_group_is_plain_extends` | 460; 460 |
| Multisig outputs of two P2SH scripts across a rollback | `52-shape-multisig`; `53-shape-multisig-testnet3` | the same, `shape_run_check_catches_a_lost_rollback_or_double_spend` | 179; 179 |
| VSP tickets in fee statuses 0 to 3 on two hosts, treasury and agenda policies | `54-shape-aux`; `55-shape-aux-testnet3` | the same | 322; 322 |
| Unmined chains, unpublished transactions, a mined double spend, `RemoveUnconfirmed`, `PruneUnmined` | `56-shape-unmined`; `57-shape-unmined-testnet3` | the same, `shape_run_check_catches_a_lost_rollback_or_double_spend` | 302; 302 |
| One wallet holding every shape but the watching-only imports | `58-shape-combined`; `59-shape-combined-testnet3` | the same | 2,887; 2,887 |

Each shape script runs with the hand-written corpus (clause 1), every
record and every export equal; `shape_sweep_matches_go` runs each again
followed by its sweep (the address manager's, transaction store's and
auxiliary getters' reads over the accounts, addresses, transactions,
outpoints, tickets and auxiliary records the shape's export names),
every record and export equal, the record counts asserted. In the
`--nocapture` run under "Runs": 18 shapes, 2,778 shape operations and
13,304 sweep reads equal, each shape's sweep reads those of the table. Frozen:
`shape_sweepvectors.txt`, 18 scripts, 16,082 entries (body SHA-256
`df9634f2…`), replayed with each run's state checks (`check_run`) by
`replay_shape_sweep_vectors`. No divergence from Go was found in them.
The full description of each shape and of the checks is PARITY.md,
"Wallet shapes".

No wallet holds the watching-only imports together with the rest:
dcrwallet's `ImportPublicKey` refuses on a wallet that is not
watching-only and `NewAccount` on one that is (PARITY.md, "Wallet
shapes"), which was accepted with the combined wallet on 2026-11-28.

**ADR-0019 in the shapes (the Phase 3 audit's note N6).** ADR-0019's
Phase 3 part is held: FB4, FB9, FB10, FB11 (i) and FB12 (a)'s pending
states, by `filters_below_the_birthday_follow_adr_0019` and
`pending_birthdays_follow_fb11_and_fb12` (`tests/txstore.rs`). Its rule-6
export projection (FB6) and FB12 (a) item 2 are not implemented; ADR-0019
places them in the sync phases, brief section 6 Phases 5, 6 and 10
(status: its first entry, and the entry deciding FB13 with its note on
what is not implemented),
and Phase 5's exit compares a wallet born after genesis under FB6's
projection (brief, Phase 5 exit, notes of 2026-11-21 and 2026-11-22).
They matter only for comparisons with Go of a wallet born after genesis
with filters missing, which no Phase 3 script makes: every shape,
creation flow and generated script compares wallets whose filters are
all present.

**Not covered:** the `wallet`-level sweep (Phase 5's exit, its thin
wrappers optionally Phase 4); the wallet-level ticket statuses, which
come with it (brief, Phase 3 exit, note of 2026-11-28); the sweep
through JSON-RPC (Phase 7) and gRPC (Phase 12). Shapes reached by
restoring a seed are the clause's alternative to the scripts and not
needed for it; restoring the same seed on both sides against the same
scripted history is Phase 5's exit (brief, Phase 5 exit, ADR-0013 Open
point 6).

## 4. The portable upstream `udb` logic tests

> the portable upstream `udb` logic tests pass

**Held by** `crates/purse-udb/tests/upstream.rs` (the address manager and
the auxiliary records) and `tests/txstore.rs` (the transaction store),
with the transaction store's three scenario tests also replayed through
Go by the hand-written script `38-upstream-tx-tests` (`tests/oracle.rs`,
`tests/frozen.rs`) and `the_coinbase_port_asserts_gos_balances`
(`tests/guards.rs`, QK-0650). Every top-level function of every
`*_test.go` file of `wallet/udb` at the pin (12 files, 77 functions,
methods written `Type.Name`), by class: **ported** (a Rust test runs
it), **helper** (a test helper, ported where a ported test needs it),
**not portable** (ADR-0013: no database is read or upgraded), **not
expressible** (an input the Rust API's types cannot hold), **dead**
(`//go:build ignore`, never compiled at the pin), **wallet phase N**
(belongs to the wallet package's port). Go's
`TestPhase3ExitRecordMapsEveryUdbTestFunction`
(`tools/oracle/cmd/oprunner/exitrecord_test.go`) holds the table to
that: it lists the functions of the pin's test files and fails on one
no row names, on a row naming a function or file the pin does not
have, on a class outside this list, on a file under the ignore tag not
classed dead or another classed dead, and on a Rust function or
operation script of the table's last column that `crates/purse-udb/tests`
does not have.

| Go file | Function | Class | Rust |
|---|---|---|---|
| `addressmanager_test.go` | `TestManager` (`testManagerAPI`: `testLocking`, `testNewAccount`, `testLookupAccount`, `testForEachAccount`, `testRenameAccount`) | ported | `manager_api_matches_upstream_in_create_and_open_modes`, `locking_matches_upstream_in_create_and_open_modes` |
| | `TestManagerWatchingOnly` | ported | `watching_only_manager_api_matches_upstream` |
| | `TestManagerImports` (`testImportPrivateKey`, `testImportScript`) | ported (create mode; its watching-only mode returns before importing) | `imports_match_upstream` |
| | `TestImportVotingAccount` | ported | `import_voting_account_matches_upstream` |
| | `TestImportAccount` | ported, through `ImportVotingAccount` (its BIP0044 `importAccount` has no other caller) | `import_account_matches_upstream` |
| | `TestManagerEncryptDecrypt` (`testEncryptDecryptErrors`, `testEncryptDecrypt`) | ported, but its two checks of an invalid key type (`CryptoKeyType(0xff)`), which are not expressible: the Rust API has one method per key, `encrypt_public`, `encrypt_private`, `decrypt_public` and `decrypt_private` | `encrypt_decrypt_matches_upstream` |
| | `TestChangePassphrase` (`testChangePassphrase`) | ported, its watching-only branches also run | `change_passphrase_matches_upstream`, `invalid_new_secret_key_changes_nothing` |
| | `testNamePrefix`, `testManagedPubKeyAddress`, `testManagedScriptAddress`, `testAddress` | helper | `check_address` and the tests above |
| | `TestMain` | helper (temporary directory and empty database) | — |
| `cointype_test.go` | `TestCoinTypes` | ported | `coin_types_match_upstream` |
| | `TestCoinTypeUpgrade` | ported, plus a reopen | `coin_type_upgrade_matches_upstream` |
| | `deriveChildAddress`, `equalExtKeys` | helper | in `coin_type_upgrade_matches_upstream`: the closure deriving branch 0, child 0 of an account key, and the keys compared by their string encodings |
| `common_test.go` | `hexToBytes`, `createEmptyDB`, `cloneDB` | helper | the stores of `tests/upstream.rs` |
| `internal_test.go` | `TstRunWithReplacedNewSecretKey` | helper | `switchable_source`, a random source that fails on demand, in `change_passphrase_matches_upstream` and `invalid_new_secret_key_changes_nothing` |
| | `Manager.TstCheckPublicPassphrase` | helper | `public_passphrase_opens` (whether a manager opens with the passphrase) |
| | `failingCryptoKey.Encrypt`, `failingCryptoKey.Decrypt`, `TstRunWithFailingCryptoKeyPriv` | helper | `encrypt_decrypt_matches_upstream` (a failing random source in its place) |
| `stakevalidation_test.go` | `TestStakeInvalidationOfTip` | ported | `stake_invalidation_of_tip`; Go's run: `38-upstream-tx-tests` |
| | `insertMainChainHeaders` | helper (also called by `tx_test.go`'s tests) | `insert_main_chain_headers` (`tests/txstore.rs`), with `emptyFilters`' empty filter |
| `txmined_test.go` | `TestSetBirthState` | ported | `set_birth_state_round_trips` |
| | `randomBytes`, `randomHash` | helper | the seeded stream of `set_birth_state_round_trips` (`SplitMix64`, label `purse-udb-txstore-birth`) in place of `crypto/rand` |
| `tx_test.go` | `TestInsertsCreditsDebitsRollbacks` | ported | `inserts_credits_debits_rollbacks`; Go's run: `38-upstream-tx-tests` |
| | `TestCoinbases` | ported, with the spendable balances its loop never compares (QK-0650) | `coinbases`, `the_coinbase_port_asserts_gos_balances`; Go's run: `38-upstream-tx-tests` |
| | `newCoinBase`, `spendOutput` | helper | `spend_output`, and in `coinbases` the coinbase built on `outputs_tx` (`tests/txstore.rs`) |
| `txcommon_test.go` | `tempDB`, `makeBlockGenerator`, `blockGenerator.generate`, `makeHeaderData`, `makeHeaderDataSlice`, `emptyFilters`, `makeBlockMeta`, `decodeHash` | helper | `tx_store`, `BlockGenerator`, `header_bytes`, `make_block_meta` (`tests/txstore.rs`); `emptyFilters` within `insert_main_chain_headers` |
| `vsp_test.go` | `TestSetGetDeleteVSPTicket` | ported | `set_get_delete_vsp_ticket` |
| | `TestVSPSerializeVSPHost`, `TestVSPSerializeVSPPubKey`, `TestVSPSerializeVSPTicket` | ported, on the store's codecs of the same records | `vsp_record_codecs_round_trip_upstreams_values` |
| `upgrades_test.go` | `TestUpgrades`, `verifyV2Upgrade`, `verifyV3Upgrade`, `verifyV4Upgrade`, `verifyV5Upgrade`, `verifyV6Upgrade`, `verifyV8Upgrade`, `verifyV12Upgrade` | not portable (ADR-0013) | — |
| `txquery_test.go` | `TestStoreQueries`, `TestPreviousPkScripts` | dead (`//go:build ignore`) | — |
| | `newQueryState`, `queryState.deepCopy`, `deepCopyTxDetails`, `queryState.compare`, `equalTxDetails`, `equalTxs`, `timeNow`, `stripSerializedTx`, `makeBlockMeta` | dead (`//go:build ignore`) | — |
| `txexample_test.go` | `ExampleStore_Rollback`, `Example_basicUsage` | dead (`//go:build ignore`) | — |

Beyond the package: `wallet/addresses_test.go` `TestAddresses`' address
vectors are ported (`account0_addresses_match_upstream`,
`account0_addresses_match_upstream_from_the_account_xpub`,
`account0_address_records_match_upstream`,
`account0_addresses_match_upstream_after_a_conversion`); the address
issuance it also checks is the wallet package's (wallet phases 4 and 5).
`treasury.go` and `agendas.go` have no upstream test.

In the run of record: `tests/upstream.rs`, 17 tests passed;
`tests/txstore.rs`, 28 tests passed; `38-upstream-tx-tests` within
`hand_written_scripts_match_go`.

**Not covered:** nothing outside the classes above. The two
invalid-key-type checks of `testEncryptDecryptErrors` are of the class
not expressible, not a gap.

## Items carried into Phase 3

From PHASE2-EXIT.md ("Closed", item 3) and the records it names, with
their recorded dispositions.

| Item | Disposition | Where |
|---|---|---|
| The multisig records' differential against dcrwallet's udb (the Phase 3 audit's C1) | built 2026-11-24: `36-txstore-multisig`, the generated commitment and multisig scripts, their frozen set | PARITY.md, transaction store logic row |
| QK-0054 and the oracle run of `redeemmultisigouts` (R4; C2) | moved to Phase 7, when the RPC is ported; the store reproduces Go until then (decided, project owner, 2026-11-28) | ADR-0003, addendum of 2026-11-28, point 3; crate `txstore`, choice 12; QUIRKS.md QK-0054 |
| The transaction tables' consistency check and `verify_backup` running it (BK4; C3) | built 2026-11-26; BK7 decided as built, the `WriteTx` checks kept, the spent credit's spender block a recorded divergence (decided, project owner, 2026-11-28). Tests: `each_broken_invariant_of_the_transaction_tables_is_refused`, `verify_backup_runs_the_transaction_tables_check`, `the_schema_fixture_passes_the_full_verify`, `every_state_of_go_s_reproduced_defects_passes_the_check` (`tests/txstore.rs`) | ADR-0018, addendum of 2026-11-26 and its dated notes |
| Input selection's draws (C4) | compared exactly with Go's: `37-txstore-selection` and the selection campaigns; `RandomUTXO` and `SelectInputs` draw Go's bytes from the same stream | PARITY.md, transaction store logic row |
| The dedicated-machine run, M2 (C5) | made 2026-11-26 | ADR-0014, addendum "The store's run of record"; bench ledger, entry of 2026-11-26 |
| The measurement through the transaction store's own code, M3 (C6) | made 2026-11-29 (when and where decided, project owner, 2026-11-29) | ADR-0014, addendum "M3's run of record"; bench ledger, entry of 2026-11-29; "Measurement" below |

Carried past Phase 3 by PHASE2-EXIT.md, unchanged here: the large model
run and the cursor conformance seed sweep (the nightly job of ADR-0003's
owner decision item 9, which does not exist yet), and a fuzz soak of the
store's targets before the store's PARITY row moves to pinned.

## Decisions of 2026-11-28 and 2026-11-29

Each is recorded in the repository where cited. The Phase 3 audit's
question numbers (Q1 to Q13) are given for reference.

| Decision | Recorded in |
|---|---|
| The `wallet`-level query sweep placed at Phase 5's exit, its thin wrappers optionally at Phase 4; Phase 3 keeps a `udb`-level sweep over every shape (Q1) | brief, Phase 3 exit, note of 2026-11-28, and Phase 5 exit; PARITY.md, "Wallet shapes"; `tests/support/sweep.rs` |
| "For each" shape met by both the separate shapes and one combined wallet per network (Q2); tickets "in every state" both the store-level and tip-relative states (Q11); `store.extend_main_chain`'s `count` kept; the shapes' test data accepted; the combined wallet without the watching-only imports accepted | brief, note of 2026-11-28; PARITY.md, "Wallet shapes"; ADR-0002, addendum "A block count for `store.extend_main_chain`" |
| `rt.checkpoint` and address manager operations in groups required for this exit, both built (Q6) | brief, note of 2026-11-28 |
| Same-seed creation met by the masked observable profile, the draw fact recorded beside it (Q3); the addenda of 2026-11-27 on the setup's bytes drawn and on `count` kept | ADR-0002, status and open item 2's dated note; PARITY.md, "`purse-udb` creation" |
| ADR-0002 section 6, item 3 held by running the Phase 0 corpus and its six vectors through the Rust runner with a skip list (Q5); `15-rollback-bookkeeping`'s Go results frozen | ADR-0002, status, item 3's "As built" note, addendum "Groups in the Rust runner as one store transaction" |
| PARITY.md's address manager and transaction store logic rows "ported", "pinned" once this record cites a green CI run on the four platforms (Q12) | PARITY.md, status paragraph and those rows; brief, note of 2026-11-28 |
| QK-0054's run and disposition moved to Phase 7 (Q4; crate `txstore`, choice 12) | ADR-0003, addendum of 2026-11-28, point 3; QUIRKS.md QK-0054, QK-0097 |
| `addr_by_hash` keeps no public keys for 1.0 (Q8, ADR-0003 Open point 7) | ADR-0003, addendum of 2026-11-28, point 1 |
| The integrity check on the wallet's own open re-placed to Phase 4/5, off by default (Q9) | ADR-0003, addendum of 2026-11-28, point 2; `OpenOptions::check_integrity` (`crates/purse-store/src/store.rs`) |
| R2's two writers, `SetVSPHost` and `SetVSPPubKey`, left unported, a recorded divergence | ADR-0003, addendum of 2026-11-28, point 4; QUIRKS.md QK-0047 |
| M3's batches-by-value question deferred to M3's run of record | ADR-0003, addendum of 2026-11-28, point 5 |
| S13 (QK-0160): Rule 11, lock all, `Manager::lock` dropping every account key on every call (Q7); its pinning test kept in the repository before upstream's fix, an explicit exception | ADR-0017, S13 row and Open point 6; ADR-0012, addendum of 2026-11-19 "ADR-0017: the route of upstream reports"; QUIRKS.md QK-0160; PARITY.md, `purse-udb` |
| The count of `unspent` in a group after a write: the generators' exclusion and the pinning test kept, the runner not reproducing Go's committed-only count (Q13; crate `txstore`, choice 15) | crate `txstore`, choice 15; QUIRKS.md QK-0003; PARITY.md, transaction store, item (26) |
| BK7 as built; `purse-store`'s `WriteTx` checks kept as built; the spent credit's spender block a recorded divergence | ADR-0018, status and the dated notes in its addendum of 2026-11-26; PARITY.md |
| The auxiliary records' divergences (QK-0122's refusal before writing, QK-0123's text, QK-0125's and QK-0127's orders, QK-0127's error without the partial map) kept as recorded divergences | PARITY.md, "`purse-udb` auxiliary records"; QUIRKS.md QK-0122, QK-0123, QK-0125, QK-0127 |
| QK-0790 and QK-0791 recorded; any report is the project owner's to deliver | QUIRKS.md QK-0790, QK-0791 |
| The constant-time check's timed operation that works in place: nothing further, revisited only if the CI constant-time job fails | ADR-0012, addendum of 2026-11-26 |
| M3's run of record: when and where (that day, on the bench ledger's machine d1, with nothing else running on it) (2026-11-29; Q10) | ADR-0003, addendum of 2026-11-28, point 5, dated note; ADR-0014, addendum "M3's run of record" |
| `range_transactions` keeps lending its batches rather than handing them by value; the merge-walk change not made (2026-11-29) | ADR-0003, status and addendum of 2026-11-28, point 5, dated note |
| Phase 3 closed on this record's terms (2026-11-29) | this record, the note under the opening paragraph and "Verdict"; brief, Phase 3 status, note of 2026-11-29; PARITY.md, status paragraph; README; ADR-0003, status; the ADR index |
| The Verdict's items 1 to 5 placed (2026-11-29): QK-0751 reproduced, decided in Phase 5 with sync; the address manager's later draws in Go's order in Phase 4; `rt.reopen` after every write in the nightly job from Phase 5; a missing-cfilters state in Phase 5 with the simnet harness; M3's gaps named for Phase 13 | "Verdict", items 1 to 5, dated notes; crate `txstore`, choice 3; QUIRKS.md QK-0751; ADR-0002, "What remains open", items 2 to 4; ADR-0014, section 5, item 4; brief, Phase 13 |
| Phase 4's questions OQ2 to OQ10 and OQ12 decided as [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md) recommends (2026-11-29) | PHASE4-QUESTIONS.md, Summary and each question's Status line; brief, Phase 4; the records each question names |
| The `--watchlast` wraparound decided as a Rule 7 case, fixed when `watchHDAddrs` is built (no recommendation had been made) (2026-11-29) | PHASE4-QUESTIONS.md, "Items found beyond the twelve"; brief, Phase 4; QUIRKS.md QK-0138, QK-0248; spec 06 §13 item 3 |

## Runs

**The run of record.** On 2026-11-29, on an x86_64 Linux desktop, at
`98ee361` plus this record and its Go test (the Rust code of
`4f0a392`), with `PURSE_TEST_SEED` and `PURSE_TEST_CPU_QUOTA` unset and
the oracle required:

```text
PURSE_REQUIRE_ORACLE=1 cargo test --workspace --locked --no-fail-fast
```

Result: **passed**, 113 test result lines, 839 tests passed, 0 failed,
58 ignored (the ignored ones are measurements and timing checks, the
regenerators of frozen files and fixtures, and long runs made by hand
in a release build).

The per-file test counts in the sections above are this run's. The
per-test counts (scripts, operations, groups, sweep reads) are what the
tests print, which this run does not show; they were read from a run
made right after it on the same tree, which passed: `cargo test -p
purse-udb --locked --test oracle --test groups --test upstream --test
txstore -- --nocapture` with the oracle required (116 tests passed, 0
failed). Go's `TestVocabularyCoversEveryEntryPoint` and
`TestPhase3ExitRecordMapsEveryUdbTestFunction` were run the same day
with `go test -count=1 -v` in `tools/oracle` for their counts, after
`go vet ./...` and `go test -count=1 ./...` of `tools/oracle` and
`tools/pinmove` passed.

**CI.** GitHub Actions run 46227901832 at `4f0a392`, 2026-11-29: all 15
jobs green, among them the normal suite with the oracle required
(`PURSE_REQUIRE_ORACLE=1`, `cargo test --workspace --locked
--no-fail-fast`) on ubuntu-latest, macos-latest, windows-latest and
ubuntu-24.04-arm, the same suite with overflow checks off, rustfmt and
clippy, cargo-deny, cargo doc, `go vet` and `go test` of both Go modules,
the fuzz smoke, the benchmark ratios against Go, the FLINT differential,
the constant-time disassembly check and the mixsolver speed gate.
GitHub Actions run 46237363530 at `98ee361`, the same day, was green
on the same 15 jobs too. Neither run has the Go test this change adds.
CI runs the default sizes only; the campaigns PARITY.md records ran on
an x86_64 Linux desktop.

## Measurement

ADR-0014's row for Phases 2 and 3 on the dedicated machine:

- **M2** (2026-11-26; ADR-0014, addendum "The store's run of record";
  bench ledger, entry of that date): met on every clause, a balance
  33,966 times faster and a range query 1.82 times at their lowest, no
  figure slower than Go (the worst 0.617, the tip-block commit); input
  selection and `RandomUTXO` timed through the transaction store's code.
- **M3** (2026-11-29; ADR-0014, addendum "M3's run of record"; bench
  ledger, entry of that date): the same test through `purse-udb`'s
  `TxStore` for the writes and the queries, at `4f0a392`, over 40,000
  blocks and 107,559 wallet transactions with stake, unmined and
  reorganisation operations: met on every clause on the pooled medians,
  a balance 17,733 times faster and a range query 1.58 times at their
  lowest, none of the 27 figures slower than Go (the worst
  `IterateTickets`, 0.819).

**Not covered** (ADR-0014, addendum "M3's run of record"): coinbase
transactions, the sequences the generator avoids, `PruneUnmined`
removing anything, mainnet's rates of disapprovals and reorganisations;
and the whole of what that addendum lists as not measured: the share of
the batch copy in the range figures, cold reads, the 1m size, store
open, backup and crash recovery, memory, bytes written on the Rust
side, more than 4 threads, and other machines and processors, other
architectures, operating systems and file systems. Coinbase paths, cold
reads, the 1m size, memory, and store open, backup and recovery times
stay not covered on the terms Phase 2 was closed on (PHASE2-EXIT.md,
"Closed", item 3, and its section 5). The batch copy's share is not a
gap: the batch question it bears on was decided on 2026-11-29 with the
share not separated, the batches staying lent (ADR-0003, addendum of
2026-11-28, point 5, dated note). The rest is open (Verdict, item 5):
the sequences the generator avoids, `PruneUnmined` removing anything,
mainnet's rates, bytes written on the Rust side, more than 4 threads,
and the other machines, processors, architectures, operating systems
and file systems. No timed run was made for this record. *(2026-11-29:
those gaps are named in the brief's Phase 13 performance item and in
ADR-0014's amendment that Phase 13 re-measures every exit's criterion:
decided, project owner, 2026-11-29; "Verdict", item 5.)*

## What else the Phase 3 section lists

| Item | Status |
|---|---|
| Address manager behaviour over the new store: account types, counters, lock and unlock, imported keys, scripts and xpubs, watching-only | ported, every entry point (the table in `crates/purse-udb/src/lib.rs`); PARITY.md's row now pinned; `tests/properties.rs`, `tests/upstream.rs`, the differential |
| Key encryption at dcrwallet's blob level (scrypt and secretbox, Argon2id and XChaCha20-Poly1305), tested against Go | `purse-snacl` (PHASE1-EXIT.md, its upstream and oracle tests); the address manager's sealed values compared through `[privcheck]` in every differential |
| Transaction store behaviour: mined and unmined logic, rollback, stake invalidation, balances, queries, the input source | ported, every entry point; PARITY.md's row now pinned; RPC-visible consequences reproduced, byte-level row quirks not (spec 04) |
| Wallet creation directly in the new format, from a new seed and from an existing one | `purse_udb::initialize` and `initialize_watch_only`, and the birth rows of both flows (clause 2); the wallet-level flows are Phases 4, 5 and 8 |
| The store's logic and the logical export cover all that specs 02, 03 and 05 say dcrwallet persists | the export's sections, the auxiliary ones included (`[agendas]`, `[treasury]`, `[vsp]`), compared in every differential; `auxiliary_records_are_exported`, `commitments_and_multisig_records_are_exported` (`tests/export.rs`) |
| `purse-import` not built (ADR-0013) | not built: no such crate |

## Verdict

Each of the four clauses of the exit is held by the tests named above,
at the counts given, in the run of record and in CI run 46227901832 on
the four platforms. On that citation PARITY.md's rows for the address
manager and the transaction store logic move from ported to pinned, as
decided on 2026-11-28. That the phase is closed is the project owner's
call, as it was for Phases 1 and 2. Before that call, these are open
and none of them is decided; items 1 to 5 are placed in no phase by any
record, and item 6 is placed before Phase 4 starts:

1. Crate `txstore`, choice 3 (`GetMainChainCFilters` from a detached
   start block, QK-0751): the store answers as Go's does; not decided.
   *Placed (decided, project owner, 2026-11-29): the store keeps
   reproducing Go; the missing check is decided in Phase 5 with sync,
   address discovery being the only caller path.*
2. ADR-0002 open item 2's remaining part: the draw order of the address
   manager's draws after setup. Its part on same-seed creation is
   decided (section 2). *Placed (decided, project owner, 2026-11-29):
   Phase 4; the Rust side matches Go's draw order exactly, checked by the
   differential now that the wallet copy draws from the seeded stream.*
3. ADR-0002 "What remains open", item 3: whether `rt.reopen` is also
   run after every write in a generated mode (section 1). *Placed
   (decided, project owner, 2026-11-29): yes, in the nightly job, from
   Phase 5, not in every CI run.*
4. ADR-0002 "What remains open", item 4: a missing-cfilters state set
   beside Go's, which waits for the simnet harness (section 1, N5).
   *Placed (decided, project owner, 2026-11-29): Phase 5, with the simnet
   harness it waits for.*
5. The measurement's gaps M3's run of record names beyond Phase 2's
   list and the batch question: the sequences the generator avoids,
   `PruneUnmined` removing anything, mainnet's rates of disapprovals and
   reorganisations, bytes written on the Rust side, more than 4
   threads, and other machines and processors, other architectures,
   operating systems and file systems (ADR-0014, addendum "M3's run of
   record", which settles M3 without them; ADR-0003's addendum of
   2026-11-20, "What this does not show", note of 2026-11-29, says only
   that bytes written and the other platforms are still not shown).
   Neither Phase 13's performance item (brief, section 6) nor ADR-0014's
   amendment that Phase 13 re-measures every exit's criterion (section
   5, item 4) names them. *Placed (decided, project owner, 2026-11-29):
   both now name them, each in a dated note of that date.*
6. Phase 4's: spec 10's open questions 1 and 3 to 12, which Phase 4
   triages before it starts (brief, section 6). Its question 2 is
   decided (ADR-0008 Open point 2, 2026-11-19; QUIRKS.md, QK-0255) and
   its question 13 is settled (spec 10, section 12). *(2026-11-29: the
   triage is recorded, as dated notes of that date in spec 10 section
   12, and in spec 08 section 13 and spec 06 section 13 for Phase 4's
   other parts; the questions it puts to the project owner are laid out
   in [PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md). Of spec 10's
   questions, 2, 3, 8 and 13 read as settled; 5, 6, 7, 9 and 10 as
   answered, except two cases of question 5 (QK-0797, OQ5; QK-0793, OQ7)
   and, in question 6, rejecting `--gaplimit=0` at startup (deferred to
   Phase 8), which are pending owner; 4 and 12 as deferred to named
   phases; and 1 and 11 as pending owner (OQ4, OQ6). No ruling on any of
   the pending ones is recorded. PHASE4-QUESTIONS.md also records two
   decisions of 2026-11-28 that the table of decisions above does not
   list: OQ1 (the Go oracle's wallet session gets seeded randomness and
   a fixed clock by copying the wallet package) and OQ11 (Phase 4 may
   start while Phase 3 is open).)* *(2026-11-29, later: the ten
   questions pending owner are decided (project owner, 2026-11-29), each
   as PHASE4-QUESTIONS.md recommends, and the `--watchlast` wraparound
   found beyond them is decided as a Rule 7 case (no recommendation had
   been made for it); rejecting `--gaplimit=0` at startup is still
   pending owner (no ruling was asked for it), deferred to Phase 8. Each
   ruling is in PHASE4-QUESTIONS.md and in the records each question
   names.)*

Placed in later phases by the records cited: the `wallet`-level sweep
and the wallet-level ticket statuses (Phase 5's exit, thin wrappers
optionally Phase 4; brief, Phase 3 exit, note of 2026-11-28); restoring
the same seed on both sides against a scripted history, the clause's
alternative to the scripts (Phase 5's exit; ADR-0013 Open point 6); the
wallet-level creation flows (Phases 4, 5 and 8; section 2); ADR-0019's
FB6 projection and FB12 (a) item 2 (the sync phases, brief section 6
Phases 5, 6 and 10; ADR-0019, status); QK-0054's run and disposition
(Phase 7); the integrity check on the wallet's own open (Phase 4/5); the
sweep through JSON-RPC (Phase 7) and gRPC (Phase 12); the nightly job's
model run and seed sweep, and the store's fuzz soak (PHASE2-EXIT.md).
Carried as not covered on the terms Phase 2 was closed on (PHASE2-EXIT.md,
"Closed", item 3, its last paragraph and that paragraph's note of
2026-11-29): the measurement's coinbase paths, cold reads, the 1m size,
memory, and store open, backup and recovery times. Not a gap: the two
invalid-key-type checks of `testEncryptDecryptErrors`, of the class not
expressible (section 4).

**Closed (project owner, 2026-11-29).** Phase 3 is closed on these
terms: each of the four exit clauses is held by the tests named above,
at the counts given, in the run of record and in CI run 46227901832;
items 1 to 5 above are placed as their dated notes say (crate `txstore`,
choice 3, reproduced and decided in Phase 5 with sync; the address
manager's later draws in Go's order in Phase 4; `rt.reopen` after every
write in the nightly job from Phase 5; a missing-cfilters state in Phase
5 with the simnet harness; M3's gaps named in the brief's Phase 13
performance item and ADR-0014's section 5, item 4); item 6's questions
pending owner are decided, apart from rejecting `--gaplimit=0` at
startup, still pending owner and deferred to Phase 8
([PHASE4-QUESTIONS.md](PHASE4-QUESTIONS.md)); and what this record lists
as left or placed in later phases stays so, carried to the phases named.
