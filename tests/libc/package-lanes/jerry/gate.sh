#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K647: build one named package from the Jerry package lane (rsync, python3,
# perl, luajit) against the Raven sysroot built from this exact checkout.
# Each package gets its own `libc-world build <name>` invocation; no --all,
# subset or multi-name call.
#
#   sh tests/libc/package-lanes/jerry/gate.sh [package]
#
# With no argument the four lane packages are built in the fixed order rsync,
# python3, perl, luajit. With one argument only that package is built. The exit
# status is 0 only when every selected package is `built`.
#
# Inputs (read-only, owned by K600): a `libc-world` with `--packages`, the
# frozen world manifest and the owner-supplied sources under ravenbsd-packages/.
# Override paths when needed:
#
#   K647_ARCH         target architecture (default x86_64)
#   K647_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K647_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K647_EVIDENCE     evidence directory (default: prjmgmt .../K647)
#   K647_RESULTS      libc-world results directory (default: <evidence>/results)
#   K647_OUT          private build tree (default: /media/bo/Rustworx/work/k647-build)
#   K647_CARGO        cargo command (default: cargo)
#   K647_LIBC_WORLD   prebuilt libc-world binary, read-only pinned K600 input
#   K647_HARNESS_REV  harness revision recorded when K647_LIBC_WORLD is set
#   K647_WORLD        world manifest for the harness (default: this checkout's)
#   K647_STEP_TIMEOUT per-step build timeout in seconds (default: 1800;
#                     measured python3 configure+make 820 s and perl Configure
#                     1200 s under a loaded host, so the harness default of
#                     3600 and the old 300 s cap are not proportional to the
#                     lane's real build time)
#   K647_LINK         link mode (default: static, the K600 rev193 matrix mode
#                     used by the K631/K632/K633 package gates)
#   K647_BUILD_PYTHON helper that provides python3.13 for the python3 build
#                     (default: build-python.sh next to this script)

set -u

LANE_PACKAGES="rsync python3 perl luajit"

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
    echo "K647: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    for package in $LANE_PACKAGES; do
        if [ "$1" = "$package" ]; then
            selected=$1
        fi
    done
    if [ -z "$selected" ]; then
        echo "K647: unknown lane package '$1' (expected one of: $LANE_PACKAGES)" >&2
        exit 2
    fi
else
    selected=$LANE_PACKAGES
fi

ARCH=${K647_ARCH:-x86_64}
SYSROOT=${K647_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K647_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K647: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K647_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K647: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K647
fi
RESULTS=${K647_RESULTS:-$EVIDENCE/results}
OUT=${K647_OUT:-/media/bo/Rustworx/work/k647-build}
CARGO=${K647_CARGO:-cargo}
STEP_TIMEOUT=${K647_STEP_TIMEOUT:-1800}
LINK=${K647_LINK:-static}
BUILD_PYTHON=${K647_BUILD_PYTHON:-$script_dir/build-python.sh}
WORLD=${K647_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K647: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K647_LIBC_WORLD:-}
HARNESS_REV=${K647_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K647: K647_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K647: K647_HARNESS_REV is required with K647_LIBC_WORLD" >&2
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

# One build invocation runs configure, make and install, each bounded by
# STEP_TIMEOUT, so the wrapper must outlive all three and let the harness
# report its own per-step timeout instead of being killed mid-step.
HARNESS_TIMEOUT=$((STEP_TIMEOUT * 3 + 120))
run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$HARNESS_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$HARNESS_TIMEOUT" "$CARGO" run -q -p libc-world -- "$@"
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
# `cargo run` may have to build the harness first, which takes longer than the
# preflight itself under host load; measured 32 s for a rebuild on 20 loaded
# cores, so allow 300 s before treating it as a real harness failure.
if [ -n "$HARNESS" ]; then
    timeout 300 "$HARNESS" --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
else
    timeout 300 "$CARGO" run -q -p libc-world -- --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
fi
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K647: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K647: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K647: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K647: sysroot from $revision ($ARCH)"
timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K647: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K647: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K647: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K647: missing libc stamps under build/$ARCH" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $selected; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K647: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K647: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $selected; do
    # CPython 3.13 refuses a build interpreter that is not 3.13, and the host
    # python is 3.10: build the pinned 3.13.5 interpreter from the same source
    # tarball and put it on PATH for the target configure (build tool only).
    if [ "$package" = python3 ]; then
        python_bin=$(K647_LANE_OUT="$OUT" K647_LANE_PACKAGES="$PACKAGES_DIR" \
            sh "$BUILD_PYTHON") || {
            echo "K647: build-python failed for python3" >&2
            exit 2
        }
        PATH=$python_bin:$PATH
        export PATH
    fi
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs $STEP_TIMEOUT --link $LINK --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$STEP_TIMEOUT" --link "$LINK" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K647: libc-world infrastructure error for $package (exit $rc):" >&2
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
printf 'K647: %d of %d packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
