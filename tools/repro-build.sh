#!/usr/bin/env bash
# Copyright (c) 2026 The dcr-purse developers
# Use of this source code is governed by an ISC license that can be found in
# the LICENSE file.
#
# Deterministic Tier 1 (x86_64-unknown-linux-gnu) release archive builder
# (dcroxide ADR-0014 §4). Remaps host checkout, cargo registry, and rustc
# sysroot paths, enforces pure-Rust build scripts (no C compiler), and creates
# a reproducible .tar.gz archive with fixed timestamps, numeric root owners,
# and sorted entries.
#
# Usage:
#   tools/repro-build.sh <version-tag> <out-dir>
#
# Example:
#   tools/repro-build.sh v0.1.0 /tmp/dcr-purse-dist

set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <version-tag> <out-dir>" >&2
  exit 2
fi

TAG="$1"
OUT_DIR="$2"
TARGET="x86_64-unknown-linux-gnu"

if [[ ! "$TAG" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || [[ "$TAG" == *".."* ]]; then
  echo "repro-build: invalid version tag '${TAG}'" >&2
  exit 2
fi

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTC_SYSROOT="$(rustc --print sysroot)"

# Deterministic archive timestamp: use SOURCE_DATE_EPOCH if set, otherwise the
# HEAD commit timestamp.
if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
  SOURCE_DATE_EPOCH="$(git -C "$REPO_ROOT" log -1 --format=%ct HEAD)"
fi
export SOURCE_DATE_EPOCH
export PURSE_RELEASE_BUILD="${PURSE_RELEASE_BUILD:-1}"

# Pure-Rust rule: no crate build script may invoke a C/C++ compiler.
# rustc links the final Linux executable through the system linker driver, so
# we leave CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER untouched while blocking
# CC/CXX for build scripts.
export CC=/bin/false
export CXX=/bin/false
export TZ=UTC
export LC_ALL=C

# Remap every host-specific path out of .rodata and debug line tables.
REMAP_FLAGS=(
  "--remap-path-prefix=${REPO_ROOT}=/dcr-purse"
  "--remap-path-prefix=${CARGO_HOME_DIR}=/cargo"
  "--remap-path-prefix=${RUSTC_SYSROOT}=/rustc"
  "-C" "link-arg=-Wl,--build-id=none"
)
export RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }${REMAP_FLAGS[*]}"

mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

echo "repro-build: tag=${TAG} target=${TARGET} epoch=${SOURCE_DATE_EPOCH}"
(
  cd "$REPO_ROOT"
  cargo build --profile dist --locked --target "$TARGET" \
    -p dcr-purse \
    -p purse-tools
)

TARGET_DIR="$(cargo metadata --manifest-path "$REPO_ROOT/Cargo.toml" --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
DIST_BIN_DIR="${TARGET_DIR}/${TARGET}/dist"

STAGE_NAME="dcr-purse-${TAG}-${TARGET}"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

PKG_DIR="${STAGE_DIR}/${STAGE_NAME}"
mkdir -p "$PKG_DIR"

for bin in dcr-purse purse-backup treasurykey repaircfilters; do
  cp "${DIST_BIN_DIR}/${bin}" "${PKG_DIR}/${bin}"
  chmod 0755 "${PKG_DIR}/${bin}"
done

for doc in LICENSE README.md SECURITY.md sample-dcr-purse.conf; do
  cp "${REPO_ROOT}/${doc}" "${PKG_DIR}/${doc}"
  chmod 0644 "${PKG_DIR}/${doc}"
done

ARCHIVE="${OUT_DIR}/${STAGE_NAME}.tar.gz"
tar \
  --sort=name \
  --mtime="@${SOURCE_DATE_EPOCH}" \
  --owner=0 \
  --group=0 \
  --numeric-owner \
  -C "$STAGE_DIR" \
  -cf - "$STAGE_NAME" \
  | gzip -n -9 > "$ARCHIVE"

sha256sum "$ARCHIVE"
