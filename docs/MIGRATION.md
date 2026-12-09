# Migration Guide (`dcrwallet` ↔ `dcr-purse` & Decrediton)

This guide explains how to migrate between Go `dcrwallet` and `dcr-purse` in
either direction, how to carry over state not derived from the wallet seed
([ADR-0013](adr/0013-no-import-seed-restore-only.md) Open point 4 / D14), and
how to run `dcr-purse` as Decrediton's wallet backend
([ADR-0005 item 10](adr/0005-name-data-directory-and-import-front-end.md)).

## 1. Seed-restore migration model (ADR-0013)

`dcr-purse` stores its wallet database in `wallet.redb` (`redb 5.0.0`), not
`dcrwallet`'s `wallet.db` (`bbolt`). `dcr-purse` never opens, writes, modifies,
or imports a `wallet.db` file.

Migration in **either** direction (`dcrwallet` → `dcr-purse`, or `dcr-purse` →
`dcrwallet`) is performed by **restoring from the wallet seed** (or, for
watching-only wallets, recreating the watching-only wallet from the account
extended public key).

Given the same seed, gap limits, and chain:

- Both `dcrwallet` and `dcr-purse` derive the exact same BIP0044 keys and
  addresses across both legacy and SLIP0044 coin types (including stripped
  leading-zero private-key derivation).
- Account discovery, address discovery, and chain rescan recover the exact same
  confirmed funds, balances, and mined history.

## 2. Pre-migration checklist: state NOT carried by the seed

Before migrating, wait for any pending unconfirmed transactions to confirm,
then inspect and record any of the following non-seed items you rely on from
your currently running wallet:

| State not in seed | How to inspect on source wallet | How to replay on destination wallet |
|---|---|---|
| **Wallet birthday** | Note the earliest block height or date the wallet was first used (or omit to scan from genesis) | Supply the birthday when prompted during `--create` (or via gRPC `CreateWallet`). Note: per [ADR-0019](adr/0019-filters-below-the-birthday.md), `dcr-purse` skips storing committed filters below the birthday height. |
| **Gap limits** | Check `gaplimit` (default `20`) and `accountgaplimit` (default `10`) in your config | Pass the same `--gaplimit` and `--accountgaplimit` when starting the restored wallet. Coins past an unused gap larger than the limit are missed until the limit is raised. In SPV mode, account discovery uses fixed segment probes (`spec 09 Q-11`) matching `dcrwallet`. |
| **Account names** | `dcrctl --wallet listaccounts` (discovery names restored accounts `account-<n>`) | `dcrctl --wallet renameaccount account-<n> <name>` |
| **Imported private keys** | `dcrctl --wallet dumpprivkey <addr>` for any addresses under `imported` | `dcrctl --wallet importprivkey <wif> imported true` (rescan on the last key) |
| **Imported scripts (multisig / custom)** | `dcrctl --wallet listscripts` | `dcrctl --wallet importscript <hex> true` |
| **Imported extended public keys** | Record the xpub and account name you originally imported | `dcrctl --wallet importxpub <name> <xpub>` |
| **Voting accounts** | Record the voting account seed or xpriv | Re-import via gRPC `ImportVotingAccountFromSeed` or `importxpub` |
| **Watching-only wallets** | `dcrctl --wallet getmasterpubkey <account>` | Recreate via `dcr-purse --createwatchingonly` (or `dcrwallet --createwatchingonly`) |
| **Per-account passphrases** | Note which accounts use unique passphrases | Re-apply via gRPC `SetAccountPassphrase` |
| **StakeShuffle mixing config** | Check `mixing`, `mixchange`, `mixedaccount`, `changeaccount`, `ticketsplitaccount` in config | Copy the same flags into `dcr-purse.conf` (note: `--csppsolver` is ignored because `dcr-purse` solves mixing roots in-process per ADR-0010) |
| **Agenda, tspend & treasury policies** | `dcrctl --wallet getvotechoices`, `dcrctl --wallet tspendpolicy`, `dcrctl --wallet treasurypolicy` | `setvotechoice`, `settspendpolicy`, `settreasurypolicy` |
| **VSP ticket records** | `dcrctl --wallet gettickets true` and configured `--vsp.*` flags | Configure `--vsp.*` and start once with `--vsp.sync` to reconcile live tickets with each VSP |
| **Outpoint locks & last-returned counters** | Ephemeral / local state | Not transferred; after discovery each branch's last-returned index is set to its last-used index |

> **Important:** Account discovery only runs when the wallet is unlocked as the
> syncer starts (pass `--promptpass` or unlock promptly when syncing via gRPC).

## 3. Migrating `dcrwallet` → `dcr-purse`

### Step 1: Create the restored `dcr-purse` wallet

```bash
dcr-purse --create
```

(Add `--testnet` for testnet3 or `--simnet` for simnet.)

When prompted:
- Answer `y` to *"Do you have an existing wallet seed you want to use?"*
- Enter your 33-word mnemonic (or hex seed).
- Enter a private passphrase and optional public passphrase.
- Optionally enter your wallet birthday height or date to avoid scanning from
  genesis.

### Step 2: Configure and sync

Create `~/.dcr-purse/dcr-purse.conf` (see
[sample-dcr-purse.conf](../sample-dcr-purse.conf)) for either:

- **RPC mode (against `dcrd` or `dcroxide`):** configure `username`, `password`,
  `rpcconnect`, and `cafile` (by default `dcr-purse` looks for `dcrd`'s or
  `dcroxide`'s `rpc.cert` automatically per ADR-0005).
- **SPV mode:** add `spv=1` (and optional `spvconnect=...`).

Start `dcr-purse` with `--promptpass` so the wallet is unlocked during initial
account discovery:

```bash
dcr-purse --promptpass
```

### Step 3: Verify and replay non-seed state

Once sync completes:

1. Verify `dcrctl --wallet getbalance` and `dcrctl --wallet listaccounts`
   against your original `dcrwallet`.
2. Replay any non-seed items from §2 (account names, imported keys/scripts,
   voting policies, VSP `--vsp.sync`, mixing flags).
3. Take an initial verified backup following
   [BACKUP-AND-RECOVERY.md](BACKUP-AND-RECOVERY.md).

## 4. Moving back (`dcr-purse` → `dcrwallet`)

The reverse path is symmetric:

1. Record any non-seed state from §2 using `dcrctl --wallet` against running
   `dcr-purse`.
2. Run `dcrwallet --create` with the same 33-word seed and birthday.
3. Sync `dcrwallet` (RPC or `--spv`) unlocked so discovery finds all accounts
   and addresses, verify balances, and replay any non-seed state from §2.

## 5. Using `dcr-purse` with Decrediton (`release-v2.1.7`)

Decrediton launches its wallet backend as `<custombinpath>/dcrwallet`
(`dcrwallet.exe` on Windows), passing `--configfile`, `--appdata`,
`--nolegacyrpc`, `--issueclientcert`, `--rpclistenerevents`, and pipe IPC flags
explicitly.

Per [ADR-0005 item 10](adr/0005-name-data-directory-and-import-front-end.md):

1. Create a directory for custom binaries and place (or symlink) the
   `dcr-purse` binary inside it named `dcrwallet` (`dcrwallet.exe` on Windows),
   alongside `dcrd` if you run local full-node mode:

   ```bash
   mkdir -p /path/to/custom-bins
   ln -s /path/to/dcr-purse /path/to/custom-bins/dcrwallet
   ```

2. Launch Decrediton `release-v2.1.7` with `--custombinpath=/path/to/custom-bins`.
3. Create a new wallet or restore an existing wallet from seed through
   Decrediton's standard UI wizard.

### Known cosmetic note on unmodified Decrediton `release-v2.1.7`

`dcr-purse` stores its database strictly as `wallet.redb` and never creates a
dummy `wallet.db` (ADR-0005 / ADR-0013). Unmodified Decrediton `release-v2.1.7`'s
wallet-selector card checks `fs.existsSync("<walletDir>/<net>/wallet.db")` to
set a cosmetic `"Setup incomplete"` badge. Clicking the wallet card still calls
gRPC `OpenWallet` and opens `wallet.redb` normally.
