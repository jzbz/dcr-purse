// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"strings"
	"testing"
)

// The multisig and consolidation operations: a multisig send's record
// carries the transaction, the P2SH address, the script, Go's unset change
// fields, one publish and the P2SH address's filter load, and the selection
// and the script's seal draw; the multisig output is fetched and redeemed
// through prepare_redeem and sign_transaction; a queued filter-load
// failure fails the next multisig send after its publish, rolling its
// change row back (QK-0793); a consolidation spends the account's outputs
// in key order and draws nothing; without a backend the paths answer
// NoPeers; malformed arguments are script faults.
func TestWalletMultisigOps(t *testing.T) {
	const key = `"0909090909090909090909090909090909090909090909090909090909090909"`
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "m1",
	   "inputs": [{"prev": {"tx": "3333333333333333333333333333333333333333333333333333333333333333", "index": 0}, "value": 900000000}],
	   "outputs": [{"value": 500000000, "pay": {"acct": 0, "branch": 0, "index": 0}},
	               {"value": 300000000, "pay": {"acct": 0, "branch": 0, "index": 1}},
	               {"value": 50000000, "pay": {"acct": 0, "branch": 0, "index": 2}}]},
	  {"op": "store.insert_mined_tx", "tx": "m1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 1, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 2, "account": 0, "block": "b1"},
	  {"op": "store.extend_main_chain", "label": "b2"},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.create_multisig_tx", "account": 0, "amount": 100000000,
	   "pubkeys": [{"acct": 0, "branch": 0, "index": 3}, {"acct": 0, "branch": 0, "index": 4}], "nrequired": 1,
	   "minconf": 1, "rand": `+key+`, "label": "ms"},
	  {"op": "wallet.backend_fail_filter_load", "kind": "Protocol", "text": "refused"},
	  {"op": "wallet.branch_next_indexes", "account": 0},
	  {"op": "wallet.create_multisig_tx", "account": 0, "amount": 100000000,
	   "pubkeys": [{"acct": 0, "branch": 0, "index": 3}], "nrequired": 1, "minconf": 1, "rand": `+key+`},
	  {"op": "wallet.branch_next_indexes", "account": 0},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 1}},
	  {"op": "wallet.backend_filter_loads"},
	  {"op": "wallet.fetch_p2sh_multisig_output", "outpoint": {"tx": "ms", "index": 0}},
	  {"op": "wallet.consolidate", "inputs": 10, "account": 0, "rand": `+key+`},
	  {"op": "wallet.consolidate", "inputs": 10, "account": 0, "address": {"acct": 0, "branch": 0, "index": 0}},
	  {"op": "wallet.close"},
	  {"op": "tx.build", "label": "rd", "inputs": [{"prev": {"tx": "ms", "index": 0}, "value": 100000000}], "outputs": []},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.prepare_redeem_multisig_out_tx_output", "tx": "rd", "amount": 100000000,
	   "pay": {"acct": 0, "branch": 0, "index": 2}, "label": "rd2"},
	  {"op": "wallet.prepare_redeem_multisig_out_tx_output", "tx": "rd", "amount": 1000, "script": "51"},
	  {"op": "wallet.close"},
	  {"op": "wallet.open"},
	  {"op": "wallet.create_multisig_tx", "account": 0, "amount": 1, "pubkeys": [], "nrequired": 1, "minconf": 1},
	  {"op": "wallet.consolidate", "inputs": 1, "account": 0},
	  {"op": "wallet.backend_fail_filter_load", "text": "x"},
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
	ms := res.Results[10]
	if ms.Err != nil || ms.Drawn == 0 {
		t.Fatalf("the multisig send: %s (drawn %d)", enc(10), ms.Drawn)
	}
	m := ms.OK.(map[string]any)
	if pub := m["published"].([]any); len(pub) != 1 {
		t.Fatalf("one publish: %s", enc(10))
	}
	if loads := m["loads"].([]any); len(loads) != 1 || !strings.Contains(enc(10), `"addrs":["S`) {
		t.Fatalf("the P2SH address's load: %s", enc(10))
	}
	if m["changeaddr"] != nil || m["changeindex"] != -1 || m["fee"] != int64(0) {
		t.Fatalf("Go's unset change fields: %s", enc(10))
	}
	if res.Results[13].Err == nil || !strings.Contains(enc(13), "protocol violation: refused") {
		t.Fatalf("the queued filter-load failure: %s", enc(13))
	}
	if enc(12) == enc(14) {
		t.Fatalf("the change cursor advanced: %s, %s", enc(12), enc(14))
	}
	if res.Results[15].Err == nil || !strings.Contains(enc(15), `"kind":"NotExist"`) {
		t.Fatalf("the change row rolled back (QK-0793): %s", enc(15))
	}
	if loads := res.Results[16].OK.([]any); len(loads) != 2 {
		t.Fatalf("both multisig loads reported, the failed one included: %s", enc(16))
	}
	if res.Results[17].Err != nil || !strings.Contains(enc(17), `"m":1`) || !strings.Contains(enc(17), `"n":2`) ||
		!strings.Contains(enc(17), `"redeemer":null`) {
		t.Fatalf("fetch: %s", enc(17))
	}
	if res.Results[18].Err != nil || res.Results[18].Drawn != 0 {
		t.Fatalf("consolidate: %s (drawn %d)", enc(18), res.Results[18].Drawn)
	}
	if res.Results[19].Err == nil || !strings.Contains(enc(19), "too few outputs") {
		t.Fatalf("consolidate after the first: %s", enc(19))
	}
	if res.Results[23].Err != nil || !strings.Contains(enc(23), `"tx":`) {
		t.Fatalf("prepare_redeem: %s", enc(23))
	}
	if res.Results[24].Err == nil || !strings.Contains(enc(24), "is above output value") {
		t.Fatalf("prepare_redeem's fee check: %s", enc(24))
	}
	for _, i := range []int{27, 28, 29} {
		if res.Results[i].Err == nil || !strings.Contains(enc(i), `"kind":"NoPeers"`) {
			t.Fatalf("no backend: %d %s", i, enc(i))
		}
	}
	for _, bad := range []string{
		`[{"op": "wallet.open"}, {"op": "wallet.create_multisig_tx", "account": 0, "amount": 1, "pubkeys": [], "nrequired": 200, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.create_multisig_tx", "account": 0, "amount": 1, "pubkeys": ["zz"], "nrequired": 1, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.create_multisig_tx", "account": 0, "amount": 1, "pubkeys": [{"acct": 0}], "nrequired": 1, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.consolidate", "inputs": 1, "account": 0, "rand": "07"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.prepare_redeem_multisig_out_tx_output", "tx": "nope", "amount": 1, "script": "51"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open", "backend": "recording"}, {"op": "wallet.backend_fail_filter_load", "kind": "Nope", "text": "x"}, {"op": "wallet.close"}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}

// TestWalletMultisigUnrecordableScript is QK-0807 in Go alone: a send to
// a 0-of-2 script, which MultiSigScriptV0 builds, is published and its
// filter loaded, then insertMultisigOutIntoTxMgr fails with no fault
// queued (AddMultisigOut refuses the script), and the rollback removes the
// imported script and the change child's row this call wrote.
func TestWalletMultisigUnrecordableScript(t *testing.T) {
	const g2 = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5"
	const g3 = "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9"
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "m1",
	   "inputs": [{"prev": {"tx": "3434343434343434343434343434343434343434343434343434343434343434", "index": 0}, "value": 900000000}],
	   "outputs": [{"value": 500000000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
	  {"op": "store.insert_mined_tx", "tx": "m1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "store.extend_main_chain", "label": "b2"},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.create_multisig_tx", "account": 0, "amount": 100000000,
	   "pubkeys": ["`+g2+`", "`+g3+`"], "nrequired": 0, "minconf": 1},
	  {"op": "wallet.backend_published"},
	  {"op": "wallet.backend_filter_loads"},
	  {"op": "wallet.known_address", "addr": {"p2sh": "0021`+g2+`21`+g3+`52ae"}},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 0}},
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
	if res.Results[8].Err == nil || !strings.Contains(enc(8), `"kind":"IO"`) ||
		!strings.Contains(enc(8), "invalid m-of-n multisig script") {
		t.Fatalf("the multisig row refused: %s", enc(8))
	}
	if pub := res.Results[9].OK.([]any); len(pub) != 1 {
		t.Fatalf("published before the failure: %s", enc(9))
	}
	if loads := res.Results[10].OK.([]any); len(loads) != 1 {
		t.Fatalf("the P2SH address's filter loaded: %s", enc(10))
	}
	for _, i := range []int{11, 12} {
		if res.Results[i].Err == nil || !strings.Contains(enc(i), `"kind":"NotExist"`) {
			t.Fatalf("rolled back: %d %s", i, enc(i))
		}
	}
}
