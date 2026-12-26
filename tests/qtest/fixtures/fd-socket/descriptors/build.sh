#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S962: build the descriptor conformance probe against the current ravenlibc archive and overlay
# it as a one-shot service on the libc-test image.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../../.." && pwd)
cd "$root"

arch=x86_64
out=$root/build/fixtures/fd-socket-descriptors
mkdir -p "$out"
libc_archive=$root/build/$arch/sysroot/usr/lib/libc.a
if [ ! -f "$libc_archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc/crates" "$root/libc/ravenlibc/abi" \
        "$root/libc/ravenlibc/crt" "$root/libc/ravenlibc/Cargo.toml" \
        -newer "$libc_archive" -print -quit 2>/dev/null)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

sh tests/conformance/descriptors/build.sh
cargo build -q -p raven-b70-overlay
cargo xtask initfs --arch "$arch" --profile libc-test > /dev/null
cp build/"$arch"/initfs.img "$out/base.img"
target/debug/raven-b70-overlay "$out/base.img" "$out/initfs.img" \
    "/usr/bin/conformance-probe=$root/build/conformance/descriptors/conformance-probe:0755" \
    "/etc/services.d/descriptor-conformance.toml=$root/tests/conformance/descriptors/descriptor-conformance.service.toml:0644" \
    "/etc/svcd.conf=$root/tests/qtest/fixtures/fd-socket/descriptors/svcd.conf:0644"

echo "fd-socket-descriptors fixture: $out/initfs.img"
