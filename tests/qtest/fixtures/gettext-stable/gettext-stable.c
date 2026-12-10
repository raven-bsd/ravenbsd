/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S1017 LC-47: the exported gettext result must survive other ordinary lookups and concurrent
 * callers. The case runs in the C locale, where every lookup is a fallback, and keeps the first
 * pointer while a second thread translates a different message. Before the fix every result was
 * copied into one process buffer, so the second lookup replaced the first text.
 */

#include <libintl.h>
#include <pthread.h>
#include <stddef.h>
#include <string.h>
#include <unistd.h>

#define FIRST "fallback-first-message-stable-across-ordinary-lookups"
#define SECOND "b"
#define WORKER "second-thread-message"

static pthread_barrier_t translated;
static pthread_barrier_t checked;

static long raven_debug_write(const char *text, size_t length)
{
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

static void emit(const char *text)
{
    size_t length = strlen(text);

    while (length > 0) {
        long written = raven_debug_write(text, length);
        if (written <= 0)
            _exit(1);
        text += (size_t)written;
        length -= (size_t)written;
    }
}

static void fail(const char *what)
{
    emit("s1017-gettext: fail ");
    emit(what);
    emit("\n");
    _exit(1);
}

static void *worker_thread(void *argument)
{
    (void)argument;
    pthread_barrier_wait(&translated);
    const char *value = gettext(SECOND);
    if (value == NULL || strcmp(value, SECOND) != 0)
        fail("worker translation");
    pthread_barrier_wait(&checked);
    for (int round = 0; round < 500; round++) {
        value = gettext(SECOND);
        if (value == NULL || strcmp(value, SECOND) != 0)
            fail("worker concurrent lookup");
    }
    return NULL;
}

int main(void)
{
    pthread_t worker;

    emit("s1017-gettext: start\n");
    if (pthread_barrier_init(&translated, NULL, 2) != 0 ||
        pthread_barrier_init(&checked, NULL, 2) != 0 ||
        pthread_create(&worker, NULL, worker_thread, NULL) != 0)
        fail("thread start");

    const char *first = gettext(FIRST);
    if (first == NULL || strcmp(first, FIRST) != 0)
        fail("fallback translation");
    pthread_barrier_wait(&translated);
    pthread_barrier_wait(&checked);
    if (strcmp(first, FIRST) != 0)
        fail("fallback lifetime across another thread");
    if (first[strlen(FIRST)] != '\0')
        fail("fallback terminator");
    emit("s1017-gettext: fallback lifetime ok\n");

    for (int round = 0; round < 500; round++) {
        const char *value = gettext(FIRST);
        if (value == NULL || strcmp(value, FIRST) != 0)
            fail("fallback concurrent lookup");
    }
    const char *domain = dgettext("s1017", FIRST);
    if (domain == NULL || strcmp(domain, FIRST) != 0)
        fail("domain fallback translation");
    (void)gettext("x");
    if (strcmp(domain, FIRST) != 0)
        fail("domain fallback lifetime");
    emit("s1017-gettext: domain fallback lifetime ok\n");

    if (pthread_join(worker, NULL) != 0)
        fail("thread join");
    if (strcmp(first, FIRST) != 0)
        fail("fallback lifetime across concurrent lookups");
    emit("s1017-gettext: concurrent ok\n");
    emit("s1017-gettext: ok\n");
    return 0;
}
