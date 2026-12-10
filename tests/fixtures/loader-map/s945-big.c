// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S945 loader-map big DSO. The large read-only array is a non-executable file segment the
// loader can back with the file server's pager object. The `.data.rel.ro` pointer is relocated
// before RELRO is enforced.

#define S945_BIG_BYTES (8 * 1024 * 1024 + 123)

const unsigned char s945_big_data[S945_BIG_BYTES] = {
    [0 ... S945_BIG_BYTES - 1] = 0x5a,
};

const char s945_message[] = "s945-relro";
const char *const s945_relro_pointer = s945_message;

int s945_big_value(void) { return 45; }
int s945_big_size(void) { return S945_BIG_BYTES; }
