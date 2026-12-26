/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-138: the normal posix_spawn stdio contract.
 *
 * The SSH server gives the session shell a non-blocking pipe read end as stdin (OpenSSH
 * `do_exec_no_pty`, `USE_PIPES`). K600-135 makes the exec path carry the descriptor kind and a
 * blocking status; the shell's own `cat > file` still goes through `posix_spawn`, where the
 * parent's open-file description is dropped and the child rebuilt every descriptor as an
 * unknown-kind handle with O_RDWR. `Platform::read` only emulates blocking for a pipe or a live
 * scheme doorbell, so the child aborts the multi-megabyte stream with EAGAIN.
 *
 * The probe reproduces the session shape without sshd and without a timing race:
 *   1. It spawns /usr/bin/spawn-stdio-reader with an empty input pipe as fd 0, a file as fd 1 and a
 *      status pipe as fd 2. The child announces READY with the inherited fdmap version and the
 *      standard fd flags (R01 evidence), then performs its first read while the pipe is empty.
 *   2. Red: that read returns EAGAIN immediately and the child reports READ_ERR. Green: the read
 *      blocks; after a bounded wait the parent writes the exact 4 MiB the seed's `exec cat >`
 *      row moved and the child drains it into the file.
 */

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include "fdmap.h"

#define TOTAL (4 * 1024 * 1024)
#define CHUNK 4096
#define OUTPUT "/tmp/spawn-stdio.out"

/* A bounded test clock, not a product readiness wait: a red child answers the first read in
 * microseconds, a green child blocks until the parent writes. */
#define RED_WINDOW_MS 2000

static int passed = 1;

static void fail(const char *what, int error)
{
    printf("spawn-stdio: FAIL %s errno=%d\n", what, error);
    passed = 0;
}

static void report_fdmap(const char *who)
{
    printf("%s fdmaps=%lu version=%lu fd0=%d fd1=%d fd2=%d\n", who,
           raven_auxv(AT_RAVEN_FDMAP_N), raven_fdmap_version(),
           fcntl(0, F_GETFL), fcntl(1, F_GETFL), fcntl(2, F_GETFL));
}

/* Read one line from the status pipe into `line`; returns the length, or 0 at EOF/error. */
static size_t read_line(int fd, char *line, size_t size)
{
    size_t used = 0;
    while (used + 1 < size) {
        char byte = 0;
        ssize_t got = read(fd, &byte, 1);
        if (got < 0) {
            if (errno == EINTR) {
                continue;
            }
            return used;
        }
        if (got == 0) {
            return used;
        }
        line[used++] = byte;
        if (byte == '\n') {
            break;
        }
    }
    line[used] = '\0';
    return used;
}

static int wait_status(int fd, int timeout_ms, char *line, size_t size)
{
    line[0] = '\0';
    struct pollfd watch = { .fd = fd, .events = POLLIN, .revents = 0 };
    int ready = poll(&watch, 1, timeout_ms);
    if (ready <= 0) {
        return 0;
    }
    return read_line(fd, line, size) != 0;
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
    int input[2];
    int status[2];
    if (pipe(input) != 0) {
        fail("input-pipe", errno);
        return;
    }
    if (pipe(status) != 0) {
        fail("status-pipe", errno);
        close(input[0]);
        close(input[1]);
        return;
    }
    if (remove(OUTPUT) != 0 && errno != ENOENT) {
        fail("output-remove", errno);
    }
    int output = open(OUTPUT, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (output < 0) {
        fail("output-open", errno);
        close(input[0]);
        close(input[1]);
        close(status[0]);
        close(status[1]);
        return;
    }

    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions) != 0) {
        fail("stream-actions", errno);
        close(input[0]);
        close(input[1]);
        close(status[0]);
        close(status[1]);
        close(output);
        return;
    }
    int result = 0;
    result |= posix_spawn_file_actions_adddup2(&actions, input[0], 0);
    result |= posix_spawn_file_actions_adddup2(&actions, output, 1);
    result |= posix_spawn_file_actions_adddup2(&actions, status[1], 2);
    result |= posix_spawn_file_actions_addclose(&actions, input[0]);
    result |= posix_spawn_file_actions_addclose(&actions, input[1]);
    result |= posix_spawn_file_actions_addclose(&actions, status[0]);
    result |= posix_spawn_file_actions_addclose(&actions, status[1]);
    result |= posix_spawn_file_actions_addclose(&actions, output);
    if (result != 0) {
        fail("stream-file-actions", result);
        posix_spawn_file_actions_destroy(&actions);
        close(input[0]);
        close(input[1]);
        close(status[0]);
        close(status[1]);
        close(output);
        return;
    }
    char *const argv[] = { "spawn-stdio-reader", NULL };
    pid_t pid = -1;
    result = posix_spawn(&pid, "/usr/bin/spawn-stdio-reader", &actions, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    close(input[0]);
    close(status[1]);
    close(output);
    if (result != 0) {
        fail("stream-spawn", result);
        close(input[1]);
        close(status[0]);
        return;
    }

    char line[256];
    if (!wait_status(status[0], 5000, line, sizeof(line)) ||
        strncmp(line, "READY ", 6) != 0) {
        printf("spawn-stdio: missing reader readiness: %s", line);
        passed = 0;
        close(input[1]);
        close(status[0]);
        return;
    }
    printf("spawn-stdio-reader %s", line);

    /* The child is now at its first read with an empty pipe. A red map answers at once; a green
     * map blocks, and the bounded window below is the test clock that separates the two. */
    int red = 0;
    int error = 0;
    if (wait_status(status[0], RED_WINDOW_MS, line, sizeof(line))) {
        printf("spawn-stdio: %s", line);
        if (sscanf(line, "READ_ERR=%d", &error) == 1) {
            red = 1;
        } else {
            passed = 0;
        }
    }
    if (red) {
        printf("SPAWN_EMPTY_READ=EAGAIN errno=%d\n", error);
        close(input[1]);
        close(status[0]);
        waitpid(pid, NULL, 0);
        return;
    }

    unsigned char pattern[CHUNK];
    for (int i = 0; i < CHUNK; i++) {
        pattern[i] = (unsigned char)((i * 7 + 3) & 0xff);
    }
    long long sent = 0;
    while (sent < TOTAL) {
        ssize_t written = write(input[1], pattern, CHUNK);
        if (written < 0) {
            if (errno == EINTR) {
                continue;
            }
            printf("spawn-stdio: write stopped sent=%lld errno=%d\n", sent, errno);
            break;
        }
        if (written == 0) {
            break;
        }
        sent += written;
    }
    close(input[1]);

    int ok = 0;
    int count = 0;
    while (read_line(status[0], line, sizeof(line)) != 0) {
        printf("spawn-stdio: %s", line);
        if (strncmp(line, "READ_OK", 7) == 0) {
            ok = 1;
        }
        if (sscanf(line, "READ_COUNT=%d", &count) == 1 && count == TOTAL) {
            count = TOTAL;
        }
    }
    close(status[0]);
    int child_status = 0;
    if (waitpid(pid, &child_status, 0) != pid) {
        fail("stream-wait", errno);
        return;
    }
    printf("spawn-stdio: sent=%lld child=%d\n", sent, child_status);
    int green = sent == TOTAL && ok && count == TOTAL && WIFEXITED(child_status) &&
                 WEXITSTATUS(child_status) == 0 && check_output(pattern);
    if (green) {
        printf("SPAWN_STREAM=PASS bytes=%d\n", TOTAL);
    } else {
        printf("SPAWN_STREAM=FAIL sent=%lld\n", sent);
        passed = 0;
    }
}

static void file_child(void)
{
    const char *source = "/tmp/spawn-stdio.src";
    int fd = open(source, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        fail("file-source-open", errno);
        return;
    }
    if (write(fd, "hello\n", 6) != 6) {
        fail("file-source-write", errno);
        close(fd);
        return;
    }
    close(fd);
    int input = open(source, O_RDONLY);
    if (input < 0) {
        fail("file-input-open", errno);
        return;
    }
    int output = open("/tmp/spawn-stdio.fileout", O_WRONLY | O_CREAT | O_TRUNC, 0644);
    int status_pipe[2];
    if (output < 0 || pipe(status_pipe) != 0) {
        fail("file-output-open", errno);
        close(input);
        if (output >= 0) {
            close(output);
        }
        return;
    }
    posix_spawn_file_actions_t actions;
    if (posix_spawn_file_actions_init(&actions) != 0) {
        fail("file-actions", errno);
        close(input);
        close(output);
        close(status_pipe[0]);
        close(status_pipe[1]);
        return;
    }
    int result = 0;
    result |= posix_spawn_file_actions_adddup2(&actions, input, 0);
    result |= posix_spawn_file_actions_adddup2(&actions, output, 1);
    result |= posix_spawn_file_actions_adddup2(&actions, status_pipe[1], 2);
    result |= posix_spawn_file_actions_addclose(&actions, input);
    result |= posix_spawn_file_actions_addclose(&actions, output);
    result |= posix_spawn_file_actions_addclose(&actions, status_pipe[0]);
    result |= posix_spawn_file_actions_addclose(&actions, status_pipe[1]);
    if (result != 0) {
        fail("file-file-actions", result);
        posix_spawn_file_actions_destroy(&actions);
        close(input);
        close(output);
        close(status_pipe[0]);
        close(status_pipe[1]);
        return;
    }
    char *const argv[] = { "spawn-stdio-reader", NULL };
    pid_t pid = -1;
    result = posix_spawn(&pid, "/usr/bin/spawn-stdio-reader", &actions, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    close(input);
    close(output);
    close(status_pipe[1]);
    if (result != 0) {
        fail("file-spawn", result);
        close(status_pipe[0]);
        return;
    }

    char line[256];
    int count = 0;
    int child_status = 0;
    while (wait_status(status_pipe[0], 5000, line, sizeof(line))) {
        printf("spawn-stdio-file: %s", line);
        if (sscanf(line, "READ_COUNT=%d", &count) == 1 && count == 6) {
            count = 6;
        }
    }
    close(status_pipe[0]);
    if (waitpid(pid, &child_status, 0) != pid) {
        fail("file-wait", errno);
        return;
    }
    if (count != 6 || !WIFEXITED(child_status) || WEXITSTATUS(child_status) != 0) {
        passed = 0;
        printf("SPAWN_FILE=FAIL count=%d child=%d\n", count, child_status);
    } else {
        printf("SPAWN_FILE=PASS bytes=6\n");
    }
}

int main(void)
{
    /* A red child exits early; the parent's write must report EPIPE, not die. */
    signal(SIGPIPE, SIG_IGN);
    setvbuf(stdout, NULL, _IONBF, 0);

    printf("spawn-stdio: start\n");
    report_fdmap("spawn-stdio-parent");
    stream_child();
    file_child();
    printf("spawn-stdio: %s\n", passed ? "PASS" : "FAIL");
    return passed ? 0 : 1;
}
