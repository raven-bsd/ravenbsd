/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
#ifndef RAVEN_SSHD_LISTENER_H
#define RAVEN_SSHD_LISTENER_H

#include <sys/socket.h>
#include <netinet/in.h>

/* sshd.c creates its listener using the protocol returned by getaddrinfo.
 * The IPv4 MPTCP listener accepts ordinary TCP peers on the same socket. */
static inline int
raven_sshd_socket(int family, int type, int protocol)
{
    if (family == AF_INET && type == SOCK_STREAM &&
        (protocol == 0 || protocol == IPPROTO_TCP))
        protocol = IPPROTO_MPTCP;
    return socket(family, type, protocol);
}

#define socket(family, type, protocol) raven_sshd_socket(family, type, protocol)
#endif
