#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-191 lmbench lane: build exactly one named package, lmbench, against the
# Raven sysroot and the shared world row, and require a genuine Raven target
# build of the benchmark binaries.
#
#   sh tests/libc/package-lanes/kevin/lmbench/build.sh
#
# Inputs:
#   K600_191_ARCH           target architecture (default x86_64)
#   K600_191_SYSROOT        sysroot directory (default build/<arch>/sysroot)
#   K600_191_PACKAGES       ravenbsd-packages directory (default: discovered upward)
#   K600_191_WORLD          world manifest (default libc/ravenlibc/world.toml)
#   K600_191_OUT            package build tree (default /tmp/opencode/k600-191/out)
#   K600_191_RESULTS        libc-world results directory (default /tmp/opencode/k600-191/results)
#   K600_191_PACK_TIMEOUT   sysroot build cap in seconds (default 600; measured 496.9)
#   K600_191_BUILD_TIMEOUT  lmbench build cap in seconds (default 120; measured 8.2)
#   K600_191_SKIP_PACK      use the existing sysroot instead of rebuilding it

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

ARCH=${K600_191_ARCH:-x86_64}
SYSROOT=${K600_191_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_191_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K600-191: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_191_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_191_OUT:-/tmp/opencode/k600-191/out}
RESULTS=${K600_191_RESULTS:-/tmp/opencode/k600-191/results}
PACK_TIMEOUT=${K600_191_PACK_TIMEOUT:-600}
BUILD_TIMEOUT=${K600_191_BUILD_TIMEOUT:-120}

[ -f "$WORLD" ] || {
    echo "K600-191: missing world manifest $WORLD" >&2
    exit 2
}
[ -f "$PACKAGES_DIR/lmbench/package.toml" ] || {
    echo "K600-191: missing lmbench package input under $PACKAGES_DIR" >&2
    exit 2
}

mkdir -p "$OUT" "$RESULTS"
cd "$root" || exit 2

if [ "${K600_191_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" >"$OUT/libc-pack.log" 2>&1 || {
        rc=$?
        echo "K600-191: libc-pack failed (exit $rc):" >&2
        tail -n 8 "$OUT/libc-pack.log" >&2
        exit "$rc"
    }
fi

log=$OUT/lmbench-build.log
timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- build lmbench \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-191: libc-world infrastructure error for lmbench (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi
if [ "$rc" -eq 124 ]; then
    echo "K600-191: lmbench build exceeded ${BUILD_TIMEOUT}s:" >&2
    tail -n 10 "$log" >&2
    exit 124
fi

result=$RESULTS/$ARCH/lmbench.json
[ -f "$result" ] || {
    echo "K600-191: lmbench produced no result JSON (harness exit $rc)" >&2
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
    str(row.get("platform_patches", 0)),
    steps,
]))
PY
)
IFS='|' read -r status failure_class failure_detail probes libc_patches platform_patches steps <<EOF
$summary
EOF

if [ "$status" != "built" ]; then
    echo "K600-191: lmbench is $status (failure ${failure_class:-none}: ${failure_detail:-none}; harness exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit 1
fi
if [ -n "$probes" ] || [ "$libc_patches" != "0" ] || [ "$platform_patches" = "0" ]; then
    echo "K600-191: lmbench built with failed libc probe(s) '${probes}', ${libc_patches} libc patch(es) and ${platform_patches} platform patch(es)" >&2
    exit 1
fi

# The target suite is a set of PIE programs linked against the Raven libc.
# Read the shape of representative binaries, not only the step exit codes.
binary_dir=$(find "$OUT/$ARCH/lmbench/src/bin" -mindepth 1 -maxdepth 1 -type d | head -n 1)
[ -n "$binary_dir" ] || {
    echo "K600-191: lmbench build left no binary directory" >&2
    exit 1
}
undef=$RESULTS/$ARCH/undef/lmbench.undef
[ -f "$undef" ] || {
    echo "K600-191: lmbench build left no $undef" >&2
    exit 1
}
host_symbols=$(grep -c '@GLIBC_' "$undef" || true)
[ "$host_symbols" = "0" ] || {
    echo "K600-191: lmbench has ${host_symbols} glibc-versioned undefined symbol(s)" >&2
    exit 1
}
for name in lat_proc lat_fs lat_tcp lat_pipe lat_mem_rd bw_mem; do
    binary=$binary_dir/$name
    [ -f "$binary" ] || {
        echo "K600-191: lmbench build left no $binary" >&2
        exit 1
    }
    interpreter=$(readelf -l "$binary" | sed -n 's/.*interpreter: \(.*\)]/\1/p' | head -n 1)
    needed=$(readelf -d "$binary" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ')
    if [ "$interpreter" != "/usr/libexec/ld-elf.so.1" ] ||
       ! printf '%s' "$needed" | grep -q 'libc\.so\.1'; then
        echo "K600-191: $name is not a Raven target build: interpreter '${interpreter}', NEEDED '${needed}'" >&2
        exit 1
    fi
done
[ ! -e "$binary_dir/lat_rpc" ] || {
    echo "K600-191: lat_rpc must not be built on a target without Sun RPC" >&2
    exit 1
}
programs=$(find "$binary_dir" -maxdepth 1 -type f ! -name '*.*' | wc -l)

echo "K600-191: lmbench built (steps ${steps}; ${programs} target programs; interpreter /usr/libexec/ld-elf.so.1; NEEDED libc.so.1; ${host_symbols} glibc-versioned symbols; 0 failed libc probes)"
