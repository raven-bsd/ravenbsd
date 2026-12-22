/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_DEVICE_H_
#define _RUMP_BWFM_SYS_DEVICE_H_

#include_next <sys/device.h>

#ifndef CFARGS_NONE
#define CFARGS_NONE	NULL
#endif

void config_mountroot(device_t, void (*)(device_t));
void config_interrupts(device_t, void (*)(device_t));
void config_pending_incr(device_t);
void config_pending_decr(device_t);
void pmf_device_deregister(device_t);
const char *pmf_get_platform(const char *);

#endif /* _RUMP_BWFM_SYS_DEVICE_H_ */
