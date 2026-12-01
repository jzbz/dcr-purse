// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's address readers, change address and branch sync of
// brief Phase 4 slice P3 (docs/adr/0002-operation-script-format.md,
// addendum "The address readers, the change address and the branch sync
// in the wallet session"):
//
//	wallet.current_address            Wallet.CurrentAddress (wallet/wallet.go:1948-1973)
//	wallet.address_at_idx             Wallet.AddressAtIdx (wallet/addresses.go:671-713)
//	wallet.known_address              Wallet.KnownAddress (wallet/addresses.go:219-252)
//	wallet.imported_addresses         Wallet.ImportedAddresses (wallet/addresses.go:914-942)
//	wallet.new_change_address         Wallet.NewChangeAddress (wallet/addresses.go:815-822)
//	wallet.sync_last_returned_address Wallet.SyncLastReturnedAddress (wallet/addresses.go:842-912)
//
// wallet.known_address's addr may also be a derived reference, the address
// Wallet.AddressAtIdx returns for it (walletArgAddress; addendum "The
// wallet's transaction creation and sends").
//
// None of them draws from the seeded stream or reads the clock in the
// wallet package; new_change_address and sync_last_returned_address write
// address rows through SyncAccountToAddrIndex, which udb stamps with the
// injected clock (wallet/udb/addressdb.go:1360), and
// sync_last_returned_address raises the branch's last returned child
// (MarkReturnedChildIndex) and, with the recording backend, loads the
// children past the last watched one into it; that load is not in its
// record, and wallet.backend_filter_loads (ops_wallet_watch.go) reports
// it, as it reports the ignore policy's loads of the issuing operations.
//
// An address the wallet hands out is encoded by walletAddressValue: its
// string, payment script and its version, script length, and, as the
// value implements them, the account name and kind (KnownAddress), the
// public key and its hash (PubKeyHashAddress), the BIP0044 path
// (BIP0044Address) and the redeem script (P2SHAddress).
// wallet.current_address returns a plain stdaddr address, encoded as its
// string only.
//
// wallet.known_address takes an address argument in the runner's forms
// that need no transaction: an encoded address, {"ref": label} or
// {"p2sh": hex}; a derived key's reference needs the runner's Manager,
// which the session has closed, so it is a script fault.

import (
	"bytes"
	"encoding/json"

	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

func init() {
	for name, def := range walletAddrOps {
		ops[name] = def
	}
}

// accountKindName names a wallet.AccountKind in a result.
func accountKindName(k wallet.AccountKind) string {
	switch k {
	case wallet.AccountKindBIP0044:
		return "bip0044"
	case wallet.AccountKindImported:
		return "imported"
	case wallet.AccountKindImportedXpub:
		return "importedxpub"
	}
	return "other"
}

// walletAddressValue encodes an address the wallet package returns (see
// the file comment).
func walletAddressValue(addr stdaddr.Address) map[string]any {
	v := map[string]any{"addr": addr.String()}
	if wa, ok := addr.(wallet.Address); ok {
		ver, script := wa.PaymentScript()
		v["scriptversion"] = ver
		v["script"] = hexStr(script)
		v["scriptlen"] = wa.ScriptLen()
	}
	if ka, ok := addr.(wallet.KnownAddress); ok {
		v["accountname"] = ka.AccountName()
		v["accountkind"] = accountKindName(ka.AccountKind())
	}
	if pk, ok := addr.(wallet.PubKeyHashAddress); ok {
		v["pubkey"] = hexStr(pk.PubKey())
		v["pubkeyhash"] = hexStr(pk.PubKeyHash())
	}
	if bip, ok := addr.(wallet.BIP0044Address); ok {
		account, branch, child := bip.Path()
		v["path"] = map[string]any{"account": account, "branch": branch, "child": child}
	}
	if sh, ok := addr.(wallet.P2SHAddress); ok {
		ver, script := sh.RedeemScript()
		v["redeemversion"] = ver
		v["redeemscript"] = hexStr(script)
	}
	return v
}

func acctBranchChildArgs(a *opArgs) (account, branch, child uint32, err error) {
	if account, err = a.u32("account"); err != nil {
		return
	}
	if branch, err = a.u32("branch"); err != nil {
		return
	}
	child, err = a.u32("child")
	return
}

var walletAddrOps = map[string]opDef{
	"wallet.current_address": {walletSession, "Wallet.CurrentAddress", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		addr, err := r.session.CurrentAddress(acct)
		if err != nil {
			return nil, err
		}
		return map[string]any{"addr": addr.String()}, nil
	}},
	"wallet.address_at_idx": {walletSession, "Wallet.AddressAtIdx", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, branch, child, err := acctBranchChildArgs(a)
		if err != nil {
			return nil, err
		}
		addr, err := r.session.AddressAtIdx(r.ctx, acct, branch, child)
		if err != nil {
			return nil, err
		}
		return walletAddressValue(addr), nil
	}},
	"wallet.known_address": {walletSession, "Wallet.KnownAddress", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		addr, err := r.walletArgAddress(c, a, "addr")
		if err != nil {
			return nil, err
		}
		ka, err := r.session.KnownAddress(r.ctx, addr)
		if err != nil {
			return nil, err
		}
		return walletAddressValue(ka), nil
	}},
	"wallet.imported_addresses": {walletSession, "Wallet.ImportedAddresses", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		name, err := a.str("account")
		if err != nil {
			return nil, err
		}
		addrs, err := r.session.ImportedAddresses(r.ctx, name)
		if err != nil {
			return nil, err
		}
		out := make([]any, 0, len(addrs))
		for _, ka := range addrs {
			out = append(out, walletAddressValue(ka))
		}
		return out, nil
	}},
	"wallet.new_change_address": {walletSession, "Wallet.NewChangeAddress", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, err := a.u32("account")
		if err != nil {
			return nil, err
		}
		addr, err := r.session.NewChangeAddress(r.ctx, acct)
		if err != nil {
			return nil, err
		}
		return walletAddressValue(addr), nil
	}},
	"wallet.sync_last_returned_address": {walletSession, "Wallet.SyncLastReturnedAddress", func(r *runner, c *opCtx, a *opArgs) (any, error) {
		acct, branch, child, err := acctBranchChildArgs(a)
		if err != nil {
			return nil, err
		}
		return nil, r.session.SyncLastReturnedAddress(r.ctx, acct, branch, child)
	}},
}

// walletArgAddress resolves a wallet operation's address argument as
// argAddress does, except that a derived reference {"acct", "branch",
// "index"}, which argAddress resolves only in an operation's transaction,
// is the address Wallet.AddressAtIdx returns for it (wallet/addresses.go:
// 671-713: the branch key of the wallet's address buffers, no database
// read); its error is the operation's result. wallet.known_address takes
// it so that a script can ask whether a child's address row exists, the
// row NewUnsignedTransaction's change write adds (createtx.go:153-158).
func (r *runner) walletArgAddress(c *opCtx, a *opArgs, key string) (stdaddr.Address, error) {
	raw, ok := a.raw(key)
	if !ok {
		return nil, scriptErrorf("%s: missing argument %q", a.op, key)
	}
	var o struct {
		Acct   *uint32 `json:"acct"`
		Branch *uint32 `json:"branch"`
		Index  *uint32 `json:"index"`
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if dec.Decode(&o) == nil && o.Acct != nil && o.Branch != nil && o.Index != nil {
		return r.session.AddressAtIdx(r.ctx, *o.Acct, *o.Branch, *o.Index)
	}
	return r.address(c, raw, a.op+" "+key)
}
