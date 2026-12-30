#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Reuse the hardware sound client and its normal service dependencies.
set -eu
out=build/fixtures/usb-pcm
mkdir -p "$out"
sed 's/scheme:hda/scheme:usbpcm/g;s/hda:out0/usbpcm:out0/g' profiles/hw-sound.d/audiod.manifest > "$out/audiod"
sed 's/scheme:hda/scheme:usbpcm/g' profiles/hw-sound.d/devd.manifest > "$out/devd"
sed 's/probe-pcm/serve-pcm/' tests/fixtures/usb-audio/etc/drivers.toml > "$out/drivers"
target=x86_64-unknown-none
bin=${CARGO_TARGET_DIR:-target}/$target/release
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$PWD/userland/linker/x86_64.ld" \
    cargo build --release --target "$target" -p raven-init -p raven-pcid -p raven-devd -p xhci \
    -p audiod -p hw-sound-client -p raven-logd -p raven-sysd -p raven-initfsd -p raven-ramfsd \
    -p raven-vfsd -p raven-randd -p raven-zerod -p raven-nulld -p raven-consd
set -- "/init=$bin/raven-init:0755" "/etc/mounts=etc/mounts:0644" \
    "/etc/svcd.conf=tests/fixtures/usb-keyboard/etc/svcd.conf:0644" \
    "/etc/drivers.toml=$out/drivers:0644" \
    "/etc/services.d/devd.toml=$out/devd:0644" \
    "/etc/services.d/audiod.toml=$out/audiod:0644" \
    "/etc/services.d/hw-sound-client.toml=profiles/hw-sound.d/hw-sound-client.manifest:0644" \
    "/usr/libexec/devd=$bin/raven-devd:0755"
for name in xhci audiod hw-sound-client; do
    set -- "$@" "/usr/libexec/$name=$bin/$name:0755"
done
for name in pcid logd sysd initfsd ramfsd vfsd randd zerod nulld consd; do
    set -- "$@" "/usr/libexec/$name=$bin/raven-$name:0755" "/etc/services.d/$name.toml=etc/services.d/$name.toml:0644"
done
cargo run -q -p raven-initfs --features std --example mkinitfs -- "$out/initfs.img" "$@"
