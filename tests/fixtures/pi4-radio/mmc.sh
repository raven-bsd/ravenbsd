#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# Follow tests/fixtures/device-dma/run.sh, with a diskless BCM2711 guest.
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=build/fixtures/pi4-mmc
target=aarch64-unknown-none-softfloat
mkdir -p "$out"
if [ "${1:-}" = wifi-irq ]; then
    sh tests/rump-host/bwfm-binding.sh aarch64
    RAVEN_BWFM_BINDING_LIB="$root/build/fixtures/bwfm-binding-aarch64/libraven_bwfm_binding.a" \
    RAVEN_BWFM_BINDING_LIBC="$root/build/aarch64/libc.a" \
    RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
        cargo build --locked --manifest-path tests/fixtures/pi4-radio/Cargo.toml --release \
        --features bwfm-binding --example wifi-irq --target "$target" --target-dir "$out/probe"
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/initfs.img" "/init=$out/probe/$target/release/examples/wifi-irq:0755"
else
    RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
        cargo build --manifest-path tests/fixtures/pi4-radio/Cargo.toml --release \
        --example mmc --target "$target" --target-dir "$out/probe"
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/initfs.img" "/init=$out/probe/$target/release/examples/mmc:0755"
fi
if [ "${1:-}" = workers ]; then
    RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
        cargo build --locked --manifest-path tests/fixtures/pi4-radio/Cargo.toml --release \
        --example aux-owner --features firmware --target "$target" --target-dir "$out/probe"
    cargo xtask build user --arch aarch64 --release -p raven-init -p raven-devd -p raven-platd
    sed '/^needs = /d; s/^restart = .*/restart = "never"/; s/, "radio-wifi"//' \
        profiles/rpi4-0.1-release.d/devd.manifest > "$out/devd.toml"
    echo "exit_when_exits = devd" > "$out/svcd.conf"
    cat > "$out/drivers.toml" <<'EOF'
[[driver]]
name = "emmc2"
compatible = "brcm,bcm2711-emmc2"
exec = "/usr/libexec/emmc2"
args = ["bar=0", "resources=dma+irq", "test-clocks"]
[[driver]]
name = "platd"
compatible = "raven,pi4-platform"
exec = "/usr/libexec/platd"
args = ["bar=0", "bar=1", "resources=dma", "dma_size=256", "mailbox=3:64", "gpio=4:180", "dma=5:256"]
EOF
    user=build/aarch64/user
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/workers.img" "/init=$user/raven-init:0755" \
        "/usr/libexec/devd=$user/raven-devd:0755" \
        "/usr/libexec/platd=$out/probe/$target/release/examples/aux-owner:0755" \
        "/usr/libexec/emmc2=$out/probe/$target/release/examples/mmc:0755" \
        "/etc/services.d/devd.toml=$out/devd.toml:0644" \
        "/etc/svcd.conf=$out/svcd.conf:0644" "/etc/drivers.toml=$out/drivers.toml:0644"
fi
RAVEN_PI4=1 cargo xtask build kernel --arch aarch64 --release
size=$(llvm-nm build/aarch64/kernel.elf | awk '/__image_mem_end/{print $1}')
test -n "$size"
llvm-objcopy -O binary build/aarch64/kernel.elf "$out/kernel8.img"
truncate -s $(((0x$size + 4095) / 4096 * 4096 - 0x80000)) "$out/kernel8.img"
if [ "${1:-}" = workers ]; then
    cat "$out/workers.img" >> "$out/kernel8.img"
    exec python3 tests/fixtures/pi4-radio/workers.py "$out"
fi
cat "$out/initfs.img" >> "$out/kernel8.img"
status=0
dtb=${PI4_APPLIED_DTB:-$RAVEN_RPI_FIRMWARE/bcm2711-rpi-4-b.dtb}
timeout 10 "$QEMU_PI4" -M raspi4b -smp 4 -display none -monitor none -serial stdio \
    -no-reboot -kernel "$out/kernel8.img" -dtb "$dtb" \
    -append 'console=ttyAMA0 loglevel=info' > "$out/serial.log" 2>&1 || status=$?
test "$status" = 124
if [ "${1:-}" = wifi-irq ]; then
    grep -F 'wifi-irq: shared SDIO deferred ACK and EMMC2 progress passed' "$out/serial.log"
else
    grep -F 'mmc-irq: passed' "$out/serial.log"
fi
grep -F 'init exited (0)' "$out/serial.log"
if grep -Ei 'panic|EXCEPTION|mmc-irq: failed|wifi-irq: failed' "$out/serial.log"; then exit 1; fi
