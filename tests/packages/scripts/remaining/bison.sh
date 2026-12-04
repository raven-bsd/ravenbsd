#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# bison K600-133 test: generate a C parser from a real grammar with the built
# bison and check the generated file carries the parser entry point.
set -eu

work=/tmp/k600-bison
rm -rf "$work"
mkdir -p "$work"
cat > "$work/expr.y" <<'EOF'
%token NUM
%%
input: NUM { $$ = $1; } ;
%%
EOF

usr/bin/bison -o "$work/expr.c" "$work/expr.y"
[ -s "$work/expr.c" ]
case "$(cat "$work/expr.c")" in
    *yyparse*) echo bison-generate-ok ;;
    *)
        echo "generated parser has no yyparse" >&2
        exit 1
        ;;
esac
