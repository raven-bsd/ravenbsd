/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S882: the exported C ABI `fork` runs the pthread atfork lifecycle.
 *
 * R01: prepare handlers run in reverse registration order, parent and child handlers in
 * registration order.
 * R02: the child keeps one valid thread (TLS, pthread_create/join, malloc) while the parent's
 * worker thread and state survive unchanged.
 *
 * The child sends its observed handler order and result bits to the parent through a pipe and
 * never writes to the console, so the serial transcript has one writer.
 */

#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define MAX_SEQUENCE 16
#define CHILD_ORDER_OK 1
#define CHILD_TLS_OK 2
#define CHILD_THREAD_OK 4

static int sequence[MAX_SEQUENCE];
static int sequence_length;

static volatile int worker_request;
static volatile int worker_stop;
static int worker_write_fd = -1;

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

static void write_number(int value) {
    char digits[12];
    char reversed[12];
    int length = 0;
    int index = 0;
    if (value == 0) {
        digits[length++] = '0';
    } else {
        while (value > 0 && index < (int)sizeof(reversed)) {
            reversed[index++] = (char)('0' + value % 10);
            value /= 10;
        }
        while (index > 0)
            digits[length++] = reversed[--index];
    }
    write_all(digits, (size_t)length);
}

static void report_failure(const char *what) {
    write_text("s882-fork: fail ");
    write_text(what);
    write_text("\n");
}

static void mark(int value) {
    if (sequence_length < MAX_SEQUENCE)
        sequence[sequence_length++] = value;
}

static void prepare_first(void) {
    mark(1);
}

static void prepare_second(void) {
    mark(2);
}

static void parent_first(void) {
    mark(3);
}

static void parent_second(void) {
    mark(4);
}

static void child_first(void) {
    mark(5);
}

static void child_second(void) {
    mark(6);
}

static int order_is(const int *wanted, int length) {
    if (sequence_length != length)
        return 0;
    return memcmp(sequence, wanted, (size_t)length * sizeof(sequence[0])) == 0;
}

static void report_order(const char *who, const int *order, int length) {
    int index;
    write_text("s882-fork: ");
    write_text(who);
    write_text(" order=");
    for (index = 0; index < length; index++) {
        if (index != 0)
            write_text(",");
        write_number(order[index]);
    }
    write_text("\n");
}

static void *worker_main(void *argument) {
    (void)argument;
    while (__atomic_load_n(&worker_stop, __ATOMIC_ACQUIRE) == 0) {
        if (__atomic_exchange_n(&worker_request, 0, __ATOMIC_ACQ_REL) != 0) {
            char byte = 'w';
            (void)!write(worker_write_fd, &byte, 1);
        }
        sched_yield();
    }
    return NULL;
}

static void *child_thread_main(void *argument) {
    return argument;
}

/* Raw `_Fork` child: no handler may have run, and the child repair must still be complete. */
static void raw_child_path(int result_fd) {
    unsigned char payload[5] = {0, 0, 0, 0, 0};
    pthread_t self;
    pthread_t thread;
    void *result = NULL;
    void *memory;
    unsigned int flags = 0;
    int index;

    if (sequence_length == 0)
        flags |= CHILD_ORDER_OK;
    self = pthread_self();
    if (self != (pthread_t)0)
        flags |= CHILD_TLS_OK;
    memory = malloc(64);
    if (memory != NULL) {
        if (pthread_create(&thread, NULL, child_thread_main, memory) == 0 &&
            pthread_join(thread, &result) == 0 && result == memory)
            flags |= CHILD_THREAD_OK;
        free(memory);
    }
    for (index = 0; index < 4; index++)
        payload[index] = (unsigned char)(sequence_length > index ? sequence[index] : 0);
    payload[4] = (unsigned char)flags;
    (void)!write(result_fd, payload, sizeof(payload));
    _exit(flags == (CHILD_ORDER_OK | CHILD_TLS_OK | CHILD_THREAD_OK) ? 0 : 1);
}

/* Runs in the child only. Writes four sequence bytes plus the result bits, then exits. */
static void child_path(int result_fd) {
    static const int expected[] = {2, 1, 5, 6};
    unsigned char payload[5] = {0, 0, 0, 0, 0};
    pthread_t self;
    pthread_t thread;
    void *result = NULL;
    void *memory;
    unsigned int flags = 0;
    int index;

    if (order_is(expected, (int)(sizeof(expected) / sizeof(expected[0]))))
        flags |= CHILD_ORDER_OK;
    self = pthread_self();
    if (self != (pthread_t)0)
        flags |= CHILD_TLS_OK;
    memory = malloc(64);
    if (memory != NULL) {
        if (pthread_create(&thread, NULL, child_thread_main, memory) == 0 &&
            pthread_join(thread, &result) == 0 && result == memory)
            flags |= CHILD_THREAD_OK;
        free(memory);
    }

    for (index = 0; index < 4; index++)
        payload[index] = (unsigned char)(sequence_length > index ? sequence[index] : 0);
    payload[4] = (unsigned char)flags;
    (void)!write(result_fd, payload, sizeof(payload));
    _exit(flags == (CHILD_ORDER_OK | CHILD_TLS_OK | CHILD_THREAD_OK) ? 0 : 1);
}

static int read_child_payload(int fd, unsigned char *payload, size_t length) {
    size_t done = 0;
    struct pollfd poll_fd;
    poll_fd.fd = fd;
    poll_fd.events = POLLIN;
    poll_fd.revents = 0;
    while (done < length) {
        ssize_t count;
        if (poll(&poll_fd, 1, 5000) != 1)
            return 0;
        count = read(fd, payload + done, length - done);
        if (count <= 0)
            return 0;
        done += (size_t)count;
    }
    return 1;
}

int main(void) {
    static const int expected_parent[] = {2, 1, 3, 4};
    int pipe_fds[2];
    int result_fds[2];
    unsigned char payload[5];
    int child_order[4];
    pthread_t worker;
    pid_t pid;
    int status = 0;
    int worker_alive;
    int child_ok;
    int index;

    write_text("s882-fork: start\n");

    if (pipe(pipe_fds) != 0 || pipe(result_fds) != 0) {
        report_failure("pipe");
        return 1;
    }
    worker_write_fd = pipe_fds[1];
    if (pthread_create(&worker, NULL, worker_main, NULL) != 0) {
        report_failure("worker-create");
        return 1;
    }

    if (pthread_atfork(prepare_first, parent_first, child_first) != 0 ||
        pthread_atfork(prepare_second, parent_second, child_second) != 0) {
        report_failure("pthread_atfork");
        return 1;
    }

    pid = fork();
    if (pid < 0) {
        report_failure("fork");
        return 1;
    }
    if (pid == 0) {
        close(pipe_fds[0]);
        close(result_fds[0]);
        child_path(result_fds[1]);
    }

    report_order("parent", sequence, sequence_length);

    /* Parent unchanged: its worker thread still runs and answers after the fork. */
    __atomic_store_n(&worker_request, 1, __ATOMIC_RELEASE);
    {
        struct pollfd poll_fd;
        char byte = 0;
        poll_fd.fd = pipe_fds[0];
        poll_fd.events = POLLIN;
        poll_fd.revents = 0;
        worker_alive = poll(&poll_fd, 1, 2000) == 1 &&
                       read(pipe_fds[0], &byte, 1) == 1 && byte == 'w';
    }

    child_ok = waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0;
    for (index = 0; index < 4; index++)
        child_order[index] = 0;

    if (!order_is(expected_parent, (int)(sizeof(expected_parent) / sizeof(expected_parent[0])))) {
        report_failure("parent-order");
        return 1;
    }
    if (!worker_alive) {
        report_failure("parent-worker");
        return 1;
    }
    write_text("s882-fork: parent worker alive\n");
    if (!child_ok) {
        report_failure("child-status");
        return 1;
    }
    write_text("s882-fork: parent wait=0\n");

    if (!read_child_payload(result_fds[0], payload, sizeof(payload))) {
        report_failure("child-result");
        return 1;
    }
    for (index = 0; index < 4; index++)
        child_order[index] = payload[index];
    report_order("child", child_order, 4);
    if ((payload[4] & CHILD_ORDER_OK) == 0) {
        report_failure("child-order");
        return 1;
    }
    if ((payload[4] & CHILD_TLS_OK) == 0) {
        report_failure("child-tls");
        return 1;
    }
    write_text("s882-fork: child tls ok\n");
    if ((payload[4] & CHILD_THREAD_OK) == 0) {
        report_failure("child-thread");
        return 1;
    }
    write_text("s882-fork: child ok\n");

    /* Raw _Fork: the same registered handlers must not run on either side. */
    sequence_length = 0;
    pid = _Fork();
    if (pid < 0) {
        report_failure("_Fork");
        return 1;
    }
    if (pid == 0) {
        close(result_fds[0]);
        raw_child_path(result_fds[1]);
    }
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        report_failure("_Fork-status");
        return 1;
    }
    if (!read_child_payload(result_fds[0], payload, sizeof(payload))) {
        report_failure("_Fork-result");
        return 1;
    }
    write_text("s882-fork: _Fork parent sequence=");
    write_number(sequence_length);
    write_text("\n");
    if (sequence_length != 0) {
        report_failure("_Fork-parent-handler");
        return 1;
    }
    for (index = 0; index < 4; index++)
        child_order[index] = payload[index];
    report_order("_Fork child", child_order, 4);
    if (payload[4] != (CHILD_ORDER_OK | CHILD_TLS_OK | CHILD_THREAD_OK)) {
        report_failure("_Fork-child");
        return 1;
    }
    write_text("s882-fork: _Fork child tls ok\n");
    write_text("s882-fork: _Fork ok\n");

    __atomic_store_n(&worker_stop, 1, __ATOMIC_RELEASE);
    (void)pthread_join(worker, NULL);
    close(pipe_fds[0]);
    close(pipe_fds[1]);
    close(result_fds[0]);
    close(result_fds[1]);

    write_text("s882-fork: ok\n");
    return 0;
}
