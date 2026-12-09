// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command mixing is the Phase 11 differential oracle for StakeShuffle mixing:
// dcrd/mixing@v0.7.5 (NewKX, Encapsulate, SharedSecrets, dcnet, sid,
// signatures, utxoproof, MaxExpiry, mixpool), wire@v1.8.0 mix message
// Commitment/Pairing/SerializeSize, coinjoinSize limits, and dcrwallet
// wallet.PossibleCoinJoin / MixOutput denomination selection.
package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"time"

	"decred.org/dcrwallet/v5/wallet"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"decred.org/dcrwallet/v5/wallet/txsizes"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/crypto/blake256"
	"github.com/decred/dcrd/dcrec/secp256k1/v4"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/mixing/mixpool"
	"github.com/decred/dcrd/mixing/utxoproof"
	"github.com/decred/dcrd/wire"
	"golang.org/x/crypto/chacha20"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

// chacha20Reader mirrors dcrd/mixing/internal/chacha20prng.Reader exactly:
// IETF ChaCha20 with 32-byte seed and 12-byte nonce = u32le(run) || 8 zero bytes.
type chacha20Reader struct {
	c *chacha20.Cipher
}

func newChaCha20Reader(seed []byte, run uint32) (*chacha20Reader, error) {
	if len(seed) != 32 {
		return nil, fmt.Errorf("bad seed length %d", len(seed))
	}
	var nonce [12]byte
	nonce[0] = byte(run)
	nonce[1] = byte(run >> 8)
	nonce[2] = byte(run >> 16)
	nonce[3] = byte(run >> 24)
	c, err := chacha20.NewUnauthenticatedCipher(seed, nonce[:])
	if err != nil {
		return nil, err
	}
	return &chacha20Reader{c: c}, nil
}

func (r *chacha20Reader) Read(p []byte) (int, error) {
	clear(p)
	r.c.XORKeyStream(p, p)
	return len(p), nil
}

func (r *chacha20Reader) next(n int) []byte {
	b := make([]byte, n)
	_, _ = r.Read(b)
	return b
}

func paramsForNet(net string) (*chaincfg.Params, error) {
	switch net {
	case "mainnet":
		return chaincfg.MainNetParams(), nil
	case "testnet3":
		return chaincfg.TestNet3Params(), nil
	case "simnet":
		return chaincfg.SimNetParams(), nil
	case "regnet":
		return chaincfg.RegNetParams(), nil
	default:
		return nil, fmt.Errorf("unknown net %q", net)
	}
}

func handleNewKX(raw json.RawMessage) (any, error) {
	var in struct {
		SeedHex string `json:"seed_hex"`
		Run     uint32 `json:"run"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	seed, err := hex.DecodeString(in.SeedHex)
	if err != nil {
		return nil, err
	}
	r, err := newChaCha20Reader(seed, in.Run)
	if err != nil {
		return nil, err
	}
	kx, err := mixing.NewKX(r)
	if err != nil {
		return nil, err
	}
	next32 := r.next(32)
	return map[string]any{
		"ecdh_pub_hex":  hex.EncodeToString(kx.ECDHPublicKey.SerializeCompressed()),
		"ecdh_priv_hex": hex.EncodeToString(kx.ECDHPrivateKey.Serialize()),
		"pq_pub_hex":    hex.EncodeToString(kx.PQPublicKey[:]),
		"pq_priv_hex":   hex.EncodeToString(kx.PQPrivateKey[:]),
		"next32_hex":    hex.EncodeToString(next32),
	}, nil
}

func handleSharedSecrets(raw json.RawMessage) (any, error) {
	var in struct {
		SeedsHex []string `json:"seeds_hex"`
		SidHex   string   `json:"sid_hex"`
		Run      uint32   `json:"run"`
		Mcounts  []uint32 `json:"mcounts"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	sid, err := hex.DecodeString(in.SidHex)
	if err != nil {
		return nil, err
	}
	n := len(in.SeedsHex)
	if n != len(in.Mcounts) {
		return nil, fmt.Errorf("seeds len %d != mcounts len %d", n, len(in.Mcounts))
	}

	kxs := make([]*mixing.KX, n)
	prngs := make([]*chacha20Reader, n)
	ecdhPubs := make([]*secp256k1.PublicKey, n)
	pqPubs := make([]*mixing.PQPublicKey, n)

	for i := 0; i < n; i++ {
		seed, err := hex.DecodeString(in.SeedsHex[i])
		if err != nil {
			return nil, err
		}
		r, err := newChaCha20Reader(seed, in.Run)
		if err != nil {
			return nil, err
		}
		kx, err := mixing.NewKX(r)
		if err != nil {
			return nil, err
		}
		kxs[i] = kx
		prngs[i] = r
		ecdhPubs[i] = kx.ECDHPublicKey
		pqPubs[i] = kx.PQPublicKey
	}

	allCts := make([][]mixing.PQCiphertext, n)
	ctHex := make([][]string, n)
	clearHex := make([][]string, n)
	afterEncapNext32 := make([]string, n)
	for i := 0; i < n; i++ {
		cts, err := kxs[i].Encapsulate(prngs[i], pqPubs, i)
		if err != nil {
			return nil, err
		}
		allCts[i] = cts
		ctHex[i] = make([]string, n)
		clearHex[i] = make([]string, n)
		for j := 0; j < n; j++ {
			ctHex[i][j] = hex.EncodeToString(cts[j][:])
			clearHex[i][j] = hex.EncodeToString(kxs[i].PQCleartexts[j][:])
		}
		afterEncapNext32[i] = hex.EncodeToString(prngs[i].next(32))
	}

	type peerResult struct {
		SRSecrets [][]string   `json:"sr_secrets"`
		DCSecrets [][][]string `json:"dc_secrets"`
	}
	peers := make([]peerResult, n)
	for i := 0; i < n; i++ {
		ctsForMe := make([]mixing.PQCiphertext, n)
		for from := 0; from < n; from++ {
			ctsForMe[from] = allCts[from][i]
		}
		rk := &mixing.RevealedKeys{
			ECDHPublicKeys: ecdhPubs,
			Ciphertexts:    ctsForMe,
			MyIndex:        uint32(i),
		}
		ss, err := kxs[i].SharedSecrets(rk, sid, in.Run, in.Mcounts)
		if err != nil {
			return nil, err
		}
		srOut := make([][]string, len(ss.SRSecrets))
		for a, row := range ss.SRSecrets {
			srOut[a] = make([]string, len(row))
			for b, cell := range row {
				srOut[a][b] = hex.EncodeToString(cell)
			}
		}
		dcOut := make([][][]string, len(ss.DCSecrets))
		for a, row := range ss.DCSecrets {
			dcOut[a] = make([][]string, len(row))
			for b, vec := range row {
				if vec == nil {
					dcOut[a][b] = nil
					continue
				}
				dcOut[a][b] = make([]string, len(vec))
				for c, elem := range vec {
					dcOut[a][b][c] = hex.EncodeToString(elem[:])
				}
			}
		}
		peers[i] = peerResult{SRSecrets: srOut, DCSecrets: dcOut}
	}

	return map[string]any{
		"cts_hex":             ctHex,
		"cleartexts_hex":      clearHex,
		"after_encap_next32":  afterEncapNext32,
		"peers":               peers,
	}, nil
}

func handleCommitmentAndPairing(raw json.RawMessage) (any, error) {
	var in struct {
		IdentityHex string   `json:"identity_hex"`
		SidHex      string   `json:"sid_hex"`
		Run         uint32   `json:"run"`
		SeedHex     string   `json:"seed_hex"`
		SRMsgsHex   []string `json:"sr_msgs_hex"`
		DCMsgsHex   []string `json:"dc_msgs_hex"`
		PRHex       string   `json:"pr_hex"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}

	idBytes, err := hex.DecodeString(in.IdentityHex)
	if err != nil || len(idBytes) != 33 {
		return nil, fmt.Errorf("bad identity_hex")
	}
	sidBytes, err := hex.DecodeString(in.SidHex)
	if err != nil || len(sidBytes) != 32 {
		return nil, fmt.Errorf("bad sid_hex")
	}
	seedBytes, err := hex.DecodeString(in.SeedHex)
	if err != nil || len(seedBytes) != 32 {
		return nil, fmt.Errorf("bad seed_hex")
	}
	srMsgs := make([][]byte, len(in.SRMsgsHex))
	for i, s := range in.SRMsgsHex {
		b, err := hex.DecodeString(s)
		if err != nil {
			return nil, err
		}
		srMsgs[i] = b
	}
	dcMsgs := make(wire.MixVect, len(in.DCMsgsHex))
	for i, s := range in.DCMsgsHex {
		b, err := hex.DecodeString(s)
		if err != nil || len(b) != 20 {
			return nil, fmt.Errorf("bad dc_msg[%d]", i)
		}
		copy(dcMsgs[i][:], b)
	}

	var id [33]byte
	copy(id[:], idBytes)
	var sid [32]byte
	copy(sid[:], sidBytes)
	var seed [32]byte
	copy(seed[:], seedBytes)
	rs := wire.NewMsgMixSecrets(id, sid, in.Run, seed, srMsgs, dcMsgs)
	h := blake256.New()
	comm := rs.Commitment(h)

	res := map[string]any{
		"commitment_hex": hex.EncodeToString(comm[:]),
	}

	if in.PRHex != "" {
		prBytes, err := hex.DecodeString(in.PRHex)
		if err != nil {
			return nil, err
		}
		var pr wire.MsgMixPairReq
		if err := pr.BtcDecode(bytes.NewReader(prBytes), wire.MixVersion); err != nil {
			return nil, err
		}
		pr.WriteHash(h)
		pairing, err := pr.Pairing()
		if err != nil {
			return nil, err
		}
		ph := pr.Hash()
		res["pr_hash_hex"] = hex.EncodeToString(ph[:])
		res["pr_pairing_hex"] = hex.EncodeToString(pairing)
		res["pr_serialize_size"] = pr.SerializeSize()
		res["pr_max_payload_v10"] = pr.MaxPayloadLength(wire.MixVersion)
		res["pr_max_payload_v9"] = pr.MaxPayloadLength(wire.MixVersion - 1)
	}
	return res, nil
}

// Mirror of dcrd/mixing@v0.7.5/mixclient/limits.go for exact differential.
func estimateInputSize(scriptSize int) int {
	return 32 + 4 + 1 + 8 + 4 + 4 + wire.VarIntSerializeSize(uint64(scriptSize)) + scriptSize + 4
}

func estimateOutputSize(scriptSize int) int {
	return 8 + 2 + wire.VarIntSerializeSize(uint64(scriptSize)) + scriptSize
}

func estimateP2PKHv0SerializeSize(inputs int, outputScriptSizes []int) int {
	txInsSize := inputs * estimateInputSize(1+73+1+33)
	var txOutsSize int
	for _, sz := range outputScriptSizes {
		txOutsSize += estimateOutputSize(sz)
	}
	return 12 + (2 * wire.VarIntSerializeSize(uint64(inputs))) +
		wire.VarIntSerializeSize(uint64(len(outputScriptSizes))) +
		txInsSize + txOutsSize
}

func handleCoinjoinSize(raw json.RawMessage) (any, error) {
	var in struct {
		Peers []struct {
			Inputs           int  `json:"inputs"`
			Mcount           int  `json:"mcount"`
			HasChange        bool `json:"has_change"`
			ChangeScriptSize int  `json:"change_script_size"`
		} `json:"peers"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	curInputs := 0
	var curOutSizes []int
	results := make([]map[string]any, len(in.Peers))
	for i, p := range in.Peers {
		totalInputs := curInputs + p.Inputs
		cand := make([]int, len(curOutSizes), len(curOutSizes)+p.Mcount+1)
		copy(cand, curOutSizes)
		for j := 0; j < p.Mcount; j++ {
			cand = append(cand, 25)
		}
		if p.HasChange {
			cand = append(cand, p.ChangeScriptSize)
		}
		est := estimateP2PKHv0SerializeSize(totalInputs, cand)
		accepted := est < mixing.MaxMixTxSerializeSize
		if accepted {
			curInputs = totalInputs
			curOutSizes = cand
		}
		results[i] = map[string]any{
			"estimated": est,
			"accepted":  accepted,
		}
	}
	return map[string]any{
		"results":          results,
		"final_inputs":     curInputs,
		"final_outputs":    len(curOutSizes),
		"final_size":       estimateP2PKHv0SerializeSize(curInputs, curOutSizes),
	}, nil
}

func handlePossibleCoinJoin(raw json.RawMessage) (any, error) {
	var in struct {
		TxHex string `json:"tx_hex"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	b, err := hex.DecodeString(in.TxHex)
	if err != nil {
		return nil, err
	}
	var tx wire.MsgTx
	if err := tx.FromBytes(b); err != nil {
		return nil, err
	}
	isMix, mixDenom, mixCount := wallet.PossibleCoinJoin(&tx)
	return map[string]any{
		"is_mix":    isMix,
		"mix_denom": mixDenom,
		"mix_count": mixCount,
	}, nil
}

var splitPoints = [10]dcrutil.Amount{
	1 << 36,
	1 << 34,
	1 << 32,
	1 << 30,
	1 << 28,
	1 << 26,
	1 << 24,
	1 << 22,
	1 << 20,
	1 << 18,
}

func smallestMixChange(feeRate dcrutil.Amount) dcrutil.Amount {
	inScriptSizes := []int{txsizes.RedeemP2PKHSigScriptSize}
	outScriptSizes := []int{txsizes.P2PKHPkScriptSize}
	size := txsizes.EstimateSerializeSizeFromScriptSizes(inScriptSizes, outScriptSizes, 0)
	fee := txrules.FeeForSerializeSize(feeRate, size)
	return fee + splitPoints[len(splitPoints)-1]
}

// Mirror of wallet/mixing.go MixOutput steps 10-12.
func handleDenomSelect(raw json.RawMessage) (any, error) {
	var in struct {
		Amount  int64  `json:"amount"`
		Sdiff   int64  `json:"sdiff"`
		FeeRate int64  `json:"fee_rate"`
		Net     string `json:"net"`
		Tip     uint32 `json:"tip"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	amount := dcrutil.Amount(in.Amount)
	sdiff := dcrutil.Amount(in.Sdiff)
	feeRate := dcrutil.Amount(in.FeeRate)
	smallest := smallestMixChange(feeRate)

	var mixValue, changeValue dcrutil.Amount
	var count uint32
	splitIdx := -1

	inSizes := []int{txsizes.RedeemP2PKHSigScriptSize}
	for i := 0; i < len(splitPoints); i++ {
		last := i == len(splitPoints)-1
		if !last && splitPoints[i] >= sdiff {
			continue
		}
		mixValue = splitPoints[i]
		count = uint32(amount / mixValue)
		if count > 4 {
			count = 4
		}
		for count > 0 {
			remValue := amount - dcrutil.Amount(count)*mixValue
			if remValue < 0 {
				count--
				continue
			}
			outSizes := make([]int, count)
			for j := range outSizes {
				outSizes[j] = txsizes.P2PKHPkScriptSize
			}
			sizeWithChange := txsizes.EstimateSerializeSizeFromScriptSizes(inSizes, outSizes, txsizes.P2PKHPkScriptSize)
			feeWithChange := txrules.FeeForSerializeSize(feeRate, sizeWithChange)
			changeValue = remValue - feeWithChange
			if last {
				changeValue = 0
			}
			if changeValue <= 0 {
				sizeNoChange := txsizes.EstimateSerializeSizeFromScriptSizes(inSizes, outSizes, 0)
				feeNoChange := txrules.FeeForSerializeSize(feeRate, sizeNoChange)
				if remValue < feeNoChange {
					count--
					continue
				}
				changeValue = 0
			}
			if changeValue < smallest {
				changeValue = 0
			}
			splitIdx = i
			break
		}
		if count > 0 {
			break
		}
	}

	res := map[string]any{
		"smallest_mix_change": int64(smallest),
		"found":               count > 0,
		"split_idx":           splitIdx,
		"mix_value":           int64(mixValue),
		"count":               count,
		"change_value":        int64(changeValue),
	}
	if in.Net != "" {
		params, err := paramsForNet(in.Net)
		if err != nil {
			return nil, err
		}
		res["max_expiry"] = mixing.MaxExpiry(in.Tip, params)
		res["dicemix_expiry"] = mixing.MaxExpiry(in.Tip, params) - 2
	}
	return res, nil
}

type mockPoolChain struct {
	params *chaincfg.Params
	height int64
	hash   chainhash.Hash
}

func (m *mockPoolChain) CurrentTip() (chainhash.Hash, int64) { return m.hash, m.height }
func (m *mockPoolChain) ChainParams() *chaincfg.Params       { return m.params }

func decodeMixMsg(cmd, hexStr string) (mixing.Message, error) {
	b, err := hex.DecodeString(hexStr)
	if err != nil {
		return nil, err
	}
	var m mixing.Message
	switch cmd {
	case wire.CmdMixPairReq:
		m = new(wire.MsgMixPairReq)
	case wire.CmdMixKeyExchange:
		m = new(wire.MsgMixKeyExchange)
	case wire.CmdMixCiphertexts:
		m = new(wire.MsgMixCiphertexts)
	case wire.CmdMixSlotReserve:
		m = new(wire.MsgMixSlotReserve)
	case wire.CmdMixFactoredPoly:
		m = new(wire.MsgMixFactoredPoly)
	case wire.CmdMixDCNet:
		m = new(wire.MsgMixDCNet)
	case wire.CmdMixConfirm:
		m = new(wire.MsgMixConfirm)
	case wire.CmdMixSecrets:
		m = new(wire.MsgMixSecrets)
	default:
		return nil, fmt.Errorf("unknown mix cmd %q", cmd)
	}
	if err := m.BtcDecode(bytes.NewReader(b), wire.MixVersion); err != nil {
		return nil, err
	}
	m.WriteHash(blake256.New())
	return m, nil
}

func handleMixpoolAccept(raw json.RawMessage) (any, error) {
	var in struct {
		Net       string `json:"net"`
		TipHeight int64  `json:"tip_height"`
		Messages  []struct {
			Cmd string `json:"cmd"`
			Hex string `json:"hex"`
			Src uint64 `json:"src"`
		} `json:"messages"`
		PairingHex string `json:"pairing_hex"`
		Epoch      uint64 `json:"epoch"`
		ExpireAt   uint32 `json:"expire_at"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := paramsForNet(in.Net)
	if err != nil {
		return nil, err
	}
	pool := mixpool.NewPool(&mockPoolChain{params: params, height: in.TipHeight})
	verdicts := make([]map[string]any, len(in.Messages))
	for i, item := range in.Messages {
		m, err := decodeMixMsg(item.Cmd, item.Hex)
		if err != nil {
			verdicts[i] = map[string]any{"decode_err": err.Error()}
			continue
		}
		accepted, err := pool.AcceptMessage(m, mixpool.Uint64Source(item.Src))
		mh := m.Hash()
		v := map[string]any{
			"hash_hex": hex.EncodeToString(mh[:]),
		}
		if err != nil {
			v["err"] = err.Error()
		} else {
			hashes := make([]string, len(accepted))
			for j, am := range accepted {
				ah := am.Hash()
				hashes[j] = hex.EncodeToString(ah[:])
			}
			v["accepted"] = hashes
		}
		verdicts[i] = v
	}

	var compatHashes []string
	if in.PairingHex != "" {
		pb, err := hex.DecodeString(in.PairingHex)
		if err != nil {
			return nil, err
		}
		prs := pool.CompatiblePRs(pb)
		compatHashes = make([]string, len(prs))
		for i, pr := range prs {
			ph := pr.Hash()
			compatHashes[i] = hex.EncodeToString(ph[:])
		}
	}
	var keHashes []string
	if in.PairingHex != "" && in.Epoch != 0 {
		pb, _ := hex.DecodeString(in.PairingHex)
		kes := pool.ReceiveKEsByPairing(pb, in.Epoch)
		keHashes = make([]string, len(kes))
		for i, ke := range kes {
			kh := ke.Hash()
			keHashes[i] = hex.EncodeToString(kh[:])
		}
	}
	if in.ExpireAt > 0 {
		pool.ExpireMessages(in.ExpireAt)
	}
	remainingPRs := pool.MixPRs()
	remHashes := make([]string, len(remainingPRs))
	for i, pr := range remainingPRs {
		rh := pr.Hash()
		remHashes[i] = hex.EncodeToString(rh[:])
	}
	return map[string]any{
		"epoch_secs":    int64(pool.Epoch() / time.Second),
		"verdicts":      verdicts,
		"compat_prs":    compatHashes,
		"kes_by_pair":   keHashes,
		"remaining_prs": remHashes,
	}, nil
}

func handleUtxoProof(raw json.RawMessage) (any, error) {
	var in struct {
		PrivHex string `json:"priv_hex"`
		Expires uint32 `json:"expires"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	privBytes, err := hex.DecodeString(in.PrivHex)
	if err != nil || len(privBytes) != 32 {
		return nil, fmt.Errorf("bad priv_hex")
	}
	priv := secp256k1.PrivKeyFromBytes(privBytes)
	pub := priv.PubKey().SerializeCompressed()
	kp := &utxoproof.Secp256k1KeyPair{Pub: pub, Priv: priv}
	sig, err := kp.SignUtxoProof(in.Expires)
	if err != nil {
		return nil, err
	}
	ok := utxoproof.ValidateSecp256k1P2PKH(pub, sig, in.Expires)
	return map[string]any{
		"pub_hex": hex.EncodeToString(pub),
		"sig_hex": hex.EncodeToString(sig),
		"valid":   ok,
	}, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"new_kx":                 handleNewKX,
		"shared_secrets":         handleSharedSecrets,
		"commitment_and_pairing": handleCommitmentAndPairing,
		"coinjoin_size":          handleCoinjoinSize,
		"possible_coinjoin":      handlePossibleCoinJoin,
		"denom_select":           handleDenomSelect,
		"mixpool_accept":         handleMixpoolAccept,
		"utxo_proof":             handleUtxoProof,
	})
}
