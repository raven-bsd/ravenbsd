#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Stage the Pi 4 E-Ink user binaries from the pinned ravenbsd-rpi source revision.
#
# The image profile stages build/fixtures/einkd-image/{einkd,spi0d,manifest}, never a prebuilt
# path in the BSP checkout. This script extracts the recorded revision with `git archive`, builds
# the two target binaries from that source, and writes a manifest with the BSP revision, tree and
# the SHA-256 of each staged binary. `--check` re-verifies the manifest against the staged bytes
# and the pin. A missing revision, a changed tree or a hash mismatch is a hard failure, so the
# image build fails instead of staging an unbound binary.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd -P)
cd "$root"

. "$root/scripts/pi4-eink-revision.env"

out=$root/build/fixtures/einkd-image
stage=$root/build/pi4-eink-source
target=aarch64-unknown-none-softfloat
bsp=${RAVENBSD_RPI:-$root/../ravenbsd-rpi}

fail() {
    printf 'einkd-image: %s\n' "$*" >&2
    exit 1
}

manifest_field() {
    field=$1
    sed -n "s/^${field}=//p" "$out/manifest"
}

verify_staged() {
    [ -f "$out/manifest" ] || fail "missing manifest: $out/manifest"
    [ -f "$out/einkd" ] || fail "missing staged binary: $out/einkd"
    [ -f "$out/spi0d" ] || fail "missing staged binary: $out/spi0d"
    recorded_revision=$(manifest_field bsp_revision)
    [ "$recorded_revision" = "$RAVENBSD_EINK_REVISION" ] ||
        fail "manifest revision $recorded_revision does not match the pin $RAVENBSD_EINK_REVISION"
    recorded_tree=$(manifest_field bsp_tree)
    [ "$recorded_tree" = "$RAVENBSD_EINK_TREE" ] ||
        fail "manifest tree $recorded_tree does not match the pin $RAVENBSD_EINK_TREE"
    for name in einkd spi0d; do
        expected=$(manifest_field "${name}_sha256")
        actual=$(sha256sum "$out/$name" | cut -d' ' -f1)
        [ -n "$expected" ] || fail "manifest has no ${name}_sha256"
        [ "$actual" = "$expected" ] ||
            fail "$name hash $actual does not match the manifest $expected"
    done
    printf 'einkd-image: verified revision=%s tree=%s einkd=%s spi0d=%s\n' \
        "$recorded_revision" "$recorded_tree" \
        "$(manifest_field einkd_sha256)" "$(manifest_field spi0d_sha256)"
}

case "${1:-}" in
    --check)
        [ "$#" -eq 1 ] || fail "usage: $0 [--check]"
        verify_staged
        exit 0
        ;;
    "")
        ;;
    *)
        fail "usage: $0 [--check]"
        ;;
esac

[ -f "$bsp/Cargo.toml" ] ||
    fail "ravenbsd-rpi checkout not found at $bsp (set RAVENBSD_RPI)"
git -C "$bsp" cat-file -e "$RAVENBSD_EINK_REVISION^{commit}" 2>/dev/null ||
    fail "pinned ravenbsd-rpi revision $RAVENBSD_EINK_REVISION is not in $bsp"
actual_tree=$(git -C "$bsp" rev-parse "$RAVENBSD_EINK_REVISION^{tree}")
[ "$actual_tree" = "$RAVENBSD_EINK_TREE" ] ||
    fail "ravenbsd-rpi revision $RAVENBSD_EINK_REVISION has tree $actual_tree, expected $RAVENBSD_EINK_TREE"

command -v rustup >/dev/null 2>&1 || fail "rustup is not installed"
rustup target list --installed | grep -qx "$target" ||
    fail "target $target is not installed"

# Build only the recorded source, never the BSP working tree or its build/ directory. The
# extracted tree keeps the BSP layout so the app path dependencies (../../../ravenbsd) resolve to
# this checkout through the sibling symlink.
rm -rf "$stage" "$out"
mkdir -p "$stage/ravenbsd-rpi" "$out"
git -C "$bsp" archive "$RAVENBSD_EINK_REVISION" | tar -x -C "$stage/ravenbsd-rpi"
ln -s "$root" "$stage/ravenbsd"

printf 'einkd-image: building %s %s from %s\n' "$target" "$RAVENBSD_EINK_REVISION" "$bsp"
cargo build \
    --manifest-path "$stage/ravenbsd-rpi/Cargo.toml" \
    -p einkd -p spi0d \
    --release --target "$target" --target-dir "$stage/target"

cp "$stage/target/$target/release/einkd" "$out/einkd"
cp "$stage/target/$target/release/spi0d" "$out/spi0d"

einkd_sha=$(sha256sum "$out/einkd" | cut -d' ' -f1)
spi_sha=$(sha256sum "$out/spi0d" | cut -d' ' -f1)
product_commit=$(git -C "$root" rev-parse HEAD 2>/dev/null || printf 'unknown')
{
    printf 'bsp_revision=%s\n' "$RAVENBSD_EINK_REVISION"
    printf 'bsp_tree=%s\n' "$RAVENBSD_EINK_TREE"
    printf 'product_commit=%s\n' "$product_commit"
    printf 'einkd_sha256=%s\n' "$einkd_sha"
    printf 'spi0d_sha256=%s\n' "$spi_sha"
} > "$out/manifest"

verify_staged
printf 'einkd-image: staged %s/einkd\n' "$out"
printf 'einkd-image: staged %s/spi0d\n' "$out"
printf 'einkd-image: staged %s/manifest\n' "$out"
