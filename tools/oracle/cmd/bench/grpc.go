// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Phase 12 gRPC 10.0.0 server concurrency workloads (ADR-0004, ADR-0008 Open
// point 4, ADR-0014 §4 Phase 7/12 row, Phase 12 Slice P7), mirroring
// crates/purse-bench/src/grpc.rs fixture-for-fixture and check-for-check
// over upstream dcrwallet's internal/rpc/rpcserver + google.golang.org/grpc.
package main

import (
	"context"
	"crypto/elliptic"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"decred.org/dcrwallet/v5/errors"
	pb "decred.org/dcrwallet/v5/rpc/walletrpc"
	"decred.org/dcrwallet/v5/wallet"
	_ "decred.org/dcrwallet/v5/wallet/drivers/bdb"
	"decred.org/dcrwallet/v5/wallet/udb"
	"github.com/decred/dcrd/certgen"
	"github.com/decred/dcrd/chaincfg/chainhash"
	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/dcrd/dcrutil/v4"
	"github.com/decred/dcrd/wire"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/loader"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/rpcserver"
	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials"
)

var grpcBenchWorkloads = []string{
	"grpc.c1.balance.p50",
	"grpc.c1.balance.p99",
	"grpc.c1.balance.per_req",
	"grpc.c8.balance.p50",
	"grpc.c8.balance.p99",
	"grpc.c8.balance.per_req",
	"grpc.c1.accounts.p50",
	"grpc.c1.accounts.p99",
	"grpc.c1.accounts.per_req",
	"grpc.c8.accounts.p50",
	"grpc.c8.accounts.p99",
	"grpc.c8.accounts.per_req",
	"grpc.c1.validateaddress.p50",
	"grpc.c1.validateaddress.p99",
	"grpc.c1.validateaddress.per_req",
	"grpc.c8.validateaddress.p50",
	"grpc.c8.validateaddress.p99",
	"grpc.c8.validateaddress.per_req",
	"grpc.c1.gettransactions.p50",
	"grpc.c1.gettransactions.p99",
	"grpc.c1.gettransactions.per_req",
	"grpc.c8.gettransactions.p50",
	"grpc.c8.gettransactions.p99",
	"grpc.c8.gettransactions.per_req",
	"grpc.c1.signmessage.p50",
	"grpc.c1.signmessage.p99",
	"grpc.c1.signmessage.per_req",
	"grpc.c8.signmessage.p50",
	"grpc.c8.signmessage.p99",
	"grpc.c8.signmessage.per_req",
	"grpc.c1.nextaddress.p50",
	"grpc.c1.nextaddress.p99",
	"grpc.c1.nextaddress.per_req",
	"grpc.c8.nextaddress.p50",
	"grpc.c8.nextaddress.p99",
	"grpc.c8.nextaddress.per_req",
}

func grpcServiceName(fullMethod string) string {
	trimmed := strings.TrimPrefix(fullMethod, "/")
	service, _, ok := strings.Cut(trimmed, "/")
	if !ok {
		return trimmed
	}
	return service
}

func grpcUnaryReadyInterceptor(
	ctx context.Context,
	req any,
	info *grpc.UnaryServerInfo,
	handler grpc.UnaryHandler,
) (any, error) {
	if err := rpcserver.ServiceReady(grpcServiceName(info.FullMethod)); err != nil {
		return nil, err
	}
	return handler(ctx, req)
}

func grpcStreamReadyInterceptor(
	srv any,
	ss grpc.ServerStream,
	info *grpc.StreamServerInfo,
	handler grpc.StreamHandler,
) error {
	if err := rpcserver.ServiceReady(grpcServiceName(info.FullMethod)); err != nil {
		return err
	}
	return handler(srv, ss)
}

func dialGRPCClient(addr string, clientTLSCfg *tls.Config) (*grpc.ClientConn, pb.WalletServiceClient) {
	creds := credentials.NewTLS(clientTLSCfg.Clone())
	conn, err := grpc.NewClient(addr, grpc.WithTransportCredentials(creds))
	must(err)
	return conn, pb.NewWalletServiceClient(conn)
}

func benchGRPCConcurrent(
	baseName, addr string,
	clientTLSCfg *tls.Config,
	clients, totalReqs int,
	op func(ctx context.Context, cli pb.WalletServiceClient) uint64,
) {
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

	conns := make([]*grpc.ClientConn, clients)
	clis := make([]pb.WalletServiceClient, clients)
	ctx := context.Background()
	warm := 4
	if cfg.smoke {
		warm = 1
	}
	for i := 0; i < clients; i++ {
		conns[i], clis[i] = dialGRPCClient(addr, clientTLSCfg)
		for w := 0; w < warm; w++ {
			sink ^= op(ctx, clis[i])
		}
	}
	defer func() {
		for _, c := range conns {
			_ = c.Close()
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
			cli := clis[i]
			go func() {
				defer doneWG.Done()
				local := make([]float64, 0, reqsPerClient)
				var sAcc uint64
				readyWG.Done()
				<-ready
				for r := 0; r < reqsPerClient; r++ {
					t0 := time.Now()
					sAcc ^= op(ctx, cli)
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

func grpcWorkloads() {
	if !anySelected(grpcBenchWorkloads...) {
		return
	}
	errors.Separator = ":: "

	tmpDir, err := os.MkdirTemp("", "purse-bench-grpc-go-*")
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
	rng := splitMix(0x6772_7063)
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

	// Open through real loader.Loader + rpcserver (exact production path).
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

	// Generate P-256 mTLS server & client cert pairs (matching Decrediton default).
	validUntil := time.Now().Add(24 * time.Hour)
	srvCertPEM, srvKeyPEM, err := certgen.NewTLSCertPair(elliptic.P256(), "purse-bench-server", validUntil, []string{"localhost", "127.0.0.1"})
	must(err)
	cliCertPEM, cliKeyPEM, err := certgen.NewTLSCertPair(elliptic.P256(), "purse-bench-client", validUntil, []string{"localhost", "127.0.0.1"})
	must(err)

	srvKeyPair, err := tls.X509KeyPair(srvCertPEM, srvKeyPEM)
	must(err)
	cliKeyPair, err := tls.X509KeyPair(cliCertPEM, cliKeyPEM)
	must(err)

	clientCAs := x509.NewCertPool()
	if !clientCAs.AppendCertsFromPEM(cliCertPEM) {
		panic("append client CA")
	}
	serverCAs := x509.NewCertPool()
	if !serverCAs.AppendCertsFromPEM(srvCertPEM) {
		panic("append server CA")
	}

	serverTLS := &tls.Config{
		MinVersion:   tls.VersionTLS12,
		Certificates: []tls.Certificate{srvKeyPair},
		ClientAuth:   tls.RequireAndVerifyClientCert,
		ClientCAs:    clientCAs,
	}
	clientTLS := &tls.Config{
		MinVersion:   tls.VersionTLS12,
		Certificates: []tls.Certificate{cliKeyPair},
		RootCAs:      serverCAs,
		ServerName:   "localhost",
	}

	grpcSrv := grpc.NewServer(
		grpc.Creds(credentials.NewTLS(serverTLS)),
		grpc.UnaryInterceptor(grpcUnaryReadyInterceptor),
		grpc.StreamInterceptor(grpcStreamReadyInterceptor),
	)
	rpcserver.RegisterServices(grpcSrv)
	rpcserver.StartWalletService(loadedW)

	lis, err := net.Listen("tcp", "127.0.0.1:0")
	must(err)
	addr := lis.Addr().String()
	go func() {
		_ = grpcSrv.Serve(lis)
	}()
	defer grpcSrv.Stop()

	shaHex := func(b []byte) string {
		sum := sha256.Sum256(b)
		return hex.EncodeToString(sum[:])
	}

	// Cross-check identical fixture responses against Rust.
	checkConn, checkCli := dialGRPCClient(addr, clientTLS)
	balResp, err := checkCli.Balance(ctx, &pb.BalanceRequest{
		AccountNumber:         0,
		RequiredConfirmations: 0,
	})
	must(err)
	balCanon := fmt.Sprintf("%d:%d:%d:%d:%d:%d:%d",
		balResp.Total, balResp.Spendable, balResp.ImmatureReward,
		balResp.ImmatureStakeGeneration, balResp.LockedByTickets,
		balResp.VotingAuthority, balResp.Unconfirmed)

	acctResp, err := checkCli.Accounts(ctx, &pb.AccountsRequest{})
	must(err)
	var acctLines []string
	acctLines = append(acctLines, fmt.Sprintf("%d:%x", acctResp.CurrentBlockHeight, acctResp.CurrentBlockHash))
	for _, a := range acctResp.Accounts {
		acctLines = append(acctLines, fmt.Sprintf("%d:%s:%d:%d:%d:%d",
			a.AccountNumber, a.AccountName, a.TotalBalance,
			a.ExternalKeyCount, a.InternalKeyCount, a.ImportedKeyCount))
	}

	valResp, err := checkCli.ValidateAddress(ctx, &pb.ValidateAddressRequest{Address: addr0})
	must(err)
	valCanon := fmt.Sprintf("%v:%v:%d:%s:%x:%v",
		valResp.IsValid, valResp.IsMine, valResp.AccountNumber,
		valResp.PubKeyAddr, valResp.PubKey, valResp.IsScript)

	signResp, err := checkCli.SignMessage(ctx, &pb.SignMessageRequest{
		Address: addr0,
		Message: "bench-payload",
	})
	must(err)

	txStream, err := checkCli.GetTransactions(ctx, &pb.GetTransactionsRequest{
		StartingBlockHeight:    0,
		EndingBlockHeight:      0,
		TargetTransactionCount: 50,
	})
	must(err)
	var txHashes []string
	for {
		msg, err := txStream.Recv()
		if err == io.EOF {
			break
		}
		must(err)
		if msg.MinedTransactions != nil {
			for _, t := range msg.MinedTransactions.Transactions {
				txHashes = append(txHashes, hex.EncodeToString(t.Hash))
			}
		}
		for _, t := range msg.UnminedTransactions {
			txHashes = append(txHashes, hex.EncodeToString(t.Hash))
		}
	}
	sort.Strings(txHashes)
	_ = checkConn.Close()

	check("grpc.balance_sha256", shaHex([]byte(balCanon)))
	check("grpc.accounts_sha256", sha256Lines(acctLines))
	check("grpc.validateaddress_sha256", shaHex([]byte(valCanon)))
	check("grpc.signmessage_sha256", shaHex(signResp.Signature))
	check("grpc.gettransactions_count", fmt.Sprintf("%d", len(txHashes)))
	check("grpc.gettransactions_sha256", sha256Lines(txHashes))

	fastN := 800
	medN := 160
	if cfg.smoke {
		fastN = 8
		medN = 8
	}

	balOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		r, err := cli.Balance(ctx, &pb.BalanceRequest{AccountNumber: 0, RequiredConfirmations: 0})
		must(err)
		return uint64(r.Total)
	}
	acctOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		r, err := cli.Accounts(ctx, &pb.AccountsRequest{})
		must(err)
		return uint64(len(r.Accounts))
	}
	valOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		r, err := cli.ValidateAddress(ctx, &pb.ValidateAddressRequest{Address: addr0})
		must(err)
		return uint64(len(r.PubKey))
	}
	getTxOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		st, err := cli.GetTransactions(ctx, &pb.GetTransactionsRequest{
			StartingBlockHeight:    0,
			EndingBlockHeight:      0,
			TargetTransactionCount: 50,
		})
		must(err)
		var count uint64
		for {
			m, err := st.Recv()
			if err == io.EOF {
				break
			}
			must(err)
			count += uint64(len(m.UnminedTransactions))
			if m.MinedTransactions != nil {
				count += uint64(len(m.MinedTransactions.Transactions))
			}
		}
		return count
	}
	signOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		r, err := cli.SignMessage(ctx, &pb.SignMessageRequest{
			Address: addr0,
			Message: "bench-payload",
		})
		must(err)
		return uint64(len(r.Signature))
	}
	nextAddrOp := func(ctx context.Context, cli pb.WalletServiceClient) uint64 {
		r, err := cli.NextAddress(ctx, &pb.NextAddressRequest{
			Account:   0,
			Kind:      pb.NextAddressRequest_BIP0044_EXTERNAL,
			GapPolicy: pb.NextAddressRequest_GAP_POLICY_IGNORE,
		})
		must(err)
		return uint64(len(r.Address))
	}

	benchGRPCConcurrent("grpc.c1.balance", addr, clientTLS, 1, fastN, balOp)
	benchGRPCConcurrent("grpc.c8.balance", addr, clientTLS, 8, fastN, balOp)
	benchGRPCConcurrent("grpc.c1.accounts", addr, clientTLS, 1, fastN, acctOp)
	benchGRPCConcurrent("grpc.c8.accounts", addr, clientTLS, 8, fastN, acctOp)
	benchGRPCConcurrent("grpc.c1.validateaddress", addr, clientTLS, 1, fastN, valOp)
	benchGRPCConcurrent("grpc.c8.validateaddress", addr, clientTLS, 8, fastN, valOp)
	benchGRPCConcurrent("grpc.c1.gettransactions", addr, clientTLS, 1, medN, getTxOp)
	benchGRPCConcurrent("grpc.c8.gettransactions", addr, clientTLS, 8, medN, getTxOp)
	benchGRPCConcurrent("grpc.c1.signmessage", addr, clientTLS, 1, medN, signOp)
	benchGRPCConcurrent("grpc.c8.signmessage", addr, clientTLS, 8, medN, signOp)
	benchGRPCConcurrent("grpc.c1.nextaddress", addr, clientTLS, 1, medN, nextAddrOp)
	benchGRPCConcurrent("grpc.c8.nextaddress", addr, clientTLS, 8, medN, nextAddrOp)

	rssStop.Store(true)
	rssWG.Wait()
	if runtime.GOOS == "linux" {
		meta("grpc_peak_rss_anon_kib", fmt.Sprintf("%d", rssPeak.Load()))
		meta("grpc_vm_hwm_kib", fmt.Sprintf("%d", jsonrpcProcStatusKiB("VmHWM:")))
	}
}
