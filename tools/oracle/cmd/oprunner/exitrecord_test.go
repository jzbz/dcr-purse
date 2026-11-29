// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"bufio"
	"bytes"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"testing"
)

// repoRoot is the repository's root, from this package's directory.
var repoRoot = filepath.Join("..", "..", "..", "..")

// phase3ExitRecord is the Phase 3 exit record, whose section 4 maps every
// function of wallet/udb's test files at the pin to a Rust test or a class.
var phase3ExitRecord = filepath.Join(repoRoot, "docs", "PHASE3-EXIT.md")

// exitRecordClasses are the classes section 4 of the record defines; a
// row's class cell starts with one of them.
var exitRecordClasses = []string{"ported", "helper", "not portable", "not expressible", "dead", "wallet phase"}

// udbTestFile is one *_test.go file of wallet/udb at the pin.
type udbTestFile struct {
	funcs map[string]bool // top-level functions, methods as "Type.Name"
	dead  bool            // carries "//go:build ignore"
}

// udbTestFiles returns every *_test.go file of wallet/udb at the pin, the
// ones the ignore build tag keeps out of every build included, with their
// top-level functions.
func udbTestFiles(t *testing.T) map[string]udbTestFile {
	t.Helper()
	out, err := exec.Command("go", "list", "-f", "{{.Dir}}\t{{.Module.Version}}", udbImportPath).Output()
	if err != nil {
		t.Fatalf("go list %s: %v", udbImportPath, err)
	}
	dir, version, ok := strings.Cut(strings.TrimSpace(string(out)), "\t")
	if !ok {
		t.Fatalf("go list %s: unexpected output %q", udbImportPath, out)
	}
	if !strings.HasSuffix(version, "-"+udbPin) {
		t.Fatalf("wallet/udb is at %s, not at the pin %s", version, udbPin)
	}
	paths, err := filepath.Glob(filepath.Join(dir, "*_test.go"))
	if err != nil || len(paths) == 0 {
		t.Fatalf("no test files of wallet/udb in %s: %v", dir, err)
	}
	fset := token.NewFileSet()
	files := make(map[string]udbTestFile)
	for _, path := range paths {
		src, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		f, err := parser.ParseFile(fset, path, src, parser.SkipObjectResolution)
		if err != nil {
			t.Fatalf("parse %s: %v", path, err)
		}
		tf := udbTestFile{funcs: make(map[string]bool)}
		sc := bufio.NewScanner(bytes.NewReader(src))
		for sc.Scan() {
			if strings.TrimSpace(sc.Text()) == "//go:build ignore" {
				tf.dead = true
				break
			}
		}
		for _, d := range f.Decls {
			fn, ok := d.(*ast.FuncDecl)
			if !ok {
				continue
			}
			name := fn.Name.Name
			if fn.Recv != nil {
				typ := fn.Recv.List[0].Type
				if star, ok := typ.(*ast.StarExpr); ok {
					typ = star.X
				}
				id, ok := typ.(*ast.Ident)
				if !ok {
					t.Fatalf("%s: method %s on a receiver this test does not name", path, name)
				}
				name = id.Name + "." + name
			}
			tf.funcs[name] = true
		}
		files[filepath.Base(path)] = tf
	}
	return files
}

// exitRecordRow is one row of the record's upstream-test table.
type exitRecordRow struct {
	line  int
	file  string
	funcs []string
	class string
	rust  []string
}

var backticked = regexp.MustCompile("`([^`]+)`")

// exitRecordTable reads section 4's table from the record; a row whose
// first cell is empty belongs to the file of the row above.
func exitRecordTable(t *testing.T) []exitRecordRow {
	t.Helper()
	b, err := os.ReadFile(phase3ExitRecord)
	if err != nil {
		t.Fatal(err)
	}
	var rows []exitRecordRow
	in := false
	file := ""
	for i, line := range strings.Split(string(b), "\n") {
		if strings.HasPrefix(line, "## ") {
			in = strings.HasPrefix(line, "## 4. ")
			continue
		}
		if !in || !strings.HasPrefix(line, "|") || strings.HasPrefix(line, "|---") {
			continue
		}
		cells := strings.Split(line, "|")
		if len(cells) != 6 {
			t.Fatalf("PHASE3-EXIT.md:%d: a row of the upstream-test table has %d cells, not 4", i+1, len(cells)-2)
		}
		if strings.TrimSpace(cells[1]) == "Go file" {
			continue
		}
		if f := backticked.FindStringSubmatch(cells[1]); f != nil {
			file = f[1]
		}
		if file == "" {
			t.Fatalf("PHASE3-EXIT.md:%d: a row before any Go file", i+1)
		}
		row := exitRecordRow{line: i + 1, file: file, class: strings.TrimSpace(cells[3])}
		for _, m := range backticked.FindAllStringSubmatch(cells[2], -1) {
			row.funcs = append(row.funcs, m[1])
		}
		for _, m := range backticked.FindAllStringSubmatch(cells[4], -1) {
			row.rust = append(row.rust, m[1])
		}
		rows = append(rows, row)
	}
	if len(rows) == 0 {
		t.Fatal("PHASE3-EXIT.md: no upstream-test table under section 4")
	}
	return rows
}

var (
	rustName   = regexp.MustCompile(`^[a-z][a-z0-9_]*$`)
	scriptName = regexp.MustCompile(`^[0-9]{2}-[a-z0-9-]+$`)
)

// TestPhase3ExitRecordMapsEveryUdbTestFunction checks the claim of the
// Phase 3 exit record's section 4: every top-level function of every
// *_test.go file of wallet/udb at the pin is named in a row of that file
// with one of the record's classes; no row names a function or a file the
// pin does not have; a file under the ignore build tag is classed dead
// and no other file is; and every Rust function and operation script the
// table cites exists under crates/purse-udb/tests. A function added at a
// pin move, or a row that loses one, fails it.
func TestPhase3ExitRecordMapsEveryUdbTestFunction(t *testing.T) {
	files := udbTestFiles(t)
	rows := exitRecordTable(t)

	rustSrc := rustTestSources(t)
	named := make(map[string]map[string]bool)
	for _, r := range rows {
		tf, ok := files[r.file]
		if !ok {
			t.Errorf("PHASE3-EXIT.md:%d: %s is not a test file of wallet/udb at the pin", r.line, r.file)
			continue
		}
		if len(r.funcs) == 0 {
			t.Errorf("PHASE3-EXIT.md:%d: the row of %s names no function", r.line, r.file)
		}
		if named[r.file] == nil {
			named[r.file] = make(map[string]bool)
		}
		for _, f := range r.funcs {
			if !tf.funcs[f] {
				t.Errorf("PHASE3-EXIT.md:%d: %s is not a function of %s at the pin", r.line, f, r.file)
			}
			named[r.file][f] = true
		}
		class := ""
		for _, c := range exitRecordClasses {
			if strings.HasPrefix(r.class, c) {
				class = c
				break
			}
		}
		switch {
		case class == "":
			t.Errorf("PHASE3-EXIT.md:%d: class %q is none of %v", r.line, r.class, exitRecordClasses)
		case tf.dead && class != "dead":
			t.Errorf("PHASE3-EXIT.md:%d: %s is under the ignore build tag but classed %q", r.line, r.file, class)
		case !tf.dead && class == "dead":
			t.Errorf("PHASE3-EXIT.md:%d: %s is compiled at the pin but classed dead", r.line, r.file)
		}
		for _, n := range r.rust {
			switch {
			case rustName.MatchString(n):
				if !rustSrc.fns[n] {
					t.Errorf("PHASE3-EXIT.md:%d: no Rust function %s under crates/purse-udb/tests", r.line, n)
				}
			case scriptName.MatchString(n):
				if !rustSrc.scripts[n] {
					t.Errorf("PHASE3-EXIT.md:%d: no operation script %s under crates/purse-udb/tests/data/opscripts", r.line, n)
				}
			}
		}
	}
	var names []string
	for name := range files {
		names = append(names, name)
	}
	sort.Strings(names)
	total := 0
	for _, name := range names {
		tf := files[name]
		total += len(tf.funcs)
		if named[name] == nil {
			t.Errorf("%s: no row of PHASE3-EXIT.md's upstream-test table", name)
			continue
		}
		funcs := make([]string, 0, len(tf.funcs))
		for f := range tf.funcs {
			funcs = append(funcs, f)
		}
		sort.Strings(funcs)
		for _, f := range funcs {
			if !named[name][f] {
				t.Errorf("%s: %s is named by no row of PHASE3-EXIT.md's upstream-test table", name, f)
			}
		}
	}
	t.Logf("%d test files of wallet/udb at the pin, %d functions, %d rows", len(files), total, len(rows))
}

// rustTests holds the function names and operation scripts under
// crates/purse-udb/tests.
type rustTests struct {
	fns     map[string]bool
	scripts map[string]bool
}

var rustFn = regexp.MustCompile(`\bfn ([a-z_][a-z0-9_]*)`)

func rustTestSources(t *testing.T) rustTests {
	t.Helper()
	root := filepath.Join(repoRoot, "crates", "purse-udb", "tests")
	rt := rustTests{fns: make(map[string]bool), scripts: make(map[string]bool)}
	err := filepath.WalkDir(root, func(path string, d os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() || filepath.Ext(path) != ".rs" {
			return nil
		}
		b, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		for _, m := range rustFn.FindAllSubmatch(b, -1) {
			rt.fns[string(m[1])] = true
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	scripts, err := filepath.Glob(filepath.Join(root, "data", "opscripts", "*.json"))
	if err != nil || len(scripts) == 0 {
		t.Fatalf("no operation scripts under %s: %v", root, err)
	}
	for _, s := range scripts {
		rt.scripts[strings.TrimSuffix(filepath.Base(s), ".json")] = true
	}
	return rt
}
