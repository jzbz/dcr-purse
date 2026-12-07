// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command jsonrpc runs upstream decred.org/dcrwallet/v5/internal/rpc/jsonrpc.Server
// (parity pin 54b85b33) over a loopback TCP listener for golden-capture
// differential testing against purse-jsonrpc.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"sync"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/cmd/jsonrpc/internal/jsonrpc"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/jsonrpc/internal/loader"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

func init() {
	// Match dcrwallet.go:38 daemon error separator (ADR-0011).
	errors.Separator = ":: "
}

type mockLoggers struct {
	subsystems []string
}

func (m *mockLoggers) Subsystems() []string {
	return m.subsystems
}

func (m *mockLoggers) SetLevels(levelSpec string) error {
	if levelSpec == "invalid" {
		return fmt.Errorf("invalid level %q", levelSpec)
	}
	return nil
}

type mockNetworkBackend struct {
	mu        sync.Mutex
	published []*wire.MsgTx
	synced    bool
	syncH     int32
}

func (m *mockNetworkBackend) Blocks(ctx context.Context, blockHashes []*chainhash.Hash) ([]*wire.MsgBlock, error) {
	return nil, nil
}

func (m *mockNetworkBackend) CFiltersV2(ctx context.Context, blockHashes []*chainhash.Hash) ([]wallet.FilterProof, error) {
	elem := [][]byte{{0x76, 0xa9, 0x14, 0x01, 0x02, 0x03}}
	f, err := gcs.NewFilterV2(19, 784931, [16]byte{}, elem)
	if err != nil {
		return nil, err
	}
	out := make([]wallet.FilterProof, len(blockHashes))
	for i := range out {
		out[i] = wallet.FilterProof{Filter: f}
	}
	return out, nil
}

func (m *mockNetworkBackend) PublishTransactions(ctx context.Context, txs ...*wire.MsgTx) error {
	m.mu.Lock()
	m.published = append(m.published, txs...)
	m.mu.Unlock()
	return nil
}

func (m *mockNetworkBackend) PublishMixMessages(ctx context.Context, msgs ...mixing.Message) error {
	return nil
}

func (m *mockNetworkBackend) LoadTxFilter(ctx context.Context, reload bool, addrs []stdaddr.Address, outpoints []wire.OutPoint) error {
	return nil
}

func (m *mockNetworkBackend) Rescan(ctx context.Context, blocks []chainhash.Hash, save func(block *chainhash.Hash, txs []*wire.MsgTx) error) error {
	return nil
}

func (m *mockNetworkBackend) StakeDifficulty(ctx context.Context) (dcrutil.Amount, error) {
	return 200_000_000, nil
}

func (m *mockNetworkBackend) Synced(ctx context.Context) (bool, int32) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.synced, m.syncH
}

func (m *mockNetworkBackend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithCancel(ctx)
}

type startArgs struct {
	DBDir              string   `json:"db_dir"`
	Network            string   `json:"network"`
	PubPass            string   `json:"pub_pass"`
	LoadWallet         bool     `json:"load_wallet"`
	GapLimit           uint32   `json:"gap_limit"`
	AccountGapLimit    int      `json:"account_gap_limit"`
	RelayFee           int64    `json:"relay_fee"`
	AuthUser           string   `json:"auth_user"`
	AuthPass           string   `json:"auth_pass"`
	MaxPOSTClients     *int64   `json:"max_post_clients"`
	MaxWSClients       *int64   `json:"max_ws_clients"`
	MockBackend        bool     `json:"mock_backend"`
	Synced             bool     `json:"synced"`
	SyncHeight         int32    `json:"sync_height"`
	MixingEnabled      bool     `json:"mixing_enabled"`
	MixAccount         string   `json:"mix_account"`
	MixBranch          uint32   `json:"mix_branch"`
	MixChangeAccount   string   `json:"mix_change_account"`
	TicketSplitAccount string   `json:"ticket_split_account"`
	VSPHost            string   `json:"vsp_host"`
	Subsystems         []string `json:"subsystems"`
}

type stopArgs struct {
	SessionID int `json:"session_id"`
}

type session struct {
	cancel context.CancelFunc
	server *jsonrpc.Server
	ldr    *loader.Loader
	loaded bool
}

func parseNet(name string) (*chaincfg.Params, error) {
	switch name {
	case "mainnet":
		return chaincfg.MainNetParams(), nil
	case "testnet3":
		return chaincfg.TestNet3Params(), nil
	case "simnet":
		return chaincfg.SimNetParams(), nil
	case "regnet":
		return chaincfg.RegNetParams(), nil
	default:
		return nil, fmt.Errorf("unknown network %q", name)
	}
}

func main() {
	var (
		mu       sync.Mutex
		nextID   = 1
		sessions = make(map[int]*session)
	)

	stopSession := func(id int) error {
		mu.Lock()
		s, ok := sessions[id]
		if ok {
			delete(sessions, id)
		}
		mu.Unlock()
		if !ok {
			return fmt.Errorf("unknown session %d", id)
		}
		s.cancel()
		s.server.Stop()
		if s.loaded {
			_ = s.ldr.UnloadWallet()
		}
		return nil
	}

	defer func() {
		mu.Lock()
		ids := make([]int, 0, len(sessions))
		for id := range sessions {
			ids = append(ids, id)
		}
		mu.Unlock()
		for _, id := range ids {
			_ = stopSession(id)
		}
	}()

	linejson.Serve(map[string]linejson.Handler{
		"start": func(raw json.RawMessage) (any, error) {
			var args startArgs
			if err := json.Unmarshal(raw, &args); err != nil {
				return nil, err
			}
			params, err := parseNet(args.Network)
			if err != nil {
				return nil, err
			}
			gapLimit := args.GapLimit
			if gapLimit == 0 {
				gapLimit = 20
			}
			acctGap := args.AccountGapLimit
			if acctGap == 0 {
				acctGap = 10
			}
			relayFee := dcrutil.Amount(args.RelayFee)
			if relayFee == 0 {
				relayFee = 10_000
			}

			ldr := loader.NewLoader(
				params,
				args.DBDir,
				false,
				gapLimit,
				0,
				false,
				relayFee,
				0,
				acctGap,
				false,
				args.MixingEnabled,
				false,
				0,
				nil,
			)

			ctx, cancel := context.WithCancel(context.Background())
			if args.LoadWallet {
				w, err := ldr.OpenExistingWallet(ctx, []byte(args.PubPass))
				if err != nil {
					cancel()
					return nil, fmt.Errorf("open wallet in %s: %w", args.DBDir, err)
				}
				if args.MockBackend {
					w.SetNetworkBackend(&mockNetworkBackend{
						synced: args.Synced,
						syncH:  args.SyncHeight,
					})
				}
			}

			maxPost := int64(10)
			if args.MaxPOSTClients != nil {
				maxPost = *args.MaxPOSTClients
			}
			maxWS := int64(25)
			if args.MaxWSClients != nil {
				maxWS = *args.MaxWSClients
			}

			opts := &jsonrpc.Options{
				Username:            args.AuthUser,
				Password:            args.AuthPass,
				MaxPOSTClients:      maxPost,
				MaxWebsocketClients: maxWS,
				MixingEnabled:       args.MixingEnabled,
				MixAccount:          args.MixAccount,
				MixBranch:           args.MixBranch,
				MixChangeAccount:    args.MixChangeAccount,
				TicketSplitAccount:  args.TicketSplitAccount,
				VSPHost:             args.VSPHost,
				Loggers:             &mockLoggers{subsystems: args.Subsystems},
			}

			lis, err := net.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				cancel()
				if args.LoadWallet {
					_ = ldr.UnloadWallet()
				}
				return nil, err
			}

			srv := jsonrpc.NewServer(ctx, opts, params, ldr, []net.Listener{lis})
			// Drain RequestProcessShutdown so `stop` RPCs don't block on the
			// unbuffered channel (real dcrwallet drains it in main).
			go func() {
				for {
					select {
					case <-srv.RequestProcessShutdown():
					case <-ctx.Done():
						return
					}
				}
			}()

			mu.Lock()
			id := nextID
			nextID++
			sessions[id] = &session{
				cancel: cancel,
				server: srv,
				ldr:    ldr,
				loaded: args.LoadWallet,
			}
			mu.Unlock()

			return map[string]any{
				"session_id": id,
				"addr":       lis.Addr().String(),
			}, nil
		},
		"stop": func(raw json.RawMessage) (any, error) {
			var args stopArgs
			if err := json.Unmarshal(raw, &args); err != nil {
				return nil, err
			}
			if err := stopSession(args.SessionID); err != nil {
				return nil, err
			}
			return map[string]any{"ok": true}, nil
		},
	})
}
