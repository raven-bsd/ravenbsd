#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# expat group-D test: a malformed document must be rejected with expat's own
# diagnostic and its documented non-zero status.
set -eu

cat "$PKG_ROOT/usr/lib/libexpat.so.1" > /lib/libexpat.so.1
printf '<r><i></r>\n' > bad.xml
status=0
output=$(usr/bin/xmlwf bad.xml 2>&1) || status=$?
if [ "$status" -ne 2 ]; then
    echo "xmlwf exited $status, expected 2" >&2
    echo "$output" >&2
    exit 1
fi
case "$output" in
    *"mismatched tag"*) echo expat-malformed-detected ;;
    *)
        echo "missing diagnostic: $output" >&2
        exit 1
        ;;
esac
