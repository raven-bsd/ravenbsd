#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
sysroot="$root/build/x86_64/sysroot"
. "$root/tests/fixtures/libc-sysroot.sh"
ensure_libc_sysroot "$root" x86_64 "$sysroot" audio-tools
lib="$sysroot/usr/lib"
[ -f "$lib/Scrt1.o" ] && [ -f "$sysroot/lib/libc.so.1" ] || cargo xtask libc-link --arch x86_64
out=build/fixtures/audio-tools
mkdir -p "$out"
if ! command -v ld.lld >/dev/null; then
    PATH="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/gcc-ld:$PATH"
fi
set --
if [ -f "$lib/libclang_rt.builtins.a" ]; then set -- -lclang_rt.builtins; fi
"${CC:-clang}" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -Werror -fuse-ld=lld -nostdlib -fPIE -pie \
    -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 -Wl,-z,max-page-size=4096 \
    "$lib/Scrt1.o" "$lib/crti.o" tests/fixtures/audio-tools/oss.c \
    -L"$sysroot/lib" -L"$lib" -lc "$@" "$lib/crtn.o" -o "$out/oss-probe"
