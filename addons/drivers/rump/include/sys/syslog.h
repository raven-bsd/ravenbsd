/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel log levels and the log() entry point.
 */

#ifndef _RUMP_SYS_SYSLOG_H_
#define _RUMP_SYS_SYSLOG_H_

#include <rump_kpi.h>

#define LOG_EMERG	0
#define LOG_ALERT	1
#define LOG_CRIT	2
#define LOG_ERR		3
#define LOG_WARNING	4
#define LOG_NOTICE	5
#define LOG_INFO	6
#define LOG_DEBUG	7

void log(int, const char *, ...) __printflike(2, 3);

#endif /* _RUMP_SYS_SYSLOG_H_ */
