/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S983 LC-13: POSIX_SPAWN_SETPGROUP must place the child in the requested group and
 * POSIX_SPAWN_RESETIDS must be accepted; a negative group is EINVAL and the still-unsupported
 * session control stays EOPNOTSUPP. The child is the existing C73 libc-child probe.
 */

#define RL_CASE "spawn-attrs"
#include "rl_test.h"

#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>

static char *const child_argv[] = { "libc-child", "a", "b c", NULL };
static char *const sync_env[] = { "RL=1", "RL_EXIT=0", "RL_SYNC=1", "RL_QUIET=1", NULL };
static char *const quiet_env[] = { "RL=1", "RL_EXIT=0", "RL_QUIET=1", NULL };

static int wait_child(pid_t pid)
{
    int status = 0;

    if (waitpid(pid, &status, 0) != pid) {
        return -1;
    }
    return WIFEXITED(status) ? WEXITSTATUS(status) : -1;
}

static void release_child(void)
{
    int fd = open("/tmp/rl-spawn-go", O_CREAT | O_WRONLY, 0644);

    if (fd >= 0) {
        (void)close(fd);
    }
}

static int spawn_attribute_case(int flags, int pgroup, char *const env[])
{
    posix_spawnattr_t attr;
    posix_spawn_file_actions_t actions;
    pid_t pid = -1;
    int result;

    if (posix_spawnattr_init(&attr) != 0) {
        return -1;
    }
    if (posix_spawn_file_actions_init(&actions) != 0) {
        (void)posix_spawnattr_destroy(&attr);
        return -1;
    }
    result = (flags & POSIX_SPAWN_SETPGROUP) ? posix_spawnattr_setpgroup(&attr, pgroup) : 0;
    if (result != 0) {
        (void)posix_spawn_file_actions_destroy(&actions);
        (void)posix_spawnattr_destroy(&attr);
        return -result;
    }
    if (posix_spawnattr_setflags(&attr, flags) != 0) {
        (void)posix_spawn_file_actions_destroy(&actions);
        (void)posix_spawnattr_destroy(&attr);
        return -1;
    }
    result = posix_spawn(&pid, "/usr/libexec/libc-child", &actions, &attr, child_argv, env);
    (void)posix_spawn_file_actions_destroy(&actions);
    (void)posix_spawnattr_destroy(&attr);
    return result == 0 ? pid : -result;
}

int main(void)
{
    int result;
    pid_t pid;

    rl_out("spawn-attrs: start");

    pid = spawn_attribute_case(POSIX_SPAWN_SETPGROUP, 0, sync_env);
    RL_CHECK("spawn pgroup", pid > 0);
    if (pid > 0) {
        release_child();
        RL_CHECK("pgroup applied", getpgid(pid) == pid);
        RL_CHECK("pgroup wait", wait_child(pid) == 0);
    }

    result = spawn_attribute_case(POSIX_SPAWN_RESETIDS, -1, quiet_env);
    RL_CHECK("spawn resetids", result > 0);
    if (result > 0) {
        RL_CHECK("resetids wait", wait_child(result) == 0);
    }

    result = spawn_attribute_case(POSIX_SPAWN_SETPGROUP, -1, quiet_env);
    RL_CHECK("negative pgroup", result == -EINVAL);

    result = spawn_attribute_case(POSIX_SPAWN_SETSID, -1, quiet_env);
    RL_CHECK("setsid unsupported", result == -EOPNOTSUPP);

    (void)unlink("/tmp/rl-spawn-go");
    rl_out("spawn-attrs: done");
    return rl_finish();
}
