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

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	"decred.org/dcrwallet/v5/wallet/udb"
	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/gcs/v4"
	"github.com/decred/dcrd/gcs/v4/blockcf2"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/walletexport"
)

type mockP7CFiltersBackend struct {
	filters   map[chainhash.Hash]*gcs.FilterV2
	requested []string
}

func (m *mockP7CFiltersBackend) Blocks(_ context.Context, _ []*chainhash.Hash) ([]*wire.MsgBlock, error) {
	return nil, errors.E(errors.NotExist, "not implemented")
}

func (m *mockP7CFiltersBackend) CFiltersV2(_ context.Context, blockHashes []*chainhash.Hash) ([]wallet.FilterProof, error) {
	out := make([]wallet.FilterProof, 0, len(blockHashes))
	for _, h := range blockHashes {
		m.requested = append(m.requested, h.String())
		cf, ok := m.filters[*h]
		if !ok {
			return nil, errors.E(errors.NotExist, "missing mock cfilter "+h.String())
		}
		out = append(out, wallet.FilterProof{
			Filter:     cf,
			ProofIndex: 0,
			Proof:      nil,
		})
	}
	return out, nil
}

func (m *mockP7CFiltersBackend) PublishTransactions(_ context.Context, _ ...*wire.MsgTx) error {
	return nil
}

func (m *mockP7CFiltersBackend) PublishMixMessages(_ context.Context, _ ...mixing.Message) error {
	return nil
}

func (m *mockP7CFiltersBackend) LoadTxFilter(_ context.Context, _ bool, _ []stdaddr.Address, _ []wire.OutPoint) error {
	return nil
}

func (m *mockP7CFiltersBackend) Rescan(_ context.Context, _ []chainhash.Hash, _ func(*chainhash.Hash, []*wire.MsgTx) error) error {
	return nil
}

func (m *mockP7CFiltersBackend) StakeDifficulty(_ context.Context) (dcrutil.Amount, error) {
	return 0, nil
}

func (m *mockP7CFiltersBackend) Synced(_ context.Context) (bool, int32) {
	return true, 0
}

func (m *mockP7CFiltersBackend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithCancel(ctx)
}

func handleP7MissingCFilters(ctx context.Context, raw json.RawMessage) (any, error) {
	var req struct {
		Net              string   `json:"net"`
		Seed             string   `json:"seed"`
		Headers          []string `json:"headers"`
		CFilters         []string `json:"cfilters"`
		BadCFilter       string   `json:"bad_cfilter"`
		DeleteFromHeight int32    `json:"delete_from_height"`
		BirthdayHeight   uint32   `json:"birthday_height"`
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
	if len(req.Headers) != len(req.CFilters) || len(req.Headers) == 0 {
		return nil, errors.E(errors.Invalid, "headers and cfilters must have equal non-zero length")
	}

	headers := make([]*wire.BlockHeader, len(req.Headers))
	hashes := make([]chainhash.Hash, len(req.Headers))
	cfs := make([]*gcs.FilterV2, len(req.CFilters))
	cfByHash := make(map[chainhash.Hash]*gcs.FilterV2, len(req.Headers))
	for i := range req.Headers {
		hb, err := hex.DecodeString(req.Headers[i])
		if err != nil {
			return nil, err
		}
		h := new(wire.BlockHeader)
		if err := h.FromBytes(hb); err != nil {
			return nil, err
		}
		cfb, err := hex.DecodeString(req.CFilters[i])
		if err != nil {
			return nil, err
		}
		cf, err := gcs.FromBytesV2(blockcf2.B, blockcf2.M, cfb)
		if err != nil {
			return nil, err
		}
		bh := h.BlockHash()
		headers[i] = h
		hashes[i] = bh
		cfs[i] = cf
		cfByHash[bh] = cf
	}
	badBytes, err := hex.DecodeString(req.BadCFilter)
	if err != nil {
		return nil, err
	}
	badCF, err := gcs.FromBytesV2(blockcf2.B, blockcf2.M, badBytes)
	if err != nil {
		return nil, err
	}

	pubPass := wallet.InsecurePubPassphrase
	privPass := "private"

	exportDB := func(dbPath string) (string, error) {
		outPath := dbPath + ".pe"
		_, err := walletexport.Export(walletexport.ExportArgs{
			Path:     dbPath,
			Out:      outPath,
			Network:  req.Net,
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

	readMissingState := func(dbPath string) (bool, int32, *errResp, error) {
		rawDB, err := walletdb.Open("bdb", dbPath)
		if err != nil {
			return false, 0, nil, err
		}
		defer rawDB.Close()
		_, txStore, err := udb.Open(ctx, rawDB, params, []byte(pubPass))
		if err != nil {
			return false, 0, nil, err
		}
		var missing bool
		var height int32
		var heightErr error
		if err := walletdb.View(ctx, rawDB, func(dbtx walletdb.ReadTx) error {
			missing = txStore.IsMissingMainChainCFilters(dbtx)
			height, heightErr = txStore.MissingCFiltersHeight(dbtx)
			return nil
		}); err != nil {
			return false, 0, nil, err
		}
		return missing, height, formatErr(heightErr), nil
	}

	buildMissingDB := func(birth *udb.BirthdayState, deleteFrom int32) (string, bool, int32, *errResp, func(), error) {
		dir, err := os.MkdirTemp("", "purse-p7-missingcf-*")
		if err != nil {
			return "", false, 0, nil, nil, err
		}
		cleanup := func() { _ = os.RemoveAll(dir) }
		dbPath := filepath.Join(dir, "wallet.db")
		rawDB, err := walletdb.Create("bdb", dbPath)
		if err != nil {
			cleanup()
			return "", false, 0, nil, nil, err
		}
		if err := udb.Initialize(ctx, rawDB, params, seed, []byte(pubPass), []byte(privPass)); err != nil {
			_ = rawDB.Close()
			cleanup()
			return "", false, 0, nil, nil, err
		}
		_, txStore, err := udb.Open(ctx, rawDB, params, []byte(pubPass))
		if err != nil {
			_ = rawDB.Close()
			cleanup()
			return "", false, 0, nil, nil, err
		}
		var missing bool
		var height int32
		var heightErr error
		if err := walletdb.Update(ctx, rawDB, func(dbtx walletdb.ReadWriteTx) error {
			if birth != nil {
				if err := udb.SetBirthState(dbtx, birth); err != nil {
					return err
				}
			}
			ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
			for i, h := range headers {
				bh := hashes[i]
				if err := txStore.ExtendMainChain(ns, h, &bh, cfs[i]); err != nil {
					return err
				}
			}
			if deleteFrom > 0 {
				cfBucket := ns.NestedReadWriteBucket([]byte("cf"))
				for i, h := range headers {
					if int32(h.Height) >= deleteFrom {
						if err := cfBucket.Delete(hashes[i][:]); err != nil {
							return err
						}
					}
				}
				if err := ns.Put([]byte("havecfilters"), []byte{0}); err != nil {
					return err
				}
			}
			missing = txStore.IsMissingMainChainCFilters(dbtx)
			height, heightErr = txStore.MissingCFiltersHeight(dbtx)
			return nil
		}); err != nil {
			_ = rawDB.Close()
			cleanup()
			return "", false, 0, nil, nil, err
		}
		if err := rawDB.Close(); err != nil {
			cleanup()
			return "", false, 0, nil, nil, err
		}
		return dbPath, missing, height, formatErr(heightErr), cleanup, nil
	}

	// Part 1: Genesis birthday parity — missing cfilters for heights >= deleteFromHeight.
	genesisBirth := &udb.BirthdayState{
		Hash:          params.GenesisHash,
		Height:        0,
		SetFromHeight: false,
		SetFromTime:   false,
	}
	db1, beforeMissing, beforeHeight, beforeHeightErr, clean1, err := buildMissingDB(genesisBirth, req.DeleteFromHeight)
	if err != nil {
		return nil, err
	}
	defer clean1()

	// Clone db1 before fetch so Part 1b starts from the exact same missing-cfilters DB
	// without running a second scrypt Initialize.
	dbBad := filepath.Join(filepath.Dir(db1), "wallet-bad.db")
	rawBytes, err := os.ReadFile(db1)
	if err != nil {
		return nil, err
	}
	if err := os.WriteFile(dbBad, rawBytes, 0o600); err != nil {
		return nil, err
	}

	beforeExport, err := exportDB(db1)
	if err != nil {
		return nil, err
	}

	wdb1, err := wallet.OpenDB("bdb", db1)
	if err != nil {
		return nil, err
	}
	w1, err := wallet.Open(ctx, &wallet.Config{
		DB:            wdb1,
		PubPassphrase: []byte(pubPass),
		Params:        params,
	})
	if err != nil {
		_ = wdb1.Close()
		return nil, err
	}
	backend1 := &mockP7CFiltersBackend{filters: cfByHash}
	progressCh := make(chan wallet.MissingCFilterProgress, 16)
	go w1.FetchMissingCFiltersWithProgress(ctx, backend1, progressCh)
	progress := make([]map[string]any, 0)
	for p := range progressCh {
		progress = append(progress, map[string]any{
			"start": p.BlockHeightStart,
			"end":   p.BlockHeightEnd,
			"err":   formatErr(p.Err),
		})
	}
	storedAfter := make([]map[string]any, 0, len(hashes))
	for _, bh := range hashes {
		key, cf, err := w1.CFilterV2(ctx, &bh)
		if err != nil {
			_ = wdb1.Close()
			return nil, err
		}
		storedAfter = append(storedAfter, map[string]any{
			"hash":   bh.String(),
			"key":    hex.EncodeToString(key[:]),
			"filter": hex.EncodeToString(cf.Bytes()),
		})
	}
	if err := wdb1.Close(); err != nil {
		return nil, err
	}

	afterMissing, afterHeight, afterHeightErr, err := readMissingState(db1)
	if err != nil {
		return nil, err
	}
	afterExport, err := exportDB(db1)
	if err != nil {
		return nil, err
	}

	// Part 1b: Bad commitment error check (bad filter served for deleteFromHeight).
	wdbBad, err := wallet.OpenDB("bdb", dbBad)
	if err != nil {
		return nil, err
	}
	wBad, err := wallet.Open(ctx, &wallet.Config{
		DB:            wdbBad,
		PubPassphrase: []byte(pubPass),
		Params:        params,
	})
	if err != nil {
		_ = wdbBad.Close()
		return nil, err
	}
	badMap := make(map[chainhash.Hash]*gcs.FilterV2, len(cfByHash))
	for k, v := range cfByHash {
		badMap[k] = v
	}
	for i, h := range headers {
		if int32(h.Height) == req.DeleteFromHeight {
			badMap[hashes[i]] = badCF
		}
	}
	backendBad := &mockP7CFiltersBackend{filters: badMap}
	badErr := wBad.FetchMissingCFilters(ctx, backendBad)
	if err := wdbBad.Close(); err != nil {
		return nil, err
	}
	badMissingAfter, _, _, err := readMissingState(dbBad)
	if err != nil {
		return nil, err
	}

	// Part 2: ADR-0019 FB9 (a) / FB6 resolved birthday state.
	var birthHash chainhash.Hash
	for i, h := range headers {
		if h.Height == req.BirthdayHeight {
			birthHash = hashes[i]
			break
		}
	}
	resolvedBirth := &udb.BirthdayState{
		Hash:          birthHash,
		Height:        req.BirthdayHeight,
		SetFromHeight: false,
		SetFromTime:   false,
	}
	db2, _, _, _, clean2, err := buildMissingDB(resolvedBirth, 0)
	if err != nil {
		return nil, err
	}
	defer clean2()
	fb6Export, err := exportDB(db2)
	if err != nil {
		return nil, err
	}

	// Delete only the tip block's cfilter (height = len(headers)) on db2 and verify fetch of [tip].
	tipIdx := len(headers) - 1
	rawDB2, err := walletdb.Open("bdb", db2)
	if err != nil {
		return nil, err
	}
	_, txStore2, err := udb.Open(ctx, rawDB2, params, []byte(pubPass))
	if err != nil {
		_ = rawDB2.Close()
		return nil, err
	}
	var fb9BeforeMissing bool
	var fb9BeforeHeight int32
	var fb9BeforeErrRaw error
	if err := walletdb.Update(ctx, rawDB2, func(dbtx walletdb.ReadWriteTx) error {
		ns := dbtx.ReadWriteBucket([]byte("wtxmgr"))
		if err := ns.NestedReadWriteBucket([]byte("cf")).Delete(hashes[tipIdx][:]); err != nil {
			return err
		}
		if err := ns.Put([]byte("havecfilters"), []byte{0}); err != nil {
			return err
		}
		fb9BeforeMissing = txStore2.IsMissingMainChainCFilters(dbtx)
		fb9BeforeHeight, fb9BeforeErrRaw = txStore2.MissingCFiltersHeight(dbtx)
		return nil
	}); err != nil {
		_ = rawDB2.Close()
		return nil, err
	}
	if err := rawDB2.Close(); err != nil {
		return nil, err
	}
	fb9BeforeHeightErr := formatErr(fb9BeforeErrRaw)

	wdb2, err := wallet.OpenDB("bdb", db2)
	if err != nil {
		return nil, err
	}
	w2, err := wallet.Open(ctx, &wallet.Config{
		DB:            wdb2,
		PubPassphrase: []byte(pubPass),
		Params:        params,
	})
	if err != nil {
		_ = wdb2.Close()
		return nil, err
	}
	backend2 := &mockP7CFiltersBackend{filters: cfByHash}
	if err := w2.FetchMissingCFilters(ctx, backend2); err != nil {
		_ = wdb2.Close()
		return nil, err
	}
	if err := wdb2.Close(); err != nil {
		return nil, err
	}
	fb9AfterMissing, _, _, err := readMissingState(db2)
	if err != nil {
		return nil, err
	}

	return map[string]any{
		"part1": map[string]any{
			"before_missing":    beforeMissing,
			"before_height":     beforeHeight,
			"before_height_err": beforeHeightErr,
			"before_export":     beforeExport,
			"requested":         backend1.requested,
			"progress":          progress,
			"after_missing":     afterMissing,
			"after_height":      afterHeight,
			"after_height_err":  afterHeightErr,
			"stored_after":      storedAfter,
			"after_export":      afterExport,
			"bad_err":           formatErr(badErr),
			"bad_missing_after": badMissingAfter,
		},
		"part2": map[string]any{
			"fb6_export":        fb6Export,
			"tip_before_miss":   fb9BeforeMissing,
			"tip_before_height": fb9BeforeHeight,
			"tip_before_err":    fb9BeforeHeightErr,
			"tip_requested":     backend2.requested,
			"tip_after_miss":    fb9AfterMissing,
		},
	}, nil
}
