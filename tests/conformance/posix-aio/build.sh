#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S966: build the POSIX AIO conformance probe against ravenlibc. The probe is no_std Rust
# linked with the same crt/libc archive pattern as the other conformance topics.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=x86_64
out=$root/build/conformance/posix-aio
mkdir -p "$out"
sysroot=$root/build/$arch/sysroot
linker=$root/userland/linker/x86_64.ld

# The shared runner overlays the probe with this host tool; other topics build it in their
# setup steps. Build it here so the topic is self-contained.
cargo build -q -p raven-b70-overlay

for file in crt1.o crti.o crtn.o libc.a; do
    [ -f "$sysroot/usr/lib/$file" ] || {
        echo "posix-aio-conformance: missing $sysroot/usr/lib/$file; run cargo xtask libc-pack --arch $arch" >&2
        exit 1
    }
done
[ -f "$linker" ] || {
    echo "posix-aio-conformance: missing linker script $linker" >&2
    exit 1
}

rust_target=x86_64-unknown-none
rustc --target "$rust_target" --edition 2024 -O -C panic=abort \
    -C relocation-model=static -C code-model=small \
    -C link-arg=-static -C link-arg=-T"$linker" \
    -C link-arg="$sysroot/usr/lib/crt1.o" \
    -C link-arg="$sysroot/usr/lib/crti.o" \
    -C link-arg="$sysroot/usr/lib/libc.a" \
    -C link-arg="$sysroot/usr/lib/crtn.o" \
    "$root/tests/conformance/posix-aio/posix-aio-conformance.rs" \
    -o "$out/conformance-probe"

sh "$root/tests/libc/target/shape-check.sh" "$out/conformance-probe"
echo "posix-aio-conformance: staged $out/conformance-probe"
