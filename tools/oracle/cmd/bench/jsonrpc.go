// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Phase 7 JSON-RPC server concurrency workloads (ADR-0008 Open point 4,
// ADR-0014 §4 Phase 7 row, Phase 7 OQ10 (a)), mirroring
// crates/purse-bench/src/jsonrpc.rs fixture-for-fixture and check-for-check
// over upstream dcrwallet's internal/rpc/jsonrpc.Server.
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/errors"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/udb"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/jsonrpc"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/loader"
)

const (
	jsonrpcBenchUser       = "benchuser"
	jsonrpcBenchPass       = "benchpass"
	jsonrpcBenchAuthHeader = "Basic YmVuY2h1c2VyOmJlbmNocGFzcw=="
)

var jsonrpcBenchWorkloads = []string{
	"jsonrpc.ws1.getbalance.p50",
	"jsonrpc.ws1.getbalance.p99",
	"jsonrpc.ws1.getbalance.per_req",
	"jsonrpc.ws8.getbalance.p50",
	"jsonrpc.ws8.getbalance.p99",
	"jsonrpc.ws8.getbalance.per_req",
	"jsonrpc.ws1.walletinfo.p50",
	"jsonrpc.ws1.walletinfo.p99",
	"jsonrpc.ws1.walletinfo.per_req",
	"jsonrpc.ws8.walletinfo.p50",
	"jsonrpc.ws8.walletinfo.p99",
	"jsonrpc.ws8.walletinfo.per_req",
	"jsonrpc.ws1.validateaddress.p50",
	"jsonrpc.ws1.validateaddress.p99",
	"jsonrpc.ws1.validateaddress.per_req",
	"jsonrpc.ws8.validateaddress.p50",
	"jsonrpc.ws8.validateaddress.p99",
	"jsonrpc.ws8.validateaddress.per_req",
	"jsonrpc.ws1.listtransactions.p50",
	"jsonrpc.ws1.listtransactions.p99",
	"jsonrpc.ws1.listtransactions.per_req",
	"jsonrpc.ws8.listtransactions.p50",
	"jsonrpc.ws8.listtransactions.p99",
	"jsonrpc.ws8.listtransactions.per_req",
	"jsonrpc.ws1.signmessage.p50",
	"jsonrpc.ws1.signmessage.p99",
	"jsonrpc.ws1.signmessage.per_req",
	"jsonrpc.ws8.signmessage.p50",
	"jsonrpc.ws8.signmessage.p99",
	"jsonrpc.ws8.signmessage.per_req",
	"jsonrpc.ws1.getnewaddress.p50",
	"jsonrpc.ws1.getnewaddress.p99",
	"jsonrpc.ws1.getnewaddress.per_req",
	"jsonrpc.ws8.getnewaddress.p50",
	"jsonrpc.ws8.getnewaddress.p99",
	"jsonrpc.ws8.getnewaddress.per_req",
	"jsonrpc.http1.getbalance.p50",
	"jsonrpc.http1.getbalance.p99",
	"jsonrpc.http1.getbalance.per_req",
	"jsonrpc.http8.getbalance.p50",
	"jsonrpc.http8.getbalance.p99",
	"jsonrpc.http8.getbalance.per_req",
	"jsonrpc.http1.validateaddress.p50",
	"jsonrpc.http1.validateaddress.p99",
	"jsonrpc.http1.validateaddress.per_req",
	"jsonrpc.http8.validateaddress.p50",
	"jsonrpc.http8.validateaddress.p99",
	"jsonrpc.http8.validateaddress.per_req",
}

func jsonrpcHTTPPostRaw(addr string, reqBytes []byte) string {
	conn, err := net.DialTimeout("tcp", addr, 10*time.Second)
	must(err)
	defer conn.Close()
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
	}
	_ = conn.SetDeadline(time.Now().Add(30 * time.Second))
	_, err = conn.Write(reqBytes)
	must(err)
	raw, err := io.ReadAll(conn)
	must(err)
	parts := bytes.SplitN(raw, []byte("\r\n\r\n"), 2)
	if len(parts) != 2 {
		panic(fmt.Sprintf("invalid HTTP response: %q", string(raw)))
	}
	head := string(parts[0])
	if !strings.HasPrefix(head, "HTTP/1.1 200") {
		panic(fmt.Sprintf("non-200 HTTP response: %s", head))
	}
	body := parts[1]
	if strings.Contains(strings.ToLower(head), "chunked") {
		return jsonrpcDecodeChunked(string(body))
	}
	return string(body)
}

func jsonrpcDecodeChunked(s string) string {
	var out strings.Builder
	for {
		idx := strings.Index(s, "\r\n")
		if idx < 0 {
			break
		}
		szStr := strings.TrimSpace(strings.Split(s[:idx], ";")[0])
		n, err := strconv.ParseInt(szStr, 16, 64)
		must(err)
		if n == 0 {
			break
		}
		s = s[idx+2:]
		out.WriteString(s[:n])
		s = s[n+2:]
	}
	return out.String()
}

func jsonrpcBuildHTTPRequest(addr, body string) []byte {
	return []byte(fmt.Sprintf(
		"POST / HTTP/1.1\r\nHost: %s\r\nAuthorization: %s\r\nContent-Type: application/json\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s",
		addr, jsonrpcBenchAuthHeader, len(body), body,
	))
}

func jsonrpcBuildWSMaskedFrame(payload []byte) []byte {
	mask := [4]byte{0x37, 0xfa, 0x21, 0x3d}
	out := make([]byte, 0, 14+len(payload))
	out = append(out, 0x81)
	l := len(payload)
	switch {
	case l <= 125:
		out = append(out, 0x80|byte(l))
	case l <= 65535:
		out = append(out, 0x80|126, byte(l>>8), byte(l))
	default:
		out = append(out, 0x80|127)
		var ext [8]byte
		binary.BigEndian.PutUint64(ext[:], uint64(l))
		out = append(out, ext[:]...)
	}
	out = append(out, mask[:]...)
	for i, b := range payload {
		out = append(out, b^mask[i&3])
	}
	return out
}

type jsonrpcWSConn struct {
	conn net.Conn
	r    *bufio.Reader
	buf  []byte
}

func dialJSONRPCWS(addr string) *jsonrpcWSConn {
	conn, err := net.DialTimeout("tcp", addr, 10*time.Second)
	must(err)
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
	}
	upgrade := fmt.Sprintf(
		"GET /ws HTTP/1.1\r\n"+
			"Host: %s\r\n"+
			"Authorization: %s\r\n"+
			"Upgrade: websocket\r\n"+
			"Connection: Upgrade\r\n"+
			"Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"+
			"Sec-WebSocket-Version: 13\r\n\r\n",
		addr, jsonrpcBenchAuthHeader,
	)
	_, err = conn.Write([]byte(upgrade))
	must(err)
	r := bufio.NewReaderSize(conn, 16*1024)
	statusLine, err := r.ReadString('\n')
	must(err)
	if !strings.HasPrefix(statusLine, "HTTP/1.1 101") {
		panic(fmt.Sprintf("ws upgrade failed: %q", statusLine))
	}
	for {
		line, err := r.ReadString('\n')
		must(err)
		if line == "\r\n" || line == "\n" {
			break
		}
	}
	return &jsonrpcWSConn{
		conn: conn,
		r:    r,
		buf:  make([]byte, 0, 8192),
	}
}

func (c *jsonrpcWSConn) sendAndRead(frame []byte) int {
	_, err := c.conn.Write(frame)
	must(err)
	c.buf = c.buf[:0]
	for {
		var hdr [2]byte
		_, err := io.ReadFull(c.r, hdr[:])
		must(err)
		fin := (hdr[0] & 0x80) != 0
		opcode := hdr[0] & 0x0f
		len7 := int(hdr[1] & 0x7f)
		var plen int
		switch len7 {
		case 126:
			var ext [2]byte
			_, err = io.ReadFull(c.r, ext[:])
			must(err)
			plen = int(binary.BigEndian.Uint16(ext[:]))
		case 127:
			var ext [8]byte
			_, err = io.ReadFull(c.r, ext[:])
			must(err)
			plen = int(binary.BigEndian.Uint64(ext[:]))
		default:
			plen = len7
		}
		start := len(c.buf)
		if cap(c.buf) < start+plen {
			nb := make([]byte, start+plen)
			copy(nb, c.buf)
			c.buf = nb
		} else {
			c.buf = c.buf[:start+plen]
		}
		_, err = io.ReadFull(c.r, c.buf[start:start+plen])
		must(err)
		if opcode == 0x8 {
			panic("unexpected ws close")
		}
		if opcode == 0x9 {
			c.buf = c.buf[:start]
			continue
		}
		if fin {
			break
		}
	}
	if !bytes.Contains(c.buf, []byte(`"error":null`)) {
		panic(fmt.Sprintf("ws rpc error: %s", string(c.buf)))
	}
	return len(c.buf)
}

func jsonrpcPercentile(sorted []float64, pct int) float64 {
	if len(sorted) == 0 {
		return 0
	}
	idx := len(sorted) * pct / 100
	if idx >= len(sorted) {
		idx = len(sorted) - 1
	}
	return sorted[idx]
}

func benchJSONRPCWS(baseName, addr string, clients, totalReqs int, rpcBody string) {
	p50Name := baseName + ".p50"
	p99Name := baseName + ".p99"
	perName := baseName + ".per_req"
	if !anySelected(p50Name, p99Name, perName) {
		return
	}
	reqsPerClient := totalReqs / clients
	if reqsPerClient < 1 {
		reqsPerClient = 1
	}
	actualTotal := reqsPerClient * clients
	frame := jsonrpcBuildWSMaskedFrame([]byte(rpcBody))

	conns := make([]*jsonrpcWSConn, clients)
	for i := 0; i < clients; i++ {
		conns[i] = dialJSONRPCWS(addr)
		warm := 4
		if cfg.smoke {
			warm = 1
		}
		for w := 0; w < warm; w++ {
			sink ^= uint64(conns[i].sendAndRead(frame))
		}
	}
	defer func() {
		for _, c := range conns {
			_ = c.conn.Close()
		}
	}()

	p50Reps := make([]float64, 0, cfg.reps)
	p99Reps := make([]float64, 0, cfg.reps)
	perReps := make([]float64, 0, cfg.reps)

	for rep := 0; rep < cfg.reps; rep++ {
		ready := make(chan struct{})
		var readyWG sync.WaitGroup
		readyWG.Add(clients)
		var doneWG sync.WaitGroup
		doneWG.Add(clients)

		perWorkerLats := make([][]float64, clients)
		perWorkerSink := make([]uint64, clients)

		for i := 0; i < clients; i++ {
			idx := i
			c := conns[i]
			go func() {
				defer doneWG.Done()
				local := make([]float64, 0, reqsPerClient)
				var sAcc uint64
				readyWG.Done()
				<-ready
				for r := 0; r < reqsPerClient; r++ {
					t0 := time.Now()
					sAcc ^= uint64(c.sendAndRead(frame))
					local = append(local, float64(time.Since(t0).Nanoseconds()))
				}
				perWorkerLats[idx] = local
				perWorkerSink[idx] = sAcc
			}()
		}

		readyWG.Wait()
		startWall := time.Now()
		close(ready)
		doneWG.Wait()
		wallNS := float64(time.Since(startWall).Nanoseconds())

		lats := make([]float64, 0, actualTotal)
		for i := 0; i < clients; i++ {
			lats = append(lats, perWorkerLats[i]...)
			sink ^= perWorkerSink[i]
		}
		sort.Float64s(lats)
		p50Reps = append(p50Reps, jsonrpcPercentile(lats, 50))
		p99Reps = append(p99Reps, jsonrpcPercentile(lats, 99))
		perReps = append(perReps, wallNS/float64(actualTotal))
	}

	if selected(p50Name) {
		report(p50Name, p50Reps, uint64(actualTotal))
	}
	if selected(p99Name) {
		report(p99Name, p99Reps, uint64(actualTotal))
	}
	if selected(perName) {
		report(perName, perReps, uint64(actualTotal))
	}
}

func benchJSONRPCHTTP(baseName, addr string, clients, totalReqs int, rpcBody string) {
	p50Name := baseName + ".p50"
	p99Name := baseName + ".p99"
	perName := baseName + ".per_req"
	if !anySelected(p50Name, p99Name, perName) {
		return
	}
	reqsPerClient := totalReqs / clients
	if reqsPerClient < 1 {
		reqsPerClient = 1
	}
	actualTotal := reqsPerClient * clients
	reqBytes := jsonrpcBuildHTTPRequest(addr, rpcBody)

	warm := 4
	if cfg.smoke {
		warm = 1
	}
	for w := 0; w < warm; w++ {
		resp := jsonrpcHTTPPostRaw(addr, reqBytes)
		if !strings.Contains(resp, `"error":null`) {
			panic(fmt.Sprintf("http warmup err: %s", resp))
		}
		sink ^= uint64(len(resp))
	}

	p50Reps := make([]float64, 0, cfg.reps)
	p99Reps := make([]float64, 0, cfg.reps)
	perReps := make([]float64, 0, cfg.reps)

	for rep := 0; rep < cfg.reps; rep++ {
		ready := make(chan struct{})
		var readyWG sync.WaitGroup
		readyWG.Add(clients)
		var doneWG sync.WaitGroup
		doneWG.Add(clients)

		perWorkerLats := make([][]float64, clients)
		perWorkerSink := make([]uint64, clients)

		for i := 0; i < clients; i++ {
			idx := i
			go func() {
				defer doneWG.Done()
				local := make([]float64, 0, reqsPerClient)
				var sAcc uint64
				readyWG.Done()
				<-ready
				for r := 0; r < reqsPerClient; r++ {
					t0 := time.Now()
					resp := jsonrpcHTTPPostRaw(addr, reqBytes)
					if !strings.Contains(resp, `"error":null`) {
						panic(fmt.Sprintf("http err: %s", resp))
					}
					sAcc ^= uint64(len(resp))
					local = append(local, float64(time.Since(t0).Nanoseconds()))
				}
				perWorkerLats[idx] = local
				perWorkerSink[idx] = sAcc
			}()
		}

		readyWG.Wait()
		startWall := time.Now()
		close(ready)
		doneWG.Wait()
		wallNS := float64(time.Since(startWall).Nanoseconds())

		lats := make([]float64, 0, actualTotal)
		for i := 0; i < clients; i++ {
			lats = append(lats, perWorkerLats[i]...)
			sink ^= perWorkerSink[i]
		}
		sort.Float64s(lats)
		p50Reps = append(p50Reps, jsonrpcPercentile(lats, 50))
		p99Reps = append(p99Reps, jsonrpcPercentile(lats, 99))
		perReps = append(perReps, wallNS/float64(actualTotal))
	}

	if selected(p50Name) {
		report(p50Name, p50Reps, uint64(actualTotal))
	}
	if selected(p99Name) {
		report(p99Name, p99Reps, uint64(actualTotal))
	}
	if selected(perName) {
		report(perName, perReps, uint64(actualTotal))
	}
}

func jsonrpcProcStatusKiB(field string) uint64 {
	if runtime.GOOS != "linux" {
		return 0
	}
	data, err := os.ReadFile("/proc/self/status")
	if err != nil {
		return 0
	}
	for _, line := range strings.Split(string(data), "\n") {
		if strings.HasPrefix(line, field) {
			fields := strings.Fields(strings.TrimPrefix(line, field))
			if len(fields) > 0 {
				v, err := strconv.ParseUint(fields[0], 10, 64)
				if err == nil {
					return v
				}
			}
		}
	}
	return 0
}

func jsonrpcWorkloads() {
	if !anySelected(jsonrpcBenchWorkloads...) {
		return
	}
	errors.Separator = ":: "

	tmpDir, err := os.MkdirTemp("", "purse-bench-jsonrpc-go-*")
	must(err)
	defer os.RemoveAll(tmpDir)

	var rssStop atomic.Bool
	var rssPeak atomic.Uint64
	rssPeak.Store(jsonrpcProcStatusKiB("RssAnon:"))
	var rssWG sync.WaitGroup
	rssWG.Add(1)
	go func() {
		defer rssWG.Done()
		for !rssStop.Load() {
			cur := jsonrpcProcStatusKiB("RssAnon:")
			for {
				old := rssPeak.Load()
				if cur <= old || rssPeak.CompareAndSwap(old, cur) {
					break
				}
			}
			time.Sleep(2 * time.Millisecond)
		}
	}()

	ctx := context.Background()
	params := chaincfg.SimNetParams()
	seed := make([]byte, 32)
	for i := range seed {
		seed[i] = byte(i)
	}

	// Build identical simnet 200-UTXO (32 in smoke) wallet in tmpDir/wallet.db.
	dbPath := filepath.Join(tmpDir, "wallet.db")
	db, err := wallet.CreateDB("bdb", dbPath)
	must(err)
	must(wallet.Create(ctx, db, []byte("public"), []byte("private"), seed, params))
	w, err := wallet.Open(ctx, &wallet.Config{
		DB:              db,
		PubPassphrase:   []byte("public"),
		GapLimit:        20,
		AccountGapLimit: 10,
		RelayFee:        dcrutil.Amount(10000),
		Params:          params,
	})
	must(err)
	must(w.Unlock(ctx, []byte("private"), nil))

	scripts := make([][]byte, 20)
	var addr0 string
	for i := 0; i < 20; i++ {
		addr, err := w.NewExternalAddress(ctx, udb.DefaultAccountNum, wallet.WithGapPolicyWrap())
		must(err)
		if i == 0 {
			addr0 = addr.String()
		}
		_, pk := addr.PaymentScript()
		scripts[i] = pk
	}

	txCount := 200
	if cfg.smoke {
		txCount = 32
	}
	rng := splitMix(0x6a72_7063)
	for i := 0; i < txCount; i++ {
		var prev chainhash.Hash
		rng.fill(prev[:])
		value := int64(10_000_000) + int64(i)*100_000
		tx := wire.NewMsgTx()
		tx.AddTxIn(&wire.TxIn{
			PreviousOutPoint: wire.OutPoint{Hash: prev, Index: uint32(i), Tree: 0},
			Sequence:         wire.MaxTxInSequenceNum,
			ValueIn:          value + 10000,
			BlockHeight:      0,
			BlockIndex:       wire.NullBlockIndex,
			SignatureScript:  []byte{0x51},
		})
		tx.AddTxOut(&wire.TxOut{
			Value:    value,
			Version:  0,
			PkScript: scripts[i%len(scripts)],
		})
		must(w.AddTransaction(ctx, tx, nil))
	}
	must(db.Close())

	// Open through real loader.Loader + jsonrpc.NewServer (exact production path!).
	ldr := loader.NewLoader(
		params,
		tmpDir,
		false,
		20,
		0,
		false,
		dcrutil.Amount(10000),
		0,
		10,
		false,
		false,
		false,
		0,
		nil,
	)
	loadedW, err := ldr.OpenExistingWallet(ctx, []byte("public"))
	must(err)
	must(loadedW.Unlock(ctx, []byte("private"), nil))
	defer func() { _ = ldr.UnloadWallet() }()

	lis, err := net.Listen("tcp", "127.0.0.1:0")
	must(err)
	addr := lis.Addr().String()

	srv := jsonrpc.NewServer(ctx, &jsonrpc.Options{
		Username:            jsonrpcBenchUser,
		Password:            jsonrpcBenchPass,
		MaxPOSTClients:      64,
		MaxWebsocketClients: 64,
	}, params, ldr, []net.Listener{lis})
	go func() {
		for range srv.RequestProcessShutdown() {
		}
	}()
	defer srv.Stop()

	reqGetBalance := `{"jsonrpc":"1.0","id":1,"method":"getbalance","params":["*",0]}`
	reqWalletInfo := `{"jsonrpc":"1.0","id":1,"method":"walletinfo","params":[]}`
	reqValidate := fmt.Sprintf(`{"jsonrpc":"1.0","id":1,"method":"validateaddress","params":[%q]}`, addr0)
	reqListTx := `{"jsonrpc":"1.0","id":1,"method":"listtransactions","params":["*",50,0]}`
	reqSignMsg := fmt.Sprintf(`{"jsonrpc":"1.0","id":1,"method":"signmessage","params":[%q,"bench-payload"]}`, addr0)
	reqNewAddr := `{"jsonrpc":"1.0","id":1,"method":"getnewaddress","params":["default","ignore"]}`

	shaHex := func(s string) string {
		sum := sha256.Sum256([]byte(s))
		return hex.EncodeToString(sum[:])
	}

	balResp := jsonrpcHTTPPostRaw(addr, jsonrpcBuildHTTPRequest(addr, reqGetBalance))
	wiResp := jsonrpcHTTPPostRaw(addr, jsonrpcBuildHTTPRequest(addr, reqWalletInfo))
	valResp := jsonrpcHTTPPostRaw(addr, jsonrpcBuildHTTPRequest(addr, reqValidate))
	signResp := jsonrpcHTTPPostRaw(addr, jsonrpcBuildHTTPRequest(addr, reqSignMsg))
	ltxResp := jsonrpcHTTPPostRaw(addr, jsonrpcBuildHTTPRequest(addr, reqListTx))
	var ltxParsed struct {
		Result []json.RawMessage `json:"result"`
	}
	must(json.Unmarshal([]byte(ltxResp), &ltxParsed))

	check("jsonrpc.getbalance_sha256", shaHex(balResp))
	check("jsonrpc.walletinfo_sha256", shaHex(wiResp))
	check("jsonrpc.validateaddress_sha256", shaHex(valResp))
	check("jsonrpc.signmessage_sha256", shaHex(signResp))
	check("jsonrpc.listtransactions_count", fmt.Sprintf("%d", len(ltxParsed.Result)))

	fastWS := 800
	medWS := 160
	httpN := 400
	if cfg.smoke {
		fastWS = 8
		medWS = 8
		httpN = 8
	}

	benchJSONRPCWS("jsonrpc.ws1.getbalance", addr, 1, fastWS, reqGetBalance)
	benchJSONRPCWS("jsonrpc.ws8.getbalance", addr, 8, fastWS, reqGetBalance)
	benchJSONRPCWS("jsonrpc.ws1.walletinfo", addr, 1, fastWS, reqWalletInfo)
	benchJSONRPCWS("jsonrpc.ws8.walletinfo", addr, 8, fastWS, reqWalletInfo)
	benchJSONRPCWS("jsonrpc.ws1.validateaddress", addr, 1, fastWS, reqValidate)
	benchJSONRPCWS("jsonrpc.ws8.validateaddress", addr, 8, fastWS, reqValidate)
	benchJSONRPCWS("jsonrpc.ws1.listtransactions", addr, 1, medWS, reqListTx)
	benchJSONRPCWS("jsonrpc.ws8.listtransactions", addr, 8, medWS, reqListTx)

	benchJSONRPCWS("jsonrpc.ws1.signmessage", addr, 1, medWS, reqSignMsg)
	benchJSONRPCWS("jsonrpc.ws8.signmessage", addr, 8, medWS, reqSignMsg)

	benchJSONRPCHTTP("jsonrpc.http1.getbalance", addr, 1, httpN, reqGetBalance)
	benchJSONRPCHTTP("jsonrpc.http8.getbalance", addr, 8, httpN, reqGetBalance)
	benchJSONRPCHTTP("jsonrpc.http1.validateaddress", addr, 1, httpN, reqValidate)
	benchJSONRPCHTTP("jsonrpc.http8.validateaddress", addr, 8, httpN, reqValidate)

	benchJSONRPCWS("jsonrpc.ws1.getnewaddress", addr, 1, medWS, reqNewAddr)
	benchJSONRPCWS("jsonrpc.ws8.getnewaddress", addr, 8, medWS, reqNewAddr)

	rssStop.Store(true)
	rssWG.Wait()
	if runtime.GOOS == "linux" {
		meta("jsonrpc_peak_rss_anon_kib", fmt.Sprintf("%d", rssPeak.Load()))
		meta("jsonrpc_vm_hwm_kib", fmt.Sprintf("%d", jsonrpcProcStatusKiB("VmHWM:")))
	}
}
