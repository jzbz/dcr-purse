// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command spv is the Phase 10 differential oracle for SPV/P2P primitives:
// dcrd/addrmgr/v3@v3.0.0 (ADR-0009 Open point 3), dcrd/connmgr/v3@v3.1.4
// DynamicBanScore, dcrwallet/v5/lru.Cache, wire v1.8.0 protocol-11 message
// framing/version payloads, chaincfg v3.3.0 seeders, and SPV backoff
// progression.
package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"sort"
	"time"

	"decred.org/dcrwallet/v5/lru"
	"github.com/decred/dcrd/addrmgr/v3"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/connmgr/v3"
	"github.com/decred/dcrd/wire"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

func isCGNAT(ip net.IP) bool {
	ip4 := ip.To4()
	return ip4 != nil && ip4[0] == 100 && ip4[1] >= 64 && ip4[1] <= 127
}

// Mirror of dcrwallet p2p/peering.go newNetAddress + newMsgVersion for byte-exact
// version payload differential testing.
func handleP2PVersion(raw json.RawMessage) (any, error) {
	var in struct {
		Net        string `json:"net"`
		RemoteIP   string `json:"remote_ip"`
		RemotePort int    `json:"remote_port"`
		IsProxied  bool   `json:"is_proxied"`
		DisableRel bool   `json:"disable_relay_tx"`
		Nonce      uint64 `json:"nonce"`
		Timestamp  int64  `json:"timestamp"`
		UserAgent  string `json:"user_agent"`
		Pver       uint32 `json:"pver"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var params *chaincfg.Params
	switch in.Net {
	case "mainnet":
		params = chaincfg.MainNetParams()
	case "testnet3":
		params = chaincfg.TestNet3Params()
	case "simnet":
		params = chaincfg.SimNetParams()
	case "regnet":
		params = chaincfg.RegNetParams()
	default:
		return nil, fmt.Errorf("unknown net %q", in.Net)
	}
	if in.Pver == 0 {
		in.Pver = wire.BatchedCFiltersV2Version // 11
	}

	var ip net.IP
	port := uint16(in.RemotePort)
	if in.RemoteIP != "" {
		ip = net.ParseIP(in.RemoteIP)
	}
	if ip == nil || ip.IsLoopback() || ip.IsPrivate() || !ip.IsGlobalUnicast() || isCGNAT(ip) {
		ip = nil
		port = 0
	}
	naYou := wire.NewNetAddressIPPort(ip, port, 0)
	naMe := wire.NewNetAddressIPPort(nil, 0, 0)
	msg := wire.NewMsgVersion(naMe, naYou, in.Nonce, 0)
	msg.ProtocolVersion = int32(in.Pver)
	msg.Timestamp = time.Unix(in.Timestamp, 0)
	msg.DisableRelayTx = in.DisableRel
	if in.UserAgent != "" {
		msg.UserAgent = in.UserAgent
	}

	var payload bytes.Buffer
	if err := msg.BtcEncode(&payload, in.Pver); err != nil {
		return nil, err
	}
	var frame bytes.Buffer
	if err := wire.WriteMessage(&frame, msg, in.Pver, params.Net); err != nil {
		return nil, err
	}
	return map[string]any{
		"payload_hex": hex.EncodeToString(payload.Bytes()),
		"frame_hex":   hex.EncodeToString(frame.Bytes()),
		"user_agent":  msg.UserAgent,
	}, nil
}

func handleSeeders(raw json.RawMessage) (any, error) {
	var in struct {
		Net string `json:"net"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var params *chaincfg.Params
	switch in.Net {
	case "mainnet":
		params = chaincfg.MainNetParams()
	case "testnet3":
		params = chaincfg.TestNet3Params()
	case "simnet":
		params = chaincfg.SimNetParams()
	case "regnet":
		params = chaincfg.RegNetParams()
	default:
		return nil, fmt.Errorf("unknown net %q", in.Net)
	}
	seeders := params.Seeders()
	if seeders == nil {
		seeders = []string{}
	}
	return map[string]any{
		"seeders":      seeders,
		"default_port": params.DefaultPort,
		"net_magic":    uint32(params.Net),
	}, nil
}

func handleLRU(raw json.RawMessage) (any, error) {
	var in struct {
		Limit int `json:"limit"`
		Ops   []struct {
			Op   string `json:"op"` // "add" | "contains"
			Item string `json:"item"`
		} `json:"ops"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	c := lru.NewCache[string](in.Limit)
	results := make([]bool, 0, len(in.Ops))
	for _, op := range in.Ops {
		switch op.Op {
		case "add":
			c.Add(op.Item)
			results = append(results, true)
		case "contains":
			results = append(results, c.Contains(op.Item))
		default:
			return nil, fmt.Errorf("unknown lru op %q", op.Op)
		}
	}
	return map[string]any{"results": results}, nil
}

func handleBanScore(raw json.RawMessage) (any, error) {
	var in struct {
		GetDataLens []int `json:"getdata_lens"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var bs connmgr.DynamicBanScore
	scores := make([]uint32, 0, len(in.GetDataLens))
	for _, n := range in.GetDataLens {
		delta := uint32(n * 100 / wire.MaxInvPerMsg)
		scores = append(scores, bs.Increase(0, delta))
	}
	return map[string]any{
		"scores":       scores,
		"final_score":  bs.Int(),
		"max_inv":      wire.MaxInvPerMsg,
		"exceeded_100": bs.Int() > 100,
	}, nil
}

func handleBackoff(raw json.RawMessage) (any, error) {
	var in struct {
		Steps int `json:"steps"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	// Exact formula from dcrwallet spv/sync.go nextBackoff.
	const (
		minBackoff = 100 * time.Millisecond
		maxBackoff = time.Minute
	)
	dur := time.Duration(0)
	out := make([]int64, 0, in.Steps)
	for range in.Steps {
		if dur == 0 {
			dur = minBackoff
		} else {
			dur *= 2
			if dur > maxBackoff {
				dur = maxBackoff
			}
		}
		out = append(out, dur.Nanoseconds())
	}
	return map[string]any{"durations_ns": out}, nil
}

func handleAddrMgrCheck(raw json.RawMessage) (any, error) {
	var in struct {
		Addrs []struct {
			IP   string `json:"ip"`
			Port uint16 `json:"port"`
		} `json:"addrs"`
		// Optional peers.json string to test loading by Go addrmgr v3.0.0.
		LoadJSON string `json:"load_json,omitempty"`
		// Ops to run after adding addrs: "attempt", "connected", "good" with index.
		Ops []struct {
			Op  string `json:"op"`
			Idx int    `json:"idx"`
		} `json:"ops,omitempty"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}

	type addrMeta struct {
		Key      string `json:"key"`
		Routable bool   `json:"routable"`
		GroupKey string `json:"group_key"`
	}
	metas := make([]addrMeta, 0, len(in.Addrs))
	nas := make([]*addrmgr.NetAddress, 0, len(in.Addrs))
	for _, a := range in.Addrs {
		ip := net.ParseIP(a.IP)
		if ip == nil {
			return nil, fmt.Errorf("invalid ip %q", a.IP)
		}
		na := addrmgr.NewNetAddressFromIPPort(ip, a.Port, wire.SFNodeNetwork)
		nas = append(nas, na)
		metas = append(metas, addrMeta{
			Key:      na.Key(),
			Routable: na.IsRoutable(),
			GroupKey: na.GroupKey(),
		})
	}

	dir, err := os.MkdirTemp("", "purse-oracle-amgr-*")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(dir)

	if in.LoadJSON != "" {
		peersPath := filepath.Join(dir, "peers.json")
		if err := os.WriteFile(peersPath, []byte(in.LoadJSON), 0o600); err != nil {
			return nil, err
		}
		amgr := addrmgr.New(dir)
		amgr.Start()
		needMore := amgr.NeedMoreAddresses()
		_, statErr := os.Stat(peersPath)
		fileDeleted := os.IsNotExist(statErr)
		_ = amgr.Stop()
		// Re-read saved peers.json after Stop.
		savedBytes, _ := os.ReadFile(peersPath)
		return map[string]any{
			"metas":        metas,
			"need_more":    needMore,
			"file_deleted": fileDeleted,
			"saved_json":   string(savedBytes),
		}, nil
	}

	amgr := addrmgr.New(dir)
	amgr.Start()
	if len(nas) > 0 {
		amgr.AddAddresses(nas, nas[0])
	}
	opErrs := make([]string, 0, len(in.Ops))
	for _, op := range in.Ops {
		if op.Idx < 0 || op.Idx >= len(nas) {
			return nil, fmt.Errorf("op idx %d out of range", op.Idx)
		}
		var oerr error
		switch op.Op {
		case "attempt":
			oerr = amgr.Attempt(nas[op.Idx])
		case "connected":
			oerr = amgr.Connected(nas[op.Idx])
		case "good":
			oerr = amgr.Good(nas[op.Idx])
		default:
			return nil, fmt.Errorf("unknown addrmgr op %q", op.Op)
		}
		if oerr != nil {
			opErrs = append(opErrs, oerr.Error())
		} else {
			opErrs = append(opErrs, "")
		}
	}
	needMore := amgr.NeedMoreAddresses()
	_ = amgr.Stop()
	savedBytes, err := os.ReadFile(filepath.Join(dir, "peers.json"))
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}

	// Parse saved JSON keys in sorted order for inspection.
	var parsed struct {
		Version      int               `json:"Version"`
		Key          [32]byte          `json:"Key"`
		Addresses    []json.RawMessage `json:"Addresses"`
		NewBuckets   [][]string        `json:"NewBuckets"`
		TriedBuckets [][]string        `json:"TriedBuckets"`
	}
	var newKeys, triedKeys []string
	if len(savedBytes) > 0 {
		if err := json.Unmarshal(savedBytes, &parsed); err != nil {
			return nil, fmt.Errorf("parse saved peers.json: %w", err)
		}
		seenNew := make(map[string]struct{})
		for _, b := range parsed.NewBuckets {
			for _, k := range b {
				seenNew[k] = struct{}{}
			}
		}
		for k := range seenNew {
			newKeys = append(newKeys, k)
		}
		sort.Strings(newKeys)
		for _, b := range parsed.TriedBuckets {
			triedKeys = append(triedKeys, b...)
		}
		sort.Strings(triedKeys)
	}

	return map[string]any{
		"metas":        metas,
		"op_errors":    opErrs,
		"need_more":    needMore,
		"saved_json":   string(savedBytes),
		"new_keys":     newKeys,
		"tried_keys":   triedKeys,
		"addr_count":   len(parsed.Addresses),
		"new_buckets":  len(parsed.NewBuckets),
		"tried_bucket": len(parsed.TriedBuckets),
	}, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"p2p.version":   handleP2PVersion,
		"p2p.seeders":   handleSeeders,
		"p2p.lru":       handleLRU,
		"p2p.banscore":  handleBanScore,
		"spv.backoff":   handleBackoff,
		"addrmgr.check": handleAddrMgrCheck,
	})
}
