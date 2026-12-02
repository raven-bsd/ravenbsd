#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# json-c group-F test: the package installs a shared library, headers, a
# pkg-config file and cmake targets, but no executable. A functional test needs
# a consumer program; the guest has no C compiler or linker to build one, so the
# test records the inventory and fails on the missing consumer instead of
# pretending the library works.
set -eu

echo "== json-c staged files"
ls -l usr/lib usr/include/json-c

[ -x usr/bin/json-c ] || {
    echo "json-c: no executable in the package; the library has no consumer to run" >&2
    exit 1
}
"$PKG_ROOT/usr/bin/json-c" --version
