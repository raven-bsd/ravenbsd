#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-208 pool placeholder pin gate. Checks that the 34 staged pool rows in
# world.toml carry the staged version, URL, SHA-256 and tarball, that only the
# three intentional placeholders (meson, fmt, mercurial) remain, and that every
# staged archive matches its own SHA256SUMS file.
#
#   sh tests/libc/package-lanes/phil/pool-staging/check-placeholder-pins.sh
#
#   K600_208_WORLD     world manifest (default: this checkout's)
#   K600_208_PACKAGES  ravenbsd-packages directory (default: discovered upward)
#   K600_208_RESULTS   result directory (default: this lane's results)
set -eu

pinned="abuild apk-tools bat bats-core bc-dc boost-subset brush etcd exim fd
glib go google-benchmark harfbuzz helix ksh libc-test libiconv libpng lighttpd
lmbench mandoc nushell openrsync openvpn postgresql ripgrep squid starship
stress-ng-subset util-linux-subset uutils-coreutils wireguard-tools zlib-ng"
intentional="fmt mercurial meson"

root=$(git rev-parse --show-toplevel)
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
        directory=$(dirname "$directory")
    done
}

world=${K600_208_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_208_PACKAGES:-$(find_up "$root" ravenbsd-packages)} || {
    echo "K600-208: ravenbsd-packages not found above $root" >&2
    exit 2
}
results=${K600_208_RESULTS:-$root/tests/libc/package-lanes/phil/pool-staging/results}

if [ ! -f "$world" ]; then
    echo "K600-208: missing world manifest $world" >&2
    exit 2
fi

mkdir -p "$results"

# Print a string field of the [[package]] block named $1. Blocks are separated
# by blank lines; every field is a single-line TOML string assignment.
field() {
    name=$1
    key=$2
    awk -v name="$name" -v key="$key" '
        BEGIN { RS = ""; FS = "\n" }
        {
            matched = 0
            value = ""
            for (i = 1; i <= NF; i++) {
                if ($i == "name = \"" name "\"") {
                    matched = 1
                }
                if (index($i, key " = \"") == 1) {
                    value = $i
                    sub("^" key " = \"", "", value)
                    sub("\"$", "", value)
                }
            }
            if (matched) {
                print value
                exit
            }
        }
    ' "$world"
}

fail=0
checked=0
: >"$results/pins.tsv"

for name in $pinned; do
    checked=$((checked + 1))
    if [ "$(field "$name" name)" != "$name" ]; then
        echo "K600-208: $name missing from $world" >&2
        fail=$((fail + 1))
        continue
    fi
    manifest=$packages/$name/package.toml
    sums=$packages/$name/SHA256SUMS
    if [ ! -f "$manifest" ] || [ ! -f "$sums" ]; then
        echo "K600-208: $name has no staged package.toml/SHA256SUMS" >&2
        fail=$((fail + 1))
        continue
    fi
    version=$(field "$name" version)
    url=$(field "$name" url)
    sha256=$(field "$name" sha256)
    tarball=$(field "$name" tarball)
    staged_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$manifest")
    staged_url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$manifest")
    staged_sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$manifest")
    sums_line=$(cat "$sums")
    sums_sha256=${sums_line%% *}
    sums_tarball=${sums_line#* }
    sums_tarball=${sums_tarball# }

    row=ok
    for value in "$version" "$url" "$sha256" "$tarball"; do
        if [ -z "$value" ] || [ "$value" = "PLACEHOLDER" ]; then
            row=placeholder
        fi
    done
    if [ "$version" != "$staged_version" ]; then
        row=version-mismatch
    fi
    if [ "$url" != "$staged_url" ]; then
        row=url-mismatch
    fi
    if [ "$sha256" != "$staged_sha256" ] || [ "$sha256" != "$sums_sha256" ]; then
        row=sha256-mismatch
    fi
    if [ "$tarball" != "$sums_tarball" ]; then
        row=tarball-mismatch
    fi
    if [ ! -f "$packages/$name/$tarball" ]; then
        row=archive-missing
    elif ! ( cd "$packages/$name" && printf '%s  %s\n' "$sha256" "$tarball" | sha256sum -c --quiet - ); then
        row=archive-hash-mismatch
    fi
    printf '%s\t%s\t%s\t%s\n' "$name" "$version" "$tarball" "$row" >>"$results/pins.tsv"
    if [ "$row" != "ok" ]; then
        echo "K600-208: $name $row" >&2
        fail=$((fail + 1))
    fi
done

actual=$(awk '
    BEGIN { RS = ""; FS = "\n" }
    {
        name = ""
        version = ""
        for (i = 1; i <= NF; i++) {
            if (index($i, "name = \"") == 1) {
                name = $i
                sub("^name = \"", "", name)
                sub("\"$", "", name)
            }
            if (index($i, "version = \"") == 1) {
                version = $i
                sub("^version = \"", "", version)
                sub("\"$", "", version)
            }
        }
        if (version == "PLACEHOLDER") {
            print name
        }
    }
' "$world" | sort | tr '\n' ' ')
actual=${actual% }

if [ "$actual" != "$intentional" ]; then
    echo "K600-208: remaining placeholders are '$actual', expected '$intentional'" >&2
    fail=$((fail + 1))
fi

printf 'K600-208: %d pinned rows checked, %d failed, remaining placeholders: %s\n' \
    "$checked" "$fail" "${actual:-none}"
if [ "$fail" -eq 0 ]; then
    exit 0
fi
exit 1
