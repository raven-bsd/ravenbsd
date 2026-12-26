/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-123 blocker 1: the exec child standard-descriptor contract.
 *
 * The SSH server marks its channel descriptors non-blocking and then forks+execs the child.
 * The child's stdin/stdout must be blocking, or a multi-megabyte stream aborts with EAGAIN
 * ("cat: -: Resource temporarily unavailable"). This probe reproduces the server side exactly:
 * it makes the pipe read end non-blocking, forks, gives the child that descriptor as stdin and
 * a file as stdout, and execs /usr/bin/cat. The parent then writes 4 MiB. The stream passes only
 * when the child reads every byte of the blocking stream.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

#define TOTAL (4 * 1024 * 1024)
#define CHUNK 4096

static int check_output(const char *path, unsigned char pattern[CHUNK]) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) {
        return 0;
    }
    off_t size = lseek(fd, 0, SEEK_END);
    if (size != TOTAL) {
        close(fd);
        return 0;
    }
    if (lseek(fd, 0, SEEK_SET) < 0) {
        close(fd);
        return 0;
    }
    unsigned char buf[CHUNK];
    ssize_t got = read(fd, buf, CHUNK);
    close(fd);
    if (got != CHUNK) {
        return 0;
    }
    for (int i = 0; i < CHUNK; i++) {
        if (buf[i] != pattern[i]) {
            return 0;
        }
    }
    return 1;
}

int main(void) {
    int pipefd[2];
    if (pipe(pipefd) != 0) {
        printf("k135stream pipe failed errno=%d\n", errno);
        return 1;
    }
    int flags = fcntl(pipefd[0], F_GETFL, 0);
    if (flags < 0 || fcntl(pipefd[0], F_SETFL, flags | O_NONBLOCK) < 0) {
        printf("k135stream fcntl failed errno=%d\n", errno);
        return 1;
    }
    remove("/tmp/k135stream.out");
    pid_t pid = fork();
    if (pid < 0) {
        printf("k135stream fork failed errno=%d\n", errno);
        return 1;
    }
    if (pid == 0) {
        close(pipefd[1]);
        int out = open("/tmp/k135stream.out", O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (out < 0) {
            _exit(2);
        }
        if (dup2(pipefd[0], 0) < 0 || dup2(out, 1) < 0) {
            _exit(3);
        }
        close(pipefd[0]);
        close(out);
        execl("/usr/bin/cat", "cat", (char *)0);
        _exit(127);
    }

    close(pipefd[0]);
    unsigned char pattern[CHUNK];
    for (int i = 0; i < CHUNK; i++) {
        pattern[i] = (unsigned char)((i * 7 + 3) & 0xff);
    }
    long long sent = 0;
    while (sent < TOTAL) {
        ssize_t written = write(pipefd[1], pattern, CHUNK);
        if (written < 0) {
            if (errno == EINTR || errno == EAGAIN) {
                continue;
            }
            break;
        }
        sent += written;
    }
    close(pipefd[1]);
    int status = 0;
    if (waitpid(pid, &status, 0) < 0) {
        printf("k135stream wait failed errno=%d\n", errno);
        return 1;
    }
    int ok = check_output("/tmp/k135stream.out", pattern);
    printf("k135stream sent=%lld child=%d %s\n", sent, status,
           ok ? "STREAM=PASS" : "STREAM=FAIL");
    return ok ? 0 : 1;
}
