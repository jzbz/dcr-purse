// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import "testing"

// wallet.add_transaction records the transaction unmined, removes its
// inputs from the lock set, returns the recording backend's calls of the
// call (the outpoints of its credits), runs again on a repeat, ends with
// nothing for a transaction recorded mined, and returns the empty list
// with no backend; a missing or unknown label is a script fault.
func TestWalletAddTransaction(t *testing.T) {
	const foreign = `"1111111111111111111111111111111111111111111111111111111111111111"`
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "store.update_processed_txs_block_marker", "block": "b1"},
	  {"op": "tx.build", "label": "m1",
	   "inputs": [{"prev": {"tx": "2222222222222222222222222222222222222222222222222222222222222222", "index": 0}, "value": 9000}],
	   "outputs": [{"value": 1000, "pay": {"acct": 0, "branch": 0, "index": 0}}]},
	  {"op": "store.insert_mined_tx", "tx": "m1", "block": "b1"},
	  {"op": "tx.build", "label": "u1",
	   "inputs": [{"prev": {"tx": `+foreign+`, "index": 0}, "value": 90000}],
	   "outputs": [{"value": 1000, "pay": {"acct": 0, "branch": 0, "index": 2}},
	               {"value": 2000, "script": "76a914abababababababababababababababababababab88ac"}]},
	  {"op": "wallet.open", "backend": "recording"},
	  {"op": "wallet.lock_outpoint", "outpoint": {"tx": `+foreign+`, "index": 0}},
	  {"op": "wallet.add_transaction", "tx": "u1"},
	  {"op": "wallet.locked_outpoint", "outpoint": {"tx": `+foreign+`, "index": 0}},
	  {"op": "wallet.add_transaction", "tx": "u1"},
	  {"op": "wallet.add_transaction", "tx": "m1"},
	  {"op": "wallet.close"},
	  {"op": "wallet.open"},
	  {"op": "wallet.add_transaction", "tx": "u1"},
	  {"op": "wallet.close"},
	  {"op": "store.exists_tx_mined_or_unmined", "tx": "u1"}]`)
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
	// The outpoint loads of a record: watchHDAddrs' address loads differ
	// between a first record and a repeat (the second watches from where
	// the first left off).
	outpointLoads := func(i int) []any {
		if res.Results[i].Err != nil {
			t.Fatalf("add_transaction %d: %+v", i, res.Results[i])
		}
		var out []any
		for _, l := range res.Results[i].OK.([]any) {
			if ops := l.(map[string]any)["outpoints"].([]any); len(ops) > 0 {
				out = append(out, ops...)
			}
		}
		return out
	}
	if got := outpointLoads(8); len(got) != 1 {
		t.Fatalf("one credit, one outpoint loaded: %s", enc(8))
	}
	if enc(9) != `false` {
		t.Fatalf("the input leaves the lock set: %s", enc(9))
	}
	if got := outpointLoads(10); len(got) != 1 {
		t.Fatalf("a repeat runs the path again: %s", enc(10))
	}
	if res.Results[11].Err != nil || enc(11) != `[]` {
		t.Fatalf("a mined transaction: %+v", res.Results[11])
	}
	if res.Results[14].Err != nil || enc(14) != `[]` {
		t.Fatalf("no backend: %+v", res.Results[14])
	}
	if enc(16) != `{"mined":false,"unmined":true}` {
		t.Fatalf("recorded unmined: %s", enc(16))
	}
	for _, bad := range []string{
		`[{"op": "wallet.open"}, {"op": "wallet.add_transaction", "tx": "nope"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.add_transaction"}, {"op": "wallet.close"}]`,
		`[{"op": "tx.build", "label": "x", "outputs": [{"value": 1, "script": "51"}]},
		  {"op": "wallet.open"}, {"op": "wallet.add_transaction", "tx": "x", "block": "tip"}, {"op": "wallet.close"}]`,
		`[{"op": "tx.build", "label": "x", "outputs": [{"value": 1, "script": "51"}]},
		  {"op": "wallet.add_transaction", "tx": "x"}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}
