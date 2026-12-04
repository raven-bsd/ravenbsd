#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# make K600-133 test: run a real makefile with a variable and a dependency
# chain; the recipe output proves the built make parsed and executed it.
set -eu

work=/tmp/k600-make
rm -rf "$work"
mkdir -p "$work"
cat > "$work/Makefile" <<'EOF'
VALUE := 42

all: build

build: source
	@printf 'make-recipe-ok %s\n' '$(VALUE)'

source:
	@printf 'source\n'
EOF

usr/bin/make -C "$work" > "$work/make.out"
printf '%s\n' "$(cat "$work/make.out")"
case "$(cat "$work/make.out")" in
    *'make-recipe-ok 42'*) ;;
    *)
        echo "make did not run the recipe" >&2
        exit 1
        ;;
esac
