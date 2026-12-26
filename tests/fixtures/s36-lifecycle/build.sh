#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S36 lifecycle fixture and pack build/fixtures/s36-lifecycle/initfs.img.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"
mode=${1:-lifecycle}

out=build/fixtures/s36-lifecycle
mkdir -p "$out"
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/tests/fixtures/s36-lifecycle/linker.ld" \
    cargo build -p raven-s36-lifecycle --target x86_64-unknown-none --release

# The mapcheck row must run the vfsd built from this tree. The base initfs below can be a cache
# whose /usr/libexec/vfsd predates the pager-region retire; build the current vfsd and overlay it, so the
# row cannot silently test a stale server. The release build matches the shipped server and keeps
# the 1000-cycle close loop fast enough for the steady-state sample.
RUSTFLAGS="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld" \
    cargo build -p raven-vfsd --target x86_64-unknown-none --release
vfsd=$root/target/x86_64-unknown-none/release/raven-vfsd
[ -f "$vfsd" ] || {
    echo "s36-lifecycle: missing fresh vfsd $vfsd" >&2
    exit 1
}

# The vfsd map row needs the scheme servers (vfsd, ramfsd, initfsd, ptyd) and the service
# supervisor, not the full release image. Prefer a shared build/<arch> image that already carries
# vfsd; otherwise build the shell profile, which stages those servers without the sshd add-on.
base=build/x86_64/initfs.img
# The pager case measures tmpfs lifetime under the shell service set. Never
# borrow a release or another fixture's service plan or external disk.
if [ "$mode" = pager ] || ! strings "$base" 2>/dev/null | grep -q '/usr/libexec/vfsd'; then
    # Release user programs keep the shell base small; the profile still has no sshd.
    RAVEN_USER_RELEASE=1 cargo xtask initfs --arch x86_64 --profile shell
    base=build/x86_64/initfs.img
fi
cargo build -q -p raven-b70-overlay
overlay=${CARGO_TARGET_DIR:-target}/debug/raven-b70-overlay
if [ "$mode" = "pager" ]; then
    # S167 C18: the same binary runs only the pager lifetime rows under a different service.
    "$overlay" "$base" "$out/pager-initfs.img" \
        "/usr/libexec/vfsd=$vfsd:0755" \
        "/usr/bin/pager-lifetime=$root/target/x86_64-unknown-none/release/raven-s36-lifecycle:0755" \
        "/etc/services.d/pager-lifetime.toml=$root/tests/fixtures/s36-lifecycle/pager-lifetime.service.toml:0644" \
        "/etc/svcd.conf=$root/tests/fixtures/s36-lifecycle/pager-lifetime.svcd.conf:0644"
elif [ "$mode" = "c16" ]; then
    # S169: the same binary runs only the C16 termination rows, so an unrelated red lifecycle
    # row cannot mask the contract evidence.
    "$overlay" "$base" "$out/c16-initfs.img" \
        "/usr/libexec/vfsd=$vfsd:0755" \
        "/usr/bin/s36-lifecycle=$root/target/x86_64-unknown-none/release/raven-s36-lifecycle:0755" \
        "/usr/bin/c16-marker=$root/tests/fixtures/s36-lifecycle/c16.marker:0644" \
        "/etc/services.d/s36-lifecycle.toml=$root/tests/fixtures/s36-lifecycle/s36.service.toml:0644" \
        "/etc/svcd.conf=$root/tests/fixtures/s36-lifecycle/s36.svcd.conf:0644"
else
    "$overlay" "$base" "$out/initfs.img" \
        "/usr/libexec/vfsd=$vfsd:0755" \
        "/usr/bin/s36-lifecycle=$root/target/x86_64-unknown-none/release/raven-s36-lifecycle:0755" \
        "/etc/services.d/s36-lifecycle.toml=$root/tests/fixtures/s36-lifecycle/s36.service.toml:0644" \
        "/etc/svcd.conf=$root/tests/fixtures/s36-lifecycle/s36.svcd.conf:0644"
fi
