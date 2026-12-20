/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* A canonical input byte must wake a pending master read without slave output. */
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static int fail(const char *step)
{
    printf("pty-master-echo: fail %s\n", step);
    return 1;
}

static int blocked_in_read(pid_t child)
{
    /* Raven OBSERVE(WAIT_V1, pid, &syscall, 1) samples the sleeping thread.
     * Wait for READ instead of relying on the child running within a fixed sleep. */
    for (int attempt = 0; attempt < 300; ++attempt) {
        uint64_t syscall = UINT64_MAX;
#if defined(__aarch64__)
        register long x0 asm("x0") = 6;
        register long x1 asm("x1") = child;
        register uint64_t *x2 asm("x2") = &syscall;
        register long x3 asm("x3") = 1;
        register long x8 asm("x8") = 0x99;
        asm volatile("svc #0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x3), "r"(x8) : "memory");
        long result = x0;
#else
        register long rax asm("rax") = 0x99;
        register long r10 asm("r10") = 1;
        asm volatile("syscall" : "+a"(rax) : "D"(6L), "S"((long)child), "d"(&syscall), "r"(r10)
                     : "rcx", "r11", "memory");
        long result = rax;
#endif
        if (result != 1)
            return 0;
        if (syscall == 0x62)
            return 1;
        const struct timespec delay = { .tv_nsec = 10000000 };
        (void)nanosleep(&delay, NULL);
    }
    return 0;
}

int main(void)
{
    int master = posix_openpt(O_RDWR | O_NOCTTY);
    if (master < 0 || grantpt(master) != 0 || unlockpt(master) != 0)
        return fail("open master");
    const char *path = ptsname(master);
    int slave = path == NULL ? -1 : open(path, O_RDWR | O_NOCTTY);
    if (slave < 0)
        return fail("open slave");
    struct termios term;
    if (tcgetattr(slave, &term) != 0)
        return fail("get termios");
    term.c_lflag = ICANON | ECHO;
    if (tcsetattr(slave, TCSANOW, &term) != 0)
        return fail("set termios");

    int result[2];
    if (pipe(result) != 0)
        return fail("pipe");
    pid_t child = fork();
    if (child < 0)
        return fail("fork");
    if (child == 0) {
        (void)close(result[0]);
        char byte = 0;
        if (read(master, &byte, 1) != 1 || write(result[1], &byte, 1) != 1)
            _exit(1);
        _exit(0);
    }

    (void)close(result[1]);
    const char *failure = NULL;
    if (!blocked_in_read(child)) {
        failure = "master read did not block";
    } else if (write(master, "x", 1) != 1) {
        failure = "write input";
    } else {
        struct pollfd ready = { .fd = result[0], .events = POLLIN };
        char byte = 0;
        if (poll(&ready, 1, 2000) != 1 || !(ready.revents & POLLIN) ||
            read(result[0], &byte, 1) != 1 || byte != 'x')
            failure = "pending master read did not receive echo";
    }

    if (failure != NULL)
        (void)kill(child, SIGKILL);
    int status;
    pid_t waited;
    do {
        waited = waitpid(child, &status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited != child)
        return fail("reap reader");
    if (failure != NULL)
        return fail(failure);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        return fail("reader status");

    (void)close(result[0]);
    (void)close(slave);
    (void)close(master);
    puts("pty-master-echo: ok");
    return 0;
}
