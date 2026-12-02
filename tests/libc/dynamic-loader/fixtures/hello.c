/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-135: the minimal static C start probe. It uses stdio so the first buffered write
 * runs the stream buffer policy (`smakebuf` -> `fstat`), the path the static OpenSSH
 * programs die on. */

#include <stdio.h>

int main(int argc, char **argv) {
    printf("k135hello argc=%d\n", argc);
    if (argc > 1) {
        printf("k135hello arg=%s\n", argv[1]);
    }
    return 0;
}
