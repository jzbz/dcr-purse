# ADR-0002 — The operation-script format, `purse-opscript 1`

- **Status:** **Accepted** as proposed (project owner, 2026-11-19), with the four
  questions put to the owner answered as recommended; see "Decision by the
  project owner" at the end.
- **Decided, 2026-11-28 (project owner):** section 6, item 3 holds by
  running the Phase 0 corpus and its six vectors through the Rust runner
  with a skip list (its "As built" note); `15-rollback-bookkeeping`'s Go
  results are frozen (addendum "Groups in the Rust runner as one store
  transaction"); open item 2's part on same-seed creation is met by the
  masked observable profile (its dated note); the addenda of 2026-11-27
  on the setup's bytes drawn and on `store.extend_main_chain`'s `count`
  are kept.
- **Decided, 2026-11-29 (project owner):** open items 2, 3 and 4 are
  placed: the address manager's draws after setup follow Go's draw order
  exactly from Phase 4; `rt.reopen` after every write runs in a
  generated mode in the nightly job from Phase 5; a missing-cfilters
  state is set beside Go's in Phase 5 with the simnet harness (each
  item's dated note; PHASE3-EXIT.md, "Verdict", items 2 to 4).
- **Date:** 2026-11-19; revised the same day to agree with the owner's
  decisions of 2026-11-18 and 2026-11-19 recorded in [README.md](README.md) (ADR-0003's
  engine, ADR-0008, ADR-0011, ADR-0012, ADR-0013) and to correct the
  defects an adversarial review of the runner confirmed.

## Context

Layer 2 of the testing plan (brief §7) runs one scripted sequence of
wallet-database operations through dcrwallet and through dcr-purse and
compares every return value and the resulting wallet state. Phase 0 asks for
the Go half, the operation-script runner (brief §6 Phase 0); Phase 3's exit
criterion is "the operation-script differential passes on return values and
logical export for a corpus covering every `Manager` and `Store` method"
(brief §6 Phase 3). The two databases share no byte format (dcr-purse keeps
its own store, ADR-0003, engine redb 5, accepted 2026-11-18), so state is
compared through the logical export of ADR-0001; results need a canonical
encoding of their own.

Since ADR-0013 (accepted 2026-11-18) there is no import of a dcrwallet
database: a user migrates by restoring the seed, and brief §3 W2 is now the
restore contract (same seed, same chain, same discovery options: the same
accounts, "the same last-used and last-returned child index per branch, so
that the next address issued is the one dcrwallet would issue", the same
balances and history). A Go wallet and a Rust wallet are therefore compared
only when both reached their state by the same operations or by restoring
the same seed against the same chain (brief §7 Layer 2). Operation scripts
are the first of those two paths, and ADR-0013 Open point 6 (Proposed;
*decided as proposed, project owner, 2026-11-22*) gives them more to
carry: the wallet shapes the import corpus was to cover
are to be built on both sides by the same scripts (brief §6 Phase 3 exit),
and the golden-capture harness is to prepare its states with this runner
(brief §6 Phase 7). Because restore is the only migration path, address
issuance and its gap-limit state must be comparable too; udb has no
gap-limit logic (it lives in `wallet/addresses.go:505-649`), so the
vocabulary reaches into the wallet package for it (section 2).

Four facts shape the format:

1. **Nondeterminism.** udb draws salts, nonces, passphrase-hasher keys and
   coin-selection choices from `github.com/decred/dcrd/crypto/rand`, reads
   `time.Now()` for address add times and both creation dates, and takes the
   Argon2id thread count from `runtime.NumCPU()` (spec 23 §5.6.1). Without
   seams, two runs of one script differ.
2. **Transaction boundaries are behaviour.** What commits together in Go
   commits together in dcr-purse (brief §4.6); a script must be able to say
   that several calls share one database transaction, as a Go caller's
   `walletdb.Update` does, including callers that check a udb error and go
   on in the same transaction (`wallet/chainntfns.go:46, 450-455, 486-494,
   505-509`; `wallet/createtx.go:640`).
3. **Go map order and Go panics.** Several udb calls return maps, and a few
   panic on inputs a caller can supply; ADR-0012 (accepted) decides what
   dcr-purse does about a panic.
4. **Error texts are compared byte for byte** (ADR-0011, accepted), and
   dcrwallet's daemon renders nested errors with the separator `":: "`
   (`dcrwallet.go:36-39`), not the package default `":\n\t"`
   (`errors/errors.go:27`).

The Go runner is `tools/oracle/cmd/oprunner`; its header comment holds the
coverage table (every exported entry point of `wallet/udb` and the operation
that runs it, or why none does) and the catalogue of every nondeterminism
source with how it is injected.

## Options considered

**Script language.** (a) JSON with one object per operation, named by
operation and keyed by argument name; (b) a line-oriented text language like
the export; (c) Rust test code driving both sides. (c) cannot drive Go; (b)
needs a second parser on each side for nested values (transactions,
outpoints, groups). JSON is already the oracle's protocol (linejson) and
serde_json is in the workspace. Chosen: (a).

**Seams on the Go side.** (a) A module replacement of `dcrd/crypto/rand`
and `-overlay` for `time.Now()` (spec 23 §5.4.4, §5.6.2-5.6.3); (b) verbatim
copies of `wallet/udb` and the packages it draws through, rewritten only at
the draws, with a test that holds each copy to the pinned module; (c) no
seams, masked comparisons only. purse-testutil builds every oracle with a
plain `go build` in one module, so (a) would change `go.mod` for every
oracle and needs build flags the harness does not pass. (c) leaves coin
selection untestable. Chosen: (b), the copy technique spec 23 §5.5 already
uses for snacl.

**Address issuance (the gap limit).** (a) Copy the wallet package under the
same seams; (b) link the unmodified wallet package for address issuance
only; (c) leave it out. (a) copies far more than issuance needs. Issuance
draws no randomness and reads no clock in the wallet package; its one
nondeterministic value is the add time its unmodified udb writes into each
new address row (`wallet/udb/addressdb.go:1360`). (b) handles that with a
`walletdb` interposer that rewrites that field to the injected clock as the
row is put, so results and exports stay exact. (c) would leave the restore
contract's "next address issued" untested. Chosen: (b). *(2026-11-29: (a)
replaces (b); addendum "The wallet session runs the wallet copy".)*

**Results.** (a) Go's own `encoding/json` of udb's types; (b) a projection
per operation into JSON objects with fixed member names, specified here
(section 4). (a) leaks Go field names, time zones and pointer identity into
the comparison. Chosen: (b). A projection specified only by the Go source
would leave the Rust runner to reverse-engineer it, so the shapes are part
of this record.

**Error text.** (a) The errors package's default separator; (b) the
daemon's; (c) the error split into segments. ADR-0011 wants the whole text
byte-exact as the daemon prints it, and the sibling oracle `cmd/seed`
already renders with the daemon's separator (`tools/oracle/cmd/seed/main.go:42`).
Chosen: (b).

**udb errors met while resolving a reference.** (a) Script faults; (b)
operation results. A well-formed reference to an account or block the
wallet does not hold is a question about the wallet's state, which is what
results record. Chosen: (b).

**Groups whose Go caller tolerates an error.** (a) Every error ends the
group; (b) a per-member list of tolerated kinds. Under (a) the final state
of every known case is still reachable (each tolerated udb error is a
side-effect-free early return: `txunmined.go:25-28`,
`addressmanager.go:1361-1363`, `txmined.go:216-223`, and `Manager.Address`
only reads), but not the transaction composition, with the tolerated call's
result recorded inside the transaction that commits. Chosen: (b).
*(2026-11-26: two tolerable udb errors at the pin are not side-effect
free; section 2, "Transactions", records them.)*

## Decision (accepted, 2026-11-19)

### 1. Script

A script is one JSON object:

```json
{
  "format": "purse-opscript 1",
  "name": "free text",
  "setup": {
    "network": "simnet",
    "seed": "<hex>",
    "pubpass": "public",
    "privpass": "private",
    "rand": "<64 hex digits>",
    "clock": 1794990000,
    "ncpu": 1,
    "chain_time": 1794000000
  },
  "export": {"chain": "full", "privcheck": true},
  "ops": [ {"op": "mgr.unlock", "pass": "private"}, ... ]
}
```

- `setup.network`: `mainnet`, `testnet3`, `simnet` or `regnet`. Exactly one
  of `seed` (hex; `Initialize`) and `xpub` (a key spec, section 2,
  neutered; `InitializeWatchOnly`). `xpub` may also be `{"raw": "<string>"}`,
  the string passed to `InitializeWatchOnly` unparsed, so that a malformed
  string, another network's key or a private key reaches udb (added
  2026-11-22 for the watching-only slice of `purse-udb`). `privpass` is
  ignored for a watching-only wallet, and its exports carry no
  `[privcheck]`.
- `setup.rand`: the 32-byte key of the injected randomness stream: ChaCha20
  under that key with a zero 12-byte nonce, no re-keying, XORed into the
  caller's buffer, consumed by dcrd's derived-value functions unchanged
  (spec 23 §5.6.2). Every draw of every operation comes from this one
  stream, in operation order.
- `setup.clock`: the Unix second every clock read returns until an
  `rt.clock_set` or `rt.clock_advance`. The clock does not move by itself.
- `setup.ncpu` (default 1): the processor count the Argon2id parameters
  record.
- `setup.chain_time` (default `clock`): the base of block timestamps, which
  are chain data, not clock readings: block *h* is stamped
  `chain_time + 300·h` unless the operation gives `time`.
- `export`: `chain` is `full` (default) or `digest` (ADR-0001 §6.10);
  `privcheck` (default true) passes the private passphrase and every
  per-account passphrase the database holds, by the runner's bookkeeping
  (section 2, "Runner state"), to the exporter.

A setup error (a seed udb refuses, for example) fails the run: setup is the
script's parameters, not an operation.

### 2. Operations

Every element of `ops` is an object whose `op` names the operation; every
other member is an argument, and every argument must be one the operation
reads (a misspelt argument is a script fault). Names are the Go entry point
in snake case under a prefix: `mgr.` (a `Manager` method), `store.` (a
`Store` method), `udb.` (a package function), `wallet.` (the wallet
session), `tx.` (transaction fixtures), `rt.` (the runner itself). The full
list is the runner's `vocabulary` command; the table below gives the
arguments (`?` optional). Results are in section 4.

| Operations | Arguments |
| --- | --- |
| `mgr.watching_only`, `is_locked`, `lock`, `chain_params`, `coin_type`, `coin_type_priv_key`, `upgrade_to_slip0044_coin_type`, `convert_to_watching_only`, `for_each_account`, `last_account`, `last_imported_account`, `for_each_active_address` | — |
| `mgr.unlock`, `unlocked_with_passphrase` | pass |
| `mgr.unlock_account`, `set_account_passphrase` | account, pass |
| `mgr.lock_account`, `account_has_passphrase`, `account_properties`, `account_extended_pub_key`, `account_extended_priv_key`, `account_name`, `for_each_account_address`, `for_each_active_account_address` | account |
| `mgr.account_branch_extended_pub_key` | account, branch |
| `mgr.change_passphrase` | old, new, private |
| `mgr.encrypt`, `decrypt` | key (`private` or `public`), data |
| `mgr.address`, `addr_account`, `mark_used`, `private_key`, `have_private_key`, `redeem_script` | addr |
| `mgr.exists_hash160` | hash160 |
| `mgr.import_private_key` | key (32 bytes; the runner makes the WIF), label? |
| `mgr.import_public_key` | pubkey, label? |
| `mgr.import_script` | script, label? |
| `mgr.import_xpub_account` | name, xpub |
| `mgr.import_voting_account` | name, pass, xpriv |
| `mgr.new_account`, `lookup_account`, `udb.validate_account_name` | name |
| `mgr.rename_account` | account, name |
| `mgr.mark_used_child_index`, `mark_returned_child_index` | account, branch, child |
| `mgr.record_derived_address` | account, branch, child, pubkey? (default: the derived child's) |
| `mgr.sync_account_to_addr_index` | account, index, branch |
| `udb.coin_types`, `udb.needs_migration` | — |
| `udb.hd_keys_from_seed` | seed |
| `udb.is_imported_voting` | type |
| `tx.build` | label, version?, locktime?, expiry?, inputs?, outputs?, received? |
| `tx.raw` | label, tx, received? |
| `store.extend_main_chain` | label?, parent?, height?, votebits? (default 1), stakeversion?, time?, filter?; or again (alone); or count (alone; addendum 2026-11-27) |
| `store.main_chain_tip`, `processed_txs_block_marker`, `is_missing_main_chain_cfilters`, `missing_cfilters_height`, `unspent_output_count`, `unspent_outputs`, `for_each_unspent_outpoint`, `iterate_tickets`, `unmined_txs`, `unmined_tx_hashes`, `udb.birth_state` | — |
| `store.update_processed_txs_block_marker`, `cfilter_v2`, `get_serialized_block_header`, `get_block_header_time`, `get_block_header`, `block_in_main_chain`, `get_block_meta_for_hash`, `udb.extract_block_header` | block |
| `store.get_main_chain_cfilters`, `get_main_chain_block_hashes` | start, inclusive, count (the length of the storage the Go caller passes) |
| `store.get_main_chain_block_hash_for_height`, `rollback` | height |
| `store.insert_missing_cfilters` | blocks |
| `store.import_cfilters_v2` | start_height, filters |
| `udb.set_birth_state` | block?, height?, time?, from_height?, from_time? |
| `store.insert_mined_tx` | tx, block |
| `store.insert_mem_pool_tx`, `remove_unconfirmed`, `tx_details`, `ticket_details`, `tx`, `exists_tx`, `exists_tx_mined_or_unmined`, `tx_block_height` | tx |
| `store.add_credit` | tx, block?, index, change?, account |
| `store.add_ticket_commitment` | tx, index, account |
| `store.redeem_ticket_commitments`, `unique_tx_details`, `previous_pk_scripts` | tx, block? |
| `store.add_multisig_out` | tx, block?, index |
| `store.spend_multisig_out` | outpoint, spender, index |
| `store.set_published` | tx, published |
| `store.prune_unmined` | sdiff |
| `store.random_utxo` | minconf, syncheight, rand? |
| `store.select_inputs` | account, minconf, syncheight, targets, ignore?, rand? |
| `store.unspent_output` | outpoint, include_mempool |
| `store.is_unspent_outpoint`, `exists_utxo`, `get_multisig_output`, `spender` | outpoint |
| `store.unspent_tickets` | syncheight, include_immature |
| `store.own_ticket` | ticket |
| `store.unspent_multisig_credits_for_address` | addr |
| `store.account_balance` | minconf, account |
| `store.account_balances` | minconf |
| `store.range_transactions`, `range_blocks` | begin, end, stop_after? (batches or blocks after which the callback returns true) |
| `udb.set_vsp_ticket` | ticket, fee_hash, fee_tx_status, host, pubkey, vsp_host_id? |
| `udb.get_vsp_ticket`, `delete_vsp_ticket` | ticket |
| `udb.get_vsp_tickets_by_fee_status` | status |
| `udb.set_vsp_host` | id, host |
| `udb.get_vsp_host` | id |
| `udb.set_vsp_pub_key` | host, id, pubkey |
| `udb.get_vsp_pub_key` | host |
| `udb.set_tspend_policy` / `tspend_policy` | tspend, policy / tspend |
| `udb.set_vsp_tspend_policy` / `vsp_tspend_policy` | ticket, tspend, policy / ticket, tspend |
| `udb.set_treasury_key_policy` / `treasury_key_policy` | pikey, policy / pikey |
| `udb.set_vsp_treasury_key_policy` / `vsp_treasury_key_policy` | ticket, pikey, policy / ticket, pikey |
| `udb.tspend_policies`, `vsp_tspend_policies`, `treasury_key_policies`, `vsp_treasury_key_policies` | — |
| `udb.set_default_agenda_preference` / `default_agenda_preference` | version, agenda, choice / version, agenda |
| `udb.set_ticket_agenda_preference` / `ticket_agenda_preference` | ticket, version, agenda, choice / ticket, version, agenda |
| `wallet.open` | gap_limit? (default 20, `wallet.DefaultGapLimit`, `wallet/addresses.go:385`), relay_fee?, allow_high_fees?, account_gap_limit?, watch_last?, backend? (addendum of 2026-11-29) (top level only) |
| `wallet.new_external_address`, `wallet.new_internal_address` | account, policy? (`error`, `ignore` or `wrap`; absent passes no option, Go's zero policy, which is `error`) |
| `wallet.branch_next_indexes` | account |
| `wallet.relay_fee`, `allows_high_fees`, `gap_limit`, `initial_height`, `watching_only`, `network_backend`, `lock`, `locked`, `reset_locked_outpoints` | — (addendum of 2026-11-29) |
| `wallet.set_relay_fee` | fee |
| `wallet.unlock` | pass |
| `wallet.unlock_account` / `lock_account` | account, pass / account |
| `wallet.lock_outpoint`, `unlock_outpoint`, `locked_outpoint` | outpoint |
| `wallet.locked_outpoints` | account? (an account name; default `""`) |
| `wallet.select_inputs` | target, account, minconf, rand? (addendum "The wallet's input selection") |
| `wallet.reserve_outputs_for_amount` | account, amount, minconf, rand? (same addendum) |
| `wallet.add_transaction` | tx (a transaction label; addendum "The wallet's unmined record path") |
| `wallet.close` | — (top level only) |
| `rt.clock_set` / `rt.clock_advance` | unix / seconds |
| `rt.checkpoint` | name (not `final`; top level only) |
| `rt.reopen` | — (top level only) |
| `update`, `view` | ops (each member may carry `tolerate`) |

**Transactions.** An operation that takes a bucket or a transaction runs in
its own `walletdb.View` (queries) or `walletdb.Update` (changes), as a Go
caller making that one call would. `update` and `view` run their `ops` in one
transaction, as a Go caller making several calls in one `walletdb.Update` or
`View` does (`wallet.processTransactionRecord` inserts a transaction and adds
its credits in one, `wallet/chainntfns.go:438-676`). A member's error ends
the group and rolls it back, unless the member's `tolerate` lists the
error's kind: a list of dcrwallet kind names other than `Other`, matched as
a Go caller's `errors.Is(err, errors.<Kind>)` matches (`errors/errors.go:330-343`;
`Other` never matches there). A tolerated error is recorded in the member's
record with `"tolerated": true` and the group goes on in the same
transaction; the group commits, and its record is `ok`, when no untolerated
error occurs. A recovered panic is never tolerated. `tolerate` on a
top-level operation, an empty list, `Other`, `Panic` or an unknown name is a
script fault, and so is a changing operation inside `view` or a session
operation inside either group. Every tolerated udb error known at the pin
is a side-effect-free early return (Options), so `tolerate` changes what is
recorded and how calls are grouped, not which database states are
reachable. *(2026-11-26: two exceptions are known, both in the auxiliary
records of the table above. `SetVSPTicket` refuses an empty or over-long
host with `Invalid` after it has written the host row and raised the host
counter (`wallet/udb/vsp.go:47-88`, QK-0122), so a group tolerating that
refusal keeps a host row no public-key row names, a state dcr-purse's store
cannot hold (ADR-0003 R2); the Rust runner refuses `tolerate` listing
`Invalid` on `udb.set_vsp_ticket` as a script fault, while the Go runner
accepts and runs such a script, as
`a_tolerated_vsp_ticket_refusal_is_refused_by_the_rust_runner` shows.
`SetTicketAgendaPreference` creates the ticket's nested bucket before a put
that can fail with `IO`, so a group tolerating it keeps an empty bucket,
which holds no preference and which the logical export does not show;
neither runner refuses it. PARITY.md, "`purse-udb` auxiliary records".)*

`rt.checkpoint` snapshots the database (`walletdb.DB.Copy`) and writes its
export; `rt.reopen` closes the wallet and opens it again as dcrwallet does
at start-up, so every in-memory state (locks, unlocked keys) is rebuilt.

**The wallet session.** `wallet.open` runs `wallet.OpenDB` and `wallet.Open`
(`wallet/wallet.go:5340`) over the runner's database handle with the
script's gap limit, the runner's public passphrase and no network backend,
then closes the copied udb's `Manager`: the wallet package links the
unmodified udb, whose `Manager` caches state of its own, so the two must
never run interleaved. Until `wallet.close`, only `wallet.*` operations,
`rt.checkpoint` and the clock operations are allowed; every other
operation, and a script ending inside a session, is a script fault.
`wallet.close` opens the copied udb again on the same handle (its `Manager`
starts locked). The address buffers holding the gap state are memory only
(`wallet/addresses.go:446-460`) and live for one session. Opening the
wallet draws its `Manager`'s passphrase-hasher keys from the real
`crypto/rand`; they stay in memory and never reach a result. The session's
handle is an interposer that rewrites the add time of every address row put
into `waddrmgr`'s `addr` bucket (bytes 5 to 12 of the row,
`wallet/udb/addressdb.go:1136-1152`) to the injected clock, which is what
the copied udb's seam would have written. A failing `wallet.open` is an
operation result and leaves the copied udb open. *(2026-11-29: the session
runs the wallet copy, which links the copied udb: the hasher key comes
from the seeded stream and the add time from `seam.Now()`, and the
interposer is gone; addendum "The wallet session runs the wallet copy".)*

**Runner state.** The runner's bookkeeping that names or unlocks database
state is transactional with the database transaction that changed it: the
passphrases the database holds (handed to `rt.reopen` and the exporter),
block labels and imported-address labels are saved before every operation
and group and restored when it fails, so a change rolled back in the
database leaves no trace in the runner. The bookkeeping therefore follows
the database, never Go's in-memory state, which may differ after a rollback
(section 3, "In-memory state after a rollback"). Transaction labels
(fixtures, not database state), the extend counter of section 6 and the
injected clock are not rolled back.

**Values.** Hashes are 64 hex digits in display order, or a label;
amounts, heights and indexes are JSON integers; byte strings are lower-case
hex; passphrases and names are strings. Labels:

- **transactions** — `tx.build` builds a transaction and records it with
  `NewTxRecordFromMsgTx`, `tx.raw` records serialized bytes with
  `NewTxRecord`. The received time is `received` or the injected clock.
  Inputs are `{prev, value, sequence?, script?, tree?}` with `prev` an
  outpoint or `"coinbase"` / `"stakebase"` (the null outpoint). Outputs are
  `{value}` plus exactly one of `pay` (an address; `tag` may prefix a stake
  opcode: `sstx`, `ssgen`, `ssrtx`, `sstxchange`, `tgen`), `script` (hex),
  `commitment` (`{pay, amount, limits?}`, a ticket commitment output),
  `voteblock` (a block: hash and height), `votebits` (hex) or `opreturn`
  (hex).
- **blocks** — `store.extend_main_chain` builds the header (section 6) and a
  version 2 filter over the output scripts of the `filter` transactions; a
  block argument is a label, a hash or `"tip"`. A `block` given to a credit
  or query is turned into the `BlockMeta` a Go caller builds from the stored
  header; an object `{hash, height, time, votebits}` is that `BlockMeta`
  itself, as a Go caller builds it from a block notification, whether or
  not the store holds the header. `again` (alone) hands
  `ExtendMainChain` the stored header and filter of an existing block a
  second time, as a caller re-notified of a block does; it builds no header.
- **outpoints** — `{tx, index, tree?}`.
- **addresses** — an encoded address; `{"ref": label}` (the address of a
  labelled import); `{"acct", "branch", "index"}` (the P2PKH address of the
  derived key, through `AccountBranchExtendedPubKey` in the operation's
  transaction); `{"p2sh": script}`.
- **extended keys** — an encoded key, or `{"seed": hex, "path": ["44'",
  "1'", "0'"]}` (a master key on the script's network, then each child; `'`
  marks hardened).

**Script faults and results.** A script fault ends the run with an error and
no results; it is never an operation result. Script faults are: an unknown
operation or label (a label registered in a group that rolled back is
unknown), a missing, malformed or unknown argument, a JSON shape that is
not the argument's, and an operation where the script's structure forbids it
(the cases above). Everything the wallet's state decides is a result:
every error dcrwallet returns, including errors met while resolving a
well-formed reference (an account `AccountBranchExtendedPubKey` does not
know, an invalid derived child, a block whose header the store does not
hold), and every panic inside dcrwallet's code. A resolution error keeps
udb's kind (it wraps udb's error) and its text is
`<what>: <Go entry point>: <udb's text>`, where `<what>` is the operation
name and the argument (`mgr.address addr`, `store.add_credit block`,
`store.extend_main_chain parent`, `store.insert_missing_cfilters blocks`,
`store.extend_main_chain again`) or, for a `tx.build` output,
`tx.build <label> output <n>`, and the entry point is
`AccountBranchExtendedPubKey`, `Child(<index>)`, `GetBlockHeader`,
`GetSerializedBlockHeader`, `BlockHeader.Deserialize` or `CFilterV2`. Every
argument of an operation is checked before any reference is resolved, so a
resolution error never hides a malformed argument. A panic in the runner's
own code is a runner fault: like a script fault it fails the run, so that it
cannot pass for dcrwallet behaviour (section 3).

### 3. Results

The runner writes `results.jsonl`: the line `purse-opresults 1`, then one
JSON object per top-level operation:

```
{"i":0,"ok":null,"op":"mgr.unlock"}
{"drawn":48,"i":1,"ok":1,"op":"mgr.new_account"}
{"err":{"kind":"Exist","text":"item already exists: account named \"second\" already exists"},"i":2,"op":"mgr.new_account"}
{"i":3,"ok":null,"op":"update","ops":[{"err":{...},"i":0,"op":"store.insert_mem_pool_tx","tolerated":true},...]}
```

- Exactly one of `ok` (the return value, section 4; `null` for none) and
  `err`. `err.text` is the full `Error()` text rendered with the daemon's
  separator `":: "` (`dcrwallet.go:36-39`); the runner sets
  `errors.Separator` once, which covers its copies and the unmodified
  packages alike, since all import `decred.org/dcrwallet/v5/errors`.
  ADR-0011 makes the text byte-exact. `err.kind` is the name of the kind
  `errors.As` finds (`Other` when none) among dcrwallet's 21 kinds, or
  `Panic` for a Go panic inside dcrwallet's code.
- **Panics.** A panic is attributed by its stack: walking out from the
  panicking frame past runtime and dependency frames, the first frame in
  the copied packages or in a `decred.org/dcrwallet/v5/` package makes it
  dcrwallet's (`Panic`, with the panic value's text; a bounds-check panic's
  text is cut after "out of range", because the indices the Go runtime
  prints differ between amd64 and arm64), and the first frame
  in the runner's own code makes it a runner fault (the run fails).
  `walletdb.Update` and `View` roll back on a panic before the runner
  recovers it (`wallet/walletdb/interface.go:203-252`), so the run continues
  on the last committed state. ADR-0012 has dcr-purse return an error where
  Go panics; a comparison accepts any error against `Panic`.
- `tolerated: true`, on a group member only: its error matched its
  `tolerate` and the group went on.
- `drawn`, when nonzero: the bytes the operation read from the injected
  stream (a seeded Rust store that claims Go's draw order must match it).
- Groups carry the records of the operations that ran in `ops`.
- **Volatility markers.** A member name ending in `~c` holds a value that
  may depend on the injected clock, `~r` on the injected randomness, `~cr`
  on both (`received~c`, `sealed~r`, `selections~r`, `credit~r`,
  `sha256~cr`, `msha256~c`: the masked export digests mask `~` fields only,
  and an export's `@` fields, received and birthday times, follow the
  injected clock, ADR-0001 §8). Every other value depends on neither.
- **Map order.** Where Go returns a map, the result is a list sorted by key:
  hashes in display order, accounts numerically, keys bytewise.
  `store.unmined_txs` (dependency order, ties in map order) is sorted by
  hash, and `dependency_order` says whether Go's order placed every
  transaction after the unmined transactions it spends.
- **Pointer text.** `GetVSPHost` prints `&id` with `%v`
  (`wallet/udb/vsp.go:203`); the address becomes `<pointer>`.
- **In-memory state after a rollback.** Go's `Manager` changes its memory
  before the database transaction commits, and a rollback does not undo
  that: after a group that changed the private passphrase rolls back,
  `Unlock` refuses the old passphrase and accepts the new one until a
  reopen; after one that set an account passphrase, `AccountHasPassphrase`
  reports it; after `ConvertToWatchingOnly`, `WatchingOnly` reports true
  (corpus script `15-rollback-bookkeeping`). Results record this as Go
  behaviour; the exports and the runner's bookkeeping follow the database.
- Encoding: Go's `encoding/json` with HTML escaping off (object members
  sorted bytewise, no insignificant space). Byte identity is required
  between two Go runs; between Go and Rust the parsed JSON values are
  compared.

A run returns the results, `results_sha256` (of `results.jsonl`), the total
bytes drawn, and per export its summary (section 4, "ExportSummary").
Exports are written beside their snapshots as `<name>.pe`; `final` is always
written.

### 4. Result shapes

Each `ok` value has fixed, lower-case member names. Times are Unix seconds
(Go's zero time is −62135596800, as `time.Time{}.Unix()` gives); hashes are
64 hex digits in display order; byte strings are lower-case hex; amounts are
integers in atoms; addresses are encoded strings; extended keys are their
string forms; transaction types are `regular`, `ticket`, `vote`,
`revocation`, `tadd`, `tspend`, `treasurybase` (`type<n>` for any other).
`null` is written where the Go call returns nothing or a nil pointer.

Named shapes:

| Shape | Members |
| --- | --- |
| Address | `addr`, `account`, `addrhash` (hex), `imported`, `internal`, `multisig`, `kind` (`pubkey`, `script` or `other`); for `pubkey` also `pubkey` (hex), `index`; for `script` also `scriptversion`, `script` (hex) |
| AcctProps | `account`, `name`, `type`, `extused`, `intused`, `extret`, `intret`, `importedkeys`, `encrypted`, `unlocked` |
| Block | `hash`, `height` |
| BlockMeta | `hash`, `height`, `time`, `votebits` |
| Outpoint | `hash`, `index`, `tree` |
| TxRecord | `hash`, `tx` (the serialized transaction), `received~c`, `type`, `unpublished` |
| TxDetails | TxRecord plus `block` (BlockMeta), `height`, `credits` (list of `index`, `amount`, `spent`, `change`, `opcode`, `coinbase`, `expiry`), `debits` (list of `index`, `amount`); `null` for a nil `*TxDetails` |
| Credit | `outpoint` (Outpoint), `block` (BlockMeta), `amount`, `pkscript`, `received~c`, `coinbase`, `expiry`; `null` for a nil `*Credit` |
| Balances | `account`, `immaturecoinbaserewards`, `immaturestakegeneration`, `lockedbytickets`, `spendable`, `total`, `votingauthority`, `unconfirmed` |
| VSPTicket | `feehash`, `feetxstatus`, `vsphostid`, `host`, `pubkey` (hex) |
| ExportSummary | `file`, `sha256~cr`, `msha256~c`, `file_sha256~cr`, `lines`, `sections` (list of `name`, `records`, `sha256~cr`, `msha256~c`) |

Per operation (`—` is `null`):

| Operations | `ok` |
| --- | --- |
| `mgr.lock`, `unlock`, `unlocked_with_passphrase`, `unlock_account`, `lock_account`, `set_account_passphrase`, `change_passphrase`, `convert_to_watching_only`, `import_xpub_account`, `mark_used`, `mark_used_child_index`, `mark_returned_child_index`, `sync_account_to_addr_index`, `record_derived_address`, `rename_account`; `udb.validate_account_name` | — |
| `mgr.upgrade_to_slip0044_coin_type` | — ; `{passphrase_dropped}` (`true`) when account 0 had a passphrase of its own, which dcr-purse's upgrade drops and reports (QK-0767; added 2026-11-22): `oprunner` reads account 0's `kdf-params` from the bucket before Go's call, so both sides give it |
| `mgr.watching_only`, `is_locked`, `exists_hash160`, `have_private_key`; `udb.is_imported_voting` | boolean |
| `mgr.chain_params` | the parameters' `Name` |
| `mgr.coin_type`, `addr_account`, `lookup_account`, `new_account`, `last_account`, `last_imported_account`, `import_voting_account` (the account) | integer |
| `mgr.account_name` | string |
| `mgr.account_extended_pub_key`, `account_extended_priv_key`, `account_branch_extended_pub_key`, `coin_type_priv_key` | extended key string |
| `mgr.encrypt` | `{sealed~r}` (hex) |
| `mgr.decrypt`, `redeem_script` | hex |
| `mgr.account_has_passphrase` | `{has, unlocked}` |
| `mgr.account_properties` | AcctProps |
| `mgr.address`, `import_private_key`, `import_public_key`, `import_script` | Address |
| `mgr.for_each_account` | list of integers |
| `mgr.for_each_account_address`, `for_each_active_account_address` | list of Address, in Go's order |
| `mgr.for_each_active_address` | list of address strings, in Go's order |
| `mgr.private_key` | `{key, pubkey}` (hex; the compressed public key) |
| `udb.coin_types` | `{legacy, slip0044}` |
| `udb.hd_keys_from_seed` | `{cointype_legacy, cointype_slip0044, account0_legacy, account0_slip0044}` |
| `tx.build` | `{hash, type, tx}` |
| `tx.raw` | `{hash, type}` |
| `rt.clock_set`, `rt.clock_advance`, `rt.reopen`, `wallet.open`, `wallet.close`, `update`, `view` | — |
| `rt.checkpoint` | ExportSummary |
| `store.main_chain_tip`, `extend_main_chain` | Block |
| `store.processed_txs_block_marker`, `get_main_chain_block_hash_for_height` | hash |
| `store.update_processed_txs_block_marker`, `insert_missing_cfilters`, `import_cfilters_v2`, `insert_mined_tx`, `insert_mem_pool_tx`, `add_credit`, `add_ticket_commitment`, `redeem_ticket_commitments`, `add_multisig_out`, `spend_multisig_out`, `set_published`, `remove_unconfirmed`; `udb.set_birth_state` | — |
| `udb.birth_state` | `{hash, height, time, from_height, from_time}`, or `null` when none is stored |
| `store.is_missing_main_chain_cfilters`, `block_in_main_chain` (`{main, invalidated}`), `is_unspent_outpoint`, `exists_utxo`, `own_ticket`, `exists_tx`; `udb.needs_migration` | boolean (or the object named) |
| `store.missing_cfilters_height`, `unspent_output_count`, `get_block_header_time`, `tx_block_height` | integer |
| `store.get_main_chain_cfilters` | list of `{block, key, filter}` (hex) |
| `store.cfilter_v2` | `{key, filter}` (hex) |
| `udb.extract_block_header` | `{parent, height, time, raw_height}`; `parent` is hex of the header's bytes (internal byte order) |
| `store.get_serialized_block_header`, `get_block_header`, `tx` | hex of the serialized header or transaction |
| `store.get_block_meta_for_hash` | BlockMeta |
| `store.get_main_chain_block_hashes`, `prune_unmined`, `unspent_tickets` | list of hashes, in Go's order |
| `store.unmined_tx_hashes` | list of hashes, in Go's order |
| `store.rollback` | list of `{block, txs}` sorted by block hash; `txs` the hashes in Go's order |
| `store.random_utxo` | `{credit~r}` (Credit or `null`) |
| `store.unspent_outputs` | list of Credit, in Go's order |
| `store.unspent_output` | Credit |
| `store.for_each_unspent_outpoint` | list of Outpoint, in Go's order |
| `store.iterate_tickets` | list of TxRecord plus `block` (Block), `spender` (hash) |
| `store.get_multisig_output` | `{outpoint, tree, scripthash, m, n, tx, block, height, amount, spent, spentby?, spentbyindex?}`; `spentby` and `spentbyindex` only while `spent` is true, as `wallet/multisig.go` reads them (an unspent record's spender bytes, stale after an unspend, QK-0055, reach no reader; 2026-11-24) |
| `store.unspent_multisig_credits_for_address` | list of `{outpoint, scripthash, script, m, n, amount}` |
| `store.select_inputs` | `{selections~r}`: one `{target, amount, inputs}` per target, each input `{outpoint, value, script, redeemsize}` |
| `store.account_balance` | Balances |
| `store.account_balances` | list of Balances plus `key` (the map key), sorted by key |
| `store.tx_details`, `unique_tx_details` | TxDetails |
| `store.ticket_details` | `{ticket, spender}` (TxDetails each), or `null` when the transaction is not a ticket (Go returns nil details and no error, `wallet/udb/txquery.go:204-215`) |
| `store.exists_tx_mined_or_unmined` | `{mined, unmined}` |
| `store.range_transactions` | list of batches, each a list of TxDetails |
| `store.range_blocks` | list of Block |
| `store.previous_pk_scripts` | list of hex |
| `store.spender` | `{tx, index}` |
| `store.unmined_txs` | `{txs, dependency_order}`: `txs` a list of TxRecord sorted by hash |
| `udb.set_vsp_ticket` | `{vsphostid}` (the ID `SetVSPTicket` assigned) |
| `udb.delete_vsp_ticket`, `set_vsp_host`, `set_vsp_pub_key`, `set_tspend_policy`, `set_vsp_tspend_policy`, `set_treasury_key_policy`, `set_vsp_treasury_key_policy`, `set_default_agenda_preference`, `set_ticket_agenda_preference` | — |
| `udb.get_vsp_ticket` | VSPTicket |
| `udb.get_vsp_tickets_by_fee_status` | list of VSPTicket plus `ticket`, sorted by ticket |
| `udb.get_vsp_host` | hex of the host bytes |
| `udb.get_vsp_pub_key` | `{id, pubkey}` |
| `udb.tspend_policy`, `vsp_tspend_policy`, `treasury_key_policy`, `vsp_treasury_key_policy` | integer (the policy byte) |
| `udb.tspend_policies` | list of `{tspend, policy}` sorted by tspend |
| `udb.vsp_tspend_policies` | list of `{ticket, tspend, policy}` sorted by ticket, then tspend |
| `udb.treasury_key_policies` | list of `{pikey, policy}` sorted by key bytes |
| `udb.vsp_treasury_key_policies` | list of `{ticket, pikey, policy}` sorted by ticket, then key bytes |
| `udb.default_agenda_preference`, `ticket_agenda_preference` | string |
| `wallet.new_external_address`, `new_internal_address` | `{addr, accountname, path}`; `path` is `{account, branch, child}` as `BIP0044Address.Path` returns it (account 0 for an imported xpub account, `wallet/addresses.go:298-304`) |
| `wallet.branch_next_indexes` | `{external, internal}` |
| `wallet.relay_fee`, `gap_limit`, `initial_height` | integer (the relay fee in atoms per kB) |
| `wallet.allows_high_fees`, `watching_only`, `locked`, `locked_outpoint` | boolean |
| `wallet.unlock` | list of the info lines the wallet package logged during the call |
| `wallet.set_relay_fee`, `lock`, `unlock_account`, `lock_account`, `lock_outpoint`, `unlock_outpoint`, `reset_locked_outpoints` | — |
| `wallet.locked_outpoints` | list of `{amount, txid, vout, tree}` (amount in atoms), sorted by txid, then vout |
| `wallet.select_inputs` | `{selection~r}`: `{amount, inputs}`, each input `{outpoint, value, script, redeemsize}`, as one selection of `store.select_inputs` |
| `wallet.reserve_outputs_for_amount` | `{inputs~r}`: list of `{outpoint, value, version, pkscript}` in Go's order |
| `wallet.network_backend` | string: `"recording"` (the backend `wallet.open` installed); with no backend, the error of kind `NoPeers`; any other backend is a runner fault |

### 5. Determinism rules

- One script runs on one goroutine; every draw and clock read happens in
  operation order. The exporter's own udb (unmodified, used on snapshots)
  and the wallet session's unmodified udb never touch the injected stream;
  what they draw stays in memory. *(2026-11-29: the wallet session's udb is
  the copy now, and its draws are on the stream; the exporter's is still
  the unmodified one.)*
- Two runs of one script give byte-identical `results.jsonl` and exports.
- A change of only `setup.rand` changes only `~r`/`~cr` values, `drawn`,
  and the exports' `~` fields; a change of only `setup.clock` (with
  `chain_time` fixed) changes only `~c`/`~cr` values and the exports' `~`
  and `@` fields (equal under ADR-0001's masked-clock profile). Both are
  checked by `crates/purse-export-check/tests/opscripts.rs`.
- Seeds are always supplied (`hdkeychain.GenerateSeed` reads the operating
  system and is never reached).
- The copy test fails on any clock read, randomness import or processor
  count left anywhere in the copied packages, not only where a rewrite
  applies; the unmodified dependencies the copies call cannot be checked
  that way, and the header of `tools/oracle/cmd/oprunner/copies_test.go`
  records their hand audit at the pin (sources exist in `txauthor`,
  `secp256k1`, `hdkeychain`, `txscript`, `wire` and `slog`; none is reached).
  *(2026-11-29: the audit now covers the wallet copy's closure as well,
  and `TestDependencyAuditIsCurrent` checks it source by source; addendum
  "The wallet session runs the wallet copy".)*

### 6. The Rust runner

`purse-udb`'s runner will read the same scripts and write the same
`results.jsonl` and export. It implements the operations over its own store
(ADR-0003: redb 5; a `walletdb.Update` or a group is one redb write
transaction, a `View` one read transaction), with `purse-rand`'s seeded
constructor for `setup.rand`, its clock object for `setup.clock`, and
`setup.ncpu` as the thread count it writes. It drives the wallet's
blocking API from one OS thread (ADR-0008; one script, one thread, as the
determinism rules require); no async runtime is involved. Its speed is a
design input like everywhere else (ADR-0014, in preparation), within what
this format fixes: the transaction boundaries above are semantics, not
overhead, and are kept. What it reproduces exactly, besides each
operation's call:

- the result shapes of section 4 and the error texts of section 3 (with
  `":: "` between nested errors, ADR-0011), including the resolution-error
  texts of section 2;
- the script-fault and runner-state rules of section 2: references
  resolved after every argument is checked, labels and passphrases rolled
  back with the transaction that registered them, `tolerate` matched by
  kind;
- the wallet session's rules and results (its gap state lives in memory
  for one session, as dcrwallet's address buffers do);
- the fixtures that have no store counterpart (`tx.build`, `tx.raw`,
  `rt.*`, `store.extend_main_chain`'s header). The header is version 7; the
  parent and height given or the tip and its height plus one; votebits,
  stake version and time as given (defaults 1, 0,
  `chain_time + 300·height`); bits the network's proof-of-work limit; nonce
  *n*, the number of header-building extend calls so far in the run
  counting this one (every call without `again` that passes argument
  checking, failed and rolled-back calls included); merkle root and stake
  root the SHA-256 of the ASCII text `merkle/<height>/<n>` and
  `stake/<height>/<n>`; every other field zero. Its filter is a version 2
  filter (`blockcf2` B and M) keyed by the merkle root over the output
  scripts of the `filter` transactions in order.

The differential is then:

1. per operation, equal `ok` values, or errors of equal kind and text (any
   error against `Panic`, ADR-0012);
2. equal exports under the exact profile where the Rust store claims Go's
   draw order and clock reads, otherwise under the masked profile with
   `[privcheck]` all `yes` (ADR-0001 §8), and with results compared after
   masking `~r` (and `drawn`) or `~c` values;
3. the frozen vectors in `crates/purse-export-check/tests/data/opvectors`
   (scripts with Go's results and final exports: `02-addresses`,
   `08-unmined`, `12-policies`, `16-tolerated-errors`,
   `17-resolution-errors`, `18-wallet-addresses`) as the cases that run
   without Go; `02-addresses` holds a nested error text, pinning the
   separator.

*As built (2026-11-28; running the corpus and its vectors through the
Rust runner with a skip list: decided, project owner, 2026-11-28).* Item 3
holds for four of the six vectors and in part for two:
`replay_go_corpus_vectors` (`crates/purse-udb/tests/frozen.rs`) replays
`02-addresses`, `08-unmined`, `16-tolerated-errors` and
`17-resolution-errors` whole without Go, every record and the final export
(a checkpoint's record is compared, not its export, which the vector does
not keep); `12-policies` and `18-wallet-addresses` hold operations the
Rust runner refuses, so only their records before the refused operation
are compared (16 and 3), and not their exports: 166 records in all. The
whole corpus runs against Go in `go_corpus_scripts_match_go`
(`crates/purse-udb/tests/oracle.rs`): 13 of the 18 scripts whole, 567
records and every checkpoint and final export equal (`03-locking`'s
final export once Go's is edited to state QK-0761, its conversion with a
BIP0044 account sealed by its own passphrase). The Rust runner refuses
the other five, each named with the operation and the reason in
`crates/purse-udb/tests/support/gocorpus.rs` (`SKIPPED`), and the test
checks each refusal without Go, so an entry cannot outlive its reason:
`09-balances-selection` and `11-multisig` (their random store operations
carry no `rand` and continue Go's stream after the address manager drew
from it, which the Rust runner cannot follow, open item 2 and the
addendum of 2026-11-24), `12-policies` (`udb.set_vsp_host` and
`udb.set_vsp_pub_key`, not ported, ADR-0003 R2; `udb.needs_migration`,
ADR-0013), `15-rollback-bookkeeping` (group members that commit their own
transaction in dcr-purse; addendum "Groups in the Rust runner as one
store transaction" below) and `18-wallet-addresses` (the wallet package's
operations, brief Phases 4 and 5). The operations before the refused one
of each but `15-rollback-bookkeeping` run on both sides with every record
and the exports equal (67 records). Not compared on the Rust side: the
operations from the refused one on in `09-balances-selection`,
`11-multisig`, `12-policies` and `18-wallet-addresses` (the last holds
the `wallet.*` operations), and those exports. *(2026-11-29: the Rust
runner runs `wallet.open` and `wallet.close` since the addendum "The
wallet's configuration, lock state and outpoint locks", so
`18-wallet-addresses` is refused at its op 4, `wallet.branch_next_indexes`,
and its prefix, closed with a `wallet.close` the test appends, runs on
both sides: 4 records compared without Go (167 in all) and 5 against Go
(69 before the refusals). The corpus gains `19-wallet-lock`, which runs
every operation that addendum adds, so that the corpus still runs the
whole vocabulary (`corpus_covers_the_vocabulary`); the Rust runner takes
it whole, so `go_corpus_scripts_match_go` runs 14 of the 19 scripts
whole, 622 records and every checkpoint and final export equal. It is not
one of the six frozen vectors: the addendum's own scripts and generated
set are frozen in `purse-udb`.)*
*(2026-11-30: with the Rust runner's address manager on Go's stream (open
item 2, its dated note of 2026-11-29) a random store operation without
`rand` follows Go's stream wherever it comes, so `09-balances-selection`
and `11-multisig` run whole; with the issuance operations in the Rust
runner (addendum of 2026-11-30), `18-wallet-addresses` runs whole too,
its four divergent records and its exports checked with OQ4 (b) stated
(PARITY.md, `purse-wallet`, item (5)). `go_corpus_scripts_match_go` runs
17 of the 19 scripts whole, 755 records, and the 16 records before
`12-policies`' refused operation; every checkpoint and final export is
compared unmasked as well. `replay_go_corpus_vectors` replays five of the
six frozen vectors whole (207 records), `12-policies` up to its refused
operation.)*
*(2026-11-30, later: 761 records, `19-wallet-lock` having gained six
operations, one of each address reader, the change address and the
branch sync (addendum "The address readers, the change address and the
branch sync in the wallet session"); 762 with its
`wallet.backend_filter_loads`, the same addendum.)*
*(2026-11-30, later still: with `20-wallet-sign` and `21-wallet-select`
in the corpus (the signing and input selection addenda),
`go_corpus_scripts_match_go` runs 19 of the 21 scripts whole, 888
records, every checkpoint and final export equal masked and unmasked
(`18-wallet-addresses`' four records and exports once OQ4 (b) is
stated), and the 16 records before `12-policies`' refused operation.)*

## Consequences

- Phase 3's operation-script differential has its Go half: a corpus that
  runs every operation (18 hand-written scripts, together covering the
  whole vocabulary, and generated scripts; *19 since 2026-11-29, with
  `19-wallet-lock` for the wallet session's lock operations*) and six
  frozen vectors. The same
  scripts can build the wallet shapes ADR-0013 Open point 6 (Proposed;
  *decided as proposed, project owner, 2026-11-22*) assigns to them.
  *As built (2026-11-28): the Rust side runs the corpus and the vectors as
  the note under section 6, item 3 records: 13 scripts whole, the part
  before the refused operation of four more, `15-rollback-bookkeeping`
  through its own tests and Go's frozen results; four vectors replay whole
  and two up to the refused operation. Phase 3's own differential is the
  `purse-udb` corpus (`crates/purse-udb/tests/data/opscripts`), its
  generated families and their frozen sets, which run every address
  manager and transaction store operation; the Phase 0 corpus adds to it,
  and does not cover the `wallet.*` operations, which wait for Phases 4
  and 5.*
- Coin selection (`MakeInputSource`, `RandomUTXO`) is testable byte for
  byte, given a Rust store that consumes the stream as Go does (spec 04
  §5.1).
- Address issuance under the gap limit, every policy and the next-index
  state are compared exactly, which the restore contract's "next address
  issued" needs.
- The runner links a second copy of udb. A pin move regenerates it
  (`PURSE_REGEN_COPIES=1`); the copy test then fails on any new clock read,
  randomness import or processor count inside the copied packages, and the
  dependency audit in its header is repeated by hand.
- Results expose Go's quirks as data: errors with odd texts, kinds of
  `Other`, panics, votebits of 0 in transaction details, a block time of the
  zero time in unspent outputs, the in-memory state a rollback leaves. Each
  is something the Rust side reproduces or records under ADR-0012.
- The corpus found states the export ADR thought unreachable through the
  public API: `RecordDerivedAddress` with a public key that is not the
  derived one leaves an address row no reader reaches (`[bad]`, reason
  `unreached`).
- The corpus now confirms with Go three quirks recorded from reading the
  source: QK-0253 (address issuance persists only the address rows, through
  `SyncAccountToAddrIndex`, which by its own comment leaves the
  last-returned index alone, `wallet/udb/addressmanager.go:2058-2060`, so a
  reopened wallet issues the same addresses again: corpus script
  `18-wallet-addresses`), QK-0270 (gap limit 0 under the ignore policy
  divides by zero, `wallet/addresses.go:584`: generated scripts) and
  QK-0086 (the unchecked block-record reads of `Store.Rollback` and
  `Store.AddCredit`: corpus scripts `06-chain`, `17-resolution-errors`).

## What remains open

1. The rest of the wallet-package runner (spec 23 `wallet.script`):
   transaction creation, ticket purchase, discovery. They draw randomness in
   the wallet package and need either a copy of it under the same seams or
   a decision that those paths compare masked only. *Dated note,
   2026-11-29: the injection half of this item is closed for the wallet
   package. Its copy, under the same seams, is in
   `tools/oracle/cmd/oprunner/internal/wallet` (addendum "The wallet
   session runs the wallet copy"; the copy, rather than masked-only
   comparison or a second module, was decided by the project owner on
   2026-11-28), so the draws those paths make in the wallet package and
   `txauthor` reach the seeded stream. A mixed ticket purchase (and
   mixing an output) also draws in the unmodified mixing client
   (`mixing/mixclient`: key generation, its PRNG seed, `rand.BigInt` and
   jitter), which reads upstream `dcrd/crypto/rand`, keyed from the
   operating system, and stays outside the seams (header of
   `tools/oracle/cmd/oprunner/copies_test.go`); the runner starts no
   mixing client, so such a purchase run there would stop with "mixing
   client is not running" (`wallet/mixing.go:591-597`) before any of
   those draws. The operations themselves are not written yet and stay
   open as Phase 4 work.* *(2026-12-02: the transaction creation operations
   are written, the addenda on the sends, on multisig and consolidation, and
   on individual splits; ticket purchase (Phase 9) and discovery (Phase 5)
   are not.)*
2. Whether the Rust store commits to Go's draw order (`drawn` equality and
   exact exports), or only to masked equality (spec 23 §13). *For the
   transaction store's random selections it does (addendum of
   2026-11-24): their results, `~r` values included, and their `drawn`
   are compared exactly; the address manager's draws stay masked.*
   *Dated note, 2026-11-27 (a fact for the question whether the brief's
   Phase 3 exit clause on same-seed creation is met by the masked profile
   or waits on this item, pending owner; no comparison profile changed):
   fed Go's stream, creation draws what Go's creation draws.
   `creation_draws_on_gos_stream` (`crates/purse-udb/tests/oracle.rs`)
   keys dcrd's generator with a creation script's `setup.rand`, runs
   `purse_udb::initialize` (or `initialize_watch_only`), then
   `Manager::open`, then the script's operations (the SLIP0044 upgrade and
   the birthday) on it, and sets the result beside Go's run of the same
   script (`Initialize` or `InitializeWatchOnly` with the upgrades, then
   `Open` and the operations, on the stream that key seeds), for one
   script per network and creation flow of the creation set (27): both
   setups draw 400 bytes for a seed's wallet (368 creating, 32 for the
   passphrase hasher's key at open) and 256 for a wallet made from an
   account extended public key (224 and 32), the operations draw nothing
   on either side, and the two final exports are equal unmasked, every
   salt, digest and sealed box included. Go's upgrades draw nothing on a
   new wallet. Not covered: the address manager's draws after setup
   (accounts, imports, passphrases), which no test has set beside Go's on
   one stream; and the Rust runner still gives the address manager a
   stream of its own (section 6), so its comparisons stay masked. The
   setup's count is reported by both runners (addendum of 2026-11-27).*
   *Decided, project owner, 2026-11-28: the brief's Phase 3 clause on
   same-seed creation is met by the masked observable profile, with the
   fact of the note above recorded beside it. The rest of this item, the
   draw order of the address manager's later draws, stays open.*
   *Decided, project owner, 2026-11-29: the rest is placed in Phase 4.
   The Rust side matches Go's draw order exactly for the address
   manager's draws after setup, checked by the differential now that the
   wallet copy draws from the seeded stream (item 1's dated note). Until
   that is built the Rust runner's address manager keeps a stream of its
   own and its comparisons stay masked.*
   *Dated note, 2026-11-29: built. The address manager draws what Go's
   draws after setup, in Go's order (addendum on the wallet's
   configuration, "Draws", its dated note), the Rust runner's address
   manager draws from Go's stream, `drawn` is compared exactly for every
   operation, and the differential compares exports unmasked as well as
   masked; records keep the masking of `~r` values.*
3. Whether `rt.reopen` should also be exercised after every write in a
   generated mode (crash-consistency against Go's in-memory state).
   *Decided, project owner, 2026-11-29: yes, in the nightly job, from
   Phase 5, not in every CI run. Not built: the nightly job does not
   exist yet.*
   *Dated note, 2026-12-05 (Phase 5 slice P7): built. `crates/purse-udb/
   tests/oracle.rs` adds `reopen_after_every_write`, inserting `rt.reopen`
   (and re-issuing `mgr.unlock` when the manager was unlocked) after every
   top-level mutating operation outside wallet sessions. Normal CI runs a
   fast three-family smoke test (`reopen_after_every_write_smoke_matches_go`),
   and `.github/workflows/nightly.yml` runs the nightly campaign
   (`nightly_reopen_after_every_write_matches_go`, `PURSE_UDB_REOPEN_SCRIPTS`,
   default 24 across `addrmgr`, `txstore`, `txstore_credits`, `txstore_cms`,
   `txstore_select`, and `aux` on all four networks).*
4. Chain-backend states (revocations of real chains, tspends, a
   missing-cfilters state) await the simnet harness. *Decided, project
   owner, 2026-11-29, for the missing-cfilters state: Phase 5, with the
   simnet harness it waits for.*
   *Dated note, 2026-12-05 (Phase 5 slice P7): the missing-cfilters state is
   built and set beside Go's on all four networks (`tools/oracle/cmd/chain/
   p7.go`, op `wallet.p7.missing_cfilters`, and `crates/purse-wallet/tests/
   p7_missing_cfilters_oracle.rs`), comparing `IsMissingMainChainCFilters`,
   `MissingCFiltersHeight`, pre/post-fetch logical exports (fixing
   `purse_udb::export` to emit `havecfilters raw=00` when missing),
   `FetchMissingCFiltersWithProgress`, stored filters, bad-commitment
   handling, and ADR-0019 FB9 (a) / FB6 resolved-birthday divergence.
   Phase 5's wallet-session operations (`wallet.next_account`,
   `wallet.rename_account`, `wallet.main_chain_tip`,
   `wallet.block_in_main_chain`, `wallet.rescan_point`,
   `wallet.chain_switch`, `wallet.rescan_from_height`,
   `wallet.discover_active_addresses`, `wallet.backend_script_block`,
   `wallet.backend_script_rescan`, `wallet.backend_script_used_addrs`,
   `wallet.ntfn_subscribe`, `wallet.ntfn_drain`, plus `wallet.open`'s
   `disable_coin_type_upgrades`) are also added to `oprunner` and the Rust
   runner, covered by Go corpus script `23-wallet-phase5.json`.*
5. Where the upstream findings go (QUIRKS.md and the D13 list). Already
   recorded, now confirmed by the oracle: the panics of `Store.Rollback` to
   a height more than one above the tip (`wallet/udb/txmined.go:2232-2233`)
   and of `Store.AddCredit` of a regular transaction with a `BlockMeta`
   whose header the store does not hold (`txmined.go:1394-1396`,
   `extractBlockHeaderHeight` of a nil header, `:570`), both QK-0086; the
   divide by zero of `Wallet.nextAddress` with gap limit 0 under the ignore
   policy (`wallet/addresses.go:584`; `--gaplimit` is not checked,
   `config.go:111`), QK-0270; addresses issued again after a reopen,
   QK-0253. Not yet recorded: the pointer in `GetVSPHost`'s error text, and
   the in-memory state a rollback leaves (section 3). *2026-11-28: both
   are recorded: the pointer as QK-0123, the in-memory state as QK-0733
   (with QK-0790 and QK-0791 since 2026-11-27).*
6. Whether the Rust side reproduces the in-memory state Go keeps after a
   rollback, or records the divergence under ADR-0012. *Answered by item 2
   of the decision below (2026-11-19): not reproduced, a recorded
   divergence (QK-0733).*

## Decision by the project owner (2026-11-19)

Accepted as proposed, with these answers ("your recommendations for the
rest"):

1. *Address issuance* is covered through dcrwallet's unmodified wallet
   package plus the add-time interposer, not by copying the wallet package.
   *(2026-11-29: replaced by the wallet copy; addendum "The wallet session
   runs the wallet copy".)*
2. *The in-memory state Go keeps after a rolled-back transaction* (open
   item 6; QK-0733) is not reproduced: dcr-purse keeps memory consistent
   with the store, and the difference is a recorded divergence under
   ADR-0012 Rule 2. Corpus script `15-rollback-bookkeeping` keeps Go's
   results as the record of the quirk.
3. *The runner-defined resolution-error texts*
   (`<what>: <entry point>: <udb text>`) are part of the format, and the
   Rust runner reproduces them.
4. *Freezing `15-rollback-bookkeeping` as a vector* waits until the Rust
   runner exists, since the vector pins the results of item 2 that the Rust
   side will not match. *Done 2026-11-28 (addendum "Groups in the Rust
   runner as one store transaction", last paragraph).*

Open items 1 to 5 above stand as open. *(2026-11-28: item 2's part on
same-seed creation is decided, and item 5's two unrecorded findings are
recorded; each carries a note of that date.)* *(2026-11-29: the rest of
item 2 and items 3 and 4 are placed in Phases 4 and 5, each with a note
of that date.)*

## Addendum, 2026-11-19 — The bounds-panic cut in other oracle commands

The rule under "Panics" above, that a bounds-check panic's text is cut
after "out of range" because the indices the Go runtime prints differ
between amd64 and arm64, was written for the operation-script runner.
Two later oracle commands apply the same cut, citing this record:
`tools/oracle/cmd/txauthor` (QK-0745) and `tools/oracle/cmd/boltcursor`
(QK-0748), so that their frozen vectors hold no architecture-dependent
indices. The project owner kept the cut in both (2026-11-19). As here,
nothing compares the indices: dcr-purse returns an error where Go panics.

## Addendum, 2026-11-24 — A stream key for the random store operations

`store.random_utxo` and `store.select_inputs` take an optional `rand`
argument, a 32-byte key (hex). The runner restarts its injected stream
under that key (`rand.Reseed` in `tools/oracle/cmd/oprunner/internal/rand`,
which, unlike `Seed`, keeps the count of bytes drawn, so `drawn` stays a
per-operation count) after every other argument is read and right before
the store draws, so the operation draws from the start of the stream the
key names whatever the script drew before it. Without `rand` the
operation continues the stream where it stands, as before; `setup.rand`
and every other operation are unchanged, and a script without `rand`
gives the same results as before the argument existed.

Why: the Rust runner's address manager draws from a stream of its own
(section 6; open item 2), so after setup the Rust runner cannot know
where Go's stream stands, and before this argument the random selections
could be compared only masked. With the key, the Rust runner keys dcrd's
generator (dcroxide's `Prng::from_seed`, the ChaCha20 stream of spec 23
§5.6.2) with it and draws what Go draws: the selections, the credits
`RandomUTXO` picks and `drawn` are compared exactly
(`crates/purse-udb/tests/support/compare.rs`, `RANDOM_OPS`). A random
operation without `rand` is accepted by the Rust runner only right after
another random store operation, with no operation in between that may
draw (an address manager, `rt.*` or wallet operation), and is refused as
a script fault otherwise, since the runner cannot know where Go's stream
stands. Group members carry `drawn` on both sides.

The keys are test inputs, never sent and never persisted; dcrwallet's
behaviour is not changed by them, only the stream the copied `crypto/rand`
yields at that point.

*Dated note, 2026-11-29: the Rust runner's address manager now draws
from Go's stream (open item 2, its dated note of that date), so the
random operations restart that one stream under `rand` and leave it
where they stop for whatever draws next, as Go's runner does. A random
operation without `rand` now continues that stream where it stands, as
Go's does, wherever it comes; the runner no longer refuses one that does
not follow another random store operation.*

## Addendum, 2026-11-27 — The setup's bytes drawn

*Pending owner; kept as built: decided, project owner, 2026-11-28.* A
run of `tools/oracle/cmd/oprunner` also
returns `setup_drawn`: the part of `drawn` the setup read from the
injected stream (`Initialize` or `InitializeWatchOnly`, the upgrades and
`Open`), before the first operation. `results.jsonl` and every record are
unchanged. The Rust runner reports the same count of its own setup
(`Run::setup_drawn` in `crates/purse-udb/tests/support/runner.rs`:
`purse_udb::initialize` or `initialize_watch_only`, then
`Manager::open`). Its stream is not Go's, so only the counts can be set
side by side: `same_seed_creation_matches_go` reports them for every
creation script (equal on every script of the creation set: 400 bytes for
a seed's wallet, 256 for one from an extended public key), and
`creation_draws_on_gos_stream` runs the creation on Go's stream to compare
the bytes themselves (open item 2, dated note of 2026-11-27). No
comparison of the differential reads either count.

## Addendum, 2026-11-27 — Groups in the Rust runner as one store transaction

Section 6 says a group is one redb write transaction (a `view` one read
transaction). Until this change the Rust runner emulated that: each member
ran in its own committed transaction, an `update` group that ended on an
untolerated error put a copy of the store file back, and address manager
operations were refused as members, since a file put back would bypass the
manager's memory. The runner now runs an `update` group inside one
`purse-store` write transaction, committed when no member's error ends the
group and rolled back when one does, and a `view` group on one read
transaction; every member reads and writes through the group's
transaction (`crates/purse-udb/tests/support/runner/groups.rs`). Members
are every operation Go's runner takes in a group, the address manager's
included, with two exceptions refused as script faults:
`mgr.change_passphrase` and `mgr.convert_to_watching_only`. dcr-purse's
`Manager::change_passphrase` and `Manager::convert_to_watching_only` take
the store and commit a transaction of their own, where Go's take the
caller's bucket (QK-0733, dispositions of 2026-11-22), and `purse-store`
runs one write transaction at a time, so they cannot share a group's. The
runner's bookkeeping (section 2, "Runner state") is saved before a group
and restored when it rolls back: block and address labels, account
passphrases and the wallet's passphrases, as Go's runner restores them.
The store's consistency checks, which the runner runs after every
operation (ADR-0018 BK4), also run after every member on the group's
transaction, before it commits or rolls back, and once more after the
group.
Since Go never tolerates a panic and the comparison accepts any error
against Go's `Panic`, a member whose operation returns an error where Go
panics may not tolerate that error's kind (a script fault): the
transaction store's stand-ins, and the address manager's `IO` on
`MarkUsed`, `MarkUsedChildIndex` and `MarkReturnedChildIndex` (QK-0039)
and `Crypto` on `PrivateKey` between a conversion and the next reopen
(QK-0763). `ImportVotingAccount` after a conversion succeeds where Go
panics (QK-0765), so no refusal of a `tolerate` list applies; the
comparison fails at that member, and its group-level effect is pinned.

The in-memory state a rollback leaves (section 3) is now compared: the
manager caches only what it reads from a committed snapshot, so after a
rolled-back group dcr-purse answers from the store, and every case found
where Go's memory answers otherwise is pinned on both sides by
`crates/purse-udb/tests/groups.rs` (QK-0733 for `SetAccountPassphrase`,
setting or removing a passphrase, and `RenameAccount`; QK-0790, an account read in the rolled-back transaction
staying cached; QK-0791, a rolled-back SLIP0044 upgrade), all under
decision item 2 above. Corpus script `15-rollback-bookkeeping` is refused
as written, for its passphrase-change and conversion members; Go's results
of it are asserted live (and, since 2026-11-28, from a frozen copy, last
paragraph), and the script without those four groups runs on both sides,
equal but for the one recorded divergence. The Phase 0 corpus
scripts whose groups hold address manager operations and no refused member
(`01-accounts`, `02-addresses`, `16-tolerated-errors`,
`17-resolution-errors`) run on both sides with every record and the
exports equal. The count of `unspent` inside a group (QK-0003; crate
`txstore`, choice 15) gives the same answers as under the emulation, which
counted the same rows.

Generated scripts shaped like dcrwallet's `processTransactionRecord`
(`crates/purse-udb/tests/support/ptrgen.rs`) put the address manager
operations that function runs in its transaction (`Address`, `MarkUsed`,
`AccountProperties`, `SyncAccountToAddrIndex`, `RedeemScript`) and the
imports in the transaction store's `update` groups beside `InsertMinedTx`,
`InsertMemPoolTx`, `AddCredit`, `AddTicketCommitment` and
`AddMultisigOut`, including groups that roll back after the manager
wrote. They create accounts, and convert a wallet to watching-only, only
at the top level, and never count `unspent` in a group after a write, so
they reach neither QK-0790 nor the count of crate `txstore`'s choice 15
(that exclusion kept: decided, project owner, 2026-11-28). Their campaign ran equal
against Go (PARITY.md, `purse-udb`, "Groups"), and a fixed set of 8 is
frozen (`ptr_genvectors.txt`).

Decision item 4 deferred freezing `15-rollback-bookkeeping` as a vector
until the Rust runner existed. It exists, refuses the script as written,
and the test above asserts Go's results only when the oracle runs. Whether
to freeze Go's results of the script (and of the script without its
refused groups) so that the pin also holds without Go: *decided, project
owner, 2026-11-28: frozen, with the refusal and the one divergent record
asserted by the replay.* Go's records of both scripts are frozen in
`crates/purse-udb/tests/data/go_corpus15_vectors.txt` (2 scripts, 66
records: 35 and 31), with the digests of Go's final export of each and,
for the script without the refused groups, the covered digests
(`covered_digest`) of Go's export at each of its two checkpoints and at
the end. `replay_go_corpus_15_vectors` (`crates/purse-udb/tests/frozen.rs`)
checks without Go that the Rust runner refuses the script at its first
group, that Go's records show the memory its manager keeps after the
rolled-back groups (the assertions `go_corpus_15_is_a_pinned_divergence`
makes against Go, shared in `crates/purse-udb/tests/support/gocorpus.rs`),
and that the script without those groups gives every record of Go's but
`AccountHasPassphrase` after the rolled-back `SetAccountPassphrase` (Go:
set and unlocked; dcr-purse: none), which it asserts on both sides, and
Go's exports at both checkpoints and at the end.
`regenerate_go_corpus_15_vectors` rewrites the file from the oracle after
the same checks against Go's live results and exports, and reproduces it
byte for byte.

## Addendum, 2026-11-27 — A block count for `store.extend_main_chain`

`store.extend_main_chain` takes `count` (an integer from 1 to 100,000)
as its only argument: the runner connects `count` blocks on the tip in
the operation's one transaction, each built as the call without
arguments builds it (section 6: the tip as parent, the height above it,
votebits 1, stake version 0, the default time, an empty filter, and one
nonce per block, so a counted call draws the nonces that many plain
calls draw), and the record is the last block's `{hash, height}`.
`count` with any header argument (`label`, `parent`, `height`,
`votebits`, `stakeversion`, `time`, `filter`), or out of range, is a
script fault. An error ends the loop and is the operation's result;
outside a group the transaction rolls back, and the nonces built so far
stay drawn, as for any extend call that fails. In an `update` group the
blocks are written in the group's transaction (the addendum above,
"Groups in the Rust runner as one store transaction") and kept or
dropped with it; their nonces stay drawn either way, since neither
runner restores its nonce count when a group rolls back (it is not part
of the bookkeeping either runner saves). In a `view` group the call is a
script fault, as a plain extend is. One transaction is a Go caller's
shape: `wallet.ChainSwitch` connects every block of a new chain in one
`walletdb.Update` (`wallet/chainntfns.go:113-275`). The Go runner's
`extendCount` (`tools/oracle/cmd/oprunner/ops_store.go`) and the Rust
runner's `extend_count`
(`crates/purse-udb/tests/support/runner/txops.rs`) implement it;
`TestExtendCountIsPlainExtends` and `extend_count_is_plain_extends` hold
a counted call's export and record to those of the plain calls it stands
for, and the second runs it against Go;
`TestExtendCountInAGroupIsPlainExtends` and
`extend_count_in_a_group_is_plain_extends`
(`crates/purse-udb/tests/groups.rs`) do the same for counted calls in an
`update` group that commits and in one that rolls back after them, the
second running both scripts against Go. The wallet shapes run no group.

Why: the wallet shapes of the Phase 3 audit's WB9 need tickets past
`TicketExpiry + TicketMaturity`, 400 blocks on simnet and 6,160 on
testnet3. As plain lines the testnet3 ticket shape would be about 6,160
operations, each a bbolt commit in Go (about 70 seconds per Go run on an
x86_64 Linux desktop, measured once) and a store check in the Rust
runner, with as many result lines in each of the two frozen files that
hold it; counted, its runs of blocks are four operations. A script without
`count` gives the same results as before the argument existed. *`count`
is kept (decided, project owner, 2026-11-28).*

## Addendum, 2026-11-29 — The wallet session runs the wallet copy

The operation-script runner links a copy of dcrwallet's `wallet` package
at the pin (`tools/oracle/cmd/oprunner/internal/wallet`, every non-test
file), made by the technique section 2 chose for udb: imports of `udb`,
`txauthor`, `internal/compat`, `internal/loggers` and `dcrd/crypto/rand`
point at copies (`txauthor` and `internal/loggers` are new copies, and the
udb copy imports the `txauthor` copy so the two share one `InputDetail`
type), the 15 `time.Now()` calls become `seam.Now()` and the 4
`runtime.NumCPU()` calls `seam.NumCPU()`. `copies_test.go` holds every
copied file to the module cache after exactly those rewrites, scans the
copies for any clock read, randomness source or processor count left in
place (one counted exception: the `time.Until` of the mixed ticket
purchase's trickle timer, `wallet/createtx.go`, which paces publication
and writes nothing), and checks the sources in every package outside
the standard library the copies reach against the hand audit in its
header (`TestDependencyAuditIsCurrent`): the audit's table names each
source by file, enclosing function and what it is, so a dependency change
that adds, removes, moves to another function or replaces a source fails
until the audit is repeated. A change that leaves a function's sources as
they were but changes what reaches them passes the test; the audit's
reasons are re-read by hand on every pin move or dependency bump.

The wallet session (section 2, "The wallet session") now runs the copy
over the runner's database handle. Its rules, operations and result shapes
are unchanged. Two things differ from the unmodified package it ran
before:

- The address rows `SyncAccountToAddrIndex` writes carry `seam.Now()`
  from the udb copy itself, so the `walletdb` interposer that rewrote
  their add time is removed. The session's handle is still wrapped, only
  so that the wallet's `Close` leaves the runner's handle open.
- `wallet.Open` opens its `Manager` with the udb copy, which draws the
  32-byte passphrase-hasher key (`wallet/udb/addressmanager.go:2783`) from
  the seeded stream instead of the operating system's. Every
  `wallet.open` record therefore carries `drawn` 32, as every
  `wallet.close` record (the copied udb's `Open`) already did, and the
  stream stands 32 bytes further on after it. The key stays in memory and
  reaches no result and no database. *(2026-11-29: `Open` also draws 32
  bytes for each account with a passphrase of its own, which it loads
  for the address buffers, so `drawn` is 32 only on a wallet without
  one, as in `18-wallet-addresses`; next addendum, "Draws".)*

The second point changes the frozen vector of corpus script
`18-wallet-addresses`
(`crates/purse-export-check/tests/data/opvectors/18-wallet-addresses.opv`)
in its three `wallet.open` result lines, each of which gains
`"drawn":32`; every other line and the final export beside it are byte
for byte as before, and the regenerator reproduces the file. No other
frozen file changes. No comparison with the Rust runner reads `drawn` for
`wallet.*` operations: the Rust runner refuses them (its skip list
names `18-wallet-addresses`), and a random store operation without a
`rand` key right after a wallet operation is already a script fault there
(addendum of 2026-11-24). *(2026-11-29: since the next addendum the Rust
runner runs the session but not its address issuance, so
`18-wallet-addresses` stays on its skip list, refused at its op 4, and
only its prefix runs on both sides; those records go through
`comparable`, which removes `drawn`, and the session's counts are checked
beside each other by `check_wallet_draws`, next addendum, "Draws".)*

Why: the wallet operations of Phase 4 (input selection, transaction
creation, ticket purchase) draw in the wallet package and in `txauthor`,
and their `drawn` and `~r` values are to be compared exactly; with the
unmodified package those draws would come from the operating system. The
draws of a mixed purchase in the unmodified mixing client stay with the
operating system (open item 1).

## Addendum, 2026-11-29 — The wallet's configuration, lock state and outpoint locks

Brief Phase 4's first slice of the wallet package (`purse-wallet`: slice
P2 of [PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md)) extends the wallet
session, which runs the wallet copy (previous addendum).

**`wallet.open`** takes, besides `gap_limit`, the other options of
`wallet.Config` (`wallet/wallet.go:183-204`) that `purse-wallet`'s
`Config` holds: `relay_fee` (an integer, atoms per kB), `allow_high_fees`
(a boolean), `account_gap_limit` (an integer, Go's `int`) and
`watch_last` (a uint32), each Go's zero value when absent, so a script
without them opens the wallet as before. Of these the slice reads
`relay_fee` and `allow_high_fees` (`wallet.relay_fee`,
`wallet.allows_high_fees`). No operation observes `account_gap_limit` or
`watch_last`: Go keeps them in private fields (`wallet/wallet.go:126-127`,
set only by `Open`) with no exported reader at the pin, and reads them
only in account discovery (`wallet/discovery.go:421`, `:546`),
`watchHDAddrs` (`wallet/wallet.go:1004`) and `NextAccount`
(`wallet/wallet.go:2141`), none of which this slice ports or calls. Both
runners pass them to `Open`, and either could pass any value without a
record changing; they become observable with the operations that reach
that code (account discovery, the address watcher, `NextAccount`), and
reading them before that would take reflection on the Go side. Then
`backend`, `none` (the default: no network backend,
so `NetworkBackend` answers `NoPeers`) or `recording`, which installs,
through `SetNetworkBackend` (`wallet/network.go:72-78`), a backend that
records `PublishTransactions` and `LoadTxFilter` calls, answers
`StakeDifficulty` with 0 and `Synced` with `(false, 0)` as upstream's
`mockNetwork` does (`wallet/network_test.go:22-40`), and answers
`scriptedBackend.<Method>: not scripted` for `Blocks`, `CFiltersV2`,
`Rescan` and `PublishMixMessages`; with a cancelled context every method
but `Synced` and `WrapContext` returns the context's error and records
nothing: `purse-wallet`'s `ScriptedBackend` with nothing
scripted (each runner's own tests check that, `TestRecordingBackend` and
`scripted_backend_honours_a_cancelled_context`, since no script can
cancel the session's context). `wallet.network_backend` (Go's
`Wallet.NetworkBackend`) shows which was applied: `"recording"` when the
backend is the one `wallet.open` installed, and with none Go's error,
kind `NoPeers`, `wallet.NetworkBackend: Decred network is unreachable`;
any other backend is a runner fault. No other operation of this slice
reaches the backend; the operations that read its records come with the
wallet calls that reach it (P3 on).

**New session operations** (`tools/oracle/cmd/oprunner/ops_wallet_lock.go`;
the Rust runner's `crates/purse-udb/tests/support/runner/walletops.rs`),
each one call: `wallet.relay_fee`, `set_relay_fee`, `allows_high_fees`,
`gap_limit`, `initial_height` and `watching_only` (the configuration;
`set_relay_fee` takes any integer, as Go does); `wallet.network_backend`
(above); `wallet.unlock`, `lock`, `locked`, `unlock_account` and
`lock_account` (the passphrase lock,
`wallet/wallet.go:1712-1867`); `wallet.lock_outpoint`, `unlock_outpoint`,
`locked_outpoint`, `reset_locked_outpoints` and `locked_outpoints` (the
outpoint lock set, `wallet/wallet.go:4250-4354`). An outpoint argument is
the `{tx, index, tree?}` reference of section 2; the set's key is the hash
and index, so the tree is read and ignored, as `LockOutpoint` ignores it.
`wallet.locked_outpoints` takes an optional account name (`""` and `"*"`
mean every account) and returns Go's `TransactionInput`s, which Go
answers in map order, as a list sorted by the map's key with the hash in
display order (section 3, "Map order"): by txid, then vout. (`purse-wallet`
itself sorts by the key in its own encoding, the hash in internal byte
order, ADR-0012 Rule 3(a), and the Rust runner sorts its list again.)
Each amount is converted back from Go's coins to atoms
(`dcrutil.NewAmount`). That round trip is exact for every amount of
magnitude up to `dcrutil.MaxAmount` (21e14 atoms, under 2^51). In
outline: `ToCoin` rounds `a / 1e8` once and `NewAmount` rounds the
product by 1e8 once (both constants are exact in float64), each off by at
most 2^-53 of its value, so the product `y` is within
`a * (2^-52 + 2^-106)`, under 0.47, of `a`; `y` is a multiple of the
float64 spacing `s` at `y`, which below 2^51 is a power of two of at most
0.25, so `y <= a + 0.5 - s`; `y + 0.5` then rounds to at least `a` and
below `a + 1` (it could reach `a + 1` only from within half a spacing of
it), and `NewAmount`'s truncation gives `a`; with the product and the
addition fused into one rounding, `y + 0.5` is within 0.24 of `a + 0.5`
and the same holds. It is not exact for every amount below 2^53:
3355522459647913 atoms come back one atom high. `TestLockedOutpointAmountRoundTrip`
(`ops_wallet_lock_test.go`) checks the first and last 200,000 amounts up
to `MaxAmount`, their negatives, a million random amounts up to it, and
that counterexample. Slice P2 names the lock state and the
locked-outpoint set, not the five configuration readers or
`network_backend`; they are added because
`set_relay_fee`, `wallet.open`'s `gap_limit`, `relay_fee` and
`allow_high_fees` and its backend argument are otherwise observable by
nothing in the slice (`account_gap_limit` and `watch_last` stay
unobserved, above).

**`wallet.unlock`** passes a nil timeout. A timeout channel would arm a
goroutine that locks the wallet at a time no script orders, and a
pending one would never be released; timed unlocks are covered by the
port of upstream's `TestLocking` and `purse-wallet`'s own tests, which
drive the timeout through channels. Its record is the list of lines the
wallet package logged at info level during the call (an empty list when
none): the Go runner installs a logger with `wallet.UseLogger` that keeps
info lines only while an unlock runs, and the Rust runner reads
`purse-wallet`'s lock-log hook (`Wallet::set_lock_log`), so the
differential compares the lock state's log lines (spec 06 §5.10, QK-0145)
for the rows a nil timeout reaches. A failing unlock's record is its
error; its lines are not recorded.

**Draws.** Of this addendum's operations only `wallet.open` draws, and
in Go it draws more than the 32-byte passphrase-hasher key of its
`Manager` that the previous addendum names: `Open` builds the address
buffers of every BIP0044 account and every imported account
(`wallet/wallet.go:5456-5494`), loading each into the `Manager`'s cache
through `AccountExtendedPubKey`, and the copied udb's `loadAccountInfo`
draws a 32-byte hasher key for each account with a passphrase of its own
(`wallet/udb/addressmanager.go:510-517`). Go's `wallet.open` record
therefore carries `drawn` 32 × (1 + k), k being the number of accounts
with their own passphrase: 96 in scripts `60` to `63` (account 2 and the
imported voting account), 64 in `64` and in `19-wallet-lock`.
`UnlockAccount` and `LockAccount` load their account too, but `Open` has
cached every account by then, and `Unlock` draws nothing (it hashes the
passphrase under the key drawn at open and derives the master key from
stored parameters), so no other operation of the session draws;
`wallet.close` draws the 32 bytes of the copied udb's `Open`, as before.
dcr-purse draws the hasher key at open (32 bytes, `Manager::open` through
`Wallet::open`) and makes no per-account draw, hashing account
passphrases under the manager's key (PARITY.md, `purse-udb`; spec 02
section 12 hazard 3). The records are compared through `comparable`,
which removes `drawn` (section 6; open item 2: the address manager's
draws stay masked until Phase 4, where they are to follow Go's draw
order exactly, item 2's note of 2026-11-29). Beside that,
`check_wallet_draws` (`crates/purse-udb/tests/support/compare.rs`) sets
the counts side by side wherever the records of a script holding a
session are compared with Go's. Live: `support::compare::differential`,
which the hand-written corpus, the Phase 0 corpus and the generated
scripts go through, and `differential_stating` in
`crates/purse-udb/tests/oracle.rs`; `wallet_lock_inherits_lock_all`'s two
scripts of QK-0160, whose divergent records draw nothing on either side;
and the regenerators, before they write a vector. Frozen: purse-udb's
own session vectors, and the part of `purse-export-check`'s
`18-wallet-addresses` the Rust runner takes, which opens a session
(`19-wallet-lock` has no frozen vector of its own; it runs live). The
other tests that compare records themselves run no session, and a
script that also holds a group is not checked (no session script holds
one). Go's `wallet.open` must draw 32 × (1 + k) and dcr-purse's 32, k
followed from the script's records, and every other operation of the
session, `wallet.close` included, the same count on both sides, a
successful `mgr.set_account_passphrase` aside: Go draws a 32-byte hasher
key there that dcr-purse does not (PARITY.md, `purse-udb`), and the
check only follows the account it changes, so that draw stays masked
inside a session as every count outside one is (no session script
calls it). Go's extra draws move its stream on; in the scripts of this addendum nothing
after a session puts a drawn value into a result or an export, so Go's
records differ from those of the unmodified package only in the `drawn`
of `wallet.open` and every export is the same. *That is today's
difference, pinned by the check until the Phase 4 slice that aligns the
address manager's draws after setup with Go's draw order (open item 2,
placed in Phase 4: decided, project owner, 2026-11-29; PHASE3-EXIT.md,
"Verdict", item 2); that slice changes the check with the draws. No draw
changes before it.*

*Resolved, 2026-11-29 (that slice, brief Phase 4 P3 with PHASE3-EXIT.md
"Verdict" item 2).* The draws the address manager and the wallet make
after setup, enumerated from the pinned source (the copies under
`tools/oracle/cmd/oprunner/internal`), and what dcr-purse does at each:

1. `udb.Open`'s passphrase-hasher key, 32 bytes
   (`wallet/udb/addressmanager.go:2783`), at `wallet.open`,
   `wallet.close` and `rt.reopen`: drawn and kept, as before.
2. `loadAccountInfo`'s per-account hasher key, 32 bytes, when it first
   caches an account with its own passphrase
   (`addressmanager.go:510-517`). Go's cache holds every account loaded
   since open, in any transaction, and never drops one, so the draw comes
   at the first load after an open of `AccountProperties`,
   `AccountExtendedPubKey` (and `AccountBranchExtendedPubKey`),
   `AccountExtendedPrivKey`, `deriveKeyFromPath` (address lookups and
   private keys), `UnlockAccount`, `LockAccount`, `SetAccountPassphrase`,
   `accountHasPassphrase` (`AccountHasPassphrase`, `AccountProperties`, an
   address lookup) and `syncAccountToAddrIndex`, also when the operation
   then fails. `wallet.Open` loads every account 0 to `LastAccount` and
   above the reserved imported account to `LastImportedAccount`, in that
   order, for the address buffers (`wallet/wallet.go:5456-5494`), so it
   draws for each such account then, and the session's later operations
   find them cached. dcr-purse draws and discards the 32 bytes at the same
   load (`Inner::go_loaded`, `crates/purse-udb/src/addrmgr/mod.rs`, which
   follows the accounts Go's cache would hold, whatever its own cache
   keeps).
3. `SetAccountPassphrase`'s new hasher key, 32 bytes, when it sets a
   passphrase (`addressmanager.go:1734-1740`), before the Argon2id salt
   (`:1745`) and the seal's nonce (`:173`): drawn and discarded in that
   place (`Manager::set_account_passphrase`).
4. `ChangePassphrase`'s, for the private passphrase, 32 bytes
   (`addressmanager.go:1080`), between the new master key's salt and the
   nonces: drawn and kept, as before (the manager's new hasher key).
5. The Argon2id salt of `ImportVotingAccount` (`:2196`) and of
   `SetAccountPassphrase` (`:1745`), 16 bytes, and the nonce of every seal
   (`:173`, 24 bytes) and of every snacl `Encrypt` (24 bytes): as before.
6. The transaction store's random selections (`wallet/udb/txmined.go:2362,
   2386, 2410, 3169`): as before, under the addendum of 2026-11-24.
7. In the wallet package, the draws of fee payment, ticket revocation
   and transaction creation (`wallet/feepayment.go:211`,
   `wallet/chainntfns.go:779`, `wallet/createtx.go:1493, 1958`, and
   `txauthor`'s change position): no operation reaches them yet (slices
   P5 to P11). Address issuance, the readers and `LoadActiveDataFilters`
   draw nothing.

Discarding is what Go's semantics allow: each per-account hasher is
memory only and tells whether a passphrase is the one an unlocked account
was opened with, which dcr-purse's manager answers with its account
hasher (spec 02 section 12 hazard 3); no result, store value or error
depends on the bytes, only the position of the stream after them. So
every operation's `drawn` is now Go's, inside a session and outside one,
and `check_wallet_draws` (`crates/purse-udb/tests/support/compare.rs`)
asserts that for every top-level record and group member of every
script it is given, with no formula for `wallet.open` and no exception
for `SetAccountPassphrase`. The Rust runner feeds the address manager
Go's stream (dcrd's generator keyed by `setup.rand`, one stream for the
setup, every manager it or a session opens, and the random store
operations, restarted under their `rand`), and
`support::compare::differential` compares every checkpoint and final
export unmasked after the masked comparison. Go's records are unchanged
(the Go side draws as it did), so no frozen vector changes for the
draws.

**Session rules**, unchanged, are now enforced by both runners: the Rust
runner refuses a session operation outside a session, any other operation
than the session's, `rt.checkpoint` and the clock inside one, and a script
ending inside one, as script faults with Go's texts.

**Divergence.** `purse-wallet`'s `Lock` goes through `Manager::lock` and
so inherits QK-0160's recorded divergence (PARITY.md, `purse-wallet`
item (1)): on a locked or watching-only wallet with an account opened by
its own passphrase, Go's `Lock` leaves the account unlocked and a later
`LockAccount` succeeds, where dcr-purse's refuses it. The generated
scripts draw no such lock; `wallet_lock_inherits_lock_all`
(`crates/purse-udb/tests/oracle.rs`) pins the divergence on both sides.

**Tests.** Hand-written scripts `60-wallet-lock` to `63-wallet-lock-mainnet`
(the same operations on simnet, regnet, testnet3 and mainnet: 109
operations each) and `64-wallet-lock-watching` (24), run against Go by
`hand_written_scripts_match_go` and frozen with the corpus
(`addrmgr_opvectors.txt`); generated scripts on the four networks in turn
(`crates/purse-udb/tests/support/walletgen.rs`,
`generated_wallet_lock_scripts_match_go`, `PURSE_UDB_WALLET_SCRIPTS`;
every session ends by locking an output of the script's ticket purchase
and listing every account's locked outpoints, so each script reports a
locked output of the stake tree whatever the seed, which both the live
test and `wallet_lock_vectors_report_the_stake_tree` check), and a frozen
set of 8 of them (`wallet_lock_genvectors.txt`, replayed by
`replay_wallet_lock_vectors`); and the Phase 0 corpus script
`19-wallet-lock` (55 operations), run whole against Go by
`go_corpus_scripts_match_go`. The Go runner's own tests,
`TestWalletOpenOptionsAndLockOps`, `TestRecordingBackend` and
`TestLockedOutpointAmountRoundTrip` (`ops_wallet_lock_test.go`), check
the options, the log capture, the backend and the amount conversion
without the Rust side.

## Addendum, 2026-11-30 — Signing

Brief Phase 4's signing slice (slice P8 of
[PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md); `purse-wallet`'s `sign.rs`, `secrets.rs` and `message.rs`) adds five
operations to the wallet session (`tools/oracle/cmd/oprunner/ops_wallet_sign.go`;
the Rust runner's `crates/purse-udb/tests/support/runner/signops.rs`), each
one call of the copied wallet package (`wallet/wallet.go:1975-2063`,
`:4773-4948`):

- **`wallet.sign_transaction`** `{tx, hash_type?, prev_scripts?, keys?,
  redeem_scripts?, label?}`: `Wallet.SignTransaction` over a copy of the
  transaction the label `tx` names (`tx.build`, `tx.raw`, or an earlier
  `sign_transaction`'s `label`). `hash_type` is a byte, `SigHashAll` (1) by
  default, any value passed through. `prev_scripts` is the
  `additionalPrevScripts` map: `{outpoint, script}` (hex) or `{outpoint,
  pay}`, `pay` an address reference that resolves without the wallet (an
  encoded address, `ref` or `p2sh`; a derived one is a script fault), keyed
  by the outpoint's hash, index and tree as Go's map is. `keys` is the
  `additionalKeysByAddress` map, built as dcrwallet's `signrawtransaction`
  builds it (`internal/rpc/jsonrpc/methods.go:5031-5068`): each entry a WIF
  string, decoded for the wallet's network (`dcrutil.DecodeWIF`), or
  `{key, scheme}`, encoded (`dcrutil.NewWIF`), then keyed by the encoding of
  its public key address for its signature type and by that address's
  pubkey-hash form; a decoding or encoding error is the operation's result.
  Absent, the map is nil; an empty list gives an empty map, which Go treats
  as nil. `redeem_scripts` (hex) is `p2shRedeemScriptsByAddress`, keyed by
  each script's P2SH address, as `signrawtransaction` keys it. The result is
  `{tx, hash, errors, fatal, keys?}`: the transaction as the call left it
  (Go changes it in place, also when it fails), its hash, the per-input
  `SignatureError`s in Go's order as `{input, kind, text}`, and the call's
  own error (`null` when none), since Go returns both; `keys` lists each key
  argument's WIF encoding, in order. With `label`, the signed transaction is
  recorded under it as `tx.build` records a transaction (the injected clock
  as its received time), for a later signing or, after the session, the
  store.
- **`wallet.create_signature`** `{tx, index, addr, hash_type?, prev_script |
  prev_pay}`: `Wallet.CreateSignature` of input `index` (any uint32; nothing
  checks it against the inputs, as in Go) by `addr`'s key, over the hex
  script or the payment script of the address `prev_pay`; the result is
  `{sig, pubkey}`.
- **`wallet.sign_hashes`** `{hashes, addr}`: `Wallet.SignHashes`, each hash
  hex of any length (spec 24 quirk Q-31); `{sigs, pubkey}`.
- **`wallet.sign_message`** `{msg, addr}`: `Wallet.SignMessage`; the compact
  signature as hex (the JSON-RPC reply's base64 is Phase 7's).
- **`wallet.verify_message`** `{msg, sig, addr}`: the package function
  `VerifyMessage` with the script's network; a boolean.

**Addresses in the session.** The runner's `Manager` is closed during a
session, so a derived address `{acct, branch, index}` resolves through the
session's wallet: `Wallet.AccountXpub` (the account's extended public key
under the operation `wallet.AccountXpub`), then its branch and index
children, as `AccountBranchExtendedPubKey` and `Child` derive them outside
a session; an account the wallet does not hold is the operation's result
(`<op> addr: AccountXpub: wallet.AccountXpub: item does not exist: no
account 7`). `AccountXpub` draws nothing: `Open` has loaded every account.

**Draws.** Signing is RFC 6979 deterministic: none of the five calls
draws or reads the clock on either side (`purse-wallet`'s
`signing_draws_nothing` and `message_signing_draws_nothing`), and
`check_wallet_draws` holds every count of the signing sessions equal.
`sign_transaction`'s `label` reads the injected clock for the received
time it records, which no result of a session shows.

**Divergences**, each kept out of the corpus and run by a test that shows
Go's record beside dcr-purse's, every other record of its script equal
(`crates/purse-udb/tests/wallet_sign.rs`): QK-0201, the supplied WIFs Go
prints in the missing-key error, redacted
(`missing_supplied_key_redacts_the_wifs_go_prints`); QK-0493, a previous
output index past the outputs of a stored transaction, where Go panics
(`previous_output_past_the_outputs_is_an_error_where_go_panics`);
`CreateSignature` past the inputs under `SigHashAnyOneCanPay`, where Go
panics (spec 08 §13 item 11,
`create_signature_past_the_inputs_with_anyonecanpay_is_invalid_where_go_panics`);
and QK-0682 in the four signing calls, a zero key the address manager holds,
with which Go signs (`SignTransaction` then also returns Go's fatal check
failure, which dcr-purse's does not; `a_zero_key_is_refused_where_go_signs`).
PARITY.md, `purse-wallet` signing, items (1) to (3) and (6).

**Tests.** The signing scripts `crates/purse-udb/tests/data/signscripts`:
`01-sign-simnet` to `04-sign-mainnet`, the same operations on the four
networks (152 operations, 153 on mainnet, 115 of them signing operations,
116 on mainnet: P2PKH, P2PK, P2SH multisig from the store and supplied, a
partial multisig completed by a supplied key, every hash type and two
invalid ones, a locked wallet, an account with its own passphrase, imported
keys locked and unlocked, missing previous transactions, `SigHashSingle`
past the outputs over failing scripts (two failing with different texts,
the last one fatal), supplied keys of all three
signature types, malformed, wrong-checksum and other-network WIFs, the
README key of `cmd/treasurykey` with types 0 and 2, `CreateSignature` with
every hash type and past the inputs, `SignHashes` over hash lengths 0 to
64, and `VerifyMessage` over valid, foreign and malformed signatures,
all nine `RecoverCompact` texts included), and `05-sign-watching` (24
operations on a watching-only wallet, supplied keys signing for it). They
run against Go in `signing_scripts_match_go`, every record, checkpoint
export and final export equal, and are frozen in
`tests/data/wallet_sign_vectors.txt` (633 records), replayed by
`replay_signing_vectors`; `supported_operations_are_gos_and_all_exercised`
(`crates/purse-udb/tests/oracle.rs`) counts them with the hand-written
corpus. The verify operations check signatures a run of
the oracle's `wallet.sign_message` produced when the scripts were written;
both sides reproduce them. The Go runner's own test,
`TestKeyWIFsKeyedAsSignRawTransaction` (`ops_wallet_sign_test.go`), checks
the key map's keys and a wrong-network WIF's text without the Rust side.
The Phase 0 corpus gains `20-wallet-sign` (31 operations, every signing
operation; `crates/purse-export-check/tests/data/opscripts`), so that the
corpus still runs the whole vocabulary (`corpus_covers_the_vocabulary`);
the Rust runner takes it whole, so `go_corpus_scripts_match_go` runs 15 of
the 20 scripts whole, 653 records equal. It is not one of the six frozen vectors; the
signing scripts above are frozen in `purse-udb`.

## Addendum, 2026-11-30 — The wallet's input selection

Brief Phase 4's slice P5 ([PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md):
the selection wrappers, `crates/purse-wallet/src/select.rs`) adds two
session operations, each one call on the wallet copy
(`tools/oracle/cmd/oprunner/ops_wallet_select.go`; the Rust runner's
`crates/purse-udb/tests/support/runner/walletops.rs`):

- **`wallet.select_inputs`** {target, account, minconf, rand?}:
  `Wallet.SelectInputs` (`wallet/utxos.go:20-52`), the store's input
  source made under the outpoint lock set's mutex with no ignore function
  (QK-0205). Its record is `{selection~r}`, the `InputDetail` as one
  selection of `store.select_inputs` writes it: `{amount, inputs}`, each
  input `{outpoint, value, script, redeemsize}`. A total short of the
  target is not an error in Go, so `amount` shows it; an account above
  the last one other than the imported account is Go's `NotExist`
  (`wallet.SelectInputs: item does not exist: account not found`).
- **`wallet.reserve_outputs_for_amount`** {account, amount, minconf,
  rand?}: `Wallet.ReserveOutputsForAmount` (`wallet/createtx.go:1670-1701`,
  which runs `findEligibleOutputsAmount`, `:1827-1987`, with no minimum
  amount and no count). Its record is `{inputs~r}`, Go's `[]Input` in
  Go's order, each `{outpoint, value, version, pkscript}`. What it
  returns stays in the outpoint lock set, as Go leaves it for the caller
  to unlock, so `wallet.locked_outpoint` and `wallet.locked_outpoints`
  show it; an amount the eligible outputs do not reach is Go's bare
  `InsufficientBalance` (`insufficient balance`), with nothing locked.

`minconf` is an `int32`, `target` and `amount` any `int64` (Go's
`dcrutil.Amount`): 0, negative (QK-0799) and out-of-reach values are
valid. `findEligibleOutputs` and `reserveOutputs` have no operation: the
wallet package reaches the first only through `compressWallet`
(`Consolidate`, which needs a network backend and signs) and the second
only when a ticket purchase meets `InsufficientBalance`
(`wallet/createtx.go:1336-1347`); `purse-wallet`'s tests hold them to a
model of Go's rules.

**Draws.** Both draw from the seeded stream, as the random store
operations do: `SelectInputs` through the store's input source
(`randomUTXO`'s 33 bytes and `IntN` per try, `rand.ShuffleSlice` of the
remaining keys; `wallet/udb/txmined.go:2358-2422`, `:3169`), and
`ReserveOutputsForAmount` through `RandomUTXO`'s tries while the amount
is not 0 and `minconf` above 0 (up to half the unspent count) and the
scan's `rand.ShuffleSlice` of every unspent output
(`wallet/createtx.go:1908-1957`). Each takes the optional `rand` key of
the random store operations (addendum of 2026-11-24): the stream restarts
under it right before the call, so the record follows from the key and
the store alone. In the Rust runner both draw from that stream (dcrd's
generator keyed by `rand`, every byte added to `drawn`), are listed in
`RANDOM_OPS` (`crates/purse-udb/tests/support/compare.rs`), and so are
compared exactly, `~r` values and `drawn` included; `check_wallet_draws`
compares their counts too and holds. Without `rand` an operation
continues the stream where it stands; the Rust runner accepts that only
while the stream still stands where Go's does: right after another
random operation, with nothing drawn since, across any number of the
session operations that draw nothing in Go (the configuration, lock state
and outpoint-lock operations, `walletops::keeps_stream`). `wallet.open`
and `wallet.close` draw from the address manager's stream, so a selection
after either without `rand` is a script fault there, as one after any
`mgr.` or `rt.` operation already was. No other rule changes.
*(2026-11-30, later, with the address buffers' addenda below: the Rust
runner feeds the address manager and the wallet session Go's stream, one
stream for every draw (the Draws addendum's dated note), so a selection
without `rand` continues that stream where it stands after any
operation, as Go's does, and is never a script fault for its place;
`walletops::keeps_stream` and its list are gone. The selections still
take the stream, draw from it with every byte added to `drawn`, and put
it back, and `check_wallet_draws` compares their counts exactly.)*

**Tests.** Hand-written scripts `65-wallet-select` to
`68-wallet-select-mainnet` (`crates/purse-udb/tests/data/opscripts`: the
same 130 operations on simnet, regnet, testnet3 and mainnet, each
network's maturities reached with `store.extend_main_chain`'s `count`):
two BIP0044 accounts and an imported multisig script; a coinbase at each
side of the coinbase maturity boundary at the first session and one at
the tip; a regular transaction with P2PKH outputs to recorded and
unrecorded addresses, a zero-value output, a foreign P2PKH output, P2SH,
P2PK, bare multisig and null data outputs; tickets with their change, a
vote paying account 1 and the imported script under the stake tag, a
revocation paying a recorded internal address of account 0, an unmined
transaction spending a credited output; five sessions (at the first tip,
one block on, one block short of the coinbase maturity of the vote, the
revocation and the tip's coinbase, at it, and one block past it), in
which account 0's every eligible output is reserved at the first, third,
fourth and fifth (so the revocation's output is left out, left out, taken
and taken), with selections and reservations of 0, -1, small, exact and
one-atom-short amounts, the wallet's accounts, the imported account and
accounts that do not exist, `minconf` 0, 1, 2 and 1000, locked and
unlocked outpoints, and selections continuing the stream. They run
against Go (`hand_written_scripts_match_go`) and are frozen with the
corpus (`addrmgr_opvectors.txt` and their final exports). The Phase 0
corpus gains `21-wallet-select` (the simnet script up to the end of its
first session, with a seed and stream key apart from script 65's, 95
operations; `crates/purse-export-check/tests/data/opscripts`; written as
script 20 beside the signing addendum's, it shares `20-wallet-sign`'s
seed and stream key), run whole
by `go_corpus_scripts_match_go` and with no frozen vector of its own, so
that the corpus still runs every operation of the vocabulary; that test
now runs 16 of the 21 scripts whole, 748 records and every checkpoint and
final export equal (15 of 20 and 653 before), with the 69 records before
the refusals unchanged. Generated
scripts (`crates/purse-udb/tests/support/walletgen.rs`,
`generate_wallet_select`; `generated_wallet_select_scripts_match_go`,
`PURSE_UDB_WALLET_SELECT_SCRIPTS`, default 8) build UTXO sets on the four
networks in turn and select at drawn targets; each mines a revocation
paying a recorded address in its first round, lifts its last round's tip
to the revocation's maturity when the drawn count falls short, and
reserves every eligible output of the revocation's account in each
session, and the live test and `wallet_select_vectors_choose_outputs`
check that every script reserves the matured revocation's output at
least once; a fixed set of 8 is frozen
(`wallet_select_genvectors.txt`, replayed by
`replay_wallet_select_vectors`). The Go runner's own
`TestWalletSelectOps` (`ops_wallet_select_test.go`) checks the key
restart, the continuation, the locking and the script faults without the
Rust side.

## Addendum, 2026-11-30 — An account passphrase and the transaction filter in the wallet session

Brief Phase 4 slice P3 (the address buffers, `purse-wallet`'s
`addresses.rs` and `watch.rs`) adds two session operations to both
runners (`tools/oracle/cmd/oprunner/ops_wallet_watch.go`; the Rust
runner's `crates/purse-udb/tests/support/runner/walletops.rs`), and the
Rust runner now runs the session's three issuance operations,
`wallet.new_external_address`, `wallet.new_internal_address` and
`wallet.branch_next_indexes` (the wallet session addendum of
2026-11-19), which it listed as pending.

**`wallet.set_account_passphrase`** `{account, pass}` calls
`Wallet.SetAccountPassphrase` (`wallet/wallet.go:1751-1755`), one
`walletdb.Update` around `Manager.SetAccountPassphrase`; its record is
`null` or Go's error. A success records the passphrase for the export's
`[privcheck]`, an empty one removing it, as `mgr.set_account_passphrase`
does. It is the session operation that draws after `wallet.open`: 32
bytes for the account's passphrase hasher, the 16-byte Argon2id salt and
the seal's 24-byte nonce when it sets a passphrase, the 24-byte nonce of
the seal under the private crypto key when it removes one. The Argon2id
parameters it writes record the processor count; the Rust runner opens
its wallet with the script's `setup.ncpu`
(`Wallet::open_with_num_cpu`), as Go's runner injects it into the wallet
copy, where `purse-wallet`'s `Wallet::open` takes the machine's.

**`wallet.load_active_data_filters`** `{reload?}` (a boolean, default
false) calls `Wallet.LoadActiveDataFilters` (`wallet/wallet.go:1101-1205`)
with the session's network backend. `watchHDAddrs`
(`wallet/wallet.go:891-1065`), which the slice names, is unexported;
`LoadActiveDataFilters` is its exported path at the pin (a first watch,
then the imported account's addresses, every unspent outpoint and every
unspent ticket), and the path dcrwallet takes at startup and on each
reconnect. Its other callers are the chain-notification and
transaction-creation paths of later slices, so the non-first watch
(`firstWatch` false: the rescan point check and the last watched
children) is tested in `purse-wallet` only. The record is the list of
`LoadTxFilter` calls the recording backend took during the call, each
`{reload, addrs, outpoints}` (addresses encoded, outpoints `{hash, index,
tree}`), sorted: by `reload` (false first), then the address strings as
a list, then the outpoints by hash string, index and tree. `watchHDAddrs`
loads its runs of 256 children on goroutines and walks a map of
accounts, so only the multiset of calls repeats. With no backend the
record is `NetworkBackend`'s error (kind `NoPeers`), as dcrwallet's
callers return it; a backend `wallet.open` did not install is a runner
fault. The call's count of addresses and its info lines are not
recorded.

**Draws.** With these, the session's draws after `wallet.open` are
compared too: see the dated note of 2026-11-29 under the addendum on the
wallet's configuration ("Draws").

**Tests.** Hand-written script `69-wallet-account-passphrase` (53
operations, simnet): passphrases set, refused and removed in and out of
a session, an uncached account with its own passphrase loaded after a
reopen (Go draws 32 bytes there; so does dcr-purse), the issuance
operations at and past the gap under the error and wrap policies (each
child at or below the branch's last returned one, so OQ4 (b) changes no
record), and the filter loaded twice, with an imported script, unspent
outputs and a ticket in the store; run against Go by
`hand_written_scripts_match_go` and frozen with the corpus
(`addrmgr_opvectors.txt`). The Phase 0 corpus script
`18-wallet-addresses` runs whole on both sides, with OQ4 (b) stated
(PARITY.md, `purse-wallet`, item (5)). Two tests show Go's result beside
dcr-purse's: `watch_last_loads_the_gap_range_go_skips` (QK-0138,
QK-0248) and `qk0792_ignore_policy_addresses_are_watched_after_a_reopen`
(QK-0792), both in `crates/purse-udb/tests/oracle.rs`. The Phase 0
corpus must run the whole vocabulary (`corpus_covers_the_vocabulary`),
so `19-wallet-lock` gains three operations at the end of its second
session, which has no backend: `wallet.load_active_data_filters` (Go's
`NoPeers` error), `wallet.unlock` and a `wallet.set_account_passphrase`
that succeeds (58 operations).

## Addendum, 2026-11-30 — The address readers, the change address and the branch sync in the wallet session

Brief Phase 4 slice P3 adds six session operations to both runners
(`tools/oracle/cmd/oprunner/ops_wallet_addr.go`; the Rust runner's
`crates/purse-udb/tests/support/runner/walletops.rs`), each a call of
dcrwallet's wallet package in the session, none drawing from the stream:

| Operation | Arguments | Go call | Record |
| --- | --- | --- | --- |
| `wallet.current_address` | account | `Wallet.CurrentAddress` (`wallet/wallet.go:1948-1973`) | `{addr}` |
| `wallet.address_at_idx` | account, branch, child | `Wallet.AddressAtIdx` (`wallet/addresses.go:671-713`) | an address value |
| `wallet.known_address` | addr | `Wallet.KnownAddress` (`wallet/addresses.go:219-252`) | an address value |
| `wallet.imported_addresses` | account (a name) | `Wallet.ImportedAddresses` (`wallet/addresses.go:914-942`) | a list of address values, possibly empty |
| `wallet.new_change_address` | account | `Wallet.NewChangeAddress` (`wallet/addresses.go:815-822`) | an address value |
| `wallet.sync_last_returned_address` | account, branch, child | `Wallet.SyncLastReturnedAddress` (`wallet/addresses.go:842-912`) | `null` |

An address value (Go's runner's `walletAddressValue`) holds `addr`,
`script` (hex) and `scriptversion` from `PaymentScript`, `scriptlen`, and,
as the returned value implements Go's interfaces, `accountname` and
`accountkind` (`bip0044`, `imported` or `importedxpub`; `KnownAddress`),
`pubkey` and `pubkeyhash` (hex; `PubKeyHashAddress`), `path`
`{account, branch, child}` (`BIP0044Address`) and `redeemscript` (hex)
with `redeemversion` (`P2SHAddress`). The issuers' existing record
(`wallet.new_external_address`, `wallet.new_internal_address`:
`{addr, accountname, path}`) is unchanged. `wallet.known_address` takes
the address forms that need no transaction (an encoded address,
`{"ref": label}`, `{"p2sh": hex}`); the session has closed the runner's
`Manager`, so a derived key's reference is a script fault on both sides.
`wallet.new_change_address` and `wallet.sync_last_returned_address`
write address rows through `SyncAccountToAddrIndex`, stamped with the
injected clock; the sync also raises the branch's last returned child
and, with the recording backend, loads the children past the last
watched one (`wallet/addresses.go:893-908`), as an issuance under the
ignore policy loads the next `gapLimit` children when its cursor reaches
a multiple of the gap limit (`wallet/addresses.go:578-599`); neither
record shows those calls, and `wallet.backend_filter_loads` (below)
reports them. `signingAddressAtIdx` and the change sources are
unexported: Go reaches the first through ticket purchase
(`PurchaseTickets`, `purchaseTickets` at `wallet/createtx.go:1522`) and
the second through transaction creation (`NewUnsignedTransaction` at
`wallet/createtx.go:134`, and the other transaction builders), neither
of them an operation yet. `watchHDAddrs` with `firstWatch` false, which
Go reaches through `ChainSwitch` and the other chain-notification
handlers (`wallet/chainntfns.go:294`, `:424`, `:919`) and through
`publishAndWatch` (`wallet/createtx.go:353`, `:1253`), is not an
operation either; `watchHDAddrs` stays reached through
`wallet.load_active_data_filters` alone (the addendum above).

**`wallet.backend_filter_loads`** `{}` calls nothing in the wallet: its
record is every `LoadTxFilter` call the recording backend took since the
session's `wallet.open` or the previous `wallet.backend_filter_loads`,
whichever operation made it, in `wallet.load_active_data_filters`'
record order and shape, and those calls are then reported. It shows the
loads of the ignore policy and of the sync, which the issuing and
syncing operations make themselves, and it reports again the calls of
any `wallet.load_active_data_filters` in the span. With no backend the
record is `NetworkBackend`'s error (kind `NoPeers`); a backend
`wallet.open` did not install is a runner fault. Go's runner keeps the
count reported in its `recordingBackend`; the Rust runner keeps the
calls reported and takes the multiset difference, since
`ScriptedBackend` returns its records sorted.

**Divergences in the scripts.** OQ4 (b) (PARITY.md, `purse-wallet`,
item (5)) shows wherever an issued child above the branch's last
returned one is read back from the database: an export, an
`AccountProperties`, a filter load or a reopen. The hand-written scripts
below record every such child with `wallet.sync_last_returned_address`
before any of those, so they compare record for record without a
statement. The generated scripts state it in Go's input:
`support::addrgen::go_script_stating_oq4b` inserts, after each issuing
operation whose Rust record holds an address, a
`wallet.sync_last_returned_address` of that child on the account and
branch it came from (account 0 for a change address of the imported
account), which raises Go's last returned child as dcr-purse's write
does and leaves Go's cursor where its issuance put it (the sync sets the
cursor to `child - lastUsed`, which is the cursor the issuance left).
The inserted records must be `null` with nothing drawn, and are taken out
before the comparison. An inserted sync of a child past the last watched
one (an issuance under the ignore policy past the gap) also loads
children into Go's filter, a load dcr-purse's issuance does not repeat;
in a session with the recording backend each inserted sync is therefore
bracketed by two `wallet.backend_filter_loads`: the calls the first
reports are added to the script's next `wallet.backend_filter_loads`
record in the session (and dropped with the backend at `wallet.close`),
and those the second reports, the sync's own, each checked to load
addresses only, are dropped (`support::addrgen::without_inserted`). OQ6 (b) (item (6)) shows only after a sync whose
write fails, a child of 2^31 or more: the generated scripts end the
session after one and the hand-written scripts close it right after
theirs, and `failed_sync_moves_only_gos_cursor` shows Go's moved cursor
beside dcr-purse's. QK-0270's panic is matched by dcr-purse's `Policy`
error (`check_record`). `watch_last` is not set in either; QK-0800 keeps
the filter loads away from a gap limit of 0.

**Tests.** Hand-written scripts `70-wallet-address-readers` and its
regnet, testnet3 and mainnet copies `71` to `73` (87 operations each;
90 since three `wallet.backend_filter_loads` were added, after the
ignore and wrap issuances, after the first syncs and after the filter
load and the sync past the watched range):
imported keys, a script, an imported xpub account and a voting account;
two sessions, the first at gap limit 4 with the recording backend (the
readers with every refusal, issuance under each policy past the gap,
change addresses of a BIP0044, the imported, the voting, an imported xpub
and a missing account, syncs up past the watched range, down, of a branch
with no used address and refused, a checkpoint and a filter load), the
second at gap limit 0 with no backend (QK-0270's panic, the error and
wrap policies). Run against Go by `hand_written_scripts_match_go` and
frozen with the corpus (`addrmgr_opvectors.txt`, 68 scripts, 6190
result lines, 6202 with the three `wallet.backend_filter_loads` of each
of the four scripts, and the `opvectors/` exports, which those leave
unchanged). Generated scripts
(`support::addrgen`, `generated_wallet_address_scripts_match_go`,
`PURSE_UDB_WALLET_ADDR_SCRIPTS`, default 8; every fifth a watching-only
wallet, the network forced by the id) as described above; they have no
frozen set. The Phase 0 corpus script `19-wallet-lock` gains six
operations at the end of its second session, one of each (64
operations), its change address recorded as returned by the sync after
it, so that `corpus_covers_the_vocabulary` holds;
`go_corpus_scripts_match_go` then runs 17 of the 19 scripts whole, 761
records. With `wallet.backend_filter_loads`, `19-wallet-lock` gains one
more, after its `wallet.load_active_data_filters` in the session with no
backend (Go's `NoPeers` error; 65 operations), and the corpus run counts
762 records.
*(2026-11-30, later, with the signing and input selection addenda above,
whose selection scripts `65` to `68` come before these:
`addrmgr_opvectors.txt` holds 72 scripts and 6722 result lines; and
with `20-wallet-sign` and `21-wallet-select` in the corpus,
`go_corpus_scripts_match_go` runs 19 of the 21 scripts whole, 888
records, with the 16 records before `12-policies`' refused operation.)*

## Addendum, 2026-11-30 — The wallet's unmined record path

Brief Phase 4's slice P4 (OQ2 (a) of
[PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md): `purse-wallet`'s
`unmined.rs` and `notify.rs`) adds one session operation to both runners
(`tools/oracle/cmd/oprunner/ops_wallet_unmined.go`; the Rust runner's
`crates/purse-udb/tests/support/runner/walletops.rs`):

- **`wallet.add_transaction`** {tx}: `Wallet.AddTransaction`
  (`wallet/chainntfns.go:318-436`) on the wallet copy with the labelled
  transaction (`tx.build`, `tx.raw`, or a `wallet.sign_transaction`
  label) and a nil block hash, so the header-less branch of
  `processTransactionRecord` (`:438-676`) runs: `InsertMemPoolTx`, the
  lock set removals, the multisig signature scripts' imports with their
  filter loads, `SpendMultisigOut`, `AddCredit` and `AddTicketCommitment`
  with `markUsedAddress`, `AddMultisigOut`, `RedeemTicketCommitments`, the
  unmined transaction notification, and after the commit `watchHDAddrs`
  (not a first watch) and the outpoints' filter load. The Rust runner
  calls `Wallet::add_transaction_received` with the injected clock, the
  time Go's copy reads through `seam.Now()`, so the record's received
  time is the same on both sides and the exports compare unmasked.

Its record is the list of `LoadTxFilter` calls the recording backend took
during the call, in the order and shape of
`wallet.load_active_data_filters`' record (the addendum on the account
passphrase and the transaction filter), or the empty list when the
session has no backend, where Go's `AddTransaction` makes no call. A
failing call's record is its error. The calls it made before failing (an
imported script's load, which outlives the rolled-back transaction,
QK-0802) and the calls of every successful one are reported again by the
next `wallet.backend_filter_loads`, as that operation reports
`wallet.load_active_data_filters`' calls. A transaction label the runner
does not hold is a script fault on both sides. A transaction whose input
names a negative tree, which `AddTransaction` refuses when it serializes
the record, cannot be labelled (`tx.build` and `tx.raw` make the same
record and fail first), so that refusal is tested in `purse-wallet` only
(`an_unserializable_transaction_is_refused`).

`watchHDAddrs` returns at once while the store's rescan point is behind
the main chain tip (`wallet/wallet.go:892-900`); a script that wants its
loads compared marks the tip processed first
(`store.update_processed_txs_block_marker`), as scripts `74` to `77` do
and `78` does not.

**Notifications.** Go's runner registers no client with the wallet's
notification server, so `notifyUnminedTransaction` returns before it
reads anything (`wallet/notifications.go:235-238`) and no record can
carry what Go would send. The Rust runner installs a `RecordingSink` at
`wallet.open` and, after each `wallet.add_transaction`, holds what it
received to Go's control flow, read from what Go reads before the
notification: at most one notification, of the call's transaction, sent
exactly when `processTransactionRecord` reaches its end
(`wallet/chainntfns.go:658-664`). A call that succeeds sends none for an
unmined treasury spend (`:334-338`), an orphan vote, whose voted block is
not the main chain tip (`:351-359`), and a transaction recorded mined
(`InsertMemPoolTx`'s `Exist`, `:450-455`), whatever the store held
before (an orphan vote or a treasury spend the store already holds
unmined sends none), and one for anything else, a transaction already
unmined included (QK-0219). A call that fails before the notification
sends none, the update rolled back; one that fails after it (the commit,
or `watchHDAddrs`, `:423-427`) has sent one, and the runner tells it by
the update having committed a transaction newly held unmined. The
runner's calls cannot fail after the commit (a background context, a
recording backend whose loads succeed); `purse-wallet`'s
`a_failure_after_the_commit_has_notified` reaches that case with a
cancelled context. No runner operation publishes, so Go's recently
published set (`:327-332`) is empty. A breach is a runner fault. The
notifications are compared with Go's with the notification server, in
Phase 5.

**Draws.** The path draws where an imported script is sealed: each
multisig signature script whose script the wallet does not hold and one
of whose keys it does is imported by `Manager.ImportScript`, which seals
the script's hash under the public crypto key
(`wallet/udb/addressmanager.go:1367`), a 24-byte nonce, also when the
transaction then rolls back. Nothing else on the path draws:
`wallet.open` has cached every account whose load would draw a hasher
key. `check_wallet_draws` compares every count, and dcr-purse's equal
Go's in every script below.

**Tests.** Hand-written scripts `74-wallet-unmined` to
`77-wallet-unmined-mainnet` (the same 160 operations on simnet, regnet,
testnet3 and mainnet, each network's seed and coin type; two BIP0044
accounts, two imported keys and their 2-of-2 multisig script, a 1-of-2
multisig script of two foreign keys, an imported xpub account and an
imported voting account): one session at
gap limit 5 with the recording backend and a first watch, one with no
backend, and one past a new tip; an unmined transaction paying every account kind, a change
address, the imported keys and script, a bare multisig of both imported
keys (QK-0801), stake-tagged outputs, a zero-value and a null-data output,
a foreign output, and a child recorded only through an earlier output's
sync and one never recorded (QK-0803); the same transaction again
(QK-0219) and a mined one (`Exist`, nothing done); locked and unlocked
foreign inputs, among them one with a foreign multisig signature script;
owned outputs spent unsigned and on the wrong tree (`ScriptFailure`, the
lock kept) and then signed with `wallet.sign_transaction` (the lock
removed), the multisig output that is a credit and the one an unmined
transaction recorded spent (`SpendMultisigOut`), and a mined one with
no credit spent by a transaction's second input, whose index the
multisig output keeps (`wallet/chainntfns.go:528-530`); a payment to the
P2SH address of the imported script of foreign keys (credited to the
imported account, and no multisig output, `store.get_multisig_output`
answering `NotExist`: Go adds one only for a script with a key the
address manager knows, `:610-634`); multisig signature
scripts importing their scripts (an imported key's, a BIP0044 key's that
marks its address used), a foreign one left alone and the imported 2-of-2
kept; a double spend of an unmined transaction's input (`DoubleSpend`,
the lock kept); QK-0802's rolled-back transaction (a multisig output a
mined transaction spent); tickets committing to the wallet's addresses,
to an imported key and to an imported xpub account, and one paying the
imported 2-of-2 in its stake-tagged outputs (`StakeSubScriptType` makes
them P2SH again for `AddMultisigOut`, `wallet/chainntfns.go:549-552`;
both read back as multisig outputs of the stake tree); a vote on the tip,
an orphan vote, a revocation (their inputs kept locked) and an unmined
treasury spend; the treasury spend again once `store.insert_mem_pool_tx`
has recorded it unmined, and the vote again past a new tip, an orphan
the store holds unmined (both dropped, nothing notified); with the lock set, the branch cursors, the known
addresses, the backend's loads, two checkpoints, and the store's
unmined hashes, details, multisig outputs and balances read around them.
`78-wallet-unmined-watching` (32 operations) runs on a watching-only
wallet with the rescan point behind the tip: an imported public key and
script, credits, multisig signature scripts importing a BIP0044 key's
and the imported key's scripts, an owned output spent unsigned (refused;
`wallet.sign_transaction` cannot sign it) and one signed with a supplied
key. They run against Go by `hand_written_scripts_match_go` and are
frozen with the corpus (`addrmgr_opvectors.txt`: 77 scripts and 7394
result lines, and their final and checkpoint exports under
`opvectors/`). The Phase 0 corpus script `21-wallet-select` gains a
transaction built before its session and, at the session's end, a locked
input, the transaction recorded twice and the lock read (100 operations),
so that `corpus_covers_the_vocabulary` holds; `go_corpus_scripts_match_go`
then runs 19 of the 21 scripts whole, 893 records, with the 16 records
before `12-policies`' refused operation. Generated scripts
(`crates/purse-udb/tests/support/unminedgen.rs`,
`generated_wallet_unmined_scripts_match_go`,
`PURSE_UDB_WALLET_UNMINED_SCRIPTS`, default 8; the four networks in
turn, every fifth a watching-only wallet) draw transactions over foreign,
mined and earlier unmined outpoints and four mined multisig outputs the
store tracks with no credit (spent through a multisig signature script
of the imported 2-of-2 at whichever input position the draw gives it,
and in every script once at an input past the first), with drawn locks,
signatures, multisig signature scripts, outputs (stake-tagged P2SH and
P2SH of an imported multisig script of foreign keys among them) and
repeats, with and without the backend and the first watch, and read the
tracked multisig outputs and every P2SH output's after the session; the
test requires, across eight scripts or more, a multisig output read back
spent by an input other than the first and an output of the imported
foreign script credited with no multisig output. They have no frozen
set. The Go runner's
own `TestWalletAddTransaction` (`ops_wallet_unmined_test.go`) checks the
record, the lock removal, the repeat, the mined transaction, the session
without a backend and the script faults without the Rust side.

## Addendum, 2026-12-01 — The wallet's transaction creation and sends

Brief Phase 4's slice P6 (`purse-wallet`'s `createtx.rs`; spec 10 §4.7 to
§4.10) adds six session operations to both runners, each one call on the
wallet copy, and two that read or script the recording backend
(`tools/oracle/cmd/oprunner/ops_wallet_send.go`; the Rust runner's
`crates/purse-udb/tests/support/runner/sendops.rs`):

- **`wallet.send_outputs`** and **`wallet.send_outputs_to_treasury`**
  {outputs, account, change_account?, minconf, rand?, label?}:
  `Wallet.SendOutputs` and `SendOutputsToTreasury`
  (`wallet/wallet.go:4572-4643`: `CheckOutput` of every output, then
  `authorTx`, `recordAuthoredTx` and `publishAndWatch`,
  `wallet/createtx.go:388-502`, `:510-540`, `:331-365`), `change_account`
  defaulting to `account`. Each output is `{value, pay | script,
  version?}`: any `int64` value (`CheckOutput` judges it), the payment
  script of an address reference resolved in the session (a derived
  address through `Wallet.AccountXpub`, as the signing addendum's) or a
  hex script, and a script version (0 by default). The record is `{hash,
  published, loads}`: the hash the call returns, the recording backend's
  `PublishTransactions` calls during the call (each the list of its
  transactions' hex) and its `LoadTxFilter` calls in
  `wallet.load_active_data_filters`' order and shape; both lists are
  empty with no backend. A failing call's record is its error; a publish
  it made before failing is reported by the next `wallet.backend_published`.
  With `label`, the published transaction is recorded under it as
  `tx.build` records one (the injected clock as its received time).
- **`wallet.new_unsigned_transaction`** {outputs, relay_fee, account,
  minconf, algo?, change?, change_script?, change_version?, change_addr?,
  rand?, label?}: `Wallet.NewUnsignedTransaction`
  (`wallet/createtx.go:82-161`) with no input source (the wallet's,
  asked as `algo` says: `default` or `all`) and the change source
  `change` names: `default`, the wallet's (nil in Go), `script`, a script
  change source of `change_script` and `change_version`, or `address`, one
  of the payment script of the address `change_addr`, as dcrwallet's RPC
  servers build `scriptChangeSource`
  (`internal/rpc/jsonrpc/methods.go:5220-5231`). The record is `{tx, hash,
  changeindex, totalinput, prevscripts, estimatedsize}`, the
  `AuthoredTx`'s fields. With `label`, the unsigned transaction is
  recorded under it, for `wallet.sign_transaction` and
  `wallet.publish_transaction`.
- **`wallet.publish_transaction`** {tx}: `Wallet.PublishTransaction`
  (`wallet/wallet.go:5108-5167`) with the labelled transaction and the
  session's backend; `{hash, published, loads}` as the sends'. With no
  backend the record is `NetworkBackend`'s error (kind `NoPeers`), as
  dcrwallet's callers return it before calling.
- **`wallet.abandon_transaction`** {hash} and **`wallet.set_published`**
  {hash, published}: `Wallet.AbandonTransaction` (`:5073-5092`) and
  `SetPublished` (`:5636-5649`), the hash given as 64 hex digits or as a
  transaction label.
- **`wallet.backend_published`** {}: calls nothing in the wallet; every
  `PublishTransactions` call the recording backend took since the
  session's `wallet.open` or the previous report, failed ones included.
- **`wallet.backend_fail_publish`** {kind?, text}: calls nothing in the
  wallet; queues `errors.E(kind, text)` (a Go kind name, `Other` by
  default) as the result of a later `PublishTransactions` call, which
  records the call and returns the error, failures answered in the order
  queued (`purse-wallet`'s `ScriptedBackend::script_publish`). The
  recording backend of the addendum on the wallet's configuration gains
  the queue and the report's mark; with nothing queued it answers as
  before.

The slice also widens one operation of the address readers' addendum:
**`wallet.known_address`**'s `addr` may be a derived reference of exactly
{acct, branch, index}, which both runners resolve to the address
`Wallet.AddressAtIdx` returns (`wallet/addresses.go:671-713`: the branch
key of the wallet's address buffers, no database read; Go's
`walletArgAddress` in `ops_wallet_addr.go`, the Rust runner's
`wallet.known_address` arm in `walletops.rs`), its error the operation's
result. Before, a derived reference was a script fault in the wallet
session (no operation transaction to resolve it in); the other address
forms are unchanged. It lets a script ask whether a child's address row
exists without knowing the encoded address (OQ4 (b) below).

The two backend operations answer `NoPeers` with no backend, as
`wallet.backend_filter_loads` does. An unknown `algo` or `change`, a
change argument without its `change` value, an output with both or
neither of `pay` and `script`, an unknown kind, a label already used and
a transaction label the runner does not hold are script faults on both
sides.

**Draws.** The three authoring operations draw from the seeded stream:
the store's input source (`RandomUTXO` and `ShuffleSlice`), then, for
`wallet.send_outputs` with a change output, `RandomizeChangePosition`'s
`Int32N` (`wallet/txauthor/author.go:168-181`, the copy's `rand` import).
Each takes the optional `rand` key of the random store operations: the
stream restarts under it right before the call. They are in `RANDOM_OPS`
(`crates/purse-udb/tests/support/compare.rs`), so their records and
`drawn` are compared exactly, and `check_wallet_draws` compares every
count. Signing, the change sources, the record path, the publish and the
two backend operations draw nothing; `CheckOutput`'s refusals draw
nothing, which the records show.

**OQ4 (b) in the scripts.** `NewUnsignedTransaction` with the wallet's
change source writes the change child's address rows in a write
transaction of its own (`changeSourceUpdates.UpdateDB`), which raises the
branch's last returned child in dcr-purse and not in Go (OQ4 (b);
PARITY.md, `purse-wallet`, item (5)). A send's change rows are written in
the record's transaction, whose `processTransactionRecord` marks the
change address used on both sides, so sends are unaffected. The
hand-written scripts state the difference in their input: each
`NewUnsignedTransaction` with the wallet's change source is preceded by a
`wallet.branch_next_indexes` and, when it took a change address, followed
by a `wallet.sync_last_returned_address` of that child, which raises Go's
last returned child as dcr-purse's write does (the child read from a run
of the oracle of the script without the syncs). Every record and export
is then equal; without them the exports differ in account 0's last
returned internal child, and the cursor rebuilt at the next `wallet.open`
with it. The generated scripts use only the script and address change
sources.

The sync writes everything the call's own write does (Go's
`SyncLastReturnedAddress`, `wallet/addresses.go:845-890`, runs
`SyncAccountToAddrIndex` and `MarkReturnedChildIndex`; Go's
`accountBranchChildUpdates.UpdateDB`, `:468-502`, the first alone), so
the call's write has to be read before it. Between the call and the
sync, each script asks `wallet.known_address` of the change child and of
the next child, by derived reference. Go's write adds a row only for a
child past the rows already recorded (`syncAccountToAddrIndex`,
`wallet/udb/addressmanager.go:1985-2050`), and once a branch has a used
address `markUsedAddress` has recorded its rows to the last used child
plus the gap limit (`wallet/addresses.go:715-746`), past which the error
gap policy takes no child (`:572-576`); so only a branch with no used
address can show the write. The fifth session's
`NewUnsignedTransaction` from account 3, whose internal branch has no
used address and no row, does: child 0's row exists after the call and child 1's does not, on
both sides, and a port that skipped the write fails there. The
last-returned half of dcr-purse's write is not asked of Go, which never
writes it; `new_unsigned_transaction_records_and_locks_nothing_but_the_change_row`
in `purse-wallet`'s `tests/createtx.rs` checks it.

**Notifications.** The Rust runner empties its `RecordingSink` after each
operation of this addendum, so that `wallet.add_transaction`'s check sees
its own call's notifications only, and holds a successful send to Go's
control flow: exactly one unmined transaction notification, of the sent
transaction, and a successful abandon to one removed transaction
notification of its hash. A breach is a runner fault. Go's runner has no
notification client; the notifications are compared in Phase 5.

**Tests.** Hand-written scripts `79-wallet-send` to
`82-wallet-send-mainnet` (`crates/purse-udb/tests/data/opscripts`: the
same 321 operations on simnet, regnet, testnet3 and mainnet, each
network's seed and coin type): five BIP0044 accounts, an imported key, an
imported xpub account and an imported voting account; mined credits of
each, unmined credits eligible at no confirmations only; five sessions
(the recording backend at relay fee 10,000 atoms per kB, the same with
high fees allowed, no backend, and the recording backend twice more), around which the branch cursors are
read after every failure (risk R2 of the plan). In them: a send refused at
signing while locked (QK-0796); `CheckOutput`'s refusals (negative,
above `MaxAmount`, one atom below the dust limit) and a send at the dust
limit; sends to P2PKH, P2SH and the wallet's own addresses, of one and
three outputs; `minconf` 0 against 1 for an amount only the unmined
credit reaches; an insufficient balance (no change taken); a send with no
change; change to another account, to the imported xpub account, from the
imported account (to account 0), to the voting account (refused) and to an
account that does not exist; the imported xpub account as the source
(refused at signing) and an account that does not exist; the high-fee
guard at four relay fees (at the rates where the change is dust, all of
the remainder goes to the fee); a treasury add (version 3, change last,
no position drawn) and a negative one; two publishes from account 1 refused by
the backend (QK-0804), with a checkpoint between them; `NewUnsignedTransaction`
with the wallet's, a script (versions 0 and 1) and an address change
source, the imported xpub account and a missing account (QK-0261), the
imported account, a relay fee of 0, an insufficient balance, two sweeps
with `algo` all; their signing and publishing, a repeated publish and a
foreign transaction's; eight more with the wallet's change source, until
its error gap policy refuses; a relevant transaction whose publish fails,
after a lock of its input (QK-0805); abandons and publication marks
(QK-0203); in the second session, sends at no confirmations whose record
fails with `DoubleSpend` where the network's selection takes a credit an
unmined transaction spends (simnet, testnet3 and mainnet; QK-0105) and a
high-fee send allowed; in the third, a send recorded and then refused with
`NoPeers` (QK-0204). Before the fourth, an imported 1-of-1 multisig script
of the imported key (`mgr.import_script`) and a mined transaction paying it
and the imported key, neither output recorded as a credit; in the
fourth: treasury sends from account 4 while locked, each refused at
signing after taking a change address, until the treasury change
source's error gap policy refuses the next address (operation 234), the
cursor read after each, then, unlocked, the treasury refusal again and a
`SendOutputs` whose change source wraps to child 0; and
`wallet.publish_transaction` of transactions that only one of
`isRelevantTx`'s branches can make relevant (QK-0214): signed spends of
the two outputs (the P2SH redeem script and a P2PKH input's public key
as the final push), a foreign input whose signature script ends in a
push of the imported script, the same push followed by `OP_1` or a
truncated `OP_PUSHDATA1`, a push of a multisig script the wallet does not
record, a foreign input paying a recorded address, and a P2PK output of
the imported key, then `store.unmined_tx_hashes` after the session. In
the fifth, over a block paying account 2 three outputs and account 3
one: a `NewUnsignedTransaction` from account 3, whose internal branch
has no used address and no row, with the row probes of OQ4 (b) above; then,
with account 2's largest output locked, `NewUnsignedTransaction` with
the wallet's change source, a sweep with `algo` all and one with a
script change source, then the same three with the same stream keys
after `wallet.unlock_outpoint`, so that the selection and the bytes
drawn depend on the lock filter (Go's `ignoreInput` over
`w.lockedOutpoints`, `wallet/createtx.go:87-93` and `:392-439`); a send
with the output locked again, which spends the other two and leaves the
explicit lock in place, a send that the locked output alone could pay,
refused with an insufficient balance, and the same send after the
unlock. `83-wallet-send-watching` (43 operations) runs on a
watching-only wallet: each send refused at signing, `NewUnsignedTransaction`
and a sweep authored, `wallet.sign_transaction` unable to sign, an
unsigned spend published (`PublishTransaction` checks no signature) and
abandoned, a refused publish. They run against Go in
`hand_written_scripts_match_go`, every record, checkpoint and final export
equal, and are frozen with the corpus (`addrmgr_opvectors.txt`: 82
scripts and 8721 result lines, and their final and checkpoint exports
under `opvectors/`). The Phase 0 corpus script `21-wallet-select` gains
thirteen operations at its session's end (a `NewUnsignedTransaction`
with a script change source, a send refused at
signing, a treasury send recorded and then refused with `NoPeers`, the
publishing and backend operations without a backend, an abandon and a
publication mark; 113 operations), so that `corpus_covers_the_vocabulary`
holds; `go_corpus_scripts_match_go` then runs 19 of the 21 scripts whole,
906 records, with the 16 records before `12-policies`' refused operation.
Generated scripts (`crates/purse-udb/tests/support/sendgen.rs`,
`generated_wallet_send_scripts_match_go`, `PURSE_UDB_WALLET_SEND_SCRIPTS`,
default 8; the four networks in turn) import a 1-of-1 multisig script
before the session and build, besides a foreign transaction and a spend,
one whose signature script's final push is that script and one paying a
recorded address from a foreign input, for `wallet.publish_transaction`;
they draw sends, treasury sends and
`NewUnsignedTransaction`s with drawn outputs, accounts, change accounts,
`minconf` and stream keys, queued publish failures, relay fee changes,
publishes, abandons, publication marks and outpoint locks over one or two
sessions; across eight scripts at least one send must succeed, one must
fail at its publish, one of the redeem-script and output-only
transactions must be published, and every drawn operation must run. They have no
frozen set. The Go runner's own `TestWalletSendOps`
(`ops_wallet_send_test.go`) checks the record shapes, the queued failure
and its report, the key's determinism, the script change source, the
abandon and the script faults without the Rust side.

## Addendum, 2026-12-01 — The wallet's multisig and consolidation paths

Brief Phase 4's slice P7 (`purse-wallet`'s `multisig.rs` and
`consolidate.rs`; spec 10 §4.11 and §4.19) adds four session operations
to both runners, each one call on the wallet copy, and one that scripts
the recording backend (`tools/oracle/cmd/oprunner/ops_wallet_multisig.go`;
the Rust runner's `crates/purse-udb/tests/support/runner/msops.rs`). Each
of the four takes the optional `rand` key.

- **`wallet.create_multisig_tx`** {account, amount, pubkeys, nrequired,
  minconf, rand?, label?}: `Wallet.CreateMultisigTx`
  (`wallet/wallet.go:1543-1547`; `txToMultisig` and
  `txToMultisigInternal`, `wallet/createtx.go:544-724`), `nrequired` an
  `int8`, `amount` any `int64`. Each `pubkeys` entry is the hex of a
  serialized public key or a derived reference {acct, branch, index}, the
  child's compressed key read through `Wallet.AccountXpub` (its error the
  operation's result), every entry read before a derived one resolves.
  The record is `{tx, hash, address, script, changeaddr, changeindex,
  fee, published, loads}`: the `CreatedTx`'s transaction and its change
  fields as Go sets them (null, −1 and 0 whatever the transaction holds),
  the P2SH address, the multisig script, and the backend's records during
  the call, as the sends' records carry them. A failing call's record is
  its error; the publish and the filter load it made before failing are
  reported by the next `wallet.backend_published` and
  `wallet.backend_filter_loads`. With `label`, the transaction is recorded
  under it; a call that fails after handing its transaction to
  `PublishTransactions` (the publish refused, or a step after it) records
  the transaction it handed there under the label all the same, so that a
  script can give it to `wallet.add_transaction`.
- **`wallet.consolidate`** {inputs, account, address?, rand?, label?}:
  `Wallet.Consolidate` (`wallet/wallet.go:1539-1541`; `compressWallet`
  and `compressWalletInternal`, `wallet/createtx.go:769-920`), `inputs`
  Go's `int` (any `int64`), `address` resolved in the session (absent:
  nil, a change address of the account). The record is `{hash,
  published, loads}`, as the sends'. With `label`, the published
  transaction is recorded under it.
- **`wallet.fetch_p2sh_multisig_output`** {outpoint, rand?}:
  `Wallet.FetchP2SHMultiSigOutput` (`wallet/multisig.go:19-74`). The
  record is `{outpoint, amount, block {hash, height}, address,
  redeemscript, m, n, redeemer}`, `redeemer` null unless the output is
  spent, then `{hash, index}`.
- **`wallet.prepare_redeem_multisig_out_tx_output`** {tx, amount, pay |
  script, rand?, label?}: `Wallet.PrepareRedeemMultiSigOutTxOutput`
  (`wallet/multisig.go:76-101`) on a copy of the labelled transaction,
  with a `P2SHMultiSigOutput` whose `OutputAmount` is `amount` (the one
  field the function reads) and the payment script of the address `pay`
  (resolved in the session) or the hex `script`. The record is `{tx}`,
  the copy after the call; with `label` the copy is recorded under it,
  for `wallet.sign_transaction`.
- **`wallet.backend_fail_filter_load`** {kind?, text}: calls nothing in
  the wallet; queues `errors.E(kind, text)` as the result of a later
  `LoadTxFilter` call, which records the call and returns the error,
  failures answered in the order queued (`purse-wallet`'s
  `ScriptedBackend::script_load_tx_filter`). `txToMultisig`'s filter load
  of the P2SH address is one of the two steps after its publish a script
  can make fail, and this operation fails it. The other, the multisig
  output's row, fails with no fault injected for a script `AddMultisigOut`
  refuses (a threshold of 0 or more than 16 keys, QK-0807) and otherwise
  only on a store fault. The
  recording backend of the addendum on the wallet's configuration gains
  the queue; with nothing queued it answers as before, and
  `wallet.backend_fail_publish` shares the kind parsing (`queuedFailure`).

With no backend the two paths answer `NoPeers` (`NetworkBackend` is their
first step), as does `wallet.backend_fail_filter_load`. A threshold
outside the `int8` range, a key entry that is neither hex nor a derived
reference, a `prepare_redeem` with both or neither of `pay` and `script`,
an unknown kind, a label already used and a transaction label the runner
does not hold are script faults on both sides.

**Draws.** `wallet.create_multisig_tx` draws in the store's selection
(`findEligibleOutputsAmount`: `RandomUTXO` and `ShuffleSlice`) and then,
when the multisig script is new, in `Manager.ImportScript`, which seals
the script hash under the public crypto key with a 24-byte nonce
(`wallet/udb/addressmanager.go:1367`), also when the transaction then
rolls back. Both come from one stream: the `rand` key restarts Go's
injected stream right before the call, and the Rust runner restarts its
shared stream there and hands the call a source that draws from it, so the
address manager's draw follows the selection's in Go's order. The
operation is in `RANDOM_OPS`: its record and `drawn` are compared
exactly. `compressWallet` reads the unspent outputs in key order and
draws nothing; signing, the change sources, the record, the publish and
the two helpers draw nothing. The record paths read the injected clock
(`insertIntoTxMgr` and `insertMultisigOutIntoTxMgr`, `seam.Now()` in the
copy).

**Notifications.** The Rust runner holds every call of the four
operations to no notification on its sink (QK-0794); Go's runner has no
notification client.

**The divergences in the scripts.** The wallet copy runs Go's code at the
pin; `purse-wallet` departs from it twice (PARITY.md, "`purse-wallet`,
multisig and consolidation", items (1) and (2)). OQ5 (b): a successful
multisig send records its transaction and credits in dcr-purse, while Go
records only the multisig output's row. The hand-written and generated
scripts state it in their input: each multisig send that succeeds is
followed by a `wallet.add_transaction` of its labelled transaction, the
transaction coming back from the network. Go's `processTransactionRecord`
then records what dcr-purse's send recorded (`InsertMemPoolTx` of an
unmined record already held returns at once, and an unmined credit
already held is not added again, so dcr-purse's call changes nothing in
the store), and on both sides `AddTransaction`'s `watchHDAddrs` refreshes
the branch cursors from the used marks; every record and export is then
equal. Without the statement the exports differ in the transaction
record, the unmined credits and input, the used marks and the rows they
write. A statement in Go's input alone does not do: Go's `watchHDAddrs`
would refresh Go's cursors and not dcr-purse's, and a later change address
under the error gap policy shows it (a generated script found this). The
generated scripts read which sends succeed from dcr-purse's runner one
send at a time (`state_oq5b_in_script` in `support/msgen.rs`), since each
statement can change what follows it. OQ7 (c): after a failure past the
publish dcr-purse commits what the write transaction holds and Go rolls
it back. The hand-written scripts run only the case in which Go's
rollback removes nothing that lasts (the script recorded by an earlier
send or imported before the session, the change child's row written by
an earlier used mark), followed by the transaction coming back, both
through a refused filter load and through scripts `AddMultisigOut`
refuses (QK-0807); the case in which it does remove rows is
`a_failure_after_the_multisig_publish_commits_where_go_rolls_back` and
`an_unrecordable_multisig_script_commits_where_go_rolls_back`. One case
of OQ5 (b) is not brought to Go's state by the statement: a multisig send
of 0 atoms, whose 0-atom P2SH output dcr-purse's record credits and Go's
`processTransactionRecord` skips (QK-0797's dated note of 2026-12-01). No
hand-written or generated script sends 0 atoms;
`a_zero_value_multisig_output_is_credited_where_go_never_credits_it` shows
it. *(2026-12-02: no longer so. dcr-purse's record skips an output of no
value, as `processTransactionRecord` does (decided, project owner,
2026-12-02; QK-0797), so the statement brings Go to dcr-purse's state for
every amount, and both kinds of script send 0 atoms.)*

**Memory after a rolled-back call (decision 2).** A failure before or at
either publish rolls back a transaction that wrote address manager rows
(the imported script, the change child's row) and, in dcr-purse,
transaction store records (OQ5 (b)). What memory holds then, on both
sides: the lock set holds none of the call's inputs; the account's
internal cursor stays advanced when the change address was taken
(QK-0796); in dcr-purse the address manager caches nothing read in the
rolled-back transaction (it caches only from committed snapshots); the
recording backend keeps the publish it was handed. The scripts read the
cursor after every refusal, and the next transaction's bytes show it.

**Divergence tests.** In `crates/purse-udb/tests/oracle.rs`, on a simnet
wallet of three mined outputs: `multisig_sends_record_where_go_does_not`
runs a multisig send and then a selection on both sides and prints Go's
export without the statement beside dcr-purse's (every record equal but
the selection, which in Go takes the send's input again, QK-0797), then
runs Go with the statement inserted in its input alone right after the
send and holds every record, the bytes drawn, the checkpoint and the
final export, masked and unmasked, to dcr-purse's; nothing runs between
the send and the statement there, so the refreshed cursors show nowhere.
`a_failure_after_the_multisig_publish_commits_where_go_rolls_back` refuses
the filter load after the publish on a wallet with no internal row, with
a script of two foreign keys: every record is equal but the two
`wallet.known_address` probes (the P2SH address and internal child 0),
which Go answers `NotExist` and dcr-purse with the rows; Go's export
after the call equals its export before it; and once Go's store is given,
after the session, through `mgr.import_script`,
`store.insert_mem_pool_tx`, `store.add_credit`,
`mgr.sync_account_to_addr_index` and `mgr.mark_used`, what dcr-purse
committed, its export equals dcr-purse's, masked (the script's seal is
drawn at another place in Go's stream).
`an_unrecordable_multisig_script_commits_where_go_rolls_back` runs the
same checks with no failure queued for a 0-of-2 script of two foreign
keys and a 1-of-17 script (QK-0807): both sides publish and load the
filter, and the multisig row then fails (`invalid m-of-n multisig
script`). `a_zero_value_multisig_output_is_credited_where_go_never_credits_it`
sends 0 atoms with the statement in the script on both sides: every
record and the bytes drawn are equal, the exports differ in the 0-atom
unmined credit alone (with the imported account's two balance lines, each
0), and Go's export is dcr-purse's once given that credit. *(2026-12-02:
replaced by `a_zero_value_multisig_output_is_credited_on_neither_side`,
with `a_negative_multisig_output_is_credited_as_go_credits_it` for an
amount of −1: Go given the statement in its input alone, right after the
send, equals dcr-purse's run without it in every record, the bytes drawn,
the checkpoint and the final export, masked and unmasked, and the two
runs are equal again with the statement on both sides.)*

**Tests.** Hand-written scripts `84-wallet-multisig` to
`87-wallet-multisig-mainnet` (`crates/purse-udb/tests/data/opscripts`:
the same 251 operations on simnet, regnet, testnet3 and mainnet, each
network's seed and coin type; `87` adds 622 operations after the fourth
session): four BIP0044 accounts and a fifth that holds nothing, an
imported key, a mined block paying them, an unmined credit eligible at no
confirmations only, and three sessions with the recording backend, one
without, and three more with the recording backend. In the first:
a multisig send refused at signing while locked (the cursor read around
it, QK-0796); 1-of-1, 2-of-3 (two of the wallet's keys and a foreign
one) and 3-of-3 (keys of two accounts and the imported key) sends from
two accounts, and one of two foreign keys, each stated; the four
multisig outputs fetched, an unknown outpoint and two outpoints that are
not multisig outputs refused; `minconf` 1 against 0 for an amount only
the unmined credits reach; a threshold above the keys' number and a
negative one, an uncompressed key, no key, a key off the curve (which
`MultiSigScriptV0` takes: sent and stated), a derived key of an account
that does not exist; an amount above the balance, the network's fee
allowance negated from an account with outputs (QK-0806: a transaction
with a negative output, published and stated) and from an account with
none (`not enough funds to send to multisig address`, spec 10 quirk 29),
one atom either side of it, an account that does not exist, an account
holding only dust; the high-fee guard at a relay fee of 1 DCR per kB
(kind `Policy` where the allowance is 30,000 atoms; `InsufficientBalance`
on testnet3 and mainnet, where the 50,000,000-atom allowance takes the
selection short first); a publish refused (everything rolled back on both
sides, the record preceding the publish in dcr-purse); the filter load
refused after the publish, in the case where Go's rollback removes
nothing that lasts, then stated. In the second, over a block of new
outputs: a consolidation refused at signing while locked, the dust result
refused, one eligible output (`too few outputs to consolidate`), counts
of 0, −1 and `math.MinInt64` (Go panics with `makeslice: cap out of
range`, matched by dcr-purse's `InsufficientBalance`, QK-0795), a publish
refused, two inputs of the lowest keys under a stream key, the rest to a
child of the account, an account's outputs to a foreign P2SH address, the
imported account's outputs, an account that does not exist. In the third:
three redeems prepared (to a child of the account, to a foreign script,
one of the foreign-key output), the fee check refused, a derived address
of an account that does not exist; signed with `wallet.sign_transaction`
(the 2-of-3 and the 3-of-3 completely, the foreign one not at all),
the two signed ones published, and the three outputs fetched again, the
two redeemed ones with their redeemers. In the
fourth, without a backend: `NoPeers` from both paths and the backend
operation, and the helpers answering. `87` then pays account 2 610
outputs of 100,000 atoms and consolidates twice with a count of 1,000:
602 inputs (the 100,000-byte mainnet cap), then the 10 left. The fifth
session (19 operations: 167 to 185, 789 to 807 in `87`) follows
`mgr.import_script` of a 0-of-2 script of two foreign keys and a 1-of-17
script of foreign keys: a multisig send to each, published, its filter
loaded and then refused at the multisig row (`invalid m-of-n multisig
script`, QK-0807), where Go's rollback removes nothing that lasts (the
script imported before, the change child's row written by earlier used
marks), each stated and its multisig output's fetch refused on both
sides. *(2026-12-01, second review: two more sessions, 65 operations:
186 to 250, 808 to 872 in `87`.)* A sixth account is created and paid
twelve mined outputs. The sixth session opens the wallet with a gap
limit of 2: two multisig sends whose publish fails bring account 5's
internal cursor to the limit (the cursor read after each), and the next
send fails with kind `Policy`, `generating next address violates the
unused address gap limit policy` (the multisig change source's error
policy, `wallet/addresses.go:574-576`); four consolidations of two
inputs then pass the limit under the ignore policy, loading the next two
internal addresses at cursors 2 and 4 and none at 3 and 5, with the load
at 4 refused once (the call fails before the child is taken, and the
next one loads again); the filter loads and published transactions are
listed, and a last send fails with `Policy` again. The seventh session,
with a gap limit of 20, sends `math.MaxInt64` and `math.MaxInt64` −
1,000 at no confirmations, each published with a negative change and
stated (QK-0808), the first's multisig output fetched, then
`math.MaxInt64` − 5,000, `math.MaxInt64` less the network's allowance
and one atom more, each `InsufficientBalance`. *(2026-12-02: 33 more
operations end the four scripts, 251 to 283, 873 to 905 in `87`, which
now hold 284 and 906.)* An eighth session sends 0 atoms from account 0 to
a 1-of-2 script with one of the wallet's keys and from account 5 to a
2-of-2 script of foreign keys, each stated and its multisig output (of 0
atoms) fetched, a second outpoint refused, and 0 atoms from an account
that holds nothing (`InsufficientBalance`), then takes a checkpoint. A
ninth has the redeem helper refuse the first output (the fee is above 0
atoms), signs and publishes a spend of it and fetches it with its
redeemer; after it both sends are mined, and the balances are read before
and after.
`88-wallet-multisig-watching` (27 operations) runs on a watching-only
wallet: both paths refused at signing after taking a change address, the
cursor read around each, a fetch refused, a redeem prepared that
`wallet.sign_transaction` cannot sign, a filter-load failure queued.
They run against Go in `hand_written_scripts_match_go`, every record,
checkpoint and final export equal, and are frozen with the corpus
(`addrmgr_opvectors.txt`: 87 scripts and 10374 result lines, and their
final and checkpoint exports under `opvectors/`; *2026-12-02: 10506 result
lines, and a checkpoint export `zero` for each of the four*). The Phase 0 corpus
script `21-wallet-select` gains five operations at its session's end
(both paths and the backend operation answering `NoPeers`, a fetch
refused, a redeem prepared; 118 operations), so that
`corpus_covers_the_vocabulary` holds; `go_corpus_scripts_match_go` then
runs 19 of the 21 scripts whole, 911 records, with the 16 records before
`12-policies`' refused operation. Generated scripts
(`crates/purse-udb/tests/support/msgen.rs`,
`generated_wallet_multisig_scripts_match_go`,
`PURSE_UDB_WALLET_MULTISIG_SCRIPTS`, default 8; the four networks in
turn) draw multisig sends of one to three keys with drawn thresholds,
amounts, source accounts and `minconf` under drawn stream keys,
consolidations of drawn counts from drawn accounts to drawn addresses,
fetches that are refused, the redeem helper on a transaction built before
the session, queued publish failures and relay fee changes, over one or
two sessions, OQ5 (b) stated as above; across eight scripts at least one
multisig send and one consolidation must succeed, one of them must fail at
its publish, and every drawn operation must run. They draw no filter-load
failure (OQ7 (c) is not something a later operation of Go's restores),
no threshold of 0, no more than three keys (so no script `AddMultisigOut`
refuses, QK-0807, whose rollback the generator could not arrange to
remove nothing that lasts) and no amount of 0 (QK-0797's zero-value
case; *2026-12-02: drawn now, for about one multisig send in five*), and
have no frozen set. *(2026-12-02: the outcomes required above, and a
successful send of 0 atoms, no longer depend on the draws or on
`PURSE_TEST_SEED`. Script 0 opens with a session that is not drawn, on a
funded account of its own which no drawn operation names; it runs every
drawn operation, and its 0-atom send and its consolidation succeed and a
second send fails at its publish at every seed.
`the_undrawn_multisig_session_covers_at_every_seed` holds it to that on
dcr-purse's runner alone.)* The Go runner's own `TestWalletMultisigOps`
(`ops_wallet_multisig_test.go`) checks the record shapes, the draws, the
fetch, the redeem helper and its fee check, the queued filter-load
failure with Go's rolled-back change row, consolidation, the session
without a backend and the script faults without the Rust side, and
`TestWalletMultisigUnrecordableScript` checks QK-0807's publish and
rollback for a 0-of-2 script the same way.

## Addendum, 2026-12-02 — The wallet's individual split transactions

Brief Phase 4's slice P9 (`purse-wallet`'s `split.rs`; spec 10 §4.16; OQ9
(a) of [PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md)) adds one session
operation to both runners
(`tools/oracle/cmd/oprunner/ops_wallet_split.go`; the Rust runner's
`crates/purse-udb/tests/support/runner/splitops.rs`).

- **`wallet.individual_split`** {count, source_account, change_account?,
  minconf, dont_sign_tx?, needed | ticket_price, rand?, label?}:
  `individualSplit` (`wallet/createtx.go:1095-1150`) with a
  `PurchaseTicketsRequest` of `Count` (Go's `int`, any `int64`),
  `SourceAccount`, `ChangeAccount` (default the source account),
  `MinConf` and `DontSignTx` (default false), every other field zero,
  none of which the function reads. The per-ticket amount is `needed`
  (any `int64`) or, with `ticket_price`, what `purchaseTickets` computes
  from that price at the wallet's relay fee (`:1217-1242`). The record is
  `{tx, hash, outindexes, needed, published, loads}`: the transaction
  returned (unsigned with `dont_sign_tx`), its hash, the split outputs'
  indexes (an empty list for Go's nil), the per-ticket amount, and the
  backend's records during the call, as the sends' records carry them. A
  failing call's record is its error. With `label`, the transaction is
  recorded under it; a call that fails after handing its transaction to
  `PublishTransactions` records the transaction it handed there under the
  label all the same.

Both or neither of `needed` and `ticket_price`, an unknown argument, a
label already used and a malformed stream key are script faults on both
sides.

**The helper in the wallet copy.** `individualSplit` is private, and the
runner is another package. The copy's directory therefore holds a file of
the runner's own, `internal/wallet/purse_helpers.go`, named in the `own`
field of the copy's entry in `copies_test.go`, the field that already
names the seeded stream in the `rand` copy. `Wallet.IndividualSplit`
there calls the private function and returns what it returns;
`Wallet.NeededPerTicket` repeats, token for token, the statements of
`purchaseTickets` that compute the per-ticket amount, which are inline and
cannot be called. No copied file changes. `TestCopiesAreVerbatim` holds
the copied files as before and still fails on a file neither copied nor
listed, `TestCopiesDrawOnlyThroughTheSeams` scans the helpers with the
copies, and `TestNeededPerTicketRepeatsPurchaseTickets` holds the repeated
statements to the copy's. Spec 23 section 5.5.3 (note of this date) has
the rules such a file keeps. Nothing of `makeTicket`, `mixedSplit`,
`purchaseTickets` or the vote builder runs.

**Draws.** Only the store's input source draws (`RandomUTXO` and
`ShuffleSlice`): `randomizeChangeIdx` is false, and the split address, the
change source, signing, the record and the publish draw nothing. The
operation takes the optional `rand` key and is in `RANDOM_OPS`: its record
and `drawn` are compared exactly. The record reads the injected clock.

**Notifications.** The Rust runner holds a successful signed split to one
unmined transaction notification, of the split (`recordAuthoredTx` records
it through `processTransactionRecord`), and a successful unsigned one to
none; Go's runner has no notification client.

**OQ4 (b) in the scripts.** The split address is issued in a write
transaction of its own, which raises the branch's last returned child in
dcr-purse and not in Go (PARITY.md, `purse-wallet`, item (5)). A signed
split that is recorded marks the split address used, when an output of a
value other than 0 atoms pays it, which raises both sides'; a split that
fails before its record or stays unsigned marks nothing, and neither does
one that succeeds signed without such an output, when its change does not
go back to the source account. The scripts state the difference on both
sides, with `wallet.sync_last_returned_address`.

After a split that fails before its record or stays unsigned, and a
`wallet.branch_next_indexes`, the statement names the last child the
source account issued or, after an unsigned split whose change came from
the same account, the split address's child alone, so that the missing
change row (QK-0272) stays missing; after the four wrapped splits of the
fifth session below, one statement names the highest split address of the
four. Where the branch has a used address, a statement of a child below
the last one issued puts the cursor back on both sides alike.

A signed split that succeeds and marks nothing of its source's internal
branch is stated before it runs. It ends in `watchHDAddrs`, which loads
each branch's children through the last returned one plus the gap limit,
so without a statement its own record differs: dcr-purse's loads hold one
address more. With `c` the next child, the statements are of `c + 1`, so
that the address the split is about to take counts as returned on both
sides, then of `c`, which puts the cursor of a branch with a used address
back where the split takes `c + 1` (a branch without one keeps its cursor,
and the split takes `c`). Scripts `89` to `92` do so twice, for a split
without inputs or outputs and one without outputs.

The children are read from runs of the oracle alone. Three tests of
`crates/purse-udb/tests/oracle.rs` show the difference unstated.
`a_refused_split_keeps_its_address_returned_where_go_forgets_it`: after a
split refused for its balance, an unsigned one and a new session, Go's
next internal child is 0 and dcr-purse's 2, the splits that follow pay
different addresses, and the exports between the sessions differ in
account 0's last returned internal child alone; given that child through
`mgr.mark_returned_child_index`, every record and export of Go's is
dcr-purse's.
`a_signed_split_that_marks_nothing_watches_one_address_more`: a split with
a count of 0, and one with two outputs of 0 atoms, each with its change to
another account, load 25 addresses in Go and those and internal child 6 in
dcr-purse (the split address's child, 0, plus the gap limit of 6); every
other part of the records is equal, after the next split both sides have
loaded the same addresses, and with the child stated in Go's input before
the split every record is equal.
`with_watch_last_a_split_that_marks_nothing_starts_its_load_later`: with a
`watch_last` of 2, under which a branch's first load starts at its last
returned child less 2, dcr-purse's starts later by as much as its child is
higher, and the filter never holds the children before that: internal
child 6 after a split with a count of 0, children 6 to 8 with two unsigned
splits before it, the branch having returned children 0 to 8 on both
sides. With a `watch_last` of 0 the filters end up equal, and with the
child stated every record is equal. No script sets `watch_last` with a
split. OQ5 (b) and OQ7 (c) do not apply: the record commits before the
publish on both sides.

**QK-0272.** Confirmed and reproduced: an unsigned split's change child
gets no address row from the split, so the change is credited, when the
split is signed and published, only if the child has a row by then. It has
none when no address at or past that child of its branch has been recorded:
none issued and recorded, before the split or between it and the publish,
no used mark, which records the children through the last used one plus the
gap limit, and neither `NextAccount` nor address discovery, which by the
source record those of the gap limit (no script runs either). With the
change going to the source account, an output of a value other than 0 atoms
makes that mark before the change is read. Scripts `89` to `93` probe the
row with `wallet.known_address`, and three tests of
`crates/purse-udb/tests/oracle.rs` hold Go's records to it.
`an_unsigned_split_s_change_to_an_unused_branch_is_not_credited` adds the
transaction again once the row exists, which credits it.
`an_unsigned_split_s_change_to_its_source_needs_a_used_split_address` has
counts of 0 and −2 and outputs of 0, 1,000,000 and −1,000 atoms.
`an_unsigned_split_s_change_is_credited_when_its_child_has_a_row` has seven
scripts. The change is credited with a later address recorded before the
publish, wrapped to a recorded address, and, at a gap limit of 1 and a
count of 0, wrapped to the split address; all three on a branch with no
used address. It is not with nothing recorded, with an earlier address
alone, wrapped to the change child of an earlier unsigned split, and, on a
branch with a used address, past the rows that mark wrote at a lower gap
limit. Whether dcr-purse should write the row is pending owner, not asked
yet ([PHASE4-QUESTIONS.md](../PHASE4-QUESTIONS.md)). *(2026-12-02, later: decided, project owner: it writes the row when an unsigned split is authored. Not built yet; the scripts above stand until it is.)* *(2026-12-04, built: `Wallet::individual_split_with` now writes the deferred change row and raises its branch's last returned child in a write transaction of its own when an unsigned split is authored, as `NewUnsignedTransaction` does. The three QK-0272 tests of `crates/purse-udb/tests/oracle.rs`—renamed `an_unsigned_split_writes_its_change_row_where_go_drops_it`, `an_unsigned_split_to_its_source_credits_change_without_a_used_split_address` and `an_unsigned_split_credits_its_change_regardless_of_prior_rows`—and `a_refused_split_keeps_its_address_returned_where_go_forgets_it` now show Go's uncredited change and missing row beside dcr-purse's written row and credited change, and verify that giving Go `wallet.sync_last_returned_address` (or `mgr.sync_account_to_addr_index` and `mgr.mark_returned_child_index`) for the change child makes every record and exact export equal dcr-purse's. Scripts `89` to `92` (280 operations each), `93-wallet-split-watching` (40 operations), `21-wallet-select` (child 3) and generated scripts (`support::splitgen::Oq4b`) state the change child on both sides after each succeeding unsigned split with change; `addrmgr_opvectors.txt` holds 93 scripts and 11,704 result lines.)*

**What a script cannot run.** Two things Go does not answer the same way
twice, or at all. `watchHDAddrs` loads the accounts' branches in the order
of a Go map (`hdAccounts`, `wallet/wallet.go:891-1065`), so with more than
one account the load a queued `wallet.backend_fail_filter_load` meets, and
with it the loads recorded before the watch stops, vary from run to run;
script `94` has a single account, whose external branch is always loaded
first. And Go's authoring loop never ends for two kinds of output total,
the count times the per-ticket amount as an `int64` that wraps: one above
`math.MaxInt64` less the fee of the transaction without inputs (QK-0744;
870 atoms for one output at 10,000 atoms per kB), and one of exactly
`math.MinInt64` (QK-0753), which two outputs of 2^62 atoms reach as well
as one of that value. No script may hold such a split, since the oracle
would not answer; the hand-written scripts run two outputs of
`math.MaxInt64`, whose total wraps to −2 atoms, and the generated ones
draw totals of 0 to about 3,000 DCR.
`split_totals_that_never_end_in_go_are_refused` runs five such splits,
each in an oracle process killed after ten seconds, and the first totals
past the two edges in a script.

**Tests.** Hand-written scripts `89-wallet-split` to
`92-wallet-split-mainnet` (`crates/purse-udb/tests/data/opscripts`: the
same 283 operations on simnet, regnet, testnet3 and mainnet, each with its
own seed): seven BIP0044 accounts, an imported key, an imported extended
key and an imported voting account, a mined block paying them, an unmined
credit, and five sessions. The first, with the recording backend: a split
refused at signing while locked; an unsigned split whose change goes to an
account with nothing issued, the change child's row probed, then signed
and published by the script, the change not credited (a split of that
account finds no balance) until the row exists and the transaction is
added again; an unsigned split within one account, credited when
published; splits of 1, 5 and 40 outputs, by amount and by ticket price; a
split with no remainder, one with a remainder one atom below the dust edge
and one at it; a locked outpoint that leaves the balance short and then
does not; `minconf` 1, 0 and 100; change to another account, to the
imported account (account 0's branch), to the voting account and to one
that does not exist; the imported, the voting, a missing and the imported
extended key's account as source, the last unsigned as well; an account
with no balance. The second: counts of 0 and −3 paying only change; a
count of 0 with no output deep enough, refused for its balance, with one
input of 8,000 atoms, spent into no output, and, at a relay fee of 0, over
an account's every output, paid to one change output, and over none, an
empty transaction of 15 bytes, published; outputs of 1 and of 0 atoms,
30,000 outputs (past every network's transaction size limit), the high-fee
guard signed and unsigned at 1 DCR per kB, ticket prices at relay fees of
100,000 and 0 atoms per kB, a refused publish and the split after it, an
amount of −1,000,000 atoms and two of `math.MaxInt64`. The third, without
a backend: `NoPeers` after the record, and an unsigned split. The fourth
allows high fees. The fifth, at a gap limit of 3, runs four unsigned
splits, whose split and change addresses wrap, and three signed ones; then
a split that spends an unmined credit larger than the account's others
together, and one that only that spent credit can pay (QK-0105): authored
and signed, and refused at its record with a double spend, nothing
published. `93-wallet-split-watching` (39 operations) runs on a
watching-only wallet: a signed split refused after taking both addresses,
unsigned ones to the same account and to an imported extended key's with
the change child's row probed, an insufficient balance, and
`wallet.sign_transaction` unable to sign. `94-wallet-split-loads` (38
operations), on one account: the outputs' filter load refused while a
rescan is pending, the first address load refused, then the first address
load and the outputs' load, the split succeeding each time, and the next
split loading what was not. They run against Go in
`hand_written_scripts_match_go`, every record, checkpoint and final export
equal, and are frozen with the corpus (`addrmgr_opvectors.txt`: 93 scripts
and 11715 result lines, and their final and checkpoint exports under
`opvectors/`). The Phase 0 corpus script `21-wallet-select` gains three
operations at its session's end (an unsigned split, the cursors and the
statement; 121 operations), so that `corpus_covers_the_vocabulary` holds;
`go_corpus_scripts_match_go` then runs 19 of the 21 scripts whole, 914
records, with the 16 records before `12-policies`' refused operation.
Generated scripts (`crates/purse-udb/tests/support/splitgen.rs`,
`generated_wallet_split_scripts_match_go`,
`PURSE_UDB_WALLET_SPLIT_SCRIPTS`, default 8; the four networks in turn)
draw splits of drawn counts, accounts, `minconf`, amounts and ticket
prices, signed and not, under a drawn stream key or the stream as it
stands, at gap limits of 3 to 12, with queued publish failures, relay fee
changes, outpoint locks and internal addresses issued between them, over
one or two sessions. OQ4 (b) is stated in each on both sides while
dcr-purse's runner runs it (`runner::run_inserting`, which asks after each
operation what to run next): after a split that failed or stayed unsigned
the split address's child, followed for every second statement by the last
child issued, which leaves the cursor where the split left it; and before
each signed split with a count of 0 or below or an amount of 0, as the
hand-written scripts do. Each script starts with a split that fails at its
publish and then a signed one of a count of 0 with its change to another
account, which must succeed, so those checks do not depend on the seed;
across eight scripts an unsigned split must succeed and every drawn
operation must run. They have no frozen set. The Go runner's own
`TestWalletIndividualSplitOp` and `TestWalletUnsignedSplitChange`
(`ops_wallet_split_test.go`) check the record shapes, the draws, the
per-ticket amount, the lock set, the failures, the script faults and
QK-0272 without the Rust side.