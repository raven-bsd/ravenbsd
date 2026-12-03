#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K661 dtrace diagnostic probe and stage it where the `dtrace-diag`
# profile expects it (`build/fixtures/dtrace-diag/probe`). The image builder's
# `ensure_fixtures` hook runs this script when the staged file is missing.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

out=build/fixtures/dtrace-diag
mkdir -p "$out"
arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        ;;
    *)
        echo "dtrace-diag probe: only x86_64 is supported" >&2
        exit 1
        ;;
esac
manifest=tests/fixtures/dtrace-diag/Cargo.toml
target_dir=${CARGO_TARGET_DIR:-target}

RUSTFLAGS="$rustflags" \
    cargo build --manifest-path "$manifest" --target-dir "$target_dir" \
    -p raven-dtrace-diag-probe --target "$target" --release

cp "$target_dir/$target/release/raven-dtrace-diag-probe" "$out/probe"

# The fixture is a standalone package; its generated lockfile is not part of the tree.
rm -f tests/fixtures/dtrace-diag/Cargo.lock
