/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <rump_kpi.h>
#include <sys/systm.h>
#include <sys/kernel.h>
#include <sys/cprng.h>
#include <sys/rndsource.h>
#include <prop/proplib.h>
#include <net/if_ether.h>
#include <rump/rumpuser.h>

bool device_is_active(device_t dev) { return dev && !dev->dv_inactive; }

bool
pmf_device_register(device_t dev,
    bool (*suspend)(device_t, const pmf_qual_t *),
    bool (*resume)(device_t, const pmf_qual_t *))
{
	if (dev == NULL)
		return false;
	dev->dv_suspend = suspend;
	dev->dv_resume = resume;
	return true;
}

prop_dictionary_t device_properties(device_t dev) { return dev->dv_properties; }

bool
prop_dictionary_get_uint32(prop_dictionary_t dict, const char *key, uint32_t *out)
{
	if (dict == NULL || out == NULL || key == NULL)
		return false;
	for (size_t i = 0; i < dict->count && i < 8; i++) {
		if (strcmp(key, dict->keys[i]) == 0) {
			*out = dict->values[i];
			return true;
		}
	}
	return false;
}

bool
ether_getaddr(device_t dev, uint8_t *mac)
{
	if (dev == NULL || !dev->dv_has_mac)
		return false;
	memcpy(mac, dev->dv_mac, ETHER_ADDR_LEN);
	return true;
}

uint32_t
cprng_strong32(void)
{
	uint32_t value;
	size_t done = 0;
	if (rumpuser_getrandom(&value, sizeof(value), 0, &done) != 0 ||
	    done != sizeof(value))
		panic("cprng_strong32: entropy unavailable");
	return value;
}

/* Entropy collection stays in Raven's kernel; packet counts are telemetry. */
void
rnd_attach_source(krndsource_t *source, const char *name,
    unsigned int type, unsigned int flags)
{
	(void)type;
	(void)flags;
	source->name = name;
	source->samples = 0;
}
void rnd_add_uint32(krndsource_t *source, uint32_t value)
{
	(void)value;
	source->samples++;
}

kmutex_t *
mutex_obj_alloc(int type, int ipl)
{
	kmutex_t *lock = kmem_zalloc(sizeof(*lock), KM_SLEEP);
	if (lock == NULL)
		panic("mutex_obj_alloc");
	mutex_init(lock, type, ipl);
	return lock;
}
void mutex_obj_free(kmutex_t *lock)
{
	mutex_destroy(lock);
	kmem_free(lock, sizeof(*lock));
}

int
kpause(const char *name, bool interruptible, int ticks, kmutex_t *lock)
{
	(void)name;
	(void)interruptible;
	if (ticks <= 0)
		return EINVAL;
	if (lock != NULL)
		mutex_exit(lock);
	int error = rumpuser_clock_sleep(RUMPUSER_CLOCK_RELWALL,
	    ticks / hz, (long)(ticks % hz) * (1000000000L / hz));
	if (lock != NULL)
		mutex_enter(lock);
	return error != 0 ? error : EWOULDBLOCK;
}

int
copyout(const void *src, void *dst, size_t size)
{
	/* Only host-owned ioctl buffers reach the donor, never IPC pointers. */
	if (size && (src == NULL || dst == NULL))
		return EFAULT;
	if (size)
		memcpy(dst, src, size);
	return 0;
}
