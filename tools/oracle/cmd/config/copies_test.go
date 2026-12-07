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
	allowExtra     map[string]bool
}

var configCopySpecs = []copySpec{
	{
		localSubdir:    filepath.Join("..", "..", "internal", "cfgutil"),
		upstreamSubdir: filepath.Join("internal", "cfgutil"),
		files: []string{
			"amount.go",
			"curve.go",
			"explicitflags.go",
			"file.go",
			"normalization.go",
		},
	},
	{
		localSubdir:    filepath.Join("..", "..", "internal", "netparams"),
		upstreamSubdir: filepath.Join("internal", "netparams"),
		files:          []string{"params.go"},
	},
	{
		localSubdir:    filepath.Join("..", "..", "internal", "loggers"),
		upstreamSubdir: filepath.Join("internal", "loggers"),
		files:          []string{"loggers.go"},
	},
	{
		localSubdir:    ".",
		upstreamSubdir: "",
		files:          []string{"config.go", "params.go"},
		allowExtra: map[string]bool{
			"main.go":        true,
			"copies_test.go": true,
		},
		rewrites: map[string][][2]string{
			"config.go": {
				{
					`"decred.org/dcrwallet/v5/internal/cfgutil"`,
					`"github.com/jzbz/dcr-purse/tools/oracle/internal/cfgutil"`,
				},
				{
					`"decred.org/dcrwallet/v5/internal/loggers"`,
					`"github.com/jzbz/dcr-purse/tools/oracle/internal/loggers"`,
				},
				{
					`"decred.org/dcrwallet/v5/internal/netparams"`,
					`"github.com/jzbz/dcr-purse/tools/oracle/internal/netparams"`,
				},
			},
			"params.go": {
				{
					`"decred.org/dcrwallet/v5/internal/netparams"`,
					`"github.com/jzbz/dcr-purse/tools/oracle/internal/netparams"`,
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

	for _, spec := range configCopySpecs {
		entries, err := os.ReadDir(spec.localSubdir)
		if err != nil {
			t.Fatalf("readdir %s: %v", spec.localSubdir, err)
		}
		allowed := make(map[string]bool, len(spec.files)+len(spec.allowExtra))
		for _, f := range spec.files {
			allowed[f] = true
		}
		for f := range spec.allowExtra {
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
