// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// Wallet-level query operations for Phase 5 Slice P3 (wallet accounts,
// balances, transactions, UTXOs, tickets, and stake info). All operations run
// inside a wallet session (`wallet.open` .. `wallet.close`) and are pure reads
// (no randomness draws, no database writes).

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"math"
	"sort"

	"decred.org/dcrwallet/v5/rpc/jsonrpc/types"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletQueryOps {
		ops[name] = def
	}
}

var walletQueryOps = map[string]opDef{
	"wallet.accounts":                        {walletSession, "Wallet.Accounts", walletAccounts},
	"wallet.account_balance":                 {walletSession, "Wallet.AccountBalance", walletAccountBalance},
	"wallet.account_balances":                {walletSession, "Wallet.AccountBalances", walletAccountBalances},
	"wallet.tx_block":                        {walletSession, "Wallet.TxBlock", walletTxBlock},
	"wallet.tx_confirms":                     {walletSession, "Wallet.TxConfirms", walletTxConfirms},
	"wallet.transaction_summary":             {walletSession, "Wallet.TransactionSummary", walletTransactionSummary},
	"wallet.get_transactions":                {walletSession, "Wallet.GetTransactions", walletGetTransactions},
	"wallet.get_transactions_by_hashes":      {walletSession, "Wallet.GetTransactionsByHashes", walletGetTransactionsByHashes},
	"wallet.list_since_block":                {walletSession, "Wallet.ListSinceBlock", walletListSinceBlock},
	"wallet.list_transactions":               {walletSession, "Wallet.ListTransactions", walletListTransactions},
	"wallet.list_all_transactions":           {walletSession, "Wallet.ListAllTransactions", walletListAllTransactions},
	"wallet.list_address_transactions":       {walletSession, "Wallet.ListAddressTransactions", walletListAddressTransactions},
	"wallet.list_transaction_details":        {walletSession, "Wallet.ListTransactionDetails", walletListTransactionDetails},
	"wallet.spender":                         {walletSession, "Wallet.Spender", walletSpender},
	"wallet.unmined_transactions":            {walletSession, "Wallet.UnminedTransactions", walletUnminedTransactions},
	"wallet.sorted_active_payment_addresses": {walletSession, "Wallet.SortedActivePaymentAddresses", walletSortedActivePaymentAddresses},
	"wallet.total_received_for_accounts":     {walletSession, "Wallet.TotalReceivedForAccounts", walletTotalReceivedForAccounts},
	"wallet.total_received_for_addr":         {walletSession, "Wallet.TotalReceivedForAddr", walletTotalReceivedForAddr},
	"wallet.output_info":                     {walletSession, "Wallet.OutputInfo", walletOutputInfo},
	"wallet.unspent_output":                  {walletSession, "Wallet.UnspentOutput", walletUnspentOutput},
	"wallet.list_unspent":                    {walletSession, "Wallet.ListUnspent", walletListUnspent},
	"wallet.get_ticket_info":                 {walletSession, "Wallet.GetTicketInfo", walletGetTicketInfo},
	"wallet.get_tickets":                     {walletSession, "Wallet.GetTickets", walletGetTickets},
	"wallet.for_unspent_unexpired_tickets":   {walletSession, "Wallet.ForUnspentUnexpiredTickets", walletForUnspentUnexpiredTickets},
	"wallet.stake_info":                      {walletSession, "Wallet.StakeInfo", walletStakeInfo},
}

func walletBalancesValue(b *wallet.Balances) map[string]any {
	return map[string]any{
		"account":                 b.Account,
		"immaturecoinbaserewards": int64(b.ImmatureCoinbaseRewards),
		"immaturestakegeneration": int64(b.ImmatureStakeGeneration),
		"lockedbytickets":         int64(b.LockedByTickets),
		"spendable":               int64(b.Spendable),
		"total":                   int64(b.Total),
		"votingauthority":         int64(b.VotingAuthority),
		"unconfirmed":             int64(b.Unconfirmed),
	}
}

func txSummaryTypeName(t wallet.TransactionType) string {
	switch t {
	case wallet.TransactionTypeRegular:
		return "regular"
	case wallet.TransactionTypeCoinbase:
		return "coinbase"
	case wallet.TransactionTypeTicketPurchase:
		return "ticket"
	case wallet.TransactionTypeVote:
		return "vote"
	case wallet.TransactionTypeRevocation:
		return "revocation"
	default:
		return "unknown"
	}
}

func txSummaryValue(s *wallet.TransactionSummary) map[string]any {
	if s == nil {
		return nil
	}
	inputs := make([]any, 0, len(s.MyInputs))
	for _, in := range s.MyInputs {
		inputs = append(inputs, map[string]any{
			"index":        in.Index,
			"prev_account": in.PreviousAccount,
			"prev_amount":  int64(in.PreviousAmount),
		})
	}
	outputs := make([]any, 0, len(s.MyOutputs))
	for _, out := range s.MyOutputs {
		addr := ""
		if out.Address != nil {
			addr = out.Address.String()
		}
		outputs = append(outputs, map[string]any{
			"index":    out.Index,
			"account":  out.Account,
			"internal": out.Internal,
			"amount":   int64(out.Amount),
			"address":  addr,
			"script":   hexStr(out.OutputScript),
		})
	}
	hash := ""
	if s.Hash != nil {
		hash = s.Hash.String()
	}
	return map[string]any{
		"hash":      hash,
		"tx":        hexStr(s.Transaction),
		"inputs":    inputs,
		"outputs":   outputs,
		"fee":       int64(s.Fee),
		"timestamp": s.Timestamp,
		"type":      txSummaryTypeName(s.Type),
	}
}

func ticketSummaryValue(s *wallet.TicketSummary) map[string]any {
	if s == nil {
		return nil
	}
	var spender any
	if s.Spender != nil {
		spender = txSummaryValue(s.Spender)
	}
	return map[string]any{
		"ticket":  txSummaryValue(s.Ticket),
		"spender": spender,
		"status":  s.Status.String(),
	}
}

func headerHex(h *wire.BlockHeader) any {
	if h == nil {
		return nil
	}
	b, err := h.Bytes()
	if err != nil {
		panic(err)
	}
	return hexStr(b)
}

func coinFloatToAtoms(c float64) int64 {
	return int64(math.Round(c * 1e8))
}

func listTxValue(r types.ListTransactionsResult) map[string]any {
	var fee any
	if r.Fee != nil {
		fee = coinFloatToAtoms(*r.Fee)
	}
	txType := ""
	if r.TxType != nil {
		txType = string(*r.TxType)
	}
	return map[string]any{
		"account":       r.Account,
		"address":       r.Address,
		"amount":        coinFloatToAtoms(r.Amount),
		"block_hash":    r.BlockHash,
		"block_time":    r.BlockTime,
		"category":      r.Category,
		"confirmations": r.Confirmations,
		"fee":           fee,
		"generated":     r.Generated,
		"time":          r.Time,
		"time_received": r.TimeReceived,
		"txid":          r.TxID,
		"vout":          r.Vout,
		"tx_type":       txType,
	}
}

func listTxSliceValue(xs []types.ListTransactionsResult) []any {
	out := make([]any, 0, len(xs))
	for _, x := range xs {
		out = append(out, listTxValue(x))
	}
	return out
}

func (r *runner) optBlockID(a *opArgs, key string) (*wallet.BlockIdentifier, error) {
	raw, ok := a.raw(key)
	if !ok || string(raw) == "null" {
		return nil, nil
	}
	what := a.op + " " + key
	var o struct {
		Height *int32          `json:"height"`
		Hash   json.RawMessage `json:"hash"`
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&o); err != nil {
		return nil, scriptErrorf("%s: bad block identifier: %v", what, err)
	}
	if (o.Height == nil) == (o.Hash == nil) {
		return nil, scriptErrorf("%s: block identifier needs exactly one of height, hash", what)
	}
	if o.Height != nil {
		return wallet.NewBlockIdentifierFromHeight(*o.Height), nil
	}
	h, err := r.hashRef(o.Hash, what)
	if err != nil {
		return nil, err
	}
	return wallet.NewBlockIdentifierFromHash(&h), nil
}

func walletAccounts(r *runner, c *opCtx, a *opArgs) (any, error) {
	res, err := r.session.Accounts(r.ctx)
	if err != nil {
		return nil, err
	}
	accts := make([]any, 0, len(res.Accounts))
	for _, acc := range res.Accounts {
		accts = append(accts, map[string]any{
			"number":         acc.AccountNumber,
			"name":           acc.AccountName,
			"type":           acc.AccountType,
			"last_used_ext":  acc.LastUsedExternalIndex,
			"last_used_int":  acc.LastUsedInternalIndex,
			"last_ret_ext":   acc.LastReturnedExternalIndex,
			"last_ret_int":   acc.LastReturnedInternalIndex,
			"imported_count": acc.ImportedKeyCount,
			"encrypted":      acc.AccountEncrypted,
			"unlocked":       acc.AccountUnlocked,
			"total_balance":  int64(acc.TotalBalance),
		})
	}
	blockHash := ""
	if res.CurrentBlockHash != nil {
		blockHash = res.CurrentBlockHash.String()
	}
	return map[string]any{
		"accounts":     accts,
		"block_hash":   blockHash,
		"block_height": res.CurrentBlockHeight,
	}, nil
}

func walletAccountBalance(r *runner, c *opCtx, a *opArgs) (any, error) {
	acct, err := a.u32("account")
	if err != nil {
		return nil, err
	}
	minconf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	b, err := r.session.AccountBalance(r.ctx, acct, minconf)
	if err != nil {
		return nil, err
	}
	return walletBalancesValue(&b), nil
}

func walletAccountBalances(r *runner, c *opCtx, a *opArgs) (any, error) {
	minconf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	bs, err := r.session.AccountBalances(r.ctx, minconf)
	if err != nil {
		return nil, err
	}
	out := make([]any, 0, len(bs))
	for i := range bs {
		out = append(out, walletBalancesValue(&bs[i]))
	}
	return out, nil
}

func walletTxBlock(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "tx")
	if err != nil {
		return nil, err
	}
	bh, height, err := r.session.TxBlock(r.ctx, &h)
	if err != nil {
		return nil, err
	}
	return map[string]any{"hash": bh.String(), "height": height}, nil
}

func walletTxConfirms(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "tx")
	if err != nil {
		return nil, err
	}
	return r.session.TxConfirms(r.ctx, &h)
}

func walletTransactionSummary(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "tx")
	if err != nil {
		return nil, err
	}
	s, confs, bh, err := r.session.TransactionSummary(r.ctx, &h)
	if err != nil {
		return nil, err
	}
	var blockHash any
	if bh != nil {
		blockHash = bh.String()
	}
	return map[string]any{
		"summary":    txSummaryValue(s),
		"confirms":   confs,
		"block_hash": blockHash,
	}, nil
}

func walletGetTransactions(r *runner, c *opCtx, a *opArgs) (any, error) {
	start, err := r.optBlockID(a, "start")
	if err != nil {
		return nil, err
	}
	end, err := r.optBlockID(a, "end")
	if err != nil {
		return nil, err
	}
	blocks := make([]any, 0)
	err = r.session.GetTransactions(r.ctx, func(b *wallet.Block) (bool, error) {
		txs := make([]any, 0, len(b.Transactions))
		for i := range b.Transactions {
			txs = append(txs, txSummaryValue(&b.Transactions[i]))
		}
		blocks = append(blocks, map[string]any{
			"header":       headerHex(b.Header),
			"transactions": txs,
		})
		return false, nil
	}, start, end)
	if err != nil {
		return nil, err
	}
	return blocks, nil
}

func walletGetTransactionsByHashes(r *runner, c *opCtx, a *opArgs) (any, error) {
	raw, ok := a.raw("txs")
	if !ok {
		return nil, scriptErrorf("%s: missing argument %q", a.op, "txs")
	}
	var items []json.RawMessage
	if err := json.Unmarshal(raw, &items); err != nil {
		return nil, scriptErrorf("%s: txs must be an array", a.op)
	}
	hashes := make([]*chainhash.Hash, 0, len(items))
	for _, it := range items {
		h, err := r.hashRef(it, a.op+" txs")
		if err != nil {
			return nil, err
		}
		hCopy := h
		hashes = append(hashes, &hCopy)
	}
	txs, notFound, err := r.session.GetTransactionsByHashes(r.ctx, hashes)
	txHex := make([]any, 0, len(txs))
	for _, t := range txs {
		txHex = append(txHex, serializeTx(t))
	}
	nf := make([]any, 0, len(notFound))
	for _, iv := range notFound {
		nf = append(nf, iv.Hash.String())
	}
	var errVal any
	if err != nil {
		errVal = errorValue(err)
	}
	return map[string]any{
		"txs":       txHex,
		"not_found": nf,
		"err":       errVal,
	}, nil
}

func walletListSinceBlock(r *runner, c *opCtx, a *opArgs) (any, error) {
	start, err := a.i32("start")
	if err != nil {
		return nil, err
	}
	end, err := a.i32("end")
	if err != nil {
		return nil, err
	}
	syncHeight, err := a.i32("sync_height")
	if err != nil {
		return nil, err
	}
	res, err := r.session.ListSinceBlock(r.ctx, start, end, syncHeight)
	if err != nil {
		return nil, err
	}
	return listTxSliceValue(res), nil
}

func walletListTransactions(r *runner, c *opCtx, a *opArgs) (any, error) {
	from, err := a.int64v("from")
	if err != nil {
		return nil, err
	}
	count, err := a.int64v("count")
	if err != nil {
		return nil, err
	}
	res, err := r.session.ListTransactions(r.ctx, int(from), int(count))
	if err != nil {
		return nil, err
	}
	return listTxSliceValue(res), nil
}

func walletListAllTransactions(r *runner, c *opCtx, a *opArgs) (any, error) {
	res, err := r.session.ListAllTransactions(r.ctx)
	if err != nil {
		return nil, err
	}
	return listTxSliceValue(res), nil
}

func walletListAddressTransactions(r *runner, c *opCtx, a *opArgs) (any, error) {
	var hexList []string
	if err := a.decode("pk_hashes", &hexList); err != nil {
		return nil, err
	}
	set := make(map[string]struct{}, len(hexList))
	for _, s := range hexList {
		b, err := hex.DecodeString(s)
		if err != nil {
			return nil, scriptErrorf("%s: pk_hashes entry is not hex", a.op)
		}
		set[string(b)] = struct{}{}
	}
	res, err := r.session.ListAddressTransactions(r.ctx, set)
	if err != nil {
		return nil, err
	}
	return listTxSliceValue(res), nil
}

func walletListTransactionDetails(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "tx")
	if err != nil {
		return nil, err
	}
	res, err := r.session.ListTransactionDetails(r.ctx, &h)
	if err != nil {
		return nil, err
	}
	return listTxSliceValue(res), nil
}

func walletSpender(r *runner, c *opCtx, a *opArgs) (any, error) {
	op, err := r.argOutpoint(a, "outpoint")
	if err != nil {
		return nil, err
	}
	tx, idx, err := r.session.Spender(r.ctx, &op)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"tx":    serializeTx(tx),
		"hash":  tx.TxHash().String(),
		"index": idx,
	}, nil
}

func walletUnminedTransactions(r *runner, c *opCtx, a *opArgs) (any, error) {
	txs, err := r.session.UnminedTransactions(r.ctx)
	if err != nil {
		return nil, err
	}
	// Go's UnminedTxs orders by dependency, breaking ties in Go map order
	// (same as store.unmined_txs in ops_store.go). Verify dependency order
	// and canonicalize the set by display hash string.
	pos := make(map[chainhash.Hash]int, len(txs))
	for i, t := range txs {
		pos[t.TxHash()] = i
	}
	depOK := true
	for i, t := range txs {
		for _, in := range t.TxIn {
			if j, ok := pos[in.PreviousOutPoint.Hash]; ok && j > i {
				depOK = false
			}
		}
	}
	hashes := make([]string, 0, len(txs))
	for _, t := range txs {
		hashes = append(hashes, t.TxHash().String())
	}
	sort.Strings(hashes)
	out := make([]any, 0, len(hashes))
	for _, s := range hashes {
		out = append(out, s)
	}
	return map[string]any{"dep_ok": depOK, "txs": out}, nil
}

func walletSortedActivePaymentAddresses(r *runner, c *opCtx, a *opArgs) (any, error) {
	addrs, err := r.session.SortedActivePaymentAddresses(r.ctx)
	if err != nil {
		return nil, err
	}
	out := make([]any, 0, len(addrs))
	for _, s := range addrs {
		out = append(out, s)
	}
	return out, nil
}

func walletTotalReceivedForAccounts(r *runner, c *opCtx, a *opArgs) (any, error) {
	minconf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	res, err := r.session.TotalReceivedForAccounts(r.ctx, minconf)
	if err != nil {
		return nil, err
	}
	out := make([]any, 0, len(res))
	for _, item := range res {
		out = append(out, map[string]any{
			"account":   item.AccountNumber,
			"name":      item.AccountName,
			"total":     int64(item.TotalReceived),
			"last_conf": item.LastConfirmation,
		})
	}
	return out, nil
}

func walletTotalReceivedForAddr(r *runner, c *opCtx, a *opArgs) (any, error) {
	addr, err := r.walletArgAddress(c, a, "addr")
	if err != nil {
		return nil, err
	}
	minconf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	amt, err := r.session.TotalReceivedForAddr(r.ctx, addr, minconf)
	if err != nil {
		return nil, err
	}
	return int64(amt), nil
}

func walletOutputInfo(r *runner, c *opCtx, a *opArgs) (any, error) {
	op, err := r.argOutpoint(a, "outpoint")
	if err != nil {
		return nil, err
	}
	info, err := r.session.OutputInfo(r.ctx, &op)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"received":      info.Received.Unix(),
		"amount":        int64(info.Amount),
		"from_coinbase": info.FromCoinbase,
	}, nil
}

func walletUnspentOutput(r *runner, c *opCtx, a *opArgs) (any, error) {
	op, err := r.argOutpoint(a, "outpoint")
	if err != nil {
		return nil, err
	}
	includeMempool, err := a.boolean("include_mempool")
	if err != nil {
		return nil, err
	}
	credit, err := r.session.UnspentOutput(r.ctx, op, includeMempool)
	if err != nil {
		return nil, err
	}
	return creditValue(credit), nil
}

func walletListUnspent(r *runner, c *opCtx, a *opArgs) (any, error) {
	minconf, err := a.i32("minconf")
	if err != nil {
		return nil, err
	}
	maxconf, err := a.i32("maxconf")
	if err != nil {
		return nil, err
	}
	var addrs map[string]struct{}
	if a.has("addresses") {
		var list []string
		if err := a.decode("addresses", &list); err != nil {
			return nil, err
		}
		if len(list) > 0 {
			addrs = make(map[string]struct{}, len(list))
			for _, s := range list {
				addrs[s] = struct{}{}
			}
		}
	}
	acct, err := a.optStr("account", "")
	if err != nil {
		return nil, err
	}
	res, err := r.session.ListUnspent(r.ctx, minconf, maxconf, addrs, acct)
	if err != nil {
		return nil, err
	}
	// Canonicalize ties within equal Confirmations by (TxID asc, Vout desc) so
	// Go's non-deterministic pdqsort on equal-height/equal-second credits
	// compares deterministically against dcr-purse's OQ8 (a) ordering.
	sort.SliceStable(res, func(i, j int) bool {
		if res[i].Confirmations != res[j].Confirmations {
			return res[i].Confirmations < res[j].Confirmations
		}
		if res[i].TxID != res[j].TxID {
			return res[i].TxID < res[j].TxID
		}
		return res[i].Vout > res[j].Vout
	})
	out := make([]any, 0, len(res))
	for _, u := range res {
		out = append(out, map[string]any{
			"txid":          u.TxID,
			"vout":          u.Vout,
			"tree":          u.Tree,
			"tx_type":       u.TxType,
			"address":       u.Address,
			"account":       u.Account,
			"script_pubkey": u.ScriptPubKey,
			"redeem_script": u.RedeemScript,
			"amount":        coinFloatToAtoms(u.Amount),
			"confirmations": u.Confirmations,
			"spendable":     u.Spendable,
		})
	}
	return out, nil
}

func walletGetTicketInfo(r *runner, c *opCtx, a *opArgs) (any, error) {
	h, err := r.argHash(a, "tx")
	if err != nil {
		return nil, err
	}
	summary, hdr, err := r.session.GetTicketInfo(r.ctx, &h)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"summary": ticketSummaryValue(summary),
		"header":  headerHex(hdr),
	}, nil
}

func walletGetTickets(r *runner, c *opCtx, a *opArgs) (any, error) {
	start, err := r.optBlockID(a, "start")
	if err != nil {
		return nil, err
	}
	end, err := r.optBlockID(a, "end")
	if err != nil {
		return nil, err
	}
	blocks := make([]any, 0)
	err = r.session.GetTickets(r.ctx, func(tix []*wallet.TicketSummary, hdr *wire.BlockHeader) (bool, error) {
		items := make([]any, 0, len(tix))
		for _, t := range tix {
			items = append(items, ticketSummaryValue(t))
		}
		blocks = append(blocks, map[string]any{
			"header":  headerHex(hdr),
			"tickets": items,
		})
		return false, nil
	}, start, end)
	if err != nil {
		return nil, err
	}
	return blocks, nil
}

func walletForUnspentUnexpiredTickets(r *runner, c *opCtx, a *opArgs) (any, error) {
	hashes := make([]any, 0)
	err := r.session.ForUnspentUnexpiredTickets(r.ctx, func(h *chainhash.Hash) error {
		hashes = append(hashes, h.String())
		return nil
	})
	if err != nil {
		return nil, err
	}
	return hashes, nil
}

func walletStakeInfo(r *runner, c *opCtx, a *opArgs) (any, error) {
	s, err := r.session.StakeInfo(r.ctx)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"block_height":    s.BlockHeight,
		"total_subsidy":   int64(s.TotalSubsidy),
		"sdiff":           int64(s.Sdiff),
		"own_mempool_tix": s.OwnMempoolTix,
		"unspent":         s.Unspent,
		"voted":           s.Voted,
		"revoked":         s.Revoked,
		"unspent_expired": s.UnspentExpired,
		"pool_size":       s.PoolSize,
		"all_mempool_tix": s.AllMempoolTix,
		"immature":        s.Immature,
		"live":            s.Live,
		"missed":          s.Missed,
		"expired":         s.Expired,
	}, nil
}
