/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_DEV_FDT_FDTVAR_H_
#define _RUMP_BWFM_DEV_FDT_FDTVAR_H_

#include <rump_kpi.h>
#include <prop/proplib.h>

struct device_compatible_entry {
	const char *compat;
};
#define DEVICE_COMPAT_EOL { .compat = NULL }

const char *fdtbus_get_string_index(int phandle, const char *prop, int index);
int of_compatible_match(int phandle, const struct device_compatible_entry *compat);
void fdtbus_intr_disestablish(int phandle, void *ih);

#endif /* _RUMP_BWFM_DEV_FDT_FDTVAR_H_ */
