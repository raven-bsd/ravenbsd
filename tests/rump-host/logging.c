/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include <string.h>
#include <rump_kpi.h>
#include <raven_host_syscall.h>

static unsigned records;
static char captured[512];
long raven_syscall6(long nr, long op, long ptr, long len, long a3, long a4, long a5)
{
	assert(nr == RAVEN_SYSCALL_SYSTEM_LOG && op == 0);
	assert(len > 0 && len < (long)sizeof(captured));
	assert(a3 == 0 && a4 == 0 && a5 == 0);
	memcpy(captured, (void *)ptr, len);
	captured[len] = 0;
	records++;
	return len;
}
long raven_syscall2(long nr, long a0, long a1)
{
	return raven_syscall6(nr, a0, a1, 0, 0, 0, 0);
}
int main(void)
{
	rump_host_printf("genet0: link state %s\n", "up");
	assert(records == 1 && strcmp(captured, "genet0: link state up\n") == 0);
	rump_host_printf("driver: error=%d\n", 5);
	assert(records == 2 && strcmp(captured, "driver: error=5\n") == 0);
	puts("host logging: diagnostics and errors use retained SYSTEM_LOG");
	return 0;
}
