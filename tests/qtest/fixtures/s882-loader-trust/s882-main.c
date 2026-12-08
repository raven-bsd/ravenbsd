// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S882 dynamic test image. It needs `libs882probe.so` and carries a DT_RUNPATH to the trusted
// directory. A normal process resolves the dependency from LD_LIBRARY_PATH first; a secure
// process must ignore the environment directory and fall through to the run path.

#include <stdio.h>

extern int s882_probe(void);
extern int s882_lib_id;

int main(void) {
    int id = s882_probe();
    printf("s882: ctor=%d probe=%d %s\n", s882_lib_id, id, id == 1 ? "trusted" : "env");
    return 0;
}
