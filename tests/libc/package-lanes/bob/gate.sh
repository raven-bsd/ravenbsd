#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K646: build one named server package from the Bob package lane against the
# Raven sysroot built from this exact checkout. Each package gets its own
# `libc-world build <name>` invocation; no --all, subset or multi-name call.
#
#   sh tests/libc/package-lanes/bob/gate.sh [package]
#
# With no argument the four lane packages are built in the fixed order
# dnsmasq, bind9, nginx, haproxy. With one argument only that package is built.
# The exit status is 0 only when every selected package is `built`.
# The link mode is static, matching the K600 rev193 matrix results.
#
# Inputs (read-only, owned by K600): a `libc-world` with `--packages`, the
# package manifest and the owner-supplied sources in ravenbsd-packages/.
# Override paths when needed:
#
#   K646_ARCH         target architecture (default x86_64)
#   K646_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K646_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K646_EVIDENCE     evidence directory (default: prjmgmt .../K646)
#   K646_RESULTS      libc-world results directory (default: <evidence>/results)
#   K646_OUT          private build tree (default: <root>/build/libc-world-k646)
#   K646_CARGO        cargo command (default: cargo)
#   K646_LIBC_WORLD   prebuilt libc-world binary, read-only pinned K600 input
#   K646_HARNESS_REV  harness revision recorded when K646_LIBC_WORLD is set
#   K646_WORLD        world manifest for the harness (default: this checkout's)
#   K646_TIMEOUT_SECS per-package harness timeout (default 900)
#
# Pre-staged dependency prefixes from another owner (for example K600) may be
# placed under K646_OUT/<arch>/<dependency>/dest; the harness reuses them.

set -u

LANE_PACKAGES="dnsmasq bind9 nginx haproxy"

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
    echo "K646: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    for package in $LANE_PACKAGES; do
        if [ "$1" = "$package" ]; then
            selected=$1
        fi
    done
    if [ -z "$selected" ]; then
        echo "K646: unknown lane package '$1' (expected one of: $LANE_PACKAGES)" >&2
        exit 2
    fi
else
    selected=$LANE_PACKAGES
fi

ARCH=${K646_ARCH:-x86_64}
SYSROOT=${K646_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K646_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K646: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K646_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K646: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K646
fi
RESULTS=${K646_RESULTS:-$EVIDENCE/results}
OUT=${K646_OUT:-$root/build/libc-world-k646}
CARGO=${K646_CARGO:-cargo}
WORLD=${K646_WORLD:-$root/libc/ravenlibc/world.toml}
TIMEOUT_SECS=${K646_TIMEOUT_SECS:-900}
if [ ! -f "$WORLD" ]; then
    echo "K646: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K646_LIBC_WORLD:-}
HARNESS_REV=${K646_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K646: K646_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K646: K646_HARNESS_REV is required with K646_LIBC_WORLD" >&2
        exit 2
    fi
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

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$((TIMEOUT_SECS + 180))" "$HARNESS" "$@"
    else
        timeout "$((TIMEOUT_SECS + 180))" "$CARGO" run -q -p libc-world -- "$@"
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
    echo "K646: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K646: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K646: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K646: sysroot from $revision ($ARCH)"
timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K646: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K646: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K646: missing sysroot $SYSROOT" >&2
    exit 2
fi
stamp_dir=$(dirname -- "$SYSROOT")
cat "$stamp_dir/libc.stamp" "$stamp_dir/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K646: missing libc stamps under $stamp_dir" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $selected; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K646: missing package metadata $metadata" >&2
        exit 2
    fi
    if sed -n "/^name = \"$package\"$/,/^\[\[package\]\]/p" "$WORLD" |
        grep -q '^version = "PLACEHOLDER"$'; then
        echo "K646: world manifest $WORLD has no frozen row for $package" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K646: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $selected; do
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs $TIMEOUT_SECS --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --link static --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$TIMEOUT_SECS" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --link static --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K646: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    result=$RESULTS/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        if [ -z "$status" ]; then
            status=no-status
        fi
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
printf 'K646: %d of %d server packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
