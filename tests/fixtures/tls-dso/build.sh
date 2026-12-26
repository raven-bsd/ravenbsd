#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-TLS-DSO fixture:
#
#   /usr/libexec/libc-test  dynamic PIE, DT_NEEDED libplug.so (DT_RUNPATH /lib)
#   /usr/lib/libplug.so shared object with a general-dynamic TLS variable
#
# The libc-test profile stages exactly these two paths. Both objects carry a
# R_X86_64_TLSGD relocation and a __tls_get_addr call, so the guest exercises the
# loader's lazy DSO resolver rather than a static offset.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

mode=${1:-dso}
arch=${RAVEN_QT_ARCH:-${2:-x86_64}}
case $arch in
    x86_64) ;;
    aarch64) ;;
    *)
        printf 'tls-dso: skipped: arch %s is not this fixture\n' "$arch" >&2
        exit 77
        ;;
esac
case $mode in
    dso) source=tests/fixtures/tls-dso/main.c ;;
    lifetime) source=tests/fixtures/tls-dso/lifetime.c ;;
    *)
        printf 'tls-dso: unknown mode %s\n' "$mode" >&2
        exit 2
        ;;
esac
fp_flags="-mno-sse -mno-mmx -msoft-float"
linker_flavor=
if [ "$arch" = aarch64 ]; then
    fp_flags=-mgeneral-regs-only
    linker_flavor="-Wl,-m,aarch64linux"
fi

out=build/fixtures/tls-dso
mkdir -p "$out"

# Refresh the generated sysroot, the shared libc and the profile files. The shared helper
# tracks the libc crates, abi and crt but not libc/ravenlibc/ld, so relink explicitly before
# it stages the profile copies; otherwise a loader change is packed stale.
cargo xtask libc-pack --arch "$arch" >/dev/null
cargo xtask libc-link --arch "$arch" >/dev/null
sh tests/libc/target/build.sh dynamic "$arch" >/dev/null

sysroot=${RAVENLIBC_SYSROOT:-$root/build/$arch/sysroot}
for file in \
    "$sysroot/libexec/ld-elf.so.1" \
    "$sysroot/lib/libc.so.1" \
    "$sysroot/usr/lib/Scrt1.o" \
    "$sysroot/usr/lib/crti.o" \
    "$sysroot/usr/lib/crtn.o"; do
    if [ ! -f "$file" ]; then
        printf 'tls-dso: missing %s\n' "$file" >&2
        exit 1
    fi
done

CC=${CC:-clang}
if ! command -v "$CC" >/dev/null 2>&1; then
    printf 'tls-dso: %s not found\n' "$CC" >&2
    exit 1
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p' || true)
    if [ -n "$host" ]; then
        lld_dir=$(rustc --print sysroot 2>/dev/null)/usr/lib/rustlib/$host/bin/gcc-ld
        if [ -x "$lld_dir/ld.lld" ]; then
            PATH="$lld_dir:$PATH"
            export PATH
        fi
    fi
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    printf 'tls-dso: ld.lld not found\n' >&2
    exit 1
fi

readelf=${READELF:-}
if [ -z "$readelf" ]; then
    if command -v llvm-readelf >/dev/null 2>&1; then
        readelf=llvm-readelf
    else
        readelf=readelf
    fi
fi

fp_flags="-mno-sse -mno-mmx -msoft-float"

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIC \
    -I "$root/libc/ravenlibc/tests/c" -c tests/fixtures/tls-dso/lib.c -o "$out/lib.o"
"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Werror=implicit-function-declaration \
    -D__ravenbsd__=1 -D__unix__=1 $fp_flags -fPIE \
    -I "$root/libc/ravenlibc/tests/c" -c "$source" -o "$out/main.o"
"$CC" --target="$arch-unknown-ravenbsd" -c \
    "$root/tests/libc/target/tls-stub.s" -o "$out/tls-stub.o"

builtins=
if [ -f "$sysroot/usr/lib/libclang_rt.builtins.a" ]; then
    builtins=1
fi

"$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
    -shared -nostdlib -nostartfiles -Wl,-soname,libplug.so \
    -Wl,--image-base=0x200000 $linker_flavor \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
    "$out/lib.o" -o "$out/libplug.so"

if [ -n "$builtins" ]; then
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-rpath,/lib $linker_flavor \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        "$out/tls-stub.o" "$out/libplug.so" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc -lclang_rt.builtins \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
else
    "$CC" --target="$arch-unknown-ravenbsd" --sysroot="$sysroot" -fuse-ld=lld \
        -nostdlib -nostartfiles -pie -Wl,-dynamic-linker,/usr/libexec/ld-elf.so.1 \
        -Wl,--image-base=0x400000 -Wl,-rpath,/lib $linker_flavor \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 -Wl,--error-limit=0 \
        "$sysroot/usr/lib/Scrt1.o" "$sysroot/usr/lib/crti.o" "$out/main.o" \
        "$out/tls-stub.o" "$out/libplug.so" \
        -L"$sysroot/lib" -L"$sysroot/usr/lib" -lc \
        "$sysroot/usr/lib/crtn.o" -o "$out/libc-test"
fi

if ! "$readelf" -h "$out/libc-test" | grep -q 'Type:.*DYN'; then
    printf 'tls-dso: main is not ET_DYN\n' >&2
    exit 1
fi
if ! "$readelf" -l "$out/libc-test" |
    grep -q 'Requesting program interpreter: /usr/libexec/ld-elf.so.1'; then
    printf 'tls-dso: main has no PT_INTERP ld-elf.so.1\n' >&2
    exit 1
fi
if [ "$mode" = dso ]; then
    if ! "$readelf" -d "$out/libc-test" | grep -q 'NEEDED.*libplug.so'; then
        printf 'tls-dso: main does not need libplug.so\n' >&2
        exit 1
    fi
else
    if "$readelf" -d "$out/libc-test" | grep -q 'NEEDED.*libplug.so'; then
        printf 'tls-dso: lifetime must load libplug through dlopen\n' >&2
        exit 1
    fi
fi
if [ "$arch" = x86_64 ]; then
    if ! "$readelf" -r "$out/libplug.so" | grep -q 'R_X86_64_DTPMOD64'; then
        printf 'tls-dso: libplug.so has no R_X86_64_DTPMOD64 reference\n' >&2
        exit 1
    fi
    if ! "$readelf" -r "$out/libplug.so" | grep -q 'R_X86_64_DTPOFF64'; then
        printf 'tls-dso: libplug.so has no R_X86_64_DTPOFF64 reference\n' >&2
        exit 1
    fi
    if ! "$readelf" -r "$out/libplug.so" | grep -q '__tls_get_addr'; then
        printf 'tls-dso: libplug.so has no __tls_get_addr reference\n' >&2
        exit 1
    fi
else
    if ! "$readelf" -r "$out/libplug.so" | grep -q 'R_AARCH64_TLS'; then
        printf 'tls-dso: libplug.so has no dynamic TLS relocation\n' >&2
        exit 1
    fi
fi

cp "$out/libc-test" build/libc-test/libc-test
cp "$out/libplug.so" build/libc-test/libplug.so
printf 'tls-dso\n' > build/libc-test/stamp
