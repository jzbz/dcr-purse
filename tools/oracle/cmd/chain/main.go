// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command chain is the oracle for crates/purse-chain: it runs unmodified
// decred.org/dcrwallet/v5/{validate,deployments,wallet,wallet/udb} at the
// parity pin and answers JSON-lines requests over stdin/stdout.
package main

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"path/filepath"

	"decred.org/dcrwallet/v5/deployments"
	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/validate"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	dcrdtypes "github.com/decred/dcrd/rpc/jsonrpc/types/v4"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

const daemonSeparator = ":: "

type errResp struct {
	Kind string `json:"kind"`
	Text string `json:"text"`
}

func formatErr(err error) *errResp {
	if err == nil {
		return nil
	}
	errors.Separator = daemonSeparator
	var kind errors.Kind
	var e *errors.Error
	if errors.As(err, &e) {
		kind = e.Kind
	}
	return &errResp{
		Kind: kind.String(),
		Text: err.Error(),
	}
}

func paramsByName(name string) (*chaincfg.Params, error) {
	switch name {
	case "mainnet":
		p := *chaincfg.MainNetParams()
		return &p, nil
	case "testnet3":
		p := *chaincfg.TestNet3Params()
		return &p, nil
	case "simnet":
		p := *chaincfg.SimNetParams()
		return &p, nil
	case "regnet":
		p := *chaincfg.RegNetParams()
		return &p, nil
	default:
		return nil, fmt.Errorf("unknown network %q", name)
	}
}

type paramOverrides struct {
	UseSimNetPowLimit            bool    `json:"use_simnet_pow_limit,omitempty"`
	PowLimitBits                 *uint32 `json:"pow_limit_bits,omitempty"`
	WorkDiffWindowSize           *int64  `json:"work_diff_window_size,omitempty"`
	WorkDiffWindows              *int64  `json:"work_diff_windows,omitempty"`
	WorkDiffV2Blake3StartBits    *uint32 `json:"work_diff_v2_blake3_start_bits,omitempty"`
	StakeValidationHeight        *int64  `json:"stake_validation_height,omitempty"`
	RuleChangeActivationInterval *uint32 `json:"rule_change_activation_interval,omitempty"`
	StakeDiffWindowSize          *int64  `json:"stake_diff_window_size,omitempty"`
	CoinbaseMaturity             *uint16 `json:"coinbase_maturity,omitempty"`
	TicketMaturity               *uint16 `json:"ticket_maturity,omitempty"`
	TicketPoolSize               *uint16 `json:"ticket_pool_size,omitempty"`
}

func applyOverrides(p *chaincfg.Params, ov *paramOverrides) {
	if ov == nil {
		return
	}
	if ov.UseSimNetPowLimit {
		sim := chaincfg.SimNetParams()
		p.PowLimitBits = sim.PowLimitBits
		p.PowLimit = new(big.Int).Set(sim.PowLimit)
		if p.GenesisBlock != nil {
			gb := *p.GenesisBlock
			gb.Header.Bits = sim.PowLimitBits
			p.GenesisBlock = &gb
			gh := gb.Header.BlockHash()
			p.GenesisHash = gh
		}
	}
	if ov.PowLimitBits != nil {
		p.PowLimitBits = *ov.PowLimitBits
		p.PowLimit = compactToBig(*ov.PowLimitBits)
	}
	if ov.WorkDiffWindowSize != nil {
		p.WorkDiffWindowSize = *ov.WorkDiffWindowSize
	}
	if ov.WorkDiffWindows != nil {
		p.WorkDiffWindows = *ov.WorkDiffWindows
	}
	if ov.WorkDiffV2Blake3StartBits != nil {
		p.WorkDiffV2Blake3StartBits = *ov.WorkDiffV2Blake3StartBits
	}
	if ov.StakeValidationHeight != nil {
		p.StakeValidationHeight = *ov.StakeValidationHeight
	}
	if ov.RuleChangeActivationInterval != nil {
		p.RuleChangeActivationInterval = *ov.RuleChangeActivationInterval
	}
	if ov.StakeDiffWindowSize != nil {
		p.StakeDiffWindowSize = *ov.StakeDiffWindowSize
	}
	if ov.CoinbaseMaturity != nil {
		p.CoinbaseMaturity = *ov.CoinbaseMaturity
	}
	if ov.TicketMaturity != nil {
		p.TicketMaturity = *ov.TicketMaturity
	}
	if ov.TicketPoolSize != nil {
		p.TicketPoolSize = *ov.TicketPoolSize
	}
}

func compactToBig(compact uint32) *big.Int {
	mantissa := compact & 0x007fffff
	isNegative := compact&0x00800000 != 0
	exponent := uint(compact >> 24)
	var bn *big.Int
	if exponent <= 3 {
		mantissa >>= 8 * (3 - exponent)
		bn = big.NewInt(int64(mantissa))
	} else {
		bn = big.NewInt(int64(mantissa))
		bn.Lsh(bn, 8*(exponent-3))
	}
	if isNegative {
		bn = bn.Neg(bn)
	}
	return bn
}

func decodeHeader(hexStr string) (*wire.BlockHeader, error) {
	raw, err := hex.DecodeString(hexStr)
	if err != nil {
		return nil, err
	}
	var h wire.BlockHeader
	if err := h.FromBytes(raw); err != nil {
		return nil, err
	}
	return &h, nil
}

func decodeBlock(hexStr string) (*wire.MsgBlock, error) {
	raw, err := hex.DecodeString(hexStr)
	if err != nil {
		return nil, err
	}
	var b wire.MsgBlock
	if err := b.FromBytes(raw); err != nil {
		return nil, err
	}
	return &b, nil
}

func decodeHash(hexStr string) (chainhash.Hash, error) {
	var h chainhash.Hash
	if err := chainhash.Decode(&h, hexStr); err != nil {
		return h, err
	}
	return h, nil
}

type scriptedQuerier struct {
	deps map[string]dcrdtypes.AgendaInfo
}

func (q *scriptedQuerier) Deployments(context.Context) (map[string]dcrdtypes.AgendaInfo, error) {
	return q.deps, nil
}

// openTempWallet creates a fresh bbolt wallet with the given params, extends
// its main chain with mainHeaders (height 1..N, empty v2 filters), and opens
// a *wallet.Wallet over it.
func openTempWallet(ctx context.Context, params *chaincfg.Params, mainHeaders []*wire.BlockHeader) (*wallet.Wallet, func(), error) {
	dir, err := os.MkdirTemp("", "purse-chain-oracle-*")
	if err != nil {
		return nil, nil, err
	}
	cleanup := func() { _ = os.RemoveAll(dir) }

	dbPath := filepath.Join(dir, "wallet.db")
	db, err := walletdb.Create("bdb", dbPath)
	if err != nil {
		cleanup()
		return nil, nil, err
	}

	seed := bytes.Repeat([]byte{0x42}, 32)
	pubPass := []byte(wallet.InsecurePubPassphrase)
	privPass := []byte("private")
	if err := udb.Initialize(ctx, db, params, seed, pubPass, privPass); err != nil {
		_ = db.Close()
		cleanup()
		return nil, nil, err
	}

	emptyFilter, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, [16]byte{}, nil)
	if err != nil {
		_ = db.Close()
		cleanup()
		return nil, nil, err
	}

	if len(mainHeaders) > 0 {
		_, txStore, err := udb.Open(ctx, db, params, pubPass)
		if err != nil {
			_ = db.Close()
			cleanup()
			return nil, nil, err
		}
		err = walletdb.Update(ctx, db, func(dbtx walletdb.ReadWriteTx) error {
			ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
			for _, h := range mainHeaders {
				bh := h.BlockHash()
				if err := txStore.ExtendMainChain(ns, h, &bh, emptyFilter); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			_ = db.Close()
			cleanup()
			return nil, nil, err
		}
	}

	if err := db.Close(); err != nil {
		cleanup()
		return nil, nil, err
	}

	wdb, err := wallet.OpenDB("bdb", dbPath)
	if err != nil {
		cleanup()
		return nil, nil, err
	}

	w, err := wallet.Open(ctx, &wallet.Config{
		DB:            wdb,
		PubPassphrase: []byte(wallet.InsecurePubPassphrase),
		Params:        params,
	})
	if err != nil {
		_ = wdb.Close()
		cleanup()
		return nil, nil, err
	}

	return w, func() {
		_ = wdb.Close()
		cleanup()
	}, nil
}

func main() {
	errors.Separator = daemonSeparator
	ctx := context.Background()

	dispatch := func(cmd string) linejson.Handler {
		return func(raw json.RawMessage) (any, error) {
			return handle(ctx, cmd, raw)
		}
	}

	linejson.Serve(map[string]linejson.Handler{
		"validate.merkle_roots":             dispatch("validate.merkle_roots"),
		"validate.dcp0005_merkle_root":      dispatch("validate.dcp0005_merkle_root"),
		"validate.cfilter_v2_commitment":    dispatch("validate.cfilter_v2_commitment"),
		"validate.pre_dcp0005_cfilter_hash": dispatch("validate.pre_dcp0005_cfilter_hash"),
		"deployments.hardcoded":             dispatch("deployments.hardcoded"),
		"deployments.dcp0010":               dispatch("deployments.dcp0010"),
		"deployments.dcp0012":               dispatch("deployments.dcp0012"),
		"checkpoints":                       dispatch("checkpoints"),
		"sidechains.evaluate":               dispatch("sidechains.evaluate"),
		"difficulty.validate_chain":         dispatch("difficulty.validate_chain"),
	})
}

func handle(ctx context.Context, cmd string, raw json.RawMessage) (any, error) {
	switch cmd {
	case "validate.merkle_roots":
		var req struct {
			Block string `json:"block"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		b, err := decodeBlock(req.Block)
		if err != nil {
			return nil, err
		}
		return map[string]any{"err": formatErr(validate.MerkleRoots(b))}, nil

	case "validate.dcp0005_merkle_root":
		var req struct {
			Block string `json:"block"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		b, err := decodeBlock(req.Block)
		if err != nil {
			return nil, err
		}
		return map[string]any{"err": formatErr(validate.DCP0005MerkleRoot(b))}, nil

	case "validate.cfilter_v2_commitment":
		var req struct {
			Net       uint32   `json:"net"`
			Header    string   `json:"header"`
			Filter    string   `json:"filter"`
			LeafIndex uint32   `json:"leaf_index"`
			Proof     []string `json:"proof"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		h, err := decodeHeader(req.Header)
		if err != nil {
			return nil, err
		}
		fBytes, err := hex.DecodeString(req.Filter)
		if err != nil {
			return nil, err
		}
		f, err := gcs.FromBytesV2(blockcf2.B, blockcf2.M, fBytes)
		if err != nil {
			return nil, err
		}
		proof := make([]chainhash.Hash, len(req.Proof))
		for i, p := range req.Proof {
			ph, err := decodeHash(p)
			if err != nil {
				return nil, err
			}
			proof[i] = ph
		}
		err = validate.CFilterV2HeaderCommitment(wire.CurrencyNet(req.Net), h, f, req.LeafIndex, proof)
		return map[string]any{"err": formatErr(err)}, nil

	case "validate.pre_dcp0005_cfilter_hash":
		var req struct {
			Net  uint32 `json:"net"`
			Hash string `json:"hash"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		h, err := decodeHash(req.Hash)
		if err != nil {
			return nil, err
		}
		err = validate.PreDCP0005CFilterHash(wire.CurrencyNet(req.Net), &h)
		return map[string]any{"err": formatErr(err)}, nil

	case "deployments.hardcoded":
		var req struct {
			Net    uint32 `json:"net"`
			Height int32  `json:"height"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		net := wire.CurrencyNet(req.Net)
		return map[string]any{
			"dcp0001": deployments.DCP0001.Active(req.Height, net),
			"dcp0002": deployments.DCP0002.Active(req.Height, net),
			"dcp0003": deployments.DCP0003.Active(req.Height, net),
		}, nil

	case "deployments.dcp0010", "deployments.dcp0012":
		var req struct {
			Net     string `json:"net"`
			Height  int32  `json:"height"`
			Querier *map[string]struct {
				Status string `json:"status"`
				Since  int64  `json:"since"`
			} `json:"querier"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		var q deployments.Querier
		if req.Querier != nil {
			m := make(map[string]dcrdtypes.AgendaInfo, len(*req.Querier))
			for k, v := range *req.Querier {
				m[k] = dcrdtypes.AgendaInfo{
					Status: v.Status,
					Since:  v.Since,
				}
			}
			q = &scriptedQuerier{deps: m}
		}
		var active bool
		if cmd == "deployments.dcp0010" {
			active, err = deployments.DCP0010Active(ctx, req.Height, params, q)
		} else {
			active, err = deployments.DCP0012Active(ctx, req.Height, params, q)
		}
		return map[string]any{"active": active, "err": formatErr(err)}, nil

	case "checkpoints":
		var req struct {
			Net    uint32 `json:"net"`
			Height int32  `json:"height"`
			Hash   string `json:"hash"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		h, err := decodeHash(req.Hash)
		if err != nil {
			return nil, err
		}
		ckpt := wallet.CheckpointHash(wire.CurrencyNet(req.Net), req.Height)
		var ckptStr *string
		if ckpt != nil {
			s := ckpt.String()
			ckptStr = &s
		}
		return map[string]any{
			"checkpoint": ckptStr,
			"bad":        wallet.BadCheckpoint(wire.CurrencyNet(req.Net), &h, req.Height),
		}, nil

	case "sidechains.evaluate":
		var req struct {
			Net         string   `json:"net"`
			MainHeaders []string `json:"main_headers"`
			SideNodes   []struct {
				Header  string `json:"header"`
				Invalid bool   `json:"invalid"`
			} `json:"side_nodes"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		mainHeaders := make([]*wire.BlockHeader, len(req.MainHeaders))
		for i, hx := range req.MainHeaders {
			h, err := decodeHeader(hx)
			if err != nil {
				return nil, err
			}
			mainHeaders[i] = h
		}
		w, cleanup, err := openTempWallet(ctx, params, mainHeaders)
		if err != nil {
			return nil, err
		}
		defer cleanup()

		var forest wallet.SidechainForest
		added := make([]bool, len(req.SideNodes))
		for i, sn := range req.SideNodes {
			h, err := decodeHeader(sn.Header)
			if err != nil {
				return nil, err
			}
			bh := h.BlockHash()
			node := wallet.NewBlockNode(h, &bh, nil, nil)
			if sn.Invalid {
				node.BadCheckpoint()
			}
			added[i] = forest.AddBlockNode(node)
		}
		best, err := w.EvaluateBestChain(ctx, &forest)
		bestHashes := make([]string, len(best))
		for i, n := range best {
			bestHashes[i] = n.Hash.String()
		}
		return map[string]any{
			"added": added,
			"best":  bestHashes,
			"err":   formatErr(err),
		}, nil

	case "difficulty.validate_chain":
		var req struct {
			Net         string          `json:"net"`
			Overrides   *paramOverrides `json:"overrides,omitempty"`
			MainHeaders []string        `json:"main_headers"`
			Chain       []string        `json:"chain"`
			StartIdx    int             `json:"start_idx"`
			AfterHeader *string         `json:"after_header,omitempty"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		applyOverrides(params, req.Overrides)

		mainHeaders := make([]*wire.BlockHeader, len(req.MainHeaders))
		for i, hx := range req.MainHeaders {
			h, err := decodeHeader(hx)
			if err != nil {
				return nil, err
			}
			mainHeaders[i] = h
		}
		w, cleanup, err := openTempWallet(ctx, params, mainHeaders)
		if err != nil {
			return nil, err
		}
		defer cleanup()

		resp := map[string]any{}
		if len(req.Chain) > 0 {
			chain := make([]*wallet.BlockNode, len(req.Chain))
			for i, hx := range req.Chain {
				h, err := decodeHeader(hx)
				if err != nil {
					return nil, err
				}
				bh := h.BlockHash()
				chain[i] = wallet.NewBlockNode(h, &bh, nil, nil)
			}
			invalid, err := w.ValidateHeaderChainDifficulties(ctx, chain, req.StartIdx)
			var invalidFrom *int
			if len(invalid) > 0 {
				idx := len(chain) - len(invalid)
				invalidFrom = &idx
			}
			resp["invalid_from"] = invalidFrom
			resp["validate_err"] = formatErr(err)
		}

		sdiff, sdiffErr := w.NextStakeDifficulty(ctx)
		resp["next_sdiff"] = int64(sdiff)
		resp["next_sdiff_err"] = formatErr(sdiffErr)

		if req.AfterHeader != nil {
			ah, err := decodeHeader(*req.AfterHeader)
			if err != nil {
				return nil, err
			}
			adiff, aerr := w.NextStakeDifficultyAfterHeader(ctx, ah)
			resp["after_sdiff"] = int64(adiff)
			resp["after_sdiff_err"] = formatErr(aerr)
		}
		return resp, nil

	default:
		return nil, fmt.Errorf("unknown command %q", cmd)
	}
}
