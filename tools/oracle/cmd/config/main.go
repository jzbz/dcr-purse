// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

// Command config runs verbatim dcrwallet 54b85b33 loadConfig against real
// go-flags v1.5.0 and dumps the resolved configuration as JSON to the path in
// PURSE_CONFIG_DUMP (if set).
package main

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"

	"github.com/decred/dcrd/chaincfg/v3"
	"github.com/decred/slog"
	"github.com/jzbz/dcr-purse/tools/oracle/internal/loggers"
)

var log = loggers.MainLog

var subsystemLoggers = map[string]slog.Logger{
	"DCRW": loggers.MainLog,
	"LODR": loggers.LoaderLog,
	"WLLT": loggers.WalletLog,
	"TKBY": loggers.TkbyLog,
	"SYNC": loggers.SyncLog,
	"PEER": loggers.PeerLog,
	"GRPC": loggers.GrpcLog,
	"RPCS": loggers.JsonrpcLog,
	"AMGR": loggers.AmgrLog,
	"CMGR": loggers.CmgrLog,
	"MIXC": loggers.MixcLog,
	"MIXP": loggers.MixpLog,
	"VSPC": loggers.VspcLog,
}

func setLogLevel(subsystemID string, logLevel string) {
	logger, ok := subsystemLoggers[subsystemID]
	if !ok {
		return
	}
	level, _ := slog.LevelFromString(logLevel)
	logger.SetLevel(level)
}

func setLogLevels(logLevel string) {
	for subsystemID := range subsystemLoggers {
		setLogLevel(subsystemID, logLevel)
	}
}

func networkDir(dataDir string, chainParams *chaincfg.Params) string {
	netname := chainParams.Name
	if chainParams.Name == "testnet3" {
		netname = "testnet3"
	}
	return filepath.Join(dataDir, netname)
}

func checkCreateDir(path string) error {
	return os.MkdirAll(path, 0700)
}

type configDump struct {
	Action               string            `json:"action"`
	ActiveNet            string            `json:"active_net"`
	RemainingArgs        []string          `json:"remaining_args"`
	SubsystemLevels      map[string]string `json:"subsystem_levels"`
	ConfigFile           string            `json:"config_file"`
	ConfigFileSet        bool              `json:"config_file_set"`
	AppDataDir           string            `json:"app_data_dir"`
	AppDataDirSet        bool              `json:"app_data_dir_set"`
	TestNet              bool              `json:"test_net"`
	SimNet               bool              `json:"sim_net"`
	NoInitialLoad        bool              `json:"no_initial_load"`
	DebugLevel           string            `json:"debug_level"`
	LogDir               string            `json:"log_dir"`
	LogSize              string            `json:"log_size"`
	NoFileLogging        bool              `json:"no_file_logging"`
	Profile              []string          `json:"profile"`
	MemProfile           string            `json:"mem_profile"`
	CPUProfile           string            `json:"cpu_profile"`
	WalletPass           string            `json:"wallet_pass"`
	PromptPass           bool              `json:"prompt_pass"`
	Pass                 string            `json:"pass"`
	PromptPublicPass     bool              `json:"prompt_public_pass"`
	EnableTicketBuyer    bool              `json:"enable_ticket_buyer"`
	EnableVoting         bool              `json:"enable_voting"`
	PurchaseAccount      string            `json:"purchase_account"`
	GapLimit             uint32            `json:"gap_limit"`
	WatchLast            uint32            `json:"watch_last"`
	ManualTickets        bool              `json:"manual_tickets"`
	AllowHighFees        bool              `json:"allow_high_fees"`
	RelayFee             int64             `json:"relay_fee"`
	AccountGapLimit      int               `json:"account_gap_limit"`
	DisableCoinTypeUpgr  bool              `json:"disable_coin_type_upgrades"`
	RPCConnect           string            `json:"rpc_connect"`
	CAFile               string            `json:"ca_file"`
	ClientCAFile         string            `json:"client_ca_file"`
	DisableClientTLS     bool              `json:"disable_client_tls"`
	DcrdUsername         string            `json:"dcrd_username"`
	DcrdPassword         string            `json:"dcrd_password"`
	DcrdClientCert       string            `json:"dcrd_client_cert"`
	DcrdClientKey        string            `json:"dcrd_client_key"`
	DcrdAuthType         string            `json:"dcrd_auth_type"`
	Proxy                string            `json:"proxy"`
	ProxyUser            string            `json:"proxy_user"`
	ProxyPass            string            `json:"proxy_pass"`
	CircuitLimit         int               `json:"circuit_limit"`
	TorIsolation         bool              `json:"tor_isolation"`
	NoDcrdProxy          bool              `json:"no_dcrd_proxy"`
	Offline              bool              `json:"offline"`
	SPV                  bool              `json:"spv"`
	SPVConnect           []string          `json:"spv_connect"`
	SPVDisableRelayTx    bool              `json:"spv_disable_relay_tx"`
	RPCCert              string            `json:"rpc_cert"`
	RPCKey               string            `json:"rpc_key"`
	TLSCurve             string            `json:"tls_curve"`
	OneTimeTLSKey        bool              `json:"one_time_tls_key"`
	DisableServerTLS     bool              `json:"disable_server_tls"`
	GRPCListeners        []string          `json:"grpc_listeners"`
	LegacyRPCListeners   []string          `json:"legacy_rpc_listeners"`
	NoGRPC               bool              `json:"no_grpc"`
	NoLegacyRPC          bool              `json:"no_legacy_rpc"`
	LegacyRPCMaxClients  int64             `json:"legacy_rpc_max_clients"`
	LegacyRPCMaxWS       int64             `json:"legacy_rpc_max_websockets"`
	Username             string            `json:"username"`
	Password             string            `json:"password"`
	JSONRPCAuthType      string            `json:"json_rpc_auth_type"`
	PipeTx               *uint             `json:"pipe_tx"`
	PipeRx               *uint             `json:"pipe_rx"`
	RPCListenerEvents    bool              `json:"rpc_listener_events"`
	IssueClientCert      bool              `json:"issue_client_cert"`
	MixingEnabled        bool              `json:"mixing_enabled"`
	CSPPSolver           string            `json:"cspp_solver"`
	MixedAccount         string            `json:"mixed_account"`
	MixedAccountName     string            `json:"mixed_account_name"`
	MixedBranch          uint32            `json:"mixed_branch"`
	TicketSplitAccount   string            `json:"ticket_split_account"`
	ChangeAccount        string            `json:"change_account"`
	MixChange            bool              `json:"mix_change"`
	MixSplitLimit        int               `json:"mix_split_limit"`
	TBBalanceToMaintain  int64             `json:"tb_balance_to_maintain"`
	TBLimit              uint              `json:"tb_limit"`
	TBVotingAccount      string            `json:"tb_voting_account"`
	VSPURL               string            `json:"vsp_url"`
	VSPPubKey            string            `json:"vsp_pub_key"`
	VSPSync              bool              `json:"vsp_sync"`
	VSPMaxFee            int64             `json:"vsp_max_fee"`
}

func writeDump(action string, cfg *config, rem []string) {
	dumpPath := os.Getenv("PURSE_CONFIG_DUMP")
	if dumpPath == "" {
		return
	}
	levels := make(map[string]string, len(subsystemLoggers))
	for tag, l := range subsystemLoggers {
		levels[tag] = l.Level().String()
	}
	curve, _ := cfg.TLSCurve.MarshalFlag()
	d := configDump{
		Action:              action,
		ActiveNet:           activeNet.Params.Name,
		RemainingArgs:       rem,
		SubsystemLevels:     levels,
		ConfigFile:          cfg.ConfigFile.Value,
		ConfigFileSet:       cfg.ConfigFile.ExplicitlySet(),
		AppDataDir:          cfg.AppDataDir.Value,
		AppDataDirSet:       cfg.AppDataDir.ExplicitlySet(),
		TestNet:             cfg.TestNet,
		SimNet:              cfg.SimNet,
		NoInitialLoad:       cfg.NoInitialLoad,
		DebugLevel:          cfg.DebugLevel,
		LogDir:              cfg.LogDir.Value,
		LogSize:             cfg.LogSize,
		NoFileLogging:       cfg.NoFileLogging,
		Profile:             cfg.Profile,
		MemProfile:          cfg.MemProfile,
		CPUProfile:          cfg.CPUProfile,
		WalletPass:          cfg.WalletPass,
		PromptPass:          cfg.PromptPass,
		Pass:                cfg.Pass,
		PromptPublicPass:    cfg.PromptPublicPass,
		EnableTicketBuyer:   cfg.EnableTicketBuyer,
		EnableVoting:        cfg.EnableVoting,
		PurchaseAccount:     cfg.PurchaseAccount,
		GapLimit:            cfg.GapLimit,
		WatchLast:           cfg.WatchLast,
		ManualTickets:       cfg.ManualTickets,
		AllowHighFees:       cfg.AllowHighFees,
		RelayFee:            int64(cfg.RelayFee.Amount),
		AccountGapLimit:     cfg.AccountGapLimit,
		DisableCoinTypeUpgr: cfg.DisableCoinTypeUpgrades,
		RPCConnect:          cfg.RPCConnect,
		CAFile:              cfg.CAFile.Value,
		ClientCAFile:        cfg.ClientCAFile.Value,
		DisableClientTLS:    cfg.DisableClientTLS,
		DcrdUsername:        cfg.DcrdUsername,
		DcrdPassword:        cfg.DcrdPassword,
		DcrdClientCert:      cfg.DcrdClientCert.Value,
		DcrdClientKey:       cfg.DcrdClientKey.Value,
		DcrdAuthType:        cfg.DcrdAuthType,
		Proxy:               cfg.Proxy,
		ProxyUser:           cfg.ProxyUser,
		ProxyPass:           cfg.ProxyPass,
		CircuitLimit:        cfg.CircuitLimit,
		TorIsolation:        cfg.TorIsolation,
		NoDcrdProxy:         cfg.NoDcrdProxy,
		Offline:             cfg.Offline,
		SPV:                 cfg.SPV,
		SPVConnect:          cfg.SPVConnect,
		SPVDisableRelayTx:   cfg.SPVDisableRelayTx,
		RPCCert:             cfg.RPCCert.Value,
		RPCKey:              cfg.RPCKey.Value,
		TLSCurve:            curve,
		OneTimeTLSKey:       cfg.OneTimeTLSKey,
		DisableServerTLS:    cfg.DisableServerTLS,
		GRPCListeners:       cfg.GRPCListeners,
		LegacyRPCListeners:  cfg.LegacyRPCListeners,
		NoGRPC:              cfg.NoGRPC,
		NoLegacyRPC:         cfg.NoLegacyRPC,
		LegacyRPCMaxClients: cfg.LegacyRPCMaxClients,
		LegacyRPCMaxWS:      cfg.LegacyRPCMaxWebsockets,
		Username:            cfg.Username,
		Password:            cfg.Password,
		JSONRPCAuthType:     cfg.JSONRPCAuthType,
		PipeTx:              cfg.PipeTx,
		PipeRx:              cfg.PipeRx,
		RPCListenerEvents:   cfg.RPCListenerEvents,
		IssueClientCert:     cfg.IssueClientCert,
		MixingEnabled:       cfg.MixingEnabled,
		CSPPSolver:          cfg.CSPPSolver.Value,
		MixedAccount:        cfg.MixedAccount,
		MixedAccountName:    cfg.mixedAccount,
		MixedBranch:         cfg.mixedBranch,
		TicketSplitAccount:  cfg.TicketSplitAccount,
		ChangeAccount:       cfg.ChangeAccount,
		MixChange:           cfg.MixChange,
		MixSplitLimit:       cfg.MixSplitLimit,
		TBBalanceToMaintain: int64(cfg.TBOpts.BalanceToMaintainAbsolute.Amount),
		TBLimit:             cfg.TBOpts.Limit,
		TBVotingAccount:     cfg.TBOpts.VotingAccount,
		VSPURL:              cfg.VSPOpts.URL,
		VSPPubKey:           cfg.VSPOpts.PubKey,
		VSPSync:             cfg.VSPOpts.Sync,
		VSPMaxFee:           int64(cfg.VSPOpts.MaxFee.Amount),
	}
	raw, err := json.Marshal(&d)
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(dumpPath, raw, 0600); err != nil {
		panic(err)
	}
}

func createWallet(_ context.Context, cfg *config) error {
	writeDump("create", cfg, nil)
	return nil
}

func createWatchingOnlyWallet(_ context.Context, cfg *config) error {
	writeDump("createwatchingonly", cfg, nil)
	return nil
}

func createSimulationWallet(_ context.Context, _ *config) error {
	return nil
}

func testStartedSolverWorks() error {
	return nil
}

func main() {
	defer loggers.CloseLogRotator()
	cfg, rem, err := loadConfig(context.Background())
	if err != nil {
		os.Exit(1)
	}
	writeDump("ready", cfg, rem)
}
