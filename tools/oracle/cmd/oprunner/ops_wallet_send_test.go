// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"strings"
	"testing"
)

// The send operations: a send's record carries its hash, the published
// transaction and the filter loads; a queued failure fails the next
// publish, which wallet.backend_published still reports and after which
// the transaction is abandoned; the same key draws the same transaction;
// new_unsigned_transaction with a script change source pays the script;
// abandon and set_published reach the store; without a backend the
// publishing operations answer NoPeers; malformed arguments are script
// faults.
func TestWalletSendOps(t *testing.T) {
	const key = `"0707070707070707070707070707070707070707070707070707070707070707"`
	const foreign = `"76a914abababababababababababababababababababab88ac"`
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 4, "branch": 0},
	  {"op": "store.extend_main_chain", "label": "b1"},
	  {"op": "tx.build", "label": "m1",
	   "inputs": [{"prev": {"tx": "2222222222222222222222222222222222222222222222222222222222222222", "index": 0}, "value": 90000000}],
	   "outputs": [{"value": 50000000, "pay": {"acct": 0, "branch": 0, "index": 0}},
	               {"value": 30000000, "pay": {"acct": 0, "branch": 0, "index": 1}}]},
	  {"op": "store.insert_mined_tx", "tx": "m1", "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 0, "account": 0, "block": "b1"},
	  {"op": "store.add_credit", "tx": "m1", "index": 1, "account": 0, "block": "b1"},
	  {"op": "store.extend_main_chain", "label": "b2"},
	  {"op": "store.update_processed_txs_block_marker", "block": "b2"},
	  {"op": "wallet.open", "backend": "recording", "relay_fee": 10000},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.new_unsigned_transaction", "outputs": [{"value": 1000000, "script": `+foreign+`}],
	   "relay_fee": 10000, "account": 0, "minconf": 1, "change": "script", "change_script": `+foreign+`, "rand": `+key+`},
	  {"op": "wallet.new_unsigned_transaction", "outputs": [{"value": 1000000, "script": `+foreign+`}],
	   "relay_fee": 10000, "account": 0, "minconf": 1, "change": "script", "change_script": `+foreign+`, "rand": `+key+`},
	  {"op": "wallet.send_outputs", "outputs": [{"value": 1000000, "script": `+foreign+`}],
	   "account": 0, "minconf": 1, "rand": `+key+`, "label": "s1"},
	  {"op": "wallet.backend_fail_publish", "kind": "Protocol", "text": "refused"},
	  {"op": "wallet.send_outputs", "outputs": [{"value": 1000000, "script": `+foreign+`}],
	   "account": 0, "minconf": 0, "rand": `+key+`},
	  {"op": "wallet.backend_published"},
	  {"op": "wallet.abandon_transaction", "hash": "s1"},
	  {"op": "wallet.abandon_transaction", "hash": "s1"},
	  {"op": "wallet.set_published", "hash": "s1", "published": false},
	  {"op": "wallet.close"},
	  {"op": "wallet.open"},
	  {"op": "wallet.publish_transaction", "tx": "s1"},
	  {"op": "wallet.backend_published"},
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
	if enc(10) != enc(11) || !strings.Contains(enc(10), `"changeindex":`) {
		t.Fatalf("the same key authors the same transaction: %s, %s", enc(10), enc(11))
	}
	if !strings.Contains(enc(10), strings.Trim(foreign, `"`)) {
		t.Fatalf("the change pays the script: %s", enc(10))
	}
	sent := res.Results[12].OK.(map[string]any)
	if pub := sent["published"].([]any); len(pub) != 1 || len(pub[0].([]any)) != 1 {
		t.Fatalf("one publish of one transaction: %s", enc(12))
	}
	if !strings.Contains(enc(14), "protocol violation: refused") {
		t.Fatalf("the queued failure: %s", enc(14))
	}
	if pub := res.Results[15].OK.([]any); len(pub) != 2 {
		t.Fatalf("both publishes reported, the failed one included: %s", enc(15))
	}
	if res.Results[16].Err != nil {
		t.Fatalf("abandon: %s", enc(16))
	}
	if !strings.Contains(enc(17), "item does not exist") {
		t.Fatalf("abandoned twice: %s", enc(17))
	}
	if res.Results[18].Err != nil {
		t.Fatalf("set_published: %s", enc(18))
	}
	for _, i := range []int{21, 22} {
		if res.Results[i].Err == nil || !strings.Contains(enc(i), `"kind":"NoPeers"`) {
			t.Fatalf("no backend: %d %s", i, enc(i))
		}
	}
	for _, bad := range []string{
		`[{"op": "wallet.open"}, {"op": "wallet.send_outputs", "outputs": [{"value": 1}], "account": 0, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.send_outputs", "outputs": [{"value": 1, "script": "51", "pay": "x"}], "account": 0, "minconf": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.new_unsigned_transaction", "outputs": [], "relay_fee": 0, "account": 0, "minconf": 1, "algo": "best"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.new_unsigned_transaction", "outputs": [], "relay_fee": 0, "account": 0, "minconf": 1, "change": "address"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.new_unsigned_transaction", "outputs": [], "relay_fee": 0, "account": 0, "minconf": 1, "change_script": "51"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.send_outputs", "outputs": [], "account": 0, "minconf": 1, "rand": "07"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open", "backend": "recording"}, {"op": "wallet.backend_fail_publish", "kind": "Nope", "text": "x"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.publish_transaction", "tx": "nope"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.abandon_transaction", "hash": "nope"}, {"op": "wallet.close"}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}

// wallet.known_address with a derived reference: the address
// Wallet.AddressAtIdx returns, its row looked up (a recorded child is
// known, an unrecorded one is NotExist), AddressAtIdx's error the
// operation's result; a derived reference with another key stays a
// script fault.
func TestWalletKnownAddressDerived(t *testing.T) {
	res, _, _, err := runOps(t, `[
	  {"op": "mgr.sync_account_to_addr_index", "account": 0, "index": 2, "branch": 0},
	  {"op": "wallet.open"},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 0, "index": 2}},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 0, "index": 3}},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 1, "index": 0}},
	  {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 2, "index": 0}},
	  {"op": "wallet.known_address", "addr": {"acct": 9, "branch": 0, "index": 0}},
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
	if res.Results[2].Err != nil || !strings.Contains(enc(2), `"child":2`) {
		t.Fatalf("a recorded child is known: %s", enc(2))
	}
	for _, i := range []int{3, 4} {
		if res.Results[i].Err == nil || !strings.Contains(enc(i), `"kind":"NotExist"`) ||
			!strings.Contains(enc(i), "wallet.KnownAddress") {
			t.Fatalf("an unrecorded child: %d %s", i, enc(i))
		}
	}
	if res.Results[5].Err == nil || !strings.Contains(enc(5), `"kind":"Invalid"`) ||
		!strings.Contains(enc(5), "wallet.AddressAtIdx") {
		t.Fatalf("AddressAtIdx's error is the result: %s", enc(5))
	}
	if res.Results[6].Err == nil || !strings.Contains(enc(6), "wallet.AddressAtIdx") {
		t.Fatalf("an account with no buffers: %s", enc(6))
	}
	bad := `[{"op": "wallet.open"}, {"op": "wallet.known_address", "addr": {"acct": 0, "branch": 0, "index": 0, "p2sh": "51"}}, {"op": "wallet.close"}]`
	if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
		t.Fatalf("%s: want a script fault, got %v", bad, err)
	}
}
