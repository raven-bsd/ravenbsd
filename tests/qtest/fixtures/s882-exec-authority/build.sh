#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S882 privileged-execution authority fixture (`/init`, hostile `evil:` server, child
# images) and pack its initfs for the qtest architecture selected by RAVEN_QT_ARCH.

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
        echo "s882-exec-authority fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s882-exec-authority
target_dir=${CARGO_TARGET_DIR:-$root/target}
fixture_dir=$root/build/qtest/s882-exec-authority-target
mkdir -p "$out"

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$target_dir" \
    cargo build -p raven-initfsd --target "$target" --release

RUSTFLAGS="$rustflags" \
    CARGO_TARGET_DIR="$fixture_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s882-exec-authority/Cargo.toml \
    --target "$target" --release

init=$fixture_dir/$target/release/raven-s882-exec-authority-init
fake=$fixture_dir/$target/release/raven-s882-exec-authority-fake
runner=$fixture_dir/$target/release/raven-s882-exec-authority-runner

# Rebuild the PT_INTERP main as a PIE that names the static runner as its interpreter. The
# authority fixture maps both images and never executes the main; the kernel starts at the
# interpreter entry.
pierustflags=$(printf '%s' "$rustflags" | sed -e 's/-C relocation-model=static/-C relocation-model=pic/' -e 's#-C link-arg=-T[^ ]*##')
RUSTFLAGS="$pierustflags" \
    CARGO_TARGET_DIR="$fixture_dir" \
    cargo rustc --manifest-path tests/qtest/fixtures/s882-exec-authority/Cargo.toml \
    --target "$target" --release --bin raven-s882-exec-authority-main-dyn -- \
    -C link-arg=-T"$root/tests/qtest/fixtures/s882-exec-authority/main_dyn.ld" \
    -C link-arg=-pie -C link-arg=--dynamic-linker=/usr/bin/runner-4755
main_dyn=$fixture_dir/$target/release/raven-s882-exec-authority-main-dyn

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$init" \
    "/usr/libexec/initfsd=$target_dir/$target/release/raven-initfsd" \
    "/usr/libexec/fake=$fake" \
    "/usr/bin/runner-4755=$runner:4755" \
    "/usr/bin/dyn-main=$main_dyn:4755" \
    "/usr/bin/child=$init:0755" \
    "/usr/bin/child-0644=$init:0644" \
    "/usr/bin/child-4755=$init:4755" \
    "/usr/bin/child-2755=$init:2755"
