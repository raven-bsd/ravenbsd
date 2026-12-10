/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/*
 * S1007 AArch64 context register probes.
 *
 * The public libc symbols serve hard-float C callers even though the packed Rust artifact
 * uses the soft-float target. These helpers put known values in the AAPCS64 callee-saved
 * FP registers (d8-d15) and in the integer callee-saved registers (x19-x21) and report
 * whether setjmp/longjmp and swapcontext preserve them.
 */

    .text

/* int context_setjmp_fp(jmp_buf env, const double *in, double *out); */
    .global context_setjmp_fp
    .type context_setjmp_fp,%function
context_setjmp_fp:
    stp x29, x30, [sp, #-32]!
    stp x19, x20, [sp, #16]
    mov x19, x0
    mov x20, x2
    ldp d8, d9, [x1]
    ldp d10, d11, [x1, #16]
    ldp d12, d13, [x1, #32]
    ldp d14, d15, [x1, #48]
    mov x0, x19
    bl setjmp
    cbnz w0, 1f
    fmov d8, xzr
    fmov d9, xzr
    fmov d10, xzr
    fmov d11, xzr
    fmov d12, xzr
    fmov d13, xzr
    fmov d14, xzr
    fmov d15, xzr
    mov x0, x19
    mov w1, #1
    bl longjmp
1:
    stp d8, d9, [x20]
    stp d10, d11, [x20, #16]
    stp d12, d13, [x20, #32]
    stp d14, d15, [x20, #48]
    ldp x19, x20, [sp, #16]
    ldp x29, x30, [sp], #32
    mov w0, #1
    ret
    .size context_setjmp_fp, .-context_setjmp_fp

/*
 * int context_swap_known(ucontext_t *oucp, ucontext_t *ucp,
 *                        unsigned long a, unsigned long b, unsigned long c);
 *
 * Sets the caller's x19-x21 to the supplied values, performs one swapcontext round trip, and
 * returns 0 only if those live values survive the return through the saved context.
 */
    .global context_swap_known
    .type context_swap_known,%function
context_swap_known:
    sub sp, sp, #64
    stp x29, x30, [sp, #48]
    stp x19, x20, [sp, #16]
    str x21, [sp, #32]
    str x2, [sp, #0]
    str x3, [sp, #8]
    str x4, [sp, #40]
    mov x19, x2
    mov x20, x3
    mov x21, x4
    bl swapcontext
    ldr x5, [sp, #0]
    cmp x19, x5
    b.ne 1f
    ldr x5, [sp, #8]
    cmp x20, x5
    b.ne 1f
    ldr x5, [sp, #40]
    cmp x21, x5
    b.ne 1f
    mov w0, #0
    b 2f
1:
    mov w0, #1
2:
    ldp x19, x20, [sp, #16]
    ldr x21, [sp, #32]
    ldp x29, x30, [sp, #48]
    add sp, sp, #64
    ret
    .size context_swap_known, .-context_swap_known
