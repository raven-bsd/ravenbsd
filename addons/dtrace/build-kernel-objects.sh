#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
if [ "$#" -ne 2 ] && [ "$#" -ne 3 ]; then
    echo "usage: $0 ARCH OUTPUT_DIR [ENGINE_SYSROOT]" >&2
    exit 2
fi

target=$1-unknown-none
out=$2
sysroot=${3:-}
case "$1" in
    x86_64) regisa=x86; set -- -mno-red-zone ;;
    aarch64) regisa=aarch64; set -- -mgeneral-regs-only -mno-outline-atomics ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/kernel
donor=$here/freebsd/sys
opensolaris=$donor/cddl/compat/opensolaris
uts=$donor/cddl/contrib/opensolaris/uts
util=$uts/../common/util
engine=$uts/common/dtrace
driver=$donor/cddl/dev/dtrace
libc=$here/../../libc/ravenlibc/include
module=$here/../../crates/raven-module/include
mkdir -p "$out"
staged=$(mktemp -d "$out/.dtrace-kernel.XXXXXXXX")
trap 'rm -rf -- "$staged"' EXIT

compile() {
    unit=$1
    shift
    "${CC:-clang}" --target="$target" -std=c11 -O2 -ffreestanding -fPIE \
        -fno-omit-frame-pointer -fno-optimize-sibling-calls \
        -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
        -Werror=atomic-alignment -Werror=implicit-function-declaration \
        -I"$compat" -I"$module" -I"$opensolaris" \
        "$@" -c "$unit" -o "$out/$(basename "$unit" .c).o"
}

for unit in "$engine/dtrace_xoroshiro128_plus.c" "$compat/atomic.c" "$compat/cdev.c" \
    "$compat/usercopy.c" "$compat/cpuvar.c" "$compat/kmem.c" "$compat/modctl.c" \
    "$compat/cred.c" "$compat/callout.c" "$compat/diagnostic.c" "$compat/taskq.c" \
    "$compat/eventhandler.c" "$compat/preload.c" "$compat/random.c" "$compat/unr.c" \
    "$compat/engine_lifecycle.c" "$compat/kernel_stack.c"; do
    compile "$unit" "$@" -idirafter "$libc"
done
compile "$compat/registers.c" "$@" -I"$driver/$regisa" -idirafter "$libc"
compile "$compat/user_stack.c" "$@" -I"$driver/$regisa" -idirafter "$libc"
compile "$compat/probe_args.c" "$@" -I"$driver/$regisa" -idirafter "$libc"
cp "$here/freebsd/stand/libsa/printf.c" "$staged/"
patch -s --batch -F 0 -d "$staged" -p0 < "$compat/printf.patch"
compile "$staged/printf.c" "$@" -D_KERNEL -I"$donor" -idirafter "$libc"

if [ -n "$sysroot" ]; then
    compile "$compat/dtrace_control.c" "$@" -idirafter "$libc"
    cp "$engine/dtrace.c" "$driver/dtrace_ioctl.c" "$driver/dtrace_load.c" \
        "$driver/dtrace_unload.c" "$driver/dtrace_vtime.c" "$staged/"
    mkdir "$staged/sys"
    cp "$uts/common/sys/dtrace_impl.h" "$staged/sys/"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-cdev.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-modctl.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-cred.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-mutex.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-callout.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-taskq.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-includes.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-events.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-xcall.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-lifecycle.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-lock.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-getf.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-arithmetic.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-thread-ids.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-preload.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-seed.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-buffer-limit.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-probe-context.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-sysctl.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-panic.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-unr.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-thread-tag.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-module-events.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-owner.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-registers.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-vtime.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-exec-metadata.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-errno.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-ancestry.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-tls.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-signals.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-helper-owner.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-helper-lifecycle.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-probe-args.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-probe-memory.patch"
    patch -s --batch -F 0 -d "$staged" -p0 < "$compat/dtrace-control.patch"
    for unit in "$staged/dtrace.c" "$compat/syscall_provider.c" "$compat/sched_provider.c"; do
        compile "$unit" "$@" --sysroot="$sysroot" \
            -D_KERNEL -D__FreeBSD__=15 -D_DEFAULT_SOURCE -DEARLY_AP_STARTUP \
            -isystem "$sysroot/usr/include" -I"$here/compat/common" \
            -include solaris_types.h -I"$staged" -I"$engine" -I"$driver" \
            -I"$donor" -I"$uts/common" -I"$util"
    done
fi
