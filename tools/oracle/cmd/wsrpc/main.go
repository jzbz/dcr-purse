// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command wsrpc is the Go oracle for purse-wsrpc (Phase 6 P1):
//   - wsrpc.encode_request: marshals a JSON-RPC 2.0 request identically to
//     github.com/jrick/wsrpc/v2@v2.3.8 (json.NewEncoder over wsrpc.request).
//   - wsrpc.start_server: starts a live Go gorilla/websocket@v1.5.1 +
//     crypto/tls server (ws://, wss:// with P-521 cert, or mTLS with P-256
//     client cert) for live cross-implementation interoperability testing.
package main

import (
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"math/big"
	"net"
	"net/http"
	"sync"
	"time"

	"github.com/gorilla/websocket"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

// Exact mirror of github.com/jrick/wsrpc/v2@v2.3.8/rpc.go:98-105.
type wsrpcRequest struct {
	JSONRPC string            `json:"jsonrpc"`
	Method  string            `json:"method"`
	Params  []json.RawMessage `json:"params,omitempty"`
	ID      uint32            `json:"id"`
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"wsrpc.encode_request": handleEncodeRequest,
		"wsrpc.start_server":   handleStartServer,
	})
}

func handleEncodeRequest(raw json.RawMessage) (any, error) {
	var in struct {
		Method    string   `json:"method"`
		ParamsRaw []string `json:"params_raw"`
		ID        uint32   `json:"id"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var params []json.RawMessage
	for _, p := range in.ParamsRaw {
		params = append(params, json.RawMessage(p))
	}
	req := wsrpcRequest{
		JSONRPC: "2.0",
		Method:  in.Method,
		Params:  params,
		ID:      in.ID,
	}
	var buf bytes.Buffer
	if err := json.NewEncoder(&buf).Encode(&req); err != nil {
		return nil, err
	}
	return map[string]any{
		"hex": hex.EncodeToString(buf.Bytes()),
	}, nil
}

type startServerIn struct {
	TLS         bool   `json:"tls"`
	RequireMTLS bool   `json:"require_mtls"`
	User        string `json:"user"`
	Pass        string `json:"pass"`
}

func generateSelfSignedCert(curve elliptic.Curve, cn string, isCA bool) ([]byte, []byte, *x509.Certificate, error) {
	priv, err := ecdsa.GenerateKey(curve, rand.Reader)
	if err != nil {
		return nil, nil, nil, err
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: cn},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature | x509.KeyUsageKeyEncipherment,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth, x509.ExtKeyUsageClientAuth},
		IPAddresses:  []net.IP{net.ParseIP("127.0.0.1")},
		DNSNames:     []string{"localhost"},
	}
	if isCA {
		tmpl.IsCA = true
		tmpl.BasicConstraintsValid = true
		tmpl.KeyUsage |= x509.KeyUsageCertSign
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &priv.PublicKey, priv)
	if err != nil {
		return nil, nil, nil, err
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		return nil, nil, nil, err
	}
	keyDER, err := x509.MarshalECPrivateKey(priv)
	if err != nil {
		return nil, nil, nil, err
	}
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	keyPEM := pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyDER})
	return certPEM, keyPEM, cert, nil
}

func handleStartServer(raw json.RawMessage) (any, error) {
	var in startServerIn
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}

	var (
		tlsCfg        *tls.Config
		caPEM         []byte
		clientCertPEM []byte
		clientKeyPEM  []byte
	)
	if in.TLS {
		// Use P-521 matching dcrd's default rpc.cert curve.
		srvCertPEM, srvKeyPEM, _, err := generateSelfSignedCert(elliptic.P521(), "dcrd-test-server", true)
		if err != nil {
			return nil, err
		}
		srvPair, err := tls.X509KeyPair(srvCertPEM, srvKeyPEM)
		if err != nil {
			return nil, err
		}
		caPEM = srvCertPEM
		tlsCfg = &tls.Config{
			MinVersion:   tls.VersionTLS12,
			Certificates: []tls.Certificate{srvPair},
		}
		if in.RequireMTLS {
			cCertPEM, cKeyPEM, _, err := generateSelfSignedCert(elliptic.P256(), "dcr-purse-client", true)
			if err != nil {
				return nil, err
			}
			clientCertPEM = cCertPEM
			clientKeyPEM = cKeyPEM
			pool := x509.NewCertPool()
			pool.AppendCertsFromPEM(cCertPEM)
			tlsCfg.ClientCAs = pool
			tlsCfg.ClientAuth = tls.RequireAndVerifyClientCert
		}
	}

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	if tlsCfg != nil {
		ln = tls.NewListener(ln, tlsCfg)
	}

	upgrader := websocket.Upgrader{
		CheckOrigin: func(r *http.Request) bool { return true },
	}

	mux := http.NewServeMux()
	mux.HandleFunc("/ws", func(w http.ResponseWriter, r *http.Request) {
		if in.User != "" {
			want := "Basic " + base64.StdEncoding.EncodeToString([]byte(in.User+":"+in.Pass))
			if r.Header.Get("Authorization") != want {
				http.Error(w, "unauthorized", http.StatusUnauthorized)
				return
			}
		}
		userAgent := r.Header.Get("User-Agent")
		wsExt := r.Header.Get("Sec-WebSocket-Extensions")

		conn, err := upgrader.Upgrade(w, r, nil)
		if err != nil {
			return
		}
		defer conn.Close()

		var writeMu sync.Mutex
		writeJSON := func(v any) error {
			writeMu.Lock()
			defer writeMu.Unlock()
			return conn.WriteJSON(v)
		}
		writeRaw := func(b []byte) error {
			writeMu.Lock()
			defer writeMu.Unlock()
			return conn.WriteMessage(websocket.TextMessage, b)
		}
		writeControl := func(msgType int, data []byte) error {
			writeMu.Lock()
			defer writeMu.Unlock()
			return conn.WriteControl(msgType, data, time.Now().Add(2*time.Second))
		}

		pongCh := make(chan string, 4)
		conn.SetPongHandler(func(appData string) error {
			select {
			case pongCh <- appData:
			default:
			}
			return nil
		})

		type inMsg struct {
			JSONRPC string            `json:"jsonrpc"`
			Method  string            `json:"method"`
			Params  []json.RawMessage `json:"params"`
			ID      uint32            `json:"id"`
		}

		var delayed []inMsg

		for {
			var msg inMsg
			if err := conn.ReadJSON(&msg); err != nil {
				return
			}
			switch msg.Method {
			case "handshake_info":
				_ = writeJSON(map[string]any{
					"result": map[string]any{
						"user_agent": userAgent,
						"extensions": wsExt,
					},
					"error": nil,
					"id":    msg.ID,
				})
			case "echo":
				_ = writeJSON(map[string]any{
					"result": msg.Params,
					"error":  nil,
					"id":     msg.ID,
				})
			case "void_ok":
				_ = writeJSON(map[string]any{
					"result": nil,
					"error":  nil,
					"id":     msg.ID,
				})
			case "missing_result":
				_ = writeRaw([]byte(fmt.Sprintf(`{"id":%d}`, msg.ID)))
			case "error_dup":
				_ = writeJSON(map[string]any{
					"result": nil,
					"error": map[string]any{
						"code":    -40,
						"message": "TX rejected: already have transaction",
						"data":    "extra",
					},
					"id": msg.ID,
				})
			case "ping_client":
				id := msg.ID
				go func() {
					_ = writeControl(websocket.PingMessage, []byte("hello-ping"))
					select {
					case got := <-pongCh:
						_ = writeJSON(map[string]any{"result": got, "error": nil, "id": id})
					case <-time.After(3 * time.Second):
						_ = writeJSON(map[string]any{
							"result": nil,
							"error":  map[string]any{"code": -1, "message": "pong timeout"},
							"id":     id,
						})
					}
				}()
			case "batch_reverse_push":
				delayed = append(delayed, msg)
			case "batch_reverse_flush":
				for i := len(delayed) - 1; i >= 0; i-- {
					d := delayed[i]
					_ = writeJSON(map[string]any{
						"result": d.Params,
						"error":  nil,
						"id":     d.ID,
					})
				}
				delayed = nil
				_ = writeJSON(map[string]any{"result": "flushed", "error": nil, "id": msg.ID})
			case "send_notifications":
				var count int
				if len(msg.Params) > 0 {
					_ = json.Unmarshal(msg.Params[0], &count)
				}
				for i := 0; i < count; i++ {
					_ = writeJSON(map[string]any{
						"jsonrpc": "1.0",
						"method":  "test_ntfn",
						"params":  []any{i},
						"id":      nil,
					})
				}
				_ = writeJSON(map[string]any{"result": count, "error": nil, "id": msg.ID})
			case "reentrant_check":
				_ = writeJSON(map[string]any{"result": "reentrant-ok", "error": nil, "id": msg.ID})
			case "never_reply":
				// Intentionally do not respond so client cancellation can be tested.
			case "send_null_id_error":
				_ = writeRaw([]byte(`{"result":null,"error":{"code":-32700,"message":"parse error"},"id":null}`))
			case "close_going_away":
				_ = writeControl(websocket.CloseMessage,
					websocket.FormatCloseMessage(websocket.CloseGoingAway, "shutting down"))
				return
			case "abrupt_drop":
				_ = conn.UnderlyingConn().Close()
				return
			default:
				_ = writeJSON(map[string]any{
					"result": nil,
					"error":  map[string]any{"code": -32601, "message": "method not found"},
					"id":     msg.ID,
				})
			}
		}
	})

	srv := &http.Server{Handler: mux}
	go func() {
		if err := srv.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
			return
		}
	}()

	scheme := "ws"
	if in.TLS {
		scheme = "wss"
	}
	return map[string]any{
		"url":             fmt.Sprintf("%s://%s/ws", scheme, ln.Addr().String()),
		"ca_pem":          string(caPEM),
		"client_cert_pem": string(clientCertPEM),
		"client_key_pem":  string(clientKeyPEM),
	}, nil
}
