// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"go/ast"
	"go/parser"
	"go/token"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"decred.org/dcrwallet/v5/rpc/jsonrpc/types"
	"github.com/decred/dcrd/dcrjson/v4"
)

func moduleDir(t *testing.T, mod string) string {
	t.Helper()
	out, err := exec.Command("go", "list", "-m", "-f", "{{.Dir}}", mod).Output()
	if err != nil {
		t.Fatalf("go list -m %s: %v", mod, err)
	}
	return strings.TrimSpace(string(out))
}

func evalStr(t *testing.T, e ast.Expr) string {
	t.Helper()
	switch x := e.(type) {
	case *ast.BasicLit:
		s, err := strconv.Unquote(x.Value)
		if err != nil {
			t.Fatalf("unquote: %v", err)
		}
		return s
	case *ast.BinaryExpr:
		if x.Op != token.ADD {
			t.Fatalf("unexpected op %v", x.Op)
		}
		return evalStr(t, x.X) + evalStr(t, x.Y)
	default:
		t.Fatalf("unexpected expr %T", e)
		return ""
	}
}

// TestHelpResultTypesMatchUpstreamRpcServerHelp verifies that the oracle's
// helpResultTypes table plus upstream helpdescs_en_US.go produces byte-identical
// output to dcrwallet's generated internal/rpc/jsonrpc/rpcserverhelp.go.
func TestHelpResultTypesMatchUpstreamRpcServerHelp(t *testing.T) {
	dir := moduleDir(t, "decred.org/dcrwallet/v5")
	fset := token.NewFileSet()

	// Load upstream helpDescsEnUS map from internal/rpchelp/helpdescs_en_US.go.
	descFile, err := parser.ParseFile(fset, filepath.Join(dir, "internal/rpchelp/helpdescs_en_US.go"), nil, 0)
	if err != nil {
		t.Fatalf("parse helpdescs_en_US.go: %v", err)
	}
	descs := map[string]string{}
	for _, d := range descFile.Decls {
		gd, ok := d.(*ast.GenDecl)
		if !ok || gd.Tok != token.VAR {
			continue
		}
		for _, s := range gd.Specs {
			vs := s.(*ast.ValueSpec)
			if vs.Names[0].Name != "helpDescsEnUS" {
				continue
			}
			cl := vs.Values[0].(*ast.CompositeLit)
			for _, elt := range cl.Elts {
				kv := elt.(*ast.KeyValueExpr)
				descs[evalStr(t, kv.Key)] = evalStr(t, kv.Value)
			}
		}
	}

	// Load upstream generated helpDescsEnUS() map from internal/rpc/jsonrpc/rpcserverhelp.go.
	genFile, err := parser.ParseFile(fset, filepath.Join(dir, "internal/rpc/jsonrpc/rpcserverhelp.go"), nil, 0)
	if err != nil {
		t.Fatalf("parse rpcserverhelp.go: %v", err)
	}
	wantHelp := map[string]string{}
	for _, d := range genFile.Decls {
		fd, ok := d.(*ast.FuncDecl)
		if !ok || fd.Name.Name != "helpDescsEnUS" {
			continue
		}
		ret := fd.Body.List[0].(*ast.ReturnStmt)
		cl := ret.Results[0].(*ast.CompositeLit)
		for _, elt := range cl.Elts {
			kv := elt.(*ast.KeyValueExpr)
			wantHelp[evalStr(t, kv.Key)] = evalStr(t, kv.Value)
		}
	}

	if len(wantHelp) != len(helpResultTypes) {
		t.Fatalf("help method count mismatch: want %d, got %d", len(wantHelp), len(helpResultTypes))
	}

	for method, want := range wantHelp {
		rtypes, ok := helpResultTypes[method]
		if !ok {
			t.Errorf("missing method %q in helpResultTypes", method)
			continue
		}
		got, err := dcrjson.GenerateHelp(types.Method(method), descs, rtypes...)
		if err != nil {
			t.Errorf("GenerateHelp(%q) error: %v", method, err)
			continue
		}
		if got != want {
			t.Errorf("GenerateHelp(%q) mismatch:\nGOT:\n%q\nWANT:\n%q", method, got, want)
		}
	}
}
