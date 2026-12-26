/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S940: posix_spawn file actions and attributes on the native launch boundary. The parent
 * applies OPEN/DUP2/CLOSE in order, carries the signal state to the child, snapshots a high
 * descriptor outside the old 1,024-slot window, rolls back a failed action list and rejects an
 * attribute the launch boundary cannot apply.
 */

#define RL_CASE "spawn-actions"
#include "rl_test.h"

#include <spawn.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static char *const child_argv[] = { "libc-child", NULL };

static int run_case(const char *name, const char *mask_signal, const char *ignore_signal,
                    posix_spawn_file_actions_t *actions, posix_spawnattr_t *attr)
{
    char case_env[64];
    char mask_env[32];
    char ignore_env[32];
    char *env[] = { case_env, mask_env, ignore_env, NULL };
    pid_t pid = -1;
    int status = 0;
    int result;

    (void)snprintf(case_env, sizeof(case_env), "SA_CASE=%s", name);
    (void)snprintf(mask_env, sizeof(mask_env), "SA_MASK_SIG=%s",
                   mask_signal == NULL ? "0" : mask_signal);
    (void)snprintf(ignore_env, sizeof(ignore_env), "SA_IGNORE_SIG=%s",
                   ignore_signal == NULL ? "0" : ignore_signal);

    result = posix_spawn(&pid, "/usr/libexec/libc-child", actions, attr, child_argv, env);
    if (result != 0) {
        return result;
    }
    if (waitpid(pid, &status, 0) != pid) {
        return -1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static int spawn_case(const char *name, const char *mask_signal, const char *ignore_signal,
                      posix_spawn_file_actions_t *actions, posix_spawnattr_t *attr)
{
    return run_case(name, mask_signal, ignore_signal, actions, attr) == 0;
}

static int test_addopen(void)
{
    posix_spawn_file_actions_t actions;
    int result;

    if (posix_spawn_file_actions_init(&actions) != 0) {
        return 0;
    }
    result = posix_spawn_file_actions_addopen(&actions, 5, "/etc/libc-test.txt", O_RDONLY, 0);
    if (result == 0) {
        result = spawn_case("addopen", NULL, NULL, &actions, NULL);
    }
    (void)posix_spawn_file_actions_destroy(&actions);
    return result;
}

static int test_ordered_actions(void)
{
    posix_spawn_file_actions_t actions;
    int result;

    if (posix_spawn_file_actions_init(&actions) != 0) {
        return 0;
    }
    result = posix_spawn_file_actions_addopen(&actions, 6, "/etc/libc-test.txt", O_RDONLY, 0);
    if (result == 0) {
        result = posix_spawn_file_actions_adddup2(&actions, 6, 7);
    }
    if (result == 0) {
        result = posix_spawn_file_actions_addclose(&actions, 6);
    }
    if (result == 0) {
        result = spawn_case("ordered", NULL, NULL, &actions, NULL);
    }
    (void)posix_spawn_file_actions_destroy(&actions);
    return result;
}

static int test_attributes(void)
{
    posix_spawnattr_t attr;
    sigset_t set;
    int result;

    if (signal(SIGPIPE, SIG_IGN) == SIG_ERR) {
        return 0;
    }
    if (posix_spawnattr_init(&attr) != 0) {
        return 0;
    }
    if (sigemptyset(&set) != 0 || sigaddset(&set, SIGUSR2) != 0) {
        (void)posix_spawnattr_destroy(&attr);
        return 0;
    }
    result = posix_spawnattr_setsigmask(&attr, &set);
    if (result == 0) {
        result = posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGMASK);
    }
    if (result == 0) {
        result = spawn_case("attrs", "31", "13", NULL, &attr);
    }
    (void)posix_spawnattr_destroy(&attr);
    return result;
}

static int test_inherited_signals(void)
{
    sigset_t set;

    if (sigemptyset(&set) != 0 || sigaddset(&set, SIGUSR1) != 0) {
        return 0;
    }
    if (sigprocmask(SIG_BLOCK, &set, NULL) != 0) {
        return 0;
    }
    return spawn_case("inherit", "30", "13", NULL, NULL);
}

static int test_many_fds(void)
{
    struct rlimit limit = { 2048, 32768 };
    posix_spawn_file_actions_t actions;
    int source;
    int result = 0;

    if (setrlimit(RLIMIT_NOFILE, &limit) != 0) {
        return 0;
    }
    source = open("/etc/libc-test.txt", O_RDONLY);
    if (source < 0) {
        return 0;
    }
    if (source != 1500 && dup2(source, 1500) != 1500) {
        (void)close(source);
        return 0;
    }
    if (source != 1500) {
        (void)close(source);
    }
    if (posix_spawn_file_actions_init(&actions) == 0) {
        result = spawn_case("many", NULL, NULL, &actions, NULL);
        (void)posix_spawn_file_actions_destroy(&actions);
    }
    (void)close(1500);
    return result;
}

static int test_rollback(void)
{
    posix_spawn_file_actions_t actions;
    char *env[] = { "SA_CASE=rollback", NULL };
    pid_t pid = -1;
    int probe;
    int again;
    int result;
    int ok;

    probe = open("/etc/libc-test.txt", O_RDONLY);
    if (probe < 0) {
        return 0;
    }
    (void)close(probe);

    if (posix_spawn_file_actions_init(&actions) != 0) {
        return 0;
    }
    if (posix_spawn_file_actions_addopen(&actions, 9, "/etc/libc-test.txt", O_RDONLY, 0) != 0) {
        (void)posix_spawn_file_actions_destroy(&actions);
        return 0;
    }
    if (posix_spawn_file_actions_addopen(&actions, 9, "/no/such-spawn-actions-file", O_RDONLY, 0)
        != 0) {
        (void)posix_spawn_file_actions_destroy(&actions);
        return 0;
    }
    result = posix_spawn(&pid, "/usr/libexec/libc-child", &actions, NULL, child_argv, env);
    (void)posix_spawn_file_actions_destroy(&actions);

    again = open("/etc/libc-test.txt", O_RDONLY);
    ok = result == ENOENT && again == probe;
    if (again >= 0) {
        (void)close(again);
    }
    return ok;
}

static int test_unsupported_attribute(void)
{
    posix_spawnattr_t attr;
    char *env[] = { "SA_CASE=unsupported", NULL };
    pid_t pid = -1;
    int result;

    if (posix_spawnattr_init(&attr) != 0) {
        return 0;
    }
    if (posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSID) != 0) {
        (void)posix_spawnattr_destroy(&attr);
        return 0;
    }
    result = posix_spawn(&pid, "/usr/libexec/libc-child", NULL, &attr, child_argv, env);
    (void)posix_spawnattr_destroy(&attr);
    return result == EOPNOTSUPP && pid == -1;
}

static int test_baseline(void)
{
    return spawn_case("baseline", NULL, NULL, NULL, NULL);
}

int main(void)
{
    int nullfd = open("/etc/libc-test.txt", O_RDONLY);

    if (nullfd >= 0) {
        (void)dup2(nullfd, 0);
        (void)dup2(nullfd, 2);
        if (nullfd > 2) {
            (void)close(nullfd);
        }
    }
    rl_out("spawn-actions: start");
    RL_CHECK("baseline", test_baseline());
    RL_CHECK("addopen", test_addopen());
    RL_CHECK("ordered", test_ordered_actions());
    RL_CHECK("attributes", test_attributes());
    RL_CHECK("inherited", test_inherited_signals());
    RL_CHECK("many fds", test_many_fds());
    RL_CHECK("rollback", test_rollback());
    RL_CHECK("unsupported", test_unsupported_attribute());
    rl_out("spawn-actions: done");
    return rl_finish();
}
