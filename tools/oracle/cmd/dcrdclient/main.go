// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Oracle exercising upstream decred.org/dcrwallet/v5/rpc/client/dcrd directly
// (parity pin 54b85b33): every typed RPC method (request wire encoding,
// decoded results, error op/kind, duplicate-tx handling) and all five
// notification decoders.
package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"sync"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/rpc/client/dcrd"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/mixing"
	"github.com/decred/dcrd/txscript/v4/stdaddr"
	"github.com/decred/dcrd/wire"
	"github.com/gorilla/websocket"
	"github.com/jrick/wsrpc/v2"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

type recordedCall struct {
	Method string   `json:"method"`
	Params []string `json:"params"`
}

type scriptedReply struct {
	Result     json.RawMessage `json:"result,omitempty"`
	AbsentRes  bool            `json:"absent_result,omitempty"`
	RPCError   *wsrpc.Error    `json:"rpc_error,omitempty"`
	PlainError string          `json:"plain_error,omitempty"`
}

type mockCaller struct {
	mu      sync.Mutex
	replies []scriptedReply
	idx     int
	calls   []recordedCall
	// Optional key-indexed replies for concurrent methods (getblock / getcfilterv2)
	// keyed by "<method>:<param0_raw_json>".
	byKey map[string]scriptedReply
}

func (m *mockCaller) String() string { return "ws://oracle-mock/ws" }

func (m *mockCaller) Call(_ context.Context, method string, res any, args ...any) error {
	params := make([]string, len(args))
	for i, a := range args {
		b, err := json.Marshal(a)
		if err != nil {
			return fmt.Errorf("marshal arg %d: %w", i, err)
		}
		params[i] = string(b)
	}

	m.mu.Lock()
	m.calls = append(m.calls, recordedCall{Method: method, Params: params})
	var rep scriptedReply
	var found bool
	if m.byKey != nil && len(params) > 0 {
		if r, ok := m.byKey[method+":"+params[0]]; ok {
			rep = r
			found = true
		}
	}
	if !found {
		if m.idx >= len(m.replies) {
			m.mu.Unlock()
			return fmt.Errorf("unexpected extra call %s", method)
		}
		rep = m.replies[m.idx]
		m.idx++
	}
	m.mu.Unlock()

	if rep.RPCError != nil {
		e := *rep.RPCError
		return &e
	}
	if rep.PlainError != "" {
		return errors.New(rep.PlainError)
	}
	if res == nil {
		return nil
	}
	if rep.AbsentRes || len(rep.Result) == 0 {
		return io.EOF
	}
	return json.NewDecoder(bytes.NewReader(rep.Result)).Decode(res)
}

type errSummary struct {
	Op      string `json:"op"`
	Kind    string `json:"kind"`
	Message string `json:"message"`
	Panicked bool  `json:"panicked,omitempty"`
}

func summarizeErr(err error) *errSummary {
	if err == nil {
		return nil
	}
	var op string
	var kind string
	var e *errors.Error
	if errors.As(err, &e) {
		op = string(e.Op)
		kind = e.Kind.String()
	}
	return &errSummary{
		Op:      op,
		Kind:    kind,
		Message: err.Error(),
	}
}

func opName(err error) string {
	if err == nil {
		return ""
	}
	var e *errors.Error
	if errors.As(err, &e) {
		return string(e.Op)
	}
	return ""
}

type callReq struct {
	Op          string                   `json:"op"`
	Method      string                   `json:"method"`
	Replies     []scriptedReply          `json:"replies,omitempty"`
	RepliesByKey map[string]scriptedReply `json:"replies_by_key,omitempty"`

	// Method-specific inputs:
	Hash          string        `json:"hash,omitempty"`
	Hashes        []string      `json:"hashes,omitempty"`
	NilHashes     bool          `json:"nil_hashes,omitempty"`
	HashStop      string        `json:"hash_stop,omitempty"`
	Addrs         []string      `json:"addrs,omitempty"`
	Kind          string        `json:"kind,omitempty"`
	TxsHex        []string      `json:"txs_hex,omitempty"`
	MixCmds       []string      `json:"mix_cmds,omitempty"`
	MixPayloads   []string      `json:"mix_payloads,omitempty"`
	Reload        bool          `json:"reload,omitempty"`
	Outpoints     []outpointIn  `json:"outpoints,omitempty"`
	Index         uint32        `json:"index,omitempty"`
	Tree          int8          `json:"tree,omitempty"`
	IncludeMempool bool         `json:"include_mempool,omitempty"`
	SaveFailAt    int           `json:"save_fail_at,omitempty"`
}

type outpointIn struct {
	Hash  string `json:"hash"`
	Index uint32 `json:"index"`
	Tree  int8   `json:"tree"`
}

type callResp struct {
	Calls    []recordedCall `json:"calls"`
	Value    any            `json:"value,omitempty"`
	Err      *errSummary    `json:"err,omitempty"`
	Panicked bool           `json:"panicked,omitempty"`
	// For error inspection parity across nested errors:
	OuterOp  string `json:"outer_op,omitempty"`
	IsEncoding bool `json:"is_encoding,omitempty"`
}

type ntfnReq struct {
	Op     string          `json:"op"`
	Method string          `json:"method"`
	Params json.RawMessage `json:"params,omitempty"`
}

type ntfnResp struct {
	Value      any         `json:"value,omitempty"`
	Err        *errSummary `json:"err,omitempty"`
	Panicked   bool        `json:"panicked,omitempty"`
	IsEncoding bool        `json:"is_encoding,omitempty"`
}

func parseHashesPtr(ss []string, asNil bool) ([]*chainhash.Hash, error) {
	if asNil {
		return nil, nil
	}
	out := make([]*chainhash.Hash, len(ss))
	for i, s := range ss {
		h, err := chainhash.NewHashFromStr(s)
		if err != nil {
			return nil, err
		}
		out[i] = h
	}
	return out, nil
}

func parseHashesVal(ss []string) ([]chainhash.Hash, error) {
	out := make([]chainhash.Hash, len(ss))
	for i, s := range ss {
		h, err := chainhash.NewHashFromStr(s)
		if err != nil {
			return nil, err
		}
		out[i] = *h
	}
	return out, nil
}

func parseAddrs(ss []string) ([]stdaddr.Address, error) {
	params := chaincfg.SimNetParams()
	out := make([]stdaddr.Address, len(ss))
	for i, s := range ss {
		a, err := stdaddr.DecodeAddress(s, params)
		if err != nil {
			return nil, err
		}
		out[i] = a
	}
	return out, nil
}

func decodeTxHex(h string) (*wire.MsgTx, error) {
	b, err := hex.DecodeString(h)
	if err != nil {
		return nil, err
	}
	tx := new(wire.MsgTx)
	if err := tx.FromBytes(b); err != nil {
		return nil, err
	}
	return tx, nil
}

func encodeMixMsg(msg mixing.Message) (map[string]string, error) {
	var buf bytes.Buffer
	if err := msg.BtcEncode(&buf, wire.MixVersion); err != nil {
		return nil, err
	}
	return map[string]string{
		"command": msg.Command(),
		"payload": hex.EncodeToString(buf.Bytes()),
	}, nil
}

func decodeMixInput(cmd, payloadHex string) (mixing.Message, error) {
	b, err := hex.DecodeString(payloadHex)
	if err != nil {
		return nil, err
	}
	var msg mixing.Message
	switch cmd {
	case wire.CmdMixPairReq:
		msg = new(wire.MsgMixPairReq)
	case wire.CmdMixKeyExchange:
		msg = new(wire.MsgMixKeyExchange)
	case wire.CmdMixCiphertexts:
		msg = new(wire.MsgMixCiphertexts)
	case wire.CmdMixSlotReserve:
		msg = new(wire.MsgMixSlotReserve)
	case wire.CmdMixDCNet:
		msg = new(wire.MsgMixDCNet)
	case wire.CmdMixConfirm:
		msg = new(wire.MsgMixConfirm)
	case wire.CmdMixFactoredPoly:
		msg = new(wire.MsgMixFactoredPoly)
	case wire.CmdMixSecrets:
		msg = new(wire.MsgMixSecrets)
	default:
		return nil, fmt.Errorf("unknown mix cmd %q", cmd)
	}
	if err := msg.BtcDecode(bytes.NewReader(b), wire.MixVersion); err != nil {
		return nil, err
	}
	return msg, nil
}

func handleCall(req callReq) (resp callResp) {
	mc := &mockCaller{
		replies: req.Replies,
		byKey:   req.RepliesByKey,
		calls:   make([]recordedCall, 0),
	}
	rpc := dcrd.New(mc)
	ctx := context.Background()

	defer func() {
		if r := recover(); r != nil {
			resp.Calls = mc.calls
			resp.Panicked = true
			resp.Err = &errSummary{
				Message:  fmt.Sprint(r),
				Panicked: true,
			}
		}
	}()

	var val any
	var err error

	switch req.Method {
	case "ExistsLiveTicket":
		h, perr := chainhash.NewHashFromStr(req.Hash)
		if perr != nil {
			err = perr
			break
		}
		val, err = rpc.ExistsLiveTicket(ctx, h)

	case "UsedAddresses":
		addrs, perr := parseAddrs(req.Addrs)
		if perr != nil {
			err = perr
			break
		}
		bits, cerr := rpc.UsedAddresses(ctx, addrs)
		err = cerr
		if err == nil {
			val = hex.EncodeToString(bits)
		}

	case "ExistsLiveTickets":
		hs, perr := parseHashesPtr(req.Hashes, req.NilHashes)
		if perr != nil {
			err = perr
			break
		}
		bits, cerr := rpc.ExistsLiveTickets(ctx, hs)
		err = cerr
		if err == nil {
			val = hex.EncodeToString(bits)
		}

	case "MempoolCount":
		val, err = rpc.MempoolCount(ctx, req.Kind)

	case "GetMempoolTSpends":
		txs, cerr := rpc.GetMempoolTSpends(ctx)
		err = cerr
		if err == nil {
			out := make([]string, len(txs))
			for i, tx := range txs {
				b, _ := tx.Bytes()
				out[i] = hex.EncodeToString(b)
			}
			val = out
		}

	case "PublishTransaction":
		tx, perr := decodeTxHex(req.TxsHex[0])
		if perr != nil {
			err = perr
			break
		}
		err = rpc.PublishTransaction(ctx, tx)

	case "PublishTransactions":
		txs := make([]*wire.MsgTx, len(req.TxsHex))
		for i, th := range req.TxsHex {
			tx, perr := decodeTxHex(th)
			if perr != nil {
				err = perr
				break
			}
			txs[i] = tx
		}
		if err == nil {
			err = rpc.PublishTransactions(ctx, txs...)
		}

	case "PublishMixMessages":
		msgs := make([]mixing.Message, len(req.MixCmds))
		for i := range req.MixCmds {
			m, perr := decodeMixInput(req.MixCmds[i], req.MixPayloads[i])
			if perr != nil {
				err = perr
				break
			}
			msgs[i] = m
		}
		if err == nil {
			err = rpc.PublishMixMessages(ctx, msgs...)
		}

	case "MixMessage":
		h, perr := chainhash.NewHashFromStr(req.Hash)
		if perr != nil {
			err = perr
			break
		}
		m, cerr := rpc.MixMessage(ctx, h)
		err = cerr
		if err == nil {
			val, err = encodeMixMsg(m)
		}

	case "MixPairRequests":
		prs, cerr := rpc.MixPairRequests(ctx)
		err = cerr
		if err == nil {
			out := make([]string, len(prs))
			for i, pr := range prs {
				var buf bytes.Buffer
				_ = pr.BtcEncode(&buf, wire.MixVersion)
				out[i] = hex.EncodeToString(buf.Bytes())
			}
			val = out
		}

	case "Blocks":
		hs, perr := parseHashesPtr(req.Hashes, req.NilHashes)
		if perr != nil {
			err = perr
			break
		}
		blks, cerr := rpc.Blocks(ctx, hs)
		err = cerr
		if err == nil {
			out := make([]string, len(blks))
			for i, blk := range blks {
				b, _ := blk.Bytes()
				out[i] = hex.EncodeToString(b)
			}
			val = out
		}

	case "CFilterV2":
		h, perr := chainhash.NewHashFromStr(req.Hash)
		if perr != nil {
			err = perr
			break
		}
		f, idx, proof, cerr := rpc.CFilterV2(ctx, h)
		err = cerr
		if err == nil {
			ph := make([]string, len(proof))
			for i := range proof {
				ph[i] = proof[i].String()
			}
			val = map[string]any{
				"filter_hex":  hex.EncodeToString(f.Bytes()),
				"proof_index": idx,
				"proof":       ph,
			}
		}

	case "CFiltersV2":
		hs, perr := parseHashesPtr(req.Hashes, req.NilHashes)
		if perr != nil {
			err = perr
			break
		}
		fps, cerr := rpc.CFiltersV2(ctx, hs)
		err = cerr
		out := make([]any, len(fps))
		for i, fp := range fps {
			if fp.Filter == nil {
				out[i] = nil
				continue
			}
			ph := make([]string, len(fp.Proof))
			for j := range fp.Proof {
				ph[j] = fp.Proof[j].String()
			}
			out[i] = map[string]any{
				"filter_hex":  hex.EncodeToString(fp.Filter.Bytes()),
				"proof_index": fp.ProofIndex,
				"proof":       ph,
			}
		}
		val = out

	case "Headers":
		locs, perr := parseHashesPtr(req.Hashes, req.NilHashes)
		if perr != nil {
			err = perr
			break
		}
		stop, perr := chainhash.NewHashFromStr(req.HashStop)
		if perr != nil {
			err = perr
			break
		}
		hdrs, cerr := rpc.Headers(ctx, locs, stop)
		err = cerr
		if err == nil {
			out := make([]string, len(hdrs))
			for i, h := range hdrs {
				b, _ := h.Bytes()
				out[i] = hex.EncodeToString(b)
			}
			val = out
		}

	case "LoadTxFilter":
		addrs, perr := parseAddrs(req.Addrs)
		if perr != nil {
			err = perr
			break
		}
		ops := make([]wire.OutPoint, len(req.Outpoints))
		for i, o := range req.Outpoints {
			h, perr := chainhash.NewHashFromStr(o.Hash)
			if perr != nil {
				err = perr
				break
			}
			ops[i] = wire.OutPoint{Hash: *h, Index: o.Index, Tree: o.Tree}
		}
		if err == nil {
			err = rpc.LoadTxFilter(ctx, req.Reload, addrs, ops)
		}

	case "Rescan":
		hs, perr := parseHashesVal(req.Hashes)
		if perr != nil {
			err = perr
			break
		}
		type savedBlock struct {
			Hash string   `json:"hash"`
			Txs  []string `json:"txs"`
		}
		var saved []savedBlock
		callIdx := 0
		err = rpc.Rescan(ctx, hs, func(b *chainhash.Hash, txs []*wire.MsgTx) error {
			callIdx++
			if req.SaveFailAt > 0 && callIdx == req.SaveFailAt {
				return errors.New("save callback failed")
			}
			txHexes := make([]string, len(txs))
			for i, tx := range txs {
				raw, _ := tx.Bytes()
				txHexes[i] = hex.EncodeToString(raw)
			}
			saved = append(saved, savedBlock{Hash: b.String(), Txs: txHexes})
			return nil
		})
		val = saved

	case "StakeDifficulty":
		amt, cerr := rpc.StakeDifficulty(ctx)
		err = cerr
		if err == nil {
			val = int64(amt)
		}

	case "GetBlockchainInfo":
		info, cerr := rpc.GetBlockchainInfo(ctx)
		err = cerr
		if err == nil {
			val = info
		}

	case "GetTxOut":
		h, perr := chainhash.NewHashFromStr(req.Hash)
		if perr != nil {
			err = perr
			break
		}
		info, cerr := rpc.GetTxOut(ctx, h, req.Index, req.Tree, req.IncludeMempool)
		err = cerr
		if err == nil {
			val = info
		}

	case "GetConfirmationHeight":
		h, perr := chainhash.NewHashFromStr(req.Hash)
		if perr != nil {
			err = perr
			break
		}
		height, cerr := rpc.GetConfirmationHeight(ctx, h)
		err = cerr
		val = height

	default:
		err = fmt.Errorf("unknown method %q", req.Method)
	}

	resp = callResp{
		Calls:      mc.calls,
		Value:      val,
		Err:        summarizeErr(err),
		OuterOp:    opName(err),
		IsEncoding: err != nil && errors.Is(err, errors.Encoding),
	}
	return resp
}

func handleNtfn(req ntfnReq) (resp ntfnResp) {
	defer func() {
		if r := recover(); r != nil {
			resp.Panicked = true
			resp.Err = &errSummary{
				Message:  fmt.Sprint(r),
				Panicked: true,
			}
		}
	}()

	raw := req.Params

	var val any
	var err error
	switch req.Method {
	case "WinningTickets":
		b, h, ws, nerr := dcrd.WinningTickets(raw)
		err = nerr
		if err == nil {
			wsStr := make([]string, len(ws))
			for i, w := range ws {
				wsStr[i] = w.String()
			}
			val = map[string]any{
				"block":   b.String(),
				"height":  h,
				"winners": wsStr,
			}
		}

	case "BlockConnected":
		hdr, txs, nerr := dcrd.BlockConnected(raw)
		err = nerr
		if err == nil {
			hb, _ := hdr.Bytes()
			var txHexes []string
			if txs != nil {
				txHexes = make([]string, len(txs))
				for i, tx := range txs {
					tb, _ := tx.Bytes()
					txHexes[i] = hex.EncodeToString(tb)
				}
			}
			val = map[string]any{
				"header":   hex.EncodeToString(hb),
				"relevant": txHexes,
			}
		}

	case "RelevantTxAccepted":
		tx, nerr := dcrd.RelevantTxAccepted(raw)
		err = nerr
		if err == nil {
			tb, _ := tx.Bytes()
			val = hex.EncodeToString(tb)
		}

	case "TSpend":
		tx, nerr := dcrd.TSpend(raw)
		err = nerr
		if err == nil {
			tb, _ := tx.Bytes()
			val = hex.EncodeToString(tb)
		}

	case "MixMessage":
		m, nerr := dcrd.MixMessage(raw)
		err = nerr
		if err == nil {
			val, err = encodeMixMsg(m)
		}

	default:
		err = fmt.Errorf("unknown ntfn %q", req.Method)
	}

	return ntfnResp{
		Value:      val,
		Err:        summarizeErr(err),
		IsEncoding: err != nil && errors.Is(err, errors.Encoding),
	}
}

var (
	liveSrvMu sync.Mutex
	liveSrv   *http.Server
)

type startServerReq struct {
	User   string                   `json:"user"`
	Pass   string                   `json:"pass"`
	Script map[string]scriptedReply `json:"script"`
}

func handleStartServer(raw json.RawMessage) (any, error) {
	var req startServerReq
	if err := json.Unmarshal(raw, &req); err != nil {
		return nil, err
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	upgrader := websocket.Upgrader{CheckOrigin: func(*http.Request) bool { return true }}
	mux := http.NewServeMux()
	mux.HandleFunc("/ws", func(w http.ResponseWriter, r *http.Request) {
		if req.User != "" {
			want := "Basic " + base64.StdEncoding.EncodeToString([]byte(req.User+":"+req.Pass))
			if r.Header.Get("Authorization") != want {
				http.Error(w, "unauthorized", http.StatusUnauthorized)
				return
			}
		}
		conn, err := upgrader.Upgrade(w, r, nil)
		if err != nil {
			return
		}
		defer conn.Close()
		var wmu sync.Mutex
		for {
			var msg struct {
				Method string            `json:"method"`
				Params []json.RawMessage `json:"params"`
				ID     uint32            `json:"id"`
			}
			if err := conn.ReadJSON(&msg); err != nil {
				return
			}
			rep, ok := req.Script[msg.Method]
			var out map[string]any
			if !ok {
				out = map[string]any{
					"result": nil,
					"error":  map[string]any{"code": -32601, "message": "method not found: " + msg.Method},
					"id":     msg.ID,
				}
			} else if rep.RPCError != nil {
				out = map[string]any{
					"result": nil,
					"error":  rep.RPCError,
					"id":     msg.ID,
				}
			} else {
				out = map[string]any{
					"result": rep.Result,
					"error":  nil,
					"id":     msg.ID,
				}
			}
			wmu.Lock()
			err := conn.WriteJSON(out)
			wmu.Unlock()
			if err != nil {
				return
			}
		}
	})
	srv := &http.Server{Handler: mux}
	liveSrvMu.Lock()
	if liveSrv != nil {
		_ = liveSrv.Close()
	}
	liveSrv = srv
	liveSrvMu.Unlock()
	go func() { _ = srv.Serve(ln) }()
	return map[string]string{"addr": ln.Addr().String()}, nil
}

func handleStopServer(_ json.RawMessage) (any, error) {
	liveSrvMu.Lock()
	srv := liveSrv
	liveSrv = nil
	liveSrvMu.Unlock()
	if srv != nil {
		_ = srv.Close()
	}
	return map[string]bool{"stopped": true}, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"dcrd.call": func(raw json.RawMessage) (any, error) {
			var req callReq
			if err := json.Unmarshal(raw, &req); err != nil {
				return nil, err
			}
			return handleCall(req), nil
		},
		"dcrd.ntfn": func(raw json.RawMessage) (any, error) {
			var req ntfnReq
			if err := json.Unmarshal(raw, &req); err != nil {
				return nil, err
			}
			return handleNtfn(req), nil
		},
		"dcrd.start_server": handleStartServer,
		"dcrd.stop_server":  handleStopServer,
	})
}
