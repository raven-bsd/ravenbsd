#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# bison K600-133 test: generate a C parser from a real grammar. Bison needs its
# m4 skeleton directory, which this image does not install under /usr/share, so
# the test points it at the staged tree and runs the generation. Bison also
# needs the m4 program; when it is absent the row reports that exact failure.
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

BISON_PKGDATADIR="$PKG_ROOT/usr/share/bison" \
    usr/bin/bison -o "$work/expr.c" "$work/expr.y"
[ -s "$work/expr.c" ]
case "$(cat "$work/expr.c")" in
    *yyparse*) echo bison-generate-ok ;;
    *)
        echo "generated parser has no yyparse" >&2
        exit 1
        ;;
esac
