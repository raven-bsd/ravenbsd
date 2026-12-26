#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S804 aarch64 trace-on image and the matching trace-off release image.
#
# The trace-on image is the product release profile with one prepared initfs overlay:
# the collector service and its manifest. No product profile, kernel or DTrace source
# is changed. The trace-off image is the stock release profile for the performance row.
#
# Usage:
#   sh tests/fixtures/boot-attribution-dtrace/build.sh [--trace on|off|both]
#
# Output: build/fixtures/boot-attribution-dtrace/aarch64-trace-<cell>.img

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
cd "$root"

manifest=$here/Cargo.toml
out=build/fixtures/boot-attribution-dtrace
target_dir=${CARGO_TARGET_DIR:-target}
target=aarch64-unknown-none-softfloat
cmdline="console=ttyAMA0 loglevel=info"
trace=both

while [ "$#" -gt 0 ]; do
    case "$1" in
        --trace) trace=${2:?--trace needs a value}; shift 2 ;;
        --help|-h) sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^Usage:/,/^Output:/p'; exit 0 ;;
        *) echo "build.sh: unknown argument: $1" >&2; exit 2 ;;
    esac
done
case "$trace" in on|off|both) ;; *) echo "build.sh: invalid --trace: $trace" >&2; exit 2 ;; esac

mkdir -p "$out"

build_collector() {
    rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
    RUSTFLAGS="$rustflags" timeout 300 cargo build \
        --manifest-path "$manifest" --target-dir "$target_dir" \
        -p raven-boot-attribution-dtrace --target "$target" --release \
        --bin raven-boot-attribution-dtrace-collector
    cp "$target_dir/$target/release/raven-boot-attribution-dtrace-collector" \
        "$out/dtrace-collector"
    rm -f "$here/Cargo.lock"
}

build_base_initfs() {
    base=build/aarch64/initfs.img
    stamp=$out/base-initfs.commit
    wanted=$(git rev-parse HEAD)
    if [ ! -f "$base" ] || [ ! -f "$stamp" ] || [ "$(cat "$stamp")" != "$wanted" ]; then
        timeout 600 cargo xtask initfs --arch aarch64 --profile release
        printf '%s\n' "$wanted" >"$stamp"
    fi
}

build_overlay() {
    overlay=$out/aarch64-initfs-overlay.img
    timeout 120 cargo run -q --manifest-path "$manifest" --features host \
        --target-dir "$target_dir" --bin raven-boot-attribution-dtrace-overlay -- \
        "$base" "$overlay" \
        "/usr/bin/dtrace-collector=$out/dtrace-collector:0755" \
        "/etc/services.d/dtrace-collector.toml=$here/collector.service.toml:0644" \
        "/etc/services.d/getty.toml=$here/getty.service.toml:0644"
    rm -f "$here/Cargo.lock"
}

input_digest() {
    {
        sha256sum "$here/build.sh" "$here/collector.service.toml" "$here/getty.service.toml" 2>/dev/null
        [ -f "$out/dtrace-collector" ] && sha256sum "$out/dtrace-collector"
        [ -f "$out/aarch64-initfs-overlay.img" ] && sha256sum "$out/aarch64-initfs-overlay.img"
    } | sha256sum | awk '{print $1}'
}

build_image() {
    cell=$1
    image=$out/aarch64-trace-$cell.img
    stamp=$image.commit
    overlay=
    if [ "$cell" = on ]; then
        overlay=$out/aarch64-initfs-overlay.img
    fi
    wanted="$(git rev-parse HEAD) $cmdline $cell $(input_digest)"
    if [ -f "$image" ] && [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$wanted" ]; then
        return 0
    fi
    if [ -n "$overlay" ]; then
        timeout 300 cargo xtask image --arch aarch64 --profile release \
            --initfs "$overlay" --cmdline "$cmdline" --output "$image"
    else
        timeout 600 cargo xtask image --arch aarch64 --profile release \
            --cmdline "$cmdline" --output "$image"
    fi
    printf '%s\n' "$wanted" >"$stamp"
}

if [ "$trace" = on ] || [ "$trace" = both ]; then
    build_collector
    build_base_initfs
    build_overlay
    build_image on
fi
if [ "$trace" = off ] || [ "$trace" = both ]; then
    build_image off
fi

printf 'boot-attribution-dtrace: built trace=%s out=%s\n' "$trace" "$out"
