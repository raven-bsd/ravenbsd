/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_KERNEL_SYS_CRED_H
#define RAVEN_DTRACE_KERNEL_SYS_CRED_H

#include <stdbool.h>
#include <stdint.h>

struct raven_module_api_v1;

/* An add-on snapshot of Raven IDs. cr_uid and cr_gid are effective IDs. */
typedef struct ucred {
	uint32_t cr_uid, cr_ruid, cr_svuid;
	uint32_t cr_gid, cr_rgid, cr_svgid;
} cred_t;

#define crgetuid(cred) ((cred)->cr_uid)
#define crgetruid(cred) ((cred)->cr_ruid)
#define crgetgid(cred) ((cred)->cr_gid)

int raven_dtrace_cred_init(const struct raven_module_api_v1 *);
void raven_dtrace_cred_fini(void);
bool raven_dtrace_cred_is_root(const cred_t *);
bool raven_dtrace_cred_owns(const cred_t *consumer, const cred_t *target);

/* A borrowed snapshot in the caller's block, or NULL if unavailable. */
cred_t *raven_dtrace_cred_current(cred_t *);
#define CRED() raven_dtrace_cred_current(&(cred_t){ 0 })

/* Make an owned snapshot for a state that outlives the source. */
cred_t *raven_dtrace_cred_clone(const cred_t *);
void raven_dtrace_cred_free(cred_t *);

#endif
