#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Fail when xz was linked with a sandbox backend. xz's only sandbox methods
# are OpenBSD pledge, FreeBSD Capsicum and Linux Landlock; Raven has none of
# the primitives. The configure row selects upstream's documented
# --enable-sandbox=no, so neither sandbox_init nor the pledge promise strings
# may appear in the binary. A success-returning pledge() would otherwise make
# xz believe a sandbox is active when none is enforced.
#
# usage: xz-no-sandbox.sh BINARY

set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 BINARY" >&2
    exit 2
fi

binary=$1
if [ ! -f "$binary" ]; then
    echo "xz-no-sandbox: not a file: $binary" >&2
    exit 2
fi

if nm "$binary" 2>/dev/null | grep -q ' sandbox_init$'; then
    echo "xz-no-sandbox: sandbox_init is linked; a sandbox backend was compiled in" >&2
    exit 1
fi

if grep -aq 'stdio rpath wpath cpath fattr' "$binary"; then
    echo "xz-no-sandbox: the pledge promise string is present; the pledge path was compiled in" >&2
    exit 1
fi

echo "xz-no-sandbox: no sandbox backend"
