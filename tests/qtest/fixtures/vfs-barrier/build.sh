#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the final-binding barrier and cancellation fixtures.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        printf 'vfs-barrier: unsupported architecture %s\n' "$arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/vfs-barrier
target_dir=${CARGO_TARGET_DIR:-target}
mkdir -p "$out" "$root/build/qtest/vfs-barrier-target"
printf '/ initfs:\n/tmp ramfs:\n' > "$out/mounts"
printf '' > "$out/keep"
printf '1' > "$out/count-1"
printf '2' > "$out/count-2"

RUSTFLAGS="$rustflags" \
    cargo build -p raven-initfsd -p raven-ramfsd -p raven-vfsd --target "$target" --release

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$root/build/qtest/vfs-barrier-target" \
    cargo build --manifest-path tests/qtest/fixtures/vfs-barrier/Cargo.toml \
        --bins --target "$target" --release

for pair in "initfs:count-1" "initfs-eagain:count-2"; do
    image=${pair%%:*}
    count=${pair##*:}
    cargo run -q -p raven-initfs --features std --example mkinitfs -- \
        "$out/$image.img" \
        "/init=$root/build/qtest/vfs-barrier-target/$target/release/vfs-barrier-init:0755" \
        "/usr/libexec/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
        "/usr/libexec/ramfsd=$root/$target_dir/$target/release/raven-ramfsd:0755" \
        "/usr/libexec/vfsd=$root/$target_dir/$target/release/raven-vfsd:0755" \
        "/etc/mounts=$out/mounts:0644" \
        "/etc/barrier-count=$out/$count:0644" \
        "/tmp/.keep=$out/keep:0644"
done

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs-cancel.img" \
    "/init=$root/build/qtest/vfs-barrier-target/$target/release/vfs-cancel-init:0755" \
    "/usr/libexec/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
    "/usr/libexec/ramfsd=$root/$target_dir/$target/release/raven-ramfsd:0755" \
    "/usr/libexec/vfsd=$root/$target_dir/$target/release/raven-vfsd:0755" \
    "/usr/libexec/vfs-cancel-client=$root/build/qtest/vfs-barrier-target/$target/release/vfs-cancel-client:0755" \
    "/etc/mounts=$out/mounts:0644" \
    "/tmp/.keep=$out/keep:0644"

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs-walk.img" \
    "/init=$root/build/qtest/vfs-barrier-target/$target/release/walk:0755" \
    "/usr/libexec/initfsd=$root/$target_dir/$target/release/raven-initfsd:0755" \
    "/usr/libexec/ramfsd=$root/$target_dir/$target/release/raven-ramfsd:0755" \
    "/usr/libexec/vfsd=$root/$target_dir/$target/release/raven-vfsd:0755" \
    "/etc/mounts=$out/mounts:0644" \
    "/etc/barrier-count=$out/count-1:0644" \
    "/tmp/.keep=$out/keep:0644"
