/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <raven_module.h>
#include <sys/cmn_err.h>
#include <sys/kdb.h>

static const struct raven_module_api_v1 *kernel_api;

int
raven_dtrace_diagnostic_bind(const struct raven_module_api_v1 *api)
{
	if (api == NULL || api->version != RAVEN_MODULE_ABI_V1 ||
	    api->size < offsetof(struct raven_module_api_v1, diagnostic) +
	    sizeof(api->diagnostic))
		return ENOTSUP;
	kernel_api = api;
	return 0;
}

bool
raven_dtrace_kernel_panicking(void)
{
	return kernel_api == NULL ||
	    kernel_api->size < offsetof(struct raven_module_api_v1, kernel_panicking) +
	    sizeof(kernel_api->kernel_panicking) || kernel_api->kernel_panicking();
}

void
kdb_enter(const char *reason, const char *message)
{
	/* FreeBSD's kdb_enter also returns when no backend is configured. */
	if (kernel_api->size >= offsetof(struct raven_module_api_v1, debugger_enter) +
	    sizeof(kernel_api->debugger_enter) && kernel_api->debugger_enter != NULL)
		kernel_api->debugger_enter(reason, message);
}

static int
emit(enum raven_module_diagnostic_level level, const char *format, va_list args)
{
	char buffer[256];
	int count = vsnprintf(buffer, sizeof (buffer), format, args);
	if (count < 0)
		return count;
	size_t length = (size_t)count;
	if (length >= sizeof (buffer))
		length = sizeof (buffer) - 1;
	kernel_api->diagnostic(level, buffer, length);
	return count;
}

void
vcmn_err(int severity, const char *format, va_list args)
{
	switch (severity) {
	case CE_CONT:
	case CE_NOTE:
		(void)emit(RAVEN_MODULE_LOG_INFO, format, args);
		break;
	case CE_WARN:
		(void)emit(RAVEN_MODULE_LOG_WARNING, format, args);
		break;
	case CE_PANIC:
		dtrace_vpanic(format, args);
		break;
	case CE_IGNORE:
		break;
	default:
		kernel_api->diagnostic(RAVEN_MODULE_LOG_PANIC, "invalid diagnostic level",
		    sizeof ("invalid diagnostic level") - 1);
		__builtin_trap();
	}
}

void
cmn_err(int severity, const char *format, ...)
{
	va_list args;
	va_start(args, format);
	vcmn_err(severity, format, args);
	va_end(args);
}

void
dtrace_vpanic(const char *format, va_list args)
{
	(void)emit(RAVEN_MODULE_LOG_PANIC, format, args);
	__builtin_trap();
}

int
vprintf(const char *format, va_list args)
{
	return emit(RAVEN_MODULE_LOG_INFO, format, args);
}

int
printf(const char *format, ...)
{
	va_list args;
	va_start(args, format);
	int count = vprintf(format, args);
	va_end(args);
	return count;
}
