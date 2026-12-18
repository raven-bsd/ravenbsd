#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=build/fixtures/device-dma
mkdir -p "$out"
target_dir=${CARGO_TARGET_DIR:-target}
RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build -q -p raven-device-dma --bin device-dma --target aarch64-unknown-none-softfloat --release
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$target_dir/aarch64-unknown-none-softfloat/release/device-dma:0755"
RAVEN_PI4=1 cargo xtask build kernel --arch aarch64 --release
size=$(llvm-nm build/aarch64/kernel.elf | awk '/__image_mem_end/{print $1}')
test -n "$size"
llvm-objcopy -O binary build/aarch64/kernel.elf "$out/kernel8.img"
truncate -s $(((0x$size + 4095) / 4096 * 4096 - 0x80000)) "$out/kernel8.img"
cat "$out/initfs.img" >> "$out/kernel8.img"
python3 tests/fixtures/device-dma/tree.py "$out/devices.dtb"
timeout 12 qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -m 512M \
    -nographic -no-reboot -semihosting-config enable=on,target=native \
    -kernel "$out/kernel8.img" -dtb "$out/devices.dtb" > "$out/serial.raw.log" 2>&1 || result=$?
tr -d '\r' < "$out/serial.raw.log" > "$out/serial.log"
test "${result:-0}" = 33
for name in pcie pci-bar genet emmc identity fallback; do
    grep -Eq "^device-dma: $name passed$" "$out/serial.log"
done
grep -Eq '^device-dma: done$' "$out/serial.log"
grep -Eq '^init exited \(0\)$' "$out/serial.log"
if grep -Eiq 'panic|EXCEPTION|device-dma: .*error|wrong bus' "$out/serial.log"; then exit 1; fi
echo "device-dma: ARM64 syscall sequence passed"
