/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#ifndef RAVEN_DTRACE_PRINTF_PORT_H
#define RAVEN_DTRACE_PRINTF_PORT_H

#include <limits.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

typedef unsigned char u_char;
typedef unsigned short u_short;
typedef unsigned int u_int;
typedef unsigned long u_long;
typedef long long quad_t;
typedef unsigned long long u_quad_t;
typedef ptrdiff_t ssize_t;

static inline char
hex2ascii(unsigned digit)
{
	return "0123456789abcdefghijklmnopqrstuvwxyz"[digit];
}

static inline int
toupper(int ch)
{
	return ch >= 'a' && ch <= 'z' ? ch - 'a' + 'A' : ch;
}

static inline int
imax(int left, int right)
{
	return left > right ? left : right;
}

static inline size_t
strlen(const char *text)
{
	size_t length = 0;
	while (text[length] != '\0')
		length++;
	return length;
}

#endif
