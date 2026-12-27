#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Source preflight for the Pi 4 SD network launch/readiness chain.
# It reads the repository profile and driver table, never a board log.
#
# Usage: tests/fixtures/pi4-net/check-chain.sh
#
# Exit 0 only when devd owns the single GENET launch, the driver selects the
# platform handle slots, netd waits for scheme:nic, and the DTB/driver tables are
# declared in the SD profile. make verify checks the actual image bytes.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

profile=profiles/pi4-rootfs.toml
fragments=profiles/pi4-rootfs.d
drivers=userland/init/pi4-rootfs-drivers.conf
devd_manifest="$fragments/devd.manifest"
genet_manifest=profiles/pi4-release.d/genet.manifest
netd_manifest=profiles/pi4-release.d/netd.manifest
userspace="$fragments/20-userspace.toml"
storage="$fragments/20-storage.toml"
dtb="$fragments/50-dtb.toml"

fail=0
say() { printf 'PI4-NET-CHAIN: %s\n' "$1"; }

[ -f "$profile" ] || { say "FAIL missing $profile"; exit 1; }
[ -f "$devd_manifest" ] || { say "FAIL missing $devd_manifest"; exit 1; }
[ -f "$genet_manifest" ] || { say "FAIL missing $genet_manifest"; exit 1; }
[ -f "$netd_manifest" ] || { say "FAIL missing $netd_manifest"; exit 1; }
[ -f "$drivers" ] || { say "FAIL missing $drivers"; exit 1; }
for source in "$devd_manifest" "$netd_manifest" "$genet_manifest" \
    build/rump-host-aarch64-genet-dynamic/bin/rump-host; do
    grep -Fxq "src = \"$source\"" "$userspace" || { say "FAIL missing $source"; exit 1; }
done

devd_ok=0
devd_args=$(grep '^args = ' "$devd_manifest" || true)
if printf '%s\n' "$devd_args" | grep -Fq '"dtb"' \
    && printf '%s\n' "$devd_args" | grep -Fq '"launch"'; then
    say "devd_args=dtb,launch"
    devd_ok=1
else
    say "devd_args=missing"
    fail=1
fi

genet_block=$(sed -n '/^name = "genet"/,/^$/p' "$drivers")
genet_args=$(printf '%s\n' "$genet_block" | grep '^args = ' || true)
if printf '%s\n' "$genet_args" | grep -Fq '"slots=platform"'; then
    say "genet_driver=slots=platform"
else
    say "genet_driver=missing-slots=platform"
    fail=1
fi

genet_exec=$(printf '%s\n' "$genet_block" | grep -F 'exec = "/usr/libexec/genet"' || true)
devd_launch=0
if [ "$devd_ok" -eq 1 ] && [ -n "$genet_exec" ] &&
    [ "$(grep -Fxc 'name = "genet"' "$drivers")" -eq 1 ] &&
    [ "$(grep -Fxc 'path = "/usr/libexec/genet"' "$userspace")" -eq 1 ]; then
    devd_launch=1
fi

svcd_launch=0
if grep -Fq 'src = "profiles/pi4-release.d/genet.manifest"' "$userspace" \
    && grep -Fq 'exec = "/usr/libexec/genet"' "$genet_manifest" \
    && ! grep -Eq '^enable = false$' "$genet_manifest"; then
    svcd_launch=1
fi
genet_launchers=$((devd_launch + svcd_launch))
say "genet_launchers=$genet_launchers"
if [ "$devd_launch" -ne 1 ] || [ "$svcd_launch" -ne 0 ]; then
    say "FAIL incorrect genet launch (devd=$devd_launch svcd=$svcd_launch)"
    fail=1
fi

netd_needs=$(grep '^needs = ' "$netd_manifest" || true)
if printf '%s\n' "$netd_needs" | grep -Fq '"scheme:nic"' &&
    grep -Fxq 'args = ["netd", "nic", "dhcp-first"]' "$netd_manifest"; then
    say "netd_needs=scheme:nic"
else
    say "netd_needs=missing-scheme:nic"
    fail=1
fi

if grep -Fq 'path = "/etc/pi4.dtb"' "$dtb"; then
    say "dtb_staged=yes"
else
    say "dtb_staged=no"
    fail=1
fi

if grep -Fxq "src = \"$drivers\"" "$storage" &&
    grep -Fxq 'path = "/etc/drivers.toml"' "$storage"; then
    say "drivers_staged=yes"
else
    say "drivers_staged=no"
    fail=1
fi

if [ "$fail" -ne 0 ]; then
    say "FAIL"
    exit 1
fi

say "PASS"
