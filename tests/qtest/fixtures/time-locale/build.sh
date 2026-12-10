#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S1013 time-locale initfs: the C probe linked against this tree's libc, the
# minimal service set, the installed en_US.UTF-8 data, the synthetic zz_ZZ numeric category
# and a one-shot service that runs the probe. RAVEN_QT_ARCH selects x86_64 (default) or
# aarch64.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64)
        target=x86_64-unknown-none
        rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
        linker_script=$root/tests/libc/target/x86_64.ld
        linker_flavor=
        fp_flags="-mno-sse -mno-mmx -msoft-float"
        ;;
    aarch64)
        target=aarch64-unknown-none-softfloat
        rustflags="-C relocation-model=static -C force-frame-pointers=yes -C link-arg=-T$root/userland/linker/aarch64.ld"
        linker_script=$root/userland/linker/aarch64.ld
        linker_flavor="-Wl,-m,aarch64linux"
        fp_flags=-mgeneral-regs-only
        ;;
    *)
        echo "time-locale fixture: unsupported architecture $arch" >&2
        exit 1
        ;;
esac
target_dir=${CARGO_TARGET_DIR:-target}
out=build/fixtures/time-locale
mkdir -p "$out"

cargo xtask libc-pack --arch "$arch"
sysroot=$root/build/$arch/sysroot
for file in "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtn.o" "$sysroot/usr/lib/libc.a"; do
    [ -e "$file" ] || {
        echo "time-locale fixture: missing $file" >&2
        exit 1
    }
done

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    echo "time-locale fixture: $CC not found" >&2
    exit 1
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags \
    -I "$root/libc/ravenlibc/tests/c" \
    -c "$root/tests/qtest/fixtures/time-locale/time-locale.c" \
    -o "$out/time-locale.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi
if [ -n "$builtins" ]; then
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
        "$sysroot/usr/lib/crtbegin.o" "$out/time-locale.o" \
        -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/time-locale"
else
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld $linker_flavor \
        -nostdlib -nostartfiles -static -T"$linker_script" \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
        "$sysroot/usr/lib/crtbegin.o" "$out/time-locale.o" \
        -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtend.o" "$sysroot/usr/lib/crtn.o" -o "$out/time-locale"
fi

RUSTFLAGS="$rustflags" cargo build -q -p raven-init -p raven-logd -p raven-sysd \
    -p raven-randd -p raven-zerod -p raven-nulld -p raven-initfsd -p raven-ramfsd \
    -p raven-vfsd -p raven-consd --target "$target" --release

locale_data=libc/ravenlibc/crates/raven-libc-locale/data/en_US.UTF-8
cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    "/init=$target_dir/$target/release/raven-init:0755" \
    "/bin/time-locale=$out/time-locale:0755" \
    "/sbin/logd=$target_dir/$target/release/raven-logd:0755" \
    "/sbin/sysd=$target_dir/$target/release/raven-sysd:0755" \
    "/sbin/randd=$target_dir/$target/release/raven-randd:0755" \
    "/sbin/zerod=$target_dir/$target/release/raven-zerod:0755" \
    "/sbin/nulld=$target_dir/$target/release/raven-nulld:0755" \
    "/sbin/initfsd=$target_dir/$target/release/raven-initfsd:0755" \
    "/sbin/ramfsd=$target_dir/$target/release/raven-ramfsd:0755" \
    "/sbin/vfsd=$target_dir/$target/release/raven-vfsd:0755" \
    "/sbin/consd=$target_dir/$target/release/raven-consd:0755" \
    "/etc/services.d/logd.toml=$root/etc/services.d/logd.toml:0644" \
    "/etc/services.d/sysd.toml=$root/etc/services.d/sysd.toml:0644" \
    "/etc/services.d/randd.toml=$root/etc/services.d/randd.toml:0644" \
    "/etc/services.d/zerod.toml=$root/etc/services.d/zerod.toml:0644" \
    "/etc/services.d/nulld.toml=$root/etc/services.d/nulld.toml:0644" \
    "/etc/services.d/initfsd.toml=$root/etc/services.d/initfsd.toml:0644" \
    "/etc/services.d/ramfsd.toml=$root/etc/services.d/ramfsd.toml:0644" \
    "/etc/services.d/vfsd.toml=$root/etc/services.d/vfsd.toml:0644" \
    "/etc/services.d/consd.toml=$root/etc/services.d/consd.toml:0644" \
    "/etc/services.d/time-locale.toml=$root/tests/qtest/fixtures/time-locale/time-locale.toml:0644" \
    "/etc/svcd.conf=$root/tests/qtest/fixtures/time-locale/svcd.conf:0644" \
    "/etc/mounts=$root/etc/mounts:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_CTYPE=$root/$locale_data/LC_CTYPE:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_NUMERIC=$root/$locale_data/LC_NUMERIC:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_TIME=$root/$locale_data/LC_TIME:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_COLLATE=$root/$locale_data/LC_COLLATE:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_MONETARY=$root/$locale_data/LC_MONETARY:0644" \
    "/usr/share/locale/en_US.UTF-8/LC_MESSAGES=$root/$locale_data/LC_MESSAGES:0644" \
    "/usr/share/locale/zz_ZZ/LC_NUMERIC=$root/tests/qtest/fixtures/time-locale/zz_ZZ/LC_NUMERIC:0644"
