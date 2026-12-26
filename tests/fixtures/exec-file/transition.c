/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * A raw fork leaves the parent holding the process capability needed for
 * external THREAD_CREATE and PROC_TERMINATE. No libc calls on raw stacks.
 */
#include <errno.h>
#include <stdio.h>
#include <string.h>

typedef unsigned long word;
static long call(long op, word a, word b, word c, word d, word e, word f)
{
#if defined(__x86_64__)
    register word r10 __asm__("r10") = d;
    register word r8 __asm__("r8") = e;
    register word r9 __asm__("r9") = f;
    __asm__ volatile("syscall" : "+a"(op) : "D"(a), "S"(b), "d"(c),
        "r"(r10), "r"(r8), "r"(r9) : "rcx", "r11", "memory");
    return op;
#elif defined(__aarch64__)
    register word x0 __asm__("x0") = a, x1 __asm__("x1") = b;
    register word x2 __asm__("x2") = c, x3 __asm__("x3") = d;
    register word x4 __asm__("x4") = e, x5 __asm__("x5") = f;
    register word x8 __asm__("x8") = op;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x1), "r"(x2),
        "r"(x3), "r"(x4), "r"(x5), "r"(x8) : "memory");
    return x0;
#endif
}

#define SYS2(n,a,b) call(n,(word)(a),(word)(b),0,0,0,0)
#define CONTROL ((volatile unsigned *)0x66000000UL)
enum { EXIT_FIRST, SIBLING_EXIT, EXTERNAL_EXIT, RETURN_FRAME, KILL_FIRST, KILL_READY };
static unsigned char stacks[4][32768] __attribute__((aligned(4096)));
static const char file[] = "file:/usr/libexec/libc-test";
static long image;

static void submit(const char *name)
{
    const char *args[] = { name, "replacement" };
    word request[] = { image, 0, (word)file, sizeof(file)-1,
        (word)args, 2, 0, 0, (word)&image, 1, 2 };
    long result = SYS2(0x6a, request, 0);
    if (result != -EBUSY)
        SYS2(1, 101, 0);
}

static int ready(void)
{
    for (int i = 0; i < 10000; ++i) {
        if (__atomic_load_n(&CONTROL[0], __ATOMIC_ACQUIRE)) return 1;
        SYS2(5, 1000000, 0);
    }
    return 0;
}

static void sibling(word mode)
{
    if (!ready()) SYS2(1, 102, 0);
    if (mode == SIBLING_EXIT) {
        if (SYS2(0x3b, 1, 0) != -EBUSY) SYS2(1, 103, 0);
        submit("competing-exec");
    }
    SYS2(1, 40 + mode, 0);
    __builtin_trap();
}

static long start(long proc, void (*entry)(word), int index, word mode)
{
    return call(0x20, proc, (word)entry, (word)&stacks[index][sizeof(stacks[index])],
        mode, 0, 0);
}

static void sleeper(word unused)
{
    (void)unused;
    __atomic_store_n(&CONTROL[2], 1, __ATOMIC_RELEASE);
    SYS2(5, 60000000000UL, 0);
    SYS2(1, 108, 0);
    __builtin_trap();
}

static void child(word mode)
{
    if (start(0, sleeper, 3, 0) < 0) SYS2(1, 107, 0);
    while (!__atomic_load_n(&CONTROL[2], __ATOMIC_ACQUIRE)) SYS2(5, 1000000, 0);
    if (mode <= SIBLING_EXIT && start(0, sibling, 1, mode) < 0)
        SYS2(1, 104, 0);
    submit(mode == EXIT_FIRST || mode == KILL_FIRST ? "exit-first" :
        mode == RETURN_FRAME || mode == KILL_READY ? "return-frame" : "exec-first");
    SYS2(1, 105, 0);
    __builtin_trap();
}

static int run(int mode)
{
    CONTROL[0] = CONTROL[1] = CONTROL[2] = 0;
    long proc = SYS2(0x39, 0, 0);
    if (proc < 0) return 1;
    long thread = start(proc, child, 0, mode);
    if (thread < 0) return 2;
    if (mode >= EXTERNAL_EXIT) {
        if (!ready()) return 3;
        if (mode != KILL_FIRST && start(proc, sibling, 2, mode) != -EBUSY) return 4;
        if (mode != KILL_FIRST && SYS2(0x23, thread, 0) != -EBUSY) return 9;
        if (mode != RETURN_FRAME) {
            if (SYS2(0x32, proc, 40 + mode) != 0) return 5;
            if (SYS2(0x32, proc, 99) != -ESRCH) return 8;
        } else {
            __atomic_store_n(&CONTROL[1], 1, __ATOMIC_RELEASE);
        }
    }
    int status = -1;
    if (SYS2(0x31, proc, &status) != 0) return 6;
    if (SYS2(0x50, thread, 0) || SYS2(0x50, proc, 0)) return 7;
    return status == 40 + mode ? 0 : 1000 + status;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "replacement"))
        return !strcmp(argv[0], "return-frame") ? 43 : 106;
    long mem = SYS2(0x43, 4096, 0);
    if (mem < 0 || call(0x40, 0, mem, 0, (word)CONTROL, 4096, 0x303) != (long)CONTROL)
        return 10;
    image = call(0x61, (word)file, sizeof(file)-1, 1, 0, 0, 0);
    if (image < 0) return 11;
    for (int mode = EXIT_FIRST; mode <= KILL_READY; ++mode) {
        int error = run(mode);
        printf("e06: transition=%d error=%d\n", mode, error);
        fflush(stdout);
        if (error) return 12;
    }
    return 0;
}
