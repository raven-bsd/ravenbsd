/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-138 diagnostic child: report the fdmap block version the spawn path published and the
 * fcntl status of the inherited standard descriptors.
 *
 * The version is read from the block `AT_RAVEN_FDMAP` points at. Both numbers are private
 * product contracts: `crates/raven-spawn` writes AT_PLATFORM..AT_RAVEN_FDMAP and
 * `raven-libc-platform::fd::inherit` decodes it. This probe is the guest-side witness for
 * R01 (version/flags capture) and for the v1 -> v5 regression check.
 */

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/auxv.h>
#include <unistd.h>

/* Raven auxiliary-vector keys, matching crates/raven-spawn/src/lib.rs. */
#define AT_RAVEN_FDMAP 0x7003UL
#define AT_RAVEN_FDMAP_N 0x7004UL

int main(void)
{
    unsigned long address = getauxval(AT_RAVEN_FDMAP);
    unsigned long count = getauxval(AT_RAVEN_FDMAP_N);
    unsigned long version = 0;
    if (address != 0) {
        const unsigned char *block = (const unsigned char *)address;
        version = (unsigned long)block[4] | ((unsigned long)block[5] << 8);
    }
    int input = fcntl(0, F_GETFL);
    int output = fcntl(1, F_GETFL);
    int error = fcntl(2, F_GETFL);
    printf("spawn-stdio-child fdmaps=%lu version=%lu fd0=%d fd1=%d fd2=%d\n",
           count, version, input, output, error);
    return 0;
}
