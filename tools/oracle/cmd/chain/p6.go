// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"sort"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/jrick/bitset"
)

type mockP6Backend struct {
	blocks    map[chainhash.Hash]*wire.MsgBlock
	rescanTxs map[chainhash.Hash][]*wire.MsgTx
}

func (m *mockP6Backend) Blocks(_ context.Context, blockHashes []*chainhash.Hash) ([]*wire.MsgBlock, error) {
	out := make([]*wire.MsgBlock, len(blockHashes))
	for i, h := range blockHashes {
		b, ok := m.blocks[*h]
		if !ok {
			return nil, errors.E(errors.NotExist, "missing mock block "+h.String())
		}
		out[i] = b
	}
	return out, nil
}

func (m *mockP6Backend) CFiltersV2(_ context.Context, _ []*chainhash.Hash) ([]wallet.FilterProof, error) {
	return nil, errors.E(errors.NotExist, "not implemented")
}

func (m *mockP6Backend) PublishTransactions(_ context.Context, _ ...*wire.MsgTx) error {
	return nil
}

func (m *mockP6Backend) PublishMixMessages(_ context.Context, _ ...mixing.Message) error {
	return nil
}

func (m *mockP6Backend) LoadTxFilter(_ context.Context, _ bool, _ []stdaddr.Address, _ []wire.OutPoint) error {
	return nil
}

func (m *mockP6Backend) Rescan(_ context.Context, blocks []chainhash.Hash, save func(*chainhash.Hash, []*wire.MsgTx) error) error {
	for i := range blocks {
		bh := blocks[i]
		if txs := m.rescanTxs[bh]; len(txs) > 0 {
			if err := save(&bh, txs); err != nil {
				return err
			}
		}
	}
	return nil
}

func (m *mockP6Backend) StakeDifficulty(_ context.Context) (dcrutil.Amount, error) {
	return 0, nil
}

func (m *mockP6Backend) Synced(_ context.Context) (bool, int32) {
	return true, 0
}

func (m *mockP6Backend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithCancel(ctx)
}

type mockP6ExistsBackend struct {
	*mockP6Backend
	used map[string]struct{}
}

func (m *mockP6ExistsBackend) UsedAddresses(_ context.Context, addrs []stdaddr.Address) (bitset.Bytes, error) {
	bits := bitset.NewBytes(len(addrs))
	for i, a := range addrs {
		if _, ok := m.used[a.String()]; ok {
			bits.Set(i)
		}
	}
	return bits, nil
}

func handleP6RescanDiscovery(ctx context.Context, raw json.RawMessage) (any, error) {
	type blkCFSpec struct {
		Block   string `json:"block"`
		CFilter string `json:"cfilter"`
	}
	type rescanBlkSpec struct {
		Header string   `json:"header"`
		Txs    []string `json:"txs"`
	}
	var req struct {
		Net              string          `json:"net"`
		Seed             string          `json:"seed"`
		GapLimit         uint32          `json:"gap_limit"`
		RaisedGapLimit   uint32          `json:"raised_gap_limit"`
		AccountGapLimit  int             `json:"account_gap_limit"`
		ExistsUsedAddrs  []string        `json:"exists_used_addrs"`
		ExistsRescanBlks []rescanBlkSpec `json:"exists_rescan_blocks"`
		CFilterBlocks    []blkCFSpec     `json:"cfilter_blocks"`
		OQ2Blocks        []blkCFSpec     `json:"oq2_blocks"`
		OQ3Blocks        []blkCFSpec     `json:"oq3_blocks"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	params, err := paramsByName(req.Net)
	if err != nil {
		return nil, err
	}
	seed, err := hex.DecodeString(req.Seed)
	if err != nil {
		return nil, err
	}
	emptyCF, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, [16]byte{}, nil)
	if err != nil {
		return nil, err
	}

	openFresh := func(headers []*wire.BlockHeader, cfs []*gcs.FilterV2, upgradeSLIP0044 bool) (*wallet.Wallet, func(), error) {
		dir, err := os.MkdirTemp("", "purse-p6-oracle-*")
		if err != nil {
			return nil, nil, err
		}
		cleanup := func() { _ = os.RemoveAll(dir) }
		dbPath := filepath.Join(dir, "wallet.db")
		pubPass := []byte(wallet.InsecurePubPassphrase)
		rawDB, err := walletdb.Create("bdb", dbPath)
		if err != nil {
			cleanup()
			return nil, nil, err
		}
		if err := udb.Initialize(ctx, rawDB, params, seed, pubPass, []byte("private")); err != nil {
			_ = rawDB.Close()
			cleanup()
			return nil, nil, err
		}
		if len(headers) > 0 {
			_, txStore, err := udb.Open(ctx, rawDB, params, pubPass)
			if err != nil {
				_ = rawDB.Close()
				cleanup()
				return nil, nil, err
			}
			if err := walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
				ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
				for i, h := range headers {
					bh := h.BlockHash()
					cf := emptyCF
					if cfs != nil && cfs[i] != nil {
						cf = cfs[i]
					}
					if err := txStore.ExtendMainChain(ns, h, &bh, cf); err != nil {
						return err
					}
				}
				return nil
			}); err != nil {
				_ = rawDB.Close()
				cleanup()
				return nil, nil, err
			}
		}
		if err := rawDB.Close(); err != nil {
			cleanup()
			return nil, nil, err
		}
		wdb, err := wallet.OpenDB("bdb", dbPath)
		if err != nil {
			cleanup()
			return nil, nil, err
		}
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   pubPass,
			Params:          params,
			GapLimit:        req.GapLimit,
			AccountGapLimit: req.AccountGapLimit,
		})
		if err != nil {
			_ = wdb.Close()
			cleanup()
			return nil, nil, err
		}
		if err := w.Unlock(ctx, []byte("private"), nil); err != nil {
			_ = wdb.Close()
			cleanup()
			return nil, nil, err
		}
		if upgradeSLIP0044 {
			if err := w.UpgradeToSLIP0044CoinType(ctx); err != nil {
				_ = wdb.Close()
				cleanup()
				return nil, nil, err
			}
		}
		return w, func() {
			_ = wdb.Close()
			cleanup()
		}, nil
	}

	decodeBlockAndCF := func(specs []blkCFSpec) ([]*wire.BlockHeader, []*gcs.FilterV2, map[chainhash.Hash]*wire.MsgBlock, error) {
		hdrs := make([]*wire.BlockHeader, 0, len(specs))
		cfs := make([]*gcs.FilterV2, 0, len(specs))
		blks := make(map[chainhash.Hash]*wire.MsgBlock, len(specs)+1)
		blks[params.GenesisHash] = params.GenesisBlock
		for _, sp := range specs {
			bb, err := hex.DecodeString(sp.Block)
			if err != nil {
				return nil, nil, nil, err
			}
			blk := new(wire.MsgBlock)
			if err := blk.FromBytes(bb); err != nil {
				return nil, nil, nil, err
			}
			cfb, err := hex.DecodeString(sp.CFilter)
			if err != nil {
				return nil, nil, nil, err
			}
			cf, err := gcs.FromBytesV2(blockcf2.B, blockcf2.M, cfb)
			if err != nil {
				return nil, nil, nil, err
			}
			hdr := blk.Header
			bh := hdr.BlockHash()
			hdrs = append(hdrs, &hdr)
			cfs = append(cfs, cf)
			blks[bh] = blk
		}
		return hdrs, cfs, blks, nil
	}

	dumpAccounts := func(w *wallet.Wallet) ([]any, error) {
		res, err := w.Accounts(ctx)
		if err != nil {
			return nil, err
		}
		accts := append([]wallet.AccountResult(nil), res.Accounts...)
		sort.Slice(accts, func(i, j int) bool {
			return accts[i].AccountNumber < accts[j].AccountNumber
		})
		out := make([]any, 0, len(accts))
		for _, a := range accts {
			out = append(out, map[string]any{
				"account":       a.AccountNumber,
				"name":          a.AccountName,
				"last_used_ext": a.LastUsedExternalIndex,
				"last_used_int": a.LastUsedInternalIndex,
				"last_ret_ext":  a.LastReturnedExternalIndex,
				"last_ret_int":  a.LastReturnedInternalIndex,
			})
		}
		return out, nil
	}

	// --- Part 1: Exists-address-index discovery (with legacy -> SLIP0044 upgrade) + RescanProgressFromHeight ---
	exHdrs := make([]*wire.BlockHeader, 0, len(req.ExistsRescanBlks))
	rescanMap := make(map[chainhash.Hash][]*wire.MsgTx, len(req.ExistsRescanBlks))
	var rescanTxHashes []chainhash.Hash
	for _, b := range req.ExistsRescanBlks {
		h, err := decodeHeader(b.Header)
		if err != nil {
			return nil, err
		}
		bh := h.BlockHash()
		exHdrs = append(exHdrs, h)
		for _, th := range b.Txs {
			tb, err := hex.DecodeString(th)
			if err != nil {
				return nil, err
			}
			tx := new(wire.MsgTx)
			if err := tx.FromBytes(tb); err != nil {
				return nil, err
			}
			rescanMap[bh] = append(rescanMap[bh], tx)
			rescanTxHashes = append(rescanTxHashes, tx.TxHash())
		}
	}

	w1, clean1, err := openFresh(exHdrs, nil, false)
	if err != nil {
		return nil, err
	}
	defer clean1()

	usedSet := make(map[string]struct{}, len(req.ExistsUsedAddrs))
	for _, a := range req.ExistsUsedAddrs {
		usedSet[a] = struct{}{}
	}
	exBackend := &mockP6ExistsBackend{
		mockP6Backend: &mockP6Backend{
			blocks:    map[chainhash.Hash]*wire.MsgBlock{},
			rescanTxs: rescanMap,
		},
		used: usedSet,
	}
	if err := w1.DiscoverActiveAddresses(ctx, exBackend, &params.GenesisHash, true, req.RaisedGapLimit); err != nil {
		return nil, err
	}
	ct1, err := w1.CoinType(ctx)
	if err != nil {
		return nil, err
	}
	accts1, err := dumpAccounts(w1)
	if err != nil {
		return nil, err
	}
	nextAddr2, err := w1.NewExternalAddress(ctx, 2, wallet.WithGapPolicyError())
	if err != nil {
		return nil, err
	}

	progCh := make(chan wallet.RescanProgress, 8)
	var progHeights []int32
	progDone := make(chan struct{})
	go func() {
		defer close(progDone)
		for p := range progCh {
			if p.Err == nil {
				progHeights = append(progHeights, p.ScannedThrough)
			}
		}
	}()
	w1.RescanProgressFromHeight(ctx, exBackend, 0, progCh)
	<-progDone

	rp1, err := w1.RescanPoint(ctx)
	if err != nil {
		return nil, err
	}
	var rp1Str any
	if rp1 != nil {
		rp1Str = rp1.String()
	}
	bal0, err := w1.AccountBalance(ctx, 0, 1)
	if err != nil {
		return nil, err
	}
	bal2, err := w1.AccountBalance(ctx, 2, 1)
	if err != nil {
		return nil, err
	}
	txBlocks1 := make([]any, 0, len(rescanTxHashes))
	for _, h := range rescanTxHashes {
		bh, height, err := w1.TxBlock(ctx, &h)
		if err != nil {
			return nil, err
		}
		txBlocks1 = append(txBlocks1, map[string]any{
			"tx":     h.String(),
			"block":  bh.String(),
			"height": height,
		})
	}

	// --- Part 2: Cfilter (SPV) discovery parity (accounts <= 12, ext/int + OQ4 (a)) ---
	cfHdrs, cfCfs, cfBlks, err := decodeBlockAndCF(req.CFilterBlocks)
	if err != nil {
		return nil, err
	}
	w2, clean2, err := openFresh(cfHdrs, cfCfs, false)
	if err != nil {
		return nil, err
	}
	defer clean2()

	cfBackend := &mockP6Backend{blocks: cfBlks}
	if err := w2.DiscoverActiveAddresses(ctx, cfBackend, &params.GenesisHash, true, req.GapLimit); err != nil {
		return nil, err
	}
	ct2, err := w2.CoinType(ctx)
	if err != nil {
		return nil, err
	}
	accts2, err := dumpAccounts(w2)
	if err != nil {
		return nil, err
	}
	nextAddr12, err := w2.NewExternalAddress(ctx, 12, wallet.WithGapPolicyError())
	if err != nil {
		return nil, err
	}

	resp := map[string]any{
		"exists_parity": map[string]any{
			"coin_type":       ct1,
			"accounts":        accts1,
			"next_addr_acct2": nextAddr2.String(),
			"rescan_progress": progHeights,
			"rescan_point":    rp1Str,
			"bal0_total":      int64(bal0.Total),
			"bal2_total":      int64(bal2.Total),
			"tx_blocks":       txBlocks1,
		},
		"cfilter_parity": map[string]any{
			"coin_type":        ct2,
			"accounts":         accts2,
			"next_addr_acct12": nextAddr12.String(),
		},
	}

	// --- Part 3: OQ2 (b) pinning (accounts 0..=31 on SPV cfilter discovery) ---
	if len(req.OQ2Blocks) > 0 {
		hdrs, cfs, blks, err := decodeBlockAndCF(req.OQ2Blocks)
		if err != nil {
			return nil, err
		}
		w3, clean3, err := openFresh(hdrs, cfs, true)
		if err != nil {
			return nil, err
		}
		defer clean3()
		b3 := &mockP6Backend{blocks: blks}
		if err := w3.DiscoverActiveAddresses(ctx, b3, &params.GenesisHash, true, req.GapLimit); err != nil {
			return nil, err
		}
		res3, err := w3.Accounts(ctx)
		if err != nil {
			return nil, err
		}
		var maxAcct uint32
		for _, a := range res3.Accounts {
			if a.AccountNumber != udb.ImportedAddrAccount && a.AccountNumber > maxAcct {
				maxAcct = a.AccountNumber
			}
		}
		resp["oq2_pin"] = map[string]any{"last_account": maxAcct}
	}

	// --- Part 4: OQ3 (b) pinning (>500 matching blocks in cacheMissingCommitments) ---
	if len(req.OQ3Blocks) > 0 {
		hdrs, cfs, blks, err := decodeBlockAndCF(req.OQ3Blocks)
		if err != nil {
			return nil, err
		}
		w4, clean4, err := openFresh(hdrs, cfs, true)
		if err != nil {
			return nil, err
		}
		defer clean4()
		b4 := &mockP6Backend{blocks: blks}
		if err := w4.DiscoverActiveAddresses(ctx, b4, &params.GenesisHash, true, req.GapLimit); err != nil {
			return nil, err
		}
		res4, err := w4.Accounts(ctx)
		if err != nil {
			return nil, err
		}
		var maxAcct uint32
		for _, a := range res4.Accounts {
			if a.AccountNumber != udb.ImportedAddrAccount && a.AccountNumber > maxAcct {
				maxAcct = a.AccountNumber
			}
		}
		resp["oq3_pin"] = map[string]any{"last_account": maxAcct}
	}

	_ = chaincfg.MainNetParams // ensure chaincfg import stays used if needed
	return resp, nil
}
