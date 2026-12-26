#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K702-GREP-STAGE: assert the static /usr/bin/grep staging of the 0.1.0-ufs image.
#
# libc `posix_spawn` refuses an interpreter image through `spawn_image_with_fdmap`,
# so a dynamic /usr/bin/grep would be reported as "command not found" by the shell. The
# profile fragment stages the package, `STATIC_SHELL_PACKAGES` forces the static
# link, and this check fails when either half is removed.
#
# Usage:
#   sh scripts/grep-stage-check.sh [--image PATH]
#
# With --image the script also lists a built initfs and requires /usr/bin/grep in it.
# Exit 0 only when every assertion passes.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
image=

PASS=0
FAIL=0

usage() {
    cat <<'EOF'
usage: sh scripts/grep-stage-check.sh [--image PATH]
EOF
}

die() {
    echo "grep-stage-check: $*" >&2
    exit 2
}

ok() {
    PASS=$((PASS + 1))
    echo "ok: $*"
}

bad() {
    FAIL=$((FAIL + 1))
    echo "FAIL: $*"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --image)
            [ $# -ge 2 ] || die "--image needs a value"
            image=$2
            shift 2
            ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown argument $1" ;;
    esac
done

command -v cargo >/dev/null 2>&1 || die "cargo is required"
command -v readelf >/dev/null 2>&1 || die "readelf is required"

# True only when one [[initfs.programs]] block carries both the exact package and
# the exact target, so a misplaced mapping cannot satisfy two separate greps.
block_stages() {
    awk -v want_package="$2" -v want_path="$3" '
        function flush() {
            if (package && path) found = 1
            package = 0
            path = 0
        }
        /^\[\[/ { flush() }
        index($0, "package = \"" want_package "\"") > 0 { package = 1 }
        index($0, "path = \"" want_path "\"") > 0 { path = 1 }
        END { flush(); exit(found ? 0 : 1) }
    ' "$1"
}

# The entries of STATIC_SHELL_PACKAGES, one per line.
static_packages() {
    awk '
        /^const STATIC_SHELL_PACKAGES/ { inside = 1; next }
        inside && /^\];/ { exit }
        inside { print }
    ' "$root/xtask/src/initfs.rs"
}

fragment=profiles/0.1.0-ufs.d/51-grep.toml
binary=target/x86_64-unknown-none/debug/raven-grep

if [ ! -f "$root/$fragment" ]; then
    bad "$fragment is missing"
elif block_stages "$root/$fragment" raven-grep /usr/bin/grep; then
    ok "$fragment stages raven-grep -> /usr/bin/grep"
else
    bad "$fragment does not stage raven-grep -> /usr/bin/grep"
fi

if ! grep -Fq 'const STATIC_SHELL_PACKAGES' "$root/xtask/src/initfs.rs"; then
    bad "xtask/src/initfs.rs has no STATIC_SHELL_PACKAGES list"
elif static_packages | grep -Eq '^[[:space:]]*"raven-grep",[[:space:]]*$'; then
    ok "STATIC_SHELL_PACKAGES lists raven-grep"
else
    bad "STATIC_SHELL_PACKAGES does not list raven-grep"
fi

if cargo build -p raven-grep --target x86_64-unknown-none; then
    if [ ! -f "$root/$binary" ]; then
        bad "the target build produced no $binary"
    elif readelf -l "$root/$binary" 2>/dev/null | grep -q 'Requesting program interpreter'; then
        bad "$binary requests a program interpreter"
    else
        ok "$binary is a static target build"
    fi
else
    bad "cargo build -p raven-grep --target x86_64-unknown-none failed"
fi

if [ -n "$image" ]; then
    if [ ! -f "$image" ]; then
        bad "image $image is missing"
    else
        list=$(cargo run -q -p raven-initfs --features std --example lsinitfs -- "$image")
        if printf '%s\n' "$list" | awk '$1 == "/usr/bin/grep" { found = 1 } END { exit !found }'; then
            ok "$image contains /usr/bin/grep"
        else
            bad "$image does not contain /usr/bin/grep"
        fi
    fi
fi

echo "grep-stage-check: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
