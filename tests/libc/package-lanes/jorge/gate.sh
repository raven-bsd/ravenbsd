#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K640 package-lane gate. Builds one named package per `libc-world build`
# invocation. With no argument it walks the lane list in ticket order with a
# separate invocation per package; it never passes more than one name, a
# subset or --all.
#
#   sh tests/libc/package-lanes/jorge/gate.sh [package]
#
# Inputs owned by K600 are read-only here:
#   K640_LIBC_WORLD   pinned libc-world binary (default: cargo run in this checkout)
#   K640_HARNESS_REV  harness revision recorded when K640_LIBC_WORLD is used
#   K640_WORLD        world manifest (default: this checkout's)
#   K640_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K640_OUT          private build tree (default: build/libc-world/jorge)
#   K640_RESULTS      results directory (default: this lane's results/<arch>)
set -eu

lane_packages="coreutils findutils sed grep patch"
arch="${K640_ARCH:-x86_64}"

root=$(git rev-parse --show-toplevel)
cd "$root"

if [ "$#" -gt 1 ]; then
    echo "K640: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    case " $lane_packages " in
        *" $1 "*) selected=$1 ;;
        *)
            echo "K640: $1 is not in the lane list ($lane_packages)" >&2
            exit 2
            ;;
    esac
else
    selected=$lane_packages
fi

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
        directory=$(dirname "$directory")
    done
}

packages_dir=${K640_PACKAGES:-$(find_up "$root" ravenbsd-packages)} || {
    echo "K640: ravenbsd-packages not found above $root" >&2
    exit 2
}
world=${K640_WORLD:-$root/libc/ravenlibc/world.toml}
out=${K640_OUT:-$root/build/libc-world/jorge}
results=${K640_RESULTS:-$root/tests/libc/package-lanes/jorge/results}
harness=${K640_LIBC_WORLD:-}
harness_rev=${K640_HARNESS_REV:-}

if [ ! -f "$world" ]; then
    echo "K640: missing world manifest $world" >&2
    exit 2
fi
if [ -n "$harness" ]; then
    if [ ! -x "$harness" ]; then
        echo "K640: K640_LIBC_WORLD=$harness is not executable" >&2
        exit 2
    fi
    if [ -z "$harness_rev" ]; then
        echo "K640: K640_HARNESS_REV is required with K640_LIBC_WORLD" >&2
        exit 2
    fi
    run_harness() {
        timeout 900 "$harness" "$@"
    }
    harness_label=$harness
else
    run_harness() {
        timeout 900 cargo run -q -p libc-world -- "$@"
    }
    harness_label="cargo run -q -p libc-world --"
fi

lane=$results/$arch
mkdir -p "$out" "$lane/logs" "$lane/log"

# The gate needs the K600 harness interface: --packages for the per-package
# source layout. Fail closed on the placeholder-era harness.
run_harness --help >"$lane/log/libc-world-help.txt" 2>&1 || {
    echo "K640: libc-world --help failed; see $lane/log/libc-world-help.txt" >&2
    exit 2
}
if ! grep -q -- '--packages' "$lane/log/libc-world-help.txt"; then
    echo "K640: this checkout has no integrated K600 harness (--packages missing)" >&2
    exit 2
fi

cargo xtask libc-pack --arch "$arch"
cargo xtask libc-link --arch "$arch"

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$lane/manifest.tsv"
for package in $lane_packages; do
    metadata=$packages_dir/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K640: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata")
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata")
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata")
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata")
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata")
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$lane/manifest.tsv"
done

: >"$lane/commands.log"
: >"$lane/results.tsv"
built=0
failed=0
for package in $selected; do
    log=$lane/log/build-$package.log
    printf '%s build %s --arch %s --jobs 1 --host-alias linux --timeout-secs 900 --world %s --sysroot build/%s/sysroot --packages %s --out %s --results %s --keep\n' \
        "$harness_label" "$package" "$arch" "$world" "$arch" "$packages_dir" "$out" "$results" \
        >>"$lane/commands.log"
    set +e
    run_harness build "$package" \
        --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
        --world "$world" --sysroot "build/$arch/sysroot" \
        --packages "$packages_dir" --out "$out" \
        --results "$results" --keep >"$log" 2>&1
    rc=$?
    set -e
    status=not-built
    result=$lane/$package.json
    if [ "$rc" -eq 124 ]; then
        status=timeout
    elif [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$result")
        [ -n "$status" ] || status=no-status
        cp "$result" "$lane/log/$package-result.json"
        if [ -d "$out/$arch/$package/log" ]; then
            mkdir -p "$lane/logs/$package"
            cp "$out/$arch/$package/log/"*.log "$lane/logs/$package/" 2>/dev/null || true
        fi
    fi
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" >>"$lane/results.tsv"
    if [ "$rc" -eq 0 ] && [ "$status" = "built" ]; then
        built=$((built + 1))
        echo "K640: $package built"
    else
        failed=$((failed + 1))
        echo "K640: $package $status (exit $rc); see $log" >&2
        tail -n 5 "$log" >&2
    fi
done

count=$(printf '%s\n' $selected | wc -l)
printf 'K640: %d of %d packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
