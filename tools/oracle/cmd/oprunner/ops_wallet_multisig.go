// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's legacy multisig and consolidation paths and the
// multisig output helpers (docs/adr/0002-operation-script-format.md,
// addendum "The wallet's multisig and consolidation paths"; brief Phase 4,
// slice P7), each one call on the wallet copy:
//
//   - wallet.create_multisig_tx: CreateMultisigTx (wallet/wallet.go:
//     1543-1547), txToMultisig and txToMultisigInternal
//     (wallet/createtx.go:544-724) with the session's network backend;
//   - wallet.consolidate: Consolidate (wallet/wallet.go:1539-1541),
//     compressWallet and compressWalletInternal (wallet/createtx.go:
//     769-920);
//   - wallet.fetch_p2sh_multisig_output: FetchP2SHMultiSigOutput
//     (wallet/multisig.go:19-74);
//   - wallet.prepare_redeem_multisig_out_tx_output:
//     PrepareRedeemMultiSigOutTxOutput (wallet/multisig.go:76-101) on a
//     copy of a labelled transaction.
//
// One operation calls nothing in the wallet and scripts the recording
// backend: wallet.backend_fail_filter_load queues a failure for a later
// LoadTxFilter call, which the call records and then returns, as
// purse-wallet's ScriptedBackend does with a scripted filter-load result.
// txToMultisig's filter load of the P2SH address is one of the two steps
// after its publish that a script can make fail, and this operation is how
// a script fails it. The other, the multisig output's row, fails with no
// fault injected for a script AddMultisigOut refuses, a threshold of 0 or
// more than 16 keys (QK-0807), and otherwise only on a store fault. The
// scripts reach QK-0793 both ways.
//
// Draws: wallet.create_multisig_tx draws from the seeded stream in the
// store's selection (findEligibleOutputsAmount's RandomUTXO and
// ShuffleSlice, wallet/udb/txmined.go) and then, when the multisig script
// is new, in Manager.ImportScript, which seals the script hash under the
// public crypto key with a 24-byte nonce (wallet/udb/addressmanager.go:
// 1367), also when the transaction then rolls back. compressWallet's
// selection reads the unspent outputs in key order and draws nothing;
// signing (RFC 6979), the change sources, the record and the publish draw
// nothing; the two helpers draw nothing. Each of the four takes the
// optional "rand" key of the random store operations (streamKey,
// ops_store.go), which restarts the stream under it right before the call;
// the Rust runner restarts its shared stream there too, so the manager's
// draws follow the selection's in one stream on both sides.
//
// The record paths read the injected clock (insertIntoTxMgr and
// insertMultisigOutIntoTxMgr, wallet/createtx.go:254 and :310, seam.Now()
// in the copy). The wallet copy runs Go's code as it is at the pin: the
// multisig send records only its multisig output's row, and a failure
// after either publish rolls the write transaction back. purse-wallet
// departs from both (OQ5 (b), OQ7 (c); PARITY.md); the Rust differential
// shows Go's state beside dcr-purse's where they differ.

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"

	"decred.org/dcrwallet/v5/errors"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletMultisigOps {
		ops[name] = def
	}
}

var walletMultisigOps = map[string]opDef{
	"wallet.create_multisig_tx":                    {walletSession, "Wallet.CreateMultisigTx", walletCreateMultisigTx},
	"wallet.consolidate":                           {walletSession, "Wallet.Consolidate", walletConsolidate},
	"wallet.fetch_p2sh_multisig_output":            {walletSession, "Wallet.FetchP2SHMultiSigOutput", walletFetchP2SHMultisigOutput},
	"wallet.prepare_redeem_multisig_out_tx_output": {walletSession, "Wallet.PrepareRedeemMultiSigOutTxOutput", walletPrepareRedeemMultisigOutTxOutput},
	"wallet.backend_fail_filter_load":              {walletSession, "recordingBackend.LoadTxFilter (a failure queued)", walletBackendFailFilterLoad},
}

// sessionPubKeys reads the pubkeys argument: each entry the hex of a
// serialized public key, or a derived reference {acct, branch, index},
// the child's compressed public key read through Wallet.AccountXpub as
// sessionAddress reads a derived address (its error, an account that does
// not exist for example, is the operation's result). Every entry is read
// before a derived one resolves.
func (r *runner) sessionPubKeys(a *opArgs) ([][]byte, error) {
	var raws []json.RawMessage
	if err := a.decode("pubkeys", &raws); err != nil {
		return nil, err
	}
	type derived struct {
		Acct   *uint32 `json:"acct"`
		Branch *uint32 `json:"branch"`
		Index  *uint32 `json:"index"`
	}
	keys := make([][]byte, len(raws))
	refs := make([]*derived, len(raws))
	for i, raw := range raws {
		what := fmt.Sprintf("%s pubkeys %d", a.op, i)
		var s string
		if json.Unmarshal(raw, &s) == nil {
			k, err := hex.DecodeString(s)
			if err != nil {
				return nil, scriptErrorf("%s: not hex", what)
			}
			keys[i] = k
			continue
		}
		var d derived
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&d); err != nil || d.Acct == nil || d.Branch == nil || d.Index == nil {
			return nil, scriptErrorf("%s: a public key is hex or {acct, branch, index}", what)
		}
		refs[i] = &d
	}
	for i, d := range refs {
		if d == nil {
			continue
		}
		what := fmt.Sprintf("%s pubkeys %d", a.op, i)
		xpub, err := r.session.AccountXpub(r.ctx, *d.Acct)
		if err != nil {
			return nil, resolveErr(what, "AccountXpub", err)
		}
		branch, err := xpub.Child(*d.Branch)
		if err != nil {
			return nil, resolveErr(what, fmt.Sprintf("Child(%d)", *d.Branch), err)
		}
		child, err := branch.Child(*d.Index)
		if err != nil {
			return nil, resolveErr(what, fmt.Sprintf("Child(%d)", *d.Index), err)
		}
		keys[i] = child.SerializedPubKey()
	}
	return keys, nil
}

// walletCreateMultisigTx is wallet.create_multisig_tx {account, amount,
// pubkeys, nrequired, minconf, rand?, label?}: one CreateMultisigTx call,
// nrequired an int8. The record is {tx, hash, address, script, changeaddr,
// changeindex, fee, published, loads}: the CreatedTx's transaction and its
// change fields as Go sets them (nil, -1 and 0 whatever the transaction
// holds), the P2SH address, the multisig script, and the backend's records
// during the call (callRecord). A failed call's record is its error; the
// publish and the filter load it made before failing are reported by the
// next wallet.backend_published and wallet.backend_filter_loads. With
// label, the transaction is recorded under it; a call that fails after
// handing its transaction to PublishTransactions (the publish failing, or
// a step after it) records the transaction it handed there under the label
// all the same, so a script can give it to wallet.add_transaction.
func walletCreateMultisigTx(r *runner, c *opCtx, a *opArgs) (any, error) {
	acct, err := a.u32("account")
	if err != nil {
		return nil, err
	}
	amount, err := a.int64v("amount")
	if err != nil {
		return nil, err
	}
	nRequired, err := a.ranged("nrequired", -128, 127)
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
	keys, err := r.sessionPubKeys(a)
	if err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	mark := markBackend(b)
	pin()
	created, addr, script, err := r.session.CreateMultisigTx(r.ctx, acct, dcrutil.Amount(amount),
		keys, int8(nRequired), minConf)
	if err != nil {
		if tx := mark.lastPublished(); label != "" && tx != nil {
			if lerr := r.labelTx(label, tx); lerr != nil {
				return nil, lerr
			}
		}
		return nil, err
	}
	published, loads := mark.callRecord()
	if err := r.labelTx(label, created.MsgTx); err != nil {
		return nil, err
	}
	var changeAddr any
	if created.ChangeAddr != nil {
		changeAddr = created.ChangeAddr.String()
	}
	return map[string]any{
		"tx":          serializeTx(created.MsgTx),
		"hash":        created.MsgTx.TxHash().String(),
		"address":     addr.String(),
		"script":      hexStr(script),
		"changeaddr":  changeAddr,
		"changeindex": created.ChangeIndex,
		"fee":         int64(created.Fee),
		"published":   published,
		"loads":       loads,
	}, nil
}

// walletConsolidate is wallet.consolidate {inputs, account, address?,
// rand?, label?}: one Consolidate call, inputs Go's int (any int64; a
// negative count makes Go's make panic, QK-0795), address resolved in the
// session (sessionAddress; absent, nil: a change address of the account).
// The record is {hash, published, loads}, as walletSend's. With label, the
// published transaction whose hash the call returned is recorded under
// it.
func walletConsolidate(r *runner, c *opCtx, a *opArgs) (any, error) {
	inputs, err := a.int64v("inputs")
	if err != nil {
		return nil, err
	}
	acct, err := a.u32("account")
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
	var addr stdaddr.Address
	if raw, ok := a.raw("address"); ok {
		addr, err = r.sessionAddress(raw, a.op+" address")
		if err != nil {
			return nil, err
		}
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	mark := markBackend(b)
	pin()
	hash, err := r.session.Consolidate(r.ctx, int(inputs), acct, addr)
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

// lastPublished is the first transaction of the last PublishTransactions
// call since the mark, or nil.
func (m backendMark) lastPublished() *wire.MsgTx {
	if m.b == nil {
		return nil
	}
	m.b.mu.Lock()
	defer m.b.mu.Unlock()
	calls := m.b.published[m.published:]
	if len(calls) == 0 || len(calls[len(calls)-1]) == 0 {
		return nil
	}
	return calls[len(calls)-1][0]
}

// p2shMultisigOutputValue encodes a P2SHMultiSigOutput.
func p2shMultisigOutputValue(m *wallet.P2SHMultiSigOutput) map[string]any {
	var redeemer any
	if m.Redeemer != nil {
		redeemer = map[string]any{"hash": m.Redeemer.TxHash.String(), "index": m.Redeemer.InputIndex}
	}
	return map[string]any{
		"outpoint":     outpointValue(&m.OutPoint),
		"amount":       int64(m.OutputAmount),
		"block":        map[string]any{"hash": m.ContainingBlock.Hash.String(), "height": m.ContainingBlock.Height},
		"address":      m.P2SHAddress.String(),
		"redeemscript": hexStr(m.RedeemScript),
		"m":            m.M,
		"n":            m.N,
		"redeemer":     redeemer,
	}
}

// walletFetchP2SHMultisigOutput is wallet.fetch_p2sh_multisig_output
// {outpoint, rand?}: one FetchP2SHMultiSigOutput call. The record is
// {outpoint, amount, block {hash, height}, address, redeemscript, m, n,
// redeemer}: redeemer null unless the output is spent, then {hash,
// index}.
func walletFetchP2SHMultisigOutput(r *runner, c *opCtx, a *opArgs) (any, error) {
	op, err := r.argOutpoint(a, "outpoint")
	if err != nil {
		return nil, err
	}
	pin, err := streamKey(a)
	if err != nil {
		return nil, err
	}
	pin()
	m, err := r.session.FetchP2SHMultiSigOutput(r.ctx, &op)
	if err != nil {
		return nil, err
	}
	return p2shMultisigOutputValue(m), nil
}

// walletPrepareRedeemMultisigOutTxOutput is
// wallet.prepare_redeem_multisig_out_tx_output {tx, amount, pay | script,
// rand?, label?}: one PrepareRedeemMultiSigOutTxOutput call on a copy of
// the labelled transaction (signTx), with a P2SHMultiSigOutput whose
// OutputAmount is amount (the one field the function reads) and the
// payment script of the address pay (resolved in the session) or the hex
// script. The record is {tx}: the copy after the call. With label, the
// copy is recorded under it, for wallet.sign_transaction.
func walletPrepareRedeemMultisigOutTxOutput(r *runner, c *opCtx, a *opArgs) (any, error) {
	tx, err := r.signTx(a)
	if err != nil {
		return nil, err
	}
	amount, err := a.int64v("amount")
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
	payRaw, hasPay := a.raw("pay")
	if hasPay == a.has("script") {
		return nil, scriptErrorf("%s: needs exactly one of pay, script", a.op)
	}
	var pkScript []byte
	if hasPay {
		addr, err := r.sessionAddress(payRaw, a.op+" pay")
		if err != nil {
			return nil, err
		}
		_, pkScript = addr.PaymentScript()
	} else {
		pkScript, err = a.hexBytes("script")
		if err != nil {
			return nil, err
		}
	}
	pin()
	out := &wallet.P2SHMultiSigOutput{OutputAmount: dcrutil.Amount(amount)}
	if err := r.session.PrepareRedeemMultiSigOutTxOutput(tx, out, &pkScript); err != nil {
		return nil, err
	}
	if err := r.labelTx(label, tx); err != nil {
		return nil, err
	}
	return map[string]any{"tx": serializeTx(tx)}, nil
}

// queuedFailure reads {kind?, text}: errors.E(kind, text), kind a Go kind
// name ("Other" by default: then errors.E(text)).
func queuedFailure(a *opArgs) (error, error) {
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
	if kind == 0 {
		return errors.E(text), nil
	}
	return errors.E(errors.Kind(kind), text), nil
}

// walletBackendFailFilterLoad is wallet.backend_fail_filter_load {kind?,
// text}: queues the failure queuedFailure reads as the result of a later
// LoadTxFilter call of the recording backend, failures answered in the
// order queued; the failing call is recorded too. With no backend the
// record is NetworkBackend's error (kind NoPeers).
func walletBackendFailFilterLoad(r *runner, c *opCtx, a *opArgs) (any, error) {
	fail, err := queuedFailure(a)
	if err != nil {
		return nil, err
	}
	if _, err := r.session.NetworkBackend(); err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	b.mu.Lock()
	b.loadFailures = append(b.loadFailures, fail)
	b.mu.Unlock()
	return nil, nil
}
