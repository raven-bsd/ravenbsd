#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# coreutils K600-133 test: count the lines of a real file with the built wc.
# The command is exercised directly; a fault is reported with its exact exit.
set -eu

work=/tmp/k600-coreutils-wc
rm -rf "$work"
mkdir -p "$work"
printf 'pear\napple\napple\nbanana\n' > "$work/fruit.txt"
usr/bin/wc -l "$work/fruit.txt" > "$work/wc.out"
lines=$(cat "$work/wc.out")
case "$lines" in
    *4*) echo "coreutils-wc-ok $lines" ;;
    *)
        echo "unexpected wc output: $lines" >&2
        exit 1
        ;;
esac
