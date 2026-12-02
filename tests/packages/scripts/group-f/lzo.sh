#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# lzo group-F test: the package installs liblzo2, headers, a pkg-config file and
# documentation, but no executable (lzop is a separate pool package and is not
# staged here). A functional test needs a consumer program; the guest has no C
# compiler or linker to build one, so the test records the inventory and fails
# on the missing consumer instead of pretending the library works.
set -eu

echo "== lzo staged files"
ls -l usr/lib usr/include/lzo

[ -x usr/bin/lzop ] || {
    echo "lzo: no executable in the package; the library has no consumer to run" >&2
    exit 1
}
"$PKG_ROOT/usr/bin/lzop" --version
