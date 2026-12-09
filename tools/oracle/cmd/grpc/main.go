// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command grpc is the Go protobuf wire oracle for Phase 12 (specs 19 & 20).
// It emits golden wire bytes for canonical walletrpc messages using the pinned
// decred.org/dcrwallet/v5/rpc/walletrpc package and protobuf-go, and decodes
// arbitrary wire payloads for leniency / round-trip checks.
package main

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"

	dcrerrors "decred.org/dcrwallet/v5/errors"
	pb "decred.org/dcrwallet/v5/rpc/walletrpc"
	"github.com/decred/dcrd/hdkeychain/v3"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"
)

func makeGolden(name string) (proto.Message, error) {
	h32 := make([]byte, 32)
	for i := range h32 {
		h32[i] = byte(i + 1)
	}
	prev32 := make([]byte, 32)
	for i := range prev32 {
		prev32[i] = byte(0x80 + i)
	}
	txDetails := &pb.TransactionDetails{
		Hash:        h32,
		Transaction: []byte{0x01, 0x00, 0x00, 0x00, 0xaa, 0xbb},
		Debits: []*pb.TransactionDetails_Input{
			{Index: 0, PreviousAccount: 1, PreviousAmount: 50000000},
		},
		Credits: []*pb.TransactionDetails_Output{
			{
				Index:        1,
				Account:      0,
				Internal:     true,
				Amount:       49990000,
				Address:      "SsqTestAddr",
				OutputScript: []byte{0x76, 0xa9, 0x14},
			},
		},
		Fee:             10000,
		Timestamp:       1700000000,
		TransactionType: pb.TransactionDetails_COINBASE,
	}

	switch name {
	case "version_10_0_0":
		return &pb.VersionResponse{
			VersionString: "10.0.0",
			Major:         10,
			Minor:         0,
			Patch:         0,
		}, nil
	case "version_full":
		return &pb.VersionResponse{
			VersionString: "10.1.2-pre+meta",
			Major:         10,
			Minor:         1,
			Patch:         2,
			Prerelease:    "pre",
			BuildMetadata: "meta",
		}, nil
	case "block_details_field_order":
		// Spec 19 §4.3 item 2: approves_parent=5 declared before transactions=4,
		// must encode in ascending tag order 1, 2, 3, 4, 5, 6.
		return &pb.BlockDetails{
			Hash:           h32,
			Height:         42,
			Timestamp:      1700000100,
			ApprovesParent: true,
			Transactions:   []*pb.TransactionDetails{txDetails},
			PrevBlock:      prev32,
		}, nil
	case "get_tickets_unmined_empty_spender":
		// Spec 19 §4.3 item 4: spender non-nil empty message, block nil.
		return &pb.GetTicketsResponse{
			Ticket: &pb.GetTicketsResponse_TicketDetails{
				Ticket:       txDetails,
				Spender:      &pb.TransactionDetails{},
				TicketStatus: pb.GetTicketsResponse_TicketDetails_UNMINED,
			},
			Block:   nil,
			VspHost: "",
		}, nil
	case "get_tickets_mined_with_block":
		return &pb.GetTicketsResponse{
			Ticket: &pb.GetTicketsResponse_TicketDetails{
				Ticket:       txDetails,
				Spender:      txDetails,
				TicketStatus: pb.GetTicketsResponse_TicketDetails_VOTED,
			},
			Block: &pb.GetTicketsResponse_BlockDetails{
				Hash:      h32,
				Height:    1234,
				Timestamp: 1700000200,
			},
			VspHost: "https://vsp.example.org",
		}, nil
	case "sign_tx_response_packed":
		return &pb.SignTransactionResponse{
			Transaction:          []byte{0x01, 0x02, 0x03},
			UnsignedInputIndexes: []uint32{0, 2, 150},
		}, nil
	case "get_transactions_req_neg":
		// starting_block_height is sint32 (zigzag), ending_block_height is int32 (10-byte varint).
		return &pb.GetTransactionsRequest{
			StartingBlockHeight:       -5,
			EndingBlockHeight:         -1,
			MinimumRecentTransactions: 3,
			TargetTransactionCount:    10,
		}, nil
	case "get_cfilters_req_neg":
		// Both starting_block_height and ending_block_height are sint32.
		return &pb.GetCFiltersRequest{
			StartingBlockHeight: -10,
			EndingBlockHeight:   -1,
		}, nil
	case "get_raw_block_req_neg":
		return &pb.GetRawBlockRequest{
			BlockHeight: -1,
		}, nil
	case "decoded_tx_unknown_tree":
		return &pb.DecodeRawTransactionResponse{
			Transaction: &pb.DecodedTransaction{
				TransactionHash: h32,
				Version:         1,
				LockTime:        0,
				Expiry:          500,
				TransactionType: pb.TransactionDetails_TICKET_PURCHASE,
				Inputs: []*pb.DecodedTransaction_Input{
					{
						PreviousTransactionHash:  prev32,
						PreviousTransactionIndex: 1,
						Tree:                     pb.DecodedTransaction_Input_UNKNOWN,
						Sequence:                 0xffffffff,
						AmountIn:                 100000000,
						BlockHeight:              50,
						BlockIndex:               2,
						SignatureScript:          []byte{0x51},
						SignatureScriptAsm:       "1",
					},
				},
				Outputs: []*pb.DecodedTransaction_Output{
					{
						Value:              50000000,
						Index:              0,
						Version:            0,
						Script:             []byte{0xba, 0x76},
						ScriptAsm:          "OP_SSTX OP_DUP",
						RequiredSignatures: 1,
						ScriptClass:        pb.DecodedTransaction_Output_STAKE_SUBMISSION,
						Addresses:          []string{"SsqTicketAddr"},
						CommitmentAmount:   0,
					},
				},
			},
		}, nil
	case "spv_sync_synced_true":
		return &pb.SpvSyncResponse{
			Synced:           true,
			NotificationType: pb.SyncNotificationType_SYNCED,
		}, nil
	case "spv_sync_synced_false":
		return &pb.SpvSyncResponse{
			Synced:           false,
			NotificationType: pb.SyncNotificationType_UNSYNCED,
		}, nil
	case "spv_sync_headers_started":
		return &pb.SpvSyncResponse{
			NotificationType: pb.SyncNotificationType_FETCHED_HEADERS_STARTED,
		}, nil
	case "spv_sync_headers_progress":
		return &pb.SpvSyncResponse{
			NotificationType: pb.SyncNotificationType_FETCHED_HEADERS_PROGRESS,
			FetchHeaders: &pb.FetchHeadersNotification{
				FetchedHeadersCount: 2000,
				LastHeaderTime:      1700000000,
			},
		}, nil
	case "spv_sync_cfilters_progress_zero":
		return &pb.SpvSyncResponse{
			NotificationType:     pb.SyncNotificationType_FETCHED_MISSING_CFILTERS_PROGRESS,
			FetchMissingCfilters: &pb.FetchMissingCFiltersNotification{},
		}, nil
	case "spv_sync_rescan_progress_zero":
		return &pb.SpvSyncResponse{
			NotificationType: pb.SyncNotificationType_RESCAN_PROGRESS,
			RescanProgress:   &pb.RescanProgressNotification{},
		}, nil
	case "spv_sync_peer_connected":
		return &pb.SpvSyncResponse{
			NotificationType: pb.SyncNotificationType_PEER_CONNECTED,
			PeerInformation: &pb.PeerNotification{
				PeerCount: 3,
				Address:   "1.2.3.4:9108",
			},
		}, nil
	case "wallet_exists_false":
		return &pb.WalletExistsResponse{Exists: false}, nil
	case "wallet_exists_true":
		return &pb.WalletExistsResponse{Exists: true}, nil
	case "coinjoin_sum_by_acct":
		return &pb.GetCoinjoinOutputspByAcctResponse{
			Data: []*pb.CoinjoinTxsSumByAcct{
				{AccountNumber: 0, CoinjoinTxsSum: 7},
				{AccountNumber: 2, CoinjoinTxsSum: 3},
			},
		}, nil
	case "committed_tickets":
		return &pb.CommittedTicketsResponse{
			TicketAddresses: []*pb.CommittedTicketsResponse_TicketAddress{
				{Ticket: h32, Address: "SsqCommitAddr"},
			},
		}, nil
	case "vsp_tickets_by_fee_status":
		return &pb.GetVSPTicketsByFeeStatusRequest{
			FeeStatus: pb.GetVSPTicketsByFeeStatusRequest_VSP_FEE_PROCESS_CONFIRMED,
		}, nil
	case "create_wallet_req":
		return &pb.CreateWalletRequest{
			PublicPassphrase:  []byte("pub"),
			PrivatePassphrase: []byte("priv"),
			Seed:              h32,
			SetBirthTime:      false,
			BirthTime:         1700000000,
			SetBirthHeight:    true,
			BirthHeight:       12345,
		}, nil
	default:
		return nil, fmt.Errorf("unknown golden case %q", name)
	}
}

func newMessageByType(name string) (proto.Message, error) {
	switch name {
	case "SignTransactionRequest":
		return &pb.SignTransactionRequest{}, nil
	case "SignTransactionResponse":
		return &pb.SignTransactionResponse{}, nil
	case "BlockDetails":
		return &pb.BlockDetails{}, nil
	case "AccountNumberRequest":
		return &pb.AccountNumberRequest{}, nil
	case "GetTransactionsRequest":
		return &pb.GetTransactionsRequest{}, nil
	case "GetCFiltersRequest":
		return &pb.GetCFiltersRequest{}, nil
	case "SpvSyncResponse":
		return &pb.SpvSyncResponse{}, nil
	default:
		return nil, fmt.Errorf("unknown msg_type %q", name)
	}
}

func handleGolden(raw json.RawMessage) (any, error) {
	var in struct {
		Case string `json:"case"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	msg, err := makeGolden(in.Case)
	if err != nil {
		return nil, err
	}
	b, err := proto.Marshal(msg)
	if err != nil {
		return nil, err
	}
	return map[string]any{"wire_hex": hex.EncodeToString(b)}, nil
}

func handleRoundtrip(raw json.RawMessage) (any, error) {
	var in struct {
		MsgType string `json:"msg_type"`
		WireHex string `json:"wire_hex"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	msg, err := newMessageByType(in.MsgType)
	if err != nil {
		return nil, err
	}
	wireBytes, err := hex.DecodeString(in.WireHex)
	if err != nil {
		return nil, err
	}
	if err := proto.Unmarshal(wireBytes, msg); err != nil {
		return map[string]any{"decode_error": err.Error()}, nil
	}
	re, err := proto.Marshal(msg)
	if err != nil {
		return nil, err
	}
	return map[string]any{"wire_hex": hex.EncodeToString(re)}, nil
}

// Mirrors internal/rpc/rpcserver/server.go:80-136 verbatim (dcrwallet 54b85b33).
func goErrorCode(err error) codes.Code {
	var kind dcrerrors.Kind
	if errors.As(err, &kind) {
		switch kind {
		case dcrerrors.Bug:
		case dcrerrors.Invalid:
			return codes.InvalidArgument
		case dcrerrors.Permission:
			return codes.PermissionDenied
		case dcrerrors.IO:
		case dcrerrors.Exist:
			return codes.AlreadyExists
		case dcrerrors.NotExist:
			return codes.NotFound
		case dcrerrors.Encoding:
		case dcrerrors.Crypto:
			return codes.DataLoss
		case dcrerrors.Locked:
			return codes.FailedPrecondition
		case dcrerrors.Passphrase:
			return codes.InvalidArgument
		case dcrerrors.Seed:
			return codes.InvalidArgument
		case dcrerrors.WatchingOnly:
			return codes.Unimplemented
		case dcrerrors.InsufficientBalance:
			return codes.ResourceExhausted
		case dcrerrors.ScriptFailure:
		case dcrerrors.Policy:
		case dcrerrors.DoubleSpend:
		case dcrerrors.Protocol:
		case dcrerrors.NoPeers:
			return codes.Unavailable
		}
	}
	if errors.Is(err, hdkeychain.ErrInvalidSeedLen) {
		return codes.InvalidArgument
	}
	if errors.Is(err, context.Canceled) {
		return codes.Canceled
	}
	if s, ok := status.FromError(err); ok {
		code := s.Code()
		if code != codes.OK && code != codes.Unknown {
			return code
		}
	}
	return codes.Unknown
}

func handleErrorCode(raw json.RawMessage) (any, error) {
	dcrerrors.Separator = ":: "
	var in struct {
		Case string `json:"case"`
		Kind int    `json:"kind,omitempty"`
	}
	if err := json.Unmarshal(raw, &in); err != nil {
		return nil, err
	}
	var err error
	switch in.Case {
	case "kind":
		err = dcrerrors.E(dcrerrors.Op("op.test"), dcrerrors.Kind(in.Kind), "leaf")
	case "nested_outer_wins":
		inner := dcrerrors.E(dcrerrors.Op("inner"), dcrerrors.NotExist, "missing")
		err = dcrerrors.E(dcrerrors.Op("outer"), dcrerrors.Locked, inner)
	case "nested_other_falls_to_inner":
		inner := dcrerrors.E(dcrerrors.Op("inner"), dcrerrors.Permission, "denied")
		err = dcrerrors.E(dcrerrors.Op("outer"), inner)
	case "invalid_seed_len":
		err = dcrerrors.E(dcrerrors.Op("wallet.Create"), hdkeychain.ErrInvalidSeedLen)
	case "ctx_canceled":
		err = dcrerrors.E(dcrerrors.Op("wallet.Op"), context.Canceled)
	case "ctx_deadline_exceeded":
		err = dcrerrors.E(dcrerrors.Op("wallet.Op"), context.DeadlineExceeded)
	case "wrapped_status":
		err = status.Error(codes.InvalidArgument, "bad arg")
	default:
		return nil, fmt.Errorf("unknown error_code case %q", in.Case)
	}
	st := status.Newf(goErrorCode(err), "%s", err.Error())
	return map[string]any{
		"code":      int(st.Code()),
		"code_name": st.Code().String(),
		"message":   st.Message(),
	}, nil
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"golden":     handleGolden,
		"roundtrip":  handleRoundtrip,
		"error_code": handleErrorCode,
	})
}
