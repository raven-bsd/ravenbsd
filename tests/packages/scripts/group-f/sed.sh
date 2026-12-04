#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# sed group-F test: print one addressed line of a real file and substitute a
# word in place, then read the file back.
set -eu

work=/tmp/k600-sed
rm -rf "$work"
mkdir -p "$work"
printf 'alpha\nbeta\ngamma\n' > "$work/in.txt"

[ "$("$PKG_ROOT/usr/bin/sed" -n '2p' "$work/in.txt")" = "beta" ]
"$PKG_ROOT/usr/bin/sed" 's/gamma/GAMMA/' "$work/in.txt" > "$work/out.txt"
[ "$("$PKG_ROOT/usr/bin/sed" -n '3p' "$work/out.txt")" = "GAMMA" ]
cat "$work/out.txt"
echo "sed-ok"
