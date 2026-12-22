#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"
arch=${1:?set to x86_64 or aarch64}
out=$root/build/fixtures/bwfm-binding-$arch
donor=${RAVEN_NETBSD:-}
if [ -z "$donor" ]; then
    for base in ../../.. ../.. ..; do
        path="$root/$base/ravenbsd-resources/netbsd"
        if [ -f "$path/sys/dev/sdmmc/if_bwfm_sdio.c" ]; then donor=$path; break; fi
    done
fi
test -n "$donor" || { echo "Set RAVEN_NETBSD to the NetBSD git checkout" >&2; exit 1; }
donor=$(CDPATH= cd -- "$donor" && pwd)
revision=$(awk '$1 == "netbsd" {print $2}' "$donor/../donors.lock")
test "$(git -C "$donor" rev-parse HEAD)" = "$revision"
test -z "$(git -C "$donor" status --porcelain --untracked-files=all -- sys common/include)"

mkdir -p "$out/native"
case "$arch" in
    x86_64) machine=amd64; aliases="amd64 i386 x86"; target=x86_64-unknown-none ;;
    aarch64) machine=evbarm; aliases="aarch64 arm"; target=aarch64-unknown-none-softfloat ;;
    *) exit 2 ;;
esac
ln -sfn "$donor/sys/arch/$machine/include" "$out/native/machine"
for alias in $aliases; do
    ln -sfn "$donor/sys/arch/$alias/include" "$out/native/$alias"
done
python3 addons/drivers/rump/stage-driver.py "$donor" "$out" bwfm "$revision"
mkdir -p "$out/include/sys"
cp "$donor/sys/sys/queue.h" "$out/include/sys/queue.h"
cp "$donor/sys/sys/null.h" "$out/include/sys/null.h"
builtin_include=$(clang -print-resource-dir)/include
hostflags="--target=$arch-unknown-netbsd -std=gnu11 -O2 -ffreestanding -nostdinc \
    -fno-stack-protector -fno-pic -ffunction-sections -fdata-sections \
    -Wno-error=infinite-recursion -D_KERNEL -D_MODULE \
    -Iaddons/drivers/rump/include -I$out/include \
    -Ilibc/ravenlibc/include -Ilibc/ravenlibc/arch/$arch/include \
    -Ilibc/ravenlibc/abi/generated/include -I$builtin_include \
    -I$out/native -I$donor/sys -I$donor/common/include -I$out/src/bwfm"
donorflags="--target=$arch-unknown-netbsd -std=gnu11 -O2 -ffreestanding -nostdinc \
    -fno-stack-protector -fno-pic -ffunction-sections -fdata-sections \
    -D_KERNEL -D_MODULE -I$out/native -I$out/include -I$donor/sys \
    -I$donor/common/include -I$out/src/bwfm -Iaddons/drivers/rump/include"
clang $donorflags -Wno-pointer-sign -Wall -Wextra -Werror -c addons/drivers/rump/src/sdmmc_glue.c -o "$out/sdmmc_glue.o"
clang $hostflags -c addons/drivers/rump/src/host_services.c -o "$out/host_services.o"
python3 addons/drivers/rump/gen-numbers.py crates/raven-abi/src/syscall.rs > "$out/include/raven_host_numbers.h"
clang -Iaddons/drivers/rump/bwfm-include -I"$out/include" $hostflags -DRUMP_HOST_BWFM -D__NetBSD__=1 \
    -include rump_kpi.h -Wno-pointer-sign -Wno-macro-redefined \
    -c tests/rump-host/bwfm_irq.c -o "$out/bwfm_irq.o"
clang $donorflags -Wno-pointer-sign -c tests/rump-host/bwfm_sdio.c -o "$out/bwfm_sdio.o"
for unit in sdmmc sdmmc_io; do
    clang $donorflags -Wno-pointer-sign -c "$out/src/bwfm/$unit.c" -o "$out/$unit.o"
done
archive=$out/libraven_bwfm_binding.a
rm -f "$archive"
llvm-ar rcs "$archive" \
    "$out/sdmmc_glue.o" "$out/bwfm_sdio.o" "$out/host_services.o" \
    "$out/sdmmc.o" "$out/sdmmc_io.o" "$out/bwfm_irq.o"

libc_dir=${RAVEN_LIBC_DIR:-$root/build/$arch}
if [ ! -s "$libc_dir/libc.a" ]; then
    cargo xtask libc-pack --arch "$arch" --out "$libc_dir"
fi
flags="-C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/$arch.ld"
if [ "$arch" = x86_64 ]; then
    flags="$flags -C code-model=small"
fi
RAVEN_BWFM_BINDING_LIB="$archive" \
    RAVEN_BWFM_BINDING_LIBC="$libc_dir/libc.a" RUSTFLAGS="$flags" \
    cargo build --locked --manifest-path tests/fixtures/pi4-radio/Cargo.toml \
    --features bwfm-binding --example bwfm-binding --release --target "$target" \
    --target-dir "$out/probe"
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$out/probe/$target/release/examples/bwfm-binding:0755"
