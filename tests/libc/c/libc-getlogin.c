/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-LIBC-REAL-BACKENDS: the per-session login name.
 *
 * Proves the donor contract: getlogin is empty before setlogin, setlogin is
 * root-only and MAXLOGNAME bounded, getlogin_r enforces ERANGE, fork inherits
 * the name, a new setsid session starts empty and is isolated from the parent,
 * and clearing the name makes getlogin return NULL. */

#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int fail(const char *what, int value) {
    printf("libc-getlogin: fail %s=%d errno=%d\n", what, value, errno);
    return 1;
}

int main(void) {
    char buffer[32];
    printf("libc-getlogin: start\n");

    if (getlogin_r(buffer, sizeof buffer) != 0)
        return fail("initial", errno);
    if (buffer[0] != '\0')
        return fail("initial-nonempty", buffer[0]);

    if (setlogin("alpha") != 0)
        return fail("setlogin", errno);
    const char *name = getlogin();
    if (name == NULL || strcmp(name, "alpha") != 0)
        return fail("getlogin", name == NULL ? 0 : 1);
    if (getlogin_r(buffer, sizeof buffer) != 0 || strcmp(buffer, "alpha") != 0)
        return fail("getlogin_r", 0);
    if (getlogin_r(buffer, 5) != ERANGE)
        return fail("erange", 0);

    char too_long[18];
    memset(too_long, 'x', 17);
    too_long[17] = '\0';
    errno = 0;
    if (setlogin(too_long) != -1 || errno != EINVAL)
        return fail("einval", errno);

    int channel[2];
    if (pipe(channel) != 0)
        return fail("pipe", errno);
    pid_t pid = fork();
    if (pid < 0)
        return fail("fork", errno);
    if (pid == 0) {
        close(channel[0]);
        char child[32];
        if (getlogin_r(child, sizeof child) != 0 || strcmp(child, "alpha") != 0)
            _exit(10);
        printf("libc-getlogin: fork inheritance ok\n");
        if (setsid() < 0)
            _exit(11);
        if (getlogin_r(child, sizeof child) != 0 || child[0] != '\0')
            _exit(12);
        printf("libc-getlogin: new session empty ok\n");
        if (setlogin("beta") != 0)
            _exit(13);
        if (getlogin_r(child, sizeof child) != 0 || strcmp(child, "beta") != 0)
            _exit(14);
        char mark = 'B';
        (void)write(channel[1], &mark, 1);
        fflush(stdout);
        _exit(0);
    }

    close(channel[1]);
    int status = 0;
    if (waitpid(pid, &status, 0) != pid)
        return fail("waitpid", errno);
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0)
        return fail("child", status);
    char mark = 0;
    if (read(channel[0], &mark, 1) != 1 || mark != 'B')
        return fail("child-mark", mark);
    close(channel[0]);
    if (getlogin_r(buffer, sizeof buffer) != 0 || strcmp(buffer, "alpha") != 0)
        return fail("parent-isolation", 0);
    printf("libc-getlogin: parent session isolated ok\n");

    /* NetBSD keeps s_login until the session loses its last process: the leader
     * may exit while a child still holds the sid, and the name must survive. */
    int report[2];
    if (pipe(report) != 0)
        return fail("leader-pipe", errno);
    pid_t leader = fork();
    if (leader < 0)
        return fail("leader-fork", errno);
    if (leader == 0) {
        close(report[0]);
        if (setsid() < 0)
            _exit(20);
        if (setlogin("leader") != 0)
            _exit(21);
        pid_t child = fork();
        if (child < 0)
            _exit(22);
        if (child == 0) {
            sleep(1);
            char name[32];
            if (getlogin_r(name, sizeof name) != 0 || strcmp(name, "leader") != 0)
                _exit(23);
            char mark = 'L';
            (void)write(report[1], &mark, 1);
            _exit(0);
        }
        _exit(0);
    }
    close(report[1]);
    int leader_status = 0;
    if (waitpid(leader, &leader_status, 0) != leader)
        return fail("leader-wait", errno);
    char survive = 0;
    if (read(report[0], &survive, 1) != 1 || survive != 'L')
        return fail("leader-survive", survive);
    close(report[0]);
    printf("libc-getlogin: leader exit survival ok\n");

    if (setlogin("") != 0)
        return fail("clear", errno);
    if (getlogin() != NULL)
        return fail("empty-not-null", 0);
    printf("libc-getlogin: empty is null ok\n");
    printf("libc-getlogin: done\n");
    return 0;
}
