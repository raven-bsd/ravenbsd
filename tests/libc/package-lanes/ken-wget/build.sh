#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K656: build exactly one lane package, wget, against the Raven sysroot built
# from this exact checkout. Every invocation of the pinned K600 harness builds
# one named package; no --all, subset or multi-name call.
#
#   sh tests/libc/package-lanes/ken-wget/build.sh
#
# Before the package build the script links the lane C probe, which names the
# five residual symbols wget's configure probes: __freading, __fsetlocking,
# fpurge, posix_spawn_file_actions_addchdir and wmempcpy. Set K656_PROBE_ONLY=1
# to build the sysroot and run only that probe.
#
# Inputs:
#   K656_ARCH         target architecture (default x86_64)
#   K656_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K656_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K656_WORLD        lane world manifest (default: world.ken-wget.toml)
#   K656_OUT          private package build tree
#   K656_RESULTS      libc-world results directory
#   K656_DEPS_DIR     tree holding the prebuilt zlib/openssl dependency dests
#   K656_LIBC_WORLD   prebuilt libc-world with --packages (required for wget)
#   K656_HARNESS_REV  harness revision recorded with K656_LIBC_WORLD
#   K656_PACK_TIMEOUT sysroot build cap in seconds (default 900)
#   K656_BUILD_TIMEOUT package build cap in seconds (default 900)
#   K656_SKIP_PACK    use an existing sysroot instead of rebuilding it

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)

find_up() {
    directory=$1
    name=$2
    while :; do
        if [ -d "$directory/$name" ]; then
            printf '%s\n' "$directory/$name"
            return 0
        fi
        if [ "$directory" = "/" ]; then
            return 1
        fi
        directory=$(dirname -- "$directory")
    done
}

ARCH=${K656_ARCH:-x86_64}
SYSROOT=${K656_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K656_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K656: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
WORLD=${K656_WORLD:-$script_dir/world.ken-wget.toml}
OUT=${K656_OUT:-/media/bo/Rustworx/work/k656-build}
RESULTS=${K656_RESULTS:-$root/build/libc-world-k656/results}
DEPS_DIR=${K656_DEPS_DIR:-/media/bo/Rustworx/work/k600-build}
HARNESS=${K656_LIBC_WORLD:-}
HARNESS_REV=${K656_HARNESS_REV:-}
PACK_TIMEOUT=${K656_PACK_TIMEOUT:-900}
BUILD_TIMEOUT=${K656_BUILD_TIMEOUT:-900}
PROBE_ONLY=${K656_PROBE_ONLY:-0}

if [ ! -f "$WORLD" ]; then
    echo "K656: missing world manifest $WORLD" >&2
    exit 2
fi
if [ ! -f "$PACKAGES_DIR/wget/package.toml" ]; then
    echo "K656: missing wget package input under $PACKAGES_DIR" >&2
    exit 2
fi

# The pinned toolchain ships ld.lld under <sysroot>/lib/rustlib/<host>/bin/gcc-ld.
if ! command -v ld.lld >/dev/null 2>&1; then
    rust_sysroot=$(rustc --print sysroot 2>/dev/null) || rust_sysroot=
    rust_host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$rust_sysroot" ] && [ -n "$rust_host" ]; then
        candidate=$rust_sysroot/lib/rustlib/$rust_host/bin/gcc-ld
        if [ -x "$candidate/ld.lld" ]; then
            PATH=$candidate:$PATH
            export PATH
        fi
    fi
fi
if ! command -v ld.lld >/dev/null 2>&1; then
    echo "K656: ld.lld not found" >&2
    exit 2
fi

mkdir -p "$OUT" "$RESULTS"

cd "$root" || exit 2
if [ "${K656_SKIP_PACK:-0}" != "1" ]; then
    timeout "$PACK_TIMEOUT" cargo xtask libc-pack --arch "$ARCH" || {
        rc=$?
        echo "K656: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
    timeout "$PACK_TIMEOUT" cargo xtask libc-link --arch "$ARCH" || {
        rc=$?
        echo "K656: libc-link failed (exit $rc)" >&2
        exit "$rc"
    }
fi

# Link the lane C probe against the packed libc.
cp "$script_dir/probe.c.txt" "$OUT/probe.c"
CC=${CC:-clang}
command -v "$CC" >/dev/null 2>&1 || {
    echo "K656: $CC not found" >&2
    exit 2
}
"$CC" --target="$ARCH-unknown-ravenbsd" --sysroot="$SYSROOT" \
    -std=gnu11 -O1 -g0 -Wall -Wextra -Wno-pedantic \
    -D__ravenbsd__=1 -D__unix__=1 -c "$OUT/probe.c" -o "$OUT/probe.o"
"$CC" --target="$ARCH-unknown-ravenbsd" --sysroot="$SYSROOT" -fuse-ld=lld \
    -nostdlib -nostartfiles -static -T"$root/tests/libc/target/$ARCH.ld" \
    -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
    "$SYSROOT/usr/lib/crt1.o" "$SYSROOT/usr/lib/crti.o" "$OUT/probe.o" \
    -L"$SYSROOT/usr/lib" -lc "$SYSROOT/usr/lib/crtn.o" -o "$OUT/probe"
echo "K656: probe PASS"

if [ "$PROBE_ONLY" = "1" ]; then
    exit 0
fi

if [ -n "$HARNESS" ]; then
    [ -x "$HARNESS" ] || {
        echo "K656: K656_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    }
    [ -n "$HARNESS_REV" ] || {
        echo "K656: K656_HARNESS_REV is required with K656_LIBC_WORLD" >&2
        exit 2
    }
    timeout 60 "$HARNESS" --help >"$OUT/libc-world-help.txt" 2>&1 || true
else
    timeout 60 cargo run -q -p libc-world -- --help >"$OUT/libc-world-help.txt" 2>&1 || true
fi
if ! grep -q -- '--packages' "$OUT/libc-world-help.txt"; then
    echo "K656: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

# Stage the built dependency dest trees the harness prefixes into wget's
# configure. They are prebuilt inputs; this script never builds another package.
needs=$(sed -n '/^name = "wget"$/,/^\[\[package\]\]/p' "$WORLD" |
    sed -n 's/^needs = \[\(.*\)\]$/\1/p' | tr -d '"' | tr ',' ' ')
for need in $needs; do
    if [ ! -d "$OUT/$ARCH/$need/dest" ]; then
        if [ ! -d "$DEPS_DIR/$ARCH/$need/dest" ]; then
            echo "K656: missing prebuilt dependency $DEPS_DIR/$ARCH/$need/dest" >&2
            exit 2
        fi
        mkdir -p "$OUT/$ARCH/$need"
        cp -R "$DEPS_DIR/$ARCH/$need/dest" "$OUT/$ARCH/$need/dest"
    fi
done

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$BUILD_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$BUILD_TIMEOUT" cargo run -q -p libc-world -- "$@"
    fi
}

log=$OUT/build-wget.log
if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="cargo run -q -p libc-world --"
fi
echo "$harness_label build wget --arch $ARCH --jobs 1 --host-alias linux --timeout-secs $BUILD_TIMEOUT --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --keep" >"$OUT/command.txt"
run_harness build wget \
    --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
    --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
    --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K656: libc-world infrastructure error for wget (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi
result=$RESULTS/$ARCH/wget.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K656: wget built"
    exit 0
fi
echo "K656: wget $status (harness exit $rc)" >&2
exit 1
