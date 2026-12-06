// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// K600-PTHREAD-TIMER-WAKE guest reproduction: Ruby's timer thread waits on an
// eventfd registered with epoll_ctl(EPOLL_CTL_ADD, EPOLLIN); the main thread
// rings the doorbell with eventfd_write. The kernel user-event readiness bit is
// SIGNALED (8), so the Linux-personality epoll_ctl must register EV_SIGNALED
// (poll already does, S173) and epoll_wait must report EPOLLIN.
//
// On the defect the poll control row is readable and the epoll row times out,
// exactly as the Ruby probe prints its result and then never exits.
//
// Output goes through DEBUG_WRITE (syscall 3) so it reaches the serial console
// regardless of the service descriptor setup.

#ifndef __BSD_VISIBLE
#define __BSD_VISIBLE 1
#endif

#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/types.h>
#include <unistd.h>

static int epoll_fd = -1;
static int event_fd = -1;
static int wait_count = -1;
static unsigned int wait_events;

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
    char buffer[192];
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
    line("event-timer-wake: %s failed errno=%d\n", step, errno);
    return 2;
}

static void *timer_waiter(void *argument)
{
    (void)argument;
    struct epoll_event event;
    memset(&event, 0, sizeof(event));
    wait_count = epoll_wait(epoll_fd, &event, 1, 2000);
    if (wait_count > 0) {
        wait_events = event.events;
    }
    return NULL;
}

int main(void)
{
    uint64_t one = 1;

    /* Control: the S173 poll path already registers an eventfd with EV_SIGNALED. */
    int poll_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    if (poll_fd < 0) {
        return fail("eventfd-poll");
    }
    if (write(poll_fd, &one, sizeof(one)) != (ssize_t)sizeof(one)) {
        return fail("eventfd-poll-write");
    }
    struct pollfd pfd;
    memset(&pfd, 0, sizeof(pfd));
    pfd.fd = poll_fd;
    pfd.events = POLLIN;
    int poll_count = poll(&pfd, 1, 2000);
    line("event-timer-wake: poll=%d revents=%#x\n", poll_count, pfd.revents);
    if (poll_count != 1 || (pfd.revents & POLLIN) == 0) {
        line("event-timer-wake: FAIL poll saw no POLLIN\n");
        return 1;
    }
    uint64_t drain = 0;
    (void)read(poll_fd, &drain, sizeof(drain));
    close(poll_fd);

    /* The Ruby timer-thread shape: an eventfd added with EPOLLIN, a worker
       blocked in epoll_wait, and the main thread ringing the doorbell. */
    event_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
    if (event_fd < 0) {
        return fail("eventfd");
    }
    epoll_fd = epoll_create1(EPOLL_CLOEXEC);
    if (epoll_fd < 0) {
        return fail("epoll_create1");
    }
    struct epoll_event interest;
    memset(&interest, 0, sizeof(interest));
    interest.events = EPOLLIN;
    if (epoll_ctl(epoll_fd, EPOLL_CTL_ADD, event_fd, &interest) != 0) {
        return fail("epoll_ctl");
    }

    pthread_t worker;
    if (pthread_create(&worker, NULL, timer_waiter, NULL) != 0) {
        return fail("pthread_create");
    }
    usleep(100000);
    if (write(event_fd, &one, sizeof(one)) != (ssize_t)sizeof(one)) {
        return fail("eventfd-write");
    }
    if (pthread_join(worker, NULL) != 0) {
        return fail("pthread_join");
    }

    line("event-timer-wake: epoll_wait=%d events=%#x\n", wait_count, wait_events);
    if (wait_count != 1 || (wait_events & EPOLLIN) == 0) {
        line("event-timer-wake: FAIL epoll_wait saw no EPOLLIN\n");
        return 1;
    }
    line("event-timer-wake: done\n");
    return 0;
}
