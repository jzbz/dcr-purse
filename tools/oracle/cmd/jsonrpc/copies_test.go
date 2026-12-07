// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"bytes"
	"encoding/json"
	"go/format"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

type copySpec struct {
	localSubdir    string
	upstreamSubdir string
	files          []string
	rewrites       map[string][][2]string
}

var jsonrpcCopySpecs = []copySpec{
	{
		localSubdir:    filepath.Join("..", "..", "internal", "loader"),
		upstreamSubdir: filepath.Join("internal", "loader"),
		files:          []string{"doc.go", "loader.go", "log.go"},
	},
	{
		localSubdir:    filepath.Join("..", "..", "internal", "jsonrpc"),
		upstreamSubdir: filepath.Join("internal", "rpc", "jsonrpc"),
		files: []string{
			"config.go",
			"context.go",
			"errors.go",
			"log.go",
			"marshaling.go",
			"methods.go",
			"rpcserverhelp.go",
			"server.go",
		},
		rewrites: map[string][][2]string{
			"server.go": {
				{
					`"decred.org/dcrwallet/v5/internal/loader"`,
					`"github.com/jzbz/dcr-purse/tools/oracle/internal/loader"`,
				},
			},
		},
	},
}

func dcrwalletModuleDir(t *testing.T) string {
	t.Helper()
	cmd := exec.Command("go", "list", "-m", "-json", "decred.org/dcrwallet/v5")
	out, err := cmd.Output()
	if err != nil {
		t.Fatalf("go list -m decred.org/dcrwallet/v5: %v", err)
	}
	var mod struct {
		Dir string
	}
	if err := json.Unmarshal(out, &mod); err != nil {
		t.Fatalf("unmarshal module json: %v", err)
	}
	if mod.Dir == "" {
		t.Fatal("empty module Dir for decred.org/dcrwallet/v5")
	}
	return mod.Dir
}

func TestCopiesAreVerbatim(t *testing.T) {
	modDir := dcrwalletModuleDir(t)

	for _, spec := range jsonrpcCopySpecs {
		entries, err := os.ReadDir(spec.localSubdir)
		if err != nil {
			t.Fatalf("readdir %s: %v", spec.localSubdir, err)
		}
		allowed := make(map[string]bool, len(spec.files))
		for _, f := range spec.files {
			allowed[f] = true
		}
		for _, e := range entries {
			if !allowed[e.Name()] {
				t.Errorf("unexpected extra file in %s: %s", spec.localSubdir, e.Name())
			}
		}

		for _, file := range spec.files {
			upPath := filepath.Join(modDir, spec.upstreamSubdir, file)
			upBytes, err := os.ReadFile(upPath)
			if err != nil {
				t.Fatalf("read upstream %s: %v", upPath, err)
			}
			expected := string(upBytes)
			for _, rw := range spec.rewrites[file] {
				if strings.Count(expected, rw[0]) != 1 {
					t.Fatalf("expected 1 occurrence of %q in %s", rw[0], file)
				}
				expected = strings.Replace(expected, rw[0], rw[1], 1)
			}
			formatted, err := format.Source([]byte(expected))
			if err != nil {
				t.Fatalf("gofmt expected %s: %v", file, err)
			}

			localPath := filepath.Join(spec.localSubdir, file)
			localBytes, err := os.ReadFile(localPath)
			if err != nil {
				t.Fatalf("read local %s: %v", localPath, err)
			}
			localFormatted, err := format.Source(localBytes)
			if err != nil {
				t.Fatalf("gofmt local %s: %v", localPath, err)
			}
			if !bytes.Equal(formatted, localFormatted) {
				t.Errorf("%s differs from pinned upstream copy", localPath)
			}
		}
	}
}
