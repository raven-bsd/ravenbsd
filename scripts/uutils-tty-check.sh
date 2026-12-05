#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K702: the 0.1.0-ufs profile keeps CLICOLOR=1 on a colour terminal and
# CLICOLOR=0 when colour is disabled. The selected uutils `ls` must colour its
# help on the terminal in the first case, stay plain in the second, and keep the
# `--color=always` listing colour independent of the terminal state.

set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"

OUT=${K702_TTY_OUT:-build/uutils-tty}
rm -rf "$OUT"
mkdir -p "$OUT"

timeout 120 cargo build --quiet --manifest-path userland/uutils/Cargo.toml -p uu_ls
LS="$ROOT/userland/uutils/target/debug/ls"
RUN="$ROOT/tests/fixtures/uutils-tty/pty_run.py"
esc=$(printf '\033')

fail() {
    echo "uutils-tty: FAILED: $*" >&2
    exit 1
}

run() {
    name=$1
    shift
    python3 "$RUN" "$OUT/$name.raw" "$@"
}

TERM=xterm-256color CLICOLOR=1 run help-color "$LS" --help
[ -s "$OUT/help-color.raw" ] || fail "ls --help produced no output"
LC_ALL=C grep -q "$esc\[" "$OUT/help-color.raw" ||
    fail "ls --help has no ANSI sequence with CLICOLOR=1 on a terminal"

TERM=xterm-256color CLICOLOR=0 run help-plain "$LS" --help
[ -s "$OUT/help-plain.raw" ] || fail "ls --help produced no output with CLICOLOR=0"
if LC_ALL=C grep -q "$esc\[" "$OUT/help-plain.raw"; then
    fail "ls --help kept ANSI sequences with CLICOLOR=0"
fi

TERM=xterm-256color CLICOLOR=1 run color-always "$LS" --color=always \
    tests/fixtures/uutils-tty/tree
LC_ALL=C grep -q "$esc\[" "$OUT/color-always.raw" ||
    fail "ls --color=always lost its ANSI sequence"

echo "uutils-tty: PASSED"
