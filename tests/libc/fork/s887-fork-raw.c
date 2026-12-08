/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S887-R03: `_Fork` from an asynchronous signal handler must make progress even though the
 * interrupted process has a thread inside the ordinary fork prologue, which owns the atfork
 * handler lock.
 *
 * A worker calls fork() with a prepare handler that blocks in read(). The main thread raises
 * SIGALRM; the handler calls _Fork, the child calls _exit(0) immediately, and the parent reaps
 * it. On the old raw path _Fork waits for the handler lock held by the worker while the worker
 * waits for the handler to return, so the case stops making progress until the qtest timeout.
 */

#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int release_pipe[2];
static volatile int prepare_entered;
static volatile int alarm_fired;
static volatile int raw_pid;
static volatile int raw_failed;
static volatile int worker_ok;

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
    write_text("s887-fork: fail ");
    write_text(what);
    write_text("\n");
}

/* Runs in the ordinary fork prologue of the worker, after the handler lock is taken. */
static void prepare_block(void) {
    char byte;
    __atomic_store_n(&prepare_entered, 1, __ATOMIC_RELEASE);
    (void)!read(release_pipe[0], &byte, 1);
}

/* The SIGALRM handler's raw path. The child exits without touching the transcript. */
static void alarm_handler(int signo) {
    pid_t pid;
    char byte = 'r';
    (void)signo;
    __atomic_store_n(&alarm_fired, 1, __ATOMIC_RELEASE);
    pid = _Fork();
    if (pid == 0)
        _exit(0);
    if (pid < 0) {
        __atomic_store_n(&raw_failed, 1, __ATOMIC_RELEASE);
        return;
    }
    __atomic_store_n(&raw_pid, pid, __ATOMIC_RELEASE);
    (void)!write(release_pipe[1], &byte, 1);
}

static void *worker_main(void *argument) {
    pid_t pid;
    int status = 0;
    (void)argument;
    pid = fork();
    if (pid < 0)
        return NULL;
    if (pid == 0)
        _exit(0);
    if (waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0)
        __atomic_store_n(&worker_ok, 1, __ATOMIC_RELEASE);
    return NULL;
}

int main(void) {
    struct sigaction action;
    pthread_t worker;

    write_text("s887-fork: start\n");

    if (pipe(release_pipe) != 0) {
        report_failure("pipe");
        return 1;
    }
    memset(&action, 0, sizeof(action));
    action.sa_handler = alarm_handler;
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGALRM, &action, NULL) != 0) {
        report_failure("sigaction");
        return 1;
    }
    if (pthread_atfork(prepare_block, NULL, NULL) != 0) {
        report_failure("pthread_atfork");
        return 1;
    }
    if (pthread_create(&worker, NULL, worker_main, NULL) != 0) {
        report_failure("worker-create");
        return 1;
    }

    /* Raise only after the worker is inside the ordinary fork prologue and owns its lock. */
    while (__atomic_load_n(&prepare_entered, __ATOMIC_ACQUIRE) == 0)
        sched_yield();

    raise(SIGALRM);
    if (__atomic_load_n(&alarm_fired, __ATOMIC_ACQUIRE) == 0) {
        report_failure("handler");
        return 1;
    }
    if (__atomic_load_n(&raw_failed, __ATOMIC_ACQUIRE) != 0) {
        report_failure("handler-fork");
        return 1;
    }

    {
        int status = 0;
        pid_t wanted = (pid_t)__atomic_load_n(&raw_pid, __ATOMIC_ACQUIRE);
        if (wanted <= 0 || waitpid(wanted, &status, 0) != wanted || !WIFEXITED(status) ||
            WEXITSTATUS(status) != 0) {
            report_failure("raw-child-status");
            return 1;
        }
    }
    write_text("s887-fork: raw child reaped\n");

    if (pthread_join(worker, NULL) != 0) {
        report_failure("worker-join");
        return 1;
    }
    if (__atomic_load_n(&worker_ok, __ATOMIC_ACQUIRE) == 0) {
        report_failure("ordinary-child-status");
        return 1;
    }
    write_text("s887-fork: ordinary child reaped\n");
    write_text("s887-fork: ok\n");
    return 0;
}
