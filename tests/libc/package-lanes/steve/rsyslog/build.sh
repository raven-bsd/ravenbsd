#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-167 rsyslog lane: build exactly one named package, rsyslog, against the
# Raven sysroot and the shared world row. Prebuilt dependency prefixes are inputs;
# this script never builds another package.
#
#   sh tests/libc/package-lanes/steve/rsyslog/build.sh
#
# Set RSYSLOG_SKIP_PACK=1 to reuse the current sysroot without repacking after a
# source-only mutation.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${RSYSLOG_ARCH:-x86_64}
sysroot=${RSYSLOG_SYSROOT:-$root/build/$arch/sysroot}
world=${RSYSLOG_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${RSYSLOG_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-167: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
out=${RSYSLOG_OUT:-/tmp/opencode/k600-167/out}
results=${RSYSLOG_RESULTS:-/tmp/opencode/k600-167/results}
deps=${RSYSLOG_DEPS_DIR:-/media/bo/Rustworx/work/k600-build}
build_timeout=${RSYSLOG_BUILD_TIMEOUT:-900}

test -f "$packages/rsyslog/package.toml" || {
    echo "K600-167: missing rsyslog package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-167: missing lane manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${RSYSLOG_SKIP_PACK:-0}" != "1" ]; then
    timeout "$build_timeout" cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-167: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
    timeout "$build_timeout" cargo xtask libc-link --arch "$arch" || {
        rc=$?
        echo "K600-167: libc-link failed (exit $rc)" >&2
        exit "$rc"
    }
fi

# The dependency prefixes are shared inputs built by the wave; the ticket does
# not rebuild them. A missing input is an infrastructure error, not a package
# result.
for need in curl e2fsprogs libestr libfastjson libgpg-error libgpg-error-libgcrypt openssl zlib; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-167: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

mkdir -p "$out" "$results"
log=$out/rsyslog-build.log
timeout "$build_timeout" cargo run -q -p libc-world -- build rsyslog \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-167: libc-world infrastructure error for rsyslog (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/rsyslog.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-167: rsyslog built"
    exit 0
fi
echo "K600-167: rsyslog $status (harness exit $rc)" >&2
exit 1
