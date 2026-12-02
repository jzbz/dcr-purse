// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// TestCopiesAreVerbatim enforces the copy technique of docs/specs/23
// section 5.5: every file under internal/ that comes from upstream must
// equal the upstream file of the module version go.mod pins, as found in
// the module cache, after exactly the rewrites listed in copySpecs and a
// gofmt pass (which only re-sorts the rewritten import lines). Nothing
// else in a copied package may differ, and a copied package may hold no
// file the table does not name.
//
// The rewrites are the interception and nothing more: imports of
// dcrd/crypto/rand go to the seeded stream in internal/rand; imports of
// dcrwallet's internal, kdf, udb and txauthor packages go to their copies
// (the internal ones cannot be imported from outside dcrwallet's module,
// and the copies must link the seeded stream; the wallet copy and the udb
// copy must share the txauthor copy's InputDetail type); time.Now() goes
// to seam.Now() and runtime.NumCPU() to seam.NumCPU(), and a time or
// runtime import those calls alone used goes with them. Each rewrite
// carries the number of times it must apply. The counts cover only the
// files a rewrite names, so TestCopiesDrawOnlyThroughTheSeams also scans
// every copied file (after the rewrites) for a clock read, a randomness
// source or a processor count left in place: a pin move, or a
// regeneration, that adds one anywhere in the copies fails there instead
// of escaping the seams. It allows one reference, counted in allowedRefs.
//
// What neither test can see is the unmodified dependencies the copies
// call. At the pin they were audited by hand: every non-test file, under
// any build constraint, of every package outside the standard library
// that the copies reach (go list -deps ./internal/... on linux/amd64,
// linux/arm64, darwin/arm64 and windows/amd64: 82 packages, whose
// closures differ only in golang.org/x/sys/cpu and golang.org/x/sys/unix),
// searched for time.Now, time.Since, time.Until, crypto/rand, math/rand,
// dcrd/crypto/rand and runtime.NumCPU. auditedSources lists every source
// found by file, enclosing function and what it is (the functions of the
// lines below are there), and TestDependencyAuditIsCurrent repeats the
// search and fails unless it finds exactly those: a dependency change
// that adds or removes a source, moves one to another file or function,
// or replaces one with another fails until the audit is repeated for that
// package. It cannot see a change that leaves a function's sources as
// they were but changes what reaches them (a new caller, a clock read
// moved within its function): the reasons below are the part only a
// reader can check, and a pin move or dependency bump needs them re-read
// for every package it changes, whether or not the test fails. Lines are
// upstream's. The sources found, none of which udb, the wallet package's
// address issuance, or the runner reaches:
//
//	wallet/txauthor  author.go:172 RandomizeOutputPosition: no longer an
//	                 unmodified dependency of the copies, which link the
//	                 copy in internal/txauthor and so draw from the seeded
//	                 stream
//	dcrd/crypto/rand prng.go:68, 79, 86 (a generator keyed from the
//	                 operating system and re-keyed by time),
//	                 prng_arc4random.go:26, 39, uniform.go:235 (v1.0.1): no
//	                 copy imports it; it links in only because edwards,
//	                 mixing and mixclient import it, and only those
//	                 packages' sources below read it
//	dcrec/edwards    privkey.go:44 GeneratePrivateKey, ciphering.go:81
//	                 Encrypt (v2.0.4; txscript, stdaddr, sign and dcrutil
//	                 import it to parse, sign and verify; nothing reached
//	                 generates a key or encrypts)
//	dcrec/secp256k1  privkey.go:76 GeneratePrivateKey (v4.4.1; signing is
//	                 RFC 6979, deterministic)
//	hdkeychain       extendedkey.go:630 GenerateSeed (v3.1.3), called by
//	                 wallet.Create only for a nil seed (wallet.go:5298);
//	                 scripts supply seeds
//	txscript         sigcache.go:130 createShortTxHashKey, from NewSigCache
//	                 (v4.1.2; no copy builds a signature cache)
//	wire             common.go:1012 RandomUint64; time.Now in
//	                 NewBlockHeader (blockheader.go:205), NewNetAddressIPPort
//	                 (netaddress.go:72), NewNetAddressV2IPPort
//	                 (netaddressv2.go:81), NewMsgVersion (msgversion.go:243)
//	                 (v1.8.0; the runner builds headers itself, and the
//	                 others are peer-to-peer messages)
//	slog             log.go:286, 320 time.Now for log lines (v1.2.0; the
//	                 udb and wallet package loggers are slog.Disabled,
//	                 wallet/udb/log.go:13 and wallet/log.go:13; the
//	                 internal/loggers backend, which writes to standard
//	                 output, is handed only to the VSP client
//	                 (vspclientloader.go:20) and the mixing client
//	                 (wallet.go:5538-5542))
//	mixing           keyagreement.go:31 generateSecp256k1 (v0.7.5): mixing
//	                 key exchange, from mixclient
//	mixing/mixclient client.go:445 NewClient and :504 Run runtime.NumCPU;
//	                 time.Now or time.Until at :71 (blame.go), 591, 683,
//	                 698, 741, 1074, 1314, 1393, 2211; dcrd/crypto/rand at
//	                 :288, 728, 750, 807, 823, 1020, 2132 (v0.7.5): the
//	                 wallet builds a client only in Wallet.Run with
//	                 Config.MixingEnabled (wallet.go:5545-5551); the runner
//	                 does neither
//	mixing/mixpool   time.Now or time.Since at mixpool.go:284 (NewPool),
//	                 448, 480, 492, 595, 599, 1131, 1679, 1811 and
//	                 observer.go:89 (v0.7.5): the wallet builds a pool only
//	                 with Config.MixingEnabled (wallet.go:5525-5527)
//	container/lru    map.go:90, 111, 117 time.Now as the expiry clock
//	                 (v1.0.0), built only by mixpool (mixpool.go:263)
//	stake ticketdb   chainio.go:711 DbCreate (stake v5.0.3): dcrd's ticket
//	                 database; the wallet uses stake's transaction rules
//	                 only
//	gorilla/websocket conn.go:187, 452, 942, 1005, 1166, 1190, server.go:262,
//	                 util.go:28 (v1.5.1) and jrick/wsrpc rpc.go:231, 240,
//	                 262, 332, 349 (v2.3.8): the dcrd JSON-RPC transport of
//	                 rpc/client/dcrd; the runner gives the wallet no
//	                 network backend
//	klauspost/cpuid  runtime.NumCPU in the arm64 OS probes
//	                 (os_linux_arm64.go:46, os_other_arm64.go:11,
//	                 os_darwin_arm64.go:78, 81; v2.2.8): blake3's feature
//	                 detection at initialization, which picks code paths,
//	                 never a value
//
// No sources: vspd/client (v4.0.2) and vspd/types (v3.0.0), which the
// wallet reaches only through a configured VSP (vsp.go:58, feepayment.go,
// whose own clock reads and jitter are rewritten); cspp/v2/solverrpc
// (v2.4.0), the mixing client's external solver; and the other 64
// packages. The wallet copy also keeps two real timers, which pace work
// and write nothing: time.AfterFunc for VSP fee payment retries
// (feepayment.go:188) and the trickle timer allowedRefs describes. Outside
// the copies' closure, the runner's database driver go.etcd.io/bbolt
// (v1.3.12) reads the clock for its file-lock timeout and transaction
// statistics (bolt_unix.go:19, 38, tx.go:154-227), neither of which is
// stored. The audit does not cover the standard library, nor Go's
// randomized map iteration order and select choice: an operation whose
// result could depend on either needs its own check.
//
// A pin move repeats that audit.
//
// With PURSE_REGEN_COPIES=1 the test writes the copies instead of
// checking them (after a pin move: bump go.mod, regenerate, review the
// counts, run the test again).

import (
	"bytes"
	"fmt"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

const (
	selfPath  = "github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/"
	seamPath  = selfPath + "seam"
	seamQuote = "\t\"" + seamPath + "\"\n"
)

type rewrite struct {
	// files limits the rewrite to these file names (all files if empty).
	files []string
	old   string
	new   string
	// want is the exact number of replacements over the package.
	want int
}

type copySpec struct {
	module string // module path as go.mod requires it
	dir    string // package directory inside the module
	dst    string // directory under internal/
	// files to copy; nil copies every non-test .go file of dir.
	files []string
	// own names files of dst that are not copies: the interception, and
	// in the wallet copy the runner's test helpers (purse_helpers.go),
	// which export private functions of the copied package by calling
	// them and change nothing in a copied file (docs/specs/23 section
	// 5.5.3, dated note of 2026-12-02). The seam scan below reads them
	// with the copies.
	own      []string
	rewrites []rewrite
}

var (
	importSeam = rewrite{old: "\nimport (\n", new: "\nimport (\n" + seamQuote}
)

func importRewrite(from, to string, want int) rewrite {
	return rewrite{old: `"` + from + `"`, new: `"` + selfPath + to + `"`, want: want}
}

var copySpecs = []copySpec{
	{
		module: "github.com/decred/dcrd/crypto/rand",
		dir:    ".",
		dst:    "rand",
		files:  []string{"default.go", "doc.go", "uniform.go"},
		own:    []string{"prng.go"},
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "internal/compat",
		dst:    "compat",
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "kdf",
		dst:    "kdf",
		rewrites: []rewrite{
			{old: "runtime.NumCPU()", new: "seam.NumCPU()", want: 1},
			withFiles(importSeam, 1, "kdf.go"),
		},
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "wallet/internal/snacl",
		dst:    "snacl",
		rewrites: []rewrite{
			importRewrite("github.com/decred/dcrd/crypto/rand", "rand", 1),
		},
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "wallet/udb",
		dst:    "udb",
		rewrites: []rewrite{
			importRewrite("github.com/decred/dcrd/crypto/rand", "rand", 2),
			importRewrite("decred.org/dcrwallet/v5/wallet/internal/snacl", "snacl", 2),
			importRewrite("decred.org/dcrwallet/v5/internal/compat", "compat", 3),
			importRewrite("decred.org/dcrwallet/v5/kdf", "kdf", 2),
			// The wallet copy hands udb's InputDetail values to the
			// txauthor copy, so both must name the same type.
			importRewrite("decred.org/dcrwallet/v5/wallet/txauthor", "txauthor", 1),
			{files: []string{"addressdb.go", "txdb.go"}, old: "time.Now()", new: "seam.Now()", want: 5},
			withFiles(importSeam, 2, "addressdb.go", "txdb.go"),
			// addressdb.go reads the clock and nothing else of package
			// time, so its time import goes with the rewrite.
			{files: []string{"addressdb.go"}, old: "\t\"time\"\n", new: "", want: 1},
		},
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "internal/loggers",
		dst:    "loggers",
	},
	{
		// Every non-test file of the package, which at the pin is
		// author.go alone.
		module: "decred.org/dcrwallet/v5",
		dir:    "wallet/txauthor",
		dst:    "txauthor",
		rewrites: []rewrite{
			importRewrite("github.com/decred/dcrd/crypto/rand", "rand", 1),
		},
	},
	{
		module: "decred.org/dcrwallet/v5",
		dir:    "wallet",
		dst:    "wallet",
		// The runner's helpers: IndividualSplit and NeededPerTicket for
		// wallet.individual_split (ops_wallet_split.go; OQ9 (a)).
		own: []string{"purse_helpers.go"},
		rewrites: []rewrite{
			importRewrite("github.com/decred/dcrd/crypto/rand", "rand", 3),
			importRewrite("decred.org/dcrwallet/v5/internal/compat", "compat", 4),
			importRewrite("decred.org/dcrwallet/v5/internal/loggers", "loggers", 2),
			importRewrite("decred.org/dcrwallet/v5/wallet/txauthor", "txauthor", 3),
			importRewrite("decred.org/dcrwallet/v5/wallet/udb", "udb", 14),
			{
				files: []string{"chainntfns.go", "createtx.go", "feepayment.go", "rescan.go", "wallet.go"},
				old:   "time.Now()", new: "seam.Now()", want: 15,
			},
			{files: []string{"discovery.go", "wallet.go"}, old: "runtime.NumCPU()", new: "seam.NumCPU()", want: 4},
			withFiles(importSeam, 6, "chainntfns.go", "createtx.go", "discovery.go",
				"feepayment.go", "rescan.go", "wallet.go"),
			// These files read the clock or the processor count and
			// nothing else of package time or runtime, so the import goes
			// with the rewrite.
			{files: []string{"chainntfns.go", "rescan.go"}, old: "\t\"time\"\n", new: "", want: 2},
			{files: []string{"discovery.go", "wallet.go"}, old: "\t\"runtime\"\n", new: "", want: 2},
		},
	},
}

func withFiles(r rewrite, want int, files ...string) rewrite {
	r.files = files
	r.want = want
	return r
}

func moduleDir(t *testing.T, module string) string {
	t.Helper()
	out, err := exec.Command("go", "list", "-m", "-f", "{{.Dir}}", module).Output()
	if err != nil {
		t.Fatalf("go list -m %s: %v", module, err)
	}
	dir := strings.TrimSpace(string(out))
	if dir == "" {
		t.Fatalf("go list -m %s printed no module directory (module not downloaded?)", module)
	}
	return dir
}

func applies(r rewrite, file string) bool {
	if len(r.files) == 0 {
		return true
	}
	for _, f := range r.files {
		if f == file {
			return true
		}
	}
	return false
}

// expected returns the copy of each upstream file as it must appear under
// internal/.
func expected(t *testing.T, spec copySpec) map[string][]byte {
	t.Helper()
	src := filepath.Join(moduleDir(t, spec.module), filepath.FromSlash(spec.dir))
	files := spec.files
	if files == nil {
		entries, err := os.ReadDir(src)
		if err != nil {
			t.Fatal(err)
		}
		for _, e := range entries {
			n := e.Name()
			if !e.IsDir() && strings.HasSuffix(n, ".go") && !strings.HasSuffix(n, "_test.go") {
				files = append(files, n)
			}
		}
	}
	counts := make([]int, len(spec.rewrites))
	out := make(map[string][]byte)
	for _, name := range files {
		b, err := os.ReadFile(filepath.Join(src, name))
		if err != nil {
			t.Fatal(err)
		}
		changed := false
		for i, r := range spec.rewrites {
			if !applies(r, name) {
				continue
			}
			n := bytes.Count(b, []byte(r.old))
			if r.old == importSeam.old {
				// One import of the seam per file, and only where the
				// file was otherwise rewritten to use it.
				n = min(n, 1)
				if n == 1 {
					b = bytes.Replace(b, []byte(r.old), []byte(r.new), 1)
				}
			} else {
				b = bytes.ReplaceAll(b, []byte(r.old), []byte(r.new))
			}
			counts[i] += n
			changed = changed || n > 0
		}
		if changed {
			formatted, err := format.Source(b)
			if err != nil {
				t.Fatalf("%s/%s after rewriting: %v", spec.dir, name, err)
			}
			b = formatted
		}
		out[name] = b
	}
	for i, r := range spec.rewrites {
		if counts[i] != r.want {
			t.Errorf("%s: rewrite %q applies %d times, want %d (an upstream change to review)",
				spec.dir, r.old, counts[i], r.want)
		}
	}
	return out
}

func TestCopiesAreVerbatim(t *testing.T) {
	regen := os.Getenv("PURSE_REGEN_COPIES") == "1"
	for _, spec := range copySpecs {
		want := expected(t, spec)
		dst := filepath.Join("internal", spec.dst)
		if regen {
			for name, b := range want {
				if err := os.WriteFile(filepath.Join(dst, name), b, 0o644); err != nil {
					t.Fatal(err)
				}
			}
		}
		entries, err := os.ReadDir(dst)
		if err != nil {
			t.Fatal(err)
		}
		var have []string
		for _, e := range entries {
			if !e.IsDir() && strings.HasSuffix(e.Name(), ".go") {
				have = append(have, e.Name())
			}
		}
		allowed := make(map[string]bool)
		for name := range want {
			allowed[name] = true
		}
		for _, name := range spec.own {
			allowed[name] = true
		}
		sort.Strings(have)
		for _, name := range have {
			if !allowed[name] {
				t.Errorf("%s/%s is neither a checked copy nor a listed interception file", dst, name)
			}
		}
		for name, b := range want {
			local, err := os.ReadFile(filepath.Join(dst, name))
			if err != nil {
				t.Errorf("%s/%s: %v", dst, name, err)
				continue
			}
			// A checkout with core.autocrlf may hold CRLF; the module
			// cache always holds LF.
			local = bytes.ReplaceAll(local, []byte("\r\n"), []byte("\n"))
			if !bytes.Equal(local, b) {
				t.Errorf("%s/%s differs from %s/%s beyond the listed rewrites",
					dst, name, spec.dir, name)
			}
		}
	}
}

// copiedDirs are the directories under internal/ that hold copies.
var copiedDirs = []string{"wallet", "udb", "txauthor", "snacl", "compat", "kdf", "loggers", "rand"}

// allowedImports lists, per copied directory and file, the imports of a
// randomness package that are not draws from the operating system: the
// copy of dcrd/crypto/rand imports the standard crypto/rand only for
// rand.Int with its own seeded generator as the reader (uniform.go:235).
var allowedImports = map[string]string{
	"rand/uniform.go": "crypto/rand",
}

// allowedRefs lists, per copied file and enclosing function, the
// references to a banned clock or processor-count function that are left
// in place, each with the exact number of references. There is one: the
// mixed ticket purchase of wallet/createtx.go (Wallet.purchaseTickets)
// waits for each trickle deadline with time.NewTimer(time.Until(t))
// (createtx.go:1609 upstream), where t is seam.Now() plus 20 to 60 s drawn
// from the seeded stream. time.Until reads the real clock, so the wait is
// the distance from the real time to the injected one: with an injected
// time in the past the timer fires at once. The reading decides only when
// the ticket is published, never a value written to a result or the
// database, and the path needs mixing and a network backend, which the
// runner's wallet session does not configure.
var allowedRefs = map[string]int{
	"wallet/createtx.go Wallet.purchaseTickets time.Until": 1,
}

// bannedSelectors are the clock and processor-count functions that may not
// be called outside the seams, by import path and name.
var bannedSelectors = map[string]map[string]bool{
	"time":    {"Now": true, "Since": true, "Until": true},
	"runtime": {"NumCPU": true},
}

// randomnessImports are the packages whose import is a randomness source
// outside the seeded stream.
var randomnessImports = map[string]bool{
	"crypto/rand": true, "math/rand": true, "math/rand/v2": true,
	"github.com/decred/dcrd/crypto/rand": true,
}

// packageNames gives the package name, which is the name a file refers to
// an import by unless it renames it, of every package bannedSelectors or
// randomnessImports names. The last element of an import path is not
// always the name: math/rand/v2 is package rand.
// TestPackageNamesMatchGoList holds the table to go list.
var packageNames = map[string]string{
	"time":                               "time",
	"runtime":                            "runtime",
	"crypto/rand":                        "rand",
	"math/rand":                          "rand",
	"math/rand/v2":                       "rand",
	"github.com/decred/dcrd/crypto/rand": "rand",
}

// source is one clock read, randomness source or processor count found in
// a file: an import of a randomness package (name empty), a reference to a
// banned selector, or a reference to anything of an imported randomness
// package.
type source struct {
	path string // import path
	name string // selector name; empty for the import itself
	// fn is the function declaration the reference lies in, as Name or
	// Recv.Name; empty for an import or a package-level declaration.
	fn  string
	pos token.Position
}

func (s source) String() string {
	return fmt.Sprintf("%v: %s", s.pos, s.key())
}

// key names the source the way the audit tables list it, without its
// line: the file, the enclosing function ("-" for an import or a
// package-level declaration) and what it is. Moving a source to another
// file or function, or replacing it with another, changes its key.
func (s source) key() string {
	fn := s.fn
	if fn == "" {
		fn = "-"
	}
	what := s.path + "." + s.name
	if s.name == "" {
		what = "import " + s.path
	}
	return filepath.Base(s.pos.Filename) + " " + fn + " " + what
}

// recvName returns the type name of a method receiver, without pointer or
// type parameters.
func recvName(e ast.Expr) string {
	switch e := e.(type) {
	case *ast.Ident:
		return e.Name
	case *ast.StarExpr:
		return recvName(e.X)
	case *ast.ParenExpr:
		return recvName(e.X)
	case *ast.IndexExpr:
		return recvName(e.X)
	case *ast.IndexListExpr:
		return recvName(e.X)
	}
	return "?"
}

// sources parses file and returns every source in it. A dot import of a
// package of interest is an error: its selectors could not be seen.
func sources(file string) ([]source, error) {
	fset := token.NewFileSet()
	f, err := parser.ParseFile(fset, file, nil, 0)
	if err != nil {
		return nil, err
	}
	var out []source
	// Local names of the imports of interest.
	local := make(map[string]string)
	for _, imp := range f.Imports {
		path, _ := strconv.Unquote(imp.Path.Value)
		if !randomnessImports[path] && bannedSelectors[path] == nil {
			continue
		}
		if randomnessImports[path] {
			out = append(out, source{path: path, pos: fset.Position(imp.Pos())})
		}
		n, ok := packageNames[path]
		if !ok {
			return nil, fmt.Errorf("%s: no package name listed for %s", file, path)
		}
		if imp.Name != nil {
			n = imp.Name.Name
		}
		if n == "." {
			return nil, fmt.Errorf("%s: dot import of %s cannot be scanned", file, path)
		}
		local[n] = path
	}
	visit := func(fn string, node ast.Node) {
		ast.Inspect(node, func(n ast.Node) bool {
			sel, ok := n.(*ast.SelectorExpr)
			if !ok {
				return true
			}
			id, ok := sel.X.(*ast.Ident)
			if !ok {
				return true
			}
			path, ok := local[id.Name]
			if !ok || (bannedSelectors[path] != nil && !bannedSelectors[path][sel.Sel.Name]) {
				return true
			}
			out = append(out, source{path: path, name: sel.Sel.Name, fn: fn, pos: fset.Position(sel.Pos())})
			return true
		})
	}
	for _, decl := range f.Decls {
		fd, ok := decl.(*ast.FuncDecl)
		if !ok {
			visit("", decl)
			continue
		}
		fn := fd.Name.Name
		if fd.Recv != nil && len(fd.Recv.List) == 1 {
			fn = recvName(fd.Recv.List[0].Type) + "." + fn
		}
		visit(fn, fd)
	}
	return out, nil
}

// TestCopiesDrawOnlyThroughTheSeams fails on any clock read, randomness
// source or processor count left in the copies: a reference to time.Now,
// time.Since or time.Until; an import of crypto/rand, math/rand,
// math/rand/v2 or an unrewritten github.com/decred/dcrd/crypto/rand; a
// reference to runtime.NumCPU. The seams (seam.Now, seam.NumCPU and the
// seeded stream in internal/rand) are then the only sources the copies
// can reach, apart from the references allowedRefs counts.
func TestCopiesDrawOnlyThroughTheSeams(t *testing.T) {
	refs := make(map[string]int)
	for _, dir := range copiedDirs {
		entries, err := os.ReadDir(filepath.Join("internal", dir))
		if err != nil {
			t.Fatal(err)
		}
		for _, e := range entries {
			name := e.Name()
			if e.IsDir() || !strings.HasSuffix(name, ".go") {
				continue
			}
			rel := dir + "/" + name
			found, err := sources(filepath.Join("internal", dir, name))
			if err != nil {
				t.Fatal(err)
			}
			for _, s := range found {
				switch {
				case s.name == "":
					if allowedImports[rel] != s.path {
						t.Errorf("%s imports %s: a randomness source outside the seeded stream",
							rel, s.path)
					}
				case bannedSelectors[s.path] != nil:
					key := dir + "/" + s.key()
					refs[key]++
					if _, ok := allowedRefs[key]; !ok {
						t.Errorf("%s: %s.%s at %v escapes the seams", rel, s.path, s.name, s.pos)
					}
				}
				// A reference into an imported randomness package is
				// covered by the import's own report.
			}
		}
	}
	for key, want := range allowedRefs {
		if refs[key] != want {
			t.Errorf("%s: %d references, want %d (an upstream change to review)",
				key, refs[key], want)
		}
	}
}

// auditPlatforms are the targets whose dependency closures the audit
// covers: the four CI runs, whose closures differ only in golang.org/x/sys
// packages.
var auditPlatforms = []string{"linux/amd64", "linux/arm64", "darwin/arm64", "windows/amd64"}

// auditedSources is the hand audit of the header of this file as a table:
// for every package outside the standard library that the copies reach,
// every source found at the pin (as sources finds them, over every non-test
// .go file of the package, whatever its build constraints), by source.key
// (file, enclosing function and what it is), with the number of times it
// occurs there. A package not listed has none.
var auditedSources = map[string]map[string]int{
	"github.com/decred/dcrd/blockchain/stake/v5/internal/ticketdb": {
		"chainio.go DbCreate time.Now": 1,
	},
	"github.com/decred/dcrd/container/lru": {
		"map.go NewMap time.Now":               1,
		"map.go NewMapWithDefaultTTL time.Now": 2,
	},
	"github.com/decred/dcrd/crypto/rand": {
		"prng.go - import crypto/rand":                         1,
		"prng.go PRNG.Read time.Now":                           1,
		"prng.go PRNG.seed crypto/rand.Read":                   1,
		"prng.go PRNG.seed time.Now":                           1,
		"prng_arc4random.go - import crypto/rand":              1,
		"prng_arc4random.go PRNG.Read crypto/rand.Read":        1,
		"prng_arc4random.go lockingPRNG.Read crypto/rand.Read": 1,
		"uniform.go - import crypto/rand":                      1,
		"uniform.go PRNG.BigInt crypto/rand.Int":               1,
	},
	"github.com/decred/dcrd/dcrec/edwards/v2": {
		"ciphering.go - import github.com/decred/dcrd/crypto/rand":                1,
		"ciphering.go Encrypt github.com/decred/dcrd/crypto/rand.Read":            1,
		"privkey.go - import github.com/decred/dcrd/crypto/rand":                  1,
		"privkey.go GeneratePrivateKey github.com/decred/dcrd/crypto/rand.Reader": 1,
	},
	"github.com/decred/dcrd/dcrec/secp256k1/v4": {
		"privkey.go - import crypto/rand":                  1,
		"privkey.go GeneratePrivateKey crypto/rand.Reader": 1,
	},
	"github.com/decred/dcrd/hdkeychain/v3": {
		"extendedkey.go - import crypto/rand":          1,
		"extendedkey.go GenerateSeed crypto/rand.Read": 1,
	},
	"github.com/decred/dcrd/mixing": {
		"keyagreement.go - import github.com/decred/dcrd/crypto/rand":                 1,
		"keyagreement.go generateSecp256k1 github.com/decred/dcrd/crypto/rand.Reader": 1,
	},
	"github.com/decred/dcrd/mixing/mixclient": {
		"blame.go Client.blame time.Now":                                          1,
		"client.go - import github.com/decred/dcrd/crypto/rand":                   1,
		"client.go Client.Dicemix github.com/decred/dcrd/crypto/rand.Duration":    1,
		"client.go Client.Dicemix time.Now":                                       1,
		"client.go Client.Run runtime.NumCPU":                                     1,
		"client.go Client.pairSession time.Now":                                   2,
		"client.go Client.prDelay github.com/decred/dcrd/crypto/rand.Duration":    1,
		"client.go Client.prDelay time.Now":                                       1,
		"client.go Client.roots time.Now":                                         1,
		"client.go Client.run github.com/decred/dcrd/crypto/rand.Duration":        1,
		"client.go Client.sendLocalPeerMsgs time.Now":                             1,
		"client.go Client.sendLocalPeerMsgs time.Until":                           1,
		"client.go Client.waitForEpoch time.Now":                                  1,
		"client.go NewClient runtime.NumCPU":                                      1,
		"client.go generateSecp256k1 github.com/decred/dcrd/crypto/rand.Reader":   1,
		"client.go peer.genDicemixKeys github.com/decred/dcrd/crypto/rand.BigInt": 1,
		"client.go peer.genDicemixKeys github.com/decred/dcrd/crypto/rand.Read":   1,
		"client.go peer.msgJitter github.com/decred/dcrd/crypto/rand.Duration":    1,
	},
	"github.com/decred/dcrd/mixing/mixpool": {
		"mixpool.go NewPool time.Now":                                1,
		"mixpool.go Pool.acceptEntry time.Now":                       1,
		"mixpool.go Pool.addOrphan time.Now":                         1,
		"mixpool.go Pool.checkAcceptKE time.Now":                     1,
		"mixpool.go Pool.expireMessagesNow time.Since":               2,
		"mixpool.go Pool.maybeLogRecentMixMsgsNumEvicted time.Now":   1,
		"mixpool.go Pool.maybeLogRecentMixMsgsNumEvicted time.Since": 1,
		"mixpool.go Pool.waitForExpiry time.Now":                     1,
		"observer.go Observer.waitForEpoch time.Now":                 1,
	},
	"github.com/decred/dcrd/txscript/v4": {
		"sigcache.go - import crypto/rand":                  1,
		"sigcache.go createShortTxHashKey crypto/rand.Read": 1,
	},
	"github.com/decred/dcrd/wire": {
		"blockheader.go NewBlockHeader time.Now":         1,
		"common.go - import crypto/rand":                 1,
		"common.go RandomUint64 crypto/rand.Reader":      1,
		"msgversion.go NewMsgVersion time.Now":           1,
		"netaddress.go NewNetAddressIPPort time.Now":     1,
		"netaddressv2.go NewNetAddressV2IPPort time.Now": 1,
	},
	"github.com/decred/slog": {
		"log.go Backend.print time.Now":  1,
		"log.go Backend.printf time.Now": 1,
	},
	"github.com/gorilla/websocket": {
		"conn.go - crypto/rand.Reader":                    1,
		"conn.go - import crypto/rand":                    1,
		"conn.go Conn.SetCloseHandler time.Now":           1,
		"conn.go Conn.SetPingHandler time.Now":            1,
		"conn.go Conn.WriteControl time.Until":            1,
		"conn.go Conn.advanceFrame time.Now":              1,
		"conn.go Conn.handleProtocolError time.Now":       1,
		"server.go Upgrader.Upgrade time.Now":             1,
		"util.go - import crypto/rand":                    1,
		"util.go generateChallengeKey crypto/rand.Reader": 1,
	},
	"github.com/jrick/wsrpc/v2": {
		"rpc.go Client.Close time.Now": 1,
		"rpc.go Client.out time.Now":   1,
		"rpc.go Client.ping time.Now":  1,
		"rpc.go Dial time.Now":         2,
	},
	"github.com/klauspost/cpuid/v2": {
		"os_darwin_arm64.go tryToFillCPUInfoFomSysctl runtime.NumCPU": 2,
		"os_linux_arm64.go detectOS runtime.NumCPU":                   1,
		"os_other_arm64.go detectOS runtime.NumCPU":                   1,
	},
}

// auditDiff compares the sources found in one package with its audit
// entry and returns one line per difference, sorted: a key whose count
// differs, which covers a source added, removed, moved to another file or
// function, or replaced with another.
func auditDiff(found []source, audited map[string]int) []string {
	have := make(map[string]int)
	where := make(map[string][]string)
	for _, s := range found {
		k := s.key()
		have[k]++
		where[k] = append(where[k], fmt.Sprintf("%s:%d", filepath.Base(s.pos.Filename), s.pos.Line))
	}
	var out []string
	for k, n := range have {
		if audited[k] != n {
			out = append(out, fmt.Sprintf("%s: found %d (%s), audited %d",
				k, n, strings.Join(where[k], ", "), audited[k]))
		}
	}
	for k, n := range audited {
		if _, ok := have[k]; !ok {
			out = append(out, fmt.Sprintf("%s: found 0, audited %d", k, n))
		}
	}
	sort.Strings(out)
	return out
}

// auditLiteral formats the sources found in one package as its
// auditedSources entry, for pasting once the hand audit is repeated.
func auditLiteral(path string, found []source) string {
	have := make(map[string]int)
	for _, s := range found {
		have[s.key()]++
	}
	keys := make([]string, 0, len(have))
	for k := range have {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var b strings.Builder
	fmt.Fprintf(&b, "\t%q: {\n", path)
	for _, k := range keys {
		fmt.Fprintf(&b, "\t\t%q: %d,\n", k, have[k])
	}
	b.WriteString("\t},")
	return b.String()
}

// TestDependencyAuditIsCurrent ties the hand audit to the code: it lists
// the packages outside the standard library that the copies under
// internal/ reach (go list -deps on each audit platform), scans every
// non-test file of each the way TestCopiesDrawOnlyThroughTheSeams scans
// the copies, and fails unless each package's sources match its
// auditedSources entry key for key and count for count. A pin move or a
// dependency bump that adds or removes a source, moves one to another
// file or function, replaces one with another, or brings a package with
// sources into reach fails here until the audit is repeated for that
// package. What it cannot see is a change inside a function that keeps
// the function's sources as they were (a clock read moved from one branch
// to another, or a function newly reached through a call): that part of
// the audit is the reasons in the header, which only a reader checks.
func TestDependencyAuditIsCurrent(t *testing.T) {
	dirs := make(map[string]string)
	for _, platform := range auditPlatforms {
		goos, goarch, _ := strings.Cut(platform, "/")
		cmd := exec.Command("go", "list", "-deps",
			"-f", "{{if not .Standard}}{{.ImportPath}} {{.Dir}}{{end}}", "./internal/...")
		cmd.Env = append(os.Environ(), "GOOS="+goos, "GOARCH="+goarch, "CGO_ENABLED=0")
		out, err := cmd.Output()
		if err != nil {
			t.Fatalf("go list -deps for %s: %v", platform, err)
		}
		for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
			path, dir, ok := strings.Cut(line, " ")
			if !ok || strings.HasPrefix(path, selfPath) {
				continue
			}
			dirs[path] = dir
		}
	}
	if len(dirs) == 0 {
		t.Fatal("go list -deps listed no dependencies")
	}
	have := make(map[string][]source)
	for path, dir := range dirs {
		files, err := filepath.Glob(filepath.Join(dir, "*.go"))
		if err != nil {
			t.Fatal(err)
		}
		for _, file := range files {
			if strings.HasSuffix(file, "_test.go") {
				continue
			}
			found, err := sources(file)
			if err != nil {
				t.Fatal(err)
			}
			have[path] = append(have[path], found...)
		}
	}
	for path := range auditedSources {
		if _, ok := dirs[path]; !ok {
			t.Errorf("%s is audited but no longer reached", path)
		}
	}
	paths := make([]string, 0, len(dirs))
	for path := range dirs {
		paths = append(paths, path)
	}
	sort.Strings(paths)
	for _, path := range paths {
		diff := auditDiff(have[path], auditedSources[path])
		if len(diff) == 0 {
			continue
		}
		t.Errorf("%s differs from the audit (repeat the audit for it):\n\t%s\nfound:\n%s",
			path, strings.Join(diff, "\n\t"), auditLiteral(path, have[path]))
	}
}

// TestPackageNamesMatchGoList holds packageNames to the package names go
// list reports, and requires an entry for every package the scans look
// for.
func TestPackageNamesMatchGoList(t *testing.T) {
	var paths []string
	for path := range randomnessImports {
		paths = append(paths, path)
	}
	for path := range bannedSelectors {
		paths = append(paths, path)
	}
	sort.Strings(paths)
	args := append([]string{"list", "-f", "{{.ImportPath}} {{.Name}}"}, paths...)
	out, err := exec.Command("go", args...).Output()
	if err != nil {
		t.Fatalf("go list: %v", err)
	}
	listed := make(map[string]string)
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		path, name, _ := strings.Cut(line, " ")
		listed[path] = name
	}
	for _, path := range paths {
		if listed[path] == "" || packageNames[path] != listed[path] {
			t.Errorf("%s: packageNames has %q, go list says %q", path, packageNames[path], listed[path])
		}
	}
	if len(packageNames) != len(paths) {
		t.Errorf("packageNames has %d entries for %d packages", len(packageNames), len(paths))
	}
}

// writeGo writes a Go file named name with content src into dir and
// returns its path.
func writeGo(t *testing.T, dir, name, src string) string {
	t.Helper()
	p := filepath.Join(dir, name)
	if err := os.WriteFile(p, []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	return p
}

// TestAuditDiffSeesMovedAndReplacedSources holds auditDiff to its claim
// with a package whose number of sources stays the same: a clock read
// moved to another function, a selector replaced with another, a reference
// moved to another file, and the import name of math/rand/v2 (package
// rand, not v2). The first two are the shapes a count alone passes.
func TestAuditDiffSeesMovedAndReplacedSources(t *testing.T) {
	const header = "package wire\n\nimport \"time\"\n\n"
	pin := header + "type BlockHeader struct{}\n\n" +
		"func (h *BlockHeader) BlockHash() {}\n\n" +
		"func NewMsgVersion() { _ = time.Unix(time.Now().Unix(), 0) }\n"
	cases := []struct {
		name, file, src string
		wantDiff        bool
	}{
		{"unchanged", "msgversion.go", pin, false},
		{"moved to another function", "msgversion.go", header + "type BlockHeader struct{}\n\n" +
			"func (h *BlockHeader) BlockHash() { _ = time.Now() }\n\n" +
			"func NewMsgVersion() { _ = time.Unix(0, 0) }\n", true},
		{"replaced with another", "msgversion.go", header + "type BlockHeader struct{}\n\n" +
			"func (h *BlockHeader) BlockHash() {}\n\n" +
			"func NewMsgVersion() { _ = time.Since(time.Time{}) }\n", true},
		{"moved to another file", "blockheader.go", pin, true},
	}
	scan := func(name, src string) []source {
		t.Helper()
		found, err := sources(writeGo(t, t.TempDir(), name, src))
		if err != nil {
			t.Fatal(err)
		}
		return found
	}
	audited := make(map[string]int)
	for _, s := range scan("msgversion.go", pin) {
		audited[s.key()]++
	}
	if len(audited) != 1 || audited["msgversion.go NewMsgVersion time.Now"] != 1 {
		t.Fatalf("pin scan gives %v", audited)
	}
	for _, c := range cases {
		found := scan(c.file, c.src)
		if len(found) != 1 {
			t.Fatalf("%s: %d sources, want 1 (the count alone must not tell)", c.name, len(found))
		}
		if diff := auditDiff(found, audited); (len(diff) > 0) != c.wantDiff {
			t.Errorf("%s: auditDiff gives %q, want a difference: %v", c.name, diff, c.wantDiff)
		}
	}

	v2 := "package p\n\nimport (\n\t\"math/rand/v2\"\n\tmr \"math/rand\"\n)\n\n" +
		"func F() int { return rand.IntN(3) + mr.Intn(3) }\n"
	got := make(map[string]int)
	for _, s := range scan("p.go", v2) {
		got[s.key()]++
	}
	want := map[string]int{
		"p.go - import math/rand/v2": 1,
		"p.go - import math/rand":    1,
		"p.go F math/rand/v2.IntN":   1,
		"p.go F math/rand.Intn":      1,
	}
	if fmt.Sprint(got) != fmt.Sprint(want) {
		t.Errorf("math/rand/v2 scan gives %v, want %v", got, want)
	}

	if _, err := sources(writeGo(t, t.TempDir(), "d.go",
		"package p\n\nimport . \"time\"\n\nfunc F() { _ = Now() }\n")); err == nil {
		t.Error("a dot import of time scans without error")
	}
}
