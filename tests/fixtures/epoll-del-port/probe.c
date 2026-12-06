// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-EPOLL-DEL-PORT guest reproduction for the two sibling personalities.
//
// The kernel EVQ_CTL DEL arm removes a registration by source handle and accepts
// only a zero events mask and a zero cookie (kernel/src/syscall/event.rs, ctl).
// The BSD kqueue watch and the Solaris port association used to send their own
// registration cookie, so the kernel rejected every DEL with EINVAL:
//
//  * kevent(EV_DELETE) returned -1/EINVAL;
//  * port_dissociate() swallowed the error, the EVQ registration stayed behind,
//    and the next port_associate() of the same descriptor failed with EEXIST;
//  * a one-shot port delivery swallowed the error in the same way, so the
//    re-association after port_get() failed with EEXIST.
//
// Each personality runs in its own child process so one measurement cannot
// influence the other's descriptor and handle state. The parent reports the
// child statuses and exits zero only when both probes passed.

#include <errno.h>
#include <poll.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/event.h>
#include <sys/wait.h>
#include <port.h>
#include <unistd.h>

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
    line("epoll-del-port: %s failed errno=%d\n", step, errno);
    return 2;
}

static int probe_kqueue(void)
{
    int fds[2];
    struct kevent change;

    if (pipe(fds) != 0) {
        return fail("pipe");
    }
    int queue = kqueue();
    if (queue < 0) {
        return fail("kqueue");
    }
    EV_SET(&change, fds[0], EVFILT_READ, EV_ADD, 0, 0, NULL);
    if (kevent(queue, &change, 1, NULL, 0, NULL) != 0) {
        return fail("kevent-add");
    }
    EV_SET(&change, fds[0], EVFILT_READ, EV_DELETE, 0, 0, NULL);
    errno = 0;
    int deleted = kevent(queue, &change, 1, NULL, 0, NULL);
    int deleted_errno = errno;
    line("epoll-del-port: kqueue-del=%d errno=%d\n", deleted, deleted_errno);
    close(queue);
    close(fds[0]);
    close(fds[1]);
    if (deleted != 0) {
        line("epoll-del-port: FAIL kqueue delete rejected\n");
        return 1;
    }
    return 0;
}

static int probe_port(void)
{
    int fds[2];
    port_event_t event;
    timespec_t zero;

    if (pipe(fds) != 0) {
        return fail("pipe");
    }
    int port = port_create();
    if (port < 0) {
        return fail("port_create");
    }
    if (port_associate(port, PORT_SOURCE_FD, (uintptr_t)fds[0], POLLIN, NULL) != 0) {
        return fail("port_associate");
    }
    if (port_dissociate(port, PORT_SOURCE_FD, (uintptr_t)fds[0]) != 0) {
        return fail("port_dissociate");
    }
    line("epoll-del-port: port-dissociate=0\n");
    errno = 0;
    int reassociated = port_associate(port, PORT_SOURCE_FD, (uintptr_t)fds[0], POLLIN, NULL);
    int reassociated_errno = errno;
    line("epoll-del-port: port-reassociate=%d errno=%d\n",
         reassociated, reassociated_errno);

    memset(&event, 0, sizeof(event));
    zero.tv_sec = 0;
    zero.tv_nsec = 0;
    if (write(fds[1], "x", 1) != 1) {
        return fail("write");
    }
    errno = 0;
    int got = port_get(port, &event, &zero);
    int got_errno = errno;
    line("epoll-del-port: port-get=%d errno=%d events=%#x\n",
         got, got_errno, got == 0 ? event.portev_events : 0);
    errno = 0;
    int after_delivery = port_associate(port, PORT_SOURCE_FD, (uintptr_t)fds[0], POLLIN, NULL);
    int after_delivery_errno = errno;
    line("epoll-del-port: port-reassociate-after-delivery=%d errno=%d\n",
         after_delivery, after_delivery_errno);

    close(port);
    close(fds[0]);
    close(fds[1]);
    if (reassociated != 0) {
        line("epoll-del-port: FAIL port re-association after dissociate\n");
        return 1;
    }
    if (got != 0 || (event.portev_events & POLLIN) == 0) {
        line("epoll-del-port: FAIL port delivery\n");
        return 1;
    }
    if (after_delivery != 0) {
        line("epoll-del-port: FAIL port re-association after delivery\n");
        return 1;
    }
    return 0;
}

/// Run one probe in a child process and return its exit status, or -1.
static int run_isolated(int (*probe)(void))
{
    pid_t pid = fork();
    if (pid < 0) {
        line("epoll-del-port: fork failed errno=%d\n", errno);
        return -1;
    }
    if (pid == 0) {
        _exit(probe());
    }
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        line("epoll-del-port: waitpid failed errno=%d\n", errno);
        return -1;
    }
    if (!WIFEXITED(status)) {
        return -1;
    }
    return WEXITSTATUS(status);
}

int main(void)
{
    int kqueue_status = run_isolated(probe_kqueue);
    int port_status = run_isolated(probe_port);
    line("epoll-del-port: kqueue-status=%d port-status=%d\n", kqueue_status, port_status);
    if (kqueue_status != 0 || port_status != 0) {
        line("epoll-del-port: FAIL a personality probe failed\n");
        return 1;
    }
    line("epoll-del-port: done\n");
    return 0;
}
