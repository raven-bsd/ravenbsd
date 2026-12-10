/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/* S886 caller-relative DSO: it defines `probe` and calls dlsym(RTLD_NEXT, "probe")
 * from its own code. The correct result comes from the object loaded after this one,
 * never from this DSO or from the main program. */

#include <dlfcn.h>

int probe(void) { return 11; }

int next_probe(void) {
    void *symbol = dlsym(RTLD_NEXT, "probe");
    if (symbol == 0) {
        return -1;
    }
    int (*fn)(void) = (int (*)(void))symbol;
    return fn();
}
