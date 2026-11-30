// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

package main

import (
	"encoding/json"
	"testing"

	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
)

// sign_transaction's keys are keyed as signrawtransaction keys them: by
// the public key address of the WIF's signature type and by that
// address's pubkey-hash form; each {key, scheme} entry is NewWIF's
// encoding, and a WIF of another network is DecodeWIF's error.
func TestKeyWIFsKeyedAsSignRawTransaction(t *testing.T) {
	r := &runner{params: chaincfg.SimNetParams()}
	one := "0000000000000000000000000000000000000000000000000000000000000001"
	list := []json.RawMessage{
		json.RawMessage(`{"key": "` + one + `", "scheme": 0}`),
		json.RawMessage(`{"key": "` + one + `", "scheme": 2}`),
	}
	keys, encoded, err := r.keyWIFs(list)
	if err != nil {
		t.Fatal(err)
	}
	if len(encoded) != 2 || len(keys) != 4 {
		t.Fatalf("encoded %v, keys %d", encoded, len(keys))
	}
	for i, enc := range encoded {
		wif, err := dcrutil.DecodeWIF(enc, r.params.PrivateKeyID)
		if err != nil {
			t.Fatalf("%d: %v", i, err)
		}
		var addr stdaddr.Address
		if i == 0 {
			addr, err = stdaddr.NewAddressPubKeyEcdsaSecp256k1V0Raw(wif.PubKey(), r.params)
		} else {
			addr, err = stdaddr.NewAddressPubKeySchnorrSecp256k1V0Raw(wif.PubKey(), r.params)
		}
		if err != nil {
			t.Fatal(err)
		}
		pkh := addr.(stdaddr.AddressPubKeyHasher).AddressPubKeyHash()
		for _, a := range []stdaddr.Address{addr, pkh} {
			if got, ok := keys[a.String()]; !ok || got.String() != enc {
				t.Errorf("%d: %s not keyed to %s", i, a, enc)
			}
		}
	}
	mainnetWIF := json.RawMessage(`"PmQeT3VmoxDRjgsfwVJLV13ioNyxmd9XuQmQu86UPiQQAn5XkRfLN"`)
	_, _, err = r.keyWIFs([]json.RawMessage{mainnetWIF})
	if err == nil || err.Error() != "WIF is not for the network identified by 0x2307" {
		t.Fatalf("a mainnet WIF on simnet: %v", err)
	}
}
