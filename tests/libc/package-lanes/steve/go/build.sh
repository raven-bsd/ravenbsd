#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-182 go lane: build exactly the frozen Go toolchain source with the
# named-package harness and gate on status=built. No other package is built.
#
#   sh tests/libc/package-lanes/steve/go/build.sh
#
# The Go toolchain builds for the host with its own src/make.bash, so the lane
# needs the host bootstrap Go on PATH and the frozen package input; it does not
# link against the Raven sysroot.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${GO_ARCH:-x86_64}
sysroot=${GO_SYSROOT:-$root/build/$arch/sysroot}
world=${GO_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${GO_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-182: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
out=${GO_OUT:-/tmp/opencode/k600-182/out}
results=${GO_RESULTS:-/tmp/opencode/k600-182/results}
build_timeout=${GO_BUILD_TIMEOUT:-900}

test -f "$packages/go/package.toml" || {
    echo "K600-182: missing go package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-182: missing lane manifest $world" >&2
    exit 2
}
test -d "$sysroot" || {
    echo "K600-182: missing sysroot $sysroot" >&2
    exit 2
}
command -v go >/dev/null 2>&1 || {
    echo "K600-182: the host bootstrap Go is not on PATH" >&2
    exit 2
}

cd "$root" || exit 2
mkdir -p "$out" "$results"
log=$out/go-build.log
timeout "$build_timeout" cargo run -q -p libc-world -- build go \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K600-182: libc-world infrastructure error for go (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/go.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-182: go built"
    exit 0
fi
echo "K600-182: go $status" >&2
exit 1
