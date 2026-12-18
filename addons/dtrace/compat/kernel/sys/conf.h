/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_CONF_H
#define RAVEN_DTRACE_SYS_CONF_H

#include <stddef.h>
#include <stdint.h>

struct thread;
struct ucred;
struct cdev;

typedef int d_open_t(struct cdev *, int, int, struct thread *);
typedef int d_ioctl_t(struct cdev *, unsigned long, char *, int, const struct ucred *);
typedef void d_priv_dtor_t(void *);

/* The source-level subset used by the pinned DTrace device methods. */
#define D_VERSION 0x5c48c353

struct cdevsw {
	int d_version;
	d_open_t *d_open;
	d_ioctl_t *d_ioctl;
	const char *d_name;
};

enum raven_dtrace_endpoint {
	RAVEN_DTRACE_CONTROL,
	RAVEN_DTRACE_HELPER,
};

struct raven_dtrace_devices {
	const struct cdevsw *control;
	const struct cdevsw *helper;
	uint32_t leases;
};

/* One open description, owned by the kernel transport. Initialize to zero. */
struct cdev {
	struct ucred *si_cred;
	struct raven_dtrace_devices *devices;
	const struct cdevsw *ops;
	void *private_data;
	d_priv_dtor_t *private_dtor;
	int flags;
	unsigned int ioctl_group;
};

/* The module serializes enable/disable. Disable never waits on clients. */
void raven_cdev_enable(struct raven_dtrace_devices *);
int raven_cdev_disable(struct raven_dtrace_devices *);

/*
 * The transport pins the module across every call, including rejected opens,
 * and supplies a kernel credential snapshot of the caller on each request.
 * The opener's credential remains live until close, which follows all
 * in-flight ioctls; each ioctl's caller snapshot is live for that call. The ioctl
 * buffer is staged in aligned kernel memory; output-only buffers are zeroed
 * before dispatch. Nested user pointers in its payload are handled by the driver.
 */
int raven_cdev_open(struct raven_dtrace_devices *, enum raven_dtrace_endpoint,
    struct cdev *, struct ucred *, int, struct thread *);
int raven_cdev_ioctl(struct cdev *, const struct ucred *, unsigned long, void *, size_t,
    struct thread *);
void raven_cdev_close(struct cdev *);

/* Install during d_open, then read during ioctl. */
int raven_cdev_setpriv(struct cdev *, void *, d_priv_dtor_t *);
int raven_cdev_getpriv(const struct cdev *, void **);

#endif
