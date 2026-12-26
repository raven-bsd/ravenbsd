#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-135 fixtures against the current sysroot:
#   hello       a static C program that uses stdio (the static C start probe)
#   hello-dyn   a shared application with PT_INTERP=/usr/libexec/ld-elf.so.1 and
#               DT_NEEDED libc.so.1 (the /opt shared-app probe)
set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
[ "$arch" = x86_64 ] || { echo "dynamic-loader: x86_64 only" >&2; exit 77; }

sysroot=${RAVENLIBC_SYSROOT:-$root/build/x86_64/sysroot}
out=$root/tests/libc/dynamic-loader/work
mkdir -p "$out"

[ -f "$sysroot/usr/lib/libc.a" ] || { cargo xtask libc-pack --arch x86_64; }
[ -f "$sysroot/lib/libc.so.1" ] || { cargo xtask libc-link --arch x86_64; }
[ -f "$sysroot/usr/lib/Scrt1.o" ] || { cargo xtask libc-link --arch x86_64; }

CC=${CC:-clang}
command -v ld.lld >/dev/null 2>&1 || {
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
    [ -x "$lld_dir/ld.lld" ] || { echo "dynamic-loader: ld.lld not found" >&2; exit 2; }
    PATH="$lld_dir:$PATH"
    export PATH
}

builtins=$sysroot/usr/lib/libclang_rt.builtins.a
if [ ! -f "$builtins" ]; then
    resource=$($CC --print-resource-dir)
    cp "$resource/lib/linux/libclang_rt.builtins-x86_64.a" "$builtins"
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1 \
    -c tests/libc/dynamic-loader/fixtures/hello.c -o "$out/hello.o"
"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -fPIE -D__ravenbsd__=1 -D__unix__=1 \
    -c tests/libc/dynamic-loader/fixtures/hello.c -o "$out/hello-pie.o"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/hello.o" \
    -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/hello"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
    -Wl,--image-base=0x400000 -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/hello-pie.o" \
    -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/hello-dyn"

# The libcrypto isolation probe: same crt1/libc start as hello, plus the static OpenSSL the
# OpenSSH add-on links. It is built only when the T1 add-on tree is staged.
t1=${T1_STAGE:-$root/build/tls/x86_64}
t1_headers=$root/build/ssh/x86_64/t1/include
if [ -f "$t1/lib/libcrypto.a" ] && [ -d "$t1_headers/openssl" ]; then
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
        -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1 -I"$t1_headers" \
        -c tests/libc/dynamic-loader/fixtures/ossl.c -o "$out/ossl.o"
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/ossl.o" \
        -L"$sysroot/usr/lib" -L"$t1/lib" -lssl -lcrypto -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/ossl"
fi

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -D__ravenbsd__=1 -D__unix__=1 \
    -c tests/libc/dynamic-loader/fixtures/stream.c -o "$out/stream.o"

"$CC" --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/stream.o" \
    -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/stream"

for binary in hello hello-dyn; do
    [ -x "$out/$binary" ] || { echo "dynamic-loader: $binary not built" >&2; exit 2; }
done
readelf -h "$out/hello" | grep -q 'Type:.*EXEC' || {
    echo "dynamic-loader: hello is not ET_EXEC" >&2; exit 2; }
readelf -l "$out/hello-dyn" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1' || {
    echo "dynamic-loader: hello-dyn has no PT_INTERP" >&2; exit 2; }
readelf -d "$out/hello-dyn" | grep -q 'NEEDED.*libc.so.1' || {
    echo "dynamic-loader: hello-dyn does not need libc.so.1" >&2; exit 2; }
