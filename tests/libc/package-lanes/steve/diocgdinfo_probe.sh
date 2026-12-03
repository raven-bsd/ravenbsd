#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for the dosfstools BSD disk-size path: <sys/disklabel.h> must
# declare DIOCGDINFO with the struct disklabel layout dosfstools reads.
#
# Usage: sh tests/libc/package-lanes/steve/diocgdinfo_probe.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#include <sys/ioctl.h>
#include <sys/disklabel.h>

int main(void)
{
	struct disklabel label;
	struct partition *part = &label.d_partitions[0];

	return ioctl(0, DIOCGDINFO, &label) + (int)part->p_size;
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "diocgdinfo probe: ok"
