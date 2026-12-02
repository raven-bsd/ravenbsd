/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* Read one Raven private auxiliary-vector key on the initial stack.
 *
 * `getauxval` is the libc personality whitelist and does not answer the private spawn keys, so
 * the probes walk `envp` to its NULL terminator and then read the `(key, value)` pairs that
 * follow, which is the System V / ELF process-start layout the loader writes.
 */

#ifndef SPAWN_STDIO_FDMAP_H
#define SPAWN_STDIO_FDMAP_H

#include <stddef.h>

#define AT_RAVEN_FDMAP 0x7003UL
#define AT_RAVEN_FDMAP_N 0x7004UL

extern char **environ;

static inline unsigned long raven_auxv(unsigned long key)
{
    char **cursor = environ;
    if (cursor == NULL) {
        return 0;
    }
    while (*cursor != NULL) {
        cursor++;
    }
    cursor++;
    unsigned long *pair = (unsigned long *)cursor;
    while (pair[0] != 0) {
        if (pair[0] == key) {
            return pair[1];
        }
        pair += 2;
    }
    return 0;
}

/* The `RFDM` block version at AT_RAVEN_FDMAP, or 0 when the loader published no block. */
static inline unsigned long raven_fdmap_version(void)
{
    unsigned long address = raven_auxv(AT_RAVEN_FDMAP);
    if (address == 0) {
        return 0;
    }
    const unsigned char *block = (const unsigned char *)address;
    return (unsigned long)block[4] | ((unsigned long)block[5] << 8);
}

#endif
