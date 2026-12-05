// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The transaction-creation workloads (ADR-0014's Phase 4 row, "createtx end
// to end"), as purse-bench's `createtx` group: NewUnsignedTransaction
// (default 1-input selection over a 200-UTXO pool and OutputSelectionAlgorithmAll
// over 16 UTXOs), end-to-end SendOutputs (1 input from 200 UTXOs and 16
// inputs from 16 UTXOs), and end-to-end SendOutputsToTreasury (v3 OP_TADD
// with treasury change), through upstream decred.org/dcrwallet/v5/wallet
// over its bdb driver.
//
// Each SendOutputs / SendOutputsToTreasury call runs the full wallet path:
// output rules, UTXO selection, change derivation, fee/change sizing, RFC
// 6979 signing, txscript input verification, durable database commit
// (recordAuthoredTx), and NetworkBackend.PublishTransactions to an in-memory
// no-op backend. Outside the timed interval, AbandonTransaction removes the
// unmined transaction so every timed call sees the exact same UTXO pool and
// database size (no UTXO exhaustion and no calibration-dependent DB growth).
//
// A dedicated single-UTXO wallet runs deterministic end-to-end SendOutputs
// (exact fee, no change) and SendOutputsToTreasury (with treasury change,
// randomizeChangeIdx false) outside the timed loops and emits the SHA-256
// of their full serialized transactions so the driver verifies Go and Rust
// produce byte-identical signed transactions end to end.

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"

	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/txsizes"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
)

const (
	createtxRelayFee     = dcrutil.Amount(10000)
	createtxPoolValue    = int64(1000000000) // 10 DCR per pool UTXO
	createtxMultiValue   = int64(100000000)  // 1 DCR per multi-input UTXO
	createtxPayAmount    = int64(100000)     // 0.001 DCR
	createtxAllPayAmount = int64(50000000)   // 0.5 DCR
)

func createtxPoolSize() int {
	if cfg.smoke {
		return 32
	}
	return 200
}

func createtxMultiInputs() int {
	if cfg.smoke {
		return 4
	}
	return 16
}

// fixedChangeSource supplies a fixed P2PKH script so NewUnsignedTransaction
// does not write to the database across calibrated repetitions.
type fixedChangeSource struct {
	script []byte
}

func (s *fixedChangeSource) Script() ([]byte, uint16, error) {
	return s.script, 0, nil
}

func (s *fixedChangeSource) ScriptSize() int {
	return len(s.script)
}

// benchBackend is a minimal in-memory NetworkBackend for createtx benchmarks:
// PublishTransactions and LoadTxFilter succeed without I/O, and capture can
// be enabled outside timed loops to inspect the published transaction bytes.
type benchBackend struct {
	wallet.NetworkBackend
	capture bool
	last    *wire.MsgTx
}

func (b *benchBackend) PublishTransactions(_ context.Context, txs ...*wire.MsgTx) error {
	if b.capture && len(txs) > 0 {
		b.last = txs[len(txs)-1]
	}
	return nil
}

func (b *benchBackend) LoadTxFilter(_ context.Context, _ bool, _ []stdaddr.Address, _ []wire.OutPoint) error {
	return nil
}

func (b *benchBackend) Synced(_ context.Context) (bool, int32) {
	return true, 0
}

func (b *benchBackend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return ctx, func() {}
}

func openCreatetxWallet(ctx context.Context, dbPath string, seed []byte, params *chaincfg.Params, backend *benchBackend) (*wallet.Wallet, func()) {
	db, err := wallet.CreateDB("bdb", dbPath)
	must(err)
	must(wallet.Create(ctx, db, []byte(wallet.InsecurePubPassphrase), []byte("private"), seed, params))
	w, err := wallet.Open(ctx, &wallet.Config{
		DB:            db,
		PubPassphrase: []byte(wallet.InsecurePubPassphrase),
		GapLimit:      20,
		RelayFee:      createtxRelayFee,
		Params:        params,
	})
	must(err)
	must(w.Unlock(ctx, []byte("private"), nil))
	w.SetNetworkBackend(backend)
	return w, func() { _ = db.Close() }
}

func recordCreatetxFunding(ctx context.Context, w *wallet.Wallet, rng *splitMix, index uint32, value int64, script []byte) (chainhash.Hash, string) {
	var prev chainhash.Hash
	rng.fill(prev[:])
	tx := wire.NewMsgTx()
	tx.AddTxIn(&wire.TxIn{
		PreviousOutPoint: wire.OutPoint{Hash: prev, Index: index, Tree: 0},
		Sequence:         wire.MaxTxInSequenceNum,
		ValueIn:          value + int64(createtxRelayFee),
		BlockHeight:      0,
		BlockIndex:       wire.NullBlockIndex,
		SignatureScript:  []byte{0x51},
	})
	tx.AddTxOut(&wire.TxOut{Value: value, Version: 0, PkScript: script})
	must(w.AddTransaction(ctx, tx, nil))
	b, err := tx.Bytes()
	must(err)
	return tx.TxHash(), hex.EncodeToString(b)
}

func createtxWorkloads() {
	poolSize := createtxPoolSize()
	multiN := createtxMultiInputs()
	sendMultiName := fmt.Sprintf("createtx.send_%d", multiN)
	names := []string{
		"createtx.unsigned_1",
		"createtx.unsigned_all",
		"createtx.send_1",
		sendMultiName,
		"createtx.send_treasury",
	}
	if !anySelected(names...) {
		return
	}

	ctx := context.Background()
	params := chaincfg.SimNetParams()
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(i)
	}
	dir, err := os.MkdirTemp("", "purse-bench-createtx-")
	must(err)
	defer os.RemoveAll(dir)

	poolBackend := &benchBackend{}
	wPool, closePool := openCreatetxWallet(ctx, filepath.Join(dir, "pool.db"), seed, params, poolBackend)
	defer closePool()

	multiBackend := &benchBackend{}
	wMulti, closeMulti := openCreatetxWallet(ctx, filepath.Join(dir, "multi.db"), seed, params, multiBackend)
	defer closeMulti()

	exactBackend := &benchBackend{capture: true}
	wExact, closeExact := openCreatetxWallet(ctx, filepath.Join(dir, "exact.db"), seed, params, exactBackend)
	defer closeExact()

	var allAddrs []string
	poolScripts := make([][]byte, multiN)
	for i := range poolScripts {
		a, err := wPool.NewExternalAddress(ctx, 0)
		must(err)
		_, poolScripts[i] = a.PaymentScript()
		allAddrs = append(allAddrs, a.String())
	}
	multiScripts := make([][]byte, multiN)
	for i := range multiScripts {
		a, err := wMulti.NewExternalAddress(ctx, 0)
		must(err)
		_, multiScripts[i] = a.PaymentScript()
		allAddrs = append(allAddrs, a.String())
	}
	exactAddr, err := wExact.NewExternalAddress(ctx, 0)
	must(err)
	_, exactScript := exactAddr.PaymentScript()
	allAddrs = append(allAddrs, exactAddr.String())

	rng := splitMix(0x6372_6561)
	payee := rng.bytes(20)
	fixedChange := rng.bytes(20)
	payeeScript := p2pkhScript(payee, params)
	changeSrc := &fixedChangeSource{script: p2pkhScript(fixedChange, params)}

	fundingHex := make([]string, 0, poolSize+multiN+1)
	for i := 0; i < poolSize; i++ {
		_, h := recordCreatetxFunding(ctx, wPool, &rng, uint32(i), createtxPoolValue, poolScripts[i%multiN])
		fundingHex = append(fundingHex, h)
	}
	for i := 0; i < multiN; i++ {
		_, h := recordCreatetxFunding(ctx, wMulti, &rng, uint32(i), createtxMultiValue, multiScripts[i])
		fundingHex = append(fundingHex, h)
	}
	_, hExact := recordCreatetxFunding(ctx, wExact, &rng, 0, createtxMultiValue, exactScript)
	fundingHex = append(fundingHex, hExact)

	check("createtx.addresses_sha256", sha256Lines(allAddrs))
	check("createtx.funding_sha256", sha256Lines(fundingHex))

	// Deterministic end-to-end cross-checks on the 1-UTXO wallet:
	// (1) SendOutputs with exact fee (no change -> no random selection or change shuffle);
	// (2) SendOutputsToTreasury (1 UTXO, randomizeChangeIdx false -> byte-identical).
	exactOutTemplate := []*wire.TxOut{{Value: 1, Version: 0, PkScript: payeeScript}}
	exactFee := txrules.FeeForSerializeSize(
		createtxRelayFee,
		txsizes.EstimateSerializeSize([]int{txsizes.RedeemP2PKHSigScriptSize}, exactOutTemplate, txsizes.P2PKHPkScriptSize),
	)
	exactPayOuts := []*wire.TxOut{{Value: createtxMultiValue - int64(exactFee), Version: 0, PkScript: payeeScript}}
	exactHash, err := wExact.SendOutputs(ctx, exactPayOuts, 0, 0, 0)
	must(err)
	if exactBackend.last == nil || exactBackend.last.TxHash() != *exactHash {
		panic("exact SendOutputs did not publish expected tx")
	}
	exactBytes, err := exactBackend.last.Bytes()
	must(err)
	exactSum := sha256.Sum256(exactBytes)
	check("createtx.send_exact_sha256", hex.EncodeToString(exactSum[:]))
	must(wExact.AbandonTransaction(ctx, exactHash))

	taddOuts := []*wire.TxOut{{Value: createtxPayAmount, Version: 0, PkScript: []byte{txscript.OP_TADD}}}
	exactBackend.last = nil
	exactTAddHash, err := wExact.SendOutputsToTreasury(ctx, taddOuts, 0, 0, 0)
	must(err)
	if exactBackend.last == nil || exactBackend.last.TxHash() != *exactTAddHash {
		panic("exact SendOutputsToTreasury did not publish expected tx")
	}
	exactTAddBytes, err := exactBackend.last.Bytes()
	must(err)
	exactTAddSum := sha256.Sum256(exactTAddBytes)
	check("createtx.send_treasury_exact_sha256", hex.EncodeToString(exactTAddSum[:]))

	// 1. createtx.unsigned_1: NewUnsignedTransaction (Default) over poolSize UTXOs.
	payOuts := []*wire.TxOut{{Value: createtxPayAmount, Version: 0, PkScript: payeeScript}}
	atx1, err := wPool.NewUnsignedTransaction(ctx, payOuts, createtxRelayFee, 0, 0, wallet.OutputSelectionAlgorithmDefault, changeSrc, nil)
	must(err)
	if len(atx1.Tx.TxIn) != 1 || len(atx1.Tx.TxOut) != 2 {
		panic(fmt.Sprintf("unsigned_1: got %d inputs, %d outputs", len(atx1.Tx.TxIn), len(atx1.Tx.TxOut)))
	}
	check("createtx.unsigned_1_summary", fmt.Sprintf("in=%d,out=%d,total_in=%d,change=%d",
		len(atx1.Tx.TxIn), len(atx1.Tx.TxOut), atx1.TotalInput, atx1.Tx.TxOut[atx1.ChangeIndex].Value))
	bench("createtx.unsigned_1", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			a, err := wPool.NewUnsignedTransaction(ctx, payOuts, createtxRelayFee, 0, 0, wallet.OutputSelectionAlgorithmDefault, changeSrc, nil)
			must(err)
			x ^= uint64(a.TotalInput) ^ uint64(len(a.Tx.TxOut))
		}
		return x
	})

	// 2. createtx.unsigned_all: NewUnsignedTransaction (All) sweeping multiN UTXOs.
	allOuts := []*wire.TxOut{{Value: createtxAllPayAmount, Version: 0, PkScript: payeeScript}}
	atxAll, err := wMulti.NewUnsignedTransaction(ctx, allOuts, createtxRelayFee, 0, 0, wallet.OutputSelectionAlgorithmAll, changeSrc, nil)
	must(err)
	if len(atxAll.Tx.TxIn) != multiN || len(atxAll.Tx.TxOut) != 2 {
		panic(fmt.Sprintf("unsigned_all: got %d inputs, %d outputs", len(atxAll.Tx.TxIn), len(atxAll.Tx.TxOut)))
	}
	check("createtx.unsigned_all_summary", fmt.Sprintf("in=%d,out=%d,total_in=%d,change=%d",
		len(atxAll.Tx.TxIn), len(atxAll.Tx.TxOut), atxAll.TotalInput, atxAll.Tx.TxOut[atxAll.ChangeIndex].Value))
	bench("createtx.unsigned_all", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			a, err := wMulti.NewUnsignedTransaction(ctx, allOuts, createtxRelayFee, 0, 0, wallet.OutputSelectionAlgorithmAll, changeSrc, nil)
			must(err)
			x ^= uint64(a.TotalInput) ^ uint64(len(a.Tx.TxIn))
		}
		return x
	})

	// 3. createtx.send_1: full end-to-end SendOutputs (1 input from poolSize UTXOs).
	poolBackend.capture = true
	poolBackend.last = nil
	h1, err := wPool.SendOutputs(ctx, payOuts, 0, 0, 0)
	must(err)
	tx1 := poolBackend.last
	if tx1 == nil || len(tx1.TxIn) != 1 || len(tx1.TxOut) != 2 {
		panic(fmt.Sprintf("send_1: unexpected tx %v", tx1))
	}
	check("createtx.send_1_shape", fmt.Sprintf("v%d:in=%d,out=%d", tx1.Version, len(tx1.TxIn), len(tx1.TxOut)))
	must(wPool.AbandonTransaction(ctx, h1))
	poolBackend.capture = false
	poolBackend.last = nil

	benchWithTeardown("createtx.send_1",
		func() (*chainhash.Hash, uint64) {
			h, err := wPool.SendOutputs(ctx, payOuts, 0, 0, 0)
			must(err)
			return h, uint64(h[0])
		},
		func(h *chainhash.Hash) {
			must(wPool.AbandonTransaction(ctx, h))
		},
	)

	// 4. createtx.send_16 (send_4 in smoke): full end-to-end SendOutputs using all multiN inputs.
	multiPay := int64(multiN-1)*createtxMultiValue + createtxAllPayAmount
	multiPayOuts := []*wire.TxOut{{Value: multiPay, Version: 0, PkScript: payeeScript}}
	multiBackend.capture = true
	multiBackend.last = nil
	hm, err := wMulti.SendOutputs(ctx, multiPayOuts, 0, 0, 0)
	must(err)
	txm := multiBackend.last
	if txm == nil || len(txm.TxIn) != multiN || len(txm.TxOut) != 2 {
		panic(fmt.Sprintf("%s: unexpected tx %v", sendMultiName, txm))
	}
	check(sendMultiName+"_shape", fmt.Sprintf("v%d:in=%d,out=%d", txm.Version, len(txm.TxIn), len(txm.TxOut)))
	must(wMulti.AbandonTransaction(ctx, hm))
	multiBackend.capture = false
	multiBackend.last = nil

	benchWithTeardown(sendMultiName,
		func() (*chainhash.Hash, uint64) {
			h, err := wMulti.SendOutputs(ctx, multiPayOuts, 0, 0, 0)
			must(err)
			return h, uint64(h[0])
		},
		func(h *chainhash.Hash) {
			must(wMulti.AbandonTransaction(ctx, h))
		},
	)

	// 5. createtx.send_treasury: full end-to-end SendOutputsToTreasury (v3 OP_TADD + change).
	poolBackend.capture = true
	poolBackend.last = nil
	ht, err := wPool.SendOutputsToTreasury(ctx, taddOuts, 0, 0, 0)
	must(err)
	txt := poolBackend.last
	if txt == nil || txt.Version != 3 || len(txt.TxIn) != 1 || len(txt.TxOut) != 2 {
		panic(fmt.Sprintf("send_treasury: unexpected tx %v", txt))
	}
	check("createtx.send_treasury_shape", fmt.Sprintf("v%d:in=%d,out=%d", txt.Version, len(txt.TxIn), len(txt.TxOut)))
	must(wPool.AbandonTransaction(ctx, ht))
	poolBackend.capture = false
	poolBackend.last = nil

	benchWithTeardown("createtx.send_treasury",
		func() (*chainhash.Hash, uint64) {
			h, err := wPool.SendOutputsToTreasury(ctx, taddOuts, 0, 0, 0)
			must(err)
			return h, uint64(h[0])
		},
		func(h *chainhash.Hash) {
			must(wPool.AbandonTransaction(ctx, h))
		},
	)
}
