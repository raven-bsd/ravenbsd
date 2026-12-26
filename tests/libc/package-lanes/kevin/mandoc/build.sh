#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-192 mandoc lane: build exactly one named package, mandoc, against the
# Raven sysroot and the shared world row, and require a genuine Raven target
# build, not a host-compiler run of the same makefile.
#
#   sh tests/libc/package-lanes/kevin/mandoc/build.sh
#
# Inputs:
#   K600_192_ARCH           target architecture (default x86_64)
#   K600_192_SYSROOT        sysroot directory (default build/<arch>/sysroot)
#   K600_192_PACKAGES       ravenbsd-packages directory (default: discovered upward)
#   K600_192_WORLD          world manifest (default libc/ravenlibc/world.toml)
#   K600_192_OUT            package build tree (default /tmp/opencode/k600-192/out)
#   K600_192_RESULTS        libc-world results directory (default /tmp/opencode/k600-192/results)
#   K600_192_DEP_RESULTS    zlib staging results (default <out>/../dep-results)
#   K600_192_PACK_TIMEOUT   sysroot build cap in seconds (default 600; measured 496.9)
#   K600_192_DEP_TIMEOUT    zlib staging cap in seconds (default 60; measured 3.3)
#   K600_192_BUILD_TIMEOUT  mandoc build cap in seconds (default 120; measured 4.3)
#   K600_192_SKIP_PACK      use the existing sysroot instead of rebuilding it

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

ARCH=${K600_192_ARCH:-x86_64}
SYSROOT=${K600_192_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_192_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-192: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_192_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_192_OUT:-/tmp/opencode/k600-192/out}
RESULTS=${K600_192_RESULTS:-/tmp/opencode/k600-192/results}
DEP_RESULTS=${K600_192_DEP_RESULTS:-$OUT/../dep-results}
PACK_TIMEOUT=${K600_192_PACK_TIMEOUT:-600}
DEP_TIMEOUT=${K600_192_DEP_TIMEOUT:-60}
BUILD_TIMEOUT=${K600_192_BUILD_TIMEOUT:-120}

[ -f "$WORLD" ] || {
    echo "K600-192: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/mandoc/package.toml" ] || {
    echo "K600-192: missing mandoc package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS" "$DEP_RESULTS"
cd "$root" || exit 2

if [ "${K600_192_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$OUT/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-192: libc-pack failed (exit $rc):" >&2
        tail -n 8 "$OUT/libc-pack.log" >&2
        exit "$rc"
    }
fi

# zlib is the row's staged dependency: ld(1) links libz for mandoc, man and
# demandoc. It is a prebuilt input for the acceptance invocation; this staging
# step runs only when its prefix is absent and selects no second package there.
if [ ! -d "$OUT/$ARCH/zlib/dest" ]; then
    zlib_log=$OUT/zlib-build.log
    timeout "$DEP_TIMEOUT" cargo run -q -p libc-world -- build zlib \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$DEP_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$DEP_RESULTS" --keep >"$zlib_log" 2>&1 || {
        rc=$?
        echo "K600-192: zlib staging failed (exit $rc):" >&2
        tail -n 10 "$zlib_log" >&2
        exit "$rc"
    }
fi

log=$OUT/mandoc-build.log
timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build mandoc \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-192: libc-world infrastructure error for mandoc (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi
if [ "$rc" -eq 124 ]; then
    echo "K600-192: mandoc build exceeded ${BUILD_TIMEOUT}s:" >&2
    tail -n 10 "$log" >&2
    exit 124
fi

result=$RESULTS/$ARCH/mandoc.json
[ -f "$result" ] || {
    echo "K600-192: mandoc produced no result JSON (harness exit $rc)" >&2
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
    echo "K600-192: mandoc is $status (failure ${failure_class:-none}: ${failure_detail:-none}; harness exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit 1
fi
if [ -n "$probes" ] || [ "$libc_patches" != "0" ]; then
    echo "K600-192: mandoc built with failed libc probe(s) '${probes}' and ${libc_patches} libc patch(es)" >&2
    exit 1
fi

# A makefile that resolves its compiler from the environment can still fall
# back to the host cc. The target binary carries the Raven loader and links the
# Raven libc; a host build carries the host loader, glibc and glibc-versioned
# undefined symbols. Require the target shape, not only the step exit codes.
binary=$OUT/$ARCH/mandoc/src/mandoc
undef=$RESULTS/$ARCH/undef/mandoc.undef
[ -f "$binary" ] || {
    echo "K600-192: mandoc build left no $binary" >&2
    exit 1
}
[ -f "$undef" ] || {
    echo "K600-192: mandoc build left no $undef" >&2
    exit 1
}
interpreter=$(readelf -l "$binary" | sed -n 's/.*interpreter: \(.*\)]/\1/p' | head -n 1)
needed=$(readelf -d "$binary" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ')
host_symbols=$(grep -c '@GLIBC_' "$undef" || true)
if [ "$interpreter" != "/usr/libexec/ld-elf.so.1" ] ||
   ! printf '%s' "$needed" | grep -q 'libc\.so\.1' ||
   [ "$host_symbols" != "0" ]; then
    echo "K600-192: mandoc is not a Raven target build: interpreter '${interpreter}', NEEDED '${needed}', ${host_symbols} glibc-versioned symbol(s)" >&2
    exit 1
fi

echo "K600-192: mandoc built (steps ${steps}; interpreter ${interpreter}; NEEDED ${needed}; ${host_symbols} glibc-versioned symbols; 0 failed libc probes)"
