/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S1016 time-zone privilege probe. It is linked statically so it always runs libc's own start
 * path, and is started twice by the fixture: once as a setuid image (AT_SECURE=1) and once as an
 * ordinary image (AT_SECURE=0). Both are given the same `TZ` naming a zone outside TZDIR.
 *
 * R02: the native time seam must report the captured secure state, so the donor TZ path policy
 * refuses the untrusted path in the secure process: `tzalloc` returns NULL and `tzset` falls
 * back to UTC. The ordinary process must still load the same path and see the +02:00 zone.
 * A failed assertion is a nonzero exit status.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/auxv.h>
#include <time.h>
#include <unistd.h>

#define FIXED_INSTANT ((time_t)1700000000)
#define ZONE_OFFSET (2 * 3600)

static long offset_of(struct tm *broken)
{
	return broken->tm_gmtoff;
}

int main(int argc, char **argv)
{
	const char *label = argc > 1 ? argv[1] : "child";
	const char *tz = getenv("TZ");
	unsigned long secure = getauxval(AT_SECURE);
	time_t instant = FIXED_INSTANT;
	timezone_t handle;
	struct tm broken;
	char alloc_abbr[16] = "null";
	const char *abbr;
	long offset = -1;
	int tzalloc_ok;
	int ok = 1;
	int zone_fd;
	long zone_bytes = -1;
	int zone_errno = 0;

	errno = 0;
	zone_fd = open("/tmp/tz-privileged/attacker.zone", O_RDONLY);
	if (zone_fd >= 0) {
		char zone_buf[64];
		zone_bytes = (long)read(zone_fd, zone_buf, sizeof zone_buf);
		if (zone_bytes < 0)
			zone_errno = errno;
		close(zone_fd);
	} else {
		zone_errno = errno;
	}
	printf("tz-privileged: %s tz=%s file_fd=%d file_bytes=%ld file_errno=%d\n",
	    label, tz != NULL ? tz : "null", zone_fd, zone_bytes, zone_errno);

	errno = 0;
	handle = tzalloc(tz);
	tzalloc_ok = handle != NULL;
	if (handle != NULL) {
		if (localtime_rz(handle, &instant, &broken) != NULL) {
			offset = offset_of(&broken);
			if (broken.tm_zone != NULL)
				snprintf(alloc_abbr, sizeof alloc_abbr, "%s", broken.tm_zone);
		}
		tzfree(handle);
	}
	printf("tz-privileged: %s at_secure=%lu tzalloc=%s offset=%ld abbr=%s\n",
	    label, secure, tzalloc_ok ? "ok" : "null", offset, alloc_abbr);

	instant = FIXED_INSTANT;
	tzset();
	offset = -1;
	abbr = "null";
	if (localtime_r(&instant, &broken) != NULL) {
		offset = offset_of(&broken);
		abbr = broken.tm_zone != NULL ? broken.tm_zone : "null";
	}
	printf("tz-privileged: %s env offset=%ld abbr=%s tzname=%s\n",
	    label, offset, abbr, tzname[0] != NULL ? tzname[0] : "null");

	if (secure != 0) {
		/* The privileged process must not load a zone outside TZDIR. */
		if (tzalloc_ok)
			ok = 0;
		if (offset != 0)
			ok = 0;
	} else {
		/* The ordinary process still honours TZ. */
		if (!tzalloc_ok)
			ok = 0;
		if (offset != ZONE_OFFSET)
			ok = 0;
	}

	return ok ? 0 : 1;
}
