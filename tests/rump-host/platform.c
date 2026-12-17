/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <assert.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <raven_platform.h>
#include <raven_host_syscall.h>

static int opens, closes, sleeps, unavailable, invalid, read_error, short_read;
static int open_error, close_error, sleep_interrupt;
static const uint8_t good[6] = {2, 0, 0, 0, 0, 1};
/* Crossing the POSIX fd boundary is the original regression. */
int open(const char *p, int f, ...) { (void)p; (void)f; assert(0); return -1; }
ssize_t read(int f, void *b, size_t n)
{ (void)f; (void)b; (void)n; assert(0); return -1; }
int close(int f) { (void)f; assert(0); return -1; }
void rump_host_printf(const char *f, ...) { (void)f; }

long raven_syscall6(long nr, long a, long b, long c, long d, long e, long f)
{
	assert(e == 0 && f == 0);
	if (nr == RAVEN_SYSCALL_OPEN) {
		assert(b == 8 && memcmp((void *)a, "plat:mac", 8) == 0);
		assert(c == 1 && d == 0);
		opens++;
		return open_error ? -open_error : opens <= unavailable ? -ENOENT : 800;
	}
	if (nr == RAVEN_SYSCALL_READ) {
		assert(a == 800 && c == 6 && d == 0);
		if (read_error)
			return -read_error;
		memcpy((void *)b, good, 6);
		if (invalid == 1)
			((uint8_t *)b)[0] = 1;
		if (invalid == 2)
			memset((void *)b, 0, 6);
		return short_read ? 5 : 6;
	}
	assert(nr == RAVEN_SYSCALL_CLOSE && a == 800 && b == 0 && c == 0 && d == 0);
	closes++;
	return -close_error;
}
long raven_syscall1(long nr, long a)
{ return raven_syscall6(nr, a, 0, 0, 0, 0, 0); }
long raven_syscall2(long nr, long a, long b)
{ return raven_syscall6(nr, a, b, 0, 0, 0, 0); }
int nanosleep(const struct timespec *delay, struct timespec *remaining)
{
	assert(delay->tv_sec == 0 && delay->tv_nsec == 50000000);
	sleeps++;
	if (sleep_interrupt) {
		sleep_interrupt = 0;
		*remaining = *delay;
		errno = EINTR;
		return -1;
	}
	return 0;
}
static void reset(void)
{
	opens = closes = sleeps = unavailable = invalid = read_error = 0;
	short_read = open_error = close_error = sleep_interrupt = 0;
}
int main(void)
{
	uint8_t mac[6];
	unavailable = 2;
	sleep_interrupt = 1;
	assert(rump_platform_mac(mac) == 0);
	assert(opens == 3 && closes == 1 && sleeps == 3 && !memcmp(mac, good, 6));
	reset();
	unavailable = 1000;
	assert(rump_platform_mac(mac) == ETIMEDOUT);
	assert(opens == 100 && closes == 0 && sleeps == 99);
	for (int bad = 1; bad <= 2; bad++) {
		reset();
		invalid = bad;
		memset(mac, 0xaa, 6);
		assert(rump_platform_mac(mac) == EINVAL);
		assert(opens == 1 && closes == 1 && sleeps == 0 && mac[0] == 0xaa);
	}
	reset(); read_error = EIO;
	assert(rump_platform_mac(mac) == EIO && closes == 1);
	reset(); short_read = 1;
	assert(rump_platform_mac(mac) == EIO && closes == 1);
	reset(); open_error = EACCES;
	assert(rump_platform_mac(mac) == EACCES && closes == 0 && opens == 1);
	reset(); close_error = EIO;
	assert(rump_platform_mac(mac) == EIO && closes == 1);
	puts("platform: native arguments, ownership, retry, errors and MAC validation passed");
	return 0;
}
