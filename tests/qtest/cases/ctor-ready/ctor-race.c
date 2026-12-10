// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S988 runtime DSO. The constructor is slow and re-enters the loader for its own handle; a
// concurrent dlopen must wait for `race_ready` instead of returning the half-initialised object.

#include <dlfcn.h>
#include <unistd.h>

int race_ready;

__attribute__((constructor)) static void race_constructor(void) {
    usleep(200000);
    void *self = dlopen("libctorrace.so", RTLD_NOW);
    race_ready = self == NULL ? -1 : 1;
}
