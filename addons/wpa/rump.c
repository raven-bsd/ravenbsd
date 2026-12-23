/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Use the driver's libc and kernel entropy, including before /dev exists. */
#include <time.h>
#include <sys/random.h>
#undef CLOCK_BOOTTIME
#define os_get_random unused_unix_random
#include "utils/os_unix.c"
#undef os_get_random

int
os_get_random(unsigned char *buf, size_t n)
{
	return getrandom(buf, n, GRND_NONBLOCK) == (ssize_t)n ? 0 : -1;
}
