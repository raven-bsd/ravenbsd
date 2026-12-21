#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the read-write UFS probe and wrap the B63 UFS2 golden image in a
# one-partition GPT disk for the K14 RAM block device.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/k55-ufs
mkdir -p "$out"

# An 8 MiB filesystem keeps the RAM-disk image below the blockd readiness budget while
# still holding the probe's 1 MiB sparse file, journal and POSIX fixtures.
cargo run -q -p ufs-mkfs -- -O 2 -s 6m -T 0 "$out/ufs.img"
cargo run -q -p raven-k54-mkimage -- "$out/ufs.img" "$out/disk.img"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64) target=x86_64-unknown-none; flags="-C code-model=small" ;;
    aarch64) target=aarch64-unknown-none-softfloat; flags="-C force-frame-pointers=yes" ;;
    *) exit 2 ;;
esac
probe=raven-k55-probe
if [ "${1:-}" = exec-vm ] || [ "${1:-}" = pager-io ] || [ "${1:-}" = same-pid ]; then
    feature=${1}
    probe=p4-exec-vm
    src=tests/fixtures/k55-ufs/exec-vm
    clang --target="$arch-none-elf" -ffreestanding -fno-stack-protector -fpie -O2 \
        -c "$src/child.c" -o "$out/child.o"
    ld.lld -z max-page-size=4096 -T "$src/child.ld" "$out/child.o" -o "$out/child"
    ld.lld -pie --no-dynamic-linker -Bsymbolic -z max-page-size=4096 \
        -T "$src/child.ld" "$out/child.o" -o "$out/child-pie"
    readelf -lW "$out/child" "$out/child-pie"
    export EXEC_VM_CHILD="$root/$out/child"
    export EXEC_VM_PIE="$root/$out/child-pie"
    set -- --features "$feature"
else
    set --
fi
RUSTFLAGS="$flags -C relocation-model=static -C lto=no -C strip=symbols -C debuginfo=0 -C link-arg=-T$root/userland/linker/$arch.ld" \
    cargo build -p raven-k55-probe --bin "$probe" --target "$target" "$@"

target_dir=${CARGO_TARGET_DIR:-$root/target}
cp "$target_dir/$target/debug/$probe" "$out/probe"
