#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        flags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        flags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *) exit 2 ;;
esac
out=build/fixtures/dtrace-request-storage-$arch
if [ "${RAVEN_DTRACE_DISK:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-disk-$arch
fi
if [ "${RAVEN_DTRACE_PAGER:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-pager-$arch
fi
if [ "${RAVEN_DTRACE_PAGER_FAIL:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-pager-failed-$arch
fi
if [ "${RAVEN_DTRACE_PAGER_JOIN:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-pager-joined-$arch
fi
if [ "${RAVEN_DTRACE_MATRIX:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-matrix-$arch
fi
if [ "${RAVEN_DTRACE_FORWARD:-0}" = 1 ]; then
    out=build/fixtures/dtrace-request-forward-$arch
fi
mkdir -p "$out"
target_dir=${CARGO_TARGET_DIR:-target}
RUSTFLAGS="$flags" cargo build --manifest-path tests/fixtures/dtrace-request/Cargo.toml \
    --target-dir "$target_dir" --target "$target" --release \
    --bin dtrace-request-storage --bin dtrace-request-ufs --bin dtrace-request-client
RUSTFLAGS="$flags" cargo build -p raven-dtrace -p raven-initfsd -p raven-blockd -p raven-vfsd \
    --target "$target" --release
if [ "${RAVEN_DTRACE_DISK:-0}" = 1 ]; then
    RUSTFLAGS="$flags" cargo build -p raven-pcid -p raven-devd -p virtio-blk \
        --target "$target" --release
fi
gzip -dc tests/ufs-vectors/golden/ufs2-b4096.img.gz > "$out/ufs.img"
if [ "${RAVEN_DTRACE_FORWARD:-0}" = 1 ]; then
    truncate -s 0 "$out/pages"
    for pair in 0:A 1:B 2:C 3:D; do
        printf '%s' "${pair#*:}" | dd of="$out/pages" bs=4096 seek="${pair%:*}" conv=notrunc status=none
    done
    for file in cancel restart; do
        cargo run -q -p ufs-inject -- "$out/ufs.img" put "$out/pages" "/$file.bin"
    done
fi
if [ "${RAVEN_DTRACE_MATRIX:-0}" = 1 ]; then
    printf '0123456789' > "$out/known-bytes"
    for file in held completed service foreign cancelled overflow recovery; do
        cargo run -q -p ufs-inject -- "$out/ufs.img" put "$out/known-bytes" "/$file.txt"
    done
fi
cargo run -q -p raven-k54-mkimage -- "$out/ufs.img" "$out/blockd.img"
cat > "$out/mounts" <<'EOF'
/ initfs:
/mnt ufs:
EOF
set -- \
    "/etc/blockd.img=$out/blockd.img:0644"
if [ "${RAVEN_DTRACE_MATRIX:-0}" = 1 ]; then
    set -- "$@" "/matrix-mode=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_OVERFLOW:-0}" = 1 ]; then
    set -- "$@" "/matrix-overflow=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_PAGER:-0}" = 1 ]; then
    set -- "$@" "/pager-mode=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_PAGER_FAIL:-0}" = 1 ]; then
    set -- "$@" "/pager-fail-mode=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_PAGER_JOIN:-0}" = 1 ]; then
    set -- "$@" "/pager-join-mode=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_FORWARD:-0}" = 1 ]; then
    set -- "$@" "/pager-forward-mode=$out/mounts:0644"
fi
if [ "${RAVEN_DTRACE_DISK:-0}" = 1 ]; then
    set -- "$@" \
        "/pcid=$target_dir/$target/release/raven-pcid:0755" \
        "/devd=$target_dir/$target/release/raven-devd:0755" \
        "/usr/libexec/virtio-blk=$target_dir/$target/release/virtio-blk:0755" \
        "/etc/drivers.toml=etc/drivers.toml:0644"
fi
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/dtrace-request-storage:0755" \
    "/provider=$target_dir/$target/release/dtrace-request-ufs:0755" \
    "/client=$target_dir/$target/release/dtrace-request-client:0755" \
    "/dtrace=$target_dir/$target/release/raven-dtrace:0755" \
    "/initfsd=$target_dir/$target/release/raven-initfsd:0755" \
    "/blockd=$target_dir/$target/release/raven-blockd:0755" \
    "/vfsd=$target_dir/$target/release/raven-vfsd:0755" \
    "/etc/mounts=$out/mounts:0644" \
    "$@"
