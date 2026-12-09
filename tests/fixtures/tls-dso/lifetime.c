/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S939 dynamic TLS lifetime: every thread takes the general-dynamic TLS path of the same
 * shared object, then exits and is joined. A cold slot used to keep its block and DTV for the
 * process lifetime, so the bounded address-space limit turns that retained memory into a
 * deterministic failure well before the fixed count of threads.
 */

#define RL_CASE "tls-dso-lifetime"
#include "rl_test.h"

#include <dlfcn.h>
#include <pthread.h>
#include <sys/resource.h>

#define THREAD_COUNT 900
#define THREAD_STACK (128 * 1024)
#define ADDRESS_LIMIT (128 * 1024 * 1024)

static long *(*dso_tls_address)(void);
static int worker_failures;

static void report_count(int value)
{
    const char *prefix = "tls-dso-lifetime: created ";
    char text[64];
    char digits[12];
    int length = 0;
    int position = 0;

    while (*prefix != '\0' && position < (int)sizeof(text) - 1) {
        text[position++] = *prefix++;
    }
    if (value == 0) {
        digits[length++] = '0';
    }
    while (value > 0 && length < (int)sizeof(digits)) {
        digits[length++] = (char)('0' + value % 10);
        value /= 10;
    }
    while (length > 0 && position < (int)sizeof(text) - 1) {
        text[position++] = digits[--length];
    }
    text[position] = '\0';
    rl_out(text);
}

static void *worker(void *argument)
{
    long *address = dso_tls_address();
    long expected = (long)(unsigned long)argument;

    if (address == 0) {
        return (void *)1;
    }
    if (*address != 0x1122334455667788L) {
        return (void *)1;
    }
    *address = expected;
    if (*address != expected) {
        return (void *)1;
    }
    return 0;
}

int main(void)
{
    struct rlimit limit = { ADDRESS_LIMIT, ADDRESS_LIMIT };
    pthread_attr_t attr;
    void *handle;
    int created = 0;
    int index;

    rl_out("tls-dso-lifetime: start");
    handle = dlopen("libplug.so", RTLD_NOW);
    RL_CHECK("dlopen", handle != NULL);
    if (handle == NULL) {
        return rl_finish();
    }
    dso_tls_address = (long *(*)(void))dlsym(handle, "dso_tls_address");
    RL_CHECK("dlsym", dso_tls_address != NULL);
    RL_CHECK("rlimit", setrlimit(RLIMIT_AS, &limit) == 0);
    RL_CHECK("attr", pthread_attr_init(&attr) == 0);
    RL_CHECK("stack", pthread_attr_setstacksize(&attr, THREAD_STACK) == 0);

    for (index = 0; index < THREAD_COUNT; index++) {
        pthread_t thread;
        void *result = (void *)1;
        if (pthread_create(&thread, &attr, worker, (void *)(unsigned long)(index + 1)) != 0) {
            break;
        }
        if (pthread_join(thread, &result) != 0 || result != 0) {
            worker_failures++;
            break;
        }
        created++;
    }
    report_count(created);
    RL_CHECK("threads", created == THREAD_COUNT && worker_failures == 0);
    (void)pthread_attr_destroy(&attr);
    RL_CHECK("dlclose", dlclose(handle) == 0);
    rl_out("tls-dso-lifetime: done");
    return rl_finish();
}
