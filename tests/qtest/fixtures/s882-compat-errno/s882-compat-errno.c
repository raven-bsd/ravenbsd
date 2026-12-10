/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* S882: native compatibility wrappers report the canonical native errno values. The shell used
 * to define the Linux numbers locally, so ENOSYS was 38 (native ENOTSOCK) and ENAMETOOLONG was
 * 36. The rows below read the value a caller actually observes, never the implementation
 * constant: 78 and 63 are the numbers in the native ABI contract. */

#include <errno.h>
#include <libutil.h>
#include <stdio.h>
#include <string.h>
#include <termios.h>

static int fail(const char *step, int value) {
    printf("s882-compat-errno: fail %s=%d errno=%d\n", step, value, errno);
    return 1;
}

int main(void) {
    printf("s882-compat-errno: start\n");

    /* R01: shipped headers carry the native numbers, not the Linux ones. */
    if (ENOSYS != 78 || ENOTSOCK != 38 || ENAMETOOLONG != 63)
        return fail("constants", ENOSYS);
    printf("s882-compat-errno: r01 enosys=%d enotsock=%d\n", ENOSYS, ENOTSOCK);

    /* R01: an unimplemented tty entry point reports that native ENOSYS through the shell. */
    errno = 0;
    int session = tcgetsid(0);
    if (session != -1 || errno != 78)
        return fail("tcgetsid", errno);
    printf("s882-compat-errno: r01-tty errno=%d\n", errno);

    /* R02: an over-long name is rejected with the native ENAMETOOLONG (63), not 36. */
    static char name[4097];
    memset(name, 'a', sizeof(name) - 1);
    name[sizeof(name) - 1] = '\0';
    errno = 0;
    int pid = pidfile(name);
    if (pid != -1 || errno != 63)
        return fail("pidfile", errno);
    printf("s882-compat-errno: r02 enametoolong=%d\n", errno);

    printf("s882-compat-errno: ok\n");
    return 0;
}
