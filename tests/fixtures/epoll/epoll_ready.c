// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-EPOLL-READY guest reproduction: a loopback listener registered with
// epoll_ctl(EPOLL_CTL_ADD, EPOLLIN) must report the pending connection through
// epoll_wait exactly as poll(2) reports it through POLLIN. The measured split
// from K600-APP-71-MOSQUITTO is `poll=1 revents=0x1` and `epoll_wait=0`.
//
// The kernel reports level 0 for a scheme file by design (kernel/src/event/mod.rs
// `readiness`); the attached notification event is only the wake hint and the live
// `Call::Poll` query is the level. This probe is the acceptance that both agree.
//
// Output goes through DEBUG_WRITE (syscall 3) so it is on the serial console
// regardless of the service descriptor setup.

#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <unistd.h>

#define PROBE_PORT 18999

static long debug_write(const char *text, unsigned long length)
{
    long result;
    __asm__ volatile("syscall"
                     : "=a"(result)
                     : "a"(3UL), "D"(text), "S"(length)
                     : "rcx", "r11", "memory");
    return result;
}

static void line(const char *format, ...)
{
    char buffer[160];
    va_list arguments;
    va_start(arguments, format);
    int count = vsnprintf(buffer, sizeof(buffer), format, arguments);
    va_end(arguments);
    if (count > 0) {
        unsigned long length = (unsigned long)count;
        if (length >= sizeof(buffer)) {
            length = sizeof(buffer) - 1;
        }
        debug_write(buffer, length);
    }
}

static int fail(const char *step)
{
    line("epoll-ready: %s failed errno=%d\n", step, errno);
    return 2;
}

int main(void)
{
    int one = 1;
    struct sockaddr_in address;
    struct epoll_event interest;
    struct epoll_event events[4];
    struct pollfd pfd;

    int listen_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (listen_fd < 0) {
        return fail("socket-listener");
    }
    if (setsockopt(listen_fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one)) != 0) {
        return fail("setsockopt");
    }

    memset(&address, 0, sizeof(address));
    address.sin_family = AF_INET;
    address.sin_port = htons(PROBE_PORT);
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(listen_fd, (struct sockaddr *)&address, sizeof(address)) != 0) {
        return fail("bind");
    }
    if (listen(listen_fd, 1) != 0) {
        return fail("listen");
    }

    int epoll_fd = epoll_create1(0);
    if (epoll_fd < 0) {
        return fail("epoll_create1");
    }
    memset(&interest, 0, sizeof(interest));
    interest.events = EPOLLIN;
    if (epoll_ctl(epoll_fd, EPOLL_CTL_ADD, listen_fd, &interest) != 0) {
        return fail("epoll_ctl");
    }

    int client_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (client_fd < 0) {
        return fail("socket-client");
    }
    if (connect(client_fd, (struct sockaddr *)&address, sizeof(address)) != 0) {
        return fail("connect");
    }
    line("epoll-ready: connected\n");

    memset(&pfd, 0, sizeof(pfd));
    pfd.fd = listen_fd;
    pfd.events = POLLIN;
    int poll_count = poll(&pfd, 1, 2000);
    line("epoll-ready: poll=%d revents=%#x\n", poll_count, pfd.revents);

    memset(events, 0, sizeof(events));
    int epoll_count = epoll_wait(epoll_fd, events, 4, 2000);
    unsigned int epoll_events = epoll_count > 0 ? events[0].events : 0;
    line("epoll-ready: epoll_wait=%d events=%#x\n", epoll_count, epoll_events);

    close(client_fd);
    close(epoll_fd);
    close(listen_fd);

    if (poll_count != 1 || (pfd.revents & POLLIN) == 0) {
        line("epoll-ready: FAIL poll saw no readable listener\n");
        return 1;
    }
    if (epoll_count != 1 || (epoll_events & EPOLLIN) == 0) {
        line("epoll-ready: FAIL epoll_wait saw no EPOLLIN\n");
        return 1;
    }
    line("epoll-ready: done\n");
    return 0;
}
