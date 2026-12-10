// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S1007: the packed hard-float C caller must see setjmp/longjmp preserve d8-d15 and
// swapcontext preserve the caller's x19-x21 across the context switch.
// Output goes through DEBUG_WRITE (syscall 3) because this minimal initfs has no console fd.

#include <setjmp.h>
#include <signal.h>
#include <stddef.h>
#include <string.h>
#include <ucontext.h>

extern int context_setjmp_fp(jmp_buf env, const double *in, double *out);
extern int context_swap_known(ucontext_t *oucp, ucontext_t *ucp, unsigned long a,
                              unsigned long b, unsigned long c);

static const double expected[8] = {1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0};
static double produced[8];

static ucontext_t oucp;
static ucontext_t ucp;
static unsigned char stack[64 * 1024] __attribute__((aligned(16)));
static int failures;

static void debug_write(const char *bytes, size_t length) {
    register long number __asm__("x8") = 3;
    register long first __asm__("x0") = (long)bytes;
    register long second __asm__("x1") = (long)length;
    __asm__ volatile("svc #0" : "+r"(first) : "r"(number), "r"(second) : "memory");
}

static void emit(const char *text) {
    debug_write(text, strlen(text));
}

static void check(int condition, const char *what) {
    if (!condition) {
        emit("aarch64-context: fail ");
        emit(what);
        emit("\n");
        failures++;
    }
}

static int same_as_expected(void) {
    for (int index = 0; index < 8; index++) {
        if (produced[index] != expected[index]) {
            return 0;
        }
    }
    return 1;
}

static void child(void) {
    setcontext(&oucp);
}

int main(void) {
    jmp_buf env;

    memset(produced, 0, sizeof produced);
    check(context_setjmp_fp(env, expected, produced) && same_as_expected(), "setjmp-fp");

    memset(&ucp, 0, sizeof ucp);
    if (getcontext(&ucp) != 0) {
        emit("aarch64-context: fail getcontext\n");
        return 1;
    }
    ucp.uc_stack.ss_sp = stack;
    ucp.uc_stack.ss_size = sizeof stack;
    ucp.uc_link = 0;
    makecontext(&ucp, child, 0);

    const unsigned long a = 0x1111111111111111UL;
    const unsigned long b = 0x2222222222222222UL;
    const unsigned long c = 0x3333333333333333UL;
    memset(&oucp, 0, sizeof oucp);
    check(context_swap_known(&oucp, &ucp, a, b, c) == 0, "swapcontext-x19-x21");

    if (failures == 0) {
        emit("aarch64-context: ok\n");
        return 0;
    }
    emit("aarch64-context: fail\n");
    return 1;
}
