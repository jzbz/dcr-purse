// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// Phase 5 wallet-session operations: accounts, chain queries, ChainSwitch,
// RescanFromHeight, DiscoverActiveAddresses, scripted backend replay for
// discovery/rescan, and NotificationServer capture/drain.

import (
	"encoding/json"
	"sort"
	"sync"
	"time"

	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletPhase5Ops {
		ops[name] = def
	}
}

var walletPhase5Ops = map[string]opDef{
	"wallet.next_account":              {walletSession, "Wallet.NextAccount", walletNextAccount},
	"wallet.rename_account":            {walletSession, "Wallet.RenameAccount", walletRenameAccount},
	"wallet.main_chain_tip":            {walletSession, "Wallet.MainChainTip", walletMainChainTip},
	"wallet.block_in_main_chain":       {walletSession, "Wallet.BlockInMainChain", walletBlockInMainChain},
	"wallet.rescan_point":              {walletSession, "Wallet.RescanPoint", walletRescanPoint},
	"wallet.chain_switch":              {walletSession, "Wallet.ChainSwitch", walletChainSwitch},
	"wallet.rescan_from_height":        {walletSession, "Wallet.RescanFromHeight", walletRescanFromHeight},
	"wallet.discover_active_addresses": {walletSession, "Wallet.DiscoverActiveAddresses", walletDiscoverActiveAddresses},
	"wallet.backend_script_block":      {walletSession, "recordingBackend.scriptBlock", walletBackendScriptBlock},
	"wallet.backend_script_rescan":     {walletSession, "recordingBackend.scriptRescan", walletBackendScriptRescan},
	"wallet.backend_script_used_addrs": {walletSession, "recordingBackend.scriptUsedAddrs", walletBackendScriptUsedAddrs},
	"wallet.ntfn_subscribe":            {walletSession, "NotificationServer.Subscribe", walletNtfnSubscribe},
	"wallet.ntfn_drain":                {walletSession, "NotificationServer.Drain", walletNtfnDrain},
}

// sessionNotifications captures all four event streams from Go's
// NotificationServer with deterministic drain semantics (close -> join ->
// re-subscribe on wallet.ntfn_drain so every event emitted before drain is
// guaranteed collected with zero races).
type sessionNotifications struct {
	w *wallet.Wallet

	txClient   wallet.TransactionNotificationsClient
	acctClient wallet.AccountNotificationsClient
	tipClient  wallet.MainTipChangedNotificationsClient
	remClient  wallet.RemovedTransactionNotificationsClient

	txDone   chan struct{}
	acctDone chan struct{}
	tipDone  chan struct{}
	remDone  chan struct{}

	mu         sync.Mutex
	txEvents   []any
	acctEvents []any
	tipEvents  []any
	remEvents  []string
}

func newSessionNotifications(w *wallet.Wallet) *sessionNotifications {
	s := &sessionNotifications{w: w}
	s.start()
	return s
}

func (s *sessionNotifications) start() {
	s.txClient = s.w.NtfnServer.TransactionNotifications()
	s.acctClient = s.w.NtfnServer.AccountNotifications()
	s.tipClient = s.w.NtfnServer.MainTipChangedNotifications()
	s.remClient = s.w.NtfnServer.RemovedTransactionNotifications()

	s.txDone = make(chan struct{})
	go func() {
		defer close(s.txDone)
		for n := range s.txClient.C {
			ev := encodeTxNotification(n)
			s.mu.Lock()
			s.txEvents = append(s.txEvents, ev)
			s.mu.Unlock()
		}
	}()

	s.acctDone = make(chan struct{})
	go func() {
		defer close(s.acctDone)
		for n := range s.acctClient.C {
			ev := map[string]any{
				"account": n.AccountNumber,
				"name":    n.AccountName,
				"ext_cnt": n.ExternalKeyCount,
				"int_cnt": n.InternalKeyCount,
				"imp_cnt": n.ImportedKeyCount,
			}
			s.mu.Lock()
			s.acctEvents = append(s.acctEvents, ev)
			s.mu.Unlock()
		}
	}()

	s.tipDone = make(chan struct{})
	go func() {
		defer close(s.tipDone)
		for n := range s.tipClient.C {
			att := make([]string, 0, len(n.AttachedBlocks))
			for _, h := range n.AttachedBlocks {
				att = append(att, h.String())
			}
			det := make([]string, 0, len(n.DetachedBlocks))
			for _, h := range n.DetachedBlocks {
				det = append(det, h.String())
			}
			ev := map[string]any{
				"attached":   att,
				"detached":   det,
				"new_height": n.NewHeight,
			}
			s.mu.Lock()
			s.tipEvents = append(s.tipEvents, ev)
			s.mu.Unlock()
		}
	}()

	s.remDone = make(chan struct{})
	go func() {
		defer close(s.remDone)
		for n := range s.remClient.C {
			h := n.TxHash.String()
			s.mu.Lock()
			s.remEvents = append(s.remEvents, h)
			s.mu.Unlock()
		}
	}()
}

func (s *sessionNotifications) stop() {
	s.txClient.Done()
	s.acctClient.Done()
	s.tipClient.Done()
	s.remClient.Done()
	<-s.txDone
	<-s.acctDone
	<-s.tipDone
	<-s.remDone
}

func (s *sessionNotifications) close() {
	s.stop()
}

func (s *sessionNotifications) drain() map[string]any {
	s.stop()
	txEv := s.txEvents
	if txEv == nil {
		txEv = []any{}
	}
	acctEv := s.acctEvents
	if acctEv == nil {
		acctEv = []any{}
	}
	tipEv := s.tipEvents
	if tipEv == nil {
		tipEv = []any{}
	}
	remEv := s.remEvents
	if remEv == nil {
		remEv = []string{}
	}
	s.txEvents = nil
	s.acctEvents = nil
	s.tipEvents = nil
	s.remEvents = nil
	s.start()
	return map[string]any{
		"tx_events":      txEv,
		"account_events": acctEv,
		"tip_events":     tipEv,
		"removed_events": remEv,
	}
}

func encodeNtfnSummary(s wallet.TransactionSummary) map[string]any {
	m := txSummaryValue(&s)
	// Strip timestamp from summary equality when timestamps depend on clock
	// (though oprunner injects the clock, keeping timestamp~c marks it cleanly).
	ts := m["timestamp"]
	delete(m, "timestamp")
	m["timestamp~c"] = ts
	return m
}

func encodeTxNotification(n *wallet.TransactionNotifications) map[string]any {
	attached := make([]any, 0, len(n.AttachedBlocks))
	for _, b := range n.AttachedBlocks {
		var bh any
		if b.Header != nil {
			bh = b.Header.BlockHash().String()
		}
		txs := make([]any, 0, len(b.Transactions))
		for _, s := range b.Transactions {
			txs = append(txs, encodeNtfnSummary(s))
		}
		attached = append(attached, map[string]any{
			"hash": bh,
			"txs":  txs,
		})
	}
	detached := make([]string, 0, len(n.DetachedBlocks))
	for _, dh := range n.DetachedBlocks {
		detached = append(detached, dh.BlockHash().String())
	}
	unmined := make([]any, 0, len(n.UnminedTransactions))
	for _, s := range n.UnminedTransactions {
		unmined = append(unmined, encodeNtfnSummary(s))
	}
	uhashes := make([]string, 0, len(n.UnminedTransactionHashes))
	for _, h := range n.UnminedTransactionHashes {
		uhashes = append(uhashes, h.String())
	}
	sort.Strings(uhashes)
	bals := append([]wallet.AccountBalance(nil), n.NewBalances...)
	sort.Slice(bals, func(i, j int) bool { return bals[i].Account < bals[j].Account })
	balOut := make([]any, 0, len(bals))
	for _, b := range bals {
		balOut = append(balOut, map[string]any{
			"account": b.Account,
			"total":   int64(b.TotalBalance),
		})
	}
	return map[string]any{
		"attached_blocks": attached,
		"detached_blocks": detached,
		"unmined":         unmined,
		"unmined_hashes":  uhashes,
		"new_balances":    balOut,
	}
}

func walletNextAccount(r *runner, c *opCtx, a *opArgs) (any, error) {
	name, err := a.str("name")
	if err != nil {
		return nil, err
	}
	return r.session.NextAccount(r.ctx, name)
}

func walletRenameAccount(r *runner, c *opCtx, a *opArgs) (any, error) {
	acct, err := a.u32("account")
	if err != nil {
		return nil, err
	}
	name, err := a.str("name")
	if err != nil {
		return nil, err
	}
	return nil, r.session.RenameAccount(r.ctx, acct, name)
}

func walletMainChainTip(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, height := r.session.MainChainTip(r.ctx)
	return map[string]any{"hash": h.String(), "height": height}, nil
}

func walletBlockInMainChain(r *runner, c *opCtx, a *opArgs) (any, error) {
	raw, ok := a.raw("block")
	if !ok {
		return nil, scriptErrorf("%s: missing argument block", a.op)
	}
	h, err := r.sessionBlockHash(raw, a.op+" block")
	if err != nil {
		return nil, err
	}
	have, inv, err := r.session.BlockInMainChain(r.ctx, &h)
	if err != nil {
		return nil, err
	}
	return map[string]any{"have": have, "invalidated": inv}, nil
}

func walletRescanPoint(r *runner, c *opCtx, a *opArgs) (any, error) {
	rp, err := r.session.RescanPoint(r.ctx)
	if err != nil {
		return nil, err
	}
	if rp == nil {
		return nil, nil
	}
	return rp.String(), nil
}

// sessionBlockHash resolves a block reference (label, "genesis", or 64-hex hash)
// inside a wallet session.
func (r *runner) sessionBlockHash(raw []byte, what string) (chainhash.Hash, error) {
	var s string
	if err := json.Unmarshal(raw, &s); err != nil {
		return chainhash.Hash{}, scriptErrorf("%s: expected string block ref", what)
	}
	if s == "genesis" {
		return r.params.GenesisHash, nil
	}
	if h, ok := r.blocks[s]; ok {
		return h, nil
	}
	h, err := chainhash.NewHashFromStr(s)
	if err != nil {
		return chainhash.Hash{}, scriptErrorf("%s: unknown block label or hash %q", what, s)
	}
	return *h, nil
}

func walletChainSwitch(r *runner, c *opCtx, a *opArgs) (any, error) {
	type blockSpec struct {
		Label        string   `json:"label"`
		Parent       string   `json:"parent"`
		Height       *uint32  `json:"height"`
		VoteBits     *uint32  `json:"votebits"`
		StakeVersion *uint32  `json:"stakeversion"`
		Time         *int64   `json:"time"`
		Txs          []string `json:"txs"`
		Filter       []string `json:"filter"`
		Unscanned    bool     `json:"unscanned"`
	}
	var specs []blockSpec
	if err := a.decode("blocks", &specs); err != nil {
		return nil, err
	}
	if len(specs) == 0 {
		return nil, scriptErrorf("%s: blocks must be non-empty", a.op)
	}

	tipHash, tipHeight := r.session.MainChainTip(r.ctx)
	prevHash := tipHash
	prevHeight := tipHeight
	nodes := make([]*wallet.BlockNode, 0, len(specs))
	newLabels := make(map[string]chainhash.Hash)

	for i, sp := range specs {
		if sp.Parent != "" {
			var ph chainhash.Hash
			if lh, ok := newLabels[sp.Parent]; ok {
				ph = lh
			} else if bh, ok := r.blocks[sp.Parent]; ok {
				ph = bh
			} else if sp.Parent == "genesis" {
				ph = r.params.GenesisHash
			} else {
				parsed, err := chainhash.NewHashFromStr(sp.Parent)
				if err != nil {
					return nil, scriptErrorf("%s: block[%d] unknown parent %q", a.op, i, sp.Parent)
				}
				ph = *parsed
			}
			prevHash = ph
			if ph == r.params.GenesisHash {
				prevHeight = 0
			} else if hdr, err := r.session.BlockHeader(r.ctx, &ph); err == nil {
				prevHeight = int32(hdr.Height)
			}
		}
		var h32 uint32
		if sp.Height != nil {
			h32 = *sp.Height
		} else {
			h32 = uint32(prevHeight + 1)
		}
		voteBits := uint16(1)
		if sp.VoteBits != nil {
			voteBits = uint16(*sp.VoteBits)
		}
		stakeVer := uint32(0)
		if sp.StakeVersion != nil {
			stakeVer = *sp.StakeVersion
		}
		ts := r.chainTime + int64(h32)*300
		if sp.Time != nil {
			ts = *sp.Time
		}

		r.nonce++
		header := &wire.BlockHeader{
			Version:      7,
			PrevBlock:    prevHash,
			MerkleRoot:   detHash("merkle", h32, r.nonce),
			StakeRoot:    detHash("stake", h32, r.nonce),
			VoteBits:     voteBits,
			Bits:         r.params.PowLimitBits,
			Height:       h32,
			Timestamp:    time.Unix(ts, 0),
			Nonce:        r.nonce,
			StakeVersion: stakeVer,
		}

		var relTxs []*wire.MsgTx
		if !sp.Unscanned {
			relTxs = make([]*wire.MsgTx, 0, len(sp.Txs))
		}
		var data [][]byte
		for _, l := range sp.Txs {
			rec, ok := r.txs[l]
			if !ok {
				return nil, scriptErrorf("%s: unknown transaction label %q", a.op, l)
			}
			if !sp.Unscanned {
				relTxs = append(relTxs, &rec.MsgTx)
			}
			for _, out := range rec.MsgTx.TxOut {
				data = append(data, out.PkScript)
			}
		}
		for _, l := range sp.Filter {
			rec, ok := r.txs[l]
			if !ok {
				return nil, scriptErrorf("%s: unknown filter transaction label %q", a.op, l)
			}
			for _, out := range rec.MsgTx.TxOut {
				data = append(data, out.PkScript)
			}
		}
		cf, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, blockcf2.Key(&header.MerkleRoot), data)
		if err != nil {
			return nil, err
		}
		bh := header.BlockHash()
		node := wallet.NewBlockNode(header, &bh, cf, relTxs)
		r.forest.AddBlockNode(node)
		nodes = append(nodes, node)
		if sp.Label != "" {
			newLabels[sp.Label] = bh
		}
		prevHash = bh
		prevHeight = int32(h32)
	}

	prev, err := r.session.ChainSwitch(r.ctx, &r.forest, nodes)
	if err != nil {
		return nil, err
	}
	detached := make([]string, 0, len(prev))
	for _, n := range prev {
		detached = append(detached, n.Hash.String())
		r.forest.AddBlockNode(n)
	}
	for label, bh := range newLabels {
		r.blocks[label] = bh
	}
	newTip, newHeight := r.session.MainChainTip(r.ctx)
	rp, err := r.session.RescanPoint(r.ctx)
	if err != nil {
		return nil, err
	}
	var rpVal any
	if rp != nil {
		rpVal = rp.String()
	}
	return map[string]any{
		"tip":          map[string]any{"hash": newTip.String(), "height": newHeight},
		"detached":     detached,
		"rescan_point": rpVal,
	}, nil
}

func sessionRecordingBackend(r *runner, op string) (*recordingBackend, error) {
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, err
	}
	rb, ok := n.(*recordingBackend)
	if !ok {
		return nil, scriptErrorf("%s: session has no recording backend", op)
	}
	return rb, nil
}

func walletBackendScriptBlock(r *runner, c *opCtx, a *opArgs) (any, error) {
	rb, err := sessionRecordingBackend(r, a.op)
	if err != nil {
		return nil, err
	}
	raw, ok := a.raw("block")
	if !ok {
		return nil, scriptErrorf("%s: missing argument block", a.op)
	}
	bh, err := r.sessionBlockHash(raw, a.op+" block")
	if err != nil {
		return nil, err
	}
	hdr, err := r.session.BlockHeader(r.ctx, &bh)
	if err != nil {
		return nil, err
	}
	var txLabels []string
	if a.has("txs") {
		if err := a.decode("txs", &txLabels); err != nil {
			return nil, err
		}
	}
	var stxLabels []string
	if a.has("stxs") {
		if err := a.decode("stxs", &stxLabels); err != nil {
			return nil, err
		}
	}
	blk := &wire.MsgBlock{Header: *hdr}
	for _, l := range txLabels {
		rec, ok := r.txs[l]
		if !ok {
			return nil, scriptErrorf("%s: unknown tx label %q", a.op, l)
		}
		blk.Transactions = append(blk.Transactions, &rec.MsgTx)
	}
	for _, l := range stxLabels {
		rec, ok := r.txs[l]
		if !ok {
			return nil, scriptErrorf("%s: unknown stx label %q", a.op, l)
		}
		blk.STransactions = append(blk.STransactions, &rec.MsgTx)
	}
	rb.mu.Lock()
	if rb.blocks == nil {
		rb.blocks = map[chainhash.Hash]*wire.MsgBlock{
			r.params.GenesisHash: r.params.GenesisBlock,
		}
	}
	rb.blocks[bh] = blk
	rb.mu.Unlock()
	return nil, nil
}

func walletBackendScriptRescan(r *runner, c *opCtx, a *opArgs) (any, error) {
	rb, err := sessionRecordingBackend(r, a.op)
	if err != nil {
		return nil, err
	}
	raw, ok := a.raw("block")
	if !ok {
		return nil, scriptErrorf("%s: missing argument block", a.op)
	}
	bh, err := r.sessionBlockHash(raw, a.op+" block")
	if err != nil {
		return nil, err
	}
	var txLabels []string
	if err := a.decode("txs", &txLabels); err != nil {
		return nil, err
	}
	txs := make([]*wire.MsgTx, 0, len(txLabels))
	for _, l := range txLabels {
		rec, ok := r.txs[l]
		if !ok {
			return nil, scriptErrorf("%s: unknown tx label %q", a.op, l)
		}
		txs = append(txs, &rec.MsgTx)
	}
	rb.mu.Lock()
	rb.rescanScripted = true
	if rb.rescanMap == nil {
		rb.rescanMap = make(map[chainhash.Hash][]*wire.MsgTx)
	}
	if len(txs) > 0 {
		rb.rescanMap[bh] = append(rb.rescanMap[bh], txs...)
	}
	rb.mu.Unlock()
	return nil, nil
}

func walletBackendScriptUsedAddrs(r *runner, c *opCtx, a *opArgs) (any, error) {
	rb, err := sessionRecordingBackend(r, a.op)
	if err != nil {
		return nil, err
	}
	var addrs []string
	if err := a.decode("addrs", &addrs); err != nil {
		return nil, err
	}
	rb.mu.Lock()
	if rb.usedAddrs == nil {
		rb.usedAddrs = make(map[string]struct{}, len(addrs))
	}
	for _, s := range addrs {
		rb.usedAddrs[s] = struct{}{}
	}
	rb.mu.Unlock()
	return nil, nil
}

func walletRescanFromHeight(r *runner, c *opCtx, a *opArgs) (any, error) {
	startHeight, err := a.i32("start_height")
	if err != nil {
		return nil, err
	}
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, err
	}
	if err := r.session.RescanFromHeight(r.ctx, n, startHeight); err != nil {
		return nil, err
	}
	rp, err := r.session.RescanPoint(r.ctx)
	if err != nil {
		return nil, err
	}
	var rpVal any
	if rp != nil {
		rpVal = rp.String()
	}
	return map[string]any{"rescan_point": rpVal}, nil
}

func walletDiscoverActiveAddresses(r *runner, c *opCtx, a *opArgs) (any, error) {
	raw, ok := a.raw("start_block")
	if !ok {
		return nil, scriptErrorf("%s: missing argument start_block", a.op)
	}
	startBlock, err := r.sessionBlockHash(raw, a.op+" start_block")
	if err != nil {
		return nil, err
	}
	discoverAccts, err := a.optBool("discover_accts", false)
	if err != nil {
		return nil, err
	}
	gapLimit, err := a.optU32("gap_limit", r.session.GapLimit())
	if err != nil {
		return nil, err
	}
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, err
	}
	if rb, ok := n.(*recordingBackend); ok {
		rb.mu.Lock()
		hasUsed := rb.usedAddrs != nil
		rb.mu.Unlock()
		if hasUsed {
			n = &recordingExistsBackend{rb}
		}
	}
	if err := r.session.DiscoverActiveAddresses(r.ctx, n, &startBlock, discoverAccts, gapLimit); err != nil {
		return nil, err
	}
	ct, err := r.session.CoinType(r.ctx)
	if err != nil {
		return nil, err
	}
	res, err := r.session.Accounts(r.ctx)
	if err != nil {
		return nil, err
	}
	accts := append([]wallet.AccountResult(nil), res.Accounts...)
	sort.Slice(accts, func(i, j int) bool {
		return accts[i].AccountNumber < accts[j].AccountNumber
	})
	acctOut := make([]any, 0, len(accts))
	for _, ac := range accts {
		acctOut = append(acctOut, map[string]any{
			"account":       ac.AccountNumber,
			"name":          ac.AccountName,
			"last_used_ext": ac.LastUsedExternalIndex,
			"last_used_int": ac.LastUsedInternalIndex,
		})
	}
	return map[string]any{
		"coin_type": ct,
		"accounts":  acctOut,
	}, nil
}

func walletNtfnSubscribe(r *runner, c *opCtx, a *opArgs) (any, error) {
	if r.ntfns != nil {
		r.ntfns.close()
	}
	r.ntfns = newSessionNotifications(r.session)
	return nil, nil
}

func walletNtfnDrain(r *runner, c *opCtx, a *opArgs) (any, error) {
	if r.ntfns == nil {
		return nil, scriptErrorf("%s: not subscribed (call wallet.ntfn_subscribe first)", a.op)
	}
	return r.ntfns.drain(), nil
}
