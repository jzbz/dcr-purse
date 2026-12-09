# Benchmark ledger

Every performance number dcr-purse relies on, against the Go reference,
keyed by machine, commits and workload, so that any two measurements can be
compared, or ruled incomparable, after the fact. Prose elsewhere (the
brief, ADRs, the README) cites these entries; this file is the record
(ADR-0014, section 4, "Ledger"). The rules are dcroxide's
(`docs/bench-ledger.md` there), with Go in the same session.

## Rules

- **Append only.** Entries are added, never rewritten. A correction or a
  later finding is a dated note appended under the entry it concerns.
- **What an entry names:** the machine (table below) and what else it was
  doing; the dcr-purse commit measured (or the commit it sits on plus the
  uncommitted change it measures); the Go reference (dcrwallet's parity
  commit, the Go release and the module versions the Go side reported);
  the dcroxide revision; the Rust toolchain and profile; every other
  version that bears on the result (for the store, the redb release); the
  workloads and their inputs; the command; and the raw files the figures
  come from.
- **Go and Rust in one session.** Both sides run on the same machine in
  one session, alternating process by process (Rust then Go, then Go then
  Rust, and so on), at least 3 processes per side. A process reports, per
  workload, the median of its timed repetitions; an entry reports the
  median of those per side and their range (least to greatest), and the
  ratio of Rust's median to Go's (below 1, Rust is faster). Best runs are
  never reported.
- **Rust against Rust.** Where no Go side runs (one layout or build of
  dcr-purse against another, as the store's measurements compare), an
  entry reports the median and range of at least three runs and says that
  Go was not run.
- **Same inputs, checked.** A session counts only if every output the two
  sides cross-check (`CHECK` lines: keys, addresses, digests, sealed
  boxes, and a digest of each solver instance's roots) is equal in every
  process; `purse-bench drive` refuses the session otherwise. The solver
  workloads' `CHECK` covers the instance both sides solve, not the
  solvers' output (the Go side may be built without FLINT and then prints
  none); each side holds its own solver's roots to the instance's, value
  by value, before timing it.
- **Load is stated.** A shared or loaded machine is said to be one, with
  the load averages the driver recorded and how the measured processes were
  pinned. Wall-clock figures from such a machine are marked as such; the
  exit criteria and the 15%-warn and 25%-fail ratio gates are decided on a
  dedicated machine (ADR-0014, section 4, "Regressions"), each such run an
  entry of its own.
- **Raw data stays out of the tree** and is not retained. A `Raw:` line
  names the files a session produced so the entry says what it rests on,
  not a location anyone can open. The figures in this file are the record.
- **The CI gate's baseline** (`crates/purse-bench/gate-baseline.tsv`) is
  taken from an entry, and every change to it cites the entry it comes
  from.
- **Machines are described generically:** CPU model, core and thread
  counts, memory, storage, operating system; never a host name or a local
  path.

ADR-0014 names its own evidence of 2026-11-19 (dcrwallet's SPV sync [S]
and the micro-benchmarks [H]) as this ledger's first rows; they have not
been entered yet.

## Machines

| id | CPU | cores/threads | RAM | storage | system | notes |
|---|---|---|---|---|---|---|
| d1 | AMD Ryzen 9 7950X3D | 16/32 (two 8-core dies, one with the stacked cache) | 96 GB | NVMe SSD, btrfs with zstd compression over an encrypted mapping | Linux 7.3, x86_64 | a shared desktop: other jobs run on it during measurements unless an entry says otherwise; `powersave` frequency governor with boost on |

## Phase 1 workloads (`purse-bench`)

The workloads, their inputs and the Phase 1 criteria they are held to are
listed in `crates/purse-bench/src/lib.rs`; the Go side is
`tools/oracle/cmd/bench`, which links the packages dcrwallet links at the
parity pin. Each calibrated workload repeats its operation for about the
stated time per repetition; `hd.addr20k`, `snacl.derive`, `kdf.*` and
`mix.*` time single operations.

### First entry: Phase 1's row (2026-11-19)

**Session.** Machine d1, shared and loaded (see below). dcr-purse
`6ea843d` plus the uncommitted changes that add `purse-bench` and this
ledger (including the `purse-dcrutil` change described under "Outside the
criteria"); dcroxide `5c6742f7`; Go side at dcrwallet `54b85b33`, built
with Go 1.27.4 (`go1.27.4-X:nodwarf5`) and the build tag `flint`, linking
hdkeychain v3.1.3, dcrec/secp256k1 v4.4.1, txscript v4.1.2, base58 v1.0.6,
x/crypto v0.57.0 and cspp v2.4.0; Rust 1.100.0, the workspace's release
profile (thin LTO, one codegen unit, `panic = "abort"`). Command:

```text
cargo build --release -p purse-bench
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --go-tags flint --out <session directory>
```

Five processes per side, alternating, 5 repetitions of about 200 ms per
calibrated workload; every measured process pinned with `taskset -c 12-15`
(four cores of one die; their SMT siblings were not reserved, and other
jobs could run on them), so GOMAXPROCS was 4 and Rust saw 4 threads.
2026-11-19, 09:29:04 to 09:33:31 UTC. One-minute load average 3.4 at the
start, 22 to 24 during runs 1 and 2 (other jobs on the machine), 4.8 at the
end; the high ends of several ranges below come from those two runs. All
21 cross-checked outputs were equal in all ten processes.

| workload | Go median (range) | Rust median (range) | Rust/Go | Phase 1 criterion | verdict |
|---|---|---|---|---|---|
| hd.master | 22.45 µs (22.27–35.78 µs) | 35.80 µs (35.62–35.92 µs) | 1.59 | secret path ≤ 1.15 | **missed** |
| hd.hardened_child | 22.91 µs (22.69–45.44 µs) | 36.14 µs (35.87–36.58 µs) | 1.58 | secret path ≤ 1.15 | **missed** |
| hd.priv_child | 22.94 µs (22.72–30.51 µs) | 35.99 µs (35.88–36.26 µs) | 1.57 | secret path ≤ 1.15 | **missed** |
| hd.pub_child | 36.35 µs (36.32–46.18 µs) | 20.13 µs (20.06–20.32 µs) | 0.55 | public derivation ≤ 1.00 | met |
| hd.address | 37.59 µs (37.41–38.40 µs) | 21.08 µs (21.05–21.26 µs) | 0.56 | address ≤ 1.00 | met |
| hd.script | 37.03 µs (36.77–37.97 µs) | 20.42 µs (20.34–20.57 µs) | 0.55 | script ≤ 1.00 | met |
| hd.addr20k | 762.69 ms (748.22–775.10 ms) | 422.63 ms (420.31–425.54 ms) | 0.55 | 20,000 addresses ≥ 1.5x faster | met (1.80x) |
| hd.xpub_string | 4.74 µs (4.66–4.76 µs) | 4.47 µs (4.43–5.04 µs) | 0.94 | — | — |
| hd.parse_xpub | 7.67 µs (7.60–11.56 µs) | 3.84 µs (3.81–4.83 µs) | 0.50 | — | — |
| crypto.hmac_sha512 | 793 ns (766 ns–2.08 µs) | 679 ns (669–911 ns) | 0.86 | HMAC ≤ 1.00 | met |
| crypto.hash160 | 327 ns (324–534 ns) | 274 ns (273–341 ns) | 0.84 | hash160 ≤ 1.00 | met |
| crypto.base58check_encode | 693 ns (683–775 ns) | 659 ns (658–868 ns) | 0.95 | base58 ≤ 1.00 | met |
| crypto.base58check_decode | 358 ns (352–377 ns) | 352 ns (350–550 ns) | 0.98 | base58 ≤ 1.00 | met |
| snacl.derive | 23.29 ms (21.66–24.55 ms) | 14.12 ms (13.98–21.62 ms) | 0.61 | — | — |
| snacl.seal_32 | 277 ns (272–283 ns) | 861 ns (854 ns–1.13 µs) | 3.10 | — | — |
| snacl.open_32 | 209 ns (205–232 ns) | 826 ns (818 ns–1.01 µs) | 3.96 | — | — |
| snacl.seal_111 | 451 ns (447–501 ns) | 1.32 µs (1.30–1.64 µs) | 2.92 | — | — |
| snacl.open_111 | 389 ns (383–395 ns) | 1.29 µs (1.28–1.55 µs) | 3.31 | — | — |
| kdf.argon2id_t1 | 107.33 ms (106.00–117.52 ms) | 101.42 ms (100.92–225.07 ms) | 0.94 | — | — |
| kdf.argon2id_t4 | 42.48 ms (37.82–51.56 ms) | 100.88 ms (100.62–274.90 ms) | 2.37 | — | — |
| dcrutil.amount_string | 67 ns (66–69 ns) | 133 ns (132–219 ns) | 2.00 | — | — |
| mix.roots_20 | 5.40 ms (5.38–5.71 ms) | 665.88 µs (661.60 µs–3.66 ms) | 0.12 | — | — |
| mix.roots_64 | 28.43 ms (28.07–29.02 ms) | 4.73 ms (4.69–6.81 ms) | 0.17 | — | — |
| mix.roots_512 | 445.95 ms (440.27–457.58 ms) | 216.32 ms (214.39–354.66 ms) | 0.49 | — | — |

**Phase 1's row.** Met: public derivation 0.55, address 0.56, script 0.55,
HMAC 0.86, hash160 0.84, base58 0.95 (encode) and 0.98 (decode), and the
20,000-address workload 1.80 times faster than Go (criterion 1.5).
**Missed: the secret paths**, master 1.59, hardened child 1.58 and private
child 1.57 times Go's time, against at most 1.15.

**Why the secret paths miss** (a `perf` profile of `hd.hardened_child`,
user-space cycles, flat): 40.3% in k256's projective point addition, 31.5%
in point doubling and 3.5% in its constant-time table lookup, all the
windowed multiplication of the generator by the private key (the child's
public key); 7.7% in field inversion (the conversion to affine); HMAC-SHA512,
BLAKE-256 and RIPEMD-160 together under 2.5%. dcroxide-dcrec builds k256
without its `precomputed-tables` feature, so the generator is multiplied as
any point is; Go's dcrec multiplies the generator from precomputed tables,
in variable time. The cause is in dcroxide, not in dcr-purse: it is
ADR-0014's O1 (Open point 8, decided as recommended: propose it to
dcroxide), which ADR-0014 measured at 36.8 to 19.2 µs per multiplication
against Go's 23.1 µs, which would put these three near 0.85. The change is
being made in dcroxide; dcroxide was not patched here, and nothing in
purse-hdkeychain's own code shows in the profile. The criterion is to be
re-measured when the dcroxide pin moves past it.

**base58 decode** meets the criterion by 2%. In the profiles, 50% of
Rust's time is dcroxide-crypto's portable BLAKE-256 compression (the
checksum's two hashes) and 34% dcroxide-base58's decode, against Go's AVX
assembly for BLAKE-256 (46% of its time) and 27% in its decode; both
causes are in dcroxide. ADR-0014 rejected SIMD BLAKE-256 for sync (S17)
for its small share there.

**Outside the criteria** (no Phase 1 criterion holds these; recorded for
the decisions they need):

- **secretbox seal and open, 2.9 to 4.0 times Go's time.** Profiled: most
  of the time is in the `poly1305` crate's (0.9.1, the latest release)
  AVX2 backend, whose helper functions call AVX2 intrinsics without being
  compiled for AVX2 themselves, so each intrinsic is an out-of-line call
  (`_mm256_permutevar8x32_epi32` alone took 23.5% of the samples). Built
  with `RUSTFLAGS='--cfg poly1305_backend="soft"'` (one process of that
  build, `taskset -c 12`, not alternating with Go, so indicative only):
  `snacl.open_32` 199 ns, `snacl.seal_32` 229 ns, `snacl.open_111` 385 ns,
  `snacl.seal_111` 411 ns, against Go's 209, 277, 389 and 451 ns above.
  The cause is in a third-party crate; `chacha20poly1305` (the
  per-account blobs) uses the same `poly1305` and is presumably affected
  the same way (not measured).
- **Argon2id with 4 lanes, 2.37 times Go's time** (with 1 lane, 0.94).
  RustCrypto's `argon2` computes the lanes on one thread unless its
  `parallel` feature (rayon) is on, and purse-snacl does not turn it on;
  x/crypto runs one goroutine per lane. dcrwallet derives an account
  passphrase's key with as many lanes as the machine has CPUs, so the gap
  grows with the core count (not measured above 4).
- **`Amount`'s string form, 2.0 times Go's time.** `purse-dcrutil`'s
  `Amount::format` and `Display` built the text through two more Strings
  than needed; they now append the unit to the number's own buffer and
  write the parts straight to the formatter (outputs unchanged; the
  crate's differential and upstream tests pass, and the session's
  cross-check covers 1,024 amounts). Before the change, in a 3-run session
  on the same machine at 09:21 UTC (`--reps 3 --ms 100`), Rust took 161 ns
  against Go's 68 ns. The rest is dcroxide-dcrjson's `format_float_f`,
  which formats through core's shortest exponential form and reassembles
  it through further Strings: a cause in dcroxide.
- **The mixing root solver**, in process against FLINT through cgo (what
  dcrwallet's `csppsolver` program runs; its process round trip is not
  timed): 0.12 at degree 20, 0.17 at 64, 0.49 at 512.
- **scrypt** (a master key at snacl's defaults) 0.61.

**What this entry does not show.** A dedicated machine's figures: the exit
verdict above is from a shared, loaded desktop and is to be confirmed on a
dedicated machine (ADR-0014, section 4). Other processors and ARM, multiple
threads, memory use, and the account blobs' XChaCha20-Poly1305 seal and
open (not a workload yet).

Raw: `run-1-rust.txt` to `run-5-go.txt` (with the driver's start and end
notes and load averages), `table.md`; the session before the
`purse-dcrutil` change, `trial1/run-1-rust.txt` to `run-3-go.txt`; the
profiles `hard.data`, `b58.data`, `b58go.data`, `box.data`, `boxgo.data`,
`boxsoft.data`, `amt.data`, `amtgo.data`.

**Note, 2026-11-19: base58 decode is at parity, not met.** The 0.98 above
(and "meets the criterion by 2%") did not reproduce. Nine later sessions on
machine d1, at the same commits (dcr-purse `6ea843d` plus the
uncommitted changes, dcroxide `5c6742f7`, the same Go toolchain and
modules; no base58 code on either side changed in between, though the Go
side was rebuilt for the last three), each with the entry's flags (`--runs 5 --reps 5 --ms 200
--cpus 12-15`, one with `--runs 7`), one over every workload, one over
`crypto.` and seven over `crypto.base58`, 10:29:15 to 10:42:49 UTC,
one-minute load average 25.3 at the first start, then between 5.4 and
12.4: decode ratios 1.00 (370.0 ns Go, 370.4 ns Rust: missed), 1.02
(missed), 0.98, 1.00, 1.01 (missed), 1.00, 1.00, 0.99 and 1.00 (358 against
360 ns: missed). The median ratio across the ten sessions is 1.00 and the
verdict flips with noise (missed in 4 of the 9), so the decode clause is
undecided, not met. Encode reproduced as met in all nine (0.91 to 0.95).
The cause of the parity is the one profiled above (about half of Rust's
time in dcroxide-crypto's portable BLAKE-256 against Go's AVX assembly),
in dcroxide. The clause is decided by the dedicated-machine run, or given
real margin by a dcroxide change. Raw: `sess1/` to `sess3/`, `sess-a/` to
`sess-c/`, `b58-1/` to `b58-3/` (`run-*.txt`, `table.md`).

**Note, 2026-11-19: the Go solver arm checked only the root count.** In the
session above, the Go side's `mix.roots_*` workloads compared the number of
roots FLINT returned with the instance's, not their values (the Rust side
compared the values); the roots `CHECK` covered only the generated
instance. The Go arm now compares every root, sorted, with the instance's
before timing (`checkRoots` in `tools/oracle/cmd/bench/mix.go`, with tests
`TestCheckRoots` and, under the `flint` tag, `TestFlintSolverRoots`, which
passes for the degrees 4, 8, 20, 32 and 64). The solver timings above are
not affected: the check runs once, outside the timed repetitions. Whether
FLINT returned the right values in that session was not recorded. A
3-run session over `mix.` with the checking Go side (built with `flint`,
10:43:43 UTC, pinned to cores 12-15, load average 8.2 at the start and
18.2 at the end) ran degrees 20, 64 and 512 without a mismatch on either
side; its times are not reported here (the load rose during it, and the
Rust 512-root runs ranged from 216 to 829 ms). Raw: `mix-1/`.

**Note, 2026-11-19: Argon2id's lanes now run in parallel.** purse-snacl
turns on the `argon2` crate's `parallel` feature, the cause named under
"Outside the criteria" above; with it, `kdf.argon2id_t4` measured 1.18
and 1.15 times Go's time on a rayon pool made for each derivation, and
1.13 and 1.14 on rayon's global pool, in four sessions on machine d1
(the entry "Argon2id with parallel lanes" below), against 2.37 in this
entry. The 1-lane workload is unchanged (0.96 to 0.97).

**Note, 2026-11-20: the secret paths meet the criterion at dcroxide
`2074168`.** The re-measurement ADR-0014's addendum of 2026-11-19 (item 1)
asked for once the pin includes dcroxide `5ace7a2` (k256's basepoint table
for the generator, ADR-0014 O1) is the entry "The secret paths at dcroxide
`2074168`" below: master 0.86, hardened child 0.84 and private child 0.85
times Go's time, against 1.59, 1.58 and 1.57 in this entry. base58
decoding measured 1.01 there and stays undecided, so the speed clause is
not closed (ADR-0014, addendum of 2026-11-20).

**Note, 2026-11-21: the base58 workloads repeated one input.** The
workloads behind every base58 figure in this entry, its notes and the
entry at `2074168` did not vary their input, on either side
(`crates/purse-bench/src/workloads.rs` and `tools/oracle/cmd/bench/main.go`
as of dcr-purse `d61cb9a`). `crypto.base58check_decode` decoded one
string, the address the check `crypto.base58check` names, on every call:
the string is made once before the timed loops (`workloads.rs` line 227,
`main.go` line 442) and decoded in the loop of that row (`workloads.rs`
lines 254 to 261, `main.go` lines 471 to 479). `crypto.base58check_encode`
set the last of its 20 hash bytes to the call's counter (`workloads.rs`
lines 246 to 253, `main.go` lines 463 to 470), so it encoded 256 hashes in
turn that differ in their last byte only. `hd.xpub_string` and
`hd.parse_xpub` wrote and parsed one account key's string
(`workloads.rs` lines 193 to 207, `main.go` lines 411 to 426). With one
string repeated, the per-character branches of a conversion are learnt by
the branch predictor and replayed. dcroxide-base58 before dcroxide
`48f5b5e`, the version every entry here measured, found each character by
a linear search of the alphabet, whose branches such a repetition trains,
where decred/base58 looks it up in a table; purse-hdkeychain's own
decoder of extended keys (`crates/purse-hdkeychain/src/base58.rs`,
`digit_of`) searches the same way. dcroxide's ledger (its entry
"dcroxide-base58's limb-based conversion against decred/base58",
2026-11-20), with a different address on every call, in its own harness,
measured that crate's `check_decode` before the change at 1.53 to 1.55
times Go's time. The decode ratios recorded in this file (0.98 in this
entry, 0.98 to 1.02 in its note of 2026-11-19, 1.01 in the entry at
`2074168`) are therefore ratios for one address decoded again and again,
not for decoding addresses, and are not evidence of parity on varied
input; how much the repetition favoured either side was not measured with
`purse-bench`. The same holds, less markedly, for the encode ratios and
the two extended-key workloads. Since the change that adds this note, the
four workloads cycle through 16,384 different inputs, built alike on both
sides and cross-checked (`crates/purse-bench/src/lib.rs`, "Workloads"),
and `crypto.base58check_decode_one` keeps the old decode workload under a
new name. No session has been timed with them yet: the Phase 1 row's
decode clause is to be decided by a new entry, at dcroxide `48f5b5e` or
later.

**Note, 2026-11-21, later: base58 decode is met on the dedicated
machine.** The entry "Phase 1's row on the dedicated machine at dcroxide
`48f5b5e`" below, three sessions with the cycling workloads on machine d1
with no other job running on it, measured `crypto.base58check_decode` at
0.78 times Go's time, pooled and in each session, and met every other
clause of the row.

### The CI gate on an unpinned, loaded machine (2026-11-19)

The CI gate (`purse-bench drive --gate crates/purse-bench/gate-baseline.tsv`,
ADR-0014's micro ratios at a 2x regression) was run three times in a row on
machine d1, unpinned, as a CI job runs it: `--runs 3 --reps 5 --ms 100
--only hd.,crypto.,snacl.seal,snacl.open,dcrutil.`, the Go side prebuilt
from the session above, 09:34:17 to 09:38:39 UTC, one-minute load average
between 4.3 and 37 (the lowest and highest of the driver's records, those
taken at the start and end of each measured process included; the
sessions' own start and end records alone span 4.4 to 25). All three
passed. Across the 18 gated workloads and the
three sessions, the measured ratio lay between 0.73 (`hd.master`) and 1.31
(`dcrutil.amount_string`) times its baseline; the gate fails above 2.0.
Not run on GitHub's runners, whose processors differ from d1's: a
workload whose ratio depends on the processor (an AVX2 or BMI2 code path
on one side only) can sit nearer the limit there.

Raw: `gate-1/`, `gate-2/`, `gate-3/` (`run-*.txt`, `table.md`).

### Argon2id with parallel lanes (2026-11-19)

**Session.** Machine d1, shared but lightly loaded at the time:
one-minute load average 0.79 at the start of the first session and 1.64
at the end of the last. dcr-purse `b44f267` plus the uncommitted change
that turns on the `argon2` crate's `parallel` feature in purse-snacl
(argon2 0.6.0 on rayon 1.12.0 and rayon-core 1.13.0) and runs each
derivation on a rayon pool of its own ("pool per derivation" below);
for comparison, the same tree with `crates/purse-snacl/src/kdf.rs` as at
`b44f267`, under which the feature fills the lanes on rayon's global
pool ("global pool"). dcroxide `f4b3d2e8`; Go side at dcrwallet
`54b85b33`, built with Go 1.27.4 (`go1.27.4-X:nodwarf5`) without build
tags, linking x/crypto v0.57.0, one binary for every session; Rust
1.100.0, the workspace's release profile. Four sessions back to back,
21:03:14 to 21:03:56 UTC, alternating pool per derivation, global pool,
pool per derivation, global pool, each:

```text
cargo build --release -p purse-bench
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --only kdf. --go-bin <prebuilt Go side> --out <session directory>
```

Five processes per side, alternating, five timed derivations per
process; every measured process pinned with `taskset -c 12-15`, as in the
first entry, so GOMAXPROCS was 4, and a Rust derivation ran on 4 threads:
the calling thread and 3 it started, on a pool per derivation, or 4
threads of the global pool. Each timed derivation on a pool of its own
includes starting and joining those 3 threads. Both derived keys were
equal in all ten processes of each session.

| workload | Rust variant | session | Go median (range) | Rust median (range) | Rust/Go |
|---|---|---|---|---|---|
| kdf.argon2id_t1 | pool per derivation | 1 | 108.57 ms (107.79–109.50 ms) | 105.36 ms (102.62–108.16 ms) | 0.97 |
| kdf.argon2id_t4 | pool per derivation | 1 | 38.68 ms (38.52–43.81 ms) | 45.69 ms (44.20–47.33 ms) | 1.18 |
| kdf.argon2id_t1 | global pool | 1 | 109.07 ms (108.49–110.19 ms) | 104.17 ms (103.22–105.46 ms) | 0.96 |
| kdf.argon2id_t4 | global pool | 1 | 39.55 ms (38.83–40.66 ms) | 44.71 ms (44.08–46.28 ms) | 1.13 |
| kdf.argon2id_t1 | pool per derivation | 2 | 106.92 ms (106.15–107.32 ms) | 103.11 ms (102.19–105.13 ms) | 0.96 |
| kdf.argon2id_t4 | pool per derivation | 2 | 38.30 ms (38.06–42.83 ms) | 43.99 ms (43.67–45.40 ms) | 1.15 |
| kdf.argon2id_t1 | global pool | 2 | 106.80 ms (106.11–107.36 ms) | 102.75 ms (102.28–103.09 ms) | 0.96 |
| kdf.argon2id_t4 | global pool | 2 | 38.57 ms (38.31–39.22 ms) | 44.00 ms (43.71–44.54 ms) | 1.14 |

The 4-lane derivation went from 2.37 times Go's time (first entry) to
1.15 to 1.18 on a pool per derivation and 1.13 to 1.14 on the global
pool. In Rust's own medians the pool per derivation was 0.98 ms slower
than the global pool in the first pair of sessions and 0.01 ms faster
in the second; the ranges overlap in both. Two sessions of the global
pool alone, earlier the same day on the same machine under load
(one-minute load average 11.6 at the start, 9.2 at the end; 20:18:27 to
20:19:03 UTC), measured 1.14 and 1.11 (raw: `kdf-c4/`, `kdf-c4-b/`);
they are not comparable with the sessions above. The remaining gap to Go
was not profiled. One candidate, not measured: purse-snacl writes the
256 MiB of working memory twice outside the lane fill, zeroing it on
allocation (on the calling thread) and wiping it after (on whichever of
the pool's threads ran the derivation), while Go's runtime zeroes a
reused allocation once, on one goroutine, and a fresh one not at all.

**What this entry does not show.** More than 4 lanes or 4 threads
(dcrwallet stores as many lanes as the creating machine has CPUs, and a
pool per derivation starts one thread fewer than it has threads), a
derivation whose threads are refused (the calling thread then fills
every lane alone), a dedicated machine, other processors. `kdf.*` is
not in the CI gate's baseline (`crates/purse-bench/gate-baseline.tsv`),
which is unchanged.

Raw: `kdf-c4-scoped/`, `kdf-c4-global/`, `kdf-c4-scoped-b/` and
`kdf-c4-global-b/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`).

### The secret paths at dcroxide `2074168` (2026-11-20)

**Session.** Machine d1, shared and loaded (see below). dcr-purse
`acd4bae` plus the uncommitted changes that move the dcroxide pin to
`2074168` (`docs/SKEW.md`, 2026-11-20 section) and add this entry;
dcroxide `2074168d`, whose `dcroxide-dcrec` multiplies a secret scalar by
the generator through k256's basepoint table (dcroxide `5ace7a2`, its
default feature `precomputed-tables`, which every dcr-purse crate leaves
on; k256 0.14.0, primeorder 0.14.0). Go side at dcrwallet `54b85b33`,
built with Go 1.27.4 (`go1.27.4-X:nodwarf5`) and the build tag `flint`,
linking hdkeychain v3.1.3, dcrec/secp256k1 v4.4.1, txscript v4.1.2,
base58 v1.0.6, x/crypto v0.57.0 and cspp v2.4.0, one binary for all three
sessions; Rust 1.100.0, the workspace's release profile. Since the first
entry, the code of the `hd.*` and `crypto.*` workloads changed on neither
side except through the dcroxide pin (`5c6742f7` there); `purse-snacl`'s
Argon2id gained its parallel lanes (the entry above), and the Go solver arm
its root check, which runs outside the timed repetitions. Three sessions
back to back, each the first entry's command, the second and third with
the first session's Go side:

```text
cargo build --release -p purse-bench
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --go-tags flint --out <session directory>
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --go-bin <the first session's Go side> --out <session directory>
```

Five processes per side and session, alternating, 5 repetitions of about
200 ms per calibrated workload; every measured process pinned with
`taskset -c 12-15` as in the first entry (their SMT siblings not
reserved), so GOMAXPROCS was 4 and Rust saw 4 threads. 2026-11-20,
09:31:36 to 09:45:22 UTC. One-minute load average, from the driver's
records at the start and end of every process: 22.9 at the start of the
first session falling to 3.8 at its end; 2.8 to 10.7 in the second; 6.7 to
16.1 in the third (other jobs on the machine). Four processes stand out on
the secret paths: Rust's fourth process of the second session and Go's
first, fourth and fifth of the third (`hd.hardened_child` 31.0 µs for that
Rust process, 51.7, 28.5 and 30.2 µs for those Go processes); they are the
high ends of the ranges below and lower the third session's ratios. All
21 cross-checked outputs were equal in all thirty processes.

The table pools the three sessions: per side, the median of the fifteen
processes' medians and their range; the column "by session" gives each
session's own ratio, in session order.

| workload | Go median (range), 15 processes | Rust median (range), 15 processes | Rust/Go | by session | Phase 1 criterion | verdict |
|---|---|---|---|---|---|---|
| hd.master | 23.05 µs (22.75–47.71 µs) | 19.84 µs (19.55–29.90 µs) | 0.86 | 0.86, 0.85, 0.79 | secret path ≤ 1.15 | met |
| hd.hardened_child | 24.16 µs (23.41–51.72 µs) | 20.24 µs (19.75–30.96 µs) | 0.84 | 0.85, 0.83, 0.75 | secret path ≤ 1.15 | met |
| hd.priv_child | 23.88 µs (23.46–49.20 µs) | 20.37 µs (19.73–31.68 µs) | 0.85 | 0.86, 0.87, 0.79 | secret path ≤ 1.15 | met |
| hd.pub_child | 38.48 µs (37.46–83.30 µs) | 20.94 µs (20.59–38.02 µs) | 0.54 | 0.56, 0.54, 0.50 | public derivation ≤ 1.00 | met |
| hd.address | 39.24 µs (38.43–46.65 µs) | 21.85 µs (21.67–38.98 µs) | 0.56 | 0.56, 0.55, 0.54 | address ≤ 1.00 | met |
| hd.script | 38.62 µs (37.82–42.31 µs) | 21.09 µs (20.78–36.53 µs) | 0.55 | 0.55, 0.54, 0.55 | script ≤ 1.00 | met |
| hd.addr20k | 790.30 ms (774.32–868.33 ms) | 438.20 ms (432.48–731.71 ms) | 0.55 | 0.56, 0.56, 0.55 | 20,000 addresses ≥ 1.5x faster | met (1.80x) |
| hd.xpub_string | 4.81 µs (4.74–5.51 µs) | 4.56 µs (4.51–5.82 µs) | 0.95 | 0.94, 1.00, 0.93 | — | — |
| hd.parse_xpub | 7.88 µs (7.71–9.01 µs) | 3.97 µs (3.92–5.01 µs) | 0.50 | 0.50, 0.53, 0.49 | — | — |
| crypto.hmac_sha512 | 844 ns (801 ns–1.19 µs) | 702 ns (685 ns–1.42 µs) | 0.83 | 0.83, 0.88, 0.81 | HMAC ≤ 1.00 | met |
| crypto.hash160 | 344 ns (330–405 ns) | 278 ns (274–447 ns) | 0.81 | 0.81, 0.83, 0.79 | hash160 ≤ 1.00 | met |
| crypto.base58check_encode | 722 ns (699–820 ns) | 678 ns (668–755 ns) | 0.94 | 0.96, 0.95, 0.91 | base58 ≤ 1.00 | met |
| crypto.base58check_decode | 365 ns (358–432 ns) | 369 ns (360–390 ns) | 1.01 | 1.02, 1.01, 0.99 | base58 ≤ 1.00 | **undecided** (at parity) |
| snacl.derive | 23.84 ms (23.12–25.60 ms) | 15.52 ms (14.46–16.65 ms) | 0.65 | 0.65, 0.66, 0.61 | — | — |
| snacl.seal_32 | 282 ns (277–314 ns) | 875 ns (868–922 ns) | 3.10 | 3.08, 3.13, 3.02 | — | — |
| snacl.open_32 | 214 ns (208–244 ns) | 849 ns (836 ns–1.02 µs) | 3.97 | 3.99, 4.03, 3.95 | — | — |
| snacl.seal_111 | 460 ns (454–524 ns) | 1.35 µs (1.32–1.59 µs) | 2.95 | 2.97, 2.86, 2.83 | — | — |
| snacl.open_111 | 395 ns (386–440 ns) | 1.32 µs (1.28–1.96 µs) | 3.34 | 3.33, 3.31, 3.35 | — | — |
| kdf.argon2id_t1 | 112.69 ms (110.18–117.05 ms) | 108.36 ms (105.12–367.47 ms) | 0.96 | 0.98, 0.97, 0.93 | — | — |
| kdf.argon2id_t4 | 41.83 ms (39.37–47.28 ms) | 51.19 ms (45.79–143.85 ms) | 1.22 | 1.22, 1.24, 1.17 | — | — |
| dcrutil.amount_string | 70 ns (69–89 ns) | 152 ns (145–258 ns) | 2.16 | 2.20, 2.07, 2.17 | — | — |
| mix.roots_20 | 5.62 ms (5.42–6.10 ms) | 685.63 µs (671.10 µs–1.03 ms) | 0.12 | 0.12, 0.12, 0.13 | — | — |
| mix.roots_64 | 29.16 ms (28.48–31.90 ms) | 4.88 ms (4.78–7.37 ms) | 0.17 | 0.17, 0.17, 0.17 | — | — |
| mix.roots_512 | 459.75 ms (449.06–705.43 ms) | 223.00 ms (217.97–322.14 ms) | 0.49 | 0.48, 0.47, 0.49 | — | — |

**Phase 1's row.** **The secret paths meet it**: master 0.86, hardened
child 0.84 and private child 0.85 times Go's time, against at most 1.15
(1.59, 1.58 and 1.57 in the first entry); Rust's time fell from about
36 µs to about 20 µs per derivation, while Go's medians were 22.5 to
22.9 µs then and 23.1 to 24.2 µs now, as ADR-0014's measurement of O1
predicted (near 0.85). The other met
clauses are met again, within a few hundredths of the first entry:
public derivation 0.54, address 0.56, script 0.55, HMAC 0.83, hash160
0.81, base58 encode 0.94, and 20,000 addresses 1.80 times faster.
**base58 decode is still at parity, not met**: 1.01 pooled, 1.02, 1.01
and 0.99 by session, so the driver's verdict was "missed" in two of the
three sessions, as in the first entry's dated note (no base58 or
BLAKE-256 code changed on either side). The row is therefore not met as a
whole: the one workload short of it is `crypto.base58check_decode`, 1.01
against at most 1.00. ADR-0014's addendum of 2026-11-19 (item 2) settles
it by a measurement on a dedicated machine.

Outside the criteria, nothing moved beyond the noise of a shared machine
except `kdf.argon2id_t4`, at 1.22 here against 1.13 to 1.18 in the
Argon2id entry above, which was measured at a load average near 1; its
Rust range (to 143.85 ms) shows the load, and it was not investigated
further. secretbox stays at 2.95 to 3.97 times Go's time and `Amount`'s
string form at 2.16, both accepted for now (ADR-0014, addendum of
2026-11-19, items 3 and 4).

**What this entry does not show.** A dedicated machine's figures (the
verdicts above are from a shared, loaded desktop and are to be confirmed
on one, ADR-0014 section 4); a profile of the new secret paths (not
taken); other processors and ARM; more than 4 threads.

Raw: `s1/`, `s2/`, `s3/` (`run-1-rust.txt` to `run-5-go.txt` with the
driver's start and end notes and load averages, `table.md`), and the
pooling script's output `pooled.txt`.

**Note, 2026-11-21: the base58 workloads repeated one input.** The
`crypto.base58check_*`, `hd.xpub_string` and `hd.parse_xpub` figures in
this entry come from workloads that decoded or wrote one string again and
again (the encode workload 256 hashes differing in their last byte), so
the decode ratio of 1.01 is a ratio for one address repeated; the first
entry's note of the same date gives the code and the reasons. A session
with the cycling workloads is still to be timed.

**Note, 2026-11-21, later: timed.** The entry below measured the cycling
workloads in three sessions on the dedicated machine: base58check decode
0.78 and encode 0.45 times Go's time, `hd.xpub_string` 0.96 and
`hd.parse_xpub` 0.58.

### Phase 1's row on the dedicated machine at dcroxide `48f5b5e` (2026-11-21)

**Session.** Machine d1 with no other job running on it (what a `top`
snapshot showed is under "Load and what was running" below), which
counts as the dedicated machine (ADR-0014, addendum of 2026-11-21,
item 2); on 2026-11-21 the project owner said the machine was quiet and
told the run of record to be made on it. dcr-purse `1f7316e`, a clean checkout (the
driver recorded no uncommitted or untracked paths); dcroxide `48f5b5e`,
whose `dcroxide-base58` converts in limbs of several digits
(`docs/SKEW.md`, 2026-11-21 section). Go side at dcrwallet `54b85b33`,
built by the first session with Go 1.27.4 (`go1.27.4-X:nodwarf5`) and the
build tag `flint`, linking hdkeychain v3.1.3, dcrec/secp256k1 v4.4.1,
txscript v4.1.2, base58 v1.0.6, x/crypto v0.57.0 and cspp v2.4.0, one
binary for all three sessions; Rust 1.100.0, the workspace's release
profile. Since the entry at `2074168`, the dcroxide pin moved to
`48f5b5e`, and `crypto.base58check_encode`, `crypto.base58check_decode`,
`hd.xpub_string` and `hd.parse_xpub` cycle through 16,384 different
inputs on both sides (`crates/purse-bench/src/lib.rs`, "Workloads";
`crypto.base58check_decode_one` keeps the old decode workload, one
address repeated); no other workload's code changed on either side.
Three sessions back to back, each the ledger's command, the second and
third with the first session's Go side:

```text
cargo build --release -p purse-bench --locked
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --go-tags flint --out <session directory>
target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
    --cpus 12-15 --go-bin <the first session's Go side> --out <session directory>
```

Every workspace crate in the Rust binary was rebuilt from that checkout
immediately before the sessions. A first attempt about a minute earlier
stopped before timing anything, the binary looking for the oracle
directory in a worktree that no longer existed, and left no data.

Five processes per side and session, alternating, 5 repetitions of about
200 ms per calibrated workload; every measured process pinned with
`taskset -c 12-15` as in the first entry (their SMT siblings not
reserved, and nothing else pinned away from those cores), so GOMAXPROCS
was 4 and Rust saw 4 threads. 2026-11-21, 08:40:11 to 08:54:01 UTC
(sessions 08:40:11 to 08:44:47, 08:44:47 to 08:49:24 and 08:49:24 to
08:54:01). All 27 cross-checked outputs (21 before the cycling workloads,
which add the count and two digests of each input set) were equal in all
thirty processes.

**Load and what was running.** The sessions were started once the
one-minute load average was below 0.8; it was 0.63 at 08:40:10 UTC
(five- and fifteen-minute 0.65 and 0.74). In the driver's records at the
start and end of every process it then lay between 0.76 and 1.14, and
was 1.02 at the end (five- and fifteen-minute 1.02 and 0.94): about one
runnable task, the measured process itself. A `top` snapshot taken
before each session and after the third listed, before the first
session, three processes of a desktop application at 33.5%, 14.3% and
4.8% of one CPU, a VPN daemon and the desktop compositor at 4.8% each,
and `top` itself; before the second and third sessions and after the
third, no process but `top` above 0.0%. Each Rust process ran for
25.4 s and each Go process for 29.8 to 29.9 s, in every session.

The table pools the three sessions as the entry at `2074168` does: per
side, the median of the fifteen processes' medians and their range; "by
session" gives each session's own ratio, in session order.

| workload | Go median (range), 15 processes | Rust median (range), 15 processes | Rust/Go | by session | Phase 1 criterion | verdict |
|---|---|---|---|---|---|---|
| hd.master | 22.08 µs (22.03–22.22 µs) | 18.93 µs (18.89–18.99 µs) | 0.86 | 0.86, 0.86, 0.86 | secret path ≤ 1.15 | met |
| hd.hardened_child | 22.58 µs (22.54–22.69 µs) | 19.24 µs (19.20–19.30 µs) | 0.85 | 0.85, 0.85, 0.85 | secret path ≤ 1.15 | met |
| hd.priv_child | 22.59 µs (22.55–22.66 µs) | 19.26 µs (19.20–19.30 µs) | 0.85 | 0.85, 0.85, 0.85 | secret path ≤ 1.15 | met |
| hd.pub_child | 36.09 µs (36.05–36.18 µs) | 20.01 µs (19.99–20.04 µs) | 0.55 | 0.55, 0.55, 0.55 | public derivation ≤ 1.00 | met |
| hd.address | 37.15 µs (37.09–37.25 µs) | 20.61 µs (20.57–20.62 µs) | 0.55 | 0.55, 0.55, 0.55 | address ≤ 1.00 | met |
| hd.script | 36.48 µs (36.36–36.62 µs) | 20.29 µs (20.27–20.32 µs) | 0.56 | 0.56, 0.56, 0.56 | script ≤ 1.00 | met |
| hd.addr20k | 744.33 ms (742.99–745.39 ms) | 412.62 ms (411.54–413.24 ms) | 0.55 | 0.55, 0.55, 0.55 | 20,000 addresses ≥ 1.5x faster | met (1.80x) |
| hd.xpub_string | 4.63 µs (4.62–4.65 µs) | 4.42 µs (4.40–4.43 µs) | 0.96 | 0.95, 0.96, 0.96 | — | — |
| hd.parse_xpub | 7.54 µs (7.52–7.56 µs) | 4.34 µs (4.32–4.35 µs) | 0.58 | 0.58, 0.58, 0.58 | — | — |
| crypto.hmac_sha512 | 769 ns (745–787 ns) | 672 ns (668–686 ns) | 0.87 | 0.88, 0.87, 0.87 | HMAC ≤ 1.00 | met |
| crypto.hash160 | 319 ns (318–320 ns) | 270 ns (269–281 ns) | 0.85 | 0.85, 0.85, 0.85 | hash160 ≤ 1.00 | met |
| crypto.base58check_encode | 679 ns (676–684 ns) | 308 ns (307–312 ns) | 0.45 | 0.45, 0.45, 0.45 | base58 ≤ 1.00 | met |
| crypto.base58check_decode | 351 ns (350–352 ns) | 274 ns (272–275 ns) | 0.78 | 0.78, 0.78, 0.78 | base58 ≤ 1.00 | **met** |
| crypto.base58check_decode_one | 352 ns (349–353 ns) | 273 ns (272–274 ns) | 0.78 | 0.78, 0.78, 0.78 | — | — |
| snacl.derive | 21.50 ms (20.84–22.13 ms) | 13.93 ms (13.87–14.02 ms) | 0.65 | 0.64, 0.65, 0.65 | — | — |
| snacl.seal_32 | 273 ns (271–278 ns) | 846 ns (843–850 ns) | 3.10 | 3.07, 3.11, 3.11 | — | — |
| snacl.open_32 | 204 ns (204–205 ns) | 815 ns (812–817 ns) | 3.99 | 3.99, 3.99, 3.99 | — | — |
| snacl.seal_111 | 449 ns (446–453 ns) | 1.29 µs (1.28–1.29 µs) | 2.86 | 2.86, 2.88, 2.86 | — | — |
| snacl.open_111 | 386 ns (382–389 ns) | 1.26 µs (1.26–1.27 µs) | 3.26 | 3.29, 3.26, 3.25 | — | — |
| kdf.argon2id_t1 | 105.03 ms (104.76–105.46 ms) | 99.93 ms (99.33–100.81 ms) | 0.95 | 0.95, 0.95, 0.96 | — | — |
| kdf.argon2id_t4 | 37.76 ms (37.58–37.95 ms) | 43.04 ms (42.95–43.70 ms) | 1.14 | 1.14, 1.14, 1.14 | — | — |
| dcrutil.amount_string | 67 ns (67–68 ns) | 152 ns (150–158 ns) | 2.26 | 2.26, 2.26, 2.26 | — | — |
| mix.roots_20 | 5.32 ms (5.29–5.35 ms) | 658.11 µs (656.92–665.12 µs) | 0.12 | 0.12, 0.12, 0.12 | — | — |
| mix.roots_64 | 27.97 ms (27.92–28.12 ms) | 4.68 ms (4.67–4.70 ms) | 0.17 | 0.17, 0.17, 0.17 | — | — |
| mix.roots_512 | 439.16 ms (433.63–440.35 ms) | 213.31 ms (213.26–213.58 ms) | 0.49 | 0.49, 0.49, 0.49 | — | — |

The figures were recomputed from the thirty `run-*.txt` files, not taken
from the sessions' `table.md`, and are rounded half up from the exact
medians. The driver formats each median as a binary floating-point
number with Rust's `{:.0}` in ns or, after dividing by 1,000, `{:.2}` in
µs: a value exactly halfway in binary, such as 350.5 ns, rounds to even
(350), and a quotient that is not exact in binary rounds the way its
binary value lies (19,235.0 ns over 1,000 is stored just below 19.235 and
prints as 19.23). The per-session medians agree with those tables except
in the last digit of four that lie exactly halfway between two displayed
values: Go's `crypto.base58check_decode` in the second session (350.5 ns),
Go's `snacl.open_32` in the first (204.5 ns), Go's `snacl.seal_32` in the
third (272.5 ns) and Rust's `hd.hardened_child` in the first (19,235.0
ns), shown there as 350, 204, 272 and 19.23 µs; six ends of the sessions'
ranges differ in the same way. Three pooled medians above lie exactly
halfway: Go's `snacl.seal_32` (272.5 ns, 273 here, 272 in the driver's
format), Rust's `hd.hardened_child` (19,235.0 ns, 19.24 µs here, 19.23 in
the driver's format) and Rust's `crypto.base58check_decode` (273.5 ns,
274 under both). Ratios are computed from the unrounded medians. No
process stands out as in the entries above: the widest range relative to
its median is Go's `snacl.derive` (20.84–22.13 ms, about 6%).

**Phase 1's row: met on every clause.** **base58check decode**, the one
clause open since the first entry, measured 0.78 pooled and 0.78 in each
session, cycling through 16,384 different mainnet addresses: Go 351 ns and
Rust 274 ns per decode, and Rust's slowest process (275 ns) faster than
Go's fastest (350 ns). The secret paths measured master 0.86, hardened
child 0.85 and private child 0.85 times Go's time, against at most 1.15;
public derivation 0.55, address 0.55, script 0.56, HMAC 0.87, hash160
0.85 and base58check encode 0.45, against at most 1.00; and 20,000
addresses were derived 1.80 times as fast (criterion 1.5). Every
session's ratio gives the same verdicts. The old decode workload, one
address decoded again and again (`crypto.base58check_decode_one`, no
criterion), also measured 0.78, against 1.01 at `2074168`; between the
two, `dcroxide-base58` changed to the limb conversion and the machine went
from loaded to quiet, and how much of the difference each accounts for
was not separated. The extended-key workloads (no criterion) measured
0.96 (`hd.xpub_string`) and 0.58 (`hd.parse_xpub`) cycling through 16,384
keys, against 0.95 and 0.50 at `2074168` for one key repeated.

**Slower than Go, outside the criteria.** Six workloads without a Phase 1
criterion took longer in Rust than in Go in this run: secretbox,
`snacl.seal_32` 3.10, `snacl.open_32` 3.99, `snacl.seal_111` 2.86 and
`snacl.open_111` 3.26 times Go's time (the first entry, "Outside the
criteria"; ADR-0014, addendum of 2026-11-19, item 3);
`dcrutil.amount_string` 2.26 (the first entry, "Outside the criteria";
ADR-0014, addendum of 2026-11-19, item 4); and `kdf.argon2id_t4` 1.14
(the first entry, "Outside the criteria", and the entry "Argon2id with
parallel lanes"; ADR-0014, addendum of 2026-11-19, item 7). This entry
adds nothing about them beyond the figures in the table.

**The CI gate's baselines.** The four cycling workloads' baselines in
`crates/purse-bench/gate-baseline.tsv` are this entry's pooled ratios to
three places: `crypto.base58check_encode` 0.454 (was 0.950),
`crypto.base58check_decode` 0.780 (was 0.982), `hd.xpub_string` 0.955
(was 0.943) and `hd.parse_xpub` 0.576 (was 0.501); the old values were
measured on one repeated input, a different workload. The other fourteen
baselines are unchanged.

**What this entry does not show.** Other machines: one desktop, one
x86_64 processor, Linux only; no other x86_64 processor, no ARM, no
macOS or Windows, and not GitHub's runners, on which the CI gate runs.
More than 4 threads, and a run with the measured cores' SMT siblings
reserved.
Memory use; the account blobs' XChaCha20-Poly1305 seal and open (not a
workload); profiles (none taken).
The 15%-warn and 25%-fail ratio gates (ADR-0014, section 4,
"Regressions"): none was applied, since no earlier dedicated-machine run
exists to compare with; this entry is the first such reference. Against
the first entry and the entry at `2074168`, from the same machine while
other work ran on it, no ratio rose by 25% or more. The largest rise is
`hd.parse_xpub`, whose workload changed to cycling, by about 15%: 0.576
against 0.501 in the first entry (its ratio to three places, the gate
baseline before this entry), 15.0%, which the rounding of 0.501 leaves
between 14.9% and 15.1%, so whether it passes 15% cannot be settled;
and 14.1% to 14.6% against `2074168`, whose medians (7.88 and 3.97 µs)
put its ratio between 0.503 and 0.505. (The two-decimal ratios, 0.58
against 0.50, overstate it.) The largest other rise is
`dcrutil.amount_string`, whose code is unchanged: 2.260 against 1.997 in
the first entry, 13.2%, and 2.16 at `2074168`.

Raw: `s1/`, `s2/`, `s3/` (`run-1-rust.txt` to `run-5-go.txt` with the
driver's start and end notes and load averages, `table.md`), the Go side
`s1/purse-bench-go`, the driver's logs `s1.log` to `s3.log`, `state.txt`
(the load average and a `top` snapshot before each session and after the
third), `binary.sha256` (the Rust binary's SHA-256), and the pooling
script `pool.py` with its output `pooled.txt`.

## purse-store

### 2026-11-19 — headers and filters by height or by hash; tables per commit

Brief §6 Phase 2 exit item (e): ADR-0014 Open point 6 and ADR-0003 Open
point 9, answered in ADR-0003's addendum of the same date.

- **Machine:** d1, carrying other work: load average 27, 9 and 13 at the
  end of the three runs, so the sync of a single durable commit took
  between 8 and 20 ms depending on the run.
- **Commits:** dcr-purse `6ea843d` with the uncommitted `purse-store`
  change that adds this row (its `purse-store` code is that of the commit
  adding this entry, which was later stacked on the commits before it);
  redb 5.0.0; Rust 1.100.0, release profile. Go: not run.
- **Harness:** `crates/purse-store/tests/measure.rs`, both ignored tests,
  `--test-threads 1`, three runs back to back, 10:12 to 10:22 UTC. Every
  store is a real file committed through `Store::update` with
  `Durability::Immediate`, under a backend that counts what reaches redb's
  file backend. Bytes, writes and
  syncs were identical in all three runs; times are the median of the three
  runs' figures with their range.
- **Raw:** per run, `headers-and-filters.txt`, `tables-per-commit.txt` and
  the test log; not retained.

**`headers_and_filters_by_height_or_hash`.** 1,050,000 generated blocks,
180-byte headers, filters of 170 to 369 bytes (16-byte key plus filter),
525 durable commits of 2,000 blocks; then 200 one-block commits; then
100,000 warm header reads by height and by hash and 200 warm runs of 2,000
consecutive filters by height. Layouts as in the ADR-0003 addendum.

| figure | hash | height | merged |
|---|---:|---:|---:|
| ingest, s | 90.0 (89.3–91.5) | 32.4 (30.1–45.5) | 32.5 (28.8–43.2) |
| ingest bytes written | 13.99 GiB | 4.06 GiB | 4.05 GiB |
| ingest write calls; syncs | 3,667,272; 543 | 1,065,867; 543 | 1,062,337; 543 |
| 2,000-block commit (last 50), p50 ms | 201.8 (198.0–212.8) | 71.9 (68.3–88.9) | 65.2 (64.8–69.2) |
| 2,000-block commit (last 50), p90 ms | 224.8 (219.0–246.2) | 81.6 (73.9–185.6) | 70.2 (69.6–88.1) |
| bytes per 2,000-block commit | 32.25 MiB | 9.21 MiB | 9.18 MiB |
| one-block commit, p50 ms | 18.25 (9.73–18.78) | 18.28 (17.40–19.46) | 18.59 (17.01–19.84) |
| bytes and writes per one-block commit | 85.2 KiB, 22.2 | 84.4 KiB, 22.0 | 52.5 KiB, 14.0 |
| header by height, warm, µs | 1.59 (1.40–2.12) | 0.65 (0.52–1.76) | 0.80 (0.78–0.88) |
| header by hash, warm, µs | 0.87 (0.81–1.02) | 1.57 (1.47–3.81) | 1.87 (1.81–2.28) |
| 2,000 filters by height, warm, ms | 1.79 (1.64–1.88) | 0.17 (0.16–0.44) | 0.26 (0.24–0.40) |
| file after ingest; after close | 1,088; 1,088 MiB | 1,088; 1,029 MiB | 1,088; 1,031 MiB |

**`commit_cost_by_tables_touched`.** 15 tables of 100,000 rows each
(36-byte random keys, 60-byte values), 272 MiB, grown in 20,000-row
commits; then 100 commits per spread of 30 new random-key rows over k
tables chosen at random, the spreads interleaved.

| k | bytes per commit | writes per commit | syncs | p50 ms | p90 ms |
|---:|---:|---:|---:|---:|---:|
| 1 | 222.6 KiB | 56.6 | 1.0 | 18.21 (7.59–19.30) | 20.72 (10.34–21.95) |
| 2 | 245.9 KiB | 62.4 | 1.0 | 18.38 (7.82–19.48) | 20.79 (10.97–22.16) |
| 4 | 264.6 KiB | 67.1 | 1.0 | 18.36 (7.96–19.69) | 20.25 (11.13–22.11) |
| 8 | 287.6 KiB | 72.8 | 1.0 | 18.62 (8.39–19.60) | 21.19 (11.21–21.84) |
| 15 | 319.8 KiB | 80.9 | 1.0 | 19.11 (8.77–20.16) | 22.13 (12.77–22.86) |

Within each run, k = 15 took 0.86, 0.90 and 1.18 ms longer than k = 1 at
the median. Not measured: cold reads (the page cache was not dropped),
reorganisations and detached rows, relaxed durability in the three
layouts, other platforms and file systems.

### 2026-11-19 — the chain tables keyed by height, as built

Schema version 1 with main-chain headers and filters keyed by height and
detached ones by hash (ADR-0003, addendum "Chain tables keyed by height,
as built"), measured through the chain operations beside the three raw
layouts of the entry above, in one session.

- **Machine:** d1, carrying other work (builds and tests of other
  worktrees): one-minute load average 8.2 at the start of the first run,
  22.4 and 25.0 at the ends of the first and second, 6.9 at the end of the
  third. Not pinned. The sync of a single durable commit took between
  about 6 and 19 ms depending on the run, so every time below that a
  commit's sync dominates moves with the load.
- **Commits:** dcr-purse `b44f267` with the uncommitted change that keys
  the chain tables by height and adds this entry; redb 5.0.0; Rust
  1.100.0, release profile. Go: not run (Rust against Rust).
- **Harness:** `crates/purse-store/tests/measure.rs`, both ignored tests,
  `--test-threads 1`, three runs back to back, 22:06:02 to 22:20:44 UTC:

  ```text
  PURSE_STORE_BENCH_DIR=<scratch directory> cargo test --release -p purse-store \
      --locked --test measure -- --ignored --nocapture --test-threads 1
  ```

  Bytes, writes and syncs were identical in all three runs; times are the
  median of the three runs' figures with their range.
- **Raw:** per run, `headers-and-filters.txt`, `tables-per-commit.txt`,
  the test log and the start and end notes with the load averages; not
  retained.

**`headers_and_filters_by_height_or_hash`.** The workload of the entry
above (1,050,000 blocks, 525 commits of 2,000, then 200 one-block commits
and the warm reads), now in five layouts: *hash*, *height* and *merged*
written as raw rows as before; *chain*, the layout as built, written
through `WriteTx::connect_blocks` in durable `Store::update`s and read
through `ReadTx::header_at`, `ReadTx::header` and `ReadTx::cfilters_in`
(headers of the same size, with the height and previous-block fields the
operations check set); *chain-relaxed*, the same with the ingest as
`InitialSync` batches at the default interval (a durable commit every
50th batch and at `finish`), the tip commits durable. On the two *chain*
files, also 100 durable reorganisations per depth at the tip, alternating
between the main chain's last blocks and a branch of as many.

| figure | hash | height | merged | chain | chain-relaxed |
|---|---:|---:|---:|---:|---:|
| ingest, s | 103.9 (97.9–134.8) | 37.5 (33.0–53.1) | 33.3 (30.0–67.4) | 33.9 (30.1–36.4) | 9.3 (8.5–10.8) |
| ingest bytes written | 13.99 GiB | 4.06 GiB | 4.05 GiB | 4.06 GiB | 1.09 GiB |
| ingest write calls; syncs | 3,667,272; 543 | 1,065,867; 543 | 1,062,337; 543 | 1,065,867; 543 | 286,786; 29 |
| 2,000-block commit (last 50), p50 ms | 294.8 (218.2–302.9) | 80.1 (76.4–94.2) | 68.4 (64.5–75.6) | 68.5 (63.3–71.3) | 13.2 (12.7–16.0) |
| 2,000-block commit (last 50), p90 ms | 523.8 (283.2–627.6) | 99.0 (95.6–160.9) | 79.9 (69.1–111.8) | 83.2 (68.0–87.7) | 15.8 (13.2–17.3) |
| bytes per 2,000-block commit (last 50, mean) | 32.25 MiB | 9.21 MiB | 9.18 MiB | 9.21 MiB | 2.64 MiB |
| one-block commit, p50 ms | 10.80 (10.25–18.93) | 11.40 (9.31–19.63) | 17.23 (9.41–19.22) | 10.02 (9.41–17.02) | 10.57 (6.10–10.62) |
| bytes and writes per one-block commit | 85.2 KiB, 22.2 | 84.4 KiB, 22.0 | 52.5 KiB, 14.0 | 84.4 KiB, 22.0 | 84.4 KiB, 22.0 |
| header by height, warm, µs | 1.91 (1.34–2.08) | 0.81 (0.77–1.23) | 0.85 (0.75–0.96) | 0.73 (0.64–0.77) | 0.76 (0.68–0.87) |
| header by hash, warm, µs | 1.00 (0.66–1.02) | 1.77 (1.75–2.58) | 1.86 (1.61–2.39) | 1.62 (1.55–1.72) | 1.63 (1.54–2.08) |
| 2,000 filters by height, warm, ms | 1.98 (1.90–2.20) | 0.19 (0.18–0.26) | 0.28 (0.25–0.29) | 0.16 (0.15–0.17) | 0.17 (0.16–0.20) |
| file after ingest; after close | 1,088; 1,088 MiB | 1,088; 1,029 MiB | 1,088; 1,031 MiB | 1,088; 1,029 MiB | 1,088; 1,088 MiB |

| reorganisation at the tip (durable) | chain | chain-relaxed file |
|---|---:|---:|
| depth 1, p50 ms | 10.20 (9.72–18.54) | 10.49 (6.29–10.76) |
| depth 1, p90 ms | 13.01 (10.19–27.25) | 11.29 (6.59–12.14) |
| depth 6, p50 ms | 11.20 (10.49–19.56) | 11.31 (7.09–19.12) |
| depth 6, p90 ms | 12.58 (11.01–36.56) | 18.50 (7.70–19.86) |
| bytes and writes per commit, depth 1 | 100.4 KiB, 26.0 | 100.4 KiB, 26.0 |
| bytes and writes per commit, depth 6 | 184.4 KiB, 47.0 | 184.4 KiB, 47.0 |

Read against each other: the chain operations write exactly the bytes of
the raw height layout (4.06 GiB, 9.21 MiB per batch, 84.4 KiB per tip
commit), so their extra reads per block (the hash index, the two detached
tables, the tip) cost no I/O; their time is within this session's noise
of the raw layout's (33.9 against 37.5 s at the median, the raw layout's
first run at the load's peak). Keyed by hash, the same ingest writes 3.45
times the bytes and, at the median, took 3.1 times as long as *chain*
(the entry above: 3.4 and 2.8). With relaxed batches the ingest writes
1.09 GiB in 29 syncs and took 9.3 s, 3.6 times faster than *chain* with
every batch durable. The relaxed per-batch mean is spread over the
durable commits that write what the relaxed ones kept in memory; a
relaxed batch alone writes almost nothing. A reorganisation of one block
at the tip writes 100.4 KiB in 26 writes, against 84.4 KiB in 22 for
connecting one block: the detached tables' leaves on top.

**`commit_cost_by_tables_touched`.** Unchanged workload.

| k | bytes per commit | writes per commit | syncs | p50 ms | p90 ms |
|---:|---:|---:|---:|---:|---:|
| 1 | 222.6 KiB | 56.6 | 1.0 | 7.70 (7.56–18.31) | 13.40 (8.87–21.98) |
| 2 | 245.9 KiB | 62.4 | 1.0 | 7.87 (7.81–17.67) | 14.65 (9.60–21.75) |
| 4 | 264.6 KiB | 67.1 | 1.0 | 8.16 (8.01–17.83) | 15.14 (9.53–22.73) |
| 8 | 287.6 KiB | 72.8 | 1.0 | 8.42 (8.33–18.97) | 15.26 (9.49–22.94) |
| 15 | 319.8 KiB | 80.9 | 1.0 | 8.72 (8.65–18.89) | 16.04 (9.87–22.80) |

Bytes and writes are those of the entry above; the times are lower in two
of the three runs, the machine's syncs being faster then.

**What this entry does not show.** A dedicated machine's figures; cold
reads (the page cache was not dropped); headers from a real chain (the
generated ones are random bytes, which neither redb nor the counting
backend compresses, so the byte counts do not depend on it); deep
reorganisations (above 6 blocks) on a grown file; other platforms and file
systems.

### 2026-11-20 — `purse-store` against dcrwallet's udb on the same workload

Brief §6 Phase 2 exit, last item; ADR-0014 §4's row for Phases 2 and 3.
Recorded in ADR-0003's addendum "`purse-store` against dcrwallet on the
same workload", which says what each side runs and why.

- **Machine:** d1, shared, lightly loaded: one-minute load average 1.08
  at the first session's start and 1.31 at its end, 1.59 and 1.56 at the
  second's, 1.56 and 2.10 at the third's. The whole test was pinned with
  `taskset -c 12-15` (four cores of one die; their SMT siblings were not
  reserved), and both sides inherited that pinning. Nothing was pinned
  away from those cores. 2026-11-20, 23:32:35 to 23:34:59, 23:35:09 to
  23:37:33 and 23:37:33 to 23:39:58 UTC.
- **Commits:** dcr-purse `a5cdb88` with the uncommitted changes that add
  the remaining records and the backup path to `purse-store`, and this
  measurement (`crates/purse-udb/tests/measure.rs`, storebench's `hot`
  command); dcroxide `2074168`; redb 5.0.0; Rust 1.100.0, `cargo test
  --release` (the workspace's release profile: thin LTO, one codegen
  unit). Go: dcrwallet `54b85b33`
  (`v5.0.1-0.20261105142009-54b85b336077`) over bbolt v1.3.12, built with
  Go 1.27.4 (`go1.27.4-X:nodwarf5`).
- **Workload:** generated from a fixed seed, the same in all three
  sessions: simnet, four BIP0044 accounts, 40,000 blocks (300 at the
  tip), 100,075 wallet transactions (70,209 receives, 29,866 sends),
  72,242 recorded addresses, 58,382 unspent outputs at the end. The
  canonical exports of the two databases were equal line for line in
  every session (Go's export file, 257,160 lines, had the same MD5 in all
  three), and every query's check value was equal in every round.
- **Command** (three times, back to back):

  ```text
  PURSE_STORE_BENCH_DIR=<scratch directory> PURSE_REQUIRE_ORACLE=1 \
    taskset -c 12-15 cargo test --release -p purse-udb --locked --test measure -- \
    --ignored --nocapture --test-threads 1
  ```

  Each session runs three rounds, alternating which side goes first (Rust
  then Go, Go then Rust, Rust then Go). A query repeats at least 5 times
  and until a second has passed (at most 200), and a round reports its
  median. A range query decodes and keeps every transaction on both
  sides, and the check text is built after the timing on both sides. The
  history sync is timed once per side per session. The figures are the
  median of the 9 round medians per side (3 for the history sync) and
  their range.
- **Supersedes** a first run of the same day (22:27 to 22:36 UTC) whose
  Go side formatted each range's transactions inside the timed loop and
  whose Rust side did not; it recorded range ratios of 0.431 to 0.470
  (2.13x to 2.32x), inflated by that formatting (8 to 18 per cent of Go's
  range figures). Its other rows agree with these within their ranges.
- **Raw:** per session, `results.tsv`, `notes.txt`, `table.md` and Go's
  export; not retained.

| figure | Go median (range) | Rust median (range) | Rust/Go | Rust/Go by session |
|---|---|---|---|---|
| balance, account 0, minconf 1 | 93.59 ms (91.39–101.27 ms) | 930 ns (910 ns–1.48 µs) | 9.94e-6 | 9.83e-6, 1.47e-5, 1.05e-5 |
| balance, account 0, minconf 6 | 89.72 ms (88.08–96.37 ms) | 1.01 µs (980 ns–1.47 µs) | 1.13e-5 | 1.13e-5, 1.19e-5, 1.27e-5 |
| balance, account 3, minconf 1 | 90.17 ms (87.83–96.18 ms) | 880 ns (860 ns–1.29 µs) | 9.76e-6 | 9.77e-6, 1.03e-5, 1.08e-5 |
| balance, account 3, minconf 6 | 89.23 ms (87.24–92.57 ms) | 880 ns (860 ns–1.28 µs) | 9.86e-6 | 9.86e-6, 1.05e-5, 1.08e-5 |
| balance, all accounts, minconf 1 | 88.98 ms (87.41–93.13 ms) | 2.42 µs (2.36–2.60 µs) | 2.72e-5 | 2.74e-5, 2.90e-5, 2.73e-5 |
| range: last 1,000 blocks, backward | 7.13 ms (6.99–8.40 ms) | 3.82 ms (3.75–4.31 ms) | 0.536 | 0.605, 0.517, 0.535 |
| range: 1,000 blocks mid-chain, forward | 7.16 ms (6.75–8.76 ms) | 3.86 ms (3.71–4.29 ms) | 0.538 | 0.540, 0.525, 0.551 |
| range: 100 most recent transactions | 224.2 µs (219.3–235.2 µs) | 113.8 µs (109.7–118.1 µs) | 0.507 | 0.494, 0.509, 0.509 |
| range: whole history | 413.9 ms (398.6–435.5 ms) | 201.6 ms (194.5–238.6 ms) | 0.487 | 0.488, 0.505, 0.470 |
| 1,000 lookups by script, `Manager.Address` | 68.12 ms (68.03–70.40 ms) | 37.18 ms (36.95–38.35 ms) | 0.546 | 0.545, 0.545, 0.543 |
| 1,000 lookups by script, `AddrAccount` | 604.5 µs (596.5–633.5 µs) | 333.9 µs (326.9–387.7 µs) | 0.552 | 0.616, 0.546, 0.545 |
| 1,000 `LookupAccount` | 169.1 µs (167.9–170.5 µs) | 89.5 µs (87.6–96.2 µs) | 0.529 | 0.569, 0.521, 0.524 |
| 1,000 `AccountProperties` | 872.1 µs (846.4–908.3 µs) | 219.9 µs (213.5–224.7 µs) | 0.252 | 0.252, 0.246, 0.253 |
| commit: tip block, p50 | 13.60 ms (13.21–13.91 ms) | 8.52 ms (7.84–8.98 ms) | 0.627 | 0.622, 0.620, 0.632 |
| commit: record one address, p50 | 10.67 ms (10.52–11.30 ms) | 5.70 ms (5.39–7.27 ms) | 0.534 | 0.527, 0.527, 0.540 |
| ingest: history sync, per block | 488.4 µs (483.9–502.7 µs) | 288.1 µs (287.1–290.9 µs) | 0.590 | 0.593, 0.590, 0.579 |

On every row the ranges do not overlap, and in every session Rust was the
faster on every row. The tip-block commit's p90 was 15.54 ms
(15.07–16.98 ms) on Go and 10.30 ms (9.63–11.11 ms) on Rust. File sizes
after the history sync: bbolt 217,260,032 bytes, redb 159,780,864 bytes.
Go's history sync wrote 882,655,232 to 884,457,472 bytes (`write_bytes`);
the Rust side's bytes were not counted.

**What this entry does not show.** A dedicated machine's figures; cold
reads; the Rust side's transaction-store logic as Phase 3 will write it
(the test composes those rows itself, see the ADR addendum); stake,
coinbase, unmined and reorganisation paths and input selection; store
open, backup and crash recovery; memory; other platforms and file
systems.

*2026-11-26: the same command on the dedicated machine, with input
selection and `RandomUTXO` added, is the entry below; this entry's
figures stand as the shared desktop's.*

### 2026-11-26 — `purse-store` against dcrwallet's udb on the dedicated machine, with input selection

The store's run of record: ADR-0003 Open point M2, and ADR-0014 §4's row
for Phases 2 and 3 on the dedicated machine, made after the
transaction-store slice that ported input selection, as the addendum of
2026-11-24 to ADR-0014 decided. Recorded in ADR-0014's addendum "The
store's run of record" and by dated notes in ADR-0003.

- **Machine:** d1 with no other job running on it, which counts as the
  dedicated machine (ADR-0014, addendum of 2026-11-21, item 2); the run
  was made on the project owner's word that the machine was quiet. A
  `top` snapshot before the first session showed the processors 97.9%
  idle, three processes of a desktop application at 23.9%, 19.1% and
  4.8% of one CPU, a browser and the desktop compositor at 4.8% each,
  and `top` itself; one after the third session showed 98.0% idle, two
  kernel worker threads at 38.3% and 9.6%, four browser processes at
  4.8% each, and `top`. One-minute load average 0.51 at the first
  session's start (five- and fifteen-minute 0.40 and 0.38), and 1.03,
  1.14 and 1.08 at the ends of the three sessions (five- and
  fifteen-minute 0.99 and 0.70 at the last): about one runnable task,
  the measured processes themselves. The whole test was pinned with
  `taskset -c 12-15` as in the entry above (four cores of one die; their
  SMT siblings not reserved; nothing pinned away from them), and both
  sides inherited that pinning. 2026-11-26, 05:04:43 to 05:07:20,
  05:07:20 to 05:09:57 and 05:09:58 to 05:12:35 UTC.
- **Commits:** dcr-purse `d61c5d4`, a clean checkout, which includes the
  slice that ported input selection, `RandomUTXO` and `Spender`
  (`4c8a134`); dcroxide `1587ca1`; redb 5.0.0; Rust 1.100.0, `cargo test
  --release` (the workspace's release profile). Go: dcrwallet `54b85b33`
  (`v5.0.1-0.20261105142009-54b85b336077`) over bbolt v1.3.12, built with
  Go 1.27.4 (`go1.27.4-X:nodwarf5`). The release test binary and the Go
  side were built before the sessions, by an untimed run of
  `same_data_and_answers_on_both_sides`.
- **Workload:** the entry above's, from the same fixed seed and the same
  in all three sessions: simnet, four BIP0044 accounts, 40,000 blocks
  (300 at the tip), 100,075 wallet transactions (70,209 receives, 29,866
  sends), 72,242 recorded addresses, 58,382 unspent outputs at the end.
  The canonical exports of the two databases were equal line for line in
  every session; Go's export file had 257,160 lines and the MD5
  `f93cdfa1b0ab61df772186ace4d7d4ef` in all three (the entry above gives
  the same line count and no MD5); and every timed query's check value
  was equal to the other side's in every round. The test asserts both,
  and all three sessions passed.
- **Command** (three times, back to back; each exited 0 with `test
  result: ok. 1 passed`):

  ```text
  PURSE_STORE_BENCH_DIR=<scratch directory> PURSE_REQUIRE_ORACLE=1 \
    taskset -c 12-15 cargo test --release -p purse-udb --locked --test measure -- \
    --ignored --nocapture --test-threads 1
  ```

  The method is the entry above's: three rounds a session, alternating
  which side goes first; a query repeats at least 5 times and until a
  second has passed (at most 200), and a round reports its median; the
  history sync is timed once per side per session. The figures are the
  median of the 9 round medians per side (3 for the history sync) and
  their range, recomputed from the three sessions' `results.tsv` and
  equal to the pooled file and to every session's `table.md`; durations
  are rounded half up from the exact medians, ratios computed from the
  unrounded ones.
- **What the figures measure.** As the header of
  `crates/purse-udb/tests/measure.rs` states, the transaction-store rows
  (`blocks`, `history`, `tx_mined`, `credits`, `debits`, `unspent`,
  `balances`, `balance_heights`, `acct_history`) are still written by the
  measurement's own composition, and the balance and range queries read
  them through it (the spike's code on `purse-store`'s typed tables): on
  those rows the figures measure the schema and the store, plus
  `purse-udb`'s address manager as built. Only input selection
  (`MakeInputSource` with `SelectInputs`) and `RandomUTXO` run
  `purse-udb`'s transaction-store code, over the rows the workload
  writes. This run therefore settles M2 and gives input selection's first
  figures. It is not M3 (ADR-0003 Open point M3: the same test calling
  `purse-udb`'s transaction-store functions for the writes and the
  queries, with stake, unmined and reorganisation operations added, as
  part of Phase 3's exit), which is not done and stays owed.
- **Selection's randomness.** Both sides seed their random stream from
  the operating system, so their random choices differ from call to
  call. Only the selection of every output of account 0 (target 0) is
  compared as a set, and the one-coin and 50-coin selections are checked
  for covering their target (the header of `measure.rs`). The 1,000
  `RandomUTXO` calls are checked by how many found an output, a count
  the two sides must agree on (the `random_utxo/minconf=1` check in
  `measure.rs`'s `rust_hot` and in storebench's `hot.go`). Those four
  figures time the same operation over the same rows on both sides, not
  the same choices.
- **Raw:** per session, `results.tsv`, `notes.txt`, `table.md` and Go's
  export `export-go.txt`; the test logs `session-1.log` to
  `session-3.log`; `top-before.txt` and `top-after.txt`; `run-facts.txt`;
  and `pooled.tsv`, the pooled figures; not retained.

| figure | Go median (range) | Rust median (range) | Rust/Go | Rust/Go by session | Rust/Go, entry above (shared desktop) |
|---|---|---|---|---|---|
| balance, account 0, minconf 1 | 94.54 ms (87.90–96.24 ms) | 1.45 µs (900 ns–1.49 µs) | 1.53e-5 | 1.53e-5, 1.55e-5, 1.06e-5 | 9.94e-6 |
| balance, account 0, minconf 6 | 88.04 ms (86.60–92.24 ms) | 1.57 µs (980 ns–1.63 µs) | 1.78e-5 | 1.80e-5, 1.84e-5, 1.21e-5 | 1.13e-5 |
| balance, account 3, minconf 1 | 87.66 ms (86.71–92.15 ms) | 930 ns (850 ns–1.36 µs) | 1.06e-5 | 1.06e-5, 1.10e-5, 1.05e-5 | 9.76e-6 |
| balance, account 3, minconf 6 | 86.99 ms (86.45–92.28 ms) | 930 ns (850–950 ns) | 1.07e-5 | 1.05e-5, 1.08e-5, 1.05e-5 | 9.86e-6 |
| balance, all accounts, minconf 1 | 87.29 ms (86.85–92.37 ms) | 2.57 µs (2.34–2.88 µs) | 2.94e-5 | 2.94e-5, 2.98e-5, 2.94e-5 | 2.72e-5 |
| range: last 1,000 blocks, backward | 6.81 ms (6.78–6.86 ms) | 3.74 ms (3.59–3.95 ms) | 0.549 | 0.553, 0.545, 0.546 | 0.536 |
| range: 1,000 blocks mid-chain, forward | 6.68 ms (6.60–6.74 ms) | 3.64 ms (3.62–3.72 ms) | 0.545 | 0.554, 0.545, 0.540 | 0.538 |
| range: 100 most recent transactions | 216.0 µs (213.1–222.0 µs) | 111.6 µs (108.1–115.7 µs) | 0.517 | 0.523, 0.508, 0.513 | 0.507 |
| range: whole history | 385.8 ms (382.1–388.4 ms) | 188.7 ms (180.0–193.2 ms) | 0.489 | 0.499, 0.490, 0.487 | 0.487 |
| 1,000 lookups by script, `Manager.Address` | 66.79 ms (66.67–67.19 ms) | 36.72 ms (36.69–36.82 ms) | 0.550 | 0.551, 0.550, 0.548 | 0.546 |
| 1,000 lookups by script, `AddrAccount` | 592.0 µs (589.4–614.5 µs) | 305.2 µs (287.0–341.6 µs) | 0.516 | 0.515, 0.549, 0.490 | 0.552 |
| 1,000 `LookupAccount` | 171.6 µs (170.3–174.5 µs) | 88.43 µs (87.59–97.55 µs) | 0.515 | 0.556, 0.515, 0.515 | 0.529 |
| 1,000 `AccountProperties` | 858.4 µs (828.3–895.5 µs) | 208.9 µs (205.0–217.4 µs) | 0.243 | 0.245, 0.243, 0.240 | 0.252 |
| commit: tip block, p50 | 13.78 ms (13.62–13.92 ms) | 8.50 ms (7.86–8.71 ms) | 0.617 | 0.617, 0.584, 0.625 | 0.627 |
| commit: record one address, p50 | 11.02 ms (10.61–12.77 ms) | 5.57 ms (5.39–5.84 ms) | 0.506 | 0.498, 0.521, 0.505 | 0.534 |
| ingest: history sync, per block | 485.9 µs (485.8–490.5 µs) | 280.0 µs (279.3–282.0 µs) | 0.576 | 0.575, 0.576, 0.575 | 0.590 |
| selection: every output of account 0, minconf 1 | 183.0 ms (182.3–185.3 ms) | 69.29 ms (67.32–70.15 ms) | 0.379 | 0.379, 0.380, 0.372 | — |
| selection: one coin from account 0, minconf 1 | 107.7 µs (106.4–115.5 µs) | 8.57 µs (8.20–8.70 µs) | 0.0796 | 0.0768, 0.0798, 0.0800 | — |
| selection: one coin from account 3, minconf 1 | 149.5 µs (146.4–156.5 µs) | 27.70 µs (25.47–31.14 µs) | 0.185 | 0.185, 0.191, 0.182 | — |
| selection: 50 coins from account 0, minconf 0 | 13.83 ms (13.62–14.02 ms) | 5.47 ms (5.43–5.50 ms) | 0.396 | 0.398, 0.395, 0.399 | — |
| 1,000 `RandomUTXO`, minconf 1 | 2.98 ms (2.86–3.05 ms) | 1.62 ms (1.61–1.66 ms) | 0.545 | 0.548, 0.540, 0.553 | — |

The selections are `MakeInputSource` with `SelectInputs` for the targets
named: 0 (every output), one coin (100,000,000 atoms) and 50 coins
(5,000,000,000 atoms); account 3 is the last and smallest account. On
every row the ranges do not overlap, and in every session Rust was the
faster on every row; the closest is the tip-block commit, Go's fastest
round (13.62 ms) 1.56 times Rust's slowest (8.71 ms). The tip-block
commit's p90 was 15.77 ms (15.45–16.28 ms) on Go and 10.22 ms
(9.52–10.35 ms) on Rust. File sizes after the history sync, the same in
all three sessions: bbolt 217,260,032 bytes, redb 159,780,864 bytes, as
in the entry above. Go's history sync wrote 879,853,568 to 882,814,976
bytes (`write_bytes`); the Rust side's bytes were not counted.

**Against ADR-0014's row for Phases 2 and 3** (N = 1,000 for a balance
query, N = 1.5 for a range query, no slower than Go on ADR-0003's
workload: ADR-0014, addendum of 2026-11-21, item 1), as dcrwallet's time
over purse-store's from the medians above:

- *A balance at least 1,000 times faster:* met. The lowest of the five
  balance figures is the balance of all accounts, 33,966 times faster;
  the five lie between 33,966x and 94,263x, and no session's figure is
  below 33,574x.
- *A range query at least 1.5 times faster:* met. The lowest of the four
  range figures is the last 1,000 blocks backward, 1.82 times faster
  (1.8217); the four lie between 1.82x and 2.04x, no session's figure is
  below 1.80x (1,000 blocks mid-chain forward, the first session), and
  Go's fastest round over Rust's slowest is at least 1.71x on every range
  figure.
- *No slower than Go:* met on all 21 figures. The worst ratio is the
  tip-block commit, Rust's time 0.617 of Go's (1.62 times faster), and
  0.625 in its worst session.

**Against the entry above** (the shared desktop, lightly loaded, at
dcr-purse `a5cdb88` with uncommitted changes and dcroxide `2074168`),
for the sixteen figures both entries have: Go's balances 86.99 to
94.54 ms here against 88.98 to 93.59 ms there, and Rust's 930 ns to
2.57 µs against 880 ns to 2.42 µs. Rust's two balances of account 0 were
900 to 990 ns (minconf 1) and 980 ns to 1.07 µs (minconf 6) in four of
the nine rounds, the first round of each session and the third of the
third, and 1.45 to 1.49 µs and 1.57 to 1.63 µs in the other five; their
ratios, 1.53e-5 and 1.78e-5, are 54% and 58% above the entry above's
(9.94e-6 and 1.13e-5), and the other three balances' ratios 8% to 9%
above. The lowest balance figure was 36,800x there and is 33,966x here;
the lowest range figure 1.86x there (1,000 blocks mid-chain, forward)
and 1.82x here (the last 1,000 blocks, backward, 1.87x there). Of the
eleven other figures, the four range ratios and `Manager.Address` are
0.4% to 2.4% above the entry above's, and the other six 1.6% to 6.6%
below. No cause of these differences was examined. No 15%-warn or
25%-fail gate (ADR-0014 §4, "Regressions") was applied: this is the
store's first dedicated-machine run, and no earlier one exists to
compare with.

**What this entry does not show.** M3: the transaction store's own
write path and its balance and range queries (the test composes those
rows and queries itself), and stake, coinbase, unmined,
stake-invalidation and reorganisation paths, all owed at Phase 3's exit;
selections whose random choices are the same on both sides; cold reads
(the page cache was not dropped); the spike's 1m size; store open,
backup and crash recovery; memory; the Rust side's bytes written; more
than 4 threads, other processors, other platforms and file systems.

*2026-11-29: M3, the same test calling `purse-udb`'s transaction store
for the writes and the queries over a workload with stake, unmined and
reorganisation operations, was made on the dedicated machine: the entry
below. This entry's figures stand as those of the measurement's own
composition of the transaction-store rows.*

### 2026-11-29 — `purse-udb`'s transaction store against dcrwallet's udb on the dedicated machine (M3)

M3's run of record: ADR-0003 Open point M3, the store measured again at
Phase 3's exit with `purse-udb`'s `TxStore` writing and answering through
its own functions with storebench's call sequence, over a workload with
stake, unmined and reorganisation operations; and ADR-0014 §4's row for
Phases 2 and 3 measured again on that code. Recorded in ADR-0014's
addendum "M3's run of record" and by dated notes in ADR-0003.

- **Machine:** d1 with no other job running on it, which counts as the
  dedicated machine (ADR-0014, addendum of 2026-11-21, item 2); the run
  was made on the project owner's word, 2026-11-29, that the machine was
  quiet. A `top` snapshot before the first session showed the processors
  99.7% idle, a VPN daemon at 4.7% of one CPU, and `top` itself; one
  after the third session showed 98.0% idle, two kernel worker threads at
  38.4% and 14.4%, a password manager's two processes at 4.8% each, and
  `top`. One-minute load average 1.07 at the first session's start (five-
  and fifteen-minute 0.84 and 0.56), and 1.10, 1.78 and 1.33 at the ends
  of the three sessions as the driver recorded them (five- and
  fifteen-minute 1.27 and 0.94 at the last); the test's own notes, read
  just before each session ended, give 1.10, 1.68 and 1.33. What made up
  the load beyond the measured processes was not recorded beyond the two
  snapshots. The frequency governor was `powersave`, as the machine table
  says (read, not changed). The whole test was pinned with `taskset -c
  12-15` as in the entries above (four cores of one die; their SMT
  siblings not reserved; nothing pinned away from them), and both sides
  inherited that pinning. 2026-11-29, 05:20:28 to 05:23:45, 05:23:45 to
  05:27:02 and 05:27:02 to 05:30:19 UTC.
- **Commits:** dcr-purse `4f0a392`, a clean checkout, which holds the
  whole transaction store and M3's harness (`crates/purse-udb/tests/measure.rs`
  and storebench's matching call sequence); dcroxide `1587ca1`; redb
  5.0.0; Rust 1.100.0, `cargo test --release` (the workspace's release
  profile). Go: dcrwallet `54b85b33`
  (`v5.0.1-0.20261105142009-54b85b336077`) over bbolt v1.3.12, built with
  Go 1.27.4 (`go1.27.4-X:nodwarf5`). The release test binary and the Go
  side were built before the sessions, by an untimed run of
  `same_data_and_answers_on_both_sides` (98 crates compiled; the test
  passed).
- **Workload:** M3's, as the header of `measure.rs` describes it, from
  the same fixed seed and the same in all three sessions: simnet, four
  BIP0044 accounts, 40,000 blocks, the last 300 at the tip one write
  transaction each (315 block operations at the tip, the blocks the
  reorganisations connect included), 107,559 wallet transactions, 82,272
  recorded addresses, 61,073 unspent outputs at the end. Its operations:
  69,993 receives, 30,394 sends, 3,208 ticket purchases, 3,167 votes, 32
  revocations (28 of missed votes, 4 of expired tickets), 198
  disapprovals in the history sync, after which 467 transactions were
  mined again; at the tip, 224 sends, 31 tickets and 22 votes recorded
  unmined, 23 sends recorded unpublished, 231 unmined transactions mined
  later, 22 removed by a double spend, 22 abandoned, and 10
  reorganisations (six of one block, three of two, one of three; 15
  blocks detached), each leaving one send unmined to the end.
  `PruneUnmined` removed nothing on either side. The canonical exports of
  the two databases were equal line for line in every session; Go's
  export file had 272,503 lines and the MD5
  `e48e701f45d5e7ac720ff2162257a770` in all three; and every timed
  query's check value was equal to the other side's in every round. The
  test asserts both, and all three sessions passed.
- **Command** (three times, back to back; each exited 0 with `test
  result: ok. 1 passed`, in 196.96 s, 196.87 s and 196.42 s):

  ```text
  PURSE_STORE_BENCH_DIR=<scratch directory> PURSE_REQUIRE_ORACLE=1 \
    taskset -c 12-15 cargo test --release -p purse-udb --locked --test measure -- \
    --ignored --nocapture --test-threads 1
  ```

  The method is the entry above's, over M3's workload: three rounds a
  session, alternating which side goes first; each round copies its
  side's file as the history sync left it, ingests the tip into it (Go in
  a fresh oracle process, Rust on a freshly opened store) and runs the
  queries; a query repeats at least 5 times and until a second has passed
  (at most 200), and a round reports its median; a commit figure is the
  median of the round's commits of that kind (290 tip blocks, 50 of them
  holding a stake transaction, 10 reorganisations, 277 unmined inserts,
  22 abandons and 20 address records a round); the history sync is timed
  once per side per session. The figures are the median of the 9 round
  medians per side (3 for the history sync) and their range, recomputed
  from the three sessions' `results.tsv` and equal to the pooled file and
  to every session's `table.md`; durations are rounded half up from the
  exact medians, ratios computed from the unrounded ones.
- **What the figures measure.** As the header of
  `crates/purse-udb/tests/measure.rs` states, the Rust side now ingests
  through `TxStore`'s own functions with storebench's call sequence
  (`InsertMinedTx`, `AddCredit`, the ticket commitments and their
  redemption, `Rollback` for a reorganisation, the unmined path,
  `AbandonTransaction`'s removal and `PruneUnmined`), and every timed
  query calls `TxStore`'s own query functions. The balance, range,
  history-sync and tip-block commit figures therefore measure the code
  that ships, which in the entries above they did not; the lookups and
  the address commit are the address manager's code, unchanged; input
  selection and `RandomUTXO` run the same code as in the entry above,
  over the rows the transaction store now writes. Six figures are new,
  the last six rows. This is M3.
- **The range figures and the batch copy.** `TxStore::range_transactions`
  lends each batch to its callback and drops it after the call, so the
  Rust side copies every batch deeply (each decoded transaction and list
  allocated again), where storebench's copy of udb's batch shares its
  transactions' memory with udb (the header of `measure.rs`). Part of
  each Rust range figure is that copy; this run does not separate its
  share from the walk's. Whether the batches are handed by value is the
  question ADR-0003 records beside Open point M3 (decided after this
  run: they stay lent).
- **Selection's randomness.** As in the entry above: both sides seed
  their random stream from the operating system; only the selection of
  every output of account 0 (target 0) is compared as a set, the one-coin
  and 50-coin selections are checked for covering their target, and the
  1,000 `RandomUTXO` calls by how many found an output. Those four
  figures time the same operation over the same rows on both sides, not
  the same choices.
- **Raw:** per session, `results.tsv`, `notes.txt`, `table.md` and Go's
  export `export-go.txt`; the test logs `session-1.log` to
  `session-3.log` and the untimed build's `prebuild.log`; `before.txt`
  and `after.txt` (the `top` snapshots) and `sessions.txt` (the driver's
  times and load averages); and `pooled.txt`, the pooled figures; not
  retained.

| figure | Go median (range) | Rust median (range) | Rust/Go | Rust/Go by session | Rust/Go, entry of 2026-11-26 (other workload) |
|---|---|---|---|---|---|
| balance, account 0, minconf 1 | 107.3 ms (103.0–110.7 ms) | 5.36 µs (4.91–7.84 µs) | 5.00e-5 | 5.04e-5, 4.98e-5, 4.86e-5 | 1.53e-5 |
| balance, account 0, minconf 6 | 99.72 ms (98.49–106.0 ms) | 5.61 µs (5.11–5.66 µs) | 5.63e-5 | 5.68e-5, 5.64e-5, 5.47e-5 | 1.78e-5 |
| balance, account 3, minconf 1 | 100.2 ms (98.08–105.9 ms) | 5.27 µs (4.82–5.33 µs) | 5.26e-5 | 5.34e-5, 5.26e-5, 5.23e-5 | 1.06e-5 |
| balance, account 3, minconf 6 | 99.84 ms (97.73–105.5 ms) | 5.63 µs (5.16–5.66 µs) | 5.64e-5 | 5.66e-5, 5.65e-5, 5.59e-5 | 1.07e-5 |
| balance, all accounts, minconf 1 | 100.3 ms (98.81–105.8 ms) | 5.26 µs (4.81–5.32 µs) | 5.25e-5 | 5.31e-5, 5.24e-5, 5.24e-5 | 2.94e-5 |
| range: last 1,000 blocks, backward | 8.45 ms (8.33–8.66 ms) | 5.27 ms (5.04–5.48 ms) | 0.623 | 0.611, 0.623, 0.628 | 0.549 |
| range: 1,000 blocks mid-chain, forward | 7.12 ms (6.97–7.37 ms) | 4.52 ms (4.50–4.70 ms) | 0.634 | 0.643, 0.632, 0.626 | 0.545 |
| range: 100 most recent transactions | 233.5 µs (229.9–241.1 µs) | 142.8 µs (139.9–157.7 µs) | 0.612 | 0.616, 0.604, 0.603 | 0.517 |
| range: whole history | 424.1 ms (419.5–438.2 ms) | 235.5 ms (226.6–240.6 ms) | 0.555 | 0.552, 0.549, 0.558 | 0.489 |
| 1,000 lookups by script, `Manager.Address` | 67.21 ms (67.11–67.64 ms) | 36.69 ms (36.64–36.74 ms) | 0.546 | 0.546, 0.546, 0.544 | 0.550 |
| 1,000 lookups by script, `AddrAccount` | 595.1 µs (593.3–606.9 µs) | 295.0 µs (290.4–327.2 µs) | 0.496 | 0.490, 0.495, 0.498 | 0.516 |
| 1,000 `LookupAccount` | 169.3 µs (168.4–170.2 µs) | 93.21 µs (90.60–108.6 µs) | 0.551 | 0.550, 0.536, 0.551 | 0.515 |
| 1,000 `AccountProperties` | 881.4 µs (857.9–940.8 µs) | 201.0 µs (199.4–202.9 µs) | 0.228 | 0.230, 0.225, 0.227 | 0.243 |
| commit: tip block, p50 | 14.99 ms (14.38–15.11 ms) | 9.83 ms (9.12–10.03 ms) | 0.656 | 0.657, 0.654, 0.678 | 0.617 |
| commit: record one address, p50 | 10.72 ms (10.61–11.20 ms) | 5.69 ms (5.38–5.92 ms) | 0.531 | 0.508, 0.531, 0.526 | 0.506 |
| ingest: history sync, per block | 548.2 µs (545.7–551.6 µs) | 341.6 µs (339.1–345.6 µs) | 0.623 | 0.633, 0.615, 0.623 | 0.576 |
| selection: every output of account 0, minconf 1 | 208.4 ms (207.5–212.7 ms) | 72.13 ms (71.47–72.45 ms) | 0.346 | 0.342, 0.346, 0.347 | 0.379 |
| selection: one coin from account 0, minconf 1 | 116.6 µs (114.0–120.7 µs) | 8.26 µs (7.30–9.75 µs) | 0.0709 | 0.0729, 0.0729, 0.0637 | 0.0796 |
| selection: one coin from account 3, minconf 1 | 160.5 µs (153.8–180.6 µs) | 28.59 µs (22.17–30.58 µs) | 0.178 | 0.167, 0.187, 0.179 | 0.185 |
| selection: 50 coins from account 0, minconf 0 | 17.27 ms (16.73–17.55 ms) | 6.27 ms (6.20–6.34 ms) | 0.363 | 0.363, 0.361, 0.364 | 0.396 |
| 1,000 `RandomUTXO`, minconf 1 | 3.23 ms (3.09–3.35 ms) | 1.70 ms (1.69–1.81 ms) | 0.527 | 0.520, 0.524, 0.529 | 0.545 |
| commit: tip block holding a stake transaction, p50 | 15.71 ms (14.85–16.10 ms) | 10.54 ms (9.94–10.91 ms) | 0.671 | 0.689, 0.669, 0.686 | — |
| commit: reorganisation, p50 | 16.50 ms (15.93–17.21 ms) | 11.23 ms (10.82–11.55 ms) | 0.680 | 0.684, 0.686, 0.680 | — |
| commit: unmined insert, p50 | 11.20 ms (11.10–11.32 ms) | 6.29 ms (6.10–6.37 ms) | 0.561 | 0.561, 0.559, 0.561 | — |
| commit: abandon, p50 | 10.89 ms (10.79–11.02 ms) | 5.81 ms (5.69–5.97 ms) | 0.534 | 0.533, 0.540, 0.535 | — |
| `UnspentTickets` at the tip | 1.12 ms (1.09–1.13 ms) | 687.6 µs (680.6–698.0 µs) | 0.616 | 0.613, 0.628, 0.621 | — |
| `IterateTickets` over every ticket | 4.95 ms (4.86–5.10 ms) | 4.05 ms (4.04–4.20 ms) | 0.819 | 0.817, 0.826, 0.822 | — |

The selections are the entry above's. On every row the ranges do not
overlap, and in every session Rust was the faster on every row. The
closest is `IterateTickets`, Go's fastest round (4.86 ms) 1.16 times
Rust's slowest (4.20 ms); of the commits, the tip block holding a stake
transaction, 1.36 times (14.85 against 10.91 ms), then the
reorganisation, 1.38 times (15.93 against 11.55 ms), which is the
closest commit on the medians. The tip-block commit's p90 was 16.88 ms
(16.43–17.11 ms) on Go and 11.52 ms (11.03–11.87 ms) on Rust. File sizes
after the history sync, the same in all three sessions: bbolt
244,752,384 bytes, redb 274,677,760 bytes, so on this workload the redb
file is the larger (over the entry above's it was the smaller). The
history sync of 39,700 blocks took Go 21.66 to 21.90 s and Rust 13.46 to
13.72 s (Rust in 20 commits); Go's wrote 949,211,136 to 955,547,648
bytes (`io_write_bytes`); the Rust side's bytes were not counted.

**Against ADR-0014's row for Phases 2 and 3** (N = 1,000 for a balance
query, N = 1.5 for a range query, no slower than Go on ADR-0003's
workload: ADR-0014, addendum of 2026-11-21, item 1), as dcrwallet's time
over `TxStore`'s from the medians above:

- *A balance at least 1,000 times faster:* met. The lowest of the five
  balance figures is account 3 at minconf 6, 17,733 times faster; the
  five lie between 17,733x and 20,010x, and the lowest in any session is
  17,619x (account 0, minconf 6, the first session).
- *A range query at least 1.5 times faster:* met. The lowest of the four
  range figures is 1,000 blocks mid-chain forward, 1.58 times faster
  (1.5767); the four lie between 1.58x and 1.80x, and the lowest in any
  session is 1.56x (the same figure, the first session). Round by round
  the margin is narrower: Go's fastest round over Rust's slowest is 1.48x
  for 1,000 blocks mid-chain forward and 1.46x for the 100 most recent
  transactions, below 1.5, and 1.52x (the last 1,000 blocks, backward)
  and 1.74x (the whole history) for the other two. The verdict, as on
  2026-11-26, is read from the pooled medians.
- *No slower than Go:* met on all 27 figures. The worst ratio is
  `IterateTickets`, Rust's time 0.819 of Go's (1.22 times faster), and
  0.826 in its worst session (the second); of the commits, the
  reorganisation, 0.680 (1.47 times faster).

**Against the entry above** (the dedicated machine, the test's own
composition of the transaction-store rows, the earlier workload): for
the 21 figures both entries name, the comparison is not like for like.
The workload differs (107,559 transactions with stake, unmined and
reorganisation operations against 100,075 without), and so does the code
under the balance, range, history-sync and tip-block commit figures
(`TxStore`'s own functions against the test's composition). The table's
last column gives each ratio of the entry above. Go's balances were
99.72 to 107.3 ms here against 86.99 to 94.54 ms there, and Rust's 5.26
to 5.63 µs against 930 ns to 2.57 µs: the lowest balance figure went
from 33,966x to 17,733x. The lowest range figure went from 1.82x to
1.58x; the three bounded ranges' ratios are 0.612 to 0.634 here against
0.517 to 0.549 there, and the whole history's 0.555 against 0.489. The
tip-block commit's ratio is 0.656 against 0.617, and the history sync's
0.623 against 0.576. The four selections' ratios are 0.0709 to 0.363
against 0.0796 to 0.396, and `RandomUTXO`'s 0.527 against 0.545. Which
part of each difference is the workload and which the code was not
examined. No 15%-warn or 25%-fail gate (ADR-0014 §4, "Regressions") was
applied: this is the first dedicated-machine run over this workload and
this code, and no earlier one exists to compare with.

**What this entry does not show.** The share of each Rust range figure
that is the batch copy (above); selections whose random choices are the
same on both sides; coinbase transactions (the workload has none); the
sequences the generator avoids by construction, which the header of
`measure.rs` lists (among them a disapproved block spending an output of
its own block, a reorganisation meeting stake-invalidated rows, a
detached block connected again, multisig outputs and scripts over 65,535
bytes), and `PruneUnmined` removing anything; mainnet's rates of
disapprovals and reorganisations (the workload's are chosen, not
measured); cold reads (the page cache was not dropped); the spike's 1m
size; store open, backup and crash recovery; memory; the Rust side's
bytes written; more than 4 threads, other processors, other platforms and
file systems.

## purse-txrules and purse-txauthor

The crates' ignored `tests/bench.rs` time their main entry points against
dcrwallet's through the Go oracles' `bench` commands
(`tools/oracle/cmd/txrules`, `tools/oracle/cmd/txauthor`), with the same
inputs on both sides. Each side reports the best of the timed rounds that
fit its budget (Go: `testing.Benchmark`'s ns/op), so these figures do not
meet this file's rules (no alternation, one process per side, best rounds
rather than medians); they are indicative only, recorded so that the
numbers the crates' reports cite are on file.

### First entry: single unpinned runs (2026-11-19)

**Session.** Machine d1, shared and loaded (other jobs ran on it; load
averages not recorded), not pinned with `taskset`. dcr-purse `6ea843d`
plus the uncommitted change that adds both crates; dcroxide `5c6742f7`;
Go side at dcrwallet `54b85b33`, Go 1.27.4; Rust 1.100.0, the release
profile. One run of each command, about 11:23 UTC, with the default
budget of 300 ms per entry point and side:

```text
PURSE_REQUIRE_ORACLE=1 cargo test --release -p purse-txrules --test bench -- --ignored --nocapture
PURSE_REQUIRE_ORACLE=1 cargo test --release -p purse-txauthor --test bench -- --ignored --nocapture
```

| entry point | Go ns | Rust ns | Go/Rust |
|---|---:|---:|---:|
| EstimateSerializeSize (2 P2PKH in, 2 P2PKH out, change) | 4.43 | 3.83 | 1.15 |
| EstimateSerializeSizeFromScriptSizes (2 in, 2 out, change) | 4.43 | 3.63 | 1.22 |
| FeeForSerializeSize | 1.21 | 0.84 | 1.45 |
| IsDustOutput (P2PKH) | 21.13 | 7.87 | 2.69 |
| CheckOutput (P2PKH) | 22.89 | 9.64 | 2.37 |
| PaysHighFees (2 in, 2 out) | 6.58 | 5.40 | 1.22 |
| TxPaysHighFees (2 in, 2 out) | 7.88 | 6.72 | 1.17 |
| StakePoolTicketFee (mainnet, height 1,000,000), Rust with a kept `StakePoolFees` | 175.39 | 15.38 | 11.40 |
| NewUnsignedTransaction (2 P2PKH out, 5 UTXOs, change) | 489.76 | 248.90 | 1.97 |
| RandomizeOutputPosition (3 outputs) | 55.08 | 22.53 | 2.44 |
| AddAllInputScripts (2 P2PKH inputs) | 95,187.01 | 150,046.34 | 0.63 |

Go/Rust above 1 means the crate is faster (the inverse of the ratio the
Phase 1 table reports). The free function `stake_pool_ticket_fee`, which
builds a subsidy cache per call, took 492.59 ns, about 2.8 times Go's
175.39. Signing is the one entry point slower than Go: dcroxide's
`sign_tx_output` called directly took 150,030.73 ns for the two inputs,
of which 34,554.03 ns per input deriving the secp256k1 public key and
39,343.85 ns per ECDSA signature, so the cost is in dcroxide's signer, not
in `purse-txauthor`. `randomize_output_position_with` over an owned `Prng`
took 21.73 ns.

**What this entry does not show.** Medians and ranges over alternating
processes, a pinned or idle machine, other processors.

Raw: `bench-txrules.log`, `bench-txauthor.log`.

### Signing at dcroxide `2074168` (2026-11-20)

**Session.** Machine d1, shared (one-minute load average 8.9 at the start,
8.0 at the end). dcr-purse `acd4bae` plus the uncommitted changes that
move the dcroxide pin to `2074168` (which includes dcroxide `5ace7a2`:
ECDSA's nonce point and the public key are now multiplied through k256's
basepoint table) and add this entry; Go side at dcrwallet `54b85b33`, the
oracle `tools/oracle/cmd/txauthor` built with Go 1.27.4
(`go1.27.4-X:nodwarf5`) without tags; Rust 1.100.0, the release profile.
The first entry's purse-txauthor command, its test binary run three times
back to back under `taskset -c 12-15` (the Go oracle it starts inherits
the pinning), 09:46:33 to 09:46:51 UTC, default budget of 300 ms per entry
point and side. The section's caveat holds: each run reports each side's
best round, so the table gives the median and range of three best-round
figures, one process per side per run, not alternating; indicative only.

| entry point | Go ns, median (range) | Rust ns, median (range) | Go/Rust |
|---|---:|---:|---:|
| NewUnsignedTransaction (2 P2PKH out, 5 UTXOs, change) | 437.39 (418.78–478.07) | 234.02 (231.35–235.31) | 1.87 |
| RandomizeOutputPosition (3 outputs) | 56.97 (56.49–57.54) | 23.29 (23.26–23.46) | 2.45 |
| AddAllInputScripts (2 P2PKH inputs) | 100,027.58 (98,335.28–102,056.56) | 86,269.22 (86,215.78–86,790.31) | 1.16 |

Signing two inputs went from 0.63 (first entry, unpinned) to 1.16 by
Go/Rust, that is, Rust's time 0.86 of Go's. dcroxide's `sign_tx_output`
called directly took 86,263.98 ns (86,120.31–88,015.93) for the two
inputs, of which 18,637.25 ns per input deriving the public key and
23,639.68 ns per ECDSA signature (34,554.03 and 39,343.85 ns in the first
entry). `randomize_output_position_with` on an owned `Prng` (now
`dcroxide_crypto::rand::Prng`, the crate's own random source being gone)
took 21.58 ns (21.53–21.65). No Phase exit holds these figures yet
(ADR-0014's Phase 4 row bounds signing at 1.15 times Go's time, end to
end through `createtx`).

**What this entry does not show.** Medians over alternating processes, an
idle machine, other processors, signing end to end.

Raw: `txauthor-1.log` to `txauthor-3.log` (with start and end load
averages).

## Phase 4 — signing and `createtx`

### 2026-12-04 — signing and `createtx` end to end on the dedicated machine

Phase 4's run of record: ADR-0014 §4's Phase 4 row (`createtx` end to end,
no slower than Go; signing ≤ 1.15× Go, gated on `sign.tx_2` and `sign.tx_16`
with the other five `sign.*` workloads reported only, per the project
owner's decision of 2026-12-04). Recorded in ADR-0014's addendum
"Phase 4's run of record".

- **Machine:** d1 with no other job running on it, which counts as the
  dedicated machine (ADR-0014, addendum of 2026-11-21, item 2); the run
  was made on the project owner's word that the machine was quiet. A `top`
  snapshot before the session showed the processors 99.4% idle (desktop
  compositor and editor at 4.7% of one CPU each, and `top`); one after the
  session showed 99.7% idle (editor and a git process at 4.8% of one CPU
  each, and no other process above 0.0%). Frequency governor: `powersave`
  (read, not changed). One-minute load average 1.24 at start (five- and
  fifteen-minute 0.60 and 0.56) and 1.34 at end (0.94 and 0.70). Pinned
  with `taskset -c 12-15` (four cores of one die; their SMT siblings not
  reserved). 2026-12-05, 03:48:21 to 03:50:31 UTC (2026-12-04 local).
- **Commits:** dcr-purse `2d29a5b`, a clean checkout (0 uncommitted or
  untracked paths), containing P12a (`sign.*`) and P12b (`createtx.*`);
  dcroxide `1587ca1`; redb 5.0.0; Rust 1.100.0 (`rustc 1.100.0
  (0ef1bc386 2026-11-09)`), workspace release profile (thin LTO, single
  codegen unit, `purse-bench` built before the timed session). Go:
  dcrwallet `54b85b33` (`decred.org/dcrwallet/v5@v5.0.1-0.20261105142009-54b85b336077`)
  over bbolt (`bdb` driver), `dcrd/dcrec/secp256k1/v4@v4.4.1`,
  `dcrd/txscript/v4@v4.1.2`, `dcrd/hdkeychain/v3@v3.1.3`,
  `golang.org/x/crypto@v0.57.0`, built with Go 1.27.4
  (`go1.27.4-X:nodwarf5`), no build tags.
- **Workloads:** the twelve workloads of `sign.*` (7) and `createtx.*` (5)
  in `crates/purse-bench/src/workloads.rs` and `tools/oracle/cmd/bench`
  (`sign.go`, `createtx.go`): simnet wallets on disk under the temporary
  directory (redb on Rust, bbolt on Go); for `createtx.send_*`, each timed
  call runs the full wallet path (output checks, UTXO selection, change
  derivation, RFC 6979 signing, `txscript` input verification, durable
  database commit, `PublishTransactions` to an in-memory no-op backend)
  with an untimed `AbandonTransaction` teardown outside the timer so every
  call sees the exact same UTXO count and database size. All 18 `CHECK`
  outputs — fixture digests, signed-transaction SHA-256 digests (`sign.tx_1`,
  `sign.tx_2`, `sign.tx_16`), signatures, `VerifyMessage`, deterministic
  end-to-end `SendOutputs` (`createtx.send_exact_sha256`) and
  `SendOutputsToTreasury` (`createtx.send_treasury_exact_sha256`) serialized
  transaction SHA-256 digests, unsigned summaries, and published shapes —
  were equal in every run of both sides.
- **Command:**

  ```text
  cargo build --release -p purse-bench --locked
  target/release/purse-bench drive --runs 5 --reps 5 --ms 200 \
      --cpus 12-15 --only sign.,createtx. --out <session directory>
  ```

  Five alternating runs per side (10 processes total: Rust then Go in odd
  runs, Go then Rust in even runs), five calibrated repetitions of 200 ms
  each per workload per process. Medians, ranges, and unrounded ratios
  below were recomputed directly from the ten `run-*.txt` files.

| workload | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | Phase 4 criterion | verdict |
|---|---|---|---|---|---|
| `sign.tx_1` | 178.29 µs (177.31–178.63 µs) | 110.25 µs (109.78–110.56 µs) | 0.618 | reported only | — |
| `sign.tx_2` | 347.21 µs (345.86–348.51 µs) | 218.38 µs (218.19–219.03 µs) | 0.629 | signing ≤ 1.15 | **met** (1.59× faster) |
| `sign.tx_16` | 2.83 ms (2.80–2.83 ms) | 1.77 ms (1.76–1.78 ms) | 0.625 | signing ≤ 1.15 | **met** (1.60× faster) |
| `sign.create_signature` | 71.78 µs (71.47–72.01 µs) | 82.02 µs (81.80–82.24 µs) | 1.143 | reported only | — |
| `sign.hashes_4` | 142.54 µs (141.87–143.21 µs) | 151.21 µs (150.88–151.51 µs) | 1.061 | reported only | — |
| `sign.message` | 49.57 µs (49.09–49.62 µs) | 63.12 µs (63.00–63.24 µs) | 1.273 | reported only | — |
| `sign.verify_message` | 106.93 µs (106.69–107.48 µs) | 26.82 µs (26.73–26.88 µs) | 0.251 | reported only | — |
| `createtx.unsigned_1` | 38.89 µs (38.54–39.48 µs) | 28.69 µs (28.04–29.12 µs) | 0.738 | `createtx` ≤ 1.00 | **met** (1.36× faster) |
| `createtx.unsigned_all` | 18.90 µs (18.61–19.51 µs) | 5.90 µs (5.86–6.02 µs) | 0.312 | `createtx` ≤ 1.00 | **met** (3.20× faster) |
| `createtx.send_1` | 690.19 µs (687.02–694.01 µs) | 489.75 µs (488.86–495.47 µs) | 0.710 | `createtx` ≤ 1.00 | **met** (1.41× faster) |
| `createtx.send_16` | 3.34 ms (3.34–3.36 ms) | 2.16 ms (2.15–2.16 ms) | 0.645 | `createtx` ≤ 1.00 | **met** (1.55× faster) |
| `createtx.send_treasury` | 689.42 µs (688.77–690.39 µs) | 488.73 µs (486.87–492.41 µs) | 0.709 | `createtx` ≤ 1.00 | **met** (1.41× faster) |

**Phase 4's row: met on every gated clause.** On every workload the five-run
ranges are tight (under 1.5% spread on every `send_*` and `sign.tx_*`
workload) and never overlap between Go and Rust:

- *Signing (≤ 1.15× Go on `sign.tx_2` and `sign.tx_16`):* met with wide
  margin — `sign.tx_2` is 0.629× Go (1.59× faster) and `sign.tx_16` is
  0.625× Go (1.60× faster), because `SignTransaction` also validates every
  input script (where Rust's `dcroxide-txscript` and secp256k1 verification
  are ~4× faster than Go, as `sign.verify_message` at 0.251× reflects) and
  reads previous scripts from `redb`. Among the reported-only signing
  primitives, `sign.create_signature` (1.143×) and `sign.hashes_4` (1.061×)
  stay within 1.15×, while `sign.message` (1.273×) reflects constant-time
  compact ECDSA recovery-ID signing against Go's variable-time secret path.
- *`createtx` end to end (no slower than Go):* met on all five workloads,
  ranging from 0.738× (`createtx.unsigned_1`, 1.36× faster) and
  0.710×/0.709× (`createtx.send_1` and `createtx.send_treasury`, 1.41×
  faster) to 0.645× (`createtx.send_16`, 1.55× faster) and 0.312×
  (`createtx.unsigned_all`, 3.20× faster).

**What this entry does not show.** Multi-session pooling (one 5-run session
was taken rather than three pooled 5-run sessions); wallets larger than 200
UTXOs (ADR-0003 M3 covers 61,073 UTXOs for selection and commits separately);
`Consolidate`, `CreateMultisigTx`, and `individualSplit`; memory use; other
machines, processors, architectures (ARM), operating systems (macOS,
Windows), and file systems. No 15%-warn or 25%-fail regression gate was
applied because this is the first dedicated-machine run for `sign.*` and
`createtx.*`.

Raw: `s1/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`, `purse-bench-go`),
`state.txt` (before/after load averages, `top` snapshots, CPU governor, and
Rust binary SHA-256).

---

### 2026-12-05 — Phase 5 restore (`discovery`, `rescan`, `discovery + rescan`, peak memory) on the dedicated machine

Run of record for ADR-0014 §4's Phase 5 row (no slower than Go on
`discovery`, `rescan`, and peak memory; ≥ 3× faster than Go on
`discovery + rescan` from genesis, local work only), made on the project
owner's go-ahead while the desktop was quiet.

- **Machine:** `machine d1` — AMD Ryzen 9 7950X3D (16 cores, 32 threads),
  96 GB RAM, Linux 7.3.7-2-cachyos x86-64. Quiet on the owner's word: a `top`
  snapshot before the session showed the processors 99.1% idle (desktop
  compositor, browser, editor, a kernel worker, and `top` at 4.8% of one CPU
  each, and no other process above 0.0%); one after the session showed 99.1%
  idle (browser, editor, and `top` at 4.8% of one CPU each, and no other
  process above 0.0%). Frequency governor: `powersave` (read, not changed).
  One-minute load average 0.76 at start (five- and fifteen-minute 1.65 and
  1.55) and 2.65 at end (2.19 and 1.78, reflecting the four-thread benchmark
  run). Pinned with `taskset -c 12-15` (four cores of one die; their SMT
  siblings not reserved). 2026-12-06, 03:53:25 to 03:55:54 UTC (2026-12-05
  local).
- **Commits:** dcr-purse `f29f3f6`, a clean checkout (0 uncommitted or
  untracked paths), containing slice P9a (`restore.*` workloads, ADR-0014 R1
  cfilter/commitment cache reuse, R2 batched not-found bisection, and
  `PreparedFilterScripts` / `match_cfilters_v2_into` fast GCS v2 matcher);
  dcroxide `1587ca1`; redb 5.0.0; Rust 1.100.0 (`rustc 1.100.0
  (0ef1bc386 2026-11-09)`), workspace release profile (thin LTO, single
  codegen unit, `purse-bench` built before the timed session, binary SHA-256
  `81069746e31ce0cabe5e440c5960afaa5f8c751a7246a2692b144b8c4b618711`). Go:
  dcrwallet `54b85b33`
  (`decred.org/dcrwallet/v5@v5.0.1-0.20261105142009-54b85b336077`) over bbolt
  (`bdb` driver), built with Go 1.27.4 (`go1.27.4-X:nodwarf5`), no build tags.
- **Workloads:** the three workloads of `restore.*` in
  `crates/purse-bench/src/restore.rs` and `tools/oracle/cmd/bench/restore.go`:
  a seeded 50,000-block simnet chain with 200 wallet transactions spread
  across 3 SLIP0044 accounts (8 synthetic P2PKH scripts per block filter,
  non-wallet false-positive blocks synthesized lazily from headers) served
  from memory. A base wallet database holding all 50,000 headers and v2
  committed filters is built once outside the timed region and copied into a
  fresh directory per repetition (also outside the timer) so each measured
  call starts from an identical un-discovered wallet on disk (`redb` on Rust,
  `bbolt` on Go). `restore.discovery` runs `DiscoverActiveAddresses` from
  genesis (including legacy-to-SLIP0044 auto-upgrade and cfilter discovery);
  `restore.rescan` runs SPV-style cfilter `Rescan` from genesis on an
  already-discovered copy; `restore.discovery_rescan` runs both back to back
  from genesis. On Linux, `/proc/self/status` `RssAnon` is sampled every 2 ms
  across the `restore.*` workloads (`restore_peak_rss_anon_kib`) alongside
  `VmHWM` (`restore_vm_hwm_kib`). All 3 `CHECK` outputs
  (`restore.fixture_sha256`, `restore.discovery_state`, and
  `restore.rescan_state`) were equal in every run of both sides.
- **Command:**

  ```text
  cargo build --release -p purse-bench --locked
  target/release/purse-bench drive --runs 5 --reps 1 \
      --cpus 12-15 --only restore. --out <session directory>
  ```

  Five alternating runs per side (10 processes total: Rust then Go in odd
  runs, Go then Rust in even runs), one warm-up plus one measured repetition
  per workload per process (setup and database copy outside the timer).
  Medians, ranges, and unrounded ratios below were recomputed directly from
  the ten `run-*.txt` files.

| workload / metric | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | Phase 5 criterion | verdict |
|---|---|---|---|---|---|
| `restore.discovery` | 4.100 s (4.095–4.107 s) | 945.30 ms (939.94–971.62 ms) | 0.231 | discovery ≤ 1.00 | **met** (4.34× faster) |
| `restore.rescan` | 617.36 ms (607.06–621.81 ms) | 100.19 ms (98.61–106.17 ms) | 0.162 | rescan ≤ 1.00 | **met** (6.16× faster) |
| `restore.discovery_rescan` | 4.715 s (4.704–4.747 s) | 1.051 s (1.044–1.067 s) | 0.223 | ≥ 3× faster (≤ 0.333) | **met** (4.49× faster) |
| `restore_peak_rss_anon_kib` | 56,128 KiB (55,612–57,908 KiB) | 53,956 KiB (53,952–53,984 KiB) | 0.961 | peak memory ≤ 1.00 | **met** (3.9% lower) |
| `restore_vm_hwm_kib` *(reported)* | 135,708 KiB (132,536–136,552 KiB) | 60,324 KiB (60,280–60,356 KiB) | 0.445 | reported only | — |

**Phase 5's row: met on every clause.** Ranges across all five processes are
tight (under 3.5% on timing, under 0.1% on Rust anonymous RSS) and never
overlap between Go and Rust:

- *Discovery (no slower than Go):* 0.231× Go (**4.34× faster**), combining
  ADR-0014 R1 (single main-chain cfilter load and shared block-commitment
  cache across account discovery, address discovery, and legacy-to-SLIP0044
  upgrade), R2 (batched not-found bisection replay), R3 (parallel matching
  across the four pinned cores), and `PreparedFilterScripts` (4-way unrolled
  SipHash-2-4 with stack-decoded Golomb-Rice pre-filters eliminating the
  per-block `Vec<u64>` allocation and `O(Q log Q)` sort).
- *Rescan (no slower than Go):* 0.162× Go (**6.16× faster**), combining
  ADR-0014 R4 (single read transaction per batch via
  `load_main_chain_cfilters`), R3 parallel matching, and
  `PreparedFilterScripts`.
- *Discovery + rescan from genesis, local work only (≥ 3× faster than Go):*
  0.223× Go (**4.49× faster**), clearing the 3.00× (≤ 0.333×) exit threshold
  by 49%.
- *Peak memory (anonymous RSS, no higher than Go):* 53,956 KiB vs Go's
  56,128 KiB (**0.961× Go**), with `VmHWM` at 60,324 KiB vs Go's 135,708 KiB
  (0.445× Go).

**What this entry does not show.** Live P2P wire latency, multi-peer block
fetching, and real mainnet block/filter distributions (>128 filter entries
per block fall back to `FilterV2::matches_any`; Phase 10 gates full SPV sync
over 20–150 ms links and public testnet3/mainnet); chains of 1M+ blocks
(50,000 blocks is scaled to keep 10-process sessions practical while still
exercising full cfilter scans and R2 batching); exists-address-index
discovery (RPC-backed, gated in Phase 6/8); multi-session pooling; other
machines, processors, architectures (ARM), operating systems (macOS,
Windows), and file systems. No 15%-warn or 25%-fail regression gate was
applied because this is the first dedicated-machine run for `restore.*`.

Raw: `s1/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`, `purse-bench-go`),
`state.txt` (before/after load averages, `top` snapshots, CPU governor, and
Rust binary SHA-256).

---

### 2026-12-06 — Phase 6 RPC-mode sync and rescan (`rpcsync.sync`, `rpcsync.rescan`) on the dedicated machine

Run of record for ADR-0014 §4's Phase 6 row (`RPC-mode sync and rescan` no
slower than Go; `open to RPC ready` belongs to Phase 8's daemon assembly),
made on the project owner's go-ahead while the desktop was quiet, together
with a live 2.06M-block testnet3 session against a synced `dcroxide` node.

- **Machine:** `machine d1` — AMD Ryzen 9 7950X3D (16 cores, 32 threads),
  96 GB RAM, Linux 7.3.7-2-cachyos x86-64. Quiet on the owner's word.
  Frequency governor: `powersave` (read, not changed). Pinned with
  `taskset -c 12-15` (four cores of one die; their SMT siblings not
  reserved).
  - *Session 1 (10,000-block from-genesis run of record):* `top` before
    showed 98.5% idle (one-minute load average 1.70; five- and
    fifteen-minute 1.86 and 2.71); `top` after showed 99.1% idle (load
    average 1.83, 1.88, 2.71). 2026-12-06, 10:57:52 to 10:58:02 UTC.
  - *Session 2 (live testnet3 against synced `dcroxide` pinned to
    `taskset -c 0-7`):* `top` before showed 99.2% idle (load average 1.25,
    1.63, 2.54); load average stayed between 1.14 and 1.79 across all six
    processes (1.60, 1.50, 1.90 at end). 2026-12-06, 10:59:33 to 11:15:16
    UTC.
- **Commits:** dcr-purse `7342c97` (plus one uncommitted test-only edit to
  `crates/purse-rpcsync/tests/m2_testnet3.rs`, not compiled into
  `purse-bench`), containing Phase 6 slices P1–P6a (`purse-wsrpc`,
  `purse-dcrd-client`, `purse-rpcsync`, parallel derivation and ADR-0014 R2
  batched not-found bisection in exists-address discovery, batched
  `blocks_in_main_chain`, buffered `purse-wsrpc` frame I/O and coalesced
  pipelined writes, and `rpcsync.*` workloads); dcroxide `1587ca1`; redb
  5.0.0; Rust 1.100.0 (`rustc 1.100.0 (0ef1bc386 2026-11-09)`), workspace
  release profile (`purse-bench` built before both timed sessions, binary
  SHA-256 `0bbe1ff76493b3c68621998167eb6ea9ca55e75f7568824a53bb1b8e4bfd4591`).
  Go: dcrwallet `54b85b33`
  (`decred.org/dcrwallet/v5@v5.0.1-0.20261105142009-54b85b336077`) over bbolt
  (`bdb` driver), built with Go 1.27.4 (`go1.27.4-X:nodwarf5`), no build tags.
- **Workloads:** `rpcsync.sync` and `rpcsync.rescan` in
  `crates/purse-bench/src/rpcsync.rs` and `tools/oracle/cmd/bench/rpcsync.go`,
  both sampling Linux `/proc/self/status` `RssAnon` and `VmHWM` every 2 ms:
  - *Session 1 (apples-to-apples from-genesis run of record):* shared
    loopback RFC 6455 mock `dcrd` serving a deterministic 10,000-block simnet
    chain with 100 wallet transactions spread across 3 SLIP0044 accounts from
    genesis (`birth_height = 0`, `rescan_from = 0`), so neither side skips
    any committed filter. Five alternating runs per side (10 processes), one
    untimed warm-up plus one measured repetition per workload per process
    (wallet creation, database copy, and rescan pre-connect outside the
    timer). Both `CHECK` outputs (`rpcsync.sync_state` and
    `rpcsync.rescan_state`) were equal in every run of both sides.
  - *Session 2 (live 2.06M-block testnet3 against real `dcroxide 1587ca1` over
    P-521 TLS `wss://`):* synced testnet3 `dcroxide` node pinned to cores
    `0-7`, `birth_height = 2,036,844`, `rescan_from = 2,036,844`, funded seed
    holding one mature mined coinbase transaction (`1,123` atoms spendable),
    three alternating runs per side (6 processes, one untimed warm-up plus
    one measured repetition each). Note: because the node retained cached
    peers, live testnet3 advanced from height `2,061,845` to `2,061,855`
    across the 15-minute session, causing `purse-bench drive`'s exact
    tip-hash cross-check to report the tip drift after all six processes
    exited 0; every process on both sides produced the identical wallet
    balance and transaction count digest (`1123:1123:1`), and medians and
    ranges below were computed directly from the six `run-*.txt` files.
- **Commands:**

  ```text
  cargo build --release -p purse-bench --locked
  target/release/purse-bench drive --runs 5 --reps 1 \
      --cpus 12-15 --only rpcsync. --out <session1 directory>
  PURSE_BENCH_RPC_ADDR=127.0.0.1:19109 PURSE_BENCH_RPC_NETWORK=testnet3 \
      PURSE_BENCH_RPC_BIRTH_HEIGHT=2036844 PURSE_BENCH_RPC_RESCAN_FROM=2036844 \
      PURSE_BENCH_RPC_CA=<rpc.cert> PURSE_BENCH_RPC_SEED_HEX=<funded seed> \
      target/release/purse-bench drive --runs 3 --reps 1 \
      --cpus 12-15 --only rpcsync. --out <session2 directory>
  ```

#### Session 1 — 10,000-block from-genesis run of record (5 runs per side, `birth_height = 0`)

| workload / metric | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | Phase 6 criterion | verdict |
|---|---|---|---|---|---|
| `rpcsync.sync` | 525.31 ms (521.50–528.38 ms) | 347.91 ms (344.19–357.40 ms) | **0.662** | ≤ 1.00 | **met** (1.51× faster) |
| `rpcsync.rescan` | 21.46 ms (20.90–21.80 ms) | 16.28 ms (15.90–17.47 ms) | **0.759** | ≤ 1.00 | **met** (1.32× faster) |
| `rpcsync_peak_rss_anon_kib` *(reported)* | 31,096 KiB (29,852–35,452 KiB) | 13,928 KiB (13,280–14,784 KiB) | 0.448 | reported only | — |
| `rpcsync_vm_hwm_kib` *(reported)* | 49,920 KiB (46,448–54,460 KiB) | 22,100 KiB (21,432–22,880 KiB) | 0.443 | reported only | — |

#### Session 2 — Live testnet3 against synced `dcroxide` (3 runs per side, ~2.06M blocks, `birth_height = rescan_from = 2,036,844`)

| workload / metric | Go median (range), 3 processes | Rust median (range), 3 processes | Rust/Go | notes |
|---|---|---|---|---|
| `rpcsync.sync` | 104.40 s (101.61–104.88 s) | 36.03 s (35.95–37.47 s) | **0.345** | 2.90× faster (Rust skips below-birthday cfilters per ADR-0019 FB1/FB6; Go fetches all 2.06M) |
| `rpcsync.rescan` | 425.14 ms (424.20–429.18 ms) | 431.13 ms (430.70–441.49 ms) | 1.014 | ~98% server-side `dcroxide` `rescan` RPC across ~25,005 blocks (6 ms spread) |
| `rpcsync_peak_rss_anon_kib` *(reported)* | 2,511,136 KiB (2,506,560–2,523,864 KiB) | 940,752 KiB (706,232–944,056 KiB) | 0.375 | 62.5% lower peak anonymous RSS |
| `rpcsync_vm_hwm_kib` *(reported)* | 2,524,460 KiB (2,520,264–2,537,324 KiB) | 949,784 KiB (715,248–953,044 KiB) | 0.376 | — |

**Phase 6's row: met on every Phase 6 clause.** On the apples-to-apples
from-genesis run of record (Session 1), ranges across all five processes are
tight (under 4% on Rust, under 2% on Go) and never overlap: `rpcsync.sync`
is **0.662× Go (1.51× faster)** and `rpcsync.rescan` is **0.759× Go (1.32×
faster)**, while using less than half of Go's peak anonymous RSS (0.448×).
On live 2.06M-block testnet3 over P-521 TLS `wss://` (Session 2), Rust's
full RPC-mode sync completes in **36.03 s vs Go's 104.40 s (0.345× / 2.90×
faster)** at **0.375× Go's peak anonymous RSS** (941 MiB vs 2.51 GiB), while
the 25,000-block live `rescan` RPC is server-bound at ~425–431 ms on both
clients.

**What this entry does not show.** `open to RPC ready` (belongs to Phase 8
once the daemon binary exists); mainnet RPC-mode sync; live testnet3 with
`birth_height = 0` (where neither side skips cfilters across 2M blocks);
multi-session pooling; other machines, processors, architectures (ARM),
operating systems (macOS, Windows), and file systems. No 15%-warn or
25%-fail regression gate was applied because this is the first
dedicated-machine run for `rpcsync.*`.

Raw: `s1/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`, `purse-bench-go`),
`state-s1.txt`, `testnet3/` (`run-1-rust.txt` to `run-3-go.txt`), and
`state-testnet3.txt`.

---

### 2026-12-07 — Phase 7 JSON-RPC server (`jsonrpc.*`, 1 and 8 concurrent clients) on the dedicated machine

Run of record for ADR-0014 §4's Phase 7 clause (`p50/p99 per method, 1 and 8
clients`; non-secret paths ≤ 1.00× Go, secret paths ≤ 1.15× Go, peak anonymous
RSS reported; gRPC stays for Phase 12), made on the project owner's go-ahead
while the desktop was quiet.

- **Machine:** `machine d1` — AMD Ryzen 9 7950X3D (16 cores, 32 threads),
  96 GB RAM, Linux 7.3.8-1-cachyos x86-64. Quiet on the owner's word.
  Frequency governor: `powersave` (read, not changed). Pinned with
  `taskset -c 8-15` (eight cores of one die; their SMT siblings not
  reserved), so GOMAXPROCS was 8 and Rust saw 8 cores for client + server
  concurrency.
  - `top` before showed 92.7% idle (one-minute load average 1.98; five- and
    fifteen-minute 0.97 and 0.78; two desktop/IDE processes at 9.5% and
    4.8% of one CPU, desktop compositor at 4.8%, four kernel workers at
    4.8% each, and `top`); `top` after showed 90.6% idle (load average
    3.26, 1.44, 0.95 — elevated from the 8-client load just finished).
    2026-12-07, 02:46:41 to 02:47:22 UTC.
- **Commits:** dcr-purse `daa7634` plus the two uncommitted edits in
  `crates/purse-jsonrpc/src/server.rs` and `crates/purse-jsonrpc/src/transport.rs`
  that add `TransportReader::has_buffered_bytes` and inline non-pipelined pure
  local WebSocket RPCs (`is_fast_local_ws_method`, shipped in the commit
  adding this entry); `dcroxide 1587ca1`; `redb 5.0.0`; Rust 1.100.0
  (`rustc 1.100.0 (0ef1bc386 2026-11-09)`), workspace release profile
  (`purse-bench` built before the timed session, binary SHA-256
  `55c37b85cc5640946a3babe58cf3dc1b6e18be6b71513bf8c37c5a1daa525fac`).
  Go: verbatim pinned `dcrwallet 54b85b33` JSON-RPC server
  (`tools/oracle/internal/jsonrpc`, verified by `TestCopiesAreVerbatim`) over
  bbolt (`bdb` driver), built with Go 1.27.4 (`go1.27.4-X:nodwarf5`), no build
  tags.
- **Workloads:** `jsonrpc.*` in `crates/purse-bench/src/jsonrpc.rs` and
  `tools/oracle/cmd/bench/jsonrpc.go`, running an in-process loopback server
  against a deterministic unlocked 50-transaction / 5-account simnet wallet
  over HTTP Basic auth (plain TCP loopback, no TLS). Covers 16
  `(transport, concurrency, method)` scenarios: 1 and 8 concurrent clients
  over WebSocket (`getbalance`, `walletinfo`, `validateaddress`,
  `listtransactions`, `signmessage`, `getnewaddress`) and HTTP POST
  (`getbalance`, `validateaddress`), each emitting per-request `p50`, `p99`,
  and wall-time `per_req` (48 timed metrics total), plus Linux
  `/proc/self/status` `RssAnon` and `VmHWM` sampled every 2 ms. Five
  alternating runs per side (10 processes), 5 measured repetitions per run
  (800 requests/rep for `getbalance`/`walletinfo`/`validateaddress`, 400 for
  `listtransactions`/`signmessage`/HTTP POST, 160 for `getnewaddress`). All 5
  cross-checked `CHECK` outputs (`jsonrpc.getbalance_sha256`,
  `jsonrpc.walletinfo_sha256`, `jsonrpc.validateaddress_sha256`,
  `jsonrpc.signmessage_sha256`, `jsonrpc.listtransactions_count`) were equal
  in every run of both sides.
- **Command:**

  ```text
  cargo build --release -p purse-bench --locked
  target/release/purse-bench drive --runs 5 --reps 5 \
      --cpus 8-15 --only jsonrpc. --out <session directory>
  ```

Medians, ranges, and unrounded 3-decimal ratios below were recomputed directly
from the ten `run-*.txt` files.

| workload | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | Phase 7 criterion | verdict |
|---|---|---|---|---|---|
| `jsonrpc.ws1.getbalance.p50` | 450.52 µs (444.44–454.10 µs) | 16.42 µs (16.37–17.84 µs) | **0.036** | ≤ 1.00 | **met** (27.4× faster) |
| `jsonrpc.ws1.getbalance.p99` | 798.07 µs (771.64–820.88 µs) | 25.06 µs (21.44–26.44 µs) | **0.031** | ≤ 1.00 | **met** (31.8× faster) |
| `jsonrpc.ws1.getbalance.per_req` | 498.82 µs (496.33–501.29 µs) | 17.09 µs (16.84–18.39 µs) | **0.034** | ≤ 1.00 | **met** (29.2× faster) |
| `jsonrpc.ws8.getbalance.p50` | 1.72 ms (1.71–1.72 ms) | 19.39 µs (19.25–19.53 µs) | **0.011** | ≤ 1.00 | **met** (88.5× faster) |
| `jsonrpc.ws8.getbalance.p99` | 2.38 ms (2.22–2.44 ms) | 32.91 µs (30.75–33.98 µs) | **0.014** | ≤ 1.00 | **met** (72.2× faster) |
| `jsonrpc.ws8.getbalance.per_req` | 218.14 µs (217.17–219.98 µs) | 2.75 µs (2.70–2.89 µs) | **0.013** | ≤ 1.00 | **met** (79.4× faster) |
| `jsonrpc.ws1.walletinfo.p50` | 19.77 µs (19.56–20.26 µs) | 12.70 µs (12.65–12.80 µs) | **0.642** | ≤ 1.00 | **met** (1.56× faster) |
| `jsonrpc.ws1.walletinfo.p99` | 54.47 µs (47.64–60.91 µs) | 17.95 µs (17.14–20.90 µs) | **0.330** | ≤ 1.00 | **met** (3.03× faster) |
| `jsonrpc.ws1.walletinfo.per_req` | 21.19 µs (20.99–22.62 µs) | 13.22 µs (13.08–13.47 µs) | **0.624** | ≤ 1.00 | **met** (1.60× faster) |
| `jsonrpc.ws8.walletinfo.p50` | 22.07 µs (21.77–22.57 µs) | 14.32 µs (14.20–14.47 µs) | **0.649** | ≤ 1.00 | **met** (1.54× faster) |
| `jsonrpc.ws8.walletinfo.p99` | 142.47 µs (120.30–153.93 µs) | 22.55 µs (21.36–27.43 µs) | **0.158** | ≤ 1.00 | **met** (6.32× faster) |
| `jsonrpc.ws8.walletinfo.per_req` | 3.59 µs (3.33–3.92 µs) | 1.98 µs (1.97–2.29 µs) | **0.553** | ≤ 1.00 | **met** (1.81× faster) |
| `jsonrpc.ws1.validateaddress.p50` | 81.81 µs (81.42–82.16 µs) | 56.70 µs (56.43–56.79 µs) | **0.693** | ≤ 1.00 | **met** (1.44× faster) |
| `jsonrpc.ws1.validateaddress.p99` | 157.16 µs (153.72–161.46 µs) | 86.19 µs (74.06–91.39 µs) | **0.548** | ≤ 1.00 | **met** (1.82× faster) |
| `jsonrpc.ws1.validateaddress.per_req` | 88.87 µs (87.98–89.24 µs) | 58.11 µs (57.63–58.88 µs) | **0.654** | ≤ 1.00 | **met** (1.53× faster) |
| `jsonrpc.ws8.validateaddress.p50` | 516.14 µs (514.22–517.13 µs) | 338.62 µs (336.36–339.30 µs) | **0.656** | ≤ 1.00 | **met** (1.52× faster) |
| `jsonrpc.ws8.validateaddress.p99` | 883.38 µs (867.87–896.23 µs) | 394.20 µs (378.53–403.05 µs) | **0.446** | ≤ 1.00 | **met** (2.24× faster) |
| `jsonrpc.ws8.validateaddress.per_req` | 67.48 µs (67.17–67.69 µs) | 42.91 µs (42.51–43.25 µs) | **0.636** | ≤ 1.00 | **met** (1.57× faster) |
| `jsonrpc.ws1.listtransactions.p50` | 440.31 µs (431.65–458.17 µs) | 236.69 µs (234.83–238.23 µs) | **0.538** | ≤ 1.00 | **met** (1.86× faster) |
| `jsonrpc.ws1.listtransactions.p99` | 718.08 µs (708.45–762.03 µs) | 363.82 µs (329.51–380.15 µs) | **0.507** | ≤ 1.00 | **met** (1.97× faster) |
| `jsonrpc.ws1.listtransactions.per_req` | 484.01 µs (480.33–493.72 µs) | 242.13 µs (239.37–245.98 µs) | **0.500** | ≤ 1.00 | **met** (2.00× faster) |
| `jsonrpc.ws8.listtransactions.p50` | 1.16 ms (1.16–1.17 ms) | 317.21 µs (311.50–326.33 µs) | **0.274** | ≤ 1.00 | **met** (3.65× faster) |
| `jsonrpc.ws8.listtransactions.p99` | 1.88 ms (1.83–1.99 ms) | 421.01 µs (418.36–478.12 µs) | **0.223** | ≤ 1.00 | **met** (4.48× faster) |
| `jsonrpc.ws8.listtransactions.per_req` | 152.21 µs (150.93–153.17 µs) | 42.59 µs (41.60–42.68 µs) | **0.280** | ≤ 1.00 | **met** (3.57× faster) |
| `jsonrpc.ws1.signmessage.p50` | 73.10 µs (72.95–74.12 µs) | 74.67 µs (74.64–74.75 µs) | **1.021** | secret path ≤ 1.15 | **met** |
| `jsonrpc.ws1.signmessage.p99` | 146.86 µs (139.60–152.95 µs) | 104.52 µs (88.51–114.24 µs) | **0.712** | secret path ≤ 1.15 | **met** (1.41× faster) |
| `jsonrpc.ws1.signmessage.per_req` | 79.46 µs (79.05–80.30 µs) | 76.79 µs (76.19–77.03 µs) | **0.966** | secret path ≤ 1.15 | **met** (1.03× faster) |
| `jsonrpc.ws8.signmessage.p50` | 440.79 µs (406.52–459.61 µs) | 334.62 µs (334.02–336.51 µs) | **0.759** | secret path ≤ 1.15 | **met** (1.32× faster) |
| `jsonrpc.ws8.signmessage.p99` | 1.18 ms (1.12–1.26 ms) | 584.24 µs (466.64–604.34 µs) | **0.497** | secret path ≤ 1.15 | **met** (2.01× faster) |
| `jsonrpc.ws8.signmessage.per_req` | 53.12 µs (51.32–58.90 µs) | 43.31 µs (42.95–43.74 µs) | **0.815** | secret path ≤ 1.15 | **met** (1.23× faster) |
| `jsonrpc.http1.getbalance.p50` | 522.05 µs (517.61–526.13 µs) | 44.88 µs (44.84–45.32 µs) | **0.086** | ≤ 1.00 | **met** (11.6× faster) |
| `jsonrpc.http1.getbalance.p99` | 890.95 µs (872.66–913.81 µs) | 74.54 µs (70.56–81.79 µs) | **0.084** | ≤ 1.00 | **met** (12.0× faster) |
| `jsonrpc.http1.getbalance.per_req` | 574.93 µs (573.28–577.57 µs) | 47.14 µs (46.63–48.62 µs) | **0.082** | ≤ 1.00 | **met** (12.2× faster) |
| `jsonrpc.http8.getbalance.p50` | 1.80 ms (1.77–1.80 ms) | 76.21 µs (75.76–81.56 µs) | **0.042** | ≤ 1.00 | **met** (23.6× faster) |
| `jsonrpc.http8.getbalance.p99` | 2.70 ms (2.40–2.83 ms) | 155.07 µs (148.47–203.43 µs) | **0.057** | ≤ 1.00 | **met** (17.4× faster) |
| `jsonrpc.http8.getbalance.per_req` | 229.75 µs (228.33–230.63 µs) | 10.73 µs (10.49–11.63 µs) | **0.047** | ≤ 1.00 | **met** (21.4× faster) |
| `jsonrpc.http1.validateaddress.p50` | 151.90 µs (151.15–152.23 µs) | 85.94 µs (85.45–86.22 µs) | **0.566** | ≤ 1.00 | **met** (1.77× faster) |
| `jsonrpc.http1.validateaddress.p99` | 272.39 µs (257.41–283.11 µs) | 133.13 µs (122.71–147.80 µs) | **0.489** | ≤ 1.00 | **met** (2.05× faster) |
| `jsonrpc.http1.validateaddress.per_req` | 156.36 µs (156.18–156.56 µs) | 89.65 µs (88.32–91.38 µs) | **0.573** | ≤ 1.00 | **met** (1.74× faster) |
| `jsonrpc.http8.validateaddress.p50` | 578.07 µs (296.68–637.16 µs) | 339.86 µs (339.44–340.98 µs) | **0.588** | ≤ 1.00 | **met** (1.70× faster) |
| `jsonrpc.http8.validateaddress.p99` | 1.31 ms (1.28–1.36 ms) | 600.26 µs (594.61–604.22 µs) | **0.459** | ≤ 1.00 | **met** (2.18× faster) |
| `jsonrpc.http8.validateaddress.per_req` | 74.09 µs (72.98–75.55 µs) | 43.49 µs (43.48–43.72 µs) | **0.587** | ≤ 1.00 | **met** (1.70× faster) |
| `jsonrpc.ws1.getnewaddress.p50` | 211.26 µs (209.80–212.88 µs) | 123.25 µs (122.94–124.70 µs) | **0.583** | ≤ 1.00 | **met** (1.71× faster) |
| `jsonrpc.ws1.getnewaddress.p99` | 406.84 µs (400.76–424.83 µs) | 183.96 µs (156.13–201.46 µs) | **0.452** | ≤ 1.00 | **met** (2.21× faster) |
| `jsonrpc.ws1.getnewaddress.per_req` | 230.03 µs (225.65–232.04 µs) | 126.80 µs (125.21–129.10 µs) | **0.551** | ≤ 1.00 | **met** (1.81× faster) |
| `jsonrpc.ws8.getnewaddress.p50` | 1.57 ms (1.52–1.61 ms) | 950.06 µs (945.52–954.36 µs) | **0.604** | ≤ 1.00 | **met** (1.66× faster) |
| `jsonrpc.ws8.getnewaddress.p99` | 2.11 ms (2.00–2.33 ms) | 1.10 ms (1.05–1.13 ms) | **0.523** | ≤ 1.00 | **met** (1.91× faster) |
| `jsonrpc.ws8.getnewaddress.per_req` | 200.95 µs (198.01–207.43 µs) | 121.28 µs (119.93–122.13 µs) | **0.604** | ≤ 1.00 | **met** (1.66× faster) |
| `jsonrpc_peak_rss_anon_kib` *(reported)* | 18,956 KiB (17,516–20,640 KiB) | 4,600 KiB (4,528–4,652 KiB) | **0.243** | reported only | — |
| `jsonrpc_vm_hwm_kib` *(reported)* | 32,860 KiB (32,260–34,324 KiB) | 13,504 KiB (13,432–13,652 KiB) | **0.411** | reported only | — |

**Phase 7's row: met on every clause.** All 48 timed metrics clear ADR-0014 §4's
Phase 7 criteria with tight, non-overlapping process ranges (47 of 48 metrics
are strictly faster than Go at `0.011×–0.966×`, and the single secret-path p50
above `1.00×` is `ws1.signmessage.p50` at `1.021×` against `≤ 1.15×`, while its
`p99` is `0.712×` and `per_req` throughput is `0.966×`). Highlights:

- *Maintained-balance read RPCs:* `ws8.getbalance` is **88.5× faster at p50**
  (`0.011×`), **72.2× faster at p99** (`0.014×`), and **79.4× higher
  throughput** (`0.013×`), while `http8.getbalance` is **23.6× faster at p50**
  (`0.042×`), combining `purse-store`'s O(1) maintained balances with
  zero-serde JSON wire encoding.
- *Lightweight state & concurrent dispatch (`walletinfo`, `validateaddress`,
  `listtransactions`):* `ws8.walletinfo` is `0.649×` p50 and `0.158×` p99
  (`14.32 µs` vs `22.07 µs` p50; `22.55 µs` vs `142.47 µs` p99), after
  replacing per-request thread spawns with a lazy rendezvous `WorkerPool`,
  eliminating redundant WS reader/sender channels, and executing non-pipelined
  pure local WS methods inline on the connection thread to avoid 24-thread
  scheduler contention on 8 cores; `ws8.listtransactions` is `0.274×` p50 and
  `0.223×` p99.
- *Secret-path signing (`signmessage`):* despite constant-time compact ECDSA
  signing measuring `1.273×` Go in isolation (Phase 4 ledger), end-to-end over
  JSON-RPC WebSockets `ws1.signmessage` is `1.021×` p50 / `0.712×` p99 /
  `0.966×` per-req, and under 8 concurrent clients `ws8.signmessage` is
  `0.759×` p50 / `0.497×` p99 / `0.815×` per-req.
- *Write RPCs (`getnewaddress`, serialized store write transaction):* `0.583×`
  p50 / `0.452×` p99 at 1 client and `0.604×` p50 / `0.523×` p99 at 8 clients.
- *Peak memory:* `4,600 KiB` anonymous RSS vs Go's `18,956 KiB` (**0.243×**,
  75.7% lower) and `13,504 KiB` `VmHWM` vs Go's `32,860 KiB` (**0.411×**).

**What this entry does not show.** TLS handshake and P-521/P-256 mTLS overhead
(benchmarked over plain loopback TCP to isolate JSON-RPC framing, dispatch,
serialization, and wallet execution; TLS and mTLS interop are verified by
`transport_and_core.rs` and live `dcrctl_live.rs`); pipelined multi-request
WebSocket bursts or HTTP keep-alive connection reuse across requests (Go's
HTTP server sets `Connection: close` per request); live `dcrd` passthrough
latency; multi-thousand-transaction wallets; gRPC (Phase 12); multi-session
pooling; other machines, processors, architectures (ARM), operating systems
(macOS, Windows), and file systems. No 15%-warn or 25%-fail regression gate
was applied because this is the first dedicated-machine run for `jsonrpc.*`.

Raw: `s1/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`, `purse-bench-go`),
and `state.txt` (before/after load averages, `top` snapshots, CPU governor,
and Rust binary SHA-256).

## Phase 8 workloads (`open to RPC ready` — daemon startup)

ADR-0014 §4's Phase 8 criterion requires `open to RPC ready` to be `≤ 1.00×` Go
`dcrwallet`. The harness measures wall-clock time from process spawn (`exec`) to
the first valid TLS JSON-RPC `getbestblock` reply over a pre-generated
`rpc.cert`/`rpc.key` (isolating wallet open, scrypt public-passphrase
derivation, address-buffer load, and TLS JSON-RPC listener readiness from
one-time keygen jitter), plus peak `VmHWM` RSS, alternating Rust and Go
processes on pinned CPUs and verifying `getbestblock` + `getbalance` equality
on every run.

### Indicative entry (shared/loaded desktop, NOT run of record): Phase 8 `open to RPC ready` (2026-12-07)

**Session.** Machine d1, **shared and loaded** (1-minute load average `12.81`
at start, `13.69` at end — indicative only; the quiet dedicated-machine run of
record is deferred until `machine d1` is quiet). dcr-purse `81c6a20`; dcroxide
`1587ca1`; Go side at dcrwallet `54b85b33` built with Go 1.27.4; Rust 1.100.0,
workspace release profile (thin LTO, 1 CGU, `panic = "abort"`); `redb = 5.0.0`.
Five processes per side, alternating (`R, G, G, R, ...`), pinned with
`taskset -c 12-15`, after one warm-cache open per side:

1. `open.simnet_fresh`: fresh simnet wallet (`--offline --pass=privpw`),
   `CHECK`: `height = 0`, `balance = 0`.
2. `open.testnet3_2m`: real synced 2,061,834-block testnet3 wallets from Phase 6
   (`go.db` 2.16 GiB bbolt vs `rust.redb` 1.09 GiB redb, `--offline`, scrypt
   `N = 2^18, r = 8` public passphrase = 256 MiB), `CHECK`:
   `height = 2,061,834`, `hash = 44d00b92...b734cd`, `balance = 0.00001123 DCR`.
   All 10 processes per workload returned identical `CHECK` values.

| workload | Go median (range) | Rust median (range) | Rust/Go | ADR-0014 Phase 8 criterion | indicative status |
|---|---|---|---|---|---|
| `open.simnet_fresh` | 17.80 ms (12.92–20.97 ms) | 6.26 ms (5.75–7.12 ms) | **0.351** | ≤ 1.00 | **indicative pass** (2.85× faster) |
| `open.simnet_fresh` `VmHWM` *(reported)* | 28.8 MiB | 11.4 MiB | **0.396** | reported only | — |
| `open.testnet3_2m` | 540.69 ms (530.04–548.85 ms) | 331.52 ms (319.56–335.92 ms) | **0.613** | ≤ 1.00 | **indicative pass** (1.63× faster) |
| `open.testnet3_2m` `VmHWM` *(reported)* | 282.0 MiB | 263.7 MiB | **0.935** | reported only | — |

**Note:** Because `machine d1` was under load (`loadavg` 12.8–13.7), these
figures are indicative only and do not close ADR-0014's Phase 8 criterion. A
dedicated quiet-machine run of record will be appended below once the desktop is
quiet.

Raw: `indicative-2026-12-07.json` (10 runs per workload, start/end load
averages, and per-run `CHECK` results).

### 2026-12-07 — Phase 8 `open to RPC ready` (`open.simnet_fresh`, `open.testnet3_2m`) on the dedicated machine

**Session.** Machine d1, quiet (pre-run `top`: `99.1%` CPU idle, `0.0%` iowait,
`52.8 GiB` free RAM; post-run `top`: `96.7%` CPU idle; governor `powersave`;
1-minute load average `1.70` at start — trailing EMA from the 17-second
pre-benchmark release build 30 seconds earlier; `0.63` immediately before the
build — falling to `1.59` at end, `1` runnable thread). dcr-purse `1f62453`
(`dcroxide 1587ca1`, `redb = 5.0.0`, Rust 1.100.0 workspace release profile:
thin LTO, 1 CGU, `panic = "abort"`, release binary SHA-256
`db45e95d8905ee30dcb1e655967c9fc2f9b25cb0297f5f7caa9a5ad0acad7a6c`) against
pinned Go `dcrwallet 54b85b33` over bbolt (`Go 1.27.4`, binary SHA-256
`dca4b0772b73c57e24294d7e16ed7a3739a9bf6cbcd05abad47ee00d67d98c44`).
Measured 2026-12-07 10:05:28 to 10:05:37 UTC. Five processes per side,
alternating (`R, G, G, R, ...`), every measured process pinned with
`taskset -c 12-15` after one unrecorded warm-cache open per side:

1. `open.simnet_fresh`: freshly created simnet wallet (`--offline --pass=privpw`,
   pre-generated `rpc.cert`/`rpc.key`), `CHECK`: `height = 0`,
   `hash = 6bef82c6...16b4f87`, `total = 0`, `spendable = 0`.
2. `open.testnet3_2m`: staged copies of the real synced 2,061,834-block testnet3
   wallets from Phase 6 (`go.db` 2.16 GiB bbolt vs `rust.redb` 1.09 GiB redb,
   `--offline`, scrypt `N = 2^18, r = 8` public passphrase = 256 MiB,
   pre-generated `rpc.cert`/`rpc.key`), `CHECK`: `height = 2,061,834`,
   `hash = 44d00b92...b734cd`, `total = 0.00001123 DCR`, `spendable = 0`.
   Live `dcrctl release-v2.1.7 --testnet --wallet getbestblock` / `stop` also
   verified against `dcr-purse` on this wallet immediately prior to timing.
   All 10 measured processes per workload returned identical `CHECK` values.

| workload | Go median (range) | Rust median (range) | Rust/Go | ADR-0014 Phase 8 criterion | verdict |
|---|---|---|---|---|---|
| `open.simnet_fresh` | 12.10 ms (12.01–14.40 ms) | 5.35 ms (5.22–5.39 ms) | **0.442** | ≤ 1.00 | **met** (2.26× faster) |
| `open.simnet_fresh` `RssAnon` *(at ready)* | 8,712 KiB (8,528–8,864 KiB) | 1,160 KiB (1,152–1,160 KiB) | **0.133** | reported only | — |
| `open.simnet_fresh` `VmHWM` *(reported)* | 29,848 KiB (29,240–29,900 KiB) | 11,800 KiB (11,768–11,844 KiB) | **0.395** | reported only | — |
| `open.testnet3_2m` | 392.74 ms (391.88–394.26 ms) | 272.46 ms (272.34–272.78 ms) | **0.694** | ≤ 1.00 | **met** (1.44× faster) |
| `open.testnet3_2m` `RssAnon` *(at ready)* | 11,720 KiB (10,276–11,960 KiB) | 1,340 KiB (1,336–1,340 KiB) | **0.114** | reported only | — |
| `open.testnet3_2m` `VmHWM` *(reported)* | 289,548 KiB (288,352–290,576 KiB) | 270,008 KiB (269,796–270,268 KiB) | **0.933** | reported only | — |

**Phase 8's row: met on every clause.** Both workloads clear ADR-0014 §4's
Phase 8 criterion (`open to RPC ready ≤ 1.00× Go`) with sub-millisecond Rust
spreads (`0.17 ms` on `open.simnet_fresh`, `0.44 ms` on `open.testnet3_2m`) and
non-overlapping ranges:

- *Small / fresh wallet (`open.simnet_fresh`):* **0.442×** Go (**2.26× faster**,
  `5.35 ms` vs `12.10 ms`) at **0.133×** anonymous RSS (`1.13 MiB` vs `8.51 MiB`)
  and **0.395×** `VmHWM` (`11.5 MiB` vs `29.1 MiB`).
- *Real 2.06M-block testnet3 wallet (`open.testnet3_2m`):* **0.694×** Go
  (**1.44× faster**, `272.46 ms` vs `392.74 ms`) at **0.933×** `VmHWM`
  (`263.7 MiB` vs `282.8 MiB`, both dominated by the identical 256 MiB
  `N = 2^18, r = 8` scrypt working buffer) and **0.114×** post-scrypt
  anonymous RSS at RPC ready (`1.31 MiB` vs `11.45 MiB`, 88.6% lower).

**What this entry does not show.** Cold-disk page-cache open latency (both sides
opened once before timing to warm the OS page cache consistently); first-boot
TLS keypair generation (`rpc.cert`/`rpc.key` were pre-generated to exclude
one-time P-521 keygen jitter); gRPC listener startup (Phase 12); live network
sync after RPC ready (measured in Phase 6's `rpcsync.*` run of record);
multi-session pooling; other machines, processors, architectures (ARM),
operating systems (macOS, Windows), and file systems. No 15%-warn or 25%-fail
regression gate was applied because this is the first dedicated-machine run for
`open.*`; this entry is their reference baseline.

Raw: `dedicated-2026-12-07/` (`dedicated-2026-12-07.json`, `run.log`, and
`state.txt` with before/after load averages, `top` snapshots, CPU governor, and
binary SHA-256 hashes).

## Phase 10 workloads (SPV sync & rescan — `spv.sync`, `spv.rescan`)

ADR-0014 §4's Phase 10 clause requires SPV sync from genesis at 20–150 ms RTT
to be **≥ 1.5× faster than Go** (`Rust/Go ≤ 0.667`, Open point 1, project owner
2026-11-19), peak anonymous RSS **≤ 1.00× Go**, and **zero bans, unexpected
disconnects, or dropped replies**, evaluated against an 8-peer fleet across
20 ms, 50 ms, and 150 ms RTT plus a bandwidth-capped arm and live mixed
`dcrd` + `dcroxide` serving nodes.

### 2026-12-08 — Phase 10 SPV sync and rescan (`spv.sync`, `spv.rescan`) on the dedicated machine

Run of record for ADR-0014 §4's Phase 10 row, executed on `machine d1` while
quiet on the project owner's go-ahead, in two dedicated alternating sessions
(Session 1: 10,000-block 8-peer protocol-11 fleet across 4 RTT/bandwidth arms;
Session 2: 8 live mixed serving nodes — 4× `dcrd release-v2.1.7` + 4×
`dcroxide 1587ca1` with banning enabled — serving 500 real PoW+PoS voted
simnet blocks across the same 4 RTT/bandwidth arms), accompanied by the paired
live public `testnet3` sync from genesis below.

- **Machine:** `machine d1` — AMD Ryzen 9 7950X3D (16 cores, 32 threads),
  96 GB RAM, Linux 7.3.8-1-cachyos x86-64. Quiet on the project owner's word.
  Frequency governor: `powersave` (read, not changed). Every measured client
  process pinned with `taskset -c 12-15` (four cores of one die; GOMAXPROCS = 4
  and Rust sees 4 threads).
  - *Session 1 (`2026-12-08`, `21:08:50` to `21:10:55 UTC`):* `top` before
    showed `99.4%` CPU idle, `0.0%` iowait, one-minute load average `0.16`
    (`0.20`, `0.15`); `top` after showed `99.6%` CPU idle, `0.0%` iowait,
    load average `0.86` (`0.49`, `0.26`).
  - *Session 2 (`2026-12-08`, `21:24:28` to `21:24:48 UTC`):* `top` before
    showed `99.7%` CPU idle, `0.0%` iowait, one-minute load average `1.28`
    (`1.19`, `0.81`); `top` after showed `99.0%` CPU idle, `0.0%` iowait,
    load average `0.92` (`1.11`, `0.79`).
- **Commits & binaries:** dcr-purse `d794292` plus the uncommitted Slice P6
  changes (`crates/purse-bench`, `crates/purse-wallet/src/{network,rescan}.rs`,
  `crates/purse-spv/src/backend.rs`, `tools/oracle/cmd/bench/{main,spv}.go`,
  shipped in the commit adding this entry); `dcroxide 1587ca1`; `redb = 5.0.0`;
  Rust 1.100.0 (`rustc 1.100.0 (0ef1bc386 2026-11-09)`), workspace release
  profile (`purse-bench` binary SHA-256
  `a3c992da6ce45810c21817fa40f178ebe72a095ae175e62ebaf64a6009788aa1`). Go:
  pinned `dcrwallet 54b85b33` (`decred.org/dcrwallet/v5/{p2p,spv,wallet}`,
  `github.com/decred/dcrd/addrmgr/v3@v3.0.0`) over bbolt (`bdb`), built with Go
  1.27.4 (`go1.27.4-X:nodwarf5`), one prebuilt binary reused across every arm
  (`purse-bench-go` binary SHA-256
  `c24eabc3519e8fb4fecb833d9dda152e48127dc7e077933e3505f2ae78428f56`). Serving
  nodes in Session 2: `dcrd version 2.1.7+release.local` (`release-v2.1.7`,
  built with Go 1.27.4) and `dcroxide version 2.2.0-pre` (`1587ca1`).
- **Relay:** `SpvTcpRelay` (`crates/purse-bench/src/spv.rs`) forwards each
  client→peer and peer→client TCP stream on two decoupled threads per direction
  with symmetric `RTT/2` propagation delay (pipelined, never serializing
  in-flight packets per RTT) and an optional directional token-bucket bandwidth
  cap (`1,250 KiB/s` = 10 Mbps per peer per direction in the bandwidth-capped
  arm).
- **Workloads & cross-checks:** `spv.sync` (full SPV initial sync from genesis
  `birth_height = 0`, including peer handshakes, headers, all committed filters,
  account/address discovery, and initial rescan) and `spv.rescan` (full SPV
  rescan from genesis `rescan_from = 0` over all stored filters + multi-peer
  block fetch), plus Linux `/proc/self/status` `RssAnon` and `VmHWM` sampled
  every 2 ms and `spv_unexpected_disconnects`. Both cross-checked outputs
  (`spv.sync_state` and `spv.rescan_state`: tip height, tip hash, mined tx
  count, external/internal account-0 indexes, and total/spendable balance) were
  100% equal across every process of both sides in every arm.

#### Session 1 — 10,000-block 8-peer protocol-11 fleet (5 alternating runs/side per arm, 40 processes)

Deterministic 10,000-block / 100-wallet-transaction simnet chain from genesis
(`birth_height = 0`, `rescan_from = 0`), served by 8 independent loopback
protocol-11 peers (`MockSpvFleet`) through `SpvTcpRelay`. Command per arm:

```text
PURSE_BENCH_SPV_BLOCKS=10000 PURSE_BENCH_SPV_RTT_MS=<20|50|150> \
  PURSE_BENCH_SPV_BW_KBPS=<0|1250> \
  target/release/purse-bench drive --runs 5 --reps 1 --cpus 12-15 \
    --only spv. --go-bin <prebuilt Go side> --out <arm directory>
```

| arm | metric | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | ADR-0014 Phase 10 criterion | verdict |
|---|---|---|---|---|---|---|
| **20 ms RTT** | `spv.sync` | 1.664 s (1.642–1.681 s) | 613.44 ms (592.03–656.75 ms) | **0.369** | ≥ 1.5× faster (≤ 0.667) | **met** (2.71× faster) |
| **20 ms RTT** | `spv.rescan` | 142.18 ms (141.98–143.45 ms) | 69.15 ms (49.96–69.67 ms) | **0.486** | reported (≤ 1.00) | **met** (2.06× faster) |
| **20 ms RTT** | `spv_peak_rss_anon_kib` | 60,604 KiB (59,684–60,968 KiB) | 27,788 KiB (27,136–30,360 KiB) | **0.459** | ≤ 1.00 | **met** |
| **20 ms RTT** | `spv_vm_hwm_kib` *(reported)* | 75,268 KiB (74,344–75,760 KiB) | 38,520 KiB (37,872–40,940 KiB) | **0.512** | reported only | — |
| **50 ms RTT** | `spv.sync` | 2.925 s (2.906–2.936 s) | 941.57 ms (938.38–943.79 ms) | **0.322** | ≥ 1.5× faster (≤ 0.667) | **met** (3.11× faster) |
| **50 ms RTT** | `spv.rescan` | 296.15 ms (295.55–297.92 ms) | 67.19 ms (67.08–100.00 ms) | **0.227** | reported (≤ 1.00) | **met** (4.41× faster) |
| **50 ms RTT** | `spv_peak_rss_anon_kib` | 60,900 KiB (59,156–62,680 KiB) | 24,928 KiB (23,976–27,804 KiB) | **0.409** | ≤ 1.00 | **met** |
| **50 ms RTT** | `spv_vm_hwm_kib` *(reported)* | 75,564 KiB (73,820–77,472 KiB) | 35,576 KiB (34,724–38,584 KiB) | **0.471** | reported only | — |
| **150 ms RTT** | `spv.sync` | 6.944 s (6.929–6.952 s) | 2.246 s (2.244–2.252 s) | **0.323** | ≥ 1.5× faster (≤ 0.667) | **met** (3.09× faster) |
| **150 ms RTT** | `spv.rescan` | 797.22 ms (796.18–799.83 ms) | 167.24 ms (166.87–167.59 ms) | **0.210** | reported (≤ 1.00) | **met** (4.77× faster) |
| **150 ms RTT** | `spv_peak_rss_anon_kib` | 60,876 KiB (59,660–62,480 KiB) | 24,408 KiB (22,820–24,584 KiB) | **0.401** | ≤ 1.00 | **met** |
| **150 ms RTT** | `spv_vm_hwm_kib` *(reported)* | 75,664 KiB (74,320–77,144 KiB) | 35,092 KiB (33,496–35,244 KiB) | **0.464** | reported only | — |
| **50 ms RTT + 10 Mbps/peer** | `spv.sync` | 4.409 s (4.407–4.418 s) | 2.364 s (2.358–2.407 s) | **0.536** | ≥ 1.5× faster (≤ 0.667) | **met** (1.87× faster) |
| **50 ms RTT + 10 Mbps/peer** | `spv.rescan` | 333.54 ms (332.32–334.94 ms) | 108.56 ms (87.14–121.14 ms) | **0.325** | reported (≤ 1.00) | **met** (3.07× faster) |
| **50 ms RTT + 10 Mbps/peer** | `spv_peak_rss_anon_kib` | 60,196 KiB (58,904–61,356 KiB) | 24,644 KiB (23,388–24,964 KiB) | **0.409** | ≤ 1.00 | **met** |
| **50 ms RTT + 10 Mbps/peer** | `spv_vm_hwm_kib` *(reported)* | 74,860 KiB (73,760–76,016 KiB) | 35,304 KiB (34,172–35,684 KiB) | **0.472** | reported only | — |

`spv_unexpected_disconnects = 0` in all 40 measured processes (20 Go, 20 Rust).

#### Session 2 — 8 live mixed serving nodes (4× `dcrd release-v2.1.7` + 4× `dcroxide 1587ca1`, banning enabled, 3 alternating runs/side per arm, 24 processes)

Real freshly mined 500-block PoW+PoS voted simnet chain (20 funded wallet
transactions, tip `eab35cfe0d11b952e8ca036984a6fd4faa83ea16eb8483ed14dff3deac6957a2`,
`IsCurrent() == true`), served simultaneously by 4 live `dcrd release-v2.1.7`
nodes (default banning enabled) and 4 live `dcroxide 1587ca1` nodes through
`SpvTcpRelay` (`PURSE_BENCH_SPV_PEERS` listing all 8 nodes).

| arm | metric | Go median (range), 3 processes | Rust median (range), 3 processes | Rust/Go | fleet health (`dcrd` + `dcroxide`) |
|---|---|---|---|---|---|
| **20 ms RTT** | `spv.sync` | 301.78 ms (291.79–319.41 ms) | 230.20 ms (226.17–244.41 ms) | **0.763** (1.31× faster) | `max_banscore=0`, `ban_hits=0`, `drop_hits=0`, `disconnects=0` |
| **20 ms RTT** | `spv.rescan` | 26.64 ms (26.10–27.04 ms) | 41.48 ms (41.41–41.70 ms) | 1.557 *(single 500-block batch)* | same |
| **20 ms RTT** | `spv_peak_rss_anon_kib` | 22,652 KiB (22,612–22,696 KiB) | 5,140 KiB (4,996–5,144 KiB) | **0.227** | same |
| **50 ms RTT** | `spv.sync` | 514.32 ms (512.47–514.39 ms) | 324.28 ms (321.81–325.19 ms) | **0.631** (1.59× faster) | `max_banscore=0`, `ban_hits=0`, `drop_hits=0`, `disconnects=0` |
| **50 ms RTT** | `spv.rescan` | 55.98 ms (55.75–65.83 ms) | 55.69 ms (53.51–91.50 ms) | **0.995** | same |
| **50 ms RTT** | `spv_peak_rss_anon_kib` | 24,772 KiB (22,748–26,896 KiB) | 5,168 KiB (5,108–5,200 KiB) | **0.209** | same |
| **150 ms RTT** | `spv.sync` | 1.212 s (1.201–1.223 s) | 827.88 ms (825.37–828.20 ms) | **0.683** (1.46× faster) | `max_banscore=0`, `ban_hits=0`, `drop_hits=0`, `disconnects=0` |
| **150 ms RTT** | `spv.rescan` | 156.07 ms (156.07–165.99 ms) | 157.60 ms (153.59–194.46 ms) | **1.010** | same |
| **150 ms RTT** | `spv_peak_rss_anon_kib` | 26,736 KiB (26,732–26,844 KiB) | 5,224 KiB (5,204–5,236 KiB) | **0.195** | same |
| **50 ms RTT + 10 Mbps/peer** | `spv.sync` | 761.45 ms (760.45–762.09 ms) | 433.92 ms (433.16–479.16 ms) | **0.570** (1.75× faster) | `max_banscore=0`, `ban_hits=0`, `drop_hits=0`, `disconnects=0` |
| **50 ms RTT + 10 Mbps/peer** | `spv.rescan` | 120.71 ms (120.57–120.80 ms) | 122.79 ms (104.93–123.86 ms) | **1.017** | same |
| **50 ms RTT + 10 Mbps/peer** | `spv_peak_rss_anon_kib` | 24,664 KiB (22,720–25,400 KiB) | 5,196 KiB (5,184–5,216 KiB) | **0.211** | same |

*Note on Session 2 scale:* 500 blocks fit inside a single 2,000-header batch and
5 `getcfsv2` requests, so Session 2 primarily verifies live 8-node mixed
`dcrd` + `dcroxide` interoperability under RTT and bandwidth limits (`max_banscore = 0`,
`ban_hits = 0`, `drop_hits = 0`, `spv_unexpected_disconnects = 0`, 100% `CHECK`
equality across all 24 processes); multi-batch pipelining throughput is
measured by Session 1 (10,000 blocks) and the live public `testnet3` sync
(2,063,243 blocks) below.

#### Paired live public `testnet3` SPV sync from genesis (acceptance arm, 2026-12-08)

Executed on `machine d1` during Milestone M5 live acceptance
(`crates/dcr-purse/tests/m5_simnet.rs::m5_live_testnet3_spv_sync_from_genesis`,
release `dcr-purse --testnet --spv` vs Go `dcrwallet 54b85b33 --testnet --spv`
against live public `testnet3` peers discovered via the live HTTPS seeders,
from genesis with birth height `2,050,000`; sequential 1-run acceptance pair,
not an alternating dedicated-machine benchmark):

- **Chain synced:** `2,063,243` headers from genesis (through all checkpoints
  and the BLAKE3 PoW switch), ADR-0019 `FB1`/S15 below-birthday filter skip
  (`0..2,050,000`) + cfilters `2,050,000..=2,063,243`, plus 12 live steady-state
  `sendheaders` blocks through `2,063,255`.
- **Wall time:** Rust **`570.5 s`** vs Go **`1,241.3 s`** (**`0.460×` / 2.18×
  faster**).
- **Database size on disk:** `wallet.redb` **`1.1 GiB`** vs Go `wallet.db`
  **`2.1 GiB`** (ADR-0019 below-birthday filter omission).
- **Correctness & stability:** exact tip hash
  (`c5262979e9c43acdfcf1d37533447e0f46a21829c4e039944168dc047f8ed6a0`),
  `getcfilterv2`, and balance parity; valid `testnet3/peers.json` (`7.9 KiB`);
  zero warnings, errors, or unexpected disconnects across 30 minutes of live
  operation.

**Phase 10's row: met on every clause.** Session 1 beats ADR-0014's `≥ 1.5×`
(`≤ 0.667`) speed gate by wide margins across all four RTT and bandwidth-capped
arms (`0.369×` / 2.71× faster at 20 ms RTT, `0.322×` / 3.11× faster at 50 ms
RTT, `0.323×` / 3.09× faster at 150 ms RTT, `0.536×` / 1.87× faster at 50 ms
RTT + 10 Mbps/peer cap), cuts `spv.rescan` to `0.210×–0.486×` Go (2.06×–4.77×
faster, after profiling motivated `S4` contiguous range scans, `R5` relaxed
empty-range markers, `R6` overlapped chunks, and `R7` distinct-peer block
assignment), holds peak anonymous RSS to `0.401×–0.459×` Go at 10,000 blocks
and `0.195×–0.227×` Go at 500 blocks, and achieves **zero bans, zero
unexpected disconnects, and zero dropped replies** across both the 40-process
10k-block session and the 24-process live 8-node mixed `dcrd` + `dcroxide`
fleet. Because `S1–S6 + S10 + S12–S15 + R3–R8` already exceeds `≥ 1.5×` on
every arm (and `2.18×` on live 2.06M-block public `testnet3`), `S8` (parallel
anchor header streams) was not needed.

**What this entry does not show.** Packet-loss relay arm (carried to Phase 13
hardening); mainnet full-chain alternating benchmark with Go in one session
(carried to Phase 13 soak); `S14` opt-in multi-connection local-node arm;
other machines, processors, architectures (ARM), operating systems (macOS,
Windows), and file systems. No 15%-warn or 25%-fail regression gate was applied
because this is the first dedicated-machine run for `spv.*`; Session 1 is their
reference baseline.

Raw: `dedicated-2026-12-08-s1/` (`rtt-20ms/`, `rtt-50ms/`, `rtt-150ms/`,
`rtt-50ms-bw10m/`, each holding `run-1-rust.txt` to `run-5-go.txt` and
`table.md`; `state.txt` and `purse-bench-go`), and
`dedicated-2026-12-08-s2-live8/` (`live-rtt-20ms/`, `live-rtt-50ms/`,
`live-rtt-150ms/`, `live-rtt-50ms-bw10m/`, each holding `run-1-rust.txt` to
`run-3-go.txt` and `table.md`; `fleet/` node logs, `state.txt`, and
`summary.txt`).

## Phase 12 workloads (`grpc.*` — gRPC 10.0.0 server)

ADR-0014 §4's Phase 12 criterion mirrors Phase 7 for the gRPC `10.0.0` server
(`p50/p99 per method, 1 and 8 clients`; non-secret paths ≤ 1.00× Go, secret
paths ≤ 1.15× Go, peak anonymous RSS reported), exercising `purse-grpc`
(`tonic`/`prost`/`hyper`/`h2` + `dcroxide-gotls` mTLS over confined `tokio`
runtime + `ADR-0008` blocking bridge) against verbatim pinned Go `dcrwallet
54b85b33` `internal/rpc/rpcserver` (`TestCopiesAreVerbatim` verified) over
real HTTP/2 + P-256 mTLS loopback.

### 2026-12-09 — Phase 12 gRPC 10.0.0 server (`grpc.*`, 1 and 8 concurrent clients) on the dedicated machine

Run of record for ADR-0014 §4's Phase 12 clause (`p50/p99 per method, 1 and 8
clients`; non-secret paths ≤ 1.00× Go, secret paths ≤ 1.15× Go, peak anonymous
RSS reported), made on the project owner's go-ahead while the desktop was
quiet.

- **Machine:** `machine d1` — AMD Ryzen 9 7950X3D (16 cores, 32 threads),
  96 GB RAM, Linux 7.3.8-1-cachyos x86-64. Quiet on the owner's word.
  Frequency governor: `powersave` (read, not changed). Pinned with
  `taskset -c 8-15` (eight cores of one die; their SMT siblings not
  reserved), so GOMAXPROCS was 8 and Rust saw 8 cores for client + server
  concurrency.
  - `top` before showed `99.1%` idle, `0.1%` iowait (one-minute load average
    `1.22`; five- and fifteen-minute `1.22` and `1.73`); `top` after showed
    `96.7%` idle, `0.0%` iowait (load average `1.60`, `1.41`, `1.73`).
    2026-12-09, `07:22:46` to `07:24:48 UTC`.
- **Commits & binaries:** dcr-purse `091fbf5` (plus 6 pre-existing unstaged
  formatting-only diffs in unrelated `fuzz/fuzz_targets/*.rs` files);
  `dcroxide 1587ca1`; `redb = 5.0.0`; Rust 1.100.0
  (`rustc 1.100.0 (0ef1bc386 2026-11-09)`), workspace release profile
  (`purse-bench` built before the timed session, binary SHA-256
  `6b4bc2bd28ae3c28082b53beec6b922608266d6b8aba8af2950aa11add28e657`). Go:
  verbatim pinned `dcrwallet 54b85b33` gRPC server
  (`tools/oracle/internal/rpcserver`, verified by `TestCopiesAreVerbatim`,
  linking `google.golang.org/grpc v1.83.2` and `protobuf v1.36.11`) over bbolt
  (`bdb` driver), built with Go 1.27.4 (`go1.27.4-X:nodwarf5`), no build tags,
  one prebuilt binary reused across all 5 runs (`purse-bench-go` binary SHA-256
  `d06cff981ba0ef86ea60a953e0c6c231f3b70a7a9713f4bed57210382a9e1ed1`).
- **Workloads:** `grpc.*` in `crates/purse-bench/src/grpc.rs` and
  `tools/oracle/cmd/bench/grpc.go`, running an in-process HTTP/2 + P-256 mTLS
  loopback server against a deterministic unlocked 200-transaction simnet
  wallet (20 derived external addresses). Covers 12 `(concurrency, method)`
  scenarios: 1 and 8 concurrent clients over mTLS HTTP/2 calling `Balance`,
  `Accounts`, `ValidateAddress`, server-streaming `GetTransactions` (streaming
  all 200 transactions), `SignMessage` (secret path, unlocked wallet), and
  `NextAddress` (write transaction + derivation), each emitting per-request
  `p50`, `p99`, and wall-time `per_req` (**36** timed metrics total), plus
  Linux `/proc/self/status` `RssAnon` and `VmHWM` sampled every 2 ms. Five
  alternating runs per side (10 processes), 5 measured repetitions per run
  (`800` requests/rep for `Balance`/`Accounts`/`ValidateAddress`, `160`
  requests/rep for `GetTransactions`/`SignMessage`/`NextAddress`). All 6
  cross-checked `CHECK` outputs (`grpc.balance_sha256`,
  `grpc.accounts_sha256`, `grpc.validateaddress_sha256`,
  `grpc.signmessage_sha256`, `grpc.gettransactions_count`,
  `grpc.gettransactions_sha256`) were 100% equal in every run of both sides.
- **Command:**

  ```text
  cargo build --release -p purse-bench --locked
  (cd tools/oracle && go build -o <go-bin> ./cmd/bench)
  target/release/purse-bench drive --runs 5 --reps 5 \
      --cpus 8-15 --only grpc. --go-bin <go-bin> --out <session directory>
  ```

Medians, ranges, and unrounded 3-decimal ratios below were recomputed directly
from the ten `run-*.txt` files.

| workload | Go median (range), 5 processes | Rust median (range), 5 processes | Rust/Go | Phase 12 criterion | verdict |
|---|---|---|---|---|---|
| `grpc.c1.balance.p50` | 246.84 µs (245.74–259.34 µs) | 25.70 µs (25.32–27.77 µs) | **0.104** | ≤ 1.00 | **met** (9.60× faster) |
| `grpc.c1.balance.p99` | 546.61 µs (520.60–609.00 µs) | 46.33 µs (45.80–46.64 µs) | **0.085** | ≤ 1.00 | **met** (11.80× faster) |
| `grpc.c1.balance.per_req` | 278.64 µs (276.41–297.63 µs) | 27.23 µs (26.78–28.83 µs) | **0.098** | ≤ 1.00 | **met** (10.23× faster) |
| `grpc.c8.balance.p50` | 797.81 µs (789.73–821.68 µs) | 60.73 µs (60.23–69.13 µs) | **0.076** | ≤ 1.00 | **met** (13.14× faster) |
| `grpc.c8.balance.p99` | 1.49 ms (1.40–1.90 ms) | 139.86 µs (136.23–147.19 µs) | **0.094** | ≤ 1.00 | **met** (10.65× faster) |
| `grpc.c8.balance.per_req` | 104.08 µs (102.85–108.92 µs) | 8.75 µs (8.61–9.89 µs) | **0.084** | ≤ 1.00 | **met** (11.90× faster) |
| `grpc.c1.accounts.p50` | 312.51 µs (310.06–314.17 µs) | 104.85 µs (101.24–111.54 µs) | **0.336** | ≤ 1.00 | **met** (2.98× faster) |
| `grpc.c1.accounts.p99` | 641.66 µs (626.97–658.02 µs) | 152.17 µs (142.26–166.29 µs) | **0.237** | ≤ 1.00 | **met** (4.22× faster) |
| `grpc.c1.accounts.per_req` | 354.50 µs (351.04–358.34 µs) | 108.00 µs (104.50–113.83 µs) | **0.305** | ≤ 1.00 | **met** (3.28× faster) |
| `grpc.c8.accounts.p50` | 2.38 ms (2.36–2.41 ms) | 613.12 µs (600.64–634.77 µs) | **0.258** | ≤ 1.00 | **met** (3.88× faster) |
| `grpc.c8.accounts.p99` | 2.92 ms (2.79–3.11 ms) | 721.74 µs (643.49–852.86 µs) | **0.247** | ≤ 1.00 | **met** (4.05× faster) |
| `grpc.c8.accounts.per_req` | 299.45 µs (297.12–303.07 µs) | 77.43 µs (75.40–80.82 µs) | **0.259** | ≤ 1.00 | **met** (3.87× faster) |
| `grpc.c1.validateaddress.p50` | 100.84 µs (100.19–101.67 µs) | 71.01 µs (70.77–71.34 µs) | **0.704** | ≤ 1.00 | **met** (1.42× faster) |
| `grpc.c1.validateaddress.p99` | 190.03 µs (182.61–207.38 µs) | 114.60 µs (106.36–126.01 µs) | **0.603** | ≤ 1.00 | **met** (1.66× faster) |
| `grpc.c1.validateaddress.per_req` | 105.88 µs (105.05–106.90 µs) | 73.70 µs (73.44–74.85 µs) | **0.696** | ≤ 1.00 | **met** (1.44× faster) |
| `grpc.c8.validateaddress.p50` | 474.62 µs (468.08–478.96 µs) | 111.73 µs (109.57–113.47 µs) | **0.235** | ≤ 1.00 | **met** (4.25× faster) |
| `grpc.c8.validateaddress.p99` | 959.57 µs (897.71 µs–1.02 ms) | 349.78 µs (277.98–448.22 µs) | **0.365** | ≤ 1.00 | **met** (2.74× faster) |
| `grpc.c8.validateaddress.per_req` | 60.22 µs (59.86–60.89 µs) | 16.24 µs (16.02–16.89 µs) | **0.270** | ≤ 1.00 | **met** (3.71× faster) |
| `grpc.c1.gettransactions.p50` | 10.40 ms (10.37–10.47 ms) | 416.90 µs (412.65–423.06 µs) | **0.040** | ≤ 1.00 | **met** (24.95× faster) |
| `grpc.c1.gettransactions.p99` | 11.65 ms (11.21–11.84 ms) | 638.52 µs (609.41–829.03 µs) | **0.055** | ≤ 1.00 | **met** (18.24× faster) |
| `grpc.c1.gettransactions.per_req` | 10.44 ms (10.41–10.51 ms) | 436.48 µs (429.11–442.94 µs) | **0.042** | ≤ 1.00 | **met** (23.93× faster) |
| `grpc.c8.gettransactions.p50` | 46.87 ms (43.51–47.81 ms) | 652.97 µs (632.55–665.82 µs) | **0.014** | ≤ 1.00 | **met** (71.78× faster) |
| `grpc.c8.gettransactions.p99` | 229.73 ms (228.60–230.33 ms) | 1.30 ms (1.21–1.41 ms) | **0.006** | ≤ 1.00 | **met** (176.12× faster) |
| `grpc.c8.gettransactions.per_req` | 9.84 ms (9.81–10.08 ms) | 91.67 µs (89.17–95.65 µs) | **0.009** | ≤ 1.00 | **met** (107.35× faster) |
| `grpc.c1.signmessage.p50` | 96.08 µs (94.10–97.37 µs) | 52.36 µs (51.73–65.61 µs) | **0.545** | secret path ≤ 1.15 | **met** (1.83× faster) |
| `grpc.c1.signmessage.p99` | 193.35 µs (147.38–205.43 µs) | 81.71 µs (67.32–117.77 µs) | **0.423** | secret path ≤ 1.15 | **met** (2.37× faster) |
| `grpc.c1.signmessage.per_req` | 101.87 µs (98.36–103.07 µs) | 55.42 µs (52.79–71.63 µs) | **0.544** | secret path ≤ 1.15 | **met** (1.84× faster) |
| `grpc.c8.signmessage.p50` | 99.78 µs (96.51–110.43 µs) | 89.57 µs (83.60–103.41 µs) | **0.898** | secret path ≤ 1.15 | **met** (1.11× faster) |
| `grpc.c8.signmessage.p99` | 1.25 ms (1.22–1.46 ms) | 205.07 µs (158.30–244.72 µs) | **0.164** | secret path ≤ 1.15 | **met** (6.10× faster) |
| `grpc.c8.signmessage.per_req` | 47.12 µs (45.98–48.86 µs) | 12.83 µs (12.25–15.60 µs) | **0.272** | secret path ≤ 1.15 | **met** (3.67× faster) |
| `grpc.c1.nextaddress.p50` | 319.32 µs (312.84–322.67 µs) | 165.65 µs (164.58–170.19 µs) | **0.519** | ≤ 1.00 | **met** (1.93× faster) |
| `grpc.c1.nextaddress.p99` | 571.11 µs (522.20–615.42 µs) | 226.99 µs (211.36–250.79 µs) | **0.397** | ≤ 1.00 | **met** (2.52× faster) |
| `grpc.c1.nextaddress.per_req` | 338.70 µs (328.53–342.24 µs) | 168.72 µs (167.39–174.83 µs) | **0.498** | ≤ 1.00 | **met** (2.01× faster) |
| `grpc.c8.nextaddress.p50` | 1.52 ms (1.50–1.56 ms) | 987.62 µs (966.47 µs–1.05 ms) | **0.650** | ≤ 1.00 | **met** (1.54× faster) |
| `grpc.c8.nextaddress.p99` | 2.41 ms (2.33–2.57 ms) | 1.10 ms (1.02–1.36 ms) | **0.457** | ≤ 1.00 | **met** (2.19× faster) |
| `grpc.c8.nextaddress.per_req` | 197.98 µs (194.79–201.22 µs) | 124.99 µs (122.34–135.84 µs) | **0.631** | ≤ 1.00 | **met** (1.58× faster) |
| `grpc_peak_rss_anon_kib` *(reported)* | 35,800 KiB (34,456–38,732 KiB) | 15,980 KiB (15,492–16,104 KiB) | **0.446** | reported only | — |
| `grpc_vm_hwm_kib` *(reported)* | 56,488 KiB (54,760–58,932 KiB) | 29,892 KiB (29,432–30,200 KiB) | **0.529** | reported only | — |

**Phase 12's row: met on every clause.** All **36/36** timed metrics are
strictly faster than Go (`0.006×`–`0.898×`), with 100% `CHECK` equality across
all 10 processes and total per-run wall time ~`2.1 s` vs Go ~`22.4 s`.
Highlights:

- *Maintained-balance & account queries (`Balance`, `Accounts`):* `c8.balance`
  is **13.14× faster at p50** (`0.076×`), **10.65× faster at p99** (`0.094×`),
  and **11.90× higher throughput** (`0.084×`); `c8.accounts` is **3.88× faster
  at p50** (`0.258×`) and **4.05× faster at p99** (`0.247×`).
- *Server-streaming transaction history (`GetTransactions`, 200 transactions):*
  `c1.gettransactions` is **24.95× faster at p50** (`0.040×`), and under 8
  concurrent clients `c8.gettransactions` is **71.78× faster at p50**
  (`0.014×`), **176.12× faster at p99** (`0.006×`: `1.30 ms` vs `229.73 ms`),
  and **107.35× higher throughput** (`0.009×`), powered by `Manager::addr_meta`
  skipping discarded public-key derivations in `lookup_output_chain` and
  `bridge::spawn_stream_blocking` reusing the warm blocking pool.
- *Address validation & lock-free secret signing (`ValidateAddress`,
  `SignMessage`):* `c8.validateaddress` is **4.25× faster at p50** (`0.235×`)
  and **2.74× faster at p99** (`0.365×`); constant-time `SignMessage` beats
  Go's variable-time path on every metric (`0.545×` p50 / `0.423×` p99 at 1
  client; `0.898×` p50 / `0.164×` p99 / `0.272×` per-req at 8 clients),
  combining `Manager::read()` lock-free derivation, `AccountInfo.branch_pubs`,
  and `ExtendedKey::grandchild_priv_key_bytes` (constant-time derivation
  without unused intermediate `public_point()` EC multiplications).
- *Serialized write + derivation (`NextAddress`):* **1.93× faster at p50**
  (`0.519×`) / **2.52× faster at p99** (`0.397×`) at 1 client and **1.54×
  faster at p50** (`0.650×`) / **2.19× faster at p99** (`0.457×`) at 8 clients.
- *Peak memory:* `15,980 KiB` anonymous RSS vs Go's `35,800 KiB` (**0.446×**,
  55.4% lower) and `29,892 KiB` `VmHWM` vs Go's `56,488 KiB` (**0.529×**).

**What this entry does not show.** Multi-curve handshake latency across
Ed25519/P-384/P-521 (verified functionally in `m7_grpc_diff.rs` and
`transport_and_errors.rs`); live `dcrd`/SPV network-backed RPCs (`RpcSync`,
`SpvSync`, `PublishTransaction`); notification-stream fan-out under thousands
of subscribers (covered by `ADR-0015`'s bounded queues); multi-thousand-tx
wallets; other machines, processors, architectures (ARM), operating systems
(macOS, Windows), and file systems. No 15%-warn or 25%-fail regression gate
was applied because this is the first dedicated-machine run for `grpc.*`; this
entry is their reference baseline.

Raw: `s1/` (`run-1-rust.txt` to `run-5-go.txt`, `table.md`), `purse-bench-go`,
and `state.txt` (before/after load averages, `top` snapshots, CPU governor,
and both binary SHA-256s).

### 2026-12-09 — Phase 13 consolidated cross-phase re-measurement, SPV packet-loss arm, and M3 follow-up on the dedicated machine

ADR-0014 §5 item 4 (Phase 13 re-measurement of every exit criterion on the
dedicated machine) and Phase 13 `OQ3 (a)` (`PURSE_BENCH_SPV_LOSS_PPM` 1%
packet-loss arm and `PHASE3-EXIT.md` Verdict #5 M3 follow-ups: Rust bytes
written via `Counted`, active `PruneUnmined` removing expired sends, and 8
concurrent reader threads `>4`).

- **Machine:** `d1` (16-core x86-64 desktop, 32 logical CPUs, `powersave`
  governor), quiet on project owner go-ahead. Pinned to `taskset -c 8-15`.
  2026-12-09, `08:07:39` to `08:21:17 UTC`. Load average `2.22 2.34 2.06`
  at start (trailing the release build), `1.18 1.92 2.06` after Suite B1,
  `0.34 1.38 1.84` after Suite B2, `1.16 1.42 1.83` at end.
- **Commits & binaries:** `dcr-purse` `d055a41` (`dcroxide 1587ca1`, `redb =
  5.0.0`, Rust `1.100.0` release profile, `purse-bench` SHA-256
  `9052ef53ae4c232befd6be7263d567b52d83f05767a2ddc630780996bc156761`) against
  Go `dcrwallet 54b85b33` (`go1.27.4-X:nodwarf5`, `purse-bench-go` SHA-256
  `f3fefe9466ec4b8582fe850eea993aaaad0b6117268cb5df41ee323da0c48639`).
- **Commands:**

  ```text
  # Suite A — Consolidated all-workloads re-measurement (128 workloads; 63/63 CHECKs equal)
  target/release/purse-bench drive --runs 3 --reps 5 --cpus 8-15 --go-bin <go-bin> --out <out>/all-workloads

  # Suite B1 — SPV 50 ms RTT + 1% packet loss (10,000 ppm; 5 alternating runs/side)
  PURSE_BENCH_SPV_RTT_MS=50 PURSE_BENCH_SPV_LOSS_PPM=10000 \
    target/release/purse-bench drive --runs 5 --reps 3 --cpus 8-15 --only spv. --go-bin <go-bin> --out <out>/spv-50ms-loss1pct

  # Suite B2 — SPV 50 ms RTT + 10 Mbps/peer cap + 1% packet loss (10,000 ppm; 3 alternating runs/side)
  PURSE_BENCH_SPV_RTT_MS=50 PURSE_BENCH_SPV_BW_KBPS=1250 PURSE_BENCH_SPV_LOSS_PPM=10000 \
    target/release/purse-bench drive --runs 3 --reps 3 --cpus 8-15 --only spv. --go-bin <go-bin> --out <out>/spv-50ms-10mbps-loss1pct

  # Suite C — M3 follow-up (40,000 blocks, Counted Rust I/O, active PruneUnmined x32, 8 readers)
  PURSE_STORE_BENCH_DIR=<out>/m3-followup taskset -c 8-15 \
    cargo test --release -p purse-udb --locked --test measure m3_followup_measure -- --ignored --nocapture --test-threads 1
  ```

#### Suite A — Consolidated cross-phase re-measurement (128 workloads: 125 paired + 3 Rust-only `mix.roots_*`)

All **63/63** `CHECK` outputs matched identically across all 6 processes (3
alternating runs/side, 5 measured repetitions/run). Of the 125 paired metrics,
**117/125** are strictly faster than Go (`0.006×`–`0.961×`); the remaining 8
are Phase 1's previously recorded un-gated/reported-only microbenchmarks
(`snacl.seal_*`/`open_*` `2.878×–3.952×`, `dcrutil.amount_string` `2.213×`,
`kdf.argon2id_t4` `1.167×`, `hd.xpub_string` `1.035×`) plus loopback `0 ms`
`spv.rescan` (`49.75 ms` vs `37.53 ms`, `1.326×`, where realistic RTT/loss
arms in Suite B below measure `0.366×–0.396×`). Representative headline
figures across every phase (recomputed unrounded from `run-*.txt`):

| workload | Go median (range) | Rust median (range) | Rust/Go | ADR-0014 criterion | verdict |
|---|---|---|---|---|---|
| `hd.master` | 22.40 µs (22.38–22.43 µs) | 19.11 µs (19.06–19.20 µs) | **0.853** | secret ≤ 1.15 | **met** |
| `hd.hardened_child` | 23.02 µs (22.99–23.04 µs) | 19.41 µs (19.41–19.42 µs) | **0.843** | secret ≤ 1.15 | **met** |
| `hd.priv_child` | 23.07 µs (23.00–23.16 µs) | 19.42 µs (19.39–19.49 µs) | **0.842** | secret ≤ 1.15 | **met** |
| `hd.address` | 37.73 µs (37.66–37.73 µs) | 20.77 µs (20.76–21.02 µs) | **0.550** | ≤ 1.00 | **met** |
| `hd.addr20k` | 757.22 ms (754.67–757.53 ms) | 417.00 ms (416.67–417.51 ms) | **0.551** | ≥ 1.5× faster | **met** (1.82×) |
| `snacl.derive` | 21.82 ms (21.57–22.70 ms) | 14.32 ms (14.23–14.35 ms) | **0.656** | secret ≤ 1.15 | **met** |
| `kdf.argon2id_t1` | 109.67 ms (108.99–111.43 ms) | 105.34 ms (105.33–105.85 ms) | **0.961** | secret ≤ 1.15 | **met** |
| `mix.roots_20` / `_64` / `_512` | — | 663.33 µs / 4.72 ms / 214.67 ms | — | ADR-0010 ≤ 500 ms | **met** |
| `sign.tx_2` / `sign.tx_16` | 351.12 µs / 2.87 ms | 143.44 µs / 1.17 ms | **0.409** / **0.407** | ≤ 1.15 | **met** |
| `sign.verify_message` | 107.20 µs (106.94–107.48 µs) | 26.72 µs (26.68–26.87 µs) | **0.249** | ≤ 1.00 | **met** |
| `createtx.unsigned_1` / `_all` | 40.66 µs / 19.26 µs | 28.81 µs / 6.11 µs | **0.709** / **0.317** | ≤ 1.00 | **met** |
| `restore.discovery` | 2.357 s (2.356–2.363 s) | 560.56 ms (560.11–567.86 ms) | **0.238** | ≤ 1.00 | **met** (4.20×) |
| `restore.rescan` | 597.42 ms (596.27–604.85 ms) | 84.12 ms (83.46–85.06 ms) | **0.141** | ≤ 1.00 | **met** (7.10×) |
| `restore.discovery_rescan` | 2.968 s (2.946–2.975 s) | 652.00 ms (650.89–655.70 ms) | **0.220** | ≥ 3× faster | **met** (4.55×) |
| `rpcsync.sync` | 432.51 ms (429.26–434.31 ms) | 281.51 ms (280.50–286.30 ms) | **0.651** | ≥ 1.5× faster | **met** (1.54×) |
| `rpcsync.rescan` | 21.90 ms (21.12–21.92 ms) | 16.72 ms (16.20–17.23 ms) | **0.763** | ≤ 1.00 | **met** (1.31×) |
| `jsonrpc.*` (48/48 metrics) | `ws8.getbalance.p50` 1.66 ms; `ws1.signmessage.p50` 73.90 µs | 19.50 µs; 36.94 µs | **0.012**–**0.683** | ≤ 1.00 / ≤ 1.15 | **met** (48/48 < 1.0) |
| `grpc.*` (36/36 metrics) | `c8.gettransactions.p99` 231.00 ms; `c8.signmessage.p50` 98.52 µs | 1.28 ms; 91.42 µs | **0.006**–**0.928** | ≤ 1.00 / ≤ 1.15 | **met** (36/36 < 1.0) |

Note on combined-process RSS in Suite A: because Suite A runs all 128
workloads sequentially inside a single process (including 256 MiB scrypt and
Argon2id derivations before the sync/RPC phases), `VmHWM` is governed by the
256 MiB KDF on both sides (`289,940` vs `290,464 KiB`, `0.998×`), and
single-phase memory ratios remain those measured in each phase's isolated
process (`restore` `0.887×`, `rpcsync` `0.448×`, `jsonrpc` `0.243×`, `open`
`0.114×–0.133×`, `spv` `0.401×–0.960×`, `grpc` `0.446×`). Phase 12's
lock-free `Manager::read()` and `ExtendedKey::grandchild_priv_key_bytes`
optimizations also improved `jsonrpc.ws1.signmessage.p50` from `1.021×`
(Phase 7) down to **`0.500×`** (`36.94 µs` vs `73.90 µs`).

#### Suite B — SPV packet-loss arms (`PURSE_BENCH_SPV_LOSS_PPM=10000`, 1% per-MSS loss)

| arm & workload | Go median (range) | Rust median (range) | Rust/Go | speedup |
|---|---|---|---|---|
| **50 ms RTT + 1% loss** (5 runs/side): `spv.sync` | 4.074 s (3.925–4.198 s) | 1.992 s (1.805–2.282 s) | **0.489** | **2.04× faster** |
| **50 ms RTT + 1% loss** (5 runs/side): `spv.rescan` | 353.82 ms (292.13–365.97 ms) | 140.17 ms (139.80–250.62 ms) | **0.396** | **2.52× faster** |
| **50 ms RTT + 1% loss**: `spv_peak_rss_anon_kib` / `vm_hwm` | 72,264 / 92,084 KiB | 69,368 / 82,092 KiB | **0.960** / **0.891** | lower RSS & HWM |
| **50 ms RTT + 10 Mbps + 1% loss** (3 runs/side): `spv.sync` | 5.398 s (5.301–5.493 s) | 3.558 s (3.374–3.611 s) | **0.659** | **1.52× faster** |
| **50 ms RTT + 10 Mbps + 1% loss** (3 runs/side): `spv.rescan` | 404.86 ms (379.25–449.16 ms) | 148.13 ms (120.43–185.93 ms) | **0.366** | **2.73× faster** |
| **50 ms RTT + 10 Mbps + 1% loss**: `spv_peak_rss_anon_kib` / `vm_hwm` | 73,384 / 93,332 KiB | 69,580 / 82,156 KiB | **0.948** / **0.880** | lower RSS & HWM |

All `CHECK` outputs (`spv.sync_digest`, `spv.rescan_digest`) matched 100%
across every run of both sides. Both packet-loss arms clear ADR-0014's `≥
1.5×` SPV target (`2.04×` without bandwidth cap, `1.52×` with simultaneous
10 Mbps/peer cap + 1% loss).

#### Suite C — M3 store follow-up (`m3_followup_measure`, 40,000 blocks, `PHASE3-EXIT.md` Verdict #5)

| phase / metric | Rust measurement (`Counted` `redb` 5.0.0 backend) |
|---|---|
| `setup_io` (initialize + 4 accounts + address ranges) | `12,318,592 B` (`11.75 MiB`), `3,013` writes, `14` syncs |
| `sync_io` (40,000-block history sync, 2,000-block batches) | `688,216,320 B` (`656.33 MiB`), `168,040` writes, `24` syncs (`~16.8 KiB/block`) |
| `tip_io` (300 tip blocks + reorgs + unmined + abandons) | `107,322,560 B` (`102.35 MiB`), `26,754` writes, `599` syncs (`~175.0 KiB/sync`) |
| `prune_io` (active `PruneUnmined` removing **32** expired sends) | `278,848 B` (`272.3 KiB`), `69` writes, `1` sync, **`7.79 ms`** |
| `readers` (**8** concurrent OS threads `>4`, 50 iters × 4 queries = 1,600 ops) | **`51.34 ms` wall (`31,166.2 ops/s`)**, 100% snapshot-consistent SHA-256 digest |

Raw: `all-workloads/`, `spv-50ms-loss1pct/`, `spv-50ms-10mbps-loss1pct/`,
`m3-followup/{m3-followup.txt,run.log}`, `purse-bench-go`, and `state.txt`.
