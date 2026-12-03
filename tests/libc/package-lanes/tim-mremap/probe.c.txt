/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K655 lane probe: the C declaration must resolve to the exported `mremap`
 * symbol, including the variadic fifth argument for `MREMAP_FIXED`.
 */
#include <stddef.h>
#include <sys/mman.h>

void *k655_probe_maymove(void *old_address, size_t old_size, size_t new_size)
{
	return mremap(old_address, old_size, new_size, MREMAP_MAYMOVE);
}

void *k655_probe_fixed(void *old_address, size_t old_size, size_t new_size,
    void *new_address)
{
	return mremap(old_address, old_size, new_size,
	    MREMAP_MAYMOVE | MREMAP_FIXED, new_address);
}
