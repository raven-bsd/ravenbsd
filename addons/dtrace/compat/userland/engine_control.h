/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_ENGINE_CONTROL_H
#define RAVEN_DTRACE_ENGINE_CONTROL_H

int raven_dtrace_open(unsigned int endpoint);
int raven_dtrace_ioctl(int token, unsigned long command, void *argument);
int raven_dtrace_close(int token);

#endif
