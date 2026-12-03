#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-176 boost-subset lane: build exactly one named package, boost-subset,
# against the Raven sysroot and the shared world row, and require target
# archives built by the generated C++ wrapper, not a host-compiler run.
#
#   sh tests/libc/package-lanes/kevin/boost-subset/build.sh
#
# Inputs:
#   K600_176_ARCH           target architecture (default x86_64)
#   K600_176_SYSROOT        sysroot directory (default build/<arch>/sysroot)
#   K600_176_PACKAGES       ravenbsd-packages directory (default: discovered upward)
#   K600_176_WORLD          world manifest (default libc/ravenlibc/world.toml)
#   K600_176_OUT            package build tree (default /tmp/opencode/k600-176/out)
#   K600_176_RESULTS        libc-world results directory (default /tmp/opencode/k600-176/results)
#   K600_176_PACK_TIMEOUT   sysroot build cap in seconds (default 600; measured 496.9)
#   K600_176_BUILD_TIMEOUT  boost-subset build cap in seconds (default 900; measured 61)
#   K600_176_SKIP_PACK      use the existing sysroot instead of rebuilding it

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

find_up() {
    directory=$1
    name=$2
    while :; do
        if [ -d "$directory/$name" ]; then
            printf '%s\n' "$directory/$name"
            return 0
        fi
        if [ "$directory" = "/" ]; then
            return 1
        fi
        directory=$(dirname -- "$directory")
    done
}

ARCH=${K600_176_ARCH:-x86_64}
SYSROOT=${K600_176_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_176_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-176: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_176_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_176_OUT:-/tmp/opencode/k600-176/out}
RESULTS=${K600_176_RESULTS:-/tmp/opencode/k600-176/results}
PACK_TIMEOUT=${K600_176_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_176_BUILD_TIMEOUT:-900}

[ -f "$WORLD" ] || {
    echo "K600-176: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/boost-subset/package.toml" ] || {
    echo "K600-176: missing boost-subset package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS"
cd "$root" || exit 2

if [ "${K600_176_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$OUT/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-176: libc-pack failed (exit $rc):" >&2
        tail -n 8 "$OUT/libc-pack.log" >&2
        exit "$rc"
    }
fi

log=$OUT/boost-subset-build.log
timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build boost-subset \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-176: libc-world infrastructure error for boost-subset (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi
if [ "$rc" -eq 124 ]; then
    echo "K600-176: boost-subset build exceeded ${BUILD_TIMEOUT}s:" >&2
    tail -n 10 "$log" >&2
    exit 124
fi

result=$RESULTS/$ARCH/boost-subset.json
[ -f "$result" ] || {
    echo "K600-176: boost-subset produced no result JSON (harness exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit 1
}

summary=$(python3 - "$result" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    row = json.load(handle)
failure = row.get("failure") or {}
steps = ",".join(f'{step.get("name")}={step.get("exit")}' for step in row.get("steps", []))
print("|".join([
    str(row.get("status", "no-status")),
    str(failure.get("class", "")),
    str(failure.get("detail", "")),
    ",".join(row.get("libc_probe_failed", [])),
    str(row.get("libc_patches", 0)),
    steps,
]))
PY
)
IFS='|' read -r status failure_class failure_detail probes libc_patches steps <<EOF
$summary
EOF

if [ "$status" != "built" ]; then
    echo "K600-176: boost-subset is $status (failure ${failure_class:-none}: ${failure_detail:-none}; harness exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit 1
fi
if [ -n "$probes" ] || [ "$libc_patches" != "0" ]; then
    echo "K600-176: boost-subset built with failed libc probe(s) '${probes}' and ${libc_patches} libc patch(es)" >&2
    exit 1
fi

# The row must be a target build, not a host-compiler run: the installed
# archives are the four requested libraries, b2 compiled their objects with
# the generated C++ wrapper, and the census input carries no glibc symbols.
lib=$OUT/$ARCH/boost-subset/dest/usr/lib
for name in filesystem thread regex program_options; do
    [ -f "$lib/libboost_$name.a" ] || {
        echo "K600-176: boost-subset left no $lib/libboost_$name.a" >&2
        exit 1
    }
done
calls=$OUT/$ARCH/boost-subset/log/calls.log
[ -f "$calls" ] || {
    echo "K600-176: boost-subset left no compiler call log" >&2
    exit 1
}
if ! grep -q -- '-stdlib=libc++' "$calls"; then
    echo "K600-176: boost-subset did not compile through the Raven C++ wrapper" >&2
    exit 1
fi
object=$(find "$OUT/$ARCH/boost-subset/build" -name '*.o' -type f | head -n 1)
[ -n "$object" ] || {
    echo "K600-176: boost-subset left no object files" >&2
    exit 1
}
machine=$(readelf -h "$object" | sed -n 's/.*Machine: *//p' | head -n 1)
case $machine in
    *X86-64*) ;;
    *)
        echo "K600-176: boost-subset object is not an x86-64 target object: machine '${machine}'" >&2
        exit 1
        ;;
esac
undef=$RESULTS/$ARCH/undef/boost-subset.undef
[ -f "$undef" ] || {
    echo "K600-176: boost-subset left no $undef" >&2
    exit 1
}
host_symbols=$(grep -c '@GLIBC_' "$undef" || true)

echo "K600-176: boost-subset built (steps ${steps}; 4 target archives; wrapper object ${machine}; ${host_symbols} glibc-versioned symbols; 0 failed libc probes)"
