/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139 second-level shared-object chain: the deepest library of a two-level DT_NEEDED
 * chain. `/usr/bin/libc-child` is staged by the libc-test profile; the fixture build gives it this
 * body so the loader has to map and relocate a real second-level object.
 */

int chain_inited;
int chain_order;

int chain_value(void)
{
    return 42;
}

__attribute__((constructor)) static void chain_constructor(void)
{
    chain_order = 2;
    chain_inited = 1;
}
