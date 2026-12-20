/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
/* cc -Iaddons/drivers/rump/include tests/rump-host/log-line.c */
#include <assert.h>
#include <string.h>
#include <rump_log_line.h>

static char output[4096];
static size_t used, records;

static void
record(const char *s, size_t n)
{
	assert(n > 1 && n <= 1024 && s[n - 1] == '\n');
	assert(used + n < sizeof(output));
	memcpy(output + used, s, n);
	used += n;
	++records;
}

int
main(void)
{
	struct rump_log_line line = {0};
	const char *pieces[] = { "mainbus0 (root)", "\n", "genet0 at mainbus0",
	    ": GENETv5.0\n", "\nbrgphy0: ", "10baseT", ", ", "100baseTX\n\n" };
	for (size_t i = 0; i < sizeof(pieces) / sizeof(*pieces); ++i)
		rump_log_append(&line, record, pieces[i], strlen(pieces[i]));
	assert(records == 3);
	assert(strcmp(output, "mainbus0 (root)\ngenet0 at mainbus0: GENETv5.0\n"
	    "brgphy0: 10baseT, 100baseTX\n") == 0);
	char full[1024];
	memset(full, 'x', sizeof(full));
	full[1023] = '\n';
	rump_log_append(&line, record, full, sizeof(full));
	assert(records == 4 && line.used == 0);
	full[1023] = 'y';
	rump_log_append(&line, record, full, sizeof(full));
	rump_log_flush(&line, record);
	assert(records == 6 && strcmp(output + used - 2, "y\n") == 0);
	return 0;
}
