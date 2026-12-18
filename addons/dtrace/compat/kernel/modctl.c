/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <bits/errno.h>
#include <sys/modctl.h>

int
raven_dtrace_modctl_name(const modctl_t *module, char *name, size_t capacity)
{
	size_t length = module->name_length;
	if (module->name == NULL || length == 0)
		return EINVAL;
	if (length >= capacity)
		return ENAMETOOLONG;
	for (size_t i = 0; i < length; i++) {
		if (module->name[i] == '\0')
			return EINVAL;
	}

	__builtin_memcpy(name, module->name, length);
	name[length] = '\0';
	return 0;
}
