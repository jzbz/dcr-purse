// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Stateful Go dcrwallet 54b85b33 RPC-sync oracle for Milestone M2 live-node
// acceptance (simnet against dcrd release-v2.1.7 and dcroxide 1587ca1, and
// testnet3 account-by-account comparison).
package main

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/chain"
	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/udb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/walletexport"
)

type session struct {
	id         int
	netName    string
	params     *chaincfg.Params
	dbPath     string
	pubPass    []byte
	privPass   []byte
	db         wallet.DB
	w          *wallet.Wallet
	cancel     context.CancelFunc
	loopDone   chan struct{}
	syncedOnce atomic.Bool
	syncedCh   chan struct{}
	lastErrMu  sync.Mutex
	lastErr    string
}

var (
	sessMu   sync.Mutex
	nextID   = 1
	sessions = map[int]*session{}
)

func paramsForNet(netName string) (*chaincfg.Params, string, error) {
	switch netName {
	case "simnet":
		return chaincfg.SimNetParams(), "19556", nil
	case "testnet3":
		return chaincfg.TestNet3Params(), "19109", nil
	default:
		return nil, "", fmt.Errorf("unsupported net %q", netName)
	}
}

type openReq struct {
	Net         string `json:"net"`
	SeedHex     string `json:"seed_hex"`
	DbPath      string `json:"db_path"`
	PubPass     string `json:"pub_pass"`
	PrivPass    string `json:"priv_pass"`
	RPCAddr     string `json:"rpc_addr"`
	RPCUser     string `json:"rpc_user"`
	RPCPass     string `json:"rpc_pass"`
	CAPEM       string `json:"ca_pem"`
	Insecure    bool   `json:"insecure"`
	BirthHeight uint32 `json:"birth_height,omitempty"`
	TimeoutSecs int    `json:"timeout_secs,omitempty"`
}

func handleOpen(raw json.RawMessage) (any, error) {
	var req openReq
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	params, defaultPort, err := paramsForNet(req.Net)
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(filepath.Dir(req.DbPath), 0o700); err != nil {
		return nil, err
	}
	pubPass := []byte(req.PubPass)
	privPass := []byte(req.PrivPass)
	if len(pubPass) == 0 {
		pubPass = []byte(wallet.InsecurePubPassphrase)
	}
	if len(privPass) == 0 {
		privPass = []byte("private")
	}

	var db wallet.DB
	if _, statErr := os.Stat(req.DbPath); os.IsNotExist(statErr) {
		seed, err := hex.DecodeString(req.SeedHex)
		if err != nil {
			return nil, fmt.Errorf("decode seed: %w", err)
		}
		db, err = wallet.CreateDB("bdb", req.DbPath)
		if err != nil {
			return nil, fmt.Errorf("wallet.CreateDB: %w", err)
		}
		if err := wallet.Create(context.Background(), db, pubPass, privPass, seed, params); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("wallet.Create: %w", err)
		}
	} else {
		db, err = wallet.OpenDB("bdb", req.DbPath)
		if err != nil {
			return nil, fmt.Errorf("wallet.OpenDB: %w", err)
		}
	}

	cfg := &wallet.Config{
		DB:              db,
		PubPassphrase:   pubPass,
		GapLimit:        20,
		AccountGapLimit: 10,
		ManualTickets:   false,
		Params:          params,
		RelayFee:        txrules.DefaultRelayFeePerKb,
		MixSplitLimit:   10,
	}
	w, err := wallet.Open(context.Background(), cfg)
	if err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("wallet.Open: %w", err)
	}
	if err := w.Unlock(context.Background(), privPass, nil); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("wallet.Unlock: %w", err)
	}

	if req.BirthHeight > 0 {
		bs := &udb.BirthdayState{
			Height:        req.BirthHeight,
			SetFromHeight: true,
		}
		if err := w.SetBirthState(context.Background(), bs); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("SetBirthState: %w", err)
		}
	}

	ctx, cancel := context.WithCancel(context.Background())
	sess := &session{
		netName:  req.Net,
		params:   params,
		dbPath:   req.DbPath,
		pubPass:  pubPass,
		privPass: privPass,
		db:       db,
		w:        w,
		cancel:   cancel,
		loopDone: make(chan struct{}),
		syncedCh: make(chan struct{}),
	}

	rpcOpts := &chain.RPCOptions{
		Address:     req.RPCAddr,
		DefaultPort: defaultPort,
		User:        req.RPCUser,
		Pass:        req.RPCPass,
		CA:          []byte(req.CAPEM),
		Insecure:    req.Insecure,
	}

	go func() {
		defer close(sess.loopDone)
		for {
			if ctx.Err() != nil {
				return
			}
			optsCopy := *rpcOpts
			s := chain.NewSyncer(w, &optsCopy)
			s.SetCallbacks(&chain.Callbacks{
				Synced: func(synced bool) {
					if synced && sess.syncedOnce.CompareAndSwap(false, true) {
						close(sess.syncedCh)
					}
				},
			})
			err := s.Run(ctx)
			if err != nil {
				if errors.Is(err, context.Canceled) || ctx.Err() != nil {
					return
				}
				sess.lastErrMu.Lock()
				sess.lastErr = err.Error()
				sess.lastErrMu.Unlock()
				select {
				case <-time.After(100 * time.Millisecond):
				case <-ctx.Done():
					return
				}
			}
		}
	}()

	timeout := 60 * time.Second
	if req.TimeoutSecs > 0 {
		timeout = time.Duration(req.TimeoutSecs) * time.Second
	}
	select {
	case <-sess.syncedCh:
	case <-time.After(timeout):
		cancel()
		<-sess.loopDone
		_ = db.Close()
		sess.lastErrMu.Lock()
		le := sess.lastErr
		sess.lastErrMu.Unlock()
		return nil, fmt.Errorf("timed out waiting for Go dcrwallet sync (last err: %s)", le)
	}

	sessMu.Lock()
	id := nextID
	nextID++
	sess.id = id
	sessions[id] = sess
	sessMu.Unlock()

	tipHash, tipHeight := w.MainChainTip(context.Background())
	return map[string]any{
		"session_id": id,
		"tip_hash":   tipHash.String(),
		"tip_height": tipHeight,
	}, nil
}

func getSession(id int) (*session, error) {
	sessMu.Lock()
	defer sessMu.Unlock()
	s, ok := sessions[id]
	if !ok {
		return nil, fmt.Errorf("unknown session %d", id)
	}
	return s, nil
}

func handleNewAccount(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID int    `json:"session_id"`
		Name      string `json:"name"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	s, err := getSession(req.SessionID)
	if err != nil {
		return nil, err
	}
	acct, err := s.w.NextAccount(context.Background(), req.Name)
	if err != nil {
		return nil, err
	}
	return map[string]any{"account": acct}, nil
}

func handleNewAddress(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID int    `json:"session_id"`
		Account   uint32 `json:"account"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	s, err := getSession(req.SessionID)
	if err != nil {
		return nil, err
	}
	addr, err := s.w.NewExternalAddress(context.Background(), req.Account, wallet.WithGapPolicyIgnore())
	if err != nil {
		return nil, err
	}
	return map[string]any{"address": addr.String()}, nil
}

func handleSendToAddress(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID int    `json:"session_id"`
		Account   uint32 `json:"account"`
		Address   string `json:"address"`
		Atoms     int64  `json:"atoms"`
		MinConf   int32  `json:"min_conf"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	s, err := getSession(req.SessionID)
	if err != nil {
		return nil, err
	}
	addr, err := stdaddr.DecodeAddress(req.Address, s.params)
	if err != nil {
		return nil, err
	}
	ver, script := addr.PaymentScript()
	out := &wire.TxOut{
		Value:    req.Atoms,
		Version:  ver,
		PkScript: script,
	}
	hash, err := s.w.SendOutputs(context.Background(), []*wire.TxOut{out}, req.Account, req.Account, req.MinConf)
	if err != nil {
		return nil, err
	}
	return map[string]any{"tx_hash": hash.String()}, nil
}

func handleWaitTip(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID   int    `json:"session_id"`
		WantHash    string `json:"want_hash,omitempty"`
		MinHeight   int32  `json:"min_height,omitempty"`
		TimeoutSecs int    `json:"timeout_secs,omitempty"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	s, err := getSession(req.SessionID)
	if err != nil {
		return nil, err
	}
	timeout := 30 * time.Second
	if req.TimeoutSecs > 0 {
		timeout = time.Duration(req.TimeoutSecs) * time.Second
	}
	deadline := time.Now().Add(timeout)
	for {
		h, ht := s.w.MainChainTip(context.Background())
		rp, _ := s.w.RescanPoint(context.Background())
		hashOK := req.WantHash == "" || h.String() == req.WantHash
		heightOK := ht >= req.MinHeight
		if hashOK && heightOK && rp == nil {
			return map[string]any{
				"tip_hash":   h.String(),
				"tip_height": ht,
			}, nil
		}
		if time.Now().After(deadline) {
			s.lastErrMu.Lock()
			le := s.lastErr
			s.lastErrMu.Unlock()
			return nil, fmt.Errorf("timed out waiting for tip (have %s@%d, want hash=%q min_h=%d, lastErr=%s)", h, ht, req.WantHash, req.MinHeight, le)
		}
		time.Sleep(25 * time.Millisecond)
	}
}

type accountBalOut struct {
	Account     uint32 `json:"account"`
	Total       int64  `json:"total"`
	Spendable   int64  `json:"spendable"`
	ImmatureCB  int64  `json:"immature_coinbase"`
	ImmatureSG  int64  `json:"immature_stake"`
	Unconfirmed int64  `json:"unconfirmed"`
	Locked      int64  `json:"locked"`
}

type txHistOut struct {
	Hash   string `json:"hash"`
	Height int32  `json:"height"`
	Fee    int64  `json:"fee"`
}

func handleSnapshot(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID int   `json:"session_id"`
		Confirms  int32 `json:"confirms"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	s, err := getSession(req.SessionID)
	if err != nil {
		return nil, err
	}
	ctx := context.Background()
	tipHash, tipHeight := s.w.MainChainTip(ctx)
	rp, err := s.w.RescanPoint(ctx)
	if err != nil {
		return nil, err
	}
	var rpStr string
	if rp != nil {
		rpStr = rp.String()
	}

	bals, err := s.w.AccountBalances(ctx, req.Confirms)
	if err != nil {
		return nil, err
	}
	balOut := make([]accountBalOut, 0, len(bals))
	for _, b := range bals {
		balOut = append(balOut, accountBalOut{
			Account:     b.Account,
			Total:       int64(b.Total),
			Spendable:   int64(b.Spendable),
			ImmatureCB:  int64(b.ImmatureCoinbaseRewards),
			ImmatureSG:  int64(b.ImmatureStakeGeneration),
			Unconfirmed: int64(b.Unconfirmed),
			Locked:      int64(b.LockedByTickets),
		})
	}

	txs := make([]txHistOut, 0)
	start := wallet.NewBlockIdentifierFromHeight(0)
	stop := wallet.NewBlockIdentifierFromHeight(-1)
	err = s.w.GetTransactions(ctx, func(b *wallet.Block) (bool, error) {
		ht := int32(-1)
		if b.Header != nil {
			ht = int32(b.Header.Height)
		}
		for _, tx := range b.Transactions {
			txs = append(txs, txHistOut{
				Hash:   tx.Hash.String(),
				Height: ht,
				Fee:    int64(tx.Fee),
			})
		}
		return false, nil
	}, start, stop)
	if err != nil {
		return nil, err
	}

	unmined := make([]string, 0)
	utxs, err := s.w.UnminedTransactions(ctx)
	if err != nil {
		return nil, err
	}
	for _, tx := range utxs {
		unmined = append(unmined, tx.TxHash().String())
	}

	// Ensure chainhash/dcrutil remain cleanly used.
	var _ *chainhash.Hash = &tipHash
	var _ dcrutil.Amount

	return map[string]any{
		"tip_hash":     tipHash.String(),
		"tip_height":   tipHeight,
		"rescan_point": rpStr,
		"balances":     balOut,
		"transactions": txs,
		"unmined":      unmined,
	}, nil
}

func handleClose(raw json.RawMessage) (any, error) {
	var req struct {
		SessionID  int    `json:"session_id"`
		ExportPath string `json:"export_path,omitempty"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	sessMu.Lock()
	s, ok := sessions[req.SessionID]
	if ok {
		delete(sessions, req.SessionID)
	}
	sessMu.Unlock()
	if !ok {
		return nil, fmt.Errorf("unknown session %d", req.SessionID)
	}

	s.cancel()
	<-s.loopDone
	if err := s.db.Close(); err != nil {
		return nil, err
	}

	var expRes *walletexport.ExportResult
	if req.ExportPath != "" {
		pub := string(s.pubPass)
		priv := string(s.privPass)
		r, err := walletexport.Export(walletexport.ExportArgs{
			Path:     s.dbPath,
			Out:      req.ExportPath,
			Network:  s.netName,
			PubPass:  &pub,
			PrivPass: &priv,
			Exporter: "tools/oracle/cmd/rpcsync",
		})
		if err != nil {
			return nil, fmt.Errorf("walletexport.Export: %w", err)
		}
		expRes = &r
	}

	return map[string]any{
		"closed": true,
		"export": expRes,
	}, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"rpcsync.open":            handleOpen,
		"rpcsync.new_account":     handleNewAccount,
		"rpcsync.new_address":     handleNewAddress,
		"rpcsync.send_to_address": handleSendToAddress,
		"rpcsync.wait_tip":        handleWaitTip,
		"rpcsync.snapshot":        handleSnapshot,
		"rpcsync.close":           handleClose,
	})
}
