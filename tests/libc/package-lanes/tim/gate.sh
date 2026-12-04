#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K645: build one named package from the Tim network-tools lane against the
# Raven sysroot built from this exact checkout. Each package gets its own
# `libc-world build <name>` invocation; no --all, subset or multi-name call.
#
#   sh tests/libc/package-lanes/tim/gate.sh [package]
#
# With no argument the five lane packages are built in the fixed order
# tcpdump, iperf3, nmap, netcat-openbsd, nsd. With one argument only that
# package is built. The exit status is 0 only when every selected package is
# `built`.
#
# Inputs (read-only): a `libc-world` with `--packages`, the frozen world
# manifest and the owner-supplied sources in ravenbsd-packages/. Override
# paths when needed:
#
#   K645_ARCH         target architecture (default x86_64)
#   K645_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K645_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K645_EVIDENCE     evidence directory (default: prjmgmt .../K645)
#   K645_RESULTS      libc-world results directory (default: <evidence>/results)
#   K645_OUT          private build tree (default: /media/bo/Rustworx/work/k645-build)
#   K645_CARGO        cargo command (default: cargo)
#   K645_LIBC_WORLD   prebuilt libc-world binary, read-only pinned K600 input
#   K645_HARNESS_REV  harness revision recorded when K645_LIBC_WORLD is set
#   K645_WORLD        world manifest for the harness (default: this checkout's)
#   K645_STAGE_FROM   read-only tree holding declared-dependency dest trees to
#                     reuse (default: none; no dependency is rebuilt here)

set -u

LANE_PACKAGES="tcpdump iperf3 nmap netcat-openbsd nsd"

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
if [ "$#" -gt 1 ]; then
    echo "K645: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    for package in $LANE_PACKAGES; do
        if [ "$1" = "$package" ]; then
            selected=$1
        fi
    done
    if [ -z "$selected" ]; then
        echo "K645: unknown lane package '$1' (expected one of: $LANE_PACKAGES)" >&2
        exit 2
    fi
else
    selected=$LANE_PACKAGES
fi

ARCH=${K645_ARCH:-x86_64}
SYSROOT=${K645_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K645_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K645: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K645_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K645: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K645
fi
RESULTS=${K645_RESULTS:-$EVIDENCE/results}
OUT=${K645_OUT:-/media/bo/Rustworx/work/k645-build}
CARGO=${K645_CARGO:-cargo}
WORLD=${K645_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K645: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K645_LIBC_WORLD:-}
HARNESS_REV=${K645_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K645: K645_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K645: K645_HARNESS_REV is required with K645_LIBC_WORLD" >&2
        exit 2
    fi
fi
STAGE_FROM=${K645_STAGE_FROM:-}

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

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout 900 "$HARNESS" "$@"
    else
        timeout 900 "$CARGO" run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="$CARGO run -q -p libc-world --"
fi

# The gate depends on the K600 harness interface: an integrated `libc-world`
# reads the per-package layout through --packages. Fail closed when this
# checkout has only the placeholder-era harness.
if [ -n "$HARNESS" ]; then
    timeout 60 "$HARNESS" --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
else
    timeout 60 "$CARGO" run -q -p libc-world -- --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
fi
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K645: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K645: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K645: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K645: sysroot from $revision ($ARCH)"
timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K645: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K645: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K645: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K645: missing libc stamps under build/$ARCH" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $selected; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K645: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K645: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

# Reuse already-built declared dependencies by staging their dest trees into
# the private build tree. Nothing is rebuilt here; a missing dest stays missing
# so the package result shows the real dependency failure.
stage_dependency() {
    need=$1
    source=$STAGE_FROM/$ARCH/$need/dest
    target=$OUT/$ARCH/$need/dest
    if [ -d "$source" ] && [ ! -d "$target" ]; then
        mkdir -p "$OUT/$ARCH/$need" || exit 2
        cp -R "$source" "$target" || exit 2
        echo "K645: staged dependency $need from $STAGE_FROM"
    fi
}

# Read the `needs` list of a package from the world manifest. The lane gate
# stages exactly the dependencies the harness will require for the selected
# packages, so a new package row needs no gate change.
needs_for() {
    awk -v want="$1" '
        /^\[\[package\]\]/ { if (found) exit; found = 0; next }
        /^name = "/ {
            value = $0
            sub(/^name = "/, "", value)
            sub(/".*$/, "", value)
            if (value == want) found = 1
            next
        }
        found && /^needs = \[/ {
            value = $0
            sub(/^needs = \[/, "", value)
            sub(/\].*$/, "", value)
            gsub(/"/, "", value)
            gsub(/,/, " ", value)
            print value
            exit
        }
    ' "$WORLD"
}

# Run one single-package build and leave its exit code in `rc` and its result
# status in `status`. Exactly one named package is passed per invocation.
run_build() {
    package=$1
    log=$2
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 600 --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 600 \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
    rc=$?
    status=not-built
    result=$RESULTS/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        if [ -z "$status" ]; then
            status=no-status
        fi
    elif [ "$rc" -eq 124 ]; then
        status=timeout
    fi
}

# libpcap is the capture backend this lane proves against the BPF surface. Its
# build depends on this checkout's sysroot, so a libpcap staged from another
# libc is not linkable and is rebuilt once here as a declared dependency. It is
# not one of the five lane packages.
if [ ! -d "$OUT/$ARCH/libpcap/dest" ]; then
    need_libpcap=0
    for package in $selected; do
        for need in $(needs_for "$package"); do
            if [ "$need" = "libpcap" ]; then
                need_libpcap=1
            fi
        done
    done
    if [ "$need_libpcap" -eq 1 ]; then
        run_build libpcap "$EVIDENCE/log/build-libpcap.log"
        if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
            echo "K645: libc-world infrastructure error for libpcap (exit $rc):" >&2
            tail -n 5 "$EVIDENCE/log/build-libpcap.log" >&2
            exit "$rc"
        fi
        if [ "$rc" -ne 0 ] || [ "$status" != "built" ]; then
            echo "K645: libpcap dependency failed (exit $rc, status $status); see log/build-libpcap.log" >&2
            exit 1
        fi
        echo "K645: built dependency libpcap from this sysroot"
    fi
fi

if [ -n "$STAGE_FROM" ]; then
    for package in $selected; do
        for need in $(needs_for "$package"); do
            stage_dependency "$need"
        done
    done
fi

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $selected; do
    log=$EVIDENCE/log/build-$package.log
    run_build "$package" "$log"
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K645: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        mkdir -p "$EVIDENCE/log/$package"
        cp "$result" "$EVIDENCE/log/$package/result.json"
        for extra in "$RESULTS/$ARCH/undef/$package.undef" "$RESULTS/$ARCH/headers/$package.txt"; do
            if [ -f "$extra" ]; then
                cp "$extra" "$EVIDENCE/log/$package/"
            fi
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

count=$(printf '%s\n' $selected | wc -l)
printf 'K645: %d of %d network-tools packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
