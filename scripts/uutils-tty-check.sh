#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K702: the 0.1.0-ufs image stages the first-party grep and the uutils slice. The
# profile keeps CLICOLOR=1 on a colour terminal and CLICOLOR=0 when colour is
# disabled. The selected uutils `ls` must colour its help on the terminal in the
# first case and stay plain in the second, `ls --color=always` must keep its
# colour, and `grep --color=always root /etc/passwd` must emit the root row with
# an ANSI SGR span under an allocated PTY.

set -eu

ROOT=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$ROOT"

OUT=${K702_TTY_OUT:-build/uutils-tty}
rm -rf "$OUT"
mkdir -p "$OUT"

# K702-R01: every utility the uutils builder produces is staged by the profile,
# except the two first-party overrides, and the first-party grep has its static
# profile row. The generated table is the build list; the profile fragments are
# the stage list.
selected=$(sed -n 's/^    ("\([^"]*\)", "[^"]*"),$/\1/p' xtask/src/uutils.rs)
staged=$(sed -n 's#^src = "build/{arch}/uutils/\([^"]*\)"$#\1#p' \
    profiles/shell.d/72-uutils.toml profiles/0.1.0-ufs.d/50-uutils-inventory.toml | sort -u)
[ -n "$selected" ] || { echo "uutils-tty: FAILED: the uutils build list is empty" >&2; exit 1; }
[ -n "$staged" ] || { echo "uutils-tty: FAILED: the uutils profile list is empty" >&2; exit 1; }
expected=0
for name in $selected; do
    case "$name" in
        sleep|date) continue ;;
    esac
    expected=$((expected + 1))
    if ! printf '%s\n' "$staged" | LC_ALL=C grep -qx "$name"; then
        echo "uutils-tty: FAILED: uutils $name is built but not staged" >&2
        exit 1
    fi
done
actual=$(printf '%s\n' "$staged" | wc -l | tr -d ' ')
if [ "$actual" -ne "$expected" ]; then
    echo "uutils-tty: FAILED: staged uutils=$actual, build list=$expected" >&2
    exit 1
fi
if ! LC_ALL=C grep -qx 'package = "raven-grep"' profiles/0.1.0-ufs.d/51-grep.toml; then
    echo "uutils-tty: FAILED: the first-party grep package is not staged" >&2
    exit 1
fi
if ! LC_ALL=C grep -qx 'path = "/usr/bin/grep"' profiles/0.1.0-ufs.d/51-grep.toml; then
    echo "uutils-tty: FAILED: /usr/bin/grep is not in the profile list" >&2
    exit 1
fi
echo "uutils-tty: inventory uutils-staged=$actual grep=present"

timeout 120 cargo build --quiet --manifest-path userland/uutils/Cargo.toml -p uu_ls
LS="$ROOT/userland/uutils/target/debug/ls"
RUN="$ROOT/tests/fixtures/uutils-tty/pty_run.py"
esc=$(printf '\033')

if ! timeout 300 env CARGO_TARGET_DIR="$ROOT/build/uutils-tty-grep-target" \
    cargo build --quiet --manifest-path tests/fixtures/uutils-tty/grep_probe/Cargo.toml \
    2>"$OUT/grep-probe-build.log"; then
    cat "$OUT/grep-probe-build.log" >&2
    echo "uutils-tty: FAILED: the grep host probe did not build" >&2
    exit 1
fi
GREP="$ROOT/build/uutils-tty-grep-target/debug/grep_probe"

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

TERM=xterm-256color CLICOLOR=1 run grep-color "$GREP" --color=always root /etc/passwd
[ -s "$OUT/grep-color.raw" ] || fail "grep --color=always produced no output"
LC_ALL=C grep -q 'root' "$OUT/grep-color.raw" ||
    fail "grep --color=always did not print the root row"
LC_ALL=C grep -q ':x:0:0:' "$OUT/grep-color.raw" ||
    fail "grep --color=always lost the root passwd row"
LC_ALL=C grep -q "$esc\[" "$OUT/grep-color.raw" ||
    fail "grep --color=always has no ANSI sequence"

TERM=dumb CLICOLOR=0 run grep-always-policy "$GREP" --color=always root /etc/passwd
LC_ALL=C grep -q "$esc\[" "$OUT/grep-always-policy.raw" ||
    fail "grep --color=always was suppressed by TERM=dumb/CLICOLOR=0"

TERM=xterm-256color CLICOLOR=1 run grep-plain "$GREP" --color=never root /etc/passwd
if LC_ALL=C grep -q "$esc\[" "$OUT/grep-plain.raw"; then
    fail "grep --color=never emitted an ANSI sequence"
fi

echo "uutils-tty: PASSED"
