/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S889: concurrent `pthread_atfork` registrations must each own one slot and publish a complete
 * prepare/parent/child triplet, and the child of a fork must be able to mutate the environment.
 *
 * Eight threads register distinct triplets behind one start gate. `fork` then runs the prepare
 * handlers in the parent, the child handlers in the child and the parent handlers in the parent;
 * every one of the 24 callbacks must run exactly once, which is only possible when no concurrent
 * registration lost or mixed its slot. The child also sets, reads and unsets a variable before it
 * exits, so the environment allocation and publication path runs on the child side; the parent
 * checks that its own environment and the child's variable never leak into it.
 *
 * The image runs this program as /init, before any console service exists, so the transcript goes
 * through the kernel DEBUG_WRITE syscall (0x03) rather than file descriptor 1.
 */

#include <pthread.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#define REGISTRANTS 8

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
    write_text("s889-atfork-env: fail ");
    write_text(what);
    write_text("\n");
}

static volatile int prepare_hits[REGISTRANTS];
static volatile int parent_hits[REGISTRANTS];
static volatile int child_hits[REGISTRANTS];
static volatile int registrations;
static volatile int start_gate;

#define DECLARE_CALLBACK(kind, index) \
    static void kind##_##index(void) { __sync_fetch_and_add(&kind##_hits[index], 1); }

#define DECLARE_TRIPLET(index) \
    DECLARE_CALLBACK(prepare, index) \
    DECLARE_CALLBACK(parent, index) \
    DECLARE_CALLBACK(child, index)

DECLARE_TRIPLET(0)
DECLARE_TRIPLET(1)
DECLARE_TRIPLET(2)
DECLARE_TRIPLET(3)
DECLARE_TRIPLET(4)
DECLARE_TRIPLET(5)
DECLARE_TRIPLET(6)
DECLARE_TRIPLET(7)

struct triplet {
    void (*prepare)(void);
    void (*parent)(void);
    void (*child)(void);
};

static const struct triplet TRIPLETS[REGISTRANTS] = {
    {prepare_0, parent_0, child_0},
    {prepare_1, parent_1, child_1},
    {prepare_2, parent_2, child_2},
    {prepare_3, parent_3, child_3},
    {prepare_4, parent_4, child_4},
    {prepare_5, parent_5, child_5},
    {prepare_6, parent_6, child_6},
    {prepare_7, parent_7, child_7},
};

static void *register_triplet(void *argument) {
    long index = (long)argument;

    while (__atomic_load_n(&start_gate, __ATOMIC_ACQUIRE) == 0)
        sched_yield();
    if (pthread_atfork(TRIPLETS[index].prepare, TRIPLETS[index].parent,
                       TRIPLETS[index].child) == 0)
        __sync_fetch_and_add(&registrations, 1);
    return NULL;
}

static int register_concurrently(void) {
    pthread_t threads[REGISTRANTS];
    long index;

    for (index = 0; index < REGISTRANTS; index++) {
        if (pthread_create(&threads[index], NULL, register_triplet,
                           (void *)index) != 0)
            return 0;
    }
    __atomic_store_n(&start_gate, 1, __ATOMIC_RELEASE);
    for (index = 0; index < REGISTRANTS; index++) {
        if (pthread_join(threads[index], NULL) != 0)
            return 0;
    }
    return registrations == REGISTRANTS;
}

static int child_work(void) {
    const char *value;
    int index;

    for (index = 0; index < REGISTRANTS; index++) {
        if (prepare_hits[index] != 1 || child_hits[index] != 1 ||
            parent_hits[index] != 0)
            return 21;
    }
    value = getenv("S889_PARENT");
    if (value == NULL || strcmp(value, "kept") != 0)
        return 22;
    if (setenv("S889_CHILD", "ok", 1) != 0)
        return 23;
    value = getenv("S889_CHILD");
    if (value == NULL || strcmp(value, "ok") != 0)
        return 24;
    if (unsetenv("S889_CHILD") != 0)
        return 25;
    if (getenv("S889_CHILD") != NULL)
        return 26;
    return 0;
}

int main(void) {
    const char *value;
    pid_t pid;
    int status = 0;
    int index;

    write_text("s889-atfork-env: start\n");

    if (setenv("S889_PARENT", "kept", 1) != 0) {
        report_failure("setup");
        return 1;
    }
    if (!register_concurrently()) {
        report_failure("registration");
        return 1;
    }
    write_text("s889-atfork-env: registrations ok\n");

    pid = fork();
    if (pid < 0) {
        report_failure("fork");
        return 1;
    }
    if (pid == 0)
        _exit(child_work());

    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status) ||
        WEXITSTATUS(status) != 0) {
        report_failure("child");
        return 1;
    }
    for (index = 0; index < REGISTRANTS; index++) {
        if (prepare_hits[index] != 1 || parent_hits[index] != 1 ||
            child_hits[index] != 0) {
            report_failure("parent-handlers");
            return 1;
        }
    }
    write_text("s889-atfork-env: fork handlers ok\n");

    if (getenv("S889_CHILD") != NULL) {
        report_failure("child-leak");
        return 1;
    }
    value = getenv("S889_PARENT");
    if (value == NULL || strcmp(value, "kept") != 0) {
        report_failure("parent-env");
        return 1;
    }
    write_text("s889-atfork-env: ok\n");
    return 0;
}
