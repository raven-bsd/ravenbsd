#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-169 sysbench lane gate. Builds the one named package from the frozen
# package input against the Raven sysroot from this checkout. The sysbench row
# declares LuaJIT as a staged dependency, so the gate builds that dependency
# with its own single-package invocation when its dest is not present yet; every
# invocation still names exactly one package and never passes --all or a subset.
#
#   sh tests/libc/package-lanes/tim/sysbench/gate.sh
#
# Inputs owned by K600 are read-only here:
#   K600_169_PACKAGES   ravenbsd-packages directory (default: discovered upward)
#   K600_169_WORLD      world manifest (default: this checkout's)
#   K600_169_OUT        private build tree (default: build/libc-world/tim-sysbench)
#   K600_169_RESULTS    results directory (default: this lane's results/<arch>)
#   K600_169_SYSROOT    sysroot (default: build/<arch>/sysroot)
#   K600_169_CARGO      cargo command (default: cargo)

set -eu

package=sysbench
arch=${K600_169_ARCH:-x86_64}

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd)
cd "$root"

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

packages=${K600_169_PACKAGES:-$(find_up "$root" ravenbsd-packages)} || {
    echo "K600-169: ravenbsd-packages not found above $root" >&2
    exit 2
}
world=${K600_169_WORLD:-$root/libc/ravenlibc/world.toml}
out=${K600_169_OUT:-$root/build/libc-world/tim-sysbench}
results=${K600_169_RESULTS:-$root/tests/libc/package-lanes/tim/sysbench/results}
sysroot=${K600_169_SYSROOT:-$root/build/$arch/sysroot}
cargo=${K600_169_CARGO:-cargo}

if [ ! -f "$world" ]; then
    echo "K600-169: missing world manifest $world" >&2
    exit 2
fi
if [ ! -d "$sysroot" ]; then
    echo "K600-169: missing sysroot $sysroot; run cargo xtask libc-pack --arch $arch" >&2
    exit 2
fi

run_harness() {
    timeout 900 "$cargo" run -q -p libc-world -- "$@"
}

# Print the world row's needs list for one package, one name per line.
needs_of() {
    awk -v target="$1" '
        $0 == "name = \"" target "\"" { in_row = 1; next }
        in_row && /^name = "/ { in_row = 0 }
        in_row && /^needs = \[/ {
            line = $0
            sub(/^needs = \[/, "", line)
            sub(/\]$/, "", line)
            gsub(/[",]/, " ", line)
            print line
            exit
        }
    ' "$world"
}

mkdir -p "$out" "$results/$arch" "$results/log"
: >"$results/commands.log"
: >"$results/results.tsv"

for need in $(needs_of "$package"); do
    if [ -d "$out/$arch/$need/dest" ]; then
        continue
    fi
    log=$results/log/stage-$need.log
    printf '%s\n' "cargo run -q -p libc-world -- build $need --arch $arch --jobs 1 --host-alias linux --timeout-secs 900 --world $world --sysroot $sysroot --packages $packages --out $out --results $results --keep" >>"$results/commands.log"
    run_harness build "$need" \
        --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
        --world "$world" --sysroot "$sysroot" --packages "$packages" \
        --out "$out" --results "$results" --keep >"$log" 2>&1
    rc=$?
    status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$results/$arch/$need.json" 2>/dev/null)
    printf '%s\t%s\texit=%s\n' "$need" "${status:-no-status}" "$rc" >>"$results/results.tsv"
    if [ "$rc" -ne 0 ] || [ "$status" != built ]; then
        echo "K600-169: dependency $need is not built (exit $rc); see $log" >&2
        exit 1
    fi
done

log=$results/log/build-$package.log
printf '%s\n' "cargo run -q -p libc-world -- build $package --arch $arch --jobs 1 --host-alias linux --timeout-secs 900 --world $world --sysroot $sysroot --packages $packages --out $out --results $results --keep" >>"$results/commands.log"
run_harness build "$package" \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 900 \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
status=$(sed -n 's/.*"status":"\([^"]*\)".*/\1/p' "$results/$arch/$package.json" 2>/dev/null)
printf '%s\t%s\texit=%s\n' "$package" "${status:-no-status}" "$rc" >>"$results/results.tsv"
if [ "$rc" -ne 0 ] || [ "$status" != built ]; then
    echo "K600-169: $package ${status:-not-built} (exit $rc); see $log" >&2
    tail -n 5 "$log" >&2
    exit 1
fi

echo "K600-169: $package built"
