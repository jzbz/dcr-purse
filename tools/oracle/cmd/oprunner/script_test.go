// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"decred.org/dcrwallet/v5/errors"
	upstreamudb "decred.org/dcrwallet/v5/wallet/udb"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/udb"
)

// A panic in the runner's own code must end the run as a runner fault,
// never pass for a dcrwallet panic (kind "Panic").
func TestRunnerPanicIsARunnerFault(t *testing.T) {
	err := recovered(func() error {
		var details *udb.TicketDetails
		_ = details.Ticket // the nil dereference the ticket_details handler had
		return nil
	})
	if _, ok := err.(*runnerFault); !ok {
		t.Fatalf("a nil dereference in the runner gave %T %v, want *runnerFault", err, err)
	}
	if !fatal(err) {
		t.Fatal("a runner fault must end the run")
	}
	if v := errorValue(err); v["kind"] == "Panic" {
		t.Fatal("a runner fault encoded with kind Panic")
	}
}

// A panic inside the copied udb, even one that surfaces in a dependency
// udb calls, is dcrwallet behaviour: an operation result of kind "Panic".
func TestUpstreamPanicIsAnOperationResult(t *testing.T) {
	err := recovered(func() error {
		udb.ExtractBlockHeaderHeight(nil) // slices a nil header
		return nil
	})
	p, ok := err.(*panicError)
	if !ok {
		t.Fatalf("a panic inside udb gave %T %v, want *panicError", err, err)
	}
	if fatal(err) || errorValue(err)["kind"] != "Panic" || p.text == "" {
		t.Fatalf("a panic inside udb must be an operation result of kind Panic: %v", errorValue(err))
	}
}

// A panic inside dcrwallet's unmodified packages (the wallet session's
// wallet package and the udb under it) is dcrwallet behaviour too.
func TestUnmodifiedDcrwalletPanicIsAnOperationResult(t *testing.T) {
	err := recovered(func() error {
		var s *upstreamudb.Store
		_, _ = s.TxDetails(nil, nil) // dereferences its nil bucket inside udb
		return nil
	})
	if _, ok := err.(*panicError); !ok {
		t.Fatalf("a panic inside dcrwallet's udb gave %T %v, want *panicError", err, err)
	}
}

// A runner callback that udb runs is runner code: its panic is the
// runner's, though udb frames sit further out.
func TestPanicInRunnerCallbackIsARunnerFault(t *testing.T) {
	err := recovered(func() error {
		return udbCallsBack(func() { panic("callback") })
	})
	if _, ok := err.(*runnerFault); !ok {
		t.Fatalf("a panic in a runner callback gave %T %v, want *runnerFault", err, err)
	}
}

// udbCallsBack runs f the way udb runs a caller's callback, with no copied
// udb frame between the panic and the runner's frame.
func udbCallsBack(f func()) error { f(); return nil }

// Error texts are rendered with the daemon's separator (dcrwallet.go:38).
func TestDaemonSeparator(t *testing.T) {
	if errors.Separator != ":: " {
		t.Fatalf("errors.Separator is %q, want the daemon's \":: \"", errors.Separator)
	}
	err := errors.E(errors.Op("outer"), errors.E(errors.Op("inner"), errors.Invalid, "detail"))
	v := errorValue(err)
	if v["text"] != "outer: invalid operation:: inner: detail" || v["kind"] != "Invalid" {
		t.Fatalf("nested error encoded as %v", v)
	}
}

func TestTolerated(t *testing.T) {
	exist := errors.E(errors.Op("x"), errors.Exist, "already")
	wrapped := resolveErr("op arg", "Entry", exist)
	if !tolerated(exist, []errors.Kind{errors.NotExist, errors.Exist}) {
		t.Fatal("Exist not tolerated")
	}
	if !tolerated(wrapped, []errors.Kind{errors.Exist}) {
		t.Fatal("a resolution error lost its kind")
	}
	if tolerated(exist, []errors.Kind{errors.NotExist}) {
		t.Fatal("Exist tolerated as NotExist")
	}
	if tolerated(&panicError{"x"}, []errors.Kind{errors.Exist, errors.Invalid}) {
		t.Fatal("a panic tolerated")
	}
	canon := &canonError{kind: "NotExist", text: "t", err: errors.E(errors.NotExist)}
	if !tolerated(canon, []errors.Kind{errors.NotExist}) {
		t.Fatal("a canonicalized error lost its kind")
	}
	id := uint32(7)
	host := canonPointer(errors.E(errors.NotExist, errors.Errorf("no VSP host info for id %v", &id)))
	if !strings.Contains(host.Error(), "no VSP host info for id <pointer>") {
		t.Fatalf("GetVSPHost's text not canonicalized: %q", host.Error())
	}
	if !tolerated(host, []errors.Kind{errors.NotExist}) {
		t.Fatal("GetVSPHost's canonicalized error lost its kind")
	}
}

// The wallet session's interposer rewrites exactly the add time of an
// address row (wallet/udb/addressdb.go:1136-1152) and nothing else.
func TestStampAddTime(t *testing.T) {
	raw := []byte{0, 0, 0, 0, 7, 0, 0, 0} // a chained address's branch and index
	row := make([]byte, 18+len(raw))
	row[0] = 0                                         // adtChain
	binary.LittleEndian.PutUint32(row[1:5], 3)         // account
	binary.LittleEndian.PutUint64(row[5:13], 12345678) // the real clock
	binary.LittleEndian.PutUint32(row[14:18], uint32(len(raw)))
	copy(row[18:], raw)
	key := bytes.Repeat([]byte{0xaa}, 32)

	got := stampAddTime(key, row, 1794990000)
	if binary.LittleEndian.Uint64(got[5:13]) != 1794990000 {
		t.Fatal("add time not rewritten")
	}
	if !bytes.Equal(got[:5], row[:5]) || !bytes.Equal(got[13:], row[13:]) {
		t.Fatal("bytes other than the add time changed")
	}
	if binary.LittleEndian.Uint64(row[5:13]) != 12345678 {
		t.Fatal("the caller's buffer was modified")
	}
	// Anything not shaped like an address row passes unchanged.
	for _, c := range []struct{ k, v []byte }{
		{key[:20], row},
		{key, row[:17]},
		{key, append(append([]byte{}, row...), 0)},
		{key, append([]byte{9}, row[1:]...)},
	} {
		if !bytes.Equal(stampAddTime(c.k, c.v, 1), c.v) {
			t.Fatalf("a non-row value was rewritten: %x", c.v)
		}
	}
}

// runOps runs ops on a fresh simnet wallet and returns the run, its
// results.jsonl and its final export.
func runOps(t *testing.T, ops string) (*runResult, []byte, []byte, error) {
	t.Helper()
	script := `{"format": "purse-opscript 1", "name": "extend count",
	  "setup": {"network": "simnet", "seed": "b46bc6502a30beb92f0aebc776403c3dbf11bfb68305967c36dac9ef8d641567",
	            "pubpass": "public", "privpass": "private",
	            "rand": "0606060606060606060606060606060606060606060606060606060606060606", "clock": 1794990000},
	  "ops": ` + ops + `}`
	var s Script
	if err := json.Unmarshal([]byte(script), &s); err != nil {
		t.Fatal(err)
	}
	dir := filepath.Join(t.TempDir(), "run")
	res, err := run(&s, dir)
	if err != nil {
		return nil, nil, nil, err
	}
	results, rerr := os.ReadFile(filepath.Join(dir, "results.jsonl"))
	if rerr != nil {
		t.Fatal(rerr)
	}
	export, rerr := os.ReadFile(filepath.Join(dir, "final.pe"))
	if rerr != nil {
		t.Fatal(rerr)
	}
	return res, results, export, nil
}

// store.extend_main_chain with count n connects the blocks n calls
// without arguments connect: the same headers (nonces included) and
// filters, so the same export, and the last block's hash and height as
// its result. count with a header argument, or out of range, is a script
// fault.
func TestExtendCountIsPlainExtends(t *testing.T) {
	counted, _, e1, err := runOps(t, `[
	  {"op": "store.extend_main_chain", "count": 3},
	  {"op": "store.extend_main_chain", "label": "x"},
	  {"op": "store.extend_main_chain", "count": 1},
	  {"op": "store.main_chain_tip"}]`)
	if err != nil {
		t.Fatal(err)
	}
	plain, _, e2, err := runOps(t, `[
	  {"op": "store.extend_main_chain"},
	  {"op": "store.extend_main_chain"},
	  {"op": "store.extend_main_chain"},
	  {"op": "store.extend_main_chain", "label": "x"},
	  {"op": "store.extend_main_chain"},
	  {"op": "store.main_chain_tip"}]`)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(e1, e2) {
		t.Fatal("count 3 and three plain calls give different exports")
	}
	enc := func(r opRecord) string {
		b, err := marshalCanonical(r.OK)
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	if enc(counted.Results[0]) != enc(plain.Results[2]) {
		t.Fatalf("count 3 gave %s, the third plain call %s", enc(counted.Results[0]), enc(plain.Results[2]))
	}
	if enc(counted.Results[3]) != enc(plain.Results[5]) {
		t.Fatal("the tips differ")
	}
	for _, bad := range []string{
		`[{"op": "store.extend_main_chain", "count": 0}]`,
		`[{"op": "store.extend_main_chain", "count": 100001}]`,
		`[{"op": "store.extend_main_chain", "count": 2, "label": "y"}]`,
		`[{"op": "store.extend_main_chain", "count": 2, "votebits": 0}]`,
	} {
		if _, _, _, err := runOps(t, bad); err == nil || !fatal(err) {
			t.Fatalf("%s: want a script fault, got %v", bad, err)
		}
	}
}

// store.extend_main_chain with count n in an update group connects, in the
// group's transaction, the blocks n plain calls there connect: a group
// that commits keeps them, one that rolls back after them (an untolerated
// error of a later member) drops them and keeps their nonces drawn, so
// the blocks after it are those after the same plain calls. In a view
// group the counted call is a script fault, as the plain call is.
func TestExtendCountInAGroupIsPlainExtends(t *testing.T) {
	counted, _, e1, err := runOps(t, `[
	  {"op": "update", "ops": [
	    {"op": "store.extend_main_chain", "count": 3},
	    {"op": "store.extend_main_chain", "label": "x"},
	    {"op": "store.main_chain_tip"}]},
	  {"op": "update", "ops": [
	    {"op": "store.extend_main_chain", "count": 2},
	    {"op": "mgr.lookup_account", "name": "no such account"}]},
	  {"op": "store.extend_main_chain", "count": 1},
	  {"op": "store.main_chain_tip"}]`)
	if err != nil {
		t.Fatal(err)
	}
	plain, _, e2, err := runOps(t, `[
	  {"op": "update", "ops": [
	    {"op": "store.extend_main_chain"},
	    {"op": "store.extend_main_chain"},
	    {"op": "store.extend_main_chain"},
	    {"op": "store.extend_main_chain", "label": "x"},
	    {"op": "store.main_chain_tip"}]},
	  {"op": "update", "ops": [
	    {"op": "store.extend_main_chain"},
	    {"op": "store.extend_main_chain"},
	    {"op": "mgr.lookup_account", "name": "no such account"}]},
	  {"op": "store.extend_main_chain"},
	  {"op": "store.main_chain_tip"}]`)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(e1, e2) {
		t.Fatal("counted and plain calls in groups give different exports")
	}
	enc := func(r opRecord) string {
		b, err := marshalCanonical(r.OK)
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	c, p := counted.Results, plain.Results
	if len(c) != 4 || len(p) != 4 || len(c[0].Ops) != 3 || len(p[0].Ops) != 5 ||
		len(c[1].Ops) != 2 || len(p[1].Ops) != 3 {
		t.Fatalf("unexpected record shapes: %d and %d records", len(c), len(p))
	}
	for _, pair := range [][2]opRecord{
		{c[0].Ops[0], p[0].Ops[2]}, // count 3: the third block
		{c[0].Ops[2], p[0].Ops[4]}, // the tip inside the committed group
		{c[1].Ops[0], p[1].Ops[1]}, // count 2 in the rolled-back group
		{c[2], p[2]},               // the block after the rollback
		{c[3], p[3]},               // the final tip
	} {
		if enc(pair[0]) != enc(pair[1]) {
			t.Fatalf("counted %s, plain %s", enc(pair[0]), enc(pair[1]))
		}
	}
	if c[1].Err == nil || p[1].Err == nil {
		t.Fatal("the second group did not roll back")
	}
	tip, ok := c[3].OK.(map[string]any)
	if !ok || fmt.Sprint(tip["height"]) != "5" {
		t.Fatalf("final tip %v, want height 5 (the rolled-back blocks dropped)", c[3].OK)
	}
	_, _, _, err = runOps(t, `[{"op": "view", "ops": [{"op": "store.extend_main_chain", "count": 2}]}]`)
	if err == nil || !fatal(err) {
		t.Fatalf("count in a view group: want a script fault, got %v", err)
	}
}
