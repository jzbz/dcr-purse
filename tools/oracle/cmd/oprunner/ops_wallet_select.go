// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's input selection (docs/adr/0002-operation-script-format.md,
// addendum "The wallet's input selection"): Wallet.SelectInputs
// (wallet/utxos.go:20-52) and Wallet.ReserveOutputsForAmount
// (wallet/createtx.go:1670-1701, which runs findEligibleOutputsAmount,
// :1827-1987), each one call on the wallet copy. Both draw from the seeded
// stream: SelectInputs through the store's input source (RandomUTXO and
// ShuffleSlice, wallet/udb/txmined.go:2358-2422, 3169), and
// ReserveOutputsForAmount through RandomUTXO's tries and the scan's
// rand.ShuffleSlice (wallet/createtx.go:1916, 1957). Each takes the
// optional "rand" key of the random store operations (streamKey,
// ops_store.go), which restarts the stream under it right before the call,
// so their ~r values and drawn are comparable with the Rust runner's
// exactly.
//
// The package exposes no direct path to findEligibleOutputs or
// reserveOutputs: the first is reached only through compressWallet
// (Consolidate, which needs a network backend and signs) and the second
// only when a ticket purchase meets InsufficientBalance; neither is in the
// vocabulary, and purse-wallet's tests hold them to a model of Go's rules.

import (
	"github.com/decred/dcrd/dcrutil/v4"
)

func init() {
	for name, def := range walletSelectOps {
		ops[name] = def
	}
}

var walletSelectOps = map[string]opDef{
	"wallet.select_inputs":              {walletSession, "Wallet.SelectInputs", walletSelectInputs},
	"wallet.reserve_outputs_for_amount": {walletSession, "Wallet.ReserveOutputsForAmount", walletReserveOutputsForAmount},
}

// walletSelectInputs is wallet.select_inputs {target, account, minconf,
// rand?}: one SelectInputs call, its InputDetail as store.select_inputs
// writes one selection, {amount, inputs} under "selection~r", each input
// {outpoint, value, script, redeemsize}. A total short of the target is
// not an error in Go, so the amount shows it.
func walletSelectInputs(r *runner, c *opCtx, a *opArgs) (any, error) {
	target, err := a.int64v("target")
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
	pin, err := streamKey(a)
	if err != nil {
		return nil, err
	}
	pin()
	d, err := r.session.SelectInputs(r.ctx, dcrutil.Amount(target), acct, minConf)
	if err != nil {
		return nil, err
	}
	ins := []any{}
	for i, in := range d.Inputs {
		ins = append(ins, map[string]any{
			"outpoint": outpointValue(&in.PreviousOutPoint), "value": in.ValueIn,
			"script": hexStr(d.Scripts[i]), "redeemsize": d.RedeemScriptSizes[i],
		})
	}
	return map[string]any{"selection~r": map[string]any{"amount": int64(d.Amount), "inputs": ins}}, nil
}

// walletReserveOutputsForAmount is wallet.reserve_outputs_for_amount
// {account, amount, minconf, rand?}: one ReserveOutputsForAmount call, its
// Inputs in Go's order under "inputs~r", each {outpoint, value, version,
// pkscript}. The outputs it returns stay in the outpoint lock set, as Go
// leaves them for the caller to unlock; wallet.locked_outpoint and
// wallet.locked_outpoints show them.
func walletReserveOutputsForAmount(r *runner, c *opCtx, a *opArgs) (any, error) {
	acct, err := a.u32("account")
	if err != nil {
		return nil, err
	}
	amount, err := a.int64v("amount")
	if err != nil {
		return nil, err
	}
	minConf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	pin, err := streamKey(a)
	if err != nil {
		return nil, err
	}
	pin()
	got, err := r.session.ReserveOutputsForAmount(r.ctx, acct, dcrutil.Amount(amount), minConf)
	if err != nil {
		return nil, err
	}
	out := []any{}
	for i := range got {
		in := &got[i]
		out = append(out, map[string]any{
			"outpoint": outpointValue(&in.OutPoint), "value": in.PrevOut.Value,
			"version": in.PrevOut.Version, "pkscript": hexStr(in.PrevOut.PkScript),
		})
	}
	return map[string]any{"inputs~r": out}, nil
}
