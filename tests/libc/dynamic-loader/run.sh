#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-135 acceptance harness: the shared-app exec path and the /bin/ssh-keygen page fault on
# the 0.1.0-ufs release image.
#
# The harness builds two fixtures against the current sysroot:
#   hello      a static C program that uses stdio (the control: the static C start path works)
#   hello-dyn  a shared application with PT_INTERP=/usr/libexec/ld-elf.so.1 and DT_NEEDED libc.so.1
#
# It then copies the profile images, installs both fixtures, boots the guest, and checks:
#   K600-135-R01/R02  a shared app under /opt executes through /usr/libexec/ld-elf.so.1
#   K600-135-R03      /bin/ssh-keygen completes without a rip=0 page fault
#
# Usage: sh tests/libc/dynamic-loader/run.sh [--candidate <sha>]
#
# Exit 0 only when both guests rows are green. A red row prints the exact serial evidence.
set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

candidate=""
while [ $# -gt 0 ]; do
    case "$1" in
        --candidate) candidate=$2; shift 2 ;;
        *) echo "dynamic-loader: unknown argument $1" >&2; exit 2 ;;
    esac
done

head=$(git rev-parse HEAD)
if [ -n "$candidate" ] && [ "${head#"$candidate"}" = "$head" ]; then
    echo "dynamic-loader: candidate $candidate is not an ancestor of HEAD $head" >&2
    exit 2
fi

logdir=${K600_LANE_RESULTS:-$root/build/k600-135}
mkdir -p "$logdir"

echo "dynamic-loader: building fixtures"
sh tests/libc/dynamic-loader/build.sh

echo "dynamic-loader: boot probe"
if ! cargo xtask qtest --case tests/libc/dynamic-loader/boot-probe.toml --arch x86_64 \
    > "$logdir/probe.log" 2>&1; then
    probe_red=1
else
    probe_red=0
fi
if [ ! -f build/qtest/dynamic-loader-probe.log ]; then
    echo "dynamic-loader: the probe produced no serial log" >&2
    exit 1
fi
cp build/qtest/dynamic-loader-probe.log "$logdir/probe-serial.log"

status=0
grep -q '^HELLO=0$' "$logdir/probe-serial.log" || {
    echo "FAIL K600-135-R01 control: the static C fixture did not run" >&2
    status=1
}
if grep -q '^DYN=0$' "$logdir/probe-serial.log"; then
    echo "PASS K600-135-R01: the shared /opt app ran under the loader"
else
    echo "FAIL K600-135-R01: the shared /opt app did not execute:" >&2
    grep -aE 'DYN=|command not found|cannot load|ld-elf' "$logdir/probe-serial.log" | tail -5 >&2
    status=1
fi
if grep -q '^keygen-ok$' "$logdir/probe-serial.log"; then
    echo "PASS K600-135-R03: /bin/ssh-keygen completed"
else
    echo "FAIL K600-135-R03: /bin/ssh-keygen did not complete:" >&2
    grep -aE 'fault-regs|ssh-keygen|KEYGEN=' "$logdir/probe-serial.log" | tail -5 >&2
    status=1
fi
if grep -q 'STREAM=PASS' "$logdir/probe-serial.log"; then
    echo "PASS K600-123-1: the exec child read the blocking multi-megabyte stream"
else
    echo "FAIL K600-123-1: the exec child did not read the blocking stream:" >&2
    grep -aE 'k135stream|STREAMRC=' "$logdir/probe-serial.log" | tail -5 >&2
    status=1
fi

if [ "$status" -eq 0 ]; then
    echo "dynamic-loader: PASSED"
else
    echo "dynamic-loader: FAILED" >&2
    [ "$probe_red" -eq 1 ] || true
fi
exit "$status"
