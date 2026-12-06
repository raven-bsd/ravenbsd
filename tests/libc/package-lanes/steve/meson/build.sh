#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-PY-INPUTS meson lane: build exactly one named package, meson, against
# the frozen world row and the external package input under ravenbsd-packages.
# The row's declared dependencies (python3, perl) are staged with their own
# named single-package invocations first, so the meson invocation itself never
# selects a second package.
#
#   sh tests/libc/package-lanes/steve/meson/build.sh
#   sh tests/libc/package-lanes/steve/meson/build.sh --dry-run
#
# --dry-run resolves the exact world row and package input through libc-world's
# own resolver and does not build: a tree whose `py` builder is still pending
# (K600-PY-BUILDER) stops at the builder plan, a tree that has it reports the
# built row. A placeholder row, a missing package input or a checksum mismatch
# fails closed.
#
# Inputs:
#   K600_PY_ARCH           target architecture (default x86_64)
#   K600_PY_SYSROOT        sysroot directory (default build/<arch>/sysroot)
#   K600_PY_PACKAGES       ravenbsd-packages directory (default: discovered upwards)
#   K600_PY_WORLD          world manifest (default libc/ravenlibc/world.toml)
#   K600_PY_OUT            package build tree (default /tmp/opencode/k600-py-inputs/meson/out)
#   K600_PY_RESULTS        libc-world results directory (default .../results)
#   K600_PY_EVIDENCE       evidence directory for the logs (default $K600_PY_OUT/evidence)
#   K600_PY_LIBC_WORLD     prebuilt libc-world binary
#   K600_PY_BUILD_TIMEOUT  package build cap in seconds (default 900)

set -u

name=meson

dry_run=0
case "${1:-}" in
    "") ;;
    --dry-run) dry_run=1 ;;
    *)
        echo "usage: $0 [--dry-run]" >&2
        exit 2
        ;;
esac

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

find_up() {
    directory=$1
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            printf '%s\n' "$directory/ravenbsd-packages"
            return 0
        fi
        if [ "$directory" = "/" ]; then
            return 1
        fi
        directory=$(dirname -- "$directory")
    done
}

ARCH=${K600_PY_ARCH:-x86_64}
SYSROOT=${K600_PY_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K600_PY_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root") || {
        echo "K600-PY-INPUTS: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K600_PY_WORLD:-$root/libc/ravenlibc/world.toml}
OUT=${K600_PY_OUT:-/tmp/opencode/k600-py-inputs/$name/out}
RESULTS=${K600_PY_RESULTS:-/tmp/opencode/k600-py-inputs/$name/results}
EVIDENCE=${K600_PY_EVIDENCE:-$OUT/evidence}
HARNESS=${K600_PY_LIBC_WORLD:-}
BUILD_TIMEOUT=${K600_PY_BUILD_TIMEOUT:-900}

for path in "$WORLD" "$PACKAGES_DIR/$name/package.toml" "$PACKAGES_DIR/$name/SHA256SUMS"; do
    if [ ! -e "$path" ]; then
        echo "K600-PY-INPUTS: missing required input $path" >&2
        exit 2
    fi
done

if [ ! -d "$SYSROOT" ]; then
    echo "K600-PY-INPUTS: missing sysroot $SYSROOT; run cargo xtask libc-pack --arch $ARCH" >&2
    exit 2
fi

# The external package input carries its own checksum list; verify it before
# the harness is asked to resolve the row against it.
( cd "$PACKAGES_DIR/$name" && sha256sum -c SHA256SUMS ) || {
    echo "K600-PY-INPUTS: $name package input checksum failed" >&2
    exit 1
}

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE"
cd "$root" || exit 2

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$BUILD_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- "$@"
    fi
}

# Stage a declared dependency with its own single-package invocation. A tree
# that already carries the dependency is reused, so a rerun rebuilds only
# meson itself.
stage_dependency() {
    dependency=$1
    if [ -d "$OUT/$ARCH/$dependency/dest" ]; then
        return 0
    fi
    log=$EVIDENCE/build-$dependency.log
    run_harness build "$dependency" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K600-PY-INPUTS: libc-world infrastructure error for $dependency (exit $rc)" >&2
        tail -n 10 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    if [ -f "$RESULTS/$ARCH/$dependency.json" ]; then
        status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$RESULTS/$ARCH/$dependency.json" | head -n 1)
    fi
    if [ "$status" != "built" ]; then
        echo "K600-PY-INPUTS: dependency $dependency $status (harness exit $rc)" >&2
        tail -n 20 "$log" >&2
        exit 1
    fi
}

if [ "$dry_run" = 0 ]; then
    stage_dependency python3
    stage_dependency perl
fi

log=$EVIDENCE/build-$name.log
run_harness build "$name" \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-PY-INPUTS: libc-world infrastructure error for $name (exit $rc)" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$RESULTS/$ARCH/$name.json
if [ ! -f "$result" ]; then
    echo "K600-PY-INPUTS: missing result $result" >&2
    tail -n 20 "$log" >&2
    exit 1
fi
status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result" | head -n 1)
cp "$result" "$EVIDENCE/$name.json"

if [ "$status" = "built" ]; then
    echo "K600-PY-INPUTS: $name built"
    exit 0
fi
if [ "$dry_run" = 1 ] && [ "$status" = "skipped" ] \
    && grep -q '"detail":"builder-not-implemented:py"' "$result"; then
    echo "K600-PY-INPUTS: $name inputs resolved; py builder pending K600-PY-BUILDER"
    exit 0
fi
echo "K600-PY-INPUTS: $name $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
