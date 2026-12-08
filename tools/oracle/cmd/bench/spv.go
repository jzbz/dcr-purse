// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Phase 10 SPV sync and rescan workloads (ADR-0014 §4 Phase 10 row),
// mirroring crates/purse-bench/src/spv.rs input-for-input and
// check-for-check over dcrwallet's p2p.LocalPeer, spv.Syncer, and wallet.Wallet.
package main

import (
	"context"
	"encoding/hex"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/p2p"
	"decred.org/dcrwallet/v5/spv"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/udb"
	"github.com/decred/dcrd/addrmgr/v3"
	"github.com/decred/dcrd/chaincfg/v3"
)

type spvBenchConfig struct {
	peers       []string
	network     string
	params      *chaincfg.Params
	birthHeight uint32
	rescanFrom  int32
	seed        []byte
	rttMs       uint64
	bwKbps      uint64
	skipWarmup  bool
}

func loadSPVBenchConfig() *spvBenchConfig {
	var peers []string
	if raw := strings.TrimSpace(os.Getenv("PURSE_BENCH_SPV_PEERS")); raw != "" {
		for _, tok := range strings.Split(raw, ",") {
			if t := strings.TrimSpace(tok); t != "" {
				peers = append(peers, t)
			}
		}
	}
	netName := os.Getenv("PURSE_BENCH_SPV_NETWORK")
	if netName == "" {
		netName = "simnet"
	}
	var params *chaincfg.Params
	switch netName {
	case "simnet":
		params = chaincfg.SimNetParams()
	case "testnet3":
		params = chaincfg.TestNet3Params()
	default:
		panic(fmt.Sprintf("unsupported PURSE_BENCH_SPV_NETWORK=%q", netName))
	}
	if len(peers) == 0 && netName != "testnet3" {
		panic("PURSE_BENCH_SPV_PEERS must be set for non-testnet3 SPV benchmarks")
	}
	var birthHeight uint32
	if s := os.Getenv("PURSE_BENCH_SPV_BIRTH_HEIGHT"); s != "" {
		v, err := strconv.ParseUint(s, 10, 32)
		if err != nil {
			panic(fmt.Sprintf("PURSE_BENCH_SPV_BIRTH_HEIGHT: %v", err))
		}
		birthHeight = uint32(v)
	}
	rescanFrom := int32(birthHeight)
	if s := os.Getenv("PURSE_BENCH_SPV_RESCAN_FROM"); s != "" {
		v, err := strconv.ParseInt(s, 10, 32)
		if err != nil {
			panic(fmt.Sprintf("PURSE_BENCH_SPV_RESCAN_FROM: %v", err))
		}
		rescanFrom = int32(v)
	}
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(i)
	}
	if s := strings.TrimSpace(os.Getenv("PURSE_BENCH_SPV_SEED_HEX")); s != "" {
		var err error
		seed, err = hex.DecodeString(s)
		if err != nil || len(seed) != 32 {
			panic(fmt.Sprintf("PURSE_BENCH_SPV_SEED_HEX must be 64 hex chars: %v", err))
		}
	}
	var rttMs uint64
	if s := os.Getenv("PURSE_BENCH_SPV_RTT_MS"); s != "" {
		if v, err := strconv.ParseUint(s, 10, 64); err == nil {
			rttMs = v
		}
	}
	var bwKbps uint64
	if s := os.Getenv("PURSE_BENCH_SPV_BW_KBPS"); s != "" {
		if v, err := strconv.ParseUint(s, 10, 64); err == nil {
			bwKbps = v
		}
	}
	skipEnv := os.Getenv("PURSE_BENCH_SPV_SKIP_WARMUP")
	skipWarmup := skipEnv == "1" || strings.EqualFold(skipEnv, "true")

	return &spvBenchConfig{
		peers:       peers,
		network:     netName,
		params:      params,
		birthHeight: birthHeight,
		rescanFrom:  rescanFrom,
		seed:        seed,
		rttMs:       rttMs,
		bwKbps:      bwKbps,
		skipWarmup:  skipWarmup,
	}
}

func createFreshSPVWallet(dbPath string, c *spvBenchConfig) (wallet.DB, *wallet.Wallet) {
	pubPass := []byte("public")
	privPass := []byte("private")
	db, err := wallet.CreateDB("bdb", dbPath)
	if err != nil {
		panic(fmt.Sprintf("CreateDB: %v", err))
	}
	if err := wallet.Create(context.Background(), db, pubPass, privPass, c.seed, c.params); err != nil {
		_ = db.Close()
		panic(fmt.Sprintf("wallet.Create: %v", err))
	}
	w, err := wallet.Open(context.Background(), &wallet.Config{
		DB:              db,
		PubPassphrase:   pubPass,
		GapLimit:        20,
		AccountGapLimit: 10,
		Params:          c.params,
		RelayFee:        txrules.DefaultRelayFeePerKb,
		MixSplitLimit:   10,
	})
	if err != nil {
		_ = db.Close()
		panic(fmt.Sprintf("wallet.Open: %v", err))
	}
	if err := w.Unlock(context.Background(), privPass, nil); err != nil {
		_ = db.Close()
		panic(fmt.Sprintf("wallet.Unlock: %v", err))
	}
	if c.birthHeight > 0 {
		if err := w.SetBirthState(context.Background(), &udb.BirthdayState{
			Height:        c.birthHeight,
			SetFromHeight: true,
		}); err != nil {
			_ = db.Close()
			panic(fmt.Sprintf("SetBirthState: %v", err))
		}
	}
	return db, w
}

func openExistingSPVWallet(dbPath string, c *spvBenchConfig) (wallet.DB, *wallet.Wallet) {
	pubPass := []byte("public")
	privPass := []byte("private")
	db, err := wallet.OpenDB("bdb", dbPath)
	if err != nil {
		panic(fmt.Sprintf("OpenDB: %v", err))
	}
	w, err := wallet.Open(context.Background(), &wallet.Config{
		DB:              db,
		PubPassphrase:   pubPass,
		GapLimit:        20,
		AccountGapLimit: 10,
		Params:          c.params,
		RelayFee:        txrules.DefaultRelayFeePerKb,
		MixSplitLimit:   10,
	})
	if err != nil {
		_ = db.Close()
		panic(fmt.Sprintf("wallet.Open: %v", err))
	}
	if err := w.Unlock(context.Background(), privPass, nil); err != nil {
		_ = db.Close()
		panic(fmt.Sprintf("wallet.Unlock: %v", err))
	}
	return db, w
}

func buildSPVSyncer(w *wallet.Wallet, workDir string, c *spvBenchConfig) *spv.Syncer {
	amgr := addrmgr.New(workDir)
	lp := p2p.NewLocalPeer(c.params, &net.TCPAddr{IP: net.IPv4zero, Port: 0}, amgr)
	s := spv.NewSyncer(w, lp)
	if len(c.peers) > 0 {
		s.SetPersistentPeers(c.peers)
	}
	return s
}

func syncSPVOnce(w *wallet.Wallet, workDir string, c *spvBenchConfig, unexpectedDisc *atomic.Uint64) {
	ctx, cancel := context.WithCancel(context.Background())
	s := buildSPVSyncer(w, workDir, c)
	var once atomic.Bool
	var armed atomic.Bool
	armed.Store(true)
	syncedCh := make(chan struct{})
	s.SetNotifications(&spv.Notifications{
		Synced: func(synced bool) {
			if synced && once.CompareAndSwap(false, true) {
				close(syncedCh)
			}
		},
		PeerDisconnected: func(_ int32, _ string) {
			if armed.Load() {
				unexpectedDisc.Add(1)
			}
		},
	})
	doneCh := make(chan error, 1)
	go func() {
		doneCh <- s.Run(ctx)
	}()
	select {
	case <-syncedCh:
	case err := <-doneCh:
		armed.Store(false)
		cancel()
		panic(fmt.Sprintf("spv syncer exited before synced: %v", err))
	case <-time.After(time.Hour):
		armed.Store(false)
		cancel()
		panic("spv synced callback timeout")
	}
	armed.Store(false)
	cancel()
	<-doneCh
}

func spvWalletStateDigest(w *wallet.Wallet) string {
	ctx := context.Background()
	tipHash, tipHeight := w.MainChainTip(ctx)
	bals, err := w.AccountBalances(ctx, 1)
	if err != nil {
		panic(fmt.Sprintf("AccountBalances: %v", err))
	}
	var total, spendable int64
	for _, b := range bals {
		total += int64(b.Total)
		spendable += int64(b.Spendable)
	}
	var txCount int
	start := wallet.NewBlockIdentifierFromHeight(0)
	end := wallet.NewBlockIdentifierFromHeight(-1)
	if err := w.GetTransactions(ctx, func(b *wallet.Block) (bool, error) {
		txCount += len(b.Transactions)
		return false, nil
	}, start, end); err != nil {
		panic(fmt.Sprintf("GetTransactions: %v", err))
	}
	cfHex := ""
	if _, cf, err := w.CFilterV2(ctx, &tipHash); err == nil && cf != nil {
		cfHex = hex.EncodeToString(cf.Bytes())
	}
	return fmt.Sprintf("%d:%s:%d:%d:%d:%s", tipHeight, tipHash.String(), total, spendable, txCount, cfHex)
}

func spvWorkloads() {
	if !anySelected("spv.sync", "spv.rescan") {
		return
	}
	sc := loadSPVBenchConfig()
	meta("spv_network", sc.network)
	meta("spv_peer_count", len(sc.peers))
	meta("spv_rtt_ms", sc.rttMs)
	meta("spv_bw_kbps", sc.bwKbps)
	meta("spv_birth_height", sc.birthHeight)
	meta("spv_rescan_from", sc.rescanFrom)

	stopMem := startRPCMemSampler()
	var unexpectedDisc atomic.Uint64

	baseDir, err := os.MkdirTemp("", "purse-bench-go-spv-base-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(baseDir)
	baseDB := filepath.Join(baseDir, "synced.db")
	haveBase := false

	if selected("spv.sync") {
		var lastState string
		runSyncIter := func() float64 {
			d, err := os.MkdirTemp("", "purse-bench-go-spv-sync-*")
			if err != nil {
				panic(err)
			}
			defer os.RemoveAll(d)
			p := filepath.Join(d, "wallet.db")
			db, w := createFreshSPVWallet(p, sc)
			t0 := time.Now()
			syncSPVOnce(w, d, sc, &unexpectedDisc)
			ns := float64(time.Since(t0).Nanoseconds())
			if lastState == "" {
				lastState = spvWalletStateDigest(w)
			}
			_, ht := w.MainChainTip(context.Background())
			sink ^= uint64(ht)
			_ = db.Close()
			if selected("spv.rescan") && !haveBase {
				copyRPCFile(p, baseDB)
				haveBase = true
			}
			return ns
		}

		if !cfg.smoke && !sc.skipWarmup {
			_ = runSyncIter()
		}
		v := make([]float64, 0, cfg.reps)
		for r := 0; r < cfg.reps; r++ {
			v = append(v, runSyncIter())
		}
		report("spv.sync", v, 1)
		check("spv.sync_state", lastState)
	}

	if selected("spv.rescan") {
		if !haveBase {
			preDir, err := os.MkdirTemp("", "purse-bench-go-spv-pre-*")
			if err != nil {
				panic(err)
			}
			db, w := createFreshSPVWallet(baseDB, sc)
			syncSPVOnce(w, preDir, sc, &unexpectedDisc)
			_ = db.Close()
			_ = os.RemoveAll(preDir)
			haveBase = true
		}

		var lastState string
		runRescanIter := func() float64 {
			d, err := os.MkdirTemp("", "purse-bench-go-spv-rescan-*")
			if err != nil {
				panic(err)
			}
			defer os.RemoveAll(d)
			p := filepath.Join(d, "wallet.db")
			copyRPCFile(baseDB, p)
			db, w := openExistingSPVWallet(p, sc)
			defer db.Close()

			ctx, cancel := context.WithCancel(context.Background())
			s := buildSPVSyncer(w, d, sc)
			var once atomic.Bool
			var armed atomic.Bool
			armed.Store(true)
			syncedCh := make(chan struct{})
			s.SetNotifications(&spv.Notifications{
				Synced: func(synced bool) {
					if synced && once.CompareAndSwap(false, true) {
						close(syncedCh)
					}
				},
				PeerDisconnected: func(_ int32, _ string) {
					if armed.Load() {
						unexpectedDisc.Add(1)
					}
				},
			})
			doneCh := make(chan error, 1)
			go func() {
				doneCh <- s.Run(ctx)
			}()
			select {
			case <-syncedCh:
			case err := <-doneCh:
				armed.Store(false)
				cancel()
				panic(fmt.Sprintf("spv rescan pre-connect failed: %v", err))
			case <-time.After(time.Hour):
				armed.Store(false)
				cancel()
				panic("spv rescan pre-connect timeout")
			}

			t0 := time.Now()
			if err := w.RescanFromHeight(ctx, s, sc.rescanFrom); err != nil {
				armed.Store(false)
				cancel()
				<-doneCh
				panic(fmt.Sprintf("RescanFromHeight: %v", err))
			}
			ns := float64(time.Since(t0).Nanoseconds())

			if lastState == "" {
				lastState = spvWalletStateDigest(w)
			}
			_, ht := w.MainChainTip(context.Background())
			sink ^= uint64(ht)
			armed.Store(false)
			cancel()
			<-doneCh
			return ns
		}

		if !cfg.smoke && !sc.skipWarmup {
			_ = runRescanIter()
		}
		v := make([]float64, 0, cfg.reps)
		for r := 0; r < cfg.reps; r++ {
			v = append(v, runRescanIter())
		}
		report("spv.rescan", v, 1)
		check("spv.rescan_state", lastState)
	}

	meta("spv_unexpected_disconnects", unexpectedDisc.Load())
	if peakAnon, peakHWM := stopMem(); peakAnon > 0 || peakHWM > 0 {
		meta("spv_peak_rss_anon_kib", peakAnon)
		meta("spv_vm_hwm_kib", peakHWM)
	}
}
