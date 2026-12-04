#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Assert the K600-185 helix result row. Usage: check.sh <results-root> [status]
# The libc-world build command returns 0 even when a package fails, so the
# package row itself is the test result.

set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: $0 <results-root> [status]" >&2
    exit 2
fi

results=$1
expected=${2:-built}
json=$results/x86_64/helix.json

test -s "$json" || {
    echo "missing result row: $json" >&2
    exit 1
}

python3 - "$json" "$expected" <<'PY'
import json
import sys

row = json.load(open(sys.argv[1], encoding="utf-8"))
status = row["status"]
print(f"helix status={status}")
sys.exit(0 if status == sys.argv[2] else 1)
PY
