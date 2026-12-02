#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# cpio group-F test: archive two real files into a newc archive, list the
# archive and extract it into a fresh directory, then read the bytes back.
set -eu

work=/tmp/k600-cpio
rm -rf "$work"
mkdir -p "$work/in" "$work/out"
printf 'alpha\n' > "$work/in/a.txt"
printf 'beta\n' > "$work/in/b.txt"
printf 'a.txt\nb.txt\n' > "$work/list"

(cd "$work/in" && "$PKG_ROOT/usr/bin/cpio" -o -H newc < "$work/list" > "$work/a.cpio")
[ -s "$work/a.cpio" ]

"$PKG_ROOT/usr/bin/cpio" -it < "$work/a.cpio" > "$work/list.out"
[ -s "$work/list.out" ]

(cd "$work/out" && "$PKG_ROOT/usr/bin/cpio" -i -d < "$work/a.cpio")
[ "$(cat "$work/out/a.txt")" = "alpha" ]
[ "$(cat "$work/out/b.txt")" = "beta" ]
echo "cpio-roundtrip-ok"
