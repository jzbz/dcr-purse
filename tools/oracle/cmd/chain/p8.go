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
	"sync"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/walletexport"
)

type p8NtfnCapture struct {
	txClient   wallet.TransactionNotificationsClient
	acctClient wallet.AccountNotificationsClient
	tipClient  wallet.MainTipChangedNotificationsClient
	remClient  wallet.RemovedTransactionNotificationsClient

	mu            sync.Mutex
	txEvents      []map[string]any
	acctEvents    []map[string]any
	tipEvents     []map[string]any
	removedEvents []string
	wg            sync.WaitGroup
}

func startP8NtfnCapture(w *wallet.Wallet) *p8NtfnCapture {
	c := &p8NtfnCapture{
		txClient:      w.NtfnServer.TransactionNotifications(),
		acctClient:    w.NtfnServer.AccountNotifications(),
		tipClient:     w.NtfnServer.MainTipChangedNotifications(),
		remClient:     w.NtfnServer.RemovedTransactionNotifications(),
		txEvents:      make([]map[string]any, 0),
		acctEvents:    make([]map[string]any, 0),
		tipEvents:     make([]map[string]any, 0),
		removedEvents: make([]string, 0),
	}

	encodeTxSummary := func(s wallet.TransactionSummary) map[string]any {
		ins := make([]map[string]any, 0, len(s.MyInputs))
		for _, in := range s.MyInputs {
			ins = append(ins, map[string]any{
				"index":       in.Index,
				"prev_amount": int64(in.PreviousAmount),
				"prev_acct":   in.PreviousAccount,
			})
		}
		outs := make([]map[string]any, 0, len(s.MyOutputs))
		for _, out := range s.MyOutputs {
			outs = append(outs, map[string]any{
				"index":    out.Index,
				"account":  out.Account,
				"internal": out.Internal,
				"amount":   int64(out.Amount),
				"addr":     out.Address.String(),
			})
		}
		return map[string]any{
			"hash":       s.Hash.String(),
			"tx_type":    int(s.Type),
			"fee":        int64(s.Fee),
			"my_inputs":  ins,
			"my_outputs": outs,
		}
	}

	c.wg.Add(4)
	go func() {
		defer c.wg.Done()
		for n := range c.txClient.C {
			attached := make([]map[string]any, 0, len(n.AttachedBlocks))
			for _, b := range n.AttachedBlocks {
				var bh any
				if b.Header != nil {
					bh = b.Header.BlockHash().String()
				}
				txs := make([]map[string]any, 0, len(b.Transactions))
				for _, t := range b.Transactions {
					txs = append(txs, encodeTxSummary(t))
				}
				attached = append(attached, map[string]any{
					"hash": bh,
					"txs":  txs,
				})
			}
			detached := make([]string, 0, len(n.DetachedBlocks))
			for _, h := range n.DetachedBlocks {
				detached = append(detached, h.BlockHash().String())
			}
			unmined := make([]map[string]any, 0, len(n.UnminedTransactions))
			for _, t := range n.UnminedTransactions {
				unmined = append(unmined, encodeTxSummary(t))
			}
			uhashes := make([]string, 0, len(n.UnminedTransactionHashes))
			for _, h := range n.UnminedTransactionHashes {
				uhashes = append(uhashes, h.String())
			}
			sort.Strings(uhashes)
			bals := make([]map[string]any, 0, len(n.NewBalances))
			for _, b := range n.NewBalances {
				bals = append(bals, map[string]any{
					"account": b.Account,
					"total":   int64(b.TotalBalance),
				})
			}
			sort.Slice(bals, func(i, j int) bool {
				return bals[i]["account"].(uint32) < bals[j]["account"].(uint32)
			})
			c.mu.Lock()
			c.txEvents = append(c.txEvents, map[string]any{
				"attached_blocks": attached,
				"detached_blocks": detached,
				"unmined":         unmined,
				"unmined_hashes":  uhashes,
				"new_balances":    bals,
			})
			c.mu.Unlock()
		}
	}()
	go func() {
		defer c.wg.Done()
		for n := range c.acctClient.C {
			c.mu.Lock()
			c.acctEvents = append(c.acctEvents, map[string]any{
				"account": n.AccountNumber,
				"name":    n.AccountName,
				"ext_cnt": n.ExternalKeyCount,
				"int_cnt": n.InternalKeyCount,
				"imp_cnt": n.ImportedKeyCount,
			})
			c.mu.Unlock()
		}
	}()
	go func() {
		defer c.wg.Done()
		for n := range c.tipClient.C {
			att := make([]string, 0, len(n.AttachedBlocks))
			for _, h := range n.AttachedBlocks {
				att = append(att, h.String())
			}
			det := make([]string, 0, len(n.DetachedBlocks))
			for _, h := range n.DetachedBlocks {
				det = append(det, h.String())
			}
			c.mu.Lock()
			c.tipEvents = append(c.tipEvents, map[string]any{
				"attached":   att,
				"detached":   det,
				"new_height": n.NewHeight,
			})
			c.mu.Unlock()
		}
	}()
	go func() {
		defer c.wg.Done()
		for n := range c.remClient.C {
			c.mu.Lock()
			c.removedEvents = append(c.removedEvents, n.TxHash.String())
			c.mu.Unlock()
		}
	}()
	return c
}

func (c *p8NtfnCapture) finish() map[string]any {
	c.txClient.Done()
	c.acctClient.Done()
	c.tipClient.Done()
	c.remClient.Done()
	c.wg.Wait()
	c.mu.Lock()
	defer c.mu.Unlock()
	return map[string]any{
		"tx_events":      c.txEvents,
		"account_events": c.acctEvents,
		"tip_events":     c.tipEvents,
		"removed_events": c.removedEvents,
	}
}

func p8ExportDB(dbPath, netName, pubPass, privPass string) (string, error) {
	outPath := dbPath + ".pe"
	_, err := walletexport.Export(walletexport.ExportArgs{
		Path:     dbPath,
		Out:      outPath,
		Network:  netName,
		PubPass:  &pubPass,
		PrivPass: &privPass,
	})
	if err != nil {
		return "", err
	}
	b, err := os.ReadFile(outPath)
	if err != nil {
		return "", err
	}
	return string(b), nil
}

func handleP8SimnetHistory(ctx context.Context, raw json.RawMessage) (any, error) {
	type blockSpec struct {
		Header  string   `json:"header"`
		CFilter string   `json:"cfilter"`
		Txs     []string `json:"txs"`
	}
	var req struct {
		Seed                 string      `json:"seed"`
		BranchA              []blockSpec `json:"branch_a"`
		UnminedDoubleSpent   string      `json:"unmined_double_spent"`
		UnminedAbandoned     string      `json:"unmined_abandoned"`
		BranchB              []blockSpec `json:"branch_b"`
		RescanBlocks         []blockSpec `json:"rescan_blocks"`
		PostGenesisBirthHash string      `json:"post_genesis_birth_hash"`
		PostGenesisBirthH    uint32      `json:"post_genesis_birth_height"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	params, err := paramsByName("simnet")
	if err != nil {
		return nil, err
	}
	seed, err := hex.DecodeString(req.Seed)
	if err != nil {
		return nil, err
	}

	decodeTx := func(hexStr string) (*wire.MsgTx, error) {
		b, err := hex.DecodeString(hexStr)
		if err != nil {
			return nil, err
		}
		tx := new(wire.MsgTx)
		if err := tx.FromBytes(b); err != nil {
			return nil, err
		}
		return tx, nil
	}
	decodeBlockSpec := func(sp blockSpec) (*wire.BlockHeader, *gcs.FilterV2, []*wire.MsgTx, error) {
		hb, err := hex.DecodeString(sp.Header)
		if err != nil {
			return nil, nil, nil, err
		}
		hdr := new(wire.BlockHeader)
		if err := hdr.FromBytes(hb); err != nil {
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
		txs := make([]*wire.MsgTx, 0, len(sp.Txs))
		for _, th := range sp.Txs {
			t, err := decodeTx(th)
			if err != nil {
				return nil, nil, nil, err
			}
			txs = append(txs, t)
		}
		return hdr, cf, txs, nil
	}

	unminedDS, err := decodeTx(req.UnminedDoubleSpent)
	if err != nil {
		return nil, err
	}
	unminedAbandon, err := decodeTx(req.UnminedAbandoned)
	if err != nil {
		return nil, err
	}
	postBirthHash, err := chainhash.NewHashFromStr(req.PostGenesisBirthHash)
	if err != nil {
		return nil, err
	}

	pubPass := wallet.InsecurePubPassphrase
	privPass := "private"

	runHistory := func(birth *udb.BirthdayState) (map[string]any, error) {
		dir, err := os.MkdirTemp("", "purse-p8-simnet-*")
		if err != nil {
			return nil, err
		}
		defer os.RemoveAll(dir)
		dbPath := filepath.Join(dir, "wallet.db")
		rawDB, err := walletdb.Create("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		if err := udb.Initialize(ctx, rawDB, params, seed, []byte(pubPass), []byte(privPass)); err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		if birth != nil {
			if err := walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
				return udb.SetBirthState(dbtx, birth)
			}); err != nil {
				_ = rawDB.Close()
				return nil, err
			}
		}
		if err := rawDB.Close(); err != nil {
			return nil, err
		}

		wdb, err := wallet.OpenDB("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:                      wdb,
			PubPassphrase:           []byte(pubPass),
			Params:                  params,
			GapLimit:                20,
			AccountGapLimit:         10,
			DisableCoinTypeUpgrades: true,
		})
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if err := w.Unlock(ctx, []byte(privPass), nil); err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if err := w.UpgradeToSLIP0044CoinType(ctx); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		ntfns := startP8NtfnCapture(w)

		// Create account 1 ("staking"); all test outputs pay within gap_limit (20),
		// so both Go and Rust detect every payment without pre-issuing addresses.
		acct1, err := w.NextAccount(ctx, "staking")
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if acct1 != 1 {
			_ = wdb.Close()
			return nil, errors.E(errors.Bug, "expected account 1")
		}

		var forest wallet.SidechainForest
		for _, sp := range req.BranchA {
			hdr, cf, txs, err := decodeBlockSpec(sp)
			if err != nil {
				_ = wdb.Close()
				return nil, err
			}
			bh := hdr.BlockHash()
			n := wallet.NewBlockNode(hdr, &bh, cf, txs)
			forest.AddBlockNode(n)
		}
		bestA, err := w.EvaluateBestChain(ctx, &forest)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if _, err := w.ChainSwitch(ctx, &forest, bestA); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		// Add unmined tx that will be double-spent on branch B, plus an unmined
		// tx abandoned explicitly to exercise RemovedTransactionNotification.
		if err := w.AddTransaction(ctx, unminedDS, nil); err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if err := w.AddTransaction(ctx, unminedAbandon, nil); err != nil {
			_ = wdb.Close()
			return nil, err
		}
		abandonHash := unminedAbandon.TxHash()
		if err := w.AbandonTransaction(ctx, &abandonHash); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		// Attach competing longer fork B -> triggers reorg, vote detach/re-vote, revocation,
		// and RemovedTransactionNotification on the double-spent mempool tx.
		for _, sp := range req.BranchB {
			hdr, cf, txs, err := decodeBlockSpec(sp)
			if err != nil {
				_ = wdb.Close()
				return nil, err
			}
			bh := hdr.BlockHash()
			n := wallet.NewBlockNode(hdr, &bh, cf, txs)
			forest.AddBlockNode(n)
		}
		bestB, err := w.EvaluateBestChain(ctx, &forest)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		prevChain, err := w.ChainSwitch(ctx, &forest, bestB)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		detachedHashes := make([]string, 0, len(prevChain))
		for _, p := range prevChain {
			detachedHashes = append(detachedHashes, p.Hash.String())
		}

		// Rescan from height 0 against scripted backend holding the final main-chain blocks.
		rescanMap := make(map[chainhash.Hash][]*wire.MsgTx, len(req.RescanBlocks))
		for _, sp := range req.RescanBlocks {
			hdr, _, txs, err := decodeBlockSpec(sp)
			if err != nil {
				_ = wdb.Close()
				return nil, err
			}
			rescanMap[hdr.BlockHash()] = txs
		}
		backend := &mockP6Backend{
			blocks:    map[chainhash.Hash]*wire.MsgBlock{params.GenesisHash: params.GenesisBlock},
			rescanTxs: rescanMap,
		}
		if err := w.RescanFromHeight(ctx, backend, 0); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		capturedNtfns := ntfns.finish()

		tipHash, tipHeight := w.MainChainTip(ctx)
		rp, err := w.RescanPoint(ctx)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		var rpStr any
		if rp != nil {
			rpStr = rp.String()
		}
		balsRes, err := w.AccountBalances(ctx, 1)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		bals := make([]map[string]any, 0, len(balsRes))
		for _, b := range balsRes {
			bals = append(bals, map[string]any{
				"account":   b.Account,
				"total":     int64(b.Total),
				"spendable": int64(b.Spendable),
				"immature":  int64(b.ImmatureCoinbaseRewards + b.ImmatureStakeGeneration),
				"locked":    int64(b.LockedByTickets),
			})
		}
		sort.Slice(bals, func(i, j int) bool {
			return bals[i]["account"].(uint32) < bals[j]["account"].(uint32)
		})
		stakeInfo, err := w.StakeInfo(ctx)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}

		if err := wdb.Close(); err != nil {
			return nil, err
		}
		expText, err := p8ExportDB(dbPath, "simnet", pubPass, privPass)
		if err != nil {
			return nil, err
		}
		return map[string]any{
			"tip_hash":     tipHash.String(),
			"tip_height":   tipHeight,
			"rescan_point": rpStr,
			"detached":     detachedHashes,
			"balances":     bals,
			"stake_info": map[string]any{
				"all_mempool_tix": stakeInfo.AllMempoolTix,
				"own_mempool_tix": stakeInfo.OwnMempoolTix,
				"immature":        stakeInfo.Immature,
				"live":            stakeInfo.Live,
				"voted":           stakeInfo.Voted,
				"missed":          stakeInfo.Missed,
				"revoked":         stakeInfo.Revoked,
				"expired":         stakeInfo.Expired,
				"total_subsidy":   int64(stakeInfo.TotalSubsidy),
			},
			"notifications": capturedNtfns,
			"export":        expText,
		}, nil
	}

	genesisBirth := &udb.BirthdayState{
		Hash:          params.GenesisHash,
		Height:        0,
		SetFromHeight: false,
		SetFromTime:   false,
	}
	resGenesis, err := runHistory(genesisBirth)
	if err != nil {
		return nil, err
	}

	postBirth := &udb.BirthdayState{
		Hash:          *postBirthHash,
		Height:        req.PostGenesisBirthH,
		SetFromHeight: false,
		SetFromTime:   false,
	}
	resPostBirth, err := runHistory(postBirth)
	if err != nil {
		return nil, err
	}

	return map[string]any{
		"genesis":      resGenesis,
		"post_genesis": resPostBirth,
	}, nil
}

func handleP8SameSeedRestore(ctx context.Context, raw json.RawMessage) (any, error) {
	type blkCFSpec struct {
		Block   string `json:"block"`
		CFilter string `json:"cfilter"`
	}
	var req struct {
		Seed            string      `json:"seed"`
		GapLimit        uint32      `json:"gap_limit"`
		AccountGapLimit int         `json:"account_gap_limit"`
		Blocks          []blkCFSpec `json:"blocks"`
		UsedAddrs       []string    `json:"used_addrs"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	params, err := paramsByName("simnet")
	if err != nil {
		return nil, err
	}
	seed, err := hex.DecodeString(req.Seed)
	if err != nil {
		return nil, err
	}

	headers := make([]*wire.BlockHeader, 0, len(req.Blocks))
	cfs := make([]*gcs.FilterV2, 0, len(req.Blocks))
	blkMap := map[chainhash.Hash]*wire.MsgBlock{params.GenesisHash: params.GenesisBlock}
	rescanMap := make(map[chainhash.Hash][]*wire.MsgTx, len(req.Blocks))
	for _, sp := range req.Blocks {
		bb, err := hex.DecodeString(sp.Block)
		if err != nil {
			return nil, err
		}
		blk := new(wire.MsgBlock)
		if err := blk.FromBytes(bb); err != nil {
			return nil, err
		}
		cfb, err := hex.DecodeString(sp.CFilter)
		if err != nil {
			return nil, err
		}
		cf, err := gcs.FromBytesV2(blockcf2.B, blockcf2.M, cfb)
		if err != nil {
			return nil, err
		}
		hdr := blk.Header
		bh := hdr.BlockHash()
		headers = append(headers, &hdr)
		cfs = append(cfs, cf)
		blkMap[bh] = blk
		if len(blk.Transactions) > 0 {
			rescanMap[bh] = blk.Transactions
		}
	}

	usedSet := make(map[string]struct{}, len(req.UsedAddrs))
	for _, a := range req.UsedAddrs {
		usedSet[a] = struct{}{}
	}

	pubPass := wallet.InsecurePubPassphrase
	privPass := "private"

	runVariant := func(useExists bool) (map[string]any, error) {
		dir, err := os.MkdirTemp("", "purse-p8-restore-*")
		if err != nil {
			return nil, err
		}
		defer os.RemoveAll(dir)
		dbPath := filepath.Join(dir, "wallet.db")
		rawDB, err := walletdb.Create("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		if err := udb.Initialize(ctx, rawDB, params, seed, []byte(pubPass), []byte(privPass)); err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		_, txStore, err := udb.Open(ctx, rawDB, params, []byte(pubPass))
		if err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		if err := walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
			ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
			for i, h := range headers {
				bh := h.BlockHash()
				if err := txStore.ExtendMainChain(ns, h, &bh, cfs[i]); err != nil {
					return err
				}
			}
			return nil
		}); err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		if err := rawDB.Close(); err != nil {
			return nil, err
		}

		wdb, err := wallet.OpenDB("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   []byte(pubPass),
			Params:          params,
			GapLimit:        req.GapLimit,
			AccountGapLimit: req.AccountGapLimit,
		})
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if err := w.Unlock(ctx, []byte(privPass), nil); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		base := &mockP6Backend{blocks: blkMap, rescanTxs: rescanMap}
		var n wallet.NetworkBackend = base
		if useExists {
			n = &mockP6ExistsBackend{mockP6Backend: base, used: usedSet}
		}
		if err := w.DiscoverActiveAddresses(ctx, n, &params.GenesisHash, true, req.GapLimit); err != nil {
			_ = wdb.Close()
			return nil, err
		}
		if err := w.RescanFromHeight(ctx, n, 0); err != nil {
			_ = wdb.Close()
			return nil, err
		}

		ct, err := w.CoinType(ctx)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		acctsRes, err := w.Accounts(ctx)
		if err != nil {
			_ = wdb.Close()
			return nil, err
		}
		accts := make([]map[string]any, 0, len(acctsRes.Accounts))
		for _, a := range acctsRes.Accounts {
			accts = append(accts, map[string]any{
				"num":          a.AccountNumber,
				"name":         a.AccountName,
				"last_ext":     a.LastUsedExternalIndex,
				"last_int":     a.LastUsedInternalIndex,
				"last_ret_ext": a.LastReturnedExternalIndex,
				"last_ret_int": a.LastReturnedInternalIndex,
				"total":        int64(a.TotalBalance),
			})
		}
		sort.Slice(accts, func(i, j int) bool {
			return accts[i]["num"].(uint32) < accts[j]["num"].(uint32)
		})
		if err := wdb.Close(); err != nil {
			return nil, err
		}
		expText, err := p8ExportDB(dbPath, "simnet", pubPass, privPass)
		if err != nil {
			return nil, err
		}
		return map[string]any{
			"coin_type": ct,
			"accounts":  accts,
			"export":    expText,
		}, nil
	}

	existsRes, err := runVariant(true)
	if err != nil {
		return nil, err
	}
	cfilterRes, err := runVariant(false)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"exists":  existsRes,
		"cfilter": cfilterRes,
	}, nil
}
