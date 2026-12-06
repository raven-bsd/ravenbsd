#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-POSTMERGE-QUALIFY: rebuild and guest-qualify K600 rows 66 (socat),
# 145 (ripgrep) and 146 (fd) with exactly one named package per lane call.
#
# Usage:
#   sh tests/libc/package-lanes/steve/postmerge_qualify.sh [--artifacts DIR]
#       [--esp IMG] [--disk IMG] [--merged-commit SHA]
#
# The default artifact root is
# <workspace>/ravenbsd-prjmgmt/tickets/evidence/artifacts/K600-POSTMERGE-QUALIFY.
# The default guest image is the 0.1.0-ufs profile pair under build/x86_64.
# A run refuses to overwrite an existing per-row build result so a failed run
# keeps its result JSON, matrix and serial log for the report.
#
# Exit codes: 0 all six steps and all row checks pass; 1 a step or row check
# failed; 2 usage or a missing input.

set -eu

packages="socat ripgrep fd"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
root=$(CDPATH= cd -- "$here/../../../.." && pwd -P)
root_logical=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)

find_prjmgmt() {
    base=$1
    while [ "$base" != "/" ]; do
        if [ -f "$base/ravenbsd-prjmgmt/Makefile" ]; then
            printf '%s\n' "$base/ravenbsd-prjmgmt"
            return 0
        fi
        base=$(dirname -- "$base")
    done
    return 1
}

usage() {
    cat <<'EOF'
usage: postmerge_qualify.sh [--artifacts DIR] [--esp IMG] [--disk IMG]
                            [--merged-commit SHA]
EOF
}

artifacts=
esp=$root/build/x86_64/0.1.0-ufs-esp.img
disk=$root/build/x86_64/0.1.0-ufs-root.img
merged=

while [ "$#" -gt 0 ]; do
    case $1 in
        --artifacts) artifacts=$2; shift 2 ;;
        --esp) esp=$2; shift 2 ;;
        --disk) disk=$2; shift 2 ;;
        --merged-commit) merged=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "postmerge-qualify: unknown argument $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -z "$artifacts" ]; then
    prjmgmt=$(find_prjmgmt "$root_logical" || find_prjmgmt "$root") || {
        echo "postmerge-qualify: cannot locate ravenbsd-prjmgmt; pass --artifacts" >&2
        exit 2
    }
    artifacts=$prjmgmt/tickets/evidence/artifacts/K600-POSTMERGE-QUALIFY
fi

if [ ! -f "$esp" ]; then
    echo "postmerge-qualify: missing guest ESP $esp" >&2
    exit 2
fi
if [ ! -f "$disk" ]; then
    echo "postmerge-qualify: missing guest root disk $disk" >&2
    exit 2
fi

candidate=$(git -C "$root" rev-parse HEAD)
if [ -z "$merged" ]; then
    merged=$candidate
fi

mkdir -p "$artifacts"
manifest=$artifacts/qualification.tsv
: >"$manifest"

# dynamic_guest.py stages each group into a copy of the UFS root with the
# host-side ufs-inject tool; build the lane prerequisite before the rows.
echo "=== prerequisite: ufs-inject"
if ! (cd "$root" && timeout 300 cargo build -q -p ufs-inject) \
    >"$artifacts/build-ufs-inject.log" 2>&1; then
    echo "postmerge-qualify: ufs-inject build failed" >&2
    cat "$artifacts/build-ufs-inject.log" >&2
    exit 2
fi

for package in $packages; do
    case $package in
        socat) row=66 ;;
        ripgrep) row=145 ;;
        fd) row=146 ;;
    esac
    results=$artifacts/results/$package
    guest=$artifacts/guest/$package
    result_json=$results/x86_64/$package.json
    if [ -e "$result_json" ]; then
        echo "postmerge-qualify: refusing to overwrite $result_json" >&2
        exit 2
    fi
    mkdir -p "$results" "$guest"
    build_log=$artifacts/build-$package.log
    guest_log=$artifacts/guest-$package.log

    echo "=== row $row $package: build"
    build_status=0
    timeout 300 env K600_LANE_RESULTS="$results" \
        sh "$here/build.sh" "$package" >"$build_log" 2>&1 || build_status=$?
    printf 'build %s: exit=%s\n' "$package" "$build_status"
    cat "$build_log"

    echo "=== row $row $package: guest"
    guest_status=0
    timeout 180 env RAVEN_K600_ESP="$esp" RAVEN_K600_DISK="$disk" \
        sh "$here/dynamic-guest.sh" --results "$results" --only "$package" \
        --accel kvm --smp 2 --out "$guest" >"$guest_log" 2>&1 || guest_status=$?
    printf 'guest %s: exit=%s\n' "$package" "$guest_status"
    cat "$guest_log"

    printf '%s\t%s\t%s\t%s\n' "$package" "$row" "$build_status" "$guest_status" >>"$manifest"
done

python3 - "$artifacts" "$candidate" "$merged" "$esp" "$disk" <<'PY'
import json
import sys
from pathlib import Path

artifacts = Path(sys.argv[1])
candidate = sys.argv[2]
merged = sys.argv[3]
esp = Path(sys.argv[4])
disk = Path(sys.argv[5])

rows = []
overall = True
for line in (artifacts / "qualification.tsv").read_text(encoding="utf-8").splitlines():
    package, row_number, build_exit, guest_exit = line.split("\t")
    result_file = artifacts / "results" / package / "x86_64" / f"{package}.json"
    matrix_file = artifacts / "guest" / package / "guest-matrix.json"
    build = {}
    matrix = {}
    row = None
    serial = None
    if result_file.is_file():
        build = json.loads(result_file.read_text(encoding="utf-8"))
    if matrix_file.is_file():
        matrix = json.loads(matrix_file.read_text(encoding="utf-8"))
        row = next(
            (item for item in matrix.get("rows", []) if item.get("name") == package),
            None,
        )
        trace = row.get("trace") if row else None
        if trace:
            serial = next(
                (
                    group / trace
                    for group in sorted((artifacts / "guest" / package).glob("group-*"))
                    if (group / trace).is_file()
                ),
                None,
            )
    passed = (
        build_exit == "0"
        and guest_exit == "0"
        and build.get("status") == "built"
        and matrix.get("candidate") == candidate
        and row is not None
        and row.get("status") == "pass"
        and row.get("exit") == 0
        and serial is not None
        and serial.stat().st_size > 0
    )
    overall = overall and passed
    rows.append(
        {
            "row": int(row_number),
            "package": package,
            "merged_commit": merged,
            "candidate": candidate,
            "build": {
                "command": [
                    "sh",
                    "tests/libc/package-lanes/steve/build.sh",
                    package,
                ],
                "environment": {"K600_LANE_RESULTS": f"results/{package}"},
                "exit_code": int(build_exit),
                "status": build.get("status"),
                "result": str(result_file.relative_to(artifacts)),
                "log": f"build-{package}.log",
            },
            "guest": {
                "command": [
                    "sh",
                    "tests/libc/package-lanes/steve/dynamic-guest.sh",
                    "--results",
                    f"results/{package}",
                    "--only",
                    package,
                    "--accel",
                    "kvm",
                    "--smp",
                    "2",
                    "--out",
                    f"guest/{package}",
                ],
                "environment": {"RAVEN_K600_ESP": str(esp), "RAVEN_K600_DISK": str(disk)},
                "exit_code": int(guest_exit),
                "status": row.get("status") if row else None,
                "exit": row.get("exit") if row else None,
                "matrix": str(matrix_file.relative_to(artifacts)),
                "serial": str(serial.relative_to(artifacts)) if serial else None,
                "log": f"guest-{package}.log",
            },
            "qualification": "pass" if passed else "fail",
        }
    )

(artifacts / "qualification.json").write_text(
    json.dumps(
        {
            "ticket": "K600-POSTMERGE-QUALIFY",
            "merged_commit": merged,
            "candidate": candidate,
            "guest_image": {"esp": str(esp), "disk": str(disk)},
            "rows": rows,
            "result": "pass" if overall else "fail",
        },
        indent=2,
    )
    + "\n",
    encoding="utf-8",
)
sys.exit(0 if overall else 1)
PY

printf 'qualified: %s\n' "$artifacts/qualification.json"
