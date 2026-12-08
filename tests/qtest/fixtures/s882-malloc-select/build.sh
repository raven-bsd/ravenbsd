# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S882 allocator-selection fixture (`/init` and `/child`) and pack its initfs.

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
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        ;;
    *)
        echo "s882-malloc-select fixture: unsupported arch $arch" >&2
        exit 2
        ;;
esac

out=build/fixtures/s882-malloc-select
target_dir=$root/build/qtest/s882-malloc-select-target
archive=$root/build/$arch/libc.a
mkdir -p "$out"

if [ ! -f "$archive" ] ||
    [ -n "$(find "$root/libc/ravenlibc" -name '*.rs' -newer "$archive" -print -quit)" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

# The fixture links libc.a through RUSTFLAGS, which cargo does not track as an input; rebuild the
# fixture target tree so a rebuilt archive always relinks the fixture.
rm -rf "$target_dir"

RUSTFLAGS="$rustflags -C link-arg=-L$root/build/$arch -C link-arg=-lc" \
    CARGO_TARGET_DIR="$target_dir" \
    cargo build --manifest-path tests/qtest/fixtures/s882-malloc-select/Cargo.toml \
    --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-s882-malloc-init" \
    "/child=$target_dir/$target/release/raven-s882-malloc-child"
