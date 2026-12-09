#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S963 posix_fallocate qtest client into build/libc-test/libc-test.
# The existing libc-test profile stages that file as /bin/libc-test and runs it as the
# one-shot service, so the case needs no new profile. The client is linked against the
# freshly packed ravenlibc sysroot so it exercises the Candidate platform path.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-${1:-x86_64}}
if [ "$arch" != x86_64 ]; then
    printf 'posix-fallocate: skipped: arch %s is not this fixture\n' "$arch"
    exit 77
fi

# Re-pack when the ravenlibc sources changed (the stamp is source-hashed); an up-to-date
# archive is a cheap no-op.
cargo xtask libc-pack --arch "$arch"

sysroot=$root/build/$arch/sysroot
if [ ! -f "$sysroot/usr/lib/libc.a" ] || [ ! -f "$sysroot/usr/lib/crt1.o" ]; then
    printf 'posix-fallocate: missing sysroot after libc-pack\n' >&2
    exit 1
fi

# The libc-test profile still stages this unused canary; build it when the checkout has no
# earlier copy so a clean tree can assemble the image.
if [ ! -f "$root/build/fixtures/exec-canary/exec-canary" ]; then
    RAVEN_QT_ARCH=$arch sh tests/fixtures/exec-canary/build.sh
fi

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'posix-fallocate: skipped: %s not found\n' "$CC" >&2
    exit 77
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    printf 'posix-fallocate: skipped: ld.lld not found\n' >&2
    exit 77
fi

out=$root/build/libc-test
mkdir -p "$out/obj"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 -mno-sse -mno-mmx -msoft-float \
    -I "$root/libc/ravenlibc/tests/c" \
    -c "$root/tests/qtest/fixtures/posix-fallocate/posix_fallocate.c" \
    -o "$out/obj/posix_fallocate.o"

if [ -n "$builtins" ]; then
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -static -T"$root/tests/libc/target/x86_64.ld" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/obj/posix_fallocate.o" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
else
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -static -T"$root/tests/libc/target/x86_64.ld" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/obj/posix_fallocate.o" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
fi

# The libc-test profile overlay stages these artifacts even for a static case; the
# static build keeps empty placeholders, but the loader is verified against the freshly
# packed build/<arch>/ld-elf.so.1, so it must carry the real bytes.
: > "$out/libc-child"
: > "$out/libplug.so"
: > "$out/libc.so.1"
cp "$root/build/$arch/ld-elf.so.1" "$out/ld-elf.so.1"

sh "$root/tests/libc/target/shape-check.sh" "$out/libc-test"
printf 'posix-fallocate: staged %s\n' "$out/libc-test"
