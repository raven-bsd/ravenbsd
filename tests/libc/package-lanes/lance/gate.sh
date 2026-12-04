#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K642: build one named package from the Lance compression and shell lane
# against the Raven sysroot built from this exact checkout. Each package gets
# its own `libc-world build <name>` invocation; no --all, subset or multi-name
# call.
#
#   sh tests/libc/package-lanes/lance/gate.sh [package]
#
# With no argument the five lane packages are built in the fixed order gzip,
# mksh, toybox, procps-ng, psmisc. With one argument only that package is
# built. The exit status is 0 only when every selected package is `built`.
#
# Inputs (read-only, owned by K600): a `libc-world` with `--packages`, the
# frozen world manifest and the owner-supplied sources in ravenbsd-packages/.
# `procps-ng` and `psmisc` declare `needs = ["ncurses"]`, so the gate builds
# that dependency once before the lane packages; the harness only stages a need
# whose `dest` tree already exists in the lane build tree.
#
# The lane reuses the merged K629 shell/utility platform inputs rather than
# copying them: `tests/libc/package-batches/K629/world.k629.toml` carries the
# same five rows with the toybox applet exclusions (the shared world row enables
# applets that need Linux-only syscalls), and the K629 toybox overlay supplies
# the RavenBSD platform branches. No shared manifest, patch directory, header or
# ABI map is edited or duplicated.
#
# Override paths when needed:
#
#   K642_ARCH         target architecture (default x86_64)
#   K642_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K642_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K642_EVIDENCE     evidence directory (default: prjmgmt .../K642)
#   K642_RESULTS      libc-world results directory (default: <evidence>/results)
#   K642_DEPS_RESULTS results directory for the declared dependencies
#   K642_OUT          private build tree (default: /media/bo/Rustworx/work/k642-build)
#   K642_CARGO        cargo command (default: cargo)
#   K642_LIBC_WORLD   prebuilt libc-world binary, read-only pinned K600 input
#   K642_HARNESS_REV  harness revision recorded when K642_LIBC_WORLD is set
#   K642_WORLD        world manifest for the harness (default: the K629 lane
#                     manifest with the toybox applet exclusions)

set -u

LANE_PACKAGES="gzip mksh toybox procps-ng psmisc"
DEPS="ncurses"

# Keep the logical path: a minion clone is reached through the workspace symlink,
# and the read-only ravenbsd-packages/ravenbsd-prjmgmt siblings live beside that
# logical path, not beside the physical Rustworx path.
case $0 in
    /*) script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -L) ;;
    *) script_dir=$(CDPATH= cd -- "$PWD/$(dirname -- "$0")" && pwd -L) ;;
esac
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd -L)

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
    echo "K642: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    for package in $LANE_PACKAGES; do
        if [ "$1" = "$package" ]; then
            selected=$1
        fi
    done
    if [ -z "$selected" ]; then
        echo "K642: unknown lane package '$1' (expected one of: $LANE_PACKAGES)" >&2
        exit 2
    fi
else
    selected=$LANE_PACKAGES
fi

ARCH=${K642_ARCH:-x86_64}
SYSROOT=${K642_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K642_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K642: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K642_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K642: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K642
fi
RESULTS=${K642_RESULTS:-$EVIDENCE/results}
DEPS_RESULTS=${K642_DEPS_RESULTS:-$EVIDENCE/deps-results}
OUT=${K642_OUT:-/media/bo/Rustworx/work/k642-build}
CARGO=${K642_CARGO:-cargo}
PLATFORM_INPUTS=$root/tests/libc/package-batches/K629
WORLD=${K642_WORLD:-$PLATFORM_INPUTS/world.k629.toml}
if [ ! -f "$WORLD" ]; then
    echo "K642: missing world manifest $WORLD" >&2
    exit 2
fi
if [ ! -d "$PLATFORM_INPUTS/harness-overlay/toybox" ]; then
    echo "K642: missing K629 toybox platform overlay $PLATFORM_INPUTS/harness-overlay/toybox" >&2
    exit 2
fi
HARNESS=${K642_LIBC_WORLD:-}
HARNESS_REV=${K642_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K642: K642_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K642: K642_HARNESS_REV is required with K642_LIBC_WORLD" >&2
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

mkdir -p "$OUT" "$RESULTS" "$DEPS_RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

if [ -n "$HARNESS" ]; then
    harness_bin=$HARNESS
    harness_label=$HARNESS
else
    timeout 600 "$CARGO" build -q -p libc-world >"$EVIDENCE/log/libc-world-build.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K642: candidate libc-world build failed (exit $rc); see log/libc-world-build.log" >&2
        exit "$rc"
    fi
    harness_bin=${CARGO_TARGET_DIR:-$root/target}/debug/libc-world
    harness_label=$harness_bin
fi
if [ ! -x "$harness_bin" ]; then
    echo "K642: missing harness binary $harness_bin" >&2
    exit 2
fi

# The harness resolves its patch directory relative to the process working
# directory. Run it from an evidence-owned overlay that links every candidate
# patch directory and reuses the K629 toybox platform patches.
overlay_root=$EVIDENCE/harness-runtime
rm -rf "$overlay_root"
mkdir -p "$overlay_root/tools/libc-world/patches" || exit 2
for patch_dir in "$root"/tools/libc-world/patches/*; do
    [ -d "$patch_dir" ] || continue
    name=$(basename -- "$patch_dir")
    ln -s "$patch_dir" "$overlay_root/tools/libc-world/patches/$name" || exit 2
done
rm -f "$overlay_root/tools/libc-world/patches/toybox"
ln -s "$PLATFORM_INPUTS/harness-overlay/toybox" \
    "$overlay_root/tools/libc-world/patches/toybox" || exit 2

run_harness() {
    (
        cd "$overlay_root" || exit 2
        timeout 900 "$harness_bin" "$@"
    )
}

# The gate depends on the K600 harness interface: an integrated `libc-world`
# reads the per-package layout through --packages. Fail closed when this
# checkout has only the placeholder-era harness.
timeout 60 "$harness_bin" --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K642: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K642: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K642: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K642: sysroot from $revision ($ARCH)"
timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K642: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K642: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K642: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K642: missing libc stamps under build/$ARCH" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $selected; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K642: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K642: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

build_package() {
    package=$1
    results_dir=$2
    log=$3
    table=$4
    command="(cd $overlay_root && $harness_label) build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 300 --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $results_dir --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 300 \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$results_dir" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K642: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    result=$results_dir/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        if [ -z "$status" ]; then
            status=no-status
        fi
        mkdir -p "$EVIDENCE/log/$package"
        cp "$result" "$EVIDENCE/log/$package/result.json"
        for extra in "$results_dir/$ARCH/undef/$package.undef" "$results_dir/$ARCH/headers/$package.txt"; do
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
    # toybox has no install step, so a green harness status alone does not prove
    # the binary exists; require the retained work-tree binary.
    if [ "$package" = "toybox" ] && [ "$status" = "built" ] \
        && [ ! -s "$OUT/$ARCH/toybox/src/toybox" ]; then
        status=missing-binary
    fi
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" | tee -a "$table"
    return 0
}

# procps-ng and psmisc declare ncurses; the harness stages a need only when its
# `dest` tree is already in this lane build tree. Build the dependency once.
: >"$EVIDENCE/deps.tsv"
for package in $DEPS; do
    build_package "$package" "$DEPS_RESULTS" "$EVIDENCE/log/build-dep-$package.log" "$EVIDENCE/deps.tsv"
    status=$(tail -n 1 "$EVIDENCE/deps.tsv" | cut -f 2)
    if [ "$status" != "built" ]; then
        echo "K642: dependency $package did not build ($status); cannot build the lane packages" >&2
        exit 1
    fi
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $selected; do
    build_package "$package" "$RESULTS" "$EVIDENCE/log/build-$package.log" "$EVIDENCE/results.tsv"
    status=$(tail -n 1 "$EVIDENCE/results.tsv" | cut -f 2)
    if [ "$status" = "built" ]; then
        built=$((built + 1))
    else
        failed=$((failed + 1))
    fi
done

count=$(printf '%s\n' $selected | wc -l)
printf 'K642: %d of %d compression/shell packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
