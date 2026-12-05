/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * Static configuration for the rump host's vioif proof.  The NetBSD build
 * generates this file with config(1); the host registers the two driver
 * instances it links.
 */

#ifndef _RUMP_IOCONF_H_
#define _RUMP_IOCONF_H_

#include <rump_kpi.h>

extern struct cfdriver vioif_cd;
extern struct cfattach vioif_ca;

#endif /* _RUMP_IOCONF_H_ */
