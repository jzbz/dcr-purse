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
	"sort"
	"time"

	"decred.org/dcrwallet/v5/deployments"
	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/validate"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/blockchain/stake/v5"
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
		"wallet.p2.policies":                dispatch("wallet.p2.policies"),
		"wallet.p2.locators_and_blockinfo":  dispatch("wallet.p2.locators_and_blockinfo"),
		"wallet.p2.accounts":                dispatch("wallet.p2.accounts"),
		"wallet.p4.notifications":           dispatch("wallet.p4.notifications"),
		"wallet.p5.chain_switch":            dispatch("wallet.p5.chain_switch"),
		"wallet.p6.rescan_discovery":        dispatch("wallet.p6.rescan_discovery"),
		"wallet.p7.missing_cfilters":        dispatch("wallet.p7.missing_cfilters"),
		"wallet.p8.simnet_history":          dispatch("wallet.p8.simnet_history"),
		"wallet.p8.same_seed_restore":       dispatch("wallet.p8.same_seed_restore"),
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

	case "wallet.p2.policies":
		var req struct {
			Net        string `json:"net"`
			AgendaID   string `json:"agenda_id"`
			ChoiceID   string `json:"choice_id"`
			PiKey      string `json:"pi_key"`
			TSpendHash string `json:"tspend_hash"`
			TicketHash string `json:"ticket_hash"`
			UnknownTix string `json:"unknown_tix"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		w, cleanup, err := openTempWallet(ctx, params, nil)
		if err != nil {
			return nil, err
		}
		defer cleanup()

		vb0 := w.VoteBits()
		initChoices, initVB, initErr := w.AgendaChoices(ctx, nil)
		unkTix, err := decodeHash(req.UnknownTix)
		if err != nil {
			return nil, err
		}
		_, _, unkTixErr := w.AgendaChoices(ctx, &unkTix)
		_, badAgendaErr := w.SetAgendaChoices(ctx, nil, map[string]string{"nosuchagenda": "yes"})

		var badChoiceErr, setOkErr error
		var setOkBits uint16
		if req.AgendaID != "" {
			_, badChoiceErr = w.SetAgendaChoices(ctx, nil, map[string]string{req.AgendaID: "maybe"})
			setOkBits, setOkErr = w.SetAgendaChoices(ctx, nil, map[string]string{req.AgendaID: req.ChoiceID})
		}
		vb1 := w.VoteBits()

		pikey, err := hex.DecodeString(req.PiKey)
		if err != nil {
			return nil, err
		}
		tsh, err := decodeHash(req.TSpendHash)
		if err != nil {
			return nil, err
		}
		th, err := decodeHash(req.TicketHash)
		if err != nil {
			return nil, err
		}
		badPolErr := w.SetTreasuryKeyPolicy(ctx, pikey, stake.TreasuryVoteT(3), nil)
		if err := w.SetTreasuryKeyPolicy(ctx, pikey, stake.TreasuryVoteYes, nil); err != nil {
			return nil, err
		}
		if err := w.SetTreasuryKeyPolicy(ctx, pikey, stake.TreasuryVoteNo, &th); err != nil {
			return nil, err
		}
		if err := w.SetTSpendPolicy(ctx, &tsh, stake.TreasuryVoteYes, nil); err != nil {
			return nil, err
		}
		if err := w.SetTSpendPolicy(ctx, &tsh, stake.TreasuryVoteNo, &th); err != nil {
			return nil, err
		}

		return map[string]any{
			"vb0_bits":           vb0.Bits,
			"vb0_ext":            hex.EncodeToString(vb0.ExtendedBits),
			"init_choices":       initChoices,
			"init_vb":            initVB,
			"init_err":           formatErr(initErr),
			"unk_tix_err":        formatErr(unkTixErr),
			"bad_agenda_err":     formatErr(badAgendaErr),
			"bad_choice_err":     formatErr(badChoiceErr),
			"set_ok_bits":        setOkBits,
			"set_ok_err":         formatErr(setOkErr),
			"vb1_bits":           vb1.Bits,
			"bad_pol_err":        formatErr(badPolErr),
			"key_pol_default":    uint8(w.TreasuryKeyPolicy(pikey, nil)),
			"key_pol_vsp":        uint8(w.TreasuryKeyPolicy(pikey, &th)),
			"tspend_pol_default": uint8(w.TSpendPolicy(&tsh, nil)),
			"tspend_pol_vsp":     uint8(w.TSpendPolicy(&tsh, &th)),
		}, nil

	case "wallet.p2.locators_and_blockinfo":
		var req struct {
			Net         string   `json:"net"`
			MainHeaders []string `json:"main_headers"`
			SideHeaders []string `json:"side_headers"`
			InfoHeight  int32    `json:"info_height"`
			BirthHeight uint32   `json:"birth_height"`
			BirthTime   int64    `json:"birth_time"`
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

		mainLocs, mainFirst, err := w.BlockLocators(ctx, nil)
		if err != nil {
			return nil, err
		}
		sideNodes := make([]*wallet.BlockNode, len(req.SideHeaders))
		for i, hx := range req.SideHeaders {
			h, err := decodeHeader(hx)
			if err != nil {
				return nil, err
			}
			bh := h.BlockHash()
			sideNodes[i] = wallet.NewBlockNode(h, &bh, nil, nil)
		}
		sideLocs, sideFirst, err := w.BlockLocators(ctx, sideNodes)
		if err != nil {
			return nil, err
		}
		toStrs := func(hs []*chainhash.Hash) []string {
			out := make([]string, len(hs))
			for i, h := range hs {
				out[i] = h.String()
			}
			return out
		}

		binfo, err := w.BlockInfo(ctx, wallet.NewBlockIdentifierFromHeight(req.InfoHeight))
		if err != nil {
			return nil, err
		}

		bsH := &udb.BirthdayState{SetFromHeight: true, Height: req.BirthHeight}
		if err := w.SetBirthStateAndScan(ctx, bsH); err != nil {
			return nil, err
		}
		gotBsH, err := w.BirthState(ctx)
		if err != nil {
			return nil, err
		}

		bsT := &udb.BirthdayState{SetFromTime: true, Time: time.Unix(req.BirthTime, 0)}
		if err := w.SetBirthStateAndScan(ctx, bsT); err != nil {
			return nil, err
		}
		gotBsT, err := w.BirthState(ctx)
		if err != nil {
			return nil, err
		}
		nothingErr := w.SetBirthStateAndScan(ctx, &udb.BirthdayState{})
		preDcp5Err := w.ValidatePreDCP0005CFilters(ctx)

		return map[string]any{
			"main_locs":      toStrs(mainLocs),
			"main_first":     mainFirst,
			"side_locs":      toStrs(sideLocs),
			"side_first":     sideFirst,
			"info_hash":      binfo.Hash.String(),
			"info_height":    binfo.Height,
			"info_confs":     binfo.Confirmations,
			"info_timestamp": binfo.Timestamp,
			"info_invalid":   binfo.StakeInvalidated,
			"info_header":    hex.EncodeToString(binfo.Header),
			"birth_h_hash":   gotBsH.Hash.String(),
			"birth_h_height": gotBsH.Height,
			"birth_t_hash":   gotBsT.Hash.String(),
			"birth_t_height": gotBsT.Height,
			"nothing_err":    formatErr(nothingErr),
			"pre_dcp5_err":   formatErr(preDcp5Err),
		}, nil

	case "wallet.p2.accounts":
		var req struct {
			Net             string `json:"net"`
			GapLimit        uint32 `json:"gap_limit"`
			AccountGapLimit int    `json:"account_gap_limit"`
			Seed            string `json:"seed"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		dir, err := os.MkdirTemp("", "purse-p2-oracle-*")
		if err != nil {
			return nil, err
		}
		defer os.RemoveAll(dir)
		dbPath := filepath.Join(dir, "wallet.db")
		wdb, err := wallet.CreateDB("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		defer wdb.Close()
		seed, err := hex.DecodeString(req.Seed)
		if err != nil {
			return nil, err
		}
		if err := wallet.Create(ctx, wdb, []byte(wallet.InsecurePubPassphrase), []byte("private"), seed, params); err != nil {
			return nil, err
		}
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   []byte(wallet.InsecurePubPassphrase),
			Params:          params,
			GapLimit:        req.GapLimit,
			AccountGapLimit: req.AccountGapLimit,
		})
		if err != nil {
			return nil, err
		}
		if err := w.Unlock(ctx, []byte("private"), nil); err != nil {
			return nil, err
		}

		needsBefore, err := w.NeedsAccountsSync(ctx)
		if err != nil {
			return nil, err
		}
		_, acctUnlockedErr := w.AccountUnlocked(ctx, 0)
		ctBefore, err := w.CoinType(ctx)
		if err != nil {
			return nil, err
		}
		addrBefore, err := w.CurrentAddress(0)
		if err != nil {
			return nil, err
		}
		acct1, err := w.NextAccount(ctx, "acct1")
		if err != nil {
			return nil, err
		}
		needsAfter, err := w.NeedsAccountsSync(ctx)
		if err != nil {
			return nil, err
		}
		_, gapErr := w.NextAccount(ctx, "acct2")
		upgradeAfterAcctErr := w.UpgradeToSLIP0044CoinType(ctx)

		// Fresh wallet for successful SLIP0044 upgrade before creating accounts.
		dir2, err := os.MkdirTemp("", "purse-p2-upgrade-*")
		if err != nil {
			return nil, err
		}
		defer os.RemoveAll(dir2)
		wdb2, err := wallet.CreateDB("bdb", filepath.Join(dir2, "wallet.db"))
		if err != nil {
			return nil, err
		}
		defer wdb2.Close()
		if err := wallet.Create(ctx, wdb2, []byte(wallet.InsecurePubPassphrase), []byte("private"), seed, params); err != nil {
			return nil, err
		}
		w2, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb2,
			PubPassphrase:   []byte(wallet.InsecurePubPassphrase),
			Params:          params,
			GapLimit:        req.GapLimit,
			AccountGapLimit: req.AccountGapLimit,
		})
		if err != nil {
			return nil, err
		}
		if err := w2.Unlock(ctx, []byte("private"), nil); err != nil {
			return nil, err
		}
		if err := w2.UpgradeToSLIP0044CoinType(ctx); err != nil {
			return nil, err
		}
		ctAfter, err := w2.CoinType(ctx)
		if err != nil {
			return nil, err
		}
		addrAfter, err := w2.CurrentAddress(0)
		if err != nil {
			return nil, err
		}
		vxpriv, err := w.VotingXprivFromSeed(seed)
		if err != nil {
			return nil, err
		}
		_, badSeedErr := w.VotingXprivFromSeed(seed[:1])

		return map[string]any{
			"needs_before":           needsBefore,
			"needs_after":            needsAfter,
			"acct_unlocked_err":      formatErr(acctUnlockedErr),
			"ct_before":              ctBefore,
			"addr_before":            addrBefore.String(),
			"acct1":                  acct1,
			"gap_err":                formatErr(gapErr),
			"upgrade_after_acct_err": formatErr(upgradeAfterAcctErr),
			"ct_after":               ctAfter,
			"addr_after":             addrAfter.String(),
			"voting_xpriv":           vxpriv.String(),
			"bad_seed_err":           formatErr(badSeedErr),
		}, nil

	case "wallet.p4.notifications":
		var req struct {
			Net             string   `json:"net"`
			GapLimit        uint32   `json:"gap_limit"`
			AccountGapLimit int      `json:"account_gap_limit"`
			Seed            string   `json:"seed"`
			Headers         []string `json:"headers"`
			TxInvalidated   string   `json:"tx_invalidated"`
			TxValid         string   `json:"tx_valid"`
			TxUnmined       string   `json:"tx_unmined"`
			TxUnknown       string   `json:"tx_unknown"`
		}
		if err := json.Unmarshal(raw, &req); err != nil {
			return nil, err
		}
		params, err := paramsByName(req.Net)
		if err != nil {
			return nil, err
		}
		dir, err := os.MkdirTemp("", "purse-p4-oracle-*")
		if err != nil {
			return nil, err
		}
		defer os.RemoveAll(dir)
		dbPath := filepath.Join(dir, "wallet.db")
		seed, err := hex.DecodeString(req.Seed)
		if err != nil {
			return nil, err
		}
		decodeTx := func(hexStr string) (*wire.MsgTx, error) {
			b, err := hex.DecodeString(hexStr)
			if err != nil {
				return nil, err
			}
			var t wire.MsgTx
			if err := t.FromBytes(b); err != nil {
				return nil, err
			}
			return &t, nil
		}
		txInv, err := decodeTx(req.TxInvalidated)
		if err != nil {
			return nil, err
		}
		txVal, err := decodeTx(req.TxValid)
		if err != nil {
			return nil, err
		}
		txUnm, err := decodeTx(req.TxUnmined)
		if err != nil {
			return nil, err
		}
		txUnkHash, err := chainhash.NewHashFromStr(req.TxUnknown)
		if err != nil {
			return nil, err
		}
		var headers []*wire.BlockHeader
		for _, hx := range req.Headers {
			hb, err := hex.DecodeString(hx)
			if err != nil {
				return nil, err
			}
			var hdr wire.BlockHeader
			if err := hdr.FromBytes(hb); err != nil {
				return nil, err
			}
			headers = append(headers, &hdr)
		}
		emptyCF, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, [16]byte{}, nil)
		if err != nil {
			return nil, err
		}

		// Initialize DB, extend chain, and seed the two mined txs before opening Wallet.
		pubPass := []byte(wallet.InsecurePubPassphrase)
		rawDB, err := walletdb.Create("bdb", dbPath)
		if err != nil {
			return nil, err
		}
		if err := udb.Initialize(ctx, rawDB, params, seed, pubPass, []byte("private")); err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		_, txStore, err := udb.Open(ctx, rawDB, params, pubPass)
		if err != nil {
			_ = rawDB.Close()
			return nil, err
		}
		if err := walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
			ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
			for _, hdr := range headers {
				bh := hdr.BlockHash()
				if err := txStore.ExtendMainChain(ns, hdr, &bh, emptyCF); err != nil {
					return err
				}
			}
			b3 := headers[2] // height 3
			b3Hash := b3.BlockHash()
			b3Meta := &udb.BlockMeta{Block: udb.Block{Hash: b3Hash, Height: int32(b3.Height)}, Time: b3.Timestamp, VoteBits: b3.VoteBits}
			rInv, err := udb.NewTxRecordFromMsgTx(txInv, time.Unix(1000, 0))
			if err != nil {
				return err
			}
			if err := txStore.InsertMinedTx(dbtx, rInv, &b3Hash); err != nil {
				return err
			}
			if err := txStore.AddCredit(dbtx, rInv, b3Meta, 0, false, 0); err != nil {
				return err
			}

			b5 := headers[4] // height 5
			b5Hash := b5.BlockHash()
			b5Meta := &udb.BlockMeta{Block: udb.Block{Hash: b5Hash, Height: int32(b5.Height)}, Time: b5.Timestamp, VoteBits: b5.VoteBits}
			rVal, err := udb.NewTxRecordFromMsgTx(txVal, time.Unix(1100, 0))
			if err != nil {
				return err
			}
			if err := txStore.InsertMinedTx(dbtx, rVal, &b5Hash); err != nil {
				return err
			}
			if err := txStore.AddCredit(dbtx, rVal, b5Meta, 0, false, 0); err != nil {
				return err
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
		defer wdb.Close()
		w, err := wallet.Open(ctx, &wallet.Config{
			DB:              wdb,
			PubPassphrase:   pubPass,
			Params:          params,
			GapLimit:        req.GapLimit,
			AccountGapLimit: req.AccountGapLimit,
		})
		if err != nil {
			return nil, err
		}
		if err := w.Unlock(ctx, []byte("private"), nil); err != nil {
			return nil, err
		}

		// Subscribe to all notification streams and drain asynchronously so Go's
		// unbuffered rendezvous channels never block the script.
		txClient := w.NtfnServer.TransactionNotifications()
		acctClient := w.NtfnServer.AccountNotifications()
		remClient := w.NtfnServer.RemovedTransactionNotifications()
		confCtx, confCancel := context.WithCancel(ctx)
		defer confCancel()
		confClient := w.NtfnServer.ConfirmationNotifications(confCtx)

		var acctEvents []map[string]any
		acctDone := make(chan struct{})
		go func() {
			defer close(acctDone)
			for n := range acctClient.C {
				acctEvents = append(acctEvents, map[string]any{
					"account": n.AccountNumber,
					"name":    n.AccountName,
					"ext_cnt": n.ExternalKeyCount,
					"int_cnt": n.InternalKeyCount,
					"imp_cnt": n.ImportedKeyCount,
				})
			}
		}()

		var txEvents []map[string]any
		txDone := make(chan struct{})
		go func() {
			defer close(txDone)
			for n := range txClient.C {
				unmined := make([]any, 0, len(n.UnminedTransactions))
				for _, s := range n.UnminedTransactions {
					ins := make([]any, 0, len(s.MyInputs))
					for _, in := range s.MyInputs {
						ins = append(ins, map[string]any{
							"index":        in.Index,
							"prev_account": in.PreviousAccount,
							"prev_amount":  int64(in.PreviousAmount),
						})
					}
					outs := make([]any, 0, len(s.MyOutputs))
					for _, o := range s.MyOutputs {
						addr := ""
						if o.Address != nil {
							addr = o.Address.String()
						}
						outs = append(outs, map[string]any{
							"index":    o.Index,
							"account":  o.Account,
							"internal": o.Internal,
							"amount":   int64(o.Amount),
							"address":  addr,
							"script":   hex.EncodeToString(o.OutputScript),
						})
					}
					unmined = append(unmined, map[string]any{
						"hash":    s.Hash.String(),
						"tx":      hex.EncodeToString(s.Transaction),
						"inputs":  ins,
						"outputs": outs,
						"fee":     int64(s.Fee),
						"type":    int(s.Type),
					})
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
				txEvents = append(txEvents, map[string]any{
					"unmined":        unmined,
					"unmined_hashes": uhashes,
					"new_balances":   balOut,
				})
			}
		}()

		var remEvents []string
		remDone := make(chan struct{})
		go func() {
			defer close(remDone)
			for n := range remClient.C {
				remEvents = append(remEvents, n.TxHash.String())
			}
		}()

		// 1. Account notifications: NextAccount + RenameAccount.
		acct1, err := w.NextAccount(ctx, "acct1")
		if err != nil {
			return nil, err
		}
		if err := w.RenameAccount(ctx, acct1, "savings"); err != nil {
			return nil, err
		}

		// Issue addresses so the wallet owns the outputs of req.TxUnmined / mined txs.
		if _, err := w.NewExternalAddress(ctx, 0, wallet.WithGapPolicyError()); err != nil {
			return nil, err
		}
		if _, err := w.NewExternalAddress(ctx, acct1, wallet.WithGapPolicyError()); err != nil {
			return nil, err
		}

		// 2. AddTransaction (unmined multi-account tx -> TransactionNotifications with NewBalances).
		if err := w.AddTransaction(ctx, txUnm, nil); err != nil {
			return nil, err
		}

		// 4. ConfirmationNotifications: Watch [unknown, invalidated, valid, unmined] with stopAfter=2.
		hInv := txInv.TxHash()
		hVal := txVal.TxHash()
		hUnm := txUnm.TxHash()
		var confWatch1 []map[string]any
		var confWatch2 []map[string]any
		go func() {
			confClient.Watch([]*chainhash.Hash{txUnkHash, &hInv, &hVal, &hUnm}, 2)
		}()
		r1, err := confClient.Recv()
		if err != nil {
			return nil, err
		}
		for _, c := range r1 {
			var bh any
			if c.BlockHash != nil {
				bh = c.BlockHash.String()
			}
			confWatch1 = append(confWatch1, map[string]any{
				"tx_hash":       c.TxHash.String(),
				"confirmations": c.Confirmations,
				"block_hash":    bh,
				"block_height":  c.BlockHeight,
			})
		}

		// 5. AbandonTransaction -> RemovedTransactionNotifications, then re-watch abandoned tx.
		if err := w.AbandonTransaction(ctx, &hUnm); err != nil {
			return nil, err
		}
		go func() {
			confClient.Watch([]*chainhash.Hash{&hUnm}, 2)
		}()
		r2, err := confClient.Recv()
		if err != nil {
			return nil, err
		}
		for _, c := range r2 {
			var bh any
			if c.BlockHash != nil {
				bh = c.BlockHash.String()
			}
			confWatch2 = append(confWatch2, map[string]any{
				"tx_hash":       c.TxHash.String(),
				"confirmations": c.Confirmations,
				"block_hash":    bh,
				"block_height":  c.BlockHeight,
			})
		}

		confCancel()
		txClient.Done()
		acctClient.Done()
		remClient.Done()
		<-txDone
		<-acctDone
		<-remDone

		return map[string]any{
			"account_events": acctEvents,
			"tx_events":      txEvents,
			"removed_events": remEvents,
			"conf_watch_1":   confWatch1,
			"conf_watch_2":   confWatch2,
		}, nil

	case "wallet.p5.chain_switch":
		var req struct {
			Net             string `json:"net"`
			GapLimit        uint32 `json:"gap_limit"`
			AccountGapLimit int    `json:"account_gap_limit"`
			Seed            string `json:"seed"`
			H1              string `json:"h1"`
			H2a             string `json:"h2a"`
			H3a             string `json:"h3a"`
			H4a             string `json:"h4a"`
			H5a             string `json:"h5a"`
			H2b             string `json:"h2b"`
			H3b             string `json:"h3b"`
			H4b             string `json:"h4b"`
			TxA             string `json:"tx_a"`
			TxDirect        string `json:"tx_direct"`
			TxNotMain       string `json:"tx_not_main"`
			TxUnmined       string `json:"tx_unmined"`
			TxB             string `json:"tx_b"`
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
		decodeTxHex := func(hx string) (*wire.MsgTx, error) {
			b, err := hex.DecodeString(hx)
			if err != nil {
				return nil, err
			}
			tx := new(wire.MsgTx)
			if err := tx.FromBytes(b); err != nil {
				return nil, err
			}
			return tx, nil
		}
		h1, err := decodeHeader(req.H1)
		if err != nil {
			return nil, err
		}
		h2a, err := decodeHeader(req.H2a)
		if err != nil {
			return nil, err
		}
		h3a, err := decodeHeader(req.H3a)
		if err != nil {
			return nil, err
		}
		h4a, err := decodeHeader(req.H4a)
		if err != nil {
			return nil, err
		}
		h5a, err := decodeHeader(req.H5a)
		if err != nil {
			return nil, err
		}
		h2b, err := decodeHeader(req.H2b)
		if err != nil {
			return nil, err
		}
		h3b, err := decodeHeader(req.H3b)
		if err != nil {
			return nil, err
		}
		h4b, err := decodeHeader(req.H4b)
		if err != nil {
			return nil, err
		}
		txA, err := decodeTxHex(req.TxA)
		if err != nil {
			return nil, err
		}
		txDirect, err := decodeTxHex(req.TxDirect)
		if err != nil {
			return nil, err
		}
		txNotMain, err := decodeTxHex(req.TxNotMain)
		if err != nil {
			return nil, err
		}
		txUnmined, err := decodeTxHex(req.TxUnmined)
		if err != nil {
			return nil, err
		}
		txB, err := decodeTxHex(req.TxB)
		if err != nil {
			return nil, err
		}
		emptyCF, err := gcs.NewFilterV2(blockcf2.B, blockcf2.M, [16]byte{}, nil)
		if err != nil {
			return nil, err
		}

		openFresh := func() (*wallet.Wallet, func(), error) {
			dir, err := os.MkdirTemp("", "purse-p5-oracle-*")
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
			return w, func() {
				_ = wdb.Close()
				cleanup()
			}, nil
		}

		makeNode := func(h *wire.BlockHeader, txs []*wire.MsgTx) *wallet.BlockNode {
			bh := h.BlockHash()
			return wallet.NewBlockNode(h, &bh, emptyCF, txs)
		}

		encodeSummary := func(s wallet.TransactionSummary) map[string]any {
			ins := make([]any, 0, len(s.MyInputs))
			for _, in := range s.MyInputs {
				ins = append(ins, map[string]any{
					"index":        in.Index,
					"prev_account": in.PreviousAccount,
					"prev_amount":  int64(in.PreviousAmount),
				})
			}
			outs := make([]any, 0, len(s.MyOutputs))
			for _, o := range s.MyOutputs {
				addr := ""
				if o.Address != nil {
					addr = o.Address.String()
				}
				outs = append(outs, map[string]any{
					"index":    o.Index,
					"account":  o.Account,
					"internal": o.Internal,
					"amount":   int64(o.Amount),
					"address":  addr,
					"script":   hex.EncodeToString(o.OutputScript),
				})
			}
			return map[string]any{
				"hash":    s.Hash.String(),
				"tx":      hex.EncodeToString(s.Transaction),
				"inputs":  ins,
				"outputs": outs,
				"fee":     int64(s.Fee),
				"type":    int(s.Type),
			}
		}

		// --- Part 1: Parity scenario (must match dcr-purse byte-for-byte) ---
		w1, clean1, err := openFresh()
		if err != nil {
			return nil, err
		}
		defer clean1()
		if err := w1.Unlock(ctx, []byte("private"), nil); err != nil {
			return nil, err
		}
		acct1, err := w1.NextAccount(ctx, "acct1")
		if err != nil {
			return nil, err
		}
		if _, err := w1.NewExternalAddress(ctx, 0, wallet.WithGapPolicyError()); err != nil {
			return nil, err
		}
		if _, err := w1.NewExternalAddress(ctx, acct1, wallet.WithGapPolicyError()); err != nil {
			return nil, err
		}

		txClient := w1.NtfnServer.TransactionNotifications()
		tipClient := w1.NtfnServer.MainTipChangedNotifications()
		remClient := w1.NtfnServer.RemovedTransactionNotifications()

		txEvents := make([]any, 0)
		txDone := make(chan struct{})
		go func() {
			defer close(txDone)
			for n := range txClient.C {
				attached := make([]any, 0, len(n.AttachedBlocks))
				for _, b := range n.AttachedBlocks {
					var bh any
					if b.Header != nil {
						bh = b.Header.BlockHash().String()
					}
					txs := make([]any, 0, len(b.Transactions))
					for _, s := range b.Transactions {
						txs = append(txs, encodeSummary(s))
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
					unmined = append(unmined, encodeSummary(s))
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
				txEvents = append(txEvents, map[string]any{
					"attached_blocks": attached,
					"detached_blocks": detached,
					"unmined":         unmined,
					"unmined_hashes":  uhashes,
					"new_balances":    balOut,
				})
			}
		}()

		tipEvents := make([]any, 0)
		tipDone := make(chan struct{})
		go func() {
			defer close(tipDone)
			for n := range tipClient.C {
				att := make([]string, 0, len(n.AttachedBlocks))
				for _, h := range n.AttachedBlocks {
					att = append(att, h.String())
				}
				det := make([]string, 0, len(n.DetachedBlocks))
				for _, h := range n.DetachedBlocks {
					det = append(det, h.String())
				}
				tipEvents = append(tipEvents, map[string]any{
					"attached":   att,
					"detached":   det,
					"new_height": n.NewHeight,
				})
			}
		}()

		remEvents := make([]string, 0)
		remDone := make(chan struct{})
		go func() {
			defer close(remDone)
			for n := range remClient.C {
				remEvents = append(remEvents, n.TxHash.String())
			}
		}()

		var forest1 wallet.SidechainForest
		forest1.AddBlockNode(makeNode(h1, []*wire.MsgTx{}))
		best, err := w1.EvaluateBestChain(ctx, &forest1)
		if err != nil {
			return nil, err
		}
		if _, err := w1.ChainSwitch(ctx, &forest1, best); err != nil {
			return nil, err
		}

		// Unmined tx before 2a/3a.
		if err := w1.AddTransaction(ctx, txUnmined, nil); err != nil {
			return nil, err
		}

		// Attach 2a (with txA) and 3a (empty).
		forest1.AddBlockNode(makeNode(h2a, []*wire.MsgTx{txA}))
		forest1.AddBlockNode(makeNode(h3a, []*wire.MsgTx{}))
		best, err = w1.EvaluateBestChain(ctx, &forest1)
		if err != nil {
			return nil, err
		}
		if _, err := w1.ChainSwitch(ctx, &forest1, best); err != nil {
			return nil, err
		}

		// Direct mined AddTransaction on main-chain 3a, plus non-main-chain 2b fallthrough.
		h3aHash := h3a.BlockHash()
		if err := w1.AddTransaction(ctx, txDirect, &h3aHash); err != nil {
			return nil, err
		}
		h2bHash := h2b.BlockHash()
		if err := w1.AddTransaction(ctx, txNotMain, &h2bHash); err != nil {
			return nil, err
		}

		allBlocks := []*wire.BlockHeader{h1, h2a, h3a, h2b, h3b, h4b}
		allTxs := []*wire.MsgTx{txA, txDirect, txNotMain, txUnmined, txB}
		snapshot := func(w *wallet.Wallet) (map[string]any, error) {
			tipHash, tipHeight := w.MainChainTip(ctx)
			rp, err := w.RescanPoint(ctx)
			if err != nil {
				return nil, err
			}
			var rpStr any
			if rp != nil {
				rpStr = rp.String()
			}
			inMain := make([]any, 0, len(allBlocks))
			for _, bhdr := range allBlocks {
				bh := bhdr.BlockHash()
				have, inv, err := w.BlockInMainChain(ctx, &bh)
				if err != nil {
					return nil, err
				}
				inMain = append(inMain, map[string]any{
					"hash":        bh.String(),
					"have":        have,
					"invalidated": inv,
				})
			}
			txBlocks := make([]any, 0, len(allTxs))
			for _, tx := range allTxs {
				th := tx.TxHash()
				bh, height, err := w.TxBlock(ctx, &th)
				if err != nil {
					txBlocks = append(txBlocks, map[string]any{
						"tx":  th.String(),
						"err": formatErr(err),
					})
				} else {
					txBlocks = append(txBlocks, map[string]any{
						"tx":     th.String(),
						"block":  bh.String(),
						"height": height,
					})
				}
			}
			bal0, err := w.AccountBalance(ctx, 0, 1)
			if err != nil {
				return nil, err
			}
			bal1, err := w.AccountBalance(ctx, acct1, 1)
			if err != nil {
				return nil, err
			}
			encBal := func(b wallet.Balances) map[string]any {
				return map[string]any{
					"total":       int64(b.Total),
					"spendable":   int64(b.Spendable),
					"unconfirmed": int64(b.Unconfirmed),
				}
			}
			return map[string]any{
				"tip_hash":     tipHash.String(),
				"tip_height":   tipHeight,
				"rescan_point": rpStr,
				"in_main":      inMain,
				"tx_blocks":    txBlocks,
				"bal0":         encBal(bal0),
				"bal1":         encBal(bal1),
			}, nil
		}

		snapA, err := snapshot(w1)
		if err != nil {
			return nil, err
		}

		// Reorg onto 2b (empty) -> 3b (txB + txUnmined) -> 4b (empty).
		forest1.AddBlockNode(makeNode(h2b, []*wire.MsgTx{}))
		forest1.AddBlockNode(makeNode(h3b, []*wire.MsgTx{txB, txUnmined}))
		forest1.AddBlockNode(makeNode(h4b, []*wire.MsgTx{}))
		best, err = w1.EvaluateBestChain(ctx, &forest1)
		if err != nil {
			return nil, err
		}
		prev, err := w1.ChainSwitch(ctx, &forest1, best)
		if err != nil {
			return nil, err
		}
		prevHashes := make([]string, 0, len(prev))
		for _, n := range prev {
			prevHashes = append(prevHashes, n.Hash.String())
			forest1.AddBlockNode(n)
		}

		snapReorg, err := snapshot(w1)
		if err != nil {
			return nil, err
		}

		txClient.Done()
		tipClient.Done()
		remClient.Done()
		<-txDone
		<-tipDone
		<-remDone

		// --- Part 2: OQ5 (b) pinning (QK-0199 / QK-0235) ---
		w2, clean2, err := openFresh()
		if err != nil {
			return nil, err
		}
		defer clean2()
		var forest2 wallet.SidechainForest
		forest2.AddBlockNode(makeNode(h1, []*wire.MsgTx{}))
		forest2.AddBlockNode(makeNode(h2a, []*wire.MsgTx{}))
		forest2.AddBlockNode(makeNode(h3a, []*wire.MsgTx{}))
		best2, err := w2.EvaluateBestChain(ctx, &forest2)
		if err != nil {
			return nil, err
		}
		if _, err := w2.ChainSwitch(ctx, &forest2, best2); err != nil {
			return nil, err
		}
		txClient2 := w2.NtfnServer.TransactionNotifications()
		oq5Detached := make([][]string, 0)
		oq5Done := make(chan struct{})
		go func() {
			defer close(oq5Done)
			for n := range txClient2.C {
				det := make([]string, 0, len(n.DetachedBlocks))
				for _, dh := range n.DetachedBlocks {
					det = append(det, dh.BlockHash().String())
				}
				oq5Detached = append(oq5Detached, det)
			}
		}()
		b2b := makeNode(h2b, []*wire.MsgTx{})
		forest2.AddBlockNode(b2b)
		_, oq5Err := w2.ChainSwitch(ctx, &forest2, []*wallet.BlockNode{b2b})
		b4a := makeNode(h4a, []*wire.MsgTx{})
		forest2.AddBlockNode(b4a)
		if _, err := w2.ChainSwitch(ctx, &forest2, []*wallet.BlockNode{b4a}); err != nil {
			return nil, err
		}
		txClient2.Done()
		<-oq5Done

		// --- Part 3: OQ9 (a) pinning (QK-0231) ---
		w3, clean3, err := openFresh()
		if err != nil {
			return nil, err
		}
		defer clean3()
		var forest3 wallet.SidechainForest
		forest3.AddBlockNode(makeNode(h1, []*wire.MsgTx{}))
		forest3.AddBlockNode(makeNode(h2a, []*wire.MsgTx{}))
		forest3.AddBlockNode(makeNode(h3a, []*wire.MsgTx{}))
		best3, err := w3.EvaluateBestChain(ctx, &forest3)
		if err != nil {
			return nil, err
		}
		if _, err := w3.ChainSwitch(ctx, &forest3, best3); err != nil {
			return nil, err
		}
		forest3.AddBlockNode(makeNode(h2b, []*wire.MsgTx{}))
		forest3.AddBlockNode(makeNode(h3b, []*wire.MsgTx{}))
		forest3.AddBlockNode(makeNode(h4b, []*wire.MsgTx{}))
		best3, err = w3.EvaluateBestChain(ctx, &forest3)
		if err != nil {
			return nil, err
		}
		prev3, err := w3.ChainSwitch(ctx, &forest3, best3)
		if err != nil {
			return nil, err
		}
		for _, n := range prev3 {
			forest3.AddBlockNode(n)
		}
		forest3.AddBlockNode(makeNode(h4a, []*wire.MsgTx{}))
		forest3.AddBlockNode(makeNode(h5a, []*wire.MsgTx{}))
		best3, err = w3.EvaluateBestChain(ctx, &forest3)
		if err != nil {
			return nil, err
		}
		if _, err := w3.ChainSwitch(ctx, &forest3, best3); err != nil {
			return nil, err
		}
		rp3, err := w3.RescanPoint(ctx)
		if err != nil {
			return nil, err
		}
		var rp3Str any
		if rp3 != nil {
			rp3Str = rp3.String()
		}

		return map[string]any{
			"parity": map[string]any{
				"after_a":        snapA,
				"after_reorg":    snapReorg,
				"prev_hashes":    prevHashes,
				"tx_events":      txEvents,
				"tip_events":     tipEvents,
				"removed_events": remEvents,
			},
			"oq5_pin": map[string]any{
				"err":             formatErr(oq5Err),
				"detached_events": oq5Detached,
			},
			"oq9_pin": map[string]any{
				"rescan_point": rp3Str,
			},
		}, nil

	case "wallet.p6.rescan_discovery":
		return handleP6RescanDiscovery(ctx, raw)

	case "wallet.p7.missing_cfilters":
		return handleP7MissingCFilters(ctx, raw)

	case "wallet.p8.simnet_history":
		return handleP8SimnetHistory(ctx, raw)

	case "wallet.p8.same_seed_restore":
		return handleP8SameSeedRestore(ctx, raw)

	default:
		return nil, fmt.Errorf("unknown command %q", cmd)
	}
}
