#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# coreutils K600-133 test: a real text pipeline. sort, uniq, wc and cut run on
# files created by the test and the exact resulting lines are compared.
set -eu

work=/tmp/k600-coreutils
rm -rf "$work"
mkdir -p "$work"
printf 'pear\napple\napple\nbanana\n' > "$work/fruit.txt"
printf '1,alpha\n2,beta\n3,gamma\n' > "$work/rows.csv"

usr/bin/sort "$work/fruit.txt" > "$work/sorted.txt"
usr/bin/uniq -c "$work/sorted.txt" > "$work/uniq.txt"
lines=$(usr/bin/wc -l < "$work/fruit.txt")
[ "$lines" -eq 4 ]
usr/bin/cut -d, -f2 "$work/rows.csv" > "$work/cols.txt"

first=$(usr/bin/head -1 "$work/uniq.txt")
case "$first" in
    *'2 apple'*) ;;
    *)
        echo "uniq -c did not count the duplicate apple" >&2
        exit 1
        ;;
esac
[ "$(cat "$work/cols.txt")" = "$(usr/bin/printf 'alpha\nbeta\ngamma')" ]
echo coreutils-pipeline-ok
