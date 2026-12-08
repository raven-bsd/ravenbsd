// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S882 dynamic test image. It needs only `libs882probe.so` (no libc) and carries a DT_RUNPATH
// to the trusted directory, so the trust-controlled dependency resolution is isolated. Raw
// `DEBUG_WRITE`/`EXIT` syscalls keep the evidence on the serial console without libc. A normal
// process resolves the dependency from LD_LIBRARY_PATH first; a secure process must ignore the
// environment directory and fall through to the run path.

extern int s882_probe(void);
extern int s882_lib_id;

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

void _start(void) {
    int probe = s882_probe();
    int ctor = s882_lib_id;
    char line[80];
    unsigned long at = 0;
    at = append_str(line, at, "s882: ctor=");
    at = append_int(line, at, ctor);
    at = append_str(line, at, " probe=");
    at = append_int(line, at, probe);
    at = append_str(line, at, probe == 1 ? " trusted\n" : " env\n");
    // DEBUG_WRITE reads the buffer and length; the console is the test's serial log.
    (void)sys2(3, (long)line, (long)at);
    // EXIT takes the code in the first argument and never returns.
    (void)sys2(1, 0, 0);
    for (;;) {
    }
}
