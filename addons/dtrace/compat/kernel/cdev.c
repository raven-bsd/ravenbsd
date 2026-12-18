/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <sys/conf.h>
#include <sys/cred.h>
#include <sys/ioccom.h>
#include <bits/errno.h>

/* The enabled bit and open count share one atomic word, so the last close
 * cannot race a new open into a successfully disabled device. */
#define ENABLED (UINT32_C(1) << 31)

void
raven_cdev_enable(struct raven_dtrace_devices *devices)
{
	__atomic_fetch_or(&devices->leases, ENABLED, __ATOMIC_RELEASE);
}

int
raven_cdev_disable(struct raven_dtrace_devices *devices)
{
	uint32_t expected = ENABLED;

	if (__atomic_compare_exchange_n(&devices->leases, &expected, 0, 0,
	    __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
		return 0;
	return expected == 0 ? 0 : EBUSY;
}

static int
acquire_device(struct raven_dtrace_devices *devices)
{
	uint32_t leases = __atomic_load_n(&devices->leases, __ATOMIC_ACQUIRE);

	do {
		if ((leases & ENABLED) == 0)
			return ENXIO;
		if (leases == UINT32_MAX)
			return EMFILE;
	} while (!__atomic_compare_exchange_n(&devices->leases, &leases, leases + 1,
	    0, __ATOMIC_ACQUIRE, __ATOMIC_ACQUIRE));
	return 0;
}

int
raven_cdev_open(struct raven_dtrace_devices *devices,
    enum raven_dtrace_endpoint endpoint, struct cdev *dev,
    struct ucred *cred, int flags, struct thread *td)
{
	if (!raven_dtrace_cred_is_root(cred))
		return EACCES;
	if (dev->devices != NULL)
		return EBUSY;
	if (td == NULL)
		return EINVAL;

	const struct cdevsw *ops;
	unsigned int group;
	switch (endpoint) {
	case RAVEN_DTRACE_CONTROL:
		ops = devices->control;
		group = 'x';
		break;
	case RAVEN_DTRACE_HELPER:
		ops = devices->helper;
		group = 'z';
		break;
	default:
		return ENXIO;
	}
	if (ops == NULL || ops->d_version != D_VERSION || ops->d_ioctl == NULL)
		return ENXIO;

	int error = acquire_device(devices);
	if (error != 0)
		return error;
	*dev = (struct cdev) {
		.si_cred = cred,
		.devices = devices,
		.ops = ops,
		.flags = flags,
		.ioctl_group = group,
	};
	if (ops->d_open != NULL) {
		error = ops->d_open(dev, flags, 0, td);
		if (error != 0)
			raven_cdev_close(dev);
	}
	return error;
}

int
raven_cdev_ioctl(struct cdev *dev, const cred_t *cred, unsigned long command,
    void *buffer, size_t size, struct thread *td)
{
	if (!raven_dtrace_cred_is_root(cred))
		return EACCES;
	if (dev->ops == NULL)
		return EBADF;
	/* All pinned DTrace commands carry a nonempty IN, OUT, or INOUT
	 * payload. IOC_VOID and scalar ioctl arguments are not used. */
	if (command > UINT32_MAX || IOCGROUP(command) != dev->ioctl_group ||
	    (command & IOC_INOUT) == 0 || (command & IOC_VOID) != 0 ||
	    IOCPARM_LEN(command) == 0)
		return ENOTTY;
	if (td == NULL || buffer == NULL || size != IOCPARM_LEN(command) ||
	    (uintptr_t)buffer % _Alignof(uint64_t) != 0)
		return EINVAL;
	if ((command & IOC_INOUT) == IOC_OUT)
		__builtin_memset(buffer, 0, size);
	return dev->ops->d_ioctl(dev, command, buffer, dev->flags, cred);
}

void
raven_cdev_close(struct cdev *dev)
{
	if (dev->ops == NULL)
		return;

	struct raven_dtrace_devices *devices = dev->devices;
	dev->ops = NULL;
	if (dev->private_dtor != NULL)
		dev->private_dtor(dev->private_data);
	*dev = (struct cdev) { 0 };
	__atomic_fetch_sub(&devices->leases, 1, __ATOMIC_RELEASE);
}

int
raven_cdev_setpriv(struct cdev *dev, void *data, d_priv_dtor_t *dtor)
{
	if (dev->ops == NULL)
		return EBADF;
	if (dev->private_dtor != NULL)
		return EBUSY;
	if (data == NULL || dtor == NULL)
		return EINVAL;
	dev->private_data = data;
	dev->private_dtor = dtor;
	return 0;
}

int
raven_cdev_getpriv(const struct cdev *dev, void **data)
{
	*data = NULL;
	if (dev->ops == NULL)
		return EBADF;
	if (dev->private_dtor == NULL)
		return ENOENT;
	*data = dev->private_data;
	return 0;
}
