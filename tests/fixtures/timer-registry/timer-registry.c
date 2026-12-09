/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S938 timer-registry: the POSIX per-process timer C ABI over ravenlibc.
 *
 * R01/R02: identity, arm, gettime and delete survive a parallel create/arm/delete/gettime load
 * on one process-global registry; a long-lived timer stays valid while other threads churn.
 * R02: a relative arm counts down on the monotonic clock and an absolute arm uses the timer's
 * own clock (CLOCK_MONOTONIC and CLOCK_REALTIME rows).
 * R03: SIGEV_NONE is accepted; every notification mode the libc cannot deliver is rejected
 * with EINVAL instead of reported as working.
 */

#define RL_CASE "timer-registry"
#include "rl_test.h"

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define PARALLEL_THREADS 8
#define PARALLEL_ROUNDS 100
#define REGISTRY_CAPACITY 64

static atomic_int parallel_create_failures;
static atomic_int parallel_set_failures;
static atomic_int parallel_get_failures;
static atomic_int parallel_delete_failures;
static atomic_int parallel_guarded_failures;

static long long ns_of(const struct timespec *value)
{
    return (long long)value->tv_sec * 1000000000LL + (long long)value->tv_nsec;
}

static void add_ns(struct timespec *value, long long extra)
{
    value->tv_nsec += extra;
    while (value->tv_nsec >= 1000000000L) {
        value->tv_nsec -= 1000000000L;
        value->tv_sec += 1;
    }
}

static void nap_ms(long milliseconds)
{
    struct timespec value;

    value.tv_sec = milliseconds / 1000;
    value.tv_nsec = (milliseconds % 1000) * 1000000L;
    (void)nanosleep(&value, NULL);
}

static void none_event(struct sigevent *event)
{
    memset(event, 0, sizeof(*event));
    event->sigev_notify = SIGEV_NONE;
}

static int create_none(clockid_t clock, timer_t *timer)
{
    struct sigevent event;

    none_event(&event);
    return timer_create(clock, &event, timer);
}

static long long remaining_ms(timer_t timer, struct itimerspec *current)
{
    memset(current, 0, sizeof(*current));
    if (timer_gettime(timer, current) != 0) {
        return -1;
    }
    return ns_of(&current->it_value) / 1000000LL;
}

static int spec_is_zero(const struct itimerspec *spec)
{
    return spec->it_value.tv_sec == 0 && spec->it_value.tv_nsec == 0 &&
           spec->it_interval.tv_sec == 0 && spec->it_interval.tv_nsec == 0;
}

struct parallel_arg {
    int index;
};

static timer_t guarded_timer;

static void *parallel_worker(void *argument)
{
    struct parallel_arg *arg = argument;
    int round;

    (void)arg;
    for (round = 0; round < PARALLEL_ROUNDS; round++) {
        struct itimerspec request;
        struct itimerspec current;
        timer_t timer;

        if (create_none(CLOCK_MONOTONIC, &timer) != 0) {
            atomic_fetch_add(&parallel_create_failures, 1);
            continue;
        }
        memset(&request, 0, sizeof(request));
        request.it_value.tv_sec = 60;
        if (timer_settime(timer, 0, &request, NULL) != 0) {
            atomic_fetch_add(&parallel_set_failures, 1);
        }
        if (remaining_ms(timer, &current) <= 0) {
            atomic_fetch_add(&parallel_get_failures, 1);
        }
        if (timer_delete(timer) != 0) {
            atomic_fetch_add(&parallel_delete_failures, 1);
        }
        if (remaining_ms(guarded_timer, &current) <= 0) {
            atomic_fetch_add(&parallel_guarded_failures, 1);
        }
    }
    return NULL;
}

static void check_parallel(void)
{
    struct parallel_arg args[PARALLEL_THREADS];
    pthread_t threads[PARALLEL_THREADS];
    struct itimerspec request;
    struct itimerspec current;
    int index;
    int created = 0;

    atomic_store(&parallel_create_failures, 0);
    atomic_store(&parallel_set_failures, 0);
    atomic_store(&parallel_get_failures, 0);
    atomic_store(&parallel_delete_failures, 0);
    atomic_store(&parallel_guarded_failures, 0);
    if (create_none(CLOCK_MONOTONIC, &guarded_timer) != 0) {
        RL_CHECK("parallel-guarded-create", 0);
        return;
    }
    memset(&request, 0, sizeof(request));
    request.it_value.tv_sec = 60;
    if (timer_settime(guarded_timer, 0, &request, NULL) != 0) {
        RL_CHECK("parallel-guarded-arm", 0);
        (void)timer_delete(guarded_timer);
        return;
    }
    for (index = 0; index < PARALLEL_THREADS; index++) {
        args[index].index = index;
        created += pthread_create(&threads[index], NULL, parallel_worker, &args[index]) == 0;
    }
    RL_CHECK("parallel-start", created == PARALLEL_THREADS);
    for (index = 0; index < created; index++) {
        (void)pthread_join(threads[index], NULL);
    }
    RL_CHECK("parallel-create", atomic_load(&parallel_create_failures) == 0);
    RL_CHECK("parallel-set", atomic_load(&parallel_set_failures) == 0);
    RL_CHECK("parallel-get", atomic_load(&parallel_get_failures) == 0);
    RL_CHECK("parallel-delete", atomic_load(&parallel_delete_failures) == 0);
    RL_CHECK("parallel-guarded-reads",
             atomic_load(&parallel_guarded_failures) == 0);
    RL_CHECK("parallel-guarded-survives",
             remaining_ms(guarded_timer, &current) > 0 &&
                 remaining_ms(guarded_timer, &current) <= 60000);
    RL_CHECK("parallel-guarded-delete", timer_delete(guarded_timer) == 0);
}

static void check_capacity(void)
{
    timer_t timers[REGISTRY_CAPACITY];
    struct sigevent event;
    timer_t overflow;
    int created = 0;
    int index;
    int removed = 0;
    int refused = 0;

    none_event(&event);
    for (index = 0; index < REGISTRY_CAPACITY; index++) {
        if (timer_create(CLOCK_MONOTONIC, &event, &timers[index]) != 0) {
            break;
        }
        created++;
    }
    RL_CHECK("capacity-full", created == REGISTRY_CAPACITY);
    errno = 0;
    refused = timer_create(CLOCK_MONOTONIC, &event, &overflow) == -1 && errno == EAGAIN;
    RL_CHECK("capacity-eagain", refused);
    for (index = 0; index < created; index++) {
        removed += timer_delete(timers[index]) == 0;
    }
    RL_CHECK("capacity-drain", removed == created);
}

int main(void)
{
    struct sigevent event;
    struct itimerspec request;
    struct itimerspec current;
    struct itimerspec old;
    struct timespec target;
    timer_t timer;
    timer_t second;
    long long first_ms;
    int result;

    rl_out("timer-registry: start");

    /* SIGEV_NONE has no delivery requirement; the C ABI initialises sigev_signo to zero. */
    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_NONE;
    errno = 0;
    result = timer_create(CLOCK_MONOTONIC, &event, &timer);
    RL_CHECK("create-none", result == 0 && timer != NULL && errno == 0);
    RL_CHECK("gettime-fresh", remaining_ms(timer, &current) == 0 && spec_is_zero(&current));

    memset(&request, 0, sizeof(request));
    request.it_value.tv_nsec = 500000000L;
    RL_CHECK("arm-relative", timer_settime(timer, 0, &request, NULL) == 0);
    first_ms = remaining_ms(timer, &current);
    RL_CHECK("relative-remaining", first_ms > 400 && first_ms <= 500);
    nap_ms(120);
    RL_CHECK("relative-counts-down",
             remaining_ms(timer, &current) > 0 &&
                 remaining_ms(timer, &current) < first_ms);

    memset(&old, 0xff, sizeof(old));
    memset(&request, 0, sizeof(request));
    RL_CHECK("cancel-old", timer_settime(timer, 0, &request, &old) == 0 &&
                               ns_of(&old.it_value) > 200000000LL &&
                               ns_of(&old.it_value) <= 500000000LL);
    RL_CHECK("cancel-clear", remaining_ms(timer, &current) == 0 && spec_is_zero(&current));

    /* An absolute arm must be measured on the timer's own clock. */
    RL_CHECK("absolute-monotonic-now", clock_gettime(CLOCK_MONOTONIC, &target) == 0);
    add_ns(&target, 500000000LL);
    memset(&request, 0, sizeof(request));
    request.it_value = target;
    RL_CHECK("absolute-monotonic-arm", timer_settime(timer, TIMER_ABSTIME, &request, NULL) == 0);
    first_ms = remaining_ms(timer, &current);
    RL_CHECK("absolute-monotonic-clock", first_ms > 300 && first_ms <= 500);

    RL_CHECK("delete", timer_delete(timer) == 0);
    errno = 0;
    RL_CHECK("gettime-deleted",
             timer_gettime(timer, &current) == -1 && errno == EINVAL);
    errno = 0;
    RL_CHECK("delete-invalid", timer_delete(timer) == -1 && errno == EINVAL);

    /* A realtime timer arms on the realtime clock and runs on the monotonic kernel timer. */
    RL_CHECK("realtime-create", create_none(CLOCK_REALTIME, &second) == 0);
    RL_CHECK("absolute-realtime-now", clock_gettime(CLOCK_REALTIME, &target) == 0);
    add_ns(&target, 400000000LL);
    memset(&request, 0, sizeof(request));
    request.it_value = target;
    RL_CHECK("absolute-realtime-arm",
             timer_settime(second, TIMER_ABSTIME, &request, NULL) == 0);
    first_ms = remaining_ms(second, &current);
    RL_CHECK("absolute-realtime-clock", first_ms > 250 && first_ms <= 400);
    RL_CHECK("realtime-delete", timer_delete(second) == 0);

    /* Notification modes the libc cannot deliver are refused, never reported as working. */
    errno = 0;
    RL_CHECK("reject-null",
             timer_create(CLOCK_MONOTONIC, NULL, &timer) == -1 && errno == EINVAL);

    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = SIGALRM;
    errno = 0;
    RL_CHECK("reject-signal",
             timer_create(CLOCK_MONOTONIC, &event, &timer) == -1 && errno == EINVAL);

    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_THREAD;
    errno = 0;
    RL_CHECK("reject-thread",
             timer_create(CLOCK_MONOTONIC, &event, &timer) == -1 && errno == EINVAL);

    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_THREAD_ID;
    errno = 0;
    RL_CHECK("reject-thread-id",
             timer_create(CLOCK_MONOTONIC, &event, &timer) == -1 && errno == EINVAL);

    memset(&event, 0, sizeof(event));
    event.sigev_notify = 99;
    errno = 0;
    RL_CHECK("reject-bad-notify",
             timer_create(CLOCK_MONOTONIC, &event, &timer) == -1 && errno == EINVAL);

    /* SIGEV_NONE ignores sigev_signo, as the C ABI permits it to be non-zero. */
    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_NONE;
    event.sigev_signo = SIGALRM;
    RL_CHECK("create-none-signo", timer_create(CLOCK_MONOTONIC, &event, &timer) == 0);
    RL_CHECK("create-none-signo-delete", timer_delete(timer) == 0);

    check_parallel();
    check_capacity();

    rl_out("timer-registry: done");
    return rl_finish();
}
