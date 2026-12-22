/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_NET_BPF_H_
#define _RUMP_BWFM_NET_BPF_H_

#include_next <net/bpf.h>

#ifndef DLT_IEEE802_11
#define DLT_IEEE802_11		105
#define DLT_IEEE802_11_RADIO	127
#endif

void bpf_attach2(struct ifnet *, u_int, u_int, void *);
void bpf_detach(struct ifnet *);
void bpf_mtap3(void *, struct mbuf *, u_int);

#endif /* _RUMP_BWFM_NET_BPF_H_ */
