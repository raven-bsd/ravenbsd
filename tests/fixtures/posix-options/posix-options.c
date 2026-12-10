/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S943 POSIX option truth: the standards/profile matrix is queried through the macros,
 * `sysconf` and the actual API. Every positive option must have a live target path; every
 * negative option must report its documented error (ENOSYS, ENOTSUP, EAFNOSUPPORT,
 * ESOCKTNOSUPPORT) instead of a fabricated success.
 */

#define RL_CASE "posix-options"
#include "rl_test.h"

#include <aio.h>
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <pthread.h>
#include <regex.h>
#include <sched.h>
#include <semaphore.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

#define PAGE 4096

static void add_ms(struct timespec *value, long milliseconds)
{
    value->tv_nsec += milliseconds * 1000000L;
    while (value->tv_nsec >= 1000000000L) {
        value->tv_nsec -= 1000000000L;
        value->tv_sec += 1;
    }
}

static void *thread_main(void *argument)
{
    (void)argument;
    return NULL;
}

/* --- option value rows: the macro, sysconf and the runtime agree ------------------------- */

static void check_unsupported(const char *name, long macro_value, int sc_name)
{
    char row[RL_LINE_MAX];
    char *cursor = row;
    long answer;

    answer = sysconf(sc_name);
    rl_copy(row, RL_CASE);
    cursor = row + rl_strlen(row);
    rl_append(&cursor, ": ");
    rl_append(&cursor, name);
    rl_append(&cursor, ": macro=");
    rl_append_uint(&cursor, macro_value);
    rl_append(&cursor, " sysconf=");
    rl_append_uint(&cursor, answer);
    rl_out(row);
    RL_CHECK(name, macro_value == -1 && answer == -1);
}

static void check_supported(const char *name, long macro_value, int sc_name)
{
    char row[RL_LINE_MAX];
    char *cursor = row;
    long answer;

    answer = sysconf(sc_name);
    rl_copy(row, RL_CASE);
    cursor = row + rl_strlen(row);
    rl_append(&cursor, ": ");
    rl_append(&cursor, name);
    rl_append(&cursor, ": macro=");
    rl_append_uint(&cursor, macro_value);
    rl_append(&cursor, " sysconf=");
    rl_append_uint(&cursor, answer);
    rl_out(row);
    RL_CHECK(name, macro_value > 0 && answer == macro_value);
}

static void value_rows(void)
{
    check_unsupported("asynchronous-io", _POSIX_ASYNCHRONOUS_IO, _SC_ASYNCHRONOUS_IO);
    check_unsupported("message-passing", _POSIX_MESSAGE_PASSING, _SC_MESSAGE_PASSING);
    check_unsupported("semaphores", _POSIX_SEMAPHORES, _SC_SEMAPHORES);
    check_unsupported("thread-process-shared", _POSIX_THREAD_PROCESS_SHARED,
                      _SC_THREAD_PROCESS_SHARED);
    check_unsupported("thread-priority-scheduling", _POSIX_THREAD_PRIORITY_SCHEDULING,
                      _SC_THREAD_PRIORITY_SCHEDULING);
    check_unsupported("thread-cputime", _POSIX_THREAD_CPUTIME, _SC_THREAD_CPUTIME);
    check_unsupported("ipv6", _POSIX_IPV6, _SC_IPV6);
    check_unsupported("raw-sockets", _POSIX_RAW_SOCKETS, _SC_RAW_SOCKETS);
    check_unsupported("realtime-signals", _POSIX_REALTIME_SIGNALS, _SC_REALTIME_SIGNALS);
    check_unsupported("xopen-enhanced-i18n", _XOPEN_ENH_I18N, _SC_XOPEN_ENH_I18N);

    check_supported("threads", _POSIX_THREADS, _SC_THREADS);
    check_supported("thread-safe-functions", _POSIX_THREAD_SAFE_FUNCTIONS,
                    _SC_THREAD_SAFE_FUNCTIONS);
    check_supported("thread-attr-stackaddr", _POSIX_THREAD_ATTR_STACKADDR,
                    _SC_THREAD_ATTR_STACKADDR);
    check_supported("thread-attr-stacksize", _POSIX_THREAD_ATTR_STACKSIZE,
                    _SC_THREAD_ATTR_STACKSIZE);
    check_supported("timers", _POSIX_TIMERS, _SC_TIMERS);
    check_supported("timeouts", _POSIX_TIMEOUTS, _SC_TIMEOUTS);
    check_supported("monotonic-clock", _POSIX_MONOTONIC_CLOCK, _SC_MONOTONIC_CLOCK);
    check_supported("cputime", _POSIX_CPUTIME, _SC_CPUTIME);
    check_supported("clock-selection", _POSIX_CLOCK_SELECTION, _SC_CLOCK_SELECTION);
    check_supported("barriers", _POSIX_BARRIERS, _SC_BARRIERS);
    check_supported("spin-locks", _POSIX_SPIN_LOCKS, _SC_SPIN_LOCKS);
    check_supported("reader-writer-locks", _POSIX_READER_WRITER_LOCKS,
                    _SC_READER_WRITER_LOCKS);
    check_supported("advisory-info", _POSIX_ADVISORY_INFO, _SC_ADVISORY_INFO);
    check_supported("fsync", _POSIX_FSYNC, _SC_FSYNC);
    check_supported("mapped-files", _POSIX_MAPPED_FILES, _SC_MAPPED_FILES);
    check_unsupported("memlock", _POSIX_MEMLOCK, _SC_MEMLOCK);
    check_unsupported("memlock-range", _POSIX_MEMLOCK_RANGE, _SC_MEMLOCK_RANGE);
    check_supported("memory-protection", _POSIX_MEMORY_PROTECTION, _SC_MEMORY_PROTECTION);
    check_supported("shared-memory-objects", _POSIX_SHARED_MEMORY_OBJECTS,
                    _SC_SHARED_MEMORY_OBJECTS);
    check_supported("spawn", _POSIX_SPAWN, _SC_SPAWN);
    check_supported("regexp", _POSIX_REGEXP, _SC_REGEXP);
    check_supported("shell", _POSIX_SHELL, _SC_SHELL);
    check_supported("job-control", _POSIX_JOB_CONTROL, _SC_JOB_CONTROL);
    check_supported("saved-ids", _POSIX_SAVED_IDS, _SC_SAVED_IDS);

    RL_CHECK("version", _POSIX_VERSION == 202405L && sysconf(_SC_VERSION) == 202405L);
    RL_CHECK("xopen-version", _XOPEN_VERSION == 700 && sysconf(_SC_XOPEN_VERSION) == 700);
    RL_CHECK("xopen-unix", _XOPEN_UNIX == -1 && sysconf(_SC_XOPEN_UNIX) == -1);
    RL_CHECK("chown-restricted", _POSIX_CHOWN_RESTRICTED == 1);
    RL_CHECK("no-trunc", _POSIX_NO_TRUNC == 1);
    RL_CHECK("vdisable", _POSIX_VDISABLE == 0xff);
    RL_CHECK("c-bind", _POSIX2_C_BIND == 202405L && sysconf(_SC_2_C_BIND) == 202405L);
    RL_CHECK("lp64-off64", _POSIX_V6_LP64_OFF64 == 1 && _POSIX_V7_LP64_OFF64 == 1 &&
                               sysconf(_SC_V6_LP64_OFF64) == 1 &&
                               sysconf(_SC_V7_LP64_OFF64) == 1);
    RL_CHECK("unsupported-limits", sysconf(_SC_AIO_MAX) == -1 &&
                                       sysconf(_SC_AIO_LISTIO_MAX) == -1 &&
                                       sysconf(_SC_MQ_OPEN_MAX) == -1 &&
                                       sysconf(_SC_MQ_PRIO_MAX) == -1 &&
                                       sysconf(_SC_SEM_NSEMS_MAX) == -1 &&
                                       sysconf(_SC_SEM_VALUE_MAX) == -1 &&
                                       sysconf(_SC_RTSIG_MAX) == -1 &&
                                       sysconf(_SC_SIGQUEUE_MAX) == -1 &&
                                       sysconf(_SC_XOPEN_REALTIME) == -1 &&
                                       sysconf(_SC_XOPEN_REALTIME_THREADS) == -1);
}

/* --- negative rows: the documented error, never a fabricated success -------------------- */

static void negative_apis(void)
{
    struct aiocb request;
    struct timespec stamp;
    pthread_attr_t attributes;
    int result;

    memset(&request, 0, sizeof(request));
    errno = 0;
    result = aio_read(&request);
    RL_CHECK("aio-read-enosys", result == -1 && errno == ENOSYS);

    errno = 0;
    result = mq_open("/s943", O_CREAT | O_RDWR, 0600, NULL);
    RL_CHECK("mq-open-enosys", result == -1 && errno == ENOSYS);

    errno = 0;
    RL_CHECK("sem-open-enosys", sem_open("/s943", O_CREAT, 0600, 1) == SEM_FAILED &&
                                    errno == ENOSYS);

    pthread_mutexattr_t mutex_attr;
    RL_CHECK("mutex-pshared-enotsup",
             pthread_mutexattr_init(&mutex_attr) == 0 &&
                 pthread_mutexattr_setpshared(&mutex_attr, PTHREAD_PROCESS_SHARED) == ENOTSUP);
    pthread_condattr_t cond_attr;
    RL_CHECK("cond-pshared-enotsup",
             pthread_condattr_init(&cond_attr) == 0 &&
                 pthread_condattr_setpshared(&cond_attr, PTHREAD_PROCESS_SHARED) == ENOTSUP);
    pthread_rwlockattr_t rwlock_attr;
    RL_CHECK("rwlock-pshared-enotsup",
             pthread_rwlockattr_init(&rwlock_attr) == 0 &&
                 pthread_rwlockattr_setpshared(&rwlock_attr, PTHREAD_PROCESS_SHARED) ==
                     ENOTSUP);
    pthread_barrierattr_t barrier_attr;
    RL_CHECK("barrier-pshared-enotsup",
             pthread_barrierattr_init(&barrier_attr) == 0 &&
                 pthread_barrierattr_setpshared(&barrier_attr, PTHREAD_PROCESS_SHARED) ==
                     ENOTSUP);

    struct sched_param parameter;
    memset(&parameter, 0, sizeof(parameter));
    parameter.sched_priority = 1;
    errno = 0;
    result = pthread_setschedparam(pthread_self(), SCHED_OTHER, &parameter);
    RL_CHECK("priority-enotsup", result == ENOTSUP);
    RL_CHECK("priority-attr-enotsup",
             pthread_attr_init(&attributes) == 0 &&
                 pthread_attr_setschedpolicy(&attributes, SCHED_FIFO) == ENOTSUP);

    errno = 0;
    memset(&stamp, 0, sizeof(stamp));
    result = clock_gettime(CLOCK_THREAD_CPUTIME_ID, &stamp);
    RL_CHECK("thread-cputime-enotsup", result == -1 && errno == ENOTSUP);

    errno = 0;
    result = socket(AF_INET6, SOCK_STREAM, 0);
    RL_CHECK("ipv6-eafnosupport", result == -1 && errno == EAFNOSUPPORT);

    errno = 0;
    result = socket(AF_INET, SOCK_RAW, 0);
    RL_CHECK("raw-sockets-esocktnosupport", result == -1 && errno == ESOCKTNOSUPPORT);
}

/* --- positive rows: each option's target path works end to end --------------------------- */

static void timer_row(void)
{
    struct sigevent event;
    timer_t timer;
    int created;
    int deleted;

    memset(&event, 0, sizeof(event));
    event.sigev_notify = SIGEV_NONE;
    created = timer_create(CLOCK_MONOTONIC, &event, &timer);
    deleted = created == 0 ? timer_delete(timer) : -1;
    RL_CHECK("timers-create-delete", created == 0 && deleted == 0);
}

static void lock_rows(void)
{
    pthread_barrier_t barrier;
    int ready;

    ready = pthread_barrier_init(&barrier, NULL, 1) == 0;
    RL_CHECK("barriers-wait",
             ready && pthread_barrier_wait(&barrier) == PTHREAD_BARRIER_SERIAL_THREAD);
    if (ready) {
        (void)pthread_barrier_destroy(&barrier);
    }

    pthread_spinlock_t spin;
    ready = pthread_spin_init(&spin, PTHREAD_PROCESS_PRIVATE) == 0;
    int locked = ready && pthread_spin_lock(&spin) == 0;
    int unlocked = locked && pthread_spin_unlock(&spin) == 0;
    if (ready) {
        (void)pthread_spin_destroy(&spin);
    }
    RL_CHECK("spin-locks-use", locked && unlocked);

    pthread_rwlock_t rwlock;
    ready = pthread_rwlock_init(&rwlock, NULL) == 0;
    int read_locked = ready && pthread_rwlock_rdlock(&rwlock) == 0;
    int read_unlocked = read_locked && pthread_rwlock_unlock(&rwlock) == 0;
    int write_locked = read_unlocked && pthread_rwlock_wrlock(&rwlock) == 0;
    int write_unlocked = write_locked && pthread_rwlock_unlock(&rwlock) == 0;
    if (ready) {
        (void)pthread_rwlock_destroy(&rwlock);
    }
    RL_CHECK("reader-writer-locks-use", read_unlocked && write_unlocked);
}

static void thread_rows(void)
{
    pthread_t thread;
    int created = pthread_create(&thread, NULL, thread_main, NULL) == 0;
    int joined = created && pthread_join(thread, NULL) == 0;
    RL_CHECK("threads-create-join", joined);

    pthread_attr_t attributes;
    size_t size = 0;
    int sized = pthread_attr_init(&attributes) == 0 &&
                pthread_attr_setstacksize(&attributes, 128 * 1024) == 0 &&
                pthread_attr_getstacksize(&attributes, &size) == 0 && size == 128 * 1024;
    static unsigned char storage[128 * 1024] __attribute__((aligned(PAGE)));
    void *address = NULL;
    int addressed = sized && pthread_attr_setstack(&attributes, storage, sizeof(storage)) == 0 &&
                    pthread_attr_getstack(&attributes, &address, &size) == 0 &&
                    address == storage;
    (void)pthread_attr_destroy(&attributes);
    RL_CHECK("thread-attr-stack", sized && addressed);
}

static void clock_rows(void)
{
    struct timespec stamp;

    RL_CHECK("monotonic-clock-get", clock_gettime(CLOCK_MONOTONIC, &stamp) == 0);

    memset(&stamp, 0, sizeof(stamp));
    RL_CHECK("cputime-process", clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &stamp) == 0);

    int have_stamp = clock_gettime(CLOCK_MONOTONIC, &stamp) == 0;
    add_ms(&stamp, 1);
    RL_CHECK("clock-selection-absolute",
             have_stamp && clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &stamp, NULL) == 0);

    sem_t semaphore;
    int started = sem_init(&semaphore, 0, 0) == 0;
    struct timespec deadline;
    int have_deadline = clock_gettime(CLOCK_MONOTONIC, &deadline) == 0;
    add_ms(&deadline, 5);
    errno = 0;
    int waited = started && have_deadline ? sem_clockwait(&semaphore, CLOCK_MONOTONIC, &deadline)
                                          : -1;
    int timed_out = waited == -1 && errno == ETIMEDOUT;
    if (started) {
        (void)sem_destroy(&semaphore);
    }
    RL_CHECK("timeouts-sem-clockwait", timed_out);
}

static void memory_rows(void)
{
    void *region = mmap(NULL, PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int mapped = region != MAP_FAILED;
    if (mapped) {
        ((volatile unsigned char *)region)[0] = 0x5a;
    }
    errno = 0;
    int locked = mapped && mlock(region, PAGE) == -1 && errno == ENOTSUP;
    errno = 0;
    int unlocked = mapped && munlock(region, PAGE) == -1 && errno == ENOTSUP;
    int protected = mapped && mprotect(region, PAGE, PROT_READ) == 0;
    int released = mapped && munmap(region, PAGE) == 0;
    RL_CHECK("mapped-files-use", mapped && released);
    RL_CHECK("memlock-use-unsupported", locked && unlocked);
    RL_CHECK("memory-protection-use", protected);
}

static void regexp_row(void)
{
    regex_t expression;
    int compiled = regcomp(&expression, "^s943$", REG_EXTENDED) == 0;
    int matched = compiled && regexec(&expression, "s943", 0, NULL, 0) == 0;
    if (compiled) {
        regfree(&expression);
    }
    RL_CHECK("regexp-use", matched);
}

static void saved_ids_row(void)
{
    uid_t real = 0;
    uid_t effective = 0;
    uid_t saved = 0;
    int read = getresuid(&real, &effective, &saved) == 0;
    int restored = read && setresuid(real, effective, saved) == 0;
    RL_CHECK("saved-ids-round-trip", restored);
}

int main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IONBF, 0);

    if (argc > 1 && strcmp(argv[1], "--child") == 0) {
        return 0;
    }

    value_rows();
    negative_apis();
    timer_row();
    lock_rows();
    thread_rows();
    clock_rows();
    memory_rows();
    regexp_row();
    saved_ids_row();
    return rl_finish();
}
