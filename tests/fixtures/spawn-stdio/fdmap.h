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

/* The wire entry length for one block version. */
static inline unsigned raven_fdmap_entry_len(unsigned long version)
{
    switch (version) {
    case 1:
        return 18;
    case 2:
        return 26;
    case 3:
        return 39;
    case 4:
        return 52;
    default:
        return 53;
    }
}

/* Read one version-5 (or legacy) entry: fd, kind, status, event. */
static inline void raven_fdmap_entry(unsigned index, unsigned *fd, unsigned *kind,
                                     unsigned *status, unsigned *event)
{
    unsigned long address = raven_auxv(AT_RAVEN_FDMAP);
    unsigned long version = raven_fdmap_version();
    if (address == 0) {
        *fd = *kind = *status = *event = 0xffffffffu;
        return;
    }
    const unsigned char *block = (const unsigned char *)address;
    unsigned length = raven_fdmap_entry_len(version);
    const unsigned char *entry = block + 8 + index * length;
    *fd = (unsigned)entry[0] | ((unsigned)entry[1] << 8) | ((unsigned)entry[2] << 16) |
          ((unsigned)entry[3] << 24);
    *kind = entry[8];
    *status = (unsigned)entry[10] | ((unsigned)entry[11] << 8) | ((unsigned)entry[12] << 16) |
              ((unsigned)entry[13] << 24);
    *event = 0;
    if (version >= 2) {
        *event = (unsigned)entry[18] | ((unsigned)entry[19] << 8) |
                 ((unsigned)entry[20] << 16) | ((unsigned)entry[21] << 24);
    }
}

#endif
