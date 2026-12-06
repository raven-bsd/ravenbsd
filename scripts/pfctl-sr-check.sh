#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K703 acceptance: `pfctl -sr` prints the active filter ruleset in load order,
# and the state/info views fail closed until the pf ABI exposes them.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"
TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
cargo build -q -p raven-pfctl
bin="$TARGET_DIR/debug/raven-pfctl"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/pfctl-sr.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

rules() {
	name=$1
	source=$2
	golden=$3
	"$bin" -sr -f "$source" >"$tmp/$name.out" 2>"$tmp/$name.err"
	diff -u "$golden" "$tmp/$name.out"
}

rules fixture tests/fixtures/pfctl/pf.conf tests/fixtures/pfctl/pf.rules.stdout
rules demo profiles/0.1.0-ufs.d/pf.conf tests/fixtures/pfctl/0.1.0-ufs.rules.stdout

if "$bin" -ss >"$tmp/states.out" 2>"$tmp/states.err"; then
	echo "pfctl -ss must fail without the state ABI" >&2
	exit 1
fi
if [ -s "$tmp/states.out" ]; then
	echo "pfctl -ss must not fabricate state output" >&2
	exit 1
fi
grep -q "states requires the pf state ABI" "$tmp/states.err" || {
	echo "pfctl -ss: missing state-ABI diagnostic" >&2
	exit 1
}

if "$bin" -si >"$tmp/info.out" 2>"$tmp/info.err"; then
	echo "pfctl -si must fail without the status ABI" >&2
	exit 1
fi
if [ -s "$tmp/info.out" ]; then
	echo "pfctl -si must not fabricate status output" >&2
	exit 1
fi
grep -q "info requires the pf status ABI" "$tmp/info.err" || {
	echo "pfctl -si: missing status-ABI diagnostic" >&2
	exit 1
}

echo "pfctl -sr: PASSED"
