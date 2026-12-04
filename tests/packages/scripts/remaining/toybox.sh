#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# toybox K600-133 test: run two applets from the built multicall binary, one
# direct and one consuming stdin, and check both outputs.
set -eu

out=$(usr/bin/toybox echo hello)
[ "$out" = "hello" ] || {
    echo "unexpected toybox echo: $out" >&2
    exit 1
}
sorted=$(printf 'b\na\n' | usr/bin/toybox sort)
[ "$sorted" = "$(printf 'a\nb')" ] || {
    printf 'unexpected toybox sort: %s\n' "$sorted" >&2
    exit 1
}
echo toybox-multicall-ok
