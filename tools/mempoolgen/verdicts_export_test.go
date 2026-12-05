// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//go:build purse_export

// The mempool harness: it writes dcrd's verdict on every case of a case file
// (crates/purse-txauthor/tests/data/mempool_cases.txt is the first) into a
// verdict file.  It runs as a test inside dcrd's own internal/mempool
// package, so each verdict is what dcrd's TxPool did with the transaction;
// run.sh in this directory arranges that through `go test -overlay` without
// writing into the dcrd tree.
//
// Each case gets a fresh pool from the package's own harness
// (newPoolHarness), changed as follows:
//
//   - chaincfg.SimNetParams();
//   - Policy.MinRelayTxFee 1e4 atoms/kB, dcrd's default relay fee, where the
//     harness sets 1000;
//   - Policy.AcceptNonStd false, so standardness is enforced (a simnet node
//     started with default flags accepts non-standard transactions);
//   - the treasury agenda active or not, as the case says;
//   - the chain tip at the case's height, and the past median time fixed at
//     purseMedianTime instead of the wall clock the harness reads, so the
//     verdicts do not depend on when the harness runs;
//   - every funding transaction of the case added as fake mined outputs at its
//     height and block index 0 (the harness's AddFakeUTXO, which puts a stake
//     transaction's outputs in the stake tree).
//
// Every other policy value is the harness's: MaxSigOpsPerTx
// MaxSigOpsPerBlock/5 (dcrd's own), ancestor tracking on, no signature cache,
// and agendas other than the treasury inactive.  The transaction then goes to
// ProcessTransaction with allowOrphan false and allowHighFees as the case
// says.
//
// Before any of that, every funding transaction goes through
// blockchain.CheckTransaction with the pool's own agenda flags, the check
// ProcessTransaction starts with, and the first one refused gives the case
// the verdict "funding-invalid" instead of a judgment of a spend of outputs
// no block could hold (a regular transaction with a stake-tagged output, a
// malformed stake transaction).  That is the only check a funding
// transaction gets: its own inputs, signatures, fee and placement in a block
// (a vote's ticket and block, a treasury spend's expiry and signature, a
// ticket's price) are never checked.
//
// The case file is line-JSON after "#" comment lines, two of which pin the
// body ("# entries: N", "# body-sha256: hex", the SHA-256 of every
// non-comment line followed by a newline).  A case is
//
//	{"name": string, "treasury": bool, "tip_height": int,
//	 "funding": [{"tx": hex, "height": int}], "tx": hex,
//	 "allow_high_fees": bool, ...}
//
// and other fields are ignored.  The verdict file has the same layout, with
// a "# cases-body-sha256:" line naming the case file's body it was made
// from, and one line per case, in order:
//
//	{"name", "hash": dcrd's transaction hash, "verdict": "accepted"}
//	{"name", "hash", "verdict": "rejected", "kind": the mempool ErrorKind
//	 or "", "chain": the blockchain ErrorKind or "", "error": Error()}
//	{"name", "hash", "verdict": "funding-invalid", "funding": the index of
//	 the funding transaction refused, "kind", "chain", "error": as above,
//	 of CheckTransaction's error}

package mempool

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/internal/blockchain"
	"github.com/decred/dcrd/wire"
)

// purseMinRelayTxFee is dcrd's default minimum relay fee, in atoms/kB.
const purseMinRelayTxFee = 1e4

// purseMedianTime is the past median time every case runs at, in Unix
// seconds: 2026-01-01T00:00:00Z.
const purseMedianTime = 1767225600

type purseFunding struct {
	Tx     string `json:"tx"`
	Height int64  `json:"height"`
}

type purseCase struct {
	Name          string         `json:"name"`
	Treasury      bool           `json:"treasury"`
	TipHeight     int64          `json:"tip_height"`
	Funding       []purseFunding `json:"funding"`
	Tx            string         `json:"tx"`
	AllowHighFees bool           `json:"allow_high_fees"`
}

type purseVerdict struct {
	Name    string  `json:"name"`
	Hash    string  `json:"hash"`
	Verdict string  `json:"verdict"`
	Funding *int    `json:"funding,omitempty"`
	Kind    *string `json:"kind,omitempty"`
	Chain   *string `json:"chain,omitempty"`
	Error   *string `json:"error,omitempty"`
}

// purseBody returns the non-comment, non-empty lines of a vector file and
// their SHA-256, each line followed by a newline.
func purseBody(text string) ([]string, string) {
	var lines []string
	h := sha256.New()
	for _, l := range strings.Split(text, "\n") {
		if l == "" || strings.HasPrefix(l, "#") {
			continue
		}
		lines = append(lines, l)
		h.Write([]byte(l))
		h.Write([]byte("\n"))
	}
	return lines, hex.EncodeToString(h.Sum(nil))
}

// purseHeader returns the value of the comment line that starts with key.
func purseHeader(text, key string) (string, bool) {
	for _, l := range strings.Split(text, "\n") {
		if v, ok := strings.CutPrefix(l, key); ok {
			return strings.TrimSpace(v), true
		}
	}
	return "", false
}

func purseDecodeTx(s string) (*wire.MsgTx, error) {
	b, err := hex.DecodeString(s)
	if err != nil {
		return nil, err
	}
	var tx wire.MsgTx
	r := bytes.NewReader(b)
	if err := tx.Deserialize(r); err != nil {
		return nil, err
	}
	if r.Len() != 0 {
		return nil, fmt.Errorf("%d bytes after the transaction", r.Len())
	}
	return &tx, nil
}

// purseRefuse fills v with the verdict and the kinds and text of err.
func purseRefuse(v *purseVerdict, verdict string, err error) {
	var kind ErrorKind
	var chainKind blockchain.ErrorKind
	k, ck, text := "", "", err.Error()
	if errors.As(err, &kind) {
		k = string(kind)
	}
	if errors.As(err, &chainKind) {
		ck = string(chainKind)
	}
	v.Verdict, v.Kind, v.Chain, v.Error = verdict, &k, &ck, &text
}

// purseVerdictFor runs one case on a fresh pool.
func purseVerdictFor(c *purseCase) (*purseVerdict, error) {
	harness, _, err := newPoolHarness(chaincfg.SimNetParams())
	if err != nil {
		return nil, err
	}
	harness.txPool.cfg.Policy.MinRelayTxFee = purseMinRelayTxFee
	harness.txPool.cfg.Policy.AcceptNonStd = false
	harness.SetTreasuryAgendaActive(c.Treasury)
	harness.chain.SetHeight(c.TipHeight)
	harness.chain.SetPastMedianTime(time.Unix(purseMedianTime, 0))
	msgTx, err := purseDecodeTx(c.Tx)
	if err != nil {
		return nil, fmt.Errorf("tx: %w", err)
	}
	tx := dcrutil.NewTx(msgTx)
	v := &purseVerdict{Name: c.Name, Hash: tx.Hash().String()}

	// The flags ProcessTransaction checks the case's transaction with.
	flags, err := harness.txPool.determineCheckTxFlags()
	if err != nil {
		return nil, err
	}
	funding := make([]*wire.MsgTx, 0, len(c.Funding))
	for i, f := range c.Funding {
		ftx, err := purseDecodeTx(f.Tx)
		if err != nil {
			return nil, fmt.Errorf("funding %d: %w", i, err)
		}
		err = blockchain.CheckTransaction(ftx, harness.txPool.cfg.ChainParams,
			flags)
		if err != nil {
			v.Funding = &i
			purseRefuse(v, "funding-invalid", err)
			return v, nil
		}
		funding = append(funding, ftx)
	}
	for i, ftx := range funding {
		harness.AddFakeUTXO(dcrutil.NewTx(ftx), c.Funding[i].Height, 0)
	}

	accepted, err := harness.txPool.ProcessTransaction(tx, false,
		c.AllowHighFees, 0)
	if err != nil {
		purseRefuse(v, "rejected", err)
		return v, nil
	}
	if len(accepted) != 1 || !harness.txPool.HaveTransaction(tx.Hash()) {
		return nil, fmt.Errorf("accepted %d transactions; in the pool: %v",
			len(accepted), harness.txPool.HaveTransaction(tx.Hash()))
	}
	v.Verdict = "accepted"
	return v, nil
}

// purseAbout is the verdict file's description, wrapped at 78 columns.
const purseAbout = `# dcrd internal/mempool verdicts on the cases of %s.
#
# Every line is the verdict of dcrd's TxPool at %s
# (internal/mempool's own test harness, run through tools/mempoolgen/run.sh)
# on the case of the same name: a fresh pool on simnet with
# MinRelayTxFee 1e4 atoms/kB, AcceptNonStd false, the treasury agenda as the
# case says, the tip at the case's height, past median time %d,
# and the case's funding transactions as fake mined outputs;
# ProcessTransaction(allowOrphan false, allowHighFees as the case says).
# "funding-invalid": blockchain.CheckTransaction refused the case's funding
# transaction "funding", so the transaction under test was not judged.
# tools/mempoolgen/verdicts_export_test.go describes the fields.
`

func TestPurseMempoolVerdicts(t *testing.T) {
	in, out := os.Getenv("PURSE_MEMPOOL_CASES"), os.Getenv("PURSE_MEMPOOL_VERDICTS")
	if in == "" || out == "" {
		t.Skip("PURSE_MEMPOOL_CASES and PURSE_MEMPOOL_VERDICTS are not set")
	}
	raw, err := os.ReadFile(in)
	if err != nil {
		t.Fatal(err)
	}
	text := string(raw)
	lines, bodyHash := purseBody(text)
	if n, ok := purseHeader(text, "# entries:"); !ok || n != strconv.Itoa(len(lines)) {
		t.Fatalf("%s: %d entries, header says %q", in, len(lines), n)
	}
	if h, ok := purseHeader(text, "# body-sha256:"); !ok || h != bodyHash {
		t.Fatalf("%s: body hash %s, header says %q", in, bodyHash, h)
	}

	var body bytes.Buffer
	enc := json.NewEncoder(&body)
	enc.SetEscapeHTML(false)
	names := make(map[string]bool, len(lines))
	for i, l := range lines {
		var c purseCase
		if err := json.Unmarshal([]byte(l), &c); err != nil {
			t.Fatalf("%s: case %d: %v", in, i, err)
		}
		if c.Name == "" || names[c.Name] {
			t.Fatalf("%s: case %d: empty or repeated name %q", in, i, c.Name)
		}
		names[c.Name] = true
		v, err := purseVerdictFor(&c)
		if err != nil {
			t.Fatalf("%s: case %s: %v", in, c.Name, err)
		}
		if err := enc.Encode(v); err != nil {
			t.Fatal(err)
		}
	}
	_, verdictHash := purseBody(body.String())

	f, err := os.Create(out)
	if err != nil {
		t.Fatal(err)
	}
	rev := os.Getenv("PURSE_MEMPOOL_REV")
	if rev == "" {
		rev = "commit 46e9df48109a"
	}
	w := bufio.NewWriter(f)
	fmt.Fprintf(w, purseAbout, filepath.Base(in), rev, int64(purseMedianTime))
	fmt.Fprintf(w, "# cases-body-sha256: %s\n", bodyHash)
	fmt.Fprintf(w, "# entries: %d\n", len(lines))
	fmt.Fprintf(w, "# body-sha256: %s\n", verdictHash)
	w.Write(body.Bytes())
	if err := w.Flush(); err != nil {
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
}
