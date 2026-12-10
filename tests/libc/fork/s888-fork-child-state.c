/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S888: the fork child repairs the inherited RNG gate and environment reader state.
 *
 * The parent primes the generator, then forks through both the ordinary and the raw path.
 * Each child draws a block, reads and mutates the environment, and exits zero. The parent
 * reads the child's block and draws its own next block: a child that reused the inherited
 * keystream would produce the parent's block, so a difference proves the child reseeded.
 *
 * The child never writes to the console: it returns its block through a pipe and exits with
 * a code, and the parent reports, so the serial transcript has one writer.
 */

#include <poll.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define BLOCK 64
#define ITERATIONS 8
#define READ_TIMEOUT_MS 5000

static int block_pipe[2];

/* The image runs this program as /init, before any console service exists, so the transcript
 * goes through the kernel DEBUG_WRITE syscall (0x03) rather than file descriptor 1. */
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

static void report_failure(const char *what) {
    write_text("s888-fork: fail ");
    write_text(what);
    write_text("\n");
}

static int write_block(const unsigned char *block) {
    size_t done = 0;

    while (done < BLOCK) {
        ssize_t count = write(block_pipe[1], block + done, BLOCK - done);
        if (count <= 0)
            return 0;
        done += (size_t)count;
    }
    return 1;
}

static int read_block(unsigned char *block) {
    struct pollfd poll_fd;
    size_t done = 0;

    while (done < BLOCK) {
        ssize_t count;

        poll_fd.fd = block_pipe[0];
        poll_fd.events = POLLIN;
        poll_fd.revents = 0;
        if (poll(&poll_fd, 1, READ_TIMEOUT_MS) != 1)
            return 0;
        count = read(block_pipe[0], block + done, BLOCK - done);
        if (count <= 0)
            return 0;
        done += (size_t)count;
    }
    return 1;
}

/* The child contract: the inherited RNG state is gone, and the environment works. */
static void child_work(void) __attribute__((noreturn));
static void child_work(void) {
    unsigned char block[BLOCK];
    const char *value;

    arc4random_buf(block, sizeof(block));
    if (!write_block(block))
        _exit(15);

    value = getenv("S888_TOUCH");
    if (value == NULL || strcmp(value, "parent") != 0)
        _exit(11);
    if (setenv("S888_CHILD", "ok", 1) != 0)
        _exit(12);
    value = getenv("S888_CHILD");
    if (value == NULL || strcmp(value, "ok") != 0)
        _exit(13);
    if (unsetenv("S888_CHILD") != 0)
        _exit(14);
    _exit(0);
}

static int run_child(pid_t pid, const char *what) {
    unsigned char child_block[BLOCK];
    unsigned char parent_block[BLOCK];
    int status = 0;

    if (pid < 0) {
        report_failure(what);
        return 1;
    }
    if (pid == 0)
        child_work();
    if (!read_block(child_block) || waitpid(pid, &status, 0) != pid ||
        !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report_failure(what);
        return 1;
    }
    arc4random_buf(parent_block, sizeof(parent_block));
    if (memcmp(child_block, parent_block, BLOCK) == 0) {
        report_failure(what);
        return 1;
    }
    return 0;
}

int main(void) {
    unsigned char warm[32];
    int index;

    write_text("s888-fork: start\n");

    if (setenv("S888_TOUCH", "parent", 1) != 0 || pipe(block_pipe) != 0) {
        report_failure("setup");
        return 1;
    }
    /* Prime and advance the generator so an inherited continuation would be observable. */
    arc4random_buf(warm, sizeof(warm));

    for (index = 0; index < ITERATIONS; index++) {
        if (run_child(fork(), "ordinary-child") != 0)
            return 1;
    }
    write_text("s888-fork: ordinary children ok\n");

    for (index = 0; index < ITERATIONS; index++) {
        if (run_child(_Fork(), "raw-child") != 0)
            return 1;
    }
    write_text("s888-fork: raw children ok\n");

    if (getenv("S888_CHILD") != NULL) {
        report_failure("parent-child-var");
        return 1;
    }
    {
        const char *value = getenv("S888_TOUCH");
        if (value == NULL || strcmp(value, "parent") != 0) {
            report_failure("parent-env");
            return 1;
        }
    }

    write_text("s888-fork: ok\n");
    return 0;
}
