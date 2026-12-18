#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Generate and compile the DTrace parser, scanner, and their portable support objects.

set -eu
if [ "$#" -ne 3 ]; then
    echo "usage: $0 ARCH SYSROOT OUTPUT_ARCHIVE" >&2
    exit 2
fi

case "$1" in
    x86_64 | aarch64) target="$1-unknown-none" ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
sysroot=$2
output=$3
if [ ! -f "$sysroot/usr/include/sys/types.h" ]; then
    echo "Raven libc headers are missing from $sysroot" >&2
    exit 1
fi
yacc=${YACC:-byacc}
if ! "$yacc" -V >/dev/null 2>&1; then
    echo "Berkeley yacc is required; set YACC to its path" >&2
    exit 1
fi

here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/userland
donor=$here/freebsd
source=$donor/cddl/contrib/opensolaris
common=$source/lib/libdtrace/common
uts=$donor/sys/cddl/contrib/opensolaris/uts/common
directory=$(dirname "$output")
mkdir -p "$directory"
tmp=$(mktemp -d "$directory/.dtrace-frontend.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

"$yacc" -d -o "$tmp/dt_grammar.c" "$common/dt_grammar.y"
"${LEX:-flex}" -o "$tmp/dt_lex.c" "$common/dt_lex.l"
sh "$common/mkerrtags.sh" < "$common/dt_errtags.h" > "$tmp/dt_errtags.c"
sh "$common/mknames.sh" < "$uts/sys/dtrace.h" > "$tmp/dt_names.c"

compile() {
    "${CC:-clang}" --target="$target" --sysroot="$sysroot" -std=c11 -O2 -fPIC \
        -D_DEFAULT_SOURCE -Werror=implicit-function-declaration -Werror=incompatible-pointer-types \
        -isystem "$sysroot/usr/include" -I"$compat" -include "$compat/solaris_types.h" \
        -I"$tmp" -I"$common" -I"$source/lib/libctf/common" \
        -I"$donor/sys/contrib/openzfs/include" -I"$donor/sys/cddl/compat/opensolaris" \
        -I"$uts" -I"$donor/sys" -I"$donor/contrib/elftoolchain/libelf" \
        -I"$donor/lib/libproc" -I"$donor/lib/librtld_db" \
        -c "$1" -o "$tmp/$(basename "$1" .c).o"
}

for generated in "$tmp"/*.c; do
    compile "$generated"
done
for unit in as buf decl dof error ident inttab list map parser pcb pq program regset string strtab xlator; do
    compile "$common/dt_$unit.c"
done

"${AR:-llvm-ar}" rcs "$tmp/dtrace-frontend.a" "$tmp"/*.o
mv "$tmp/dtrace-frontend.a" "$output"
