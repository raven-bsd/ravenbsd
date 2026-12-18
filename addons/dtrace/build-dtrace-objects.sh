#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the DTrace command object and the currently portable libdtrace objects.

set -eu
if [ "$#" -ne 3 ]; then
    echo "usage: $0 ARCH SYSROOT OUTPUT_DIR" >&2
    exit 2
fi

case "$1" in
    x86_64) target=x86_64-unknown-none; isa=intel; libisa=i386; kernisa=x86 ;;
    aarch64) target=aarch64-unknown-none; isa=aarch64; libisa=aarch64; kernisa=aarch64 ;;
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
uts=$donor/sys/cddl/contrib/opensolaris/uts
d_lib=$donor/cddl/lib/libdtrace
mkdir -p "$output"
tmp=$(mktemp -d "$output/.dtrace-objects.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

"$yacc" -d -o "$tmp/dt_grammar.c" "$common/dt_grammar.y"
"${LEX:-flex}" -o "$tmp/dt_lex.c" "$common/dt_lex.l"
sh "$common/mkerrtags.sh" < "$common/dt_errtags.h" > "$tmp/dt_errtags.c"
sh "$common/mknames.sh" < "$uts/common/sys/dtrace.h" > "$tmp/dt_names.c"

compile() {
    unit_source=$1
    shift
    "${CC:-clang}" --target="$target" --sysroot="$sysroot" -std=c11 -O2 -fPIC \
        -D_DEFAULT_SOURCE -D__FreeBSD__=15 \
        -Werror=implicit-function-declaration -Werror=incompatible-pointer-types \
        -isystem "$sysroot/usr/include" -I"$compat" -I"$here/compat/common" \
        -include string.h -include solaris_types.h \
        -I"$tmp" -I"$common" -I"$source/lib/libctf/common" \
        -I"$donor/sys/contrib/openzfs/include" -I"$donor/sys/cddl/compat/opensolaris" \
        -I"$uts/common" -I"$uts/$isa" -I"$donor/sys" -I"$donor/contrib/elftoolchain/libelf" \
        -I"$donor/cddl/compat/opensolaris/include" -I"$d_lib" \
        -I"$donor/contrib/libxo" \
        -I"$donor/sys/cddl/dev/kinst" -I"$donor/sys/cddl/dev/dtrace/$kernisa" \
        -I"$donor/lib/libproc" -I"$donor/lib/librtld_db" \
        "$@" -c "$unit_source" -o "$tmp/$(basename "$unit_source" .c).o"
}

for generated in "$tmp"/*.c; do
    compile "$generated"
done
for unit in aggregate as buf cc cg consume decl dis dof error handle ident inttab link list map \
    module options parser pcb pid pq print proc program provider regset string strtab \
    sugar work xlator; do
    compile "$common/dt_$unit.c"
done
for unit in dt_open dt_pragma dt_printf dt_subr; do
    patch -s -F 0 -o "$tmp/$unit.c" "$common/$unit.c" "$compat/$unit.patch"
    compile "$tmp/$unit.c"
done
compile "$compat/engine_control.c"
compile "$source/lib/libgen/common/gmatch.c"
compile "$source/lib/libdtrace/$libisa/dt_isadep.c"
if [ "$1" = x86_64 ]; then
    compile "$donor/sys/cddl/dev/dtrace/x86/dis_tables.c" -DDIS_MEM
fi

"${AR:-llvm-ar}" rcs "$tmp/dtrace-frontend.a" "$tmp"/*.o
compile "$source/cmd/dtrace/dtrace.c"

# Keep the donor's bindings and string tables. FreeBSD's negative kernel
# control results are not Raven syscall errno values.
private_errno='ERESTART|EJUSTRETURN|ENOIOCTL|EDIRIOCTL|ERELOOKUP'
sed -E "/^(inline int |#pragma D binding \"[0-9.]+\" |[[:space:]]*errno == )($private_errno)( |$)/d" \
    "$d_lib/errno.d" > "$tmp/errno.d"
cp "$d_lib/signal.d" "$tmp/signal.d"
mkdir -p "$output/d"
mv "$tmp/errno.d" "$tmp/signal.d" "$output/d/"
mv "$tmp/dtrace-frontend.a" "$tmp/dtrace.o" "$output/"
