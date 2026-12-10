/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S1011 time-zone cache probe. It runs as /init on the base profile.
 *
 * R01: eight threads make the very first `localtime_r` calls together with `TZ` set but no
 * `tzset`; every result must be the one complete UTC zone. The old unlocked shell cache could
 * initialise and reload the same `static mut` from several threads.
 * R02: one writer flips `TZ` between two zones while three readers convert one fixed instant;
 * every result must equal the complete snapshot of one of the two zones, never a mixture of
 * the old and the new state that an unlocked `tzset` reload could leave behind.
 *
 * The image runs the probe as /init before any console service exists, so the transcript goes
 * through the kernel DEBUG_WRITE syscall.
 */

#include <pthread.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define R01_THREADS 8
#define R02_READERS 3
#define R02_FLIPS 5000

#define ZONE_UTC "UTC0"
#define ZONE_EST "EST5EDT,M3.2.0,M11.1.0"

/* 2023-11-14T22:13:20Z: standard time in both test zones, so the two snapshots differ. */
#define FIXED_INSTANT ((time_t)1700000000)
/* 2026-12-09T09:00:00Z: the first-use row's UTC expectation. */
#define FIRST_INSTANT ((time_t)1796806800)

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
    write_text("tz-cache: fail ");
    write_text(stage);
    write_text("\n");
}

static volatile int r01_gate;
static volatile int r01_failures;

static int snapshot_is_utc(const struct tm *value) {
    return value->tm_gmtoff == 0 && value->tm_hour == 9 && value->tm_min == 0 &&
           value->tm_sec == 0 && value->tm_isdst == 0;
}

static void *r01_worker(void *argument) {
    (void)argument;
    struct tm broken;
    while (!__atomic_load_n(&r01_gate, __ATOMIC_ACQUIRE))
        ;
    if (localtime_r(&(time_t){FIRST_INSTANT}, &broken) == NULL) {
        __atomic_fetch_add(&r01_failures, 1, __ATOMIC_RELAXED);
        return NULL;
    }
    if (!snapshot_is_utc(&broken))
        __atomic_fetch_add(&r01_failures, 1, __ATOMIC_RELAXED);
    return NULL;
}

static int r01(void) {
    pthread_t threads[R01_THREADS];
    int index;

    __atomic_store_n(&r01_gate, 0, __ATOMIC_RELEASE);
    __atomic_store_n(&r01_failures, 0, __ATOMIC_RELEASE);
    if (setenv("TZ", ZONE_UTC, 1) != 0) {
        fail("r01-setenv");
        return -1;
    }
    for (index = 0; index < R01_THREADS; index++) {
        if (pthread_create(&threads[index], NULL, r01_worker, NULL) != 0) {
            fail("r01-create");
            return -1;
        }
    }
    __atomic_store_n(&r01_gate, 1, __ATOMIC_RELEASE);
    for (index = 0; index < R01_THREADS; index++) {
        if (pthread_join(threads[index], NULL) != 0) {
            fail("r01-join");
            return -1;
        }
    }
    if (__atomic_load_n(&r01_failures, __ATOMIC_ACQUIRE) != 0) {
        fail("r01-snapshot");
        return -1;
    }
    return 0;
}

static volatile int r02_done;
static volatile int r02_failures;
static struct tm expected_utc;
static struct tm expected_est;

static int same_snapshot(const struct tm *left, const struct tm *right) {
    return left->tm_sec == right->tm_sec && left->tm_min == right->tm_min &&
           left->tm_hour == right->tm_hour && left->tm_mday == right->tm_mday &&
           left->tm_mon == right->tm_mon && left->tm_year == right->tm_year &&
           left->tm_wday == right->tm_wday && left->tm_yday == right->tm_yday &&
           left->tm_isdst == right->tm_isdst && left->tm_gmtoff == right->tm_gmtoff;
}

static void *r02_writer(void *argument) {
    int flip;
    (void)argument;
    for (flip = 0; flip < R02_FLIPS; flip++) {
        const char *zone = (flip & 1) == 0 ? ZONE_EST : ZONE_UTC;
        if (setenv("TZ", zone, 1) != 0) {
            __atomic_fetch_add(&r02_failures, 1, __ATOMIC_RELAXED);
            break;
        }
        tzset();
    }
    __atomic_store_n(&r02_done, 1, __ATOMIC_RELEASE);
    return NULL;
}

static void *r02_reader(void *argument) {
    (void)argument;
    struct tm broken;
    while (!__atomic_load_n(&r02_done, __ATOMIC_ACQUIRE)) {
        if (localtime_r(&(time_t){FIXED_INSTANT}, &broken) == NULL) {
            __atomic_fetch_add(&r02_failures, 1, __ATOMIC_RELAXED);
            continue;
        }
        if (!same_snapshot(&broken, &expected_utc) && !same_snapshot(&broken, &expected_est))
            __atomic_fetch_add(&r02_failures, 1, __ATOMIC_RELAXED);
    }
    return NULL;
}

static int r02(void) {
    pthread_t writer;
    pthread_t readers[R02_READERS];
    int index;

    if (setenv("TZ", ZONE_UTC, 1) != 0) {
        fail("r02-setenv-utc");
        return -1;
    }
    tzset();
    if (localtime_r(&(time_t){FIXED_INSTANT}, &expected_utc) == NULL) {
        fail("r02-utc");
        return -1;
    }
    if (setenv("TZ", ZONE_EST, 1) != 0) {
        fail("r02-setenv-est");
        return -1;
    }
    tzset();
    if (localtime_r(&(time_t){FIXED_INSTANT}, &expected_est) == NULL) {
        fail("r02-est");
        return -1;
    }
    if (same_snapshot(&expected_utc, &expected_est)) {
        fail("r02-fixture");
        return -1;
    }

    __atomic_store_n(&r02_done, 0, __ATOMIC_RELEASE);
    __atomic_store_n(&r02_failures, 0, __ATOMIC_RELEASE);
    if (pthread_create(&writer, NULL, r02_writer, NULL) != 0) {
        fail("r02-create-writer");
        return -1;
    }
    for (index = 0; index < R02_READERS; index++) {
        if (pthread_create(&readers[index], NULL, r02_reader, NULL) != 0) {
            fail("r02-create-reader");
            return -1;
        }
    }
    if (pthread_join(writer, NULL) != 0) {
        fail("r02-join-writer");
        return -1;
    }
    for (index = 0; index < R02_READERS; index++) {
        if (pthread_join(readers[index], NULL) != 0) {
            fail("r02-join-reader");
            return -1;
        }
    }
    if (__atomic_load_n(&r02_failures, __ATOMIC_ACQUIRE) != 0) {
        fail("r02-snapshot");
        return -1;
    }
    return 0;
}

int main(void) {
    write_text("tz-cache: start\n");

    if (r01() != 0)
        return 1;
    write_text("tz-cache: r01 threads=");
    write_number(R01_THREADS);
    write_text("\n");

    if (r02() != 0)
        return 1;
    write_text("tz-cache: r02 readers=");
    write_number(R02_READERS);
    write_text(" flips=");
    write_number(R02_FLIPS);
    write_text("\n");

    write_text("tz-cache: ok\n");
    return 0;
}
