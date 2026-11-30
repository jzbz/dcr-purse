// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"context"
	"encoding/json"
	"testing"

	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
)

// wallet.backend_filter_loads reports each LoadTxFilter call once, sorted,
// whichever call made it: the calls since the previous report, then none,
// then only the newer ones.
func TestBackendFilterLoadsReportsEachCallOnce(t *testing.T) {
	params := chaincfg.SimNetParams()
	addr := func(b byte) stdaddr.Address {
		h := make([]byte, 20)
		h[0] = b
		a, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(h, params)
		if err != nil {
			t.Fatal(err)
		}
		return a
	}
	b := &recordingBackend{}
	ctx := context.Background()
	enc := func(v []any) string {
		j, err := json.Marshal(v)
		if err != nil {
			t.Fatal(err)
		}
		return string(j)
	}
	if got := enc(b.takeLoads()); got != "[]" {
		t.Fatalf("no calls: %s", got)
	}
	x, y := addr(1), addr(2)
	if x.String() > y.String() {
		x, y = y, x
	}
	if err := b.LoadTxFilter(ctx, true, []stdaddr.Address{x}, nil); err != nil {
		t.Fatal(err)
	}
	if err := b.LoadTxFilter(ctx, false, []stdaddr.Address{y}, nil); err != nil {
		t.Fatal(err)
	}
	if err := b.LoadTxFilter(ctx, false, []stdaddr.Address{x}, nil); err != nil {
		t.Fatal(err)
	}
	want := `[{"addrs":["` + x.String() + `"],"outpoints":[],"reload":false},` +
		`{"addrs":["` + y.String() + `"],"outpoints":[],"reload":false},` +
		`{"addrs":["` + x.String() + `"],"outpoints":[],"reload":true}]`
	if got := enc(b.takeLoads()); got != want {
		t.Fatalf("first report:\n got %s\nwant %s", got, want)
	}
	if got := enc(b.takeLoads()); got != "[]" {
		t.Fatalf("second report: %s", got)
	}
	if err := b.LoadTxFilter(ctx, false, nil, nil); err != nil {
		t.Fatal(err)
	}
	if got := enc(b.takeLoads()); got != `[{"addrs":[],"outpoints":[],"reload":false}]` {
		t.Fatalf("third report: %s", got)
	}
	if len(b.loads) != 4 || b.reported != 4 {
		t.Fatalf("loads %d, reported %d", len(b.loads), b.reported)
	}
}
