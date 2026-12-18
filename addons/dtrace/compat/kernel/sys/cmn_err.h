/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_SYS_CMN_ERR_H
#define RAVEN_DTRACE_SYS_CMN_ERR_H

#include <stdbool.h>
#include <stdarg.h>
#include <stddef.h>

struct raven_module_api_v1;

#define CE_CONT 0
#define CE_NOTE 1
#define CE_WARN 2
#define CE_PANIC 3
#define CE_IGNORE 4

int raven_dtrace_diagnostic_bind(const struct raven_module_api_v1 *);
void cmn_err(int, const char *, ...) __attribute__((format(printf, 2, 3)));
void vcmn_err(int, const char *, va_list) __attribute__((format(printf, 2, 0)));
void dtrace_vpanic(const char *, va_list);
bool raven_dtrace_kernel_panicking(void);

int printf(const char *, ...) __attribute__((format(printf, 1, 2)));
int vprintf(const char *, va_list) __attribute__((format(printf, 1, 0)));
int snprintf(char *, size_t, const char *, ...) __attribute__((format(printf, 3, 4)));
int vsnprintf(char *, size_t, const char *, va_list) __attribute__((format(printf, 3, 0)));

#endif
