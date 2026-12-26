#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-143: build the minimal sshd daemon-rexec reproducer image. It stages the
# release initfs with the unmodified upstream sshd and one test-only probe. The
# probe starts `sshd -d` and `sshd -D` itself, reads the first banner bytes of
# each accepted loopback connection and prints them through the kernel debug
# writer. No product behaviour is changed by this fixture.

set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

for file in build/ssh/x86_64/bin/sshd build/ssh/x86_64/libexec/sshd-session \
    build/ssh/x86_64/libexec/sshd-auth; do
    if [ ! -x "$file" ]; then
        echo "ssh-daemon: missing $file; run sh addons/ssh/build.sh" >&2
        exit 2
    fi
done

# The shared build/<arch>/initfs.img is addressed by path only; another lane may
# leave the base profile there. This fixture needs the release profile (sshd,
# ptyd, the SSH host-key service) and it must carry the sshd binaries built from
# the current tree, so rebuild when the staging is missing or older.
reinit=0
if ! strings build/x86_64/initfs.img 2>/dev/null | grep -q '/etc/services.d/ptyd.toml'; then
    reinit=1
fi
for file in build/ssh/x86_64/bin/sshd build/ssh/x86_64/libexec/sshd-session \
    build/ssh/x86_64/libexec/sshd-auth; do
    if [ "$file" -nt build/x86_64/initfs.img ]; then
        reinit=1
    fi
done
if [ "$reinit" -eq 1 ]; then
    echo "ssh-daemon: rebuilding the release initfs" >&2
    cargo xtask initfs --arch x86_64 --profile release
fi

out=build/fixtures/ssh-daemon
mkdir -p "$out"

sysroot=build/ssh/x86_64/sysroot
if [ ! -f "$sysroot/usr/lib/libc.a" ]; then
    sysroot=build/x86_64/sysroot
fi
for file in crt1.o crti.o crtn.o libc.a libclang_rt.builtins.a; do
    if [ ! -f "$sysroot/usr/lib/$file" ]; then
        echo "ssh-daemon: missing $sysroot/usr/lib/$file (run sh addons/ssh/build.sh)" >&2
        exit 2
    fi
done

find_lld() {
    if command -v ld.lld >/dev/null 2>&1; then
        return 0
    fi
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    [ -n "$host" ] || return 1
    directory=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
    [ -x "$directory/ld.lld" ] || return 1
    PATH="$directory:$PATH"
    export PATH
}
find_lld || {
    echo "ssh-daemon: ld.lld is required (host PATH or the Rust toolchain)" >&2
    exit 2
}

clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -D__ravenbsd__=1 -D__unix__=1 -fno-stack-protector -std=gnu11 -O1 \
    -Wall -Wextra -c tests/fixtures/ssh-daemon/probe.c -o "$out/probe.o"
clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -Ttests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/probe.o" \
    -L"$sysroot/usr/lib" -Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack \
    -Wl,-z,retpolineplt -pie -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/probe"

clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" \
    -D__ravenbsd__=1 -D__unix__=1 -fno-stack-protector -std=gnu11 -O1 \
    -Wall -Wextra -c tests/fixtures/ssh-daemon/askpass.c -o "$out/askpass.o"
clang --target=x86_64-unknown-ravenbsd --sysroot="$sysroot" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -Ttests/libc/target/x86_64.ld \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" "$out/askpass.o" \
    -L"$sysroot/usr/lib" -Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack \
    -Wl,-z,retpolineplt -pie -lc -lclang_rt.builtins \
    "$sysroot/usr/lib/crtn.o" -o "$out/askpass"

cargo build -q -p raven-b70-overlay
overlay=${CARGO_TARGET_DIR:-target}/debug/raven-b70-overlay
"$overlay" build/x86_64/initfs.img "$out/initfs.img" \
    "/usr/bin/sshd-daemon-probe=$out/probe:0755" \
    "/usr/bin/sshd-daemon-askpass=$out/askpass:0755"

image=$out/ssh-daemon.img
if [ ! -f "$image" ] || [ "$out/initfs.img" -nt "$image" ]; then
    cargo xtask image --arch x86_64 --profile release \
        --initfs "$out/initfs.img" --output "$image"
fi

echo "ssh-daemon: image $image"
