/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-138 spawned reader: the child side of the blocking-stdio contract.
 *
 * fd 0 is the inherited pipe, fd 1 the output file and fd 2 a status pipe. The reader announces
 * READY, then performs its first read while the pipe is empty. On the broken spawn map the
 * child's descriptor is an unknown kind with no blocking emulation, so that read returns EAGAIN
 * at once. With the fixed map the descriptor is a blocking pipe and the read waits for the
 * parent's 4 MiB stream.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

#include "fdmap.h"

#define CHUNK 4096

int main(void)
{
    unsigned char buffer[CHUNK];
    setvbuf(stderr, NULL, _IONBF, 0);
    fprintf(stderr, "READY fdmaps=%lu version=%lu fd0=%d fd1=%d fd2=%d\n",
            raven_auxv(AT_RAVEN_FDMAP_N), raven_fdmap_version(),
            fcntl(0, F_GETFL), fcntl(1, F_GETFL), fcntl(2, F_GETFL));

    unsigned long long total = 0;
    int first = 1;
    for (;;) {
        ssize_t got = read(0, buffer, CHUNK);
        if (got < 0) {
            fprintf(stderr, "READ_ERR=%d first=%d\n", errno, first);
            return 1;
        }
        if (got == 0) {
            break;
        }
        if (first) {
            fprintf(stderr, "READ_OK\n");
            first = 0;
        }
        ssize_t written = 0;
        while (written < got) {
            ssize_t part = write(1, buffer + written, (size_t)(got - written));
            if (part < 0) {
                fprintf(stderr, "WRITE_ERR=%d\n", errno);
                return 1;
            }
            written += part;
        }
        total += (unsigned long long)got;
    }
    if (first) {
        fprintf(stderr, "READ_EOF first=1\n");
        return 1;
    }
    fprintf(stderr, "READ_COUNT=%llu\n", total);
    return 0;
}
