#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# findutils K600-133 test: a real file tree is searched with the built find and
# the matches are consumed with the built xargs; names and counts are checked.
set -eu

work=/tmp/k600-findutils
rm -rf "$work"
mkdir -p "$work/a/b"
printf 'x' > "$work/a/one.txt"
printf 'yy' > "$work/a/b/two.txt"
printf 'zzz' > "$work/a/b/skip.bin"
cd "$work"

set -- $(usr/bin/find a -name '*.txt' -print)
[ "$#" -eq 2 ]
list=$(usr/bin/find a -name '*.txt' -print | /bin/sort)
case "$list" in
    *'a/b/two.txt'*'a/one.txt'*) ;;
    *)
        echo "unexpected find match list: $list" >&2
        exit 1
        ;;
esac
names=$(usr/bin/find a -name '*.txt' -print0 | usr/bin/xargs -0 -n1 /bin/basename | /bin/sort)
[ "$names" = "$(printf 'one.txt\ntwo.txt')" ]
echo findutils-find-xargs-ok
