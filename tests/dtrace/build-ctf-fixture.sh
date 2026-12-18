#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

arch=$1
world=${DTRACE_WORLD:-build/dtrace-world}/$arch
zlib=$world/zlib/dest/usr
sysroot=build/$arch/sysroot
out=build/fixtures/dtrace-ctf/$arch
donor=addons/dtrace/freebsd
source=$donor/cddl/contrib/opensolaris
compat=addons/dtrace/compat/userland

sh addons/dtrace/build-libs.sh "$arch" "$sysroot" "$zlib" "$out"
"${CC:-clang}" --target="$arch-unknown-linux-gnu" --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -static -Wl,-z,max-page-size=4096 -D_DEFAULT_SOURCE \
    -I"$compat" -Iaddons/dtrace/compat/common -include string.h -include solaris_types.h \
    -isystem "$sysroot/usr/include" \
    -I"$donor/sys" -I"$donor/sys/cddl/contrib/opensolaris/uts/common" \
    -I"$donor/contrib/elftoolchain/libelf" -I"$donor/contrib/libxo" -I"$zlib/include" \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    tests/dtrace/ctf_smoke.c "$source/lib/libgen/common/gmatch.c" \
    "$out/libctf.a" "$out/libelf.a" "$out/libxo.a" "$zlib/lib/libz.a" \
    "$sysroot/usr/lib/libc.a" "$sysroot/usr/lib/crtn.o" \
    -o "$out/ctf-smoke"
chmod +x "$out/ctf-smoke"
cargo run -q --locked -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" /init="$out/ctf-smoke"
