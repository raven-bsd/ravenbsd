// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S988 startup dependency DSO. The constructor reads a thread-local value, an inherited file
// descriptor and the spawn signal mask, and re-enters the loader for its own handle. The four
// bits are published in `ctor_state` for the child's main to check.

#include <dlfcn.h>
#include <signal.h>
#include <stddef.h>
#include <unistd.h>

__thread int ctor_tls = 42;
int ctor_state;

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

__attribute__((constructor)) static void ctor_startup(void) {
    int state = 0;
    if (ctor_tls == 42) {
        state |= 1;
    }
    char ready[2];
    if (read(7, ready, 2) == 2 && ready[0] == 'o' && ready[1] == 'k') {
        state |= 2;
    }
    sigset_t mask;
    if (sigprocmask(SIG_SETMASK, NULL, &mask) == 0 && sigismember(&mask, SIGUSR2) == 1) {
        state |= 4;
    }
    if (dlopen("libctorstart.so", RTLD_NOW) != NULL) {
        state |= 8;
    }
    ctor_state = state;
    emit2("ctor: startup state=", state);
}
