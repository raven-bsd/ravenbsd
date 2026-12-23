/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* Exercise the listener's socket selection without opening any real sockets. */
#include <assert.h>
#include <sys/socket.h>
#include <netinet/in.h>

static int selected;
int socket(int family, int type, int protocol)
{
    (void)family;
    (void)type;
    selected = protocol;
    return 17;
}

#include "sshd_listener.h"

int main(void)
{
    assert(socket(AF_INET, SOCK_STREAM, 0) == 17 && selected == IPPROTO_MPTCP);
    assert(socket(AF_INET, SOCK_STREAM, IPPROTO_TCP) == 17 && selected == IPPROTO_MPTCP);
    assert(socket(AF_INET6, SOCK_STREAM, IPPROTO_TCP) == 17 && selected == IPPROTO_TCP);
    assert(socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP) == 17 && selected == IPPROTO_UDP);
    assert(socket(AF_UNIX, SOCK_STREAM, 0) == 17 && selected == 0);
}
