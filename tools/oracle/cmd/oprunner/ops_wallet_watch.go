// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// Two wallet-session operations of brief Phase 4 slice P3
// (docs/adr/0002-operation-script-format.md, addendum "An account
// passphrase and the transaction filter in the wallet session"):
//
// wallet.set_account_passphrase calls Wallet.SetAccountPassphrase
// (wallet/wallet.go:1751-1755), which runs Manager.SetAccountPassphrase in
// one walletdb.Update. On success it draws, from the seeded stream, 32
// bytes for the account's passphrase hasher, the Argon2id salt and the
// seal's nonce (wallet/udb/addressmanager.go:1734-1757); it is the
// session operation that draws after wallet.open, so the differential's
// per-operation check of drawn covers the address manager's draws after
// setup inside a session. As mgr.set_account_passphrase does, a success
// records the passphrase for the export's [privcheck] (an empty one
// removes it).
//
// wallet.load_active_data_filters calls Wallet.LoadActiveDataFilters
// (wallet/wallet.go:1101-1205) with the session's network backend: the
// exported path to watchHDAddrs (wallet.go:891-1065, firstWatch true),
// which is unexported; its other callers are the chain-notification and
// transaction-creation paths of later slices. Its record is the list of
// LoadTxFilter calls the recording backend took during the call, sorted
// (watchHDAddrs loads its runs of 256 children on goroutines and walks a
// map of accounts, so the call order does not repeat): by the reload flag
// (false first), then the encoded addresses as a list of strings, then
// the outpoints, each compared by hash string, index and tree. Each call
// is {reload, addrs, outpoints}. With no backend the result is
// NetworkBackend's error (kind NoPeers), as dcrwallet's callers return it.
//
// wallet.backend_filter_loads calls nothing in the wallet: its record is
// every LoadTxFilter call the recording backend took since the session's
// wallet.open or the previous wallet.backend_filter_loads, in the order
// above, whichever operation made it. It reports the loads no other
// record shows: nextAddress's load of the next gapLimit children under
// the ignore policy (wallet/addresses.go:578-599) and
// SyncLastReturnedAddress's load of the children past the last watched
// one (wallet/addresses.go:893-908), both made by the issuing or syncing
// operation itself, and it reports again the calls a
// wallet.load_active_data_filters in that span made. With no backend the
// result is NetworkBackend's error (kind NoPeers).

import (
	"sort"
	"strings"

	"github.com/decred/dcrd/wire"
)

func init() {
	for name, def := range walletWatchOps {
		ops[name] = def
	}
}

var walletWatchOps = map[string]opDef{
	"wallet.set_account_passphrase": {walletSession, "Wallet.SetAccountPassphrase", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		p, err := a.passphrase("pass")
		if err != nil {
			return nil, err
		}
		if err := r.session.SetAccountPassphrase(r.ctx, acct, p); err != nil {
			return nil, err
		}
		if len(p) == 0 {
			delete(r.acctPass, acct)
		} else {
			r.acctPass[acct] = string(p)
		}
		return nil, nil
	}},
	"wallet.load_active_data_filters": {walletSession, "Wallet.LoadActiveDataFilters", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		reload, err := a.optBool("reload", false)
		if err != nil {
			return nil, err
		}
		n, err := r.session.NetworkBackend()
		if err != nil {
			return nil, err
		}
		b, ok := n.(*recordingBackend)
		if !ok {
			return nil, &runnerFault{"wallet.load_active_data_filters: a backend wallet.open did not install"}
		}
		b.mu.Lock()
		before := len(b.loads)
		b.mu.Unlock()
		if err := r.session.LoadActiveDataFilters(r.ctx, n, reload); err != nil {
			return nil, err
		}
		b.mu.Lock()
		loads := append([]filterLoad(nil), b.loads[before:]...)
		b.mu.Unlock()
		return filterLoadsValue(loads), nil
	}},
	"wallet.backend_filter_loads": {walletSession, "recordingBackend.LoadTxFilter (the calls recorded)", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		n, err := r.session.NetworkBackend()
		if err != nil {
			return nil, err
		}
		b, ok := n.(*recordingBackend)
		if !ok {
			return nil, &runnerFault{"wallet.backend_filter_loads: a backend wallet.open did not install"}
		}
		return b.takeLoads(), nil
	}},
}

// takeLoads returns, encoded and sorted, the LoadTxFilter calls taken
// since the previous takeLoads, and marks them reported.
func (b *recordingBackend) takeLoads() []any {
	b.mu.Lock()
	loads := append([]filterLoad(nil), b.loads[b.reported:]...)
	b.reported = len(b.loads)
	b.mu.Unlock()
	return filterLoadsValue(loads)
}

// filterLoadsValue sorts LoadTxFilter calls into the order described above
// and encodes them.
func filterLoadsValue(loads []filterLoad) []any {
	sort.SliceStable(loads, func(i, j int) bool { return compareLoads(&loads[i], &loads[j]) < 0 })
	out := make([]any, len(loads))
	for i := range loads {
		l := &loads[i]
		ops := make([]any, len(l.outpoints))
		for k := range l.outpoints {
			ops[k] = outpointValue(&l.outpoints[k])
		}
		addrs := l.addrs
		if addrs == nil {
			addrs = []string{}
		}
		out[i] = map[string]any{"reload": l.reload, "addrs": addrs, "outpoints": ops}
	}
	return out
}

func compareLoads(x, y *filterLoad) int {
	if x.reload != y.reload {
		if !x.reload {
			return -1
		}
		return 1
	}
	for k := 0; k < len(x.addrs) && k < len(y.addrs); k++ {
		if c := strings.Compare(x.addrs[k], y.addrs[k]); c != 0 {
			return c
		}
	}
	if c := len(x.addrs) - len(y.addrs); c != 0 {
		return c
	}
	for k := 0; k < len(x.outpoints) && k < len(y.outpoints); k++ {
		if c := compareOutpoints(&x.outpoints[k], &y.outpoints[k]); c != 0 {
			return c
		}
	}
	return len(x.outpoints) - len(y.outpoints)
}

func compareOutpoints(x, y *wire.OutPoint) int {
	if c := strings.Compare(x.Hash.String(), y.Hash.String()); c != 0 {
		return c
	}
	if x.Index != y.Index {
		if x.Index < y.Index {
			return -1
		}
		return 1
	}
	return int(x.Tree) - int(y.Tree)
}
