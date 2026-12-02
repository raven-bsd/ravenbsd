/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K600-139: the middle object. It needs `libc-child`, which lives in /bin; this object has no
 * DT_RPATH/DT_RUNPATH, so the only way the loader can find it is LD_LIBRARY_PATH.
 */

extern int chain_value(void);

int mid_chain(void)
{
    return chain_value();
}
