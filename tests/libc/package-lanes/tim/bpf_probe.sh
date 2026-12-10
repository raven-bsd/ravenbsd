#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K645: compile the libpcap BPF configure prelude against the Raven sysroot.
# This proves the two capture-surface contracts the package build depends on:
#   * <net/bpf.h> defines BIOCSETIF and the bpf program records;
#   * <net/if.h> exposes the complete link-level sockaddr record for AF_LINK.
#
#   sh tests/libc/package-lanes/tim/bpf_probe.sh
#
# Exit 0 when the probe compiles, 1 when a contract is missing.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)
ARCH=${K645_ARCH:-x86_64}
SYSROOT=${K645_SYSROOT:-$root/build/$ARCH/sysroot}
CC=${K645_CC:-clang}

if ! command -v "$CC" >/dev/null 2>&1; then
    echo "K645: compiler '$CC' not found" >&2
    exit 2
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K645: missing sysroot $SYSROOT" >&2
    exit 2
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/k645-bpf-probe.XXXXXX") || exit 2
trap 'rm -rf "$tmp"' EXIT INT TERM

cat >"$tmp/probe.c" <<'EOF'
#include <sys/types.h>
#include <sys/time.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <net/bpf.h>
#include <net/if.h>

int
main(void)
{
	u_int command = BIOCSETIF;
	struct bpf_program program;
	struct bpf_insn insn;
	unsigned long link_size = sizeof(struct sockaddr_dl);

	insn.code = 0;
	insn.jt = 0;
	insn.jf = 0;
	insn.k = 0;
	program.bf_len = 0;
	program.bf_insns = &insn;
	return (int)(command + program.bf_len + (link_size == 0));
}
EOF

if "$CC" --target=x86_64-unknown-ravenbsd --sysroot="$SYSROOT" \
    -Wall -Werror -c "$tmp/probe.c" -o "$tmp/probe.o" 2>"$tmp/probe.log"; then
    echo "K645: BPF capture probe: ok"
    exit 0
fi

echo "K645: BPF capture probe: failed" >&2
cat "$tmp/probe.log" >&2
exit 1
