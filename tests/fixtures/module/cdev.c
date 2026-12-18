/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <sys/conf.h>
#include <sys/cred.h>
#include <sys/ioccom.h>
#include <bits/errno.h>

#define CONTROL_QUERY _IOR('x', 10, uint64_t)
#define HELPER_QUERY _IOWR('z', 3, uint64_t)

struct thread {
	int unused;
};

static struct thread caller;
static unsigned opened, called, destroyed;
static uint32_t last_closed_uid;
static int destructor_held_lease;
static struct raven_dtrace_devices devices;

static void
fixture_dtor(void *data)
{
	const cred_t *cred = data;
	last_closed_uid = crgetruid(cred);
	destroyed++;
	destructor_held_lease = raven_cdev_disable(&devices) == EBUSY;
}

static int
fixture_open(struct cdev *dev, int flags, int devtype, struct thread *td)
{
	void *data = dev;

	if (td != &caller || devtype != 0 ||
	    raven_cdev_getpriv(dev, &data) != ENOENT || data != NULL ||
	    raven_cdev_setpriv(dev, dev->si_cred, fixture_dtor) != 0 ||
	    raven_cdev_setpriv(dev, dev->si_cred, fixture_dtor) != EBUSY)
		return EINVAL;
	opened++;
	return flags == 7 ? 0 : EIO;
}

static int
fixture_ioctl(struct cdev *dev, unsigned long command, char *buffer,
    int flags, const cred_t *credential)
{
	if (credential == NULL || flags != 7)
		return EINVAL;

	called++;
	uint64_t *value = (uint64_t *)buffer;
	void *data;
	switch (command) {
	case CONTROL_QUERY:
		if (*value != 0 || raven_cdev_getpriv(dev, &data) != 0)
			return EINVAL;
		*value = ((uint64_t)crgetruid(credential) << 32) | crgetruid((const cred_t *)data);
		return 0;
	case HELPER_QUERY:
		if (raven_cdev_getpriv(dev, &data) != ENOENT)
			return EINVAL;
		*value += crgetruid(credential);
		return 0;
	default:
		return ENOTTY;
	}
}

static const struct cdevsw control_ops = {
	.d_version = D_VERSION,
	.d_name = "dtrace",
	.d_open = fixture_open,
	.d_ioctl = fixture_ioctl,
};

static const struct cdevsw helper_ops = {
	.d_version = D_VERSION,
	.d_name = "helper",
	.d_ioctl = fixture_ioctl,
};

static struct raven_dtrace_devices devices = {
	.control = &control_ops,
	.helper = &helper_ops,
};

int
check_dtrace_cdev(void)
{
	struct cdev first = { 0 }, second = { 0 }, helper = { 0 };
	cred_t first_cred = { .cr_ruid = 42 }, second_cred = { .cr_ruid = 43 };
	cred_t helper_cred = { .cr_ruid = 44 }, failed_cred = { .cr_ruid = 45 };
	cred_t denied_cred = { .cr_uid = 1000 };
	uint64_t output = UINT64_MAX;

	if (raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &first,
	    &first_cred, 7, &caller) != ENXIO)
		return 0;
	raven_cdev_enable(&devices);
	if (raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &first,
	    &denied_cred, 7, &caller) != EACCES || opened != 0 ||
	    raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &first,
	    &failed_cred, 6, &caller) != EIO || destroyed != 1 ||
	    last_closed_uid != 45 || !destructor_held_lease ||
	    raven_cdev_disable(&devices) != 0)
		return 0;
	raven_cdev_enable(&devices);

	if (raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &first,
	    &first_cred, 7, &caller) != 0 ||
	    raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &second,
	    &second_cred, 7, &caller) != 0 ||
	    raven_cdev_open(&devices, RAVEN_DTRACE_HELPER, &helper,
	    &helper_cred, 7, &caller) != 0 ||
	    raven_cdev_disable(&devices) != EBUSY)
		return 0;

	if (raven_cdev_ioctl(&first, &denied_cred, CONTROL_QUERY, &output,
	    sizeof(output), &caller) != EACCES ||
	    raven_cdev_ioctl(&first, NULL, CONTROL_QUERY, &output,
	    sizeof(output), &caller) != EACCES ||
	    raven_cdev_ioctl(&first, &first_cred, CONTROL_QUERY, &output,
	    sizeof(output) - 1, &caller) != EINVAL ||
	    raven_cdev_ioctl(&first, &first_cred, CONTROL_QUERY | (1UL << 32), &output,
	    sizeof(output), &caller) != ENOTTY ||
	    raven_cdev_ioctl(&first, &first_cred, HELPER_QUERY, &output,
	    sizeof(output), &caller) != ENOTTY || called != 0)
		return 0;

	if (raven_cdev_ioctl(&first, &second_cred, CONTROL_QUERY, &output,
	    sizeof(output), &caller) != 0 || output != ((UINT64_C(43) << 32) | 42) ||
	    raven_cdev_ioctl(&second, &second_cred, CONTROL_QUERY, &output,
	    sizeof(output), &caller) != 0 || output != ((UINT64_C(43) << 32) | 43) ||
	    raven_cdev_ioctl(&helper, &second_cred, HELPER_QUERY, &output,
	    sizeof(output), &caller) != 0 || output != ((UINT64_C(43) << 32) | 86))
		return 0;

	raven_cdev_close(&first);
	raven_cdev_close(&first);
	raven_cdev_close(&helper);
	if (destroyed != 2 || last_closed_uid != 42 ||
	    raven_cdev_disable(&devices) != EBUSY ||
	    raven_cdev_ioctl(&first, &first_cred, CONTROL_QUERY, &output,
	    sizeof(output), &caller) != EBADF)
		return 0;
	raven_cdev_close(&second);
	return destroyed == 3 && destructor_held_lease &&
	    last_closed_uid == 43 && raven_cdev_disable(&devices) == 0 &&
	    raven_cdev_open(&devices, RAVEN_DTRACE_CONTROL, &first,
	    &first_cred, 7, &caller) == ENXIO;
}
