#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Stage the pinned ravenbsd-rpi eink crate and build the fake-panel fixture.
#
# `--stage` only extracts the recorded BSP source under build/fixtures/einkd-panel/bsp so a host
# `cargo nextest` run can compile the fixture without a target build. The default mode also
# builds the aarch64 `/init` binary and packs build/fixtures/einkd-panel/initfs.img for the
# `einkd-panel` qtest. No SPI device and no panel are opened.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd -P)
cd "$root"

. "$root/scripts/pi4-eink-revision.env"

out=$root/build/fixtures/einkd-panel
bsp=${RAVENBSD_RPI:-$root/../ravenbsd-rpi}
target=aarch64-unknown-none-softfloat

fail() {
    printf 'einkd-panel: %s\n' "$*" >&2
    exit 1
}

stage_source() {
    [ -f "$bsp/Cargo.toml" ] ||
        fail "ravenbsd-rpi checkout not found at $bsp (set RAVENBSD_RPI)"
    git -C "$bsp" cat-file -e "$RAVENBSD_EINK_REVISION^{commit}" 2>/dev/null ||
        fail "pinned ravenbsd-rpi revision $RAVENBSD_EINK_REVISION is not in $bsp"
    actual_tree=$(git -C "$bsp" rev-parse "$RAVENBSD_EINK_REVISION^{tree}")
    [ "$actual_tree" = "$RAVENBSD_EINK_TREE" ] ||
        fail "ravenbsd-rpi revision $RAVENBSD_EINK_REVISION has tree $actual_tree, expected $RAVENBSD_EINK_TREE"

    rm -rf "$out/bsp"
    mkdir -p "$out/bsp"
    git -C "$bsp" archive "$RAVENBSD_EINK_REVISION" crates/eink | tar -x -C "$out/bsp"
    {
        printf '# SPDX-License-Identifier: BSD-3-Clause\n'
        printf '# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors\n'
        printf '[workspace]\n'
        printf 'resolver = "2"\n'
        printf 'members = ["crates/eink"]\n'
        printf '\n'
        printf '[workspace.lints.rust]\n'
        printf 'unsafe_code = "forbid"\n'
    } > "$out/bsp/Cargo.toml"
    printf 'einkd-panel: staged %s/crates/eink from %s\n' "$out/bsp" "$RAVENBSD_EINK_REVISION"
}

case "${1:-}" in
    --stage)
        [ "$#" -eq 1 ] || fail "usage: $0 [--stage]"
        stage_source
        exit 0
        ;;
    "")
        ;;
    *)
        fail "usage: $0 [--stage]"
        ;;
esac

stage_source

command -v rustup >/dev/null 2>&1 || fail "rustup is not installed"
rustup target list --installed | grep -qx "$target" ||
    fail "target $target is not installed"

linker=$root/userland/linker/aarch64.ld
[ -f "$linker" ] || fail "missing aarch64 linker script: $linker"
rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$linker"

RUSTFLAGS="$rustflags" cargo build \
    --manifest-path "$root/tests/fixtures/einkd-panel/Cargo.toml" \
    --target "$target" --target-dir "$out/target" --release --bin einkd-panel

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$out/target/$target/release/einkd-panel"

# The fixture is a standalone package; its generated lockfile is not part of the tree.
rm -f "$root/tests/fixtures/einkd-panel/Cargo.lock"
printf 'einkd-panel: staged %s/initfs.img\n' "$out"
