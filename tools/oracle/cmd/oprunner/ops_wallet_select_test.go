// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import "testing"

// wallet.select_inputs and wallet.reserve_outputs_for_amount restart the
// stream under their rand key (the same key gives the same record, drawn
// included), continue it without one, leave what they reserve locked, and
// report an amount out of reach as Go's InsufficientBalance.
func TestWalletSelectOps(t *testing.T) {
	const key = `"5e1ec7a25e1ec7a25e1ec7a25e1ec7a25e1ec7a25e1ec7a25e1ec7a25e1ec7a2"`
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "t1",
	   "inputs": [{"prev": {"tx": "1111111111111111111111111111111111111111111111111111111111111111", "index": 0}, "value": 90000}],
	   "outputs": [{"value": 1000, "pay": {"acct": 0, "branch": 0, "index": 0}},
	               {"value": 2000, "pay": {"acct": 0, "branch": 0, "index": 1}},
	               {"value": 3000, "pay": {"acct": 0, "branch": 0, "index": 2}},
	               {"value": 4000, "pay": {"acct": 0, "branch": 0, "index": 3}}]},
	  {"op": "store.insert_mined_tx", "tx": "t1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "t1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "t1", "index": 1, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "t1", "index": 2, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "t1", "index": 3, "account": 0, "block": "b1"},
	  {"op": "store.extend_main_chain", "count": 2},
	  {"op": "wallet.open"},
	  {"op": "wallet.select_inputs", "target": 4500, "account": 0, "minconf": 1, "rand": `+key+`},
	  {"op": "wallet.select_inputs", "target": 4500, "account": 0, "minconf": 1, "rand": `+key+`},
	  {"op": "wallet.select_inputs", "target": 4500, "account": 0, "minconf": 1},
	  {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 10000, "minconf": 1, "rand": `+key+`},
	  {"op": "wallet.locked_outpoint", "outpoint": {"tx": "t1", "index": 2}},
	  {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 1, "minconf": 1, "rand": `+key+`},
	  {"op": "wallet.close"}]`)
	if err != nil {
		t.Fatal(err)
	}
	enc := func(i int) string {
		b, err := marshalCanonical(res.Results[i].OK)
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	a, b := res.Results[10], res.Results[11]
	if a.Err != nil || a.Drawn == 0 || a.Drawn != b.Drawn || enc(10) != enc(11) {
		t.Fatalf("the same key: %+v and %+v", a, b)
	}
	if res.Results[12].Err != nil || res.Results[12].Drawn == 0 {
		t.Fatalf("a selection continuing the stream: %+v", res.Results[12])
	}
	// Every output is needed for 10000, so every output is reserved.
	got := res.Results[13].OK.(map[string]any)["inputs~r"].([]any)
	if res.Results[13].Err != nil || len(got) != 4 {
		t.Fatalf("reserve of every output: %+v", res.Results[13])
	}
	if enc(14) != `true` {
		t.Fatalf("a reserved output is locked: %s", enc(14))
	}
	if e, _ := res.Results[15].Err.(map[string]any); e == nil || e["kind"] != "InsufficientBalance" || e["text"] != "insufficient balance" {
		t.Fatalf("every output locked: %+v", res.Results[15])
	}
	for _, bad := range []string{
		`[{"op": "wallet.open"}, {"op": "wallet.select_inputs", "target": 1, "account": 0, "minconf": 1, "rand": "00"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.reserve_outputs_for_amount", "account": 0, "amount": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.select_inputs", "target": 1, "account": 0, "minconf": 1, "ignore": []}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.select_inputs", "target": 1, "account": 0, "minconf": 1}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}
