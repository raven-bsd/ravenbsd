/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Use donor memory helpers. RavenBSD's no_std driver has no libc startup,
 * file descriptors or libc time base. CLOCK_BOOTTIME aliases MONOTONIC. */
#include <time.h>
#undef CLOCK_BOOTTIME
#define os_get_random unused_unix_random
#define os_get_reltime unused_unix_reltime
#define os_get_time unused_unix_time
#include "utils/os_unix.c"
#undef os_get_random
#undef os_get_reltime
#undef os_get_time

extern int rsn_now(int, long *, long *);
int os_get_reltime(struct os_reltime *t) { return rsn_now(1, &t->sec, &t->usec); }
int os_get_time(struct os_time *t) { return rsn_now(0, &t->sec, &t->usec); }

/* No MLO debug titles or hostapd log strings in the driver. */
int rsn_no_log(char *s, size_t n, const char *fmt, ...)
{
    if (n) s[0] = 0;
    return -1;
}
int rsn_no_vlog(char *s, size_t n, const char *fmt, va_list args)
{
    return rsn_no_log(s, n, "%s", "");
}

void *rsn_calloc(size_t count, size_t size)
{
    size_t n;
    if (__builtin_mul_overflow(count, size, &n)) return NULL;
    void *p = rsn_malloc(n);
    if (p) memset(p, 0, n);
    return p;
}

size_t rsn_strlen(const char *s)
{
    const char *end = s;
    while (*end) ++end;
    return end - s;
}
