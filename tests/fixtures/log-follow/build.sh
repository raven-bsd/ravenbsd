#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=build/fixtures/log-follow
mkdir -p "$out"
target=aarch64-unknown-none-softfloat
dir=${CARGO_TARGET_DIR:-target}/$target/release
src=tests/fixtures/log-follow
RUSTFLAGS="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld" \
    cargo build --release --target "$target" -p raven-init -p raven-logd -p raven-syslogd \
        -p raven-initfsd -p raven-ramfsd -p raven-vfsd -p raven-log-follow
for service in logd initfsd ramfsd; do
    set -- "$@" "/usr/libexec/$service=$dir/raven-$service" \
        "/etc/services.d/$service.toml=etc/services.d/$service.toml"
done
for service in vfsd prepare syslogd check; do
    set -- "$@" "/etc/services.d/$service.toml=$src/$service.toml"
done
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" "/init=$dir/raven-init" "/usr/libexec/vfsd=$dir/raven-vfsd" \
    "/usr/libexec/syslogd=$dir/syslogd" "/usr/libexec/probe=$dir/raven-log-follow" \
    "/etc/mounts=$src/mounts" "/etc/svcd.conf=tests/fixtures/service-restart/svcd.conf" "$@"
