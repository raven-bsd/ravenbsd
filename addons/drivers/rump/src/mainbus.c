/*-
 * SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * mainbus(4) for the rump host.  NetBSD rump's rump_autoconf.c attaches a
 * mainbus root and prints the trailing newline; the host has no real bus
 * enumeration here, so the attach routine does exactly that.
 */

#include <rump_kpi.h>

static int
mainbus_match(device_t parent, cfdata_t cf, void *aux)
{
	(void)parent;
	(void)cf;
	(void)aux;
	return 1;
}

static void
mainbus_attach(device_t parent, device_t self, void *aux)
{
	(void)parent;
	(void)self;
	(void)aux;
	aprint_normal("\n");
}

CFATTACH_DECL_NEW(mainbus, 0, mainbus_match, mainbus_attach, NULL, NULL);
