// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S944 loader-search main image. It needs two libraries that are not in the first search
// directory: `libs944search.so` lives only in the second directory, and `libs944origin.so`
// lives only in `$ORIGIN/lib`. The program prints the two resolved values on the serial
// console through DEBUG_WRITE so the transcript does not depend on stdio.

#include <stddef.h>

#if defined(__x86_64__)
static long sys2(long nr, long a0, long a1) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(nr), "D"(a0), "S"(a1)
                     : "rcx", "r11", "memory");
    return ret;
}
#elif defined(__aarch64__)
static long sys2(long nr, long a0, long a1) {
    register long x8 __asm__("x8") = nr;
    register long x0 __asm__("x0") = a0;
    register long x1 __asm__("x1") = a1;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return x0;
}
#else
#error "unsupported architecture"
#endif

extern int s944_search_value(void);
extern int s944_origin_value(void);

static unsigned long append_str(char *out, unsigned long at, const char *text) {
    while (*text != '\0') {
        out[at++] = *text++;
    }
    return at;
}

static unsigned long append_int(char *out, unsigned long at, int value) {
    char digits[12];
    int count = 0;
    if (value == 0) {
        digits[count++] = '0';
    }
    while (value > 0) {
        digits[count++] = (char)('0' + value % 10);
        value /= 10;
    }
    while (count > 0) {
        out[at++] = digits[--count];
    }
    return at;
}

static void emit(const char *line) {
    unsigned long length = 0;
    while (line[length] != '\0') {
        length++;
    }
    (void)sys2(3, (long)line, (long)length);
}

static void emit_values(int search, int origin) {
    char line[96];
    unsigned long at = append_str(line, 0, "s944: values ");
    at = append_int(line, at, search);
    at = append_str(line, at, " ");
    at = append_int(line, at, origin);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

int main(void) {
    emit("s944: start\n");
    int search = s944_search_value();
    int origin = s944_origin_value();
    emit_values(search, origin);
    if (search == 1 && origin == 2) {
        emit("s944: ok\n");
        return 0;
    }
    emit("s944: fail values\n");
    return 1;
}
