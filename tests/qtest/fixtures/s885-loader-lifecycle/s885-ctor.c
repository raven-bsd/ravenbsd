// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S885 re-entrant constructor: it calls dlopen and dl_iterate_phdr while the loader is running
// its own initialiser.

#include <dlfcn.h>
#include <link.h>
#include <stddef.h>

extern void s885_record(int stage);

static int count_objects(struct dl_phdr_info *info, size_t size, void *data) {
    (void)info;
    (void)size;
    (*(int *)data)++;
    return 0;
}

__attribute__((constructor)) static void s885_ctor_init(void) {
    int count = 0;
    void *root = dlopen("libs885root.so", RTLD_NOW | RTLD_GLOBAL);
    (void)dl_iterate_phdr(count_objects, &count);
    if (root != NULL) {
        s885_record(3);
    }
    if (count > 0) {
        s885_record(4);
    }
}
