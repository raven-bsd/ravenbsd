/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 */
#ifndef _RUMP_BWFM_SYS_CDEFS_H_
#define _RUMP_BWFM_SYS_CDEFS_H_

#include_next <sys/cdefs.h>
#include <rump_kpi.h>

#ifndef __KERNEL_RCSID
#define __KERNEL_RCSID(id, str) struct __rcsid_hack_##id
#endif
#ifndef __RCSID
#define __RCSID(str)
#endif
#ifndef __COPYRIGHT
#define __COPYRIGHT(str)
#endif
#ifndef __UNCONST
#define __UNCONST(a)	((void *)(uintptr_t)(const void *)(a))
#endif
#ifndef __arraycount
#define __arraycount(a)	(sizeof(a) / sizeof((a)[0]))
#endif
#ifndef __cacheline_aligned
#define __cacheline_aligned
#endif
#ifndef __read_mostly
#define __read_mostly
#endif
#ifndef __CTASSERT
#define __CTASSERT(x)	_Static_assert((x), #x)
#endif
#ifndef __BEGIN_DECLS
#define __BEGIN_DECLS
#define __END_DECLS
#endif
#ifndef __inline__
#define __inline__	inline
#endif
#ifndef __pure
#define __pure		__attribute__((pure))
#endif
#ifndef __constfunc
#define __constfunc	__attribute__((const))
#endif
#ifndef __fallthrough
#define __fallthrough	__attribute__((fallthrough))
#endif
#ifndef __USE
#define __USE(a)	((void)(a))
#endif
#ifndef ALIGN
#define ALIGN(p)	(((uintptr_t)(p) + (sizeof(uintptr_t) - 1)) & ~(uintptr_t)(sizeof(uintptr_t) - 1))
#endif
#ifndef __link_set_decl
#define __link_set_decl(set, ptype) \
	extern ptype const __start_link_set_##set[]; \
	extern ptype const __stop_link_set_##set[]
#define __link_set_add_text(set, sym) \
	static void const *const __link_set_##set##_sym_##sym \
	    __attribute__((section("link_set_" #set), used)) = (const void *)&sym
#define __link_set_foreach(pvar, set) \
	for (pvar = (void *)__start_link_set_##set; \
	    (const void *)pvar < (const void *)__stop_link_set_##set; pvar++)
#define __link_set_count(set) \
	((size_t)(__stop_link_set_##set - __start_link_set_##set))
#endif

#endif /* _RUMP_BWFM_SYS_CDEFS_H_ */
