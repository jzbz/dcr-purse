#!/bin/sh
# Copyright (c) 2026 The dcr-purse developers
# Use of this source code is governed by an ISC license that can be found in
# the LICENSE file.
#
# Write dcrd's mempool verdict on every case of a case file:
#
#   tools/mempoolgen/run.sh <dcrd tree> <case file> <verdict file>
#
# <dcrd tree> is dcrd at either pinned revision: commit 46e9df48109a (the
# revision spec 23 names for dcroxide's ports) or release-v2.1.7 (commit
# e07b56553d6d, Go module v1.10.9, the D12 acceptance release): a git
# checkout, or the tree fetch.sh in this directory assembles from the Go
# module proxy.  verdicts_export_test.go runs as a test inside the tree's
# internal/mempool package, through `go test -overlay`; nothing is written
# into the tree.  Go may fetch the module's dependencies into GOMODCACHE.
#
# Frozen pairs:
#   - crates/purse-txauthor/tests/data/mempool_cases.txt and
#     mempool_verdicts.txt (commit 46e9df48109a; mempool_verdicts_reproduce)
#   - crates/purse-udb/tests/data/phase4_mempool_cases.txt and
#     phase4_mempool_verdicts_46e9df48.txt / phase4_mempool_verdicts_v2.1.7.txt
#
# The tree's revision is checked through the SHA-256 of the three
# internal/mempool files the harness is made of; MEMPOOLGEN_ANY_REVISION=1
# skips that check, to see what a revision move changes.

set -eu

if [ $# -ne 3 ]; then
	echo "usage: $0 <dcrd tree> <case file> <verdict file>" >&2
	exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
dcrd=$(cd "$1" && pwd)
case $2 in
/*) cases=$2 ;;
*) cases=$(pwd)/$2 ;;
esac
case $3 in
/*) out=$3 ;;
*) out=$(pwd)/$3 ;;
esac

pkg=$dcrd/internal/mempool
if [ ! -f "$pkg/mempool_test.go" ]; then
	echo "$0: no internal/mempool/mempool_test.go under $dcrd" >&2
	exit 1
fi
if [ ! -f "$cases" ]; then
	echo "$0: no case file $cases" >&2
	exit 1
fi

# sha256sum (GNU) or shasum (macOS) of one file.
sum() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | cut -d' ' -f1
	else
		shasum -a 256 "$1" | cut -d' ' -f1
	fi
}

s_mempool=$(sum "$pkg/mempool.go")
s_policy=$(sum "$pkg/policy.go")
s_test=$(sum "$pkg/mempool_test.go")

rev=""
if [ "$s_mempool" = "cd0b97a2036728c5e918ce8fb4870ccb8022ceb3e3b98078bcab1fbb43f22676" ] &&
	[ "$s_policy" = "102346ea76e203996e87dbb92ce8eb8ebb31ab4911fb650bcb41e6133397e6ac" ] &&
	[ "$s_test" = "e72c0efeaac827ef3f3956ca3206432f10c7799eab3fefb83f8b59d31d22119f" ]; then
	rev="commit 46e9df48109a"
elif [ "$s_mempool" = "4c718b5ec0bc821f9bbeac8ce1351f4b7fa6edf3e2e5da22210013ab2e6da786" ] &&
	[ "$s_policy" = "102346ea76e203996e87dbb92ce8eb8ebb31ab4911fb650bcb41e6133397e6ac" ] &&
	[ "$s_test" = "e72c0efeaac827ef3f3956ca3206432f10c7799eab3fefb83f8b59d31d22119f" ]; then
	rev="release-v2.1.7 (e07b56553d6d)"
elif [ "${MEMPOOLGEN_ANY_REVISION:-}" = 1 ]; then
	rev="${PURSE_MEMPOOL_REV:-unpinned revision}"
else
	echo "$0: internal/mempool files match neither 46e9df48109a nor release-v2.1.7" >&2
	echo "$0: (mempool.go=$s_mempool policy.go=$s_policy mempool_test.go=$s_test;" >&2
	echo "$0:  MEMPOOLGEN_ANY_REVISION=1 runs anyway)" >&2
	exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cat >"$tmp/overlay.json" <<EOF
{"Replace": {
  "$pkg/purse_verdicts_export_test.go": "$here/verdicts_export_test.go"
}}
EOF

cd "$dcrd"
PURSE_MEMPOOL_CASES=$cases PURSE_MEMPOOL_VERDICTS=$tmp/verdicts PURSE_MEMPOOL_REV=$rev go test \
	-count=1 -tags purse_export -overlay "$tmp/overlay.json" \
	-run '^TestPurseMempoolVerdicts$' ./internal/mempool
# A run that matched no test writes nothing.
if [ ! -s "$tmp/verdicts" ]; then
	echo "$0: the harness wrote no verdicts" >&2
	exit 1
fi
mv "$tmp/verdicts" "$out"
