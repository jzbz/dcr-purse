#!/usr/bin/env bash
# Copyright (c) 2026 The dcr-purse developers
# Use of this source code is governed by an ISC license that can be found in
# the LICENSE file.
#
# Periodic paired Go dcrwallet vs dcr-purse live soak comparator (brief §6
# Phase 13, OQ5 (a)). Compares best block, listaccounts, getbalance, and recent
# listtransactions between two live wallets sharing the same seed and exits
# non-zero immediately on any divergence.

set -euo pipefail

: "${SOAK_GO_ARGS:?set SOAK_GO_ARGS to dcrctl connection flags for Go dcrwallet}"
: "${SOAK_RUST_ARGS:?set SOAK_RUST_ARGS to dcrctl connection flags for dcr-purse}"

DCRCTL="${DCRCTL:-dcrctl}"
INTERVAL="${SOAK_INTERVAL_SECS:-300}"
ONCE="${SOAK_ONCE:-0}"
ALIGN_RETRIES="${SOAK_ALIGN_RETRIES:-12}"
ALIGN_SLEEP="${SOAK_ALIGN_SLEEP_SECS:-5}"

# shellcheck disable=SC2086
go_rpc() { "$DCRCTL" $SOAK_GO_ARGS "$@"; }
# shellcheck disable=SC2086
rs_rpc() { "$DCRCTL" $SOAK_RUST_ARGS "$@"; }

check_once() {
  local ts
  ts="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

  # Wait briefly for both wallets to sit on the exact same tip block.
  local go_tip="" rs_tip="" attempt=0
  while [ "$attempt" -lt "$ALIGN_RETRIES" ]; do
    go_tip="$(go_rpc getbestblock | tr -d '\r')"
    rs_tip="$(rs_rpc getbestblock | tr -d '\r')"
    if [ "$go_tip" = "$rs_tip" ]; then
      break
    fi
    attempt=$((attempt + 1))
    sleep "$ALIGN_SLEEP"
  done

  if [ "$go_tip" != "$rs_tip" ]; then
    echo "[$ts] DIVERGENCE: bestblock mismatch after ${ALIGN_RETRIES} retries" >&2
    echo "  go:   $go_tip" >&2
    echo "  rust: $rs_tip" >&2
    return 1
  fi

  local tmp
  tmp="$(mktemp -d)"

  save_divergence() {
    local out_dir="${SOAK_OUT_DIR:-./soak-diff-${ts}}"
    mkdir -p "$out_dir"
    cp "$tmp"/* "$out_dir"/ 2>/dev/null || true
    echo "[$ts] Snapshots saved to $out_dir" >&2
    rm -rf "$tmp"
  }

  go_rpc listaccounts | python3 -m json.tool --sort-keys > "$tmp/go-accounts.json"
  rs_rpc listaccounts | python3 -m json.tool --sort-keys > "$tmp/rs-accounts.json"

  go_rpc getbalance | python3 -m json.tool --sort-keys > "$tmp/go-balance.json"
  rs_rpc getbalance | python3 -m json.tool --sort-keys > "$tmp/rs-balance.json"

  go_rpc listtransactions "*" 100 | python3 -m json.tool --sort-keys > "$tmp/go-txs.json"
  rs_rpc listtransactions "*" 100 | python3 -m json.tool --sort-keys > "$tmp/rs-txs.json"

  if ! diff -u "$tmp/go-accounts.json" "$tmp/rs-accounts.json" > "$tmp/accounts.diff"; then
    echo "[$ts] DIVERGENCE in listaccounts:" >&2
    cat "$tmp/accounts.diff" >&2
    save_divergence
    return 1
  fi
  if ! diff -u "$tmp/go-balance.json" "$tmp/rs-balance.json" > "$tmp/balance.diff"; then
    echo "[$ts] DIVERGENCE in getbalance:" >&2
    cat "$tmp/balance.diff" >&2
    save_divergence
    return 1
  fi
  if ! diff -u "$tmp/go-txs.json" "$tmp/rs-txs.json" > "$tmp/txs.diff"; then
    echo "[$ts] DIVERGENCE in listtransactions:" >&2
    cat "$tmp/txs.diff" >&2
    save_divergence
    return 1
  fi

  rm -rf "$tmp"
  echo "[$ts] OK tip=$(echo "$go_tip" | tr '\n' ' ')"
}

if [ "$ONCE" = "1" ]; then
  check_once
  exit 0
fi

while true; do
  check_once
  sleep "$INTERVAL"
done
