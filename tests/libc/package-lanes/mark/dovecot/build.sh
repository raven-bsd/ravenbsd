#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-155 dovecot lane. Builds exactly one named package per invocation and
# exits 0 only when the dovecot result is status=built with no libc patch.
# It never passes --all, a subset or a second package name. The row's declared
# openssl and zlib dependencies must already be staged in the out tree; this
# lane never rebuilds them.

set -eu

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

arch=${K600_155_ARCH:-x86_64}
packages=${K600_155_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
world=${K600_155_WORLD:-libc/ravenlibc/world.toml}
sysroot=${K600_155_SYSROOT:-build/$arch/sysroot}
out=${K600_155_OUT:-/tmp/opencode/k600-155/out}
results=${K600_155_RESULTS:-/tmp/opencode/k600-155/results}

for dep in openssl zlib; do
    if [ ! -d "$out/$arch/$dep/dest" ]; then
        echo "K600-155: declared dependency $dep is not staged under $out/$arch" >&2
        exit 2
    fi
done

timeout 900 cargo run -q -p libc-world -- build dovecot \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep

result=$results/$arch/dovecot.json
if [ ! -f "$result" ]; then
    echo "K600-155: missing package result $result" >&2
    exit 1
fi
if ! grep -q '"status":"built"' "$result"; then
    echo "K600-155: dovecot is not built" >&2
    cat "$result" >&2
    exit 1
fi
if ! grep -q '"libc_patches":0' "$result"; then
    echo "K600-155: dovecot reports a libc patch" >&2
    cat "$result" >&2
    exit 1
fi

cat "$result"
