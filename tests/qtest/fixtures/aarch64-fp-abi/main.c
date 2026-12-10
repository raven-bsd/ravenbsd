// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// S1006 AArch64 hard-float public C ABI probe. Compiled and linked against the packed
// libc.a with the native AArch64 C ABI: the variadic floating argument arrives in d0 and a
// scalar double result returns in d0. A soft-float export reads the stack and returns in x0,
// so both rows fail on the pre-fix artifact. Output goes through DEBUG_WRITE (syscall 3)
// because this minimal initfs has no console fd.

#include <locale.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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
        emit("aarch64-fp-abi: fail ");
        emit(what);
        emit("\n");
        failures++;
    }
}

int main(void) {
    char buffer[64];

    /* Hard-float variadic: %g reads the value from the vector argument register. */
    volatile double one_and_half = 1.5;
    snprintf(buffer, sizeof buffer, "%g", one_and_half);
    check(strcmp(buffer, "1.5") == 0, "snprintf-fp");

    /* Mixed floating and integer variadic arguments keep their register classes. */
    volatile double two_and_half = 2.5;
    snprintf(buffer, sizeof buffer, "%d %g %d", 7, two_and_half, 9);
    check(strcmp(buffer, "7 2.5 9") == 0, "snprintf-mixed");

    /* Scalar parse return: the double must arrive in d0 and endptr stays correct. */
    char *end = NULL;
    volatile double parsed = strtod_l("3.25xyz", &end, (locale_t)0);
    check(parsed == 3.25, "strtod_l-return");
    check(end != NULL && strcmp(end, "xyz") == 0, "strtod_l-endptr");

    /* A second scalar parse with no end pointer. */
    volatile double negative = strtod_l("-0.5", NULL, (locale_t)0);
    check(negative == -0.5, "strtod_l-negative");

    if (failures != 0) {
        emit("aarch64-fp-abi: fail\n");
        return 1;
    }
    emit("aarch64-fp-abi: ok\n");
    return 0;
}
