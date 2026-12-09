// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S945 loader-map dynamic image. It checks a relocated symbol, reads the first and last byte of
// the big DSO's read-only segment, and follows the relocated `.data.rel.ro` pointer.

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

#define S945_BIG_BYTES (8 * 1024 * 1024 + 123)

extern const unsigned char s945_big_data[];
extern const char *const s945_relro_pointer;
extern int s945_big_value(void);
extern int s945_big_size(void);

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

static void emit_big(unsigned int first, unsigned int last) {
    char line[64];
    unsigned long at = append_str(line, 0, "s945: big ");
    at = append_int(line, at, (int)first);
    at = append_str(line, at, " ");
    at = append_int(line, at, (int)last);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static void emit_value(int value) {
    char line[48];
    unsigned long at = append_str(line, 0, "s945: value ");
    at = append_int(line, at, value);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

static void emit_relro(const char *text) {
    char line[64];
    unsigned long at = append_str(line, 0, "s945: relro ");
    at = append_str(line, at, text);
    line[at++] = '\n';
    (void)sys2(3, (long)line, (long)at);
}

int main(void) {
    emit("s945: start\n");
    int value = s945_big_value();
    int size = s945_big_size();
    unsigned int first = s945_big_data[0];
    unsigned int last = s945_big_data[S945_BIG_BYTES - 1];
    emit_value(value);
    emit_big(first, last);
    if (s945_relro_pointer != 0) {
        emit_relro(s945_relro_pointer);
    } else {
        emit("s945: fail relro\n");
        return 1;
    }
    if (value == 45 && size == S945_BIG_BYTES && first == 0x5a && last == 0x5a) {
        emit("s945: ok\n");
        return 0;
    }
    emit("s945: fail values\n");
    return 1;
}
