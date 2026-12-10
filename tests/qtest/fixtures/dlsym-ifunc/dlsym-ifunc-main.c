/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S1009 public dlsym contract fixture.
 *
 * Through the exported C ABI the main image proves:
 *   R01  dlsym returns the callable result of an STT_GNU_IFUNC definition.
 *   R02  dlsym returns the calling thread's address for an STT_TLS definition, matching the
 *        initial-exec address the defining DSO computes for the same thread.
 *
 * Output uses DEBUG_WRITE directly so the serial transcript does not depend on stdio.
 */

#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>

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

static void emit(const char *line) {
    unsigned long length = 0;
    while (line[length] != '\0') {
        length++;
    }
    (void)sys2(3, (long)line, (long)length);
}

static void emit_result(const char *name, int ok) {
    char line[96];
    unsigned long at = append_str(line, 0, "dlsym-ifunc: ");
    at = append_str(line, at, name);
    at = append_str(line, at, ok ? " 1\n" : " 0\n");
    (void)sys2(3, (long)line, (long)at);
}

int main(void) {
    emit("dlsym-ifunc: start\n");

    void *handle = dlopen("libdlsym-ifunc.so", RTLD_NOW | RTLD_GLOBAL);
    int ifunc_ok = 0;
    int tls_ok = 0;
    int value_ok = 0;
    if (handle != NULL) {
        int (*ifunc_fn)(void) = (int (*)(void))dlsym(handle, "ifunc_sym");
        if (ifunc_fn != NULL && ifunc_fn() == 0x5a) {
            ifunc_ok = 1;
        }
        int *by_symbol = (int *)dlsym(handle, "tls_sym");
        int *(*address_fn)(void) = (int * (*)(void)) dlsym(handle, "tls_sym_address");
        int *by_dso = address_fn == NULL ? NULL : address_fn();
        if (by_symbol != NULL && by_dso != NULL && by_symbol == by_dso) {
            tls_ok = 1;
        }
        if (by_symbol != NULL && *by_symbol == 0x1234) {
            value_ok = 1;
        }
    }

    emit_result("ifunc", ifunc_ok);
    emit_result("tls", tls_ok);
    emit_result("tls-value", value_ok);
    int all = ifunc_ok && tls_ok && value_ok;
    emit(all ? "dlsym-ifunc: ok\n" : "dlsym-ifunc: fail\n");
    return all ? 0 : 1;
}
