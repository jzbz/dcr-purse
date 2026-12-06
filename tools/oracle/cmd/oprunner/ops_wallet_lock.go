// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's configuration, lock state and outpoint locks
// (docs/adr/0002-operation-script-format.md, addendum "The wallet's
// configuration, lock state and outpoint locks"): the options wallet.open
// passes in wallet.Config beyond the gap limit, the recording network
// backend it may install, and the operations over Wallet's relay fee,
// passphrase lock (Unlock, Lock, Locked, UnlockAccount, LockAccount) and
// outpoint lock set (wallet/wallet.go:770-783, 1712-1867, 4250-4354,
// 5094-5096, 5326-5328; wallet/network.go:35-78).
//
// Unlock is called with a nil timeout only: a timeout channel would lock
// the wallet on a goroutine of its own, at a time no script orders. Its
// record is the list of lines the wallet package logged at info level
// while it ran (replacePassphraseTimeout's and Unlock's own,
// wallet/wallet.go:1712-1840), which the runner reads through a logger it
// installs with wallet.UseLogger and enables only for that call.

import (
	"context"
	"fmt"
	"sort"
	"sync"

	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/decred/slog"
	"github.com/jrick/bitset"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

// walletOpenOptions reads wallet.open's options beyond gap_limit into
// cfg: relay_fee (atoms per kB, default 0), allow_high_fees (default
// false), account_gap_limit (default 0) and watch_last (default 0), each
// Go's zero value when absent, as before the options existed. It returns
// the backend argument: "none" (the default) or "recording". The wallet
// keeps account_gap_limit and watch_last in private fields with no
// exported reader at the pin, read only by account discovery,
// watchHDAddrs and NextAccount (ADR-0002, addendum of 2026-11-29).
// watch_last is observed through wallet.load_active_data_filters, whose
// record is the LoadTxFilter calls watchHDAddrs makes (ops_wallet_watch.go);
// no operation observes account_gap_limit.
func walletOpenOptions(a *opArgs, cfg *wallet.Config) (string, error) {
	fee, err := a.optInt64("relay_fee", 0)
	if err != nil {
		return "", err
	}
	high, err := a.optBool("allow_high_fees", false)
	if err != nil {
		return "", err
	}
	acctGap, err := a.optInt64("account_gap_limit", 0)
	if err != nil {
		return "", err
	}
	watchLast, err := a.optU32("watch_last", 0)
	if err != nil {
		return "", err
	}
	disableCT, err := a.optBool("disable_coin_type_upgrades", false)
	if err != nil {
		return "", err
	}
	backend, err := a.optStr("backend", "none")
	if err != nil {
		return "", err
	}
	if backend != "none" && backend != "recording" {
		return "", scriptErrorf("%s: backend must be none or recording", a.op)
	}
	cfg.RelayFee = dcrutil.Amount(fee)
	cfg.AllowHighFees = high
	cfg.AccountGapLimit = int(acctGap)
	cfg.WatchLast = watchLast
	cfg.DisableCoinTypeUpgrades = disableCT
	return backend, nil
}

// installBackend sets the session's network backend as wallet.open's
// backend argument says: a new recordingBackend through SetNetworkBackend
// for "recording", none (NetworkBackend answers NoPeers) for "none".
func installBackend(w *wallet.Wallet, backend string) {
	if backend == "recording" {
		w.SetNetworkBackend(&recordingBackend{})
	}
}

// recordingBackend is the session's network backend when wallet.open asks
// for one: it records PublishTransactions in call order (answering each
// with the next failure wallet.backend_fail_publish queued, nil when none
// is left) and LoadTxFilter calls (answering each with the next failure
// wallet.backend_fail_filter_load queued, nil when none is left), answers
// StakeDifficulty with 0 and Synced with (false, 0) as network_test.go's
// mockNetwork does, and answers "not scripted" for Blocks, CFiltersV2,
// Rescan and PublishMixMessages. Every method but Synced and WrapContext
// returns the context's error, recording nothing, when called with a
// cancelled context. It is purse-wallet's ScriptedBackend
// (crates/purse-wallet/src/scripted.rs) with at most publish and filter
// load failures scripted; wallet.network_backend reports that it is
// installed, and the operations that read its records come with the
// wallet calls that reach it (brief Phase 4, P3 on).
type recordingBackend struct {
	mu        sync.Mutex
	published [][]*wire.MsgTx
	loads     []filterLoad
	// reported is how many of loads wallet.backend_filter_loads has
	// reported (ops_wallet_watch.go).
	reported int
	// reportedPublished is how many of published wallet.backend_published
	// has reported, and publishFailures the results
	// wallet.backend_fail_publish queued for later PublishTransactions
	// calls (ops_wallet_send.go).
	reportedPublished int
	publishFailures   []error
	// loadFailures are the results wallet.backend_fail_filter_load
	// queued for later LoadTxFilter calls (ops_wallet_multisig.go).
	loadFailures []error
	// Phase 5 scripted replay state (ops_wallet_phase5.go). When unset,
	// Blocks and Rescan keep returning "not scripted".
	blocks         map[chainhash.Hash]*wire.MsgBlock
	rescanScripted bool
	rescanMap      map[chainhash.Hash][]*wire.MsgTx
	usedAddrs      map[string]struct{}
}

// filterLoad is one LoadTxFilter call: reload, the addresses encoded, the
// outpoints.
type filterLoad struct {
	reload    bool
	addrs     []string
	outpoints []wire.OutPoint
}

var _ wallet.NetworkBackend = (*recordingBackend)(nil)

func notScripted(method string) error {
	return fmt.Errorf("scriptedBackend.%s: not scripted", method)
}

func (b *recordingBackend) Blocks(ctx context.Context, hashes []*chainhash.Hash) ([]*wire.MsgBlock, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if len(b.blocks) == 0 {
		return nil, notScripted("Blocks")
	}
	out := make([]*wire.MsgBlock, len(hashes))
	for i, h := range hashes {
		blk, ok := b.blocks[*h]
		if !ok {
			return nil, fmt.Errorf("scriptedBackend.Blocks: missing scripted block")
		}
		out[i] = blk
	}
	return out, nil
}

func (b *recordingBackend) CFiltersV2(ctx context.Context, _ []*chainhash.Hash) ([]wallet.FilterProof, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return nil, notScripted("CFiltersV2")
}

func (b *recordingBackend) PublishTransactions(ctx context.Context, txs ...*wire.MsgTx) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	b.published = append(b.published, txs)
	if len(b.publishFailures) > 0 {
		err := b.publishFailures[0]
		b.publishFailures = b.publishFailures[1:]
		return err
	}
	return nil
}

func (b *recordingBackend) PublishMixMessages(ctx context.Context, _ ...mixing.Message) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	return notScripted("PublishMixMessages")
}

func (b *recordingBackend) LoadTxFilter(ctx context.Context, reload bool, addrs []stdaddr.Address, outpoints []wire.OutPoint) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	l := filterLoad{reload: reload, addrs: make([]string, len(addrs)), outpoints: append([]wire.OutPoint(nil), outpoints...)}
	for i, a := range addrs {
		l.addrs[i] = a.String()
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	b.loads = append(b.loads, l)
	if len(b.loadFailures) > 0 {
		err := b.loadFailures[0]
		b.loadFailures = b.loadFailures[1:]
		return err
	}
	return nil
}

func (b *recordingBackend) Rescan(ctx context.Context, blocks []chainhash.Hash, save func(*chainhash.Hash, []*wire.MsgTx) error) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	b.mu.Lock()
	if !b.rescanScripted {
		b.mu.Unlock()
		return notScripted("Rescan")
	}
	type pair struct {
		h   chainhash.Hash
		txs []*wire.MsgTx
	}
	var matches []pair
	for i := range blocks {
		bh := blocks[i]
		if txs := b.rescanMap[bh]; len(txs) > 0 {
			matches = append(matches, pair{bh, append([]*wire.MsgTx(nil), txs...)})
		}
	}
	b.mu.Unlock()
	for i := range matches {
		if err := save(&matches[i].h, matches[i].txs); err != nil {
			return err
		}
	}
	return nil
}

type recordingExistsBackend struct {
	*recordingBackend
}

func (b *recordingExistsBackend) UsedAddresses(ctx context.Context, addrs []stdaddr.Address) (bitset.Bytes, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	bits := bitset.NewBytes(len(addrs))
	for i, a := range addrs {
		if _, ok := b.usedAddrs[a.String()]; ok {
			bits.Set(i)
		}
	}
	return bits, nil
}

func (b *recordingBackend) StakeDifficulty(ctx context.Context) (dcrutil.Amount, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	return 0, nil
}

func (b *recordingBackend) Synced(context.Context) (bool, int32) {
	return false, 0
}

func (b *recordingBackend) WrapContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithCancel(ctx)
}

// infoLog is the wallet package's logger in this process: it keeps the
// lines logged at info level while capturing, and discards everything
// else.
type infoLog struct {
	slog.Logger // slog.Disabled: every level but info is discarded
	mu          sync.Mutex
	on          bool
	lines       []string
}

var walletLog = &infoLog{Logger: slog.Disabled}

func init() {
	wallet.UseLogger(walletLog)
}

func (l *infoLog) add(s string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.on {
		l.lines = append(l.lines, s)
	}
}

func (l *infoLog) Info(v ...any)                 { l.add(fmt.Sprint(v...)) }
func (l *infoLog) Infof(format string, v ...any) { l.add(fmt.Sprintf(format, v...)) }
func (l *infoLog) Level() slog.Level             { return slog.LevelInfo }

// capture runs f with the logger capturing and returns the info lines it
// logged (an empty list when none). Capturing stops when f returns or
// panics.
func (l *infoLog) capture(f func() error) (lines []string, err error) {
	l.mu.Lock()
	l.on, l.lines = true, nil
	l.mu.Unlock()
	defer func() {
		l.mu.Lock()
		defer l.mu.Unlock()
		lines = l.lines
		l.on, l.lines = false, nil
		if lines == nil {
			lines = []string{}
		}
	}()
	return nil, f()
}

// lockedOutpointValue is one entry of wallet.locked_outpoints: Go's
// dcrdtypes.TransactionInput with its amount converted back from coins
// to atoms (dcrutil.NewAmount). The round trip through ToCoin is exact
// for every amount of magnitude up to dcrutil.MaxAmount (21e14 atoms),
// and not for every amount below 2^53 (TestLockedOutpointAmountRoundTrip;
// the argument is in the ADR-0002 addendum "The wallet's configuration,
// lock state and outpoint locks").
func lockedOutpointValue(amount float64, txid string, vout uint32, tree int8) (map[string]any, error) {
	atoms, err := dcrutil.NewAmount(amount)
	if err != nil {
		return nil, err
	}
	return map[string]any{"amount": int64(atoms), "txid": txid, "vout": vout, "tree": tree}, nil
}

// walletNetworkBackend is wallet.network_backend: Wallet.NetworkBackend's
// error (kind NoPeers) when no backend is set, and "recording" when the
// backend is the recordingBackend wallet.open installed; any other
// backend is a runner fault (only wallet.open sets one).
func walletNetworkBackend(r *runner, c *opCtx, a *opArgs) (any, error) {
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, err
	}
	if _, ok := n.(*recordingBackend); !ok {
		return nil, &runnerFault{fmt.Sprintf("wallet.network_backend: a backend of type %T", n)}
	}
	return "recording", nil
}

func init() {
	for name, def := range walletLockOps {
		ops[name] = def
	}
}

var walletLockOps = map[string]opDef{
	"wallet.relay_fee": {walletSession, "Wallet.RelayFee", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return int64(r.session.RelayFee()), nil
	}},
	"wallet.set_relay_fee": {walletSession, "Wallet.SetRelayFee", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		fee, err := a.int64v("fee")
		if err != nil {
			return nil, err
		}
		r.session.SetRelayFee(dcrutil.Amount(fee))
		return nil, nil
	}},
	"wallet.allows_high_fees": {walletSession, "Wallet.AllowsHighFees", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return r.session.AllowsHighFees(), nil
	}},
	"wallet.gap_limit": {walletSession, "Wallet.GapLimit", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return r.session.GapLimit(), nil
	}},
	"wallet.initial_height": {walletSession, "Wallet.InitialHeight", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return r.session.InitialHeight(), nil
	}},
	"wallet.watching_only": {walletSession, "Wallet.WatchingOnly", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return r.session.WatchingOnly(), nil
	}},
	"wallet.network_backend": {walletSession, "Wallet.NetworkBackend", walletNetworkBackend},
	"wallet.unlock": {walletSession, "Wallet.Unlock", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		pass, err := a.passphrase("pass")
		if err != nil {
			return nil, err
		}
		lines, err := walletLog.capture(func() error {
			return r.session.Unlock(r.ctx, pass, nil)
		})
		if err != nil {
			return nil, err
		}
		return lines, nil
	}},
	"wallet.lock": {walletSession, "Wallet.Lock", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		r.session.Lock()
		return nil, nil
	}},
	"wallet.locked": {walletSession, "Wallet.Locked", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		return r.session.Locked(), nil
	}},
	"wallet.unlock_account": {walletSession, "Wallet.UnlockAccount", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		pass, err := a.passphrase("pass")
		if err != nil {
			return nil, err
		}
		return nil, r.session.UnlockAccount(r.ctx, acct, pass)
	}},
	"wallet.lock_account": {walletSession, "Wallet.LockAccount", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		return nil, r.session.LockAccount(r.ctx, acct)
	}},
	"wallet.lock_outpoint": {walletSession, "Wallet.LockOutpoint", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		op, err := r.argOutpoint(a, "outpoint")
		if err != nil {
			return nil, err
		}
		r.session.LockOutpoint(&op.Hash, op.Index)
		return nil, nil
	}},
	"wallet.unlock_outpoint": {walletSession, "Wallet.UnlockOutpoint", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		op, err := r.argOutpoint(a, "outpoint")
		if err != nil {
			return nil, err
		}
		r.session.UnlockOutpoint(&op.Hash, op.Index)
		return nil, nil
	}},
	"wallet.locked_outpoint": {walletSession, "Wallet.LockedOutpoint", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		op, err := r.argOutpoint(a, "outpoint")
		if err != nil {
			return nil, err
		}
		return r.session.LockedOutpoint(&op.Hash, op.Index), nil
	}},
	"wallet.reset_locked_outpoints": {walletSession, "Wallet.ResetLockedOutpoints", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		r.session.ResetLockedOutpoints()
		return nil, nil
	}},
	"wallet.locked_outpoints": {walletSession, "Wallet.LockedOutpoints", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		name, err := a.optStr("account", "")
		if err != nil {
			return nil, err
		}
		got, err := r.session.LockedOutpoints(r.ctx, name)
		if err != nil {
			return nil, err
		}
		// Go returns the outpoints in map order; a result lists a map
		// sorted by key with hashes in display order (ADR-0002 section
		// 3, "Map order"): by the txid string, then the index.
		sort.Slice(got, func(i, j int) bool {
			if got[i].Txid != got[j].Txid {
				return got[i].Txid < got[j].Txid
			}
			return got[i].Vout < got[j].Vout
		})
		out := make([]any, 0, len(got))
		for _, ti := range got {
			v, err := lockedOutpointValue(ti.Amount, ti.Txid, ti.Vout, ti.Tree)
			if err != nil {
				return nil, &runnerFault{"wallet.locked_outpoints: amount: " + err.Error()}
			}
			out = append(out, v)
		}
		return out, nil
	}},
}
