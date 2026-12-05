#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# bash K600-133 test: run the built shell over a real script with an array, a
# function and integer arithmetic; every value comes from bash itself.
set -eu

out=$(usr/bin/bash -c 'a=(one two three); f() { echo "${#a[@]}"; }; printf "%s\n" "$((6*7))"; f; printf "%s\n" "${a[2]}"')
printf '%s\n' "$out"
case "$out" in
    *42*3*three) echo bash-arith-array-ok ;;
    *)
        echo "unexpected bash output: $out" >&2
        exit 1
        ;;
esac
