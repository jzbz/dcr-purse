// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package wallet

// This file is not a copy of dcrwallet's. It is the runner's own file in
// the wallet copy, named in the own list of the copy's entry in copySpecs
// (tools/oracle/cmd/oprunner/copies_test.go), and it exports private
// functions of the copied package to the operation-script runner as test
// helpers (docs/specs/23-upstream-tests-oracle-plan.md section 5.5.3,
// dated note of 2026-12-02; docs/PHASE4-QUESTIONS.md OQ9 (a)). A helper
// only calls into the copied code and reads what it returns; no copied
// file changes, so TestCopiesAreVerbatim still holds every copied file to
// the module cache, and TestCopiesDrawOnlyThroughTheSeams scans this file
// with the copies (it holds no clock read, randomness source or processor
// count). A pin move leaves the file alone: PURSE_REGEN_COPIES rewrites
// only the copied files, and a changed signature of a function called here
// fails the build until the helper is read again against the new code;
// the statements NeededPerTicket repeats are held to the copy's by
// TestNeededPerTicketRepeatsPurchaseTickets (ops_wallet_split_test.go).

import (
	"context"

	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/txsizes"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/wire"
)

// IndividualSplit calls individualSplit (wallet/createtx.go:1095-1150 at
// the pin) with req and neededPerTicket and returns what it returns. The
// fields of req it reads are Count, SourceAccount, ChangeAccount, MinConf
// and DontSignTx.
func (w *Wallet) IndividualSplit(ctx context.Context, req *PurchaseTicketsRequest,
	neededPerTicket dcrutil.Amount) (*wire.MsgTx, []int, error) {

	return w.individualSplit(ctx, req, neededPerTicket)
}

// NeededPerTicket is the amount purchaseTickets passes individualSplit as
// neededPerTicket for ticketPrice: the statements of
// wallet/createtx.go:1217-1242 at the pin, which are inline in
// purchaseTickets and so cannot be called, repeated here unchanged but for
// their comments (the ticket fee at the wallet's relay fee for a solo
// ticket's estimated size, plus the price).
func (w *Wallet) NeededPerTicket(ticketPrice dcrutil.Amount) dcrutil.Amount {
	const stakeSubmissionPkScriptSize = txsizes.P2PKHPkScriptSize + 1

	var neededPerTicket dcrutil.Amount
	var estSize int
	ticketRelayFee := w.RelayFee()

	inSizes := []int{txsizes.RedeemP2PKHSigScriptSize}
	outSizes := []int{stakeSubmissionPkScriptSize,
		txsizes.TicketCommitmentScriptSize, txsizes.P2PKHPkScriptSize + 1}
	estSize = txsizes.EstimateSerializeSizeFromScriptSizes(inSizes,
		outSizes, 0)

	ticketFee := txrules.FeeForSerializeSize(ticketRelayFee, estSize)
	neededPerTicket = ticketFee + ticketPrice
	return neededPerTicket
}
