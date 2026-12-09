// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestVendoredAPIProtoMatchesDcrwalletPin(t *testing.T) {
	out, err := exec.Command("go", "list", "-m", "-f", "{{.Dir}}", "decred.org/dcrwallet/v5").Output()
	if err != nil {
		t.Fatalf("go list dcrwallet dir: %v", err)
	}
	dcrwalletDir := strings.TrimSpace(string(out))
	upstreamPath := filepath.Join(dcrwalletDir, "rpc", "api.proto")
	upstream, err := os.ReadFile(upstreamPath)
	if err != nil {
		t.Fatalf("read upstream api.proto %s: %v", upstreamPath, err)
	}

	vendoredPath := filepath.Join("..", "..", "..", "..", "crates", "purse-walletrpc", "proto", "api.proto")
	vendored, err := os.ReadFile(vendoredPath)
	if err != nil {
		t.Fatalf("read vendored api.proto %s: %v", vendoredPath, err)
	}

	if !bytes.Equal(upstream, vendored) {
		t.Fatalf("vendored %s differs from pinned dcrwallet %s", vendoredPath, upstreamPath)
	}
}
