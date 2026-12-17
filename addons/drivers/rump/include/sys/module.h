/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Kernel module declaration names.  The rump host links the drivers into one
 * static binary; a module declaration has no registration effect.
 */

#ifndef _RUMP_SYS_MODULE_H_
#define _RUMP_SYS_MODULE_H_

#include <rump_kpi.h>

typedef int modcmd_t;

#define MODULE_CLASS_DRIVER	1
#define MODULE_CMD_INIT		0
#define MODULE_CMD_FINI		1

#define MODULE(class, name, deps)
static inline int module_autoload(const char *name, int class)
{
	(void)name;
	(void)class;
	return ENOENT;
}

#endif /* _RUMP_SYS_MODULE_H_ */
