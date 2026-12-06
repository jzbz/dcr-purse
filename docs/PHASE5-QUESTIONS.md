# Phase 5 questions for the owner

The brief starts a phase once its specs' open questions are triaged (§6):
each answered, deferred to a named phase, or put to the owner. For Phase 5
(chain processing and wallet core: specs 06, 07, 08 and 09, plus the items
carried into Phase 5 from Phases 0, 3 and 4) the triage is recorded as
dated notes of 2026-12-05 in spec 06 §13, spec 07 §13, spec 08 §13 and
spec 09 §12. This file lays out the twelve questions that triage puts to
the project owner, OQ1 to OQ12, each with a short summary, verified source
evidence at dcrwallet `54b85b33`, options, and a recommendation, followed
by the Phase 5 slice plan.

**Status.** All twelve questions (OQ1 to OQ12) are **decided (project
owner, 2026-12-05)**, each as recommended below ("accept all
recommendations"). Each question's Status line and Summary row carries its
ruling, and specs 06, 07, 08, and 09 plus the brief's Phase 5 section carry
dated notes of that date. None of the twelve remains pending owner.

**Citations.** Go paths are relative to dcrwallet at the parity pin
`54b85b33` (`decred.org/dcrwallet/v5`). Repository paths are relative to
the repository root.

## Summary

| Question | In short | Status | Recommendation |
|---|---|---|---|
| OQ1 | Crate boundary: pure chain logic in `purse-chain` vs `Wallet` orchestration in `purse-wallet` | decided (project owner, 2026-12-05): (a) | (a) pure chain/validation/difficulty/sidechains/checkpoints/deployments in `purse-chain`, `Wallet`-bound methods in `purse-wallet` |
| OQ2 | Cfilter account discovery: Go's broken halving probe vs true binary search (spec 09 Q-11, QK-0229) | decided (project owner, 2026-12-05): (b) | (b) fix to true binary search (Rule 7 — avoids missing accounts ≥ 20 on SPV restore), pinning Go's miss beside dcr-purse's find |
| OQ3 | `cacheMissingCommitments` early `return nil` vs `continue` on >500 matching blocks (spec 09 Q-13, QK-0230) | decided (project owner, 2026-12-05): (b) | (b) fix to `continue` (Rule 7), pinned against Go |
| OQ4 | Discovered accounts' address buffers starting at `lastUsed = 0` vs sentinel `0xFFFFFFFF` (spec 09 Q-12, QK-0232 / QK-0258) | decided (project owner, 2026-12-05): (a) | (a) reproduce `lastUsed = 0` (Rule 1 — no funds lost, `getnewaddress` right after discovery observes it) |
| OQ5 | Stale `currentTxNtfn` accumulation after a failed `ChainSwitch` (spec 08 Q4, QK-0199; spec 09 Q-9, QK-0235) | decided (project owner, 2026-12-05): (b) | (b) discard accumulated notifications when `ChainSwitch`'s DB transaction rolls back (never emit notifications for a rolled-back reorg) |
| OQ6 | `NotificationServer`: `NewBalances` (spec 08 Q13, QK-0208) and `RemovedTransactionNotifications` (spec 08 Q17, QK-0212) | decided (project owner, 2026-12-05): (a) | (a) compute `NewBalances` from `purse-store` running sums (O(accounts), sorted by account) and keep `RemovedTransactionNotifications` |
| OQ7 | Short-chain ticket window in `ForUnspentUnexpiredTickets` (spec 07 Q-43 / spec 08 Q3, QK-0192 / QK-0198) and `TotalReceivedForAccounts` / `getreceivedbyaccount` (spec 08 Q2, QK-0197) | decided (project owner, 2026-12-05): (a) for both | (a) clamp `ForUnspentUnexpiredTickets`'s start height to `max(0, ...)` (keeping `GetTickets` negative-start semantics); keep `TotalReceivedForAccounts` LE order and fix Phase 7 `getreceivedbyaccount` lookup by `AccountNumber` |
| OQ8 | `listunspent` tie order (spec 07 Q-13, QK-0175) | decided (project owner, 2026-12-05): (a) | (a) deterministic tie-break (raw tx hash ascending within same height/second, Rule 3(a)), rather than porting Go 1.27's unstable pdqsort |
| OQ9 | Reorg back onto a detached transaction-less block stalling `RescanPoint` (spec 09 Q-21, QK-0231) | decided (project owner, 2026-12-05): (a) | (a) distinguish `Unscanned` (`None`) from `ScannedEmpty` (`Some(vec![])`) so re-attaching a detached empty block advances the marker |
| OQ10 | Carry-overs: `GetMainChainCFilters` detached start block (QK-0751, Phase 3 Verdict item 1) and `InsertMinedTx` into a stake-invalidated block (`PARITY.md` `purse-udb` item (2)) | decided (project owner, 2026-12-05): (b) and (a) | (b) keep `purse-udb::get_main_chain_cfilters` reproducing Go and validate main-chain membership in discovery's callers; keep `purse-udb`'s `Invalid` refusal for `InsertMinedTx` into a stake-invalidated block |
| OQ11 | Carry-over QK-0760 residual case: whether account 0 keeps legacy keys and rows after `UpgradeToSLIP0044CoinType` | decided (project owner, 2026-12-05): (a) | (a) keep the Phase 3 disposition (legacy key deleted and rows replaced, matching Go's post-upgrade filter behaviour) |
| OQ12 | Four small spec 06/09 details: `FetchMissingCFilters` op string (Q11c, QK-0142), `BlockNode` hash check (Q-2, QK-0228), `SetBirthStateAndScan` (spec 09 #10), `account-<n>` name collision (Q-51, QK-0249) | decided (project owner, 2026-12-05): all as recommended | bare `wallet.FetchMissingCFilters`; recompute `header.block_hash()` in `BlockNode::new`; port `SetBirthStateAndScan`; reproduce `Exist` on `account-<n>` collision |

---

## OQ1. Crate boundary: `purse-chain` vs `purse-wallet`

*In short:* [PARITY.md](PARITY.md) lists `purse-chain` for `chainntfns.go`,
`rescan.go`, `discovery.go`, `sidechains.go`, `difficulty.go`,
`checkpoints.go`, `validate`, and `deployments`, while Phase 4 placed
`unmined.rs` (the header-less half of `chainntfns.go`) inside `purse-wallet`.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- `chainntfns.go`, `rescan.go`, and `discovery.go` are methods on `*Wallet`
  that directly take `Wallet`'s `lockedOutpointMu`, `addressBuffersMu`,
  `store`, `manager`, `txStore`, and `NotificationServer`
  (`wallet/chainntfns.go:110`, `wallet/discovery.go:778-818`,
  `wallet/rescan.go:196`). Placing them in a separate crate would either
  create a crate cycle (`purse-wallet` ↔ `purse-chain`) or force exposing
  every internal lock and buffer field across crate boundaries.
- By contrast, `sidechains.go`, `difficulty.go` (pure header/difficulty
  math over a small `HeaderSource` trait), `checkpoints.go`, `validate`
  (cfilter v2 commitment and pre-DCP0005 cfilter hash), and `deployments`
  have no dependency on `Wallet` and form a clean, reusable chain-validation
  library.

Options:
- **(a)** Create `crates/purse-chain` for the pure, wallet-independent
  chain layer (`validate`, `deployments`, `checkpoints`, `sidechains`
  forest, `difficulty` EMA/ASERT/PoW/PoS over a `HeaderSource` trait), and
  keep all `Wallet`-bound methods (`ChainSwitch`, mined `AddTransaction`,
  `Rescan`, `DiscoverActiveAddresses`, `NotificationServer`, remaining
  `wallet.go` lifecycle/accounts/queries) in `crates/purse-wallet`
  depending on `purse-chain`.
- **(b)** Put all Phase 5 code in `crates/purse-wallet` with no
  `purse-chain` crate.

Recommendation: **(a)**. Clean crate layering with zero circular
dependencies, fast isolated header/difficulty tests in `purse-chain`, and
consistent with Phase 4's `unmined.rs` in `purse-wallet`. Work: slice P1.

## OQ2. Cfilter-based account discovery: broken halving probe vs true binary search (spec 09 Q-11, QK-0229)

*In short:* Go's SPV/cfilter account discovery does not perform a binary
search after account `2 * accountGapLimit`; it misses used accounts in
unprobed ranges ≥ 20 (for example accounts 30–31 at the default gap limit
of 10).

**Status: decided (project owner, 2026-12-05): option (b).**

Evidence:
- `wallet/discovery.go:516-534`: after scanning `[0, 2 * acctGapLimit)`,
  the fallback loop sets `lo = 2`, `hi = HardenedKeyStart / acctGapLimit`,
  and unconditionally sets `hi = mid - 1` on every iteration (never raising
  `lo`), probing only a fixed logarithmic sequence of segments ending in
  `..., [130,140), [70,80), [40,50), [20,30)`.
- `existsAddrIndexFinder.findLastUsedAccount` (`wallet/discovery.go:545-580`)
  performs a true binary search (`lo = mid + 1` when used, `hi = mid - 1`
  when unused).
- Under ADR-0013 (seed restore only), discovery is the only migration path
  for existing dcrwallet users; missing accounts ≥ 20 during an SPV restore
  leaves those accounts' funds unrecovered (ADR-0012 Rule 7).
- Brief Phase 5 exit: "restoring the same seed against the same scripted
  history finds, on both sides, the same accounts, last-used indexes and
  coin type, through both discovery variants".

Options:
- **(a)** Reproduce Go's broken halving probe so SPV discovery misses the
  same accounts Go misses.
- **(b)** Implement a true binary search (matching `existsAddrIndexFinder`'s
  bisection), as a Rule 7 fix recorded in `PARITY.md`. The Phase 5 exit
  differential matches Go on every account within Go's probed segments (all
  default/small/raised gap-limit cases) and includes a pinning test showing
  Go missing accounts 30–31 beside dcr-purse finding them.

Recommendation: **(b)**. Rule 7 exists specifically for funds-recovery
defects, and seed restore is dcr-purse's sole migration path. Work: slice P6.

## OQ3. `cacheMissingCommitments` early return on >500 matching blocks (spec 09 Q-13, QK-0230)

*In short:* during cfilter discovery, if a wallet has more than 500
matching blocks and any 500-block chunk is already cached, Go returns `nil`
instead of `continue`, skipping all remaining chunks.

**Status: decided (project owner, 2026-12-05): option (b).**

Evidence:
- `wallet/discovery.go:70-84`: inside `for i := 0; i < len(include); i += wire.MaxBlocksPerMsg`
  (`MaxBlocksPerMsg = 500`), if `len(fetchBlocks) == 0`, line 83 executes
  `return nil` instead of `continue`. Later chunks stay unfetched and
  `blockCache[hash]` reads as empty (no commitments), so ticket commitment
  addresses in later blocks can be missed (Rule 7).

Options:
- **(a)** Reproduce the early `return nil`.
- **(b)** Fix to `continue` (Rule 7), recorded in `PARITY.md` with a
  pinning test showing Go's early return on a >500-block fixture beside
  dcr-purse fetching the later chunk.

Recommendation: **(b)**. Straightforward Rule 7 fix; changes nothing for
≤ 500 matching blocks and prevents missed addresses on large wallets.
Work: slice P6.

## OQ4. Discovered accounts' address buffers starting at `lastUsed = 0` (spec 09 Q-12, QK-0232 / QK-0258)

*In short:* Go creates freshly discovered accounts' address buffers with
`lastUsed: 0` instead of the `^uint32(0)` sentinel, so an unused branch
hands out child 1 instead of child 0 until restart.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- `wallet/discovery.go:811-815` constructs `addressBuffer{branchXpub: ...}`
  with zero `lastUsed`; `wallet/cointype.go:53-55` and `wallet/wallet.go:5474`
  use `lastUsed: ^uint32(0)`.
- `wallet/discovery.go:921-935` only updates `lastUsed` when
  `props.LastUsedIndex + 1 > lastUsed + 1`, which is false when no address
  was used on that branch (`^uint32(0) + 1 == 0`, not `> 1`), leaving
  `lastUsed = 0` until restart.
- No funds are lost (child 0 is still inside the watched gap range), and an
  RPC client calling `getnewaddress` right after discovery sees the
  difference.

Options:
- **(a)** Reproduce `lastUsed = 0` (ADR-0012 Rule 1 — client-visible,
  no funds lost or stuck).
- **(b)** Initialize discovered buffers with the `None` (`0xFFFFFFFF`)
  sentinel so unused branches start at child 0 like `NextAccount` and
  `Open`, with a `PARITY.md` row.

Recommendation: **(a)**. Under ADR-0012 Rule 1, reproducing avoids an
unnecessary RPC-visible difference right after restore while losing
nothing. Work: slice P6.

## OQ5. Stale notification accumulation after a failed `ChainSwitch` (spec 08 Q4, QK-0199; spec 09 Q-9, QK-0235)

*In short:* `ChainSwitch` calls `notifyDetachedBlock` inside its write
transaction before checking whether the sidechain has strictly more work
(`newWork.Cmp(oldWork) != 1`). If the switch fails or rolls back, those
entries stay in `currentTxNtfn` and are emitted on the next successful
`ChainSwitch`.

**Status: decided (project owner, 2026-12-05): option (b).**

Evidence:
- `wallet/chainntfns.go:146-154`: `w.NtfnServer.notifyDetachedBlock(header)`
  runs for every main-chain block down to the fork height before the total
  work check at `:151-154` rejects a lower-work reorg.
- `wallet/notifications.go:314-316`: `currentTxNtfn` is cleared only inside
  `sendAttachedBlockNotification`, which is never reached when the database
  transaction returns an error (or when `watchHDAddrs` fails at
  `wallet/chainntfns.go:293-297`).
- A gRPC `TransactionNotifications` subscriber therefore receives phantom
  detached/attached block entries for a reorganisation that never committed.

Options:
- **(a)** Reproduce Go's stale `currentTxNtfn` across failed `ChainSwitch`
  calls.
- **(b)** Stage block/mined notifications locally during `ChainSwitch`'s
  write transaction (or clear `currentTxNtfn` whenever the transaction
  fails) so a rolled-back `ChainSwitch` never leaks phantom notifications
  into a later switch; record in `PARITY.md` and pin Go's leaked entries
  beside dcr-purse's clean state. (On a post-commit `watchHDAddrs` error,
  keep Go's error return while clearing staged notifications so they do not
  leak into a later switch.)

Recommendation: **(b)**. Emitting notifications for a rolled-back
reorganisation corrupts subscriber state, and clearing on rollback is a
clean, localized divergence. Work: slices P4 and P5.

## OQ6. `NotificationServer`: `NewBalances` (spec 08 Q13, QK-0208) and `RemovedTransactionNotifications` (spec 08 Q17, QK-0212)

*In short:* Go computes `TransactionNotifications.NewBalances` via a full
unspent scan even though gRPC drops it, and exposes
`RemovedTransactionNotifications` with no in-tree consumer.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- `wallet/notifications.go:183-204`, `:340`, `:349`: `totalBalances` scans
  `UnspentOutputs` to sum the total balance of accounts touched by the
  notification, and `flattenBalanceMap` returns them in Go map order.
  `internal/rpc/rpcserver/server.go:2398-2404` ignores `NewBalances`.
- Unlike dcrwallet's bbolt scan, `purse-store` maintains running balance
  sums (`balances` table), so reading per-account total balances is
  O(touched accounts) and takes microseconds.
- `RemovedTransactionNotifications` (`wallet/notifications.go:614-627`) is
  already wired into Phase 4's `NotificationSink` (`AbandonTransaction`)
  and `ChainSwitch` (`wallet/chainntfns.go:261-262`).

Options:
- **(a)** Compute `NewBalances` using `purse-store`'s running sums (sorted
  by account number per ADR-0012 Rule 3(a)) and keep
  `RemovedTransactionNotifications` on `NotificationServer`. Phase 5's
  notification comparison against Go compares every field (including
  `NewBalances` as a set/sorted list and removed-tx notifications).
- **(b)** Leave `NewBalances` empty and/or drop
  `RemovedTransactionNotifications`.

Recommendation: **(a)**. With `purse-store`'s running sums, `NewBalances`
is virtually free, and keeping both makes Phase 5's notification
differential complete with no masked-out fields. Work: slice P4.

## OQ7. Short-chain ticket window (`ForUnspentUnexpiredTickets`, spec 07 Q-43 / spec 08 Q3) and `TotalReceivedForAccounts` / `getreceivedbyaccount` (spec 08 Q2)

*In short:* two upstream bugs in wallet queries with externally visible
effects.

**Status: decided (project owner, 2026-12-05): option (a) for both.**

Evidence:
1. **`ForUnspentUnexpiredTickets` (QK-0192, QK-0198):**
   `wallet/wallet.go:5734-5741` passes `startBlockNum = tip - (TicketExpiry + TicketMaturity - 8)`
   to `GetTickets`. Whenever `tip < 392` (simnet/regnet), `6,152`
   (testnet3), or `41,208` (mainnet), `startBlockNum` is negative, which
   `RangeTransactions` treats as "unmined first, then backward from
   `0x7FFFFFFF` down to `tip`" — scanning **only the tip block** and hiding
   all earlier live/immature tickets from `UnprocessedTickets`,
   `ProcessedTickets`, and VSP vote-choice updates on young chains and
   simnet.
2. **`TotalReceivedForAccounts` / `getreceivedbyaccount` (QK-0197):**
   `wallet/wallet.go:4470-4480` returns accounts in bbolt 4-byte
   little-endian key order (`0, 0x80000000, 256, 1, ...`), which
   `listreceivedbyaccount` exposes directly. JSON-RPC
   `getreceivedbyaccount` (`internal/rpc/jsonrpc/methods.go:2415-2419`)
   then indexes that slice by account number (`accounts[account]`),
   returning the **wrong account's received total** whenever an imported
   xpub account or ≥ 257 BIP0044 accounts exist.

Options:
- For `ForUnspentUnexpiredTickets`: **(a)** clamp `startBlockNum` to
  `max(0, ...)` (Rule 7 / young-chain & simnet correctness; `GetTickets`
  and `RangeTransactions` keep negative-start semantics for gRPC callers
  that pass negative heights), recorded in `PARITY.md` and pinned against
  Go; **(b)** reproduce Go's negative start.
- For `TotalReceivedForAccounts`: **(a)** keep Go's bbolt LE order in
  `TotalReceivedForAccounts` (so `listreceivedbyaccount` matches Go
  byte-for-byte) and fix JSON-RPC `getreceivedbyaccount` in Phase 7 to look
  up the matching `AccountNumber` instead of indexing by position (with a
  `PARITY.md` row in Phase 7); **(b)** reproduce `getreceivedbyaccount`'s
  wrong-account bug too.

Recommendation: **(a) for both.** Clamping `ForUnspentUnexpiredTickets` to
height 0 fixes simnet/young-chain ticket visibility without breaking
`GetTickets`'s negative-height API, and keeping `TotalReceivedForAccounts`
in LE order preserves `listreceivedbyaccount` parity while letting Phase 7
fix `getreceivedbyaccount`'s wrong-account lookup cleanly. Work: slice P3
(and Phase 7 for `getreceivedbyaccount`).

## OQ8. `listunspent` tie order (spec 07 Q-13, QK-0175)

*In short:* `ListUnspent` sorts credits with Go's unstable `sort.Sort`,
whose comparator treats different transactions in the same block (or
unmined in the same second) as equal.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- `wallet/wallet.go:3435-3470`, `:3491`: `sort.Sort(sort.Reverse(creditSlice(unspent)))`
  orders unmined first (by receive timestamp descending), then mined by
  block height descending, and credits of the same transaction by output
  index descending (`Reverse` of `Less`), leaving distinct transactions at
  the same height/second tied. Go's doc comment explicitly disclaims that
  tie order ("not guaranteed to be sorted by the order they appear in the
  block").
- Reproducing Go's exact tie order requires porting Go 1.27's exact
  unstable pattern-defeating quicksort (`sort.pdqsort`) and changes whenever
  Go updates `sort`.

Options:
- **(a)** Keep Go's exact primary ordering (unmined newest-first, mined
  highest-block-first, same-tx output-index descending) and break
  same-height/same-second ties deterministically by raw transaction hash
  ascending (bbolt/store order; ADR-0012 Rule 3(a)), recorded in
  `PARITY.md`. In the Phase 5 oracle differential, compare primary order
  strictly and same-height/same-second tie groups as sets.
- **(b)** Port Go 1.27's exact `sort.pdqsort` so even unstable ties match
  Go 1.27's exact permutation.

Recommendation: **(a)**. Directly follows ADR-0012 Rule 3(a) for
unspecified/runtime-dependent tie order; Go itself disclaims it. Work:
slice P3.

## OQ9. Reorg back onto a detached transaction-less block stalling `RescanPoint` (spec 09 Q-21, QK-0231)

*In short:* in RPC mode, reorging off a block with no wallet transactions
and later reorging back onto it leaves `RelevantTxs == nil`, stalling the
processed-blocks marker permanently until a manual rescan.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- `wallet/chainntfns.go:164-166`: detached nodes receive
  `n.RelevantTxs = removedTxs[*n.Hash]`, which is `nil` (not `[]*MsgTx{}`)
  when the block had no wallet transactions.
- When RPC mode later re-attaches that block, `AddBlockNode` ignores the
  fresh node as a duplicate and keeps the old detached node
  (`wallet/sidechains.go:88-102`, `chain/sync.go:874-883`).
- `ChainSwitch`'s marker-advance loop (`wallet/chainntfns.go:212-239`)
  treats `n.RelevantTxs == nil` as "not scanned" and stops, leaving
  `RescanPoint` non-nil indefinitely (disabling incremental address
  watching and keeping the ticket buyer idle until a rescan runs).

Options:
- **(a)** Represent `BlockNode.relevant_txs` as `Option<Vec<MsgTx>>`
  (`None` = unscanned, `Some(vec![])` = scanned with no relevant txs) and
  set detached nodes with no removed transactions to `Some(vec![])` so
  re-attaching them advances the processed-blocks marker normally; record
  in `PARITY.md` and pin Go's stalled `RescanPoint` beside dcr-purse's.
- **(b)** Reproduce Go's `nil` stall.

Recommendation: **(a)**. Clean Rule 7 / availability fix with an obvious
representation in Rust (`Option<Vec<_>>`). Work: slice P5.

## OQ10. Carry-overs: `GetMainChainCFilters` detached start block (QK-0751) and `InsertMinedTx` into a stake-invalidated block

*In short:* two Phase 3 `purse-udb` carry-overs explicitly deferred to
Phase 5.

**Status: decided (project owner, 2026-12-05): option (b) for QK-0751, option (a) for `InsertMinedTx`.**

Evidence:
1. **QK-0751 (`PHASE3-EXIT.md`, Verdict item 1, decided 2026-11-29 to
   settle in Phase 5):** `udb.Store.GetMainChainCFilters`
   (`wallet/udb/txmined.go:499-543`) reads the start block's height from
   the `h` bucket without checking that the start block is in the main
   chain (unlike `GetMainChainBlockHashes`). Its only callers are
   `wallet/discovery.go:185-196` (`addrFinder.find`, which panics with
   negative `make` length when a detached start block is ≥ 2 blocks above
   tip) and `:399` (`filterBlocks`). Phase 3's pinned `28-txstore-chain`
   script and frozen vectors currently exercise `GetMainChainCFilters`
   reproducing Go.
2. **`InsertMinedTx` of an unmined regular tx into a stake-invalidated
   block (`PARITY.md`, `purse-udb` transaction store item (2), decided
   2026-11-24 to revisit in Phase 5 with rescan):** Go panics
   (`unimplemented: moveMinedTx called on a stake-invalidated tx`);
   `purse-udb` refuses with `Invalid` (writing nothing).

Options:
- For QK-0751: **(a)** add the main-chain check in
  `purse_udb::TxStore::get_main_chain_cfilters` itself (updating Phase 3's
  `28-txstore-chain` differential to pin the divergence); **(b)** keep
  `purse-udb`'s `get_main_chain_cfilters` reproducing Go (leaving Phase 3's
  pinned vectors untouched) and check main-chain membership in discovery's
  callers (`addrFinder.find` and `filterBlocks`), returning `Invalid`
  `"block <hash> not in main chain"` and eliminating `addrFinder.find`'s
  panic (Rule 2).
- For `InsertMinedTx` into a stake-invalidated block: **(a)** keep
  `purse-udb`'s `Invalid` refusal (writing nothing), matching Go's own
  unimplemented status without panicking; **(b)** move the unmined regular
  tx directly into the invalidated tables.

Recommendation: **(b)** for QK-0751 (guard in discovery's callers,
preserving Phase 3's pinned `udb` vectors while eliminating both the panic
and silent wrong-branch filter scans in discovery) and **(a)** for
`InsertMinedTx` (keep the `Invalid` refusal; rescan skips disapproved
regular trees via `BlockMeta`, as Go does). Work: slices P5 and P6.

## OQ11. Carry-over QK-0760 residual case: account 0's legacy keys and rows after `UpgradeToSLIP0044CoinType`

*In short:* decided 2026-11-22 (Phase 0 exit) to revisit in Phase 5 when
`Wallet::upgrade_to_slip0044_coin_type`, discovery, and `watchHDAddrs` are
all in place.

**Status: decided (project owner, 2026-12-05): option (a).**

Evidence:
- Phase 3's `purse-udb` upgrade deletes the legacy coin-type key and
  re-derives account 0's rows under SLIP0044 (`QUIRKS.md`, QK-0760), fixing
  Go's bug where pre-upgrade legacy rows resolved to the wrong SLIP0044
  private key.
- Just like Go (whose `watchHDAddrs` derives only from the current xpubs),
  a late payment to a pre-2017 legacy address after the upgrade is neither
  watched nor recognised until the seed is restored again.
- Keeping account 0's legacy keys and legacy rows active alongside SLIP0044
  would require a second key set for account 0 in `purse-store`,
  `purse-udb`, ADR-0001's logical export, `PrivateKey`, and `watchHDAddrs`.

Options:
- **(a)** Keep the Phase 3 disposition (legacy key deleted, rows replaced,
  `Wallet::upgrade_to_slip0044_coin_type` updates account 0's address
  buffers as `wallet/cointype.go:23-58` does).
- **(b)** Add a dual legacy + SLIP0044 key set on account 0 across store,
  export, and `watchHDAddrs`.

Recommendation: **(a)**. No regression from Go, keeps QK-0760's wrong-key
fix intact, and avoids schema/export complexity for a retired pre-2017 coin
type. Work: slice P2.

## OQ12. Four small spec 06/09 parity details

*In short:* four localized questions from specs 06 and 09 bundled for a
single decision.

**Status: decided (project owner, 2026-12-05): all four as recommended.**

1. **`FetchMissingCFilters` op string (spec 06 Q11c, QK-0142).**
   `wallet/wallet.go:1423-1428` formats `wallet.FetchMissingCFilters(%v)`
   with the `NetworkBackend` value, which for `chain.Syncer` dumps a Go
   struct containing runtime pointers (unreproducible).
   - Recommended: fixed op string `wallet.FetchMissingCFilters` (recorded
     in `PARITY.md`).
2. **`BlockNode` header-hash verification (spec 09 Q-2, QK-0228).**
   `wallet/difficulty.go:884` checks V1 PoW against the caller-supplied
   `BlockNode.Hash` without verifying `header.block_hash() == hash`.
   - Recommended: recompute `header.block_hash()` in `BlockNode::new` (no
     difference for honest peers; prevents forged PoW hash mismatches).
3. **`SetBirthStateAndScan` (spec 09 §12 item 10).**
   `wallet/rescan.go:532` has no caller outside `wallet/wallet_test.go:147`
   (`TestSetBirthStateAndScan`), which tests resolving a birthday by height
   or timestamp against stored headers.
   - Recommended: port `SetBirthStateAndScan` so upstream
     `TestSetBirthStateAndScan` ports verbatim.
4. **`account-<n>` name collision during discovery (spec 09 Q-51, QK-0249).**
   `wallet/discovery.go:785-789` unconditionally calls
   `NewAccount("account-<n>")` and aborts discovery with `Exist` if an
   existing account of a different number was manually given that name.
   - Recommended: reproduce Go's `Exist` error (ADR-0012 Rule 1).

---

## Phase 5 work slices

### What is built

| Slice | Status | What landed |
|---|---|---|
| P0 | signed (`b22acbd`) | Open-question triage of specs 06–09 and carry-overs (`docs/PHASE5-QUESTIONS.md` + dated notes in specs 06–09 and brief); all 12 questions OQ1–OQ12 decided by project owner (2026-12-05, all recommendations accepted). |
| P1 | signed (`0abfc53`) | `crates/purse-chain` (`validate`, `deployments`, `checkpoints`, `sidechains`, `difficulty`) + `tools/oracle/cmd/chain`: upstream `TestPruneChainFromSRT`, unit tests, and 7 live Go oracle differentials across `simnet`, `regnet`, `mainnet`, and `testnet3` (unmodified + scaled EMA→ASERT transitions). |
| P2 | signed (`31ba1bd`) | `crates/purse-wallet` lifecycle, accounts, policies, and block/filter readers (`accounts.rs`, `chain_read.rs`, `policies.rs`, `Wallet::open` completion with `DifficultyValidator`, invalid-checkpoint rollback, persisted stake settings, and `check_integrity`; `NotificationSink::account_properties`; upstream `TestVotingXprivFromSeed` & `TestSetBirthStateAndScan`, `tests/p2_lifecycle.rs`, and 3 live Go oracle differentials in `tests/p2_oracle.rs` via `tools/oracle/cmd/chain`). |
| P3 | signed (`ca42740`) | `crates/purse-wallet` query methods (`queries.rs`, `tickets_utxos.rs`: `TxBlock`, `TxConfirms`, `GetTransactionsByHashes`, `TransactionSummary`, `GetTransactions`, `ListSinceBlock`, `ListTransactions`, `ListAllTransactions`, `ListAddressTransactions`, `ListTransactionDetails`, `Spender`, `UnminedTransactions`, `SortedActivePaymentAddresses`, `TotalReceivedForAccounts`, `TotalReceivedForAddr`, `OutputInfo`, `UnspentOutput`, `UnspentOutputs`, `ListUnspent` with OQ8 (a) deterministic tie-break, `GetTicketInfo`/`GetTicketInfoPrecise`, `GetTickets`/`GetTicketsPrecise`, `ForUnspentUnexpiredTickets` with OQ7 (a) short-chain clamp, `StakeInfo`/`StakeInfoPrecise`); 25 `wallet.*` query ops in `tools/oracle/cmd/oprunner/ops_wallet_query.go` & `crates/purse-udb/tests/support/runner/queryops.rs`; full 18-shape `wallet`-level query sweep (`wallet_shape_sweep_matches_go`: 2,778 shape ops + 3,302 query ops equal) + OQ7 (a) short-chain pinning test (`for_unspent_unexpired_tickets_clamps_where_go_walks_backward`). |
| P4 | signed (`0a9f146`) | `crates/purse-wallet` `NotificationServer` (`notifications.rs`, `ctx.rs::after_func`, wired into `Wallet::ntfn_server`, `unmined.rs`, `createtx.rs`, `accounts.rs`): ADR-0015 / D11 byte-counted per-client caps (8 MiB) and global budget (256 MiB) with single-charged RAII `NotificationItem`s and drop-furthest-behind overflow (`ResourceExhausted` / QK-0737); rendezvous `MainTipChangedNotifications` for in-process ticket buyer (ADR-0015 item 8); non-blocking `ConfirmationNotifications` with scoped-thread `process`, QK-0529 empty tip batch, Go `swap_remove` `Watch` order, and `Ctx::after_func` cancellation; OQ5 (b) `discard_staged_tx_notification`; OQ6 (a) `NewBalances` from `purse-store` running sums (sorted ascending by account) & `RemovedTransactionNotifications`. Verified by `tests/p4_notifications.rs` (7 tests covering all ADR-0015 concurrency/overflow/rendezvous properties) and live Go oracle differential `tests/p4_oracle.rs` (`wallet.p4.notifications` via `tools/oracle/cmd/chain`) across all four networks. |
| P5 | signed (`c9f2c89`) | `crates/purse-wallet` chain processing & mined transaction ingestion (`chain_proc.rs`, `unmined.rs` mined branch, `wallet.rs::clear_recently_published`) + `crates/purse-export-check` ADR-0019 FB6 `[cfilters]` export projection (`Export::project_cfilters_fb6`): `ChainSwitch` / `ChainSwitchReceived`, `EvaluateBestChain`, mined & non-main-chain `AddTransaction` (reproducing QK-0241 / QK-0251), processed-blocks marker, unmined pruning + VSP ticket deletion, OQ5 (b) rollback notification discard, OQ9 (a) scanned-empty detached block preservation (`Some(vec![])` vs `None`), and ADR-0019 FB11/FB12/FB13 birthday filter resolution (local genesis filter + backend pre-fetch for stored filterless birthday blocks + filterless detached block rebuild). Verified by `tests/p5_chain_proc.rs` (5 tests including upstream `TestReorg`), `purse-export-check` FB6 unit test, and live Go oracle differential `tests/p5_oracle.rs` (`wallet.p5.chain_switch` via `tools/oracle/cmd/chain`) across all four networks (parity + OQ5 (b) and OQ9 (a) pinning). |
| P6 | signed (`23558bc`) | `crates/purse-wallet` rescan (`rescan.rs`: `RescanFilter`, `RescanProgress`, `Rescan`, `RescanFromHeight`, `RescanProgressFromHeight`, ADR-0019 FB2 / FB3 `cfilter_v2_or_fetch` & `load_main_chain_cfilters` on-demand below-birthday filter fetch without persisting) and account/address discovery (`discovery.rs`: `DiscoverActiveAddresses` in both exists-address-index via `UsedAddressesQuerier` and committed-filter SPV variants, legacy-to-SLIP0044 auto-upgrade, `Config::disable_coin_type_upgrades`, OQ2 (b) true binary search, OQ3 (b) `continue` past 500 matching blocks, OQ4 (a) `lastUsed = 0` on newly discovered accounts, OQ10 (b) main-chain start-block check, OQ12 item 4 `account-<n>` collision, QK-0255 lock order). Verified by upstream `TestDiscoveryCursorPos` (`discovery.rs`), `tests/p6_rescan_discovery.rs` (6 integration tests), and live Go oracle differential `tests/p6_oracle.rs` (`wallet.p6.rescan_discovery` via `tools/oracle/cmd/chain`) across all four networks (exists-address + rescan + cfilter parity + live OQ2 (b) and OQ3 (b) pinning). |
| P7 | signed (`5b45993`) | Phase 5 `oprunner` wallet-session ops (`tools/oracle/cmd/oprunner/ops_wallet_phase5.go` & `crates/purse-udb/tests/support/runner/phase5ops.rs`: `wallet.next_account`, `wallet.rename_account`, `wallet.main_chain_tip`, `wallet.block_in_main_chain`, `wallet.rescan_point`, `wallet.chain_switch`, `wallet.rescan_from_height`, `wallet.discover_active_addresses`, `wallet.backend_script_block`, `wallet.backend_script_rescan`, `wallet.backend_script_used_addrs`, `wallet.ntfn_subscribe`, `wallet.ntfn_drain`, plus `wallet.open` `disable_coin_type_upgrades` and `ScriptedBackend` block/rescan/used-addr replay), Go corpus script `23-wallet-phase5.json` (`go_corpus_scripts_match_go`: 21 whole scripts / 988 ops equal), `NotificationServer::close` on `Wallet::drop`, `purse_udb::export` `havecfilters raw=00` fix when missing, ADR-0002 open item 3 (`reopen_after_every_write` smoke test in CI + `nightly_reopen_after_every_write_matches_go` in `.github/workflows/nightly.yml`), and ADR-0002 open item 4 (`wallet.p7.missing_cfilters` in `tools/oracle/cmd/chain/p7.go` + `crates/purse-wallet/tests/p7_missing_cfilters_oracle.rs` across all four networks covering genesis-birthday missing-cfilters parity, logical exports, bad-commitment handling, and ADR-0019 FB9 (a) / FB6 resolved-birthday divergence). |
| P8 | signed (`c7fdc73`) | Phase 5 exit scenario differentials (`tools/oracle/cmd/chain/p8.go` + `crates/purse-wallet/tests/p8_exit_scenarios_oracle.rs`, plus transition-boundary negative cases in `crates/purse-chain/tests/oracle.rs`): (1) `simnet_history_reorg_tickets_votes_revocations_matches_go` (`wallet.p8.simnet_history`) replays a recorded 20-block simnet history with two accounts, regular spends, tickets (`SStx`), votes (`SSGen`), revocations (`SSRtx`), a competing-fork reorg, an unmined double-spend eviction, an abandoned tx (`RemovedTransactionNotification`), and `RescanFromHeight(0)` in both genesis-birthday mode (exact Go/Rust equality on all four notification streams, balances, `StakeInfo`, and observable logical exports) and post-genesis height-3 birthday mode (ADR-0019 FB2/FB3 on-demand below-birthday filter fetch during rescan + `Export::project_cfilters_fb6()` export equality); (2) `same_seed_restore_discovery_matrix_matches_go` (`wallet.p8.same_seed_restore`) restores fresh wallets from the same seed across both discovery variants (exists-address index and committed filters) and four matrix cases (default gap `20/10` with SLIP0044 auto-upgrade, default gap `20/10` preserving legacy coin type, small gap `5/3` cutoff, and raised gap `35/15` past defaults), verifying equal `CoinType`, account properties/indexes, balances, and observable logical exports (pinning QK-0760 / OQ11 (a) on legacy-to-SLIP0044 auto-upgrade); (3) mainnet/testnet3 header validation (`purse-chain/tests/oracle.rs`) strengthened with ASERT transition-block bad-bits and post-transition BLAKE3 PoW checks on both networks (alongside P3's completed 18-shape `wallet`-level query sweep). |
| P9a | signed (`f29f3f6`) | ADR-0014 R1–R3 discovery & GCS v2 matcher (`crates/purse-wallet/src/{discovery.rs,gcs_fast.rs}`: shared main-chain cfilters and block-commitment cache across account/address discovery and legacy-to-SLIP0044 auto-upgrade, batched not-found bisection replay, and zero-`unsafe` `PreparedFilterScripts` / `match_cfilters_v2_into` with 4-way SoA SipHash-2-4 and stack-decoded Golomb-Rice pre-filters tested against `dcroxide-gcs`) + Go/Rust `restore.discovery`, `restore.rescan`, and `restore.discovery_rescan` workloads in `crates/purse-bench/src/restore.rs` and `tools/oracle/cmd/bench/restore.go` with fixture/state cross-checks and Linux `RssAnon` peak sampling. |
| P9b | signed (`1e5c7d6`) | Phase 5 dedicated-machine run of record on quiet `machine d1` at clean checkout `f29f3f6` (`--runs 5 --reps 1 --cpus 12-15 --only restore.`, 3 `CHECK` hashes equal across all 10 processes), recorded in `docs/bench-ledger.md` and `docs/adr/0014-performance.md` ("Phase 5's run of record"): `restore.discovery` 0.231× (4.34× faster), `restore.rescan` 0.162× (6.16× faster), `restore.discovery_rescan` 0.223× (4.49× faster against ≥ 3×), peak anonymous RSS 0.961× (53,956 vs 56,128 KiB; `VmHWM` 0.445×). |
| P10 | signed (`closed`, 2026-12-06) | `fuzz/Cargo.lock` synced (`6eeb505`), full local workspace run of record (`1,174` tests passed, 0 failed), GitHub Actions run `47606249777` at `6eeb505` green across all 15 jobs (Linux x86-64, Linux arm64, macOS, Windows, overflow-checks-off, lint, deny, docs, oracle, pinmove, fuzz smoke, bench-gate, constant-time, mixsolver speed gate, FLINT), and exit record written in [PHASE5-EXIT.md](PHASE5-EXIT.md). **Phase 5 closed by the project owner on 2026-12-06**, promoting `purse-chain` to `pinned` in [PARITY.md](PARITY.md). |

### Planned slices

- **P0:** Open-question triage of specs 06, 07, 08, 09 and carry-overs
  (this document + dated notes in specs 06–09).
- **P1:** `crates/purse-chain` (decided OQ1 (a)): `validate`, `deployments`,
  `checkpoints`, `sidechains` (`BlockNode`, `Forest`, upstream
  `TestPruneChainFromSRT`), and `difficulty` (EMA, ASERT via
  `dcroxide-standalone`, PoW V1/V2, PoS stake difficulty `DCP0001`), with
  mainnet and testnet3 header-range differentials against Go covering both
  difficulty algorithms and the transition.
- **P2:** Wallet lifecycle, accounts, policies, and filter/block readers in
  `crates/purse-wallet` (`Open` completion + optional `check_integrity`,
  `NextAccount`, `RenameAccount`, imports, `UpgradeToSLIP0044CoinType`,
  passphrase changes, `ConvertToWatchingOnly`, `NeedsAccountsSync`,
  `AccountProperties`/`Accounts`/`AccountBalances`, `SetBirthState`,
  `SetBirthStateAndScan`, `BlockHeader`/`CFilterV2`/`RangeCFiltersV2`/
  `ImportCFiltersV2`/`FetchMissingCFilters`/`BlockLocator`, agenda/treasury
  policies; upstream `TestVotingXprivFromSeed`, `TestSetBirthStateAndScan`).
- **P3:** Wallet query methods (`ListTransactions`, `GetTransactions`,
  `GetTransaction`, `ListSinceBlock`, `ListUnspent`,
  `ListAddressTransactions`, `TotalReceivedForAccounts`, `TxConfirms`,
  `GetTickets`, `ForUnspentUnexpiredTickets`, `StakeInfo`,
  `StakeInfoPrecise`, `UnspentOutputs`, `UnminedTransactions`,
  `OutputInfo`, `TransactionSummary`) and the `wallet`-level query sweep
  over Phase 3's wallet shapes.
- **P4:** `NotificationServer` (ADR-0015 / D11: bounded per-client queues,
  global budget, drop-furthest-behind overflow, `TransactionNotifications`,
  `AccountNotifications`, `MainTipChangedNotifications`,
  `ConfirmationNotifications`, `RemovedTransactionNotifications`) wired
  into `Wallet` and compared against Go's notification sequences.
- **P5:** Chain processing and transaction ingestion (`ChainSwitch`, mined
  `AddTransaction`, `EvaluateBestChain`, `RescanPoint`, processed-blocks
  marker, ADR-0019 FB11/FB12/FB13 rules + genesis filter + FB6 `[cfilters]`
  export projection; upstream `TestReorg`).
- **P6:** Rescan (`Rescan`, `RescanFromHeight`, ADR-0019 on-demand filter
  fetch below birthday) and account/address discovery
  (`DiscoverActiveAddresses` — exists-address index and committed-filter
  variants, default/small/raised gap limits; upstream
  `TestDiscoveryCursorPos`).
- **P7:** Oracle runner (`tools/oracle/cmd/oprunner`) Phase 5 wallet ops,
  notification capture/comparison, scripted backend replay, ADR-0002 open
  item 4 (missing-cfilters state against Go), and ADR-0002 open item 3
  (`rt.reopen` after every write in nightly CI job).
- **P8:** Phase 5 exit scenario differentials (recorded simnet chain
  history with reorgs/tickets/votes/revocations → equal exports + equal
  notifications; mainnet/testnet3 header validation; same-seed restore
  across both discovery variants and gap limits; `wallet`-level query
  sweep on Phase 3 shapes).
- **P9:** ADR-0014 Phase 5 benchmark workloads and run of record
  (discovery + rescan from genesis on a mainnet-scale scripted backend:
  ≥ 3× faster than Go on local work, no slower on discovery, rescan, or
  peak memory; timed run of record on owner go-ahead).
- **P10:** 4-platform CI green and `docs/PHASE5-EXIT.md`.
