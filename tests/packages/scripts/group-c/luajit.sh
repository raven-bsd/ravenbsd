#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# luajit group C test: run a real Lua program and report the exact runtime
# dependencies the staged binary declares, so a load failure names the missing
# library instead of disappearing into an empty exit 127.
set -eu

status=0
usr/bin/luajit -e 'local s=0 for i=1,100 do s=s+i end print(s)' || status=$?
echo "luajit-exit=$status"
for lib in libunwind.so.1; do
    if [ -e "/lib/$lib" ] || [ -e "/usr/lib/$lib" ] || [ -e "$PKG_ROOT/usr/lib/$lib" ]; then
        echo "present $lib"
    else
        echo "missing $lib"
    fi
done
exit "$status"
