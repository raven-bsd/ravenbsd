/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_ATOMIC_H
#define RAVEN_DTRACE_ATOMIC_H

#include <stdint.h>

/* These names and signatures are part of the DTrace engine's ISA interface. */
uint32_t dtrace_cas32(uint32_t *, uint32_t, uint32_t);
void *dtrace_casptr(volatile void *, volatile void *, volatile void *);
void dtrace_membar_producer(void);
void dtrace_membar_consumer(void);

#endif
