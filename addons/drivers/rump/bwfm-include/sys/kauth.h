/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_KAUTH_H_
#define _RUMP_BWFM_SYS_KAUTH_H_

#include <rump_kpi.h>

typedef struct kauth_cred *kauth_cred_t;

#define KAUTH_NETWORK_INTERFACE		1
#define KAUTH_REQ_NETWORK_INTERFACE_SETPRIV	1
#define KAUTH_REQ_NETWORK_INTERFACE_GETPRIV	2

static __inline kauth_cred_t
kauth_cred_get(void)
{
	return NULL;
}

static __inline int
kauth_authorize_network(kauth_cred_t cred, int action, int req,
    void *arg1, void *arg2, void *arg3)
{
	(void)cred;
	(void)action;
	(void)req;
	(void)arg1;
	(void)arg2;
	(void)arg3;
	/* Only devd-authorized host services can reach the driver process. */
	return 0;
}

#endif /* _RUMP_BWFM_SYS_KAUTH_H_ */
