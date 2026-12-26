#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the Linux KPI host and compile the unmodified Linux e1000 driver
# against it. The driver source is copied from the read-only donor checkout into
# build/; it is never added to the product tree and it stays under GPL-2.0. The
# host and the KPI shim are first-party BSD-3-Clause code.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    echo "linux-kpi: x86_64 only" >&2
    exit 77
fi

donor=
candidate=$root/../../ravenbsd-resources/linux
if [ -d "$candidate" ]; then
    donor=$candidate
fi
candidate=$root/../ravenbsd-resources/linux
if [ -z "$donor" ] && [ -d "$candidate" ]; then
    donor=$candidate
fi
candidate=$root/../../../ravenbsd-resources/linux
if [ -z "$donor" ] && [ -d "$candidate" ]; then
    donor=$candidate
fi
if [ -z "$donor" ]; then
    echo "linux-kpi: ravenbsd-resources/linux not found" >&2
    exit 2
fi

source=$donor/drivers/net/ethernet/intel/e1000
out=$root/build/linux-kpi
sysroot=$out/sysroot
inc=$out/include
src=$out/src/e1000
bin=$out/linux-kpi

for tool in clang llvm-ar; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "linux-kpi: $tool is required" >&2
        exit 2
    }
done
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    directory=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    [ -x "$directory/ld.lld" ] || {
        echo "linux-kpi: ld.lld is required" >&2
        exit 2
    }
    PATH="$directory:$PATH"
    export PATH
fi

echo "linux-kpi: refreshing libc"
cargo xtask libc-pack --arch x86_64 --out "$root/build/x86_64" >/dev/null

rm -rf "$out"
mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib" "$sysroot/lib" "$inc/linux" \
    "$inc/net" "$inc/asm" "$src"

cp -a libc/ravenlibc/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/arch/x86_64/include/. "$sysroot/usr/include/"
cp -a libc/ravenlibc/abi/generated/include/. "$sysroot/usr/include/"
cp "$root/build/x86_64/libc.a" "$root/build/x86_64/crt1.o" \
    "$root/build/x86_64/crti.o" "$root/build/x86_64/crtn.o" "$sysroot/usr/lib/"
cp "$(clang --print-resource-dir)/usr/lib/linux/libclang_rt.builtins-x86_64.a" \
    "$sysroot/usr/lib/libclang_rt.builtins.a"

for header in \
    linux/stddef.h linux/module.h linux/types.h linux/mm.h linux/errno.h \
    linux/ioport.h linux/pci.h linux/kernel.h linux/netdevice.h \
    linux/etherdevice.h linux/skbuff.h linux/delay.h linux/timer.h \
    linux/slab.h linux/vmalloc.h linux/interrupt.h linux/string.h \
    linux/pagemap.h linux/dma-mapping.h linux/bitops.h linux/capability.h \
    linux/in.h linux/ip.h linux/ipv6.h linux/tcp.h linux/udp.h linux/list.h \
    linux/reboot.h linux/mii.h linux/ethtool.h linux/if_vlan.h \
    linux/bitfield.h linux/jiffies.h linux/workqueue.h linux/spinlock.h \
    linux/mutex.h linux/prefetch.h linux/if.h linux/netdev_features.h \
    linux/page.h linux/gfp.h linux/atomic.h linux/device.h linux/io.h \
    linux/uaccess.h linux/sockios.h linux/if_arp.h linux/if_ether.h \
    linux/pm.h linux/utsname.h linux/version.h linux/log2.h \
    linux/reciprocal_div.h; do
    ln -sf "$root/addons/drivers/linux-kpi/include/linux/kpi_all.h" \
        "$inc/$header"
done
for header in net/checksum.h net/ip6_checksum.h net/pkt_sched.h; do
    ln -sf "$root/addons/drivers/linux-kpi/include/linux/kpi_all.h" \
        "$inc/$header"
done
for header in asm/io.h asm/byteorder.h asm/irq.h asm/types.h; do
    ln -sf "$root/addons/drivers/linux-kpi/include/linux/kpi_all.h" \
        "$inc/$header"
done

cp "$source/e1000_main.c" "$source/e1000_hw.c" "$source/e1000_hw.h" \
    "$source/e1000_ethtool.c" "$source/e1000_param.c" "$source/e1000.h" \
    "$source/e1000_osdep.h" "$src/"
sha256sum "$src"/* "$source/Makefile" > "$out/source.sha256"
echo "linux-kpi: driver source $donor revision $(sed -n 's/^linux  *//p' "$donor/../donors.lock" 2>/dev/null || true)"

target=x86_64-unknown-ravenbsd
cflags="--target=$target --sysroot=$sysroot -std=gnu11 -O2 -g -fno-stack-protector \
    -fno-pic -fno-pie -D__KERNEL__=1 -I$root/addons/drivers/linux-kpi/include \
    -I$inc -I$src"
ldflags="--target=$target --sysroot=$sysroot -fuse-ld=lld -nostdlib -nostartfiles \
    -static -T$root/tests/libc/target/x86_64.ld -Wl,-z,max-page-size=4096 \
    -Wl,-z,common-page-size=4096 $sysroot/usr/lib/crt1.o \
    $sysroot/usr/lib/crti.o"

objects="$out/main.o $out/kpi.o $out/e1000_main.o $out/e1000_hw.o \
    $out/e1000_ethtool.o $out/e1000_param.o"

echo "linux-kpi: compile"
for file in main kpi; do
    clang $cflags -c "addons/drivers/linux-kpi/src/$file.c" -o "$out/$file.o"
done
for file in e1000_main e1000_hw e1000_ethtool e1000_param; do
    clang $cflags -c "$src/$file.c" -o "$out/$file.o"
done

echo "linux-kpi: link $objects"
clang $ldflags $objects -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$bin"

sha256sum "$bin"
echo "linux-kpi: built $bin"
