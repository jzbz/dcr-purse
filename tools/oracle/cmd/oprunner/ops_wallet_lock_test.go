// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"context"
	"errors"
	mrand "math/rand/v2"
	"testing"

	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
)

// wallet.open's options reach the wallet, the recording backend answers
// as purse-wallet's ScriptedBackend does with nothing scripted, and
// wallet.unlock's record is the info lines Unlock logged.
func TestWalletOpenOptionsAndLockOps(t *testing.T) {
	res, _, _, err := runOps(t, `[
	  {"op": "store.extend_main_chain", "count": 2},
	  {"op": "wallet.open", "gap_limit": 7, "relay_fee": 12345, "allow_high_fees": true,
	   "account_gap_limit": 3, "watch_last": 9, "backend": "recording"},
	  {"op": "wallet.relay_fee"},
	  {"op": "wallet.allows_high_fees"},
	  {"op": "wallet.gap_limit"},
	  {"op": "wallet.initial_height"},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.unlock", "pass": "private"},
	  {"op": "wallet.unlock", "pass": "wrong"},
	  {"op": "wallet.locked"},
	  {"op": "wallet.network_backend"},
	  {"op": "wallet.close"},
	  {"op": "wallet.open"},
	  {"op": "wallet.network_backend"},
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
	want := map[int]string{
		2:  `12345`,
		3:  `true`,
		4:  `7`,
		5:  `2`,
		6:  `["The wallet has been unlocked without a time limit"]`,
		7:  `[]`,
		9:  `true`,
		10: `"recording"`,
	}
	for i, w := range want {
		if got := enc(i); got != w {
			t.Errorf("op %d (%s): got %s, want %s", i, res.Results[i].Op, got, w)
		}
	}
	if res.Results[8].Err == nil {
		t.Fatal("a wrong passphrase on an unlocked wallet must fail")
	}
	// No backend: NetworkBackend's NoPeers error.
	if e, _ := res.Results[13].Err.(map[string]any); e == nil || e["kind"] != "NoPeers" || e["text"] != "wallet.NetworkBackend: Decred network is unreachable" {
		t.Fatalf("network_backend without a backend: %+v", res.Results[13])
	}
	for _, bad := range []string{
		`[{"op": "wallet.open", "backend": "spv"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open", "relay_fee": "x"}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.open"}, {"op": "wallet.unlock", "pass": "private", "timeout": 1}, {"op": "wallet.close"}]`,
		`[{"op": "wallet.unlock", "pass": "private"}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}

func TestRecordingBackend(t *testing.T) {
	b := &recordingBackend{}
	ctx := context.Background()
	for _, err := range []error{
		func() error { _, err := b.Blocks(ctx, nil); return err }(),
		func() error { _, err := b.CFiltersV2(ctx, nil); return err }(),
		b.PublishMixMessages(ctx),
		b.Rescan(ctx, nil, nil),
	} {
		if err == nil {
			t.Fatal("an unscripted method answered")
		}
	}
	if _, err := b.Blocks(ctx, nil); err.Error() != "scriptedBackend.Blocks: not scripted" {
		t.Fatalf("Blocks: %v", err)
	}
	if d, err := b.StakeDifficulty(ctx); d != 0 || err != nil {
		t.Fatalf("StakeDifficulty: %v %v", d, err)
	}
	if synced, h := b.Synced(ctx); synced || h != 0 {
		t.Fatalf("Synced: %v %d", synced, h)
	}
	tx1, tx2 := wire.NewMsgTx(), wire.NewMsgTx()
	tx2.Version = 3
	if err := b.PublishTransactions(ctx, tx1); err != nil {
		t.Fatal(err)
	}
	if err := b.PublishTransactions(ctx, tx2, tx1); err != nil {
		t.Fatal(err)
	}
	if len(b.published) != 2 || len(b.published[1]) != 2 || b.published[1][0].Version != 3 {
		t.Fatalf("published: %v", b.published)
	}
	addr, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(make([]byte, 20), chaincfg.SimNetParams())
	if err != nil {
		t.Fatal(err)
	}
	op := wire.OutPoint{Hash: chainhash.Hash{1}, Index: 2, Tree: 1}
	if err := b.LoadTxFilter(ctx, true, []stdaddr.Address{addr}, []wire.OutPoint{op}); err != nil {
		t.Fatal(err)
	}
	if len(b.loads) != 1 || !b.loads[0].reload || b.loads[0].addrs[0] != addr.String() || b.loads[0].outpoints[0] != op {
		t.Fatalf("loads: %+v", b.loads)
	}
	// A cancelled context: every method but Synced and WrapContext
	// returns its error and records nothing, as purse-wallet's
	// ScriptedBackend does.
	cctx, cancel := context.WithCancel(ctx)
	cancel()
	for name, err := range map[string]error{
		"Blocks":              func() error { _, err := b.Blocks(cctx, nil); return err }(),
		"CFiltersV2":          func() error { _, err := b.CFiltersV2(cctx, nil); return err }(),
		"PublishTransactions": b.PublishTransactions(cctx, tx1),
		"PublishMixMessages":  b.PublishMixMessages(cctx),
		"LoadTxFilter":        b.LoadTxFilter(cctx, false, nil, nil),
		"Rescan":              b.Rescan(cctx, nil, nil),
		"StakeDifficulty":     func() error { _, err := b.StakeDifficulty(cctx); return err }(),
	} {
		if !errors.Is(err, context.Canceled) || err.Error() != "context canceled" {
			t.Errorf("%s with a cancelled context: %v", name, err)
		}
	}
	if len(b.published) != 2 || len(b.loads) != 1 {
		t.Fatal("a call with a cancelled context was recorded")
	}
}

// The coins-to-atoms conversion of wallet.locked_outpoints round-trips
// every amount of magnitude up to dcrutil.MaxAmount (the ADR-0002
// addendum of 2026-11-29 shows why): sampled at both ends of that range,
// their negatives, and at random within it. It is not exact for every
// amount below 2^53: 3355522459647913 comes back one atom high.
func TestLockedOutpointAmountRoundTrip(t *testing.T) {
	check := func(a int64) {
		v, err := lockedOutpointValue(dcrutil.Amount(a).ToCoin(), "", 0, 0)
		if err != nil {
			t.Fatal(err)
		}
		if got := v["amount"].(int64); got != a {
			t.Fatalf("%d atoms came back as %d", a, got)
		}
	}
	for a := int64(0); a < 200000; a++ {
		check(a)
		check(-a)
		check(dcrutil.MaxAmount - a)
		check(-(dcrutil.MaxAmount - a))
	}
	rng := mrand.New(mrand.NewPCG(1, 2))
	for i := 0; i < 1000000; i++ {
		check(rng.Int64N(dcrutil.MaxAmount + 1))
	}
	v, err := lockedOutpointValue(dcrutil.Amount(3355522459647913).ToCoin(), "", 0, 0)
	if err != nil {
		t.Fatal(err)
	}
	if got := v["amount"].(int64); got != 3355522459647914 {
		t.Fatalf("3355522459647913 atoms came back as %d; the bound recorded is wrong", got)
	}
}
