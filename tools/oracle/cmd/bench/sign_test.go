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

// TestSignWorkloadsSmoke runs the signing workloads once at smoke mode's
// sizes on the Go side alone: the fixture builds, every workload signs
// without a signature error, VerifyMessage accepts the signature, and every
// check is printed once. That the checks equal the Rust side's is
// purse-bench's smoke test (crates/purse-bench/tests/smoke.rs). It also
// holds the workload to removing its wallet directory.
func TestSignWorkloadsSmoke(t *testing.T) {
	saved, savedOut := cfg, os.Stdout
	tmp := t.TempDir()
	// TMPDIR on Unix, TMP (then TEMP) on Windows: the wallet's directory
	// goes under tmp, so the check below that it is gone is not vacuous.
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
	cfg = config{reps: 1, ms: 1, smoke: true, only: []string{"sign."}}
	os.Stdout = out
	defer func() { cfg, os.Stdout = saved, savedOut }()
	signWorkloads()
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
		"sign.addresses_sha256", "sign.funding_sha256", "sign.tx_1_sha256",
		"sign.tx_2_sha256", "sign.tx_4_sha256", "sign.create_signature",
		"sign.hashes_sha256", "sign.message", "sign.verify_message",
	}
	if len(checks) != len(want) {
		t.Fatalf("%d checks, want %d: %v", len(checks), len(want), checks)
	}
	for _, name := range want {
		if checks[name] == "" {
			t.Fatalf("no CHECK %s", name)
		}
	}
	if checks["sign.verify_message"] != "true" {
		t.Fatalf("VerifyMessage: %s", checks["sign.verify_message"])
	}
	if results != 7 {
		t.Fatalf("%d results, want 7", results)
	}
	left, err := filepath.Glob(filepath.Join(tmp, "purse-bench-sign-*"))
	if err != nil || len(left) != 0 {
		t.Fatalf("wallet directory left behind: %v %v", left, err)
	}
}
