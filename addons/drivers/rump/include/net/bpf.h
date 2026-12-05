/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * BPF tap names.  The rump host has no bpf device; the tap is a counted
 * no-op so the driver's data path stays intact.
 */

#ifndef _RUMP_NET_BPF_H_
#define _RUMP_NET_BPF_H_

#include <rump_kpi.h>
#include <sys/mbuf.h>
#include <net/if.h>

#define BPF_D_IN	0
#define BPF_D_OUT	1

void bpf_mtap(struct ifnet *, struct mbuf *, u_int);

#endif /* _RUMP_NET_BPF_H_ */
