/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_SMP_H
#define RAVEN_DTRACE_SYS_SMP_H

#include <raven_module.h>
#include <sys/processor.h>

processorid_t raven_dtrace_online_cpus(void);
int raven_dtrace_cpu_call(processorid_t, raven_module_cpu_fn *, void *);

#define mp_ncpus (raven_dtrace_online_cpus())
#define mp_maxid (mp_ncpus - 1)
#define CPU_ABSENT(cpu) ((unsigned int)(cpu) >= (unsigned int)mp_ncpus)
#define CPU_FOREACH(cpu) for ((cpu) = 0; (cpu) < mp_ncpus; ++(cpu))

#endif
