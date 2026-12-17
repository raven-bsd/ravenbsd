/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RAVEN_HOST_NIC_H
#define RAVEN_HOST_NIC_H
#include <sys/bus.h>
int rump_nic_serve(bus_dma_tag_t, int, size_t, int, bool);
void rump_nic_input(const void *, size_t);
#endif
