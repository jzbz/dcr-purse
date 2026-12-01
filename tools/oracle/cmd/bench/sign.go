// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The signing workloads (ADR-0014's Phase 4 row, "signing"), as
// purse-bench's `sign` group: Wallet.SignTransaction over transactions
// spending 1, 2 and 16 P2PKH outputs the wallet holds, CreateSignature of
// one input, SignHashes of four hashes, SignMessage and VerifyMessage.
//
// They call the upstream wallet package (decred.org/dcrwallet/v5/wallet at
// the parity pin, over its bdb driver), the code dcrwallet runs, not the
// oracle's copy under cmd/oprunner/internal/wallet: the copy's seams (the
// injected clock and random stream) exist for byte-identical records, which
// signing does not need (RFC 6979 signatures draw nothing), Go's internal
// package rule keeps the copy out of this command, and the upstream package
// is what a measurement against dcrwallet should time.
//
// The fixture is built outside every timed loop, as on the Rust side: a
// simnet wallet (its scrypt cost is negligible; signing does not depend on
// the network) created from the bytes 0 to 31 in a bdb file under the
// temporary directory, opened and unlocked; the first 16 (4 in smoke mode)
// external addresses of account 0; and for each, an unmined transaction
// paying it, recorded with AddTransaction, its previous outpoint and value
// drawn from SplitMix64. The directory is removed at the end.

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"

	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
)

// signInputCounts is the number of P2PKH inputs of the transactions the
// three sign.tx_* workloads sign: 1, 2 and 16 (1, 2 and 4 in smoke mode),
// as purse-bench's sign_input_counts.
func signInputCounts() [3]int {
	if cfg.smoke {
		return [3]int{1, 2, 4}
	}
	return [3]int{1, 2, 16}
}

// signHashCount is the number of hashes sign.hashes_4 signs in one call.
const signHashCount = 4

// signFeePerInput is the fee each input of a signed transaction pays.
const signFeePerInput = 10000

func p2pkhScript(hash []byte, params *chaincfg.Params) []byte {
	a, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(hash, params)
	must(err)
	_, s := a.PaymentScript()
	return s
}

type funded struct {
	hash  chainhash.Hash
	value int64
}

// signSpend is a transaction spending output 0 of each of the first n
// funding transactions, paying half of their value to payee and the rest,
// less signFeePerInput per input, to change, with empty signature scripts.
func signSpend(funding []funded, n int, payee, change []byte) *wire.MsgTx {
	params := chaincfg.SimNetParams()
	tx := wire.NewMsgTx()
	var total int64
	for _, f := range funding[:n] {
		tx.AddTxIn(&wire.TxIn{
			PreviousOutPoint: wire.OutPoint{Hash: f.hash, Index: 0, Tree: 0},
			Sequence:         wire.MaxTxInSequenceNum,
			ValueIn:          f.value,
			BlockHeight:      0,
			BlockIndex:       wire.NullBlockIndex,
		})
		total += f.value
	}
	pay := total / 2
	tx.AddTxOut(&wire.TxOut{Value: pay, Version: 0, PkScript: p2pkhScript(payee, params)})
	tx.AddTxOut(&wire.TxOut{
		Value:    total - pay - signFeePerInput*int64(n),
		Version:  0,
		PkScript: p2pkhScript(change, params),
	})
	return tx
}

func signWorkloads() {
	counts := signInputCounts()
	txNames := make([]string, len(counts))
	for i, n := range counts {
		txNames[i] = fmt.Sprintf("sign.tx_%d", n)
	}
	names := append(append([]string(nil), txNames...),
		"sign.create_signature", "sign.hashes_4", "sign.message", "sign.verify_message")
	if !anySelected(names...) {
		return
	}
	ctx := context.Background()
	params := chaincfg.SimNetParams()
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(i)
	}
	dir, err := os.MkdirTemp("", "purse-bench-sign-")
	must(err)
	defer os.RemoveAll(dir)
	db, err := wallet.CreateDB("bdb", filepath.Join(dir, "wallet.db"))
	must(err)
	defer db.Close()
	// Fresh slices each time: the wallet may clear a passphrase it is given.
	must(wallet.Create(ctx, db, []byte(wallet.InsecurePubPassphrase), []byte("private"), seed, params))
	w, err := wallet.Open(ctx, &wallet.Config{
		DB:            db,
		PubPassphrase: []byte(wallet.InsecurePubPassphrase),
		GapLimit:      20,
		RelayFee:      dcrutil.Amount(1e5),
		Params:        params,
	})
	must(err)
	must(w.Unlock(ctx, []byte("private"), nil))
	nAddrs := counts[2]
	addrs := make([]stdaddr.Address, nAddrs)
	scripts := make([][]byte, nAddrs)
	addrStrings := make([]string, nAddrs)
	for i := range addrs {
		addrs[i], err = w.NewExternalAddress(ctx, 0)
		must(err)
		_, scripts[i] = addrs[i].PaymentScript()
		addrStrings[i] = addrs[i].String()
	}

	rng := splitMix(0x7369_676e)
	payee := rng.bytes(20)
	change := rng.bytes(20)
	funding := make([]funded, nAddrs)
	fundingHex := make([]string, nAddrs)
	for i := range funding {
		var prev chainhash.Hash
		rng.fill(prev[:])
		value := int64(100000000 + rng.next()%100000000)
		tx := wire.NewMsgTx()
		tx.AddTxIn(&wire.TxIn{
			PreviousOutPoint: wire.OutPoint{Hash: prev, Index: uint32(i), Tree: 0},
			Sequence:         wire.MaxTxInSequenceNum,
			ValueIn:          value + signFeePerInput,
			BlockHeight:      0,
			BlockIndex:       wire.NullBlockIndex,
			SignatureScript:  []byte{0x51},
		})
		tx.AddTxOut(&wire.TxOut{Value: value, Version: 0, PkScript: scripts[i]})
		must(w.AddTransaction(ctx, tx, nil))
		b, err := tx.Bytes()
		must(err)
		fundingHex[i] = hex.EncodeToString(b)
		funding[i] = funded{tx.TxHash(), value}
	}
	check("sign.addresses_sha256", sha256Lines(addrStrings))
	check("sign.funding_sha256", sha256Lines(fundingHex))

	// SignTransaction: the wallet's keys and the previous scripts the store
	// holds (no supplied script, key or redeem script), SigHashAll. Each
	// call starts from empty signature scripts, as the CHECK's did.
	signAll := func(tx *wire.MsgTx) {
		for _, in := range tx.TxIn {
			in.SignatureScript = nil
		}
		sigErrs, err := w.SignTransaction(ctx, tx, txscript.SigHashAll, nil, nil, nil)
		if len(sigErrs) != 0 {
			panic(fmt.Sprintf("SignTransaction: %v", sigErrs))
		}
		must(err)
	}
	for i, n := range counts {
		tx := signSpend(funding, n, payee, change)
		signAll(tx)
		b, err := tx.Bytes()
		must(err)
		sum := sha256.Sum256(b)
		check(txNames[i]+"_sha256", hex.EncodeToString(sum[:]))
		bench(txNames[i], func(k uint64) uint64 {
			var x uint64
			for j := uint64(0); j < k; j++ {
				signAll(tx)
				x ^= uint64(tx.TxIn[0].SignatureScript[5])
			}
			return x
		})
	}

	// CreateSignature: the last input of the two-input transaction.
	tx2 := signSpend(funding, counts[1], payee, change)
	idx := counts[1] - 1
	create := func() ([]byte, []byte) {
		sig, pub, err := w.CreateSignature(ctx, tx2, uint32(idx), addrs[idx], txscript.SigHashAll, scripts[idx])
		must(err)
		return sig, pub
	}
	sig, pub := create()
	check("sign.create_signature", hex.EncodeToString(sig)+":"+hex.EncodeToString(pub))
	bench("sign.create_signature", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			s, _ := create()
			x ^= uint64(s[5])
		}
		return x
	})

	// SignHashes: signHashCount drawn 32-byte hashes, by the first
	// address's key.
	hashes := make([][]byte, signHashCount)
	for i := range hashes {
		hashes[i] = rng.bytes(32)
	}
	sigs, pub, err := w.SignHashes(ctx, hashes, addrs[0])
	must(err)
	lines := make([]string, 0, len(sigs)+1)
	for _, s := range sigs {
		lines = append(lines, hex.EncodeToString(s))
	}
	lines = append(lines, hex.EncodeToString(pub))
	check("sign.hashes_sha256", sha256Lines(lines))
	bench("sign.hashes_4", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			sigs, _, err := w.SignHashes(ctx, hashes, addrs[0])
			must(err)
			x ^= uint64(sigs[0][5])
		}
		return x
	})

	// SignMessage and VerifyMessage: a drawn message, the first address.
	msg := "purse-bench " + hex.EncodeToString(rng.bytes(16))
	msgSig, err := w.SignMessage(ctx, msg, addrs[0])
	must(err)
	verified, err := wallet.VerifyMessage(msg, addrs[0], msgSig, params)
	must(err)
	check("sign.message", hex.EncodeToString(msgSig))
	check("sign.verify_message", verified)
	bench("sign.message", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			s, err := w.SignMessage(ctx, msg, addrs[0])
			must(err)
			x ^= uint64(s[1])
		}
		return x
	})
	bench("sign.verify_message", func(k uint64) uint64 {
		var x uint64
		for j := uint64(0); j < k; j++ {
			ok, err := wallet.VerifyMessage(msg, addrs[0], msgSig, params)
			must(err)
			if !ok {
				panic("VerifyMessage")
			}
			x ^= 1
		}
		return x
	})
}
