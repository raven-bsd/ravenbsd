/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * K630 header contract: strict C99 must still see the base POSIX socket
 * functions. FreeBSD declares socket()/connect() unconditionally.
 */
#include <sys/socket.h>

int k630_socket_strict_c99(void)
{
	int fd = socket(0, 0, 0);
	return connect(fd, (const struct sockaddr *)0, 0);
}
