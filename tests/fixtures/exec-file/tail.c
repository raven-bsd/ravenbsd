/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Keep this PIE small: the driver requires all its executable text to fit
 * in a single copied tail page.
 */

#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#define PAGE 4096

extern void _start(void) __attribute__((visibility("hidden")));

int main(int argc, char **argv)
{
    if (argc != 4) {
        return 1;
    }

    /* The driver supplies the distance from the ELF entry to the end of its file bytes. */
    char *end;
    const unsigned long distance = strtoul(argv[1], &end, 10);
    const uintptr_t entry = (uintptr_t)&_start;
    const size_t page_remaining = PAGE - entry % PAGE;
    if (*end != '\0' || distance == 0 || distance >= page_remaining) {
        puts("exec-file: FAIL invalid executable tail boundary");
        return 1;
    }

    const volatile unsigned char *suffix = (const volatile unsigned char *)(entry + distance);
    for (size_t i = 0; i < page_remaining - distance; ++i) {
        if (suffix[i] != 0) {
            puts("exec-file: FAIL executable tail contains bytes past the segment");
            return 1;
        }
    }
    void *helper = dlopen("/usr/lib/exec-tail-control.so", RTLD_NOW);
    if (helper == NULL) {
        puts("exec-file: FAIL loading tail control library");
        return 1;
    }
    void (*control)(void *, int, int, char *) = dlsym(helper, "tail_control");
    if (control == NULL) {
        puts("exec-file: FAIL resolving tail control library entry");
        return 1;
    }
    control((void *)(entry & ~(uintptr_t)(PAGE - 1)),
            (int)strtol(argv[2], NULL, 10), (int)strtol(argv[3], NULL, 10), argv[0]);
    return 1;
}
