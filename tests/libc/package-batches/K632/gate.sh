#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K632: build the ten service/language packages against the Raven sysroot,
# sequentially, one named `libc-world build` invocation per package, and print
# one result line per package:
#
#   <package>	<status>	exit=<code>
#
# The exit status is 0 only when all ten packages are `built`. A `libc-world`
# usage or missing-input error (exit 2) and a missing host tool (exit 77) stop
# the run: those are infrastructure failures, not package results. A package
# that fails to build is recorded and the batch continues.
#
# Each package's declared world `needs` are staged first, transitively and in
# dependency order, one named invocation per dependency, when its `dest` is not
# already in the build tree. The harness only passes a dependency prefix that
# already exists, so nginx (zlib, openssl, pcre2), mosquitto (openssl), ruby
# (zlib) and php-cli (libxml2, zlib, xz-utils) cannot build from an empty tree
# without this step.
#
# The link mode is static, matching the K600 rev193 matrix. A pinned world row
# may override it with `link = "..."` for a package whose own build links a
# shared library (mosquitto).
#
# A package result is reused only when it is `built` and was produced against
# the same sysroot stamp and link mode, so the batch resumes after an
# interruption instead of rebuilding the packages that are already done.
#
# Inputs (all read-only, owned by K600): `libc-world` with `--packages`, the
# frozen world manifest and the owner-supplied sources under
# `ravenbsd-packages/`. Override paths when needed:
#
#   K632_ARCH            target architecture (default x86_64)
#   K632_SYSROOT         sysroot directory (default build/<arch>/sysroot); an
#                        explicit value is used as-is and is not rebuilt
#   K632_PACKAGES        ravenbsd-packages directory (default: discovered upward)
#   K632_EVIDENCE        evidence directory (default: prjmgmt .../K632)
#   K632_RESULTS         libc-world results directory (default: <evidence>/results)
#   K632_OUT             private build tree (default: /media/bo/Rustworx/work/k632-build)
#   K632_CARGO           cargo command (default: cargo)
#   K632_LINK            C link mode for package rows without their own `link`
#                        (default static, the K600 rev193 matrix)
#   K632_JOBS            make jobs per build (default 3)
#   K632_STEP_TIMEOUT    per-step cap passed to the harness (default 3000 s)
#   K632_BUILD_TIMEOUT   per-package foreground cap (default 7200 s)
#   K632_LIBC_WORLD      prebuilt libc-world binary or lane adapter to use
#                        instead of `cargo run`; pinned pre-integration input,
#                        paired with K632_HARNESS_REV
#   K632_HARNESS_REV     the harness revision recorded when K632_LIBC_WORLD is set
#   K632_WORLD           world manifest (default: this lane's pinned
#                        world.k632.toml)
#
# Example of the pinned K600-122 environment (read-only inputs, see the K632
# report): K632_LIBC_WORLD=this lane's k600-122-harness.sh with
# K632_K600_122_CHECKOUT/K632_K600_122_HARNESS, K632_WORLD=pinned world, and
# K632_SYSROOT=that checkout's build/<arch>/sysroot.

set -u

PACKAGES="nginx haproxy mosquitto rsync python3 perl luajit ruby php-cli rustc-cargo"
EXPECTED=10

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

ARCH=${K632_ARCH:-x86_64}
SYSROOT_EXPLICIT=0
SYSROOT=${K632_SYSROOT:-}
if [ -z "$SYSROOT" ]; then
    SYSROOT=$root/build/$ARCH/sysroot
else
    SYSROOT_EXPLICIT=1
fi
PACKAGES_DIR=${K632_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K632: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K632_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K632: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K632
fi
RESULTS=${K632_RESULTS:-$EVIDENCE/results}
OUT=${K632_OUT:-/media/bo/Rustworx/work/k632-build}
CARGO=${K632_CARGO:-cargo}
WORLD=${K632_WORLD:-$script_dir/world.k632.toml}
LINK=${K632_LINK:-static}
JOBS=${K632_JOBS:-3}
STEP_TIMEOUT=${K632_STEP_TIMEOUT:-3000}
BUILD_TIMEOUT=${K632_BUILD_TIMEOUT:-7200}
if [ ! -f "$WORLD" ]; then
    echo "K632: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K632_LIBC_WORLD:-}
HARNESS_REV=${K632_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K632: K632_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K632: K632_HARNESS_REV is required with K632_LIBC_WORLD" >&2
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

cd "$root" || exit 2

# The harness may run from another directory (a pinned checkout adapter), so
# every harness input is resolved to an absolute path.
absolute() {
    case $1 in
        /*) printf '%s\n' "$1" ;;
        *) printf '%s\n' "$PWD/$1" ;;
    esac
}
WORLD=$(absolute "$WORLD")
SYSROOT=$(absolute "$SYSROOT")
PACKAGES_DIR=$(absolute "$PACKAGES_DIR")
OUT=$(absolute "$OUT")
RESULTS=$(absolute "$RESULTS")
EVIDENCE=$(absolute "$EVIDENCE")
mkdir -p "$OUT" "$RESULTS" "$EVIDENCE/log" "$EVIDENCE/cache" || exit 2

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$BUILD_TIMEOUT" "$HARNESS" "$@"
    else
        timeout "$BUILD_TIMEOUT" "$CARGO" run -q -p libc-world -- "$@"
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
    echo "K632: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K632: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K632: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"

if [ "$SYSROOT_EXPLICIT" -eq 0 ]; then
    echo "K632: sysroot from $revision ($ARCH)"
    timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K632: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
        exit "$rc"
    fi
    timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K632: libc-link failed (exit $rc); see log/libc-link.log" >&2
        exit "$rc"
    fi
else
    echo "K632: pinned sysroot $SYSROOT"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K632: missing sysroot $SYSROOT" >&2
    exit 2
fi
stamp_dir=$(dirname -- "$SYSROOT")
cat "$stamp_dir/libc.stamp" "$stamp_dir/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K632: missing libc stamps under $stamp_dir" >&2
    exit 2
}
sysroot_key=$(cat "$EVIDENCE/sysroot-stamp.txt" "$WORLD" | sha256sum | cut -d ' ' -f 1)
printf '%s\n' "$LINK" >>"$EVIDENCE/sysroot-stamp.txt"
sysroot_key=$(printf '%s %s\n' "$sysroot_key" "$LINK" | sha256sum | cut -d ' ' -f 1)
printf 'path=%s\nrevision=%s\nworld=%s\nworld_sha256=%s\nlink=%s\nsysroot_key=%s\n' \
    "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" \
    "$(sha256sum "$WORLD" | cut -d ' ' -f 1)" "$LINK" "$sysroot_key" >"$EVIDENCE/harness.txt"

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"

# Print one row's `needs` list, one name per line.
needs_of() {
    awk -v target="$1" '
        $0 == "name = \"" target "\"" { in_row = 1; next }
        in_row && /^name = "/ { in_row = 0 }
        in_row && /^needs = \[/ {
            line = $0
            sub(/^needs = \[/, "", line)
            sub(/\]$/, "", line)
            gsub(/[",]/, " ", line)
            count = split(line, names, " ")
            for (i = 1; i <= count; i++) {
                if (names[i] != "") print names[i]
            }
            exit
        }
    ' "$WORLD"
}

# A package row may pin its own link mode; the harness reads it from the world.
row_link() {
    awk -v target="$1" '
        $0 == "name = \"" target "\"" { in_row = 1; next }
        in_row && /^name = "/ { in_row = 0 }
        in_row && /^link = "/ {
            line = $0
            sub(/^link = "/, "", line)
            sub(/"$/, "", line)
            print line
            exit
        }
    ' "$WORLD"
}

# Record the per-package metadata once, before any build.
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K632: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K632: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

# Build one named package unless its `built` result already matches this
# sysroot and link mode. Returns 0 for `built`, 1 for a failed package and
# exits for an infrastructure error.
build_one() {
    package=$1
    link=$2
    log=$3
    result=$RESULTS/$ARCH/$package.json
    stamp=$EVIDENCE/cache/$package.stamp
    if [ -f "$result" ] && [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$sysroot_key" ] \
        && grep -Eq '"status": *"built"' "$result"; then
        echo "$package cached" >>"$EVIDENCE/commands.log"
        last_exit=0
        return 0
    fi
    command="$harness_label build $package --arch $ARCH --jobs $JOBS --host-alias linux --timeout-secs $STEP_TIMEOUT --link $link --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs "$JOBS" --host-alias linux \
        --timeout-secs "$STEP_TIMEOUT" --link "$link" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" >"$log" 2>&1
    rc=$?
    last_exit=$rc
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K632: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    if [ "$rc" -eq 0 ] && [ -f "$result" ] && grep -Eq '"status": *"built"' "$result"; then
        printf '%s\n' "$sysroot_key" >"$stamp"
        return 0
    fi
    return 1
}

# Stage the declared needs of the ten packages, transitively and in dependency
# order, one named invocation each. A failure of a dependency fails the gate:
# the package that needs it cannot build correctly without it.
todo=""
add_need() {
    case " $todo " in
        *" $1 "*) ;;
        *) todo="$todo $1" ;;
    esac
}
for package in $PACKAGES; do
    for need in $(needs_of "$package"); do
        add_need "$need"
    done
done
changed=1
while [ "$changed" -eq 1 ]; do
    changed=0
    for dependency in $todo; do
        for need in $(needs_of "$dependency"); do
            case " $todo " in
                *" $need "*) ;;
                *)
                    todo="$todo $need"
                    changed=1
                    ;;
            esac
        done
    done
done
staged=" "
while [ -n "$todo" ]; do
    progress=0
    remaining=""
    for dependency in $todo; do
        ready=1
        for need in $(needs_of "$dependency"); do
            case " $staged " in
                *" $need "*) ;;
                *) ready=0 ;;
            esac
        done
        if [ "$ready" -eq 0 ]; then
            remaining="$remaining $dependency"
            continue
        fi
        if [ -d "$OUT/$ARCH/$dependency/dest" ]; then
            echo "$dependency	built	exit=0	(staged)" | tee -a "$EVIDENCE/deps.tsv"
        else
            link=$(row_link "$dependency")
            [ -n "$link" ] || link=$LINK
            echo "K632: staging dependency $dependency"
            if ! build_one "$dependency" "$link" "$EVIDENCE/log/build-$dependency.log"; then
                printf '%s\tfailed\texit=%s\n' "$dependency" "$last_exit" | tee -a "$EVIDENCE/deps.tsv"
                echo "K632: dependency $dependency failed; see log/build-$dependency.log" >&2
                exit 1
            fi
            echo "$dependency	built	exit=0" | tee -a "$EVIDENCE/deps.tsv"
        fi
        staged="$staged $dependency"
        progress=1
    done
    todo=$remaining
    if [ "$progress" -eq 0 ]; then
        echo "K632: needs cycle among: $todo" >&2
        exit 2
    fi
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $PACKAGES; do
    link=$(row_link "$package")
    [ -n "$link" ] || link=$LINK
    log=$EVIDENCE/log/build-$package.log
    if build_one "$package" "$link" "$log"; then
        printf '%s\tbuilt\texit=0\n' "$package" | tee -a "$EVIDENCE/results.tsv"
        built=$((built + 1))
    else
        printf '%s\tfailed\texit=%s\n' "$package" "$last_exit" | tee -a "$EVIDENCE/results.tsv"
        failed=$((failed + 1))
    fi
done

printf 'K632: %d of %d service/language packages built, %d failed\n' "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
