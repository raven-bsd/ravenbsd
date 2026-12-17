/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#include <raven_platform.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>

int
rump_platform_mac(uint8_t mac[6])
{
	/* devd spawns all platform services before waiting for any child.
	 * Firmware identity can become available after this driver starts. */
	for (unsigned attempt = 0; attempt < 100; attempt++) {
		int fd = open("plat:mac", O_RDONLY);
		if (fd >= 0) {
			ssize_t bytes = read(fd, mac, 6);
			close(fd);
			if (bytes == 6) {
				if ((mac[0] & 1) ||
				    memcmp(mac, "\0\0\0\0\0\0", 6) == 0)
					return EINVAL;
				return 0;
			}
		}
		if (attempt != 99) {
			struct timespec delay = {0, 50000000};
			while (nanosleep(&delay, &delay) < 0)
				if (errno != EINTR)
					return errno;
		}
	}
	return ETIMEDOUT;
}
