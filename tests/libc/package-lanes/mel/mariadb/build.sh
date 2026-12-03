#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build exactly `mariadb` from the frozen package input against this checkout's
# x86-64 sysroot.
#
# The Debian dfsg source drops the bundled readline/pcre2/zlib/openssl copies,
# so the sysroot must carry them plus the target C++ runtime; stage-sysroot.sh
# merges them from a package-world OUT that has those rows built.
#
# Usage: sh build.sh OUT RESULTS

set -eu

if [ "$#" -ne 2 ]; then
    echo "usage: $0 OUT RESULTS" >&2
    exit 2
fi

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../.." && pwd -P)
out=$1
results=$2
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}

cd "$root"

sh tests/libc/package-lanes/mel/mariadb/stage-sysroot.sh "$out"

cargo run -q -p libc-world -- build mariadb \
    --arch x86_64 --jobs 1 \
    --host-alias linux --link static --timeout-secs 900 \
    --world libc/ravenlibc/world.toml \
    --sysroot build/x86_64/sysroot \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

status=$(python3 - "$results/x86_64/mariadb.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["status"])
PY
)
echo "mariadb: $status"
test "$status" = built
