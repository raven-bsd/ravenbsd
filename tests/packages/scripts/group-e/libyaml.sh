#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libyaml smoke: load the installed shared object through the guest runtime
# loader. A deliberately missing preload is used as the control, so a loader
# that ignores LD_PRELOAD cannot turn this into a false pass. The package ships
# no client and the image has no compiler; API exercise is deferred.
set -eu

lib="$PKG_ROOT/usr/lib/libyaml.so"
[ -f "$lib" ]

if ! LD_PRELOAD="$lib" /bin/true 2>load.err; then
    echo "libyaml load failed:" >&2
    cat load.err >&2 || true
    exit 1
fi

if LD_PRELOAD="$PKG_ROOT/usr/lib/definitely-missing.so" /bin/true 2>control.err; then
    echo "LD_PRELOAD is not enforced by the guest loader; the load smoke is inconclusive:" >&2
    cat control.err >&2 || true
    exit 1
fi

echo "libyaml-load-ok"
