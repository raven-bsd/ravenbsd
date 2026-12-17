/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_platform.h>
#include <raven_host_syscall.h>
#include <time.h>

int
rump_platform_mac(uint8_t mac[6])
{
	uint8_t value[6];
	int last_error = ENOENT;
	/* devd spawns all platform services before waiting for any child.
	 * Firmware identity can become available after this driver starts. */
	for (unsigned attempt = 0; attempt < 100; attempt++) {
		/* Native wire READ=1, not POSIX O_RDONLY=0. The returned value
		 * is a scheme handle, never a libc file descriptor. */
		long handle = raven_syscall6(RAVEN_SYSCALL_OPEN,
		    (long)"plat:mac", 8, 1, 0, 0, 0);
		if (handle >= 0) {
			long bytes = raven_syscall6(RAVEN_SYSCALL_READ, handle,
			    (long)value, sizeof(value), 0, 0, 0);
			long closed = raven_syscall1(RAVEN_SYSCALL_CLOSE, handle);
			int error = bytes < 0 ? (int)-bytes :
			    bytes != sizeof(value) ? EIO :
			    closed < 0 ? (int)-closed : 0;
			if (!error && ((value[0] & 1) ||
			    memcmp(value, "\0\0\0\0\0\0", 6) == 0))
				error = EINVAL;
			if (error) {
				rump_host_printf("rump-host: plat:mac read/close/validate error=%d\n",
				    error);
				return error;
			}
			memcpy(mac, value, sizeof(value));
			return 0;
		}
		last_error = (int)-handle;
		if (last_error != ENOENT && last_error != ENXIO &&
		    last_error != EAGAIN && last_error != EINTR) {
			rump_host_printf("rump-host: plat:mac open error=%d\n", last_error);
			return last_error;
		}
		if (attempt != 99) {
			struct timespec delay = {0, 50000000};
			while (nanosleep(&delay, &delay) < 0)
				if (errno != EINTR)
					return errno;
		}
	}
	rump_host_printf("rump-host: plat:mac retry exhausted last_error=%d\n",
	    last_error);
	return ETIMEDOUT;
}
