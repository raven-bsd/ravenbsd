/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <raven_platform.h>

static int opens, closes, sleeps, unavailable, invalid;
int open(const char *path, int flags, ...)
{
	(void)flags;
	assert(strcmp(path, "plat:mac") == 0);
	if (++opens <= unavailable) {
		errno = ENOENT;
		return -1;
	}
	return 8;
}
ssize_t read(int fd, void *bytes, size_t n)
{
	assert(fd == 8 && n == 6);
	memcpy(bytes, invalid ? "\1\0\0\0\0\1" : "\2\0\0\0\0\1", 6);
	return 6;
}
int close(int fd) { assert(fd == 8); closes++; return 0; }
int nanosleep(const struct timespec *delay, struct timespec *remaining)
{
	(void)remaining;
	assert(delay->tv_sec == 0 && delay->tv_nsec == 50000000);
	sleeps++;
	return 0;
}
int main(void)
{
	uint8_t mac[6];
	unavailable = 2;
	assert(rump_platform_mac(mac) == 0);
	assert(opens == 3 && closes == 1 && sleeps == 2 && mac[0] == 2);
	opens = closes = sleeps = 0;
	unavailable = 1000;
	assert(rump_platform_mac(mac) == ETIMEDOUT);
	assert(opens == 100 && closes == 0 && sleeps == 99);
	opens = closes = sleeps = unavailable = 0;
	invalid = 1;
	assert(rump_platform_mac(mac) == EINVAL);
	assert(opens == 1 && closes == 1 && sleeps == 0);
	puts("platform: delayed MAC service, bounded absence, invalid MAC passed");
	return 0;
}
