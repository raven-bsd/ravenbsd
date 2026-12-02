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
#include <stdarg.h>
#include <stdio.h>
#include <unistd.h>

#include "fdmap.h"

#define CHUNK 4096

/* Raw status output: Raven libc may buffer a stdio stream even when it is a pipe. */
static void status(const char *format, ...)
{
    char line[256];
    va_list arguments;
    va_start(arguments, format);
    int length = vsnprintf(line, sizeof(line), format, arguments);
    va_end(arguments);
    if (length <= 0) {
        return;
    }
    size_t total = (size_t)length < sizeof(line) ? (size_t)length : sizeof(line) - 1;
    size_t done = 0;
    while (done < total) {
        ssize_t wrote = write(2, line + done, total - done);
        if (wrote <= 0) {
            return;
        }
        done += (size_t)wrote;
    }
}

int main(void)
{
    unsigned char buffer[CHUNK];
    unsigned entry_fd = 0xffffffffu, entry_kind = 0xffffffffu;
    unsigned entry_status = 0xffffffffu, entry_event = 0xffffffffu;
    unsigned long entries = raven_auxv(AT_RAVEN_FDMAP_N);
    for (unsigned index = 0; index < entries; index++) {
        unsigned fd, kind, status_value, event;
        raven_fdmap_entry(index, &fd, &kind, &status_value, &event);
        if (fd == 0) {
            entry_fd = fd;
            entry_kind = kind;
            entry_status = status_value;
            entry_event = event;
        }
    }
    status("READY fdmaps=%lu version=%lu fd0=%d fd1=%d fd2=%d e0fd=%u e0kind=%u "
           "e0status=0x%x e0event=%u\n",
           entries, raven_fdmap_version(),
           fcntl(0, F_GETFL), fcntl(1, F_GETFL), fcntl(2, F_GETFL),
           entry_fd, entry_kind, entry_status, entry_event);

    unsigned long long total = 0;
    int first = 1;
    for (;;) {
        ssize_t got = read(0, buffer, CHUNK);
        if (got < 0) {
            status("READ_ERR=%d first=%d\n", errno, first);
            return 1;
        }
        if (got == 0) {
            break;
        }
        if (first) {
            status("READ_OK\n");
            first = 0;
        }
        ssize_t written = 0;
        while (written < got) {
            ssize_t part = write(1, buffer + written, (size_t)(got - written));
            if (part < 0) {
                status("WRITE_ERR=%d\n", errno);
                return 1;
            }
            written += part;
        }
        total += (unsigned long long)got;
    }
    if (first) {
        status("READ_EOF first=1\n");
        return 1;
    }
    status("READ_COUNT=%llu\n", total);
    return 0;
}
