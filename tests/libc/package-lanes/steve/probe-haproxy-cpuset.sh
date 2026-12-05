#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for haproxy's CPU-affinity path on Raven: the BSD-targeted
# build must select the POSIX cpu_set_t representation that ravenlibc
# implements, not FreeBSD's cpuset_t/cpuset_getaffinity (src/cpuset.c,
# include/haproxy/cpuset-t.h).
#
# Usage: sh tests/libc/package-lanes/steve/probe-haproxy-cpuset.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

tar xf "$packages"/haproxy/haproxy_*.orig.tar.gz -C "$work" --strip-components=1

for patch in "$root"/tools/libc-world/patches/haproxy/*.patch; do
    [ -f "$patch" ] || continue
    (cd "$work" && patch -p1 -s <"$patch")
done

cat >"$work/probe.c" <<'EOF'
#define _GNU_SOURCE
#include <sched.h>

#include <haproxy/cpuset-t.h>

_Static_assert(sizeof(CPUSET_REPR) == sizeof(cpu_set_t),
    "Raven's cpuset representation must be the libc cpu_set_t");

static int probe_cpuset(void)
{
	struct hap_cpuset set;

	CPU_ZERO(&set.cpuset);
	CPU_SET(0, &set.cpuset);
	CPU_CLR(0, &set.cpuset);
	CPU_OR(&set.cpuset, &set.cpuset, &set.cpuset);
	CPU_AND(&set.cpuset, &set.cpuset, &set.cpuset);
	if (CPU_ISSET(0, &set.cpuset) || CPU_COUNT(&set.cpuset))
		return 1;
	return sched_getaffinity(0, sizeof(set.cpuset), &set.cpuset) +
	       sched_setaffinity(0, sizeof(set.cpuset), &set.cpuset);
}

int main(void)
{
	return probe_cpuset();
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 -DUSE_CPU_AFFINITY \
    -I"$work/include" \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "haproxy cpuset probe: ok"
