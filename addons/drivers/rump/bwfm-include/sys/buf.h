/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Host buffer header placeholder for NetBSD drivers that include <sys/buf.h>
 * without issuing block I/O.
 */
#ifndef _RUMP_BWFM_SYS_BUF_H_
#define _RUMP_BWFM_SYS_BUF_H_

#include <rump_kpi.h>

struct buf {
	void *b_data;
	size_t b_bcount;
	int b_flags;
	int b_error;
};

#endif /* _RUMP_BWFM_SYS_BUF_H_ */
