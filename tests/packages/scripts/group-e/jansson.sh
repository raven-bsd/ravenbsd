#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# jansson smoke: report what the package installed and prove whether a runnable
# artifact exists. jansson installs only libjansson.a plus headers; a static
# archive cannot execute and the guest image has no C compiler, so this row is
# DEFERRED with the exact cause rather than passed on a content check.
set -u

echo "jansson installed artifacts:"
ls -l usr/lib usr/include
grep -m1 'JANSSON_VERSION ' usr/include/jansson.h 2>/dev/null || true

if [ -e usr/lib/libjansson.so ]; then
    echo "shared-object-present"
    exit 0
fi

echo "DEFERRED: the jansson install tree ships only the static archive usr/lib/libjansson.a and headers; there is no executable or shared object to run, and the guest image has no C compiler to build a consumer." >&2
exit 1
