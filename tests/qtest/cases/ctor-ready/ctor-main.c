// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S988 fixture parent. It spawns the dynamic child with a duplicated descriptor and a blocked
// signal, then races two threads through dlopen of a DSO whose constructor is still running.
// Output uses DEBUG_WRITE directly so the transcript does not depend on stdio.

#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stddef.h>
#include <sys/wait.h>
#include <unistd.h>

static pthread_barrier_t race_barrier;
static int race_failures;

#if defined(__x86_64__)
static long debug_write(const char *text, unsigned long length) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(3), "D"(text), "S"(length)
                     : "rcx", "r11", "memory");
    return ret;
}
#elif defined(__aarch64__)
static long debug_write(const char *text, unsigned long length) {
    register long x8 __asm__("x8") = 3;
    register long x0 __asm__("x0") = (long)text;
    register long x1 __asm__("x1") = (long)length;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return x0;
}
#else
#error "unsupported architecture"
#endif

static void emit(const char *text) {
    unsigned long length = 0;
    while (text[length] != '\0') {
        length++;
    }
    (void)debug_write(text, length);
}

static void emit2(const char *prefix, int value) {
    char line[96];
    unsigned long at = 0;
    while (*prefix != '\0') {
        line[at++] = *prefix++;
    }
    char digits[12];
    int count = 0;
    if (value == 0) {
        digits[count++] = '0';
    }
    while (value > 0) {
        digits[count++] = (char)('0' + value % 10);
        value /= 10;
    }
    while (count > 0) {
        line[at++] = digits[--count];
    }
    line[at++] = '\n';
    (void)debug_write(line, at);
}

static int spawn_child(void) {
    int fds[2];
    if (pipe(fds) != 0) {
        return -1;
    }
    if (write(fds[1], "ok", 2) != 2) {
        return -1;
    }
    sigset_t blocked;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGUSR2);

    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attributes;
    if (posix_spawn_file_actions_init(&actions) != 0
        || posix_spawnattr_init(&attributes) != 0
        || posix_spawn_file_actions_adddup2(&actions, fds[0], 7) != 0
        || posix_spawnattr_setsigmask(&attributes, &blocked) != 0
        || posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSIGMASK) != 0) {
        return -1;
    }
    char *argv[] = {(char *)"/tmp/ctor/ctor-child", NULL};
    char *envp[] = {NULL};
    pid_t pid = -1;
    int error = posix_spawn(&pid, "/tmp/ctor/ctor-child", &actions, &attributes, argv, envp);
    (void)posix_spawn_file_actions_destroy(&actions);
    (void)posix_spawnattr_destroy(&attributes);
    if (error != 0 || pid < 0) {
        emit2("ctor-main: spawn error=", error);
        return -1;
    }
    int status = 0;
    if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) {
        emit2("ctor-main: wait status=", status);
        return -1;
    }
    return WEXITSTATUS(status);
}

static void *race_open(void *arg) {
    (void)arg;
    (void)pthread_barrier_wait(&race_barrier);
    void *handle = dlopen("libctorrace.so", RTLD_NOW);
    if (handle == NULL) {
        __atomic_add_fetch(&race_failures, 1, __ATOMIC_RELAXED);
        return NULL;
    }
    int *ready = (int *)dlsym(handle, "race_ready");
    if (ready == NULL || *ready != 1) {
        __atomic_add_fetch(&race_failures, 1, __ATOMIC_RELAXED);
    }
    (void)dlclose(handle);
    return NULL;
}

static int race_dlopen(void) {
    if (pthread_barrier_init(&race_barrier, NULL, 2) != 0) {
        return -1;
    }
    pthread_t worker;
    if (pthread_create(&worker, NULL, race_open, NULL) != 0) {
        return -1;
    }
    (void)race_open(NULL);
    if (pthread_join(worker, NULL) != 0) {
        return -1;
    }
    (void)pthread_barrier_destroy(&race_barrier);
    return race_failures == 0 ? 1 : 0;
}

int main(void) {
    emit("ctor-main: start\n");
    int status = spawn_child();
    emit2("ctor-main: child exit=", status);
    if (status != 0) {
        emit2("ctor-main: startup fail=", status);
        return 1;
    }
    int ready = race_dlopen();
    if (ready != 1) {
        emit("ctor-main: race fail\n");
        return 1;
    }
    emit("ctor-main: race ready=1\n");
    emit("ctor-main: done\n");
    return 0;
}
