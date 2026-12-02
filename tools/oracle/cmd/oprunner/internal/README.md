# oprunner copies

The operation-script runner (`cmd/oprunner`) must run dcrwallet's
`wallet/udb` and `wallet` packages with injected randomness, clock and
processor count. They read `github.com/decred/dcrd/crypto/rand`,
`time.Now()` and `runtime.NumCPU()` (udb also through `kdf`) directly, and
the oracle is built with a plain `go build` in this module, so neither a
module replacement nor `-overlay` can reach them. The runner links copies
instead:

| Directory | Upstream | Changed |
| --- | --- | --- |
| `wallet` | `decred.org/dcrwallet/v5/wallet`, every non-test file | imports of `udb`, `txauthor`, `compat`, `loggers` and `rand` point here (14, 3, 4, 2 and 3 files); the 15 `time.Now()` calls are `seam.Now()` (`chainntfns.go` 3, `createtx.go` 7, `feepayment.go` 3, `rescan.go` 1, `wallet.go` 1); the 4 `runtime.NumCPU()` calls are `seam.NumCPU()` (`discovery.go` 3, `wallet.go` 1); `chainntfns.go` and `rescan.go` drop their then unused `time` import, `discovery.go` and `wallet.go` their `runtime` import |
| `udb` | `decred.org/dcrwallet/v5/wallet/udb`, every non-test file | imports of `snacl`, `compat`, `kdf`, `txauthor` and `rand` point here; `time.Now()` is `seam.Now()` in `addressdb.go` and `txdb.go`; `addressdb.go` drops its then unused `time` import |
| `txauthor` | `wallet/txauthor`, every non-test file (`author.go`) | the `rand` import points here |
| `snacl` | `wallet/internal/snacl/snacl.go` | the `rand` import points here |
| `compat` | `internal/compat/compat.go` | nothing (an internal package cannot be imported from this module) |
| `loggers` | `internal/loggers/loggers.go` | nothing (likewise internal) |
| `kdf` | `kdf/kdf.go` | `runtime.NumCPU()` is `seam.NumCPU()` |
| `rand` | `github.com/decred/dcrd/crypto/rand` v1.0.1: `default.go`, `doc.go`, `uniform.go` | nothing; `prng.go` here is not a copy but the seeded stream that replaces upstream's `prng.go` and `prng_arc4random.go` |
| `seam` | — | the injected clock and processor count |

The `wallet` directory also holds one file that is not a copy,
`purse_helpers.go` (2026-12-02): test helpers that export the copied
package's private functions to the runner by calling them, or repeat, token
for token, statements that are inline in a function no helper can call.
`IndividualSplit` calls `individualSplit`, and `NeededPerTicket` repeats
`purchaseTickets`' per-ticket amount, for `wallet.individual_split`
(`../ops_wallet_split.go`). The file is listed by name in the `own` field
of the copy's entry in `../copies_test.go`, as `rand/prng.go` is in its
own; it changes no copied file, the seam scan below reads it with the
copies, and a test (`../ops_wallet_split_test.go`) holds the repeated
statements to the copy's.

The `udb` copy imports the `txauthor` copy so that the `InputDetail`
values its input sources return are of the type the `wallet` copy hands
to `txauthor`.

The runner's wallet session (`wallet.open` to `wallet.close`,
`../ops_wallet.go`) runs the `wallet` copy over the runner's database
handle. Its address rows therefore carry the injected clock through the
`udb` copy's `seam.Now()`, which before the copy took a `walletdb`
interposer on the unmodified package, and its `Manager`'s 32-byte
passphrase-hasher key comes from the seeded stream, as do the 32-byte
hasher keys of the accounts with their own passphrase, which `Open` loads
for the address buffers: each `wallet.open` record counts `drawn` 32 for
the first and 32 for each of those, where `wallet.close` counts 32. The
session's lock and outpoint-lock operations (`../ops_wallet_lock.go`) and
the recording network backend `wallet.open` may install are on the copy
too. The runner
still links the unmodified `udb` (and through it the unmodified
`txauthor`, `snacl`, `kdf` and `compat`) for the exporter
(`../../../internal/walletexport`), which reads snapshots only.

Each copied file keeps its upstream copyright and license header.
`../copies_test.go` fails unless every copy equals the upstream file of the
module version `go.mod` pins, as found in the module cache, after exactly
the listed rewrites (each with its expected count) and a gofmt pass, and
unless each directory holds nothing else but the files it lists as its
own (`rand/prng.go` and `wallet/purse_helpers.go`). The counts cover only the files
a rewrite names, so a second test parses every copied file and fails on
any reference to `time.Now`, `time.Since`, `time.Until` or
`runtime.NumCPU`, and on any import of `crypto/rand`, `math/rand`,
`math/rand/v2` or an unrewritten `github.com/decred/dcrd/crypto/rand`.
Two exceptions are listed and counted: `rand/uniform.go` imports the
standard `crypto/rand` for `rand.Int` with the seeded generator as its
reader, and `wallet/createtx.go` keeps one `time.Until`, the trickle timer
of a mixed ticket purchase, which paces publication and writes nothing.
Neither test can see the unmodified dependencies the copies call; the
header of `../copies_test.go` holds the hand audit of those at the pin
(every package outside the standard library the copies reach, mixing,
the VSP client and the dcrd RPC transport among them). A third test scans
each of them again and fails unless it finds exactly the sources the
audit's table lists, by file, enclosing function and what each is
(`time.Now`, an import of `crypto/rand`, and so on): a dependency change
that adds or removes a source, moves one to another file or function, or
replaces one with another fails there. A change that leaves every
function's sources as they were but changes what reaches them (a new
caller, a clock read moved within its function) passes it, so a pin move
or dependency bump still needs the audit's reasons re-read for every
package it changes. Run them with

```sh
go test ./cmd/oprunner
```

To move the pin, bump `go.mod`, regenerate the copies with
`PURSE_REGEN_COPIES=1 go test ./cmd/oprunner -run TestCopiesAreVerbatim`,
review the diff and any count or source the tests report as changed (a
new clock read or randomness draw upstream, in a copy or a dependency),
repeat the dependency audit for every package that changed (the test's
failure prints the package's new table entry, to paste once the audit is
repeated), and run the tests again.
