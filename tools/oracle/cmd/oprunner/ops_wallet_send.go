// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's transaction creation and sends (docs/adr/0002-
// operation-script-format.md, addendum "The wallet's transaction creation
// and sends"; brief Phase 4, slice P6), each one call on the wallet copy:
//
//   - wallet.send_outputs and wallet.send_outputs_to_treasury: SendOutputs
//     and SendOutputsToTreasury (wallet/wallet.go:4572-4643), which run
//     CheckOutput on every output, authorTx (wallet/createtx.go:388-502),
//     recordAuthoredTx (:510-540) and publishAndWatch (:331-365) with the
//     session's network backend;
//   - wallet.new_unsigned_transaction: NewUnsignedTransaction
//     (wallet/createtx.go:82-161) with the wallet's change source or a
//     script change source as dcrwallet's RPC servers build one
//     (internal/rpc/jsonrpc/methods.go:5220-5231, scriptChangeSource), and
//     the wallet's input source asked as algo says;
//   - wallet.publish_transaction: PublishTransaction (wallet/wallet.go:
//     5108-5167) with the session's backend;
//   - wallet.abandon_transaction: AbandonTransaction (:5073-5092);
//   - wallet.set_published: SetPublished (:5636-5649).
//
// Two operations call nothing in the wallet and read or script the
// recording backend: wallet.backend_published reports the
// PublishTransactions calls it took since the session's wallet.open or
// the previous report, failed ones included, and wallet.backend_fail_publish
// queues a failure for a later PublishTransactions call, which the call
// records and then returns, as purse-wallet's ScriptedBackend does with a
// scripted publish result.
//
// The three authoring operations draw from the seeded stream: the store's
// input source (RandomUTXO and ShuffleSlice, wallet/udb/txmined.go), then,
// for wallet.send_outputs with change, RandomizeChangePosition's Int32N
// (wallet/txauthor/author.go:168-181, the copy's rand import). Each takes
// the optional "rand" key of the random store operations (streamKey,
// ops_store.go), which restarts the stream under it right before the call.
// Signing (RFC 6979), the change sources, the record path and the publish
// draw nothing. The record path reads the injected clock for the record's
// received time (createtx.go:511 and wallet.go:5134, seam.Now() in the
// copy).

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"time"

	"decred.org/dcrwallet/v5/errors"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/seam"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/txauthor"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/udb"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletSendOps {
		ops[name] = def
	}
}

var walletSendOps = map[string]opDef{
	"wallet.send_outputs":             {walletSession, "Wallet.SendOutputs", walletSend(false)},
	"wallet.send_outputs_to_treasury": {walletSession, "Wallet.SendOutputsToTreasury", walletSend(true)},
	"wallet.new_unsigned_transaction": {walletSession, "Wallet.NewUnsignedTransaction", walletNewUnsignedTransaction},
	"wallet.publish_transaction":      {walletSession, "Wallet.PublishTransaction", walletPublishTransaction},
	"wallet.abandon_transaction":      {walletSession, "Wallet.AbandonTransaction", walletAbandonTransaction},
	"wallet.set_published":            {walletSession, "Wallet.SetPublished", walletSetPublished},
	"wallet.backend_published":        {walletSession, "recordingBackend.PublishTransactions (the calls recorded)", walletBackendPublished},
	"wallet.backend_fail_publish":     {walletSession, "recordingBackend.PublishTransactions (a failure queued)", walletBackendFailPublish},
}

// sendOutputArg is one output of a send or of new_unsigned_transaction:
// its value (any int64; CheckOutput judges it), the payment script of the
// address reference pay (resolved in the session, sessionAddress) or the
// hex script, and the script version (default 0).
type sendOutputArg struct {
	Value   int64           `json:"value"`
	Pay     json.RawMessage `json:"pay"`
	Script  *string         `json:"script"`
	Version *uint16         `json:"version"`
}

// sendOutputs reads the outputs argument. A malformed entry is a script
// fault; a derived address the wallet cannot resolve is the operation's
// result (sessionAddress).
func (r *runner) sendOutputs(a *opArgs) ([]*wire.TxOut, error) {
	var outs []sendOutputArg
	if err := a.decode("outputs", &outs); err != nil {
		return nil, err
	}
	type pending struct {
		raw  json.RawMessage
		what string
	}
	txOuts := make([]*wire.TxOut, len(outs))
	pays := make([]pending, len(outs))
	for i := range outs {
		o := &outs[i]
		what := fmt.Sprintf("%s output %d", a.op, i)
		payWhat := what + " pay"
		if (o.Pay == nil) == (o.Script == nil) {
			return nil, scriptErrorf("%s: an output needs exactly one of pay, script", what)
		}
		out := &wire.TxOut{Value: o.Value}
		if o.Version != nil {
			out.Version = *o.Version
		}
		if o.Script != nil {
			s, err := hex.DecodeString(*o.Script)
			if err != nil {
				return nil, scriptErrorf("%s: script is not hex", what)
			}
			out.PkScript = s
		} else {
			pays[i] = pending{o.Pay, payWhat}
		}
		txOuts[i] = out
	}
	// Every argument is read before a derived address resolves through
	// the wallet (its error is the operation's result and must not hide a
	// malformed argument).
	for i, p := range pays {
		if p.raw == nil {
			continue
		}
		addr, err := r.sessionAddress(p.raw, p.what)
		if err != nil {
			return nil, err
		}
		_, txOuts[i].PkScript = addr.PaymentScript()
	}
	return txOuts, nil
}

// sessionBackend is the recording backend wallet.open installed, or nil
// with no backend; any other backend is a runner fault.
func (r *runner) sessionBackend(op string) (*recordingBackend, error) {
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, nil
	}
	b, ok := n.(*recordingBackend)
	if !ok {
		return nil, &runnerFault{op + ": a backend wallet.open did not install"}
	}
	return b, nil
}

// backendMark is where the recording backend's records stood before a
// call: what callRecord reports is what was recorded after it.
type backendMark struct {
	b         *recordingBackend
	published int
	loads     int
}

func markBackend(b *recordingBackend) backendMark {
	m := backendMark{b: b}
	if b != nil {
		b.mu.Lock()
		m.published, m.loads = len(b.published), len(b.loads)
		b.mu.Unlock()
	}
	return m
}

// callRecord is the backend's records since the mark: "published", each
// PublishTransactions call as the list of its transactions' hex, calls in
// order, and "loads", the LoadTxFilter calls in
// wallet.load_active_data_filters' order and shape (ops_wallet_watch.go).
// With no backend both are empty.
func (m backendMark) callRecord() (published []any, loads []any) {
	if m.b == nil {
		return []any{}, []any{}
	}
	m.b.mu.Lock()
	calls := append([][]*wire.MsgTx(nil), m.b.published[m.published:]...)
	ls := append([]filterLoad(nil), m.b.loads[m.loads:]...)
	m.b.mu.Unlock()
	return publishedValue(calls), filterLoadsValue(ls)
}

func publishedValue(calls [][]*wire.MsgTx) []any {
	out := make([]any, len(calls))
	for i, txs := range calls {
		hexes := make([]any, len(txs))
		for k, tx := range txs {
			hexes[k] = serializeTx(tx)
		}
		out[i] = hexes
	}
	return out
}

// labelTx records tx under label as tx.build records a transaction, the
// injected clock as its received time. An empty label records nothing.
func (r *runner) labelTx(label string, tx *wire.MsgTx) error {
	if label == "" {
		return nil
	}
	rec, err := udb.NewTxRecordFromMsgTx(tx, time.Unix(seam.Unix(), 0))
	if err != nil {
		return err
	}
	r.txs[label] = rec
	return nil
}

// optLabel reads the optional label a result's transaction is recorded
// under; a label already used is a script fault.
func (r *runner) optLabel(a *opArgs) (string, error) {
	label, err := a.optStr("label", "")
	if err != nil {
		return "", err
	}
	if _, dup := r.txs[label]; label != "" && dup {
		return "", scriptErrorf("%s: label %q already used", a.op, label)
	}
	return label, nil
}

// walletSend is wallet.send_outputs and wallet.send_outputs_to_treasury
// {outputs, account, change_account?, minconf, rand?, label?}: one
// SendOutputs or SendOutputsToTreasury call, change_account defaulting to
// account. The record is {hash, published, loads}: the hash the call
// returns and the backend's records during the call (callRecord). A failed
// call's record is its error; the publish it made before failing, if any,
// is reported by the next wallet.backend_published. With label, the
// published transaction whose hash the call returned is recorded under it.
func walletSend(treasury bool) func(r *runner, c *opCtx, a *opArgs) (any, error) {
	return func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		changeAcct, err := a.optU32("change_account", acct)
		if err != nil {
			return nil, err
		}
		minConf, err := a.i32("minconf")
		if err != nil {
			return nil, err
		}
		label, err := r.optLabel(a)
		if err != nil {
			return nil, err
		}
		pin, err := streamKey(a)
		if err != nil {
			return nil, err
		}
		outs, err := r.sendOutputs(a)
		if err != nil {
			return nil, err
		}
		b, err := r.sessionBackend(a.op)
		if err != nil {
			return nil, err
		}
		mark := markBackend(b)
		pin()
		send := r.session.SendOutputs
		if treasury {
			send = r.session.SendOutputsToTreasury
		}
		hash, err := send(r.ctx, outs, acct, changeAcct, minConf)
		if err != nil {
			return nil, err
		}
		published, loads := mark.callRecord()
		if label != "" {
			tx := mark.publishedTx(hash)
			if tx == nil {
				return nil, &runnerFault{a.op + ": label: the backend holds no published transaction " + hash.String()}
			}
			if err := r.labelTx(label, tx); err != nil {
				return nil, err
			}
		}
		return map[string]any{"hash": hash.String(), "published": published, "loads": loads}, nil
	}
}

// publishedTx is the transaction with hash among those published since
// the mark, or nil.
func (m backendMark) publishedTx(hash *chainhash.Hash) *wire.MsgTx {
	if m.b == nil {
		return nil
	}
	m.b.mu.Lock()
	defer m.b.mu.Unlock()
	for _, txs := range m.b.published[m.published:] {
		for _, tx := range txs {
			if tx.TxHash() == *hash {
				return tx
			}
		}
	}
	return nil
}

// scriptChangeSource is dcrwallet's RPC servers' change source of a fixed
// script (internal/rpc/jsonrpc/methods.go:5220-5231 and
// internal/rpc/rpcserver/server.go:934-947, the same type twice):
// ScriptSize is the script's length.
type scriptChangeSource struct {
	version uint16
	script  []byte
}

func (s *scriptChangeSource) Script() ([]byte, uint16, error) { return s.script, s.version, nil }
func (s *scriptChangeSource) ScriptSize() int                 { return len(s.script) }

// walletNewUnsignedTransaction is wallet.new_unsigned_transaction
// {outputs, relay_fee, account, minconf, algo?, change?, change_script?,
// change_version?, change_addr?, rand?, label?}: one NewUnsignedTransaction
// call with no input source (the wallet's, asked as algo says: "default",
// the default, or "all") and the change source change names: "default"
// (the default, nil: the wallet's p2PKHChangeSource), "script" (a
// scriptChangeSource of change_script hex and change_version, default 0)
// or "address" (a scriptChangeSource of the payment script of change_addr,
// resolved in the session, as makeScriptChangeSource builds one). The
// record is {tx, hash, changeindex, totalinput, prevscripts,
// estimatedsize}: the AuthoredTx's fields. With label, the unsigned
// transaction is recorded under it, for wallet.sign_transaction.
func walletNewUnsignedTransaction(r *runner, c *opCtx, a *opArgs) (any, error) {
	fee, err := a.int64v("relay_fee")
	if err != nil {
		return nil, err
	}
	acct, err := a.u32("account")
	if err != nil {
		return nil, err
	}
	minConf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	algoName, err := a.optStr("algo", "default")
	if err != nil {
		return nil, err
	}
	var algo wallet.OutputSelectionAlgorithm
	switch algoName {
	case "default":
		algo = wallet.OutputSelectionAlgorithmDefault
	case "all":
		algo = wallet.OutputSelectionAlgorithmAll
	default:
		return nil, scriptErrorf("%s: algo must be default or all", a.op)
	}
	changeName, err := a.optStr("change", "default")
	if err != nil {
		return nil, err
	}
	var change txauthor.ChangeSource
	var changeAddr json.RawMessage
	switch changeName {
	case "default":
		if a.has("change_script") || a.has("change_version") || a.has("change_addr") {
			return nil, scriptErrorf("%s: change_script, change_version and change_addr need change script or address", a.op)
		}
	case "script":
		s, err := a.hexBytes("change_script")
		if err != nil {
			return nil, err
		}
		ver, err := a.optU32("change_version", 0)
		if err != nil {
			return nil, err
		}
		if ver > 0xffff {
			return nil, scriptErrorf("%s: change_version must be a uint16", a.op)
		}
		if a.has("change_addr") {
			return nil, scriptErrorf("%s: change_addr needs change address", a.op)
		}
		change = &scriptChangeSource{version: uint16(ver), script: s}
	case "address":
		raw, ok := a.raw("change_addr")
		if !ok {
			return nil, scriptErrorf("%s: missing argument %q", a.op, "change_addr")
		}
		if a.has("change_script") || a.has("change_version") {
			return nil, scriptErrorf("%s: change_script and change_version need change script", a.op)
		}
		changeAddr = raw
	default:
		return nil, scriptErrorf("%s: change must be default, script or address", a.op)
	}
	label, err := r.optLabel(a)
	if err != nil {
		return nil, err
	}
	pin, err := streamKey(a)
	if err != nil {
		return nil, err
	}
	outs, err := r.sendOutputs(a)
	if err != nil {
		return nil, err
	}
	if changeAddr != nil {
		addr, err := r.sessionAddress(changeAddr, a.op+" change_addr")
		if err != nil {
			return nil, err
		}
		ver, script := addr.PaymentScript()
		change = &scriptChangeSource{version: ver, script: script}
	}
	pin()
	atx, err := r.session.NewUnsignedTransaction(r.ctx, outs, dcrutil.Amount(fee), acct, minConf,
		algo, change, nil)
	if err != nil {
		return nil, err
	}
	prev := make([]any, len(atx.PrevScripts))
	for i, s := range atx.PrevScripts {
		prev[i] = hexStr(s)
	}
	if err := r.labelTx(label, atx.Tx); err != nil {
		return nil, err
	}
	return map[string]any{
		"tx":            serializeTx(atx.Tx),
		"hash":          atx.Tx.TxHash().String(),
		"changeindex":   atx.ChangeIndex,
		"totalinput":    int64(atx.TotalInput),
		"prevscripts":   prev,
		"estimatedsize": atx.EstimatedSignedSerializeSize,
	}, nil
}

// walletPublishTransaction is wallet.publish_transaction {tx}: one
// PublishTransaction call with the labelled transaction and the session's
// backend. With no backend the record is NetworkBackend's error (kind
// NoPeers), as dcrwallet's callers return it before calling (Go's
// PublishTransaction would call through the nil interface). The record is
// {hash, published, loads}, as walletSend's.
func walletPublishTransaction(r *runner, c *opCtx, a *opArgs) (any, error) {
	rec, err := r.argTx(a, "tx")
	if err != nil {
		return nil, err
	}
	n, err := r.session.NetworkBackend()
	if err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	tx := rec.MsgTx
	mark := markBackend(b)
	hash, err := r.session.PublishTransaction(r.ctx, &tx, n)
	if err != nil {
		return nil, err
	}
	published, loads := mark.callRecord()
	return map[string]any{"hash": hash.String(), "published": published, "loads": loads}, nil
}

// walletAbandonTransaction is wallet.abandon_transaction {hash}: one
// AbandonTransaction call (a hash, or a transaction label).
func walletAbandonTransaction(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "hash")
	if err != nil {
		return nil, err
	}
	return nil, r.session.AbandonTransaction(r.ctx, &h)
}

// walletSetPublished is wallet.set_published {hash, published}: one
// SetPublished call.
func walletSetPublished(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "hash")
	if err != nil {
		return nil, err
	}
	p, err := a.boolean("published")
	if err != nil {
		return nil, err
	}
	return nil, r.session.SetPublished(r.ctx, &h, p)
}

// walletBackendPublished is wallet.backend_published: every
// PublishTransactions call the recording backend took since the session's
// wallet.open or the previous wallet.backend_published, failed ones
// included, in publishedValue's shape. With no backend the record is
// NetworkBackend's error (kind NoPeers).
func walletBackendPublished(r *runner, c *opCtx, a *opArgs) (any, error) {
	if _, err := r.session.NetworkBackend(); err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	b.mu.Lock()
	calls := append([][]*wire.MsgTx(nil), b.published[b.reportedPublished:]...)
	b.reportedPublished = len(b.published)
	b.mu.Unlock()
	return publishedValue(calls), nil
}

// walletBackendFailPublish is wallet.backend_fail_publish {kind?, text}:
// queues errors.E(kind, text) (kind a Go kind name, "Other" by default:
// then errors.E(text)) as the result of a later PublishTransactions call
// of the recording backend, failures answered in the order queued. With no
// backend the record is NetworkBackend's error (kind NoPeers).
func walletBackendFailPublish(r *runner, c *opCtx, a *opArgs) (any, error) {
	kindName, err := a.optStr("kind", "Other")
	if err != nil {
		return nil, err
	}
	text, err := a.str("text")
	if err != nil {
		return nil, err
	}
	kind := -1
	for i, k := range kindNames {
		if k == kindName {
			kind = i
		}
	}
	if kind < 0 {
		return nil, scriptErrorf("%s: unknown kind %q", a.op, kindName)
	}
	if _, err := r.session.NetworkBackend(); err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	var fail error
	if kind == 0 {
		fail = errors.E(text)
	} else {
		fail = errors.E(errors.Kind(kind), text)
	}
	b.mu.Lock()
	b.publishFailures = append(b.publishFailures, fail)
	b.mu.Unlock()
	return nil, nil
}
