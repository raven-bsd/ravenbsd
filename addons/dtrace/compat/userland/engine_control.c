/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include "engine_control.h"

/* raven_abi::syscall::DTRACE_ENGINE_CONTROL uses native Raven numbers. */
static int
engine_control(long operation, long token, unsigned long command, void *argument)
{
#if defined(__aarch64__)
	register long result __asm__("x0") = operation;
	register long arg1 __asm__("x1") = token;
	register unsigned long arg2 __asm__("x2") = command;
	register void *arg3 __asm__("x3") = argument;
	register long call __asm__("x8") = 0x210;
	__asm__ volatile("svc #0" : "+r"(result) :
	    "r"(arg1), "r"(arg2), "r"(arg3), "r"(call) : "memory");
#else
	register long result __asm__("rax") = 0x210;
	register void *arg3 __asm__("r10") = argument;
	__asm__ volatile("syscall" : "+a"(result) :
	    "D"(operation), "S"(token), "d"(command), "r"(arg3) :
	    "rcx", "r11", "memory");
#endif
	if (result < 0) {
		errno = (int)-result;
		return -1;
	}
	return (int)result;
}

int
raven_dtrace_open(unsigned int endpoint)
{
	return engine_control(0, endpoint, 0, NULL);
}

int
raven_dtrace_ioctl(int token, unsigned long command, void *argument)
{
	return engine_control(1, token, command, argument);
}

int
raven_dtrace_close(int token)
{
	return engine_control(2, token, 0, NULL);
}
