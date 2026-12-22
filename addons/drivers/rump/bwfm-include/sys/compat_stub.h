/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_COMPAT_STUB_H_
#define _RUMP_BWFM_SYS_COMPAT_STUB_H_
#include <rump_kpi.h>
#define MODULE_HOOK_CALL(hook, args, def, retval) ((retval) = (def))
static __inline int enosys(void) { return ENOSYS; }
#endif
