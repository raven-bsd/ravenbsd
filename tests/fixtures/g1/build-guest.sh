#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the guest service set and the argv/env wrapper used by
# `raven-atf-run ... --run-backend qemu`. The output is a stable, per-architecture directory so
# the host runner does not need to know the cargo target hashes.
#
# RAVEN_QT_ARCH selects x86_64 (default) or aarch64. The aarch64 set lands under
# build/fixtures/g1/guest/aarch64 so it cannot overwrite the x86_64 set.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        link_flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        out=build/fixtures/g1/guest
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        link_flags="-C relocation-model=static -C force-frame-pointers=yes -C lto=no -C link-arg=-T$root/userland/linker/aarch64.ld"
        out=build/fixtures/g1/guest/aarch64
        ;;
    *)
        echo "g1 guest: unsupported architecture $arch" >&2
        exit 1
        ;;
esac

mkdir -p "$out/bin"

target_dir=${CARGO_TARGET_DIR:-$root/target}
RUSTFLAGS="$link_flags" \
    cargo build \
        -p raven-init \
        -p raven-logd \
        -p raven-consd \
        -p raven-initfsd \
        -p raven-ramfsd \
        -p raven-nulld \
        -p raven-zerod \
        -p raven-randd \
        -p raven-vfsd \
        --target "$target"

for pair in \
    init:raven-init \
    logd:raven-logd \
    consd:raven-consd \
    initfsd:raven-initfsd \
    ramfsd:raven-ramfsd \
    nulld:raven-nulld \
    zerod:raven-zerod \
    randd:raven-randd \
    vfsd:raven-vfsd
do
    name=${pair%%:*}
    package=${pair#*:}
    cp "$target_dir/$target/debug/$package" "$out/bin/$name"
done

wrapper_target=build/fixtures/g1/wrapper-target-$arch
CARGO_TARGET_DIR=$wrapper_target \
RUSTFLAGS="$link_flags" \
    cargo build \
        --manifest-path tests/fixtures/g1/wrapper/Cargo.toml \
        --target "$target"

cp "$wrapper_target/$target/debug/raven-g1-wrapper" "$out/bin/g1wrap"
