#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-165 php-cli lane: repack the sysroot, compile the header probe, stage
# the row's declared dependencies and build exactly one named package.
#
#   sh tests/libc/package-lanes/steve/php-cli/build.sh
#
# The declared dependency prefixes are inputs; when a prefix is absent from the
# lane output it is copied from the shared prebuilt tree. No other package is
# built. Set PHP_CLI_SKIP_PACK=1 to use the current sysroot without repacking.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${PHP_CLI_ARCH:-x86_64}
sysroot=${PHP_CLI_SYSROOT:-$root/build/$arch/sysroot}
world=${PHP_CLI_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${PHP_CLI_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-165: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
out=${PHP_CLI_OUT:-/tmp/opencode/k600-165/lane/out}
results=${PHP_CLI_RESULTS:-/tmp/opencode/k600-165/lane/results}
deps=${PHP_CLI_DEPS_DIR:-/media/bo/Rustworx/work/k600-build}
build_timeout=${PHP_CLI_BUILD_TIMEOUT:-900}

test -f "$packages/php-cli/package.toml" || {
    echo "K600-165: missing php-cli package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-165: missing lane manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${PHP_CLI_SKIP_PACK:-0}" != "1" ]; then
    timeout "$build_timeout" cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-165: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
fi

mkdir -p "$out"
probe_object=$out/php-cli-header-probe.o
timeout 60 clang --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 -D__ELF__=1 -D_GNU_SOURCE \
    -Werror=implicit-function-declaration -x c -c "$script_dir/probe.c.txt" \
    -o "$probe_object" || {
    rc=$?
    echo "K600-165: php-cli header probe failed (exit $rc)" >&2
    exit "$rc"
}
rm -f "$probe_object"

for need in libxml2 zlib xz-utils; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-165: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

mkdir -p "$results"
log=$out/php-cli-build.log
timeout "$build_timeout" cargo run -q -p libc-world -- build php-cli \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-165: libc-world infrastructure error for php-cli (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/php-cli.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-165: php-cli built"
    exit 0
fi
echo "K600-165: php-cli $status (harness exit $rc)" >&2
exit 1
