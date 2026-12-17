/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RUMP_HOST_PROPLIB_H
#define RUMP_HOST_PROPLIB_H
#include <rump_kpi.h>
typedef struct rump_properties *prop_dictionary_t;
struct rump_properties {
	const char *keys[8];
	uint32_t values[8];
	size_t count;
};
bool prop_dictionary_get_uint32(prop_dictionary_t, const char *, uint32_t *);
prop_dictionary_t device_properties(device_t);
#endif
