// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// TestCreateTxWorkloadsSmoke runs the createtx workloads once at smoke mode's
// sizes on the Go side alone: every fixture builds, every workload constructs
// and publishes without error, every check is printed once, and the temporary
// wallet directory is removed. That the checks equal the Rust side's is
// purse-bench's smoke test (crates/purse-bench/tests/smoke.rs).
func TestCreateTxWorkloadsSmoke(t *testing.T) {
	saved, savedOut := cfg, os.Stdout
	tmp := t.TempDir()
	t.Setenv("TMPDIR", tmp)
	t.Setenv("TMP", tmp)
	t.Setenv("TEMP", tmp)
	if got := os.TempDir(); got != tmp {
		t.Fatalf("os.TempDir() is %q, not the test's %q", got, tmp)
	}
	out, err := os.Create(filepath.Join(tmp, "out.txt"))
	if err != nil {
		t.Fatal(err)
	}
	cfg = config{reps: 1, ms: 1, smoke: true, only: []string{"createtx."}}
	os.Stdout = out
	defer func() { cfg, os.Stdout = saved, savedOut }()
	createtxWorkloads()
	os.Stdout = savedOut
	if err := out.Close(); err != nil {
		t.Fatal(err)
	}
	text, err := os.ReadFile(out.Name())
	if err != nil {
		t.Fatal(err)
	}
	checks := map[string]string{}
	results := 0
	for _, line := range strings.Split(strings.TrimSpace(string(text)), "\n") {
		f := strings.Split(line, "\t")
		switch {
		case len(f) >= 4 && f[0] == "CHECK":
			if _, dup := checks[f[2]]; dup {
				t.Fatalf("CHECK %s printed twice", f[2])
			}
			checks[f[2]] = f[3]
		case len(f) == 9 && f[0] == "RESULT":
			results++
		default:
			t.Fatalf("unexpected line %q", line)
		}
	}
	want := []string{
		"createtx.addresses_sha256",
		"createtx.funding_sha256",
		"createtx.send_exact_sha256",
		"createtx.send_treasury_exact_sha256",
		"createtx.unsigned_1_summary",
		"createtx.unsigned_all_summary",
		"createtx.send_1_shape",
		"createtx.send_4_shape",
		"createtx.send_treasury_shape",
	}
	if len(checks) != len(want) {
		t.Fatalf("%d checks, want %d: %v", len(checks), len(want), checks)
	}
	for _, name := range want {
		if checks[name] == "" {
			t.Fatalf("no CHECK %s", name)
		}
	}
	if results != 5 {
		t.Fatalf("%d results, want 5", results)
	}
	left, err := filepath.Glob(filepath.Join(tmp, "purse-bench-createtx-*"))
	if err != nil || len(left) != 0 {
		t.Fatalf("wallet directory left behind: %v %v", left, err)
	}
}
