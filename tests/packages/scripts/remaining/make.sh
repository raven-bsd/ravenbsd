#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# make K600-133 test: run a real makefile with a variable and a dependency
# chain. The recipe shell is the image's /bin/brush because this image has no
# /bin/sh, and the exact make diagnosis is printed when the recipe fails.
set -eu

work=/tmp/k600-make
rm -rf "$work"
mkdir -p "$work"
cat > "$work/Makefile" <<'EOF'
SHELL := /bin/brush
VALUE := 42

all: build

build: source
	@printf 'make-recipe-ok %s\n' '$(VALUE)'

source:
	@printf 'source\n'
EOF

cd "$work"
status=0
"$PKG_ROOT/usr/bin/make" > make.out 2> make.err || status=$?
printf '%s\n' "$(cat make.out)"
cat make.err >&2 || true
[ "$status" -eq 0 ] || {
    echo "make exit $status" >&2
    exit 1
}
case "$(cat make.out)" in
    *'make-recipe-ok 42'*) ;;
    *)
        echo "make did not run the recipe" >&2
        exit 1
        ;;
esac
