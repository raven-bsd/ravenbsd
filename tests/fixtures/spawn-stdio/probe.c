/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-138: the normal posix_spawn stdio contract.
 *
 * The SSH server gives the session shell a non-blocking pipe read end as stdin (OpenSSH
 * `do_exec_no_pty`, `USE_PIPES`). K600-135 makes the exec path carry the descriptor kind and a
 * blocking status; the shell's own `cat > file` still goes through `posix_spawn`, where the
 * parent's open-file description is dropped and the child rebuilt every descriptor as an
 * unknown-kind handle with O_RDWR. `Platform::read` only emulates blocking for a pipe or a
 * live scheme doorbell, so the child aborts the multi-megabyte stream with EAGAIN.
 *
 * The probe reproduces the session shape without sshd:
 *   1. posix_spawn /bin/spawn-stdio-child: the child reports the inherited fdmap version and
 *      the fcntl status of stdin/stdout/stderr (R01 evidence: v1/no event is the defect).
 *   2. posix_spawn /bin/cat with a pipe read end as fd 0 and a file as fd 1, then write 4 MiB
 *      (the exact bytes and size the seed's `exec cat >` row transferred).
 *
 * Both children are started through the same posix_spawn path brush uses.
 */

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define TOTAL (4 * 1024 * 1024)
#define CHUNK 4096
#define OUTPUT "/tmp/spawn-stdio.out"

extern char **environ;

static int passed = 1;

static void fail(const char *what, int error)
{
    printf("spawn-stdio: FAIL %s errno=%d\n", what, error);
    passed = 0;
}

static void diagnostic_child(void)
{
    char *const argv[] = { "spawn-stdio-child", NULL };
    posix_spawn_file_actions_t actions;
    pid_t pid = -1;
    int status = 0;

    if (posix_spawn_file_actions_init(&actions) != 0) {
        fail("diagnostic-actions", errno);
        return;
    }
    int result = posix_spawn(&pid, "/bin/spawn-stdio-child", &actions, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    if (result != 0) {
        fail("diagnostic-spawn", result);
        return;
    }
    if (waitpid(pid, &status, 0) != pid) {
        fail("diagnostic-wait", errno);
        return;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        fail("diagnostic-status", status);
    }
}

static int check_output(unsigned char pattern[CHUNK])
{
    struct stat info;
    if (stat(OUTPUT, &info) != 0) {
        fail("output-stat", errno);
        return 0;
    }
    if (info.st_size != TOTAL) {
        printf("spawn-stdio: output size=%lld expected=%d\n",
               (long long)info.st_size, TOTAL);
        passed = 0;
        return 0;
    }
    int fd = open(OUTPUT, O_RDONLY);
    if (fd < 0) {
        fail("output-open", errno);
        return 0;
    }
    unsigned char buffer[CHUNK];
    ssize_t got = read(fd, buffer, CHUNK);
    close(fd);
    if (got != CHUNK) {
        printf("spawn-stdio: output read=%lld\n", (long long)got);
        passed = 0;
        return 0;
    }
    for (int i = 0; i < CHUNK; i++) {
        if (buffer[i] != pattern[i]) {
            fail("output-content", 0);
            return 0;
        }
    }
    return 1;
}

static void stream_child(void)
{
    int pipeline[2];
    if (pipe(pipeline) != 0) {
        fail("pipe", errno);
        return;
    }
    /* The read end stays blocking in the parent, like the session shell's inherited stdin. */
    if (remove(OUTPUT) != 0 && errno != ENOENT) {
        fail("output-remove", errno);
    }
    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions) != 0) {
        fail("stream-actions", errno);
        close(pipeline[0]);
        close(pipeline[1]);
        return;
    }
    int result = 0;
    result |= posix_spawn_file_actions_adddup2(&actions, pipeline[0], 0);
    result |= posix_spawn_file_actions_addopen(&actions, 1, OUTPUT,
                                               O_WRONLY | O_CREAT | O_TRUNC, 0644);
    result |= posix_spawn_file_actions_addclose(&actions, pipeline[0]);
    result |= posix_spawn_file_actions_addclose(&actions, pipeline[1]);
    if (result != 0) {
        fail("stream-file-actions", result);
        posix_spawn_file_actions_destroy(&actions);
        close(pipeline[0]);
        close(pipeline[1]);
        return;
    }
    char *const argv[] = { "cat", NULL };
    pid_t pid = -1;
    result = posix_spawn(&pid, "/bin/cat", &actions, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    close(pipeline[0]);
    if (result != 0) {
        fail("stream-spawn", result);
        close(pipeline[1]);
        return;
    }

    unsigned char pattern[CHUNK];
    for (int i = 0; i < CHUNK; i++) {
        pattern[i] = (unsigned char)((i * 7 + 3) & 0xff);
    }
    long long sent = 0;
    while (sent < TOTAL) {
        ssize_t written = write(pipeline[1], pattern, CHUNK);
        if (written < 0) {
            if (errno == EINTR) {
                continue;
            }
            /* A red child exits early and the pipe reports EPIPE; stop and report the point. */
            printf("spawn-stdio: write stopped sent=%lld errno=%d\n", sent, errno);
            break;
        }
        sent += written;
    }
    close(pipeline[1]);
    int status = 0;
    if (waitpid(pid, &status, 0) != pid) {
        fail("stream-wait", errno);
        return;
    }
    printf("spawn-stdio: sent=%lld child=%d\n", sent, status);
    if (sent != TOTAL) {
        passed = 0;
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        passed = 0;
    }
    if (check_output(pattern) && sent == TOTAL && WIFEXITED(status) &&
        WEXITSTATUS(status) == 0) {
        printf("SPAWN_STREAM=PASS bytes=%d\n", TOTAL);
    } else {
        printf("SPAWN_STREAM=FAIL sent=%lld\n", sent);
    }
}

int main(void)
{
    /* A red child closes the pipe early; the parent's write must report EPIPE, not die. */
    signal(SIGPIPE, SIG_IGN);

    printf("spawn-stdio: start\n");
    diagnostic_child();
    stream_child();
    printf("spawn-stdio: %s\n", passed ? "PASS" : "FAIL");
    return passed ? 0 : 1;
}
