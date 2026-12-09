# Paired Mainnet Soak Comparator (`dcrwallet` ↔ `dcr-purse`)

This directory provides the operational soak comparator for brief §6 Phase 13
(Exit — 1.0): running unmodified Go `dcrwallet` (at the parity pin `54b85b33`)
and `dcr-purse` side-by-side on copies of the **exact same seed** (and same
birthday / gap limits) on Decred mainnet, and continuously asserting zero
divergence in tip height/hash, account balances, account list, and transaction
history.

## Setup

1. Create both wallets from the same 33-word seed and identical birthday /
   gap-limit settings (RPC mode against a synced `dcrd`/`dcroxide`, or `--spv`
   mode). Keep each wallet in its own `--appdata` directory with separate
   `--rpclisten` ports.
2. Start both daemons and wait for initial sync to finish.
3. Run `compare_soak.sh` on a polling interval (e.g., every 300 seconds via
   `systemd` timer or `screen`/`tmux`):

```bash
SOAK_GO_ARGS="--wallet -s 127.0.0.1:19110 -u soak -P <pass> --cafile <go-rpc.cert>" \
SOAK_RUST_ARGS="--wallet -s 127.0.0.1:29110 -u soak -P <pass> --cafile <rust-rpc.cert>" \
SOAK_INTERVAL_SECS=300 \
  tools/soak-mainnet/compare_soak.sh
```

## What is checked on every tick

1. **Best block alignment:** reads `getbestblock` from both wallets; if one is
   a single block behind during a fresh block arrival, retries briefly until
   both report the exact same `(height, hash)`.
2. **Account & balance parity:** compares normalized `listaccounts` and
   `getbalance` (all balance categories across every account) byte-for-byte.
3. **Recent history parity:** compares the latest 100 transactions from
   `listtransactions "*" 100` (canonicalized by `txid`, `vout`, `category`,
   `amount`, `confirmations`, `blockhash`).
4. **Offline periodic logical-export comparison (ADR-0001 / ADR-0019 FB6):**
   at scheduled weekly checkpoints (or after stopping both wallets cleanly),
   compare logical exports under `purse_export_check::Export::project_cfilters_fb6()`
   so birthday-born wallets project `[cfilters]` below the birthday height
   identically on both sides.

Any divergence exits immediately with non-zero status and writes both sides'
JSON snapshots into `SOAK_OUT_DIR` (defaults to `./soak-diff-<timestamp>`).
