// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command mixinterop runs genuine upstream dcrd/mixing@v0.7.5/mixclient peers
// bridged over stdin/stdout NDJSON to Rust purse-mixclient peers for Phase 11
// Slice P5 cross-language honest and disruption/blame interop tests.
package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"sync"
	"time"

	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/crypto/blake256"
	"github.com/decred/dcrd/crypto/rand"
	"github.com/decred/dcrd/dcrec/secp256k1/v4"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/mixing/mixclient"
	"github.com/decred/dcrd/mixing/mixpool"
	"github.com/decred/dcrd/txscript/v4"
	"github.com/decred/dcrd/txscript/v4/sign"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/decred/slog"
)

type inMsg struct {
	Type           string   `json:"type"`
	StartHeight    uint32   `json:"start_height,omitempty"`
	MixValue       int64    `json:"mix_value,omitempty"`
	Mcounts        []uint32 `json:"mcounts,omitempty"`
	WithChange     bool     `json:"with_change,omitempty"`
	CorruptGoCT    bool     `json:"corrupt_go_ct,omitempty"`
	StageTimeoutMs int64    `json:"stage_timeout_ms,omitempty"`
	EpochDurSecs   int64    `json:"epoch_dur_secs,omitempty"`
	EpochSecs      int64    `json:"epoch_secs,omitempty"`
	Cmd            string   `json:"cmd,omitempty"`
	Hex            string   `json:"hex,omitempty"`
}

type outMsg struct {
	Type    string            `json:"type"`
	Cmd     string            `json:"cmd,omitempty"`
	Hex     string            `json:"hex,omitempty"`
	TxHash  string            `json:"tx_hash,omitempty"`
	TxHex   string            `json:"tx_hex,omitempty"`
	Peer    int               `json:"peer,omitempty"`
	Err     string            `json:"err,omitempty"`
	Scripts map[string]string `json:"scripts,omitempty"`
}

type jsonSink struct {
	mu  sync.Mutex
	enc *json.Encoder
}

func (s *jsonSink) send(m outMsg) {
	s.mu.Lock()
	defer s.mu.Unlock()
	_ = s.enc.Encode(m)
}

type testChain struct {
	params *chaincfg.Params
	height int64
}

func (c *testChain) CurrentTip() (chainhash.Hash, int64) {
	var h chainhash.Hash
	h[0] = byte(c.height)
	return h, c.height
}

func (c *testChain) ChainParams() *chaincfg.Params {
	return c.params
}

type interopWallet struct {
	params *chaincfg.Params
	height uint32
	mp     *mixpool.Pool
	sink   *jsonSink

	mu        sync.Mutex
	keysByScr map[string]*secp256k1.PrivateKey
}

func newInteropWallet(params *chaincfg.Params, height uint32, sink *jsonSink) *interopWallet {
	bc := &testChain{params: params, height: int64(height)}
	return &interopWallet{
		params:    params,
		height:    height,
		mp:        mixpool.NewPool(bc),
		sink:      sink,
		keysByScr: make(map[string]*secp256k1.PrivateKey),
	}
}

func (w *interopWallet) BestBlock() (uint32, chainhash.Hash) {
	var h chainhash.Hash
	h[0] = byte(w.height)
	return w.height, h
}

func (w *interopWallet) Mixpool() *mixpool.Pool {
	return w.mp
}

func (w *interopWallet) newP2PKHScript() ([]byte, *secp256k1.PrivateKey, error) {
	priv, err := secp256k1.GeneratePrivateKeyFromRand(rand.Reader())
	if err != nil {
		return nil, nil, err
	}
	pub := priv.PubKey().SerializeCompressed()
	h160 := stdaddr.Hash160(pub)
	addr, err := stdaddr.NewAddressPubKeyHashEcdsaSecp256k1V0(h160, w.params)
	if err != nil {
		return nil, nil, err
	}
	_, script := addr.PaymentScript()
	w.mu.Lock()
	w.keysByScr[string(script)] = priv
	w.mu.Unlock()
	return script, priv, nil
}

func (w *interopWallet) genFunc() mixclient.GenFunc {
	return func(mcount uint32) (wire.MixVect, error) {
		outs := make(wire.MixVect, mcount)
		for i := range outs {
			priv, err := secp256k1.GeneratePrivateKeyFromRand(rand.Reader())
			if err != nil {
				return nil, err
			}
			copy(outs[i][:], stdaddr.Hash160(priv.PubKey().SerializeCompressed()))
		}
		return outs, nil
	}
}

func (w *interopWallet) SubmitMixMessage(ctx context.Context, msg mixing.Message) error {
	_, err := w.mp.AcceptMessage(msg, mixpool.ZeroSource)
	if err != nil {
		return err
	}

	var buf bytes.Buffer
	if err := msg.BtcEncode(&buf, wire.MixVersion); err != nil {
		return err
	}
	w.sink.send(outMsg{
		Type: "mix_msg",
		Cmd:  msg.Command(),
		Hex:  hex.EncodeToString(buf.Bytes()),
	})
	return nil
}

func (w *interopWallet) SignInput(tx *wire.MsgTx, index int, prevScript []byte) error {
	w.mu.Lock()
	priv, ok := w.keysByScr[string(prevScript)]
	w.mu.Unlock()
	if !ok {
		return fmt.Errorf("missing key for prevScript %x", prevScript)
	}
	sigScript, err := sign.SignatureScript(tx, index, prevScript, txscript.SigHashAll, priv.Serialize(), 0, true)
	if err != nil {
		return err
	}
	tx.TxIn[index].SignatureScript = sigScript
	return nil
}

func (w *interopWallet) PublishTransaction(ctx context.Context, tx *wire.MsgTx) error {
	b, err := tx.Bytes()
	if err != nil {
		return err
	}
	w.sink.send(outMsg{
		Type:   "publish_tx",
		TxHash: tx.TxHash().String(),
		TxHex:  hex.EncodeToString(b),
	})
	return nil
}

// setUnexportedField sets an unexported field on *mixclient.Client for fast,
// deterministic epoch ticking in tests (using reflect.Value.Addr().UnsafePointer(),
// which is go-vet clean).
func setUnexportedField(target any, name string, val any) {
	v := reflect.ValueOf(target).Elem().FieldByName(name)
	if !v.IsValid() {
		panic(fmt.Sprintf("mixclient.Client missing field %q", name))
	}
	reflect.NewAt(v.Type(), v.Addr().UnsafePointer()).Elem().Set(reflect.ValueOf(val))
}

// installTestHooks registers Go `hookBeforeRun` (to reset deadlines relative to
// `time.Now()`) and optionally `hookBeforePeerCTPublish` (to inject a Go-side
// CT disruption so Rust's cryptographic blame verification is exercised against
// a misbehaving Go peer).
func installTestHooks(client *mixclient.Client, st time.Duration, corruptGoCT bool) {
	hooksField := reflect.ValueOf(client).Elem().FieldByName("testHooks")
	if !hooksField.IsValid() {
		panic("mixclient.Client missing testHooks field")
	}
	mapType := hooksField.Type()
	keyType := mapType.Key()
	fnType := mapType.Elem()

	hookMap := reflect.MakeMap(mapType)
	beforeRunKey := reflect.ValueOf("before run").Convert(keyType)
	beforeRunFn := reflect.MakeFunc(fnType, func(args []reflect.Value) []reflect.Value {
		ps := args[1].Elem()
		d := ps.FieldByName("deadlines")
		now := time.Now()
		setTime := func(field string, t time.Time) {
			f := d.FieldByName(field)
			reflect.NewAt(f.Type(), f.Addr().UnsafePointer()).Elem().Set(reflect.ValueOf(t))
		}
		setTime("recvKE", now.Add(1*st))
		setTime("recvCT", now.Add(2*st))
		setTime("recvSR", now.Add(3*st))
		setTime("recvDC", now.Add(4*st))
		setTime("recvDCRS", now.Add(4*st+400*time.Millisecond))
		setTime("recvCM", now.Add(5*st+400*time.Millisecond))
		return nil
	})
	hookMap.SetMapIndex(beforeRunKey, beforeRunFn)

	if corruptGoCT {
		var mu sync.Mutex
		corrupted := false
		beforeCTKey := reflect.ValueOf("before CT publish").Convert(keyType)
		beforeCTFn := reflect.MakeFunc(fnType, func(args []reflect.Value) []reflect.Value {
			mu.Lock()
			if corrupted {
				mu.Unlock()
				return nil
			}
			corrupted = true
			mu.Unlock()

			peerVal := args[3].Elem()
			ctField := peerVal.FieldByName("ct")
			ct := reflect.NewAt(ctField.Type(), ctField.Addr().UnsafePointer()).Elem().Interface().(*wire.MsgMixCiphertexts)
			if ct != nil && len(ct.Ciphertexts) > 0 {
				vk := uint32(peerVal.FieldByName("myVk").Uint())
				target := 0
				if vk == 0 && len(ct.Ciphertexts) > 1 {
					target = 1
				}
				ct.Ciphertexts[target][0] ^= 0xff
			}
			return nil
		})
		hookMap.SetMapIndex(beforeCTKey, beforeCTFn)
	}

	reflect.NewAt(mapType, hooksField.Addr().UnsafePointer()).Elem().Set(hookMap)
}

func decodeMixMessage(cmd, hexStr string) (mixing.Message, error) {
	raw, err := hex.DecodeString(hexStr)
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
	if err := m.BtcDecode(bytes.NewReader(raw), wire.MixVersion); err != nil {
		return nil, err
	}
	m.WriteHash(blake256.New())
	return m, nil
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	scanner.Buffer(make([]byte, 1024*1024), 16*1024*1024)
	sink := &jsonSink{enc: json.NewEncoder(os.Stdout)}

	if !scanner.Scan() {
		os.Exit(1)
	}
	var start inMsg
	if err := json.Unmarshal(scanner.Bytes(), &start); err != nil || start.Type != "start" {
		fmt.Fprintf(os.Stderr, "expected start message, got %q (err=%v)\n", scanner.Text(), err)
		os.Exit(1)
	}

	params := chaincfg.TestNet3Params()
	w := newInteropWallet(params, start.StartHeight, sink)
	client := mixclient.NewClient(w)
	if os.Getenv("MIXINTEROP_DEBUG") != "" {
		bknd := slog.NewBackend(os.Stderr)
		l := bknd.Logger("GO-MIXC")
		l.SetLevel(slog.LevelTrace)
		client.SetLogger(l)
	}

	testWaiting := make(chan struct{})
	testTickC := make(chan time.Time)
	stageTimeout := time.Duration(start.StageTimeoutMs) * time.Millisecond
	if stageTimeout <= 0 {
		stageTimeout = 1500 * time.Millisecond
	}
	setUnexportedField(client, "testWaiting", testWaiting)
	setUnexportedField(client, "testTickC", testTickC)
	setUnexportedField(client, "stageTimeout", stageTimeout)
	if start.EpochDurSecs > 0 {
		setUnexportedField(client, "epoch", time.Duration(start.EpochDurSecs)*time.Second)
	}
	setUnexportedField(client, "maxJitter", time.Millisecond)
	setUnexportedField(client, "peerJitter", time.Millisecond)
	installTestHooks(client, stageTimeout, start.CorruptGoCT)

	// Build synthetic funded UTXOs & CoinJoins for the requested Go peers.
	inputTx := wire.NewMsgTx()
	privs := make([]*secp256k1.PrivateKey, len(start.Mcounts))
	changeOuts := make([]*wire.TxOut, len(start.Mcounts))
	for i, mc := range start.Mcounts {
		script, priv, err := w.newP2PKHScript()
		if err != nil {
			fmt.Fprintf(os.Stderr, "newP2PKHScript: %v\n", err)
			os.Exit(1)
		}
		privs[i] = priv
		extra := int64(100_000)
		if start.WithChange {
			chScript, _, err := w.newP2PKHScript()
			if err != nil {
				fmt.Fprintf(os.Stderr, "newP2PKHScript(change): %v\n", err)
				os.Exit(1)
			}
			chVal := int64(50_000_000 + i*10_000)
			changeOuts[i] = &wire.TxOut{
				Value:    chVal,
				Version:  0,
				PkScript: chScript,
			}
			extra += chVal
		}
		inputTx.TxOut = append(inputTx.TxOut, &wire.TxOut{
			Value:    start.MixValue*int64(mc) + extra,
			Version:  0,
			PkScript: script,
		})
	}
	txHash := inputTx.TxHash()
	expiry := start.StartHeight + 10
	cjs := make([]*mixclient.CoinJoin, len(start.Mcounts))
	scripts := make(map[string]string, len(start.Mcounts))
	for i, mc := range start.Mcounts {
		cj := mixclient.NewCoinJoin(w.genFunc(), changeOuts[i], start.MixValue, expiry, mc)
		op := wire.OutPoint{Hash: txHash, Index: uint32(i), Tree: wire.TxTreeRegular}
		out := inputTx.TxOut[i]
		txIn := wire.NewTxIn(&op, out.Value, nil)
		if err := cj.AddInput(txIn, out.PkScript, out.Version, privs[i]); err != nil {
			fmt.Fprintf(os.Stderr, "AddInput: %v\n", err)
			os.Exit(1)
		}
		scripts[fmt.Sprintf("%s:%d", txHash.String(), i)] = hex.EncodeToString(out.PkScript)
		cjs[i] = cj
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	var wg sync.WaitGroup
	// Forward testWaiting signals to Rust.
	wg.Add(1)
	go func() {
		defer wg.Done()
		for {
			select {
			case <-ctx.Done():
				return
			case <-testWaiting:
				sink.send(outMsg{Type: "waiting"})
			}
		}
	}()

	// Run Go mixclient.
	wg.Add(1)
	go func() {
		defer wg.Done()
		_ = client.Run(ctx)
	}()

	sink.send(outMsg{Type: "ready", Scripts: scripts})

	var peerWG sync.WaitGroup
	for scanner.Scan() {
		var cmd inMsg
		if err := json.Unmarshal(scanner.Bytes(), &cmd); err != nil {
			fmt.Fprintf(os.Stderr, "bad input json: %v\n", err)
			continue
		}
		switch cmd.Type {
		case "start_peers":
			for i, cj := range cjs {
				peerIdx := i
				peerCJ := cj
				peerWG.Add(1)
				go func() {
					defer peerWG.Done()
					err := client.Dicemix(ctx, peerCJ)
					res := outMsg{
						Type: "peer_done",
						Peer: peerIdx,
					}
					if err != nil {
						res.Err = err.Error()
					} else {
						res.TxHash = peerCJ.Tx().TxHash().String()
					}
					sink.send(res)
				}()
			}
		case "tick":
			t := time.Unix(cmd.EpochSecs, 0).UTC()
			select {
			case testTickC <- t:
			case <-ctx.Done():
			}
		case "mix_msg":
			m, err := decodeMixMessage(cmd.Cmd, cmd.Hex)
			if err != nil {
				fmt.Fprintf(os.Stderr, "decodeMixMessage(%s): %v\n", cmd.Cmd, err)
				continue
			}
			if _, err := w.mp.AcceptMessage(m, mixpool.Uint64Source(1)); err != nil && os.Getenv("MIXINTEROP_DEBUG") != "" {
				fmt.Fprintf(os.Stderr, "Go AcceptMessage(%s): %v\n", cmd.Cmd, err)
			}
		case "stop":
			cancel()
			peerWG.Wait()
			wg.Wait()
			return
		}
	}
	cancel()
	peerWG.Wait()
	wg.Wait()
}
