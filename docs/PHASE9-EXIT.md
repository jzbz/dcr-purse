# Phase 9 exit record (Staking & VSP — Milestone M4)

The brief's Phase 9 exit (section 6, Phase 9, and Milestone M4) requires:

1. Solo and real-`vspd` ticket purchases on simnet.
2. Voting on every block called for across an agenda vote and a `tspend` vote,
   with votes 100% byte-equal to Go `dcrwallet` given the same seed, keys,
   preferences, and blocks.
3. VSP request sequence matches Go's for scripted scenarios including fee
   expiry (`ErrFeeExpired`) and restart (`--vsp.sync`).
4. Full unit, differential oracle, mock-VSP state-machine, JSON-RPC, and
   daemon integration coverage across all four CI platforms (Linux x86-64,
   Linux arm64, macOS, and Windows), with `vspd`'s acceptance release recorded
   in [PARITY.md](PARITY.md).

*Status: **closed (project owner, 2026-12-08)** — all exit gates met
(15/15 4-platform CI run `48007511180` at `5f08977` green across Linux x86-64,
Linux arm64, macOS, and Windows; live Milestone M4 simnet acceptance passed
against `dcrd release-v2.1.7`, `vspd release-v1.5.0`, and Go
`dcrwallet 54b85b33`; `purse-vsp` and `purse-ticketbuyer` promoted to `pinned`;
Milestone M4 reached). Carried items stay assigned to Phases 10–13 in §6
below.*

Parity pin: `dcrwallet 54b85b33` (`54b85b336077587eaf20112dc695355ce06fc76e`).
`dcroxide` revision: `1587ca1` (`1587ca1917c120f18e9be40917b1ebc6f3b197fa`).
Reference Go: `go1.27.4`.
Acceptance `dcrd` / `dcrctl`: `release-v2.1.7` (D12).
Acceptance `vspd`: `release-v1.5.0` (`bb64e457bd97e490046c451df57595c6990cae9a`,
OQ10 (a)).
Store engine: `redb = "=5.0.0"`. Every `dcr-purse` crate keeps
`#![forbid(unsafe_code)]`, `missing_docs = "deny"`, and passes
`cargo deny check` with zero duplicate versions.

All ten Phase 9 open questions (OQ1–OQ10) were decided by the project owner on
2026-12-07 as recommended `(a)` ([PHASE9-QUESTIONS.md](PHASE9-QUESTIONS.md)).

## 1. VSP HTTP/HTTPS client & types (`purse-vsp`) and Go staking oracle (`tools/oracle/cmd/staking`)

- **Code:** `crates/purse-vsp` (`vspd/client/v4` + `vspd/types/v3` over a
  focused pure-Rust HTTP/1.1 client using `DialFn`, `rustls`,
  `dcroxide-tlscrypto`, `webpki-roots` with `CDLA-Permissive-2.0` allowed in
  `deny.toml`, and `flate2` gzip; zero ambient proxies; custom CA PEM hook for
  tests; `dcroxide_tlscrypto::verify::ED25519` per OQ9 (a); cancellable
  30 s connect / 60 s read timeouts and `votingkey` redaction in `VSPC` trace
  dumps per OQ6 (a); 32-byte pubkey validation per OQ5 (a)) and
  `tools/oracle/cmd/staking` (Go differential oracle covering Ed25519 edge
  cases, `vspd/client/v4` error/JSON codecs, `makeTicket`, `createUnsignedVote`,
  `signVote`, `voteBits`, `tspend` OP_RETURN, `StakePoolTicketFee`, deployment
  truth tables, and `ticketbuyer` window arithmetic).
- **Verification:** `crates/purse-vsp/tests/oracle_vsp.rs` ports upstream
  `vspd/client/v4` error-detail and signature-validation tests, verifies all
  five VSP endpoints (`vspinfo`, `feeaddress`, `payfee`, `ticketstatus`,
  `setvotechoices`) including gzip, `DialFn`, null bodies, and locked-signer
  handling, and runs live Go differential checks against
  `tools/oracle/cmd/staking` including cofactorless/small-order/canonical-R
  Ed25519 edge cases.

## 2. Ticket construction, voting, and VSP fee-payment state machine (`purse-wallet`)

- **Code:**
  - `crates/purse-wallet/src/tickets.rs`: `make_ticket`, `purchase_tickets`
    (solo + VSP reservation, UTXO-split retry, unsigned tickets, trickle),
    `ticket_hashes_for_voting_address`, and `revocations`; unlocks unused
    reserved fee credits on early publish failure or cancellation
    (OQ2 (a) / [QK-0279](QUIRKS.md)).
  - `crates/purse-wallet/src/voting.rs`: `create_unsigned_vote`, `sign_vote`,
    `sign_vote_or_revocation`, `new_vote_script`, `vote_on_owned_tickets`, and
    `revoke_owned_tickets`; deterministic tspend hash order, 7-tspend cap
    (`MaxDataCarrierSize = 256`), `dcroxide_stake::check_ssgen` pre-publish
    self-check, fixed vote log-line pairing, and single-read-tx lock hierarchy
    (OQ7 (a) / [QK-0287](QUIRKS.md)).
  - `crates/purse-wallet/src/vsp.rs`: `VspClient`, `VspTicket`, fee-payment
    state machine (`reconcile_payment`, `confirm_payment`, `process`,
    `process_managed_tickets`, `process_unmanaged_tickets`,
    `sync_failed_tickets`), `create_vsp_payment`, `processed_tickets` /
    `unprocessed_tickets`, `vsp_tickets`, `set_vote_choice`, canonical URL
    registry (OQ5 (a) / [QK-0281](QUIRKS.md)), single `payfee` on clean 200 OK
    with `ErrFeeAlreadyReceived` retry transition (OQ3 (a) /
    [QK-0276](QUIRKS.md)), hex-encoded Pi keys in `payfee` (OQ4 (a) /
    [QK-0280](QUIRKS.md)), `ErrFeeExpired` reset of `fee`/`fee_addr` (OQ2 (a) /
    [QK-0283](QUIRKS.md)), transient-error rescheduling (OQ2 (a) /
    [QK-0282](QUIRKS.md)), shutdown-bound `Ctx` threads (OQ6 (a)), and
    `ChainSwitch` prune hook.
- **Verification:**
  - `crates/purse-wallet/tests/p9_staking_oracle.rs`: differential byte-for-byte
    oracle checks of `make_ticket`, `create_unsigned_vote` + treasury votes,
    `StakePoolTicketFee`, deployment truth tables, fee jitter table, and
    `create_vsp_payment` three regimes + insufficient balance.
  - `crates/purse-wallet/tests/p9_vsp_state_machine.rs`: solo & unsigned ticket
    purchases, agenda/tspend/7-cap/disapprove voting, happy-path single
    `payfee` + hex Pi keys + confirmation, UTXO-split retry & QK-0279 unlock on
    publish failure, `ErrFeeExpired` QK-0283 reset & QK-0282 reschedule
    recovery, and managed restart recovery / `set_vote_choice` /
    `ErrTicketCannotVote` termination.

## 3. Ticket buyer (`purse-ticketbuyer`) and daemon/RPC wiring (`purse-rpcsync`, `purse-jsonrpc`, `dcr-purse`)

- **`crates/purse-ticketbuyer`:** `Config`, `TB::run`, window arithmetic,
  balance-to-maintain, concurrent/cancelled purchases, `TKBY` logging, shutdown
  `Ctx` lifecycle (OQ6 (a)), and Go `Limit` parity (OQ8 (a); mixing stays
  Phase 11). Verified differentially against `tools/oracle/cmd/staking` in
  `crates/purse-ticketbuyer/tests/tb.rs`.
- **`crates/purse-rpcsync`:** Added `WalletVotingHook` dispatching live
  `WinningTickets` notifications to `Wallet::vote_on_owned_tickets` and
  `MainTipChangedNotificationsClient::recv_timeout`.
- **`crates/purse-jsonrpc`:** Replaced Phase 9 stubs with live `purchaseticket`
  (signed, unsigned, solo, and VSP), `processunmanagedticket`, and VSP
  vote-choice / treasury / tspend policy propagation in `setvotechoice`,
  `settreasurypolicy`, and `settspendpolicy`.
- **`crates/dcr-purse`:** Enabled `--enablevoting`, `--enableticketbuyer`,
  `--vsp.*`, `--vsp.sync`, and `--ticketbuyer.*` flags, wired SOCKS dialer and
  subsystems into VSP/ticketbuyer, and joined VSP and ticketbuyer threads
  cleanly on shutdown (`crates/dcr-purse/tests/daemon_e2e.rs`).

## 4. Milestone M4 live simnet acceptance (`crates/dcr-purse/tests/m4_simnet.rs`)

Executed live on 2026-12-08 on an x86_64 Linux desktop (`dcrd release-v2.1.7`,
`vspd release-v1.5.0` `bb64e457b`, Go `dcrwallet 54b85b33`, release
`dcr-purse`; env-gated `#[ignore]` integration suite with zero hardcoded paths):

1. **`m4_solo_and_live_vspd_ticket_purchase_vote_choices_and_vsp_sync` — PASSED:**
   - **Solo purchase:** live `dcrd release-v2.1.7 --simnet --txindex` (TLS);
     solo `purchaseticket` mined and confirmed at height `150`
     (`gettickets`, `getstakeinfo["immature"] >= 1`).
   - **Live `vspd release-v1.5.0` purchase & policy propagation:** live
     `vspd` backed by Go `dcrwallet 54b85b33` voting wallet; `purchaseticket`
     completed `feeaddress` (`0.00000299 DCR` at 1% fee) -> `payfee` -> 6
     ticket confirmations -> `vspd` broadcast of fee tx -> 6 fee confirmations
     -> `vspd` confirmed fee tx and added ticket to voting wallet; live
     `setvotechoice("maxtreasuryspend", "yes", ticket)` and
     `settspendpolicy(tspend, "yes", ticket)` both propagated and logged as
     updated in `vspd`.
   - **`--vsp.sync` restart recovery:** purchased a second VSP ticket, mined 3
     blocks (mined in DB with `< 6` confs so fee tx not yet broadcast), stopped
     `dcr-purse`, mined 14 blocks while offline (`vspd` broadcast and confirmed
     the fee tx), restarted `dcr-purse --vsp.sync`, and observed immediate
     startup confirmation (`Ticket <hash> already confirmed by vsp`).
   - **Empirical OQ8 (`Q47`) check:** called `processunmanagedticket` on the
     already-confirmed ticket against live `vspd release-v1.5.0` -> returned
     `result: null` cleanly with no error.
2. **`m4_live_simnet_voting_byte_equal_with_go_across_agenda_and_tspend` — PASSED (84.27 s):**
   - Paired live `dcr-purse --enablevoting` and Go `dcrwallet 54b85b33
     --enablevoting` from identical 32-byte seed, identical agenda
     (`maxtreasuryspend=yes`) and `tspend` (`yes`) preferences, live
     `sendtotreasury 50.0`, 520 live tickets (`464` live at height `143` on both
     wallets), and a live simnet `tspend` published at height `143` (voting
     window `[192, 336]`).
   - Across **59 consecutive StakeValidation blocks (`144..=202`)**, all
     **`295/295` live votes** were accepted/mined by `dcrd` and verified
     **100% byte-for-byte identical** (pre-mine raw wire bytes including
     RFC6979 signatures, subsidy outputs, vote bits `0x0005`, and OP_RETURN) to
     Go `dcrwallet 54b85b33`, including `maxtreasuryspend=yes` on all `295/295`
     votes and the live `tspend` YES OP_RETURN (`"TV"` + 32-byte `tspend` hash
     + `0x01`) on all `50/50` votes across blocks `192..=201`.
3. **`m4_scripted_vsp_sequence_fee_expiry_and_restart_parity` — PASSED:**
   - **Purchase & `--vsp.sync` parity with Go:** against a scripted
     `MockVspServer` (`feeamount = 299`), Go `dcrwallet 54b85b33` and
     `dcr-purse` emitted the exact same purchase request sequence
     `["GET /api/v3/vspinfo", "GET /api/v3/vspinfo", "GET /api/v3/vspinfo",
     "POST /api/v3/feeaddress", "POST /api/v3/payfee"]` and the exact same
     `--vsp.sync` restart sequence `["POST /api/v3/ticketstatus"]`.
   - **`ErrFeeExpired` clean recovery (`dcr-purse`, OQ2 / QK-0283):** recovered
     without crash and completed confirmation with sequence
     `["GET /api/v3/vspinfo", "GET /api/v3/vspinfo", "GET /api/v3/vspinfo",
     "POST /api/v3/feeaddress", "POST /api/v3/payfee", "POST /api/v3/feeaddress",
     "POST /api/v3/payfee", "POST /api/v3/ticketstatus"]`.

## 5. Performance (ADR-0014) and 4-platform CI

- **ADR-0014:** Section 4 has no Phase 9 benchmark row, so no new dedicated
  benchmark session is required (OQ10 (a)).
- **4-platform CI verification:** GitHub Actions CI run `48007511180` at
  `5f08977` passed **15/15 jobs**, including `test (ubuntu-latest)`,
  `test (ubuntu-24.04-arm)`, `test (macos-latest)`, `test (windows-latest)`,
  `test (overflow checks off, as release ships)`, `rustfmt + clippy`,
  `cargo doc (-D warnings)`, `cargo-deny`, `tools/oracle`, `tools/pinmove`,
  `FLINT differential`, `mixsolver speed gate`, `benchmark ratios against Go`,
  `constant time`, and `fuzz smoke`.

## 6. Carried to later phases

- **Phase 10 (SPV):** `--spv` mode, `purse-p2p`, `purse-spv`, and `spvLoop`
  wiring.
- **Phase 11 (Mixing):** `--mixing` / `--mixchange`, `mixedSplit`, mixed
  `ticketbuyer` path, `mixaccount`/`mixoutput` JSON-RPC handlers, and
  in-process `purse-mixsolver` integration.
- **Phase 12 (gRPC & Decrediton):** gRPC server listeners (including VSP and
  voting RPCs), Decrediton launcher integration, and ADR-0005 item 10
  `dcrwallet` compatibility alias addendum.
- **Phase 13 (Hardening & 1.0):** `cmd/treasurykey` and `cmd/repaircfilters`
  subtools in `crates/purse-tools`, plus multi-month paired mainnet soak.
