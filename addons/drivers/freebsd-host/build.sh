#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the FreeBSD-shaped userland host and compile the unmodified FreeBSD
# sdhci.c and sdhci_pci.c against it.  The driver sources and their shared
# headers are copied from the read-only donor checkout at build time, hashed,
# and never added to the product tree.  The shim and the host are first-party
# BSD-3-Clause code.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "freebsd-host: x86_64 only" >&2
    exit 77
fi

donor=
for candidate in \
    "$root/../../ravenbsd-resources/freebsd" \
    "$root/../ravenbsd-resources/freebsd" \
    "$root/../../../ravenbsd-resources/freebsd"; do
    if [ -d "$candidate/sys/dev/sdhci" ]; then
        donor=$candidate
        break
    fi
done
if [ -z "$donor" ]; then
    echo "freebsd-host: ravenbsd-resources/freebsd not found" >&2
    exit 2
fi

out=$root/build/freebsd-host
sysroot=$out/sysroot
inc=$out/include
src=$out/src
bin=$out/freebsd-host

for tool in clang llvm-ar; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "freebsd-host: $tool is required" >&2
        exit 2
    }
done
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    directory=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    [ -x "$directory/ld.lld" ] || {
        echo "freebsd-host: ld.lld is required" >&2
        exit 2
    }
    PATH="$directory:$PATH"
    export PATH
fi

echo "freebsd-host: refreshing libc"
if [ -s "$root/build/x86_64/libc.a" ] && [ -s "$root/build/x86_64/crt1.o" ]; then
    echo "freebsd-host: reusing $root/build/x86_64/libc.a"
else
    cargo xtask libc-pack --arch x86_64 --out "$root/build/x86_64" >/dev/null
fi

rm -rf "$out"
mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib" "$sysroot/lib" \
    "$inc/sys" "$src/dev/sdhci" "$src/dev/mmc"

cp -a libc/ravenlibc/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/arch/x86_64/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/abi/generated/include/. "$sysroot/usr/include/"
cp "$root/build/x86_64/libc.a" "$root/build/x86_64/crt1.o" \
    "$root/build/x86_64/crti.o" "$root/build/x86_64/crtn.o" "$sysroot/usr/lib/"
cp "$(clang --print-resource-dir)/usr/lib/linux/libclang_rt.builtins-x86_64.a" \
    "$sysroot/usr/lib/libclang_rt.builtins.a"

# The committed shim headers: sdhci_if.h, mmcbr_if.h, opt_mmccam.h, cam/,
# machine/ and dev/pci/.
cp -a addons/drivers/freebsd-host/include/. "$inc/"
for header in param.h systm.h bus.h callout.h conf.h kernel.h kobj.h \
    libkern.h lock.h malloc.h module.h mutex.h resource.h rman.h stdarg.h \
    sysctl.h taskqueue.h sbuf.h types.h bus_dma.h endian.h; do
    ln -sf ../freebsd_kpi.h "$inc/sys/$header"
done

cp "$donor/sys/dev/sdhci/sdhci.c" "$donor/sys/dev/sdhci/sdhci_pci.c" "$src/"
cp "$donor/sys/dev/sdhci/sdhci.h" "$src/sdhci.h"
cp "$donor/sys/dev/sdhci/sdhci.h" "$src/dev/sdhci/sdhci.h"
cp "$donor/sys/dev/mmc/bridge.h" "$donor/sys/dev/mmc/mmcreg.h" \
    "$donor/sys/dev/mmc/mmcbrvar.h" "$src/dev/mmc/"
sha256sum "$src/sdhci.c" "$src/sdhci_pci.c" "$src/sdhci.h" \
    "$src/dev/sdhci/sdhci.h" "$src/dev/mmc/bridge.h" \
    "$src/dev/mmc/mmcreg.h" "$src/dev/mmc/mmcbrvar.h" \
    > "$out/source.sha256"
echo "freebsd-host: donor revision $(git -C "$(readlink -f "$donor")" rev-parse HEAD 2>/dev/null || true)"
cat "$out/source.sha256"

target=x86_64-unknown-ravenbsd
cflags="--target=$target --sysroot=$sysroot -std=gnu11 -O2 -g \
    -fno-stack-protector -fno-pic -fno-pie -D_KERNEL=1 -D__FreeBSD__=13 \
    -I$inc -I$src -I$src/dev/sdhci"
ldflags="--target=$target --sysroot=$sysroot -fuse-ld=lld -nostdlib \
    -nostartfiles -static -T$root/tests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    $sysroot/usr/lib/crt1.o $sysroot/usr/lib/crti.o"

echo "freebsd-host: compile"
clang $cflags -c addons/drivers/freebsd-host/src/host.c -o "$out/host.o"
clang $cflags -c addons/drivers/freebsd-host/src/kpi.c -o "$out/kpi.o"
clang $cflags -c "$src/sdhci.c" -o "$out/sdhci.o"
clang $cflags -c "$src/sdhci_pci.c" -o "$out/sdhci_pci.o"

echo "freebsd-host: link"
clang $ldflags "$out/host.o" "$out/kpi.o" "$out/sdhci.o" "$out/sdhci_pci.o" \
    -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$bin"

sha256sum "$bin"
echo "freebsd-host: built $bin"
