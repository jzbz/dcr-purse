// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's individual split transaction (docs/adr/0002-
// operation-script-format.md, addendum "The wallet's individual split
// transactions"; brief Phase 4, slice P9; docs/PHASE4-QUESTIONS.md OQ9
// (a)): wallet.individual_split, one call of individualSplit
// (wallet/createtx.go:1095-1150 at the pin) on the wallet copy with the
// session's network backend. individualSplit is private, so the call goes
// through the copy's test helper Wallet.IndividualSplit
// (internal/wallet/purse_helpers.go, the runner's own file in the copy,
// which copies_test.go permits by name); with ticket_price, the per-ticket
// amount is the helper Wallet.NeededPerTicket, purchaseTickets' statements
// of wallet/createtx.go:1217-1242 repeated unchanged. Nothing of
// makeTicket, mixedSplit or purchaseTickets runs.
//
// individualSplit takes the source account's next internal address under
// the wrap gap policy (NewInternalAddress, its own write transaction),
// builds count outputs of the per-ticket amount to it, and runs authorTx
// (:388-502) with no change position drawn, then, unless dont_sign_tx,
// recordAuthoredTx (:510-540) and publishAndWatch (:331-365). Draws: only
// the store's input source (RandomUTXO and ShuffleSlice,
// wallet/udb/txmined.go); the operation takes the optional "rand" key of
// the random store operations (streamKey, ops_store.go), which restarts
// the stream under it right before the call. The record path reads the
// injected clock (createtx.go:511, seam.Now() in the copy). With
// dont_sign_tx, the change row authorTx deferred is never written
// (QK-0272): the copy runs Go's code as it is.

import (
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletSplitOps {
		ops[name] = def
	}
}

var walletSplitOps = map[string]opDef{
	"wallet.individual_split": {walletSession, "Wallet.individualSplit (the copy's helper Wallet.IndividualSplit; with ticket_price, Wallet.NeededPerTicket)", walletIndividualSplit},
}

// walletIndividualSplit is wallet.individual_split {count, source_account,
// change_account?, minconf, dont_sign_tx?, needed | ticket_price, rand?,
// label?}: one individualSplit call with a PurchaseTicketsRequest of Count
// (Go's int: any int64 on the 64-bit platforms the differential runs on,
// docs/specs/23), SourceAccount, ChangeAccount (default source_account),
// MinConf and DontSignTx (default false), every other field zero, which
// individualSplit does not read. The per-ticket amount is needed (any
// int64; nothing checks the outputs) or, with ticket_price, what
// purchaseTickets computes from that price at the wallet's relay fee. The
// record is {tx, hash, outindexes, needed, published, loads}: the
// transaction returned (unsigned with dont_sign_tx), its hash, the split
// outputs' indexes (an empty list for Go's nil), the per-ticket amount and
// the backend's records during the call (callRecord). A failed call's
// record is its error; with label, a call that fails after handing its
// transaction to PublishTransactions records the transaction it handed
// there under the label all the same (as walletCreateMultisigTx does), and
// a successful one records the transaction returned.
func walletIndividualSplit(r *runner, c *opCtx, a *opArgs) (any, error) {
	count, err := a.int64v("count")
	if err != nil {
		return nil, err
	}
	src, err := a.u32("source_account")
	if err != nil {
		return nil, err
	}
	change, err := a.optU32("change_account", src)
	if err != nil {
		return nil, err
	}
	minConf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	dontSign, err := a.optBool("dont_sign_tx", false)
	if err != nil {
		return nil, err
	}
	if a.has("needed") == a.has("ticket_price") {
		return nil, scriptErrorf("%s: needs exactly one of needed, ticket_price", a.op)
	}
	var needed dcrutil.Amount
	if a.has("needed") {
		v, err := a.int64v("needed")
		if err != nil {
			return nil, err
		}
		needed = dcrutil.Amount(v)
	} else {
		v, err := a.int64v("ticket_price")
		if err != nil {
			return nil, err
		}
		needed = r.session.NeededPerTicket(dcrutil.Amount(v))
	}
	label, err := r.optLabel(a)
	if err != nil {
		return nil, err
	}
	pin, err := streamKey(a)
	if err != nil {
		return nil, err
	}
	b, err := r.sessionBackend(a.op)
	if err != nil {
		return nil, err
	}
	req := &wallet.PurchaseTicketsRequest{
		Count:         int(count),
		SourceAccount: src,
		ChangeAccount: change,
		MinConf:       minConf,
		DontSignTx:    dontSign,
	}
	mark := markBackend(b)
	pin()
	tx, outIndexes, err := r.session.IndividualSplit(r.ctx, req, needed)
	if err != nil {
		if handed := mark.lastPublished(); label != "" && handed != nil {
			if lerr := r.labelTx(label, handed); lerr != nil {
				return nil, lerr
			}
		}
		return nil, err
	}
	published, loads := mark.callRecord()
	if err := r.labelTx(label, tx); err != nil {
		return nil, err
	}
	indexes := make([]any, len(outIndexes))
	for i, x := range outIndexes {
		indexes[i] = x
	}
	return map[string]any{
		"tx":         serializeTx(tx),
		"hash":       tx.TxHash().String(),
		"outindexes": indexes,
		"needed":     int64(needed),
		"published":  published,
		"loads":      loads,
	}, nil
}
