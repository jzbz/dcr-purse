# Phase 4 questions for the owner

The brief starts a phase once its specs' open questions are triaged
(§6): each answered, deferred to a named phase, or put to the owner.
For Phase 4 (transaction construction and signing: spec 10, the parts of
spec 08 for `SignTransaction` and `CreateSignature`, and spec 06 §5.10
and §5.12, see the brief's Phase 4 note of 2026-11-29) the triage is
recorded as dated notes of 2026-11-29 in spec 10 §12, spec 08 §13 and
spec 06 §13. This file lays out the twelve questions that triage puts to
the owner, OQ1 to OQ12, each with a one-line summary, the evidence, the
options and a recommendation, so that each can be decided from here.

**Status.** OQ1 and OQ11 are decided (project owner, 2026-11-28). The
other ten are pending owner. Until a ruling the code reproduces Go
(ADR-0012 Rule 11), except where Rule 6 or Rule 7 applies, so a case
under Rule 7's first half (W1's outcomes, such as an address or output
not recognised) is fixed while its ruling is pending; a case under Rule
7's second half (funds held only until a restart or an unlock) whose
difference a client sees in a reply is brought the same way and fixed
while it waits (ADR-0012, addendum of 2026-11-22, item 1). The new
QUIRKS entries cited below (QK-0792 to QK-0797) were found by reading
the source and none has been run through the oracle yet (QK-0793's
precondition and QK-0796's restart behaviour were checked by Go tests
against a scratch copy of the module, not in the repository); each is to
be confirmed by an oracle run before its disposition (Rule 12).

*(2026-11-29: the other ten are decided too (project owner, 2026-11-29),
each as recommended below, and the `--watchlast` wraparound of the items
found beyond the twelve is decided as a Rule 7 case (no recommendation
had been made for it); each question's Status line gives its ruling, and
the records that hold each question carry it as a dated note of that
date. None of the twelve is pending owner. QK-0792 and QK-0793
are Rule 7 cases once the oracle confirms each (OQ8); neither has been
run through the oracle yet.)*

*(2026-12-02: they have been since. The oracle confirms QK-0792
(2026-11-30) and QK-0793 for sendtomultisig, QK-0795, QK-0796 and QK-0797
(2026-12-01), and the fixes decided for QK-0792, QK-0793 and QK-0797 are
built; QK-0794's comparison waits for Phase 5's notifications.)*

**Citations.** Go paths are relative to the root of dcrwallet's module at
the parity pin `54b85b33` (`decred.org/dcrwallet/v5`); dcrd modules are
named with the version dcrwallet's `go.mod` selects, or, for the mempool
harness, dcrd master `46e9df48`, dcroxide's dcrd pin. Repository paths are
relative to the repository root. Every line was re-read for this file
against the tree it is committed in. The work slices named in the
recommendations (P1 to P13) are listed at the end *(since 2026-12-02 with
what is built, what remains and what waits for the project owner)*.

## Summary

| Question | In short | Status | Recommendation |
|---|---|---|---|
| OQ1 | How the Go oracle feeds the wallet package seeded randomness and a fixed clock | decided (project owner, 2026-11-28): (A) | (A) copy the wallet package under the copy technique |
| OQ2 | Whether Phase 4 records a sent transaction the way the wallet records an incoming unmined one, with notifications | decided (project owner, 2026-11-29): (a) | (a) yes, notifications recorded and compared from Phase 5 |
| OQ3 | What "passes mempool acceptance on simnet" means, and against which dcrd | decided (project owner, 2026-11-29): (a) | (a) dcrd's in-process harness and dcroxide-mempool, standardness on |
| OQ4 | Whether handing out an address should again be remembered across a restart | decided (project owner, 2026-11-29): (b) | (b) persist it in the same write transaction |
| OQ5 | Whether sendtomultisig should record what it spent | decided (project owner, 2026-11-29): (b) | (b) record it before publishing; the transaction's bytes do not change |
| OQ6 | Whether `accountsyncaddressindex` with a lower index may make the wallet issue addresses again until a restart | decided (project owner, 2026-11-29): (b) | (b) validate first, change memory after the commit |
| OQ7 | Whether a failure after publishing may lose the change address's record, on a wallet whose change branch was never discovered or past the gap limit | decided (project owner, 2026-11-29): (c) | (c) keep the record, still return Go's error |
| OQ8 | Whether the two new funds-class findings count as Rule 7 cases once confirmed | decided (project owner, 2026-11-29): yes | yes |
| OQ9 | How much of "split transactions" Phase 4 builds | decided (project owner, 2026-11-29): (a) | (a) `individualSplit` only |
| OQ10 | Whether `walletlock` should cancel an earlier unlock's timer | decided (project owner, 2026-11-29): cancel on lock, built in Phase 7 | fix: cancel on lock |
| OQ11 | Whether Phase 4 may start while Phase 3 is still open | decided (project owner, 2026-11-28): yes | yes |
| OQ12 | When `purse-txrules` becomes pinned, and when and where the `purse-txauthor` fuzz soak runs | decided (project owner, 2026-11-29): pinned; soak decided 2026-12-04: 2–4 h or overnight on the desktop before Phase 4 exit, on owner go-ahead | pinned now that CI history confirms the four platforms; the soak at the owner's word |

## OQ1. Randomness and the clock in the Go oracle's wallet session

*In short:* to compare transactions byte for byte, the Go side must draw
the same random numbers as the Rust side, and today it cannot.

**Status: decided (project owner, 2026-11-28): option (A).**

Evidence:

- The wallet session of the operation-script oracle links dcrwallet's
  unmodified wallet package, and its header says that transaction
  creation, ticket purchase and discovery are not covered because their
  draws would not come from the seeded stream
  (`tools/oracle/cmd/oprunner/main.go:228-250` in the tree the triage
  was made against). *(2026-11-29: with the wallet copy, option (A)
  below, and the wallet lock operations, the passage is
  `tools/oracle/cmd/oprunner/main.go:244-280`, and
  its entry for the rest of the wallet package, `:273-277`, says those
  draws reach the seeded stream through the copies and the operations
  are not yet written.)*
- `crypto/rand` (dcrd `crypto/rand` v1.0.1), which the wallet package
  draws from, cannot be seeded from outside.
- The draws that reach results: `wallet/udb/txmined.go:2362`, `:2386`,
  `:2410`, `:3169` (the store's random selection, already reproduced
  through the copied `udb`), `wallet/createtx.go:1957`
  (`findEligibleOutputsAmount`'s shuffle) and `wallet/txauthor/author.go:172`
  (the change position).
- ADR-0002's open item 1 asks for "either a copy of it under the same
  seams or a decision that those paths compare masked only"
  (`docs/adr/0002-operation-script-format.md:754-757`); its decision by
  the project owner of 2026-11-19, item 1, covered address issuance
  through the unmodified package, "not by copying the wallet package"
  (`:843-844`).
- The copy technique regenerates mechanically
  (`PURSE_REGEN_COPIES=1 go test ./cmd/oprunner -run TestCopiesAreVerbatim`,
  `tools/oracle/cmd/oprunner/internal/README.md:75`), and its test already
  rewrites `time.Now()` to `seam.Now()` and `runtime.NumCPU()` to
  `seam.NumCPU()` (`tools/oracle/cmd/oprunner/copies_test.go:19-20`,
  `:122`). The wallet package has 16 clock reads and 4 `runtime.NumCPU`
  calls outside its tests, and about 16,700 non-test lines.

Options:

- (A) Copy the wallet package under the copy technique, its imports
  pointed at the copies (`udb`, `txauthor`, `crypto/rand`), the clock and
  CPU count through the seams. It departs from ADR-0002's decision of
  2026-11-19, item 1, which was made for address issuance only.
- (B) A second Go module that replaces `crypto/rand`, with a clock
  interposer for the transaction rows. It departs from spec 23's pin rule
  2 (§5.4.2: the oracle's modules stay as dcrwallet's `go.mod` selects
  them), and `purse-testutil`, which builds every oracle from
  `tools/oracle` (`crates/purse-testutil/src/lib.rs:301-306`), would need
  a second build root.
- (C) Compare these paths masked only. It cannot meet the exit's
  "byte-identical transactions".

Recommendation (as put): (A). The copies regenerate mechanically and are
checked verbatim, it reuses the existing seams, and it also opens the
wallet-level oracle work Phase 5 needs.

What the decision leaves to record: ADR-0002's decision item 1 still
reads as of 2026-11-19; the decision of 2026-11-28 is not yet written
into ADR-0002. Work: slice P1G. *(2026-11-29: now recorded in
ADR-0002: the dated note of 2026-11-29 under "What remains open", item 1,
the note on item 1 of its "Decision by the project owner (2026-11-19)",
and the addendum "The wallet session runs the wallet copy".)*

## OQ2. The unmined record path and the notification sink in Phase 4

*In short:* a sent transaction is recorded through the same code that
records an incoming one, which the brief places in Phase 5.

**Status: decided (project owner, 2026-11-29): option (a).** Phase 4
builds the header-less record path in `purse-wallet`, with a notification
sink that records notifications, compared with Go's from Phase 5 (slice
P4). Recorded in the brief's Phase 4 note of that date and spec 08 §13.

Evidence: `recordAuthoredTx` records through `processTransactionRecord`
(`wallet/createtx.go:531`), whose header-less branch inserts the unmined
transaction, removes the spent outpoints from the locked set, adds
credits and ticket commitments, marks addresses used, imports P2SH
scripts and sends the unmined-transaction notification
(`wallet/chainntfns.go:438-676`). PARITY.md gives `chainntfns.go` to
`purse-chain` (the row "`wallet` — `chainntfns.go`, …"), and the brief
puts chain processing and the notification server in Phase 5 (§6). The
brief already moved the `NetworkBackend` trait and the wallet skeleton
into Phase 4 for the same reason ("here rather than in Phase 5 because
address buffers and `createtx` call both", §6, Phase 4, first bullet).

Options:

- (a) Phase 4 builds the header-less path in `purse-wallet`, with a
  notification sink that records notifications without comparing them
  until Phase 5.
- (b) A stub that inserts the transaction only; the full path in Phase 5.
- (c) Leave `SendOutputs` out of Phase 4's exit.

Recommendation: (a), on the precedent above. Work: slice P4.

## OQ3. What "passes mempool acceptance on simnet" means

*In short:* the exit asks every produced transaction to pass dcrd's and
dcroxide's mempool acceptance on simnet; a default simnet node accepts
non-standard transactions, so the clause needs a precise reading.

**Status: decided (project owner, 2026-11-29): option (a).** Mempool
acceptance is dcrd's in-process harness at `46e9df48` and
`dcroxide-mempool`, with standardness enforced and a minimum relay fee of
1e4 atoms/kB, adding dcrd `release-v2.1.7` when D12 is recorded at
acceptance. The reading is recorded in the brief's Phase 4 exit (dated
note of 2026-11-29) and in PARITY.md, "Mempool acceptance harness".

Evidence:

- Simnet's parameters accept non-standard transactions
  (`AcceptNonStdTxs: true`, dcrd `chaincfg/v3` v3.3.0,
  `simnetparams.go:538`), and dcrd's configuration keeps that unless
  `--rejectnonstd` is given (dcrd `46e9df48`, `config.go:838-850`).
- dcrd's mempool test harness (`newPoolHarness`,
  `internal/mempool/mempool_test.go:823`) sets a minimum relay fee of
  1000 atoms/kB (`:868`) and adds funding outputs as fake UTXOs
  (`AddFakeUTXO`, `:433`).
- The dcrd release the acceptance runs against (D12) is not recorded:
  PARITY.md's "Pins and acceptance releases" table is empty, and the
  Phase 0 exit record lists it as not done (`docs/PHASE0-EXIT.md:457`).
- The wallet's high-fee guard is 1000 times the default relay fee
  (`wallet/txrules/rules.go:118-127`); dcrd's is `maxRelayFeeMultiplier`
  1e4 times the minimum relay fee (dcrd `46e9df48`,
  `internal/mempool/mempool.go:29-32`, `:1826-1834`), so the high-fee
  scenario must sit between the two.

Options:

- (a) In process: dcrd's harness at `46e9df48` and dcroxide-mempool, with
  standardness enforced and a minimum relay fee of 1e4 atoms/kB, the
  dcroxide check in a workspace of its own as `fuzz/` is.
- (b) Live nodes spawned by `purse-testutil`, with mined history.
- (c) Both.

Recommendation: (a) for Phase 4, adding dcrd `release-v2.1.7` when D12 is
recorded at acceptance, and recording the reading in the brief. Option
(b) would make the acceptance work large (chain fixtures, mined history,
a node spawner). Work: slices P11a and P11b.

## OQ4. Persisting the last-returned address index (spec 10 §12 question 1)

*In short:* dcrwallet at the pin forgets, across a restart, which
addresses it handed out but saw no payment to, and hands them out again.

**Status: decided (project owner, 2026-11-29): option (b).** The
`MarkReturnedChildIndex` write is restored inside `UpdateDB`, in the same
write transaction; the differential checks dcr-purse's last-returned
indexes against the larger of Go's value and the highest child Go
returned on the branch. Recorded in QK-0253, QK-0792 and spec 10 §12
question 1. Work: slice P3.

Evidence: `UpdateDB` writes the address rows only
(`wallet/addresses.go:468-502`, `SyncAccountToAddrIndex` at `:496`, which
leaves the last-returned index as it is,
`wallet/udb/addressmanager.go:2058-2060`); the cursor at open is
last-returned minus last-used (`wallet/wallet.go:5471-5480`); the watched
range is bounded by the database's last-returned index plus the gap
limit (`:931-932`), and that range is loaded when a syncer run starts or
on the gRPC `LoadActiveDataFilters` call (`:1130`), not when the wallet
opens. The write was removed upstream before the pin (QK-0253). Found on
re-reading, QK-0792: addresses issued under the ignore policy past that
bound are not watched after a restart or a backend reconnect, once the
next syncer run loads the filter (`wallet/addresses.go:587-590`,
`chain/sync.go:610-611`), a Rule 7 case once confirmed. A client sees the difference:
`getnewaddress` after a restart returns another address than dcrwallet
at the pin would.

Options:

- (a) Reproduce the pin.
- (b) Restore the `MarkReturnedChildIndex` write inside `UpdateDB`, in
  the same write transaction.
- (c) Restore it only for allocations under the ignore policy (Rule 7's
  default for QK-0792).

Recommendation: (b). It also covers QK-0792 and the reconnect case. The
differential keeps its power by checking dcr-purse's last-returned
indexes against the larger of Go's value and the highest child Go
returned on the branch, instead of leaving the fields out. An
upstream-report candidate; reports are the owner's to deliver. Records:
QK-0253, QK-0792. Work: slice P3.

## OQ5. sendtomultisig's unrecorded funding transaction (spec 10 quirk 28)

*In short:* after `sendtomultisig`, the wallet still lists the coins it
just spent as spendable and does not show the change, so the next send
can try to spend them again.

**Status: decided (project owner, 2026-11-29): option (b).**
sendtomultisig records its transaction and credits through
`InsertMemPoolTx` before publishing, in the same write transaction; the
transaction's bytes are unchanged. Recorded in QK-0264 (quirk 28),
QK-0797 and spec 10 §12 question 5. Work: slice P7. *(2026-12-02: the
credits skip an output of no value; decided with the items found beyond
the twelve.)*

Evidence: the inputs are locked while `txToMultisigInternal` runs and
unlocked by a deferred function when it returns
(`wallet/createtx.go:609-618`); the transaction is published at `:700`;
only the multisig output's rows are recorded (`:712`,
`insertMultisigOutIntoTxMgr`, `:305-315`, which calls `AddMultisigOut`,
`wallet/udb/txmined.go:1742-1829`, no transaction record), so the spent
outputs stay unspent and the change (`wallet/createtx.go:670-688`) is not
credited until the transaction comes back from the network. Consolidation
records its transaction and credits (`:907-914`). ADR-0012 Rule 7 names
"a spend unrecorded or wrongly recorded in persisted state", and the
difference shows in `listunspent` and the balances, so the case comes to
the owner while the code applies the fix.

Options:

- (a) Reproduce.
- (b) Record the transaction through `InsertMemPoolTx`, with its credits,
  before publishing it, in the same write transaction. The transaction's
  bytes are unchanged.

Recommendation: (b). Records: QK-0264, QK-0797 (pending owner, the
proposal written there; *decided as proposed, project owner,
2026-11-29*). Work: slice P7, with an oracle test showing Go's
unrecorded state beside dcr-purse's.

## OQ6. `SyncLastReturnedAddress` moving the cursor backward (spec 10 §12 question 11)

*In short:* `accountsyncaddressindex` with an index lower than the last
address handed out makes the wallet hand out addresses it has already
given, until the wallet restarts.

**Status: decided (project owner, 2026-11-29): option (b).** The rewind
is kept; the arguments are validated first and memory changes only after
the commit. Recorded in spec 10 §12 question 11. Work: slice P3.

Evidence: the in-memory cursor is set before the database write, and only
when the branch has a used address and `child` is past it
(`wallet/addresses.go:872-874`). What an RPC client can reach is the
rewind: an index above the branch's last used child and below the last
child the branch issued moves the cursor back, so the next addresses are
ones already issued, while the database's last-returned index only rises
(`MarkReturnedChildIndex`, `wallet/udb/addressmanager.go:1963`), and a
restart rebuilds the cursor from it (`wallet/wallet.go:5471-5480`). A
branch with no used address gets no in-memory change (spec 10 quirk 3,
QK-0256). The database's check that `child` is at most
`MaxAddressesPerAccount` (2^31 − 1, `wallet/udb/addressmanager.go:41`)
comes after the cursor is set (`:2015-2019`), so a child of 2^31 or more
returns an error with the cursor already moved there; that case is
reachable only through the exported Go API, since the one caller,
`accountsyncaddressindex`, rejects an index of 2^31 or more first
(`internal/rpc/jsonrpc/methods.go:380-383`, the call at `:388`). Through
the RPC, memory and the database part only when the store's write
fails.

Options:

- (a) Reproduce the rewind and the non-atomic update.
- (b) Keep the rewind, but validate first and change memory only after
  the commit.
- (c) Only ever advance.

Recommendation: (b). An RPC client sees Go's result for every argument,
the rewind included; the in-memory cursor no longer moves when the
database write fails, which matters for dcr-purse's own library API
(where an index past `MaxAddressesPerAccount` can reach it) and for a
store failure. Option (c) would change what an RPC client sees. Work:
slice P3.

## OQ7. A failure after the publish rolls back the change address's row

*In short:* if something fails after sendtomultisig or consolidate has
already broadcast the transaction, the wallet forgets a change address it
created in that call, and the change is then not recognised when the
transaction comes back; this happens only when the change branch has
never been through address discovery and has no used change address
(either path), or, for consolidate, when its change address lies beyond
the gap limit. Otherwise the address was already recorded
and nothing is lost.

**Status: decided (project owner, 2026-11-29): option (c).** No step
after the publish rolls back the change row: the row is committed and
Go's error still returned. Recorded in QK-0793 and spec 10 §12 question
5. Work: slice P7.

Evidence: both paths publish inside their write transaction and keep
working in it (sendtomultisig: the change row written in the transaction,
`wallet/createtx.go:670-688` with `wallet/addresses.go:627-634`; publish
at `wallet/createtx.go:700`; the filter load and the multisig row after
it, `:707-715`. Consolidate: change allocated at `:819-826` when none is
given, publish at `:901`, recording at `:907-914`). An error after the
publish rolls the whole transaction back
(`wallet/walletdb/interface.go:243-247`). The rollback removes the
change address's row only when that transaction created it: an address
sync writes only the rows missing below its index
(`wallet/udb/addressmanager.go:2028-2053`), and a committed one leaves
no row missing below its index. Rows up to the internal branch's last
used index plus the gap limit are committed by marking an address used
(`wallet/addresses.go:738-740`), by address discovery
(`wallet/discovery.go:874-884`, children 0 to gap limit − 1 on a branch
with no used address; run by a syncer run that finds a rescan point,
`chain/sync.go:359-362`, `spv/sync.go:1874`) and by `NextAccount`
(`wallet/wallet.go:2191-2197`). So, in both paths, the row is lost when
the change child lies on an internal branch with no used address that
has never been through discovery, in an account `NextAccount` did not
create, and no earlier committed allocation on the branch reached it.
For sendtomultisig, whose change source runs under the `error` gap
policy (`wallet/createtx.go:671-676`, `wallet/addresses.go:394-398`,
`:572-576`) and so never takes a child past that bound, that is the only
case. Consolidate's change runs under the `ignore` policy
(`wallet/createtx.go:821-822`), which takes the same children inside the
bound, since the policy is consulted only once the cursor reaches the gap
limit (`wallet/addresses.go:572`); for consolidate alone the row is also
lost for a change child past the bound that no earlier committed
allocation reached. In every other case the change is credited when the
transaction comes back. The in-memory cursor left advanced happens in
every case. The rollback also removes sendtomultisig's multisig script,
but only when this call imported it: a script already recorded (by
`importscript` or by an earlier sendtomultisig whose transaction
committed) makes `ImportScript` return `Exist` before writing
(`wallet/udb/addressmanager.go:1359-1363`), an error ignored at
`wallet/createtx.go:641-646`. Go tests against a scratch copy of the
module showed both sides of the boundary, and the in-gap case under the
ignore policy on a fresh wallet (QK-0793).
In the two cases above, a Rule 7 candidate (an output not recognised)
that a client sees in `listunspent` and the balances; QK-0793, to be
confirmed by an oracle script that sets up one of the two cases.

Options:

- (a) Reproduce.
- (b) Commit the records and the address rows before publishing, and
  abandon the transaction when the publish fails, as `publishAndWatch`
  does.
- (c) Keep publishing inside the transaction, but let no step after the
  publish roll back the change row: commit the row and still return Go's
  error.

Recommendation: (c). It keeps the error the client sees and removes the
Rule 7 outcome. Records: QK-0793 (pending owner, the proposal written
there; *decided as proposed, project owner, 2026-11-29*). Work: slice P7,
with a publish-failure script.

## OQ8. Triage of the two new Rule 7 candidates

*In short:* two defects found while reading look like the kind dcr-purse
fixes by default; this asks to confirm that reading once the oracle shows
them. The second one arises only in the narrow cases OQ7 describes.

**Status: decided (project owner, 2026-11-29): yes.** QK-0792 and
QK-0793 are Rule 7 cases once the oracle confirms each; QK-0792 needs no
separate fix, OQ4 being decided (b). Recorded in QK-0792 and QK-0793.

Evidence: QK-0792 (addresses issued under the ignore policy go unwatched
after a restart or a reconnect, once the next syncer run loads the
filter) and QK-0793 (a failure after the publish loses the change row
when the call created it: on an internal branch with no used address
never through discovery, for either path, and also past the gap limit,
for consolidate). Both are W1 outcomes as ADR-0012 Rule 7 lists them
(an address or output not recognised), both are client-observable, and
neither has been run through the oracle (QK-0793's precondition was
checked by a Go test against a scratch copy of the module).

Options: triage each as a Rule 7 case after its oracle confirmation
(the fix applied while its own ruling, OQ4 or OQ7, is pending), or treat
either as a Rule 11 case (Go reproduced until a ruling).

Recommendation: confirm both as Rule 7 once the oracle confirms them.
QK-0792 needs no separate fix if OQ4 is answered (b).

## OQ9. The scope of "split transactions"

*In short:* the brief lists split transactions in Phase 4; ticket
purchase and mixing, which use them, come later.

**Status: decided (project owner, 2026-11-29): option (a).**
`individualSplit` only, through a helper operation of the wallet copy.
Recorded in the brief's Phase 4 note of that date. Work: slice P9.

*Built, 2026-12-02 (slice P9):* `individualSplit` is
`purse-wallet`'s `Wallet::individual_split`
(`crates/purse-wallet/src/split.rs`), compared with Go through the
operation `wallet.individual_split`, whose Go side calls the private
function through a test helper of the wallet copy
(`tools/oracle/cmd/oprunner/internal/wallet/purse_helpers.go`; ADR-0002,
addendum "The wallet's individual split transactions"; spec 23 section
5.5.3, note of that date). `makeTicket`, `mixedSplit`, `purchaseTickets`
and the vote builder are not ported, as option (a) has it. OQ4 (b)
applies to the split address; OQ5 (b) and OQ7 (c) do not apply, since the
record commits before the publish. Two new questions came out of it,
under "Items found beyond the twelve": QK-0272's, and OQ4 (b) with
`--watchlast`.

Evidence: `individualSplit` (`wallet/createtx.go:1099-1150`; QK-0272)
builds a plain split; `mixedSplit` (`:1000`) needs the mixing client
(Phase 11); `makeTicket` (`:922-992`) and the vote builder (`:2027-2176`)
belong to ticket purchase and voting (Phase 9). The split functions are
private in Go, so a differential needs a test helper in the wallet copy
(OQ1) or waits for Phase 9.

Options:

- (a) `individualSplit` only, compared through a helper operation of the
  wallet copy.
- (b) Also `makeTicket` and the vote builder, as functions.
- (c) Defer all split work to Phase 9.

Recommendation: (a). Work: slice P9.

## OQ10. `Lock` does not cancel an armed unlock timeout (spec 06 §13 item 2)

*In short:* `walletpassphrase p 60`, `walletlock`, `walletpassphrase p 0`
leaves a wallet "unlocked without a time limit" that locks itself about
60 seconds after the first call.

**Status: decided (project owner, 2026-11-29): cancel it.** `Lock`
cancels an armed unlock timeout, a divergence to be recorded with a
PARITY.md row when built, in Phase 7; until then the code reproduces Go.
Recorded in QK-0137 and spec 06 §13 item 2 (quirk Q5).

Evidence: `Lock` drops the cancel channel without signalling it, so the
earlier timer task survives and locks the wallet when it fires (spec 06
quirk Q5; QK-0137, `wallet/wallet.go:1804-1849`). `TestLocking` does not
cover the sequence. The timeout is set through `walletpassphrase`, which
is Phase 7's; Phase 4 builds the lock state and reproduces Go until the
ruling. *(2026-11-29: `purse-wallet`'s lock state is built and
reproduces Go, `a_timeout_armed_before_lock_still_locks_after_a_later_unlock`
in `crates/purse-wallet/tests/wallet.rs`; QK-0137's note of that date.)*

Options: reproduce, or cancel the armed timer on `Lock`, a divergence with
a PARITY.md row.

Recommendation: cancel it. It is the evident intent, and no client can
usefully depend on the wallet locking 60 seconds after that sequence.
Deferred to Phase 7. Record: QK-0137 (pending owner, the proposal written
there; *decided as proposed, project owner, 2026-11-29*).

## OQ11. Starting Phase 4 while Phase 3 is open

*In short:* Phase 3 is not closed; Phase 4 needs none of what it still
owes.

**Status: decided (project owner, 2026-11-28): yes.**

Evidence: at the time of the question there was no Phase 3 exit record,
spec 05's auxiliary buckets were listed as not started, and the
wallet-level query sweep and M3 were owed. Phase 4 reads nothing from
spec 05's auxiliary buckets; the transaction store's commitments,
multisig rows, selection, `RandomUTXO` and `Spender` are ported
(PARITY.md, transaction store logic row). *(2026-11-29: the Phase 3
exit record is now written, [PHASE3-EXIT.md](PHASE3-EXIT.md). It cites
GitHub Actions run 46227901832 at `4f0a392` and run 46237363530 at
`98ee361`, each green in all 15 jobs, and on that citation PARITY.md's
address manager and transaction store logic rows are pinned (decided,
project owner, 2026-11-28). Spec 05's auxiliary buckets are ported
(2026-11-26; PARITY.md, "`purse-udb` auxiliary records"), M3's run of
record was made on 2026-11-29, and the `wallet`-level query sweep is
placed at Phase 5's exit, its thin wrappers optionally at Phase 4, with
a `udb`-level sweep over every shape at Phase 3 (2026-11-28). Phase 3
is still not closed: closing it is the project owner's call. The
record's Verdict lists what stays open, its item 6 being this triage.)*
*(2026-11-29, later: Phase 3 is closed, on the exit record's terms, and
its Verdict's items 1 to 5 are placed in named phases (decided, project
owner, 2026-11-29; PHASE3-EXIT.md, "Verdict").)*

Recommendation (as put): yes; the query sweep and M3 stay owed at Phase
3's exit.

## OQ12. Pinning `purse-txrules`, and the `purse-txauthor` fuzz soak

*In short:* `purse-txrules` is held at "ported" only because its
differential was recorded as run on x86-64 Linux alone, which CI history
no longer bears out; and `purse-txauthor` waits on a fuzz soak whose time
and place are the owner's.

**Status: decided (project owner, 2026-11-29): `purse-txrules` moves to
pinned** on the CI history recorded beside its PARITY.md row (runs
46227901832 and 46237363530 and the 25-run history); PARITY.md's row now
reads pinned. The `purse-txauthor` fuzz soak runs when and where the
owner names *(decided, project owner, 2026-12-04: 2–4 hours or overnight
on the desktop before Phase 4's exit, on the owner's go-ahead)*.

Evidence: CI runs `cargo test --workspace --locked --no-fail-fast` with
`PURSE_REQUIRE_ORACLE=1` on Linux x86-64 and arm64, macOS and Windows
(`.github/workflows/ci.yml:12`, `:40`, `:55`). CI history, read with
`gh` on 2026-11-29 and recorded beside the PARITY.md row of
`wallet/txsizes`, `wallet/txrules`: of the 25 runs on master from
`b44f267` (2026-11-19, the first whose commit includes the crate) to
`4f0a392` (2026-11-29), all with `gh` status `completed`, the 23 not
cancelled ran and passed `purse-txrules`' tests on all four platforms
(21 green in every job; 2 failed in other crates' tests, with
`purse-txrules`' test binaries passing in the failing jobs); 2 were
cancelled, one with its Linux x86-64 and Windows test jobs cancelled and
one with all four platform test jobs cancelled. The run at `98ee361`,
still in progress at that read, completed green in every job when read
again later the same day. The run at `4f0a392` is GitHub Actions run
46227901832 and the run at `98ee361` is run 46237363530, the two runs
the Phase 3 exit record cites ([PHASE3-EXIT.md](PHASE3-EXIT.md),
"Runs"); on the first of them PARITY.md's address manager and
transaction store logic rows were pinned (decided, project owner,
2026-11-28), while `purse-txrules`' row stays ported *(pinned since
2026-11-29: this question's Status line)*. PARITY.md's
status paragraph makes `purse-txauthor` (and `sntrup4591761` and
`purse-store`) pinned only after a fuzz soak (project owner, 2026-11-19);
`purse-txauthor`'s target, `fuzz/fuzz_targets/txauthor.rs`, exists and has
not been soaked.

Options: move `purse-txrules` to pinned now, or wait for a later check;
name when and where the soak runs.

Recommendation: move `purse-txrules` to pinned on the CI history above;
run the soak when and where the owner says. Work: slice P13.

## Items found beyond the twelve

Re-checking the triage against the tree turned up these, none of them in
the twelve questions:

- **Spec 06 §13 item 3, the `--watchlast` wraparound (QK-0138, QK-0248).**
  `watchHDAddrs`, where it is, is built in Phase 4 with the address
  buffers. With a non-zero `--watchlast`, a branch that has returned no
  address has none of its addresses watched on the first watch, and
  children 0 to gapLimit−2 stay unwatched afterwards. Pending owner:
  reproduce (Rule 11), or treat it as a Rule 7 case (an address not
  watched). No recommendation was made with the triage. *Decided,
  project owner, 2026-11-29: a Rule 7 case. dcr-purse watches the gap
  range on a branch that has returned no address, fixed when
  `watchHDAddrs` is built (slice P3), with a PARITY.md divergence row
  then. Recorded in QK-0138, QK-0248, spec 06 §13 item 3 and spec 09 §12
  item 16.*
- **Rejecting `--gaplimit=0` at startup (spec 10 §12 question 6).**
  Pending owner, deferred to Phase 8 (spec 21). Phase 4 keeps the value
  representable and turns the ignore policy's division by zero into a
  `Policy` error (QK-0270). *(2026-11-29: still deferred to Phase 8; no
  ruling was asked for it with the others.)*
- **ADR-0002 and OQ1.** The decision of 2026-11-28 is not yet recorded in
  ADR-0002, whose decision item 1 of 2026-11-19 reads the other way for
  address issuance. *(2026-11-29: now recorded, with the wallet copy:
  ADR-0002's dated note under "What remains open", item 1, the note on
  its decision item 1 ("replaced by the wallet copy") and its addendum
  "The wallet session runs the wallet copy".)*
- **A multisig script `AddMultisigOut` refuses (QK-0807; 2026-12-01,
  slice P7 review).** `sendtomultisig` with a threshold of 0 (a client's
  `nrequired` of 0, or of any other multiple of 256 truncated to `int8`)
  or more than 16 keys publishes its transaction and then fails at the
  multisig row; under OQ7 (c) dcr-purse commits the transaction, its
  credits, the change row and the script and returns Go's error.
  Pending owner, not asked yet: whether dcr-purse should refuse such a
  script before it publishes (a departure that changes what a client
  sees), and whether the JSON-RPC layer (Phase 7) should reject an
  `nrequired` outside 1 to 16 rather than truncate it. *Decided, project
  owner, 2026-12-02: `purse-wallet` keeps Go's behaviour, with OQ7 (c)
  for what is kept after the failure, as the code stands; the JSON-RPC
  layer, when Phase 7 builds `sendtomultisig`, rejects an `nrequired`
  outside 1 to 16, instead of truncating it to `int8`, and more than 16
  keys, a divergence with a PARITY.md row then. Recorded in QK-0807, spec
  18 §5.21 and Q-B30, spec 10 §12 question 5 and the brief's Phase 7.*
- **OQ5 (b) and a zero-value output (QK-0797's dated note of
  2026-12-01).** The record before the publish credits a 0-atom P2SH
  output, which Go's `processTransactionRecord` never credits. Pending
  owner, not asked yet: whether the record should skip zero-value outputs
  that are not ticket commitments, as `processTransactionRecord` does
  (OQ5 (b) names `insertCreditsIntoTxMgr`, which credits them). Until a
  ruling the credit is kept and recorded in PARITY.md. *Decided, project
  owner, 2026-12-02: the multisig record skips an output of value 0 that
  is not a ticket commitment, as `processTransactionRecord` does, and only
  that value; consolidation's record keeps Go's `insertCreditsIntoTxMgr`,
  which tests no value. Built the same day (`crates/purse-wallet/src/multisig.rs`);
  once the transaction comes back, dcr-purse's export equals Go's for an
  amount of 0 too (QK-0797's note of 2026-12-02; PARITY.md, `purse-wallet`,
  multisig and consolidation, item (1)).*
- **A negative multisig amount under OQ5 (b) (QK-0806).** With a backend
  that does not wait for a reject, dcr-purse holds the refused
  transaction's record, a negative credit and change above the inputs
  until the transaction is abandoned, where Go holds only the multisig
  row. Pending owner, not asked yet, with the JSON-RPC sign check
  (QK-0505) for Phase 7: whether `CreateMultisigTx` should refuse a
  negative amount (a departure from Go) or keep Go's behaviour.
  *(2026-12-01, slice P7 second review: the same question covers an
  amount near the `int64` maximum (QK-0808), whose sums with the fee
  wrap, so that `CreateMultisigTx` publishes an output of the amount
  and a negative change; `sendtomultisig` reaches it with an amount of
  92233720368.54774 DCR on every network. Pending owner, not asked
  yet: whether the JSON-RPC layer bounds the amount (to the network's
  maximum atoms, as dcrd's sanity check does) and whether
  `CreateMultisigTx` refuses such an amount before it selects.)*
  *Decided, project owner, 2026-12-02, for both: `CreateMultisigTx` keeps
  Go's behaviour, as the code stands, and the JSON-RPC layer, when Phase 7
  builds `sendtomultisig`, rejects a negative amount and one above the
  network's maximum atoms, a divergence with a PARITY.md row then.
  Recorded in QK-0505, QK-0806, QK-0808, spec 18 §5.21 and Q-B22, spec 10
  §12 question 5 and the brief's Phase 7.*
- **A consolidation count Go cannot allocate (QK-0795's dated note of
  2026-12-01, second review).** Go's preallocation panics for any count
  above 2^45 on a 64-bit host, and ends the process for a smaller count
  the host's memory cannot meet; dcr-purse bounds the preallocation by
  the eligible outputs and publishes a consolidation of every eligible
  output (up to the count). ADR-0012 Rule 2(a) asks for an error where
  Go's function returns one, while Go's own result for every count it
  can allocate is that success. Pending owner, not asked yet (Rule 11):
  keep the success (the code as it stands; proposed), or return an
  error, with `InsufficientBalance`'s kind or the invalid-parameter
  kind, for a count above a fixed bound such as 2^45. *Decided, project
  owner, 2026-12-02: keep the success, the code as it stands. Recorded in
  QK-0795 and PARITY.md, `purse-wallet`, multisig and consolidation, item
  (3).*
- **An unsigned split's change (QK-0272's dated note of 2026-12-02, slice
  P9).** With `DontSignTx`, `individualSplit` never writes the change
  child's address row. If the row is still missing when the caller has
  signed the split transaction and the wallet publishes it, the wallet
  records it without a credit for its change: it does not recognise an
  output of its own until something writes the row and the transaction is
  processed again. The row is missing when no address at or past the
  change child of its branch has been recorded: none issued and recorded,
  before the split (the wrap policy can come back to one) or between it
  and the publish, and no used mark, which records the children through
  the last used one plus the gap limit. At one gap limit that takes an
  internal branch with no used address. Change to the source account is
  credited all the same when a split output of a value other than 0 atoms
  marks the split address used first, or when, at a gap limit of 1, the
  change child is the split address's own. By the source, not run,
  `NextAccount` and address discovery also record the children of the gap
  limit, so the case is left to an account `NextAccount` did not create
  and discovery has not reached (as QK-0793's entry has it), or to a gap
  limit raised since the rows were written. Confirmed against Go and
  reproduced. Pending owner, not asked yet (ADR-0012 Rule 11; Rule 7
  names the outcome): keep Go's result (the code as it stands), or write
  the change row in a write transaction of its own when an unsigned split
  is authored, as `NewUnsignedTransaction` does, with a PARITY.md row
  (proposed). Nothing in dcr-purse calls the split before
  Phase 9's ticket purchase, so the ruling is needed by then. *Decided,
  project owner, 2026-12-02: write the change row in a write transaction
  of its own when an unsigned split is authored, with a PARITY.md row.
  Built 2026-12-04 (`crates/purse-wallet/src/split.rs`, `PARITY.md`
  `purse-wallet` individual splits divergence (4),
  `crates/purse-udb/tests/oracle.rs`). Recorded in QK-0272.*
- **OQ4 (b) with `--watchlast` (2026-12-02, slice P9).** With a non-zero
  `--watchlast`, a branch's first filter load starts at its last returned
  child less that number (`wallet/wallet.go:1004-1006`). OQ4 (b) makes the
  last returned child higher than Go's while the addresses issued last
  are unused, so the range starts later and the oldest children of Go's
  range are not watched, at most as many as the two children differ by
  (PARITY.md, individual splits; shown for a split's own load, and by the
  source the same for any issued address after a restart). Pending owner,
  not asked yet: keep it as what OQ4 (b) entails, dcr-purse watching the
  last `--watchlast` children it has returned (the code as it stands;
  proposed), or start the range from Go's lower child, which would watch
  more than the option names. *Decided, project owner, 2026-12-02: keep
  it, the code as it stands.*

## Work slices referred to above

- P0: this triage record (docs only).
- P1: workspace preparation (`purse-wallet` crate, `purse-txauthor` as a
  workspace dependency).
- P2: the wallet skeleton, the `NetworkBackend` trait with a scripted
  backend, the lock state and the locked-outpoint set.
- P3: address buffers and gap policies, `watchHDAddrs`.
- P4: the unmined record path and the notification sink (OQ2).
- P5: selection wrappers drawing from the same stream as the store.
- P1G: the Go wallet-package copy (OQ1).
- P6: `createtx` core (`NewUnsignedTransaction`, `authorTx`,
  `recordAuthoredTx`, `SendOutputs`).
- P7: multisig, consolidation and the redeem helpers (OQ5, OQ7).
- P8: signing (`SignTransaction`, `CreateSignature`, message signing).
- P9: split transactions (OQ9). *(Built 2026-12-02; see OQ9's note.)*
- P10: the scenario corpus and the exit differential.
- P11a, P11b: the mempool acceptance harness and the acceptance run
  (OQ3).
- P12a, P12b: benchmarks for signing and `createtx` (ADR-0014's Phase 4
  row); a run of record only on the owner's word.
- P13: pinning upkeep (OQ12).

### What is built and what remains (2026-12-02)

Built, each with the commit that added it:

| Slice | What | Commit |
|---|---|---|
| P0 | the triage record; the dispositions of its questions | `efc412f`; `5cda5ea` |
| P1, P2 | the `purse-wallet` crate with the wallet skeleton, lock state, outpoint lock set and `NetworkBackend` | `725ab5a` |
| P1G | the Go wallet-package copy | `d1700ff` |
| P3 | address buffers, gap policies and `watchHDAddrs` | `1f9d887` |
| P4 | the unmined record path and the notification sink | `e3f3f9b` |
| P5 | the selection wrappers | `d78f574` |
| P6 | the `createtx` core and the sends | `a39114a` |
| P7 | multisig, consolidation and the redeem helpers; the zero-value record fix | `36bacec`; `49507b6` |
| P8 | transaction and message signing | `be6c91a` |
| P9 | `individualSplit`; unsigned split change-row fix (QK-0272) | `f16125e`; `7ea297a` |
| P10 | Phase 4 exit scenario corpus (35 simnet scenarios, 27 produced txs, 8 failed sends) and `phase4_mempool_cases.txt` | `ebfb69f` |
| P11a | the dcrd mempool harness and its first verdicts | `3a227a8` |
| P11b | mempool acceptance run: all 27 Phase 4 txs accepted by `dcrd 46e9df48109a`, `dcrd release-v2.1.7`, and `dcroxide-mempool` (`tools/mempool-dcroxide`, CI-wired) | `1e22aed` |
| P12a | the signing workloads of `purse-bench`, not measured | `f22b082` |
| P12b | the `createtx.*` workloads of `purse-bench` and `tools/oracle/cmd/bench` | `2d29a5b` |
| P12 (run) | ADR-0014 Phase 4 run of record on quiet `machine d1` (`sign.tx_2` 0.629×, `sign.tx_16` 0.625× vs ≤1.15×; all five `createtx.*` 0.312×–0.738× vs ≤1.00×; [bench-ledger.md](bench-ledger.md)) | `da2a7db` |
| P13 | `purse-txauthor` 8.00 CPU-hour libFuzzer + ASan soak (16 workers × 30 min, 5,471,260 executions, `cov 8,065`, `ft 32,374`, 0 crashes/timeouts/OOMs) and `purse-txauthor` moved to `pinned` in [PARITY.md](PARITY.md) | `ab69c4d` |

Remains (as of 2026-12-05):

- None. GitHub Actions CI run `47481683786` at `ab69c4d` completed green in
  all 15 jobs across Linux x86-64, Linux arm64, macOS, and Windows, the
  Phase 4 exit record is written ([PHASE4-EXIT.md](PHASE4-EXIT.md)), and
  Phase 4 was **closed** by the project owner on 2026-12-05 on the exit
  record's terms.

Owner decisions of 2026-12-04 and 2026-12-05:

- **Signing clause workloads (decided 2026-12-04):** `sign.tx_2` and
  `sign.tx_16` are gated at ≤ 1.15× Go under ADR-0014's Phase 4 row; the
  other five `sign.*` workloads are reported only.
- **ADR-0014 Phase 4 run of record (decided 2026-12-04; completed 2026-12-04,
  `da2a7db`):** run on quiet `machine d1`; every gated clause met.
- **`purse-txauthor` fuzz soak, OQ12 (decided 2026-12-04; completed
  2026-12-04, `ab69c4d`):** 8.00 CPU-hours (16 workers × 30 min), 5,471,260
  executions, 0 crashes/timeouts/OOMs; `purse-txauthor` moved to `pinned` in
  [PARITY.md](PARITY.md).
- **D12 acceptance releases (decided 2026-12-04):** `dcrd` and `dcrctl`
  recorded as `release-v2.1.7` in [PARITY.md](PARITY.md), so P11b adds
  `release-v2.1.7` under OQ3 (a); `vspd` and `Decrediton` stay blank until
  the phases that test against them (Phase 9 and Phases 12–13).
- **Phase 4 close (decided 2026-12-05):** Phase 4 closed on the terms of
  [PHASE4-EXIT.md](PHASE4-EXIT.md).
- Not needed for Phase 4's exit: rejecting `--gaplimit=0` at startup
  (QK-0270, QK-0800), deferred to Phase 8; QK-0800's load of 2^31
  addresses is reproduced until then.

Placed in Phase 4 or optional in it, not in the brief's exit and not done:

- The integrity check on the wallet's own open, off by default, placed in
  Phase 4/5 (ADR-0003, addendum of 2026-11-28, point 2): `Wallet::open`
  takes a store its caller has opened, and nothing in `purse-wallet` asks
  for the check.
- The thin wrappers of the `wallet`-level query sweep, optional in Phase 4
  and due at Phase 5's exit ([PHASE3-EXIT.md](PHASE3-EXIT.md), "Verdict").
