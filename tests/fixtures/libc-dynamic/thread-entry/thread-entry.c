/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139: the first instruction of a new thread must see the SysV x86-64 stack state,
 * rsp % 16 == 8, exactly as a `call` produces. The probe records rsp & 15 at the user start
 * function's first instruction: a thread entered with rsp % 16 == 0 breaks the ABI and makes
 * every compiler-generated aligned stack store (movaps) fault with #GP (exception 13).
 */

#define RL_CASE "libc-thread-entry"
#include "rl_test.h"

#include <pthread.h>

__attribute__((used)) static unsigned long observed;

__attribute__((naked)) static void *worker(void *argument)
{
    __asm__ volatile(
        "mov %rsp, %rax\n\t"
        "and $15, %rax\n\t"
        "mov %rax, observed(%rip)\n\t"
        "xor %eax, %eax\n\t"
        "ret\n\t");
}

int main(void)
{
    pthread_t thread;
    int status;

    rl_out("libc-thread-entry: start");
    status = pthread_create(&thread, NULL, worker, NULL);
    RL_CHECK("create", status == 0);
    if (status == 0) {
        RL_CHECK("join", pthread_join(thread, NULL) == 0);
    }
    {
        char text[RL_LINE_MAX + 1];
        char *cursor;

        rl_copy(text, "libc-thread-entry: rsp-mod16=");
        cursor = text + rl_strlen(text);
        rl_append_uint(&cursor, (long)observed);
        rl_out(text);
    }
    RL_CHECK("stack-alignment", observed == 8);
    rl_out("libc-thread-entry: done");
    return rl_finish();
}
