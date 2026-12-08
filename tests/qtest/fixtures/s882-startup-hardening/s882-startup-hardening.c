/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S882 startup-hardening child. The no_std /init fixture starts this dynamic PIE through
 * raven-spawn 20 times (the userspace spawner path); each child reports its PIE base,
 * interpreter base, initial stack and first AT_RANDOM word on inherited fd 3. */

#include <dlfcn.h>
#include <elf.h>
#include <errno.h>
#include <stdint.h>
#include <string.h>
#include <sys/auxv.h>
#include <unistd.h>

#define REPORT_FD 3

struct layout {
    uint64_t stack;
    uint64_t pie;
    uint64_t interp;
    uint64_t random;
};

int main(int argc, char **argv);

static int write_all(int fd, const void *buffer, size_t length) {
    size_t total = 0;
    while (total < length) {
        ssize_t count = write(fd, (const char *)buffer + total, length - total);
        if (count <= 0) {
            if (count < 0 && (errno == EINTR || errno == EAGAIN))
                continue;
            return -1;
        }
        total += (size_t)count;
    }
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2 || strcmp(argv[1], "child") != 0)
        return 2;

    struct layout layout;
    layout.stack = (uint64_t)(uintptr_t)__builtin_frame_address(0);
    Dl_info info;
    if (dladdr((void *)(uintptr_t)&main, &info) == 0 || info.dli_fbase == NULL)
        return 3;
    layout.pie = (uint64_t)(uintptr_t)info.dli_fbase;
    layout.interp = (uint64_t)getauxval(AT_BASE);
    uintptr_t random = (uintptr_t)getauxval(AT_RANDOM);
    if (random == 0)
        return 4;
    memcpy(&layout.random, (const void *)random, sizeof(layout.random));
    if (write_all(REPORT_FD, &layout, sizeof(layout)) != 0)
        return 5;
    close(REPORT_FD);
    return 0;
}
