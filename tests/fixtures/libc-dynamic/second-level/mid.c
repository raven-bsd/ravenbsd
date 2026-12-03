/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139 middle object: it is DT_NEEDED by the program and needs the second-level
 * `libc-child`. Its constructor records whether the deeper constructor ran first.
 */

extern int chain_inited;
extern int chain_value(void);

int mid_inited;
int mid_order;

int mid_add(int left, int right)
{
    return left + right;
}

int mid_chain(void)
{
    return chain_value();
}

__attribute__((constructor)) static void mid_constructor(void)
{
    mid_order = chain_inited ? 1 : 0;
    mid_inited = 1;
}
