#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# DMA2 aarch64 WINDOW proof. The qtest harness always boots the UEFI disk image and AAVMF
# exposes no EFI DTB table (S15b), so the synthetic dma-ranges tree is booted through the Pi 4
# flat image on QEMU virt, exactly as docs/pi4.md documents. The fixture must report WINDOW and
# refuse the required-isolation allocation; the script exits non-zero if any line is missing.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/dma-isolation
mkdir -p "$out"
serial="$out/window-serial.log"

sh tests/fixtures/dma-isolation/build.sh aarch64

RAVEN_PI4=1 cargo xtask build kernel --arch aarch64 --release
size=$(llvm-nm build/aarch64/kernel.elf | awk '/__image_mem_end/{print $1}')
if [ -z "$size" ]; then
    echo "dma-isolation: __image_mem_end missing" >&2
    exit 1
fi
llvm-objcopy -O binary build/aarch64/kernel.elf "$out/kernel8.img"
truncate -s $((0x$size - 0x80000)) "$out/kernel8.img"
cat "$out/initfs-aarch64.img" >> "$out/kernel8.img"

python3 - "$out/dma-window.dtb" <<'PY'
import sys
from pathlib import Path
text = Path("tests/fixtures/dma-isolation/dma-window.dtb.hex").read_text()
Path(sys.argv[1]).write_bytes(bytes.fromhex(text))
PY

timeout 120 qemu-system-aarch64 -M virt,gic-version=2 -cpu cortex-a72 -m 512M \
    -nographic -no-reboot -semihosting-config enable=on,target=native \
    -kernel "$out/kernel8.img" -dtb "$out/dma-window.dtb" > "$out/window-serial.raw.log" 2>&1 || true
tr -d '\r' < "$out/window-serial.raw.log" > "$serial"

failed=0
check() {
    if grep -Eq "$1" "$serial"; then
        echo "ok: $1"
    else
        echo "MISSING: $1" >&2
        failed=1
    fi
}
check '^platform: gicd=0x8000000 gicc=0x8010000 timer=30 uart=0x9000000 gic=dtb uart=dtb$'
check '^driver: dma class=window offset=0xc0000000 max=0x140000000$'
check '^dma-isolation: default class=window domain=0$'
check '^dma-isolation: require-before-hint refused EOPNOTSUPP$'
check '^dma-isolation: require-after-hint refused EOPNOTSUPP$'
check '^dma-isolation: done$'
check '^init exited \(0\)$'

if [ "$failed" -ne 0 ]; then
    echo "dma-isolation: window proof failed; serial tail:" >&2
    tail -30 "$serial" >&2
    exit 1
fi
echo "dma-isolation: window proof passed ($serial)"
