// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's unmined record path (docs/adr/0002-operation-script-
// format.md, addendum "The wallet's unmined record path"; brief Phase 4,
// slice P4, OQ2 (a)): wallet.add_transaction {tx} calls the copied
// package's Wallet.AddTransaction (wallet/chainntfns.go:318-436) once with
// the labelled transaction and a nil block hash, so the header-less branch
// of processTransactionRecord (:438-676) runs: InsertMemPoolTx, the lock set
// removals, the P2SH multisig signature scripts' imports and filter loads,
// SpendMultisigOut, AddCredit and AddTicketCommitment for owned outputs with
// markUsedAddress, AddMultisigOut, RedeemTicketCommitments, the unmined
// transaction notification, and, after the commit, watchHDAddrs (not a
// first watch) and the filter load of the outpoints to watch.
//
// The received time is the copy's seam.Now(), the injected clock, as every
// other record the session writes. The recently published set is empty:
// nothing in the vocabulary publishes. The notification server has no
// client in the runner, so notifyUnminedTransaction returns before it
// reads anything (wallet/notifications.go:235-238); purse-wallet's
// notification sink is checked by the Rust runner alone until Phase 5.
//
// The record is the list of LoadTxFilter calls the recording backend took
// during the call, in the order and shape of wallet.load_active_data_filters
// (ops_wallet_watch.go): the imported scripts' address loads, watchHDAddrs'
// loads and the outpoint load. With no backend, Go's AddTransaction makes
// no call and returns nil; the record is then the empty list. A failing
// call's record is its error; the loads it made before failing (an
// imported script's, which outlives the rolled-back transaction, QK-0802)
// are reported by the next wallet.backend_filter_loads, which reports every
// call of this operation again, as it does wallet.load_active_data_filters'.
//
// AddTransaction draws only where Manager.ImportScript seals an imported
// multisig script's hash under the public crypto key
// (wallet/chainntfns.go:506, wallet/udb/addressmanager.go:1367): each seal
// draws a 24-byte nonce, also when the transaction then rolls back (QK-0802's
// DoubleSpend, for one). Nothing else on the path draws: the store writes
// and the address manager's lookups and syncs read no stream, and
// wallet.Open has cached every account whose load would draw a hasher key.
// check_wallet_draws holds the count to the Rust runner's.

func init() {
	for name, def := range walletUnminedOps {
		ops[name] = def
	}
}

var walletUnminedOps = map[string]opDef{
	"wallet.add_transaction": {walletSession, "Wallet.AddTransaction", walletAddTransaction},
}

// walletAddTransaction is wallet.add_transaction {tx}: one AddTransaction
// call with the label's transaction and a nil block hash.
func walletAddTransaction(r *runner, c *opCtx, a *opArgs) (any, error) {
	rec, err := r.argTx(a, "tx")
	if err != nil {
		return nil, err
	}
	var b *recordingBackend
	before := 0
	if n, err := r.session.NetworkBackend(); err == nil {
		var ok bool
		if b, ok = n.(*recordingBackend); !ok {
			return nil, &runnerFault{"wallet.add_transaction: a backend wallet.open did not install"}
		}
		b.mu.Lock()
		before = len(b.loads)
		b.mu.Unlock()
	}
	if err := r.session.AddTransaction(r.ctx, &rec.MsgTx, nil); err != nil {
		return nil, err
	}
	if b == nil {
		return []any{}, nil
	}
	b.mu.Lock()
	loads := append([]filterLoad(nil), b.loads[before:]...)
	b.mu.Unlock()
	return filterLoadsValue(loads), nil
}
