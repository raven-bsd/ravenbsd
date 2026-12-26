#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S959: build the libc signal-matrix probe against ravenlibc, pack the libc-test initfs and overlay
# `/usr/bin/signal-matrix` plus its one-shot service. The service writes the matrix rows to the serial
# console and `exit_when_exits` ends the boot. No product source is built or changed here.
#
# Usage: sh tests/qtest/fixtures/signal-matrix/build.sh

set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
[ "$arch" = x86_64 ] || {
    printf 'signal-matrix: only x86_64 is supported (got %s)\n' "$arch" >&2
    exit 77
}

out=$root/build/qtest/signal-matrix
mkdir -p "$out"

sysroot=$root/build/$arch/sysroot
. "$root/tests/fixtures/libc-sysroot.sh"
ensure_libc_sysroot "$root" "$arch" "$sysroot" signal-matrix

CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    printf 'signal-matrix: %s not found\n' "$CC" >&2
    exit 77
}
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
command -v ld.lld >/dev/null 2>&1 || {
    printf 'signal-matrix: ld.lld not found\n' >&2
    exit 77
}

probe=$out/signal-matrix
object=$out/signal-matrix.o
"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -c "$root/tests/qtest/fixtures/signal-matrix/signal-matrix.c" -o "$object"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=-lclang_rt.builtins
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$root/tests/libc/target/x86_64.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$object" \
    -L"$sysroot/usr/lib" -lc $builtins \
    "$sysroot/usr/lib/crtn.o" -o "$probe"

sh "$root/tests/libc/target/shape-check.sh" "$probe"

# The libc-test profile stages generated fixtures; a clean checkout has no build/libc-test tree.
if [ ! -f "$root/build/libc-test/libc-test" ]; then
    printf 'signal-matrix: staging the libc-test profile inputs\n'
    sh "$root/tests/libc/target/build.sh" hello x86_64
fi
cp "$sysroot/libexec/ld-elf.so.1" "$root/build/libc-test/ld-elf.so.1"

cargo run -q -p xtask -- initfs --arch "$arch" --profile libc-test
cargo run -q -p raven-b70-overlay -- \
    "$root/build/$arch/initfs.img" "$out/initfs.img" \
    "/usr/bin/signal-matrix=$probe:0755" \
    "/etc/services.d/signal-matrix.toml=$root/tests/qtest/fixtures/signal-matrix/signal-matrix.service.toml:0644" \
    "/etc/svcd.conf=$root/tests/qtest/fixtures/signal-matrix/svcd.conf:0644"

printf 'signal-matrix: staged %s\n' "$probe"
