// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command staking is the Phase 9 differential oracle for staking, voting,
// VSP wire encoding/verification, and ticket-buyer window arithmetic. It links
// pinned dcrwallet 54b85b33, vspd/types/v3@v3.0.0, dcrd/blockchain/stake/v5,
// dcrd/blockchain/standalone/v2, dcrd/txscript/v4, and Go 1.27's crypto/ed25519,
// answering JSON-lines requests over stdin/stdout.
package main

import (
	"bytes"
	"context"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"

	"decred.org/dcrwallet/v5/deployments"
	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet/txrules"
	"github.com/decred/dcrd/blockchain/stake/v5"
	"github.com/decred/dcrd/blockchain/standalone/v2"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	dcrdtypes "github.com/decred/dcrd/rpc/jsonrpc/types/v4"
	"github.com/decred/dcrd/txscript/v4"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/txscript/v4/stdscript"
	"github.com/decred/dcrd/wire"
	vsptypes "github.com/decred/vspd/types/v3"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

const revocationFeeLimit = 1 << 14

func netParams(name string) (*chaincfg.Params, error) {
	switch name {
	case "mainnet":
		return chaincfg.MainNetParams(), nil
	case "testnet3":
		return chaincfg.TestNet3Params(), nil
	case "simnet":
		return chaincfg.SimNetParams(), nil
	case "regnet":
		return chaincfg.RegNetParams(), nil
	default:
		return nil, fmt.Errorf("unknown network %q", name)
	}
}

func handleVspErrorTable(raw json.RawMessage) (any, error) {
	var in struct {
		Codes []int64 `json:"codes"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	type entry struct {
		Code           int64  `json:"code"`
		HTTPStatus     int    `json:"http_status"`
		DefaultMessage string `json:"default_message"`
	}
	out := make([]entry, 0, len(in.Codes))
	for _, c := range in.Codes {
		ec := vsptypes.ErrorCode(c)
		out = append(out, entry{
			Code:           c,
			HTTPStatus:     ec.HTTPStatus(),
			DefaultMessage: ec.DefaultMessage(),
		})
	}
	return out, nil
}

func handleVspJSONEncode(raw json.RawMessage) (any, error) {
	var in struct {
		Kind           string            `json:"kind"`
		Timestamp      int64             `json:"timestamp"`
		TicketHash     string            `json:"tickethash"`
		TicketHex      string            `json:"tickethex"`
		ParentHex      string            `json:"parenthex"`
		FeeTx          string            `json:"feetx"`
		VotingKey      string            `json:"votingkey"`
		AltSignAddress string            `json:"altsignaddress"`
		VoteChoices    map[string]string `json:"votechoices"`
		TSpendPolicy   map[string]string `json:"tspendpolicy"`
		TreasuryPolicy map[string]string `json:"treasurypolicy"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var encoded []byte
	var err error
	switch in.Kind {
	case "feeaddress":
		encoded, err = json.Marshal(vsptypes.FeeAddressRequest{
			Timestamp:  in.Timestamp,
			TicketHash: in.TicketHash,
			TicketHex:  in.TicketHex,
			ParentHex:  in.ParentHex,
		})
	case "payfee":
		vc := in.VoteChoices
		if vc == nil {
			vc = map[string]string{}
		}
		ts := in.TSpendPolicy
		if ts == nil {
			ts = map[string]string{}
		}
		tr := in.TreasuryPolicy
		if tr == nil {
			tr = map[string]string{}
		}
		encoded, err = json.Marshal(vsptypes.PayFeeRequest{
			Timestamp:      in.Timestamp,
			TicketHash:     in.TicketHash,
			FeeTx:          in.FeeTx,
			VotingKey:      in.VotingKey,
			VoteChoices:    vc,
			TSpendPolicy:   ts,
			TreasuryPolicy: tr,
		})
	case "setvotechoices":
		vc := in.VoteChoices
		if vc == nil {
			vc = map[string]string{}
		}
		ts := in.TSpendPolicy
		if ts == nil {
			ts = map[string]string{}
		}
		tr := in.TreasuryPolicy
		if tr == nil {
			tr = map[string]string{}
		}
		encoded, err = json.Marshal(vsptypes.SetVoteChoicesRequest{
			Timestamp:      in.Timestamp,
			TicketHash:     in.TicketHash,
			VoteChoices:    vc,
			TSpendPolicy:   ts,
			TreasuryPolicy: tr,
		})
	case "ticketstatus":
		encoded, err = json.Marshal(vsptypes.TicketStatusRequest{
			TicketHash: in.TicketHash,
		})
	case "setaltsignaddr":
		encoded, err = json.Marshal(vsptypes.SetAltSignAddrRequest{
			Timestamp:      in.Timestamp,
			TicketHash:     in.TicketHash,
			TicketHex:      in.TicketHex,
			ParentHex:      in.ParentHex,
			AltSignAddress: in.AltSignAddress,
		})
	default:
		return nil, fmt.Errorf("unknown kind %q", in.Kind)
	}
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"json":   string(encoded),
		"base64": base64.StdEncoding.EncodeToString(encoded),
	}, nil
}

func handleEd25519Verify(raw json.RawMessage) (any, error) {
	var in struct {
		PubKeyHex string `json:"pubkey_hex"`
		MsgHex    string `json:"msg_hex"`
		SigHex    string `json:"sig_hex"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	pub, err := hex.DecodeString(in.PubKeyHex)
	if err != nil {
		return nil, err
	}
	msg, err := hex.DecodeString(in.MsgHex)
	if err != nil {
		return nil, err
	}
	sig, err := hex.DecodeString(in.SigHex)
	if err != nil {
		return nil, err
	}
	if len(pub) != ed25519.PublicKeySize {
		return map[string]any{"valid": false, "bad_pubkey_len": true}, nil
	}
	valid := ed25519.Verify(ed25519.PublicKey(pub), msg, sig)
	return map[string]any{"valid": valid, "bad_pubkey_len": false}, nil
}

func handleEd25519Sign(raw json.RawMessage) (any, error) {
	var in struct {
		SeedHex string `json:"seed_hex"`
		MsgHex  string `json:"msg_hex"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	seed, err := hex.DecodeString(in.SeedHex)
	if err != nil {
		return nil, err
	}
	msg, err := hex.DecodeString(in.MsgHex)
	if err != nil {
		return nil, err
	}
	if len(seed) != ed25519.SeedSize {
		return nil, fmt.Errorf("seed must be 32 bytes, got %d", len(seed))
	}
	priv := ed25519.NewKeyFromSeed(seed)
	pub := priv.Public().(ed25519.PublicKey)
	sig := ed25519.Sign(priv, msg)
	return map[string]any{
		"pubkey_hex": hex.EncodeToString(pub),
		"sig_hex":    hex.EncodeToString(sig),
		"sig_b64":    base64.StdEncoding.EncodeToString(sig),
	}, nil
}

// Verbatim makeTicket logic from dcrwallet 54b85b33 wallet/createtx.go:923-992.
func handleMakeTicket(raw json.RawMessage) (any, error) {
	var in struct {
		Network          string `json:"network"`
		SplitHash        string `json:"split_hash"`
		SplitIndex       uint32 `json:"split_index"`
		SplitValue       int64  `json:"split_value"`
		VoteHash160Hex   string `json:"vote_hash160_hex"`
		VoteIsP2SH       bool   `json:"vote_is_p2sh"`
		CommitHash160Hex string `json:"commit_hash160_hex"`
		CommitIsP2SH     bool   `json:"commit_is_p2sh"`
		TicketCost       int64  `json:"ticket_cost"`
		Expiry           uint32 `json:"expiry"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := netParams(in.Network)
	if err != nil {
		return nil, err
	}
	splitHash, err := chainhash.NewHashFromStr(in.SplitHash)
	if err != nil {
		return nil, err
	}
	voteH160, err := hex.DecodeString(in.VoteHash160Hex)
	if err != nil {
		return nil, err
	}
	commitH160, err := hex.DecodeString(in.CommitHash160Hex)
	if err != nil {
		return nil, err
	}
	var addrVote stdaddr.StakeAddress
	if in.VoteIsP2SH {
		addrVote, err = stdaddr.NewAddressScriptHashV0FromHash(voteH160, params)
	} else {
		addrVote, err = stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(voteH160, params)
	}
	if err != nil {
		return nil, err
	}
	var addrSubsidy stdaddr.StakeAddress
	if in.CommitIsP2SH {
		addrSubsidy, err = stdaddr.NewAddressScriptHashV0FromHash(commitH160, params)
	} else {
		addrSubsidy, err = stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(commitH160, params)
	}
	if err != nil {
		return nil, err
	}

	mtx := wire.NewMsgTx()
	outpoint := wire.NewOutPoint(splitHash, in.SplitIndex, wire.TxTreeRegular)
	mtx.AddTxIn(wire.NewTxIn(outpoint, in.SplitValue, []byte{}))

	vers, pkScript := addrVote.VotingRightsScript()
	mtx.AddTxOut(&wire.TxOut{Value: in.TicketCost, PkScript: pkScript, Version: vers})

	_, amountsCommitted, err := stake.SStxNullOutputAmounts(
		[]int64{in.SplitValue}, []int64{0}, in.TicketCost)
	if err != nil {
		return nil, err
	}

	zeroed := [20]byte{}
	addrZeroed, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(zeroed[:], params)
	if err != nil {
		return nil, err
	}
	vers, pkScript = addrSubsidy.RewardCommitmentScript(amountsCommitted[0], 0, revocationFeeLimit)
	mtx.AddTxOut(&wire.TxOut{Value: 0, PkScript: pkScript, Version: vers})

	vers, pkScript = addrZeroed.StakeChangeScript()
	mtx.AddTxOut(&wire.TxOut{Value: 0, PkScript: pkScript, Version: vers})

	if err := stake.CheckSStx(mtx); err != nil {
		return nil, errors.E(errors.Op("stake.CheckSStx"), errors.Bug, err)
	}
	mtx.Expiry = in.Expiry

	var buf bytes.Buffer
	if err := mtx.Serialize(&buf); err != nil {
		return nil, err
	}
	return map[string]any{
		"tx_hex":  hex.EncodeToString(buf.Bytes()),
		"tx_hash": mtx.TxHash().String(),
		"is_sstx": stake.IsSStx(mtx),
	}, nil
}

// Verbatim newVoteScript + createUnsignedVote + treasury vote output from
// dcrwallet 54b85b33 wallet/createtx.go:2076-2176 and wallet/chainntfns.go:804-842.
func handleCreateUnsignedVote(raw json.RawMessage) (any, error) {
	type treasuryVote struct {
		TSpendHash string `json:"tspend_hash"`
		Policy     uint8  `json:"policy"`
	}
	var in struct {
		Network       string         `json:"network"`
		TicketHex     string         `json:"ticket_hex"`
		BlockHeight   int32          `json:"block_height"`
		BlockHash     string         `json:"block_hash"`
		VoteBits      uint16         `json:"vote_bits"`
		ExtendedHex   string         `json:"extended_hex"`
		DCP0010Active bool           `json:"dcp0010_active"`
		DCP0012Active bool           `json:"dcp0012_active"`
		TreasuryVotes []treasuryVote `json:"treasury_votes"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := netParams(in.Network)
	if err != nil {
		return nil, err
	}
	ticketBytes, err := hex.DecodeString(in.TicketHex)
	if err != nil {
		return nil, err
	}
	ticketPurchase := wire.NewMsgTx()
	if err := ticketPurchase.Deserialize(bytes.NewReader(ticketBytes)); err != nil {
		return nil, err
	}
	ticketHash := ticketPurchase.TxHash()
	blockHash, err := chainhash.NewHashFromStr(in.BlockHash)
	if err != nil {
		return nil, err
	}
	extBits, err := hex.DecodeString(in.ExtendedHex)
	if err != nil {
		return nil, err
	}
	voteBits := stake.VoteBits{Bits: in.VoteBits, ExtendedBits: extBits}

	ticketPayKinds, ticketHash160s, ticketValues, _, _, _ :=
		stake.TxSStxStakeOutputInfo(ticketPurchase)

	ssv := standalone.SSVOriginal
	switch {
	case in.DCP0012Active:
		ssv = standalone.SSVDCP0012
	case in.DCP0010Active:
		ssv = standalone.SSVDCP0010
	}
	subsidyCache := standalone.NewSubsidyCache(params)
	subsidy := subsidyCache.CalcStakeVoteSubsidyV3(int64(in.BlockHeight), ssv)
	voteRewardValues := stake.CalculateRewards(ticketValues,
		ticketPurchase.TxOut[0].Value, subsidy)

	vote := wire.NewMsgTx()
	stakebaseOutPoint := wire.NewOutPoint(&chainhash.Hash{}, ^uint32(0), wire.TxTreeRegular)
	vote.AddTxIn(wire.NewTxIn(stakebaseOutPoint, subsidy, params.StakeBaseSigScript))

	ticketOutPoint := wire.NewOutPoint(&ticketHash, 0, wire.TxTreeStake)
	vote.AddTxIn(wire.NewTxIn(ticketOutPoint, ticketPurchase.TxOut[0].Value, nil))

	blockRefScript, _ := txscript.GenerateSSGenBlockRef(*blockHash, uint32(in.BlockHeight))
	vote.AddTxOut(&wire.TxOut{
		Value:    0,
		Version:  wire.DefaultPkScriptVersion,
		PkScript: blockRefScript,
	})

	vbBytes := make([]byte, 2+len(voteBits.ExtendedBits))
	binary.LittleEndian.PutUint16(vbBytes[0:2], voteBits.Bits)
	copy(vbBytes[2:], voteBits.ExtendedBits)
	voteScript, err := stdscript.ProvablyPruneableScriptV0(vbBytes)
	if err != nil {
		return nil, err
	}
	vote.AddTxOut(&wire.TxOut{
		Value:    0,
		Version:  wire.DefaultPkScriptVersion,
		PkScript: voteScript,
	})

	for i, hash160 := range ticketHash160s {
		var addr stdaddr.StakeAddress
		if ticketPayKinds[i] {
			addr, err = stdaddr.NewAddressScriptHashV0FromHash(hash160, params)
		} else {
			addr, err = stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(hash160, params)
		}
		if err != nil {
			return nil, err
		}
		vers, script := addr.PayVoteCommitmentScript()
		vote.AddTxOut(&wire.TxOut{
			Value:    voteRewardValues[i],
			Version:  vers,
			PkScript: script,
		})
	}

	if len(in.TreasuryVotes) > 0 {
		tVotes := make([]byte, 0, 2+33*len(in.TreasuryVotes))
		tVotes = append(tVotes, 'T', 'V')
		for _, tv := range in.TreasuryVotes {
			h, err := chainhash.NewHashFromStr(tv.TSpendHash)
			if err != nil {
				return nil, err
			}
			tVotes = append(tVotes, h[:]...)
			tVotes = append(tVotes, tv.Policy)
		}
		var b txscript.ScriptBuilder
		b.AddOp(txscript.OP_RETURN)
		b.AddData(tVotes)
		tspendVoteScript, err := b.Script()
		if err != nil {
			return nil, err
		}
		vote.AddTxOut(wire.NewTxOut(0, tspendVoteScript))
		vote.Version = 3
	}

	var buf bytes.Buffer
	if err := vote.Serialize(&buf); err != nil {
		return nil, err
	}
	return map[string]any{
		"tx_hex":   hex.EncodeToString(buf.Bytes()),
		"tx_hash":  vote.TxHash().String(),
		"subsidy":  subsidy,
		"is_ssgen": stake.IsSSGen(vote),
	}, nil
}

func handleStakePoolTicketFee(raw json.RawMessage) (any, error) {
	var in struct {
		Network       string  `json:"network"`
		StakeDiff     int64   `json:"stake_diff"`
		RelayFee      int64   `json:"relay_fee"`
		Height        int32   `json:"height"`
		PoolFee       float64 `json:"pool_fee"`
		DCP0010Active bool    `json:"dcp0010_active"`
		DCP0012Active bool    `json:"dcp0012_active"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := netParams(in.Network)
	if err != nil {
		return nil, err
	}
	fee := txrules.StakePoolTicketFee(
		dcrutil.Amount(in.StakeDiff),
		dcrutil.Amount(in.RelayFee),
		in.Height,
		in.PoolFee,
		params,
		in.DCP0010Active,
		in.DCP0012Active,
	)
	return map[string]any{
		"fee":   int64(fee),
		"valid": txrules.ValidPoolFeeRate(in.PoolFee),
	}, nil
}

type staticQuerier struct {
	agendas map[string]dcrdtypes.AgendaInfo
}

func (q staticQuerier) Deployments(context.Context) (map[string]dcrdtypes.AgendaInfo, error) {
	return q.agendas, nil
}

func handleDeploymentsActive(raw json.RawMessage) (any, error) {
	var in struct {
		Network string                          `json:"network"`
		Height  int32                           `json:"height"`
		Agendas map[string]dcrdtypes.AgendaInfo `json:"agendas"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := netParams(in.Network)
	if err != nil {
		return nil, err
	}
	q := staticQuerier{agendas: in.Agendas}
	d10, err := deployments.DCP0010Active(context.Background(), in.Height, params, q)
	if err != nil {
		return nil, err
	}
	d12, err := deployments.DCP0012Active(context.Background(), in.Height, params, q)
	if err != nil {
		return nil, err
	}
	return map[string]any{
		"dcp0010": d10,
		"dcp0012": d12,
	}, nil
}

func handleTicketBuyerWindow(raw json.RawMessage) (any, error) {
	var in struct {
		Network string  `json:"network"`
		Heights []int32 `json:"heights"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	params, err := netParams(in.Network)
	if err != nil {
		return nil, err
	}
	type step struct {
		Height            int32 `json:"height"`
		Cancelled         bool  `json:"cancelled"`
		Skipped           bool  `json:"skipped"`
		NextIntervalStart int32 `json:"next_interval_start"`
		Expiry            int32 `json:"expiry"`
	}
	var nextIntervalStart, expiry int32
	w := int32(params.StakeDiffWindowSize)
	out := make([]step, 0, len(in.Heights))
	for _, h := range in.Heights {
		var cancelled, skipped bool
		if h+2 >= nextIntervalStart {
			cancelled = true
			nextIntervalStart = (h/w + 1) * w
			if h+2 == nextIntervalStart {
				skipped = true
				out = append(out, step{
					Height:            h,
					Cancelled:         cancelled,
					Skipped:           skipped,
					NextIntervalStart: nextIntervalStart,
					Expiry:            expiry,
				})
				continue
			}
			expiry = nextIntervalStart
			if h+1 == nextIntervalStart {
				expiry += w
			}
		}
		out = append(out, step{
			Height:            h,
			Cancelled:         cancelled,
			Skipped:           skipped,
			NextIntervalStart: nextIntervalStart,
			Expiry:            expiry,
		})
	}
	return out, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"vsp_error_table":       handleVspErrorTable,
		"vsp_json_encode":       handleVspJSONEncode,
		"ed25519_verify":        handleEd25519Verify,
		"ed25519_sign":          handleEd25519Sign,
		"make_ticket":           handleMakeTicket,
		"create_unsigned_vote":  handleCreateUnsignedVote,
		"stake_pool_ticket_fee": handleStakePoolTicketFee,
		"deployments_active":    handleDeploymentsActive,
		"ticketbuyer_window":    handleTicketBuyerWindow,
	})
}
