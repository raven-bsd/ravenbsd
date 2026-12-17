/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef RUMP_HOST_MODULE_HOOK_H
#define RUMP_HOST_MODULE_HOOK_H
/* Static host: hooks can only be installed on its service thread. */
#define MODULE_HOOK(name, result, args) \
	struct name##_t { result (*fn) args; }; extern struct name##_t name
#define MODULE_HOOK_CALL(name, args, fallback, result) \
	do { (result) = (name).fn ? (name).fn args : (fallback); } while (0)
#define MODULE_HOOK_SET(name, func) ((name).fn = (func))
#define MODULE_HOOK_UNSET(name) ((name).fn = NULL)
#endif
