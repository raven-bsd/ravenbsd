/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Generated-interface shape for the FreeBSD mmcbr interface.  First-party
 * code written from sys/dev/mmc/mmcbr_if.m (BSD-2-Clause) so the unmodified
 * sdhci driver can be called through the host's kobj shim.
 */

#ifndef _MMCBR_IF_H_
#define _MMCBR_IF_H_

#include <dev/mmc/bridge.h>

typedef int (*mmcbr_update_ios_t)(device_t, device_t);
typedef int (*mmcbr_switch_vccq_t)(device_t, device_t);
typedef int (*mmcbr_tune_t)(device_t, device_t, bool);
typedef int (*mmcbr_retune_t)(device_t, device_t, bool);
typedef int (*mmcbr_request_t)(device_t, device_t, struct mmc_request *);
typedef int (*mmcbr_get_ro_t)(device_t, device_t);
typedef int (*mmcbr_acquire_host_t)(device_t, device_t);
typedef int (*mmcbr_release_host_t)(device_t, device_t);

extern struct kobjop_desc mmcbr_update_ios_desc;
extern struct kobjop_desc mmcbr_switch_vccq_desc;
extern struct kobjop_desc mmcbr_tune_desc;
extern struct kobjop_desc mmcbr_retune_desc;
extern struct kobjop_desc mmcbr_request_desc;
extern struct kobjop_desc mmcbr_get_ro_desc;
extern struct kobjop_desc mmcbr_acquire_host_desc;
extern struct kobjop_desc mmcbr_release_host_desc;

static inline int
MMCBR_UPDATE_IOS(device_t brdev, device_t reqdev)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_update_ios_desc);
	return (((mmcbr_update_ios_t)m->func)(brdev, reqdev));
}

static inline int
MMCBR_SWITCH_VCCQ(device_t brdev, device_t reqdev)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_switch_vccq_desc);
	return (((mmcbr_switch_vccq_t)m->func)(brdev, reqdev));
}

static inline int
MMCBR_TUNE(device_t brdev, device_t reqdev, bool hs400)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_tune_desc);
	return (((mmcbr_tune_t)m->func)(brdev, reqdev, hs400));
}

static inline int
MMCBR_RETUNE(device_t brdev, device_t reqdev, bool reset)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_retune_desc);
	return (((mmcbr_retune_t)m->func)(brdev, reqdev, reset));
}

static inline int
MMCBR_REQUEST(device_t brdev, device_t reqdev, struct mmc_request *req)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_request_desc);
	return (((mmcbr_request_t)m->func)(brdev, reqdev, req));
}

static inline int
MMCBR_GET_RO(device_t brdev, device_t reqdev)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_get_ro_desc);
	return (((mmcbr_get_ro_t)m->func)(brdev, reqdev));
}

static inline int
MMCBR_ACQUIRE_HOST(device_t brdev, device_t reqdev)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_acquire_host_desc);
	return (((mmcbr_acquire_host_t)m->func)(brdev, reqdev));
}

static inline int
MMCBR_RELEASE_HOST(device_t brdev, device_t reqdev)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)brdev)->ops->cls, NULL,
	    &mmcbr_release_host_desc);
	return (((mmcbr_release_host_t)m->func)(brdev, reqdev));
}

#endif /* _MMCBR_IF_H_ */
