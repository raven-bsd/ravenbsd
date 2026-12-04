/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S173c PG-26 copyout destination assertion.
 *
 * The mapped control is a valid writable `struct pollfd[1]` with fd=-1 and events=0; with no
 * registration the wait is empty, so `poll` and `ppoll` both return 0 with revents=0. The
 * read-only case maps the array, makes its page read-only with mprotect (the input is still
 * readable, `revents` is not writable) and requires -1/EFAULT from both entry points. The
 * concurrent case blocks on a pipe read end with a 1 s timeout while a helper thread unmaps the
 * destination page, then requires -1/EFAULT after the wait. Every boundary runs in a forked
 * child so the parent proves the child exited normally and was never killed by a page fault.
 *
 * The guest is /init and has no stdio fds; progress goes through the kernel debug console
 * (DEBUG_WRITE, 0x03), the same path the pg26-pointer fixture uses. */

#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stddef.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096
#define WAIT_TIMEOUT_MS 1000
#define WAIT_TIMEOUT_SECS 1
#define UNMAP_DELAY_NS (100L * 1000L * 1000L)
#define WAIT_MIN_MS 800
#define WAIT_MAX_MS 10000

struct unmap_state {
    char *page;
    volatile int release;
    volatile int unmapped;
};

static long debug_write(const char *bytes, size_t length) {
    register long number asm("rax") = 3;
    register const char *pointer asm("rdi") = bytes;
    register size_t len asm("rsi") = length;
    __asm__ volatile("syscall"
                     : "+r"(number)
                     : "r"(pointer), "r"(len)
                     : "rcx", "r11", "memory");
    return number;
}

static void say(const char *text) {
    (void)debug_write(text, strlen(text));
}

static void say_uint(unsigned long value) {
    char digits[20];
    size_t used = 0;

    do {
        digits[used++] = (char)('0' + (value % 10));
        value /= 10;
    } while (value != 0);
    while (used != 0) {
        --used;
        (void)debug_write(&digits[used], 1);
    }
}

static int fail(const char *what) {
    say("pg26-copyout: fail ");
    say(what);
    say("\n");
    return 1;
}

static int fail_child(const char *what, int value) {
    say("pg26-copyout: fail ");
    say(what);
    say("=");
    say_uint((unsigned long)(long)value);
    say("\n");
    return 1;
}

static long long now_ms(void) {
    struct timespec ts;

    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return -1;
    }
    return (long long)ts.tv_sec * 1000LL + (long long)ts.tv_nsec / 1000000LL;
}

static int mapped_case(int use_ppoll) {
    struct pollfd control;
    int result;

    control.fd = -1;
    control.events = 0;
    control.revents = 0;
    errno = 0;
    if (use_ppoll) {
        result = ppoll(&control, 1, NULL, NULL);
    } else {
        result = poll(&control, 1, 0);
    }
    if (result != 0 || errno != 0 || control.revents != 0) {
        say("pg26-copyout: fail mapped result=");
        say_uint((unsigned long)(long)result);
        say(" errno=");
        say_uint((unsigned long)errno);
        say(" revents=");
        say_uint((unsigned long)(long)control.revents);
        say("\n");
        return 1;
    }
    return 0;
}

static int mapped_control(void) {
    if (mapped_case(0) != 0) {
        return 1;
    }
    if (mapped_case(1) != 0) {
        return 1;
    }
    say("pg26-copyout: mapped ok\n");
    return 0;
}

/* One read-only destination case. `use_ppoll` selects ppoll over poll. */
static int read_only_case(int use_ppoll) {
    char *page;
    struct pollfd *fds;
    int result;

    page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) {
        return 10;
    }
    fds = (struct pollfd *)page;
    fds->fd = -1;
    fds->events = 0;
    fds->revents = 0;
    if (mprotect(page, PAGE, PROT_READ) != 0) {
        return 11;
    }
    errno = 0;
    if (use_ppoll) {
        result = ppoll(fds, 1, NULL, NULL);
    } else {
        result = poll(fds, 1, 0);
    }
    if (result != -1) {
        return 12;
    }
    if (errno != EFAULT) {
        return 13;
    }
    return 0;
}

static int read_only_child(void) {
    int status;

    status = read_only_case(0);
    if (status != 0) {
        return status;
    }
    return read_only_case(1);
}

static void *unmap_after_release(void *argument) {
    struct unmap_state *state = argument;
    struct timespec pause = {0, 1000L * 1000L};
    struct timespec delay = {0, UNMAP_DELAY_NS};

    while (!state->release) {
        (void)nanosleep(&pause, NULL);
    }
    (void)nanosleep(&delay, NULL);
    if (munmap(state->page, PAGE) == 0) {
        state->unmapped = 1;
    }
    return NULL;
}

/* One concurrent-unmap case. `use_ppoll` selects ppoll over poll. */
static int concurrent_case(int use_ppoll) {
    struct pollfd *fds;
    struct unmap_state state;
    struct timespec timeout = {WAIT_TIMEOUT_SECS, 0};
    pthread_t thread;
    char *page;
    long long started;
    long long finished;
    int pipe_fds[2];
    int result;
    int saved_errno;

    if (pipe(pipe_fds) != 0) {
        return 17;
    }
    page = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (page == MAP_FAILED) {
        return 10;
    }
    fds = (struct pollfd *)page;
    fds->fd = pipe_fds[0];
    fds->events = POLLIN;
    fds->revents = 0;

    state.page = page;
    state.release = 0;
    state.unmapped = 0;
    if (pthread_create(&thread, NULL, unmap_after_release, &state) != 0) {
        return 16;
    }
    /* The helper waits for release, sleeps 100 ms, then unmaps while the wait is in progress. */
    state.release = 1;
    started = now_ms();
    errno = 0;
    if (use_ppoll) {
        result = ppoll(fds, 1, &timeout, NULL);
    } else {
        result = poll(fds, 1, WAIT_TIMEOUT_MS);
    }
    saved_errno = errno;
    finished = now_ms();
    if (pthread_join(thread, NULL) != 0) {
        return 18;
    }
    if (result != -1) {
        return 12;
    }
    if (saved_errno != EFAULT) {
        say("pg26-copyout: fail concurrent errno=");
        say_uint((unsigned long)saved_errno);
        say(" result=");
        say_uint((unsigned long)(long)result);
        say("\n");
        return 13;
    }
    if (state.unmapped != 1) {
        return 14;
    }
    if (started < 0 || finished < started) {
        return 15;
    }
    if (finished - started < WAIT_MIN_MS || finished - started > WAIT_MAX_MS) {
        return 19;
    }
    return 0;
}

static int concurrent_child(void) {
    int status;

    status = concurrent_case(0);
    if (status != 0) {
        return status;
    }
    return concurrent_case(1);
}

static int run_child(const char *label, int (*body)(void)) {
    int status = 0;
    pid_t child;

    child = fork();
    if (child < 0) {
        return fail("fork");
    }
    if (child == 0) {
        _exit(body());
    }
    if (waitpid(child, &status, 0) < 0) {
        return fail("waitpid");
    }
    if (!WIFEXITED(status)) {
        return fail_child("child-signal", WTERMSIG(status));
    }
    if (WEXITSTATUS(status) != 0) {
        return fail_child("child-exit", WEXITSTATUS(status));
    }
    say(label);
    return 0;
}

int main(void) {
    if (mapped_control() != 0) {
        return 1;
    }
    if (run_child("pg26-copyout: read-only EFAULT\n", read_only_child) != 0) {
        return 1;
    }
    if (run_child("pg26-copyout: concurrent-unmap EFAULT\n", concurrent_child) != 0) {
        return 1;
    }
    return 0;
}
