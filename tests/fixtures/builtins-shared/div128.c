/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * K600-BUILTINS-SHARED: a shared object whose code performs 128-bit division
 * and modulo. The compiler lowers these operations to the compiler-rt
 * builtins __udivti3, __umodti3 and __modti3.
 */

unsigned long long
builtins_udiv(unsigned __int128 a, unsigned __int128 b)
{
	return (unsigned long long)(a / b);
}

unsigned long long
builtins_umod(unsigned __int128 a, unsigned __int128 b)
{
	return (unsigned long long)(a % b);
}

long long
builtins_smod(__int128 a, __int128 b)
{
	return (long long)(a % b);
}
