#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
out=build/fixtures/rump-nic
mkdir -p "$out"
sh addons/drivers/rump/build.sh
sh tests/fixtures/b12b-net/build.sh
cargo xtask initfs --arch x86_64 --profile net-b-test >/dev/null
cargo build -q -p raven-b70-overlay
target_dir=${CARGO_TARGET_DIR:-$root/target}
package=build/rump-host
set --
if [ "${RAVEN_RUMP_DYNAMIC:-0}" = 1 ]; then
    package=$package-dynamic
    libc_dir=${RAVEN_LIBC_DIR:-$root/build/x86_64}
    set -- "/usr/lib/libc.so.1=$libc_dir/libc.so.1" \
        "/usr/libexec/ld-elf.so.1=$libc_dir/ld-elf.so.1"
fi
"$target_dir/debug/raven-b70-overlay" build/x86_64/initfs.img "$out/initfs.img" \
    "/sbin/rump-host=$root/$package/bin/rump-host" \
    "/etc/drivers.toml=$root/tests/rump-host/nic/drivers.conf" \
    "/etc/services.d/devd.toml=$root/tests/fixtures/virtio-net/devd.manifest" "$@"
