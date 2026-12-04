#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K432 test image: the release image with the test-only netd `tx-debug`
# manifest and a private static network drop-in.  The product binaries and the
# OpenSSH add-on are unchanged.
#
# Usage: sh tests/ssh/trace/build.sh

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

image=${RAVEN_K432_IMAGE:-build/ssh/trace/k432.img}
out=$(dirname "$image")
mkdir -p "$out"

echo "k432-build: OpenSSH add-on"
timeout 300 sh addons/ssh/build.sh

echo "k432-build: release initfs"
timeout 900 cargo xtask initfs --arch x86_64 --profile release

echo "k432-build: overlay the test-only netd and network drop-ins"
timeout 120 cargo build -q -p raven-b70-overlay
overlay=target/debug/raven-b70-overlay
extra=
if [ "${RAVEN_K432_DEBUG3:-0}" = 1 ]; then
    extra="/etc/ssh/sshd_config=$root/tests/ssh/trace/sshd_config"
fi
# shellcheck disable=SC2086
timeout 180 "$overlay" build/x86_64/initfs.img "$out/initfs.img" \
    "/etc/services.d/netd.toml=$root/tests/ssh/trace/netd-tx-debug.toml" \
    "/etc/raven/conf.d/network.toml=$root/tests/ssh/trace/network-static.toml" \
    $extra

echo "k432-build: image"
timeout 900 cargo xtask image --arch x86_64 --profile release \
    --initfs "$out/initfs.img" --cmdline "console=ttyS0 test-exit=1" --output "$image"

sha256sum "$image" > "$image.sha256"
git rev-parse HEAD > "$image.tree"
echo "k432-build: image=$image sha256=$(cut -d' ' -f1 "$image.sha256") tree=$(cat "$image.tree")"
