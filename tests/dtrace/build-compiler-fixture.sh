#!/bin/bash
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -euo pipefail
root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

arch=$1
case "$arch" in
    x86_64) isa=intel ;;
    aarch64) isa=aarch64 ;;
    *) exit 2 ;;
esac
sysroot=build/$arch/sysroot
zlib=${DTRACE_WORLD:-build/dtrace-world}/$arch/zlib/dest/usr
out=build/fixtures/dtrace-compiler/$arch
live=()
if [ "${DTRACE_LIVE_SMOKE:-0}" = 1 ]; then
    out=build/fixtures/dtrace-live/$arch
    live=(-DRAVEN_DTRACE_LIVE_SMOKE)
fi
donor=addons/dtrace/freebsd
source=$donor/cddl/contrib/opensolaris
lib=$source/lib/libdtrace/common
uts=$donor/sys/cddl/contrib/opensolaris/uts
compat=addons/dtrace/compat/userland

sh addons/dtrace/build-dtrace-objects.sh "$arch" "$sysroot" "$out"
sh addons/dtrace/build-libs.sh "$arch" "$sysroot" "$zlib" "$out"

cc=("${CC:-clang}" --target="$arch-unknown-linux-gnu" --sysroot="$sysroot"
    -D_DEFAULT_SOURCE -D__FreeBSD__=15 -isystem "$sysroot/usr/include"
    -I"$compat" -Iaddons/dtrace/compat/common -include string.h -include solaris_types.h -I"$lib"
    -I"$uts/common" -I"$uts/$isa" -I"$donor/sys"
    -I"$donor/sys/contrib/openzfs/include" -I"$donor/sys/cddl/compat/opensolaris"
    -I"$donor/cddl/compat/opensolaris/include" -I"$donor/cddl/lib/libdtrace"
    -I"$donor/lib/libproc" -I"$donor/lib/librtld_db" -I"$source/lib/libctf/common"
    -I"$donor/contrib/elftoolchain/libelf")
"${cc[@]}" -c -O2 "$lib/dt_proc.c" -o "$out/dt_proc.o"
"${OBJCOPY:-llvm-objcopy}" --redefine-sym main=dtrace_cli_main "$out/dtrace.o" "$out/dtrace-cli.o"

# Only the fixture links with empty discovery and a trap for unsupported
# process operations. Do not mask unexpected linker failures.
platform_stops=()
for symbol in kldfirstmod kldload kldstat modfind modnext modstat \
    proc_addr2map proc_addr2sym proc_attach proc_bkptdel proc_bkptexec \
    proc_bkptregadj proc_bkptset proc_continue proc_create proc_detach \
    proc_getlwpstatus proc_getwstat proc_iter_objs proc_iter_symbyaddr \
    proc_name2ctf proc_name2map proc_name2sym proc_objname proc_rdagent \
    proc_read proc_regget proc_state proc_updatesyms proc_wstatus rd_errstr \
    rd_event_addr rd_event_enable rd_event_getmsg; do
    platform_stops+=("-Wl,--defsym=$symbol=unexpected_platform_call")
done
if [ "$arch" = x86_64 ]; then
    platform_stops+=("-Wl,--defsym=proc_getmodel=unexpected_platform_call")
fi
builtins=()
if [ "$arch" = aarch64 ]; then
    builtins=("$(sh addons/dtrace/aarch64-builtins.sh)")
fi

"${cc[@]}" -fuse-ld=lld -nostdlib -static -Wl,-z,max-page-size=4096 \
    -Wl,--wrap=sysctlbyname \
    "${platform_stops[@]}" "${live[@]}" "$sysroot/usr/lib/crt1.o" "$sysroot/usr/lib/crti.o" \
    tests/dtrace/compiler_smoke.c "$out/dtrace-cli.o" "$out/dt_proc.o" "$out/dtrace-frontend.a" \
    "$out/libctf.a" "$out/libelf.a" "$out/libxo.a" "$zlib/lib/libz.a" \
    "${builtins[@]}" "$sysroot/usr/lib/libc.a" "$sysroot/usr/lib/crtn.o" -o "$out/compiler-smoke"
chmod +x "$out/compiler-smoke"
cargo run -q --locked -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" /init="$out/compiler-smoke"
