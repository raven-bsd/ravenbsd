#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S870: build openrsync from the frozen K600-196 package input into
# build/filetransfer/<arch>/openrsync for the UFS and release profiles.
#
# openrsync 0.5.0 is ISC. The K600-196 libc-world lane owns the platform patch
# for the Raven headers and the PIE link; this script invokes that exact package
# build and never edits package source, builds another package or stages the
# GPL rsync.
#
# Usage:
#   sh scripts/filetransfer-build.sh [--arch x86_64|aarch64]
#
# Environment:
#   RAVEN_PACKAGES  frozen package inputs (default ravensbsd-packages sibling)
#   CARGO           cargo binary (default cargo)

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
arch=x86_64
packages=${RAVEN_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
cargo=${CARGO:-cargo}

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        -h|--help)
            echo "usage: sh scripts/filetransfer-build.sh [--arch x86_64|aarch64]"
            exit 0
            ;;
        *) echo "filetransfer-build: unknown argument $1" >&2; exit 2 ;;
    esac
done

case "$arch" in
    x86_64|aarch64) ;;
    *) echo "filetransfer-build: unsupported arch $arch (x86_64 or aarch64)" >&2; exit 2 ;;
esac

sysroot=$root/build/$arch/sysroot
world=$root/libc/ravenlibc/world.toml
work=$root/build/filetransfer/work
results=$root/build/filetransfer/results
out_dir=$root/build/filetransfer/$arch

for path in "$sysroot" "$world" "$packages/openrsync/package.toml"; do
    if [ ! -e "$path" ]; then
        echo "filetransfer-build: missing required input $path" >&2
        echo "filetransfer-build: build the libc sysroot with 'cargo xtask libc-pack --arch $arch'" >&2
        exit 2
    fi
done

mkdir -p "$work" "$results" "$out_dir" || exit 2
cd "$root" || exit 2

timeout 900 "$cargo" run -q -p libc-world -- build openrsync \
    --arch "$arch" --jobs 1 --host-alias linux \
    --timeout-secs 900 --world "$world" --sysroot "$sysroot" \
    --packages "$packages" --out "$work" --results "$results" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "filetransfer-build: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "filetransfer-build: openrsync build failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$results/$arch/openrsync.json
if [ ! -f "$result" ]; then
    echo "filetransfer-build: missing result $result" >&2
    exit 1
fi
status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$result" | head -n 1)
if [ "$status" != "built" ]; then
    echo "filetransfer-build: openrsync status is $status, not built" >&2
    cat "$result" >&2
    exit 1
fi

install -m 0755 "$work/$arch/openrsync/src/openrsync" "$out_dir/openrsync" || {
    echo "filetransfer-build: missing built binary $work/$arch/openrsync/src/openrsync" >&2
    exit 1
}
echo "filetransfer-build: $out_dir/openrsync"
