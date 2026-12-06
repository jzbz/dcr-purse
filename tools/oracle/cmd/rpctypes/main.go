// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Oracle exercising upstream decred.org/dcrwallet/v5/rpc/jsonrpc/types and
// github.com/decred/dcrd/dcrjson/v4 directly (parity pin 54b85b33): method
// registrations, usage flags, one-line usage text, GenerateHelp, ParseParams,
// NewCmd, and MarshalCmd.
package main

import (
	"encoding/json"
	"errors"
	"fmt"

	"decred.org/dcrwallet/v5/rpc/jsonrpc/types"
	"github.com/decred/dcrd/dcrjson/v4"
	dcrdtypes "github.com/decred/dcrd/rpc/jsonrpc/types/v4"

	"github.com/jzbz/dcr-purse/tools/oracle/internal/linejson"
)

// Exact result-type table from decred.org/dcrwallet/v5/internal/rpchelp/methods.go.
// Verified against dcrwallet's internal/rpc/jsonrpc/rpcserverhelp.go in help_parity_test.go.
var (
	returnsBool        = []any{(*bool)(nil)}
	returnsNumber      = []any{(*float64)(nil)}
	returnsString      = []any{(*string)(nil)}
	returnsStringArray = []any{(*[]string)(nil)}
	returnsLTRArray    = []any{(*[]types.ListTransactionsResult)(nil)}
)

var helpResultTypes = map[string][]any{
	"abandontransaction":        nil,
	"accountaddressindex":       {(*int)(nil)},
	"accountsyncaddressindex":   nil,
	"accountunlocked":           {(*types.AccountUnlockedResult)(nil)},
	"addmultisigaddress":        returnsString,
	"addtransaction":            nil,
	"auditreuse":                {(*map[string][]string)(nil)},
	"consolidate":               returnsString,
	"createmultisig":            {(*types.CreateMultiSigResult)(nil)},
	"createnewaccount":          nil,
	"createrawtransaction":      returnsString,
	"createsignature":           {(*types.CreateSignatureResult)(nil)},
	"debuglevel":                returnsString,
	"disapprovepercent":         {(*uint32)(nil)},
	"discoverusage":             nil,
	"dumpprivkey":               returnsString,
	"fundrawtransaction":        {(*types.FundRawTransactionResult)(nil)},
	"getaccount":                returnsString,
	"getaccountaddress":         returnsString,
	"getaddressesbyaccount":     returnsStringArray,
	"getbalance":                {(*types.GetBalanceResult)(nil)},
	"getbestblock":              {(*dcrdtypes.GetBestBlockResult)(nil)},
	"getbestblockhash":          returnsString,
	"getblockcount":             returnsNumber,
	"getblockhash":              returnsString,
	"getblockheader":            {(*dcrdtypes.GetBlockHeaderVerboseResult)(nil)},
	"getblock":                  {(*dcrdtypes.GetBlockVerboseResult)(nil)},
	"getcoinjoinsbyacct":        {(*map[string]uint32)(nil)},
	"getcurrentnet":             {(*uint32)(nil)},
	"getinfo":                   {(*types.InfoWalletResult)(nil)},
	"getmasterpubkey":           {(*string)(nil)},
	"getmultisigoutinfo":        {(*types.GetMultisigOutInfoResult)(nil)},
	"getnewaddress":             returnsString,
	"getpeerinfo":               {(*types.GetPeerInfoResult)(nil)},
	"getrawchangeaddress":       returnsString,
	"getreceivedbyaccount":      returnsNumber,
	"getreceivedbyaddress":      returnsNumber,
	"getstakeinfo":              {(*types.GetStakeInfoResult)(nil)},
	"gettickets":                {(*types.GetTicketsResult)(nil)},
	"gettransaction":            {(*types.GetTransactionResult)(nil)},
	"gettxout":                  {(*dcrdtypes.GetTxOutResult)(nil)},
	"getunconfirmedbalance":     returnsNumber,
	"getvotechoices":            {(*types.GetVoteChoicesResult)(nil)},
	"getwalletfee":              returnsNumber,
	"getcfilterv2":              {(*types.GetCFilterV2Result)(nil)},
	"help":                      {(*string)(nil), (*string)(nil)},
	"importcfiltersv2":          nil,
	"importprivkey":             nil,
	"importpubkey":              nil,
	"importscript":              nil,
	"importxpub":                nil,
	"listaccounts":              {(*map[string]float64)(nil)},
	"listaddresstransactions":   returnsLTRArray,
	"listalltransactions":       returnsLTRArray,
	"listlockunspent":           {(*[]dcrdtypes.TransactionInput)(nil)},
	"listreceivedbyaccount":     {(*[]types.ListReceivedByAccountResult)(nil)},
	"listreceivedbyaddress":     {(*[]types.ListReceivedByAddressResult)(nil)},
	"listsinceblock":            {(*types.ListSinceBlockResult)(nil)},
	"listtransactions":          returnsLTRArray,
	"listunspent":               {(*types.ListUnspentResult)(nil)},
	"lockaccount":               nil,
	"lockunspent":               returnsBool,
	"mixaccount":                nil,
	"mixoutput":                 nil,
	"processunmanagedticket":    nil,
	"purchaseticket":            returnsString,
	"redeemmultisigout":         {(*types.RedeemMultiSigOutResult)(nil)},
	"redeemmultisigouts":        {(*types.RedeemMultiSigOutResult)(nil)},
	"renameaccount":             nil,
	"rescanwallet":              nil,
	"sendfrom":                  returnsString,
	"sendfromtreasury":          returnsString,
	"sendmany":                  returnsString,
	"sendrawtransaction":        returnsString,
	"sendtoaddress":             returnsString,
	"sendtomultisig":            returnsString,
	"sendtotreasury":            returnsString,
	"setaccountpassphrase":      nil,
	"setdisapprovepercent":      nil,
	"settreasurypolicy":         nil,
	"settspendpolicy":           nil,
	"settxfee":                  returnsBool,
	"setvotechoice":             nil,
	"signmessage":               returnsString,
	"signrawtransaction":        {(*types.SignRawTransactionResult)(nil)},
	"signrawtransactions":       {(*types.SignRawTransactionsResult)(nil)},
	"spendoutputs":              returnsString,
	"sweepaccount":              {(*types.SweepAccountResult)(nil)},
	"syncstatus":                {(*types.SyncStatusResult)(nil)},
	"ticketinfo":                {(*[]types.TicketInfoResult)(nil)},
	"treasurypolicy":            {(*[]types.TreasuryPolicyResult)(nil), (*types.TreasuryPolicyResult)(nil)},
	"tspendpolicy":              {(*[]types.TSpendPolicyResult)(nil), (*types.TSpendPolicyResult)(nil)},
	"unlockaccount":             nil,
	"validateaddress":           {(*types.ValidateAddressWalletResult)(nil)},
	"validatepredcp0005cf":      returnsBool,
	"verifymessage":             returnsBool,
	"version":                   {(*map[string]dcrdtypes.VersionResult)(nil)},
	"walletinfo":                {(*types.WalletInfoResult)(nil)},
	"walletislocked":            returnsBool,
	"walletlock":                nil,
	"walletpassphrase":          nil,
	"walletpassphrasechange":    nil,
	"walletpubpassphrasechange": nil,
}

type typedArg struct {
	Kind string          `json:"kind"`
	Val  json.RawMessage `json:"val,omitempty"`
}

type request struct {
	Op     string            `json:"op"`
	Method string            `json:"method,omitempty"`
	Params []string          `json:"params,omitempty"`
	Args   []typedArg        `json:"args,omitempty"`
	Descs  map[string]string `json:"descs,omitempty"`
}

type registeredInfo struct {
	Method   string `json:"method"`
	Flags    uint32 `json:"flags"`
	FlagsStr string `json:"flags_str"`
	Usage    string `json:"usage"`
}

type response struct {
	Registered []registeredInfo `json:"registered,omitempty"`
	Help       string           `json:"help,omitempty"`
	Marshaled  string           `json:"marshaled,omitempty"`
	StructJSON string           `json:"struct_json,omitempty"`
	ErrKind    string           `json:"err_kind,omitempty"`
	ErrMsg     string           `json:"err_msg,omitempty"`
}

func errToResp(err error) response {
	var djErr dcrjson.Error
	if errors.As(err, &djErr) {
		kind := ""
		if djErr.Err != nil {
			kind = djErr.Err.Error()
		}
		return response{
			ErrKind: kind,
			ErrMsg:  djErr.Description,
		}
	}
	return response{
		ErrKind: "other",
		ErrMsg:  err.Error(),
	}
}

func decodeTypedArg(a typedArg) (any, error) {
	switch a.Kind {
	case "nil":
		return nil, nil
	case "string":
		var s string
		if err := json.Unmarshal(a.Val, &s); err != nil {
			return nil, err
		}
		return s, nil
	case "int":
		var v int
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "int32":
		var v int32
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "int64":
		var v int64
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "uint32":
		var v uint32
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "uint64":
		var v uint64
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "float64":
		var v float64
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	case "bool":
		var v bool
		if err := json.Unmarshal(a.Val, &v); err != nil {
			return nil, err
		}
		return v, nil
	default:
		return nil, fmt.Errorf("unknown arg kind %q", a.Kind)
	}
}

func handle(req request) (response, error) {
	switch req.Op {
	case "registered":
		methods := dcrjson.RegisteredMethods(types.Method(""))
		out := make([]registeredInfo, 0, len(methods))
		for _, m := range methods {
			flags, err := dcrjson.MethodUsageFlags(types.Method(m))
			if err != nil {
				return response{}, err
			}
			usage, err := dcrjson.MethodUsageText(types.Method(m))
			if err != nil {
				return response{}, err
			}
			out = append(out, registeredInfo{
				Method:   m,
				Flags:    uint32(flags),
				FlagsStr: flags.String(),
				Usage:    usage,
			})
		}
		return response{Registered: out}, nil

	case "help":
		rtypes, ok := helpResultTypes[req.Method]
		if !ok {
			return response{ErrKind: "not_in_help", ErrMsg: "method not in help table"}, nil
		}
		helpText, err := dcrjson.GenerateHelp(types.Method(req.Method), req.Descs, rtypes...)
		if err != nil {
			r := errToResp(err)
			r.Help = helpText
			return r, nil
		}
		return response{Help: helpText}, nil

	case "parse":
		rawParams := make([]json.RawMessage, len(req.Params))
		for i, p := range req.Params {
			rawParams[i] = json.RawMessage(p)
		}
		cmd, err := dcrjson.ParseParams(types.Method(req.Method), rawParams)
		if err != nil {
			return errToResp(err), nil
		}
		marshaled, err := dcrjson.MarshalCmd("1.0", 1, cmd)
		if err != nil {
			return errToResp(err), nil
		}
		structJSON, err := json.Marshal(cmd)
		if err != nil {
			return response{}, err
		}
		return response{
			Marshaled:  string(marshaled),
			StructJSON: string(structJSON),
		}, nil

	case "new_cmd":
		args := make([]any, len(req.Args))
		for i, a := range req.Args {
			v, err := decodeTypedArg(a)
			if err != nil {
				return response{}, err
			}
			args[i] = v
		}
		cmd, err := dcrjson.NewCmd(types.Method(req.Method), args...)
		if err != nil {
			return errToResp(err), nil
		}
		marshaled, err := dcrjson.MarshalCmd("1.0", 1, cmd)
		if err != nil {
			return errToResp(err), nil
		}
		structJSON, err := json.Marshal(cmd)
		if err != nil {
			return response{}, err
		}
		return response{
			Marshaled:  string(marshaled),
			StructJSON: string(structJSON),
		}, nil

	default:
		return response{}, fmt.Errorf("unknown op %q", req.Op)
	}
}

func main() {
	linejson.Serve(map[string]linejson.Handler{
		"call": func(args json.RawMessage) (any, error) {
			var req request
			if err := json.Unmarshal(args, &req); err != nil {
				return nil, err
			}
			return handle(req)
		},
	})
}
