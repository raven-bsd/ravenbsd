/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* Freestanding static child. Two pipes provide a barrier without a sleep or
 * clock dependency. Verify initialized data, COW and zero-fill on both sides. */
typedef unsigned long word;
static volatile unsigned char data[4097] = { [0] = 77, [4096] = 93 };
static volatile unsigned char bss[8192];

static long
call(word op, word handle, void *p, word n)
{
#ifdef __x86_64__
    long result;
    __asm__ volatile ("syscall" : "=a"(result) : "a"(op), "D"(handle),
        "S"(p), "d"(n) : "rcx", "r11", "memory");
    return result;
#elif defined(__aarch64__)
    register word x0 __asm__("x0") = handle;
    register void *x1 __asm__("x1") = p;
    register word x2 __asm__("x2") = n;
    register word x8 __asm__("x8") = op;
    __asm__ volatile ("svc #0" : "+r"(x0) : "r"(x1), "r"(x2), "r"(x8) : "memory");
    return (long)x0;
#endif
}

static int
decimal(const char *text, unsigned int *value)
{
    *value = 0;
    if (!text || !*text) return 0;
    while (*text >= '0' && *text <= '9') {
        *value = *value * 10 + (unsigned int)(*text++ - '0');
    }
    return *text == 0;
}

static int
check(word *stack)
{
    unsigned int gate, ready, private_value = 78;
    if (stack[0] == 4) {
        /* Same-PID exec inherits the native handles; only the spawn ABI publishes an FDMAP. */
        if (!decimal((const char *)stack[2], &gate) ||
            !decimal((const char *)stack[3], &ready) ||
            !decimal((const char *)stack[4], &private_value) ||
            private_value <= 77 || private_value > 255)
            return 10;
    } else {
        word *aux = stack + 2 + stack[0];
        while (*aux++ != 0) {}
        while (aux[0] && aux[0] != 0x7003) aux += 2;
        if (!aux[0]) return 10;
        /* AT_RAVEN_FDMAP, version 5, two pipe records, 53 bytes each. */
        const unsigned char *map = (void *)aux[1];
        if (map[4] != 5 || map[6] != 2) return 11;
        __builtin_memcpy(&gate, map + 12, 4);
        __builtin_memcpy(&ready, map + 12 + 53, 4);
    }
    if (data[0] != 77 || data[4096] != 93 || bss[0] || bss[8191]) return 12;
    data[0] = private_value;
    bss[8191] = private_value;
    word location = (word)data;
    unsigned char byte;
    if (call(0x63, ready, &location, sizeof(location)) != sizeof(location)) return 13;
    if (call(0x62, gate, &byte, 1) != 1 || byte != 2) return 14;
    return data[0] == private_value && bss[8191] == private_value ? 0 : 15;
}

__attribute__((noreturn)) void
_start(word *stack)
{
    call(1, check(stack), 0, 0);
    __builtin_trap();
}
