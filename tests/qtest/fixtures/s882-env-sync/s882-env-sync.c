/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S882 environment-synchronisation probe. It runs as /init on the base profile.
 *
 * R01: a program-assigned `environ` is read by eight threads that start together; every round
 * reassigns `environ` so the old lazy reload path races again. Each thread must see the same
 * complete published value through getenv and getenv_r.
 * R02: one writer flips a variable while four readers scan; every observed value must be the
 * old or the new complete string, and an unchanged variable must stay visible. Then POSIX
 * overwrite/no-overwrite, unset, clear and caller-owned putenv are checked.
 *
 * The image runs the probe as /init before any console service exists, so the transcript goes
 * through the kernel DEBUG_WRITE syscall.
 */

#include <errno.h>
#include <sched.h>
#include <pthread.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define ROUNDS 16
#define R01_READERS 8
#define R01_ITERATIONS 100
#define ENTRY_COUNT 1024
#define KEY_INDEX 1023
#define R02_READERS 4
#define R02_FLIPS 5000
#define R02_VALUE_A "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
#define R02_VALUE_B "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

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
    int length = 0;
    if (value == 0) {
        digits[length++] = '0';
    } else {
        char reversed[12];
        int index = 0;
        while (value > 0 && index < (int)sizeof(reversed)) {
            reversed[index++] = (char)('0' + value % 10);
            value /= 10;
        }
        while (index > 0)
            digits[length++] = reversed[--index];
    }
    write_all(digits, (size_t)length);
}

static void fail(const char *stage) {
    write_text("s882-env: fail ");
    write_text(stage);
    write_text("\n");
}

extern char **environ;

static char *initial_a[ENTRY_COUNT + 1];
static char *initial_b[ENTRY_COUNT + 1];
static char storage_a[ENTRY_COUNT][40];
static char storage_b[ENTRY_COUNT][40];

static volatile int start_gate;

static void build_arrays(void) {
    int index;
    for (index = 0; index < ENTRY_COUNT; index++) {
        size_t length = (size_t)snprintf(storage_a[index], sizeof(storage_a[index]),
                                         "S882_ENV_%d=value-a", index);
        size_t length_b = (size_t)snprintf(storage_b[index], sizeof(storage_b[index]),
                                           "S882_ENV_%d=value-a", index);
        if (length >= sizeof(storage_a[index]) || length_b >= sizeof(storage_b[index]))
            _exit(1);
        initial_a[index] = storage_a[index];
        initial_b[index] = storage_b[index];
    }
    initial_a[ENTRY_COUNT] = NULL;
    initial_b[ENTRY_COUNT] = NULL;
}

static void wait_for_start(void) {
    while (__atomic_load_n(&start_gate, __ATOMIC_ACQUIRE) == 0)
        sched_yield();
}

static void *r01_worker(void *argument) {
    (void)argument;
    int iteration;
    wait_for_start();
    for (iteration = 0; iteration < R01_ITERATIONS; iteration++) {
        const char *value = getenv("S882_ENV_1023");
        char buffer[40];
        if (value == NULL || strcmp(value, "value-a") != 0)
            return (void *)1;
        if (getenv_r("S882_ENV_1023", buffer, sizeof(buffer)) != 0)
            return (void *)2;
        if (strcmp(buffer, "value-a") != 0)
            return (void *)3;
    }
    return NULL;
}

static int r01(void) {
    int round;
    for (round = 0; round < ROUNDS; round++) {
        pthread_t threads[R01_READERS];
        int index;
        int failures = 0;
        environ = (round & 1) != 0 ? initial_b : initial_a;
        __atomic_store_n(&start_gate, 0, __ATOMIC_RELEASE);
        for (index = 0; index < R01_READERS; index++) {
            if (pthread_create(&threads[index], NULL, r01_worker, NULL) != 0) {
                fail("r01-create");
                return -1;
            }
        }
        __atomic_store_n(&start_gate, 1, __ATOMIC_RELEASE);
        for (index = 0; index < R01_READERS; index++) {
            void *result = NULL;
            if (pthread_join(threads[index], &result) != 0 || result != NULL)
                failures++;
        }
        if (failures != 0) {
            fail("r01-readers");
            return -1;
        }
    }
    return 0;
}

static volatile int r02_stop;
static volatile int r02_failures;

static void *r02_writer(void *argument) {
    (void)argument;
    int flip;
    for (flip = 0; flip < R02_FLIPS; flip++) {
        const char *value = (flip & 1) != 0 ? R02_VALUE_A : R02_VALUE_B;
        if (setenv("S882_ATOM", value, 1) != 0) {
            __atomic_store_n(&r02_stop, 1, __ATOMIC_RELEASE);
            return (void *)1;
        }
    }
    __atomic_store_n(&r02_stop, 1, __ATOMIC_RELEASE);
    return NULL;
}

static void *r02_reader(void *argument) {
    (void)argument;
    while (__atomic_load_n(&r02_stop, __ATOMIC_ACQUIRE) == 0) {
        const char *value = getenv("S882_ATOM");
        const char *keep = getenv("S882_KEEP");
        char buffer[64];
        if (value == NULL ||
            (strcmp(value, R02_VALUE_A) != 0 && strcmp(value, R02_VALUE_B) != 0)) {
            __atomic_store_n(&r02_failures, 1, __ATOMIC_RELEASE);
            return (void *)1;
        }
        if (keep == NULL || strcmp(keep, "stable") != 0) {
            __atomic_store_n(&r02_failures, 1, __ATOMIC_RELEASE);
            return (void *)2;
        }
        if (getenv_r("S882_ATOM", buffer, sizeof(buffer)) != 0 ||
            (strcmp(buffer, R02_VALUE_A) != 0 && strcmp(buffer, R02_VALUE_B) != 0)) {
            __atomic_store_n(&r02_failures, 1, __ATOMIC_RELEASE);
            return (void *)3;
        }
        if (getenv_r("S882_ATOM", buffer, 4) == 0 || errno != ERANGE) {
            __atomic_store_n(&r02_failures, 1, __ATOMIC_RELEASE);
            return (void *)4;
        }
    }
    return NULL;
}

static int r02(void) {
    pthread_t writer;
    pthread_t readers[R02_READERS];
    static char caller_value[] = "S882_PUT=caller";
    int index;
    int status = 0;
    char *held;

    if (clearenv() != 0) {
        fail("r02-clear-adopt");
        return -1;
    }
    if (setenv("S882_KEEP", "stable", 1) != 0 || setenv("S882_ATOM", R02_VALUE_A, 1) != 0) {
        fail("r02-init");
        return -1;
    }
    __atomic_store_n(&r02_stop, 0, __ATOMIC_RELEASE);
    __atomic_store_n(&r02_failures, 0, __ATOMIC_RELEASE);
    if (pthread_create(&writer, NULL, r02_writer, NULL) != 0) {
        fail("r02-writer");
        return -1;
    }
    for (index = 0; index < R02_READERS; index++) {
        if (pthread_create(&readers[index], NULL, r02_reader, NULL) != 0) {
            fail("r02-reader");
            return -1;
        }
    }
    if (pthread_join(writer, NULL) != 0)
        status = -1;
    for (index = 0; index < R02_READERS; index++) {
        if (pthread_join(readers[index], NULL) != 0)
            status = -1;
    }
    if (status != 0 || __atomic_load_n(&r02_failures, __ATOMIC_ACQUIRE) != 0) {
        fail("r02-readers");
        return -1;
    }

    if (setenv("S882_ATOM", "ignored", 0) != 0) {
        fail("r02-nooverwrite");
        return -1;
    }
    {
        const char *value = getenv("S882_ATOM");
        if (value == NULL ||
            (strcmp(value, R02_VALUE_A) != 0 && strcmp(value, R02_VALUE_B) != 0)) {
            fail("r02-nooverwrite-value");
            return -1;
        }
    }
    if (setenv("S882_ATOM", "final", 1) != 0) {
        fail("r02-overwrite");
        return -1;
    }
    if (unsetenv("S882_ATOM") != 0 || getenv("S882_ATOM") != NULL) {
        fail("r02-unset");
        return -1;
    }
    if (putenv(caller_value) != 0) {
        fail("r02-putenv");
        return -1;
    }
    held = getenv("S882_PUT");
    if (held == NULL || strcmp(held, "caller") != 0) {
        fail("r02-putenv-value");
        return -1;
    }
    if (setenv("S882_OTHER", "x", 1) != 0) {
        fail("r02-other");
        return -1;
    }
    held = getenv("S882_PUT");
    if (held == NULL || strcmp(held, "caller") != 0) {
        fail("r02-putenv-lifetime");
        return -1;
    }
    if (clearenv() != 0 || getenv("S882_KEEP") != NULL || getenv("S882_PUT") != NULL ||
        environ == NULL || environ[0] != NULL) {
        fail("r02-clear");
        return -1;
    }
    if (setenv("S882_AFTER", "ok", 1) != 0) {
        fail("r02-after-clear");
        return -1;
    }
    {
        const char *value = getenv("S882_AFTER");
        if (value == NULL || strcmp(value, "ok") != 0) {
            fail("r02-after-value");
            return -1;
        }
    }
    return 0;
}

int main(void) {
    write_text("s882-env: start\n");
    build_arrays();

    if (r01() != 0)
        return 1;
    write_text("s882-env: r01 rounds=");
    write_number(ROUNDS);
    write_text(" readers=");
    write_number(R01_READERS);
    write_text("\n");

    if (r02() != 0)
        return 1;
    write_text("s882-env: r02 readers=");
    write_number(R02_READERS);
    write_text(" flips=");
    write_number(R02_FLIPS);
    write_text("\n");
    write_text("s882-env: r02 posix\n");

    write_text("s882-env: ok\n");
    return 0;
}
