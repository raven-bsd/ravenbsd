#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K630: compile the strict-C99 socket contract probe against one sysroot.
#
# Inputs:
#   K630_ARCH      target architecture (default x86_64)
#   K630_SYSROOT   sysroot directory (default <root>/build/<arch>/sysroot)
#   K630_WRAPPER   raven-cc wrapper (default <root>/build/<arch>/bin/raven-cc)
#   K630_OUT       harness output root; its <arch>/bin/raven-cc is used when
#                  K630_WRAPPER is unset
#
# The probe exits 0 only when <sys/socket.h> declares socket() and connect()
# under -std=c99. A missing declaration fails with implicit-function-declaration.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)
arch=${K630_ARCH:-x86_64}
sysroot=${K630_SYSROOT:-$root/build/$arch/sysroot}
wrapper=${K630_WRAPPER:-}
if [ -z "$wrapper" ] && [ -n "${K630_OUT:-}" ]; then
    wrapper=$K630_OUT/$arch/bin/raven-cc
fi
if [ -z "$wrapper" ]; then
    wrapper=$root/build/$arch/bin/raven-cc
fi

if [ ! -x "$wrapper" ]; then
    echo "K630: socket strict-C99 probe: wrapper $wrapper is not executable" >&2
    exit 2
fi
if [ ! -d "$sysroot" ]; then
    echo "K630: socket strict-C99 probe: sysroot $sysroot is missing" >&2
    exit 2
fi

out=${K630_PROBE_OUT:-${TMPDIR:-/tmp}/k630-socket-strict-c99.$$.o}
trap 'rm -f "$out"' EXIT HUP INT TERM

if "$wrapper" -std=c99 -Werror=implicit-function-declaration \
    -c "$script_dir/socket-strict-c99.c" -o "$out"; then
    echo "K630: socket strict-C99 probe PASS"
    exit 0
fi
echo "K630: socket strict-C99 probe FAIL: socket/connect are not visible under -std=c99" >&2
exit 1
