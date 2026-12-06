// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Phase 6 RPC-mode sync and rescan workloads (ADR-0014 §4 Phase 6 row),
// mirroring crates/purse-bench/src/rpcsync.rs input-for-input and
// check-for-check over dcrwallet's chain.Syncer and wallet.Wallet.
package main

import (
	"context"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/chain"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/udb"
	"github.com/decred/dcrd/chaincfg/v3"
)

type rpcBenchConfig struct {
	addr        string
	user        string
	pass        string
	caPEM       []byte
	insecure    bool
	network     string
	params      *chaincfg.Params
	defaultPort string
	birthHeight uint32
	rescanFrom  int32
	seed        []byte
}

func loadRPCBenchConfig() *rpcBenchConfig {
	addr := os.Getenv("PURSE_BENCH_RPC_ADDR")
	if addr == "" {
		panic("PURSE_BENCH_RPC_ADDR must be set when running Go rpcsync benchmarks")
	}
	user := os.Getenv("PURSE_BENCH_RPC_USER")
	if user == "" {
		user = "benchuser"
	}
	pass := os.Getenv("PURSE_BENCH_RPC_PASS")
	if pass == "" {
		pass = "benchpass"
	}
	insecEnv := os.Getenv("PURSE_BENCH_RPC_INSECURE")
	insecure := insecEnv == "1" || strings.EqualFold(insecEnv, "true")
	var caPEM []byte
	if !insecure {
		caPath := os.Getenv("PURSE_BENCH_RPC_CA")
		if caPath == "" {
			panic("PURSE_BENCH_RPC_CA must be set when PURSE_BENCH_RPC_INSECURE != 1")
		}
		var err error
		caPEM, err = os.ReadFile(caPath)
		if err != nil {
			panic(fmt.Sprintf("read PURSE_BENCH_RPC_CA: %v", err))
		}
	}
	netName := os.Getenv("PURSE_BENCH_RPC_NETWORK")
	if netName == "" {
		netName = "simnet"
	}
	var params *chaincfg.Params
	var defaultPort string
	switch netName {
	case "simnet":
		params = chaincfg.SimNetParams()
		defaultPort = "19556"
	case "testnet3":
		params = chaincfg.TestNet3Params()
		defaultPort = "19109"
	default:
		panic(fmt.Sprintf("unsupported PURSE_BENCH_RPC_NETWORK=%q", netName))
	}
	var birthHeight uint32
	if s := os.Getenv("PURSE_BENCH_RPC_BIRTH_HEIGHT"); s != "" {
		v, err := strconv.ParseUint(s, 10, 32)
		if err != nil {
			panic(fmt.Sprintf("PURSE_BENCH_RPC_BIRTH_HEIGHT: %v", err))
		}
		birthHeight = uint32(v)
	}
	rescanFrom := int32(birthHeight)
	if s := os.Getenv("PURSE_BENCH_RPC_RESCAN_FROM"); s != "" {
		v, err := strconv.ParseInt(s, 10, 32)
		if err != nil {
			panic(fmt.Sprintf("PURSE_BENCH_RPC_RESCAN_FROM: %v", err))
		}
		rescanFrom = int32(v)
	}
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(i)
	}
	if s := strings.TrimSpace(os.Getenv("PURSE_BENCH_RPC_SEED_HEX")); s != "" {
		var err error
		seed, err = hex.DecodeString(s)
		if err != nil || len(seed) != 32 {
			panic(fmt.Sprintf("PURSE_BENCH_RPC_SEED_HEX must be 64 hex chars: %v", err))
		}
	}
	return &rpcBenchConfig{
		addr:        addr,
		user:        user,
		pass:        pass,
		caPEM:       caPEM,
		insecure:    insecure,
		network:     netName,
		params:      params,
		defaultPort: defaultPort,
		birthHeight: birthHeight,
		rescanFrom:  rescanFrom,
		seed:        seed,
	}
}

func (c *rpcBenchConfig) rpcOptions() *chain.RPCOptions {
	return &chain.RPCOptions{
		Address:     c.addr,
		DefaultPort: c.defaultPort,
		User:        c.user,
		Pass:        c.pass,
		CA:          c.caPEM,
		Insecure:    c.insecure,
	}
}

func createFreshRPCWallet(dbPath string, c *rpcBenchConfig) (wallet.DB, *wallet.Wallet) {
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

func openExistingRPCWallet(dbPath string, c *rpcBenchConfig) (wallet.DB, *wallet.Wallet) {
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

func syncRPCOnce(w *wallet.Wallet, c *rpcBenchConfig) {
	ctx, cancel := context.WithCancel(context.Background())
	s := chain.NewSyncer(w, c.rpcOptions())
	var once atomic.Bool
	syncedCh := make(chan struct{})
	s.SetCallbacks(&chain.Callbacks{
		Synced: func(synced bool) {
			if synced && once.CompareAndSwap(false, true) {
				close(syncedCh)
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
		cancel()
		panic(fmt.Sprintf("syncer exited before synced: %v", err))
	case <-time.After(time.Hour):
		cancel()
		panic("rpcsync synced callback timeout")
	}
	cancel()
	<-doneCh
}

func rpcWalletStateDigest(w *wallet.Wallet) string {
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
	return fmt.Sprintf("%d:%s:%d:%d:%d", tipHeight, tipHash.String(), total, spendable, txCount)
}

func copyRPCFile(src, dst string) {
	data, err := os.ReadFile(src)
	if err != nil {
		panic(fmt.Sprintf("read %s: %v", src, err))
	}
	if err := os.WriteFile(dst, data, 0o600); err != nil {
		panic(fmt.Sprintf("write %s: %v", dst, err))
	}
}

func benchOnceWithSetup[T any](name string, setup func(string) T, op func(T, int) uint64, teardown func(T)) {
	if !selected(name) {
		return
	}
	if !cfg.smoke {
		st := setup(name + "-warm")
		sink ^= op(st, -1)
		teardown(st)
	}
	v := make([]float64, 0, cfg.reps)
	for r := 0; r < cfg.reps; r++ {
		st := setup(fmt.Sprintf("%s-r%d", name, r))
		start := time.Now()
		sink ^= op(st, r)
		v = append(v, float64(time.Since(start).Nanoseconds()))
		teardown(st)
	}
	report(name, v, 1)
}

func startRPCMemSampler() func() (uint64, uint64) {
	var stop atomic.Bool
	var peakAnon, peakHWM atomic.Uint64
	done := make(chan struct{})
	go func() {
		defer close(done)
		for !stop.Load() {
			if anon, hwm, ok := readLinuxProcStatusKiB(); ok {
				for {
					cur := peakAnon.Load()
					if anon <= cur || peakAnon.CompareAndSwap(cur, anon) {
						break
					}
				}
				for {
					cur := peakHWM.Load()
					if hwm <= cur || peakHWM.CompareAndSwap(cur, hwm) {
						break
					}
				}
			}
			time.Sleep(2 * time.Millisecond)
		}
	}()
	return func() (uint64, uint64) {
		stop.Store(true)
		<-done
		return peakAnon.Load(), peakHWM.Load()
	}
}

func rpcsyncWorkloads() {
	if !anySelected("rpcsync.sync", "rpcsync.rescan") {
		return
	}
	rc := loadRPCBenchConfig()
	meta("rpcsync_network", rc.network)
	meta("rpcsync_birth_height", rc.birthHeight)
	meta("rpcsync_rescan_from", rc.rescanFrom)

	stopMem := startRPCMemSampler()

	baseDir, err := os.MkdirTemp("", "purse-bench-go-rpcsync-base-*")
	if err != nil {
		panic(err)
	}
	defer os.RemoveAll(baseDir)
	baseDB := filepath.Join(baseDir, "synced.db")
	haveBase := false

	if selected("rpcsync.sync") {
		var lastState string
		type syncState struct {
			dir    string
			dbPath string
			db     wallet.DB
			w      *wallet.Wallet
		}
		benchOnceWithSetup(
			"rpcsync.sync",
			func(_ string) *syncState {
				d, err := os.MkdirTemp("", "purse-bench-go-rpcsync-sync-*")
				if err != nil {
					panic(err)
				}
				p := filepath.Join(d, "wallet.db")
				db, w := createFreshRPCWallet(p, rc)
				return &syncState{dir: d, dbPath: p, db: db, w: w}
			},
			func(st *syncState, _ int) uint64 {
				syncRPCOnce(st.w, rc)
				_, ht := st.w.MainChainTip(context.Background())
				return uint64(ht)
			},
			func(st *syncState) {
				if lastState == "" {
					lastState = rpcWalletStateDigest(st.w)
				}
				_ = st.db.Close()
				if selected("rpcsync.rescan") && !haveBase {
					copyRPCFile(st.dbPath, baseDB)
					haveBase = true
				}
				_ = os.RemoveAll(st.dir)
			},
		)
		check("rpcsync.sync_state", lastState)
	}

	if selected("rpcsync.rescan") {
		if !haveBase {
			db, w := createFreshRPCWallet(baseDB, rc)
			syncRPCOnce(w, rc)
			_ = db.Close()
		}

		var lastState string
		type rescanState struct {
			dir    string
			db     wallet.DB
			w      *wallet.Wallet
			syncer *chain.Syncer
			ctx    context.Context
			cancel context.CancelFunc
			doneCh chan error
		}
		benchOnceWithSetup(
			"rpcsync.rescan",
			func(_ string) *rescanState {
				d, err := os.MkdirTemp("", "purse-bench-go-rpcsync-rescan-*")
				if err != nil {
					panic(err)
				}
				p := filepath.Join(d, "wallet.db")
				copyRPCFile(baseDB, p)
				db, w := openExistingRPCWallet(p, rc)

				ctx, cancel := context.WithCancel(context.Background())
				s := chain.NewSyncer(w, rc.rpcOptions())
				var once atomic.Bool
				syncedCh := make(chan struct{})
				s.SetCallbacks(&chain.Callbacks{
					Synced: func(synced bool) {
						if synced && once.CompareAndSwap(false, true) {
							close(syncedCh)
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
					cancel()
					panic(fmt.Sprintf("rescan pre-connect failed: %v", err))
				case <-time.After(time.Hour):
					cancel()
					panic("rpcsync rescan pre-connect timeout")
				}
				return &rescanState{
					dir:    d,
					db:     db,
					w:      w,
					syncer: s,
					ctx:    ctx,
					cancel: cancel,
					doneCh: doneCh,
				}
			},
			func(st *rescanState, _ int) uint64 {
				if err := st.w.RescanFromHeight(st.ctx, st.syncer, rc.rescanFrom); err != nil {
					panic(fmt.Sprintf("RescanFromHeight: %v", err))
				}
				_, ht := st.w.MainChainTip(context.Background())
				return uint64(ht)
			},
			func(st *rescanState) {
				if lastState == "" {
					lastState = rpcWalletStateDigest(st.w)
				}
				st.cancel()
				<-st.doneCh
				_ = st.db.Close()
				_ = os.RemoveAll(st.dir)
			},
		)
		check("rpcsync.rescan_state", lastState)
	}

	if peakAnon, peakHWM := stopMem(); peakAnon > 0 || peakHWM > 0 {
		meta("rpcsync_peak_rss_anon_kib", peakAnon)
		meta("rpcsync_vm_hwm_kib", peakHWM)
	}
}
