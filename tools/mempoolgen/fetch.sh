#!/bin/sh
# Copyright (c) 2026 The dcr-purse developers
# Use of this source code is governed by an ISC license that can be found in
# the LICENSE file.
#
# Assemble a dcrd source tree at one of the revisions run.sh is pinned to
# from the Go module proxy, into a new directory:
#
#   tools/mempoolgen/fetch.sh [--rev 46e9df48109a|release-v2.1.7] <new directory>
#
# Without --rev, the revision is 46e9df48109a (the dcrd master pin).
#
# For 46e9df48109a, dcrd's root module replaces each of its nested modules
# (wire, txscript, blockchain/stake, ...) with the directory of the same
# commit, but a module zip leaves nested modules out, so a copy of the root
# module alone does not build.  This script downloads the root module and
# each module its go.mod replaces, every one at that commit, checks each
# zip's hash against the table below (go mod download also checks it against
# the checksum database), and copies each into the directory the replace
# directive names.  The tree's own `limits` replace names a directory that
# holds no module at this commit and is used by nothing, so it is left out.
#
# For release-v2.1.7 (commit e07b56553d6d, Go module version v1.10.9, the D12
# acceptance release), the root go.mod requires released nested modules with
# no local replace directives, so the root module zip builds on its own.
# A git checkout of dcrd at either revision serves run.sh as well.
#
# The 46e9df48109a table names exact versions rather than the commit because
# the proxy does not resolve every nested module by commit hash; each version
# is the pseudo-version of commit 46e9df48109a in that module.
#
# Nothing is written outside <new directory> except what `go mod download`
# writes into GOMODCACHE; point GOMODCACHE elsewhere to keep the default
# module cache untouched, and put a file:// copy of a module cache's
# download directory first in GOPROXY to fetch nothing that is already there.

set -eu

rev=46e9df48109a
if [ $# -eq 3 ] && [ "$1" = "--rev" ]; then
	rev=$2
	shift 2
fi
if [ $# -ne 1 ]; then
	echo "usage: $0 [--rev 46e9df48109a|release-v2.1.7] <new directory>" >&2
	exit 2
fi
case "$rev" in
46e9df48109a|release-v2.1.7) ;;
*)
	echo "$0: unsupported revision $rev (want 46e9df48109a or release-v2.1.7)" >&2
	exit 2
	;;
esac
if [ -e "$1" ]; then
	echo "$0: $1 already exists" >&2
	exit 1
fi
mkdir -p "$1"
dest=$(cd "$1" && pwd)

# The working directory is outside any module, so `go mod download` takes
# module@version arguments and reads no go.mod of its own.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

# module, version, zip hash, directory in the tree.
case "$rev" in
46e9df48109a)
	cat >"$tmp/modules" <<'MODULES'
github.com/decred/dcrd v1.2.1-0.20261106175134-46e9df48109a h1:PKTOuEwyq5Bl4TJaZoVF7Ea8MMEslROB02TGxF1XAHM= .
github.com/decred/dcrd/addrmgr/v4 v4.0.0-20261106175134-46e9df48109a h1:M1PDvUogZqdEjDOfuU20vGKloKW1XuUC1DUehxKMAc0= addrmgr
github.com/decred/dcrd/bech32 v1.1.5-0.20261106175134-46e9df48109a h1:24Canh1OQeL6FhiC9chbp5ln46UV6X2x6bWsNaFQcxg= bech32
github.com/decred/dcrd/blockchain/stake/v5 v5.0.4-0.20261106175134-46e9df48109a h1:oF/9zWn57nqbIyrTmAtZmEjIIjZfVJ4YWRtA6VvOijU= blockchain/stake
github.com/decred/dcrd/blockchain/standalone/v2 v2.3.1-0.20261106175134-46e9df48109a h1:qzDQZEEMoahmECwT/93tjUEWVT+NQwk+bN5mL4L58H0= blockchain/standalone
github.com/decred/dcrd/blockchain/v5 v5.1.2-0.20261106175134-46e9df48109a h1:ArPREjs7ODhep8OX5IGiH/RaAwNezS4xz1KmzPcZRdo= blockchain
github.com/decred/dcrd/certgen v1.2.1-0.20261106175134-46e9df48109a h1:11S4HcA2739Vfufv9YcsHc/bnFh9ZrShESHRQK4Kgf4= certgen
github.com/decred/dcrd/chaincfg/chainhash v1.0.6-0.20261106175134-46e9df48109a h1:elaTNx6KjBynRPYtNKGbYXZ3dXiT4NQOSj642hrmXxo= chaincfg/chainhash
github.com/decred/dcrd/chaincfg/v3 v3.3.1-0.20261106175134-46e9df48109a h1:JxRS7OEO1WB+mAJ1Z/vdPpNcZD1wZ92Um7rkRW4JKzc= chaincfg
github.com/decred/dcrd/container/apbf v1.0.2-0.20261106175134-46e9df48109a h1:iWvXvelpOSzuxWq2grZZQEfR+a7q+trHl0s9QKkf64o= container/apbf
github.com/decred/dcrd/container/lru v1.0.1-0.20261106175134-46e9df48109a h1:IfzYvn+2pxx/QmZhQwGLiUJVBHCxLAIv8yhlCl4L1T8= container/lru
github.com/decred/dcrd/crypto/blake256 v1.1.1-0.20261106175134-46e9df48109a h1:ACV29xOVF53K8oo4ZW8vW0VAE3e172gpF1gOb433xmU= crypto/blake256
github.com/decred/dcrd/crypto/rand v1.0.2-0.20261106175134-46e9df48109a h1:btcl2rg4aXwq7BQo/TzPGgpaVUJMQKwaeQfRrTJ6Bvs= crypto/rand
github.com/decred/dcrd/crypto/ripemd160 v1.0.3-0.20261106175134-46e9df48109a h1:v7gtxXEk5F0DGafeA2SaWiv6mFBgx8bubWObZn1dy4c= crypto/ripemd160
github.com/decred/dcrd/database/v3 v3.0.4-0.20261106175134-46e9df48109a h1:mYuzHTkMvFIWokcso1kojqq3XZCTW0WK6MLCn8nF1xo= database
github.com/decred/dcrd/dcrec v1.0.2-0.20261106175134-46e9df48109a h1:MEdQOm9FdzN/vLoorwrxbdBbqnWpGRl9rBaESezHmnU= dcrec
github.com/decred/dcrd/dcrec/secp256k1/v4 v4.4.2-0.20261106175134-46e9df48109a h1:AZUcrr2qJykn9gHHy5a/QYzk0Z/7LO924ebGYLOVVqE= dcrec/secp256k1
github.com/decred/dcrd/dcrjson/v4 v4.2.1-0.20261106175134-46e9df48109a h1:Wmgtf6u/FGry8jssjvIdWC33QMRzHCiOWEU5Ot6elcM= dcrjson
github.com/decred/dcrd/dcrutil/v4 v4.0.4-0.20261106175134-46e9df48109a h1:Uu5zrxoyZoaLk5R+mqf86EACelKJkow+Tk0LzrjI1k8= dcrutil
github.com/decred/dcrd/gcs/v4 v4.1.2-0.20261106175134-46e9df48109a h1:nBlx67gKieTfTVUbWXph/yjuqT3HhegzdeQssojVclU= gcs
github.com/decred/dcrd/hdkeychain/v3 v3.1.4-0.20261106175134-46e9df48109a h1:ZwZc3Dd5feDSu+FP9W8z29bB41BEgPeNTs2VgC2vnDI= hdkeychain
github.com/decred/dcrd/math/uint256 v1.0.3-0.20261106175134-46e9df48109a h1:4fmWKBvohkqBpHVkvfdy5/RcuVU9Y3i5gYymIuaIFOY= math/uint256
github.com/decred/dcrd/mixing v0.7.6-0.20261106175134-46e9df48109a h1:aWM2mvSya0INoXSJzmxPATbeBWKX0q9/4mLhp8KbXdw= mixing
github.com/decred/dcrd/peer/v4 v4.0.0-20261106175134-46e9df48109a h1:8kJF8WY7vMrj2lo+nacqdUIVVt3oKpsglMJhpd+cBfg= peer
github.com/decred/dcrd/rpc/jsonrpc/types/v5 v5.0.0-20261106175134-46e9df48109a h1:Bot1uJkyCJGwV2ZcjoUcj2YBtpjxEsDvoIbd/2lGpZI= rpc/jsonrpc/types
github.com/decred/dcrd/rpcclient/v9 v9.0.0-20261106175134-46e9df48109a h1:wdDkwMntzLD83OIq+Ndfk/Z8HOlkPwgrMIRMUxnq6Q4= rpcclient
github.com/decred/dcrd/txscript/v4 v4.1.3-0.20261106175134-46e9df48109a h1:9pegUcEwpV1cO1bk5f2Wqu+1VGqehWN1mKExuSVxZ4I= txscript
github.com/decred/dcrd/wire v1.8.1-0.20261106175134-46e9df48109a h1:Wbqt2pV8mZ0svZ3sWRRd58rp8d7x0Q8hnO6FK5iYeVw= wire
MODULES
	;;
release-v2.1.7)
	cat >"$tmp/modules" <<'MODULES'
github.com/decred/dcrd v1.10.9 h1:NnmBxAvXwzuzP6JGYDSNu1TBMIoLPp0YdVixfm9gLHs= .
MODULES
	;;
esac

# field <name>: one string field of the last `go mod download -json`.
field() {
	sed -n "s/^	\"$1\": \"\(.*\)\",\{0,1\}\$/\1/p" "$tmp/dl.json"
}

while read -r mod version sum sub; do
	if ! go mod download -json "$mod@$version" >"$tmp/dl.json" </dev/null; then
		cat "$tmp/dl.json" >&2
		exit 1
	fi
	if [ "$(field Sum)" != "$sum" ]; then
		echo "$0: $mod@$version has hash $(field Sum), want $sum" >&2
		exit 1
	fi
	mkdir -p "$dest/$sub"
	cp -R "$(field Dir)/." "$dest/$sub"
	chmod -R u+w "$dest/$sub"
done <"$tmp/modules"

# Every replace directive of the root go.mod but `limits` has its module.
sed -n 's/^	\(github\.com\/decred\/dcrd\/[^ ]*\) => \.\/[^ ]*$/\1/p' \
	"$dest/go.mod" >"$tmp/replaced"
while read -r mod; do
	[ "$mod" = github.com/decred/dcrd/limits ] && continue
	if ! grep -q "^$mod " "$tmp/modules"; then
		echo "$0: go.mod replaces $mod, which the table lacks" >&2
		exit 1
	fi
done <"$tmp/replaced"

cp "$tmp/modules" "$dest/.mempoolgen-modules"
echo "$0: $(wc -l <"$dest/.mempoolgen-modules") modules at $rev in $dest"
