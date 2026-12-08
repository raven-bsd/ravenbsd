/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S882: the exported C ABI `fork` and `_Fork` invalidate the inherited arc4random state.
 *
 * R01: prime the exported generator, fork, and make the child's first draw immediately. The
 *      parent draws its next block too; without the child reset the blocks are byte-identical
 *      because both sides read the same inherited keystream cursor.
 * R02: entropy failure after fork is covered by the crate test; this client proves the
 *      production path reaches the reset and never serves the parent's block.
 * R03: nested fork and concurrent generator activity (a worker thread draws while the parent
 *      forks) must leave every child able to draw.
 *
 * The child never writes to the console: it returns its blocks through a pipe so the serial
 * transcript has one writer.
 */

#include <pthread.h>
#include <poll.h>
#include <sched.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define BLOCK 64
#define CHILD_DREW 1
#define NESTED_OK 2
#define WORKER_CHUNK (1024 * 1024)

static volatile int worker_stop;

static long raven_debug_write(const char *text, size_t length) {
#if defined(__x86_64__)
    register long number __asm__("rax") = 0x03;
    register long pointer __asm__("rdi") = (long)text;
    register long count __asm__("rsi") = (long)length;
    __asm__ volatile("syscall"
                     : "+r"(number)
                     : "r"(pointer), "r"(count)
                     : "rcx", "r11", "memory");
    return number;
#elif defined(__aarch64__)
    register long number __asm__("x8") = 0x03;
    register long pointer __asm__("x0") = (long)text;
    register long count __asm__("x1") = (long)length;
    __asm__ volatile("svc #0"
                     : "+r"(pointer)
                     : "r"(number), "r"(count)
                     : "memory");
    return pointer;
#else
#error "unsupported architecture"
#endif
}

static void write_all(const char *text, size_t length) {
    while (length > 0) {
        long written = raven_debug_write(text, length);
        if (written <= 0)
            return;
        text += written;
        length -= (size_t)written;
    }
}

static void write_text(const char *text) {
    write_all(text, strlen(text));
}

static void report(const char *what) {
    write_text("s882-arc4random-fork: ");
    write_text(what);
    write_text("\n");
}

static void report_failure(const char *what) {
    write_text("s882-arc4random-fork: fail ");
    write_text(what);
    write_text("\n");
}

static int write_payload(int fd, unsigned char flags, const unsigned char *bytes,
                         size_t length) {
    unsigned char payload[1 + BLOCK];
    size_t done = 0;

    payload[0] = flags;
    memcpy(payload + 1, bytes, length);
    while (done < 1 + length) {
        ssize_t count = write(fd, payload + done, 1 + length - done);
        if (count <= 0)
            return 0;
        done += (size_t)count;
    }
    return 1;
}

static int read_exact(int fd, unsigned char *buffer, size_t length) {
    size_t done = 0;

    while (done < length) {
        struct pollfd poll_fd;
        ssize_t count;

        poll_fd.fd = fd;
        poll_fd.events = POLLIN;
        poll_fd.revents = 0;
        if (poll(&poll_fd, 1, 5000) != 1)
            return 0;
        count = read(fd, buffer + done, length - done);
        if (count <= 0)
            return 0;
        done += (size_t)count;
    }
    return 1;
}

static int read_payload(int fd, unsigned char *flags, unsigned char *bytes) {
    unsigned char payload[1 + BLOCK];

    if (!read_exact(fd, payload, sizeof(payload)))
        return 0;
    *flags = payload[0];
    memcpy(bytes, payload + 1, BLOCK);
    return 1;
}

/* The child's first draw: no application callback may have primed it. */
static void child_draw_and_exit(int result_fd) {
    unsigned char bytes[BLOCK];

    arc4random_buf(bytes, sizeof(bytes));
    (void)write_payload(result_fd, CHILD_DREW, bytes, sizeof(bytes));
    _exit(0);
}

static void *worker_main(void *argument) {
    unsigned char buffer[WORKER_CHUNK];

    (void)argument;
    while (__atomic_load_n(&worker_stop, __ATOMIC_ACQUIRE) == 0)
        arc4random_buf(buffer, sizeof(buffer));
    return NULL;
}

/* One fork route: parent and child draw the next block from the state that existed at fork. */
static int fork_route(int raw) {
    unsigned char parent_next[BLOCK];
    unsigned char child_bytes[BLOCK];
    unsigned char flags = 0;
    int result_fds[2];
    pid_t pid;
    int status = 0;

    if (pipe(result_fds) != 0) {
        report_failure("pipe");
        return 0;
    }
    pid = raw ? _Fork() : fork();
    if (pid < 0) {
        report_failure(raw ? "_Fork" : "fork");
        return 0;
    }
    if (pid == 0) {
        close(result_fds[0]);
        child_draw_and_exit(result_fds[1]);
    }
    arc4random_buf(parent_next, sizeof(parent_next));
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report_failure(raw ? "_Fork-status" : "child-status");
        return 0;
    }
    if (!read_payload(result_fds[0], &flags, child_bytes) || (flags & CHILD_DREW) == 0) {
        report_failure(raw ? "_Fork-result" : "child-result");
        return 0;
    }
    close(result_fds[0]);
    close(result_fds[1]);
    if (memcmp(child_bytes, parent_next, BLOCK) == 0) {
        report_failure(raw ? "_Fork-inherited" : "fork-inherited");
        return 0;
    }
    return 1;
}

/* A child forks a grandchild; every child must draw a block unlike its parent. */
static int nested_route(void) {
    unsigned char parent_next[BLOCK];
    unsigned char child_bytes[BLOCK];
    unsigned char flags = 0;
    int result_fds[2];
    int grandchild_fds[2];
    pid_t pid;
    pid_t grandchild;
    int status = 0;

    if (pipe(result_fds) != 0) {
        report_failure("nested-pipe");
        return 0;
    }
    pid = fork();
    if (pid < 0) {
        report_failure("nested-fork");
        return 0;
    }
    if (pid == 0) {
        unsigned char child_next[BLOCK];
        unsigned char grandchild_bytes[BLOCK];
        unsigned char grandchild_flags = 0;

        close(result_fds[0]);
        if (pipe(grandchild_fds) != 0)
            _exit(1);
        grandchild = fork();
        if (grandchild < 0)
            _exit(1);
        if (grandchild == 0) {
            close(grandchild_fds[0]);
            child_draw_and_exit(grandchild_fds[1]);
        }
        arc4random_buf(child_next, sizeof(child_next));
        if (waitpid(grandchild, &status, 0) != grandchild || !WIFEXITED(status) ||
            WEXITSTATUS(status) != 0)
            _exit(1);
        if (!read_payload(grandchild_fds[0], &grandchild_flags, grandchild_bytes) ||
            (grandchild_flags & CHILD_DREW) == 0 || memcmp(grandchild_bytes, child_next, BLOCK) == 0)
            _exit(1);
        (void)write_payload(result_fds[1], CHILD_DREW | NESTED_OK, child_next, BLOCK);
        _exit(0);
    }
    arc4random_buf(parent_next, sizeof(parent_next));
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report_failure("nested-child-status");
        return 0;
    }
    if (!read_payload(result_fds[0], &flags, child_bytes) ||
        (flags & (CHILD_DREW | NESTED_OK)) != (CHILD_DREW | NESTED_OK)) {
        report_failure("nested-child-result");
        return 0;
    }
    close(result_fds[0]);
    close(result_fds[1]);
    if (memcmp(child_bytes, parent_next, BLOCK) == 0) {
        report_failure("nested-inherited");
        return 0;
    }
    return 1;
}

/* The parent forks while a worker thread is drawing; the child must still draw. */
static int concurrent_route(void) {
    unsigned char child_bytes[BLOCK];
    unsigned char flags = 0;
    int result_fds[2];
    pthread_t worker;
    pid_t pid;
    int status = 0;

    if (pipe(result_fds) != 0) {
        report_failure("concurrent-pipe");
        return 0;
    }
    worker_stop = 0;
    if (pthread_create(&worker, NULL, worker_main, NULL) != 0) {
        report_failure("concurrent-worker");
        return 0;
    }
    pid = fork();
    if (pid < 0) {
        report_failure("concurrent-fork");
        return 0;
    }
    if (pid == 0) {
        close(result_fds[0]);
        child_draw_and_exit(result_fds[1]);
    }
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report_failure("concurrent-child-status");
        return 0;
    }
    __atomic_store_n(&worker_stop, 1, __ATOMIC_RELEASE);
    (void)pthread_join(worker, NULL);
    if (!read_payload(result_fds[0], &flags, child_bytes) || (flags & CHILD_DREW) == 0) {
        report_failure("concurrent-result");
        return 0;
    }
    close(result_fds[0]);
    close(result_fds[1]);
    return 1;
}

int main(void) {
    unsigned char prime[BLOCK];

    report("start");

    /* Prime the exported generator well inside one rekey interval. */
    arc4random_buf(prime, sizeof(prime));

    if (!fork_route(0)) {
        report("fail");
        return 1;
    }
    report("fork child differs");

    if (!fork_route(1)) {
        report("fail");
        return 1;
    }
    report("_Fork child differs");

    if (!nested_route()) {
        report("fail");
        return 1;
    }
    report("nested grandchild differs");

    if (!concurrent_route()) {
        report("fail");
        return 1;
    }
    report("concurrent child drew");

    report("ok");
    return 0;
}
