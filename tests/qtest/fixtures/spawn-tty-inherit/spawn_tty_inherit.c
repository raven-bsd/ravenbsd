/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * S952: spawn a child while descriptors 0, 1 and 2 are all the console tty. The parent
 * leaves every standard descriptor untouched, so the child's launch fdmap carries three
 * tty entries. Red: the kernel double-faults before the child prints. Green: the child
 * starts, reports that all three inherited descriptors are ttys and exits 0.
 */

#define RL_CASE "spawn-tty-inherit"
#include "rl_test.h"

#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

static char *const child_argv[] = { "libc-child", NULL };
static char *const child_env[] = { "STI_CASE=three-tty", NULL };

static int spawn_three_tty(void)
{
    pid_t pid = -1;
    int status = 0;
    int result;

    result = posix_spawn(&pid, "/usr/libexec/libc-child", NULL, NULL, child_argv, child_env);
    if (result != 0) {
        return 0;
    }
    if (waitpid(pid, &status, 0) != pid) {
        return 0;
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

int main(void)
{
    rl_out("spawn-tty-inherit: start");
    RL_CHECK("stdin is a tty", isatty(0) == 1);
    RL_CHECK("stdout is a tty", isatty(1) == 1);
    RL_CHECK("stderr is a tty", isatty(2) == 1);
    RL_CHECK("three tty child", spawn_three_tty());
    return rl_finish();
}
