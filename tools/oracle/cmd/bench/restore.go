// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// Phase 5 restore workloads (ADR-0014 Phase 5 row: discovery, rescan,
// discovery + rescan from genesis, and peak memory on a mainnet-scale scripted
// backend served from memory).
//
// Builds a deterministic chain of 50,000 blocks (500 in smoke mode) with 8
// realistic P2PKH scripts per block filter plus 200 (20 in smoke mode) wallet
// transactions spread across three SLIP0044 accounts and both external and
// internal branches. Both sides start from a fresh seed on the legacy coin
// type so DiscoverActiveAddresses exercises legacy scan -> SLIP0044
// auto-upgrade -> account discovery -> address discovery -> DB persistence,
// followed by LoadActiveDataFilters and RescanFromHeight(0) through an
// SPV-style in-memory scripted backend.

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	"github.com/decred/dcrd/hdkeychain/v3"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
)

func restoreBlockCount() uint32 {
	if cfg.smoke {
		return 500
	}
	return 50000
}

func restoreTxCount() uint32 {
	if cfg.smoke {
		return 20
	}
	return 200
}

type restoreTarget struct {
	acct   uint32
	branch uint32
	index  uint32
}

func restoreTargets() []restoreTarget {
	var out []restoreTarget
	if cfg.smoke {
		for i := uint32(0); i < 8; i++ {
			out = append(out, restoreTarget{0, 0, i})
		}
		for i := uint32(0); i < 4; i++ {
			out = append(out, restoreTarget{0, 1, i})
		}
		for i := uint32(0); i < 5; i++ {
			out = append(out, restoreTarget{1, 0, i})
		}
		for i := uint32(0); i < 3; i++ {
			out = append(out, restoreTarget{1, 1, i})
		}
		return out
	}
	for i := uint32(0); i < 25; i++ {
		out = append(out, restoreTarget{0, 0, i})
	}
	for i := uint32(0); i < 15; i++ {
		out = append(out, restoreTarget{0, 1, i})
	}
	for i := uint32(0); i < 15; i++ {
		out = append(out, restoreTarget{1, 0, i})
	}
	for i := uint32(0); i < 10; i++ {
		out = append(out, restoreTarget{1, 1, i})
	}
	for i := uint32(0); i < 10; i++ {
		out = append(out, restoreTarget{2, 0, i})
	}
	for i := uint32(0); i < 5; i++ {
		out = append(out, restoreTarget{2, 1, i})
	}
	return out
}

// restoreBackend is an in-memory SPV-style NetworkBackend for the Phase 5
// restore benchmarks. Non-wallet false-positive blocks are synthesized on
// demand from their stored header so fixture RAM stays small and RssAnon
// measures the wallet's own memory.
type restoreBackend struct {
	params       *chaincfg.Params
	walletBlocks map[chainhash.Hash]*wire.MsgBlock
	headers      []wire.BlockHeader // 1-indexed by height (index 0 is genesis)
	hashToHeight map[chainhash.Hash]uint32

	mu             sync.RWMutex
	walletRef      *wallet.Wallet
	watchedScripts [][]byte
	watchedSet     map[string]struct{}
}

func (b *restoreBackend) attachWallet(w *wallet.Wallet) {
	b.mu.Lock()
	b.walletRef = w
	b.watchedScripts = nil
	b.watchedSet = make(map[string]struct{})
	b.mu.Unlock()
}

func (b *restoreBackend) Blocks(_ context.Context, blockHashes []*chainhash.Hash) ([]*wire.MsgBlock, error) {
	out := make([]*wire.MsgBlock, len(blockHashes))
	for i, h := range blockHashes {
		if blk, ok := b.walletBlocks[*h]; ok {
			out[i] = blk
			continue
		}
		if *h == b.params.GenesisHash {
			out[i] = b.params.GenesisBlock
			continue
		}
		ht, ok := b.hashToHeight[*h]
		if !ok {
			return nil, errors.E(errors.NotExist, "missing block "+h.String())
		}
		out[i] = &wire.MsgBlock{Header: b.headers[ht]}
	}
	return out, nil
}

func (b *restoreBackend) CFiltersV2(_ context.Context, _ []*chainhash.Hash) ([]wallet.FilterProof, error) {
	return nil, errors.E(errors.NotExist, "not implemented")
}

func (b *restoreBackend) PublishTransactions(_ context.Context, _ ...*wire.MsgTx) error {
	return nil
}

func (b *restoreBackend) PublishMixMessages(_ context.Context, _ ...mixing.Message) error {
	return nil
}

func (b *restoreBackend) LoadTxFilter(_ context.Context, reload bool, addrs []stdaddr.Address, _ []wire.OutPoint) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if reload || b.watchedSet == nil {
		b.watchedSet = make(map[string]struct{}, len(addrs))
		b.watchedScripts = b.watchedScripts[:0]
	}
	for _, a := range addrs {
		_, scr := a.PaymentScript()
		k := string(scr)
		if _, exists := b.watchedSet[k]; !exists {
			b.watchedSet[k] = struct{}{}
			cp := make([]byte, len(scr))
			copy(cp, scr)
			b.watchedScripts = append(b.watchedScripts, cp)
		}
	}
	return nil
}

// Rescan mirrors dcrwallet's spv/backend.go:523-601 local work: for each block
// hash in the batch, loads the stored cfilter via w.CFilterV2, runs MatchAny
// against the watched scripts from LoadTxFilter, and for matched blocks
// delivers wallet transactions to save.
func (b *restoreBackend) Rescan(ctx context.Context, blocks []chainhash.Hash, save func(*chainhash.Hash, []*wire.MsgTx) error) error {
	b.mu.RLock()
	w := b.walletRef
	scripts := make([][]byte, len(b.watchedScripts))
	copy(scripts, b.watchedScripts)
	b.mu.RUnlock()

	if w == nil || len(scripts) == 0 {
		return nil
	}
	for i := range blocks {
		bh := blocks[i]
		key, cf, err := w.CFilterV2(ctx, &bh)
		if err != nil {
			return err
		}
		if cf.N() == 0 || !cf.MatchAny(key, scripts) {
			continue
		}
		if blk, ok := b.walletBlocks[bh]; ok && len(blk.Transactions) > 0 {
			if err := save(&bh, blk.Transactions); err != nil {
				return err
			}
		}
	}
	return nil
}

func (b *restoreBackend) StakeDifficulty(_ context.Context) (dcrutil.Amount, error) {
	return 0, nil
}

func (b *restoreBackend) Synced(_ context.Context) (bool, int32) {
	return true, int32(len(b.headers) - 1)
}

func (b *restoreBackend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithCancel(ctx)
}

func readLinuxProcStatusKiB() (rssAnon, vmHWM uint64, ok bool) {
	f, err := os.Open("/proc/self/status")
	if err != nil {
		return 0, 0, false
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		line := sc.Text()
		if strings.HasPrefix(line, "RssAnon:") {
			fields := strings.Fields(line)
			if len(fields) >= 2 {
				rssAnon, _ = strconv.ParseUint(fields[1], 10, 64)
				ok = true
			}
		} else if strings.HasPrefix(line, "VmHWM:") {
			fields := strings.Fields(line)
			if len(fields) >= 2 {
				vmHWM, _ = strconv.ParseUint(fields[1], 10, 64)
			}
		}
	}
	return rssAnon, vmHWM, ok
}

func samplePeakRssAnon(fn func()) (peakAnon, vmHWM uint64, ok bool) {
	startAnon, startHWM, hasProc := readLinuxProcStatusKiB()
	if !hasProc {
		fn()
		return 0, 0, false
	}
	var peak atomic.Uint64
	peak.Store(startAnon)
	done := make(chan struct{})
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		t := time.NewTicker(2 * time.Millisecond)
		defer t.Stop()
		for {
			select {
			case <-done:
				return
			case <-t.C:
				if cur, _, ok := readLinuxProcStatusKiB(); ok {
					for {
						old := peak.Load()
						if cur <= old || peak.CompareAndSwap(old, cur) {
							break
						}
					}
				}
			}
		}
	}()
	fn()
	close(done)
	wg.Wait()
	endAnon, endHWM, _ := readLinuxProcStatusKiB()
	p := peak.Load()
	if endAnon > p {
		p = endAnon
	}
	if endHWM > startHWM {
		startHWM = endHWM
	}
	return p, startHWM, true
}

func copyFile(src, dst string) {
	data, err := os.ReadFile(src)
	must(err)
	must(os.WriteFile(dst, data, 0o600))
}

func restoreDiscoverySummary(ctx context.Context, w *wallet.Wallet) string {
	ct, err := w.CoinType(ctx)
	must(err)
	accts, err := w.Accounts(ctx)
	must(err)
	sort.Slice(accts.Accounts, func(i, j int) bool {
		return accts.Accounts[i].AccountNumber < accts.Accounts[j].AccountNumber
	})
	var parts []string
	parts = append(parts, fmt.Sprintf("ct=%d", ct))
	for _, a := range accts.Accounts {
		parts = append(parts, fmt.Sprintf("%d:%s:%d:%d",
			a.AccountNumber, a.AccountName, a.LastUsedExternalIndex, a.LastUsedInternalIndex))
	}
	return strings.Join(parts, "|")
}

func restoreRescanSummary(ctx context.Context, w *wallet.Wallet) string {
	tipHash, tipHeight := w.MainChainTip(ctx)
	rp, err := w.RescanPoint(ctx)
	must(err)
	rpStr := "none"
	if rp != nil {
		rpStr = rp.String()
	}
	bals, err := w.AccountBalances(ctx, 1)
	must(err)
	sort.Slice(bals, func(i, j int) bool { return bals[i].Account < bals[j].Account })
	var parts []string
	parts = append(parts, fmt.Sprintf("tip=%d:%s:rp=%s", tipHeight, tipHash.String(), rpStr))
	for _, b := range bals {
		parts = append(parts, fmt.Sprintf("%d:%d:%d", b.Account, int64(b.Total), int64(b.Spendable)))
	}
	return strings.Join(parts, "|")
}

func restoreWorkloads() {
	if !anySelected("restore.discovery", "restore.rescan", "restore.discovery_rescan") {
		return
	}

	ctx := context.Background()
	params := chaincfg.SimNetParams()
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(0x55 + i)
	}
	nBlocks := restoreBlockCount()
	nTxs := restoreTxCount()
	step := nBlocks / nTxs

	// Derive deterministic SLIP0044 payment target scripts.
	master, err := hdkeychain.NewMaster(seed, params)
	must(err)
	purpose, err := master.Child(hardened + 44)
	must(err)
	coinKey, err := purpose.Child(hardened + params.SLIP0044CoinType)
	must(err)
	acctBranches := make(map[uint32][2]*hdkeychain.ExtendedKey)
	targets := restoreTargets()
	targetScripts := make([][]byte, len(targets))
	for i, t := range targets {
		branches, ok := acctBranches[t.acct]
		if !ok {
			ak, err := coinKey.Child(hardened + t.acct)
			must(err)
			pub := ak.Neuter()
			ext, err := pub.Child(0)
			must(err)
			intl, err := pub.Child(1)
			must(err)
			branches = [2]*hdkeychain.ExtendedKey{ext, intl}
			acctBranches[t.acct] = branches
		}
		ck, err := branches[t.branch].Child(t.index)
		must(err)
		a := p2pkh(ck.SerializedPubKey(), params)
		_, scr := a.PaymentScript()
		targetScripts[i] = scr
	}

	// Build N deterministic blocks + v2 committed filters and write base.db once.
	dir, err := os.MkdirTemp("", "purse-bench-restore-*")
	must(err)
	defer os.RemoveAll(dir)

	baseDBPath := filepath.Join(dir, "base.db")
	rawDB, err := walletdb.Create("bdb", baseDBPath)
	must(err)
	must(udb.Initialize(ctx, rawDB, params, seed, []byte(wallet.InsecurePubPassphrase), []byte("private")))
	_, txStore, err := udb.Open(ctx, rawDB, params, []byte(wallet.InsecurePubPassphrase))
	must(err)

	rng := splitMix(0x7265_7374_6f72_6505)
	headers := make([]wire.BlockHeader, nBlocks+1)
	headers[0] = params.GenesisBlock.Header
	hashToHeight := make(map[chainhash.Hash]uint32, nBlocks)
	walletBlocks := make(map[chainhash.Hash]*wire.MsgBlock, nTxs)

	fixHash := sha256.New()
	fixHash.Write(params.GenesisHash[:])

	prevHash := params.GenesisHash
	prevTime := params.GenesisBlock.Header.Timestamp
	var payIdx uint32

	const batchSize = 2000
	batchHdrs := make([]*wire.BlockHeader, 0, batchSize)
	batchHashes := make([]chainhash.Hash, 0, batchSize)
	batchCFs := make([]*gcs.FilterV2, 0, batchSize)

	flushBatch := func() {
		if len(batchHdrs) == 0 {
			return
		}
		must(walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
			ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
			for i := range batchHdrs {
				bh := batchHashes[i]
				if err := txStore.ExtendMainChain(ns, batchHdrs[i], &bh, batchCFs[i]); err != nil {
					return err
				}
			}
			return nil
		}))
		batchHdrs = batchHdrs[:0]
		batchHashes = batchHashes[:0]
		batchCFs = batchCFs[:0]
	}

	var noiseBuf [8][25]byte
	for j := range noiseBuf {
		noiseBuf[j][0] = 0x76
		noiseBuf[j][1] = 0xa9
		noiseBuf[j][2] = 0x14
		noiseBuf[j][23] = 0x88
		noiseBuf[j][24] = 0xac
	}
	scripts := make([][]byte, 0, 9)

	for h := uint32(1); h <= nBlocks; h++ {
		var merkleRoot chainhash.Hash
		rng.fill(merkleRoot[:])

		scripts = scripts[:0]
		for j := 0; j < 8; j++ {
			rng.fill(noiseBuf[j][3:23])
			scripts = append(scripts, noiseBuf[j][:])
		}

		var walletTx *wire.MsgTx
		if h%step == 0 && payIdx < nTxs {
			scr := targetScripts[int(payIdx)%len(targetScripts)]
			amt := int64(100000) + int64(payIdx)*1000
			var prevTxHash chainhash.Hash
			prevTxHash[0] = byte(payIdx)
			prevTxHash[1] = byte(payIdx >> 8)
			prevTxHash[2] = 0xaa
			tx := wire.NewMsgTx()
			tx.Version = 1
			in := wire.NewTxIn(wire.NewOutPoint(&prevTxHash, 0, 0), amt+10000, nil)
			in.BlockHeight = 0
			in.BlockIndex = 0
			tx.AddTxIn(in)
			tx.AddTxOut(wire.NewTxOut(amt, scr))
			walletTx = tx
			scripts = append(scripts, scr)
			payIdx++
		}

		key := blockcf2.Key(&merkleRoot)
		cf, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, key, scripts)
		must(err)

		hdr := wire.BlockHeader{
			Version:    1,
			VoteBits:   1,
			PrevBlock:  prevHash,
			MerkleRoot: merkleRoot,
			StakeRoot:  cf.Hash(),
			Height:     h,
			Bits:       params.PowLimitBits,
			Timestamp:  prevTime.Add(60 * time.Second),
			Nonce:      h,
		}
		bh := hdr.BlockHash()
		headers[h] = hdr
		hashToHeight[bh] = h
		prevHash = bh
		prevTime = hdr.Timestamp

		if walletTx != nil {
			walletBlocks[bh] = &wire.MsgBlock{
				Header:       hdr,
				Transactions: []*wire.MsgTx{walletTx},
			}
			txh := walletTx.TxHash()
			fixHash.Write(txh[:])
		}
		if h == 1 || h == nBlocks || h%5000 == 0 {
			fixHash.Write(bh[:])
			fixHash.Write(cf.Bytes())
		}

		hdrCopy := hdr
		batchHdrs = append(batchHdrs, &hdrCopy)
		batchHashes = append(batchHashes, bh)
		batchCFs = append(batchCFs, cf)
		if len(batchHdrs) == batchSize {
			flushBatch()
		}
	}
	flushBatch()
	must(rawDB.Close())

	check("restore.fixture_sha256", hex.EncodeToString(fixHash.Sum(nil)))

	backend := &restoreBackend{
		params:       params,
		walletBlocks: walletBlocks,
		headers:      headers,
		hashToHeight: hashToHeight,
	}

	openCloned := func(templatePath, tag string) (*wallet.Wallet, func()) {
		p := filepath.Join(dir, tag+".db")
		copyFile(templatePath, p)
		wdb, err := wallet.OpenDB("bdb", p)
		must(err)
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   []byte(wallet.InsecurePubPassphrase),
			Params:          params,
			GapLimit:        20,
			AccountGapLimit: 10,
		})
		must(err)
		must(w.Unlock(ctx, []byte("private"), nil))
		backend.attachWallet(w)
		return w, func() {
			must(wdb.Close())
			_ = os.Remove(p)
		}
	}

	// Build discovered.db template once (and emit CHECK restore.discovery_state
	// and CHECK restore.rescan_state).
	discoveredDBPath := filepath.Join(dir, "discovered.db")
	{
		copyFile(baseDBPath, discoveredDBPath)
		wdb, err := wallet.OpenDB("bdb", discoveredDBPath)
		must(err)
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   []byte(wallet.InsecurePubPassphrase),
			Params:          params,
			GapLimit:        20,
			AccountGapLimit: 10,
		})
		must(err)
		must(w.Unlock(ctx, []byte("private"), nil))
		backend.attachWallet(w)
		must(w.DiscoverActiveAddresses(ctx, backend, &params.GenesisHash, true, 20))
		check("restore.discovery_state", restoreDiscoverySummary(ctx, w))
		must(wdb.Close())
	}
	{
		w, closeW := openCloned(discoveredDBPath, "check-rescan")
		must(w.LoadActiveDataFilters(ctx, backend, true))
		must(w.RescanFromHeight(ctx, backend, 0))
		check("restore.rescan_state", restoreRescanSummary(ctx, w))
		closeW()
	}

	// benchOnceSetup runs one untimed warm-up (skipped in smoke mode so smoke
	// stays fast) and cfg.reps timed single-operation repetitions with setup
	// and teardown strictly outside the timer.
	benchOnceSetup := func(name string, setup func(tag string) (*wallet.Wallet, func()), op func(*wallet.Wallet) uint64, sampleMem bool) {
		if !selected(name) {
			return
		}
		if !cfg.smoke {
			w, done := setup(name + "-warm")
			sink ^= op(w)
			done()
		}
		v := make([]float64, 0, cfg.reps)
		for r := 0; r < cfg.reps; r++ {
			w, done := setup(fmt.Sprintf("%s-r%d", name, r))
			var dt float64
			if sampleMem && r == 0 {
				peakAnon, vmHWM, ok := samplePeakRssAnon(func() {
					start := time.Now()
					sink ^= op(w)
					dt = float64(time.Since(start).Nanoseconds())
				})
				if ok {
					meta("restore_peak_rss_anon_kib", peakAnon)
					meta("restore_vm_hwm_kib", vmHWM)
				}
			} else {
				start := time.Now()
				sink ^= op(w)
				dt = float64(time.Since(start).Nanoseconds())
			}
			v = append(v, dt)
			done()
		}
		report(name, v, 1)
	}

	// 1. restore.discovery: DiscoverActiveAddresses from genesis (legacy -> SLIP0044).
	benchOnceSetup(
		"restore.discovery",
		func(tag string) (*wallet.Wallet, func()) { return openCloned(baseDBPath, tag) },
		func(w *wallet.Wallet) uint64 {
			must(w.DiscoverActiveAddresses(ctx, backend, &params.GenesisHash, true, 20))
			ct, err := w.CoinType(ctx)
			must(err)
			return uint64(ct)
		},
		false,
	)

	// 2. restore.rescan: RescanFromHeight(0) after LoadActiveDataFilters.
	benchOnceSetup(
		"restore.rescan",
		func(tag string) (*wallet.Wallet, func()) {
			w, done := openCloned(discoveredDBPath, tag)
			must(w.LoadActiveDataFilters(ctx, backend, true))
			return w, done
		},
		func(w *wallet.Wallet) uint64 {
			must(w.RescanFromHeight(ctx, backend, 0))
			_, h := w.MainChainTip(ctx)
			return uint64(h)
		},
		false,
	)

	// 3. restore.discovery_rescan: full DiscoverActiveAddresses + LoadActiveDataFilters
	//    + RescanFromHeight(0) from genesis, with Linux RssAnon peak sampling.
	benchOnceSetup(
		"restore.discovery_rescan",
		func(tag string) (*wallet.Wallet, func()) { return openCloned(baseDBPath, tag) },
		func(w *wallet.Wallet) uint64 {
			must(w.DiscoverActiveAddresses(ctx, backend, &params.GenesisHash, true, 20))
			must(w.LoadActiveDataFilters(ctx, backend, true))
			must(w.RescanFromHeight(ctx, backend, 0))
			_, h := w.MainChainTip(ctx)
			return uint64(h)
		},
		true,
	)
}
