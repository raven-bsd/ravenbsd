// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S1008 AArch64 sigsetjmp probe. The public sigsetjmp wrapper must return to the caller's
// continuation on the initial return, and siglongjmp must restore the kernel-authoritative
// signal mask saved by sigsetjmp(..., 1). Output goes through DEBUG_WRITE (syscall 3) because
// this minimal initfs has no console fd.

#include <setjmp.h>
#include <signal.h>
#include <stddef.h>
#include <string.h>

static sigjmp_buf environment;

static void debug_write(const char *bytes, size_t length) {
    register long number __asm__("x8") = 3;
    register long first __asm__("x0") = (long)bytes;
    register long second __asm__("x1") = (long)length;
    __asm__ volatile("svc #0" : "+r"(first) : "r"(number), "r"(second) : "memory");
}

static void emit(const char *text) {
    debug_write(text, strlen(text));
}

int main(void) {
    sigset_t blocked;
    sigset_t unblocked;
    sigset_t current;

    /* Start with SIGUSR1 blocked. */
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGUSR1);
    if (sigprocmask(SIG_BLOCK, &blocked, NULL) != 0) {
        emit("sigsetjmp: fail block\n");
        return 1;
    }

    int value = sigsetjmp(environment, 1);
    if (value == 0) {
        /* Change the live mask, then return through the saved context. */
        sigemptyset(&unblocked);
        sigaddset(&unblocked, SIGUSR1);
        if (sigprocmask(SIG_UNBLOCK, &unblocked, NULL) != 0) {
            emit("sigsetjmp: fail unblock\n");
            return 1;
        }
        siglongjmp(environment, 1);
    }
    if (value != 1) {
        emit("sigsetjmp: fail resume\n");
        return 1;
    }

    /* siglongjmp(..., 1) must restore the kernel mask saved by sigsetjmp(..., 1). */
    sigemptyset(&current);
    if (sigprocmask(SIG_SETMASK, NULL, &current) != 0) {
        emit("sigsetjmp: fail query\n");
        return 1;
    }
    if (!sigismember(&current, SIGUSR1)) {
        emit("sigsetjmp: fail mask\n");
        return 1;
    }

    emit("sigsetjmp: ok\n");
    return 0;
}
