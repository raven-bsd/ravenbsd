/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Generated-interface shape for the FreeBSD sdhci bus.  This is first-party
 * code, written from sys/dev/sdhci/sdhci_if.m (BSD-2-Clause) so the unmodified
 * driver can call its platform methods through the host's kobj shim.
 */

#ifndef _SDHCI_IF_H_
#define _SDHCI_IF_H_

#include <dev/mmc/bridge.h>
#include <dev/sdhci/sdhci.h>

typedef uint8_t (*sdhci_read_1_t)(device_t, struct sdhci_slot *, bus_size_t);
typedef uint16_t (*sdhci_read_2_t)(device_t, struct sdhci_slot *, bus_size_t);
typedef uint32_t (*sdhci_read_4_t)(device_t, struct sdhci_slot *, bus_size_t);
typedef void (*sdhci_read_multi_4_t)(device_t, struct sdhci_slot *,
    bus_size_t, uint32_t *, bus_size_t);
typedef void (*sdhci_write_1_t)(device_t, struct sdhci_slot *, bus_size_t,
    uint8_t);
typedef void (*sdhci_write_2_t)(device_t, struct sdhci_slot *, bus_size_t,
    uint16_t);
typedef void (*sdhci_write_4_t)(device_t, struct sdhci_slot *, bus_size_t,
    uint32_t);
typedef void (*sdhci_write_multi_4_t)(device_t, struct sdhci_slot *,
    bus_size_t, uint32_t *, bus_size_t);
typedef int (*sdhci_platform_will_handle_t)(device_t, struct sdhci_slot *);
typedef void (*sdhci_platform_start_transfer_t)(device_t, struct sdhci_slot *,
    uint32_t *);
typedef void (*sdhci_platform_finish_transfer_t)(device_t,
    struct sdhci_slot *);
typedef uint32_t (*sdhci_min_freq_t)(device_t, struct sdhci_slot *);
typedef bool (*sdhci_get_card_present_t)(device_t, struct sdhci_slot *);
typedef void (*sdhci_set_uhs_timing_t)(device_t, struct sdhci_slot *);
typedef int (*sdhci_set_clock_t)(device_t, struct sdhci_slot *, int);
typedef void (*sdhci_reset_t)(device_t, struct sdhci_slot *, uint8_t);

extern struct kobjop_desc sdhci_read_1_desc;
extern struct kobjop_desc sdhci_read_2_desc;
extern struct kobjop_desc sdhci_read_4_desc;
extern struct kobjop_desc sdhci_read_multi_4_desc;
extern struct kobjop_desc sdhci_write_1_desc;
extern struct kobjop_desc sdhci_write_2_desc;
extern struct kobjop_desc sdhci_write_4_desc;
extern struct kobjop_desc sdhci_write_multi_4_desc;
extern struct kobjop_desc sdhci_platform_will_handle_desc;
extern struct kobjop_desc sdhci_platform_start_transfer_desc;
extern struct kobjop_desc sdhci_platform_finish_transfer_desc;
extern struct kobjop_desc sdhci_min_freq_desc;
extern struct kobjop_desc sdhci_get_card_present_desc;
extern struct kobjop_desc sdhci_set_uhs_timing_desc;
extern struct kobjop_desc sdhci_set_clock_desc;
extern struct kobjop_desc sdhci_reset_desc;

static inline uint8_t
SDHCI_READ_1(device_t dev, struct sdhci_slot *slot, bus_size_t off)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_read_1_desc);
	return (((sdhci_read_1_t)m->func)(dev, slot, off));
}

static inline uint16_t
SDHCI_READ_2(device_t dev, struct sdhci_slot *slot, bus_size_t off)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_read_2_desc);
	return (((sdhci_read_2_t)m->func)(dev, slot, off));
}

static inline uint32_t
SDHCI_READ_4(device_t dev, struct sdhci_slot *slot, bus_size_t off)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_read_4_desc);
	return (((sdhci_read_4_t)m->func)(dev, slot, off));
}

static inline void
SDHCI_READ_MULTI_4(device_t dev, struct sdhci_slot *slot, bus_size_t off,
    uint32_t *data, bus_size_t count)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_read_multi_4_desc);
	((sdhci_read_multi_4_t)m->func)(dev, slot, off, data, count);
}

static inline void
SDHCI_WRITE_1(device_t dev, struct sdhci_slot *slot, bus_size_t off,
    uint8_t val)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_write_1_desc);
	((sdhci_write_1_t)m->func)(dev, slot, off, val);
}

static inline void
SDHCI_WRITE_2(device_t dev, struct sdhci_slot *slot, bus_size_t off,
    uint16_t val)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_write_2_desc);
	((sdhci_write_2_t)m->func)(dev, slot, off, val);
}

static inline void
SDHCI_WRITE_4(device_t dev, struct sdhci_slot *slot, bus_size_t off,
    uint32_t val)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_write_4_desc);
	((sdhci_write_4_t)m->func)(dev, slot, off, val);
}

static inline void
SDHCI_WRITE_MULTI_4(device_t dev, struct sdhci_slot *slot, bus_size_t off,
    uint32_t *data, bus_size_t count)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_write_multi_4_desc);
	((sdhci_write_multi_4_t)m->func)(dev, slot, off, data, count);
}

static inline int
SDHCI_PLATFORM_WILL_HANDLE(device_t dev, struct sdhci_slot *slot)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_platform_will_handle_desc);
	return (((sdhci_platform_will_handle_t)m->func)(dev, slot));
}

static inline void
SDHCI_PLATFORM_START_TRANSFER(device_t dev, struct sdhci_slot *slot,
    uint32_t *intmask)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_platform_start_transfer_desc);
	((sdhci_platform_start_transfer_t)m->func)(dev, slot, intmask);
}

static inline void
SDHCI_PLATFORM_FINISH_TRANSFER(device_t dev, struct sdhci_slot *slot)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_platform_finish_transfer_desc);
	((sdhci_platform_finish_transfer_t)m->func)(dev, slot);
}

static inline uint32_t
SDHCI_MIN_FREQ(device_t dev, struct sdhci_slot *slot)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_min_freq_desc);
	return (((sdhci_min_freq_t)m->func)(dev, slot));
}

static inline bool
SDHCI_GET_CARD_PRESENT(device_t dev, struct sdhci_slot *slot)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_get_card_present_desc);
	return (((sdhci_get_card_present_t)m->func)(dev, slot));
}

static inline void
SDHCI_SET_UHS_TIMING(device_t dev, struct sdhci_slot *slot)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_set_uhs_timing_desc);
	((sdhci_set_uhs_timing_t)m->func)(dev, slot);
}

static inline int
SDHCI_SET_CLOCK(device_t dev, struct sdhci_slot *slot, int clock)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_set_clock_desc);
	return (((sdhci_set_clock_t)m->func)(dev, slot, clock));
}

static inline void
SDHCI_RESET(device_t dev, struct sdhci_slot *slot, uint8_t mask)
{
	kobj_method_t *m = kobj_lookup_method(((kobj_t)dev)->ops->cls, NULL,
	    &sdhci_reset_desc);
	((sdhci_reset_t)m->func)(dev, slot, mask);
}

#endif /* _SDHCI_IF_H_ */
