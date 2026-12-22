/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_HOST_NIC_H
#define RAVEN_HOST_NIC_H
#include <sys/bus.h>
int rump_nic_serve(bus_dma_tag_t, int, size_t, int, bool);
int rump_nic_serve_mem(int, void *, size_t, int, const char *, bool);
void rump_nic_set_irq_hook(int (*)(void *), void *);
void rump_nic_input(const void *, size_t);
#endif
