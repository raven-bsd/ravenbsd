#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Header probe for the dnsmasq BSD IPv6 interface path: bpf.c includes
# <netinet6/in6_var.h> and reads struct in6_ifreq through
# SIOCGIFAFLAG_IN6 and SIOCGIFALIFETIME_IN6 (src/bpf.c:165-195).
#
# Usage: sh tests/libc/package-lanes/steve/probe-dnsmasq-in6.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
resource=$(clang -print-resource-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cat >"$work/probe.c" <<'EOF'
#include <ifaddrs.h>
#include <string.h>
#include <sys/param.h>
#include <sys/sysctl.h>
#include <sys/ioctl.h>
#include <net/if.h>
#include <net/route.h>
#include <net/if_dl.h>
#include <netinet/if_ether.h>
#include <netinet/in_var.h>
#include <netinet6/in6_var.h>
#include <net/bpf.h>
#include <net/pfvar.h>

_Static_assert(NET_RT_FLAGS == 2, "NET_RT_FLAGS must keep the BSD value 2");
_Static_assert(sizeof(struct in6_ifreq) == IFNAMSIZ + 272,
    "struct in6_ifreq must keep the NetBSD icmp6_ifstat-sized union");

static int probe_bpf(const struct ifaddrs *addrs)
{
	struct ifreq ifr;

	memset(&ifr, 0, sizeof(ifr));
	if (addrs != 0)
		memcpy(ifr.ifr_name, addrs->ifa_name, sizeof(ifr.ifr_name) - 1);
	return ioctl(0, BIOCSETIF, &ifr);
}

static int probe_pf(void)
{
	struct pfioc_table io;
	struct pfr_table table;

	memset(&io, 0, sizeof(io));
	memset(&table, 0, sizeof(table));
	table.pfrt_flags = PFR_TFLAG_PERSIST;
	io.pfrio_buffer = &table;
	io.pfrio_esize = sizeof(table);
	io.pfrio_size = 1;
	return ioctl(0, DIOCRADDTABLES, &io);
}

static int probe_in6(const struct ifaddrs *addrs)
{
	struct in6_ifreq ifr6;

	memset(&ifr6, 0, sizeof(ifr6));
	ifr6.ifr_addr = *((struct sockaddr_in6 *)addrs->ifa_addr);
	if (ioctl(0, SIOCGIFAFLAG_IN6, &ifr6) != -1 &&
	    (ifr6.ifr_ifru.ifru_flags6 & IN6_IFF_TENTATIVE))
		return 1;
	if (ioctl(0, SIOCGIFALIFETIME_IN6, &ifr6) != -1 &&
	    ifr6.ifr_ifru.ifru_lifetime.ia6t_vltime != 0)
		return 2;
	return 0;
}

int main(void)
{
	return probe_in6(0) + probe_bpf(0) + probe_pf();
}
EOF

clang --target=x86_64-unknown-ravenbsd -nostdinc \
    -isystem "$resource/include" \
    -isystem "$root/libc/ravenlibc/arch/x86_64/include" \
    -isystem "$root/libc/ravenlibc/include" \
    -isystem "$packages/dnsmasq/include" \
    -D__ravenbsd__=1 -D__unix__=1 -D__unix=1 \
    -fsyntax-only -Werror -x c "$work/probe.c"
echo "dnsmasq in6 probe: ok"
