// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session: opening and closing dcrwallet's wallet package and
// address issuance through it, which holds the gap-limit policy that udb
// lacks (wallet/addresses.go nextAddress, :505-649); the session's
// configuration, lock state and outpoint locks are in ops_wallet_lock.go.
// The session runs the copy of the wallet package
// (internal/wallet), which links the copied udb, so every clock read and
// randomness draw of the session goes through the injected clock and the
// seeded stream as the copied udb's own operations do. wallet.Open opens a
// second Manager over the same database, caching state of its own:
// wallet.open closes the runner's Manager first, and only the session's
// operations, rt.checkpoint and the clock run until wallet.close opens
// the copied udb again. The address buffers that carry the gap state (the
// cursor past the last used child) are memory only and live for one
// session.
//
// Address issuance draws no randomness and reads no clock in the wallet
// package; its only database write is SyncAccountToAddrIndex
// (addresses.go:468-501), whose udb stamps each new address row with the
// clock (wallet/udb/addressdb.go:1360), seam.Now() in the copy. Opening
// the wallet (wallet.Open: udb.Upgrade, udb.Open) draws from the seeded
// stream the 32-byte passphrase hasher key of its Manager
// (wallet/udb/addressmanager.go:2783), as wallet.close's udb.Open does,
// and then a 32-byte hasher key for each account with a passphrase of its
// own, which udb's loadAccountInfo draws when wallet.Open loads the
// account for its address buffers through AccountExtendedPubKey
// (addressmanager.go:512; wallet/wallet.go:5456-5494). The wallet.open
// record therefore carries drawn 32 x (1 + k), k being the number of such
// accounts, against wallet.close's 32 (ADR-0002, addendum of 2026-11-29,
// "Draws"). The keys stay in memory and never reach a result or the
// database.

import (
	"errors"

	"decred.org/dcrwallet/v5/wallet/walletdb"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/udb"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

// handleDriver is the walletdb driver name under which wallet.OpenDB gets
// the runner's own database handle, wrapped in handleDB.
const handleDriver = "oprunner-handle"

func init() {
	err := walletdb.RegisterDriver(walletdb.Driver{
		DbType: handleDriver,
		Create: func(...any) (walletdb.DB, error) {
			return nil, errors.New("oprunner-handle opens an existing handle only")
		},
		Open: func(args ...any) (walletdb.DB, error) {
			if len(args) != 1 {
				return nil, errors.New("oprunner-handle takes one walletdb.DB")
			}
			db, ok := args[0].(walletdb.DB)
			if !ok {
				return nil, errors.New("oprunner-handle takes one walletdb.DB")
			}
			return handleDB{db}, nil
		},
	})
	if err != nil {
		panic(err)
	}
}

var _ walletdb.DB = handleDB{}

// handleDB passes everything to the runner's handle except Close, which
// does not close it: the handle outlives the session.
type handleDB struct{ walletdb.DB }

func (handleDB) Close() error { return nil }

// walletOpen runs wallet.Open over the runner's database handle (through
// handleDB) with the script's gap limit and the options walletOpenOptions
// reads (ops_wallet_lock.go), installs the network backend the script
// asks for (none by default), then closes the copied udb's Manager. An
// error from wallet.Open is the operation's result and leaves the copied
// udb open.
func (r *runner) walletOpen(a *opArgs) error {
	gap, err := a.optU32("gap_limit", wallet.DefaultGapLimit)
	if err != nil {
		return err
	}
	cfg := &wallet.Config{
		PubPassphrase: []byte(r.pubPass),
		GapLimit:      gap,
		Params:        r.params,
	}
	backend, err := walletOpenOptions(a, cfg)
	if err != nil {
		return err
	}
	cfg.DB, err = wallet.OpenDB(handleDriver, r.db)
	if err != nil {
		return err
	}
	w, err := wallet.Open(r.ctx, cfg)
	if err != nil {
		return err
	}
	installBackend(w, backend)
	if err := r.mgr.Close(); err != nil {
		return &runnerFault{"wallet.open: Manager.Close of the copied udb: " + err.Error()}
	}
	r.mgr, r.store = nil, nil
	r.session = w
	r.forest = wallet.SidechainForest{}
	r.ntfns = nil
	return nil
}

// walletClose ends the session and opens the copied udb on the same handle,
// as rt.reopen does without reopening the file: the copied Manager starts
// locked, with every cache rebuilt from the database.
func (r *runner) walletClose() error {
	if r.ntfns != nil {
		r.ntfns.close()
		r.ntfns = nil
	}
	r.forest = wallet.SidechainForest{}
	r.session = nil
	var err error
	r.mgr, r.store, err = udb.Open(r.ctx, r.db, r.params, []byte(r.pubPass))
	return err
}

func gapPolicy(a *opArgs) ([]wallet.NextAddressCallOption, error) {
	if _, ok := a.m["policy"]; !ok {
		// No option: Go's zero policy, which is the error policy.
		return nil, nil
	}
	p, err := a.str("policy")
	if err != nil {
		return nil, err
	}
	switch p {
	case "error":
		return []wallet.NextAddressCallOption{wallet.WithGapPolicyError()}, nil
	case "ignore":
		return []wallet.NextAddressCallOption{wallet.WithGapPolicyIgnore()}, nil
	case "wrap":
		return []wallet.NextAddressCallOption{wallet.WithGapPolicyWrap()}, nil
	}
	return nil, scriptErrorf("%s: policy must be error, ignore or wrap", a.op)
}

func newAddress(internal bool) func(r *runner, c *opCtx, a *opArgs) (any, error) {
	return func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		opts, err := gapPolicy(a)
		if err != nil {
			return nil, err
		}
		next := r.session.NewExternalAddress
		if internal {
			next = r.session.NewInternalAddress
		}
		addr, err := next(r.ctx, acct, opts...)
		if err != nil {
			return nil, err
		}
		v := map[string]any{"addr": addr.String()}
		if ka, ok := addr.(wallet.KnownAddress); ok {
			v["accountname"] = ka.AccountName()
		}
		if bip, ok := addr.(wallet.BIP0044Address); ok {
			account, branch, child := bip.Path()
			v["path"] = map[string]any{"account": account, "branch": branch, "child": child}
		}
		return v, nil
	}
}

func init() {
	for name, def := range walletOps {
		ops[name] = def
	}
}

var walletOps = map[string]opDef{
	"wallet.new_external_address": {walletSession, "Wallet.NewExternalAddress", newAddress(false)},
	"wallet.new_internal_address": {walletSession, "Wallet.NewInternalAddress", newAddress(true)},
	"wallet.branch_next_indexes": {walletSession, "Wallet.BIP0044BranchNextIndexes", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		ext, in, err := r.session.BIP0044BranchNextIndexes(r.ctx, acct)
		if err != nil {
			return nil, err
		}
		return map[string]any{"external": ext, "internal": in}, nil
	}},
}
