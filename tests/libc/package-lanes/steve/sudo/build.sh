#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-168 sudo lane: build exactly one named package, sudo, against the Raven
# sysroot and the shared world row, and require a clean `built` row (no failed
# libc probe). Run it directly for the red/green/mutation phases:
#
#   sh tests/libc/package-lanes/steve/sudo/build.sh
#
# Set SUDO_SKIP_PACK=1 to use the current sysroot without repacking.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${SUDO_ARCH:-x86_64}
sysroot=${SUDO_SYSROOT:-$root/build/$arch/sysroot}
world=${SUDO_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${SUDO_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-168: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
out=${SUDO_OUT:-/tmp/opencode/k600-168/out}
results=${SUDO_RESULTS:-/tmp/opencode/k600-168/results}
build_timeout=${SUDO_BUILD_TIMEOUT:-900}

test -f "$packages/sudo/package.toml" || {
    echo "K600-168: missing sudo package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-168: missing lane manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${SUDO_SKIP_PACK:-0}" != "1" ]; then
    timeout "$build_timeout" cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-168: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
fi

mkdir -p "$out" "$results"
log=$out/sudo-build.log
if timeout "$build_timeout" cargo run -q -p libc-world -- build sudo \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1; then
    rc=0
else
    rc=$?
fi
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-168: libc-world infrastructure error for sudo (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/sudo.json
test -f "$result" || {
    echo "K600-168: sudo produced no result JSON (harness exit $rc)" >&2
    exit 1
}

summary=$(python3 - "$result" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    row = json.load(handle)
probes = ",".join(row.get("libc_probe_failed", []))
print(f'{row.get("status", "no-status")}|{probes}')
PY
)
status=${summary%%|*}
probes=${summary#*|}

if [ "$status" = "built" ] && [ -z "$probes" ]; then
    echo "K600-168: sudo built"
    exit 0
fi
echo "K600-168: sudo $status with failed probe(s) ${probes:-none} (harness exit $rc)" >&2
exit 1
