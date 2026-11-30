// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

// The wallet session's signing operations (docs/adr/0002-operation-script-
// format.md, addendum "Signing"; brief Phase 4, slice P8):
// Wallet.SignTransaction, CreateSignature, SignHashes and SignMessage and
// the package function VerifyMessage (wallet/wallet.go:1975-2063,
// 4773-4948), each called once on the copied wallet package with the
// runner's arguments.
//
// Signing is RFC 6979 deterministic: none of these calls draws from the
// seeded stream or reads the clock (check_wallet_draws holds every count
// of the session to dcr-purse's, which draws nothing either), except that
// sign_transaction's optional label records the signed transaction with
// udb.NewTxRecordFromMsgTx and the injected clock as its received time, as
// tx.build does.
//
// sign_transaction's keys argument is decoded and keyed as dcrwallet's
// signrawtransaction does (internal/rpc/jsonrpc/methods.go:5031-5068):
// each WIF is decoded for the wallet's network (dcrutil.DecodeWIF; an
// error is the operation's result), then keyed by the encoding of its
// public key address for its signature type and by that address's
// pubkey-hash form. Its redeem_scripts are keyed by their P2SH addresses,
// as there (:4969-4981).

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"time"

	"github.com/decred/dcrd/dcrec"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/seam"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/udb"
	"github.com/jzbz/dcr-purse/tools/oracle/cmd/oprunner/internal/wallet"
)

// sessionAddress resolves an address reference inside the wallet session,
// where the runner's Manager is closed: the forms of address (an encoded
// address, {"ref"}, {"p2sh"}) as there, and {"acct", "branch", "index"}
// through the session's Wallet.AccountXpub, then the branch and index
// children of the account key, as AccountBranchExtendedPubKey and Child
// derive them outside a session. A resolution error (an account the wallet
// does not hold) is the operation's result: "<what>: AccountXpub: ...",
// "<what>: Child(<n>): ...".
func (r *runner) sessionAddress(raw json.RawMessage, what string) (stdaddr.Address, error) {
	if t := bytes.TrimSpace(raw); len(t) > 0 && t[0] == '{' {
		var o struct {
			Ref    *string `json:"ref"`
			Acct   *uint32 `json:"acct"`
			Branch *uint32 `json:"branch"`
			Index  *uint32 `json:"index"`
			P2SH   *string `json:"p2sh"`
		}
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&o); err != nil {
			return nil, scriptErrorf("%s: bad address reference: %v", what, err)
		}
		if o.Ref == nil && o.Acct != nil && o.Branch != nil && o.Index != nil {
			xpub, err := r.session.AccountXpub(r.ctx, *o.Acct)
			if err != nil {
				return nil, resolveErr(what, "AccountXpub", err)
			}
			branch, err := xpub.Child(*o.Branch)
			if err != nil {
				return nil, resolveErr(what, fmt.Sprintf("Child(%d)", *o.Branch), err)
			}
			child, err := branch.Child(*o.Index)
			if err != nil {
				return nil, resolveErr(what, fmt.Sprintf("Child(%d)", *o.Index), err)
			}
			addr, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(
				dcrutil.Hash160(child.SerializedPubKey()), r.params)
			if err != nil {
				return nil, resolveErr(what, "NewAddressPubKeyHashEcdsaSecp256k1V0", err)
			}
			return addr, nil
		}
	}
	return r.address(nil, raw, what)
}

func (r *runner) argSessionAddress(a *opArgs, key string) (stdaddr.Address, error) {
	raw, ok := a.raw(key)
	if !ok {
		return nil, scriptErrorf("%s: missing argument %q", a.op, key)
	}
	return r.sessionAddress(raw, a.op+" "+key)
}

// signTx is a copy of the transaction a label names (tx.build, tx.raw or
// an earlier sign_transaction's label), which the signing call may change.
func (r *runner) signTx(a *opArgs) (*wire.MsgTx, error) {
	rec, err := r.argTx(a, "tx")
	if err != nil {
		return nil, err
	}
	b := rec.SerializedTx
	if b == nil {
		var buf bytes.Buffer
		if err := rec.MsgTx.Serialize(&buf); err != nil {
			return nil, &runnerFault{a.op + ": serialize: " + err.Error()}
		}
		b = buf.Bytes()
	}
	tx := new(wire.MsgTx)
	if err := tx.Deserialize(bytes.NewReader(b)); err != nil {
		return nil, &runnerFault{a.op + ": deserialize: " + err.Error()}
	}
	return tx, nil
}

// hashType reads the optional hash_type (a byte; default SigHashAll).
func hashType(a *opArgs) (txscript.SigHashType, error) {
	n, err := a.optU32("hash_type", uint32(txscript.SigHashAll))
	if err != nil {
		return 0, err
	}
	if n > 0xff {
		return 0, scriptErrorf("%s: hash_type must be a byte", a.op)
	}
	return txscript.SigHashType(n), nil
}

// prevScriptArg is one entry of sign_transaction's prev_scripts: the
// outpoint and its script, as hex or as the payment script of an address
// reference that resolves without the wallet (an encoded address, ref or
// p2sh).
type prevScriptArg struct {
	Outpoint json.RawMessage `json:"outpoint"`
	Script   *string         `json:"script"`
	Pay      json.RawMessage `json:"pay"`
}

func (r *runner) prevScripts(a *opArgs) (map[wire.OutPoint][]byte, error) {
	if !a.has("prev_scripts") {
		return nil, nil
	}
	var list []prevScriptArg
	if err := a.decode("prev_scripts", &list); err != nil {
		return nil, err
	}
	m := make(map[wire.OutPoint][]byte, len(list))
	for i, p := range list {
		what := fmt.Sprintf("%s prev_scripts %d", a.op, i)
		if p.Outpoint == nil {
			return nil, scriptErrorf("%s: missing outpoint", what)
		}
		op, err := r.outpoint(p.Outpoint, what)
		if err != nil {
			return nil, err
		}
		switch {
		case p.Script != nil && p.Pay == nil:
			s, err := hex.DecodeString(*p.Script)
			if err != nil {
				return nil, scriptErrorf("%s: script is not hex", what)
			}
			m[op] = s
		case p.Script == nil && p.Pay != nil:
			addr, err := r.address(nil, p.Pay, what)
			if err != nil {
				return nil, err
			}
			_, s := addr.PaymentScript()
			m[op] = s
		default:
			return nil, scriptErrorf("%s: an entry needs exactly one of script, pay", what)
		}
	}
	return m, nil
}

// wifKeyArg is one entry of sign_transaction's keys given as a private key
// to encode: dcrutil.NewWIF(key, the network's PrivateKeyID, scheme).
type wifKeyArg struct {
	Key    string `json:"key"`
	Scheme int    `json:"scheme"`
}

// readKeys reads sign_transaction's keys: nil when absent, a map (empty
// for an empty list) otherwise. Each entry is a WIF string or {key,
// scheme}. Malformed entries are script faults, read before anything
// runs; decoding and encoding errors are the operation's result, which
// keyWIFs returns.
func readKeys(a *opArgs) ([]json.RawMessage, bool, error) {
	if !a.has("keys") {
		return nil, false, nil
	}
	var list []json.RawMessage
	if err := a.decode("keys", &list); err != nil {
		return nil, false, err
	}
	for i, raw := range list {
		var s string
		if json.Unmarshal(raw, &s) == nil {
			continue
		}
		var k wifKeyArg
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.DisallowUnknownFields()
		if err := dec.Decode(&k); err != nil {
			return nil, false, scriptErrorf("%s keys %d: a key is a WIF string or {key, scheme}", a.op, i)
		}
		if _, err := hex.DecodeString(k.Key); err != nil {
			return nil, false, scriptErrorf("%s keys %d: key is not hex", a.op, i)
		}
		if k.Scheme < 0 || k.Scheme > 0xff {
			return nil, false, scriptErrorf("%s keys %d: scheme must be a byte", a.op, i)
		}
	}
	return list, true, nil
}

// keyWIFs decodes or encodes each key and keys it as signrawtransaction
// does. It also returns each WIF's encoding, in the order given.
func (r *runner) keyWIFs(list []json.RawMessage) (map[string]*dcrutil.WIF, []string, error) {
	keys := make(map[string]*dcrutil.WIF)
	encoded := make([]string, 0, len(list))
	for _, raw := range list {
		var wif *dcrutil.WIF
		var s string
		if json.Unmarshal(raw, &s) == nil {
			w, err := dcrutil.DecodeWIF(s, r.params.PrivateKeyID)
			if err != nil {
				return nil, nil, err
			}
			wif = w
		} else {
			var k wifKeyArg
			if err := json.Unmarshal(raw, &k); err != nil {
				return nil, nil, &runnerFault{"keys: " + err.Error()}
			}
			key, _ := hex.DecodeString(k.Key)
			w, err := dcrutil.NewWIF(key, r.params.PrivateKeyID, dcrec.SignatureType(k.Scheme))
			if err != nil {
				return nil, nil, err
			}
			wif = w
		}
		encoded = append(encoded, wif.String())
		var addr stdaddr.Address
		var err error
		switch wif.DSA() {
		case dcrec.STEcdsaSecp256k1:
			addr, err = stdaddr.NewAddressPubKeyEcdsaSecp256k1V0Raw(wif.PubKey(), r.params)
		case dcrec.STEd25519:
			addr, err = stdaddr.NewAddressPubKeyEd25519V0Raw(wif.PubKey(), r.params)
		case dcrec.STSchnorrSecp256k1:
			addr, err = stdaddr.NewAddressPubKeySchnorrSecp256k1V0Raw(wif.PubKey(), r.params)
		default:
			// signrawtransaction's switch has no default, and its
			// addr.String() on the nil address panics; NewWIF and
			// DecodeWIF never return another type.
			return nil, nil, &runnerFault{fmt.Sprintf("keys: signature type %d", wif.DSA())}
		}
		if err != nil {
			return nil, nil, err
		}
		keys[addr.String()] = wif
		if pkH, ok := addr.(stdaddr.AddressPubKeyHasher); ok {
			keys[pkH.AddressPubKeyHash().String()] = wif
		}
	}
	return keys, encoded, nil
}

// redeemScripts reads sign_transaction's redeem_scripts (hex), keyed by
// their P2SH addresses.
func (r *runner) redeemScripts(a *opArgs) (map[string][]byte, error) {
	if !a.has("redeem_scripts") {
		return nil, nil
	}
	var list []string
	if err := a.decode("redeem_scripts", &list); err != nil {
		return nil, err
	}
	m := make(map[string][]byte, len(list))
	for i, h := range list {
		s, err := hex.DecodeString(h)
		if err != nil {
			return nil, scriptErrorf("%s redeem_scripts %d: not hex", a.op, i)
		}
		addr, err := stdaddr.NewAddressScriptHashV0(s, r.params)
		if err != nil {
			return nil, scriptErrorf("%s redeem_scripts %d: %v", a.op, i, err)
		}
		m[addr.String()] = s
	}
	return m, nil
}

// walletSignTransaction is wallet.sign_transaction: Wallet.SignTransaction
// over a copy of the labelled transaction. Its result is the transaction
// as the call left it ("tx", "hash"), the per-input errors in Go's order
// ("errors": input, kind, text) and the call's own error ("fatal", null
// when none), both of which Go returns; "keys" lists the encoding of each
// key argument, in order, when keys is given. With "label", the signed
// transaction is recorded under it as tx.build records one, for later
// operations (another signing, or the store after the session).
func walletSignTransaction(r *runner, c *opCtx, a *opArgs) (any, error) {
	tx, err := r.signTx(a)
	if err != nil {
		return nil, err
	}
	ht, err := hashType(a)
	if err != nil {
		return nil, err
	}
	prev, err := r.prevScripts(a)
	if err != nil {
		return nil, err
	}
	keyList, haveKeys, err := readKeys(a)
	if err != nil {
		return nil, err
	}
	scripts, err := r.redeemScripts(a)
	if err != nil {
		return nil, err
	}
	label, err := a.optStr("label", "")
	if err != nil {
		return nil, err
	}
	if _, dup := r.txs[label]; label != "" && dup {
		return nil, scriptErrorf("%s: label %q already used", a.op, label)
	}
	var keys map[string]*dcrutil.WIF
	var encoded []string
	if haveKeys {
		if keys, encoded, err = r.keyWIFs(keyList); err != nil {
			return nil, err
		}
	}
	sigErrs, fatalErr := r.session.SignTransaction(r.ctx, tx, ht, prev, keys, scripts)
	errs := make([]any, 0, len(sigErrs))
	for _, se := range sigErrs {
		v := errorValue(se.Error)
		errs = append(errs, map[string]any{"input": se.InputIndex, "kind": v["kind"], "text": v["text"]})
	}
	var fatal any
	if fatalErr != nil {
		fatal = errorValue(fatalErr)
	}
	out := map[string]any{
		"tx":     serializeTx(tx),
		"hash":   tx.TxHash().String(),
		"errors": errs,
		"fatal":  fatal,
	}
	if haveKeys {
		out["keys"] = encoded
	}
	if label != "" {
		rec, err := udb.NewTxRecordFromMsgTx(tx, time.Unix(seam.Unix(), 0))
		if err != nil {
			return nil, err
		}
		r.txs[label] = rec
	}
	return out, nil
}

// walletCreateSignature is wallet.create_signature: Wallet.CreateSignature
// of input index of the labelled transaction by addr's key, over
// prev_script (hex) or the payment script of the address prev_pay.
func walletCreateSignature(r *runner, c *opCtx, a *opArgs) (any, error) {
	tx, err := r.signTx(a)
	if err != nil {
		return nil, err
	}
	idx, err := a.u32("index")
	if err != nil {
		return nil, err
	}
	ht, err := hashType(a)
	if err != nil {
		return nil, err
	}
	hasScript, hasPay := a.has("prev_script"), a.has("prev_pay")
	if hasScript == hasPay {
		return nil, scriptErrorf("%s: needs exactly one of prev_script, prev_pay", a.op)
	}
	var prevScript []byte
	if hasScript {
		if prevScript, err = a.hexBytes("prev_script"); err != nil {
			return nil, err
		}
	}
	addr, err := r.argSessionAddress(a, "addr")
	if err != nil {
		return nil, err
	}
	if hasPay {
		payAddr, err := r.argSessionAddress(a, "prev_pay")
		if err != nil {
			return nil, err
		}
		_, prevScript = payAddr.PaymentScript()
	}
	sig, pub, err := r.session.CreateSignature(r.ctx, tx, idx, addr, ht, prevScript)
	if err != nil {
		return nil, err
	}
	return map[string]any{"sig": hexStr(sig), "pubkey": hexStr(pub)}, nil
}

// walletSignHashes is wallet.sign_hashes: Wallet.SignHashes of each hash
// (hex, any length) by addr's key.
func walletSignHashes(r *runner, c *opCtx, a *opArgs) (any, error) {
	var hs []string
	if err := a.decode("hashes", &hs); err != nil {
		return nil, err
	}
	hashes := make([][]byte, len(hs))
	for i, h := range hs {
		b, err := hex.DecodeString(h)
		if err != nil {
			return nil, scriptErrorf("%s hashes %d: not hex", a.op, i)
		}
		hashes[i] = b
	}
	addr, err := r.argSessionAddress(a, "addr")
	if err != nil {
		return nil, err
	}
	sigs, pub, err := r.session.SignHashes(r.ctx, hashes, addr)
	if err != nil {
		return nil, err
	}
	out := make([]any, 0, len(sigs))
	for _, s := range sigs {
		out = append(out, hexStr(s))
	}
	return map[string]any{"sigs": out, "pubkey": hexStr(pub)}, nil
}

func walletSignMessage(r *runner, c *opCtx, a *opArgs) (any, error) {
	msg, err := a.str("msg")
	if err != nil {
		return nil, err
	}
	addr, err := r.argSessionAddress(a, "addr")
	if err != nil {
		return nil, err
	}
	sig, err := r.session.SignMessage(r.ctx, msg, addr)
	if err != nil {
		return nil, err
	}
	return hexStr(sig), nil
}

// walletVerifyMessage is wallet.verify_message: the package function
// VerifyMessage with the script's network.
func walletVerifyMessage(r *runner, c *opCtx, a *opArgs) (any, error) {
	msg, err := a.str("msg")
	if err != nil {
		return nil, err
	}
	sig, err := a.hexBytes("sig")
	if err != nil {
		return nil, err
	}
	addr, err := r.argSessionAddress(a, "addr")
	if err != nil {
		return nil, err
	}
	ok, err := wallet.VerifyMessage(msg, addr, sig, r.params)
	if err != nil {
		return nil, err
	}
	return ok, nil
}

func init() {
	for name, def := range walletSignOps {
		ops[name] = def
	}
}

var walletSignOps = map[string]opDef{
	"wallet.sign_transaction": {walletSession, "dcrutil.DecodeWIF, dcrutil.NewWIF, Wallet.SignTransaction", walletSignTransaction},
	"wallet.create_signature": {walletSession, "Wallet.CreateSignature", walletCreateSignature},
	"wallet.sign_hashes":      {walletSession, "Wallet.SignHashes", walletSignHashes},
	"wallet.sign_message":     {walletSession, "Wallet.SignMessage", walletSignMessage},
	"wallet.verify_message":   {walletSession, "VerifyMessage", walletVerifyMessage},
}
