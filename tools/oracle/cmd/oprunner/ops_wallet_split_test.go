// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"go/scanner"
	"go/token"
	"os"
	"strings"
	"testing"
)

// The individual split operation: a signed split's record carries count
// outputs of the per-ticket amount, then change, one publish and the
// change address's filter load, and the selection draws; with
// ticket_price the per-ticket amount is the price plus purchaseTickets'
// ticket fee; with dont_sign_tx nothing is published and the inputs leave
// the lock set; a locked wallet refuses to sign; a queued publish failure
// fails the split after its record; without a backend a signed split
// answers NoPeers after recording; malformed arguments are script faults.
func TestWalletIndividualSplitOp(t *testing.T) {
	const key = `"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"`
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "f1",
	   "inputs": [{"prev": {"tx": "3535353535353535353535353535353535353535353535353535353535353535", "index": 0}, "value": 900000000}],
	   "outputs": [{"value": 500000000, "pay": {"acct": 0, "branch": 0, "index": 0}},
	               {"value": 300000000, "pay": {"acct": 0, "branch": 0, "index": 1}},
	               {"value": 50000000, "pay": {"acct": 0, "branch": 0, "index": 2}}]},
	  {"op": "store.insert_mined_tx", "tx": "f1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "f1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "f1", "index": 1, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "f1", "index": 2, "account": 0, "block": "b1"},
	  {"op": "store.extend_main_chain", "label": "b2"},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.individual_split", "count": 2, "source_account": 0, "minconf": 1, "needed": 1000000, "rand": `+key+`},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.individual_split", "count": 3, "source_account": 0, "minconf": 1, "needed": 20000000, "rand": `+key+`, "label": "s1"},
	  {"op": "wallet.individual_split", "count": 2, "source_account": 0, "minconf": 1, "ticket_price": 1000000, "dont_sign_tx": true, "label": "s2"},
	  {"op": "wallet.branch_next_indexes", "account": 0},
	  {"op": "wallet.locked_outpoints", "account": "*"},
	  {"op": "wallet.backend_fail_publish", "kind": "Protocol", "text": "refused"},
	  {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 1000000, "label": "s3"},
	  {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 900000000000},
	  {"op": "wallet.close"},
	  {"op": "wallet.open", "relay_fee": 10000},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 1000000},
	  {"op": "wallet.close"}]`)
	if err != nil {
		t.Fatal(err)
	}
	enc := func(i int) string {
		v := res.Results[i].OK
		if res.Results[i].Err != nil {
			v = res.Results[i].Err
		}
		b, err := marshalCanonical(v)
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	if res.Results[9].Err == nil || !strings.Contains(enc(9), `"kind":"Locked"`) ||
		!strings.Contains(enc(9), "individualSplit") {
		t.Fatalf("a locked wallet: %s", enc(9))
	}
	s1 := res.Results[11]
	if s1.Err != nil || s1.Drawn == 0 {
		t.Fatalf("the signed split: %s (drawn %d)", enc(11), s1.Drawn)
	}
	m := s1.OK.(map[string]any)
	if pub := m["published"].([]any); len(pub) != 1 {
		t.Fatalf("one publish: %s", enc(11))
	}
	if loads := m["loads"].([]any); len(loads) != 1 {
		t.Fatalf("the change address's load: %s", enc(11))
	}
	if ix := m["outindexes"].([]any); len(ix) != 3 || ix[2] != 2 || m["needed"] != int64(20000000) {
		t.Fatalf("the split outputs: %s", enc(11))
	}
	s2 := res.Results[12]
	if s2.Err != nil {
		t.Fatalf("the unsigned split: %s", enc(12))
	}
	m = s2.OK.(map[string]any)
	// The fee of a solo ticket's 298 estimated bytes at 10000 atoms/kB.
	if m["needed"] != int64(1002980) || len(m["published"].([]any)) != 0 || len(m["loads"].([]any)) != 0 {
		t.Fatalf("the unsigned split's amount and backend records: %s", enc(12))
	}
	// The unsigned split's inputs left the lock set as authorTx returned.
	if res.Results[14].Err != nil || enc(14) != "[]" {
		t.Fatalf("the lock set after the unsigned split: %s", enc(14))
	}
	if res.Results[16].Err == nil || !strings.Contains(enc(16), "protocol violation: refused") ||
		!strings.Contains(enc(16), "individualSplit") {
		t.Fatalf("the refused publish: %s", enc(16))
	}
	if res.Results[17].Err == nil || !strings.Contains(enc(17), "insufficient balance") {
		t.Fatalf("an insufficient balance: %s", enc(17))
	}
	if res.Results[21].Err == nil || !strings.Contains(enc(21), `"kind":"NoPeers"`) {
		t.Fatalf("no backend: %s", enc(21))
	}
	for _, bad := range []string{
		`[{"op": "wallet.open"}, {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 1, "ticket_price": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 1, "rand": "07"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.individual_split", "count": 1, "source_account": 0, "minconf": 1, "needed": 1, "extra": 1}, {"op": "wallet.close"}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}

// TestWalletUnsignedSplitChange is QK-0272 in Go alone: the change of a
// split authored with dont_sign_tx, paid to an account whose internal
// branch has issued nothing, has no address row after the authoring, nor
// after the caller signed the transaction and the wallet published and
// recorded it, so the wallet holds none of it; the same transaction
// credits it once the row exists.
func TestWalletUnsignedSplitChange(t *testing.T) {
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.unlock", "pass": "private"},
	  {"op": "mgr.new_account", "name": "second"},
	  {"op": "mgr.lock"},
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 1, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "f1",
	   "inputs": [{"prev": {"tx": "3636363636363636363636363636363636363636363636363636363636363636", "index": 0}, "value": 100010000}],
	   "outputs": [{"value": 100000000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
	  {"op": "store.insert_mined_tx", "tx": "f1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "f1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.individual_split", "count": 1, "source_account": 0, "change_account": 1, "minconf": 1, "needed": 10000000, "dont_sign_tx": true, "label": "u"},
	  {"op": "wallet.known_address", "addr": {"acct": 1, "branch": 1, "index": 0}},
	  {"op": "wallet.sign_transaction", "tx": "u", "label": "s"},
	  {"op": "wallet.publish_transaction", "tx": "s"},
	  {"op": "wallet.known_address", "addr": {"acct": 1, "branch": 1, "index": 0}},
	  {"op": "wallet.close"},
	  {"op": "store.account_balances", "minconf": 0},
	  {"op": "mgr.sync_account_to_addr_index", "account": 1, "index": 0, "branch": 1},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.add_transaction", "tx": "s"},
	  {"op": "wallet.close"},
	  {"op": "store.account_balances", "minconf": 0}]`)
	if err != nil {
		t.Fatal(err)
	}
	enc := func(i int) string {
		v := res.Results[i].OK
		if res.Results[i].Err != nil {
			v = res.Results[i].Err
		}
		b, err := marshalCanonical(v)
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	for _, i := range []int{10, 12, 13, 19} {
		if res.Results[i].Err != nil {
			t.Fatalf("operation %d: %s", i, enc(i))
		}
	}
	for _, i := range []int{11, 14} {
		if res.Results[i].Err == nil || !strings.Contains(enc(i), `"kind":"NotExist"`) {
			t.Fatalf("the change child's row, operation %d: %s", i, enc(i))
		}
	}
	// 1 DCR less the split output and the fee of 2530 atoms.
	const change = "89997470"
	if strings.Contains(enc(16), change) {
		t.Fatalf("the change credited without its row: %s", enc(16))
	}
	if !strings.Contains(enc(21), change) {
		t.Fatalf("the change not credited with its row: %s", enc(21))
	}
}

// neededPerTicketTokens returns the Go tokens of file, comments dropped,
// from the stake submission script size constant through the statement
// that sums the ticket fee and the ticket price.
func neededPerTicketTokens(t *testing.T, file string) []string {
	t.Helper()
	src, err := os.ReadFile(file)
	if err != nil {
		t.Fatal(err)
	}
	var s scanner.Scanner
	s.Init(token.NewFileSet().AddFile(file, -1, len(src)), src, nil, 0)
	var toks []string
	for {
		_, tok, lit := s.Scan()
		if tok == token.EOF {
			break
		}
		if tok == token.SEMICOLON || tok.IsOperator() || lit == "" {
			lit = tok.String()
		}
		toks = append(toks, lit)
	}
	joined := " " + strings.Join(toks, " ") + " "
	const first = " const stakeSubmissionPkScriptSize "
	const last = " neededPerTicket = ticketFee + ticketPrice "
	from, to := strings.Index(joined, first), strings.Index(joined, last)
	if from < 0 || to < from || strings.Count(joined, first) != 1 || strings.Count(joined, last) != 1 {
		t.Fatalf("%s: the per-ticket amount's statements were not found once", file)
	}
	return strings.Fields(joined[from : to+len(last)])
}

// The helper Wallet.NeededPerTicket repeats statements that are inline in
// purchaseTickets and so cannot be called: they must stay token for token
// the copy's, which TestCopiesAreVerbatim holds to the pin.
func TestNeededPerTicketRepeatsPurchaseTickets(t *testing.T) {
	want := neededPerTicketTokens(t, "internal/wallet/createtx.go")
	got := neededPerTicketTokens(t, "internal/wallet/purse_helpers.go")
	if len(want) < 60 || strings.Join(got, " ") != strings.Join(want, " ") {
		t.Fatalf("the helper's statements differ from purchaseTickets':\n%s\n%s",
			strings.Join(got, " "), strings.Join(want, " "))
	}
}
