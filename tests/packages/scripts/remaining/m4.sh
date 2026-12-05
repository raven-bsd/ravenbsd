#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# m4 K600-133 test: expand a real macro file with the built m4; the file uses a
# user macro with two expansions and the builtin eval.
set -eu

work=/tmp/k600-m4
rm -rf "$work"
mkdir -p "$work"
cat > "$work/macros.m4" <<'EOF'
define(`twice', `$1 $1')
twice(`raven')
eval(2**10)
EOF

out=$(usr/bin/m4 "$work/macros.m4")
printf '%s\n' "$out"
case "$out" in
    *'raven raven'*1024*) echo m4-macro-expand-ok ;;
    *)
        echo "unexpected m4 expansion" >&2
        exit 1
        ;;
esac
