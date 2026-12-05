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

find=$PKG_ROOT/usr/bin/find
xargs=$PKG_ROOT/usr/bin/xargs
$find "$work/a" -name '*.txt' > "$work/matches.txt"
count=$(/bin/wc -l < "$work/matches.txt")
if [ "$count" -ne 2 ]; then
    echo "find returned $count matches" >&2
    cat "$work/matches.txt" >&2
    exit 1
fi
list=$(/bin/sort "$work/matches.txt")
case "$list" in
    *'a/b/two.txt'*'a/one.txt'*) ;;
    *)
        echo "unexpected find match list: $list" >&2
        exit 1
        ;;
esac
$find "$work/a" -name '*.txt' -print0 | $xargs -0 -n1 /bin/basename > "$work/names.txt"
names=$(/bin/sort "$work/names.txt")
[ "$names" = "$(printf 'one.txt\ntwo.txt')" ] || {
    echo "unexpected xargs names: $names" >&2
    exit 1
}
echo findutils-find-xargs-ok
