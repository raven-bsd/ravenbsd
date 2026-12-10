// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S988 dynamic child. It links the dependency DSO so the DSO constructor runs at startup and
// checks that the constructor observed the runtime state. Output uses DEBUG_WRITE directly.

extern int ctor_state;

#if defined(__x86_64__)
static long debug_write(const char *text, unsigned long length) {
    long ret;
    __asm__ volatile("syscall"
                     : "=a"(ret)
                     : "a"(3), "D"(text), "S"(length)
                     : "rcx", "r11", "memory");
    return ret;
}
#elif defined(__aarch64__)
static long debug_write(const char *text, unsigned long length) {
    register long x8 __asm__("x8") = 3;
    register long x0 __asm__("x0") = (long)text;
    register long x1 __asm__("x1") = (long)length;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1) : "memory");
    return x0;
}
#else
#error "unsupported architecture"
#endif

static void emit2(const char *prefix, int value) {
    char line[64];
    unsigned long at = 0;
    while (*prefix != '\0') {
        line[at++] = *prefix++;
    }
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
        line[at++] = digits[--count];
    }
    line[at++] = '\n';
    (void)debug_write(line, at);
}

int main(void) {
    emit2("ctor-child: state=", ctor_state);
    return ctor_state == 15 ? 0 : 1;
}
