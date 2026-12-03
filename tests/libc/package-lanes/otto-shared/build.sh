#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K653: rebuild the Raven sysroot from this checkout, link the BSD helper probe,
# then build exactly one named package per `libc-world build` invocation.
#
#   sh tests/libc/package-lanes/otto-shared/build.sh [probe|package]
#
# No argument runs the sysroot rebuild plus the C symbol probe only, so the bare
# command stays inside the ticket's 120-second cap. Naming one package builds
# exactly that package in one `libc-world build` invocation; never --all, a
# subset or several names. The two packages this shared fix unblocks are
# openntpd and opensmtpd.
#
# Inputs (read-only, owned by K600 for the package harness and sources):
#
#   K653_ARCH            target architecture (default x86_64)
#   K653_SYSROOT         sysroot directory (default build/<arch>/sysroot)
#   K653_PACKAGES        ravenbsd-packages directory (default: discovered upward)
#   K653_EVIDENCE        evidence directory (default: prjmgmt .../K653)
#   K653_RESULTS         libc-world results directory (default: <evidence>/results)
#   K653_OUT             private package build tree (default: /media/bo/Rustworx/work/k653-build)
#   K653_LIBC_WORLD      prebuilt libc-world override (default: this checkout's target/debug)
#   K653_HARNESS_REV     harness revision; defaults to the Candidate this harness was built from
#   K653_WORLD           frozen world manifest for the harness
#   K653_BUILD_TIMEOUT   per-package build cap in seconds (default 900)

set -u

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

selected=
for argument in "$@"; do
    case "$argument" in
        probe|openntpd|opensmtpd) selected="$selected $argument" ;;
        *)
            echo "K653: unknown package '$argument' (expected probe, openntpd or opensmtpd)" >&2
            exit 2
            ;;
    esac
done
if [ -z "$selected" ]; then
    selected=" probe"
fi
with_probe=0
with_packages=0
for item in $selected; do
    if [ "$item" = "probe" ]; then
        with_probe=1
    else
        with_packages=1
    fi
done

ARCH=${K653_ARCH:-x86_64}
SYSROOT=${K653_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K653_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K653: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K653_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    if prjmgmt=$(find_up "$root" ravenbsd-prjmgmt); then
        EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K653
    else
        # The clone is not nested under the workspace; the durable run passes K653_EVIDENCE.
        EVIDENCE=$root/build/k653-evidence
    fi
fi
RESULTS=${K653_RESULTS:-$EVIDENCE/results}
OUT=${K653_OUT:-/media/bo/Rustworx/work/k653-build}
WORLD=${K653_WORLD:-$root/libc/ravenlibc/world.toml}
HARNESS=${K653_LIBC_WORLD:-$root/target/debug/libc-world}
HARNESS_REV=${K653_HARNESS_REV:-}
BUILD_TIMEOUT=${K653_BUILD_TIMEOUT:-900}
PROBE_DIR=$root/build/libc-k653-probe

if [ "$with_packages" -eq 1 ]; then
    if [ ! -x "$HARNESS" ] && [ -z "${K653_LIBC_WORLD:-}" ]; then
        timeout 300 cargo build -q -p libc-world || {
            echo "K653: cannot build this checkout's libc-world" >&2
            exit 2
        }
    fi
    if [ ! -x "$HARNESS" ]; then
        echo "K653: K653_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        HARNESS_REV=$(git -C "$root" rev-parse HEAD) || exit 2
    fi
fi
if [ ! -f "$WORLD" ]; then
    echo "K653: missing world manifest $WORLD" >&2
    exit 2
fi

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

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

if [ "${K653_ALLOW_DIRTY:-0}" != "1" ] && [ -n "$(git status --porcelain)" ]; then
    echo "K653: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi
revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"

echo "K653: sysroot from $revision ($ARCH)"
timeout 300 cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K653: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 300 cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K653: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi

for file in crt1.o crti.o crtn.o libc.a; do
    [ -f "$SYSROOT/usr/lib/$file" ] || {
        echo "K653: missing $SYSROOT/usr/lib/$file" >&2
        exit 2
    }
done

if [ "$with_probe" -eq 1 ]; then
    mkdir -p "$PROBE_DIR"
    cp tests/libc/package-lanes/otto-shared/probe.c.txt "$PROBE_DIR/probe.c"
    CC=${CC:-clang}
    command -v "$CC" >/dev/null 2>&1 || {
        echo "K653: $CC not found" >&2
        exit 77
    }
    command -v ld.lld >/dev/null 2>&1 || {
        echo "K653: ld.lld not found" >&2
        exit 77
    }
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$SYSROOT" \
        -std=gnu11 -O1 -g0 -Wall -Wextra -Wno-pedantic \
        -D__ravenbsd__=1 -D__unix__=1 -c "$PROBE_DIR/probe.c" -o "$PROBE_DIR/probe.o" \
        >"$EVIDENCE/log/probe-compile.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K653: probe compile failed (exit $rc); see log/probe-compile.log" >&2
        exit "$rc"
    fi
    "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$SYSROOT" -fuse-ld=lld \
        -nostdlib -nostartfiles -static -Ttests/libc/target/x86_64.ld \
        -Wl,-z,max-page-size=4096 -Wl,-z,common-page-size=4096 \
        "$SYSROOT/usr/lib/crt1.o" "$SYSROOT/usr/lib/crti.o" "$PROBE_DIR/probe.o" \
        -L"$SYSROOT/usr/lib" -lc "$SYSROOT/usr/lib/crtn.o" -o "$PROBE_DIR/probe" \
        >"$EVIDENCE/log/probe.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K653: probe link failed (exit $rc); see log/probe.log" >&2
        tail -n 12 "$EVIDENCE/log/probe.log" >&2
        exit "$rc"
    fi
    echo "K653: probe PASS"
fi

if [ "$with_packages" -eq 0 ]; then
    exit 0
fi

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
: >"$EVIDENCE/results.tsv"
for package in $selected; do
    [ "$package" = "probe" ] && continue
    metadata=$PACKAGES_DIR/$package/package.toml
    [ -f "$metadata" ] || {
        echo "K653: missing package metadata $metadata" >&2
        exit 2
    }
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K653: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

built=0
failed=0
for package in $selected; do
    [ "$package" = "probe" ] && continue
    log=$EVIDENCE/log/build-$package.log
    printf '%s build %s --arch %s --jobs 1 --host-alias linux --timeout-secs %s --world %s --sysroot %s --packages %s --out %s --results %s --keep\n' \
        "$HARNESS" "$package" "$ARCH" "$BUILD_TIMEOUT" "$WORLD" "$SYSROOT" "$PACKAGES_DIR" "$OUT" "$RESULTS" \
        >>"$EVIDENCE/commands.log"
    timeout "$BUILD_TIMEOUT" "$HARNESS" build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$BUILD_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K653: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    result=$RESULTS/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        [ -n "$status" ] || status=no-status
        mkdir -p "$EVIDENCE/log/$package"
        cp "$result" "$EVIDENCE/log/$package/result.json"
        for extra in "$RESULTS/$ARCH/undef/$package.undef" "$RESULTS/$ARCH/headers/$package.txt"; do
            [ -f "$extra" ] && cp "$extra" "$EVIDENCE/log/$package/"
        done
        if [ -d "$OUT/$ARCH/$package/log" ]; then
            cp -R "$OUT/$ARCH/$package/log/." "$EVIDENCE/log/$package/"
        fi
    elif [ "$rc" -eq 124 ]; then
        status=timeout
    fi
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" | tee -a "$EVIDENCE/results.tsv"
    if [ "$rc" -eq 0 ] && [ "$status" = "built" ]; then
        built=$((built + 1))
    else
        failed=$((failed + 1))
    fi
done

count=$(printf '%s\n' $selected | grep -vc '^probe$')
printf 'K653: %d of %d packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
